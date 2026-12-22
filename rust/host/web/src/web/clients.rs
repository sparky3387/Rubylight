//! Paired-client management and pairing API handlers.

use butterpollo_session::workstation::access::{BINDING_KEY, renew_binding};
use butterpollo_stream::state::Shared;
use rubylight_native_api::folders::FolderAccess;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// Match under the pending-list lock. A retry can reuse the same client ID even
/// when the earlier browser tab still holds a PIN for the previous wait.
fn check_wait(
    data: &Value,
    pending: Option<&butterpollo_stream::state::PendingPin>,
) -> anyhow::Result<()> {
    let id = data.get("request_id").and_then(Value::as_str);
    anyhow::ensure!(
        data.get("uniqueid")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
            && pending
                .is_some_and(|p| p.waiting() && id == Some(p.request_id.to_string().as_str())),
        "That pairing request ended. Check the current requests in Devices."
    );
    Ok(())
}

pub fn handle(h: &Shared, method: &str, path: &str, data: &Value) -> anyhow::Result<Value> {
    let text = |k: &str| data.get(k).and_then(Value::as_str).unwrap_or("");
    Ok(match (method, path) {
        ("GET", "/api/clients/list") => {
            let loss_routes = h.keyframe_loss_routes();
            let connected = h
                .sessions
                .lock()
                .unwrap()
                .active
                .values()
                .filter(|s| !s.stopping())
                // A device streaming only its second screen is connected too.
                .map(|s| butterpollo_session::state::device_uuid(&s.launch.client.uuid).to_owned())
                .collect::<std::collections::HashSet<_>>();
            let agents = h.client_agents.lock().unwrap().clone();
            let clients: Vec<_> = h
                .paired
                .read()
                .unwrap()
                .clients
                .iter()
                .map(|c| {
                    let mut v = serde_json::to_value(c).unwrap();
                    v.as_object_mut().unwrap().remove("cert");
                    v.as_object_mut().unwrap().remove(BINDING_KEY);
                    // The Internet Play rendezvous secret derives the device's signing
                    // keys; it never leaves the host either.
                    v.as_object_mut().unwrap().remove("internet_play_secret");
                    // The secret of a WebRTC device never leaves the host; the
                    // console gets the device ID, which marks the transport. Any
                    // stored shape webrtc() does not accept loses its secret here too.
                    if let Some((client_id, _)) = c.webrtc() {
                        v["webrtc"] = json!({"clientId": client_id});
                    } else if let Some(webrtc) = v.get_mut("webrtc").and_then(Value::as_object_mut)
                    {
                        webrtc.remove("secret");
                    }
                    v["connected"] = json!(connected.contains(&c.uuid));
                    v["network_loss_routes"] = loss_routes
                        .get(&c.uuid)
                        .cloned()
                        .unwrap_or_else(|| json!([]));
                    let agent = agents.get(&c.uuid).map(String::as_str);
                    v["client_agent"] = json!(agent);
                    v["client_warning"] =
                        client_warning(butterpollo_session::client_warnings::BROKEN_CLIENTS, agent);
                    v
                })
                .collect();
            // Sleep/Hibernate PC are the PC's: the console shows why Sleep is unavailable
            // and still exposes the allow_sleep grant whenever Hibernate is available.
            json!({
                "status": true,
                "clients": clients,
                "named_certs": clients,
                "sleep_unavailable": h.power.unavailable(),
                "hibernate_unavailable": h.power.hibernate_unavailable(),
            })
        }
        ("POST", "/api/clients/unpair") => {
            h.unpair_with_network_history(Some(text("uuid")))?;
            butterpollo_stream::nvhttp::end_device(h, text("uuid"));
            h.notify_webrtc_clients_changed();
            // The device is gone; its session may linger for the grace period, its Radeon
            // settings and game file keys do not, its second screen's neither.
            butterpollo_stream::nvhttp::release_device(h, text("uuid"));
            json!({"status":true})
        }
        ("POST", "/api/clients/unpair-all") => {
            h.unpair_with_network_history(None)?;
            butterpollo_stream::nvhttp::end_all_devices(h);
            h.notify_webrtc_clients_changed();
            butterpollo_stream::nvhttp::release_all_devices(h);
            json!({"status":true})
        }
        ("POST", "/api/clients/disconnect") => {
            butterpollo_stream::nvhttp::end_device(h, text("uuid"));
            json!({"status":true})
        }
        ("POST", "/api/clients/reset-network-history") => {
            h.reset_keyframe_loss(text("uuid"))?;
            json!({"status":true})
        }
        ("POST", "/api/clients/update") => {
            let mut state = h.paired.write().unwrap();
            let mut next = state.clone();
            let c = next
                .clients
                .iter_mut()
                .find(|c| c.uuid == text("uuid"))
                .ok_or_else(|| anyhow::anyhow!("client not found"))?;
            // Host control, Approve new devices, Sleep PC, Restart and shut down
            // PC, USB forwarding and Join co-op are granted only here, and only as
            // a real boolean (null clears it). Anything else is refused before any
            // change.
            for key in [
                "host_control",
                butterpollo_session::state::PAIRING_APPROVE_KEY,
                "allow_sleep",
                "allow_restart_shutdown",
                "allow_usb",
                "coop_join",
            ] {
                if data
                    .get(key)
                    .is_some_and(|v| !v.is_boolean() && !v.is_null())
                {
                    anyhow::bail!("{key} must be true, false or null");
                }
            }
            if let Some(grants) = data.get("shared_folders") {
                check_folder_grants(grants)?;
            }
            // Connect and disconnect commands the host could not read would be
            // skipped at every stream: refuse them here instead.
            butterpollo_session::connection_commands::check_update(data)
                .map_err(anyhow::Error::msg)?;
            // Validate known override keys and values before saving, as for the host's config.
            if let Some(overrides) = data.get("config_overrides") {
                butterpollo_session::device_overrides::check_config_overrides(overrides, false)?;
            }
            let previous_perm = c.perm;
            let previous_enabled = c.enabled;
            let previous_usb = c.allows_usb();
            let previous_coop_join = c.allows_coop_join();
            let previous_folders = folder_grants(c);
            let previous_layout = c.extra.get("virtual_display_layout").cloned();
            if let Some(n) = data.get("name").and_then(Value::as_str) {
                // The editor sends the name back with any change: a device paired
                // before a character was refused can still have its access changed.
                if n != c.name {
                    butterpollo_crypto::pairing::validate_device_name(n)?;
                }
                c.name = n.into();
            }
            if let Some(n) = data.get("perm").and_then(Value::as_u64) {
                c.perm = u32::try_from(n)? & 0x071f1f00;
            }
            if let Some(v) = data.get("enabled").and_then(Value::as_bool) {
                c.enabled = v;
            }
            for (k, v) in data
                .as_object()
                .ok_or_else(|| anyhow::anyhow!("client update must be an object"))?
            {
                if !matches!(
                    k.as_str(),
                    "uuid"
                        | "cert"
                        | BINDING_KEY
                        // The WebRTC credentials are written only by pairing; the
                        // Internet Play rendezvous secret likewise.
                        | "webrtc"
                        | "internet_play_secret"
                        | "perm"
                        | "name"
                        | "enabled"
                        | "connected"
                        | "network_loss_routes"
                        | "client_agent"
                        | "client_warning"
                ) {
                    // null clears a per-device setting.
                    if v.is_null() {
                        c.extra.remove(k);
                        // Forgetting what the device kept forgets its second screen's too.
                        if butterpollo_session::state::PER_SCREEN_SETTINGS.contains(&k.as_str()) {
                            c.extra.remove(&format!(
                                "{k}{}",
                                butterpollo_session::state::SECOND_SCREEN_SUFFIX
                            ));
                        }
                    } else {
                        c.extra.insert(k.clone(), v.clone());
                    }
                }
            }
            // A layout the user picks is theirs, not one learned from a stream: the
            // editor says so when the field was touched (even if it ends on the same
            // value), and any other change of the layout through here is a user's too.
            // A device with no layout of its own has nothing to protect.
            let set_by_user = butterpollo_stream::display_session::SET_BY_USER;
            let touched = data.get(set_by_user).and_then(Value::as_bool) == Some(true);
            let layout = c.extra.get("virtual_display_layout");
            let changed = layout != previous_layout.as_ref();
            let has_layout = layout
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty() && s != "global");
            if has_layout && (touched || changed) {
                c.extra.insert(set_by_user.into(), Value::Bool(true));
                c.extra
                    .remove(butterpollo_stream::display_session::LEARNED_OVER);
            } else if !has_layout {
                c.extra.remove(set_by_user);
                c.extra
                    .remove(butterpollo_stream::display_session::LEARNED_OVER);
            }
            let revoked = data.get("enabled").and_then(Value::as_bool) == Some(false)
                || previous_perm & !c.perm != 0
                // USB forwarding, Join co-op and folder grants are permissions too:
                // losing one, or write going back to read, ends what the device is doing.
                || (previous_usb && !c.allows_usb())
                || (previous_coop_join && !c.allows_coop_join())
                || previous_folders
                    .iter()
                    .any(|(id, access)| match (access, c.folder_access(id)) {
                        (_, None) => true,
                        (FolderAccess::Write, Some(now)) => now != FolderAccess::Write,
                        _ => false,
                    });
            let enabled_changed = c.enabled != previous_enabled;
            let lost_view = previous_perm & butterpollo_session::native::VIEW != 0
                && c.perm & butterpollo_session::native::VIEW == 0;
            let disabled = !c.enabled;
            // Commit the new Work binding with the re-enable itself. A bad
            // Work journal cannot block the device's ordinary game access.
            if enabled_changed && !disabled {
                renew_binding(c);
            }
            next.save(&h.paired_path)?;
            *state = next;
            if disabled && h.work_access.reconcile(&state.clients).is_err() {
                tracing::warn!("Could not retire Work permissions after disabling a device");
            }
            drop(state);
            if (disabled || lost_view)
                && let Some(live) = h.workspaces.get()
                && !live.invalidate(Some(text("uuid")))
            {
                tracing::warn!("Work provider cleanup pending after device permissions changed");
            }
            h.notify_webrtc_clients_changed();
            // Other changes apply from the device's next stream; disabling
            // it or removing permissions ends what it is doing now.
            if revoked {
                butterpollo_stream::nvhttp::end_device(h, text("uuid"));
            }
            // Turning a device off ends its claim on the host's guests, parked controllers,
            // Radeon settings, game file keys, and Internet Play rendezvous. Removing a
            // permission does not: pending changes go back with the session.
            if data.get("enabled").and_then(Value::as_bool) == Some(false) {
                butterpollo_stream::nvhttp::release_device(h, text("uuid"));
            } else if enabled_changed {
                butterpollo_stream::internet_play::refresh(h);
            }
            json!({"status":true,"disconnected":revoked})
        }
        ("GET", "/api/clients/pending") => {
            let pins = h.pins.lock().unwrap();
            json!({"status":true,"requests":pins
                .iter()
                .filter(|(_, p)| p.waiting())
                .map(|(id, p)| json!({
                    "uniqueid": id,
                    "request_id": p.request_id.to_string(),
                    "name": p.name,
                    // The name is the device's to choose; the address is not.
                    "address": p.address.to_canonical().to_string(),
                    // Outside the local network: the console asks the owner to expect it.
                    "internet": butterpollo_stream::state::pairing_from_internet(p.address),
                    "age_seconds": p.created.elapsed().as_secs(),
                    // A WebRTC request has no certificate.
                    "webrtc": p.certificate.is_empty(),
                }))
                .collect::<Vec<_>>()})
        }
        ("POST", "/api/clients/pending/deny") => {
            let key = text("uniqueid");
            let mut pins = h.pins.lock().unwrap();
            check_wait(data, pins.get(key))?;
            // Closing this one sender ends the waiting handshake. Its owner
            // dismisses the matching tray notice or popup as it unwinds.
            pins.remove(key);
            json!({"status":true})
        }
        ("POST", "/api/otp") => {
            if !text("deviceName").is_empty() {
                butterpollo_crypto::pairing::validate_device_name(text("deviceName"))?;
            }
            let passphrase = text("passphrase");
            if passphrase.chars().count() < 4 {
                anyhow::bail!("passphrase must have at least four characters");
            }
            let permission = butterpollo_session::state::pairing_access(text("access"))?;
            let pin = typed_one_time_pin(h, passphrase, text("deviceName"), permission);
            let config = h.config.read().unwrap().clone();
            json!({
                "status": true,
                "otp": pin,
                "ip": butterpollo_win_io::net::lan_addresses().unwrap_or_default().first().cloned().unwrap_or_default(),
                "name": butterpollo_stream::network::host_name(&config),
                "message": "OTP created, effective within 3 minutes.",
            })
        }
        ("POST", "/api/pin") => {
            if !text("name").is_empty() {
                butterpollo_crypto::pairing::validate_device_name(text("name"))?;
            }
            let pin = text("pin");
            if pin.len() != 4 || !pin.bytes().all(|c| c.is_ascii_digit()) {
                anyhow::bail!("PIN must contain four digits");
            }
            let mut pins = h.pins.lock().unwrap();
            // Legacy console callers can still select the sole request by PIN.
            // An explicit ID, even a malformed one, must never fall back to that path.
            if data.get("request_id").is_some() {
                check_wait(data, pins.get(text("uniqueid")))?;
            }
            pins.retain(|id, p| {
                let alive = p.created.elapsed() < Duration::from_secs(300);
                if !alive {
                    butterpollo_win_io::tray::pairing_request_ended(id);
                }
                alive
            });
            let key = if !text("uniqueid").is_empty() {
                text("uniqueid").to_owned()
            } else {
                if pins.len() != 1 {
                    anyhow::bail!("select one pending pairing request");
                }
                pins.keys()
                    .next()
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("no pending pairing request"))?
            };
            let permission = butterpollo_session::state::pairing_access(text("access"))?;
            // A WebRTC device keeps its own default.
            if permission.is_some() && pins.get(&key).is_some_and(|p| p.certificate.is_empty()) {
                anyhow::bail!("access applies only to Moonlight pairing requests");
            }
            let p = pins
                .remove(&key)
                .ok_or_else(|| anyhow::anyhow!("pairing request no longer exists"))?;
            let name = if text("name").is_empty() {
                p.name
            } else {
                text("name").to_owned()
            };
            p.sender
                .send((pin.into(), name, permission, None))
                .map_err(|_| anyhow::anyhow!("pairing request expired"))?;
            json!({"status":true})
        }
        ("POST", "/api/pairing/qr") => pairing_qr(
            h,
            text("address"),
            butterpollo_session::state::pairing_access(text("access"))?,
            butterpollo_win_io::net::lan_addresses()?,
        )?,
        _ => return Err(anyhow::anyhow!("unknown API endpoint")),
    })
}

fn new_one_time_pin(
    passphrase: &str,
    device_name: &str,
    permission: Option<u32>,
) -> butterpollo_stream::state::OneTimePin {
    butterpollo_stream::state::OneTimePin {
        pin: format!(
            "{:04}",
            rand::Rng::gen_range(&mut rand::thread_rng(), 0..10_000u16)
        ),
        passphrase: passphrase.to_owned(),
        device_name: device_name.to_owned(),
        created: Instant::now(),
        misses: Default::default(),
        permission,
    }
}

/// Replaces the typed (Artemis) one-time PIN, valid 180 s and used once, and
/// returns it. The QR code's PIN stays.
fn typed_one_time_pin(
    h: &Shared,
    passphrase: &str,
    device_name: &str,
    permission: Option<u32>,
) -> String {
    let otp = new_one_time_pin(passphrase, device_name, permission);
    let pin = otp.pin.clone();
    h.otp.lock().unwrap().typed = Some(otp);
    pin
}

/// A QR code's PIN is shown again while it has this long left, so two
/// console tabs show the same code instead of replacing each other's.
const QR_REUSE_LEFT: Duration = Duration::from_secs(60);

/// A pairing QR code per LAN address (`rubylight://pair?...`, see
/// `rubylight_protocol::pairing_uri`), all for one one-time PIN with a
/// passphrase the host picks: the live one while it has [`QR_REUSE_LEFT`],
/// else a new one. `permission` is the access the device gets, also for a
/// code shown again. Refused while `qr_pairing` is off; `address` puts that
/// address first.
pub fn pairing_qr(
    h: &Shared,
    address: &str,
    permission: Option<u32>,
    mut addresses: Vec<String>,
) -> anyhow::Result<Value> {
    use sha2::Digest;
    let config = h.config.read().unwrap().clone();
    if !address.is_empty() {
        let at = addresses
            .iter()
            .position(|known| known == address)
            .ok_or_else(|| anyhow::anyhow!("{address} is not an address of this PC"))?;
        let chosen = addresses.remove(at);
        addresses.insert(0, chosen);
    }
    if addresses.is_empty() {
        anyhow::bail!("this PC has no network address a device could reach");
    }
    let (pin, passphrase, left) = {
        let mut otp = h.otp.lock().unwrap();
        let reuse = otp.qr.as_ref().is_some_and(|qr| {
            qr.created.elapsed() + QR_REUSE_LEFT <= butterpollo_stream::state::ONE_TIME_PIN_LIFETIME
        });
        if !reuse {
            let passphrase = hex::encode(butterpollo_crypto::crypto::random::<8>());
            otp.qr = Some(new_one_time_pin(&passphrase, "", permission));
        }
        let qr = otp.qr.as_mut().unwrap();
        qr.permission = permission;
        let left =
            butterpollo_stream::state::ONE_TIME_PIN_LIFETIME.saturating_sub(qr.created.elapsed());
        (qr.pin.clone(), qr.passphrase.clone(), left)
    };
    let mut invitation = rubylight_protocol::pairing_uri::PairingUri {
        host: String::new(),
        port: config.port()?,
        otp: pin,
        passphrase,
        unique_id: h.paired.read().unwrap().unique_id.clone(),
        cert_sha256: sha2::Sha256::digest(&h.identity.der).into(),
        name: butterpollo_stream::network::host_name(&config),
    };
    let mut codes = Vec::new();
    for address in addresses {
        invitation.host = address.clone();
        let uri = invitation.to_uri();
        codes.push(json!({"address": address, "svg": qr_svg(&uri)?, "uri": uri}));
    }
    Ok(json!({
        "status": true,
        "codes": codes,
        "name": invitation.name,
        "expires_in_seconds": left.as_millis().div_ceil(1000),
    }))
}

/// `text` as a QR code in SVG, black on white with the standard 4-module border.
pub(super) fn qr_svg(text: &str) -> anyhow::Result<String> {
    use qrcodegen::{QrCode, QrCodeEcc};
    let code = QrCode::encode_text(text, QrCodeEcc::Medium)
        .map_err(|_| anyhow::anyhow!("the pairing link is too long for a QR code"))?;
    let border = 4;
    let size = code.size() + 2 * border;
    let mut path = String::new();
    for y in 0..code.size() {
        for x in 0..code.size() {
            if code.get_module(x, y) {
                path.push_str(&format!("M{},{}h1v1h-1z", x + border, y + border));
            }
        }
    }
    Ok(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {size} {size}\" shape-rendering=\"crispEdges\"><rect width=\"100%\" height=\"100%\" fill=\"#fff\"/><path d=\"{path}\" fill=\"#000\"/></svg>"
    ))
}

/// The folders this device holds a grant for, as `Client::folder_access` reads them.
fn folder_grants(c: &butterpollo_session::state::Client) -> Vec<(String, FolderAccess)> {
    c.extra
        .get("shared_folders")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|grants| grants.keys())
        .filter_map(|id| Some((id.clone(), c.folder_access(id)?)))
        .collect()
}

/// `shared_folders` as the update takes it: null, which clears the grants, or
/// an object from folder id to `"read"` or `"write"` (`Client::folder_access`).
fn check_folder_grants(grants: &Value) -> anyhow::Result<()> {
    let valid = grants.is_null()
        || grants.as_object().is_some_and(|grants| {
            grants.iter().all(|(id, access)| {
                butterpollo_config::config::valid_folder_id(id)
                    && matches!(access.as_str(), Some("read" | "write"))
            })
        });
    if !valid {
        anyhow::bail!("shared_folders must map folder ids to \"read\" or \"write\", or be null");
    }
    Ok(())
}

/// The console's warning for a client build on `list`; it never refuses one.
fn client_warning(
    list: &[butterpollo_session::client_warnings::BrokenClient],
    agent: Option<&str>,
) -> Value {
    agent
        .and_then(|agent| butterpollo_session::client_warnings::warning_in(list, agent))
        .map_or(
            Value::Null,
            |broken| json!({"problem": broken.problem, "link": broken.link}),
        )
}

#[cfg(test)]
mod tests;
