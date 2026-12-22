//! Existing CRC32 application identities, artwork versions and cached aliases.
use crate::state::App;
use anyhow::{Context, Result, bail};
use butterpollo_crypto::crypto;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::SystemTime,
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct CoverStamp {
    len: u64,
    modified: Option<SystemTime>,
}

fn cover_hash(path: &Path) -> Option<String> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (CoverStamp, String)>>> = OnceLock::new();
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
        return None;
    }
    let stamp = CoverStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
    };
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some((cached_stamp, cached_hash)) = cache.lock().unwrap().get(path)
        && *cached_stamp == stamp
    {
        return Some(cached_hash.clone());
    }
    let bytes = std::fs::read(path).ok()?;
    let digest = hex::encode(crypto::hash(&bytes));
    let mut guard = cache.lock().unwrap();
    if guard.len() >= 4096 {
        guard.clear();
    }
    guard.insert(path.to_path_buf(), (stamp, digest.clone()));
    Some(digest)
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct AliasState {
    #[serde(default)]
    current_id: String,
    #[serde(default)]
    cover_fingerprint: String,
    #[serde(default, deserialize_with = "aliases")]
    aliases: BTreeSet<String>,
}
fn aliases<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<BTreeSet<String>, D::Error> {
    match Value::deserialize(d)? {
        Value::String(s) if s.is_empty() => Ok(BTreeSet::new()),
        Value::Array(a) => a
            .into_iter()
            .map(|v| {
                v.as_str()
                    .map(|s| s.trim().to_owned())
                    .ok_or_else(|| serde::de::Error::custom("invalid app alias"))
            })
            .collect(),
        _ => Err(serde::de::Error::custom("invalid app aliases")),
    }
}
fn crc(s: &str) -> String {
    (crc32fast::hash(s.as_bytes()) as i32)
        .unsigned_abs()
        .to_string()
}
/// Artwork accepted by Moonlight, bounded before it is read for hashing. A network or device path
/// is never opened ([`crate::network_path`]); [`network_covers`] names the apps that have one.
fn image(path: &Path) -> Option<&'static str> {
    use std::io::Read;
    if crate::network_path::refused(&path.to_string_lossy()).is_some() {
        return None;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return None;
    };
    let mut header = [0; 8];
    if !(file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 16 * 1024 * 1024)
        && file.read_exact(&mut header).is_ok())
    {
        return None;
    }
    if &header == b"\x89PNG\r\n\x1a\n" {
        Some("png")
    } else if header.starts_with(b"\xff\xd8\xff") {
        Some("jpeg")
    } else {
        None
    }
}
/// The icon a Playnite sync saved for `app` (`playnite-icon-path`), served
/// as `/api/apps/{uuid}/icon`. Only a PNG.
pub fn icon(app: &App) -> Option<PathBuf> {
    let path = app
        .extra
        .get("playnite-icon-path")
        .and_then(Value::as_str)?
        .trim();
    (!path.is_empty() && image(Path::new(path)) == Some("png")).then(|| PathBuf::from(path))
}
/// The apps whose cover (`image-path`) or synced icon (`playnite-icon-path`) is a network or device
/// path, which [`artwork`] and [`icon`] no longer open: they get the default cover instead, and the
/// host says so ([`crate::network_path`]).
pub fn network_covers(apps: &[App]) -> Vec<String> {
    apps.iter()
        .filter(|app| {
            ["image-path", "playnite-icon-path"].iter().any(|field| {
                app.extra
                    .get(*field)
                    .and_then(Value::as_str)
                    .is_some_and(|path| crate::network_path::refused(path).is_some())
            })
        })
        .map(|app| app.name.clone())
        .collect()
}
/// Wide hero/banner artwork for `app` (`hero-path`, `steam-hero-path`, or `steam-header-path`).
/// Returns `None` when the app has no valid local wide artwork (rejecting network/device paths).
pub fn hero_artwork(app: &App, assets: &Path) -> Option<PathBuf> {
    for key in ["hero-path", "steam-hero-path", "steam-header-path"] {
        let raw = app
            .extra
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if raw.is_empty() {
            continue;
        }
        let lower = raw.to_ascii_lowercase();
        if ![".png", ".jpg", ".jpeg"]
            .iter()
            .any(|ext| lower.ends_with(ext))
        {
            continue;
        }
        let candidate = assets.join(raw);
        if self::image(&candidate).is_some() {
            return Some(candidate);
        }
        let direct = Path::new(raw);
        if self::image(direct).is_some() {
            return Some(direct.to_path_buf());
        }
    }
    None
}

pub fn artwork(app: &App, assets: &Path) -> PathBuf {
    let image = app
        .extra
        .get("image-path")
        .and_then(Value::as_str)
        .unwrap_or("");
    let fallback = assets.join("box.png");
    if ![".png", ".jpg", ".jpeg"]
        .iter()
        .any(|extension| image.to_ascii_lowercase().ends_with(extension))
    {
        return fallback;
    }
    let valid = |path: &Path| self::image(path).is_some();
    let candidate = assets.join(image);
    if valid(&candidate) {
        candidate
    } else if image == "./assets/steam.png" {
        assets.join("steam.png")
    } else if valid(Path::new(image)) {
        PathBuf::from(image)
    } else {
        fallback
    }
}
pub fn assign(apps: &mut [App], document: &mut Value, assets: &Path) -> Result<()> {
    if !document.is_object() {
        bail!("app alias state must be an object");
    }
    if document.get("root").is_none() {
        document["root"] = json!({});
    }
    if !document["root"].is_object() {
        bail!("app alias root must be an object");
    }
    let v = document["root"]
        .get("app_id_aliases")
        .cloned()
        .unwrap_or(json!({}));
    let mut persisted: BTreeMap<String, AliasState> = if v == json!("") {
        BTreeMap::new()
    } else {
        serde_json::from_value(v).context("invalid app ID aliases")?
    };
    let mut occupied = BTreeSet::new();
    let mut active = BTreeSet::new();
    for (index, app) in apps.iter_mut().enumerate() {
        app.aliases.clear();
        let uuid = app.extra.get("uuid").and_then(Value::as_str).unwrap_or("");
        let path = artwork(app, assets);
        let hash = if path == assets.join("box.png") {
            None
        } else {
            cover_hash(&path)
        };
        let legacy = if uuid.is_empty() {
            format!("{}{}", app.name, hash.clone().unwrap_or_default())
        } else {
            uuid.to_owned()
        };
        let plain = crc(&legacy);
        let indexed = crc(&format!("{legacy}{index}"));
        if uuid.is_empty() {
            app.computed_id = Some(
                if occupied.contains(&plain) {
                    indexed
                } else {
                    plain
                }
                .parse()?,
            );
        } else {
            active.insert(uuid.to_owned());
            let fingerprint = hash
                .map(|h| format!("sha256:{h}"))
                .unwrap_or_else(|| "default".into());
            let state = persisted
                .entry(uuid.to_owned())
                .or_insert_with(|| AliasState {
                    current_id: plain.clone(),
                    cover_fingerprint: fingerprint.clone(),
                    aliases: BTreeSet::new(),
                });
            if state.current_id.is_empty() {
                state.current_id = plain.clone();
            }
            if state.cover_fingerprint.is_empty() {
                state.cover_fingerprint = fingerprint.clone();
            }
            let versioned = crc(&format!("{uuid}\n{fingerprint}"));
            let versioned_index = crc(&format!("{uuid}\n{fingerprint}{index}"));
            if state.cover_fingerprint != fingerprint || state.current_id == plain {
                let previous = state.current_id.clone();
                state.current_id = if occupied.contains(&versioned) {
                    versioned_index.clone()
                } else {
                    versioned
                };
                state.cover_fingerprint = fingerprint;
                state.aliases.insert(previous);
                state.aliases.insert(plain.clone());
            }
            if occupied.contains(&state.current_id) {
                state.aliases.insert(state.current_id.clone());
                state.current_id = if occupied.contains(&versioned_index) {
                    indexed
                } else {
                    versioned_index
                };
            }
            app.computed_id = Some(state.current_id.parse()?);
            app.aliases = state
                .aliases
                .iter()
                .map(|s| s.parse())
                .collect::<std::result::Result<Vec<_>, _>>()?;
        }
        if !occupied.insert(app.id().to_string()) {
            bail!("duplicate application identity");
        }
    }
    persisted.retain(|uuid, _| active.contains(uuid));
    let mut counts = BTreeMap::new();
    for app in apps.iter() {
        for alias in &app.aliases {
            *counts.entry(*alias).or_insert(0usize) += 1;
        }
    }
    for app in apps {
        app.aliases
            .retain(|id| !occupied.contains(&id.to_string()) && counts[id] == 1);
        if let Some(uuid) = app.extra.get("uuid").and_then(Value::as_str)
            && let Some(state) = persisted.get_mut(uuid)
        {
            state.aliases = app.aliases.iter().map(u32::to_string).collect();
        }
    }
    document["root"]["app_id_aliases"] = serde_json::to_value(persisted)?;
    Ok(())
}

/// Previous reorder semantics: ignore unknown/duplicate IDs, then append every
/// application omitted by the caller in its existing relative order.
pub fn reorder(apps: &[App], order: &[Value]) -> Vec<App> {
    let mut by_uuid: std::collections::HashMap<&str, Vec<usize>> =
        std::collections::HashMap::with_capacity(apps.len());
    for (index, app) in apps.iter().enumerate().rev() {
        if let Some(id) = app.extra.get("uuid").and_then(Value::as_str) {
            by_uuid.entry(id).or_default().push(index);
        }
    }
    let mut moved = vec![false; apps.len()];
    let mut next = Vec::with_capacity(apps.len());
    for id in order.iter().filter_map(Value::as_str) {
        if let Some(indices) = by_uuid.get_mut(id)
            && let Some(index) = indices.pop()
        {
            moved[index] = true;
            next.push(apps[index].clone());
        }
    }
    for (index, app) in apps.iter().enumerate() {
        if !moved[index] {
            next.push(app.clone());
        }
    }
    next
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reorder_ignores_invalid_ids_and_preserves_omitted_apps_and_unknown_fields() {
        let apps: Vec<App> = ["a", "b", "c", "d"]
            .iter()
            .map(|uuid| {
                serde_json::from_value(json!({"name":uuid,"uuid":uuid,"custom":{"nested":true}}))
                    .unwrap()
            })
            .collect();
        let ordered = reorder(
            &apps,
            &[
                json!("c"),
                json!(17),
                json!(null),
                json!("c"),
                json!("missing"),
                json!("a"),
            ],
        );
        assert_eq!(
            ordered
                .iter()
                .map(|a| a.extra["uuid"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["c", "a", "b", "d"]
        );
        assert!(ordered.iter().all(|a| a.extra["custom"]["nested"] == true));
    }
    #[test]
    fn renaming_preserves_uuid_and_old_ids_resolve_after_cover_changes() {
        let d = tempfile::tempdir().unwrap();
        let mut a = App::desktop();
        a.extra
            .insert("uuid".into(), json!("f773d31b-43da-470c-80d5-02e777a6d993"));
        let mut apps = vec![a];
        let mut doc = json!({"root":{"other":123}});
        assign(&mut apps, &mut doc, d.path()).unwrap();
        let old = apps[0].id();
        assert!(
            apps[0]
                .aliases
                .contains(&crc("f773d31b-43da-470c-80d5-02e777a6d993").parse().unwrap())
        );
        apps[0].name = "Renamed".into();
        assign(&mut apps, &mut doc, d.path()).unwrap();
        assert_eq!(old, apps[0].id());
        std::fs::write(d.path().join("cover.png"), b"\x89PNG\r\n\x1a\nnew-cover").unwrap();
        apps[0]
            .extra
            .insert("image-path".into(), json!("cover.png"));
        assign(&mut apps, &mut doc, d.path()).unwrap();
        assert_ne!(old, apps[0].id());
        assert!(apps[0].aliases.contains(&old));
        assert_eq!(doc["root"]["other"], 123);
    }
    #[test]
    fn the_icon_is_the_synced_png_and_nothing_else() {
        let d = tempfile::tempdir().unwrap();
        let mut app = App::desktop();
        assert_eq!(icon(&app), None);
        let png = d.path().join("playnite_icon_game.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\nicon").unwrap();
        let text = d.path().join("secrets.txt");
        std::fs::write(&text, b"not an image").unwrap();
        for (path, expected) in [
            (png.clone(), Some(png.clone())),
            (text, None),
            (d.path().join("missing.png"), None),
            (d.path().to_path_buf(), None),
        ] {
            app.extra.insert(
                "playnite-icon-path".into(),
                json!(format!(" {} ", path.display())),
            );
            assert_eq!(icon(&app), expected);
        }
    }

    #[test]
    fn a_cover_on_a_network_or_device_path_is_never_opened_and_is_named() {
        let d = tempfile::tempdir().unwrap();
        let png = d.path().join("cover.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\ncover").unwrap();
        let mut local = App::desktop();
        local.name = "Local".into();
        local
            .extra
            .insert("image-path".into(), json!(png.display().to_string()));
        assert_eq!(artwork(&local, d.path()), png);
        let mut share = App::desktop();
        share.name = "Share".into();
        share
            .extra
            .insert("image-path".into(), json!(r"\\192.0.2.1\covers\game.png"));
        assert_eq!(artwork(&share, d.path()), d.path().join("box.png"));
        // The same local file through a device path: opened before the guard, refused now.
        let mut device = App::desktop();
        device.name = "Device".into();
        device.extra.insert(
            "playnite-icon-path".into(),
            json!(format!(r"\\?\{}", png.display())),
        );
        assert_eq!(icon(&device), None);
        assert_eq!(
            network_covers(&[local, share, device]),
            ["Share".to_owned(), "Device".to_owned()]
        );
    }

    #[test]
    fn jpeg_covers_are_served_and_change_the_client_art_version() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("cover.jpg");
        std::fs::write(&path, b"\xff\xd8\xfffirst-cover").unwrap();
        let mut app = App::desktop();
        app.extra.insert("uuid".into(), json!("jpeg-game"));
        app.extra.insert("image-path".into(), json!("cover.jpg"));
        assert_eq!(artwork(&app, d.path()), path);
        let mut apps = vec![app];
        let mut aliases = json!({});
        assign(&mut apps, &mut aliases, d.path()).unwrap();
        let previous = apps[0].id();
        std::fs::write(&path, b"\xff\xd8\xffsecond-cover").unwrap();
        assign(&mut apps, &mut aliases, d.path()).unwrap();
        assert_ne!(apps[0].id(), previous);
        assert!(apps[0].aliases.contains(&previous));
        std::fs::write(&path, b"not an image").unwrap();
        assert_eq!(artwork(&apps[0], d.path()), d.path().join("box.png"));
    }

    #[test]
    fn hero_artwork_prefers_hero_over_header_and_rejects_network_paths() {
        let d = tempfile::tempdir().unwrap();
        let hero = d.path().join("library_hero.jpg");
        let header = d.path().join("header.jpg");
        std::fs::write(&hero, b"\xff\xd8\xffhero-art").unwrap();
        std::fs::write(&header, b"\xff\xd8\xffheader-art").unwrap();

        let mut app = App::desktop();
        assert_eq!(hero_artwork(&app, d.path()), None);

        app.extra.insert(
            "steam-header-path".into(),
            json!(header.display().to_string()),
        );
        assert_eq!(hero_artwork(&app, d.path()), Some(header.clone()));

        app.extra
            .insert("steam-hero-path".into(), json!(hero.display().to_string()));
        assert_eq!(hero_artwork(&app, d.path()), Some(hero.clone()));

        let mut unc = App::desktop();
        unc.extra.insert(
            "steam-hero-path".into(),
            json!(r"\\192.0.2.1\share\hero.jpg"),
        );
        assert_eq!(hero_artwork(&unc, d.path()), None);
    }
}
