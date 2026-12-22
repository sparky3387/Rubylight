//! Pure decision logic and status projection for the Workstation Mode Native
//! API v1 routes (`/api/native/v1/workstation/*`, `docs/native-api.md`).
//!
//! No I/O, no Windows and no coordinator state live here: the functions take
//! the wire request, the caller's live grant evidence and a [`Facts`]
//! projection of the coordinator, and return a verdict or a structured
//! refusal. The host's handlers gather the facts and run this code inside
//! `spawn_blocking`; the rules are unit-tested here.
//!
//! The invariants it encodes:
//!
//! * The caller's Work grants come from the host's live evidence, never from
//!   a launch-time copy; gaming grants never substitute.
//! * `status` and `watch` need only a view grant; every mutation needs
//!   control, `open_terminal` needs the separate `terminal` grant, and
//!   peripheral classes are re-checked against the grant at execution.
//! * `end` and `restart` demand their explicit confirmation flags; a reused
//!   request id must replay, never reapply, and a changed request under the
//!   same id is refused.
//! * Every action names the `expected_generation` and `expected_revision`
//!   the caller last read; a mismatch is refused, never silently applied.
//! * Refusals are structured: a reason plus plain English, with no process,
//!   account, title or filename details.

use std::collections::BTreeMap;

use crate::workstation::{
    PeripheralClass, Phase,
    access::{ControllerAccess, ViewerAccess},
};
use rubylight_native_api::workstation as wire;

/// The caller's effective Work grants, projected from its live access
/// evidence. A viewer's grant always reads `control: false`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallerGrant {
    pub role: wire::WorkRole,
    pub wan: bool,
    pub control: bool,
    pub terminal: bool,
    pub clipboard_read: bool,
    pub clipboard_write: bool,
    pub files_read: bool,
    pub files_write: bool,
    pub notifications: bool,
    /// The PC owner must approve the next attachment before it can act. The
    /// plane redeems approvals; this projection reports it, it never refuses
    /// on it, so an already-approved attachment keeps working.
    pub approval_required: bool,
    pub peripherals: std::collections::BTreeSet<PeripheralClass>,
}

impl CallerGrant {
    /// The grant behind a controller's live `work_access` evidence.
    pub fn control(access: &ControllerAccess) -> Self {
        Self::from_grant(&access.grant, wire::WorkRole::Control)
    }

    /// The grant behind a viewer's live `work_access` evidence.
    pub fn viewer(access: &ViewerAccess) -> Self {
        Self::from_grant(&access.0.grant, wire::WorkRole::Viewer)
    }

    fn from_grant(grant: &crate::workstation::access::Grant, role: wire::WorkRole) -> Self {
        let is_control = grant.control && role == wire::WorkRole::Control;
        let peripherals = [
            (grant.playback, PeripheralClass::Playback),
            (grant.microphone, PeripheralClass::Microphone),
            (grant.webcam, PeripheralClass::Webcam),
            (grant.printer, PeripheralClass::Printer),
            (grant.usb, PeripheralClass::Usb),
            (grant.tablet, PeripheralClass::Tablet),
            // Security keys are controller-only, never granted to viewers or migrated from USB.
            (
                grant.security_key && is_control,
                PeripheralClass::SecurityKey,
            ),
        ]
        .into_iter()
        .filter_map(|(allowed, class)| allowed.then_some(class))
        .collect();
        Self {
            role,
            wan: grant.wan,
            control: is_control,
            terminal: grant.terminal,
            clipboard_read: grant.clipboard_read,
            clipboard_write: grant.clipboard_write,
            files_read: grant.files_read,
            files_write: grant.files_write,
            notifications: grant.notifications,
            approval_required: grant.require_approval,
            peripherals,
        }
    }

    /// May drive mutations: a control grant, never a gaming grant.
    pub fn can_control(&self) -> bool {
        self.control && self.role == wire::WorkRole::Control
    }

    /// May open the terminal: control plus the separate terminal grant.
    pub fn can_use_terminal(&self) -> bool {
        self.can_control() && self.terminal
    }

    /// May use one peripheral class; the plane re-checks this at execution.
    pub fn has_peripheral(&self, class: PeripheralClass) -> bool {
        self.peripherals.contains(&class)
    }

    /// The `status` projection of the caller's own grants.
    pub fn as_status(&self) -> wire::CallerStatus {
        wire::CallerStatus {
            role: self.role,
            wan: self.wan,
            control: self.control,
            terminal: self.terminal,
            clipboard_read: self.clipboard_read,
            clipboard_write: self.clipboard_write,
            files_read: self.files_read,
            files_write: self.files_write,
            notifications: self.notifications,
            approval_required: self.approval_required,
            peripherals: self
                .peripherals
                .iter()
                .copied()
                .map(wire::PeripheralClass::from)
                .collect(),
        }
    }
}

impl From<PeripheralClass> for wire::PeripheralClass {
    fn from(class: PeripheralClass) -> Self {
        match class {
            PeripheralClass::Playback => Self::Playback,
            PeripheralClass::Microphone => Self::Microphone,
            PeripheralClass::Webcam => Self::Webcam,
            PeripheralClass::Printer => Self::Printer,
            PeripheralClass::Usb => Self::Usb,
            PeripheralClass::Tablet => Self::Tablet,
            PeripheralClass::SecurityKey => Self::SecurityKey,
        }
    }
}

/// The coordinator facts a decision needs. The host fills these from its
/// live coordinator, or uses [`Facts::absent`] while no control plane is
/// wired: the projection then answers as the workstation being ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    pub phase: Phase,
    /// The workstation generation; `0` when none has run.
    pub generation: u64,
    /// The current status revision.
    pub revision: u64,
    /// A verified workstation provider is registered, unblocked, and free to admit
    /// (no pending cleanup, dirty idle recovery journal, or in-flight admission).
    pub provider_ready: bool,
    /// The caller holds a live attachment on this access path.
    pub attached: bool,
    /// The caller's attachment is the controller's.
    pub caller_is_controller: bool,
    /// Viewers may keep the session active after the controller leaves.
    pub has_controller: bool,
    pub displays: u32,
    pub apps: u32,
    pub peripherals_attached: u32,
    pub telemetry: Option<wire::Telemetry>,
}

impl Facts {
    /// No workstation has run: the state the projection reports while the
    /// control plane is not wired or nothing was started.
    pub const fn absent() -> Self {
        Self {
            phase: Phase::Ended,
            generation: 0,
            revision: 0,
            provider_ready: false,
            attached: false,
            caller_is_controller: false,
            has_controller: false,
            displays: 0,
            apps: 0,
            peripherals_attached: 0,
            telemetry: None,
        }
    }

    /// Whether a workstation exists that can admit attachments.
    fn running(&self) -> bool {
        matches!(self.phase, Phase::Active | Phase::Detached)
    }
}

/// A structured refusal: a reason plus plain English, no workstation detail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub reason: wire::RefusalReason,
    pub message: String,
}

impl Refusal {
    fn new(reason: wire::RefusalReason, message: &'static str) -> Self {
        Self {
            reason,
            message: message.into(),
        }
    }
}

/// The decision for `POST /workstation/session`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionVerdict {
    /// Authorized: the host mints an attachment ticket for this role.
    Approved { role: wire::WorkRole },
    /// Authorized caller, refused by state or request: a structured reply.
    Refused(Refusal),
}

/// The decision for the other five POST routes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpVerdict {
    Approved,
    Refused(Refusal),
}

/// `POST /workstation/session`: validate the request, check the caller's role
/// and confirmation flags, then the state the caller asserts it saw.
pub fn decide_session(
    request: &wire::SessionRequest,
    caller: &CallerGrant,
    facts: &Facts,
) -> SessionVerdict {
    use wire::SessionAction::*;
    let refuse = |reason, message| SessionVerdict::Refused(Refusal::new(reason, message));
    if let Err(message) = request.validate() {
        return refuse(wire::RefusalReason::InvalidRequest, message);
    }
    let needs_control = matches!(
        request.action,
        Start {} | Resume {} | Handoff {} | Restart { .. } | End { .. } | SwitchPresentation { .. }
    );
    if needs_control && !caller.can_control() {
        return refuse(
            wire::RefusalReason::NotPermitted,
            "This device's Work grant does not allow that action.",
        );
    }
    // Confirmation flags come before any state check: a stray tap must be
    // caught even when the workstation is gone.
    match &request.action {
        Restart { confirm_restart } if !confirm_restart => {
            return refuse(
                wire::RefusalReason::ConfirmRequired,
                "Confirm that you want to restart the workstation. Its apps will stop and start again.",
            );
        }
        End { confirm_end } if !confirm_end => {
            return refuse(
                wire::RefusalReason::ConfirmRequired,
                "Confirm that you want to end the workstation. Unsaved work may be lost.",
            );
        }
        _ => {}
    }
    // The caller must act on the status it last read; a stale baseline is
    // refused, never silently applied.
    if request.expected_generation != facts.generation
        || request.expected_revision != facts.revision
    {
        return refuse(
            wire::RefusalReason::RevisionConflict,
            "The workstation changed since this device last read its status. Refresh and retry.",
        );
    }
    match &request.action {
        Start {} => {
            if facts.phase == Phase::Blocked {
                refuse(
                    wire::RefusalReason::NotActive,
                    "The workstation is blocked until its isolation is re-verified.",
                )
            } else if facts.attached {
                refuse(
                    wire::RefusalReason::AlreadyAttached,
                    "This device already holds a workstation attachment.",
                )
            } else {
                SessionVerdict::Approved {
                    role: wire::WorkRole::Control,
                }
            }
        }
        Resume {} => match facts.phase {
            Phase::Detached | Phase::Active if !facts.attached && !facts.has_controller => {
                SessionVerdict::Approved {
                    role: wire::WorkRole::Control,
                }
            }
            Phase::Active if !facts.attached => refuse(
                wire::RefusalReason::NotPermitted,
                "Another device controls the workstation.",
            ),
            Phase::Active => refuse(
                wire::RefusalReason::AlreadyAttached,
                "This device already holds a workstation attachment.",
            ),
            _ => refuse(
                wire::RefusalReason::NotActive,
                "No workstation is running on this PC.",
            ),
        },
        Watch {} => match facts.phase {
            _ if !facts.running() => refuse(
                wire::RefusalReason::NotActive,
                "No workstation is running on this PC.",
            ),
            _ if facts.attached => refuse(
                wire::RefusalReason::AlreadyAttached,
                "This device already holds a workstation attachment.",
            ),
            _ => SessionVerdict::Approved {
                role: wire::WorkRole::Viewer,
            },
        },
        Handoff {} => {
            if facts.attached && facts.caller_is_controller {
                // Preserve the caller-release form for an attached controller.
                SessionVerdict::Approved {
                    role: wire::WorkRole::Control,
                }
            } else if facts.attached {
                refuse(
                    wire::RefusalReason::NotPermitted,
                    "Only the controller can hand off control.",
                )
            } else if facts.phase != Phase::Active {
                // Continue here is a takeover from another live controller;
                // a detached or ended workstation is resumed or started instead.
                refuse(
                    wire::RefusalReason::NotActive,
                    "No other device controls the workstation.",
                )
            } else {
                // A different paired controller with a live control grant may
                // ask to continue here. The coordinator still reserves one
                // exact handoff, revalidates the target access and requires
                // any configured local approval before releasing the old owner.
                SessionVerdict::Approved {
                    role: wire::WorkRole::Control,
                }
            }
        }
        Disconnect {} => {
            if facts.attached {
                // Ending this device's own visit; the work keeps running.
                SessionVerdict::Approved { role: caller.role }
            } else {
                refuse(
                    wire::RefusalReason::NotActive,
                    "This device holds no workstation attachment.",
                )
            }
        }
        Restart { .. } | End { .. } => {
            if facts.attached && facts.caller_is_controller {
                SessionVerdict::Approved {
                    role: wire::WorkRole::Control,
                }
            } else if facts.attached {
                refuse(
                    wire::RefusalReason::NotPermitted,
                    "Only the controller can end or restart the workstation.",
                )
            } else {
                refuse(
                    wire::RefusalReason::NotActive,
                    "This device holds no workstation attachment.",
                )
            }
        }
        SwitchPresentation { .. } => {
            if facts.phase != Phase::Active {
                refuse(
                    wire::RefusalReason::NotActive,
                    "No active workstation is running on this PC.",
                )
            } else if facts.attached && facts.caller_is_controller {
                SessionVerdict::Approved {
                    role: wire::WorkRole::Control,
                }
            } else if facts.attached {
                refuse(
                    wire::RefusalReason::NotPermitted,
                    "Only the controller can change the workstation presentation.",
                )
            } else {
                refuse(
                    wire::RefusalReason::NotActive,
                    "This device holds no workstation attachment.",
                )
            }
        }
    }
}

/// A shared post-validation gate for the non-session routes: an active or
/// detached workstation, and control where the operation mutates.
fn require_running_and(caller: &CallerGrant, facts: &Facts, control: bool) -> Result<(), Refusal> {
    if control && !caller.can_control() {
        return Err(Refusal::new(
            wire::RefusalReason::NotPermitted,
            "This device's Work grant does not allow that action.",
        ));
    }
    if !facts.running() {
        return Err(Refusal::new(
            wire::RefusalReason::NotActive,
            "No workstation is running on this PC.",
        ));
    }
    Ok(())
}

/// `POST /workstation/viewers`: `list` for either role; `invite` and the
/// exact `remove` of one visit need control.
pub fn decide_viewers(
    request: &wire::ViewersRequest,
    caller: &CallerGrant,
    facts: &Facts,
) -> OpVerdict {
    if let Err(message) = request.validate() {
        return OpVerdict::Refused(Refusal::new(wire::RefusalReason::InvalidRequest, message));
    }
    let control = !matches!(request.operation, wire::ViewersOperation::List {});
    match require_running_and(caller, facts, control) {
        Ok(()) => OpVerdict::Approved,
        Err(refusal) => OpVerdict::Refused(refusal),
    }
}

/// `POST /workstation/displays`: `get` for either role; `apply` and
/// `match_client` need control, and `apply` validates the whole display list
/// against the saved display model and the revision the caller last read.
pub fn decide_displays(
    request: &wire::DisplaysRequest,
    caller: &CallerGrant,
    facts: &Facts,
) -> OpVerdict {
    if let Err(message) = request.validate() {
        return OpVerdict::Refused(Refusal::new(wire::RefusalReason::InvalidRequest, message));
    }
    if let wire::DisplaysOperation::Apply {
        expected_revision,
        displays,
    } = &request.operation
    {
        if let Err(error) = rubylight_native_api::workspace::Layout::validate_displays(displays) {
            return OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::InvalidRequest,
                message: error.to_string(),
            });
        }
        if *expected_revision != facts.revision {
            return OpVerdict::Refused(Refusal::new(
                wire::RefusalReason::RevisionConflict,
                "The workstation changed since this device last read its status. Refresh and retry.",
            ));
        }
    }
    let control = !matches!(request.operation, wire::DisplaysOperation::Get {});
    match require_running_and(caller, facts, control) {
        Ok(()) => OpVerdict::Approved,
        Err(refusal) => OpVerdict::Refused(refusal),
    }
}

/// `POST /workstation/apps`: `list` for either role; `launch`, `transfer` and
/// `close_window` need control.
pub fn decide_apps(request: &wire::AppsRequest, caller: &CallerGrant, facts: &Facts) -> OpVerdict {
    if let Err(message) = request.validate() {
        return OpVerdict::Refused(Refusal::new(wire::RefusalReason::InvalidRequest, message));
    }
    let control = !matches!(request.operation, wire::AppsOperation::List {});
    match require_running_and(caller, facts, control) {
        Ok(()) => OpVerdict::Approved,
        Err(refusal) => OpVerdict::Refused(refusal),
    }
}

/// `POST /workstation/manage`: `list_peripherals` for either role; the other
/// operations need control, and `open_terminal` the separate `terminal`
/// grant. The plane re-checks each peripheral class at execution.
pub fn decide_manage(
    request: &wire::ManageRequest,
    caller: &CallerGrant,
    facts: &Facts,
) -> OpVerdict {
    if let Err(message) = request.validate() {
        return OpVerdict::Refused(Refusal::new(wire::RefusalReason::InvalidRequest, message));
    }
    if matches!(request.operation, wire::ManageOperation::OpenTerminal {})
        && !caller.can_use_terminal()
    {
        return OpVerdict::Refused(Refusal::new(
            wire::RefusalReason::NotPermitted,
            "Opening a terminal needs this device's separate terminal grant.",
        ));
    }
    let control = !matches!(request.operation, wire::ManageOperation::ListPeripherals {});
    match require_running_and(caller, facts, control) {
        Ok(()) => OpVerdict::Approved,
        Err(refusal) => OpVerdict::Refused(refusal),
    }
}

/// Check whether the caller's live Work grant allows attaching or using `class`.
/// Control is always required; [`PeripheralClass::SecurityKey`] additionally
/// demands the controller-only security-key grant.
pub fn decide_peripheral_class(caller: &CallerGrant, class: PeripheralClass) -> OpVerdict {
    if !caller.can_control() || !caller.has_peripheral(class) {
        return OpVerdict::Refused(Refusal::new(
            wire::RefusalReason::NotPermitted,
            "This device's Work grant does not allow that peripheral class.",
        ));
    }
    OpVerdict::Approved
}

/// `POST /workstation/browser`: issue and revoke of the expiring browser
/// attach grants need control.
pub fn decide_browser(
    request: &wire::BrowserRequest,
    caller: &CallerGrant,
    facts: &Facts,
) -> OpVerdict {
    if let Err(message) = request.validate() {
        return OpVerdict::Refused(Refusal::new(wire::RefusalReason::InvalidRequest, message));
    }
    match require_running_and(caller, facts, true) {
        Ok(()) => OpVerdict::Approved,
        Err(refusal) => OpVerdict::Refused(refusal),
    }
}

/// `POST /workstation/files`: authenticated shared-folder enumeration, bounded
/// directory browsing, metadata lookup, and upload preparation.
///
/// Controller-only on an active, attached matching generation; enforces
/// directional grants (`files_read` for browsing/stat, `files_write` for upload
/// preparation, and either for `list_shares`).
pub fn decide_files(
    request: &wire::FilesRequest,
    caller: &CallerGrant,
    facts: &Facts,
) -> OpVerdict {
    if let Err(message) = request.validate() {
        return OpVerdict::Refused(Refusal::new(wire::RefusalReason::InvalidRequest, message));
    }
    if facts.phase != Phase::Active {
        return OpVerdict::Refused(Refusal::new(
            wire::RefusalReason::NotActive,
            "No active workstation is running on this PC.",
        ));
    }
    if !facts.attached {
        return OpVerdict::Refused(Refusal::new(
            wire::RefusalReason::NotActive,
            "This device holds no workstation attachment.",
        ));
    }
    if !facts.caller_is_controller || !caller.can_control() {
        return OpVerdict::Refused(Refusal::new(
            wire::RefusalReason::NotPermitted,
            "Only the active controller can access workstation files.",
        ));
    }
    if request.generation != facts.generation {
        return OpVerdict::Refused(Refusal::new(
            wire::RefusalReason::StaleAttachment,
            "The workstation generation no longer matches this attachment.",
        ));
    }
    let allowed = match &request.operation {
        wire::FilesOperation::ListShares {} => caller.files_read || caller.files_write,
        wire::FilesOperation::ListDirectory { .. } | wire::FilesOperation::Stat { .. } => {
            caller.files_read
        }
        wire::FilesOperation::PrepareUpload { .. } => caller.files_write,
    };
    if !allowed {
        return OpVerdict::Refused(Refusal::new(
            wire::RefusalReason::NotPermitted,
            "This device's Work file transfer grant does not allow that operation.",
        ));
    }
    OpVerdict::Approved
}

/// One attached member, for the status projection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberFacts {
    pub role: wire::WorkRole,
    pub device: String,
    pub since_unix_ms: u64,
}

/// `GET /workstation/status`, projected from the facts and members. The
/// caller's own grants are reported truthfully; members carry only the paired
/// device name and role.
pub fn status(caller: &CallerGrant, facts: &Facts, members: &[MemberFacts]) -> wire::Status {
    status_with_capabilities(
        caller,
        facts,
        members,
        wire::WorkstationCapabilities::default(),
    )
}

/// `GET /workstation/status`, projected from the facts, members, and verified
/// host workstation capabilities. Keep `capabilities.security_key == false`
/// until the child-session `[MS-RDPEWA]` bridge passes live connected-key
/// isolation verification.
pub fn status_with_capabilities(
    caller: &CallerGrant,
    facts: &Facts,
    members: &[MemberFacts],
    capabilities: wire::WorkstationCapabilities,
) -> wire::Status {
    let controller = members
        .iter()
        .find(|member| member.role == wire::WorkRole::Control)
        .map(|member| wire::MemberSummary {
            role: member.role,
            device: member.device.clone(),
            since_unix_ms: member.since_unix_ms,
        });
    let viewers = members
        .iter()
        .filter(|member| member.role != wire::WorkRole::Control)
        .map(|member| wire::MemberSummary {
            role: member.role,
            device: member.device.clone(),
            since_unix_ms: member.since_unix_ms,
        })
        .collect();
    wire::Status {
        revision: facts.revision,
        generation: facts.generation,
        phase: match facts.phase {
            Phase::Active => wire::WorkPhase::Active,
            Phase::Detached => wire::WorkPhase::Detached,
            Phase::Blocked => wire::WorkPhase::Blocked,
            Phase::Ended => wire::WorkPhase::Ended,
        },
        ready: facts.provider_ready && facts.phase != Phase::Blocked,
        controller,
        viewers,
        caller: caller.as_status(),
        displays: facts.displays,
        apps: facts.apps,
        peripherals_attached: facts.peripherals_attached,
        telemetry: facts.telemetry,
        capabilities,
    }
}

/// Builds an attachment ticket. The token is minted by the plane; this keeps
/// the wire shape in one place and the token out of every debug print.
pub fn ticket(
    token: String,
    generation: u64,
    role: wire::WorkRole,
    scope: String,
    work_port: u16,
) -> wire::AttachmentTicket {
    wire::AttachmentTicket {
        resume_binding: None,
        attachment_token: token,
        generation,
        role,
        scope,
        work_alpn: wire::WORK_ALPN.into(),
        work_port,
    }
}

/// How many answered request ids a per-attachment ledger remembers.
pub const MAX_LEDGER_ENTRIES: usize = 64;

/// What a ledger says about an incoming request id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LedgerDecision {
    /// First use of this id: dispatch it and record the answer.
    Proceed,
    /// The same request was already answered: replay the stored answer,
    /// never reapply.
    Replay,
    /// The id was reused for a different request: refuse loudly.
    Conflict,
}

/// A bounded per-attachment ledger for exactly-once mutation dispatch. The
/// plane stores the reply beside the fingerprint; this keeps the decision
/// pure and unit-tested.
#[derive(Clone, Debug, Default)]
pub struct RequestLedger {
    /// `request_id` -> a stable fingerprint of the exact request bytes.
    seen: BTreeMap<u64, u64>,
}

impl RequestLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record (or look up) `request_id` under `fingerprint`. A verbatim retry
    /// replays; a changed request under the same id is a conflict. The oldest
    /// id is retired past [`MAX_LEDGER_ENTRIES`].
    pub fn check(&mut self, request_id: u64, fingerprint: u64) -> LedgerDecision {
        if let Some(&stored) = self.seen.get(&request_id) {
            return if stored == fingerprint {
                LedgerDecision::Replay
            } else {
                LedgerDecision::Conflict
            };
        }
        while self.seen.len() >= MAX_LEDGER_ENTRIES {
            let oldest = *self.seen.keys().next().expect("the map is not empty");
            self.seen.remove(&oldest);
        }
        self.seen.insert(request_id, fingerprint);
        LedgerDecision::Proceed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::access;
    use rubylight_native_api::workstation::SessionReply;
    use serde_json::json;

    fn control_caller() -> CallerGrant {
        CallerGrant {
            role: wire::WorkRole::Control,
            wan: false,
            control: true,
            terminal: true,
            clipboard_read: true,
            clipboard_write: true,
            files_read: true,
            files_write: true,
            notifications: true,
            approval_required: false,
            peripherals: [PeripheralClass::Playback].into(),
        }
    }

    fn viewer_caller() -> CallerGrant {
        CallerGrant {
            role: wire::WorkRole::Viewer,
            wan: false,
            control: false,
            terminal: false,
            clipboard_read: false,
            clipboard_write: false,
            files_read: false,
            files_write: false,
            notifications: false,
            approval_required: false,
            peripherals: Default::default(),
        }
    }

    fn active() -> Facts {
        Facts {
            phase: Phase::Active,
            generation: 2,
            revision: 7,
            provider_ready: true,
            attached: true,
            caller_is_controller: true,
            has_controller: true,
            displays: 2,
            apps: 3,
            peripherals_attached: 1,
            telemetry: Some(wire::Telemetry {
                video_rate_millihz: 60_000,
                bitrate_kbps: 45_000,
                sample_age_ms: 120,
            }),
        }
    }

    fn session(json: serde_json::Value) -> wire::SessionRequest {
        serde_json::from_value(json).unwrap()
    }

    /// A fresh `start` against an ended workstation, as a new grant holder sends it.
    fn start_request() -> wire::SessionRequest {
        session(json!({
            "generation": 1, "request_id": 1, "expected_generation": 0, "expected_revision": 0,
            "action": {"action": "start"}
        }))
    }

    #[test]
    fn caller_grants_projection_tracks_control_terminal_and_peripherals() {
        let grant = access::Grant {
            view: true,
            control: true,
            terminal: true,
            playback: true,
            microphone: true,
            ..Default::default()
        };
        let status = CallerGrant::from_grant(&grant, wire::WorkRole::Control);
        assert!(status.can_control() && status.can_use_terminal());
        assert!(status.has_peripheral(PeripheralClass::Playback));
        assert!(!status.has_peripheral(PeripheralClass::Usb));
        assert_eq!(status.as_status().peripherals.len(), 2);
        let viewer = CallerGrant::from_grant(&grant, wire::WorkRole::Viewer);
        assert!(!viewer.can_control() && !viewer.can_use_terminal());
        let status = viewer.as_status();
        assert_eq!(status.role, wire::WorkRole::Viewer);
        assert!(!status.control);
    }

    #[test]
    fn status_projection_reports_the_absent_station_honestly() {
        let status = status(&control_caller(), &Facts::absent(), &[]);
        assert_eq!(status.phase, wire::WorkPhase::Ended);
        assert!(!status.ready);
        assert!(status.controller.is_none());
        assert!(status.viewers.is_empty());
        assert!(status.telemetry.is_none());
        assert_eq!(status.displays, 0);
        assert_eq!(status.caller.role, wire::WorkRole::Control);
        assert!(status.caller.control && status.caller.terminal);
    }

    #[test]
    fn status_projection_reports_verified_idle_ended_detached_and_blocked_readiness() {
        // Verified idle host (never started): ready to admit Start even with 0 active displays.
        let idle = Facts {
            provider_ready: true,
            ..Facts::absent()
        };
        let idle_status = status(&control_caller(), &idle, &[]);
        assert_eq!(idle_status.phase, wire::WorkPhase::Ended);
        assert_eq!(idle_status.generation, 0);
        assert!(idle_status.ready);
        assert_eq!(idle_status.displays, 0);
        assert!(idle_status.telemetry.is_none());

        // Verified host after a previous generation ended cleanly: ready to Start again.
        let ended = Facts {
            generation: 2,
            revision: 9,
            ..idle
        };
        let ended_status = status(&control_caller(), &ended, &[]);
        assert_eq!(ended_status.phase, wire::WorkPhase::Ended);
        assert_eq!(ended_status.generation, 2);
        assert!(ended_status.ready);

        // Verified detached workstation: ready to admit Resume/Watch.
        let detached = Facts {
            phase: Phase::Detached,
            attached: false,
            caller_is_controller: false,
            has_controller: false,
            ..active()
        };
        let detached_status = status(&control_caller(), &detached, &[]);
        assert_eq!(detached_status.phase, wire::WorkPhase::Detached);
        assert!(detached_status.ready);

        // Blocked workstation: never ready, even if provider_ready is true.
        let blocked = Facts {
            phase: Phase::Blocked,
            ..active()
        };
        let blocked_status = status(&control_caller(), &blocked, &[]);
        assert_eq!(blocked_status.phase, wire::WorkPhase::Blocked);
        assert!(!blocked_status.ready);
    }

    #[test]
    fn status_projection_splits_controller_from_viewers() {
        let members = [
            MemberFacts {
                role: wire::WorkRole::Control,
                device: "Laptop".into(),
                since_unix_ms: 1,
            },
            MemberFacts {
                role: wire::WorkRole::Viewer,
                device: "Tablet".into(),
                since_unix_ms: 2,
            },
        ];
        let status = status(&viewer_caller(), &active(), &members);
        assert!(status.ready);
        assert_eq!(status.controller.unwrap().device, "Laptop");
        assert_eq!(status.viewers.len(), 1);
        assert_eq!(status.viewers[0].device, "Tablet");
        assert_eq!(status.caller.role, wire::WorkRole::Viewer);
        assert_eq!(status.telemetry.unwrap().sample_age_ms, 120);
    }

    #[test]
    fn start_resume_watch_follow_the_coordinator_phase_and_role() {
        let controller = control_caller();
        // Start from nothing: the only action valid on an absent station.
        let verdict = decide_session(&start_request(), &controller, &Facts::absent());
        assert_eq!(
            verdict,
            SessionVerdict::Approved {
                role: wire::WorkRole::Control
            }
        );
        // Start again on a running station the caller already owns: refused.
        let attached_start = session(json!({
            "generation": 1, "request_id": 1, "expected_generation": 2, "expected_revision": 7,
            "action": {"action": "start"}
        }));
        assert_eq!(
            decide_session(&attached_start, &controller, &active()),
            SessionVerdict::Refused(Refusal::new(
                wire::RefusalReason::AlreadyAttached,
                "This device already holds a workstation attachment.",
            ))
        );
        // A viewer may watch, but not start: the role check comes first.
        let watch = session(json!({
            "generation": 1, "request_id": 1, "expected_generation": 2, "expected_revision": 7,
            "action": {"action": "watch"}
        }));
        let running_without_caller = Facts {
            attached: false,
            caller_is_controller: false,
            ..active()
        };
        assert_eq!(
            decide_session(&watch, &viewer_caller(), &running_without_caller),
            SessionVerdict::Approved {
                role: wire::WorkRole::Viewer
            }
        );
        assert!(matches!(
            decide_session(&start_request(), &viewer_caller(), &Facts::absent()),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));
        // A live audience can keep an ownerless workstation active.
        let resume = session(json!({
            "generation": 1, "request_id": 1, "expected_generation": 2, "expected_revision": 7,
            "action": {"action": "resume"}
        }));
        let detached = Facts {
            phase: Phase::Detached,
            has_controller: false,
            ..running_without_caller
        };
        assert!(matches!(
            decide_session(&resume, &controller, &running_without_caller),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));
        let audience = Facts {
            phase: Phase::Active,
            ..detached
        };
        assert_eq!(
            decide_session(&resume, &controller, &audience),
            SessionVerdict::Approved {
                role: wire::WorkRole::Control
            }
        );
        assert_eq!(
            decide_session(&resume, &controller, &detached),
            SessionVerdict::Approved {
                role: wire::WorkRole::Control
            }
        );
        let fresh_resume = session(json!({
            "generation": 1, "request_id": 1, "expected_generation": 0, "expected_revision": 0,
            "action": {"action": "resume"}
        }));
        assert!(matches!(
            decide_session(&fresh_resume, &controller, &Facts::absent()),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotActive,
                ..
            })
        ));
    }

    #[test]
    fn end_and_restart_demand_their_confirm_flags_before_any_state_check() {
        let controller = control_caller();
        let end = session(json!({
            "attachment": "opaque", "generation": 1, "request_id": 1,
            "expected_generation": 2, "expected_revision": 7,
            "action": {"action": "end", "confirm_end": false}
        }));
        assert!(matches!(
            decide_session(&end, &controller, &active()),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::ConfirmRequired,
                ..
            })
        ));
        assert!(
            matches!(
                decide_session(&end, &controller, &Facts::absent()),
                SessionVerdict::Refused(Refusal {
                    reason: wire::RefusalReason::ConfirmRequired,
                    ..
                })
            ),
            "the flag is checked even when no workstation is running"
        );
        let end = session(json!({
            "attachment": "opaque", "generation": 1, "request_id": 1,
            "expected_generation": 2, "expected_revision": 7,
            "action": {"action": "end", "confirm_end": true}
        }));
        assert_eq!(
            decide_session(&end, &controller, &active()),
            SessionVerdict::Approved {
                role: wire::WorkRole::Control
            }
        );
        // Without an attachment (absent station), the confirmed end is refused.
        let end_absent = session(json!({
            "attachment": "opaque", "generation": 1, "request_id": 1,
            "expected_generation": 0, "expected_revision": 0,
            "action": {"action": "end", "confirm_end": true}
        }));
        assert!(matches!(
            decide_session(&end_absent, &controller, &Facts::absent()),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotActive,
                ..
            })
        ));
        let restart = session(json!({
            "attachment": "opaque", "generation": 1, "request_id": 1,
            "expected_generation": 2, "expected_revision": 7,
            "action": {"action": "restart", "confirm_restart": false}
        }));
        assert!(matches!(
            decide_session(&restart, &controller, &active()),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::ConfirmRequired,
                ..
            })
        ));
        // A viewer can disconnect its own visit, but never end the station.
        let disconnect = session(json!({
            "attachment": "opaque", "generation": 1, "request_id": 1,
            "expected_generation": 2, "expected_revision": 7,
            "action": {"action": "disconnect"}
        }));
        let viewer_attached = Facts {
            caller_is_controller: false,
            ..active()
        };
        assert_eq!(
            decide_session(&disconnect, &viewer_caller(), &viewer_attached),
            SessionVerdict::Approved {
                role: wire::WorkRole::Viewer
            }
        );
        assert!(matches!(
            decide_session(&end, &viewer_caller(), &active()),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));
    }

    #[test]
    fn continue_here_handoff_requires_live_other_controller_and_control() {
        let controller = control_caller();
        let incoming = session(json!({
            "generation": 2, "request_id": 1,
            "expected_generation": 2, "expected_revision": 7,
            "action": {"action": "handoff"}
        }));
        let unattached = Facts {
            attached: false,
            caller_is_controller: false,
            ..active()
        };
        assert_eq!(
            decide_session(&incoming, &controller, &unattached),
            SessionVerdict::Approved {
                role: wire::WorkRole::Control
            }
        );
        // The old release acknowledgement for an attached controller remains valid.
        assert_eq!(
            decide_session(&incoming, &controller, &active()),
            SessionVerdict::Approved {
                role: wire::WorkRole::Control
            }
        );
        // A viewer, a detached station and an attached viewer cannot take over.
        assert!(matches!(
            decide_session(&incoming, &viewer_caller(), &unattached),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));
        let detached = Facts {
            phase: Phase::Detached,
            ..unattached
        };
        assert!(matches!(
            decide_session(&incoming, &controller, &detached),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotActive,
                ..
            })
        ));
        let attached_viewer = Facts {
            caller_is_controller: false,
            ..active()
        };
        assert!(matches!(
            decide_session(&incoming, &controller, &attached_viewer),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));
    }

    #[test]
    fn stale_baselines_and_reused_ids_are_refused_never_applied() {
        let controller = control_caller();
        // A generation or revision the caller did not actually see.
        let stale = session(json!({
            "generation": 1, "request_id": 1, "expected_generation": 9, "expected_revision": 7,
            "action": {"action": "start"}
        }));
        assert!(matches!(
            decide_session(&stale, &controller, &active()),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::RevisionConflict,
                ..
            })
        ));
        // `end` must name the attachment it acts on: refused as a bad request.
        let missing = session(json!({
            "generation": 1, "request_id": 1, "expected_generation": 2, "expected_revision": 7,
            "action": {"action": "end", "confirm_end": true}
        }));
        assert!(matches!(
            decide_session(&missing, &controller, &active()),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::InvalidRequest,
                ..
            })
        ));
        // The ledger replays verbatim retries and refuses changed requests.
        let mut ledger = RequestLedger::new();
        assert_eq!(ledger.check(3, 0xAB), LedgerDecision::Proceed);
        assert_eq!(ledger.check(3, 0xAB), LedgerDecision::Replay);
        assert_eq!(ledger.check(3, 0xCD), LedgerDecision::Conflict);
        for id in 4..(4 + MAX_LEDGER_ENTRIES as u64) {
            assert_eq!(ledger.check(id, id), LedgerDecision::Proceed);
        }
        assert_eq!(ledger.seen.len(), MAX_LEDGER_ENTRIES);
        // The oldest id (3) was retired; a new id still proceeds.
        assert_eq!(ledger.check(999, 1), LedgerDecision::Proceed);
    }

    #[test]
    fn mutations_need_control_and_open_terminal_the_terminal_grant() {
        let facts = active();
        let viewer = viewer_caller();
        let envelope = json!({"attachment": "a", "generation": 2, "request_id": 1});
        let manage = |operation| {
            let mut body = envelope.clone();
            body["operation"] = operation;
            serde_json::from_value::<wire::ManageRequest>(body).unwrap()
        };
        let apps = |operation| {
            let mut body = envelope.clone();
            body["operation"] = operation;
            serde_json::from_value::<wire::AppsRequest>(body).unwrap()
        };
        assert!(matches!(
            decide_apps(&apps(json!({"op": "launch", "app_id": 1})), &viewer, &facts),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));
        assert!(matches!(
            decide_manage(&manage(json!({"op": "open_terminal"})), &viewer, &facts),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));
        let no_terminal = CallerGrant {
            terminal: false,
            ..control_caller()
        };
        assert!(matches!(
            decide_manage(
                &manage(json!({"op": "open_terminal"})),
                &no_terminal,
                &facts
            ),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));
        assert_eq!(
            decide_manage(
                &manage(json!({"op": "open_terminal"})),
                &control_caller(),
                &facts
            ),
            OpVerdict::Approved
        );
        // Listing peripherals is a read: a viewer may ask.
        assert_eq!(
            decide_manage(&manage(json!({"op": "list_peripherals"})), &viewer, &facts),
            OpVerdict::Approved
        );
    }

    #[test]
    fn reads_need_a_running_station_and_browser_grants_are_bounded() {
        let facts = Facts::absent();
        let controller = control_caller();
        let body = |operation: serde_json::Value| json!({"attachment": "a", "generation": 1, "request_id": 1, "operation": operation});
        let viewers: wire::ViewersRequest =
            serde_json::from_value(body(json!({"op": "list"}))).unwrap();
        assert!(matches!(
            decide_viewers(&viewers, &controller, &facts),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotActive,
                ..
            })
        ));
        let displays: wire::DisplaysRequest =
            serde_json::from_value(body(json!({"op": "get"}))).unwrap();
        assert!(matches!(
            decide_displays(&displays, &controller, &facts),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotActive,
                ..
            })
        ));
        let browser: wire::BrowserRequest =
            serde_json::from_value(body(json!({"op": "issue", "seconds": 5}))).unwrap();
        assert!(matches!(
            decide_browser(&browser, &controller, &facts),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::InvalidRequest,
                ..
            })
        ));
        // Display apply validates the geometry and the asserted revision.
        let apply: wire::DisplaysRequest = serde_json::from_value(body(json!({
            "op": "apply", "expected_revision": 7,
            "displays": [{"id": 1, "x": 0, "y": 0, "width": 0, "height": 0,
                "scale_pct": 100, "primary": true}]
        })))
        .unwrap();
        assert!(
            matches!(
                decide_displays(&apply, &controller, &active()),
                OpVerdict::Refused(Refusal {
                    reason: wire::RefusalReason::InvalidRequest,
                    ..
                })
            ),
            "invalid geometry is an invalid request"
        );
        let apply: wire::DisplaysRequest = serde_json::from_value(body(json!({
            "op": "apply", "expected_revision": 6,
            "displays": [{"id": 1, "x": 0, "y": 0, "width": 1920, "height": 1080,
                "scale_pct": 100, "primary": true}]
        })))
        .unwrap();
        assert!(
            matches!(
                decide_displays(&apply, &controller, &active()),
                OpVerdict::Refused(Refusal {
                    reason: wire::RefusalReason::RevisionConflict,
                    ..
                })
            ),
            "a stale revision is refused, never applied"
        );
    }

    #[test]
    fn decisions_never_echo_attachment_tokens_or_process_details() {
        let controller = control_caller();
        let end = session(json!({
            "attachment": "opaque-private-attachment", "generation": 1, "request_id": 1,
            "expected_generation": 2, "expected_revision": 7,
            "action": {"action": "end", "confirm_end": false}
        }));
        let verdict = decide_session(&end, &controller, &active());
        let SessionVerdict::Refused(refusal) = verdict else {
            panic!("expected a refusal");
        };
        assert!(!refusal.message.contains("opaque-private-attachment"));
        let reply = SessionReply::Refused {
            request_id: 1,
            reason: refusal.reason,
            message: refusal.message,
        };
        assert!(!format!("{reply:?}").contains("opaque-private-attachment"));
        // The projection's own types carry no tokens either.
        let granted = CallerGrant::from_grant(
            &access::Grant {
                view: true,
                control: true,
                ..Default::default()
            },
            wire::WorkRole::Control,
        );
        assert!(granted.can_control());
        let ledger = RequestLedger::new();
        assert_eq!(ledger.seen.len(), 0);
    }

    #[test]
    fn status_with_capabilities_and_peripheral_class_decisions() {
        let mut controller = control_caller();
        controller.peripherals.insert(PeripheralClass::Microphone);
        controller.peripherals.insert(PeripheralClass::Tablet);
        controller.peripherals.insert(PeripheralClass::SecurityKey);
        let viewer = viewer_caller();

        let caps = wire::WorkstationCapabilities {
            security_key: false,
            wheel_input: true,
            pen_input: true,
            clipboard_image: true,
            files_download: true,
            file_cancel: true,
            multi_app: true,
            microphone: true,
            desktop_presentation: true,
        };
        let projected = status_with_capabilities(&controller, &active(), &[], caps);
        assert_eq!(projected.capabilities, caps);
        assert!(!projected.capabilities.security_key);

        // Default status() keeps all capabilities empty/false.
        let default_projected = status(&controller, &active(), &[]);
        assert!(default_projected.capabilities.is_empty());

        // Peripheral class authorization requires both control and explicit class grant.
        assert_eq!(
            decide_peripheral_class(&controller, PeripheralClass::Playback),
            OpVerdict::Approved
        );
        assert_eq!(
            decide_peripheral_class(&controller, PeripheralClass::Microphone),
            OpVerdict::Approved
        );
        assert_eq!(
            decide_peripheral_class(&controller, PeripheralClass::Tablet),
            OpVerdict::Approved
        );
        assert_eq!(
            decide_peripheral_class(&controller, PeripheralClass::SecurityKey),
            OpVerdict::Approved
        );
        assert!(matches!(
            decide_peripheral_class(&controller, PeripheralClass::Printer),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));
        assert!(matches!(
            decide_peripheral_class(&viewer, PeripheralClass::Playback),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));
        assert!(matches!(
            decide_peripheral_class(&viewer, PeripheralClass::SecurityKey),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));
    }

    #[test]
    fn decide_files_enforces_controller_role_and_directional_file_grants() {
        let sha = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
        let live_facts = active();
        let make_req = |generation, operation| wire::FilesRequest {
            attachment: "live-att".into(),
            generation,
            request_id: 1,
            operation,
        };
        let list_shares = make_req(live_facts.generation, wire::FilesOperation::ListShares {});
        let list_dir = make_req(
            live_facts.generation,
            wire::FilesOperation::ListDirectory {
                share: 10,
                parent_entry: None,
                cursor: None,
            },
        );
        let stat = make_req(
            live_facts.generation,
            wire::FilesOperation::Stat {
                share: 10,
                entry: 20,
            },
        );
        let prep_upload = make_req(
            live_facts.generation,
            wire::FilesOperation::PrepareUpload {
                share: 10,
                parent_entry: None,
                name: "draft.txt".into(),
                size: 128,
                sha256: sha.into(),
            },
        );

        let viewer = viewer_caller();
        assert!(matches!(
            decide_files(&list_shares, &viewer, &live_facts),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));

        let mut read_only = control_caller();
        read_only.files_read = true;
        read_only.files_write = false;
        assert_eq!(
            decide_files(&list_shares, &read_only, &live_facts),
            OpVerdict::Approved
        );
        assert_eq!(
            decide_files(&list_dir, &read_only, &live_facts),
            OpVerdict::Approved
        );
        assert_eq!(
            decide_files(&stat, &read_only, &live_facts),
            OpVerdict::Approved
        );
        assert!(matches!(
            decide_files(&prep_upload, &read_only, &live_facts),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));

        // Detached, unattached, non-controller attached, and stale-generation
        // callers are always refused even with full file grants.
        let mut detached_facts = live_facts;
        detached_facts.phase = Phase::Detached;
        assert!(matches!(
            decide_files(&list_shares, &read_only, &detached_facts),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotActive,
                ..
            })
        ));

        let mut unattached_facts = live_facts;
        unattached_facts.attached = false;
        assert!(matches!(
            decide_files(&list_shares, &read_only, &unattached_facts),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotActive,
                ..
            })
        ));

        let mut non_controller_facts = live_facts;
        non_controller_facts.caller_is_controller = false;
        assert!(matches!(
            decide_files(&list_shares, &read_only, &non_controller_facts),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));

        let stale_gen_req = make_req(
            live_facts.generation.saturating_sub(1),
            wire::FilesOperation::ListShares {},
        );
        assert!(matches!(
            decide_files(&stale_gen_req, &read_only, &live_facts),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::StaleAttachment,
                ..
            })
        ));

        let mut write_only = control_caller();
        write_only.files_read = false;
        write_only.files_write = true;
        assert_eq!(
            decide_files(&list_shares, &write_only, &live_facts),
            OpVerdict::Approved
        );
        assert_eq!(
            decide_files(&prep_upload, &write_only, &live_facts),
            OpVerdict::Approved
        );
        assert!(matches!(
            decide_files(&list_dir, &write_only, &live_facts),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));
        assert!(matches!(
            decide_files(&stat, &write_only, &live_facts),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));

        let mut no_files = control_caller();
        no_files.files_read = false;
        no_files.files_write = false;
        assert!(matches!(
            decide_files(&list_shares, &no_files, &live_facts),
            OpVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));
    }

    #[test]
    fn decide_session_switch_presentation_requires_active_controller_and_fresh_baseline() {
        let live_facts = active();
        let req = wire::SessionRequest {
            attachment: "live-att".into(),
            generation: live_facts.generation,
            request_id: 12,
            expected_generation: live_facts.generation,
            expected_revision: live_facts.revision,
            action: wire::SessionAction::SwitchPresentation {
                target: wire::PresentationTarget::Desktop,
                disconnect_viewers: true,
                reauthorize_viewers: Vec::new(),
            },
        };

        assert_eq!(
            decide_session(&req, &control_caller(), &live_facts),
            SessionVerdict::Approved {
                role: wire::WorkRole::Control,
            }
        );

        // View-only caller is refused.
        assert!(matches!(
            decide_session(&req, &viewer_caller(), &live_facts),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));

        // Stale revision or generation is refused.
        let mut stale = req.clone();
        stale.expected_revision = live_facts.revision + 1;
        assert!(matches!(
            decide_session(&stale, &control_caller(), &live_facts),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::RevisionConflict,
                ..
            })
        ));

        // Detached, blocked, unattached, or attached non-controller are refused.
        let mut detached = live_facts;
        detached.phase = Phase::Detached;
        assert!(matches!(
            decide_session(&req, &control_caller(), &detached),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotActive,
                ..
            })
        ));

        let mut blocked = live_facts;
        blocked.phase = Phase::Blocked;
        assert!(matches!(
            decide_session(&req, &control_caller(), &blocked),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotActive,
                ..
            })
        ));

        let mut unattached = live_facts;
        unattached.attached = false;
        assert!(matches!(
            decide_session(&req, &control_caller(), &unattached),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotActive,
                ..
            })
        ));

        let mut non_controller = live_facts;
        non_controller.caller_is_controller = false;
        assert!(matches!(
            decide_session(&req, &control_caller(), &non_controller),
            SessionVerdict::Refused(Refusal {
                reason: wire::RefusalReason::NotPermitted,
                ..
            })
        ));
    }
}
