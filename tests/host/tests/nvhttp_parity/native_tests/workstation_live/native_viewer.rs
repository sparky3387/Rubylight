//! Paired native mTLS viewer against the real Work listener with a small
//! synthetic approved application feed and the Nightjar video receiver.

use super::*;
#[path = "browser_video.rs"]
mod browser_video;
use butterpollo_crypto::crypto::Identity;
use butterpollo_session::{
    state::Client,
    workstation::{
        presentation::{
            bridge::AccessUnit,
            feed::{Output, StreamFormat, WindowSource, video::WindowFormat},
        },
        provider::ProviderError,
    },
};
use butterpollo_stream::tls::Connection;
use nightjar_core::{
    http::ClientIdentity,
    work_connection::{Channels, Event, WorkTlsConfig, connect},
    work_video,
};
use nightjar_policy::workstation::{
    AttachmentResponse, AttachmentResult, FrameStamp, PresentationId, Role, Scope, WorkOffer,
    windows::{Incarnation, SurfaceKey, WindowController, WindowId},
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

pub(super) struct SyntheticVideo {
    app_id: u64,
    opened: AtomicUsize,
    live: AtomicUsize,
    encoded: AtomicU64,
    closed: AtomicBool,
    still: bool,
    buffered: Mutex<Option<Instant>>,
    pre_join_samples: AtomicUsize,
    refreshes: AtomicUsize,
}

impl SyntheticVideo {
    pub(super) fn new(app_id: u64) -> Self {
        Self {
            app_id,
            opened: AtomicUsize::new(0),
            live: AtomicUsize::new(0),
            encoded: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            still: false,
            buffered: Mutex::new(None),
            pre_join_samples: AtomicUsize::new(0),
            refreshes: AtomicUsize::new(0),
        }
    }

    pub(super) fn app_id(&self) -> u64 {
        self.app_id
    }

    pub(super) fn opened(&self) -> usize {
        self.opened.load(Ordering::Acquire)
    }

    pub(super) fn live(&self) -> usize {
        self.live.load(Ordering::Acquire)
    }

    pub(super) fn encoded(&self) -> u64 {
        self.encoded.load(Ordering::Acquire)
    }

    pub(super) fn source(
        self: &Arc<Self>,
    ) -> Box<dyn WindowSource<Image = (), Encoded = AccessUnit> + Send> {
        self.opened.fetch_add(1, Ordering::AcqRel);
        self.live.fetch_add(1, Ordering::AcqRel);
        let format = StreamFormat::new(60_000, 6_000, false)
            .and_then(|format| {
                format.with_window(WindowFormat {
                    x: if self.app_id == 42 { 0 } else { 640 },
                    y: 0,
                    width: 640,
                    height: 480,
                    scale_pct: 100,
                    video_width: 640,
                    video_height: 480,
                    format: 1,
                    colorspace: 0,
                    hdr: false,
                    packing: 0,
                    full_range: false,
                })
            })
            .expect("valid synthetic window format");
        Box::new(SyntheticWindow {
            state: self.clone(),
            format,
            last_frame: Instant::now() - Duration::from_secs(1),
            repaint: false,
        })
    }
}

struct SyntheticWindow {
    state: Arc<SyntheticVideo>,
    format: StreamFormat,
    last_frame: Instant,
    repaint: bool,
}

impl Drop for SyntheticWindow {
    fn drop(&mut self) {
        self.state.live.fetch_sub(1, Ordering::AcqRel);
    }
}

impl WindowSource for SyntheticWindow {
    type Image = ();
    type Encoded = AccessUnit;

    fn stream_format(&self) -> std::result::Result<StreamFormat, ProviderError> {
        Ok(self.format)
    }

    fn application_id(&self) -> Option<u64> {
        Some(self.state.app_id)
    }

    fn recheck(&mut self) -> std::result::Result<(), ProviderError> {
        if self.state.closed.load(Ordering::Acquire) {
            Err(ProviderError::Unavailable)
        } else {
            Ok(())
        }
    }

    fn capture_lead(&self) -> Duration {
        if !self.state.still {
            return Duration::ZERO;
        }
        // Model a pre-join WGC picture with a scanout timestamp slightly
        // after subscription. Only an explicit refresh draws a fresh frame.
        *self.state.buffered.lock().unwrap() = Some(Instant::now() + Duration::from_millis(5));
        Duration::from_millis(25)
    }

    fn refresh_capture(&mut self) -> std::result::Result<(), ProviderError> {
        self.state.refreshes.fetch_add(1, Ordering::AcqRel);
        self.repaint = true;
        Ok(())
    }

    fn acquire(&mut self) -> std::result::Result<Option<(Instant, ())>, ProviderError> {
        self.recheck()?;
        let now = Instant::now();
        if self.state.still {
            let mut buffered = self.state.buffered.lock().unwrap();
            if let Some(at) = *buffered {
                if now < at {
                    return Ok(None);
                }
                *buffered = None;
                self.state.pre_join_samples.fetch_add(1, Ordering::AcqRel);
                return Ok(Some((at, ())));
            }
            return Ok(std::mem::take(&mut self.repaint).then_some((now, ())));
        }
        if now.saturating_duration_since(self.last_frame) < Duration::from_millis(5) {
            return Ok(None);
        }
        self.last_frame = now;
        Ok(Some((now, ())))
    }

    fn encode(
        &mut self,
        (): (),
        _request_key: bool,
        _bitrate_kbps: u32,
    ) -> std::result::Result<Output<AccessUnit>, ProviderError> {
        let number = self.state.encoded.fetch_add(1, Ordering::AcqRel) + 1;
        let mut bytes = vec![
            0, 0, 0, 1, 0x67, 0x42, 0, 0x1e, 0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80, 0, 0, 0, 1, 0x65,
        ];
        bytes.resize(2048, 0xab);
        bytes[512..536].copy_from_slice(format!("rl-frame{number:016x}").as_bytes());
        Ok(Output::Whole {
            data: AccessUnit { bytes, idr: true },
            independent: true,
        })
    }

    fn poll(&mut self) -> std::result::Result<Output<AccessUnit>, ProviderError> {
        Ok(Output::Pending)
    }
}

struct VideoFrame {
    key: SurfaceKey,
    number: u64,
}

struct WorkClient {
    channels: Channels,
    windows: WindowController,
    stamp: FrameStamp,
    video: Option<work_video::Video>,
    started: Instant,
}

/// Keep reading the live socket while the other client generates its identity,
/// negotiates TLS, or completes ICE. A real Nightjar client pumps these frames
/// continuously. Leaving them unread can fill the TCP window during setup.
struct Receiving {
    stop: std::sync::mpsc::Sender<()>,
    reader: std::thread::JoinHandle<anyhow::Result<WorkClient>>,
}

impl Receiving {
    fn finish(self) -> WorkClient {
        drop(self.stop);
        self.reader
            .join()
            .expect("video reader exited")
            .expect("the background client stayed connected")
    }
}

impl WorkClient {
    fn connect(
        h: &butterpollo_stream::state::Shared,
        ticket: &wire::AttachmentTicket,
        identity: &Identity,
    ) -> anyhow::Result<Self> {
        let identity = ClientIdentity::from_pem(
            "work-test-client",
            &identity.certificate,
            &identity.private_pem,
        )?;
        let scope = Scope {
            presentation: PresentationId::new(1),
            role: match ticket.role {
                wire::WorkRole::Control => Role::Control,
                wire::WorkRole::Viewer => Role::Viewer,
                wire::WorkRole::Unknown => anyhow::bail!("unknown test ticket role"),
            },
        };
        let mut windows = WindowController::new();
        windows.negotiate(WorkOffer::Compatible);
        let req = windows.begin_attach(scope).expect("attach").request;
        windows
            .receive_attachment(AttachmentResponse {
                request: req.request,
                selection_revision: req.selection_revision,
                result: AttachmentResult::Affirmative {
                    generation: ticket.generation,
                    isolation_verified: true,
                    scope,
                },
            })
            .expect("attach ticket");
        let stamp = FrameStamp {
            generation: ticket.generation,
            selection_revision: req.selection_revision,
            presentation: scope.presentation,
        };
        let config = WorkTlsConfig::new(
            "127.0.0.1",
            ticket.work_port,
            h.identity.der.clone(),
            identity,
            ticket.attachment_token.clone(),
            ticket.generation,
            scope.role,
        );
        let channels = connect(&config, &windows, stamp)?;
        Ok(Self {
            channels,
            windows,
            stamp,
            video: None,
            started: Instant::now(),
        })
    }

    fn subscribe_video(&mut self, revision: u64) -> anyhow::Result<SurfaceKey> {
        let tracks = self.subscribe_tracks(revision)?;
        anyhow::ensure!(tracks.len() == 1, "expected one pinned source");
        Ok(tracks[0])
    }

    fn subscribe_tracks(&mut self, revision: u64) -> anyhow::Result<Vec<SurfaceKey>> {
        let pending = work_video::Pending::new(&mut self.windows, self.stamp, revision)
            .expect("reserve the attached presentation");
        let transport = self.channels.transport();
        let (negotiation, request) = pending
            .negotiate(
                &self.windows,
                transport.binding().expect("connected"),
                false,
            )
            .expect("negotiate video");
        transport.send(&request).expect("send video request");
        let deadline = Instant::now() + Duration::from_secs(5);
        let reply = loop {
            let record = transport.receive().map_err(|error| {
                anyhow::anyhow!(
                    "video reply for {:?} revision {revision} after {:?}: {error:?}",
                    self.windows.session().scope().map(|scope| scope.role),
                    self.started.elapsed()
                )
            })?;
            if record.starts_with(b"RWBN") {
                break record;
            }
            // A renewal can race video packets already on the old route.
            anyhow::ensure!(revision > 1 && record.starts_with(b"RWVD"));
            anyhow::ensure!(Instant::now() < deadline, "video renewal timed out");
        };
        let (video, _) = negotiation
            .accept(
                &mut self.windows,
                transport.binding().expect("connected"),
                &reply,
            )
            .expect("authenticate the video reply");
        self.video = Some(video);
        let snapshot = self.windows.snapshot().expect("approved layout");
        Ok(snapshot.surfaces.iter().map(|s| s.key).collect())
    }

    fn frame_on(&mut self, target: SurfaceKey, after: u64) -> u64 {
        let limit = Instant::now() + Duration::from_secs(5);
        loop {
            let frame = self
                .next_video(0, limit.saturating_duration_since(Instant::now()))
                .unwrap();
            if frame.key == target && frame.number > after {
                return frame.number;
            }
        }
    }

    fn keep_receiving(mut self) -> Receiving {
        let (stop, signal) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            while matches!(signal.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)) {
                self.poll_video()?;
            }
            Ok(self)
        });
        Receiving { stop, reader }
    }

    fn next_video(&mut self, after: u64, timeout: Duration) -> anyhow::Result<VideoFrame> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(frame) = self.poll_video()?
                && frame.number > after
            {
                return Ok(frame);
            }
        }
        anyhow::bail!("timed out waiting for a newly captured picture after {after}")
    }

    /// The routing header alone proves neither successful decryption nor a
    /// new capture. Require Nightjar to assemble and authenticate the complete
    /// frame and read the counter embedded by the synthetic encoder.
    fn poll_video(&mut self) -> anyhow::Result<Option<VideoFrame>> {
        let Some(event) = self
            .channels
            .receive(&mut self.windows, None, |r, _| Ok(r), false)
            .map_err(|error| anyhow::anyhow!("video transport ended: {error:?}"))?
        else {
            std::thread::sleep(Duration::from_millis(2));
            return Ok(None);
        };
        let Event::Other(record) = event else {
            return Ok(None);
        };
        anyhow::ensure!(record.len() > 32 && record.starts_with(b"RWVD\x01\0\0\0"));
        let field = |pos: usize| u64::from_le_bytes(record[pos..pos + 8].try_into().unwrap());
        anyhow::ensure!(field(8) == self.stamp.generation);
        let key = SurfaceKey::new(WindowId::new(field(16)), Incarnation::new(field(24)));
        let video = self.video.as_mut().expect("subscribed");
        let received = video
            .receive(
                &self.windows,
                key,
                &record[32..],
                self.started.elapsed().as_micros() as u64,
            )
            .expect("authenticate the selected video packet");
        let Some(picture) = received.picture else {
            return Ok(None);
        };
        let mut number = None;
        video
            .present(&mut self.windows, picture, |track, frame| {
                assert_eq!(
                    (key.window.raw(), key.incarnation.raw()),
                    (track.window, track.incarnation)
                );
                let Some(marker) = frame
                    .data()
                    .windows(24)
                    .find(|bytes| bytes.starts_with(b"rl-frame"))
                else {
                    return false;
                };
                number = std::str::from_utf8(&marker[8..])
                    .ok()
                    .and_then(|s| u64::from_str_radix(s, 16).ok());
                number.is_some()
            })
            .expect("present a complete synthetic frame");
        Ok(number.map(|number| VideoFrame { key, number }))
    }
}

fn setup_video_stub(videos: Vec<Arc<SyntheticVideo>>) -> (Setup, Arc<Stub>) {
    let s = Setup::with(VIEW_BIT);
    let fail_next_prepare = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut stub = Stub::new(false, true, fail_next_prepare);
    stub.videos = videos;
    let services = Arc::new(stub);
    let bind = || TcpListener::bind("127.0.0.1:0").unwrap();
    WorkstationRuntime::register_test(s.host(), &evidence(1), services.clone(), bind(), Desktop)
        .unwrap();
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
                    require_approval: false,
                    ..Default::default()
                },
            },
        )
        .unwrap();
    (s, services)
}

async fn start_video_controller(s: &Setup) -> wire::AttachmentTicket {
    let reply = post_json(
        s,
        &s.connection,
        wire::SESSION_PATH,
        session_body("", 1, 0, 0, json!({"action":"start"})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["result"], "ticket");
    serde_json::from_value(reply.json()["ticket"].clone()).unwrap()
}

fn add_paired_viewer(s: &Setup, name: &str, uuid: &str) -> (Connection, Identity) {
    let identity = super::unused_test_identity(s.host());
    let client = Client {
        name: name.into(),
        cert: identity.certificate.clone(),
        uuid: uuid.into(),
        perm: VIEW_BIT,
        enabled: true,
        extra: Default::default(),
    };
    s.host()
        .paired
        .write()
        .unwrap()
        .add(&s.host().paired_path, client)
        .unwrap();
    let connection = Connection {
        certificate: Some(identity.der.clone()),
        ..s.f.connection(true)
    };
    (connection, identity)
}

fn grant_viewer(s: &Setup, name: &str) -> String {
    let roster = s.host().paired.read().unwrap();
    let snapshot = s.host().work_access.snapshot(&roster.clients).unwrap();
    let id = snapshot
        .devices
        .iter()
        .find(|device| device.name == name)
        .unwrap()
        .id
        .clone();
    s.host()
        .work_access
        .update(
            &roster.clients,
            host::access::Update::Grant {
                expected_revision: snapshot.revision,
                id: id.clone(),
                grant: host::access::Grant::view_only(),
            },
        )
        .unwrap();
    id
}

async fn join_viewer(
    s: &Setup,
    owner_ticket: &wire::AttachmentTicket,
) -> (WorkClient, wire::AttachmentTicket, Connection) {
    let (viewer_connection, viewer_identity) =
        add_paired_viewer(s, "Paired viewer", "paired-viewer");
    let key = grant_viewer(s, "Paired viewer");
    let invited = post_json(
        s,
        &s.connection,
        wire::VIEWERS_PATH,
        request(owner_ticket, 2, json!({"op":"invite","device":key})),
    )
    .await;
    assert_eq!(invited.status, StatusCode::OK, "{}", invited.text());
    let revision = invited.json()["revision"].as_u64().unwrap();
    let joined = post_json(
        s,
        &viewer_connection,
        wire::SESSION_PATH,
        session_body(
            "",
            1,
            owner_ticket.generation,
            revision,
            json!({"action":"watch"}),
        ),
    )
    .await;
    assert_eq!(joined.status, StatusCode::OK, "{}", joined.text());
    let viewer_ticket: wire::AttachmentTicket =
        serde_json::from_value(joined.json()["ticket"].clone()).unwrap();
    assert_eq!(viewer_ticket.role, wire::WorkRole::Viewer);
    assert!(viewer_ticket.resume_binding.is_none());
    assert_ne!(
        viewer_ticket.attachment_token,
        owner_ticket.attachment_token
    );

    let viewer = WorkClient::connect(s.host(), &viewer_ticket, &viewer_identity).unwrap();
    (viewer, viewer_ticket, viewer_connection)
}

#[tokio::test]
async fn paired_native_viewer_receives_synthetic_frames_and_survives_controller_loss() {
    let video = Arc::new(SyntheticVideo::new(42));
    let (s, _services) = setup_video_stub(vec![video.clone()]);
    let owner_ticket = start_video_controller(&s).await;
    let owner_identity = s.host().identity.clone();

    let mut controller = WorkClient::connect(s.host(), &owner_ticket, &owner_identity).unwrap();
    let controller_track = controller.subscribe_video(1).unwrap();
    let first = controller.next_video(0, Duration::from_secs(5)).unwrap();
    assert_eq!(controller_track, first.key);
    assert!(first.number >= 1);
    assert_eq!(video.opened(), 1);
    assert_eq!(video.live(), 1);

    let controller = controller.keep_receiving();
    let (mut viewer, viewer_ticket, viewer_connection) = join_viewer(&s, &owner_ticket).await;
    let viewer_track = viewer.subscribe_video(1).unwrap();
    // Both subscriptions use the same capture but receive distinct surface
    // keys. The viewer must never inherit the controller's input route.
    assert_ne!(viewer_track, controller_track);
    assert_eq!(video.opened(), 1, "the viewer must join the pinned feed");
    assert_eq!(video.live(), 1);
    let last = viewer.next_video(0, Duration::from_secs(5)).unwrap();
    assert_eq!(last.key, viewer_track);
    let next = viewer
        .next_video(last.number, Duration::from_secs(5))
        .unwrap();
    assert!(next.number > last.number);
    let viewer = viewer.keep_receiving();

    // A paired viewer is never granted controller authority or input.
    let status = call(&s, &viewer_connection, "GET", wire::STATUS_PATH, b"").await;
    assert_eq!(status.status, StatusCode::OK);
    assert_eq!(status.json()["caller"]["role"], "viewer");
    assert_eq!(status.json()["caller"]["control"], false);
    post_json(
        &s,
        &viewer_connection,
        wire::MANAGE_PATH,
        request(&viewer_ticket, 2, json!({"op":"list_processes"})),
    )
    .await
    .assert_error(403, "permission_required");
    post_json(
        &s,
        &viewer_connection,
        wire::VIEWERS_PATH,
        request(
            &viewer_ticket,
            3,
            json!({"op":"invite","device":"paired-viewer"}),
        ),
    )
    .await
    .assert_error(403, "permission_required");

    // Losing only the controller transport leaves the viewer's frames advancing.
    let encoded_before_loss = video.encoded();
    drop(controller.finish());
    let after_loss = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
                .await
                .json();
            if status["controller"].is_null()
                && status["viewers"]
                    .as_array()
                    .is_some_and(|viewers| viewers.iter().any(|v| v["device"] == "Paired viewer"))
            {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("host kept the viewer after controller transport loss");
    assert_eq!(after_loss["phase"], "active");
    assert_eq!(video.live(), 1);
    // Exclude the entire backlog, including packets still in the kernel.
    // The marker is generated before encoding, inside the authenticated frame.
    let mut viewer = viewer.finish();
    let cutoff = video.encoded();
    let next = viewer
        .next_video(cutoff, Duration::from_secs(5))
        .expect("viewer kept receiving frames after controller loss");
    assert_eq!(next.key, viewer_track);
    assert!(next.number > cutoff);
    let later = viewer
        .next_video(next.number, Duration::from_secs(5))
        .expect("viewer frames continued advancing after controller loss");
    assert_eq!(later.key, viewer_track);
    assert!(later.number > next.number);
    assert!(video.encoded() > encoded_before_loss);
    let renewed = viewer.subscribe_video(2).expect("request a fresh keyframe");
    assert_ne!(renewed, viewer_track);
    let recovered = viewer
        .next_video(video.encoded(), Duration::from_secs(5))
        .unwrap();
    assert_eq!(recovered.key, renewed);
    assert_eq!(video.opened(), 1);
    assert_eq!(video.live(), 1);

    // The viewer's own transport loss retires its attachment and the feed.
    drop(viewer);
    let detached = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
                .await
                .json();
            if status["phase"] == "detached"
                && status["viewers"]
                    .as_array()
                    .is_some_and(|viewers| viewers.is_empty())
            {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("viewer disconnect cleaned up the shared session");
    assert!(detached["controller"].is_null());
    tokio::time::timeout(Duration::from_secs(10), async {
        while video.live() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("last viewer disconnect released the synthetic feed");
    assert_eq!(video.live(), 0);
    assert_eq!(video.opened(), 1);
    let stale = post_json(
        &s,
        &viewer_connection,
        wire::APPS_PATH,
        request(&viewer_ticket, 4, json!({"op":"list"})),
    )
    .await;
    assert!(
        stale.status == StatusCode::CONFLICT || stale.status == StatusCode::FORBIDDEN,
        "{}",
        stale.text()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_viewer_of_static_window_waits_for_a_fresh_capture_without_reopening() {
    let video = Arc::new(SyntheticVideo {
        still: true,
        ..SyntheticVideo::new(42)
    });
    let (s, _services) = setup_video_stub(vec![video.clone()]);
    let ticket = start_video_controller(&s).await;
    let mut controller = WorkClient::connect(s.host(), &ticket, &s.host().identity).unwrap();
    let first = controller.subscribe_video(1).unwrap();
    assert_eq!(controller.frame_on(first, 0), 1);
    assert_eq!(video.pre_join_samples.load(Ordering::Acquire), 1);
    assert_eq!(video.refreshes.load(Ordering::Acquire), 1);
    let (mut viewer, _, _) = join_viewer(&s, &ticket).await;
    let second = viewer.subscribe_video(1).unwrap();
    assert_eq!(viewer.frame_on(second, 0), 2);
    assert_eq!(controller.frame_on(first, 1), 2);
    assert_eq!(video.pre_join_samples.load(Ordering::Acquire), 2);
    assert_eq!(video.refreshes.load(Ordering::Acquire), 2);
    assert_eq!(video.encoded(), 2);
    assert_eq!(video.opened(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn viewer_keeps_the_second_window_and_can_renew_when_the_first_closes_after_owner_loss() {
    let first = Arc::new(SyntheticVideo::new(42));
    let second = Arc::new(SyntheticVideo::new(43));
    let (s, _services) = setup_video_stub(vec![first.clone(), second.clone()]);
    let ticket = start_video_controller(&s).await;
    let mut controller = WorkClient::connect(s.host(), &ticket, &s.host().identity).unwrap();
    let tracks = controller.subscribe_tracks(1).unwrap();
    assert_eq!(tracks.len(), 2);
    for track in tracks {
        controller.frame_on(track, 0);
    }
    let controller = controller.keep_receiving();
    let (mut viewer, _, _) = join_viewer(&s, &ticket).await;
    let tracks = viewer.subscribe_tracks(1).unwrap();
    assert_eq!(tracks.len(), 2);
    for &track in &tracks {
        viewer.frame_on(track, 0);
    }
    let viewer = viewer.keep_receiving();
    drop(controller.finish());
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let status = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"")
                .await
                .json();
            if status["controller"].is_null() && status["phase"] == "active" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("publisher left while the paired viewer remained");
    // Make sure the new driver really took over before retiring its first source.
    let mut viewer = viewer.finish();
    viewer.frame_on(tracks[1], second.encoded());
    first.closed.store(true, Ordering::Release);
    tokio::time::timeout(Duration::from_secs(10), async {
        while first.live() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("only the closed window was retired");
    let last = viewer.frame_on(tracks[1], second.encoded());
    let renewed = viewer.subscribe_video(2).unwrap();
    assert_ne!(renewed, tracks[1]);
    assert!(viewer.frame_on(renewed, last) > last);
    assert_eq!((first.live(), second.live()), (0, 1));
    assert_eq!((first.opened(), second.opened()), (1, 1));
    drop(viewer);
    tokio::time::timeout(Duration::from_secs(10), async {
        while second.live() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("remaining window released on final disconnect");
}
