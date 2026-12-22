//! Bounded stream loop timings for problem reports. A wait includes SDL events and
//! controller polling. Record the longest intended and actual wait together so a
//! quiet desktop isn't confused with a stalled renderer.

use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct LoopTimes {
    since: Option<Instant>,
    previous: Option<Instant>,
    replaced: u64,
    peaks: [Duration; 5],
    requested: Duration,
    long: [u32; 5],
    turns: u32,
}

impl LoopTimes {
    /// start, before SDL, after SDL, before present, after present.
    pub(super) fn observe(
        &mut self,
        times: [Instant; 5],
        request: Duration,
        replaced: u64,
    ) -> Option<String> {
        let start = *self.since.get_or_insert(times[0]);
        let mut last = self.previous.unwrap_or(times[0]);
        for (i, time) in times.into_iter().enumerate() {
            let duration = time.saturating_duration_since(last);
            if duration > self.peaks[i] {
                self.peaks[i] = duration;
                if i == 2 {
                    self.requested = request;
                }
            }
            if duration >= Duration::from_millis(20) {
                self.long[i] = self.long[i].saturating_add(1);
            }
            last = time;
        }
        self.previous = Some(last);
        self.turns += 1;
        let elapsed = last.saturating_duration_since(start);
        if elapsed < Duration::from_secs(10) {
            return None;
        }
        let dropped = replaced.saturating_sub(self.replaced);
        let report = (dropped >= 10).then(|| format!(
            "nightjar: stream loop over {} ms, {} turns, {} pictures replaced. Max us [between turns, setup, SDL events/wait, input/update, draw/present] {:?}, counts >=20 ms {:?}, requested wait at longest SDL turn {} us",
            elapsed.as_millis(), self.turns, dropped, self.peaks.map(|d| d.as_micros()), self.long, self.requested.as_micros()
        ));
        *self = Self {
            since: Some(last),
            previous: Some(last),
            replaced,
            ..Self::default()
        };
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_problem_windows_report_and_the_maximum_keeps_its_own_wait_budget() {
        let mut times = LoopTimes::default();
        let start = Instant::now();
        let turn = |ms| start + Duration::from_millis(ms);
        assert!(times.observe([start; 5], Duration::ZERO, 0).is_none());
        assert!(
            times
                .observe([turn(10_000); 5], Duration::ZERO, 9)
                .is_none()
        );
        assert!(
            times
                .observe(
                    [10_001, 10_002, 10_062, 10_063, 10_064].map(turn),
                    Duration::from_millis(5),
                    30
                )
                .is_none()
        );
        let report = times
            .observe(
                [20_001, 20_002, 20_003, 20_004, 20_005].map(turn),
                Duration::from_millis(500),
                31,
            )
            .unwrap();
        assert!(report.contains("22 pictures replaced"));
        assert!(report.contains("60000"));
        assert!(report.contains("5000 us"));
        assert!(
            times
                .observe([turn(31_000); 5], Duration::ZERO, 31)
                .is_none()
        );
    }
}
