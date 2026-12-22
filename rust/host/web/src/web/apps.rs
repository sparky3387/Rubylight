//! Application library, artwork, and launcher API handlers.

use super::{cover_id, error};
use axum::{
    Json,
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::Engine;
use butterpollo_session::{state, state::App};
use butterpollo_stream::{library::legacy_cleanup, state::Shared};
use serde_json::{Value, json};
use std::collections::HashSet;

pub(super) fn handle(h: &Shared, method: &str, path: &str, data: &Value) -> anyhow::Result<Value> {
    // A library another program changed on disk is what the console lists and changes.
    h.reload_apps();
    let text = |k: &str| data.get(k).and_then(Value::as_str).unwrap_or("");
    Ok(match (method, path) {
        ("GET", "/api/apps") => {
            let mut d = h.app_document.read().unwrap().clone();
            if let Some(fields) = d.as_object_mut() {
                fields.remove(legacy_cleanup::PENDING);
            }
            d["apps"] = apps_with_install_state(h)?;
            d["status"] = json!(true);
            d
        }
        ("POST", "/api/apps") => {
            let mut app: App = serde_json::from_value(data.clone())?;
            if app.name.trim().is_empty() {
                anyhow::bail!("application name required");
            }
            // An editor or a script that still writes an earlier name saves
            // the current one, as the library has it once loaded.
            let mut settings: serde_json::Map<String, Value> =
                std::mem::take(&mut app.extra).into_iter().collect();
            butterpollo_config::config::migrate_app(&mut settings);
            app.extra = settings.into_iter().collect();
            if let Some(overrides) = app.extra.get("config-overrides") {
                butterpollo_session::device_overrides::check_config_overrides(overrides, false)?;
            }
            // A Radeon profile the host cannot read is an error here, not a game that starts
            // without it.
            butterpollo_media_policy::radeon_profile::check(&app.extra)?;
            butterpollo_input_policy::menu_commands::check_app(
                app.extra
                    .get(butterpollo_input_policy::menu_commands::APP_KEY),
            )
            .map_err(anyhow::Error::msg)?;
            butterpollo_session::device_overrides::check(&app.extra)?;
            butterpollo_stream::game_files::check(&app)?;
            butterpollo_session::game_settings::paths(&app.extra)?;
            butterpollo_session::game_settings::registry_keys(&app.extra)?;
            validate_cover_style(&mut app.extra)?;
            if !app.extra.contains_key("uuid") {
                app.extra
                    .insert("uuid".into(), json!(uuid::Uuid::new_v4().to_string()));
            }
            let uuid = app.extra["uuid"].clone();
            let mut apps = h.apps.write().unwrap();
            let mut next = apps.clone();
            // Only a sync stamps an app. A synced app saved here becomes the user's, so no sync
            // renames or removes it again.
            app.extra.remove(butterpollo_session::library::SYNCED_BY);
            app.extra.remove(butterpollo_session::native::NOT_INSTALLED);
            app.extra.remove(LAST_PLAYED);
            if let Some(sync) = next
                .iter()
                .find(|a| a.extra.get("uuid") == Some(&uuid))
                .and_then(|a| {
                    a.extra
                        .get(butterpollo_session::library::SYNCED_BY)?
                        .as_str()
                })
            {
                let mut value = serde_json::to_value(&app)?;
                butterpollo_session::library::hand_over(&mut value, sync);
                app = serde_json::from_value(value)?;
            }
            if let Some(i) = next.iter().position(|a| a.extra.get("uuid") == Some(&uuid)) {
                // Pending removal records are host-owned. Never accept them from an editor.
                for (key, _) in legacy_cleanup::RECORDS {
                    if let Some(record) = next[i].extra.get(key) {
                        app.extra.insert(key.into(), record.clone());
                    }
                }
                next[i] = app;
            } else {
                next.push(app);
            }
            h.assign_apps(&mut next)?;
            let mut doc = h.app_document.read().unwrap().clone();
            doc["apps"] = serde_json::to_value(&next)?;
            h.save_apps(&doc)?;
            *apps = next;
            *h.app_document.write().unwrap() = doc;
            h.config_version
                .fetch_add(1, std::sync::atomic::Ordering::Release);
            json!({"status":true,"uuid":uuid})
        }
        ("POST", "/api/apps/delete") => {
            // One app by `uuid`, or the console's selection by `uuids`, in one save.
            let ids: Vec<&str> = match data.get("uuids") {
                Some(list) => list
                    .as_array()
                    .ok_or_else(|| anyhow::anyhow!("uuids must be an array"))?
                    .iter()
                    .map(|id| {
                        id.as_str()
                            .ok_or_else(|| anyhow::anyhow!("uuids must be strings"))
                    })
                    .collect::<anyhow::Result<_>>()?,
                None => vec![text("uuid")],
            };
            let deleted = delete_apps(h, &ids)?;
            json!({"status":true,"deleted":deleted,"kept":[]})
        }
        ("POST", "/api/apps/reorder") => {
            let order = data["order"]
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("order must be an array"))?;
            let mut apps = h.apps.write().unwrap();
            let next = butterpollo_session::catalog::reorder(&apps, order);
            let mut document = h.app_document.read().unwrap().clone();
            document["apps"] = serde_json::to_value(&next)?;
            h.save_apps(&document)?;
            *apps = next;
            *h.app_document.write().unwrap() = document;
            json!({"status":true})
        }
        ("POST", "/api/apps/close") => {
            let _transition = h.launch_transition.lock().unwrap();
            // While the stream a move waited for still runs: see `Host::stop_app`.
            h.settle_move();
            let canceled = h.sessions.lock().unwrap().stop_host_streams();
            drop(canceled);
            h.stop_app(butterpollo_stream::state::AppStop::WebUi);
            json!({"status":true})
        }
        ("POST", "/api/apps/launch") => {
            let _transition = h.launch_transition.lock().unwrap();
            if butterpollo_stream::updater::installing(h) {
                anyhow::bail!("Rubylight is installing an update");
            }
            let uuid = text("uuid");
            let app = h
                .apps
                .read()
                .unwrap()
                .iter()
                .find(|a| a.extra.get("uuid").and_then(Value::as_str) == Some(uuid))
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("application not found"))?;
            // A game an earlier host run left running with its settings files swapped in is the
            // running app: the console shows it and closes it, instead of starting a second copy
            // beside it (issue #187).
            butterpollo_stream::game_settings::adopt(h);
            if h.current_app.lock().unwrap().is_some() {
                anyhow::bail!("application already running");
            }
            // A console launch belongs to the host, not to a device: named here,
            // a service stop cancels its running prep command and the undo
            // commands of those that finished still run.
            let _started = h.launch_started("console");
            // Started without the lock every serverinfo request takes: its
            // prep commands can run for minutes. launch_transition keeps
            // another app from being installed meanwhile.
            let running = butterpollo_stream::process::launch(h, &app, &Default::default())?;
            // Stopped while it prepared: the game is closed again and its undo
            // commands run, and it never becomes the running app.
            if h.launch_stopped() || h.stop.load(std::sync::atomic::Ordering::Acquire) {
                drop(running);
                anyhow::bail!("the launch was stopped");
            }
            let mut current = h.current_app.lock().unwrap();
            if current.is_some() {
                drop(current);
                drop(running);
                anyhow::bail!("application already running");
            }
            let started = running.started_event();
            *current = Some(running);
            drop(current);
            // The maintenance loop follows a running app every tick.
            h.wake_maintenance();
            h.app_started_webhook(started);
            json!({"status":true})
        }
        ("DELETE", p) if p.starts_with("/api/apps/") => {
            delete_apps(h, &[&p[10..]])?;
            json!({"status":true})
        }
        _ => return Err(anyhow::anyhow!("unknown API endpoint")),
    })
}

static COVER_CLIENT: std::sync::LazyLock<Result<reqwest::Client, String>> =
    std::sync::LazyLock::new(|| {
        reqwest::Client::builder()
            .https_only(true)
            .timeout(std::time::Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())
    });

pub(super) async fn upload_cover(h: &Shared, data: &Value) -> Response {
    let text = |k: &str| data.get(k).and_then(Value::as_str).unwrap_or("");
    let result = async {
        let key = text("key");
        if key.is_empty()
            || key.len() > 128
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            anyhow::bail!("invalid cover key");
        }
        if let Some(data) = data.get("data").and_then(Value::as_str) {
            // The request body limit bounds the size.
            let encoded = data.to_owned();
            let path = h.directory.join("covers").join(format!("{key}.png"));
            let written = path.clone();
            tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                let bytes = base64::engine::general_purpose::STANDARD.decode(&encoded)?;
                if bytes.len() < 24 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                    anyhow::bail!("cover must be PNG");
                }
                state::atomic_write(&written, &bytes)
            })
            .await
            .map_err(anyhow::Error::from)??;
            return Ok(json!({"status":true,"path":path}));
        }
        let url = url::Url::parse(text("url"))?;
        if url.scheme() != "https"
            || url.host_str() != Some("images.igdb.com")
            || !url.path().starts_with("/igdb/image/upload/")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
        {
            anyhow::bail!("cover URL must use the IGDB image service");
        }
        let client = COVER_CLIENT.as_ref().map_err(anyhow::Error::msg)?;
        let mut response = client.get(url).send().await?.error_for_status()?;
        let mut bytes = vec![];
        while let Some(chunk) = response.chunk().await? {
            if bytes.len() + chunk.len() > 16 * 1024 * 1024 {
                anyhow::bail!("cover exceeds the limit");
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.len() < 24 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            anyhow::bail!("cover must be PNG");
        }
        let path = h.directory.join("covers").join(format!("{key}.png"));
        let written = path.clone();
        tokio::task::spawn_blocking(move || state::atomic_write(&written, &bytes))
            .await
            .map_err(anyhow::Error::from)??;
        Ok::<_, anyhow::Error>(json!({"status":true,"path":path}))
    }
    .await;
    match result {
        Ok(value) => Json(value).into_response(),
        Err(err) => error(StatusCode::BAD_REQUEST, &err.to_string()),
    }
}

pub(super) async fn steam(
    h: &Shared,
    method: &Method,
    action: &str,
    uri: &axum::http::Uri,
    data: &Value,
) -> Response {
    // Reading the libraries and converting covers waits on the disk.
    let h = h.clone();
    let appid = |value: Option<&Value>| -> Option<u32> {
        match value? {
            Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
            Value::String(s) => s.trim().parse().ok(),
            _ => None,
        }
    };
    let query: std::collections::HashMap<String, String> =
        url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .into_owned()
            .collect();
    let task = match (method.as_str(), action) {
        ("GET", "status") => {
            tokio::task::spawn_blocking(move || Ok(butterpollo_stream::steam::status(&h))).await
        }
        ("GET", "games") => {
            let id = query.get("appid").and_then(|v| v.parse().ok());
            tokio::task::spawn_blocking(move || butterpollo_stream::steam::games(&h, id)).await
        }
        ("POST", "force_sync") => {
            tokio::task::spawn_blocking(move || {
                butterpollo_stream::steam::sync(&h).map(|outcome| {
                    json!({"status":true,"changed":outcome.changed,"game_count":outcome.games,"importable_game_count":outcome.importable})
                })
            })
            .await
        }
        ("POST", "launch") => {
            let Some(id) = appid(data.get("appid")).or_else(|| appid(data.get("steam_id")))
            else {
                return error(StatusCode::BAD_REQUEST, "appid required");
            };
            tokio::task::spawn_blocking(move || butterpollo_stream::steam::launch(&h, id)).await
        }
        _ => return error(StatusCode::BAD_REQUEST, "unknown API endpoint"),
    };
    match task {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(err)) => error(StatusCode::BAD_REQUEST, &format!("{err:#}")),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

pub(super) async fn playnite(h: &Shared, method: &Method, action: &str, data: &Value) -> Response {
    let text = |k: &str| data.get(k).and_then(Value::as_str).unwrap_or("");
    let h = h.clone();
    let task = match (method.as_str(), action) {
        ("GET", "status") => {
            tokio::task::spawn_blocking(move || Ok(butterpollo_stream::playnite::status(&h))).await
        }
        ("GET", "games") => tokio::task::spawn_blocking(butterpollo_stream::playnite::games).await,
        ("GET", "categories") => tokio::task::spawn_blocking(butterpollo_stream::playnite::categories).await,
        ("POST", "install") => {
            tokio::task::spawn_blocking(move || {
                butterpollo_stream::playnite::install_plugin(&h).map(|folder| {
                    json!({"status":true,"path":folder,
                           "restart_required":butterpollo_win_io::playnite::running().is_some()})
                })
            })
            .await
        }
        ("POST", "uninstall") => {
            tokio::task::spawn_blocking(|| butterpollo_stream::playnite::uninstall_plugin().map(|()| json!({"status":true}))).await
        }
        ("POST", "force_sync") => {
            tokio::task::spawn_blocking(move || {
                butterpollo_stream::playnite::sync(&h)
                    .map(|outcome| json!({"status":true,"changed":outcome.changed,"game_count":outcome.games}))
            })
            .await
        }
        ("POST", "cover") => {
            let (id, key) = (text("playnite_id").to_owned(), text("cover_key").to_owned());
            if id.is_empty() || key.is_empty() {
                return error(StatusCode::BAD_REQUEST, "Playnite game ID and cover key are required");
            }
            tokio::task::spawn_blocking(move || {
                butterpollo_stream::playnite::set_cover(&h, &id, &key)
                    .map(|path| json!({"status":true,"path":path.to_string_lossy().replace('\\', "/")}))
            })
            .await
        }
        ("POST", "launch") => {
            tokio::task::spawn_blocking(|| butterpollo_stream::playnite::restart().map(|()| json!({"status":true}))).await
        }
        _ => return error(StatusCode::BAD_REQUEST, "unknown API endpoint"),
    };
    match task {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(err)) => error(StatusCode::BAD_REQUEST, &format!("{err:#}")),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

pub(super) async fn lossless_scaling(h: &Shared, uri: &axum::http::Uri) -> Response {
    let candidate = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .find(|(key, _)| key == "path")
        .map(|(_, value)| value.into_owned());
    if candidate.as_ref().is_some_and(|path| {
        let path = std::path::Path::new(path.trim().trim_matches('"'));
        !path.as_os_str().is_empty()
            && (!path.has_root()
                || !matches!(path.components().next(), Some(std::path::Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_))))
    }) {
        return error(StatusCode::BAD_REQUEST, "path must be an absolute local drive path");
    }
    let configured = h
        .config
        .read()
        .unwrap()
        .get("lossless_scaling_path", "")
        .to_owned();
    let checked = candidate.unwrap_or_else(|| configured.clone());
    let result = tokio::task::spawn_blocking(move || {
        let resolved = butterpollo_win_io::lossless::program(&checked);
        let status = match (&resolved, checked.trim().is_empty()) {
            (Some(_), _) => "detected",
            (None, true) => "not-configured",
            (None, false) => "path-not-found",
        };
        json!({"status": status, "configured_path": configured, "checked_path": checked,
               "resolved_path": resolved, "using_configured_path": !configured.trim().is_empty()})
    })
    .await;
    match result {
        Ok(value) => Json(value).into_response(),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

pub(super) async fn browse(uri: &axum::http::Uri) -> Response {
    let query: std::collections::HashMap<String, String> =
        url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .into_owned()
            .collect();
    let filter = butterpollo_session::browse::Filter::parse(query.get("type").map(String::as_str));
    let requested = query.get("path").cloned().unwrap_or_default();
    // Listing a folder waits on the disk, or on the network for a share.
    let result = tokio::task::spawn_blocking(move || {
        if butterpollo_session::browse::root(&requested) {
            Ok(butterpollo_session::browse::drives(
                &butterpollo_win_io::files::drives(),
            ))
        } else {
            butterpollo_session::browse::listing(std::path::Path::new(&requested), filter)
        }
    })
    .await;
    match result {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(message)) => error(StatusCode::BAD_REQUEST, &message),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

/// What names this state of an image file to a browser: its size and time.
fn image_tag(metadata: &std::fs::Metadata) -> Option<String> {
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(format!(
        "\"{:x}-{:x}\"",
        metadata.len(),
        modified.as_nanos()
    ))
}
/// Whether the browser's `If-None-Match` names `tag`, so it holds the file as it is.
fn has_image_etag(if_none_match: Option<&str>, tag: &str) -> bool {
    if_none_match.is_some_and(|sent| {
        sent.split(',')
            .any(|one| one.trim().trim_start_matches("W/") == tag)
    })
}

const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Reads an image file once inside a blocking task, honoring `If-None-Match` without reading
/// the body when unchanged.
fn read_image(path: &std::path::Path, most: u64, if_none_match: Option<&str>) -> Option<Response> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > most {
        return None;
    }
    // The signed-in browser alone may keep it, and must ask before showing it again.
    let kept = "private, no-cache";
    let tag = image_tag(&metadata);
    if let Some(tag) = tag.as_deref()
        && has_image_etag(if_none_match, tag)
    {
        return Some(
            (
                StatusCode::NOT_MODIFIED,
                [(header::CACHE_CONTROL, kept), (header::ETAG, tag)],
            )
                .into_response(),
        );
    }
    let mut bytes = Vec::with_capacity(metadata.len().min(most).min(MAX_IMAGE_BYTES) as usize);
    std::io::Read::take(file, most.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > most {
        return None;
    }
    let mime = sniff_image_mime(&bytes)?;
    match tag {
        Some(tag) => Some(
            (
                [
                    (header::CONTENT_TYPE, mime),
                    (header::CACHE_CONTROL, kept),
                    (header::ETAG, tag.as_str()),
                ],
                bytes,
            )
                .into_response(),
        ),
        None => Some(([(header::CONTENT_TYPE, mime)], bytes).into_response()),
    }
}

#[cfg(test)]
async fn image(path: &std::path::Path, most: u64, headers: &HeaderMap) -> Option<Response> {
    let path = path.to_path_buf();
    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    tokio::task::spawn_blocking(move || read_image(&path, most, if_none_match.as_deref()))
        .await
        .ok()
        .flatten()
}

pub(super) async fn icon(h: &Shared, id: &str, headers: &HeaderMap) -> Response {
    let app = h
        .apps
        .read()
        .unwrap()
        .iter()
        .find(|a| a.extra.get("uuid").and_then(Value::as_str) == Some(id))
        .cloned();
    let Some(app) = app else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        let icon = butterpollo_session::catalog::icon(&app)?;
        read_image(&icon, MAX_IMAGE_BYTES, if_none_match.as_deref())
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
}

/// Runs off the web server worker so library updates and disk saves never block HTTP threads.
pub(super) async fn purge_autosync(h: &Shared) -> Response {
    let h = h.clone();
    let purged = tokio::task::spawn_blocking(move || {
        let mut removed = 0;
        butterpollo_stream::steam::update_apps(&h, |apps| {
            removed = butterpollo_session::playnite::purge(apps);
            removed > 0
        })
        .map(|_| removed)
    })
    .await;
    match purged {
        Ok(Ok(removed)) => Json(json!({"status":true,"removed":removed})).into_response(),
        Ok(Err(err)) => error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{err:#}")),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

pub(super) async fn cover(h: &Shared, path: &str, headers: &HeaderMap) -> Response {
    let Some(id) = cover_id(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let app = h
        .apps
        .read()
        .unwrap()
        .iter()
        .find(|a| {
            a.extra.get("uuid").and_then(Value::as_str) == Some(id) || a.id().to_string() == id
        })
        .cloned();
    let Some(app) = app else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let assets = h.assets.parent().unwrap_or(&h.assets).to_path_buf();
    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        let path = butterpollo_session::catalog::artwork(&app, &assets);
        read_image(&path, MAX_IMAGE_BYTES, if_none_match.as_deref())
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
}

/// The most apps one delete takes.
const MOST_DELETED: usize = 10_000;

/// Deletes the apps with these uuids or ids in one save. An id that matches nothing is
/// skipped (a sync may have dropped its uninstalled game meanwhile); none matching is an
/// error.
fn delete_apps(h: &Shared, ids: &[&str]) -> anyhow::Result<usize> {
    if ids.is_empty() {
        anyhow::bail!("Select at least one app.");
    }
    if ids.len() > MOST_DELETED {
        anyhow::bail!("at most {MOST_DELETED} apps can be deleted at once");
    }
    let wanted: HashSet<&str> = ids.iter().copied().collect();
    let matches = |a: &App| {
        a.extra
            .get("uuid")
            .and_then(Value::as_str)
            .is_some_and(|uuid| wanted.contains(uuid))
            || wanted.contains(a.id().to_string().as_str())
    };
    let mut apps = h.apps.write().unwrap();
    let mut next = apps.clone();
    let before = next.len();
    let mut deleted = vec![];
    next.retain(|a| {
        let keep = !matches(a);
        if !keep {
            deleted.push(serde_json::to_value(a));
        }
        keep
    });
    if next.len() == before {
        anyhow::bail!("application not found");
    }
    h.assign_apps(&mut next)?;
    let mut doc = h.app_document.read().unwrap().clone();
    // A deleted game stays deleted: no sync adds it again until an import or a restore
    // brings it back.
    let count = deleted.len();
    let deleted_apps: Vec<Value> = deleted
        .iter()
        .filter_map(|app| app.as_ref().ok().cloned())
        .collect();
    for app in deleted {
        butterpollo_stream::library::dismiss(&mut doc, &app?);
    }
    doc["apps"] = serde_json::to_value(&next)?;
    h.save_apps(&doc)?;
    *apps = next;
    *h.app_document.write().unwrap() = doc;
    h.config_version
        .fetch_add(1, std::sync::atomic::Ordering::Release);
    // The deleted apps' converted covers go with them (the library sweep's rules,
    // with the apps write lock released first).
    drop(apps);
    butterpollo_stream::library::cleanup_deleted_covers(h, &deleted_apps);
    Ok(count)
}

pub(super) async fn library(h: &Shared, method: &Method, action: &str, data: &Value) -> Response {
    let h = h.clone();
    let task = match (method.as_str(), action) {
        ("GET", "discovery") => {
            tokio::task::spawn_blocking(move || butterpollo_stream::library::discovery(&h)).await
        }
        ("POST", "sync") => {
            tokio::task::spawn_blocking(move || butterpollo_stream::library::sync(&h)).await
        }
        ("POST", "import") => {
            let selected: Vec<butterpollo_session::library::Selection> =
                match serde_json::from_value(data["games"].clone()) {
                    Ok(selected) => selected,
                    Err(_) => {
                        return error(
                            StatusCode::BAD_REQUEST,
                            "games must contain source and id pairs",
                        );
                    }
                };
            tokio::task::spawn_blocking(move || butterpollo_stream::library::import(&h, &selected))
                .await
        }
        ("POST", "restore") => {
            // `{"all": true}`, or `{"games": ["steam:570", ...]}` from `launcher-dismissed`.
            let keys: Option<Vec<String>> = if data["all"] == true {
                None
            } else {
                match serde_json::from_value::<Vec<String>>(data["games"].clone()) {
                    Ok(keys) if keys.len() > MOST_DELETED => {
                        return error(
                            StatusCode::BAD_REQUEST,
                            &format!("at most {MOST_DELETED} games can be restored at once"),
                        );
                    }
                    Ok(keys) => Some(keys),
                    Err(_) => {
                        return error(
                            StatusCode::BAD_REQUEST,
                            "games must list the removed games to restore",
                        );
                    }
                }
            };
            tokio::task::spawn_blocking(move || {
                butterpollo_stream::library::restore(&h, keys.as_deref())
            })
            .await
        }
        _ => return error(StatusCode::BAD_REQUEST, "unknown API endpoint"),
    };
    match task {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(err)) => error(StatusCode::BAD_REQUEST, &format!("{err:#}")),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
    }
}

/// When the stores (Steam, Playnite) last saw an app's game played, in seconds since
/// the epoch: Home's last-played game. Sent with the list, never stored.
const LAST_PLAYED: &str = "last-played";

/// The apps, each whose launcher game the last scan read and did not find marked
/// `not-installed`, so the console can offer to remove it, and each the stores saw
/// played with its `last-played` time.
fn apps_with_install_state(h: &Shared) -> anyhow::Result<Value> {
    let scan = butterpollo_stream::library::installed(h);
    let apps = h.apps.read().unwrap();
    let mut values = Vec::with_capacity(apps.len());
    for app in apps.iter() {
        let mut value = serde_json::to_value(app)?;
        if let Some(fields) = value.as_object_mut() {
            for (key, _) in legacy_cleanup::RECORDS {
                fields.remove(key);
            }
        }
        if scan
            .as_ref()
            .and_then(|scan| butterpollo_session::native::installed(app, scan))
            == Some(false)
        {
            value[butterpollo_session::native::NOT_INSTALLED] = json!(true);
        }
        // `0` is the stores' never played.
        if let Some(at) = scan
            .as_ref()
            .and_then(|scan| scan.last_played(app))
            .filter(|at| *at > 0)
        {
            value[LAST_PLAYED] = json!(at);
        }
        values.push(value);
    }
    Ok(Value::Array(values))
}

const COVER_STYLES: &[&str] = &[
    "gradient",
    "monogram",
    "emblem",
    "editorial",
    "glass",
    "geometric",
];

fn validate_cover_style(
    extra: &mut std::collections::BTreeMap<String, Value>,
) -> anyhow::Result<()> {
    let Some(value) = extra.get("cover-style") else {
        return Ok(());
    };
    let style = value
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("cover-style must be a string"))?
        .trim();
    if style.is_empty() || style == "auto" {
        extra.remove("cover-style");
        return Ok(());
    }
    if !COVER_STYLES.contains(&style) {
        anyhow::bail!("unknown cover-style: {style}");
    }
    extra.insert("cover-style".into(), json!(style));
    Ok(())
}

#[test]
fn editing_an_offline_app_keeps_only_the_hosts_pending_record() {
    use butterpollo_stream::state::test_support::Fixture;
    let profile = Fixture::profile();
    let path = profile.join("apps.json");
    let (key, _) = legacy_cleanup::RECORDS[0];
    let record = json!({
        "exe": profile.join("offline/game.exe"),
        "proxy": "dxgi.dll", "release":"old"
    });
    state::write_json(
        &path,
        &json!({"apps":[{"name":"Game", "uuid":"game", (key):record}]}),
    )
    .unwrap();
    let f = Fixture::load(profile);
    let load = || state::load_json(&path, Value::Null).unwrap();
    assert_eq!(load()["apps"][0][key], record);
    let listed = handle(&f.host, "GET", "/api/apps", &Value::Null).unwrap();
    assert!(listed.get(legacy_cleanup::PENDING).is_none());
    assert!(listed["apps"][0].get(key).is_none());
    handle(
        &f.host,
        "POST",
        "/api/apps",
        &json!({
            "name":"Edited", "uuid":"game", (key):{"exe":"other.exe"}
        }),
    )
    .unwrap();
    let saved = load();
    assert_eq!(saved["apps"][0][key], record);
    assert_eq!(saved["apps"][0]["name"], "Edited");
    assert_eq!(saved[legacy_cleanup::PENDING][0][key], record);
}

#[cfg(test)]
mod tests;
