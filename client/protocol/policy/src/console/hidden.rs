//! Hidden-game key extraction, splitting visible vs hidden entries, hidden listings per host,
//! incremental tracking, and starred-item matching across library renumberings.

use super::merge::{Entry, Source};
use super::{Favourite, same_install};
use crate::http::native_api::library::Game;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

/// A hidden game formatted for display (e.g. Settings -> Manage hidden games).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenEntry {
    pub host: String,
    pub install_id: String,
    pub app_id: u32,
    pub title: String,
}

/// A host's hidden games grouped for the hidden-games management sheet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenListing {
    pub host_id: String,
    pub host_name: String,
    pub online: bool,
    pub games: Vec<HiddenEntry>,
}

/// Tracks snapshots of hidden keys (`host + install_id/app_id`) to detect incremental changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HiddenTracker {
    tracked: Vec<Favourite>,
}

impl HiddenTracker {
    /// Records the initial set of hidden keys to watch.
    pub fn following(keys: Vec<Favourite>) -> Self {
        Self { tracked: keys }
    }

    /// Replaces the tracked set with `keys`.
    pub fn set(&mut self, keys: Vec<Favourite>) {
        self.tracked = keys;
    }

    /// Returns whether `current` matches differently from the tracked set, and if changed updates.
    pub fn changed(&mut self, current: &[Favourite]) -> bool {
        let same_set = self.tracked.len() == current.len()
            && self
                .tracked
                .iter()
                .all(|a| current.iter().any(|b| a.same_game_or_bare(b)))
            && current
                .iter()
                .all(|b| self.tracked.iter().any(|a| a.same_game_or_bare(b)));
        if same_set {
            false
        } else {
            self.tracked = current.to_vec();
            true
        }
    }

    pub fn tracked(&self) -> &[Favourite] {
        &self.tracked
    }
}

/// Keys to store when hiding/unhiding `(host, app_id)` on Desktop: includes every copy of
/// the same merged title across paired hosts with a known `unique_id`.
pub fn hide_keys(sources: &[Source<'_>], host: u64, app_id: u32) -> Vec<Favourite> {
    let entries = super::merge::merge_library(sources);
    let Some(entry) = entries.iter().find(|e| {
        e.copies
            .iter()
            .any(|c| c.host == host && c.app_id == app_id)
    }) else {
        return sources
            .iter()
            .find(|s| s.id == host)
            .map_or_else(Vec::new, |s| hide_keys_in_source(s, app_id));
    };
    let mut out = Vec::new();
    for copy in &entry.copies {
        if copy.host_uid.is_empty() {
            continue;
        }
        let ambiguous = sources
            .iter()
            .find(|s| s.id == copy.host)
            .is_some_and(|s| is_ambiguous_install_id(s, &copy.install_id));
        if ambiguous && copy.host == host && copy.app_id != app_id {
            continue;
        }
        let fav = Favourite {
            host: copy.host_uid.clone(),
            install_id: if ambiguous {
                String::new()
            } else {
                copy.install_id.clone()
            },
            app_id: copy.app_id,
            title: entry.title.clone(),
        };
        if !out
            .iter()
            .any(|existing: &Favourite| existing.same_game_or_bare(&fav))
        {
            out.push(fav);
        }
    }
    out
}

/// Keys to store when hiding/unhiding `(host_id, app_id)` by host `unique_id`.
pub fn hide_keys_by_id(sources: &[Source<'_>], host_id: &str, app_id: u32) -> Vec<Favourite> {
    let Some(source) = sources.iter().find(|s| s.unique_id == host_id) else {
        return Vec::new();
    };
    hide_keys_in_source(source, app_id)
}

fn hide_keys_in_source(source: &Source<'_>, app_id: u32) -> Vec<Favourite> {
    let Some(lib) = source.library else {
        return Vec::new();
    };
    if source.unique_id.is_empty() {
        return Vec::new();
    }
    let Some(game) = lib.games.iter().find(|g| g.app_id == app_id) else {
        return Vec::new();
    };
    let ambiguous = is_ambiguous_install_id(source, &game.install_id);
    vec![Favourite {
        host: source.unique_id.to_owned(),
        install_id: if ambiguous {
            String::new()
        } else {
            game.install_id.clone()
        },
        app_id: game.app_id,
        title: game.title.clone(),
    }]
}

fn is_ambiguous_install_id(source: &Source<'_>, install_id: &str) -> bool {
    !install_id.is_empty()
        && source.library.is_some_and(|l| {
            l.games
                .iter()
                .filter(|g| g.install_id.eq_ignore_ascii_case(install_id))
                .nth(1)
                .is_some()
        })
}

/// Whether `(source, install_id, app_id)` is matched by any entry in `hidden`.
///
/// If a host lists the same non-empty `install_id` on multiple entries in its library, that
/// identifier is ambiguous and must hide neither app.
pub fn is_hidden(source: &Source<'_>, install_id: &str, app_id: u32, hidden: &[Favourite]) -> bool {
    if source.unique_id.is_empty() || hidden.is_empty() {
        return false;
    }
    // This runs for every cover. Only search the library when a saved key could match.
    hidden.iter().any(|h| {
        if h.host != source.unique_id {
            return false;
        }
        let same_app = app_id != 0 && h.app_id == app_id;
        if h.install_id.is_empty() || install_id.is_empty() {
            return same_app;
        }
        if h.install_id.eq_ignore_ascii_case(install_id) {
            return !is_ambiguous_install_id(source, install_id);
        }
        same_app && classic_uuid_fallback(source, install_id, h)
    })
}

/// Same app number, different non-empty IDs. A classic `/applist` UUID can stand in for
/// the saved ID unless it names another native game or the saved game has moved.
fn classic_uuid_fallback(source: &Source<'_>, install_id: &str, h: &Favourite) -> bool {
    !source.library.is_some_and(|lib| {
        lib.games.iter().any(|g| {
            g.install_id.eq_ignore_ascii_case(install_id)
                || (g.app_id != h.app_id && g.install_id.eq_ignore_ascii_case(&h.install_id))
        })
    })
}

/// Fold IDs as in `eq_ignore_ascii_case`, borrowing the usual lowercase UUIDs.
pub fn install_key(id: &str) -> Cow<'_, str> {
    if id.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(id.to_ascii_lowercase())
    } else {
        Cow::Borrowed(id)
    }
}

#[derive(Default)]
struct Installation {
    saved: bool,
    repeated: bool,
    // None if this ID occurs on two different apps.
    app: Option<u32>,
}

#[derive(Default)]
struct SavedApp {
    bare: bool,
    classic: bool,
}

/// The same rules as is_hidden for a whole list. Resolve ambiguous IDs and moved
/// games once per library instead of scanning the library for each saved match.
#[derive(Default)]
pub struct HiddenGames<'a> {
    installs: HashMap<Cow<'a, str>, Installation>,
    apps: HashMap<u32, SavedApp>,
}

impl<'a> HiddenGames<'a> {
    pub fn new(source: &Source<'a>, hidden: &'a [Favourite]) -> Self {
        let mut keys = Self::default();
        if source.unique_id.is_empty() {
            return keys;
        }
        let mut saved = hidden
            .iter()
            .filter(|h| h.host == source.unique_id)
            .peekable();
        if saved.peek().is_none() {
            return keys;
        }
        if let Some(library) = source.library {
            keys.installs.reserve(library.games.len());
            for game in &library.games {
                if game.install_id.is_empty() {
                    continue;
                }
                keys.installs
                    .entry(install_key(&game.install_id))
                    .and_modify(|id| {
                        id.repeated = true;
                        id.app = id.app.filter(|&app| app == game.app_id);
                    })
                    .or_insert(Installation {
                        app: Some(game.app_id),
                        ..Default::default()
                    });
            }
        }
        for item in saved {
            let bare = item.install_id.is_empty();
            let classic = if bare {
                false
            } else {
                let id = keys
                    .installs
                    .entry(install_key(&item.install_id))
                    .or_default();
                id.saved = true;
                // The saved ID is absent, or it still belongs only to this app.
                id.app == Some(item.app_id) || (id.app.is_none() && !id.repeated)
            };
            if item.app_id != 0 {
                let app = keys.apps.entry(item.app_id).or_default();
                app.bare |= bare;
                app.classic |= classic;
            }
        }
        keys
    }

    pub fn contains(&self, install_id: &str, app_id: u32) -> bool {
        if install_id.is_empty() {
            return self.apps.contains_key(&app_id);
        }
        let install = self.installs.get(install_key(install_id).as_ref());
        if install.is_some_and(|id| id.saved && !id.repeated) {
            return true;
        }
        self.apps
            .get(&app_id)
            .is_some_and(|app| app.bare || (app.classic && install.is_none()))
    }
}

/// Whether `(host_id, install_id, app_id)` is matched by any entry in `hidden`.
pub fn is_hidden_entry(hidden: &[Favourite], host_id: &str, install_id: &str, app_id: u32) -> bool {
    if host_id.is_empty() {
        return false;
    }
    hidden.iter().any(|h| {
        h.host == host_id
            && same_install(&h.install_id, install_id, app_id != 0 && h.app_id == app_id)
    })
}

/// Whether `(host, app_id)` in `sources` is NOT hidden.
pub fn not_hidden(sources: &[Source<'_>], host: u64, app_id: u32, hidden: &[Favourite]) -> bool {
    sources
        .iter()
        .find(|s| s.id == host)
        .is_none_or(|s| !app_hidden(s, app_id, hidden))
}

/// Whether `(host_id, app_id)` in `sources` is NOT hidden.
pub fn not_hidden_by_id(
    sources: &[Source<'_>],
    host_id: &str,
    app_id: u32,
    hidden: &[Favourite],
) -> bool {
    sources
        .iter()
        .find(|s| s.unique_id == host_id)
        .is_none_or(|s| !app_hidden(s, app_id, hidden))
}

fn app_hidden(source: &Source<'_>, app_id: u32, hidden: &[Favourite]) -> bool {
    if hidden.is_empty() {
        return false;
    }
    let install_id = source
        .library
        .and_then(|l| l.games.iter().find(|g| g.app_id == app_id))
        .map_or("", |g| g.install_id.as_str());
    is_hidden(source, install_id, app_id, hidden)
}

/// Splits merged `entries` into `(shown, hidden)` by filtering each copy against `hidden`.
/// An entry appears in `shown` with its non-hidden copies, and in `hidden` with its hidden copies.
pub fn split_hidden(
    entries: Vec<Entry>,
    sources: &[Source<'_>],
    hidden: &[Favourite],
) -> (Vec<Entry>, Vec<Entry>) {
    let mut shown = entries;
    let mut away = Vec::new();
    if hidden.is_empty() {
        shown.retain(|entry| !entry.copies.is_empty());
        return (shown, away);
    }
    let lookups: Vec<_> = sources
        .iter()
        .map(|s| (s.id, HiddenGames::new(s, hidden)))
        .collect();
    let is_away = |copy: &super::merge::Copy| {
        lookups
            .iter()
            .find(|(host, _)| *host == copy.host)
            .map_or_else(
                || is_hidden_entry(hidden, &copy.host_uid, &copy.install_id, copy.app_id),
                |(_, keys)| keys.contains(&copy.install_id, copy.app_id),
            )
    };
    // Reuse the merged list and each copy list. Only a title split between
    // visible and hidden PCs needs a second key, title and copy list.
    shown.retain_mut(|entry| {
        if entry.copies.is_empty() {
            return false;
        }
        let mut gone = Vec::new();
        if entry.copies.len() == 1 {
            if !is_away(&entry.copies[0]) {
                return true;
            }
            gone = std::mem::take(&mut entry.copies);
        } else {
            gone.extend(entry.copies.extract_if(.., |copy| is_away(copy)));
            if gone.is_empty() {
                return true;
            }
        }
        let mixed = !entry.copies.is_empty();
        away.push(Entry {
            key: if mixed {
                entry.key.clone()
            } else {
                std::mem::take(&mut entry.key)
            },
            title: if mixed {
                entry.title.clone()
            } else {
                std::mem::take(&mut entry.title)
            },
            copies: gone,
        });
        mixed
    });
    (shown, away)
}

// Index just the saved keys. A library may have thousands of games for a
// handful of favourites, and finding the last requested game can end the scan.
#[derive(Default)]
struct SavedKeys<'a> {
    installs: HashMap<Cow<'a, str>, Vec<usize>>,
    bare: HashMap<u32, Vec<usize>>,
    // A saved install ID can also match by app number if the live game has no ID.
    fallback: HashMap<u32, Vec<usize>>,
    remaining: usize,
}

#[derive(Clone, Copy)]
pub(super) enum MatchBy {
    InstallOnly,
    Hidden,
    Starred,
}

impl MatchBy {
    fn allow_app(self, app_id: u32) -> bool {
        match self {
            Self::InstallOnly => false,
            Self::Hidden => true,
            Self::Starred => app_id != 0,
        }
    }

    pub(super) fn accepts(self, source: &Source<'_>) -> bool {
        !matches!(self, Self::Starred) || (source.paired && !source.unique_id.is_empty())
    }
}

pub(super) fn saved_games<'a>(
    items: &[Favourite],
    sources: &[Source<'a>],
    mode: MatchBy,
) -> Vec<Option<&'a Game>> {
    // A few direct comparisons cost less than hashing every ID in a large library.
    if items.len() <= 4 {
        return items
            .iter()
            .map(|item| {
                let library = sources
                    .iter()
                    .find(|s| mode.accepts(s) && s.unique_id == item.host)?
                    .library?;
                library.games.iter().find(|game| {
                    same_install(
                        &item.install_id,
                        &game.install_id,
                        mode.allow_app(item.app_id) && item.app_id == game.app_id,
                    )
                })
            })
            .collect();
    }
    let mut found = vec![None; items.len()];
    let mut wanted: HashMap<&str, SavedKeys<'_>> = HashMap::new();
    for (i, item) in items.iter().enumerate() {
        let keys = wanted.entry(&item.host).or_default();
        if item.install_id.is_empty() {
            if !mode.allow_app(item.app_id) {
                continue;
            }
            keys.bare.entry(item.app_id).or_default().push(i);
        } else {
            keys.installs
                .entry(install_key(&item.install_id))
                .or_default()
                .push(i);
            if mode.allow_app(item.app_id) {
                keys.fallback.entry(item.app_id).or_default().push(i);
            }
        }
        keys.remaining += 1;
    }

    // Only the first source for a host and the first matching game count.
    // In particular a bare app may precede an exact ID match in the library.
    for source in sources.iter().filter(|s| mode.accepts(s)) {
        let Some(mut keys) = wanted.remove(source.unique_id) else {
            continue;
        };
        let Some(library) = source.library else {
            continue;
        };
        for game in &library.games {
            if keys.remaining == 0 {
                break;
            }
            let matching = if game.install_id.is_empty() {
                keys.fallback.remove(&game.app_id)
            } else {
                keys.installs.remove(install_key(&game.install_id).as_ref())
            };
            for i in matching
                .into_iter()
                .chain(keys.bare.remove(&game.app_id))
                .flatten()
            {
                if found[i].is_none() {
                    found[i] = Some(game);
                    keys.remaining -= 1;
                }
            }
        }
    }
    found
}

/// Groups all stored `hidden` items by host, enriching titles & online state from `sources`.
pub fn build_hidden_listings(hidden: &[Favourite], sources: &[Source<'_>]) -> Vec<HiddenListing> {
    let mut by_host: BTreeMap<String, Vec<HiddenEntry>> = BTreeMap::new();
    let games = saved_games(hidden, sources, MatchBy::Hidden);
    for (item, game) in hidden.iter().zip(games) {
        let live_title = game
            .map(|g| g.title.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| item.title.clone());
        by_host
            .entry(item.host.clone())
            .or_default()
            .push(HiddenEntry {
                host: item.host.clone(),
                install_id: item.install_id.clone(),
                app_id: item.app_id,
                title: live_title,
            });
    }

    let mut out = Vec::with_capacity(by_host.len());
    for (host_id, mut games) in by_host {
        games.sort_by_cached_key(|a| a.title.to_lowercase());
        let (host_name, online) = sources.iter().find(|s| s.unique_id == host_id).map_or_else(
            || (host_id.clone(), false),
            |s| (s.name.to_owned(), s.online),
        );
        out.push(HiddenListing {
            host_id,
            host_name,
            online,
            games,
        });
    }
    out.sort_by_key(|a| a.host_name.to_lowercase());
    out
}

/// Reconciles stored `favourites` against live `sources` to repair classic `app_id` renumberings
/// when `install_id` matches in the current library. Returns updated favourites if any changed.
pub fn reconcile_starred(
    favourites: &[Favourite],
    sources: &[Source<'_>],
) -> Option<Vec<Favourite>> {
    if favourites.is_empty() {
        return None;
    }
    let games = saved_games(favourites, sources, MatchBy::InstallOnly);
    let mut updated = None;
    for (i, (fav, game)) in favourites.iter().zip(games).enumerate() {
        let Some(game) = game else { continue };
        let renumbered = game.app_id != 0 && game.app_id != fav.app_id;
        let renamed = !game.title.is_empty() && game.title != fav.title;
        if renumbered || renamed {
            let next = &mut updated.get_or_insert_with(|| favourites.to_vec())[i];
            if renumbered {
                next.app_id = game.app_id;
            }
            if renamed {
                next.title.clone_from(&game.title);
            }
        }
    }
    updated
}
