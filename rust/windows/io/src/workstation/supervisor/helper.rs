//! Limited helper entry points. Both stay inert until the private SYSTEM
//! pipe and the first role-specific request have been authenticated.

mod playback;
mod services;
use super::service::{Answer, Operation, Process, Setup};
use super::{POLL, Pipe, ProviderResult, WorkstationMedia, private, process};
use crate::audio_route::workstation::{ChildPlaybackPin, PinRefusal, PlaybackCandidate};
use crate::workstation::{
    clipboard::{ClipboardPrivacyWatch, ClipboardRefusal},
    desktop::{SignIn, child_desktop},
    identity::{ApprovedExecutable, WorkerIdentity, WorkerPeer},
    readback_due,
};
use anyhow::{Context, Result, ensure};
use butterpollo_media_policy::workstation::playback::{PlaybackGate, PlaybackInvalidator};
use butterpollo_session::workstation::{
    child::ChildSessions,
    presentation::{
        bridge::{ApprovalScope, Binding, Selection, WatchedPort, Worker},
        feed::WindowSource,
    },
    provider::ProviderError,
    retained::RetainedDesktop,
    supervisor::{
        Application, Command, Endpoint, HelperArgs, HelperPlatform, LaunchBackend, LaunchQueue,
        LaunchReply, LaunchRequest, Provision, RefusalReason, Request, WorkerHandler,
    },
};
pub use playback::PlaybackSource;
use std::{
    cell::Cell,
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};

/// The stream layer supplies only previously approved application windows.
/// No window discovery, HWND or application path on the pipe.
pub trait WindowFactory: LaunchBackend<WorkerIdentity> {
    type Source: WindowSource<Encoded = Vec<u8>>;
    fn configure_video(
        &mut self,
        video: butterpollo_media_policy::workstation::app_video::AppVideo,
    ) -> Result<()>;
    fn approve(
        &mut self,
        id: u64,
        image: ApprovedExecutable,
        video: butterpollo_media_policy::workstation::app_video::AppVideo,
    ) -> Result<()>;
    fn withdraw(&mut self, id: u64);
    fn select(
        &mut self,
        worker: &WorkerIdentity,
        generation: u64,
        scope: ApprovalScope,
        application: Application,
    ) -> ProviderResult<Selection>;
    fn claim(
        &mut self,
        worker: &WorkerIdentity,
        selection: Selection,
    ) -> ProviderResult<Self::Source>;
    fn clear(&mut self);
    fn prove_capture(&self, worker: &WorkerIdentity, hwnd: usize, size: (u32, u32)) -> Result<()>;
    fn first(
        &mut self,
        worker: &WorkerIdentity,
        generation: u64,
        allowed: &dyn Fn() -> bool,
    ) -> Result<()>;
    fn inventory(&mut self, worker: &WorkerIdentity) -> Result<Vec<Process>>;
    fn dispatch(
        &mut self,
        worker: &WorkerIdentity,
        op: Operation,
        allowed: &dyn Fn() -> bool,
    ) -> Result<Answer>;
    fn release(&mut self, media: bool) -> Result<()>;
    fn check_input(&mut self) -> Result<()>;
    /// Return the currently approved running application processes that may
    /// contribute Work playback. The helper audio thread never re-resolves an
    /// approval or process; this bounded verifier performs the full process,
    /// executable and worker checks and returns only exact source identities.
    fn playback_sources(&mut self, _worker: &WorkerIdentity) -> Result<Vec<PlaybackSource>> {
        Ok(Vec::new())
    }
}

/// Return None only for normal host invocations. Never fall through to
/// launching the gaming host on a malformed invocation or a broken pipe.
pub fn run_helper(factory: impl WindowFactory) -> Option<Result<()>> {
    match HelperArgs::parse(std::env::args_os().skip(1)) {
        Ok(None) => None,
        Ok(Some(args)) => Some(
            serve(args, factory).map_err(|_| anyhow::anyhow!("workstation helper unavailable")),
        ),
        Err(_) => Some(Err(anyhow::anyhow!(
            "invalid workstation helper invocation"
        ))),
    }
}

/// Only an independently verified playback route or an audio-off worker is
/// admitted. Clipboard redirection remains disabled in either case.
struct PrivateWorker {
    identity: WorkerIdentity,
    clipboard: ClipboardPrivacyWatch,
    audio: ChildPlaybackPin,
    playback: bool,
    readback: Cell<Option<Instant>>,
    audio_checked: Cell<Option<Instant>>,
}

impl PrivateWorker {
    fn unchanged(&self) -> bool {
        self.clipboard.unchanged() && self.audio.unchanged()
    }

    fn recheck(&self) -> Result<()> {
        self.readback.set(None);
        let started = Instant::now();
        ensure!(self.unchanged(), "worker route changed");
        // Both watches bracket their observations with live identity checks.
        self.audio.recheck()?;
        self.audio_checked.set(Some(Instant::now()));
        self.clipboard.recheck()?;
        ensure!(self.unchanged(), "worker route changed");
        self.readback.set(Some(started));
        Ok(())
    }

    fn check_live(&self) -> Result<()> {
        let last = self.readback.take();
        ensure!(self.unchanged(), "worker route changed");
        self.identity.recheck()?;
        self.clipboard.maintain_feed()?;
        let started = Instant::now();
        if readback_due(last, started) {
            self.audio.recheck()?;
            self.audio_checked.set(Some(Instant::now()));
            self.readback.set(Some(started));
        } else {
            self.readback.set(last);
        }
        ensure!(self.unchanged(), "worker route changed");
        Ok(())
    }

    /// Bounded-period playback verification. Runs on the helper control
    /// thread, never on the audio thread or the 5 ms playback pull. The live
    /// check re-reads the audio endpoint pin whenever its shared 100 ms
    /// readback is due, maintains the clipboard privacy watcher and brackets
    /// the supervised worker identity. The verifier runs every 100 ms and the
    /// published gate expires 250 ms after the actual audio-pin check, so no
    /// batch can be released on a stale pin even if a tick is delayed.
    fn verify_playback(&self) -> Result<Instant> {
        self.check_live()?;
        Ok(self.audio_checked.get().unwrap_or_else(Instant::now))
    }
}

type PrivateFeed<S> = Worker<WatchedPort<WorkstationMedia>, S>;

struct WindowsVideo<F: WindowFactory> {
    host: u32,
    factory: F,
    pending: LaunchQueue<F::Prepared>,
    feeds: VecDeque<PrivateFeed<F::Source>>,
}

impl<F: WindowFactory> WorkerHandler<Rc<PrivateWorker>> for WindowsVideo<F> {
    fn provision(&mut self, worker: &Rc<PrivateWorker>, approval: Provision) -> ProviderResult<()> {
        let (id, handle, fingerprint, video) = approval.into_parts();
        private(worker.recheck())?;
        // SAFETY: this private handler runs only on the owner- and PID-checked
        // SYSTEM pipe. Installed created a fresh duplicate into this exact
        // pinned process. Endpoint checks the generation, sequence and unused
        // approval key before handing it to this sole consumer.
        let image = private(unsafe { ApprovedExecutable::accept_from_host(handle, fingerprint) })?;
        private(worker.recheck())?;
        private(self.factory.approve(id, image, video))
    }

    fn withdraw(&mut self, _: &Rc<PrivateWorker>, id: u64) -> ProviderResult<()> {
        self.pending.withdraw(id);
        self.factory.withdraw(id);
        self.feeds.retain_mut(|feed| !feed.withdraw_application(id));
        Ok(())
    }

    fn launch(
        &mut self,
        worker: &Rc<PrivateWorker>,
        generation: u64,
        request: LaunchRequest,
    ) -> ProviderResult<LaunchReply> {
        self.pending
            .dispatch(&mut self.factory, &worker.identity, generation, request)
    }

    fn select(
        &mut self,
        worker: &Rc<PrivateWorker>,
        generation: u64,
        scope: ApprovalScope,
        application: Application,
    ) -> ProviderResult<Selection> {
        self.factory
            .select(&worker.identity, generation, scope, application)
    }

    fn bind(&mut self, worker: &Rc<PrivateWorker>, binding: Binding) -> ProviderResult<()> {
        if self.feeds.len() >= 32 {
            return Err(ProviderError::Unavailable);
        }
        let channel = private(WorkstationMedia::client(&binding.pipe_id(), self.host))?;
        let source = self.factory.claim(&worker.identity, binding.selection())?;
        // A feed cannot extend the lifetime of the worker or its watches.
        let live = Rc::downgrade(worker);
        let channel = WatchedPort::new(channel, move || {
            live.upgrade().is_some_and(|worker| worker.unchanged())
        })?;
        self.feeds.push_back(Worker::new(channel, binding, source)?);
        Ok(())
    }
}

fn serve<F: WindowFactory>(args: HelperArgs, mut factory: F) -> Result<()> {
    ensure!(
        args.host != std::process::id() && !process::is_system() && !process::elevated()?,
        "workstation helper needs a limited user"
    );
    let pipe = Pipe::workstation_client(&args.pipe, args.host)?;
    let until = Instant::now() + Duration::from_secs(12);
    let Setup {
        video,
        playback,
        microphone_enabled,
        pipes,
        display,
        microphone,
    } = loop {
        // Setup fields are bounded and still authenticated by the private
        // control pipe before any role-specific request is served.
        if let Some(setup) = pipe.receive::<Setup>()? {
            break setup;
        }
        ensure!(Instant::now() < until);
        std::thread::sleep(POLL);
    };
    let owner = args.role == butterpollo_session::workstation::supervisor::Role::Owner;
    ensure!(valid_setup_for_role(
        owner,
        pipes.is_some(),
        display.is_some(),
        microphone_enabled,
        microphone.is_some(),
    ));
    if !owner {
        crate::workstation::identity::detach_process_console();
    }
    if !owner && let Some(video) = video {
        ensure!(pipes.is_some());
        factory.configure_video(video)?;
    }
    // Connect immediately so the host's display_owner() check succeeds; spawn
    // serve_owner once Command::Open supplies the expected generation.
    let mut microphone_pipe = microphone
        .map(|id| WorkstationMedia::client(&id, args.host))
        .transpose()?;
    let display = display
        .map(|(id, keys, image_id)| {
            crate::workstation::webauthn::attach(&keys, args.host, u128::from_le_bytes(image_id))?;
            crate::workstation::desktop::resize::DisplayServer::attach(&id, args.host)
        })
        .transpose()?;
    let playback_gate: PlaybackGate<Vec<PlaybackSource>> = PlaybackGate::new(Instant::now());
    let mut services = pipes
        .map(|ids| services::Server::new(ids, args.host, playback, playback_gate.clone()))
        .transpose()?;
    // Keep a failed pin as a refusal for Open. Exiting before reading the
    // request would turn this into an unexplained broken pipe at the host.
    let speakers = (owner && playback)
        .then(PlaybackCandidate::for_feed)
        .transpose()
        .map_err(|_| RefusalReason::OwnerPlayback);
    let mut endpoint = Endpoint::new(
        args.role,
        Windows {
            host: args.host,
            control_id: args.pipe,
            playback,
            microphone: microphone_enabled,
            speakers,
            peer_checked: Cell::new(None),
            display,
            playback_invalidator: playback_gate.invalidator(),
        },
    );
    let mut video = WindowsVideo {
        host: args.host,
        factory,
        pending: LaunchQueue::default(),
        feeds: VecDeque::new(),
    };
    let start = Instant::now();
    let mut active = false;
    let mut checked = start;
    let mut last_activity = start;
    while !endpoint.finished() {
        video.pending.expire();
        ensure!(
            active || start.elapsed() < Duration::from_secs(15),
            "workstation startup expired"
        );
        let mut busy = false;
        if let Some(request) = pipe.receive::<Request>()? {
            let is_open = matches!(request.command(), Command::Open { .. });
            let open_generation = request.generation();
            // Any control request other than the identity readback can change
            // approved applications or worker lifetime. Fence playback before
            // it runs; the bounded verifier republishes on the next loop.
            if let Some(server) = services.as_mut()
                && !matches!(request.command(), Command::Check {})
            {
                server.invalidate_playback();
            }
            let reply = endpoint
                .answer_with_worker(request, Some(&mut video))
                .map_err(|_| anyhow::anyhow!("workstation request refused"))?;
            active = true;
            busy = true;
            if is_open {
                if open_succeeded(&reply)
                    && let Some(mic_pipe) = microphone_pipe.take()
                {
                    std::thread::Builder::new()
                        .name("work-mic-input".into())
                        .spawn(move || {
                            if let Err(error) =
                                super::microphone::serve_owner(mic_pipe, open_generation)
                            {
                                crate::workstation::microphone::clear_pending();
                                tracing::warn!(%error, "Work microphone channel stopped");
                            }
                        })?;
                } else {
                    crate::workstation::microphone::clear_pending();
                    drop(microphone_pipe.take());
                }
            }
            if !endpoint.worker_bound() {
                video.pending.clear();
                video.feeds.clear();
                video.factory.clear();
            }
            pipe.send(&reply)?;
        }
        // The retained desktop runs its own STA heartbeat. A worker cannot
        // regain a lost desktop just because the next check looks familiar.
        if active && checked.elapsed() >= Duration::from_secs(1) {
            endpoint.heartbeat();
            checked = Instant::now();
            if !endpoint.worker_bound() {
                video.pending.clear();
                video.feeds.clear();
                video.factory.clear();
            }
        }
        match (services.as_mut(), endpoint.bound_worker()) {
            (Some(server), Some((worker, generation))) => {
                server.verify_playback(worker, generation, &mut video)?;
                busy |= server.pump(worker, generation, &mut video)?;
            }
            (Some(server), None) => {
                server.invalidate_playback();
                server.stop_playback_all();
            }
            _ => {}
        }
        // Check the control pipe between media requests, even if every
        // window is busy. Rotate idle feeds without sleeping per window.
        for _ in 0..video.feeds.len() {
            let Some(mut feed) = video.feeds.pop_front() else {
                break;
            };
            if let Ok(served) = feed.pump() {
                video.feeds.push_back(feed);
                if served {
                    busy = true;
                    break;
                }
            }
        }
        if busy {
            last_activity = Instant::now();
        } else {
            // A burst of media requests also needs prompt desktop-owner
            // confirmations. Back off again after the burst ends.
            super::wait_for_pipe(if last_activity.elapsed() < Duration::from_millis(50) {
                Duration::from_micros(250)
            } else {
                Duration::from_millis(2)
            });
        }
    }
    Ok(())
}

fn valid_setup_for_role(
    owner: bool,
    has_pipes: bool,
    has_display: bool,
    microphone_enabled: bool,
    has_microphone_pipe: bool,
) -> bool {
    if owner {
        !has_pipes
            && (!microphone_enabled || has_display)
            && (has_microphone_pipe == microphone_enabled)
    } else {
        !has_display && !has_microphone_pipe
    }
}

fn open_succeeded(reply: &butterpollo_session::workstation::supervisor::Reply) -> bool {
    serde_json::to_value(reply).is_ok_and(|value| {
        value
            .get("status")
            .and_then(|status| status.get("status"))
            .and_then(serde_json::Value::as_str)
            == Some("connected")
    })
}

struct Windows {
    display: Option<crate::workstation::desktop::resize::DisplayPipe>,
    host: u32,
    control_id: String,
    playback: bool,
    microphone: bool,
    speakers: Result<Option<PlaybackCandidate>, RefusalReason>,
    peer_checked: Cell<Option<Instant>>,
    playback_invalidator: PlaybackInvalidator,
}

impl Windows {
    fn speakers(&self) -> ProviderResult<Option<&PlaybackCandidate>> {
        self.speakers
            .as_ref()
            .map(Option::as_ref)
            .map_err(|reason| reason.into_error())
    }
}

impl HelperPlatform for Windows {
    type Worker = Rc<PrivateWorker>;
    type Peer = WorkerPeer;

    fn owner(&self, parent: u32, prompt: bool) -> ProviderResult<RetainedDesktop> {
        if process::current_session().ok() != Some(parent) || process::console_session() != parent {
            return Err(RefusalReason::OwnerConsole.into_error());
        }
        let speakers = self.speakers()?;
        if let Some(display) = &self.display {
            let sign_in = if prompt {
                SignIn::LocalWindowsPrompt
            } else {
                SignIn::Automatic
            };
            return crate::workstation::desktop::provisioned(
                sign_in,
                speakers,
                self.microphone,
                display.clone(),
            )
            .map_err(|error| crate::workstation::desktop::owner_refusal(&error));
        }
        if speakers.is_some() || self.microphone {
            return Err(ProviderError::Unavailable);
        }
        Ok(child_desktop(if prompt {
            SignIn::LocalWindowsPrompt
        } else {
            SignIn::Automatic
        }))
    }

    fn enter(&self, pair: ChildSessions) -> ProviderResult<Self::Worker> {
        let identity = WorkerIdentity::capture_supervised(pair, &self.control_id, self.host)
            .map_err(|_| RefusalReason::ChildDesktop.into_error())?;
        let clipboard =
            ClipboardPrivacyWatch::acquire_watched(&identity, self.playback_invalidator.clone())
                .map_err(|err| {
                    match ClipboardRefusal::classify(&err) {
                        ClipboardRefusal::HistoryEnabled => RefusalReason::ClipboardHistory,
                        ClipboardRefusal::RoamingEnabled => RefusalReason::ClipboardRoaming,
                        _ => RefusalReason::ClipboardPrivacy,
                    }
                    .into_error()
                })?;
        let audio = match (self.playback, self.microphone) {
            (true, mic) => {
                ChildPlaybackPin::acquire_watched(&identity, mic, self.playback_invalidator.clone())
            }
            (false, true) => ChildPlaybackPin::acquire_capture_watched(
                &identity,
                self.playback_invalidator.clone(),
            ),
            (false, false) => ChildPlaybackPin::require_audio_off_watched(
                &identity,
                self.playback_invalidator.clone(),
            ),
        }
        .map_err(|error| match error.downcast_ref::<PinRefusal>() {
            Some(PinRefusal::CaptureCandidate) => RefusalReason::ChildMicrophone.into_error(),
            _ => RefusalReason::ChildAudio.into_error(),
        })?;
        let worker = Rc::new(PrivateWorker {
            identity,
            clipboard,
            audio,
            playback: self.playback,
            readback: Cell::new(None),
            audio_checked: Cell::new(None),
        });
        worker
            .recheck()
            .map_err(|_| RefusalReason::WorkerCheck.into_error())?;
        Ok(worker)
    }

    fn pin(
        &self,
        pair: ChildSessions,
        pid: u32,
        created: u64,
    ) -> ProviderResult<(WorkerPeer, u64)> {
        let peer = private(WorkerPeer::bind(pair.parent, pair.child, pid, created))?;
        let evidence = private(peer.session_evidence())?;
        Ok((peer, evidence.target.logon_id))
    }

    fn check_worker(&self, worker: &Self::Worker) -> ProviderResult<()> {
        private(worker.recheck())
    }

    fn check_worker_identity(&self, worker: &Self::Worker) -> ProviderResult<()> {
        private(worker.check_live())
    }

    fn check_peer(&self, peer: &WorkerPeer) -> ProviderResult<()> {
        let last = self.peer_checked.take();
        if let Some(pin) = self.speakers()? {
            private(pin.check_feed())?;
        }
        let started = Instant::now();
        if readback_due(last, started) {
            private(peer.recheck())?;
            self.peer_checked.set(Some(started));
        } else {
            private(peer.check_pins())?;
            self.peer_checked.set(last);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_propagates_microphone_flag_to_worker_without_owner_pipe() {
        assert!(valid_setup_for_role(true, false, true, true, true));
        assert!(valid_setup_for_role(true, false, true, false, false));
        assert!(valid_setup_for_role(true, false, false, false, false));
        assert!(!valid_setup_for_role(true, false, true, true, false));
        assert!(!valid_setup_for_role(true, false, false, true, true));
        assert!(!valid_setup_for_role(true, true, true, false, false));

        assert!(valid_setup_for_role(false, true, false, true, false));
        assert!(valid_setup_for_role(false, true, false, false, false));
        assert!(!valid_setup_for_role(false, true, false, true, true));
        assert!(!valid_setup_for_role(false, true, true, false, false));
    }

    #[test]
    fn intervening_checks_never_renew_or_extend_route_readback() {
        let last = Instant::now();
        assert!(readback_due(None, last));
        for ms in 0..100 {
            assert!(!readback_due(Some(last), last + Duration::from_millis(ms)));
        }
        assert!(readback_due(Some(last), last + Duration::from_millis(100)));
        assert!(readback_due(Some(last), last + Duration::from_secs(1)));
        assert!(readback_due(Some(last + Duration::from_millis(1)), last));
    }
}
