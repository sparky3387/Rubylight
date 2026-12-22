//! Exercise the real asynchronous consent boundary with a synthetic local window.
use super::*;
use approval::{ApprovalRequest, PendingApproval};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::task::Poll;

type Host = Coordinator<FakeProvider>;

fn ask(host: &mut Host, attempt: StartAttempt) -> (ApprovalRequest, PendingApproval) {
    host.prepare_local_approval(attempt, || true)
        .unwrap()
        .unwrap()
}

pub(super) fn allow(host: &mut Host, attempt: StartAttempt) -> LocalApproval {
    let (window, mut decision) = ask(host, attempt);
    assert!(window.current());
    assert!(decision.poll(host).is_pending());
    window.allow_once();
    let Poll::Ready(Ok(answer)) = decision.poll(host) else {
        panic!("live confirmation refused")
    };
    assert!(matches!(
        decision.poll(host),
        Poll::Ready(Err(CoordinatorError::StaleAttempt))
    ));
    answer
}

#[test]
fn browser_resume_preflight_preserves_the_paired_consent_requirement() {
    let device = Paired::new(true);
    let mut host = Host::new(FakeProvider::new());
    let start = device.reserve(&mut host);
    let first = allow(&mut host, start);
    let identity = || Some((signed_in("laptop"), device.access()));
    let original = host
        .complete_paired_start(start, Some(first), identity)
        .unwrap()
        .attachment;
    host.disconnect("laptop").unwrap();
    host.browser_control_ready(signed_in("laptop"), device.access(), original.presentation)
        .unwrap();
    let reserve = |host: &mut Host| {
        host.begin_browser_resume(signed_in("laptop"), device.access(), original.presentation)
            .unwrap()
    };
    let refused = reserve(&mut host);
    assert!(host.local_prompt(refused).is_some());
    assert!(matches!(
        host.complete_paired_start(refused, None, identity),
        Err(CoordinatorError::ConfirmationRequired)
    ));
    assert!(host.workstation().unwrap().owner().is_none());
    let next = reserve(&mut host);
    let consent = allow(&mut host, next);
    let holder = host
        .complete_paired_start(next, Some(consent), identity)
        .unwrap()
        .attachment;
    assert_ne!(original.id, holder.id);
    assert_eq!(holder.presentation, original.presentation);
    assert!(
        host.workstation()
            .unwrap()
            .validate_attachment(&original)
            .is_err()
    );
}

#[test]
fn one_question_only_and_no_wait_for_unattended_grants() {
    let device = Paired::new(true);
    let mut host = Host::new(FakeProvider::new());
    let attempt = device.reserve(&mut host);
    let (window, mut decision) = ask(&mut host, attempt);
    assert!(window.body().contains("Office"));
    assert!(host.local_prompt(attempt).is_none());
    assert!(matches!(
        host.prepare_local_approval(attempt, || true),
        Err(CoordinatorError::Busy)
    ));
    assert!(decision.poll(&mut host).is_pending());
    assert!(host.provider.initialize_calls.is_empty());
    drop(window);
    assert!(matches!(
        decision.poll(&mut host),
        Poll::Ready(Err(CoordinatorError::ConfirmationRequired))
    ));
    assert_eq!(host.phase(), CoordinatorPhase::Idle);
    let unattended = Paired::new(false);
    let next = unattended.reserve(&mut host);
    assert!(
        host.prepare_local_approval(next, || panic!())
            .unwrap()
            .is_none()
    );
    host.complete_paired_start(next, None, || {
        Some((signed_in("laptop"), unattended.access()))
    })
    .unwrap();
    assert_eq!(host.provider.initialize_calls.len(), 1);
}

#[test]
fn dropping_either_side_or_an_unused_answer_dismisses_the_original() {
    let device = Paired::new(true);
    let mut host = Host::new(FakeProvider::new());
    let first = device.reserve(&mut host);
    let (old, pending) = ask(&mut host, first);
    drop(pending);
    assert!(!old.current());
    let second = device.reserve(&mut host);
    let (window, mut pending) = ask(&mut host, second);
    old.allow_once();
    assert!(pending.poll(&mut host).is_pending());
    host.cancel_start(second).unwrap();
    assert!(!window.current());
    let third = device.reserve(&mut host);
    window.allow_once();
    assert!(matches!(
        pending.poll(&mut host),
        Poll::Ready(Err(CoordinatorError::StaleAttempt))
    ));
    drop(allow(&mut host, third));
    assert!(host.expire_start());
    let last = device.reserve(&mut host);
    let (window, _pending) = ask(&mut host, last);
    drop(host);
    assert!(!window.current());
}

#[test]
fn a_lock_timeout_denial_or_interrupted_console_never_initializes() {
    let device = Paired::new(true);
    let mut host = Host::new(FakeProvider::new());
    let first = device.reserve(&mut host);
    assert!(matches!(
        host.prepare_local_approval(first, || false),
        Err(CoordinatorError::ConfirmationRequired)
    ));
    let second = device.reserve(&mut host);
    let (window, mut reply) = ask(&mut host, second);
    let _ = host.on_local_lock();
    host.on_local_unlock();
    assert!(!window.current());
    window.allow_once();
    assert!(matches!(
        reply.poll(&mut host),
        Poll::Ready(Err(CoordinatorError::StaleAttempt))
    ));
    let next = device.reserve(&mut host);
    let (window, mut reply) = ask(&mut host, next);
    host.starting.as_mut().unwrap().paired.as_mut().unwrap().1 = Instant::now();
    assert!(matches!(
        reply.poll(&mut host),
        Poll::Ready(Err(CoordinatorError::ConfirmationRequired))
    ));
    assert!(!window.current());
    for click_first in [false, true] {
        let attempt = device.reserve(&mut host);
        let idle = Arc::new(AtomicBool::new(true));
        let check = idle.clone();
        let (window, mut reply) = host
            .prepare_local_approval(attempt, move || check.load(Ordering::Acquire))
            .unwrap()
            .unwrap();
        if click_first {
            window.allow_once();
            let Poll::Ready(Ok(answer)) = reply.poll(&mut host) else {
                panic!()
            };
            idle.store(false, Ordering::Release);
            assert_eq!(
                host.complete_paired_start(attempt, Some(answer), || panic!()),
                Err(CoordinatorError::ConfirmationRequired)
            );
        } else {
            idle.store(false, Ordering::Release);
            assert!(!window.current());
            idle.store(true, Ordering::Release);
            assert!(!window.current());
            window.allow_once();
            assert!(matches!(
                reply.poll(&mut host),
                Poll::Ready(Err(CoordinatorError::ConfirmationRequired))
            ));
        }
    }
    assert!(host.provider.initialize_calls.is_empty());
}

#[test]
fn same_generation_on_a_different_host_cannot_consume_the_answer() {
    let device = Paired::new(true);
    let mut first = Host::new(FakeProvider::new());
    let mut other = Host::new(FakeProvider::new());
    let attempt = device.reserve(&mut first);
    let wrong = device.reserve(&mut other);
    let (window, mut decision) = ask(&mut first, attempt);
    let (foreign, _foreign_decision) = ask(&mut other, wrong);
    assert!(matches!(
        decision.poll(&mut other),
        Poll::Ready(Err(CoordinatorError::StaleAttempt))
    ));
    assert!(window.current() && foreign.current());
    window.allow_once();
    let Poll::Ready(Ok(answer)) = decision.poll(&mut first) else {
        panic!()
    };
    assert_eq!(
        other.complete_paired_start(wrong, Some(answer), || panic!()),
        Err(CoordinatorError::ConfirmationRequired)
    );
    assert!(!foreign.current());
    assert!(first.expire_start());
    assert!(other.provider.initialize_calls.is_empty());
}

#[test]
fn lost_or_replaced_grants_and_unsafe_names_close_before_provider_work() {
    let mut device = Paired::new(true);
    let mut host = Host::new(FakeProvider::new());
    let first = device.reserve(&mut host);
    let (window, mut decision) = ask(&mut host, first);
    device.save(false);
    device.save(true);
    assert!(!window.current());
    window.allow_once();
    assert!(matches!(
        decision.poll(&mut host),
        Poll::Ready(Err(CoordinatorError::ConfirmationRequired))
    ));
    device.client.name = "Office\nApproved".into();
    let second = device.reserve(&mut host);
    assert!(matches!(
        host.prepare_local_approval(second, || true),
        Err(CoordinatorError::ConfirmationRequired)
    ));
    assert_eq!(host.phase(), CoordinatorPhase::Idle);
    assert!(host.provider.initialize_calls.is_empty());
}

#[test]
fn activity_reports_final_decisions_once_without_provider_details() {
    let device = Paired::new(true);
    let mut host = Host::new(FakeProvider::new());
    let current = || Some((signed_in("laptop"), device.access()));
    let rows = || {
        let snapshot = device
            .access
            .snapshot(std::slice::from_ref(&device.client))
            .unwrap();
        assert_eq!(snapshot.revision, 1, "admission does not change policy");
        serde_json::to_value(snapshot.activity).unwrap()
    };
    let expired = device.reserve(&mut host);
    let (window, mut decision) = ask(&mut host, expired);
    assert_eq!(rows().as_array().unwrap().len(), 1);
    host.starting.as_mut().unwrap().paired.as_mut().unwrap().1 = Instant::now();
    assert!(host.expire_start());
    assert_eq!(rows()[0]["kind"], "expired");
    window.allow_once();
    assert!(decision.poll(&mut host).is_ready());

    for cleanup_first in [false, true] {
        let declined = device.reserve(&mut host);
        let (window, mut decision) = ask(&mut host, declined);
        drop(window);
        if cleanup_first {
            assert!(host.expire_start());
        }
        assert!(decision.poll(&mut host).is_ready());
        assert_eq!(rows()[0]["kind"], "declined");
    }

    let failed = device.reserve(&mut host);
    let approval = allow(&mut host, failed);
    host.provider
        .push_frame(Err(ProviderError::failed("private-worker-detail")));
    assert!(
        host.complete_paired_start(failed, Some(approval), current)
            .is_err()
    );
    let entries = rows();
    assert_eq!(entries.as_array().unwrap().len(), 5);
    assert_eq!(entries[0]["kind"], "failed");
    assert_eq!(entries[0]["path"], "lan");
    assert_eq!(entries[0]["device"], "Office");
    assert!(!entries.to_string().contains("private-worker-detail"));
    assert!(host.complete_paired_start(failed, None, current).is_err());
    assert_eq!(entries, rows());
}

#[test]
fn paired_start_after_clean_end_accepts_consent_and_unattended_restart() {
    let device = Paired::new(true);
    let mut host = Host::new(FakeProvider::new());
    let current = || Some((signed_in("laptop"), device.access()));

    // First session: start with consent, then cleanly end while keeping the ended policy.
    let first_attempt = device.reserve(&mut host);
    let first_approval = allow(&mut host, first_attempt);
    let first = host
        .complete_paired_start(first_attempt, Some(first_approval), current)
        .unwrap()
        .attachment;
    host.end(
        &signed_in("laptop"),
        first.generation,
        EndConfirmation::EndConfirmed,
    )
    .unwrap();
    assert_eq!(host.phase(), CoordinatorPhase::Ended);
    assert_eq!(host.workstation().unwrap().phase(), Phase::Ended);

    // Cancelling a post-End reservation restores Ended rather than Idle and does not expire early.
    let cancelled = device.reserve(&mut host);
    assert!(cancelled.generation() > first.generation);
    assert!(!host.expire_start());
    assert!(host.local_prompt(cancelled).is_some());
    host.cancel_start(cancelled).unwrap();
    assert_eq!(host.phase(), CoordinatorPhase::Ended);

    // A consented paired Start after clean End succeeds at a strictly newer generation.
    let second_attempt = device.reserve(&mut host);
    assert!(second_attempt.generation() > cancelled.generation());
    let second_approval = allow(&mut host, second_attempt);
    let second = host
        .complete_paired_start(second_attempt, Some(second_approval), current)
        .unwrap()
        .attachment;
    assert_eq!(host.phase(), CoordinatorPhase::Active);
    assert_eq!(second.generation, second_attempt.generation());

    // End again and verify an unattended paired Start also passes prepare_local_approval.
    host.end(
        &signed_in("laptop"),
        second.generation,
        EndConfirmation::EndConfirmed,
    )
    .unwrap();
    assert_eq!(host.phase(), CoordinatorPhase::Ended);
    let unattended = Paired::new(false);
    let third_attempt = unattended.reserve(&mut host);
    assert!(third_attempt.generation() > second.generation);
    assert!(!host.expire_start());
    assert!(
        host.prepare_local_approval(third_attempt, || panic!())
            .unwrap()
            .is_none()
    );
    let third = host
        .complete_paired_start(third_attempt, None, || {
            Some((signed_in("laptop"), unattended.access()))
        })
        .unwrap()
        .attachment;
    assert_eq!(host.phase(), CoordinatorPhase::Active);
    assert_eq!(third.generation, third_attempt.generation());
}
