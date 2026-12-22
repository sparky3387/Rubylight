//! Paired controller transitions using a real paired-device access journal and a scripted provider.

use super::*;
use crate::state::Client;
use crate::workstation::access::{Grant, Update, ViewerAccess};
use std::sync::Arc;

type Host = Coordinator<FakeProvider>;

pub(super) struct Desk {
    device: Paired,
    clients: [Client; 3],
}

impl Desk {
    pub(super) fn new() -> Self {
        let device = Paired::new(true);
        let peer = |id: &str, name: &str, cert_index: usize| Client {
            uuid: id.into(),
            name: name.into(),
            cert: crate::test_cert(cert_index),
            ..device.client.clone()
        };
        let clients = [
            device.client.clone(),
            peer("tablet", "Tablet", 0),
            peer("guest", "Guest", 1),
        ];
        let desk = Self { device, clients };
        desk.save(0);
        desk.save(1);
        desk.save(2);
        desk
    }

    fn save(&self, index: usize) {
        let store = &self.device.access;
        let snapshot = store.snapshot(&self.clients).unwrap();
        let entry = snapshot
            .devices
            .iter()
            .find(|d| d.name == self.clients[index].name)
            .unwrap();
        store
            .update(
                &self.clients,
                Update::Grant {
                    expected_revision: snapshot.revision,
                    id: entry.id.clone(),
                    grant: if index == 2 {
                        Grant::view_only()
                    } else {
                        Grant {
                            control: true,
                            files_write: true,
                            require_approval: true,
                            ..Grant::view_only()
                        }
                    },
                },
            )
            .unwrap();
    }

    pub(super) fn access(&self, index: usize) -> ControllerAccess {
        self.device
            .access
            .control_evidence(&self.clients, &self.clients[index], AccessPath::Lan)
            .unwrap()
    }

    fn start(&self) -> (Host, Attachment) {
        let mut host = Host::new(FakeProvider::new());
        let attempt = host
            .begin_paired_start(
                signed_in("laptop"),
                self.access(0),
                presentation(),
                LockPolicy::DisconnectOnLock,
            )
            .unwrap();
        let approval = allow(&mut host, attempt);
        let live = host
            .complete_paired_start(attempt, Some(approval), || {
                Some((signed_in("laptop"), self.access(0)))
            })
            .unwrap();
        (host, live.attachment)
    }

    fn request(
        &self,
        host: &mut Host,
        owner: &Attachment,
    ) -> Result<StartAttempt, CoordinatorError> {
        host.begin_paired_handoff(
            owner,
            signed_in("tablet"),
            self.access(1),
            PresentationId(Uuid::from_u128(2)),
        )
    }

    fn approve(
        &self,
        host: &mut Host,
        attempt: StartAttempt,
    ) -> Result<LiveSession, CoordinatorError> {
        let approval = allow(host, attempt);
        host.complete_paired_start(attempt, Some(approval), || {
            Some((signed_in("tablet"), self.access(1)))
        })
    }

    fn view(&self, index: usize) -> ViewerAccess {
        self.device
            .access
            .viewer_evidence(&self.clients, &self.clients[index], AccessPath::Lan)
            .unwrap()
    }

    pub(super) fn viewer(&self, host: &mut Host, owner: &Attachment, index: usize) -> Attachment {
        let device = signed_in(&self.clients[index].uuid);
        let attempt = host
            .begin_paired_viewer(owner, device.clone(), self.view(index))
            .unwrap();
        let reply = host
            .local_prompt(attempt)
            .is_some()
            .then(|| allow(host, attempt));
        host.complete_paired_viewer(attempt, reply, || Some((device.clone(), self.view(index))))
            .unwrap()
    }
}

#[test]
fn handoff_approval_is_specific_to_owner_profile_attempt_and_target() {
    let desk = Desk::new();
    let (mut host, owner) = desk.start();
    let action = host.queue(&owner, ActionKind::Input).unwrap();
    let mut stale = owner.clone();
    stale.input_generation = None;
    assert!(desk.request(&mut host, &stale).is_err());
    assert!(
        host.begin_paired_handoff(&owner, signed_in("laptop"), desk.access(0), presentation())
            .is_err()
    );
    assert_eq!(
        Desk::new().request(&mut host, &owner),
        Err(CoordinatorError::NotAuthenticated)
    );
    let attempt = desk.request(&mut host, &owner).unwrap();
    assert_eq!(desk.request(&mut host, &owner), Err(CoordinatorError::Busy));
    let prompt = host.local_prompt(attempt).unwrap();
    assert!(prompt.handoff && !prompt.resuming);
    assert_eq!(prompt.device_name, "Tablet");
    assert_ne!(prompt.presentation, owner.presentation);
    let stale = allow(&mut host, attempt);
    host.cancel_start(attempt).unwrap();
    let next = desk.request(&mut host, &owner).unwrap();
    assert_eq!(
        host.complete_paired_start(attempt, None, || panic!()),
        Err(CoordinatorError::StaleAttempt)
    );
    assert_eq!(
        host.complete_paired_start(next, Some(stale), || panic!()),
        Err(CoordinatorError::ConfirmationRequired)
    );
    let expired = desk.request(&mut host, &owner).unwrap();
    host.starting.as_mut().unwrap().paired.as_mut().unwrap().1 = Instant::now();
    assert!(host.local_prompt(expired).is_none());
    let last = desk.request(&mut host, &owner).unwrap();
    desk.save(1);
    assert!(host.local_prompt(last).is_none());
    assert!(host.expire_start());
    assert!(host.provider.applied.is_empty());
    assert_eq!(host.dispatch(action), Ok(ActionKind::Input));
    assert_eq!(host.published_frame().unwrap().sequence, 1);
}

#[test]
fn promotion_replaces_exact_viewer_only_after_approval() {
    let desk = Desk::new();
    let (mut host, owner) = desk.start();
    let target = desk.viewer(&mut host, &owner, 1);
    let other = desk.viewer(&mut host, &owner, 2);
    let action = host.queue(&owner, ActionKind::Input).unwrap();
    let attempt = desk.request(&mut host, &owner).unwrap();
    let approval = allow(&mut host, attempt);
    let mut reads = 0;
    assert_eq!(
        host.complete_paired_start(attempt, Some(approval), || {
            reads += 1;
            (reads == 1).then(|| (signed_in("tablet"), desk.access(1)))
        }),
        Err(CoordinatorError::NotAuthenticated)
    );
    assert!(host.provider.applied.is_empty());
    assert!(
        host.workstation()
            .unwrap()
            .validate_attachment(&target)
            .is_ok()
    );
    let pending = desk.request(&mut host, &owner).unwrap();
    let next = desk.approve(&mut host, pending).unwrap();
    assert_eq!(host.provider.applied.len(), 1);
    let effects = host.provider.applied[0].1;
    assert_eq!(effects.disconnect, Some(owner.id));
    assert_eq!(effects.replaced_viewer, Some(target.id));
    assert!(effects.release_input && effects.close_channels && effects.detach_peripherals);
    let policy = host.workstation().unwrap();
    assert!(policy.permissions("laptop").is_none());
    assert!(policy.validate_attachment(&target).is_err());
    assert!(policy.validate_attachment(&other).is_ok());
    assert!(policy.validate_attachment(&next.attachment).is_ok());
    assert!(host.dispatch(action).is_err());
    let pending = host.queue(&next.attachment, ActionKind::Input).unwrap();
    desk.save(0);
    assert!(host.published_frame().is_some());
    desk.save(1);
    assert!(host.published_frame().is_none());
    assert!(host.dispatch(pending).is_err());
    assert_eq!(host.phase(), CoordinatorPhase::Active);
    assert_eq!(host.workstation().unwrap().owner(), None);
    assert!(host.admit(attach_request(Role::Control, "laptop")).is_err());
    let attempt = host
        .begin_paired_resume(signed_in("tablet"), desk.access(1), presentation())
        .unwrap();
    assert!(host.local_prompt(attempt).unwrap().resuming);
    let returned = desk.approve(&mut host, attempt).unwrap();
    assert_ne!(returned.attachment.id, next.attachment.id);
    assert_eq!(host.provider.initialize_calls.len(), 1);
    assert!(host.provider.shutdown_attempts.is_empty());
}

#[test]
fn lost_approval_after_release_does_not_restore_either_owner_or_publish_pixels() {
    let desk = Desk::new();
    for change_at in [3, 4] {
        let (mut host, owner) = desk.start();
        let attempt = desk.request(&mut host, &owner).unwrap();
        let answer = allow(&mut host, attempt);
        let mut reads = 0;
        assert_eq!(
            host.complete_paired_start(attempt, Some(answer), || {
                reads += 1;
                let evidence = desk.access(1);
                if reads == change_at {
                    desk.save(1);
                }
                Some((signed_in("tablet"), evidence))
            }),
            Err(CoordinatorError::NotAuthenticated)
        );
        assert_eq!(reads, change_at);
        assert_eq!(host.provider.frame_calls.len(), change_at - 2);
        assert_eq!(host.phase(), CoordinatorPhase::Detached);
        assert!(host.published_frame().is_none());
        for name in ["laptop", "tablet"] {
            assert!(host.workstation().unwrap().permissions(name).is_none());
            assert!(host.grant(name, control_grant(presentation())).is_err());
            assert_eq!(
                host.resume(attach_request(Role::Control, name)),
                Err(CoordinatorError::ConfirmationRequired)
            );
        }
        let attempt = host
            .begin_paired_resume(signed_in("tablet"), desk.access(1), presentation())
            .unwrap();
        desk.approve(&mut host, attempt).unwrap();
        assert_eq!(host.provider.initialize_calls.len(), 1);
        assert!(host.provider.shutdown_attempts.is_empty());
    }
}

#[test]
fn failed_teardown_or_frame_never_turns_a_saved_grant_into_unattended_recovery() {
    let desk = Desk::new();
    for teardown in [true, false] {
        let (mut host, owner) = desk.start();
        let attempt = desk.request(&mut host, &owner).unwrap();
        host.provider.fail_effects = usize::from(teardown);
        if !teardown {
            host.provider.push_frame(Err(ProviderError::Unavailable));
        }
        let result = desk.approve(&mut host, attempt);
        if teardown {
            assert!(matches!(result, Err(CoordinatorError::CleanupFailed(_))));
            host.retry_cleanup().unwrap();
        } else {
            assert_eq!(
                result,
                Err(CoordinatorError::Provider(ProviderError::Unavailable))
            );
        }
        assert_eq!(host.phase(), CoordinatorPhase::Blocked);
        assert!(host.published_frame().is_none());
        for name in ["laptop", "tablet"] {
            assert!(host.workstation().unwrap().permissions(name).is_none());
            assert!(host.recover(attach_request(Role::Control, name)).is_err());
        }
        assert!(host.provider.shutdown_attempts.is_empty());
        assert!(host.owned_session().is_some());
    }
}

#[test]
fn losing_a_pinned_controller_before_the_close_callback_cancels_the_prompt_and_blocks_end() {
    let desk = Desk::new();
    let (mut host, owner) = desk.start();
    let connection = Arc::new(());
    host.pin_controller(&owner, Arc::downgrade(&connection))
        .unwrap();
    let attempt = desk.request(&mut host, &owner).unwrap();
    let answer = allow(&mut host, attempt);
    drop(connection);
    assert!(host.local_prompt(attempt).is_none());
    assert!(
        host.end(
            &signed_in("laptop"),
            owner.generation,
            EndConfirmation::EndConfirmed
        )
        .is_err()
    );
    assert_eq!(host.phase(), CoordinatorPhase::Detached);
    assert!(host.provider.shutdown_attempts.is_empty());
    assert_eq!(
        host.complete_paired_start(attempt, Some(answer), || panic!()),
        Err(CoordinatorError::StaleAttempt)
    );
    let resume = host
        .begin_paired_resume(signed_in("tablet"), desk.access(1), presentation())
        .unwrap();
    desk.approve(&mut host, resume).unwrap();
}

#[test]
fn returning_to_the_previous_device_never_revives_old_transfer_or_connection() {
    let desk = Desk::new();
    let (mut host, owner) = desk.start();
    let connection = Arc::new(());
    let old_id = Arc::downgrade(&connection);
    host.pin_controller(&owner, old_id.clone()).unwrap();
    let continuity = |host: &Host, owner: &Attachment| {
        host.workstation()
            .unwrap()
            .action_continuity(owner, ActionKind::FilesWrite)
            .unwrap()
    };
    let before = continuity(&host, &owner);
    let attempt = desk.request(&mut host, &owner).unwrap();
    assert_eq!(
        host.complete_paired_start(attempt, None, || panic!()),
        Err(CoordinatorError::ConfirmationRequired)
    );
    assert_eq!(continuity(&host, &owner), before);
    let attempt = desk.request(&mut host, &owner).unwrap();
    let tablet = desk.approve(&mut host, attempt).unwrap().attachment;
    assert!(
        host.handoff_control(&tablet, attach_request(Role::Control, "laptop"))
            .is_err()
    );
    let back = host
        .begin_paired_handoff(&tablet, signed_in("laptop"), desk.access(0), presentation())
        .unwrap();
    let approval = allow(&mut host, back);
    let fresh = host
        .complete_paired_start(back, Some(approval), || {
            Some((signed_in("laptop"), desk.access(0)))
        })
        .unwrap();
    assert_eq!(fresh.attachment.generation, owner.generation);
    assert_ne!(continuity(&host, &fresh.attachment), before);
    assert_ne!(fresh.attachment.id, owner.id);
    let next = Arc::new(());
    host.pin_controller(&fresh.attachment, Arc::downgrade(&next))
        .unwrap();
    drop(connection);
    assert!(host.member_lost(&old_id).unwrap().is_empty());
    assert!(host.queue(&owner, ActionKind::Input).is_err());
    assert!(host.queue(&fresh.attachment, ActionKind::Input).is_ok());
}

#[test]
fn handoff_is_cancelled_by_either_departure_roaming_lock_or_isolation_loss() {
    let desk = Desk::new();
    type Transition = fn(&mut Host);
    let cases: [Transition; 9] = [
        |host| {
            host.disconnect("laptop").unwrap();
        },
        |host| {
            host.disconnect("tablet").unwrap();
        },
        |host| {
            host.invalidate_access(Some("laptop")).unwrap();
        },
        |host| {
            host.invalidate_access(Some("tablet")).unwrap();
        },
        |host| {
            host.detach().unwrap();
        },
        |host| {
            host.on_local_lock().unwrap();
            host.on_local_unlock();
        },
        |host| {
            host.provider_lost().unwrap();
        },
        |host| {
            assert_eq!(
                host.recheck_access("tablet", AccessPath::Wan).unwrap().1,
                Err(Refusal::WanNotGranted)
            );
        },
        |host| {
            host.invalidate_access(None).unwrap();
        },
    ];
    for transition in cases {
        let (mut host, owner) = desk.start();
        desk.viewer(&mut host, &owner, 1);
        let attempt = desk.request(&mut host, &owner).unwrap();
        let reply = allow(&mut host, attempt);
        transition(&mut host);
        assert!(host.local_prompt(attempt).is_none());
        assert_eq!(
            host.complete_paired_start(attempt, Some(reply), || panic!()),
            Err(CoordinatorError::StaleAttempt)
        );
        let next = if host.workstation().unwrap().owner().is_some() {
            desk.request(&mut host, &owner).unwrap()
        } else {
            host.begin_paired_resume(signed_in("laptop"), desk.access(0), presentation())
                .unwrap()
        };
        assert!(host.local_prompt(next).is_some());
        assert!(host.provider.shutdown_attempts.is_empty());
    }
}

#[test]
fn paired_viewers_require_an_invitation_and_receive_only_the_presented_scope() {
    let desk = Desk::new();
    let (mut host, owner) = desk.start();
    assert_eq!(
        host.grant("guest", viewer_grant(presentation())),
        Err(CoordinatorError::ConfirmationRequired)
    );
    assert_eq!(
        host.admit(attach_request(Role::Viewer, "guest")),
        Err(CoordinatorError::ConfirmationRequired)
    );
    let before = host.published_frame().unwrap().clone();
    let attempt = host
        .begin_paired_viewer(&owner, signed_in("tablet"), desk.view(1))
        .unwrap();
    let prompt = host.local_prompt(attempt).unwrap();
    assert!(prompt.viewer && !prompt.handoff && !prompt.resuming);
    assert_eq!(prompt.device_name, "Tablet");
    assert_eq!(prompt.presentation, owner.presentation);
    assert_eq!(
        *prompt.grant,
        Grant {
            require_approval: true,
            ..Grant::view_only()
        }
    );
    let approval = allow(&mut host, attempt);
    assert_eq!(
        host.complete_paired_start(attempt, None, || panic!()),
        Err(CoordinatorError::StaleAttempt)
    );
    let member = host
        .complete_paired_viewer(attempt, Some(approval), || {
            Some((signed_in("tablet"), desk.view(1)))
        })
        .unwrap();
    assert_eq!(member.role, Role::Viewer);
    assert_eq!(member.input_generation, None);
    assert_eq!(member.presentation, owner.presentation);
    assert_eq!(host.published_frame(), Some(&before));
    assert_eq!(host.provider.frame_calls.len(), 1);
    assert_eq!(
        host.workstation().unwrap().permissions("tablet"),
        Some(&viewer_grant(owner.presentation))
    );
    assert!(host.audience(&member).is_err());
    assert!(
        host.begin_paired_viewer(&member, signed_in("guest"), desk.view(2))
            .is_err()
    );
    assert!(
        host.begin_paired_viewer(&owner, signed_in("tablet"), desk.view(1))
            .is_err()
    );
    let other = PresentationId(Uuid::from_u128(88));
    let policy = host.workstation().unwrap();
    for (presentation, secure_prompt) in [(other, false), (owner.presentation, true)] {
        assert!(
            policy
                .validate_presentation_frame(
                    &member,
                    &crate::workstation::PresentationFrame {
                        presentation,
                        secure_prompt
                    }
                )
                .is_err()
        );
    }
    for kind in [
        ActionKind::Input,
        ActionKind::FilesWrite,
        ActionKind::ClipboardRead,
        ActionKind::Terminal,
    ] {
        assert!(host.queue(&member, kind).is_err());
    }
    assert!(host.queue(&owner, ActionKind::Input).is_ok());
}

#[test]
fn viewer_approval_rechecks_both_parties_and_never_completes_another_request() {
    let desk = Desk::new();
    let (mut host, owner) = desk.start();
    let reserve = |host: &mut Host| {
        host.begin_paired_viewer(&owner, signed_in("tablet"), desk.view(1))
            .unwrap()
    };
    let first = reserve(&mut host);
    let expired = allow(&mut host, first);
    host.cancel_start(first).unwrap();
    let second = reserve(&mut host);
    assert_eq!(
        host.complete_paired_viewer(second, Some(expired), || panic!()),
        Err(CoordinatorError::ConfirmationRequired)
    );
    let third = reserve(&mut host);
    assert_eq!(
        host.complete_paired_viewer(third, None, || panic!()),
        Err(CoordinatorError::ConfirmationRequired)
    );
    let timeout = reserve(&mut host);
    let reply = allow(&mut host, timeout);
    host.starting.as_mut().unwrap().paired.as_mut().unwrap().1 = Instant::now();
    assert_eq!(
        host.complete_paired_viewer(timeout, Some(reply), || panic!()),
        Err(CoordinatorError::ConfirmationRequired)
    );
    for which in 0..3 {
        let attempt = reserve(&mut host);
        let reply = allow(&mut host, attempt);
        let mut reads = 0;
        assert!(
            host.complete_paired_viewer(attempt, Some(reply), || {
                reads += 1;
                let mut session = signed_in("tablet");
                let mut access = desk.view(1);
                if reads == 2 {
                    match which {
                        0 => session.signed_in = false,
                        1 => access.0.name.push_str(" renamed"),
                        _ => desk.save(1),
                    }
                }
                Some((session, access))
            })
            .is_err()
        );
        assert_eq!(reads, 2);
        assert!(host.audience(&owner).unwrap().is_empty());
        assert!(host.workstation().unwrap().permissions("tablet").is_none());
    }
    let last = reserve(&mut host);
    let reply = allow(&mut host, last);
    host.disconnect("laptop").unwrap();
    assert_eq!(
        host.complete_paired_viewer(last, Some(reply), || panic!()),
        Err(CoordinatorError::StaleAttempt)
    );
    assert_eq!(host.phase(), CoordinatorPhase::Detached);
}

#[test]
fn presenter_removes_one_visit_and_late_removal_cannot_touch_a_new_one() {
    let desk = Desk::new();
    let (mut host, owner) = desk.start();
    let one = desk.viewer(&mut host, &owner, 1);
    let two = desk.viewer(&mut host, &owner, 2);
    let audience = host.audience(&owner).unwrap();
    assert_eq!(audience.len(), 2);
    assert!(audience.iter().any(|a| a.id == two.id
        && a.name == "Guest"
        && a.current_presentation
        && a.path == AccessPath::Lan));
    assert!(host.stop_sharing_with(&two, one.id).is_err());
    assert!(host.stop_sharing_with(&owner, owner.id).is_err());
    host.stop_sharing_with(&owner, one.id).unwrap();
    let effects = host.provider.applied.last().unwrap().1;
    assert_eq!(effects.disconnect, Some(one.id));
    assert!(!effects.release_input && !effects.stop_media && !effects.detach_peripherals);
    assert!(host.workstation().unwrap().permissions("tablet").is_none());
    let replacement = desk.viewer(&mut host, &owner, 1);
    assert_ne!(replacement.id, one.id);
    assert!(host.stop_sharing_with(&owner, one.id).is_err());
    assert_eq!(host.audience(&owner).unwrap().len(), 2);
    let attempt = desk.request(&mut host, &owner).unwrap();
    let next = desk.approve(&mut host, attempt).unwrap().attachment;
    assert!(host.stop_sharing_with(&owner, two.id).is_err());
    assert!(host.stop_sharing_with(&next, replacement.id).is_err());
    let remaining = host.audience(&next).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, two.id);
    assert!(!remaining[0].current_presentation);
    host.stop_sharing_with(&next, two.id).unwrap();
    assert!(host.audience(&next).unwrap().is_empty());
    assert!(host.queue(&next, ActionKind::Input).is_ok());
}

#[test]
fn viewer_withdrawal_during_final_window_check_preserves_other_recipients() {
    use crate::workstation::presentation::feed::Output;
    struct Window<'a> {
        desk: &'a Desk,
        withdraw: &'a std::cell::Cell<bool>,
        close: &'a std::cell::Cell<Option<Arc<()>>>,
    }
    impl WindowSource for Window<'_> {
        type Image = ();
        type Encoded = ();
        fn recheck(&mut self) -> Result<(), ProviderError> {
            drop(self.close.take());
            if self.withdraw.replace(false) {
                self.desk.save(1);
            }
            Ok(())
        }
        fn acquire(&mut self) -> Result<Option<(Instant, ())>, ProviderError> {
            Ok(Some((Instant::now(), ())))
        }
        fn encode(&mut self, _: (), _: bool, _: u32) -> Result<Output<()>, ProviderError> {
            Ok(Output::Whole {
                data: (),
                independent: true,
            })
        }
        fn poll(&mut self) -> Result<Output<()>, ProviderError> {
            panic!()
        }
    }
    let desk = Desk::new();
    let (mut host, owner) = desk.start();
    let tablet = desk.viewer(&mut host, &owner, 1);
    let guest = desk.viewer(&mut host, &owner, 2);
    let withdraw = std::cell::Cell::new(false);
    let close = std::cell::Cell::new(None);
    let surface = Surface::open(&mut host, &owner, owner.presentation).unwrap();
    let mut feed = Feed::new(
        surface,
        Window {
            desk: &desk,
            withdraw: &withdraw,
            close: &close,
        },
    );
    let mut first = feed.subscribe(&mut host, &tablet).unwrap();
    let mut second = feed.subscribe(&mut host, &guest).unwrap();
    let mut presenter = feed.subscribe(&mut host, &owner).unwrap();
    assert!(feed.advance(&mut host, 10_000).unwrap());
    withdraw.set(true);
    assert!(
        feed.deliver(&mut host, &mut first, |_, _, _| panic!(
            "withdrawn viewer received pixels"
        ))
        .is_err()
    );
    assert!(!withdraw.get());
    assert!(
        feed.deliver(&mut host, &mut second, |_, _, _| true)
            .unwrap()
    );
    assert!(
        feed.deliver(&mut host, &mut presenter, |_, _, _| true)
            .unwrap()
    );
    assert_eq!(host.audience(&owner).unwrap().len(), 1);
    let transport = Arc::new(());
    host.pin_controller(&owner, Arc::downgrade(&transport))
        .unwrap();
    assert!(feed.advance(&mut host, 10_000).unwrap());
    close.set(Some(transport));
    assert!(
        feed.deliver(&mut host, &mut presenter, |_, _, _| panic!(
            "lost controller received pixels"
        ))
        .is_err()
    );
    assert!(host.workstation().unwrap().owner().is_none());
    assert!(
        feed.deliver(&mut host, &mut second, |_, _, _| true)
            .unwrap()
    );
    assert_eq!(host.phase(), CoordinatorPhase::Active);
    desk.save(2);
    assert!(
        host.workstation()
            .unwrap()
            .validate_attachment(&guest)
            .is_err()
    );
    host.reap_connections().unwrap();
    assert_eq!(host.phase(), CoordinatorPhase::Detached);
    assert!(host.provider.applied.last().unwrap().1.stop_media);
    assert!(host.provider.shutdown_attempts.is_empty());
}

#[test]
fn live_questions_observe_both_grants_and_presenter_loss_before_callbacks() {
    for sharing in [true, false] {
        for loss in 0..3 {
            let desk = Desk::new();
            let (mut host, owner) = desk.start();
            let connection = Arc::new(());
            host.pin_controller(&owner, Arc::downgrade(&connection))
                .unwrap();
            let attempt = if sharing {
                host.begin_paired_viewer(&owner, signed_in("tablet"), desk.view(1))
                    .unwrap()
            } else {
                desk.request(&mut host, &owner).unwrap()
            };
            let (window, mut decision) = host
                .prepare_local_approval(attempt, || true)
                .unwrap()
                .unwrap();
            assert!(window.body().contains("Tablet"));
            assert_eq!(window.body().contains("writing files"), !sharing);
            assert!(window.current());
            desk.save(2);
            assert!(window.current(), "unrelated journal update");
            match loss {
                0 => desk.save(0),
                1 => desk.save(1),
                _ => drop(connection),
            }
            assert!(!window.current());
            window.allow_once();
            assert!(matches!(
                decision.poll(&mut host),
                std::task::Poll::Ready(Err(CoordinatorError::ConfirmationRequired))
            ));
            assert!(host.workstation().unwrap().permissions("tablet").is_none());
            assert!(host.provider.applied.is_empty());
            if loss == 1 {
                assert!(host.queue(&owner, ActionKind::Input).is_ok());
            }
        }
    }
}

#[test]
fn desktop_switch_cancels_in_progress_viewer_approval_and_dialog() {
    let desk = Desk::new();
    let (mut host, owner) = desk.start();
    host.set_desktop_presentation_verified(true);

    // A paired viewer begins joining while the workstation is in Apps mode and
    // waits on a live local approval prompt.
    let attempt = host
        .begin_paired_viewer(&owner, signed_in("tablet"), desk.view(1))
        .unwrap();
    let (window, mut decision) = host
        .prepare_local_approval(attempt, || true)
        .unwrap()
        .unwrap();
    assert!(window.current());

    // Switching to Full Desktop must cancel that in-progress viewer approval so
    // it can never silently complete into the full desktop unapproved.
    host.switch_presentation(
        &owner,
        crate::workstation::PresentationTarget::Desktop,
        Some(crate::workstation::ViewerSharingDecision::DisconnectViewers),
    )
    .unwrap();
    assert!(!window.current());
    window.allow_once();
    assert!(matches!(
        decision.poll(&mut host),
        std::task::Poll::Ready(Err(CoordinatorError::StaleAttempt))
    ));
    assert_eq!(
        host.complete_paired_viewer(attempt, None, || Some((signed_in("tablet"), desk.view(1)))),
        Err(CoordinatorError::StaleAttempt)
    );
    assert!(host.workstation().unwrap().permissions("tablet").is_none());

    // Once already in Desktop, a same-target Desktop -> Desktop call must NOT
    // cancel a fresh viewer approval started under Desktop.
    let desktop_attempt = host
        .begin_paired_viewer(&owner, signed_in("tablet"), desk.view(1))
        .unwrap();
    let (desktop_window, mut desktop_decision) = host
        .prepare_local_approval(desktop_attempt, || true)
        .unwrap()
        .unwrap();
    assert!(desktop_window.current());
    host.switch_presentation(
        &owner,
        crate::workstation::PresentationTarget::Desktop,
        None,
    )
    .unwrap();
    assert!(desktop_window.current());
    desktop_window.allow_once();
    let approval = match desktop_decision.poll(&mut host) {
        std::task::Poll::Ready(Ok(approval)) => approval,
        std::task::Poll::Ready(Err(err)) => {
            panic!("expected Desktop viewer approval to survive no-op switch, got {err:?}")
        }
        std::task::Poll::Pending => {
            panic!("expected Desktop viewer approval to complete immediately")
        }
    };
    let joined = host
        .complete_paired_viewer(desktop_attempt, Some(approval), || {
            Some((signed_in("tablet"), desk.view(1)))
        })
        .unwrap();
    assert_eq!(joined.role, Role::Viewer);
}
