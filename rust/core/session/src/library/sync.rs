//! Launcher sync ownership stamps, dismissal keys, app indexing, and reconciliation.
use super::{
    Game, Launch, Settings, Source, command_program, containing_folders, folder_key, name_key,
};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::path::Path;

/// Fast non-cryptographic 64-bit hasher for ephemeral local index/reconcile tables.
#[derive(Default)]
struct FastHasher(u64);

impl FastHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn mix(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (chunks, rest) = bytes.as_chunks::<8>();
        for chunk in chunks {
            self.mix(u64::from_ne_bytes(*chunk));
        }
        if !rest.is_empty() {
            let mut tail = 0u64;
            for (i, &b) in rest.iter().enumerate() {
                tail |= u64::from(b) << (i * 8);
            }
            self.mix(tail ^ (rest.len() as u64));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.mix(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.mix(u64::from(i));
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.mix(i as u64);
    }
}

type FastBuildHasher = BuildHasherDefault<FastHasher>;
type FastMap<K, V> = HashMap<K, V, FastBuildHasher>;
type FastSet<K> = HashSet<K, FastBuildHasher>;

/// The app field that marks an app the launcher sync added and keeps in step, as
/// `steam-managed` does for Steam's sync.
pub const MANAGED: &str = "launcher-managed";
/// The app field holding the name the launcher gave the game when its app was made
/// ([`super::Game::app`]): the baseline the sync renames from only while the app still
/// carries it, so a name the user set is never overwritten. Apps made before it are
/// kept as they are: without the baseline nobody can tell a rename from the launcher
/// from one the user made.
pub const LAUNCHER_NAME: &str = "launcher-name";
/// The app field holding the command the launcher gave the game when its app was made:
/// the baseline the sync refreshes launch fields from only while the app still carries
/// it, and hands the app over when it no longer does.
pub const LAUNCHER_COMMAND: &str = "launcher-command";
/// The app document's list of synced games deleted from the library (`source:id`), so the
/// sync does not bring them back. An import of the game takes it off the list.
pub const DISMISSED: &str = "launcher-dismissed";

/// How a game is named in [`DISMISSED`].
pub fn dismissed_key(source: Source, id: &str) -> String {
    format!("{}:{id}", source.key())
}

/// The [`DISMISSED`] entries for an app deleted from the library, whoever added it: its Steam
/// game (`steam:<appid>`), its launcher game and its Playnite game (`playnite:<id>`).
pub fn dismissal_keys(app: &Value) -> Vec<String> {
    let mut keys = vec![];
    if let Some(id) = crate::steam::game_of(app) {
        keys.push(dismissed_key(Source::Steam, &id.to_string()));
    }
    if let Some(source) = app["launcher-source"]
        .as_str()
        .and_then(|key| Source::ALL.into_iter().find(|source| source.key() == key))
        && let Some(id) = app["launcher-id"].as_str().filter(|id| !id.is_empty())
    {
        keys.push(dismissed_key(source, id));
    }
    if let Some(id) = app["playnite-id"].as_str().filter(|id| !id.is_empty()) {
        keys.push(playnite_dismissed_key(id));
    }
    keys.dedup();
    keys
}

pub(crate) const PLAYNITE_PREFIX: &str = "playnite:";

/// How a Playnite game is named in [`DISMISSED`]: its id in lower case.
pub fn playnite_dismissed_key(id: &str) -> String {
    format!("{PLAYNITE_PREFIX}{}", id.to_ascii_lowercase())
}

/// The app field naming the sync that created an app in this profile and still owns it:
/// `steam`, `launcher` or `playnite`. A sync changes or removes only the apps with its own
/// stamp; the `*-managed` markers alone are not enough, because Vibepollo writes them too.
/// Every other app belongs to the user.
pub const SYNCED_BY: &str = "synced-by";
/// The app document's flag that [`stamp_synced`] ran.
pub const SYNC_OWNER_VERSION: &str = "sync-owner-version";
/// Each sync's [`SYNCED_BY`] name and its marker field.
const SYNC_MARKERS: [(&str, &str); 3] = [
    ("steam", "steam-managed"),
    ("launcher", MANAGED),
    ("playnite", "playnite-managed"),
];

/// Whether `sync` (`steam`, `launcher` or `playnite`) created `app` and owns it.
pub fn synced_by(app: &Value, sync: &str) -> bool {
    app[SYNCED_BY].as_str() == Some(sync)
}

/// A synced app saved in the console becomes the user's: `sync`'s stamp goes and its marker
/// becomes `manual`, so no sync renames or removes the app again.
pub fn hand_over(app: &mut Value, sync: &str) {
    let Some(fields) = app.as_object_mut() else {
        return;
    };
    fields.remove(SYNCED_BY);
    if let Some((_, marker)) = SYNC_MARKERS.iter().find(|(name, _)| *name == sync) {
        fields.insert((*marker).into(), json!("manual"));
    }
}

/// Update only the fields a sync owns. Each field is written once, so an
/// unchanged refresh needs neither a copy of the app nor a new JSON string.
pub(crate) struct AppEdit<'a> {
    fields: &'a mut serde_json::Map<String, Value>,
    changed: bool,
}

impl<'a> AppEdit<'a> {
    pub(crate) fn new(app: &'a mut Value) -> Self {
        let changed = !app.is_object();
        if changed {
            *app = json!({});
        }
        Self {
            fields: app.as_object_mut().unwrap(),
            changed,
        }
    }

    pub(crate) fn set<T: Into<Value>>(&mut self, field: &str, value: T)
    where
        Value: PartialEq<T>,
    {
        if self.fields.get(field).is_none_or(|old| old != &value) {
            self.fields.insert(field.into(), value.into());
            self.changed = true;
        }
    }

    pub(crate) fn remove(&mut self, field: &str) {
        self.changed |= self.fields.remove(field).is_some();
    }

    pub(crate) fn optional_text(&mut self, field: &str, value: Option<&str>) {
        if let Some(text) = value.filter(|text| !text.is_empty()) {
            self.set(field, text);
        } else {
            self.remove(field);
        }
    }

    pub(crate) fn changed(&self) -> bool {
        self.changed
    }
}

/// Apps stamped by [`stamp_synced`], by sync.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Stamped {
    pub steam: usize,
    pub launcher: usize,
    pub playnite: usize,
}

/// The one-time ownership stamp for the synced apps an earlier version left, flagged by
/// [`SYNC_OWNER_VERSION`]. `steam-managed: auto` apps are stamped only when `steam_opted_in`
/// (`sunshine.conf` holds `steam_enabled = true`): without it they came from another host and
/// belong to the user. Every `launcher-managed` and `playnite-managed: auto` app is stamped.
/// Returns `None` once it has run.
pub fn stamp_synced(document: &mut Value, steam_opted_in: bool) -> Option<Stamped> {
    let fields = document.as_object_mut()?;
    if fields.get(SYNC_OWNER_VERSION).and_then(Value::as_u64) >= Some(1) {
        return None;
    }
    fields.insert(SYNC_OWNER_VERSION.into(), json!(1));
    let mut stamped = Stamped::default();
    let apps = fields.get_mut("apps").and_then(Value::as_array_mut);
    for app in apps.into_iter().flatten() {
        if app.get(SYNCED_BY).is_some() {
            continue;
        }
        let Some((sync, _)) = SYNC_MARKERS.iter().find(|(sync, marker)| {
            app[*marker].as_str() == Some("auto") && (*sync != "steam" || steam_opted_in)
        }) else {
            continue;
        };
        app[SYNCED_BY] = json!(sync);
        match *sync {
            "steam" => stamped.steam += 1,
            "launcher" => stamped.launcher += 1,
            _ => stamped.playnite += 1,
        }
    }
    Some(stamped)
}

/// The game a synced app was made from, as [`dismissed_key`] names it.
pub fn managed_key(app: &Value) -> Option<String> {
    (app[MANAGED].as_str() == Some("auto"))
        .then(|| {
            Some(format!(
                "{}:{}",
                app["launcher-source"].as_str()?,
                app["launcher-id"].as_str()?
            ))
        })
        .flatten()
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SyncChange {
    pub added: usize,
    pub removed: usize,
    /// Apps of a launcher's game that had no cover and got the launcher's.
    pub covered: usize,
    /// Synced apps whose launch fields (and name, while untouched) were refreshed from
    /// their launcher's current game.
    pub updated: usize,
    /// Synced apps edited outside the console and handed over to the user, as a console
    /// save hands a synced app over: no sync changes or removes them again.
    pub handed_over: usize,
}
impl SyncChange {
    pub fn changed(&self) -> bool {
        self.added + self.removed + self.covered + self.updated + self.handed_over > 0
    }
}

/// The source an app's `launcher-source` names.
#[inline]
fn source_of(app: &Value) -> Option<Source> {
    match app.get("launcher-source").and_then(Value::as_str)? {
        "steam" => Some(Source::Steam),
        "epic" => Some(Source::Epic),
        "battlenet" => Some(Source::Battlenet),
        "ea" => Some(Source::Ea),
        "ubisoft" => Some(Source::Ubisoft),
        "gog" => Some(Source::Gog),
        "microsoft" => Some(Source::Microsoft),
        "local" => Some(Source::Local),
        "rom" => Some(Source::Rom),
        _ => None,
    }
}

/// The games the sync keeps of each source that is on, by source and id: every installed game
/// it can start, less the ones its options leave out, or, with `sync_all_installed` off, the
/// `recent_games` most recently played within `recent_max_age_days` of `now`, as Steam's sync
/// chooses them.
pub fn chosen<'a>(games: &'a [Game], settings: &Settings, now: u64) -> HashSet<(Source, &'a str)> {
    chosen_with_hasher(games, settings, now)
}

fn chosen_with_hasher<'a, S: std::hash::BuildHasher + Default>(
    games: &'a [Game],
    settings: &Settings,
    now: u64,
) -> HashSet<(Source, &'a str), S> {
    let mut chosen = HashSet::with_hasher(S::default());
    for (&source, options) in &settings.sources {
        if !options.enabled {
            continue;
        }
        let mut candidates: Vec<&Game> = games
            .iter()
            .filter(|game| {
                game.source == source
                    && game.unavailable_reason.is_none()
                    && !options.excludes(&game.id, &game.name)
            })
            .collect();
        if !options.sync_all_installed {
            let age = options.recent_max_age_days.saturating_mul(86_400);
            candidates.retain(|game| {
                game.last_played
                    .is_some_and(|at| at > 0 && (age == 0 || (at <= now && now - at <= age)))
            });
            candidates.sort_by(|a, b| b.last_played.cmp(&a.last_played).then(a.id.cmp(&b.id)));
            candidates.truncate(options.recent_games);
        }
        chosen.extend(
            candidates
                .into_iter()
                .map(|game| (source, game.id.as_str())),
        );
    }
    chosen
}

/// The launcher sync: Steam's sync for every other launcher and the game folders, each by its
/// own [`Options`]. Each game the options keep ([`chosen`]) becomes an app marked
/// `launcher-managed: auto`, unless an app already has the game (an import, or Playnite's or
/// Steam's copy), or it was deleted from the library (`dismissed`). An app this sync owns
/// ([`SYNCED_BY`]) leaves when its game is left out (`<launcher>_exclude_games`), and, after a
/// clean read of its launcher (`read`), when the game is no longer installed (with
/// `remove_uninstalled`) or no longer among the recent games. An app of a launcher's game with
/// no cover gets the launcher's, the one thing filled in on an app the user owns. An owned app
/// still installed gets its launch fields (and its name, while untouched) refreshed from its
/// game; an owned app edited outside the console is handed over to the user instead. Apps
/// added by hand or imported are never otherwise changed. Steam keeps its own sync and is
/// skipped here. Sync now passes the settings; the automatic sync [`Settings::automatic`].
pub fn reconcile(
    apps: &mut Vec<Value>,
    games: &[Game],
    settings: &Settings,
    read: &[Source],
    dismissed: &[String],
) -> SyncChange {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    reconcile_at(apps, games, settings, read, dismissed, now)
}

fn edited_outside(app: &Value) -> bool {
    let Some(baseline) = app[LAUNCHER_COMMAND]
        .as_str()
        .filter(|command| !command.is_empty())
    else {
        return false;
    };
    let name_baseline = app[LAUNCHER_NAME].as_str().filter(|name| !name.is_empty());
    app["cmd"].as_str().unwrap_or("") != baseline
        || name_baseline.is_some_and(|base| base != app["name"].as_str().unwrap_or(""))
}

/// [`reconcile`] at `now` (Unix seconds), which the recent games are counted back from.
pub fn reconcile_at(
    apps: &mut Vec<Value>,
    games: &[Game],
    settings: &Settings,
    read: &[Source],
    dismissed: &[String],
    now: u64,
) -> SyncChange {
    let mut change = SyncChange::default();
    // Preserve externally edited apps before uninstall/recent/exclusion filters can drop them.
    for app in apps.iter_mut() {
        if !synced_by(app, "launcher") {
            continue;
        }
        if source_of(app).is_none_or(|source| !read.contains(&source)) {
            continue;
        }
        if edited_outside(app) {
            hand_over(app, "launcher");
            change.handed_over += 1;
        }
    }
    let mut installed: FastMap<(Source, &str), &Game> =
        FastMap::with_capacity_and_hasher(games.len(), FastBuildHasher::default());
    for game in games {
        installed.insert((game.source, game.id.as_str()), game);
    }
    let wanted = chosen_with_hasher::<FastBuildHasher>(games, settings, now);
    let before = apps.len();
    apps.retain(|app| {
        let Some((source, options)) =
            source_of(app).and_then(|source| Some((source, settings.syncs(source)?)))
        else {
            return true;
        };
        if !synced_by(app, "launcher") {
            return true;
        }
        let id = app["launcher-id"].as_str().unwrap_or("");
        if options.excludes(id, app["name"].as_str().unwrap_or("")) {
            return false;
        }
        if !read.contains(&source) {
            return true;
        }
        if installed.contains_key(&(source, id)) {
            // Out of the recent games: it leaves, as Steam's does.
            options.sync_all_installed || wanted.contains(&(source, id))
        } else {
            !(options.remove_uninstalled || !options.sync_all_installed)
        }
    });
    change.removed = before - apps.len();
    let mut dismissed_set: FastSet<&str> =
        FastSet::with_capacity_and_hasher(dismissed.len(), FastBuildHasher::default());
    dismissed_set.extend(dismissed.iter().map(String::as_str));
    let mut index = AppIndex::new(apps);
    for game in games {
        if !wanted.contains(&(game.source, game.id.as_str()))
            || (!dismissed_set.is_empty()
                && dismissed_set.contains(dismissed_key(game.source, &game.id).as_str()))
            || index.matches(apps, game)
        {
            continue;
        }
        if let Ok(mut app) = game.app() {
            app[MANAGED] = json!("auto");
            app[SYNCED_BY] = json!("launcher");
            // A later game finds the app just added, as it found the others.
            index.add(apps.len(), &app);
            apps.push(app);
            change.added += 1;
        }
    }
    // Refresh the apps this sync owns and still has: their launch fields follow the
    // launcher's game, as Steam's sync rewrites its apps, but only while the app still
    // carries the command the sync gave it ([`LAUNCHER_COMMAND`]). An app edited
    // outside the console — its command, or its name against the name the sync gave it
    // ([`LAUNCHER_NAME`]) — is the user's from that moment ([`hand_over`], as a console
    // save does), so nothing here overwrites or later removes it. The name follows the
    // launcher only while it is still the synced one; an app made before the name
    // baseline existed keeps its name. Custom fields and a cover the user set stay.
    for app in apps.iter_mut() {
        if !synced_by(app, "launcher") {
            continue;
        }
        let Some(source) = source_of(app) else {
            continue;
        };
        if !read.contains(&source) {
            continue;
        }
        let id = app["launcher-id"].as_str().unwrap_or("");
        let key = (source, id);
        if !wanted.contains(&key) || app[LAUNCHER_COMMAND].as_str().is_none_or(str::is_empty) {
            continue;
        }
        // Externally edited apps lost their stamp before the removal pass.
        // Refresh only managed fields, without cloning user data or rebuilding the app.
        if let Some(game) = installed.get(&key) {
            change.updated += usize::from(refresh(app, game));
        }
    }
    // A cover the launcher has now, for its games' apps that have none: an app synced before
    // the launcher's covers were read, or an import without one. A cover of the user's stays.
    let mut covers: FastMap<(Source, &str), &Path> = FastMap::default();
    for game in games {
        if settings.syncs(game.source).is_some()
            && let Some(cover) = game.cover.as_deref()
        {
            covers.insert((game.source, game.id.as_str()), cover);
        }
    }
    if covers.is_empty() {
        return change;
    }
    for app in apps.iter_mut() {
        let Some(source) = source_of(app) else {
            continue;
        };
        let id = app["launcher-id"].as_str().unwrap_or("");
        // A cover from SteamGridDB stands in only until the launcher has one.
        if app["image-path"]
            .as_str()
            .is_some_and(|path| !path.is_empty())
            && !crate::steamgriddb::fetched_cover(app)
        {
            continue;
        }
        if let Some(cover) = covers.get(&(source, id)) {
            app["image-path"] = json!(cover.to_string_lossy().replace('\\', "/"));
            if let Some(fields) = app.as_object_mut() {
                fields.remove(crate::steamgriddb::COVER_FIELD);
            }
            change.covered += 1;
        }
    }
    change
}

/// Returns `true` if `value` is already the JSON serialization of `launch`,
/// avoiding per-app `serde_json::Map` allocation on steady-state refresh passes.
fn launch_matches_value(value: &Value, launch: &Launch) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    match launch {
        Launch::Uri { uri } => {
            obj.len() == 2
                && obj.get("kind").and_then(Value::as_str) == Some("uri")
                && obj.get("uri").and_then(Value::as_str) == Some(uri.as_str())
        }
        Launch::Program { program, arguments } => {
            obj.len() == 3
                && obj.get("kind").and_then(Value::as_str) == Some("program")
                && obj.get("program").and_then(Value::as_str) == Some(program.as_str())
                && obj.get("arguments").and_then(Value::as_str) == Some(arguments.as_str())
        }
    }
}

/// Refresh a launcher's own fields once, leaving a name without a baseline alone.
fn refresh(app: &mut Value, game: &Game) -> bool {
    let Ok((launch, command)) = game.launch_command() else {
        return false;
    };
    let has_baseline = app[LAUNCHER_NAME]
        .as_str()
        .is_some_and(|name| !name.is_empty());
    let launch_same = app
        .get("launcher-launch")
        .is_some_and(|existing| launch_matches_value(existing, launch));
    let mut edit = AppEdit::new(app);
    edit.set("cmd", command.as_str());
    edit.set(LAUNCHER_COMMAND, command);
    edit.set("working-dir", game.working_dir.to_string_lossy().as_ref());
    edit.set("launcher-install-dir", game.install_dir.as_str());
    if !launch_same {
        edit.set("launcher-launch", json!(launch));
    }
    if has_baseline {
        edit.set("name", game.name.as_str());
        edit.set(LAUNCHER_NAME, game.name.as_str());
    }
    edit.changed()
}

/// Inline single-entry index list so unique keys (99%+ of apps) allocate no `Vec<usize>`.
enum Slots {
    One(usize),
    Many(Vec<usize>),
}

impl Slots {
    #[inline]
    fn push(&mut self, at: usize) {
        match self {
            Self::One(first) => {
                if *first != at {
                    *self = Self::Many(vec![*first, at]);
                }
            }
            Self::Many(list) => {
                if list.last() != Some(&at) {
                    list.push(at);
                }
            }
        }
    }

    #[inline]
    fn as_slice(&self) -> &[usize] {
        match self {
            Self::One(at) => std::slice::from_ref(at),
            Self::Many(list) => list.as_slice(),
        }
    }
}

#[inline]
fn record_slot<K: Eq + std::hash::Hash>(map: &mut FastMap<K, Slots>, key: K, at: usize) {
    match map.entry(key) {
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(Slots::One(at));
        }
        std::collections::hash_map::Entry::Occupied(mut slot) => {
            slot.get_mut().push(at);
        }
    }
}

#[inline]
fn record_str_slot(map: &mut FastMap<String, Slots>, key: &str, at: usize) {
    if let Some(existing) = map.get_mut(key) {
        existing.push(at);
    } else {
        map.insert(key.to_owned(), Slots::One(at));
    }
}

#[derive(Default)]
struct FolderIndex {
    indexed_len: usize,
    map: FastMap<String, Slots>,
}

fn index_app_folders(map: &mut FastMap<String, Slots>, at: usize, app: &Value) {
    let Some(obj) = app.as_object() else {
        return;
    };
    let text = |key: &str| obj.get(key).and_then(Value::as_str).unwrap_or("");
    let paths = [
        text("working-dir"),
        text("launcher-install-dir"),
        text("steam-install-dir"),
        command_program(text("cmd")),
    ];
    for (i, path) in paths.iter().enumerate() {
        if path.is_empty() || paths[..i].contains(path) {
            continue;
        }
        let path = folder_key(path);
        for folder in containing_folders(&path) {
            record_str_slot(map, folder, at);
        }
    }
}

/// The apps by every key [`Game::matches`] can find one by, so each game looks up its
/// few candidates instead of trying every app. Typed sub-maps avoid allocating lookup
/// keys, inline single-hit entries avoid per-key `Vec<usize>` allocations, and folder
/// ancestor indexing runs lazily only when a [`Source::Local`] game is queried.
#[derive(Default)]
pub struct AppIndex {
    by_launcher: [FastMap<String, Slots>; Source::ALL.len()],
    by_uuid: FastMap<String, Slots>,
    by_steam: FastMap<u32, Slots>,
    by_name: FastMap<String, Slots>,
    contiguous_len: usize,
    by_folder: RefCell<FolderIndex>,
}

impl AppIndex {
    pub fn new(apps: &[Value]) -> Self {
        let mut index = Self {
            by_uuid: FastMap::with_capacity_and_hasher(apps.len(), FastBuildHasher::default()),
            ..Self::default()
        };
        for (at, app) in apps.iter().enumerate() {
            index.add(at, app);
        }
        index
    }

    /// Notes `app`, found at `at` in the apps.
    pub fn add(&mut self, at: usize, app: &Value) {
        if at == self.contiguous_len {
            self.contiguous_len += 1;
        } else {
            index_app_folders(&mut self.by_folder.get_mut().map, at, app);
        }
        let Some(obj) = app.as_object() else {
            return;
        };
        let text = |key: &str| obj.get(key).and_then(Value::as_str);
        if let (Some(source), Some(id)) = (source_of(app), text("launcher-id")) {
            record_str_slot(&mut self.by_launcher[source as usize], id, at);
        }
        if let Some(uuid) = text("uuid") {
            record_str_slot(&mut self.by_uuid, uuid, at);
        }
        if let Some(id) = crate::steam::game_of(app) {
            record_slot(&mut self.by_steam, id, at);
        }
        // Only Steam and Playnite copies can match by title.
        if text("playnite-id").is_some_and(|id| !id.is_empty())
            || text("steam-id").is_some_and(|id| !id.is_empty())
        {
            let name = name_key(text("name").unwrap_or(""));
            if !name.is_empty() {
                record_slot(&mut self.by_name, name, at);
            }
        }
    }

    fn ensure_folders(&self, apps: &[Value]) {
        let target = self.contiguous_len.min(apps.len());
        let mut folders = self.by_folder.borrow_mut();
        while folders.indexed_len < target {
            let at = folders.indexed_len;
            index_app_folders(&mut folders.map, at, &apps[at]);
            folders.indexed_len = at + 1;
        }
    }

    fn visit_candidates(&self, apps: &[Value], game: &Game, mut visit: impl FnMut(usize) -> bool) {
        if let Some(slots) = self.by_launcher[game.source as usize].get(game.id.as_str()) {
            for &at in slots.as_slice() {
                if visit(at) {
                    return;
                }
            }
        }
        if !self.by_uuid.is_empty() {
            let uuid = game.uuid();
            if let Some(slots) = self.by_uuid.get(uuid.as_str()) {
                for &at in slots.as_slice() {
                    if visit(at) {
                        return;
                    }
                }
            }
        }
        if game.source == Source::Steam
            && !self.by_steam.is_empty()
            && let Ok(steam_id) = game.id.parse::<u32>()
            && let Some(slots) = self.by_steam.get(&steam_id)
        {
            for &at in slots.as_slice() {
                if visit(at) {
                    return;
                }
            }
        }
        if !self.by_name.is_empty() {
            let name = name_key(&game.name);
            if !name.is_empty()
                && let Some(slots) = self.by_name.get(name.as_str())
            {
                for &at in slots.as_slice() {
                    if visit(at) {
                        return;
                    }
                }
            }
        }
        if game.source == Source::Local {
            self.ensure_folders(apps);
            let folders = self.by_folder.borrow();
            if !folders.map.is_empty() {
                let folder = folder_key(&game.install_dir);
                if let Some(slots) = folders.map.get(folder.as_str()) {
                    for &at in slots.as_slice() {
                        if visit(at) {
                            return;
                        }
                    }
                }
            }
        }
    }

    /// The first of `apps`, the apps this index was made from, in the apps' order, that
    /// is `game`: what `apps.iter().find(|app| game.matches(app))` finds, reached
    /// through the index's candidates, so a caller that needs the app itself (its
    /// uuid, its cover) need not search every app.
    pub fn find<'a>(&self, apps: &'a [Value], game: &Game) -> Option<&'a Value> {
        let mut first: Option<usize> = None;
        self.visit_candidates(apps, game, |at| {
            if first.is_none_or(|found| at < found)
                && apps.get(at).is_some_and(|app| game.matches(app))
            {
                first = Some(at);
            }
            false
        });
        first.map(|at| &apps[at])
    }

    /// Whether any of `apps`, the apps this index was made from, is `game`: what
    /// `apps.iter().any(|app| game.matches(app))` says.
    pub fn matches(&self, apps: &[Value], game: &Game) -> bool {
        let mut matched = false;
        self.visit_candidates(apps, game, |at| {
            if apps.get(at).is_some_and(|app| game.matches(app)) {
                matched = true;
                true
            } else {
                false
            }
        });
        matched
    }
}
