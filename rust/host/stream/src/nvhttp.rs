//! GameStream/Moonlight HTTP and HTTPS API routing, pairing, serverinfo, and app launch handlers.

use crate::{
    state::{AppStop, Launch, PendingPin, Session, Sessions, Shared},
    tls::Connection,
};
use anyhow::{Context, Result, bail, ensure};
#[cfg(not(any(test, feature = "test-support")))]
use butterpollo_win_display::display::virtual_display_available;
#[cfg(not(any(test, feature = "test-support")))]
use butterpollo_win_io::process::ensure_streaming_session as ensure_windows_streaming_session;
#[cfg(any(test, feature = "test-support"))]
use test_support::ensure_streaming_session as ensure_windows_streaming_session;
#[cfg(any(test, feature = "test-support"))]
fn virtual_display_available() -> bool {
    false
}
// Tests never touch the clipboard of the PC running them: they get the fake
// in parity_tests.
use axum::{
    Extension, Router,
    body::Bytes,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use butterpollo_config::config::Config;
use butterpollo_crypto::{crypto, pairing::Pairing};
use butterpollo_session::{
    remote::{self, Control},
    session::{Role, Transport},
    state::{App, Client, device_uuid},
};
#[cfg(not(any(test, feature = "test-support")))]
use butterpollo_win_io::clipboard;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ops::ControlFlow,
    sync::Mutex,
    time::{Duration, Instant},
};
#[cfg(any(test, feature = "test-support"))]
pub use test_support::clipboard;

mod clipboard_route;
pub(crate) mod launch;
pub(crate) mod launch_steps;
#[cfg(any(test, feature = "test-support"))]
pub mod pairing;
#[cfg(not(any(test, feature = "test-support")))]
mod pairing;
pub(crate) mod pake;
mod probe;
mod quit;
mod serverinfo;

use clipboard_route::*;
#[cfg(any(test, feature = "test-support"))]
pub use clipboard_route::{
    ClipboardType, IMAGE_TURNS, ImageTurns, RefusalLog, UNPAIRED_REFUSAL_LOG_INTERVAL,
    UNPAIRED_REFUSAL_LOG_PEERS, clipboard_client, clipboard_write,
};
use launch::*;
pub use launch::{WebRtcLaunch, WebRtcLaunchError, check_streaming_session, launch_webrtc};
#[cfg(any(test, feature = "test-support"))]
pub use launch::{keep_background_sound_off_the_pc, start};
use launch_steps::*;
pub use launch_steps::{
    NOTHING_TO_RESUME, RESUME_GAME_CHANGED, STILL_CLOSING, WEBRTC_HELD_BY_OTHER,
    check_background_mode,
};
#[cfg(any(test, feature = "test-support"))]
pub use launch_steps::{
    build_launch, build_launch_session, launch_response, resolve_launch_app,
    validate_background_launch, validate_launch_client, validate_launch_request,
};
#[cfg(any(test, feature = "test-support"))]
pub use pairing::pairing_id;
use pairing::*;
use probe::*;
use quit::*;
pub use quit::{
    StopStreams, quit_nucleus_stream, same_device, stop_streams, stop_streams_for,
    terminate_refused,
};
pub use serverinfo::ServerInfoCache;
#[cfg(any(test, feature = "test-support"))]
pub use serverinfo::serverinfo_response;
use serverinfo::*;

pub type Args = HashMap<String, String>;
/// How long discovery and launches wait for the startup encoder probe. Its
/// standard codecs took 0.6–1.3 s to publish on test PCs; five seconds also
/// cover a driver still starting with Windows. A probe stuck longer keeps
/// each request for no more than that, where 2.2.1 waited ten seconds.
const STARTUP_CODEC_WAIT: Duration = Duration::from_secs(5);
#[cfg(test)]
mod bandwidth_probe_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[derive(Debug)]
struct LaunchFailure(u16, &'static str);
impl std::fmt::Display for LaunchFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.1)
    }
}
impl std::error::Error for LaunchFailure {}
pub const APPLICATION_NOT_FOUND: &str = "application not found";
pub(crate) fn wait_for_teardown(
    sessions: &Mutex<Sessions>,
    ids: &[String],
    timeout: Duration,
) -> bool {
    let started = Instant::now();
    loop {
        {
            let sessions = sessions.lock().unwrap();
            let active = ids.iter().any(|id| sessions.active.contains_key(id));
            if !active && !ids.iter().any(|id| sessions.teardown.contains_key(id)) {
                return true;
            }
            if started.elapsed() >= timeout {
                for id in ids {
                    if let Some(since) = sessions.teardown.get(id) {
                        tracing::warn!(session = %id, teardown_seconds = since.elapsed().as_secs_f64(), "session teardown exceeded the launch wait");
                    } else if sessions.active.contains_key(id) {
                        tracing::warn!(session = %id, waited_seconds = started.elapsed().as_secs_f64(), "session worker has not stopped within the launch wait");
                    }
                }
                return false;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
pub fn remote_owner(h: &Shared, client: &str) -> butterpollo_session::remote::Owner {
    use butterpollo_session::remote::Owner;
    if h.monitors.lock().unwrap().contains_key(client) {
        return Owner::Monitor;
    }
    let sessions = h.sessions.lock().unwrap();
    if sessions
        .pending
        .values()
        .any(|s| s.client.uuid == client && s.role == Role::RemoteMonitor)
        || sessions.active.values().any(|s| {
            !s.stopping() && s.launch.client.uuid == client && s.launch.role == Role::RemoteMonitor
        })
    {
        Owner::Monitor
    } else if sessions
        .pending
        .values()
        // Microphone only holds no remote input: the device's game stays its own.
        .any(|s| s.client.uuid == client && s.role == Role::InputOnly && !s.mic_only())
        || sessions.active.values().any(|s| {
            !s.stopping()
                && s.launch.client.uuid == client
                && s.launch.role == Role::InputOnly
                && !s.launch.mic_only()
        })
    {
        Owner::Input
    } else {
        Owner::None
    }
}
fn remote_game(h: &Shared) -> Option<butterpollo_session::remote::Game> {
    let (id, name, owner, generation) = h.current_app.lock().unwrap().as_ref().map(|app| {
        (
            app.id,
            app.name.clone(),
            app.owner.clone(),
            app.generation.clone(),
        )
    })?;
    let uuid = h
        .apps
        .read()
        .unwrap()
        .iter()
        .find(|app| app.id() == id)
        .and_then(|app| app.extra.get("uuid"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned();
    Some(butterpollo_session::remote::Game {
        app: butterpollo_session::remote::Entry {
            id,
            title: name,
            uuid,
            art_version: id.to_string(),
            ..Default::default()
        },
        owner,
        generation,
    })
}
fn is_xml10_char(c: char) -> bool {
    matches!(
        c as u32,
        0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if is_xml10_char(c) => out.push(c),
            _ => {}
        }
    }
    out
}
pub fn xml(code: u16, fields: &[(&str, String)], error: Option<String>) -> Response {
    let mut s = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><root status_code=\"{code}\"");
    if let Some(error) = error {
        s.push_str(&format!(" status_message=\"{}\"", escape(&error)));
    }
    s.push('>');
    for (k, v) in fields {
        s.push_str(&format!("<{k}>{}</{k}>", escape(v)));
    }
    s.push_str("</root>");
    (
        [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
        s,
    )
        .into_response()
}
pub fn authenticated(h: &Shared, connection: &Connection, permission: u32) -> Result<Client> {
    if !connection.tls {
        bail!("TLS client authentication required");
    }
    let der = connection
        .certificate
        .as_deref()
        .context("client certificate required")?;
    let state = h.paired.read().unwrap();
    let c = state
        .client_by_certificate(der)
        .context("client is not paired or is disabled")?;
    if !c.allows(permission) {
        let permission = match permission {
            0x0100_0000 => "List applications",
            0x0200_0000 => "View streams",
            0x0400_0000 => "Launch applications",
            _ => "the requested operation",
        };
        bail!("client permission denied: enable {permission} for this device in the host console");
    }
    crate::wake::note_client_request(h);
    Ok(as_requested(c.clone(), connection))
}
/// The paired device as this request's sender: its second screen when the request says so
/// ([`Connection::second_screen`]), so a request about a stream reaches that screen's stream.
/// The device's own pairing, permissions and settings are the same either way.
pub fn as_requested(client: Client, connection: &Connection) -> Client {
    if connection.second_screen {
        client.second_screen()
    } else {
        client
    }
}
/// Request parameter of Nightjar's Dual screen mode: `1` on every HTTPS request of a device's
/// second screen, its `/launch` and `/resume` included.
const SECOND_SCREEN: &str = "rlSecondScreen";
fn second_screen_query(query: Option<&str>) -> bool {
    query.is_some_and(|query| {
        url::form_urlencoded::parse(query.as_bytes())
            .any(|(key, value)| key == SECOND_SCREEN && value == "1")
    })
}
/// Marks the request of a device's second screen on its [`Connection`], before any handler
/// resolves the sender.
async fn mark_second_screen(mut request: axum::extract::Request) -> axum::extract::Request {
    let second_screen = second_screen_query(request.uri().query());
    if let Some(connection) = request.extensions_mut().get_mut::<Connection>() {
        connection.second_screen = second_screen;
    }
    request
}
/// Ends every session of a paired device, its second screen's too: an unpaired or turned off
/// device keeps neither streaming.
pub fn end_device(h: &Shared, device: &str) {
    h.stop_launch(|launching| same_device(launching, device));
    let device = butterpollo_session::state::device_uuid(device);
    for uuid in [
        device.to_owned(),
        butterpollo_session::state::second_screen_uuid(device),
    ] {
        let canceled = h.sessions.lock().unwrap().request_stop(Some(&uuid));
        drop(canceled);
        crate::remote_display::disconnect(h, Some(&uuid));
    }
}
/// Ends every session and in-flight launch of all paired devices (called on unpair-all).
pub fn end_all_devices(h: &Shared) {
    h.stop_launch(|_| true);
    let canceled = h.sessions.lock().unwrap().request_stop(None);
    drop(canceled);
    crate::remote_display::disconnect(h, None);
}
/// Releases what an unpaired or turned off device held — guest places, parked controllers,
/// Radeon settings, game files, and Internet Play rendezvous entries — for both of its screens.
pub fn release_device(h: &Shared, device: &str) {
    let device = butterpollo_session::state::device_uuid(device);
    h.device_guests.remove_device(h, device);
    for uuid in [
        device.to_owned(),
        butterpollo_session::state::second_screen_uuid(device),
    ] {
        h.controller_sessions.unplug_device(&uuid);
        h.radeon.release_device(&uuid);
        h.game_files.release_device(&h.directory, &uuid);
        crate::stream::clipboard_blobs::CLIPBOARD_BLOBS.release_device(&uuid);
    }
    crate::internet_play::refresh(h);
}
/// Releases guest places, parked controllers, Radeon settings, game files, and Internet Play
/// rendezvous entries for all devices (called on unpair-all).
pub fn release_all_devices(h: &Shared) {
    h.device_guests.remove_all(h);
    h.controller_sessions.unplug_all();
    h.radeon.release_all();
    h.game_files.release_all(&h.directory);
    crate::stream::clipboard_blobs::CLIPBOARD_BLOBS.release_all();
    crate::internet_play::refresh(h);
}
/// Watching a stream needs the view or the launch permission, as in
/// Vibepollo: a device that may launch a game may also resume it.
pub const VIEW: u32 = (1 << 25) | (1 << 26);
pub fn authenticated_viewer(h: &Shared, connection: &Connection) -> Result<Client> {
    let client = authenticated(h, connection, 0)?;
    if client.perm & VIEW == 0 {
        bail!(
            "client permission denied: enable View streams or Launch applications for this device in the host console"
        );
    }
    Ok(client)
}
fn stream_key_id(value: &str) -> Result<u32> {
    // Android sends Java's signed random int; desktop clients can send the
    // same 32 bits as an unsigned decimal. Both forms describe the same IV.
    value
        .parse::<u32>()
        .or_else(|_| value.parse::<i32>().map(|id| id as u32))
        .context("stream key ID must be a signed or unsigned 32-bit decimal integer")
}
pub fn router(h: Shared, https: bool) -> Router {
    router_with(h, https, None)
}

pub fn router_with(h: Shared, https: bool, extra: Option<Router<Shared>>) -> Router {
    let r = Router::new()
        .route("/serverinfo", get(serverinfo))
        .route("/pair", get(pair).post(pair))
        .route("/pair/", get(pair).post(pair))
        // Plain HTTP answers too, but only HTTPS can identify a client.
        .route("/unpair", get(unpair).post(unpair));
    let r = if https {
        let r = r
            .route("/applist", get(applist))
            .route("/launch", get(launch))
            .route("/resume", get(resume))
            .route("/cancel", get(cancel))
            .route("/appasset", get(appasset))
            .route("/bitrate", get(bitrate))
            .route("/api/abr/capabilities", get(abr))
            .route("/api/hardware-metrics", get(hardware_metrics))
            .route("/api/network-path", get(network_path))
            .route(crate::internet_play::ROUTE, get(internet_play))
            .route("/pyrowave-bandwidth-probe", get(pyrowave_bandwidth))
            .route(
                butterpollo_media_policy::bandwidth_probe::ROUTE,
                get(bandwidth_probe),
            )
            .route("/pyrowave-udp-probe", get(pyrowave_udp_probe))
            // An image may be larger than the 1 MiB below: `clipboard_write`
            // sets the limit for each type.
            .route(
                "/actions/clipboard",
                get(clipboard_read).merge(
                    axum::routing::post(clipboard_write)
                        .layer(axum::extract::DefaultBodyLimit::disable()),
                ),
            )
            // Out-of-band clipboard blobs (>60 KiB PNGs / large file manifests) and
            // bidirectional OS clipboard file transfer routes (paired TLS only).
            .route(
                "/api/v1/clipboard/blob",
                axum::routing::post(clipboard_blob_upload)
                    .layer(axum::extract::DefaultBodyLimit::disable()),
            )
            .route("/api/v1/clipboard/blob/{id}", get(clipboard_blob_download))
            .route(
                "/api/v1/file-transfer/{id}/{index}",
                get(file_transfer_download),
            )
            .route(
                "/api/v1/file-transfer/chunk/{ticket}",
                axum::routing::post(file_transfer_chunk_upload)
                    .layer(axum::extract::DefaultBodyLimit::disable()),
            )
            // Sleep PC, as Vibepollo serves it. Every method reaches the
            // sleep route, which refuses all but POST in its own format.
            .route("/power-actions/v1", get(crate::power_action::capabilities))
            .route(
                "/power-actions/v1/sleep",
                axum::routing::any(crate::power_action::sleep),
            )
            .route(
                rubylight_protocol::session_cipher::PAKE_START_PATH,
                axum::routing::post(pake::pake_start),
            )
            .route(
                rubylight_protocol::session_cipher::PAKE_FINISH_PATH,
                axum::routing::post(pake::pake_finish),
            );
        if let Some(extra) = extra {
            r.merge(extra)
        } else {
            r
        }
    } else {
        r
    };
    r.layer(axum::middleware::map_request(mark_second_screen))
        .layer(axum::extract::DefaultBodyLimit::max(1024 * 1024))
        .with_state(h)
}
async fn applist(
    State(h): State<Shared>,
    Extension(connection): Extension<Connection>,
) -> Response {
    let client = match authenticated(&h, &connection, 0) {
        Ok(c) => c,
        Err(e) => return xml(401, &[], Some(e.to_string())),
    };
    if !client.allows(1 << 24) {
        // As in Vibepollo: one entry that tells the user what to change.
        return ([(header::CONTENT_TYPE, "application/xml")], "<?xml version=\"1.0\"?><root status_code=\"200\"><App><IsHdrSupported>0</IsHdrSupported><AppTitle>Permission denied - enable &quot;List applications&quot; for this device in the host's Web UI</AppTitle><UUID></UUID><IDX>0</IDX><ID>114514</ID></App></root>").into_response();
    }
    h.request_codec_probe();
    h.wait_for_startup_codecs(STARTUP_CODEC_WAIT).await;
    // ApolloSync or MoonDeckBuddy may have changed apps.json since the last list.
    let reloading = h.clone();
    if let Err(error) = tokio::task::spawn_blocking(move || reloading.reload_apps()).await {
        tracing::warn!(%error, "reloading the app library failed");
    }
    let apps = h.apps.read().unwrap().clone();
    let config = h.config.read().unwrap().clone();
    // The co-op entries follow the user's apps; reading Nucleus Co-op's
    // handlers and games touches files.
    let coop = {
        let (h, apps) = (h.clone(), apps.clone());
        let configured = crate::nucleus::configured(&config);
        match tokio::task::spawn_blocking(move || h.nucleus.entries(&apps, &configured)).await {
            Ok(coop) => coop,
            // The user's apps still list; only the co-op entries are missing.
            Err(error) => {
                tracing::error!(%error, "Co-op helper: the co-op entries did not load");
                Vec::new()
            }
        }
    };
    let configured = apps
        .iter()
        .map(|app| remote::Entry {
            id: app.id(),
            title: app.name.clone(),
            index: 0,
            uuid: app
                .extra
                .get("uuid")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .into(),
            art_version: app.id().to_string(),
        })
        .chain(coop.iter().map(|coop| remote::Entry {
            id: coop.id(),
            title: coop.entry.name.clone(),
            index: 0,
            uuid: String::new(),
            art_version: coop.id().to_string(),
        }))
        .enumerate()
        .map(|(index, entry)| remote::Entry { index, ..entry })
        .collect();
    let game = remote_game(&h);
    let projection = remote::project(
        &client.uuid,
        remote_owner(&h, &client.uuid),
        game.as_ref(),
        config.boolean("enable_input_only_mode", false),
        configured,
    );
    let entries: Vec<_> = projection
        .entries
        .into_iter()
        .filter(|entry| {
            let permission = match remote::identify(entry.id, &entry.uuid) {
                Some(Control::Resume | Control::RunningGame) => VIEW,
                Some(_) => 1 << 26,
                None => 1 << 24,
            };
            client.perm & permission != 0
        })
        .collect();
    let hdr = u8::from(
        h.codecs.load(std::sync::atomic::Ordering::Acquire)
            & (0x200 | 0x20000 | 0x2000000 | 0x4000000)
            != 0,
    );
    let mut s = "<?xml version=\"1.0\"?><root status_code=\"200\">".to_owned();
    for entry in &entries {
        s.push_str(&format!("<App><AppTitle>{}</AppTitle><UUID>{}</UUID><IDX>{}</IDX><ID>{}</ID><ArtVersion>{}</ArtVersion><IsHdrSupported>{hdr}</IsHdrSupported></App>", escape(&entry.title), escape(&entry.uuid), entry.index, entry.id, escape(&entry.art_version)));
    }
    s.push_str("</root>");
    ([(header::CONTENT_TYPE, "application/xml")], s).into_response()
}
async fn appasset(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    Query(args): Query<Args>,
) -> Response {
    if authenticated(&h, &c, 1 << 24).is_err() {
        return xml(401, &[], None);
    }
    let requested_id = args.get("appid").and_then(|id| id.parse::<u32>().ok());
    let app = requested_id.and_then(|id| {
        let id = remote_game(&h)
            .filter(|game| id == butterpollo_session::remote::running_game_id(game.app.id))
            .map_or(id, |game| game.app.id);
        h.apps
            .read()
            .unwrap()
            .iter()
            .find(|a| a.id() == id || a.aliases.contains(&id))
            .cloned()
    });
    let assets = h.assets.parent().unwrap_or(&h.assets).to_path_buf();
    let control_art = requested_id
        .and_then(|id| butterpollo_session::remote::identify(id, ""))
        .and_then(|control| match control {
            butterpollo_session::remote::Control::Resume => Some("resume.png"),
            butterpollo_session::remote::Control::DisconnectMonitor => {
                Some("disconnect-remote-monitor.png")
            }
            butterpollo_session::remote::Control::DisconnectInput => {
                Some("disconnect-remote-input.png")
            }
            butterpollo_session::remote::Control::Terminate => Some("terminate.png"),
            butterpollo_session::remote::Control::Monitor => Some("remote-monitor.png"),
            butterpollo_session::remote::Control::Input => Some("remote-input.png"),
            _ => None,
        });
    let asset_type = args
        .get("AssetType")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(2);
    // Resolve co-op entries and inspect artwork headers off the async runtime.
    let path = {
        let h = h.clone();
        match tokio::task::spawn_blocking(move || {
            let app = match app {
                Some(app) => Some(app),
                None if control_art.is_none() => match requested_id {
                    Some(id) => {
                        let apps = h.apps.read().unwrap().clone();
                        let configured = crate::nucleus::configured(&h.config.read().unwrap());
                        h.nucleus
                            .resolve(&apps, &configured, id)
                            .map(|coop| coop.app)
                    }
                    None => None,
                },
                None => None,
            };
            if matches!(asset_type, 1 | 3) {
                app.as_ref()
                    .and_then(|a| butterpollo_session::catalog::hero_artwork(a, &assets))
            } else {
                Some(
                    control_art
                        .map(|name| assets.join("remote-session").join(name))
                        .or_else(|| app.map(|a| butterpollo_session::catalog::artwork(&a, &assets)))
                        .unwrap_or_else(|| assets.join("box.png")),
                )
            }
        })
        .await
        {
            Ok(Some(path)) => path,
            _ => return StatusCode::NOT_FOUND.into_response(),
        }
    };
    const MAX_APPASSET_BYTES: u64 = 16 * 1024 * 1024;
    use tokio::io::AsyncReadExt;
    let Ok(file) = tokio::fs::File::open(&path).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(meta) = file.metadata().await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !meta.is_file() || meta.len() > MAX_APPASSET_BYTES {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(1024 * 1024));
    if file
        .take(MAX_APPASSET_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .is_err()
        || bytes.len() as u64 > MAX_APPASSET_BYTES
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mime = if bytes.starts_with(b"\x89PNG") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8") {
        "image/jpeg"
    } else {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    };
    ([(header::CONTENT_TYPE, mime)], bytes).into_response()
}
async fn bitrate(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    Query(args): Query<Args>,
) -> Response {
    // Vibepollo's reply: the applied bitrate, 0 on failure.
    let failed = |code, message: &str| xml(code, &[("bitrate", "0".into())], Some(message.into()));
    let client = match authenticated_viewer(&h, &c) {
        Ok(client) => client,
        Err(e) => return failed(403, &e.to_string()),
    };
    let Some(requested) = args
        .get("bitrate")
        .or_else(|| args.get("bitrate_kbps"))
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|v| *v > 0)
    else {
        return failed(400, "Missing or invalid bitrate parameter");
    };
    let matching: Vec<std::sync::Arc<Session>> = {
        let sessions = h.sessions.lock().unwrap();
        sessions
            .active
            .values()
            .filter(|s| {
                !s.stopping()
                    && s.launch.role != Role::InputOnly
                    && s.launch.client.uuid == client.uuid
            })
            .cloned()
            .collect()
    };
    let fallback_cfg = h.config.read().unwrap().clone();
    let mut count = 0;
    let mut applied = 0;
    for s in &matching {
        let cfg =
            crate::stream::effective_config(&h, &s.launch).unwrap_or_else(|_| fallback_cfg.clone());
        let session_applied = butterpollo_media_policy::stream_policy::runtime_bitrate_kbps_for(
            &cfg,
            s.config.codec,
            requested,
        );
        set_client_bitrate(s, requested, session_applied);
        applied = session_applied;
        count += 1;
    }
    if count == 0 {
        return failed(404, "No active session for this client");
    }
    tracing::info!(client = %client.name, requested, applied, "client set the stream bitrate");
    xml(
        200,
        &[
            ("bitrate", applied.to_string()),
            ("updated", count.to_string()),
        ],
        None,
    )
}
/// Runs a client's bitrate request on its stream, as `/bitrate` does:
/// `applied` is `requested` capped by `max_bitrate` and the runtime cap
/// ([`runtime_bitrate_kbps`](butterpollo_media_policy::stream_policy::runtime_bitrate_kbps),
/// read before the sessions are locked). The stream's card says so, and the
/// client's bitrate takes over from the host's own controllers.
pub fn set_client_bitrate(s: &Session, requested: u32, applied: u32) {
    s.set_client_encoder_bitrate(applied);
    client_bitrate_set(s, requested, applied);
}
/// The stream card's notes once a client's bitrate is in force: `applied` is
/// `requested` after the caps (Stream Doctor's step-down passes the same twice).
pub fn client_bitrate_set(s: &Session, requested: u32, applied: u32) {
    let reason =
        butterpollo_media_policy::stream_policy::runtime_bitrate_cap_reason(s.config.codec);
    butterpollo_media_policy::stream_policy::report_bitrate(
        &s.launch.warnings,
        requested,
        applied,
        &reason,
    );
    // The card warns about a PyroWave stream below the level where the project's test
    // scenes kept detail at launch; a runtime change sets or clears it the same way.
    // `applied` is the client's new rate itself, not scaled down from a launch setting.
    let mut stream = s.config.clone();
    stream.bitrate_kbps = applied;
    stream.configured_bitrate_kbps = 0;
    crate::rtsp_server::note_pyrowave_minimum(&s.launch.warnings, &stream);
    let minimum = butterpollo_media_policy::link_rate::pyrowave_floor_kbps(&stream);
    let recommended = butterpollo_media_policy::link_rate::pyrowave_recommended_kbps(&stream);
    if s.config.codec == 3 && applied >= minimum && applied < recommended {
        tracing::warn!(
            bitrate_kbps = applied,
            minimum_kbps = minimum,
            recommended_kbps = recommended,
            "PyroWave bitrate is below recommended: text and textures may lose detail. Quality depends on the picture; raise the bitrate in Moonlight with network headroom, or use HEVC or AV1"
        );
    }
}
async fn abr(State(h): State<Shared>, Extension(c): Extension<Connection>) -> Response {
    if authenticated_viewer(&h, &c).is_err() {
        return axum::http::StatusCode::UNAUTHORIZED.into_response();
    }
    // Keep the legacy flag false: it means a client may delegate its complete
    // controller to the host. The host's own controllers yield to every client
    // /bitrate request; `host_adaptive_bitrate` stays in the answer, always
    // false, for clients that read it.
    axum::Json(json!({"supported":false,"version":1,"features":["runtime_bitrate","host_loss_adaptation"],"host_adaptive_bitrate":false,"client_bitrate_takes_ownership":true}))
        .into_response()
}

#[cfg(test)]
mod tests;
