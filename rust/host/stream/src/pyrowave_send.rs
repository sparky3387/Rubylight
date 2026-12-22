//! Separate packetization and paced sending, retaining the newest intra frame.
pub(crate) mod transport;
use crate::state::{Session, Shared};
use anyhow::{Result, bail};
use butterpollo_config::config::Config;
use butterpollo_media_policy::{
    packet::{PacketSlab, PyrowaveFec, SlabPool, VideoPacketizer},
    performance::{Claim, Claims},
    pyrowave::DetailFec,
};
use butterpollo_session::session::Warnings;
use butterpollo_win_graphics::{encoder::Encoded, timing::Signal};
use butterpollo_win_io::net::ReplySocket;
use std::{
    collections::VecDeque,
    net::SocketAddr,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
/// How long the packetizer and sender sleep with no frame before they look at
/// the session's and the host's stop, which wake neither. A frame, the
/// sender's drop and either thread's exit notify them, so this bounds only
/// how long an idle thread outlives a stop no drop follows.
const IDLE_WAIT: Duration = Duration::from_millis(250);
fn micros(duration: Duration) -> u64 {
    duration.as_micros().min(u128::from(u64::MAX)) as u64
}

struct Frame {
    encoded: Encoded,
    peer: SocketAddr,
    claimed: Instant,
    processing_started: Instant,
    latency: Duration,
    /// The encoder's frame came back from its poll.
    polled: Instant,
    /// A new picture's claim, for the stage timings.
    claim: Option<Claim>,
}
/// One filled PyroWave FEC block from the packetizer's contiguous [`SlabPool`]:
/// all datagrams sit back-to-back with uniform stride for zero-copy single-`WSABUF` GSO.
#[derive(Debug, PartialEq, Eq)]
struct SentBlock {
    slab: PacketSlab,
}
impl SentBlock {
    #[cfg(test)]
    fn from_packets(packets: Vec<Vec<u8>>) -> Self {
        let mut slab = PacketSlab::new();
        if let Some(first) = packets.first() {
            let stride = first.len();
            slab.prepare(packets.len(), stride);
            let dst = slab.as_bytes_mut();
            for (i, p) in packets.iter().enumerate() {
                dst[i * stride..(i + 1) * stride].copy_from_slice(p);
            }
        }
        Self { slab }
    }
}
struct Prepared {
    blocks: Vec<SentBlock>,
    peer: SocketAddr,
    packet_size: usize,
    claimed: Instant,
    processing: u64,
    latency: u64,
    age: u64,
    wire_frame: u32,
    demand: u64,
    kbps: u32,
    /// For the stage timings and the timing record: a new picture's claim, the poll that
    /// returned its frame, packetization's start and end, and the RTP timestamp.
    claim: Option<Claim>,
    polled: Instant,
    packetized: Instant,
    prepared: Instant,
    timestamp: u32,
    /// Handed over as its blocks were built: `blocks` holds block 0 and the
    /// rest follow in [`Ready::blocks`], and `prepared` is when block 0 was
    /// ready. A whole frame holds all of its blocks.
    streamed: bool,
}
/// The frame for the paced sender, and the blocks of a frame handed over as
/// they are built.
#[derive(Default)]
struct Ready {
    frame: Option<Prepared>,
    /// Blocks after the first of the streamed frame, in order.
    blocks: VecDeque<SentBlock>,
    /// The packetizer still builds blocks of the streamed frame.
    open: bool,
    /// The paced sender has a frame in hand.
    sending: bool,
    /// A block of the frame in hand failed: the sender sends no more of it
    /// and does not count it as sent.
    abandoned: bool,
    /// Set by `wake_transport` when keep-awake toggles mid-stream.
    wake_idle: bool,
}
impl Ready {
    /// Nothing is queued or sending: a frame's first block would leave at once.
    fn idle(&self) -> bool {
        self.frame.is_none() && !self.sending && !self.open && self.blocks.is_empty()
    }
    /// Queue a whole frame, in place of any the sender has not taken: the
    /// newest intra frame wins. A streamed frame not taken yet is replaced
    /// with its later blocks. Returns whether a frame was replaced.
    fn replace(&mut self, frame: Prepared, pool: &SlabPool) -> bool {
        let Some(old) = self.frame.replace(frame) else {
            return false;
        };
        if old.streamed {
            for block in self.blocks.drain(..) {
                pool.give(block.slab);
            }
        }
        for block in old.blocks {
            pool.give(block.slab);
        }
        true
    }
}
#[derive(Default)]
struct DroppedFrames {
    unreported: u64,
    reported: Option<Instant>,
}
impl DroppedFrames {
    fn prepared<T>(
        &mut self,
        result: Result<T>,
        bytes: usize,
        now: Instant,
        warnings: &Warnings,
    ) -> Option<T> {
        match result {
            Ok(packets) => Some(packets),
            Err(error) => {
                warnings.event("pyrowave_frame", "PyroWave frame dropped; the client may hold the previous picture. Lower bitrate or resolution to stay within Moonlight's packet limit, or use HEVC/AV1.", butterpollo_session::session::EVENT_PERIOD);
                self.unreported += 1;
                if self
                    .reported
                    .is_none_or(|at| now.duration_since(at) >= Duration::from_secs(5))
                {
                    tracing::warn!(error = %format!("{error:#}"), bytes, dropped = self.unreported, "PyroWave frame dropped");
                    self.unreported = 0;
                    self.reported = Some(now);
                }
                None
            }
        }
    }
}
/// Wire rate to send a frame of `packets` within one frame period.
/// `wire_overhead` is the peer's tunnel-aware overhead
/// ([`crate::video_send::peer_wire_overhead`]), sealing included.
fn demand_bps(
    packets: usize,
    packet_size: usize,
    encrypted: bool,
    wire_overhead: usize,
    fps_millihz: u32,
) -> u64 {
    let packet_bytes = packet_size + 16 + if encrypted { 32 } else { 0 };
    let wire_bytes = packets * (packet_bytes + wire_overhead);
    (wire_bytes as u64).saturating_mul(u64::from(fps_millihz)) / 1000 * 8
}
/// Calibration and live traffic share the same one-millisecond wire batches.
fn batch_limit(bps: u64, packet: usize, wire_overhead: usize) -> usize {
    butterpollo_media_policy::network_pacing::pyrowave_batch_limit_with_overhead(
        bps,
        packet,
        wire_overhead,
    )
}
struct Slot {
    pending: Mutex<Option<Frame>>,
    changed: Condvar,
    ready: Mutex<Ready>,
    ready_changed: Condvar,
    ready_signal: Signal,
    /// Sent slabs, for the packetizer to fill again without per-packet allocation.
    pool: SlabPool,
    error: Mutex<Option<String>>,
    stop: AtomicBool,
    stop_signal: Signal,
    idle_wait: Duration,
}
impl Slot {
    /// Hand an idle sender each block of a frame as it is built; `first`
    /// makes the frame from block 0. A failed block (`None`) abandons the
    /// frame, whose index stays used as for a frame that is never sent: one
    /// the sender has not taken is dropped, one in hand is flagged so the
    /// sender stops there. Returns whether the whole frame was handed over.
    fn hand_over(
        &self,
        blocks: impl Iterator<Item = Option<SentBlock>>,
        first: impl FnOnce(SentBlock) -> Prepared,
    ) -> bool {
        let mut first = Some(first);
        let mut complete = true;
        for block in blocks {
            let mut ready = self.ready.lock().unwrap();
            match block {
                None => {
                    ready.open = false;
                    for block in ready.blocks.drain(..) {
                        self.pool.give(block.slab);
                    }
                    // The packetizer only streams to an idle sender: a streamed
                    // frame still queued is this one.
                    match ready.frame.take_if(|frame| frame.streamed) {
                        Some(frame) => {
                            for block in frame.blocks {
                                self.pool.give(block.slab);
                            }
                        }
                        None => ready.abandoned = ready.sending,
                    }
                    complete = false;
                }
                // The frame's details travel with block 0.
                Some(block) => match first.take() {
                    Some(first) => {
                        ready.open = true;
                        ready.frame = Some(first(block));
                    }
                    None => ready.blocks.push_back(block),
                },
            }
            drop(ready);
            let _ = self.ready_signal.set();
            self.ready_changed.notify_one();
            if !complete {
                return false;
            }
        }
        self.ready.lock().unwrap().open = false;
        let _ = self.ready_signal.set();
        self.ready_changed.notify_one();
        true
    }

    fn wake_transport(&self) {
        let mut ready = self
            .ready
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ready.wake_idle = true;
        let _ = self.ready_signal.set();
        self.ready_changed.notify_one();
    }
}
pub struct Sender {
    slot: Arc<Slot>,
    worker: Option<thread::JoinHandle<()>>,
    transport: Option<thread::JoinHandle<()>>,
    session: Arc<Session>,
}
impl Sender {
    pub fn new(
        socket: Arc<ReplySocket>,
        session: Arc<Session>,
        config: Config,
        host: Shared,
        start: Instant,
        stamper: Option<butterpollo_win_graphics::present_timing::Stamper>,
    ) -> Result<Self> {
        Self::new_with_idle_wait(socket, session, config, host, start, stamper, IDLE_WAIT)
    }

    fn new_with_idle_wait(
        socket: Arc<ReplySocket>,
        session: Arc<Session>,
        config: Config,
        host: Shared,
        start: Instant,
        stamper: Option<butterpollo_win_graphics::present_timing::Stamper>,
        idle_wait: Duration,
    ) -> Result<Self> {
        let mut sender = Self::packetizer_with_idle_wait(
            session.clone(),
            config.clone(),
            host.clone(),
            start,
            stamper,
            idle_wait,
        )?;
        let shared = sender.slot.clone();
        let weak_slot = Arc::downgrade(&shared);
        session.set_keepawake_wake(Some(Arc::new(move || {
            if let Some(slot) = weak_slot.upgrade() {
                slot.wake_transport();
            }
        })));
        let clear_session = session.clone();
        sender.transport = Some(thread::Builder::new().name("pyrowave-send".into()).spawn(
            move || {
                struct ClearWake(Arc<Session>);
                impl Drop for ClearWake {
                    fn drop(&mut self) {
                        self.0.set_keepawake_wake(None);
                    }
                }
                let _clear_wake = ClearWake(clear_session);
                let result = transport::run(&shared, socket, session, config, host, start);
                if let Err(error) = result {
                    *shared.error.lock().unwrap() = Some(format!("{error:#}"));
                }
                shared.stop.store(true, Ordering::Release);
                let _ = shared.stop_signal.set();
                let _ = shared.ready_signal.set();
                {
                    let _pending = shared.pending.lock().unwrap();
                    shared.changed.notify_all();
                }
            },
        )?);
        Ok(sender)
    }

    #[cfg(test)]
    fn packetizer(
        session: Arc<Session>,
        config: Config,
        host: Shared,
        start: Instant,
        stamper: Option<butterpollo_win_graphics::present_timing::Stamper>,
    ) -> Result<Self> {
        Self::packetizer_with_idle_wait(session, config, host, start, stamper, IDLE_WAIT)
    }

    fn packetizer_with_idle_wait(
        session: Arc<Session>,
        config: Config,
        host: Shared,
        start: Instant,
        stamper: Option<butterpollo_win_graphics::present_timing::Stamper>,
        idle_wait: Duration,
    ) -> Result<Self> {
        let slot = Arc::new(Slot {
            pending: Mutex::new(None),
            changed: Condvar::new(),
            ready: Mutex::new(Ready::default()),
            ready_changed: Condvar::new(),
            ready_signal: Signal::new()?,
            pool: SlabPool::default(),
            error: Mutex::new(None),
            stop: AtomicBool::new(false),
            stop_signal: Signal::new()?,
            idle_wait,
        });
        let shared = slot.clone();
        let current = session.clone();
        let worker = thread::Builder::new().name("pyrowave-packetize".into()).spawn(move || {
            // `pyrowave-packetize` never spin-waits (blocks on a Condvar when idle),
            // so MMCSS Games+HIGH (priority 18) keeps multi-Gbps FEC+AEAD responsive
            // under 99% CPU game load without starving DWM.
            let _priority = butterpollo_win_graphics::capture::Priority::input();
            let mut packetizer = VideoPacketizer {
                sequence: 0, iv_counter: 0, frame: 1,
                // A tunnelled peer rides a punched path with no PMTU
                // discovery: cap so the outer packet fits (see
                // `video_send::mtu::tunnel_capped_packet_size`).
                packet_size: crate::video_send::tunnel_capped_packet_size(
                    current.config.packet_size,
                    current.config.encryption & 2 != 0,
                    current.launch.peer,
                ), fec_percent: 0,
                min_fec: current.config.min_fec,
                key: (current.config.encryption & 2 != 0).then_some(current.launch.key),
            };
            let mut controller = DetailFec::new(current.config.fps_millihz());
            let mut stamper = stamper;
            let mut last_stamp = start;
            let mut fec_reported: Option<Instant> = None;
            let requested_fec = config.pyrowave_fec_percentage();
            let early_blocks = config.boolean("video_send_early_blocks", true);
            if requested_fec != requested_fec.clamp(0, 255) {
                current.launch.warnings.set("pyrowave_fec_config", format!("PyroWave critical FEC {requested_fec}% is outside 0-255; using {}%. Correct the critical FEC setting.", requested_fec.clamp(0, 255)));
            }
            let mut dropped = DroppedFrames::default();
            'frames: while !shared.stop.load(Ordering::Acquire) && !current.stopping() && !host.stop.load(Ordering::Acquire) {
                let frame = {
                    let mut pending = shared.pending.lock().unwrap();
                    if pending.is_none()
                        && !shared.stop.load(Ordering::Acquire)
                        && !current.stopping()
                        && !host.stop.load(Ordering::Acquire)
                    {
                        pending = shared
                            .changed
                            .wait_timeout(pending, shared.idle_wait)
                            .unwrap()
                            .0;
                    }
                    if shared.stop.load(Ordering::Acquire)
                        || current.stopping()
                        || host.stop.load(Ordering::Acquire)
                    {
                        break 'frames;
                    }
                    pending.take()
                };
                let Some(Frame { encoded: frame, peer, claimed, processing_started, latency, polled, claim }) = frame else { continue };
                let captured = frame.presentation.unwrap_or(claimed);
                let stamp = stamper.as_mut().map_or(captured, |stamper| stamper.stamp(captured, &current.output.read().unwrap()))
                    .max(last_stamp + Duration::from_nanos(11_112));
                last_stamp = stamp;
                let timestamp = (stamp.saturating_duration_since(start).as_secs_f64() * 90000.) as u64 as u32;
                let critical_percentage = current.fec_percent().min(requested_fec.clamp(0, 255) as usize);
                let bitrate = current.bitrate.load(Ordering::Relaxed);
                let kbps = if current.config.configured_bitrate_kbps > 0 {
                    (u64::from(current.config.configured_bitrate_kbps) * u64::from(bitrate)
                        / u64::from(current.config.bitrate_kbps.max(1)))
                    .min(u64::from(
                        butterpollo_media_policy::rtsp::PYROWAVE_MAX_BITRATE_KBPS,
                    )) as u32
                } else { bitrate };
                let now = Instant::now();
                // The framing pass kept the frame's records for the observer.
                let records = frame
                    .framing
                    .as_ref()
                    .and_then(|framing| framing.codec_records());
                let Some((detail_percentage, wire_budget)) = (if current.config.pyrowave_records && critical_percentage > 0 {
                    // The codec's own records: framing only orders and pads them.
                    dropped.prepared(controller.observe(&frame.bytes, records, now, kbps), frame.wire_len(), now, &current.launch.warnings)
                } else { Some((0, 0)) }) else { continue };
                let wire_frame = packetizer.frame;
                // Frame Warp tags the frame by the number the client decodes it as.
                current.frame_warp.tag(wire_frame, claim.as_ref().map(|claim| claim.presented));
                // Same boundary as the conventional packetizer. Neither the
                // prepared frame's queue nor packet pacing can change it.
                let packetized = Instant::now();
                let processing = micros(packetized.saturating_duration_since(processing_started));
                let capture_start_us = current.config.capture_timing.then(|| {
                    butterpollo_media_policy::clock_sync::capture_timestamp_us(
                        Some(start),
                        captured,
                    )
                });
                let options = current
                    .frame_options(frame.ltr_marked, packetized)
                    .with_capture_start(capture_start_us);
                let wire_len = frame.wire_len();
                if current.config.fec_gf16 {
                    let gf16_pct = butterpollo_media_policy::pyrowave::gf16_whole_frame_fec_percentage(
                        critical_percentage,
                    )
                    .max(detail_percentage.min(critical_percentage));
                    let fec = butterpollo_media_policy::fec_gf16::Gf16Fec {
                        percentage: gf16_pct.min(100),
                        minimum: current.config.min_fec,
                    };
                    let packet_size = packetizer.packet_size;
                    let prepared = match frame.payload() {
                        Ok(payload) => packetizer.gf16_blocks_slab_pooled_with_options(
                            payload,
                            true,
                            false,
                            timestamp,
                            processing,
                            fec,
                            Some(&shared.pool),
                            options,
                        ),
                        Err(error) => Err(error),
                    };
                    let Some((packets, blocks)) = dropped.prepared(prepared, wire_len, now, &current.launch.warnings) else { continue };
                    let blocks = blocks.map(|item| item.map(|slab| SentBlock { slab }));
                    let demand = demand_bps(packets, packet_size, current.config.encryption & 2 != 0, crate::video_send::peer_wire_overhead(crate::video_send::peer_is_ipv6(peer.ip()), peer), current.config.fps_millihz());
                    let details = |blocks, streamed| Prepared { blocks, peer, packet_size, claimed, processing, latency: micros(latency),
                        age: micros(claimed.saturating_duration_since(captured)), wire_frame, demand, kbps,
                        claim, polled, packetized, prepared: Instant::now(), timestamp, streamed };
                    if early_blocks && shared.ready.lock().unwrap().idle() {
                        let blocks = blocks.map(|block| dropped.prepared(block, wire_len, Instant::now(), &current.launch.warnings));
                        shared.hand_over(blocks, |block| details(vec![block], true));
                        continue;
                    }
                    let mut ready: Vec<SentBlock> = Vec::new();
                    for block in blocks {
                        let Some(block) = dropped.prepared(block, wire_len, Instant::now(), &current.launch.warnings) else {
                            for block in ready { shared.pool.give(block.slab); }
                            continue 'frames;
                        };
                        ready.push(block);
                    }
                    if shared.ready.lock().unwrap().replace(details(ready, false), &shared.pool) {
                        current.stats.frames_replaced.fetch_add(1, Ordering::Relaxed);
                    }
                    let _ = shared.ready_signal.set();
                    shared.ready_changed.notify_one();
                    continue;
                }
                // The framed picture is copied from the codec's output straight into contiguous slabs.
                let packet_size = packetizer.packet_size;
                let prepared = match frame.payload() {
                    Ok(payload) => packetizer.pyrowave_blocks_slab_pooled_with_options(payload, timestamp, processing, PyrowaveFec {
                        records: current.config.pyrowave_records, critical_percentage, detail_percentage,
                        wire_budget, ipv6: crate::video_send::peer_is_ipv6(peer.ip()),
                    }, Some(&shared.pool), options),
                    Err(error) => Err(error),
                };
                let Some((packets, limited, blocks)) = dropped.prepared(prepared, wire_len, now, &current.launch.warnings) else { continue };
                let blocks = blocks.map(|item| item.map(|slab| SentBlock { slab }));
                if limited && fec_reported.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
                    fec_reported = Some(Instant::now());
                    current.launch.warnings.event("pyrowave_fec_frame", "PyroWave error correction was reduced or omitted because the frame and its parity cannot fit the supported wire blocks. Recovery protection is reduced; lower bitrate/resolution or use HEVC/AV1 on a lossy link.", butterpollo_session::session::EVENT_PERIOD);
                }
                let demand = demand_bps(packets, packet_size, current.config.encryption & 2 != 0, crate::video_send::peer_wire_overhead(crate::video_send::peer_is_ipv6(peer.ip()), peer), current.config.fps_millihz());
                let details = |blocks, streamed| Prepared { blocks, peer, packet_size, claimed, processing, latency: micros(latency),
                    age: micros(claimed.saturating_duration_since(captured)), wire_frame, demand, kbps,
                    claim, polled, packetized, prepared: Instant::now(), timestamp, streamed };
                // An idle sender takes each block as it is built (6772d4019: the first of a
                // 4K frame leaves after 0.2 ms instead of 1.8). A busy one gets the whole frame,
                // which a newer one can still replace.
                if early_blocks && shared.ready.lock().unwrap().idle() {
                    let blocks = blocks.map(|block| dropped.prepared(block, wire_len, Instant::now(), &current.launch.warnings));
                    shared.hand_over(blocks, |block| details(vec![block], true));
                    continue;
                }
                let mut ready: Vec<SentBlock> = Vec::new();
                for block in blocks {
                    let Some(block) = dropped.prepared(block, wire_len, Instant::now(), &current.launch.warnings) else {
                        for block in ready { shared.pool.give(block.slab); }
                        continue 'frames
                    };
                    ready.push(block);
                }
                if shared.ready.lock().unwrap().replace(details(ready, false), &shared.pool) {
                    current.stats.frames_replaced.fetch_add(1, Ordering::Relaxed);
                }
                let _ = shared.ready_signal.set();
                shared.ready_changed.notify_one();
            }
            shared.stop.store(true, Ordering::Release);
            let _ = shared.stop_signal.set();
            let _ = shared.ready_signal.set();
            {
                let _pending = shared.pending.lock().unwrap();
                shared.changed.notify_all();
            }
            {
                let _ready = shared.ready.lock().unwrap();
                shared.ready_changed.notify_all();
            }
        })?;
        Ok(Self {
            slot,
            worker: Some(worker),
            transport: None,
            session,
        })
    }

    pub fn submit(
        &self,
        frames: Vec<Encoded>,
        peer: SocketAddr,
        latency: Duration,
        processing_started: Instant,
        claims: &mut Claims,
    ) -> Result<()> {
        if let Some(error) = self.slot.error.lock().unwrap().as_ref() {
            bail!("video sender stopped: {error}");
        }
        if frames.is_empty() {
            return Ok(());
        }
        let polled = Instant::now();
        let mut pending = self.slot.pending.lock().unwrap();
        for frame in frames {
            let latency = frame.latency.unwrap_or(latency);
            let claimed = polled.checked_sub(latency).unwrap_or(polled);
            let claim = claims.take(frame.presentation, frame.ready_at);
            if pending
                .replace(Frame {
                    encoded: frame,
                    peer,
                    claimed,
                    latency,
                    // A frame the encoder finished after a later call (two
                    // frames in flight) was claimed before that call's start.
                    processing_started: processing_started.min(claimed),
                    polled,
                    claim,
                })
                .is_some()
            {
                self.session
                    .stats
                    .frames_replaced
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        self.slot.changed.notify_one();
        Ok(())
    }
}
impl Drop for Sender {
    fn drop(&mut self) {
        self.slot.stop.store(true, Ordering::Release);
        let _ = self.slot.stop_signal.set();
        {
            let _pending = self.slot.pending.lock().unwrap();
            self.slot.changed.notify_all();
        }
        {
            let _ready = self.slot.ready.lock().unwrap();
            self.slot.ready_changed.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some(worker) = self.transport.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests;
