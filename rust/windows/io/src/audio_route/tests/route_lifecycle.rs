//! Unit tests for capture-only routes, acquire/drop lock ordering, and failed-acquire cleanup.

use super::*;

#[test]
fn capture_only_route_preserves_pending_recovery_journal_and_skips_restore_on_drop() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let pending = Journal {
        before: [
            Some("{speakers}".into()),
            Some("{speakers}".into()),
            Some("{headset}".into()),
        ],
        applied: "{virtual}".into(),
        format: Some(FormatChange {
            id: "{virtual}".into(),
            before: vec![1, 2],
            applied: vec![3, 4],
            speakers_before: None,
            speaker_rollback_pending: false,
        }),
        capture_before: [Some("{mic}".into()), None, None],
        reenabled_endpoint: None,
        had_no_playback_endpoints: false,
        ..Journal::default()
    };
    save(dir.path(), &pending)?;
    let before_bytes = std::fs::read(path(dir.path()))?;

    let config = Config::parse("audio_sink={sink}\naudio_sink_capture_only=true\n")?;
    let endpoints = [Endpoint {
        id: "{sink}".into(),
        name: "Capture Sink".into(),
        description: "Capture Sink".into(),
        adapter: "Realtek".into(),
        default: false,
        virtual_sink: false,
    }];
    // Acquire under `capture_only`: must not overwrite `audio-recovery.json` and marks
    // `owns_journal = false`.
    let route = {
        let mut active = ACTIVE.lock().unwrap();
        let route = acquire_capture_only(&mut active, &config, dir.path(), false, 2, &endpoints)?;
        assert!(!active.as_ref().unwrap().owns_journal);
        route
    };
    assert!(route.capture_only);
    assert_eq!(std::fs::read(path(dir.path()))?, before_bytes);

    // Dropping the real Route must clear `ACTIVE` without restoring defaults or clearing
    // the pending crash-recovery journal.
    drop(route);
    assert!(ACTIVE.lock().unwrap().is_none());
    assert_eq!(std::fs::read(path(dir.path()))?, before_bytes);

    // Verify `release_active` directly: non-owner skips restore & mark_audio(false);
    // owner runs both once the last user leaves.
    let mut non_owner = Some(Active {
        directory: dir.path().into(),
        sink: "{sink}".into(),
        virtual_sink: false,
        host_audio: false,
        requested_sink: "{sink}".into(),
        owns_journal: false,
        users: 1,
        channels: BTreeMap::from([(1, 2)]),
    });
    let mut restored = 0usize;
    let mut marked = Vec::new();
    release_active(
        &mut non_owner,
        1,
        |_| {
            restored += 1;
            Ok(())
        },
        |on| {
            marked.push(on);
            Ok(())
        },
    );
    assert!(non_owner.is_none());
    assert_eq!(restored, 0);
    assert!(marked.is_empty());

    let mut owner = Some(Active {
        directory: dir.path().into(),
        sink: "{virtual}".into(),
        virtual_sink: true,
        host_audio: false,
        requested_sink: String::new(),
        owns_journal: true,
        users: 2,
        channels: BTreeMap::from([(1, 2), (2, 6)]),
    });
    release_active(&mut owner, 1, |_| unreachable!(), |_| unreachable!());
    assert_eq!(owner.as_ref().unwrap().users, 1);
    release_active(
        &mut owner,
        2,
        |_| {
            restored += 1;
            Ok(())
        },
        |on| {
            marked.push(on);
            Ok(())
        },
    );
    assert!(owner.is_none());
    assert_eq!(restored, 1);
    assert_eq!(marked, [false]);
    Ok(())
}

#[test]
fn apply_acquire_defaults_skips_redundant_set_default_calls_while_saving_journal() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let journal = Journal {
        before: std::array::from_fn(|_| Some("{hdmi-tv}".into())),
        applied: "{steam}".into(),
        format: None,
        capture_before: Default::default(),
        reenabled_endpoint: None,
        had_no_playback_endpoints: false,
        ..Journal::default()
    };

    // 1. All 3 roles already on `{steam}` (reconnect with pending journal):
    // zero `set_default` calls, journal saved, audio recovery hook armed (#226).
    let all_steam = std::array::from_fn(|_| Some("{steam}".into()));
    let mut switches = Vec::new();
    let mut marked = Vec::new();
    apply_acquire_defaults(
        dir.path(),
        "{steam}",
        &all_steam,
        &journal,
        |id, role| {
            switches.push((id.to_owned(), role));
            Ok(())
        },
        |on| {
            marked.push(on);
            Ok(())
        },
    )?;
    assert!(
        switches.is_empty(),
        "all 3 roles already on selected sink must make zero set_default calls"
    );
    assert_eq!(marked, [true]);
    let saved: Journal = serde_json::from_slice(&std::fs::read(path(dir.path()))?)?;
    assert_eq!(saved.before, journal.before);
    assert_eq!(saved.applied, "{steam}");

    // 2. Console + Multimedia already on `{steam}`, Communications on `{headset}`:
    // only switches Communications.
    let partial = [
        Some("{steam}".into()),
        Some("{STEAM}".into()),
        Some("{headset}".into()),
    ];
    switches.clear();
    marked.clear();
    apply_acquire_defaults(
        dir.path(),
        "{steam}",
        &partial,
        &journal,
        |id, role| {
            switches.push((id.to_owned(), role));
            Ok(())
        },
        |on| {
            marked.push(on);
            Ok(())
        },
    )?;
    assert_eq!(switches, vec![("{steam}".to_owned(), eCommunications)]);
    assert_eq!(marked, [true]);

    // 3. No role differs from `selected_id` and `before` matches `selected_id`
    // (e.g. host audio already on physical speakers): skips both hook and switches.
    let phys_journal = Journal {
        before: std::array::from_fn(|_| Some("{hdmi-tv}".into())),
        applied: "{hdmi-tv}".into(),
        format: None,
        capture_before: Default::default(),
        reenabled_endpoint: None,
        had_no_playback_endpoints: false,
        ..Journal::default()
    };
    let all_phys = std::array::from_fn(|_| Some("{hdmi-tv}".into()));
    switches.clear();
    marked.clear();
    apply_acquire_defaults(
        dir.path(),
        "{hdmi-tv}",
        &all_phys,
        &phys_journal,
        |id, role| {
            switches.push((id.to_owned(), role));
            Ok(())
        },
        |on| {
            marked.push(on);
            Ok(())
        },
    )?;
    assert!(switches.is_empty());
    assert!(marked.is_empty());
    Ok(())
}

#[test]
fn watch_notifications_drop_active_and_setup_locks_before_signaling() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let setup: Mutex<()> = Mutex::new(());
    let active: Mutex<Option<Active>> = Mutex::new(None);
    let mic_active = AtomicBool::new(true);

    // 1. Route::acquire failure paths (both with and without `ACTIVE` locked) must drop
    // `ACTIVE` and `PLAYBACK_SETUP` before waking `arm_pending_restore` / `notify_restore_resolved`.
    for (with_active, restore_ok) in [(true, false), (true, true), (false, false), (false, true)] {
        let setup_guard = setup.lock().unwrap();
        let active_guard = with_active.then(|| active.lock().unwrap());
        let armed = AtomicBool::new(false);
        let resolved = AtomicBool::new(false);
        let err = cleanup_failed_route_acquire_with::<()>(
            active_guard,
            setup_guard,
            || {
                if restore_ok {
                    Ok(())
                } else {
                    anyhow::bail!("device offline")
                }
            },
            || Ok(()),
            || {
                assert!(active.try_lock().is_ok(), "ACTIVE must be unlocked on arm");
                assert!(
                    setup.try_lock().is_ok(),
                    "PLAYBACK_SETUP must be unlocked on arm"
                );
                assert!(recover_inner_with(&setup, &active, dir.path(), |_| Ok(())).is_ok());
                armed.store(true, Ordering::SeqCst);
            },
            || {
                assert!(
                    active.try_lock().is_ok(),
                    "ACTIVE must be unlocked on resolved"
                );
                assert!(
                    setup.try_lock().is_ok(),
                    "PLAYBACK_SETUP must be unlocked on resolved"
                );
                assert!(recover_inner_with(&setup, &active, dir.path(), |_| Ok(())).is_ok());
                resolved.store(true, Ordering::SeqCst);
            },
            anyhow::anyhow!("acquire failed"),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("acquire failed"));
        assert_eq!(armed.load(Ordering::SeqCst), !restore_ok);
        assert_eq!(resolved.load(Ordering::SeqCst), restore_ok);
    }

    // 2. MicrophoneRoute::acquire failure path drops `ACTIVE` before waking watcher.
    for restore_ok in [false, true] {
        let active_guard = active.lock().unwrap();
        let armed = AtomicBool::new(false);
        let resolved = AtomicBool::new(false);
        let _ = microphone::cleanup_failed_microphone_acquire_with::<()>(
            active_guard,
            || {
                if restore_ok {
                    Ok(())
                } else {
                    anyhow::bail!("mic offline")
                }
            },
            || Ok(()),
            || {
                assert!(
                    active.try_lock().is_ok(),
                    "ACTIVE must be unlocked on mic arm"
                );
                armed.store(true, Ordering::SeqCst);
            },
            || {
                assert!(
                    active.try_lock().is_ok(),
                    "ACTIVE must be unlocked on mic resolved"
                );
                resolved.store(true, Ordering::SeqCst);
            },
            anyhow::anyhow!("mic acquire failed"),
        )
        .unwrap_err();
        assert_eq!(armed.load(Ordering::SeqCst), !restore_ok);
        assert_eq!(resolved.load(Ordering::SeqCst), restore_ok);
    }

    // 3. MicrophoneRoute::drop drops `ACTIVE` before waking watcher.
    for restore_ok in [false, true] {
        mic_active.store(true, Ordering::SeqCst);
        let armed = AtomicBool::new(false);
        let resolved = AtomicBool::new(false);
        microphone::finish_microphone_drop_with(
            &active,
            &mic_active,
            || {
                if restore_ok {
                    Ok(())
                } else {
                    anyhow::bail!("mic offline")
                }
            },
            || Ok(()),
            || {
                assert!(
                    active.try_lock().is_ok(),
                    "ACTIVE must be unlocked on mic drop arm"
                );
                armed.store(true, Ordering::SeqCst);
            },
            || {
                assert!(
                    active.try_lock().is_ok(),
                    "ACTIVE must be unlocked on mic drop resolved"
                );
                resolved.store(true, Ordering::SeqCst);
            },
        );
        assert!(!mic_active.load(Ordering::SeqCst));
        assert_eq!(armed.load(Ordering::SeqCst), !restore_ok);
        assert_eq!(resolved.load(Ordering::SeqCst), restore_ok);
    }
}

#[test]
fn recover_inner_with_rejects_in_progress_setup_without_blocking_active() {
    let dir = tempfile::tempdir().unwrap();
    let setup: Mutex<()> = Mutex::new(());
    let active: Mutex<Option<Active>> = Mutex::new(None);

    // While `PLAYBACK_SETUP` is held (e.g., slow `apply_virtual_format` / `SetDeviceFormat`),
    // `ACTIVE` stays unlocked for concurrent mic toggles/queries, yet `recover_inner_with`
    // bounces immediately instead of racing the in-flight setup journal.
    let _setup_guard = setup.lock().unwrap();
    assert!(active.try_lock().is_ok());
    let err = recover_inner_with(&setup, &active, dir.path(), |_| {
        panic!("recover must not run while PLAYBACK_SETUP is held")
    })
    .unwrap_err();
    assert!(format!("{err:#}").contains("busy"), "{err:#}");
}

#[test]
fn failed_format_acquire_locks_active_and_restore_reads_journal_under_journal_file() -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};

    // 1. Format-error cleanup locks `ACTIVE` across `restore_fn` (preserving `PLAYBACK_SETUP -> ACTIVE`)
    // and drops both locks before notifying the watcher.
    let setup: Mutex<()> = Mutex::new(());
    let active: Mutex<Option<Active>> = Mutex::new(None);
    let setup_guard = setup.lock().unwrap();
    let restore_saw_locks = AtomicBool::new(false);
    let notified = AtomicBool::new(false);
    let err = cleanup_failed_format_acquire_with::<()>(
        &active,
        setup_guard,
        || {
            assert!(
                active.try_lock().is_err(),
                "ACTIVE must be held while restore runs on format failure"
            );
            assert!(
                setup.try_lock().is_err(),
                "PLAYBACK_SETUP must stay held while restore runs"
            );
            restore_saw_locks.store(true, Ordering::SeqCst);
            Ok(())
        },
        || Ok(()),
        || unreachable!("resolved restore must not arm watch"),
        || {
            assert!(
                active.try_lock().is_ok(),
                "ACTIVE must unlock before notify"
            );
            assert!(
                setup.try_lock().is_ok(),
                "PLAYBACK_SETUP must unlock before notify"
            );
            notified.store(true, Ordering::SeqCst);
        },
        anyhow::anyhow!("format failed"),
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("format failed"));
    assert!(restore_saw_locks.load(Ordering::SeqCst));
    assert!(notified.load(Ordering::SeqCst));

    // 2. `restore_with_logging_lock` serializes on `JOURNAL_FILE` instead of reading raw bytes
    // mid-update, and handles a missing journal cleanly.
    let dir = tempfile::tempdir()?;
    let journal_file = Mutex::new(());
    let all = vec![
        Endpoint {
            id: "{hdmi-tv}".into(),
            name: "LG TV".into(),
            description: "LG TV".into(),
            adapter: "AMD HDMI".into(),
            default: false,
            virtual_sink: false,
        },
        steam_endpoint("{steam}"),
    ];
    let backend = FakeRestoreBackend {
        playback: Mutex::new(std::array::from_fn(|_| Some("{steam}".into()))),
        capture: Mutex::new([Some("{steam-mic}".into()), None, None]),
        unplugged: Mutex::new(Vec::new()),
    };
    // Missing journal is a clean no-op.
    restore_with_logging_lock(&journal_file, dir.path(), &all, true, &backend, false)?;

    let journal_guard = journal_file.lock().unwrap();
    // Write invalid bytes while `journal_file` is locked; an unlocked reader would fail JSON parse.
    std::fs::write(path(dir.path()), b"{incomplete")?;
    let finished = AtomicBool::new(false);
    let dir_path = dir.path().to_path_buf();
    std::thread::scope(|scope| -> Result<()> {
        let backend_ref = &backend;
        let journal_file_ref = &journal_file;
        let all_ref = &all;
        let finished_ref = &finished;
        let worker = scope.spawn(move || {
            let res = restore_with_logging_lock(
                journal_file_ref,
                &dir_path,
                all_ref,
                true,
                backend_ref,
                false,
            );
            finished_ref.store(true, Ordering::SeqCst);
            res
        });

        std::thread::sleep(Duration::from_millis(25));
        assert!(
            !finished.load(Ordering::SeqCst),
            "restore_with_logging must wait on JOURNAL_FILE before reading audio-recovery.json"
        );
        let valid_journal = Journal {
            before: std::array::from_fn(|_| Some("{hdmi-tv}".into())),
            applied: "{steam}".into(),
            format: None,
            capture_before: Default::default(),
            reenabled_endpoint: None,
            had_no_playback_endpoints: false,
            ..Journal::default()
        };
        butterpollo_session::state::write_json(&path(dir.path()), &valid_journal)?;
        drop(journal_guard);

        worker.join().unwrap()?;
        Ok(())
    })?;
    assert_eq!(
        *backend.playback.lock().unwrap(),
        std::array::from_fn(|_| Some("{hdmi-tv}".into()))
    );
    assert_eq!(
        *backend.capture.lock().unwrap(),
        [Some("{steam-mic}".into()), None, None]
    );
    assert!(!has_pending_playback(dir.path()));
    Ok(())
}
