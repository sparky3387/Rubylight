//! Guest WebSocket signalling and media session setup for browser guests.

use super::{
    ANSWER_TIMEOUT, Admission, BIND_WAIT, CONNECT_TIMEOUT, Guests, JOIN_TIMEOUT, Leave,
    MAX_MESSAGE, Owner, PROTOCOL,
    guards::{Seat, SocketSlot},
};
use crate::{
    bwe::{GUEST_VIDEO_QUEUE, GuestIdrShield},
    ice_resilience::{TrickleCandidate, collect_local_candidates, parse_trickle_candidate},
    input::{GuestHandle, InputHandle},
    media::{
        self, Followers, Hooks, IdrReason, MediaHandle, Pacing, TransportEvent, TransportOptions,
    },
    sdp::{self, OfferSpec},
};
use anyhow::{Context, Result};
use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    response::Response,
};
use butterpollo_session::webrtc::{
    guests::Permission,
    protocol::{ControlMessage, classify_control},
};
use butterpollo_stream::{
    network::{media_address, this_pc_address},
    state::{Session, Shared},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    net::{IpAddr, SocketAddr, UdpSocket},
    sync::{Arc, Mutex, Weak, atomic::AtomicBool},
    time::{Duration, Instant},
};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

/// A guest's transport while it follows the owner's: dropping it stops the frames first, then
/// the transport, whose threads are joined off the async runtime.
struct Following {
    followers: Arc<Followers>,
    input: InputHandle,
    id: u64,
    handle: Option<MediaHandle>,
}

impl Drop for Following {
    fn drop(&mut self) {
        self.followers.remove(self.id);
        self.input.cursor_unwatch(self.id);
        if let Some(handle) = self.handle.take() {
            let followers = self.followers.clone();
            let id = self.id;
            match tokio::runtime::Handle::try_current() {
                Ok(runtime) => drop(runtime.spawn_blocking(move || {
                    drop(handle);
                    // Purge any final BWE note emitted while `webrtc-media` was joining.
                    followers.remove(id);
                })),
                Err(_) => {
                    drop(handle);
                    followers.remove(id);
                }
            }
        }
    }
}

/// What a guest page sends.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum In {
    Join {
        token: String,
        #[serde(default)]
        name: String,
    },
    Answer {
        sdp: String,
    },
    Candidate {
        candidate: String,
    },
    Leave,
}

/// How a guest's socket ends: what the page is told, if anything.
#[derive(Debug, PartialEq)]
enum End {
    Left(Leave),
    Refused(&'static str, String),
    /// The browser's answer is not one this stream can play: the page is told which codec and
    /// profile the stream is, why its answer failed, and to ask for H.264 instead.
    Unsupported {
        codec: String,
        profile: String,
        reason: String,
    },
    /// The page left or went away.
    Gone,
}

/// How often an active guest connection checks whether the WebRTC server was turned off.
const SERVER_CHECK: Duration = Duration::from_millis(250);

/// What the media threads report to the guest's socket.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    Connected,
    ControlOpen,
    ControlClosed,
    IceRestartOffer(String),
    Closed,
}

/// The guest transport's hooks: its input goes to the owner's worker as this guest's, and a
/// lost picture asks for a keyframe within the guests' allowance.
struct Bridge {
    guests: Arc<Guests>,
    /// This guest's seat id, for its BWE estimate in the guests' shared minimum.
    id: u64,
    /// The owner's followers, whose shared egress budget this guest's BWE feeds.
    followers: Arc<Followers>,
    /// None for a view-only guest, whose input goes nowhere.
    input: Option<GuestHandle>,
    /// The owner's session, whose encoder makes the keyframes.
    session: Weak<Session>,
    /// Whether host bitrate adaptation (`bitrate_adaptation != off`) allows BWE updates.
    bitrate_adaptation: AtomicBool,
    link: UnboundedSender<Link>,
    /// This guest's own wait between keyframes, within the guests' shared allowance.
    backoff: Mutex<GuestIdrShield>,
}

impl Bridge {
    fn set_bitrate_adaptation(&self, enabled: bool) {
        self.bitrate_adaptation
            .store(enabled, std::sync::atomic::Ordering::Release);
        self.guests.set_bitrate_adaptation(enabled);
    }

    /// A keyframe for this guest, within its backoff; a connection or a return after an
    /// outage needs a first picture and is not held back by it.
    fn keyframe(&self, reason: IdrReason) {
        let now = Instant::now();
        let fresh = matches!(reason, IdrReason::Connected | IdrReason::Reconnected);
        let mut backoff = self.backoff.lock().unwrap_or_else(|e| e.into_inner());
        backoff.request(now, fresh, || self.guests.keyframe(&self.session, now));
    }

    fn event(&self, event: TransportEvent) {
        let input = self.input.as_ref();
        match event {
            TransportEvent::Connected => {
                let _ = self.link.send(Link::Connected);
            }
            TransportEvent::Closed => {
                let _ = self.link.send(Link::Closed);
            }
            TransportEvent::Control {
                data,
                binary: false,
            } => match std::str::from_utf8(&data).map(classify_control) {
                Ok(ControlMessage::KeyframeRequest) => self.keyframe(IdrReason::Pli),
                Ok(ControlMessage::GamepadAnnouncement) => {
                    if let Some(input) = input {
                        input.gamepad(data, false, Instant::now());
                    }
                }
                _ => {}
            },
            TransportEvent::Gamepad { data, binary } => {
                if let Some(input) = input {
                    input.gamepad(data, binary, Instant::now());
                }
            }
            TransportEvent::Input { data, binary } => {
                if let Some(input) = input {
                    input.input(data, binary);
                }
            }
            TransportEvent::ChannelOpen(label) if label == sdp::CONTROL_LABEL => {
                let _ = self.link.send(Link::ControlOpen);
            }
            TransportEvent::ChannelClosed { label } => {
                if label == sdp::CONTROL_LABEL {
                    let _ = self.link.send(Link::ControlClosed);
                }
                if let Some(input) = input {
                    input.channel_closed(&label);
                }
            }
            TransportEvent::IceRestartNeeded { offer_sdp } => {
                tracing::warn!(
                    "guest WebRTC ICE path stayed down past fast-recovery threshold; sending ICE restart offer"
                );
                let _ = self.link.send(Link::IceRestartOffer(offer_sdp));
            }
            // A guest's own BWE caps the shared encode beside the owner's own BWE (or ceiling):
            // every follower forwards the same frames, so the smallest estimate across owner and
            // guests governs while `bitrate_adaptation != off`.
            TransportEvent::BitrateEstimate { target_kbps } => {
                if !self
                    .bitrate_adaptation
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    return;
                }
                self.followers.note_bwe(self.id, target_kbps);
                if let Some(uplink) = self.guests.min_guest_uplink() {
                    self.followers.set_uplink_kbps(uplink);
                }
                if let Some(session) = self.session.upgrade() {
                    if let Some((previous, applied)) =
                        self.guests.apply_guest_bwe(self.id, target_kbps, &session)
                    {
                        tracing::info!(
                            guest = self.id,
                            previous_kbps = previous,
                            applied_kbps = applied,
                            guest_bwe_kbps = target_kbps,
                            "guest BWE adjusted the shared stream bitrate"
                        );
                    }
                } else {
                    self.guests.note_guest_bwe(self.id, target_kbps);
                }
            }
            TransportEvent::Disconnected
            | TransportEvent::Reconnected
            | TransportEvent::ChannelOpen(_)
            | TransportEvent::ChannelRejected(_)
            | TransportEvent::Control { .. } => {}
        }
    }

    fn hooks(self: &Arc<Self>) -> Hooks {
        let (idr, event) = (self.clone(), self.clone());
        Hooks::new(move |reason| idr.keyframe(reason), move |e| event.event(e))
    }
}

/// Answer a guest page's upgrade. The caller checked its origin and that the WebRTC server is
/// on.
pub fn upgrade(
    h: Shared,
    guests: Arc<Guests>,
    socket: WebSocketUpgrade,
    peer: SocketAddr,
    local: SocketAddr,
) -> Response {
    socket
        .protocols([PROTOCOL])
        .max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |socket| connection(h, guests, socket, peer, local))
}

async fn send(socket: &mut WebSocket, message: serde_json::Value) -> bool {
    tokio::time::timeout(
        Duration::from_secs(5),
        socket.send(Message::Text(message.to_string().into())),
    )
    .await
    .is_ok_and(|res| res.is_ok())
}

/// The page's next message; None when it closed or sent something that is not one.
async fn receive(socket: &mut WebSocket) -> Option<Result<In, ()>> {
    loop {
        match socket.recv().await? {
            Ok(Message::Text(text)) => {
                return Some(serde_json::from_str(text.as_str()).map_err(drop));
            }
            Ok(Message::Binary(_)) => return Some(Err(())),
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}

async fn connection(
    h: Shared,
    guests: Arc<Guests>,
    mut socket: WebSocket,
    peer: SocketAddr,
    local: SocketAddr,
) {
    let ip = peer.ip().to_canonical();
    let end = match guests.open_socket(ip, Instant::now()) {
        Ok(()) => {
            let mut slot = SocketSlot {
                guests: guests.clone(),
                peer: ip,
                counted: true,
            };
            guest(
                &h,
                &guests,
                &mut socket,
                SocketAddr::new(ip, peer.port()),
                local,
                &mut slot,
            )
            .await
        }
        Err(error) => {
            tracing::info!(%peer, ?error, "guest socket refused");
            let (code, message) = error.said();
            End::Refused(code, message)
        }
    };
    let said = match &end {
        End::Left(leave) => {
            let (reason, message) = leave.said();
            Some(json!({"type": "ended", "reason": reason, "message": message}))
        }
        End::Refused(code, message) => {
            Some(json!({"type": "error", "code": code, "message": message}))
        }
        End::Unsupported {
            codec,
            profile,
            reason,
        } => Some(json!({
            "type": "error",
            "code": "unsupported-codec",
            "message": format!(
                "This browser cannot play the host's {codec} stream ({profile}). Ask the host to switch the stream to H.264, then join again. ({reason})"
            ),
            "codec": codec,
            "profile": profile,
            "reason": reason,
        })),
        End::Gone => None,
    };
    if let Some(said) = said {
        let _ = send(&mut socket, said).await;
    }
    let _ = socket.send(Message::Close(None)).await;
}

/// The page's end of a failure whose detail stays in the host's log.
const COULD_NOT_START: &str = "The host could not start your stream.";

/// Resolves once `webrtc_server` is turned off or the host begins shutting down.
async fn webrtc_server_off(h: &Shared, check: &mut tokio::time::Interval) {
    loop {
        check.tick().await;
        if !h.config.read().unwrap().webrtc_server()
            || h.stop.load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
    }
}

/// One guest, from its token to the end of its stream.
async fn guest(
    h: &Shared,
    guests: &Arc<Guests>,
    socket: &mut WebSocket,
    peer: SocketAddr,
    local: SocketAddr,
    slot: &mut SocketSlot,
) -> End {
    let refused = |code, message: &str| End::Refused(code, message.into());
    if !h.config.read().unwrap().webrtc_server()
        || h.stop.load(std::sync::atomic::Ordering::Acquire)
    {
        return refused("disabled", "The host turned off the WebRTC server.");
    }
    let (token, name) = match tokio::time::timeout(JOIN_TIMEOUT, receive(socket)).await {
        Ok(Some(Ok(In::Join { token, name }))) => (token, name),
        Ok(Some(_)) => {
            guests.unanswered(peer.ip(), Instant::now());
            return refused("invalid-message", "Send the invite token first.");
        }
        Ok(None) => return End::Gone,
        Err(_) => {
            guests.unanswered(peer.ip(), Instant::now());
            return refused("timeout", "The page did not send its invite in time.");
        }
    };
    let link = tokio::task::spawn_blocking(move || butterpollo_win_io::net::routed_link(peer))
        .await
        .unwrap_or_default();
    let uplink_kbps = link.bps / 1000;
    let Admission {
        id,
        slot: seat,
        name,
        permission,
        owner,
        mut leave,
        address,
    } = match guests.join_with_uplink(peer.ip(), &token, &name, Instant::now(), uplink_kbps) {
        Ok(admission) => admission,
        Err(error) => {
            tracing::info!(%peer, ?error, "guest refused");
            let (code, message) = error.said();
            return End::Refused(code, message);
        }
    };
    slot.joined();
    let _seat = Seat {
        guests: guests.clone(),
        id,
    };
    tracing::info!(guest = id, %name, permission = permission.as_str(), %peer, "guest joined the console stream");
    if h.quick_suspend.suspended() {
        let h_resume = h.clone();
        let _ = tokio::task::spawn_blocking(move || {
            butterpollo_stream::quick_suspend::resume_for(
                &h_resume,
                "a browser guest joined the stream",
            );
        })
        .await;
    }

    let media = media_address(local.ip(), owner.bind, this_pc_address);
    let prepared = match prepare(h, &owner.spec, media, seat, address.as_deref()).await {
        Ok(prepared) => prepared,
        Err(error) => {
            tracing::error!(guest = id, error = %format!("{error:#}"), "guest stream could not be prepared");
            return refused("internal", COULD_NOT_START);
        }
    };
    let video = &owner.spec.video;
    let offer = json!({
        "type": "offer",
        "sdp": prepared.offer.sdp,
        "name": name,
        "permission": permission,
        "codec": video.codec.name(),
        "codecId": video.codec.wire_id(),
        "width": video.width,
        "height": video.height,
        "fps": video.fps,
    });
    if !send(socket, offer).await {
        return End::Gone;
    }
    let mut server_check = tokio::time::interval(SERVER_CHECK);
    server_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut early_candidates = Vec::new();
    let answer_deadline = tokio::time::Instant::now() + ANSWER_TIMEOUT;
    let answer = loop {
        tokio::select! {
            biased;
            Some(why) = leave.recv() => return End::Left(why),
            () = webrtc_server_off(h, &mut server_check) => {
                tracing::info!(guest = id, "guest disconnected: WebRTC server turned off");
                return refused("disabled", "The host turned off the WebRTC server.");
            }
            answer = tokio::time::timeout_at(answer_deadline, receive(socket)) => match answer {
                Ok(Some(Ok(In::Answer { sdp }))) => break sdp,
                Ok(Some(Ok(In::Candidate { candidate }))) => {
                    if early_candidates.len() < 32 {
                        early_candidates.push(candidate);
                    }
                }
                Ok(Some(Ok(In::Leave))) | Ok(None) => return End::Gone,
                Ok(Some(_)) => return refused("invalid-message", "Answer the offer."),
                Err(_) => return refused("timeout", "The page did not answer the offer in time."),
            },
        }
    };

    let (link, mut linked) = unbounded_channel();
    let bridge = Arc::new(Bridge {
        guests: guests.clone(),
        id,
        followers: owner.followers.clone(),
        input: owner.input.guest(id, permission),
        session: owner.session.clone(),
        bitrate_adaptation: AtomicBool::new(guests.bitrate_adaptation()),
        link,
        backoff: Mutex::default(),
    });
    let started = {
        let (h, owner, bridge) = (h.clone(), owner.clone(), bridge.clone());
        tokio::task::spawn_blocking(move || {
            start(
                &h,
                prepared,
                &answer,
                &early_candidates,
                &owner,
                permission,
                peer,
                &bridge,
            )
        })
        .await
        .unwrap_or_else(|error| {
            tracing::error!(guest = id, %error, "starting a guest's stream panicked");
            Err(End::Refused("internal", COULD_NOT_START.into()))
        })
    };
    drop(bridge);
    let handle = match started {
        Ok(handle) => handle,
        Err(end) => return end,
    };
    let candidates = handle.candidate_sender();
    let control = handle.control_sender();
    owner.followers.add(id, handle.feed());
    let _following = Following {
        followers: owner.followers.clone(),
        input: owner.input.clone(),
        id,
        handle: Some(handle),
    };
    // Keyframe requests wait until ICE/DTLS connects (`IdrReason::Connected` /
    // `TransportEvent::Connected`), so joining never burns `KEYFRAME_INTERVAL`
    // while `write_video` would still drop the IDR. Cursor watching likewise waits
    // until `control` opens (`Link::ControlOpen`) so the initial `IMAGE` + `POS`
    // replay is not silently dropped before SCTP comes up.

    let connect = tokio::time::sleep(CONNECT_TIMEOUT);
    tokio::pin!(connect);
    let mut connected = false;
    loop {
        tokio::select! {
            biased;
            Some(why) = leave.recv() => {
                tracing::info!(guest = id, ?why, "guest disconnected by the host");
                return End::Left(why);
            }
            () = webrtc_server_off(h, &mut server_check) => {
                tracing::info!(guest = id, "guest disconnected: WebRTC server turned off");
                return refused("disabled", "The host turned off the WebRTC server.");
            }
            event = linked.recv() => match event {
                Some(Link::Connected) if !connected => {
                    connected = true;
                    tracing::info!(guest = id, "guest stream connected");
                    if !send(socket, json!({"type": "streaming"})).await {
                        return End::Gone;
                    }
                }
                Some(Link::Connected) => {}
                Some(Link::ControlOpen) => {
                    owner.input.cursor_watch(id, control.clone());
                }
                Some(Link::ControlClosed) => {
                    owner.input.cursor_unwatch(id);
                }
                Some(Link::IceRestartOffer(sdp)) => {
                    tracing::info!(guest = id, "sending guest WebRTC ICE restart offer");
                    if !send(socket, json!({"type": "offer", "sdp": sdp})).await {
                        return End::Gone;
                    }
                }
                Some(Link::Closed) | None => {
                    return refused("connection-lost", "The connection to the host was lost.");
                }
            },
            _ = &mut connect, if !connected => {
                tracing::warn!(guest = id, "guest stream did not connect in time");
                return End::Refused("timeout", format!("The stream did not connect. The host's UDP port {} must reach this device.", prepared_port(h, seat)));
            }
            message = receive(socket) => match message {
                Some(Ok(In::Answer { sdp })) => {
                    tracing::info!(guest = id, "forwarding guest WebRTC ICE restart answer");
                    candidates.send_answer(sdp);
                }
                Some(Ok(In::Candidate { candidate })) => {
                    candidates.send(candidate);
                }
                Some(Ok(In::Leave)) | None => return End::Gone,
                Some(_) => {}
            },
        }
    }
}

fn prepared_port(h: &Shared, slot: u16) -> u32 {
    u32::from(h.config.read().unwrap().webrtc_media_port()) + 1 + u32::from(slot)
}

/// The guest's socket, bound and offered.
struct Prepared {
    socket: UdpSocket,
    local: SocketAddr,
    rtc: str0m::Rtc,
    offer: sdp::Offer,
}

/// The host in an address the owner typed (`name`, `name:port`, `[v6]:port`), without the port.
pub(super) fn host_name(host: &str) -> &str {
    if let Some(rest) = host.strip_prefix('[') {
        return rest.split(']').next().unwrap_or_default();
    }
    match host.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) => {
            name
        }
        _ => host,
    }
}

/// The address the owner put in the link, when it is another than the socket's: a router's that
/// forwards to it. None for the socket's own, another family, or a name that does not resolve.
/// Only the owner's address is looked up, never one a guest sent.
async fn advertised_address(host: &str, local: IpAddr) -> Option<IpAddr> {
    let name = host_name(host);
    let address = match name.parse::<IpAddr>() {
        Ok(address) => address,
        Err(_) => tokio::time::timeout(Duration::from_secs(2), tokio::net::lookup_host((name, 0)))
            .await
            .ok()?
            .ok()?
            .map(|a| a.ip())
            .find(|ip| ip.is_ipv4() == local.is_ipv4())?,
    }
    .to_canonical();
    (address != local
        && address.is_ipv4() == local.is_ipv4()
        && !address.is_loopback()
        && !address.is_unspecified()
        && !address.is_multicast())
    .then_some(address)
}

/// Bind the guest's media port on the address its page reached and build its offer for the
/// owner's stream, offered at `advertised` too, the owner's address in the link.
async fn prepare(
    h: &Shared,
    spec: &OfferSpec,
    local: IpAddr,
    slot: u16,
    advertised: Option<&str>,
) -> Result<Prepared> {
    let base = h.config.read().unwrap().webrtc_media_port();
    let port = base
        .checked_add(1 + slot)
        .context("no UDP port is left above webrtc_media_port for guests")?;
    let deadline = tokio::time::Instant::now() + BIND_WAIT;
    let socket = loop {
        match media::bind_socket((local, port).into()) {
            Ok(socket) => break socket,
            Err(error)
                if tokio::time::Instant::now() < deadline
                    && error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::AddrInUse) =>
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => return Err(error.context(format!("binding the guest media port {port}"))),
        }
    };
    let bound = socket.local_addr().context("reading the media address")?;
    tracing::info!(media = %bound, advertised = ?advertised, "guest offer's host candidate");
    let mut rtc = sdp::rtc_config(spec)?.build(Instant::now());
    let mut extra_ips = Vec::new();
    if let Some(host) = advertised
        && let Some(public) = advertised_address(host, bound.ip()).await
    {
        extra_ips.push(public);
    }
    for candidate in collect_local_candidates(bound, &extra_ips) {
        rtc.add_local_candidate(candidate);
    }
    let offer = sdp::create_offer(&mut rtc, spec)?;
    Ok(Prepared {
        socket,
        local: bound,
        rtc,
        offer,
    })
}

/// The followers' shared uplink budget to seed at a guest's start: the
/// smallest routed-link estimate across the guests already watching (this
/// guest's own included, recorded at its join), or `own_kbps` when no guest
/// has a known estimate yet.
fn uplink_seed(guests: &Guests, own_kbps: u64) -> u64 {
    guests.min_guest_uplink().unwrap_or(own_kbps)
}

/// Accept the guest's answer and start its transport. Blocking: it routes and starts threads.
#[allow(clippy::too_many_arguments)]
fn start(
    h: &Shared,
    prepared: Prepared,
    answer: &str,
    early_candidates: &[String],
    owner: &Owner,
    permission: Permission,
    peer: SocketAddr,
    bridge: &Arc<Bridge>,
) -> Result<MediaHandle, End> {
    let Prepared {
        socket,
        local,
        mut rtc,
        offer,
    } = prepared;
    let codec = owner.spec.video.codec.name().to_string();
    let profile = owner.spec.video.codec.profile_label(&owner.spec.video);
    let (ids, answered) =
        sdp::accept_answer(&mut rtc, offer, answer, &owner.spec).map_err(|error| {
            let reason = format!("{error:#}");
            tracing::info!(%peer, error = %reason, "a guest's answer was refused");
            End::Unsupported {
                codec: codec.clone(),
                profile: profile.clone(),
                reason,
            }
        })?;
    for raw in early_candidates {
        if let TrickleCandidate::Candidate(candidate) = parse_trickle_candidate(raw) {
            rtc.add_remote_candidate(candidate);
        }
    }
    if answered.audio_layout != owner.audio_layout {
        return Err(End::Unsupported {
            codec,
            profile,
            reason: "the answer's sound layout differs from the host's stream".into(),
        });
    }
    let link = butterpollo_win_io::net::routed_link(peer);
    // This guest's route joins the followers' shared egress budget (the smallest estimate
    // across guests wins; the bridge refreshes it as estimates arrive). Seed that budget
    // from the cross-guest minimum already on record, not from this guest alone: between
    // the first and the next BWE event, this guest's own larger estimate would otherwise
    // raise the aggregate cap for every guest but itself.
    owner
        .followers
        .set_uplink_kbps(uplink_seed(&bridge.guests, link.bps / 1000));
    let owner_session = owner.session.upgrade();
    let bitrate_adaptation = super::bitrate_adaptation_for(h, owner_session.as_deref());
    bridge.set_bitrate_adaptation(bitrate_adaptation);
    let configured_kbps = h.config.read().unwrap().manual_pacing_kbps().unwrap_or(0);
    let options = TransportOptions {
        pacing: Pacing::Paced {
            configured_kbps,
            link_bps: link.bps,
            wireless: link.wireless,
        },
        bitrate_adaptation,
        video_queue: GUEST_VIDEO_QUEUE,
        loss_permille: 0,
        ..TransportOptions::default()
    };
    let handle = MediaHandle::spawn(
        socket,
        local,
        media::Session {
            rtc,
            ids,
            spec: &owner.spec,
            // The `input` channel is the keyboard and mouse: only with that permission.
            authenticated: Arc::new(AtomicBool::new(permission.keyboard_mouse())),
        },
        options,
        bridge.hooks(),
    )
    .map_err(|error| {
        tracing::error!(%peer, error = %format!("{error:#}"), "a guest's transport did not start");
        End::Refused("internal", COULD_NOT_START.into())
    })?;
    if let Some(session) = owner_session {
        handle.set_bitrate_kbps(session.bitrate.load(std::sync::atomic::Ordering::Acquire));
    }
    if let Some(input) = &bridge.input {
        input.control(handle.control_sender());
    }
    Ok(handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_bridge(
        guests: Arc<Guests>,
        id: u64,
        followers: Arc<Followers>,
        session: Weak<Session>,
    ) -> (Bridge, tokio::sync::mpsc::UnboundedReceiver<Link>) {
        let (link, linked) = unbounded_channel();
        (
            Bridge {
                guests,
                id,
                followers,
                input: None,
                session,
                bitrate_adaptation: AtomicBool::new(true),
                link,
                backoff: Mutex::default(),
            },
            linked,
        )
    }

    #[test]
    fn guest_cursor_watch_waits_for_control_channel_open() {
        let (bridge, mut linked) = test_bridge(
            Arc::new(Guests::default()),
            1,
            Arc::new(Followers::default()),
            Weak::new(),
        );
        bridge.event(TransportEvent::Connected);
        assert_eq!(linked.try_recv().ok(), Some(Link::Connected));
        assert!(linked.try_recv().is_err());

        bridge.event(TransportEvent::ChannelOpen(sdp::GAMEPAD_LABEL.into()));
        bridge.event(TransportEvent::ChannelOpen(sdp::INPUT_LABEL.into()));
        assert!(
            linked.try_recv().is_err(),
            "non-control channels must not arm cursor watching"
        );

        bridge.event(TransportEvent::ChannelOpen(sdp::CONTROL_LABEL.into()));
        assert_eq!(linked.try_recv().ok(), Some(Link::ControlOpen));

        bridge.event(TransportEvent::ChannelClosed {
            label: sdp::CONTROL_LABEL.into(),
        });
        assert_eq!(linked.try_recv().ok(), Some(Link::ControlClosed));
    }

    #[test]
    fn guest_bridge_forwards_ice_restart_offer() {
        let (bridge, mut linked) = test_bridge(
            Arc::new(Guests::default()),
            1,
            Arc::new(Followers::default()),
            Weak::new(),
        );
        bridge.event(TransportEvent::IceRestartNeeded {
            offer_sdp: "v=0\r\n".into(),
        });
        assert_eq!(
            linked.try_recv().ok(),
            Some(Link::IceRestartOffer("v=0\r\n".into()))
        );
    }

    #[test]
    fn guest_bridge_records_its_bwe_into_the_guests_and_followers_minimum() {
        let guests = Arc::new(Guests::default());
        let id = guests.seat_for_test();
        let followers = Arc::new(Followers::default());
        let (bridge, _linked) = test_bridge(guests.clone(), id, followers.clone(), Weak::new());
        bridge.event(TransportEvent::BitrateEstimate { target_kbps: 4_000 });
        assert_eq!(guests.min_guest_bwe(), Some(4_000));
        assert_eq!(followers.min_bwe(), Some(4_000));
        followers.set_uplink_kbps(40_000);
        assert_eq!(followers.capped_bitrate(20_000, true), 20_000);
        // With two follower transports the same uplink splits three ways (owner included).
        let (one, _a) = crate::media::real_handle(Arc::default());
        let (two, _b) = crate::media::real_handle(Arc::default());
        followers.add(id, one.feed());
        followers.add(id + 1, two.feed());
        followers.note_bwe(id + 1, 9_000);
        assert_eq!(followers.capped_bitrate(20_000, true), 13_333);
    }

    #[test]
    fn uplink_seed_is_the_guests_minimum_not_this_guests_own_estimate() {
        let guests = Guests::default();
        // Nobody watching yet: this guest's own estimate seeds the budget.
        assert_eq!(uplink_seed(&guests, 40_000), 40_000);
        let first = guests.seat_for_test();
        let second = guests.seat_for_test();
        {
            let mut inner = guests.inner.lock().unwrap();
            inner.joined.get_mut(&first).unwrap().uplink_kbps = 9_000;
            inner.joined.get_mut(&second).unwrap().uplink_kbps = 5_000;
        }
        // Another guest on a slower route caps the shared budget below this
        // guest's own estimate, from the start rather than the next BWE event.
        assert_eq!(uplink_seed(&guests, 40_000), 5_000);
        // Every estimate unknown: the own estimate again.
        {
            let mut inner = guests.inner.lock().unwrap();
            inner.joined.get_mut(&first).unwrap().uplink_kbps = 0;
            inner.joined.get_mut(&second).unwrap().uplink_kbps = 0;
        }
        assert_eq!(uplink_seed(&guests, 40_000), 40_000);
    }

    #[tokio::test]
    async fn webrtc_server_off_resolves_when_server_disabled() {
        let f = butterpollo_stream::state::test_support::Fixture::new();
        *f.host.config.write().unwrap() =
            butterpollo_config::config::Config::parse("webrtc_server = true\n").unwrap();
        let mut check = tokio::time::interval(Duration::from_millis(20));
        check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let h = f.host.clone();
        let task = tokio::spawn(async move {
            webrtc_server_off(&h, &mut check).await;
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!task.is_finished(), "must stay pending while server is on");

        *f.host.config.write().unwrap() =
            butterpollo_config::config::Config::parse("webrtc_server = false\n").unwrap();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("must resolve once webrtc_server is disabled")
            .unwrap();
    }

    #[test]
    fn guest_bwe_respects_bitrate_adaptation_off_and_recovers_when_link_improves() {
        use butterpollo_session::session::Role;
        use butterpollo_stream::state::test_support::Fixture;
        use std::sync::atomic::Ordering;

        let f = Fixture::new();
        let session = f.session(f.client(u32::MAX), Role::Stream);
        let ceiling = session.bitrate.load(Ordering::Acquire);
        assert!(ceiling > 8_000, "unexpected ceiling {ceiling}");

        let guests = Arc::new(Guests::default());
        let followers = Arc::new(Followers::default());
        guests.owner_started(Owner {
            spec: crate::sdp::testing::spec(crate::sdp::VideoCodec::H264, false),
            audio_layout: None,
            followers: followers.clone(),
            input: InputHandle::probe().0,
            session: Arc::downgrade(&session),
            bind: IpAddr::from([127, 0, 0, 1]),
            networked_owner: true,
        });
        let guest_id = guests.seat_for_test();
        let (bridge, _linked) = test_bridge(
            guests.clone(),
            guest_id,
            followers,
            Arc::downgrade(&session),
        );

        // With `bitrate_adaptation = off`, guest BWE updates must not touch `session.bitrate`.
        bridge.set_bitrate_adaptation(false);
        bridge.event(TransportEvent::BitrateEstimate { target_kbps: 3_000 });
        assert_eq!(session.bitrate.load(Ordering::Acquire), ceiling);
        assert_eq!(guests.min_guest_bwe(), None);

        // With adaptation enabled, a guest dip lowers the shared encode, and recovery raises it
        // back up to the owner's ceiling (and respects any owner BWE cap).
        bridge.set_bitrate_adaptation(true);
        bridge.event(TransportEvent::BitrateEstimate { target_kbps: 4_000 });
        assert_eq!(session.bitrate.load(Ordering::Acquire), 4_000);

        bridge.event(TransportEvent::BitrateEstimate {
            target_kbps: ceiling + 5_000,
        });
        assert_eq!(session.bitrate.load(Ordering::Acquire), ceiling);

        // If owner BWE is below ceiling (e.g., 14 Mbps), guest recovery never exceeds owner BWE.
        assert_eq!(
            guests.apply_owner_bwe(&session, 14_000),
            Some((ceiling, 14_000))
        );
        bridge.event(TransportEvent::BitrateEstimate { target_kbps: 5_000 });
        assert_eq!(session.bitrate.load(Ordering::Acquire), 5_000);
        bridge.event(TransportEvent::BitrateEstimate {
            target_kbps: ceiling,
        });
        assert_eq!(session.bitrate.load(Ordering::Acquire), 14_000);
    }
}
