//! Pure client-side WebAuthn binding and RP ID ceremony state machine for
//! Nightjar Workstation Mode (`docs/designs/33-workstation-webauthn.md`).
//!
//! Enforces explicit user visibility and zero silent background signing:
//!
//! * Only the active `Control` owner of the currently presented frame may hold
//!   a [`WebAuthnBinding`]; viewers and stale attachments are refused.
//! * Every incoming host ceremony moves [`WebAuthnCeremony`] from `Idle` to
//!   `AwaitingApproval(prompt)` carrying the plain-language banner
//!   `"<PC Name> is asking for a security key for <rpId>"`.
//! * Completing a ceremony requires explicit `approve` first — never allowing
//!   silent background signing without user confirmation.
//! * Focus loss, connection loss, grant revocation, or explicit Cancel
//!   immediately clears the active ceremony and returns the ID to cancel.

use super::{Consent, FrameStamp, Refusal, WorkSession};
use std::sync::{Arc, Weak};

/// Maximum UTF-8 byte length of a relying party ID (`rp_id`).
pub const MAX_RP_ID_LEN: usize = 255;
/// Maximum WebAuthn ceremony timeout in milliseconds (120 seconds).
pub const MAX_TIMEOUT_MS: u32 = 120_000;
/// Maximum display length of a sanitized PC name inside the prompt.
pub const MAX_PC_NAME_CHARS: usize = 64;

/// Explicit local Work WebAuthn consent token scoped to one local
/// [`WorkSession`] and its exact currently presented controller [`FrameStamp`].
pub struct WebAuthnBinding {
    local: Weak<Consent>,
    stamp: FrameStamp,
}

impl WebAuthnBinding {
    pub fn is_active(&self) -> bool {
        self.local.upgrade().is_some_and(|c| c.active())
    }

    /// Tie the authenticated `RWWA` channel's resources to this local consent so
    /// stopping, rebinding, handoff, or disconnect tears it down immediately.
    pub fn retain_stream<T: Send + Sync + 'static>(
        &self,
        session: &WorkSession,
        stream: T,
    ) -> Result<Weak<T>, Refusal> {
        self.check(session)?;
        let consent = self.local.upgrade().ok_or(Refusal::StaleResponse)?;
        consent.retain(stream)
    }

    pub fn check(&self, session: &WorkSession) -> Result<FrameStamp, Refusal> {
        if !session
            .webauthn
            .as_ref()
            .is_some_and(|active| self.local.ptr_eq(&Arc::downgrade(active)))
        {
            return Err(Refusal::StaleResponse);
        }
        session.check_presented_owner(self.stamp)?;
        Ok(self.stamp)
    }
}

impl WorkSession {
    /// Begin controller-only Work WebAuthn consent for the exact presented frame.
    /// Viewers are always refused; rebinding retires any previous token immediately.
    pub fn begin_webauthn(&mut self, stamp: FrameStamp) -> Result<WebAuthnBinding, Refusal> {
        self.check_presented_owner(stamp)?;
        let consent = Consent::new(self)?;
        let binding = self.webauthn.insert(consent);
        Ok(WebAuthnBinding {
            local: Arc::downgrade(binding),
            stamp,
        })
    }

    /// Immediately retire local Work WebAuthn consent.
    pub fn stop_webauthn(&mut self) {
        self.webauthn = None;
    }
}

/// Plain-language cancellation reason mirrored to `RWWA` `Cancel`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelReason {
    UserCancelled,
    GrantRevoked,
    Disconnected,
    Timeout,
    Busy,
    IsolationLost,
}

/// Error returned when a client WebAuthn ceremony transition is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CeremonyError {
    Invalid,
    Busy,
    GrantRevoked,
    FocusLost,
    ApprovalRequired,
    Stale,
}

/// Plain-language confirmation prompt shown to the Nightjar user whenever the
/// host requests a security key ceremony.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CeremonyPrompt {
    pub ceremony_id: [u8; 16],
    pub pc_name: String,
    pub rp_id: String,
    pub timeout_ms: u32,
}

impl CeremonyPrompt {
    /// Plain-language banner copy required by the design spec:
    /// `"<PC Name> is asking for a security key for <rpId>"`.
    pub fn message(&self) -> String {
        format!(
            "{} is asking for a security key for {}",
            self.pc_name, self.rp_id
        )
    }
}

/// State of the single client-side WebAuthn ceremony.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CeremonyState {
    #[default]
    Idle,
    /// Prompt is visible to the user; no platform WebAuthn signing may occur yet.
    AwaitingApproval(CeremonyPrompt),
    /// User explicitly confirmed this RP ID; local authenticator call is running.
    Approved(CeremonyPrompt),
}

/// Details of a ceremony cancelled locally or remotely.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelledPrompt {
    pub ceremony_id: [u8; 16],
    pub reason: CancelReason,
}

/// Validate a relying party identifier (`rp_id`) before showing it to the user.
pub fn validate_rp_id(rp_id: &str) -> bool {
    !rp_id.is_empty()
        && rp_id.len() <= MAX_RP_ID_LEN
        && !rp_id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\' | '\0'))
}

fn sanitize_pc_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_PC_NAME_CHARS)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "This PC".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Pure client-side WebAuthn ceremony state machine.
///
/// Never allows silent background signing: every host request enters
/// `AwaitingApproval` and requires an explicit `approve` call before `complete`
/// can succeed. Focus loss, disconnect, or grant revocation cancels immediately.
#[derive(Clone, Debug, Default)]
pub struct WebAuthnCeremony {
    state: CeremonyState,
}

impl WebAuthnCeremony {
    pub const fn new() -> Self {
        Self {
            state: CeremonyState::Idle,
        }
    }

    pub const fn state(&self) -> &CeremonyState {
        &self.state
    }

    /// Returns the currently visible RP ID prompt, if a ceremony is active.
    pub fn prompt(&self) -> Option<&CeremonyPrompt> {
        match &self.state {
            CeremonyState::Idle => None,
            CeremonyState::AwaitingApproval(p) | CeremonyState::Approved(p) => Some(p),
        }
    }

    /// True only while waiting for the user's explicit approval.
    pub fn is_awaiting_approval(&self) -> bool {
        matches!(self.state, CeremonyState::AwaitingApproval(_))
    }

    /// True only after explicit approval while local signing is running.
    pub fn is_approved(&self) -> bool {
        matches!(self.state, CeremonyState::Approved(_))
    }

    /// Admit an incoming host ceremony request and produce the RP ID prompt.
    pub fn receive_request(
        &mut self,
        pc_name: &str,
        ceremony_id: [u8; 16],
        rp_id: &str,
        timeout_ms: u32,
        grant_live: bool,
        focused: bool,
    ) -> Result<CeremonyPrompt, CeremonyError> {
        if !grant_live {
            return Err(CeremonyError::GrantRevoked);
        }
        if !focused {
            return Err(CeremonyError::FocusLost);
        }
        if ceremony_id == [0; 16]
            || timeout_ms == 0
            || timeout_ms > MAX_TIMEOUT_MS
            || !validate_rp_id(rp_id)
        {
            return Err(CeremonyError::Invalid);
        }
        if !matches!(self.state, CeremonyState::Idle) {
            return Err(CeremonyError::Busy);
        }
        let prompt = CeremonyPrompt {
            ceremony_id,
            pc_name: sanitize_pc_name(pc_name),
            rp_id: rp_id.to_owned(),
            timeout_ms,
        };
        self.state = CeremonyState::AwaitingApproval(prompt.clone());
        Ok(prompt)
    }

    /// Explicitly approve the currently prompted ceremony before invoking the
    /// local security key / passkey stack.
    pub fn approve(
        &mut self,
        ceremony_id: [u8; 16],
        grant_live: bool,
        focused: bool,
    ) -> Result<CeremonyPrompt, CeremonyError> {
        let CeremonyState::AwaitingApproval(prompt) = &self.state else {
            return Err(CeremonyError::Stale);
        };
        if prompt.ceremony_id != ceremony_id {
            return Err(CeremonyError::Stale);
        }
        if !grant_live {
            self.state = CeremonyState::Idle;
            return Err(CeremonyError::GrantRevoked);
        }
        if !focused {
            self.state = CeremonyState::Idle;
            return Err(CeremonyError::FocusLost);
        }
        let approved = prompt.clone();
        self.state = CeremonyState::Approved(approved.clone());
        Ok(approved)
    }

    /// Finish an approved ceremony right before sealing the signed response.
    /// Refuses any unapproved ceremony (zero silent background signing) and
    /// re-verifies live grant and focus.
    pub fn complete(
        &mut self,
        ceremony_id: [u8; 16],
        grant_live: bool,
        focused: bool,
    ) -> Result<CeremonyPrompt, CeremonyError> {
        match &self.state {
            CeremonyState::Idle => return Err(CeremonyError::Stale),
            CeremonyState::AwaitingApproval(p) if p.ceremony_id == ceremony_id => {
                return Err(CeremonyError::ApprovalRequired);
            }
            CeremonyState::AwaitingApproval(_) => return Err(CeremonyError::Stale),
            CeremonyState::Approved(p) if p.ceremony_id != ceremony_id => {
                return Err(CeremonyError::Stale);
            }
            CeremonyState::Approved(_) => {}
        }
        if !grant_live {
            self.state = CeremonyState::Idle;
            return Err(CeremonyError::GrantRevoked);
        }
        if !focused {
            self.state = CeremonyState::Idle;
            return Err(CeremonyError::FocusLost);
        }
        let CeremonyState::Approved(completed) =
            std::mem::replace(&mut self.state, CeremonyState::Idle)
        else {
            unreachable!();
        };
        Ok(completed)
    }

    /// Explicitly cancel the active ceremony (user clicked Cancel).
    pub fn cancel(&mut self, ceremony_id: Option<[u8; 16]>) -> Option<CancelledPrompt> {
        self.abort_matching(ceremony_id, CancelReason::UserCancelled)
    }

    /// Cancel immediately when the Nightjar window or app loses focus.
    pub fn on_focus_lost(&mut self) -> Option<CancelledPrompt> {
        self.abort_matching(None, CancelReason::UserCancelled)
    }

    /// Cancel immediately when the Work connection drops or hands off.
    pub fn on_connection_lost(&mut self) -> Option<CancelledPrompt> {
        self.abort_matching(None, CancelReason::Disconnected)
    }

    /// Cancel immediately when the PC revokes `grant.security_key`.
    pub fn on_grant_revoked(&mut self) -> Option<CancelledPrompt> {
        self.abort_matching(None, CancelReason::GrantRevoked)
    }

    /// Apply a `Cancel` record sent by the host.
    pub fn on_host_cancel(
        &mut self,
        ceremony_id: [u8; 16],
        reason: CancelReason,
    ) -> Option<CancelledPrompt> {
        self.abort_matching(Some(ceremony_id), reason)
    }

    fn abort_matching(
        &mut self,
        ceremony_id: Option<[u8; 16]>,
        reason: CancelReason,
    ) -> Option<CancelledPrompt> {
        let current_id = self.prompt()?.ceremony_id;
        if ceremony_id.is_some_and(|id| id != current_id) {
            return None;
        }
        self.state = CeremonyState::Idle;
        Some(CancelledPrompt {
            ceremony_id: current_id,
            reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        AttachmentResponse, AttachmentResult, PresentationId, Role, Scope, WorkOffer, WorkSession,
    };

    fn attached_session(role: Role) -> (WorkSession, FrameStamp) {
        let mut session = WorkSession::new();
        session.negotiate(WorkOffer::Compatible);
        let scope = Scope {
            role,
            presentation: PresentationId::new(1),
        };
        let req = session.begin_attach(scope).unwrap().request;
        session
            .receive_attachment(AttachmentResponse {
                request: req.request,
                selection_revision: req.selection_revision,
                result: AttachmentResult::Affirmative {
                    generation: 5,
                    scope: req.scope,
                    isolation_verified: true,
                },
            })
            .unwrap();
        let stamp = FrameStamp {
            generation: 5,
            selection_revision: req.selection_revision,
            presentation: req.scope.presentation,
        };
        session.accept_frame(stamp).unwrap();
        (session, stamp)
    }

    #[test]
    fn binding_requires_presented_controller_and_retires_on_stop_or_disconnect() {
        let (mut viewer, vstamp) = attached_session(Role::Viewer);
        assert_eq!(viewer.begin_webauthn(vstamp).err(), Some(Refusal::NotOwner));

        let (mut owner, stamp) = attached_session(Role::Control);
        let binding = owner.begin_webauthn(stamp).unwrap();
        assert!(binding.is_active());
        assert_eq!(binding.check(&owner), Ok(stamp));

        owner.stop_webauthn();
        assert!(!binding.is_active());
        assert!(binding.check(&owner).is_err());

        let fresh = owner.begin_webauthn(stamp).unwrap();
        owner.disconnect();
        assert!(!fresh.is_active());
        assert!(fresh.check(&owner).is_err());
    }

    #[test]
    fn prompt_formatting_explicit_approval_and_zero_silent_signing() {
        let mut ceremony = WebAuthnCeremony::new();
        let id = [0x42; 16];

        // Background (unfocused) request is refused immediately.
        assert_eq!(
            ceremony.receive_request("Gaming PC", id, "github.com", 30_000, true, false),
            Err(CeremonyError::FocusLost)
        );
        // Ungranted request is refused immediately.
        assert_eq!(
            ceremony.receive_request("Gaming PC", id, "github.com", 30_000, false, true),
            Err(CeremonyError::GrantRevoked)
        );

        let prompt = ceremony
            .receive_request("Gaming PC", id, "github.com", 30_000, true, true)
            .unwrap();
        assert_eq!(
            prompt.message(),
            "Gaming PC is asking for a security key for github.com"
        );
        assert!(ceremony.is_awaiting_approval());

        // Cannot complete without explicit approval (zero silent background signing).
        assert_eq!(
            ceremony.complete(id, true, true),
            Err(CeremonyError::ApprovalRequired)
        );
        // Concurrent second request returns Busy.
        assert_eq!(
            ceremony.receive_request("Gaming PC", [0x99; 16], "gitlab.com", 30_000, true, true),
            Err(CeremonyError::Busy)
        );

        // Approve -> Complete succeeds and returns to Idle.
        ceremony.approve(id, true, true).unwrap();
        assert!(ceremony.is_approved());
        let done = ceremony.complete(id, true, true).unwrap();
        assert_eq!(done.rp_id, "github.com");
        assert_eq!(ceremony.state(), &CeremonyState::Idle);
    }

    #[test]
    fn cancels_immediately_on_user_cancel_focus_loss_connection_loss_and_grant_revocation() {
        let mut ceremony = WebAuthnCeremony::new();

        ceremony
            .receive_request("Work PC", [1; 16], "github.com", 30_000, true, true)
            .unwrap();
        assert_eq!(
            ceremony.cancel(Some([1; 16])),
            Some(CancelledPrompt {
                ceremony_id: [1; 16],
                reason: CancelReason::UserCancelled,
            })
        );
        assert_eq!(ceremony.state(), &CeremonyState::Idle);

        ceremony
            .receive_request("Work PC", [2; 16], "github.com", 30_000, true, true)
            .unwrap();
        ceremony.approve([2; 16], true, true).unwrap();
        assert_eq!(
            ceremony.on_focus_lost(),
            Some(CancelledPrompt {
                ceremony_id: [2; 16],
                reason: CancelReason::UserCancelled,
            })
        );

        ceremony
            .receive_request("Work PC", [3; 16], "github.com", 30_000, true, true)
            .unwrap();
        assert_eq!(
            ceremony.on_connection_lost(),
            Some(CancelledPrompt {
                ceremony_id: [3; 16],
                reason: CancelReason::Disconnected,
            })
        );

        ceremony
            .receive_request("Work PC", [4; 16], "github.com", 30_000, true, true)
            .unwrap();
        ceremony.approve([4; 16], true, true).unwrap();
        assert_eq!(
            ceremony.on_grant_revoked(),
            Some(CancelledPrompt {
                ceremony_id: [4; 16],
                reason: CancelReason::GrantRevoked,
            })
        );
        assert_eq!(
            ceremony.complete([4; 16], true, true),
            Err(CeremonyError::Stale)
        );

        // Host cancel matches exact ceremony ID only.
        ceremony
            .receive_request("Work PC", [5; 16], "github.com", 30_000, true, true)
            .unwrap();
        assert!(
            ceremony
                .on_host_cancel([9; 16], CancelReason::Timeout)
                .is_none()
        );
        assert_eq!(
            ceremony.on_host_cancel([5; 16], CancelReason::Timeout),
            Some(CancelledPrompt {
                ceremony_id: [5; 16],
                reason: CancelReason::Timeout,
            })
        );
    }

    #[test]
    fn sanitizes_pc_name_and_rejects_malformed_rp_ids() {
        let mut ceremony = WebAuthnCeremony::new();
        assert_eq!(
            ceremony.receive_request("PC", [1; 16], "", 5000, true, true),
            Err(CeremonyError::Invalid)
        );
        assert_eq!(
            ceremony.receive_request("PC", [1; 16], "bad\nrp", 5000, true, true),
            Err(CeremonyError::Invalid)
        );
        assert_eq!(
            ceremony.receive_request("PC", [1; 16], "a/b", 5000, true, true),
            Err(CeremonyError::Invalid)
        );
        let prompt = ceremony
            .receive_request(" \n\t ", [1; 16], "github.com", 5000, true, true)
            .unwrap();
        assert_eq!(
            prompt.message(),
            "This PC is asking for a security key for github.com"
        );
    }
}
