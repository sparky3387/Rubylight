//! Client-side reducer for a negotiated Nightjar Work session
//! (`docs/designs/32-workstation-mode.md` in the Rubylight repository).
//!
//! It is shared by Android and desktop and makes no I/O, clock or randomness decisions. The host
//! owns grants, authorization, isolation evidence, lifecycle and revocation; this reducer keeps
//! only the client's side of the negotiated attachment:
//!
//! * A scope becomes active only from a fresh, affirmative, isolation-verified host attachment
//!   that matches the client's explicit request and expected selection revision.
//! * Unknown or unsupported offers stay dormant; Work never falls back to ordinary Desktop.
//! * Handoff, disconnect, network loss and isolation loss discard presented frames and queued
//!   input and retire every old response, frame and input token.
//! * A viewer is scoped to one presentation and never owns input; losing an owner never promotes
//!   a viewer.
//! * Disconnect keeps the workstation running on the host and never signs out.
//!
//! Snapshot and diagnostic types contain only enums and opaque numeric identifiers. They never
//! carry device or account names, titles, file names, clipboard text or other user content.

pub mod audio;
pub mod browser;
pub mod catalog;
pub mod files;
pub mod home;
pub mod panel;
pub mod webauthn;
pub mod windows;

pub use audio::{AudioBinding, AudioDirection};
pub use webauthn::{
    CancelReason as WebAuthnCancelReason, CancelledPrompt as WebAuthnCancelledPrompt,
    CeremonyError as WebAuthnCeremonyError, CeremonyPrompt as WebAuthnCeremonyPrompt,
    CeremonyState as WebAuthnCeremonyState, WebAuthnBinding, WebAuthnCeremony,
};

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, Weak};

// Only the session holds a strong reference to this consent. Its resources
// belong to the transport layer and must never appear in policy snapshots.
struct Consent(Mutex<ConsentState>);

enum ConsentState {
    Pending,
    Live { _stream: Arc<dyn Send + Sync> },
    Retired,
}

impl std::fmt::Debug for Consent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Consent")
    }
}

impl Consent {
    fn new(session: &WorkSession) -> Result<Arc<Self>, Refusal> {
        let consent = Arc::new(Self(Mutex::new(ConsentState::Pending)));
        session.video.track_consent(&consent)?;
        Ok(consent)
    }

    fn active(&self) -> bool {
        self.0
            .lock()
            .is_ok_and(|state| !matches!(*state, ConsentState::Retired))
    }

    fn retire(&self) {
        let old = std::mem::replace(
            &mut *self.0.lock().unwrap_or_else(|e| e.into_inner()),
            ConsentState::Retired,
        );
        // Resource destructors must run outside both the consent and video locks.
        drop(old);
    }

    fn retain<T: Send + Sync + 'static>(&self, stream: T) -> Result<Weak<T>, Refusal> {
        let mut state = self.0.lock().map_err(|_| Refusal::StaleResponse)?;
        if !matches!(*state, ConsentState::Pending) {
            return Err(Refusal::StaleResponse);
        }
        let stream = Arc::new(stream);
        let reference = Arc::downgrade(&stream);
        *state = ConsentState::Live { _stream: stream };
        Ok(reference)
    }
}

/// A pending clipboard exchange belongs to this particular local Work
/// attachment. Generation and presentation numbers can repeat on another PC.
pub struct ClipboardBinding {
    local: Weak<Consent>,
    stamp: FrameStamp,
}

impl ClipboardBinding {
    /// Keep a private stream alive only while this exact consent exists.
    /// Even a completely idle adapter loses its channel on stop or replacement.
    pub fn retain_stream<T: Send + Sync + 'static>(
        &self,
        session: &WorkSession,
        stream: T,
    ) -> Result<Weak<T>, Refusal> {
        self.check(session)?;
        self.local
            .upgrade()
            .ok_or(Refusal::StaleResponse)?
            .retain(stream)
    }

    pub fn check(&self, session: &WorkSession) -> Result<FrameStamp, Refusal> {
        if !session
            .clipboard
            .as_ref()
            .is_some_and(|active| self.local.ptr_eq(&Arc::downgrade(active)))
        {
            return Err(Refusal::StaleResponse);
        }
        session.check_presented_owner(self.stamp)?;
        Ok(self.stamp)
    }
}

/// Bounds queued input so a slow dispatch path cannot grow without limit.
pub const MAX_QUEUED_INPUT: usize = 256;

/// An opaque host-issued identifier for one shared presentation. It never carries a window title
/// or any other user content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PresentationId(u64);

impl PresentationId {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// A client request token; a late reply for another request is stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestId(u64);

impl RequestId {
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// An opaque token for one queued input event. It is bound to the active generation and expected
/// selection revision and can be dispatched once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InputId {
    generation: u64,
    selection_revision: u64,
    sequence: u64,
}

impl InputId {
    pub const fn generation(self) -> u64 {
        self.generation
    }

    pub const fn selection_revision(self) -> u64 {
        self.selection_revision
    }
}

/// How this client participates in a shared Work presentation. `Control` is the single input
/// owner; `Viewer` only receives the selected presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Viewer,
    Control,
}

/// The explicit scope this client asks the host to attach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scope {
    pub presentation: PresentationId,
    pub role: Role,
}

impl Scope {
    pub const fn owns_input(self) -> bool {
        matches!(self.role, Role::Control)
    }
}

/// What the host announced during Work capability negotiation. No wire values are allocated here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkOffer {
    /// Host offers a Work configuration this client implements.
    Compatible,
    /// Host offers Work only in an unknown or unsupported configuration.
    UnsupportedConfiguration,
    /// Host does not offer Work.
    Unavailable,
}

/// A structured host refusal. Permission policy stays on the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostRefusal {
    NotPermitted,
    Busy,
    Unsupported,
    IsolationLost,
    Stale,
}

/// The result of the host's answer to one explicit attach request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentResult {
    Affirmative {
        generation: u64,
        isolation_verified: bool,
        scope: Scope,
    },
    Refused(HostRefusal),
}

/// A host reply to a client attach request. `request` and `selection_revision` must echo the
/// outstanding [`AttachRequest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttachmentResponse {
    pub request: RequestId,
    pub selection_revision: u64,
    pub result: AttachmentResult,
}

/// The client's explicit attach request, also echoed by the host reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttachRequest {
    pub request: RequestId,
    pub selection_revision: u64,
    pub scope: Scope,
}

/// A bound attachment accepted from a fresh, affirmative, isolated host reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttachmentAccepted {
    pub generation: u64,
    pub selection_revision: u64,
    pub scope: Scope,
}

/// Metadata of one presentation frame. It intentionally carries no pixels, titles or content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameStamp {
    pub generation: u64,
    pub selection_revision: u64,
    pub presentation: PresentationId,
}

/// Why the client dropped an active or pending scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LossReason {
    IsolationLost,
    IdentityChanged,
    Revoked,
    BoundaryUnverified,
}

/// The Work session phase on the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Never negotiated, or the host offered an unknown or unsupported configuration.
    Dormant,
    /// Compatible Work is offered; no explicit attachment has been requested.
    Negotiated,
    /// An explicit attach request is outstanding.
    Attaching,
    /// The host confirmed an isolated attachment for the active scope.
    Attached,
    /// The client is disconnected from an attachment; work keeps running on the host.
    Detached,
    /// Isolation or authorization was lost; active work and pending state were cleared.
    Blocked,
    /// The host ended the workstation.
    Ended,
}

/// Why an operation was refused or dropped. This is a content-free code, not host prose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Dormant,
    Blocked,
    Ended,
    NotAttached,
    StaleResponse,
    StaleFrame,
    StaleInput,
    StaleHandoff,
    NotIsolated,
    ScopeMismatch,
    PresentationMismatch,
    HostRefused(HostRefusal),
    NotOwner,
    QueueFull,
    InvalidPresentation,
    Exhausted,
}

/// Client-side cleanup the caller must apply for a transition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Effects {
    /// Stop presenting or decoding the old scope's media.
    pub stop_media: bool,
    /// Drop presented frames so stale or private content is not left visible.
    pub clear_frames: bool,
    /// Discard queued input and release any held input state.
    pub release_input: bool,
    /// The workstation keeps running on the host; do not send an end or sign-out request.
    pub keep_work_running: bool,
}

impl Effects {
    pub const fn is_empty(self) -> bool {
        !self.stop_media && !self.clear_frames && !self.release_input && !self.keep_work_running
    }

    const fn stop_live(keep_running: bool) -> Self {
        Self {
            stop_media: true,
            clear_frames: true,
            release_input: true,
            keep_work_running: keep_running,
        }
    }
}

/// What the client can apply after its explicit attach request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttachBegin {
    pub request: AttachRequest,
    pub effects: Effects,
}

/// The result of a user disconnect. It never ends or signs out the workstation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisconnectOutcome {
    pub effects: Effects,
    /// Always false: disconnect leaves the workstation running on the host.
    pub signed_out: bool,
}

/// Content-free reason recorded for the most recent transition or rejection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    OfferUnavailable,
    UnsupportedConfiguration,
    Negotiated,
    AttachRequested,
    Attached,
    AttachRefused,
    StaleResponse,
    StaleHandoff,
    NotIsolated,
    ScopeMismatch,
    Handoff,
    FrameRejected,
    InputRejected,
    ConnectionLost,
    Loss(LossReason),
    Disconnected,
    Ended,
}

/// A diagnostic event with only enums and opaque numeric fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub notice: Notice,
    pub phase: Phase,
    pub generation: Option<u64>,
    pub selection_revision: u64,
}

/// A content-free snapshot of the client Work session for diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub phase: Phase,
    pub generation: Option<u64>,
    pub selection_revision: u64,
    pub scope: Option<Scope>,
    pub pending: Option<AttachRequest>,
    pub presented: Option<FrameStamp>,
    pub queued_input: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveAttachment {
    generation: u64,
    selection_revision: u64,
    scope: Scope,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingAttach {
    request: RequestId,
    selection_revision: u64,
    scope: Scope,
}

#[derive(Debug, Default)]
struct ControllerTransport {
    owner: Arc<()>,
    connection: std::sync::OnceLock<Weak<()>>,
}

/// The portable client Work session reducer. It receives plain values and returns decisions;
/// the host remains the authority for ACLs, grants, isolation evidence and lifecycle.
#[derive(Debug)]
pub struct WorkSession {
    phase: Phase,
    selection_revision: u64,
    generation_floor: u64,
    next_request: u64,
    next_input: u64,
    active: Option<ActiveAttachment>,
    transport: Option<ControllerTransport>,
    pending: Option<PendingAttach>,
    presented: Option<FrameStamp>,
    video: windows::VideoState,
    queued: BTreeSet<InputId>,
    catalog: Option<catalog::Catalog>,
    clipboard: Option<Arc<Consent>>,
    audio: audio::AudioBindings,
    webauthn: Option<Arc<Consent>>,
    files: files::Files,
    catalog_retired: bool,
    diagnostic: Option<Diagnostic>,
}

impl Default for WorkSession {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkSession {
    /// A new session starts dormant until the host offers a compatible Work configuration.
    pub const fn new() -> Self {
        Self {
            phase: Phase::Dormant,
            selection_revision: 0,
            generation_floor: 0,
            next_request: 0,
            next_input: 0,
            active: None,
            transport: None,
            pending: None,
            presented: None,
            video: windows::VideoState::new(),
            queued: BTreeSet::new(),
            catalog: None,
            clipboard: None,
            audio: audio::AudioBindings::new(),
            webauthn: None,
            files: files::Files::new(),
            catalog_retired: false,
            diagnostic: None,
        }
    }

    pub const fn phase(&self) -> Phase {
        self.phase
    }

    /// The active host generation, only while attached.
    pub fn generation(&self) -> Option<u64> {
        self.active.map(|active| active.generation)
    }

    pub const fn selection_revision(&self) -> u64 {
        self.selection_revision
    }

    /// The active explicit scope, only while attached.
    pub fn scope(&self) -> Option<Scope> {
        self.active.map(|active| active.scope)
    }

    pub fn pending_request(&self) -> Option<AttachRequest> {
        self.pending.map(|pending| AttachRequest {
            request: pending.request,
            selection_revision: pending.selection_revision,
            scope: pending.scope,
        })
    }

    pub fn presented_frame(&self) -> Option<FrameStamp> {
        // Dropping the authenticated video binding invalidates all local
        // sharing consent, even through a previously borrowed WorkSession.
        self.presented
            .filter(|_| !self.video.is_orphaned() && !self.transport_lost())
    }

    pub fn queued_input_len(&self) -> usize {
        self.queued.len()
    }

    pub const fn diagnostic(&self) -> Option<Diagnostic> {
        self.diagnostic
    }

    /// Work never silently degrades into an ordinary Desktop or game stream on refusal or loss.
    /// Entering normal Desktop is always a separate explicit user action outside this reducer.
    pub const fn may_fallback_to_desktop(&self) -> bool {
        false
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            phase: self.phase,
            generation: self.generation(),
            selection_revision: self.selection_revision,
            scope: self.scope(),
            pending: self.pending_request(),
            presented: self.presented_frame(),
            queued_input: self.queued.len(),
        }
    }

    /// Apply the host's Work capability offer. Unknown or unsupported configurations stay
    /// dormant; an active session that loses compatibility is cleared, never switched to
    /// ordinary Desktop.
    pub fn negotiate(&mut self, offer: WorkOffer) -> Effects {
        if self.phase == Phase::Ended {
            return Effects::default();
        }
        match offer {
            WorkOffer::Compatible => {
                if matches!(self.phase, Phase::Dormant | Phase::Blocked) {
                    self.phase = Phase::Negotiated;
                    self.record(Notice::Negotiated);
                }
                Effects::default()
            }
            WorkOffer::UnsupportedConfiguration | WorkOffer::Unavailable => {
                // Losing the offer clears local access, without ending work on the host.
                self.stop_files();
                let effects = self.clear_live(true);
                self.retire_selection();
                self.phase = Phase::Dormant;
                self.record(match offer {
                    WorkOffer::UnsupportedConfiguration => Notice::UnsupportedConfiguration,
                    _ => Notice::OfferUnavailable,
                });
                effects
            }
        }
    }

    /// Explicitly request a scope. A new request retires any previous request or attachment,
    /// clears frames and queued input, and advances the expected selection revision.
    pub fn begin_attach(&mut self, scope: Scope) -> Result<AttachBegin, Refusal> {
        match self.phase {
            Phase::Dormant => return Err(Refusal::Dormant),
            Phase::Blocked => return Err(Refusal::Blocked),
            Phase::Ended => return Err(Refusal::Ended),
            Phase::Negotiated | Phase::Attaching | Phase::Attached | Phase::Detached => {}
        }
        if scope.presentation.raw() == 0 {
            return Err(Refusal::InvalidPresentation);
        }
        self.selection_revision = self
            .selection_revision
            .checked_add(1)
            .ok_or(Refusal::Exhausted)?;
        self.next_request = self.next_request.checked_add(1).ok_or(Refusal::Exhausted)?;
        if self.phase != Phase::Detached || !scope.owns_input() {
            self.stop_files();
        } else {
            self.files.resume_only(scope.presentation);
        }
        let effects = self.clear_live(true);
        let request = RequestId(self.next_request);
        let pending = PendingAttach {
            request,
            selection_revision: self.selection_revision,
            scope,
        };
        self.pending = Some(pending);
        self.phase = Phase::Attaching;
        self.record(Notice::AttachRequested);
        Ok(AttachBegin {
            request: AttachRequest {
                request,
                selection_revision: pending.selection_revision,
                scope,
            },
            effects,
        })
    }

    /// Accept or refuse the host's answer to the outstanding attach request. Only a fresh,
    /// affirmative, isolation-verified reply matching the explicit request and scope activates
    /// the session. Late replies from an older request or selection revision never activate.
    pub fn receive_attachment(
        &mut self,
        response: AttachmentResponse,
    ) -> Result<AttachmentAccepted, Refusal> {
        match self.phase {
            Phase::Dormant => return Err(Refusal::Dormant),
            Phase::Blocked => return Err(Refusal::Blocked),
            Phase::Ended => return Err(Refusal::Ended),
            Phase::Attaching => {}
            Phase::Negotiated | Phase::Attached | Phase::Detached => {
                self.record(Notice::StaleResponse);
                return Err(Refusal::StaleResponse);
            }
        }
        let Some(pending) = self.pending else {
            self.record(Notice::StaleResponse);
            return Err(Refusal::StaleResponse);
        };
        if response.request != pending.request
            || response.selection_revision != pending.selection_revision
        {
            self.record(Notice::StaleResponse);
            return Err(Refusal::StaleResponse);
        }
        match response.result {
            AttachmentResult::Affirmative {
                generation,
                isolation_verified,
                scope,
            } => {
                if generation == 0 || generation < self.generation_floor {
                    self.record(Notice::StaleResponse);
                    return Err(Refusal::StaleResponse);
                }
                if !isolation_verified {
                    self.stop_files();
                    self.pending = None;
                    self.active = None;
                    self.presented = None;
                    self.queued.clear();
                    self.audio.clear();
                    self.stop_webauthn();
                    self.generation_floor = self.generation_floor.max(generation);
                    self.retire_selection();
                    self.phase = Phase::Blocked;
                    self.record(Notice::NotIsolated);
                    return Err(Refusal::NotIsolated);
                }
                if scope != pending.scope {
                    self.stop_files();
                    // The host cannot silently widen or change the explicit scope.
                    self.pending = None;
                    self.retire_selection();
                    self.phase = Phase::Negotiated;
                    self.record(Notice::ScopeMismatch);
                    return Err(Refusal::ScopeMismatch);
                }
                self.generation_floor = self.generation_floor.max(generation);
                self.transport = Some(ControllerTransport::default());
                self.active = Some(ActiveAttachment {
                    generation,
                    selection_revision: pending.selection_revision,
                    scope,
                });
                self.pending = None;
                self.presented = None;
                self.queued.clear();
                self.audio.clear();
                self.stop_webauthn();
                self.phase = Phase::Attached;
                self.record(Notice::Attached);
                Ok(AttachmentAccepted {
                    generation,
                    selection_revision: pending.selection_revision,
                    scope,
                })
            }
            AttachmentResult::Refused(reason) => {
                self.stop_files();
                self.pending = None;
                self.retire_selection();
                if reason == HostRefusal::IsolationLost {
                    self.active = None;
                    self.presented = None;
                    self.queued.clear();
                    self.audio.clear();
                    self.stop_webauthn();
                    self.phase = Phase::Blocked;
                    self.record(Notice::NotIsolated);
                } else {
                    self.phase = Phase::Negotiated;
                    self.record(Notice::AttachRefused);
                }
                Err(Refusal::HostRefused(reason))
            }
        }
    }

    /// The host moved ownership (or replaced this attachment) at `generation`. Old frames and
    /// queued input are discarded, pending replies are retired, and work keeps running. A viewer
    /// is never promoted; a fresh explicit attach is required for either role.
    pub fn handoff(
        &mut self,
        generation: u64,
        selection_revision: u64,
    ) -> Result<Effects, Refusal> {
        match self.phase {
            Phase::Dormant => return Err(Refusal::Dormant),
            Phase::Blocked => return Err(Refusal::Blocked),
            Phase::Ended => return Err(Refusal::Ended),
            _ => {}
        }
        if !matches!(self.phase, Phase::Attached | Phase::Attaching)
            || (self.active.is_none() && self.pending.is_none())
        {
            return Err(Refusal::NotAttached);
        }
        // The host can transfer control without restarting the workstation. A delayed
        // notification for the previous attachment can still have the same generation.
        if selection_revision != self.selection_revision
            || generation == 0
            || generation < self.generation_floor
            || self
                .active
                .is_some_and(|active| generation < active.generation)
        {
            self.record(Notice::StaleHandoff);
            return Err(Refusal::StaleHandoff);
        }
        self.stop_files();
        self.clear_live(true);
        self.retire_selection();
        self.generation_floor = self.generation_floor.max(generation);
        self.phase = Phase::Detached;
        self.record(Notice::Handoff);
        Ok(Effects::stop_live(true))
    }

    /// Require one live transport for all controller services. Pin both
    /// ends only after checking presentation and the transport’s old owner.
    pub fn pin_controller(
        &self,
        stamp: FrameStamp,
        connection: Weak<()>,
        pin_owner: impl FnOnce(Weak<()>) -> bool,
    ) -> Result<(), Refusal> {
        self.check_presented_owner(stamp)?;
        self.pin_video_transport(stamp, connection, pin_owner)
    }

    /// A video subscription has to precede presentation. It can only bind
    /// the attached selection and grants no input or peripheral consent.
    pub fn pin_video_transport(
        &self,
        stamp: FrameStamp,
        connection: Weak<()>,
        pin_owner: impl FnOnce(Weak<()>) -> bool,
    ) -> Result<(), Refusal> {
        if self.phase != Phase::Attached {
            return Err(Refusal::NotAttached);
        }
        self.media_scope(stamp)?;
        let link = self.transport.as_ref().ok_or(Refusal::NotAttached)?;
        if connection.strong_count() == 0
            || link
                .connection
                .get()
                .is_some_and(|id| !id.ptr_eq(&connection))
            || !pin_owner(Arc::downgrade(&link.owner))
            || !link
                .connection
                .get_or_init(|| connection.clone())
                .ptr_eq(&connection)
        {
            return Err(Refusal::StaleResponse);
        }
        Ok(())
    }

    fn controller_id(&self) -> Option<&Weak<()>> {
        self.transport.as_ref()?.connection.get()
    }

    fn transport_lost(&self) -> bool {
        self.controller_id()
            .is_some_and(|id| id.strong_count() == 0)
    }

    /// Delayed transport teardown must never detach a replacement.
    pub fn controller_lost(&mut self, connection: &Weak<()>) -> Effects {
        if self.controller_id().is_some_and(|id| id.ptr_eq(connection)) {
            self.connection_lost()
        } else {
            Effects::default()
        }
    }

    fn media_scope(&self, frame: FrameStamp) -> Result<Scope, Refusal> {
        let active = self.active.ok_or(Refusal::StaleFrame)?;
        if self.transport_lost()
            || frame.generation != active.generation
            || frame.selection_revision != active.selection_revision
        {
            return Err(Refusal::StaleFrame);
        }
        if frame.presentation != active.scope.presentation {
            return Err(Refusal::PresentationMismatch);
        }
        Ok(active.scope)
    }

    /// Check the immutable stamp of a decoded audio block at playout time.
    /// The workstation mix is private to the controller. An invitation to see
    /// one presentation cannot authorize hearing other apps. The host still
    /// requires a separate playback grant before sending any blocks.
    pub fn validate_playback(&self, stamp: FrameStamp) -> Result<(), Refusal> {
        if self.video.is_orphaned() {
            return Err(Refusal::StaleFrame);
        }
        if self.media_scope(stamp)?.role != Role::Control {
            return Err(Refusal::NotOwner);
        }
        Ok(())
    }

    fn check_presented_owner(&self, stamp: FrameStamp) -> Result<(), Refusal> {
        if self.phase != Phase::Attached {
            return Err(Refusal::StaleFrame);
        }
        if !self.media_scope(stamp)?.owns_input() {
            return Err(Refusal::NotOwner);
        }
        if self.presented_frame() != Some(stamp) {
            return Err(Refusal::StaleFrame);
        }
        Ok(())
    }

    /// Begin only on an explicit sharing decision by the current owner.
    /// Rebinding invalidates even a delayed grant for the same presentation.
    pub fn begin_clipboard(&mut self, stamp: FrameStamp) -> Result<ClipboardBinding, Refusal> {
        self.check_presented_owner(stamp)?;
        let consent = Consent::new(self)?;
        let binding = self.clipboard.insert(consent);
        Ok(ClipboardBinding {
            local: Arc::downgrade(binding),
            stamp,
        })
    }

    pub fn stop_clipboard(&mut self) {
        self.clipboard = None;
    }

    /// Validate metadata of a presentation frame. Wrong generations, revisions or presentations
    /// are rejected, and a lost/handed-off attachment has no valid frames.
    pub fn accept_frame(&mut self, frame: FrameStamp) -> Result<(), Refusal> {
        if let Err(reason) = self.media_scope(frame) {
            self.record(Notice::FrameRejected);
            return Err(reason);
        }
        self.presented = Some(frame);
        Ok(())
    }

    /// Queue an input event for the active input owner. Viewers, pending attachments, detached
    /// sessions and blocked sessions cannot queue input.
    pub fn queue_input(&mut self) -> Result<InputId, Refusal> {
        match self.phase {
            Phase::Attached => {}
            Phase::Dormant => return Err(Refusal::Dormant),
            Phase::Blocked => return Err(Refusal::Blocked),
            Phase::Ended => return Err(Refusal::Ended),
            Phase::Negotiated | Phase::Attaching | Phase::Detached => {
                return Err(Refusal::NotAttached);
            }
        }
        let Some(active) = self.active else {
            return Err(Refusal::NotAttached);
        };
        if !active.scope.owns_input() {
            self.record(Notice::InputRejected);
            return Err(Refusal::NotOwner);
        }
        // The owner must see this selection before any keystroke or click can target it.
        if self
            .presented_frame()
            .is_none_or(|stamp| self.media_scope(stamp).is_err())
        {
            self.record(Notice::InputRejected);
            return Err(Refusal::StaleFrame);
        }
        if self.queued.len() >= MAX_QUEUED_INPUT {
            return Err(Refusal::QueueFull);
        }
        self.next_input = self.next_input.checked_add(1).ok_or(Refusal::Exhausted)?;
        let id = InputId {
            generation: active.generation,
            selection_revision: active.selection_revision,
            sequence: self.next_input,
        };
        self.queued.insert(id);
        Ok(id)
    }

    /// Consume one queued input event exactly once, only for the active owner, generation and
    /// expected selection revision.
    pub fn dispatch_input(&mut self, id: InputId) -> Result<(), Refusal> {
        let Some(active) = self.active.filter(|_| self.phase == Phase::Attached) else {
            self.record(Notice::InputRejected);
            return Err(Refusal::StaleInput);
        };
        if !active.scope.owns_input() {
            self.record(Notice::InputRejected);
            return Err(Refusal::NotOwner);
        }
        if self.transport_lost()
            || id.generation != active.generation
            || id.selection_revision != active.selection_revision
            || !self.queued.remove(&id)
        {
            self.record(Notice::InputRejected);
            return Err(Refusal::StaleInput);
        }
        Ok(())
    }

    /// Active or pending attachment lost. Clear media, displayed frames and queued input, block
    /// both viewing and control, and require a fresh offer and explicit attach to recover.
    pub fn lose(&mut self, reason: LossReason) -> Effects {
        if matches!(self.phase, Phase::Dormant | Phase::Blocked | Phase::Ended) {
            return Effects::default();
        }
        self.stop_files();
        let effects = self.clear_live(true);
        self.retire_selection();
        self.phase = Phase::Blocked;
        self.record(Notice::Loss(reason));
        if effects.is_empty() {
            Effects {
                keep_work_running: true,
                ..Effects::default()
            }
        } else {
            effects
        }
    }

    /// Temporary network loss or roam: fence input and clear frames, keep work running, and
    /// require a fresh explicit attachment before presenting again.
    pub fn connection_lost(&mut self) -> Effects {
        if !matches!(self.phase, Phase::Attached | Phase::Attaching) {
            return Effects::default();
        }
        self.clear_live(true);
        self.retire_selection();
        self.phase = Phase::Detached;
        self.record(Notice::ConnectionLost);
        Effects::stop_live(true)
    }

    /// Disconnect the client. The workstation keeps running on the host and the client is never
    /// signed out; a later explicit attach can resume it.
    pub fn disconnect(&mut self) -> DisconnectOutcome {
        let effects = if matches!(self.phase, Phase::Attached | Phase::Attaching) {
            self.clear_live(true);
            self.retire_selection();
            self.phase = Phase::Detached;
            self.record(Notice::Disconnected);
            Effects::stop_live(true)
        } else {
            Effects::default()
        };
        DisconnectOutcome {
            effects,
            signed_out: false,
        }
    }

    /// The host ended the workstation (sign-out, reboot or explicit end). This is distinct from a
    /// client disconnect.
    pub fn host_ended(&mut self) -> Effects {
        if self.phase == Phase::Ended {
            return Effects::default();
        }
        self.stop_files();
        let effects = self.clear_live(false);
        self.retire_selection();
        self.phase = Phase::Ended;
        self.record(Notice::Ended);
        if effects.is_empty() {
            Effects::stop_live(false)
        } else {
            effects
        }
    }

    fn clear_live(&mut self, keep_running: bool) -> Effects {
        let had_live = self.active.is_some() || self.pending.is_some();
        let had_frame = self.presented.is_some();
        let had_input = !self.queued.is_empty();
        self.active = None;
        self.transport = None;
        self.pending = None;
        self.presented = None;
        self.queued.clear();
        self.catalog = None;
        self.stop_clipboard();
        self.audio.clear();
        self.stop_webauthn();
        self.files.retire(true);
        self.catalog_retired = false;
        if !(had_live || had_frame || had_input) {
            return Effects::default();
        }
        Effects::stop_live(keep_running)
    }

    fn retire_selection(&mut self) {
        self.selection_revision = self.selection_revision.saturating_add(1);
    }

    fn record(&mut self, notice: Notice) {
        self.diagnostic = Some(Diagnostic {
            notice,
            phase: self.phase,
            generation: self.generation(),
            selection_revision: self.selection_revision,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn presentation(raw: u64) -> PresentationId {
        PresentationId::new(raw)
    }

    fn viewer_scope(raw: u64) -> Scope {
        Scope {
            presentation: presentation(raw),
            role: Role::Viewer,
        }
    }

    fn control_scope(raw: u64) -> Scope {
        Scope {
            presentation: presentation(raw),
            role: Role::Control,
        }
    }

    fn negotiated() -> WorkSession {
        let mut session = WorkSession::new();
        assert_eq!(session.phase(), Phase::Dormant);
        assert!(session.negotiate(WorkOffer::Compatible).is_empty());
        assert_eq!(session.phase(), Phase::Negotiated);
        session
    }

    fn affirmative(
        request: AttachRequest,
        generation: u64,
        isolation_verified: bool,
        scope: Scope,
    ) -> AttachmentResponse {
        AttachmentResponse {
            request: request.request,
            selection_revision: request.selection_revision,
            result: AttachmentResult::Affirmative {
                generation,
                isolation_verified,
                scope,
            },
        }
    }

    fn attached(scope: Scope, generation: u64) -> (WorkSession, AttachRequest) {
        let mut session = negotiated();
        let begin = session.begin_attach(scope).unwrap();
        session
            .receive_attachment(affirmative(begin.request, generation, true, scope))
            .unwrap();
        (session, begin.request)
    }

    fn frame(request: AttachRequest, generation: u64) -> FrameStamp {
        FrameStamp {
            generation,
            selection_revision: request.selection_revision,
            presentation: request.scope.presentation,
        }
    }

    #[test]
    fn unknown_or_unsupported_configurations_stay_dormant() {
        let mut session = WorkSession::new();
        assert_eq!(session.phase(), Phase::Dormant);
        assert!(session.negotiate(WorkOffer::Unavailable).is_empty());
        assert_eq!(session.phase(), Phase::Dormant);
        assert_eq!(
            session.diagnostic().unwrap().notice,
            Notice::OfferUnavailable
        );
        assert!(
            session
                .negotiate(WorkOffer::UnsupportedConfiguration)
                .is_empty()
        );
        assert_eq!(session.phase(), Phase::Dormant);
        assert_eq!(
            session.diagnostic().unwrap().notice,
            Notice::UnsupportedConfiguration
        );

        assert_eq!(session.begin_attach(viewer_scope(1)), Err(Refusal::Dormant));
        let response = AttachmentResponse {
            request: RequestId(1),
            selection_revision: 1,
            result: AttachmentResult::Affirmative {
                generation: 1,
                isolation_verified: true,
                scope: viewer_scope(1),
            },
        };
        assert_eq!(session.receive_attachment(response), Err(Refusal::Dormant));
        assert_eq!(session.scope(), None);
        assert!(!session.may_fallback_to_desktop());

        // A previously active session is cleared when the host later offers only an unsupported
        // configuration; it does not become an ordinary Desktop stream.
        let (mut active, request) = attached(control_scope(7), 4);
        active.accept_frame(frame(request, 4)).unwrap();
        let input = active.queue_input().unwrap();
        let effects = active.negotiate(WorkOffer::UnsupportedConfiguration);
        assert!(effects.keep_work_running);
        assert!(effects.stop_media);
        assert!(effects.clear_frames);
        assert!(effects.release_input);
        assert_eq!(active.phase(), Phase::Dormant);
        assert_eq!(active.scope(), None);
        assert_eq!(active.presented_frame(), None);
        assert_eq!(active.queued_input_len(), 0);
        assert_eq!(
            active.accept_frame(frame(request, 4)),
            Err(Refusal::StaleFrame)
        );
        assert_eq!(active.dispatch_input(input), Err(Refusal::StaleInput));
        assert!(!active.may_fallback_to_desktop());
    }

    #[test]
    fn only_a_fresh_affirmative_isolated_attachment_activates_a_scope() {
        let mut session = negotiated();
        let scope = control_scope(11);
        let begin = session.begin_attach(scope).unwrap();
        assert_eq!(session.phase(), Phase::Attaching);
        assert_eq!(begin.request.scope, scope);
        assert_eq!(begin.request.selection_revision, 1);
        assert_eq!(session.pending_request(), Some(begin.request));

        // Stale response from another request does not activate or cancel the pending request.
        let wrong_request = AttachmentResponse {
            request: RequestId(99),
            selection_revision: begin.request.selection_revision,
            result: AttachmentResult::Affirmative {
                generation: 5,
                isolation_verified: true,
                scope,
            },
        };
        assert_eq!(
            session.receive_attachment(wrong_request),
            Err(Refusal::StaleResponse)
        );
        assert_eq!(session.phase(), Phase::Attaching);
        assert_eq!(session.scope(), None);

        // Stale selection revision is rejected too.
        let wrong_revision = AttachmentResponse {
            request: begin.request.request,
            selection_revision: begin.request.selection_revision + 1,
            result: AttachmentResult::Affirmative {
                generation: 5,
                isolation_verified: true,
                scope,
            },
        };
        assert_eq!(
            session.receive_attachment(wrong_revision),
            Err(Refusal::StaleResponse)
        );
        assert_eq!(session.phase(), Phase::Attaching);

        // A host cannot silently widen or change the explicit scope.
        let wrong_scope = affirmative(begin.request, 5, true, control_scope(12));
        assert_eq!(
            session.receive_attachment(wrong_scope),
            Err(Refusal::ScopeMismatch)
        );
        assert_eq!(session.phase(), Phase::Negotiated);
        assert_eq!(session.scope(), None);

        // A fresh request, but isolation is not verified: never active, block and clear.
        let begin = session.begin_attach(scope).unwrap();
        let not_isolated = affirmative(begin.request, 5, false, scope);
        assert_eq!(
            session.receive_attachment(not_isolated),
            Err(Refusal::NotIsolated)
        );
        assert_eq!(session.phase(), Phase::Blocked);
        assert_eq!(session.scope(), None);
        assert_eq!(session.diagnostic().unwrap().notice, Notice::NotIsolated);
        assert!(!session.may_fallback_to_desktop());

        // Recovery needs fresh compatible negotiation and a fresh attach.
        assert_eq!(
            WorkSession::begin_attach(&mut session, scope),
            Err(Refusal::Blocked)
        );
        assert!(session.negotiate(WorkOffer::Compatible).is_empty());
        assert_eq!(session.phase(), Phase::Negotiated);
        let begin = session.begin_attach(scope).unwrap();
        assert_eq!(begin.request.selection_revision, 5);
        let accepted = session
            .receive_attachment(affirmative(begin.request, 5, true, scope))
            .unwrap();
        assert_eq!(session.phase(), Phase::Attached);
        assert_eq!(accepted.generation, 5);
        assert_eq!(
            accepted.selection_revision,
            begin.request.selection_revision
        );
        assert_eq!(accepted.scope, scope);
        assert_eq!(session.generation(), Some(5));
        assert_eq!(session.scope(), Some(scope));
        assert_eq!(session.pending_request(), None);
        assert!(session.diagnostic().unwrap().notice == Notice::Attached);

        // An old generation below the accepted floor is stale even with a fresh request token.
        assert!(session.disconnect().effects.stop_media);
        let begin = session.begin_attach(scope).unwrap();
        let stale_generation = affirmative(begin.request, 4, true, scope);
        assert_eq!(
            session.receive_attachment(stale_generation),
            Err(Refusal::StaleResponse)
        );
        assert_eq!(session.phase(), Phase::Attaching);
        assert_eq!(session.scope(), None);
    }

    #[test]
    fn refused_attachment_does_not_activate_and_lost_isolation_blocks() {
        let mut session = negotiated();
        let scope = viewer_scope(3);
        let begin = session.begin_attach(scope).unwrap();
        let refused = AttachmentResponse {
            request: begin.request.request,
            selection_revision: begin.request.selection_revision,
            result: AttachmentResult::Refused(HostRefusal::Busy),
        };
        assert_eq!(
            session.receive_attachment(refused),
            Err(Refusal::HostRefused(HostRefusal::Busy))
        );
        assert_eq!(session.phase(), Phase::Negotiated);
        assert_eq!(session.scope(), None);

        let begin = session.begin_attach(scope).unwrap();
        let refused = AttachmentResponse {
            request: begin.request.request,
            selection_revision: begin.request.selection_revision,
            result: AttachmentResult::Refused(HostRefusal::IsolationLost),
        };
        assert_eq!(
            session.receive_attachment(refused),
            Err(Refusal::HostRefused(HostRefusal::IsolationLost))
        );
        assert_eq!(session.phase(), Phase::Blocked);
        assert_eq!(session.scope(), None);

        // A late reply to an old request after activation never disturbs the active scope.
        let mut session = negotiated();
        let old = session.begin_attach(control_scope(1)).unwrap().request;
        let new = session.begin_attach(control_scope(2)).unwrap().request;
        let accepted = session
            .receive_attachment(affirmative(new, 8, true, new.scope))
            .unwrap();
        assert_eq!(accepted.scope, control_scope(2));
        assert_eq!(
            session.receive_attachment(affirmative(old, 7, true, old.scope)),
            Err(Refusal::StaleResponse)
        );
        assert_eq!(session.scope(), Some(control_scope(2)));
        assert_eq!(session.generation(), Some(8));
    }

    #[test]
    fn playback_checks_the_original_scope_without_presenting_a_video_frame() {
        let (mut owner, request) = attached(control_scope(1), 7);
        let block = frame(request, 7);
        assert_eq!(owner.validate_playback(block), Ok(()));
        assert_eq!(owner.presented_frame(), None);
        assert_eq!(
            owner.validate_playback(frame(request, 8)),
            Err(Refusal::StaleFrame)
        );
        assert_eq!(
            owner.validate_playback(FrameStamp {
                presentation: presentation(2),
                ..block
            }),
            Err(Refusal::PresentationMismatch)
        );

        let renewed = owner.begin_attach(control_scope(1)).unwrap().request;
        assert_eq!(owner.validate_playback(block), Err(Refusal::StaleFrame));
        owner
            .receive_attachment(affirmative(renewed, 7, true, renewed.scope))
            .unwrap();
        assert_eq!(owner.validate_playback(block), Err(Refusal::StaleFrame));
        let current = frame(renewed, 7);
        assert_eq!(owner.validate_playback(current), Ok(()));
        assert!(owner.lose(LossReason::IsolationLost).stop_media);
        assert_eq!(owner.validate_playback(current), Err(Refusal::StaleFrame));

        let (viewer, request) = attached(viewer_scope(1), 7);
        assert_eq!(
            viewer.validate_playback(frame(request, 7)),
            Err(Refusal::NotOwner)
        );
    }

    #[test]
    fn viewer_is_scoped_to_one_presentation_and_never_owns_input() {
        let (mut viewer, request) = attached(viewer_scope(10), 3);
        assert_eq!(viewer.scope(), Some(viewer_scope(10)));
        assert_eq!(viewer.accept_frame(frame(request, 3)), Ok(()));
        assert_eq!(viewer.presented_frame(), Some(frame(request, 3)));

        // Another presentation is never accepted through the same explicit scope.
        let other = FrameStamp {
            presentation: presentation(11),
            ..frame(request, 3)
        };
        assert_eq!(
            viewer.accept_frame(other),
            Err(Refusal::PresentationMismatch)
        );
        assert_eq!(viewer.presented_frame(), Some(frame(request, 3)));

        assert_eq!(viewer.queue_input(), Err(Refusal::NotOwner));
        let forged = InputId {
            generation: 3,
            selection_revision: request.selection_revision,
            sequence: 1,
        };
        assert_eq!(viewer.dispatch_input(forged), Err(Refusal::NotOwner));

        // Changing presentation requires an explicit new attachment; old frames become stale.
        let begin = viewer.begin_attach(viewer_scope(11)).unwrap();
        assert!(begin.effects.clear_frames);
        assert_eq!(viewer.phase(), Phase::Attaching);
        assert_eq!(viewer.presented_frame(), None);
        assert_eq!(
            viewer.accept_frame(frame(request, 3)),
            Err(Refusal::StaleFrame)
        );
        assert_eq!(
            viewer.receive_attachment(affirmative(begin.request, 3, true, viewer_scope(11))),
            Ok(AttachmentAccepted {
                generation: 3,
                selection_revision: begin.request.selection_revision,
                scope: viewer_scope(11),
            })
        );
        assert_eq!(viewer.queue_input(), Err(Refusal::NotOwner));

        // A viewer request answered with control scope is refused, never auto-promoted.
        let mut session = negotiated();
        let begin = session.begin_attach(viewer_scope(20)).unwrap();
        let promoted = affirmative(begin.request, 9, true, control_scope(20));
        assert_eq!(
            session.receive_attachment(promoted),
            Err(Refusal::ScopeMismatch)
        );
        assert_eq!(session.phase(), Phase::Negotiated);
        assert_eq!(session.scope(), None);
    }

    #[test]
    fn owner_only_input_checks_active_generation_and_selection_revision() {
        let (mut owner, request) = attached(control_scope(4), 12);
        assert_eq!(owner.queue_input(), Err(Refusal::StaleFrame));
        assert_eq!(owner.accept_frame(frame(request, 12)), Ok(()));
        // Wrong generation or revision frames are stale.
        assert_eq!(
            owner.accept_frame(FrameStamp {
                generation: 11,
                ..frame(request, 12)
            }),
            Err(Refusal::StaleFrame)
        );
        assert_eq!(
            owner.accept_frame(FrameStamp {
                selection_revision: request.selection_revision + 1,
                ..frame(request, 12)
            }),
            Err(Refusal::StaleFrame)
        );

        let first = owner.queue_input().unwrap();
        let second = owner.queue_input().unwrap();
        assert_eq!(first.generation(), 12);
        assert_eq!(first.selection_revision(), request.selection_revision);
        assert_eq!(owner.queued_input_len(), 2);
        assert_eq!(owner.dispatch_input(first), Ok(()));
        assert_eq!(owner.dispatch_input(first), Err(Refusal::StaleInput));
        assert_eq!(owner.queued_input_len(), 1);
        assert_eq!(owner.dispatch_input(second), Ok(()));
        assert_eq!(owner.queued_input_len(), 0);

        // A token from another generation/revision is rejected.
        let foreign = InputId {
            generation: 13,
            selection_revision: request.selection_revision,
            sequence: 99,
        };
        assert_eq!(owner.dispatch_input(foreign), Err(Refusal::StaleInput));

        // The queue is bounded.
        for _ in 0..MAX_QUEUED_INPUT {
            owner.queue_input().unwrap();
        }
        assert_eq!(owner.queue_input(), Err(Refusal::QueueFull));
    }

    #[test]
    fn handoff_retires_old_responses_frames_and_queued_input_without_promotion() {
        let (mut owner, request) = attached(control_scope(5), 20);
        assert_eq!(owner.accept_frame(frame(request, 20)), Ok(()));
        let queued = owner.queue_input().unwrap();
        let old_response = affirmative(request, 20, true, request.scope);

        assert_eq!(
            owner.handoff(19, request.selection_revision),
            Err(Refusal::StaleHandoff)
        );
        assert_eq!(owner.phase(), Phase::Attached);
        assert_eq!(owner.queued_input_len(), 1);

        let effects = owner.handoff(20, request.selection_revision).unwrap();
        assert!(effects.stop_media);
        assert!(effects.clear_frames);
        assert!(effects.release_input);
        assert!(effects.keep_work_running);
        assert_eq!(owner.phase(), Phase::Detached);
        assert_eq!(owner.scope(), None);
        assert_eq!(owner.presented_frame(), None);
        assert_eq!(owner.queued_input_len(), 0);
        assert_eq!(
            owner.accept_frame(frame(request, 20)),
            Err(Refusal::StaleFrame)
        );
        assert_eq!(owner.dispatch_input(queued), Err(Refusal::StaleInput));
        assert_eq!(
            owner.receive_attachment(old_response),
            Err(Refusal::StaleResponse)
        );
        assert_eq!(owner.queue_input(), Err(Refusal::NotAttached));
        assert_eq!(owner.phase(), Phase::Detached);

        // Old responses from another device's old request are stale too.
        let mut target = negotiated();
        let viewer_begin = target.begin_attach(viewer_scope(5)).unwrap();
        target
            .receive_attachment(affirmative(viewer_begin.request, 20, true, viewer_scope(5)))
            .unwrap();
        assert!(target.accept_frame(frame(viewer_begin.request, 20)).is_ok());
        assert_eq!(target.queue_input(), Err(Refusal::NotOwner));
        let old_viewer_response = affirmative(viewer_begin.request, 20, true, viewer_scope(5));
        let control_begin = target.begin_attach(control_scope(5)).unwrap();
        assert_eq!(target.phase(), Phase::Attaching);
        assert_eq!(target.presented_frame(), None);
        assert_eq!(
            target.receive_attachment(old_viewer_response),
            Err(Refusal::StaleResponse)
        );
        assert_eq!(
            target.receive_attachment(affirmative(
                control_begin.request,
                20,
                true,
                control_scope(5),
            )),
            Ok(AttachmentAccepted {
                generation: 20,
                selection_revision: control_begin.request.selection_revision,
                scope: control_scope(5),
            })
        );
        assert_eq!(target.scope(), Some(control_scope(5)));

        // A viewer that receives a handoff is detached, never promoted to owner.
        let (mut viewer, request) = attached(viewer_scope(6), 21);
        viewer.accept_frame(frame(request, 21)).unwrap();
        assert!(
            viewer
                .handoff(22, request.selection_revision)
                .unwrap()
                .clear_frames
        );
        assert_eq!(viewer.phase(), Phase::Detached);
        assert_eq!(viewer.scope(), None);
        assert_eq!(viewer.queue_input(), Err(Refusal::NotAttached));
        let explicit = viewer.begin_attach(viewer_scope(6)).unwrap();
        viewer
            .receive_attachment(affirmative(explicit.request, 22, true, viewer_scope(6)))
            .unwrap();
        assert_eq!(viewer.scope(), Some(viewer_scope(6)));
        assert_eq!(viewer.queue_input(), Err(Refusal::NotOwner));
        assert!(!viewer.may_fallback_to_desktop());
    }

    #[test]
    fn a_replayed_handoff_cannot_detach_a_later_selection_in_the_same_generation() {
        let (mut owner, old) = attached(control_scope(5), 20);
        owner.handoff(20, old.selection_revision).unwrap();
        let next = owner.begin_attach(old.scope).unwrap().request;
        assert_eq!(
            owner.handoff(20, old.selection_revision),
            Err(Refusal::StaleHandoff)
        );
        assert_eq!(owner.pending_request(), Some(next));
        owner
            .receive_attachment(affirmative(next, 20, true, next.scope))
            .unwrap();
        assert_eq!(owner.queue_input(), Err(Refusal::StaleFrame));
        assert_eq!(owner.accept_frame(frame(old, 20)), Err(Refusal::StaleFrame));
        assert_eq!(owner.queue_input(), Err(Refusal::StaleFrame));
        owner.accept_frame(frame(next, 20)).unwrap();
        let queued = owner.queue_input().unwrap();
        assert_eq!(
            owner.handoff(20, old.selection_revision),
            Err(Refusal::StaleHandoff)
        );
        assert_eq!(owner.dispatch_input(queued), Ok(()));
    }

    #[test]
    fn losses_clear_frames_and_input_and_never_fallback_to_desktop() {
        for reason in [
            LossReason::IsolationLost,
            LossReason::IdentityChanged,
            LossReason::Revoked,
            LossReason::BoundaryUnverified,
        ] {
            let (mut session, request) = attached(control_scope(30), 41);
            session.accept_frame(frame(request, 41)).unwrap();
            let queued = session.queue_input().unwrap();
            let effects = session.lose(reason);
            assert!(effects.stop_media);
            assert!(effects.clear_frames);
            assert!(effects.release_input);
            assert!(effects.keep_work_running);
            assert_eq!(session.phase(), Phase::Blocked);
            assert_eq!(session.scope(), None);
            assert_eq!(session.presented_frame(), None);
            assert_eq!(session.queued_input_len(), 0);
            assert_eq!(session.diagnostic().unwrap().notice, Notice::Loss(reason));
            assert_eq!(
                session.accept_frame(frame(request, 41)),
                Err(Refusal::StaleFrame)
            );
            assert_eq!(session.dispatch_input(queued), Err(Refusal::StaleInput));
            assert_eq!(session.queue_input(), Err(Refusal::Blocked));
            assert_eq!(
                session.begin_attach(control_scope(30)),
                Err(Refusal::Blocked)
            );
            assert!(!session.may_fallback_to_desktop());
        }
    }

    #[test]
    fn disconnect_clears_state_keeps_work_running_and_never_signs_out() {
        let (mut session, request) = attached(control_scope(50), 60);
        session.accept_frame(frame(request, 60)).unwrap();
        let queued = session.queue_input().unwrap();
        let old_response = affirmative(request, 60, true, request.scope);

        let disconnected = session.disconnect();
        assert!(!disconnected.signed_out);
        assert!(disconnected.effects.stop_media);
        assert!(disconnected.effects.clear_frames);
        assert!(disconnected.effects.release_input);
        assert!(disconnected.effects.keep_work_running);
        assert_eq!(session.phase(), Phase::Detached);
        assert_ne!(session.phase(), Phase::Ended);
        assert_eq!(session.scope(), None);
        assert_eq!(session.presented_frame(), None);
        assert_eq!(session.queued_input_len(), 0);
        assert_eq!(
            session.accept_frame(frame(request, 60)),
            Err(Refusal::StaleFrame)
        );
        assert_eq!(session.dispatch_input(queued), Err(Refusal::StaleInput));
        assert_eq!(
            session.receive_attachment(old_response),
            Err(Refusal::StaleResponse)
        );
        assert!(!session.may_fallback_to_desktop());

        // A later explicit attach resumes the still-running work.
        let begin = session.begin_attach(control_scope(50)).unwrap();
        assert_eq!(session.phase(), Phase::Attaching);
        let accepted = session
            .receive_attachment(affirmative(begin.request, 61, true, control_scope(50)))
            .unwrap();
        assert_eq!(accepted.generation, 61);
        assert_eq!(session.phase(), Phase::Attached);

        // Temporary network loss also detaches without signing out, and missing another attach
        // cannot invent an owner.
        let effects = session.connection_lost();
        assert!(effects.keep_work_running);
        assert!(effects.clear_frames);
        assert_eq!(session.phase(), Phase::Detached);
        assert_eq!(session.scope(), None);
        assert_eq!(session.diagnostic().unwrap().notice, Notice::ConnectionLost);

        // Host end is the distinct terminated state.
        let (mut ended, _) = attached(viewer_scope(51), 62);
        let effects = ended.host_ended();
        assert!(!effects.keep_work_running);
        assert!(effects.stop_media && effects.clear_frames && effects.release_input);
        assert_eq!(ended.phase(), Phase::Ended);
        assert_eq!(ended.scope(), None);
        assert_eq!(ended.diagnostic().unwrap().notice, Notice::Ended);
        assert_eq!(ended.begin_attach(viewer_scope(51)), Err(Refusal::Ended));
    }

    #[test]
    fn snapshot_and_diagnostics_carry_only_codes_and_opaque_numbers() {
        let (mut session, request) = attached(control_scope(70), 80);
        session.accept_frame(frame(request, 80)).unwrap();
        session.queue_input().unwrap();
        let snapshot = session.snapshot();
        assert_eq!(snapshot.phase, Phase::Attached);
        assert_eq!(snapshot.generation, Some(80));
        assert_eq!(snapshot.selection_revision, request.selection_revision);
        assert_eq!(snapshot.scope, Some(control_scope(70)));
        assert_eq!(snapshot.pending, None);
        assert_eq!(snapshot.presented, Some(frame(request, 80)));
        assert_eq!(snapshot.queued_input, 1);

        // The diagnostic shape is fixed to enums and numbers; there is no String/user content
        // field to leak into logs or support bundles.
        let diagnostic = session.diagnostic().unwrap();
        assert_eq!(diagnostic.phase, Phase::Attached);
        assert_eq!(diagnostic.generation, Some(80));
        assert_eq!(diagnostic.selection_revision, request.selection_revision);
        assert_eq!(diagnostic.notice, Notice::Attached);
    }
}
