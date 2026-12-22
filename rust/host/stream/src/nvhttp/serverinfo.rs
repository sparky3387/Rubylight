//! `/serverinfo`: what the host says of itself to a paired and to an unpaired device, and the facts it caches for that.

use super::*;

pub(super) type ServerInfoRoute = Option<(std::net::IpAddr, std::net::SocketAddr)>;
pub(super) type ServerInfoFacts = (String, u64, bool);

#[derive(Default)]
pub struct ServerInfoCache {
    pub entries: HashMap<ServerInfoRoute, (Instant, ServerInfoFacts)>,
}
impl ServerInfoCache {
    pub fn get(&mut self, route: ServerInfoRoute, now: Instant) -> Option<ServerInfoFacts> {
        self.entries
            .retain(|_, (at, _)| now.duration_since(*at) < Duration::from_secs(10));
        self.entries.get(&route).map(|(_, facts)| facts.clone())
    }
}

pub(super) async fn network_path(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
) -> Response {
    if authenticated_viewer(&h, &c).is_err() {
        return ([(header::CACHE_CONTROL, "no-store")], StatusCode::FORBIDDEN).into_response();
    }
    let report = crate::network_path::inspect(c.peer.ip().to_canonical()).await;
    if authenticated_viewer(&h, &c).is_err() {
        return ([(header::CACHE_CONTROL, "no-store")], StatusCode::FORBIDDEN).into_response();
    }
    ([(header::CACHE_CONTROL, "no-store")], axum::Json(report)).into_response()
}

pub(super) async fn hardware_metrics(
    State(h): State<Shared>,
    Extension(connection): Extension<Connection>,
) -> Response {
    let result = match authenticated_viewer(&h, &connection) {
        Ok(client) => {
            let result = crate::telemetry::sample(&h, client.uuid).await;
            if authenticated_viewer(&h, &connection).is_err() {
                Err((StatusCode::FORBIDDEN, "An authenticated viewer is required"))
            } else {
                result
            }
        }
        Err(_) => Err((StatusCode::FORBIDDEN, "An authenticated viewer is required")),
    };
    let response = match result {
        Ok(value) => (StatusCode::OK, axum::Json(value)),
        Err((status, error)) => (status, axum::Json(json!({"error": error}))),
    };
    ([(header::CACHE_CONTROL, "no-store")], response).into_response()
}
/// `GET /internet-play/v1` (`docs/internet-play.md`): what a paired device keeps to reach this
/// PC from outside its network. Paired HTTPS only: it carries the device's rendezvous secret.
pub(super) async fn internet_play(
    State(h): State<Shared>,
    Extension(connection): Extension<Connection>,
) -> Response {
    let client = match authenticated(&h, &connection, 0) {
        Ok(client) => client,
        Err(error) => {
            return (
                StatusCode::UNAUTHORIZED,
                axum::Json(json!({"error": error.to_string()})),
            )
                .into_response();
        }
    };
    let state = h.clone();
    match tokio::task::spawn_blocking(move || crate::internet_play::describe(&state, &client.cert))
        .await
    {
        Ok(Ok(value)) => ([(header::CACHE_CONTROL, "no-store")], axum::Json(value)).into_response(),
        Ok(Err(error)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(json!({"error": format!("{error:#}")})),
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
pub(super) async fn serverinfo(
    State(h): State<Shared>,
    Extension(connection): Extension<Connection>,
    headers: axum::http::HeaderMap,
) -> Response {
    h.request_codec_probe();
    let deadline = Instant::now() + STARTUP_CODEC_WAIT;
    h.wait_for_startup_codecs(STARTUP_CODEC_WAIT).await;
    // The `Packed444Modes` below is what the startup probe found: a client that connects at
    // once would otherwise cache none. A launch does not wait for it.
    h.wait_for_startup_packed(deadline).await;
    let config = h.config_snapshot();
    let client = authenticated(&h, &connection, 0).ok();
    let device_config = client
        .as_ref()
        .and_then(|client| crate::stream::device_config(&h, client).ok());
    if let Some(client) = &client {
        note_client_agent(
            &h,
            butterpollo_session::state::device_uuid(&client.uuid),
            &headers,
        );
    }
    let paired = client.is_some();
    // The peer port does not affect the routed interface. Keep its IPv6 scope.
    let mut peer = connection.peer;
    peer.set_port(0);
    let route = paired.then_some((connection.local.ip(), peer));
    let cached = h
        .serverinfo_cache
        .lock()
        .unwrap()
        .get(route, Instant::now());
    let (mac, pyrowave_link, driver_ready) = match cached {
        Some(facts) => facts,
        None => {
            let h = h.clone();
            tokio::task::spawn_blocking(move || {
                if let Some(facts) = h
                    .serverinfo_cache
                    .lock()
                    .unwrap()
                    .get(route, Instant::now())
                {
                    return facts;
                }
                // Unpaired requests never query or cache a private MAC or route.
                let (mac, link) = route.map_or_else(
                    || ("00:00:00:00:00:00".into(), 0),
                    |(local, peer)| {
                        (
                            butterpollo_win_io::net::local_mac(local)
                                .unwrap_or_else(|_| "00:00:00:00:00:00".into()),
                            butterpollo_win_io::net::routed_link_bps(peer) / 1_000_000,
                        )
                    },
                );
                let facts = (mac, link, virtual_display_available());
                h.serverinfo_cache
                    .lock()
                    .unwrap()
                    .entries
                    .insert(route, (Instant::now(), facts.clone()));
                facts
            })
            .await
            .unwrap_or_else(|_| ("00:00:00:00:00:00".into(), 0, false))
        }
    };
    let windows_11 = butterpollo_win_display::display::virtual_display_os();
    let offered_config = device_config.as_ref().unwrap_or(&config);
    if let Err(error) = crate::extensions::probe_serverinfo_audio(offered_config).await {
        tracing::warn!(error = %format!("{error:#}"), "Dolby Digital audio is not offered: FFmpeg was not probed");
    }
    serverinfo_response(
        &h,
        &connection,
        &headers,
        &config,
        Some(offered_config),
        client.as_ref(),
        windows_11,
        mac,
        pyrowave_link,
        driver_ready,
    )
}
/// Keeps what the device's client calls itself, for the console's warning
/// about known-broken client builds. A request without one clears it.
fn note_client_agent(h: &Shared, uuid: &str, headers: &axum::http::HeaderMap) {
    let agent = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().chars().take(256).collect::<String>())
        .unwrap_or_default();
    let mut agents = h.client_agents.lock().unwrap();
    if agent.is_empty() {
        agents.remove(uuid);
    } else {
        agents.insert(uuid.to_owned(), agent);
    }
}
#[allow(clippy::too_many_arguments)]
pub fn serverinfo_response(
    h: &Shared,
    connection: &Connection,
    headers: &axum::http::HeaderMap,
    config: &butterpollo_config::config::Config,
    offered_config: Option<&butterpollo_config::config::Config>,
    client: Option<&Client>,
    windows_11: bool,
    mac: String,
    pyrowave_link: u64,
    driver_ready: bool,
) -> Response {
    let ports = config.ports().unwrap();
    let paired = client.is_some();
    let (limiter, virtual_limiter, limit) = butterpollo_media_policy::framegen::advertised(
        config,
        config.virtual_display_mode(windows_11) != "disabled",
    );
    let permission = client.as_ref().map_or(0, |client| client.perm);
    // Artemis lists these commands; a client runs one by its index: the
    // host-wide ones, then the running app's own (`menu_commands`).
    let commands: Vec<String> = if permission & 0x0010_0000 != 0 {
        crate::process::pc_command_names(h, config)
    } else {
        Vec::new()
    };
    // Moonlight stores LocalIP as the IPv4 LAN address; over IPv6 it expects
    // GFE's placeholder, as Vibepollo sends.
    let local_ip = match connection.local.ip().to_canonical() {
        std::net::IpAddr::V6(_) => "127.0.0.1".to_owned(),
        v4 => v4.to_string(),
    };
    let game = remote_game(h);
    // GameStream's public state is scoped to the requesting client. Local
    // maintenance needs the actual session counts, including queued launches.
    let local = crate::network::browser_on_this_pc(connection.peer, connection.local, headers);
    let (session_count, pending_count) = if local {
        let mut sessions = h.sessions.lock().unwrap();
        let expired = sessions.expire();
        let counts = (
            sessions.active.len().to_string(),
            sessions.pending.len().to_string(),
        );
        drop(sessions);
        if !expired.is_empty() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(move || drop(expired));
            } else {
                drop(expired);
            }
        }
        counts
    } else {
        (String::new(), String::new())
    };
    // Runtime changes affect every stream of this client; the minima keep a
    // controller's initialization from raising one stream to another's rate.
    let (encoder_bitrate, initial_encoder_bitrate) = client
        .filter(|client| client.perm & VIEW != 0)
        .and_then(|client| {
            h.sessions
                .lock()
                .unwrap()
                .active
                .values()
                .filter(|session| {
                    session.launch.client.uuid == client.uuid
                        && session.launch.role != Role::InputOnly
                        && !session.stopping()
                })
                .map(|session| {
                    (
                        session.bitrate.load(std::sync::atomic::Ordering::Acquire),
                        session.config.bitrate_kbps,
                    )
                })
                .reduce(|(current, initial), (next_current, next_initial)| {
                    (current.min(next_current), initial.min(next_initial))
                })
        })
        .unwrap_or((0, 0));
    let current = game
        .as_ref()
        .filter(|game| {
            client.as_ref().is_some_and(|client| {
                (device_uuid(&game.owner) == device_uuid(&client.uuid)
                    && remote_owner(h, &client.uuid) == butterpollo_session::remote::Owner::None)
                    || h.confirmations.lock().unwrap().active(
                        &client.uuid,
                        butterpollo_session::remote::Confirmation::Replace,
                        &game.generation,
                    )
            })
        })
        .map_or(0, |game| game.app.id);
    let current_uuid = game
        .as_ref()
        .filter(|game| game.app.id == current && current != 0)
        .map(|game| game.app.uuid.clone())
        .unwrap_or_default();
    let mut fields = vec![
        (
            "NetworkPathVersion",
            u8::from(permission & VIEW != 0).to_string(),
        ),
        (
            "HardwareMetricsVersion",
            u8::from(permission & VIEW != 0 && config.hardware_metrics()).to_string(),
        ),
        // 0 for plain HTTP and unpaired requests; the native API
        // (`docs/native-api.md`) answers paired HTTPS only.
        (
            rubylight_native_api::SERVERINFO_FIELD,
            if paired {
                rubylight_native_api::API_VERSION
            } else {
                0
            }
            .to_string(),
        ),
        ("hostname", crate::network::host_name(config)),
        // Matches Vibepollo 2.23.1 / Vibeshine 2.25.1 so clients can tailor OS-specific shortcut hints.
        ("HostPlatform", "windows".into()),
        ("appversion", "7.1.431.-1".into()),
        ("GfeVersion", "3.23.0.74".into()),
        ("uniqueid", h.paired.read().unwrap().unique_id.clone()),
        ("HttpsPort", ports.https.to_string()),
        ("ExternalPort", ports.http.to_string()),
        ("PairStatus", u8::from(paired).to_string()),
        ("currentgame", current.to_string()),
        ("currentgameuuid", current_uuid),
        (
            "state",
            if current == 0 {
                "SUNSHINE_SERVER_FREE"
            } else {
                "SUNSHINE_SERVER_BUSY"
            }
            .into(),
        ),
        ("LocalIP", local_ip),
        ("mac", mac),
        (
            "MaxLumaPixelsHEVC",
            if h.codecs.load(std::sync::atomic::Ordering::Acquire) & 0x100 != 0 {
                "1869449984"
            } else {
                "0"
            }
            .into(),
        ),
        (
            "ServerCodecModeSupport",
            (h.codecs.load(std::sync::atomic::Ordering::Acquire) & !0x40000000).to_string(),
        ),
        ("RustHostVersion", env!("CARGO_PKG_VERSION").into()),
        ("RustHostEncoderBitrateKbps", encoder_bitrate.to_string()),
        (
            "RustHostInitialEncoderBitrateKbps",
            initial_encoder_bitrate.to_string(),
        ),
        // Why this device's latest stream failed, in the host's words: Moonlight
        // shows only the termination code, Nightjar asks for this after it.
        (
            "RustHostLastFailure",
            client
                .and_then(|client| h.last_failure(&client.uuid))
                .unwrap_or_default(),
        ),
        ("RustHostSessionCount", session_count),
        ("RustHostPendingSessionCount", pending_count),
        (
            "RustHostApplicationActive",
            if local {
                u8::from(game.is_some() || h.workstation_busy()).to_string()
            } else {
                String::new()
            },
        ),
        (
            "RustHostProfile",
            if local {
                butterpollo_session::migration::profile_id(&h.directory)
            } else {
                String::new()
            },
        ),
        ("PyroWaveHostLinkMbps", pyrowave_link.to_string()),
        (
            "PyroWaveBandwidthProbeBytes",
            if paired { "33554432" } else { "0" }.into(),
        ),
        // `/pyrowave-udp-probe`, as Vibeshine serves it, and its wire budget:
        // a PyroWave bitrate is the stream's total on the wire, and each
        // record-framed picture gets what remains after packet overhead and
        // one critical block's parity (`pyrowave::budget`). Nonary's
        // calibration converts its measured total with the same two values.
        ("PyroWaveUdpProbeVersion", u8::from(paired).to_string()),
        ("PyroWaveUdpHandshakeVersion", u8::from(paired).to_string()),
        ("PyroWaveUdpProbeBurstVersion", u8::from(paired).to_string()),
        ("PyroWaveWireBudgetVersion", u8::from(paired).to_string()),
        (
            "PyroWaveCriticalFecPercentage",
            if paired {
                config.pyrowave_fec_percentage().clamp(0, 100).to_string()
            } else {
                String::new()
            },
        ),
        (
            "PyroWaveMinParityShards",
            if paired {
                butterpollo_media_policy::pyrowave::MIN_PARITY_SHARDS.to_string()
            } else {
                String::new()
            },
        ),
        ("Permission", permission.to_string()),
        ("FrameLimiterSupported", "1".into()),
        ("FrameLimiterEnabled", u8::from(limiter).to_string()),
        (
            "VirtualDisplayFrameLimiterEnabled",
            u8::from(virtual_limiter).to_string(),
        ),
        ("FrameLimiterFpsLimitMilliHz", limit.to_string()),
        // Artemis offers virtual-display launches only when capable.
        (
            "VirtualDisplayCapable",
            (config.virtual_display_mode(windows_11) != "disabled").to_string(),
        ),
        ("VirtualDisplayDriverReady", driver_ready.to_string()),
        ("ControllerPreparation", "1".into()),
        (
            "VirtualDisplayHDRCapable",
            (config.virtual_display_mode(windows_11) != "disabled"
                && h.codecs.load(std::sync::atomic::Ordering::Acquire)
                    & (0x200 | 0x20000 | 0x2000000 | 0x4000000)
                    != 0)
                .to_string(),
        ),
        // The web console ships the Devices page and global pending banner, so Nightjar may use
        // this host's pre-pairing guidance copy. Informational only, and sent unpaired too.
        ("PairingGuide", "1".into()),
    ];
    // Sleep PC (`/power-actions/v1`), for paired HTTPS clients only, as in
    // Vibepollo. Stock Moonlight ignores these.
    if let Some(client) = client {
        fields.extend([
            (
                "PowerActionVersion",
                butterpollo_session::power_action::VERSION.to_string(),
            ),
            ("SleepSupported", u8::from(h.power.supported()).to_string()),
            ("SleepAllowed", u8::from(client.allows_sleep()).to_string()),
        ]);
        // Play over the internet: Moonlight keeps ExternalIP as the PC's remote address, and
        // Nightjar fetches `/internet-play/v1` when the version is set. Paired only: the
        // public address is the owner's.
        // A device paired from an invite has it while its time lasts, with the setting off too.
        let internet_play = crate::internet_play::enabled_for(config, client);
        if (internet_play || config.boolean("upnp", false))
            && let Some(external) = crate::internet_play::external_ipv4()
        {
            fields.push(("ExternalIP", external.to_string()));
        }
        fields.push((
            crate::internet_play::SERVERINFO_FIELD,
            if internet_play {
                crate::internet_play::VERSION
            } else {
                0
            }
            .to_string(),
        ));
    }
    // DESCRIBE's `packed444Modes` mask, from the startup probe and the probe
    // after a save of codec settings, so a client
    // can leave out a packed mode before /launch instead of after it.
    fields.push((
        "Packed444Modes",
        h.packed_modes
            .load(std::sync::atomic::Ordering::Acquire)
            .to_string(),
    ));
    let owned_device_config;
    let offered_config = match offered_config {
        Some(offered) => offered,
        None => {
            owned_device_config =
                client.and_then(|client| crate::stream::device_config(h, client).ok());
            owned_device_config.as_ref().unwrap_or(config)
        }
    };
    fields.extend(crate::extensions::offered(h, offered_config).serverinfo_fields());
    fields.extend(commands.into_iter().map(|name| ("ServerCommand", name)));
    xml(200, &fields, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    async fn serverinfo_xml_with_headers(
        h: &Shared,
        headers: &axum::http::HeaderMap,
        client: Option<&Client>,
    ) -> String {
        let connection = Connection {
            local: "127.0.0.1:47984".parse().unwrap(),
            peer: "127.0.0.1:50000".parse().unwrap(),
            certificate: None,
            tls: true,
            second_screen: false,
        };
        let config = h.config_snapshot();
        let response = serverinfo_response(
            h,
            &connection,
            headers,
            &config,
            None,
            client,
            true,
            "00:00:00:00:00:00".into(),
            1000,
            true,
        );
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    async fn serverinfo_xml(h: &Shared, client: Option<&Client>) -> String {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(axum::http::header::HOST, "127.0.0.1:47984".parse().unwrap());
        serverinfo_xml_with_headers(h, &headers, client).await
    }

    #[tokio::test]
    async fn serverinfo_always_advertises_audio_passthrough_codecs() {
        let tag = format!(
            "<{}>",
            rubylight_protocol::audio_ext::CODECS_SERVERINFO_FIELD
        );
        let f = crate::state::test_support::Fixture::new();
        let plain = f.client(u32::MAX);
        let unpaired_body = serverinfo_xml(&f.host, None).await;
        assert!(
            unpaired_body.contains(&tag),
            "serverinfo must advertise {tag}: {unpaired_body}"
        );
        let plain_body = serverinfo_xml(&f.host, Some(&plain)).await;
        assert!(
            plain_body.contains(&tag),
            "paired serverinfo must advertise {tag}: {plain_body}"
        );
        assert!(
            unpaired_body.contains("<HostPlatform>windows</HostPlatform>"),
            "unpaired serverinfo must advertise HostPlatform: {unpaired_body}"
        );
        assert!(
            plain_body.contains("<HostPlatform>windows</HostPlatform>"),
            "paired serverinfo must advertise HostPlatform: {plain_body}"
        );
        let gamepad_override_tag = format!(
            "<{}>{}</{}>",
            rubylight_protocol::gamepad_override::GAMEPAD_OVERRIDE_SERVERINFO_FIELD,
            rubylight_protocol::gamepad_override::GAMEPAD_OVERRIDE_VERSION,
            rubylight_protocol::gamepad_override::GAMEPAD_OVERRIDE_SERVERINFO_FIELD,
        );
        assert!(
            unpaired_body.contains(&gamepad_override_tag),
            "unpaired serverinfo must advertise {gamepad_override_tag}: {unpaired_body}"
        );
        assert!(
            plain_body.contains(&gamepad_override_tag),
            "paired serverinfo must advertise {gamepad_override_tag}: {plain_body}"
        );
    }

    #[tokio::test]
    async fn serverinfo_advertises_exact_pairing_guide_for_unpaired_and_paired_devices() {
        let f = crate::state::test_support::Fixture::new();
        let plain = f.client(u32::MAX);
        for (label, client) in [("unpaired", None), ("paired", Some(&plain))] {
            let body = serverinfo_xml(&f.host, client).await;
            assert_eq!(
                body.matches("<PairingGuide>1</PairingGuide>").count(),
                1,
                "{label} serverinfo must advertise the exact PairingGuide 1: {body}"
            );
            assert_eq!(
                body.matches("<PairingGuide").count(),
                1,
                "{label} serverinfo must advertise PairingGuide once: {body}"
            );
        }
    }

    #[tokio::test]
    async fn serverinfo_denies_local_trust_when_forwarded_or_foreign_origin_present() {
        let f = crate::state::test_support::Fixture::new();
        let mut clean = axum::http::HeaderMap::new();
        clean.insert(axum::http::header::HOST, "127.0.0.1:47984".parse().unwrap());
        let direct_body = serverinfo_xml_with_headers(&f.host, &clean, None).await;
        assert!(
            direct_body.contains("<RustHostApplicationActive>0</RustHostApplicationActive>"),
            "direct loopback must show local fields: {direct_body}"
        );

        let mut proxied = clean;
        proxied.insert("x-forwarded-for", "203.0.113.7".parse().unwrap());
        let proxied_body = serverinfo_xml_with_headers(&f.host, &proxied, None).await;
        assert!(
            !proxied_body.contains("<RustHostApplicationActive>0</RustHostApplicationActive>"),
            "forwarded request on loopback must not count as local: {proxied_body}"
        );
    }

    #[tokio::test]
    async fn serverinfo_fills_host_profile_for_matching_port_and_blanks_portless_host() {
        let f = crate::state::test_support::Fixture::new();
        let expected = butterpollo_session::migration::profile_id(&f.host.directory);
        assert!(!expected.is_empty());
        let expected_tag = format!("<RustHostProfile>{expected}</RustHostProfile>");

        let mut with_port = axum::http::HeaderMap::new();
        with_port.insert(axum::http::header::HOST, "127.0.0.1:47984".parse().unwrap());
        let with_port_body = serverinfo_xml_with_headers(&f.host, &with_port, None).await;
        assert!(
            with_port_body.contains(&expected_tag),
            "Host with matching port must fill RustHostProfile: {with_port_body}"
        );

        let mut portless = axum::http::HeaderMap::new();
        portless.insert(axum::http::header::HOST, "127.0.0.1".parse().unwrap());
        let portless_body = serverinfo_xml_with_headers(&f.host, &portless, None).await;
        assert!(
            portless_body.contains("<RustHostProfile></RustHostProfile>"),
            "portless Host on non-default port must blank RustHostProfile: {portless_body}"
        );
        assert!(
            !portless_body.contains(&expected_tag),
            "portless Host must not leak profile id: {portless_body}"
        );
    }

    #[tokio::test]
    async fn serverinfo_reports_workstation_busy_to_local_setup_without_breaking_moonlight() {
        let f = crate::state::test_support::Fixture::new();
        let idle_local = serverinfo_xml(&f.host, None).await;
        assert!(idle_local.contains("<RustHostApplicationActive>0</RustHostApplicationActive>"));
        assert!(idle_local.contains("<state>SUNSHINE_SERVER_FREE</state>"));

        // While Work setup/session is busy, local setup receives RustHostApplicationActive=1
        // while Moonlight's public state/currentgame stays unaffected.
        f.host.work_setup.set_busy_for_test(true);
        let busy_local = serverinfo_xml(&f.host, None).await;
        assert!(
            busy_local.contains("<RustHostApplicationActive>1</RustHostApplicationActive>"),
            "local serverinfo must report active Work so setup does not stop the service: {busy_local}"
        );
        assert!(busy_local.contains("<state>SUNSHINE_SERVER_FREE</state>"));
        assert!(busy_local.contains("<currentgame>0</currentgame>"));

        // Non-local callers still get blank local maintenance fields.
        let mut forwarded = axum::http::HeaderMap::new();
        forwarded.insert(axum::http::header::HOST, "127.0.0.1:47984".parse().unwrap());
        forwarded.insert("x-forwarded-for", "203.0.113.9".parse().unwrap());
        let remote_body = serverinfo_xml_with_headers(&f.host, &forwarded, None).await;
        assert!(remote_body.contains("<RustHostApplicationActive></RustHostApplicationActive>"));

        f.host.work_setup.set_busy_for_test(false);
        let cleared = serverinfo_xml(&f.host, None).await;
        assert!(cleared.contains("<RustHostApplicationActive>0</RustHostApplicationActive>"));
    }
}
