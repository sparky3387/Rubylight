//! Rust decoder for PyroWave's 186f0393 bitstream.
//! Coefficient ordering and CDF 9/7 lifting follow Themaister/pyrowave a0d2e71 (MIT,
//! Copyright (c) 2026 Hans-Kristian Arntzen; app/src/main/assets/pyrowave_notices.txt).

use rubylight_protocol::pyrowave::Records;

use crate::media::Picture;

/// How long the decoder thread waits for the GPU to finish a frame before the stream ends.
// Unix (Linux and macOS): used by the Unix PyroWave SDK backend (`pyrowave_sdk/unix.rs`).
#[cfg(unix)]
pub(crate) const GPU_DECODE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

mod cpu;
mod gpu;
mod pack;

pub use cpu::{Decoder, dump_name};
pub use gpu::GpuStream;

#[cfg(all(test, any(windows, target_os = "linux")))]
use super::pyrowave_sdk::{GpuConfig, GpuDecoder};
#[cfg(test)]
use cpu::{decode_block, parse_dump_name};
#[cfg(test)]
use gpu::{BlockSet, submit_split};
#[cfg(test)]
use pack::half;
#[cfg(all(test, target_arch = "x86_64"))]
use pack::pack_half_row;

/// Where early decoding of the frame in flight stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Early {
    /// No chunk of this frame was taken: the whole-frame path decodes it.
    Off,
    /// Chunks since the first one are decoded into the planes as their records complete.
    Active,
    /// Something did not parse or decode: the frame decodes whole, from its envelope.
    Failed,
}

/// How the last `coefficients` call got its blocks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Source {
    /// All in the call, from the finished frame.
    #[default]
    Frame,
    /// The blocks that arrived before the frame were already decoded; the call did the rest.
    Early,
    /// Early chunks were taken but did not match the frame, so the call decoded all of it.
    Fallback,
}

fn word(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

/// One reconstructed frame, ready for the presenter.
pub struct Output {
    pub picture: Picture,
    pub loss_percent: f32,
    pub first_block_us: u64,
}

/// Why a frame produced no picture.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// The frame did not decode (malformed, or the sequence does not match): counted, and the
    /// host is asked for a new IDR, as on the CPU path.
    Frame(String),
    /// The frame lost too much of its data on the way: counted and an IDR asked for as with
    /// `Frame`, but it says nothing about the decoder, so it never ends the stream.
    Loss(String),
    /// Every plane set is held by a picture that has not been shown or dropped yet: the frame is
    /// dropped and counted with the replaced ones.
    NoPlanes,
    /// The GPU decoder itself broke (a failed submit, a decode that never finished, a lost
    /// device): nothing falls back to the CPU, the stream ends with this message.
    Device(String),
}

/// Brings the records cache up to date with a frame that is not decoded, so the frames after it
/// recover what they lose from it and not from an older frame. `early`: every chunk since
/// `begin_frame` was fed and they are as long as `data`, which then only needs finishing if it
/// is the records envelope they belong to.
fn pass_records(records: &mut Records, early: bool, data: &[u8]) {
    let whole_early = early && data.starts_with(&[0, 0, 0, 0]);
    if !(whole_early && records.finish_frame(|_| true)) {
        // Begins the frame anew, and refuses what is not a records envelope.
        records.push_frame(data, |_| true);
    }
}

/// The PyroWave decoder of a stream, on the CPU or on the GPU (`Settings::pyrowave_decoder`).
pub enum Pyrowave {
    Cpu(Box<Decoder>),
    Gpu(Box<GpuStream>),
}

impl Pyrowave {
    pub fn cpu(width: usize, height: usize, chroma444: bool) -> Result<Self, &'static str> {
        Decoder::new(width, height, chroma444).map(|decoder| Self::Cpu(Box::new(decoder)))
    }

    /// Takes one packet of the records envelope of the frame `frame` will get next.
    pub fn chunk(&mut self, first: bool, flags: u32, payload: &[u8]) {
        match self {
            Self::Cpu(decoder) => decoder.chunk(first, flags, payload),
            Self::Gpu(stream) => stream.chunk(first, flags, payload),
        }
    }

    /// Where the picture of the last `frame` came from, also after a frame that failed (the
    /// early and fallback counters count those too).
    pub fn source(&self) -> Source {
        match self {
            Self::Cpu(decoder) => decoder.source,
            Self::Gpu(stream) => stream.source,
        }
    }

    /// Reconstructs the frame. `evict` drops the oldest picture still queued for the presenter
    /// and says whether there was one; the GPU decoder calls it while no plane set is free.
    pub fn frame(
        &mut self,
        data: &[u8],
        evict: &mut dyn FnMut() -> bool,
    ) -> Result<Output, Failure> {
        match self {
            Self::Cpu(decoder) => {
                decoder
                    .coefficients(data)
                    .map_err(|e| Failure::Frame(e.into()))?;
                let frame = decoder.coefficient_frame().map_err(Failure::Frame)?;
                Ok(Output {
                    picture: Picture::Frame(frame),
                    loss_percent: decoder.loss_percent,
                    first_block_us: decoder.first_block_us,
                })
            }
            Self::Gpu(stream) => stream.frame(data, evict),
        }
    }

    /// Every PyroWave frame decodes on its own, so one that a newer frame is already queued behind
    /// can be skipped (`Pyrowave::skip`).
    pub fn skips_frames(&self) -> bool {
        true
    }

    /// Passes over the frame `frame` would have decoded: no picture, and no decode time spent.
    /// The records cache takes the frame all the same, for the frames after it.
    pub fn skip(&mut self, data: &[u8]) {
        match self {
            Self::Cpu(decoder) => decoder.skip(data),
            Self::Gpu(stream) => stream.skip(data),
        }
    }

    /// The stream starts over on this decoder (a reconnect that reuses it): drops any frame in
    /// flight, so no picture of the last stream can come out.
    pub fn flush(&mut self) {
        match self {
            Self::Cpu(decoder) => decoder.flush(),
            Self::Gpu(stream) => stream.flush(),
        }
    }

    /// Whether a stream may start over on this decoder: a GPU decoder whose device the watchdog
    /// took for hung is never called again.
    pub fn reusable(&self) -> bool {
        match self {
            Self::Cpu(_) => true,
            // Unix (Linux and macOS): a GPU decoder whose watchdog timed out is never reused.
            #[cfg(unix)]
            Self::Gpu(stream) => !stream.gpu.stalled(),
            // Non-Unix (Windows): D3D11 fence deadlines detect stalls per draw.
            #[cfg(not(unix))]
            Self::Gpu(_) => true,
        }
    }

    pub fn stage_summary(&self) -> Option<String> {
        match self {
            Self::Cpu(decoder) => decoder.stage_summary(),
            Self::Gpu(stream) => stream.stage_summary(),
        }
    }

    /// The log lines a GPU decoder adds at the stream's end: the SDK's GPU time per frame and the
    /// GPU's clocks, each where available.
    pub fn gpu_report(&self) -> Vec<String> {
        match self {
            Self::Cpu(_) => Vec::new(),
            Self::Gpu(stream) => [
                stream
                    .pass_summary()
                    .map(|passes| format!("PyroWave GPU passes {passes}")),
                stream
                    .clock_summary()
                    .map(|clocks| format!("GPU during the stream: {clocks}")),
            ]
            .into_iter()
            .flatten()
            .collect(),
        }
    }
}

#[cfg(all(test, windows))]
mod gpu_tests;

#[cfg(all(test, target_os = "linux"))]
mod gpu_tests_unix;

#[cfg(test)]
mod tests;
