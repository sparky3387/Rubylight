//! Bounded audio buffering, speaker mapping and fractional resampling.
use anyhow::{Result, bail};
use rubylight_protocol::audio_ext;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The layouts and bitrates advertised by the retained Moonlight protocol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpusLayout {
    pub channels: usize,
    pub streams: i32,
    pub coupled: i32,
    pub mapping: Vec<u8>,
    pub bitrate: i32,
}
impl OpusLayout {
    pub fn select(channels: usize, quality: bool, custom: Option<&str>) -> Result<Self> {
        let (streams, coupled, mapping, bitrate) = match (channels, quality) {
            (2, false) => (1, 1, vec![0, 1], 96000),
            (2, true) => (1, 1, vec![0, 1], 512000),
            (6, false) => (4, 2, vec![0, 1, 4, 5, 2, 3], 256000),
            (6, true) => (6, 0, vec![0, 1, 4, 5, 2, 3], 1536000),
            // 7.1 Moonlight/Windows order is [FL, FR, C, LFE, BL, BR, SL, SR]: couple
            // (FL, FR)=(0,1), (BL, BR)=(2,3), (SL, SR)=(4,5) and keep C=6, LFE=7 mono.
            (8, false) => (5, 3, vec![0, 1, 6, 7, 2, 3, 4, 5], 450000),
            (8, true) => (8, 0, vec![0, 1, 6, 7, 2, 3, 4, 5], 2048000),
            // 7.1.4, as the host's DESCRIBE offers it (`audio_ext::LAYOUT_714*`).
            (12, quality) => {
                let (layout, bitrate) = if quality {
                    (audio_ext::LAYOUT_714_HQ, audio_ext::BITRATE_714_HQ)
                } else {
                    (audio_ext::LAYOUT_714, audio_ext::BITRATE_714)
                };
                (
                    i32::from(layout.streams),
                    i32::from(layout.coupled),
                    layout.mapping.to_vec(),
                    bitrate as i32,
                )
            }
            _ => bail!("unsupported Opus layout"),
        };
        let mut layout = Self {
            channels,
            streams,
            coupled,
            mapping,
            bitrate,
        };
        if let Some((streams, coupled, mapping)) =
            custom.and_then(|s| Self::parse_custom(channels, s))
        {
            layout.streams = streams;
            layout.coupled = coupled;
            layout.mapping = mapping;
        }
        Ok(layout)
    }
    fn parse_custom(channels: usize, text: &str) -> Option<(i32, i32, Vec<u8>)> {
        let b = text.as_bytes();
        if !matches!(channels, 6 | 8)
            || b.len() != channels + 3
            || !b.iter().all(u8::is_ascii_digit)
        {
            return None;
        }
        let c = usize::from(b[0] - b'0');
        let streams = i32::from(b[1] - b'0');
        let coupled = i32::from(b[2] - b'0');
        let mapping: Vec<_> = b[3..].iter().map(|v| v - b'0').collect();
        if c != channels
            || streams + coupled != channels as i32
            || coupled > streams
            || streams == 0
            || mapping.iter().any(|v| usize::from(*v) >= channels)
        {
            return None;
        }
        Some((streams, coupled, mapping))
    }
    pub fn valid_custom(text: &str) -> bool {
        matches!(text.as_bytes().first(), Some(b'6' | b'8'))
            && Self::parse_custom(usize::from(text.as_bytes()[0] - b'0'), text).is_some()
    }
    /// Converts a Moonlight-order `surroundParams` string (`FL FR C LFE RL RR [SL SR]`) into the
    /// legacy GFE wire order (`FL FR C RL RR [SL SR] LFE`) expected on the first (normal-quality)
    /// `a=fmtp:97 surround-params=` line, which both stock `moonlight-common-c` and Nightjar rotate
    /// back into Moonlight order.
    pub fn gfe_wire_surround_params(text: &str) -> String {
        let b = text.as_bytes();
        if !Self::valid_custom(text) {
            return text.to_owned();
        }
        let mut wire = b.to_vec();
        let n = wire.len();
        // Mapping starts at index 3; index 6 is LFE (`mapping[3]`). Move it to the end.
        let lfe = wire[6];
        wire.copy_within(7..n, 6);
        wire[n - 1] = lfe;
        String::from_utf8(wire).expect("valid_custom ensures ASCII digits")
    }
}

const POLYPHASE_PHASES: usize = 128;
const POLYPHASE_HALF: usize = 4;
const POLYPHASE_TAPS: usize = POLYPHASE_HALF * 2;
const POLYPHASE_CENTER_TAP: usize = POLYPHASE_HALF - 1;

/// Precomputed `(base_weights, delta_to_next_phase)` table for fast linear phase blending.
type PolyphaseTable = Box<[([f32; POLYPHASE_TAPS], [f32; POLYPHASE_TAPS]); POLYPHASE_PHASES]>;

fn build_polyphase_rows(
    rate: u32,
    output_rate: u32,
) -> [[f32; POLYPHASE_TAPS]; POLYPHASE_PHASES + 1] {
    // Attenuate above Nyquist when downsampling (cutoff scales with output_rate / input rate)
    // using an 8-tap Blackman-windowed sinc so 96 kHz / 192 kHz endpoints do not alias.
    let cutoff = (f64::from(output_rate) / f64::from(rate)).min(1.0) * 0.85;
    let mut rows = [[0f32; POLYPHASE_TAPS]; POLYPHASE_PHASES + 1];
    for (phase, row) in rows.iter_mut().enumerate() {
        let frac = phase as f64 / POLYPHASE_PHASES as f64;
        let mut weights = [0f64; POLYPHASE_TAPS];
        let mut sum = 0.0;
        for (tap, slot) in weights.iter_mut().enumerate() {
            let offset = tap as isize - POLYPHASE_CENTER_TAP as isize;
            let d = offset as f64 - frac;
            if d.abs() >= POLYPHASE_HALF as f64 {
                continue;
            }
            let u = (d + POLYPHASE_HALF as f64) / (2.0 * POLYPHASE_HALF as f64);
            let window = 0.42 - 0.5 * (2.0 * std::f64::consts::PI * u).cos()
                + 0.08 * (4.0 * std::f64::consts::PI * u).cos();
            let sinc = if d.abs() < 1e-12 {
                cutoff
            } else {
                let x = std::f64::consts::PI * d;
                (x * cutoff).sin() / x
            };
            let w = window * sinc;
            *slot = w;
            sum += w;
        }
        let inv = if sum.abs() > 1e-12 { 1.0 / sum } else { 1.0 };
        for (dst, w) in row.iter_mut().zip(weights) {
            *dst = (w * inv) as f32;
        }
    }
    rows
}

fn build_polyphase_table(rate: u32, output_rate: u32) -> PolyphaseTable {
    let rows = build_polyphase_rows(rate, output_rate);
    let mut pairs = Vec::with_capacity(POLYPHASE_PHASES);
    for p in 0..POLYPHASE_PHASES {
        let w0 = rows[p];
        let w1 = rows[p + 1];
        let delta = std::array::from_fn(|k| w1[k] - w0[k]);
        pairs.push((w0, delta));
    }
    pairs.into_boxed_slice().try_into().unwrap()
}

const MAX_DRIFT_PPM: f64 = 200.0;
const DRIFT_KP_PPM_PER_MS: f64 = 2.0;
const DRIFT_KI_PPM_PER_MS: f64 = 0.2;
const DRIFT_INTEGRAL_LIMIT_MS: f64 = MAX_DRIFT_PPM / DRIFT_KI_PPM_PER_MS;
const DRIFT_UPDATE_TICKS: u32 = 20;

/// Input-frame accounting for a single resampled read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResampleRead {
    /// Whole input frames drained from the queue to produce the output block.
    pub consumed_frames: usize,
    /// Fractional input-frame phase in `[0.0, 1.0)` at the start of the read
    /// (the position within the first consumed frame where output sample 0 was
    /// sampled).
    pub start_phase: f64,
}

pub struct Resampler {
    queue: VecDeque<f32>,
    tail: Vec<f32>,
    last_discarded: Vec<f32>,
    channels: usize,
    rate: u32,
    output_rate: u32,
    phase: f64,
    drift_ppm: f64,
    drift_integral_ms: f64,
    drift_ticks: u32,
    polyphase: Option<PolyphaseTable>,
}
impl Resampler {
    pub fn new(rate: u32, channels: usize) -> Result<Self> {
        Self::with_output_rate(rate, 48_000, channels)
    }

    /// Resampler targeting `output_rate` Hz (48 kHz for Opus/standard PCM, or 96/176.4 kHz for
    /// negotiated Hi-Res PCM passthrough).
    pub fn with_output_rate(rate: u32, output_rate: u32, channels: usize) -> Result<Self> {
        if !(8000..=384000).contains(&rate)
            || !(8000..=384000).contains(&output_rate)
            || !matches!(channels, 2 | 6 | 8 | 12)
        {
            bail!("unsupported audio rate or layout");
        }
        let polyphase = (rate != output_rate).then(|| build_polyphase_table(rate, output_rate));
        let tail_capacity = if polyphase.is_some() {
            POLYPHASE_CENTER_TAP * channels
        } else {
            0
        };
        Ok(Self {
            queue: VecDeque::new(),
            tail: Vec::with_capacity(tail_capacity),
            last_discarded: Vec::with_capacity(channels),
            channels,
            rate,
            output_rate,
            phase: 0.,
            drift_ppm: 0.,
            drift_integral_ms: 0.,
            drift_ticks: 0,
            polyphase,
        })
    }
    pub fn reset(&mut self) {
        self.queue.clear();
        self.tail.clear();
        self.last_discarded.clear();
        self.phase = 0.;
        self.drift_ppm = 0.;
        self.drift_integral_ms = 0.;
        self.drift_ticks = 0;
    }
    /// Pre-allocates the polyphase resampling table and pre-roll tail buffer at
    /// setup time so engaging clock-drift trimming on a matching-rate stream
    /// never allocates on the real-time audio path.
    pub fn preallocate_drift_table(&mut self) {
        self.ensure_polyphase();
    }
    /// Advances the periodic PI drift controller by one read tick. Stays on the
    /// zero-overhead copy path (`drift_ppm == 0.0`) until queued depth exceeds
    /// `target_ms`, then steers smoothly within ±200 ppm every 20 ticks.
    pub fn step_drift(&mut self, target_ms: u32) {
        self.drift_ticks = self.drift_ticks.wrapping_add(1);
        if self.drift_ticks < DRIFT_UPDATE_TICKS {
            return;
        }
        self.drift_ticks = 0;
        let target_frames = (self.rate as usize * target_ms as usize / 1000).max(1);
        if self.queued() > target_frames || self.drift_ppm != 0.0 {
            self.update_drift(target_ms);
        }
    }
    /// Current fractional clock-drift trim in parts per million (bounded to ±200 ppm).
    pub fn drift_ppm(&self) -> f64 {
        self.drift_ppm
    }
    /// Sets the fractional ratio trim in parts per million (clamped to ±200 ppm;
    /// non-finite values reset to 0). Positive values consume input slightly faster
    /// to drain excess queue depth smoothly without hard trimming.
    pub fn set_drift_ppm(&mut self, ppm: f64) {
        let clamped = if ppm.is_finite() {
            ppm.clamp(-MAX_DRIFT_PPM, MAX_DRIFT_PPM)
        } else {
            0.0
        };
        self.drift_ppm = clamped;
        if clamped != 0.0 {
            self.ensure_polyphase();
        }
    }
    /// Updates the gentle PI clock-drift trim from the current queue depth relative
    /// to `target_ms`, keeping the ratio within ±200 ppm with anti-windup clamping.
    pub fn update_drift(&mut self, target_ms: u32) {
        let target_frames = (f64::from(self.rate) * f64::from(target_ms) / 1000.0).max(1.0);
        let error_ms = (self.queued() as f64 - target_frames) * 1000.0 / f64::from(self.rate);
        let candidate_integral = (self.drift_integral_ms + error_ms)
            .clamp(-DRIFT_INTEGRAL_LIMIT_MS, DRIFT_INTEGRAL_LIMIT_MS);
        let raw_ppm = DRIFT_KP_PPM_PER_MS * error_ms + DRIFT_KI_PPM_PER_MS * candidate_integral;
        // Anti-windup: only integrate while unsaturated or when error unwinds saturation.
        if raw_ppm.abs() < MAX_DRIFT_PPM || (raw_ppm.signum() != error_ms.signum()) {
            self.drift_integral_ms = candidate_integral;
        }
        let ppm = DRIFT_KP_PPM_PER_MS * error_ms + DRIFT_KI_PPM_PER_MS * self.drift_integral_ms;
        self.set_drift_ppm(ppm);
    }
    fn ensure_polyphase(&mut self) {
        if self.polyphase.is_none() {
            self.polyphase = Some(build_polyphase_table(self.rate, self.output_rate));
            let needed = POLYPHASE_CENTER_TAP * self.channels;
            if self.tail.capacity() < needed {
                self.tail.reserve(needed - self.tail.capacity());
            }
        }
    }
    /// Queues one frame, and returns how many frames of the oldest audio the 100 ms cap
    /// discarded to make room.
    pub fn push(&mut self, frame: &[f32]) -> usize {
        debug_assert_eq!(frame.len(), self.channels);
        self.queue.extend(
            frame
                .iter()
                .map(|v| if v.is_finite() { v.clamp(-1., 1.) } else { 0. }),
        );
        self.cap()
    }
    /// Queues `frames` frames of silence, capping the queue once at the end.
    pub fn push_silence(&mut self, frames: usize) -> usize {
        if frames == 0 {
            return 0;
        }
        let count = frames * self.channels;
        let limit = (self.rate as usize / 10).max(2) * self.channels;
        if count >= limit {
            let dropped = (self.queue.len() + count - limit) / self.channels;
            self.queue.clear();
            self.queue.resize(limit, 0.);
            self.tail.clear();
            self.phase = 0.;
            return dropped;
        }
        self.queue.resize(self.queue.len() + count, 0.);
        self.cap()
    }
    /// Queues whole interleaved frames already clamped to [-1, 1], running the
    /// 100 ms queue cap once for the whole batch.
    pub fn push_slice_clamped(&mut self, samples: &[f32]) -> usize {
        debug_assert!(samples.len().is_multiple_of(self.channels));
        if samples.is_empty() {
            return 0;
        }
        self.queue.extend(samples.iter().copied());
        self.cap()
    }
    /// What both queueing paths do with a frame already on the queue.
    fn cap(&mut self) -> usize {
        let limit = (self.rate as usize / 10).max(2) * self.channels;
        if self.queue.len() > limit {
            let excess_frames = (self.queue.len() - limit) / self.channels;
            self.trim_front(excess_frames);
            return excess_frames;
        }
        0
    }
    /// Advances the polyphase pre-roll tail by `consumed_frames` from the front of `queue`.
    fn advance_tail(&mut self, consumed_frames: usize) {
        if consumed_frames == 0 {
            return;
        }
        let tail_frames = self.tail.len() / self.channels;
        let keep = POLYPHASE_CENTER_TAP;
        let available = tail_frames + consumed_frames;
        let kept = keep.min(available);
        if kept > consumed_frames {
            let from_old = kept - consumed_frames;
            let old_start = (tail_frames - from_old) * self.channels;
            self.tail.copy_within(old_start.., 0);
            self.tail.truncate(from_old * self.channels);
        } else {
            self.tail.clear();
        }
        let from_queue = kept.min(consumed_frames);
        let queue_start = (consumed_frames - from_queue) * self.channels;
        let queue_end = consumed_frames * self.channels;
        let (first, second) = self.queue.as_slices();
        if queue_start < first.len() {
            let first_end = queue_end.min(first.len());
            self.tail.extend_from_slice(&first[queue_start..first_end]);
        }
        if queue_end > first.len() {
            let second_start = queue_start.saturating_sub(first.len());
            let second_end = queue_end - first.len();
            self.tail
                .extend_from_slice(&second[second_start..second_end]);
        }
    }
    /// Drops the oldest `excess_frames`, preserving polyphase `tail`/`phase`
    /// continuity and crossfading the first 2 ms from the last discarded frame
    /// instead of dropping to zero silence.
    fn trim_front(&mut self, excess_frames: usize) {
        if excess_frames == 0 {
            return;
        }
        let excess = excess_frames * self.channels;
        let last_start = excess - self.channels;
        self.last_discarded.clear();
        for ch in 0..self.channels {
            self.last_discarded.push(self.queue[last_start + ch]);
        }
        if self.polyphase.is_some() {
            self.advance_tail(excess_frames);
        }
        self.queue.drain(..excess);
        self.crossfade_head();
    }
    /// Crossfades the first 2 ms of the queue from `self.last_discarded` over
    /// at most half of what is queued so hard trims do not dip to silence or click.
    fn crossfade_head(&mut self) {
        if self.last_discarded.len() != self.channels {
            return;
        }
        let remaining = self.queue.len() / self.channels;
        let fade_frames = ((self.rate as usize) / 500).min(remaining / 2);
        for frame in 0..fade_frames {
            let gain = frame as f32 / fade_frames as f32;
            let base = frame * self.channels;
            for ch in 0..self.channels {
                let start = self.last_discarded[ch];
                let dst = self.queue[base + ch];
                self.queue[base + ch] = start + (dst - start) * gain;
            }
        }
    }
    /// Drop the oldest queued audio back to `target_ms` once more than
    /// `limit_ms` is queued. A late tick leaves extra audio behind, and
    /// each tick sends one packet, so the delay it added stayed until the
    /// 100 ms bound; clock drift crept up to that bound as well. Returns the
    /// frames dropped, at this resampler's input rate.
    pub fn bound(&mut self, limit_ms: u32, target_ms: u32) -> usize {
        let frames = |ms: u32| (self.rate as usize * ms as usize / 1000).max(1);
        let queued = self.queue.len() / self.channels;
        if queued <= frames(limit_ms) {
            return 0;
        }
        let excess = queued - frames(target_ms).min(queued);
        self.trim_front(excess);
        excess
    }
    /// The frames queued and not yet read, at this resampler's input rate.
    pub fn queued(&self) -> usize {
        self.queue.len() / self.channels
    }
    /// Current fractional input-frame phase in `[0.0, 1.0)`.
    pub fn phase(&self) -> f64 {
        self.phase
    }
    pub fn read(&mut self, frames: usize) -> Option<Vec<f32>> {
        let mut out = Vec::new();
        self.read_into(frames, &mut out).then_some(out)
    }
    /// As [`Self::read`], into `out` (emptied first), whose room the audio thread reuses for
    /// every packet. False, with `out` empty, while fewer frames are queued.
    pub fn read_into(&mut self, frames: usize, out: &mut Vec<f32>) -> bool {
        self.read_into_tracked(frames, out).is_some()
    }
    /// As [`Self::read_into`], into `out` (emptied first), returning the exact
    /// whole input frames consumed and starting fractional phase when `frames`
    /// output frames were produced, or `None` (with `out` empty) while fewer
    /// frames are queued.
    pub fn read_into_tracked(&mut self, frames: usize, out: &mut Vec<f32>) -> Option<ResampleRead> {
        out.clear();
        if frames == 0 {
            return Some(ResampleRead {
                consumed_frames: 0,
                start_phase: self.phase,
            });
        }
        // Matching input/output rate with no fractional phase or drift trim needs no
        // interpolation: bulk-copy the ring's contiguous slices instead of draining element by element.
        if self.rate == self.output_rate && self.phase == 0.0 && self.drift_ppm == 0.0 {
            let needed = frames * self.channels;
            if self.queue.len() < needed {
                return None;
            }
            let (first, second) = self.queue.as_slices();
            let head = first.len().min(needed);
            out.reserve(needed);
            out.extend_from_slice(&first[..head]);
            if head < needed {
                out.extend_from_slice(&second[..needed - head]);
            }
            if self.polyphase.is_some() {
                self.advance_tail(frames);
            }
            self.queue.drain(..needed);
            return Some(ResampleRead {
                consumed_frames: frames,
                start_phase: 0.0,
            });
        }
        let start_phase = self.phase.max(0.0);
        let ratio =
            (f64::from(self.rate) / f64::from(self.output_rate)) * (1.0 + self.drift_ppm * 1e-6);
        debug_assert!(start_phase >= 0.0 && ratio > 0.0);
        let last = start_phase + (frames - 1) as f64 * ratio;
        let consumed = start_phase + frames as f64 * ratio;
        let max_index = (last as usize) + POLYPHASE_HALF;
        let needed = (max_index + 1).max(consumed as usize);
        if self.queue.len() / self.channels < needed {
            return None;
        }
        let ch = self.channels;
        out.resize(frames * ch, 0.0);
        {
            let table = self
                .polyphase
                .as_deref()
                .expect("polyphase table initialized for non-48kHz resampler");
            let queue = if self.queue.as_slices().0.len() >= needed * ch {
                self.queue.as_slices().0
            } else {
                self.queue.make_contiguous()
            };
            let tail = self.tail.as_slice();
            let tail_frames = tail.len() / ch;
            #[inline(always)]
            fn mul4(a: [f32; 4], s: f32) -> [f32; 4] {
                [a[0] * s, a[1] * s, a[2] * s, a[3] * s]
            }
            #[inline(always)]
            fn add4(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
                [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]]
            }
            let interp_weights = |frac: f64| -> [f32; POLYPHASE_TAPS] {
                let scaled = frac * POLYPHASE_PHASES as f64;
                debug_assert!(scaled >= 0.0);
                let p0 = (scaled as usize).min(POLYPHASE_PHASES - 1);
                let blend = (scaled - p0 as f64) as f32;
                let (w0, d) = &table[p0];
                let lo = add4(
                    [w0[0], w0[1], w0[2], w0[3]],
                    mul4([d[0], d[1], d[2], d[3]], blend),
                );
                let hi = add4(
                    [w0[4], w0[5], w0[6], w0[7]],
                    mul4([d[4], d[5], d[6], d[7]], blend),
                );
                // Normalize the center tap so the 8 weights sum to 1 in the exact same
                // accumulation tree order used below, preserving DC levels without a per-tap branch.
                let sum_other = ((lo[0] + lo[1]) + (lo[2] + hi[0])) + ((hi[1] + hi[2]) + hi[3]);
                [
                    lo[0],
                    lo[1],
                    lo[2],
                    1.0 - sum_other,
                    hi[0],
                    hi[1],
                    hi[2],
                    hi[3],
                ]
            };

            // Edge prefix (`lo < POLYPHASE_CENTER_TAP`): reads pre-roll taps from `tail`
            // (or holds frame 0 when pre-roll is shorter than `POLYPHASE_CENTER_TAP`).
            let mut prefix = 0usize;
            while prefix < frames {
                let pos = start_phase + prefix as f64 * ratio;
                debug_assert!(pos >= 0.0);
                let lo = pos as usize;
                if lo >= POLYPHASE_CENTER_TAP {
                    break;
                }
                let weights = interp_weights(pos - lo as f64);
                let tap = |k: usize| -> &[f32] {
                    let rel = lo as isize + k as isize - POLYPHASE_CENTER_TAP as isize;
                    if rel >= 0 {
                        let start = rel as usize * ch;
                        &queue[start..start + ch]
                    } else {
                        let tail_idx = tail_frames as isize + rel;
                        if tail_idx >= 0 {
                            let start = tail_idx as usize * ch;
                            &tail[start..start + ch]
                        } else {
                            // Hold the first frame across missing pre-roll taps so
                            // constant levels stay free of startup transients.
                            &queue[..ch]
                        }
                    }
                };
                let (s0, s1, s2, s3, s4, s5, s6, s7) = (
                    tap(0),
                    tap(1),
                    tap(2),
                    tap(3),
                    tap(4),
                    tap(5),
                    tap(6),
                    tap(7),
                );
                let dst = &mut out[prefix * ch..(prefix + 1) * ch];
                for c in 0..ch {
                    dst[c] = (((weights[0] * s0[c] + weights[1] * s1[c])
                        + (weights[2] * s2[c] + weights[4] * s4[c]))
                        + ((weights[5] * s5[c] + weights[6] * s6[c]) + weights[7] * s7[c]))
                        + weights[3] * s3[c];
                }
                prefix += 1;
            }

            // Branch-free contiguous interior (`lo >= POLYPHASE_CENTER_TAP`): all 8 taps lie
            // contiguously inside `queue`. Specialize common stereo (2ch) and 7.1 (8ch) layouts
            // so LLVM unrolls and vectorizes across channels with a single window bounds check.
            if ch == 2 {
                for (offset, dst) in out[prefix * 2..]
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .enumerate()
                {
                    let pos = start_phase + (prefix + offset) as f64 * ratio;
                    debug_assert!(pos >= 0.0);
                    let lo = pos as usize;
                    let w = interp_weights(pos - lo as f64);
                    let base = (lo - POLYPHASE_CENTER_TAP) * 2;
                    let q = &queue[base..base + POLYPHASE_TAPS * 2];
                    dst[0] = (((w[0] * q[0] + w[1] * q[2]) + (w[2] * q[4] + w[4] * q[8]))
                        + ((w[5] * q[10] + w[6] * q[12]) + w[7] * q[14]))
                        + w[3] * q[6];
                    dst[1] = (((w[0] * q[1] + w[1] * q[3]) + (w[2] * q[5] + w[4] * q[9]))
                        + ((w[5] * q[11] + w[6] * q[13]) + w[7] * q[15]))
                        + w[3] * q[7];
                }
            } else if ch == 8 {
                #[inline(always)]
                fn mix4<const HALF: usize>(
                    taps: &[[f32; 4]; POLYPHASE_TAPS * 2],
                    w: &[f32; POLYPHASE_TAPS],
                ) -> [f32; 4] {
                    let s01 = add4(mul4(taps[HALF], w[0]), mul4(taps[2 + HALF], w[1]));
                    let s24 = add4(mul4(taps[4 + HALF], w[2]), mul4(taps[8 + HALF], w[4]));
                    let s56 = add4(mul4(taps[10 + HALF], w[5]), mul4(taps[12 + HALF], w[6]));
                    let s567 = add4(s56, mul4(taps[14 + HALF], w[7]));
                    add4(add4(add4(s01, s24), s567), mul4(taps[6 + HALF], w[3]))
                }
                for (offset, dst) in out[prefix * 8..]
                    .as_chunks_mut::<8>()
                    .0
                    .iter_mut()
                    .enumerate()
                {
                    let pos = start_phase + (prefix + offset) as f64 * ratio;
                    debug_assert!(pos >= 0.0);
                    let lo = pos as usize;
                    let w = interp_weights(pos - lo as f64);
                    let base = (lo - POLYPHASE_CENTER_TAP) * 8;
                    let taps: &[[f32; 4]; POLYPHASE_TAPS * 2] = queue
                        [base..base + POLYPHASE_TAPS * 8]
                        .as_chunks::<4>()
                        .0
                        .try_into()
                        .expect("8-tap 8-channel window has 16 4-lane chunks");
                    let c0 = mix4::<0>(taps, &w);
                    let c1 = mix4::<1>(taps, &w);
                    dst[0..4].copy_from_slice(&c0);
                    dst[4..8].copy_from_slice(&c1);
                }
            } else {
                for (offset, dst) in out[prefix * ch..].chunks_exact_mut(ch).enumerate() {
                    let pos = start_phase + (prefix + offset) as f64 * ratio;
                    debug_assert!(pos >= 0.0);
                    let lo = pos as usize;
                    let weights = interp_weights(pos - lo as f64);
                    let base = (lo - POLYPHASE_CENTER_TAP) * ch;
                    let window = &queue[base..base + POLYPHASE_TAPS * ch];
                    let (s0, s1, s2, s3, s4, s5, s6, s7) = (
                        &window[0..ch],
                        &window[ch..2 * ch],
                        &window[2 * ch..3 * ch],
                        &window[3 * ch..4 * ch],
                        &window[4 * ch..5 * ch],
                        &window[5 * ch..6 * ch],
                        &window[6 * ch..7 * ch],
                        &window[7 * ch..8 * ch],
                    );
                    for c in 0..ch {
                        dst[c] = (((weights[0] * s0[c] + weights[1] * s1[c])
                            + (weights[2] * s2[c] + weights[4] * s4[c]))
                            + ((weights[5] * s5[c] + weights[6] * s6[c]) + weights[7] * s7[c]))
                            + weights[3] * s3[c];
                    }
                }
            }
        }
        let whole = consumed as usize;
        self.advance_tail(whole);
        self.phase = (consumed - whole as f64).max(0.0);
        self.queue.drain(..whole * ch);
        Some(ResampleRead {
            consumed_frames: whole,
            start_phase,
        })
    }
}
/// Audio the host lost before it reached the network. Windows keeps about
/// 22 ms of loopback audio (1056 frames at 48 kHz, on five endpoints of a
/// test PC including Steam Streaming Speakers) and drops a packet that
/// arrives while that is full, without an error; the next packet then starts
/// further on in the device's stream, skipping what it dropped. A datagram
/// Winsock refuses is dropped too. Neither left a trace in the log, so a
/// stalled sender could not be told from network loss.
///
/// Waiting longer than the buffer alone lost nothing: Windows delivers whole
/// 10 ms packets, so a read 23 to 27 ms after the last still found both in a
/// 22 ms buffer, and an endpoint with nothing playing delivers nothing to
/// lose. Counting those waits filled an idle host's log with warnings. Only
/// a skip counts, and only one a late read explains: away for more than
/// three-quarters of the buffer (giving headroom above a normal 10 ms period
/// plus OS timer jitter), and at least as long as the skip. Single sub-buffer
/// skips during the initial 250 ms startup settle window are ignored so WASAPI
/// startup priming does not raise a false `audio_loss` warning. The late read
/// itself still finds the packets that fit, in order; the skip shows on the
/// next packet, a read or two later (on the host, 40 ms stalls skipped
/// 18-28 ms there), so a late read explains skips for one buffer after it. A
/// skip with no late read before it is the endpoint falling quiet and starting
/// again.
#[derive(Default)]
pub struct HostLoss {
    late_reads: u32,
    lost: Duration,
    longest: Duration,
    buffer: Duration,
    unsent: u64,
    route_unavailable: u64,
    reported: Option<Instant>,
    /// A late read whose skip Windows has not delivered yet: its wait, and
    /// the time since.
    pending: Option<(Duration, Duration)>,
    /// Accumulated time observed across `read()` calls, used to suppress
    /// single sub-buffer WASAPI startup priming glitches during warmup.
    elapsed: Duration,
}
#[derive(Debug, PartialEq, Eq)]
pub struct HostLossReport {
    /// Reads that came so late that Windows had dropped audio.
    pub late_reads: u32,
    /// The audio Windows dropped before those reads.
    pub lost: Duration,
    /// The longest of their waits.
    pub longest: Duration,
    pub buffer: Duration,
    /// Audio datagrams Winsock refused due to socket/adapter pressure.
    pub unsent: u64,
    /// Audio datagrams dropped because no network route reached the client.
    pub route_unavailable: u64,
}
impl HostLossReport {
    pub fn message(&self) -> String {
        let ms = |d: Duration| d.as_secs_f64() * 1000.;
        // Counts and spans are bucketed once they grow: under sustained loss
        // the exact figures change every five-second report, and a warning
        // whose text never settles is logged and shown again and again. Small
        // values stay exact; the buckets are the same text for the same cause.
        let bucket = |n: u64| match n {
            0..=5 => n.to_string(),
            6..=20 => "6-20".to_owned(),
            21..=100 => "21-100".to_owned(),
            _ => "over 100".to_owned(),
        };
        let span = |d: Duration| {
            let value = ms(d);
            if value < 100. {
                format!("{value:.0} ms")
            } else if value < 500. {
                "100-500 ms".to_owned()
            } else if value < 1_000. {
                "0.5-1 s".to_owned()
            } else {
                "over 1 s".to_owned()
            }
        };
        let mut lost = Vec::new();
        let mut advice = Vec::new();
        if self.late_reads > 0 {
            lost.push(format!(
                "Windows dropped {} of captured sound because the audio sender read late {} (longest wait {}; Windows keeps {:.1} ms)",
                span(self.lost),
                {
                    let n = u64::from(self.late_reads);
                    format!("{} time{}", bucket(n), if n == 1 { "" } else { "s" })
                },
                {
                    let value = ms(self.longest);
                    if value < 100. {
                        format!("{value:.1} ms")
                    } else {
                        span(self.longest)
                    }
                },
                ms(self.buffer)
            ));
            advice.push("A late read means the host's audio thread was held up, by a busy CPU or the host itself, not by video bitrate or GPU load; if it repeats on an idle PC, report it with this log.");
        }
        if self.unsent > 0 {
            lost.push(format!(
                "the network adapter refused {} audio packet{}",
                bucket(self.unsent),
                if self.unsent == 1 { "" } else { "s" }
            ));
            advice.push("Refused packets mean the adapter's send queue was full: lower the video bitrate or check the network adapter and its driver.");
        }
        if self.route_unavailable > 0 {
            lost.push(format!(
                "the network route to the client was unavailable for {} audio packet{}",
                bucket(self.route_unavailable),
                if self.route_unavailable == 1 { "" } else { "s" }
            ));
            advice.push("No route means the Wi-Fi, hotspot, or network link to the client dropped; audio resumes once the connection returns.");
        }
        format!(
            "Audio lost on the host before sending: {}. You may hear short gaps. {}",
            lost.join("; "),
            advice.join(" ")
        )
    }
}
impl HostLoss {
    const EVERY: Duration = Duration::from_secs(5);
    /// Initial settle window after capture starts during which a sub-buffer
    /// WASAPI startup priming glitch (`skipped <= buffer`) is ignored rather
    /// than reported as host audio loss.
    const WARMUP: Duration = Duration::from_millis(250);
    /// A read `waited` after the previous one emptied a capture buffer
    /// holding `buffer`. `delivered` is None when Windows had no audio, else
    /// what it skipped before the audio it delivered. Returns whether a late
    /// read explains the skip and it counted.
    pub fn read(
        &mut self,
        waited: Duration,
        delivered: Option<Duration>,
        buffer: Duration,
    ) -> bool {
        self.elapsed = self.elapsed.saturating_add(waited);
        if buffer.is_zero() {
            self.pending = None;
            return false;
        }
        let pending = self.pending.take().and_then(|(wait, since)| {
            let since = since + waited;
            (since <= buffer).then_some((wait, since))
        });
        // An empty buffer did not overflow while the sender waited.
        let Some(skipped) = delivered else {
            self.pending = pending;
            return false;
        };
        // Normal 10 ms WASAPI periods with minor timer jitter easily exceed
        // `buffer / 2` (10-11 ms on a 20-22 ms buffer); require waiting past
        // three-quarters of the buffer before attributing a skip to a late read.
        let late = waited > buffer.saturating_mul(3) / 4;
        let explains = pending
            .map(|(wait, _)| wait)
            .into_iter()
            .chain(late.then_some(waited))
            .max();
        let Some(wait) = explains.filter(|wait| !skipped.is_zero() && skipped <= *wait) else {
            if late {
                self.pending = Some((waited, Duration::ZERO));
            } else {
                self.pending = pending;
            }
            return false;
        };
        if self.elapsed < Self::WARMUP && skipped <= buffer {
            return false;
        }
        self.late_reads += 1;
        self.lost += skipped;
        self.longest = self.longest.max(wait);
        self.buffer = buffer;
        true
    }
    pub fn unsent(&mut self) {
        self.unsent += 1;
    }
    pub fn route_unavailable(&mut self) {
        self.route_unavailable += 1;
    }
    /// What was lost since the last report, at most every five seconds.
    pub fn report(&mut self, now: Instant) -> Option<HostLossReport> {
        if (self.late_reads == 0 && self.unsent == 0 && self.route_unavailable == 0)
            || self
                .reported
                .is_some_and(|at| now.saturating_duration_since(at) < Self::EVERY)
        {
            return None;
        }
        let report = HostLossReport {
            late_reads: self.late_reads,
            lost: self.lost,
            longest: self.longest,
            buffer: self.buffer,
            unsent: self.unsent,
            route_unavailable: self.route_unavailable,
        };
        *self = Self {
            reported: Some(now),
            pending: self.pending,
            elapsed: self.elapsed,
            ..Self::default()
        };
        Some(report)
    }
}
/// The Windows speaker bits of Moonlight's channel order, FL FR FC LFE BL BR SL SR, then
/// 7.1.4's heights TFL TFR TBL TBR (`audio_ext::CHANNEL_MASK_714`).
const MOONLIGHT_SPEAKERS: [u32; 12] = [
    1, 2, 4, 8, 16, 32, 512, 1024, 0x1000, 0x4000, 0x8000, 0x20000,
];
/// The Windows speaker bit of each of an endpoint's channels, 0 for one
/// without a known position; a mask that doesn't match the channel count
/// means the standard order.
pub fn speakers(input_channels: usize, mask: u32) -> Vec<u32> {
    if mask.count_ones() as usize == input_channels {
        (0..32)
            .filter(|i| mask & (1 << i) != 0)
            .map(|i| 1 << i)
            .collect()
    } else {
        let standard = MOONLIGHT_SPEAKERS;
        if input_channels == 1 {
            vec![4]
        } else {
            (0..input_channels)
                .map(|i| standard.get(i).copied().unwrap_or(0))
                .collect()
        }
    }
}
/// Windows speaker mask -> Moonlight's FL, FR, FC, LFE, BL, BR, SL, SR order, and for 7.1.4
/// TFL, TFR, TBL, TBR after it. Each speaker the endpoint has goes to its own channel; a
/// 7.1.4 client of an endpoint without heights gets silent heights rather than an upmix
/// that would invent them. A client with fewer channels than a 7.1.4 endpoint gets each
/// height in the ear-level speaker below it at -3 dB.
pub fn mix_matrix(
    input_channels: usize,
    mask: u32,
    output_channels: usize,
) -> Result<Vec<Vec<f32>>> {
    if input_channels == 0 || input_channels > 32 || !matches!(output_channels, 2 | 6 | 8 | 12) {
        bail!("invalid speaker layout");
    }
    let speakers = speakers(input_channels, mask);
    let mut matrix = vec![vec![0.; input_channels]; output_channels];
    let index = |bit| speakers.iter().position(|v| *v == bit);
    if output_channels == 2 && input_channels > 2 {
        for (ch, side, rear) in [(0, 1, 16), (1, 2, 32)] {
            for (bit, gain) in [
                (side, 1.),
                (4, 0.70710677),
                (if ch == 0 { 0x40 } else { 0x80 }, 0.70710677),
                (rear, 0.70710677),
                (0x100, 0.70710677),
                (if ch == 0 { 512 } else { 1024 }, 0.70710677),
                (if ch == 0 { 0x1000 } else { 0x4000 }, 0.70710677),
                (if ch == 0 { 0x8000 } else { 0x20000 }, 0.70710677),
            ] {
                if let Some(i) = index(bit) {
                    matrix[ch][i] += gain;
                }
            }
            let sum: f32 = matrix[ch].iter().sum();
            if sum > 1. {
                for v in &mut matrix[ch] {
                    *v /= sum;
                }
            }
        }
    } else if input_channels == 1 && output_channels == 2 {
        matrix[0][0] = 1.;
        matrix[1][0] = 1.;
    } else {
        for (ch, bit) in MOONLIGHT_SPEAKERS
            .into_iter()
            .take(output_channels)
            .enumerate()
        {
            if output_channels == 6 && matches!(bit, 16 | 32) {
                // A 5.1 client has one surround pair. A shared virtual
                // sink may be 7.1 for another client, so fold both its back
                // and side channels into that pair instead of losing sides.
                let side = if bit == 16 { 512 } else { 1024 };
                let sources: Vec<_> = [index(bit), index(side)].into_iter().flatten().collect();
                let gain = 1. / sources.len().max(1) as f32;
                for i in sources {
                    matrix[ch][i] = gain;
                }
            } else if let Some(i) = index(bit) {
                matrix[ch][i] = 1.;
            }
        }
        // Fold endpoint speakers outside Moonlight's layout (front-of-center
        // L/R and back-center) into their nearest neighbors.
        if output_channels == 2 {
            for (bit, ch) in [(0x40, 0), (0x80, 1)] {
                if let Some(i) = index(bit) {
                    matrix[ch][i] += 0.70710677;
                }
            }
            if let Some(i) = index(0x100) {
                matrix[0][i] += 0.70710677;
                matrix[1][i] += 0.70710677;
            }
        } else {
            for (bit, side) in [(0x40, 0), (0x80, 1)] {
                if let Some(i) = index(bit) {
                    matrix[side][i] += 0.70710677;
                    matrix[2][i] += 0.70710677;
                }
            }
            if let Some(i) = index(0x100) {
                matrix[4][i] += 0.70710677;
                matrix[5][i] += 0.70710677;
            }
        }
        if output_channels < 12 {
            // A client without heights hears them from the speaker below
            // each at -3 dB, as stereo does, rather than not at all.
            for (height, below) in [(0x1000, 0), (0x4000, 1), (0x8000, 4), (0x20000, 5)] {
                // Stereo has no back pair: its left and right take the back heights.
                let below = if below < output_channels {
                    below
                } else {
                    below - 4
                };
                if let Some(i) = index(height) {
                    matrix[below][i] += 0.70710677;
                }
            }
        }
        // One factor for every row, so nothing clips and the bed keeps
        // its balance: the center stays as loud as the fronts.
        let peak = matrix
            .iter()
            .map(|row| row.iter().sum::<f32>())
            .fold(0., f32::max);
        if peak > 1. {
            for v in matrix.iter_mut().flatten() {
                *v /= peak;
            }
        }
    }
    Ok(matrix)
}

/// Whether `matrix` copies each input channel to its own output, a square
/// matrix of a one on the diagonal and zeros elsewhere. A capture with such a
/// matrix needs no mix: its samples can go straight to the queue, already
/// clamped by their conversion.
pub fn mix_is_identity(matrix: &[Vec<f32>]) -> bool {
    let width = matrix.first().map_or(0, Vec::len);
    matrix.len() == width
        && matrix.iter().enumerate().all(|(dest, row)| {
            row.len() == width
                && row.iter().enumerate().all(|(source, &gain)| {
                    (source == dest && gain == 1.) || (source != dest && gain == 0.)
                })
        })
}
#[cfg(test)]
mod tests;

#[cfg(test)]
mod drift_tests {
    use super::*;

    #[test]
    fn resampler_drift_ppm_is_clamped_and_pi_loop_converges() {
        let mut r = Resampler::new(48_000, 2).unwrap();
        r.set_drift_ppm(5_000.0);
        assert_eq!(r.drift_ppm(), MAX_DRIFT_PPM);
        r.set_drift_ppm(-5_000.0);
        assert_eq!(r.drift_ppm(), -MAX_DRIFT_PPM);
        r.set_drift_ppm(f64::NAN);
        assert_eq!(r.drift_ppm(), 0.0);
        r.reset();

        // Simulate an input clock running +100 ppm fast (48004.8 Hz vs 48000 Hz output)
        // for 20 seconds in 5 ms (240-frame) ticks; PI trim converges near +100 ppm and
        // holds queue depth steady around target_ms without ever hitting bound/cap trims.
        let target_ms = 20;
        let mut acc = 0.0f64;
        let mut out = Vec::new();
        let mut max_queued = 0usize;
        let mut min_queued = usize::MAX;
        for _ in 0..target_ms * 48 {
            r.push(&[0.25, -0.25]);
        }
        for tick in 0..4_000 {
            acc += 240.0 * (1.0 + 100e-6);
            let push_frames = acc.floor() as usize;
            acc -= push_frames as f64;
            for _ in 0..push_frames {
                assert_eq!(r.push(&[0.25, -0.25]), 0);
            }
            if r.read_into(240, &mut out) {
                assert_eq!(out.len(), 480);
            }
            if tick % 20 == 0 {
                r.update_drift(target_ms);
            }
            assert!(r.drift_ppm().abs() <= MAX_DRIFT_PPM);
            if tick > 1_000 {
                let q = r.queued();
                max_queued = max_queued.max(q);
                min_queued = min_queued.min(q);
            }
        }
        assert!(
            (min_queued..=max_queued).contains(&((target_ms as usize * 48) - 240))
                || max_queued < 48 * 35,
            "queue drifted too far: min={min_queued} max={max_queued}"
        );
        assert!(
            max_queued < 48 * 40 && min_queued > 48 * 5,
            "PI loop should keep queue bounded near target: min={min_queued} max={max_queued}"
        );
        assert!(
            r.drift_ppm() > 20.0 && r.drift_ppm() <= MAX_DRIFT_PPM,
            "expected positive drift trim, got {} ppm",
            r.drift_ppm()
        );
    }

    #[test]
    fn step_drift_stays_zero_when_bounded_and_trims_sustained_skew() {
        let mut steady = Resampler::new(48_000, 2).unwrap();
        steady.preallocate_drift_table();
        assert!(steady.polyphase.is_some());
        let mut out = Vec::new();
        for _ in 0..100 {
            steady.push_slice_clamped(&vec![0.1; 480 * 2]);
            assert!(steady.read_into(240, &mut out));
            steady.step_drift(10);
            assert!(steady.read_into(240, &mut out));
            steady.step_drift(10);
        }
        assert_eq!(steady.drift_ppm(), 0.0);

        let mut skewed = Resampler::new(48_000, 2).unwrap();
        skewed.preallocate_drift_table();
        let mut acc = 0.0f64;
        let mut dropped = 0usize;
        // Pre-fill at target (10 ms = 480 frames).
        skewed.push_slice_clamped(&vec![0.2; 480 * 2]);
        for _ in 0..4_000 {
            acc += 240.0 * (1.0 + 100e-6);
            let push_frames = acc.floor() as usize;
            acc -= push_frames as f64;
            skewed.push_slice_clamped(&vec![0.2; push_frames * 2]);
            dropped += skewed.bound(30, 10);
            if skewed.read_into(240, &mut out) {
                skewed.step_drift(10);
            }
        }
        assert_eq!(
            dropped, 0,
            "PI step_drift must absorb +100 ppm skew without hard drops"
        );
        assert!(
            skewed.drift_ppm() > 20.0 && skewed.drift_ppm() <= MAX_DRIFT_PPM,
            "expected positive drift trim, got {} ppm",
            skewed.drift_ppm()
        );
    }

    #[test]
    fn resampler_trim_crossfades_from_last_discarded_frame_and_preserves_phase() {
        // Constant DC 1.0 must stay at 1.0 across a trim (no dip to zero silence).
        let mut dc = Resampler::new(48_000, 2).unwrap();
        for _ in 0..48 * 60 {
            dc.push(&[1.0, -0.75]);
        }
        assert_eq!(dc.bound(40, 20), 48 * 40);
        let out = dc.read(48 * 20).unwrap();
        assert!(out.chunks(2).all(|f| (f[0] - 1.0).abs() < 1e-6));
        assert!(out.chunks(2).all(|f| (f[1] + 0.75).abs() < 1e-6));

        // Non-zero fractional phase and polyphase tail remain preserved across a trim,
        // and the crossfade bridges smoothly from the last discarded frame with no click.
        let mut r = Resampler::new(44_100, 2).unwrap();
        let mut out = Vec::new();
        for i in 0..4410 {
            let s = (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 44_100.0).sin() as f32 * 0.8;
            r.push(&[s, s]);
        }
        assert!(r.read_into(240, &mut out));
        let phase_before = r.phase;
        assert!(phase_before > 0.0);
        let dropped = r.bound(60, 30);
        assert!(dropped > 0);
        assert_eq!(r.phase, phase_before, "trim must preserve fractional phase");
        assert_eq!(
            r.tail.len(),
            POLYPHASE_CENTER_TAP * 2,
            "trim must preserve populated polyphase tail"
        );
        let last_discarded = r.last_discarded[0];
        let after = r.read(240).unwrap();
        // First output sample stays close to the discarded boundary (never dips to 0 unless signal was 0).
        let max_step = after
            .chunks(2)
            .map(|f| f[0])
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(
            max_step < 0.25,
            "trim boundary must stay glitch-free: last_discarded={last_discarded} max_step={max_step}"
        );
    }

    #[test]
    fn fast_path_advances_polyphase_tail_for_glitch_free_drift_engagement() {
        let mut r = Resampler::new(48_000, 2).unwrap();
        r.preallocate_drift_table();
        let mut input = Vec::with_capacity(960 * 2);
        for i in 0..960 {
            let s = (2.0 * std::f64::consts::PI * 1_000.0 * i as f64 / 48_000.0).sin() as f32 * 0.8;
            input.push(s);
            input.push(-s);
        }
        r.push_slice_clamped(&input);

        // Read two 240-frame packets on the 1:1 fast path (`drift_ppm == 0.0`).
        let mut out = Vec::new();
        assert!(r.read_into(240, &mut out));
        assert!(r.read_into(240, &mut out));
        let last_fast_sample = out[out.len() - 2];
        assert_eq!(
            r.tail.len(),
            POLYPHASE_CENTER_TAP * 2,
            "1:1 fast path must keep polyphase tail populated"
        );
        // The tail must hold frames 477, 478, 479 (the last 3 consumed frames).
        assert_eq!(
            r.tail.as_slice(),
            &input[(480 - POLYPHASE_CENTER_TAP) * 2..480 * 2]
        );

        // Engage drift correction: the first polyphase frames must seamlessly continue the sine
        // wave without a startup discontinuity or stale-tail click.
        r.set_drift_ppm(150.0);
        let mut after = Vec::new();
        assert!(r.read_into(240, &mut after));
        let natural_step = (2.0 * std::f64::consts::PI * 1_000.0 / 48_000.0) as f32 * 0.8;
        let boundary_step = (after[0] - last_fast_sample).abs();
        assert!(
            boundary_step <= natural_step * 1.15,
            "drift engagement boundary clicked: step={boundary_step} natural={natural_step}"
        );
        let max_early_step = after[..32]
            .chunks(2)
            .map(|f| f[0])
            .collect::<Vec<_>>()
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(
            max_early_step <= natural_step * 1.15,
            "early post-engagement frames clicked: max_step={max_early_step} natural={natural_step}"
        );
    }

    #[test]
    fn vectorized_polyphase_matches_scalar_reference_within_one_ulp() {
        let scalar_reference = |queue: &[f32],
                                tail: &[f32],
                                table: &[[f32; POLYPHASE_TAPS]; POLYPHASE_PHASES + 1],
                                phase: f64,
                                ratio: f64,
                                channels: usize,
                                frames: usize|
         -> Vec<f32> {
            let tail_frames = tail.len() / channels;
            let mut out = Vec::with_capacity(frames * channels);
            for i in 0..frames {
                let pos = phase + i as f64 * ratio;
                let lo = pos.floor() as usize;
                let frac = pos.fract();
                let scaled = frac * POLYPHASE_PHASES as f64;
                let p0 = (scaled.floor() as usize).min(POLYPHASE_PHASES);
                let p1 = (p0 + 1).min(POLYPHASE_PHASES);
                let blend = (scaled - p0 as f64) as f32;
                let w0 = &table[p0];
                let w1 = &table[p1];
                let mut weights = [0f32; POLYPHASE_TAPS];
                for k in 0..POLYPHASE_TAPS {
                    weights[k] = w0[k] + (w1[k] - w0[k]) * blend;
                }
                for ch in 0..channels {
                    let sample = |rel: isize| -> f32 {
                        if rel >= 0 {
                            queue[rel as usize * channels + ch]
                        } else {
                            let tail_idx = tail_frames as isize + rel;
                            if tail_idx >= 0 {
                                tail[tail_idx as usize * channels + ch]
                            } else {
                                queue[ch]
                            }
                        }
                    };
                    let center = sample(lo as isize);
                    let mut acc = center;
                    for (k, &weight) in weights.iter().enumerate() {
                        if k != POLYPHASE_CENTER_TAP {
                            let rel = lo as isize + k as isize - POLYPHASE_CENTER_TAP as isize;
                            acc += weight * (sample(rel) - center);
                        }
                    }
                    out.push(acc);
                }
            }
            out
        };

        for channels in [2usize, 6, 8, 12] {
            for (in_rate, out_rate, drift_ppm) in [
                (44_100u32, 48_000u32, 0.0f64),
                (48_000, 48_000, 125.0),
                (96_000, 48_000, -50.0),
                (192_000, 48_000, 0.0),
                (48_000, 96_000, 0.0),
                (48_000, 176_400, 0.0),
            ] {
                let mut r = Resampler::with_output_rate(in_rate, out_rate, channels).unwrap();
                if drift_ppm != 0.0 {
                    r.set_drift_ppm(drift_ppm);
                }
                let total_in = (in_rate as usize / 20).max(600);
                let mut input = Vec::with_capacity(total_in * channels);
                for f in 0..total_in {
                    for ch in 0..channels {
                        let v = ((f * 17 + ch * 11) as f32 * 0.043).sin() * 0.75;
                        input.push(v);
                    }
                }
                // Feed with wraparound so `make_contiguous` is exercised on a split ring buffer.
                r.push_slice_clamped(&input[..320 * channels]);
                let mut scratch = Vec::new();
                assert!(r.read_into(32, &mut scratch));
                r.push_slice_clamped(&input[320 * channels..]);

                let mut queue_snapshot = r.queue.clone();
                let queue_slice = queue_snapshot.make_contiguous();
                let tail_snapshot = r.tail.clone();
                let phase_before = r.phase;
                let ratio = (f64::from(in_rate) / f64::from(out_rate)) * (1.0 + drift_ppm * 1e-6);
                let table = build_polyphase_rows(in_rate, out_rate);

                let read_frames = 128;
                let expected = scalar_reference(
                    queue_slice,
                    &tail_snapshot,
                    &table,
                    phase_before,
                    ratio,
                    channels,
                    read_frames,
                );
                assert!(r.read_into(read_frames, &mut scratch));
                assert_eq!(scratch.len(), expected.len());
                let max_err = scratch
                    .iter()
                    .zip(&expected)
                    .map(|(a, b)| (a - b).abs())
                    .fold(0.0f32, f32::max);
                // Within <= 2 ULP at amplitude <= 1.0 (f32::EPSILON = 1.19e-7).
                assert!(
                    max_err <= 2.0 * f32::EPSILON,
                    "{in_rate}->{out_rate} Hz ({drift_ppm} ppm) {channels}ch max_err={max_err}"
                );
            }
        }
    }

    #[test]
    fn read_into_tracked_reports_exact_consumed_frames_and_phase_under_drift() {
        let block = vec![0.25f32; 240 * 2];
        let mut out = Vec::new();

        // Fast path (0 ppm, 0 phase) consumes exact output frames with phase 0.0.
        let mut fast = Resampler::new(48_000, 2).unwrap();
        fast.preallocate_drift_table();
        assert_eq!(fast.read_into_tracked(240, &mut out), None);
        assert!(out.is_empty());
        fast.push_slice_clamped(&block);
        assert_eq!(
            fast.read_into_tracked(240, &mut out),
            Some(ResampleRead {
                consumed_frames: 240,
                start_phase: 0.0,
            })
        );
        assert_eq!(fast.queued(), 0);
        assert_eq!(fast.phase(), 0.0);

        // Positive (+200 ppm) and negative (-200 ppm) drift across 250 consecutive 240-frame reads.
        for (ppm, expect_consumed) in [(200.0f64, 241usize), (-200.0f64, 239usize)] {
            let mut r = Resampler::new(48_000, 2).unwrap();
            r.preallocate_drift_table();
            r.set_drift_ppm(ppm);
            // Seed 30 ms so polyphase lookahead is always satisfied.
            for _ in 0..6 {
                r.push_slice_clamped(&block);
            }
            let mut total_consumed = 0usize;
            let mut saw_step = false;
            for i in 0..250usize {
                let before_q = r.queued();
                let before_phase = r.phase();
                let tracked = r
                    .read_into_tracked(240, &mut out)
                    .expect("seeded queue must satisfy drifted read");
                let after_q = r.queued();
                assert_eq!(out.len(), 240 * 2);
                assert_eq!(
                    before_q - after_q,
                    tracked.consumed_frames,
                    "ppm={ppm} read={i}: consumed_frames must match exact queue delta"
                );
                assert_eq!(tracked.start_phase, before_phase);
                assert!((0.0..1.0).contains(&tracked.start_phase));
                assert!((239..=241).contains(&tracked.consumed_frames));
                if tracked.consumed_frames == expect_consumed {
                    saw_step = true;
                }
                total_consumed += tracked.consumed_frames;
                r.push_slice_clamped(&block);
            }
            assert!(
                saw_step,
                "ppm={ppm}: expected at least one {expect_consumed}-frame read over 250 blocks"
            );
            let expected_cursor = 250.0 * 240.0 * (1.0 + ppm * 1e-6);
            let actual_cursor = total_consumed as f64 + r.phase();
            assert!(
                (actual_cursor - expected_cursor).abs() < 1e-9,
                "ppm={ppm}: cursor mismatch actual={actual_cursor} expected={expected_cursor}"
            );

            // Backlog trim while drifted preserves phase and exact accounting.
            for _ in 0..10 {
                r.push_slice_clamped(&block);
            }
            let before_bound = r.queued();
            let phase_before_bound = r.phase();
            let trimmed = r.bound(50, 30);
            assert!(trimmed > 0);
            assert_eq!(r.phase(), phase_before_bound);
            let tracked = r.read_into_tracked(240, &mut out).unwrap();
            assert_eq!(tracked.start_phase, phase_before_bound);
            assert_eq!(before_bound - trimmed - tracked.consumed_frames, r.queued());
        }
    }
}
