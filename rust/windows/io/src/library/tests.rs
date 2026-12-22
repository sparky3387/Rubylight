#[test]
fn background_mode_answers_and_ends_also_on_a_panic() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
        THREAD_MODE_BACKGROUND_END,
    };
    // Beginning fails while the thread is in the mode: it tells whether the mode ended.
    let outside = || {
        // SAFETY: the current thread's pseudo-handle, no pointers.
        let began =
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }.is_ok();
        if began {
            // SAFETY: as above.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) }.unwrap();
        }
        began
    };
    assert!(outside());
    assert_eq!(super::in_background(|| super::in_background(|| 7)), 7);
    assert!(
        outside(),
        "a nested call leaves the mode to the outer one, which ends it"
    );
    assert!(std::panic::catch_unwind(|| super::in_background(|| panic!("boom"))).is_err());
    assert!(outside(), "the mode ended with the panic");
}

use super::*;

#[test]
fn only_a_store_application_id_launches_through_the_shell() {
    let try_launch = |uri: &str| {
        launch(
            &Launch::Uri { uri: uri.into() },
            None,
            false,
            &Default::default(),
        )
    };
    for uri in [
        r"shell:Startup",
        r"shell:AppsFolder\..\..\Windows\System32\cmd.exe",
        r"shell:AppsFolder\Contoso.Racing_8wekyb3d8bbwe!Game & calc",
    ] {
        let error = try_launch(uri).unwrap_err().to_string();
        assert!(error.contains("Microsoft Store or Xbox"), "{uri}: {error}");
    }
}

#[test]
fn file_discovery_reports_bad_records_and_ignores_missing_locations() {
    let temp = tempfile::tempdir().unwrap();
    let mut errors = vec![];
    assert!(files(&temp.path().join("missing"), &mut errors).is_empty());
    assert!(errors.is_empty());
    let bad = temp.path().join("bad.item");
    std::fs::write(&bad, b"{broken").unwrap();
    let mut games = vec![];
    for file in files(temp.path(), &mut errors) {
        add(
            bytes(&file).and_then(|data| library::epic(&data)),
            &mut games,
            &mut errors,
        );
    }
    assert!(games.is_empty());
    assert_eq!(errors.len(), 1);
    let oversized = temp.path().join("large.item");
    std::fs::File::create(&oversized)
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    assert!(
        bytes(&oversized)
            .unwrap_err()
            .to_string()
            .contains("too large")
    );
}

#[test]
fn game_folders_are_read_two_folders_deep_and_a_missing_one_hides_no_other() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("Spiele");
    let write = |relative: &str, size: u64| {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::File::create(path).unwrap().set_len(size).unwrap();
    };
    write("Hades/Hades.exe", 2048);
    write("Hades/unins000.exe", 4096);
    write("Hades/cover.jpg", 10);
    write("Witcher/bin/x64/witcher3.exe", 4096);
    write("Witcher/_CommonRedist/game.exe", 8192);
    write("Deep/a/b/c/deep.exe", 4096);
    write("Leave Out/game.exe", 4096);
    write("loose.exe", 4096);
    write("$RECYCLE.BIN/S-1-5-21/$RABC123.exe", 4096);
    let (mut programs_found, cut_short) = programs(&root.join("Witcher"), &mut vec![]);
    assert!(!cut_short);
    programs_found.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(
        programs_found
            .iter()
            .map(|program| (program.path.clone(), program.size))
            .collect::<Vec<_>>(),
        [(PathBuf::from(r"bin\x64\witcher3.exe"), 4096)],
        "redistributable folders are not read"
    );
    let settings = library::Settings {
        local_folders: vec![temp.path().join("missing"), root.clone()],
        local_exclude: vec!["leave out".into()],
        ..Default::default()
    };
    let (mut games, mut errors) = (vec![], vec![]);
    local(&settings, &mut games, &mut errors);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("missing") && errors[0].contains("does not exist"));
    let found: Vec<_> = library::finish(games)
        .into_iter()
        .map(|game| (game.name, game.launch.unwrap().command(), game.cover))
        .collect();
    assert_eq!(
        found,
        [
            (
                "Hades".to_owned(),
                format!("\"{}\"", root.join(r"Hades\Hades.exe").display()),
                Some(root.join("Hades").join("cover.jpg"))
            ),
            (
                "Witcher".to_owned(),
                format!(
                    "\"{}\"",
                    root.join(r"Witcher\bin\x64\witcher3.exe").display()
                ),
                None
            ),
        ],
        "the recycle bin is not a game"
    );
}

#[test]
fn a_game_folder_too_big_to_read_whole_is_read_from_the_top_and_says_so() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for game in ["Big", "Huge"] {
        let data = root.join(game).join("zdata");
        std::fs::create_dir_all(&data).unwrap();
        for file in 0..=GAME_FOLDER_ENTRIES {
            std::fs::File::create(data.join(format!("{file}.pak"))).unwrap();
        }
    }
    std::fs::create_dir_all(root.join(r"Big\a")).unwrap();
    std::fs::File::create(root.join(r"Big\a\Big.exe")).unwrap();
    let settings = library::Settings {
        local_folders: vec![root.to_owned()],
        ..Default::default()
    };
    let (mut games, mut errors) = (vec![], vec![]);
    local(&settings, &mut games, &mut errors);
    assert_eq!(
        games
            .iter()
            .map(|game| game.name.as_str())
            .collect::<Vec<_>>(),
        ["Big"],
        "a program near the top is found before the limit"
    );
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("Huge"), "{errors:?}");
    // A drive the host cannot see is told apart from a missing folder.
    let free = (b'D'..=b'Z')
        .rev()
        .map(|letter| PathBuf::from(format!(r"{}:\Games", letter as char)))
        .find(|path| !path.ancestors().last().unwrap().exists())
        .unwrap();
    let unseen = unreadable_root(&free).unwrap();
    assert!(unseen.contains("network path"), "{unseen}");
    assert!(
        unreadable_root(Path::new("Games"))
            .unwrap()
            .contains("full path")
    );
}

#[test]
fn a_gog_registry_record_is_a_game_only_when_its_folder_has_no_info_file() {
    let temp = tempfile::tempdir().unwrap();
    let record = |id: &str, folder: &str| {
        let path = temp.path().join(folder);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::File::create(path.join("game.exe")).unwrap();
        BTreeMap::from(
            [
                ("gameID", id.to_owned()),
                ("gameName", format!("Game {id}")),
                ("path", path.display().to_string()),
                ("exe", path.join("game.exe").display().to_string()),
            ]
            .map(|(key, value)| (key.to_owned(), value)),
        )
    };
    let registered = [
        record("1", "Edition"),
        record("2", "Offline"),
        record("3", "Listed"),
    ];
    // The edition's folder has the base game's info file, under another id.
    std::fs::File::create(temp.path().join(r"Edition\goggame-9.info")).unwrap();
    let mut games = vec![Game::new(
        Source::Gog,
        "3".into(),
        "Listed".into(),
        &temp.path().join("Listed"),
        None,
    )];
    let mut errors = vec![];
    gog_registered(&registered, &mut games, &mut errors);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        games
            .iter()
            .map(|game| (game.id.as_str(), game.name.as_str()))
            .collect::<Vec<_>>(),
        [("3", "Listed"), ("2", "Game 2")]
    );
}

#[test]
fn installed_records_keep_unicode_paths_and_local_artwork() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("Étoile Игры");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("cover.png"), b"local artwork").unwrap();
    let mut record: serde_json::Value = serde_json::from_slice(include_bytes!(
        "../../../../core/session/src/library/fixtures/epic.item"
    ))
    .unwrap();
    record["InstallLocation"] = serde_json::json!(folder);
    let mut games = vec![];
    let mut errors = vec![];
    add(
        library::epic(&serde_json::to_vec(&record).unwrap()),
        &mut games,
        &mut errors,
    );
    assert!(errors.is_empty());
    assert_eq!(games.len(), 1);
    assert_eq!(games[0].install_dir, folder.to_string_lossy());
    assert_eq!(games[0].cover, Some(folder.join("cover.png")));
    record["InstallLocation"] = serde_json::json!(temp.path().join("uninstalled"));
    add(
        library::epic(&serde_json::to_vec(&record).unwrap()),
        &mut games,
        &mut errors,
    );
    assert_eq!(games.len(), 1);
}

#[test]
fn non_local_network_share_paths_are_rejected_without_filesystem_probing() {
    let share = Path::new(r"\\127.0.0.1\share\Games\Example");
    assert!(!super::on_this_pc(share));
    assert!(!super::on_this_pc(Path::new(r"\\server\library")));
    assert!(super::on_this_pc(Path::new(r"C:\Games\Example")));

    // `add` drops launcher entries pointing at UNC shares before calling `.is_dir()`.
    let mut games = vec![];
    let mut errors = vec![];
    let mut epic: serde_json::Value = serde_json::from_slice(include_bytes!(
        "../../../../core/session/src/library/fixtures/epic.item"
    ))
    .unwrap();
    epic["InstallLocation"] = serde_json::json!(r"\\127.0.0.1\share\Games\Epic");
    add(
        library::epic(&serde_json::to_vec(&epic).unwrap()),
        &mut games,
        &mut errors,
    );
    assert!(games.is_empty());
    assert!(errors.is_empty());

    // GOG registry scan skips UNC paths before reading info files.
    let mut gog_rec = BTreeMap::new();
    gog_rec.insert("gameID".into(), "42".into());
    gog_rec.insert("gameName".into(), "Share Game".into());
    gog_rec.insert("path".into(), r"\\127.0.0.1\share\Games\GOG".into());
    gog_rec.insert("exe".into(), r"\\127.0.0.1\share\Games\GOG\game.exe".into());
    gog_registered(&[gog_rec], &mut games, &mut errors);
    assert!(games.is_empty());
}

/// The EA app and the uninstall records spell one folder differently: case, slashes, a
/// trailing separator, quotes (roadmap item 09, part 4).
#[test]
fn a_folder_spelled_differently_is_the_same_game_folder() {
    let installs = [registry::Installed {
        key: "{EA}".into(),
        name: "Battlefield 2042".into(),
        publisher: "Electronic Arts".into(),
        folder: registry::folder_of(r#" "D:\Games\EA Games\Battlefield 2042\" "#),
        uninstall: String::new(),
    }];
    let folder = Path::new("d:/games/ea games/battlefield 2042");
    assert_eq!(
        launchers::display_name(&installs, folder),
        "Battlefield 2042"
    );
    assert_eq!(
        launchers::display_name(&installs, Path::new(r"D:\Games\EA Games\Battlefield 1")),
        "Battlefield 1",
        "another folder is named after itself"
    );
    let unique = launchers::unique_folders([
        PathBuf::from(r"D:\Games\EA Games\Battlefield 2042\"),
        PathBuf::from(r#""d:/games/ea games/battlefield 2042""#),
        PathBuf::from(r"C:\Program Files\EA Games\Apex"),
    ]);
    assert_eq!(
        unique,
        [
            PathBuf::from(r"C:\Program Files\EA Games\Apex"),
            PathBuf::from(r"D:\Games\EA Games\Battlefield 2042\"),
        ]
    );
}

#[test]
fn rom_profile_scan_discovers_matching_roms_respects_recursion_and_sidecar_covers() {
    let temp = tempfile::tempdir().unwrap();
    let emu_dir = temp.path().join("emu");
    let rom_dir = temp.path().join("roms");
    let sub_dir = rom_dir.join("Action");
    std::fs::create_dir_all(&emu_dir).unwrap();
    std::fs::create_dir_all(&sub_dir).unwrap();
    let emu = emu_dir.join("emu.exe");
    std::fs::write(&emu, b"mz").unwrap();

    let top_rom = rom_dir.join("Super Mario Odyssey (USA) [0100000000010000][v0].nsp");
    let top_cover = rom_dir.join("Super Mario Odyssey (USA) [0100000000010000][v0].png");
    let sub_rom = sub_dir.join("Metroid Dread (Europe) (Rev 1).xci");
    let ignored = rom_dir.join("notes.txt");
    let shared_cover = rom_dir.join("cover.png");
    std::fs::write(&top_rom, b"rom").unwrap();
    std::fs::write(&top_cover, b"png").unwrap();
    std::fs::write(&sub_rom, b"rom").unwrap();
    std::fs::write(&ignored, b"txt").unwrap();
    std::fs::write(&shared_cover, b"shared").unwrap();

    // Non-recursive profile discovers only top-level ROMs with per-ROM sidecar covers.
    let mut settings = library::Settings {
        rom_profiles: vec![library::RomProfile {
            id: "switch".into(),
            name: "Switch".into(),
            emulator: emu.clone(),
            args: "-f -g {rom}".into(),
            rom_dir: rom_dir.clone(),
            extensions: vec![".nsp".into(), ".xci".into()],
            recursive: false,
        }],
        ..Default::default()
    };
    let mut games = vec![];
    let mut errors = vec![];
    super::roms(&settings, &mut games, &mut errors);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(games.len(), 1);
    assert_eq!(games[0].name, "Super Mario Odyssey");
    assert_eq!(games[0].cover, Some(top_cover.clone()));
    assert_eq!(games[0].working_dir, emu_dir);

    // Recursive profile discovers subfolder ROMs without inheriting the shared folder cover.png.
    settings.rom_profiles[0].recursive = true;
    games.clear();
    super::roms(&settings, &mut games, &mut errors);
    assert!(errors.is_empty(), "{errors:?}");
    games = library::finish(games);
    assert_eq!(
        games.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(),
        ["Metroid Dread", "Super Mario Odyssey"]
    );
    assert_eq!(games[0].cover, None, "subfolder ROM has no sidecar cover");
    assert_eq!(games[1].cover, Some(top_cover.clone()));

    // A dedicated subfolder's cover.png / folder.jpg is picked up for a ROM inside it,
    // while a ROM in the shared root dir still ignores the root's cover.png.
    let sub_cover = sub_dir.join("folder.jpg");
    let root_no_sidecar = rom_dir.join("Celeste (USA).nsp");
    std::fs::write(&sub_cover, b"jpg").unwrap();
    std::fs::write(&root_no_sidecar, b"rom").unwrap();
    games.clear();
    super::roms(&settings, &mut games, &mut errors);
    assert!(errors.is_empty(), "{errors:?}");
    games = library::finish(games);
    assert_eq!(
        games
            .iter()
            .find(|g| g.name == "Metroid Dread")
            .unwrap()
            .cover,
        Some(sub_cover.clone())
    );
    assert_eq!(
        games.iter().find(|g| g.name == "Celeste").unwrap().cover,
        None,
        "shared root cover.png must not attach to root-level ROMs"
    );
    let _ = std::fs::remove_file(&sub_cover);
    let _ = std::fs::remove_file(&root_no_sidecar);

    // Missing emulator executable reports an error and marks discovered ROMs unavailable.
    settings.rom_profiles[0].emulator = emu_dir.join("missing.exe");
    games.clear();
    errors.clear();
    super::roms(&settings, &mut games, &mut errors);
    assert!(!errors.is_empty());
    assert_eq!(games.len(), 2);
    assert!(games.iter().all(|g| g.unavailable_reason.is_some()));

    // Missing ROM directory reports an error cleanly.
    settings.rom_profiles[0].emulator = emu;
    settings.rom_profiles[0].rom_dir = temp.path().join("does-not-exist");
    games.clear();
    errors.clear();
    super::roms(&settings, &mut games, &mut errors);
    assert!(!errors.is_empty());
    assert!(games.is_empty());
}

#[test]
fn windows_extended_path_helper_prefixes_long_drive_and_unc_paths() {
    use std::borrow::Cow;
    use std::os::windows::ffi::OsStrExt;

    // Short paths (< 248 UTF-16 code units) remain borrowed and unprefixed.
    let short = Path::new(r"D:\Games\Switch\Mario.nsp");
    assert!(matches!(super::fs_path(short), Cow::Borrowed(p) if p == short));

    // Exact boundary: 247 UTF-16 units stays borrowed; 248 switches to \\?\.
    let at_247 = PathBuf::from(format!(
        r"D:\{}",
        "a".repeat(super::WINDOWS_EXTENDED_PATH_THRESHOLD - 4)
    ));
    assert_eq!(
        at_247.as_os_str().encode_wide().count(),
        super::WINDOWS_EXTENDED_PATH_THRESHOLD - 1
    );
    assert!(matches!(super::fs_path(&at_247), Cow::Borrowed(_)));

    let at_248 = PathBuf::from(format!(
        r"D:\{}",
        "a".repeat(super::WINDOWS_EXTENDED_PATH_THRESHOLD - 3)
    ));
    assert_eq!(
        at_248.as_os_str().encode_wide().count(),
        super::WINDOWS_EXTENDED_PATH_THRESHOLD
    );
    assert_eq!(
        super::fs_path(&at_248).as_ref(),
        Path::new(&format!(r"\\?\{}", at_248.display()))
    );

    // Forward slashes and duplicate separators are normalized for \\?\.
    let slashy = PathBuf::from(format!("D:/ROMs//Switch/{}/game.nsp", "x".repeat(240)));
    assert_eq!(
        super::fs_path(&slashy).as_ref(),
        Path::new(&format!(r"\\?\D:\ROMs\Switch\{}\game.nsp", "x".repeat(240)))
    );

    // Long UNC paths become \\?\UNC\server\share\... (with both backslash and forward slash).
    let unc_bs = PathBuf::from(format!(r"\\nas\roms\Switch\{}\game.nsp", "u".repeat(240)));
    assert_eq!(
        super::fs_path(&unc_bs).as_ref(),
        Path::new(&format!(
            r"\\?\UNC\nas\roms\Switch\{}\game.nsp",
            "u".repeat(240)
        ))
    );
    let unc_fs = PathBuf::from(format!("//nas/roms//Switch/{}/game.nsp", "u".repeat(240)));
    assert_eq!(
        super::fs_path(&unc_fs).as_ref(),
        Path::new(&format!(
            r"\\?\UNC\nas\roms\Switch\{}\game.nsp",
            "u".repeat(240)
        ))
    );

    // Already-prefixed device/extended paths remain untouched.
    let prefixed = PathBuf::from(format!(r"\\?\C:\{}", "p".repeat(260)));
    assert!(matches!(super::fs_path(&prefixed), Cow::Borrowed(p) if p == prefixed));
    let prefixed_unc = PathBuf::from(format!(r"\\?\UNC\nas\share\{}", "p".repeat(260)));
    assert!(matches!(super::fs_path(&prefixed_unc), Cow::Borrowed(p) if p == prefixed_unc));
    let device = PathBuf::from(format!(r"\\.\pipe\{}", "p".repeat(260)));
    assert!(matches!(super::fs_path(&device), Cow::Borrowed(p) if p == device));

    // Relative, drive-relative, and rooted-without-drive paths cannot safely take \\?\.
    for non_abs in [
        PathBuf::from(format!(r"roms\{}", "r".repeat(260))),
        PathBuf::from(format!(r"C:roms\{}", "r".repeat(260))),
        PathBuf::from(format!(r"\roms\{}", "r".repeat(260))),
    ] {
        assert!(
            matches!(super::fs_path(&non_abs), Cow::Borrowed(p) if p == non_abs),
            "{}",
            non_abs.display()
        );
    }

    // Threshold is measured in UTF-16 code units, not UTF-8 bytes: 100 CJK chars = 300 UTF-8
    // bytes but only 103 UTF-16 code units (< 248).
    let unicode_short = PathBuf::from(format!(r"D:\{}", "あ".repeat(100)));
    assert!(unicode_short.to_string_lossy().len() > 260);
    assert!(matches!(super::fs_path(&unicode_short), Cow::Borrowed(_)));
    let unicode_long = PathBuf::from(format!(r"D:\{}", "あ".repeat(250)));
    assert_eq!(
        super::fs_path(&unicode_long).as_ref(),
        Path::new(&format!(r"\\?\{}", unicode_long.display()))
    );
}

#[test]
fn rom_profile_scan_skips_split_nsp_directories_without_panic() {
    let temp = tempfile::tempdir().unwrap();
    let emu = temp.path().join("emu.exe");
    let rom_dir = temp.path().join("roms");
    let split_nsp = rom_dir.join("Tears of the Kingdom (USA).nsp");
    std::fs::create_dir_all(&split_nsp).unwrap();
    std::fs::write(&emu, b"mz").unwrap();
    std::fs::write(split_nsp.join("00"), b"part0").unwrap();
    std::fs::write(split_nsp.join("01"), b"part1").unwrap();
    std::fs::write(rom_dir.join("Hollow Knight (USA).nsp"), b"rom").unwrap();

    for recursive in [false, true] {
        let settings = library::Settings {
            rom_profiles: vec![library::RomProfile {
                id: "switch".into(),
                name: "Switch".into(),
                emulator: emu.clone(),
                args: "-f -g {rom}".into(),
                rom_dir: rom_dir.clone(),
                extensions: vec![".nsp".into()],
                recursive,
            }],
            ..Default::default()
        };
        let mut games = vec![];
        let mut errors = vec![];
        super::roms(&settings, &mut games, &mut errors);
        assert!(errors.is_empty(), "recursive={recursive}: {errors:?}");
        assert_eq!(
            games.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(),
            ["Hollow Knight"],
            "split-NSP directory must be skipped without panic (recursive={recursive})"
        );
    }
}

#[test]
fn rom_profile_scan_discovers_roms_beyond_windows_max_path_with_clean_paths() {
    use std::os::windows::ffi::OsStrExt;

    let temp = tempfile::tempdir().unwrap();
    let emu = temp.path().join("emu.exe");
    std::fs::write(&emu, b"mz").unwrap();

    let rom_dir = temp.path().join("roms");
    let nested = rom_dir
        .join("a".repeat(80))
        .join("b".repeat(80))
        .join("c".repeat(80));
    let long_rom = nested.join("Super Long Switch Title (USA) [0100000000010000][v0].nsp");
    let long_cover = nested.join("Super Long Switch Title (USA) [0100000000010000][v0].png");
    assert!(
        long_rom.as_os_str().encode_wide().count() > 260,
        "test fixture path must exceed legacy MAX_PATH (260)"
    );

    // Ensure cleanup uses extended-length paths even if an assertion fails.
    struct LongPathCleanup {
        files: Vec<PathBuf>,
        dirs: Vec<PathBuf>,
    }
    impl Drop for LongPathCleanup {
        fn drop(&mut self) {
            for file in &self.files {
                let _ = std::fs::remove_file(super::fs_path(file).as_ref());
            }
            for dir in &self.dirs {
                let _ = std::fs::remove_dir(super::fs_path(dir).as_ref());
            }
        }
    }

    let d1 = rom_dir.join("a".repeat(80));
    let d2 = d1.join("b".repeat(80));
    let _cleanup = LongPathCleanup {
        files: vec![long_rom.clone(), long_cover.clone()],
        dirs: vec![nested.clone(), d2.clone(), d1.clone()],
    };
    std::fs::create_dir_all(super::fs_path(&nested).as_ref()).unwrap();
    std::fs::write(super::fs_path(&long_rom).as_ref(), b"rom").unwrap();
    std::fs::write(super::fs_path(&long_cover).as_ref(), b"png").unwrap();

    let settings = library::Settings {
        rom_profiles: vec![library::RomProfile {
            id: "switch".into(),
            name: "Switch".into(),
            emulator: emu,
            args: "-f -g {rom}".into(),
            rom_dir,
            extensions: vec![".nsp".into()],
            recursive: true,
        }],
        ..Default::default()
    };
    let mut games = vec![];
    let mut errors = vec![];
    super::roms(&settings, &mut games, &mut errors);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(games.len(), 1);
    assert_eq!(games[0].name, "Super Long Switch Title");
    assert_eq!(games[0].cover, Some(long_cover));
    let command = games[0].launch.as_ref().unwrap().command();
    assert!(
        !command.contains(r"\\?\"),
        "launch command must keep clean unprefixed path: {command}"
    );
    assert!(
        command.contains(&long_rom.display().to_string()),
        "launch command should reference clean ROM path: {command}"
    );
    assert!(
        !games[0].install_dir.starts_with(r"\\?\"),
        "install_dir must stay unprefixed: {}",
        games[0].install_dir
    );
}

#[test]
fn classify_rom_entry_follows_file_symlinks_but_never_directory_symlinks() {
    use super::{RomEntryKind, classify_rom_entry};

    let unreachable = || -> std::io::Result<(bool, bool)> {
        panic!("follow() must not be called for this entry");
    };

    assert_eq!(
        classify_rom_entry(false, false, true, true, unreachable).unwrap(),
        RomEntryKind::File
    );
    assert_eq!(
        classify_rom_entry(false, true, false, false, unreachable).unwrap(),
        RomEntryKind::Directory
    );
    assert_eq!(
        classify_rom_entry(false, true, false, true, unreachable).unwrap(),
        RomEntryKind::Directory
    );
    // Unrelated symlink (non-matching extension) is never followed.
    assert_eq!(
        classify_rom_entry(true, false, false, false, unreachable).unwrap(),
        RomEntryKind::Other
    );
    // Matching file symlink resolves to File.
    assert_eq!(
        classify_rom_entry(true, false, false, true, || Ok((true, false))).unwrap(),
        RomEntryKind::File
    );
    // Matching directory symlink resolves to LinkedDirectory (never recursed).
    assert_eq!(
        classify_rom_entry(true, false, false, true, || Ok((false, true))).unwrap(),
        RomEntryKind::LinkedDirectory
    );
    // Broken symlink matching a ROM extension propagates the OS error for warning.
    let err = classify_rom_entry(true, false, false, true, || {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "dangling symlink",
        ))
    })
    .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);

    // Non-symlink reparse point (e.g. NTFS junction) follows target safely without recursing.
    assert_eq!(
        classify_rom_entry(false, false, false, true, || Ok((false, true))).unwrap(),
        RomEntryKind::LinkedDirectory
    );
    assert_eq!(
        classify_rom_entry(false, false, false, true, || Ok((true, false))).unwrap(),
        RomEntryKind::File
    );
}

#[test]
fn rom_profile_scan_follows_file_symlinks_and_avoids_directory_symlink_cycles() {
    let temp = tempfile::tempdir().unwrap();
    let emu = temp.path().join("emu.exe");
    let pool_dir = temp.path().join("pool");
    let rom_dir = temp.path().join("roms");
    let split_target = pool_dir.join("SplitTarget");
    std::fs::create_dir_all(&pool_dir).unwrap();
    std::fs::create_dir_all(&rom_dir).unwrap();
    std::fs::create_dir_all(&split_target).unwrap();
    std::fs::write(&emu, b"mz").unwrap();

    let target_rom = pool_dir.join("Xenoblade Chronicles 3 (USA).nsp");
    std::fs::write(&target_rom, b"rom").unwrap();
    let link_rom = rom_dir.join("Xenoblade Chronicles 3 (USA).nsp");
    let link_cover = rom_dir.join("Xenoblade Chronicles 3 (USA).png");
    std::fs::write(&link_cover, b"png").unwrap();

    match std::os::windows::fs::symlink_file(&target_rom, &link_rom) {
        Ok(()) => {}
        Err(error)
            if error.kind() == std::io::ErrorKind::PermissionDenied
                || error.raw_os_error() == Some(1314) =>
        {
            // Host lacks SeCreateSymbolicLinkPrivilege / Developer Mode; pure helper test covers classification.
            return;
        }
        Err(error) => panic!("unexpected symlink_file error: {error}"),
    }

    // Broken file symlink matching .nsp should be warned and skipped cleanly.
    let broken_link = rom_dir.join("Broken Game.nsp");
    std::os::windows::fs::symlink_file(pool_dir.join("missing.nsp"), &broken_link).unwrap();

    // Directory symlink pointing back to rom_dir must never cause a cycle, and a directory
    // symlink named *.nsp must never be added as a ROM.
    let cycle_link = rom_dir.join("CycleBack");
    std::os::windows::fs::symlink_dir(&rom_dir, &cycle_link).unwrap();
    let split_dir_link = rom_dir.join("Linked Split.nsp");
    std::os::windows::fs::symlink_dir(&split_target, &split_dir_link).unwrap();

    let settings = library::Settings {
        rom_profiles: vec![library::RomProfile {
            id: "switch".into(),
            name: "Switch".into(),
            emulator: emu,
            args: "-f -g {rom}".into(),
            rom_dir,
            extensions: vec![".nsp".into()],
            recursive: true,
        }],
        ..Default::default()
    };
    let mut games = vec![];
    let mut errors = vec![];
    super::roms(&settings, &mut games, &mut errors);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        games.len(),
        1,
        "only the valid file symlink ROM should be added"
    );
    assert_eq!(games[0].name, "Xenoblade Chronicles 3");
    assert_eq!(games[0].cover, Some(link_cover));
}

#[test]
fn fs_path_prefixes_long_paths_and_leaves_dot_segments_unchanged() {
    let segment = "a".repeat(64);
    let long_drive = PathBuf::from(format!(
        r"C:\{segment}\{segment}\{segment}\{segment}\game.nsp"
    ));
    assert_eq!(
        fs_path(&long_drive).as_ref(),
        Path::new(&format!(r"\\?\{}", long_drive.display()))
    );

    let long_unc = PathBuf::from(format!(
        r"\\server\share\{segment}\{segment}\{segment}\{segment}\game.nsp"
    ));
    assert_eq!(
        fs_path(&long_unc).as_ref(),
        Path::new(&format!(
            r"\\?\UNC\server\share\{segment}\{segment}\{segment}\{segment}\game.nsp"
        ))
    );

    let short = Path::new(r"C:\Games\short.nsp");
    assert_eq!(fs_path(short).as_ref(), short);

    let long_with_parent = PathBuf::from(format!(
        r"C:\{segment}\{segment}\{segment}\{segment}\..\game.nsp"
    ));
    assert_eq!(fs_path(&long_with_parent).as_ref(), long_with_parent);

    let long_with_curdir = PathBuf::from(format!(
        r"C:\{segment}\{segment}\{segment}\{segment}\.\game.nsp"
    ));
    assert_eq!(fs_path(&long_with_curdir).as_ref(), long_with_curdir);
}

#[test]
fn epic_v2_folder_scan_deduplicates_legacy_attaches_covers_and_reports_errors() {
    let temp = tempfile::tempdir().unwrap();
    let legacy_dir = temp.path().join("LegacyGame");
    let v2_dir = temp.path().join("ManifoldGarden");
    let eglv2_dir = temp.path().join("com.epicgames.eglv2");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::create_dir_all(&v2_dir).unwrap();
    std::fs::create_dir_all(&eglv2_dir).unwrap();

    let jsonl = [
        serde_json::json!({"version": 1, "writtenAt": "2026-11-14T16:25:27Z", "entries": 0}),
        serde_json::json!({
            "installationId": "LEGACY-DUP",
            "complete": true,
            "dir": legacy_dir,
            "platform": "Windows",
            "namespace": "ns-legacy",
            "itemId": "it-legacy",
            "artifactId": "orion",
            "launchExecutable": "Legacy.exe",
        }),
        serde_json::json!({
            "installationId": "75E63BE729F16907B92C8CB1FAAB3329",
            "complete": true,
            "dir": v2_dir,
            "platform": "Windows",
            "namespace": "015763e579d4479cb1ef7780bf91804f",
            "itemId": "0914d46a6eba49a2aa18887b512dce6a",
            "artifactId": "Lorikeet",
            "launchExecutable": "ManifoldGarden.exe",
        }),
    ]
    .into_iter()
    .map(|value| value.to_string())
    .collect::<Vec<_>>()
    .join("\n");
    let manifest = eglv2_dir.join("installations.jsonl");
    std::fs::write(&manifest, jsonl).unwrap();

    let installs = [registry::Installed {
        key: "ManifoldGarden".into(),
        name: "Manifold Garden".into(),
        publisher: "Epic Games".into(),
        folder: v2_dir.clone(),
        uninstall: String::new(),
    }];
    let covers = std::collections::HashMap::from([(
        "015763e579d4479cb1ef7780bf91804f:0914d46a6eba49a2aa18887b512dce6a".to_owned(),
        "https://cdn1.epicgames.com/manifold.jpg".to_owned(),
    )]);
    let mut games = vec![Game::new(
        Source::Epic,
        "ns-legacy:it-legacy:Orion".into(),
        "Legacy Orion".into(),
        &legacy_dir,
        None,
    )];
    let mut errors = vec![];

    let found = launchers::scan_epic_v2_folders(
        [eglv2_dir.clone(), eglv2_dir.clone()],
        &installs,
        &covers,
        false,
        &mut games,
        &mut errors,
    );
    assert!(found);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(games.len(), 2);
    assert_eq!(games[0].name, "Legacy Orion");
    assert_eq!(games[1].name, "Manifold Garden");
    assert_eq!(
        games[1].id,
        "015763e579d4479cb1ef7780bf91804f:0914d46a6eba49a2aa18887b512dce6a:Lorikeet"
    );
    assert_eq!(
        games[1].cover_url.as_deref(),
        Some("https://cdn1.epicgames.com/manifold.jpg")
    );
    assert!(games[1].unavailable_reason.is_some());

    // Malformed installations.jsonl reports a contextual error.
    std::fs::write(&manifest, "{broken").unwrap();
    errors.clear();
    let found = launchers::scan_epic_v2_folders(
        [eglv2_dir.clone()],
        &installs,
        &covers,
        true,
        &mut games,
        &mut errors,
    );
    assert!(found);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("installations.jsonl"), "{errors:?}");

    // A single malformed line alongside a valid game still discovers the valid game while
    // recording the error so Epic stays incomplete and protects synced entries.
    let mixed = [
        "{broken".to_owned(),
        serde_json::json!({
            "installationId": "VALID-AFTER-BROKEN",
            "complete": true,
            "dir": v2_dir,
            "platform": "Windows",
            "namespace": "ns-mixed",
            "itemId": "it-mixed",
            "artifactId": "MixedGame",
            "displayName": "Mixed Game",
            "launchExecutable": "Mixed.exe",
        })
        .to_string(),
    ]
    .join("\n");
    std::fs::write(&manifest, mixed).unwrap();
    let mut mixed_games = vec![];
    errors.clear();
    let found = launchers::scan_epic_v2_folders(
        [eglv2_dir],
        &installs,
        &covers,
        true,
        &mut mixed_games,
        &mut errors,
    );
    assert!(found);
    assert_eq!(mixed_games.len(), 1);
    assert_eq!(mixed_games[0].name, "Mixed Game");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("installations.jsonl"), "{errors:?}");
}

#[test]
fn epic_v2_scan_deduplicates_a_legacy_game_whose_app_name_differs_from_the_artifact() {
    // The legacy `.item` id ends in the game's AppName, the v2 id in its artifactId:
    // different thirds, same `namespace:item`, one game.
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("ManifoldGarden");
    std::fs::create_dir_all(&dir).unwrap();
    let eglv2_dir = temp.path().join("com.epicgames.eglv2");
    std::fs::create_dir_all(&eglv2_dir).unwrap();
    let jsonl = serde_json::json!({
        "installationId": "V2-1",
        "complete": true,
        "dir": dir,
        "platform": "Windows",
        "namespace": "ns-1",
        "itemId": "item-2",
        "artifactId": "artifact-x",
        "launchExecutable": "Garden.exe",
    })
    .to_string();
    std::fs::write(eglv2_dir.join("installations.jsonl"), jsonl).unwrap();
    let mut games = vec![Game::new(
        Source::Epic,
        "ns-1:item-2:LegacyAppName".into(),
        "Legacy Garden".into(),
        &dir,
        None,
    )];
    let mut errors = vec![];
    let found = launchers::scan_epic_v2_folders(
        [eglv2_dir],
        &[],
        &std::collections::HashMap::new(),
        true,
        &mut games,
        &mut errors,
    );
    assert!(found);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(
        games.len(),
        1,
        "the v2 reading of the legacy game is a duplicate"
    );
    assert_eq!(games[0].id, "ns-1:item-2:LegacyAppName");
}

#[test]
fn epic_signed_out_protects_eglv2_games_even_when_legacy_items_exist() {
    // Upgraded install at Windows sign-in screen: legacy .item exists, eglv2 unreadable.
    let mut errors = vec![];
    let mut signed_out = false;
    let available = launchers::apply_epic_signed_out(
        true,
        false,
        true,
        true,
        false,
        &mut errors,
        &mut signed_out,
    );
    assert!(signed_out);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(available);

    // Pure eglv2 install at Windows sign-in screen: no legacy .item, eglv2 unreadable.
    errors.clear();
    signed_out = false;
    let available = launchers::apply_epic_signed_out(
        false,
        false,
        true,
        true,
        false,
        &mut errors,
        &mut signed_out,
    );
    assert!(signed_out);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(!available);

    // Signed-in user or non-SYSTEM does not set signed_out.
    errors.clear();
    signed_out = false;
    assert!(launchers::apply_epic_signed_out(
        true,
        false,
        true,
        true,
        true,
        &mut errors,
        &mut signed_out
    ));
    assert!(!signed_out);
    assert!(errors.is_empty());
}
