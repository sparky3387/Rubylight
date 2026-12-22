//! `/pair` and `/unpair`: Moonlight's pairing handshake, one device at a time.

use super::*;

const ANOTHER_DEVICE_PAIRING_MSG: &str =
    "another device is pairing with this PC; finish or cancel that first";

/// Whether a legacy `/pair` initiation may start from `peer` on `local`:
/// from this PC or the local network only, judged as the console judges reach
/// ([`crate::network::peer_reach`]). The legacy handshake derives its PIN key
/// from the salt it sends in the clear, so a passive observer who captures a
/// pairing started from the internet can recover the 4-digit PIN offline and
/// finish it; a LAN-only start keeps that oracle off the internet. SPAKE2
/// (`/access/v1/pake/*`) is untouched, and a stock LAN pairing is unaffected.
///
/// A shared-space (100.64/10) peer only counts as local when it reached a
/// shared-space address of this PC too — the [`crate::network::play_refusal`]
/// predicate: a CGNAT neighbour's address arrives on the LAN address (a
/// forwarded guest port, or a router behind the ISP's NAT handing over its
/// LAN address), and that peer is on the internet side of the NAT, not a
/// Tailscale/LAN peer. Real Tailscale traffic arrives on the Tailscale
/// address, so it is unaffected.
pub(super) fn pairing_initiation_allowed(
    peer: std::net::SocketAddr,
    local: std::net::SocketAddr,
) -> bool {
    crate::network::peer_reach(peer) <= crate::network::Reach::Lan
        && !(crate::network::shared_address_space(peer.ip())
            && !crate::network::shared_address_space(local.ip()))
}

pub(super) async fn pair(
    State(h): State<Shared>,
    Extension(connection): Extension<Connection>,
    Query(args): Query<Args>,
) -> Response {
    if args.get("phrase").is_some_and(|s| s == "pairchallenge") {
        let paired = authenticated(&h, &connection, 0).is_ok();
        return xml(
            200,
            &[("paired", if paired { "1" } else { "0" }.into())],
            None,
        );
    }
    match do_pair_peer(h, &args, connection.peer, connection.local).await {
        Ok(fields) => xml(
            200,
            &fields
                .iter()
                .map(|(k, v)| (k.as_str(), v.clone()))
                .collect::<Vec<_>>(),
            None,
        ),
        // Stock Moonlight and Nightjar detect ALREADY_IN_PROGRESS on HTTP 200 with
        // `<paired>1</paired>` and no `<plaincert>`.
        Err(e) if e.to_string() == ANOTHER_DEVICE_PAIRING_MSG => {
            xml(200, &[("paired", "1".into())], None)
        }
        Err(e) => xml(400, &[("paired", "0".into())], Some(e.to_string())),
    }
}
/// Whether a pairing request has to wait for another device's: Moonlight's
/// apps share one unique ID, so only the certificate tells devices apart. The
/// same device asking again replaces its own request, as after a wrong PIN.
pub(super) fn another_device_pairing(existing: Option<(&str, bool)>, certificate: &str) -> bool {
    existing.is_some_and(|(theirs, active)| active && theirs != certificate)
}

/// A device may try again while its old handler is still unwinding. The console,
/// popup and cleanup all refer to the same single wait for both pairing methods.
pub(super) struct PinGuard {
    host: Shared,
    device: String,
    request_id: uuid::Uuid,
}

impl PinGuard {
    pub(super) fn install(
        h: &Shared,
        id: &str,
        pending: PendingPin,
    ) -> Result<Self, (StatusCode, &'static str)> {
        let mut pins = h.pins.lock().unwrap();
        pins.retain(|_, p| p.created.elapsed() < Duration::from_secs(300));
        // Recheck under the insertion lock: the earlier certificate check and
        // removal of an unfinished handshake are separate from publication.
        if another_device_pairing(
            pins.get(id).map(|p| (p.certificate.as_str(), p.waiting())),
            &pending.certificate,
        ) {
            return Err((StatusCode::CONFLICT, ANOTHER_DEVICE_PAIRING_MSG));
        }
        if pins.len() >= 32 && !pins.contains_key(id) {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                "pairing request limit reached",
            ));
        }
        if pins
            .iter()
            .filter(|(key, p)| key.as_str() != id && same_peer(p.address, pending.address))
            .count()
            >= 2
        {
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                "pairing request limit reached for this address",
            ));
        }
        let request_id = pending.request_id;
        pins.insert(id.to_owned(), pending);
        Ok(Self {
            host: h.clone(),
            device: id.to_owned(),
            request_id,
        })
    }

    pub(super) fn notify(&self, name: &str, peer: std::net::SocketAddr) {
        if may_notify_peer(peer.ip(), Instant::now()) {
            let (title, text) = crate::state::pairing_notice(name, peer.ip());
            butterpollo_win_io::tray::notify_pairing(&self.device, &title, &text);
        }
        crate::state::maybe_show_pairing_popup(
            &self.host,
            &self.device,
            self.request_id,
            name,
            peer,
        );
    }
}

impl Drop for PinGuard {
    fn drop(&mut self) {
        {
            let mut pins = self.host.pins.lock().unwrap_or_else(|e| e.into_inner());
            if pins
                .get(&self.device)
                .is_none_or(|p| p.request_id == self.request_id)
            {
                pins.remove(&self.device);
                butterpollo_win_io::tray::pairing_request_ended(&self.device);
            }
        }
        crate::state::dismiss_pairing_popup(Some(&self.request_id.to_string()));
    }
}

/// How many tray pairing notices one peer (an IPv4 address or an IPv6 /64, which a whole home
/// network may share) raises in [`NOTICE_WINDOW`]: enough for a request cancelled and tried again
/// or a second device of the same network, few enough that a device asking again and again
/// doesn't flood the desktop. The console lists every request.
const NOTICE_BURST: usize = 3;
const NOTICE_WINDOW: Duration = Duration::from_secs(30);
type Notices = std::collections::BTreeMap<std::net::IpAddr, Vec<Instant>>;
static NOTICES: std::sync::Mutex<Notices> = std::sync::Mutex::new(Notices::new());

/// Whether `peer` may raise the tray's pairing notice at `now`, and if so, counts it. Only a
/// notice that shows counts.
pub(super) fn may_notify(notices: &mut Notices, peer: std::net::IpAddr, now: Instant) -> bool {
    notices.retain(|_, shown| {
        shown.retain(|at| now.saturating_duration_since(*at) < NOTICE_WINDOW);
        !shown.is_empty()
    });
    let shown = notices
        .entry(crate::network::peer_group(peer.to_canonical()))
        .or_default();
    if shown.len() >= NOTICE_BURST {
        return false;
    }
    shown.push(now);
    true
}

pub(super) fn may_notify_peer(peer: std::net::IpAddr, now: Instant) -> bool {
    may_notify(&mut NOTICES.lock().unwrap(), peer, now)
}

/// Whether two peers count as one for the pairing limits: the same IPv4 address, or the same IPv6
/// /64, whose privacy addresses one device rotates through.
fn same_peer(a: std::net::IpAddr, b: std::net::IpAddr) -> bool {
    let group = |ip: std::net::IpAddr| crate::network::peer_group(ip.to_canonical());
    group(a) == group(b)
}

pub(super) fn is_same_peer(a: std::net::IpAddr, b: std::net::IpAddr) -> bool {
    same_peer(a, b)
}

pub fn pairing_id(id: &str, peer: std::net::IpAddr) -> String {
    format!(
        "{}_{}",
        hex::encode(crypto::hash(id.as_bytes())),
        hex::encode(crypto::hash(peer.to_canonical().to_string().as_bytes()))
    )
}
#[cfg(any(test, feature = "test-support"))]
pub async fn do_pair(
    h: Shared,
    args: &Args,
    peer: std::net::IpAddr,
) -> Result<Vec<(String, String)>> {
    // Test support has no connection to take a local address from: the peer is
    // taken to have arrived on one of this PC's addresses of its own kind, so
    // the CGNAT-neighbour check is judged at the HTTP route, which passes the
    // real `connection.local`.
    let peer_addr = std::net::SocketAddr::new(peer, 0);
    do_pair_peer(h, args, peer_addr, peer_addr).await
}

async fn do_pair_peer(
    h: Shared,
    args: &Args,
    peer_addr: std::net::SocketAddr,
    local_addr: std::net::SocketAddr,
) -> Result<Vec<(String, String)>> {
    let peer = peer_addr.ip().to_canonical();
    let id = args.get("uniqueid").context("missing uniqueid")?.clone();
    if id.is_empty()
        || id.len() > 256
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        bail!("invalid uniqueid");
    }
    // Moonlight shares wire IDs across devices; one LAN peer must not reserve
    // that ID for every other device waiting to pair.
    let id = pairing_id(&id, peer);
    if !h.config.read().unwrap().boolean("enable_pairing", true) {
        bail!("pairing is disabled");
    }
    if args.get("phrase").is_some_and(|s| s == "getservercert") {
        if !pairing_initiation_allowed(peer_addr, local_addr) {
            bail!("pairing is only available from the local network");
        }
        let text = args
            .get("clientcert")
            .context("missing client certificate")?;
        if text.len() > 32768 {
            bail!("certificate too large");
        }
        let certificate = String::from_utf8(hex::decode(text)?)?;
        crypto::verify_pairing_certificate(&certificate)?;
        let salt = hex::decode(args.get("salt").context("missing salt")?)?;
        if salt.len() < 16 || salt.len() > 32 {
            bail!("invalid salt length");
        }
        let name = args
            .get("devicename")
            .cloned()
            .unwrap_or("Moonlight Client".into());
        butterpollo_crypto::pairing::validate_device_name(&name)?;
        // Another device's request still waiting for its PIN, or in the
        // seconds of its handshake, is not replaced: the PIN typed for it
        // would reach this device instead.
        let waiting = h
            .pins
            .lock()
            .unwrap()
            .get(&id)
            .map(|p| (p.certificate.clone(), p.waiting()));
        let handshaking = h.pairings.lock().unwrap().sessions.get(&id).map(|p| {
            (
                p.certificate.clone(),
                p.created.elapsed() < Duration::from_secs(30),
            )
        });
        if another_device_pairing(
            waiting.as_ref().map(|(c, a)| (c.as_str(), *a)),
            &certificate,
        ) || another_device_pairing(
            handshaking.as_ref().map(|(c, a)| (c.as_str(), *a)),
            &certificate,
        ) {
            bail!("{ANOTHER_DEVICE_PAIRING_MSG}");
        }
        // A new certificate request replaces this device's unfinished
        // pairing, as in the previous host. Moonlight abandons a pairing after
        // a wrong PIN without telling the host, and its apps share one unique
        // ID, so the stale session refused every later attempt until restart.
        h.pairings.lock().unwrap().sessions.remove(&id);
        crate::pairing_approvals::failed(&h, &id);
        if h.pairings
            .lock()
            .unwrap()
            .sessions
            .values()
            .filter(|p| {
                p.peer.is_some_and(|theirs| same_peer(theirs, peer))
                    && p.created.elapsed() < Duration::from_secs(300)
            })
            .count()
            >= 2
        {
            bail!("pairing request limit reached for this address");
        }
        if let Some(auth) = args.get("otpauth") {
            let salt_text = args.get("salt").map_or("", String::as_str);
            // An invite's PIN (`crate::invites`): 128 bits derived from the link's secret. It
            // is spent only when the pairing completes, so a dropped handshake can try again.
            if let Some((invite, pin)) = crate::invites::matching(&h, auth, salt_text) {
                tracing::info!(client=%name, invite, %peer, "Pairing from an invite");
                let mut pair = Pairing::for_invite(id, name, certificate, &salt, &pin, invite)?;
                pair.peer = Some(peer);
                h.pairings.lock().unwrap().insert(pair)?;
                return Ok(vec![
                    ("paired".into(), "1".into()),
                    (
                        "plaincert".into(),
                        hex::encode(h.identity.certificate.as_bytes()),
                    ),
                ]);
            }
            // One-time PIN pairing (Artemis). A wrong hash still gets an
            // ordinary answer, with a random PIN that fails the next step.
            // The QR code's PIN and the one typed in Artemis are tried both.
            let matched = h.otp.lock().unwrap().take_matching(auth, salt_text, peer)?;
            let (pin, name, permission) = if let Some(otp) = matched {
                tracing::info!(client=%name, "Pairing with a one-time PIN");
                let name = if otp.device_name.is_empty() {
                    name
                } else {
                    otp.device_name
                };
                (otp.pin, name, otp.permission)
            } else {
                tracing::warn!(client=%name, "One-time PIN pairing failed");
                (
                    format!(
                        "{:04}",
                        rand::Rng::gen_range(&mut rand::thread_rng(), 0..10_000u16)
                    ),
                    name,
                    None,
                )
            };
            let mut pair = Pairing::new(id, name, certificate, &salt, &pin)?;
            pair.peer = Some(peer);
            pair.permission = permission;
            h.pairings.lock().unwrap().insert(pair)?;
            return Ok(vec![
                ("paired".into(), "1".into()),
                (
                    "plaincert".into(),
                    hex::encode(h.identity.certificate.as_bytes()),
                ),
            ]);
        }
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let guard = PinGuard::install(
            &h,
            &id,
            PendingPin::new(name.clone(), certificate.clone(), peer, sender),
        )
        .map_err(|(_, message)| anyhow::anyhow!(message))?;
        tracing::info!(client=%name,%peer,"Pairing PIN required in the web interface");
        guard.notify(&name, peer_addr);
        let response = tokio::time::timeout(Duration::from_secs(300), receiver).await;
        drop(guard);
        let (pin, name, permission, approver) = response
            .context("PIN entry timed out")?
            .context("pairing cancelled")?;
        let mut pair = Pairing::new(id, name, certificate, &salt, &pin)?;
        pair.peer = Some(peer);
        pair.permission = permission;
        pair.approver = approver;
        h.pairings.lock().unwrap().insert(pair)?;
        return Ok(vec![
            ("paired".into(), "1".into()),
            (
                "plaincert".into(),
                hex::encode(h.identity.certificate.as_bytes()),
            ),
        ]);
    }
    if args.get("phrase").is_some_and(|s| s == "pairchallenge") {
        return Ok(vec![("paired".into(), "1".into())]);
    }
    // A malformed step is refused before the pairing is touched: from any
    // other device it must not end someone else's pairing.
    enum Step {
        Challenge(Vec<u8>),
        Response(Vec<u8>),
        Secret(Vec<u8>),
    }
    let step = if let Some(v) = args.get("clientchallenge") {
        if v.len() != 32 {
            bail!("invalid challenge length");
        }
        Step::Challenge(hex::decode(v)?)
    } else if let Some(v) = args.get("serverchallengeresp") {
        if v.len() != 64 {
            bail!("invalid challenge response length");
        }
        Step::Response(hex::decode(v)?)
    } else if let Some(v) = args.get("clientpairingsecret") {
        // 16-byte client secret + RSA-2048..8192 PKCS#1 signature (256..=1024 bytes).
        if !(544..=2080).contains(&v.len()) || !v.len().is_multiple_of(2) {
            bail!("invalid pairing secret length");
        }
        Step::Secret(hex::decode(v)?)
    } else {
        bail!("unknown pairing phase")
    };
    let result = tokio::task::spawn_blocking(move || -> Result<Vec<(String, String)>> {
        let mut pairings = h.pairings.lock().unwrap();
        pairings.expire();
        let p = pairings
            .sessions
            .get_mut(&id)
            .context("no pending pairing")?;
        if p.peer.is_some_and(|started| started != peer) {
            bail!("this pairing was started from another address");
        }
        let result = (|| -> Result<Vec<(String, String)>> {
            match &step {
                Step::Challenge(challenge) => {
                    let response = p.client_challenge(&h.identity, challenge)?;
                    Ok(vec![
                        ("paired".into(), "1".into()),
                        ("challengeresponse".into(), hex::encode(response)),
                    ])
                }
                Step::Response(response) => {
                    let response = p.server_response(&h.identity, response)?;
                    Ok(vec![
                        ("paired".into(), "1".into()),
                        ("pairingsecret".into(), hex::encode(response)),
                    ])
                }
                Step::Secret(secret) if p.invite.is_some() => {
                    p.finish(secret)?;
                    finish_invite(&h, p, peer)
                }
                Step::Secret(secret) => {
                    p.finish(secret)?;
                    let mut state = h.paired.write().unwrap();
                    let perm = state.paired_device_permission(p.permission);
                    let extra = state.paired_device_extra(perm, p.permission);
                    let crate::pairing_approvals::Granted {
                        perm,
                        extra,
                        approver,
                    } = crate::pairing_approvals::capped(
                        &state,
                        p.approver.as_deref(),
                        perm,
                        extra,
                    )?;
                    let uuid = uuid::Uuid::new_v4().to_string();
                    state
                        .add(
                            &h.paired_path,
                            Client {
                                name: p.name.clone(),
                                cert: p.certificate.clone(),
                                uuid: uuid.clone(),
                                perm,
                                enabled: true,
                                extra,
                            },
                        )
                        .map_err(|error| error.context(crate::pairing_approvals::NotSaved))?;
                    drop(state);
                    tracing::info!(client=%p.name,"Client paired and saved");
                    let mut paired = serde_json::json!({"device": crate::webhooks::device(&uuid, &p.name), "transport": "moonlight"});
                    if let Some(approver) = &approver {
                        crate::pairing_approvals::paired(&h, &id, approver, &p.name, peer);
                        paired["approved_by"] =
                            crate::webhooks::device(&approver.uuid, &approver.name);
                    } else {
                        crate::pairing_approvals::paired_by_owner(&h, peer);
                    }
                    h.webhook("pairing.paired", paired);
                    Ok(vec![("paired".into(), "1".into())])
                }
            }
        })();
        if result.is_err() || matches!(step, Step::Secret(_)) {
            pairings.sessions.remove(&id);
        }
        if let Err(error) = &result {
            if let Some(revoked) = error.downcast_ref::<crate::pairing_approvals::ApproverRevoked>()
            {
                crate::pairing_approvals::approver_revoked(&h, &id, revoked.missing);
            } else if error.is::<crate::pairing_approvals::NotSaved>() {
                crate::pairing_approvals::not_saved(&h, &id);
            } else {
                // Any other step that fails still counts, malformed ones too: the PIN can
                // be worked out from an earlier reply, so a device must not choose to fail
                // in a way that costs it nothing.
                crate::pairing_approvals::failed(&h, &id);
            }
        }
        result
    })
    .await
    .context("pairing step stopped")?;
    if let Err(error) = &result
        && error.is::<crate::pairing_approvals::NotSaved>()
    {
        // Log on the async task (outside `spawn_blocking`) so both production and
        // task-scoped test log subscribers record the underlying save error while
        // Moonlight hears only the generic `NotSaved` wording.
        tracing::error!(error = %format!("{error:#}"), "a Moonlight device could not be saved");
    }
    result
}

/// The end of a pairing that answered an invite: the invite is spent, and the device is paired as
/// an invited guest (`butterpollo_session::invites`), never with a first device's rights. A device
/// already paired on its own keeps its rights.
fn finish_invite(
    h: &Shared,
    p: &butterpollo_crypto::pairing::Pairing,
    peer: std::net::IpAddr,
) -> Result<Vec<(String, String)>> {
    let invite = p.invite.context("not an invite's pairing")?;
    complete_invite_pairing(h, invite, &p.name, &p.certificate, peer)?;
    Ok(vec![("paired".into(), "1".into())])
}

pub(super) fn complete_invite_pairing(
    h: &Shared,
    invite: u32,
    name: &str,
    certificate: &str,
    peer: std::net::IpAddr,
) -> Result<()> {
    let der = crypto::certificate_der(certificate)?;
    let mut state = h.paired.write().unwrap();
    let existing = state
        .clients
        .iter()
        .find(|c| c.der().is_ok_and(|b| crypto::equal(&b, &der)))
        .map(|c| c.uuid.clone());
    let uuid = existing
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let (perm, guest) = crate::invites::entitle(h, &state, invite)?;
    let before = state.clone();
    let mut extra = std::collections::BTreeMap::new();
    extra.insert(
        butterpollo_session::invites::MARKER.to_owned(),
        guest.marker(),
    );
    state
        .add(
            &h.paired_path,
            Client {
                name: name.to_owned(),
                cert: certificate.to_owned(),
                uuid: uuid.clone(),
                perm,
                enabled: true,
                extra,
            },
        )
        .map_err(|error| {
            tracing::error!(error = %format!("{error:#}"), "an invited device could not be saved");
            error.context(crate::pairing_approvals::NotSaved)
        })?;
    let mut applied_invite = existing.is_none();
    if existing.is_some() {
        let mut next = state.clone();
        if let Some(client) = next.clients.iter_mut().find(|c| c.uuid == uuid)
            && crate::invites::apply(client, perm, guest)
        {
            next.save(&h.paired_path)?;
            *state = next;
            applied_invite = true;
        }
    }
    if !applied_invite {
        // An already-paired full client keeps its own pairing without burning a single-use invite.
        drop(state);
        tracing::info!(
            client = %name,
            invite,
            %peer,
            "already-paired device redeemed an invite; keeping existing pairing and leaving invite unspent"
        );
        return Ok(());
    }
    // Spent only now: a device that could not be saved leaves the link usable. `paired` is still
    // held, so no other pairing took it meanwhile; one taken back or ended in between pairs
    // nothing.
    if let Err(error) = crate::invites::spend(h, invite, &uuid, name) {
        // In memory whatever the disk says: a save that fails here must not leave the device
        // paired for a link that was taken back.
        let saved = before.save(&h.paired_path);
        *state = before;
        if let Err(save_error) = saved {
            tracing::error!(error = %format!("{save_error:#}"), "an unspent invite's device could not be removed from the saved list");
        }
        return Err(error);
    }
    drop(state);
    tracing::info!(client=%name, invite, %peer, until = guest.until, "device paired from an invite");
    crate::internet_play::refresh(h);
    h.webhook(
        "pairing.paired",
        serde_json::json!({"device": crate::webhooks::device(&uuid, name), "transport": "invite"}),
    );
    Ok(())
}

pub(super) async fn unpair(
    State(h): State<Shared>,
    Extension(connection): Extension<Connection>,
) -> Response {
    // Only a paired client's own certificate can unpair it; anything else is
    // answered like Vibepollo, with nothing removed. That goes for an approval
    // in flight too: Moonlight sends this after a wrong PIN, but without a
    // certificate, so it proves nothing about who is asking.
    let Ok(client) = authenticated(&h, &connection, 0) else {
        return xml(200, &[("unpaired", "0".into())], None);
    };
    // From either of its screens, the device goes, with both screens' streams.
    let device = butterpollo_session::state::device_uuid(&client.uuid).to_owned();
    let outcome = tokio::task::spawn_blocking(move || {
        h.unpair_with_network_history(Some(&device))?;
        end_device(&h, &device);
        h.notify_webrtc_clients_changed();
        release_device(&h, &device);
        Ok::<_, anyhow::Error>(())
    })
    .await;
    match outcome {
        Ok(Ok(())) => xml(200, &[("unpaired", "1".into())], None),
        Ok(Err(e)) => xml(500, &[("unpaired", "0".into())], Some(e.to_string())),
        Err(e) => xml(500, &[("unpaired", "0".into())], Some(e.to_string())),
    }
}

#[cfg(test)]
mod notice_tests {
    use super::*;

    #[test]
    fn one_peer_raises_three_tray_notices_per_30_seconds_across_its_ipv6_prefix() {
        let mut notices = Notices::new();
        let start = Instant::now();
        let ip = |text: &str| text.parse::<std::net::IpAddr>().unwrap();
        assert!(may_notify(&mut notices, ip("fd00:1:2:3::1"), start));
        // A request tried again and a second device of the same /64 still raise theirs.
        let soon = start + Duration::from_secs(5);
        assert!(may_notify(&mut notices, ip("fd00:1:2:3::1"), soon));
        assert!(may_notify(&mut notices, ip("fd00:1:2:3:aaaa::9"), soon));
        // A fourth within the window, from any address of the prefix, waits.
        assert!(!may_notify(&mut notices, ip("fd00:1:2:3:bbbb::7"), soon));
        // Another prefix and an IPv4 peer have their own count, however the address is written.
        assert!(may_notify(&mut notices, ip("fd00:1:2:4::1"), soon));
        for _ in 0..NOTICE_BURST {
            assert!(may_notify(&mut notices, ip("::ffff:192.168.4.9"), soon));
        }
        assert!(!may_notify(&mut notices, ip("192.168.4.9"), soon));
        // The first notice leaves the window: one more may show.
        assert!(may_notify(
            &mut notices,
            ip("fd00:1:2:3::2"),
            start + NOTICE_WINDOW
        ));
        assert!(!may_notify(
            &mut notices,
            ip("fd00:1:2:3::2"),
            start + NOTICE_WINDOW
        ));
    }

    #[test]
    fn legacy_pairing_initiation_is_local_network_only() {
        use std::net::SocketAddr;
        let addr = |text: &str| text.parse::<SocketAddr>().unwrap();
        // This PC, a LAN address, carrier-grade NAT (Tailscale) reaching this
        // PC's own shared-space address, and a unique-local IPv6 address may
        // start a legacy pairing, as a stock LAN client does.
        for (peer, local) in [
            ("127.0.0.1:47984", "127.0.0.1:47984"),
            ("192.168.4.20:5000", "192.168.4.69:47984"),
            ("10.0.0.2:9", "10.0.0.1:47984"),
            ("100.64.1.2:9", "100.64.1.1:47984"),
            ("[::1]:9", "[::1]:47984"),
            ("[fd00:1:2:3::1]:9", "[fd00::1]:47984"),
        ] {
            assert!(
                pairing_initiation_allowed(addr(peer), addr(local)),
                "{peer} on {local}"
            );
        }
        // An internet peer may not: it would get the offline PIN oracle.
        for (peer, local) in [
            ("8.8.8.8:5000", "192.168.4.69:47984"),
            ("203.0.113.9:47984", "192.168.4.69:47984"),
            // A CGNAT neighbour is in the same 100.64/10 space by address, but
            // arriving on this PC's LAN address puts it on the internet side
            // of the NAT, not on the local network: refused like `/play`.
            ("100.64.1.2:9", "192.168.4.69:47984"),
            ("100.64.1.2:9", "127.0.0.1:47984"),
        ] {
            assert!(
                !pairing_initiation_allowed(addr(peer), addr(local)),
                "{peer} on {local}"
            );
        }
    }

    #[test]
    fn the_pairing_limits_count_an_ipv6_prefix_as_one_peer() {
        let ip = |text: &str| text.parse::<std::net::IpAddr>().unwrap();
        assert!(same_peer(ip("fd00:1:2:3::1"), ip("fd00:1:2:3:ffff::2")));
        assert!(!same_peer(ip("fd00:1:2:3::1"), ip("fd00:1:2:4::1")));
        assert!(same_peer(ip("::ffff:10.0.0.2"), ip("10.0.0.2")));
        assert!(!same_peer(ip("10.0.0.2"), ip("10.0.0.3")));
    }

    #[test]
    fn complete_invite_pairing_matches_existing_client_by_der_without_burning_invite() {
        let f = crate::state::test_support::Fixture::new();
        let identity = crypto::Identity::generate().unwrap();
        let uuid = "paired-full-uuid";
        f.host
            .paired
            .write()
            .unwrap()
            .add(
                &f.host.paired_path,
                Client {
                    name: "Steam Deck".into(),
                    cert: identity.certificate.clone(),
                    uuid: uuid.into(),
                    perm: u32::MAX,
                    enabled: true,
                    extra: Default::default(),
                },
            )
            .unwrap();

        let created = crate::invites::create(&f.host, None, None, None).unwrap();
        let reformatted = format!(
            "  {}\r\n",
            identity.certificate.trim().replace('\n', "\r\n")
        );
        complete_invite_pairing(
            &f.host,
            created.id,
            "Steam Deck Renamed",
            &reformatted,
            "127.0.0.1".parse().unwrap(),
        )
        .unwrap();

        let paired = f.host.paired.read().unwrap();
        assert_eq!(paired.clients.len(), 1);
        assert_eq!(paired.clients[0].uuid, uuid);
        assert_eq!(paired.clients[0].perm, u32::MAX);
        assert!(
            butterpollo_session::invites::invited_guest(&paired.clients[0]).is_none(),
            "existing full client must not be marked as an invite guest"
        );
        drop(paired);
        assert!(
            crate::invites::revoke(&f.host, created.id),
            "single-use invite must stay unspent when redeemed by an already-paired client"
        );
    }
}
