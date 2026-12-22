//! One invitation shares the current presentation with one paired, signed-in
//! device. A guest receives no part of the controller's data or input grants.

use super::{
    Admission, Attachment, Coordinator, CoordinatorError, DeviceSession, LocalApproval, Refusal,
    Role, StartAttempt, WorkstationProvider,
};
use crate::workstation::{
    AccessPath, AttachmentId,
    access::{ControllerAccess, Outcome, ViewerAccess},
};
use std::time::Instant;

/// Host-only identity for a presenter to remove a specific recipient. Display
/// names need not be unique. Never use a name to select a device for removal.
pub struct AudienceMember {
    pub id: AttachmentId,
    pub name: String,
    pub path: AccessPath,
    pub current_presentation: bool,
}

impl<P: WorkstationProvider> Coordinator<P> {
    /// Called only on an explicit share by the current presenter. Do not
    /// take the presentation or any permissions from the joining client.
    pub fn begin_paired_viewer(
        &mut self,
        owner: &Attachment,
        device: DeviceSession,
        access: ViewerAccess,
    ) -> Result<StartAttempt, CoordinatorError> {
        self.reserve_member(
            Some(owner),
            device,
            access.0,
            owner.presentation,
            Role::Viewer,
            false,
        )
    }

    /// Consume the invitation once. Never change controllers or initialize
    /// a provider. A new viewer must subscribe and wait for a fresh keyframe.
    pub fn complete_paired_viewer(
        &mut self,
        attempt: StartAttempt,
        approval: Option<LocalApproval>,
        current: impl FnMut() -> Option<(DeviceSession, ViewerAccess)>,
    ) -> Result<Attachment, CoordinatorError> {
        let (device, expected, until) = self.approval_terms(attempt, approval, Role::Viewer)?;
        let record = expected.on_completion(Outcome::ViewerJoined, until);
        let result = self.attach_viewer(device, expected, until, current);
        record(result.is_ok());
        result
    }

    fn attach_viewer(
        &mut self,
        device: DeviceSession,
        expected: ControllerAccess,
        until: Instant,
        mut current: impl FnMut() -> Option<(DeviceSession, ViewerAccess)>,
    ) -> Result<Attachment, CoordinatorError> {
        let pending = self.starting.take().expect("checked viewer reservation");
        if !matches!(pending.admission, Admission::Viewer { .. }) {
            return Err(CoordinatorError::StaleAttempt);
        }
        let mut valid = || {
            current().is_some_and(|(auth, grant)| {
                auth == device
                    && grant.0.same_grant(&expected)
                    && grant.0.name == expected.name
                    && Instant::now() < until
            })
        };
        if !valid() {
            return Err(CoordinatorError::NotAuthenticated);
        }
        self.recheck_isolation()?;
        if !valid() {
            return Err(CoordinatorError::NotAuthenticated);
        }
        self.check_live_grant()?;
        self.reap_connections()?;
        if !self.reservation_current(&pending) {
            return Err(CoordinatorError::StaleAttempt);
        }
        let policy = self.require_policy_mut()?;
        // A past controller may have left this presentation. Never retain
        // their old control rights on a new view-only visit.
        let effects = policy.grant(&device.device, pending.request.grant);
        debug_assert!(effects.is_empty(), "reservation excludes attached targets");
        let viewer = match policy.admit_member(
            &device.device,
            Role::Viewer,
            expected.path,
            pending.request.presentation,
            Some(ViewerAccess(expected).into_permit()),
        ) {
            Ok(viewer) => viewer,
            Err(error) => {
                policy.revoke(&device.device);
                return Err(CoordinatorError::Policy(error));
            }
        };
        // A concurrent journal edit invalidates all copies before its
        // revocation callback can acquire the coordinator.
        if self.retired_owner().is_some()
            || self.controller_dropped()
            || self.input_release_failed()
            || !viewer.viewer_current()
            || Instant::now() >= until
        {
            self.revoke(&device.device)?;
            self.check_live_grant()?;
            self.reap_connections()?;
            return Err(CoordinatorError::StaleAttempt);
        }
        Ok(viewer)
    }

    fn check_presenter(&mut self, owner: &Attachment) -> Result<(), CoordinatorError> {
        if owner.role != Role::Control
            || self.start_access.as_ref().map(|(id, _)| *id) != Some(owner.id)
        {
            return Err(CoordinatorError::Policy(Refusal::NotPermitted));
        }
        self.recheck_isolation()?;
        self.require_policy_mut()?
            .validate_attachment(owner)
            .map_err(CoordinatorError::Policy)
    }

    /// Show active recipients only to the current presenter. A viewer left
    /// on a prior scope cannot follow the owner to a different presentation.
    pub fn audience(
        &mut self,
        owner: &Attachment,
    ) -> Result<Vec<AudienceMember>, CoordinatorError> {
        self.check_presenter(owner)?;
        Ok(self
            .require_policy_mut()?
            .attachments()
            .filter_map(|member| {
                let permit = member.viewer.as_ref()?;
                permit.current().then(|| AudienceMember {
                    id: member.id,
                    name: permit.name().to_owned(),
                    path: member.path,
                    current_presentation: member.presentation == owner.presentation,
                })
            })
            .collect())
    }

    /// End exactly this invitation, preserving the saved grant. A delayed
    /// button press cannot disconnect a re-invited device or a new controller.
    pub fn stop_sharing_with(
        &mut self,
        owner: &Attachment,
        id: AttachmentId,
    ) -> Result<(), CoordinatorError> {
        self.check_presenter(owner)?;
        let device = self
            .require_policy_mut()?
            .attachments
            .get(&id)
            .filter(|member| member.viewer.is_some() && member.viewer_current())
            .ok_or(CoordinatorError::Policy(Refusal::StaleAttachment))?
            .device
            .clone();
        self.disconnect(&device)?;
        Ok(())
    }

    /// Reap only the affected recipients. This also handles a grant edit
    /// while the presenter is offline and the last guest still has video.
    pub(super) fn reap_viewers(&mut self) -> Result<(), CoordinatorError> {
        while let Some(device) = self.policy.as_ref().and_then(|ws| {
            ws.attachments()
                .find(|member| !member.viewer_current())
                .map(|m| m.device.clone())
        }) {
            self.revoke(&device)?;
        }
        Ok(())
    }
}
