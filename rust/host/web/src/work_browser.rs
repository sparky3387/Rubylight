//! Browser Work on the separate public listener. No admin middleware,
//! streaming credentials, invite cookies or bearer tokens are consulted.
use super::{
    error,
    webrtc_routes::{GUEST_POLICY, app_file},
};
use axum::{
    Extension, Json, Router,
    extract::{
        DefaultBodyLimit, Request, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use butterpollo_stream::{
    state::Shared,
    tls::Connection,
    workstation::runtime::{BrowserCommand, access_path},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const PROTOCOL: &str = "rubylight.work.v1";
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(10);
const RATE_LIMIT_MAX_REQUESTS: u32 = 30;
const RATE_LIMIT_MAX_IPS: usize = 256;

#[derive(Clone, Copy)]
enum RateLimitKind {
    Auth,
    Signal,
}

struct RateBucket {
    window_start: Instant,
    count: u32,
}

#[derive(Default)]
struct RateLimiter {
    buckets: HashMap<IpAddr, RateBucket>,
}

fn rate_limit_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let o = v6.octets();
            IpAddr::V6(Ipv6Addr::from([
                o[0], o[1], o[2], o[3], o[4], o[5], o[6], o[7], 0, 0, 0, 0, 0, 0, 0, 0,
            ]))
        }
        v4 => v4,
    }
}

impl RateLimiter {
    fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        let key = rate_limit_key(ip);
        if let Some(bucket) = self.buckets.get_mut(&key) {
            if now.saturating_duration_since(bucket.window_start) >= RATE_LIMIT_WINDOW {
                bucket.window_start = now;
                bucket.count = 1;
                return true;
            }
            if bucket.count >= RATE_LIMIT_MAX_REQUESTS {
                return false;
            }
            bucket.count += 1;
            return true;
        }
        if self.buckets.len() >= RATE_LIMIT_MAX_IPS {
            self.buckets
                .retain(|_, b| now.saturating_duration_since(b.window_start) < RATE_LIMIT_WINDOW);
            if self.buckets.len() >= RATE_LIMIT_MAX_IPS
                && let Some(victim) = self
                    .buckets
                    .iter()
                    .min_by_key(|(_, b)| {
                        (b.count >= RATE_LIMIT_MAX_REQUESTS, b.count, b.window_start)
                    })
                    .map(|(k, _)| *k)
            {
                self.buckets.remove(&victim);
            }
        }
        self.buckets.insert(
            key,
            RateBucket {
                window_start: now,
                count: 1,
            },
        );
        true
    }
}

#[derive(Default)]
struct RateLimiters {
    auth: RateLimiter,
    signal: RateLimiter,
}

impl RateLimiters {
    fn allow(&mut self, kind: RateLimitKind, ip: IpAddr, now: Instant) -> bool {
        match kind {
            RateLimitKind::Auth => self.auth.allow(ip, now),
            RateLimitKind::Signal => self.signal.allow(ip, now),
        }
    }
}

fn check_rate_limit(kind: RateLimitKind, ip: IpAddr) -> bool {
    static LIMITERS: OnceLock<Mutex<RateLimiters>> = OnceLock::new();
    let limiters = LIMITERS.get_or_init(|| Mutex::new(RateLimiters::default()));
    limiters
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .allow(kind, ip, Instant::now())
}

fn rate_limited() -> Response {
    error(StatusCode::TOO_MANY_REQUESTS, "Too many requests.")
}
pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/work", get(page))
        .route("/work/", get(page))
        .route("/work/auth", post(auth))
        .route("/work/signal", get(signal))
        .route("/work/{*path}", get(page))
        .layer(DefaultBodyLimit::max(4096))
        .layer(middleware::from_fn(boundary))
}
fn denied() -> Response {
    error(StatusCode::FORBIDDEN, "Workstation authorization required.")
}
fn parse_port(raw: &str) -> Option<u16> {
    if raw.is_empty() || raw.starts_with('0') || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u16>().ok()
}

fn normalize_host(raw: &str) -> Option<String> {
    if raw.is_empty()
        || !raw.is_ascii()
        || raw.bytes().any(|b| {
            b <= 0x20 || b == 0x7f || matches!(b, b'/' | b'\\' | b'?' | b'#' | b'@' | b'%')
        })
    {
        return None;
    }
    let (host, port) = if let Some(rest) = raw.strip_prefix('[') {
        let (addr, after) = rest.split_once(']')?;
        let ipv6 = addr.parse::<Ipv6Addr>().ok()?;
        let port = match after {
            "" => None,
            _ => Some(parse_port(after.strip_prefix(':')?)?),
        };
        (format!("[{ipv6}]"), port)
    } else {
        if raw.contains(['[', ']']) {
            return None;
        }
        let (host, port) = match raw.split_once(':') {
            Some((h, p)) => {
                if p.contains(':') {
                    return None;
                }
                (h, Some(parse_port(p)?))
            }
            None => (raw, None),
        };
        if host.is_empty() || host.len() > 253 || host.starts_with('.') {
            return None;
        }
        let normalized = if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            host.parse::<Ipv4Addr>().ok()?.to_string()
        } else {
            let trimmed = host.strip_suffix('.').unwrap_or(host);
            if trimmed.is_empty()
                || !trimmed.split('.').all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
            {
                return None;
            }
            host.to_ascii_lowercase()
        };
        (normalized, port)
    };
    match port {
        None | Some(443) => Some(host),
        Some(port) => Some(format!("{host}:{port}")),
    }
}

fn origin_matches_host(host: &str, origin: &str) -> bool {
    let Some(normalized_host) = normalize_host(host) else {
        return false;
    };
    let Some(scheme) = origin.as_bytes().get(..8) else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case(b"https://") {
        return false;
    }
    normalize_host(&origin[8..]).as_deref() == Some(normalized_host.as_str())
}

async fn boundary(mut request: Request, next: Next) -> Response {
    // Browsers send the Console's host cookies to every port. Work uses
    // only its own single-use grants, even on a same-host navigation.
    request.headers_mut().remove(header::COOKIE);
    let Some(c) = request.extensions().get::<Connection>() else {
        return denied();
    };
    let headers = request.headers();
    if !c.tls
        || c.second_screen
        || request.uri().query().is_some()
        || headers.contains_key(header::AUTHORIZATION)
    {
        return denied();
    }
    if matches!(request.uri().path(), "/work/auth" | "/work/signal") {
        let mut host_values = headers.get_all(header::HOST).iter();
        let (Some(host), None) = (host_values.next(), host_values.next()) else {
            return denied();
        };
        let Ok(host) = host.to_str() else {
            return denied();
        };
        let mut origin_values = headers.get_all(header::ORIGIN).iter();
        let (Some(origin), None) = (origin_values.next(), origin_values.next()) else {
            return denied();
        };
        let Ok(origin) = origin.to_str() else {
            return denied();
        };
        if !origin_matches_host(host, origin) {
            return denied();
        }
    }
    next.run(request).await
}
async fn page(State(h): State<Shared>, method: Method, uri: Uri) -> Response {
    let root = h.assets.join("work");
    let path = uri
        .path()
        .strip_prefix("/work")
        .unwrap_or_default()
        .to_owned();
    tokio::task::spawn_blocking(move || {
        if !root.join("index.html").is_file() {
            return StatusCode::NOT_FOUND.into_response();
        }
        app_file(&root, &method, &path, GUEST_POLICY)
    })
    .await
    .unwrap_or_else(|_| denied())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    code: String,
    device_name: String,
    requested_role: Role,
}
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    Controller,
    Viewer,
}
async fn run(h: &Shared, command: BrowserCommand) -> Option<Value> {
    let h = h.clone();
    tokio::task::spawn_blocking(move || h.work_runtime.get()?.browser(&h, command).ok())
        .await
        .ok()?
}
async fn auth(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    request: Request,
) -> Response {
    if !check_rate_limit(RateLimitKind::Auth, c.peer.ip()) {
        return rate_limited();
    }
    if h.work_runtime.get().is_none() {
        return denied();
    }
    let Ok(Json(body)) =
        <Json<Exchange> as axum::extract::FromRequest<()>>::from_request(request, &()).await
    else {
        return denied();
    };
    let cmd = BrowserCommand::Exchange {
        code: body.code,
        name: body.device_name,
        path: access_path(c.peer),
        control: matches!(body.requested_role, Role::Controller),
    };
    match run(&h, cmd).await {
        Some(data) => Json(data).into_response(),
        None => denied(),
    }
}
async fn signal(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    request: Request,
) -> Response {
    use axum::extract::FromRequestParts;
    if !check_rate_limit(RateLimitKind::Signal, c.peer.ip()) {
        return rate_limited();
    }
    if h.work_runtime.get().is_none()
        || request
            .headers()
            .get(header::SEC_WEBSOCKET_PROTOCOL)
            .is_none_or(|v| v != PROTOCOL)
    {
        return denied();
    }
    let (mut parts, _) = request.into_parts();
    let Ok(ws) = WebSocketUpgrade::from_request_parts(&mut parts, &()).await else {
        return denied();
    };
    ws.protocols([PROTOCOL])
        .max_message_size(65536)
        .max_frame_size(65536)
        .on_upgrade(move |socket| session(h, c, socket))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Authenticate {
    version: u32,
    #[serde(rename = "type")]
    kind: String,
    grant_token: String,
    generation: u64,
    role: Role,
}
async fn send(ws: &mut WebSocket, mut body: Value) -> bool {
    if body.is_null() {
        return true;
    }
    let Some(fields) = body.as_object_mut() else {
        return false;
    };
    fields.insert("version".into(), 2.into());
    matches!(
        tokio::time::timeout(
            Duration::from_secs(3),
            ws.send(Message::Text(body.to_string().into()))
        )
        .await,
        Ok(Ok(()))
    )
}
async fn session(h: Shared, c: Connection, mut ws: WebSocket) {
    let Some(runtime) = h.work_runtime.get() else {
        return;
    };
    let mut changes = runtime.subscribe();
    let Ok(Some(Ok(Message::Text(msg)))) =
        tokio::time::timeout(Duration::from_secs(8), ws.recv()).await
    else {
        return;
    };
    let Ok(a) = serde_json::from_str::<Authenticate>(&msg) else {
        return;
    };
    if a.version != 2 || a.kind != "work-authenticate" {
        return;
    }
    let Some(auth) = run(
        &h,
        BrowserCommand::Authenticate {
            token: a.grant_token,
            generation: a.generation,
            path: access_path(c.peer),
            control: matches!(a.role, Role::Controller),
        },
    )
    .await
    else {
        return;
    };
    let Some(visit) = auth["visit"].as_u64() else {
        return;
    };
    if send(&mut ws, auth).await {
        loop {
            let (command, notify) = tokio::select! {
                changed=changes.changed()=>{if changed.is_err(){break}(BrowserCommand::Check(visit),true)}
                _=tokio::time::sleep(Duration::from_secs(1))=>(BrowserCommand::Check(visit),false),
                msg=ws.recv()=>{
                    let Some(Ok(msg))=msg else{break};
                    match msg{
                        Message::Text(text)=>{
                            let Ok(message)=serde_json::from_str::<Value>(&text) else{break};
                            if message["version"]!=2{break}
                            (BrowserCommand::Message{visit,message},true)
                        }
                        Message::Ping(_)|Message::Pong(_)=>continue,
                        _=>break,
                    }
                }
            };
            let Some(response) = run(&h, command).await else {
                break;
            };
            if notify && !send(&mut ws, response).await {
                break;
            }
        }
    }
    let _ = run(&h, BrowserCommand::Close(visit)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limiter_bounds_per_ip_requests_and_evicts_oldest() {
        let mut limiter = RateLimiter::default();
        let start = Instant::now();
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        for _ in 0..RATE_LIMIT_MAX_REQUESTS {
            assert!(limiter.allow(ip, start));
        }
        assert!(!limiter.allow(ip, start + Duration::from_secs(1)));
        assert!(limiter.allow(ip, start + RATE_LIMIT_WINDOW));

        let mut capped = RateLimiter::default();
        for i in 0..(RATE_LIMIT_MAX_IPS as u32 + 20) {
            let addr = IpAddr::V4(Ipv4Addr::new(
                192,
                0,
                ((i >> 8) & 0xff) as u8,
                (i & 0xff) as u8,
            ));
            assert!(capped.allow(addr, start + Duration::from_millis(u64::from(i))));
        }
        assert!(capped.buckets.len() <= RATE_LIMIT_MAX_IPS);
    }

    #[test]
    fn rate_limiters_isolate_auth_and_signal_buckets() {
        let mut limiters = RateLimiters::default();
        let start = Instant::now();
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        for _ in 0..RATE_LIMIT_MAX_REQUESTS {
            assert!(limiters.allow(RateLimitKind::Signal, ip, start));
        }
        assert!(!limiters.allow(RateLimitKind::Signal, ip, start));
        assert!(limiters.allow(RateLimitKind::Auth, ip, start));
        for _ in 1..RATE_LIMIT_MAX_REQUESTS {
            assert!(limiters.allow(RateLimitKind::Auth, ip, start));
        }
        assert!(!limiters.allow(RateLimitKind::Auth, ip, start));
        assert!(limiters.allow(RateLimitKind::Signal, ip, start + RATE_LIMIT_WINDOW));
        assert!(limiters.allow(RateLimitKind::Auth, ip, start + RATE_LIMIT_WINDOW));
    }

    #[test]
    fn origin_check_normalizes_case_and_default_https_port() {
        assert!(origin_matches_host(
            "Example.COM:47990",
            "HTTPS://example.com:47990"
        ));
        assert!(origin_matches_host(
            "example.com",
            "https://EXAMPLE.COM:443"
        ));
        assert!(origin_matches_host(
            "EXAMPLE.COM:443",
            "https://example.com"
        ));
        assert!(origin_matches_host(
            "[2001:DB8::1]:47990",
            "https://[2001:db8::1]:47990"
        ));
        assert!(origin_matches_host("[::1]", "https://[::1]:443"));
        assert!(origin_matches_host(
            "127.0.0.1:47990",
            "https://127.0.0.1:47990"
        ));
        assert!(!origin_matches_host(
            "example.com:8443",
            "https://example.com:47990"
        ));
        assert!(!origin_matches_host(
            "example.com:8443",
            "https://example.com"
        ));
        assert!(!origin_matches_host("example.com", "http://example.com"));
        assert!(!origin_matches_host("example.com", "https://evil.example"));
    }

    #[test]
    fn origin_check_rejects_invalid_hosts_and_origins() {
        for bad_host in [
            "",
            " example.com",
            "example.com ",
            "example.com\t:443",
            "example.com/path",
            "example.com?a=1",
            "example.com#frag",
            "user@example.com",
            "example.com:0",
            "example.com:0443",
            "example.com:65536",
            "example.com:",
            "::1",
            "[::1]extra",
            "999.0.0.1",
            "127.1",
            "bad_host",
            "foo..bar",
            "-bad.example",
        ] {
            let matching_origin = format!("https://{bad_host}");
            assert!(
                !origin_matches_host(bad_host, &matching_origin),
                "host must be rejected: {bad_host:?}"
            );
        }
        assert!(!origin_matches_host("example.com", "null"));
        assert!(!origin_matches_host("example.com", "https://"));
        assert!(!origin_matches_host(
            "example.com",
            "https://example.com/work"
        ));
        assert!(!origin_matches_host(
            "example.com",
            "https://user@example.com"
        ));
        assert!(!origin_matches_host("example.com", "https://example.com "));
    }

    #[test]
    fn rate_limiter_buckets_ipv6_by_64_and_preserves_limited_buckets() {
        let now = Instant::now();
        let mut limiter = RateLimiter::default();
        let limited_v6 = IpAddr::V6("2001:db8:abcd:1::1".parse().unwrap());
        for _ in 0..RATE_LIMIT_MAX_REQUESTS {
            assert!(limiter.allow(limited_v6, now));
        }
        // A different interface ID in the same /64 shares the exhausted bucket.
        let same_slash_64 = IpAddr::V6("2001:db8:abcd:1::ffff".parse().unwrap());
        assert!(!limiter.allow(same_slash_64, now));

        // Flooding with fresh IPv4 addresses must not evict the actively rate-limited /64.
        for i in 1..=(RATE_LIMIT_MAX_IPS + 32) {
            let ip = IpAddr::V4(Ipv4Addr::new(
                10,
                ((i >> 16) & 0xff) as u8,
                ((i >> 8) & 0xff) as u8,
                (i & 0xff) as u8,
            ));
            assert!(limiter.allow(ip, now));
        }
        assert!(!limiter.allow(limited_v6, now));
    }
}
