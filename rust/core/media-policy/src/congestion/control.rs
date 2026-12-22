//! Send ledger, client arrival clock unwrapping, report continuity, and session control.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::{
    Change, Congestion, Feedback, MAX_ENTRIES, MAX_GAP_REPORTS, PacketResult, STALE_US,
    TransportFeedback,
};

/// The host's record of each video packet it sent, by packet id: one store per packet, no
/// lock, written by the sender and read by the control thread. Off until [`Self::enable`],
/// and then 64 Ki slots (512 KiB) per stream.
pub struct SendLedger {
    started: Instant,
    live: AtomicBool,
    encrypted: AtomicBool,
    /// First usable send timestamp on the current path, zero until a roam.
    path_start_us: AtomicU64,
    /// Per id: `(sent µs since started + 1, wrapping) << 32 | wire bytes`; 0 for none.
    slots: OnceLock<Box<[AtomicU64]>>,
}

impl SendLedger {
    pub fn new(started: Instant) -> Self {
        Self {
            started,
            live: AtomicBool::new(false),
            encrypted: AtomicBool::new(false),
            path_start_us: AtomicU64::new(0),
            slots: OnceLock::new(),
        }
    }

    /// Starts recording; `encrypted` says where the packet id is (see
    /// [`rubylight_protocol::transport_feedback::packet_id`]).
    pub fn enable(&self, encrypted: bool) {
        self.slots
            .get_or_init(|| (0..=u16::MAX).map(|_| AtomicU64::new(0)).collect());
        self.encrypted.store(encrypted, Ordering::Relaxed);
        self.live.store(true, Ordering::Release);
    }

    /// Invalidate old packet IDs without turning recording off. The time
    /// fence also rejects a concurrent sender finishing an earlier batch.
    pub fn new_path(&self, now: Instant) {
        self.path_start_us
            .store(self.micros(now).saturating_add(1), Ordering::Release);
        if let Some(slots) = self.slots.get() {
            for slot in slots {
                slot.store(0, Ordering::Relaxed);
            }
        }
    }

    pub fn disable(&self) {
        self.live.store(false, Ordering::Release);
    }

    pub fn live(&self) -> bool {
        self.live.load(Ordering::Relaxed)
    }

    /// µs since the ledger started.
    pub fn micros(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.started).as_micros() as u64
    }

    /// Packets the sender handed to the socket at `at`, each with `overhead` bytes of IP and
    /// UDP framing on top. Call from one thread at a time.
    pub fn record<T: AsRef<[u8]>>(&self, packets: &[T], overhead: usize, at: Instant) {
        if !self.live.load(Ordering::Acquire) {
            return;
        }
        let Some(slots) = self.slots.get() else {
            return;
        };
        let encrypted = self.encrypted.load(Ordering::Relaxed);
        let stamp = (self.micros(at) as u32).wrapping_add(1).max(1);
        for packet in packets {
            let packet = packet.as_ref();
            let Some(id) = rubylight_protocol::transport_feedback::packet_id(packet, encrypted)
            else {
                continue;
            };
            let bytes = (packet.len() + overhead).min(u32::MAX as usize) as u64;
            slots[usize::from(id)].store(u64::from(stamp) << 32 | bytes, Ordering::Relaxed);
        }
    }

    /// Packets from `packets` whose index bit is set in `sent_mask` (up to 64 packets),
    /// handed to the socket at `at`, each with `overhead` bytes of IP and UDP framing on top.
    /// Preserves exact packet indices when interior datagrams were dropped (e.g. `WSAEMSGSIZE`
    /// or lossy test injection). Call from one thread at a time.
    pub fn record_mask<T: AsRef<[u8]>>(
        &self,
        packets: &[T],
        sent_mask: u64,
        overhead: usize,
        at: Instant,
    ) {
        if sent_mask == 0 || !self.live.load(Ordering::Acquire) {
            return;
        }
        let Some(slots) = self.slots.get() else {
            return;
        };
        let encrypted = self.encrypted.load(Ordering::Relaxed);
        let stamp = (self.micros(at) as u32).wrapping_add(1).max(1);
        let mut mask = sent_mask;
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let Some(packet) = packets.get(index) else {
                break;
            };
            let packet = packet.as_ref();
            let Some(id) = rubylight_protocol::transport_feedback::packet_id(packet, encrypted)
            else {
                continue;
            };
            let bytes = (packet.len() + overhead).min(u32::MAX as usize) as u64;
            slots[usize::from(id)].store(u64::from(stamp) << 32 | bytes, Ordering::Relaxed);
        }
    }

    /// [`Self::record_mask`] over a contiguous packet slab of `count` equal-sized (`stride`)
    /// datagrams, avoiding `&[Vec<u8>]` indirection on the zero-copy GSO fast path.
    pub fn record_slab_mask(
        &self,
        slab: &[u8],
        stride: usize,
        count: usize,
        sent_mask: u64,
        overhead: usize,
        at: Instant,
    ) {
        if sent_mask == 0 || stride == 0 || !self.live.load(Ordering::Acquire) {
            return;
        }
        let Some(slots) = self.slots.get() else {
            return;
        };
        let encrypted = self.encrypted.load(Ordering::Relaxed);
        let stamp = (self.micros(at) as u32).wrapping_add(1).max(1);
        let bytes = (stride + overhead).min(u32::MAX as usize) as u64;
        let mut mask = sent_mask;
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if index >= count {
                break;
            }
            let start = index * stride;
            let Some(packet) = slab.get(start..start + stride) else {
                break;
            };
            let Some(id) = rubylight_protocol::transport_feedback::packet_id(packet, encrypted)
            else {
                continue;
            };
            slots[usize::from(id)].store(u64::from(stamp) << 32 | bytes, Ordering::Relaxed);
        }
    }

    /// The send time (µs since started) and wire bytes of packet `id`, read at `now_us`; `None`
    /// when none was recorded or the record is older than [`STALE_US`] (an id from a wrap ago).
    pub fn lookup(&self, id: u16, now_us: u64) -> Option<(u64, u32)> {
        let word = self.slots.get()?[usize::from(id)].load(Ordering::Relaxed);
        if word == 0 {
            return None;
        }
        let stamp = (word >> 32) as u32;
        let now_stamp = (now_us as u32).wrapping_add(1);
        let delta = stamp.wrapping_sub(now_stamp);
        // A send thread can stamp `at` slightly after the feedback thread read `now`.
        let age = if delta <= 50_000 {
            0
        } else {
            now_stamp.wrapping_sub(stamp)
        };
        if u64::from(age) > STALE_US {
            return None;
        }
        let sent_us = now_us.saturating_sub(u64::from(age));
        (sent_us >= self.path_start_us.load(Ordering::Acquire)).then_some((sent_us, word as u32))
    }
}

/// The client's arrival clock, unwrapped from the reports' 32-bit base.
#[derive(Clone, Copy, Debug, Default)]
pub struct ClientClock {
    last: Option<(u32, u64)>,
}

impl ClientClock {
    /// The report's base arrival as a 64-bit µs count, continuing the previous ones.
    pub fn unwrap(&mut self, base: u32) -> u64 {
        let value = match self.last {
            None => u64::from(base),
            Some((raw, value)) => {
                let delta = base.wrapping_sub(raw) as i32;
                value.saturating_add_signed(i64::from(delta))
            }
        };
        self.last = Some((base, value));
        value
    }
}

/// The expected next id after a report, for counting a skip as loss.
#[derive(Clone, Copy, Debug, Default)]
pub struct Continuity {
    next: Option<u16>,
}

impl Continuity {
    /// Packets skipped before `report` that count as lost: none for a continuous report or a
    /// long jump (a stall or renumbering).
    pub fn skipped(&mut self, report: &TransportFeedback) -> u32 {
        let skipped = match self.next {
            Some(next)
                if report.flags & rubylight_protocol::transport_feedback::FLAG_SKIPPED != 0 =>
            {
                let gap = u32::from(report.base.wrapping_sub(next));
                let stride = u32::from(report.stride.max(1));
                let limit = (MAX_GAP_REPORTS * MAX_ENTRIES) as u32 * stride;
                if gap < limit { gap } else { 0 }
            }
            _ => 0,
        };
        self.next = Some(report.next_id());
        skipped
    }
}

/// Encoder kbps the controller never goes below on H.264, HEVC and AV1; PyroWave stops at its
/// test-scene detail level, as the link-rate controller does.
pub const FLOOR_KBPS: u32 = 2_000;

/// The controller with the session's bookkeeping around it, behind one mutex: the joins of a
/// report with the [`SendLedger`], the conversion between wire and encoder rates, and the
/// combination with the link-rate controller's limit.
///
/// While it is on, the session writes the encoder bitrate only through [`Control::combine`]:
/// the lower of the two controllers' limits, and the bitrate from before either when both let
/// go. In shadow mode (`BUTTERPOLLO_CONGESTION_SHADOW=1`, for the A/B) it measures and logs
/// everything, but its own limit and pace are never applied. Until the client's first valid
/// report arrives it is armed only: [`Self::tick`] applies nothing, so offering it costs a
/// client that never reports (stock Moonlight) nothing.
#[derive(Default)]
pub struct Control {
    cc: Option<Congestion>,
    shadow: bool,
    clock: ClientClock,
    continuity: Continuity,
    last_path_start_us: u64,
    last_seq: Option<u32>,
    buffer: Vec<PacketResult>,
    budget: Option<crate::adaptive_bitrate::WireBudget>,
    pub(super) ceiling_kbps: u32,
    pub(super) floor_kbps: u32,
    /// What the link-rate controller wants, encoder kbps; `None` for no limit.
    pub link_wanted: Option<u32>,
    /// What this controller wants, encoder kbps.
    pub(super) wanted: Option<u32>,
    /// The bitrate from before either limit.
    restore: Option<u32>,
    /// The limited bitrate (kbps) last emitted to `LinkNotices`, for AIMD ramp-up steps.
    last_noticed_kbps: Option<u32>,
    /// The client set the bitrate: off for the rest of the stream, also when it is rebuilt.
    taken: bool,
    /// A valid 0x5547 report has arrived. Until then the controller is only
    /// armed: it offers the feedback id and accepts reports, but [`Self::tick`]
    /// applies no limit and no pace, so a client that never sends feedback
    /// (stock Moonlight) streams exactly as if no controller were there.
    feedback_seen: bool,
}

impl Control {
    /// A controller for `stream`; `maximum_kbps` is the user's `max_bitrate` (0: none). Off when
    /// `enabled` is false.
    pub fn new(
        stream: &crate::rtsp::Negotiated,
        enabled: bool,
        maximum_kbps: u32,
        shadow: bool,
    ) -> Self {
        if !enabled {
            return Self::default();
        }
        let bounds =
            crate::adaptive_bitrate::BitrateBounds::for_stream(stream, maximum_kbps, false);
        let ceiling = bounds.ceiling_kbps.max(1);
        let floor = bounds.floor_kbps.max(1).min(ceiling);
        let budget = crate::adaptive_bitrate::WireBudget::of(stream);
        let period = crate::reconfigure::Mode::of(stream).period();
        let (min, max) = Self::bounds(&budget, floor, ceiling, 20, period);
        let mut cc = Congestion::new(min, max);
        cc.set_frame_period(period);
        Self {
            cc: Some(cc),
            shadow,
            budget: Some(budget),
            ceiling_kbps: ceiling,
            floor_kbps: floor,
            ..Self::default()
        }
    }

    /// Video wire bps of the floor and the ceiling, with the headroom
    /// [`WireBudget::encoder_kbps`](crate::adaptive_bitrate::WireBudget::encoder_kbps) takes
    /// back, so the ceiling converts back to the requested bitrate.
    pub(super) fn bounds(
        budget: &crate::adaptive_bitrate::WireBudget,
        floor: u32,
        ceiling: u32,
        fec: usize,
        period: Duration,
    ) -> (u64, u64) {
        let video = |kbps| {
            budget
                .total_bps(kbps, fec, period)
                .saturating_sub(budget.audio_bps)
        };
        (video(floor), video(ceiling))
    }

    /// Whether the controller runs for this stream (also in shadow mode).
    pub fn active(&self) -> bool {
        self.cc.is_some()
    }

    pub fn shadow(&self) -> bool {
        self.shadow
    }

    /// Whether a valid 0x5547 report has arrived yet: until then the
    /// controller is armed but applies nothing (see `feedback_seen`).
    pub fn feedback_seen(&self) -> bool {
        self.feedback_seen
    }

    /// A controller for the stream after a change of mode or bitrate; a client takeover stays.
    pub fn rebuild(
        &self,
        stream: &crate::rtsp::Negotiated,
        enabled: bool,
        maximum_kbps: u32,
        shadow: bool,
    ) -> Self {
        if self.taken {
            return Self {
                taken: true,
                ..Self::default()
            };
        }
        // The client numbers reports for the entire session, even across a
        // mode change or a roam. Only the path measurements start over.
        Self {
            last_seq: self.last_seq,
            ..Self::new(stream, enabled, maximum_kbps, shadow)
        }
    }

    /// The client set the bitrate itself: it owns it from now on.
    pub fn takeover(&mut self) {
        self.taken = true;
        self.cc = None;
        self.wanted = None;
        self.link_wanted = None;
        self.restore = None;
        self.last_noticed_kbps = None;
        self.feedback_seen = false;
    }

    /// The effective encoder ceiling (kbps) this controller caps at.
    pub fn ceiling_kbps(&self) -> u32 {
        self.ceiling_kbps
    }

    /// Record the limited bitrate (kbps) last reported to `LinkNotices`, or `None` when full.
    pub fn set_noticed_kbps(&mut self, kbps: Option<u32>) {
        self.last_noticed_kbps = kbps;
    }

    /// Whether `applied_kbps` moved significantly enough (>= 5%) from the last noticed limited
    /// bitrate during AIMD recovery to emit an updated `Limited` notice.
    pub fn notice_step_due(&self, applied_kbps: u32) -> bool {
        match self.last_noticed_kbps {
            None => true,
            Some(last) => u64::from(applied_kbps.abs_diff(last)) * 20 >= u64::from(last.max(1)),
        }
    }

    /// The bitrate from before either limit, taken for a rebuilt stream.
    pub fn take_restore(&mut self) -> Option<u32> {
        self.restore.take()
    }

    /// The bitrate from before either limit, while one is in force.
    pub fn limited_from(&self) -> Option<u32> {
        self.restore
    }

    /// One 0x5547 payload at host time `now_us`, joined with `ledger`. Returns whether it was
    /// a valid report.
    pub fn on_report(&mut self, ledger: &SendLedger, now_us: u64, payload: &[u8]) -> bool {
        let Some(report) = TransportFeedback::decode(payload) else {
            return false;
        };
        self.on_report_parsed(ledger, now_us, &report, payload.len())
    }

    /// Whether an already-decoded report would be accepted: the controller is
    /// running and the report's sequence is newer than the last accepted one.
    /// Lets the caller validate before turning the send ledger on, so a
    /// malformed or stale report never starts recording.
    pub fn accepts(&self, report: &TransportFeedback) -> bool {
        self.cc.is_some()
            && !self.last_seq.is_some_and(|prev| {
                report.seq == prev || report.seq.wrapping_sub(prev) >= 0x8000_0000
            })
    }

    /// [`Self::on_report`] for an already-decoded report; `payload_len` is the
    /// encoded report's size, counted as feedback bytes.
    pub fn on_report_parsed(
        &mut self,
        ledger: &SendLedger,
        now_us: u64,
        report: &TransportFeedback,
        payload_len: usize,
    ) -> bool {
        if !self.accepts(report) {
            return false;
        }
        let Some(cc) = self.cc.as_mut() else {
            return false;
        };
        let mut clock = self.clock;
        let base = clock.unwrap(report.base_arrival_us);
        self.buffer.clear();
        let mut unmatched = 0;
        for (id, offset) in report.packets() {
            match ledger.lookup(id, now_us) {
                Some((sent_us, wire_bytes)) => self.buffer.push(PacketResult {
                    sent_us,
                    arrival_us: offset.map(|offset| base.saturating_add(offset)),
                    wire_bytes,
                }),
                None => unmatched += 1,
            }
        }
        // After roaming an unmatched train may be entirely from the
        // previous route. It cannot arm the controller or advance its clock.
        let path_start_us = ledger.path_start_us.load(Ordering::Acquire);
        let roamed = path_start_us != 0;
        if roamed && self.buffer.is_empty() {
            return false;
        }
        if path_start_us != self.last_path_start_us {
            self.last_path_start_us = path_start_us;
            self.continuity = Continuity::default();
        }
        // The first joined report can straddle the handover. Only its
        // matched packets are evidence about this path.
        let mixed = roamed && !self.feedback_seen && unmatched > 0;
        self.last_seq = Some(report.seq);
        self.feedback_seen = true;
        self.clock = clock;
        let skipped = self.continuity.skipped(report);
        cc.on_unmatched(unmatched * u64::from(report.stride));
        cc.on_feedback(
            now_us,
            Feedback {
                packets: &self.buffer,
                stride: report.stride,
                late: if mixed { 0 } else { report.late },
                skipped: if mixed { 0 } else { skipped },
            },
            payload_len,
        );
        true
    }

    /// Runs the rate control. Returns the pace to apply, bps (`None`: the host's own).
    /// Before the client's first valid report it applies nothing at all: no
    /// limit (`wanted` stays `None`, so [`Self::combine`] follows only the
    /// link-rate controller) and no pace, whatever mode armed it.
    pub fn tick(
        &mut self,
        now_us: u64,
        rtt: Duration,
        fec: usize,
        period: Duration,
    ) -> Option<u64> {
        if !self.feedback_seen {
            self.wanted = None;
            return None;
        }
        let (Some(cc), Some(budget)) = (self.cc.as_mut(), self.budget.as_ref()) else {
            return None;
        };
        let (min, max) = Self::bounds(budget, self.floor_kbps, self.ceiling_kbps, fec, period);
        cc.set_bounds(min, max);
        cc.set_frame_period(period);
        let decision = cc.tick(now_us, rtt, fec.min(u32::MAX as usize) as u32);
        let (ceiling, floor) = (self.ceiling_kbps, self.floor_kbps);
        self.wanted = decision.video_bps.map(|bps| {
            budget
                .encoder_kbps(bps + budget.audio_bps, ceiling, fec, period)
                .clamp(floor, ceiling)
        });
        if self.shadow { None } else { decision.pace_bps }
    }

    /// What this controller wants, encoder kbps, applied or (in shadow mode) not.
    pub fn wanted(&self) -> Option<u32> {
        self.wanted
    }

    /// The encoder bitrate to use now that the bitrate in effect is `current`: the lowest of
    /// the bitrate from before any limit and both controllers' limits.
    pub fn combine(&mut self, current: u32) -> u32 {
        let own = if self.shadow { None } else { self.wanted };
        let limit = match (self.link_wanted, own) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match limit {
            Some(kbps) => kbps.min(*self.restore.get_or_insert(current)),
            None => self.restore.take().unwrap_or(current),
        }
    }

    /// The last change worth a log line.
    pub fn take_change(&mut self) -> Option<Change> {
        self.cc.as_mut()?.take_change()
    }

    /// Queueing delay p50/p95 since the last call, for the `stream timings` line.
    pub fn take_window_delay(&mut self) -> (Option<f64>, Option<f64>, u64) {
        self.cc
            .as_mut()
            .map_or((None, None, 0), Congestion::take_window_delay)
    }

    pub fn snapshot(&self, now_us: u64) -> serde_json::Value {
        match &self.cc {
            Some(cc) => {
                let mut value = cc.snapshot(now_us);
                value["shadow"] = self.shadow.into();
                value["feedback_seen"] = self.feedback_seen.into();
                value["wanted_kbps"] = self.wanted.into();
                value["link_wanted_kbps"] = self.link_wanted.into();
                value
            }
            None => serde_json::json!({ "state": "off" }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rubylight_protocol::transport_feedback::FLAG_SKIPPED;

    fn packet(id: u16) -> [u8; 16] {
        let mut buf = [0u8; 16];
        buf[0] = 0x80;
        buf[2..4].copy_from_slice(&id.to_be_bytes());
        buf
    }

    fn report(seq: u32, base: u16, base_arrival_us: u32, skipped: bool) -> TransportFeedback {
        TransportFeedback {
            seq,
            base,
            base_arrival_us,
            stride: 1,
            late: 0,
            flags: if skipped { FLAG_SKIPPED } else { 0 },
            entries: vec![0],
        }
    }

    #[test]
    fn continuity_resets_when_path_start_changes_across_roam() {
        let start = Instant::now();
        let ledger = SendLedger::new(start);
        ledger.enable(false);
        let mut control = Control {
            cc: Some(Congestion::new(2_000_000, 50_000_000)),
            ..Control::default()
        };

        // Report on initial path (id 10).
        let t0 = start + Duration::from_millis(10);
        ledger.record(&[packet(10)], 66, t0);
        let r1 = report(1, 10, 10_000, true);
        assert!(control.on_report_parsed(&ledger, ledger.micros(t0) + 1_000, &r1, 24));
        assert_eq!(control.cc.as_ref().unwrap().counters().lost, 0);

        // Roam #1: ledger advances path_start_us and packet ids jump by 20.
        let t1 = start + Duration::from_millis(50);
        ledger.new_path(t1);
        let t1_send = t1 + Duration::from_millis(10);
        ledger.record(&[packet(30)], 66, t1_send);
        let r2 = report(2, 30, 50_000, true);
        assert!(control.on_report_parsed(&ledger, ledger.micros(t1_send) + 1_000, &r2, 24));
        // Jump across roam must NOT be counted as lost packets.
        assert_eq!(control.cc.as_ref().unwrap().counters().lost, 0);
        assert_eq!(
            control.last_path_start_us,
            ledger.path_start_us.load(Ordering::Acquire)
        );

        // Roam #2 while feedback_seen is already true: continuity still resets.
        let t2 = start + Duration::from_millis(100);
        ledger.new_path(t2);
        let t2_send = t2 + Duration::from_millis(10);
        ledger.record(&[packet(50)], 66, t2_send);
        let r3 = report(3, 50, 100_000, true);
        assert!(control.on_report_parsed(&ledger, ledger.micros(t2_send) + 1_000, &r3, 24));
        assert_eq!(control.cc.as_ref().unwrap().counters().lost, 0);

        // Same path: a genuine skip of 5 packets IS counted as loss.
        let t3_send = t2 + Duration::from_millis(20);
        ledger.record(&[packet(56)], 66, t3_send);
        let r4 = report(4, 56, 110_000, true);
        assert!(control.on_report_parsed(&ledger, ledger.micros(t3_send) + 1_000, &r4, 24));
        assert_eq!(control.cc.as_ref().unwrap().counters().lost, 5);
    }
}
