use super::*;
use crate::state::test_support::Fixture;

#[tokio::test]
async fn a_session_tick_in_flight_is_not_joined_by_another() {
    let running = Arc::new(AtomicBool::new(false));
    let (release, hold) = std::sync::mpsc::channel::<()>();
    assert!(spawn_exclusive(&running, move || {
        let _ = hold.recv();
    }));
    // The first one is stuck: the next ticks are skipped, not queued.
    let ran = Arc::new(AtomicBool::new(false));
    for _ in 0..3 {
        let ran = ran.clone();
        assert!(!spawn_exclusive(&running, move || {
            ran.store(true, Ordering::Release);
        }));
    }
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while running.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "the first run finished");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(!ran.load(Ordering::Acquire));
    // Once it finished, the next tick runs, also after a panic.
    assert!(spawn_exclusive(&running, || panic!("a failing tick")));
    while running.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "the flag clears after a panic");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(spawn_exclusive(&running, || ()));
}

#[test]
fn a_hung_library_tick_is_told_once_and_the_next_one_starts_over() {
    let start = Instant::now();
    let mut watch = LibraryTickWatch::default();
    assert_eq!(watch.note(false, start), None, "none started yet");
    assert_eq!(watch.note(true, start), None);
    assert_eq!(watch.note(false, start + Duration::from_secs(30)), None);
    let late = start + LIBRARY_TICK_TOO_LONG;
    assert_eq!(watch.note(false, late), Some(LIBRARY_TICK_TOO_LONG));
    assert_eq!(
        watch.note(false, late + Duration::from_secs(30)),
        None,
        "once"
    );
    assert_eq!(watch.note(true, late), None);
    let again = late + LIBRARY_TICK_TOO_LONG;
    assert_eq!(watch.note(false, again), Some(LIBRARY_TICK_TOO_LONG));
}

#[tokio::test]
async fn a_library_tick_in_flight_is_not_joined_by_another() {
    let f = Fixture::new();
    let running = Arc::new(AtomicBool::new(true));
    assert!(!spawn_library_tick(&f.host, &running));
    assert!(
        running.load(Ordering::Acquire),
        "the one in flight still holds it"
    );
}

#[test]
fn an_idle_loop_sleeps_until_its_first_timer_within_its_bounds() {
    let now = Instant::now();
    assert_eq!(idle_until(now, std::iter::empty()), now + IDLE_TICK);
    let soon = now + Duration::from_millis(400);
    let later = now + Duration::from_secs(30);
    assert_eq!(idle_until(now, [later, soon]), soon);
    // The rest runs to the earliest timer, however far: no second-of-wake
    // floor between the deadlines the jobs themselves keep.
    assert_eq!(idle_until(now, [later]), later);
    // A timer already due runs no more often than a busy host ticks.
    assert_eq!(idle_until(now, [now, soon]), now + BUSY_TICK);
}

#[test]
fn the_host_is_idle_only_with_nothing_the_tick_follows() {
    let f = Fixture::new();
    assert!(idle(&f.host), "a host that has just started");
    // A launch waiting for its client.
    let launch = f.launch(f.client(u32::MAX), Role::Stream);
    let canceled = f.host.sessions.lock().unwrap().queue(launch).unwrap();
    drop(canceled);
    assert!(!idle(&f.host));
    let canceled = f.host.sessions.lock().unwrap().request_stop(None);
    drop(canceled);
    assert!(idle(&f.host));
    // A running app.
    *f.host.current_app.lock().unwrap() = Some(steam_app());
    assert!(!idle(&f.host));
    let app = f.host.current_app.lock().unwrap().take();
    drop(app);
    assert!(idle(&f.host));
    // An update waiting to install.
    f.host.updates.lock().unwrap()["phase"] = serde_json::json!("waiting");
    assert!(!idle(&f.host));
    f.host.updates.lock().unwrap()["phase"] = serde_json::json!("idle");
    assert!(idle(&f.host));
    // The session machine, held by an action.
    let held = f.host.session.lock().unwrap();
    assert!(!idle(&f.host));
    drop(held);
    assert!(idle(&f.host));
}

/// Whether `wake` was told, or is told within `wait`.
async fn woken(wake: &Notify, wait: Duration) -> bool {
    tokio::time::timeout(wait, wake.notified()).await.is_ok()
}

#[tokio::test]
async fn a_launch_a_wake_and_a_tray_action_wake_the_idle_loop() {
    let f = Fixture::new();
    let wake = f.host.maintain_wake().clone();
    let none = Duration::from_millis(50);
    assert!(
        !woken(&wake, none).await,
        "nothing woke a host that has just started"
    );
    let launch = f.launch(f.client(u32::MAX), Role::Stream);
    let canceled = f.host.sessions.lock().unwrap().queue(launch).unwrap();
    drop(canceled);
    assert!(woken(&wake, none).await, "a launch wakes it");
    let canceled = f.host.sessions.lock().unwrap().request_stop(None);
    drop(canceled);
    assert!(!woken(&wake, none).await, "a launch that went does not");
    f.host.wake_maintenance();
    assert!(woken(&wake, none).await);
    // A tray click is handed on, then wakes it.
    let (tray, clicks) = std::sync::mpsc::channel();
    let actions = forward_actions(clicks, wake.clone(), &f.host);
    // The local emergency action bypasses the gaming queue, even on a host without Work.
    tray.send(Action::DisconnectWork).unwrap();
    tray.send(Action::Open).unwrap();
    assert!(woken(&wake, Duration::from_secs(5)).await);
    assert!(matches!(actions.try_recv(), Ok(Action::Open)));
    // The thread ends with the tray.
    drop(tray);
    assert!(matches!(
        actions.recv_timeout(Duration::from_secs(5)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    ));
}

fn steam_app() -> crate::process::RunningApp {
    let mut app = crate::process::RunningApp::with_environment(
        &butterpollo_session::state::App::desktop(),
        Default::default(),
    )
    .unwrap();
    app.track_steam(r"C:\not-a-game");
    app
}

#[test]
fn a_steam_games_process_scan_leaves_the_running_app_to_the_stream() {
    let fixture = Fixture::new();
    *fixture.host.current_app.lock().unwrap() = Some(steam_app());
    let mut scanned = false;
    let paths = std::cell::RefCell::new(vec![]);
    assert!(
        application_finished_with(
            &fixture.host,
            || {
                // The stream and input threads look at the app while the list is read.
                assert!(
                    fixture.host.try_current_app().is_some(),
                    "the process scan held the running app"
                );
                scanned = true;
                Ok(vec![butterpollo_session::steam::Process {
                    pid: 4242,
                    parent: 1,
                    started: 10,
                    name: "game.exe".into(),
                }])
            },
            |pid| {
                // And while the new process's program path is.
                assert!(
                    fixture.host.try_current_app().is_some(),
                    "the path read held the running app"
                );
                paths.borrow_mut().push(pid);
                Some(r"C:\not-a-game\game.exe".into())
            }
        )
        .is_none()
    );
    assert!(scanned);
    assert_eq!(*paths.borrow(), [4242]);
    // The list was applied: the game runs, and the next look is a second away.
    let current = fixture.host.current_app.lock().unwrap();
    let app = current.as_ref().unwrap();
    assert!(!app.wants_processes());
    assert_eq!(app.steam_tracked(), [4242]);
}

#[test]
fn a_failed_process_scan_is_tried_again_a_second_later_not_every_tick() {
    let fixture = Fixture::new();
    *fixture.host.current_app.lock().unwrap() = Some(steam_app());
    let scans = std::cell::Cell::new(0);
    for _ in 0..3 {
        assert!(
            application_finished_with(
                &fixture.host,
                || {
                    scans.set(scans.get() + 1);
                    anyhow::bail!("no process list")
                },
                |_| None
            )
            .is_none()
        );
    }
    assert_eq!(scans.get(), 1);
    let current = fixture.host.current_app.lock().unwrap();
    assert!(!current.as_ref().unwrap().wants_processes());
}

#[test]
fn a_process_list_read_for_a_replaced_app_is_not_applied_to_its_successor() {
    let fixture = Fixture::new();
    *fixture.host.current_app.lock().unwrap() = Some(steam_app());
    assert!(
        application_finished_with(
            &fixture.host,
            || {
                *fixture.host.current_app.lock().unwrap() = Some(steam_app());
                Ok(Vec::new())
            },
            |_| None
        )
        .is_none()
    );
    // The new app still gets its own first look.
    let current = fixture.host.current_app.lock().unwrap();
    assert!(current.as_ref().unwrap().wants_processes());
}

#[test]
fn close_on_disconnect_waits_for_the_device_continuing_the_game() {
    let fixture = Fixture::new();
    fixture
        .host
        .config
        .write()
        .unwrap()
        .values
        .insert("terminate_on_pause".into(), "true".into());
    let app = serde_json::from_value(serde_json::json!({"name":"Desktop"})).unwrap();
    *fixture.host.current_app.lock().unwrap() =
        Some(crate::process::launch(&fixture.host, &app, &Default::default()).unwrap());
    let phone = fixture.client(u32::MAX);
    let stream = fixture.session(phone.clone(), Role::Stream);
    assert!(application_finished(&fixture.host).is_none());
    let mut tv = phone;
    tv.uuid = "tv".into();
    tv.name = "TV".into();
    fixture.host.continue_here(&tv).unwrap();
    assert!(stream.stopping());
    fixture
        .host
        .sessions
        .lock()
        .unwrap()
        .active
        .remove(&stream.launch.id);
    assert!(
        application_finished(&fixture.host).is_none(),
        "the game outlives the gap between the two streams"
    );
    // The TV never came, and the phone never left on purpose: it gets to come back.
    fixture.host.moves.expire_claim();
    fixture.host.reap_paused_display();
    assert!(
        application_finished(&fixture.host).is_none(),
        "a failed move does not close the game"
    );
    // It did not: now the last device has left.
    fixture.host.moves.expire_back();
    assert_eq!(application_finished(&fixture.host), Some(AppStop::Paused));
}

#[test]
fn ending_the_session_after_a_failed_move_gives_up_the_window() {
    let fixture = Fixture::new();
    fixture
        .host
        .config
        .write()
        .unwrap()
        .values
        .insert("terminate_on_pause".into(), "true".into());
    let app = serde_json::from_value(serde_json::json!({"name":"Desktop"})).unwrap();
    *fixture.host.current_app.lock().unwrap() =
        Some(crate::process::launch(&fixture.host, &app, &Default::default()).unwrap());
    let phone = fixture.client(u32::MAX);
    // Its kept display is what makes this a session to end.
    let config = fixture.host.config.read().unwrap().clone();
    let display = crate::display_session::tests::retained_display(&fixture.host, &config);
    fixture
        .host
        .app_display
        .lock()
        .unwrap()
        .insert(phone.uuid.clone(), (display, None));
    let stream = fixture.session(phone.clone(), Role::Stream);
    assert!(application_finished(&fixture.host).is_none());
    let mut tv = phone.clone();
    tv.uuid = "tv".into();
    fixture.host.continue_here(&tv).unwrap();
    let sessions = &fixture.host.sessions;
    sessions.lock().unwrap().active.remove(&stream.launch.id);
    fixture.host.moves.expire_claim();
    fixture.host.reap_paused_display();
    assert!(application_finished(&fixture.host).is_none());
    fixture.host.end_session(Some(&phone.uuid)).unwrap();
    assert_eq!(
        application_finished(&fixture.host),
        Some(AppStop::Paused),
        "the phone said it is done, so it is not coming back"
    );
}

#[test]
fn the_device_that_came_back_after_a_failed_move_closes_the_game_by_leaving() {
    let fixture = Fixture::new();
    fixture
        .host
        .config
        .write()
        .unwrap()
        .values
        .insert("terminate_on_pause".into(), "true".into());
    let app = serde_json::from_value(serde_json::json!({"name":"Desktop"})).unwrap();
    *fixture.host.current_app.lock().unwrap() =
        Some(crate::process::launch(&fixture.host, &app, &Default::default()).unwrap());
    let phone = fixture.client(u32::MAX);
    let stream = fixture.session(phone.clone(), Role::Stream);
    assert!(application_finished(&fixture.host).is_none());
    let mut tv = phone.clone();
    tv.uuid = "tv".into();
    fixture.host.continue_here(&tv).unwrap();
    let sessions = &fixture.host.sessions;
    sessions.lock().unwrap().active.remove(&stream.launch.id);
    fixture.host.moves.expire_claim();
    fixture.host.reap_paused_display();
    assert!(application_finished(&fixture.host).is_none());
    let back = fixture.session(phone, Role::Stream);
    assert!(application_finished(&fixture.host).is_none());
    sessions.lock().unwrap().active.remove(&back.launch.id);
    // Its window closed when it came back: leaving now is leaving.
    assert_eq!(application_finished(&fixture.host), Some(AppStop::Paused));
}

#[test]
fn global_close_on_disconnect_waits_for_the_last_streaming_device() {
    let fixture = Fixture::new();
    fixture
        .host
        .config
        .write()
        .unwrap()
        .values
        .insert("terminate_on_pause".into(), "true".into());
    let app = serde_json::from_value(serde_json::json!({"name":"Desktop"})).unwrap();
    *fixture.host.current_app.lock().unwrap() =
        Some(crate::process::launch(&fixture.host, &app, &Default::default()).unwrap());
    assert!(application_finished(&fixture.host).is_none());
    let client = fixture.client(u32::MAX);
    let first = fixture.session(client.clone(), Role::Stream);
    let second = fixture.session(client.clone(), Role::Stream);
    let _input = fixture.session(client, Role::InputOnly);
    assert!(application_finished(&fixture.host).is_none());
    fixture
        .host
        .sessions
        .lock()
        .unwrap()
        .active
        .remove(&first.launch.id);
    assert!(application_finished(&fixture.host).is_none());
    fixture
        .host
        .sessions
        .lock()
        .unwrap()
        .active
        .remove(&second.launch.id);
    assert_eq!(application_finished(&fixture.host), Some(AppStop::Paused));
}

#[test]
fn terminate_on_pause_does_not_close_a_quick_suspended_game_on_disconnect() {
    let fixture = Fixture::new();
    fixture
        .host
        .config
        .write()
        .unwrap()
        .values
        .insert("terminate_on_pause".into(), "true".into());
    let app = serde_json::from_value(serde_json::json!({"name":"Desktop"})).unwrap();
    *fixture.host.current_app.lock().unwrap() =
        Some(crate::process::launch(&fixture.host, &app, &Default::default()).unwrap());
    let client = fixture.client(u32::MAX);
    let stream = fixture.session(client, Role::Stream);
    assert!(application_finished(&fixture.host).is_none());

    fixture.host.quick_suspend.set_suspended_for_test("Desktop");
    fixture
        .host
        .sessions
        .lock()
        .unwrap()
        .active
        .remove(&stream.launch.id);
    assert!(
        application_finished(&fixture.host).is_none(),
        "a Quick-Suspended game must not be terminated immediately on disconnect"
    );

    // Once resumed (e.g. grace timeout or manual resume without a stream), disconnect applies.
    fixture.host.quick_suspend.clear_suspended_for_test();
    assert_eq!(application_finished(&fixture.host), Some(AppStop::Paused));
}

#[test]
fn display_recovery_retry_waits_for_session_ready_and_backs_off_on_failure() {
    let mut retry = DisplayRecoveryRetry::default();
    let t0 = Instant::now();
    let mut launches = 0usize;

    // Skips without evaluating `session_ready` when no recovery is pending or host is busy.
    retry.poll(
        t0,
        false,
        true,
        || panic!("must not check session_ready when nothing is pending"),
        |_, _| launches += 1,
    );
    retry.poll(
        t0,
        true,
        false,
        || panic!("must not check session_ready while host is busy"),
        |_, _| launches += 1,
    );
    assert_eq!(launches, 0);

    // Skips while no user session is unlocked, while keeping a future wake deadline
    // instead of spinning or dropping due().
    retry.poll(t0, true, true, || false, |_, _| launches += 1);
    assert_eq!(
        retry.due(true),
        Some(t0 + DisplayRecoveryRetry::MIN_BACKOFF)
    );
    assert_eq!(launches, 0);

    // Launches once idle and session_ready becomes true.
    retry.poll(
        t0 + Duration::from_secs(1),
        true,
        true,
        || true,
        |_, result| {
            launches += 1;
            *result.lock().unwrap() = Some(Err("Access is denied. (os error 5)".into()));
        },
    );
    assert_eq!(launches, 1);

    // Drains failure and sets 2 s backoff; does not retry before due time.
    retry.poll(
        t0 + Duration::from_millis(1500),
        true,
        true,
        || true,
        |_, _| {
            launches += 1;
        },
    );
    assert_eq!(launches, 1);
    assert!(retry.due(true).is_some());

    // Retries after backoff, succeeds, and stops.
    retry.poll(
        t0 + Duration::from_secs(4),
        true,
        true,
        || true,
        |_, result| {
            launches += 1;
            *result.lock().unwrap() = Some(Ok(true));
        },
    );
    assert_eq!(launches, 2);
    retry.poll(
        t0 + Duration::from_secs(5),
        false,
        true,
        || true,
        |_, _| {
            launches += 1;
        },
    );
    assert_eq!(launches, 2);
    assert_eq!(retry.due(false), None);
    assert_eq!(retry.due(true), None);
}

#[test]
fn display_recovery_retry_runs_immediately_when_session_unlocks() {
    let mut retry = DisplayRecoveryRetry::default();
    let t0 = Instant::now();
    let mut launches = 0usize;

    retry.poll(
        t0,
        true,
        true,
        || true,
        |_, result| {
            launches += 1;
            *result.lock().unwrap() = Some(Err("Access is denied. (os error 5)".into()));
        },
    );
    // Drain failure #1 -> 2 s backoff; then retry at +2 s.
    retry.poll(t0, true, true, || true, |_, _| launches += 1);
    retry.poll(
        t0 + Duration::from_secs(2),
        true,
        true,
        || true,
        |_, result| {
            launches += 1;
            *result.lock().unwrap() = Some(Err("Access is denied. (os error 5)".into()));
        },
    );
    // Drain failure #2 while session locks (sets MIN_BACKOFF wait from now).
    retry.poll(
        t0 + Duration::from_secs(2),
        true,
        true,
        || false,
        |_, _| {
            launches += 1;
        },
    );
    assert_eq!(launches, 2);
    assert_eq!(
        retry.due(true),
        Some(t0 + Duration::from_secs(2) + DisplayRecoveryRetry::MIN_BACKOFF)
    );
    // Once a prior deadline has passed while still locked, it advances to the future
    // instead of returning a past instant that would busy-spin maintain().
    retry.poll(
        t0 + Duration::from_secs(5),
        true,
        true,
        || false,
        |_, _| {
            launches += 1;
        },
    );
    assert_eq!(
        retry.due(true),
        Some(t0 + Duration::from_secs(5) + DisplayRecoveryRetry::MIN_BACKOFF)
    );

    // As soon as session unlocks again (before backoff expires), it retries immediately.
    retry.poll(
        t0 + Duration::from_secs(6),
        true,
        true,
        || true,
        |_, result| {
            launches += 1;
            *result.lock().unwrap() = Some(Ok(true));
        },
    );
    assert_eq!(launches, 3);
}

#[test]
fn updater_active_is_false_when_unset_or_idle_and_true_for_active_phases() {
    let f = Fixture::new();
    assert!(!crate::updater::active(&f.host));
    f.host.updates.lock().unwrap()["phase"] = serde_json::json!("idle");
    assert!(!crate::updater::active(&f.host));
    for phase in ["waiting", "downloading", "ready", "installing"] {
        f.host.updates.lock().unwrap()["phase"] = serde_json::json!(phase);
        assert!(
            crate::updater::active(&f.host),
            "expected active for {phase}"
        );
    }
}

#[test]
fn tray_live_bitrate_adjusts_active_stream_and_is_idle_when_no_stream_runs() {
    let f = Fixture::new();
    // Idle: no live bitrate reported and changes are a no-op.
    assert!(active_tray_bitrate(&f.host).is_none());
    assert!(apply_tray_bitrate(&f.host, TrayBitrateChange::Set(50_000)).is_none());

    // Active stream at 20 Mbps with 100 Mbps host cap.
    f.host
        .config
        .write()
        .unwrap()
        .values
        .insert("max_bitrate".into(), "100000".into());
    let session = crate::state::Session::new(
        f.launch(f.client(u32::MAX), Role::Stream),
        butterpollo_media_policy::rtsp::Negotiated {
            codec: 1,
            bitrate_kbps: 20_000,
            ..Default::default()
        },
    );
    session.bitrate.store(20_000, Ordering::Release);
    f.host
        .sessions
        .lock()
        .unwrap()
        .active
        .insert("tray-test".into(), session.clone());

    let live = active_tray_bitrate(&f.host).expect("active stream reports bitrate");
    assert_eq!(live.current_kbps, 20_000);
    assert_eq!(live.ceiling_kbps, 100_000);

    // Preset set to 50 Mbps updates the live session bitrate.
    let updated = apply_tray_bitrate(&f.host, TrayBitrateChange::Set(50_000)).unwrap();
    assert_eq!(updated.current_kbps, 50_000);
    assert_eq!(session.bitrate.load(Ordering::Acquire), 50_000);

    // Quick-adjust +10 Mbps moves to 60 Mbps; +100 Mbps clamps to ceiling (100 Mbps).
    let bumped = apply_tray_bitrate(&f.host, TrayBitrateChange::Delta(10_000)).unwrap();
    assert_eq!(bumped.current_kbps, 60_000);
    let capped = apply_tray_bitrate(&f.host, TrayBitrateChange::Delta(100_000)).unwrap();
    assert_eq!(capped.current_kbps, 100_000);
    assert_eq!(session.bitrate.load(Ordering::Acquire), 100_000);
}

#[test]
fn display_recovery_retry_skips_session_check_while_backed_off_or_idle() {
    let mut retry = DisplayRecoveryRetry::default();
    let t0 = Instant::now();

    assert!(!retry.needs_session_check(t0, false, true));
    assert!(!retry.needs_session_check(t0, true, false));
    assert!(retry.needs_session_check(t0, true, true));

    // After launching and receiving an error, backoff suppresses session checks until `next_at`.
    retry.poll(
        t0,
        true,
        true,
        || true,
        |_, result| {
            *result.lock().unwrap() = Some(Err("transient".into()));
        },
    );
    retry.drain_result(t0);
    let due = retry.due(true).unwrap();
    assert!(!retry.needs_session_check(due - Duration::from_millis(1), true, true));
    assert!(retry.needs_session_check(due, true, true));

    retry.reset();
    assert_eq!(retry.due(true), None);
    assert!(retry.needs_session_check(t0, true, true));
}

#[test]
fn prechecked_adopted_throttles_to_one_hz_and_exited_prechecked_skips_syscalls_under_lock() {
    let f = Fixture::new();
    let folder = f.host.directory.join("game");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("Settings.ini"), "pc").unwrap();
    let app: butterpollo_session::state::App = serde_json::from_value(serde_json::json!({
        "name": "Game",
        "uuid": "adopted-precheck-1",
        "game-settings-files": ["%GameDir%\\Settings.ini"],
    }))
    .unwrap();
    let args = std::collections::HashMap::from([("clientUuid".to_owned(), "owner".to_owned())]);
    let environment = std::collections::BTreeMap::from([(
        "GAMEDIR".to_owned(),
        folder.to_string_lossy().into_owned(),
    )]);
    let mut swap = crate::game_settings::launching(&f.host, &app, &args, &environment)
        .unwrap()
        .expect("app lists a game settings file");
    swap.released();
    let mut adopted = crate::process::RunningApp::adopted(
        &app,
        "owner".into(),
        std::collections::BTreeMap::from([(999_999_999, 42)]),
        swap,
    );
    // Immediately after creation, < 1s elapsed -> precheck_adopted throttles cleanly.
    assert!(adopted.precheck_adopted().is_none());
    assert!(!adopted.exited_prechecked(None, None, None).unwrap());
    assert!(!adopted.exited_prechecked(None, None, Some(true)).unwrap());
    assert!(adopted.exited_prechecked(None, None, Some(false)).unwrap());

    // While throttled, `application_finished_with` waits 1s after adoption without blocking.
    *f.host.current_app.lock().unwrap() = Some(adopted);
    assert!(
        application_finished_with(&f.host, || Ok(Vec::new()), |_| None).is_none(),
        "throttled adopted check waits 1s after adoption"
    );
}

#[test]
fn deferred_limiter_polls_once_per_second_only_when_pending_and_not_running() {
    let mut watcher = DeferredLimiter::default();
    let t0 = Instant::now();
    let mut spawns = 0usize;

    // Idle when nothing is pending.
    watcher.poll_with(t0, false, |_| spawns += 1);
    assert_eq!(spawns, 0);

    // First pending poll runs immediately, then throttles for CHECK_INTERVAL.
    watcher.poll_with(t0, true, |_| spawns += 1);
    assert_eq!(spawns, 1);
    watcher.poll_with(
        t0 + DeferredLimiter::CHECK_INTERVAL - Duration::from_millis(1),
        true,
        |_| spawns += 1,
    );
    assert_eq!(spawns, 1);

    // While an attempt is already in flight, skip even past CHECK_INTERVAL.
    watcher.active.store(true, Ordering::Release);
    watcher.poll_with(t0 + DeferredLimiter::CHECK_INTERVAL, true, |_| spawns += 1);
    assert_eq!(spawns, 1);
    watcher.active.store(false, Ordering::Release);

    // Once free and interval elapsed, poll again.
    watcher.poll_with(t0 + DeferredLimiter::CHECK_INTERVAL, true, |_| spawns += 1);
    assert_eq!(spawns, 2);

    // Clearing pending resets the cadence so a later deferral runs immediately.
    watcher.poll_with(t0 + DeferredLimiter::CHECK_INTERVAL, false, |_| spawns += 1);
    watcher.poll_with(t0 + DeferredLimiter::CHECK_INTERVAL, true, |_| spawns += 1);
    assert_eq!(spawns, 3);
}

#[test]
fn refresh_limiter_warnings_evaluates_each_session_policy_including_remote_monitors_and_pending() {
    use butterpollo_media_policy::framegen::{Policy, Rate};

    let f = Fixture::new();
    let owner = f.session(f.client(u32::MAX), Role::Stream);
    let monitor = f.session(f.client(u32::MAX), Role::RemoteMonitor);
    let input = f.session(f.client(u32::MAX), Role::InputOnly);
    let pending = f.launch(f.client(u32::MAX), Role::Stream);

    let cfg = butterpollo_config::config::Config::default();
    let policy_120 = Policy::resolve(&cfg, Rate(120_000), true, "none", false).unwrap();
    let policy_60 = Policy::resolve(&cfg, Rate(60_000), true, "none", false).unwrap();

    *owner.launch.limiter_policy.lock().unwrap() = Some(policy_120.clone());
    *monitor.launch.limiter_policy.lock().unwrap() = Some(policy_60.clone());
    *pending.limiter_policy.lock().unwrap() = Some(policy_60.clone());

    let pending_for_start = pending.clone();
    let pending_id = pending.id.clone();
    let pending_warnings = pending.warnings.clone();
    owner.launch.warnings.set("display_limiter", "stale owner");
    monitor
        .launch
        .warnings
        .set("display_limiter", "stale monitor");
    input
        .launch
        .warnings
        .set("display_limiter", "untouched input");
    pending_warnings.set("display_limiter", "stale pending");
    {
        let mut sessions = f.host.sessions.lock().unwrap();
        sessions.active.insert("owner".into(), owner.clone());
        sessions.active.insert("monitor".into(), monitor.clone());
        sessions.active.insert("input".into(), input.clone());
        sessions.pending.insert(pending_id, pending);
    }

    // Owner applied a 120 fps cap: owner clears its warning, while a 60 fps remote monitor
    // and 60 fps pending launch each receive their own cap-mismatch warning.
    refresh_limiter_warnings_with(&f.host, |policy, _| {
        (policy.rate != Rate(120_000)).then(|| {
            "Another stream owns the frame limiter at 120 fps; this session did not apply its requested cap."
                .to_owned()
        })
    });
    assert!(
        owner
            .launch
            .warnings
            .snapshot()
            .iter()
            .all(|w| w.code != "display_limiter")
    );
    assert!(
        monitor
            .launch
            .warnings
            .snapshot()
            .iter()
            .any(|w| w.code == "display_limiter" && w.message.contains("120 fps"))
    );
    assert!(
        pending_warnings
            .snapshot()
            .iter()
            .any(|w| w.code == "display_limiter" && w.message.contains("120 fps"))
    );
    assert!(
        input
            .launch
            .warnings
            .snapshot()
            .iter()
            .any(|w| w.code == "display_limiter" && w.message == "untouched input")
    );

    // Warning recorded on the pending launch survives activation into an active session.
    let active = f
        .host
        .sessions
        .lock()
        .unwrap()
        .start(pending_for_start, Default::default())
        .unwrap();
    assert!(
        active
            .launch
            .warnings
            .snapshot()
            .iter()
            .any(|w| w.code == "display_limiter" && w.message.contains("120 fps"))
    );
}

#[test]
fn refresh_limiter_warnings_clears_transient_mismatch_after_retarget_completes() {
    use butterpollo_media_policy::framegen::{Policy, Rate};

    let f = Fixture::new();
    let owner = f.session(f.client(u32::MAX), Role::Stream);
    let cfg = butterpollo_config::config::Config::default();
    let policy_60 = Policy::resolve(&cfg, Rate(60_000), true, "none", false).unwrap();

    // Live 120 -> 60 fps reconfigure updated `limiter_policy` while deferred sign-in was
    // finishing 120 fps.
    *owner.launch.limiter_policy.lock().unwrap() = Some(policy_60);
    f.host
        .sessions
        .lock()
        .unwrap()
        .active
        .insert("owner".into(), owner.clone());

    // 1. Deferred sign-in completes at 120 fps and refreshes against the new 60 fps policy,
    //    temporarily recording a mismatch warning.
    refresh_limiter_warnings_with(&f.host, |policy, _| {
        (policy.rate != Rate(120_000)).then(|| {
            "Another stream owns the frame limiter at 120 fps; this session did not apply its requested cap."
                .to_owned()
        })
    });
    assert!(
        owner
            .launch
            .warnings
            .snapshot()
            .iter()
            .any(|w| w.code == "display_limiter" && w.message.contains("120 fps"))
    );

    // 2. Queued retarget applies 60 fps and refreshes warnings via `on_done`, clearing it.
    refresh_limiter_warnings_with(&f.host, |policy, _| {
        (policy.rate != Rate(60_000)).then(|| {
            "Another stream owns the frame limiter at 60 fps; this session did not apply its requested cap."
                .to_owned()
        })
    });
    assert!(
        owner
            .launch
            .warnings
            .snapshot()
            .iter()
            .all(|w| w.code != "display_limiter")
    );
}
