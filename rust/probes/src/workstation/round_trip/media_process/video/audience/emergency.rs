//! A local emergency stop fences queued paired video before coordinator
//! cleanup, detaches every member and keeps the worker alive. Later access
//! still needs fresh evidence and local approval even for unattended grants.
use super::*;
use host::provider::CoordinatorError;
use std::sync::atomic::Ordering::SeqCst;

#[test]
fn emergency_stop_fences_queued_media_then_detaches_without_restarting_worker() {
    let (mut fx, mut feed, mut owner) = open();
    let phone = share(&mut fx, "phone", Wan);
    let mut viewer = Visit::join(&mut fx.host, phone, &mut feed);
    let provider = fx.host.owned_session().unwrap().clone();
    let revision = fx.access.snapshot(&fx.roster).unwrap().revision;

    advance(&mut fx.host, &mut feed);
    owner.show(&mut fx.host, &mut feed, 1);
    viewer.show(&mut fx.host, &mut feed, 1);
    advance(&mut fx.host, &mut feed);

    let stop = fx.access.interrupt().unwrap();
    assert!(fx.access.interrupt().is_none());
    let laptop = fx.roster.iter().find(|c| c.uuid == "laptop").unwrap();
    let phone = fx.roster.iter().find(|c| c.uuid == "phone").unwrap();
    assert!(
        fx.access
            .control_evidence(&fx.roster, laptop, Lan)
            .is_none()
    );
    assert!(fx.access.viewer_evidence(&fx.roster, phone, Wan).is_none());
    assert!(owner.tls.server.connection_id().upgrade().is_some());
    assert!(viewer.tls.server.connection_id().upgrade().is_some());

    assert_eq!(fx.host.phase(), CoordinatorPhase::Active);
    assert_eq!(fx.host.workstation().unwrap().owner(), Some("laptop"));
    assert_eq!(fx.host.workstation().unwrap().attachments().count(), 2);

    // Queued delivery is fenced before cleanup takes the coordinator.
    assert!(
        feed.deliver_video(&mut fx.host, &mut owner.sender, 3000, |_, _, _| panic!(
            "controller received a stopped frame"
        ))
        .is_err()
    );
    assert!(
        feed.deliver_video(&mut fx.host, &mut viewer.sender, 3000, |_, _, _| panic!(
            "viewer received a stopped frame"
        ))
        .is_err()
    );
    // Delivery also eagerly reaps the revoked attachments.
    assert_eq!(fx.host.phase(), CoordinatorPhase::Detached);
    fx.host.emergency_disconnect(&stop).unwrap();
    assert!(fx.host.emergency_disconnect(&stop).is_err());
    assert_eq!(fx.host.phase(), CoordinatorPhase::Detached);
    assert_eq!(fx.host.workstation().unwrap().owner(), None);
    assert_eq!(fx.host.workstation().unwrap().attachments().count(), 0);
    assert!(fx.host.published_frame().is_none());
    assert_eq!(fx.host.owned_session(), Some(&provider));
    assert!(!fx.calls.worker_stopped.load(SeqCst));
    assert!(!fx.calls.signed_out.load(SeqCst));
    owner.expect_stale(&mut fx.host, &mut feed);
    viewer.expect_stale(&mut fx.host, &mut feed);
    assert_eq!(fx.access.snapshot(&fx.roster).unwrap().revision, revision);

    // Fresh evidence is available, but the previously unattended laptop now
    // requires local approval for the rest of this process.
    let lookup = fx.lookup();
    let access = lookup("laptop").unwrap().1;
    assert!(fx.access.viewer_evidence(&fx.roster, phone, Wan).is_some());
    let attempt = fx
        .host
        .begin_paired_resume(
            DeviceSession::new("laptop", true, true),
            access,
            fx.owner.presentation,
        )
        .unwrap();
    assert!(
        fx.host
            .local_prompt(attempt)
            .unwrap()
            .grant
            .require_approval
    );
    assert_eq!(
        fx.host
            .complete_paired_start(attempt, None, || lookup("laptop")),
        Err(CoordinatorError::ConfirmationRequired)
    );
    assert_eq!(fx.host.phase(), CoordinatorPhase::Detached);
}
