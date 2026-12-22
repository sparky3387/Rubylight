//! Tests for frame limiter recovery, display-rate following, warnings, and RTSS confirmation.
use super::*;

#[test]
fn a_journal_with_nvidia_entries_is_not_dropped_silently() {
    let directory = std::env::temp_dir().join(format!("limiter-nvidia-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        path(&directory),
        r#"{"version":1,"rtss":null,"nvidia":[{"id":277041154,"before":{"effective":0,"override_value":null},"applied":60},{"id":11041231,"before":{"effective":0,"override_value":null},"applied":134497095}]}"#,
    )
    .unwrap();
    // The entries survive loading and are written back with the journal.
    let journal = load(&directory).unwrap();
    assert_eq!(journal.nvidia.len(), 2);
    let message = take_stale_nvidia(&directory).expect("a warning");
    assert!(message.contains("Max Frame Rate"), "{message}");
    assert!(message.contains("Vertical sync"), "{message}");
    assert!(message.contains("NVIDIA Control Panel"), "{message}");
    // Warned once: the entries are gone, the rest of the journal stays.
    assert!(load(&directory).unwrap().nvidia.is_empty());
    assert!(take_stale_nvidia(&directory).is_none());
    std::fs::remove_dir_all(&directory).unwrap();
}

/// A game that sets the stream's display to 60 Hz under the automatic
/// 60 fps cap: the cap comes off, and returns with a fast mode. One stream,
/// RTSS and an untroubled cap only.
#[test]
fn the_automatic_cap_follows_one_streams_display() {
    let followed = || State {
        users: 1,
        active: "rtss".into(),
        rate: Some(Rate(60_000)),
        follow: Some(Follow {
            id: 1,
            root: PathBuf::new(),
            rate: Rate(60_000),
            follows_display: true,
            standing_down: false,
            queue_clamp: false,
            clamped_rate: None,
            changing: false,
            failed: false,
            shared: false,
        }),
        ..State::default()
    };
    let mut state = followed();
    assert_eq!(wanted_change(&state, Rate(1_000_000)), None);
    assert_eq!(wanted_change(&state, Rate(120_000)), None);
    assert_eq!(wanted_change(&state, Rate(60_000)), Some(true));
    assert_eq!(wanted_change(&state, Rate(59_000)), Some(true));
    state.follow.as_mut().unwrap().standing_down = true;
    assert_eq!(wanted_change(&state, Rate(60_000)), None);
    assert_eq!(wanted_change(&state, Rate(1_000_000)), Some(false));
    // Nothing while a change is under way or after one failed.
    state.follow.as_mut().unwrap().changing = true;
    assert_eq!(wanted_change(&state, Rate(1_000_000)), None);
    let mut state = followed();
    state.follow.as_mut().unwrap().failed = true;
    assert_eq!(wanted_change(&state, Rate(60_000)), None);
    // A second stream shares the cap, also once the first has left; a cap the user
    // asked for has no `follow`.
    let mut state = followed();
    state.users = 2;
    assert_eq!(wanted_change(&state, Rate(60_000)), None);
    let mut state = followed();
    state.follow.as_mut().unwrap().shared = true;
    assert_eq!(wanted_change(&state, Rate(60_000)), None);
    let mut state = followed();
    state.follow = None;
    assert_eq!(wanted_change(&state, Rate(60_000)), None);
    let mut state = followed();
    state.active = "none".into();
    assert_eq!(wanted_change(&state, Rate(60_000)), None);
}

/// A game's mode change reaches the cap within one live tick (250 ms) instead of the
/// next 5 s timing window: the display is read at each tick while a cap follows it.
#[test]
fn a_followed_display_is_read_every_live_tick() {
    let mut state = State {
        users: 1,
        active: "rtss".into(),
        follow: Some(Follow {
            id: 1,
            root: PathBuf::new(),
            rate: Rate(60_000),
            follows_display: true,
            standing_down: false,
            queue_clamp: false,
            clamped_rate: None,
            changing: false,
            failed: false,
            shared: false,
        }),
        ..State::default()
    };
    assert!(follows(&state));
    // Also while the cap is off, to see the display get fast again.
    state.follow.as_mut().unwrap().standing_down = true;
    assert!(follows(&state));
    state.follow.as_mut().unwrap().shared = true;
    assert!(!follows(&state));
    state.follow.as_mut().unwrap().shared = false;
    state.follow.as_mut().unwrap().failed = true;
    assert!(!follows(&state));
    state.follow.as_mut().unwrap().failed = false;
    state.users = 2;
    assert!(!follows(&state));
    state.users = 1;
    state.follow = None;
    assert!(!follows(&state));
    // A stream's loop: ticks every 250 ms, a 5 s window; the game changes the mode
    // at each offset. The wait until the display is read next, with and without
    // the follow.
    let tick = 250u64;
    let delay = |following: bool, change_at: u64| {
        (1..)
            .map(|n| n * tick)
            .find(|at| *at >= change_at && display_read_due(at % 5_000 == 0, following))
            .unwrap()
            - change_at
    };
    let (mut before, mut after) = (0, 0);
    for change_at in (0..10_000).step_by(10) {
        before = before.max(delay(false, change_at));
        after = after.max(delay(true, change_at));
    }
    assert!(before >= 4_990, "{before}");
    assert!(after <= tick, "{after}");
}

/// The stream's end, or the crash watcher, finds the profile with the cap or
/// with the limit off (the stream's display was too slow for the cap): both
/// are the host's, and the user's own values come back. A limit the user set
/// during the stream stays.
#[test]
fn a_stood_down_limit_is_restored_like_the_cap() {
    let values = |limit: u32, denominator: u32, sync: u32| {
        BTreeMap::from([
            ("Limit".to_string(), Some(limit)),
            ("LimitDenominator".to_string(), Some(denominator)),
            ("SyncLimiter".to_string(), Some(sync)),
        ])
    };
    for (name, during, after) in [
        ("cap", values(60, 1, 2), values(120, 1, 1)),
        ("off", values(0, 1, 2), values(120, 1, 1)),
        // 90 is the user's; the sync mode still holds the host's value.
        ("edited", values(90, 1, 2), values(90, 1, 1)),
    ] {
        let directory =
            std::env::temp_dir().join(format!("limiter-stood-down-{name}-{}", std::process::id()));
        let root = directory.join("rtss");
        std::fs::create_dir_all(root.join("Profiles")).unwrap();
        let profile = |values: &BTreeMap<String, Option<u32>>| {
            rtss::replace("[Framerate]\nCustom=keep\n", values).unwrap()
        };
        std::fs::write(root.join("Profiles/Global"), profile(&during)).unwrap();
        let journal = Journal {
            version: 1,
            rtss: Some(RtssChange {
                root: root.clone(),
                before: values(120, 1, 1),
                applied: values(60, 1, 2),
                disabled: false,
                stood_down: Some(no_limit()),
                clamped: None,
                previous_clamped: None,
            }),
            nvidia: Vec::new(),
        };
        butterpollo_session::state::write_json(&path(&directory), &journal).unwrap();
        recover(&directory).unwrap();
        let restored = rtss::properties(&rtss::read(&root).unwrap()).unwrap();
        assert_eq!(restored, after, "{name}");
        assert!(load(&directory).unwrap().rtss.is_none(), "{name}");
        std::fs::remove_dir_all(&directory).unwrap();
    }
    // A journal written before the limit could stand down reads as before.
    let old: RtssChange = serde_json::from_str(
        r#"{"root":"C:/rtss","before":{"Limit":120},"applied":{"Limit":60},"disabled":false}"#,
    )
    .unwrap();
    assert!(old.stood_down.is_none());
    assert!(!serde_json::to_string(&old).unwrap().contains("stood_down"));
}

/// A stream to a virtual display with `frame_limiter_provider = none` used
/// to warn "frame limiter has no available provider" at every launch,
/// although limiting was turned off on purpose.
#[test]
fn a_missing_provider_is_a_fault_only_when_a_cap_was_asked_for() {
    assert!(!missing_provider_is_a_fault(false, Provider::None, ""));
    assert!(!missing_provider_is_a_fault(true, Provider::None, ""));
    // The automatic virtual-display cap on a host without RTSS.
    assert!(!missing_provider_is_a_fault(false, Provider::Auto, ""));
    assert!(missing_provider_is_a_fault(true, Provider::Auto, ""));
    assert!(missing_provider_is_a_fault(false, Provider::Rtss, ""));
    assert!(missing_provider_is_a_fault(
        false,
        Provider::Auto,
        "RTSS did not confirm"
    ));
}

/// The automatic virtual-display cap is the automatic one only where RTSS can apply it;
/// `none` is off on purpose, not a missing provider.
#[test]
fn a_provider_is_usable_only_when_rtss_is_there_and_a_limiter_is_asked_for() {
    let missing = std::env::temp_dir().join(format!("limiter-no-rtss-{}", std::process::id()));
    let text = format!("rtss_install_path={}\n", missing.display());
    for provider in ["auto", "rtss"] {
        let config = Config::parse(&format!("{text}frame_limiter_provider={provider}")).unwrap();
        assert!(!provider_usable(&config), "{provider}");
    }
    let off = Config::parse(&format!("{text}frame_limiter_provider=none")).unwrap();
    assert!(!provider_usable(&off));
}

#[test]
fn limiter_reports_missing_and_failed_providers() {
    assert!(
        limiter_warning(true, true, "none", "", (None, None))
            .unwrap()
            .contains("not applied")
    );
    assert!(
        limiter_warning(true, true, "rtss", "recovery pending", (None, None))
            .unwrap()
            .contains("recovery pending")
    );
    assert!(limiter_warning(false, true, "none", "", (None, None)).is_none());
    // The automatic virtual-display cap on a host without RTSS is not a fault.
    assert!(limiter_warning(true, false, "none", "", (None, None)).is_none());
    assert!(
        limiter_warning(true, false, "none", "RTSS did not confirm", (None, None))
            .unwrap()
            .contains("(RTSS did not confirm)")
    );
    assert!(
        !limiter_warning(true, true, "none", "", (None, None))
            .unwrap()
            .contains("()")
    );
    assert!(limiter_warning(true, true, "rtss", "", (None, None)).is_none());
    assert!(
        limiter_warning(
            true,
            true,
            "rtss",
            "",
            (Some(Rate(116_000)), Some(Rate(60_000)))
        )
        .unwrap()
        .contains("60 fps")
    );
    assert!(limiter_warning(false, true, "rtss", "", (None, Some(Rate(60_000)))).is_some());
    assert!(
        limiter_warning(
            true,
            true,
            "rtss",
            "",
            (Some(Rate(60_000)), Some(Rate(60_000)))
        )
        .is_none()
    );
}

/// RL56's 3.4.0: "RTSS did not confirm restoration of LimitDenominator"
/// at every stream end and start, the limiter held for good.
#[test]
fn a_restoration_rtss_states_otherwise_or_cannot_report_is_confirmed() {
    let restored = |wanted: &_, reported: &_| confirmed(wanted, reported, false);
    let map = |values: &[(&str, Option<u32>)]| -> BTreeMap<String, Option<u32>> {
        values.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    };
    let all = |limit, denominator, sync| {
        map(&[
            ("Limit", limit),
            ("LimitDenominator", denominator),
            ("SyncLimiter", sync),
        ])
    };
    let wanted = all(Some(0), Some(1000), Some(0));
    // No limit: any denominator is no cap.
    assert_eq!(
        restored(&wanted, &all(Some(0), Some(1), Some(0))),
        Ok(vec![])
    );
    // The same cap stated another way, a zero denominator as 1.
    let wanted = all(Some(2997), Some(25), Some(1));
    assert_eq!(
        restored(&wanted, &all(Some(11988), Some(100), Some(1))),
        Ok(vec![])
    );
    assert_eq!(
        restored(
            &all(Some(60), Some(0), None),
            &all(Some(60), Some(1), Some(1))
        ),
        Ok(vec![])
    );
    // A key this RTSS doesn't report is named, not pending, but never
    // the limit itself.
    assert_eq!(
        restored(&wanted, &all(Some(2997), None, Some(1))),
        Ok(vec!["LimitDenominator".to_string()])
    );
    assert_eq!(
        restored(&wanted, &all(None, None, None)),
        Err("Limit".to_string())
    );
    // Another cap, or another sync mode, is a failed restoration.
    assert_eq!(
        restored(&wanted, &all(Some(2997), Some(1), Some(1))),
        Err("LimitDenominator".to_string())
    );
    assert_eq!(
        restored(
            &all(Some(0), Some(1), Some(1)),
            &all(Some(120), Some(1), Some(1))
        ),
        Err("Limit".to_string())
    );
    assert_eq!(
        restored(&wanted, &all(Some(2997), Some(25), Some(0))),
        Err("SyncLimiter".to_string())
    );
    // Only the denominator to restore: the user's later limit stays.
    assert_eq!(
        restored(
            &map(&[("LimitDenominator", Some(1))]),
            &all(Some(0), Some(1000), Some(1))
        ),
        Ok(vec![])
    );
    assert_eq!(
        restored(
            &map(&[("LimitDenominator", Some(1))]),
            &all(Some(90), Some(1000), Some(1))
        ),
        Err("LimitDenominator".to_string())
    );
}

/// The coordinator's review of the fix above: a stream's cap RTSS
/// doesn't report back is never "applied and verified".
#[test]
fn a_stream_cap_rtss_cannot_report_is_not_confirmed() {
    let all = |limit, denominator, sync| -> BTreeMap<String, Option<u32>> {
        [
            ("Limit", limit),
            ("LimitDenominator", denominator),
            ("SyncLimiter", sync),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
    };
    let applied = |wanted: &_, reported: &_| confirmed(wanted, reported, true);
    let fractional = all(Some(2997), Some(25), Some(1));
    // Nothing reported: nothing confirmed.
    assert_eq!(
        applied(&fractional, &all(None, None, None)),
        Err("Limit".to_string())
    );
    // 2997 without its denominator could be 2997 fps.
    assert_eq!(
        applied(&fractional, &all(Some(2997), None, Some(1))),
        Err("LimitDenominator".to_string())
    );
    // A whole cap needs no denominator; what isn't reported is named, and
    // the console says so.
    let whole = all(Some(60), Some(1), Some(1));
    assert_eq!(
        applied(&whole, &all(Some(60), None, None)),
        Ok(vec![
            "LimitDenominator".to_string(),
            "SyncLimiter".to_string()
        ])
    );
    assert_eq!(applied(&whole, &whole), Ok(vec![]));
    let message = unconfirmed_message(&["SyncLimiter".to_string()]);
    assert!(message.contains("SyncLimiter"), "{message}");
    let warning = limiter_warning(true, true, "rtss", &message, (None, None)).unwrap();
    assert!(warning.contains("not fully applied"), "{warning}");
}

#[test]
fn staged_clamp_transitions_preserve_ownership_of_previously_live_clamp() {
    let pair = |limit, denom| {
        BTreeMap::from([
            ("Limit".to_string(), Some(limit)),
            ("LimitDenominator".to_string(), Some(denom)),
        ])
    };
    let c1 = pair(873, 10);
    let c2 = pair(750, 10);
    let change = RtssChange {
        root: PathBuf::new(),
        before: pair(0, 1),
        applied: BTreeMap::from([
            ("Limit".into(), Some(120)),
            ("LimitDenominator".into(), Some(1)),
            ("SyncLimiter".into(), Some(1)),
        ]),
        disabled: false,
        stood_down: Some(no_limit()),
        clamped: Some(c2.clone()),
        previous_clamped: Some(c1.clone()),
    };
    // If `rtss::apply` failed or crashed while stepping C1 -> C2 or standing down, C1 is still ours.
    assert!(change.ours("Limit", &c1));
    assert!(change.ours("LimitDenominator", &c1));
    assert!(change.ours("Limit", &c2));
    assert!(change.ours("Limit", &no_limit()));
    assert!(!change.ours("Limit", &pair(144, 1)));
}

#[test]
fn rtss_ours_recognizes_equivalent_fractional_caps_and_omitted_defaults() {
    let map = |items: &[(&str, Option<u32>)]| -> BTreeMap<String, Option<u32>> {
        items.iter().map(|(k, v)| ((*k).to_string(), *v)).collect()
    };

    // Fractional 119.88 fps applied as 2997/25, rewritten by RTSS as 11988/100.
    let fractional = RtssChange {
        root: PathBuf::new(),
        before: map(&[
            ("Limit", Some(0)),
            ("LimitDenominator", None),
            ("SyncLimiter", None),
        ]),
        applied: map(&[
            ("Limit", Some(2997)),
            ("LimitDenominator", Some(25)),
            ("SyncLimiter", Some(1)),
        ]),
        disabled: false,
        stood_down: Some(no_limit()),
        clamped: None,
        previous_clamped: None,
    };
    let rewritten = map(&[
        ("Limit", Some(11988)),
        ("LimitDenominator", Some(100)),
        ("SyncLimiter", Some(1)),
    ]);
    assert!(fractional.ours("Limit", &rewritten));
    assert!(fractional.ours("LimitDenominator", &rewritten));
    assert!(fractional.ours("SyncLimiter", &rewritten));

    // Whole 60 fps applied with LimitDenominator=1 & SyncLimiter=0, while RTSS omits default keys.
    let whole = RtssChange {
        root: PathBuf::new(),
        before: map(&[("Limit", Some(0))]),
        applied: map(&[
            ("Limit", Some(60)),
            ("LimitDenominator", Some(1)),
            ("SyncLimiter", Some(0)),
        ]),
        disabled: false,
        stood_down: None,
        clamped: None,
        previous_clamped: None,
    };
    let omitted = map(&[
        ("Limit", Some(60)),
        ("LimitDenominator", None),
        ("SyncLimiter", None),
    ]);
    assert!(whole.ours("Limit", &omitted));
    assert!(whole.ours("LimitDenominator", &omitted));
    assert!(whole.ours("SyncLimiter", &omitted));

    // Stood-down Limit=0 matches regardless of LimitDenominator, while a user edit does not.
    let zero_alt_denom = map(&[("Limit", Some(0)), ("LimitDenominator", Some(100))]);
    assert!(fractional.ours("Limit", &zero_alt_denom));
    assert!(fractional.ours("LimitDenominator", &zero_alt_denom));

    let user_edit = map(&[
        ("Limit", Some(144)),
        ("LimitDenominator", Some(1)),
        ("SyncLimiter", Some(2)),
    ]);
    assert!(!fractional.ours("Limit", &user_edit));
    assert!(!fractional.ours("LimitDenominator", &user_edit));
    assert!(!fractional.ours("SyncLimiter", &user_edit));
}

#[test]
fn restore_owned_process_keeps_healthy_rtss_across_churn_and_stops_on_failure() -> Result<()> {
    // Healthy live restoration keeps the owned RTSS handle warm without stopping it.
    let mut restored_live = false;
    let mut stopped = false;
    let keep = restore_owned_process(
        true,
        true,
        false,
        || {
            restored_live = true;
            Ok(())
        },
        || {
            stopped = true;
            Ok(())
        },
    )?;
    assert!(keep);
    assert!(restored_live);
    assert!(!stopped);

    // Failed live restoration falls back to stopping the host-started RTSS process.
    let mut stopped = false;
    let keep = restore_owned_process(
        true,
        true,
        false,
        || bail!("SaveProfile timed out"),
        || {
            stopped = true;
            Ok(())
        },
    )?;
    assert!(!keep);
    assert!(stopped);

    // Forced stop (after apply failure) stops immediately without retrying SDK restore.
    let mut restored_live = false;
    let mut stopped = false;
    let keep = restore_owned_process(
        true,
        true,
        true,
        || {
            restored_live = true;
            Ok(())
        },
        || {
            stopped = true;
            Ok(())
        },
    )?;
    assert!(!keep);
    assert!(!restored_live);
    assert!(stopped);

    // Already-exited RTSS drops without invoking stop or SDK restore.
    let mut restored_live = false;
    let mut stopped = false;
    let keep = restore_owned_process(
        true,
        false,
        false,
        || {
            restored_live = true;
            Ok(())
        },
        || {
            stopped = true;
            Ok(())
        },
    )?;
    assert!(!keep);
    assert!(!restored_live);
    assert!(!stopped);
    Ok(())
}

#[test]
fn rate_144hz_cap_confirms_exact_integer_limit_and_sync_mode() {
    let (limit, denominator) = Rate::from_client(144).rational();
    assert_eq!((limit, denominator), (144, 1));
    let wanted = BTreeMap::from([
        ("Limit".to_string(), Some(limit)),
        ("LimitDenominator".to_string(), Some(denominator)),
        ("SyncLimiter".to_string(), Some(1)),
    ]);
    assert_eq!(confirmed(&wanted, &wanted, true), Ok(vec![]));
    let oversized = BTreeMap::from([
        ("Limit".to_string(), Some(147)),
        ("LimitDenominator".to_string(), Some(1)),
        ("SyncLimiter".to_string(), Some(1)),
    ]);
    assert_eq!(confirmed(&wanted, &oversized, true), Err("Limit".into()));
}

mod lock_tests {
    use super::super::*;

    #[test]
    fn state_lock_remains_uncontended_while_rtss_op_is_held() {
        let op = rtss_op().lock().unwrap();
        assert!(state().try_lock().is_ok());
        let _ = active_rate();
        drop(op);
    }
}

mod sign_in_tests {
    use super::super::sign_in::*;
    use super::super::*;
    use std::time::{Duration, Instant};

    fn sample_policy() -> Policy {
        Policy::resolve(&Config::default(), Rate(120_000), true, "none", false).unwrap()
    }

    fn pending_state(users: usize, lease_gen: u64) -> (State, PendingSignIn) {
        let policy = sample_policy();
        let pending =
            PendingSignIn::new(PathBuf::from(r"C:\RTSS"), policy, false, false, lease_gen);
        let state = State {
            users,
            active: "none".into(),
            lease_gen,
            pending_sign_in: Some(pending.clone()),
            ..State::default()
        };
        (state, pending)
    }

    #[test]
    fn sign_in_readiness_waits_for_user_settles_for_autostart_and_surfaces_probe_errors() {
        let policy = sample_policy();
        let mut pending = PendingSignIn::new(PathBuf::from(r"C:\RTSS"), policy, false, false, 1);
        let t0 = Instant::now();

        assert_eq!(
            sign_in_readiness(&mut pending, t0, false, UserSessionProbe::NoUser),
            SignInReadiness::WaitForUser
        );
        assert!(pending.signed_in_at.is_none());

        // Real WTS/session probe errors (e.g. ERROR_ACCESS_DENIED) must never hide behind deferral.
        assert_eq!(
            sign_in_readiness(&mut pending, t0, false, UserSessionProbe::ProbeFailed),
            SignInReadiness::ApplyNow
        );

        // User signs in, RTSS not running yet: allow brief settle window for Windows autostart.
        assert_eq!(
            sign_in_readiness(&mut pending, t0, false, UserSessionProbe::SignedIn),
            SignInReadiness::WaitForSettle
        );
        assert_eq!(pending.signed_in_at, Some(t0));
        assert_eq!(
            sign_in_readiness(
                &mut pending,
                t0 + Duration::from_secs(1),
                false,
                UserSessionProbe::SignedIn
            ),
            SignInReadiness::WaitForSettle
        );

        // If RTSS autostarts during the settle window, attach immediately.
        assert_eq!(
            sign_in_readiness(
                &mut pending,
                t0 + Duration::from_secs(1),
                true,
                UserSessionProbe::SignedIn
            ),
            SignInReadiness::ApplyNow
        );

        // If RTSS does not autostart, start it ourselves once SIGN_IN_SETTLE elapses.
        assert_eq!(
            sign_in_readiness(
                &mut pending,
                t0 + SIGN_IN_SETTLE,
                false,
                UserSessionProbe::SignedIn
            ),
            SignInReadiness::ApplyNow
        );

        // Signing out resets the settle timer.
        assert_eq!(
            sign_in_readiness(
                &mut pending,
                t0 + SIGN_IN_SETTLE,
                false,
                UserSessionProbe::NoUser
            ),
            SignInReadiness::WaitForUser
        );
        assert!(pending.signed_in_at.is_none());

        // Retry backoff holds back even when RTSS is running until `next_try` arrives.
        pending.next_try = Some(t0 + Duration::from_secs(10));
        assert_eq!(
            sign_in_readiness(
                &mut pending,
                t0 + Duration::from_secs(9),
                true,
                UserSessionProbe::SignedIn
            ),
            SignInReadiness::WaitForRetry
        );
        assert_eq!(
            sign_in_readiness(
                &mut pending,
                t0 + Duration::from_secs(10),
                true,
                UserSessionProbe::SignedIn
            ),
            SignInReadiness::ApplyNow
        );
    }

    #[test]
    fn deferred_sign_in_hides_scary_warning_and_applies_cleanly_on_sign_in() {
        let policy = sample_policy();
        let (mut state, pending) = pending_state(1, 7);

        // Waiting at the sign-in screen shows a clear status message and no Overview fault banner.
        assert_eq!(warning_for_state(&state, &policy, false), None);
        assert_eq!(warning_for_state(&state, &policy, true), None);
        assert_eq!(status_message(&state.message, true), WAITING_MESSAGE);

        let now = Instant::now();
        let outcome = apply_pending_outcome(
            &mut state,
            &pending,
            ApplyOutcome::Applied(Vec::new()),
            now,
            Some([7, 3, 5, 28314]),
        );
        assert_eq!(outcome, SignInApply::Finished);
        assert_eq!(state.active, "rtss");
        assert_eq!(state.rate, Some(Rate(120_000)));
        assert!(state.message.is_empty());
        assert!(state.pending_sign_in.is_none());
        assert!(state.follow.as_ref().is_some_and(|f| !f.shared));
        assert_eq!(warning_for_state(&state, &policy, false), None);
        assert_eq!(
            status_message(&state.message, false),
            "Limiter settings apply during streaming and restore after the last stream."
        );
    }

    #[test]
    fn deferred_sign_in_preserves_shared_flag_for_followed_and_explicit_caps() {
        let (mut state, pending) = pending_state(1, 3);
        // Second stream overlapped while deferred, then dropped back to users == 1 before sign-in.
        state.shared = true;
        let outcome = apply_pending_outcome(
            &mut state,
            &pending,
            ApplyOutcome::Applied(vec!["SyncLimiter".into()]),
            Instant::now(),
            Some([7, 3, 4, 0]),
        );
        assert_eq!(outcome, SignInApply::Finished);
        assert!(state.shared);
        assert!(state.follow.as_ref().is_some_and(|f| f.shared));
        assert!(state.message.contains("SyncLimiter"));
        let warn = warning_for_state(&state, &pending.policy, false).unwrap();
        assert!(warn.contains("not fully applied"), "{warn}");

        // Explicit physical-monitor cap (`follows_display = false`, `clamp_on = false`) creates
        // `state.follow = None`; `state.shared` must still survive sign-in so retarget stays blocked.
        let explicit_cfg = Config::parse("frame_limiter_enable=always\n").unwrap();
        let explicit_policy =
            Policy::resolve(&explicit_cfg, Rate(120_000), false, "none", false).unwrap();
        assert!(!explicit_policy.follows_display);
        let explicit_pending =
            PendingSignIn::new(PathBuf::from(r"C:\RTSS"), explicit_policy, false, true, 8);
        let mut explicit_state = State {
            users: 1,
            active: "none".into(),
            shared: true,
            lease_gen: 8,
            pending_sign_in: Some(explicit_pending.clone()),
            ..State::default()
        };
        assert_eq!(
            apply_pending_outcome(
                &mut explicit_state,
                &explicit_pending,
                ApplyOutcome::Applied(Vec::new()),
                Instant::now(),
                Some([7, 3, 5, 28314]),
            ),
            SignInApply::Finished
        );
        assert!(explicit_state.follow.is_none());
        assert!(explicit_state.shared);
    }

    #[test]
    fn retarget_pending_bumps_generation_and_defer_clears_superseded_error() {
        let (mut state, _) = pending_state(1, 4);
        state.retarget_gen = 9;
        let next = Policy::resolve(&Config::default(), Rate(60_000), true, "none", false).unwrap();

        // Direct pending update advances `retarget_gen` so an older queued worker cannot overwrite it.
        assert!(retarget_pending(
            &mut state,
            PathBuf::from(r"C:\RTSS"),
            &next,
            true,
            false,
            None
        ));
        assert_eq!(state.retarget_gen, 10);
        let updated = state.pending_sign_in.as_ref().unwrap();
        assert_eq!(updated.policy.rate, Rate(60_000));
        assert!(updated.clamp_on);

        // Cancelling the pending cap also advances `retarget_gen`.
        let mut disabled = next.clone();
        disabled.enabled = false;
        assert!(retarget_pending(
            &mut state,
            PathBuf::from(r"C:\RTSS"),
            &disabled,
            false,
            false,
            None
        ));
        assert_eq!(state.retarget_gen, 11);
        assert!(state.pending_sign_in.is_none());

        // Shared or in-flight pending caps are not mutated directly.
        let (mut shared_state, _) = pending_state(1, 4);
        shared_state.shared = true;
        assert!(!retarget_pending(
            &mut shared_state,
            PathBuf::from(r"C:\RTSS"),
            &next,
            false,
            false,
            None
        ));

        // Deferring from retarget clears superseded errors when active == "none",
        // but leaves unresolved recovery failures (`active == "rtss"`) intact.
        state.active = "none".into();
        state.message = "prior error".into();
        defer_retarget_sign_in(
            &mut state,
            4,
            PathBuf::from(r"C:\RTSS"),
            next.clone(),
            false,
            false,
        );
        assert!(state.message.is_empty());
        assert!(state.pending_sign_in.is_some());

        let mut recovery_pending = State {
            users: 1,
            active: "rtss".into(),
            lease_gen: 4,
            message: "recovery remains pending".into(),
            ..State::default()
        };
        defer_retarget_sign_in(
            &mut recovery_pending,
            4,
            PathBuf::from(r"C:\RTSS"),
            next,
            false,
            false,
        );
        assert_eq!(recovery_pending.message, "recovery remains pending");
        assert!(recovery_pending.pending_sign_in.is_none());
    }

    #[test]
    fn deferred_sign_in_retries_transient_post_sign_in_failures_then_surfaces_real_error() {
        let (mut state, mut pending) = pending_state(1, 5);
        pending.applying = true;
        state.pending_sign_in = Some(pending.clone());
        let t0 = Instant::now();

        // A sign-out race does not consume retries and leaves deferral intact.
        assert_eq!(
            apply_pending_outcome(&mut state, &pending, ApplyOutcome::NoSignedInUser, t0, None),
            SignInApply::Idle
        );
        let slot = state.pending_sign_in.as_ref().unwrap();
        assert!(!slot.applying);
        assert_eq!(slot.retries, 0);
        assert!(state.message.is_empty());

        // Transient startup errors retry up to MAX_SIGN_IN_RETRIES with backoff.
        for attempt in 0..MAX_SIGN_IN_RETRIES {
            let snap = state.pending_sign_in.clone().unwrap();
            let res = apply_pending_outcome(
                &mut state,
                &snap,
                ApplyOutcome::Failed {
                    message: "RTSS helper timed out".into(),
                    restore_failed: false,
                },
                t0 + Duration::from_secs(u64::from(attempt)),
                None,
            );
            assert_eq!(res, SignInApply::Idle);
            let slot = state.pending_sign_in.as_ref().unwrap();
            assert_eq!(slot.retries, attempt + 1);
            assert!(slot.next_try.is_some());
            assert!(state.message.is_empty());
        }

        // Once retries are exhausted, record the error and surface the warning.
        let final_snap = state.pending_sign_in.clone().unwrap();
        let res = apply_pending_outcome(
            &mut state,
            &final_snap,
            ApplyOutcome::Failed {
                message: "RTSS requires administrator privileges".into(),
                restore_failed: false,
            },
            t0 + Duration::from_secs(10),
            None,
        );
        assert_eq!(res, SignInApply::Finished);
        assert!(state.pending_sign_in.is_none());
        assert_eq!(state.active, "none");
        assert_eq!(state.message, "RTSS requires administrator privileges");
        assert_eq!(
            status_message(&state.message, false),
            "RTSS requires administrator privileges"
        );
        let warn = warning_for_state(&state, &final_snap.policy, false).unwrap();
        assert!(
            warn.contains("RTSS requires administrator privileges"),
            "{warn}"
        );
    }

    #[test]
    fn deferred_sign_in_ignores_stale_lease_generation_and_handles_restore_failure() {
        let (mut stale, pending) = pending_state(1, 10);
        stale.lease_gen = 11;
        assert_eq!(
            apply_pending_outcome(
                &mut stale,
                &pending,
                ApplyOutcome::Applied(Vec::new()),
                Instant::now(),
                None,
            ),
            SignInApply::Idle
        );
        assert_eq!(stale.active, "none");

        let (mut state, pending) = pending_state(1, 12);
        let res = apply_pending_outcome(
            &mut state,
            &pending,
            ApplyOutcome::Failed {
                message: "RTSS did not confirm restoration".into(),
                restore_failed: true,
            },
            Instant::now(),
            None,
        );
        assert_eq!(res, SignInApply::Finished);
        assert!(state.pending_sign_in.is_none());
        assert_eq!(state.active, "rtss");
        assert_eq!(state.rate, None);
        assert!(warning_for_state(&state, &pending.policy, false).is_some());

        // RTSS removed before sign-in clears deferral cleanly without a stale error.
        let (mut removed, pending) = pending_state(1, 13);
        let res = apply_pending_outcome(
            &mut removed,
            &pending,
            ApplyOutcome::Unavailable,
            Instant::now(),
            None,
        );
        assert_eq!(res, SignInApply::Finished);
        assert!(removed.pending_sign_in.is_none());
        assert_eq!(removed.active, "none");
        assert!(removed.message.is_empty());
        assert_eq!(warning_for_state(&removed, &pending.policy, false), None);
    }

    #[test]
    fn retarget_during_sign_in_apply_invokes_callback_unlocked_and_clears_transient_mismatch() {
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        let root = PathBuf::from(r"C:\RTSS");
        let policy_120 = sample_policy();
        let policy_60 =
            Policy::resolve(&Config::default(), Rate(60_000), true, "none", false).unwrap();

        let (mut initial, mut pending) = pending_state(1, 20);
        pending.applying = true;
        initial.pending_sign_in = Some(pending.clone());

        let state_lock = Arc::new(Mutex::new(initial));
        let op_lock = Arc::new(Mutex::new(()));

        // 1. Deferred sign-in worker holds `op_lock` while applying 120 fps.
        let sign_in_op = op_lock.lock().unwrap();

        // 2. Live 120 -> 60 fps change arrives while deferred sign-in is applying:
        //    `pending.applying == true` queues a retarget worker behind `op_lock`.
        let generation = {
            let mut state = state_lock.lock().unwrap();
            begin_retarget(&mut state, &root, &policy_60, false, false).unwrap()
        };

        let callbacks = Arc::new(AtomicUsize::new(0));
        let worker_state = Arc::clone(&state_lock);
        let worker_op = Arc::clone(&op_lock);
        let cb_state = Arc::clone(&state_lock);
        let cb_op = Arc::clone(&op_lock);
        let cb_callbacks = Arc::clone(&callbacks);
        let worker_root = root.clone();
        let worker_policy = policy_60.clone();
        let cb_policy = policy_60.clone();
        let worker = std::thread::spawn(move || {
            run_retarget_worker(
                &worker_state,
                &worker_op,
                RetargetRequest {
                    generation,
                    root: worker_root,
                    policy: worker_policy,
                    clamp_on: false,
                    explicit: false,
                },
                RetargetOps {
                    rtss_available: |_: &Path| true,
                    stand_down: |_: &Path, _: &Path| unreachable!("staying on RTSS"),
                    retarget_cap: |_: &Path, _: &Path, (rate, _)| {
                        assert_eq!(rate, Rate(60_000));
                        Ok(Vec::new())
                    },
                    apply_from_none: |_: &Path, _: &Path, _, _: &mut ManagedProcess| {
                        unreachable!("sign-in already activated RTSS")
                    },
                },
                move || {
                    // Callback must run after releasing both `state_lock` and `op_lock`.
                    assert!(cb_op.try_lock().is_ok());
                    let state = cb_state.try_lock().unwrap();
                    assert_eq!(state.rate, Some(Rate(60_000)));
                    assert_eq!(warning_for_state(&state, &cb_policy, false), None);
                    cb_callbacks.fetch_add(1, Ordering::AcqRel);
                },
            );
        });

        // 3. Deferred sign-in finishes applying 120 fps; before retarget runs, the 60 fps policy
        //    transiently sees a cap-mismatch warning against 120 fps.
        {
            let mut state = state_lock.lock().unwrap();
            assert_eq!(
                apply_pending_outcome(
                    &mut state,
                    &pending,
                    ApplyOutcome::Applied(Vec::new()),
                    Instant::now(),
                    Some([7, 3, 5, 28314]),
                ),
                SignInApply::Finished
            );
            let transient = warning_for_state(&state, &policy_60, false).unwrap();
            assert!(transient.contains("120 fps"), "{transient}");
        }
        assert_eq!(callbacks.load(Ordering::Acquire), 0);

        // 4. Releasing `sign_in_op` lets the queued 60 fps retarget finish and fire `on_done`.
        drop(sign_in_op);
        worker.join().unwrap();
        assert_eq!(callbacks.load(Ordering::Acquire), 1);
        assert!(!state_lock.lock().unwrap().retarget_busy);

        // Superseded workers do not overwrite the newer rate or trigger a stale callback.
        let stale_gen = state_lock.lock().unwrap().retarget_gen;
        let newer_gen = {
            let mut state = state_lock.lock().unwrap();
            begin_retarget(&mut state, &root, &policy_120, false, false).unwrap()
        };
        assert_ne!(stale_gen, newer_gen);
        run_retarget_worker(
            &state_lock,
            &op_lock,
            RetargetRequest {
                generation: stale_gen,
                root: root.clone(),
                policy: policy_120,
                clamp_on: false,
                explicit: false,
            },
            RetargetOps {
                rtss_available: |_: &Path| true,
                stand_down: |_: &Path, _: &Path| unreachable!(),
                retarget_cap: |_: &Path, _: &Path, _| {
                    unreachable!("stale generation must be skipped")
                },
                apply_from_none: |_: &Path, _: &Path, _, _: &mut ManagedProcess| unreachable!(),
            },
            || panic!("stale generation must not invoke on_done"),
        );

        // Returning to the already-active rate cancels queued workers when idle,
        // but still queues a retarget when a worker is currently mid-I/O (`retarget_busy`).
        {
            let mut state = state_lock.lock().unwrap();
            state.retarget_busy = false;
            let before = state.retarget_gen;
            assert_eq!(
                begin_retarget(&mut state, &root, &policy_60, false, false),
                None
            );
            assert_eq!(state.retarget_gen, before.wrapping_add(1));

            state.retarget_busy = true;
            assert!(begin_retarget(&mut state, &root, &policy_60, false, false).is_some());
            state.retarget_busy = false;
        }
    }

    #[test]
    fn live_retarget_stand_down_clears_follow_and_from_none_failure_records_state() {
        use std::sync::Mutex;

        let root = PathBuf::from(r"C:\RTSS");
        let policy_on = sample_policy();
        let mut policy_off = policy_on.clone();
        policy_off.enabled = false;

        let initial = State {
            users: 1,
            active: "rtss".into(),
            rate: Some(Rate(120_000)),
            follow: follow_for(&root, Rate(120_000), true, true),
            ..State::default()
        };
        let state_lock = Mutex::new(initial);
        let op_lock = Mutex::new(());

        let generation = {
            let mut state = state_lock.lock().unwrap();
            begin_retarget(&mut state, &root, &policy_off, false, false).unwrap()
        };
        run_retarget_worker(
            &state_lock,
            &op_lock,
            RetargetRequest {
                generation,
                root: root.clone(),
                policy: policy_off,
                clamp_on: false,
                explicit: false,
            },
            RetargetOps {
                rtss_available: |_: &Path| true,
                stand_down: |_: &Path, _: &Path| Ok(()),
                retarget_cap: |_: &Path, _: &Path, _| unreachable!(),
                apply_from_none: |_: &Path, _: &Path, _, _: &mut ManagedProcess| unreachable!(),
            },
            || {},
        );
        {
            let state = state_lock.lock().unwrap();
            assert_eq!(state.rate, None);
            assert!(state.follow.is_none());
            assert!(!follows(&state));
            assert_eq!(wanted_change(&state, Rate(1_000_000)), None);
        }

        // FromNone failure with restore_failed retains exclusive RTSS ownership and error message.
        let failed_lock = Mutex::new(State {
            users: 1,
            active: "none".into(),
            ..State::default()
        });
        let generation = {
            let mut state = failed_lock.lock().unwrap();
            begin_retarget(&mut state, &root, &policy_on, false, false).unwrap()
        };
        run_retarget_worker(
            &failed_lock,
            &op_lock,
            RetargetRequest {
                generation,
                root,
                policy: policy_on,
                clamp_on: false,
                explicit: false,
            },
            RetargetOps {
                rtss_available: |_: &Path| true,
                stand_down: |_: &Path, _: &Path| unreachable!(),
                retarget_cap: |_: &Path, _: &Path, _| unreachable!(),
                apply_from_none: |_: &Path, _: &Path, _, _: &mut ManagedProcess| {
                    Some(FromNoneOutcome {
                        applied: Err(anyhow::anyhow!("RTSS did not confirm")),
                        restore_failed: true,
                    })
                },
            },
            || {},
        );
        let state = failed_lock.lock().unwrap();
        assert_eq!(state.active, "rtss");
        assert_eq!(state.rate, None);
        assert!(state.message.contains("RTSS did not confirm"));
    }
}
