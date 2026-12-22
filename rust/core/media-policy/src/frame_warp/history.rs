//! What input the host received and when, for tagging frames and for fitting the model.
//!
//! Relative mouse motion is kept as running sums after each move; the tracked pad's packets
//! as their count and right stick. Times are microseconds on the session's clock, taken when
//! the control thread decoded the packet (injection follows within the same pass).

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use rubylight_protocol::frame_warp::{HELD_NONE, MAX_STICK_DEADZONE, Tag, stick_curve};

static NEXT_HISTORY_ID: AtomicU64 = AtomicU64::new(1);

fn next_history_id() -> u64 {
    NEXT_HISTORY_ID.fetch_add(1, Ordering::Relaxed)
}

/// History kept: longer than the calibrator's window plus its largest lag.
pub const KEEP_US: u64 = 6_000_000;
/// Mouse moves and pad packets kept at most, whatever their age.
const MAX_ENTRIES: usize = 65_536;
/// A stick past this fraction of full deflection is in use.
const STICK_ACTIVE: f32 = 0.08;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MouseEntry {
    at_us: u64,
    /// Running sums after this move, and the move.
    x: i64,
    y: i64,
    dx: i16,
    dy: i16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PadEntry {
    at_us: u64,
    /// Packets received for the tracked pad, this one included.
    seq: u32,
    stick: (i16, i16),
}

#[derive(Debug)]
pub struct InputHistory {
    controller: Option<u8>,
    mouse: VecDeque<MouseEntry>,
    mouse_sum: (i64, i64),
    pads: VecDeque<PadEntry>,
    pad_seq: u32,
    history_id: u64,
    pad_gen: u64,
}

impl Default for InputHistory {
    fn default() -> Self {
        Self {
            controller: None,
            mouse: VecDeque::new(),
            mouse_sum: (0, 0),
            pads: VecDeque::new(),
            pad_seq: 0,
            history_id: next_history_id(),
            pad_gen: 0,
        }
    }
}

impl Clone for InputHistory {
    fn clone(&self) -> Self {
        Self {
            controller: self.controller,
            mouse: self.mouse.clone(),
            mouse_sum: self.mouse_sum,
            pads: self.pads.clone(),
            pad_seq: self.pad_seq,
            history_id: next_history_id(),
            pad_gen: 0,
        }
    }
}

impl InputHistory {
    pub fn new(controller: Option<u8>) -> Self {
        Self {
            controller,
            ..Self::default()
        }
    }

    /// Tracks another pad from now on; its packets count from zero.
    pub fn set_controller(&mut self, controller: Option<u8>) {
        if self.controller != controller {
            self.controller = controller;
            self.pads.clear();
            self.pad_seq = 0;
            self.pad_gen = self.pad_gen.wrapping_add(1);
        }
    }

    pub fn controller(&self) -> Option<u8> {
        self.controller
    }

    pub fn on_mouse(&mut self, dx: i16, dy: i16, at_us: u64) {
        if dx == 0 && dy == 0 {
            return;
        }
        self.mouse_sum.0 += i64::from(dx);
        self.mouse_sum.1 += i64::from(dy);
        let at_us = self
            .mouse
            .back()
            .map_or(at_us, |last| at_us.max(last.at_us));
        self.mouse.push_back(MouseEntry {
            at_us,
            x: self.mouse_sum.0,
            y: self.mouse_sum.1,
            dx,
            dy,
        });
        // Keep the newest entry before the window: it is the sum at the window's start.
        while self.mouse.len() > MAX_ENTRIES
            || self.mouse.len() > 1 && at_us.saturating_sub(self.mouse[1].at_us) > KEEP_US
        {
            self.mouse.pop_front();
        }
    }

    pub fn on_controller(&mut self, number: u16, right_stick: (i16, i16), at_us: u64) {
        if self.controller.map(u16::from) != Some(number) {
            return;
        }
        self.pad_seq = self.pad_seq.wrapping_add(1);
        let at_us = self.pads.back().map_or(at_us, |last| at_us.max(last.at_us));
        self.pads.push_back(PadEntry {
            at_us,
            seq: self.pad_seq,
            stick: right_stick,
        });
        while self.pads.len() > MAX_ENTRIES
            || self.pads.len() > 1 && at_us.saturating_sub(self.pads[1].at_us) > KEEP_US
        {
            self.pads.pop_front();
        }
        self.pad_gen = self.pad_gen.wrapping_add(1);
    }

    /// The running mouse sums as of `at_us`.
    pub fn mouse_at(&self, at_us: u64) -> (i64, i64) {
        let after = self.mouse.partition_point(|e| e.at_us <= at_us);
        match after.checked_sub(1) {
            Some(i) => (self.mouse[i].x, self.mouse[i].y),
            // Before the oldest kept move: its sums less the move itself.
            None => self.mouse.front().map_or(self.mouse_sum, |first| {
                (first.x - i64::from(first.dx), first.y - i64::from(first.dy))
            }),
        }
    }

    /// Mouse counts received in `t0..t1`.
    pub fn mouse_between(&self, t0: u64, t1: u64) -> (i64, i64) {
        let a = self.mouse_at(t0);
        let b = self.mouse_at(t1);
        (b.0 - a.0, b.1 - a.1)
    }

    /// Whether a mouse move arrived after `t0` and by `t1` (moves that cancel count).
    pub fn mouse_moved(&self, t0: u64, t1: u64) -> bool {
        self.mouse.partition_point(|e| e.at_us <= t0)
            < self.mouse.partition_point(|e| e.at_us <= t1)
    }

    /// The tag of a frame that reflects mouse input up to `mouse_us` and pad input up to
    /// `pad_us`.
    pub fn tag(&self, frame: u32, mouse_us: u64, pad_us: u64) -> Tag {
        let (x, y) = self.mouse_at(mouse_us);
        let after = self.pads.partition_point(|e| e.at_us <= pad_us);
        let (seq, held) = match after.checked_sub(1) {
            Some(i) => {
                let pad = self.pads[i];
                let held = (pad_us - pad.at_us).min(u64::from(HELD_NONE - 1)) as u32;
                (pad.seq, held)
            }
            None => (
                self.pads
                    .front()
                    .map_or(self.pad_seq, |p| p.seq.wrapping_sub(1)),
                HELD_NONE,
            ),
        };
        Tag {
            frame,
            // The wire carries the sums modulo 2^32; the client takes differences.
            mouse_x: x as i32,
            mouse_y: y as i32,
            controller_seq: seq,
            controller_held_us: if seq == 0 { HELD_NONE } else { held },
        }
    }

    /// The integral of [`stick_curve`] over `t0..t1`, in seconds of full deflection.
    pub fn stick_integral(&self, t0: u64, t1: u64, deadzone: f32, exponent: f32) -> [f64; 2] {
        let mut sum = [0.0f64; 2];
        if t1 <= t0 {
            return sum;
        }
        let start = self
            .pads
            .partition_point(|e| e.at_us <= t0)
            .saturating_sub(1);
        for i in start..self.pads.len() {
            let pad = self.pads[i];
            if pad.at_us >= t1 {
                break;
            }
            let end = self.pads.get(i + 1).map_or(t1, |next| next.at_us).min(t1);
            let from = pad.at_us.max(t0);
            if end <= from {
                continue;
            }
            let seconds = (end - from) as f64 / 1e6;
            let curve = stick_curve(pad.stick.0, pad.stick.1, deadzone, exponent);
            sum[0] += f64::from(curve[0]) * seconds;
            sum[1] += f64::from(curve[1]) * seconds;
        }
        sum
    }

    /// [`Self::stick_integral`] for many spans under one curve: the curve's running integral
    /// over the whole history, built once, so each span costs two binary searches.
    pub fn stick_integrals(&self, deadzone: f32, exponent: f32) -> StickIntegrals<'_> {
        let mut scratch = StickIntegralScratch::default();
        self.fill_stick_integrals_from(0, deadzone, exponent, &mut scratch);
        StickIntegrals {
            pads: &self.pads,
            curve: scratch.curve,
            running: scratch.running,
        }
    }

    /// Like [`Self::stick_integrals`], scoped to pad packets relevant from `earliest` onward
    /// without cloning `mouse` or `pads` and reusing caller-owned `scratch` buffers across
    /// curves and chunks.
    pub fn stick_integrals_since<'a>(
        &'a self,
        earliest: u64,
        deadzone: f32,
        exponent: f32,
        scratch: &'a mut StickIntegralScratch,
    ) -> StickIntegralsRef<'a> {
        let start = self
            .pads
            .partition_point(|e| e.at_us <= earliest)
            .saturating_sub(1);
        self.fill_stick_integrals_from(start, deadzone, exponent, scratch);
        let init_cursor = self.pads.len();
        StickIntegralsRef {
            pads: &self.pads,
            start,
            curve: &scratch.curve,
            running: &scratch.running,
            cursor_a: Cell::new(init_cursor),
            cursor_b: Cell::new(init_cursor),
        }
    }

    /// Evaluates stick integrals across `curves` and `LAG_COUNT` monotonically spaced lags
    /// (`lag_i = i * lag_step_us`) in one polar precomputation plus a single backward two-pointer
    /// scan over pad timestamps (instead of `curves * lags * 2` binary searches).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_stick_integrals_grid<const CURVES: usize, const LAGS: usize>(
        &self,
        earliest: u64,
        t0_us: u64,
        t1_us: u64,
        lag_step_us: u64,
        curves: &[(f32, f32); CURVES],
        lag_needed: &[bool; LAGS],
        scratch: &mut StickIntegralScratch,
        out: &mut [[[f64; 2]; LAGS]; CURVES],
    ) {
        if self.pads.is_empty() || t1_us <= t0_us {
            return;
        }
        let start = self
            .pads
            .partition_point(|e| e.at_us <= earliest)
            .saturating_sub(1);
        let pads_len = self.pads.len();
        if start >= pads_len {
            return;
        }
        self.ensure_polar(start, scratch);

        // Single backward two-pointer scan resolving `(rel_idx, dt_sec)` for every lag `a` and `b`.
        type LagSpan = ((usize, f64), (usize, f64));
        let mut span_pos: [Option<LagSpan>; LAGS] = [None; LAGS];
        let mut cur_a = pads_len;
        let mut cur_b = pads_len;
        for i in 0..LAGS {
            if !lag_needed[i] {
                continue;
            }
            let lag = i as u64 * lag_step_us;
            let a = t0_us.saturating_sub(lag);
            let b = t1_us.saturating_sub(lag);
            if b <= a {
                continue;
            }
            while cur_a > start && self.pads[cur_a - 1].at_us > a {
                cur_a -= 1;
            }
            while cur_b > start && self.pads[cur_b - 1].at_us > b {
                cur_b -= 1;
            }
            let pos_a = cur_a
                .checked_sub(1)
                .filter(|&idx| idx >= start)
                .map(|idx| (idx - start, (a - self.pads[idx].at_us) as f64 / 1e6));
            let pos_b = cur_b
                .checked_sub(1)
                .filter(|&idx| idx >= start)
                .map(|idx| (idx - start, (b - self.pads[idx].at_us) as f64 / 1e6));
            if let Some(pb) = pos_b {
                // If `a` precedes `pads[start]`, integral at `a` is `[0.0, 0.0]`, encoded as `usize::MAX`.
                let pa = pos_a.unwrap_or((usize::MAX, 0.0));
                span_pos[i] = Some((pa, pb));
            }
        }

        for (c_idx, &(deadzone, exponent)) in curves.iter().enumerate() {
            fill_curve_from_polar(
                &scratch.polar,
                deadzone,
                exponent,
                &mut scratch.curve,
                &mut scratch.running,
            );
            let dst_curve = &mut out[c_idx];
            for i in 0..LAGS {
                let Some(((ia, da), (ib, db))) = span_pos[i] else {
                    continue;
                };
                let rb = scratch.running[ib];
                let cb = scratch.curve[ib];
                let vb0 = rb[0] + f64::from(cb[0]) * db;
                let vb1 = rb[1] + f64::from(cb[1]) * db;
                if ia == usize::MAX {
                    dst_curve[i] = [vb0, vb1];
                } else {
                    let ra = scratch.running[ia];
                    let ca = scratch.curve[ia];
                    let va0 = ra[0] + f64::from(ca[0]) * da;
                    let va1 = ra[1] + f64::from(ca[1]) * da;
                    dst_curve[i] = [vb0 - va0, vb1 - va1];
                }
            }
        }
    }

    fn ensure_polar(&self, start: usize, scratch: &mut StickIntegralScratch) {
        let key = (self.history_id, self.pad_gen, start, self.pads.len());
        if scratch.polar_key == Some(key) {
            return;
        }
        let len = self.pads.len().saturating_sub(start);
        scratch.polar.clear();
        scratch.polar.reserve(len);
        for i in start..self.pads.len() {
            let pad = self.pads[i];
            let vx = (f32::from(pad.stick.0) / 32767.0).clamp(-1.0, 1.0);
            let vy = (f32::from(pad.stick.1) / 32767.0).clamp(-1.0, 1.0);
            let r2 = vx * vx + vy * vy;
            let (r, dir_x, dir_y) = if r2 <= 0.0 {
                (0.0, 0.0, 0.0)
            } else {
                let r = r2.sqrt();
                (r, vx / r, vy / r)
            };
            let dt_sec = self
                .pads
                .get(i + 1)
                .map_or(0.0, |next| (next.at_us - pad.at_us) as f64 / 1e6);
            scratch.polar.push((r, dir_x, dir_y, dt_sec));
        }
        scratch.polar_key = Some(key);
    }

    fn fill_stick_integrals_from(
        &self,
        start: usize,
        deadzone: f32,
        exponent: f32,
        scratch: &mut StickIntegralScratch,
    ) {
        self.ensure_polar(start, scratch);
        fill_curve_from_polar(
            &scratch.polar,
            deadzone,
            exponent,
            &mut scratch.curve,
            &mut scratch.running,
        );
    }

    /// Whether the tracked pad's right stick was off centre at any time in `t0..t1`.
    pub fn stick_active(&self, t0: u64, t1: u64) -> bool {
        self.has_stick_above(t0, t1, STICK_ACTIVE)
    }

    /// Whether any tracked pad packet active in `t0..t1` deflected past `threshold` (fraction of
    /// full deflection).
    pub fn has_stick_above(&self, t0: u64, t1: u64, threshold: f32) -> bool {
        if self.pads.is_empty() || t1 <= t0 {
            return false;
        }
        let start = self
            .pads
            .partition_point(|e| e.at_us <= t0)
            .saturating_sub(1);
        let thresh2 = threshold * threshold;
        self.pads
            .range(start..)
            .take_while(|e| e.at_us < t1)
            .any(|pad| {
                let x = f32::from(pad.stick.0) / 32767.0;
                let y = f32::from(pad.stick.1) / 32767.0;
                x * x + y * y > thresh2
            })
    }

    /// A copy that answers every query about times from `t_us` on as this one does: the
    /// entries after `t_us`, and the newest at or before it (the sums and the stick held then).
    pub fn since(&self, t_us: u64) -> Self {
        fn tail<T: Copy>(entries: &VecDeque<T>, at: impl Fn(&T) -> u64, t_us: u64) -> VecDeque<T> {
            let start = entries.partition_point(|e| at(e) <= t_us).saturating_sub(1);
            entries.range(start..).copied().collect()
        }
        Self {
            controller: self.controller,
            mouse: tail(&self.mouse, |e| e.at_us, t_us),
            mouse_sum: self.mouse_sum,
            pads: tail(&self.pads, |e| e.at_us, t_us),
            pad_seq: self.pad_seq,
            history_id: next_history_id(),
            pad_gen: 0,
        }
    }

    #[cfg(test)]
    pub(super) fn mouse_entries(&self) -> usize {
        self.mouse.len()
    }

    /// When the last mouse move or pad packet arrived.
    pub fn last_input_us(&self) -> Option<u64> {
        let mouse = self.mouse.back().map(|e| e.at_us);
        let pad = self.pads.back().map(|e| e.at_us);
        mouse.max(pad)
    }
}

/// Computes `curve` and `running` integral slices from precomputed `(r, dir_x, dir_y, dt_sec)`
/// entries, matching [`stick_curve`] bit-for-bit without redundant `sqrt` or normalization.
fn fill_curve_from_polar(
    polar: &[(f32, f32, f32, f64)],
    deadzone: f32,
    exponent: f32,
    curve: &mut Vec<[f32; 2]>,
    running: &mut Vec<[f64; 2]>,
) {
    let dz = if deadzone.is_finite() {
        deadzone.clamp(0.0, MAX_STICK_DEADZONE)
    } else {
        0.0
    };
    let span = 1.0 - dz;
    let exp = if exponent.is_finite() { exponent } else { 1.0 };
    let halves = (exp.clamp(1.0, 3.0) * 2.0) as u32;

    curve.clear();
    running.clear();
    curve.reserve(polar.len());
    running.reserve(polar.len());

    let mut sum = [0.0f64; 2];
    macro_rules! eval_loop {
        ($scale_expr:expr) => {
            for &(r, dir_x, dir_y, dt_sec) in polar {
                let value = if r <= dz {
                    [0.0; 2]
                } else {
                    let s = ((r - dz) / span).min(1.0);
                    let scaled = ($scale_expr)(s);
                    [dir_x * scaled, dir_y * scaled]
                };
                curve.push(value);
                running.push(sum);
                sum[0] += f64::from(value[0]) * dt_sec;
                sum[1] += f64::from(value[1]) * dt_sec;
            }
        };
    }
    match halves {
        2 => eval_loop!(|s: f32| s),
        3 => eval_loop!(|s: f32| s * s.sqrt()),
        4 => eval_loop!(|s: f32| s * s),
        5 => eval_loop!(|s: f32| (s * s) * s.sqrt()),
        6 => eval_loop!(|s: f32| (s * s) * s),
        _ => eval_loop!(|s: f32| {
            let mut out = 1.0f32;
            for _ in 0..halves / 2 {
                out *= s;
            }
            if halves % 2 == 1 {
                out *= s.sqrt();
            }
            out
        }),
    }
}

/// Reusable scratch storage for [`InputHistory::stick_integrals_since`], retaining allocated
/// curve, running-integral, and polar-geometry buffers across curves and active chunks.
#[derive(Debug, Default)]
pub struct StickIntegralScratch {
    curve: Vec<[f32; 2]>,
    running: Vec<[f64; 2]>,
    polar_key: Option<(u64, u64, usize, usize)>,
    polar: Vec<(f32, f32, f32, f64)>,
}

impl StickIntegralScratch {
    #[cfg(test)]
    pub(super) fn buffer_ptrs_and_caps(&self) -> (usize, usize, usize, usize) {
        (
            self.curve.as_ptr() as usize,
            self.curve.capacity(),
            self.running.as_ptr() as usize,
            self.running.capacity(),
        )
    }
}

/// Borrowed view of one stick curve's running integral over `pads[start..]`
/// ([`InputHistory::stick_integrals_since`]).
#[derive(Debug)]
pub struct StickIntegralsRef<'a> {
    pads: &'a VecDeque<PadEntry>,
    start: usize,
    curve: &'a [[f32; 2]],
    running: &'a [[f64; 2]],
    cursor_a: Cell<usize>,
    cursor_b: Cell<usize>,
}

impl StickIntegralsRef<'_> {
    /// [`InputHistory::stick_integral`] over `t0..t1` with this curve (for `t0, t1 >= earliest`).
    pub fn between(&self, t0: u64, t1: u64) -> [f64; 2] {
        if t1 <= t0 {
            return [0.0; 2];
        }
        let (a, b) = (
            self.until_with_cursor(t0, &self.cursor_a),
            self.until_with_cursor(t1, &self.cursor_b),
        );
        [b[0] - a[0], b[1] - a[1]]
    }

    fn until_with_cursor(&self, t: u64, cursor: &Cell<usize>) -> [f64; 2] {
        let len = self.pads.len();
        if self.start >= len {
            return [0.0; 2];
        }
        let idx = cursor.get().clamp(self.start, len);
        let after = if idx == len || self.pads[idx].at_us > t {
            if idx == self.start || self.pads[idx - 1].at_us <= t {
                idx
            } else {
                // Monotonically decreasing lag queries walk backward O(1) steps per lag.
                let min_scan = idx.saturating_sub(8).max(self.start);
                let mut cur = idx - 1;
                while cur > min_scan && self.pads[cur - 1].at_us > t {
                    cur -= 1;
                }
                if cur == self.start || self.pads[cur - 1].at_us <= t {
                    cur
                } else {
                    let mut lo = self.start;
                    let mut hi = cur;
                    while lo < hi {
                        let mid = lo + (hi - lo) / 2;
                        if self.pads[mid].at_us <= t {
                            lo = mid + 1;
                        } else {
                            hi = mid;
                        }
                    }
                    lo
                }
            }
        } else {
            // Monotonically increasing queries walk forward O(1) steps before falling back.
            let max_scan = (idx + 8).min(len);
            let mut cur = idx + 1;
            while cur < max_scan && self.pads[cur].at_us <= t {
                cur += 1;
            }
            if cur == len || self.pads[cur].at_us > t {
                cur
            } else {
                let mut lo = cur;
                let mut hi = len;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    if self.pads[mid].at_us <= t {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                lo
            }
        };
        cursor.set(after);
        let Some(i) = after.checked_sub(1).filter(|&idx| idx >= self.start) else {
            return [0.0; 2];
        };
        let rel = i - self.start;
        let seconds = (t - self.pads[i].at_us) as f64 / 1e6;
        [
            self.running[rel][0] + f64::from(self.curve[rel][0]) * seconds,
            self.running[rel][1] + f64::from(self.curve[rel][1]) * seconds,
        ]
    }
}

/// One stick curve's running integral over the pad history ([`InputHistory::stick_integrals`]).
#[derive(Debug)]
pub struct StickIntegrals<'a> {
    pads: &'a VecDeque<PadEntry>,
    /// Each packet's curved stick, held until the next packet (the last one indefinitely).
    curve: Vec<[f32; 2]>,
    /// The integral from the first packet to each packet, in seconds of full deflection.
    running: Vec<[f64; 2]>,
}

impl StickIntegrals<'_> {
    /// [`InputHistory::stick_integral`] over `t0..t1` with this curve.
    pub fn between(&self, t0: u64, t1: u64) -> [f64; 2] {
        if t1 <= t0 {
            return [0.0; 2];
        }
        let (a, b) = (self.until(t0), self.until(t1));
        [b[0] - a[0], b[1] - a[1]]
    }

    /// The integral from the first packet to `t`; 0 before it.
    fn until(&self, t: u64) -> [f64; 2] {
        let after = self.pads.partition_point(|e| e.at_us <= t);
        let Some(i) = after.checked_sub(1) else {
            return [0.0; 2];
        };
        let seconds = (t - self.pads[i].at_us) as f64 / 1e6;
        [
            self.running[i][0] + f64::from(self.curve[i][0]) * seconds,
            self.running[i][1] + f64::from(self.curve[i][1]) * seconds,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_sums_are_looked_up_by_time() {
        let mut h = InputHistory::new(None);
        assert_eq!(h.mouse_at(5), (0, 0));
        h.on_mouse(10, -2, 100);
        h.on_mouse(5, 1, 200);
        assert_eq!(h.mouse_at(99), (0, 0));
        assert_eq!(h.mouse_at(100), (10, -2));
        assert_eq!(h.mouse_at(150), (10, -2));
        assert_eq!(h.mouse_at(1000), (15, -1));
        assert_eq!(h.mouse_between(150, 250), (5, 1));
    }

    #[test]
    fn tags_carry_the_sums_and_the_held_pad_packet() {
        let mut h = InputHistory::new(Some(0));
        h.on_mouse(7, 3, 10);
        assert_eq!(h.tag(1, 20, 20).controller_held_us, HELD_NONE);
        h.on_controller(0, (100, 0), 30);
        h.on_controller(2, (9, 9), 35);
        h.on_controller(0, (200, 0), 50);
        let tag = h.tag(4, 40, 60);
        assert_eq!((tag.frame, tag.mouse_x, tag.mouse_y), (4, 7, 3));
        assert_eq!((tag.controller_seq, tag.controller_held_us), (2, 10));
        let early = h.tag(5, 5, 40);
        assert_eq!(
            (
                early.mouse_x,
                early.controller_seq,
                early.controller_held_us
            ),
            (0, 1, 10)
        );
    }

    #[test]
    fn stick_integral_follows_the_held_states() {
        let mut h = InputHistory::new(Some(1));
        h.on_controller(1, (0, 0), 0);
        h.on_controller(1, (32767, 0), 1_000_000);
        h.on_controller(1, (0, -32768), 1_500_000);
        let full = h.stick_integral(1_000_000, 1_500_000, 0.0, 1.0);
        assert!((full[0] - 0.5).abs() < 1e-6 && full[1].abs() < 1e-9);
        let spanning = h.stick_integral(500_000, 2_000_000, 0.0, 1.0);
        assert!((spanning[0] - 0.5).abs() < 1e-6, "{spanning:?}");
        assert!((spanning[1] + 0.5).abs() < 1e-4, "{spanning:?}");
        assert!(h.stick_active(1_200_000, 1_300_000));
        assert!(!h.stick_active(100_000, 900_000));
    }

    #[test]
    fn running_stick_integrals_match_the_direct_sum() {
        let mut seed = 0x9e37_79b9u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut h = InputHistory::new(Some(0));
        let mut t = 50_000u64;
        for _ in 0..3_000 {
            // 0 to 4 ms apart (repeated times included), the stick anywhere, centred often.
            t += u64::from(next() % 4_001) / u64::from(1 + next() % 2);
            let stick = if next() % 4 == 0 {
                (0, 0)
            } else {
                (next() as i16, next() as i16)
            };
            h.on_controller(0, stick, t);
        }
        let end = t;
        for (deadzone, exponent) in [(0.0, 1.0), (0.15, 1.0), (0.2, 1.5), (0.25, 2.0)] {
            let running = h.stick_integrals(deadzone, exponent);
            for _ in 0..2_000 {
                // Spans before the first packet, past the last, empty and reversed included.
                let t0 = u64::from(next()) % (end + 100_000);
                let t1 = match next() % 8 {
                    0 => t0,
                    1 => t0.saturating_sub(u64::from(next() % 10_000)),
                    _ => t0 + u64::from(next() % 230_000),
                };
                let direct = h.stick_integral(t0, t1, deadzone, exponent);
                let fast = running.between(t0, t1);
                for axis in 0..2 {
                    assert!(
                        (direct[axis] - fast[axis]).abs() < 1e-9,
                        "{t0}..{t1} with {deadzone}/{exponent}: {direct:?} vs {fast:?}"
                    );
                }
            }
        }
        // No pad packets: nothing either way.
        let empty = InputHistory::new(Some(0));
        assert_eq!(
            empty.stick_integrals(0.1, 1.0).between(0, 1_000_000),
            [0.0; 2]
        );
    }

    #[test]
    fn a_copy_since_a_time_answers_as_the_whole_history() {
        let mut seed = 0x1234_5679u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut h = InputHistory::new(Some(0));
        let mut t = 10_000u64;
        for _ in 0..4_000 {
            t += u64::from(next() % 3_001);
            match next() % 3 {
                0 => h.on_mouse(next() as i16 % 50, next() as i16 % 50, t),
                1 => h.on_controller(0, (next() as i16, next() as i16), t),
                _ => h.on_controller(1, (1, 1), t),
            }
        }
        let end = t;
        for cutoff in [0, 5_000, end / 3, end / 2, end - 1, end, end + 10] {
            let part = h.since(cutoff);
            assert_eq!(part.controller(), h.controller());
            assert_eq!(part.last_input_us(), h.last_input_us());
            for _ in 0..500 {
                let t0 = cutoff + u64::from(next()) % (end + 50_000 - cutoff.min(end));
                let t1 = t0 + u64::from(next() % 300_000);
                assert_eq!(part.mouse_at(t0), h.mouse_at(t0));
                assert_eq!(part.mouse_between(t0, t1), h.mouse_between(t0, t1));
                assert_eq!(part.mouse_moved(t0, t1), h.mouse_moved(t0, t1));
                assert_eq!(part.stick_active(t0, t1), h.stick_active(t0, t1));
                assert_eq!(part.tag(7, t0, t1), h.tag(7, t0, t1));
                assert_eq!(
                    part.stick_integral(t0, t1, 0.15, 1.5),
                    h.stick_integral(t0, t1, 0.15, 1.5)
                );
                let (a, b) = (
                    part.stick_integrals(0.15, 1.5).between(t0, t1),
                    h.stick_integrals(0.15, 1.5).between(t0, t1),
                );
                assert!((a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9);
            }
        }
        assert!(h.since(end / 2).mouse.len() < h.mouse.len());
    }

    #[test]
    fn old_history_is_dropped() {
        let mut h = InputHistory::new(None);
        h.on_mouse(1, 0, 0);
        h.on_mouse(1, 0, 1);
        h.on_mouse(1, 0, KEEP_US + 10);
        assert_eq!(h.mouse.len(), 2);
        assert_eq!(h.mouse_at(KEEP_US + 10), (3, 0));
    }

    #[test]
    fn stick_integrals_since_matches_since_and_reuses_scratch_buffers() {
        let mut seed = 0x51a7_c0deu32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut h = InputHistory::new(Some(0));
        let mut t = 10_000u64;
        for _ in 0..2_000 {
            t += u64::from(next() % 2_001);
            // Populate mouse heavily too; `stick_integrals_since` must never clone mouse entries.
            h.on_mouse(next() as i16 % 40, next() as i16 % 40, t);
            if next() % 2 == 0 {
                h.on_controller(0, (next() as i16, next() as i16), t);
            }
        }
        let end = t;
        let mut scratch = StickIntegralScratch::default();

        // Warm scratch capacity on the earliest cutoff (`0`), then verify subsequent curves and
        // narrower cutoffs reuse the exact same heap allocations without reallocating.
        let _ = h.stick_integrals_since(0, 0.15, 1.0, &mut scratch);
        let warmed = scratch.buffer_ptrs_and_caps();
        assert!(warmed.1 > 0 && warmed.3 > 0);

        for cutoff in [0, end / 4, end / 2, end - 50_000, end + 10_000] {
            let reference = h.since(cutoff);
            for (deadzone, exponent) in [(0.05, 1.0), (0.15, 1.5), (0.20, 2.0)] {
                let ref_int = reference.stick_integrals(deadzone, exponent);
                let fast = h.stick_integrals_since(cutoff, deadzone, exponent, &mut scratch);
                for _ in 0..200 {
                    let t0 = cutoff + u64::from(next()) % (end + 50_000 - cutoff.min(end));
                    let t1 = t0 + u64::from(next() % 220_000);
                    let a = ref_int.between(t0, t1);
                    let b = fast.between(t0, t1);
                    assert!(
                        (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9,
                        "cutoff={cutoff} {t0}..{t1}: {a:?} vs {b:?}"
                    );
                }
                assert_eq!(
                    scratch.buffer_ptrs_and_caps(),
                    warmed,
                    "scratch buffers must be reused without reallocating"
                );
            }
        }

        // Empty pad history produces zeroes cleanly.
        let empty = InputHistory::new(Some(0));
        assert_eq!(
            empty
                .stick_integrals_since(0, 0.1, 1.0, &mut scratch)
                .between(0, 1_000_000),
            [0.0; 2]
        );
    }
}
