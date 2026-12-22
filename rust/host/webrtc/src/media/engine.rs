//! Sans-IO str0m [`Engine`], RTP timestamping, DataChannel lifecycle and AV1 OBU stripping.

use super::{DISCONNECT_TIMEOUT, Datagram, IdrReason, Outgoing, TransportEvent, VideoFrame};
use crate::{
    bwe::WebRtcBwe,
    ice_resilience::{IceAction, IceRestartState, TrickleCandidate, parse_trickle_candidate},
    sdp::{
        AUDIO_PT, CONTROL_LABEL, GAMEPAD_LABEL, INPUT_LABEL, OfferSpec, SessionIds, VIDEO_PT,
        VideoCodec,
    },
};
use anyhow::{Context, Result, anyhow, bail};
use butterpollo_media_policy::network_pacing;
use butterpollo_stream::webrtc_bridge::AudioPacket;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use str0m::IceConnectionState;
use str0m::channel::{ChannelId, Reliability};
use str0m::media::{Frequency, MediaTime, Pt};
use str0m::net::{Protocol, Receive};
use str0m::{Event, Input, Output, Rtc};

/// How long a host ICE restart offer may wait for its answer before it is expired and a
/// replacement is offered: past the restart cooldown (the next trigger the state machine
/// would lose to the pending offer), yet well inside the disconnect grace
/// ([`crate::ice_resilience::DISCONNECT_GRACE`], 12 s), so the replacement still has time
/// to be answered. A lost answer must not disable ICE restart for the rest of the outage.
const ICE_RESTART_ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

/// RTP, not RTCP, STUN or DTLS (RFC 7983 demultiplexing, rtcp-mux).
pub(super) fn is_media_rtp(data: &[u8]) -> bool {
    data.len() > 12 && (128..192).contains(&data[0]) && !(192..224).contains(&data[1])
}

fn ticks(since: Duration, hz: u64) -> u64 {
    (since.as_nanos() * u128::from(hz) / 1_000_000_000) as u64
}

fn read_leb128(data: &[u8]) -> Option<(usize, usize)> {
    let mut value = 0usize;
    for (i, byte) in data.iter().take(8).enumerate() {
        value |= usize::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

/// Parse one AV1 OBU at `at`, returning `(end, keep)` where `keep` is false for temporal delimiters.
fn parse_av1_obu(data: &[u8], at: usize) -> Result<(usize, bool)> {
    const OBU_TEMPORAL_DELIMITER: u8 = 2;
    let header = data[at];
    if header & 0x80 != 0 {
        bail!("AV1 OBU with the forbidden bit set at byte {at}");
    }
    let obu_type = (header >> 3) & 0x0f;
    let header_len = 1 + usize::from(header & 0x04 != 0);
    let (payload, size_len) = if header & 0x02 != 0 {
        let size = data.get(at + header_len..).and_then(read_leb128);
        size.ok_or_else(|| anyhow!("AV1 OBU size is cut off at byte {at}"))?
    } else {
        (data.len().saturating_sub(at + header_len), 0)
    };
    let end = at + header_len + size_len + payload;
    if end > data.len() {
        bail!(
            "AV1 OBU at byte {at} runs {} bytes past the access unit",
            end - data.len()
        );
    }
    Ok((end, obu_type != OBU_TEMPORAL_DELIMITER))
}

/// Drop the temporal-delimiter OBUs: RFC 9628 says not to send them, and the receiver adds its
/// own. Other OBUs pass byte for byte, moved down in the frame's own buffer.
pub fn strip_av1_temporal_delimiters(mut data: Vec<u8>) -> Result<Vec<u8>> {
    // Where the next kept OBU goes.
    let mut kept = 0;
    let mut at = 0;
    while at < data.len() {
        let (end, keep) = parse_av1_obu(&data, at)?;
        if keep {
            if kept != at {
                data.copy_within(at..end, kept);
            }
            kept += end - at;
        }
        at = end;
    }
    data.truncate(kept);
    Ok(data)
}

/// Share an AV1 access unit as `Arc<[u8]>` with temporal-delimiter OBUs removed.
///
/// When temporal delimiters appear only as a leading prefix (the normal hardware-encoder layout),
/// slices `&data[start..]` directly into `Arc<[u8]>` in a single copy instead of shifting the
/// `Vec` in place first and copying again into `Arc`.
pub(crate) fn share_av1_without_temporal_delimiters(data: Vec<u8>) -> Result<Arc<[u8]>> {
    let mut at = 0;
    let mut kept_start: Option<usize> = None;
    let mut middle_td = false;
    while at < data.len() {
        let (end, keep) = parse_av1_obu(&data, at)?;
        if keep {
            kept_start.get_or_insert(at);
        } else if kept_start.is_some() {
            middle_td = true;
        }
        at = end;
    }
    if !middle_td {
        let start = kept_start.unwrap_or(data.len());
        return Ok(Arc::from(&data[start..]));
    }
    Ok(strip_av1_temporal_delimiters(data)?.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Control,
    Gamepad,
    Input,
}

/// One session's Rtc with no I/O of its own: datagrams and time go in, datagrams and events come
/// out. Tests drive it with a virtual clock; [`super::MediaHandle`] drives it from a socket.
pub struct Engine {
    rtc: Rtc,
    ids: SessionIds,
    spec: OfferSpec,
    codec: VideoCodec,
    pending_ice_restart: Option<str0m::change::SdpPendingOffer>,
    /// When the pending restart offer was made, for [`ICE_RESTART_ANSWER_TIMEOUT`]:
    /// `Some` exactly while `pending_ice_restart` is.
    pending_ice_restart_since: Option<Instant>,
    /// The advertised host candidate, which incoming datagrams are addressed to.
    pub(super) local: SocketAddr,
    start: Instant,
    authenticated: Arc<AtomicBool>,
    input: Option<ChannelId>,
    control_open: bool,
    gamepad_open: bool,
    /// A refused channel was logged loudly once; a peer opening more must not flood the log.
    refused_channel: bool,
    outgoing: VecDeque<Outgoing>,
    events: Vec<TransportEvent>,
    idr: Vec<IdrReason>,
    pub(super) connected: bool,
    closed: bool,
    /// Since when the ICE path has been down, while it is (mirrored from `ice`).
    pub(super) disconnected_since: Option<Instant>,
    /// Remote address of the latest primary-video RTP transmission on the active ICE path;
    /// classifies whether media is on-link or WAN for pacing. Cleared on ICE handover/disconnect
    /// so the next path is classified from its first video packet, never from control traffic.
    media_destination: Option<SocketAddr>,
    ice: IceRestartState,
    bwe: WebRtcBwe,
    /// RTP timestamp and accumulated wire bytes of the video frame currently being emitted in `poll`.
    emitting_rtp_ts: Option<u32>,
    emitting_frame_bytes: usize,
    /// Wire bytes of the biggest video frame emitted by `advance()` since
    /// [`Engine::take_frame_wire_bytes`].
    frame_wire_bytes: usize,
    /// Datagrams that reached the socket, whoever sent them.
    pub(super) received: u64,
    rejected: u64,
    failed: u64,
    /// RTP time of audio position 0, 48 kHz ticks since `start`: set from the capture instant of
    /// the first packet written, then never again, so wall time cannot move the audio timeline.
    audio_base: Option<u64>,
}

impl Engine {
    /// `start` is the RTP timeline's zero: capture instants map to 90 kHz (video) and 48 kHz
    /// (audio) ticks since it.
    pub fn new(
        rtc: Rtc,
        ids: SessionIds,
        spec: &OfferSpec,
        local: SocketAddr,
        start: Instant,
        authenticated: Arc<AtomicBool>,
    ) -> Self {
        let negotiated_video_kbps = butterpollo_media_policy::rtsp::Negotiated::webrtc(
            spec.video.width,
            spec.video.height,
            spec.video.fps,
            match spec.video.codec {
                VideoCodec::H264 => butterpollo_media_policy::rtsp::WebRtcCodec::H264,
                VideoCodec::Hevc => butterpollo_media_policy::rtsp::WebRtcCodec::Hevc,
                VideoCodec::Av1 => butterpollo_media_policy::rtsp::WebRtcCodec::Av1,
            },
            spec.video.hdr,
            spec.video.bitrate_kbps,
            spec.audio.channels,
        )
        .bitrate_kbps;
        Self {
            rtc,
            ids,
            spec: spec.clone(),
            codec: spec.video.codec,
            pending_ice_restart: None,
            pending_ice_restart_since: None,
            local,
            start,
            authenticated,
            input: None,
            control_open: false,
            gamepad_open: false,
            refused_channel: false,
            outgoing: VecDeque::new(),
            events: Vec::new(),
            idr: Vec::new(),
            connected: false,
            closed: false,
            disconnected_since: None,
            media_destination: None,
            ice: IceRestartState::default(),
            bwe: WebRtcBwe::new(negotiated_video_kbps),
            emitting_rtp_ts: None,
            emitting_frame_bytes: 0,
            frame_wire_bytes: 0,
            received: 0,
            rejected: 0,
            failed: 0,
            audio_base: None,
        }
    }

    /// Media can flow: connected, and the ICE path is up.
    pub fn is_connected(&self) -> bool {
        self.connected && self.disconnected_since.is_none() && self.rtc.is_alive()
    }

    /// The ICE path is down and the session is waiting for it ([`DISCONNECT_TIMEOUT`]).
    pub fn is_disconnected(&self) -> bool {
        self.disconnected_since.is_some()
    }

    pub fn is_closed(&self) -> bool {
        self.closed || !self.rtc.is_alive()
    }

    /// Wire bytes of the biggest frame written since the last call, for the pacer.
    pub fn take_frame_wire_bytes(&mut self) -> usize {
        std::mem::take(&mut self.frame_wire_bytes)
    }

    /// Current bounded video bitrate target (kbps) from the TWCC BWE controller.
    pub fn bwe_target_kbps(&self) -> u32 {
        self.bwe.target_kbps()
    }

    /// Remote address of the selected ICE media path, once outbound media has used it.
    pub fn media_destination(&self) -> Option<SocketAddr> {
        self.media_destination
    }

    /// Datagrams dropped as not the peer's, and ones str0m refused, since the start.
    pub fn dropped_datagrams(&self) -> (u64, u64) {
        (self.rejected, self.failed)
    }

    /// The datagrams str0m wrote since the last call, leaving the queue's allocation for the next.
    pub fn drain_outgoing(&mut self) -> std::collections::vec_deque::Drain<'_, Outgoing> {
        self.outgoing.drain(..)
    }

    #[cfg(test)]
    pub fn take_outgoing(&mut self) -> Vec<Outgoing> {
        self.drain_outgoing().collect()
    }

    #[cfg(test)]
    pub(super) fn inject_transmit(&mut self, destination: SocketAddr, data: Vec<u8>) {
        self.on_transmit(destination, data);
    }

    pub fn take_events(&mut self) -> Vec<TransportEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn take_idr_requests(&mut self) -> Vec<IdrReason> {
        std::mem::take(&mut self.idr)
    }

    /// Initiate a host-side ICE restart on the existing `Rtc` while keeping our bound UDP socket's
    /// local host candidates. Returns the edited SDP offer text to send over signalling, or
    /// `Ok(None)` if an ICE restart offer is already in flight.
    pub fn begin_ice_restart(&mut self) -> Result<Option<String>> {
        self.start_ice_restart(Instant::now())
    }

    /// Expire the pending restart offer once it has waited
    /// [`ICE_RESTART_ANSWER_TIMEOUT`] unanswered, so a lost answer cannot
    /// disable ICE restart for the rest of the outage. Returns `true` when
    /// an offer was expired.
    fn expire_pending_ice_restart(&mut self, now: Instant) -> bool {
        let Some(since) = self.pending_ice_restart_since else {
            return false;
        };
        if self.pending_ice_restart.is_none()
            || now.saturating_duration_since(since) < ICE_RESTART_ANSWER_TIMEOUT
        {
            return false;
        }
        self.pending_ice_restart = None;
        self.pending_ice_restart_since = None;
        tracing::warn!(
            "webrtc: an ICE restart offer went unanswered for {ICE_RESTART_ANSWER_TIMEOUT:?}; expiring it so a replacement can be offered"
        );
        true
    }

    /// Start a restart only while none is in flight: a second trigger while an offer waits for
    /// its answer is skipped, never overwriting the pending offer the client is answering.
    /// The pending offer clears when its answer lands, when ICE recovers on its own, when
    /// the disconnect grace ends the session, or when it expires unanswered after
    /// [`ICE_RESTART_ANSWER_TIMEOUT`].
    fn start_ice_restart(&mut self, now: Instant) -> Result<Option<String>> {
        self.expire_pending_ice_restart(now);
        if self.pending_ice_restart.is_some() {
            return Ok(None);
        }
        let mut api = self.rtc.sdp_api();
        api.ice_restart(true);
        let Some((offer, pending)) = api.apply() else {
            return Ok(None);
        };
        let sdp = crate::sdp::edit_offer(&offer.to_sdp_string(), &self.spec)?;
        self.pending_ice_restart = Some(pending);
        self.pending_ice_restart_since = Some(now);
        Ok(Some(sdp))
    }

    /// Apply the client's SDP answer to the most recent host-initiated ICE restart offer.
    /// Returns `Ok(false)` when no ICE restart offer is currently pending.
    pub fn accept_ice_restart_answer(&mut self, answer_sdp: &str) -> Result<bool> {
        if self.pending_ice_restart.is_none() {
            return Ok(false);
        }
        let (text, _info) = crate::sdp::check_answer(answer_sdp, &self.spec)?;
        let answer = str0m::change::SdpAnswer::from_sdp_string(&text)
            .map_err(|e| anyhow!("unparsable ICE restart answer: {e}"))?;
        let pending = self.pending_ice_restart.take().unwrap();
        self.pending_ice_restart_since = None;
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| anyhow!("ICE restart answer rejected: {e}"))?;
        Ok(true)
    }

    /// Add a client trickle ICE candidate to `str0m`. Invalid or end-of-candidates markers are
    /// ignored without failing the session.
    pub fn add_remote_candidate(&mut self, raw: &str) -> bool {
        match parse_trickle_candidate(raw) {
            TrickleCandidate::Candidate(candidate) => {
                self.rtc.add_remote_candidate(candidate);
                true
            }
            TrickleCandidate::EndOfCandidates => false,
            TrickleCandidate::Invalid(reason) => {
                tracing::debug!(reason, "webrtc: ignoring invalid trickle candidate");
                false
            }
        }
    }

    /// Inform the TWCC BWE controller of a severe pacer backlog drop so bitrate dampens instead
    /// of looping fixed-rate backlog drops and IDRs.
    pub fn note_pacer_backlog(&mut self, now: Instant) {
        if let Some(target_kbps) = self.bwe.on_congestion_signal(now, true) {
            self.events
                .push(TransportEvent::BitrateEstimate { target_kbps });
        }
    }

    /// A datagram that arrived on the socket. The port is public, so anyone can send to it:
    /// str0m is only asked to handle what it says is for this session (`Rtc::accepts`), and
    /// whatever it still refuses is dropped, counted and logged, never fatal.
    pub fn handle_datagram(&mut self, now: Instant, from: SocketAddr, data: &[u8]) -> Datagram {
        self.received = self.received.saturating_add(1);
        let receive = match Receive::new(Protocol::Udp, from, self.local, data) {
            Ok(receive) => receive,
            Err(e) => {
                self.note_rejected(from, &format!("unparsable: {e}"));
                return Datagram::Rejected;
            }
        };
        let input = Input::Receive(now, receive);
        if !self.rtc.accepts(&input) {
            self.note_rejected(from, "not from the peer");
            return Datagram::Rejected;
        }
        match self.rtc.handle_input(input) {
            Ok(()) => Datagram::Handled,
            Err(e) => {
                if self.failed.is_multiple_of(100) {
                    tracing::warn!(
                        "webrtc: dropped a datagram from {from} ({} so far): {e}",
                        self.failed + 1
                    );
                }
                self.failed += 1;
                Datagram::Failed
            }
        }
    }

    fn note_rejected(&mut self, from: SocketAddr, why: &str) {
        if self.rejected.is_multiple_of(100) {
            tracing::debug!(
                "webrtc: ignored a datagram from {from} ({} so far): {why}",
                self.rejected + 1
            );
        }
        self.rejected += 1;
    }

    /// Advance the clock and collect everything str0m has ready. Returns when it wants to be
    /// called again.
    pub fn advance(&mut self, now: Instant) -> Result<Instant> {
        self.rtc
            .handle_input(Input::Timeout(now))
            .map_err(|e| anyhow!("webrtc transport failed: {e}"))?;
        let wake = self.poll(now)?;
        // An offer whose answer was lost expires here, and a replacement is
        // offered at once while the path is still down: the restart state
        // machine's own triggers may already be spent (a trigger lost to
        // the pending offer during its cooldown), so waiting for the next
        // one would leave the rest of the grace with no restart in flight.
        if self.expire_pending_ice_restart(now) && self.ice.is_disconnected() && !self.closed {
            match self.start_ice_restart(now) {
                Ok(Some(offer_sdp)) => {
                    tracing::warn!(
                        "webrtc: ICE path stayed down and the restart offer expired unanswered; generated a replacement ICE restart offer"
                    );
                    self.events
                        .push(TransportEvent::IceRestartNeeded { offer_sdp });
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        "webrtc: failed to generate replacement ICE restart offer: {error:#}"
                    );
                }
            }
        }
        match self.ice.poll(now) {
            IceAction::None => {}
            IceAction::TriggerRestart => match self.start_ice_restart(now) {
                Ok(Some(offer_sdp)) => {
                    tracing::warn!(
                        "webrtc: ICE path stayed down past fast-recovery threshold; generated ICE restart offer"
                    );
                    self.events
                        .push(TransportEvent::IceRestartNeeded { offer_sdp });
                }
                Ok(None) => {
                    tracing::debug!(
                        "webrtc: ICE restart requested but one is already in flight (or produced no SDP changes)"
                    );
                }
                Err(error) => {
                    tracing::warn!("webrtc: failed to generate ICE restart offer: {error:#}");
                }
            },
            IceAction::GraceExpired => {
                if !self.closed {
                    tracing::warn!(
                        "webrtc: the connection did not come back within {:?}, closing",
                        DISCONNECT_TIMEOUT
                    );
                    self.closed = true;
                    self.pending_ice_restart = None;
                    self.pending_ice_restart_since = None;
                }
            }
        }
        if !self.closed
            && let Some(deadline) = self.ice.next_deadline()
        {
            return Ok(wake.min(deadline));
        }
        Ok(wake)
    }

    fn poll(&mut self, now: Instant) -> Result<Instant> {
        loop {
            match self
                .rtc
                .poll_output()
                .map_err(|e| anyhow!("webrtc transport failed: {e}"))?
            {
                Output::Timeout(at) => return Ok(at.max(now)),
                Output::Transmit(t) => {
                    let data: Vec<u8> = t.contents.into();
                    self.on_transmit(t.destination, data);
                }
                Output::Event(event) => self.on_event(now, event),
            }
        }
    }

    /// Stage one datagram str0m wants to send, classifying the primary-video RTP that carries
    /// the active media path and pacing it. STUN, DTLS, RTCP, audio and RTX control traffic never
    /// reclassify the path because they may be addressed to a different ICE candidate.
    fn on_transmit(&mut self, destination: SocketAddr, data: Vec<u8>) {
        // Only primary video (`VIDEO_PT`) waits for the pacer; audio (`AUDIO_PT`) and
        // RTX retransmissions (`VIDEO_RTX_PT`) go unpaced so NACK recovery leaves
        // immediately and survives `drop_paced()`. The payload type sits in the clear.
        let rtp_pt = is_media_rtp(&data).then(|| data[1] & 0x7f);
        let paced = rtp_pt == Some(VIDEO_PT);
        if paced {
            if self.connected && self.disconnected_since.is_none() {
                self.media_destination = Some(destination);
            }
            // Track per-frame wire size on primary video RTP only (`VIDEO_PT`), never
            // RTX retransmissions whose timestamps belong to older retransmitted frames.
            let ts = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
            let wire =
                data.len() + network_pacing::overhead(destination.ip().to_canonical().is_ipv6());
            if self.emitting_rtp_ts == Some(ts) {
                self.emitting_frame_bytes += wire;
            } else {
                self.emitting_rtp_ts = Some(ts);
                self.emitting_frame_bytes = wire;
            }
            self.frame_wire_bytes = self.frame_wire_bytes.max(self.emitting_frame_bytes);
            if data[1] & 0x80 != 0 {
                self.emitting_rtp_ts = None;
            }
        }
        self.outgoing.push_back(Outgoing {
            destination,
            data,
            paced,
        });
    }

    pub(super) fn on_event(&mut self, now: Instant, event: Event) {
        match event {
            Event::Connected => {
                self.connected = true;
                self.events.push(TransportEvent::Connected);
                // Nothing was sent before this point, so the picture starts with a keyframe.
                self.idr.push(IdrReason::Connected);
            }
            Event::IceConnectionStateChange(state) => {
                tracing::debug!("webrtc: ICE {state:?}");
                match state {
                    // Before `Connected` these are only ICE not having found a pair yet. After
                    // it, Disconnected is an outage and Checking is ICE searching for a new pair
                    // (a handover): the path is down until a pair is back.
                    IceConnectionState::Disconnected | IceConnectionState::Checking => {
                        if self.connected {
                            // Any handover or outage invalidates the cached pacing destination;
                            // the first primary video RTP on the new path reclassifies it.
                            self.media_destination = None;
                            if self.ice.on_disconnected(now) {
                                tracing::warn!("webrtc: the ICE path is down");
                                self.disconnected_since = self.ice.disconnected_since();
                                self.events.push(TransportEvent::Disconnected);
                            }
                        }
                    }
                    IceConnectionState::Connected | IceConnectionState::Completed
                        if self.ice.on_reconnected() =>
                    {
                        self.pending_ice_restart = None;
                        self.pending_ice_restart_since = None;
                        self.disconnected_since = None;
                        self.media_destination = None;
                        self.bwe.on_ice_reconnected();
                        tracing::info!("webrtc: the ICE path is back");
                        self.events.push(TransportEvent::Reconnected);
                        // Whatever was written meanwhile went nowhere: start again from a
                        // keyframe.
                        self.idr.push(IdrReason::Reconnected);
                    }
                    _ => {}
                }
            }
            Event::EgressBitrateEstimate(kind) => {
                if let Some(target_kbps) = self.bwe.on_bwe(now, kind) {
                    self.events
                        .push(TransportEvent::BitrateEstimate { target_kbps });
                }
            }
            Event::PeerStats(stats) => {
                if let Some(target_kbps) =
                    self.bwe
                        .on_twcc_stats(now, stats.egress_loss_fraction, stats.rtt)
                {
                    self.events
                        .push(TransportEvent::BitrateEstimate { target_kbps });
                }
            }
            Event::MediaEgressStats(stats) if stats.mid == self.ids.video_mid => {
                if let Some(target_kbps) =
                    self.bwe
                        .on_egress_stats(now, stats.nacks, stats.packets, stats.loss)
                {
                    self.events
                        .push(TransportEvent::BitrateEstimate { target_kbps });
                }
            }
            Event::KeyframeRequest(request) => {
                self.idr.push(match request.kind {
                    str0m::media::KeyframeRequestKind::Fir => IdrReason::Fir,
                    _ => IdrReason::Pli,
                });
            }
            Event::ChannelOpen(id, label) => self.on_channel_open(id, label),
            Event::ChannelData(data) => self.on_channel_data(data.id, data.data, data.binary),
            Event::ChannelClose(id) => {
                let label = match self.role(id) {
                    Some(Role::Control) => {
                        self.control_open = false;
                        CONTROL_LABEL
                    }
                    Some(Role::Gamepad) => {
                        self.gamepad_open = false;
                        GAMEPAD_LABEL
                    }
                    Some(Role::Input) => {
                        self.input = None;
                        INPUT_LABEL
                    }
                    // A channel the host refused, or closed itself.
                    None => return,
                };
                tracing::warn!("webrtc: the {label} channel closed");
                self.events.push(TransportEvent::ChannelClosed {
                    label: label.into(),
                });
            }
            Event::Closed => self.closed = true,
            _ => {}
        }
    }

    /// The `input` channel carries keystrokes and clicks: in order, and never dropped.
    fn ordered_and_reliable(&mut self, id: ChannelId) -> bool {
        self.rtc
            .channel(id)
            .and_then(|channel| {
                channel
                    .config()
                    .map(|c| c.ordered && matches!(c.reliability, Reliability::Reliable))
            })
            .unwrap_or(false)
    }

    fn on_channel_open(&mut self, id: ChannelId, label: String) {
        let input_ok = label == INPUT_LABEL
            && self.input.is_none()
            && self.authenticated.load(Ordering::Acquire);
        if input_ok && !self.ordered_and_reliable(id) {
            tracing::warn!("webrtc: the client's input channel is not ordered and reliable");
            self.rtc.direct_api().close_data_channel(id);
            self.events.push(TransportEvent::ChannelRejected(label));
            return;
        }
        match label.as_str() {
            CONTROL_LABEL if id == self.ids.control => {
                self.control_open = true;
                self.events.push(TransportEvent::ChannelOpen(label));
            }
            GAMEPAD_LABEL if id == self.ids.gamepad => {
                self.gamepad_open = true;
                self.events.push(TransportEvent::ChannelOpen(label));
            }
            INPUT_LABEL if input_ok => {
                self.input = Some(id);
                self.events.push(TransportEvent::ChannelOpen(label));
            }
            _ => {
                if std::mem::replace(&mut self.refused_channel, true) {
                    tracing::debug!("webrtc: refusing the client's {label:?} channel");
                } else {
                    tracing::warn!("webrtc: refusing the client's {label:?} channel");
                }
                self.rtc.direct_api().close_data_channel(id);
                self.events.push(TransportEvent::ChannelRejected(label));
            }
        }
    }

    fn role(&self, id: ChannelId) -> Option<Role> {
        if id == self.ids.control && self.control_open {
            Some(Role::Control)
        } else if id == self.ids.gamepad && self.gamepad_open {
            Some(Role::Gamepad)
        } else if self.input == Some(id) {
            Some(Role::Input)
        } else {
            None
        }
    }

    fn on_channel_data(&mut self, id: ChannelId, data: Vec<u8>, binary: bool) {
        match self.role(id) {
            Some(Role::Control) => self.events.push(TransportEvent::Control { data, binary }),
            Some(Role::Gamepad) => self.events.push(TransportEvent::Gamepad { data, binary }),
            Some(Role::Input) => {
                // Authentication can end while the channel is open (the session was revoked).
                if self.authenticated.load(Ordering::Acquire) {
                    self.events.push(TransportEvent::Input { data, binary });
                } else {
                    self.input = None;
                    self.rtc.direct_api().close_data_channel(id);
                    self.events
                        .push(TransportEvent::ChannelRejected(INPUT_LABEL.into()));
                }
            }
            None => tracing::debug!("webrtc: data on an unknown channel dropped"),
        }
    }

    /// Packetize one access unit. `Ok(false)` means the peer isn't connected yet, so nothing was
    /// sent (str0m would drop it); the caller already asked for a keyframe on `Connected`.
    /// The frame's buffer goes to str0m as it is, not copied.
    pub fn write_video(&mut self, now: Instant, frame: VideoFrame) -> Result<bool> {
        if !self.is_connected() {
            return Ok(false);
        }
        // The conversion str0m's writer makes of a `Vec` anyway; a shared frame has it done.
        let data = frame.data.share(self.codec)?;
        let time = MediaTime::new(
            ticks(frame.capture.saturating_duration_since(self.start), 90_000),
            Frequency::NINETY_KHZ,
        );
        // The playout delay asks the receiver to show the frame as soon as it is whole.
        self.rtc
            .writer(self.ids.video_mid)
            .context("the video media is not negotiated")?
            .playout_delay(MediaTime::ZERO, MediaTime::ZERO)
            .write(
                Pt::new_with_value(VIDEO_PT),
                frame.capture.min(now),
                time,
                data,
            )
            .map_err(|e| anyhow!("video write failed: {e}"))?;
        Ok(true)
    }

    /// One Opus packet. Stereo and multistream payloads are not looked at.
    pub fn write_audio(&mut self, now: Instant, packet: AudioPacket) -> Result<bool> {
        if !self.is_connected() {
            return Ok(false);
        }
        // The audio thread reads whole WASAPI chunks and stamps every packet from one with the
        // same instant, and the device clock drifts against wall time. Receivers place packets by
        // RTP time, so the clock is the thread's own sample position: a packet dropped upstream
        // or a stall that lost no audio leaves it contiguous, and audio Windows lost leaves
        // exactly its length as a gap. Wall time only anchors the first packet, so the NTP
        // pairing starts near the video's.
        let base = *self.audio_base.get_or_insert_with(|| {
            ticks(packet.capture.saturating_duration_since(self.start), 48_000)
                .saturating_sub(packet.position)
        });
        let at = base + packet.position;
        let time = MediaTime::new(at, Frequency::FORTY_EIGHT_KHZ);
        self.rtc
            .writer(self.ids.audio_mid)
            .context("the audio media is not negotiated")?
            .write(
                Pt::new_with_value(AUDIO_PT),
                packet.capture.min(now),
                time,
                packet.data,
            )
            .map_err(|e| anyhow!("audio write failed: {e}"))?;
        Ok(true)
    }

    /// `Ok(false)` when the channel isn't open (yet) or its buffer is full.
    pub fn send_control(&mut self, data: &[u8], binary: bool) -> Result<bool> {
        self.send_channel(self.ids.control, self.control_open, data, binary)
    }

    pub fn send_gamepad(&mut self, data: &[u8], binary: bool) -> Result<bool> {
        self.send_channel(self.ids.gamepad, self.gamepad_open, data, binary)
    }

    fn send_channel(
        &mut self,
        id: ChannelId,
        open: bool,
        data: &[u8],
        binary: bool,
    ) -> Result<bool> {
        if !open {
            return Ok(false);
        }
        match self.rtc.channel(id) {
            Some(mut channel) => channel
                .write(binary, data)
                .map_err(|e| anyhow!("channel write failed: {e}")),
            None => Ok(false),
        }
    }

    pub fn disconnect(&mut self) {
        self.rtc.disconnect();
    }
}
