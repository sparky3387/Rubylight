//! Pure per-stream capture cadence for an isolated Work stream.
//!
//! Active cadence is rational in nanoseconds (`target_fps` clamped to
//! `1..=MAX_FPS`), carrying the fractional remainder so cumulative deadlines
//! do not drift and never exceed the requested frame rate. Idle polling uses
//! `capture_interval`, bounded by the same frame-rate floor, and can wake early
//! without exceeding `target_fps`. Late polls commit at most one attempt and
//! rebase instead of catching up missed frames.

use std::time::Duration;

use super::{CaptureAction, Decision, GovernorError, MAX_FPS};

const NANOS_PER_SECOND: u64 = 1_000_000_000;

/// Monotonic absolute-time scheduler for one Work capture stream.
#[derive(Clone, Debug, Default)]
pub struct Cadence {
    last: Option<Duration>,
    carry: u64,
    carry_fps: u32,
}

impl Cadence {
    /// Returns the next absolute deadline since stream start.
    pub fn next_due(
        &self,
        now: Duration,
        decision: super::Decision,
        wake: bool,
    ) -> Result<Duration, super::GovernorError> {
        self.check_monotonic(now)?;
        Ok(self.due(now, decision, wake))
    }

    /// Commits an actual acquire attempt at `now` when it is due.
    pub fn started(
        &mut self,
        now: Duration,
        decision: super::Decision,
        wake: bool,
    ) -> Result<bool, super::GovernorError> {
        self.check_monotonic(now)?;
        if self.last == Some(now) {
            return Ok(false);
        }
        let scheduled = self.scheduled(decision, wake);
        let due = scheduled.map_or(now, |candidate| candidate.max(now));
        if now < due {
            return Ok(false);
        }

        let exact = scheduled == Some(now);
        self.last = Some(now);
        let fps = decision.target_fps.clamp(1, MAX_FPS);
        match decision.action {
            CaptureAction::Encode if exact => {
                let carry = if self.carry_fps == fps { self.carry } else { 0 };
                let (_, next_carry) = rational_step(carry, fps);
                self.carry = next_carry;
                self.carry_fps = fps;
            }
            _ => {
                self.carry = 0;
                self.carry_fps = fps;
            }
        }
        Ok(true)
    }

    /// Clears all state for a new stream; never use to skip a late poll.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn check_monotonic(&self, now: Duration) -> Result<(), super::GovernorError> {
        match self.last {
            Some(last) if now < last => Err(GovernorError::NonMonotonicTime {
                last,
                observed: now,
            }),
            _ => Ok(()),
        }
    }

    fn due(&self, now: Duration, decision: Decision, wake: bool) -> Duration {
        self.scheduled(decision, wake)
            .map_or(now, |candidate| candidate.max(now))
    }

    fn scheduled(&self, decision: Decision, wake: bool) -> Option<Duration> {
        let last = self.last?;
        let interval = match decision.action {
            CaptureAction::Encode => {
                let fps = decision.target_fps.clamp(1, MAX_FPS);
                let carry = if self.carry_fps == fps { self.carry } else { 0 };
                let (delta, _) = rational_step(carry, fps);
                Duration::from_nanos(delta)
            }
            CaptureAction::SkipDuplicate => {
                let fps = decision.target_fps.clamp(1, MAX_FPS);
                let min_period = Duration::from_nanos(ceil_period_nanos(fps));
                if wake {
                    min_period
                } else {
                    decision.capture_interval.max(min_period)
                }
            }
        };
        Some(last.saturating_add(interval))
    }
}

fn rational_step(carry: u64, fps: u32) -> (u64, u64) {
    let fps = u64::from(fps.clamp(1, MAX_FPS));
    let carry = if carry < fps { carry } else { carry % fps };
    let numerator = NANOS_PER_SECOND + carry;
    let quotient = numerator / fps;
    let next_carry = numerator % fps;
    let delta = quotient + u64::from(next_carry != 0) - u64::from(carry != 0);
    (delta, next_carry)
}

fn ceil_period_nanos(fps: u32) -> u64 {
    let fps = u64::from(fps.clamp(1, MAX_FPS));
    NANOS_PER_SECOND.div_ceil(fps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::DecisionReason;

    fn decision(action: CaptureAction, target_fps: u32, interval: Duration) -> Decision {
        Decision {
            action,
            target_fps,
            capture_interval: interval,
            target_bitrate_kbps: 1,
            throttle_step: 0,
            preserve_full_chroma: true,
            preserve_native_resolution: true,
            reason: DecisionReason::Nominal,
        }
    }

    fn active(fps: u32) -> Decision {
        decision(CaptureAction::Encode, fps, Duration::from_secs(1))
    }

    fn idle(fps: u32, interval: Duration) -> Decision {
        decision(CaptureAction::SkipDuplicate, fps, interval)
    }

    fn ns(n: u64) -> Duration {
        Duration::from_nanos(n)
    }

    #[test]
    fn first_capture_is_immediate_absolute_time() {
        let cadence = Cadence::default();
        let d = active(60);
        assert_eq!(
            cadence.next_due(Duration::ZERO, d, false).unwrap(),
            Duration::ZERO
        );
        let late = Duration::from_secs(7);
        assert_eq!(cadence.next_due(late, d, false).unwrap(), late);
    }

    #[test]
    fn fractional_intervals_use_exact_ceil_deadlines() {
        let mut cadence = Cadence::default();
        let d = active(3);
        assert!(cadence.started(Duration::ZERO, d, false).unwrap());
        let expected = [ns(333_333_334), ns(666_666_667), Duration::from_secs(1)];
        let mut now = Duration::ZERO;
        for due in expected {
            assert_eq!(cadence.next_due(now, d, false).unwrap(), due);
            assert!(cadence.started(due, d, false).unwrap());
            now = due;
        }
    }

    #[test]
    fn sixty_fps_sustained_cumulative_has_no_drift() {
        let mut cadence = Cadence::default();
        let d = active(60);
        assert!(cadence.started(Duration::ZERO, d, false).unwrap());
        let mut now = Duration::ZERO;
        for _ in 0..600 {
            let due = cadence.next_due(now, d, false).unwrap();
            assert!(cadence.started(due, d, false).unwrap());
            now = due;
        }
        assert_eq!(now, Duration::from_secs(10));
    }

    #[test]
    fn one_fps_is_the_idle_minimum_even_on_wake() {
        let mut cadence = Cadence::default();
        let d = idle(1, Duration::from_millis(250));
        assert!(cadence.started(Duration::ZERO, d, false).unwrap());
        let one = Duration::from_secs(1);

        assert_eq!(cadence.next_due(Duration::ZERO, d, false).unwrap(), one);
        assert_eq!(cadence.next_due(Duration::ZERO, d, true).unwrap(), one);
        assert_eq!(
            cadence
                .next_due(Duration::from_millis(500), d, true)
                .unwrap(),
            one
        );
        assert!(
            !cadence
                .started(Duration::from_millis(500), d, true)
                .unwrap()
        );

        let late_wake = Duration::from_millis(1_500);
        assert_eq!(cadence.next_due(late_wake, d, true).unwrap(), late_wake);
        assert!(cadence.started(late_wake, d, true).unwrap());
    }

    #[test]
    fn idle_uses_capture_interval_and_wake_never_exceeds_target_fps() {
        let d = idle(60, Duration::from_millis(500));
        let mut cadence = Cadence::default();
        assert!(cadence.started(Duration::ZERO, d, false).unwrap());
        assert_eq!(
            cadence.next_due(Duration::ZERO, d, false).unwrap(),
            Duration::from_millis(500)
        );
        assert_eq!(
            cadence.next_due(Duration::ZERO, d, true).unwrap(),
            ns(16_666_667)
        );
        assert_eq!(
            cadence.next_due(Duration::from_millis(1), d, true).unwrap(),
            ns(16_666_667)
        );
        assert_eq!(
            cadence
                .next_due(Duration::from_millis(20), d, true)
                .unwrap(),
            Duration::from_millis(20)
        );
    }

    #[test]
    fn one_thousand_fps_caps_extreme_rates() {
        for fps in [1_000, 5_000, u32::MAX] {
            let mut cadence = Cadence::default();
            let d = active(fps);
            assert!(cadence.started(Duration::ZERO, d, false).unwrap());
            assert_eq!(
                cadence.next_due(Duration::ZERO, d, false).unwrap(),
                Duration::from_millis(1)
            );
            assert!(cadence.started(Duration::from_millis(1), d, false).unwrap());
            assert_eq!(
                cadence
                    .next_due(Duration::from_millis(1), d, false)
                    .unwrap(),
                Duration::from_millis(2)
            );
        }
    }

    #[test]
    fn delayed_poll_does_not_burst_and_rebases() {
        let mut cadence = Cadence::default();
        let d = active(60);
        assert!(cadence.started(Duration::ZERO, d, false).unwrap());
        let late = Duration::from_millis(100);
        assert_eq!(cadence.next_due(late, d, false).unwrap(), late);
        assert!(cadence.started(late, d, false).unwrap());
        assert!(!cadence.started(late, d, false).unwrap());
        assert_eq!(
            cadence.next_due(late, d, false).unwrap(),
            late + ns(16_666_667)
        );
    }

    #[test]
    fn rate_transitions_take_effect_from_the_last_attempt() {
        let mut cadence = Cadence::default();
        let d60 = active(60);
        assert!(cadence.started(Duration::ZERO, d60, false).unwrap());
        let t1 = ns(16_666_667);
        assert!(cadence.started(t1, d60, false).unwrap());

        let d30 = active(30);
        let due30 = Duration::from_nanos(50_000_001);
        assert_eq!(cadence.next_due(t1, d30, false).unwrap(), due30);
        assert!(cadence.started(due30, d30, false).unwrap());

        let d120 = active(120);
        let due120 = Duration::from_nanos(58_333_335);
        assert_eq!(cadence.next_due(due30, d120, false).unwrap(), due120);

        let mut mid = Cadence::default();
        assert!(mid.started(Duration::ZERO, d60, false).unwrap());
        let now = Duration::from_millis(10);
        assert_eq!(mid.next_due(now, d30, false).unwrap(), ns(33_333_334));
    }

    #[test]
    fn backwards_and_overflow_are_safe() {
        let d = active(60);
        let mut cadence = Cadence::default();
        assert!(cadence.started(Duration::ZERO, d, false).unwrap());
        assert!(!cadence.started(Duration::ZERO, d, false).unwrap());
        let due = cadence.next_due(Duration::ZERO, d, false).unwrap();
        assert_eq!(due, ns(16_666_667));
        assert!(cadence.started(due, d, false).unwrap());
        assert!(!cadence.started(due, d, false).unwrap());

        let earlier = due - ns(1);
        let err = GovernorError::NonMonotonicTime {
            last: due,
            observed: earlier,
        };
        assert_eq!(cadence.next_due(earlier, d, false).unwrap_err(), err);
        assert_eq!(cadence.started(earlier, d, false).unwrap_err(), err);
        assert_eq!(cadence.next_due(due, d, false).unwrap(), ns(33_333_334));

        let near_max = Duration::MAX - ns(1);
        let mut edge = Cadence::default();
        assert!(edge.started(near_max, d, false).unwrap());
        assert_eq!(edge.next_due(near_max, d, false).unwrap(), Duration::MAX);
        assert!(edge.started(Duration::MAX, d, false).unwrap());
        assert!(!edge.started(Duration::MAX, d, false).unwrap());

        let mut at_max = Cadence::default();
        assert!(at_max.started(Duration::MAX, d, false).unwrap());
        assert!(!at_max.started(Duration::MAX, d, false).unwrap());
        assert_eq!(
            at_max.next_due(Duration::MAX, d, false).unwrap(),
            Duration::MAX
        );

        let mut idle_edge = Cadence::default();
        let idle_max = idle(60, Duration::MAX);
        assert!(idle_edge.started(ns(1), idle_max, false).unwrap());
        assert_eq!(
            idle_edge.next_due(ns(1), idle_max, false).unwrap(),
            Duration::MAX
        );
    }

    #[test]
    fn reset_only_restarts_a_new_stream() {
        let mut cadence = Cadence::default();
        let d = active(60);
        assert!(cadence.started(Duration::ZERO, d, false).unwrap());
        let due = cadence.next_due(Duration::ZERO, d, false).unwrap();
        assert!(cadence.started(due, d, false).unwrap());
        cadence.reset();
        let now = Duration::from_millis(5);
        assert_eq!(cadence.next_due(now, d, false).unwrap(), now);
        assert!(cadence.started(now, d, false).unwrap());
    }
}
