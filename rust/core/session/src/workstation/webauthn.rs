//! Pure single-ceremony WebAuthn coordinator state machine for Workstation Mode
//! (`docs/designs/33-workstation-webauthn.md`).
//!
//! Enforces strict session isolation and live grant invariants without touching
//! Windows APIs or holding coordinator locks across blocking I/O:
//!
//! * Only an active `Role::Control` attachment holding live `grant.security_key`
//!   (projected as [`PeripheralClass::SecurityKey`]) and verified isolation may
//!   admit a ceremony or deliver a signed response.
//! * `grant.security_key` is completely separate from `grant.usb`, defaults to
//!   `false`, and is never granted to viewers or browser guests.
//! * At most one ceremony may be in flight per workstation generation; a
//!   concurrent request returns [`WebAuthnRefusal::Busy`].
//! * Each ceremony tracks Windows's `webAuthNPara.cancellationId` separately
//!   from the opaque wire `ceremony_id` (`transactionId`), and maps cancellation
//!   to `0x80090036` (`NTE_USER_CANCELLED`).
//! * Grant revocation, disconnect, handoff, isolation loss, or deadline expiry
//!   immediately transitions `InFlight` -> `Idle` and drops any late response.

use crate::workstation::{Attachment, AttachmentId, PeripheralClass, Permissions, Role};
use rubylight_wire::work_webauthn::{
    CancelReason, MAX_TIMEOUT_MS, NTE_USER_CANCELLED, validate_rp_id,
};
use std::time::{Duration, Instant};

/// Maximum duration a host WebAuthn ceremony may remain in flight (120 s).
pub const MAX_CEREMONY_TIMEOUT: Duration = Duration::from_millis(MAX_TIMEOUT_MS as u64);

/// Details of the single in-flight WebAuthn ceremony on a workstation generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveCeremony {
    /// Opaque 16-byte wire ceremony ID (never an HWND, PID, username, or path).
    pub ceremony_id: [u8; 16],
    /// Windows `[MS-RDPEWA]` `webAuthNPara.cancellationId`, distinct from `ceremony_id`.
    pub cancellation_id: [u8; 16],
    pub generation: u64,
    pub attachment_id: AttachmentId,
    pub rp_id: String,
    pub deadline: Instant,
}

/// Pure host WebAuthn ceremony state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CeremonyState {
    #[default]
    Idle,
    InFlight(ActiveCeremony),
}

/// Outcome returned whenever an in-flight ceremony is aborted or cancelled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelledCeremony {
    pub ceremony_id: [u8; 16],
    pub cancellation_id: [u8; 16],
    pub generation: u64,
    pub attachment_id: AttachmentId,
    pub reason: CancelReason,
    /// Always `0x80090036` (`NTE_USER_CANCELLED`) for `[MS-RDPEWA]` child completion.
    pub hresult: u32,
}

/// Reason a ceremony request or signed response was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebAuthnRefusal {
    /// Caller is not the active controller or lacks live `grant.security_key`.
    Denied,
    /// Host isolation evidence is missing or was lost.
    IsolationLost,
    /// Another ceremony is already in flight for this generation.
    Busy,
    /// Grant was revoked before a signed response could be delivered.
    GrantRevoked,
    /// Ceremony deadline expired before a response arrived.
    Timeout,
    /// Ceremony ID, generation, or attachment no longer matches the active ceremony.
    Stale,
    /// Malformed ceremony ID, cancellation ID, RP ID, or timeout.
    Invalid,
}

/// Pure single-ceremony WebAuthn coordinator (`Idle` -> `InFlight` -> `Idle`).
#[derive(Clone, Debug, Default)]
pub struct WebAuthnCoordinator {
    state: CeremonyState,
}

impl WebAuthnCoordinator {
    pub const fn new() -> Self {
        Self {
            state: CeremonyState::Idle,
        }
    }

    pub const fn state(&self) -> &CeremonyState {
        &self.state
    }

    pub fn active(&self) -> Option<&ActiveCeremony> {
        match &self.state {
            CeremonyState::Idle => None,
            CeremonyState::InFlight(active) => Some(active),
        }
    }

    /// Admit a new sanitized WebAuthn ceremony for the active controller.
    ///
    /// Caller must strip any Windows `HWND` before invoking this method.
    #[allow(clippy::too_many_arguments)]
    pub fn begin(
        &mut self,
        attachment: &Attachment,
        permissions: &Permissions,
        isolation_verified: bool,
        ceremony_id: [u8; 16],
        cancellation_id: [u8; 16],
        rp_id: &str,
        timeout: Duration,
        now: Instant,
    ) -> Result<ActiveCeremony, WebAuthnRefusal> {
        if !isolation_verified {
            return Err(WebAuthnRefusal::IsolationLost);
        }
        if !Self::permits(attachment, permissions) {
            return Err(WebAuthnRefusal::Denied);
        }
        if ceremony_id == [0; 16]
            || cancellation_id == [0; 16]
            || timeout.is_zero()
            || timeout > MAX_CEREMONY_TIMEOUT
            || validate_rp_id(rp_id).is_err()
        {
            return Err(WebAuthnRefusal::Invalid);
        }
        if !matches!(self.state, CeremonyState::Idle) {
            return Err(WebAuthnRefusal::Busy);
        }
        let deadline = now.checked_add(timeout).ok_or(WebAuthnRefusal::Invalid)?;
        let active = ActiveCeremony {
            ceremony_id,
            cancellation_id,
            generation: attachment.generation,
            attachment_id: attachment.id,
            rp_id: rp_id.to_owned(),
            deadline,
        };
        self.state = CeremonyState::InFlight(active.clone());
        Ok(active)
    }

    /// Re-verify controller ownership, live `grant.security_key`, verified
    /// isolation, exact `(ceremony_id, generation, attachment_id)`, and deadline
    /// before delivering a signed assertion back to the child session.
    ///
    /// On any revocation, isolation loss, or expiry, the ceremony transitions to
    /// `Idle` immediately and the late signed response is dropped.
    pub fn accept_response(
        &mut self,
        attachment: &Attachment,
        permissions: &Permissions,
        isolation_verified: bool,
        ceremony_id: [u8; 16],
        now: Instant,
    ) -> Result<ActiveCeremony, WebAuthnRefusal> {
        let CeremonyState::InFlight(active) = &self.state else {
            return Err(WebAuthnRefusal::Stale);
        };
        if active.ceremony_id != ceremony_id
            || active.generation != attachment.generation
            || active.attachment_id != attachment.id
        {
            return Err(WebAuthnRefusal::Stale);
        }
        if !isolation_verified {
            self.state = CeremonyState::Idle;
            return Err(WebAuthnRefusal::IsolationLost);
        }
        if !Self::permits(attachment, permissions) {
            self.state = CeremonyState::Idle;
            return Err(WebAuthnRefusal::GrantRevoked);
        }
        if now >= active.deadline {
            self.state = CeremonyState::Idle;
            return Err(WebAuthnRefusal::Timeout);
        }
        let CeremonyState::InFlight(completed) =
            std::mem::replace(&mut self.state, CeremonyState::Idle)
        else {
            unreachable!();
        };
        Ok(completed)
    }

    /// Cancel an in-flight ceremony matching Windows's `webAuthNPara.cancellationId`.
    pub fn cancel_by_cancellation_id(
        &mut self,
        cancellation_id: [u8; 16],
        reason: CancelReason,
    ) -> Option<CancelledCeremony> {
        let matches = matches!(
            &self.state,
            CeremonyState::InFlight(active) if active.cancellation_id == cancellation_id
        );
        if !matches {
            return None;
        }
        self.cancel_active(reason)
    }

    /// Cancel an in-flight ceremony matching the wire `ceremony_id`.
    pub fn cancel_by_ceremony_id(
        &mut self,
        ceremony_id: [u8; 16],
        reason: CancelReason,
    ) -> Option<CancelledCeremony> {
        let matches = matches!(
            &self.state,
            CeremonyState::InFlight(active) if active.ceremony_id == ceremony_id
        );
        if !matches {
            return None;
        }
        self.cancel_active(reason)
    }

    /// Immediately cancel any in-flight ceremony when `grant.security_key` is revoked.
    pub fn on_grant_revoked(&mut self) -> Option<CancelledCeremony> {
        self.cancel_active(CancelReason::GrantRevoked)
    }

    /// Immediately cancel any in-flight ceremony on controller disconnect or handoff.
    pub fn on_disconnect_or_handoff(
        &mut self,
        generation: u64,
        attachment_id: Option<AttachmentId>,
    ) -> Option<CancelledCeremony> {
        let matches = matches!(
            &self.state,
            CeremonyState::InFlight(active)
                if active.generation == generation
                    && attachment_id.is_none_or(|id| id == active.attachment_id)
        );
        if !matches {
            return None;
        }
        self.cancel_active(CancelReason::Disconnected)
    }

    /// Immediately cancel any in-flight ceremony if host isolation is lost.
    pub fn on_isolation_lost(&mut self) -> Option<CancelledCeremony> {
        self.cancel_active(CancelReason::IsolationLost)
    }

    /// Expire an in-flight ceremony once its deadline is reached.
    pub fn poll_timeout(&mut self, now: Instant) -> Option<CancelledCeremony> {
        let expired = matches!(
            &self.state,
            CeremonyState::InFlight(active) if now >= active.deadline
        );
        if !expired {
            return None;
        }
        self.cancel_active(CancelReason::Timeout)
    }

    fn cancel_active(&mut self, reason: CancelReason) -> Option<CancelledCeremony> {
        let CeremonyState::InFlight(active) =
            std::mem::replace(&mut self.state, CeremonyState::Idle)
        else {
            return None;
        };
        Some(CancelledCeremony {
            ceremony_id: active.ceremony_id,
            cancellation_id: active.cancellation_id,
            generation: active.generation,
            attachment_id: active.attachment_id,
            reason,
            hresult: NTE_USER_CANCELLED,
        })
    }

    fn permits(attachment: &Attachment, permissions: &Permissions) -> bool {
        attachment.role == Role::Control
            && attachment.generation != 0
            && permissions.can_control(attachment.presentation)
            && permissions.allows_peripheral(PeripheralClass::SecurityKey)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{AccessPath, PresentationId, access::Grant};

    fn attachment(role: Role, generation: u64, presentation: PresentationId) -> Attachment {
        Attachment {
            id: AttachmentId(uuid::Uuid::new_v4()),
            device: "laptop".into(),
            role,
            path: AccessPath::Lan,
            presentation,
            generation,
            input_generation: (role == Role::Control).then_some(1),
            viewer: None,
        }
    }

    fn grant_with(control: bool, usb: bool, security_key: bool) -> Grant {
        Grant {
            view: true,
            control,
            usb,
            security_key,
            ..Grant::default()
        }
    }

    #[test]
    fn default_grant_denies_security_key_and_never_migrates_from_usb() {
        let presentation = PresentationId::new();
        let usb_only = grant_with(true, true, false);
        assert!(!usb_only.security_key);
        let perms = Permissions::unattended(&usb_only, AccessPath::Lan, presentation).unwrap();
        assert!(perms.allows_peripheral(PeripheralClass::Usb));
        assert!(!perms.allows_peripheral(PeripheralClass::SecurityKey));

        // Legacy JSON without `security_key` deserializes with `security_key = false`.
        let legacy: Grant = serde_json::from_str(
            r#"{"view":true,"control":true,"wan":false,"terminal":false,"clipboard_read":false,"clipboard_write":false,"files_read":false,"files_write":false,"playback":false,"microphone":false,"webcam":false,"printer":false,"usb":true,"tablet":false,"notifications":false,"require_approval":false}"#,
        )
        .unwrap();
        assert!(legacy.usb);
        assert!(!legacy.security_key);
    }

    #[test]
    fn refuses_viewers_ungranted_controllers_and_unverified_isolation() {
        let presentation = PresentationId::new();
        let now = Instant::now();
        let mut coord = WebAuthnCoordinator::new();

        let viewer_att = attachment(Role::Viewer, 1, presentation);
        let full_grant = grant_with(true, false, true);
        let full_perms =
            Permissions::unattended(&full_grant, AccessPath::Lan, presentation).unwrap();
        assert_eq!(
            coord.begin(
                &viewer_att,
                &full_perms,
                true,
                [1; 16],
                [2; 16],
                "github.com",
                Duration::from_secs(30),
                now,
            ),
            Err(WebAuthnRefusal::Denied)
        );

        let ctrl_att = attachment(Role::Control, 1, presentation);
        let usb_only_perms = Permissions::unattended(
            &grant_with(true, true, false),
            AccessPath::Lan,
            presentation,
        )
        .unwrap();
        assert_eq!(
            coord.begin(
                &ctrl_att,
                &usb_only_perms,
                true,
                [1; 16],
                [2; 16],
                "github.com",
                Duration::from_secs(30),
                now,
            ),
            Err(WebAuthnRefusal::Denied)
        );

        assert_eq!(
            coord.begin(
                &ctrl_att,
                &full_perms,
                false,
                [1; 16],
                [2; 16],
                "github.com",
                Duration::from_secs(30),
                now,
            ),
            Err(WebAuthnRefusal::IsolationLost)
        );
        assert_eq!(coord.state(), &CeremonyState::Idle);
    }

    #[test]
    fn single_ceremony_happy_path_and_concurrent_busy_refusal() {
        let presentation = PresentationId::new();
        let now = Instant::now();
        let mut coord = WebAuthnCoordinator::new();
        let ctrl = attachment(Role::Control, 4, presentation);
        let perms = Permissions::unattended(
            &grant_with(true, false, true),
            AccessPath::Lan,
            presentation,
        )
        .unwrap();

        let active = coord
            .begin(
                &ctrl,
                &perms,
                true,
                [0x11; 16],
                [0x22; 16],
                "github.com",
                Duration::from_secs(30),
                now,
            )
            .unwrap();
        assert_eq!(active.rp_id, "github.com");
        assert_eq!(active.cancellation_id, [0x22; 16]);

        // Second concurrent ceremony is refused with Busy.
        assert_eq!(
            coord.begin(
                &ctrl,
                &perms,
                true,
                [0x33; 16],
                [0x44; 16],
                "gitlab.com",
                Duration::from_secs(30),
                now + Duration::from_secs(1),
            ),
            Err(WebAuthnRefusal::Busy)
        );

        // Wrong ceremony ID is rejected without disturbing active ceremony.
        assert_eq!(
            coord.accept_response(
                &ctrl,
                &perms,
                true,
                [0x99; 16],
                now + Duration::from_secs(2)
            ),
            Err(WebAuthnRefusal::Stale)
        );
        assert!(coord.active().is_some());

        // Matching signed response completes and returns to Idle.
        let completed = coord
            .accept_response(
                &ctrl,
                &perms,
                true,
                [0x11; 16],
                now + Duration::from_secs(2),
            )
            .unwrap();
        assert_eq!(completed.ceremony_id, [0x11; 16]);
        assert_eq!(coord.state(), &CeremonyState::Idle);
    }

    #[test]
    fn cancellation_by_cancellation_id_grant_revocation_disconnect_isolation_and_timeout_drop_late_responses()
     {
        let presentation = PresentationId::new();
        let now = Instant::now();
        let ctrl = attachment(Role::Control, 9, presentation);
        let perms = Permissions::unattended(
            &grant_with(true, false, true),
            AccessPath::Lan,
            presentation,
        )
        .unwrap();
        let revoked_perms = Permissions::unattended(
            &grant_with(true, false, false),
            AccessPath::Lan,
            presentation,
        )
        .unwrap();

        // 1. Cancellation matches cancellation_id (distinct from ceremony_id) -> NTE_USER_CANCELLED.
        let mut coord = WebAuthnCoordinator::new();
        coord
            .begin(
                &ctrl,
                &perms,
                true,
                [0xa1; 16],
                [0xb2; 16],
                "github.com",
                Duration::from_secs(30),
                now,
            )
            .unwrap();
        assert!(
            coord
                .cancel_by_cancellation_id([0xa1; 16], CancelReason::UserCancelled)
                .is_none(),
            "ceremony_id must not match cancellation_id"
        );
        let cancelled = coord
            .cancel_by_cancellation_id([0xb2; 16], CancelReason::UserCancelled)
            .unwrap();
        assert_eq!(cancelled.ceremony_id, [0xa1; 16]);
        assert_eq!(cancelled.cancellation_id, [0xb2; 16]);
        assert_eq!(cancelled.hresult, NTE_USER_CANCELLED);
        assert_eq!(
            coord.accept_response(
                &ctrl,
                &perms,
                true,
                [0xa1; 16],
                now + Duration::from_secs(1)
            ),
            Err(WebAuthnRefusal::Stale)
        );

        // 2. Live grant revoked before response delivery drops response.
        coord
            .begin(
                &ctrl,
                &perms,
                true,
                [0xc1; 16],
                [0xc2; 16],
                "github.com",
                Duration::from_secs(30),
                now,
            )
            .unwrap();
        assert_eq!(
            coord.accept_response(
                &ctrl,
                &revoked_perms,
                true,
                [0xc1; 16],
                now + Duration::from_secs(1)
            ),
            Err(WebAuthnRefusal::GrantRevoked)
        );
        assert_eq!(coord.state(), &CeremonyState::Idle);

        // 3. Explicit grant revoke / disconnect / isolation loss / timeout all cancel immediately.
        coord
            .begin(
                &ctrl,
                &perms,
                true,
                [0xd1; 16],
                [0xd2; 16],
                "github.com",
                Duration::from_secs(10),
                now,
            )
            .unwrap();
        let revoked = coord.on_grant_revoked().unwrap();
        assert_eq!(revoked.reason, CancelReason::GrantRevoked);
        assert_eq!(revoked.hresult, NTE_USER_CANCELLED);

        coord
            .begin(
                &ctrl,
                &perms,
                true,
                [0xe1; 16],
                [0xe2; 16],
                "github.com",
                Duration::from_secs(10),
                now,
            )
            .unwrap();
        let disc = coord.on_disconnect_or_handoff(9, Some(ctrl.id)).unwrap();
        assert_eq!(disc.reason, CancelReason::Disconnected);

        coord
            .begin(
                &ctrl,
                &perms,
                true,
                [0xf1; 16],
                [0xf2; 16],
                "github.com",
                Duration::from_secs(10),
                now,
            )
            .unwrap();
        let iso = coord.on_isolation_lost().unwrap();
        assert_eq!(iso.reason, CancelReason::IsolationLost);

        coord
            .begin(
                &ctrl,
                &perms,
                true,
                [0x12; 16],
                [0x34; 16],
                "github.com",
                Duration::from_secs(10),
                now,
            )
            .unwrap();
        assert!(coord.poll_timeout(now + Duration::from_secs(9)).is_none());
        let timed_out = coord.poll_timeout(now + Duration::from_secs(10)).unwrap();
        assert_eq!(timed_out.reason, CancelReason::Timeout);
        assert_eq!(timed_out.hresult, NTE_USER_CANCELLED);
    }
}
