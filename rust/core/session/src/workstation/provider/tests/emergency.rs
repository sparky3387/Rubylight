//! Exercise the local emergency switch without ending the Windows desktop.
use super::*;
use crate::workstation::{
    access::{self, EmergencyState},
    catalog::Endpoint,
};
use std::sync::{Arc, Mutex};

fn active(device: &Paired) -> (Coordinator<FakeProvider>, Attachment) {
    let mut host = Coordinator::new(FakeProvider::new());
    let attempt = device.reserve(&mut host);
    let live = host
        .complete_paired_start(attempt, None, || {
            Some((signed_in("laptop"), device.access()))
        })
        .unwrap();
    (host, live.attachment)
}

#[test]
fn shortcut_fences_busy_host_and_requires_fresh_approval_without_editing_grants() {
    let device = Paired::new(false);
    let clients = std::slice::from_ref(&device.client);
    let saved = device.access.snapshot(clients).unwrap();
    let journal = || std::fs::read(access::path(device._root.path())).unwrap();
    let before = journal();
    let access = device.access();
    let (host, owner) = active(&device);
    let session = host.owned_session().unwrap().clone();
    let host = Arc::new(Mutex::new(host));
    let endpoint = Endpoint::for_provider(device._root.path(), host.clone(), || {
        Some(Default::default())
    });
    let local = endpoint.local_control().unwrap();
    let initial = local.try_state().unwrap();
    assert!(initial.controller && !initial.pending && initial.viewers == 0);
    assert!(!local.requires_local_approval());
    let stop = {
        let mut busy = host.lock().unwrap();
        let action = busy.queue(&owner, ActionKind::Input).unwrap();
        assert!(local.try_state().is_none());
        let stop = local.interrupt().unwrap();
        assert!(local.interrupt().is_none());
        assert!(local.disconnect_pending() && !access.current());
        assert_eq!(
            device.access.snapshot(clients).unwrap().emergency,
            Some(EmergencyState::Disconnecting)
        );
        assert!(busy.dispatch(action).is_err());
        stop
    };
    local.disconnect(&stop).unwrap();
    assert!(!local.disconnect_pending() && local.requires_local_approval());
    assert!(!local.try_state().unwrap().controller);
    assert_eq!(local.disconnect(&stop), Err(CoordinatorError::StaleAttempt));
    let after = device.access.snapshot(clients).unwrap();
    assert_eq!(after.revision, saved.revision);
    assert_eq!(after.devices, saved.devices);
    assert_eq!(after.emergency, Some(EmergencyState::ApprovalRequired));
    assert_eq!(before, journal());
    let activity = serde_json::to_value(&after.activity).unwrap();
    assert_eq!(activity[0]["kind"], "emergency_disconnect");
    assert!(activity[0]["device"].is_null() && activity[0]["path"].is_null());
    assert!(!access.current());
    {
        let mut h = host.lock().unwrap();
        assert!(h.published_frame().is_none());
        let next = h
            .begin_paired_resume(signed_in("laptop"), device.access(), presentation())
            .unwrap();
        let approval = allow(&mut h, next);
        let resumed = h
            .complete_paired_start(next, Some(approval), || {
                Some((signed_in("laptop"), device.access()))
            })
            .unwrap();
        assert_ne!(resumed.attachment.id, owner.id);
        assert!(h.queue(&owner, ActionKind::Input).is_err());
        assert!(h.queue(&resumed.attachment, ActionKind::Input).is_ok());
        assert_eq!(h.owned_session(), Some(&session));
        assert_eq!(h.provider.initialize_calls.len(), 1);
        assert!(h.provider.shutdown_attempts.is_empty());
    }
    assert!(local.try_state().unwrap().joined_since(&initial));
    let later = device.access.interrupt().unwrap();
    assert!(local.disconnect(&stop).is_err());
    assert!(local.disconnect_pending());
    local.disconnect(&later).unwrap();
}

#[test]
fn pending_approval_closes_before_cleanup_and_never_starts_a_worker() {
    let device = Paired::new(true);
    let mut host = Coordinator::new(FakeProvider::new());
    let attempt = device.reserve(&mut host);
    let (window, mut decision) = host
        .prepare_local_approval(attempt, || true)
        .unwrap()
        .unwrap();
    assert!(host.local_state().pending && window.current());
    let stop = device.access.interrupt().unwrap();
    assert!(!window.current());
    window.allow_once();
    host.emergency_disconnect(&stop).unwrap();
    assert!(matches!(
        decision.poll(&mut host),
        std::task::Poll::Ready(Err(_))
    ));
    assert!(
        host.complete_paired_start(attempt, None, || panic!())
            .is_err()
    );
    assert_eq!(host.phase(), CoordinatorPhase::Idle);
    assert!(host.provider.initialize_calls.is_empty());
}

#[test]
fn failed_release_keeps_profile_closed_until_exact_cleanup_succeeds() {
    let d = Paired::new(false);
    let (mut host, _) = active(&d);
    let (mut other, _) = active(&Paired::new(false));
    let stop = d.access.interrupt().unwrap();
    assert_eq!(
        other.emergency_disconnect(&stop),
        Err(CoordinatorError::NotAuthenticated)
    );
    assert_eq!(other.phase(), CoordinatorPhase::Active);
    host.provider.fail_effects = 1;
    assert!(matches!(
        host.emergency_disconnect(&stop),
        Err(CoordinatorError::CleanupFailed(_))
    ));
    assert!(d.access.disconnect_pending());
    assert!(
        d.access
            .control_evidence(std::slice::from_ref(&d.client), &d.client, AccessPath::Lan)
            .is_none()
    );
    host.emergency_disconnect(&stop).unwrap();
    assert!(!d.access.disconnect_pending());
    assert!(!host.has_pending_cleanup());
    assert_eq!(host.phase(), CoordinatorPhase::Blocked);
    assert!(host.owned_session().is_some() && host.provider.shutdown_attempts.is_empty());
}
