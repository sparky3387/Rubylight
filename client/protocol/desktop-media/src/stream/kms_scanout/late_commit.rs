//! Late-commit scheduling for blocking fixed-refresh KMS atomic commits (nightjar#412).
//!
//! When a KMS plane cannot use async tearing flips (for example, i915 refusing async flips on
//! planar YUV / P010), every picture's atomic commit blocks until the next vblank. Submitting a
//! commit immediately after the previous commit returns at vblank `N` creates a standing one-frame
//! queue whenever the stream rate matches the display refresh: the next picture finishes decoding
//! while the render thread is still blocked in picture `N`'s commit, gets submitted right after
//! vblank `N`, misses refresh `N`, and blocks for a full refresh until `N + 1`.
//!
//! Deferring submission until a bounded margin before the next predicted vblank leaves the render
//! thread unblocked through most of the refresh, lets newer decoded pictures supersede older ones
//! in the pacer (draining any standing queue), and reduces the blocking commit itself to roughly
//! the margin while keeping every atomic commit synchronous and tear-free.

/// Classification of a completed [`super::Scanout::commit`] for late-commit anchor tracking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommitOutcome {
    /// No property changes were submitted (`sets` was empty); returned immediately, not at vblank.
    NoOp,
    /// Submitted with `DRM_MODE_ATOMIC_NONBLOCK`; returned immediately, not at vblank.
    Async,
    /// Synchronous commit that allowed modeset (mode, HDR metadata, plane rect, or overlay toggle);
    /// do not anchor or tune margin on it.
    Modeset,
    /// Synchronous plane flip that waited for the display refresh.
    Blocking,
}

/// Predicted timing for the next late commit on a fixed-refresh blocking KMS plane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CommitPlan {
    /// Session-clock timestamp (µs) at which the commit window opens.
    pub commit_at_us: u64,
    /// Session-clock timestamp (µs) of the predicted vblank this commit targets.
    pub target_vblank_us: u64,
}

/// Tracks the last blocking KMS flip vblank and adaptive commit lead margin.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LateCommit {
    /// Session-clock timestamp (µs) when the last blocking flip returned from the kernel.
    anchor_us: Option<u64>,
    /// Current lead margin (µs) before the predicted vblank.
    margin_us: u64,
    /// Refresh period (µs) for which `margin_us` was calibrated.
    margin_period_us: u64,
    /// Target vblank (µs) of a frame we deferred and are now committing.
    held_target_us: Option<u64>,
    /// Target vblank (µs) locked in when `commit()` starts for a held frame.
    pending_target_us: Option<u64>,
    /// Consecutive held frames that hit their target vblank since the last margin adjustment.
    consecutive_hits: u32,
    /// Monotonic count of evaluated held blocking frames (hits and misses) for miss-window tracking.
    frame_seq: u32,
    /// Sequence number of the previous isolated held miss within [`MISS_WINDOW_FRAMES`], if any.
    recent_miss_seq: Option<u32>,
}

/// Floor for the default commit lead margin (µs).
const MIN_MARGIN_US: u64 = 1_500;
/// Cap for the default commit lead margin (µs), leaving room for timer slack, `ADDFB2`/overlay
/// prep, and kernel atomic commit preparation on slower integrated GPUs.
const MAX_BASE_MARGIN_US: u64 = 4_000;
/// Widening step (µs) when two held frames miss their predicted vblank within [`MISS_WINDOW_FRAMES`].
const MISS_STEP_US: u64 = 1_000;
/// Shrinking step (µs) after sustained clean hits above the base margin.
const HIT_STEP_US: u64 = 250;
/// Consecutive held hits (~1.5 s at 60 Hz) required before shrinking `margin_us` by `HIT_STEP_US`.
const HITS_BEFORE_SHRINK: u32 = 90;
/// Sliding window of held frames (~1 s at 60 Hz) in which two misses are required before widening.
const MISS_WINDOW_FRAMES: u32 = 60;
/// Maximum age (µs) of `anchor_us` accepted for prediction (matches `phase::linux::MAX_PAST_US`).
const MAX_ANCHOR_AGE_US: u64 = 100_000;

/// Converts a display refresh rate in Hz to microseconds per refresh, rejecting invalid values.
pub(crate) fn period_us_from_hz(refresh_hz: f64) -> Option<u64> {
    if !refresh_hz.is_finite() || refresh_hz < 1.0 {
        return None;
    }
    let us = (1_000_000.0 / refresh_hz).round();
    if !us.is_finite() || us < 1.0 {
        return None;
    }
    Some(us as u64)
}

/// Default lead margin (µs) before a predicted vblank for a refresh period of `period_us`.
pub(crate) fn base_margin_us(period_us: u64) -> u64 {
    if period_us == 0 {
        return 0;
    }
    (period_us / 4)
        .clamp(MIN_MARGIN_US, MAX_BASE_MARGIN_US)
        .min(period_us / 2)
}

impl LateCommit {
    /// Clears the vblank anchor, in-flight target, and calibrated margin.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Clears a deferred frame target when presentation proceeds without waiting (e.g. menu open).
    pub(crate) fn clear_held(&mut self) {
        self.held_target_us = None;
    }

    /// Current effective margin (µs) for `period_us`, falling back to [`base_margin_us`] when
    /// uninitialized or after a >2% refresh-rate change.
    pub(crate) fn margin_us(&self, period_us: u64) -> u64 {
        let base = base_margin_us(period_us);
        let max = period_us / 2;
        if self.margin_period_us == 0 || period_us.abs_diff(self.margin_period_us) * 50 > period_us
        {
            base
        } else {
            self.margin_us.clamp(base, max.max(base))
        }
    }

    /// Predicts the next commit window for `now_us` given `period_us`. Returns `None` when no fresh
    /// vblank anchor is available or `period_us` is zero.
    pub(crate) fn plan(&self, now_us: u64, period_us: u64) -> Option<CommitPlan> {
        if period_us < 2 {
            return None;
        }
        let anchor = self.anchor_us?;
        if now_us < anchor || now_us.saturating_sub(anchor) > MAX_ANCHOR_AGE_US {
            return None;
        }
        let margin = self.margin_us(period_us);
        let elapsed = now_us - anchor;
        if elapsed >= period_us {
            // A refresh already passed since the last blocking flip (missed vblank or idle
            // resume): commit immediately instead of deferring another ~12 ms into V2, which
            // otherwise causes the next frame to overwrite this one and cascade into 30 fps.
            return None;
        }
        let target_vblank_us = anchor.checked_add(period_us)?;
        let commit_at_us = target_vblank_us.saturating_sub(margin);
        Some(CommitPlan {
            commit_at_us,
            target_vblank_us,
        })
    }

    /// Read-only query for `Streaming::wait()`: returns `Some(commit_at_us)` when a picture should
    /// wait until `commit_at_us` before committing, or `None` when it should commit immediately.
    pub(crate) fn wait_until_us(&self, now_us: u64, period_us: u64) -> Option<u64> {
        let plan = self.plan(now_us, period_us)?;
        (now_us < plan.commit_at_us).then_some(plan.commit_at_us)
    }

    /// Stateful check for `Streaming::present()`: returns `true` when the caller should defer
    /// taking and committing the picture, recording the target vblank so misses can widen margin.
    pub(crate) fn should_defer(&mut self, now_us: u64, period_us: u64) -> bool {
        let Some(plan) = self.plan(now_us, period_us) else {
            self.held_target_us = None;
            return false;
        };
        if now_us < plan.commit_at_us {
            self.held_target_us = Some(plan.target_vblank_us);
            true
        } else {
            false
        }
    }

    /// Moves a previously held target into `pending_target_us` right before submitting a commit.
    pub(crate) fn note_submitting(&mut self, now_us: u64, period_us: u64, blocking_flip: bool) {
        let held = self.held_target_us.take();
        if blocking_flip && period_us >= 2 {
            // Only attribute a missed vblank to `margin_us` when the render loop actually woke
            // with at least half of the planned lead margin remaining; otherwise an OS scheduler
            // wake slip would falsely widen `margin_us` for 20 seconds.
            let min_lead = self.margin_us(period_us) / 2;
            self.pending_target_us =
                held.filter(|&target| now_us <= target.saturating_sub(min_lead));
        } else {
            self.pending_target_us = None;
        }
    }

    /// Records the outcome of a finished atomic commit at `returned_us`.
    pub(crate) fn record_outcome(
        &mut self,
        outcome: CommitOutcome,
        returned_us: u64,
        period_us: Option<u64>,
    ) {
        let pending_target = self.pending_target_us.take();
        match outcome {
            CommitOutcome::NoOp => {}
            CommitOutcome::Async | CommitOutcome::Modeset => {
                // Async flips and modesets do not represent steady fixed-refresh flip timing.
                self.anchor_us = None;
                self.held_target_us = None;
                self.consecutive_hits = 0;
                self.recent_miss_seq = None;
            }
            CommitOutcome::Blocking => {
                self.anchor_us = Some(returned_us);
                self.held_target_us = None;
                let Some(period_us) = period_us.filter(|&p| p >= 2) else {
                    return;
                };
                self.sync_period(period_us);
                let Some(target) = pending_target else {
                    return;
                };
                self.frame_seq = self.frame_seq.wrapping_add(1);
                let max_margin = period_us / 2;
                let base = base_margin_us(period_us);
                if returned_us <= target.saturating_add(period_us / 2) {
                    self.consecutive_hits = self.consecutive_hits.saturating_add(1);
                    if self.consecutive_hits >= HITS_BEFORE_SHRINK && self.margin_us > base {
                        self.margin_us = self.margin_us.saturating_sub(HIT_STEP_US).max(base);
                        self.consecutive_hits = 0;
                    }
                } else if returned_us <= target.saturating_add(period_us.saturating_mul(2)) {
                    // Missed the target vblank and blocked into the next refresh: require two
                    // misses within `MISS_WINDOW_FRAMES` before widening so isolated slips do
                    // not spike `margin_us`.
                    self.consecutive_hits = 0;
                    let clustered = self
                        .recent_miss_seq
                        .is_some_and(|prev| self.frame_seq.wrapping_sub(prev) < MISS_WINDOW_FRAMES);
                    if clustered {
                        self.margin_us =
                            self.margin_us.saturating_add(MISS_STEP_US).min(max_margin);
                        self.recent_miss_seq = None;
                    } else {
                        self.recent_miss_seq = Some(self.frame_seq);
                    }
                } else {
                    // Stall or suspend far longer than a refresh: re-anchor without distorting margin.
                    self.consecutive_hits = 0;
                    self.recent_miss_seq = None;
                }
            }
        }
    }

    fn sync_period(&mut self, period_us: u64) {
        if self.margin_period_us == 0 || period_us.abs_diff(self.margin_period_us) * 50 > period_us
        {
            self.margin_period_us = period_us;
            self.margin_us = base_margin_us(period_us);
            self.consecutive_hits = 0;
            self.recent_miss_seq = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD_60: u64 = 16_667;
    const PERIOD_120: u64 = 8_333;

    #[test]
    fn base_margin_scales_with_refresh_and_stays_under_half_period() {
        assert_eq!(base_margin_us(0), 0);
        assert_eq!(base_margin_us(33_333), 4_000);
        assert_eq!(base_margin_us(PERIOD_60), 4_000);
        assert_eq!(base_margin_us(PERIOD_120), 2_083);
        assert_eq!(base_margin_us(4_167), 1_500);
        assert_eq!(base_margin_us(2_000), 1_000);
    }

    #[test]
    fn defers_early_and_mid_refresh_frames_and_commits_inside_margin_immediately() {
        let mut late = LateCommit::default();
        // No anchor yet: never defer.
        assert_eq!(late.wait_until_us(100_000, PERIOD_60), None);
        assert!(!late.should_defer(100_000, PERIOD_60));

        // Blocking flip finishes at vblank V0 = 100_000.
        late.record_outcome(CommitOutcome::Blocking, 100_000, Some(PERIOD_60));
        let v1 = 100_000 + PERIOD_60;
        let commit_at = v1 - 4_000;

        // Frame arriving 0.5 ms after V0 (standing-queue case) waits until V1 - 4 ms.
        assert_eq!(late.wait_until_us(100_500, PERIOD_60), Some(commit_at));
        assert!(late.should_defer(100_500, PERIOD_60));
        assert_eq!(late.held_target_us, Some(v1));

        // Reporter steady-state frame decoded 4.5 ms before V1 waits 0.5 ms until V1 - 4 ms.
        let ready = v1 - 4_500;
        assert_eq!(late.wait_until_us(ready, PERIOD_60), Some(commit_at));
        assert!(late.should_defer(ready, PERIOD_60));

        // Inside the margin window (at commit_at and 1.5 ms before V1): commit immediately.
        assert_eq!(late.wait_until_us(commit_at, PERIOD_60), None);
        assert!(!late.should_defer(commit_at, PERIOD_60));
        assert_eq!(late.wait_until_us(v1 - 1_500, PERIOD_60), None);
        assert!(!late.should_defer(v1 - 1_500, PERIOD_60));

        // One refresh already passed (missed vblank or idle resume): commit immediately so an
        // already-late frame is not deferred another ~12.7 ms into V2 - margin (nightjar#412).
        assert_eq!(late.wait_until_us(v1 + 50, PERIOD_60), None);
        assert!(!late.should_defer(v1 + 50, PERIOD_60));
    }

    #[test]
    fn stale_or_future_anchor_and_invalid_period_fall_back_to_immediate_commit() {
        let mut late = LateCommit::default();
        late.record_outcome(CommitOutcome::Blocking, 100_000, Some(PERIOD_60));
        assert_eq!(late.wait_until_us(99_999, PERIOD_60), None);
        assert_eq!(
            late.wait_until_us(100_000 + MAX_ANCHOR_AGE_US + 1, PERIOD_60),
            None
        );
        assert_eq!(late.wait_until_us(100_500, 0), None);
        assert_eq!(late.wait_until_us(100_500, 1), None);
        assert_eq!(period_us_from_hz(0.0), None);
        assert_eq!(period_us_from_hz(f64::NAN), None);
        assert_eq!(period_us_from_hz(59.94), Some(16_683));
    }

    #[test]
    fn misses_widen_margin_and_sustained_hits_shrink_back_to_base() {
        let mut late = LateCommit::default();
        let mut v = 100_000u64;
        late.record_outcome(CommitOutcome::Blocking, v, Some(PERIOD_60));
        assert_eq!(late.margin_us(PERIOD_60), 4_000);

        // First isolated held miss does not widen margin yet.
        let v1 = v + PERIOD_60;
        let v2 = v + 2 * PERIOD_60;
        assert!(late.should_defer(v + 500, PERIOD_60));
        late.note_submitting(v1 - 4_000, PERIOD_60, true);
        late.record_outcome(CommitOutcome::Blocking, v2, Some(PERIOD_60));
        assert_eq!(late.margin_us(PERIOD_60), 4_000);
        // Post-miss rollover (`elapsed >= period_us`) immediately commits with `None`.
        assert_eq!(late.wait_until_us(v2 + PERIOD_60, PERIOD_60), None);
        v = v2;

        // Second held miss within `MISS_WINDOW_FRAMES` widens margin by 1 ms.
        let v3 = v + PERIOD_60;
        let v4 = v + 2 * PERIOD_60;
        assert!(late.should_defer(v + 500, PERIOD_60));
        late.note_submitting(v3 - 4_000, PERIOD_60, true);
        late.record_outcome(CommitOutcome::Blocking, v4, Some(PERIOD_60));
        assert_eq!(late.margin_us(PERIOD_60), 5_000);
        v = v4;

        // A late arrival that was NOT held must not widen margin even if it misses.
        let next_late_miss = v + 2 * PERIOD_60;
        assert!(!late.should_defer(v + PERIOD_60 - 500, PERIOD_60));
        late.note_submitting(v + PERIOD_60 - 500, PERIOD_60, true);
        late.record_outcome(CommitOutcome::Blocking, next_late_miss, Some(PERIOD_60));
        assert_eq!(late.margin_us(PERIOD_60), 5_000);
        v = next_late_miss;

        // A late OS timer wake that missed most of the planned margin must not widen margin.
        let wake_slip_target = v + PERIOD_60;
        assert!(late.should_defer(v + 500, PERIOD_60));
        late.note_submitting(wake_slip_target - 500, PERIOD_60, true);
        v += 2 * PERIOD_60;
        late.record_outcome(CommitOutcome::Blocking, v, Some(PERIOD_60));
        assert_eq!(late.margin_us(PERIOD_60), 5_000);

        // A huge stall (> 2 periods) must not distort margin.
        assert!(late.should_defer(v + 500, PERIOD_60));
        late.note_submitting(v + PERIOD_60 - 5_000, PERIOD_60, true);
        let after_stall = v + 5 * PERIOD_60;
        late.record_outcome(CommitOutcome::Blocking, after_stall, Some(PERIOD_60));
        assert_eq!(late.margin_us(PERIOD_60), 5_000);
        v = after_stall;

        // Repeated clustered misses never push margin past half a refresh.
        for _ in 0..20 {
            let target = v + PERIOD_60;
            assert!(late.should_defer(v + 500, PERIOD_60));
            late.note_submitting(target - late.margin_us(PERIOD_60), PERIOD_60, true);
            v += 2 * PERIOD_60;
            late.record_outcome(CommitOutcome::Blocking, v, Some(PERIOD_60));
        }
        assert_eq!(late.margin_us(PERIOD_60), PERIOD_60 / 2);

        // Sustained clean hits step margin back down faster (`HITS_BEFORE_SHRINK == 90`).
        assert_eq!(HITS_BEFORE_SHRINK, 90);
        for _ in 0..HITS_BEFORE_SHRINK {
            let target = v + PERIOD_60;
            assert!(late.should_defer(v + 500, PERIOD_60));
            late.note_submitting(target - late.margin_us(PERIOD_60), PERIOD_60, true);
            v = target;
            late.record_outcome(CommitOutcome::Blocking, v, Some(PERIOD_60));
        }
        assert_eq!(late.margin_us(PERIOD_60), PERIOD_60 / 2 - HIT_STEP_US);

        // Refresh rate change resets margin to the new period's base.
        late.record_outcome(CommitOutcome::Blocking, v + PERIOD_120, Some(PERIOD_120));
        assert_eq!(late.margin_us(PERIOD_120), base_margin_us(PERIOD_120));
    }

    #[test]
    fn isolated_misses_outside_window_do_not_oscillate_and_recovery_reaches_base() {
        let mut late = LateCommit::default();
        let mut v = 100_000u64;
        late.record_outcome(CommitOutcome::Blocking, v, Some(PERIOD_60));
        let base = base_margin_us(PERIOD_60);
        assert_eq!(late.margin_us(PERIOD_60), base);

        // Repeated single misses spaced `MISS_WINDOW_FRAMES` apart never widen above base.
        for _ in 0..5 {
            let target = v + PERIOD_60;
            assert!(late.should_defer(v + 500, PERIOD_60));
            late.note_submitting(target - late.margin_us(PERIOD_60), PERIOD_60, true);
            v += 2 * PERIOD_60;
            late.record_outcome(CommitOutcome::Blocking, v, Some(PERIOD_60));
            assert_eq!(late.margin_us(PERIOD_60), base);

            for _ in 0..MISS_WINDOW_FRAMES {
                let target = v + PERIOD_60;
                assert!(late.should_defer(v + 500, PERIOD_60));
                late.note_submitting(target - late.margin_us(PERIOD_60), PERIOD_60, true);
                v = target;
                late.record_outcome(CommitOutcome::Blocking, v, Some(PERIOD_60));
            }
        }
        assert_eq!(late.margin_us(PERIOD_60), base);

        // Two misses in a row widen by `MISS_STEP_US`, and 4 * `HITS_BEFORE_SHRINK` hits (6 s at
        // 60 Hz) shrink cleanly all the way back to base.
        for _ in 0..2 {
            let target = v + PERIOD_60;
            assert!(late.should_defer(v + 500, PERIOD_60));
            late.note_submitting(target - late.margin_us(PERIOD_60), PERIOD_60, true);
            v += 2 * PERIOD_60;
            late.record_outcome(CommitOutcome::Blocking, v, Some(PERIOD_60));
        }
        assert_eq!(late.margin_us(PERIOD_60), base + MISS_STEP_US);

        for _ in 0..(4 * HITS_BEFORE_SHRINK) {
            let target = v + PERIOD_60;
            assert!(late.should_defer(v + 500, PERIOD_60));
            late.note_submitting(target - late.margin_us(PERIOD_60), PERIOD_60, true);
            v = target;
            late.record_outcome(CommitOutcome::Blocking, v, Some(PERIOD_60));
        }
        assert_eq!(late.margin_us(PERIOD_60), base);
    }

    #[test]
    fn noop_preserves_anchor_while_async_and_modeset_clear_it() {
        let mut late = LateCommit::default();
        late.record_outcome(CommitOutcome::Blocking, 100_000, Some(PERIOD_60));
        late.record_outcome(CommitOutcome::NoOp, 101_000, Some(PERIOD_60));
        assert_eq!(late.anchor_us, Some(100_000));

        late.record_outcome(CommitOutcome::Async, 102_000, Some(PERIOD_60));
        assert_eq!(late.anchor_us, None);

        late.record_outcome(CommitOutcome::Blocking, 110_000, Some(PERIOD_60));
        late.record_outcome(CommitOutcome::Modeset, 130_000, Some(PERIOD_60));
        assert_eq!(late.anchor_us, None);
    }

    #[test]
    fn clear_held_cancels_deferred_target_for_miss_tracking() {
        let mut late = LateCommit::default();
        late.record_outcome(CommitOutcome::Blocking, 100_000, Some(PERIOD_60));
        assert!(late.should_defer(100_500, PERIOD_60));
        late.clear_held();
        late.note_submitting(116_000, PERIOD_60, true);
        late.record_outcome(
            CommitOutcome::Blocking,
            100_000 + 2 * PERIOD_60,
            Some(PERIOD_60),
        );
        assert_eq!(late.margin_us(PERIOD_60), 4_000);
    }
}
