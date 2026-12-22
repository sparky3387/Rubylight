use super::*;
use crate::state::test_support::Fixture;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[test]
fn steam_moved_says_so_only_when_the_stamp_changes() {
    let directory = Path::new("steam-moved-test");
    assert!(!steam_moved(directory, 1), "nothing to compare with yet");
    assert!(!steam_moved(directory, 1));
    assert!(steam_moved(directory, 2), "an install or removal");
    assert!(!steam_moved(directory, 2), "told once");
    assert!(
        !steam_moved(Path::new("steam-moved-other"), 3),
        "each host keeps its own"
    );
}

#[test]
fn a_collections_problem_is_told_once_until_another_comes_or_a_scan_has_none() {
    let told = Mutex::new(None);
    assert!(newly_told(&told, Some("one")));
    assert!(!newly_told(&told, Some("one")));
    assert!(newly_told(&told, Some("two")));
    assert!(!newly_told(&told, None), "nothing to tell");
    assert!(newly_told(&told, Some("two")), "it came back");
}

#[test]
fn a_sync_waits_for_the_one_in_flight_before_it_discovers() {
    let f = Fixture::new();
    let discovered = std::sync::Arc::new(AtomicBool::new(false));
    let waiting = SYNC.lock().unwrap_or_else(PoisonError::into_inner);
    let second = {
        let (h, discovered) = (f.host.clone(), discovered.clone());
        std::thread::spawn(move || {
            sync_discovering(&h, false, |_| {
                discovered.store(true, Ordering::SeqCst);
                (Vec::new(), Vec::new())
            })
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
    };
    std::thread::sleep(Duration::from_millis(100));
    assert!(!discovered.load(Ordering::SeqCst), "the first still runs");
    drop(waiting);
    second.join().unwrap().unwrap();
    assert!(discovered.load(Ordering::SeqCst));
}

#[test]
fn a_moved_steam_library_rescans_on_the_next_tick_with_the_sync_off() {
    let f = Fixture::new();
    // Off for every launcher (the earlier shared switch, read as each launcher's): the tick
    // never reaches the sync, which would read the launchers' folders.
    let off = butterpollo_config::config::Config::parse("library_auto_sync = false\n").unwrap();
    f.host.config.write().unwrap().values.extend(off.values);
    assert!(!settings(&f.host).any_automatic());
    seed(&f.host, Scan::new(["steam:570".to_owned()]));
    let found = |h: &Shared| installed(h).is_some_and(|scan| scan.contains("steam:570"));
    watch_stamp(&f.host, 1);
    watch_stamp(&f.host, 1);
    assert!(found(&f.host), "unchanged: the cached scan stands");
    watch_stamp(&f.host, 2);
    // Tests' scans find nothing: the seeded game goes when the new one is in.
    wait_for(|| !found(&f.host));
}

static OPEN: AtomicBool = AtomicBool::new(false);
static RUNS: AtomicUsize = AtomicUsize::new(0);
fn gated_scan() -> Scan {
    while !OPEN.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(5));
    }
    RUNS.fetch_add(1, Ordering::AcqRel);
    Scan::new(["steam:570".to_owned()])
}
fn wait_for(condition: impl Fn() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(started.elapsed() < Duration::from_secs(10), "timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_scan_runs_in_the_background_once_and_is_cached_until_stale() {
    let directory = std::env::temp_dir().join(format!("scan-{}", uuid::Uuid::new_v4()));
    // The scan is blocked, yet the requests return at once, and a second
    // request does not start a second scan.
    assert_eq!(refresh(&directory, gated_scan), None);
    assert_eq!(refresh(&directory, gated_scan), None);
    OPEN.store(true, Ordering::Release);
    wait_for(|| refresh(&directory, gated_scan).is_some());
    let scan = refresh(&directory, gated_scan).unwrap();
    assert!(scan.contains("steam:570") && !scan.contains("steam:10"));
    assert_eq!(RUNS.load(Ordering::Acquire), 1);
    // Fresh: no new scan. Stale (an import): the old answer now, a new scan behind it.
    assert!(refresh(&directory, gated_scan).is_some());
    assert_eq!(RUNS.load(Ordering::Acquire), 1);
    lock_caches().get_mut(&directory).unwrap().stale = true;
    assert!(refresh(&directory, gated_scan).is_some());
    wait_for(|| RUNS.load(Ordering::Acquire) == 2);
    wait_for(|| !lock_caches()[&directory].running);
    assert!(!lock_caches()[&directory].stale);
}

fn failing_scan() -> Scan {
    panic!("a launcher folder could not be read");
}

#[test]
fn a_failed_scan_is_retried_in_thirty_seconds_and_keeps_the_last_good_result() {
    let directory = std::env::temp_dir().join(format!("scan-{}", uuid::Uuid::new_v4()));
    // Nothing yet: the failure leaves no result and no five-minute hold.
    assert_eq!(refresh(&directory, failing_scan), None);
    wait_for(|| !lock_caches()[&directory].running);
    assert_eq!(refresh(&directory, failing_scan), None);
    let held = lock_caches()[&directory].at;
    let wait = SCAN_EVERY - held.map_or(SCAN_EVERY, |at| at.elapsed());
    assert!(wait <= RETRY_AFTER, "retry in {wait:?}");
    // Due again after the retry delay, not after five minutes.
    lock_caches().get_mut(&directory).unwrap().at =
        Instant::now().checked_sub(SCAN_EVERY - RETRY_AFTER + Duration::from_secs(1));
    assert_eq!(refresh(&directory, failing_scan), None);
    wait_for(|| !lock_caches()[&directory].running);
    // A good result stays through a later failure.
    let mut caches = lock_caches();
    let cache = caches.get_mut(&directory).unwrap();
    cache.scan = Some(Scan::new(["steam:570".to_owned()]));
    cache.stale = true;
    drop(caches);
    assert!(refresh(&directory, failing_scan).is_some());
    wait_for(|| !lock_caches()[&directory].running);
    assert!(refresh(&directory, failing_scan).is_some());
}

#[test]
fn the_launcher_sync_adds_games_keeps_deleted_ones_out_and_an_import_brings_one_back() {
    let f = Fixture::new();
    let settings = library::Settings::default();
    let game = library::ubisoft("13504", Path::new("F:/Games/Mirage"), "Mirage").unwrap();
    let all = library::Source::ALL;
    let change = sync_games(&f.host, &settings, vec![game.clone()], &all).unwrap();
    assert_eq!(change.added, 1);
    let synced = |h: &Shared| {
        h.apps
            .read()
            .unwrap()
            .iter()
            .map(|app| serde_json::to_value(app).unwrap())
            .find(|app| game.matches(app))
    };
    let app = synced(&f.host).unwrap();
    assert_eq!(app["launcher-managed"], "auto");
    // Deleted from the library (as the console's delete does): the sync leaves it out.
    crate::steam::update_library(&f.host, |apps, document| {
        apps.retain(|app| !game.matches(app));
        dismiss(document, &app);
        true
    })
    .unwrap();
    assert_eq!(
        f.host.app_document.read().unwrap()["launcher-dismissed"],
        json!(["ubisoft:13504"])
    );
    let again = sync_games(&f.host, &settings, vec![game.clone()], &all).unwrap();
    assert!(!again.changed() && synced(&f.host).is_none());
    // Persisted with the apps.
    let saved: Value = serde_json::from_slice(&std::fs::read(&f.host.apps_path).unwrap()).unwrap();
    assert_eq!(saved["launcher-dismissed"], json!(["ubisoft:13504"]));
    // Added again by hand: back, and off the list.
    let selection = Selection {
        source: game.source,
        id: game.id.clone(),
    };
    import_games(&f.host, vec![game.clone()], &[selection]).unwrap();
    assert!(synced(&f.host).is_some());
    assert_eq!(
        f.host.app_document.read().unwrap()["launcher-dismissed"],
        json!([])
    );
    // Ubisoft not synced automatically: the automatic sync leaves its new game out, Sync now
    // adds it, as Steam's does.
    let by_hand = library::Settings::from_config(
        &butterpollo_config::config::Config::parse("ubisoft_auto_sync = false\n").unwrap(),
    );
    let other = library::ubisoft("1", Path::new("F:/Games/Other"), "Other").unwrap();
    assert!(
        !sync_games(&f.host, &by_hand.automatic(), vec![other.clone()], &all)
            .unwrap()
            .changed()
    );
    assert_eq!(
        sync_games(&f.host, &by_hand, vec![other], &all)
            .unwrap()
            .added,
        1
    );
}

#[test]
fn a_launchers_cover_reaches_a_new_app_and_an_app_without_one_but_never_replaces_one() {
    let f = Fixture::new();
    let all = library::Source::ALL;
    let settings = library::Settings::default();
    // Synced before its cover was read, and one of the user's with their own cover.
    let bare = library::ubisoft("13504", Path::new("F:/Games/Mirage"), "Mirage").unwrap();
    sync_games(&f.host, &settings, vec![bare.clone()], &all).unwrap();
    crate::steam::update_apps(&f.host, |apps| {
        apps.push(
            json!({"name": "Mine", "uuid": "mine", "launcher-source": "ubisoft",
            "launcher-id": "2", "cmd": "uplay://launch/2", "image-path": "D:/mine.png"}),
        );
        true
    })
    .unwrap();
    let mut epic = bare.clone();
    epic.source = library::Source::Epic;
    epic.id = "ns:item:App".into();
    epic.name = "Fresh".into();
    // The converted covers are there already: no conversion and no download.
    let covers = f.host.directory.join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    let mut games = vec![];
    for (mut game, id) in [
        (bare, "13504"),
        (epic, "ns:item:App"),
        (bare_with("2"), "2"),
    ] {
        game.id = id.into();
        let converted = covers.join(format!("launcher_{}.png", game.uuid()));
        std::fs::write(&converted, b"png").unwrap();
        if game.source == library::Source::Epic {
            game.cover_url = Some("https://cdn1.epicgames.com/tall.jpg".into());
        } else {
            game.cover = Some(PathBuf::from(r"F:\Games\cover.jpg"));
        }
        games.push(game);
    }
    let change = sync_games(&f.host, &settings, games.clone(), &all).unwrap();
    assert_eq!((change.added, change.covered), (1, 1));
    let apps: Vec<Value> = f
        .host
        .apps
        .read()
        .unwrap()
        .iter()
        .map(|app| serde_json::to_value(app).unwrap())
        .collect();
    let image = |name: &str| {
        apps.iter()
            .find(|app| app["name"] == name)
            .map(|app| app["image-path"].clone())
            .unwrap()
    };
    let png = |game: &library::Game| {
        json!(
            covers
                .join(format!("launcher_{}.png", game.uuid()))
                .to_string_lossy()
                .replace('\\', "/")
        )
    };
    assert_eq!(image("Mirage"), png(&games[0]));
    assert_eq!(image("Fresh"), png(&games[1]));
    assert_eq!(image("Mine"), "D:/mine.png");
}
fn bare_with(id: &str) -> library::Game {
    library::ubisoft(id, Path::new("F:/Games/Mine"), "Mine").unwrap()
}

#[test]
fn a_restore_brings_back_the_chosen_removed_games_or_all_of_them_on_the_next_sync() {
    let f = Fixture::new();
    let settings = library::Settings::default();
    let all = library::Source::ALL;
    let games = vec![
        library::ubisoft("13504", Path::new("F:/Games/Mirage"), "Mirage").unwrap(),
        library::ubisoft("1", Path::new("F:/Games/Other"), "Other").unwrap(),
    ];
    sync_games(&f.host, &settings, games.clone(), &all).unwrap();
    let synced = |h: &Shared| {
        let apps: Vec<Value> = h
            .apps
            .read()
            .unwrap()
            .iter()
            .map(|app| serde_json::to_value(app).unwrap())
            .collect();
        games
            .iter()
            .map(|game| apps.iter().any(|app| game.matches(app)))
            .collect::<Vec<_>>()
    };
    assert_eq!(synced(&f.host), [true, true]);
    crate::steam::update_library(&f.host, |apps, document| {
        for app in std::mem::take(apps) {
            dismiss(document, &app);
        }
        true
    })
    .unwrap();
    assert_eq!(
        f.host.app_document.read().unwrap()["launcher-dismissed"],
        json!(["ubisoft:13504", "ubisoft:1"])
    );
    // Nothing chosen is refused; a key not on the list restores nothing.
    assert!(restore(&f.host, Some(&[])).is_err());
    let none = restore(&f.host, Some(&["steam:570".to_owned()])).unwrap();
    assert_eq!(none["restored"], 0);
    // One chosen game: off the list, and the sync adds it again; the other stays out.
    let one = restore(&f.host, Some(&["ubisoft:13504".to_owned()])).unwrap();
    assert_eq!(one["restored"], 1);
    sync_games(&f.host, &settings, games.clone(), &all).unwrap();
    assert_eq!(synced(&f.host), [true, false]);
    let saved: Value = serde_json::from_slice(&std::fs::read(&f.host.apps_path).unwrap()).unwrap();
    assert_eq!(saved["launcher-dismissed"], json!(["ubisoft:1"]));
    // All of them.
    assert_eq!(restore(&f.host, None).unwrap()["restored"], 1);
    sync_games(&f.host, &settings, games.clone(), &all).unwrap();
    assert_eq!(synced(&f.host), [true, true]);
    assert_eq!(
        f.host.app_document.read().unwrap()["launcher-dismissed"],
        json!([])
    );
}

#[test]
fn the_start_stamps_synced_apps_once_and_steam_apps_only_after_the_old_opt_in() {
    for (conf, steam) in [
        ("", Value::Null),
        ("steam_enabled = false\n", Value::Null),
        ("steam_enabled = true\n", json!("steam")),
    ] {
        let directory = Fixture::profile();
        std::fs::write(directory.join("sunshine.conf"), conf).unwrap();
        let apps = json!({"apps": [
            {"name": "Portal", "uuid": "p", "steam-id": "620", "steam-managed": "auto"},
            {"name": "Mirage", "uuid": "m", "launcher-source": "ubisoft",
             "launcher-id": "13504", "launcher-managed": "auto"},
            {"name": "Kart", "uuid": "k", "playnite-id": "aa", "playnite-managed": "auto"},
            {"name": "Mine", "uuid": "x", "cmd": "C:/mine.exe"},
        ]});
        std::fs::write(directory.join("apps.json"), apps.to_string()).unwrap();
        let f = Fixture::load(directory.clone());
        stamp_synced(&f.host).unwrap();
        let saved = butterpollo_session::state::load_json(&f.host.apps_path, json!({})).unwrap();
        assert_eq!(saved[library::SYNC_OWNER_VERSION], 1, "{conf}");
        let stamps: Vec<Value> = saved["apps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|app| app[library::SYNCED_BY].clone())
            .collect();
        assert_eq!(
            stamps,
            [
                steam.clone(),
                json!("launcher"),
                json!("playnite"),
                Value::Null
            ],
            "{conf:?}"
        );
        // Once: an app handed over since keeps no stamp at the next start.
        let mut later = saved.clone();
        later["apps"][1]
            .as_object_mut()
            .unwrap()
            .remove(library::SYNCED_BY);
        let directory = Fixture::profile();
        std::fs::write(directory.join("sunshine.conf"), conf).unwrap();
        std::fs::write(directory.join("apps.json"), later.to_string()).unwrap();
        let f = Fixture::load(directory);
        stamp_synced(&f.host).unwrap();
        assert_eq!(
            butterpollo_session::state::load_json(&f.host.apps_path, json!({})).unwrap(),
            later
        );
    }
}

#[test]
fn imports_persist_without_replacing_document_metadata_or_existing_customizations() {
    let f = Fixture::new();
    f.host.app_document.write().unwrap()["custom-root"] = json!({ "keep": true });
    let game = library::ubisoft("13504", Path::new("F:/Games/Mirage"), "Mirage").unwrap();
    let selection = Selection {
        source: game.source,
        id: game.id.clone(),
    };
    assert_eq!(
        import_games(
            &f.host,
            vec![game.clone()],
            std::slice::from_ref(&selection)
        )
        .unwrap()["results"][0]["result"],
        "added"
    );
    crate::steam::update_apps(&f.host, |apps| {
        let app = apps.iter_mut().find(|app| game.matches(app)).unwrap();
        app["name"] = json!("My Mirage");
        app["custom"] = json!([1, 2, 3]);
        app["cmd"] = json!("my command");
        true
    })
    .unwrap();
    let before = std::fs::read(&f.host.apps_path).unwrap();
    assert_eq!(
        import_games(&f.host, vec![game], std::slice::from_ref(&selection)).unwrap()["results"][0]
            ["result"],
        "already_present"
    );
    assert_eq!(
        import_games(&f.host, vec![], &[selection]).unwrap()["results"][0]["result"],
        "failed"
    );
    assert_eq!(std::fs::read(&f.host.apps_path).unwrap(), before);
    let saved: Value = serde_json::from_slice(&before).unwrap();
    assert_eq!(saved["custom-root"], json!({ "keep": true }));
    assert!(
        saved["apps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|app| app["name"] == "My Mirage" && app["custom"] == json!([1, 2, 3]))
    );
}

#[test]
fn the_cover_sweep_removes_only_unreferenced_own_covers_past_the_grace() {
    let directory = std::env::temp_dir().join(format!("rubylight-sweep-{}", uuid::Uuid::new_v4()));
    let covers = directory.join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    for name in [
        "sgdb_dead.png",
        "sgdb_live.png",
        "sgdb_live.failed",
        "launcher_live.png.meta",
        "steam_570.png",
        "playnite_gone.png",
        "mine.png",
        "notes.txt",
    ] {
        std::fs::write(covers.join(name), b"cover").unwrap();
    }
    std::fs::create_dir(covers.join("sgdb_dir.png")).unwrap();
    let apps = vec![
        json!({"uuid": "live", "image-path": "C:/profile/covers/sgdb_live.png",
               "steam-id": "570"}),
        json!({"uuid": "other", "image-path": "D:/mine.png"}),
    ];
    let referenced = referenced_cover_cores(&apps);
    // Within the grace nothing goes, however unreferenced.
    assert_eq!(
        sweep_cover_files(&covers, &referenced, false, Duration::from_secs(3600)),
        0
    );
    // Past it: only our own prefixes, non-referenced, regular files.
    assert_eq!(
        sweep_cover_files(&covers, &referenced, false, Duration::ZERO),
        2,
        "sgdb_dead and playnite_gone go; the live app's steam, sgdb and launcher covers stay"
    );
    for kept in [
        "sgdb_live.png",
        "sgdb_live.failed",
        "launcher_live.png.meta",
        "mine.png",
    ] {
        assert!(covers.join(kept).is_file(), "{kept} stays");
    }
    assert!(!covers.join("sgdb_dead.png").exists());
    assert!(!covers.join("playnite_gone.png").exists());
    assert!(
        covers.join("steam_570.png").is_file(),
        "referenced by steam-id"
    );
    assert!(
        covers.join("sgdb_dir.png").is_dir(),
        "a directory is never swept"
    );
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn a_deleted_apps_covers_go_with_it_and_a_shared_cover_stays() {
    let f = Fixture::new();
    let covers = f.host.directory.join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    for name in [
        "sgdb_dead.png",
        "launcher_dead.png",
        "sgdb_live.png",
        "mine.png",
    ] {
        std::fs::write(covers.join(name), b"cover").unwrap();
    }
    crate::steam::update_apps(&f.host, |apps| {
        apps.push(json!({"name": "Live", "uuid": "live", "image-path": covers.join("sgdb_live.png").to_string_lossy()}));
        true
    })
    .unwrap();
    let removed = cleanup_deleted_covers(
        &f.host,
        &[
            json!({"name": "Dead", "uuid": "dead", "image-path": covers.join("sgdb_dead.png").to_string_lossy()}),
        ],
    );
    assert_eq!(removed, 2, "sgdb_dead and launcher_dead");
    assert!(!covers.join("sgdb_dead.png").exists());
    assert!(!covers.join("launcher_dead.png").exists());
    assert!(covers.join("sgdb_live.png").is_file());
    assert!(
        covers.join("mine.png").is_file(),
        "not an own prefix: untouched"
    );
}

/// A tiny uncompressed BMP, as the image conversion reads.
fn tiny_bmp() -> Vec<u8> {
    let mut bmp = vec![0u8; 54 + 4 * 4 * 3];
    bmp[..2].copy_from_slice(b"BM");
    let len = bmp.len() as u32;
    bmp[2..6].copy_from_slice(&len.to_le_bytes());
    bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
    bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
    bmp[18..22].copy_from_slice(&4i32.to_le_bytes());
    bmp[22..26].copy_from_slice(&4i32.to_le_bytes());
    bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
    bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
    bmp
}

#[test]
fn a_launcher_cover_is_reconverted_when_its_source_changes() {
    let f = Fixture::new();
    let directory =
        std::env::temp_dir().join(format!("rubylight-launcher-stamp-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&directory).unwrap();
    let source = directory.join("boxart.bmp");
    std::fs::write(&source, tiny_bmp()).unwrap();
    let mut game = library::ubisoft("13504", Path::new("F:/Games/Mirage"), "Mirage").unwrap();
    game.cover = Some(source.clone());
    let covers = f.host.directory.join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    let destination = covers.join(format!("launcher_{}.png", game.uuid()));
    std::fs::write(&destination, b"converted earlier").unwrap();
    let meta = covers.join(format!("launcher_{}.png.meta", game.uuid()));
    std::fs::write(&meta, launcher_source_stamp(&source, true).unwrap()).unwrap();
    let budget = || crate::steam::CoverBudget::new(2, Duration::from_secs(60));
    // Same source stamp: the converted cover stands, untouched.
    launcher_cover(&f.host, &mut game, &budget());
    assert_eq!(game.cover.as_deref(), Some(destination.as_path()));
    assert_eq!(std::fs::read(&destination).unwrap(), b"converted earlier");
    // The source changed size: converted again (this one is no image, so the
    // conversion fails and no cover is offered rather than the stale one).
    std::fs::write(&source, b"not an image, and a different size").unwrap();
    let mut game = library::ubisoft("13504", Path::new("F:/Games/Mirage"), "Mirage").unwrap();
    game.cover = Some(source.clone());
    launcher_cover(&f.host, &mut game, &budget());
    assert_eq!(game.cover, None);
    assert_eq!(std::fs::read(&destination).unwrap(), b"converted earlier");
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn a_downloaded_launcher_cover_is_deleted_once_converted() {
    let f = Fixture::new();
    let mut game = library::ubisoft("13504", Path::new("F:/Games/Mirage"), "Mirage").unwrap();
    game.cover_url = Some("https://cdn1.epicgames.com/tall.jpg".into());
    let covers = f.host.directory.join("covers");
    std::fs::create_dir_all(&covers).unwrap();
    let download = covers.join(format!("launcher_{}.download", game.uuid()));
    std::fs::write(&download, tiny_bmp()).unwrap();
    let budget = crate::steam::CoverBudget::new(0, Duration::from_secs(60));
    launcher_cover(&f.host, &mut game, &budget);
    let destination = covers.join(format!("launcher_{}.png", game.uuid()));
    assert_eq!(game.cover.as_deref(), Some(destination.as_path()));
    assert!(std::fs::read(&destination).unwrap().starts_with(b"\x89PNG"));
    assert!(
        !download.exists(),
        "the downloaded source is deleted after conversion"
    );
    assert!(
        covers
            .join(format!("launcher_{}.png.meta", game.uuid()))
            .is_file()
    );
}

#[test]
fn rom_profile_games_sync_remove_dismiss_and_restore_end_to_end() {
    let f = Fixture::new();
    let profile = library::RomProfile {
        id: "switch-1".into(),
        name: "Switch".into(),
        emulator: PathBuf::from(r"C:\Emulators\Emu\emu.exe"),
        args: "-f -g {rom}".into(),
        rom_dir: PathBuf::from(r"D:\ROMs\Switch"),
        extensions: vec![".nsp".into()],
        recursive: false,
    };
    let rom = Path::new(r"D:\ROMs\Switch\Super Mario Odyssey (USA) [0100000000010000].nsp");
    let game = library::rom_game(&profile, rom, true).unwrap();
    let mut settings = library::Settings {
        rom_profiles: vec![profile],
        ..Default::default()
    };
    settings
        .sources
        .get_mut(&library::Source::Rom)
        .unwrap()
        .enabled = true;

    let change = sync_games(
        &f.host,
        &settings,
        vec![game.clone()],
        &library::Source::ALL,
    )
    .unwrap();
    assert_eq!(change.added, 1);
    assert_eq!(change.removed, 0);
    {
        let apps = f.host.apps.read().unwrap();
        let added = apps
            .iter()
            .find(|a| a.name == "Super Mario Odyssey")
            .unwrap();
        assert_eq!(
            added.extra.get("launcher-source").and_then(Value::as_str),
            Some("rom")
        );
        assert_eq!(
            added.extra.get(library::SYNCED_BY).and_then(Value::as_str),
            Some("launcher")
        );
    }

    // Dismissing keeps it out on next sync, until restored.
    let key = library::dismissed_key(library::Source::Rom, &game.id);
    crate::steam::update_library(&f.host, |apps, doc| {
        let index = apps
            .iter()
            .position(|a| a.get("launcher-source").and_then(Value::as_str) == Some("rom"))
            .unwrap();
        let removed = apps.remove(index);
        dismiss(doc, &removed);
        true
    })
    .unwrap();
    assert_eq!(
        sync_games(
            &f.host,
            &settings,
            vec![game.clone()],
            &library::Source::ALL
        )
        .unwrap()
        .added,
        0
    );
    assert_eq!(restore(&f.host, Some(&[key])).unwrap()["restored"], 1);
    assert_eq!(
        sync_games(&f.host, &settings, vec![game], &library::Source::ALL)
            .unwrap()
            .added,
        1
    );
    // Removing the ROM file removes the synced app when Source::Rom is read cleanly.
    assert_eq!(
        sync_games(&f.host, &settings, vec![], &library::Source::ALL)
            .unwrap()
            .removed,
        1
    );
}

mod hsc14_tests {
    use super::super::*;
    use crate::state::test_support::Fixture;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn non_steam_settings_disables_duplicate_steam_scan() {
        let mut settings =
            library::Settings::from_config(&butterpollo_config::config::Config::default());
        settings.steam = true;
        let non_steam = non_steam_settings(&settings);
        assert!(settings.steam);
        assert!(!non_steam.steam);
    }

    #[test]
    fn cold_discovery_releases_global_cache_lock_coalesces_callers_and_respects_invalidate() {
        let f = Fixture::new();
        let settings = settings(&f.host);
        let calls = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));

        let host_bg = f.host.clone();
        let settings_bg = settings.clone();
        let calls_bg = calls.clone();
        let entered_bg = entered.clone();
        let release_bg = release.clone();
        let first = std::thread::spawn(move || {
            discovery_games_with(&host_bg, settings_bg, |_| {
                calls_bg.fetch_add(1, Ordering::Relaxed);
                assert!(
                    DISCOVERY_CACHES.try_lock().is_ok(),
                    "cold discovery must not hold DISCOVERY_CACHES lock"
                );
                entered_bg.store(true, Ordering::Release);
                while !release_bg.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                butterpollo_win_io::library::Discovery {
                    sources: vec![],
                    games: vec![library::Game::new(
                        library::Source::Local,
                        "one".into(),
                        "One".into(),
                        Path::new("."),
                        None,
                    )],
                }
            })
        });

        while !entered.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(2));
        }
        let cold_ref = lock_discovery_caches()
            .get(&f.host.directory)
            .and_then(|c| c.cold.clone())
            .expect("cold scan must be registered while running");
        // Coalesced second caller joins the in-flight cold scan instead of starting another.
        let host_waiter = f.host.clone();
        let settings_waiter = settings.clone();
        let calls_waiter = calls.clone();
        let second = std::thread::spawn(move || {
            discovery_games_with(&host_waiter, settings_waiter, |_| {
                calls_waiter.fetch_add(1, Ordering::Relaxed);
                unreachable!("concurrent cold caller must coalesce")
            })
        });
        while cold_ref.waiters.load(Ordering::Acquire) == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(cold_ref);

        // `invalidate` does not block while cold discovery is running, and prevents pre-invalidate
        // results from being cached as fresh.
        invalidate(&f.host);
        release.store(true, Ordering::Release);

        let (g1, _) = first.join().unwrap();
        let (g2, _) = second.join().unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(g1.len(), 1);
        assert_eq!(g2.len(), 1);
        assert!(
            lock_discovery_caches()
                .get(&f.host.directory)
                .is_some_and(|c| c.games.is_none() && c.stale),
            "invalidated mid-flight cold discovery must not populate fresh cache"
        );
    }
}

#[test]
fn sync_reports_uninstalled_apps_kept_as_user_owned_or_by_setting() {
    let f = Fixture::new();
    let settings = library::Settings::default();
    let synced = library::ubisoft("13504", Path::new("F:/Games/Mirage"), "Mirage").unwrap();
    let handed_over =
        library::ubisoft("3681", Path::new("F:/Games/AC2"), "Assassin's Creed 2").unwrap();
    let imported = library::ubisoft("444", Path::new("F:/Games/Other"), "Other").unwrap();

    // Seed two synced apps plus one manually imported app.
    let initial = sync_games_reported(
        &f.host,
        &settings,
        vec![synced.clone(), handed_over.clone()],
        &library::Source::ALL,
    )
    .unwrap();
    assert_eq!(initial.0.added, 2);
    assert_eq!(initial.1, KeptUninstalled::default());

    crate::steam::update_apps(&f.host, |apps| {
        let ac2 = apps
            .iter_mut()
            .find(|app| app["launcher-id"] == "3681")
            .unwrap();
        library::hand_over(ac2, "launcher");
        apps.push(json!({
            "name": imported.name,
            "uuid": imported.uuid(),
            "launcher-source": "ubisoft",
            "launcher-id": imported.id,
            "cmd": "uplay://launch/444",
        }));
        true
    })
    .unwrap();

    // Clean Ubisoft scan with all three uninstalled: only the launcher-owned app leaves;
    // the handed-over and imported apps are reported as kept_uninstalled_owned.
    let (change, kept) =
        sync_games_reported(&f.host, &settings, vec![], &library::Source::ALL).unwrap();
    assert_eq!(change.removed, 1);
    assert_eq!(
        kept,
        KeptUninstalled {
            owned: 2,
            setting: 0,
        }
    );

    // Repeating the sync reports no changes and still accounts for both user-owned entries.
    let (again, kept_again) =
        sync_games_reported(&f.host, &settings, vec![], &library::Source::ALL).unwrap();
    assert!(!again.changed());
    assert_eq!(
        kept_again,
        KeptUninstalled {
            owned: 2,
            setting: 0,
        }
    );

    // An unread Ubisoft source reports neither entry as kept uninstalled.
    let unread: Vec<library::Source> = library::Source::ALL
        .into_iter()
        .filter(|source| *source != library::Source::Ubisoft)
        .collect();
    assert_eq!(
        sync_games_reported(&f.host, &settings, vec![], &unread)
            .unwrap()
            .1,
        KeptUninstalled::default()
    );

    // With remove_uninstalled disabled, an uninstalled launcher-owned app stays and is
    // reported as kept_uninstalled_setting.
    let mut keep_setting = settings;
    keep_setting
        .sources
        .get_mut(&library::Source::Ubisoft)
        .unwrap()
        .remove_uninstalled = false;
    assert_eq!(
        sync_games_reported(&f.host, &keep_setting, vec![synced], &library::Source::ALL)
            .unwrap()
            .0
            .added,
        1
    );
    let (kept_change, kept_stats) =
        sync_games_reported(&f.host, &keep_setting, vec![], &library::Source::ALL).unwrap();
    assert_eq!(kept_change.removed, 0);
    assert_eq!(
        kept_stats,
        KeptUninstalled {
            owned: 2,
            setting: 1,
        }
    );
}
