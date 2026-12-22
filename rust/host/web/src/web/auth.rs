//! Browser session authentication, sign-in rate limiting, CSRF checks, and auth/password endpoints.
mod cache;
use super::{error, response};
use axum::{
    Json,
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::Engine;
use butterpollo_crypto::{auth, crypto};
use butterpollo_session::state::Credentials;
use butterpollo_stream::{state::Shared, tls::Connection, web_sessions};
use cache::SIGN_INS;
#[cfg(test)]
pub(super) use cache::SignIns;
pub(super) use cache::{BASIC_CACHE, BasicCache};
use serde_json::{Value, json};
use std::hash::Hasher;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

pub(crate) fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|c| {
            let (k, v) = c.trim().split_once('=')?;
            if k == name { Some(v.to_owned()) } else { None }
        })
}

pub(crate) fn access(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_owned)
        .or_else(|| cookie(headers, "__Host-apollo_session"))
}

/// Serializes uncached PBKDF2 checks so concurrent bursts with the same valid
/// Basic credentials verify once and coalesce onto [`BASIC_CACHE`] instead of
/// tripping the failed-attempt limiter while the first hash is in flight.
static SIGN_IN_VERIFY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Replace `stored`, just verified with `password`, by a current PBKDF2
/// hash. Blocking: run it on the blocking pool.
fn rehash_if_needed(h: &Shared, stored: &Credentials, password: &str) {
    match Credentials::new(stored.username.clone(), password) {
        Ok(upgraded) => match h.save_credentials(&upgraded) {
            Ok(()) => {
                *h.credentials.write().unwrap() = Some(upgraded);
                BASIC_CACHE.lock().unwrap().forget(stored);
            }
            Err(error) => tracing::warn!(%error, "could not save upgraded password hash"),
        },
        Err(error) => tracing::warn!(%error, "could not upgrade password hash"),
    }
}

/// Check `user`/`pass` against the stored credentials on the blocking pool,
/// as one sign-in attempt from `peer`, and upgrade a legacy hash that
/// passes. Concurrent uncached attempts wait on `SIGN_IN_VERIFY` so parallel
/// guesses still count sequentially against [`SIGN_INS`] without holding the
/// mutex across `.await`, while matching valid requests coalesce onto
/// [`BASIC_CACHE`].
async fn sign_in(h: &Shared, peer: std::net::IpAddr, user: &str, pass: &str) -> bool {
    if !SIGN_INS.lock().unwrap().allowed(peer, Instant::now()) {
        return false;
    }
    let _verify = SIGN_IN_VERIFY.lock().await;
    let now = Instant::now();
    if !SIGN_INS.lock().unwrap().allowed(peer, now) {
        return false;
    }
    let initial = h.credentials.read().unwrap().clone();
    let mut stored = match initial {
        Some(stored) => stored,
        None => {
            let host = h.clone();
            let _ = tokio::task::spawn_blocking(move || host.reload_credentials()).await;
            let reloaded = h.credentials.read().unwrap().clone();
            let Some(stored) = reloaded else {
                SIGN_INS.lock().unwrap().failed(peer, now);
                return false;
            };
            stored
        }
    };
    let mut key = BasicCache::key(&stored, user, pass);
    if !stored.needs_rehash() && BASIC_CACHE.lock().unwrap().hit(&key, now) {
        SIGN_INS.lock().unwrap().succeeded(peer);
        return true;
    }
    let (user, pass) = (user.to_owned(), pass.to_owned());
    let mut verified = tokio::task::spawn_blocking({
        let stored = stored.clone();
        let user = user.clone();
        let pass = pass.clone();
        move || stored.verifies(&user, &pass)
    })
    .await
    .unwrap_or(false);
    // If `--creds` updated the file within the hot-path stat-throttle window, reload once now.
    if !verified {
        let host = h.clone();
        let refreshed = tokio::task::spawn_blocking(move || {
            host.reload_credentials();
            host.credentials.read().unwrap().clone()
        })
        .await
        .ok()
        .flatten();
        if let Some(fresh) = refreshed
            && fresh != stored
        {
            stored = fresh;
            key = BasicCache::key(&stored, &user, &pass);
            verified = tokio::task::spawn_blocking({
                let stored = stored.clone();
                let pass = pass.clone();
                move || stored.verifies(&user, &pass)
            })
            .await
            .unwrap_or(false);
        }
    }
    if !verified {
        SIGN_INS.lock().unwrap().failed(peer, Instant::now());
        return false;
    }
    SIGN_INS.lock().unwrap().succeeded(peer);
    if stored.needs_rehash() {
        let h = h.clone();
        let _ = tokio::task::spawn_blocking(move || rehash_if_needed(&h, &stored, &pass)).await;
    } else {
        BASIC_CACHE
            .lock()
            .unwrap()
            .insert(key, &stored, Instant::now());
    }
    true
}

/// Persists the live browser session map after a `last_seen` update while holding
/// [`Host::web_sessions`] (preserving the `web_sessions` -> `aliases` lock order used by
/// `logout`, `delete_session`, `revoke_sign_ins`, and `new_web_session`). Skips the write if the
/// session was concurrently removed or updated, and reverts `last_seen` if persistence fails.
fn persist_last_seen(host: &Shared, key: &str, previous: u64, wall: u64) -> anyhow::Result<()> {
    let mut sessions = host.web_sessions.lock().unwrap();
    if !sessions.get(key).is_some_and(|s| s.last_seen == wall) {
        return Ok(());
    }
    let result = host.save_web_sessions(&sessions);
    if result.is_err()
        && let Some(session) = sessions.get_mut(key)
        && session.last_seen == wall
    {
        session.last_seen = previous;
    }
    result
}

/// Whether the request is signed in: a browser session, or Basic
/// credentials from `peer`, which count against its sign-in attempts.
pub(crate) async fn authenticated(
    h: &Shared,
    headers: &HeaderMap,
    peer: Option<std::net::IpAddr>,
) -> bool {
    if let Some(token) = access(headers) {
        let save = {
            let mut sessions = h.web_sessions.lock().unwrap();
            let Some(key) = web_sessions::resolve_hash(&sessions, &token) else {
                return false;
            };
            let Some(session) = sessions
                .get_mut(&key)
                .filter(|s| s.expires > Instant::now())
            else {
                return false;
            };
            let wall = web_sessions::now();
            if wall.saturating_sub(session.last_seen) >= 300 {
                let previous = session.last_seen;
                session.last_seen = wall;
                Some((key, previous, wall))
            } else {
                None
            }
        };
        if let Some((key, previous, wall)) = save {
            let host = h.clone();
            let revert_key = key.clone();
            let saved =
                tokio::task::spawn_blocking(move || persist_last_seen(&host, &key, previous, wall))
                    .await
                    .unwrap_or_else(|e| {
                        if let Some(session) = h.web_sessions.lock().unwrap().get_mut(&revert_key)
                            && session.last_seen == wall
                        {
                            session.last_seen = previous;
                        }
                        Err(e.into())
                    });
            if let Err(error) = saved {
                tracing::debug!(%error, "browser session activity could not be saved");
            }
        }
        return true;
    }
    if let Some(encoded) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        && let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(encoded)
        && let Ok(text) = std::str::from_utf8(&decoded)
        && let Some((user, pass)) = text.split_once(':')
    {
        let peer = peer.unwrap_or(std::net::Ipv4Addr::UNSPECIFIED.into());
        // Verified lately: no PBKDF2. A legacy hash always goes through
        // `sign_in`, which upgrades it.
        let cached = h
            .credentials
            .read()
            .unwrap()
            .as_ref()
            .filter(|c| !c.needs_rehash())
            .map(|c| BasicCache::key(c, user, pass));
        let now = Instant::now();
        if let Some(key) = cached
            && BASIC_CACHE.lock().unwrap().hit(&key, now)
        {
            let mut sign_ins = SIGN_INS.lock().unwrap();
            if !sign_ins.allowed(peer, now) {
                return false;
            }
            sign_ins.succeeded(peer);
            return true;
        }
        return sign_in(h, peer, user, pass).await;
    }
    false
}

struct CachedTokens {
    generation: u64,
    count: usize,
    fingerprint: u64,
    compiled: Arc<auth::CompiledTokens>,
}

static TOKEN_CATALOG_CACHE: OnceLock<Vec<auth::Scope>> = OnceLock::new();
static TOKEN_CACHE: Mutex<Vec<CachedTokens>> = Mutex::new(Vec::new());

struct HashWriter<H>(H);

impl<H: std::hash::Hasher> std::io::Write for HashWriter<H> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn token_fingerprint(raw: &Value) -> Option<(usize, u64)> {
    let arr = raw.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let mut writer = HashWriter(std::collections::hash_map::DefaultHasher::new());
    serde_json::to_writer(&mut writer, raw).ok()?;
    Some((arr.len(), writer.0.finish()))
}

pub(super) fn token_authenticated(
    h: &Shared,
    headers: &HeaderMap,
    path: &str,
    method: &str,
) -> bool {
    let Some(secret) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return false;
    };
    let credentials = h.credentials.read().unwrap();
    let Some(username) = credentials.as_ref().map(|c| c.username.clone()) else {
        return false;
    };
    drop(credentials);
    // A token reaches only what the catalogue offers now: a scope saved before its route left the
    // catalogue (`/api/password` and `/api/browse` did) no longer works.
    let catalog = TOKEN_CATALOG_CACHE.get_or_init(super::token_catalog);
    let compiled = loop {
        let (generation, count, fingerprint) = {
            let aliases = h.aliases.lock().unwrap();
            let raw = &aliases["root"]["api_tokens"];
            if raw.is_null() || raw == "" {
                return false;
            }
            let Some((count, fingerprint)) = token_fingerprint(raw) else {
                return false;
            };
            (super::tokens::generation(), count, fingerprint)
        };
        let cached = TOKEN_CACHE
            .lock()
            .unwrap()
            .iter()
            .find(|entry| {
                entry.generation == generation
                    && entry.count == count
                    && entry.fingerprint == fingerprint
            })
            .map(|entry| Arc::clone(&entry.compiled));
        if let Some(compiled) = cached {
            if super::tokens::generation() == generation {
                break compiled;
            }
            continue;
        }
        let tokens = {
            let aliases = h.aliases.lock().unwrap();
            let raw = &aliases["root"]["api_tokens"];
            if raw.is_null() || raw == "" {
                return false;
            }
            let Some((now_count, now_fingerprint)) = token_fingerprint(raw) else {
                return false;
            };
            if super::tokens::generation() != generation
                || now_count != count
                || now_fingerprint != fingerprint
            {
                continue;
            }
            let Ok(tokens) = auth::read(&aliases) else {
                return false;
            };
            tokens
        };
        let compiled = Arc::new(auth::CompiledTokens::new(&tokens, catalog));
        if super::tokens::generation() == generation {
            let mut cache = TOKEN_CACHE.lock().unwrap();
            if !cache.iter().any(|entry| {
                entry.generation == generation
                    && entry.count == count
                    && entry.fingerprint == fingerprint
            }) {
                if cache.len() >= 8 {
                    cache.remove(0);
                }
                cache.push(CachedTokens {
                    generation,
                    count,
                    fingerprint,
                    compiled: Arc::clone(&compiled),
                });
            }
            break compiled;
        }
    };
    compiled.permits(secret, &username, path, method)
}

/// A state-changing request with Basic credentials needs no CSRF token
/// (docs/api.md), and a browser that cached those credentials attaches them
/// to a cross-site form too, with no Origin if the browser or an extension
/// drops it. A form's content type, or the browser's own word that the
/// request is cross-site, gives that away. Scripts send JSON or no body and
/// no `Sec-Fetch-Site`.
pub(super) fn basic_auth_cross_site(headers: &HeaderMap) -> bool {
    let basic = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("Basic "));
    let cross_site = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|site| !matches!(site, "same-origin" | "none"));
    let form = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|kind| kind.trim().to_ascii_lowercase())
        .is_some_and(|kind| {
            matches!(
                kind.as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
            )
        });
    basic && (cross_site || form)
}

fn valid_host_authority(raw: &str) -> Option<axum::http::uri::Authority> {
    if raw.is_empty()
        || raw
            .bytes()
            .any(|b| b <= b' ' || b == b'\x7f' || matches!(b, b'/' | b'?' | b'#' | b'\\' | b'@'))
    {
        return None;
    }
    let authority = raw.parse::<axum::http::uri::Authority>().ok()?;
    if authority.as_str() != raw || authority.host().is_empty() {
        return None;
    }
    let after_host = if raw.starts_with('[') {
        raw.split_once(']')?.1
    } else {
        raw.strip_prefix(authority.host())?
    };
    if !after_host.is_empty() {
        let port = after_host.strip_prefix(':')?;
        if port.is_empty()
            || port.starts_with('0')
            || !port.bytes().all(|b| b.is_ascii_digit())
            || authority.port_u16().is_none()
        {
            return None;
        }
    }
    Some(authority)
}

fn local_host_allowed(host: &str, pc_name: Option<&str>) -> bool {
    let bare = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        // IP literals cannot be DNS-rebound; allow loopback, private LAN, link-local,
        // and RFC 6598 CGNAT (100.64.0.0/10, e.g. Tailscale/overlay VPNs).
        let ip = ip.to_canonical();
        return ip.is_loopback()
            || match ip {
                std::net::IpAddr::V4(v4) => {
                    let octets = v4.octets();
                    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
                    v4.is_private() || v4.is_link_local() || is_cgnat
                }
                std::net::IpAddr::V6(v6) => v6.is_unique_local() || v6.is_unicast_link_local(),
            };
    }
    if bare == "localhost" {
        return true;
    }
    pc_name.is_some_and(|name| {
        let name = name.trim_end_matches('.').to_ascii_lowercase();
        !name.is_empty() && (bare == name || bare.strip_suffix(".local") == Some(name.as_str()))
    })
}

fn host_authority_matches_origin(
    headers: &HeaderMap,
    origin: &str,
) -> Option<axum::http::uri::Authority> {
    let origin_authority = origin.strip_prefix("https://")?;
    let mut hosts = headers.get_all(header::HOST).iter();
    let host_value = hosts.next()?;
    if hosts.next().is_some() {
        return None;
    }
    let host_raw = host_value.to_str().ok()?;
    let authority = valid_host_authority(host_raw)?;
    origin_authority
        .eq_ignore_ascii_case(host_raw)
        .then_some(authority)
}

fn origin_matches_host(headers: &HeaderMap, origin: &str, pc_name: Option<&str>) -> bool {
    host_authority_matches_origin(headers, origin)
        .is_some_and(|authority| local_host_allowed(authority.host(), pc_name))
}

fn configured_origin_allowed(h: &Shared, origin: &str) -> bool {
    let configured = h
        .config
        .read()
        .unwrap()
        .get("csrf_allowed_origins", "[]")
        .to_owned();
    butterpollo_config::config::Config::parse(&format!("csrf_allowed_origins = {configured}\n"))
        .map(|c| c.list("csrf_allowed_origins"))
        .unwrap_or_default()
        .iter()
        .any(|allowed| allowed == origin)
}

/// Whether `origin` is the console's own (`https://` and a valid local `Host` authority)
/// or one of `csrf_allowed_origins`. Rejects untrusted `Host` names to block DNS rebinding.
pub(super) fn origin_allowed(h: &Shared, headers: &HeaderMap, origin: &str) -> bool {
    let pc_name = butterpollo_win_io::net::host_name();
    origin_matches_host(headers, origin, pc_name.as_deref()) || configured_origin_allowed(h, origin)
}

/// Whether `origin` matches the single validated HTTPS `Host` authority for public guest links
/// (which may arrive over the internet via a public IP or DDNS hostname) or `csrf_allowed_origins`.
pub(super) fn public_origin_allowed(h: &Shared, headers: &HeaderMap, origin: &str) -> bool {
    host_authority_matches_origin(headers, origin).is_some() || configured_origin_allowed(h, origin)
}

async fn issue_session(
    h: &Shared,
    username: String,
    remember_me: bool,
    headers: &HeaderMap,
    connection: &Connection,
    previous: Option<web_sessions::WebSession>,
) -> (Response, Option<String>) {
    let username = h
        .credentials
        .read()
        .unwrap()
        .as_ref()
        .filter(|c| c.username.eq_ignore_ascii_case(&username))
        .map(|c| c.username.clone())
        .unwrap_or(username);
    let ttl = h
        .config
        .read()
        .unwrap()
        .integer("session_token_ttl_seconds", 7200)
        .clamp(60, 604800) as u64;
    let user_agent: String = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(512)
        .collect();
    let peer_ip = connection.peer.ip().to_string();
    let host = h.clone();
    let created = tokio::task::spawn_blocking(move || {
        host.new_web_session(username, remember_me, user_agent, peer_ip, previous)
    })
    .await
    .unwrap_or_else(|e| Err(e.into()));
    let (access, refresh, csrf, refresh_ttl) = match created {
        Ok(tokens) => tokens,
        Err(e) => {
            if e.is::<web_sessions::Rotated>() {
                return (
                    error(StatusCode::UNAUTHORIZED, "refresh token expired"),
                    None,
                );
            }
            tracing::error!(error=%e, "browser session could not be persisted");
            return (
                error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "browser session could not be saved",
                ),
                None,
            );
        }
    };
    let ttl = ttl.min(refresh_ttl);
    let mut r = response(
        StatusCode::OK,
        json!({"status":true,"access_token":access,"refresh_token":refresh,"csrf_token":csrf,"expires_in":ttl,"refresh_expires_in":refresh_ttl,"remember_me":remember_me,"redirect":"/"}),
    );
    for (name, value, lifetime) in [
        ("__Host-apollo_session", access, ttl),
        ("__Host-apollo_refresh", refresh, refresh_ttl),
    ] {
        let expiry = if remember_me {
            format!("; Max-Age={lifetime}")
        } else {
            String::new()
        };
        r.headers_mut().append(
            header::SET_COOKIE,
            format!("{name}={value}; Path=/; HttpOnly; SameSite=Strict; Secure{expiry}")
                .parse()
                .unwrap(),
        );
    }
    (r, Some(csrf))
}

async fn issued(
    h: &Shared,
    username: String,
    remember_me: bool,
    headers: &HeaderMap,
    connection: &Connection,
    previous: Option<web_sessions::WebSession>,
) -> Response {
    issue_session(h, username, remember_me, headers, connection, previous)
        .await
        .0
}

async fn refresh_browser_with_csrf(
    h: &Shared,
    headers: &HeaderMap,
    connection: &Connection,
) -> Option<(Response, Option<String>)> {
    let token = cookie(headers, "__Host-apollo_refresh")?;
    let previous = h.find_refresh_session(&token)?;
    Some(
        issue_session(
            h,
            previous.username.clone(),
            previous.remember_me,
            headers,
            connection,
            Some(previous),
        )
        .await,
    )
}

pub(crate) async fn refresh_browser(
    h: &Shared,
    headers: &HeaderMap,
    connection: &Connection,
) -> Option<Response> {
    refresh_browser_with_csrf(h, headers, connection)
        .await
        .map(|(r, _)| r)
}

pub(super) async fn status(h: &Shared, headers: &HeaderMap, connection: &Connection) -> Response {
    let configured = h.credentials.read().unwrap().is_some();
    let authenticated = authenticated(h, headers, Some(connection.peer.ip())).await;
    // The web app asks this on load. A remembered browser whose access
    // cookie lapsed (after session_token_ttl_seconds) is renewed here, as
    // the console page does, instead of being sent to the login page.
    if configured
        && !authenticated
        && let Some(issued) = refresh_browser(h, headers, connection).await
        && issued.status().is_success()
    {
        let mut result = Json(json!({"authenticated":true,"credentials_configured":true,"login_required":false,"status":true})).into_response();
        for value in issued.headers().get_all(header::SET_COOKIE) {
            result
                .headers_mut()
                .append(header::SET_COOKIE, value.clone());
        }
        return result;
    }
    let mut status = json!({"authenticated":authenticated,"credentials_configured":configured,"login_required":configured&&!authenticated,"status":true});
    // The sign-in page on this PC shows how to set a new sign-in: an
    // administrator runs this program with --creds.
    if configured
        && !authenticated
        && butterpollo_stream::network::browser_on_this_pc(
            connection.peer,
            connection.local,
            headers,
        )
        && let Ok(program) = std::env::current_exe()
    {
        status["creds_program"] = program.display().to_string().into();
    }
    Json(status).into_response()
}

pub(super) async fn login(
    h: &Shared,
    method: &Method,
    headers: &HeaderMap,
    connection: &Connection,
    data: &Value,
) -> Response {
    if *method != Method::POST {
        return error(StatusCode::METHOD_NOT_ALLOWED, "POST required");
    }
    if !SIGN_INS
        .lock()
        .unwrap()
        .allowed(connection.peer.ip(), Instant::now())
    {
        return error(StatusCode::TOO_MANY_REQUESTS, "try again in one minute");
    }
    let text = |k: &str| data.get(k).and_then(Value::as_str).unwrap_or("");
    let username = text("username");
    let password = text("password");
    if sign_in(h, connection.peer.ip(), username, password).await {
        let remember = data.get("remember_me").is_some_and(|v| {
            v.as_bool()
                .unwrap_or_else(|| matches!(v.as_str(), Some("true" | "1" | "on")))
        });
        return issued(h, username.into(), remember, headers, connection, None).await;
    }
    error(StatusCode::UNAUTHORIZED, "invalid username or password")
}

pub(super) async fn refresh(
    h: &Shared,
    method: &Method,
    headers: &HeaderMap,
    connection: &Connection,
    data: &Value,
) -> Response {
    if *method != Method::POST {
        return error(StatusCode::METHOD_NOT_ALLOWED, "POST required");
    }
    let text = |k: &str| data.get(k).and_then(Value::as_str).unwrap_or("");
    let header_token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Refresh "))
        .map(str::to_owned);
    let cookie_token = header_token
        .is_none()
        .then(|| cookie(headers, "__Host-apollo_refresh"))
        .flatten();
    let from_cookie = cookie_token.is_some();
    let token = header_token
        .or(cookie_token)
        .unwrap_or_else(|| text("refresh_token").into());
    let previous = h.find_refresh_session(&token);
    // The browser sends the refresh cookie with any request to the console, so a refresh that
    // rests on it needs the page's CSRF token: the session's, or the anonymous one
    // `/api/csrf-token` hands a tab whose access cookie lapsed. A token sent in a header or the
    // body is a script's, which no other site can make the browser send.
    if from_cookie && !refresh_csrf_matches(headers, previous.as_ref().map(|s| s.csrf.as_str())) {
        return error(StatusCode::BAD_REQUEST, "CSRF token required");
    }
    match previous {
        Some(s) => {
            issued(
                h,
                s.username.clone(),
                s.remember_me,
                headers,
                connection,
                Some(s),
            )
            .await
        }
        None => error(StatusCode::UNAUTHORIZED, "refresh token expired"),
    }
}

/// Whether a cookie refresh carries the page's CSRF token: `session`'s, or the anonymous token in
/// `__Host-apollo_anon_csrf`.
fn refresh_csrf_matches(headers: &HeaderMap, session: Option<&str>) -> bool {
    let Some(got) = headers.get("X-CSRF-Token").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    !got.is_empty()
        && [
            session.map(str::to_owned),
            cookie(headers, "__Host-apollo_anon_csrf"),
        ]
        .into_iter()
        .flatten()
        .any(|expected| crypto::equal(expected.as_bytes(), got.as_bytes()))
}

pub(super) async fn logout(h: &Shared, method: &Method, headers: &HeaderMap) -> Response {
    if *method != Method::POST {
        return error(StatusCode::METHOD_NOT_ALLOWED, "POST required");
    }
    if let Some(token) = access(headers) {
        let host = h.clone();
        let saved = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let mut sessions = host.web_sessions.lock().unwrap();
            let mut next = sessions.clone();
            if let Some(key) = web_sessions::resolve_hash(&next, &token) {
                next.remove(&key);
            }
            host.save_web_sessions(&next)?;
            *sessions = next;
            Ok(())
        })
        .await
        .unwrap_or_else(|e| Err(e.into()));
        if let Err(e) = saved {
            return error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
        }
    }
    let mut r = Json(json!({"status":true})).into_response();
    for name in ["__Host-apollo_session", "__Host-apollo_refresh"] {
        r.headers_mut().append(
            header::SET_COOKIE,
            format!("{name}=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0")
                .parse()
                .unwrap(),
        );
    }
    r
}

pub(super) async fn csrf_token(
    h: &Shared,
    method: &Method,
    headers: &HeaderMap,
    connection: &Connection,
) -> Response {
    if *method != Method::GET {
        return error(StatusCode::METHOD_NOT_ALLOWED, "GET required");
    }
    let token = access(headers);
    let csrf = token
        .and_then(|t| {
            web_sessions::find(&h.web_sessions.lock().unwrap(), &t)
                .filter(|s| s.expires > Instant::now())
                .map(|s| s.csrf.clone())
        })
        .unwrap_or_default();
    if !csrf.is_empty() {
        return Json(json!({"status":true,"csrf_token":csrf,"token":csrf})).into_response();
    }
    let configured = h.credentials.read().unwrap().is_some();
    if configured
        && let Some((issued, Some(csrf))) = refresh_browser_with_csrf(h, headers, connection).await
    {
        let mut result =
            Json(json!({"status":true,"csrf_token":csrf,"token":csrf})).into_response();
        for value in issued.headers().get_all(header::SET_COOKIE) {
            result
                .headers_mut()
                .append(header::SET_COOKIE, value.clone());
        }
        return result;
    }
    let csrf = hex::encode(crypto::random::<32>());
    let mut result = Json(json!({"status":true,"csrf_token":csrf,"token":csrf})).into_response();
    result.headers_mut().insert(
        header::SET_COOKIE,
        format!("__Host-apollo_anon_csrf={csrf}; Path=/; HttpOnly; SameSite=Strict; Secure; Max-Age=3600")
            .parse()
            .unwrap(),
    );
    result
}

pub(super) fn list_sessions(h: &Shared, headers: &HeaderMap) -> Value {
    let sessions = h.web_sessions.lock().unwrap();
    let current = web_sessions::resolve_hash(&sessions, &access(headers).unwrap_or_default());
    let sessions: Vec<_> = sessions
        .iter()
        .filter(|(_, s)| s.refresh_expires > Instant::now())
        .map(|(token, s)| {
            let mut row = web_sessions::record(token, s);
            let object = row.as_object_mut().unwrap();
            object.remove("refresh_token_hash");
            object.remove("rotation_id");
            object.remove(web_sessions::SIGN_IN_ID);
            object.remove("hash");
            object.insert("id".into(), json!(token));
            object.insert(
                "current".into(),
                json!(
                    current
                        .as_ref()
                        .is_some_and(|current| crypto::equal(token.as_bytes(), current.as_bytes()))
                ),
            );
            row
        })
        .collect();
    json!({"status":true,"sessions":sessions})
}

pub(super) fn delete_session(h: &Shared, hash: &str) -> anyhow::Result<Value> {
    let mut sessions = h.web_sessions.lock().unwrap();
    let mut next = sessions.clone();
    next.retain(|token, _| !token.eq_ignore_ascii_case(hash));
    h.save_web_sessions(&next)?;
    *sessions = next;
    Ok(json!({"status":true,"deleted":true}))
}

fn save_new_password(
    h: &Shared,
    previous: Option<&Credentials>,
    new_username: String,
    new_password: &str,
    confirm_password: &str,
) -> anyhow::Result<Value> {
    if new_password != confirm_password {
        anyhow::bail!("password confirmation does not match");
    }
    if h.credentials.read().unwrap().as_ref() != previous {
        anyhow::bail!("credentials changed; please try again");
    }
    let c = Credentials::new(new_username, new_password)?;
    // Invalidate durable sessions and API tokens before changing
    // the password. A failed credential write may require another
    // login; it cannot resurrect what the previous password let in.
    let mut sessions = h.web_sessions.lock().unwrap();
    h.revoke_sign_ins()?;
    super::tokens::bump_generation();
    sessions.clear();
    h.save_credentials(&c)?;
    *h.credentials.write().unwrap() = Some(c);
    if let Some(previous) = previous {
        BASIC_CACHE.lock().unwrap().forget(previous);
    }
    Ok(json!({"status":true}))
}

/// HTTP handler for `POST /api/password`. Gates current-password PBKDF2 checks
/// behind [`SIGN_INS`] and [`SIGN_IN_VERIFY`] (returning `429` on lockout) so a
/// stolen session cookie cannot hammer parallel PBKDF2 verifications.
pub(super) async fn change_password_http(
    h: &Shared,
    connection: &Connection,
    data: &Value,
) -> Response {
    let text = |k: &str| data.get(k).and_then(Value::as_str).unwrap_or("");
    let previous = h.credentials.read().unwrap().clone();
    if let Some(stored) = previous.clone() {
        let peer = connection.peer.ip();
        if !SIGN_INS.lock().unwrap().allowed(peer, Instant::now()) {
            return error(StatusCode::TOO_MANY_REQUESTS, "try again in one minute");
        }
        let _verify = SIGN_IN_VERIFY.lock().await;
        if !SIGN_INS.lock().unwrap().allowed(peer, Instant::now()) {
            return error(StatusCode::TOO_MANY_REQUESTS, "try again in one minute");
        }
        let current_user = text("currentUsername").to_owned();
        let current_pass = text("currentPassword").to_owned();
        let verified =
            tokio::task::spawn_blocking(move || stored.verifies(&current_user, &current_pass))
                .await
                .unwrap_or(false);
        if !verified {
            SIGN_INS.lock().unwrap().failed(peer, Instant::now());
            return error(StatusCode::BAD_REQUEST, "current credentials do not match");
        }
        SIGN_INS.lock().unwrap().succeeded(peer);
    }
    let host = h.clone();
    let new_username = text("newUsername").to_owned();
    let new_password = text("newPassword").to_owned();
    let confirm_password = text("confirmNewPassword").to_owned();
    let saved = tokio::task::spawn_blocking(move || {
        save_new_password(
            &host,
            previous.as_ref(),
            new_username,
            &new_password,
            &confirm_password,
        )
    })
    .await
    .unwrap_or_else(|e| Err(e.into()));
    match saved {
        Ok(v) => Json(v).into_response(),
        Err(e) => error(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

#[cfg(test)]
pub(super) fn change_password(h: &Shared, data: &Value) -> anyhow::Result<Value> {
    let text = |k: &str| data.get(k).and_then(Value::as_str).unwrap_or("");
    let previous = h.credentials.read().unwrap().clone();
    if let Some(c) = &previous
        && !c.verifies(text("currentUsername"), text("currentPassword"))
    {
        anyhow::bail!("current credentials do not match");
    }
    save_new_password(
        h,
        previous.as_ref(),
        text("newUsername").into(),
        text("newPassword"),
        text("confirmNewPassword"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_stream::state::test_support::Fixture;

    fn bearer_headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        headers
    }

    fn saved_session_hashes(f: &Fixture) -> Vec<String> {
        let doc = butterpollo_session::state::load_json(&f.host.aliases_path, json!({})).unwrap();
        doc["root"]["session_tokens"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row["hash"].as_str().map(str::to_owned))
            .collect()
    }

    #[tokio::test]
    async fn web_session_last_seen_flush_does_not_resurrect_logged_out_session() {
        let f = Fixture::new();
        let (access_1, _, _, _) = f
            .host
            .new_web_session(
                "admin".into(),
                false,
                "UA1".into(),
                "127.0.0.1".into(),
                None,
            )
            .unwrap();
        let (access_2, _, _, _) = f
            .host
            .new_web_session(
                "admin".into(),
                false,
                "UA2".into(),
                "127.0.0.1".into(),
                None,
            )
            .unwrap();
        let hash_1 = web_sessions::hash(&access_1);
        let hash_2 = web_sessions::hash(&access_2);

        // Simulate step 1 of `authenticated` updating `last_seen` for session 1 before releasing
        // `web_sessions`, followed by a concurrent logout of session 1 before step 2 persists.
        let wall = web_sessions::now();
        let previous = wall.saturating_sub(600);
        {
            let mut sessions = f.host.web_sessions.lock().unwrap();
            sessions.get_mut(&hash_1).unwrap().last_seen = wall;
        }
        let res = logout(&f.host, &Method::POST, &bearer_headers(&access_1)).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert!(!f.host.web_sessions.lock().unwrap().contains_key(&hash_1));

        // Now the deferred `last_seen` flush runs: it must NOT resurrect session 1 on disk.
        persist_last_seen(&f.host, &hash_1, previous, wall).unwrap();
        let on_disk = saved_session_hashes(&f);
        assert!(
            !on_disk.contains(&hash_1),
            "logged-out session was resurrected on disk: {on_disk:?}"
        );
        assert!(on_disk.contains(&hash_2));

        // Conversely, if session 3 is created concurrently before session 2's `last_seen` flush
        // runs, persisting the live map keeps session 3 on disk too.
        {
            let mut sessions = f.host.web_sessions.lock().unwrap();
            sessions.get_mut(&hash_2).unwrap().last_seen = wall;
        }
        let (access_3, _, _, _) = f
            .host
            .new_web_session(
                "admin".into(),
                false,
                "UA3".into(),
                "127.0.0.1".into(),
                None,
            )
            .unwrap();
        let hash_3 = web_sessions::hash(&access_3);
        persist_last_seen(&f.host, &hash_2, previous, wall).unwrap();
        let on_disk = saved_session_hashes(&f);
        assert!(on_disk.contains(&hash_2));
        assert!(
            on_disk.contains(&hash_3),
            "concurrently created session was clobbered on disk: {on_disk:?}"
        );
    }

    #[tokio::test]
    async fn web_session_authenticated_reverts_last_seen_on_save_error() {
        let f = Fixture::new();
        let (access, _, _, _) = f
            .host
            .new_web_session("admin".into(), false, "UA".into(), "127.0.0.1".into(), None)
            .unwrap();
        let hash = web_sessions::hash(&access);
        let stale = web_sessions::now().saturating_sub(600);
        f.host
            .web_sessions
            .lock()
            .unwrap()
            .get_mut(&hash)
            .unwrap()
            .last_seen = stale;

        // Replace `aliases_path` with a directory so `save_web_sessions` fails cleanly.
        let _ = std::fs::remove_file(&f.host.aliases_path);
        std::fs::create_dir(&f.host.aliases_path).unwrap();

        assert!(authenticated(&f.host, &bearer_headers(&access), None).await);
        assert_eq!(
            f.host.web_sessions.lock().unwrap()[&hash].last_seen,
            stale,
            "failed last_seen persistence must revert last_seen so a later request retries"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn web_session_concurrent_authenticated_and_logout_never_resurrects() {
        let f = Fixture::new();
        for _ in 0..10 {
            let (access, _, _, _) = f
                .host
                .new_web_session("admin".into(), false, "UA".into(), "127.0.0.1".into(), None)
                .unwrap();
            let hash = web_sessions::hash(&access);
            f.host
                .web_sessions
                .lock()
                .unwrap()
                .get_mut(&hash)
                .unwrap()
                .last_seen = web_sessions::now().saturating_sub(600);

            let h1 = f.host.clone();
            let h2 = f.host.clone();
            let headers_auth = bearer_headers(&access);
            let headers_logout = bearer_headers(&access);
            let (auth_task, logout_task) = tokio::join!(
                tokio::spawn(async move { authenticated(&h1, &headers_auth, None).await }),
                tokio::spawn(async move { logout(&h2, &Method::POST, &headers_logout).await }),
            );
            auth_task.unwrap();
            assert_eq!(logout_task.unwrap().status(), StatusCode::OK);
            assert!(!f.host.web_sessions.lock().unwrap().contains_key(&hash));
            assert!(
                !saved_session_hashes(&f).contains(&hash),
                "logged-out session must never reappear on disk after concurrent authenticated()"
            );
        }
    }

    #[test]
    fn origin_allowed_rejects_dns_rebinding_and_malformed_host_authorities() {
        let headers_with = |host: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, host.parse().unwrap());
            headers
        };

        // Loopback, private LAN IPs, and this PC's hostname pass.
        for (host, origin) in [
            ("127.0.0.1:47990", "https://127.0.0.1:47990"),
            ("[::1]:47990", "https://[::1]:47990"),
            ("localhost:47990", "https://localhost:47990"),
            ("LOCALHOST:47990", "https://localhost:47990"),
            ("192.168.1.50:47990", "https://192.168.1.50:47990"),
            ("10.0.0.2:47990", "https://10.0.0.2:47990"),
            ("100.64.1.2:47990", "https://100.64.1.2:47990"),
            ("gaming-pc:47990", "https://gaming-pc:47990"),
            ("gaming-pc.local:47990", "https://gaming-pc.local:47990"),
            ("localhost", "https://localhost"),
            ("[::1]", "https://[::1]"),
        ] {
            assert!(
                origin_matches_host(&headers_with(host), origin, Some("GAMING-PC")),
                "expected {host} / {origin} to be allowed"
            );
        }

        // DNS-rebinding names, public IPs, wrong scheme/port, userinfo, paths, and whitespace fail.
        for (host, origin) in [
            ("evil.example:47990", "https://evil.example:47990"),
            (
                "localhost.evil.example:47990",
                "https://localhost.evil.example:47990",
            ),
            ("8.8.8.8:47990", "https://8.8.8.8:47990"),
            ("127.0.0.1:47990", "http://127.0.0.1:47990"),
            ("127.0.0.1:47990", "https://127.0.0.1:47991"),
            ("127.0.0.1:47990", "https://evil.example:47990"),
            ("user@127.0.0.1:47990", "https://user@127.0.0.1:47990"),
            ("127.0.0.1:47990/path", "https://127.0.0.1:47990/path"),
            ("127.0.0.1:", "https://127.0.0.1:"),
            ("127.0.0.1:0", "https://127.0.0.1:0"),
            ("127.0.0.1:047990", "https://127.0.0.1:047990"),
            (" 127.0.0.1:47990", "https:// 127.0.0.1:47990"),
            ("127.0.0.1:47990 ", "https://127.0.0.1:47990 "),
            ("other-pc.local:47990", "https://other-pc.local:47990"),
        ] {
            assert!(
                !origin_matches_host(&headers_with(host), origin, Some("GAMING-PC")),
                "expected {host} / {origin} to be rejected"
            );
        }

        // Multiple Host headers are rejected as ambiguous.
        let mut dup = headers_with("127.0.0.1:47990");
        dup.append(header::HOST, "evil.example:47990".parse().unwrap());
        assert!(!origin_matches_host(
            &dup,
            "https://127.0.0.1:47990",
            Some("GAMING-PC")
        ));

        // Explicitly configured csrf_allowed_origins still works.
        let f = Fixture::new();
        *f.host.config.write().unwrap() = butterpollo_config::config::Config::parse(
            "csrf_allowed_origins = [\"https://console.example\"]\n",
        )
        .unwrap();
        assert!(origin_allowed(
            &f.host,
            &headers_with("console.example"),
            "https://console.example"
        ));
        assert!(!origin_allowed(
            &f.host,
            &headers_with("evil.example"),
            "https://evil.example"
        ));

        // Public guest links allow matching HTTPS public IPs and DDNS hosts, while still
        // rejecting mismatched origins, plain HTTP, malformed authorities, and duplicate Host.
        for (host, origin) in [
            ("203.0.113.5:47991", "https://203.0.113.5:47991"),
            (
                "myhost.duckdns.org:47991",
                "https://myhost.duckdns.org:47991",
            ),
        ] {
            assert!(
                public_origin_allowed(&f.host, &headers_with(host), origin),
                "expected public guest {host} / {origin} to be allowed"
            );
        }
        for (host, origin) in [
            ("203.0.113.5:47991", "http://203.0.113.5:47991"),
            ("203.0.113.5:47991", "https://evil.example:47991"),
            ("user@203.0.113.5:47991", "https://user@203.0.113.5:47991"),
        ] {
            assert!(
                !public_origin_allowed(&f.host, &headers_with(host), origin),
                "expected invalid public guest {host} / {origin} to be rejected"
            );
        }
        assert!(!public_origin_allowed(
            &f.host,
            &dup,
            "https://127.0.0.1:47990"
        ));
    }

    #[tokio::test]
    async fn change_password_http_throttles_wrong_current_password_with_429() {
        let f = Fixture::new();
        let stored = Credentials::new("pw-user".into(), "right-pass").unwrap();
        f.host.save_credentials(&stored).unwrap();
        *f.host.credentials.write().unwrap() = Some(stored);
        let peer: std::net::IpAddr = "203.0.113.77".parse().unwrap();
        let mut conn = f.connection(true);
        conn.peer = std::net::SocketAddr::new(peer, 50000);
        let wrong = json!({
            "currentUsername": "pw-user",
            "currentPassword": "wrong",
            "newUsername": "pw-user",
            "newPassword": "new",
            "confirmNewPassword": "new",
        });
        // Pre-fill limiter to one below lockout so we do not run 10x 600k PBKDF2 rounds in tests.
        {
            let mut sign_ins = SIGN_INS.lock().unwrap();
            let now = Instant::now();
            for _ in 0..9 {
                sign_ins.failed(peer, now);
            }
        }
        let first = change_password_http(&f.host, &conn, &wrong).await;
        assert_eq!(first.status(), StatusCode::BAD_REQUEST);
        let locked = change_password_http(&f.host, &conn, &wrong).await;
        assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);
        SIGN_INS.lock().unwrap().succeeded(peer);
    }

    #[test]
    fn token_authenticated_tracks_generation_and_direct_mutations() {
        let f = Fixture::new();
        let stored = Credentials::new("tok-user".into(), "test-password-1").unwrap();
        f.host.save_credentials(&stored).unwrap();
        *f.host.credentials.write().unwrap() = Some(stored);

        let scope = auth::Scope {
            path: "/api/apps".into(),
            methods: vec!["GET".into()],
        };
        let (secret_1, token_1) = auth::issue(
            "tok-user".into(),
            vec![scope.clone()],
            &super::super::token_catalog(),
        )
        .unwrap();
        let (secret_2, token_2) = auth::issue(
            "tok-user".into(),
            vec![scope],
            &super::super::token_catalog(),
        )
        .unwrap();

        f.host.aliases.lock().unwrap()["root"]["api_tokens"] = json!([token_1]);
        assert!(token_authenticated(
            &f.host,
            &bearer_headers(&secret_1),
            "/api/apps",
            "GET"
        ));
        assert!(!token_authenticated(
            &f.host,
            &bearer_headers(&secret_2),
            "/api/apps",
            "GET"
        ));

        // Direct in-place replacement (same array length) still invalidates cache.
        f.host.aliases.lock().unwrap()["root"]["api_tokens"] = json!([token_2]);
        assert!(!token_authenticated(
            &f.host,
            &bearer_headers(&secret_1),
            "/api/apps",
            "GET"
        ));
        assert!(token_authenticated(
            &f.host,
            &bearer_headers(&secret_2),
            "/api/apps",
            "GET"
        ));

        // Revocation via tokens::revoke bumps generation and rejects token.
        super::super::tokens::revoke(&f.host, &token_2.hash).unwrap();
        assert!(!token_authenticated(
            &f.host,
            &bearer_headers(&secret_2),
            "/api/apps",
            "GET"
        ));
    }
}
