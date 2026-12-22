//! Workstation process loopback with each packet dated at its first sample.
//! Other capture modes need no per-packet clock conversion or tracking.

use super::{AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, Loopback};
use anyhow::{Result, ensure};
use butterpollo_media_policy::workstation::playback::{CaptureTimes, first_frame};
use butterpollo_session::audio_scope::Identity;
use std::sync::OnceLock;
use std::time::Instant;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// Exact monotonic QPC timestamp in 100 ns units, caching the counter frequency
/// once and taking an identity fast path when it runs at 10 MHz.
fn qpc_100ns() -> u64 {
    static QPC_FREQ: OnceLock<i64> = OnceLock::new();
    let freq = *QPC_FREQ.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: `f` is a live writable local.
        if unsafe { QueryPerformanceFrequency(&mut f) }.is_ok() && f > 0 {
            f
        } else {
            0
        }
    });
    if freq <= 0 {
        return 0;
    }
    let mut ticks = 0i64;
    // SAFETY: `ticks` is a live writable local.
    if unsafe { QueryPerformanceCounter(&mut ticks) }.is_err() || ticks < 0 {
        return 0;
    }
    let t = ticks as u128;
    let f = freq as u128;
    if f == 10_000_000 {
        t.min(u128::from(u64::MAX)) as u64
    } else {
        t.saturating_mul(10_000_000)
            .div_ceil(f)
            .min(u128::from(u64::MAX)) as u64
    }
}

pub struct TimedProcessLoopback {
    capture: Loopback,
    times: CaptureTimes,
}

impl TimedProcessLoopback {
    /// Capture timestamps track exact 48 kHz input-frame offsets across
    /// matching rates and PI clock-drift trimming. Never adopt samples that
    /// were queued before timing began.
    pub fn new(capture: Loopback) -> Result<Self> {
        ensure!(capture.process_identity().is_some());
        ensure!(capture.rate == 48_000 && capture.samples.output_rate == capture.rate);
        ensure!(capture.samples.resampler.queued() == 0);
        Ok(Self {
            capture,
            times: CaptureTimes::default(),
        })
    }

    pub fn process_identity(&self) -> Option<Identity> {
        self.capture.process_identity()
    }

    pub fn queued_frames_48k(&self) -> u64 {
        self.capture.queued_frames_48k()
    }

    /// An empty output means there was less than a block available. A full
    /// block without a valid capture time must be discarded by the caller.
    pub fn read_into(&mut self, frames: usize, out: &mut Vec<f32>) -> Result<Option<Instant>> {
        ensure!(self.capture.process.as_ref().is_some_and(|p| p.alive()));
        self.capture.pull_packets(|count, flags, qpc, queued| {
            // IAudioCaptureClient::GetBuffer returns the counter already
            // converted to 100 ns units. Avoid rounding the packet younger.
            let first = if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0 {
                let observed = Instant::now();
                let counter = qpc_100ns();
                first_frame(observed, counter, qpc)
            } else {
                None
            };
            self.times.push(count, first, queued);
        })?;
        let result = self.capture.samples.read_playback(frames, out);
        let remaining = self.capture.samples.resampler.queued();
        self.capture.take_trimmed();
        let read = result.read.filter(|_| frames != 0);
        Ok(self
            .times
            .read_resampled(result.trimmed_frames, read, remaining))
    }
}

impl super::CaptureSamples {
    pub(super) fn read_playback(
        &mut self,
        frames: usize,
        out: &mut Vec<f32>,
    ) -> super::BoundedRead {
        // A Work pull drains up to six 5 ms blocks. Preserve the tail of a
        // short stall for the next pull. Beyond the playback deadline keep
        // a single batch, still subject to each block's original timestamp.
        // PI clock-drift correction stays enabled; `BoundedRead` reports the
        // exact trimmed and consumed input frames plus starting fractional
        // phase so `CaptureTimes` stays aligned without clearing timestamps.
        self.read_bounded(frames, out, 50, 30, true)
    }
}
