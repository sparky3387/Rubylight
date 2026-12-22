//! Serialize a native library directly from its games and per-install metadata.
//! Keep the field order of the original JSON maps, including nested artwork and stores.

use super::native_api::library::{Artwork, Game, Library, Store};
use super::native_types::{GameExtra, NativeLibrary};
use serde::{Serialize, Serializer};

#[derive(Serialize)]
struct ArtworkView<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    cover: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hero: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    landscape: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    logo: Option<&'a str>,
    version: &'a str,
}

#[derive(Serialize)]
struct StoreView<'a> {
    id: &'a str,
    name: &'a str,
    source: &'a str,
}

#[derive(Serialize)]
struct GameView<'a> {
    added: bool,
    app_id: u32,
    artwork: ArtworkView<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    collections: Option<&'a [String]>,
    game_id: Option<&'a str>,
    install_id: Option<&'a str>,
    installed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_played: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    launchable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    playtime_minutes: Option<u64>,
    running: bool,
    store: Option<StoreView<'a>>,
    title: &'a str,
}

impl Serialize for NativeLibrary {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct LibraryView<'a> {
            #[serde(serialize_with = "serialize_games")]
            games: &'a NativeLibrary,
            revision: &'a str,
        }
        let Library { revision, games: _ } = &self.library;
        LibraryView {
            games: self,
            revision,
        }
        .serialize(serializer)
    }
}

fn serialize_games<S: Serializer>(lib: &NativeLibrary, serializer: S) -> Result<S::Ok, S::Error> {
    let defaults = GameExtra::default();
    serializer.collect_seq(lib.library.games.iter().enumerate().map(|(index, game)| {
        // Destructure exhaustively so a new API field requires an explicit decision here.
        let Game {
            install_id,
            app_id,
            title,
            game_id,
            store,
            installed,
            running,
            artwork,
            last_played,
            playtime_minutes,
            collections: _,
        } = game;
        let Artwork {
            cover,
            hero,
            version,
        } = artwork;
        let extra = lib.extra.get(index).unwrap_or(&defaults);
        let id = (!install_id.is_empty()).then_some(install_id.as_str());
        GameView {
            added: extra.added,
            app_id: *app_id,
            artwork: ArtworkView {
                cover: cover.as_deref(),
                hero: extra.hero.as_deref().or(hero.as_deref()),
                landscape: extra.landscape.as_deref(),
                logo: extra.logo.as_deref(),
                version,
            },
            collections: id
                .and_then(|id| lib.collections.get(id))
                .filter(|names| !names.is_empty())
                .map(Vec::as_slice),
            game_id: game_id.as_deref(),
            install_id: if extra.added {
                Some(install_id.as_str())
            } else {
                id
            },
            installed: *installed,
            last_played: id
                .and_then(|id| lib.last_played.get(id))
                .copied()
                .or(*last_played),
            launchable: extra.launchable,
            playtime_minutes: id
                .and_then(|id| lib.playtime_minutes.get(id))
                .copied()
                .or(*playtime_minutes),
            running: *running,
            store: store
                .as_ref()
                .map(|Store { id, name, source }| StoreView { id, name, source }),
            title,
        }
    }))
}
