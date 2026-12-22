//! Unit tests for RTSP negotiation, error sanitization, and session warnings.

use super::*;
use butterpollo_session::session::Warnings;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[test]
fn a_codec_refusal_clears_when_a_retry_asks_for_an_available_codec() {
    let warnings = Warnings::default();
    note_codec_refusal(&warnings, Some("AV1 encoding is not available.".into()));
    let shown = warnings.snapshot();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].code, "codec_unavailable");
    assert_eq!(shown[0].message, "AV1 encoding is not available.");
    note_codec_refusal(&warnings, None);
    assert!(warnings.snapshot().is_empty());
    // Clearing with nothing shown is harmless.
    note_codec_refusal(&warnings, None);
    assert!(warnings.snapshot().is_empty());
}

fn pyrowave_stream(bitrate_kbps: u32, configured_kbps: u32) -> Negotiated {
    Negotiated {
        codec: 3,
        width: 3840,
        height: 2160,
        fps: 120,
        rate_millihz: 120_000,
        bitrate_kbps,
        configured_bitrate_kbps: configured_kbps,
        ..Negotiated::default()
    }
}

#[test]
fn a_pyrowave_stream_below_the_test_scene_level_is_warned_about_not_refused() {
    let warnings = Warnings::default();
    note_pyrowave_minimum(&warnings, &pyrowave_stream(799_000, 800_000));
    let shown = warnings.snapshot();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].code, "pyrowave_minimum");
    assert!(
        shown[0].message.contains("1493 Mbps"),
        "{}",
        shown[0].message
    );
    assert!(
        shown[0].message.contains("799 Mbps"),
        "{}",
        shown[0].message
    );
    // At the floor the client asked for, the picture's few Mbps to sound and control do not
    // count as below it: the game runs, with no warning.
    note_pyrowave_minimum(&warnings, &pyrowave_stream(1_489_420, 1_492_992));
    assert!(warnings.snapshot().is_empty());
    // Another codec clears a warning left by an earlier negotiation.
    note_pyrowave_minimum(&warnings, &pyrowave_stream(799_000, 800_000));
    let mut hevc = pyrowave_stream(799_000, 800_000);
    hevc.codec = 1;
    note_pyrowave_minimum(&warnings, &hevc);
    assert!(warnings.snapshot().is_empty());
}

#[test]
fn the_floor_uses_the_whole_frame_rate_not_the_fractional_one() {
    // 59.94 fps must be judged at 60 fps, as the client's minimum is; a stream between the two
    // floors is warned about.
    let mut stream = Negotiated {
        codec: 3,
        width: 1920,
        height: 1080,
        fps: 60,
        rate_millihz: 59_940,
        bitrate_kbps: 186_500,
        configured_bitrate_kbps: 186_500,
        ..Negotiated::default()
    };
    let warnings = Warnings::default();
    note_pyrowave_minimum(&warnings, &stream);
    assert_eq!(warnings.snapshot().len(), 1);
    // The 60 fps floor itself passes.
    stream.bitrate_kbps = 186_624;
    stream.configured_bitrate_kbps = 186_624;
    note_pyrowave_minimum(&warnings, &stream);
    assert!(warnings.snapshot().is_empty());
}

/// A `Media` on free loopback ports for this test process.
///
/// `Media::new` binds the video/audio ports synchronously, tries the microphone
/// port (a failure there only costs the microphone) and spawns a control worker
/// on the control port: a running installed host or a parallel test process
/// holding any of them, or a Windows excluded-port range (Hyper-V/WinNAT)
/// covering them, fails or cripples the bind before the behavior under test
/// runs. Probe a pid-staggered port slot instead — every UDP port `Media::new`
/// binds (video, control, audio, mic), plus the spare claim port held until
/// `Media::new` returns, as `stream::hdr::media_fixture` does — then point the
/// host config at it. `extra` is any further config lines for the slot.
fn media_fixture(
    f: &crate::state::test_support::Fixture,
    extra: &str,
) -> Arc<crate::stream::Media> {
    static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
    const SLOTS: u16 = (40000 - 22000) / 32;
    let bind: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    let start = (std::process::id() % u32::from(SLOTS)) as u16;
    let mut chosen = None;
    for _ in 0..SLOTS {
        let index = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let base = 22000 + (start.wrapping_add(index) % SLOTS) * 32;
        let ports = butterpollo_config::config::Ports::from_base(base);
        let Ok(claim) = std::net::UdpSocket::bind((bind, base + 22)) else {
            continue;
        };
        let free = [ports.video, ports.control, ports.audio, ports.mic]
            .into_iter()
            .all(|port| std::net::UdpSocket::bind((bind, port)).is_ok());
        if !free {
            continue;
        }
        chosen = Some((base, ports, claim));
        break;
    }
    let (base, ports, _claim) =
        chosen.expect("media fixture: no free loopback UDP port slot in 22000..40000");
    *f.host.config.write().unwrap() =
        butterpollo_config::config::Config::parse(&format!("port = {base}\n{extra}")).unwrap();
    let attempted = format!(
        "media fixture bind {bind}:{} (video), {bind}:{} (audio) from port setting {base}",
        ports.video, ports.audio
    );
    crate::stream::Media::new(f.host.clone(), bind).expect(&attempted)
}

#[tokio::test]
async fn rejected_rtsp_requests_sanitize_wire_errors_and_ignore_unoffered_mic_setup() {
    let f = crate::state::test_support::Fixture::new();
    let h = f.host.clone();
    let mut launch = f.launch(f.client(0), butterpollo_session::session::Role::Stream);
    launch.peer = "127.0.0.1".parse().unwrap();
    launch.rtsp_encrypted = false;
    let launch_id = launch.id.clone();
    let client_uuid = launch.client.uuid.clone();
    h.sessions.lock().unwrap().queue(launch).unwrap();

    let media = media_fixture(&f, "stream_mic = false\n");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (socket, peer) = tokio::join!(tokio::net::TcpStream::connect(addr), async {
        listener.accept().await.unwrap()
    });
    let mut client = socket.unwrap();
    let (server_sock, peer) = peer;
    let configs = Arc::new(Mutex::new(HashMap::new()));
    let mics = Arc::new(Mutex::new(HashSet::new()));

    let server_task = tokio::spawn(connection(
        server_sock,
        peer,
        tokio::time::Instant::now(),
        h.clone(),
        media,
        configs,
        mics,
    ));

    let req = format!(
        "SETUP rtsp://127.0.0.1:{}/streamid=mic RTSP/1.0\r\nCSeq: 1\r\n\r\n",
        addr.port()
    );
    client.write_all(req.as_bytes()).await.unwrap();

    let mut reply = vec![0u8; 1024];
    let n = client.read(&mut reply).await.unwrap();
    let text = String::from_utf8_lossy(&reply[..n]);
    assert!(text.starts_with("RTSP/1.0 400 Bad Request\r\n"), "{text}");
    assert!(
        !text.contains("unknown stream setup target"),
        "internal error message leaked on wire: {text}"
    );
    assert!(
        h.last_failure(&client_uuid).is_none(),
        "unoffered mic SETUP must not record a launch failure"
    );

    drop(client);
    let _ = server_task.await;
    let _ = h.sessions.lock().unwrap().pending.remove(&launch_id);
}

#[test]
fn link_notice_control_message_is_offered_only_when_host_bitrate_adaptation_is_enabled() {
    for (text, expected) in [
        ("", true),
        ("bitrate_adaptation = on\n", true),
        ("bitrate_adaptation = delay\n", true),
        ("bitrate_adaptation = off\n", false),
        ("link_rate_adaptation = false\n", false),
    ] {
        let config = butterpollo_config::config::Config::parse(text).unwrap();
        assert_eq!(offers_link_notice(&config), expected, "{text:?}");
        let sdp = rtsp::describe_with_link_notice(
            0,
            7,
            1,
            true,
            true,
            true,
            false,
            true,
            offers_link_notice(&config),
        );
        assert_eq!(sdp.contains("0x5538"), expected, "{text:?}: {sdp}");
        assert!(sdp.contains("0x5537"), "{text:?}: {sdp}");
    }
}

#[tokio::test]
async fn packed_444_announce_refusal_uses_packed_status_reason_for_client_fallback() {
    let f = crate::state::test_support::Fixture::new();
    let h = f.host.clone();
    // Host advertises HEVC 10-bit (0x200) and NO packed modes (0), simulating an unavailable
    // packed mode or failed packed ANNOUNCE check (nightjar#331).
    h.codecs.store(0x200, std::sync::atomic::Ordering::Release);
    h.packed_modes
        .store(0, std::sync::atomic::Ordering::Release);
    let mut launch = f.launch(f.client(0), butterpollo_session::session::Role::Stream);
    launch.peer = "127.0.0.1".parse().unwrap();
    launch.rtsp_encrypted = false;
    let launch_id = launch.id.clone();
    let client_uuid = launch.client.uuid.clone();
    h.sessions.lock().unwrap().queue(launch).unwrap();

    let media = media_fixture(&f, "");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (socket, peer) = tokio::join!(tokio::net::TcpStream::connect(addr), async {
        listener.accept().await.unwrap()
    });
    let mut client = socket.unwrap();
    let (server_sock, peer) = peer;
    let configs = Arc::new(Mutex::new(HashMap::new()));
    let mics = Arc::new(Mutex::new(HashSet::new()));

    let server_task = tokio::spawn(connection(
        server_sock,
        peer,
        tokio::time::Instant::now(),
        h.clone(),
        media,
        configs,
        mics,
    ));

    let sdp = format!(
        "a=x-nv-video[0].clientViewportWd:2560\r\n\
         a=x-nv-video[0].clientViewportHt:1440\r\n\
         a=x-nv-video[0].maxFPS:240\r\n\
         a=x-nv-vqos[0].bitStreamFormat:1\r\n\
         a=x-nv-video[0].dynamicRangeMode:1\r\n\
         a={}:1\r\n",
        rubylight_protocol::packed444::REQUEST_ATTRIBUTE
    );
    let req = format!(
        "ANNOUNCE rtsp://127.0.0.1:{}/streamid=control/13/0 RTSP/1.0\r\nCSeq: 1\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{}",
        addr.port(),
        sdp.len(),
        sdp
    );
    client.write_all(req.as_bytes()).await.unwrap();

    let mut reply = vec![0u8; 1024];
    let n = client.read(&mut reply).await.unwrap();
    let text = String::from_utf8_lossy(&reply[..n]);
    assert!(
        text.starts_with("RTSP/1.0 400 Packed 4:4:4 unavailable\r\n"),
        "ANNOUNCE refusal must carry 'packed' in the RTSP status reason so clients auto-fallback: {text}"
    );
    assert!(
        h.last_failure(&client_uuid)
            .as_deref()
            .is_some_and(|detail| detail.contains("packed")),
        "launch failure must preserve detailed packed refusal"
    );

    drop(client);
    let _ = server_task.await;
    let _ = h.sessions.lock().unwrap().pending.remove(&launch_id);
}

#[test]
fn per_peer_rtsp_connection_cap_isolates_peers_and_releases_on_drop() {
    let counts = Arc::new(Mutex::new(HashMap::new()));
    let peer_a: std::net::IpAddr = "192.168.1.10".parse().unwrap();
    let peer_a_mapped =
        std::net::IpAddr::V6(std::net::Ipv4Addr::new(192, 168, 1, 10).to_ipv6_mapped());
    let peer_b: std::net::IpAddr = "192.168.1.11".parse().unwrap();

    let mut held = Vec::new();
    for _ in 0..MAX_CONNECTIONS_PER_PEER {
        held.push(acquire_peer_permit(&counts, peer_a).expect("within per-peer cap"));
    }
    assert!(
        acquire_peer_permit(&counts, peer_a).is_none(),
        "same peer must be refused at cap"
    );
    assert!(
        acquire_peer_permit(&counts, peer_a_mapped).is_none(),
        "IPv4-mapped IPv6 form shares canonical peer cap"
    );
    let b_permit = acquire_peer_permit(&counts, peer_b).expect("other peer is unaffected");
    drop(held.pop());
    let reacquired = acquire_peer_permit(&counts, peer_a).expect("slot freed on drop");
    drop(reacquired);
    drop(held);
    drop(b_permit);
    assert!(
        counts.lock().unwrap().is_empty(),
        "peer table cleans up once all permits drop"
    );
}

#[test]
fn superseded_launch_detection_distinguishes_replaced_from_expired() {
    let f = crate::state::test_support::Fixture::new();
    let h = f.host.clone();
    let client = f.client(0);
    let first = f.launch(client.clone(), butterpollo_session::session::Role::Stream);
    let second = f.launch(client, butterpollo_session::session::Role::Stream);

    // While first is pending, it is not superseded.
    h.sessions.lock().unwrap().queue(first.clone()).unwrap();
    assert!(!is_superseded(&h, &first));

    // When first expires with no replacement, it is not superseded (expiry still reports).
    let _ = h.sessions.lock().unwrap().pending.remove(&first.id);
    assert!(!is_superseded(&h, &first));

    // When replaced by a newer pending launch of the same client and role, it is superseded.
    h.sessions.lock().unwrap().queue(second.clone()).unwrap();
    assert!(is_superseded(&h, &first));
    assert!(!is_superseded(&h, &second));

    let _ = h.sessions.lock().unwrap().pending.remove(&second.id);
}

#[tokio::test]
async fn announce_refuses_plaintext_rtsp_when_encryption_is_required() {
    let f = crate::state::test_support::Fixture::new();
    let h = f.host.clone();
    h.codecs.store(0x100, std::sync::atomic::Ordering::Release);
    let mut launch = f.launch(f.client(0), butterpollo_session::session::Role::Stream);
    launch.peer = "127.0.0.1".parse().unwrap();
    launch.rtsp_encrypted = false;
    let launch_id = launch.id.clone();
    h.sessions.lock().unwrap().queue(launch).unwrap();

    let media = media_fixture(&f, "lan_encryption_mode = 2\n");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (socket, peer) = tokio::join!(tokio::net::TcpStream::connect(addr), async {
        listener.accept().await.unwrap()
    });
    let mut client = socket.unwrap();
    let (server_sock, peer) = peer;
    let configs = Arc::new(Mutex::new(HashMap::new()));
    let mics = Arc::new(Mutex::new(HashSet::new()));

    let server_task = tokio::spawn(connection(
        server_sock,
        peer,
        tokio::time::Instant::now(),
        h.clone(),
        media,
        configs.clone(),
        mics,
    ));

    let sdp = "a=x-nv-video[0].clientViewportWd:1920\r\n\
               a=x-nv-video[0].clientViewportHt:1080\r\n\
               a=x-nv-video[0].maxFPS:60\r\n\
               a=x-nv-vqos[0].bitStreamFormat:1\r\n\
               a=x-ss-general.encryptionEnabled:7\r\n";
    let req = format!(
        "ANNOUNCE rtsp://127.0.0.1:{}/streamid=control/13/0 RTSP/1.0\r\nCSeq: 1\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{}",
        addr.port(),
        sdp.len(),
        sdp
    );
    client.write_all(req.as_bytes()).await.unwrap();

    let mut reply = vec![0u8; 1024];
    let n = client.read(&mut reply).await.unwrap();
    let text = String::from_utf8_lossy(&reply[..n]);
    assert!(
        text.starts_with("RTSP/1.0 403 "),
        "plaintext RTSP must be refused with 403 when encryption is required: {text}"
    );
    assert!(configs.lock().unwrap().is_empty());

    drop(client);
    let _ = server_task.await;
    let _ = h.sessions.lock().unwrap().pending.remove(&launch_id);
}

#[tokio::test]
async fn announce_retains_mic_setup_until_play_and_clears_stale_config_on_refusal() {
    let f = crate::state::test_support::Fixture::new();
    let h = f.host.clone();
    h.codecs.store(0x100, std::sync::atomic::Ordering::Release);
    let mut launch = f.launch(f.client(0), butterpollo_session::session::Role::Stream);
    launch.peer = "127.0.0.1".parse().unwrap();
    launch.rtsp_encrypted = false;
    let launch_id = launch.id.clone();
    h.sessions.lock().unwrap().queue(launch).unwrap();

    let media = media_fixture(&f, "");
    let configs = Arc::new(Mutex::new(HashMap::new()));
    let mics = Arc::new(Mutex::new(HashSet::from([launch_id.clone()])));

    let send_announce = |sdp: &str,
                         h: Shared,
                         media: Arc<crate::stream::Media>,
                         configs: Arc<Mutex<HashMap<String, Negotiated>>>,
                         mics: Arc<Mutex<HashSet<String>>>| {
        let sdp = sdp.to_owned();
        async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (socket, peer) = tokio::join!(tokio::net::TcpStream::connect(addr), async {
                listener.accept().await.unwrap()
            });
            let mut client = socket.unwrap();
            let (server_sock, peer) = peer;
            let task = tokio::spawn(connection(
                server_sock,
                peer,
                tokio::time::Instant::now(),
                h,
                media,
                configs,
                mics,
            ));
            let req = format!(
                "ANNOUNCE rtsp://127.0.0.1:{}/streamid=control/13/0 RTSP/1.0\r\nCSeq: 1\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{}",
                addr.port(),
                sdp.len(),
                sdp
            );
            client.write_all(req.as_bytes()).await.unwrap();
            let mut reply = vec![0u8; 1024];
            let n = client.read(&mut reply).await.unwrap();
            drop(client);
            let _ = task.await;
            String::from_utf8_lossy(&reply[..n]).into_owned()
        }
    };

    let good_sdp = format!(
        "a=x-nv-video[0].clientViewportWd:1920\r\n\
         a=x-nv-video[0].clientViewportHt:1080\r\n\
         a=x-nv-video[0].maxFPS:60\r\n\
         a=x-nv-vqos[0].bitStreamFormat:1\r\n\
         a=x-ss-general.encryptionEnabled:{}\r\n",
        1 | butterpollo_session::mic::ENCRYPTION
    );
    let first = send_announce(
        &good_sdp,
        h.clone(),
        media.clone(),
        configs.clone(),
        mics.clone(),
    )
    .await;
    assert!(first.starts_with("RTSP/1.0 200 OK\r\n"), "{first}");
    assert!(configs.lock().unwrap()[&launch_id].mic);
    assert!(mics.lock().unwrap().contains(&launch_id));

    // A second ANNOUNCE before PLAY still retains the SETUP microphone state.
    let second = send_announce(
        &good_sdp,
        h.clone(),
        media.clone(),
        configs.clone(),
        mics.clone(),
    )
    .await;
    assert!(second.starts_with("RTSP/1.0 200 OK\r\n"), "{second}");
    assert!(configs.lock().unwrap()[&launch_id].mic);

    // A refused follow-up ANNOUNCE (unavailable AV1 codec) clears the stale config.
    let bad_sdp = "a=x-nv-video[0].clientViewportWd:1920\r\n\
                   a=x-nv-video[0].clientViewportHt:1080\r\n\
                   a=x-nv-video[0].maxFPS:60\r\n\
                   a=x-nv-vqos[0].bitStreamFormat:2\r\n";
    let refused = send_announce(bad_sdp, h.clone(), media, configs.clone(), mics).await;
    assert!(refused.starts_with("RTSP/1.0 406 "), "{refused}");
    assert!(!configs.lock().unwrap().contains_key(&launch_id));

    let _ = h.sessions.lock().unwrap().pending.remove(&launch_id);
}
