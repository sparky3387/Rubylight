//! Paired device choices for the verified controller of one live presentation.

use super::{Attachment, Book, ErrorCode, Instant, Shared, Unavailable, ViewerCandidate, wire};

impl Book {
    pub(super) fn viewer_candidates(&self, h: &Shared) -> Result<Vec<ViewerCandidate>, ErrorCode> {
        let paired = h.paired.read().map_err(|_| Unavailable)?;
        let mut candidates = h
            .work_access
            .viewer_candidates(&paired.clients)
            .ok_or(Unavailable)?;
        candidates.retain(|target| {
            // A viewer on the previous controller's presentation is
            // still attached and cannot accept a second invitation.
            target.current()
                && !self
                    .visits
                    .iter()
                    .any(|v| !v.fenced && v.key == target.device_key())
        });
        Ok(candidates)
    }

    pub(super) fn viewer_invitees(
        &self,
        h: &Shared,
        owner: &Attachment,
        attachment: &str,
    ) -> Result<Vec<wire::ViewerInvitee>, ErrorCode> {
        let now = Instant::now();
        Ok(self
            .viewer_candidates(h)?
            .into_iter()
            .map(|target| wire::ViewerInvitee {
                device: target.handle(attachment),
                name: target.name().to_owned(),
                invited: self.invitations.iter().any(|(id, candidate, until)| {
                    *id == owner.id && *until > now && candidate == &target
                }),
            })
            .collect())
    }
}
