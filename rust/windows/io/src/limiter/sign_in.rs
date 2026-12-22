//! Deferred RTSS frame-limit application for streams started before Windows sign-in.

use super::{
    State, apply_cap, follow_for, load, missing_provider_is_a_fault, recover, restore, rtss_op,
    state, sync_flags, unconfirmed_message,
};
use crate::rtss;
use butterpollo_media_policy::framegen::{Policy, Provider};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

pub(super) const WAITING_MESSAGE: &str =
    "Waiting for a signed-in Windows user before starting RTSS.";
/// Brief settle window after `WTSQueryUserToken` first succeeds before starting RTSS
/// ourselves, so Windows autostart can bring up the user's own RTSS instance first.
pub(super) const SIGN_IN_SETTLE: Duration = Duration::from_secs(2);
/// Retry delay and bound for transient RTSS startup failures right after sign-in.
pub(super) const SIGN_IN_RETRY_DELAY: Duration = Duration::from_secs(3);
pub(super) const MAX_SIGN_IN_RETRIES: u8 = 2;

/// Outcome of [`try_apply_pending_sign_in`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInApply {
    /// No deferred RTSS cap finished applying (nothing pending, still waiting for sign-in
    /// or settle/retry backoff, or another attempt is already running).
    Idle,
    /// The deferred RTSS cap finished (applied cleanly, applied with unconfirmed keys, or
    /// failed permanently); callers should refresh active and pending `display_limiter` warnings.
    Finished,
}

#[derive(Clone, Debug)]
pub(super) struct PendingSignIn {
    pub(super) root: PathBuf,
    pub(super) policy: Policy,
    pub(super) clamp_on: bool,
    pub(super) explicit: bool,
    /// Lease generation when this cap was deferred; prevents a background apply from
    /// committing after the lease ended.
    pub(super) lease_gen: u64,
    /// When a signed-in Windows user was first observed after deferral, to give
    /// Windows autostart [`SIGN_IN_SETTLE`] to bring up RTSS first.
    pub(super) signed_in_at: Option<Instant>,
    /// Earliest time for the next post-sign-in attempt after a transient failure.
    pub(super) next_try: Option<Instant>,
    /// Number of failed post-sign-in attempts so far (excluding `NoSignedInUser`).
    pub(super) retries: u8,
    /// `true` while [`try_apply_pending_sign_in`] is running outside [`state()`].
    pub(super) applying: bool,
}

impl PendingSignIn {
    pub(super) fn new(
        root: PathBuf,
        policy: Policy,
        clamp_on: bool,
        explicit: bool,
        lease_gen: u64,
    ) -> Self {
        Self {
            root,
            policy,
            clamp_on,
            explicit,
            lease_gen,
            signed_in_at: None,
            next_try: None,
            retries: 0,
            applying: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UserSessionProbe {
    SignedIn,
    NoUser,
    ProbeFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SignInReadiness {
    WaitForUser,
    WaitForSettle,
    WaitForRetry,
    ApplyNow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ApplyOutcome {
    Applied(Vec<String>),
    Unavailable,
    NoSignedInUser,
    Failed {
        message: String,
        restore_failed: bool,
    },
}

pub(super) fn sign_in_readiness(
    pending: &mut PendingSignIn,
    now: Instant,
    rtss_running: bool,
    user_session: UserSessionProbe,
) -> SignInReadiness {
    if pending.next_try.is_some_and(|at| now < at) {
        return SignInReadiness::WaitForRetry;
    }
    if rtss_running {
        return SignInReadiness::ApplyNow;
    }
    match user_session {
        UserSessionProbe::NoUser => {
            pending.signed_in_at = None;
            SignInReadiness::WaitForUser
        }
        // Do not hide real WTS/session lookup failures (such as ERROR_ACCESS_DENIED)
        // behind infinite deferral: let apply_cap run and surface the real error.
        UserSessionProbe::ProbeFailed => SignInReadiness::ApplyNow,
        UserSessionProbe::SignedIn => {
            let since = *pending.signed_in_at.get_or_insert(now);
            if now.saturating_duration_since(since) < SIGN_IN_SETTLE {
                SignInReadiness::WaitForSettle
            } else {
                SignInReadiness::ApplyNow
            }
        }
    }
}

pub(super) fn status_message(message: &str, waiting_for_sign_in: bool) -> &str {
    if !message.is_empty() {
        message
    } else if waiting_for_sign_in {
        WAITING_MESSAGE
    } else {
        "Limiter settings apply during streaming and restore after the last stream."
    }
}

/// Applies a live `retarget_rate` update directly to a deferred sign-in cap while no
/// background apply is in flight and the lease is not shared. Increments `retarget_gen`
/// so any previously queued retarget worker cannot overwrite this newer policy.
pub(super) fn retarget_pending(
    state: &mut State,
    root: PathBuf,
    policy: &Policy,
    clamp_on: bool,
    explicit: bool,
    rtss_available: Option<bool>,
) -> bool {
    if state.shared {
        return false;
    }
    let Some(pending) = state.pending_sign_in.as_ref() else {
        return false;
    };
    if pending.applying {
        return false;
    }
    let keep = policy.enabled
        && matches!(policy.provider, Provider::Auto | Provider::Rtss)
        && rtss_available.unwrap_or(true);
    if !keep {
        state.pending_sign_in = None;
    } else if let Some(pending) = state.pending_sign_in.as_mut() {
        pending.root = root;
        pending.policy = policy.clone();
        pending.clamp_on = clamp_on;
        pending.explicit = explicit;
    }
    state.retarget_gen = state.retarget_gen.wrapping_add(1);
    sync_flags(state);
    true
}

/// Installs a deferred sign-in cap from a live `retarget_rate` fallback, clearing any
/// superseded non-recovery error while preserving unresolved recovery ownership (`active == "rtss"`).
pub(super) fn defer_retarget_sign_in(
    state: &mut State,
    lease_gen: u64,
    root: PathBuf,
    policy: Policy,
    clamp_on: bool,
    explicit: bool,
) {
    if state.users == 0 || state.lease_gen != lease_gen || state.active != "none" {
        return;
    }
    state.message.clear();
    state.pending_sign_in = Some(PendingSignIn::new(
        root, policy, clamp_on, explicit, lease_gen,
    ));
    sync_flags(state);
}

pub(super) fn apply_pending_outcome(
    state: &mut State,
    pending: &PendingSignIn,
    outcome: ApplyOutcome,
    now: Instant,
    version: Option<[u16; 4]>,
) -> SignInApply {
    if state.users == 0 || state.lease_gen != pending.lease_gen {
        return SignInApply::Idle;
    }
    match outcome {
        ApplyOutcome::Applied(unsupported) => {
            state.active = "rtss".into();
            state.rate = Some(pending.policy.rate);
            let mut follow = follow_for(
                &pending.root,
                pending.policy.rate,
                pending.policy.follows_display,
                pending.clamp_on,
            );
            if (state.users > 1 || state.shared)
                && let Some(follow) = follow.as_mut()
            {
                follow.shared = true;
            }
            state.follow = follow;
            state.pending_sign_in = None;
            if unsupported.is_empty() {
                state.message.clear();
                tracing::info!(
                    rate = ?pending.policy.rate.rational(),
                    sync_limiter = pending.policy.sync_limiter,
                    rtss_version = ?version,
                    profile_sdk = rtss::profile_sdk(version),
                    "RTSS frame limit applied and verified"
                );
            } else {
                state.message = unconfirmed_message(&unsupported);
                tracing::warn!(
                    rate = ?pending.policy.rate.rational(),
                    sync_limiter = pending.policy.sync_limiter,
                    rtss_version = ?version,
                    profile_sdk = rtss::profile_sdk(version),
                    "RTSS frame limit applied but not verified: {}",
                    state.message
                );
            }
            sync_flags(state);
            SignInApply::Finished
        }
        ApplyOutcome::Unavailable => {
            state.active = "none".into();
            state.rate = None;
            state.message.clear();
            state.pending_sign_in = None;
            sync_flags(state);
            SignInApply::Finished
        }
        ApplyOutcome::NoSignedInUser => {
            if let Some(slot) = state
                .pending_sign_in
                .as_mut()
                .filter(|slot| slot.lease_gen == pending.lease_gen)
            {
                slot.applying = false;
                slot.signed_in_at = None;
            }
            sync_flags(state);
            SignInApply::Idle
        }
        ApplyOutcome::Failed {
            message,
            restore_failed,
        } => {
            if !restore_failed && pending.retries < MAX_SIGN_IN_RETRIES {
                if let Some(slot) = state
                    .pending_sign_in
                    .as_mut()
                    .filter(|slot| slot.lease_gen == pending.lease_gen)
                {
                    slot.applying = false;
                    slot.retries = slot.retries.saturating_add(1);
                    slot.next_try = Some(now + SIGN_IN_RETRY_DELAY);
                }
                tracing::info!(
                    root = %pending.root.display(),
                    retry = pending.retries + 1,
                    max_retries = MAX_SIGN_IN_RETRIES,
                    error = %message,
                    "RTSS was not ready right after sign-in; retrying shortly"
                );
                sync_flags(state);
                return SignInApply::Idle;
            }
            if restore_failed {
                tracing::warn!(
                    error = %message,
                    "frame limiter recovery remains pending; retaining exclusive limiter ownership"
                );
            } else {
                tracing::warn!(
                    root = %pending.root.display(),
                    error = %message,
                    "RTSS frame limiter could not be applied"
                );
                if missing_provider_is_a_fault(pending.explicit, pending.policy.provider, &message)
                {
                    tracing::warn!(
                        provider = pending.policy.provider.name(),
                        rtss_root = %pending.root.display(),
                        rtss_available = rtss::available(&pending.root),
                        error = %message,
                        "frame limiter has no available provider"
                    );
                }
            }
            state.active = if restore_failed {
                "rtss".into()
            } else {
                "none".into()
            };
            state.rate = None;
            state.message = message;
            state.pending_sign_in = None;
            sync_flags(state);
            SignInApply::Finished
        }
    }
}

/// Applies an active stream's deferred RTSS frame limit once a Windows user has signed in
/// (or RTSS has started). Runs outside the video/control loops; returns [`SignInApply::Finished`]
/// when callers should refresh active and pending `display_limiter` warnings.
pub fn try_apply_pending_sign_in() -> SignInApply {
    if !super::pending_sign_in() {
        return SignInApply::Idle;
    }
    let now = Instant::now();
    let snapshot = {
        let guard = state().lock().unwrap();
        match &guard.pending_sign_in {
            Some(pending)
                if guard.users > 0
                    && !pending.applying
                    && pending.next_try.is_none_or(|at| now >= at) =>
            {
                pending.clone()
            }
            _ => return SignInApply::Idle,
        }
    };
    let rtss_running = rtss::running(&snapshot.root);
    let user_session = if rtss_running || !crate::process::is_system() {
        UserSessionProbe::SignedIn
    } else {
        match crate::process::signed_in_user_state() {
            Ok(true) => UserSessionProbe::SignedIn,
            Ok(false) => UserSessionProbe::NoUser,
            Err(_) => UserSessionProbe::ProbeFailed,
        }
    };
    {
        let mut guard = state().lock().unwrap();
        if guard.users == 0 {
            return SignInApply::Idle;
        }
        let Some(pending) = guard
            .pending_sign_in
            .as_mut()
            .filter(|pending| pending.lease_gen == snapshot.lease_gen && !pending.applying)
        else {
            return SignInApply::Idle;
        };
        if sign_in_readiness(pending, now, rtss_running, user_session) != SignInReadiness::ApplyNow
        {
            return SignInApply::Idle;
        }
    }

    let _op = rtss_op().lock().unwrap();
    let (pending, directory, mut process) = {
        let mut guard = state().lock().unwrap();
        let state = &mut *guard;
        if state.users == 0 || state.active != "none" {
            return SignInApply::Idle;
        }
        let Some(pending) = state
            .pending_sign_in
            .as_mut()
            .filter(|pending| pending.lease_gen == snapshot.lease_gen && !pending.applying)
        else {
            return SignInApply::Idle;
        };
        pending.applying = true;
        let cloned = pending.clone();
        let directory = state.directory.clone();
        let process = state.process.take();
        (cloned, directory, process)
    };

    tracing::info!(
        root = %pending.root.display(),
        rate = ?pending.policy.rate.rational(),
        "user signed in; applying deferred RTSS frame limit"
    );

    let outcome = match recover(&directory) {
        Err(error) if crate::process::is_no_signed_in_user(&error) => ApplyOutcome::NoSignedInUser,
        Err(error) => ApplyOutcome::Failed {
            message: format!("{error:#}"),
            restore_failed: true,
        },
        Ok(()) => match load(&directory) {
            Err(error) => ApplyOutcome::Failed {
                message: format!("{error:#}"),
                restore_failed: true,
            },
            Ok(mut journal) => {
                if !rtss::available(&pending.root) {
                    ApplyOutcome::Unavailable
                } else {
                    match apply_cap(
                        &directory,
                        &mut journal,
                        &pending.root,
                        (pending.policy.rate, pending.policy.sync_limiter),
                        &mut process,
                    ) {
                        Ok(unsupported) => ApplyOutcome::Applied(unsupported),
                        Err(error) => {
                            let restore_failed = journal.rtss.is_some()
                                && match restore(&directory, &mut process, true) {
                                    Ok(()) => false,
                                    Err(restore_error) => {
                                        tracing::warn!(
                                            error = %format!("{restore_error:#}"),
                                            "RTSS frame limiter could not be restored after the failure"
                                        );
                                        true
                                    }
                                };
                            if !restore_failed && crate::process::is_no_signed_in_user(&error) {
                                ApplyOutcome::NoSignedInUser
                            } else {
                                ApplyOutcome::Failed {
                                    message: format!("{error:#}"),
                                    restore_failed,
                                }
                            }
                        }
                    }
                }
            }
        },
    };

    let version = matches!(outcome, ApplyOutcome::Applied(_))
        .then(|| rtss::version(&pending.root))
        .flatten();
    let stale_applied = {
        let mut guard = state().lock().unwrap();
        if guard.users == 0 || guard.lease_gen != pending.lease_gen {
            matches!(outcome, ApplyOutcome::Applied(_))
        } else {
            guard.process = process;
            let result =
                apply_pending_outcome(&mut guard, &pending, outcome, Instant::now(), version);
            drop(guard);
            return result;
        }
    };
    if stale_applied {
        let _ = restore(&directory, &mut process, false);
    }
    SignInApply::Idle
}
