//! Per-frame stage timers for measurement: each stage adds up over a frame, `commit` keeps the
//! frame's totals, and the summary at the end of a session gives p50 and p95 per stage.
//! Percentiles use the same nearest-rank rule as `scripts/timing_summary.py`. The totals go
//! into a fixed-size histogram, so a stream of any length keeps a constant amount of memory.

use std::time::Instant;

/// Histogram resolution in microseconds, and its range (longer totals count in the last bucket).
const BUCKET_US: u32 = 10;
const BUCKETS: usize = 10_000;

/// Frames a decoder or presenter part keeps its stages for before its summary goes to the log:
/// two seconds at 60 fps, so a probe's single picture says nothing.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const SUMMARY_FRAMES: usize = 120;

pub struct Stages<const N: usize> {
    names: [&'static str; N],
    /// The frame's totals in nanoseconds. A stage that adds many short spans (the PyroWave push,
    /// once per network packet) must not lose each span's fraction of a microsecond: rounding every
    /// span down made a 0.9 us span count 0 and a 1.1 us one count 1.
    frame: [u64; N],
    counts: [Vec<u32>; N],
    frames: usize,
}

impl<const N: usize> Stages<N> {
    pub fn new(names: [&'static str; N]) -> Self {
        Self {
            names,
            frame: [0; N],
            counts: std::array::from_fn(|_| vec![0; BUCKETS]),
            frames: 0,
        }
    }

    /// Starts a new frame's totals.
    pub fn reset(&mut self) {
        self.frame = [0; N];
    }

    /// Adds the time since `since` to `stage` of the frame in progress.
    pub fn add(&mut self, stage: usize, since: Instant) {
        self.frame[stage] = self.frame[stage].saturating_add(nanos(since.elapsed()));
    }

    /// Adds the time since `since` to `stage` and returns the instant it read, where the next stage
    /// begins: two stages that follow each other share one clock reading instead of taking one at
    /// the end of the first and another at the start of the second.
    pub fn lap(&mut self, stage: usize, since: Instant) -> Instant {
        let now = Instant::now();
        self.add_between(stage, since, now);
        now
    }

    /// Adds the time from `from` to `to` to `stage` of the frame in progress.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn add_between(&mut self, stage: usize, from: Instant, to: Instant) {
        self.frame[stage] =
            self.frame[stage].saturating_add(nanos(to.saturating_duration_since(from)));
    }

    /// Keeps the frame's totals.
    pub fn commit(&mut self) {
        for (counts, total) in self.counts.iter_mut().zip(self.frame) {
            counts[(total / 1000 / u64::from(BUCKET_US)).min(BUCKETS as u64 - 1) as usize] += 1;
        }
        self.frames += 1;
        self.frame = [0; N];
    }

    pub fn frames(&self) -> usize {
        self.frames
    }

    /// `name p50/p95` in milliseconds per stage, or None before the first frame.
    pub fn summary(&self) -> Option<String> {
        self.summary_of(N)
    }

    /// The summary of the first `shown` stages, for a session where the later ones never ran.
    pub fn summary_of(&self, shown: usize) -> Option<String> {
        if self.frames() == 0 {
            return None;
        }
        let parts: Vec<String> = self
            .names
            .iter()
            .zip(&self.counts)
            .take(shown)
            .map(|(name, counts)| {
                let at = |p| percentile(counts, self.frames, p) as f64 / 1000.0;
                format!("{name} {:.2}/{:.2}", at(50), at(95))
            })
            .collect();
        Some(format!(
            "(ms p50/p95 over {} frames): {}",
            self.frames(),
            parts.join(", ")
        ))
    }
}

fn nanos(span: std::time::Duration) -> u64 {
    span.as_nanos().min(u128::from(u64::MAX)) as u64
}

/// Nearest rank over `n` samples in a histogram: element `min(n - 1, round(p / 100 * (n - 1)))`
/// of the sorted samples, as the start of its bucket in microseconds.
pub fn percentile(counts: &[u32], n: usize, p: usize) -> u32 {
    if n == 0 {
        return 0;
    }
    let rank = (n - 1).min((p as f64 / 100.0 * (n - 1) as f64).round() as usize);
    let mut seen = 0;
    for (bucket, count) in counts.iter().enumerate() {
        seen += *count as usize;
        if seen > rank {
            return bucket as u32 * BUCKET_US;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_use_the_nearest_rank_rule_of_the_summary_script() {
        // 101 samples of 10..=1010 us, one per bucket.
        let mut counts = vec![0; BUCKETS];
        counts[1..=101].fill(1);
        let at = |p| percentile(&counts, 101, p);
        assert_eq!((at(50), at(95), at(99)), (510, 960, 1000));
        assert_eq!(percentile(&counts, 0, 50), 0);
    }

    #[test]
    fn a_summary_can_leave_out_the_last_stages() {
        let mut stages = Stages::new(["a", "b", "c"]);
        stages.frame = [1_500_000, 0, 0];
        stages.commit();
        assert_eq!(
            stages.summary_of(2).unwrap(),
            "(ms p50/p95 over 1 frames): a 1.50/1.50, b 0.00/0.00"
        );
        assert!(stages.summary().unwrap().ends_with("c 0.00/0.00"));
    }

    #[test]
    fn frames_add_up_and_the_summary_reports_each_stage() {
        let mut stages = Stages::new(["a", "b"]);
        assert!(stages.summary().is_none());
        stages.frame = [1_500_000, 0];
        stages.commit();
        stages.frame = [2_500_000, 40_000];
        stages.commit();
        assert_eq!(stages.frames(), 2);
        assert_eq!(
            stages.summary().unwrap(),
            "(ms p50/p95 over 2 frames): a 2.50/2.50, b 0.04/0.04"
        );
        // A frame longer than the range counts in the last bucket; memory does not grow.
        stages.frame = [u64::MAX, 0];
        stages.commit();
        assert_eq!(stages.counts[0].len(), BUCKETS);
        assert_eq!(stages.frames(), 3);
        stages.add(0, Instant::now());
        let start = Instant::now();
        stages.add_between(1, start, start + std::time::Duration::from_micros(250));
        stages.add_between(1, start + std::time::Duration::from_micros(5), start);
        assert_eq!(
            stages.frame[1], 250_000,
            "a span adds its length; a backwards one adds nothing"
        );
        stages.reset();
        assert_eq!(stages.frame, [0, 0]);
    }

    #[test]
    fn a_lap_ends_one_stage_where_the_next_begins() {
        let mut stages = Stages::new(["a", "b"]);
        let start = Instant::now() - std::time::Duration::from_millis(10);
        let middle = stages.lap(0, start);
        assert!(middle > start);
        std::thread::sleep(std::time::Duration::from_millis(2));
        let end = stages.lap(1, middle);
        // No gap between the stages: together they cover the time from the start to the end.
        assert_eq!(
            stages.frame[0] + stages.frame[1],
            end.duration_since(start).as_nanos() as u64
        );
        assert!(
            stages.frame[0] >= 10_000_000 && stages.frame[1] >= 2_000_000,
            "{:?}",
            stages.frame
        );
    }

    #[test]
    fn many_spans_shorter_than_a_microsecond_add_up() {
        // The PyroWave push adds one span per network packet, about a thousand a 4K frame, each
        // well under a microsecond on a fast CPU. Rounded down one by one they counted as nothing.
        let mut stages = Stages::new(["push"]);
        let start = Instant::now();
        for _ in 0..1000 {
            stages.add_between(0, start, start + std::time::Duration::from_nanos(900));
        }
        assert_eq!(stages.frame[0], 900_000);
        stages.commit();
        assert_eq!(
            stages.summary().unwrap(),
            "(ms p50/p95 over 1 frames): push 0.90/0.90"
        );
    }
}
