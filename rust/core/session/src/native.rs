//! Native API v1 projections: the host's state turned into the types of
//! [`rubylight_native_api`].
//!
//! Pure functions over plain inputs, so the rules are tested here and the
//! host's handlers only gather the facts. See `docs/native-api.md`.
pub mod workstation_agent;

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::library::Source;
use crate::remote;
use crate::state::{App, Client};
use rubylight_native_api::error::ErrorCode;
use rubylight_native_api::library::{Artwork, Game, Library, Store};
use rubylight_native_api::session::{
    Action, ActionId, LauncherNotice, MovedTo, Owner, PlayingOn, RadeonProfile, Session,
    SessionApp, State,
};

/// List apps, the same bits as `authenticated()` checks in `nvhttp.rs`.
pub const LIST: u32 = 1 << 24;
pub const VIEW: u32 = 1 << 25;
pub const LAUNCH: u32 = 1 << 26;
/// Upload files and Download files, Apollo's bits; the host's File transfer
/// setting must be on too.
pub const FILE_UPLOAD: u32 = 1 << 18;
pub const FILE_DOWNLOAD: u32 = 1 << 19;

/// The most collections `/library` names for one game, and the most bytes of one's name.
pub const MAX_COLLECTIONS_PER_GAME: usize = 20;
pub const MAX_COLLECTION_NAME_BYTES: usize = 100;
/// The most bytes all of a scan's names may take in `/library`'s JSON, where a control character
/// takes six: the whole answer has to stay under what a client reads of it (4 MiB).
pub const MAX_COLLECTIONS_JSON_BYTES: usize = 1024 * 1024;

/// What a name takes in JSON, quotes and comma included.
fn json_bytes(name: &str) -> usize {
    serde_json::to_string(name).map_or(name.len() * 6, |text| text.len()) + 1
}

/// The games the host's last launcher scan found installed, by `game_id`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    installed: BTreeSet<String>,
    /// Source keys the scan did not read (turned off): their games' state is unknown.
    skipped: BTreeSet<String>,
    /// The game folders the scan read, when it read any: a game folder outside them
    /// (a folder since removed or left out) has an unknown state.
    folders: Option<crate::library::Settings>,
    /// When the stores say each game was last played, in seconds since the epoch, `0` for
    /// never: by `game_id` (`steam:570`) and by Playnite game ([`playnite_key`]).
    played: BTreeMap<String, u64>,
    /// How long the stores say each game was played, in minutes, keyed like `played`.
    playtime: BTreeMap<String, u64>,
    /// The collections and categories each game is in, keyed like `played`.
    collections: BTreeMap<String, BTreeSet<String>>,
    /// How many collection names [`Self::collecting`] left out or shortened.
    collections_cut: usize,
    /// What the names in `collections` take in JSON, against [`MAX_COLLECTIONS_JSON_BYTES`].
    collections_bytes: usize,
    /// The installed games by source key and title in [`crate::library::name_key`] form, for
    /// [`Self::playnite_store`]: each title's `game_id`, or None for a title two games share.
    titles: BTreeMap<(String, String), Option<String>>,
    /// Source keys not read because no user was signed in: [`Self::carrying`] keeps what an
    /// earlier scan found for them.
    signed_out: BTreeSet<String>,
}
impl Scan {
    pub fn new(game_ids: impl IntoIterator<Item = String>) -> Self {
        Self {
            installed: game_ids.into_iter().collect(),
            skipped: BTreeSet::new(),
            folders: None,
            played: BTreeMap::new(),
            playtime: BTreeMap::new(),
            collections: BTreeMap::new(),
            collections_cut: 0,
            collections_bytes: 0,
            titles: BTreeMap::new(),
            signed_out: BTreeSet::new(),
        }
    }
    /// Also known by title: these installed games, each its source, title and `game_id`.
    pub fn titled(mut self, games: impl IntoIterator<Item = (Source, String, String)>) -> Self {
        for (source, title, game_id) in games {
            let title = crate::library::name_key(&title);
            if title.is_empty() {
                continue;
            }
            self.titles
                .entry((source.key().to_owned(), title))
                .and_modify(|known| {
                    if known.as_deref() != Some(game_id.as_str()) {
                        *known = None;
                    }
                })
                .or_insert(Some(game_id));
        }
        self
    }
    /// The store game a Playnite app stands for: the installed game of the launcher its library
    /// plugin names (`playnite-plugin-name`) with the same title, when exactly one game has it.
    /// Playnite's connector sends no store ids, so this is how a Playnite copy gets the
    /// `game_id` another PC's own copy of the game has, and clients show the two as one game.
    pub fn playnite_store(&self, app: &App) -> Option<(Store, String)> {
        let text = |key: &str| {
            app.extra
                .get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        };
        text("playnite-id")?;
        let source = Source::of_playnite_plugin(text("playnite-plugin-name")?)?;
        let title = crate::library::name_key(&app.name);
        let game_id = self
            .titles
            .get(&(source.key().to_owned(), title))?
            .clone()?;
        let (_, id) = game_id.split_once(':')?;
        Some((
            Store {
                source: source.key().into(),
                id: id.into(),
                name: source.name().into(),
            },
            game_id,
        ))
    }
    /// The collections these games are in, by `game_id` or [`playnite_key`], up to
    /// [`MAX_COLLECTIONS_PER_GAME`] a game, [`MAX_COLLECTION_NAME_BYTES`] a name and
    /// [`MAX_COLLECTIONS_JSON_BYTES`] in all.
    pub fn collecting(mut self, games: impl IntoIterator<Item = (String, Vec<String>)>) -> Self {
        for (key, names) in games {
            let collected = self.collections.entry(key).or_default();
            for mut name in names {
                if name.len() > MAX_COLLECTION_NAME_BYTES {
                    let end = (0..=MAX_COLLECTION_NAME_BYTES)
                        .rev()
                        .find(|at| name.is_char_boundary(*at))
                        .unwrap_or(0);
                    name.truncate(end);
                    self.collections_cut += 1;
                }
                if collected.contains(&name) {
                    continue;
                }
                let bytes = json_bytes(&name);
                if collected.len() < MAX_COLLECTIONS_PER_GAME
                    && self.collections_bytes + bytes <= MAX_COLLECTIONS_JSON_BYTES
                {
                    self.collections_bytes += bytes;
                    collected.insert(name);
                } else {
                    self.collections_cut += 1;
                }
            }
        }
        self
    }
    /// How many collection names were left out or shortened, for one log line: the scan's own, and
    /// those a game's store and Playnite names go over [`MAX_COLLECTIONS_PER_GAME`] by together.
    pub fn collections_cut(&self, apps: &[App]) -> usize {
        self.collections_cut
            + apps
                .iter()
                .map(|app| {
                    let store = store_of(app).map(|(_, game_id)| game_id);
                    self.all_collections(app, store.as_deref())
                        .len()
                        .saturating_sub(MAX_COLLECTIONS_PER_GAME)
                })
                .sum::<usize>()
    }
    /// The collections the app's game is in, its store's and its Playnite game's together, by name.
    pub fn collections(&self, app: &App) -> Vec<String> {
        let store = store_of(app).map(|(_, game_id)| game_id);
        self.collections_with_store(app, store.as_deref())
    }
    fn collections_with_store(&self, app: &App, store: Option<&str>) -> Vec<String> {
        // A game's store and Playnite names are each within the limit, together maybe not.
        self.all_collections(app, store)
            .into_iter()
            .take(MAX_COLLECTIONS_PER_GAME)
            .cloned()
            .collect()
    }
    fn all_collections(&self, app: &App, store: Option<&str>) -> BTreeSet<&String> {
        let playnite = app
            .extra
            .get("playnite-id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(playnite_key);
        [store, playnite.as_deref()]
            .into_iter()
            .flatten()
            .filter_map(|key| self.collections.get(key))
            .flatten()
            .collect()
    }
    /// When the stores say these games were last played (`0` for never), by `game_id` or
    /// [`playnite_key`]. A key seen twice keeps the later time.
    pub fn playing(mut self, played: impl IntoIterator<Item = (String, u64)>) -> Self {
        keep_max(&mut self.played, played);
        self
    }
    /// How long the stores say these games were played, in minutes (`0` for never), by
    /// `game_id` or [`playnite_key`]. A key seen twice keeps the longer time.
    pub fn played_for(mut self, minutes: impl IntoIterator<Item = (String, u64)>) -> Self {
        keep_max(&mut self.playtime, minutes);
        self
    }
    /// When the app's game was last played (`0` for never), the later of its store's and its
    /// Playnite game's; `None` when no store says.
    pub fn last_played(&self, app: &App) -> Option<u64> {
        app_max(
            &self.played,
            app,
            store_of(app).as_ref().map(|(_, id)| id.as_str()),
        )
    }
    /// How long the app's game was played, in minutes (`0` for never), the longer of its
    /// store's and its Playnite game's, since Playnite imports the stores' times rather than
    /// adding to them; `None` when no store says.
    pub fn playtime_minutes(&self, app: &App) -> Option<u64> {
        app_max(
            &self.playtime,
            app,
            store_of(app).as_ref().map(|(_, id)| id.as_str()),
        )
    }
    /// The scan did not read these sources, so it says nothing about their games.
    pub fn skipping(mut self, sources: impl IntoIterator<Item = Source>) -> Self {
        self.skipped
            .extend(sources.into_iter().map(|source| source.key().to_owned()));
        self
    }
    /// The scan could not read these sources because no user was signed in (the Microsoft
    /// Store at the sign-in screen): skipped, until [`Self::carrying`] gives them the state an
    /// earlier scan found.
    pub fn signed_out(mut self, sources: impl IntoIterator<Item = Source>) -> Self {
        for source in sources {
            self.skipped.insert(source.key().to_owned());
            self.signed_out.insert(source.key().to_owned());
        }
        self
    }
    /// Keeps what the previous scan found for the sources this one could not read while no
    /// user was signed in, when the previous scan read them: a game stays installed at the
    /// sign-in screen instead of turning unknown.
    pub fn carrying(mut self, previous: &Scan) -> Self {
        for source in &self.signed_out {
            if previous.skipped.contains(source) {
                continue;
            }
            let prefix = format!("{source}:");
            self.installed.extend(
                previous
                    .installed
                    .iter()
                    .filter(|game_id| game_id.starts_with(&prefix))
                    .cloned(),
            );
            self.titles.extend(
                previous
                    .titles
                    .iter()
                    .filter(|((key, _), _)| key == source)
                    .map(|(key, game_id)| (key.clone(), game_id.clone())),
            );
            self.skipped.remove(source);
        }
        self
    }
    /// The scan read the game folders of these settings and no others.
    pub fn reading(mut self, settings: crate::library::Settings) -> Self {
        self.folders = Some(settings);
        self
    }
    /// Whether the game is installed, `None` when the scan did not read its source
    /// or, for a game folder, the folder.
    pub fn installed(&self, game_id: &str) -> Option<bool> {
        let (source, id) = game_id.split_once(':').unwrap_or((game_id, ""));
        let unread = self.skipped.contains(source)
            || (source == Source::Local.key()
                && self
                    .folders
                    .as_ref()
                    .is_some_and(|settings| !settings.reads_local(id)))
            || (source == Source::Rom.key()
                && self
                    .folders
                    .as_ref()
                    .is_some_and(|settings| !settings.reads_rom(id)));
        (!unread).then(|| self.contains(game_id))
    }
    pub fn from_games(games: &[crate::library::Game]) -> Self {
        Self::new(
            games
                .iter()
                .map(|game| format!("{}:{}", game.source.key(), game.id)),
        )
        .titled(games.iter().map(|game| {
            let game_id = format!("{}:{}", game.source.key(), game.id);
            (game.source, game.name.clone(), game_id)
        }))
    }
    pub fn contains(&self, game_id: &str) -> bool {
        self.installed.contains(game_id)
    }
    /// Also installed: games the launcher scan leaves out, such as Steam tools.
    pub fn adding(mut self, game_ids: impl IntoIterator<Item = String>) -> Self {
        self.installed.extend(game_ids);
        self
    }
}

/// Adds the values to `map`, keeping the larger one for a key seen twice.
fn keep_max(map: &mut BTreeMap<String, u64>, values: impl IntoIterator<Item = (String, u64)>) {
    for (key, value) in values {
        let kept = map.entry(key).or_insert(value);
        *kept = (*kept).max(value);
    }
}
/// The larger of the values `map` holds for the app's store game and its Playnite game,
/// `None` when it holds neither.
fn app_max(map: &BTreeMap<String, u64>, app: &App, store_id: Option<&str>) -> Option<u64> {
    let store = store_id.and_then(|game_id| map.get(game_id).copied());
    let playnite = app
        .extra
        .get("playnite-id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .and_then(|id| map.get(&playnite_key(id)).copied());
    store.max(playnite)
}

/// The key [`Scan::playing`] and [`Scan::played_for`] take a Playnite game's times by.
pub fn playnite_key(id: &str) -> String {
    format!("playnite:{}", id.to_ascii_lowercase())
}

/// The read-time app field the console shows as "Not installed". Never stored.
pub const NOT_INSTALLED: &str = "not-installed";
/// Whether the app's launcher game is installed: `None` for an app without a launcher
/// id, or one whose source or folder the scan did not read.
pub fn installed(app: &App, scan: &Scan) -> Option<bool> {
    store_of(app)
        .or_else(|| scan.playnite_store(app))
        .and_then(|(_, game_id)| scan.installed(&game_id))
}

fn steam_app_id(app: &App) -> Option<u32> {
    match app.extra.get("steam-id") {
        Some(Value::Number(id)) => {
            if let Some(id) = id.as_u64().and_then(|id| u32::try_from(id).ok()) {
                return Some(id);
            }
        }
        Some(Value::String(raw)) => {
            if let Ok(id) = raw.parse() {
                return Some(id);
            }
            if raw
                .get(..6)
                .is_some_and(|p| p.eq_ignore_ascii_case("steam-"))
            {
                return raw[6..].parse().ok();
            }
        }
        _ => {}
    }
    let uuid = app.extra.get("uuid")?.as_str()?;
    if uuid
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("steam-"))
    {
        return uuid[6..].parse().ok();
    }
    if uuid.len() == 36
        && uuid
            .get(..24)
            .is_some_and(|p| p.eq_ignore_ascii_case("53544541-4d00-5000-8000-"))
    {
        return u32::from_str_radix(&uuid[24..], 16).ok();
    }
    None
}

/// The store an app belongs to and its `<source>:<id>` key, from
/// `launcher-source` and `launcher-id`, or `steam-id` for Steam apps.
fn store_of(app: &App) -> Option<(Store, String)> {
    fn text<'a>(app: &'a App, key: &str) -> Option<&'a str> {
        app.extra
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    }
    if let (Some(source), Some(id)) = (text(app, "launcher-source"), text(app, "launcher-id")) {
        let name = Source::ALL
            .into_iter()
            .find(|candidate| candidate.key() == source)
            .map_or_else(|| source.to_owned(), |known| known.name().to_owned());
        return Some((
            Store {
                source: source.into(),
                id: id.into(),
                name,
            },
            format!("{source}:{id}"),
        ));
    }
    let id = steam_app_id(app)?.to_string();
    Some((
        Store {
            source: Source::Steam.key().into(),
            name: Source::Steam.name().into(),
            id: id.clone(),
        },
        format!("steam:{id}"),
    ))
}

/// The app's `uuid` from `apps.json`. An app without one gets a v5 UUID of its
/// name, which is stable until the app is renamed.
pub fn install_id(app: &App) -> String {
    match app.extra.get("uuid").and_then(Value::as_str) {
        Some(uuid) if !uuid.trim().is_empty() => uuid.into(),
        _ => uuid::Uuid::new_v5(
            &uuid::Uuid::NAMESPACE_URL,
            format!("rubylight:app:{}", app.name).as_bytes(),
        )
        .to_string(),
    }
}

fn hash(bytes: &[u8]) -> String {
    format!("{:08x}", crc32fast::hash(bytes))
}

/// [`library_with`] with the app's `image-path` as the cover fingerprint (no
/// cover without one).
pub fn library(apps: &[App], scan: Option<&Scan>, current: Option<u32>) -> Library {
    library_with(apps, scan, current, |app| {
        app.extra
            .get("image-path")
            .and_then(Value::as_str)
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
    })
}

/// The host's configured apps in console order, without the synthetic Remote
/// session tiles. `scan` is the cached launcher scan (`None` before the first
/// one), `current` the id of the host's current game. `cover` returns what
/// identifies the cover image file, such as its path, size and mtime: the
/// artwork `version` changes when it does. `None` is an app without a cover of
/// its own (the host would send its placeholder): `cover` is left out, so
/// clients show the title instead.
pub fn library_with(
    apps: &[App],
    scan: Option<&Scan>,
    current: Option<u32>,
    cover: impl Fn(&App) -> Option<String>,
) -> Library {
    library_with_artwork(apps, scan, current, cover, |_| None)
}

/// Like [`library_with`], also advertising wide hero artwork (`artwork.hero`)
/// when `hero` returns a fingerprint for the app's local hero image.
pub fn library_with_artwork(
    apps: &[App],
    scan: Option<&Scan>,
    current: Option<u32>,
    cover: impl Fn(&App) -> Option<String>,
    hero: impl Fn(&App) -> Option<String>,
) -> Library {
    let mut games = Vec::with_capacity(apps.len());
    let mut played = Vec::with_capacity(apps.len());
    for app in apps {
        let install_id = install_id(app);
        let id = app.id();
        if remote::identify(id, &install_id).is_some() {
            continue;
        }
        let direct_store = store_of(app);
        let direct_id = direct_store.as_ref().map(|(_, game_id)| game_id.clone());
        let known = direct_store.or_else(|| scan.and_then(|scan| scan.playnite_store(app)));
        let (store, game_id) = match known {
            Some((store, game_id)) => (Some(store), Some(game_id)),
            None => (None, None),
        };
        let installed = match (&game_id, scan) {
            (Some(game_id), Some(scan)) => scan.installed(game_id),
            _ => None,
        };
        let cover_fp = cover(app);
        let hero_fp = hero(app);
        let version = match (&cover_fp, &hero_fp) {
            (Some(c), Some(h)) => hash(format!("{c}\n{h}").as_bytes()),
            (Some(c), None) => hash(c.as_bytes()),
            (None, Some(h)) => hash(format!("hero:{h}").as_bytes()),
            (None, None) => String::new(),
        };
        games.push(Game {
            install_id,
            app_id: id,
            title: app.name.clone(),
            game_id,
            store,
            installed,
            running: false,
            artwork: Artwork {
                cover: cover_fp.map(|_| format!("/appasset?appid={id}&AssetType=2&AssetIdx=0")),
                hero: hero_fp.map(|_| format!("/appasset?appid={id}&AssetType=3&AssetIdx=0")),
                version,
            },
            last_played: None,
            playtime_minutes: None,
            collections: scan
                .map(|scan| scan.collections_with_store(app, direct_id.as_deref()))
                .unwrap_or_default(),
        });
        played.push(scan.map_or((None, None), |scan| {
            (
                app_max(&scan.played, app, direct_id.as_deref()),
                app_max(&scan.playtime, app, direct_id.as_deref()),
            )
        }));
    }
    // The revision leaves `running`, `last_played` and `playtime_minutes` out, so
    // starting or playing a game doesn't make every client refetch the covers.
    struct CrcWriter(crc32fast::Hasher);
    impl std::io::Write for CrcWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.update(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut crc = CrcWriter(crc32fast::Hasher::new());
    let _ = serde_json::to_writer(&mut crc, &games);
    let revision = format!("{:08x}", crc.0.finalize());
    for (game, (last_played, playtime_minutes)) in games.iter_mut().zip(played) {
        game.running = current == Some(game.app_id);
        game.last_played = last_played;
        game.playtime_minutes = playtime_minutes;
    }
    Library { revision, games }
}

/// What the host's session state machine reports right now
/// ([`crate::session_state::Machine::snapshot`]). `session_view` turns it into
/// the wire type for one caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub revision: u64,
    pub state: State,
    /// There is a running game, whoever owns it. After End session it is true
    /// while the state is `idle`.
    pub game_running: bool,
    /// The uuid of the device that owns the session. Always set unless the
    /// state is `idle`.
    pub owner: Option<String>,
    pub app: Option<SessionApp>,
    pub since_unix_ms: Option<u64>,
    pub suspended_until_unix_ms: Option<u64>,
    /// A launcher shows a prompt in place of the game. The host adds it; the machine does not
    /// know it.
    pub launcher: Option<LauncherNotice>,
    /// The Radeon profile of the running app, as applied. The host adds it too.
    pub radeon_profile: Option<RadeonProfile>,
    /// The device playing the game, the one another device can continue from. The host adds it.
    pub holder: Option<Holder>,
}
/// The device playing the running game on a plain stream, or suspended from one. Nucleus Co-op
/// and background streams never count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    pub uuid: String,
    pub device: String,
}
impl Default for SessionSnapshot {
    fn default() -> Self {
        Self {
            revision: 0,
            state: State::Idle,
            game_running: false,
            owner: None,
            app: None,
            since_unix_ms: None,
            suspended_until_unix_ms: None,
            launcher: None,
            radeon_profile: None,
            holder: None,
        }
    }
}

/// Whether the administrator granted this device Host control. The rule
/// lives in [`Client::allows_host_control`].
pub fn host_control(client: &Client) -> bool {
    client.allows_host_control()
}

/// The session as `caller` may see it, with the actions it may run.
/// Where the caller's stream went. The device's name needs List or View, as `playing_on` does;
/// without them the caller still learns that it moved, so it stops recovering, with no name.
pub fn moved_view(moved: Option<MovedTo>, caller: &Client) -> Option<MovedTo> {
    moved.map(|moved| {
        if caller.allows(LIST) || caller.allows(VIEW) {
            moved
        } else {
            MovedTo {
                device: String::new(),
                ..moved
            }
        }
    })
}
pub fn session_view(snapshot: &SessionSnapshot, caller: &Client) -> Session {
    let state = snapshot.state;
    let idle = state == State::Idle;
    // The host always names the owner of a session that isn't idle. Without
    // one, every caller would read as another device.
    debug_assert!(
        idle || snapshot.owner.is_some(),
        "a {state:?} session needs an owner"
    );
    let owns = !idle && snapshot.owner.as_deref() == Some(caller.uuid.as_str());
    let owner = if idle {
        Owner::None
    } else if owns {
        Owner::You
    } else {
        Owner::OtherDevice
    };
    let can_see = caller.allows(VIEW) || caller.allows(LAUNCH);
    let details = owns && can_see;
    let host_control = host_control(caller);
    let reason = |id: ActionId| -> Option<ErrorCode> {
        // Another device's session is refused whatever the permissions.
        if !idle && !owns {
            return Some(ErrorCode::NotSessionOwner);
        }
        match id {
            ActionId::Resume => {
                if !caller.allows(VIEW) {
                    return Some(ErrorCode::PermissionRequired);
                }
                match state {
                    // While streaming too: `/resume` supersedes the same
                    // device's stream, which is how it reconnects after a
                    // crash.
                    State::Suspended | State::Streaming => None,
                    State::Idle => Some(ErrorCode::NoSession),
                    State::Preparing | State::Launching | State::Stopping => {
                        Some(ErrorCode::SessionBusy)
                    }
                    State::Unknown => Some(ErrorCode::Internal),
                }
            }
            ActionId::Disconnect => {
                if !can_see {
                    return Some(ErrorCode::PermissionRequired);
                }
                match state {
                    State::Streaming => None,
                    State::Idle => Some(ErrorCode::NoSession),
                    _ => Some(ErrorCode::NotStreaming),
                }
            }
            ActionId::End => {
                if !caller.allows(LAUNCH) {
                    return Some(ErrorCode::PermissionRequired);
                }
                match state {
                    State::Idle => Some(ErrorCode::NoSession),
                    // The launch holds `launch_transition` for minutes.
                    State::Preparing | State::Launching => Some(ErrorCode::SessionBusy),
                    // Stopping: repeating End is safe.
                    _ => None,
                }
            }
            ActionId::CloseGame => {
                if !caller.allows(LAUNCH) {
                    return Some(ErrorCode::PermissionRequired);
                }
                if !host_control {
                    return Some(ErrorCode::HostControlRequired);
                }
                match state {
                    State::Preparing | State::Launching => Some(ErrorCode::SessionBusy),
                    // With no session, it closes a game End session left
                    // behind.
                    State::Idle if !snapshot.game_running => Some(ErrorCode::NoSession),
                    _ => None,
                }
            }
            ActionId::Unknown => Some(ErrorCode::Internal),
        }
    };
    let actions = [
        ActionId::Resume,
        ActionId::Disconnect,
        ActionId::End,
        ActionId::CloseGame,
    ]
    .into_iter()
    .map(|id| {
        let reason = reason(id);
        Action {
            id,
            allowed: reason.is_none(),
            reason,
        }
    })
    .collect();
    Session {
        revision: snapshot.revision,
        state,
        owner,
        app: snapshot.app.clone().filter(|_| details),
        game_running: snapshot.game_running,
        since_unix_ms: snapshot.since_unix_ms.filter(|_| details),
        suspended_until_unix_ms: snapshot
            .suspended_until_unix_ms
            .filter(|_| details && state == State::Suspended),
        // What the host noticed about the owner's own game is the owner's to see.
        launcher: snapshot.launcher.clone().filter(|_| details),
        radeon_profile: snapshot.radeon_profile.clone().filter(|_| details),
        // The host's microphone receiver knows this, not the snapshot; it sets it.
        microphone_busy: false,
        playing_on: snapshot
            .holder
            .as_ref()
            // A device's own second screen is the device, not another one.
            .filter(|holder| {
                crate::state::device_uuid(&holder.uuid) != crate::state::device_uuid(&caller.uuid)
            })
            .filter(|_| caller.allows(LIST) || caller.allows(VIEW))
            .zip(snapshot.app.clone())
            .map(|(holder, app)| PlayingOn {
                device: holder.device.clone(),
                app,
            }),
        // The host's record of moved streams knows this, not the snapshot; it sets it.
        moved_to: None,
        owns_game: false,
        press_failed: false,
        actions,
    }
}

pub mod doctor;

#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod tests;
