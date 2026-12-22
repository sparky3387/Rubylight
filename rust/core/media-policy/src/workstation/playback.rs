//! Original capture times and bounded verification fences for a Workstation
//! process loopback. The PCM queue is 48 kHz end to end. A gap between packets
//! is not elapsed sample time.

use crate::audio::ResampleRead;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub use rubylight_wire::work_audio::BLOCK_EXPIRY;

/// A full Workstation playback verification (child session, worker process,
/// audio endpoint pin, clipboard privacy watch and approved application
/// processes) runs on the verifier side at least this often while playback is
/// active. Never run it on the 5 ms playback pull itself.
pub const PLAYBACK_VERIFY_INTERVAL: Duration = Duration::from_millis(100);

/// Maximum age of the last successful full verification that may fence a
/// released batch. This leaves room for one verifier pass plus scheduler
/// jitter while keeping every release bounded to 250 ms without a full check.
/// An invalidation or any failed/stale check rejects the next batch instead of
/// waiting for this bound.
pub const PLAYBACK_FENCE_BOUND: Duration = Duration::from_millis(250);

struct GateInner<T> {
    origin: Instant,
    // Monotonic invalidation/verification generation. `valid_epoch` is the
    // exact generation that completed a full verification; `verified_ms` is
    // its completion time on the `origin` clock. Invalidation increments the
    // epoch first, so an in-flight verifier's publish cannot revive it.
    epoch: Arc<AtomicU64>,
    valid_epoch: AtomicU64,
    verified_ms: AtomicU64,
    state: Mutex<Option<(u64, T)>>,
}

/// A cheap, thread-safe invalidation handle for watcher callbacks. Handing
/// this to endpoint or privacy notification callbacks fences the very next
/// playback batch without waiting for the bounded verifier tick.
#[derive(Clone)]
pub struct PlaybackInvalidator(Arc<AtomicU64>);

impl PlaybackInvalidator {
    pub fn invalidate(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }
}

/// Cheap, cloneable fence between a bounded-period full verifier and the
/// per-batch playback path.
///
/// The verifier must call [`Self::begin_verify`], perform the full pin and
/// route checks, and call [`Self::publish`] only on success. Every revocation,
/// isolation loss, route stop or verification failure must call
/// [`Self::invalidate`] before it releases resources or changes state. A
/// playback batch checks [`Self::is_valid`] (two atomics and a clock read)
/// before reading and again before releasing; it never performs the full
/// verification itself.
pub struct PlaybackGate<T> {
    inner: Arc<GateInner<T>>,
}

impl<T> Clone for PlaybackGate<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> PlaybackGate<T> {
    pub fn new(origin: Instant) -> Self {
        Self {
            inner: Arc::new(GateInner {
                origin,
                epoch: Arc::new(AtomicU64::new(1)),
                valid_epoch: AtomicU64::new(0),
                verified_ms: AtomicU64::new(0),
                state: Mutex::new(None),
            }),
        }
    }

    pub fn invalidator(&self) -> PlaybackInvalidator {
        PlaybackInvalidator(Arc::clone(&self.inner.epoch))
    }

    #[must_use]
    pub fn origin(&self) -> Instant {
        self.inner.origin
    }

    /// Invalidate all outstanding verification before any state or resource
    /// changes. This is cheap and never blocks the caller.
    pub fn invalidate(&self) {
        self.inner.epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// Begin one full verification pass. Only this generation may be
    /// published; any invalidation during the pass makes publish fail.
    #[must_use]
    pub fn begin_verify(&self) -> u64 {
        self.inner.epoch.load(Ordering::Acquire)
    }

    /// The currently fenced generation, or 0 when no verification is fresh.
    #[must_use]
    pub fn valid_epoch(&self) -> u64 {
        let epoch = self.inner.epoch.load(Ordering::Acquire);
        let valid = self.inner.valid_epoch.load(Ordering::Acquire);
        if valid != 0 && valid == epoch {
            valid
        } else {
            0
        }
    }

    #[must_use]
    pub fn is_valid(&self, now: Instant) -> bool {
        self.is_valid_within(now, PLAYBACK_FENCE_BOUND)
    }

    #[must_use]
    pub fn is_valid_within(&self, now: Instant, bound: Duration) -> bool {
        let epoch = self.inner.epoch.load(Ordering::Acquire);
        if epoch == 0 || self.inner.valid_epoch.load(Ordering::Acquire) != epoch {
            return false;
        }
        // Re-check `epoch` after reading `verified_ms` so an invalidation plus
        // a later epoch's `publish()` updating `verified_ms` cannot make an
        // expired and invalidated epoch appear valid.
        self.age_within(now, bound) && self.inner.epoch.load(Ordering::Acquire) == epoch
    }

    fn age_within(&self, now: Instant, bound: Duration) -> bool {
        let verified_ms = self.inner.verified_ms.load(Ordering::Acquire);
        let Some(verified) = self
            .inner
            .origin
            .checked_add(Duration::from_millis(verified_ms))
        else {
            return false;
        };
        now.checked_duration_since(verified)
            .is_some_and(|age| age < bound)
    }

    /// Whether the verifier should run now: the fence is invalid or the last
    /// successful full check is at least `interval` old.
    #[must_use]
    pub fn verify_due(&self, now: Instant, interval: Duration) -> bool {
        !self.is_valid_within(now, interval)
    }

    /// Publish a successful full verification from `epoch`. Returns false if
    /// an invalidation occurred during the verification, in which case
    /// nothing is published and the fence stays closed.
    pub fn publish(&self, epoch: u64, value: T, verified_at: Instant) -> bool {
        if epoch == 0 || self.inner.epoch.load(Ordering::Acquire) != epoch {
            return false;
        }
        let Some(ms) = verified_at
            .checked_duration_since(self.inner.origin)
            .and_then(|age| u64::try_from(age.as_millis()).ok())
        else {
            return false;
        };
        let mut state = match self.inner.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if self.inner.epoch.load(Ordering::Acquire) != epoch {
            return false;
        }
        *state = Some((epoch, value));
        self.inner.verified_ms.store(ms, Ordering::Release);
        if self.inner.epoch.load(Ordering::Acquire) != epoch {
            *state = None;
            return false;
        }
        // Store after installing state and time. A racing invalidation bumps
        // epoch first, so consumers reject even if this store is late.
        self.inner.valid_epoch.store(epoch, Ordering::Release);
        true
    }

    /// Read the verified value only while its exact epoch is still fenced and
    /// its last full check is younger than [`PLAYBACK_FENCE_BOUND`].
    #[must_use]
    pub fn snapshot(&self, now: Instant) -> Option<T>
    where
        T: Clone,
    {
        self.snapshot_within(now, PLAYBACK_FENCE_BOUND)
    }

    #[must_use]
    pub fn snapshot_within(&self, now: Instant, bound: Duration) -> Option<T>
    where
        T: Clone,
    {
        let epoch = self.inner.epoch.load(Ordering::Acquire);
        if epoch == 0 || self.inner.valid_epoch.load(Ordering::Acquire) != epoch {
            return None;
        }
        if !self.age_within(now, bound) || self.inner.epoch.load(Ordering::Acquire) != epoch {
            return None;
        }
        let state = match self.inner.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if self.inner.epoch.load(Ordering::Acquire) != epoch {
            return None;
        }
        state
            .as_ref()
            .filter(|(state_epoch, _)| *state_epoch == epoch)
            .map(|(_, value)| value.clone())
    }
}

/// Map the device's first-frame timestamp to the worker clock. Sample the
/// local Instant before the corresponding counter so conversion latency can
/// only make a packet older. Never assign a poll time to an undated packet.
pub fn first_frame(observed: Instant, counter_100ns: u64, packet_100ns: u64) -> Option<Instant> {
    if packet_100ns == 0 {
        return None;
    }
    let age = counter_100ns.checked_sub(packet_100ns)?.checked_mul(100)?;
    observed.checked_sub(Duration::from_nanos(age))
}

/// Convert an integer 48 kHz frame offset plus a fractional phase in
/// `[0.0, 1.0)` into a `Duration`, rounding down toward older timestamps so
/// sub-frame interpolation never makes a captured sample appear younger.
fn sample_offset(frames: u32, phase: f64) -> Duration {
    // 1 frame at 48 kHz = 1_000_000_000 / 48_000 ns = 62_500 / 3 ns.
    let total_thirds = u64::from(frames) * 62_500;
    let whole_ns = total_thirds / 3;
    let rem_thirds = total_thirds % 3;
    let frac_ns = ((rem_thirds as f64 + phase * 62_500.0) / 3.0).floor() as u64;
    Duration::from_nanos(whole_ns + frac_ns)
}

struct Packet {
    first: Option<Instant>,
    offset: u32,
    frames: u32,
}

/// One small entry per packet still held by the bounded sample queue. A
/// block spanning two packets inherits the earliest contributing timestamp.
#[derive(Default)]
pub struct CaptureTimes {
    packets: VecDeque<Packet>,
    retained: usize,
}

impl CaptureTimes {
    /// Record a packet and the actual queue depth after pushing its samples,
    /// including any samples discarded by the queue's hard limit.
    pub fn push(&mut self, frames: u32, first: Option<Instant>, queued: usize) {
        if frames != 0 {
            self.packets.push_back(Packet {
                first,
                offset: 0,
                frames,
            });
            self.retained += frames as usize;
        }
        self.trim_to(queued);
    }

    /// Match a successful read, accounting for an additional backlog trim
    /// immediately before the read. An invalid timestamp invalidates exactly
    /// the blocks containing its samples, never a later valid packet.
    pub fn read(&mut self, frames: usize, remaining: usize) -> Option<Instant> {
        self.trim_to(remaining.saturating_add(frames));
        self.consume(frames)
    }

    /// Match a bounded, potentially drift-resampled read with exact input-frame
    /// accounting.
    ///
    /// First accounts for `trimmed_frames` dropped by a backlog trim right
    /// before the read, then checks that `remaining + consumed_frames +
    /// trimmed_frames` equals the tracked queue depth (failing closed by
    /// clearing all retained timestamps on any divergence or invalid phase),
    /// and advances by `consumed_frames` while applying the sub-frame
    /// `start_phase` offset to the block's first sample timestamp.
    ///
    /// Pass `read = None` when no output block was produced; any backlog trim
    /// is still applied and valid retained timestamps remain intact.
    pub fn read_resampled(
        &mut self,
        trimmed_frames: usize,
        read: Option<ResampleRead>,
        remaining: usize,
    ) -> Option<Instant> {
        let consumed = match read {
            Some(r) => {
                if !r.start_phase.is_finite() || !(0.0..1.0).contains(&r.start_phase) {
                    self.clear();
                    return None;
                }
                r.consumed_frames
            }
            None => 0,
        };
        let expected = remaining
            .checked_add(consumed)
            .and_then(|n| n.checked_add(trimmed_frames));
        if expected != Some(self.retained) {
            self.clear();
            return None;
        }
        if trimmed_frames != 0 {
            let _ = self.consume_with_phase(trimmed_frames, 0.0);
        }
        let read = read?;
        if read.consumed_frames == 0 {
            let packet = self.packets.front()?;
            return packet
                .first
                .and_then(|t| t.checked_add(sample_offset(packet.offset, read.start_phase)));
        }
        self.consume_with_phase(read.consumed_frames, read.start_phase)
    }

    fn clear(&mut self) {
        self.packets.clear();
        self.retained = 0;
    }

    fn trim_to(&mut self, queued: usize) {
        if self.retained < queued {
            // Timing and PCM have diverged. No retained sample can be dated.
            self.clear();
        } else {
            self.consume(self.retained - queued);
        }
    }

    fn consume(&mut self, count: usize) -> Option<Instant> {
        self.consume_with_phase(count, 0.0)
    }

    fn consume_with_phase(&mut self, mut count: usize, start_phase: f64) -> Option<Instant> {
        let mut oldest = None;
        let mut dated = true;
        let mut phase = start_phase;
        while count != 0 {
            let packet = self.packets.front_mut()?;
            let n = count.min(packet.frames as usize);
            let offset = sample_offset(packet.offset, phase);
            phase = 0.0;
            if let Some(at) = packet.first.and_then(|t| t.checked_add(offset)) {
                oldest = Some(oldest.map_or(at, |prior: Instant| prior.min(at)));
            } else {
                dated = false;
            }
            packet.frames -= n as u32;
            packet.offset += n as u32;
            self.retained -= n;
            count -= n;
            if packet.frames == 0 {
                self.packets.pop_front();
            }
        }
        oldest.filter(|_| dated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Resampler;

    #[test]
    fn first_frame_uses_the_device_clock_and_rejects_bad_positions() {
        let now = Instant::now();
        assert_eq!(
            first_frame(now, 1_500_000, 1_000_000),
            Some(now - Duration::from_millis(50))
        );
        assert_eq!(first_frame(now, 3, 0), None);
        assert_eq!(first_frame(now, 3, 4), None);
        assert_eq!(first_frame(now, u64::MAX, 1), None);
    }

    #[test]
    fn split_periods_and_partial_packets_keep_their_own_age() {
        let start = Instant::now();
        let later = start + Duration::from_millis(300);
        let mut times = CaptureTimes::default();
        times.push(480, Some(start), 480);
        assert_eq!(times.read(240, 240), Some(start));
        assert_eq!(times.read(240, 0), Some(start + Duration::from_millis(5)));
        times.push(120, Some(start), 120);
        times.push(360, Some(later), 480);
        assert_eq!(times.read(240, 240), Some(start));
        assert_eq!(
            times.read(240, 0),
            Some(later + Duration::from_micros(2500))
        );
        assert!(times.packets.is_empty());
    }

    #[test]
    fn a_bad_packet_cannot_be_redated_or_poison_later_samples() {
        let now = Instant::now();
        let mut times = CaptureTimes::default();
        times.push(120, Some(now), 120);
        times.push(240, None, 360);
        times.push(360, Some(now), 720);
        assert_eq!(times.read(240, 480), None);
        assert_eq!(times.read(240, 240), None);
        assert_eq!(times.read(240, 0), Some(now + Duration::from_micros(2500)));
        times.push(240, Some(now), 480);
        assert_eq!(times.read(240, 240), None);
        assert_eq!(times.read(240, 0), None);
    }

    #[test]
    fn playback_gate_verifies_on_period_or_invalidation_not_each_read() {
        let t0 = Instant::now();
        let gate = PlaybackGate::new(t0);
        assert!(gate.snapshot(t0).is_none());
        assert!(gate.verify_due(t0, PLAYBACK_VERIFY_INTERVAL));
        assert!(gate.valid_epoch() == 0);

        let epoch = gate.begin_verify();
        assert!(gate.publish(epoch, 7, t0 + Duration::from_millis(5)));
        let at = t0 + Duration::from_millis(10);
        assert!(!gate.verify_due(at, PLAYBACK_VERIFY_INTERVAL));
        assert_eq!(gate.snapshot(at), Some(7));
        // Cheap reads never refresh the verifier timestamp.
        for ms in [20, 50, 103] {
            assert!(!gate.verify_due(t0 + Duration::from_millis(ms), PLAYBACK_VERIFY_INTERVAL));
            assert_eq!(gate.snapshot(t0 + Duration::from_millis(ms)), Some(7));
        }
        // Age is measured from the published full verification time (t0 + 5),
        // so it is due at 105 ms and stale at the 250 ms fence bound.
        assert!(gate.verify_due(t0 + Duration::from_millis(105), PLAYBACK_VERIFY_INTERVAL));
        assert!(gate.snapshot(t0 + Duration::from_millis(254)).is_some());
        assert!(gate.snapshot(t0 + Duration::from_millis(255)).is_none());

        let fresh = gate.begin_verify();
        assert!(gate.publish(fresh, 8, t0 + Duration::from_millis(110)));
        assert_eq!(gate.snapshot(t0 + Duration::from_millis(111)), Some(8));
        // Invalidation fences the very next check without running anything.
        gate.invalidate();
        assert!(!gate.is_valid(t0 + Duration::from_millis(111)));
        assert!(gate.snapshot(t0 + Duration::from_millis(111)).is_none());
        assert!(gate.verify_due(t0 + Duration::from_millis(111), PLAYBACK_VERIFY_INTERVAL));
        assert_eq!(gate.valid_epoch(), 0);

        // A verifier generation invalidated while it ran cannot publish.
        let stale = gate.begin_verify();
        gate.invalidate();
        assert!(!gate.publish(stale, 9, t0 + Duration::from_millis(112)));
        assert!(gate.snapshot(t0 + Duration::from_millis(112)).is_none());
        let current = gate.begin_verify();
        assert!(!gate.publish(current, 10, t0 - Duration::from_millis(1)));
        assert!(gate.snapshot(t0 + Duration::from_millis(112)).is_none());
        assert!(gate.publish(current, 10, t0 + Duration::from_millis(113)));
        assert_eq!(gate.snapshot(t0 + Duration::from_millis(114)), Some(10));
        // Watcher callbacks invalidate through the cheap shared handle.
        let invalidator = gate.invalidator();
        invalidator.invalidate();
        assert!(!gate.is_valid(t0 + Duration::from_millis(114)));
        assert!(gate.snapshot(t0 + Duration::from_millis(114)).is_none());
    }

    #[test]
    fn capture_age_is_preserved_and_expired_blocks_are_not_rebased() {
        let t0 = Instant::now();
        let now = t0 + Duration::from_millis(20);
        let captured = first_frame(now, 200_000, 150_000).unwrap();
        assert_eq!(captured, now - Duration::from_millis(5));
        assert!(now.checked_duration_since(captured).unwrap() < BLOCK_EXPIRY);
        let stale = first_frame(now, 600_000, 100_000).unwrap();
        assert_eq!(stale, now - Duration::from_millis(50));
        assert!(now.checked_duration_since(stale).unwrap() >= BLOCK_EXPIRY);
        // A later read keeps the original age instead of refreshing it.
        let later = now + Duration::from_millis(35);
        assert!(later.checked_duration_since(captured).unwrap() < BLOCK_EXPIRY);
        let too_late = now + Duration::from_millis(50);
        assert!(too_late.checked_duration_since(captured).unwrap() >= BLOCK_EXPIRY);
        assert_eq!(captured, now - Duration::from_millis(5));
    }

    #[test]
    fn long_stall_tracks_real_queue_trims_and_recovers_the_last_new_period() {
        let mut pcm = Resampler::new(48_000, 2).unwrap();
        let mut times = CaptureTimes::default();
        let start = Instant::now();
        for i in 0..50 {
            let at = start + Duration::from_millis(i * 35);
            pcm.push_slice_clamped(&[0.125; 960]);
            times.push(480, Some(at), pcm.queued());
            assert!(times.packets.len() <= 10);
        }
        assert!(pcm.bound(30, 10) > 0);
        let newest = start + Duration::from_millis(49 * 35);
        assert!(pcm.read(240).is_some());
        assert_eq!(times.read(240, pcm.queued()), Some(newest));
        assert!(pcm.read(240).is_some());
        assert_eq!(
            times.read(240, pcm.queued()),
            Some(newest + Duration::from_millis(5))
        );
        assert_eq!(times.retained, 0);
    }

    #[test]
    fn capture_times_tracks_250_drifted_reads_under_positive_and_negative_drift() {
        let block = vec![0.125f32; 240 * 2];
        let mut out = Vec::new();

        for (ppm, expected_step_ns, expect_consumed) in [
            (200.0f64, 5_001_000u64, 241usize),
            (-200.0f64, 4_999_000u64, 239usize),
        ] {
            let mut pcm = Resampler::new(48_000, 2).unwrap();
            pcm.preallocate_drift_table();
            pcm.set_drift_ppm(ppm);
            let mut times = CaptureTimes::default();
            let start = Instant::now();
            let mut pushed_blocks = 0u64;

            // Seed 30 ms so polyphase lookahead is always available.
            for _ in 0..6 {
                pcm.push_slice_clamped(&block);
                times.push(
                    240,
                    Some(start + Duration::from_millis(pushed_blocks * 5)),
                    pcm.queued(),
                );
                pushed_blocks += 1;
            }

            let mut prev = None;
            let mut saw_step = false;
            for i in 0..250u64 {
                let tracked = pcm
                    .read_into_tracked(240, &mut out)
                    .expect("seeded queue must satisfy drifted read");
                if tracked.consumed_frames == expect_consumed {
                    saw_step = true;
                }
                let stamp = times
                    .read_resampled(0, Some(tracked), pcm.queued())
                    .unwrap_or_else(|| {
                        panic!("ppm={ppm} read={i}: timestamp must never be cleared under drift")
                    });
                assert_eq!(times.retained, pcm.queued());
                let expected = start + Duration::from_nanos(i * expected_step_ns);
                // Conservative floor toward older instants + IEEE-754 f64 ratio
                // representation stays within 1 ns of the analytical cursor across
                // all 250 reads (never rounding younger and never drifting).
                assert!(
                    stamp <= expected
                        && expected.saturating_duration_since(stamp) <= Duration::from_nanos(1),
                    "ppm={ppm} read={i}: sub-frame timestamp drifted (got {stamp:?}, expected {expected:?})"
                );
                if let Some(prev_at) = prev {
                    assert!(
                        stamp > prev_at,
                        "ppm={ppm} read={i}: timestamps must advance monotonically"
                    );
                }
                prev = Some(stamp);

                pcm.push_slice_clamped(&block);
                times.push(
                    240,
                    Some(start + Duration::from_millis(pushed_blocks * 5)),
                    pcm.queued(),
                );
                pushed_blocks += 1;
            }
            assert!(
                saw_step,
                "ppm={ppm}: expected at least one {expect_consumed}-frame read"
            );
        }
    }

    #[test]
    fn capture_times_tracks_pi_drift_with_backlog_trim_and_sign_reversal() {
        let mut pcm = Resampler::new(48_000, 2).unwrap();
        pcm.preallocate_drift_table();
        let mut times = CaptureTimes::default();
        let start = Instant::now();
        let block = vec![0.25f32; 240 * 2];
        let mut out = Vec::new();
        let mut pushed_frames = 0u64;
        let mut cursor_frames = 0u64;

        let push_block =
            |pcm: &mut Resampler, times: &mut CaptureTimes, pushed: &mut u64, cursor: &mut u64| {
                let at = start + Duration::from_nanos(*pushed * 1_000_000_000 / 48_000);
                let capped = pcm.push_slice_clamped(&block);
                *cursor += capped as u64;
                times.push(240, Some(at), pcm.queued());
                *pushed += 240;
            };

        // Seed 45 ms (> 30 ms target, < 50 ms bound) so PI controller engages positive drift.
        for _ in 0..9 {
            push_block(&mut pcm, &mut times, &mut pushed_frames, &mut cursor_frames);
        }

        let mut prev = None;
        let mut saw_positive_drift = false;
        let mut saw_negative_drift = false;
        let mut saw_241 = false;
        let mut saw_239 = false;

        let mut step_read = |pcm: &mut Resampler,
                             times: &mut CaptureTimes,
                             cursor: &mut u64,
                             prev: &mut Option<Instant>| {
            let trimmed = pcm.bound(50, 30);
            let tracked = pcm.read_into_tracked(240, &mut out);
            if tracked.is_some() {
                pcm.step_drift(30);
            }
            let r = tracked.expect("read must succeed");
            let stamp = times
                .read_resampled(trimmed, Some(r), pcm.queued())
                .expect("timestamp must never be dropped");
            assert_eq!(times.retained, pcm.queued());

            *cursor += trimmed as u64;
            let expected = start + sample_offset(*cursor as u32, r.start_phase);
            assert_eq!(
                stamp, expected,
                "timestamp must match exact continuous input cursor"
            );
            if let Some(prior) = *prev {
                assert!(stamp > prior, "timestamps must advance strictly");
            }
            *prev = Some(stamp);
            *cursor += r.consumed_frames as u64;
            (trimmed, r.consumed_frames)
        };

        // Phase 1: 200 reads above target -> positive PI drift and 241-frame consumption.
        for _ in 0..200 {
            let (trimmed, consumed) =
                step_read(&mut pcm, &mut times, &mut cursor_frames, &mut prev);
            assert_eq!(trimmed, 0);
            saw_positive_drift |= pcm.drift_ppm() > 0.0;
            saw_241 |= consumed == 241;
            push_block(&mut pcm, &mut times, &mut pushed_frames, &mut cursor_frames);
        }

        // Phase 2: inject a 60 ms burst (> 50 ms limit) while drifted & non-zero phase.
        for _ in 0..12 {
            push_block(&mut pcm, &mut times, &mut pushed_frames, &mut cursor_frames);
        }
        let (trimmed, _) = step_read(&mut pcm, &mut times, &mut cursor_frames, &mut prev);
        assert!(trimmed > 0, "burst must trigger backlog trim");

        // Phase 3: drain below 30 ms target (down to 10 ms) so PI controller steers negative.
        for _ in 0..3 {
            step_read(&mut pcm, &mut times, &mut cursor_frames, &mut prev);
        }
        for _ in 0..160 {
            let (trimmed, consumed) =
                step_read(&mut pcm, &mut times, &mut cursor_frames, &mut prev);
            assert_eq!(trimmed, 0);
            saw_negative_drift |= pcm.drift_ppm() < 0.0;
            saw_239 |= consumed == 239;
            push_block(&mut pcm, &mut times, &mut pushed_frames, &mut cursor_frames);
        }

        assert!(saw_positive_drift, "expected positive PI drift");
        assert!(saw_241, "expected 241-frame read under positive drift");
        assert!(saw_negative_drift, "expected negative PI drift");
        assert!(saw_239, "expected 239-frame read under negative drift");
    }

    #[test]
    fn capture_times_read_resampled_fails_closed_on_divergence_bad_phase_and_undated_packets() {
        let now = Instant::now();

        // 1. Over-reported remaining+consumed+trimmed -> clears timestamps and returns None.
        let mut times = CaptureTimes::default();
        times.push(480, Some(now), 480);
        assert_eq!(
            times.read_resampled(
                0,
                Some(ResampleRead {
                    consumed_frames: 240,
                    start_phase: 0.0,
                }),
                241,
            ),
            None
        );
        assert_eq!(times.retained, 0);
        assert!(times.packets.is_empty());

        // 2. Under-reported remaining+consumed+trimmed (unaccounted frame drop) -> fails closed.
        let mut times = CaptureTimes::default();
        times.push(480, Some(now), 480);
        assert_eq!(
            times.read_resampled(
                0,
                Some(ResampleRead {
                    consumed_frames: 240,
                    start_phase: 0.0,
                }),
                239,
            ),
            None
        );
        assert_eq!(times.retained, 0);
        assert!(times.packets.is_empty());

        // 3. Invalid start_phase values -> fail closed.
        for bad_phase in [f64::NAN, f64::INFINITY, -0.01, 1.0, 1.5] {
            let mut times = CaptureTimes::default();
            times.push(480, Some(now), 480);
            assert_eq!(
                times.read_resampled(
                    0,
                    Some(ResampleRead {
                        consumed_frames: 240,
                        start_phase: bad_phase,
                    }),
                    240,
                ),
                None
            );
            assert_eq!(times.retained, 0);
        }

        // 4. Undated packet during drift invalidates only blocks touching it, not later packets.
        let mut times = CaptureTimes::default();
        times.push(120, Some(now), 120);
        times.push(240, None, 360);
        times.push(360, Some(now + Duration::from_millis(10)), 720);
        assert_eq!(
            times.read_resampled(
                0,
                Some(ResampleRead {
                    consumed_frames: 241,
                    start_phase: 0.25,
                }),
                479,
            ),
            None
        );
        assert_eq!(
            times.read_resampled(
                0,
                Some(ResampleRead {
                    consumed_frames: 239,
                    start_phase: 0.5,
                }),
                240,
            ),
            None
        );
        assert_eq!(
            times.read_resampled(
                0,
                Some(ResampleRead {
                    consumed_frames: 240,
                    start_phase: 0.0,
                }),
                0,
            ),
            Some(now + Duration::from_millis(10) + Duration::from_micros(2500))
        );

        // 5. `read = None` (e.g. waiting for polyphase lookahead) keeps valid timestamps intact.
        let mut times = CaptureTimes::default();
        times.push(242, Some(now), 242);
        assert_eq!(times.read_resampled(0, None, 242), None);
        assert_eq!(times.retained, 242);
        times.push(
            240,
            Some(now + Duration::from_nanos(242 * 1_000_000_000 / 48_000)),
            482,
        );
        assert_eq!(
            times.read_resampled(
                0,
                Some(ResampleRead {
                    consumed_frames: 241,
                    start_phase: 0.5,
                }),
                241,
            ),
            Some(now + sample_offset(0, 0.5))
        );
        assert_eq!(times.retained, 241);

        // 6. 1-frame read under negative drift that consumes 0 whole frames still dates cleanly.
        let mut pcm = Resampler::new(48_000, 2).unwrap();
        pcm.preallocate_drift_table();
        pcm.set_drift_ppm(-200.0);
        let mut times = CaptureTimes::default();
        pcm.push_slice_clamped(&[0.1; 16 * 2]);
        times.push(16, Some(now), pcm.queued());
        let mut out = Vec::new();
        let first = pcm.read_into_tracked(1, &mut out).unwrap();
        assert_eq!(first.consumed_frames, 0);
        assert_eq!(
            times.read_resampled(0, Some(first), pcm.queued()),
            Some(now)
        );
        assert_eq!(times.retained, 16);
        let second = pcm.read_into_tracked(1, &mut out).unwrap();
        assert_eq!(second.consumed_frames, 1);
        assert_eq!(
            times.read_resampled(0, Some(second), pcm.queued()),
            Some(now + sample_offset(0, second.start_phase))
        );
        assert_eq!(times.retained, 15);
    }

    #[test]
    fn playback_gate_rechecks_epoch_after_verified_ms_and_under_snapshot_lock() {
        let origin = Instant::now();
        let gate = PlaybackGate::new(origin);
        let e1 = gate.begin_verify();
        assert!(gate.publish(e1, 101u32, origin));

        let expired_now = origin + Duration::from_millis(300);
        let bound = PLAYBACK_FENCE_BOUND;
        assert!(!gate.is_valid_within(expired_now, bound));
        assert!(gate.verify_due(expired_now, bound));
        assert_eq!(gate.snapshot_within(expired_now, bound), None);

        // Simulate the exact TOCTOU window: epoch 1 is invalidated and a newer
        // publish writes a fresh `verified_ms` before failing/invalidating again.
        gate.invalidate();
        gate.inner.verified_ms.store(295, Ordering::Release);
        gate.invalidate();
        // `valid_epoch` is still `e1`, `verified_ms` is fresh (age = 5 ms < 250 ms),
        // and `epoch` moved past `e1`: all checks must fail closed.
        assert!(!gate.is_valid_within(expired_now, bound));
        assert!(gate.verify_due(expired_now, bound));
        assert_eq!(gate.snapshot_within(expired_now, bound), None);

        // Verify valid epoch re-published cleanly works and invalidation closes
        // snapshot_within even while `state` still holds the previous epoch's value.
        let e_fresh = gate.begin_verify();
        assert!(gate.publish(e_fresh, 202u32, origin + Duration::from_millis(295)));
        assert!(gate.is_valid_within(expired_now, bound));
        assert!(!gate.verify_due(expired_now, bound));
        assert_eq!(gate.snapshot_within(expired_now, bound), Some(202u32));

        gate.invalidate();
        assert!(!gate.is_valid_within(expired_now, bound));
        assert!(gate.verify_due(expired_now, bound));
        assert_eq!(gate.snapshot_within(expired_now, bound), None);
    }
}
