//! Local game folder executable heuristics and final library scan deduplication.
use super::{Game, Launch, Source, containing_folders, file_name_of, folder_key, name_key};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

/// A program below a game folder: its path relative to the folder, and its size.
pub struct Program {
    pub path: PathBuf,
    pub size: u64,
}
/// Folders below a game folder that never hold the game's own program.
pub const LOCAL_SKIPPED_FOLDERS: [&str; 16] = [
    "_commonredist",
    "commonredist",
    "redist",
    "redistributables",
    "_redist",
    "__installer",
    "installer",
    "installers",
    "directx",
    "dotnet",
    "vcredist",
    "prereqs",
    "support",
    "easyanticheat",
    "battleye",
    "crashreporter",
];
/// Whether a program (by file name) is part of a game's install, not the game: setup,
/// uninstallers, redistributables, crash reporters, updaters and anti-cheat services.
/// Split a filename stem into lowercase word tokens on separators and CamelCase
/// boundaries so e.g. `"patcher"` matches `"GamePatcher.exe"` without
/// falsely hiding `"dispatcher.exe"`.
fn filename_tokens(stem: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = stem.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_ascii_alphanumeric() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        let boundary = i > 0
            && c.is_ascii_uppercase()
            && (chars[i - 1].is_ascii_lowercase()
                || (chars[i - 1].is_ascii_uppercase()
                    && chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase())));
        if boundary && !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
        current.push(c.to_ascii_lowercase());
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn helper_program(file: &str) -> bool {
    let raw = file
        .strip_suffix(".exe")
        .or_else(|| file.strip_suffix(".EXE"))
        .unwrap_or(file);
    let stem = raw.to_lowercase();
    let tokens = filename_tokens(raw);
    const TOKEN_EXACT: &[&str] = &[
        "unins",
        "uninstall",
        "uninstaller",
        "setup",
        "install",
        "installer",
        "redist",
        "directx",
        "dotnet",
        "crashhandler",
        "crashpad",
        "crashsender",
        "crashdump",
        "bugreport",
        "errorreport",
        "reporter",
        "update",
        "updater",
        "patcher",
        "prereq",
        "prereqs",
        "easyanticheat",
        "battleye",
        "uploader",
        "helper",
        "cefprocess",
        "touchup",
        "cleanup",
        "activation",
        "config",
        "eac",
        "be",
        "be_service",
        "dxsetup",
    ];
    tokens.iter().any(|token| {
        TOKEN_EXACT.contains(&token.as_str())
            || token.starts_with("unins")
            || token.ends_with("setup")
            || token.ends_with("redist")
            || token.ends_with("updater")
    }) || matches!(stem.as_str(), "be_service")
        || stem.contains("crashhandler")
        || stem.contains("easyanticheat")
        || stem.contains("cefprocess")
}
/// The game in `folder`, a subfolder of one of the configured game folders, started by
/// the program `programs` lists below it (at most two folders deep). Helpers
/// ([`helper_program`]) and anything in [`LOCAL_SKIPPED_FOLDERS`] are never it. The program
/// nearest the top wins, then one named like the folder, then the largest. The game is
/// known by its folder, so a newer program does not make it a new game.
pub fn local(folder: &Path, programs: &[Program]) -> Option<Game> {
    let name = file_name_of(&folder.file_name()?.to_string_lossy())
        .trim()
        .to_owned();
    let title = name_key(&name);
    let program = programs
        .iter()
        .filter(|program| {
            let mut parts = program.path.components().rev();
            let file = parts.next().map(|part| part.as_os_str().to_string_lossy());
            file.is_some_and(|file| file.to_lowercase().ends_with(".exe") && !helper_program(&file))
                && program.path.components().count() <= 3
                && parts.all(|part| {
                    matches!(part, Component::Normal(_))
                        && !LOCAL_SKIPPED_FOLDERS
                            .contains(&part.as_os_str().to_string_lossy().to_lowercase().as_str())
                })
        })
        .min_by_key(|program| {
            let stem = name_key(
                &program
                    .path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy(),
            );
            let named = stem.len() >= 3 && (title.contains(&stem) || stem.contains(&title));
            (
                program.path.components().count(),
                !named,
                std::cmp::Reverse(program.size),
                program.path.clone(),
            )
        })?;
    let program = folder.join(program.path.components().collect::<PathBuf>());
    let mut game = Game::new(
        Source::Local,
        folder_key(&folder.to_string_lossy()),
        name,
        folder,
        Some(Launch::Program {
            program: program.to_string_lossy().into_owned(),
            arguments: String::new(),
        }),
    );
    if let Some(parent) = program.parent() {
        game.working_dir = parent.into();
    }
    Some(game)
}

/// The scan's games once every source is read, sorted by name: one per launcher and id,
/// and no game-folder entry for a folder a launcher already lists or one that holds a
/// launcher's games (a library, not a game). A launcher's folder that holds game folders
/// (a record pointing at `D:\Games`) hides none of them.
pub fn finish(mut games: Vec<Game>) -> Vec<Game> {
    let mut seen = HashSet::with_capacity(games.len());
    games.retain(|game| seen.insert((game.source, game.id.clone())));
    if games.iter().any(|game| game.source == Source::Local) {
        let mut launcher_folders = HashSet::new();
        for game in games.iter().filter(|game| game.source != Source::Local) {
            let path = folder_key(&game.install_dir);
            for folder in containing_folders(&path) {
                if !launcher_folders.contains(folder) {
                    launcher_folders.insert(folder.to_owned());
                }
            }
        }
        games.retain(|game| {
            game.source != Source::Local
                || !launcher_folders.contains(&folder_key(&game.install_dir))
        });
    }
    games.sort_by_cached_key(|game| (game.name.to_lowercase(), game.source, game.id.clone()));
    games
}
