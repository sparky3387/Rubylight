//! Store manifest parsers for Epic Games, EA app, Ubisoft Connect, and GOG.
use super::{Game, Launch, Source, same_folder, within};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, hash_map::Entry};
use std::path::{Component, Path, PathBuf};

pub(super) fn identifier(value: &str) -> Result<&str> {
    ensure!(
        !value.is_empty()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b)),
        "The launcher record has an invalid game identifier."
    );
    Ok(value)
}
fn uri_part(value: &str) -> String {
    value
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
pub(super) fn relative_file(folder: &Path, value: &str) -> Result<PathBuf> {
    let path = Path::new(value);
    ensure!(
        !value.is_empty()
            && !value.contains(['\0', ':'])
            && !value.starts_with(['/', '\\'])
            && !value.split(['/', '\\']).any(|part| part == "..")
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_) | Component::CurDir)),
        "The game record has an invalid relative file path."
    );
    // A manifest can use either Windows separator even on a native POSIX filesystem.
    if cfg!(not(windows)) && folder.is_absolute() && value.contains('\\') {
        return Ok(folder.join(value.replace('\\', "/")));
    }
    Ok(folder.join(path))
}

pub fn epic(bytes: &[u8]) -> Result<Option<Game>> {
    let record: Value = serde_json::from_slice(bytes)?;
    let text = |key: &str| record[key].as_str().unwrap_or("");
    if record["bIsIncompleteInstall"] == true
        || (!text("MainGameAppName").is_empty() && text("MainGameAppName") != text("AppName"))
    {
        return Ok(None);
    }
    let app = identifier(text("AppName"))?;
    let namespace = identifier(text("CatalogNamespace"))?;
    let item = identifier(text("CatalogItemId"))?;
    ensure!(
        !text("DisplayName").trim().is_empty(),
        "The Epic game has no name."
    );
    ensure!(
        !text("InstallLocation").is_empty(),
        "The Epic game has no installation folder."
    );
    let folder = Path::new(text("InstallLocation"));
    // DLC and launcher components do not have a game executable.
    if text("LaunchExecutable").is_empty() {
        return Ok(None);
    }
    relative_file(folder, text("LaunchExecutable"))?;
    let id = format!("{namespace}:{item}:{app}");
    Ok(Some(Game::new(
        Source::Epic,
        id.clone(),
        text("DisplayName").into(),
        folder,
        Some(Launch::Uri {
            uri: format!(
                "com.epicgames.launcher://apps/{}?action=launch&silent=true",
                uri_part(&id)
            ),
        }),
    )))
}

/// Installed games from Epic Games Launcher 0.129+ (`com.epicgames.eglv2\installations.jsonl`).
///
/// The file is an append-only JSON Lines journal: a header object followed by installation
/// records keyed by `installationId` where the last record for an ID wins. Since `eglv2`
/// records may omit a display title, `resolve_name` provides a fallback name for the game folder.
///
/// Per-line JSON and per-record validation errors are collected into the returned `Vec<String>`
/// instead of aborting the whole file, so valid games remain discovered while any parse errors
/// still mark the Epic source incomplete and protect synced entries from deletion.
pub fn epic_v2(
    bytes: &[u8],
    mut resolve_name: impl FnMut(&Path) -> String,
) -> Result<(Vec<Game>, Vec<String>)> {
    let text = std::str::from_utf8(bytes)
        .context("The Epic Games installations file is not valid UTF-8.")?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut records: Vec<(usize, Value)> = Vec::new();
    let mut by_install_id: HashMap<String, usize> = HashMap::new();
    let mut errors: Vec<String> = Vec::new();
    for (index, raw_line) in text.lines().enumerate() {
        let line_no = index + 1;
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let record: Value = match serde_json::from_str(line) {
            Ok(record) => record,
            Err(error) => {
                errors.push(format!(
                    "line {line_no}: Invalid Epic Games installation record: {error}"
                ));
                continue;
            }
        };
        if !record.is_object() {
            errors.push(format!(
                "line {line_no}: Invalid Epic Games installation record."
            ));
            continue;
        }
        let install_key = {
            let field = |key: &str| record[key].as_str().map_or("", str::trim);
            let install_id = field("installationId");
            let has_game_fields = !field("namespace").is_empty()
                || !field("itemId").is_empty()
                || !field("artifactId").is_empty();
            if install_id.is_empty() && !has_game_fields {
                continue;
            }
            (!install_id.is_empty()).then(|| install_id.to_ascii_lowercase())
        };
        match install_key {
            Some(key) => match by_install_id.entry(key) {
                Entry::Occupied(entry) => records[*entry.get()] = (line_no, record),
                Entry::Vacant(entry) => {
                    entry.insert(records.len());
                    records.push((line_no, record));
                }
            },
            None => records.push((line_no, record)),
        }
    }

    let mut games = Vec::new();
    for (line_no, record) in &records {
        if record["complete"] != Value::Bool(true)
            || record["removed"] == Value::Bool(true)
            || record["uninstalled"] == Value::Bool(true)
        {
            continue;
        }
        let text = |key: &str| record[key].as_str().map_or("", str::trim);
        let platform = text("platform");
        if !platform.is_empty() && !platform.eq_ignore_ascii_case("windows") {
            continue;
        }
        // DLC and launcher components do not have a game executable.
        let launch_exe = text("launchExecutable");
        if launch_exe.is_empty() {
            continue;
        }
        let parsed = (|| -> Result<Game> {
            let namespace = identifier(text("namespace"))?;
            let item = identifier(text("itemId"))?;
            let artifact = identifier(text("artifactId"))?;
            let install_dir = text("dir");
            ensure!(
                !install_dir.is_empty(),
                "The Epic game has no installation folder."
            );
            let folder = Path::new(install_dir);
            relative_file(folder, launch_exe)?;
            let explicit_name = ["displayName", "DisplayName", "title", "Title"]
                .into_iter()
                .find_map(|key| {
                    let value = text(key);
                    (!value.is_empty()).then_some(value)
                });
            let name = if let Some(explicit) = explicit_name {
                explicit.to_owned()
            } else {
                let resolved = resolve_name(folder);
                let trimmed = resolved.trim();
                if trimmed.is_empty() {
                    artifact.to_owned()
                } else {
                    trimmed.to_owned()
                }
            };
            let id = format!("{namespace}:{item}:{artifact}");
            Ok(Game::new(
                Source::Epic,
                id.clone(),
                name,
                folder,
                Some(Launch::Uri {
                    uri: format!(
                        "com.epicgames.launcher://apps/{}?action=launch&silent=true",
                        uri_part(&id)
                    ),
                }),
            ))
        })();
        match parsed {
            Ok(game) => games.push(game),
            Err(error) => errors.push(format!("line {line_no}: {error:#}")),
        }
    }
    Ok((games, errors))
}

#[derive(Deserialize)]
struct EaInstaller {
    #[serde(rename = "contentIDs")]
    content_ids: EaContentIds,
}
#[derive(Deserialize)]
struct EaContentIds {
    #[serde(rename = "contentID")]
    ids: Vec<String>,
}
pub fn ea(xml: &str, folder: &Path, name: &str) -> Result<Game> {
    let record: EaInstaller = quick_xml::de::from_str(xml)?;
    ensure!(
        !record.content_ids.ids.is_empty(),
        "The EA game has no content IDs."
    );
    let ids: Vec<_> = record
        .content_ids
        .ids
        .iter()
        .map(|id| identifier(id.trim()))
        .collect::<Result<_>>()?;
    let id = ids[0].to_owned();
    let offers = ids.into_iter().map(uri_part).collect::<Vec<_>>().join(",");
    Ok(Game::new(
        Source::Ea,
        id,
        name.into(),
        folder,
        Some(Launch::Uri {
            uri: format!("origin2://game/launch?offerIds={offers}"),
        }),
    ))
}
/// How the EA app starts an EA game by its first content id through its own `link2ea` scheme,
/// on a PC where Origin's `origin2` scheme, which [`ea`] uses, is not registered.
pub fn ea_link2ea(content_id: &str) -> Launch {
    Launch::Uri {
        uri: format!(
            "link2ea://launchgame/{}?platform=PCWIN",
            uri_part(content_id)
        ),
    }
}
/// Standard base64, as the Epic launcher writes its catalog cache. Line breaks are skipped.
pub(super) fn base64(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for &byte in text {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}
/// An https address on Epic's own image servers (`cdn1.epicgames.com`), the only covers the
/// host downloads for Epic games.
fn epic_image(url: &str) -> bool {
    url.strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())
        .is_some_and(|host| {
            let host = host.to_ascii_lowercase();
            host.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
                && host.ends_with(".epicgames.com")
        })
        && !url.contains(|c: char| c.is_whitespace() || matches!(c, '"' | '\\' | '<' | '>'))
}
fn opt_string<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Option<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("optional string")
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
            Ok(Some(v.to_owned()))
        }
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_none<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_seq<A: SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(None)
        }
    }
    d.deserialize_any(V)
}

struct MaybeObject<T>(Option<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for MaybeObject<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = MaybeObject<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("optional object")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(Some)
                    .map(MaybeObject)
            }
            fn visit_bool<E: serde::de::Error>(
                self,
                _: bool,
            ) -> std::result::Result<Self::Value, E> {
                Ok(MaybeObject(None))
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
                Ok(MaybeObject(None))
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
                Ok(MaybeObject(None))
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
                Ok(MaybeObject(None))
            }
            fn visit_str<E: serde::de::Error>(
                self,
                _: &str,
            ) -> std::result::Result<Self::Value, E> {
                Ok(MaybeObject(None))
            }
            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(MaybeObject(None))
            }
            fn visit_none<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(MaybeObject(None))
            }
            fn visit_some<D2: serde::Deserializer<'de>>(
                self,
                d: D2,
            ) -> std::result::Result<Self::Value, D2::Error> {
                Deserialize::deserialize(d)
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(MaybeObject(None))
            }
        }
        d.deserialize_any(V(std::marker::PhantomData))
    }
}

fn opt_images<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<CatalogImage>, D::Error> {
    use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Vec<CatalogImage>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("optional list of catalog images")
        }
        fn visit_seq<A: SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut images = Vec::new();
            while let Some(MaybeObject(image)) = seq.next_element::<MaybeObject<CatalogImage>>()? {
                if let Some(image) = image {
                    images.push(image);
                }
            }
            Ok(images)
        }
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_str<E: serde::de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_none<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_some<D2: serde::Deserializer<'de>>(
            self,
            d: D2,
        ) -> std::result::Result<Self::Value, D2::Error> {
            d.deserialize_any(self)
        }
        fn visit_map<A: MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(Vec::new())
        }
    }
    d.deserialize_any(V)
}

#[derive(Deserialize)]
struct CatalogImage {
    #[serde(rename = "type", default, deserialize_with = "opt_string")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "opt_string")]
    url: Option<String>,
}

#[derive(Deserialize)]
struct CatalogItem {
    #[serde(default, deserialize_with = "opt_string")]
    namespace: Option<String>,
    #[serde(default, deserialize_with = "opt_string")]
    id: Option<String>,
    #[serde(rename = "keyImages", default, deserialize_with = "opt_images")]
    key_images: Vec<CatalogImage>,
}

/// Epic's portrait box art for the items in the launcher's catalog cache
/// (`Data\Catalog\catcache.bin`, base64 of a JSON list of catalog items), by
/// `namespace:item`, how an [`epic`] game's id begins. The tall box art the launcher shows
/// (`DieselGameBoxTall`) is taken, else the store's tall offer image.
pub fn epic_covers(bytes: &[u8]) -> Result<HashMap<String, String>> {
    let json = base64(bytes).context("The Epic catalog cache is not base64.")?;
    let items: Vec<MaybeObject<CatalogItem>> = serde_json::from_slice(&json)
        .context("The Epic catalog cache is not a list of catalog items.")?;
    let mut covers = HashMap::new();
    for item in items.iter().filter_map(|entry| entry.0.as_ref()) {
        let (Some(namespace), Some(id)) = (item.namespace.as_deref(), item.id.as_deref()) else {
            continue;
        };
        let url = ["DieselGameBoxTall", "OfferImageTall"]
            .iter()
            .find_map(|kind| {
                item.key_images
                    .iter()
                    .filter(|image| image.kind.as_deref() == Some(*kind))
                    .find_map(|image| image.url.as_deref().filter(|url| epic_image(url)))
            });
        if let Some(url) = url {
            covers.insert(format!("{namespace}:{id}"), url.to_owned());
        }
    }
    Ok(covers)
}
/// The [`epic_covers`] key of an Epic game id (`namespace:item:app`).
pub fn epic_cover_key(id: &str) -> Option<String> {
    let mut parts = id.splitn(3, ':');
    let (namespace, item) = (parts.next()?, parts.next()?);
    parts.next()?;
    Some(format!("{namespace}:{item}"))
}

pub fn ubisoft(id: &str, folder: &Path, name: &str) -> Result<Game> {
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
        "Invalid Ubisoft game ID."
    );
    Ok(Game::new(
        Source::Ubisoft,
        id.into(),
        name.into(),
        folder,
        Some(Launch::Uri {
            uri: format!("uplay://launch/{id}"),
        }),
    ))
}
/// Trims trailing path separators from non-root GOG install folders so `/path="..."` never
/// ends with a backslash that escapes the closing quote on Windows command lines.
fn gog_path_arg(folder: &Path) -> String {
    let text = folder.to_string_lossy();
    let trimmed = text.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() || trimmed.ends_with(':') {
        text.into_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn gog(bytes: &[u8], folder: &Path, galaxy: Option<&Path>) -> Result<Option<Game>> {
    let record: Value = serde_json::from_slice(bytes)?;
    let id = record["gameId"]
        .as_str()
        .context("The GOG record has no game ID.")?;
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
        "Invalid GOG game ID."
    );
    if record["rootGameId"]
        .as_str()
        .is_some_and(|root| !root.is_empty() && root != id)
    {
        return Ok(None);
    }
    let name = record["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("The GOG game has no name.")?;
    let actions = record["playTasks"]
        .as_array()
        .or_else(|| record["gameActions"].as_array())
        .context("The GOG game has no play actions.")?;
    let action = actions
        .iter()
        .find(|action| {
            action["isPrimary"] == true
                && action["type"].as_str().is_none_or(|kind| {
                    kind.eq_ignore_ascii_case("file") || kind.eq_ignore_ascii_case("FileTask")
                })
        })
        .context("The GOG game has no primary play action.")?;
    let executable = relative_file(folder, action["path"].as_str().unwrap_or(""))?;
    let launch = if let Some(galaxy) = galaxy {
        Launch::Program {
            program: galaxy.to_string_lossy().into_owned(),
            arguments: format!(
                "/launchViaAutostart /gameId={id} /command=runGame /path=\"{}\"",
                gog_path_arg(folder)
            ),
        }
    } else {
        Launch::Program {
            program: executable.to_string_lossy().into_owned(),
            arguments: action["arguments"].as_str().unwrap_or("").to_owned(),
        }
    };
    let mut game = Game::new(Source::Gog, id.into(), name.into(), folder, Some(launch));
    if galaxy.is_none()
        && let Some(working) = action["workingDir"]
            .as_str()
            .filter(|value| !value.is_empty())
    {
        game.working_dir = relative_file(folder, working)?;
    }
    Ok(Some(game))
}

/// A GOG game from the values of its `SOFTWARE\GOG.com\Games\<id>` registry key, for an
/// install with no `goggame-<id>.info` (older offline installers write only the registry).
/// Its own program starts it: Galaxy runs a game from the play tasks in that file, which
/// such an install lacks. DLC (`dependsOn`) is not a game of its own.
pub fn gog_registry(values: &BTreeMap<String, String>) -> Result<Option<Game>> {
    let get = |key: &str| {
        values
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map_or("", |(_, value)| value.trim())
    };
    let id = get("gameID");
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
        "Invalid GOG game ID."
    );
    if !get("dependsOn").is_empty() {
        return Ok(None);
    }
    let name = get("gameName");
    ensure!(!name.is_empty(), "The GOG game {id} has no name.");
    let folder = get("path");
    ensure!(
        !folder.is_empty(),
        "The GOG game {name} has no installation folder."
    );
    let program = get("exe");
    ensure!(
        within(program, folder) && !same_folder(program, folder),
        "The GOG game {name} has no program in its installation folder."
    );
    let launch = Launch::Program {
        program: program.into(),
        arguments: get("launchParam").into(),
    };
    let mut game = Game::new(
        Source::Gog,
        id.into(),
        name.into(),
        Path::new(folder),
        Some(launch),
    );
    let working = get("workingDir");
    if within(working, &game.install_dir) {
        game.working_dir = working.into();
    }
    Ok(Some(game))
}

#[cfg(test)]
mod gog_path_tests {
    use super::*;

    #[test]
    fn gog_galaxy_launch_trims_trailing_backslash_on_non_root_install_folder() {
        let info = br#"{
            "gameId": "1207658924",
            "name": "The Witcher 3",
            "playTasks": [{ "isPrimary": true, "type": "FileTask", "path": "bin\\x64\\witcher3.exe" }]
        }"#;
        let galaxy = Path::new(r"C:\Program Files (x86)\GOG Galaxy\GalaxyClient.exe");
        let game = gog(info, Path::new(r"C:\GOG Games\Witcher 3\"), Some(galaxy))
            .unwrap()
            .unwrap();
        let Some(Launch::Program { arguments, .. }) = game.launch else {
            panic!("expected Galaxy program launch");
        };
        assert_eq!(
            arguments,
            r#"/launchViaAutostart /gameId=1207658924 /command=runGame /path="C:\GOG Games\Witcher 3""#
        );
        // Root drive paths keep their separator.
        assert_eq!(gog_path_arg(Path::new(r"C:\")), r"C:\");
    }

    #[test]
    fn epic_v2_collects_per_line_and_per_record_errors_without_dropping_valid_games() {
        let jsonl = [
            r#"{"version": 1, "writtenAt": "2026-11-14T16:25:27Z", "entries": 0}"#,
            "{broken json",
            "123",
            r#"{"installationId":"BAD-EXE","complete":true,"dir":"D:\\Games\\BadExe","platform":"Windows","namespace":"ns-b","itemId":"it-b","artifactId":"BadExe","launchExecutable":"..\\evil.exe"}"#,
            r#"{"installationId":"BAD-ID","complete":true,"dir":"D:\\Games\\BadId","platform":"Windows","namespace":"ns-c","itemId":"it-c","artifactId":"bad&id","launchExecutable":"Game.exe"}"#,
            r#"{"installationId":"NO-DIR","complete":true,"dir":"","platform":"Windows","namespace":"ns-d","itemId":"it-d","artifactId":"NoDir","launchExecutable":"Game.exe"}"#,
            r#"{"installationId":"GOOD","complete":true,"dir":"D:\\Games\\GoodGame","platform":"Windows","namespace":"ns-ok","itemId":"it-ok","artifactId":"GoodArt","displayName":"Good Game","launchExecutable":"Bin/Good.exe"}"#,
        ]
        .join("\n");

        let (games, errors) = epic_v2(jsonl.as_bytes(), |_| "Fallback".into()).unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].id, "ns-ok:it-ok:GoodArt");
        assert_eq!(games[0].name, "Good Game");
        assert_eq!(errors.len(), 5, "{errors:?}");
        assert!(errors[0].contains("line 2"), "{errors:?}");
        assert!(errors[1].contains("line 3"), "{errors:?}");
        assert!(errors[2].contains("line 4"), "{errors:?}");
        assert!(errors[3].contains("line 5"), "{errors:?}");
        assert!(errors[4].contains("line 6"), "{errors:?}");
    }
}
