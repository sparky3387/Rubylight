//! Tests for generic ROM-folder profiles, `{rom}` formatting, title cleanup, and library merge.
use super::*;
use crate::config_ext::ConfigExt;
use butterpollo_config::config::Config;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn sample_profile() -> RomProfile {
    RomProfile {
        id: "handheld-a1".into(),
        name: "Handheld".into(),
        emulator: PathBuf::from(r"C:\Emulators\MyEmu\myemu.exe"),
        args: "-f -g {rom}".into(),
        rom_dir: PathBuf::from(r"D:\ROMs\Handheld"),
        extensions: vec![".nsp".into(), ".xci".into()],
        recursive: true,
    }
}

#[test]
fn valid_rom_profiles_parse_and_normalize_extensions() {
    let raw = json!([
        {
            "id": "console-1",
            "name": "  Console Games ",
            "emulator": r"  C:\Emulators\Emu\emu.exe  ",
            "args": "  -f -g {rom}  ",
            "rom_dir": r"  D:\ROMs\Console  ",
            "extensions": ["NSP", ".xci", ".nsp", "  .CHD  "],
            "recursive": true
        },
        {
            "id": "unc_share",
            "name": "NAS ROMs",
            "emulator": r"C:\Emulators\Retro\retro.EXE",
            "args": "{rom}",
            "rom_dir": r"\\nas\games\roms",
            "extensions": ["gba", ".bin.ecm"]
        }
    ])
    .to_string();
    let profiles = parse_rom_profiles(&raw).unwrap();
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles[0].name, "Console Games");
    assert_eq!(
        profiles[0].emulator,
        PathBuf::from(r"C:\Emulators\Emu\emu.exe")
    );
    assert_eq!(profiles[0].args, "-f -g {rom}");
    assert_eq!(profiles[0].rom_dir, PathBuf::from(r"D:\ROMs\Console"));
    assert_eq!(profiles[0].extensions, vec![".nsp", ".xci", ".chd"]);
    assert!(profiles[0].recursive);
    assert!(!profiles[1].recursive);
    assert_eq!(profiles[1].extensions, vec![".gba", ".bin.ecm"]);
    assert!(parse_rom_profiles("").unwrap().is_empty());
    assert!(parse_rom_profiles("[]").unwrap().is_empty());
}

#[test]
fn invalid_rom_profiles_are_rejected_with_reasons() {
    let base = json!({
        "id": "emu-1",
        "name": "Console",
        "emulator": r"C:\Emulators\emu.exe",
        "args": "-f {rom}",
        "rom_dir": r"D:\ROMs",
        "extensions": [".iso"],
        "recursive": false
    });
    let mut cases = vec![
        ("not json", "{bad".to_owned()),
        ("not array", base.to_string()),
        (
            "unknown field",
            json!([{"id":"a","name":"A","emulator":r"C:\e.exe","args":"{rom}","rom_dir":r"D:\R","extensions":[".iso"],"extra":1}]).to_string(),
        ),
    ];
    let mutate = |patch: Value| {
        let mut entry = base.clone();
        for (k, v) in patch.as_object().unwrap() {
            entry[k] = v.clone();
        }
        json!([entry]).to_string()
    };
    cases.extend([
        ("bad id", mutate(json!({"id": "bad id"}))),
        ("reserved id", mutate(json!({"id": "__proto__"}))),
        ("empty name", mutate(json!({"name": "   "}))),
        (
            "relative emulator",
            mutate(json!({"emulator": r"emu\emu.exe"})),
        ),
        (
            "non-exe batch emulator",
            mutate(json!({"emulator": r"C:\Emulators\run.bat"})),
        ),
        (
            "non-exe cmd emulator",
            mutate(json!({"emulator": r"C:\Emulators\run.cmd"})),
        ),
        (
            "device path emulator",
            mutate(json!({"emulator": r"\\.\C:\emu.exe"})),
        ),
        (
            "verbatim path emulator",
            mutate(json!({"emulator": r"\\?\C:\emu.exe"})),
        ),
        (
            "traversal emulator",
            mutate(json!({"emulator": r"C:\Emulators\..\emu.exe"})),
        ),
        (
            "ads emulator",
            mutate(json!({"emulator": r"C:\Emulators\emu.exe:stream"})),
        ),
        ("missing {rom}", mutate(json!({"args": "-f --fullscreen"}))),
        (
            "unclosed quote in args",
            mutate(json!({"args": "-f \"{rom}"} )),
        ),
        (
            "newline in args",
            mutate(json!({"args": "-f {rom}\n--evil"})),
        ),
        (
            "relative rom_dir",
            mutate(json!({"rom_dir": r"ROMs\Switch"})),
        ),
        ("device rom_dir", mutate(json!({"rom_dir": r"\\.\D:\ROMs"}))),
        (
            "traversal rom_dir",
            mutate(json!({"rom_dir": r"D:\ROMs\..\Secret"})),
        ),
        ("empty extensions", mutate(json!({"extensions": []}))),
        (
            "wildcard extension",
            mutate(json!({"extensions": ["*.nsp"]})),
        ),
        ("path extension", mutate(json!({"extensions": ["a/b"]}))),
        ("empty extension", mutate(json!({"extensions": ["."]}))),
    ]);
    // Duplicate ids differing only by case.
    let mut dup = base.clone();
    dup["id"] = json!("EMU-1");
    cases.push(("duplicate id", json!([base, dup]).to_string()));

    for (label, input) in cases {
        assert!(
            parse_rom_profiles(&input).is_err(),
            "expected {label} to be rejected: {input}"
        );
    }
}

#[test]
fn extension_filtering_is_case_insensitive_and_exact() {
    let profile = sample_profile();
    assert!(profile.matches_extension(Path::new(r"D:\ROMs\Handheld\Game.nsp")));
    assert!(profile.matches_extension(Path::new(r"D:\ROMs\Handheld\Game.NSP")));
    assert!(profile.matches_extension(Path::new(r"D:\ROMs\Handheld\Game.Xci")));
    assert!(!profile.matches_extension(Path::new(r"D:\ROMs\Handheld\Game.iso")));
    assert!(!profile.matches_extension(Path::new(r"D:\ROMs\Handheld\Game.nsp.bak")));
    assert!(!profile.matches_extension(Path::new(r"D:\ROMs\Handheld\.nsp")));
    assert!(matches_extension(
        Path::new(r"D:\ROMs\Disc.BIN.ECM"),
        &[".bin.ecm".into()]
    ));
}

#[test]
fn format_args_substitutes_and_quotes_rom_safely() {
    let normal = Path::new(r"D:\ROMs\Super Mario Odyssey (USA).nsp");
    assert_eq!(
        format_args("-f -g {rom}", normal).unwrap(),
        r#"-f -g "D:\ROMs\Super Mario Odyssey (USA).nsp""#
    );
    // Wrapping {rom} in quotes in the template does not double-quote it.
    assert_eq!(
        format_args("-f -g \"{rom}\"", normal).unwrap(),
        r#"-f -g "D:\ROMs\Super Mario Odyssey (USA).nsp""#
    );
    // Embedded placeholder inside a flag argument quotes the whole flag+value token cleanly.
    assert_eq!(
        format_args("--fullscreen --game={rom}", normal).unwrap(),
        r#"--fullscreen "--game=D:\ROMs\Super Mario Odyssey (USA).nsp""#
    );
    // Filenames with shell metacharacters and embedded quotes stay a single escaped argument.
    let hostile = Path::new(r#"D:\ROMs\Mario & Luigi | %PATH% ^ !x! " --evil=1 \.nsp"#);
    assert_eq!(
        format_args("-g {rom}", hostile).unwrap(),
        r#"-g "D:\ROMs\Mario & Luigi | %PATH% ^ !x! \" --evil=1 \.nsp""#
    );
    // Trailing backslash before closing quote is escaped per Windows CommandLineToArgvW rules.
    let trailing = Path::new(r"D:\ROMs\odd\");
    assert_eq!(
        format_args("{rom}", trailing).unwrap(),
        r#""D:\ROMs\odd\\""#
    );
    // Quoted static arguments with spaces remain intact.
    assert_eq!(
        format_args(r#"--config "C:\My Configs\emu.ini" -g {rom}"#, normal).unwrap(),
        r#"--config "C:\My Configs\emu.ini" -g "D:\ROMs\Super Mario Odyssey (USA).nsp""#
    );
    // Control characters and unclosed quotes are rejected.
    assert!(format_args("-g {rom}", Path::new("D:\\ROMs\\bad\nfile.nsp")).is_err());
    assert!(format_args("-g \"{rom}", normal).is_err());
}

#[test]
fn rom_title_cleanup_strips_common_tags_and_preserves_meaningful_parts() {
    assert_eq!(
        clean_rom_title("Super Mario Odyssey (USA) (En,Ja,Fr,De,Es,It,Nl,Ru,Zh)"),
        "Super Mario Odyssey"
    );
    assert_eq!(
        clean_rom_title("The Legend of Zelda - Breath of the Wild [01007EF00011E000][v0]"),
        "The Legend of Zelda - Breath of the Wild"
    );
    assert_eq!(
        clean_rom_title("Chrono Trigger (USA) [!]"),
        "Chrono Trigger"
    );
    assert_eq!(
        clean_rom_title("Metroid Prime (USA) (Rev 1) (v1.02)"),
        "Metroid Prime"
    );
    assert_eq!(
        clean_rom_title("Super_Mario_World_(USA, Europe)_[b1]_{deadbeef}"),
        "Super Mario World"
    );
    // Release years stay in display titles.
    assert_eq!(clean_rom_title("DOOM (2016) (USA) [!]"), "DOOM (2016)");
    // Multi-disc markers stay in display title, but are stripped for SteamGridDB cover queries.
    assert_eq!(
        clean_rom_title("Final Fantasy VII (USA) (Disc 1) (Rev 1)"),
        "Final Fantasy VII (Disc 1)"
    );
    assert_eq!(
        clean_rom_artwork_query("Final Fantasy VII (Disc 1)"),
        "Final Fantasy VII"
    );
    // A filename consisting solely of tags falls back to its raw trimmed stem.
    assert_eq!(clean_rom_title("(USA) [!]"), "(USA) [!]");
}

#[test]
fn rom_artwork_query_normalizes_years_articles_discs_serials_versions_and_dots() {
    // 4-digit years stripped in cover-art query, preserved in display title.
    assert_eq!(clean_rom_artwork_query("DOOM (2016)"), "DOOM");
    assert_eq!(
        clean_rom_artwork_query("The Legend of Zelda: Ocarina of Time (1998)"),
        "The Legend of Zelda: Ocarina of Time"
    );
    // Trailing No-Intro / Redump articles moved to front (plain and with subtitle).
    assert_eq!(
        clean_rom_title("Legend of Zelda, The - Ocarina of Time (USA)"),
        "The Legend of Zelda - Ocarina of Time"
    );
    assert_eq!(
        clean_rom_artwork_query("Legend of Zelda, The: Majora's Mask (USA)"),
        "The Legend of Zelda: Majora's Mask"
    );
    assert_eq!(clean_rom_title("Witcher, The (USA)"), "The Witcher");
    assert_eq!(
        clean_rom_title("Link to the Past, A (USA)"),
        "A Link to the Past"
    );
    assert_eq!(
        clean_rom_title("American Tail, An (USA)"),
        "An American Tail"
    );
    // Multi-disc indicators with spaces.
    assert_eq!(
        clean_rom_artwork_query("Final Fantasy VII (USA) (Disc 1 of 3)"),
        "Final Fantasy VII"
    );
    assert_eq!(
        clean_rom_artwork_query("Metal Gear Solid (Disk 2 of 2)"),
        "Metal Gear Solid"
    );
    // Console serial IDs and bare version tags stripped.
    assert_eq!(
        clean_rom_title("Metal Gear Solid (USA) (SLUS-00594)"),
        "Metal Gear Solid"
    );
    assert_eq!(
        clean_rom_title("Demon's Souls (BLUS30443) (1.0.1)"),
        "Demon's Souls"
    );
    assert_eq!(
        clean_rom_title("Bloodborne (CUSA00419) (1.09)"),
        "Bloodborne"
    );
    // Dot-separated stems converted to spaces without breaking normal titles or acronyms.
    assert_eq!(
        clean_rom_title("Super.Mario.Odyssey.(USA)"),
        "Super Mario Odyssey"
    );
    assert_eq!(clean_rom_title("Dr. Mario (USA)"), "Dr. Mario");
    assert_eq!(clean_rom_title("S.T.A.L.K.E.R."), "S.T.A.L.K.E.R.");
    assert_eq!(clean_rom_title(".hack"), ".hack");
}

#[test]
fn rom_game_sets_launch_working_dir_and_handles_missing_emulator() {
    let profile = sample_profile();
    let rom = Path::new(r"D:\ROMs\Handheld\Sub\Metroid Dread (USA) [010093801237C000][v0].nsp");
    let game = rom_game(&profile, rom, true).unwrap();
    assert_eq!(game.source, Source::Rom);
    assert_eq!(game.name, "Metroid Dread");
    assert_eq!(
        game.id,
        r"handheld-a1:d:\roms\handheld\sub\metroid dread (usa) [010093801237c000][v0].nsp"
    );
    assert_eq!(game.install_dir, r"C:\Emulators\MyEmu");
    assert_eq!(game.working_dir, PathBuf::from(r"C:\Emulators\MyEmu"));
    assert_eq!(game.unavailable_reason, None);
    assert_eq!(
        game.launch,
        Some(Launch::Program {
            program: r"C:\Emulators\MyEmu\myemu.exe".into(),
            arguments: format!(r#"-f -g "{}""#, rom.display()),
        })
    );

    let unavailable = rom_game(&profile, rom, false).unwrap();
    assert!(unavailable.launch.is_none());
    assert!(
        unavailable
            .unavailable_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("not found"))
    );
}

#[test]
fn emulator_working_directory_keeps_drive_roots_and_accepts_mixed_separators() {
    let mut profile = sample_profile();
    for (exe, parent) in [
        (r"C:\run.exe", r"C:\"),
        (r"C:/Tools\run.exe", "C:/Tools"),
        (r"C:\Tools/run.exe", r"C:\Tools"),
    ] {
        profile.emulator = exe.into();
        let game = rom_game(&profile, Path::new(r"D:\ROMs\Title.nsp"), true).unwrap();
        assert_eq!(game.working_dir, Path::new(parent));
        assert_eq!(game.name, "Title");
    }
}

#[test]
fn rom_games_reconcile_dedup_and_merge_cleanly_with_other_sources() {
    let profile = sample_profile();
    let rom_a = Path::new(r"D:\ROMs\Handheld\Metroid Dread (USA).nsp");
    let rom_b = Path::new(r"D:\ROMs\Handheld\Hades (USA).nsp");
    let game_a = rom_game(&profile, rom_a, true).unwrap();
    let game_b = rom_game(&profile, rom_b, true).unwrap();

    // finish() deduplicates identical (source, id) pairs and preserves distinct ROMs alongside other sources.
    let epic = epic_game();
    let finished = finish(vec![
        game_a.clone(),
        game_a.clone(),
        game_b.clone(),
        epic.clone(),
    ]);
    assert_eq!(finished.len(), 3);

    // Config round-trip through ConfigExt::update + check_saved + Settings::from_config.
    let mut cfg = Config::default();
    let mut patch = serde_json::Map::new();
    patch.insert(ROM_PROFILES_KEY.into(), json!([profile]));
    cfg.update(&patch).unwrap();
    let keys: Vec<String> = patch.keys().cloned().collect();
    cfg.check_saved(&keys).unwrap();
    let reparsed = Config::parse(&cfg.text()).unwrap();
    let settings = Settings::from_config(&reparsed);
    assert!(settings.enabled(Source::Rom));
    assert_eq!(settings.rom_profiles.len(), 1);
    assert!(settings.reads_rom(&game_a.id));
    assert!(!settings.reads_rom(r"other:d:\roms\handheld\metroid dread (usa).nsp"));

    // Non-recursive profile does not cover subfolder ids.
    let mut non_rec = sample_profile();
    non_rec.recursive = false;
    assert!(non_rec.covers_id(&rom_game_id(&non_rec.id, rom_a)));
    assert!(!non_rec.covers_id(&rom_game_id(
        &non_rec.id,
        Path::new(r"D:\ROMs\Handheld\Sub\Metroid Dread (USA).nsp")
    )));

    // Reconcile adds ROMs, skips a Playnite copy of the same title, and respects dismissal.
    let mut apps = vec![json!({
        "uuid": "playnite-hades",
        "name": "Hades",
        "playnite-id": "pn-1",
        "playnite-plugin-name": "Switch",
    })];
    let change = reconcile(
        &mut apps,
        &[game_a.clone(), game_b.clone()],
        &settings,
        &Source::ALL,
        &[],
    );
    assert_eq!(
        change.added, 1,
        "Metroid Dread added; Hades already in Playnite"
    );
    assert!(
        apps.iter()
            .any(|app| app["name"] == "Metroid Dread" && app["launcher-source"] == "rom")
    );

    // Scan::installed reports installed / uninstalled / unread for ROM games accurately.
    let scan =
        crate::native::Scan::from_games(std::slice::from_ref(&game_a)).reading(settings.clone());
    assert_eq!(scan.installed(&format!("rom:{}", game_a.id)), Some(true));
    assert_eq!(scan.installed(&format!("rom:{}", game_b.id)), Some(false));
    assert_eq!(
        scan.installed(r"rom:removed-profile:d:\roms\other\game.nsp"),
        None,
        "a removed profile is unread, not marked uninstalled"
    );

    // Deleting a ROM app records a dismissal key that prevents re-adding until restored/imported.
    let added_app = apps
        .iter()
        .find(|app| app["launcher-source"] == "rom")
        .unwrap()
        .clone();
    let dismissed = dismissal_keys(&added_app);
    assert_eq!(dismissed, vec![dismissed_key(Source::Rom, &game_a.id)]);
    let mut after_delete = vec![];
    assert_eq!(
        reconcile(
            &mut after_delete,
            std::slice::from_ref(&game_a),
            &settings,
            &Source::ALL,
            &dismissed
        )
        .added,
        0
    );
    // Explicit import adds it back cleanly.
    let imported = import(
        &mut after_delete,
        std::slice::from_ref(&game_a),
        &[selected(&game_a)],
    );
    assert_eq!(imported[0].result, "added");
    assert_eq!(after_delete.len(), 1);
}

#[test]
fn config_ext_rejects_invalid_rom_profiles_on_save_and_settings_ignores_corrupt_file() {
    let mut cfg = Config::default();
    let mut patch = serde_json::Map::new();
    patch.insert(
        ROM_PROFILES_KEY.into(),
        json!([{"id": "bad", "name": "Bad", "emulator": "relative.exe", "args": "-g", "rom_dir": "D:\\ROMs", "extensions": [".nsp"]}]),
    );
    assert!(cfg.update(&patch).is_err());

    let corrupt = Config::parse("library_rom_profiles = [{\"id\":\"bad\"}]\n").unwrap();
    let settings = Settings::from_config(&corrupt);
    assert!(!settings.enabled(Source::Rom));
    assert!(settings.rom_profiles.is_empty());
}
