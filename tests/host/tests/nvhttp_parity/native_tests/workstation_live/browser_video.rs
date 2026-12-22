//! Real guest signalling and ICE/DTLS/SRTP media on loopback. The capture
//! source emits a marker that can only be checked after depacketization.
use super::*;
use butterpollo_webrtc::{
    sdp::{VideoCodec, testing},
    test_support::Ws,
};
use str0m::{
    Event, Input, Output, Rtc,
    net::{Protocol, Receive},
};
use tokio::net::UdpSocket;

struct Browser {
    server: tokio::task::JoinHandle<()>,
    socket: Ws,
    generation: u64,
    udp: UdpSocket,
    client: Rtc,
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Browser {
    async fn attach(s: &Setup, ticket: &wire::AttachmentTicket, role: &str) -> Self {
        testing::install_crypto();
        let issued = post_json(
            s,
            &s.connection,
            wire::BROWSER_PATH,
            request(ticket, 7, json!({"op":"issue","seconds":60})),
        )
        .await;
        assert_eq!(issued.status, StatusCode::OK);
        let exchange = web(
            s, "/work/auth",
            Some(json!({"code":issued.json()["issued"]["token"], "device_name":"Video peer", "requested_role":role})),
            None,
        ).await;
        assert_eq!(exchange.status, StatusCode::OK);
        let grant = exchange.json();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = butterpollo_web::web::guest_router(s.host().clone())
            .layer(Extension(s.connection.clone()));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut socket = Ws::connect_with(
            addr,
            "/work/signal",
            "Origin: https://localhost\r\nSec-WebSocket-Protocol: rubylight.work.v1\r\n",
        )
        .await;
        socket
            .send(
                json!({"version":2, "type":"work-authenticate", "grant_token":grant["grant_token"],
            "generation":grant["generation"],"role":role}),
            )
            .await;
        let generation = socket.expect("work-authenticated").await["generation"]
            .as_u64()
            .unwrap();
        socket.send(json!({"version":2, "type":"work-attach","generation":generation,"presentation_id":"apps"})).await;
        let offer = loop {
            let msg = socket.next().await.expect("Work media offer");
            if msg["type"] == "offer" {
                break msg;
            }
            assert_eq!(msg["type"], "audience-updated");
        };
        let sdp = offer["sdp"].as_str().unwrap();
        assert!(sdp.contains("m=video") && !sdp.contains("m=audio"));
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut client = testing::client(
            &testing::spec(VideoCodec::H264, false),
            udp.local_addr().unwrap(),
        );
        let answer = testing::answer(&mut client, sdp);
        socket
            .send(json!({"version":2, "type":"answer", "sdp":answer}))
            .await;
        Self {
            server,
            socket,
            generation,
            udp,
            client,
        }
    }

    async fn frame_after(&mut self, after: u64) -> u64 {
        let local = self.udp.local_addr().unwrap();
        let mut buf = vec![0; 65536];
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                match self.client.poll_output().unwrap() {
                    Output::Transmit(packet) => {
                        assert!(packet.destination.ip().is_loopback());
                        self.udp.send_to(&packet.contents, packet.destination).await.unwrap();
                    }
                    Output::Timeout(until) => {
                        let input = tokio::select! {
                            packet = self.udp.recv_from(&mut buf) => {
                                let (len, from) = packet.unwrap();
                                let recv = Receive::new(Protocol::Udp,from,local,&buf[..len]).unwrap();
                                Input::Receive(Instant::now(), recv)
                            }
                            _ = tokio::time::sleep_until(until.into()) => Input::Timeout(Instant::now()),
                        };
                        self.client.handle_input(input).unwrap();
                    }
                    Output::Event(Event::MediaData(data)) => {
                        if let Some(marker) = data.data.windows(24).find(|bytes| bytes.starts_with(b"rl-frame")) {
                            let number = u64::from_str_radix(std::str::from_utf8(&marker[8..]).unwrap(),16).unwrap();
                            if number > after {break number;}
                        }
                    }
                    _ => {}
                }
            }
        }).await.expect("a new, decrypted Work frame from the real WebRTC driver")
    }
}

async fn released(source: &SyntheticVideo) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while source.live() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("test window capture retired");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_viewer_receives_live_srtp_after_paired_disconnect_and_stops_on_regrant() {
    let source = Arc::new(SyntheticVideo::new(42));
    let (s, services) = setup_video_stub(vec![source.clone()]);
    let ticket = start_video_controller(&s).await;
    let mut browser = Browser::attach(&s, &ticket, "viewer").await;
    browser.frame_after(0).await;
    let st = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
        .await
        .json();
    let result = post_json(
        &s,
        &s.connection,
        wire::SESSION_PATH,
        session_body(
            &ticket.attachment_token,
            8,
            ticket.generation,
            st["revision"].as_u64().unwrap(),
            json!({"action":"disconnect"}),
        ),
    )
    .await;
    assert_eq!(result.status, StatusCode::OK);
    let next = browser.frame_after(source.encoded()).await;
    assert!(browser.frame_after(next).await > next);
    assert_eq!((source.opened(), source.live()), (1, 1));
    let clients = std::slice::from_ref(&s.client);
    let snapshot = s.host().work_access.snapshot(clients).unwrap();
    s.host()
        .work_access
        .update(
            clients,
            host::access::Update::Grant {
                id: snapshot.devices[0].id.clone(),
                expected_revision: snapshot.revision,
                grant: host::access::Grant {
                    view: true,
                    control: true,
                    ..Default::default()
                },
            },
        )
        .unwrap();
    while let Some(message) = browser.socket.next().await {
        assert_eq!(message["type"], "audience-updated");
    }
    released(&source).await;
    assert!(services.browser_viewer.lock().unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approved_browser_controller_receives_srtp_on_its_fresh_holder_and_releases_capture() {
    let source = Arc::new(SyntheticVideo::new(42));
    let (s, services) = setup_video_stub(vec![source.clone()]);
    let ticket = start_video_controller(&s).await;
    let mut browser = Browser::attach(&s, &ticket, "controller").await;
    let first = browser.frame_after(0).await;
    assert!(browser.frame_after(first).await > first);
    assert_eq!(source.opened(), 1);
    assert_eq!(services.admitted.lock().unwrap().len(), 2);
    let old = post_json(
        &s,
        &s.connection,
        wire::APPS_PATH,
        request(&ticket, 8, json!({"op":"list"})),
    )
    .await;
    assert!(matches!(
        old.status,
        StatusCode::CONFLICT | StatusCode::FORBIDDEN
    ));
    browser
        .socket
        .send(json!({"version":2,"type":"work-handoff","generation":browser.generation}))
        .await;
    expect_browser_handoff(&mut browser.socket, browser.generation).await;
    released(&source).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_and_browser_viewers_share_the_surviving_track_after_publisher_socket_loss() {
    let first = Arc::new(SyntheticVideo::new(42));
    let second = Arc::new(SyntheticVideo::new(43));
    let (s, _services) = setup_video_stub(vec![first.clone(), second.clone()]);
    let ticket = start_video_controller(&s).await;
    let mut publisher = WorkClient::connect(s.host(), &ticket, &s.host().identity).unwrap();
    let tracks = publisher.subscribe_tracks(1).unwrap();
    publisher.frame_on(tracks[1], 0);
    let publisher = publisher.keep_receiving();
    let (mut viewer, _, _) = join_viewer(&s, &ticket).await;
    let tracks = viewer.subscribe_tracks(1).unwrap();
    viewer.frame_on(tracks[1], 0);
    let viewer = viewer.keep_receiving();
    let mut browser = Browser::attach(&s, &ticket, "viewer").await;
    browser.frame_after(0).await;
    drop(publisher.finish());
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let st = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
                .await
                .json();
            if st["controller"].is_null() && st["viewers"].as_array().is_some_and(|v| v.len() == 2)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("paired and browser viewers both retained");
    browser.frame_after(second.encoded()).await;
    first.closed.store(true, Ordering::Release);
    released(&first).await;
    let mut viewer = viewer.finish();
    viewer.frame_on(tracks[1], second.encoded());
    browser.frame_after(second.encoded()).await;
    assert_eq!((first.opened(), second.opened(), second.live()), (1, 1, 1));
    drop(viewer);
    browser.frame_after(second.encoded()).await;
    browser
        .socket
        .send(json!({"version":2,"type":"work-disconnect","generation":browser.generation}))
        .await;
    released(&second).await;
}
