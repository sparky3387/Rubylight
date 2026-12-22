//! Check paired controller handoff against the durable access journal, real
//! coordinator lifecycle, loopback Work TLS members and synthetic audio.
//! Only in-memory OS/provider stand-ins from the desktop fixture are used.

#[path = "handoff/activity.rs"]
mod activity;

use super::{
    Calls, TestHost,
    binding::{Paired, TcpPair},
    clipboard::{client_for, rev},
    host,
};
use butterpollo_crypto::crypto::Identity;
use butterpollo_session::{native::VIEW, state::Client};
use host::{
    AccessPath::Lan,
    ActionKind, LockPolicy, PeripheralClass, PresentationId, Refusal,
    access::{AccessStore, ControllerAccess, Grant, Snapshot, Update},
    provider::{CoordinatorError, CoordinatorPhase, DeviceSession},
};
use nightjar_core::{
    work_audio,
    work_clipboard::{self, Access, Format, Item},
};
use std::{
    sync::{Arc, atomic::Ordering::SeqCst},
    time::Instant,
};

pub(super) fn confirm(
    host: &mut TestHost,
    attempt: host::provider::StartAttempt,
) -> host::provider::LocalApproval {
    let (window, mut decision) = host
        .prepare_local_approval(attempt, || true)
        .unwrap()
        .unwrap();
    assert!(window.current() && decision.poll(host).is_pending());
    std::thread::spawn(move || window.allow_once())
        .join()
        .unwrap();
    let std::task::Poll::Ready(Ok(answer)) = decision.poll(host) else {
        panic!("live synthetic confirmation refused")
    };
    assert!(matches!(
        decision.poll(host),
        std::task::Poll::Ready(Err(CoordinatorError::StaleAttempt))
    ));
    answer
}

fn paired(uuid: &str, name: &str) -> Client {
    Client {
        uuid: uuid.into(),
        name: name.into(),
        enabled: true,
        perm: VIEW,
        cert: Identity::generate().unwrap().certificate,
        extra: Default::default(),
    }
}

fn laptop_grant() -> Grant {
    Grant {
        control: true,
        clipboard_read: true,
        clipboard_write: true,
        ..Grant::view_only()
    }
}

fn tablet_grant(require_approval: bool) -> Grant {
    Grant {
        control: true,
        playback: true,
        require_approval,
        ..Grant::view_only()
    }
}

pub(super) fn set_grant(
    access: &AccessStore,
    roster: &[Client],
    name: &str,
    grant: Grant,
) -> Snapshot {
    let snapshot = access.snapshot(roster).unwrap();
    let id = snapshot
        .devices
        .iter()
        .find(|device| device.name == name)
        .unwrap()
        .id
        .clone();
    access
        .update(
            roster,
            Update::Grant {
                expected_revision: snapshot.revision,
                id,
                grant,
            },
        )
        .unwrap()
}

pub(super) struct Fixture {
    _root: tempfile::TempDir,
    pub(super) access: AccessStore,
    pub(super) roster: Vec<Client>,
    pub(super) calls: Arc<Calls>,
    pub(super) host: TestHost,
    pub(super) owner: host::Attachment,
    tablet: Client,
}

impl Fixture {
    fn new() -> Self {
        Self::with_rights(laptop_grant())
    }

    #[cfg(any(target_os = "linux", windows))]
    pub(super) fn competing() -> Self {
        let mut fx = Self::with_rights(Grant {
            files_write: true,
            ..laptop_grant()
        });
        fx.roster.push(paired("phone", "Phone"));
        set_grant(&fx.access, &fx.roster, "Phone", tablet_grant(true));
        fx
    }

    #[cfg(any(target_os = "linux", windows))]
    pub(super) fn lookup(
        &self,
    ) -> impl Fn(&str) -> Option<(DeviceSession, ControllerAccess)> + use<> {
        let store = self.access.clone();
        let roster = self.roster.clone();
        move |name| {
            let client = roster.iter().find(|c| c.uuid == name)?;
            Some((
                DeviceSession::new(name, true, true),
                store.control_evidence(&roster, client, Lan)?,
            ))
        }
    }

    fn with_rights(rights: Grant) -> Self {
        let root = tempfile::tempdir().unwrap();
        let access = AccessStore::new(root.path());
        let laptop = paired("laptop", "Laptop");
        let tablet = paired("tablet", "Tablet");
        let roster = vec![laptop.clone(), tablet.clone()];
        set_grant(&access, &roster, "Laptop", rights);
        set_grant(&access, &roster, "Tablet", tablet_grant(true));
        let (calls, mut host) = super::platform();
        let current = access
            .control_evidence(&roster, &laptop, Lan)
            .expect("laptop evidence from full roster");
        let device = DeviceSession::new(&laptop.uuid, true, true);
        let start = host
            .begin_paired_start(
                device.clone(),
                current,
                PresentationId::new(),
                LockPolicy::DisconnectOnLock,
            )
            .unwrap();
        let owner = host
            .complete_paired_start(start, None, || {
                Some((
                    device.clone(),
                    access.control_evidence(&roster, &laptop, Lan)?,
                ))
            })
            .unwrap()
            .attachment;
        Self {
            _root: root,
            access,
            roster,
            calls,
            host,
            owner,
            tablet,
        }
    }

    fn target(&self) -> DeviceSession {
        DeviceSession::new(&self.tablet.uuid, true, true)
    }

    fn target_access(&self) -> ControllerAccess {
        self.access
            .control_evidence(&self.roster, &self.tablet, Lan)
            .expect("tablet evidence from full roster")
    }

    fn current_tablet(&self) -> impl FnMut() -> Option<(DeviceSession, ControllerAccess)> + use<> {
        let access = self.access.clone();
        let roster = self.roster.clone();
        let tablet = self.tablet.clone();
        move || {
            Some((
                DeviceSession::new(&tablet.uuid, true, true),
                access.control_evidence(&roster, &tablet, Lan)?,
            ))
        }
    }

    fn revoke_all(&self) -> Snapshot {
        let snapshot = self.access.snapshot(&self.roster).unwrap();
        self.access
            .update(
                &self.roster,
                Update::RevokeAll {
                    expected_revision: snapshot.revision,
                },
            )
            .unwrap()
    }
}

fn assert_old_effective(fx: &mut Fixture) {
    assert_eq!(fx.host.phase(), CoordinatorPhase::Active);
    assert_eq!(fx.host.workstation().unwrap().owner(), Some("laptop"));
    assert!(fx.host.published_frame().is_some());
    assert!(
        fx.host
            .workstation()
            .unwrap()
            .validate_attachment(&fx.owner)
            .is_ok()
    );
    let action = fx.host.queue(&fx.owner, ActionKind::Input).unwrap();
    assert_eq!(fx.host.dispatch(action), Ok(ActionKind::Input));
    assert!(
        !fx.host
            .workstation()
            .unwrap()
            .attachments()
            .any(|attachment| attachment.device == "tablet")
    );
    assert!(
        fx.host
            .workstation()
            .unwrap()
            .permissions("tablet")
            .is_none()
    );
}

#[test]
fn paired_handoff_waits_for_approval_and_hands_fresh_authority_to_the_tablet() {
    let mut fx = Fixture::new();
    let provider = fx.host.owned_session().unwrap().clone();
    let old_sequence = fx.host.published_frame().unwrap().sequence;
    let target_presentation = PresentationId::new();

    // The old member opens before the handoff and stays alive across it.
    let (mut old_session, old_stamp) = client_for(&fx.host, &fx.owner);
    let mut old_pair = TcpPair::new(&fx.owner);
    let binding = old_session.begin_clipboard(old_stamp).unwrap();
    let (pending, req) = work_clipboard::Pending::new(
        &old_session,
        binding,
        Access {
            write: true,
            ..Default::default()
        },
    )
    .unwrap()
    .negotiate(&old_session, old_pair.client())
    .unwrap();
    let (copy_link, reply) = old_pair
        .request(&req, |s, r, send| {
            fx.host.bind_clipboard_tls(&fx.owner, s, r, send)
        })
        .unwrap();
    let mut old_board = pending
        .accept(&old_session, old_pair.client(), &reply, rev(1))
        .unwrap();
    let mut old_member = fx.host.open_channels(&fx.owner, old_pair.server).unwrap();
    assert_eq!(fx.host.sync_channels(&mut old_member), Ok(()));

    let tablet = fx.target();
    let access = fx.target_access();
    let attempt = fx
        .host
        .begin_paired_handoff(&fx.owner, tablet.clone(), access, target_presentation)
        .unwrap();
    let prompt = fx.host.local_prompt(attempt).unwrap();
    assert_eq!(prompt.device_name, "Tablet");
    assert!(prompt.handoff && !prompt.resuming);
    assert_eq!(prompt.path, Lan);
    assert_eq!(prompt.presentation, target_presentation);
    assert!(prompt.grant.playback && prompt.grant.require_approval && !prompt.grant.clipboard_read);

    // Approval is pending: the laptop keeps its authority and open member.
    assert_old_effective(&mut fx);
    assert_eq!(fx.host.sync_channels(&mut old_member), Ok(()));
    let queued_before_handoff = fx.host.queue(&fx.owner, ActionKind::Input).unwrap();
    let local_action = old_session.queue_input().unwrap();
    // Seal before approval but delay host receipt until the tablet is in control.
    let bytes = old_board
        .copy(&old_session, rev(2), Format::Text, |_, _| {
            Ok(Item::Text("synthetic".into()))
        })
        .unwrap();
    old_pair.client.send(&bytes).unwrap();

    let approval = confirm(&mut fx.host, attempt);
    let mut current = fx.current_tablet();
    let live = fx
        .host
        .complete_paired_start(attempt, Some(approval), &mut current)
        .unwrap();
    let new = live.attachment;
    assert_ne!(new.id, fx.owner.id);
    assert_eq!(new.device, "tablet");
    assert_eq!(new.generation, fx.owner.generation);
    assert_eq!(new.presentation, target_presentation);
    assert!(live.frame.sequence > old_sequence);
    assert_eq!(fx.host.phase(), CoordinatorPhase::Active);
    assert_eq!(fx.host.owned_session(), Some(&provider));
    assert_eq!(fx.host.workstation().unwrap().owner(), Some("tablet"));
    assert!(
        fx.host
            .workstation()
            .unwrap()
            .validate_attachment(&new)
            .is_ok()
    );
    assert!(
        fx.host
            .workstation()
            .unwrap()
            .validate_attachment(&fx.owner)
            .is_err()
    );
    assert!(
        fx.host
            .workstation()
            .unwrap()
            .permissions("laptop")
            .is_none()
    );

    // Old queued actions and the old attachment token are fenced.
    assert_eq!(
        fx.host.dispatch(queued_before_handoff),
        Err(CoordinatorError::Policy(Refusal::StaleAction))
    );
    assert_eq!(
        fx.host.queue(&fx.owner, ActionKind::Input),
        Err(CoordinatorError::Policy(Refusal::StaleAttachment))
    );
    let stale_pair = TcpPair::new(&fx.owner);
    assert_eq!(
        fx.host.open_channels(&fx.owner, stale_pair.server).err(),
        Some(host::connection::Error::Denied)
    );

    let delayed = old_member.transport().receive().unwrap();
    assert!(
        fx.host
            .paste_clipboard(&fx.owner, copy_link, rev(1), &delayed)
            .is_err()
    );
    assert_eq!(fx.calls.board.lock().unwrap().current(), rev(1));
    old_session
        .handoff(new.generation, old_stamp.selection_revision)
        .unwrap();
    assert!(old_session.dispatch_input(local_action).is_err());
    assert!(
        old_board
            .copy(&old_session, rev(3), Format::Text, |_, _| panic!(
                "retired clipboard read"
            ))
            .is_err()
    );

    // Only the tablet's saved rights now apply.
    let playback_kind = ActionKind::Peripheral(PeripheralClass::Playback);
    let playback = fx.host.queue(&new, playback_kind).unwrap();
    assert_eq!(fx.host.dispatch(playback), Ok(playback_kind));
    assert_eq!(
        fx.host.queue(&new, ActionKind::ClipboardRead),
        Err(CoordinatorError::Policy(Refusal::NotPermitted))
    );

    // The replacement TLS attachment binds a real audio route over loopback.
    let mut tls = TcpPair::new(&new);
    let (mut session, stamp) = client_for(&fx.host, &new);
    let (pending, binding) =
        work_audio::Pending::new(&mut session, stamp, work_audio::Direction::Playback)
            .unwrap()
            .negotiate(&session, tls.client())
            .unwrap();
    let (link, reply) = tls
        .request(&binding, |s, r, send| {
            fx.host.bind_audio_tls(&new, s, r, send)
        })
        .unwrap();
    let mut speaker = pending.accept(&session, tls.client(), &reply).unwrap();
    let mut new_member = fx.host.open_channels(&new, tls.server).unwrap();

    // Closing the old member late must not retire the new controller or member.
    assert!(fx.host.close_channels(&mut old_member).is_ok());
    assert_eq!(fx.host.phase(), CoordinatorPhase::Active);
    assert_eq!(fx.host.workstation().unwrap().owner(), Some("tablet"));
    assert!(new_member.transport().check_deadline().is_ok());
    let record = fx.host.playback(&new, link).unwrap().unwrap();
    new_member.transport().send(&record).unwrap();
    let record = tls.client.receive().unwrap();
    let now = Instant::now();
    speaker.receive_playback(&session, &record, now).unwrap();
    speaker
        .play(&session, now, |samples| {
            assert_eq!(samples, &[543; 480]);
            Ok(())
        })
        .unwrap();

    // Revoking and restoring the tablet grant invalidates the old authority.
    let revoked = fx.revoke_all();
    let tablet_id = revoked
        .devices
        .iter()
        .find(|device| device.name == "Tablet")
        .unwrap()
        .id
        .clone();
    fx.access
        .update(
            &fx.roster,
            Update::Grant {
                expected_revision: revoked.revision,
                id: tablet_id,
                grant: tablet_grant(true),
            },
        )
        .unwrap();
    assert_eq!(
        fx.host.queue(&new, ActionKind::Input),
        Err(CoordinatorError::Policy(Refusal::NotGranted))
    );
    assert_eq!(fx.host.phase(), CoordinatorPhase::Detached);
    assert!(fx.host.published_frame().is_none());
    assert!(
        fx.host
            .workstation()
            .unwrap()
            .permissions("tablet")
            .is_none()
    );

    // Returning requires a fresh paired approval, never the previous one.
    assert_eq!(
        fx.host.resume(host::provider::AttachRequest {
            device: tablet.clone(),
            role: host::Role::Control,
            path: Lan,
            presentation: target_presentation,
        }),
        Err(CoordinatorError::ConfirmationRequired)
    );
    let access = fx.target_access();
    let pending = fx
        .host
        .begin_paired_resume(tablet.clone(), access, target_presentation)
        .unwrap();
    assert!(fx.host.local_prompt(pending).unwrap().resuming);
    assert!(!fx.host.local_prompt(pending).unwrap().handoff);
    let mut current = fx.current_tablet();
    assert_eq!(
        fx.host.complete_paired_start(pending, None, &mut current),
        Err(CoordinatorError::ConfirmationRequired)
    );
    assert_eq!(fx.host.phase(), CoordinatorPhase::Detached);

    let access = fx.target_access();
    let pending = fx
        .host
        .begin_paired_resume(tablet, access, target_presentation)
        .unwrap();
    let approval = confirm(&mut fx.host, pending);
    let mut current = fx.current_tablet();
    let resumed = fx
        .host
        .complete_paired_start(pending, Some(approval), &mut current)
        .unwrap();
    assert_ne!(resumed.attachment.id, new.id);
    assert_eq!(fx.host.phase(), CoordinatorPhase::Active);
    assert_eq!(fx.host.workstation().unwrap().owner(), Some("tablet"));
    assert_eq!(fx.host.owned_session(), Some(&provider));
    assert_eq!(fx.calls.connected.load(SeqCst), 1);
    assert_eq!(fx.calls.bound.load(SeqCst), 1);
}

#[test]
fn cancelled_or_unapproved_handoff_and_changed_target_grant_keep_the_old_owner() {
    let mut fx = Fixture::new();
    let tablet = fx.target();
    let presentation = PresentationId::new();

    // Cancelling the local approval leaves the laptop attached and effective.
    let access = fx.target_access();
    let attempt = fx
        .host
        .begin_paired_handoff(&fx.owner, tablet.clone(), access, presentation)
        .unwrap();
    let prompt = fx.host.local_prompt(attempt).unwrap();
    assert!(prompt.handoff && !prompt.resuming);
    let stale = confirm(&mut fx.host, attempt);
    fx.host.cancel_start(attempt).unwrap();
    assert!(fx.host.local_prompt(attempt).is_none());
    let mut current = fx.current_tablet();
    assert_eq!(
        fx.host
            .complete_paired_start(attempt, Some(stale), &mut current),
        Err(CoordinatorError::StaleAttempt)
    );
    assert_old_effective(&mut fx);

    // Missing approval consumes only the reservation.
    let access = fx.target_access();
    let pending = fx
        .host
        .begin_paired_handoff(&fx.owner, tablet.clone(), access, presentation)
        .unwrap();
    let mut current = fx.current_tablet();
    assert_eq!(
        fx.host.complete_paired_start(pending, None, &mut current),
        Err(CoordinatorError::ConfirmationRequired)
    );
    assert!(fx.host.local_prompt(pending).is_none());
    assert_old_effective(&mut fx);

    // Changing the target's journal grant while waiting revokes its old
    // evidence; completion refuses and the old controller remains untouched.
    let access = fx.target_access();
    let pending = fx
        .host
        .begin_paired_handoff(&fx.owner, tablet, access, PresentationId::new())
        .unwrap();
    let approval = confirm(&mut fx.host, pending);
    set_grant(
        &fx.access,
        &fx.roster,
        "Tablet",
        Grant {
            terminal: true,
            ..tablet_grant(true)
        },
    );
    assert!(fx.host.local_prompt(pending).is_none());
    let mut current = fx.current_tablet();
    assert_eq!(
        fx.host
            .complete_paired_start(pending, Some(approval), &mut current),
        Err(CoordinatorError::NotAuthenticated)
    );
    assert_old_effective(&mut fx);
}
