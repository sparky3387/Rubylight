//! Per-direction local consent bindings for Nightjar Work audio.
//!
//! Playback and microphone consent are tracked independently and scoped to one
//! local [`WorkSession`] instance and its exact currently presented
//! [`FrameStamp`]. Only the active `Control` owner can bind or hold audio;
//! viewers are never permitted, and stopping, rebinding, handoff, disconnect,
//! loss or a new selection revision invalidates prior bindings immediately.

use super::{Consent, FrameStamp, Refusal, WorkSession};
use std::sync::{Arc, Weak};

/// One independent direction of local Work audio consent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioDirection {
    Playback,
    Microphone,
}

/// An explicit local Work audio consent token scoped to one local
/// [`WorkSession`] and exact presented [`FrameStamp`].
pub struct AudioBinding {
    local: Weak<Consent>,
    stamp: FrameStamp,
    direction: AudioDirection,
}

impl AudioBinding {
    pub const fn direction(&self) -> AudioDirection {
        self.direction
    }

    pub fn is_active(&self) -> bool {
        self.local.upgrade().is_some_and(|c| c.active())
    }

    /// Tie one stream's resources to consent, even when the adapter is
    /// idle. The client upgrades the weak reference only during an operation.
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
            .audio
            .slot(self.direction)
            .as_ref()
            .is_some_and(|active| self.local.ptr_eq(&Arc::downgrade(active)))
        {
            return Err(Refusal::StaleResponse);
        }
        session.check_presented_owner(self.stamp)?;
        Ok(self.stamp)
    }
}

#[derive(Debug)]
pub(super) struct AudioBindings {
    playback: Option<Arc<Consent>>,
    microphone: Option<Arc<Consent>>,
}

impl AudioBindings {
    pub(super) const fn new() -> Self {
        Self {
            playback: None,
            microphone: None,
        }
    }

    fn slot(&self, direction: AudioDirection) -> &Option<Arc<Consent>> {
        match direction {
            AudioDirection::Playback => &self.playback,
            AudioDirection::Microphone => &self.microphone,
        }
    }

    fn slot_mut(&mut self, direction: AudioDirection) -> &mut Option<Arc<Consent>> {
        match direction {
            AudioDirection::Playback => &mut self.playback,
            AudioDirection::Microphone => &mut self.microphone,
        }
    }

    pub(super) fn clear(&mut self) {
        self.playback = None;
        self.microphone = None;
    }
}

impl WorkSession {
    /// Begin one direction of Work audio only on an explicit local consent
    /// decision by the current owner of the presented frame. Rebinding the
    /// same direction invalidates prior tokens even for the same stamp,
    /// without disturbing the other direction.
    pub fn begin_audio(
        &mut self,
        stamp: FrameStamp,
        direction: AudioDirection,
    ) -> Result<AudioBinding, Refusal> {
        self.check_presented_owner(stamp)?;
        let consent = Consent::new(self)?;
        let binding = self.audio.slot_mut(direction).insert(consent);
        Ok(AudioBinding {
            local: Arc::downgrade(binding),
            stamp,
            direction,
        })
    }

    /// Stop one direction of Work audio, including on an explicit local audio
    /// route change, without disturbing the other direction.
    pub fn stop_audio(&mut self, direction: AudioDirection) {
        *self.audio.slot_mut(direction) = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        AttachRequest, AttachmentResponse, AttachmentResult, LossReason, PresentationId, Role,
        Scope, WorkOffer,
    };

    fn scope(presentation: u64, role: Role) -> Scope {
        Scope {
            presentation: PresentationId::new(presentation),
            role,
        }
    }

    fn attached(presentation: u64, role: Role, generation: u64) -> (WorkSession, FrameStamp) {
        let mut session = WorkSession::new();
        session.negotiate(WorkOffer::Compatible);
        let req = session
            .begin_attach(scope(presentation, role))
            .unwrap()
            .request;
        let response = AttachmentResponse {
            request: req.request,
            selection_revision: req.selection_revision,
            result: AttachmentResult::Affirmative {
                generation,
                isolation_verified: true,
                scope: req.scope,
            },
        };
        session.receive_attachment(response).unwrap();
        let stamp = FrameStamp {
            generation,
            selection_revision: req.selection_revision,
            presentation: req.scope.presentation,
        };
        (session, stamp)
    }

    fn reattach(session: &mut WorkSession, presentation: u64, generation: u64) -> FrameStamp {
        let req: AttachRequest = session
            .begin_attach(scope(presentation, Role::Control))
            .unwrap()
            .request;
        session
            .receive_attachment(AttachmentResponse {
                request: req.request,
                selection_revision: req.selection_revision,
                result: AttachmentResult::Affirmative {
                    generation,
                    isolation_verified: true,
                    scope: req.scope,
                },
            })
            .unwrap();
        let stamp = FrameStamp {
            generation,
            selection_revision: req.selection_revision,
            presentation: req.scope.presentation,
        };
        session.accept_frame(stamp).unwrap();
        stamp
    }

    #[test]
    fn audio_requires_presented_owner_for_both_directions() {
        let (mut owner, stamp) = attached(1, Role::Control, 7);
        for direction in [AudioDirection::Playback, AudioDirection::Microphone] {
            assert_eq!(
                owner.begin_audio(stamp, direction).err(),
                Some(Refusal::StaleFrame)
            );
        }

        owner.accept_frame(stamp).unwrap();
        let wrong_gen = FrameStamp {
            generation: 8,
            ..stamp
        };
        let wrong_rev = FrameStamp {
            selection_revision: stamp.selection_revision + 1,
            ..stamp
        };
        let wrong_pres = FrameStamp {
            presentation: PresentationId::new(2),
            ..stamp
        };
        for direction in [AudioDirection::Playback, AudioDirection::Microphone] {
            assert_eq!(
                owner.begin_audio(wrong_gen, direction).err(),
                Some(Refusal::StaleFrame)
            );
            assert_eq!(
                owner.begin_audio(wrong_rev, direction).err(),
                Some(Refusal::StaleFrame)
            );
            assert_eq!(
                owner.begin_audio(wrong_pres, direction).err(),
                Some(Refusal::PresentationMismatch)
            );
        }

        let (mut viewer, vstamp) = attached(1, Role::Viewer, 7);
        viewer.accept_frame(vstamp).unwrap();
        for direction in [AudioDirection::Playback, AudioDirection::Microphone] {
            assert_eq!(
                viewer.begin_audio(vstamp, direction).err(),
                Some(Refusal::NotOwner)
            );
        }
    }

    #[test]
    fn directions_are_independent_and_rebind_invalidates_same_direction() {
        let (mut owner, stamp) = attached(3, Role::Control, 9);
        owner.accept_frame(stamp).unwrap();

        let playback = owner.begin_audio(stamp, AudioDirection::Playback).unwrap();
        let mic = owner
            .begin_audio(stamp, AudioDirection::Microphone)
            .unwrap();
        let clipboard = owner.begin_clipboard(stamp).unwrap();
        assert_eq!(playback.direction(), AudioDirection::Playback);
        assert_eq!(mic.direction(), AudioDirection::Microphone);
        assert_eq!(playback.check(&owner), Ok(stamp));
        assert_eq!(mic.check(&owner), Ok(stamp));

        // Explicit local route change / stop on playback leaves microphone and clipboard intact.
        owner.stop_audio(AudioDirection::Playback);
        assert!(!playback.is_active());
        assert_eq!(playback.check(&owner), Err(Refusal::StaleResponse));
        assert!(mic.is_active());
        assert_eq!(mic.check(&owner), Ok(stamp));
        assert_eq!(clipboard.check(&owner), Ok(stamp));

        // Rebinding microphone with the exact same stamp invalidates the prior microphone binding.
        let playback2 = owner.begin_audio(stamp, AudioDirection::Playback).unwrap();
        let mic2 = owner
            .begin_audio(stamp, AudioDirection::Microphone)
            .unwrap();
        assert!(!mic.is_active());
        assert_eq!(mic.check(&owner), Err(Refusal::StaleResponse));
        assert_eq!(mic2.check(&owner), Ok(stamp));
        assert_eq!(playback2.check(&owner), Ok(stamp));

        // Stopping clipboard does not affect audio bindings.
        owner.stop_clipboard();
        assert_eq!(playback2.check(&owner), Ok(stamp));
        assert_eq!(mic2.check(&owner), Ok(stamp));

        // Stopping microphone leaves playback intact.
        owner.stop_audio(AudioDirection::Microphone);
        assert!(!mic2.is_active());
        assert_eq!(mic2.check(&owner), Err(Refusal::StaleResponse));
        assert_eq!(playback2.check(&owner), Ok(stamp));
    }

    #[test]
    fn binding_is_scoped_to_local_session_even_with_matching_stamp() {
        let (mut first, stamp_a) = attached(5, Role::Control, 11);
        first.accept_frame(stamp_a).unwrap();
        let (mut second, stamp_b) = attached(5, Role::Control, 11);
        second.accept_frame(stamp_b).unwrap();
        assert_eq!(stamp_a, stamp_b);

        let first_pb = first
            .begin_audio(stamp_a, AudioDirection::Playback)
            .unwrap();
        let second_pb = second
            .begin_audio(stamp_b, AudioDirection::Playback)
            .unwrap();
        assert_eq!(first_pb.check(&second), Err(Refusal::StaleResponse));
        assert_eq!(second_pb.check(&first), Err(Refusal::StaleResponse));
        assert_eq!(first_pb.check(&first), Ok(stamp_a));
        assert_eq!(second_pb.check(&second), Ok(stamp_b));
    }

    #[test]
    fn lifecycle_transitions_and_new_revisions_invalidate_both_directions() {
        // Handoff
        let (mut session, stamp) = attached(6, Role::Control, 12);
        session.accept_frame(stamp).unwrap();
        let pb = session
            .begin_audio(stamp, AudioDirection::Playback)
            .unwrap();
        let mic = session
            .begin_audio(stamp, AudioDirection::Microphone)
            .unwrap();
        session.handoff(12, stamp.selection_revision).unwrap();
        assert!(!pb.is_active() && !mic.is_active());
        assert_eq!(pb.check(&session), Err(Refusal::StaleResponse));
        assert_eq!(mic.check(&session), Err(Refusal::StaleResponse));

        // Loss reasons
        for reason in [
            LossReason::IsolationLost,
            LossReason::IdentityChanged,
            LossReason::Revoked,
            LossReason::BoundaryUnverified,
        ] {
            let (mut session, stamp) = attached(6, Role::Control, 12);
            session.accept_frame(stamp).unwrap();
            let pb = session
                .begin_audio(stamp, AudioDirection::Playback)
                .unwrap();
            let mic = session
                .begin_audio(stamp, AudioDirection::Microphone)
                .unwrap();
            session.lose(reason);
            assert!(!pb.is_active() && !mic.is_active());
            assert_eq!(pb.check(&session), Err(Refusal::StaleResponse));
            assert_eq!(mic.check(&session), Err(Refusal::StaleResponse));
        }

        // Disconnect, connection_lost, host_ended, unsupported offer
        for trigger in 0..4 {
            let (mut session, stamp) = attached(6, Role::Control, 12);
            session.accept_frame(stamp).unwrap();
            let pb = session
                .begin_audio(stamp, AudioDirection::Playback)
                .unwrap();
            let mic = session
                .begin_audio(stamp, AudioDirection::Microphone)
                .unwrap();
            match trigger {
                0 => {
                    session.disconnect();
                }
                1 => {
                    session.connection_lost();
                }
                2 => {
                    session.host_ended();
                }
                _ => {
                    session.negotiate(WorkOffer::UnsupportedConfiguration);
                }
            }
            assert!(!pb.is_active() && !mic.is_active());
            assert_eq!(pb.check(&session), Err(Refusal::StaleResponse));
            assert_eq!(mic.check(&session), Err(Refusal::StaleResponse));
        }

        // New revision on the same presentation and generation
        let (mut session, stamp) = attached(6, Role::Control, 12);
        session.accept_frame(stamp).unwrap();
        let pb = session
            .begin_audio(stamp, AudioDirection::Playback)
            .unwrap();
        let mic = session
            .begin_audio(stamp, AudioDirection::Microphone)
            .unwrap();
        let next = reattach(&mut session, 6, 12);
        assert_ne!(next.selection_revision, stamp.selection_revision);
        assert!(!pb.is_active() && !mic.is_active());
        assert_eq!(pb.check(&session), Err(Refusal::StaleResponse));
        assert_eq!(mic.check(&session), Err(Refusal::StaleResponse));
        let fresh = session.begin_audio(next, AudioDirection::Playback).unwrap();
        assert_eq!(fresh.check(&session), Ok(next));
    }
}
