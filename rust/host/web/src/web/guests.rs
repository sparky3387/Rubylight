//! The Stream page's guests (docs/browser-guests.md). `GET /api/guests` lists the invite links
//! and the guests watching, never a token, and the guest page's port, plus any active PC-owned
//! guest room and its available video options. `POST /api/guests/room/start` opens this PC's
//! physical display directly to browser guests with no local tab receiver; `POST /api/guests/room/stop`
//! closes it without stopping any app. `POST /api/guests/invite`
//! makes a link lasting `seconds` with a `permission` for the `address` the owner puts in it,
//! and answers with its token, the only time the host has it; with `internet` the guest ports
//! stay mapped on the router while it works. `GET`/`POST /api/guests/internet` is what the
//! router did with those ports and the address such a link should carry. `GET /api/guests/addresses` is
//! this PC's LAN addresses, for a console opened on this PC. `POST /api/guests/revoke` withdraws
//! a link and disconnects whoever joined with it; `POST /api/guests/kick` disconnects one guest,
//! whose link keeps working. Console-only: API tokens cannot reach them, and the guest port
//! serves nothing of the console's.

use super::{auth::access, error};
use axum::{
    Json,
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use butterpollo_session::webrtc::guests::{InviteError, Permission};
use butterpollo_stream::{
    internet_play,
    state::Shared,
    web_sessions,
    webrtc_bridge::{GuestRoomError, GuestRoomRequest, MAX_GUESTS},
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(super) fn handle(
    h: &Shared,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
    data: &Value,
) -> Response {
    match (method.as_str(), path) {
        ("GET", "/api/guests") => {
            let (port, media) = {
                let config = h.config.read().unwrap();
                let media = config.webrtc_media_port();
                let media: Vec<u16> = (1..=MAX_GUESTS)
                    .filter_map(|seat| media.checked_add(seat))
                    .collect();
                (config.ports().map(|ports| ports.guest), media)
            };
            let svc = h.webrtc_service();
            let mut status = svc
                .as_ref()
                .map(|svc| svc.guests_status())
                .unwrap_or_else(|| {
                    json!({
                        "streaming": false,
                        "max_guests": MAX_GUESTS,
                        "invites": [],
                        "guests": [],
                        "room": Value::Null,
                    })
                });
            status["port"] = json!(port.ok());
            status["media_ports"] = json!(media);
            status["room_options"] = svc
                .as_ref()
                .map(|svc| svc.guests_room_options(h))
                .unwrap_or_else(|| json!({ "enabled": false, "capabilities": Value::Null }));
            Json(status).into_response()
        }
        ("POST", "/api/guests/room/start") => {
            let Some(codec) = data.get("codec").and_then(Value::as_str) else {
                return error(StatusCode::BAD_REQUEST, "codec must be h264, hevc or av1");
            };
            let Some(width) = data
                .get("width")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
            else {
                return error(StatusCode::BAD_REQUEST, "width must be a positive integer");
            };
            let Some(height) = data
                .get("height")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
            else {
                return error(StatusCode::BAD_REQUEST, "height must be a positive integer");
            };
            let Some(fps) = data
                .get("fps")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
            else {
                return error(StatusCode::BAD_REQUEST, "fps must be a positive integer");
            };
            let bitrate_kbps = match data.get("bitrate_kbps") {
                None | Some(Value::Null) => None,
                Some(v) => match v.as_u64().and_then(|n| u32::try_from(n).ok()) {
                    Some(kbps) => Some(kbps),
                    None => {
                        return error(
                            StatusCode::BAD_REQUEST,
                            "bitrate_kbps must be an integer in kbps",
                        );
                    }
                },
            };
            let output = match data.get("output") {
                None | Some(Value::Null) => None,
                Some(v) => match v.as_str() {
                    Some(s) => Some(s.to_owned()),
                    None => {
                        return error(StatusCode::BAD_REQUEST, "output must be a monitor name");
                    }
                },
            };
            let Some(username) = signed_in_username(h, headers) else {
                return error(
                    StatusCode::UNAUTHORIZED,
                    "Sign in to the console to open this PC to guests.",
                );
            };
            let Some(svc) = h.webrtc_service() else {
                return error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "WebRTC streaming is unavailable",
                );
            };
            match svc.guests_start_room(
                h,
                &username,
                GuestRoomRequest {
                    codec: codec.to_owned(),
                    width,
                    height,
                    fps,
                    bitrate_kbps,
                    output,
                },
            ) {
                Ok(room) => Json(json!({ "room": room })).into_response(),
                Err(GuestRoomError::BadRequest(msg)) => error(StatusCode::BAD_REQUEST, &msg),
                Err(GuestRoomError::Conflict(msg)) => error(StatusCode::CONFLICT, &msg),
                Err(GuestRoomError::Unavailable(msg)) => {
                    error(StatusCode::SERVICE_UNAVAILABLE, &msg)
                }
                Err(GuestRoomError::Failed(msg)) => error(StatusCode::INTERNAL_SERVER_ERROR, &msg),
            }
        }
        ("POST", "/api/guests/room/stop") => {
            let stopped = h.webrtc_service().is_some_and(|svc| svc.guests_stop_room());
            Json(json!({ "stopped": stopped })).into_response()
        }
        ("GET", "/api/guests/addresses") => Json(json!({"addresses": addresses()})).into_response(),
        // The invite dialog's "On the internet": what the router did with the guest ports, and
        // the address a link should carry. POST asks for the ports first (for a while, before
        // a link is made), GET reads the answer.
        ("GET" | "POST", "/api/guests/internet") => {
            if method == Method::POST
                && let Some(svc) = h.webrtc_service()
            {
                svc.guests_prepare_internet();
            }
            match internet_play::guest_reach(h) {
                Ok(reach) => Json(reach).into_response(),
                Err(cause) => error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("The guest port is unknown: {cause:#}"),
                ),
            }
        }
        ("POST", "/api/guests/invite") => {
            let Some(permission) = data
                .get("permission")
                .and_then(Value::as_str)
                .and_then(Permission::parse)
            else {
                return error(
                    StatusCode::BAD_REQUEST,
                    "permission must be view, controller or controller-keyboard-mouse",
                );
            };
            let Some(seconds) = data.get("seconds").and_then(Value::as_u64) else {
                return error(
                    StatusCode::BAD_REQUEST,
                    "seconds must be how long the link lasts",
                );
            };
            let address = match data.get("address") {
                None | Some(Value::Null) => None,
                Some(address) => match address.as_str().filter(|a| valid_address(a)) {
                    Some(address) => Some(address.to_owned()),
                    None => {
                        return error(
                            StatusCode::BAD_REQUEST,
                            "address must be a host name or IP address, with an optional port",
                        );
                    }
                },
            };
            let internet = match data.get("internet") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(internet)) => *internet,
                Some(_) => {
                    return error(StatusCode::BAD_REQUEST, "internet must be true or false");
                }
            };
            let Some(svc) = h.webrtc_service() else {
                return error(StatusCode::CONFLICT, "WebRTC streaming is unavailable");
            };
            match svc.guests_create(permission, Duration::from_secs(seconds), address, internet) {
                Ok((info, token)) => {
                    tracing::info!(
                        invite = %info.id,
                        permission = permission.as_str(),
                        expires = info.expires,
                        internet,
                        "guest invite created"
                    );
                    Json(json!({
                        "invite": info,
                        "token": token,
                    }))
                    .into_response()
                }
                Err(refusal @ InviteError::Lifetime) => {
                    error(StatusCode::BAD_REQUEST, &refusal.to_string())
                }
                Err(refusal @ InviteError::Full) => {
                    error(StatusCode::CONFLICT, &refusal.to_string())
                }
            }
        }
        ("POST", "/api/guests/revoke") => {
            let Some(id) = data.get("id").and_then(Value::as_str) else {
                return error(
                    StatusCode::BAD_REQUEST,
                    "id must be the invite the panel showed",
                );
            };
            if !h.webrtc_service().is_some_and(|svc| svc.guests_revoke(id)) {
                return error(StatusCode::NOT_FOUND, "There is no such invite link.");
            }
            tracing::info!(invite = %id, "guest invite revoked");
            Json(json!({})).into_response()
        }
        ("POST", "/api/guests/kick") => {
            let Some(id) = data.get("id").and_then(Value::as_u64) else {
                return error(
                    StatusCode::BAD_REQUEST,
                    "id must be the guest the panel showed",
                );
            };
            if !h.webrtc_service().is_some_and(|svc| svc.guests_kick(id)) {
                return error(StatusCode::NOT_FOUND, "That guest is not watching.");
            }
            tracing::info!(guest = id, "guest kicked");
            Json(json!({})).into_response()
        }
        _ => error(StatusCode::BAD_REQUEST, "unknown API endpoint"),
    }
}

/// What a link's address may be: a host name, an IPv4 address or a bracketed IPv6 one, with an
/// optional port. The host looks it up when a guest joins with the link.
fn valid_address(address: &str) -> bool {
    let (host, port) = match address.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((v6, rest)) if v6.parse::<std::net::Ipv6Addr>().is_ok() => (v6, rest),
            _ => return false,
        },
        None => match address.split_once(':') {
            Some((host, _)) => (host, &address[host.len()..]),
            None => (address, ""),
        },
    };
    let port_ok = port.is_empty()
        || port
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .is_some_and(|p| p != 0);
    let host_ok = address.starts_with('[')
        || (!host.is_empty()
            && host.len() <= 253
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'));
    port_ok && host_ok
}

/// This PC's LAN addresses, for a link made on a console opened at `localhost`, which no guest
/// can open. Empty, and logged, when Windows does not list them.
fn addresses() -> Vec<String> {
    butterpollo_win_io::net::lan_addresses().unwrap_or_else(|error| {
        tracing::warn!(error = %format!("{error:#}"), "the LAN addresses for a guest link could not be read");
        Vec::new()
    })
}

/// The signed-in console user making a guest-room request: session cookie first, then the
/// configured credentials' username (for Basic auth console requests).
fn signed_in_username(h: &Shared, headers: &HeaderMap) -> Option<String> {
    if let Some(token) = access(headers) {
        let sessions = h.web_sessions.lock().unwrap();
        if let Some(key) = web_sessions::resolve_hash(&sessions, &token)
            && let Some(session) = sessions.get(&key).filter(|s| s.expires > Instant::now())
        {
            return Some(session.username.clone());
        }
    }
    h.credentials
        .read()
        .unwrap()
        .as_ref()
        .map(|creds| creds.username.clone())
}
