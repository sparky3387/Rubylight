//! One isolated application feed. Keep at most one hardware submission in
//! flight. Hold its original capture ticket until a complete picture arrives.

pub mod input;
mod pacing;
pub mod video;
pub use pacing::{StreamFormat, Tick, TickState};

use super::{
    Attachment, Capture, Coordinator, CoordinatorError, Picture, Receiver, Surface,
    WorkstationProvider, stale,
};
use crate::workstation::{
    ActionKind, Role,
    game::audio,
    provider::{CoordinatorPhase, ProviderError},
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Weak, atomic::Ordering};
use std::time::{Duration, Instant};

const ENCODE_LIMIT: Duration = Duration::from_secs(10);
const IDLE_ISOLATION_CHECK: Duration = Duration::from_millis(500);

/// Re-acquirable access to the live coordinator so blocking capture/encode
/// work on a [`WindowSource`] can run without holding the coordinator mutex.
pub trait CoordinatorLock<P: WorkstationProvider> {
    type Guard<'a>: std::ops::DerefMut<Target = Coordinator<P>>
    where
        Self: 'a;

    fn lock(&mut self) -> Result<Self::Guard<'_>, ProviderError>;
}

impl<P: WorkstationProvider> CoordinatorLock<P> for &mut Coordinator<P> {
    type Guard<'a>
        = &'a mut Coordinator<P>
    where
        Self: 'a;

    fn lock(&mut self) -> Result<Self::Guard<'_>, ProviderError> {
        Ok(*self)
    }
}

impl<P: WorkstationProvider> CoordinatorLock<P> for &std::sync::Mutex<Coordinator<P>> {
    type Guard<'a>
        = std::sync::MutexGuard<'a, Coordinator<P>>
    where
        Self: 'a;

    fn lock(&mut self) -> Result<Self::Guard<'_>, ProviderError> {
        std::sync::Mutex::lock(self).map_err(|_| ProviderError::Unavailable)
    }
}

/// A read-only focus or hit test on an application window. Points are
/// physical pixels relative to the captured client area. No keys, buttons,
/// screen coordinates or target handles are accepted.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InputTarget {
    Keyboard {},
    Pointer { x: u32, y: u32 },
}

/// A transient observation. It cannot authorize input or establish isolation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetObservation {
    Matched,
    Unconfirmed,
}

/// Worker-local check of one exact control. None checks a held target without
/// another event. A new point must still address the pinned control while a
/// button is held. A pin cannot authorize an event or cross the media pipe.
pub type TargetPin = Box<dyn Fn(Option<InputTarget>) -> bool>;

/// A worker returns either one complete access unit or a pending submission.
/// Only the actual codec output determines whether it is independently decodable.
pub enum Output<T> {
    Pending,
    Whole { data: T, independent: bool },
}

/// The worker must pin a single window for the entire lifetime of the source.
/// Times must be sampled from the original capture on the local monotonic clock.
pub trait WindowSource {
    type Image;
    type Encoded;
    /// Authentication binds the worker to exactly one negotiated format.
    /// A source lacking this evidence cannot serve a worker media pipe.
    fn stream_format(&self) -> Result<StreamFormat, ProviderError> {
        Err(ProviderError::Unavailable)
    }
    /// Available only to approved application feeds. Pin this worker's
    /// entire child display arrangement and reject subsequent changes.
    fn workspace_displays(&mut self) -> Result<video::Topology, ProviderError> {
        Err(ProviderError::Unavailable)
    }
    fn recheck(&mut self) -> Result<(), ProviderError>;
    fn observe_target(&mut self, _target: InputTarget) -> Result<TargetObservation, ProviderError> {
        Ok(TargetObservation::Unconfirmed)
    }
    /// A one-time focus observation cannot establish continuity for a held
    /// key or button. Workers without this guard must refuse input.
    fn pin_target(&mut self, _target: InputTarget) -> Result<Option<TargetPin>, ProviderError> {
        Ok(None)
    }
    fn application_id(&self) -> Option<u64> {
        None
    }
    /// Only a game source with independently verified speaker isolation
    /// and process capture for this exact window may return sound. An
    /// ordinary Work source (including the audio-off child) must refuse.
    fn game_audio(
        &mut self,
        _format: audio::Format,
    ) -> Result<Option<audio::Packet>, ProviderError> {
        Err(ProviderError::Unavailable)
    }
    /// Unsupported until this source can open an isolated, window-bound route.
    fn open_input(&mut self) -> Result<Option<Box<dyn input::Endpoint>>, ProviderError> {
        Ok(None)
    }
    /// Maximum amount a presentation timestamp can lead the captured pixels.
    /// Apply this uncertainty only at subscription, never to the media clock.
    fn capture_lead(&self) -> Duration {
        Duration::ZERO
    }
    /// Ask an idle, change-driven source for a new observation of the same
    /// target. A queued or previously encoded picture cannot satisfy a join.
    fn refresh_capture(&mut self) -> Result<(), ProviderError> {
        Ok(())
    }
    fn acquire(&mut self) -> Result<Option<(Instant, Self::Image)>, ProviderError>;
    fn encode(
        &mut self,
        image: Self::Image,
        request_key: bool,
        bitrate_kbps: u32,
    ) -> Result<Output<Self::Encoded>, ProviderError>;
    fn poll(&mut self) -> Result<Output<Self::Encoded>, ProviderError>;

    /// Acquire pixels with full source authentication before and after the
    /// actual capture work. The default brackets `acquire` at the call
    /// boundary. A source whose own operation performs both full checks
    /// around the mutable work may override this, but must not reuse an
    /// earlier check or skip either side across a wait.
    fn acquire_checked(&mut self) -> Result<Option<(Instant, Self::Image)>, ProviderError> {
        self.recheck()?;
        let frame = self.acquire()?;
        self.recheck()?;
        Ok(frame)
    }

    /// Encode one captured image with full source authentication before and
    /// after the actual encoding work. The default brackets `encode` at the
    /// call boundary; an overriding worker-backed operation must perform both
    /// full checks inside that same operation around the mutable encode work.
    fn encode_checked(
        &mut self,
        image: Self::Image,
        request_key: bool,
        bitrate_kbps: u32,
    ) -> Result<Output<Self::Encoded>, ProviderError> {
        self.recheck()?;
        let output = self.encode(image, request_key, bitrate_kbps)?;
        self.recheck()?;
        Ok(output)
    }

    /// Poll one pending submission with full source authentication before and
    /// after the actual poll work. The default brackets `poll` at the call
    /// boundary; an overriding worker-backed operation must perform both full
    /// checks inside that same operation around the mutable poll work.
    fn poll_checked(&mut self) -> Result<Output<Self::Encoded>, ProviderError> {
        self.recheck()?;
        let output = self.poll()?;
        self.recheck()?;
        Ok(output)
    }
}

pub struct Feed<S: WindowSource> {
    input: Option<input::Lease>,
    pacing: Option<pacing::Pacing>,
    surface: Surface,
    source: Option<S>,
    // Only the saved-workspace endpoint can supply the approved document.
    // A worker's numeric application ID does not establish that reference.
    saved_application: Option<rubylight_native_api::workspace::Application>,
    approved: Option<Box<dyn Fn() -> bool + Send + Sync>>,
    pending: Option<(Capture, Instant)>,
    ready: Option<Picture<S::Encoded>>,
    last_completed: u64,
    after: Instant,
    last_isolation_check: Instant,
    request_key: bool,
    last_refresh: Option<Instant>,
}

impl<S: WindowSource> Feed<S> {
    pub fn new(surface: Surface, source: S) -> Self {
        let now = Instant::now();
        Self {
            input: None,
            pacing: None,
            surface,
            source: Some(source),
            saved_application: None,
            approved: None,
            pending: None,
            ready: None,
            last_completed: 0,
            after: now,
            last_isolation_check: now,
            request_key: true,
            last_refresh: None,
        }
    }

    pub(in crate::workstation) fn require_approval(
        &mut self,
        check: impl Fn() -> bool + Send + Sync + 'static,
    ) {
        // An app approval supplements the original publisher grant. Always
        // check that grant last, including after a blocking approval lookup.
        let previous = self.approved.take();
        self.approved = Some(Box::new(move || {
            check() && previous.as_ref().is_none_or(|current| current())
        }));
    }

    /// Enable authenticated workspace invitations for an instance launched
    /// from a local executable approval, without granting a reopen reference.
    /// The private worker's selected application ID must agree independently.
    pub fn bind_provisioned_window(
        &mut self,
        id: u64,
        current: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<(), ProviderError> {
        self.bind_saved_application(
            rubylight_native_api::workspace::Application { id, reopen: None },
            current,
        )
    }

    pub(in crate::workstation) fn bind_saved_application(
        &mut self,
        app: rubylight_native_api::workspace::Application,
        current: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<(), ProviderError> {
        if self.saved_application.is_some()
            || self.source.as_ref().and_then(WindowSource::application_id) != Some(app.id)
            || !current()
        {
            self.retire();
            return Err(ProviderError::Unavailable);
        }
        self.require_approval(current);
        self.saved_application = Some(app);
        Ok(())
    }

    fn retire_live<P: WorkstationProvider>(&mut self, host: &mut Coordinator<P>) {
        self.retire();
        video::retire_incomplete(host, self.surface.publisher.id);
    }

    pub(super) fn retire_locked<P: WorkstationProvider, L: CoordinatorLock<P>>(
        &mut self,
        lock: &mut L,
    ) {
        if let Ok(mut host) = lock.lock() {
            self.retire_live(&mut host);
        } else {
            self.retire();
        }
    }

    pub(super) fn validate_live<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
    ) -> Result<(), CoordinatorError> {
        self.check_approval(host)?;
        if self.source.is_none()
            || host.phase() != CoordinatorPhase::Active
            || host.owned_session() != Some(&self.surface.provider)
        {
            return Err(stale());
        }
        host.check_live_grant()?;
        host.reap_connections()?;
        if !host.workstation().is_some_and(|ws| {
            ws.accepts_publisher(self.surface.publisher.id, self.surface.presentation)
        }) {
            return Err(stale());
        }
        Ok(())
    }

    fn check_approval<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
    ) -> Result<(), CoordinatorError> {
        if self.saved_application.is_some_and(|app| {
            self.source.as_ref().and_then(WindowSource::application_id) != Some(app.id)
        }) || self.approved.as_ref().is_some_and(|check| !check())
        {
            self.retire_live(host);
            return Err(stale());
        }
        Ok(())
    }

    pub fn subscribe<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        member: &Attachment,
    ) -> Result<Receiver, CoordinatorError> {
        self.subscribe_inner(host, member, false)
    }

    fn subscribe_inner<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        member: &Attachment,
        renewing_viewer: bool,
    ) -> Result<Receiver, CoordinatorError> {
        self.check_approval(host)?;
        let lead = self.source.as_ref().ok_or_else(stale)?.capture_lead();
        let receiver = self
            .surface
            .subscribe_inner(host, member, renewing_viewer)?;
        let now = Instant::now();
        self.last_isolation_check = now;
        // A picture can already be in the OS frame pool before it gets a
        // sequence. New viewers cannot see those pixels even if it is an IDR.
        self.after = now.checked_add(lead).ok_or_else(unavailable)?;
        self.request_keyframe();
        Ok(receiver)
    }

    pub fn request_keyframe(&mut self) {
        self.request_key = true;
        if let Some(pacing) = &mut self.pacing {
            pacing.refresh();
        }
    }

    pub fn retire(&mut self) {
        self.saved_application = None;
        self.input = None;
        self.pacing = None;
        self.surface.retire();
        self.ready = None;
        self.pending = None;
        self.source = None;
    }

    pub(in crate::workstation) fn game_audio<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        receiver: &Receiver,
        format: audio::Format,
    ) -> Result<Option<audio::Packet>, CoordinatorError> {
        if self.saved_application.is_none()
            || receiver.attachment != self.surface.publisher
            || !Weak::ptr_eq(&receiver.source, &Arc::downgrade(&self.surface.active))
            || !self.surface.active.load(Ordering::Acquire)
            || host.owned_session() != Some(&self.surface.provider)
            || !host.exclusive_game_owner(&receiver.attachment)
        {
            return Err(stale());
        }
        self.check_approval(host)?;
        // Never start sound before the first successful picture or while
        // waiting for recovery from a rejected video batch.
        if receiver.needs_keyframe || receiver.floor == 0 || self.last_completed != receiver.floor {
            return Ok(None);
        }
        self.recheck_isolation_now(host)?;
        self.check_approval(host)?;
        let packet = self
            .source
            .as_mut()
            .ok_or_else(stale)?
            .game_audio(format)
            .map_err(CoordinatorError::Provider)?;
        self.recheck_isolation_now(host)?;
        self.check_approval(host)?;
        if !self.surface.active.load(Ordering::Acquire)
            || !host.exclusive_game_owner(&receiver.attachment)
        {
            return Err(stale());
        }
        Ok(packet)
    }

    /// Just like a picture, an audio reply can outlive its route while in
    /// transit. Confirm the same worker after preparing the outbound batch.
    pub(in crate::workstation) fn recheck_game_audio<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        receiver: &Receiver,
    ) -> Result<(), CoordinatorError> {
        self.source
            .as_mut()
            .ok_or_else(stale)?
            .recheck()
            .map_err(CoordinatorError::Provider)?;
        self.check_approval(host)?;
        if !self.surface.active.load(Ordering::Acquire)
            || host.owned_session() != Some(&self.surface.provider)
            || !host.exclusive_game_owner(&receiver.attachment)
        {
            return Err(stale());
        }
        Ok(())
    }

    /// Ask the worker that captured the owner's last delivered picture.
    /// A viewer, another feed of the same presentation, a skipped picture
    /// or an old attachment cannot query the foreground or pointer target.
    /// Even a match must never be reused as a grant for a later event.
    pub fn observe_input_target<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        receiver: &Receiver,
        presented: u64,
        target: InputTarget,
    ) -> Result<TargetObservation, CoordinatorError> {
        if receiver.attachment.role != Role::Control
            || receiver.attachment != self.surface.publisher
            || !Weak::ptr_eq(&receiver.source, &Arc::downgrade(&self.surface.active))
            || !self.surface.active.load(Ordering::Acquire)
            || host.owned_session() != Some(&self.surface.provider)
            || host.phase() != CoordinatorPhase::Active
            || receiver.needs_keyframe
            || presented == 0
            || receiver.floor != presented
            || self.last_completed != presented
        {
            return Err(stale());
        }
        self.check_approval(host)?;
        let input = host.queue(&receiver.attachment, ActionKind::Input)?;
        if host.dispatch(input)? != ActionKind::Input {
            return Err(stale());
        }
        self.check_approval(host)?;
        let source = self.source.as_mut().ok_or_else(stale)?;
        let result = source.recheck().and_then(|_| {
            let observation = source.observe_target(target)?;
            source.recheck()?;
            Ok(observation)
        });
        let observation = match result {
            Ok(observation) => observation,
            Err(error) => {
                self.retire_live(host);
                return Err(CoordinatorError::Provider(error));
            }
        };
        self.recheck_isolation_now(host)?;
        self.check_approval(host)?;
        host.workstation()
            .ok_or_else(stale)?
            .validate_attachment(&receiver.attachment)
            .map_err(CoordinatorError::Policy)?;
        Ok(observation)
    }

    /// Advance once. Deliver the current picture to each intended member
    /// before the next call. Idle and asynchronous polls never block for input.
    pub fn advance<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        bitrate_kbps: u32,
    ) -> Result<bool, CoordinatorError> {
        self.advance_unlocked(host, bitrate_kbps)
    }

    /// Advance once while releasing the coordinator lock around blocking
    /// capture/encode work on the window source and strictly revalidating
    /// coordinator phase, isolation, and publisher authority before resuming.
    pub fn advance_unlocked<P: WorkstationProvider, L: CoordinatorLock<P>>(
        &mut self,
        mut lock: L,
        bitrate_kbps: u32,
    ) -> Result<bool, CoordinatorError> {
        if self.pacing.is_some() {
            return self.advance_paced_unlocked(&mut lock, bitrate_kbps);
        }
        self.drive_unlocked(&mut lock, bitrate_kbps)
    }

    pub(super) fn drive_unlocked<P: WorkstationProvider, L: CoordinatorLock<P>>(
        &mut self,
        lock: &mut L,
        bitrate_kbps: u32,
    ) -> Result<bool, CoordinatorError> {
        self.ready = None;
        let result = self.step_unlocked(lock, bitrate_kbps);
        if result.is_err() {
            self.retire_locked(lock);
        }
        result
    }

    fn recheck_isolation_now<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
    ) -> Result<(), CoordinatorError> {
        host.recheck_isolation()?;
        self.last_isolation_check = Instant::now();
        if host.phase() != CoordinatorPhase::Active
            || !host.workstation().is_some_and(|ws| {
                ws.accepts_publisher(self.surface.publisher.id, self.surface.presentation)
            })
        {
            return Err(stale());
        }
        Ok(())
    }

    fn recheck_isolation_periodic<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
    ) -> Result<(), CoordinatorError> {
        if self.last_isolation_check.elapsed() >= IDLE_ISOLATION_CHECK {
            self.recheck_isolation_now(host)?;
        }
        Ok(())
    }

    fn idle_capture<P: WorkstationProvider, L: CoordinatorLock<P>>(
        &mut self,
        lock: &mut L,
    ) -> Result<bool, CoordinatorError> {
        let mut host = lock.lock().map_err(CoordinatorError::Provider)?;
        self.validate_live(&mut host)?;
        self.recheck_isolation_periodic(&mut host)?;
        // A static window may have painted its only frame before the receiver
        // joined. Give a drawing window time to supply the next frame, then
        // request a new sample. Repeated joins cannot force a restart loop.
        let now = Instant::now();
        if self.request_key
            && now.saturating_duration_since(self.after) >= Duration::from_millis(100)
            && self
                .last_refresh
                .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(1))
        {
            drop(host);
            self.source
                .as_mut()
                .ok_or_else(stale)?
                .refresh_capture()
                .map_err(CoordinatorError::Provider)?;
            self.last_refresh = Some(Instant::now());
            let mut host = lock.lock().map_err(CoordinatorError::Provider)?;
            self.validate_live(&mut host)?;
            self.recheck_isolation_periodic(&mut host)?;
        }
        Ok(false)
    }

    #[cfg(test)]
    fn step<P: WorkstationProvider>(
        &mut self,
        mut host: &mut Coordinator<P>,
        bitrate_kbps: u32,
    ) -> Result<bool, CoordinatorError> {
        self.step_unlocked(&mut host, bitrate_kbps)
    }

    fn step_unlocked<P: WorkstationProvider, L: CoordinatorLock<P>>(
        &mut self,
        lock: &mut L,
        bitrate_kbps: u32,
    ) -> Result<bool, CoordinatorError> {
        {
            let mut host = lock.lock().map_err(CoordinatorError::Provider)?;
            // Secure desktop transitions are terminal for this application feed.
            self.validate_live(&mut host)?;
        }
        let (ticket, started, output) = if let Some((ticket, started)) = self.pending.take() {
            if started.elapsed() >= ENCODE_LIMIT {
                return Err(unavailable());
            }
            let source = self.source.as_mut().ok_or_else(stale)?;
            let output = source.poll_checked().map_err(CoordinatorError::Provider)?;
            (ticket, started, output)
        } else {
            let frame = self
                .source
                .as_mut()
                .ok_or_else(stale)?
                .acquire_checked()
                .map_err(CoordinatorError::Provider)?;
            let Some((captured, image)) = frame else {
                return self.idle_capture(lock);
            };
            let started = Instant::now();
            if captured > started {
                return Err(unavailable());
            }
            if captured <= self.after {
                drop(image);
                return self.idle_capture(lock);
            }
            // Always verify isolation and authority before encoding a fresh picture.
            let (ticket, key) = {
                let mut host = lock.lock().map_err(CoordinatorError::Provider)?;
                self.validate_live(&mut host)?;
                self.recheck_isolation_now(&mut host)?;
                self.after = captured;
                let ticket = self.surface.begin(false)?;
                let key = std::mem::take(&mut self.request_key);
                (ticket, key)
            };
            let source = self.source.as_mut().ok_or_else(stale)?;
            let output = source
                .encode_checked(image, key, bitrate_kbps)
                .map_err(CoordinatorError::Provider)?;
            (ticket, started, output)
        };
        if started.elapsed() >= ENCODE_LIMIT {
            return Err(unavailable());
        }
        let mut host = lock.lock().map_err(CoordinatorError::Provider)?;
        self.validate_live(&mut host)?;
        match output {
            Output::Pending => {
                self.pending = Some((ticket, started));
                self.recheck_isolation_periodic(&mut host)?;
                Ok(false)
            }
            Output::Whole { data, independent } => {
                self.recheck_isolation_now(&mut host)?;
                if let Some(pacing) = &mut self.pacing {
                    pacing.completed(started.elapsed());
                }
                self.last_completed = ticket.sequence;
                self.ready = Some(ticket.finish(data, independent));
                Ok(true)
            }
        }
    }

    pub fn deliver<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        receiver: &mut Receiver,
        send: impl FnOnce(&Attachment, u64, &S::Encoded) -> bool,
    ) -> Result<bool, CoordinatorError> {
        self.deliver_unlocked(host, receiver, send)
    }

    /// Deliver the current picture while releasing the coordinator lock across
    /// the blocking `WindowSource::recheck()` call and revalidating grants,
    /// attachments, and presentation authority on lock reentry.
    pub fn deliver_unlocked<P: WorkstationProvider, L: CoordinatorLock<P>>(
        &mut self,
        mut lock: L,
        receiver: &mut Receiver,
        send: impl FnOnce(&Attachment, u64, &S::Encoded) -> bool,
    ) -> Result<bool, CoordinatorError> {
        self.deliver_unlocked_with(&mut lock, receiver, |_| Ok(()), send)
    }

    pub(super) fn deliver_unlocked_with<P: WorkstationProvider, L: CoordinatorLock<P>>(
        &mut self,
        lock: &mut L,
        receiver: &mut Receiver,
        check_reacquired: impl FnOnce(&mut Coordinator<P>) -> Result<(), CoordinatorError>,
        send: impl FnOnce(&Attachment, u64, &S::Encoded) -> bool,
    ) -> Result<bool, CoordinatorError> {
        let source = self.source.as_mut().ok_or_else(stale)?;
        let picture = self.ready.as_ref().ok_or_else(stale)?;
        // Check the window after the coordinator finishes observing the
        // worker, without holding the coordinator lock across source.recheck().
        let mut retire = false;
        let result = receiver.deliver_checked_unlocked(
            lock,
            picture,
            || {
                // Only a failed source check retires everyone's feed. Losing
                // a single recipient's grant or transport retires that visit.
                retire = true;
                source.recheck().map_err(CoordinatorError::Provider)?;
                if self.approved.as_ref().is_some_and(|check| !check()) {
                    return Err(stale());
                }
                retire = false;
                Ok(())
            },
            check_reacquired,
            send,
        );
        if retire {
            self.retire_locked(lock);
            return result;
        }
        if result.is_ok() {
            self.last_isolation_check = Instant::now();
        }
        if receiver.needs_keyframe() {
            receiver.input = None;
            if result.is_ok() {
                self.request_keyframe();
            }
        }
        result
    }
}

fn unavailable() -> CoordinatorError {
    CoordinatorError::Provider(ProviderError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        AccessPath, LockPolicy, Permissions, PresentationId, SessionIdentity,
        provider::{AttachRequest, DeviceSession, StartRequest},
        test_provider::FakeProvider,
    };
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize},
    };

    fn counting_provider(
        observes: Arc<AtomicUsize>,
        fail_observe: Arc<AtomicBool>,
    ) -> FakeProvider {
        FakeProvider::new()
            .with_identity(SessionIdentity {
                provider: "test".into(),
                session_id: 2,
                account: "S-1-5-21-1000".into(),
                logon_id: 7,
                desktop: "WinSta0\\Default".into(),
                worker_pid: 42,
                worker_created: 99,
            })
            .with_simple_leases()
            .with_observe_controls(observes, fail_observe)
    }

    struct TestHost {
        observes: Arc<AtomicUsize>,
        fail_observe: Arc<AtomicBool>,
        pres: PresentationId,
        host: Coordinator<FakeProvider>,
        owner: Attachment,
    }

    impl TestHost {
        fn start() -> Self {
            let observes = Arc::new(AtomicUsize::new(0));
            let fail_observe = Arc::new(AtomicBool::new(false));
            let pres = PresentationId::new();
            let mut host =
                Coordinator::new(counting_provider(observes.clone(), fail_observe.clone()));
            let owner = host
                .start(StartRequest {
                    device: DeviceSession::new("dev-a", true, true),
                    role: Role::Control,
                    path: AccessPath::Lan,
                    presentation: pres,
                    grant: Permissions {
                        viewer: Some(pres),
                        control: true,
                        ..Default::default()
                    },
                    lock_policy: LockPolicy::DisconnectOnLock,
                })
                .unwrap()
                .attachment;
            Self {
                observes,
                fail_observe,
                pres,
                host,
                owner,
            }
        }

        fn admit_viewer(&mut self, device: &str) -> Attachment {
            self.host
                .grant(
                    device,
                    Permissions {
                        viewer: Some(self.pres),
                        ..Default::default()
                    },
                )
                .unwrap();
            self.host
                .admit(AttachRequest {
                    device: DeviceSession::new(device, true, true),
                    role: Role::Viewer,
                    path: AccessPath::Lan,
                    presentation: self.pres,
                })
                .unwrap()
        }
    }

    fn test_video_format() -> StreamFormat {
        use super::video::WindowFormat;
        use butterpollo_media_policy::rtsp::Negotiated;

        let negotiated = Negotiated {
            whole_frames: true,
            codec: 0,
            ..Default::default()
        };
        StreamFormat::new(60_000, 6000, false)
            .unwrap()
            .with_window(
                WindowFormat::from_negotiated(&negotiated, (0, 0), (1280, 720), 96).unwrap(),
            )
            .unwrap()
    }

    struct QueuedSource(Arc<Mutex<Option<(Instant, u64)>>>, usize);

    impl WindowSource for QueuedSource {
        type Image = u64;
        type Encoded = u64;

        fn capture_lead(&self) -> Duration {
            Duration::from_millis(2)
        }

        fn refresh_capture(&mut self) -> Result<(), ProviderError> {
            self.1 += 1;
            Ok(())
        }

        fn recheck(&mut self) -> Result<(), ProviderError> {
            Ok(())
        }
        fn acquire(&mut self) -> Result<Option<(Instant, Self::Image)>, ProviderError> {
            Ok(self.0.lock().unwrap().take())
        }
        fn encode(
            &mut self,
            image: Self::Image,
            _: bool,
            _: u32,
        ) -> Result<Output<Self::Encoded>, ProviderError> {
            Ok(Output::Whole {
                data: image,
                independent: true,
            })
        }
        fn poll(&mut self) -> Result<Output<Self::Encoded>, ProviderError> {
            Ok(Output::Pending)
        }
    }

    #[test]
    fn idle_polls_avoid_isolation_recheck_storm_while_real_frames_and_interval_always_recheck() {
        let TestHost {
            observes,
            fail_observe,
            pres,
            mut host,
            owner,
        } = TestHost::start();
        let queued = Arc::new(Mutex::new(None));
        let surface = Surface::open(&mut host, &owner, pres).unwrap();
        let mut feed = Feed::new(surface, QueuedSource(queued.clone(), 0));
        let mut receiver = feed.subscribe(&mut host, &owner).unwrap();

        let baseline = observes.load(Ordering::SeqCst);
        for _ in 0..20 {
            assert!(!feed.advance(&mut host, 6000).unwrap());
        }
        assert_eq!(
            observes.load(Ordering::SeqCst),
            baseline,
            "idle Ok(None) polls must not spam full provider observe()"
        );

        // Even a scanout timestamp after subscription can belong to
        // pre-join pixels. Check the inclusive boundary once it is in the past.
        let boundary = feed.last_isolation_check + Duration::from_millis(2);
        assert_eq!(feed.after, boundary);
        std::thread::sleep(boundary.saturating_duration_since(Instant::now()));
        *queued.lock().unwrap() = Some((boundary, 1));
        assert!(!feed.advance(&mut host, 6000).unwrap());
        assert_eq!(observes.load(Ordering::SeqCst), baseline);

        // A fresh frame must always recheck isolation before encoding and on completion.
        let fresh = boundary + Duration::from_nanos(1);
        while Instant::now() < fresh {
            std::thread::yield_now();
        }
        *queued.lock().unwrap() = Some((fresh, 2));
        assert!(feed.advance(&mut host, 6000).unwrap());
        assert_eq!(feed.after, fresh, "do not bias the game media clock");
        assert!(
            observes.load(Ordering::SeqCst) > baseline,
            "fresh frame must run isolation recheck before encode/delivery"
        );
        assert!(
            feed.deliver(&mut host, &mut receiver, |_, _, _| true)
                .unwrap()
        );

        // A static target never produces a second picture on its own. Only a
        // keyframe request warrants a refresh, including after a late join.
        let floor = Instant::now() - Duration::from_millis(150);
        feed.after = floor;
        assert!(!feed.advance(&mut host, 6000).unwrap());
        assert_eq!(feed.source.as_ref().unwrap().1, 0);
        feed.request_keyframe();
        *queued.lock().unwrap() = Some((floor, 3));
        assert!(!feed.advance(&mut host, 6000).unwrap());
        assert_eq!(feed.source.as_ref().unwrap().1, 1);
        assert_eq!(feed.after, floor);
        feed.request_keyframe();
        assert!(!feed.advance(&mut host, 6000).unwrap());
        assert_eq!(feed.source.as_ref().unwrap().1, 1);
        *queued.lock().unwrap() = Some((Instant::now(), 4));
        assert!(feed.advance(&mut host, 6000).unwrap());
        assert!(
            feed.deliver(&mut host, &mut receiver, |_, _, image| *image == 4)
                .unwrap()
        );

        // Once IDLE_ISOLATION_CHECK elapses, even an idle poll must catch lost isolation.
        let before_periodic = observes.load(Ordering::SeqCst);
        feed.last_isolation_check = Instant::now() - IDLE_ISOLATION_CHECK;
        fail_observe.store(true, Ordering::SeqCst);
        assert!(feed.advance(&mut host, 6000).is_err());
        assert_eq!(observes.load(Ordering::SeqCst), before_periodic + 1);
    }

    #[test]
    fn advance_unlocked_releases_coordinator_lock_during_encode_and_revalidates_before_ready() {
        use std::sync::mpsc;

        struct BlockingEncodeSource {
            entered_encode: Option<mpsc::Sender<()>>,
            resume_encode: mpsc::Receiver<()>,
            emitted: bool,
        }

        impl WindowSource for BlockingEncodeSource {
            type Image = u64;
            type Encoded = u64;

            fn recheck(&mut self) -> Result<(), ProviderError> {
                Ok(())
            }
            fn acquire(&mut self) -> Result<Option<(Instant, Self::Image)>, ProviderError> {
                if self.emitted {
                    return Ok(None);
                }
                self.emitted = true;
                std::thread::sleep(Duration::from_millis(2));
                Ok(Some((Instant::now(), 42)))
            }
            fn encode(
                &mut self,
                image: Self::Image,
                _: bool,
                _: u32,
            ) -> Result<Output<Self::Encoded>, ProviderError> {
                if let Some(tx) = self.entered_encode.take() {
                    tx.send(()).unwrap();
                }
                self.resume_encode
                    .recv_timeout(Duration::from_secs(5))
                    .expect("coordinator lock remained held during encode");
                Ok(Output::Whole {
                    data: image,
                    independent: true,
                })
            }
            fn poll(&mut self) -> Result<Output<Self::Encoded>, ProviderError> {
                Ok(Output::Pending)
            }
        }

        let TestHost {
            pres,
            mut host,
            owner,
            ..
        } = TestHost::start();
        let surface = Surface::open(&mut host, &owner, pres).unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let mut feed = Feed::new(
            surface,
            BlockingEncodeSource {
                entered_encode: Some(entered_tx),
                resume_encode: resume_rx,
                emitted: false,
            },
        );
        let _receiver = feed.subscribe(&mut host, &owner).unwrap();
        let shared_host = Arc::new(Mutex::new(host));
        let bg_host = shared_host.clone();

        // While feed.advance_unlocked is blocked inside source.encode(), another
        // thread must immediately acquire the coordinator mutex AND revoking the
        // controller must cause advance_unlocked to fail closed on revalidation.
        let handle = std::thread::spawn(move || feed.advance_unlocked(&*bg_host, 6000));
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("source.encode entered");

        // Must acquire coordinator lock immediately without deadlocking on encode!
        {
            let mut locked = shared_host
                .try_lock()
                .expect("coordinator mutex must be released during blocking source.encode()");
            locked.disconnect("dev-a").unwrap();
        }
        resume_tx.send(()).unwrap();

        let result = handle.join().unwrap();
        assert!(
            result.is_err(),
            "post-encode revalidation must reject frame when controller disconnected mid-encode"
        );
    }

    #[test]
    fn deliver_unlocked_releases_coordinator_lock_across_source_recheck_and_rejects_removed_viewer()
    {
        use std::sync::mpsc;

        struct BlockingRecheckSource {
            gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
            emitted: bool,
        }

        impl WindowSource for BlockingRecheckSource {
            type Image = u64;
            type Encoded = u64;

            fn recheck(&mut self) -> Result<(), ProviderError> {
                if let Some((entered, resume)) = self.gate.lock().unwrap().take() {
                    entered.send(()).unwrap();
                    resume
                        .recv_timeout(Duration::from_secs(5))
                        .expect("coordinator lock remained held during source.recheck()");
                }
                Ok(())
            }
            fn acquire(&mut self) -> Result<Option<(Instant, Self::Image)>, ProviderError> {
                if self.emitted {
                    return Ok(None);
                }
                self.emitted = true;
                std::thread::sleep(Duration::from_millis(2));
                Ok(Some((Instant::now(), 7)))
            }
            fn encode(
                &mut self,
                image: Self::Image,
                _: bool,
                _: u32,
            ) -> Result<Output<Self::Encoded>, ProviderError> {
                Ok(Output::Whole {
                    data: image,
                    independent: true,
                })
            }
            fn poll(&mut self) -> Result<Output<Self::Encoded>, ProviderError> {
                Ok(Output::Pending)
            }
        }

        let mut env = TestHost::start();
        let viewer = env.admit_viewer("dev-b");
        let TestHost {
            pres,
            mut host,
            owner,
            ..
        } = env;

        let surface = Surface::open(&mut host, &owner, pres).unwrap();
        let mut feed = Feed::new(
            surface,
            BlockingRecheckSource {
                gate: Mutex::new(None),
                emitted: false,
            },
        );
        let mut owner_rx = feed.subscribe(&mut host, &owner).unwrap();
        let mut viewer_rx = feed.subscribe(&mut host, &viewer).unwrap();
        assert!(feed.advance(&mut host, 6000).unwrap());

        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        *feed.source.as_ref().unwrap().gate.lock().unwrap() = Some((entered_tx, resume_rx));

        let shared_host = Arc::new(Mutex::new(host));
        let bg_host = shared_host.clone();
        let delivered_viewer = Arc::new(AtomicBool::new(false));
        let delivered_flag = delivered_viewer.clone();
        let handle = std::thread::spawn(move || {
            let res = feed.deliver_unlocked(&*bg_host, &mut viewer_rx, |_, _, _| {
                delivered_flag.store(true, Ordering::SeqCst);
                true
            });
            (feed, res)
        });

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("source.recheck entered");
        {
            let mut locked = shared_host
                .try_lock()
                .expect("coordinator mutex must be released during blocking source.recheck()");
            locked.disconnect("dev-b").unwrap();
        }
        resume_tx.send(()).unwrap();

        let (mut feed, viewer_result) = handle.join().unwrap();
        assert!(
            viewer_result.is_err(),
            "disconnected viewer must fail closed after source.recheck() completes"
        );
        assert!(
            !delivered_viewer.load(Ordering::SeqCst),
            "disconnected viewer must not receive the picture"
        );

        // Removing a single viewer must NOT retire the shared feed: the owner still receives it.
        let mut owner_delivered = false;
        assert!(
            feed.deliver_unlocked(&*shared_host, &mut owner_rx, |_, _, _| {
                owner_delivered = true;
                true
            })
            .unwrap()
        );
        assert!(owner_delivered);
    }

    #[test]
    fn allows_video_packet_rejects_independently_disconnected_viewer() {
        use super::super::bridge::AccessUnit;
        use super::video;

        struct VideoSource {
            format: StreamFormat,
        }

        impl WindowSource for VideoSource {
            type Image = ();
            type Encoded = AccessUnit;

            fn stream_format(&self) -> Result<StreamFormat, ProviderError> {
                Ok(self.format)
            }
            fn recheck(&mut self) -> Result<(), ProviderError> {
                Ok(())
            }
            fn acquire(&mut self) -> Result<Option<(Instant, Self::Image)>, ProviderError> {
                Ok(None)
            }
            fn encode(
                &mut self,
                _: Self::Image,
                _: bool,
                _: u32,
            ) -> Result<Output<Self::Encoded>, ProviderError> {
                Ok(Output::Pending)
            }
            fn poll(&mut self) -> Result<Output<Self::Encoded>, ProviderError> {
                Ok(Output::Pending)
            }
        }

        let mut env = TestHost::start();
        let viewer = env.admit_viewer("dev-b");
        let TestHost {
            pres,
            mut host,
            owner,
            ..
        } = env;

        let format = test_video_format();
        let surface = Surface::open(&mut host, &owner, pres).unwrap();
        let mut feed = Feed::paced(surface, VideoSource { format }, format);

        let (owner_senders, _) = video::subscribe(
            &mut host,
            &owner,
            video::Request {
                challenge: [1; 16],
                selection: 1,
                presentation: 2,
                revision: 1,
                viewer: false,
            },
            &mut [&mut feed],
        )
        .unwrap();
        let (viewer_senders, _) = video::subscribe(
            &mut host,
            &viewer,
            video::Request {
                challenge: [2; 16],
                selection: 1,
                presentation: 2,
                revision: 1,
                viewer: true,
            },
            &mut [&mut feed],
        )
        .unwrap();
        let owner_track = owner_senders[0].window_key();
        let viewer_track = viewer_senders[0].window_key();

        assert!(host.allows_video_packet(&owner, owner_track));
        assert!(host.allows_video_packet(&viewer, viewer_track));

        // Independently disconnecting the viewer revokes its packet authority
        // immediately while keeping the owner's track live.
        host.disconnect("dev-b").unwrap();
        assert!(!host.allows_video_packet(&viewer, viewer_track));
        assert!(host.allows_video_packet(&owner, owner_track));
    }

    #[test]
    fn checked_source_defaults_bracket_work_with_pre_and_post_checks_and_reject_drift() {
        use std::{cell::Cell, rc::Rc};

        type Counter = Rc<Cell<usize>>;
        type FailAt = Rc<Cell<Option<usize>>>;

        struct CheckedSource {
            checks: Counter,
            fail_at: FailAt,
            acquires: Counter,
            encodes: Counter,
            polls: Counter,
        }

        impl CheckedSource {
            fn new() -> (Self, Counter, FailAt, Counter, Counter, Counter) {
                let checks = Rc::new(Cell::new(0));
                let fail_at = Rc::new(Cell::new(None));
                let acquires = Rc::new(Cell::new(0));
                let encodes = Rc::new(Cell::new(0));
                let polls = Rc::new(Cell::new(0));
                (
                    Self {
                        checks: checks.clone(),
                        fail_at: fail_at.clone(),
                        acquires: acquires.clone(),
                        encodes: encodes.clone(),
                        polls: polls.clone(),
                    },
                    checks,
                    fail_at,
                    acquires,
                    encodes,
                    polls,
                )
            }
        }

        impl WindowSource for CheckedSource {
            type Image = u64;
            type Encoded = u64;

            fn recheck(&mut self) -> Result<(), ProviderError> {
                let next = self.checks.get() + 1;
                self.checks.set(next);
                if self.fail_at.get() == Some(next) {
                    return Err(ProviderError::Unavailable);
                }
                Ok(())
            }
            fn acquire(&mut self) -> Result<Option<(Instant, Self::Image)>, ProviderError> {
                self.acquires.set(self.acquires.get() + 1);
                Ok(Some((Instant::now(), 1)))
            }
            fn encode(
                &mut self,
                image: Self::Image,
                _: bool,
                _: u32,
            ) -> Result<Output<Self::Encoded>, ProviderError> {
                self.encodes.set(self.encodes.get() + 1);
                Ok(Output::Whole {
                    data: image,
                    independent: true,
                })
            }
            fn poll(&mut self) -> Result<Output<Self::Encoded>, ProviderError> {
                self.polls.set(self.polls.get() + 1);
                Ok(Output::Pending)
            }
        }

        // Each checked operation runs a pre-check before mutable work and a
        // post-check after it; failure on either side propagates as Err.
        for operation in ["acquire", "encode", "poll"] {
            for (fail_at, expected_checks, expected_work) in
                [(Some(1), 1, 0), (Some(2), 2, 1), (None, 2, 1)]
            {
                let (mut source, checks, fail, acquires, encodes, polls) = CheckedSource::new();
                fail.set(fail_at);
                let result = match operation {
                    "acquire" => source.acquire_checked().map(|_| ()),
                    "encode" => source.encode_checked(1, true, 6000).map(|_| ()),
                    "poll" => source.poll_checked().map(|_| ()),
                    _ => unreachable!(),
                };
                assert_eq!(
                    checks.get(),
                    expected_checks,
                    "{operation} brackets its mutable work with checks"
                );
                let work = match operation {
                    "acquire" => acquires.get(),
                    "encode" => encodes.get(),
                    "poll" => polls.get(),
                    _ => unreachable!(),
                };
                assert_eq!(
                    work, expected_work,
                    "{operation} must stop before or propagate after the actual mutable work"
                );
                if fail_at.is_some() {
                    assert_eq!(result, Err(ProviderError::Unavailable));
                } else {
                    assert!(result.is_ok());
                }
            }
        }
    }

    #[test]
    fn feed_uses_checked_operations_and_keeps_final_delivery_check() {
        use std::sync::atomic::AtomicUsize;

        struct CountSource {
            rechecks: Arc<AtomicUsize>,
            acquires: Arc<AtomicUsize>,
            encodes: Arc<AtomicUsize>,
            polls: Arc<AtomicUsize>,
        }
        impl WindowSource for CountSource {
            type Image = u64;
            type Encoded = u64;

            fn recheck(&mut self) -> Result<(), ProviderError> {
                self.rechecks.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            fn acquire(&mut self) -> Result<Option<(Instant, Self::Image)>, ProviderError> {
                self.acquires.fetch_add(1, Ordering::SeqCst);
                Ok(Some((Instant::now(), 1)))
            }
            fn encode(
                &mut self,
                _: Self::Image,
                _: bool,
                _: u32,
            ) -> Result<Output<Self::Encoded>, ProviderError> {
                self.encodes.fetch_add(1, Ordering::SeqCst);
                Ok(Output::Pending)
            }
            fn poll(&mut self) -> Result<Output<Self::Encoded>, ProviderError> {
                self.polls.fetch_add(1, Ordering::SeqCst);
                Ok(Output::Whole {
                    data: 1,
                    independent: true,
                })
            }
        }

        let TestHost {
            pres,
            mut host,
            owner,
            ..
        } = TestHost::start();
        let surface = Surface::open(&mut host, &owner, pres).unwrap();
        let rechecks = Arc::new(AtomicUsize::new(0));
        let acquires = Arc::new(AtomicUsize::new(0));
        let encodes = Arc::new(AtomicUsize::new(0));
        let polls = Arc::new(AtomicUsize::new(0));
        let mut feed = Feed::new(
            surface,
            CountSource {
                rechecks: rechecks.clone(),
                acquires: acquires.clone(),
                encodes: encodes.clone(),
                polls: polls.clone(),
            },
        );
        let mut receiver = feed.subscribe(&mut host, &owner).unwrap();
        std::thread::sleep(Duration::from_millis(1));
        // Acquire and Encode keep full pre/post checks; output is pending.
        assert!(!feed.advance(&mut host, 6000).unwrap());
        assert_eq!(
            (
                rechecks.load(Ordering::SeqCst),
                acquires.load(Ordering::SeqCst),
                encodes.load(Ordering::SeqCst),
                polls.load(Ordering::SeqCst),
            ),
            (4, 1, 1, 0)
        );
        // Poll keeps full pre/post checks and completes one picture.
        assert!(feed.advance(&mut host, 6000).unwrap());
        assert_eq!(
            (
                rechecks.load(Ordering::SeqCst),
                acquires.load(Ordering::SeqCst),
                encodes.load(Ordering::SeqCst),
                polls.load(Ordering::SeqCst),
            ),
            (6, 1, 1, 1)
        );
        // Final recipient delivery still runs its own post-isolation check.
        assert!(
            feed.deliver(&mut host, &mut receiver, |_, _, _| true)
                .unwrap()
        );
        assert_eq!(rechecks.load(Ordering::SeqCst), 7);
    }

    #[test]
    fn subscribe_unlocked_releases_coordinator_lock_across_recheck_and_reply_send() {
        use super::super::bridge::AccessUnit;
        use super::video;
        use std::sync::mpsc;
        use zeroize::Zeroizing;

        struct GateSource {
            format: StreamFormat,
            gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
        }

        impl WindowSource for GateSource {
            type Image = ();
            type Encoded = AccessUnit;

            fn stream_format(&self) -> Result<StreamFormat, ProviderError> {
                Ok(self.format)
            }
            fn recheck(&mut self) -> Result<(), ProviderError> {
                if let Some((tx, rx)) = self.gate.lock().unwrap().take() {
                    tx.send(()).unwrap();
                    rx.recv_timeout(Duration::from_secs(5))
                        .expect("coordinator lock remained held during subscribe source.recheck()");
                }
                Ok(())
            }
            fn acquire(&mut self) -> Result<Option<(Instant, Self::Image)>, ProviderError> {
                Ok(None)
            }
            fn encode(
                &mut self,
                _: Self::Image,
                _: bool,
                _: u32,
            ) -> Result<Output<Self::Encoded>, ProviderError> {
                Ok(Output::Pending)
            }
            fn poll(&mut self) -> Result<Output<Self::Encoded>, ProviderError> {
                Ok(Output::Pending)
            }
        }

        let TestHost {
            pres,
            mut host,
            owner,
            ..
        } = TestHost::start();

        let format = test_video_format();
        let surface = Surface::open(&mut host, &owner, pres).unwrap();
        let (recheck_tx, recheck_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let mut feed = Feed::paced(
            surface,
            GateSource {
                format,
                gate: Mutex::new(Some((recheck_tx, resume_rx))),
            },
            format,
        );

        let request = video::Request {
            challenge: [3; 16],
            selection: 1,
            presentation: 2,
            revision: 1,
            viewer: false,
        };
        let shared_host = Arc::new(Mutex::new(host));
        let bg_host = shared_host.clone();
        let send_host = shared_host.clone();
        let owner_bg = owner.clone();
        let conn = Arc::new(());
        let conn_weak = Arc::downgrade(&conn);
        let handle = std::thread::spawn(move || {
            let mut lock_ref = &*bg_host;
            video::subscribe_inner_unlocked(
                &mut lock_ref,
                &owner_bg,
                request,
                &mut [&mut feed],
                false,
                Some(conn_weak),
                |id, tracks, _, _| {
                    let mut secret = Zeroizing::new([0x55; 32]);
                    let token = owner_bg.workspace_token();
                    video::Invitation::issue(
                        &mut secret,
                        id,
                        &token,
                        owner_bg.generation,
                        request,
                        tracks,
                    )
                },
                |_reply| {
                    // Must acquire coordinator mutex while writing reply without deadlocking!
                    let _guard = send_host
                        .try_lock()
                        .expect("coordinator mutex must be released during subscribe reply send");
                    // Simulate failed socket write to verify layout invalidation.
                    false
                },
            )
        });

        recheck_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("source.recheck entered");
        {
            let _guard = shared_host
                .try_lock()
                .expect("coordinator mutex must be released during subscribe source.recheck()");
        }
        resume_tx.send(()).unwrap();

        assert!(matches!(
            handle.join().unwrap(),
            Err(video::Error::Unavailable)
        ));
        // Failed reply send must have invalidated the route's tracks while preserving revision floor.
        let guard = shared_host.lock().unwrap();
        assert!(!guard.allows_video_packet(&owner, (1, 1)));
    }
}
