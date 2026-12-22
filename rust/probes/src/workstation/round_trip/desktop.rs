//! Exercise the real desktop thread and coordinator with Nightjar attachments.
//! Both ends use the private helper lifecycle. OS operations, pipes and
//! isolated I/O are stand-ins. No Windows host, sign-in or devices are used.

#[path = "audio.rs"]
mod audio;
#[path = "binding.rs"]
mod binding;
#[path = "clipboard.rs"]
mod clipboard;
#[path = "handoff.rs"]
mod handoff;

// The process fixture uses local socket pairs on Linux and anonymous pipes on Windows.
#[cfg(any(target_os = "linux", windows))]
#[path = "media_process.rs"]
mod media_process;

use super::{SCOPE, accept, client, evidence, host};
use host::{
    child::{ChildProvider, ChildSessions, ChildWorker},
    presentation::{
        Surface,
        feed::{Feed, Output, WindowSource},
    },
    provider::{
        AttachRequest, Coordinator, CoordinatorPhase, DeviceSession, EndConfirmation,
        ProviderError, ProviderFrame, ProviderSession, ProviderStart, StartRequest,
    },
    retained::{DesktopOwner, RetainedDesktop},
    supervisor::{
        AccountKey, Channel, Endpoint, HelperPlatform, Launcher, Reply, Request, Role,
        SupervisedDesktop, WorkerStamp,
    },
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

const PAIR: ChildSessions = ChildSessions {
    parent: 1,
    child: 2,
};

#[derive(Default)]
struct Calls {
    #[cfg(any(target_os = "linux", windows))]
    media: media_process::Setup,
    audio: audio::Fixture,
    board: std::sync::Mutex<clipboard::Board>,
    connected: AtomicU32,
    bound: AtomicU32,
    worker_observes: AtomicU32,
    worker_stopped: AtomicBool,
    helper_stopped: AtomicBool,
    heartbeat_lost: AtomicBool,
    display_replaced: AtomicBool,
    signed_out: AtomicBool,
    lost: AtomicBool,
}

struct Control(Arc<Calls>);

impl DesktopOwner for Control {
    fn open(&mut self, _: std::time::Instant) -> Result<ChildSessions, ProviderError> {
        self.0.connected.fetch_add(1, SeqCst);
        Ok(PAIR)
    }
    fn pump(&mut self) -> Result<(), ProviderError> {
        Ok(())
    }
    fn verify(&mut self) -> Result<ChildSessions, ProviderError> {
        if self.0.lost.load(SeqCst) {
            return Err(ProviderError::Unavailable);
        }
        Ok(PAIR)
    }
    fn finish(&mut self) -> Result<(), ProviderError> {
        assert!(self.0.worker_stopped.load(SeqCst));
        assert!(self.0.helper_stopped.load(SeqCst));
        assert!(!self.0.signed_out.swap(true, SeqCst));
        Ok(())
    }
}

const STAMP: WorkerStamp = WorkerStamp {
    pid: 42,
    created: 123,
    logon: 11,
};

#[derive(Clone)]
struct Platform(Arc<Calls>);

impl HelperPlatform for Platform {
    type Worker = ();
    type Peer = ();
    fn owner(&self, parent: u32, prompt: bool) -> Result<RetainedDesktop, ProviderError> {
        assert_eq!(parent, PAIR.parent);
        assert!(!prompt);
        let calls = self.0.clone();
        let limit = Duration::from_secs(3);
        Ok(RetainedDesktop::new(
            move || Box::new(Control(calls.clone())),
            limit,
            limit,
        ))
    }
    fn enter(&self, pair: ChildSessions) -> Result<(), ProviderError> {
        assert_eq!(pair, PAIR);
        Ok(())
    }
    fn pin(&self, pair: ChildSessions, pid: u32, created: u64) -> Result<((), u64), ProviderError> {
        assert_eq!(pair, PAIR);
        assert_eq!((pid, created), (STAMP.pid, STAMP.created));
        Ok(((), STAMP.logon))
    }
    fn check_peer(&self, _: &()) -> Result<(), ProviderError> {
        assert!(!self.0.helper_stopped.load(SeqCst));
        Ok(())
    }
    fn check_worker(&self, _: &()) -> Result<(), ProviderError> {
        if self.0.heartbeat_lost.swap(false, SeqCst) {
            return Err(ProviderError::Unavailable);
        }
        Ok(())
    }
}

struct LocalPipe(Role, Endpoint<Platform>, Arc<Calls>);
impl Channel for LocalPipe {
    fn exchange(&mut self, request: Request) -> Result<Reply, ProviderError> {
        // One failed heartbeat must invalidate even an otherwise healthy
        // response on the next poll.
        self.1.heartbeat();
        let request = serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();
        #[cfg(any(target_os = "linux", windows))]
        let reply = self
            .1
            .answer_with_worker(request, Some(&mut &self.2.media))?;
        #[cfg(not(any(target_os = "linux", windows)))]
        let reply = self.1.answer(request)?;
        Ok(serde_json::from_slice(&serde_json::to_vec(&reply).unwrap()).unwrap())
    }
    fn reap(&mut self) -> Result<(), ProviderError> {
        assert!(self.1.finished());
        if self.0 == Role::Worker {
            assert!(self.2.worker_stopped.load(SeqCst));
            assert!(!self.2.helper_stopped.swap(true, SeqCst));
        }
        Ok(())
    }
}
impl Platform {
    fn pipe(&self, role: Role) -> LocalPipe {
        LocalPipe(role, Endpoint::new(role, self.clone()), self.0.clone())
    }
}
impl Launcher for Platform {
    type Handle = LocalPipe;
    fn owner(&mut self) -> Result<(LocalPipe, u32), ProviderError> {
        Ok((self.pipe(Role::Owner), PAIR.parent))
    }
    fn worker(
        &mut self,
        _: &LocalPipe,
        pair: ChildSessions,
    ) -> Result<(LocalPipe, WorkerStamp), ProviderError> {
        assert_eq!(pair, PAIR);
        Ok((self.pipe(Role::Worker), STAMP))
    }
    fn verify(
        &self,
        owner: &LocalPipe,
        worker: &LocalPipe,
        pair: ChildSessions,
        stamp: WorkerStamp,
    ) -> Result<AccountKey, ProviderError> {
        assert!(
            owner.0 == Role::Owner && worker.0 == Role::Worker && pair == PAIR && stamp == STAMP
        );
        AccountKey::from_verified_pair("fixture", "fixture")
    }
    #[cfg(any(target_os = "linux", windows))]
    fn application_ids(&self) -> Vec<u64> {
        vec![45]
    }

    #[cfg(any(target_os = "linux", windows))]
    fn provision(
        &self,
        worker: &LocalPipe,
        id: u64,
    ) -> Result<host::supervisor::Provision, ProviderError> {
        use butterpollo_media_policy::{rtsp::Negotiated, workstation::app_video::AppVideo};
        assert!(worker.0 == Role::Worker);
        assert!(worker.1.worker_bound());
        assert_eq!(id, 45);
        let config = butterpollo_config::config::Config::parse("encoder = qsv").unwrap();
        let negotiated = Negotiated {
            whole_frames: true,
            ..Default::default()
        };
        let video = AppVideo::project(&negotiated, &config).unwrap();
        host::supervisor::Provision::new(id, 12, [22; 32], video)
    }

    fn verify_closed(&self, _: &LocalPipe) -> Result<(), ProviderError> {
        assert!(self.0.signed_out.load(SeqCst));
        Ok(())
    }
}

struct Worker {
    calls: Arc<Calls>,
    sample: u64,
    sequence: u64,
    proof: Option<host::SessionEvidence>,
}

impl ChildWorker for Worker {
    fn bind(
        &mut self,
        _: &ProviderStart,
        pair: ChildSessions,
        pinned: Option<&host::SessionEvidence>,
    ) -> Result<host::SessionEvidence, ProviderError> {
        let pinned = pinned.unwrap();
        assert_eq!(pinned.target.worker_pid, STAMP.pid);
        assert_eq!(pinned.target.worker_created, STAMP.created);
        assert_eq!(pinned.target.logon_id, STAMP.logon);
        self.proof = Some(pinned.clone());
        assert_eq!(pair, PAIR);
        self.calls.bound.fetch_add(1, SeqCst);
        Ok(pinned.clone())
    }
    fn observe(&mut self, _: &ProviderSession) -> Result<host::IsolationEvidence, ProviderError> {
        self.calls.worker_observes.fetch_add(1, SeqCst);
        self.sample += 1;
        let mut sample = evidence(self.sample);
        sample.session = self.proof.clone().unwrap();
        if self.calls.display_replaced.load(SeqCst) {
            sample.media.display_lease += 1;
        }
        if self.calls.audio.replaced.load(SeqCst) {
            sample.media.audio_lease += 1;
        }
        if self.calls.board.lock().unwrap().lost {
            sample.clipboard.clipboard_lease += 1;
        }
        Ok(sample)
    }
    fn first_frame(
        &mut self,
        session: &ProviderSession,
        presentation: host::PresentationId,
    ) -> Result<ProviderFrame, ProviderError> {
        self.sequence += 1;
        Ok(ProviderFrame {
            identity: session.identity.clone(),
            presentation,
            sequence: self.sequence,
        })
    }
    fn apply_effects(&mut self, _: u64, _: host::Effects) -> Result<(), ProviderError> {
        Ok(())
    }
    fn shutdown(&mut self, _: u64) -> Result<(), ProviderError> {
        self.calls.worker_stopped.store(true, SeqCst);
        Ok(())
    }
}

// A queued pre-subscription image followed by a real capture ticket whose
// picture arrives a poll later. No codec or Windows calls in the fixture.
struct DeferredWindow {
    queued: Option<Instant>,
    marker: u8,
    encoding: bool,
    alive: Arc<AtomicBool>,
}

impl DeferredWindow {
    fn new(marker: u8) -> Self {
        Self {
            queued: Some(Instant::now()),
            marker,
            encoding: false,
            alive: Arc::new(AtomicBool::new(true)),
        }
    }
}

impl WindowSource for DeferredWindow {
    type Image = u8;
    type Encoded = Vec<u8>;

    fn recheck(&mut self) -> Result<(), ProviderError> {
        self.alive
            .load(SeqCst)
            .then_some(())
            .ok_or(ProviderError::Unavailable)
    }

    fn acquire(&mut self) -> Result<Option<(Instant, u8)>, ProviderError> {
        self.recheck()?;
        assert!(!self.encoding);
        Ok(Some(match self.queued.take() {
            Some(time) => (time, 0xff),
            None => (Instant::now(), self.marker),
        }))
    }

    fn encode(
        &mut self,
        image: u8,
        key: bool,
        bitrate: u32,
    ) -> Result<Output<Vec<u8>>, ProviderError> {
        assert!(key && !self.encoding);
        assert_eq!(image, self.marker);
        assert_eq!(bitrate, 6000);
        self.encoding = true;
        Ok(Output::Pending)
    }

    fn poll(&mut self) -> Result<Output<Vec<u8>>, ProviderError> {
        assert!(std::mem::take(&mut self.encoding));
        Ok(Output::Whole {
            data: super::windows::picture(self.marker),
            independent: true,
        })
    }
}

type TestHost = Coordinator<ChildProvider<SupervisedDesktop<Platform>, Worker>>;

fn platform() -> (Arc<Calls>, TestHost) {
    let calls = Arc::new(Calls::default());
    let desktop = SupervisedDesktop::new(Platform(calls.clone()), false);
    let worker = Worker {
        calls: calls.clone(),
        sample: 0,
        sequence: 0,
        proof: None,
    };
    (calls, Coordinator::new(ChildProvider::new(desktop, worker)))
}

fn connected() -> (
    Arc<Calls>,
    TestHost,
    DeviceSession,
    host::provider::LiveSession,
) {
    let (calls, mut host) = platform();
    let device = DeviceSession::new("device", true, true);
    let presentation = host::PresentationId::new();
    let live = host
        .start(StartRequest {
            device: device.clone(),
            role: host::Role::Control,
            path: host::AccessPath::Lan,
            presentation,
            grant: host::Permissions {
                viewer: Some(presentation),
                control: true,
                ..Default::default()
            },
            lock_policy: host::LockPolicy::DisconnectOnLock,
        })
        .unwrap();
    (calls, host, device, live)
}

/// Interrupt an operation while the coordinator is occupied. A different
/// console handle revokes and restores identical rights on the same roster.
fn with_grant_change(
    grant: host::access::Grant,
    run: impl FnOnce(Arc<Calls>, TestHost, host::Attachment, Box<dyn FnOnce() + Send>),
) {
    use butterpollo_crypto::crypto::Identity;
    use butterpollo_session::{native::VIEW, state::Client};
    use host::{
        AccessPath::Lan,
        LockPolicy, PresentationId,
        access::{AccessStore, Update},
    };

    let cert = Identity::generate().unwrap().certificate;
    let root = tempfile::tempdir().unwrap();
    let store = AccessStore::new(root.path());
    let console = AccessStore::new(root.path());
    let paired = Client {
        uuid: "device".into(),
        name: "Synthetic".into(),
        enabled: true,
        perm: VIEW,
        cert,
        extra: Default::default(),
    };
    let clients = std::slice::from_ref(&paired);
    let initial = store.snapshot(clients).unwrap();
    let id = initial.devices[0].id.clone();
    let snapshot = store
        .update(
            clients,
            Update::Grant {
                expected_revision: initial.revision,
                id: id.clone(),
                grant,
            },
        )
        .unwrap();
    let auth = || store.control_evidence(clients, &paired, Lan);
    let device = DeviceSession::new(&paired.uuid, true, true);
    let (calls, mut controller) = platform();
    let start = controller
        .begin_paired_start(
            device.clone(),
            auth().unwrap(),
            PresentationId::new(),
            LockPolicy::DisconnectOnLock,
        )
        .unwrap();
    let owner = controller
        .complete_paired_start(start, None, || Some((device.clone(), auth()?)))
        .unwrap()
        .attachment;
    let roster = [paired.clone()];
    let change = Box::new(move || {
        let removed = console
            .update(
                &roster,
                Update::RevokeAll {
                    expected_revision: snapshot.revision,
                },
            )
            .unwrap();
        console
            .update(
                &roster,
                Update::Grant {
                    expected_revision: removed.revision,
                    id,
                    grant,
                },
            )
            .unwrap();
    });
    run(calls, controller, owner, change);
    assert!(auth().is_some(), "console has a new grant");
}

#[test]
fn window_viewer_joins_during_encoding_and_keeps_only_the_shared_presentation() {
    let (_, mut host, _, live) = connected();
    let owner = live.attachment;
    let presentation = owner.presentation;
    let surface = Surface::open(&mut host, &owner, presentation).unwrap();
    let mut feed = Feed::new(surface, DeferredWindow::new(31));
    let mut sender = feed.subscribe(&mut host, &owner).unwrap();
    assert!(!feed.advance(&mut host, 6000).unwrap()); // discard pre-join pixels
    assert!(!feed.advance(&mut host, 6000).unwrap()); // submitted before invite
    host.grant(
        "guest",
        host::Permissions {
            viewer: Some(presentation),
            ..Default::default()
        },
    )
    .unwrap();
    let member = host
        .admit(AttachRequest {
            device: DeviceSession::new("guest", true, true),
            role: host::Role::Viewer,
            path: host::AccessPath::Lan,
            presentation,
        })
        .unwrap();
    let mut viewer = feed.subscribe(&mut host, &member).unwrap();
    assert!(feed.advance(&mut host, 6000).unwrap());
    assert!(
        feed.deliver(&mut host, &mut viewer, |_, _, _| panic!("pre-invite frame"))
            .is_err()
    );
    assert!(
        feed.deliver(&mut host, &mut sender, |_, seq, _| seq == 1)
            .unwrap()
    );
    host.disconnect(&owner.device).unwrap();
    // The pending completion must not consume the new guest's IDR request.
    assert!(!feed.advance(&mut host, 6000).unwrap());
    assert!(feed.advance(&mut host, 6000).unwrap());
    assert!(
        feed.deliver(&mut host, &mut viewer, |m, seq, _| *m == member && seq == 2)
            .unwrap()
    );
    assert!(
        feed.deliver(&mut host, &mut sender, |_, _, _| panic!("retired owner"))
            .is_err()
    );
    assert!(host.queue(&member, host::ActionKind::Input).is_err());
    feed.request_keyframe();
    assert!(!feed.advance(&mut host, 6000).unwrap());
    assert!(host.revoke(&member.device).unwrap().stop_media);
    assert!(feed.advance(&mut host, 6000).is_err());
    assert!(
        feed.deliver(&mut host, &mut viewer, |_, _, _| panic!("revoked view"))
            .is_err()
    );
}

#[test]
fn window_feed_refuses_a_future_capture_timestamp_and_stays_retired() {
    let (_, mut host, _, live) = connected();
    let owner = live.attachment;
    let surface = Surface::open(&mut host, &owner, owner.presentation).unwrap();
    let mut window = DeferredWindow::new(1);
    window.queued = Some(Instant::now() + Duration::from_secs(60));
    let mut feed = Feed::new(surface, window);
    feed.subscribe(&mut host, &owner).unwrap();
    assert!(feed.advance(&mut host, 6000).is_err());
    assert!(feed.advance(&mut host, 6000).is_err());
    assert!(feed.subscribe(&mut host, &owner).is_err());
}

#[test]
fn nightjar_disconnect_and_repeated_resume_preserve_one_owner_until_confirmed_end() {
    for (lose_connection, lose_worker) in [(false, false), (true, false), (false, true)] {
        let mut client = client::WorkSession::new();
        client.negotiate(client::WorkOffer::Compatible);
        let request = client.begin_attach(SCOPE).unwrap().request;
        let (calls, mut host, device, mut live) = connected();
        let presentation = live.attachment.presentation;
        let session = host.owned_session().unwrap().clone();
        let mut stamp = accept(
            host.workstation().unwrap(),
            &mut client,
            request,
            &live.attachment,
        );
        for lost_before_poll in [true, false] {
            let surface = Surface::open(&mut host, &live.attachment, presentation).unwrap();
            let window = DeferredWindow::new(1);
            let valid = window.alive.clone();
            let mut feed = Feed::new(surface, window);
            let mut receiver = feed.subscribe(&mut host, &live.attachment).unwrap();
            assert!(!feed.advance(&mut host, 6000).unwrap());
            assert!(!feed.advance(&mut host, 6000).unwrap());
            if lost_before_poll {
                valid.store(false, SeqCst);
                assert!(feed.advance(&mut host, 6000).is_err());
            } else {
                assert!(feed.advance(&mut host, 6000).unwrap());
                valid.store(false, SeqCst);
            }
            assert!(
                feed.deliver(&mut host, &mut receiver, |_, _, _| panic!("lost target"))
                    .is_err()
            );
            // A replacement with the same observations cannot revive this feed.
            valid.store(true, SeqCst);
            assert!(feed.advance(&mut host, 6000).is_err());
            assert!(feed.subscribe(&mut host, &live.attachment).is_err());
        }
        for epoch in 1..=3 {
            // Recreate the capture and encryption context at every resume.
            // The desktop worker and the selected presentation survive.
            let surface = Surface::open(&mut host, &live.attachment, presentation).unwrap();
            let window = DeferredWindow::new(epoch);
            let mut feed = Feed::new(surface, window);
            let mut receiver = feed.subscribe(&mut host, &live.attachment).unwrap();
            let key = [epoch; 16];
            let mut sender = super::VideoPacketizer {
                sequence: 0,
                iv_counter: 0,
                frame: 1,
                packet_size: 1392,
                fec_percent: 0,
                min_fec: 0,
                key: Some(key),
            };
            let mut decoder = super::video_receiver(key);
            assert!(!feed.advance(&mut host, 6000).unwrap()); // pre-join
            assert!(!feed.advance(&mut host, 6000).unwrap()); // hardware busy
            assert!(feed.advance(&mut host, 6000).unwrap());
            let mut events = Vec::new();
            assert!(
                feed.deliver(&mut host, &mut receiver, |member, sequence, bytes| {
                    assert_eq!(member, &live.attachment);
                    assert_eq!(sequence, 1);
                    for packet in sender.encode(bytes, true, 1500, 1000).unwrap() {
                        decoder.receive(&packet, 16_666, &mut events);
                    }
                    true
                })
                .unwrap()
            );
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, super::VideoEvent::Frame(frame)
                if frame.data().windows(8).any(|bytes| bytes == [epoch; 8])))
            );
            client.accept_frame(stamp).unwrap();
            feed.request_keyframe();
            assert!(!feed.advance(&mut host, 6000).unwrap());
            assert!(feed.advance(&mut host, 6000).unwrap());
            let input = client.queue_input().unwrap();
            let pending = host
                .queue(&live.attachment, host::ActionKind::Input)
                .unwrap();
            let old = live;
            let lost = client.disconnect();
            assert!(
                lost.effects.keep_work_running && lost.effects.release_input && !lost.signed_out
            );
            let stop = host.disconnect("device").unwrap();
            assert!(
                stop.stop_media && stop.release_input && stop.clear_frames && stop.close_channels
            );
            assert_eq!(host.phase(), CoordinatorPhase::Detached);
            assert!(host.published_frame().is_none());
            assert!(!calls.worker_stopped.load(SeqCst) && !calls.signed_out.load(SeqCst));
            let request = client.begin_attach(SCOPE).unwrap().request;
            live = host
                .resume(AttachRequest {
                    device: device.clone(),
                    role: host::Role::Control,
                    path: host::AccessPath::Lan,
                    presentation,
                })
                .unwrap();
            assert_eq!(host.owned_session(), Some(&session));
            assert_ne!(old.attachment.generation, live.attachment.generation);
            assert!(live.frame.sequence > old.frame.sequence);
            let next = accept(
                host.workstation().unwrap(),
                &mut client,
                request,
                &live.attachment,
            );
            assert!(client.accept_frame(stamp).is_err());
            assert!(client.queue_input().is_err());
            assert!(client.dispatch_input(input).is_err());
            assert!(host.dispatch(pending).is_err());
            assert!(
                feed.deliver(&mut host, &mut receiver, |_, _, _| panic!(
                    "sent stale image"
                ))
                .is_err()
            );
            assert!(feed.subscribe(&mut host, &live.attachment).is_err());
            assert!(feed.advance(&mut host, 6000).is_err());
            stamp = next;
        }
        assert_eq!(calls.connected.load(SeqCst), 1);
        assert_eq!(calls.bound.load(SeqCst), 1);
        let generation = live.attachment.generation;
        if lose_connection || lose_worker {
            let input = host
                .queue(&live.attachment, host::ActionKind::Input)
                .unwrap();
            calls.lost.store(lose_connection, SeqCst);
            calls.heartbeat_lost.store(lose_worker, SeqCst);
            assert!(host.dispatch(input).is_err());
            assert_eq!(host.phase(), CoordinatorPhase::Blocked);
            assert!(host.published_frame().is_none());
            assert!(client.lose(client::LossReason::IsolationLost).release_input);
            assert!(!calls.signed_out.load(SeqCst));
        } else {
            assert!(
                host.end(&device, generation, EndConfirmation::KeepRunning)
                    .is_err()
            );
            assert!(!calls.signed_out.load(SeqCst));
            host.end(&device, generation, EndConfirmation::EndConfirmed)
                .unwrap();
            client.host_ended();
            assert!(calls.signed_out.load(SeqCst));
            assert_eq!(host.phase(), CoordinatorPhase::Ended);
        }
        assert!(client.accept_frame(stamp).is_err());
    }
}
