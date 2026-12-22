//! Local emergency disconnect. The profile has already withdrawn the
//! original grants from all live I/O before we acquire the coordinator.

use super::{Coordinator, CoordinatorError, WorkstationProvider};
use crate::workstation::access::Interruption;

impl<P: WorkstationProvider> Coordinator<P> {
    /// Retire the entire audience, any unanswered invitation and uncommitted
    /// transfers. Disconnect never ends the user's desktop or applications.
    /// The caller can retry the same ticket if worker cleanup fails.
    pub fn emergency_disconnect(&mut self, stop: &Interruption) -> Result<(), CoordinatorError> {
        if self.start_access.is_none()
            && self
                .starting
                .as_ref()
                .and_then(|s| s.paired.as_ref())
                .is_none()
        {
            return Err(CoordinatorError::NotAuthenticated);
        }
        self.disconnect_profile(stop)
    }

    /// The local endpoint has checked its profile even when an interrupted
    /// start already unwound and there is no longer an attachment to check.
    pub(in crate::workstation) fn disconnect_profile(
        &mut self,
        stop: &Interruption,
    ) -> Result<(), CoordinatorError> {
        if !stop.pending() {
            return Err(CoordinatorError::StaleAttempt);
        }
        let starting = self.starting.as_ref().and_then(|s| s.paired.as_ref());
        if self
            .start_access
            .as_ref()
            .is_some_and(|(_, access)| !stop.belongs_to(access))
            || starting.is_some_and(|(access, _)| !stop.belongs_to(access))
        {
            return Err(CoordinatorError::NotAuthenticated);
        }
        // Never convert a pending end or a failed start into a shutdown
        // through a disconnect. That cleanup belongs to its original owner.
        if let Some(cleanup) = &self.pending_cleanup {
            if cleanup.shutdown {
                return Err(CoordinatorError::CleanupPending);
            }
            self.retry_cleanup()?;
        }
        self.invalidate_access(None)?;
        self.controller = None;
        self.files.reconcile(None);
        if !stop.finish() {
            return Err(CoordinatorError::StaleAttempt);
        }
        Ok(())
    }

    pub(in crate::workstation) fn local_state(&self) -> super::super::catalog::LocalState {
        use super::super::Role;
        let mut state = super::super::catalog::LocalState {
            pending: self
                .starting
                .as_ref()
                .is_some_and(|s| self.reservation_current(s)),
            ..Default::default()
        };
        if let Some(policy) = &self.policy {
            for member in policy.attachments() {
                state.members.push(member.id);
                match member.role {
                    Role::Control => state.controller = true,
                    Role::Viewer => state.viewers += 1,
                }
            }
        }
        state
    }
}
