//! Frame Warp 2's camera confidence: how sure the host is, frame by frame, that the player's
//! camera and not a menu, a cutscene or a pointer moves the picture, which a version 2 client
//! fades the whole shift by (`camera_confidence` of 0x5549).
//!
//! Three signals drop it at once:
//!
//! - a scene cut: consecutive thumbnails whose luma histograms or coarse block pictures no
//!   longer match ([`scene_change`], [`Scene::cut`]), held for [`CUT_HOLD_US`];
//! - a pointer on the host's screen (a menu, a pause), for as long as it shows;
//! - a residual spike: [`SPIKES`] chunks in a row in which the model in force predicted a move
//!   the picture did not make ([`Confidence::on_check`]), held for [`SPIKE_HOLD_US`] or until
//!   the picture follows the input again.
//!
//! The state machine (design 04): a stream starts warm from the game's saved prior or cold,
//! locks once a model fits, decays while a signal holds, and unlocks after
//! [`UNLOCK_AFTER_US`] of it until [`CONFIRM`] chunks in a row confirm the model again. The host
//! sends the confidence as it stands; the client shapes the fall and the rise.

use rubylight_protocol::frame_warp::Mask;
use rubylight_protocol::frame_warp_v2::meta_flags;

use super::motion::Thumbnail;

/// How long a scene cut holds the confidence at 0.
pub const CUT_HOLD_US: u64 = 200_000;
/// How long a residual spike holds it at 0 at least.
pub const SPIKE_HOLD_US: u64 = 150_000;
/// How long a visible cursor must stay completely stationary before confirmed camera turns
/// treat it as pinned (e.g. MMO right-click orbit or parked borderless cursor).
pub const CURSOR_PINNED_AFTER_US: u64 = 500_000;
/// Decaying this long is a menu or a cutscene that stays: the model counts as unlocked.
pub const UNLOCK_AFTER_US: u64 = 600_000;
/// Chunks in a row whose move the model missed that make a spike.
pub const SPIKES: u32 = 2;
/// Chunks in a row the model predicts well that confirm it after an unlock.
pub const CONFIRM: u32 = 2;
/// A chunk the model predicts less than this many thumbnail pixels of says nothing.
const CHECK_MIN: f64 = 2.0;
/// A chunk's explained share (against measured and predicted together) under which the model
/// missed it, and over which it confirms the model.
const MISSED: f64 = 0.0;
const CONFIRMED: f64 = 0.5;
/// Histogram bins over the luma codes.
const BINS: usize = 32;
/// Histograms that overlap less than this are another scene.
const HISTOGRAM_CUT: f32 = 0.5;
/// Block pictures that correlate less than this are another scene when the motion estimate
/// found no sure move between them either.
const CORRELATION_CUT: f32 = 0.25;
const MOTION_SURE: f32 = 0.3;
/// The coarse block picture: columns and rows.
const BLOCKS: (usize, usize) = (16, 9);
const BLOCK_COUNT: usize = BLOCKS.0 * BLOCKS.1;
/// The HUD's steadiness moves this far toward each new mask's overlap with the last.
const HUD_RATE: f32 = 0.5;

/// How alike two consecutive thumbnails are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scene {
    /// The overlap of their luma histograms, 0 to 1.
    pub histogram: f32,
    /// The correlation of their coarse block pictures, -1 to 1.
    pub correlation: f32,
}

impl Scene {
    /// Whether the picture cut to another scene: the histograms no longer overlap, or the block
    /// pictures no longer correlate and the motion estimate found no sure move (`None`: none
    /// at all) that would explain it.
    pub fn cut(&self, motion_confidence: Option<f32>) -> bool {
        self.histogram < HISTOGRAM_CUT
            || self.correlation < CORRELATION_CUT
                && motion_confidence.is_none_or(|c| c < MOTION_SURE)
    }
}

/// Precomputed per-thumbnail histogram and coarse block luma means for [`scene_change_stats`].
#[derive(Clone, Debug)]
pub(crate) struct ThumbnailStats {
    width: usize,
    height: usize,
    len: usize,
    at_us: u64,
    sample: [u8; 3],
    histogram: [u32; BINS],
    blocks: [f32; BLOCK_COUNT],
    block_mean: f32,
}

impl ThumbnailStats {
    pub(crate) fn matches(&self, t: &Thumbnail) -> bool {
        let len = t.luma.len();
        self.width == t.width
            && self.height == t.height
            && self.len == len
            && self.at_us == t.at_us
            && len > 0
            && self.sample == [t.luma[0], t.luma[len / 2], t.luma[len - 1]]
    }
}

/// Computes the luma histogram and coarse [`BLOCKS`] means of `t` without heap allocations.
pub(crate) fn thumbnail_stats(t: &Thumbnail) -> Option<ThumbnailStats> {
    if t.width == 0 || t.height == 0 || t.luma.is_empty() || t.luma.len() != t.width * t.height {
        return None;
    }
    const { assert!(BINS == 32) };
    let (columns, rows) = BLOCKS;

    // 4-way unrolled histogram breaks store-to-load forwarding stalls on flat regions.
    let mut h0 = [0u32; BINS];
    let mut h1 = [0u32; BINS];
    let mut h2 = [0u32; BINS];
    let mut h3 = [0u32; BINS];
    let (chunks, rem) = t.luma.as_chunks::<4>();
    for &[a, b, c, d] in chunks {
        h0[(a >> 3) as usize] += 1;
        h1[(b >> 3) as usize] += 1;
        h2[(c >> 3) as usize] += 1;
        h3[(d >> 3) as usize] += 1;
    }
    for &v in rem {
        h0[(v >> 3) as usize] += 1;
    }
    let mut histogram = [0u32; BINS];
    for i in 0..BINS {
        histogram[i] = h0[i] + h1[i] + h2[i] + h3[i];
    }

    // Exact block boundaries matching `idx = (coord * blocks) / dim` without per-pixel division.
    let x_edges: [usize; BLOCKS.0 + 1] = core::array::from_fn(|c| (c * t.width).div_ceil(columns));
    let y_edges: [usize; BLOCKS.1 + 1] = core::array::from_fn(|r| (r * t.height).div_ceil(rows));

    let mut sums = [0u32; BLOCK_COUNT];
    for r in 0..rows {
        let y0 = y_edges[r];
        let y1 = y_edges[r + 1];
        let block_row = r * columns;
        for y in y0..y1 {
            let row_slice = &t.luma[y * t.width..(y + 1) * t.width];
            for c in 0..columns {
                let mut span_sum = 0u32;
                for &value in &row_slice[x_edges[c]..x_edges[c + 1]] {
                    span_sum += u32::from(value);
                }
                sums[block_row + c] += span_sum;
            }
        }
    }

    let mut blocks = [0.0f32; BLOCK_COUNT];
    let mut sum_means = 0.0f32;
    for r in 0..rows {
        let bh = y_edges[r + 1] - y_edges[r];
        let block_row = r * columns;
        for c in 0..columns {
            let bw = x_edges[c + 1] - x_edges[c];
            let count = (bw * bh).max(1) as f32;
            let idx = block_row + c;
            let mean = sums[idx] as f32 / count;
            blocks[idx] = mean;
            sum_means += mean;
        }
    }
    let len = t.luma.len();
    Some(ThumbnailStats {
        width: t.width,
        height: t.height,
        len,
        at_us: t.at_us,
        sample: [t.luma[0], t.luma[len / 2], t.luma[len - 1]],
        histogram,
        blocks,
        block_mean: sum_means / BLOCK_COUNT as f32,
    })
}

/// How alike two thumbnails are from their precomputed [`ThumbnailStats`].
pub(crate) fn scene_change_stats(prev: &ThumbnailStats, cur: &ThumbnailStats) -> Option<Scene> {
    if (prev.width, prev.height) != (cur.width, cur.height) || prev.len != cur.len || cur.len == 0 {
        return None;
    }
    let overlap: u32 = prev
        .histogram
        .iter()
        .zip(&cur.histogram)
        .map(|(x, y)| (*x).min(*y))
        .sum();
    let histogram = overlap as f32 / cur.len as f32;
    let (ma, mb) = (prev.block_mean, cur.block_mean);
    let (mut ab, mut aa, mut bb) = (0.0f32, 0.0f32, 0.0f32);
    for (x, y) in prev.blocks.iter().zip(&cur.blocks) {
        ab += (x - ma) * (y - mb);
        aa += (x - ma) * (x - ma);
        bb += (y - mb) * (y - mb);
    }
    // Two plain pictures (a black screen) match when their levels do.
    let correlation = if aa < 1e-3 || bb < 1e-3 {
        if aa < 1e-3 && bb < 1e-3 && (ma - mb).abs() < 8.0 {
            1.0
        } else {
            0.0
        }
    } else {
        ab / (aa * bb).sqrt()
    };
    Some(Scene {
        histogram,
        correlation,
    })
}

/// How alike `prev` and `cur` are; `None` when their sizes differ.
pub fn scene_change(prev: &Thumbnail, cur: &Thumbnail) -> Option<Scene> {
    if (prev.width, prev.height) != (cur.width, cur.height)
        || prev.luma.len() != cur.luma.len()
        || cur.luma.is_empty()
    {
        return None;
    }
    let prev = thumbnail_stats(prev)?;
    let cur = thumbnail_stats(cur)?;
    scene_change_stats(&prev, &cur)
}

/// The calibration and confidence states of design 04.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Off: no work.
    Disabled,
    /// Started from the game's saved prior, waiting for the first turn to confirm it.
    WarmPrior,
    /// Learning from nothing (no prior, or one this stream's turns disagreed with).
    ColdAcquiring,
    /// A model fits and nothing says otherwise.
    Locked,
    /// A model fits, but a cut, a pointer or a spike says the camera is not what moves now.
    ConfidenceDecaying,
    /// That lasted: a new turn has to confirm the model.
    Unlocked,
}

/// The confidence and its state machine (see the module documentation).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Confidence {
    state: State,
    cursor: bool,
    cursor_pos: Option<[i32; 2]>,
    cursor_recent: [[i32; 2]; 4],
    cursor_recent_len: usize,
    cursor_anchor: Option<[i32; 2]>,
    cursor_recenter_hits: u32,
    cursor_still_since_us: Option<u64>,
    cursor_pinned: bool,
    cursor_confirms: u32,
    cut_until_us: Option<u64>,
    spike_until_us: Option<u64>,
    spikes: u32,
    confirms: u32,
    pitch_misses: u32,
    pitch_clamped_until_us: Option<u64>,
    decaying_since_us: Option<u64>,
    value: f32,
}

impl Confidence {
    /// A stream that starts from a saved prior (`warm`) or from nothing.
    pub fn new(warm: bool) -> Self {
        Self {
            state: if warm {
                State::WarmPrior
            } else {
                State::ColdAcquiring
            },
            cursor: false,
            cursor_pos: None,
            cursor_recent: [[0; 2]; 4],
            cursor_recent_len: 0,
            cursor_anchor: None,
            cursor_recenter_hits: 0,
            cursor_still_since_us: None,
            cursor_pinned: false,
            cursor_confirms: 0,
            cut_until_us: None,
            spike_until_us: None,
            spikes: 0,
            confirms: 0,
            pitch_misses: 0,
            pitch_clamped_until_us: None,
            decaying_since_us: None,
            value: 0.0,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// The confidence, 0 to 1, as of the last [`Self::update`].
    pub fn value(&self) -> f32 {
        self.value
    }

    /// The host's pointer shows (`true`) or not (without position tracking).
    pub fn on_cursor(&mut self, visible: bool) {
        self.cursor = visible;
        self.cursor_pos = None;
        self.cursor_recent_len = 0;
        self.cursor_anchor = None;
        self.cursor_recenter_hits = 0;
        self.cursor_still_since_us = None;
        self.cursor_pinned = false;
        self.cursor_confirms = 0;
    }

    /// The host's pointer position (`Some([x, y])` when visible, `None` when hidden) at `at_us`.
    /// Appearance or any movement immediately gates Frame Warp; a cursor that stays stationary
    /// for [`CURSOR_PINNED_AFTER_US`] — or repeatedly snaps back to the same `SetCursorPos`
    /// recenter anchor — while camera turns confirm the model is treated as pinned until it
    /// roams freely.
    pub fn on_cursor_pos(&mut self, pos: Option<[i32; 2]>, at_us: u64) {
        const RECENTER_RADIUS_PX: i32 = 48;
        match pos {
            None => {
                self.cursor = false;
                self.cursor_pos = None;
                self.cursor_recent_len = 0;
                self.cursor_anchor = None;
                self.cursor_recenter_hits = 0;
                self.cursor_still_since_us = None;
                self.cursor_pinned = false;
                self.cursor_confirms = 0;
            }
            Some(p) => {
                self.cursor = true;
                if self.cursor_pos == Some(p) {
                    return;
                }
                let within_anchor = self.cursor_anchor.is_some_and(|a| {
                    (p[0] - a[0]).abs() <= RECENTER_RADIUS_PX
                        && (p[1] - a[1]).abs() <= RECENTER_RADIUS_PX
                });
                if self.cursor_anchor == Some(p) && self.cursor_pos.is_some() {
                    // Pointer snapped back to its exact recenter anchor (`SetCursorPos` mouse-look).
                    self.cursor_recenter_hits = self.cursor_recenter_hits.saturating_add(1);
                    self.cursor_recent_len = 0;
                    self.cursor_pos = Some(p);
                    return;
                }
                if self.cursor_recenter_hits >= 2 && within_anchor {
                    // Actively recentering around the anchor: keep `cursor_still_since_us` and
                    // `cursor_pinned` intact while staying within the small recenter box.
                    self.cursor_pos = Some(p);
                    return;
                }
                if within_anchor && self.cursor_recent[..self.cursor_recent_len].contains(&p) {
                    // First sample caught a transient offset inside the recenter box; revisiting
                    // an in-box pixel identifies the true recenter anchor without hijacking an
                    // already-confirmed anchor (`cursor_recenter_hits >= 2` returns above).
                    self.cursor_anchor = Some(p);
                    self.cursor_recenter_hits = 1;
                    self.cursor_recent_len = 0;
                    self.cursor_pos = Some(p);
                    return;
                }
                if !within_anchor || self.cursor_anchor.is_none() {
                    self.cursor_anchor = Some(p);
                    self.cursor_recenter_hits = 0;
                    self.cursor_recent_len = 0;
                } else {
                    if self.cursor_recent_len < self.cursor_recent.len() {
                        self.cursor_recent[self.cursor_recent_len] = p;
                        self.cursor_recent_len += 1;
                    } else {
                        self.cursor_recent.rotate_left(1);
                        self.cursor_recent[self.cursor_recent.len() - 1] = p;
                    }
                }
                self.cursor_pos = Some(p);
                self.cursor_still_since_us = Some(at_us);
                self.cursor_pinned = false;
                self.cursor_confirms = 0;
            }
        }
    }

    /// Whether a visible, non-pinned OS pointer is currently pausing Frame Warp.
    pub fn cursor(&self) -> bool {
        self.cursor && !self.cursor_pinned
    }

    /// The thumbnail captured at `at_us` cut to another scene.
    pub fn on_cut(&mut self, at_us: u64) {
        self.cut_until_us = Some(at_us + CUT_HOLD_US);
    }

    /// A chunk's `measured` move against what the model in force `predicted` for its input
    /// (thumbnail pixels), at `at_us`.
    pub fn on_check(&mut self, measured: [f64; 2], predicted: [f64; 2], at_us: u64) {
        let size = predicted[0].hypot(predicted[1]);
        if size < CHECK_MIN {
            return;
        }
        // Per-axis vertical pitch-stop detection: if the player pushes vertical pitch while
        // the camera is clamped at +/-89 deg, suppress vertical warp independently without
        // dropping horizontal yaw warp when yaw still tracks the scene.
        let axis_share = |m: f64, p: f64| {
            let r = (m - p).powi(2);
            let t = 0.5 * (m * m + p * p);
            1.0 - r / t.max(1e-9)
        };
        let pitch_stalled = predicted[1].abs() >= CHECK_MIN
            && (measured[1].abs() < predicted[1].abs() * 0.25
                || (measured[1] * predicted[1] < 0.0
                    && measured[1].abs() < predicted[1].abs() * 0.35));
        if pitch_stalled {
            self.pitch_misses += 1;
            if self.pitch_misses >= SPIKES {
                self.pitch_clamped_until_us = Some(at_us + SPIKE_HOLD_US);
            }
        } else if predicted[1].abs() >= CHECK_MIN {
            self.pitch_misses = 0;
            if axis_share(measured[1], predicted[1]) >= CONFIRMED {
                self.pitch_clamped_until_us = None;
            }
        }

        let yaw_ok =
            predicted[0].abs() >= CHECK_MIN && axis_share(measured[0], predicted[0]) >= CONFIRMED;
        if pitch_stalled && yaw_ok {
            // Yaw still matches cleanly; let PITCH_CLAMPED gate Y without tripping a global spike.
            self.spikes = 0;
            self.confirms += 1;
            if self.confirms >= CONFIRM {
                self.spike_until_us = None;
            }
            if self.cursor
                && !self.cursor_pinned
                && self
                    .cursor_still_since_us
                    .is_some_and(|since| at_us.saturating_sub(since) >= CURSOR_PINNED_AFTER_US)
            {
                self.cursor_confirms += 1;
                if self.cursor_confirms >= CONFIRM {
                    self.cursor_pinned = true;
                }
            }
            return;
        }

        let residual: f64 = (0..2).map(|a| (measured[a] - predicted[a]).powi(2)).sum();
        let total: f64 = (0..2)
            .map(|a| measured[a] * measured[a] + predicted[a] * predicted[a])
            .sum::<f64>()
            * 0.5;
        let share = 1.0 - residual / total.max(1e-9);
        if share < MISSED {
            self.confirms = 0;
            self.cursor_confirms = 0;
            self.spikes += 1;
            if self.spikes >= SPIKES {
                self.spike_until_us = Some(at_us + SPIKE_HOLD_US);
                self.cursor_pinned = false;
            }
        } else {
            self.spikes = 0;
            if share >= CONFIRMED {
                self.confirms += 1;
                if self.confirms >= CONFIRM {
                    self.spike_until_us = None;
                }
                if self.cursor
                    && !self.cursor_pinned
                    && self
                        .cursor_still_since_us
                        .is_some_and(|since| at_us.saturating_sub(since) >= CURSOR_PINNED_AFTER_US)
                {
                    self.cursor_confirms += 1;
                    if self.cursor_confirms >= CONFIRM {
                        self.cursor_pinned = true;
                    }
                }
            }
        }
    }

    /// Whether vertical pitch is currently clamped at `now_us`.
    pub fn pitch_clamped(&self, now_us: u64) -> bool {
        self.pitch_clamped_until_us
            .is_some_and(|until| now_us < until)
    }

    /// Whether a signal holds the confidence down at `now_us`.
    fn gated(&self, now_us: u64) -> bool {
        self.cursor()
            || self.cut_until_us.is_some_and(|until| now_us < until)
            || self.spike_until_us.is_some_and(|until| now_us < until)
    }

    /// Moves the state machine to `now_us`: whether a model is `locked`, whether the fit
    /// still runs from the saved prior (`warm`), and the best fit's explained share while none
    /// is locked. Returns the confidence.
    pub fn update(&mut self, locked: bool, warm: bool, fit: f64, now_us: u64) -> f32 {
        let gated = self.gated(now_us);
        self.state = match self.state {
            State::Disabled => State::Disabled,
            State::WarmPrior | State::ColdAcquiring if locked && gated => {
                self.decaying_since_us = Some(now_us);
                self.confirms = 0;
                State::ConfidenceDecaying
            }
            State::WarmPrior | State::ColdAcquiring if locked => State::Locked,
            State::WarmPrior if !warm => State::ColdAcquiring,
            state @ (State::WarmPrior | State::ColdAcquiring) => state,
            State::Locked | State::ConfidenceDecaying | State::Unlocked if !locked => {
                State::ColdAcquiring
            }
            State::Locked if gated => {
                self.decaying_since_us = Some(now_us);
                self.confirms = 0;
                State::ConfidenceDecaying
            }
            State::Locked => State::Locked,
            State::ConfidenceDecaying if !gated => State::Locked,
            State::ConfidenceDecaying
                if self
                    .decaying_since_us
                    .is_some_and(|since| now_us.saturating_sub(since) > UNLOCK_AFTER_US) =>
            {
                State::Unlocked
            }
            State::ConfidenceDecaying => State::ConfidenceDecaying,
            State::Unlocked if !gated && self.confirms >= CONFIRM => State::Locked,
            State::Unlocked => State::Unlocked,
        };
        self.value = match self.state {
            State::Locked => 1.0,
            State::WarmPrior | State::ColdAcquiring if !gated => fit.clamp(0.0, 1.0) as f32,
            _ => 0.0,
        };
        self.value
    }

    /// The meta flags the signals set at `now_us`.
    pub fn flags(&self, now_us: u64) -> u8 {
        let mut flags = 0;
        if self.cut_until_us.is_some_and(|until| now_us < until) {
            flags |= meta_flags::SCENE_CUT;
        }
        if self.cursor() {
            flags |= meta_flags::CURSOR_VISIBLE_PAUSE;
        }
        if self.pitch_clamped(now_us) {
            flags |= meta_flags::PITCH_CLAMPED;
        }
        flags
    }
}

/// How steady the HUD mask is: each mask the GPU's pass delivers compared with the one before
/// (the share of their cells that agree, of those either marks), smoothed. The GPU pass itself
/// is unchanged (no second pass scores stability on the GPU): the masks it already sends are the
/// temporal history.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HudStability {
    last: Option<Mask>,
    value: f32,
}

impl HudStability {
    /// A new mask, laid over the picture as the client gets it.
    pub fn observe(&mut self, mask: &Mask) {
        self.value = match &self.last {
            Some(last) if (last.width, last.height) == (mask.width, mask.height) => {
                let (both, either) = last.words.iter().zip(&mask.words).fold(
                    (0u32, 0u32),
                    |(both, either), (a, b)| {
                        (both + (a & b).count_ones(), either + (a | b).count_ones())
                    },
                );
                let agreement = if either == 0 {
                    1.0
                } else {
                    both as f32 / either as f32
                };
                self.value + (agreement - self.value) * HUD_RATE
            }
            // The first mask, or one of another size, says nothing yet.
            _ => 0.0,
        };
        self.last = Some(mask.clone());
    }

    /// 0 to 1; 0 before two masks of one size came.
    pub fn value(&self) -> f32 {
        self.value
    }

    /// Whether a mask has come.
    pub fn known(&self) -> bool {
        self.last.as_ref().is_some_and(|m| !m.is_clear())
    }
}

#[cfg(test)]
mod tests;
