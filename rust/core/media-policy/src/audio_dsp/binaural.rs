//! Headphone surround: renders Moonlight's 8 channels (FL, FR, FC, LFE, BL,
//! BR, SL, SR) to binaural stereo with one HRIR pair per speaker. Direct-form
//! FIR, so the first output sample of an impulse is its first tap: no samples
//! of delay beyond the filters' own time of arrival.
use super::hrir::{self, TAPS};
use anyhow::Result;

/// Moonlight's channel slots and their Windows speaker bits.
pub const SLOTS: [u32; 8] = [1, 2, 4, 8, 16, 32, 512, 1024];
const LFE: usize = 3;
/// LFE goes to both ears at -6 dB, unfiltered.
const LFE_GAIN: f32 = 0.5;
const SURROUND: u32 = 16 | 32 | 512 | 1024;
/// Frames rendered per register block.
const BLOCK: usize = 16;
/// Scaled taps below this are 0: the HRIRs' fade-out leaves ~1e-37 in the
/// last tap, and that times a normal sample is subnormal (slow on CPUs
/// without flush-to-zero). 1e-20 is ~-400 dB, far below any audible tap.
const TAP_FLOOR: f32 = 1e-20;

/// How a source endpoint lands in the 8 capture channels.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    /// Which slots the source fills.
    pub present: [bool; 8],
    /// Today's stereo downmix of the source, as weights of the 8 slots:
    /// applied to the 8-channel capture it gives what 2-channel capture gives.
    pub downmix: [[f32; 8]; 2],
    /// Squared Euclidean norm of each 8-channel capture row (`||row||^2`),
    /// weighting uncorrelated source energy per slot when height channels are
    /// folded and attenuated into the 8-channel capture matrix.
    slot_energy: [f32; 8],
}

impl Layout {
    pub fn new(source_channels: usize, mask: u32) -> Result<Self> {
        let stereo = crate::audio::mix_matrix(source_channels, mask, 2)?;
        let eight = crate::audio::mix_matrix(source_channels, mask, 8)?;
        let mut layout = Self {
            present: [false; 8],
            downmix: [[0.; 8]; 2],
            slot_energy: [0.; 8],
        };
        for (slot, row) in eight.iter().enumerate() {
            let norm2: f32 = row.iter().map(|v| v * v).sum();
            layout.present[slot] = norm2 > 0.;
            layout.slot_energy[slot] = norm2;
            if norm2 > 0. {
                for (downmix, ear) in layout.downmix.iter_mut().zip(&stereo) {
                    downmix[slot] = row.iter().zip(ear).map(|(a, b)| a * b).sum::<f32>() / norm2;
                }
            }
        }
        Ok(layout)
    }

    /// Whether there is anything to place around the listener: an endpoint
    /// without surround speakers keeps today's downmix.
    pub fn surround(&self) -> bool {
        SLOTS
            .iter()
            .zip(self.present)
            .any(|(bit, present)| present && bit & SURROUND != 0)
    }

    /// The direction of each slot's filters, `None` for LFE and absent ones.
    /// 7.1 puts the sides at 90 and the backs at 135 degrees; a 5.1 source's
    /// surround pair, whichever slots it uses, sits at 110.
    pub fn directions(&self) -> [Option<i16>; 8] {
        let both = self.present[4..8].iter().all(|p| *p);
        let azimuths = [
            30,
            -30,
            0,
            0,
            if both { 135 } else { 110 },
            if both { -135 } else { -110 },
            if both { 90 } else { 110 },
            if both { -90 } else { -110 },
        ];
        std::array::from_fn(|slot| (self.present[slot] && slot != LFE).then_some(azimuths[slot]))
    }

    /// The gain that makes uncorrelated noise in every present slot as loud
    /// through the HRIRs as through the downmix.
    pub fn level(&self) -> f32 {
        let downmix: f32 = (0..8)
            .filter(|slot| self.present[*slot])
            .map(|slot| {
                (self.downmix[0][slot].powi(2) + self.downmix[1][slot].powi(2))
                    * self.slot_energy[slot]
            })
            .sum();
        let mut binaural: f32 = self
            .directions()
            .iter()
            .enumerate()
            .filter_map(|(slot, azimuth)| {
                let azimuth = (*azimuth)?;
                let energy: f32 = hrir::pair(azimuth)
                    .iter()
                    .map(|h| h.iter().map(|v| v * v).sum::<f32>())
                    .sum();
                Some(energy * self.slot_energy[slot])
            })
            .sum();
        if self.present[LFE] {
            binaural += 2. * LFE_GAIN * LFE_GAIN * self.slot_energy[LFE];
        }
        if binaural == 0. {
            return 1.;
        }
        (downmix / binaural).sqrt()
    }
}

#[inline]
fn flush_tap(v: f32) -> f32 {
    if v.abs() < TAP_FLOOR { 0. } else { v }
}

fn build_taps(pair: &hrir::Pair, level: f32) -> Box<[[f32; TAPS]; 2]> {
    let mut taps = Box::new([[0.; TAPS]; 2]);
    for (ear, h) in taps.iter_mut().enumerate() {
        for (tap, v) in h.iter_mut().zip(pair[ear].iter().rev()) {
            *tap = flush_tap(v * level);
        }
    }
    taps
}

struct Speaker {
    slot: usize,
    /// Both ears' filters, time-reversed and scaled by the level.
    taps: Box<[[f32; TAPS]; 2]>,
    /// The last `TAPS - 1` samples, then the packet's.
    line: Vec<f32>,
}

/// A symmetric `(+az, -az)` speaker pair rendered with Mid/Side FIR
/// decomposition: `y_L = h_mid * (x_L + x_R) + h_side * (x_L - x_R)` and
/// `y_R = h_mid * (x_L + x_R) - h_side * (x_L - x_R)`, halving the 256-tap
/// convolutions from 4 per pair to 2.
struct SymmetricPair {
    slot_l: usize,
    slot_r: usize,
    /// `0.5 * (h_near + h_far)` and `0.5 * (h_near - h_far)`, time-reversed and scaled.
    taps_mid: Box<[f32; TAPS]>,
    taps_side: Box<[f32; TAPS]>,
    /// Direct near/far filters used when only one side of the pair is non-zero
    /// (same 2-filter cost, bit-exact single-channel impulse response).
    taps_near: Box<[f32; TAPS]>,
    taps_far: Box<[f32; TAPS]>,
    line_mid: Vec<f32>,
    line_side: Vec<f32>,
    left_tail: usize,
    right_tail: usize,
}

impl SymmetricPair {
    fn new(slot_l: usize, slot_r: usize, azimuth: i16, level: f32) -> Self {
        let pair = hrir::pair(azimuth);
        let mut taps_near = Box::new([0.; TAPS]);
        let mut taps_far = Box::new([0.; TAPS]);
        let mut taps_mid = Box::new([0.; TAPS]);
        let mut taps_side = Box::new([0.; TAPS]);
        for k in 0..TAPS {
            let near = flush_tap(pair[0][TAPS - 1 - k] * level);
            let far = flush_tap(pair[1][TAPS - 1 - k] * level);
            taps_near[k] = near;
            taps_far[k] = far;
            taps_mid[k] = flush_tap(0.5 * (near + far));
            taps_side[k] = flush_tap(0.5 * (near - far));
        }
        Self {
            slot_l,
            slot_r,
            taps_mid,
            taps_side,
            taps_near,
            taps_far,
            line_mid: vec![0.; TAPS - 1],
            line_side: vec![0.; TAPS - 1],
            left_tail: 0,
            right_tail: 0,
        }
    }

    fn feed(&mut self, input: &[f32]) -> (bool, bool) {
        let frames = input.len() / 8;
        let base = TAPS - 1;
        // Allocate one extra trailing pad float so the 80-frame AVX-512 `valignd` window
        // can load 16 floats at `base = 240` (`start + 320..start + 336`) for the final block.
        self.line_mid.resize(base + frames + 1, 0.);
        self.line_side.resize(base + frames + 1, 0.);
        let mid_dst = &mut self.line_mid[base..base + frames];
        let side_dst = &mut self.line_side[base..base + frames];
        let slot_l = self.slot_l;
        let slot_r = self.slot_r;
        let mut last_l = usize::MAX;
        let mut last_r = usize::MAX;
        for (i, ((frame, dst_m), dst_s)) in input
            .as_chunks::<8>()
            .0
            .iter()
            .zip(mid_dst.iter_mut())
            .zip(side_dst.iter_mut())
            .enumerate()
        {
            let l = frame[slot_l];
            let r = frame[slot_r];
            if l != 0. {
                last_l = i;
            }
            if r != 0. {
                last_r = i;
            }
            *dst_m = l + r;
            *dst_s = l - r;
        }
        let active_l = self.left_tail > 0 || last_l != usize::MAX;
        let active_r = self.right_tail > 0 || last_r != usize::MAX;
        self.left_tail = if last_l != usize::MAX {
            (TAPS - 1).saturating_sub(frames - 1 - last_l)
        } else {
            self.left_tail.saturating_sub(frames)
        };
        self.right_tail = if last_r != usize::MAX {
            (TAPS - 1).saturating_sub(frames - 1 - last_r)
        } else {
            self.right_tail.saturating_sub(frames)
        };
        (active_l, active_r)
    }

    fn shift_history(&mut self, frames: usize) {
        let keep = TAPS - 1;
        self.line_mid.copy_within(frames..frames + keep, 0);
        self.line_mid.truncate(keep);
        self.line_side.copy_within(frames..frames + keep, 0);
        self.line_side.truncate(keep);
    }

    fn render(&mut self, input: &[f32], left: &mut [f32], right: &mut [f32]) {
        let frames = input.len() / 8;
        let (active_l, active_r) = self.feed(input);
        match (active_l, active_r) {
            (false, false) => {}
            (true, false) => {
                convolve_dual(
                    &self.line_mid,
                    &self.taps_near,
                    &self.taps_far,
                    frames,
                    left,
                    right,
                );
            }
            (false, true) => {
                convolve_dual(
                    &self.line_mid,
                    &self.taps_far,
                    &self.taps_near,
                    frames,
                    left,
                    right,
                );
            }
            (true, true) => {
                convolve_mid_side(
                    &self.line_mid,
                    &self.line_side,
                    &self.taps_mid,
                    &self.taps_side,
                    frames,
                    left,
                    right,
                );
            }
        }
        self.shift_history(frames);
    }

    fn listen(&mut self, input: &[f32]) {
        let frames = input.len() / 8;
        let _ = self.feed(input);
        self.shift_history(frames);
    }
}

/// Center (`0°`) speaker: left and right HRIRs are identical, so one 256-tap
/// convolution feeds both ears.
struct CenterSpeaker {
    slot: usize,
    taps: Box<[f32; TAPS]>,
    line: Vec<f32>,
    tail: usize,
}

impl CenterSpeaker {
    fn new(slot: usize, level: f32) -> Self {
        let pair = hrir::pair(0);
        debug_assert_eq!(pair[0], pair[1]);
        let mut taps = Box::new([0.; TAPS]);
        for (tap, v) in taps.iter_mut().zip(pair[0].iter().rev()) {
            *tap = flush_tap(v * level);
        }
        Self {
            slot,
            taps,
            line: vec![0.; TAPS - 1],
            tail: 0,
        }
    }

    fn feed(&mut self, input: &[f32]) -> bool {
        let frames = input.len() / 8;
        let base = TAPS - 1;
        self.line.resize(base + frames + 1, 0.);
        let dst = &mut self.line[base..base + frames];
        let slot = self.slot;
        let mut last = usize::MAX;
        for (i, (frame, out)) in input
            .as_chunks::<8>()
            .0
            .iter()
            .zip(dst.iter_mut())
            .enumerate()
        {
            let x = frame[slot];
            if x != 0. {
                last = i;
            }
            *out = x;
        }
        let active = self.tail > 0 || last != usize::MAX;
        self.tail = if last != usize::MAX {
            (TAPS - 1).saturating_sub(frames - 1 - last)
        } else {
            self.tail.saturating_sub(frames)
        };
        active
    }

    fn shift_history(&mut self, frames: usize) {
        let keep = TAPS - 1;
        self.line.copy_within(frames..frames + keep, 0);
        self.line.truncate(keep);
    }

    fn render(&mut self, input: &[f32], left: &mut [f32], right: &mut [f32]) {
        let frames = input.len() / 8;
        if self.feed(input) {
            convolve_mono(&self.line, &self.taps, frames, left, right);
        }
        self.shift_history(frames);
    }

    fn listen(&mut self, input: &[f32]) {
        let frames = input.len() / 8;
        let _ = self.feed(input);
        self.shift_history(frames);
    }
}

fn convolve_mid_side(
    line_mid: &[f32],
    line_side: &[f32],
    taps_mid: &[f32; TAPS],
    taps_side: &[f32; TAPS],
    frames: usize,
    left: &mut [f32],
    right: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx512f") {
            // SAFETY: AVX-512F detected at runtime; slices satisfy length invariants.
            unsafe {
                convolve_mid_side_avx512(
                    line_mid, line_side, taps_mid, taps_side, frames, left, right,
                );
            }
            return;
        }
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            // SAFETY: AVX2 and FMA detected at runtime; slices satisfy length invariants.
            unsafe {
                convolve_mid_side_avx2(
                    line_mid, line_side, taps_mid, taps_side, frames, left, right,
                );
            }
            return;
        }
    }
    convolve_mid_side_scalar(
        line_mid, line_side, taps_mid, taps_side, frames, left, right,
    );
}

fn convolve_mid_side_scalar(
    line_mid: &[f32],
    line_side: &[f32],
    taps_mid: &[f32; TAPS],
    taps_side: &[f32; TAPS],
    frames: usize,
    left: &mut [f32],
    right: &mut [f32],
) {
    let blocks = frames / BLOCK * BLOCK;
    for start in (0..blocks).step_by(BLOCK) {
        let (mut m, mut s) = ([0f32; BLOCK], [0f32; BLOCK]);
        for (tap, (&hm, &hs)) in taps_mid.iter().zip(taps_side.iter()).enumerate() {
            let xm: &[f32; BLOCK] = line_mid[start + tap..start + tap + BLOCK]
                .try_into()
                .unwrap();
            let xs: &[f32; BLOCK] = line_side[start + tap..start + tap + BLOCK]
                .try_into()
                .unwrap();
            for (((a, b), xm), xs) in m.iter_mut().zip(s.iter_mut()).zip(xm).zip(xs) {
                *a += hm * xm;
                *b += hs * xs;
            }
        }
        for (((y, z), a), b) in left[start..start + BLOCK]
            .iter_mut()
            .zip(&mut right[start..start + BLOCK])
            .zip(m)
            .zip(s)
        {
            *y += a + b;
            *z += a - b;
        }
    }
    for n in blocks..frames {
        let wm = &line_mid[n..n + TAPS];
        let ws = &line_side[n..n + TAPS];
        let m: f32 = taps_mid.iter().zip(wm).map(|(h, x)| h * x).sum();
        let s: f32 = taps_side.iter().zip(ws).map(|(h, x)| h * x).sum();
        left[n] += m + s;
        right[n] += m - s;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn convolve_mid_side_avx2(
    line_mid: &[f32],
    line_side: &[f32],
    taps_mid: &[f32; TAPS],
    taps_side: &[f32; TAPS],
    frames: usize,
    left: &mut [f32],
    right: &mut [f32],
) {
    use std::arch::x86_64::*;
    assert!(line_mid.len() >= frames + TAPS - 1 && line_side.len() >= frames + TAPS - 1);
    assert!(left.len() >= frames && right.len() >= frames);
    let lm = line_mid.as_ptr();
    let ls = line_side.as_ptr();
    let l_ptr = left.as_mut_ptr();
    let r_ptr = right.as_mut_ptr();
    let mut start = 0usize;
    // SAFETY: Caller verified AVX2+FMA; assertions above guarantee `line_mid/line_side` hold
    // `frames + TAPS - 1` floats and `left/right` hold `frames` floats.
    unsafe {
        while start + 16 <= frames {
            let mut m0 = _mm256_setzero_ps();
            let mut m1 = _mm256_setzero_ps();
            let mut s0 = _mm256_setzero_ps();
            let mut s1 = _mm256_setzero_ps();
            for tap in 0..TAPS {
                let hm = _mm256_set1_ps(*taps_mid.get_unchecked(tap));
                let hs = _mm256_set1_ps(*taps_side.get_unchecked(tap));
                let off = start + tap;
                m0 = _mm256_fmadd_ps(hm, _mm256_loadu_ps(lm.add(off)), m0);
                m1 = _mm256_fmadd_ps(hm, _mm256_loadu_ps(lm.add(off + 8)), m1);
                s0 = _mm256_fmadd_ps(hs, _mm256_loadu_ps(ls.add(off)), s0);
                s1 = _mm256_fmadd_ps(hs, _mm256_loadu_ps(ls.add(off + 8)), s1);
            }
            let yl0 = _mm256_add_ps(_mm256_loadu_ps(l_ptr.add(start)), _mm256_add_ps(m0, s0));
            let yl1 = _mm256_add_ps(_mm256_loadu_ps(l_ptr.add(start + 8)), _mm256_add_ps(m1, s1));
            let yr0 = _mm256_add_ps(_mm256_loadu_ps(r_ptr.add(start)), _mm256_sub_ps(m0, s0));
            let yr1 = _mm256_add_ps(_mm256_loadu_ps(r_ptr.add(start + 8)), _mm256_sub_ps(m1, s1));
            _mm256_storeu_ps(l_ptr.add(start), yl0);
            _mm256_storeu_ps(l_ptr.add(start + 8), yl1);
            _mm256_storeu_ps(r_ptr.add(start), yr0);
            _mm256_storeu_ps(r_ptr.add(start + 8), yr1);
            start += 16;
        }
        if start + 8 <= frames {
            let mut m0 = _mm256_setzero_ps();
            let mut s0 = _mm256_setzero_ps();
            for tap in 0..TAPS {
                let hm = _mm256_set1_ps(*taps_mid.get_unchecked(tap));
                let hs = _mm256_set1_ps(*taps_side.get_unchecked(tap));
                let off = start + tap;
                m0 = _mm256_fmadd_ps(hm, _mm256_loadu_ps(lm.add(off)), m0);
                s0 = _mm256_fmadd_ps(hs, _mm256_loadu_ps(ls.add(off)), s0);
            }
            let yl0 = _mm256_add_ps(_mm256_loadu_ps(l_ptr.add(start)), _mm256_add_ps(m0, s0));
            let yr0 = _mm256_add_ps(_mm256_loadu_ps(r_ptr.add(start)), _mm256_sub_ps(m0, s0));
            _mm256_storeu_ps(l_ptr.add(start), yl0);
            _mm256_storeu_ps(r_ptr.add(start), yr0);
            start += 8;
        }
    }
    for n in start..frames {
        let wm = &line_mid[n..n + TAPS];
        let ws = &line_side[n..n + TAPS];
        let m: f32 = taps_mid.iter().zip(wm).map(|(h, x)| h * x).sum();
        let s: f32 = taps_side.iter().zip(ws).map(|(h, x)| h * x).sum();
        left[n] += m + s;
        right[n] += m - s;
    }
}

/// Computes `conv(line, taps)` for `80` output frames (`5 × 16` ZMM lanes) starting at `start`
/// using a 6-ZMM sliding window with `valignd` (`_mm512_alignr_epi32`), reducing data loads
/// from 80 unaligned cache-line-splitting loads per 16 taps down to 1 load per 16 taps.
///
/// # Safety
/// CPU supports `avx512f` and `line` has at least `start + 80 + TAPS` valid floats
/// (covering the final 16-float load at `base = 240`, `start + 320..start + 336`).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
#[inline]
unsafe fn fir80_avx512(
    line: *const f32,
    taps: &[f32; TAPS],
    start: usize,
) -> (
    std::arch::x86_64::__m512,
    std::arch::x86_64::__m512,
    std::arch::x86_64::__m512,
    std::arch::x86_64::__m512,
    std::arch::x86_64::__m512,
) {
    use std::arch::x86_64::*;
    // SAFETY: Caller guarantees AVX-512F and `line` readable through `start + 80 + TAPS`.
    unsafe {
        let mut a0 = _mm512_setzero_ps();
        let mut a1 = _mm512_setzero_ps();
        let mut a2 = _mm512_setzero_ps();
        let mut a3 = _mm512_setzero_ps();
        let mut a4 = _mm512_setzero_ps();

        let p = line.add(start);
        let mut x0 = _mm512_castps_si512(_mm512_loadu_ps(p));
        let mut x1 = _mm512_castps_si512(_mm512_loadu_ps(p.add(16)));
        let mut x2 = _mm512_castps_si512(_mm512_loadu_ps(p.add(32)));
        let mut x3 = _mm512_castps_si512(_mm512_loadu_ps(p.add(48)));
        let mut x4 = _mm512_castps_si512(_mm512_loadu_ps(p.add(64)));

        macro_rules! tap_k {
            ($base:expr, $x5:expr, $k:literal) => {{
                let h = _mm512_set1_ps(*taps.get_unchecked($base + $k));
                let v0 = _mm512_castsi512_ps(_mm512_alignr_epi32::<$k>(x1, x0));
                let v1 = _mm512_castsi512_ps(_mm512_alignr_epi32::<$k>(x2, x1));
                let v2 = _mm512_castsi512_ps(_mm512_alignr_epi32::<$k>(x3, x2));
                let v3 = _mm512_castsi512_ps(_mm512_alignr_epi32::<$k>(x4, x3));
                let v4 = _mm512_castsi512_ps(_mm512_alignr_epi32::<$k>($x5, x4));
                a0 = _mm512_fmadd_ps(h, v0, a0);
                a1 = _mm512_fmadd_ps(h, v1, a1);
                a2 = _mm512_fmadd_ps(h, v2, a2);
                a3 = _mm512_fmadd_ps(h, v3, a3);
                a4 = _mm512_fmadd_ps(h, v4, a4);
            }};
        }

        let mut base = 0usize;
        while base < TAPS {
            let x5 = _mm512_castps_si512(_mm512_loadu_ps(p.add(base + 80)));
            let h0 = _mm512_set1_ps(*taps.get_unchecked(base));
            a0 = _mm512_fmadd_ps(h0, _mm512_castsi512_ps(x0), a0);
            a1 = _mm512_fmadd_ps(h0, _mm512_castsi512_ps(x1), a1);
            a2 = _mm512_fmadd_ps(h0, _mm512_castsi512_ps(x2), a2);
            a3 = _mm512_fmadd_ps(h0, _mm512_castsi512_ps(x3), a3);
            a4 = _mm512_fmadd_ps(h0, _mm512_castsi512_ps(x4), a4);
            tap_k!(base, x5, 1);
            tap_k!(base, x5, 2);
            tap_k!(base, x5, 3);
            tap_k!(base, x5, 4);
            tap_k!(base, x5, 5);
            tap_k!(base, x5, 6);
            tap_k!(base, x5, 7);
            tap_k!(base, x5, 8);
            tap_k!(base, x5, 9);
            tap_k!(base, x5, 10);
            tap_k!(base, x5, 11);
            tap_k!(base, x5, 12);
            tap_k!(base, x5, 13);
            tap_k!(base, x5, 14);
            tap_k!(base, x5, 15);
            x0 = x1;
            x1 = x2;
            x2 = x3;
            x3 = x4;
            x4 = x5;
            base += 16;
        }
        (a0, a1, a2, a3, a4)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn convolve_mid_side_avx512(
    line_mid: &[f32],
    line_side: &[f32],
    taps_mid: &[f32; TAPS],
    taps_side: &[f32; TAPS],
    frames: usize,
    left: &mut [f32],
    right: &mut [f32],
) {
    use std::arch::x86_64::*;
    assert!(line_mid.len() >= frames + TAPS - 1 && line_side.len() >= frames + TAPS - 1);
    assert!(left.len() >= frames && right.len() >= frames);
    let lm = line_mid.as_ptr();
    let ls = line_side.as_ptr();
    let l_ptr = left.as_mut_ptr();
    let r_ptr = right.as_mut_ptr();
    let mut start = 0usize;
    let safe80_end = line_mid
        .len()
        .min(line_side.len())
        .saturating_sub(TAPS)
        .min(frames);
    // SAFETY: Caller verified AVX-512F; `safe80_end` bounds `fir80_avx512` loads within both
    // delay lines, and assertions above bound all 16/32-frame loads and stores.
    unsafe {
        while start + 80 <= safe80_end {
            let (m0, m1, m2, m3, m4) = fir80_avx512(lm, taps_mid, start);
            let (s0, s1, s2, s3, s4) = fir80_avx512(ls, taps_side, start);
            let ms = [m0, m1, m2, m3, m4];
            let ss = [s0, s1, s2, s3, s4];
            for j in 0..5 {
                let off = start + j * 16;
                let yl =
                    _mm512_add_ps(_mm512_loadu_ps(l_ptr.add(off)), _mm512_add_ps(ms[j], ss[j]));
                let yr =
                    _mm512_add_ps(_mm512_loadu_ps(r_ptr.add(off)), _mm512_sub_ps(ms[j], ss[j]));
                _mm512_storeu_ps(l_ptr.add(off), yl);
                _mm512_storeu_ps(r_ptr.add(off), yr);
            }
            start += 80;
        }
        while start + 32 <= frames {
            let mut m0 = _mm512_setzero_ps();
            let mut m1 = _mm512_setzero_ps();
            let mut s0 = _mm512_setzero_ps();
            let mut s1 = _mm512_setzero_ps();
            for tap in 0..TAPS {
                let hm = _mm512_set1_ps(*taps_mid.get_unchecked(tap));
                let hs = _mm512_set1_ps(*taps_side.get_unchecked(tap));
                let off = start + tap;
                m0 = _mm512_fmadd_ps(hm, _mm512_loadu_ps(lm.add(off)), m0);
                m1 = _mm512_fmadd_ps(hm, _mm512_loadu_ps(lm.add(off + 16)), m1);
                s0 = _mm512_fmadd_ps(hs, _mm512_loadu_ps(ls.add(off)), s0);
                s1 = _mm512_fmadd_ps(hs, _mm512_loadu_ps(ls.add(off + 16)), s1);
            }
            let yl0 = _mm512_add_ps(_mm512_loadu_ps(l_ptr.add(start)), _mm512_add_ps(m0, s0));
            let yl1 = _mm512_add_ps(
                _mm512_loadu_ps(l_ptr.add(start + 16)),
                _mm512_add_ps(m1, s1),
            );
            let yr0 = _mm512_add_ps(_mm512_loadu_ps(r_ptr.add(start)), _mm512_sub_ps(m0, s0));
            let yr1 = _mm512_add_ps(
                _mm512_loadu_ps(r_ptr.add(start + 16)),
                _mm512_sub_ps(m1, s1),
            );
            _mm512_storeu_ps(l_ptr.add(start), yl0);
            _mm512_storeu_ps(l_ptr.add(start + 16), yl1);
            _mm512_storeu_ps(r_ptr.add(start), yr0);
            _mm512_storeu_ps(r_ptr.add(start + 16), yr1);
            start += 32;
        }
        if start + 16 <= frames {
            let mut m0 = _mm512_setzero_ps();
            let mut s0 = _mm512_setzero_ps();
            for tap in 0..TAPS {
                let hm = _mm512_set1_ps(*taps_mid.get_unchecked(tap));
                let hs = _mm512_set1_ps(*taps_side.get_unchecked(tap));
                let off = start + tap;
                m0 = _mm512_fmadd_ps(hm, _mm512_loadu_ps(lm.add(off)), m0);
                s0 = _mm512_fmadd_ps(hs, _mm512_loadu_ps(ls.add(off)), s0);
            }
            let yl0 = _mm512_add_ps(_mm512_loadu_ps(l_ptr.add(start)), _mm512_add_ps(m0, s0));
            let yr0 = _mm512_add_ps(_mm512_loadu_ps(r_ptr.add(start)), _mm512_sub_ps(m0, s0));
            _mm512_storeu_ps(l_ptr.add(start), yl0);
            _mm512_storeu_ps(r_ptr.add(start), yr0);
            start += 16;
        }
    }
    for n in start..frames {
        let wm = &line_mid[n..n + TAPS];
        let ws = &line_side[n..n + TAPS];
        let m: f32 = taps_mid.iter().zip(wm).map(|(h, x)| h * x).sum();
        let s: f32 = taps_side.iter().zip(ws).map(|(h, x)| h * x).sum();
        left[n] += m + s;
        right[n] += m - s;
    }
}

fn convolve_mono(
    line: &[f32],
    taps: &[f32; TAPS],
    frames: usize,
    left: &mut [f32],
    right: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx512f") {
            // SAFETY: AVX-512F detected at runtime; slices satisfy length invariants.
            unsafe {
                convolve_mono_avx512(line, taps, frames, left, right);
            }
            return;
        }
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            // SAFETY: AVX2 and FMA detected at runtime; slices satisfy length invariants.
            unsafe {
                convolve_mono_avx2(line, taps, frames, left, right);
            }
            return;
        }
    }
    convolve_mono_scalar(line, taps, frames, left, right);
}

fn convolve_mono_scalar(
    line: &[f32],
    taps: &[f32; TAPS],
    frames: usize,
    left: &mut [f32],
    right: &mut [f32],
) {
    let blocks = frames / BLOCK * BLOCK;
    for start in (0..blocks).step_by(BLOCK) {
        let mut c = [0f32; BLOCK];
        for (tap, &h) in taps.iter().enumerate() {
            let x: &[f32; BLOCK] = line[start + tap..start + tap + BLOCK].try_into().unwrap();
            for (a, x) in c.iter_mut().zip(x) {
                *a += h * x;
            }
        }
        for ((y, z), a) in left[start..start + BLOCK]
            .iter_mut()
            .zip(&mut right[start..start + BLOCK])
            .zip(c)
        {
            *y += a;
            *z += a;
        }
    }
    for n in blocks..frames {
        let window = &line[n..n + TAPS];
        let c: f32 = taps.iter().zip(window).map(|(h, x)| h * x).sum();
        left[n] += c;
        right[n] += c;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn convolve_mono_avx2(
    line: &[f32],
    taps: &[f32; TAPS],
    frames: usize,
    left: &mut [f32],
    right: &mut [f32],
) {
    use std::arch::x86_64::*;
    assert!(line.len() >= frames + TAPS - 1 && left.len() >= frames && right.len() >= frames);
    let xp = line.as_ptr();
    let lp = left.as_mut_ptr();
    let rp = right.as_mut_ptr();
    let mut start = 0usize;
    // SAFETY: Caller verified AVX2+FMA; assertions above guarantee `line` holds `frames + TAPS - 1`
    // floats and `left/right` hold `frames` floats.
    unsafe {
        while start + 16 <= frames {
            let mut c0 = _mm256_setzero_ps();
            let mut c1 = _mm256_setzero_ps();
            for tap in 0..TAPS {
                let h = _mm256_set1_ps(*taps.get_unchecked(tap));
                let off = start + tap;
                c0 = _mm256_fmadd_ps(h, _mm256_loadu_ps(xp.add(off)), c0);
                c1 = _mm256_fmadd_ps(h, _mm256_loadu_ps(xp.add(off + 8)), c1);
            }
            _mm256_storeu_ps(
                lp.add(start),
                _mm256_add_ps(_mm256_loadu_ps(lp.add(start)), c0),
            );
            _mm256_storeu_ps(
                lp.add(start + 8),
                _mm256_add_ps(_mm256_loadu_ps(lp.add(start + 8)), c1),
            );
            _mm256_storeu_ps(
                rp.add(start),
                _mm256_add_ps(_mm256_loadu_ps(rp.add(start)), c0),
            );
            _mm256_storeu_ps(
                rp.add(start + 8),
                _mm256_add_ps(_mm256_loadu_ps(rp.add(start + 8)), c1),
            );
            start += 16;
        }
        if start + 8 <= frames {
            let mut c0 = _mm256_setzero_ps();
            for tap in 0..TAPS {
                let h = _mm256_set1_ps(*taps.get_unchecked(tap));
                c0 = _mm256_fmadd_ps(h, _mm256_loadu_ps(xp.add(start + tap)), c0);
            }
            _mm256_storeu_ps(
                lp.add(start),
                _mm256_add_ps(_mm256_loadu_ps(lp.add(start)), c0),
            );
            _mm256_storeu_ps(
                rp.add(start),
                _mm256_add_ps(_mm256_loadu_ps(rp.add(start)), c0),
            );
            start += 8;
        }
    }
    for n in start..frames {
        let window = &line[n..n + TAPS];
        let c: f32 = taps.iter().zip(window).map(|(h, x)| h * x).sum();
        left[n] += c;
        right[n] += c;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn convolve_mono_avx512(
    line: &[f32],
    taps: &[f32; TAPS],
    frames: usize,
    left: &mut [f32],
    right: &mut [f32],
) {
    use std::arch::x86_64::*;
    assert!(line.len() >= frames + TAPS - 1 && left.len() >= frames && right.len() >= frames);
    let xp = line.as_ptr();
    let lp = left.as_mut_ptr();
    let rp = right.as_mut_ptr();
    let mut start = 0usize;
    let safe80_end = line.len().saturating_sub(TAPS).min(frames);
    // SAFETY: Caller verified AVX-512F; `safe80_end` bounds `fir80_avx512` loads within `line`,
    // and assertions above bound all remaining loads and stores.
    unsafe {
        while start + 80 <= safe80_end {
            let (c0, c1, c2, c3, c4) = fir80_avx512(xp, taps, start);
            let cs = [c0, c1, c2, c3, c4];
            for (j, &c) in cs.iter().enumerate() {
                let off = start + j * 16;
                _mm512_storeu_ps(lp.add(off), _mm512_add_ps(_mm512_loadu_ps(lp.add(off)), c));
                _mm512_storeu_ps(rp.add(off), _mm512_add_ps(_mm512_loadu_ps(rp.add(off)), c));
            }
            start += 80;
        }
        while start + 32 <= frames {
            let mut c0 = _mm512_setzero_ps();
            let mut c1 = _mm512_setzero_ps();
            for tap in 0..TAPS {
                let h = _mm512_set1_ps(*taps.get_unchecked(tap));
                let off = start + tap;
                c0 = _mm512_fmadd_ps(h, _mm512_loadu_ps(xp.add(off)), c0);
                c1 = _mm512_fmadd_ps(h, _mm512_loadu_ps(xp.add(off + 16)), c1);
            }
            _mm512_storeu_ps(
                lp.add(start),
                _mm512_add_ps(_mm512_loadu_ps(lp.add(start)), c0),
            );
            _mm512_storeu_ps(
                lp.add(start + 16),
                _mm512_add_ps(_mm512_loadu_ps(lp.add(start + 16)), c1),
            );
            _mm512_storeu_ps(
                rp.add(start),
                _mm512_add_ps(_mm512_loadu_ps(rp.add(start)), c0),
            );
            _mm512_storeu_ps(
                rp.add(start + 16),
                _mm512_add_ps(_mm512_loadu_ps(rp.add(start + 16)), c1),
            );
            start += 32;
        }
        if start + 16 <= frames {
            let mut c0 = _mm512_setzero_ps();
            for tap in 0..TAPS {
                let h = _mm512_set1_ps(*taps.get_unchecked(tap));
                c0 = _mm512_fmadd_ps(h, _mm512_loadu_ps(xp.add(start + tap)), c0);
            }
            _mm512_storeu_ps(
                lp.add(start),
                _mm512_add_ps(_mm512_loadu_ps(lp.add(start)), c0),
            );
            _mm512_storeu_ps(
                rp.add(start),
                _mm512_add_ps(_mm512_loadu_ps(rp.add(start)), c0),
            );
            start += 16;
        }
    }
    for n in start..frames {
        let window = &line[n..n + TAPS];
        let c: f32 = taps.iter().zip(window).map(|(h, x)| h * x).sum();
        left[n] += c;
        right[n] += c;
    }
}

fn convolve_dual(
    line: &[f32],
    taps_l: &[f32; TAPS],
    taps_r: &[f32; TAPS],
    frames: usize,
    left: &mut [f32],
    right: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx512f") {
            // SAFETY: AVX-512F detected at runtime; slices satisfy length invariants.
            unsafe {
                convolve_dual_avx512(line, taps_l, taps_r, frames, left, right);
            }
            return;
        }
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            // SAFETY: AVX2 and FMA detected at runtime; slices satisfy length invariants.
            unsafe {
                convolve_dual_avx2(line, taps_l, taps_r, frames, left, right);
            }
            return;
        }
    }
    convolve_dual_scalar(line, taps_l, taps_r, frames, left, right);
}

fn convolve_dual_scalar(
    line: &[f32],
    taps_l: &[f32; TAPS],
    taps_r: &[f32; TAPS],
    frames: usize,
    left: &mut [f32],
    right: &mut [f32],
) {
    // BLOCK frames at a time, tap by tap: both ears' sums stay in registers
    // and each step is a contiguous multiply-add across frames, so it vectorizes.
    let blocks = frames / BLOCK * BLOCK;
    for start in (0..blocks).step_by(BLOCK) {
        let (mut l, mut r) = ([0f32; BLOCK], [0f32; BLOCK]);
        for (tap, (hl, hr)) in taps_l.iter().zip(taps_r).enumerate() {
            let x: &[f32; BLOCK] = line[start + tap..start + tap + BLOCK].try_into().unwrap();
            for ((a, b), x) in l.iter_mut().zip(r.iter_mut()).zip(x) {
                *a += hl * x;
                *b += hr * x;
            }
        }
        for (y, a) in left[start..start + BLOCK].iter_mut().zip(l) {
            *y += a;
        }
        for (z, b) in right[start..start + BLOCK].iter_mut().zip(r) {
            *z += b;
        }
    }
    for n in blocks..frames {
        let window = &line[n..n + TAPS];
        left[n] += taps_l.iter().zip(window).map(|(h, x)| h * x).sum::<f32>();
        right[n] += taps_r.iter().zip(window).map(|(h, x)| h * x).sum::<f32>();
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn convolve_dual_avx2(
    line: &[f32],
    taps_l: &[f32; TAPS],
    taps_r: &[f32; TAPS],
    frames: usize,
    left: &mut [f32],
    right: &mut [f32],
) {
    use std::arch::x86_64::*;
    assert!(line.len() >= frames + TAPS - 1 && left.len() >= frames && right.len() >= frames);
    let xp = line.as_ptr();
    let lp = left.as_mut_ptr();
    let rp = right.as_mut_ptr();
    let mut start = 0usize;
    // SAFETY: Caller verified AVX2+FMA; assertions above guarantee `line` holds `frames + TAPS - 1`
    // floats and `left/right` hold `frames` floats.
    unsafe {
        while start + 16 <= frames {
            let mut l0 = _mm256_setzero_ps();
            let mut l1 = _mm256_setzero_ps();
            let mut r0 = _mm256_setzero_ps();
            let mut r1 = _mm256_setzero_ps();
            for tap in 0..TAPS {
                let hl = _mm256_set1_ps(*taps_l.get_unchecked(tap));
                let hr = _mm256_set1_ps(*taps_r.get_unchecked(tap));
                let off = start + tap;
                let x0 = _mm256_loadu_ps(xp.add(off));
                let x1 = _mm256_loadu_ps(xp.add(off + 8));
                l0 = _mm256_fmadd_ps(hl, x0, l0);
                l1 = _mm256_fmadd_ps(hl, x1, l1);
                r0 = _mm256_fmadd_ps(hr, x0, r0);
                r1 = _mm256_fmadd_ps(hr, x1, r1);
            }
            _mm256_storeu_ps(
                lp.add(start),
                _mm256_add_ps(_mm256_loadu_ps(lp.add(start)), l0),
            );
            _mm256_storeu_ps(
                lp.add(start + 8),
                _mm256_add_ps(_mm256_loadu_ps(lp.add(start + 8)), l1),
            );
            _mm256_storeu_ps(
                rp.add(start),
                _mm256_add_ps(_mm256_loadu_ps(rp.add(start)), r0),
            );
            _mm256_storeu_ps(
                rp.add(start + 8),
                _mm256_add_ps(_mm256_loadu_ps(rp.add(start + 8)), r1),
            );
            start += 16;
        }
        if start + 8 <= frames {
            let mut l0 = _mm256_setzero_ps();
            let mut r0 = _mm256_setzero_ps();
            for tap in 0..TAPS {
                let hl = _mm256_set1_ps(*taps_l.get_unchecked(tap));
                let hr = _mm256_set1_ps(*taps_r.get_unchecked(tap));
                let x0 = _mm256_loadu_ps(xp.add(start + tap));
                l0 = _mm256_fmadd_ps(hl, x0, l0);
                r0 = _mm256_fmadd_ps(hr, x0, r0);
            }
            _mm256_storeu_ps(
                lp.add(start),
                _mm256_add_ps(_mm256_loadu_ps(lp.add(start)), l0),
            );
            _mm256_storeu_ps(
                rp.add(start),
                _mm256_add_ps(_mm256_loadu_ps(rp.add(start)), r0),
            );
            start += 8;
        }
    }
    for n in start..frames {
        let window = &line[n..n + TAPS];
        left[n] += taps_l.iter().zip(window).map(|(h, x)| h * x).sum::<f32>();
        right[n] += taps_r.iter().zip(window).map(|(h, x)| h * x).sum::<f32>();
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f")]
unsafe fn convolve_dual_avx512(
    line: &[f32],
    taps_l: &[f32; TAPS],
    taps_r: &[f32; TAPS],
    frames: usize,
    left: &mut [f32],
    right: &mut [f32],
) {
    use std::arch::x86_64::*;
    assert!(line.len() >= frames + TAPS - 1 && left.len() >= frames && right.len() >= frames);
    let xp = line.as_ptr();
    let lp = left.as_mut_ptr();
    let rp = right.as_mut_ptr();
    let mut start = 0usize;
    let safe80_end = line.len().saturating_sub(TAPS).min(frames);
    // SAFETY: Caller verified AVX-512F; `safe80_end` bounds `fir80_avx512` loads within `line`,
    // and assertions above bound all remaining loads and stores.
    unsafe {
        while start + 80 <= safe80_end {
            let (l0, l1, l2, l3, l4) = fir80_avx512(xp, taps_l, start);
            let (r0, r1, r2, r3, r4) = fir80_avx512(xp, taps_r, start);
            let ls = [l0, l1, l2, l3, l4];
            let rs = [r0, r1, r2, r3, r4];
            for j in 0..5 {
                let off = start + j * 16;
                _mm512_storeu_ps(
                    lp.add(off),
                    _mm512_add_ps(_mm512_loadu_ps(lp.add(off)), ls[j]),
                );
                _mm512_storeu_ps(
                    rp.add(off),
                    _mm512_add_ps(_mm512_loadu_ps(rp.add(off)), rs[j]),
                );
            }
            start += 80;
        }
        while start + 32 <= frames {
            let mut l0 = _mm512_setzero_ps();
            let mut l1 = _mm512_setzero_ps();
            let mut r0 = _mm512_setzero_ps();
            let mut r1 = _mm512_setzero_ps();
            for tap in 0..TAPS {
                let hl = _mm512_set1_ps(*taps_l.get_unchecked(tap));
                let hr = _mm512_set1_ps(*taps_r.get_unchecked(tap));
                let off = start + tap;
                let x0 = _mm512_loadu_ps(xp.add(off));
                let x1 = _mm512_loadu_ps(xp.add(off + 16));
                l0 = _mm512_fmadd_ps(hl, x0, l0);
                l1 = _mm512_fmadd_ps(hl, x1, l1);
                r0 = _mm512_fmadd_ps(hr, x0, r0);
                r1 = _mm512_fmadd_ps(hr, x1, r1);
            }
            _mm512_storeu_ps(
                lp.add(start),
                _mm512_add_ps(_mm512_loadu_ps(lp.add(start)), l0),
            );
            _mm512_storeu_ps(
                lp.add(start + 16),
                _mm512_add_ps(_mm512_loadu_ps(lp.add(start + 16)), l1),
            );
            _mm512_storeu_ps(
                rp.add(start),
                _mm512_add_ps(_mm512_loadu_ps(rp.add(start)), r0),
            );
            _mm512_storeu_ps(
                rp.add(start + 16),
                _mm512_add_ps(_mm512_loadu_ps(rp.add(start + 16)), r1),
            );
            start += 32;
        }
        if start + 16 <= frames {
            let mut l0 = _mm512_setzero_ps();
            let mut r0 = _mm512_setzero_ps();
            for tap in 0..TAPS {
                let hl = _mm512_set1_ps(*taps_l.get_unchecked(tap));
                let hr = _mm512_set1_ps(*taps_r.get_unchecked(tap));
                let x0 = _mm512_loadu_ps(xp.add(start + tap));
                l0 = _mm512_fmadd_ps(hl, x0, l0);
                r0 = _mm512_fmadd_ps(hr, x0, r0);
            }
            _mm512_storeu_ps(
                lp.add(start),
                _mm512_add_ps(_mm512_loadu_ps(lp.add(start)), l0),
            );
            _mm512_storeu_ps(
                rp.add(start),
                _mm512_add_ps(_mm512_loadu_ps(rp.add(start)), r0),
            );
            start += 16;
        }
    }
    for n in start..frames {
        let window = &line[n..n + TAPS];
        left[n] += taps_l.iter().zip(window).map(|(h, x)| h * x).sum::<f32>();
        right[n] += taps_r.iter().zip(window).map(|(h, x)| h * x).sum::<f32>();
    }
}

pub struct Binaural {
    pairs: Vec<SymmetricPair>,
    centers: Vec<CenterSpeaker>,
    unpaired: Vec<Speaker>,
    /// Per-speaker mirror retained only for white-box unit tests (`binaural/tests.rs`).
    #[cfg(test)]
    speakers: Vec<Speaker>,
    lfe: Option<f32>,
    /// Each ear's output of the packet being rendered.
    left: Vec<f32>,
    right: Vec<f32>,
}

impl Binaural {
    pub fn new(layout: &Layout, level: f32) -> Self {
        let directions = layout.directions();
        let mut used = [false; 8];
        let mut pairs = Vec::new();
        let mut centers = Vec::new();
        let mut unpaired = Vec::new();
        for slot in 0..8 {
            if used[slot] {
                continue;
            }
            let Some(azimuth) = directions[slot] else {
                continue;
            };
            if azimuth == 0 {
                used[slot] = true;
                centers.push(CenterSpeaker::new(slot, level));
                continue;
            }
            if azimuth > 0
                && let Some(mirror) =
                    (slot + 1..8).find(|&other| !used[other] && directions[other] == Some(-azimuth))
            {
                used[slot] = true;
                used[mirror] = true;
                pairs.push(SymmetricPair::new(slot, mirror, azimuth, level));
                continue;
            }
            used[slot] = true;
            unpaired.push(Speaker {
                slot,
                taps: build_taps(hrir::pair(azimuth), level),
                line: vec![0.; TAPS - 1],
            });
        }
        #[cfg(test)]
        let speakers = directions
            .iter()
            .enumerate()
            .filter_map(|(slot, azimuth)| {
                Some(Speaker {
                    slot,
                    taps: build_taps(hrir::pair((*azimuth)?), level),
                    line: vec![0.; TAPS - 1],
                })
            })
            .collect();
        Self {
            pairs,
            centers,
            unpaired,
            #[cfg(test)]
            speakers,
            lfe: layout.present[LFE].then_some(LFE_GAIN * level),
            left: Vec::new(),
            right: Vec::new(),
        }
    }

    /// Renders interleaved 8-channel `input` into interleaved stereo `output`.
    pub fn render(&mut self, input: &[f32], output: &mut [f32]) {
        let frames = input.len() / 8;
        debug_assert_eq!(output.len(), frames * 2);
        let (left, right) = (&mut self.left, &mut self.right);
        left.clear();
        right.clear();
        match self.lfe {
            Some(gain) => {
                left.extend(input.iter().skip(LFE).step_by(8).map(|x| x * gain));
                right.extend_from_slice(left);
            }
            None => {
                left.resize(frames, 0.);
                right.resize(frames, 0.);
            }
        }
        for pair in &mut self.pairs {
            pair.render(input, left, right);
        }
        for center in &mut self.centers {
            center.render(input, left, right);
        }
        for speaker in &mut self.unpaired {
            speaker.feed(input);
            convolve_dual(
                &speaker.line,
                &speaker.taps[0],
                &speaker.taps[1],
                frames,
                left,
                right,
            );
            speaker.line.drain(..frames);
        }
        #[cfg(test)]
        for speaker in &mut self.speakers {
            speaker.feed(input);
            speaker.line.drain(..frames);
        }
        for (out, (l, r)) in output
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(left.iter().zip(right.iter()))
        {
            out[0] = *l;
            out[1] = *r;
        }
    }

    /// Keeps the filters' history current without rendering, so switching to
    /// [`Self::render`] later starts without a click.
    pub fn listen(&mut self, input: &[f32]) {
        let frames = input.len() / 8;
        for pair in &mut self.pairs {
            pair.listen(input);
        }
        for center in &mut self.centers {
            center.listen(input);
        }
        for speaker in &mut self.unpaired {
            speaker.feed(input);
            speaker.line.drain(..frames);
        }
        #[cfg(test)]
        for speaker in &mut self.speakers {
            speaker.feed(input);
            speaker.line.drain(..frames);
        }
    }
}

impl Speaker {
    fn feed(&mut self, input: &[f32]) {
        self.line
            .extend(input.iter().skip(self.slot).step_by(8).copied());
    }
}

/// Applies the 2x8 `downmix` to interleaved 8-channel `input`, skipping zero
/// weights so a stereo source comes out bit for bit.
pub fn downmix(weights: &[[f32; 8]; 2], input: &[f32], output: &mut [f32]) {
    let collect_terms = |row: &[f32; 8]| -> ([(usize, f32); 8], usize) {
        let mut terms = [(0usize, 0f32); 8];
        let mut len = 0usize;
        for (slot, &w) in row.iter().enumerate() {
            if w != 0. {
                terms[len] = (slot, w);
                len += 1;
            }
        }
        (terms, len)
    };
    let (l_terms, l_len) = collect_terms(&weights[0]);
    let (r_terms, r_len) = collect_terms(&weights[1]);
    if l_len == 1 && r_len == 1 && l_terms[0].1 == 1. && r_terms[0].1 == 1. {
        let sl = l_terms[0].0;
        let sr = r_terms[0].0;
        for (out, frame) in output
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(input.as_chunks::<8>().0)
        {
            out[0] = frame[sl];
            out[1] = frame[sr];
        }
        return;
    }
    let eval = |terms: &[(usize, f32)], frame: &[f32; 8]| -> f32 {
        let Some(&(first_slot, first_w)) = terms.first() else {
            return 0.;
        };
        let mut sum = if first_w == 1. {
            frame[first_slot]
        } else {
            first_w * frame[first_slot]
        };
        for &(slot, w) in &terms[1..] {
            let v = if w == 1. {
                frame[slot]
            } else {
                w * frame[slot]
            };
            sum += v;
        }
        sum
    };
    let l_active = &l_terms[..l_len];
    let r_active = &r_terms[..r_len];
    for (out, frame) in output
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(input.as_chunks::<8>().0)
    {
        out[0] = eval(l_active, frame);
        out[1] = eval(r_active, frame);
    }
}

#[cfg(test)]
mod tests;
