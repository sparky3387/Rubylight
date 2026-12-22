use super::*;
fn sample(pid: u32, path: &str, cpu_time: u64, memory_mb: u64) -> Sample {
    Sample {
        process: butterpollo_session::steam::Process {
            pid,
            parent: 0,
            started: 1,
            name: path.rsplit(['/', '\\']).next().unwrap().into(),
        },
        path: path.into(),
        cpu_time,
        working_set: memory_mb * 1024 * 1024,
        windowed: true,
    }
}
fn observed(samples: Vec<Sample>) -> BTreeMap<(u32, u64), Candidate> {
    let mut candidates = BTreeMap::new();
    let first = samples
        .iter()
        .cloned()
        .map(|mut sample| {
            sample.cpu_time = 1;
            sample
        })
        .collect();
    observe(&mut candidates, first, Duration::ZERO);
    observe(&mut candidates, samples, OBSERVATION);
    candidates
}
#[test]
fn scoring_switches_from_equal_cpu_memory_weights_at_eight_percent() {
    let mut processes = vec![
        sample(1, r"C:\Games\launcher.exe", 16_000_001, 100),
        sample(2, r"C:\Games\game.exe", 31_600_001, 10),
    ];
    let candidates = observed(processes.clone());
    assert_eq!(
        select_game(&candidates, 0, None, None, Some(r"C:\Windows"), 4)
            .unwrap()
            .process
            .pid,
        1
    );
    processes[1].cpu_time = 32_000_001;
    let candidates = observed(processes);
    assert_eq!(
        select_game(&candidates, 0, None, None, Some(r"C:\Windows"), 4)
            .unwrap()
            .process
            .pid,
        2
    );
}
#[test]
fn scoring_uses_peak_memory_and_each_processes_observed_lifetime() {
    let mut candidates = BTreeMap::new();
    observe(
        &mut candidates,
        vec![sample(1, r"C:\game.exe", 1, 1000)],
        Duration::ZERO,
    );
    observe(
        &mut candidates,
        vec![
            sample(1, r"C:\game.exe", 1, 1),
            sample(2, r"C:\launcher.exe", 1, 100),
        ],
        Duration::from_secs(8),
    );
    observe(
        &mut candidates,
        vec![
            sample(1, r"C:\game.exe", 1, 1),
            sample(2, r"C:\launcher.exe", 1, 100),
        ],
        OBSERVATION,
    );
    assert_eq!(
        select_game(&candidates, 0, None, None, None, 1)
            .unwrap()
            .process
            .pid,
        1
    );
    // The new game consumes less total CPU, but twice as much CPU per second observed.
    observe(
        &mut candidates,
        vec![
            sample(1, r"C:\game.exe", 10_000_001, 1),
            sample(2, r"C:\launcher.exe", 4_000_001, 100),
        ],
        OBSERVATION,
    );
    assert_eq!(
        select_game(&candidates, 0, None, None, None, 1)
            .unwrap()
            .process
            .pid,
        2
    );
}
#[test]
fn folder_root_and_executable_bonuses_match_vibepollo() {
    let candidates = observed(vec![
        sample(1, r"C:\Games\Game2\launcher.exe", 10_000_001, 100),
        sample(2, r"C:\Games\Game\game.exe", 10_000_001, 100),
    ]);
    assert_eq!(
        select_game(&candidates, 1, None, None, None, 1)
            .unwrap()
            .process
            .pid,
        2
    );
    assert_eq!(
        select_game(&candidates, 0, Some("c:/GAMES/game/"), None, None, 1)
            .unwrap()
            .process
            .pid,
        2
    );
    assert_eq!(
        select_game(&candidates, 1, Some(r"C:\Games"), None, None, 1)
            .unwrap()
            .process
            .pid,
        1
    );
    assert_eq!(
        select_game(
            &candidates,
            1,
            Some(r"C:\Games"),
            Some("c:/games/game/GAME.exe"),
            None,
            1
        )
        .unwrap()
        .process
        .pid,
        2
    );
    assert!(!in_folder(
        r"C:\Games\Game2\game.exe",
        Some(r"C:\Games\Game")
    ));
}
#[test]
fn windows_processes_and_small_idle_processes_are_penalized() {
    let candidates = observed(vec![
        sample(1, r"C:\Windows\helper.exe", 1_000_001, 40),
        sample(2, r"C:\Game\game.exe", 1_000_001, 40),
    ]);
    // The system penalty outweighs the executable bonus for a small idle process.
    assert_eq!(
        select_game(
            &candidates,
            1,
            None,
            Some(r"C:\Windows\helper.exe"),
            Some("c:/windows/"),
            1
        )
        .unwrap()
        .process
        .pid,
        2
    );
    let candidates = observed(vec![
        sample(1, r"C:\Game\small.exe", 1_000_001, 31),
        sample(2, r"C:\Game\game.exe", 1_000_001, 32),
    ]);
    assert_eq!(
        select_game(&candidates, 0, Some(r"C:\Game\small.exe"), None, None, 1)
            .unwrap()
            .process
            .pid,
        1
    );
    assert_eq!(
        select_game(&candidates, 0, None, None, None, 1)
            .unwrap()
            .process
            .pid,
        2
    );
}
#[test]
fn invalid_or_single_samples_are_not_scored() {
    let mut candidates = observed(vec![
        sample(1, "", 100, 100),
        sample(2, r"C:\zero.exe", 0, 100),
    ]);
    let backwards = candidates.get_mut(&(2, 1)).unwrap();
    backwards.start_cpu = 100;
    assert!(select_game(&candidates, 0, None, None, None, 1).is_none());
    let mut candidates = BTreeMap::new();
    observe(
        &mut candidates,
        vec![sample(1, r"C:\game.exe", 100, 100)],
        Duration::ZERO,
    );
    assert!(select_game(&candidates, 0, None, None, None, 1).is_none());
}
#[test]
fn bootstrap_excludes_the_baseline_and_focus_requires_matching_game_windows() {
    let game = sample(1, r"C:\Game\game.exe", 1, 100);
    let baseline = HashSet::from([game.identity()]);
    assert!(!eligible(&game, &baseline, None, None));
    let mut restarted = game.clone();
    restarted.process.started += 1;
    assert!(eligible(&restarted, &baseline, None, None));
    assert!(eligible(&game, &baseline, Some(&game), None));
    for name in [
        "LosslessScaling.exe",
        "Lossless Scaling.exe",
        "Playnite.DesktopApp.exe",
        "Playnite.FullscreenApp.exe",
    ] {
        assert!(!eligible(
            &sample(2, &format!(r"C:\Game\{name}"), 1, 100),
            &baseline,
            Some(&game),
            Some(r"C:\Game")
        ));
    }
    assert!(!eligible(
        &sample(2, r"C:\Game2\unrelated.exe", 1, 100),
        &baseline,
        Some(&game),
        Some(r"C:\Game")
    ));
    restarted.windowed = false;
    assert!(!eligible(
        &restarted,
        &baseline,
        Some(&game),
        Some(r"C:\Game")
    ));
}
#[test]
fn retargets_a_scored_launcher_replacement_and_restarts_but_not_an_unchanged_game() {
    let launcher = sample(1, r"C:\Game\launcher.exe", 1_000_001, 10);
    let game = sample(2, r"C:\Game\game.exe", 80_000_001, 1000);
    let mut candidates = observed(vec![launcher.clone(), game.clone()]);
    let selected = select_game(
        &candidates,
        1,
        Some(r"C:\Game"),
        Some(&launcher.path),
        None,
        1,
    );
    assert_eq!(
        retarget(Some(&launcher), selected).unwrap().identity(),
        game.identity()
    );
    assert!(retarget(Some(&game), selected).is_none());
    assert_eq!(
        retarget(None, selected).unwrap().identity(),
        game.identity()
    );
    observe(&mut candidates, vec![], OBSERVATION + POLL);
    assert!(
        retarget(
            Some(&game),
            select_game(&candidates, 0, None, None, None, 1)
        )
        .is_none()
    );
    let mut restarted = game.clone();
    restarted.process.started += 1;
    candidates = observed(vec![restarted.clone()]);
    let selected = select_game(&candidates, 2, Some(r"C:\Game"), Some(&game.path), None, 1);
    assert_eq!(
        retarget(Some(&game), selected).unwrap().identity(),
        restarted.identity()
    );
}
#[test]
fn dead_launchers_and_reused_pids_do_not_keep_their_old_scores() {
    let mut candidates = observed(vec![sample(1, r"C:\Game\launcher.exe", 100_000_001, 1000)]);
    let mut game = sample(1, r"C:\Game\game.exe", 1, 10);
    game.process.started = 2;
    observe(&mut candidates, vec![game.clone()], OBSERVATION + POLL);
    assert_eq!(candidates.len(), 1);
    assert!(select_game(&candidates, 0, None, None, None, 1).is_none());
    game.cpu_time += 1_000_000;
    observe(&mut candidates, vec![game.clone()], OBSERVATION + POLL * 2);
    assert_eq!(
        select_game(&candidates, 0, None, None, None, 1)
            .unwrap()
            .identity(),
        game.identity()
    );
}
const SETTINGS: &str = "\u{feff}<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<Settings xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n  <Hotkey>S</Hotkey>\n  <HotkeyModifierKeys>Alt Control</HotkeyModifierKeys>\n  <GameProfiles>\n    <Profile>\n      <Title>Default</Title>\n      <ScalingType>Off</ScalingType>\n      <CaptureApi>DXGI</CaptureApi>\n    </Profile>\n    <Profile>\n      <Title>Elden Ring</Title>\n      <Path>eldenring.exe</Path>\n    </Profile>\n    <Profile>\n      <Title>Vibeshine</Title>\n      <Path>old.exe</Path>\n    </Profile>\n  </GameProfiles>\n</Settings>";
#[test]
fn the_profile_is_added_from_the_default_and_removed_again() {
    let options = butterpollo_media_policy::lossless::options(
        &serde_json::json!({"frame-generation-mode": "lossless-scaling", "lossless-scaling-profile": "recommended"}),
        &butterpollo_config::config::Config::default(),
        120.,
    )
    .unwrap();
    let updated = with_profile(SETTINGS, &options.profile, "game.exe;launcher.exe").unwrap();
    let root = parse(&updated).unwrap();
    let list = root.get_child("GameProfiles").unwrap();
    let titles: Vec<String> = list
        .children
        .iter()
        .filter_map(XMLNode::as_element)
        .map(|p| text_of(p, "Title"))
        .collect();
    assert_eq!(titles, ["Default", "Elden Ring", "Vibeshine"]);
    let ours = list
        .children
        .iter()
        .rev()
        .find_map(XMLNode::as_element)
        .unwrap();
    assert_eq!(text_of(ours, "Path"), "game.exe;launcher.exe");
    assert_eq!(text_of(ours, "CaptureApi"), "WGC");
    assert_eq!(text_of(ours, "FrameGeneration"), "LSFG3");
    assert_eq!(text_of(ours, "LSFG3Target"), "120");
    assert_eq!(text_of(ours, "AutoScale"), "false");
    assert_eq!(text_of(ours, "ScalingType"), "Off");
    assert!(updated.contains("xmlns:xsi"));
    assert_eq!(hotkey(&updated), Some((vec![0x11, 0x12], u16::from(b'S'))));
    let restored = without_profile(&updated).unwrap().unwrap();
    assert!(!restored.contains("Vibeshine") && restored.contains("Elden Ring"));
    assert_eq!(without_profile(&restored).unwrap(), None);
}

#[cfg(windows)]
#[test]
fn settings_read_and_write_refuse_reparse_point_components() {
    let dir = std::env::temp_dir().join(format!("lossless-reparse-{}", uuid::Uuid::new_v4()));
    let real = dir.join("real");
    let link = dir.join("Lossless Scaling");
    std::fs::create_dir_all(&real).unwrap();
    let target_file = real.join("settings.xml");
    std::fs::write(&target_file, SETTINGS).unwrap();

    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([&link, &real].map(|p| p.to_string_lossy().replace('/', "\\")))
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");

    let junctioned = link.join("settings.xml");
    assert!(read_settings(&junctioned).is_err());
    assert!(write_settings(&junctioned, b"overwritten").is_err());
    assert_eq!(std::fs::read_to_string(&target_file).unwrap(), SETTINGS);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn target_prefilter_and_image_path_cache_skip_redundant_lookups() {
    let game = sample(2, r"C:\Game\game.exe", 10, 100);
    let ignored = sample(3, r"C:\Tools\LosslessScaling.exe", 0, 0).process;
    let baseline: HashSet<(u32, u64)> = [(4, 1)].into_iter().collect();
    let other = sample(5, r"C:\Game\other.exe", 0, 0).process;
    let base_proc = sample(4, r"C:\Windows\System32\dwm.exe", 0, 0).process;

    assert!(!prefilter_process(&base_proc, &baseline, None));
    assert!(prefilter_process(&other, &baseline, None));
    assert!(!prefilter_process(&ignored, &baseline, Some(&game)));
    assert!(prefilter_process(&other, &baseline, Some(&game)));

    let mut cache: HashMap<(u32, u64), String> = HashMap::new();
    let mut lookups = 0usize;
    let first = cached_image_path(&mut cache, (2, 10), |_| {
        lookups += 1;
        Some(r"C:\Game\game.exe".into())
    });
    let second = cached_image_path(&mut cache, (2, 10), |_| {
        lookups += 1;
        Some(r"C:\Game\game.exe".into())
    });
    // PID reuse with a different start timestamp misses and re-queries.
    let reused = cached_image_path(&mut cache, (2, 11), |_| {
        lookups += 1;
        Some(r"C:\Game\reused.exe".into())
    });
    assert_eq!(lookups, 2);
    assert_eq!(first.as_deref(), Some(r"C:\Game\game.exe"));
    assert_eq!(second, first);
    assert_eq!(reused.as_deref(), Some(r"C:\Game\reused.exe"));
}

#[test]
fn recover_from_journal_caps_size_and_requires_matching_session() {
    let dir = std::env::temp_dir().join(format!("lossless-nb5-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let settings = dir.join("Settings.xml");
    let options = butterpollo_media_policy::lossless::options(
        &serde_json::json!({"frame-generation-mode": "lossless-scaling", "lossless-scaling-profile": "recommended"}),
        &butterpollo_config::config::Config::default(),
        120.,
    )
    .unwrap();
    let with_ours = with_profile(SETTINGS, &options.profile, "game.exe").unwrap();
    let journal_lock = Mutex::new(0);

    // 1. Oversized journal (> MAX_JOURNAL_BYTES) is rejected without reading unboundedly or closing anything.
    std::fs::write(&settings, with_ours.as_bytes()).unwrap();
    std::fs::write(journal_path(&settings), vec![b' '; MAX_JOURNAL_BYTES + 1]).unwrap();
    let mut closed = Vec::new();
    let err = recover_from_journal_with_lock(
        &settings,
        Some(1),
        |p, s| closed.push((p.to_path_buf(), s)),
        &journal_lock,
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("limit"), "{err:#}");
    assert!(closed.is_empty());

    // 2. Journal targeting another Windows session must NOT close that session's process.
    write_journal(
        &settings,
        &SettingsJournal {
            program: dir.join("LosslessScaling.exe"),
            session: 99,
        },
    )
    .unwrap();
    recover_from_journal_with_lock(
        &settings,
        Some(1),
        |p, s| closed.push((p.to_path_buf(), s)),
        &journal_lock,
    )
    .unwrap();
    assert!(closed.is_empty(), "mismatched session must not close");
    assert!(!journal_path(&settings).exists());
    assert!(!std::fs::read_to_string(&settings).unwrap().contains(TITLE));

    // 3. Matching session DOES call `close` before stripping profile.
    std::fs::write(&settings, with_ours.as_bytes()).unwrap();
    write_journal(
        &settings,
        &SettingsJournal {
            program: dir.join("LosslessScaling.exe"),
            session: 2,
        },
    )
    .unwrap();
    recover_from_journal_with_lock(
        &settings,
        Some(2),
        |p, s| closed.push((p.to_path_buf(), s)),
        &journal_lock,
    )
    .unwrap();
    assert_eq!(closed, vec![(dir.join("LosslessScaling.exe"), 2)]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recover_from_journal_skips_while_session_is_active() {
    let dir = std::env::temp_dir().join(format!("lossless-active-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let settings = dir.join("Settings.xml");
    std::fs::write(&settings, SETTINGS).unwrap();

    let options = butterpollo_media_policy::lossless::options(
        &serde_json::json!({"frame-generation-mode": "lossless-scaling", "lossless-scaling-profile": "recommended"}),
        &butterpollo_config::config::Config::default(),
        120.,
    )
    .unwrap();
    let applied = Mutex::new(None);
    let journal_lock = Mutex::new(0);
    let program = dir.join("LosslessScaling.exe");

    // Failed initial write does not claim an active owner.
    assert!(
        apply_settings_and_journal_with_lock(
            &options,
            &program,
            &settings,
            7,
            "launcher.exe",
            &applied,
            |_, _| bail!("write failed"),
            &journal_lock,
        )
        .is_err()
    );
    assert_eq!(*journal_lock.lock().unwrap(), 0);

    // Live session applies profile and journal: owner count becomes 1.
    apply_settings_and_journal_with_lock(
        &options,
        &program,
        &settings,
        7,
        "launcher.exe",
        &applied,
        write_settings,
        &journal_lock,
    )
    .unwrap();
    assert_eq!(*journal_lock.lock().unwrap(), 1);

    // Retargeting within the same session keeps owner count at 1.
    apply_settings_and_journal_with_lock(
        &options,
        &program,
        &settings,
        7,
        "game.exe",
        &applied,
        write_settings,
        &journal_lock,
    )
    .unwrap();
    assert_eq!(*journal_lock.lock().unwrap(), 1);

    // Detached startup recovery running while the session is active must skip completely:
    // never call `close`, never strip `Settings.xml`, and never delete the journal.
    let mut closed = Vec::new();
    recover_from_journal_with_lock(
        &settings,
        Some(7),
        |p, s| closed.push((p.to_path_buf(), s)),
        &journal_lock,
    )
    .unwrap();
    assert!(closed.is_empty(), "live session must not be closed");
    assert!(
        journal_path(&settings).exists(),
        "live journal must survive"
    );
    assert!(
        std::fs::read_to_string(&settings).unwrap().contains(TITLE),
        "live profile must stay in Settings.xml"
    );

    // Cleanup decrements owner count back to 0, closes, restores Settings.xml, and removes journal.
    let live = applied.lock().unwrap().take().unwrap();
    cleanup_applied_with(&live, &journal_lock, |p, s| {
        closed.push((p.to_path_buf(), s))
    })
    .unwrap();
    assert_eq!(*journal_lock.lock().unwrap(), 0);
    assert_eq!(closed, vec![(program.clone(), 7)]);
    assert!(!journal_path(&settings).exists());
    assert!(!std::fs::read_to_string(&settings).unwrap().contains(TITLE));

    // Once idle (owner count == 0), orphaned crash recovery runs normally.
    let with_ours = with_profile(SETTINGS, &options.profile, "game.exe").unwrap();
    std::fs::write(&settings, with_ours.as_bytes()).unwrap();
    write_journal(
        &settings,
        &SettingsJournal {
            program: program.clone(),
            session: 7,
        },
    )
    .unwrap();
    closed.clear();
    recover_from_journal_with_lock(
        &settings,
        Some(7),
        |p, s| closed.push((p.to_path_buf(), s)),
        &journal_lock,
    )
    .unwrap();
    assert_eq!(closed, vec![(program, 7)]);
    assert!(!journal_path(&settings).exists());
    assert!(!std::fs::read_to_string(&settings).unwrap().contains(TITLE));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn apply_settings_and_journal_rolls_back_applied_on_write_failure() {
    let dir = std::env::temp_dir().join(format!("lossless-nb6-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let settings = dir.join("Settings.xml");
    std::fs::write(&settings, SETTINGS).unwrap();

    let options = butterpollo_media_policy::lossless::options(
        &serde_json::json!({"frame-generation-mode": "lossless-scaling", "lossless-scaling-profile": "recommended"}),
        &butterpollo_config::config::Config::default(),
        120.,
    )
    .unwrap();
    let applied = Mutex::new(None);
    let journal_lock = Mutex::new(0);
    let program = dir.join("LosslessScaling.exe");

    // 1. Initial apply fails during `write_settings`: `applied` must remain `None` and the
    // journal must be removed so teardown never kills an unrelated Lossless Scaling process.
    let err = apply_settings_and_journal_with_lock(
        &options,
        &program,
        &settings,
        1,
        "launcher.exe",
        &applied,
        |_, _| bail!("injected write failure"),
        &journal_lock,
    )
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("injected write failure"),
        "{err:#}"
    );
    assert!(
        applied.lock().unwrap().is_none(),
        "applied must remain None when initial write_settings fails"
    );
    assert!(
        !journal_path(&settings).exists(),
        "journal must be removed when initial write_settings fails"
    );

    // 2. Successful initial apply populates `applied` and writes `Settings.xml` + journal;
    // a subsequent retarget write failure keeps `applied` and the journal so teardown still
    // cleans up the first profile.
    apply_settings_and_journal_with_lock(
        &options,
        &program,
        &settings,
        1,
        "launcher.exe",
        &applied,
        write_settings,
        &journal_lock,
    )
    .unwrap();
    assert!(applied.lock().unwrap().is_some());
    assert!(journal_path(&settings).exists());

    assert!(
        apply_settings_and_journal_with_lock(
            &options,
            &program,
            &settings,
            1,
            "game.exe",
            &applied,
            |_, _| bail!("retarget write failure"),
            &journal_lock,
        )
        .is_err()
    );
    assert!(applied.lock().unwrap().is_some());
    assert!(journal_path(&settings).exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn monitor_with_keeps_transient_launcher_folder_fallback_without_resleeping() {
    use std::sync::atomic::AtomicUsize;

    type ApplyLog = Arc<Mutex<Vec<(u32, Option<String>)>>>;

    struct TransientLauncherOps {
        applies: ApplyLog,
        launch_waits: Arc<AtomicUsize>,
        phase: Arc<AtomicUsize>,
        ticks: Arc<std::sync::atomic::AtomicU64>,
    }
    impl MonitorOps for TransientLauncherOps {
        fn processes(&self) -> Result<Vec<butterpollo_session::steam::Process>> {
            let phase = self.phase.load(Ordering::Acquire);
            if phase == 0 {
                Ok(vec![butterpollo_session::steam::Process {
                    pid: 10,
                    parent: 0,
                    started: 1,
                    name: "launcher.exe".into(),
                }])
            } else {
                // Launcher exited; game runs from the same folder (`folder()` returns None).
                Ok(vec![butterpollo_session::steam::Process {
                    pid: 20,
                    parent: 10,
                    started: 2,
                    name: "game.exe".into(),
                }])
            }
        }
        fn image_path(&self, pid: u32) -> Option<String> {
            match pid {
                10 => Some(r"C:\Games\MyGame\launcher.exe".into()),
                20 => Some(r"C:\Games\MyGame\game.exe".into()),
                _ => None,
            }
        }
        fn has_window(&self, _pid: u32) -> bool {
            true
        }
        fn usage(&self, pid: u32) -> Option<(u64, u64, u64)> {
            let tick = self.ticks.fetch_add(1, Ordering::Relaxed) + 1;
            match pid {
                10 => Some((1, tick * 1_000_000, 32 * 1024 * 1024)),
                20 => Some((2, tick * 2_000_000, 256 * 1024 * 1024)),
                _ => None,
            }
        }
        fn is_alive(&self, pid: u32, _started: u64) -> bool {
            let phase = self.phase.load(Ordering::Acquire);
            (phase == 0 && pid == 10) || (phase >= 1 && pid == 20)
        }
        fn wait(&self, stop: &AtomicBool, duration: Duration) -> bool {
            if duration >= Duration::from_millis(50) {
                self.launch_waits.fetch_add(1, Ordering::Relaxed);
            }
            std::thread::sleep(duration.min(Duration::from_millis(2)));
            !stop.load(Ordering::Acquire)
        }
        fn apply(&mut self, game: &Sample, folder: Option<&str>) -> Result<()> {
            self.applies
                .lock()
                .unwrap()
                .push((game.process.pid, folder.map(str::to_owned)));
            Ok(())
        }
    }

    let applies = Arc::new(Mutex::new(Vec::new()));
    let launch_waits = Arc::new(AtomicUsize::new(0));
    let phase = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let applies_bg = applies.clone();
    let phase_bg = phase.clone();
    let stop_bg = stop.clone();

    let driver = std::thread::spawn(move || {
        while applies_bg.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(2));
        }
        phase_bg.store(1, Ordering::Release);
        while applies_bg.lock().unwrap().len() < 2 {
            std::thread::sleep(Duration::from_millis(2));
        }
        stop_bg.store(true, Ordering::Release);
    });

    let mut ops = TransientLauncherOps {
        applies: applies.clone(),
        launch_waits: launch_waits.clone(),
        phase,
        ticks: Arc::new(std::sync::atomic::AtomicU64::new(0)),
    };
    let known = HashSet::new();
    monitor_with(
        &known,
        0,
        &|| None,
        &stop,
        None,
        1,
        Duration::from_millis(8),
        Duration::from_millis(2),
        Duration::from_millis(60),
        &mut ops,
    )
    .unwrap();
    driver.join().unwrap();

    assert_eq!(
        *applies.lock().unwrap(),
        vec![(10, None), (20, Some(r"C:\Games\MyGame".into())),]
    );
    assert_eq!(
        launch_waits.load(Ordering::Acquire),
        1,
        "transient launcher exit must keep current fallback and skip second launch_delay"
    );
}

mod hsc10_tests {
    use super::super::*;
    use std::sync::atomic::AtomicUsize;

    const SETTINGS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Settings>
  <Hotkey>S</Hotkey>
  <HotkeyModifierKeys>Control, Alt</HotkeyModifierKeys>
  <GameProfiles>
    <Profile>
      <Title>Default</Title>
      <ScaleType>LS1</ScaleType>
    </Profile>
  </GameProfiles>
</Settings>"#;

    #[test]
    fn negative_caches_unreadable_pids_until_evicted_and_retargets_persistent_launcher() {
        struct MockOps {
            scans: Arc<AtomicUsize>,
            probes: Arc<AtomicUsize>,
            applies: Arc<Mutex<Vec<u32>>>,
            launch_waits: Arc<AtomicUsize>,
            ticks: Arc<std::sync::atomic::AtomicU64>,
            spawn_game: Arc<AtomicBool>,
        }
        impl MonitorOps for MockOps {
            fn processes(&self) -> Result<Vec<butterpollo_session::steam::Process>> {
                self.scans.fetch_add(1, Ordering::Relaxed);
                let mut list = vec![
                    butterpollo_session::steam::Process {
                        pid: 100,
                        parent: 0,
                        started: 1,
                        name: "anticheat.exe".into(),
                    },
                    butterpollo_session::steam::Process {
                        pid: 200,
                        parent: 0,
                        started: 1,
                        name: "launcher.exe".into(),
                    },
                ];
                if self.spawn_game.load(Ordering::Acquire) {
                    list.push(butterpollo_session::steam::Process {
                        pid: 201,
                        parent: 200,
                        started: 2,
                        name: "game.exe".into(),
                    });
                }
                Ok(list)
            }
            fn image_path(&self, pid: u32) -> Option<String> {
                self.probes.fetch_add(1, Ordering::Relaxed);
                match pid {
                    200 => Some(r"C:\Game\launcher.exe".into()),
                    201 => Some(r"C:\Game\game.exe".into()),
                    _ => None,
                }
            }
            fn has_window(&self, _pid: u32) -> bool {
                true
            }
            fn usage(&self, pid: u32) -> Option<(u64, u64, u64)> {
                let tick = self.ticks.fetch_add(1, Ordering::Relaxed) + 1;
                match pid {
                    200 => Some((1, 1_000_000 + tick * 100, 16 * 1024 * 1024)),
                    201 => Some((2, tick * 10_000_000, 512 * 1024 * 1024)),
                    _ => None,
                }
            }
            fn is_alive(&self, _pid: u32, _started: u64) -> bool {
                // Persistent launcher stays alive after spawning the game.
                true
            }
            fn wait(&self, stop: &AtomicBool, duration: Duration) -> bool {
                if duration >= Duration::from_millis(50) {
                    self.launch_waits.fetch_add(1, Ordering::Relaxed);
                }
                std::thread::sleep(duration.min(Duration::from_millis(2)));
                !stop.load(Ordering::Acquire)
            }
            fn apply(&mut self, game: &Sample, _folder: Option<&str>) -> Result<()> {
                self.applies.lock().unwrap().push(game.process.pid);
                Ok(())
            }
        }

        let mut cache: HashMap<(u32, u64), Option<String>> = HashMap::new();
        let mut misses = 0usize;
        assert_eq!(
            cached_image_path_entry(&mut cache, (99, 1), |_| {
                misses += 1;
                None
            }),
            None
        );
        assert_eq!(
            cached_image_path_entry(&mut cache, (99, 1), |_| {
                misses += 1;
                Some("late.exe".into())
            }),
            None
        );
        assert_eq!(
            misses, 1,
            "None result must be negative-cached per PID identity"
        );

        let scans = Arc::new(AtomicUsize::new(0));
        let probes = Arc::new(AtomicUsize::new(0));
        let applies = Arc::new(Mutex::new(Vec::new()));
        let launch_waits = Arc::new(AtomicUsize::new(0));
        let spawn_game = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let applies_bg = applies.clone();
        let spawn_bg = spawn_game.clone();

        let stopper = std::thread::spawn(move || {
            while applies_bg.lock().unwrap().is_empty() {
                std::thread::sleep(Duration::from_millis(2));
            }
            spawn_bg.store(true, Ordering::Release);
            while applies_bg.lock().unwrap().len() < 2 {
                std::thread::sleep(Duration::from_millis(2));
            }
            stop_bg.store(true, Ordering::Release);
        });

        let mut ops = MockOps {
            scans: scans.clone(),
            probes: probes.clone(),
            applies: applies.clone(),
            launch_waits: launch_waits.clone(),
            ticks: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            spawn_game,
        };
        let known = HashSet::new();
        monitor_with(
            &known,
            0,
            &|| None,
            &stop,
            None,
            1,
            Duration::from_millis(8),
            Duration::from_millis(2),
            Duration::from_millis(60),
            &mut ops,
        )
        .unwrap();
        stopper.join().unwrap();
        assert_eq!(*applies.lock().unwrap(), vec![200, 201]);
        assert_eq!(
            launch_waits.load(Ordering::Acquire),
            1,
            "retargeting from a live persistent launcher must skip launch_delay"
        );
        assert!(
            probes.load(Ordering::Acquire) < scans.load(Ordering::Acquire) * 2,
            "negative caching should avoid probing every PID on every tick"
        );
    }

    #[test]
    fn session_drop_and_crash_journal_restore_settings_idempotently() {
        let dir = std::env::temp_dir().join(format!("lossless-hsc10-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let settings = dir.join("Settings.xml");
        let options = butterpollo_media_policy::lossless::options(
            &serde_json::json!({"frame-generation-mode": "lossless-scaling", "lossless-scaling-profile": "recommended"}),
            &butterpollo_config::config::Config::default(),
            120.,
        )
        .unwrap();
        let with_ours = with_profile(SETTINGS, &options.profile, "game.exe").unwrap();
        std::fs::write(&settings, with_ours.as_bytes()).unwrap();
        let program = dir.join("MissingLosslessScaling.exe");

        // Drop without calling `stop()` still restores `Settings.xml` and removes the journal.
        write_journal(
            &settings,
            &SettingsJournal {
                program: program.clone(),
                session: 0,
            },
        )
        .unwrap();
        let session = Session {
            stop: Arc::new(AtomicBool::new(false)),
            applied: Arc::new(Mutex::new(Some(Applied {
                settings: settings.clone(),
                program,
                session: 0,
            }))),
            worker: None,
        };
        drop(session);
        let restored = std::fs::read_to_string(&settings).unwrap();
        assert!(!restored.contains(TITLE), "{restored}");
        assert!(!journal_path(&settings).exists());

        // Crash recovery strips an orphaned profile when journal survives a hard crash.
        std::fs::write(&settings, with_ours.as_bytes()).unwrap();
        write_journal(
            &settings,
            &SettingsJournal {
                program: dir.join("LosslessScaling.exe"),
                session: 0,
            },
        )
        .unwrap();
        recover_from_journal(&settings).unwrap();
        let recovered = std::fs::read_to_string(&settings).unwrap();
        assert!(!recovered.contains(TITLE), "{recovered}");
        assert!(!journal_path(&settings).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
