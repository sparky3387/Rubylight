//! Web console router, security guard middleware, and `/api/*` request dispatcher.
mod apps;
mod auth;
mod backup;
mod clients;
mod coop;
#[cfg(any(test, feature = "test-support"))]
pub use clients::handle as update_clients;
#[cfg(any(test, feature = "test-support"))]
pub use clients::pairing_qr;
mod config;
mod displays;
pub(crate) mod dvr;
mod guests;
mod logs;
mod maintenance;
mod nvidia_component;
mod power;
mod radeon;
mod session;
mod session_guests;
mod tokens;
mod webhooks;
mod webrtc_routes;
#[path = "work_browser.rs"]
mod work_browser;
mod workstations;

#[cfg(test)]
use auth::{BASIC_CACHE, BasicCache, SignIns};
pub(crate) use auth::{access, authenticated, cookie};
use auth::{basic_auth_cross_site, origin_allowed, token_authenticated};
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use butterpollo_crypto::{auth as crypto_auth, crypto};
#[cfg(test)]
use butterpollo_session::state::Credentials;
use butterpollo_stream::{state::Shared, tls::Connection, webrtc_bridge::WebRtcWebService};
use serde_json::{Value, json};
use std::sync::Arc;
#[cfg(test)]
use std::time::{Duration, Instant};
pub use webrtc_routes::GUEST_POLICY;
#[cfg(test)]
use webrtc_routes::{APP_POLICY, app_file};
use webrtc_routes::{
    guest_gate, guest_headers, guest_page, guest_signal, play_page, play_signal, site,
    webrtc_signal,
};

fn response(status: StatusCode, value: Value) -> Response {
    (status, Json(value)).into_response()
}
fn error(status: StatusCode, message: &str) -> Response {
    response(status, json!({"status":false,"error":message}))
}

/// The app of a cover request: /api/apps/ID/cover or /api/covers/ID. Not by
/// slicing: "/api/apps/cover" both starts and ends right, and a panic aborts
/// the host.
fn cover_id(path: &str) -> Option<&str> {
    path.strip_prefix("/api/apps/")
        .and_then(|rest| rest.strip_suffix("/cover"))
        .or_else(|| path.strip_prefix("/api/covers/"))
        .filter(|id| !id.is_empty())
}
/// The app of an icon request: /api/apps/UUID/icon.
fn icon_id(path: &str) -> Option<&str> {
    path.strip_prefix("/api/apps/")
        .and_then(|rest| rest.strip_suffix("/icon"))
        .filter(|id| !id.is_empty() && !id.contains('/'))
}

#[cfg(any(test, feature = "test-support"))]
pub fn token_catalog() -> Vec<crypto_auth::Scope> {
    tokens::catalog()
}
#[cfg(not(any(test, feature = "test-support")))]
fn token_catalog() -> Vec<crypto_auth::Scope> {
    tokens::catalog()
}

/// The console without a stream pipeline: uses whatever WebRTC service was installed on `h`.
#[cfg(any(test, feature = "test-support"))]
pub fn router(h: Shared) -> Router {
    let svc = h.webrtc_service();
    router_with(h, svc)
}
/// The guest port without a stream pipeline: uses whatever WebRTC service was installed on `h`.
#[cfg(any(test, feature = "test-support"))]
pub fn guest_router(h: Shared) -> Router {
    let svc = h.webrtc_service();
    guest_router_with(h, svc)
}
/// The guest port's router: the guest page and its socket (docs/browser-guests.md), the play
/// page and its socket (docs/webrtc.md, "Play in a TV browser"), and nothing of the console's.
/// A guest has no sign-in: its reach is the invite's. Until the owner makes a link, and once no
/// link is live and nobody watches, everything but `/play` answers 404. `/play` answers only the
/// local network and Tailscale, while the WebRTC server is on; its socket pairs or authenticates
/// as a TV does on `webrtc_port`, with `webrtc`'s stream pipeline.
pub fn guest_router_with(h: Shared, webrtc: Option<Arc<dyn WebRtcWebService>>) -> Router {
    Router::new()
        .route("/play/signal", get(play_signal))
        .route("/play", get(play_page))
        .route("/play/", get(play_page))
        .route("/play/{*path}", get(play_page))
        .route("/guest/signal", get(guest_signal))
        // The app icon, as the console's: the guest page's tab shows it.
        .route("/guest/favicon.svg", get(webrtc_routes::favicon))
        .route("/favicon.ico", get(webrtc_routes::favicon))
        .route("/guest", get(guest_page))
        .route("/guest/", get(guest_page))
        .route("/guest/{*path}", get(guest_page))
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(middleware::from_fn_with_state(h.clone(), guest_gate))
        // Work has independent admission. A gaming invite cannot open it.
        .merge(work_browser::routes())
        .layer(middleware::from_fn(guest_headers))
        .layer(Extension(webrtc))
        .with_state(h)
}
/// The console. `webrtc` is what its stream page needs from the WebRTC server. The guest page
/// has a port of its own ([`guest_router`]): forwarding it never opens the console.
pub fn router_with(h: Shared, webrtc: Option<Arc<dyn WebRtcWebService>>) -> Router {
    Router::new()
        .route("/api/webrtc/signal", get(webrtc_signal))
        // Stream backup archives straight to disk and enforce MAX_ARCHIVE incrementally.
        .route(
            "/api/backup/inspect",
            axum::routing::post(backup::inspect).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route(
            "/api/{*path}",
            get(api).post(api).patch(api).put(api).delete(api),
        )
        .route("/favicon.svg", get(webrtc_routes::favicon))
        .fallback(site)
        // Uploaded cover images are the largest requests.
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(h.clone(), guard))
        .layer(Extension(webrtc))
        .with_state(h)
}

async fn guard(State(h): State<Shared>, request: Request, next: Next) -> Response {
    // origin_web_ui_allowed: pc, lan (default) or wan, as in Vibepollo.
    if let Some(connection) = request.extensions().get::<Connection>()
        && butterpollo_stream::network::peer_reach(connection.peer)
            > butterpollo_stream::network::web_reach(&h.config.read().unwrap())
    {
        tracing::info!(peer = %connection.peer, "web interface request from outside the allowed network refused");
        return error(StatusCode::FORBIDDEN, "Forbidden");
    }
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let path = path.as_str();
    if path == "/work" || path.starts_with("/work/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let public = matches!(
        path,
        "/api/auth/login"
            | "/api/auth/refresh"
            | "/api/auth/status"
            | "/api/csrf-token"
            | "/api/configLocale"
    );
    if path.starts_with("/api/") && h.credentials_reload_due() {
        let host = h.clone();
        let _ = tokio::task::spawn_blocking(move || host.reload_credentials()).await;
    }
    let fresh_password = path == "/api/password" && h.credentials.read().unwrap().is_none();
    let api_token = token_authenticated(&h, request.headers(), path, method.as_str());
    // Work grants are private console state. Automation scopes must never
    // confer workstation administration, even through a future wildcard.
    if api_token && path == "/api/workstations" {
        return error(
            StatusCode::FORBIDDEN,
            "Workstations requires a signed-in console.",
        );
    }
    // A scoped token may download the redacted support bundle, but never the crash memory
    // dump (which holds whatever the host had in memory): token scopes match path+method
    // only, so the query must be judged here.
    if api_token
        && matches!(
            path,
            "/api/logs/export_crash" | "/api/logs/export_crash/manifest"
        )
        && logs::include_dump(request.uri())
    {
        return error(
            StatusCode::FORBIDDEN,
            "the crash memory dump needs a signed-in console session",
        );
    }
    // A scoped token may poll the configured Lossless Scaling path, but probing an
    // arbitrary path would turn the status endpoint into a file-existence oracle.
    if api_token
        && path == "/api/lossless_scaling/status"
        && url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes())
            .any(|(key, _)| key == "path")
    {
        return error(
            StatusCode::FORBIDDEN,
            "checking an arbitrary path needs a signed-in console session",
        );
    }
    // Both enrollment and declining an incoming request belong to the signed-in operator.
    if api_token && method == Method::POST && tokens::SESSION_ONLY.contains(&path) {
        return error(
            StatusCode::FORBIDDEN,
            "pairing decisions need a signed-in console session",
        );
    }
    // The first password is set from a browser on this PC. A reverse proxy or tunnel on this PC
    // connects from here too, for a browser anywhere, so its headers count
    // (`browser_on_this_pc`); its users set the first password with `--creds`.
    if fresh_password
        && !request.extensions().get::<Connection>().is_some_and(|c| {
            butterpollo_stream::network::browser_on_this_pc(c.peer, c.local, request.headers())
        })
    {
        return error(
            StatusCode::FORBIDDEN,
            "initial credentials must be set from this computer",
        );
    }
    if path.starts_with("/api/")
        && !public
        && !fresh_password
        && !api_token
        && !authenticated(
            &h,
            request.headers(),
            request
                .extensions()
                .get::<Connection>()
                .map(|c| c.peer.ip()),
        )
        .await
    {
        return error(StatusCode::UNAUTHORIZED, "authentication required");
    }
    if !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS) {
        if request.headers().contains_key(header::ORIGIN) {
            let mut origins = request.headers().get_all(header::ORIGIN).iter();
            let allowed = match (origins.next(), origins.next()) {
                (Some(origin), None) => origin
                    .to_str()
                    .ok()
                    .is_some_and(|origin| origin_allowed(&h, request.headers(), origin)),
                _ => false,
            };
            if !allowed {
                return error(StatusCode::FORBIDDEN, "request origin is not allowed");
            }
        }
        if !request.headers().contains_key(header::ORIGIN)
            && !public
            && !api_token
            && access(request.headers()).is_none()
            && basic_auth_cross_site(request.headers())
        {
            return error(
                StatusCode::FORBIDDEN,
                "a browser form or cross-site request can't use Basic credentials; send JSON",
            );
        }
        if path == "/api/auth/login" || fresh_password {
            let expected = cookie(request.headers(), "__Host-apollo_anon_csrf");
            let got = request
                .headers()
                .get("X-CSRF-Token")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            // Fail closed: without the anonymous cookie `/api/csrf-token` set there
            // is nothing to compare against, and a cross-site form arrives with
            // neither cookie nor header, so it must not pass by omission.
            if expected.as_deref().is_none_or(|expected| {
                expected.is_empty() || !crypto::equal(expected.as_bytes(), got.as_bytes())
            }) {
                return error(StatusCode::BAD_REQUEST, "CSRF token required");
            }
        }
        if !public
            && !fresh_password
            && !api_token
            && let Some(token) = access(request.headers())
        {
            let sessions = h.web_sessions.lock().unwrap();
            let expected =
                butterpollo_stream::web_sessions::find(&sessions, &token).map(|s| s.csrf.as_str());
            let got = request
                .headers()
                .get("X-CSRF-Token")
                .and_then(|v| v.to_str().ok());
            if expected.is_none()
                || got.is_none()
                || !crypto::equal(expected.unwrap().as_bytes(), got.unwrap().as_bytes())
            {
                return error(StatusCode::BAD_REQUEST, "CSRF token required");
            }
        }
    }
    // A signed-in administrator using the console keeps the PC awake (sleep
    // after idle), once the request passed the origin and CSRF checks; API
    // tokens are automation, not someone at the console, and a page left open
    // polls (`X-Rubylight-Poll`, and the power page's own status) without
    // anyone there. Only a GET can be a poll.
    let polled = method == Method::GET
        && (path == "/api/power" || request.headers().contains_key("x-rubylight-poll"));
    if path.starts_with("/api/") && !public && !fresh_password && !api_token && !polled {
        butterpollo_stream::wake::note_console_activity(&h);
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert("X-Content-Type-Options", "nosniff".parse().unwrap());
    headers.insert("X-Frame-Options", "DENY".parse().unwrap());
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert("no-store".parse().unwrap());
    response
}

pub(crate) async fn api(
    State(h): State<Shared>,
    Extension(connection): Extension<Connection>,
    method: Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path();
    if path == "/api/workstations" {
        return workstations::handle(h, method, body).await;
    }
    // Settings backup: `inspect` takes the archive itself as the body.
    if path.starts_with("/api/backup/") {
        return backup::handle(&h, &method, path, &body).await;
    }
    let data: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
        }
    };
    if path == "/api/coop" || path.starts_with("/api/coop/") {
        return coop::handle(&h, &method, path, &data).await;
    }
    if path == "/api/guests/room/start"
        || path == "/api/guests/room/stop"
        || path == "/api/guests/addresses"
    {
        let (h, method, path, headers, data) = (
            h.clone(),
            method.clone(),
            path.to_owned(),
            headers.clone(),
            data.clone(),
        );
        return tokio::task::spawn_blocking(move || {
            guests::handle(&h, &method, &path, &headers, &data)
        })
        .await
        .unwrap_or_else(|_| {
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the guest room action failed",
            )
        });
    }
    if path == "/api/guests" || path.starts_with("/api/guests/") {
        return guests::handle(&h, &method, path, &headers, &data);
    }
    if path == "/api/session-guests" || path.starts_with("/api/session-guests/") {
        if method == Method::GET && path == "/api/session-guests" {
            return session_guests::handle(&h, &method, path, &data);
        }
        // Invites can start rendezvous or save paired devices, and mutating guest actions
        // (permission, kick, revoke) can unplug controllers or stop streams: run off Tokio.
        let (h, method, path, data) = (h.clone(), method.clone(), path.to_owned(), data.clone());
        return tokio::task::spawn_blocking(move || {
            session_guests::handle(&h, &method, &path, &data)
        })
        .await
        .unwrap_or_else(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "the guest action failed"));
    }
    if path == "/api/nvidia-component" || path.starts_with("/api/nvidia-component/") {
        return nvidia_component::handle(&h, &method, path).await;
    }
    // The app editor's game settings files: which devices have a saved copy. Console-only.
    if method == Method::GET && path == "/api/game-settings" {
        let uuid = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .find(|(key, _)| key == "uuid")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        let host = h.clone();
        return match tokio::task::spawn_blocking(move || {
            butterpollo_stream::game_settings::status(&host, &uuid)
        })
        .await
        {
            Ok(Ok(status)) => Json(status).into_response(),
            Ok(Err(e)) => error(StatusCode::NOT_FOUND, &format!("{e:#}")),
            Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        };
    }
    // Put back now: a swap waiting for a process that is not the game.
    if method == Method::POST && path == "/api/game-settings/release" {
        let Some(id) = data.get("id").and_then(Value::as_str).map(str::to_owned) else {
            return error(StatusCode::BAD_REQUEST, "id is required");
        };
        let host = h.clone();
        return match tokio::task::spawn_blocking(move || {
            butterpollo_stream::game_settings::release(&host, &id)
        })
        .await
        {
            Ok(Ok(_)) => Json(json!({"ok": true})).into_response(),
            Ok(Err(e)) => error(StatusCode::CONFLICT, &format!("{e:#}")),
            Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        };
    }
    // Clear one device's saved per-device game settings copies (files + registry snapshots).
    if method == Method::POST && path == "/api/game-settings/clear" {
        let Some(uuid) = data.get("uuid").and_then(Value::as_str).map(str::to_owned) else {
            return error(StatusCode::BAD_REQUEST, "uuid is required");
        };
        let Some(device) = data
            .get("device")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return error(StatusCode::BAD_REQUEST, "device is required");
        };
        let host = h.clone();
        return match tokio::task::spawn_blocking(move || {
            butterpollo_stream::game_settings::clear(&host, &uuid, &device)
        })
        .await
        {
            Ok(Ok(removed)) => Json(json!({"ok": true, "removed": removed})).into_response(),
            Ok(Err(e)) => error(StatusCode::CONFLICT, &format!("{e:#}")),
            Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        };
    }
    if method == Method::POST && path == "/api/covers/upload" {
        return apps::upload_cover(&h, &data).await;
    }
    if path == "/api/power" || path.starts_with("/api/power/") {
        return power::handle(&h, &method, &uri, connection.local.ip(), &data).await;
    }
    if path == "/api/dvr" || path.starts_with("/api/dvr/") {
        return dvr::handle(&h, &method, path, uri.query(), &headers, &data).await;
    }
    if let Some(action) = path.strip_prefix("/api/library/") {
        return apps::library(&h, &method, action, &data).await;
    }
    if let Some(action) = path.strip_prefix("/api/steam/") {
        return apps::steam(&h, &method, action, &uri, &data).await;
    }
    if let Some(action) = path.strip_prefix("/api/playnite/") {
        return apps::playnite(&h, &method, action, &data).await;
    }
    if method == Method::GET && path == "/api/lossless_scaling/status" {
        return apps::lossless_scaling(&h, &uri).await;
    }
    if method == Method::GET && path == "/api/radeon" {
        return radeon::read(&h).await;
    }
    if method == Method::GET && path == "/api/browse" {
        return apps::browse(&uri).await;
    }
    if method == Method::GET
        && let Some(id) = icon_id(path)
    {
        return apps::icon(&h, id, &headers).await;
    }
    if method == Method::POST && path == "/api/apps/purge_autosync" {
        return apps::purge_autosync(&h).await;
    }
    if method == Method::GET && path == "/api/logs/export_crash" {
        return logs::export_crash(&h, logs::include_dump(&uri)).await;
    }
    if method == Method::GET && path == "/api/logs/tail" {
        let h = h.clone();
        return tokio::task::spawn_blocking(move || logs::tail(&h, &uri))
            .await
            .unwrap_or_else(|e| error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()));
    }
    if method == Method::GET && path == "/api/logs/analysis" {
        return logs::analysis(&h).await;
    }
    if method == Method::GET && matches!(path, "/api/logs" | "/api/logs/export") {
        let h = h.clone();
        let path = path.to_owned();
        return tokio::task::spawn_blocking(move || logs::export(&h, &path))
            .await
            .unwrap_or_else(|e| error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()));
    }
    if method == Method::GET
        && ((path.starts_with("/api/apps/") && path.ends_with("/cover"))
            || path.starts_with("/api/covers/"))
    {
        return apps::cover(&h, path, &headers).await;
    }
    if path == "/api/auth/status" {
        return auth::status(&h, &headers, &connection).await;
    }
    if path == "/api/auth/login" {
        return auth::login(&h, &method, &headers, &connection, &data).await;
    }
    if path == "/api/auth/refresh" {
        return auth::refresh(&h, &method, &headers, &connection, &data).await;
    }
    if path == "/api/auth/logout" {
        return auth::logout(&h, &method, &headers).await;
    }
    if path == "/api/csrf-token" {
        return auth::csrf_token(&h, &method, &headers, &connection).await;
    }
    if method == Method::POST && path == "/api/password" {
        return auth::change_password_http(&h, &connection, &data).await;
    }
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let path = uri.path();
        Ok(match (method.as_str(), path) {
            ("GET", "/api/updates")
            | ("POST", "/api/updates/install")
            | ("POST", "/api/updates/install_now")
            | ("POST", "/api/updates/cancel")
            | ("POST", "/api/updates/check") => maintenance::handle(&h, method.as_str(), path)?,
            ("GET", "/api/health/crashdump")
            | ("POST", "/api/health/crashdump/dismiss")
            | ("GET", "/api/logs/export_crash/manifest") => {
                logs::handle(&h, method.as_str(), path, &data, logs::include_dump(&uri))?
            }
            ("GET", "/api/display/golden_status")
            | ("POST", "/api/display/export_golden")
            | ("POST", "/api/display/restore_golden")
            | ("POST", "/api/reset-display-device-persistence")
            | ("DELETE", "/api/display/golden")
            | ("POST", "/api/display/terminate_virtual")
            | ("GET", "/api/privacy-curtain")
            | ("POST", "/api/privacy-curtain/mode")
            | ("POST", "/api/privacy-curtain/dismiss")
            | ("POST", "/api/display/arrange")
            | ("GET", "/api/clients/display-layout")
            | ("PUT", "/api/clients/display-layout") => {
                displays::handle(&h, method.as_str(), &uri, &data)?
            }
            ("GET", "/api/internet-play") => butterpollo_stream::internet_play::console_status(&h)?,
            ("GET", "/api/wake-relay")
            | ("POST", "/api/wake-relay/revoke" | "/api/wake-relay/rotate") => {
                butterpollo_stream::wake_relay::console(&h, method.as_str(), path, &data)?
            }
            ("GET", "/api/rtss/status" | "/api/frame-limiter/status") => {
                session::handle(&h, method.as_str(), path)?
            }
            ("GET", "/api/sessions/history") => session::handle(&h, method.as_str(), path)?,
            ("GET", "/api/health/vulkan-hdr-layer")
            | ("POST", "/api/health/vulkan-hdr-layer/register") => {
                displays::handle(&h, method.as_str(), &uri, &data)?
            }
            ("GET", "/api/auth/sessions") => auth::list_sessions(&h, &headers),
            ("DELETE", p) if p.starts_with("/api/auth/sessions/") => {
                auth::delete_session(&h, &p[19..])?
            }
            ("GET", "/api/token/routes") => {
                json!({"status":true,"routes":token_catalog(),"session_only":tokens::SESSION_ONLY})
            }
            ("GET", "/api/tokens") => tokens::list(&h)?,
            ("POST", "/api/token") => tokens::issue(&h, &data)?,
            ("DELETE", p) if p.starts_with("/api/token/") => tokens::revoke(&h, &p[11..])?,
            ("GET", "/api/config")
            | ("POST" | "PATCH", "/api/config")
            | ("GET", "/api/configLocale")
            | ("GET", "/api/meta" | "/api/metadata")
            | ("POST", "/api/warnings/dismiss") => {
                config::handle(&h, method.as_str(), path, &data)?
            }
            ("GET", "/api/apps")
            | ("POST", "/api/apps")
            | ("POST", "/api/apps/delete")
            | ("POST", "/api/apps/reorder")
            | ("POST", "/api/apps/close")
            | ("POST", "/api/apps/launch") => apps::handle(&h, method.as_str(), path, &data)?,
            ("GET", "/api/clients/list") => clients::handle(&h, method.as_str(), path, &data)?,
            ("GET", "/api/clients/hdr-profiles") => {
                displays::handle(&h, method.as_str(), &uri, &data)?
            }
            ("POST", "/api/clients/unpair")
            | ("POST", "/api/clients/unpair-all")
            | ("POST", "/api/clients/disconnect")
            | ("POST", "/api/clients/reset-network-history")
            | ("POST", "/api/clients/update")
            | ("POST", "/api/clients/pending/deny")
            | ("GET", "/api/clients/pending") => clients::handle(&h, method.as_str(), path, &data)?,
            ("GET", "/api/rtsp/sessions") | ("GET", "/api/session/status") => {
                session::handle(&h, method.as_str(), path)?
            }
            ("GET", "/api/usb") => json!({"status":true,"devices":h.usb.list()}),
            ("GET", "/api/usb/doctor") => butterpollo_stream::usb_doctor::status_json(&h)?,
            ("POST", "/api/usb/doctor/repair") => butterpollo_stream::usb_doctor::repair(&h)?,
            ("POST", "/api/usb/detach") => {
                let Some(id) = data.get("id").and_then(Value::as_u64) else {
                    anyhow::bail!("id is missing");
                };
                // A device the driver kept is detached again here; its error is the answer.
                if !h.usb.detach(id)? {
                    anyhow::bail!("no forwarded USB device {id}");
                }
                json!({"status":true})
            }
            ("GET" | "POST", "/api/session/console") => {
                session::console(&h, method.as_str(), &data)?
            }
            ("GET" | "POST", "/api/session/suspend") | ("POST", "/api/session/resume") => {
                session::quick_suspend(&h, method.as_str(), path)
            }
            ("GET", "/api/display-devices") | ("GET", "/api/framegen/edid-refresh") => {
                displays::handle(&h, method.as_str(), &uri, &data)?
            }
            ("POST", "/api/otp") | ("POST", "/api/pin") | ("POST", "/api/pairing/qr") => {
                clients::handle(&h, method.as_str(), path, &data)?
            }
            ("GET" | "POST", "/api/webhooks")
            | ("POST", "/api/webhooks/delete")
            | ("POST", "/api/webhooks/test") => webhooks::handle(&h, method.as_str(), path, &data)?,
            ("POST", "/api/restart") | ("POST", "/api/quit") => {
                maintenance::handle(&h, method.as_str(), path)?
            }
            ("DELETE", p) if p.starts_with("/api/apps/") => {
                apps::handle(&h, method.as_str(), path, &data)?
            }
            _ => {
                return Err(anyhow::anyhow!("unknown API endpoint"));
            }
        })
    })
    .await
    .unwrap_or_else(|e| Err(e.into()));
    match result {
        Ok(v) => Json(v).into_response(),
        Err(e) => match e.downcast_ref::<butterpollo_stream::nucleus::Refusal>() {
            // A settings save's Nucleus Co-op folder, refused as the panels refuse it.
            Some(refusal) => error(
                StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::BAD_REQUEST),
                &refusal.message,
            ),
            None => error(StatusCode::BAD_REQUEST, &e.to_string()),
        },
    }
}
#[cfg(test)]
mod tests;
