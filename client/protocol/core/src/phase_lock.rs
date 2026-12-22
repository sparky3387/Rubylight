//! Phase lock: the host times its frames so they reach the client just before the client's
//! display latch, at the client's exact refresh period.
//!
//! Without it, a 120 Hz host and a 120 Hz phone run on separate clocks: frames reach the
//! phone at a phase that drifts slowly (one full refresh every ~50 s for 120.02 against
//! 120.00 Hz), so each frame waits anywhere from nothing to a whole refresh for the next
//! latch, and the wait changes from minute to minute.
//!
//! The client measures, for every frame it is ready to show, its *slack*: the time from
//! "ready" to the next latch deadline. Every half second it sends a [`Report`] built by
//! [`SlackWindow`]. The host feeds reports to [`PhaseLock`], which nudges the interval
//! between captured frames so the early edge of the slack distribution settles at a small
//! safety margin, and follows the client's refresh period.

/// Control-stream message type of a [`Report`] (client to host).
pub const REPORT_MESSAGE_TYPE: u16 = 0x5530;
/// Encoded size of a [`Report`].
pub const REPORT_BYTES: usize = 16;
const REPORT_VERSION: u8 = 1;

/// Slack statistics of the frames a client showed during one window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Frames in the window.
    pub frames: u16,
    /// The client's display refresh period, in nanoseconds of the client's clock.
    pub period_ns: u32,
    /// Slack of the earliest-to-latch tenth of frames (10th percentile), in nanoseconds.
    /// Negative when those frames reach the client after the latch they were closest to.
    pub lead_ns: i32,
    /// Spread of the slack between its 10th and 90th percentile, in nanoseconds.
    pub spread_ns: u32,
}

impl Report {
    /// Explicit release sentinel (`frames = 0, period_ns = 0`): tells a host that understands it
    /// to drop Phase Lock at once (e.g. when a VRR-launched client restores active adaptive sync)
    /// without waiting for the 3 s report timeout. Older hosts reject `period_ns == 0` in
    /// [`Self::decode`] and fall back to their normal timeout.
    pub const RELEASE: Self = Self {
        frames: 0,
        period_ns: 0,
        lead_ns: 0,
        spread_ns: 0,
    };

    /// True when `data` is the explicit [`Self::RELEASE`] payload.
    pub fn is_release(data: &[u8]) -> bool {
        data.len() >= REPORT_BYTES
            && data[0] == REPORT_VERSION
            && data[1] == 0
            && data[2..REPORT_BYTES].iter().all(|&b| b == 0)
    }

    /// True when this struct equals the explicit [`Self::RELEASE`] sentinel.
    pub const fn is_release_report(&self) -> bool {
        self.frames == 0 && self.period_ns == 0 && self.lead_ns == 0 && self.spread_ns == 0
    }

    /// Little-endian wire form: version, reserved, frames, period, lead, spread.
    pub fn encode(&self) -> [u8; REPORT_BYTES] {
        let mut out = [0; REPORT_BYTES];
        out[0] = REPORT_VERSION;
        out[2..4].copy_from_slice(&self.frames.to_le_bytes());
        out[4..8].copy_from_slice(&self.period_ns.to_le_bytes());
        out[8..12].copy_from_slice(&self.lead_ns.to_le_bytes());
        out[12..16].copy_from_slice(&self.spread_ns.to_le_bytes());
        out
    }

    /// Parses a report; longer payloads from newer clients are accepted, unknown versions
    /// and implausible values are not.
    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < REPORT_BYTES || data[0] != REPORT_VERSION {
            return None;
        }
        let u32_at =
            |at: usize| u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
        let report = Self {
            frames: u16::from_le_bytes([data[2], data[3]]),
            period_ns: u32_at(4),
            lead_ns: u32_at(8) as i32,
            spread_ns: u32_at(12),
        };
        // 24 to 500 Hz, and slack within one refresh.
        let plausible = (2_000_000..=41_700_000).contains(&report.period_ns)
            && report.frames > 0
            && report.lead_ns.unsigned_abs() <= report.period_ns
            && report.spread_ns <= report.period_ns;
        plausible.then_some(report)
    }
}

/// Client side: collects the slack of each frame and summarises a window into a [`Report`].
#[derive(Clone, Debug)]
pub struct SlackWindow {
    samples: [i64; Self::CAPACITY],
    count: usize,
    period_ns: i64,
}

impl Default for SlackWindow {
    fn default() -> Self {
        Self {
            samples: [0; Self::CAPACITY],
            count: 0,
            period_ns: 0,
        }
    }
}

impl SlackWindow {
    /// Enough for half a second at 500 fps; later frames in a full window are dropped.
    pub const CAPACITY: usize = 256;

    /// Records one frame: `slack_ns` is the time from the frame being ready to the next latch
    /// deadline, `period_ns` the display refresh period at that moment.
    pub fn push(&mut self, slack_ns: i64, period_ns: i64) {
        if period_ns <= 0 {
            return;
        }
        if period_ns != self.period_ns {
            // A refresh-rate change makes earlier samples meaningless.
            self.count = 0;
            self.period_ns = period_ns;
        }
        if self.count < Self::CAPACITY {
            let value = i128::from(slack_ns).rem_euclid(i128::from(period_ns)) as i64;
            self.samples[self.count] = value;
            self.count += 1;
        }
    }

    /// Frames recorded since the last report.
    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// [`report`](Self::report) for a window that took `elapsed_ns` of client time since the
    /// last report (zero or less: unknown, the plain report).
    ///
    /// When the stream had a frame for nearly every refresh (90% or more), a frame that misses
    /// its latch waits a whole refresh and lands on the next frame's refresh: one of the two is
    /// never shown. At 60 fps on a 60 Hz screen that is 16.7 ms and a dropped frame per miss,
    /// against 8.3 ms and no drop at 60 fps on 120 Hz. The early edge is then reported lower by
    /// a quarter of the spread, so the host keeps it further from the latch: about the 3rd
    /// percentile at the margin instead of the 10th, still from percentiles that one stray
    /// frame cannot move.
    pub fn report_over(&mut self, min_frames: usize, elapsed_ns: i64) -> Option<Report> {
        let frames = self.count as i64;
        let period = self.period_ns;
        let mut report = self.report(min_frames)?;
        if elapsed_ns > 0
            && i128::from(frames) * i128::from(period) * 10 >= i128::from(elapsed_ns) * 9
        {
            // The host keeps the edge at its margin or a quarter of the spread (capped at a third
            // of the refresh); with the extra room the whole cluster must still fit in half a
            // refresh, or its earliest frames would read as late ones across the wrap and the lock
            // would lose the cluster.
            let spread = i64::from(report.spread_ns);
            let target = PhaseLock::target_ns(PhaseLock::DEFAULT_MARGIN_NS, spread, period);
            let room = (period / 2 - spread - target).max(0);
            let lead = i128::from(report.lead_ns) - i128::from((spread / 4).min(room));
            report.lead_ns = wrap_half_i128(lead, i128::from(period)) as i32;
        }
        Some(report)
    }

    /// Summarises and clears the window. Needs at least `min_frames` frames.
    ///
    /// Slack is circular: a frame that just missed a latch has almost a full refresh of
    /// slack until the next one, yet sits right next to frames that just made it. So the
    /// samples are centred on their circular mean before taking percentiles, which keeps
    /// such a cluster together instead of splitting it across both ends of the refresh.
    pub fn report(&mut self, min_frames: usize) -> Option<Report> {
        let count = self.count;
        self.count = 0;
        if count < min_frames.max(1) {
            return None;
        }
        let period = self.period_ns;
        let period_wide = i128::from(period);
        let samples = &mut self.samples[..count];
        let centre = circular_mean(samples, period);
        for sample in samples.iter_mut() {
            // Deviation from the centre, in (-period/2, period/2].
            *sample = wrap_half_i128(i128::from(*sample) - i128::from(centre), period_wide) as i64;
        }
        samples.sort_unstable();
        let percentile = |p: usize| samples[(count - 1) * p / 100];
        let low = percentile(10);
        let high = percentile(90);
        // The centre itself is ambiguous by whole periods; express the low tail as slack in
        // (-period/2, period/2] so a cluster straddling the latch reads as slightly late.
        let lead = wrap_half_i128(i128::from(centre) + i128::from(low), period_wide);
        Some(Report {
            frames: count.min(u16::MAX as usize) as u16,
            period_ns: period.clamp(0, u32::MAX as i64) as u32,
            lead_ns: lead.clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32,
            spread_ns: (i128::from(high) - i128::from(low)).clamp(0, i128::from(u32::MAX)) as u32,
        })
    }
}

/// Wraps `value` into `(-period / 2, period / 2]` without intermediate `i64` overflow.
fn wrap_half_i128(value: i128, period: i128) -> i128 {
    let mut wrapped = value.rem_euclid(period);
    if wrapped > period / 2 {
        wrapped -= period;
    }
    wrapped
}

/// Wraps `value` into `(-period / 2, period / 2]`.
fn wrap_half(value: i64, period: i64) -> i64 {
    wrap_half_i128(i128::from(value), i128::from(period)) as i64
}

/// Circular mean of values in [0, period), without floating-point trigonometry: the mean of
/// the samples after rotating them so the largest gap between neighbours sits at the wrap.
fn circular_mean(samples: &[i64], period: i64) -> i64 {
    let mut sorted = [0i64; SlackWindow::CAPACITY];
    let sorted = &mut sorted[..samples.len()];
    sorted.copy_from_slice(samples);
    sorted.sort_unstable();
    // The largest gap between neighbours (including the wrap from last to first) marks
    // where the cluster ends; start counting just after it.
    let mut start = 0;
    let mut widest =
        i128::from(sorted[0]) + i128::from(period) - i128::from(sorted[sorted.len() - 1]);
    for i in 1..sorted.len() {
        let gap = i128::from(sorted[i]) - i128::from(sorted[i - 1]);
        if gap > widest {
            widest = gap;
            start = i;
        }
    }
    let origin = sorted[start];
    let period_wide = i128::from(period);
    let total: i128 = sorted
        .iter()
        .map(|&value| (i128::from(value) - i128::from(origin)).rem_euclid(period_wide))
        .sum();
    ((i128::from(origin) + total / sorted.len() as i128).rem_euclid(period_wide)) as i64
}

/// Host side: turns reports into the interval between the frames the host captures.
#[derive(Clone, Debug)]
pub struct PhaseLock {
    /// Slack the early edge of the distribution should keep before the latch.
    margin_ns: i64,
    /// Client refresh period from the latest report; 0 until the first report.
    period_ns: i64,
    /// Slow per-frame correction that absorbs the clock-rate difference.
    trim_ns: i64,
    /// Phase shift still to apply, spread over the next frames.
    pending_ns: i64,
    /// Phase error of the previous report.
    error_ns: i64,
    /// How far frames move when the host takes a later picture of the source, when it cannot
    /// take an earlier one; 0 when frames move by any amount ([`Self::set_step`]).
    step_ns: i64,
    /// Upper bound on pictures moved in one discrete step (so a multi-refresh client never moves
    /// a whole stream frame or more in one correction); `i64::MAX` when unbounded.
    max_step_count: i64,
    /// Frames before [`Self::pending_ns`] applies, so a picture move lands when it is due.
    hold_frames: i64,
    /// Frames since the last move of a picture.
    since_move: i64,
    /// Lead just before a picture moved. A fractional hold can move the latch
    /// with the picture, leaving the lead unchanged.
    lead_before_move_ns: Option<i64>,
    locked: bool,
    /// How much earlier frames reach the client each frame at an interval of exactly the
    /// client's period: the trim that holds them in place. Measured from report to report and
    /// smoothed; `None` until two narrow windows in a row.
    drift_ns: Option<i64>,
    /// The early edge of the last report the drift was measured from, and the frames, elapsed
    /// nominal time, and interval past the period given since.
    drift_lead_ns: Option<i64>,
    drift_frames: i64,
    drift_elapsed_ns: i64,
    drift_shift_ns: i64,
    /// Phase-step portion (excluding trim) applied since `drift_lead_ns`, used to defer one
    /// drift update across a large negative pull whose pre-correction tail still pins the 10th
    /// percentile.
    drift_step_ns: i64,
    /// Consecutive wrapped or wide-spread reports whose trim update was skipped.
    skipped_trim: u8,
}

impl Default for PhaseLock {
    fn default() -> Self {
        Self::new(Self::DEFAULT_MARGIN_NS)
    }
}

impl PhaseLock {
    /// Covers decode-time and network jitter that the 10th percentile does not.
    pub const DEFAULT_MARGIN_NS: i64 = 1_500_000;
    /// Largest change to one frame interval, so motion never visibly stutters. A move of a
    /// picture ([`Self::set_step`]) applies at once: the frame shows a later picture anyway.
    pub const MAX_STEP_NS: i64 = 250_000;
    /// Share of the measured phase error corrected per report.
    const GAIN_NUM: i64 = 1;
    const GAIN_DEN: i64 = 2;
    /// Share of the error per frame added to the clock-rate trim per report.
    const TRIM_DEN: i64 = 16;
    /// Share of the gap to the measured drift the trim closes per report.
    const FOLLOW_DEN: i64 = 4;
    /// Weight of a new sample in the measured drift.
    const DRIFT_DEN: i64 = 4;
    /// Maximum physical display refreshes across a skipped/suppressed multi-window drift span
    /// before half-refresh aliasing is possible under plausible clock drift (~2,500 ppm -> 133
    /// refreshes <= 1/3 refresh, regardless of stream FPS vs display Hz ratio).
    const MAX_SKIPPED_DRIFT_REFRESHES: i64 = 133;
    /// Maximum physical display refreshes in a single consecutive report span (covers 480 Hz
    /// 500 ms + 25% jitter).
    const MAX_CONSECUTIVE_DRIFT_REFRESHES: i64 = 300;

    pub fn new(margin_ns: i64) -> Self {
        Self {
            margin_ns,
            period_ns: 0,
            trim_ns: 0,
            pending_ns: 0,
            error_ns: 0,
            step_ns: 0,
            max_step_count: i64::MAX,
            hold_frames: 0,
            since_move: i64::MAX,
            lead_before_move_ns: None,
            locked: false,
            drift_ns: None,
            drift_lead_ns: None,
            drift_frames: 0,
            drift_elapsed_ns: 0,
            drift_shift_ns: 0,
            drift_step_ns: 0,
            skipped_trim: 0,
        }
    }

    /// How far frames move when the host takes the source's next picture instead of the one
    /// it would, while it cannot take the one before: every second picture of a 120 fps game at
    /// 60 fps moves a whole picture later or not at all. 0 when frames move by any amount, the
    /// default. The host's `PhaseSync` decides; call once per frame.
    pub fn set_step(&mut self, step_ns: i64) {
        self.set_step_with_max(step_ns, i64::MAX);
    }

    /// Like [`Self::set_step`], also capping the number of source pictures a single discrete move
    /// may advance (`max_steps`, e.g. `pictures - 1` so a move never spans a full stream frame).
    pub fn set_step_with_max(&mut self, step_ns: i64, max_steps: i64) {
        let step_ns = step_ns.max(0);
        let max_steps = if step_ns > 0 {
            max_steps.max(1)
        } else {
            i64::MAX
        };
        // Any change in step mode or step size (including 2x <-> 3x source transitions) drops
        // in-flight corrections from the previous geometry so an 8.33 ms move cannot apply after
        // switching to a 5.56 ms picture cadence. Step mode has no trim (the source sets the
        // rate), from the first frame on, not only from the next report.
        if self.step_ns != step_ns || self.max_step_count != max_steps {
            self.pending_ns = 0;
            self.hold_frames = 0;
            self.lead_before_move_ns = None;
            if step_ns > 0 {
                self.trim_ns = 0;
            }
        }
        self.step_ns = step_ns;
        self.max_step_count = max_steps;
    }

    /// True once a plausible report has arrived.
    pub fn locked(&self) -> bool {
        self.locked
    }

    /// The client's refresh period, once known.
    pub fn period_ns(&self) -> Option<i64> {
        self.locked.then_some(self.period_ns)
    }

    /// Active discrete source-picture step size in nanoseconds, or `0` in continuous mode.
    pub fn step_ns(&self) -> i64 {
        self.step_ns
    }

    /// Target slack before the latch for a refresh `period_ns` and `spread_ns`.
    /// Capped at a third of the refresh so high-refresh displays (240/360/480 Hz) always keep a
    /// reachable target inside `(0, period / 2)`.
    fn target_ns(margin_ns: i64, spread_ns: i64, period_ns: i64) -> i64 {
        margin_ns.max(spread_ns / 4).min(period_ns / 3)
    }

    /// Largest per-frame clock-rate trim: at most 1% of the refresh and never more than a sixth
    /// of a refresh across one report window (`frames`), so a pinned trim can neither wrap past
    /// half a refresh between reports nor spread the window past half a refresh on high-Hz
    /// displays (90/120/240/480 Hz).
    fn trim_limit_ns(period_ns: i64, frames: i64) -> i64 {
        let window = frames.max(1);
        (period_ns / 100).min(period_ns / (6 * window)).max(1)
    }

    /// Applies one client report.
    pub fn on_report(&mut self, report: &Report) {
        let period = i64::from(report.period_ns);
        if period <= 0 {
            // No refresh to lock to; a decoded report always has one.
            return;
        }
        let restart = !self.locked || period != self.period_ns;
        if restart {
            // A new client refresh rate: start over.
            *self = Self {
                step_ns: self.step_ns,
                max_step_count: self.max_step_count,
                ..Self::new(self.margin_ns)
            };
        }
        self.period_ns = period;
        self.locked = true;
        let lead = i64::from(report.lead_ns);
        let spread = i64::from(report.spread_ns);
        // A wide spread needs more room than the fixed margin, capped at a third of the refresh.
        let target = Self::target_ns(self.margin_ns, spread, period);
        // Circular error in (-period/2, period/2] so early frames past period/2 never flip sign.
        let error = wrap_half(lead - target, period);
        // Positive error: frames arrive too early, so capture them later. Earlier corrections
        // still in flight are replaced, not added, because the report already reflects them
        // only partially.
        self.pending_ns = error * Self::GAIN_NUM / Self::GAIN_DEN;
        self.hold_frames = 0;
        let previous = core::mem::replace(&mut self.error_ns, error);
        // The frames went round the refresh since the last report, or one window was off.
        let jumped = !restart && (error - previous).abs() > period / 2;
        // A window across a move of a picture (below) shows neither place.
        let window = i64::from(report.frames);
        let frames = window.max(1);
        let limit = Self::trim_limit_ns(period, frames);
        let recent_move = self.since_move < window + window / 2;
        let across = recent_move && spread > period / 4;
        if let Some(before) = self.lead_before_move_ns.filter(|_| !across) {
            // A 120 fps game at 60 fps on 120 Hz can move its held turn one refresh
            // later along with the picture. Spending another picture every report
            // then gains no room before the latch. Allow a little jitter around
            // the old lead (under 0.7 ms for a picture at 120 fps).
            let distance = wrap_half(self.step_ns, period).abs();
            if spread > period / 4 || wrap_half(lead - before, period).abs() >= distance / 12 {
                self.lead_before_move_ns = None;
            } else if recent_move {
                // This report may still describe frames from before the move.
                // Keep the expected shift for the next drift sample.
                self.pending_ns = 0;
                return;
            } else {
                // The latch moved too. The unchanged lead is not clock drift.
                self.drift_shift_ns = 0;
            }
        }
        let mut gap_rebased = false;
        if spread > period / 2 {
            // Frames all over the refresh (a busy host): do not chase scattered noise with
            // proportional or whole-picture moves, and measure drift afresh from the next
            // concentrated window.
            self.pending_ns = 0;
            self.drift_lead_ns = None;
            self.drift_frames = 0;
            self.drift_elapsed_ns = 0;
            self.drift_shift_ns = 0;
            self.drift_step_ns = 0;
        } else if !across {
            let outlier_jump = jumped
                && self.step_ns == 0
                && self.drift_lead_ns.is_none_or(|prev| {
                    wrap_half(lead - prev + self.drift_shift_ns, period).abs() > period / 4
                });
            // A substantial negative pull in continuous mode leaves pre-correction frames in the
            // pipeline/RTT tail that can pin the next window's 10th percentile for one report;
            // span across that single transition window so drift isn't biased negative.
            let pull_lag = self.step_ns == 0
                && self.drift_lead_ns.is_some()
                && self.drift_frames > 0
                && self.drift_frames <= frames.saturating_add(frames / 4)
                && self.drift_step_ns < -(period / 16);
            if !outlier_jump && !pull_lag {
                gap_rebased = self.measure_drift(lead, period, limit, frames);
            }
        }
        if self.step_ns > 0 {
            // Frames move only later, a picture at a time. Chased from below, the margin asked
            // for earlier frames that never came: the trim ran to its limit while the frames
            // stayed up to a picture late, most of them missing their latch. So frames hold the
            // earliest place with their early edge at the margin or past it, and move a picture
            // later only when that place is gone: frames drifting later move on to the next
            // latch when their early edge would drop under the margin, and frames drifting
            // earlier move once a whole picture of room has opened above it. A quarter of the
            // margin on top keeps two places a picture apart from taking turns. With whole
            // refreshes per picture there is nothing to move. No trim either way: the source
            // sets the rate.
            let phase_step = self.step_ns % period;
            self.trim_ns = 0;
            self.pending_ns = 0;
            if spread > period / 2
                || phase_step == 0
                || phase_step < period / 16
                || phase_step > period - period / 16
                || across
                || self.lead_before_move_ns.is_some()
            {
                return;
            }
            // How far the early edge is past the target now, round the refresh (under the
            // target reads as nearly a refresh past it): a report shows where frames were about
            // half its window ago, and they drifted since.
            let drift = self.drift_ns.unwrap_or(0);
            let above = (lead - target + drift * window / 2).rem_euclid(period);
            let room = (self.margin_ns.min(period / 3) / 4).min((period - phase_step) / 2);
            let due = if above >= phase_step + room {
                0
            } else if drift > 0 {
                (phase_step + room - above + drift - 1) / drift
            } else if drift < 0 {
                above / -drift + 1
            } else {
                return;
            };
            // A move due within half a window lands at the frame it is due, not up to a report
            // late. A later one waits for the next report, which must show a move before it as
            // across it.
            if due > window / 2 {
                return;
            }
            // Translate circular phase displacement into an integer number of full source-picture
            // intervals, bounded strictly below a full refresh and below `max_step_count` so
            // fractional broadcast rates (e.g. 59.94 Hz vs 60 fps) or exact wrap boundaries never
            // request a full-frame drop (`k == pictures`) or fractional non-picture intervals.
            let pos = (above + drift * due).rem_euclid(period);
            let max_period_steps = ((period - phase_step / 2) / phase_step).max(1);
            let max_steps = max_period_steps.min(self.max_step_count);
            let count = (pos.saturating_sub(room) / phase_step).clamp(1, max_steps);
            self.hold_frames = due;
            self.pending_ns = count.saturating_mul(self.step_ns);
            return;
        }
        if jumped || spread > period / 2 {
            // One outlier window produces at most two jumped reports (away and back) and leaves a
            // learned trim alone; three or more in a row unwind a runaway trim toward zero instead
            // of leaving it wedged past half a refresh per report.
            self.skipped_trim = self.skipped_trim.saturating_add(1);
            if self.skipped_trim >= 3 {
                self.trim_ns = (self.trim_ns / 2).clamp(-limit, limit);
                self.drift_ns = None;
                self.drift_lead_ns = None;
                self.drift_frames = 0;
                self.drift_elapsed_ns = 0;
                self.drift_shift_ns = 0;
                self.drift_step_ns = 0;
            }
            return;
        }
        self.skipped_trim = 0;
        if gap_rebased {
            // Resuming after a multi-window suppression or silence gap where circular phase may
            // have wrapped past half a refresh: let proportional steering pull lead back without
            // integrating the wrapped error into the long-term rate trim.
            return;
        }
        // The trim integrates the error and follows the measured drift. The error alone could
        // not catch frames that need a large trim: from a trim of 0 at 55 us a frame (a real
        // pair), the phase correction trailed them by more than half a refresh, where their
        // early edge reads late round the refresh, so it pushed them the wrong way and the trim
        // ran off from where they were going; a long busy spell left it there.
        let mut trim = self.trim_ns + error / frames / Self::TRIM_DEN;
        if let Some(drift) = self.drift_ns {
            trim += (drift - trim) / Self::FOLLOW_DEN;
        }
        self.trim_ns = trim.clamp(-limit, limit);
    }

    /// Takes a drift sample from the early edge's move since the last narrow window, less the
    /// interval past the period the host gave meanwhile. Returns `true` when an existing baseline
    /// spanned a multi-window gap wide enough for half-refresh ambiguity and had to be rebaselined.
    fn measure_drift(&mut self, lead: i64, period: i64, limit: i64, window_frames: i64) -> bool {
        // Measure ambiguity in elapsed physical display refreshes (`drift_elapsed_ns / period`),
        // not stream frames: a 60 fps or 120 fps stream on a 480 Hz panel spans 8 or 4 physical
        // refreshes per stream frame, so one lost report spans 480 refreshes even with 60 frames.
        // Also reject continuous-mode shifts landing in the near-antipode band (`|moved| > P/3`),
        // where high drift (e.g. +2,250 ppm at 480 Hz) wraps past P/2 onto the opposite sign.
        let elapsed_refreshes = if self.drift_elapsed_ns > 0 {
            ((i128::from(self.drift_elapsed_ns) + i128::from(period) / 2) / i128::from(period))
                .min(i128::from(i64::MAX)) as i64
        } else {
            self.drift_frames
        };
        let consecutive = self.drift_frames > 0
            && self.drift_frames <= window_frames.saturating_add(window_frames / 4)
            && elapsed_refreshes <= Self::MAX_CONSECUTIVE_DRIFT_REFRESHES;
        let skipped_safe = self.drift_frames > 0
            && self.drift_frames <= window_frames.saturating_mul(2)
            && elapsed_refreshes <= Self::MAX_SKIPPED_DRIFT_REFRESHES;
        let moved = self
            .drift_lead_ns
            .map(|prev| wrap_half(lead - prev + self.drift_shift_ns, period));
        let near_antipode = moved.is_some_and(|m| m.abs() > period / 3);
        let unambiguous = (consecutive || skipped_safe) && !near_antipode;
        let gap_rebased = self.drift_lead_ns.is_some() && self.drift_frames > 0 && !unambiguous;
        if let Some(moved) = moved.filter(|_| unambiguous) {
            let sample = (moved / self.drift_frames).clamp(-limit, limit);
            self.drift_ns = Some(
                self.drift_ns
                    .map_or(sample, |drift| drift + (sample - drift) / Self::DRIFT_DEN),
            );
        }
        self.drift_lead_ns = Some(lead);
        self.drift_frames = 0;
        self.drift_elapsed_ns = 0;
        self.drift_shift_ns = 0;
        self.drift_step_ns = 0;
        gap_rebased
    }

    /// Interval from this captured frame to the next, given the host's own nominal interval.
    /// Returns the nominal interval until the first report.
    pub fn next_interval_ns(&mut self, nominal_ns: i64) -> i64 {
        if !self.locked {
            return nominal_ns;
        }
        let max = if self.step_ns > 0 {
            i64::MAX
        } else {
            Self::MAX_STEP_NS
        };
        let step = if self.hold_frames > 0 {
            0
        } else {
            self.pending_ns.clamp(-max, max)
        };
        self.hold_frames = (self.hold_frames - 1).max(0);
        self.pending_ns -= step;
        if self.step_ns > 0 && step != 0 {
            self.since_move = 0;
            self.lead_before_move_ns = self.drift_lead_ns;
        } else {
            self.since_move = self.since_move.saturating_add(1);
        }
        self.drift_frames += 1;
        self.drift_elapsed_ns = self.drift_elapsed_ns.saturating_add(nominal_ns.max(0));
        self.drift_shift_ns += self.trim_ns + step;
        self.drift_step_ns += step;
        self.period_ns + self.trim_ns + step
    }

    /// Forgets the client's learned lock/filter state while keeping the active source step mode
    /// (for report timeout or stand-aside recovery).
    pub fn reset_filter(&mut self) {
        *self = Self {
            step_ns: self.step_ns,
            max_step_count: self.max_step_count,
            ..Self::new(self.margin_ns)
        };
    }

    /// Forgets the client, for example after it stops sending reports.
    pub fn reset(&mut self) {
        *self = Self::new(self.margin_ns);
    }
}

#[cfg(test)]
mod tests;
