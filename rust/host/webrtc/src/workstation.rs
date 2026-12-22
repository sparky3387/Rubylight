//! Work-only WebRTC. Every visit owns its own ICE credentials, UDP socket,
//! DTLS state and ordered channels. There is deliberately no game session,
//! guest registry, physical input sink, or host audio route in this module.
use crate::{
    ice_resilience::{TrickleCandidate, collect_local_candidates, parse_trickle_candidate},
    sdp,
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use butterpollo_session::workstation::{
    Attachment,
    presentation::{bridge::AccessUnit, feed::input::Event as Key},
};
use butterpollo_stream::workstation::services::{BrowserAccess, BrowserChannel};
use butterpollo_stream::workstation::services::{BrowserPeers, BrowserSession, browser_addresses};
use butterpollo_win_io::workstation::supervisor::service::bulk::Bytes as PrivateBytes;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, SocketAddr, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    time::{Duration, Instant},
};
use str0m::{
    Event, IceConnectionState, Input, Output, Rtc,
    change::{SdpAnswer, SdpPendingOffer},
    channel::{ChannelConfig, ChannelId, Reliability},
    media::{Direction, Frequency, MediaKind, MediaTime, Mid, Pt},
    net::{Protocol, Receive},
};

const CONTROL: &str = "work-control";
pub struct Peers {
    bind: IpAddr,
    visits: Mutex<HashMap<u64, Peer>>,
}
impl Peers {
    pub fn new(bind: IpAddr) -> Self {
        Self {
            bind,
            visits: Mutex::default(),
        }
    }
}
struct Peer {
    session: BrowserSession,
    signals: SyncSender<Value>,
    video: SyncSender<(u64, bool, Arc<[u8]>)>,
    ready: Arc<AtomicBool>,
    need_idr: Arc<AtomicBool>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.session.connected.store(false, Ordering::Release);
    }
}

impl BrowserPeers for Peers {
    fn signal(
        &self,
        visit: u64,
        session: BrowserSession,
        message: &Value,
    ) -> Result<Option<Value>> {
        let visits = self
            .visits
            .lock()
            .map_err(|_| anyhow::anyhow!("peer registry unavailable"))?;
        ensure!(visit != 0 && (session.current)());
        let kind = message["type"].as_str().context("missing Work signal")?;
        if kind == "work-attach" {
            ensure!(visits.len() < 32 && !visits.contains_key(&visit));
            drop(visits);
            let (mut driver, offer) = Driver::open(
                self.bind,
                session.access.as_ref().is_some_and(BrowserAccess::playback),
            )?;
            let (signals, rx) = mpsc::sync_channel(64);
            let (video, frames) = mpsc::sync_channel(3);
            let ready = Arc::new(AtomicBool::new(false));
            let need_idr = Arc::new(AtomicBool::new(true));
            let peer = Peer {
                session: session.clone(),
                signals,
                video,
                ready: ready.clone(),
                need_idr: need_idr.clone(),
            };
            let (commit_tx, commit_rx) = mpsc::sync_channel::<bool>(1);
            std::thread::Builder::new()
                .name("work-webrtc".into())
                .spawn(move || {
                    // Wait until this visit wins insertion in `self.visits` so a
                    // losing concurrent `work-attach` never runs integrations or
                    // invokes `session.release()` on the winning visit.
                    if commit_rx.recv() != Ok(true) {
                        return;
                    }
                    let _ = driver.run(&session, rx, frames, &ready, &need_idr);
                    session.connected.store(false, Ordering::Release);
                    (session.release)();
                })?;
            let mut visits = self
                .visits
                .lock()
                .map_err(|_| anyhow::anyhow!("peer registry unavailable"))?;
            ensure!(visits.len() < 32 && !visits.contains_key(&visit) && (peer.session.current)());
            visits.insert(visit, peer);
            let _ = commit_tx.send(true);
            return Ok(Some(json!({"type":"offer","sdp":offer})));
        }
        let peer = visits.get(&visit).context("unknown Work visit")?;
        ensure!(
            peer.session.member == session.member
                && peer.session.control == session.control
                && (peer.session.current)()
        );
        match kind {
            "answer" | "ice-candidate" => peer
                .signals
                .try_send(message.clone())
                .map_err(|_| anyhow::anyhow!("Work signalling stopped"))?,
            _ => bail!("unsupported Work signal"),
        }
        Ok(None)
    }
    fn alive(&self, visit: u64) -> bool {
        self.visits.lock().is_ok_and(|peers| {
            peers.get(&visit).is_some_and(|p| {
                p.session.connected.load(Ordering::Acquire) && (p.session.current)()
            })
        })
    }
    fn pending(&self, member: &Attachment) -> bool {
        self.visits.lock().is_ok_and(|peers| {
            peers.values().any(|p| {
                &p.session.member == member
                    && p.session.connected.load(Ordering::Acquire)
                    && (p.session.current)()
            })
        })
    }
    fn pending_visits(&self, member: &Attachment) -> Vec<u64> {
        let Ok(peers) = self.visits.lock() else {
            return Vec::new();
        };
        let mut visits = peers
            .iter()
            .filter(|(_, p)| {
                &p.session.member == member
                    && p.session.connected.load(Ordering::Acquire)
                    && (p.session.current)()
            })
            .map(|(visit, _)| *visit)
            .collect::<Vec<_>>();
        visits.sort_unstable();
        visits
    }
    fn video(&self, member: &Attachment, unit: &AccessUnit) -> bool {
        let Ok(peers) = self.visits.lock() else {
            return false;
        };
        let mut request = false;
        let mut data = None;
        for peer in peers.values().filter(|p| {
            &p.session.member == member && p.ready.load(Ordering::Acquire) && (p.session.current)()
        }) {
            if !unit.idr && peer.need_idr.load(Ordering::Acquire) {
                request = true;
                continue;
            }
            let bytes = data.get_or_insert_with(|| Arc::<[u8]>::from(unit.bytes.as_slice()));
            if unit.idr {
                peer.need_idr.store(false, Ordering::Release);
            }
            let Ok(surface) = peer.session.surface.read() else {
                continue;
            };
            if peer
                .video
                .try_send((surface.revision, unit.idr, bytes.clone()))
                .is_err()
            {
                peer.need_idr.store(true, Ordering::Release);
                request = true;
            }
        }
        request
    }
    fn close(&self, visit: u64) {
        self.visits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&visit);
    }
    fn close_member(&self, member: &Attachment) -> Vec<u64> {
        let mut visits = self.visits.lock().unwrap_or_else(|e| e.into_inner());
        let closing: Vec<u64> = visits
            .iter()
            .filter(|(_, peer)| &peer.session.member == member)
            .map(|(visit, _)| *visit)
            .collect();
        for visit in &closing {
            visits.remove(visit);
        }
        closing
    }
    fn interrupt(&self) {
        self.visits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

const FRAGMENT: usize = 32 * 1024;
// A single bounded RGBA item plus base64 expansion and its JSON envelope.
const MAX_JSON: usize = (((32usize << 20).div_ceil(3)) * 4) + 4096;
const FRAGMENT_TTL: Duration = Duration::from_secs(15);

// A viewer never enters the fragment or controller JSON decoder.
fn viewer_keyframe(text: &str) -> Result<()> {
    #[derive(serde::Deserialize)]
    struct Request<'a> {
        #[serde(rename = "type")]
        kind: &'a str,
    }
    ensure!(
        text.len() <= 4096 && serde_json::from_str::<Request<'_>>(text)?.kind == "request-keyframe"
    );
    Ok(())
}

fn safe_transfer_id(value: &Value) -> Value {
    value
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control))
        .map_or(Value::Null, |id| Value::String(id.to_owned()))
}

struct Partial {
    started: Instant,
    id: String,
    next: u64,
    total: u64,
    bytes: PrivateBytes,
}
#[derive(Default)]
struct WorkMessages {
    active: Option<ChannelId>,
    partial: Option<Partial>,
    outgoing: VecDeque<PrivateBytes>,
    serial: u64,
}
impl WorkMessages {
    fn expire(&mut self, now: Instant) {
        if self
            .partial
            .as_ref()
            .is_some_and(|p| now.duration_since(p.started) >= FRAGMENT_TTL)
        {
            self.partial = None;
        }
    }
    fn decode(&mut self, channel: ChannelId, text: &str) -> Result<Option<Value>> {
        self.expire(Instant::now());
        let msg: Value = serde_json::from_str(text)?;
        if msg["type"] != "work_fragment" {
            if !matches!(
                msg["type"].as_str(),
                Some("request-keyframe" | "release-input")
            ) {
                ensure!(self.partial.is_none());
                ensure!(*self.active.get_or_insert(channel) == channel);
            }
            return Ok(Some(msg));
        }
        ensure!(*self.active.get_or_insert(channel) == channel);
        let id = msg["id"].as_str().context("missing fragment id")?;
        let seq = msg["seq"].as_u64().context("missing fragment number")?;
        let total = msg["total"].as_u64().context("missing fragment count")?;
        ensure!(
            !id.is_empty()
                && id.len() <= 128
                && total != 0
                && total <= MAX_JSON.div_ceil(FRAGMENT) as u64
        );
        let data = B64.decode(msg["data"].as_str().context("missing fragment data")?)?;
        ensure!(!data.is_empty() && data.len() <= FRAGMENT);
        if self.partial.is_none() {
            ensure!(seq == 0);
        }
        let pending = self.partial.get_or_insert_with(|| Partial {
            started: Instant::now(),
            id: id.into(),
            total,
            next: 0,
            bytes: PrivateBytes(Vec::with_capacity(FRAGMENT)),
        });
        ensure!(
            pending.id == id
                && pending.total == total
                && pending.next == seq
                && pending.bytes.0.len() + data.len() <= MAX_JSON
        );
        let bytes = &mut pending.bytes.0;
        if bytes.len() + data.len() > bytes.capacity() {
            let capacity = (bytes.capacity() * 2)
                .max(bytes.len() + data.len())
                .min(MAX_JSON);
            let mut grown = Vec::with_capacity(capacity);
            grown.extend_from_slice(bytes);
            let mut old = std::mem::replace(bytes, grown);
            butterpollo_win_io::workstation::supervisor::service::bulk::wipe(&mut old);
        }
        pending.bytes.0.extend_from_slice(&PrivateBytes(data).0);
        pending.next += 1;
        if pending.next < total {
            return Ok(None);
        }
        let item = self.partial.take().context("missing fragment")?;
        let message: Value = serde_json::from_slice(&item.bytes.0)?;
        ensure!(message["type"] != "work_fragment");
        Ok(Some(message))
    }
    fn execute(&mut self, channel: &mut BrowserChannel, msg: &Value) -> Result<()> {
        let data = msg["data"]
            .as_str()
            .map(|text| B64.decode(text))
            .transpose()?
            .unwrap_or_default();
        if let Some((reply, data)) = channel.request(msg, &PrivateBytes(data).0)? {
            self.reply(reply, data)?
        }
        Ok(())
    }
    fn reply(&mut self, mut msg: Value, data: Vec<u8>) -> Result<()> {
        if !data.is_empty() {
            msg["data"] = json!(B64.encode(&PrivateBytes(data).0))
        }
        let bytes = PrivateBytes(serde_json::to_vec(&msg)?);
        ensure!(
            bytes.0.len() <= MAX_JSON
                && self.outgoing.iter().map(|b| b.0.len()).sum::<usize>() + bytes.0.len()
                    <= 2 * MAX_JSON
        );
        if bytes.0.len() <= 48 * 1024 {
            self.outgoing.push_back(bytes);
            return Ok(());
        }
        self.serial = self
            .serial
            .checked_add(1)
            .context("message sequence exhausted")?;
        let total = bytes.0.len().div_ceil(FRAGMENT);
        for (seq, chunk) in bytes.0.chunks(FRAGMENT).enumerate() {
            self.outgoing.push_back(PrivateBytes(serde_json::to_vec(
                &json!({"type":"work_fragment","id":self.serial.to_string(),
                "seq":seq,"total":total,"data":B64.encode(chunk)}),
            )?));
        }
        Ok(())
    }
}

struct Driver {
    rtc: Rtc,
    socket: UdpSocket,
    local: SocketAddr,
    pending: Option<SdpPendingOffer>,
    video: Mid,
    audio: Option<Mid>,
    messages: WorkMessages,
    input: Option<ChannelId>,
    controls: Vec<ChannelId>,
    cursor: (u32, u32),
}
impl Driver {
    fn open(bind: IpAddr, playback: bool) -> Result<(Self, String)> {
        let socket = UdpSocket::bind((bind, 0))?;
        socket.set_nonblocking(true)?;
        let port = socket.local_addr()?.port();
        let ips = browser_addresses(bind);
        let local = SocketAddr::new(*ips.first().context("no Work media interface")?, port);
        let mut rtc = sdp::rtc_config(&sdp::OfferSpec {
            video: sdp::VideoMode {
                codec: sdp::VideoCodec::H264,
                width: 1280,
                height: 720,
                fps: 30,
                hdr: false,
                bitrate_kbps: 8000,
            },
            audio: sdp::AudioMode::stereo(),
            rtx: true,
        })?
        .build(Instant::now());
        let candidates = collect_local_candidates(local, &ips);
        ensure!(!candidates.is_empty());
        for c in candidates {
            rtc.add_local_candidate(c);
        }
        let mut api = rtc.sdp_api();
        let video = api.add_media(
            MediaKind::Video,
            Direction::SendOnly,
            Some("work-video".into()),
            Some("video".into()),
            None,
        );
        let audio = playback.then(|| {
            api.add_media(
                MediaKind::Audio,
                Direction::SendOnly,
                Some("work-audio".into()),
                Some("work-audio".into()),
                None,
            )
        });
        api.add_channel_with_config(ChannelConfig {
            label: CONTROL.into(),
            ordered: true,
            reliability: Reliability::Reliable,
            ..Default::default()
        });
        let (offer, pending) = api.apply().context("Work negotiation unavailable")?;
        Ok((
            Self {
                rtc,
                socket,
                local,
                pending: Some(pending),
                video,
                audio,
                messages: WorkMessages::default(),
                input: None,
                controls: vec![],
                cursor: (0, 0),
            },
            offer.to_sdp_string(),
        ))
    }
    fn signal(&mut self, message: &Value) -> Result<()> {
        match message["type"].as_str() {
            Some("answer") => {
                let pending = self.pending.take().context("repeated Work answer")?;
                let answer =
                    SdpAnswer::from_sdp_string(message["sdp"].as_str().context("missing answer")?)?;
                self.rtc.sdp_api().accept_answer(pending, answer)?;
            }
            Some("ice-candidate") => {
                let raw = message["candidate"]["candidate"]
                    .as_str()
                    .context("missing candidate")?;
                if let TrickleCandidate::Candidate(c) = parse_trickle_candidate(raw) {
                    self.rtc.add_remote_candidate(c);
                }
            }
            _ => bail!("invalid Work signal"),
        }
        Ok(())
    }
    fn run(
        &mut self,
        s: &BrowserSession,
        signals: mpsc::Receiver<Value>,
        frames: mpsc::Receiver<(u64, bool, Arc<[u8]>)>,
        ready: &AtomicBool,
        key: &AtomicBool,
    ) -> Result<()> {
        let start = Instant::now();
        let mut integrations = s.access.as_ref().map(BrowserAccess::open).transpose()?;
        let mut audio_clock: Option<(u64, Instant)> = None;
        let mut audio_next = start;
        let mut buf = vec![0u8; 65536];
        let mut revision = 0;
        let mut frame_selector = VideoFrameSelector::default();
        let mut queued_frames = Vec::new();
        while self.rtc.is_alive() && s.connected.load(Ordering::Acquire) && (s.current)() {
            ensure!(ready.load(Ordering::Acquire) || start.elapsed() < Duration::from_secs(30));
            let mut hit_limit = false;
            let mut signal_count = 0usize;
            for msg in signals.try_iter().take(16) {
                signal_count += 1;
                self.signal(&msg)?;
            }
            if signal_count == 16 {
                hit_limit = true;
            }
            let mut recv_count = 0usize;
            let mut transient_recv_errors = 0usize;
            for _ in 0..32 {
                let (n, from) = match self.socket.recv_from(&mut buf) {
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::Interrupted
                        ) =>
                    {
                        transient_recv_errors += 1;
                        if transient_recv_errors >= 8 {
                            std::thread::sleep(Duration::from_millis(1));
                            break;
                        }
                        continue;
                    }
                    other => other?,
                };
                recv_count += 1;
                if let Ok(receive) = Receive::new(Protocol::Udp, from, self.local, &buf[..n]) {
                    let input = Input::Receive(Instant::now(), receive);
                    if self.rtc.accepts(&input) {
                        self.rtc.handle_input(input)?;
                    }
                }
            }
            if recv_count == 32 {
                hit_limit = true;
            }
            let now = Instant::now();
            self.messages.expire(now);
            self.rtc.handle_input(Input::Timeout(now))?;
            if ready.load(Ordering::Acquire)
                && let Some(work) = integrations.as_mut()
            {
                if let Some(mid) = self.audio
                    && now >= audio_next
                {
                    match work.audio()? {
                        Some(data) => {
                            let wall_stamp =
                                (now.duration_since(start).as_micros() * 48 / 1000) as u64;
                            let stamp = match audio_clock {
                                Some((next, last))
                                    if now.saturating_duration_since(last)
                                        < Duration::from_millis(50) =>
                                {
                                    next
                                }
                                Some((next, _)) => wall_stamp.max(next),
                                None => wall_stamp,
                            };
                            audio_clock = Some((stamp + 240, now));
                            let next_grid = audio_next + Duration::from_millis(5);
                            audio_next = if next_grid < now {
                                now + Duration::from_millis(5)
                            } else {
                                next_grid
                            };
                            let time = MediaTime::new(stamp, Frequency::FORTY_EIGHT_KHZ);
                            ensure!((s.current)());
                            self.rtc.writer(mid).context("missing Work audio")?.write(
                                Pt::new_with_value(sdp::AUDIO_PT),
                                now,
                                time,
                                data,
                            )?;
                        }
                        None => {
                            audio_next = now + Duration::from_millis(3);
                        }
                    }
                }
                if self.messages.active.is_some() && work.refresh_policy()? {
                    self.messages.outgoing.clear();
                    self.messages.partial = None;
                    self.messages.reply(json!({"type":"work-error","message":"Shared folders changed. Refresh files and restart affected transfers."}),vec![])?;
                }
                if let Some(id) = self.messages.active {
                    let mut ch = self.rtc.channel(id).context("missing Work control")?;
                    if ch.buffered_amount() < 256 * 1024 {
                        if self.messages.outgoing.is_empty()
                            && let Some((msg, bytes)) = work.next_download()?
                        {
                            self.messages.reply(msg, bytes)?;
                        }
                        if let Some(packet) = self.messages.outgoing.front() {
                            ensure!((s.current)());
                            if ch.write(false, &packet.0)? {
                                self.messages.outgoing.pop_front();
                            }
                        }
                    }
                }
            }
            queued_frames.clear();
            while let Ok(frame) = frames.try_recv() {
                let surface = s
                    .surface
                    .read()
                    .map_err(|_| anyhow::anyhow!("surface unavailable"))?;
                let surface_rev = surface.revision;
                let surface_size = surface.size;
                drop(surface);
                queued_frames.push((frame, surface_rev, surface_size));
            }
            let (selected, request_keyframe) = frame_selector.select(queued_frames.drain(..));
            if request_keyframe {
                key.store(true, Ordering::Release);
            }
            if let Some(SelectedVideo {
                frame: (stamp, _idr, bytes),
                size: latest_size,
            }) = selected
            {
                if revision != stamp {
                    revision = stamp;
                    self.cursor = (latest_size.0 / 2, latest_size.1 / 2);
                }
                ensure!((s.current)());
                let time = MediaTime::new(
                    (now.duration_since(start).as_micros() * 90 / 1000) as u64,
                    Frequency::NINETY_KHZ,
                );
                self.rtc
                    .writer(self.video)
                    .context("missing Work video")?
                    .write(Pt::new_with_value(sdp::VIDEO_PT), now, time, bytes)?;
            }
            let next_timeout = loop {
                match self.rtc.poll_output()? {
                    Output::Timeout(at) => break Some(at),
                    Output::Transmit(packet) => {
                        ensure!(s.connected.load(Ordering::Acquire) && (s.current)());
                        match self.socket.send_to(&packet.contents, packet.destination) {
                            Ok(_) => {}
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    std::io::ErrorKind::WouldBlock
                                        | std::io::ErrorKind::ConnectionReset
                                        | std::io::ErrorKind::Interrupted
                                ) => {}
                            Err(e) => return Err(e.into()),
                        }
                    }
                    Output::Event(Event::Connected) => ready.store(true, Ordering::Release),
                    Output::Event(Event::KeyframeRequest(_)) => key.store(true, Ordering::Release),
                    Output::Event(Event::ChannelOpen(id, label)) => {
                        let mut channel = self.rtc.channel(id).context("missing channel")?;
                        ensure!(channel.config().is_some_and(
                            |c| c.ordered && matches!(c.reliability, Reliability::Reliable)
                        ));
                        match label.as_str() {
                            CONTROL if self.controls.len() < 2 => {
                                self.controls.push(id);
                                if s.control {
                                    self.messages.active.get_or_insert(id);
                                }
                                ensure!(channel.write(false, br#"{"type":"work-ready"}"#)?);
                            }
                            "input" if s.control && self.input.is_none() => self.input = Some(id),
                            _ => bail!("unapproved Work channel"),
                        }
                    }
                    Output::Event(Event::ChannelData(d)) => {
                        ensure!(!d.binary && d.data.len() <= 64 * 1024 && (s.current)());
                        let text = std::str::from_utf8(&d.data)?;
                        if s.control && self.input == Some(d.id) {
                            ensure!(text.len() <= 4096);
                            let surface = *s
                                .surface
                                .read()
                                .map_err(|_| anyhow::anyhow!("surface unavailable"))?;
                            if surface.revision == revision && revision != 0 {
                                self.input(s, surface.size, text)?;
                            }
                        } else {
                            ensure!(self.controls.contains(&d.id));
                            if !s.control {
                                viewer_keyframe(text)?;
                                key.store(true, Ordering::Release);
                                continue;
                            }
                            let Some(msg) = self.messages.decode(d.id, text)? else {
                                continue;
                            };
                            match msg["type"].as_str() {
                                Some("request-keyframe") => key.store(true, Ordering::Release),
                                Some("release-input") if s.control => {
                                    deliver_input_event(
                                        Key::Release,
                                        None,
                                        &*s.current,
                                        &*s.input,
                                        &*s.release,
                                    )?;
                                }
                                _ if s.control => {
                                    let channel = integrations
                                        .as_mut()
                                        .context("missing browser approval")?;
                                    if self.messages.execute(channel, &msg).is_err() {
                                        let transfer_id = safe_transfer_id(&msg["transfer_id"]);
                                        self.messages.reply(json!({"type":"work-error","transfer_id":transfer_id,
                                            "message":"The requested Work action was refused. Check the current grant and shared folder."}),vec![])?;
                                    }
                                }
                                _ => bail!("unsupported Work control"),
                            }
                        }
                    }
                    Output::Event(
                        Event::ChannelClose(_)
                        | Event::IceConnectionStateChange(IceConnectionState::Disconnected),
                    ) => return Ok(()),
                    _ => {}
                }
            };
            let now = Instant::now();
            let timeout_due = next_timeout.is_some_and(|at| at <= now);
            if !hit_limit && !timeout_due {
                let wait = next_timeout
                    .map(|at| {
                        at.saturating_duration_since(now)
                            .min(Duration::from_millis(1))
                    })
                    .unwrap_or(Duration::from_millis(1));
                if !wait.is_zero() {
                    butterpollo_win_graphics::timing::wait(wait);
                }
            }
        }
        Ok(())
    }
    fn input(&mut self, s: &BrowserSession, size: (u32, u32), text: &str) -> Result<()> {
        dispatch_input_message(
            &mut self.cursor,
            size,
            text,
            &*s.current,
            &*s.input,
            &*s.release,
        )
    }
}

fn is_release_event(event: Key) -> bool {
    matches!(
        event,
        Key::Key { down: false, .. }
            | Key::Button { down: false, .. }
            | Key::Release
            | Key::Pen { buttons: 0, .. }
    )
}

fn deliver_input_event(
    event: Key,
    wheel: Option<(i16, bool)>,
    current: &dyn Fn() -> bool,
    send: &dyn Fn(Key, Option<(i16, bool)>) -> bool,
    release: &dyn Fn(),
) -> Result<()> {
    if send(event, wheel) {
        return Ok(());
    }
    if is_release_event(event) {
        // Reconcile held inputs on the worker before accepting any further
        // input so transient delivery rejections can never leave keys or
        // buttons stuck held.
        release();
    }
    ensure!(current());
    Ok(())
}

fn dispatch_input_message(
    cursor: &mut (u32, u32),
    size: (u32, u32),
    text: &str,
    current: &dyn Fn() -> bool,
    send: &dyn Fn(Key, Option<(i16, bool)>) -> bool,
    release: &dyn Fn(),
) -> Result<()> {
    use butterpollo_session::webrtc::input::{InputMessage as Msg, parse};
    let (w, h) = (size.0.saturating_sub(1), size.1.saturating_sub(1));
    let (x, y) = *cursor;
    let event = match parse(text)? {
        Msg::Key { code, down } => {
            let Some(code) = usage(&code) else {
                return Ok(());
            };
            Key::Key { code, down }
        }
        Msg::MouseMove { dx, dy } => {
            *cursor = (
                (f64::from(x) + dx).round().clamp(0., w.into()) as u32,
                (f64::from(y) + dy).round().clamp(0., h.into()) as u32,
            );
            Key::Move {
                x: cursor.0,
                y: cursor.1,
            }
        }
        Msg::MousePosition { x, y } => {
            ensure!((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y));
            *cursor = (
                (x * f64::from(w)).round() as u32,
                (y * f64::from(h)).round() as u32,
            );
            Key::Move {
                x: cursor.0,
                y: cursor.1,
            }
        }
        Msg::MouseButton { button, down } => Key::Button {
            x,
            y,
            button: button as u16 + 1,
            down,
        },
        Msg::Wheel { dx, dy } => {
            for (delta, horizontal) in [(dx, true), (-dy, false)] {
                let delta = delta.round().clamp(-32767., 32767.) as i16;
                if delta != 0 && !send(Key::Move { x, y }, Some((delta, horizontal))) {
                    ensure!(current());
                    return Ok(());
                }
            }
            return Ok(());
        }
        Msg::Text { .. } => return Ok(()),
    };
    deliver_input_event(event, None, current, send, release)
}

type VideoFrame = (u64, bool, Arc<[u8]>);

struct SelectedVideo {
    frame: VideoFrame,
    size: (u32, u32),
}

/// Selects at most one encoded video frame per browser WebRTC tick and withholds
/// dependent non-IDR frames after dropping any queued non-IDR or revision-mismatched
/// frame until a matching-revision IDR arrives.
#[derive(Default)]
struct VideoFrameSelector {
    awaiting_idr: bool,
}

impl VideoFrameSelector {
    fn select(
        &mut self,
        incoming: impl IntoIterator<Item = (VideoFrame, u64, (u32, u32))>,
    ) -> (Option<SelectedVideo>, bool) {
        let mut selected: Option<SelectedVideo> = None;
        let mut request_keyframe = false;
        for (frame, surface_rev, surface_size) in incoming {
            if frame.0 != surface_rev {
                self.awaiting_idr = true;
                request_keyframe = true;
                continue;
            }
            if frame.1 {
                self.awaiting_idr = false;
                request_keyframe = false;
                selected = Some(SelectedVideo {
                    frame,
                    size: surface_size,
                });
                continue;
            }
            if self.awaiting_idr {
                request_keyframe = true;
                continue;
            }
            selected = match selected {
                None => Some(SelectedVideo {
                    frame,
                    size: surface_size,
                }),
                Some(prev) if prev.frame.1 => {
                    // Dropping the trailing non-IDR breaks the reference chain for
                    // subsequent non-IDRs until a fresh IDR arrives.
                    self.awaiting_idr = true;
                    request_keyframe = true;
                    Some(prev)
                }
                Some(_) => {
                    // Dropping the earlier queued non-IDR invalidates this dependent
                    // frame and all following non-IDRs until an IDR arrives.
                    self.awaiting_idr = true;
                    request_keyframe = true;
                    None
                }
            };
        }
        (selected, request_keyframe)
    }
}

fn usage(code: &str) -> Option<u16> {
    match code {
        "IntlBackslash" => return Some(0x64),
        "IntlHash" => return Some(0x32),
        _ => {}
    }
    use butterpollo_input_policy::hid_keymap::{HidKey, resolve};
    let (vk, ext) = butterpollo_session::webrtc::input::virtual_key(code)?;
    if let Some(HidKey::Keyboard(k)) = resolve(vk, 0, ext) {
        return Some(k.into());
    }
    match code.as_bytes() {
        [b'K', b'e', b'y', c @ b'A'..=b'Z'] => Some(u16::from(c - b'A') + 4),
        [b'D', b'i', b'g', b'i', b't', c @ b'1'..=b'9'] => Some(u16::from(c - b'1') + 0x1e),
        b"Digit0" => Some(0x27),
        _ => [
            "Minus",
            "Equal",
            "BracketLeft",
            "BracketRight",
            "Backslash",
            "IntlHash",
            "Semicolon",
            "Quote",
            "Backquote",
            "Comma",
            "Period",
            "Slash",
        ]
        .iter()
        .position(|k| *k == code)
        .map(|p| 0x2d + p as u16),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn workstation_offer_negotiates_only_video_and_sctp_and_rejects_replay() {
        use sdp::testing::{answer, client, spec};
        let spec = spec(sdp::VideoCodec::H264, false);
        let mut browser = client(&spec, "127.0.0.1:56000".parse().unwrap());
        let (mut driver, offer) = Driver::open("127.0.0.1".parse().unwrap(), false).unwrap();
        assert!(
            offer.contains("m=video")
                && offer.contains("m=application")
                && !offer.contains("m=audio")
        );
        let msg = json!({"type":"answer","sdp":answer(&mut browser,&offer)});
        driver.signal(&msg).unwrap();
        assert!(driver.signal(&msg).is_err());
        assert!(driver.signal(&json!({"type":"launch"})).is_err());
        let addr = driver.local;
        drop(driver);
        assert!(UdpSocket::bind(addr).is_ok());
    }
    #[test]
    fn viewers_only_request_keyframes() {
        assert!(viewer_keyframe(r#"{"type":"request-keyframe"}"#).is_ok());
        for kind in [
            "release-input",
            "work_fragment",
            "files_list",
            "clipboard_read",
        ] {
            assert!(viewer_keyframe(&json!({"type":kind}).to_string()).is_err());
        }
    }
    #[test]
    fn fragments_grow_on_receipt_and_expire_even_when_idle() {
        let mut rtc = sdp::testing::client(
            &sdp::testing::spec(sdp::VideoCodec::H264, false),
            "127.0.0.1:56003".parse().unwrap(),
        );
        let id = rtc
            .sdp_api()
            .add_channel_with_config(ChannelConfig::default());
        let mut messages = WorkMessages::default();
        let fragment = |seq| {
            json!({"type":"work_fragment","id":"a","total":MAX_JSON.div_ceil(FRAGMENT),
            "seq":seq,"data":B64.encode(vec![1;FRAGMENT])})
            .to_string()
        };
        messages.decode(id, &fragment(0)).unwrap();
        let first = messages.partial.as_ref().unwrap();
        assert_eq!(first.bytes.0.capacity(), FRAGMENT);
        let started = first.started;
        messages.decode(id, &fragment(1)).unwrap();
        messages.expire(started + Duration::from_secs(14));
        assert_eq!(
            messages.partial.as_ref().unwrap().bytes.0.len(),
            2 * FRAGMENT
        );
        messages.expire(started + Duration::from_secs(15));
        assert!(messages.partial.is_none());
        assert!(messages.decode(id, &fragment(2)).is_err());
        assert!(messages.partial.is_none());
    }
    #[test]
    fn work_control_reassembles_large_utf8_and_rejects_reordered_parts() {
        let mut rtc = sdp::testing::client(
            &sdp::testing::spec(sdp::VideoCodec::H264, false),
            "127.0.0.1:56003".parse().unwrap(),
        );
        let id = rtc
            .sdp_api()
            .add_channel_with_config(ChannelConfig::default());
        let mut sender = WorkMessages::default();
        let mut receiver = WorkMessages::default();
        let msg = json!({"type":"clipboard_text","text":"中".repeat(90_000)});
        sender.reply(msg.clone(), vec![]).unwrap();
        assert!(sender.outgoing.len() > 2);
        let second = std::str::from_utf8(&sender.outgoing[1].0).unwrap();
        assert!(WorkMessages::default().decode(id, second).is_err());
        while let Some(part) = sender.outgoing.pop_front() {
            assert!(part.0.len() < 48 * 1024);
            let received = receiver
                .decode(id, std::str::from_utf8(&part.0).unwrap())
                .unwrap();
            assert_eq!(
                received.as_ref(),
                sender.outgoing.is_empty().then_some(&msg)
            );
        }
    }

    #[test]
    fn workstation_playback_uses_a_dedicated_opus_track() {
        let (_, offer) = Driver::open("127.0.0.1".parse().unwrap(), true).unwrap();
        assert!(
            offer.contains("m=audio")
                && offer.contains("work-audio")
                && offer.contains("opus/48000/2")
        );
    }
    #[test]
    fn workstation_input_is_keyboard_page_only() {
        assert_eq!(usage("KeyA"), Some(4));
        assert_eq!(usage("Digit1"), Some(30));
        assert_eq!(usage("IntlBackslash"), Some(0x64));
        assert_eq!(usage("IntlHash"), Some(0x32));
        assert_eq!(usage("AudioVolumeMute"), None);
        assert_eq!(usage("Unknown"), None);
    }

    #[test]
    fn browser_input_ignores_unmapped_keys_text_and_transient_declines_while_live() {
        let mut cursor = (10, 20);
        let size = (1280, 720);
        let delivered = Mutex::new(Vec::new());
        let accept = AtomicBool::new(true);
        let live = AtomicBool::new(true);
        let releases = std::sync::atomic::AtomicUsize::new(0);
        let send = |ev: Key, wheel: Option<(i16, bool)>| {
            if !accept.load(Ordering::Acquire) {
                return false;
            }
            delivered.lock().unwrap().push((ev, wheel));
            true
        };
        let current = || live.load(Ordering::Acquire);
        let release = || {
            releases.fetch_add(1, Ordering::AcqRel);
        };

        // ISO keys map directly to USB HID usages 0x64 and 0x32.
        dispatch_input_message(
            &mut cursor,
            size,
            r#"{"v":1,"type":"key","code":"IntlBackslash","down":true}"#,
            &current,
            &send,
            &release,
        )
        .unwrap();
        dispatch_input_message(
            &mut cursor,
            size,
            r#"{"v":1,"type":"key","code":"IntlHash","down":false}"#,
            &current,
            &send,
            &release,
        )
        .unwrap();
        assert!(
            *delivered.lock().unwrap()
                == vec![
                    (
                        Key::Key {
                            code: 0x64,
                            down: true
                        },
                        None
                    ),
                    (
                        Key::Key {
                            code: 0x32,
                            down: false
                        },
                        None
                    ),
                ]
        );
        delivered.lock().unwrap().clear();

        // Unmapped keys and text injection events are cleanly ignored instead of closing WebRTC.
        dispatch_input_message(
            &mut cursor,
            size,
            r#"{"v":1,"type":"key","code":"AudioVolumeMute","down":true}"#,
            &current,
            &send,
            &release,
        )
        .unwrap();
        dispatch_input_message(
            &mut cursor,
            size,
            r#"{"v":1,"type":"text","text":"äöü"}"#,
            &current,
            &send,
            &release,
        )
        .unwrap();
        assert!(delivered.lock().unwrap().is_empty());

        // Transient input decline for non-release events while session stays current does not kill WebRTC or force release.
        accept.store(false, Ordering::Release);
        dispatch_input_message(
            &mut cursor,
            size,
            r#"{"v":1,"type":"key","code":"KeyA","down":true}"#,
            &current,
            &send,
            &release,
        )
        .unwrap();
        dispatch_input_message(
            &mut cursor,
            size,
            r#"{"v":1,"type":"mouse-move","dx":5,"dy":-3}"#,
            &current,
            &send,
            &release,
        )
        .unwrap();
        dispatch_input_message(
            &mut cursor,
            size,
            r#"{"v":1,"type":"wheel","dx":0,"dy":120}"#,
            &current,
            &send,
            &release,
        )
        .unwrap();
        assert_eq!(releases.load(Ordering::Acquire), 0);

        // Once the session is no longer current, an input decline terminates WebRTC.
        live.store(false, Ordering::Release);
        assert!(
            dispatch_input_message(
                &mut cursor,
                size,
                r#"{"v":1,"type":"key","code":"KeyA","down":true}"#,
                &current,
                &send,
                &release,
            )
            .is_err()
        );
        assert!(
            dispatch_input_message(
                &mut cursor,
                size,
                r#"{"v":1,"type":"wheel","dx":0,"dy":120}"#,
                &current,
                &send,
                &release,
            )
            .is_err()
        );
    }

    #[test]
    fn rejected_release_events_trigger_session_release_reconciliation() {
        let mut cursor = (10, 20);
        let size = (1280, 720);
        let accept = AtomicBool::new(false);
        let live = AtomicBool::new(true);
        let releases = std::sync::atomic::AtomicUsize::new(0);
        let send = |_ev: Key, _wheel: Option<(i16, bool)>| accept.load(Ordering::Acquire);
        let current = || live.load(Ordering::Acquire);
        let release = || {
            releases.fetch_add(1, Ordering::AcqRel);
        };

        // Rejected key-up must invoke session release reconciliation before returning Ok.
        dispatch_input_message(
            &mut cursor,
            size,
            r#"{"v":1,"type":"key","code":"KeyA","down":false}"#,
            &current,
            &send,
            &release,
        )
        .unwrap();
        assert_eq!(releases.load(Ordering::Acquire), 1);

        // Rejected mouse button-up must invoke session release reconciliation.
        dispatch_input_message(
            &mut cursor,
            size,
            r#"{"v":1,"type":"mouse-button","button":0,"down":false}"#,
            &current,
            &send,
            &release,
        )
        .unwrap();
        assert_eq!(releases.load(Ordering::Acquire), 2);

        // Rejected explicit release-all (work-control "release-input") must invoke session release.
        deliver_input_event(Key::Release, None, &current, &send, &release).unwrap();
        assert_eq!(releases.load(Ordering::Acquire), 3);

        // Rejected pen button-up (buttons: 0) must invoke session release reconciliation.
        deliver_input_event(
            Key::Pen {
                x: 10,
                y: 20,
                pressure: 0,
                tilt_x: 0,
                tilt_y: 0,
                buttons: 0,
                flags: 0,
            },
            None,
            &current,
            &send,
            &release,
        )
        .unwrap();
        assert_eq!(releases.load(Ordering::Acquire), 4);

        // Accepted release events do NOT trigger redundant full-session release.
        accept.store(true, Ordering::Release);
        dispatch_input_message(
            &mut cursor,
            size,
            r#"{"v":1,"type":"key","code":"KeyA","down":false}"#,
            &current,
            &send,
            &release,
        )
        .unwrap();
        dispatch_input_message(
            &mut cursor,
            size,
            r#"{"v":1,"type":"mouse-button","button":0,"down":false}"#,
            &current,
            &send,
            &release,
        )
        .unwrap();
        deliver_input_event(Key::Release, None, &current, &send, &release).unwrap();
        assert_eq!(releases.load(Ordering::Acquire), 4);

        // Rejected release event when session is no longer current both reconciles and returns Err.
        accept.store(false, Ordering::Release);
        live.store(false, Ordering::Release);
        assert!(deliver_input_event(Key::Release, None, &current, &send, &release).is_err());
        assert_eq!(releases.load(Ordering::Acquire), 5);
    }

    #[test]
    fn safe_transfer_id_filters_invalid_and_control_values() {
        assert_eq!(safe_transfer_id(&json!("tx-123")), json!("tx-123"));
        assert_eq!(safe_transfer_id(&json!("utf8-über")), json!("utf8-über"));
        assert_eq!(
            safe_transfer_id(&json!("a".repeat(128))),
            json!("a".repeat(128))
        );
        assert_eq!(safe_transfer_id(&json!("")), Value::Null);
        assert_eq!(safe_transfer_id(&json!("a".repeat(129))), Value::Null);
        assert_eq!(safe_transfer_id(&json!("bad\nid")), Value::Null);
        assert_eq!(safe_transfer_id(&json!(42)), Value::Null);
        assert_eq!(safe_transfer_id(&json!({"nested": true})), Value::Null);
    }

    #[test]
    fn video_frame_selector_withholds_dependent_frames_after_dropping_non_idr_until_idr() {
        let size = (1920, 1080);
        let mk = |idr: bool, tag: u8| ((1u64, idr, Arc::<[u8]>::from([tag])), 1u64, size);
        let mut selector = VideoFrameSelector::default();

        // Normal single non-IDR passes through.
        let (first, req_key) = selector.select([mk(false, 1)]);
        assert!(!req_key);
        assert_eq!(first.unwrap().frame.2.as_ref(), &[1]);
        assert!(!selector.awaiting_idr);

        // Backlog of two non-IDRs drops the queued non-IDR, withholds the dependent
        // frame, requests a keyframe, and latches `awaiting_idr = true`.
        let (dropped, req_key) = selector.select([mk(false, 2), mk(false, 3)]);
        assert!(dropped.is_none());
        assert!(req_key);
        assert!(selector.awaiting_idr);

        // Subsequent non-IDR on the next tick is withheld while awaiting IDR.
        let (withheld, req_key) = selector.select([mk(false, 4)]);
        assert!(withheld.is_none());
        assert!(req_key);
        assert!(selector.awaiting_idr);

        // Arriving IDR clears `awaiting_idr` and is transmitted cleanly.
        let (idr, req_key) = selector.select([mk(true, 5)]);
        assert!(!req_key);
        assert!(!selector.awaiting_idr);
        let SelectedVideo {
            frame: (stamp, is_idr, bytes),
            size: out_size,
        } = idr.expect("IDR must be transmitted");
        assert_eq!(stamp, 1);
        assert!(is_idr);
        assert_eq!(bytes.as_ref(), &[5]);
        assert_eq!(out_size, size);

        // Following non-IDR resumes normal transmission after the IDR.
        let (next_p, req_key) = selector.select([mk(false, 6)]);
        assert!(!req_key);
        assert_eq!(next_p.unwrap().frame.2.as_ref(), &[6]);
    }

    #[test]
    fn video_frame_selector_latches_awaiting_idr_on_revision_mismatch_drop() {
        let size = (1920, 1080);
        let mk = |frame_rev: u64, surface_rev: u64, idr: bool, tag: u8| {
            (
                (frame_rev, idr, Arc::<[u8]>::from([tag])),
                surface_rev,
                size,
            )
        };
        let mut selector = VideoFrameSelector::default();

        // Warm up with a matching non-IDR so awaiting_idr starts false.
        let (first, req_key) = selector.select([mk(1, 1, false, 1)]);
        assert!(!req_key);
        assert_eq!(first.unwrap().frame.2.as_ref(), &[1]);
        assert!(!selector.awaiting_idr);

        // A revision-mismatch drop in the same batch must latch awaiting_idr = true
        // so a subsequent matching-revision non-IDR in the same batch is withheld.
        let (dropped, req_key) = selector.select([mk(1, 2, false, 2), mk(2, 2, false, 3)]);
        assert!(dropped.is_none());
        assert!(req_key);
        assert!(selector.awaiting_idr);

        // Subsequent matching-revision non-IDR in the next batch stays withheld.
        let (still_withheld, req_key) = selector.select([mk(2, 2, false, 4)]);
        assert!(still_withheld.is_none());
        assert!(req_key);
        assert!(selector.awaiting_idr);

        // Stale-revision IDR is also dropped and keeps awaiting_idr latched.
        let (stale_idr, req_key) = selector.select([mk(1, 2, true, 5)]);
        assert!(stale_idr.is_none());
        assert!(req_key);
        assert!(selector.awaiting_idr);

        // Matching-revision IDR clears awaiting_idr and is transmitted.
        let (matching_idr, req_key) = selector.select([mk(2, 2, true, 6)]);
        assert!(!req_key);
        assert!(!selector.awaiting_idr);
        let SelectedVideo {
            frame: (stamp, is_idr, bytes),
            ..
        } = matching_idr.expect("matching-revision IDR must be transmitted");
        assert_eq!(stamp, 2);
        assert!(is_idr);
        assert_eq!(bytes.as_ref(), &[6]);

        // Following matching-revision non-IDR resumes normal transmission.
        let (resumed, req_key) = selector.select([mk(2, 2, false, 7)]);
        assert!(!req_key);
        assert_eq!(resumed.unwrap().frame.2.as_ref(), &[7]);
    }
}
