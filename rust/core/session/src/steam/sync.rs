//! Steam sync settings, game filtering, app identity, and library reconciliation.
use super::Game;
use crate::library::{self, AppEdit};
use butterpollo_config::config::Config;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

/// The Steam settings: its switch and games to leave out are Steam's own; the rest is the
/// shared Library sync group (`library_*` keys), which a `steam_*` key of earlier releases
/// overrides when Steam differed at the fold. Vibepollo's defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub enabled: bool,
    pub auto_sync: bool,
    pub sync_all_installed: bool,
    pub recent_games: usize,
    pub recent_max_age_days: u64,
    pub remove_uninstalled: bool,
    pub include_tools: bool,
    pub include_shortcuts: bool,
    pub exclusions: Vec<(String, String)>,
}
impl Settings {
    pub fn from_config(config: &Config) -> Self {
        let count = |key: &str, default: i64| config.integer(key, default).max(0) as u64;
        let shared_count =
            |option: &str, default: i64| config.integer(&format!("library_{option}"), default);
        Self {
            enabled: config.boolean("steam_enabled", true),
            auto_sync: config.boolean("steam_auto_sync", config.boolean("library_auto_sync", true)),
            sync_all_installed: config.boolean(
                "steam_sync_all_installed",
                config.boolean("library_sync_all_installed", true),
            ),
            recent_games: count("steam_recent_games", shared_count("recent_games", 10)) as usize,
            recent_max_age_days: count(
                "steam_recent_max_age_days",
                shared_count("recent_max_age_days", 30),
            ),
            remove_uninstalled: config.boolean(
                "steam_autosync_remove_uninstalled",
                config.boolean("library_autosync_remove_uninstalled", true),
            ),
            include_tools: config.boolean("steam_include_tools", false),
            include_shortcuts: config.boolean("steam_include_shortcuts", false),
            exclusions: id_names(config.get("steam_exclude_games", "")),
        }
    }
    /// Whether a sync removes managed apps that are no longer selected.
    pub fn removes_missing(&self) -> bool {
        !self.sync_all_installed || self.remove_uninstalled
    }
    pub fn source(&self) -> &'static str {
        if self.sync_all_installed {
            "installed"
        } else {
            "recent"
        }
    }
}
/// `[{"id":"570","name":"Dota 2"}, "730"]` or `570, 730`: plain entries are IDs.
pub fn id_names(value: &str) -> Vec<(String, String)> {
    let value = value.trim();
    if value.is_empty() {
        return vec![];
    }
    match serde_json::from_str::<Value>(value) {
        Ok(Value::Array(entries)) => entries
            .iter()
            .filter_map(|entry| match entry {
                Value::String(id) => Some((id.trim().to_owned(), String::new())),
                Value::Number(id) => Some((id.to_string(), String::new())),
                Value::Object(fields) => {
                    let text = |key: &str| match fields.get(key) {
                        Some(Value::String(s)) => s.trim().to_owned(),
                        Some(Value::Number(n)) => n.to_string(),
                        _ => String::new(),
                    };
                    Some((text("id"), text("name")))
                }
                _ => None,
            })
            .filter(|(id, name)| !id.is_empty() || !name.is_empty())
            .collect(),
        _ => value
            .split(',')
            .map(|id| (id.trim().to_owned(), String::new()))
            .filter(|(id, _)| !id.is_empty())
            .collect(),
    }
}
/// Not a game: tools, runtimes, redistributables and DLC.
pub fn importable(game: &Game, include_tools: bool) -> bool {
    if game.shortcut || include_tools {
        return true;
    }
    if matches!(
        game.app_type.to_ascii_lowercase().as_str(),
        "tool" | "config" | "dlc" | "driver" | "music" | "video"
    ) || [228980, 1070560, 1391110, 1628350, 1824220, 1493710, 4183110].contains(&game.appid)
    {
        return false;
    }
    let name = game.name.to_ascii_lowercase();
    !name.starts_with("proton ")
        && !name.starts_with("steam linux runtime")
        && name != "steamworks common redistributables"
}
fn excluded(id: &str, name: &str, exclusions: &[(String, String)]) -> bool {
    exclusions.iter().any(|(excluded_id, excluded_name)| {
        (!excluded_id.is_empty() && excluded_id == id)
            || (!excluded_name.is_empty() && excluded_name.eq_ignore_ascii_case(name))
    })
}
pub fn is_excluded(game: &Game, exclusions: &[(String, String)]) -> bool {
    !exclusions.is_empty() && excluded(&game.appid.to_string(), &game.name, exclusions)
}
/// The games a sync keeps: every installed one, or the most recently played.
pub fn select<'a>(games: &'a [Game], settings: &Settings, now: u64) -> Vec<&'a Game> {
    let mut selected: Vec<&Game> = games
        .iter()
        .filter(|g| {
            (!g.shortcut || settings.include_shortcuts)
                && importable(g, settings.include_tools)
                && !is_excluded(g, &settings.exclusions)
        })
        .filter(|g| g.installed && (settings.sync_all_installed || g.last_played > 0))
        .collect();
    if settings.sync_all_installed {
        return selected;
    }
    if settings.recent_games == 0 {
        return vec![];
    }
    if settings.recent_max_age_days > 0 {
        let age = settings.recent_max_age_days.saturating_mul(86400);
        selected.retain(|g| g.last_played <= now && now - g.last_played <= age);
    }
    selected.sort_by(|a, b| {
        b.last_played
            .cmp(&a.last_played)
            .then(a.appid.cmp(&b.appid))
    });
    selected.truncate(settings.recent_games);
    selected
}
/// Vibepollo's UUID for a Steam app: "STEAM" in the first fields and the
/// app ID in the last 48 bits.
pub fn canonical_uuid(appid: u32) -> String {
    format!("53544541-4d00-5000-8000-{appid:012x}")
}
/// The Steam app ID an app entry names, from `steam-id` or its UUID.
pub fn app_id_of(app: &Value) -> Option<u32> {
    match app.get("steam-id") {
        Some(Value::Number(id)) => {
            if let Some(id) = id.as_u64().and_then(|id| u32::try_from(id).ok()) {
                return Some(id);
            }
        }
        Some(Value::String(raw)) => {
            if let Ok(id) = raw.parse() {
                return Some(id);
            }
            if raw.to_ascii_lowercase().starts_with("steam-") {
                return raw[6..].parse().ok();
            }
        }
        _ => {}
    }
    let uuid = app.get("uuid")?.as_str()?.to_ascii_lowercase();
    if let Some(id) = uuid.strip_prefix("steam-") {
        return id.parse().ok();
    }
    uuid.strip_prefix("53544541-4d00-5000-8000-")
        .filter(|hex| hex.len() == 12)
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
}
/// The Steam game an app starts, by any of its marks: [`app_id_of`], an "Add games" import's
/// launcher id, or a `steam://rungameid/` or `steam://run/` command.
pub fn game_of(app: &Value) -> Option<u32> {
    app_id_of(app)
        .or_else(|| {
            (app.get("launcher-source").and_then(Value::as_str) == Some("steam"))
                .then(|| app.get("launcher-id")?.as_str()?.parse().ok())
                .flatten()
        })
        .or_else(|| command_app_id(app.get("cmd")?.as_str()?))
}
/// The raw numeric ID in a `steam://rungameid/<id>` or `steam://run/<id>` command.
fn command_raw_id(command: &str) -> Option<u64> {
    let lower = command.to_ascii_lowercase();
    let rest = ["steam://rungameid/", "steam://run/"]
        .iter()
        .find_map(|prefix| lower.find(prefix).map(|at| &lower[at + prefix.len()..]))?;
    let digits = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..digits].parse().ok()
}
/// The app ID in a `steam://rungameid/<id>` or `steam://run/<id>` command.
/// Decodes both 32-bit Steam app IDs and 64-bit non-Steam shortcut rungameids.
fn command_app_id(command: &str) -> Option<u32> {
    let id = command_raw_id(command)?;
    if let Ok(appid) = u32::try_from(id) {
        return Some(appid);
    }
    ((id & 0xFFFF_FFFF) == 0x0200_0000).then_some((id >> 32) as u32)
}
/// Whether a command launches a 64-bit non-Steam Steam shortcut `rungameid`.
pub fn command_is_shortcut(command: &str) -> bool {
    command_raw_id(command)
        .is_some_and(|id| id > u64::from(u32::MAX) && (id & 0xFFFF_FFFF) == 0x0200_0000)
}
/// Whether an app entry starts through Steam, so the games it runs read controllers through
/// Steam Input: a Steam game by any of its marks ([`game_of`]: an imported entry's UUID or app
/// ID, or a `steam://rungameid/` command), or a command or detached command that is a
/// `steam://` link or runs Steam's own program (`steam.exe -applaunch 570`, `-gamepadui`,
/// `-bigpicture`), as the Steam Big Picture entry opens `steam://open/bigpicture`. The Desktop,
/// an entry that starts a game's own .exe and a Playnite entry (Playnite starts its game, its
/// own way) do not.
pub fn launched_through_steam(app: &Value) -> bool {
    use crate::launcher_prompt::{launcher_of, split_program};
    let starts_steam = |command: &str| {
        command.to_ascii_lowercase().contains("steam://")
            || launcher_of(split_program(command).0) == Some("steam")
    };
    game_of(app).is_some()
        || app
            .get("cmd")
            .and_then(Value::as_str)
            .is_some_and(starts_steam)
        || app
            .get("detached")
            .and_then(Value::as_array)
            .is_some_and(|commands| commands.iter().filter_map(Value::as_str).any(starts_steam))
}
fn id_of(app: &Value) -> String {
    app_id_of(app).map_or_else(
        || {
            app.get("steam-id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        },
        |id| id.to_string(),
    )
}
/// The 64-bit Steam `rungameid` for a non-Steam shortcut's 32-bit app ID.
pub fn shortcut_rungameid(appid: u32) -> u64 {
    (u64::from(appid) << 32) | 0x0200_0000
}
/// Whether a saved app entry represents a non-Steam Steam shortcut (either
/// synced with `steam-app-type: "shortcut"` or launching a 64-bit shortcut URI).
pub fn is_shortcut_app(app: &Value) -> bool {
    app.get("steam-app-type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind.eq_ignore_ascii_case("shortcut"))
        || app
            .get("cmd")
            .and_then(Value::as_str)
            .is_some_and(command_is_shortcut)
}
/// The `steam://rungameid/...` URI for `game` (64-bit game ID for non-Steam shortcuts).
pub fn launch_uri(game: &Game) -> String {
    if game.shortcut {
        format!("steam://rungameid/{}", shortcut_rungameid(game.appid))
    } else {
        format!("steam://rungameid/{}", game.appid)
    }
}
/// How a Steam game starts: through the Steam client, so Steam's overlay,
/// cloud saves and launch options apply.
pub fn launch_command(appid: u32) -> String {
    format!("cmd /c start \"\" steam://rungameid/{appid}")
}
/// How a Steam game or non-Steam shortcut starts through the Steam client.
pub fn launch_command_for(game: &Game) -> String {
    format!("cmd /c start \"\" {}", launch_uri(game))
}
/// The fallback cover for Steam apps without artwork.
pub const FALLBACK_IMAGE: &str = "./assets/steam.png";
fn generic(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}
fn set_cover(edit: &mut AppEdit<'_>, cover: &Path) {
    let path = generic(cover);
    edit.set("image-path", path.as_str());
    edit.set("steam-artwork-client-path", path);
    edit.set("steam-artwork-client-compatible", true);
    // Steam's own cover replaces one from SteamGridDB, and its mark goes with it.
    edit.remove(crate::steamgriddb::COVER_FIELD);
}

/// Write a managed app's fields for `game` and report whether any changed.
pub(super) fn update(app: &mut Value, game: &Game, source: &str, cover: Option<&Path>) -> bool {
    let image = app["image-path"].as_str().unwrap_or("");
    let replace_image = image.is_empty() || app["steam-artwork-client-path"] == image;
    let mut edit = AppEdit::new(app);
    if game.name.is_empty() {
        edit.set("name", format!("Steam {}", game.appid));
    } else {
        edit.set("name", game.name.as_str());
    }
    edit.set("uuid", canonical_uuid(game.appid));
    edit.set("steam-id", game.appid.to_string());
    edit.set("steam-managed", "auto");
    edit.set(library::SYNCED_BY, "steam");
    edit.set("steam-source", source);
    edit.optional_text("steam-app-type", Some(&game.app_type));
    edit.set("cmd", launch_command_for(game));
    edit.set("auto-detach", true);
    edit.set("wait-all", false);
    let artwork = game.artwork();
    for (field, path) in [
        ("steam-install-dir", Some(game.install_dir.as_path())),
        ("steam-library-path", Some(game.library_path.as_path())),
        ("steam-icon-path", game.icon_path.as_deref()),
        ("steam-hero-path", game.hero_path.as_deref()),
        ("steam-header-path", game.header_path.as_deref()),
        ("steam-boxart-path", game.portrait_path.as_deref()),
        ("steam-artwork-path", artwork),
    ] {
        edit.optional_text(field, path.map(generic).as_deref());
    }
    let format = artwork
        .and_then(Path::extension)
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase());
    edit.optional_text("steam-artwork-format", format.as_deref());
    if let Some(cover) = cover {
        set_cover(&mut edit, cover);
    } else {
        // Keep a cover the user chose; replace only the one this sync set.
        edit.remove("steam-artwork-client-path");
        edit.remove("steam-artwork-client-compatible");
        if replace_image {
            edit.set("image-path", FALLBACK_IMAGE);
        }
    }
    edit.changed()
}

/// The command this sync writes for `appid` on an app like `app` (a shortcut's 64-bit
/// rungameid when the app is one), for the hand-over check in [`reconcile_checked`].
fn expected_cmd(app: &Value, appid: u32) -> String {
    if is_shortcut_app(app) {
        format!(
            "cmd /c start \"\" steam://rungameid/{}",
            shortcut_rungameid(appid)
        )
    } else {
        launch_command(appid)
    }
}
/// Whether `app` was edited outside the console since this sync wrote it: its command
/// is no longer the one the sync writes for its game, or its cover is no longer the
/// sync's (`steam-artwork-client-path`) while still being a cover of the user's (not
/// SteamGridDB's, which the sync may replace, and not the placeholder). Such an app is
/// handed over ([`library::hand_over`]) instead of being rewritten or removed, as a
/// console save hands a synced app over. An app with no command or no sync cover yet
/// has nothing to diverge from.
fn edited_outside(app: &Value, expected: &str) -> bool {
    let cmd = app.get("cmd").and_then(Value::as_str).unwrap_or("");
    if !cmd.is_empty() && cmd != expected {
        return true;
    }
    let previous = app
        .get("steam-artwork-client-path")
        .and_then(Value::as_str)
        .unwrap_or("");
    let image = app.get("image-path").and_then(Value::as_str).unwrap_or("");
    !previous.is_empty()
        && !image.is_empty()
        && image != previous
        && image != FALLBACK_IMAGE
        && !crate::steamgriddb::fetched_cover(app)
}
/// Bring the Steam apps this sync owns ([`library::SYNCED_BY`]) in `apps` in line with
/// `selected`. Every other app belongs to the user, whatever its marker or UUID: it is never
/// renamed, changed or removed, no second app is added for its game, and only a missing
/// Steam cover is filled in. A synced app edited outside the console (its command or its
/// cover no longer the sync's, [`edited_outside`]) is handed over to the user on the way
/// and from then on left alone like one. Games in `dismissed` (`steam:<appid>`, deleted
/// from the library) are not added. Returns whether anything changed.
pub fn reconcile(
    apps: &mut Vec<Value>,
    selected: &[&Game],
    settings: &Settings,
    covers: &HashMap<u32, PathBuf>,
    dismissed: &[String],
) -> bool {
    reconcile_checked(
        apps,
        selected,
        settings,
        covers,
        dismissed,
        &super::Discovery::default(),
    )
}

/// Like [`reconcile`], refusing to delete auto-synced apps whose Steam library or
/// manifest could not be read cleanly.
pub fn reconcile_checked(
    apps: &mut Vec<Value>,
    selected: &[&Game],
    settings: &Settings,
    covers: &HashMap<u32, PathBuf>,
    dismissed: &[String],
    discovery: &super::Discovery,
) -> bool {
    let dismissed: HashSet<&str> = dismissed.iter().map(String::as_str).collect();
    let games: Vec<&Game> = selected
        .iter()
        .copied()
        .filter(|g| {
            (!g.shortcut || settings.include_shortcuts)
                && importable(g, settings.include_tools)
                && !is_excluded(g, &settings.exclusions)
                && (dismissed.is_empty()
                    || !dismissed.contains(
                        library::dismissed_key(library::Source::Steam, &g.appid.to_string())
                            .as_str(),
                    ))
        })
        .collect();
    let by_id: HashMap<String, &Game> = games.iter().map(|g| (g.appid.to_string(), *g)).collect();
    // The games the user's own apps already have.
    let users: BTreeSet<u32> = apps
        .iter()
        .filter(|app| !library::synced_by(app, "steam"))
        .filter_map(game_of)
        .collect();
    let source = settings.source();
    let remove_missing = settings.removes_missing();
    let mut changed = false;
    let mut seen = BTreeSet::new();
    apps.retain_mut(|app| {
        let steam_id = id_of(app);
        let parsed = app_id_of(app);
        if steam_id.is_empty() || !library::synced_by(app, "steam") {
            if let Some(game) = game_of(app).and_then(|id| by_id.get(&id.to_string()))
                && let Some(cover) = covers.get(&game.appid)
            {
                let image = app.get("image-path").and_then(Value::as_str).unwrap_or("");
                let previous = app
                    .get("steam-artwork-client-path")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if image.is_empty()
                    || image == FALLBACK_IMAGE
                    || (!previous.is_empty() && image == previous)
                    || crate::steamgriddb::fetched_cover(app)
                {
                    let mut edit = AppEdit::new(app);
                    set_cover(&mut edit, cover);
                    changed |= edit.changed();
                }
            }
            return true;
        }
        let name = app.get("name").and_then(Value::as_str).unwrap_or("");
        if excluded(&steam_id, name, &settings.exclusions)
            || seen.contains(&steam_id)
            || parsed.is_some_and(|id| users.contains(&id))
        {
            changed = true;
            return false;
        }
        seen.insert(steam_id.clone());
        if let Some(game) = by_id.get(&steam_id) {
            if edited_outside(app, &launch_command_for(game)) {
                // A manual command or cover belongs to the user from now on.
                library::hand_over(app, "steam");
                changed = true;
            } else {
                changed |= update(
                    app,
                    game,
                    source,
                    covers.get(&game.appid).map(PathBuf::as_path),
                );
            }
        } else if parsed.is_some_and(|id| edited_outside(app, &expected_cmd(app, id))) {
            library::hand_over(app, "steam");
            changed = true;
        } else {
            if let Some(id) = parsed {
                let mut edit = AppEdit::new(app);
                edit.set("uuid", canonical_uuid(id));
                edit.set("steam-id", id.to_string());
                edit.set("steam-managed", "auto");
                changed |= edit.changed();
            }
            if remove_missing && discovery.allows_removal(app, parsed) {
                changed = true;
                return false;
            }
        }
        true
    });
    let existing_ids: HashSet<String> = apps.iter().map(id_of).collect();
    for game in games {
        let key = game.appid.to_string();
        if seen.contains(&key) || users.contains(&game.appid) || existing_ids.contains(&key) {
            continue;
        }
        let mut app = json!({});
        update(
            &mut app,
            game,
            source,
            covers.get(&game.appid).map(PathBuf::as_path),
        );
        apps.push(app);
        changed = true;
    }
    changed
}
