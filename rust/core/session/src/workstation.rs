//! Portable policy for Workstation Mode isolation and admission
//! (`docs/designs/32-workstation-mode.md`).
//!
//! The Windows proof and host integration observe sessions and drive media, input and devices;
//! this module holds only the invariants between them:
//!
//! * Evidence of a separate, active, same-account Windows session is not isolation by itself:
//!   verified media and input boundaries are required as separate evidence.
//! * A device has no workstation access until it gets an explicit grant, and each capability
//!   (viewing, control, WAN, peripheral classes, terminal) is granted separately.
//! * One device controls input at a time. Handoff rotates the input generation, discards queued
//!   work and fences stale attachments, and a viewer never becomes the owner by accident.
//! * Detach, revocation, handoff and isolation loss invalidate attachments and queued actions
//!   immediately. Isolation loss blocks viewing too, with no fallback to a viewer.
//! * Lock policy never unlocks Windows and blocks when the boundary is uncertain.
//!
//! No protocol values and no credentials belong here; admission is independent of the Windows
//! logon method and never stores or asks for a password.

pub mod access;
pub mod catalog;
pub mod child;
pub mod connection;
pub mod game;
pub mod native;
pub mod presentation;
pub mod provider;
pub mod retained;
pub mod setup;
pub mod supervisor;
#[cfg(test)]
pub(crate) mod test_provider;
pub mod transfer;
pub mod webauthn;

use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// The provider-bound identity of a workstation worker. It is revalidated on worker replacement,
/// session events and device changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionIdentity {
    /// Session provider name (`native child session`, multiseat provider, ...).
    pub provider: String,
    /// Provider session identifier.
    pub session_id: u32,
    /// Account identifier for the session (for example a Windows SID).
    pub account: String,
    /// Provider logon identity (for example a Windows logon session LUID).
    pub logon_id: u64,
    /// Desktop/window station identity inside the session.
    pub desktop: String,
    /// Worker process identifier.
    pub worker_pid: u32,
    /// Worker process creation stamp, so PID reuse is not mistaken for the same worker.
    pub worker_created: u64,
}

/// Evidence of a separate active session of the same account while the local console stays active.
/// This proves only the session lifecycle; [`MediaBoundary`] and [`InputBoundary`] are separate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionEvidence {
    pub target: SessionIdentity,
    /// The target session is active and interactive.
    pub target_active: bool,
    /// The physical console session, which must remain a distinct active session.
    pub console_session_id: u32,
    pub console_account: String,
    pub console_active: bool,
}

/// Evidence that display capture and audio routes are bound to the workstation session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaBoundary {
    /// Identity of the provider's session-scoped display route. Resizing an
    /// owned display need not change it. Replacing the route must change it.
    pub display_lease: u64,
    /// Nonzero, provider-issued identity of the pinned render/capture pair.
    /// Retire it on endpoint replacement, default takeover or notification loss.
    pub audio_lease: u64,
    /// Display capture is bound to the target session/owned surfaces, never the physical console.
    pub display_bound: bool,
    /// Audio capture and playback stay on the workstation route and cannot fall back to PC speakers.
    pub audio_bound: bool,
}

impl MediaBoundary {
    pub fn verified(self) -> bool {
        self.display_lease != 0 && self.audio_lease != 0 && self.display_bound && self.audio_bound
    }
}

/// Evidence that input injection reaches only the target desktop and uses a supported path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputBoundary {
    /// Nonzero, provider-issued identity of the worker desktop binding. A
    /// different desktop with the same name must acquire a different lease.
    pub desktop_lease: u64,
    /// Injection reaches the intended workstation session and desktop.
    pub targets_worker: bool,
    /// The physical console session receives none of the injected input.
    pub console_isolated: bool,
    /// The path supports the requested input before any injection is attempted.
    pub supported: bool,
}

impl InputBoundary {
    pub fn verified(self) -> bool {
        self.desktop_lease != 0 && self.targets_worker && self.console_isolated && self.supported
    }
}

/// Evidence that clipboard access stays on the workstation route with no console sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipboardBoundary {
    /// Identifies the worker's isolated clipboard, independent of changes
    /// to its contents. Retire on an unobserved bridge or broker restart.
    pub clipboard_lease: u64,
    pub isolated: bool,
}

impl ClipboardBoundary {
    pub fn verified(self) -> bool {
        self.clipboard_lease != 0 && self.isolated
    }
}

/// Evidence that forwarded devices reach only the workstation session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceBoundary {
    /// Identity of the session-scoped device broker or verified disabled
    /// route. A permission change alone does not replace the broker.
    pub device_lease: u64,
    pub isolated: bool,
}

impl DeviceBoundary {
    pub fn verified(self) -> bool {
        self.device_lease != 0 && self.isolated
    }
}

/// Why session or isolation evidence is not sufficient.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IsolationLoss {
    IncompleteSession,
    SameSessionAsConsole,
    DifferentAccount,
    TargetInactive,
    ConsoleInactive,
    MediaBoundaryUnverified,
    InputBoundaryUnverified,
    ClipboardBoundaryUnverified,
    DeviceBoundaryUnverified,
    IdentityChanged,
    RouteChanged,
    StaleEvidence,
}

/// Evidence of a separate same-account active session, before media and input boundaries are joined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedSession {
    console_session_id: u32,
    identity: SessionIdentity,
}

impl VerifiedSession {
    pub fn identity(&self) -> &SessionIdentity {
        &self.identity
    }

    /// Join the session proof with separate verified boundaries and a fresh sample sequence.
    pub fn bind(
        self,
        media: MediaBoundary,
        input: InputBoundary,
        clipboard: ClipboardBoundary,
        device: DeviceBoundary,
        sample: u64,
    ) -> Result<VerifiedIsolation, IsolationLoss> {
        if sample == 0 {
            return Err(IsolationLoss::StaleEvidence);
        }
        if !media.verified() {
            return Err(IsolationLoss::MediaBoundaryUnverified);
        }
        if !input.verified() {
            return Err(IsolationLoss::InputBoundaryUnverified);
        }
        if !clipboard.verified() {
            return Err(IsolationLoss::ClipboardBoundaryUnverified);
        }
        if !device.verified() {
            return Err(IsolationLoss::DeviceBoundaryUnverified);
        }
        Ok(VerifiedIsolation {
            session: self,
            media,
            input,
            clipboard,
            device,
            sample,
        })
    }
}

impl SessionEvidence {
    fn validate(&self) -> Result<(), IsolationLoss> {
        let target = &self.target;
        if target.provider.trim().is_empty()
            || target.account.trim().is_empty()
            || target.desktop.trim().is_empty()
            || matches!(target.session_id, 0 | u32::MAX)
            || matches!(self.console_session_id, 0 | u32::MAX)
            || target.logon_id == 0
            || target.worker_pid == 0
            || target.worker_created == 0
            || self.console_account.trim().is_empty()
        {
            return Err(IsolationLoss::IncompleteSession);
        }
        if target.session_id == self.console_session_id {
            return Err(IsolationLoss::SameSessionAsConsole);
        }
        if target.account != self.console_account {
            return Err(IsolationLoss::DifferentAccount);
        }
        if !self.target_active {
            return Err(IsolationLoss::TargetInactive);
        }
        if !self.console_active {
            return Err(IsolationLoss::ConsoleInactive);
        }
        Ok(())
    }

    /// Verify the separate same-account active session proof alone.
    pub fn verify(&self) -> Result<VerifiedSession, IsolationLoss> {
        self.validate()?;
        Ok(VerifiedSession {
            console_session_id: self.console_session_id,
            identity: self.target.clone(),
        })
    }
}

/// Full isolation proof from the verification. It cannot be constructed from session evidence
/// without verified boundaries and a fresh sample.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedIsolation {
    session: VerifiedSession,
    media: MediaBoundary,
    input: InputBoundary,
    clipboard: ClipboardBoundary,
    device: DeviceBoundary,
    sample: u64,
}

impl VerifiedIsolation {
    pub fn identity(&self) -> &SessionIdentity {
        self.session.identity()
    }

    pub fn sample(&self) -> u64 {
        self.sample
    }

    fn check_revalidation(&self, evidence: &IsolationEvidence) -> Result<(), IsolationLoss> {
        evidence.session.validate()?;
        if evidence.sample == 0 {
            return Err(IsolationLoss::StaleEvidence);
        }
        if !evidence.media.verified() {
            return Err(IsolationLoss::MediaBoundaryUnverified);
        }
        if !evidence.input.verified() {
            return Err(IsolationLoss::InputBoundaryUnverified);
        }
        if !evidence.clipboard.verified() {
            return Err(IsolationLoss::ClipboardBoundaryUnverified);
        }
        if !evidence.device.verified() {
            return Err(IsolationLoss::DeviceBoundaryUnverified);
        }
        if evidence.sample <= self.sample {
            return Err(IsolationLoss::StaleEvidence);
        }
        if evidence.session.console_session_id != self.session.console_session_id
            || evidence.session.target != self.session.identity
        {
            return Err(IsolationLoss::IdentityChanged);
        }
        if evidence.media != self.media
            || evidence.input != self.input
            || evidence.clipboard != self.clipboard
            || evidence.device != self.device
        {
            return Err(IsolationLoss::RouteChanged);
        }
        Ok(())
    }

    /// Revalidate strictly newer evidence in place without cloning the unchanged session identity.
    pub fn revalidate_in_place(
        &mut self,
        evidence: &IsolationEvidence,
    ) -> Result<(), IsolationLoss> {
        self.check_revalidation(evidence)?;
        self.sample = evidence.sample;
        Ok(())
    }

    /// Revalidate strictly newer evidence against the same session, logon, worker and desktop.
    pub fn revalidate(
        &self,
        evidence: &IsolationEvidence,
    ) -> Result<VerifiedIsolation, IsolationLoss> {
        self.check_revalidation(evidence)?;
        let mut fresh = self.clone();
        fresh.sample = evidence.sample;
        Ok(fresh)
    }
}

/// All evidence the proof must establish before a workstation may become active.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsolationEvidence {
    /// Monotonic observation sequence; every fresh sample must exceed the last accepted one.
    pub sample: u64,
    pub session: SessionEvidence,
    pub media: MediaBoundary,
    pub input: InputBoundary,
    pub clipboard: ClipboardBoundary,
    pub device: DeviceBoundary,
}

impl IsolationEvidence {
    pub fn verify(&self) -> Result<VerifiedIsolation, IsolationLoss> {
        let session = self.session.verify()?;
        session.bind(
            self.media,
            self.input,
            self.clipboard,
            self.device,
            self.sample,
        )
    }
}

/// Host-side cleanup the caller must apply for the reported transition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Effects {
    /// Stop capture, encoding and media traffic.
    pub stop_media: bool,
    /// Fence input and release held keys, buttons and pointer state.
    pub release_input: bool,
    /// Detach forwarded audio, microphone, camera, printer, USB and tablet devices.
    pub detach_peripherals: bool,
    /// Discard displayed and queued frames for the disconnected attachments.
    /// With stop_media, clear every attachment including any cached frames.
    pub clear_frames: bool,
    /// Close existing terminal, file and clipboard channels for the affected controller.
    pub close_channels: bool,
    /// Terminate media delivery to this attachment even if other devices remain.
    pub disconnect: Option<AttachmentId>,
    /// Also stop the destination device's old viewer stream on handoff.
    pub replaced_viewer: Option<AttachmentId>,
}

impl Effects {
    fn all() -> Self {
        Self {
            stop_media: true,
            release_input: true,
            detach_peripherals: true,
            clear_frames: true,
            close_channels: true,
            disconnect: None,
            replaced_viewer: None,
        }
    }

    pub fn is_empty(self) -> bool {
        self == Self::default()
    }

    /// Dropping an individual permission also closes service channels. Only
    /// a departing controller or a full stop retires its attachment.
    pub fn retires_controller(self) -> bool {
        self.stop_media || (self.close_channels && self.disconnect.is_some())
    }
}

/// A peripheral class that must be granted explicitly, one class at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PeripheralClass {
    Playback,
    Microphone,
    Webcam,
    Printer,
    Usb,
    Tablet,
    SecurityKey,
}

/// Identifies one specific shared workstation presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PresentationId(Uuid);

impl Default for PresentationId {
    fn default() -> Self {
        Self::new()
    }
}

impl PresentationId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

/// One frame offered to an attachment from a shared presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentationFrame {
    /// Shared presentation the frame belongs to.
    pub presentation: PresentationId,
    /// True for secure desktops, elevation and credential prompts.
    pub secure_prompt: bool,
}

/// What a trusted device may do. Everything starts denied; no gaming permission implies work access.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Permissions {
    /// May view and attach only to this specific shared presentation.
    /// A controller also needs this so it sees what it controls.
    pub viewer: Option<PresentationId>,
    /// May own input. A controller also needs `viewer` for the same presentation.
    pub control: bool,
    /// May connect or stay attached over the internet (WAN).
    pub wan: bool,
    /// May use the integrated terminal: separate from viewing and control.
    pub terminal: bool,
    /// Clipboard and file access are independent even for the input owner.
    /// Read means from the workstation to the device. Write is the reverse.
    pub clipboard_read: bool,
    pub clipboard_write: bool,
    pub files_read: bool,
    pub files_write: bool,
    pub notifications: bool,
    /// Explicitly granted peripheral classes.
    pub peripherals: BTreeSet<PeripheralClass>,
}

impl Permissions {
    /// Bind one observed device grant to one provider-selected presentation.
    /// No implicit local approval. A grant requiring the PC owner's presence
    /// stays unavailable until a scoped, single-use approval is redeemed.
    pub fn unattended(
        grant: &access::Grant,
        path: AccessPath,
        presentation: PresentationId,
    ) -> Result<Self, Refusal> {
        if grant.require_approval {
            return Err(Refusal::NotPermitted);
        }
        Self::from_grant(grant, path, presentation)
    }

    fn from_grant(
        grant: &access::Grant,
        path: AccessPath,
        presentation: PresentationId,
    ) -> Result<Self, Refusal> {
        if !grant.view {
            return Err(Refusal::NotPermitted);
        }
        if path == AccessPath::Wan && !grant.wan {
            return Err(Refusal::WanNotGranted);
        }
        let mut permissions = Self {
            viewer: Some(presentation),
            wan: grant.wan,
            ..Default::default()
        };
        if !grant.control {
            return Ok(permissions);
        }
        permissions.control = true;
        permissions.terminal = grant.terminal;
        permissions.clipboard_read = grant.clipboard_read;
        permissions.clipboard_write = grant.clipboard_write;
        permissions.files_read = grant.files_read;
        permissions.files_write = grant.files_write;
        permissions.notifications = grant.notifications;
        for (allowed, class) in [
            (grant.playback, PeripheralClass::Playback),
            (grant.microphone, PeripheralClass::Microphone),
            (grant.webcam, PeripheralClass::Webcam),
            (grant.printer, PeripheralClass::Printer),
            (grant.usb, PeripheralClass::Usb),
            (grant.tablet, PeripheralClass::Tablet),
            (grant.security_key, PeripheralClass::SecurityKey),
        ] {
            if allowed {
                permissions.allow_peripheral(class);
            }
        }
        Ok(permissions)
    }

    pub fn can_view(&self, presentation: PresentationId) -> bool {
        self.viewer == Some(presentation)
    }

    pub fn can_control(&self, presentation: PresentationId) -> bool {
        self.can_view(presentation) && self.control
    }

    pub fn can_use_terminal(&self) -> bool {
        self.viewer.is_some() && self.control && self.terminal
    }

    fn controls_any_presentation(&self) -> bool {
        self.viewer.is_some() && self.control
    }

    pub fn allows_peripheral(&self, class: PeripheralClass) -> bool {
        self.peripherals.contains(&class)
    }

    pub fn allow_peripheral(&mut self, class: PeripheralClass) -> &mut Self {
        self.peripherals.insert(class);
        self
    }
}

/// The network path a device uses; WAN needs its own explicit grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessPath {
    Lan,
    Wan,
}

/// How a media attachment participates in the workstation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Viewer,
    Control,
}

/// An opaque attachment token bound to one device, generation, role and path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AttachmentId(Uuid);

/// An opaque queued-action token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ActionId(AttachmentId, u64);

/// A live media/interaction attachment. It becomes stale after detach, revoke, handoff or loss.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub id: AttachmentId,
    pub device: String,
    pub role: Role,
    pub path: AccessPath,
    pub presentation: PresentationId,
    pub generation: u64,
    pub input_generation: Option<u64>,
    // Copies of this attachment held by a sender observe journal changes
    // even while the coordinator is waiting on the worker.
    viewer: Option<access::ViewerPermit>,
}

impl Attachment {
    /// Returns `true` when any live viewer grant permit attached to this member
    /// is still current in the access journal (always `true` when no viewer
    /// permit is attached, e.g. for controller attachments).
    pub fn viewer_current(&self) -> bool {
        self.viewer.as_ref().is_none_or(|permit| permit.current())
    }
}

/// Work that must be re-checked at execution and is discarded on ownership or isolation changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Input,
    Terminal,
    ClipboardRead,
    ClipboardWrite,
    FilesRead,
    FilesWrite,
    Notification,
    Peripheral(PeripheralClass),
}

/// A resumable operation belongs to one uninterrupted ownership and grant
/// history, independently of short-lived media attachment identifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActionContinuity(Uuid);

/// Only one device can be the last controller, so no per-client tombstones
/// are needed. Replacing it retires all of the old controller's transfers.
#[derive(Clone, Default)]
struct TransferHistory {
    device: Option<String>,
    // Independent of the actual per-direction authorities below. A client
    // can compare this marker but cannot present it to authorize anything.
    resume_binding: Option<Uuid>,
    read: Option<ActionContinuity>,
    write: Option<ActionContinuity>,
    clipboard_read: Option<ActionContinuity>,
    clipboard_write: Option<ActionContinuity>,
}

impl std::fmt::Debug for TransferHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferHistory")
            .field("bound", &self.device.is_some())
            .finish_non_exhaustive()
    }
}

impl TransferHistory {
    fn bind(&mut self, device: &str) {
        if self.device.as_deref() != Some(device) {
            self.device = Some(device.to_owned());
            self.resume_binding = Some(Uuid::new_v4());
            self.read = Some(ActionContinuity(Uuid::new_v4()));
            self.write = Some(ActionContinuity(Uuid::new_v4()));
            self.clipboard_read = Some(ActionContinuity(Uuid::new_v4()));
            self.clipboard_write = Some(ActionContinuity(Uuid::new_v4()));
        }
    }

    fn restrict(&mut self, device: &str, old: &Permissions, next: &Permissions) {
        if self.device.as_deref() != Some(device) {
            return;
        }
        if !next.control || old.viewer != next.viewer || (old.wan && !next.wan) {
            *self = Self::default();
            self.bind(device);
        } else if old != next {
            self.resume_binding = Some(Uuid::new_v4());
            if old.files_read && !next.files_read {
                self.read = Some(ActionContinuity(Uuid::new_v4()));
            }
            if old.files_write && !next.files_write {
                self.write = Some(ActionContinuity(Uuid::new_v4()));
            }
            if old.clipboard_read && !next.clipboard_read {
                self.clipboard_read = Some(ActionContinuity(Uuid::new_v4()));
            }
            if old.clipboard_write && !next.clipboard_write {
                self.clipboard_write = Some(ActionContinuity(Uuid::new_v4()));
            }
        }
    }
}

// Keep slow consumers from growing an unbounded queue of pending authorizations.
const MAX_PENDING_ACTIONS: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Owner {
    device: String,
    input_generation: u64,
    attachment: AttachmentId,
}

/// The workstation lifetime phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Active,
    Detached,
    Blocked,
    Ended,
}

/// What happens when the physical PC locks while a workstation is active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LockPolicy {
    /// Disconnect on a local lock; work stays running and can resume later.
    #[default]
    DisconnectOnLock,
    /// Continue only while the verified isolation boundary survives the lock.
    ContinueIfVerified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockOutcome {
    Continued,
    Detached,
    Blocked,
    Ended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockResult {
    pub outcome: LockOutcome,
    pub effects: Effects,
}

/// A completed single-owner handoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handoff {
    pub attachment: Attachment,
    pub effects: Effects,
}

/// Which output scope the active workstation is presenting.
/// Switching between individual applications and the full desktop preserves
/// the workstation generation, controller ownership, and open apps, while
/// clearing cached frames and releasing held input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PresentationTarget {
    #[default]
    Apps,
    Desktop,
}

/// Explicit audience sharing decision required when expanding presentation
/// from [`PresentationTarget::Apps`] to [`PresentationTarget::Desktop`] while
/// viewers are attached (`docs/designs/32-workstation-mode.md §3`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerSharingDecision {
    /// Disconnect every currently attached viewer before exposing the full desktop.
    DisconnectViewers,
    /// Explicitly reauthorize every currently attached viewer by device ID to
    /// see the full desktop. If any live viewer is missing from this set (for
    /// example one that joined concurrently), the switch is refused cleanly.
    ReauthorizeViewers(BTreeSet<String>),
}

/// Completed presentation switch outcome returned by
/// [`Workstation::switch_presentation`] and
/// [`provider::Coordinator::switch_presentation`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresentationSwitch {
    pub target: PresentationTarget,
    pub presentation: PresentationId,
    pub disconnected_viewers: Vec<AttachmentId>,
    pub effects: Effects,
}

/// Why an admission, handoff, queued action or transition was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    NotActive,
    NotDetached,
    NotBlocked,
    IsolationLost,
    NotGranted,
    NotPermitted,
    WanNotGranted,
    Owned,
    AlreadyAttached,
    StaleAttachment,
    StaleAction,
    PresentationMismatch,
    SecurePromptHidden,
    QueueFull,
    SharingDecisionRequired,
}

/// The portable workstation session policy and its live grants, ownership and attachments.
#[derive(Debug)]
pub struct Workstation {
    phase: Phase,
    generation: u64,
    isolation: Option<VerifiedIsolation>,
    last_sample: u64,
    grants: BTreeMap<String, Permissions>,
    transfers: TransferHistory,
    owner: Option<Owner>,
    presentation_target: PresentationTarget,
    // Existing viewers retain their own grant to this presentation while
    // there is no controller. This never permits a new subscription or input.
    shared_after_disconnect: Option<(AttachmentId, PresentationId)>,
    input_generation: u64,
    attachments: BTreeMap<AttachmentId, Attachment>,
    queued: BTreeMap<ActionId, ActionKind>,
    locked: bool,
    next_action: u64,
    lock_policy: LockPolicy,
}

impl Workstation {
    /// Start an active workstation from a complete, verified isolation proof.
    pub fn start(isolation: VerifiedIsolation, lock_policy: LockPolicy) -> Self {
        Self {
            phase: Phase::Active,
            generation: 1,
            last_sample: isolation.sample(),
            isolation: Some(isolation),
            grants: BTreeMap::new(),
            transfers: TransferHistory::default(),
            owner: None,
            presentation_target: PresentationTarget::Apps,
            shared_after_disconnect: None,
            input_generation: 1,
            attachments: BTreeMap::new(),
            queued: BTreeMap::new(),
            locked: false,
            next_action: 1,
            lock_policy,
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn presentation_target(&self) -> PresentationTarget {
        self.presentation_target
    }

    pub fn isolation(&self) -> Option<&VerifiedIsolation> {
        self.isolation
            .as_ref()
            .filter(|_| self.phase != Phase::Blocked)
    }

    pub fn owner(&self) -> Option<&str> {
        self.owner.as_ref().map(|owner| owner.device.as_str())
    }

    pub fn permissions(&self, device: &str) -> Option<&Permissions> {
        self.grants.get(device)
    }

    pub fn attachments(&self) -> impl Iterator<Item = &Attachment> {
        self.attachments.values()
    }

    /// Set or replace a device's explicit grant. Lost permissions invalidate live access at once.
    pub fn grant(&mut self, device: &str, permissions: Permissions) -> Effects {
        if device.trim().is_empty() || self.phase == Phase::Ended {
            return Effects::default();
        }
        let Some(old) = self.grants.insert(device.to_string(), permissions.clone()) else {
            return Effects::default();
        };
        self.transfers.restrict(device, &old, &permissions);
        let Some(active) = self.attachments.values().find(|a| a.device == device) else {
            return Effects::default();
        };
        let allowed = match active.role {
            Role::Viewer => permissions.can_view(active.presentation),
            Role::Control => permissions.can_control(active.presentation),
        } && (active.path != AccessPath::Wan || permissions.wan);
        if !allowed {
            return self.remove_device(device);
        }
        if active.role == Role::Viewer {
            return Effects::default();
        }
        // Dropped grants must also fence queued work if they are granted again before dispatch.
        self.queued
            .retain(|_, kind| allows_action(&permissions, *kind));
        Effects {
            close_channels: (old.terminal && !permissions.terminal)
                || (old.files_read && !permissions.files_read)
                || (old.files_write && !permissions.files_write)
                || (old.clipboard_read && !permissions.clipboard_read)
                || (old.clipboard_write && !permissions.clipboard_write)
                || (old.notifications && !permissions.notifications),
            detach_peripherals: !old.peripherals.is_subset(&permissions.peripherals),
            ..Effects::default()
        }
    }

    /// Revoke all workstation access for a device and invalidate its attachments and queued work.
    pub fn revoke(&mut self, device: &str) -> Effects {
        if self.transfers.device.as_deref() == Some(device) {
            self.transfers = TransferHistory::default();
        }
        self.grants.remove(device);
        self.remove_device(device)
    }

    fn revoke_all(&mut self) {
        self.shared_after_disconnect = None;
        self.grants.clear();
        self.transfers = TransferHistory::default();
    }

    /// Opaque client-side continuity hint. The last controller leaving can
    /// advance the public generation without destroying the provider. Only a
    /// freshly admitted controller can learn whether its ownership survived.
    pub fn resume_binding(&self, member: &Attachment) -> Option<String> {
        if member.role != Role::Control
            || self.transfers.device.as_deref() != Some(&member.device)
            || self.validate_attachment(member).is_err()
        {
            return None;
        }
        Some(self.transfers.resume_binding?.simple().to_string())
    }

    /// Check the current controller and the specific transfer direction.
    /// This token never substitutes for a fresh dispatch and route check.
    pub fn action_continuity(
        &self,
        attachment: &Attachment,
        kind: ActionKind,
    ) -> Result<ActionContinuity, Refusal> {
        self.validate_attachment(attachment)?;
        if attachment.role != Role::Control
            || self.transfers.device.as_deref() != Some(attachment.device.as_str())
            || !self
                .permissions(&attachment.device)
                .is_some_and(|p| allows_action(p, kind))
        {
            return Err(Refusal::NotPermitted);
        }
        match kind {
            ActionKind::FilesRead => self.transfers.read,
            ActionKind::FilesWrite => self.transfers.write,
            ActionKind::ClipboardRead => self.transfers.clipboard_read,
            ActionKind::ClipboardWrite => self.transfers.clipboard_write,
            _ => None,
        }
        .ok_or(Refusal::NotPermitted)
    }

    /// Admit a device's media attachment. A control admission claims the single owner slot.
    pub fn admit(
        &mut self,
        device: &str,
        role: Role,
        path: AccessPath,
        presentation: PresentationId,
    ) -> Result<Attachment, Refusal> {
        self.admit_member(device, role, path, presentation, None)
    }

    fn admit_member(
        &mut self,
        device: &str,
        role: Role,
        path: AccessPath,
        presentation: PresentationId,
        viewer: Option<access::ViewerPermit>,
    ) -> Result<Attachment, Refusal> {
        self.require_active()?;
        if viewer
            .as_ref()
            .is_some_and(|permit| role != Role::Viewer || !permit.current())
        {
            return Err(Refusal::NotGranted);
        }
        let permissions = self.grants.get(device).ok_or(Refusal::NotGranted)?;
        match role {
            Role::Viewer if !permissions.can_view(presentation) => {
                return Err(Refusal::NotPermitted);
            }
            Role::Control if !permissions.can_control(presentation) => {
                return Err(Refusal::NotPermitted);
            }
            _ => {}
        }
        if path == AccessPath::Wan && !permissions.wan {
            return Err(Refusal::WanNotGranted);
        }
        if self.attachments.values().any(|a| a.device == device) {
            return Err(Refusal::AlreadyAttached);
        }
        if role == Role::Control {
            if self.owner.is_some() {
                return Err(Refusal::Owned);
            }
            self.shared_after_disconnect = None;
            self.transfers.bind(device);
            self.input_generation += 1;
            self.queued.clear();
        }
        let input_generation = (role == Role::Control).then_some(self.input_generation);
        let mut attachment =
            self.make_attachment(device, role, path, presentation, input_generation);
        attachment.viewer = viewer;
        self.attachments.insert(attachment.id, attachment.clone());
        if role == Role::Control {
            self.owner = Some(Owner {
                device: device.to_string(),
                input_generation: self.input_generation,
                attachment: attachment.id,
            });
        }
        Ok(attachment)
    }

    /// Explicitly transfer control ("Continue here"), checking the new owner before revoking the old.
    /// The old owner and target viewer tokens are invalidated before teardown runs; if teardown
    /// fails, the workstation blocks without enabling the target and invokes teardown
    /// again with a full stop for the remaining viewers and devices.
    pub fn handoff_control<F>(
        &mut self,
        current: &Attachment,
        device: &str,
        path: AccessPath,
        presentation: PresentationId,
        teardown: F,
    ) -> Result<Handoff, Refusal>
    where
        F: FnMut(Effects) -> bool,
    {
        self.handoff_with_grant(current, device, path, presentation, None, teardown)
    }

    // A replacement paired controller brings a fresh, scoped grant.
    // Keep an existing viewer's permission intact until the owner and
    // target viewer are fenced together, before running provider cleanup.
    fn handoff_with_grant(
        &mut self,
        current: &Attachment,
        device: &str,
        path: AccessPath,
        presentation: PresentationId,
        replacement: Option<Permissions>,
        mut teardown: impl FnMut(Effects) -> bool,
    ) -> Result<Handoff, Refusal> {
        self.validate_attachment(current)?;
        if current.role != Role::Control {
            return Err(Refusal::NotPermitted);
        }
        {
            let permissions = replacement
                .as_ref()
                .or_else(|| self.grants.get(device))
                .ok_or(Refusal::NotGranted)?;
            if !permissions.can_control(presentation) {
                return Err(Refusal::NotPermitted);
            }
            if path == AccessPath::Wan && !permissions.wan {
                return Err(Refusal::WanNotGranted);
            }
        }
        let replaced_viewer = self
            .attachments
            .values()
            .find(|a| a.device == device && a.role == Role::Viewer)
            .map(|a| a.id);
        self.transfers = TransferHistory::default();
        self.transfers.bind(device);
        self.attachments
            .retain(|_, a| a.id != current.id && a.device != device);
        self.owner = None;
        if replacement.is_some() {
            self.grants.remove(&current.device);
            self.grants.remove(device);
        }
        self.queued.clear();
        self.input_generation += 1;
        let effects = Effects {
            disconnect: Some(current.id),
            replaced_viewer,
            clear_frames: true,
            release_input: true,
            detach_peripherals: true,
            close_channels: true,
            ..Effects::default()
        };
        if !teardown(effects) {
            let mut cleanup = Effects::default();
            self.block(&mut cleanup);
            teardown(cleanup);
            return Err(Refusal::IsolationLost);
        }
        if let Some(grant) = replacement {
            self.grants.insert(device.to_string(), grant);
        }
        let attachment = self.make_attachment(
            device,
            Role::Control,
            path,
            presentation,
            Some(self.input_generation),
        );
        self.attachments.insert(attachment.id, attachment.clone());
        self.owner = Some(Owner {
            device: device.to_string(),
            input_generation: self.input_generation,
            attachment: attachment.id,
        });
        Ok(Handoff {
            attachment,
            effects,
        })
    }

    /// Release control without disconnecting viewers. No viewer becomes the owner.
    pub fn release_control(&mut self) -> Effects {
        if self.phase != Phase::Active {
            return Effects::default();
        }
        let Some(owner) = self.owner.clone() else {
            return Effects::default();
        };
        self.remove_device(&owner.device)
    }

    /// Switch between individual applications and the full workstation desktop
    /// while preserving the workstation session, generation, controller ownership,
    /// and active transfer continuity.
    ///
    /// Per `docs/designs/32-workstation-mode.md §3`, expanding to
    /// [`PresentationTarget::Desktop`] never expands an existing audience's view
    /// automatically: when any viewer is attached, the controller must supply an
    /// explicit [`ViewerSharingDecision`] that either disconnects all viewers or
    /// explicitly reauthorizes every currently attached viewer.
    pub fn switch_presentation(
        &mut self,
        controller: &Attachment,
        target: PresentationTarget,
        viewer_decision: Option<ViewerSharingDecision>,
    ) -> Result<PresentationSwitch, Refusal> {
        self.validate_attachment(controller)?;
        if controller.role != Role::Control {
            return Err(Refusal::NotPermitted);
        }
        if target == self.presentation_target {
            return Ok(PresentationSwitch {
                target,
                presentation: controller.presentation,
                disconnected_viewers: Vec::new(),
                effects: Effects::default(),
            });
        }

        let live_viewers: Vec<(AttachmentId, String)> = self
            .attachments
            .values()
            .filter(|a| a.role == Role::Viewer)
            .map(|a| (a.id, a.device.clone()))
            .collect();

        let mut disconnected_viewers = Vec::new();
        if target == PresentationTarget::Desktop && !live_viewers.is_empty() {
            match viewer_decision {
                None => return Err(Refusal::SharingDecisionRequired),
                Some(ViewerSharingDecision::DisconnectViewers) => {
                    for (id, device) in &live_viewers {
                        let removed = self.remove_device(device);
                        if let Some(disconnected) = removed.disconnect {
                            debug_assert_eq!(disconnected, *id);
                            disconnected_viewers.push(disconnected);
                        }
                    }
                }
                Some(ViewerSharingDecision::ReauthorizeViewers(approved)) => {
                    for (id, device) in &live_viewers {
                        if !approved.contains(device) {
                            return Err(Refusal::SharingDecisionRequired);
                        }
                        let viewer = self
                            .attachments
                            .get(id)
                            .ok_or(Refusal::SharingDecisionRequired)?;
                        self.validate_attachment(viewer)?;
                    }
                }
            }
        }

        self.transfers.resume_binding = Some(Uuid::new_v4());
        self.presentation_target = target;
        self.queued.clear();
        Ok(PresentationSwitch {
            target,
            presentation: controller.presentation,
            disconnected_viewers,
            effects: Effects {
                release_input: true,
                clear_frames: true,
                ..Effects::default()
            },
        })
    }

    /// Re-check an attachment before media or input I/O. Stale tokens and lost permissions fail.
    pub fn validate_attachment(&self, attachment: &Attachment) -> Result<(), Refusal> {
        self.require_active()?;
        let stored = self
            .attachments
            .get(&attachment.id)
            .ok_or(Refusal::StaleAttachment)?;
        if stored != attachment || attachment.generation != self.generation {
            return Err(Refusal::StaleAttachment);
        }
        if !stored.viewer_current() {
            return Err(Refusal::NotGranted);
        }
        let permissions = self
            .grants
            .get(&attachment.device)
            .ok_or(Refusal::NotGranted)?;
        if attachment.path == AccessPath::Wan && !permissions.wan {
            return Err(Refusal::WanNotGranted);
        }
        match attachment.role {
            Role::Viewer => {
                if !permissions.can_view(attachment.presentation) {
                    return Err(Refusal::NotPermitted);
                }
            }
            Role::Control => {
                if !permissions.can_control(attachment.presentation) {
                    return Err(Refusal::NotPermitted);
                }
                let owner = self.owner.as_ref().ok_or(Refusal::StaleAttachment)?;
                if owner.device != attachment.device
                    || owner.attachment != attachment.id
                    || attachment.input_generation != Some(owner.input_generation)
                {
                    return Err(Refusal::StaleAttachment);
                }
            }
        }
        Ok(())
    }

    /// Validate a presentation frame against the attachment's granted shared presentation scope.
    /// Viewer attachments never receive secure prompts.
    pub fn validate_presentation_frame(
        &self,
        attachment: &Attachment,
        frame: &PresentationFrame,
    ) -> Result<(), Refusal> {
        self.validate_attachment(attachment)?;
        if frame.presentation != attachment.presentation {
            return Err(Refusal::PresentationMismatch);
        }
        if frame.secure_prompt && attachment.role == Role::Viewer {
            return Err(Refusal::SecurePromptHidden);
        }
        Ok(())
    }

    /// Queue an action tied to an attachment, owner input generation and permission snapshot.
    pub fn queue(
        &mut self,
        attachment: &Attachment,
        kind: ActionKind,
    ) -> Result<ActionId, Refusal> {
        self.validate_attachment(attachment)?;
        if attachment.role != Role::Control {
            return Err(Refusal::NotPermitted);
        }
        let permissions = self
            .grants
            .get(&attachment.device)
            .ok_or(Refusal::NotGranted)?;
        if !allows_action(permissions, kind) {
            return Err(Refusal::NotPermitted);
        }
        if self.queued.len() >= MAX_PENDING_ACTIONS {
            return Err(Refusal::QueueFull);
        }
        let id = ActionId(attachment.id, self.next_action);
        self.next_action = self.next_action.checked_add(1).ok_or(Refusal::QueueFull)?;
        self.queued.insert(id, kind);
        Ok(id)
    }

    /// Consume an authorization exactly once at the worker's delivery boundary.
    /// Retired packets cannot invalidate another owner's routes. For a live action
    /// the provider must supply a fresh observation, including for held input and
    /// each block of playback or microphone data. Apply cleanup before returning
    /// to the worker loop if revalidation fails.
    pub fn dispatch(
        &mut self,
        id: ActionId,
        observation: Option<&IsolationEvidence>,
    ) -> Result<ActionKind, (Refusal, Effects)> {
        let kind = self.take_action(id)?;
        self.recheck_isolation(observation)
            .map_err(|(_, cleanup)| (Refusal::IsolationLost, cleanup))?;
        Ok(kind)
    }

    fn take_action(&mut self, id: ActionId) -> Result<ActionKind, (Refusal, Effects)> {
        let stale = (Refusal::StaleAction, Effects::default());
        let kind = self.queued.remove(&id).ok_or(stale)?;
        let attachment = self.attachments.get(&id.0).ok_or(stale)?;
        if attachment.role != Role::Control
            || self.validate_attachment(attachment).is_err()
            || !self
                .grants
                .get(&attachment.device)
                .is_some_and(|p| allows_action(p, kind))
        {
            return Err(stale);
        }
        Ok(kind)
    }

    /// Fence a device after a network change. The device must reauthenticate and attach again;
    /// moving to WAN without the WAN grant is refused after fencing.
    pub fn recheck_access(
        &mut self,
        device: &str,
        path: AccessPath,
    ) -> (Effects, Result<(), Refusal>) {
        let phase_refusal = match self.phase {
            Phase::Active if self.isolation.is_some() => None,
            Phase::Active | Phase::Blocked => Some(Refusal::IsolationLost),
            Phase::Detached | Phase::Ended => Some(Refusal::NotActive),
        };
        let active = self.attachments.values().find(|a| a.device == device);
        let result = if let Some(refusal) = phase_refusal {
            Err(refusal)
        } else if active.is_some_and(|a| !a.viewer_current()) {
            Err(Refusal::NotGranted)
        } else {
            match self.grants.get(device) {
                None => Err(Refusal::NotGranted),
                Some(permissions) => {
                    let permitted = match active.map(|a| (a.role, a.presentation)) {
                        Some((Role::Control, presentation)) => {
                            permissions.can_control(presentation)
                        }
                        Some((Role::Viewer, presentation)) => permissions.can_view(presentation),
                        None => permissions.viewer.is_some(),
                    };
                    if !permitted {
                        Err(Refusal::NotPermitted)
                    } else if path == AccessPath::Wan && !permissions.wan {
                        Err(Refusal::WanNotGranted)
                    } else {
                        Ok(())
                    }
                }
            }
        };
        // Report the reason from the original grant. Removing the device
        // also consumes any one-visit view permission.
        (self.remove_device(device), result)
    }

    /// Disconnect a device. Its grant stays for a later resume; work keeps running for viewers.
    pub fn disconnect(&mut self, device: &str) -> Effects {
        self.remove_device(device)
    }

    /// A presenter who leaves live viewers behind leaves their existing
    /// presentation in place. A new presenter still needs full admission.
    pub fn shared_presentation(&self) -> Option<PresentationId> {
        let (_, presentation) = self.shared_after_disconnect?;
        (self.phase == Phase::Active && self.owner.is_none() && self.has_viewer(presentation))
            .then_some(presentation)
    }

    fn has_viewer(&self, presentation: PresentationId) -> bool {
        self.attachments.values().any(|a| {
            a.role == Role::Viewer
                && a.presentation == presentation
                && self.validate_attachment(a).is_ok()
        })
    }

    fn accepts_publisher(&self, id: AttachmentId, presentation: PresentationId) -> bool {
        match self.owner.as_ref() {
            Some(owner) => {
                owner.attachment == id
                    && self.attachments.get(&id).is_some_and(|a| {
                        a.presentation == presentation && self.validate_attachment(a).is_ok()
                    })
            }
            None => {
                self.shared_after_disconnect == Some((id, presentation))
                    && self.has_viewer(presentation)
            }
        }
    }

    /// Disconnect every device (last-device detach). Work stays running and can resume later.
    pub fn detach(&mut self) -> Effects {
        if self.phase != Phase::Active {
            return Effects::default();
        }
        let mut effects = Effects::default();
        self.detach_phase(&mut effects);
        effects
    }

    /// Rejected observations also retire their sequence numbers. Otherwise a
    /// delayed good sample from before a route loss could resume the station.
    fn check_sample(&mut self, evidence: &IsolationEvidence) -> Result<(), IsolationLoss> {
        if evidence.sample <= self.last_sample {
            return Err(IsolationLoss::StaleEvidence);
        }
        self.last_sample = evidence.sample;
        self.isolation
            .as_mut()
            .ok_or(IsolationLoss::IncompleteSession)?
            .revalidate_in_place(evidence)
    }

    /// Check a provider observation before continuing delivery. An unreadable
    /// route, stale observation or changed binding retires every attachment,
    /// including spectators. An observation can never auto-resume work.
    pub fn recheck_isolation(
        &mut self,
        evidence: Option<&IsolationEvidence>,
    ) -> Result<(), (IsolationLoss, Effects)> {
        if !matches!(self.phase, Phase::Active | Phase::Detached) {
            return Err((IsolationLoss::IncompleteSession, Effects::default()));
        }
        let result = evidence
            .ok_or(IsolationLoss::IncompleteSession)
            .and_then(|sample| self.check_sample(sample));
        match result {
            Ok(()) => Ok(()),
            Err(reason) => Err((reason, self.isolation_lost())),
        }
    }

    /// Resume a detached workstation after revalidating fresh evidence for the same identity.
    pub fn resume(&mut self, evidence: &IsolationEvidence) -> Result<(), Refusal> {
        if self.phase != Phase::Detached {
            return Err(Refusal::NotDetached);
        }
        if self.locked && self.lock_policy == LockPolicy::DisconnectOnLock {
            return Err(Refusal::NotPermitted);
        }
        if self.check_sample(evidence).is_err() {
            let mut effects = Effects::default();
            self.block(&mut effects);
            return Err(Refusal::IsolationLost);
        }
        self.phase = Phase::Active;
        Ok(())
    }

    /// Isolation loss (worker crash, session change, failed boundary check): block all media and
    /// input, including viewers, and require fresh evidence and fresh authorization to recover.
    pub fn isolation_lost(&mut self) -> Effects {
        if !matches!(self.phase, Phase::Active | Phase::Detached) {
            return Effects::default();
        }
        let mut effects = Effects::default();
        self.block(&mut effects);
        effects
    }

    /// Recover a blocked workstation only with fresh complete isolation evidence. Grants survive,
    /// but every attachment and queued action must be created again.
    pub fn recover(&mut self, evidence: &IsolationEvidence) -> Result<(), Refusal> {
        if self.phase != Phase::Blocked {
            return Err(Refusal::NotBlocked);
        }
        if self.locked && self.lock_policy == LockPolicy::DisconnectOnLock {
            return Err(Refusal::NotPermitted);
        }
        // A different account, session, logon, worker or desktop must not inherit grants.
        if self.check_sample(evidence).is_err() {
            return Err(Refusal::IsolationLost);
        }
        self.generation += 1;
        self.phase = Phase::Active;
        Ok(())
    }

    /// Record an observed console unlock. This never changes the Windows lock state.
    pub fn on_local_unlock(&mut self) {
        self.locked = false;
    }

    /// Apply the local lock policy with fresh sampling evidence. The PC is never unlocked;
    /// stale, changed or unverified boundaries block both directions immediately.
    pub fn on_local_lock(&mut self, evidence: &IsolationEvidence) -> LockResult {
        if self.phase == Phase::Ended {
            return LockResult {
                outcome: LockOutcome::Ended,
                effects: Effects::default(),
            };
        }
        self.locked = true;
        if self.check_sample(evidence).is_err() {
            let effects = if matches!(self.phase, Phase::Active | Phase::Detached) {
                let mut effects = Effects::default();
                self.block(&mut effects);
                effects
            } else {
                Effects::default()
            };
            return LockResult {
                outcome: LockOutcome::Blocked,
                effects,
            };
        }
        match self.phase {
            Phase::Active => match self.lock_policy {
                LockPolicy::DisconnectOnLock => {
                    let mut effects = Effects::default();
                    self.detach_phase(&mut effects);
                    LockResult {
                        outcome: LockOutcome::Detached,
                        effects,
                    }
                }
                LockPolicy::ContinueIfVerified => LockResult {
                    outcome: LockOutcome::Continued,
                    effects: Effects::default(),
                },
            },
            Phase::Detached => LockResult {
                outcome: LockOutcome::Detached,
                effects: Effects::default(),
            },
            Phase::Blocked => LockResult {
                outcome: LockOutcome::Blocked,
                effects: Effects::default(),
            },
            Phase::Ended => unreachable!(),
        }
    }

    /// End the workstation generation and invalidate everything attached to it.
    pub fn end(&mut self) -> Effects {
        if self.phase == Phase::Ended {
            return Effects::default();
        }
        self.attachments.clear();
        self.owner = None;
        self.queued.clear();
        self.input_generation += 1;
        self.generation += 1;
        self.revoke_all();
        self.isolation = None;
        self.phase = Phase::Ended;
        Effects::all()
    }

    fn require_active(&self) -> Result<(), Refusal> {
        match self.phase {
            Phase::Active if self.isolation.is_some() => Ok(()),
            Phase::Active | Phase::Blocked => Err(Refusal::IsolationLost),
            Phase::Detached | Phase::Ended => Err(Refusal::NotActive),
        }
    }

    fn make_attachment(
        &mut self,
        device: &str,
        role: Role,
        path: AccessPath,
        presentation: PresentationId,
        input_generation: Option<u64>,
    ) -> Attachment {
        let id = AttachmentId(Uuid::new_v4());
        Attachment {
            id,
            device: device.to_string(),
            role,
            path,
            presentation,
            generation: self.generation,
            input_generation,
            viewer: None,
        }
    }

    fn remove_device(&mut self, device: &str) -> Effects {
        let mut effects = Effects {
            disconnect: self
                .attachments
                .values()
                .find(|a| a.device == device)
                .map(|a| a.id),
            ..Effects::default()
        };
        let was_owner = self
            .owner
            .as_ref()
            .is_some_and(|owner| owner.device == device);
        if effects.disconnect.is_none() && !was_owner {
            return effects;
        }
        if was_owner {
            self.shared_after_disconnect = effects
                .disconnect
                .and_then(|id| self.attachments.get(&id).map(|a| (id, a.presentation)));
        }
        effects.clear_frames = effects.disconnect.is_some();
        // An invitation is scoped to one attachment. It cannot authorize
        // a later visit even when the device still has a saved view grant.
        if effects
            .disconnect
            .is_some_and(|id| self.attachments[&id].viewer.is_some())
        {
            self.grants.remove(device);
        }
        self.attachments
            .retain(|_, attachment| attachment.device != device);
        if self
            .shared_after_disconnect
            .is_some_and(|(_, scope)| !self.has_viewer(scope))
        {
            self.shared_after_disconnect = None;
            effects.stop_media = true;
        }
        if was_owner {
            self.owner = None;
            self.input_generation += 1;
            self.queued.clear();
            effects.release_input = true;
            effects.close_channels = true;
            effects.detach_peripherals = true;
        }
        if self.phase == Phase::Active && self.attachments.is_empty() {
            self.detach_phase(&mut effects);
        }
        effects
    }

    fn clear_recipients(&mut self) {
        for member in self.attachments.values().filter(|a| a.viewer.is_some()) {
            self.grants.remove(&member.device);
        }
        self.attachments.clear();
        self.shared_after_disconnect = None;
    }

    fn detach_phase(&mut self, effects: &mut Effects) {
        self.clear_recipients();
        self.owner = None;
        self.queued.clear();
        self.input_generation += 1;
        self.generation += 1;
        self.phase = Phase::Detached;
        let disconnect = effects.disconnect;
        *effects = Effects::all();
        effects.disconnect = disconnect;
    }

    fn block(&mut self, effects: &mut Effects) {
        self.clear_recipients();
        self.transfers = TransferHistory::default();
        self.owner = None;
        self.queued.clear();
        self.input_generation += 1;
        self.generation += 1;
        // Retain the identity for comparison only. No live operations are allowed in this phase.
        self.phase = Phase::Blocked;
        *effects = Effects::all();
    }
}

fn allows_action(permissions: &Permissions, kind: ActionKind) -> bool {
    permissions.controls_any_presentation()
        && match kind {
            ActionKind::Input => true,
            ActionKind::Terminal => permissions.terminal,
            ActionKind::ClipboardRead => permissions.clipboard_read,
            ActionKind::ClipboardWrite => permissions.clipboard_write,
            ActionKind::FilesRead => permissions.files_read,
            ActionKind::FilesWrite => permissions.files_write,
            ActionKind::Notification => permissions.notifications,
            ActionKind::Peripheral(class) => permissions.allows_peripheral(class),
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn presentation() -> PresentationId {
        PresentationId(Uuid::from_u128(1))
    }

    fn other_presentation() -> PresentationId {
        PresentationId(Uuid::from_u128(2))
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

    fn evidence_at(sample: u64) -> IsolationEvidence {
        IsolationEvidence {
            sample,
            session: SessionEvidence {
                target: identity(),
                target_active: true,
                console_session_id: 1,
                console_account: "S-1-5-21-1000".into(),
                console_active: true,
            },
            media: MediaBoundary {
                display_lease: 13,
                audio_lease: 11,
                display_bound: true,
                audio_bound: true,
            },
            input: InputBoundary {
                desktop_lease: 12,
                targets_worker: true,
                console_isolated: true,
                supported: true,
            },
            clipboard: ClipboardBoundary {
                clipboard_lease: 14,
                isolated: true,
            },
            device: DeviceBoundary {
                device_lease: 15,
                isolated: true,
            },
        }
    }

    fn evidence() -> IsolationEvidence {
        evidence_at(1)
    }

    fn started(policy: LockPolicy) -> Workstation {
        Workstation::start(evidence().verify().unwrap(), policy)
    }

    fn grant(workstation: &mut Workstation, device: &str, permissions: Permissions) {
        workstation.grant(device, permissions);
    }

    fn control_grant() -> Permissions {
        Permissions {
            viewer: Some(presentation()),
            control: true,
            ..Permissions::default()
        }
    }

    fn viewer_grant() -> Permissions {
        Permissions {
            viewer: Some(presentation()),
            ..Permissions::default()
        }
    }

    #[test]
    fn dispatch_requires_fresh_route_evidence_even_after_queue_authorization() {
        let playback = ActionKind::Peripheral(PeripheralClass::Playback);
        let mic = ActionKind::Peripheral(PeripheralClass::Microphone);
        for kind in [ActionKind::Input, playback, mic] {
            let mut ws = started(LockPolicy::DisconnectOnLock);
            let mut permissions = control_grant();
            permissions
                .allow_peripheral(PeripheralClass::Playback)
                .allow_peripheral(PeripheralClass::Microphone);
            ws.grant("device", permissions);
            let owner = ws
                .admit("device", Role::Control, AccessPath::Lan, presentation())
                .unwrap();
            let first = ws.queue(&owner, kind).unwrap();
            let second = ws.queue(&owner, kind).unwrap();
            let other = ws.queue(&owner, ActionKind::Input).unwrap();
            assert_eq!(ws.dispatch(first, Some(&evidence_at(2))), Ok(kind));
            // A replay of an already consumed ID cannot interrupt a live owner.
            assert_eq!(
                ws.dispatch(first, None),
                Err((Refusal::StaleAction, Effects::default()))
            );
            assert_eq!(ws.phase(), Phase::Active);
            let mut sample = evidence_at(3);
            sample.input.desktop_lease += 1;
            let observation = match kind {
                ActionKind::Input => Some(&sample),
                ActionKind::Peripheral(PeripheralClass::Playback) => Some(&evidence_at(2)),
                _ => None,
            };
            let (reason, effects) = ws.dispatch(second, observation).unwrap_err();
            assert_eq!(reason, Refusal::IsolationLost);
            assert!(effects.stop_media && effects.detach_peripherals && effects.release_input);
            assert_eq!(ws.phase(), Phase::Blocked);
            assert_eq!(
                ws.dispatch(other, None),
                Err((Refusal::StaleAction, Effects::default()))
            );
        }
    }

    #[test]
    fn route_loss_fences_all_live_attachments_and_prevents_replaying_a_good_sample() {
        let mut cases = vec![None];
        for change in 0..9 {
            let mut observed = evidence_at(5);
            match change {
                0 => observed.media.audio_lease += 1,
                1 => observed.input.desktop_lease += 1,
                2 => observed.media.audio_bound = false,
                3 => observed.input.console_isolated = false,
                4 => observed.session.target_active = false,
                5 => observed.media.display_lease += 1,
                6 => observed.clipboard.clipboard_lease += 1,
                7 => observed.device.device_lease += 1,
                _ => observed.media.display_bound = false,
            }
            cases.push(Some(observed));
        }
        for sample in cases {
            let mut ws = started(LockPolicy::ContinueIfVerified);
            ws.grant("owner", control_grant());
            ws.grant("guest", viewer_grant());
            let owner = ws
                .admit("owner", Role::Control, AccessPath::Lan, presentation())
                .unwrap();
            let guest = ws
                .admit("guest", Role::Viewer, AccessPath::Lan, presentation())
                .unwrap();
            let input = ws.queue(&owner, ActionKind::Input).unwrap();
            ws.recheck_isolation(Some(&evidence_at(2))).unwrap();
            let (_, cleanup) = ws.recheck_isolation(sample.as_ref()).unwrap_err();
            assert_eq!(cleanup, Effects::all());
            assert_eq!(ws.phase(), Phase::Blocked);
            assert!(ws.validate_attachment(&owner).is_err());
            assert!(ws.validate_attachment(&guest).is_err());
            assert_eq!(
                ws.dispatch(input, None),
                Err((Refusal::StaleAction, Effects::default()))
            );
            if sample.is_some() {
                assert_eq!(ws.recover(&evidence_at(4)), Err(Refusal::IsolationLost));
                assert_eq!(ws.recover(&evidence_at(5)), Err(Refusal::IsolationLost));
            }
            ws.recover(&evidence_at(6)).unwrap();
            assert_eq!(ws.owner(), None);
            assert!(ws.validate_attachment(&owner).is_err());
        }
    }

    #[test]
    fn a_replaced_route_cannot_inherit_the_original_grants_even_after_recovery() {
        for boundary in 0..3 {
            let mut observed = evidence_at(2);
            let (lease, expected) = match boundary {
                0 => (
                    &mut observed.media.display_lease,
                    IsolationLoss::MediaBoundaryUnverified,
                ),
                1 => (
                    &mut observed.clipboard.clipboard_lease,
                    IsolationLoss::ClipboardBoundaryUnverified,
                ),
                _ => (
                    &mut observed.device.device_lease,
                    IsolationLoss::DeviceBoundaryUnverified,
                ),
            };
            *lease = 0;
            assert_eq!(observed.verify(), Err(expected));
            let mut changed = evidence_at(3);
            match boundary {
                0 => changed.media.display_lease += 1,
                1 => changed.clipboard.clipboard_lease += 1,
                _ => changed.device.device_lease += 1,
            }
            assert_eq!(
                evidence().verify().unwrap().revalidate(&changed),
                Err(IsolationLoss::RouteChanged)
            );
            let mut ws = started(LockPolicy::ContinueIfVerified);
            ws.grant("device", control_grant());
            ws.detach();
            assert_eq!(ws.resume(&changed), Err(Refusal::IsolationLost));
            changed.sample += 1;
            assert_eq!(ws.recover(&changed), Err(Refusal::IsolationLost));
            assert_eq!(ws.phase(), Phase::Blocked);
            ws.recover(&evidence_at(5)).unwrap();
            assert!(ws.owner().is_none());
        }
    }

    #[test]
    fn routes_must_be_known_and_cannot_be_substituted_on_resume_or_recovery() {
        let mut invalid = evidence();
        invalid.media.audio_lease = 0;
        assert_eq!(
            invalid.verify(),
            Err(IsolationLoss::MediaBoundaryUnverified)
        );
        invalid = evidence();
        invalid.input.desktop_lease = 0;
        assert_eq!(
            invalid.verify(),
            Err(IsolationLoss::InputBoundaryUnverified)
        );
        let mut ws = started(LockPolicy::ContinueIfVerified);
        ws.detach();
        let mut swapped = evidence_at(2);
        swapped.media.audio_lease += 1;
        assert_eq!(ws.resume(&swapped), Err(Refusal::IsolationLost));
        let mut switched = evidence_at(3);
        switched.input.desktop_lease += 1;
        assert_eq!(ws.recover(&switched), Err(Refusal::IsolationLost));
        assert_eq!(ws.phase(), Phase::Blocked);
    }

    #[test]
    fn session_evidence_is_not_media_or_input_isolation() {
        let valid = evidence();
        let session = valid.session.verify().unwrap();
        assert_eq!(session.identity().session_id, 2);
        assert!(matches!(
            session.clone().bind(
                MediaBoundary {
                    display_lease: 13,
                    audio_lease: 11,
                    display_bound: true,
                    audio_bound: false,
                },
                valid.input,
                valid.clipboard,
                valid.device,
                valid.sample,
            ),
            Err(IsolationLoss::MediaBoundaryUnverified)
        ));
        assert!(matches!(
            session.clone().bind(
                valid.media,
                InputBoundary {
                    desktop_lease: 12,
                    targets_worker: true,
                    console_isolated: false,
                    supported: true,
                },
                valid.clipboard,
                valid.device,
                valid.sample,
            ),
            Err(IsolationLoss::InputBoundaryUnverified)
        ));
        assert!(matches!(
            session.clone().bind(
                valid.media,
                valid.input,
                ClipboardBoundary {
                    isolated: false,
                    ..valid.clipboard
                },
                valid.device,
                valid.sample,
            ),
            Err(IsolationLoss::ClipboardBoundaryUnverified)
        ));
        assert!(matches!(
            session.clone().bind(
                valid.media,
                valid.input,
                valid.clipboard,
                DeviceBoundary {
                    isolated: false,
                    ..valid.device
                },
                valid.sample,
            ),
            Err(IsolationLoss::DeviceBoundaryUnverified)
        ));
        assert!(
            session
                .clone()
                .bind(
                    valid.media,
                    valid.input,
                    valid.clipboard,
                    valid.device,
                    valid.sample,
                )
                .is_ok()
        );

        let mut same_session = valid.clone();
        same_session.session.target = SessionIdentity {
            session_id: 1,
            ..identity()
        };
        assert_eq!(
            same_session.verify().unwrap_err(),
            IsolationLoss::SameSessionAsConsole
        );

        let mut other_account = valid.clone();
        other_account.session.target.account = "S-1-5-21-2000".into();
        assert_eq!(
            other_account.verify().unwrap_err(),
            IsolationLoss::DifferentAccount
        );

        let mut inactive = valid.clone();
        inactive.session.target_active = false;
        assert_eq!(
            inactive.verify().unwrap_err(),
            IsolationLoss::TargetInactive
        );

        let mut no_console = valid.clone();
        no_console.session.console_active = false;
        assert_eq!(
            no_console.verify().unwrap_err(),
            IsolationLoss::ConsoleInactive
        );

        let mut no_logon = valid.clone();
        no_logon.session.target.logon_id = 0;
        assert_eq!(
            no_logon.verify().unwrap_err(),
            IsolationLoss::IncompleteSession
        );
        let mut no_desktop = valid.clone();
        no_desktop.session.target.desktop = " ".into();
        assert_eq!(
            no_desktop.verify().unwrap_err(),
            IsolationLoss::IncompleteSession
        );
        let mut no_sample = valid.clone();
        no_sample.sample = 0;
        assert_eq!(
            no_sample.verify().unwrap_err(),
            IsolationLoss::StaleEvidence
        );

        let mut changed_worker = evidence_at(2);
        changed_worker.session.target.worker_pid += 1;
        let isolation = valid.verify().unwrap();
        assert_eq!(
            isolation.revalidate(&changed_worker).unwrap_err(),
            IsolationLoss::IdentityChanged
        );
        let mut changed_created = evidence_at(2);
        changed_created.session.target.worker_created += 1;
        assert_eq!(
            isolation.revalidate(&changed_created).unwrap_err(),
            IsolationLoss::IdentityChanged
        );
        let mut changed_logon = evidence_at(2);
        changed_logon.session.target.logon_id += 1;
        assert_eq!(
            isolation.revalidate(&changed_logon).unwrap_err(),
            IsolationLoss::IdentityChanged
        );
        let mut changed_desktop = evidence_at(2);
        changed_desktop.session.target.desktop = "WinSta0\\Other".into();
        assert_eq!(
            isolation.revalidate(&changed_desktop).unwrap_err(),
            IsolationLoss::IdentityChanged
        );
        let mut changed_provider = evidence_at(2);
        changed_provider.session.target.provider = "other".into();
        assert_eq!(
            isolation.revalidate(&changed_provider).unwrap_err(),
            IsolationLoss::IdentityChanged
        );

        assert_eq!(
            isolation.revalidate(&evidence()).unwrap_err(),
            IsolationLoss::StaleEvidence
        );
        let fresh = isolation.revalidate(&evidence_at(2)).unwrap();
        assert_eq!(fresh.sample(), 2);
        assert_eq!(
            fresh.revalidate(&evidence_at(2)).unwrap_err(),
            IsolationLoss::StaleEvidence
        );
        assert!(fresh.revalidate(&evidence_at(3)).is_ok());
    }

    #[test]
    fn devices_start_without_access_and_viewers_cannot_act() {
        let mut workstation = started(LockPolicy::DisconnectOnLock);
        assert_eq!(
            workstation.admit("tablet", Role::Viewer, AccessPath::Lan, presentation()),
            Err(Refusal::NotGranted)
        );

        grant(&mut workstation, "phone", viewer_grant());
        let viewer = workstation
            .admit("phone", Role::Viewer, AccessPath::Lan, presentation())
            .unwrap();
        assert!(workstation.validate_attachment(&viewer).is_ok());
        assert_eq!(
            workstation.admit("phone", Role::Control, AccessPath::Lan, presentation()),
            Err(Refusal::NotPermitted)
        );
        assert_eq!(
            workstation
                .handoff_control(&viewer, "phone", AccessPath::Lan, presentation(), |_| true),
            Err(Refusal::NotPermitted)
        );
        for action in [
            ActionKind::Input,
            ActionKind::Terminal,
            ActionKind::Peripheral(PeripheralClass::Usb),
        ] {
            assert_eq!(
                workstation.queue(&viewer, action),
                Err(Refusal::NotPermitted)
            );
        }

        // Terminal or peripheral bits do not turn a viewer into a controller.
        grant(
            &mut workstation,
            "phone",
            Permissions {
                viewer: Some(presentation()),
                terminal: true,
                peripherals: BTreeSet::from([PeripheralClass::Usb]),
                ..Permissions::default()
            },
        );
        assert_eq!(
            workstation.queue(&viewer, ActionKind::Terminal),
            Err(Refusal::NotPermitted)
        );
        // Lost viewer permission invalidates the viewer's live attachment.
        grant(&mut workstation, "phone", Permissions::default());
        assert!(workstation.validate_attachment(&viewer).is_err());
        assert_eq!(workstation.phase(), Phase::Detached);
    }

    #[test]
    fn explicit_grants_scope_wan_peripherals_and_terminal() {
        let mut workstation = started(LockPolicy::DisconnectOnLock);
        grant(&mut workstation, "laptop", control_grant());
        assert_eq!(
            workstation.admit("laptop", Role::Control, AccessPath::Wan, presentation()),
            Err(Refusal::WanNotGranted)
        );
        let attachment = workstation
            .admit("laptop", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        assert_eq!(
            workstation.queue(&attachment, ActionKind::Terminal),
            Err(Refusal::NotPermitted)
        );
        assert_eq!(
            workstation.queue(&attachment, ActionKind::Peripheral(PeripheralClass::Usb)),
            Err(Refusal::NotPermitted)
        );
        let input = workstation.queue(&attachment, ActionKind::Input).unwrap();
        assert_eq!(
            workstation.dispatch(input, Some(&evidence_at(workstation.last_sample + 1))),
            Ok(ActionKind::Input)
        );

        let mut permissions = control_grant();
        permissions.terminal = true;
        permissions
            .allow_peripheral(PeripheralClass::Usb)
            .allow_peripheral(PeripheralClass::Microphone);
        permissions.wan = true;
        grant(&mut workstation, "laptop", permissions);
        let terminal = workstation
            .queue(&attachment, ActionKind::Terminal)
            .unwrap();
        assert_eq!(
            workstation.dispatch(terminal, Some(&evidence_at(workstation.last_sample + 1))),
            Ok(ActionKind::Terminal)
        );
        let usb = workstation
            .queue(&attachment, ActionKind::Peripheral(PeripheralClass::Usb))
            .unwrap();
        assert_eq!(
            workstation.dispatch(usb, Some(&evidence_at(workstation.last_sample + 1))),
            Ok(ActionKind::Peripheral(PeripheralClass::Usb))
        );
        assert_eq!(
            workstation.queue(&attachment, ActionKind::Peripheral(PeripheralClass::Webcam)),
            Err(Refusal::NotPermitted)
        );

        assert_eq!(
            workstation.admit("laptop", Role::Control, AccessPath::Lan, presentation()),
            Err(Refusal::AlreadyAttached)
        );
        // A second device on WAN still needs its own WAN grant.
        grant(&mut workstation, "phone", control_grant());
        assert_eq!(
            workstation.admit("phone", Role::Viewer, AccessPath::Wan, presentation()),
            Err(Refusal::WanNotGranted)
        );
        let mut phone = control_grant();
        phone.wan = true;
        grant(&mut workstation, "phone", phone);
        let phone_viewer = workstation
            .admit("phone", Role::Viewer, AccessPath::Wan, presentation())
            .unwrap();
        assert!(workstation.validate_attachment(&phone_viewer).is_ok());
    }

    #[test]
    fn handoff_has_one_owner_and_fences_stale_attachments_and_actions() {
        let mut workstation = started(LockPolicy::DisconnectOnLock);
        grant(&mut workstation, "laptop", control_grant());
        grant(&mut workstation, "tablet", control_grant());
        grant(&mut workstation, "phone", control_grant());
        let laptop = workstation
            .admit("laptop", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        let stale_action = workstation.queue(&laptop, ActionKind::Input).unwrap();
        let tablet_viewer = workstation
            .admit("tablet", Role::Viewer, AccessPath::Lan, presentation())
            .unwrap();

        // A failed handoff before revocation leaves the old owner in control.
        let teardown_called = Cell::new(false);
        assert_eq!(
            workstation.handoff_control(&laptop, "phone", AccessPath::Wan, presentation(), |_| {
                teardown_called.set(true);
                true
            },),
            Err(Refusal::WanNotGranted)
        );
        assert!(!teardown_called.get());
        assert_eq!(workstation.owner(), Some("laptop"));
        assert!(workstation.validate_attachment(&laptop).is_ok());

        let handoff = workstation
            .handoff_control(
                &laptop,
                "tablet",
                AccessPath::Lan,
                presentation(),
                |effects| {
                    assert!(effects.release_input);
                    assert!(effects.detach_peripherals);
                    assert!(effects.close_channels);
                    assert_eq!(effects.disconnect, Some(laptop.id));
                    assert_eq!(effects.replaced_viewer, Some(tablet_viewer.id));
                    assert!(effects.clear_frames);
                    assert!(!effects.stop_media);
                    true
                },
            )
            .unwrap();
        assert_eq!(workstation.owner(), Some("tablet"));
        assert!(handoff.effects.release_input);
        assert!(handoff.effects.detach_peripherals);
        assert!(!handoff.effects.stop_media);
        assert_eq!(handoff.attachment.role, Role::Control);
        assert!(workstation.validate_attachment(&handoff.attachment).is_ok());

        // Both the previous control token and the target's old viewer token are stale.
        assert_eq!(
            workstation.validate_attachment(&laptop),
            Err(Refusal::StaleAttachment)
        );
        assert_eq!(
            workstation.validate_attachment(&tablet_viewer),
            Err(Refusal::StaleAttachment)
        );
        assert_eq!(
            workstation.dispatch(stale_action, None),
            Err((Refusal::StaleAction, Effects::default()))
        );

        let fresh = workstation
            .queue(&handoff.attachment, ActionKind::Input)
            .unwrap();
        assert_eq!(
            workstation.dispatch(fresh, Some(&evidence_at(workstation.last_sample + 1))),
            Ok(ActionKind::Input)
        );
        assert_eq!(
            workstation.admit("laptop", Role::Control, AccessPath::Lan, presentation()),
            Err(Refusal::Owned)
        );
    }

    #[test]
    fn handoff_teardown_failure_blocks_and_invalidates_all_tokens() {
        let mut workstation = started(LockPolicy::DisconnectOnLock);
        grant(&mut workstation, "laptop", control_grant());
        grant(&mut workstation, "tablet", control_grant());
        grant(&mut workstation, "phone", control_grant());
        let laptop = workstation
            .admit("laptop", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        let action = workstation.queue(&laptop, ActionKind::Input).unwrap();
        let tablet_viewer = workstation
            .admit("tablet", Role::Viewer, AccessPath::Lan, presentation())
            .unwrap();
        let phone_viewer = workstation
            .admit("phone", Role::Viewer, AccessPath::Lan, presentation())
            .unwrap();

        let mut cleanup = Vec::new();
        let result = workstation.handoff_control(
            &laptop,
            "tablet",
            AccessPath::Lan,
            presentation(),
            |effects| {
                cleanup.push(effects);
                false
            },
        );
        assert_eq!(cleanup.len(), 2);
        assert!(
            cleanup[0].release_input && cleanup[0].detach_peripherals && cleanup[0].close_channels
        );
        assert_eq!(cleanup[0].disconnect, Some(laptop.id));
        assert_eq!(cleanup[0].replaced_viewer, Some(tablet_viewer.id));
        assert_eq!(cleanup[1], Effects::all());
        assert_eq!(result, Err(Refusal::IsolationLost));
        assert_eq!(workstation.phase(), Phase::Blocked);
        assert_eq!(workstation.owner(), None);
        assert_eq!(workstation.attachments().count(), 0);
        assert!(workstation.isolation().is_none());
        assert!(workstation.validate_attachment(&laptop).is_err());
        assert!(workstation.validate_attachment(&tablet_viewer).is_err());
        assert!(workstation.validate_attachment(&phone_viewer).is_err());
        assert_eq!(
            workstation.dispatch(action, None),
            Err((Refusal::StaleAction, Effects::default()))
        );
        assert_eq!(
            workstation.admit("tablet", Role::Control, AccessPath::Lan, presentation()),
            Err(Refusal::IsolationLost)
        );
    }

    #[test]
    fn resume_binding_survives_detach_only_for_uninterrupted_ownership() {
        let mut work = started(LockPolicy::DisconnectOnLock);
        let mut access = control_grant();
        access.files_read = true;
        grant(&mut work, "laptop", access.clone());
        let attach = |w: &mut Workstation| {
            w.admit("laptop", Role::Control, AccessPath::Lan, presentation())
                .unwrap()
        };
        let original = attach(&mut work);
        let binding = work.resume_binding(&original).unwrap();
        assert_eq!(binding.len(), 32);
        assert!(!format!("{work:?}").contains(&binding));
        work.disconnect("laptop");
        assert!(work.resume_binding(&original).is_none());
        work.resume(&evidence_at(2)).unwrap();
        let next = attach(&mut work);
        assert_eq!(next.generation, original.generation + 1);
        assert!(work.resume_binding(&next).as_ref() == Some(&binding));
        assert!(work.resume_binding(&original).is_none());

        grant(&mut work, "laptop", control_grant());
        grant(&mut work, "laptop", access);
        let regranted = work.resume_binding(&next).unwrap();
        assert!(regranted != binding);
        grant(&mut work, "watcher", viewer_grant());
        let viewer = work
            .admit("watcher", Role::Viewer, AccessPath::Lan, presentation())
            .unwrap();
        assert!(work.resume_binding(&viewer).is_none());
        work.switch_presentation(
            &next,
            PresentationTarget::Desktop,
            Some(ViewerSharingDecision::DisconnectViewers),
        )
        .unwrap();
        let switched = work.resume_binding(&next).unwrap();
        assert!(switched != regranted);
        work.switch_presentation(&next, PresentationTarget::Desktop, None)
            .unwrap();
        assert!(work.resume_binding(&next).as_ref() == Some(&switched));
        work.revoke("laptop");
        assert!(work.resume_binding(&next).is_none());
    }

    #[test]
    fn disconnect_and_detach_invalidate_tokens_and_require_resume() {
        let mut workstation = started(LockPolicy::DisconnectOnLock);
        grant(&mut workstation, "laptop", control_grant());
        let attachment = workstation
            .admit("laptop", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        let action = workstation.queue(&attachment, ActionKind::Input).unwrap();

        let effects = workstation.disconnect("laptop");
        assert_eq!(workstation.phase(), Phase::Detached);
        assert_eq!(workstation.owner(), None);
        assert!(effects.stop_media);
        assert!(effects.release_input);
        assert!(effects.detach_peripherals);
        assert!(effects.clear_frames);
        assert!(workstation.validate_attachment(&attachment).is_err());
        assert_eq!(
            workstation.dispatch(action, None),
            Err((Refusal::StaleAction, Effects::default()))
        );
        assert_eq!(
            workstation.admit("laptop", Role::Control, AccessPath::Lan, presentation()),
            Err(Refusal::NotActive)
        );

        // Resuming revalidates the worker and old tokens stay invalid.
        let mut changed = evidence_at(2);
        changed.session.target.session_id = 3;
        assert_eq!(workstation.resume(&changed), Err(Refusal::IsolationLost));
        assert_eq!(workstation.phase(), Phase::Blocked);
        assert_eq!(workstation.recover(&evidence_at(3)), Ok(()));
        assert_eq!(workstation.phase(), Phase::Active);
        assert!(workstation.validate_attachment(&attachment).is_err());
        assert_eq!(
            workstation.dispatch(action, None),
            Err((Refusal::StaleAction, Effects::default()))
        );

        let fresh = workstation
            .admit("laptop", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        assert_ne!(fresh.id, attachment.id);
        let action = workstation.queue(&fresh, ActionKind::Input).unwrap();
        assert!(workstation.detach().stop_media);
        assert_eq!(workstation.phase(), Phase::Detached);
        assert!(workstation.validate_attachment(&fresh).is_err());
        assert_eq!(
            workstation.dispatch(action, None),
            Err((Refusal::StaleAction, Effects::default()))
        );
        assert_eq!(workstation.resume(&evidence_at(4)), Ok(()));
        assert_eq!(workstation.phase(), Phase::Active);
        assert!(workstation.validate_attachment(&fresh).is_err());
        assert_eq!(
            workstation.dispatch(action, None),
            Err((Refusal::StaleAction, Effects::default()))
        );
    }

    #[test]
    fn revocation_does_not_promote_viewers_or_leave_old_work() {
        let mut workstation = started(LockPolicy::DisconnectOnLock);
        grant(&mut workstation, "laptop", control_grant());
        grant(&mut workstation, "phone", viewer_grant());
        let laptop = workstation
            .admit("laptop", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        let viewer = workstation
            .admit("phone", Role::Viewer, AccessPath::Lan, presentation())
            .unwrap();
        let action = workstation.queue(&laptop, ActionKind::Input).unwrap();

        let effects = workstation.revoke("laptop");
        assert_eq!(workstation.phase(), Phase::Active);
        assert_eq!(workstation.owner(), None);
        assert!(effects.release_input);
        assert!(effects.detach_peripherals);
        assert!(effects.clear_frames);
        assert!(!effects.stop_media);
        assert!(workstation.validate_attachment(&laptop).is_err());
        assert_eq!(
            workstation.dispatch(action, None),
            Err((Refusal::StaleAction, Effects::default()))
        );
        // The explicit viewer keeps watching, but is not promoted to owner.
        assert!(workstation.validate_attachment(&viewer).is_ok());
        assert_eq!(workstation.owner(), None);
        assert_eq!(
            workstation.queue(&viewer, ActionKind::Input),
            Err(Refusal::NotPermitted)
        );
        assert_eq!(
            workstation.admit("phone", Role::Control, AccessPath::Lan, presentation()),
            Err(Refusal::NotPermitted)
        );
        // A failed handoff after revocation leaves zero owners, never the viewer.
        assert_eq!(
            workstation
                .handoff_control(&viewer, "phone", AccessPath::Lan, presentation(), |_| true),
            Err(Refusal::NotPermitted)
        );
        assert_eq!(workstation.owner(), None);

        let effects = workstation.release_control();
        assert!(effects.is_empty());

        let effects = workstation.revoke("phone");
        assert_eq!(workstation.phase(), Phase::Detached);
        assert!(effects.stop_media);
        assert!(effects.clear_frames);
        assert!(workstation.validate_attachment(&viewer).is_err());
        assert_eq!(
            workstation.admit("laptop", Role::Control, AccessPath::Lan, presentation()),
            Err(Refusal::NotActive)
        );
    }

    #[test]
    fn isolation_loss_blocks_viewers_too_until_fresh_evidence() {
        let mut workstation = started(LockPolicy::ContinueIfVerified);
        grant(&mut workstation, "laptop", control_grant());
        grant(&mut workstation, "phone", viewer_grant());
        let laptop = workstation
            .admit("laptop", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        let viewer = workstation
            .admit("phone", Role::Viewer, AccessPath::Lan, presentation())
            .unwrap();
        let action = workstation.queue(&laptop, ActionKind::Input).unwrap();

        let effects = workstation.isolation_lost();
        assert_eq!(workstation.phase(), Phase::Blocked);
        assert_eq!(effects, Effects::all());
        assert!(workstation.owner().is_none());
        assert!(workstation.isolation().is_none());
        assert!(workstation.validate_attachment(&laptop).is_err());
        assert!(workstation.validate_attachment(&viewer).is_err());
        assert_eq!(
            workstation.dispatch(action, None),
            Err((Refusal::StaleAction, Effects::default()))
        );
        assert_eq!(
            workstation.admit("phone", Role::Viewer, AccessPath::Lan, presentation()),
            Err(Refusal::IsolationLost)
        );
        assert_eq!(
            workstation.admit("laptop", Role::Control, AccessPath::Lan, presentation()),
            Err(Refusal::IsolationLost)
        );

        let mut invalid = evidence_at(2);
        invalid.media.audio_bound = false;
        assert_eq!(workstation.recover(&invalid), Err(Refusal::IsolationLost));
        assert_eq!(workstation.phase(), Phase::Blocked);

        let mut invalid_clipboard = evidence_at(3);
        invalid_clipboard.clipboard.isolated = false;
        assert_eq!(
            workstation.recover(&invalid_clipboard),
            Err(Refusal::IsolationLost)
        );
        let mut invalid_devices = evidence_at(4);
        invalid_devices.device.isolated = false;
        assert_eq!(
            workstation.recover(&invalid_devices),
            Err(Refusal::IsolationLost)
        );
        assert_eq!(workstation.phase(), Phase::Blocked);

        assert_eq!(workstation.recover(&evidence_at(5)), Ok(()));
        assert_eq!(workstation.phase(), Phase::Active);
        // No old attachment revives; fresh explicit attach is required.
        assert!(workstation.validate_attachment(&viewer).is_err());
        assert!(workstation.validate_attachment(&laptop).is_err());
        assert_eq!(workstation.owner(), None);
        let fresh_viewer = workstation
            .admit("phone", Role::Viewer, AccessPath::Lan, presentation())
            .unwrap();
        assert!(workstation.validate_attachment(&fresh_viewer).is_ok());
        assert_eq!(workstation.owner(), None);
    }

    #[test]
    fn local_lock_disconnects_or_continues_only_when_boundary_survives() {
        let mut disconnect_policy = started(LockPolicy::DisconnectOnLock);
        grant(&mut disconnect_policy, "laptop", control_grant());
        let attached = disconnect_policy
            .admit("laptop", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        let lock = disconnect_policy.on_local_lock(&evidence_at(2));
        assert_eq!(lock.outcome, LockOutcome::Detached);
        assert!(lock.effects.stop_media);
        assert!(lock.effects.clear_frames);
        assert_eq!(disconnect_policy.phase(), Phase::Detached);
        assert!(disconnect_policy.validate_attachment(&attached).is_err());

        let mut continue_policy = started(LockPolicy::ContinueIfVerified);
        grant(&mut continue_policy, "laptop", control_grant());
        let attached = continue_policy
            .admit("laptop", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        let lock = continue_policy.on_local_lock(&evidence_at(2));
        assert_eq!(lock.outcome, LockOutcome::Continued);
        assert!(lock.effects.is_empty());
        assert_eq!(continue_policy.phase(), Phase::Active);
        assert!(continue_policy.validate_attachment(&attached).is_ok());
        assert_eq!(continue_policy.owner(), Some("laptop"));

        // Uncertain boundary blocks under either policy, including viewers.
        grant(&mut continue_policy, "phone", viewer_grant());
        let viewer = continue_policy
            .admit("phone", Role::Viewer, AccessPath::Lan, presentation())
            .unwrap();
        let mut uncertain = evidence_at(3);
        uncertain.media.display_bound = false;
        let lock = continue_policy.on_local_lock(&uncertain);
        assert_eq!(lock.outcome, LockOutcome::Blocked);
        assert_eq!(lock.effects, Effects::all());
        assert_eq!(continue_policy.phase(), Phase::Blocked);
        assert!(continue_policy.validate_attachment(&attached).is_err());
        assert!(continue_policy.validate_attachment(&viewer).is_err());
    }

    #[test]
    fn lock_requires_fresh_evidence_and_monotonic_samples() {
        let mut ws = started(LockPolicy::ContinueIfVerified);
        grant(&mut ws, "laptop", control_grant());
        let attached = ws
            .admit("laptop", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        let lock = ws.on_local_lock(&evidence());
        assert_eq!(lock.outcome, LockOutcome::Blocked);
        assert_eq!(lock.effects, Effects::all());
        assert_eq!(ws.phase(), Phase::Blocked);
        assert!(ws.validate_attachment(&attached).is_err());

        let mut changed = started(LockPolicy::ContinueIfVerified);
        grant(&mut changed, "laptop", control_grant());
        let attached = changed
            .admit("laptop", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        let mut identity_changed = evidence_at(2);
        identity_changed.session.target.logon_id += 1;
        let lock = changed.on_local_lock(&identity_changed);
        assert_eq!(lock.outcome, LockOutcome::Blocked);
        assert_eq!(changed.phase(), Phase::Blocked);
        assert!(changed.validate_attachment(&attached).is_err());

        let mut continued = started(LockPolicy::ContinueIfVerified);
        grant(&mut continued, "laptop", control_grant());
        let attached = continued
            .admit("laptop", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        assert_eq!(
            continued.on_local_lock(&evidence_at(2)).outcome,
            LockOutcome::Continued
        );
        assert!(continued.validate_attachment(&attached).is_ok());
        let replay = continued.on_local_lock(&evidence_at(2));
        assert_eq!(replay.outcome, LockOutcome::Blocked);
        assert_eq!(continued.phase(), Phase::Blocked);
        assert!(continued.validate_attachment(&attached).is_err());
    }

    #[test]
    fn monotonic_sampling_is_enforced_across_resume_and_recovery() {
        let mut ws = started(LockPolicy::DisconnectOnLock);
        grant(&mut ws, "laptop", control_grant());
        ws.admit("laptop", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        ws.detach();
        assert_eq!(ws.resume(&evidence()), Err(Refusal::IsolationLost));
        assert_eq!(ws.phase(), Phase::Blocked);

        assert_eq!(ws.recover(&evidence()), Err(Refusal::IsolationLost));
        assert_eq!(ws.phase(), Phase::Blocked);
        assert_eq!(ws.recover(&evidence_at(2)), Ok(()));
        assert_eq!(ws.phase(), Phase::Active);

        ws.detach();
        assert_eq!(ws.resume(&evidence_at(2)), Err(Refusal::IsolationLost));
        assert_eq!(ws.phase(), Phase::Blocked);
        assert_eq!(ws.recover(&evidence_at(3)), Ok(()));
        assert_eq!(ws.phase(), Phase::Active);
        assert_eq!(
            ws.admit("laptop", Role::Control, AccessPath::Lan, presentation())
                .unwrap()
                .role,
            Role::Control
        );
    }

    #[test]
    fn permission_loss_and_network_roam_invalidate_immediately() {
        let mut workstation = started(LockPolicy::DisconnectOnLock);
        let mut permissions = control_grant();
        permissions.terminal = true;
        permissions.allow_peripheral(PeripheralClass::Usb);
        grant(&mut workstation, "laptop", permissions);
        let attachment = workstation
            .admit("laptop", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        let terminal = workstation
            .queue(&attachment, ActionKind::Terminal)
            .unwrap();
        let peripheral = workstation
            .queue(&attachment, ActionKind::Peripheral(PeripheralClass::Usb))
            .unwrap();
        let input = workstation.queue(&attachment, ActionKind::Input).unwrap();

        // Removing terminal and one peripheral class drops only those queued actions.
        let effects = workstation.grant("laptop", control_grant());
        assert!(effects.detach_peripherals);
        assert!(!effects.release_input);
        assert!(workstation.validate_attachment(&attachment).is_ok());
        assert_eq!(
            workstation.dispatch(terminal, None),
            Err((Refusal::StaleAction, Effects::default()))
        );
        assert_eq!(
            workstation.dispatch(peripheral, None),
            Err((Refusal::StaleAction, Effects::default()))
        );
        assert_eq!(
            workstation.dispatch(input, Some(&evidence_at(workstation.last_sample + 1))),
            Ok(ActionKind::Input)
        );

        // A roam fences the old path; WAN without a grant is refused after fencing.
        let input = workstation.queue(&attachment, ActionKind::Input).unwrap();
        let (cleanup, result) = workstation.recheck_access("laptop", AccessPath::Wan);
        assert!(cleanup.release_input && cleanup.close_channels && cleanup.detach_peripherals);
        assert_eq!(result, Err(Refusal::WanNotGranted));
        assert_eq!(workstation.phase(), Phase::Detached);
        assert_eq!(workstation.owner(), None);
        assert!(workstation.validate_attachment(&attachment).is_err());
        assert_eq!(
            workstation.dispatch(input, None),
            Err((Refusal::StaleAction, Effects::default()))
        );
        // The authorized input consumed observation 2 before roaming.
        assert_eq!(workstation.resume(&evidence_at(3)), Ok(()));

        let mut wan = control_grant();
        wan.wan = true;
        grant(&mut workstation, "laptop", wan);
        let attached = workstation
            .admit("laptop", Role::Control, AccessPath::Wan, presentation())
            .unwrap();
        assert!(workstation.validate_attachment(&attached).is_ok());

        // Losing the WAN permission fences the live WAN attachment immediately.
        let effects = workstation.grant("laptop", control_grant());
        assert!(effects.release_input);
        assert!(effects.detach_peripherals);
        assert_eq!(workstation.phase(), Phase::Detached);
        assert_eq!(workstation.owner(), None);
        assert!(workstation.validate_attachment(&attached).is_err());
    }

    #[test]
    fn recheck_access_rejects_inactive_phases_and_stripped_permissions() {
        let mut active = started(LockPolicy::DisconnectOnLock);
        grant(&mut active, "phone", viewer_grant());
        let phone = active
            .admit("phone", Role::Viewer, AccessPath::Lan, presentation())
            .unwrap();
        grant(
            &mut active,
            "tablet",
            Permissions {
                viewer: Some(presentation()),
                ..Permissions::default()
            },
        );
        let tablet = active
            .admit("tablet", Role::Viewer, AccessPath::Lan, presentation())
            .unwrap();
        // Stripping viewer permission invalidates the attachment; a later recheck rejects it.
        grant(&mut active, "phone", Permissions::default());
        assert!(active.validate_attachment(&phone).is_err());
        let (cleanup, result) = active.recheck_access("phone", AccessPath::Lan);
        assert!(cleanup.is_empty());
        assert_eq!(result, Err(Refusal::NotPermitted));
        assert_eq!(active.phase(), Phase::Active);
        assert!(active.validate_attachment(&tablet).is_ok());

        let (cleanup, result) = active.recheck_access("tablet", AccessPath::Lan);
        assert_eq!(cleanup.disconnect, Some(tablet.id));
        assert_eq!(result, Ok(()));

        let mut blocked = started(LockPolicy::DisconnectOnLock);
        grant(&mut blocked, "phone", viewer_grant());
        blocked.isolation_lost();
        let (cleanup, result) = blocked.recheck_access("phone", AccessPath::Lan);
        assert!(cleanup.is_empty());
        assert_eq!(result, Err(Refusal::IsolationLost));

        let mut ended = started(LockPolicy::DisconnectOnLock);
        grant(&mut ended, "phone", viewer_grant());
        ended.end();
        let (cleanup, result) = ended.recheck_access("phone", AccessPath::Lan);
        assert!(cleanup.is_empty());
        assert_eq!(result, Err(Refusal::NotActive));
    }

    #[test]
    fn viewer_permission_scope_is_specific_and_hides_secure_prompts() {
        let mut ws = started(LockPolicy::DisconnectOnLock);
        let pres = presentation();
        let other = other_presentation();
        grant(&mut ws, "phone", viewer_grant());
        assert_eq!(
            ws.admit("phone", Role::Viewer, AccessPath::Lan, other),
            Err(Refusal::NotPermitted)
        );
        let viewer = ws
            .admit("phone", Role::Viewer, AccessPath::Lan, pres)
            .unwrap();
        assert_eq!(viewer.presentation, pres);

        let frame = PresentationFrame {
            presentation: pres,
            secure_prompt: false,
        };
        assert_eq!(ws.validate_presentation_frame(&viewer, &frame), Ok(()));
        let wrong = PresentationFrame {
            presentation: other,
            secure_prompt: false,
        };
        assert_eq!(
            ws.validate_presentation_frame(&viewer, &wrong),
            Err(Refusal::PresentationMismatch)
        );
        let secure = PresentationFrame {
            presentation: pres,
            secure_prompt: true,
        };
        assert_eq!(
            ws.validate_presentation_frame(&viewer, &secure),
            Err(Refusal::SecurePromptHidden)
        );

        grant(&mut ws, "laptop", control_grant());
        let control = ws
            .admit("laptop", Role::Control, AccessPath::Lan, pres)
            .unwrap();
        assert_eq!(ws.validate_presentation_frame(&control, &secure), Ok(()));
        assert_eq!(
            ws.validate_presentation_frame(&control, &wrong),
            Err(Refusal::PresentationMismatch)
        );

        // Switching the shared presentation requires an explicit new scope.
        let effects = ws.grant(
            "phone",
            Permissions {
                viewer: Some(other),
                ..Permissions::default()
            },
        );
        assert_eq!(effects.disconnect, Some(viewer.id));
        assert_eq!(
            ws.validate_attachment(&viewer),
            Err(Refusal::StaleAttachment)
        );
        assert_eq!(
            ws.admit("phone", Role::Viewer, AccessPath::Lan, other)
                .unwrap()
                .presentation,
            other
        );
    }

    #[test]
    fn separate_incarnations_never_accept_old_handles() {
        let mut a = started(LockPolicy::DisconnectOnLock);
        let mut b = started(LockPolicy::DisconnectOnLock);
        let open = |ws: &mut Workstation| {
            ws.grant("device", control_grant());
            let owner = ws
                .admit("device", Role::Control, AccessPath::Lan, presentation())
                .unwrap();
            let input = ws.queue(&owner, ActionKind::Input).unwrap();
            (owner, input)
        };
        let (old, pending) = open(&mut a);
        let (current, action) = open(&mut b);
        assert_eq!(b.validate_attachment(&old), Err(Refusal::StaleAttachment));
        assert_eq!(
            b.dispatch(pending, None),
            Err((Refusal::StaleAction, Effects::default()))
        );
        assert_eq!(
            b.handoff_control(&old, "device", AccessPath::Lan, presentation(), |_| true),
            Err(Refusal::StaleAttachment)
        );
        assert_eq!(b.validate_attachment(&current), Ok(()));
        assert_eq!(
            b.dispatch(action, Some(&evidence_at(b.last_sample + 1))),
            Ok(ActionKind::Input)
        );
        assert_eq!(
            b.dispatch(action, None),
            Err((Refusal::StaleAction, Effects::default()))
        );
    }

    #[test]
    fn blocked_workstation_does_not_transfer_grants_to_a_different_identity() {
        let mut ws = started(LockPolicy::DisconnectOnLock);
        ws.grant("device", control_grant());
        ws.isolation_lost();
        let mut other = evidence_at(2);
        other.session.console_account = "another".into();
        other.session.target.account = "another".into();
        assert_eq!(ws.recover(&other), Err(Refusal::IsolationLost));
        let mut other = evidence_at(3);
        other.session.console_session_id += 8;
        assert_eq!(ws.recover(&other), Err(Refusal::IsolationLost));
        let mut other = evidence_at(4);
        other.session.target.worker_created += 1;
        assert_eq!(ws.recover(&other), Err(Refusal::IsolationLost));
        let mut other = evidence_at(5);
        other.session.target.logon_id += 1;
        assert_eq!(ws.recover(&other), Err(Refusal::IsolationLost));
        let mut other = evidence_at(6);
        other.session.target.desktop = "WinSta0\\Other".into();
        assert_eq!(ws.recover(&other), Err(Refusal::IsolationLost));
        assert_eq!(ws.phase(), Phase::Blocked);
        assert_eq!(ws.recover(&evidence_at(7)), Ok(()));
        for id in [0, u32::MAX] {
            let mut invalid = evidence();
            invalid.session.target.session_id = id;
            assert_eq!(invalid.verify(), Err(IsolationLoss::IncompleteSession));
            let mut invalid = evidence();
            invalid.session.console_session_id = id;
            assert_eq!(invalid.verify(), Err(IsolationLoss::IncompleteSession));
        }
    }

    #[test]
    fn lock_prevents_resume_and_recovery_until_an_observed_unlock() {
        let mut ws = started(LockPolicy::DisconnectOnLock);
        assert_eq!(
            ws.on_local_lock(&evidence_at(2)).outcome,
            LockOutcome::Detached
        );
        assert_eq!(ws.resume(&evidence_at(3)), Err(Refusal::NotPermitted));
        ws.isolation_lost();
        assert_eq!(ws.recover(&evidence_at(3)), Err(Refusal::NotPermitted));
        ws.on_local_unlock();
        assert_eq!(ws.recover(&evidence_at(3)), Ok(()));
    }

    #[test]
    fn stored_grants_bind_only_requested_directions_to_one_presentation() {
        let mut grant = access::Grant {
            view: true,
            control: true,
            files_read: true,
            clipboard_write: true,
            playback: true,
            ..Default::default()
        };
        let bind =
            |grant: &access::Grant| Permissions::unattended(grant, AccessPath::Lan, presentation());
        assert_eq!(
            Permissions::unattended(&grant, AccessPath::Wan, presentation()),
            Err(Refusal::WanNotGranted)
        );
        let p = bind(&grant).unwrap();
        assert!(!p.can_control(PresentationId::new()));
        let mut ws = started(LockPolicy::DisconnectOnLock);
        ws.grant("device", p);
        let owner = ws
            .admit("device", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        for kind in [
            ActionKind::ClipboardRead,
            ActionKind::FilesWrite,
            ActionKind::Notification,
            ActionKind::Terminal,
            ActionKind::Peripheral(PeripheralClass::Microphone),
        ] {
            assert_eq!(ws.queue(&owner, kind), Err(Refusal::NotPermitted));
        }
        let retained = ws.queue(&owner, ActionKind::FilesRead).unwrap();
        let revoked = ws.queue(&owner, ActionKind::ClipboardWrite).unwrap();
        grant.clipboard_write = false;
        assert!(ws.grant("device", bind(&grant).unwrap()).close_channels);
        grant.clipboard_write = true;
        ws.grant("device", bind(&grant).unwrap());
        assert_eq!(
            ws.dispatch(revoked, None),
            Err((Refusal::StaleAction, Effects::default()))
        );
        assert_eq!(
            ws.dispatch(retained, Some(&evidence_at(2))),
            Ok(ActionKind::FilesRead)
        );
        grant.control = false;
        let viewer = bind(&grant).unwrap();
        assert!(!viewer.files_read && !viewer.clipboard_write && viewer.peripherals.is_empty());
        grant.require_approval = true;
        assert_eq!(bind(&grant), Err(Refusal::NotPermitted));
        assert_eq!(bind(&access::Grant::default()), Err(Refusal::NotPermitted));
    }

    #[test]
    fn sharing_revocations_stop_channels_and_drop_queued_access_before_regrant() {
        let mut ws = started(LockPolicy::DisconnectOnLock);
        ws.grant("device", control_grant());
        let owner = ws
            .admit("device", Role::Control, AccessPath::Lan, presentation())
            .unwrap();
        let share = Permissions {
            files_read: true,
            files_write: true,
            clipboard_read: true,
            clipboard_write: true,
            notifications: true,
            ..control_grant()
        };
        for kind in [
            ActionKind::ClipboardRead,
            ActionKind::ClipboardWrite,
            ActionKind::FilesRead,
            ActionKind::FilesWrite,
            ActionKind::Notification,
        ] {
            ws.grant("device", control_grant());
            assert_eq!(ws.queue(&owner, kind), Err(Refusal::NotPermitted));
            ws.grant("device", share.clone());
            let pending = ws.queue(&owner, kind).unwrap();
            assert!(ws.grant("device", control_grant()).close_channels);
            ws.grant("device", share.clone());
            assert_eq!(
                ws.dispatch(pending, None),
                Err((Refusal::StaleAction, Effects::default()))
            );
        }
        for _ in 0..MAX_PENDING_ACTIONS {
            ws.queue(&owner, ActionKind::Input).unwrap();
        }
        assert_eq!(ws.queue(&owner, ActionKind::Input), Err(Refusal::QueueFull));
    }

    #[test]
    fn switching_to_desktop_requires_explicit_viewer_sharing_decision_and_preserves_session() {
        let mut ws = started(LockPolicy::DisconnectOnLock);
        let scope = presentation();
        ws.grant(
            "owner",
            Permissions {
                files_read: true,
                ..control_grant()
            },
        );
        let owner = ws
            .admit("owner", Role::Control, AccessPath::Lan, scope)
            .unwrap();
        let initial_gen = ws.generation();
        let initial_continuity = ws.action_continuity(&owner, ActionKind::FilesRead).unwrap();
        assert_eq!(ws.presentation_target(), PresentationTarget::Apps);

        // No viewers attached: switching Apps -> Desktop -> Apps succeeds and clears input/frames.
        let queued = ws.queue(&owner, ActionKind::Input).unwrap();
        let to_desktop = ws
            .switch_presentation(&owner, PresentationTarget::Desktop, None)
            .unwrap();
        assert_eq!(to_desktop.target, PresentationTarget::Desktop);
        assert!(to_desktop.disconnected_viewers.is_empty());
        assert!(to_desktop.effects.release_input && to_desktop.effects.clear_frames);
        assert!(!to_desktop.effects.stop_media && !to_desktop.effects.close_channels);
        assert_eq!(ws.presentation_target(), PresentationTarget::Desktop);
        assert_eq!(ws.generation(), initial_gen);
        assert_eq!(
            ws.action_continuity(&owner, ActionKind::FilesRead).unwrap(),
            initial_continuity
        );
        assert_eq!(
            ws.dispatch(queued, None),
            Err((Refusal::StaleAction, Effects::default()))
        );
        // No-op switch to same target produces empty effects.
        let noop = ws
            .switch_presentation(&owner, PresentationTarget::Desktop, None)
            .unwrap();
        assert!(noop.effects.is_empty());

        // Switch back to Apps before attaching viewers.
        let back_apps = ws
            .switch_presentation(&owner, PresentationTarget::Apps, None)
            .unwrap();
        assert_eq!(back_apps.target, PresentationTarget::Apps);
        assert_eq!(ws.presentation_target(), PresentationTarget::Apps);

        // Admit two viewers; viewers cannot switch presentation.
        ws.grant("viewer-a", viewer_grant());
        ws.grant("viewer-b", viewer_grant());
        let viewer_a = ws
            .admit("viewer-a", Role::Viewer, AccessPath::Lan, scope)
            .unwrap();
        let viewer_b = ws
            .admit("viewer-b", Role::Viewer, AccessPath::Lan, scope)
            .unwrap();
        assert_eq!(
            ws.switch_presentation(&viewer_a, PresentationTarget::Desktop, None),
            Err(Refusal::NotPermitted)
        );

        // Expanding to Desktop without a sharing decision is refused cleanly.
        assert_eq!(
            ws.switch_presentation(&owner, PresentationTarget::Desktop, None),
            Err(Refusal::SharingDecisionRequired)
        );
        assert_eq!(ws.presentation_target(), PresentationTarget::Apps);
        assert!(ws.validate_attachment(&viewer_a).is_ok());
        assert!(ws.validate_attachment(&viewer_b).is_ok());

        // Partial viewer reauthorization (missing viewer-b) is refused cleanly.
        let partial = BTreeSet::from(["viewer-a".to_owned()]);
        assert_eq!(
            ws.switch_presentation(
                &owner,
                PresentationTarget::Desktop,
                Some(ViewerSharingDecision::ReauthorizeViewers(partial)),
            ),
            Err(Refusal::SharingDecisionRequired)
        );
        assert_eq!(ws.presentation_target(), PresentationTarget::Apps);

        // Explicit reauthorization of ALL live viewers succeeds and keeps them attached.
        let all = BTreeSet::from(["viewer-a".to_owned(), "viewer-b".to_owned()]);
        let reauth = ws
            .switch_presentation(
                &owner,
                PresentationTarget::Desktop,
                Some(ViewerSharingDecision::ReauthorizeViewers(all)),
            )
            .unwrap();
        assert_eq!(reauth.target, PresentationTarget::Desktop);
        assert!(reauth.disconnected_viewers.is_empty());
        assert!(ws.validate_attachment(&viewer_a).is_ok());
        assert!(ws.validate_attachment(&viewer_b).is_ok());

        // Switch Desktop -> Apps preserves both viewers, then switch Apps -> Desktop with DisconnectViewers.
        ws.switch_presentation(&owner, PresentationTarget::Apps, None)
            .unwrap();
        assert!(ws.validate_attachment(&viewer_a).is_ok());
        assert!(ws.validate_attachment(&viewer_b).is_ok());

        let disconnected = ws
            .switch_presentation(
                &owner,
                PresentationTarget::Desktop,
                Some(ViewerSharingDecision::DisconnectViewers),
            )
            .unwrap();
        assert_eq!(disconnected.disconnected_viewers.len(), 2);
        assert!(disconnected.disconnected_viewers.contains(&viewer_a.id));
        assert!(disconnected.disconnected_viewers.contains(&viewer_b.id));
        assert!(ws.validate_attachment(&viewer_a).is_err());
        assert!(ws.validate_attachment(&viewer_b).is_err());
        assert!(ws.validate_attachment(&owner).is_ok());
        assert_eq!(ws.owner(), Some("owner"));
        assert_eq!(ws.presentation_target(), PresentationTarget::Desktop);
    }

    #[test]
    fn attachment_viewer_current_immediately_reflects_grant_edit_and_revocation() {
        let dir = std::env::temp_dir().join(format!("rl-ws-viewer-current-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = access::AccessStore::new(&dir);
        let viewer_client = crate::state::Client {
            name: "Viewer".into(),
            cert: crate::test_cert(0),
            uuid: "viewer-device".into(),
            perm: crate::native::VIEW,
            enabled: true,
            extra: BTreeMap::new(),
        };
        let clients = [viewer_client.clone()];
        let snap = store.snapshot(&clients).unwrap();
        let entry_id = snap.devices[0].id.clone();
        let snap = store
            .update(
                &clients,
                access::Update::Grant {
                    expected_revision: snap.revision,
                    id: entry_id.clone(),
                    grant: access::Grant::view_only(),
                },
            )
            .unwrap();
        let permit = store
            .viewer_evidence(&clients, &viewer_client, AccessPath::Lan)
            .unwrap()
            .into_permit();

        let mut ws = started(LockPolicy::DisconnectOnLock);
        let scope = presentation();
        ws.grant("owner", control_grant());
        let owner = ws
            .admit("owner", Role::Control, AccessPath::Lan, scope)
            .unwrap();
        assert!(owner.viewer_current());

        ws.grant("viewer-device", viewer_grant());
        let viewer = ws
            .admit_member(
                "viewer-device",
                Role::Viewer,
                AccessPath::Lan,
                scope,
                Some(permit),
            )
            .unwrap();
        assert!(viewer.viewer_current());

        // Even a same-value grant edit rotates the grant ID and immediately invalidates the live permit.
        let snap = store
            .update(
                &clients,
                access::Update::Grant {
                    expected_revision: snap.revision,
                    id: entry_id.clone(),
                    grant: access::Grant::view_only(),
                },
            )
            .unwrap();
        assert!(!viewer.viewer_current());

        // Re-admit with fresh permit, then revoke the viewer grant completely.
        ws.revoke("viewer-device");
        ws.grant("viewer-device", viewer_grant());
        let fresh_permit = store
            .viewer_evidence(&clients, &viewer_client, AccessPath::Lan)
            .unwrap()
            .into_permit();
        let viewer2 = ws
            .admit_member(
                "viewer-device",
                Role::Viewer,
                AccessPath::Lan,
                scope,
                Some(fresh_permit),
            )
            .unwrap();
        assert!(viewer2.viewer_current());
        let _ = store
            .update(
                &clients,
                access::Update::Grant {
                    expected_revision: snap.revision,
                    id: entry_id,
                    grant: access::Grant::default(),
                },
            )
            .unwrap();
        assert!(!viewer2.viewer_current());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
