//! Meter evidence across the silent control and the single permitted pulse.
//! Times are relative to the same console confirmation in both intervals.

use super::console_audio::AudioStage;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::time::Duration;

use super::assess::{TONE_MINIMUM, VIRTUAL_FLOOR_LIMIT};

#[derive(Default)]
struct Activity {
    samples: u32,
    peak: f32,
    first: Option<Duration>,
    last: Option<Duration>,
    runs: u32,
    active: bool,
}

impl Activity {
    fn record(&mut self, now: Duration, value: f32, active: bool) {
        if active {
            if !self.active {
                self.runs += 1;
            }
            self.samples += 1;
            self.peak = self.peak.max(value);
            self.first.get_or_insert(now);
            self.last = Some(now);
        }
        self.active = active;
    }

    fn summary(&self) -> Value {
        json!({
            "target_peak": self.peak, "target_samples": self.samples,
            "first_ms":self.first.map(|t|t.as_millis()), "last_ms":self.last.map(|t|t.as_millis())
        })
    }
}

#[derive(Default)]
pub(super) struct Levels {
    elapsed: Duration,
    samples: u32,
    other_peak: f32,
    startup: Activity,
    signal: Activity,
    strong: Activity,
    quiet_since: Option<Duration>,
    quiet_samples: u32,
    quiet_peak: f32,
    background_peak: f32,
    granted: Option<Duration>,
    startup_peaks: [f32; 30],
}

impl Levels {
    pub fn sample(&mut self, now: Duration, [other, selected]: [f32; 2]) {
        self.elapsed = now;
        self.samples += 1;
        self.other_peak = self.other_peak.max(other);
        let active = selected > VIRTUAL_FLOOR_LIMIT;
        if self.granted.is_some() {
            // Count every break, even if the meter returns to its previous
            // level on the next poll. The edges of the burst can fade.
            self.signal.record(now, selected, active);
            self.strong
                .record(now, selected, f64::from(selected) >= TONE_MINIMUM);
            if !active {
                self.background_peak = self.background_peak.max(selected);
            }
        } else {
            self.startup.record(now, selected, active);
            if let Some(maximum) = self.startup_peaks.get_mut(now.as_secs() as usize) {
                *maximum = maximum.max(selected);
            }
            if selected <= VIRTUAL_FLOOR_LIMIT && other == 0.0 {
                self.quiet_since.get_or_insert(now);
                self.quiet_samples += 1;
                self.quiet_peak = self.quiet_peak.max(selected);
            } else {
                self.quiet_since = None;
                self.quiet_samples = 0;
                self.quiet_peak = 0.0;
            }
        }
    }

    fn quiet(&self) -> Duration {
        self.quiet_since.map_or(Duration::ZERO, |start| {
            self.granted.unwrap_or(self.elapsed).saturating_sub(start)
        })
    }

    // Only the original target may settle. Another output showing activity
    // or a gap anywhere in the watch permanently prevents a grant.
    pub fn permit(&mut self, max_gap: Duration) -> Result<bool> {
        ensure!(self.granted.is_none(), AudioStage("meter_duplicate"));
        if self.elapsed < Duration::from_secs(3)
            || self.other_peak != 0.0
            || max_gap > Duration::from_millis(50)
            || self.quiet_samples < 30
            || self.quiet() < Duration::from_millis(1250)
        {
            return Ok(false);
        }
        self.granted = Some(self.elapsed);
        Ok(true)
    }

    pub fn report(
        &self,
        outputs: usize,
        baseline: u32,
        origin: Duration,
        max_gap: Duration,
    ) -> Value {
        let mut result = self.signal.summary();
        result["pulse"] = json!({
            "target_runs": self.signal.runs, "strong_runs": self.strong.runs,
            "strong_samples": self.strong.samples,
            "strong_first_ms": self.strong.first.map(|t| t.as_millis()),
            "strong_last_ms": self.strong.last.map(|t| t.as_millis())
        });
        result["outputs"] = json!(outputs);
        result["baseline_samples"] = json!(baseline);
        result["baseline_ms"] = json!(origin.as_millis());
        result["samples"] = json!(self.samples);
        result["elapsed_ms"] = json!(self.elapsed.as_millis());
        // A gap just over the 50 ms limit must not round down to it.
        result["max_gap_us"] = json!(max_gap.as_nanos().div_ceil(1000));
        result["other_peak"] = json!(self.other_peak);
        result["startup"] = self.startup.summary();
        let seconds = (self.granted.unwrap_or(self.elapsed).as_secs() as usize + 1)
            .min(self.startup_peaks.len());
        result["startup"]["peak_by_second"] = json!(self.startup_peaks[..seconds]);
        result["quiet_ms"] = json!(self.quiet().as_millis());
        result["quiet_samples"] = json!(self.quiet_samples);
        result["quiet_peak"] = json!(self.quiet_peak);
        result["background_peak"] = json!(self.background_peak);
        result["granted_ms"] = json!(self.granted.map(|d| d.as_millis()));
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: Duration = Duration::from_millis(5);

    #[test]
    fn startup_never_counts_as_tone_and_each_new_peak_restarts_quiet_time() {
        let mut levels = Levels::default();
        for t in (0..=6000).step_by(5) {
            let peak = if (260..=3790).contains(&t) || t == 4700 {
                0.34743
            } else {
                0.0
            };
            levels.sample(Duration::from_millis(t), [0., peak]);
            if t < 5955 {
                assert!(!levels.permit(STEP).unwrap());
            } else if t == 5955 {
                assert!(levels.permit(STEP).unwrap());
            }
        }
        assert!(levels.permit(STEP).is_err());
        let report = levels.report(6, 2000, Duration::from_secs(10), STEP);
        assert_eq!(report["startup"]["first_ms"], 260);
        assert_eq!(report["startup"]["last_ms"], 4700);
        assert_eq!(report["target_samples"], 0);
        assert_eq!(report["pulse"]["target_runs"], 0);
        assert_eq!(report["pulse"]["strong_runs"], 0);
        assert!(report["pulse"]["strong_first_ms"].is_null());
        assert_eq!(report["quiet_ms"], 1250);
        assert_eq!(report["granted_ms"], 5955);
        for t in (6005..=7000).step_by(5) {
            levels.sample(
                Duration::from_millis(t),
                [0., if t <= 6300 { 0.006 } else { 0.0 }],
            );
        }
        let report = levels.report(6, 2000, Duration::from_secs(10), STEP);
        assert_eq!(report["first_ms"], 6005);
        assert_eq!(report["last_ms"], 6300);
        assert_eq!(report["target_samples"], 60);
        assert_eq!(report["pulse"]["strong_samples"], 60);
        assert_eq!(report["quiet_ms"], 1250);
    }

    #[test]
    fn count_interruptions_at_both_thresholds_and_round_gaps_up() {
        let mut levels = Levels::default();
        for ms in (5..=3000).step_by(5) {
            levels.sample(Duration::from_millis(ms), [0., 0.]);
        }
        assert!(levels.permit(STEP).unwrap());
        for peak in [0.001, 0.0002, 0.005, VIRTUAL_FLOOR_LIMIT, 0.005, 0.] {
            levels.sample(levels.elapsed + STEP, [0., peak]);
        }
        let gap = Duration::from_nanos(50_000_001);
        levels.sample(levels.elapsed + gap, [0., 0.]);
        let report = levels.report(2, 400, Duration::from_secs(2), gap);
        assert_eq!(report["max_gap_us"], 50_001);
        assert_eq!(report["target_samples"], 4);
        assert_eq!(
            report["pulse"],
            json!({
                "target_runs":2, "strong_runs":3, "strong_samples":3,
                "strong_first_ms":3005, "strong_last_ms":3025
            })
        );
    }

    #[test]
    fn virtual_floor_is_measured_but_cannot_be_a_pulse_or_mask_another_output() {
        for (other, target, allow) in [
            (0., 0.000079696, true),
            (0., VIRTUAL_FLOOR_LIMIT, true),
            (0., 0.000101, false),
            (f32::EPSILON, 0., false),
        ] {
            let mut levels = Levels::default();
            for t in (0..=3000).step_by(5) {
                levels.sample(
                    Duration::from_millis(t),
                    [if t == 5 { other } else { 0. }, target],
                );
            }
            assert_eq!(levels.permit(STEP).unwrap(), allow);
            if !allow {
                continue;
            }
            for t in (3005..=5000).step_by(5) {
                let peak = if (3100..3400).contains(&t) {
                    0.005
                } else {
                    target
                };
                levels.sample(Duration::from_millis(t), [0., peak]);
            }
            let report = levels.report(6, 1000, Duration::from_secs(5), STEP);
            assert_eq!(report["quiet_peak"], json!(target));
            assert_eq!(report["background_peak"], json!(target));
            assert_eq!(report["startup"]["target_samples"], 0);
            assert_eq!(report["target_samples"], 60);
            assert_eq!(report["first_ms"], 3100);
            assert_eq!(report["last_ms"], 3395);
        }
    }

    #[test]
    fn require_complete_silent_control_with_no_other_output_activity() {
        for (stray, gap) in [(0.01, STEP), (0.0, Duration::from_millis(51)), (0.0, STEP)] {
            let mut levels = Levels::default();
            for t in (0..=3000).step_by(5) {
                levels.sample(
                    Duration::from_millis(t),
                    [if t == 50 { stray } else { 0.0 }, 0.0],
                );
                assert_eq!(
                    levels.permit(gap).unwrap(),
                    t == 3000 && stray == 0.0 && gap == STEP
                );
            }
        }
    }
}
