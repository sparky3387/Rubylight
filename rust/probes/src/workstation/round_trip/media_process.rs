//! Exercise the real two-ended video protocol with separate OS processes.
//! Only the anonymous local transport, app pixels and Windows evidence are
//! fixtures. There is no filesystem socket or TCP listener. The optional
//! pixel check uses a local software encoder and decoder on generated colors.

#[path = "media_process/game.rs"]
mod game;
#[path = "media_process/input.rs"]
mod input;
#[path = "media_process/pacing.rs"]
mod pacing;
#[path = "media_process/video.rs"]
mod video;

trait RunDue {
    fn run_due(
        &mut self,
        host: &mut super::TestHost,
    ) -> Result<bool, host::provider::CoordinatorError>;
}

impl<S: WindowSource> RunDue for host::presentation::feed::Feed<S> {
    fn run_due(
        &mut self,
        host: &mut super::TestHost,
    ) -> Result<bool, host::provider::CoordinatorError> {
        let tick = self.tick(host, self.next_tick()?, Default::default())?;
        Ok(tick.state == host::presentation::feed::TickState::Picture)
    }
}

use super::super::{VideoEvent, VideoPacketizer, video_receiver};
use super::{
    AttachRequest, Calls, DeferredWindow, DeviceSession, LocalPipe, Platform, Role, connected, host,
};
use host::{
    presentation::{
        bridge::{ApplicationLease, Applications, ApprovalScope, Binding, Port, Selection, Worker},
        feed::{InputTarget, Output, TargetObservation, WindowSource},
    },
    provider::ProviderError,
    supervisor::{
        Application, LaunchBackend, LaunchQueue, LaunchReply, LaunchRequest, VideoLauncher,
        WorkerHandler,
    },
};
use std::{
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

const CHILD_FLAG: &str = "RUBYLIGHT_TEST_WORKER_VIDEO";
const FRAME_LEN: usize = 141_000;

#[cfg(target_os = "linux")]
#[path = "media_process/datagram.rs"]
mod transport;
#[cfg(windows)]
#[path = "media_process/pipe.rs"]
mod transport;
use transport::{Bootstrap, Socket};

#[derive(Default)]
struct TestOffers(Applications<u8, u8>);

impl TestOffers {
    fn offer(
        &mut self,
        generation: u64,
        scope: ApprovalScope,
        marker: u8,
    ) -> Result<Selection, ProviderError> {
        let application = Application {
            id: u64::from(marker),
            reopen: None,
        };
        self.0.remove(application.id);
        self.0
            .register(generation, application, u32::from(marker), marker)?;
        self.0
            .select(generation, scope, application, |target| Ok(*target))
    }
}

struct Start {
    socket: Bootstrap,
    lease: Arc<OnceLock<ApplicationLease>>,
}

#[derive(Default)]
pub(super) struct Setup {
    provisioned: AtomicBool,
    offers: Mutex<TestOffers>,
    pending: Mutex<LaunchQueue<(u64, Application)>>,
    preparations: AtomicU32,
    starts: AtomicU32,
    game_marker: Mutex<Option<u8>>,
    lose_start_reply: AtomicBool,
    cancellations: AtomicU32,
    selections: AtomicU32,
    bindings: AtomicU32,
    bootstrap: Mutex<Option<Start>>,
    corrupt: AtomicBool,
    lose_input_reply: AtomicBool,
    on_checked: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    replace_display_on_match: AtomicBool,
    pictures: AtomicU32,
    reaped: AtomicU32,
}

// Model one approved local app. The process fixture launches only the
// existing synthetic video producer when a window is actually selected.
impl LaunchBackend<()> for &Setup {
    type Prepared = (u64, Application);
    fn prepare(
        &mut self,
        _: &(),
        generation: u64,
        app: Application,
    ) -> Result<Self::Prepared, ProviderError> {
        if !self.provisioned.load(SeqCst)
            || app.id != 45
            || app.reopen.is_some()
            || self.offers.lock().unwrap().0.target(app.id).is_some()
        {
            return Err(ProviderError::Unavailable);
        }
        self.preparations.fetch_add(1, SeqCst);
        Ok((generation, app))
    }

    fn start(
        &mut self,
        _: &(),
        (generation, app): Self::Prepared,
        until: Instant,
    ) -> Result<(), ProviderError> {
        assert!(self.provisioned.load(SeqCst));
        assert!(Instant::now() < until);
        self.offers.lock().unwrap().0.register(
            generation,
            app,
            78,
            self.game_marker.lock().unwrap().unwrap_or(66),
        )?;
        self.starts.fetch_add(1, SeqCst);
        if self.lose_start_reply.swap(false, SeqCst) {
            return Err(ProviderError::Unavailable);
        }
        Ok(())
    }
}

impl WorkerHandler<()> for &Setup {
    fn provision(
        &mut self,
        _: &(),
        approval: host::supervisor::Provision,
    ) -> Result<(), ProviderError> {
        let (id, handle, fingerprint, video) = approval.into_parts();
        assert_eq!((id, handle, fingerprint), (45, 12, [22; 32]));
        let (negotiated, config) = video.expand().unwrap();
        assert!(negotiated.whole_frames);
        assert_eq!(
            config.values.get("encoder").map(String::as_str),
            Some("qsv")
        );
        assert!(!self.provisioned.swap(true, SeqCst));
        Ok(())
    }

    fn withdraw(&mut self, _: &(), id: u64) -> Result<(), ProviderError> {
        assert_eq!(id, 45);
        assert!(self.provisioned.swap(false, SeqCst));
        self.pending.lock().unwrap().withdraw(id);
        self.offers.lock().unwrap().0.withdraw(id);
        Ok(())
    }

    fn launch(
        &mut self,
        worker: &(),
        generation: u64,
        request: LaunchRequest,
    ) -> Result<LaunchReply, ProviderError> {
        let reply = self
            .pending
            .lock()
            .unwrap()
            .dispatch(&mut *self, worker, generation, request)?;
        if matches!(reply, LaunchReply::Cancelled { .. }) {
            self.cancellations.fetch_add(1, SeqCst);
        }
        Ok(reply)
    }

    fn select(
        &mut self,
        _: &(),
        generation: u64,
        scope: ApprovalScope,
        application: Application,
    ) -> Result<Selection, ProviderError> {
        self.selections.fetch_add(1, SeqCst);
        self.offers
            .lock()
            .unwrap()
            .0
            .select(generation, scope, application, |t| Ok(*t))
    }

    fn bind(&mut self, _: &(), binding: Binding) -> Result<(), ProviderError> {
        let start = self.bootstrap.lock().unwrap().take().unwrap();
        let (lease, marker) = self.offers.lock().unwrap().0.claim(binding.selection())?;
        lease.recheck()?;
        assert!(start.lease.set(lease).is_ok());
        self.bindings.fetch_add(1, SeqCst);
        let data = serde_json::to_vec(&(binding.selection(), binding.pipe_id(), marker)).unwrap();
        start.socket.setup(&data);
        Ok(())
    }
}

pub(super) struct Peer {
    child: Child,
    socket: Socket,
    calls: Arc<Calls>,
    lease: Arc<OnceLock<ApplicationLease>>,
}

impl Port for Peer {
    fn try_send(&mut self, data: &[u8]) -> Result<bool, ProviderError> {
        self.lease
            .get()
            .ok_or(ProviderError::Unavailable)?
            .recheck()?;
        self.socket.try_send(data)
    }
    fn try_receive(&mut self) -> Result<Option<Vec<u8>>, ProviderError> {
        self.lease
            .get()
            .ok_or(ProviderError::Unavailable)?
            .recheck()?;
        let Some(mut data) = self.socket.try_receive()? else {
            // Unix datagrams do not report EOF when the other worker exits.
            // Once its reply queue is empty, model a broken pipe immediately
            // so a healthy sibling can still acknowledge input release.
            #[cfg(target_os = "linux")]
            if self
                .child
                .try_wait()
                .map_err(|_| ProviderError::Unavailable)?
                .is_some()
            {
                return Err(ProviderError::Unavailable);
            }
            return Ok(None);
        };
        if data.starts_with(b"RLPF") {
            let count = self.calls.media.pictures.fetch_add(1, SeqCst);
            if count % 3 == 1 && self.calls.media.corrupt.swap(false, SeqCst) {
                *data.last_mut().unwrap() ^= 1;
            }
        } else if let Some(callback) = self.calls.media.on_checked.lock().unwrap().take() {
            let reply: serde_json::Value = serde_json::from_slice(&data).unwrap();
            assert_eq!(reply["body"]["status"], "checked");
            callback();
        } else if self.calls.media.lose_input_reply.load(SeqCst) {
            let reply: serde_json::Value = serde_json::from_slice(&data).unwrap();
            if matches!(
                reply["body"]["status"].as_str(),
                Some("input_result" | "input_closed" | "input_status")
            ) {
                self.calls.media.lose_input_reply.store(false, SeqCst);
                return Err(ProviderError::Unavailable);
            }
        } else if self.calls.media.replace_display_on_match.load(SeqCst) {
            // Replace the display after the worker's foreground check or
            // accepted event, before the host can use the reply.
            let reply: serde_json::Value = serde_json::from_slice(&data).unwrap();
            if (reply["body"]["status"] == "target_observed"
                && reply["body"]["observation"] == "matched")
                || (reply["body"]["status"] == "input_result" && reply["body"]["delivered"] == true)
            {
                self.calls.display_replaced.store(true, SeqCst);
            }
        }
        Ok(Some(data))
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        // Simulate peer closure with an invalid empty message. Always reap
        // only this fixture child, including on an assertion failure.
        self.socket.close();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if let Ok(Some(exit)) = self.child.try_wait() {
                if exit.success() {
                    self.calls.media.reaped.fetch_add(1, SeqCst);
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl VideoLauncher for Platform {
    type Media = Peer;
    fn prepare_media(&self, worker: &LocalPipe) -> Result<(Peer, String), ProviderError> {
        assert!(worker.0 == Role::Worker);
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "round_trip::desktop::media_process::video_worker_process",
            ])
            .env(CHILD_FLAG, "1")
            .stdout(Stdio::null());
        let (process, socket, bootstrap) = transport::spawn(command);
        assert_ne!(process.id(), std::process::id());
        let lease = Arc::new(OnceLock::new());
        *self.0.media.bootstrap.lock().unwrap() = Some(Start {
            socket: bootstrap,
            lease: lease.clone(),
        });
        let pipe = format!("d5a74a71-bbe1-4810-a908-{:012x}", process.id());
        Ok((
            Peer {
                child: process,
                socket,
                calls: self.0.clone(),
                lease,
            },
            pipe,
        ))
    }

    fn verify_media(&self, worker: &LocalPipe, peer: &Peer) -> Result<(), ProviderError> {
        assert!(worker.0 == Role::Worker && Arc::ptr_eq(&peer.calls, &worker.2));
        assert!(self.0.media.bootstrap.lock().unwrap().is_none());
        Ok(())
    }
}

// The same test binary doubles as the child. In a normal suite run the test
// itself drives the parent half, so a missing child invocation cannot pass.
#[test]
fn video_worker_process() {
    if std::env::var_os(CHILD_FLAG).is_some() {
        run_child();
    } else {
        run_parent();
    }
}

fn run_child() {
    let Some((socket, setup)) = transport::inherit() else {
        return;
    };
    let (selection, id, marker): (Selection, String, u8) = serde_json::from_slice(&setup).unwrap();
    let pipe = hex::decode(id.replace('-', ""))
        .unwrap()
        .try_into()
        .unwrap();
    let binding = Binding::new(1, selection, pipe).unwrap();
    let mut worker = Worker::new(
        socket,
        binding,
        LargeWindow {
            video: DeferredWindow::new(marker),
            input: Arc::default(),
            captured: [0; 5],
            acquired: 0,
            lose_after_check: false,
            topology_reads: 0,
        },
    )
    .unwrap();
    while worker.pump().is_ok_and(|served| served) {}
}

struct LargeWindow {
    video: DeferredWindow,
    input: Arc<input::Synthetic>,
    captured: [u8; 5],
    acquired: usize,
    lose_after_check: bool,
    topology_reads: usize,
}
impl WindowSource for LargeWindow {
    type Image = u8;
    type Encoded = Vec<u8>;
    fn game_audio(
        &mut self,
        format: host::game::audio::Format,
    ) -> Result<Option<host::game::audio::Packet>, ProviderError> {
        if !matches!(
            self.video.marker,
            66 | game::LOSS_DURING_AUDIO | game::LOSS_DURING_VIDEO | game::LOSS_AFTER_AUDIO
        ) || format.high_quality()
        {
            return Err(ProviderError::Unavailable);
        }
        let packet = format.packet(Instant::now(), game::tone(format.packet_ms()))?;
        if self.video.marker == game::LOSS_DURING_AUDIO {
            // Same observable loss as a device event while encoding Opus.
            self.video.alive.store(false, SeqCst);
        }
        self.lose_after_check = self.video.marker == game::LOSS_AFTER_AUDIO;
        Ok(Some(packet))
    }
    fn workspace_displays(
        &mut self,
    ) -> Result<host::presentation::feed::video::Topology, ProviderError> {
        use host::presentation::feed::video::{Display, Topology};
        use nightjar_policy::http::native_api::workspace::Layout;
        self.topology_reads += 1;
        let mut main = Layout::single_display(1920, 1080).displays[0];
        main.scale_pct = if self.video.marker == 117 { 100 } else { 200 };
        let other = Display {
            id: 2,
            x: -1280,
            width: 1280,
            primary: false,
            ..main
        };
        // One worker starts without the second monitor. Another loses
        // it during the final check. Neither changes its own window.
        let mut displays = vec![main];
        let missing = match self.video.marker {
            119 => true,
            116 => self.topology_reads > 1,
            115 => self.acquired >= 3, // Loss after the first delivered frame.
            _ => false,
        };
        if !missing {
            displays.push(other);
        }
        if self.video.marker == 118 {
            displays.reverse();
        }
        Topology::new(&displays).map_err(|_| ProviderError::Unavailable)
    }
    fn stream_format(&self) -> Result<host::presentation::feed::StreamFormat, ProviderError> {
        let rate = if self.video.marker == 126 {
            59_940
        } else {
            60_000
        };
        use host::presentation::feed::{StreamFormat, video::WindowFormat};
        if matches!(self.video.marker, 66 | game::LOSS_DURING_AUDIO | game::LOSS_DURING_VIDEO | game::LOSS_AFTER_AUDIO | 109..=111 | 114..=121 | 127)
        {
            let video = butterpollo_media_policy::rtsp::Negotiated {
                width: 1280,
                height: 720,
                whole_frames: true,
                bitrate_kbps: 6000,
                fps: 60,
                ..Default::default()
            };
            let origin = if self.video.marker == 118 {
                (-1280, 0)
            } else {
                (100, 80)
            };
            StreamFormat::new(rate, 6000, false)?.with_window(WindowFormat::from_negotiated(
                &video,
                origin,
                (1280, 720),
                192,
            )?)
        } else {
            StreamFormat::new(rate, 6000, true)
        }
    }
    fn recheck(&mut self) -> Result<(), ProviderError> {
        self.video.recheck()?;
        if self.lose_after_check {
            // The last worker check succeeded, then a notification arrived
            // while the completed audio was on its way back to the host.
            self.video.alive.store(false, SeqCst);
        }
        Ok(())
    }
    fn open_input(
        &mut self,
    ) -> Result<Option<Box<dyn host::presentation::feed::input::Endpoint>>, ProviderError> {
        Ok(self.input.endpoint(self.video.marker))
    }
    fn observe_target(&mut self, target: InputTarget) -> Result<TargetObservation, ProviderError> {
        self.input.observe(self.video.marker);
        // Two separate controls in the same root. Other pixels simulate a
        // foreground overlay. This fixture injects nothing.
        Ok(match target {
            InputTarget::Keyboard {}
            | InputTarget::Pointer {
                x: 640 | 800,
                y: 360,
            } => TargetObservation::Matched,
            _ => TargetObservation::Unconfirmed,
        })
    }
    fn pin_target(
        &mut self,
        target: InputTarget,
    ) -> Result<Option<host::presentation::feed::TargetPin>, ProviderError> {
        if self.observe_target(target)? != TargetObservation::Matched {
            return Ok(None);
        }
        Ok(Some(self.input.pin(target)))
    }
    fn acquire(&mut self) -> Result<Option<(Instant, u8)>, ProviderError> {
        // A release between submission and completion must not rewrite
        // a picture that has already been captured.
        self.acquired += 1;
        if self.video.marker == 126 && (3..=4).contains(&self.acquired) {
            return Ok(None);
        }
        self.captured = self.input.snapshot(self.video.marker);
        self.video.acquire()
    }
    fn encode(
        &mut self,
        image: u8,
        key: bool,
        bitrate: u32,
    ) -> Result<Output<Vec<u8>>, ProviderError> {
        if matches!(self.video.marker, 120 | 121) {
            assert_eq!(image, self.video.marker);
            return Ok(Output::Whole {
                data: video::color_picture(image, key),
                independent: key,
            });
        }
        if self.video.marker == 124 {
            // Synchronous output exercises the no-poll path used by Quick Sync.
            assert!(key);
            assert_eq!(image, 124);
            return Ok(Output::Whole {
                data: bitrate.to_le_bytes().to_vec(),
                independent: true,
            });
        }
        if matches!(self.video.marker, 125 | 126) {
            // Echo the real worker request through the synthetic picture.
            self.captured[..4].copy_from_slice(&bitrate.to_le_bytes());
            self.captured[4] = u8::from(key);
            assert!((1..=6000).contains(&bitrate));
            return self.video.encode(image, true, 6000);
        }
        self.video.encode(image, key, bitrate)
    }
    fn poll(&mut self) -> Result<Output<Vec<u8>>, ProviderError> {
        let Output::Whole {
            mut data,
            independent,
        } = self.video.poll()?
        else {
            panic!()
        };
        data.resize(FRAME_LEN, 0x71);
        data[FRAME_LEN - 5..].copy_from_slice(&self.captured);
        if self.video.marker == game::LOSS_DURING_VIDEO && self.acquired >= 3 {
            // The second encoded picture is ready, but its route just retired.
            self.video.alive.store(false, SeqCst);
        }
        Ok(Output::Whole { data, independent })
    }
}

fn run_parent() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let generation = host.owned_session().unwrap().generation;
    let offer = |marker| {
        calls
            .media
            .offers
            .lock()
            .unwrap()
            .offer(
                generation,
                ApprovalScope::new(owner.id, owner.presentation),
                marker,
            )
            .unwrap()
    };
    let wrong = Selection::new(
        generation,
        ApprovalScope::new(owner.id, host::PresentationId::new()),
    )
    .unwrap();
    assert!(host.open_window(&owner, wrong).is_err());
    let selection = offer(36);
    let mut feed = host.open_window(&owner, selection).unwrap();
    let mut receiver = feed.subscribe(&mut host, &owner).unwrap();
    let keyboard = InputTarget::Keyboard {};
    assert!(
        feed.observe_input_target(&mut host, &receiver, 1, keyboard)
            .is_err()
    );
    assert!(!feed.run_due(&mut host).unwrap()); // pre-join pixels
    assert!(!feed.run_due(&mut host).unwrap()); // pending
    assert!(feed.run_due(&mut host).unwrap());
    assert_eq!(calls.media.pictures.load(SeqCst), 3);
    let key = [51; 16];
    let mut sender = VideoPacketizer {
        sequence: 0,
        iv_counter: 0,
        frame: 1,
        packet_size: 1392,
        fec_percent: 0,
        min_fec: 0,
        key: Some(key),
    };
    let mut decoder = video_receiver(key);
    let mut events = Vec::new();
    assert!(
        feed.deliver(&mut host, &mut receiver, |member, seq, unit| {
            assert!(unit.idr && unit.bytes.len() == FRAME_LEN);
            assert!(member == &owner && seq == 1);
            for packet in sender.encode(&unit.bytes, unit.idr, 1500, 1000).unwrap() {
                decoder.receive(&packet, 16_666, &mut events);
            }
            true
        })
        .unwrap()
    );
    let mut frames = events.iter().filter_map(|e| {
        if let VideoEvent::Frame(frame) = e {
            Some(frame)
        } else {
            None
        }
    });
    let reassembled = frames
        .next()
        .expect("expected one complete Nightjar picture")
        .data();
    assert!(frames.next().is_none());
    let mut expected = super::super::windows::picture(36);
    expected.resize(FRAME_LEN, 0x71);
    let common = reassembled
        .iter()
        .zip(&expected)
        .take_while(|(a, b)| a == b)
        .count();
    assert_eq!(
        common,
        FRAME_LEN,
        "reassembled {} bytes, {} bytes after last marker",
        reassembled.len(),
        reassembled.iter().rev().take_while(|&&b| b != 0x71).count()
    );
    assert!(reassembled[FRAME_LEN..].iter().all(|&b| b == 0));
    for target in super::super::windows::presented_targets(owner.generation, 1) {
        assert_eq!(
            feed.observe_input_target(&mut host, &receiver, 1, target)
                .unwrap(),
            TargetObservation::Matched
        );
    }
    assert_eq!(
        feed.observe_input_target(&mut host, &receiver, 1, InputTarget::Pointer { x: 1, y: 1 })
            .unwrap(),
        TargetObservation::Unconfirmed
    );
    assert!(
        feed.observe_input_target(&mut host, &receiver, 2, keyboard)
            .is_err()
    );
    assert_eq!(
        feed.observe_input_target(&mut host, &receiver, 1, keyboard)
            .unwrap(),
        TargetObservation::Matched
    );
    // Replayed approvals close their own pipe without disrupting a live feed.
    assert!(host.open_window(&owner, selection).is_err());
    assert_eq!(calls.media.reaped.load(SeqCst), 1);
    calls.media.corrupt.store(true, SeqCst);
    feed.request_keyframe();
    assert!(!feed.run_due(&mut host).unwrap());
    assert!(feed.run_due(&mut host).is_err());
    assert!(
        feed.deliver(&mut host, &mut receiver, |_, _, _| panic!(
            "damaged picture"
        ))
        .is_err()
    );
    assert_eq!(calls.media.reaped.load(SeqCst), 2);
    let mut resumed = host.open_window(&owner, offer(52)).unwrap();
    let mut receiver = resumed.subscribe(&mut host, &owner).unwrap();
    assert!(!resumed.run_due(&mut host).unwrap());
    assert!(!resumed.run_due(&mut host).unwrap());
    assert!(resumed.run_due(&mut host).unwrap());
    host.revoke(&owner.device).unwrap();
    // Revocation closes the pipe without waiting for another feed poll.
    assert_eq!(calls.media.reaped.load(SeqCst), 3);
    assert!(
        resumed
            .deliver(&mut host, &mut receiver, |_, _, _| panic!(
                "revoked picture"
            ))
            .is_err()
    );
    assert!(resumed.run_due(&mut host).is_err());
    assert_eq!(calls.media.reaped.load(SeqCst), 3);
}

#[test]
fn video_worker_process_target_checks_require_the_current_controller_picture() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let generation = host.owned_session().unwrap().generation;
    let presentation = owner.presentation;
    let offer = |marker| {
        calls
            .media
            .offers
            .lock()
            .unwrap()
            .offer(
                generation,
                ApprovalScope::new(owner.id, presentation),
                marker,
            )
            .unwrap()
    };
    let mut feed = host.open_window(&owner, offer(42)).unwrap();
    let mut other = host.open_window(&owner, offer(43)).unwrap();
    let mut control = feed.subscribe(&mut host, &owner).unwrap();
    let mut another = other.subscribe(&mut host, &owner).unwrap();
    host.grant(
        "guest",
        host::Permissions {
            viewer: Some(presentation),
            ..Default::default()
        },
    )
    .unwrap();
    let guest = host
        .admit(AttachRequest {
            device: DeviceSession::new("guest", true, true),
            role: host::Role::Viewer,
            path: host::AccessPath::Lan,
            presentation,
        })
        .unwrap();
    let mut viewer = feed.subscribe(&mut host, &guest).unwrap();
    for (stream, receiver) in [(&mut feed, &mut control), (&mut other, &mut another)] {
        assert!(!stream.run_due(&mut host).unwrap());
        assert!(!stream.run_due(&mut host).unwrap());
        assert!(stream.run_due(&mut host).unwrap());
        assert!(
            stream
                .deliver(&mut host, receiver, |_, seq, _| seq == 1)
                .unwrap()
        );
    }
    assert!(
        feed.deliver(&mut host, &mut viewer, |_, seq, _| seq == 1)
            .unwrap()
    );
    let target = InputTarget::Keyboard {};
    for invalid in [&viewer, &another] {
        assert!(
            feed.observe_input_target(&mut host, invalid, 1, target)
                .is_err()
        );
    }
    // Pending output keeps the old picture current. A failed delivery of
    // its replacement cannot authorize input against either picture.
    feed.request_keyframe();
    assert!(!feed.run_due(&mut host).unwrap());
    assert_eq!(
        feed.observe_input_target(&mut host, &control, 1, target)
            .unwrap(),
        TargetObservation::Matched
    );
    assert!(feed.run_due(&mut host).unwrap());
    assert!(
        feed.observe_input_target(&mut host, &control, 1, target)
            .is_err()
    );
    assert!(
        !feed
            .deliver(&mut host, &mut control, |_, _, _| false)
            .unwrap()
    );
    assert!(control.needs_keyframe());
    assert!(
        feed.observe_input_target(&mut host, &control, 2, target)
            .is_err()
    );
    assert!(!feed.run_due(&mut host).unwrap());
    assert!(feed.run_due(&mut host).unwrap());
    assert!(
        feed.deliver(&mut host, &mut control, |_, seq, _| seq == 3)
            .unwrap()
    );
    assert_eq!(
        feed.observe_input_target(&mut host, &control, 3, target)
            .unwrap(),
        TargetObservation::Matched
    );
    // Leaving the presentation running for the invited device must never
    // leave the departed controller a way to ask about keyboard focus.
    host.disconnect(&owner.device).unwrap();
    assert!(
        feed.observe_input_target(&mut host, &control, 3, target)
            .is_err()
    );
    assert!(
        feed.deliver(&mut host, &mut viewer, |_, seq, _| seq == 3)
            .unwrap()
    );
    assert!(
        feed.observe_input_target(&mut host, &viewer, 3, target)
            .is_err()
    );
    host.revoke(&guest.device).unwrap();
    assert_eq!(calls.media.reaped.load(SeqCst), 2);
}

#[test]
fn video_worker_process_display_replacement_fences_an_in_flight_target_match() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let selection = calls
        .media
        .offers
        .lock()
        .unwrap()
        .offer(
            host.owned_session().unwrap().generation,
            ApprovalScope::new(owner.id, owner.presentation),
            42,
        )
        .unwrap();
    let mut feed = host.open_window(&owner, selection).unwrap();
    let mut receiver = feed.subscribe(&mut host, &owner).unwrap();
    assert!(!feed.run_due(&mut host).unwrap());
    assert!(!feed.run_due(&mut host).unwrap());
    assert!(feed.run_due(&mut host).unwrap());
    assert!(
        feed.deliver(&mut host, &mut receiver, |_, seq, _| seq == 1)
            .unwrap()
    );
    let held = host.queue(&owner, host::ActionKind::Input).unwrap();
    calls.media.replace_display_on_match.store(true, SeqCst);
    let result = feed.observe_input_target(&mut host, &receiver, 1, InputTarget::Keyboard {});
    assert!(calls.display_replaced.load(SeqCst));
    assert!(matches!(
        result,
        Err(host::provider::CoordinatorError::Isolation(
            host::IsolationLoss::RouteChanged
        ))
    ));
    assert_eq!(host.phase(), host::provider::CoordinatorPhase::Blocked);
    assert!(host.dispatch(held).is_err());
    assert!(feed.run_due(&mut host).is_err());
    assert_eq!(calls.media.reaped.load(SeqCst), 1);
}

#[test]
fn video_worker_process_approvals_do_not_follow_the_same_device_on_resume() {
    let (calls, mut host, device, live) = connected();
    let presentation = live.attachment.presentation;
    let generation = host.owned_session().unwrap().generation;
    let offer = |owner: &host::Attachment| {
        calls
            .media
            .offers
            .lock()
            .unwrap()
            .offer(generation, ApprovalScope::new(owner.id, presentation), 32)
            .unwrap()
    };
    let stale = offer(&live.attachment);
    host.detach().unwrap();
    let resumed = host
        .resume(AttachRequest {
            device,
            role: host::Role::Control,
            path: host::AccessPath::Lan,
            presentation,
        })
        .unwrap()
        .attachment;
    assert_eq!(host.owned_session().unwrap().generation, generation);
    assert!(host.open_window(&resumed, stale).is_err());
    // The host rejects a stale scope before opening a pipe or consuming
    // the selection. Only a fresh worker approval can bind the new feed.
    assert_eq!(calls.media.reaped.load(SeqCst), 0);
    let feed = host.open_window(&resumed, offer(&resumed)).unwrap();
    drop(feed);
    assert_eq!(calls.media.reaped.load(SeqCst), 1);
}

#[test]
fn video_worker_process_lifetime_follows_authority_without_polling() {
    #[derive(Debug)]
    enum Transition {
        Detach,
        Lock,
        HeartbeatLost,
        Handoff,
        LastViewerLeft,
        HostDropped,
    }

    use Transition::*;
    for transition in [
        Detach,
        Lock,
        HeartbeatLost,
        Handoff,
        LastViewerLeft,
        HostDropped,
    ] {
        let (calls, mut host, _, live) = connected();
        let owner = live.attachment;
        let presentation = owner.presentation;
        let scope = ApprovalScope::new(owner.id, presentation);
        let selection = calls
            .media
            .offers
            .lock()
            .unwrap()
            .offer(host.owned_session().unwrap().generation, scope, 42)
            .unwrap();
        let mut feed = host.open_window(&owner, selection).unwrap();
        let _sender = feed.subscribe(&mut host, &owner).unwrap();
        assert_eq!(calls.media.reaped.load(SeqCst), 0);
        match transition {
            Detach => {
                host.detach().unwrap();
            }
            Lock => {
                host.on_local_lock().unwrap();
            }
            HeartbeatLost => {
                calls.heartbeat_lost.store(true, SeqCst);
                assert!(host.recheck_isolation().is_err());
            }
            Handoff | LastViewerLeft => {
                let control = matches!(transition, Handoff);
                host.grant(
                    "second",
                    host::Permissions {
                        viewer: Some(presentation),
                        control,
                        ..Default::default()
                    },
                )
                .unwrap();
                let request = AttachRequest {
                    device: DeviceSession::new("second", true, true),
                    role: if control {
                        host::Role::Control
                    } else {
                        host::Role::Viewer
                    },
                    path: host::AccessPath::Lan,
                    presentation,
                };
                if control {
                    // A second approval might still be on the way when the
                    // user hands the same presentation to a different device.
                    let in_flight = calls
                        .media
                        .offers
                        .lock()
                        .unwrap()
                        .offer(host.owned_session().unwrap().generation, scope, 73)
                        .unwrap();
                    let next = host.handoff_control(&owner, request).unwrap();
                    assert!(host.open_window(&next.attachment, in_flight).is_err());
                } else {
                    let viewer = host.admit(request).unwrap();
                    let _guest = feed.subscribe(&mut host, &viewer).unwrap();
                    host.disconnect(&owner.device).unwrap();
                    // This viewer still has independent rights to this exact stream.
                    assert_eq!(calls.media.reaped.load(SeqCst), 0);
                    host.revoke(&viewer.device).unwrap();
                }
            }
            HostDropped => drop(host),
        }
        assert_eq!(calls.media.reaped.load(SeqCst), 1, "{transition:?}");
        drop(feed);
    }
}

struct PairedController {
    access: host::access::AccessStore,
    paired: butterpollo_session::state::Client,
    calls: Arc<Calls>,
    controller: super::TestHost,
    owner: host::Attachment,
    device: DeviceSession,
}

fn paired_controller(root: &std::path::Path) -> PairedController {
    use butterpollo_crypto::crypto::Identity;
    use butterpollo_session::{native::VIEW, state::Client};
    use host::{
        AccessPath::Lan,
        LockPolicy, PresentationId,
        access::{AccessStore, Grant, Update},
    };

    let access = AccessStore::new(root);
    let paired = Client {
        uuid: "laptop".into(),
        name: "Laptop".into(),
        enabled: true,
        perm: VIEW,
        cert: Identity::generate().unwrap().certificate,
        extra: Default::default(),
    };
    let clients = std::slice::from_ref(&paired);
    let initial = access.snapshot(clients).unwrap();
    access
        .update(
            clients,
            Update::Grant {
                expected_revision: initial.revision,
                id: initial.devices[0].id.clone(),
                grant: Grant {
                    control: true,
                    ..Grant::view_only()
                },
            },
        )
        .unwrap();
    let authorized = || access.control_evidence(clients, &paired, Lan);
    let (calls, mut controller) = super::platform();
    let device = DeviceSession::new(&paired.uuid, true, true);
    let start = controller
        .begin_paired_start(
            device.clone(),
            authorized().unwrap(),
            PresentationId::new(),
            LockPolicy::DisconnectOnLock,
        )
        .unwrap();
    let owner = controller
        .complete_paired_start(start, None, || Some((device.clone(), authorized()?)))
        .unwrap()
        .attachment;
    PairedController {
        access,
        paired,
        calls,
        controller,
        owner,
        device,
    }
}

#[test]
fn video_worker_process_opens_only_the_saved_running_instance_with_live_approval() {
    use butterpollo_crypto::crypto::Identity;
    use butterpollo_session::state::Client;
    use host::{
        AccessPath::Lan,
        PresentationId,
        catalog::{Approved, Endpoint, LaunchOutcome, RestoreScene},
    };
    use nightjar_policy::http::native_api::{
        error::ErrorCode,
        workspace::{Layout, Template, Workspace},
        workstation_workspaces::{Operation, Request, RestoreMode},
    };

    let root = tempfile::tempdir().unwrap();
    let PairedController {
        access,
        paired,
        calls,
        controller,
        owner,
        device,
    } = paired_controller(root.path());
    let provider = controller.owned_session().unwrap().clone();
    // A real Work attachment, even with full control and an approved app,
    // is never a game provider.
    let mut controller = controller;
    let game = host::game::Game::select(Default::default(), &owner.device, 45).unwrap();
    assert!(game.launch(&mut controller, &owner, || true).is_err());
    assert!(
        game.open(&mut controller, &owner, &game::session(), 1392, || true)
            .is_err()
    );
    assert!(calls.media.provisioned.load(SeqCst));
    assert_eq!(calls.media.starts.load(SeqCst), 0);
    // A second pairing changes the layout roster while this device is
    // connected. It cannot change which device owns the running app.
    let other = Client {
        uuid: "second".into(),
        cert: Identity::generate().unwrap().certificate,
        ..paired.clone()
    };
    let roster = [paired.clone(), other];
    let auth = || access.control_evidence(&roster, &paired, Lan);
    let host = Arc::new(Mutex::new(controller));
    let app = Application {
        id: 44,
        reopen: Some(11),
    };
    let approved = Approved::from([
        (44, [11, 12].into()),
        (45, Default::default()),
        (46, Default::default()),
    ]);
    let allowed = Arc::new(Mutex::new(approved.clone()));
    let registry = allowed.clone();
    let endpoint = Endpoint::for_provider(root.path(), host.clone(), move || {
        Some(registry.lock().ok()?.clone())
    });
    let request = Request {
        attachment: owner.workspace_token(),
        generation: owner.generation,
        request_id: 1,
        operation: Operation::Save {
            expected_revision: 0,
            id: None,
            workspace: Workspace {
                name: "Drafts".into(),
                template: Template::Office,
                applications: vec![
                    app,
                    Application {
                        id: 45,
                        reopen: None,
                    },
                ],
            },
            layout: None,
        },
    };
    let saved = endpoint.sync(&request, auth).unwrap();
    let displays = Layout::single_display(1920, 1080).displays;
    let scene = RestoreScene {
        attachment: &owner,
        worker: &provider.identity,
        displays: &displays,
        running: &[44, 46],
        mode: RestoreMode::Resume,
    };
    let plan = saved.entries[0]
        .plan_restore(saved.revision, &displays, scene.running, scene.mode)
        .unwrap();
    assert!(plan.screens.layout.windows.is_empty());
    assert!(plan.reopen.is_empty());
    let open = |scene, id| endpoint.open_running_window(&host, &plan, scene, id, &auth);

    // A running app outside the workspace is not available even if it is
    // approved generally. Malformed inventory cannot reach the worker.
    assert!(matches!(open(scene, 46), Err(ErrorCode::NotFound)));
    for running in [&[44, 44][..], &[0, 44]] {
        assert!(matches!(
            open(RestoreScene { running, ..scene }, 44),
            Err(ErrorCode::InvalidValue)
        ));
    }
    assert!(matches!(
        open(
            RestoreScene {
                running: &[45],
                ..scene
            },
            44
        ),
        Err(ErrorCode::NotFound)
    ));
    assert_eq!(calls.media.selections.load(SeqCst), 0);

    // Same application, different saved document. Never reinterpret a
    // failed selection as permission to launch, focus or capture anything.
    let register = |reference| {
        let mut running = calls.media.offers.lock().unwrap();
        running.0.remove(app.id);
        running
            .0
            .register(
                provider.generation,
                Application {
                    reopen: Some(reference),
                    ..app
                },
                77,
                65,
            )
            .unwrap();
    };
    register(12);
    assert!(matches!(
        open(scene, 44),
        Err(ErrorCode::TemporarilyUnavailable)
    ));
    assert_eq!(calls.media.selections.load(SeqCst), 1);
    assert_eq!(calls.media.bindings.load(SeqCst), 0);
    register(11);

    // Remove approval first after selection, then after the OS media pipe
    // opens. The latter must tear down the new feed before publishing it.
    for after_bind in [false, true] {
        let before = calls.media.selections.load(SeqCst);
        let withdraw = || {
            let selected = calls.media.selections.load(SeqCst) > before;
            let bound = calls.media.bindings.load(SeqCst) > 0;
            if selected && (!after_bind || bound) {
                allowed.lock().unwrap().get_mut(&44).unwrap().remove(&11);
            }
            auth()
        };
        assert!(matches!(
            endpoint.open_running_window(&host, &plan, scene, 44, &withdraw),
            Err(ErrorCode::NotFound)
        ));
        assert_eq!(calls.media.bindings.load(SeqCst), u32::from(after_bind));
        assert_eq!(calls.media.reaped.load(SeqCst), u32::from(after_bind));
        *allowed.lock().unwrap() = approved.clone();
    }
    let mut feed = open(scene, 44).unwrap();
    assert!(matches!(
        open(scene, 44),
        Err(ErrorCode::TemporarilyUnavailable)
    ));
    {
        let mut live = host.lock().unwrap();
        let mut receiver = feed.subscribe(&mut *live, &owner).unwrap();
        assert!(!feed.run_due(&mut live).unwrap());
        assert!(!feed.run_due(&mut live).unwrap());
        assert!(feed.run_due(&mut live).unwrap());
        assert!(
            feed.deliver(&mut *live, &mut receiver, |member, seq, unit| {
                member == &owner
                    && seq == 1
                    && unit.idr
                    && unit.bytes.starts_with(&super::super::windows::picture(65))
            })
            .unwrap()
        );
        feed.request_keyframe();
        assert!(!feed.run_due(&mut live).unwrap());
        assert!(feed.run_due(&mut live).unwrap());
        allowed.lock().unwrap().get_mut(&44).unwrap().remove(&11);
        assert!(
            feed.deliver(&mut *live, &mut receiver, |_, _, _| panic!(
                "sent withdrawn application"
            ))
            .is_err()
        );
        assert_eq!(calls.media.reaped.load(SeqCst), 2);
        *allowed.lock().unwrap() = approved.clone();
        assert!(feed.run_due(&mut live).is_err());
    }
    drop(feed);
    assert_eq!(calls.media.reaped.load(SeqCst), 2);
    let mut replaced = open(scene, 44).unwrap();
    let mut live = host.lock().unwrap();
    let _receiver = replaced.subscribe(&mut *live, &owner).unwrap();
    register(11);
    assert!(replaced.run_due(&mut live).is_err());
    assert_eq!(calls.media.reaped.load(SeqCst), 3);
    drop(live);

    let explicit = RestoreScene {
        mode: RestoreMode::Explicit,
        ..scene
    };
    let proposal = saved.entries[0]
        .plan_restore(saved.revision, &displays, explicit.running, explicit.mode)
        .unwrap();
    assert_eq!(
        endpoint.launch_missing_application(&host, &plan, scene, 45, &auth),
        Err(ErrorCode::PermissionRequired)
    );
    assert_eq!(
        endpoint.launch_missing_application(&host, &proposal, explicit, 44, &auth),
        Err(ErrorCode::HostInUse)
    );
    let missing = RestoreScene {
        running: &[],
        ..explicit
    };
    let both = saved.entries[0]
        .plan_restore(saved.revision, &displays, missing.running, missing.mode)
        .unwrap();
    assert_eq!(
        endpoint.launch_missing_application(&host, &both, missing, 44, &auth),
        Err(ErrorCode::InvalidValue)
    );
    assert_eq!(calls.media.preparations.load(SeqCst), 0);

    // Withdrawal during preparation cancels that instance. Neither a
    // queued retry nor a second copy from a stale scene may start.
    let withdraw = || {
        if calls.media.preparations.load(SeqCst) != 0 {
            allowed.lock().unwrap().remove(&45);
        }
        auth()
    };
    assert_eq!(
        endpoint.launch_missing_application(&host, &proposal, explicit, 45, &withdraw),
        Err(ErrorCode::NotFound)
    );
    assert_eq!(calls.media.cancellations.load(SeqCst), 1);
    assert_eq!(calls.media.starts.load(SeqCst), 0);
    *allowed.lock().unwrap() = approved.clone();
    // The catalog reads the grant before and after the disk check. Withdraw
    // app approval at the final dispatch after those reads have succeeded.
    let late = {
        let calls = calls.clone();
        let approved = approved.clone();
        let reads = AtomicU32::new(0);
        let before = calls.media.preparations.load(SeqCst);
        Endpoint::for_provider(root.path(), host.clone(), move || {
            let mut apps = approved.clone();
            if calls.media.preparations.load(SeqCst) != before && reads.fetch_add(1, SeqCst) >= 2 {
                apps.remove(&45);
            }
            Some(apps)
        })
    };
    assert_eq!(
        late.launch_missing_application(&host, &proposal, explicit, 45, &auth),
        Err(ErrorCode::PermissionRequired)
    );
    assert_eq!(calls.media.cancellations.load(SeqCst), 2);
    assert_eq!(calls.media.starts.load(SeqCst), 0);

    let launch = || endpoint.launch_missing_application(&host, &proposal, explicit, 45, &auth);
    assert_eq!(launch(), Ok(LaunchOutcome::Started));
    assert_eq!(launch(), Err(ErrorCode::TemporarilyUnavailable));
    assert_eq!(calls.media.starts.load(SeqCst), 1);
    let updated = RestoreScene {
        running: &[44, 45, 46],
        ..scene
    };
    let mut launched = open(updated, 45).unwrap();
    {
        let mut live = host.lock().unwrap();
        let mut member = launched.subscribe(&mut *live, &owner).unwrap();
        assert!(!launched.run_due(&mut live).unwrap());
        assert!(!launched.run_due(&mut live).unwrap());
        assert!(launched.run_due(&mut live).unwrap());
        assert!(
            launched
                .deliver(&mut *live, &mut member, |who, _, unit| who == &owner
                    && unit.bytes.starts_with(&super::super::windows::picture(66)))
                .unwrap()
        );
        calls
            .media
            .offers
            .lock()
            .unwrap()
            .0
            .prune_exited(|marker| *marker == 66);
        assert!(launched.run_due(&mut live).is_err());
    }
    assert_eq!(calls.media.reaped.load(SeqCst), 4);
    assert_eq!(launch(), Ok(LaunchOutcome::Started));
    assert_eq!(calls.media.starts.load(SeqCst), 2);

    // Disconnect between Prepare and Start. The application slot must be
    // released immediately, even though the old attachment cannot cancel
    // anything itself after detach. The child survives the interruption.
    calls.media.offers.lock().unwrap().0.remove(45);
    let before = calls.media.preparations.load(SeqCst);
    let disconnect = || {
        if calls.media.preparations.load(SeqCst) != before {
            host.lock().unwrap().detach().unwrap();
        }
        auth()
    };
    assert_eq!(
        endpoint.launch_missing_application(&host, &proposal, explicit, 45, &disconnect),
        Err(ErrorCode::PermissionRequired)
    );
    assert_eq!(calls.media.cancellations.load(SeqCst), 3);
    assert_eq!(calls.media.starts.load(SeqCst), 2);
    let resumed = {
        let mut live = host.lock().unwrap();
        let pending = live
            .begin_paired_resume(device.clone(), auth().unwrap(), PresentationId::new())
            .unwrap();
        let resumed = live
            .complete_paired_start(pending, None, || Some((device.clone(), auth()?)))
            .unwrap();
        assert_eq!(live.owned_session().unwrap(), &provider);
        resumed.attachment
    };
    assert!(launch().is_err());
    let renewed = RestoreScene {
        attachment: &resumed,
        ..explicit
    };
    let retry = || endpoint.launch_missing_application(&host, &proposal, renewed, 45, &auth);
    calls.media.lose_start_reply.store(true, SeqCst);
    assert_eq!(retry(), Ok(LaunchOutcome::CheckRequired));
    assert_eq!(retry(), Err(ErrorCode::TemporarilyUnavailable));
    assert_eq!(calls.media.starts.load(SeqCst), 3);

    // Retire the local pin between prepare and start while the saved
    // workspace, catalog allowlist, pairing and controller remain valid.
    calls.media.offers.lock().unwrap().0.remove(45);
    let before = calls.media.preparations.load(SeqCst);
    let once = AtomicBool::new(false);
    let revoke_local = || {
        if calls.media.preparations.load(SeqCst) != before && !once.swap(true, SeqCst) {
            assert!(
                host.lock()
                    .unwrap()
                    .withdraw_local_application(provider.generation, 45)
                    .unwrap()
            );
        }
        auth()
    };
    let result = endpoint.launch_missing_application(&host, &proposal, renewed, 45, &revoke_local);
    assert_eq!(result, Ok(LaunchOutcome::CheckRequired));
    assert!(once.load(SeqCst));
    assert!(!calls.media.provisioned.load(SeqCst));
    assert_eq!(retry(), Err(ErrorCode::TemporarilyUnavailable));
    assert_eq!(calls.media.preparations.load(SeqCst), before + 1);
    assert_eq!(calls.media.starts.load(SeqCst), 3);

    // A deletion on another client invalidates the plan despite unchanged
    // running applications, controller and worker.
    endpoint
        .sync(
            &Request {
                attachment: resumed.workspace_token(),
                generation: resumed.generation,
                request_id: 2,
                operation: Operation::Delete {
                    expected_revision: saved.revision,
                    id: plan.id,
                },
            },
            auth,
        )
        .unwrap();
    assert!(matches!(
        open(
            RestoreScene {
                attachment: &resumed,
                ..scene
            },
            44
        ),
        Err(ErrorCode::RevisionConflict)
    ));
    assert_eq!(retry(), Err(ErrorCode::RevisionConflict));
    assert_eq!(calls.media.selections.load(SeqCst), 7);
}

#[test]
fn video_worker_process_local_withdrawal_retires_only_the_selected_app_and_discards_queued_output()
{
    let (calls, mut controller, _, live) = connected();
    let owner = live.attachment;
    let generation = controller.owned_session().unwrap().generation;
    let scope = ApprovalScope::new(owner.id, owner.presentation);
    let mut open = |marker| {
        let selection = calls
            .media
            .offers
            .lock()
            .unwrap()
            .offer(generation, scope, marker)
            .unwrap();
        let mut feed = controller.open_window(&owner, selection).unwrap();
        let member = feed.subscribe(&mut controller, &owner).unwrap();
        assert!(!feed.run_due(&mut controller).unwrap());
        assert!(!feed.run_due(&mut controller).unwrap());
        assert!(feed.run_due(&mut controller).unwrap());
        (feed, member)
    };
    let (mut withdrawn, mut first) = open(45);
    let (mut other, mut second) = open(46);
    assert!(
        controller
            .withdraw_local_application(generation + 1, 45)
            .is_err()
    );
    assert!(
        !controller
            .withdraw_local_application(generation, 47)
            .unwrap()
    );
    assert!(calls.media.provisioned.load(SeqCst));
    assert!(
        controller
            .withdraw_local_application(generation, 45)
            .unwrap()
    );
    assert!(
        !controller
            .withdraw_local_application(generation, 45)
            .unwrap()
    );
    assert!(!calls.media.provisioned.load(SeqCst));
    assert_eq!(calls.media.reaped.load(SeqCst), 1);
    assert!(
        withdrawn
            .deliver(&mut controller, &mut first, |_, _, _| panic!(
                "sent a queued picture after withdrawal"
            ))
            .is_err()
    );
    assert!(
        other
            .deliver(&mut controller, &mut second, |who, _, unit| who == &owner
                && unit.bytes.starts_with(&super::super::windows::picture(46)))
            .unwrap()
    );
    // A withdrawn app remains a running instance, never a free launch slot.
    assert_eq!(calls.media.offers.lock().unwrap().0.target(45), Some(&45));
    assert_eq!(calls.media.reaped.load(SeqCst), 1);
}
