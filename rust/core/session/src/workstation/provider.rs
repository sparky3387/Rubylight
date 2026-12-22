//! Portable Workstation provider coordinator.
//!
//! This module joins the pure [`Workstation`] policy with a typed session provider
//! (`docs/designs/32-workstation-mode.md`). It owns lifecycle ordering, provider
//! observation and cleanup forwarding, while the policy keeps grants, ownership,
//! attachments and isolation decisions.
//!
//! Assumptions made at this boundary:
//!
//! * A [`DeviceSession`] is constructed by the host after authenticating the device and
//!   proving its signed-in session. This module checks the flags, never credentials.
//! * A [`WorkstationProvider`] performs real provider work. There is no default or fallback
//!   provider, and every provider operation is fallible. The coordinator never reports success
//!   when initialization, observation, first-frame publication, cleanup or shutdown fails.
//! * Provider cleanup for a reserved generation (`apply_effects` and `shutdown`) is idempotent
//!   and safe during `initialize` rollback. Generations are reserved by this coordinator; one
//!   startup attempt may be reserved at a time.
//! * The provider does not launch processes, open transport or implement Windows support here;
//!   those belong in the provider implementation and host integration.
//! * One provider session is owned by one coordinator. `shutdown` is called only for that owned
//!   session on an explicitly confirmed, authorized end. Detach and provider loss keep the
//!   owned provider session available for resume or recovery.
//! * All `Effects` returned by the policy are forwarded to the provider. If forwarding fails,
//!   the coordinator blocks conservatively, retains the failed cleanup and refuses live work
//!   until [`Coordinator::retry_cleanup`] succeeds.

pub mod approval;
mod audience;
pub mod audio;
pub mod clipboard;
mod emergency;
pub use audience::AudienceMember;

use super::{
    AccessPath, ActionId, ActionKind, Attachment, Effects, IsolationEvidence, IsolationLoss,
    LockOutcome, LockPolicy, LockResult, Permissions, Phase, PresentationId, Refusal, Role,
    SessionIdentity, Workstation,
    access::{ControllerAccess, Outcome},
    child::{ChildProvider, ChildWorker},
    presentation::{
        Surface,
        bridge::{AccessUnit, Leases, Selection},
        feed::{Feed, WindowSource, input::Lease as InputLease},
    },
    supervisor::{Application, LaunchReply, LaunchRequest, SupervisedDesktop, VideoLauncher},
};
use std::time::{Duration, Instant};

/// A provider failure. Providers must return an error instead of inventing a synthetic success.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderError {
    Unavailable,
    Failed(String),
}

impl ProviderError {
    pub fn failed(reason: impl Into<String>) -> Self {
        Self::Failed(reason.into())
    }
}

/// The host's assertion that a device is authenticated and signed in.
///
/// This is an input boundary, not an authenticator. Host adapters construct it only after their
/// TLS/device authentication and signed-in session checks; the coordinator still refuses flags
/// that are false or an empty device identifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceSession {
    pub device: String,
    pub authenticated: bool,
    pub signed_in: bool,
}

impl DeviceSession {
    pub fn new(device: impl Into<String>, authenticated: bool, signed_in: bool) -> Self {
        Self {
            device: device.into(),
            authenticated,
            signed_in,
        }
    }
}

/// A request to start a new workstation generation from an explicit Work grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartRequest {
    pub device: DeviceSession,
    pub role: Role,
    pub path: AccessPath,
    pub presentation: PresentationId,
    pub grant: Permissions,
    pub lock_policy: LockPolicy,
}

/// A request from a signed-in device to resume, recover or attach to the workstation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachRequest {
    pub device: DeviceSession,
    pub role: Role,
    pub path: AccessPath,
    pub presentation: PresentationId,
}

/// The one reserved start, resume or change of controller.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct StartAttempt {
    generation: u64,
    nonce: uuid::Uuid,
}

impl std::fmt::Debug for StartAttempt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartAttempt")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// Read-only local preview. Only an issued question can produce an approval.
pub struct LocalPrompt<'a> {
    pub device_name: &'a str,
    pub resuming: bool,
    pub handoff: bool,
    /// True only when the presenter is inviting a view-only recipient.
    pub viewer: bool,
    pub path: AccessPath,
    pub presentation: PresentationId,
    pub grant: &'a super::access::Grant,
}

/// One opaque local decision for the current host reservation.
pub struct LocalApproval(approval::Ticket);

impl StartAttempt {
    pub fn generation(self) -> u64 {
        self.generation
    }
}

/// Explicit confirmation for ending the owned workstation session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndConfirmation {
    KeepRunning,
    EndConfirmed,
}

/// A published attachment and the verified first frame that preceded publication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveSession {
    pub attachment: Attachment,
    pub frame: ProviderFrame,
}

/// The coordinator's public lifecycle phase. `Idle` and `Starting` are coordinator states;
/// the remaining phases mirror the policy lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoordinatorPhase {
    Idle,
    Starting,
    Active,
    Detached,
    Blocked,
    Ended,
}

/// Why the coordinator refused or failed an operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoordinatorError {
    NotAuthenticated,
    NotSignedIn,
    Policy(Refusal),
    Isolation(IsolationLoss),
    NotOwned,
    StaleGeneration,
    NotStarting,
    StaleAttempt,
    Busy,
    ConfirmationRequired,
    InvalidProviderSession,
    InvalidProviderIdentity,
    InvalidFirstFrame,
    CleanupPending,
    Provider(ProviderError),
    CleanupFailed(ProviderError),
}

/// What the provider receives when a startup attempt is initialized.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderStart {
    pub generation: u64,
    pub device: String,
    pub role: Role,
    pub presentation: PresentationId,
}

/// The provider's binding for one owned workstation generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderSession {
    pub generation: u64,
    pub identity: SessionIdentity,
}

/// A first frame offered for publication. It must bind the initialized identity and presentation
/// and carry a nonzero sequence number before the coordinator publishes an attachment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderFrame {
    pub identity: SessionIdentity,
    pub presentation: PresentationId,
    pub sequence: u64,
}

/// Typed provider boundary. No method has a default implementation that could fake success.
pub trait WorkstationProvider {
    /// Initialize the provider session for the reserved generation. On error, cleanup for the
    /// same generation must still be accepted through `apply_effects` and `shutdown`.
    fn initialize(&mut self, request: &ProviderStart) -> Result<ProviderSession, ProviderError>;

    /// Return fresh isolation evidence for the live provider session.
    fn observe(&mut self, session: &ProviderSession) -> Result<IsolationEvidence, ProviderError>;

    /// Return the first frame of the requested presentation for identity verification.
    fn first_frame(
        &mut self,
        session: &ProviderSession,
        presentation: PresentationId,
    ) -> Result<ProviderFrame, ProviderError>;

    /// Apply policy cleanup effects to the provider/worker for the owned generation.
    fn apply_effects(&mut self, generation: u64, effects: Effects) -> Result<(), ProviderError>;

    /// Explicitly end the owned provider generation and restore provider-owned changes. This is
    /// never called for detach, lock-disconnect or a mere provider disconnect.
    fn shutdown(&mut self, generation: u64) -> Result<(), ProviderError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CleanupTarget {
    Idle,
    Blocked,
    Ended,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingCleanup {
    generation: u64,
    effects: Vec<Effects>,
    shutdown: bool,
    target: CleanupTarget,
}

enum Admission {
    Start,
    Resume {
        from: Phase,
        browser: bool,
    },
    Viewer {
        owner: Attachment,
    },
    Handoff {
        owner: Attachment,
        viewer: Option<super::AttachmentId>,
    },
}

struct StartingAttempt {
    attempt: StartAttempt,
    request: StartRequest,
    paired: Option<(ControllerAccess, Instant)>,
    admission: Admission,
    dialog: Option<approval::Issued>,
}

/// The portable provider coordinator over one [`Workstation`] policy.
pub struct Coordinator<P: WorkstationProvider> {
    pub(in crate::workstation) window_input: Option<InputLease>,
    pub(in crate::workstation) video: super::presentation::feed::video::Routes,
    media: Leases,
    audio: audio::Routes,
    clipboard: Option<clipboard::Bound>,
    pub(in crate::workstation) files: super::transfer::service::Routes,
    pub(in crate::workstation) share_policy: Option<(u64, super::setup::WorkstationProvisioning)>,
    share_policy_floor: u64,
    desktop_presentation_verified: bool,
    provider: P,
    local_locked: bool,
    phase: CoordinatorPhase,
    next_generation: u64,
    starting: Option<StartingAttempt>,
    policy: Option<Workstation>,
    provider_session: Option<ProviderSession>,
    last_evidence: Option<IsolationEvidence>,
    active_frame: Option<ProviderFrame>,
    last_sequence: u64,
    pending_cleanup: Option<PendingCleanup>,
    start_access: Option<(super::AttachmentId, ControllerAccess)>,
    controller: Option<(super::AttachmentId, std::sync::Weak<()>)>,
    // Bounded full-verification fence for the Work playback fast path. Every
    // mutation that can revoke, detach, stop media or lose isolation
    // invalidates it before cleanup; the periodic verifier publishes it after
    // fresh provider evidence. See media-policy `workstation::playback`.
    pub(super) playback_gate: butterpollo_media_policy::workstation::playback::PlaybackGate<()>,
}

/// A worker can wait for an endpoint or clipboard lock after policy dispatch.
/// Check the exact original grant and transport again at the point of I/O.
/// Neither observation keeps a retired controller alive. The coordinator
/// holds the remaining attachment and policy state exclusively for the call.
fn io_authority<'a>(
    owner: super::AttachmentId,
    start: Option<&'a (super::AttachmentId, ControllerAccess)>,
    connection: Option<&'a (super::AttachmentId, std::sync::Weak<()>)>,
    input: Option<&'a InputLease>,
) -> impl Fn() -> bool + Copy + 'a {
    move || {
        start.is_none_or(|(id, grant)| *id == owner && grant.current())
            && connection.is_none_or(|(id, link)| *id == owner && link.strong_count() != 0)
            // A receiver can close independently while local I/O waits.
            && input.is_none_or(|lease| !lease.uncertain())
    }
}

impl<L: VideoLauncher, W: ChildWorker> Coordinator<ChildProvider<SupervisedDesktop<L>, W>> {
    /// Local host policy only. Serialize with restore and dispatch on this
    /// coordinator. A missing acknowledgement makes the worker unusable.
    pub fn withdraw_local_application(
        &mut self,
        generation: u64,
        id: u64,
    ) -> Result<bool, CoordinatorError> {
        let owned = self.owned_session().ok_or(CoordinatorError::NotOwned)?;
        if generation != owned.generation {
            return Err(CoordinatorError::StaleGeneration);
        }
        match self.provider.withdraw_application(generation, id) {
            Ok(false) => Ok(false),
            Ok(true) => {
                if self.video.withdraw_application(id)
                    || self
                        .window_input
                        .as_ref()
                        .is_some_and(|route| route.application() == Some(id))
                {
                    self.release_window_input()?;
                }
                self.media.withdraw_application(id);
                Ok(true)
            }
            Err(error) => {
                self.provider_lost()?;
                Err(CoordinatorError::Provider(error))
            }
        }
    }

    pub(super) fn application_launch(
        &mut self,
        publisher: &Attachment,
        request: LaunchRequest,
        still_allowed: impl FnOnce() -> bool,
    ) -> Result<LaunchReply, CoordinatorError> {
        let surface = Surface::open(self, publisher, publisher.presentation)?;
        let result = self
            .provider
            .application_launch(&surface, request, still_allowed);
        self.recheck_isolation()?;
        result.map_err(CoordinatorError::Provider)
    }

    /// Start one locally pinned executable for the current paired presenter.
    /// Never accept paths, commands or launch tickets from a remote caller.
    pub fn launch_approved_application(
        &mut self,
        owner: &Attachment,
        application_id: u64,
        still_allowed: impl Fn() -> bool,
    ) -> Result<(), CoordinatorError> {
        let Some((id, access)) = &self.start_access else {
            return Err(CoordinatorError::NotAuthenticated);
        };
        if *id != owner.id || owner.role != Role::Control || application_id == 0 {
            return Err(CoordinatorError::NotOwned);
        }
        let current = access.watch_grant();
        let allowed = || current() && still_allowed();
        let prepare = LaunchRequest::Prepare {
            application_id,
            scope: super::presentation::bridge::ApprovalScope::new(owner.id, owner.presentation),
        };
        let LaunchReply::Prepared { ticket } = self.application_launch(owner, prepare, allowed)?
        else {
            return Err(CoordinatorError::Provider(ProviderError::Unavailable));
        };
        match self.application_launch(owner, LaunchRequest::Start { ticket }, allowed) {
            Ok(LaunchReply::Started { .. }) => Ok(()),
            Ok(LaunchReply::Cancelled { .. }) => Err(CoordinatorError::NotAuthenticated),
            // A missing final acknowledgement cannot authorize a second launch.
            _ => {
                self.provider_lost()?;
                Err(CoordinatorError::Provider(ProviderError::Unavailable))
            }
        }
    }

    pub fn select_running_window(
        &mut self,
        publisher: &Attachment,
        application: Application,
    ) -> Result<Selection, CoordinatorError> {
        let surface = Surface::open(self, publisher, publisher.presentation)?;
        let result = self.provider.select_video(&surface, application);
        self.recheck_isolation()?;
        result.map_err(CoordinatorError::Provider)
    }

    /// Only a live controller can consume a preapproved selection. A window
    /// refusal leaves the desktop running unless fresh isolation checks fail.
    pub fn open_window(
        &mut self,
        publisher: &Attachment,
        selection: Selection,
    ) -> Result<Feed<impl WindowSource<Encoded = AccessUnit> + use<L, W>>, CoordinatorError> {
        let surface = Surface::open(self, publisher, publisher.presentation)?;
        let result = self.provider.video(&mut self.media, selection, surface);
        self.recheck_isolation()?;
        let mut feed = result.map_err(CoordinatorError::Provider)?;
        if let Some((id, access)) = &self.start_access
            && *id == publisher.id
        {
            feed.require_approval(access.watch_grant());
            feed.apply_profile(access.profile.into());
        }
        Ok(feed)
    }
}

impl<P: WorkstationProvider> Coordinator<P> {
    pub fn new(provider: P) -> Self {
        Self {
            window_input: None,
            video: Default::default(),
            media: Leases::default(),
            audio: audio::Routes::default(),
            clipboard: None,
            files: Default::default(),
            share_policy: None,
            share_policy_floor: 0,
            desktop_presentation_verified: false,
            provider,
            local_locked: false,
            phase: CoordinatorPhase::Idle,
            next_generation: 1,
            starting: None,
            policy: None,
            provider_session: None,
            last_evidence: None,
            active_frame: None,
            last_sequence: 0,
            pending_cleanup: None,
            start_access: None,
            controller: None,
            playback_gate: butterpollo_media_policy::workstation::playback::PlaybackGate::new(
                std::time::Instant::now(),
            ),
        }
    }

    pub fn phase(&self) -> CoordinatorPhase {
        self.phase
    }

    /// Install or update the live host shared-folder policy and its strictly
    /// increasing nonzero `policy_revision`. Any active or paused direct
    /// shared-folder transfer whose [`super::transfer::service::ShareApproval`]
    /// is invalidated by the new revision or policy is retired immediately.
    pub fn set_share_policy(
        &mut self,
        policy_revision: u64,
        provisioning: super::setup::WorkstationProvisioning,
    ) -> Result<(), super::setup::SetupError> {
        if policy_revision == 0 || policy_revision <= self.share_policy_floor {
            return Err(super::setup::SetupError::InvalidPolicyRevision);
        }
        provisioning.validate()?;
        self.share_policy_floor = policy_revision;
        self.share_policy = Some((policy_revision, provisioning));
        self.files
            .reconcile_share_policy(self.share_policy.as_ref());
        Ok(())
    }

    /// Remove the live shared-folder policy and retire all direct shared-folder transfers.
    /// Preserves the monotonic revision floor so reinstalling a previously retired
    /// revision can never resurrect an outstanding approval.
    pub fn clear_share_policy(&mut self) {
        self.share_policy = None;
        self.files.reconcile_share_policy(None);
    }

    /// Current live `(policy_revision, provisioning)` installed for direct shared-folder transfers.
    pub fn share_policy(&self) -> Option<(u64, &super::setup::WorkstationProvisioning)> {
        self.share_policy.as_ref().map(|(rev, prov)| (*rev, prov))
    }

    pub(in crate::workstation) fn verify_share_approval(
        &self,
        approval: super::transfer::service::ShareApproval,
    ) -> Result<(), super::transfer::service::Error> {
        let Some((current_revision, provisioning)) = self.share_policy.as_ref() else {
            return Err(super::transfer::service::Error::Denied);
        };
        approval.validate(provisioning, *current_revision)
    }

    /// Record whether this host has verified isolated full-desktop capture.
    /// Defaults to `false`; switching to [`super::PresentationTarget::Desktop`]
    /// is refused while `false`.
    pub fn set_desktop_presentation_verified(&mut self, verified: bool) {
        self.desktop_presentation_verified = verified;
    }

    pub fn desktop_presentation_verified(&self) -> bool {
        self.desktop_presentation_verified
    }

    /// Current presentation scope (`Apps` vs `Desktop`) of the live workstation, if started.
    pub fn presentation_target(&self) -> Option<super::PresentationTarget> {
        self.policy.as_ref().map(Workstation::presentation_target)
    }

    /// Switch the active workstation between individual application windows and
    /// the full isolated desktop without ending the session or dropping open apps.
    ///
    /// Switching to [`super::PresentationTarget::Desktop`] is refused with
    /// [`ProviderError::Unavailable`] until [`Self::set_desktop_presentation_verified`]
    /// confirms isolated desktop capture is verified, and requires an explicit
    /// [`super::ViewerSharingDecision`] whenever viewers are attached.
    pub fn switch_presentation(
        &mut self,
        controller: &Attachment,
        target: super::PresentationTarget,
        viewer_decision: Option<super::ViewerSharingDecision>,
    ) -> Result<super::PresentationSwitch, CoordinatorError> {
        self.ensure_clean()?;
        self.check_live_grant()?;
        self.reap_connections()?;
        if target == super::PresentationTarget::Desktop && !self.desktop_presentation_verified {
            return Err(CoordinatorError::Provider(ProviderError::Unavailable));
        }
        self.recheck_isolation()?;
        let prior_target = self.presentation_target();
        let switched = self
            .require_policy_mut()?
            .switch_presentation(controller, target, viewer_decision)
            .map_err(CoordinatorError::Policy)?;
        self.sync_phase_from_policy();
        // Cancel any in-progress viewer approval started under the previous presentation
        // only on an actual transition into Desktop (never on a Desktop -> Desktop no-op).
        if prior_target != Some(super::PresentationTarget::Desktop)
            && target == super::PresentationTarget::Desktop
            && matches!(
                self.starting.as_ref().map(|s| &s.admission),
                Some(Admission::Viewer { .. })
            )
        {
            self.clear_reservation();
        }
        for viewer_id in &switched.disconnected_viewers {
            self.forward_live_effects(
                Effects {
                    disconnect: Some(*viewer_id),
                    clear_frames: true,
                    ..Effects::default()
                },
                CleanupTarget::Blocked,
            )?;
        }
        if !switched.effects.is_empty() {
            self.forward_live_effects(switched.effects, CleanupTarget::Blocked)?;
        }
        Ok(switched)
    }

    /// The host has already obtained its separate local browser approval.
    /// Replace the paired controller attachment with a fresh browser-owned
    /// control attachment for the same paired device. The old attachment,
    /// its input generation, queued work, channels and cached frames are
    /// retired together before the browser holder publishes.
    pub fn replace_with_browser_controller(
        &mut self,
        current: &Attachment,
        device: DeviceSession,
        access: ControllerAccess,
        presentation: PresentationId,
    ) -> Result<LiveSession, CoordinatorError> {
        self.ensure_clean()?;
        self.expire_start();
        check_device(&device)?;
        if device.device != access.uuid
            || !access.current()
            || self
                .start_access
                .as_ref()
                .is_some_and(|(_, original)| !original.same_profile(&access))
        {
            return Err(CoordinatorError::NotAuthenticated);
        }
        self.check_live_grant()?;
        self.reap_connections()?;
        if self.starting.is_some() {
            return Err(CoordinatorError::Busy);
        }
        let policy = self.policy.as_ref().ok_or(CoordinatorError::NotOwned)?;
        if policy.locked && policy.lock_policy == LockPolicy::DisconnectOnLock {
            return Err(CoordinatorError::Policy(Refusal::NotPermitted));
        }
        policy
            .validate_attachment(current)
            .map_err(CoordinatorError::Policy)?;
        if current.role != Role::Control
            || current.device != device.device
            || current.presentation != presentation
            || self.start_access.as_ref().map(|(id, _)| *id) != Some(current.id)
        {
            return Err(CoordinatorError::Policy(Refusal::NotPermitted));
        }
        let grant = Permissions::from_grant(&access.grant, access.path, presentation)
            .map_err(CoordinatorError::Policy)?;
        if !grant.can_control(presentation) {
            return Err(CoordinatorError::Policy(Refusal::NotPermitted));
        }
        self.recheck_isolation()?;
        let device_id = device.device.clone();
        let target = AttachRequest {
            device,
            role: Role::Control,
            path: access.path,
            presentation,
        };
        let owner = self.change_controller(current, &target, Some(grant))?;
        if !access.current() {
            self.revoke(&device_id)?;
            return Err(CoordinatorError::NotAuthenticated);
        }
        self.recheck_isolation()?;
        let live = self.publish_owner(owner)?;
        if !access.current() {
            self.revoke(&device_id)?;
            return Err(CoordinatorError::NotAuthenticated);
        }
        self.start_access = Some((live.attachment.id, access));
        Ok(live)
    }

    /// Validate, without reserving a start attempt, that a verified paired
    /// controller may be admitted after its previous attachment disappeared.
    /// The browser handler performs the actual paired resume when the browser
    /// authenticates; this check must not mutate the live session.
    pub fn browser_control_ready(
        &mut self,
        device: DeviceSession,
        access: ControllerAccess,
        presentation: PresentationId,
    ) -> Result<(), CoordinatorError> {
        self.ensure_clean()?;
        self.expire_start();
        check_device(&device)?;
        if device.device != access.uuid
            || !access.current()
            || self
                .start_access
                .as_ref()
                .is_some_and(|(_, original)| !original.same_profile(&access))
        {
            return Err(CoordinatorError::NotAuthenticated);
        }
        // Eligibility is not an admission. If the paired device requires
        // consent, begin_browser_resume reserves it and complete_paired_start
        // still requires the corresponding fresh local decision.
        let grant = Permissions::from_grant(&access.grant, access.path, presentation)
            .map_err(CoordinatorError::Policy)?;
        if !grant.can_control(presentation) {
            return Err(CoordinatorError::Policy(Refusal::NotPermitted));
        }
        self.check_live_grant()?;
        self.reap_connections()?;
        if self.starting.is_some() {
            return Err(CoordinatorError::Busy);
        }
        let policy = self.policy.as_ref().ok_or(CoordinatorError::NotOwned)?;
        if policy.locked && policy.lock_policy == LockPolicy::DisconnectOnLock {
            return Err(CoordinatorError::Policy(Refusal::NotPermitted));
        }
        let detached = matches!(policy.phase(), Phase::Detached | Phase::Blocked)
            || (policy.phase() == Phase::Active
                && policy.owner().is_none()
                && self.start_access.is_some());
        if !detached || policy.attachments().any(|a| a.device == device.device) {
            return Err(CoordinatorError::Busy);
        }
        Ok(())
    }

    /// Attach the real coordinator viewer membership backing connected browser
    /// viewers. It is view-only, scoped to the publisher's live presentation
    /// and device path, and is explicitly revoked by the host when the last
    /// browser grant using it ends. It never grants control or input.
    pub fn attach_browser_viewer(
        &mut self,
        publisher: &Attachment,
    ) -> Result<Attachment, CoordinatorError> {
        self.ensure_clean()?;
        self.check_live_grant()?;
        self.reap_connections()?;
        let presentation = publisher.presentation;
        let path = publisher.path;
        let wan = self
            .policy
            .as_ref()
            .and_then(|policy| policy.permissions(&publisher.device))
            .is_some_and(|permissions| permissions.wan);
        {
            let policy = self.policy.as_ref().ok_or(CoordinatorError::NotOwned)?;
            if publisher.role != Role::Control
                || policy.phase() != Phase::Active
                || policy
                    .validate_attachment(publisher)
                    .map_err(CoordinatorError::Policy)
                    .is_err()
            {
                return Err(CoordinatorError::Policy(Refusal::NotPermitted));
            }
        }
        self.recheck_isolation()?;
        let device = format!("browser-viewer:{}", uuid::Uuid::new_v4());
        let permissions = Permissions {
            viewer: Some(presentation),
            wan,
            ..Default::default()
        };
        let policy = self.require_policy_mut()?;
        let _ = policy.grant(&device, permissions);
        let viewer = match policy.admit(&device, Role::Viewer, path, presentation) {
            Ok(viewer) => viewer,
            Err(refusal) => {
                policy.revoke(&device);
                return Err(CoordinatorError::Policy(refusal));
            }
        };
        Ok(viewer)
    }

    /// Revoke exactly one host-created browser viewer membership and its
    /// grant. A stale or replaced attachment cannot remove another member,
    /// even if a caller reuses the old device label.
    pub fn detach_browser_viewer(&mut self, member: &Attachment) -> Result<(), CoordinatorError> {
        if member.role != Role::Viewer || !member.device.starts_with("browser-viewer:") {
            return Err(CoordinatorError::Policy(Refusal::NotPermitted));
        }
        let stored = self
            .workstation()
            .and_then(|ws| ws.attachments().find(|a| a.id == member.id));
        let Some(stored) = stored else {
            // Idempotent teardown for an attachment already withdrawn; never
            // fall back to device-name revocation that could hit a replacement.
            return Ok(());
        };
        if stored != member {
            return Err(CoordinatorError::Policy(Refusal::StaleAttachment));
        }
        self.revoke(&member.device)?;
        Ok(())
    }

    pub(in crate::workstation) fn is_live_controller_read(&self) -> bool {
        self.phase == CoordinatorPhase::Active
            && self.pending_cleanup.is_none()
            && self.retired_owner().is_none()
            && !self.controller_dropped()
            && !self.input_release_failed()
    }

    /// The current policy, if one was started. Read-only so effect-producing mutations stay in
    /// coordinator methods that forward cleanup.
    pub fn workstation(&self) -> Option<&Workstation> {
        self.policy.as_ref()
    }

    pub fn owned_session(&self) -> Option<&ProviderSession> {
        self.provider_session.as_ref()
    }

    /// The verified first frame, only while the workstation is active.
    pub fn published_frame(&self) -> Option<&ProviderFrame> {
        self.active_frame.as_ref().filter(|_| {
            self.phase == CoordinatorPhase::Active
                && self.retired_owner().is_none()
                && !self.controller_dropped()
                && !self.input_release_failed()
        })
    }

    // The console can change a grant while it waits for this coordinator's
    // mutex. Retire only the affected attachment, never a later controller.
    fn retired_owner(&self) -> Option<&str> {
        let (id, access) = self.start_access.as_ref()?;
        let owner = self.policy.as_ref()?.owner.as_ref()?;
        (owner.attachment == *id && !access.current()).then_some(&access.uuid)
    }

    pub(super) fn check_live_grant(&mut self) -> Result<(), CoordinatorError> {
        if let Some(device) = self.retired_owner().map(str::to_owned) {
            self.playback_gate.invalidate();
            self.revoke(&device)?;
            return Err(CoordinatorError::Policy(Refusal::NotGranted));
        }
        Ok(())
    }

    /// Background gaming may use the child provider, never borrow a
    /// paired Work session, its audience, or its pending invitation.
    pub(super) fn exclusive_game_owner(&self, owner: &Attachment) -> bool {
        self.start_access.is_none()
            && self.starting.is_none()
            && self.phase == CoordinatorPhase::Active
            && self.policy.as_ref().is_some_and(|session| {
                session.attachments().count() == 1
                    && session.validate_attachment(owner).is_ok()
                    && owner.role == Role::Control
            })
    }

    /// Pin an invitation to the saved grant that admitted this controller.
    /// A socket disconnect may leave viewers on the shared surface. The
    /// weak grant watch still expires on an edit, even a same-value edit.
    pub fn watch_controller_grant(
        &self,
        issuer: &Attachment,
        access: &ControllerAccess,
    ) -> Option<impl Fn() -> bool + Send + Sync + 'static + use<P>> {
        let (id, admitted) = self.start_access.as_ref()?;
        (issuer.role == Role::Control
            && issuer.id == *id
            && self.workstation()?.validate_attachment(issuer).is_ok()
            && admitted.same_grant(access))
        .then(|| admitted.watch_grant())
    }

    /// Whether the current workstation still accepts this exact publisher
    /// surface, including the shared-after-disconnect window while a host
    /// viewer remains attached. Used by host-only browser feed continuation.
    pub fn publisher_surface_live(&self, publisher: &Attachment) -> bool {
        self.phase == CoordinatorPhase::Active
            && self
                .policy
                .as_ref()
                .is_some_and(|ws| ws.accepts_publisher(publisher.id, publisher.presentation))
    }

    /// Fast, non-blocking check run before sending each pre-staged encrypted
    /// video packet on a member's socket. Verifies the session is still active,
    /// the controller's live grant has not retired, the exact attachment is
    /// still valid, and its active video route still owns `track`.
    pub fn allows_video_packet(&self, member: &Attachment, track: (u64, u64)) -> bool {
        self.phase == CoordinatorPhase::Active
            && self.retired_owner().is_none()
            && !self.input_release_failed()
            && self
                .policy
                .as_ref()
                .is_some_and(|session| session.validate_attachment(member).is_ok())
            && self.video.has_track(member, track)
    }

    pub fn has_pending_cleanup(&self) -> bool {
        self.pending_cleanup.is_some()
    }

    /// An admission may be awaiting a local decision while the underlying
    /// session is still detached. Automatic cleanup must wait for that decision.
    pub fn admission_pending(&self) -> bool {
        self.starting.is_some()
    }

    /// Reserve the single startup attempt. Device authentication, signed-in state and an explicit
    /// Work grant are checked before any provider call can occur.
    pub fn begin_start(&mut self, request: StartRequest) -> Result<StartAttempt, CoordinatorError> {
        self.ensure_clean()?;
        if self.local_locked && request.lock_policy == LockPolicy::DisconnectOnLock {
            return Err(CoordinatorError::Policy(Refusal::NotPermitted));
        }
        self.expire_start();
        if !matches!(self.phase, CoordinatorPhase::Idle | CoordinatorPhase::Ended) {
            return Err(CoordinatorError::Busy);
        }
        check_device(&request.device)?;
        if request.role != Role::Control {
            return Err(CoordinatorError::Policy(Refusal::NotPermitted));
        }
        check_work_grant(
            Some(&request.grant),
            request.role,
            request.path,
            request.presentation,
        )?;
        // Detach, loss and end also advance the public generation. Never
        // reuse any of those epochs for a new worker or an old approval.
        let generation = match self.policy.as_ref() {
            Some(p) if p.phase() == Phase::Ended => self.next_generation.max(
                p.generation()
                    .checked_add(1)
                    .ok_or(CoordinatorError::Busy)?,
            ),
            _ => self.next_generation,
        };
        self.next_generation = generation.checked_add(1).ok_or(CoordinatorError::Busy)?;
        let attempt = StartAttempt {
            generation,
            nonce: uuid::Uuid::new_v4(),
        };
        self.starting = Some(StartingAttempt {
            attempt,
            request,
            paired: None,
            admission: Admission::Start,
            dialog: None,
        });
        self.phase = CoordinatorPhase::Starting;
        Ok(attempt)
    }

    /// Reserve without calling the provider. Only a fresh paired identity
    /// can select the saved permissions, device label and network path.
    pub fn begin_paired_start(
        &mut self,
        device: DeviceSession,
        access: ControllerAccess,
        presentation: PresentationId,
        lock_policy: LockPolicy,
    ) -> Result<StartAttempt, CoordinatorError> {
        if device.device != access.uuid || !access.current() {
            return Err(CoordinatorError::NotAuthenticated);
        }
        let request = StartRequest {
            device,
            role: Role::Control,
            path: access.path,
            presentation,
            // These are reserved rights only. complete_start refuses a paired
            // attempt, even if the caller retained its StartAttempt.
            grant: Permissions::from_grant(&access.grant, access.path, presentation)
                .map_err(CoordinatorError::Policy)?,
            lock_policy,
        };
        let attempt = self.begin_start(request)?;
        let reserved = self.starting.as_mut().expect("just reserved");
        reserved.paired = Some((access, Instant::now() + Duration::from_secs(60)));
        Ok(attempt)
    }

    /// Reauthorize before resuming the existing provider. An owner who
    /// leaves viewers behind also needs fresh approval to return.
    pub fn begin_paired_resume(
        &mut self,
        device: DeviceSession,
        access: ControllerAccess,
        presentation: PresentationId,
    ) -> Result<StartAttempt, CoordinatorError> {
        self.reserve_member(None, device, access, presentation, Role::Control, false)
    }

    /// Re-admit the paired identity for an approved browser takeover.
    /// The browser sees the invited presentation, but never inherits the
    /// paired controller's local state or its pending transfers.
    pub fn begin_browser_resume(
        &mut self,
        device: DeviceSession,
        access: ControllerAccess,
        presentation: PresentationId,
    ) -> Result<StartAttempt, CoordinatorError> {
        self.reserve_member(None, device, access, presentation, Role::Control, true)
    }

    /// Identify an uninterrupted presentation after the controller left.
    /// Returning the old attachment ID permits exact invitation checks only.
    /// Admission still needs a fresh grant check, token and input generation.
    pub fn previous_presentation(
        &self,
        access: &ControllerAccess,
    ) -> Option<(super::AttachmentId, PresentationId)> {
        let (id, previous) = self.start_access.as_ref()?;
        let policy = self.policy.as_ref()?;
        if self.pending_cleanup.is_some()
            || !matches!(policy.phase(), Phase::Active | Phase::Detached)
            || policy.owner().is_some()
            || !previous.same_grant(access)
        {
            return None;
        }
        let rights = policy.permissions(&access.uuid)?;
        rights.control.then_some((*id, rights.viewer?))
    }

    /// The caller supplies the current control attachment from the trusted
    /// host state. Do not disturb it while the target awaits local approval.
    pub fn begin_paired_handoff(
        &mut self,
        current: &Attachment,
        device: DeviceSession,
        access: ControllerAccess,
        presentation: PresentationId,
    ) -> Result<StartAttempt, CoordinatorError> {
        self.reserve_member(
            Some(current),
            device,
            access,
            presentation,
            Role::Control,
            false,
        )
    }

    fn reserve_member(
        &mut self,
        current: Option<&Attachment>,
        device: DeviceSession,
        access: ControllerAccess,
        presentation: PresentationId,
        role: Role,
        browser: bool,
    ) -> Result<StartAttempt, CoordinatorError> {
        self.ensure_clean()?;
        self.expire_start();
        check_device(&device)?;
        if device.device != access.uuid
            || !access.current()
            || self
                .start_access
                .as_ref()
                .is_some_and(|(_, original)| !original.same_profile(&access))
        {
            return Err(CoordinatorError::NotAuthenticated);
        }
        self.check_live_grant()?;
        self.reap_connections()?;
        let policy = self.policy.as_ref().ok_or(CoordinatorError::NotOwned)?;
        if policy.locked && policy.lock_policy == LockPolicy::DisconnectOnLock {
            return Err(CoordinatorError::Policy(Refusal::NotPermitted));
        }
        if self.starting.is_some() {
            return Err(CoordinatorError::Busy);
        }
        let admission = if let Some(owner) = current {
            policy
                .validate_attachment(owner)
                .map_err(CoordinatorError::Policy)?;
            if owner.role != Role::Control
                || owner.device == device.device
                || self.start_access.as_ref().map(|(id, _)| *id) != Some(owner.id)
            {
                return Err(CoordinatorError::Policy(Refusal::NotPermitted));
            }
            let viewer = policy
                .attachments()
                .find(|a| a.device == device.device)
                .map(|a| a.id);
            if role == Role::Viewer {
                if viewer.is_some() {
                    return Err(CoordinatorError::Policy(Refusal::AlreadyAttached));
                }
                Admission::Viewer {
                    owner: owner.clone(),
                }
            } else {
                Admission::Handoff {
                    owner: owner.clone(),
                    viewer,
                }
            }
        } else {
            if !(matches!(policy.phase(), Phase::Detached | Phase::Blocked)
                || (policy.phase() == Phase::Active
                    && policy.owner().is_none()
                    && self.start_access.is_some()))
            {
                return Err(CoordinatorError::Busy);
            }
            if policy.attachments().any(|a| a.device == device.device) {
                return Err(CoordinatorError::Policy(Refusal::AlreadyAttached));
            }
            Admission::Resume {
                from: policy.phase(),
                browser,
            }
        };
        let request = StartRequest {
            device,
            role,
            path: access.path,
            presentation,
            grant: Permissions::from_grant(&access.grant, access.path, presentation)
                .map_err(CoordinatorError::Policy)?,
            lock_policy: policy.lock_policy,
        };
        let attempt = StartAttempt {
            generation: policy.generation(),
            nonce: uuid::Uuid::new_v4(),
        };
        self.starting = Some(StartingAttempt {
            attempt,
            request,
            paired: Some((access, Instant::now() + Duration::from_secs(60))),
            admission,
            dialog: None,
        });
        Ok(attempt)
    }

    fn clear_reservation(&mut self) {
        self.discard_reservation(Outcome::Cancelled);
    }

    fn discard_reservation(&mut self, reason: Outcome) {
        if let Some(pending) = self.starting.take()
            && let Some((access, until)) = pending.paired
        {
            access.record(if Instant::now() >= until {
                Outcome::Expired
            } else if reason == Outcome::Cancelled
                && pending
                    .dialog
                    .as_ref()
                    .is_some_and(approval::Issued::declined)
            {
                Outcome::Declined
            } else {
                reason
            });
        }
        if self.phase == CoordinatorPhase::Starting {
            self.phase = match self.policy.as_ref().map(Workstation::phase) {
                Some(Phase::Ended) => CoordinatorPhase::Ended,
                _ => CoordinatorPhase::Idle,
            };
        }
    }

    fn reservation_current(&self, pending: &StartingAttempt) -> bool {
        if self.pending_cleanup.is_some()
            || pending
                .dialog
                .as_ref()
                .is_some_and(|dialog| !dialog.current())
            || pending
                .paired
                .as_ref()
                .is_some_and(|(access, until)| Instant::now() >= *until || !access.current())
        {
            return false;
        }
        if matches!(pending.admission, Admission::Start) {
            return self.phase == CoordinatorPhase::Starting
                && self.policy.as_ref().is_none_or(|policy| {
                    policy.phase() == Phase::Ended
                        && pending.attempt.generation > policy.generation()
                });
        }
        let Some(policy) = &self.policy else {
            return false;
        };
        if pending.attempt.generation != policy.generation() {
            return false;
        }
        match &pending.admission {
            Admission::Start => unreachable!(),
            Admission::Resume { from, .. } => policy.phase() == *from && policy.owner().is_none(),
            Admission::Handoff { owner, .. } | Admission::Viewer { owner } => {
                let expected = match &pending.admission {
                    Admission::Handoff { viewer, .. } => *viewer,
                    _ => None,
                };
                self.retired_owner().is_none()
                    && !self.controller_dropped()
                    && !self.input_release_failed()
                    && policy.validate_attachment(owner).is_ok()
                    && policy
                        .attachments()
                        .find(|a| a.device == pending.request.device.device)
                        .map(|a| a.id)
                        == expected
            }
        }
    }

    /// Also called on new admission, so abandonment cannot lock out later starts.
    pub fn expire_start(&mut self) -> bool {
        if self
            .starting
            .as_ref()
            .is_some_and(|s| !self.reservation_current(s))
        {
            self.clear_reservation();
            return true;
        }
        false
    }

    pub fn local_prompt(&self, attempt: StartAttempt) -> Option<LocalPrompt<'_>> {
        let pending = self.starting.as_ref().filter(|s| s.attempt == attempt)?;
        let (access, _) = pending.paired.as_ref()?;
        (pending.dialog.is_none()
            && access.grant.require_approval
            && self.reservation_current(pending))
        .then_some(LocalPrompt {
            device_name: &access.name,
            resuming: matches!(pending.admission, Admission::Resume { .. }),
            handoff: matches!(pending.admission, Admission::Handoff { .. }),
            viewer: matches!(pending.admission, Admission::Viewer { .. }),
            path: access.path,
            presentation: pending.request.presentation,
            grant: &access.grant,
        })
    }

    /// A late reply, including one for the other role, cannot consume a
    /// different device's reservation at the same generation.
    fn approval_terms(
        &mut self,
        attempt: StartAttempt,
        approval: Option<LocalApproval>,
        role: Role,
    ) -> Result<(DeviceSession, ControllerAccess, Instant), CoordinatorError> {
        let pending = self
            .starting
            .as_ref()
            .filter(|s| s.attempt == attempt && s.request.role == role)
            .ok_or(CoordinatorError::StaleAttempt)?;
        let (access, until) = pending
            .paired
            .as_ref()
            .ok_or(CoordinatorError::StaleAttempt)?;
        if !access.current() {
            self.discard_reservation(Outcome::Failed);
            return Err(CoordinatorError::NotAuthenticated);
        }
        if Instant::now() >= *until
            || approval.is_some() != access.grant.require_approval
            || !approval::matches(pending.dialog.as_ref(), approval.as_ref())
        {
            self.discard_reservation(Outcome::Declined);
            return Err(CoordinatorError::ConfirmationRequired);
        }
        let terms = (pending.request.device.clone(), access.clone(), *until);
        // Consume any dialog before provider work. Subsequent checks concern
        // the grant, device and worker, independent of the UI's lifetime.
        self.starting.as_mut().expect("checked reservation").dialog = None;
        Ok(terms)
    }

    /// Re-read pairing, signed-in state and the journal around provider work.
    pub fn complete_paired_start(
        &mut self,
        attempt: StartAttempt,
        approval: Option<LocalApproval>,
        current: impl FnMut() -> Option<(DeviceSession, ControllerAccess)>,
    ) -> Result<LiveSession, CoordinatorError> {
        let (device, expected, until) = self.approval_terms(attempt, approval, Role::Control)?;
        let success = match self
            .starting
            .as_ref()
            .expect("checked reservation")
            .admission
        {
            Admission::Start => Outcome::Started,
            Admission::Resume { .. } => Outcome::Resumed,
            Admission::Handoff { .. } => Outcome::Handoff,
            Admission::Viewer { .. } => unreachable!(),
        };
        let record = expected.on_completion(success, until);
        let result = self.attach_controller(attempt, device, expected, until, current);
        record(result.is_ok());
        result
    }

    fn attach_controller(
        &mut self,
        attempt: StartAttempt,
        device: DeviceSession,
        expected: ControllerAccess,
        until: Instant,
        mut current: impl FnMut() -> Option<(DeviceSession, ControllerAccess)>,
    ) -> Result<LiveSession, CoordinatorError> {
        let pending = self.starting.as_ref().expect("checked reservation");
        let mut valid = || {
            current().is_some_and(|(auth, grant)| {
                auth == device
                    && grant.same_grant(&expected)
                    && grant.name == expected.name
                    && Instant::now() < until
            })
        };
        if !matches!(pending.admission, Admission::Start) {
            let pending = self.starting.take().expect("checked reservation");
            self.ensure_clean()?;
            let policy = self.policy.as_ref().ok_or(CoordinatorError::NotOwned)?;
            if policy.generation() != attempt.generation {
                return Err(CoordinatorError::StaleAttempt);
            }
            if !valid() {
                return Err(CoordinatorError::NotAuthenticated);
            }
            let request = AttachRequest {
                device: device.clone(),
                role: Role::Control,
                path: pending.request.path,
                presentation: pending.request.presentation,
            };
            let result = match pending.admission {
                Admission::Handoff { ref owner, .. } => {
                    self.recheck_isolation()?;
                    if !valid() {
                        return Err(CoordinatorError::NotAuthenticated);
                    }
                    self.check_live_grant()?;
                    self.reap_connections()?;
                    // A viewer may have disconnected during provider observation.
                    // Never promote a replacement using a previous prompt.
                    if !self.reservation_current(&pending) {
                        return Err(CoordinatorError::StaleAttempt);
                    }
                    let attachment =
                        self.change_controller(owner, &request, Some(pending.request.grant))?;
                    if !valid() {
                        self.revoke(&device.device)?;
                        return Err(CoordinatorError::NotAuthenticated);
                    }
                    self.recheck_isolation()
                        .and_then(|()| self.publish_owner(attachment))
                }
                Admission::Resume { from, browser } => {
                    if policy.phase() != from
                        || policy.owner().is_some()
                        || policy.attachments().any(|a| a.device == device.device)
                    {
                        return Err(CoordinatorError::StaleAttempt);
                    }
                    if let Some((_, old)) = &self.start_access
                        && !old.same_grant(&expected)
                    {
                        // Never carry paused file jobs over a change of authority.
                        let old_device = old.uuid.clone();
                        self.revoke(&old_device)?;
                    }
                    if browser {
                        // Only rotate after the approval and identity checks.
                        // Admission will bind a new history for this owner.
                        self.require_policy_mut()?.transfers = Default::default();
                    }
                    self.install_grant(&device.device, pending.request.grant)?;
                    if from == Phase::Active {
                        self.admit_active(request)
                            .and_then(|a| self.publish_owner(a))
                    } else {
                        self.reattach(request, from, true)
                    }
                }
                Admission::Start | Admission::Viewer { .. } => unreachable!(),
            };
            let live = match result {
                Ok(live) if valid() => live,
                other => {
                    let error = other.err().unwrap_or(CoordinatorError::NotAuthenticated);
                    match self.revoke(&device.device) {
                        Ok(_) | Err(CoordinatorError::CleanupPending) => return Err(error),
                        Err(cleanup) => return Err(cleanup),
                    }
                }
            };
            self.start_access = Some((live.attachment.id, expected));
            return Ok(live);
        }
        self.initialize_checked(attempt, valid)
    }

    /// Cancel a reserved startup attempt before provider initialization begins.
    pub fn cancel_start(&mut self, attempt: StartAttempt) -> Result<(), CoordinatorError> {
        if self.starting.is_none() {
            return Err(CoordinatorError::NotStarting);
        }
        if self.starting.as_ref().map(|s| s.attempt) != Some(attempt) {
            return Err(CoordinatorError::StaleAttempt);
        }
        self.clear_reservation();
        Ok(())
    }

    /// Initialize the provider, verify identity, isolation and first frame, and only then publish
    /// the attachment. Any failure unwinds the provider and does not publish an active session.
    pub fn complete_start(
        &mut self,
        attempt: StartAttempt,
    ) -> Result<LiveSession, CoordinatorError> {
        if self
            .starting
            .as_ref()
            .is_some_and(|s| s.attempt == attempt && s.paired.is_some())
        {
            return Err(CoordinatorError::ConfirmationRequired);
        }
        self.initialize_checked(attempt, || true)
    }

    fn initialize_checked(
        &mut self,
        attempt: StartAttempt,
        mut current: impl FnMut() -> bool,
    ) -> Result<LiveSession, CoordinatorError> {
        if self.phase != CoordinatorPhase::Starting {
            return Err(CoordinatorError::NotStarting);
        }
        let Some(starting) = self.starting.take() else {
            return Err(CoordinatorError::NotStarting);
        };
        if starting.attempt != attempt {
            self.starting = Some(starting);
            return Err(CoordinatorError::StaleAttempt);
        }
        if !current() {
            self.phase = match self.policy.as_ref().map(Workstation::phase) {
                Some(Phase::Ended) => CoordinatorPhase::Ended,
                _ => CoordinatorPhase::Idle,
            };
            return Err(CoordinatorError::NotAuthenticated);
        }
        let generation = starting.attempt.generation;
        let request = starting.request;
        let provider_start = ProviderStart {
            generation,
            device: request.device.device.clone(),
            role: request.role,
            presentation: request.presentation,
        };

        let session = match self.provider.initialize(&provider_start) {
            Ok(session) => session,
            Err(error) => {
                return Err(self.unwind_start(generation, CoordinatorError::Provider(error)));
            }
        };
        if session.generation != generation {
            return Err(self.unwind_start(generation, CoordinatorError::InvalidProviderSession));
        }

        let evidence = match self.provider.observe(&session) {
            Ok(evidence) => evidence,
            Err(error) => {
                return Err(self.unwind_start(generation, CoordinatorError::Provider(error)));
            }
        };
        if evidence.session.target != session.identity {
            return Err(self.unwind_start(generation, CoordinatorError::InvalidProviderIdentity));
        }
        let verified = match evidence.verify() {
            Ok(verified) => verified,
            Err(loss) => {
                return Err(self.unwind_start(generation, CoordinatorError::Isolation(loss)));
            }
        };

        if !current() {
            return Err(self.unwind_start(generation, CoordinatorError::NotAuthenticated));
        }
        let frame = match self.provider.first_frame(&session, request.presentation) {
            Ok(frame) => frame,
            Err(error) => {
                return Err(self.unwind_start(generation, CoordinatorError::Provider(error)));
            }
        };
        if let Err(error) = validate_frame(&frame, &session, request.presentation) {
            return Err(self.unwind_start(generation, error));
        }

        // A provider can block for a frame while the desktop or audio lease
        // changes. Never publish that frame based on the pre-capture sample.
        let evidence = self
            .provider
            .observe(&session)
            .map_err(|error| self.unwind_start(generation, CoordinatorError::Provider(error)))?;
        let verified = verified
            .revalidate(&evidence)
            .map_err(|loss| self.unwind_start(generation, CoordinatorError::Isolation(loss)))?;
        let mut policy = Workstation::start(verified, request.lock_policy);
        policy.locked = self.local_locked;
        policy.generation = generation;
        let grant_effects = policy.grant(&request.device.device, request.grant);
        debug_assert!(grant_effects.is_empty());
        let attachment = match policy.admit(
            &request.device.device,
            request.role,
            request.path,
            request.presentation,
        ) {
            Ok(attachment) => attachment,
            Err(refusal) => {
                let _ = policy.end();
                return Err(self.unwind_start(generation, CoordinatorError::Policy(refusal)));
            }
        };

        if !current() {
            return Err(self.unwind_start(generation, CoordinatorError::NotAuthenticated));
        }
        self.start_access = starting.paired.map(|(access, _)| (attachment.id, access));
        self.provider_session = Some(session);
        self.policy = Some(policy);
        self.last_evidence = Some(evidence);
        self.last_sequence = frame.sequence;
        self.active_frame = Some(frame.clone());
        self.phase = CoordinatorPhase::Active;
        Ok(LiveSession { attachment, frame })
    }

    /// Convenience for reserving and immediately completing one startup attempt.
    pub fn start(&mut self, request: StartRequest) -> Result<LiveSession, CoordinatorError> {
        let attempt = self.begin_start(request)?;
        self.complete_start(attempt)
    }

    /// Resume a detached workstation from a signed-in authenticated device with its existing
    /// explicit Work grant. The provider stays alive; fresh evidence must match the same identity
    /// and routes, and a fresh first frame is required before the returning attachment publishes.
    pub fn resume(&mut self, request: AttachRequest) -> Result<LiveSession, CoordinatorError> {
        self.reattach(request, Phase::Detached, false)
    }

    /// Recover the same provider without reviving any previous grants or channels.
    pub fn recover(&mut self, request: AttachRequest) -> Result<LiveSession, CoordinatorError> {
        self.reattach(request, Phase::Blocked, false)
    }

    /// Paired admissions always require a fresh read of the journal. An
    /// owner-confirmed start never turns into an unattended grant.
    fn reject_reused_approval(&self) -> Result<(), CoordinatorError> {
        if self.start_access.is_some() {
            return Err(CoordinatorError::ConfirmationRequired);
        }
        Ok(())
    }

    fn reattach(
        &mut self,
        request: AttachRequest,
        from: Phase,
        paired: bool,
    ) -> Result<LiveSession, CoordinatorError> {
        self.ensure_clean()?;
        self.expire_start();
        check_device(&request.device)?;
        if !paired {
            self.reject_reused_approval()?;
        }
        if self.starting.is_some() {
            return Err(CoordinatorError::Busy);
        }
        if request.role != Role::Control {
            return Err(CoordinatorError::Policy(Refusal::NotPermitted));
        }
        let session = self
            .provider_session
            .clone()
            .ok_or(CoordinatorError::NotOwned)?;
        let policy = self.policy.as_ref().ok_or(CoordinatorError::NotOwned)?;
        if policy.phase() != from {
            return Err(CoordinatorError::Policy(if from == Phase::Detached {
                Refusal::NotDetached
            } else {
                Refusal::NotBlocked
            }));
        }
        check_work_grant(
            policy.permissions(&request.device.device),
            request.role,
            request.path,
            request.presentation,
        )?;
        let evidence = match self.provider.observe(&session) {
            Ok(evidence) => evidence,
            Err(error) => {
                self.block_current()?;
                return Err(CoordinatorError::Provider(error));
            }
        };
        let policy = self.require_policy_mut()?;
        let result = if from == Phase::Detached {
            policy.resume(&evidence)
        } else {
            policy.recover(&evidence)
        };
        if let Err(refusal) = result {
            self.sync_phase_from_policy();
            if from == Phase::Detached && self.phase == CoordinatorPhase::Blocked {
                self.forward_live_effects(Effects::all(), CleanupTarget::Blocked)?;
            }
            return Err(CoordinatorError::Policy(refusal));
        }
        self.last_evidence = Some(evidence);
        let attachment = match self.require_policy_mut()?.admit(
            &request.device.device,
            request.role,
            request.path,
            request.presentation,
        ) {
            Ok(attachment) => attachment,
            Err(refusal) => {
                self.block_current()?;
                return Err(CoordinatorError::Policy(refusal));
            }
        };
        self.publish_owner(attachment)
    }

    fn publish_owner(&mut self, attachment: Attachment) -> Result<LiveSession, CoordinatorError> {
        self.files.reconcile(self.policy.as_ref());
        let session = self
            .provider_session
            .as_ref()
            .ok_or(CoordinatorError::NotOwned)?;
        let result = self
            .provider
            .first_frame(session, attachment.presentation)
            .map_err(CoordinatorError::Provider)
            .and_then(|frame| {
                validate_frame(&frame, session, attachment.presentation)?;
                if frame.sequence <= self.last_sequence {
                    return Err(CoordinatorError::InvalidFirstFrame);
                }
                Ok(frame)
            });
        let frame = match result {
            Ok(frame) => frame,
            Err(error) => {
                self.block_current()?;
                return Err(error);
            }
        };
        self.recheck_isolation()?;
        self.last_sequence = frame.sequence;
        self.active_frame = Some(frame.clone());
        self.phase = CoordinatorPhase::Active;
        Ok(LiveSession { attachment, frame })
    }

    /// Replacing a presentation is a release boundary too. A missing reply
    /// makes the worker's held state unknown, even if the owner stays put.
    pub(in crate::workstation) fn release_window_input(&mut self) -> Result<(), CoordinatorError> {
        if let Err(error) = InputLease::retire(&mut self.window_input) {
            self.block_current()?;
            return Err(CoordinatorError::CleanupFailed(error));
        }
        Ok(())
    }

    /// The new owner cannot use input or receive frames before old routes close.
    pub fn handoff_control(
        &mut self,
        current: &Attachment,
        target: AttachRequest,
    ) -> Result<LiveSession, CoordinatorError> {
        self.ensure_clean()?;
        check_device(&target.device)?;
        self.reject_reused_approval()?;
        if target.role != Role::Control || current.device == target.device.device {
            return Err(CoordinatorError::Policy(Refusal::NotPermitted));
        }
        self.require_policy_mut()?
            .validate_attachment(current)
            .map_err(CoordinatorError::Policy)?;
        self.recheck_isolation()?;
        let owner = self.change_controller(current, &target, None)?;
        self.recheck_isolation()?;
        self.publish_owner(owner)
    }

    fn change_controller(
        &mut self,
        current: &Attachment,
        target: &AttachRequest,
        grant: Option<Permissions>,
    ) -> Result<Attachment, CoordinatorError> {
        let generation = self
            .provider_session
            .as_ref()
            .ok_or(CoordinatorError::NotOwned)?
            .generation;
        let mut failure = None;
        let policy = self.policy.as_mut().ok_or(CoordinatorError::NotOwned)?;
        let result = policy.handoff_with_grant(
            current,
            &target.device.device,
            target.path,
            target.presentation,
            grant,
            |effects| {
                self.playback_gate.invalidate();
                self.controller = None;
                self.files = Default::default();
                self.clipboard = None;
                self.audio = audio::Routes::default();
                let released = InputLease::retire(&mut self.window_input);
                self.video.reconcile(None);
                self.media.reconcile(None);
                // Still ask the provider to fence every endpoint when the
                // window worker failed to confirm a release.
                if let Err(error) = released.and(self.provider.apply_effects(generation, effects)) {
                    failure = Some(error);
                    return false;
                }
                true
            },
        );
        if let Some(error) = failure {
            // The policy has already fenced both tokens. Replay full cleanup on retry.
            self.record_cleanup_failure(generation, Effects::all(), false, CleanupTarget::Blocked);
            return Err(CoordinatorError::CleanupFailed(error));
        }
        let handoff = result.map_err(CoordinatorError::Policy)?;
        self.active_frame = None;
        Ok(handoff.attachment)
    }

    /// Admit an additional authenticated device on the active workstation.
    pub fn admit(&mut self, request: AttachRequest) -> Result<Attachment, CoordinatorError> {
        self.ensure_clean()?;
        check_device(&request.device)?;
        self.reject_reused_approval()?;
        let attachment = self.admit_active(request)?;
        if attachment.role == Role::Control {
            return Ok(self.publish_owner(attachment)?.attachment);
        }
        Ok(attachment)
    }

    fn admit_active(&mut self, request: AttachRequest) -> Result<Attachment, CoordinatorError> {
        self.recheck_isolation()?;
        let attachment = self
            .require_policy_mut()?
            .admit(
                &request.device.device,
                request.role,
                request.path,
                request.presentation,
            )
            .map_err(CoordinatorError::Policy)?;
        if request.role == Role::Control {
            self.playback_gate.invalidate();
            self.clipboard = None;
            self.audio = audio::Routes::default();
            self.release_window_input()?;
            self.video.reconcile(None);
            self.media.reconcile(None);
        }
        Ok(attachment)
    }

    /// Invalidate a reservation when its caller disconnects or its grant changes.
    fn cancel_device_start(&mut self, device: &str) -> bool {
        if self.starting.as_ref().is_some_and(|s| {
            s.request.device.device == device
                || matches!(&s.admission, Admission::Handoff { owner, .. } | Admission::Viewer { owner } if owner.device == device)
        }) {
            self.clear_reservation();
            self.policy.is_none()
        } else {
            false
        }
    }

    /// Set or replace an explicit grant and forward every resulting cleanup effect.
    pub fn grant(
        &mut self,
        device: &str,
        permissions: Permissions,
    ) -> Result<Effects, CoordinatorError> {
        self.playback_gate.invalidate();
        self.ensure_clean()?;
        if self.cancel_device_start(device) {
            return Ok(Effects::default());
        }
        // The journal is the only source of member permissions on a
        // paired workstation. A console revocation uses invalidate_access.
        self.reject_reused_approval()?;
        self.install_grant(device, permissions)
    }

    fn install_grant(
        &mut self,
        device: &str,
        permissions: Permissions,
    ) -> Result<Effects, CoordinatorError> {
        self.playback_gate.invalidate();
        let effects = self.require_policy_mut()?.grant(device, permissions);
        self.sync_phase_from_policy();
        if !effects.is_empty() {
            self.forward_live_effects(effects, CleanupTarget::Blocked)?;
        }
        Ok(effects)
    }

    /// Invalidate authority already handed to a provider. New access must
    /// pass admission again, even if a later edit restores the old grant.
    /// Emergency revocation never signs out the worker or ends its apps.
    pub fn invalidate_access(&mut self, device: Option<&str>) -> Result<(), CoordinatorError> {
        if let Some(device) = device {
            if self.cancel_device_start(device) || self.policy.is_none() {
                return self.ensure_clean();
            }
            self.revoke(device)?;
            return Ok(());
        }
        self.clear_reservation();
        if let Some(policy) = &mut self.policy {
            policy.revoke_all();
            self.detach()?;
        }
        self.ensure_clean()
    }

    /// Revoke a device's grant and forward its cleanup effects.
    pub fn revoke(&mut self, device: &str) -> Result<Effects, CoordinatorError> {
        self.playback_gate.invalidate();
        // A failed teardown blocks admissions, never revocation. Retire
        // authority now so a later successful drain cannot restore it.
        if let Some(pending) = &mut self.pending_cleanup {
            if let Some(policy) = &mut self.policy {
                let effects = policy.revoke(device);
                if !effects.is_empty() {
                    pending.effects.push(effects);
                }
            }
            return Err(CoordinatorError::CleanupPending);
        }
        if self.cancel_device_start(device) {
            return Ok(Effects::default());
        }
        let effects = self.require_policy_mut()?.revoke(device);
        self.sync_phase_from_policy();
        if !effects.is_empty() {
            self.forward_live_effects(effects, CleanupTarget::Blocked)?;
        }
        Ok(effects)
    }

    /// One verified controller connection serves all private channels on
    /// this attachment. A second connection requires a fresh attachment.
    pub(in crate::workstation) fn pin_controller(
        &mut self,
        owner: &Attachment,
        id: std::sync::Weak<()>,
    ) -> Result<(), rubylight_wire::work_bind::Error> {
        use rubylight_wire::work_bind::Error;
        self.reap_connections().map_err(|_| Error::Stale)?;
        if owner.role != Role::Control
            || id.strong_count() == 0
            || !self
                .workstation()
                .is_some_and(|ws| ws.validate_attachment(owner).is_ok())
        {
            return Err(Error::Denied);
        }
        if let Some((current, active)) = &self.controller {
            if *current != owner.id || !active.ptr_eq(&id) {
                return Err(Error::Conflict);
            }
        } else {
            self.controller = Some((owner.id, id));
        }
        Ok(())
    }

    fn controller_owner(&self, id: super::AttachmentId) -> Option<&str> {
        let ws = self.policy.as_ref()?;
        ws.owner.as_ref().filter(|o| o.attachment == id)?;
        ws.owner()
    }

    fn input_release_failed(&self) -> bool {
        self.window_input
            .as_ref()
            .is_some_and(InputLease::uncertain)
    }

    fn controller_dropped(&self) -> bool {
        self.controller.as_ref().is_some_and(|(owner, id)| {
            id.strong_count() == 0 && self.controller_owner(*owner).is_some()
        })
    }

    /// The caller captures the non-owning socket identity while registering
    /// the transport. Never resolve a deferred close by device name alone.
    pub fn controller_lost(
        &mut self,
        id: &std::sync::Weak<()>,
    ) -> Result<Effects, CoordinatorError> {
        let Some((owner, active)) = self.controller.as_ref() else {
            return Ok(Effects::default());
        };
        if !active.ptr_eq(id) {
            return Ok(Effects::default());
        }
        let Some(device) = self.controller_owner(*owner).map(str::to_owned) else {
            self.controller = None;
            return Ok(Effects::default());
        };
        let effects = self.disconnect(&device)?;
        self.controller = None;
        Ok(effects)
    }

    /// A paired connection can belong to the controller or to one viewer.
    /// Look up the exact attachment before using the device-level operation.
    pub fn member_lost(&mut self, id: &std::sync::Weak<()>) -> Result<Effects, CoordinatorError> {
        if let Some(member) = self.video.viewer_on(id) {
            if self
                .policy
                .as_ref()
                .is_some_and(|ws| ws.attachments().any(|a| a == member))
            {
                let device = member.device.clone();
                return self.disconnect(&device);
            }
            return Ok(Effects::default());
        }
        self.controller_lost(id)
    }

    // Also cover a transport task exiting before the close callback arrives.
    pub(in crate::workstation) fn reap_connections(&mut self) -> Result<(), CoordinatorError> {
        if self.input_release_failed() {
            self.block_current()?;
            return Err(CoordinatorError::CleanupFailed(ProviderError::Unavailable));
        }
        self.reap_viewers()?;
        while let Some(id) = self.video.lost_viewer() {
            self.member_lost(&id)?;
            self.video.reconcile(self.policy.as_ref());
            if self.video.viewer_on(&id).is_some() {
                return Err(CoordinatorError::Policy(Refusal::StaleAttachment));
            }
        }
        if let Some((owner, id)) = &self.controller {
            if self.controller_owner(*owner).is_none() {
                self.controller = None;
            } else if id.strong_count() == 0 {
                self.controller_lost(&id.clone())?;
                return Err(CoordinatorError::Policy(Refusal::StaleAttachment));
            }
        }
        Ok(())
    }

    /// Disconnect one device, forwarding effects while keeping the provider alive.
    pub fn disconnect(&mut self, device: &str) -> Result<Effects, CoordinatorError> {
        self.playback_gate.invalidate();
        self.ensure_clean()?;
        if self.cancel_device_start(device) {
            return Ok(Effects::default());
        }
        let effects = self.require_policy_mut()?.disconnect(device);
        self.sync_phase_from_policy();
        if !effects.is_empty() {
            self.forward_live_effects(effects, CleanupTarget::Blocked)?;
        }
        Ok(effects)
    }

    /// Detach every device. Work keeps running in the provider; no shutdown is sent.
    pub fn detach(&mut self) -> Result<Effects, CoordinatorError> {
        self.playback_gate.invalidate();
        self.ensure_clean()?;
        let effects = self.require_policy_mut()?.detach();
        self.clear_reservation();
        self.sync_phase_from_policy();
        if !effects.is_empty() {
            self.forward_live_effects(effects, CleanupTarget::Blocked)?;
        }
        Ok(effects)
    }

    /// Queue an action against a live attachment.
    pub fn queue(
        &mut self,
        attachment: &Attachment,
        kind: ActionKind,
    ) -> Result<ActionId, CoordinatorError> {
        self.ensure_clean()?;
        self.check_live_grant()?;
        self.reap_connections()?;
        self.require_policy_mut()?
            .queue(attachment, kind)
            .map_err(CoordinatorError::Policy)
    }

    /// Consume an action after obtaining fresh provider evidence and forwarding any cleanup on
    /// isolation loss.
    pub fn dispatch(&mut self, id: ActionId) -> Result<ActionKind, CoordinatorError> {
        // A provider observation covers all live media and devices, even
        // when this particular action has already been consumed or revoked.
        self.recheck_isolation().map_err(|error| match error {
            CoordinatorError::Isolation(_) => CoordinatorError::Policy(Refusal::IsolationLost),
            other => other,
        })?;
        self.policy
            .as_mut()
            .expect("isolation check requires a live policy")
            .take_action(id)
            .map_err(|(refusal, _)| CoordinatorError::Policy(refusal))
    }

    /// Recheck isolation with fresh provider evidence, forwarding cleanup if it fails.
    pub fn recheck_isolation(&mut self) -> Result<(), CoordinatorError> {
        self.ensure_clean()?;
        self.reap_connections()?;
        let Some(session) = self.provider_session.as_ref() else {
            return Err(CoordinatorError::NotOwned);
        };
        if self.policy.is_none() {
            return Err(CoordinatorError::Policy(Refusal::NotActive));
        }
        let evidence = match self.provider.observe(session) {
            Ok(evidence) => evidence,
            Err(error) => {
                self.block_current()?;
                return Err(CoordinatorError::Provider(error));
            }
        };
        self.accept_observation(evidence)
    }

    /// The provider sampled every boundary after I/O while still holding
    /// the desktop fence. Reap any lost connections before releasing data.
    fn finish_observed_io<T>(
        &mut self,
        result: Result<(T, IsolationEvidence), ProviderError>,
    ) -> Result<T, CoordinatorError> {
        let (value, evidence) = match result {
            Ok(observed) => observed,
            Err(error) => {
                self.block_current()?;
                return Err(CoordinatorError::Provider(error));
            }
        };
        self.ensure_clean()?;
        self.reap_connections()?;
        self.accept_observation(evidence)?;
        Ok(value)
    }

    fn accept_observation(&mut self, evidence: IsolationEvidence) -> Result<(), CoordinatorError> {
        let result = self
            .require_policy_mut()?
            .recheck_isolation(Some(&evidence));
        match result {
            Ok(()) => {
                self.last_evidence = Some(evidence);
                self.check_live_grant()?;
                self.reap_connections()
            }
            Err((loss, effects)) => {
                self.playback_gate.invalidate();
                self.clear_reservation();
                self.sync_phase_from_policy();
                self.active_frame = None;
                self.forward_live_effects(effects, CleanupTarget::Blocked)?;
                Err(CoordinatorError::Isolation(loss))
            }
        }
    }

    /// Fence a device after a network change and forward the resulting cleanup.
    pub fn recheck_access(
        &mut self,
        device: &str,
        path: AccessPath,
    ) -> Result<(Effects, Result<(), Refusal>), CoordinatorError> {
        self.ensure_clean()?;
        self.cancel_device_start(device);
        let (effects, result) = self.require_policy_mut()?.recheck_access(device, path);
        if !effects.is_empty() || result.is_err() {
            self.playback_gate.invalidate();
        }
        self.sync_phase_from_policy();
        if !effects.is_empty() {
            self.forward_live_effects(effects, CleanupTarget::Blocked)?;
        }
        Ok((effects, result))
    }

    /// Obtain a catalog permit only after independently sampling the live routes.
    pub fn workspace_permit(
        &mut self,
        device: &str,
        path: AccessPath,
        approved: &super::catalog::Approved,
    ) -> Option<super::catalog::Permit> {
        if self.phase != CoordinatorPhase::Active || self.workstation()?.owner()? != device {
            return None;
        }
        self.recheck_isolation().ok()?;
        let mut permit = self
            .workstation()?
            .workspace_permit(device, path, approved)?;
        if let Some((id, access)) = &self.start_access {
            permit.bind_start(*id, access);
        }
        Some(permit)
    }

    /// Apply the local lock policy using fresh provider evidence. Missing or unreadable evidence
    /// is treated as an uncertain boundary and blocks conservatively, keeping the provider alive.
    pub fn on_local_lock(&mut self) -> Result<LockResult, CoordinatorError> {
        self.playback_gate.invalidate();
        // A pending teardown cannot consume a lock event. The latch also
        // covers the gap between a cancelled start and a new reservation.
        self.local_locked = true;
        self.clear_reservation();
        if let Some(policy) = &mut self.policy {
            policy.locked = true;
        }
        self.ensure_clean()?;
        if self.policy.is_none() {
            return Err(CoordinatorError::Policy(Refusal::NotActive));
        }
        if self.phase == CoordinatorPhase::Ended {
            return Ok(LockResult {
                outcome: LockOutcome::Ended,
                effects: Effects::default(),
            });
        }
        let session = self
            .provider_session
            .clone()
            .ok_or(CoordinatorError::NotOwned)?;
        let mut accepted_evidence = None;
        let lock = match self.provider.observe(&session) {
            Ok(evidence) => {
                let lock = self
                    .policy
                    .as_mut()
                    .expect("checked policy")
                    .on_local_lock(&evidence);
                if lock.outcome != LockOutcome::Blocked {
                    accepted_evidence = Some(evidence);
                }
                lock
            }
            Err(_) => {
                let stale = self
                    .last_evidence
                    .clone()
                    .ok_or(CoordinatorError::Provider(ProviderError::Unavailable))?;
                // The stale sample is rejected by the policy as uncertain evidence, which still
                // records the lock and blocks both directions.
                self.policy
                    .as_mut()
                    .expect("checked policy")
                    .on_local_lock(&stale)
            }
        };
        if let Some(evidence) = accepted_evidence {
            self.last_evidence = Some(evidence);
        }
        self.sync_phase_from_policy();
        if lock.outcome != LockOutcome::Continued {
            self.active_frame = None;
        }
        if !lock.effects.is_empty() {
            self.forward_live_effects(lock.effects, CleanupTarget::Blocked)?;
        }
        Ok(lock)
    }

    /// Record an observed console unlock. This never changes the Windows lock state.
    pub fn on_local_unlock(&mut self) {
        self.local_locked = false;
        if let Some(policy) = self.policy.as_mut() {
            policy.on_local_unlock();
        }
    }

    /// The provider connection was lost. Stop delivery through policy isolation loss and forward
    /// cleanup; keep the owned provider session until explicit confirmed end.
    pub fn provider_lost(&mut self) -> Result<Effects, CoordinatorError> {
        self.ensure_clean()?;
        if !matches!(
            self.phase,
            CoordinatorPhase::Active | CoordinatorPhase::Detached | CoordinatorPhase::Blocked
        ) {
            return Ok(Effects::default());
        }
        self.block_current()
    }

    /// Explicitly end the owned workstation generation. Requires confirmation, an authenticated
    /// signed-in device with a control Work grant, and the exact owned generation. Cleanup
    /// effects are forwarded before provider shutdown; failure blocks until cleanup retry succeeds.
    pub fn end(
        &mut self,
        device: &DeviceSession,
        expected_generation: u64,
        confirmation: EndConfirmation,
    ) -> Result<Effects, CoordinatorError> {
        if confirmation != EndConfirmation::EndConfirmed {
            return Err(CoordinatorError::ConfirmationRequired);
        }
        self.ensure_clean()?;
        check_device(device)?;
        self.check_live_grant()?;
        self.reap_connections()?;
        if self.provider_session.is_none() {
            return Err(CoordinatorError::NotOwned);
        }
        if self.policy.as_ref().map(Workstation::generation) != Some(expected_generation) {
            return Err(CoordinatorError::StaleGeneration);
        }

        let Some(policy) = self.policy.as_mut() else {
            return Err(CoordinatorError::NotOwned);
        };
        let Some(permissions) = policy.permissions(&device.device) else {
            return Err(CoordinatorError::Policy(Refusal::NotGranted));
        };
        if permissions.viewer.is_none()
            || !permissions.control
            || policy.owner() != Some(&device.device)
        {
            return Err(CoordinatorError::Policy(Refusal::NotPermitted));
        }
        if policy.phase() == Phase::Ended {
            return Err(CoordinatorError::NotOwned);
        }
        self.end_locally(expected_generation)
    }

    /// Trusted PC owner only. Remote requests must pass through `end`.
    /// A detached workstation has no current controller to impersonate.
    pub fn end_locally(&mut self, expected_generation: u64) -> Result<Effects, CoordinatorError> {
        self.playback_gate.invalidate();
        self.ensure_clean()?;
        let generation = self
            .provider_session
            .as_ref()
            .ok_or(CoordinatorError::NotOwned)?
            .generation;
        let policy = self.policy.as_mut().ok_or(CoordinatorError::NotOwned)?;
        if policy.generation() != expected_generation {
            return Err(CoordinatorError::StaleGeneration);
        }
        if policy.phase() == Phase::Ended {
            return Err(CoordinatorError::NotOwned);
        }
        let effects = policy.end();
        self.clear_reservation();
        self.controller = None;
        self.files = Default::default();
        self.clipboard = None;
        self.audio = audio::Routes::default();
        let released = InputLease::retire(&mut self.window_input);
        self.video.reconcile(None);
        self.media.reconcile(None);
        self.active_frame = None;
        if let Err(error) = released.and(self.provider.apply_effects(generation, effects)) {
            self.record_cleanup_failure(generation, effects, true, CleanupTarget::Ended);
            return Err(CoordinatorError::CleanupFailed(error));
        }
        match self.provider.shutdown(generation) {
            Ok(()) => {
                self.provider_session = None;
                self.last_evidence = None;
                self.phase = CoordinatorPhase::Ended;
                Ok(effects)
            }
            Err(error) => {
                self.record_cleanup_failure(
                    generation,
                    Effects::default(),
                    true,
                    CleanupTarget::Ended,
                );
                Err(CoordinatorError::CleanupFailed(error))
            }
        }
    }

    /// Retry cleanup that could not be forwarded. No live work is permitted while it is pending.
    pub fn retry_cleanup(&mut self) -> Result<(), CoordinatorError> {
        let Some(mut pending) = self.pending_cleanup.take() else {
            return Ok(());
        };
        while let Some(effect) = pending.effects.first().copied() {
            match self.provider.apply_effects(pending.generation, effect) {
                Ok(()) => {
                    pending.effects.remove(0);
                }
                Err(error) => {
                    self.pending_cleanup = Some(pending);
                    return Err(CoordinatorError::CleanupFailed(error));
                }
            }
        }
        if pending.shutdown {
            match self.provider.shutdown(pending.generation) {
                Ok(()) => pending.shutdown = false,
                Err(error) => {
                    self.pending_cleanup = Some(pending);
                    return Err(CoordinatorError::CleanupFailed(error));
                }
            }
        }
        let target = pending.target;
        self.pending_cleanup = None;
        match target {
            CleanupTarget::Idle => {
                self.provider_session = None;
                self.policy = None;
                self.last_evidence = None;
                self.active_frame = None;
                self.phase = CoordinatorPhase::Idle;
            }
            CleanupTarget::Blocked => {
                self.active_frame = None;
                self.phase = CoordinatorPhase::Blocked;
            }
            CleanupTarget::Ended => {
                self.provider_session = None;
                self.last_evidence = None;
                self.active_frame = None;
                self.phase = CoordinatorPhase::Ended;
            }
        }
        Ok(())
    }

    fn ensure_clean(&self) -> Result<(), CoordinatorError> {
        if self.pending_cleanup.is_some() {
            Err(CoordinatorError::CleanupPending)
        } else {
            Ok(())
        }
    }

    fn require_policy_mut(&mut self) -> Result<&mut Workstation, CoordinatorError> {
        self.policy
            .as_mut()
            .ok_or(CoordinatorError::Policy(Refusal::NotActive))
    }

    fn sync_phase_from_policy(&mut self) {
        self.files.reconcile(self.policy.as_ref());
        self.phase = match self.policy.as_ref().map(Workstation::phase) {
            Some(Phase::Active) => CoordinatorPhase::Active,
            Some(Phase::Detached) => CoordinatorPhase::Detached,
            Some(Phase::Blocked) => CoordinatorPhase::Blocked,
            Some(Phase::Ended) => CoordinatorPhase::Ended,
            None => self.phase,
        };
        if self.phase != CoordinatorPhase::Active {
            self.playback_gate.invalidate();
        }
        if self.phase != CoordinatorPhase::Active
            || self.policy.as_ref().and_then(Workstation::owner).is_none()
        {
            self.active_frame = None;
        }
    }

    fn block_current(&mut self) -> Result<Effects, CoordinatorError> {
        self.playback_gate.invalidate();
        self.clear_reservation();
        if self.pending_cleanup.is_some() {
            return Err(CoordinatorError::CleanupPending);
        }
        let Some(policy) = self.policy.as_mut() else {
            return Err(CoordinatorError::Policy(Refusal::NotActive));
        };
        let effects = policy.isolation_lost();
        self.sync_phase_from_policy();
        self.active_frame = None;
        if !effects.is_empty() {
            self.forward_live_effects(effects, CleanupTarget::Blocked)?;
        }
        Ok(effects)
    }

    fn forward_live_effects(
        &mut self,
        effects: Effects,
        target: CleanupTarget,
    ) -> Result<(), CoordinatorError> {
        if effects.is_empty() {
            return Ok(());
        }
        let generation = self
            .provider_session
            .as_ref()
            .map(|session| session.generation)
            .ok_or(CoordinatorError::NotOwned)?;
        self.forward_for_generation(generation, effects, target)
    }

    fn forward_for_generation(
        &mut self,
        generation: u64,
        effects: Effects,
        target: CleanupTarget,
    ) -> Result<(), CoordinatorError> {
        if effects.is_empty() {
            return Ok(());
        }
        self.playback_gate.invalidate();
        if effects.stop_media
            || effects.close_channels
            || self
                .clipboard
                .as_ref()
                .is_some_and(|active| Some(active.owner) == effects.disconnect)
        {
            self.clipboard = None;
        }
        let live = if effects.stop_media {
            None
        } else {
            self.policy.as_ref()
        };
        let released = if effects.release_input || effects.stop_media {
            InputLease::retire(&mut self.window_input)
        } else if effects.detach_peripherals
            && self
                .window_input
                .as_ref()
                .is_some_and(InputLease::pen_active)
            && self.policy.as_ref().is_none_or(|ws| {
                ws.owner()
                    .and_then(|dev| ws.permissions(dev))
                    .is_none_or(|p| !p.allows_peripheral(super::PeripheralClass::Tablet))
            })
        {
            match self
                .window_input
                .as_ref()
                .expect("checked pen_active")
                .release_pen(None)
            {
                Ok(true) => Ok(()),
                Ok(false) => InputLease::retire(&mut self.window_input),
                Err(error) => {
                    let _ = InputLease::retire(&mut self.window_input);
                    Err(error)
                }
            }
        } else {
            Ok(())
        };
        self.files.reconcile(self.policy.as_ref());
        self.audio.reconcile(live);
        self.video.reconcile(live);
        self.media.reconcile(live);
        if let Some(pending) = self.pending_cleanup.as_mut() {
            pending.effects.push(effects);
            return Err(CoordinatorError::CleanupPending);
        }
        match released.and(self.provider.apply_effects(generation, effects)) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.record_cleanup_failure(generation, effects, false, target);
                Err(CoordinatorError::CleanupFailed(error))
            }
        }
    }

    fn record_cleanup_failure(
        &mut self,
        generation: u64,
        effects: Effects,
        shutdown: bool,
        target: CleanupTarget,
    ) {
        self.playback_gate.invalidate();
        self.controller = None;
        self.files = Default::default();
        self.clipboard = None;
        self.audio = audio::Routes::default();
        self.window_input = None;
        self.video.reconcile(None);
        self.media.reconcile(None);
        let mut pending_effects = Vec::new();
        if !effects.is_empty() {
            pending_effects.push(effects);
        }
        if let Some(policy) = self.policy.as_mut() {
            let isolation = policy.isolation_lost();
            if !isolation.is_empty() && isolation != effects {
                pending_effects.push(isolation);
            }
        }
        self.active_frame = None;
        self.phase = CoordinatorPhase::Blocked;
        self.clear_reservation();
        if let Some(pending) = self.pending_cleanup.as_mut() {
            pending.effects.extend(pending_effects);
            pending.shutdown |= shutdown;
            if target == CleanupTarget::Ended {
                pending.target = CleanupTarget::Ended;
            }
        } else {
            self.pending_cleanup = Some(PendingCleanup {
                generation,
                effects: pending_effects,
                shutdown,
                target,
            });
        }
    }

    fn unwind_start(&mut self, generation: u64, error: CoordinatorError) -> CoordinatorError {
        self.policy = None;
        self.provider_session = None;
        self.last_evidence = None;
        self.active_frame = None;
        let all = Effects::all();
        if let Err(cleanup_error) = self.provider.apply_effects(generation, all) {
            self.pending_cleanup = Some(PendingCleanup {
                generation,
                effects: vec![all],
                shutdown: true,
                target: CleanupTarget::Idle,
            });
            self.phase = CoordinatorPhase::Blocked;
            return CoordinatorError::CleanupFailed(cleanup_error);
        }
        match self.provider.shutdown(generation) {
            Ok(()) => {
                self.phase = CoordinatorPhase::Idle;
                error
            }
            Err(cleanup_error) => {
                self.pending_cleanup = Some(PendingCleanup {
                    generation,
                    effects: Vec::new(),
                    shutdown: true,
                    target: CleanupTarget::Idle,
                });
                self.phase = CoordinatorPhase::Blocked;
                CoordinatorError::CleanupFailed(cleanup_error)
            }
        }
    }
}

fn check_device(device: &DeviceSession) -> Result<(), CoordinatorError> {
    if !device.authenticated || device.device.trim().is_empty() {
        return Err(CoordinatorError::NotAuthenticated);
    }
    if !device.signed_in {
        return Err(CoordinatorError::NotSignedIn);
    }
    Ok(())
}

fn check_work_grant(
    permissions: Option<&Permissions>,
    role: Role,
    path: AccessPath,
    presentation: PresentationId,
) -> Result<(), CoordinatorError> {
    let permissions = permissions.ok_or(CoordinatorError::Policy(Refusal::NotGranted))?;
    if path == AccessPath::Wan && !permissions.wan {
        return Err(CoordinatorError::Policy(Refusal::WanNotGranted));
    }
    let allowed = match role {
        Role::Viewer => permissions.can_view(presentation),
        Role::Control => permissions.can_control(presentation),
    };
    if !allowed {
        return Err(CoordinatorError::Policy(Refusal::NotPermitted));
    }
    Ok(())
}

fn validate_frame(
    frame: &ProviderFrame,
    session: &ProviderSession,
    presentation: PresentationId,
) -> Result<(), CoordinatorError> {
    if frame.sequence == 0 {
        return Err(CoordinatorError::InvalidFirstFrame);
    }
    if frame.identity != session.identity {
        return Err(CoordinatorError::InvalidProviderIdentity);
    }
    if frame.presentation != presentation {
        return Err(CoordinatorError::InvalidFirstFrame);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    mod consent;
    mod emergency;
    mod handoff;
    use super::*;
    use crate::workstation::PresentationId;
    use consent::allow;
    use uuid::Uuid;

    #[test]
    fn presentation_joins_wait_for_new_pixels_and_a_keyframe_after_private_prompts() {
        let mut host = Coordinator::new(FakeProvider::new());
        let owner = host
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap()
            .attachment;
        let mut source = Surface::open(&mut host, &owner, presentation()).unwrap();
        let mut control = source.subscribe(&mut host, &owner).unwrap();
        let pending = source.begin(false).unwrap();
        host.grant("guest", viewer_grant(presentation())).unwrap();
        let guest = host.admit(attach_request(Role::Viewer, "guest")).unwrap();
        assert!(Surface::open(&mut host, &guest, presentation()).is_err());
        assert!(Surface::open(&mut host, &owner, PresentationId::new()).is_err());
        let mut viewer = source.subscribe(&mut host, &guest).unwrap();
        let early = pending.finish(10, true);
        let never = |_: &Attachment, _: u64, _: &i32| -> bool { panic!("picture escaped") };
        assert!(viewer.deliver(&mut host, &early, never).is_err());
        assert!(
            control
                .deliver(&mut host, &early, |device, sequence, bytes| device
                    == &owner
                    && sequence == 1
                    && *bytes == 10)
                .unwrap()
        );
        let delta = source.begin(false).unwrap().finish(11, false);
        assert!(!viewer.deliver(&mut host, &delta, never).unwrap());
        assert!(viewer.needs_keyframe());
        assert!(control.deliver(&mut host, &delta, |_, _, _| true).unwrap());
        let key = source.begin(false).unwrap().finish(12, true);
        assert!(
            viewer
                .deliver(&mut host, &key, |device, _, _| device == &guest)
                .unwrap()
        );
        assert!(!viewer.needs_keyframe());
        let private = source.begin(true).unwrap().finish(13, true);
        assert_eq!(
            viewer.deliver(&mut host, &private, never),
            Err(CoordinatorError::Policy(Refusal::SecurePromptHidden))
        );
        assert!(
            control
                .deliver(&mut host, &private, |_, _, _| true)
                .unwrap()
        );
        assert!(viewer.needs_keyframe());
        let predicted = source.begin(false).unwrap().finish(14, false);
        assert!(!viewer.deliver(&mut host, &predicted, never).unwrap());
        let safe = source.begin(false).unwrap().finish(15, true);
        assert!(viewer.deliver(&mut host, &safe, |_, _, _| true).unwrap());
        assert!(control.deliver(&mut host, &safe, |_, _, _| true).unwrap());
        assert!(viewer.deliver(&mut host, &safe, never).is_err());
        assert!(viewer.deliver(&mut host, &key, never).is_err());
        let in_flight = source.begin(false).unwrap().finish(16, false);
        host.revoke("guest").unwrap();
        assert!(viewer.deliver(&mut host, &in_flight, never).is_err());
        assert!(
            control
                .deliver(&mut host, &in_flight, |_, _, _| true)
                .unwrap()
        );
    }

    #[test]
    fn only_an_existing_shared_view_survives_the_controller_leaving() {
        for revoke in [true, false] {
            let mut host = Coordinator::new(FakeProvider::new());
            let owner = host
                .start(start_request(LockPolicy::DisconnectOnLock))
                .unwrap()
                .attachment;
            let mut source = Surface::open(&mut host, &owner, presentation()).unwrap();
            let mut sender = source.subscribe(&mut host, &owner).unwrap();
            host.grant("guest", viewer_grant(presentation())).unwrap();
            let guest = host.admit(attach_request(Role::Viewer, "guest")).unwrap();
            let mut viewer = source.subscribe(&mut host, &guest).unwrap();
            let effects = if revoke {
                host.revoke(&owner.device).unwrap()
            } else {
                host.disconnect(&owner.device).unwrap()
            };
            assert!(effects.release_input && !effects.stop_media);
            assert!(host.disconnect(&owner.device).unwrap().is_empty());
            assert!(host.workstation().unwrap().owner().is_none());
            assert!(source.subscribe(&mut host, &guest).is_err());
            let frame = source.begin(false).unwrap().finish(9, true);
            assert!(
                sender
                    .deliver(&mut host, &frame, |_, _, _| panic!("former owner"))
                    .is_err()
            );
            assert!(
                viewer
                    .deliver(&mut host, &frame, |d, _, _| *d == guest)
                    .unwrap()
            );
            let late = source.begin(false).unwrap().finish(10, true);
            let stop = host.revoke(&guest.device).unwrap();
            assert!(stop.stop_media && stop.clear_frames);
            host.grant(&guest.device, viewer_grant(presentation()))
                .unwrap();
            assert!(
                viewer
                    .deliver(&mut host, &late, |_, _, _| panic!("revoked view"))
                    .is_err()
            );
        }
    }

    #[test]
    fn viewer_cannot_follow_a_publisher_across_handoff_or_readmission() {
        for handoff in [true, false] {
            let mut host = Coordinator::new(FakeProvider::new());
            let owner = host
                .start(start_request(LockPolicy::DisconnectOnLock))
                .unwrap()
                .attachment;
            let mut source = Surface::open(&mut host, &owner, presentation()).unwrap();
            host.grant("guest", viewer_grant(presentation())).unwrap();
            let guest = host.admit(attach_request(Role::Viewer, "guest")).unwrap();
            let mut viewer = source.subscribe(&mut host, &guest).unwrap();
            let pending = source.begin(false).unwrap();
            let next = if handoff {
                host.grant("phone", control_grant(presentation())).unwrap();
                host.handoff_control(&owner, attach_request(Role::Control, "phone"))
                    .unwrap()
                    .attachment
            } else {
                host.disconnect(&owner.device).unwrap();
                host.admit(attach_request(Role::Control, &owner.device))
                    .unwrap()
            };
            host.workstation()
                .unwrap()
                .validate_attachment(&guest)
                .unwrap();
            let late = pending.finish(7, true);
            assert!(
                viewer
                    .deliver(&mut host, &late, |_, _, _| panic!("old picture"))
                    .is_err()
            );
            assert!(source.subscribe(&mut host, &guest).is_err());
            let mut new = Surface::open(&mut host, &next, presentation()).unwrap();
            let mut fresh = new.subscribe(&mut host, &guest).unwrap();
            let current = new.begin(false).unwrap().finish(8, true);
            assert!(
                fresh
                    .deliver(&mut host, &current, |_, _, n| *n == 8)
                    .unwrap()
            );
        }
    }

    #[test]
    fn presentation_rejects_replaced_sources_gaps_failed_enqueue_and_worker_loss() {
        let mut host = Coordinator::new(FakeProvider::new());
        let owner = host
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap()
            .attachment;
        let mut a = Surface::open(&mut host, &owner, presentation()).unwrap();
        let mut b = Surface::open(&mut host, &owner, presentation()).unwrap();
        let mut first = a.subscribe(&mut host, &owner).unwrap();
        let mut second = b.subscribe(&mut host, &owner).unwrap();
        let never = |_: &Attachment, _: u64, _: &u8| -> bool { panic!("picture escaped") };
        let key = a.begin(false).unwrap().finish(1, true);
        assert!(second.deliver(&mut host, &key, never).is_err());
        assert!(first.deliver(&mut host, &key, |_, _, _| true).unwrap());
        let delayed = a.begin(false).unwrap().finish(2, false);
        let advance = a.begin(false).unwrap().finish(3, false);
        assert!(!first.deliver(&mut host, &advance, never).unwrap());
        assert!(first.deliver(&mut host, &delayed, never).is_err());
        let failed = a.begin(false).unwrap().finish(4, true);
        assert!(!first.deliver(&mut host, &failed, |_, _, _| false).unwrap());
        assert!(first.needs_keyframe());
        let stale = a.begin(false).unwrap().finish(5, true);
        a.retire();
        assert!(a.begin(false).is_err());
        assert!(first.deliver(&mut host, &stale, never).is_err());
        let valid = b.begin(false).unwrap().finish(6, true);
        assert!(second.deliver(&mut host, &valid, |_, _, _| true).unwrap());
        let interrupted = b.begin(false).unwrap().finish(7, false);
        host.provider.push_observe(Err(ProviderError::Unavailable));
        assert!(second.deliver(&mut host, &interrupted, never).is_err());
        assert_eq!(host.phase(), CoordinatorPhase::Blocked);
        assert!(host.published_frame().is_none());
    }

    fn presentation() -> PresentationId {
        PresentationId(Uuid::from_u128(1))
    }

    fn identity() -> SessionIdentity {
        SessionIdentity {
            provider: "test-provider".into(),
            session_id: 2,
            account: "S-1-5-21-1000".into(),
            logon_id: 77,
            desktop: "WinSta0\\Default".into(),
            worker_pid: 4242,
            worker_created: 99,
        }
    }

    use crate::workstation::test_provider::{FakeProvider, evidence_for};

    fn base_evidence(sample: u64) -> IsolationEvidence {
        evidence_for(identity(), sample)
    }

    fn control_grant(presentation: PresentationId) -> Permissions {
        Permissions {
            viewer: Some(presentation),
            control: true,
            ..Permissions::default()
        }
    }

    fn viewer_grant(presentation: PresentationId) -> Permissions {
        Permissions {
            viewer: Some(presentation),
            ..Permissions::default()
        }
    }

    fn signed_in(device: &str) -> DeviceSession {
        DeviceSession::new(device, true, true)
    }

    fn start_request(lock_policy: LockPolicy) -> StartRequest {
        let presentation = presentation();
        StartRequest {
            device: signed_in("laptop"),
            role: Role::Control,
            path: AccessPath::Lan,
            presentation,
            grant: control_grant(presentation),
            lock_policy,
        }
    }

    fn attach_request(role: Role, device: &str) -> AttachRequest {
        AttachRequest {
            device: signed_in(device),
            role,
            path: AccessPath::Lan,
            presentation: presentation(),
        }
    }

    struct Paired {
        _root: tempfile::TempDir,
        access: crate::workstation::access::AccessStore,
        client: crate::state::Client,
    }

    impl Paired {
        fn new(approval: bool) -> Self {
            let root = tempfile::tempdir().unwrap();
            let device = Self {
                access: crate::workstation::access::AccessStore::new(root.path()),
                _root: root,
                client: crate::state::Client {
                    uuid: "laptop".into(),
                    name: "Office".into(),
                    enabled: true,
                    perm: crate::native::VIEW,
                    cert: crate::test_cert(2),
                    extra: Default::default(),
                },
            };
            device.save(approval);
            device
        }

        fn save(&self, approval: bool) {
            use crate::workstation::access::{Grant, Update};
            let clients = std::slice::from_ref(&self.client);
            let snapshot = self.access.snapshot(clients).unwrap();
            self.access
                .update(
                    clients,
                    Update::Grant {
                        expected_revision: snapshot.revision,
                        id: snapshot.devices[0].id.clone(),
                        grant: Grant {
                            control: true,
                            require_approval: approval,
                            ..Grant::view_only()
                        },
                    },
                )
                .unwrap();
        }

        fn access(&self) -> ControllerAccess {
            self.access
                .control_evidence(
                    std::slice::from_ref(&self.client),
                    &self.client,
                    AccessPath::Lan,
                )
                .unwrap()
        }

        fn reserve(&self, host: &mut Coordinator<FakeProvider>) -> StartAttempt {
            host.begin_paired_start(
                signed_in("laptop"),
                self.access(),
                presentation(),
                LockPolicy::DisconnectOnLock,
            )
            .unwrap()
        }
    }

    #[test]
    fn browser_grant_watch_survives_socket_loss_but_never_a_same_value_replacement() {
        let device = Paired::new(false);
        let mut host = Coordinator::new(FakeProvider::new());
        let request = device.reserve(&mut host);
        let owner = host
            .complete_paired_start(request, None, || {
                Some((signed_in("laptop"), device.access()))
            })
            .unwrap()
            .attachment;
        let access = device.access();
        let current = host.watch_controller_grant(&owner, &access).unwrap();
        assert!(current());
        let other = Paired::new(false);
        assert!(
            host.watch_controller_grant(&owner, &other.access())
                .is_none()
        );
        host.disconnect("laptop").unwrap();
        assert!(current());
        assert!(host.watch_controller_grant(&owner, &access).is_none());
        device.save(false);
        assert!(!current());
        assert!(device.access().current());
        assert!(!current());
    }

    #[test]
    fn saved_regrant_retires_queued_input_before_provider_teardown_takes_the_lock() {
        use crate::workstation::access::Update;
        let device = Paired::new(false);
        let mut host = Coordinator::new(FakeProvider::new());
        let pending = device.reserve(&mut host);
        let live = host
            .complete_paired_start(pending, None, || {
                Some((signed_in("laptop"), device.access()))
            })
            .unwrap();
        let first = host.queue(&live.attachment, ActionKind::Input).unwrap();
        let clients = std::slice::from_ref(&device.client);
        let snapshot = device.access.snapshot(clients).unwrap();
        device
            .access
            .update(
                clients,
                Update::Profile {
                    expected_revision: snapshot.revision,
                    profile: snapshot.profile,
                },
            )
            .unwrap();
        // Editing the resource profile did not invalidate this attachment.
        assert_eq!(host.dispatch(first), Ok(ActionKind::Input));
        let pending = host.queue(&live.attachment, ActionKind::Input).unwrap();
        let cached = device.access();
        device.save(false);
        assert!(!cached.current());
        assert!(host.published_frame().is_none());
        assert_eq!(
            host.dispatch(pending),
            Err(CoordinatorError::Policy(Refusal::NotGranted))
        );
        assert!(host.workstation().unwrap().permissions("laptop").is_none());
        assert!(host.provider().applied.last().unwrap().1.release_input);
        assert_eq!(host.phase(), CoordinatorPhase::Detached);
        let resume = host
            .begin_paired_resume(signed_in("laptop"), device.access(), presentation())
            .unwrap();
        let fresh = host
            .complete_paired_start(resume, None, || {
                Some((signed_in("laptop"), device.access()))
            })
            .unwrap();
        assert_ne!(fresh.attachment.id, live.attachment.id);
        assert!(host.queue(&live.attachment, ActionKind::Input).is_err());
        assert!(host.queue(&fresh.attachment, ActionKind::Input).is_ok());
    }

    #[test]
    fn local_approval_is_required_once_for_the_exact_device_and_start() {
        let device = Paired::new(true);
        let mut host = Coordinator::new(FakeProvider::new());
        let current = || Some((signed_in("laptop"), device.access()));
        let first = device.reserve(&mut host);
        let prompt = host.local_prompt(first).unwrap();
        assert_eq!(prompt.device_name, "Office");
        assert!(!prompt.grant.terminal);
        let old = allow(&mut host, first);
        assert_eq!(
            host.complete_start(first),
            Err(CoordinatorError::ConfirmationRequired)
        );
        assert_eq!(
            host.complete_paired_start(first, None, current),
            Err(CoordinatorError::ConfirmationRequired)
        );
        let next = device.reserve(&mut host);
        assert_eq!(
            host.complete_paired_start(next, Some(old), current),
            Err(CoordinatorError::ConfirmationRequired)
        );
        assert!(host.provider.initialize_calls.is_empty());
        let pending = device.reserve(&mut host);
        let answer = allow(&mut host, pending);
        let live = host
            .complete_paired_start(pending, Some(answer), current)
            .unwrap();
        assert!(host.queue(&live.attachment, ActionKind::Terminal).is_err());
        assert_eq!(host.phase(), CoordinatorPhase::Active);
        assert!(host.complete_paired_start(pending, None, current).is_err());
        let shared = std::sync::Arc::new(std::sync::Mutex::new(host));
        let endpoint = crate::workstation::catalog::Endpoint::for_provider(
            device._root.path(),
            shared.clone(),
            || Some(Default::default()),
        );
        assert!(endpoint.offered(device.access()));
        device
            .access
            .update(
                std::slice::from_ref(&device.client),
                crate::workstation::access::Update::Profile {
                    expected_revision: 1,
                    profile: crate::workstation::access::Profile::ProtectLocalGaming,
                },
            )
            .unwrap();
        assert!(
            endpoint.offered(device.access()),
            "a profile change is not a new grant"
        );
        device.save(true);
        assert!(!endpoint.offered(device.access()));
        let mut host = shared.lock().unwrap();
        host.detach().unwrap();
        assert_eq!(
            host.resume(attach_request(Role::Control, "laptop")),
            Err(CoordinatorError::ConfirmationRequired)
        );
    }

    #[test]
    fn resume_requires_fresh_approval_and_never_restarts_the_worker() {
        let device = Paired::new(true);
        let mut host = Coordinator::new(FakeProvider::new());
        let current = || Some((signed_in("laptop"), device.access()));
        let first = device.reserve(&mut host);
        let stale = allow(&mut host, first);
        host.cancel_start(first).unwrap();
        let first = device.reserve(&mut host);
        let answer = allow(&mut host, first);
        let old = host
            .complete_paired_start(first, Some(answer), current)
            .unwrap();
        host.detach().unwrap();
        let resume = |host: &mut Coordinator<FakeProvider>| {
            host.begin_paired_resume(signed_in("laptop"), device.access(), presentation())
                .unwrap()
        };
        let pending = resume(&mut host);
        assert!(host.local_prompt(pending).unwrap().resuming);
        assert_eq!(
            host.complete_paired_start(pending, Some(stale), current),
            Err(CoordinatorError::ConfirmationRequired)
        );
        assert_eq!(host.phase(), CoordinatorPhase::Detached);
        let pending = resume(&mut host);
        let answer = allow(&mut host, pending);
        let live = host
            .complete_paired_start(pending, Some(answer), current)
            .unwrap();
        assert!(host.queue(&old.attachment, ActionKind::Input).is_err());
        assert!(host.queue(&live.attachment, ActionKind::Input).is_ok());
        assert_eq!(host.provider.initialize_calls.len(), 1);
        assert!(live.frame.sequence > old.frame.sequence);
        host.detach().unwrap();
        let pending = resume(&mut host);
        let answer = allow(&mut host, pending);
        let mut first_check = true;
        assert_eq!(
            host.complete_paired_start(pending, Some(answer), || {
                if std::mem::take(&mut first_check) {
                    current()
                } else {
                    None
                }
            }),
            Err(CoordinatorError::NotAuthenticated)
        );
        assert_eq!(host.phase(), CoordinatorPhase::Detached);
        assert!(host.published_frame().is_none());
        assert!(host.workstation().unwrap().permissions("laptop").is_none());
        assert!(host.provider.shutdown_attempts.is_empty());
    }

    #[test]
    fn paired_start_cannot_cross_coordinators_or_survive_timeout_lock_or_sign_out() {
        let device = Paired::new(true);
        let mut host = Coordinator::new(FakeProvider::new());
        let mut other = Coordinator::new(FakeProvider::new());
        let attempt = device.reserve(&mut host);
        let wrong = device.reserve(&mut other);
        assert_eq!(attempt.generation(), wrong.generation());
        assert_eq!(
            host.complete_paired_start(wrong, None, || None),
            Err(CoordinatorError::StaleAttempt)
        );
        host.starting.as_mut().unwrap().paired.as_mut().unwrap().1 = Instant::now();
        assert!(host.local_prompt(attempt).is_none());
        assert!(host.expire_start());
        let locked = device.reserve(&mut host);
        let answer = allow(&mut host, locked);
        let _ = host.on_local_lock();
        assert!(
            host.complete_paired_start(locked, Some(answer), || None)
                .is_err()
        );
        host.on_local_unlock();
        let last = device.reserve(&mut host);
        let answer = allow(&mut host, last);
        assert_eq!(
            host.complete_paired_start(last, Some(answer), || Some((
                DeviceSession::new("laptop", true, false),
                device.access()
            ))),
            Err(CoordinatorError::NotAuthenticated)
        );
        assert!(host.provider.initialize_calls.is_empty());
    }

    #[test]
    fn changed_grant_during_first_frame_unwinds_before_publication() {
        let device = Paired::new(false);
        let mut host = Coordinator::new(FakeProvider::new());
        let attempt = device.reserve(&mut host);
        assert!(host.local_prompt(attempt).is_none());
        let mut samples = 0;
        let result = host.complete_paired_start(attempt, None, || {
            samples += 1;
            if samples == 3 {
                device.save(true);
                device.save(false);
            }
            Some((signed_in("laptop"), device.access()))
        });
        assert_eq!(result, Err(CoordinatorError::NotAuthenticated));
        assert_eq!(host.provider.frame_calls.len(), 1);
        assert_eq!(host.provider.shutdown_successes, [attempt.generation()]);
        assert!(host.published_frame().is_none());
        assert_eq!(host.phase(), CoordinatorPhase::Idle);
    }

    #[test]
    fn start_requires_auth_sign_in_explicit_work_grant_and_one_reserved_attempt() {
        let mut coordinator = Coordinator::new(FakeProvider::new());
        let mut request = start_request(LockPolicy::DisconnectOnLock);

        request.device.authenticated = false;
        assert_eq!(
            coordinator.begin_start(request.clone()),
            Err(CoordinatorError::NotAuthenticated)
        );
        request.device.authenticated = true;
        request.device.signed_in = false;
        assert_eq!(
            coordinator.begin_start(request.clone()),
            Err(CoordinatorError::NotSignedIn)
        );
        request.device.signed_in = true;
        request.grant = Permissions::default();
        assert_eq!(
            coordinator.begin_start(request.clone()),
            Err(CoordinatorError::Policy(Refusal::NotPermitted))
        );
        request.grant = control_grant(request.presentation);
        request.path = AccessPath::Wan;
        assert_eq!(
            coordinator.begin_start(request.clone()),
            Err(CoordinatorError::Policy(Refusal::WanNotGranted))
        );
        assert!(coordinator.provider().initialize_calls.is_empty());
        assert_eq!(coordinator.phase(), CoordinatorPhase::Idle);

        request.path = AccessPath::Lan;
        let first = coordinator.begin_start(request.clone()).unwrap();
        assert_eq!(first.generation(), 1);
        assert_eq!(coordinator.phase(), CoordinatorPhase::Starting);
        assert_eq!(
            coordinator.begin_start(request.clone()),
            Err(CoordinatorError::Busy)
        );
        assert_eq!(
            coordinator.complete_start(StartAttempt {
                generation: 99,
                ..first
            }),
            Err(CoordinatorError::StaleAttempt)
        );
        assert_eq!(
            coordinator.cancel_start(StartAttempt {
                generation: 99,
                ..first
            }),
            Err(CoordinatorError::StaleAttempt)
        );
        coordinator.cancel_start(first).unwrap();
        assert_eq!(coordinator.phase(), CoordinatorPhase::Idle);

        let second = coordinator.begin_start(request).unwrap();
        assert_eq!(second.generation(), 2);
        assert!(coordinator.provider().initialize_calls.is_empty());
        coordinator.cancel_start(second).unwrap();
    }

    #[test]
    fn start_publishes_only_after_verified_identity_isolation_and_first_frame() {
        let presentation = presentation();

        let mut changed_identity = FakeProvider::new();
        let mut other = identity();
        other.worker_pid += 1;
        changed_identity.push_observe(Ok(evidence_for(other, 1)));
        let mut coordinator = Coordinator::new(changed_identity);
        assert_eq!(
            coordinator.start(start_request(LockPolicy::DisconnectOnLock)),
            Err(CoordinatorError::InvalidProviderIdentity)
        );
        assert_eq!(coordinator.phase(), CoordinatorPhase::Idle);
        assert!(coordinator.policy.is_none());
        assert_eq!(coordinator.provider().applied, vec![(1, Effects::all())]);
        assert_eq!(coordinator.provider().shutdown_successes, vec![1]);

        let mut bad_isolation = FakeProvider::new();
        let mut invalid = base_evidence(1);
        invalid.media.audio_bound = false;
        bad_isolation.push_observe(Ok(invalid));
        let mut coordinator = Coordinator::new(bad_isolation);
        assert_eq!(
            coordinator.start(start_request(LockPolicy::DisconnectOnLock)),
            Err(CoordinatorError::Isolation(
                IsolationLoss::MediaBoundaryUnverified
            ))
        );
        assert_eq!(coordinator.phase(), CoordinatorPhase::Idle);
        assert_eq!(coordinator.provider().applied, vec![(1, Effects::all())]);
        assert_eq!(coordinator.provider().shutdown_successes, vec![1]);

        let mut missing_frame = FakeProvider::new();
        missing_frame.push_frame(Err(ProviderError::failed("no frame")));
        let mut coordinator = Coordinator::new(missing_frame);
        assert_eq!(
            coordinator.start(start_request(LockPolicy::DisconnectOnLock)),
            Err(CoordinatorError::Provider(ProviderError::failed(
                "no frame"
            )))
        );
        assert_eq!(coordinator.phase(), CoordinatorPhase::Idle);
        assert_eq!(coordinator.provider().applied, vec![(1, Effects::all())]);
        assert_eq!(coordinator.provider().shutdown_successes, vec![1]);

        let mut bad_frame = FakeProvider::new();
        bad_frame.push_frame(Ok(ProviderFrame {
            identity: identity(),
            presentation,
            sequence: 0,
        }));
        let mut coordinator = Coordinator::new(bad_frame);
        assert_eq!(
            coordinator.start(start_request(LockPolicy::DisconnectOnLock)),
            Err(CoordinatorError::InvalidFirstFrame)
        );
        assert_eq!(coordinator.phase(), CoordinatorPhase::Idle);
        assert_eq!(coordinator.provider().applied, vec![(1, Effects::all())]);
        assert!(coordinator.published_frame().is_none());

        let mut coordinator = Coordinator::new(FakeProvider::new());
        let live = coordinator
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap();
        assert_eq!(coordinator.phase(), CoordinatorPhase::Active);
        assert_eq!(live.attachment.role, Role::Control);
        assert_eq!(live.attachment.device, "laptop");
        assert_eq!(live.frame.presentation, presentation);
        assert_eq!(live.frame.sequence, 1);
        assert_eq!(coordinator.published_frame(), Some(&live.frame));
        assert_eq!(coordinator.workstation().unwrap().owner(), Some("laptop"));
        assert!(coordinator.provider().applied.is_empty());
        assert!(coordinator.provider().shutdown_attempts.is_empty());
        assert_eq!(coordinator.provider().initialize_calls.len(), 1);
        assert_eq!(coordinator.provider().initialize_calls[0].generation, 1);
    }

    #[test]
    fn partial_start_failure_cleans_up_and_stays_blocked_until_cleanup_retry_succeeds() {
        let mut provider = FakeProvider::new();
        provider.init_error = Some(ProviderError::Unavailable);
        provider.fail_effects = 1;
        let mut coordinator = Coordinator::new(provider);
        let request = start_request(LockPolicy::DisconnectOnLock);
        assert_eq!(
            coordinator.start(request.clone()),
            Err(CoordinatorError::CleanupFailed(ProviderError::failed(
                "apply effects"
            )))
        );
        assert_eq!(coordinator.phase(), CoordinatorPhase::Blocked);
        assert!(coordinator.has_pending_cleanup());
        assert_eq!(coordinator.provider().initialize_calls.len(), 1);
        assert!(coordinator.provider().applied.is_empty());
        assert!(coordinator.provider().shutdown_attempts.is_empty());
        assert_eq!(
            coordinator.begin_start(request.clone()),
            Err(CoordinatorError::CleanupPending)
        );

        assert_eq!(
            coordinator.invalidate_access(Some("laptop")),
            Err(CoordinatorError::CleanupPending)
        );
        coordinator.retry_cleanup().unwrap();
        assert!(!coordinator.has_pending_cleanup());
        assert_eq!(coordinator.phase(), CoordinatorPhase::Idle);
        assert_eq!(coordinator.provider().applied, vec![(1, Effects::all())]);
        assert_eq!(coordinator.provider().shutdown_successes, vec![1]);

        coordinator.provider_mut().init_error = None;
        let live = coordinator.start(request).unwrap();
        assert_eq!(live.attachment.generation, 2);
        assert_eq!(
            coordinator
                .provider()
                .initialize_calls
                .last()
                .unwrap()
                .generation,
            2
        );
        assert_eq!(coordinator.phase(), CoordinatorPhase::Active);
    }

    #[test]
    fn route_changes_while_waiting_for_a_frame_prevent_publication() {
        let start = || start_request(LockPolicy::DisconnectOnLock);
        let mut c = Coordinator::new(FakeProvider::new());
        c.provider.push_observe(Ok(base_evidence(1)));
        let mut changed = base_evidence(2);
        changed.media.audio_lease += 1;
        c.provider.push_observe(Ok(changed));
        assert_eq!(
            c.start(start()),
            Err(CoordinatorError::Isolation(IsolationLoss::RouteChanged))
        );
        assert!(c.published_frame().is_none());
        assert_eq!(c.phase(), CoordinatorPhase::Idle);
        let mut c = Coordinator::new(FakeProvider::new());
        c.start(start()).unwrap();
        c.detach().unwrap();
        c.provider.push_observe(Ok(base_evidence(3)));
        let mut changed = base_evidence(4);
        changed.input.desktop_lease += 1;
        c.provider.push_observe(Ok(changed));
        assert_eq!(
            c.resume(attach_request(Role::Control, "laptop")),
            Err(CoordinatorError::Isolation(IsolationLoss::RouteChanged))
        );
        assert!(c.published_frame().is_none());
        assert_eq!(c.phase(), CoordinatorPhase::Blocked);
    }

    #[test]
    fn start_observe_error_unwinds_provider_cleanup() {
        let mut provider = FakeProvider::new();
        provider.push_observe(Err(ProviderError::failed("worker lost")));
        let mut coordinator = Coordinator::new(provider);
        assert_eq!(
            coordinator.start(start_request(LockPolicy::DisconnectOnLock)),
            Err(CoordinatorError::Provider(ProviderError::failed(
                "worker lost"
            )))
        );
        assert_eq!(coordinator.phase(), CoordinatorPhase::Idle);
        assert!(coordinator.policy.is_none());
        assert_eq!(coordinator.provider().applied, vec![(1, Effects::all())]);
        assert_eq!(coordinator.provider().shutdown_successes, vec![1]);
    }

    #[test]
    fn detach_keeps_provider_alive_and_resume_revalidates_routes_and_first_frame() {
        let mut coordinator = Coordinator::new(FakeProvider::new());
        let started = coordinator
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap();

        let effects = coordinator.detach().unwrap();
        assert_eq!(effects, Effects::all());
        assert_eq!(coordinator.phase(), CoordinatorPhase::Detached);
        assert!(coordinator.published_frame().is_none());
        assert_eq!(coordinator.provider().applied.len(), 1);
        assert_eq!(coordinator.provider().initialize_calls.len(), 1);
        assert!(coordinator.provider().shutdown_attempts.is_empty());
        assert!(
            coordinator
                .workstation()
                .unwrap()
                .validate_attachment(&started.attachment)
                .is_err()
        );

        let mut unauthorized = attach_request(Role::Control, "laptop");
        unauthorized.device.authenticated = false;
        assert_eq!(
            coordinator.resume(unauthorized),
            Err(CoordinatorError::NotAuthenticated)
        );
        assert_eq!(coordinator.provider().observe_calls.len(), 2);

        let mut changed = base_evidence(3);
        changed.media.audio_lease += 1;
        coordinator.provider_mut().push_observe(Ok(changed));
        assert_eq!(
            coordinator.resume(attach_request(Role::Control, "laptop")),
            Err(CoordinatorError::Policy(Refusal::IsolationLost))
        );
        assert_eq!(coordinator.phase(), CoordinatorPhase::Blocked);
        assert_eq!(coordinator.workstation().unwrap().phase(), Phase::Blocked);
        assert_eq!(
            coordinator.provider().applied.last(),
            Some(&(1, Effects::all()))
        );
        assert!(coordinator.provider().shutdown_attempts.is_empty());

        let recovered = coordinator
            .recover(attach_request(Role::Control, "laptop"))
            .unwrap();
        assert_eq!(coordinator.phase(), CoordinatorPhase::Active);
        assert_ne!(recovered.attachment.id, started.attachment.id);
        assert_eq!(coordinator.provider().initialize_calls.len(), 1);
        assert!(coordinator.provider().shutdown_attempts.is_empty());

        coordinator.detach().unwrap();
        let resumed = coordinator
            .resume(attach_request(Role::Control, "laptop"))
            .unwrap();
        assert_eq!(coordinator.phase(), CoordinatorPhase::Active);
        assert_eq!(
            resumed.attachment.generation,
            coordinator.workstation().unwrap().generation()
        );
        assert!(coordinator.published_frame().is_some());
        assert_eq!(coordinator.provider().initialize_calls.len(), 1);
        assert_eq!(coordinator.provider().frame_calls.len(), 3);
        assert!(coordinator.provider().shutdown_attempts.is_empty());
    }

    #[test]
    fn local_lock_uses_provider_evidence_and_forwards_effects_without_ending_provider() {
        let mut coordinator = Coordinator::new(FakeProvider::new());
        coordinator
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap();
        coordinator
            .grant("phone", viewer_grant(presentation()))
            .unwrap();
        coordinator
            .admit(attach_request(Role::Viewer, "phone"))
            .unwrap();
        let lock = coordinator.on_local_lock().unwrap();
        assert_eq!(lock.outcome, LockOutcome::Detached);
        assert_eq!(lock.effects, Effects::all());
        assert_eq!(coordinator.phase(), CoordinatorPhase::Detached);
        assert_eq!(
            coordinator.provider().applied.last(),
            Some(&(1, Effects::all()))
        );
        assert!(coordinator.provider().shutdown_attempts.is_empty());

        let mut continued = Coordinator::new(FakeProvider::new());
        continued
            .start(start_request(LockPolicy::ContinueIfVerified))
            .unwrap();
        let lock = continued.on_local_lock().unwrap();
        assert_eq!(lock.outcome, LockOutcome::Continued);
        assert!(lock.effects.is_empty());
        assert_eq!(continued.phase(), CoordinatorPhase::Active);
        assert_eq!(continued.workstation().unwrap().owner(), Some("laptop"));
        assert!(continued.provider().applied.is_empty());
        assert!(continued.published_frame().is_some());

        let mut uncertain = Coordinator::new(FakeProvider::new());
        uncertain
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap();
        uncertain
            .provider_mut()
            .push_observe(Err(ProviderError::Unavailable));
        let lock = uncertain.on_local_lock().unwrap();
        assert_eq!(lock.outcome, LockOutcome::Blocked);
        assert_eq!(lock.effects, Effects::all());
        assert_eq!(uncertain.phase(), CoordinatorPhase::Blocked);
        assert_eq!(
            uncertain.provider().applied.last(),
            Some(&(1, Effects::all()))
        );
        assert_eq!(
            uncertain.recover(attach_request(Role::Control, "laptop")),
            Err(CoordinatorError::Policy(Refusal::NotPermitted))
        );
        uncertain.on_local_unlock();
        let recovered = uncertain
            .recover(attach_request(Role::Control, "laptop"))
            .unwrap();
        assert_eq!(recovered.attachment.role, Role::Control);
        assert_eq!(uncertain.phase(), CoordinatorPhase::Active);
    }

    #[test]
    fn owner_and_viewer_effects_are_forwarded_and_viewers_are_not_promoted() {
        let mut coordinator = Coordinator::new(FakeProvider::new());
        let owner = coordinator
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap()
            .attachment;
        coordinator
            .grant("phone", viewer_grant(presentation()))
            .unwrap();
        let viewer = coordinator
            .admit(attach_request(Role::Viewer, "phone"))
            .unwrap();

        let effects = coordinator.disconnect("laptop").unwrap();
        assert_eq!(effects.disconnect, Some(owner.id));
        assert!(effects.release_input);
        assert!(effects.detach_peripherals);
        assert!(effects.close_channels);
        assert!(effects.clear_frames);
        assert!(!effects.stop_media);
        assert_eq!(coordinator.provider().applied.last(), Some(&(1, effects)));
        assert_eq!(coordinator.phase(), CoordinatorPhase::Active);
        assert_eq!(coordinator.workstation().unwrap().owner(), None);
        assert!(
            coordinator
                .workstation()
                .unwrap()
                .validate_attachment(&viewer)
                .is_ok()
        );
        assert!(
            coordinator
                .workstation()
                .unwrap()
                .validate_attachment(&owner)
                .is_err()
        );
        assert!(coordinator.provider().shutdown_attempts.is_empty());

        let new_owner = coordinator
            .admit(attach_request(Role::Control, "laptop"))
            .unwrap();
        assert_eq!(coordinator.workstation().unwrap().owner(), Some("laptop"));
        assert_eq!(new_owner.role, Role::Control);

        let effects = coordinator.revoke("phone").unwrap();
        assert_eq!(effects.disconnect, Some(viewer.id));
        assert!(effects.clear_frames);
        assert!(!effects.release_input);
        assert!(!effects.stop_media);
        assert_eq!(coordinator.provider().applied.last(), Some(&(1, effects)));
        assert_eq!(coordinator.phase(), CoordinatorPhase::Active);
        assert!(
            coordinator
                .workstation()
                .unwrap()
                .validate_attachment(&new_owner)
                .is_ok()
        );
        assert!(
            coordinator
                .workstation()
                .unwrap()
                .validate_attachment(&viewer)
                .is_err()
        );
    }

    #[test]
    fn local_end_is_generation_checked_and_restart_never_reuses_a_public_epoch() {
        let mut host = Coordinator::new(FakeProvider::new());
        let mut last = 0;
        for detached in [false, true, false] {
            let live = host
                .start(start_request(LockPolicy::DisconnectOnLock))
                .unwrap();
            assert!(live.attachment.generation > last);
            if detached {
                host.detach().unwrap();
            }
            let generation = host.workstation().unwrap().generation();
            assert_eq!(
                host.end_locally(generation - 1),
                Err(CoordinatorError::StaleGeneration)
            );
            assert!(host.owned_session().is_some());
            host.end_locally(generation).unwrap();
            assert_eq!(host.phase(), CoordinatorPhase::Ended);
            assert!(host.owned_session().is_none());
            last = host.workstation().unwrap().generation();
        }
    }

    #[test]
    fn end_requires_confirmation_authorization_and_the_owned_generation() {
        let mut coordinator = Coordinator::new(FakeProvider::new());
        let owner = coordinator
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap()
            .attachment;
        let generation = coordinator.owned_session().unwrap().generation;
        coordinator
            .grant("phone", viewer_grant(presentation()))
            .unwrap();
        coordinator
            .admit(attach_request(Role::Viewer, "phone"))
            .unwrap();

        assert_eq!(
            coordinator.end(
                &signed_in("laptop"),
                generation,
                EndConfirmation::KeepRunning
            ),
            Err(CoordinatorError::ConfirmationRequired)
        );
        assert_eq!(coordinator.phase(), CoordinatorPhase::Active);
        assert!(coordinator.provider().shutdown_attempts.is_empty());

        let mut unauthenticated = signed_in("laptop");
        unauthenticated.authenticated = false;
        assert_eq!(
            coordinator.end(&unauthenticated, generation, EndConfirmation::EndConfirmed),
            Err(CoordinatorError::NotAuthenticated)
        );
        assert_eq!(
            coordinator.end(
                &signed_in("phone"),
                generation,
                EndConfirmation::EndConfirmed
            ),
            Err(CoordinatorError::Policy(Refusal::NotPermitted))
        );
        assert_eq!(
            coordinator.end(
                &signed_in("laptop"),
                generation + 1,
                EndConfirmation::EndConfirmed
            ),
            Err(CoordinatorError::StaleGeneration)
        );
        assert!(coordinator.provider().shutdown_attempts.is_empty());

        let effects = coordinator
            .end(
                &signed_in("laptop"),
                generation,
                EndConfirmation::EndConfirmed,
            )
            .unwrap();
        assert_eq!(effects, Effects::all());
        assert_eq!(coordinator.provider().applied.last(), Some(&(1, effects)));
        assert_eq!(coordinator.provider().shutdown_successes, vec![1]);
        assert_eq!(coordinator.phase(), CoordinatorPhase::Ended);
        assert_eq!(coordinator.workstation().unwrap().phase(), Phase::Ended);
        assert!(coordinator.owned_session().is_none());
        assert!(coordinator.published_frame().is_none());
        assert!(
            coordinator
                .workstation()
                .unwrap()
                .validate_attachment(&owner)
                .is_err()
        );
        assert_eq!(
            coordinator.end(
                &signed_in("laptop"),
                generation,
                EndConfirmation::EndConfirmed
            ),
            Err(CoordinatorError::NotOwned)
        );
        assert_eq!(coordinator.provider().shutdown_attempts, vec![1]);

        let mut other = Coordinator::new(FakeProvider::new());
        assert_eq!(
            other.end(&signed_in("laptop"), 1, EndConfirmation::EndConfirmed),
            Err(CoordinatorError::NotOwned)
        );
        assert!(other.provider().shutdown_attempts.is_empty());
    }

    #[test]
    fn provider_loss_blocks_and_recover_requires_fresh_verified_first_frame() {
        let mut coordinator = Coordinator::new(FakeProvider::new());
        let started = coordinator
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap();
        let effects = coordinator.provider_lost().unwrap();
        assert_eq!(effects, Effects::all());
        assert_eq!(coordinator.phase(), CoordinatorPhase::Blocked);
        assert_eq!(coordinator.workstation().unwrap().phase(), Phase::Blocked);
        assert_eq!(
            coordinator.provider().applied.last(),
            Some(&(1, Effects::all()))
        );
        assert!(coordinator.provider().shutdown_attempts.is_empty());
        assert_eq!(coordinator.provider().initialize_calls.len(), 1);
        assert!(
            coordinator
                .workstation()
                .unwrap()
                .validate_attachment(&started.attachment)
                .is_err()
        );

        coordinator
            .provider_mut()
            .push_frame(Err(ProviderError::failed("no fresh frame")));
        assert_eq!(
            coordinator.recover(attach_request(Role::Control, "laptop")),
            Err(CoordinatorError::Provider(ProviderError::failed(
                "no fresh frame"
            )))
        );
        assert_eq!(coordinator.phase(), CoordinatorPhase::Blocked);
        assert_eq!(coordinator.workstation().unwrap().phase(), Phase::Blocked);
        assert_eq!(
            coordinator.provider().applied.last(),
            Some(&(1, Effects::all()))
        );

        let recovered = coordinator
            .recover(attach_request(Role::Control, "laptop"))
            .unwrap();
        assert_eq!(coordinator.phase(), CoordinatorPhase::Active);
        assert_eq!(recovered.attachment.role, Role::Control);
        assert_eq!(coordinator.provider().initialize_calls.len(), 1);
        assert!(coordinator.provider().shutdown_attempts.is_empty());
    }

    #[test]
    fn cleanup_failures_block_conserve_effects_and_retry_before_end() {
        let mut coordinator = Coordinator::new(FakeProvider::new());
        coordinator
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap();
        coordinator
            .grant("phone", viewer_grant(presentation()))
            .unwrap();
        coordinator
            .admit(attach_request(Role::Viewer, "phone"))
            .unwrap();
        coordinator.provider_mut().fail_effects = 1;
        assert_eq!(
            coordinator.revoke("phone"),
            Err(CoordinatorError::CleanupFailed(ProviderError::failed(
                "apply effects"
            )))
        );
        assert_eq!(coordinator.phase(), CoordinatorPhase::Blocked);
        assert!(coordinator.has_pending_cleanup());
        assert_eq!(coordinator.workstation().unwrap().phase(), Phase::Blocked);
        assert_eq!(coordinator.detach(), Err(CoordinatorError::CleanupPending));
        assert!(coordinator.provider().applied.is_empty());
        assert_eq!(coordinator.provider().apply_attempts.len(), 1);
        assert_eq!(
            coordinator.invalidate_access(Some("laptop")),
            Err(CoordinatorError::CleanupPending)
        );
        coordinator.retry_cleanup().unwrap();
        assert!(
            coordinator
                .workstation()
                .unwrap()
                .permissions("laptop")
                .is_none()
        );
        assert!(
            coordinator
                .recover(attach_request(Role::Control, "laptop"))
                .is_err()
        );
        assert!(!coordinator.has_pending_cleanup());
        assert_eq!(coordinator.phase(), CoordinatorPhase::Blocked);
        // The failed viewer cleanup and the conservative isolation cleanup were both forwarded.
        assert_eq!(coordinator.provider().apply_attempts.len(), 3);
        assert_eq!(coordinator.provider().applied.len(), 2);
        assert_eq!(coordinator.provider().applied[1].1, Effects::all());

        let mut ending = Coordinator::new(FakeProvider::new());
        ending
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap();
        let generation = ending.owned_session().unwrap().generation;
        ending.provider_mut().fail_effects = 1;
        assert_eq!(
            ending.end(
                &signed_in("laptop"),
                generation,
                EndConfirmation::EndConfirmed
            ),
            Err(CoordinatorError::CleanupFailed(ProviderError::failed(
                "apply effects"
            )))
        );
        assert_eq!(ending.phase(), CoordinatorPhase::Blocked);
        assert_eq!(ending.workstation().unwrap().phase(), Phase::Ended);
        assert!(ending.owned_session().is_some());
        assert!(ending.provider().applied.is_empty());
        assert!(ending.provider().shutdown_attempts.is_empty());

        ending.retry_cleanup().unwrap();
        assert_eq!(ending.phase(), CoordinatorPhase::Ended);
        assert!(ending.owned_session().is_none());
        assert_eq!(ending.provider().applied, vec![(1, Effects::all())]);
        assert_eq!(ending.provider().shutdown_successes, vec![1]);
        ending.retry_cleanup().unwrap();
        assert_eq!(ending.provider().shutdown_successes, vec![1]);
    }

    #[test]
    fn a_lock_during_cleanup_survives_retry_and_an_idle_lock_fences_new_starts() {
        let mut host = Coordinator::new(FakeProvider::new());
        let start = || start_request(LockPolicy::DisconnectOnLock);
        let _ = host.on_local_lock();
        assert_eq!(
            host.begin_start(start()),
            Err(CoordinatorError::Policy(Refusal::NotPermitted))
        );
        host.on_local_unlock();
        host.start(start()).unwrap();
        host.provider_mut().fail_effects = 1;
        assert!(host.detach().is_err());
        assert_eq!(host.on_local_lock(), Err(CoordinatorError::CleanupPending));
        host.retry_cleanup().unwrap();
        assert_eq!(
            host.recover(attach_request(Role::Control, "laptop")),
            Err(CoordinatorError::Policy(Refusal::NotPermitted))
        );
        assert!(host.published_frame().is_none());
        host.on_local_unlock();
        host.recover(attach_request(Role::Control, "laptop"))
            .unwrap();
    }

    #[test]
    fn a_retired_action_does_not_hide_provider_route_loss() {
        let mut host = Coordinator::new(FakeProvider::new());
        let attachment = host
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap()
            .attachment;
        let action = host.queue(&attachment, ActionKind::Input).unwrap();
        assert_eq!(host.dispatch(action), Ok(ActionKind::Input));
        assert_eq!(
            host.dispatch(action),
            Err(CoordinatorError::Policy(Refusal::StaleAction))
        );
        let mut changed = base_evidence(99);
        changed.input.desktop_lease += 1;
        host.provider_mut().push_observe(Ok(changed));
        assert_eq!(
            host.dispatch(action),
            Err(CoordinatorError::Policy(Refusal::IsolationLost))
        );
        assert_eq!(host.phase(), CoordinatorPhase::Blocked);
        assert!(host.published_frame().is_none());
        assert_eq!(host.provider().applied.last(), Some(&(1, Effects::all())));
    }

    #[test]
    fn dispatch_observes_fresh_provider_evidence_and_forwards_cleanup_on_route_loss() {
        let mut coordinator = Coordinator::new(FakeProvider::new());
        let attachment = coordinator
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap()
            .attachment;
        let first = coordinator.queue(&attachment, ActionKind::Input).unwrap();
        assert_eq!(coordinator.dispatch(first), Ok(ActionKind::Input));
        assert_eq!(coordinator.phase(), CoordinatorPhase::Active);

        let second = coordinator.queue(&attachment, ActionKind::Input).unwrap();
        let mut changed = base_evidence(3);
        changed.input.desktop_lease += 1;
        coordinator.provider_mut().push_observe(Ok(changed));
        assert_eq!(
            coordinator.dispatch(second),
            Err(CoordinatorError::Policy(Refusal::IsolationLost))
        );
        assert_eq!(coordinator.phase(), CoordinatorPhase::Blocked);
        assert_eq!(
            coordinator.provider().applied.last(),
            Some(&(1, Effects::all()))
        );
        assert!(coordinator.published_frame().is_none());
    }

    impl<P: WorkstationProvider> Coordinator<P> {
        #[cfg(test)]
        fn provider(&self) -> &P {
            &self.provider
        }

        #[cfg(test)]
        fn provider_mut(&mut self) -> &mut P {
            &mut self.provider
        }
    }

    #[test]
    fn catalog_invalidates_per_device_and_emergency_revocation_keeps_worker_alive() {
        use crate::workstation::catalog::Endpoint;
        use std::sync::{Arc, Mutex};
        let dir = tempfile::tempdir().unwrap();
        let live = Arc::new(Mutex::new(Coordinator::new(FakeProvider::new())));
        let service = Endpoint::for_provider(dir.path(), live.clone(), || Some(Default::default()));
        let start = || start_request(LockPolicy::DisconnectOnLock);
        let token = live.lock().unwrap().begin_start(start()).unwrap();
        assert!(service.invalidate(None));
        assert!(live.lock().unwrap().complete_start(token).is_err());
        let desk = handoff::Desk::new();
        live.lock().unwrap().start(start()).unwrap();
        assert!(
            !service.offered(desk.access(0)),
            "a matching UUID alone cannot authorize catalog access"
        );
        let attached = {
            let mut c = live.lock().unwrap();
            c.detach().unwrap();
            let attempt = c
                .begin_paired_resume(signed_in("laptop"), desk.access(0), presentation())
                .unwrap();
            let answer = allow(&mut c, attempt);
            c.complete_paired_start(attempt, Some(answer), || {
                Some((signed_in("laptop"), desk.access(0)))
            })
            .unwrap()
        };
        assert!(service.offered(desk.access(0)));
        {
            let mut c = live.lock().unwrap();
            desk.viewer(&mut c, &attached.attachment, 1);
        }
        assert!(service.invalidate(Some("tablet")));
        assert!(service.offered(desk.access(0)));
        assert!(service.invalidate(None));
        assert!(!service.offered(desk.access(0)));
        let mut c = live.lock().unwrap();
        assert!(c.owned_session().is_some());
        assert_eq!(c.phase(), CoordinatorPhase::Detached);
        assert!(c.queue(&attached.attachment, ActionKind::Input).is_err());
        assert!(c.resume(attach_request(Role::Control, "laptop")).is_err());
    }

    #[test]
    fn revocation_cancels_pending_start_and_viewers_cannot_resume() {
        let mut c = Coordinator::new(FakeProvider::new());
        let start = start_request(LockPolicy::DisconnectOnLock);
        let reservation = c.begin_start(start.clone()).unwrap();
        c.revoke("laptop").unwrap();
        assert_eq!(
            c.complete_start(reservation),
            Err(CoordinatorError::NotStarting)
        );
        assert!(c.provider.initialize_calls.is_empty());
        let mut viewer = start.clone();
        viewer.role = Role::Viewer;
        assert_eq!(
            c.begin_start(viewer),
            Err(CoordinatorError::Policy(Refusal::NotPermitted))
        );
        let live = c.start(start).unwrap();
        assert_eq!(live.attachment.generation, 2);
        c.grant("phone", viewer_grant(presentation())).unwrap();
        c.detach().unwrap();
        assert!(c.resume(attach_request(Role::Viewer, "phone")).is_err());
        assert_eq!(c.phase(), CoordinatorPhase::Detached);
        c.provider.push_frame(Ok(live.frame));
        assert_eq!(
            c.resume(attach_request(Role::Control, "laptop")),
            Err(CoordinatorError::InvalidFirstFrame)
        );
        assert!(c.published_frame().is_none());
    }

    #[test]
    fn transfer_fences_old_owner_and_fresh_provider_loss_denies_workspace_reads() {
        let mut c = Coordinator::new(FakeProvider::new());
        let live = c
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap();
        c.grant("phone", control_grant(presentation())).unwrap();
        assert_eq!(
            c.end(
                &signed_in("phone"),
                live.attachment.generation,
                EndConfirmation::EndConfirmed
            ),
            Err(CoordinatorError::Policy(Refusal::NotPermitted))
        );
        let current = c
            .handoff_control(&live.attachment, attach_request(Role::Control, "phone"))
            .unwrap();
        assert!(current.frame.sequence > live.frame.sequence);
        assert!(c.provider.applied.last().unwrap().1.release_input);
        let apps = Default::default();
        assert!(
            c.workspace_permit("laptop", AccessPath::Lan, &apps)
                .is_none()
        );
        assert!(
            c.workspace_permit("phone", AccessPath::Lan, &apps)
                .is_some()
        );
        assert!(
            c.end(
                &signed_in("laptop"),
                live.attachment.generation,
                EndConfirmation::EndConfirmed
            )
            .is_err()
        );
        c.provider.push_observe(Err(ProviderError::Unavailable));
        assert!(
            c.workspace_permit("phone", AccessPath::Lan, &apps)
                .is_none()
        );
        assert_eq!(c.phase(), CoordinatorPhase::Blocked);
        assert!(c.published_frame().is_none());
        assert!(c.provider.shutdown_successes.is_empty());
    }

    #[test]
    fn transfer_teardown_failure_publishes_neither_owner_and_end_checks_current_epoch() {
        let mut c = Coordinator::new(FakeProvider::new());
        let live = c
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap();
        c.grant("phone", control_grant(presentation())).unwrap();
        c.provider.fail_effects = 1;
        assert!(matches!(
            c.handoff_control(&live.attachment, attach_request(Role::Control, "phone")),
            Err(CoordinatorError::CleanupFailed(_))
        ));
        assert!(c.has_pending_cleanup());
        assert!(c.published_frame().is_none());
        assert!(c.workstation().unwrap().owner().is_none());
        c.retry_cleanup().unwrap();
        let recovered = c.recover(attach_request(Role::Control, "laptop")).unwrap();
        assert!(recovered.attachment.generation > live.attachment.generation);
        assert_eq!(
            c.end(
                &signed_in("laptop"),
                live.attachment.generation,
                EndConfirmation::EndConfirmed
            ),
            Err(CoordinatorError::StaleGeneration)
        );
        c.end(
            &signed_in("laptop"),
            recovered.attachment.generation,
            EndConfirmation::EndConfirmed,
        )
        .unwrap();
        assert_eq!(c.provider.shutdown_successes, vec![1]);
    }

    #[test]
    fn switch_presentation_requires_verified_desktop_capture_and_viewer_decision() {
        let mut c = Coordinator::new(FakeProvider::new());
        let owner = c
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap()
            .attachment;
        assert_eq!(
            c.presentation_target(),
            Some(super::super::PresentationTarget::Apps)
        );
        assert!(!c.desktop_presentation_verified());

        // Refused until isolated desktop capture is verified.
        assert_eq!(
            c.switch_presentation(&owner, super::super::PresentationTarget::Desktop, None),
            Err(CoordinatorError::Provider(ProviderError::Unavailable))
        );
        assert_eq!(
            c.presentation_target(),
            Some(super::super::PresentationTarget::Apps)
        );

        // Admit a viewer, then verify desktop capture.
        c.grant("guest", viewer_grant(presentation())).unwrap();
        let guest = c.admit(attach_request(Role::Viewer, "guest")).unwrap();
        c.set_desktop_presentation_verified(true);

        // Viewer cannot switch, and controller without decision is refused.
        assert_eq!(
            c.switch_presentation(&guest, super::super::PresentationTarget::Desktop, None),
            Err(CoordinatorError::Policy(Refusal::NotPermitted))
        );
        assert_eq!(
            c.switch_presentation(&owner, super::super::PresentationTarget::Desktop, None),
            Err(CoordinatorError::Policy(Refusal::SharingDecisionRequired))
        );

        // Reauthorizing guest succeeds and forwards release_input + clear_frames.
        let before = c.provider.applied.len();
        let switched = c
            .switch_presentation(
                &owner,
                super::super::PresentationTarget::Desktop,
                Some(super::super::ViewerSharingDecision::ReauthorizeViewers(
                    std::collections::BTreeSet::from(["guest".to_owned()]),
                )),
            )
            .unwrap();
        assert_eq!(switched.target, super::super::PresentationTarget::Desktop);
        assert!(switched.disconnected_viewers.is_empty());
        assert_eq!(
            c.presentation_target(),
            Some(super::super::PresentationTarget::Desktop)
        );
        assert!(
            c.provider.applied[before..]
                .iter()
                .any(|(_, e)| e.release_input && e.clear_frames && !e.stop_media)
        );
        assert!(c.workstation().unwrap().validate_attachment(&guest).is_ok());

        // Switch back to Apps, then to Desktop with DisconnectViewers.
        c.switch_presentation(&owner, super::super::PresentationTarget::Apps, None)
            .unwrap();
        let before_disconnect = c.provider.applied.len();
        let switched = c
            .switch_presentation(
                &owner,
                super::super::PresentationTarget::Desktop,
                Some(super::super::ViewerSharingDecision::DisconnectViewers),
            )
            .unwrap();
        assert_eq!(switched.disconnected_viewers, vec![guest.id]);
        assert!(
            c.provider.applied[before_disconnect..]
                .iter()
                .any(|(_, e)| e.disconnect == Some(guest.id) && e.clear_frames)
        );
        assert!(
            c.workstation()
                .unwrap()
                .validate_attachment(&guest)
                .is_err()
        );
        assert!(c.workstation().unwrap().validate_attachment(&owner).is_ok());
    }

    #[test]
    fn browser_controller_replaces_exact_holder_and_fences_old_attachment_and_queued_input() {
        let device = Paired::new(false);
        let mut host = Coordinator::new(FakeProvider::new());
        let attempt = device.reserve(&mut host);
        let old = host
            .complete_paired_start(attempt, None, || {
                Some((signed_in("laptop"), device.access()))
            })
            .unwrap()
            .attachment;
        let queued = host.queue(&old, ActionKind::Input).unwrap();
        let old_pin = std::sync::Arc::new(());
        host.pin_controller(&old, std::sync::Arc::downgrade(&old_pin))
            .unwrap();
        let stale_pin = std::sync::Arc::downgrade(&old_pin);
        host.provider_mut().applied.clear();
        assert_eq!(
            host.browser_control_ready(signed_in("laptop"), device.access(), presentation()),
            Err(CoordinatorError::Busy),
            "an attached paired holder must be replaced, not resumed"
        );
        let fresh = host
            .replace_with_browser_controller(
                &old,
                signed_in("laptop"),
                device.access(),
                presentation(),
            )
            .unwrap()
            .attachment;
        drop(old_pin);
        assert_eq!(host.member_lost(&stale_pin), Ok(Effects::default()));
        assert!(host.pin_controller(&old, stale_pin).is_err());
        let fresh_pin = std::sync::Arc::new(());
        host.pin_controller(&fresh, std::sync::Arc::downgrade(&fresh_pin))
            .unwrap();
        assert_eq!(fresh.device, "laptop");
        assert_eq!(fresh.role, Role::Control);
        assert_eq!(fresh.generation, old.generation);
        assert_ne!(fresh.id, old.id);
        assert_ne!(fresh.input_generation, old.input_generation);
        assert!(
            host.workstation()
                .unwrap()
                .validate_attachment(&old)
                .is_err()
        );
        assert!(
            host.workstation()
                .unwrap()
                .validate_attachment(&fresh)
                .is_ok()
        );
        assert!(host.dispatch(queued).is_err());
        assert!(host.queue(&old, ActionKind::Input).is_err());
        assert!(host.queue(&fresh, ActionKind::Input).is_ok());
        let effects = host.provider().applied.last().expect("handoff cleanup").1;
        assert_eq!(effects.disconnect, Some(old.id));
        assert!(
            effects.release_input
                && effects.close_channels
                && effects.detach_peripherals
                && effects.clear_frames
        );
        assert!(host.published_frame().is_some());

        // A stale cleanup naming the retired attachment cannot remove the
        // fresh holder, and a detached paired identity can be admitted once.
        host.disconnect("laptop").unwrap();
        assert!(
            host.workstation()
                .unwrap()
                .validate_attachment(&fresh)
                .is_err()
        );
        assert!(
            host.browser_control_ready(signed_in("laptop"), device.access(), presentation())
                .is_ok()
        );
        let resumed = host
            .begin_paired_resume(signed_in("laptop"), device.access(), presentation())
            .unwrap();
        let next = host
            .complete_paired_start(resumed, None, || {
                Some((signed_in("laptop"), device.access()))
            })
            .unwrap()
            .attachment;
        assert!(next.generation > fresh.generation);
        assert_eq!(host.phase(), CoordinatorPhase::Active);
    }

    #[test]
    fn browser_viewer_membership_is_view_only_and_survives_publisher_disconnect() {
        let mut host = Coordinator::new(FakeProvider::new());
        let owner = host
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap()
            .attachment;
        let mut surface = Surface::open(&mut host, &owner, owner.presentation).unwrap();
        let viewer = host.attach_browser_viewer(&owner).unwrap();
        let mut receiver = surface.subscribe(&mut host, &viewer).unwrap();
        assert_eq!(viewer.role, Role::Viewer);
        assert_eq!(viewer.presentation, owner.presentation);
        assert_ne!(viewer.device, owner.device);
        assert!(viewer.device.starts_with("browser-viewer:"));
        assert!(
            host.workstation()
                .unwrap()
                .validate_attachment(&viewer)
                .is_ok()
        );
        assert!(host.queue(&viewer, ActionKind::Input).is_err());
        // Exercise the viewer permission check with desktop capture available.
        host.set_desktop_presentation_verified(true);
        assert_eq!(
            host.switch_presentation(&viewer, super::super::PresentationTarget::Desktop, None),
            Err(CoordinatorError::Policy(Refusal::NotPermitted))
        );
        let effects = host.disconnect("laptop").unwrap();
        assert!(effects.release_input && !effects.stop_media);
        assert_eq!(host.phase(), CoordinatorPhase::Active);
        assert!(host.workstation().unwrap().owner().is_none());
        assert!(
            host.workstation()
                .unwrap()
                .validate_attachment(&viewer)
                .is_ok()
        );
        assert!(
            host.workstation()
                .unwrap()
                .accepts_publisher(owner.id, owner.presentation),
            "the surviving viewer continues the shared presentation"
        );
        let frame = surface.begin(false).unwrap().finish(7, true);
        assert!(
            receiver
                .deliver(&mut host, &frame, |device, _, bytes| {
                    *device == viewer && *bytes == 7
                })
                .unwrap()
        );
        assert_eq!(
            host.attach_browser_viewer(&owner),
            Err(CoordinatorError::Policy(Refusal::NotPermitted)),
            "a stale publisher attachment cannot attach another viewer"
        );
        host.detach_browser_viewer(&viewer).unwrap();
        assert!(
            host.workstation()
                .unwrap()
                .validate_attachment(&viewer)
                .is_err()
        );
        assert!(
            host.workstation()
                .unwrap()
                .permissions(&viewer.device)
                .is_none()
        );
        assert_eq!(host.phase(), CoordinatorPhase::Detached);
        assert_eq!(host.detach_browser_viewer(&viewer), Ok(()));
    }

    #[test]
    fn browser_viewer_subscribes_to_shared_surface_after_publisher_disconnect() {
        let mut host = Coordinator::new(FakeProvider::new());
        let owner = host
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap()
            .attachment;
        let mut surface = Surface::open(&mut host, &owner, owner.presentation).unwrap();
        let viewer = host.attach_browser_viewer(&owner).unwrap();
        let effects = host.disconnect("laptop").unwrap();
        assert!(effects.release_input && !effects.stop_media);
        assert_eq!(host.phase(), CoordinatorPhase::Active);
        assert!(host.workstation().unwrap().owner().is_none());
        // A host-created viewer may subscribe after the paired publisher left,
        // using the exact still-accepted publisher surface.
        let mut receiver = surface.subscribe(&mut host, &viewer).unwrap();
        let frame = surface.begin(false).unwrap().finish(21, true);
        assert!(
            receiver
                .deliver(&mut host, &frame, |member, _, bytes| {
                    *member == viewer && *bytes == 21
                })
                .unwrap()
        );
        // A new controller retires the old source; the survival window ends
        // and the old browser viewer cannot replay a subscription into it.
        host.grant("phone", control_grant(presentation())).unwrap();
        let next = host.admit(attach_request(Role::Control, "phone")).unwrap();
        assert!(!host.publisher_surface_live(&owner));
        assert!(surface.subscribe(&mut host, &viewer).is_err());
        let next_surface = Surface::open(&mut host, &next, presentation()).unwrap();
        assert!(
            next_surface.subscribe(&mut host, &viewer).is_ok(),
            "an explicitly reauthorized source accepts a fresh subscription"
        );
        // Once the exact viewer membership is gone, the stale attachment can
        // no longer subscribe; a replacement viewer needs its own membership.
        host.detach_browser_viewer(&viewer).unwrap();
        assert!(next_surface.subscribe(&mut host, &viewer).is_err());
    }

    #[test]
    fn stale_browser_viewer_detach_cannot_remove_a_replacement() {
        let mut host = Coordinator::new(FakeProvider::new());
        let owner = host
            .start(start_request(LockPolicy::DisconnectOnLock))
            .unwrap()
            .attachment;
        let first = host.attach_browser_viewer(&owner).unwrap();
        host.detach_browser_viewer(&first).unwrap();
        let second = host.attach_browser_viewer(&owner).unwrap();
        assert!(
            host.workstation()
                .unwrap()
                .validate_attachment(&second)
                .is_ok()
        );

        // The old attachment id is idempotent and cannot revoke a replacement,
        // even if a stale caller rewrites the device label.
        let mut old_with_new_device = first.clone();
        old_with_new_device.device = second.device.clone();
        assert_eq!(host.detach_browser_viewer(&old_with_new_device), Ok(()));
        assert!(
            host.workstation()
                .unwrap()
                .validate_attachment(&second)
                .is_ok()
        );

        // A forged attachment claiming the replacement id with another device
        // is stale and must leave the exact stored member untouched.
        let mut forged = second.clone();
        forged.device = first.device.clone();
        assert_eq!(
            host.detach_browser_viewer(&forged),
            Err(CoordinatorError::Policy(Refusal::StaleAttachment))
        );
        assert!(
            host.workstation()
                .unwrap()
                .validate_attachment(&second)
                .is_ok()
        );
        host.detach_browser_viewer(&second).unwrap();
        assert!(
            host.workstation()
                .unwrap()
                .validate_attachment(&second)
                .is_err()
        );
    }
}
