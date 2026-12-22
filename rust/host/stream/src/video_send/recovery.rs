//! Shared pacing decisions for encoder admission and both conventional send paths.
use super::link_watch::RouteScope;
use crate::state::Session;
use butterpollo_config::config::{Config, PacketPacing};
use butterpollo_media_policy::{
    network_pacing, packet::VideoPacketizer, stream_policy::SendLossRecovery,
};
use butterpollo_win_io::net::{BatchDropDelta, Link};
use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};

pub(crate) const SEND_CONGESTION_WARNING: &str = "The PC could not send the video fast enough (its CPU or network adapter fell behind), so video packets were dropped. You may see stutter or recovery frames; close other work on the PC, or lower the bitrate, resolution or frame rate. The log includes the socket error code.";
pub(crate) const ROUTE_UNAVAILABLE_WARNING: &str = "The network route to this device is unavailable, so video packets could not be sent. Streaming will resume once the network connection returns. The log includes the socket error code.";

/// Handle a video block or batch that could not recover within FEC. When every drop in the
/// batch happened because the route to the client is down, suppress keyframe storms and remember
/// the outage until a frame gets through again.
pub(crate) fn on_block_unrecoverable(
    session: &Session,
    send_loss: &mut SendLossRecovery,
    now: Instant,
    period: Duration,
    reached_socket: bool,
    non_route_unrecoverable: bool,
    batch_drops: BatchDropDelta,
) {
    if !non_route_unrecoverable && batch_drops.route_unavailable > 0 {
        send_loss.route_unavailable();
    } else if send_loss.lost(now, period, reached_socket) {
        session.request_send_loss_recovery();
    }
}

#[derive(Clone, Copy)]
pub(crate) struct FrameDrop {
    pub wire_frame: u32,
    pub idr: bool,
    pub non_route_unrecoverable: bool,
    pub reached_socket: bool,
    pub abandoned: usize,
    pub drops: BatchDropDelta,
}

/// Account for frame-level send drops at the end of a frame: avoid keyframe-loss pacing latches
/// and congestion warnings when drops came only from an unreachable network route, and request
/// one recovery keyframe once a non-keyframe delivers after the route returns.
pub(crate) fn finish_frame_drops(
    session: &Session,
    send_loss: &mut SendLossRecovery,
    frame: FrameDrop,
) {
    let FrameDrop {
        wire_frame,
        idr,
        non_route_unrecoverable,
        reached_socket,
        abandoned,
        drops,
    } = frame;
    let unrecoverable = non_route_unrecoverable || drops.route_unavailable > 0;
    if unrecoverable {
        if !non_route_unrecoverable {
            session.keyframe_abandoned_route(wire_frame, reached_socket);
            send_loss.route_unavailable();
            tracing::debug!(
                frame = wire_frame,
                idr,
                abandoned,
                "video frame dropped while network route is unavailable"
            );
        } else {
            session.keyframe_abandoned_as(wire_frame, drops.refused > 0);
            tracing::debug!(
                frame = wire_frame,
                idr,
                abandoned,
                "video frame lost on send; the rest of it was not sent"
            );
        }
    } else if drops.route_unavailable == 0 && send_loss.delivered(idr) {
        session.request_host_keyframe();
    }
    if drops.refused > 0 && (non_route_unrecoverable || drops.route_unavailable == 0) {
        session.launch.warnings.event(
            "network_send",
            SEND_CONGESTION_WARNING,
            butterpollo_session::session::EVENT_PERIOD,
        );
    } else if drops.route_unavailable > 0 {
        session.launch.warnings.event(
            "network_send",
            ROUTE_UNAVAILABLE_WARNING,
            butterpollo_session::session::EVENT_PERIOD,
        );
    }
}

/// Classify an incomplete streamed frame abandoned before its last part finishes:
/// route-unavailable-only drops stay out of host send-loss counters and latches.
pub(crate) fn abandon_incomplete_streamed(
    session: &Session,
    send_loss: &mut SendLossRecovery,
    wire_frame: u32,
    non_route_unrecoverable: bool,
    reached_socket: bool,
    drops: BatchDropDelta,
) {
    if !non_route_unrecoverable && drops.route_unavailable > 0 {
        session.keyframe_abandoned_route(wire_frame, reached_socket);
        send_loss.route_unavailable();
    } else {
        session.keyframe_abandoned_as(wire_frame, false);
    }
}

/// Include the next batch's due time and all remaining bytes. Counting even
/// the final batch's wire interval deliberately opens admission a little late.
pub(crate) fn recovery_remaining(
    now: Instant,
    due: Instant,
    wire_bytes: usize,
    bps: u64,
) -> Duration {
    due.saturating_duration_since(now)
        + Duration::from_secs_f64(wire_bytes as f64 * 8. / bps.max(1) as f64)
}

#[derive(Clone, Copy)]
pub(crate) struct Pace {
    pub bps: u64,
    pub needed: u64,
    /// Conservative wireless-equivalent pacing ceiling (`rate_bps(0, bitrate, route.bps, true, needed)`).
    pub safe: u64,
}

/// Static per-stream pacing configuration read once at sender startup instead
/// of looking up and parsing `Config` strings on every video frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PacingConfig {
    pub manual_pacing_kbps: i64,
    pub follow_client_link: bool,
    /// `packet_pacing = auto` or `always`: software pacing owns the stream, so a
    /// tunnelled conventional one keeps its conservative WAN rate. `off` keeps its
    /// disabled software pacing, and a fixed rate keeps its own manual cap.
    pub wan_pacing: bool,
}

impl PacingConfig {
    pub(crate) fn from_config(config: &Config, pyrowave: bool) -> Self {
        Self {
            manual_pacing_kbps: config.manual_pacing_kbps().unwrap_or(0),
            follow_client_link: config.boolean(
                "pacing_follow_client_link",
                network_pacing::follow_client_link_default(pyrowave),
            ),
            wan_pacing: matches!(
                config.packet_pacing(),
                PacketPacing::Auto | PacketPacing::Always
            ),
        }
    }
}

/// Bitmask covering the first `count` packets (clamped to 64) of a batch.
pub(crate) fn full_mask(count: usize) -> u64 {
    if count >= 64 {
        u64::MAX
    } else {
        (1u64 << count) - 1
    }
}

/// Send `packets` through `batch` while applying test `drop`, returning
/// `(bytes_sent, sent_packets, sent_mask)` with exact batch indices in `0..64`
/// so [`butterpollo_media_policy::congestion::SendLedger::record_mask`] records
/// the exact packets that left the socket.
pub(crate) fn send_lossy_masked(
    batch: &mut butterpollo_win_io::net::Batch,
    socket: &butterpollo_win_io::net::ReplySocket,
    packets: &[Vec<u8>],
    peer: SocketAddr,
    drop: &mut butterpollo_media_policy::stream_policy::SendDrop,
) -> anyhow::Result<(usize, usize, u64)> {
    if packets.len() == 1 {
        let drops_before = batch.dropped;
        let bytes = crate::stream::slices::send_lossy(batch, socket, packets, peer, drop)?;
        return if batch.dropped > drops_before {
            Ok((bytes, 0, 0))
        } else {
            Ok((bytes, 1, 1))
        };
    }
    let mut bytes = 0usize;
    let mut sent_packets = 0usize;
    let mut sent_mask = 0u64;
    let mut run = 0usize;
    let shift_mask =
        |mask: u64, offset: usize| -> u64 { if offset < 64 { mask << offset } else { 0 } };
    for (index, packet) in packets.iter().enumerate() {
        if !drop.drops() {
            continue;
        }
        if run < index {
            bytes += batch.send(socket, &packets[run..index], peer)?;
            sent_packets += batch.sent_packets();
            sent_mask |= shift_mask(batch.last_sent_mask(), run);
        }
        run = index + 1;
        if drop.in_air() {
            bytes += packet.len();
            sent_packets += 1;
            if index < 64 {
                sent_mask |= 1u64 << index;
            }
        } else {
            batch.refuse(1);
        }
    }
    if run < packets.len() {
        bytes += batch.send(socket, &packets[run..], peer)?;
        sent_packets += batch.sent_packets();
        sent_mask |= shift_mask(batch.last_sent_mask(), run);
    }
    Ok((bytes, sent_packets, sent_mask))
}

/// Choose who paces this stream, once at its start. Returns whether
/// keyframe-loss pacing applies. Adaptive packet pacing is opt-in, or automatic
/// for a client that reports a wireless route; the two are mutually exclusive.
pub(crate) fn configure(session: &Session, config: &Config) -> bool {
    // FEC parity, for this stream and the ones after it: GFNI where the CPU has it.
    butterpollo_media_policy::packet::use_gfni(config.boolean("fec_gfni", true));
    tracing::info!(
        gfni = butterpollo_media_policy::packet::gfni_active(),
        "FEC parity path"
    );
    let (codec, client_wireless) = (session.config.codec, session.client_wireless());
    // A stock Moonlight client on a WAN/remote path sends no `clientWireless` or link
    // speed hint; treat unmeasured WAN links as unknown-link adaptive paths under `auto`
    // pacing so they do not burst unpaced at 800 Mbps inline until frames drop.
    //
    // An internet play tunnel reaches the host's services from a loopback address (or, in
    // shared-address mode, one that looks local), so the address alone cannot say where the
    // stream goes: ask the tunnel first. A tunnelled stream rides the WAN whatever its inner
    // address and whatever local NIC the client advertises.
    let scope = RouteScope::of(session.launch.peer);
    let remote_unknown = scope.is_wan() && session.client_link_mbps() == 0;
    session.set_remote_unknown_link(remote_unknown);
    let wireless = client_wireless || remote_unknown || scope.tunnelled();
    session.configure_automatic_pacing(config.adaptive_packet_pacing(codec, wireless));
    session.configure_adaptive_pacing_on_loss(config.adaptive_pacing_after_loss(codec, wireless));
    config.keyframe_loss_pacing(codec, wireless)
}

/// This query never records a sent frame. Only the sender advances loss history.
#[cfg(test)]
pub(crate) fn pace(
    session: &Session,
    config: &Config,
    packetizer: &VideoPacketizer,
    period: Duration,
    peer: SocketAddr,
    route: Link,
) -> Pace {
    pace_with(
        session,
        PacingConfig::from_config(config, false),
        packetizer,
        period,
        peer,
        route,
    )
}

/// [`pace`] using cached per-stream [`PacingConfig`].
pub(crate) fn pace_with(
    session: &Session,
    pacing: PacingConfig,
    packetizer: &VideoPacketizer,
    period: Duration,
    peer: SocketAddr,
    route: Link,
) -> Pace {
    // Use the session's steady-state FEC percentage instead of the per-frame
    // mutated `packetizer.fec_percent` (recovery IDRs / statistical FEC) so
    // per-frame parity swings do not churn `AdaptivePacing`'s wire floor.
    let steady = VideoPacketizer {
        sequence: packetizer.sequence,
        iv_counter: packetizer.iv_counter,
        frame: packetizer.frame,
        packet_size: packetizer.packet_size,
        fec_percent: session.fec_percent(),
        min_fec: packetizer.min_fec,
        key: packetizer.key,
    };
    select(
        session,
        pacing,
        &steady,
        period,
        peer,
        route,
        |base, needed| session.video_pacing_bps(base, needed),
    )
}

/// Encoder admission previews the next rate without restarting the sender's
/// adaptation window when recovery FEC differs from ordinary-frame FEC.
pub(crate) fn preview_pace_with(
    session: &Session,
    pacing: PacingConfig,
    packetizer: &VideoPacketizer,
    period: Duration,
    peer: SocketAddr,
    route: Link,
) -> Pace {
    select(
        session,
        pacing,
        packetizer,
        period,
        peer,
        route,
        |base, needed| session.preview_video_pacing_bps(base, needed),
    )
}

#[cfg(test)]
pub(crate) fn preview_pace(
    session: &Session,
    config: &Config,
    packetizer: &VideoPacketizer,
    period: Duration,
    peer: SocketAddr,
    route: Link,
) -> Pace {
    preview_pace_with(
        session,
        PacingConfig::from_config(config, false),
        packetizer,
        period,
        peer,
        route,
    )
}

fn select(
    session: &Session,
    pacing: PacingConfig,
    packetizer: &VideoPacketizer,
    period: Duration,
    peer: SocketAddr,
    route: Link,
    adapt: impl FnOnce(u64, u64) -> u64,
) -> Pace {
    // An internet play tunnel's outer path can be IPv6 while the host's services see its
    // IPv4 loopback: the wire budget must carry the headers that leave this PC. Never the
    // inner address's family.
    let outer_ipv6 = super::peer_is_ipv6(peer.ip());
    select_with_outer(
        session, pacing, packetizer, period, peer, route, outer_ipv6, adapt,
    )
}

/// [`select`] with the outer path's IP family answered by the caller: an IPv4 tunnel
/// loopback can ride an IPv6 punched path.
#[allow(clippy::too_many_arguments)]
fn select_with_outer(
    session: &Session,
    pacing: PacingConfig,
    packetizer: &VideoPacketizer,
    period: Duration,
    peer: SocketAddr,
    route: Link,
    outer_ipv6: bool,
    adapt: impl FnOnce(u64, u64) -> u64,
) -> Pace {
    let bitrate = session.bitrate.load(std::sync::atomic::Ordering::Acquire);
    let scope = RouteScope::of(peer.ip());
    let extra_overhead = if scope.tunnelled() {
        super::TUNNEL_OVERHEAD
    } else {
        0
    };
    let needed = network_pacing::video_wire_rate_bps_for_header(
        packetizer,
        bitrate,
        period,
        outer_ipv6,
        session.config.fec_gf16,
        extra_overhead,
        butterpollo_media_policy::pyrowave::frame_header_bytes(session.config.capture_timing),
    );
    // A tunnelled conventional stream under software pacing keeps a conservative WAN
    // rate: the route is this PC's internet uplink, not the inner loopback (which would
    // read as unknown wired and allow 800 Mbps) and not the client's own LAN NIC (whose
    // 1 GbE or 2.5 GbE hint would lift `follow_client_link` to the wired ceiling).
    let wan_pacing = scope.tunnelled() && pacing.wan_pacing && session.config.codec <= 2;
    // The client's own port, when it says so (Nightjar, for wired links).
    let client_link = u64::from(session.client_link_mbps()) * 1_000_000;
    let base = if wan_pacing && pacing.manual_pacing_kbps <= 0 {
        // Pace like an unmeasured Wi-Fi route, seeded from the encoder bitrate: the WAN
        // formula (3x bitrate, capped at 800 Mbps) is the ceiling, lowered by the host
        // interface that carries the punched path or by a slower client link when either is
        // narrower. A fast client link (1 GbE / 2.5 GbE) can only cap, never lift it.
        network_pacing::rate_bps_following_client(
            0,
            bitrate,
            route.bps,
            true,
            needed,
            client_link,
            pacing.follow_client_link,
        )
    } else {
        network_pacing::rate_bps_following_client(
            pacing.manual_pacing_kbps,
            bitrate,
            route.bps,
            network_pacing::route_is_wireless(
                route.wireless,
                session.client_wireless_sets_route_pacing(),
            ),
            needed,
            client_link,
            pacing.follow_client_link,
        )
    };
    let base = network_pacing::apply_recv_buf_pace_cap(
        base,
        pacing.manual_pacing_kbps,
        session.config.client_recv_buf_kib,
        bitrate,
        needed,
    );
    let base = adapt(base, needed);
    let safe = network_pacing::rate_bps(0, bitrate, route.bps, true, needed);
    Pace {
        bps: session.keyframe_loss_rate_bps(base, safe),
        needed,
        safe,
    }
}

/// Report and log a newly selected pacing rate for the current stream route.
pub(crate) fn report_selected_pacing(
    session: &Session,
    route: Link,
    bps: u64,
    needed: u64,
    configured_kbps: i64,
    reported_pacing: &mut Option<u64>,
) {
    network_pacing::report_rate(&session.launch.warnings, bps, needed, configured_kbps);
    if *reported_pacing != Some(bps) {
        let recv_buf_cap_bps = if configured_kbps > 0 {
            None
        } else {
            network_pacing::recv_buf_pace_cap_bps(
                session.config.client_recv_buf_kib,
                session.bitrate.load(std::sync::atomic::Ordering::Acquire),
                needed,
            )
        };
        tracing::info!(
            pacing_bps = bps,
            recv_buf_cap_bps,
            wire_budget_bps = needed,
            link_bps = route.bps,
            client_link_mbps = session.client_link_mbps(),
            client_wireless = session.client_wireless(),
            client_recv_buf_kib = session.config.client_recv_buf_kib,
            configured_kbps,
            "network pacing selected"
        );
        *reported_pacing = Some(bps);
    }
}

/// Size and send recovery pictures with the same route classification and
/// packetized demand. Previewing the recovery packetizer leaves the sender's
/// steady-state adaptation window intact.
pub(crate) fn recovery_pace_with(
    session: &Session,
    pacing: PacingConfig,
    packetizer: &VideoPacketizer,
    period: Duration,
    peer: SocketAddr,
    route: Link,
) -> Pace {
    let mut pace = preview_pace_with(session, pacing, packetizer, period, peer, route);
    pace.bps = network_pacing::recovery_pace_bps(
        pace.bps,
        pace.safe,
        pacing.manual_pacing_kbps,
        route.wireless,
        session.client_wireless(),
        session.remote_unknown_link(),
    );
    pace
}

/// Whether the route cached for `routed` must be routed again to send to `peer`: none
/// was routed yet, or the client moved (a roam). Records `peer` as routed. Keyed on the
/// address rather than the session's roams, as a picture queued before a roam still
/// goes to the old one.
pub(crate) fn new_route(routed: &mut Option<SocketAddr>, peer: SocketAddr) -> bool {
    let new = *routed != Some(peer);
    *routed = Some(peer);
    new
}

/// Once per stream, when the client's link hint is below the encoder bitrate
/// and the pace is floored at 1.1 times the bitrate instead.
pub(crate) fn warn_if_client_link_below_stream(session: &Session, route: Link) {
    let bitrate = session.bitrate.load(std::sync::atomic::Ordering::Acquire);
    let client_link_mbps = session.client_link_mbps();
    if network_pacing::client_link_below_stream(
        bitrate,
        route.bps,
        u64::from(client_link_mbps) * 1_000_000,
    ) {
        tracing::warn!(
            stream_id = %session.launch.id,
            client_link_mbps,
            encoder_bitrate_kbps = bitrate,
            "the client link margin is below the stream pacing floor"
        );
    }
}

/// Metadata belongs to the encoded picture, so a queued picture retains the cap
/// that was active when submitted even if pacing changes before it is sent.
pub(crate) struct RecoveryFrame {
    pub frame: u32,
    pub idr: bool,
    pub after_invalidation: bool,
    pub payload_bytes: usize,
    pub cap_bytes: Option<u64>,
    /// The cap the host asked the encoder for (AMF only).
    pub cap_target_bytes: Option<u64>,
    /// AMF encoded this keyframe again in place of an oversize scene cut.
    pub reencoded: bool,
    /// Too large for full FEC within Moonlight's four blocks.
    pub fec_limited: bool,
    pub wire_bytes: u64,
    pub pace_bps: u64,
    pub elapsed: Duration,
    pub lost: bool,
}

pub(crate) fn pacing_reason(session: &Session, config: &Config) -> &'static str {
    if session.automatic_pacing_enabled() && session.keyframe_loss_active() {
        "adaptive packet pacing after video loss"
    } else {
        session.keyframe_loss_reason().unwrap_or_else(|| {
            if config.manual_pacing_kbps().is_some() {
                "configured pacing limit"
            } else if config.adaptive_packet_pacing(
                session.config.codec,
                session.client_wireless() || session.remote_unknown_link(),
            ) {
                "adaptive packet pacing"
            } else {
                "route pacing"
            }
        })
    }
}

pub(crate) fn report(session: &Session, config: &Config, frame: RecoveryFrame) {
    if !frame.idr && !frame.after_invalidation {
        return;
    }
    if frame.idr && frame.fec_limited {
        session
            .stats
            .keyframes_past_fec
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let pacing_reason = pacing_reason(session, config);
    match session.log_recovery_frame(Instant::now()) {
        Some(suppressed) => tracing::info!(
            stream_id = %session.launch.id,
            frame = frame.frame,
            recovery_kind = if frame.idr { "keyframe" } else { "reference invalidation" },
            payload_bytes = frame.payload_bytes,
            cap_bytes = frame.cap_bytes,
            cap_target_bytes = frame.cap_target_bytes,
            reencoded = frame.reencoded,
            fec_limited = frame.fec_limited,
            pacing_bps = frame.pace_bps,
            wire_bytes = frame.wire_bytes,
            ideal_wire_ms = frame.wire_bytes as f64 * 8000. / frame.pace_bps.max(1) as f64,
            sender_work_ms = frame.elapsed.as_secs_f64() * 1000.,
            pacing_reason,
            lost_on_send = frame.lost,
            idr_requests = session.stats.idr_requests.load(std::sync::atomic::Ordering::Relaxed),
            send_loss_recoveries = session.stats.send_loss_recoveries.load(std::sync::atomic::Ordering::Relaxed),
            suppressed,
            "video recovery frame"
        ),
        None => tracing::debug!(
            stream_id = %session.launch.id,
            frame = frame.frame,
            recovery_kind = if frame.idr { "keyframe" } else { "reference invalidation" },
            payload_bytes = frame.payload_bytes,
            cap_bytes = frame.cap_bytes,
            cap_target_bytes = frame.cap_target_bytes,
            reencoded = frame.reencoded,
            fec_limited = frame.fec_limited,
            pacing_bps = frame.pace_bps,
            wire_bytes = frame.wire_bytes,
            ideal_wire_ms = frame.wire_bytes as f64 * 8000. / frame.pace_bps.max(1) as f64,
            sender_work_ms = frame.elapsed.as_secs_f64() * 1000.,
            pacing_reason,
            lost_on_send = frame.lost,
            idr_requests = session.stats.idr_requests.load(std::sync::atomic::Ordering::Relaxed),
            send_loss_recoveries = session.stats.send_loss_recoveries.load(std::sync::atomic::Ordering::Relaxed),
            "video recovery frame"
        ),
    }
}

#[cfg(test)]
mod tests;
