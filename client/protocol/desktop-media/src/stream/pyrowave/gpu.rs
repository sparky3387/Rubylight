//! GPU PyroWave stream decoder (`GpuStream`) and pushed-record bitmap (`BlockSet`).

use std::time::Instant;

use rubylight_protocol::pyrowave::{Records, push_container};

use super::super::pyrowave_sdk::GpuConfig;
#[cfg(not(pyrowave_metal))]
use super::super::pyrowave_sdk::GpuDecoder;
#[cfg(pyrowave_metal)]
use super::super::pyrowave_sdk::metal::GpuDecoder;
use super::super::stage_times::Stages;
use super::{Early, Failure, Output, Source, pass_records, word};
use crate::media::Picture;

/// Where a Linux decode call that began at `start` splits into its submit and its wait for the
/// GPU: when the SDK's submit returned, or `start` when that is unknown (the whole call is then
/// the wait, as before the split) or earlier than `start`.
// Unix (Linux and macOS): decode calls split elapsed time at the submit timestamp.
#[cfg_attr(any(not(unix), all(pyrowave_metal, not(test))), allow(dead_code))]
pub(super) fn submit_split(start: Instant, submitted: Option<Instant>) -> Instant {
    submitted.filter(|&at| at >= start).unwrap_or(start)
}

const GPU_STAGE_NAMES: [&str; 4] = ["clear", "push", "submit", "gpu"];
const GPU_CLEAR: usize = 0;
const GPU_PUSH: usize = 1;
const GPU_SUBMIT: usize = 2;
#[cfg_attr(any(windows, pyrowave_metal), allow(dead_code))]
const GPU_WAIT: usize = 3;
/// The first word of a record that is the sequence header.
const HEADER_BIT: u32 = 0x8000_0000;

/// Gives one record to the SDK; false if it is a sequence header for another picture than the
/// one negotiated (the CPU path's check, `Decoder::coefficients`) or the SDK refuses it.
fn push_checked(gpu: &mut GpuDecoder, packet: &[u8]) -> bool {
    if word(packet, 0) & HEADER_BIT != 0 {
        let (first, second, config) = (word(packet, 0), word(packet, 4), gpu.config());
        if (first as usize & 0x3fff) + 1 != config.width as usize
            || ((first >> 14) as usize & 0x3fff) + 1 != config.height as usize
            || (second >> 24) & 3 != 0
            || (second & (1 << 26) != 0) != config.chroma444
        {
            return false;
        }
    }
    gpu.push_packet(packet).is_ok()
}

/// The block indices of the records a frame gave the SDK early, as a bitmap. A 4K 4:4:4 frame
/// has about 24,000 records, each inserted as it arrives and looked up again when the frame
/// completes; a `HashSet` hashed each of them (SipHash) on the decoder thread, inside the push.
/// Indices are 24 bits (`word >> 8`), so the map is at most 2 MiB; `clear` zeroes only the words
/// the frame touched.
#[derive(Default)]
pub(super) struct BlockSet {
    pub(super) words: Vec<u64>,
    /// One past the highest word set since `clear`.
    used: usize,
    len: usize,
}

impl BlockSet {
    pub(super) fn clear(&mut self) {
        self.words[..self.used].fill(0);
        self.used = 0;
        self.len = 0;
    }

    /// Adds `index`; false if it was there already.
    pub(super) fn insert(&mut self, index: u32) -> bool {
        let (word, bit) = (index as usize / 64, 1u64 << (index % 64));
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        self.used = self.used.max(word + 1);
        let added = self.words[word] & bit == 0;
        self.words[word] |= bit;
        self.len += usize::from(added);
        added
    }

    pub(super) fn contains(&self, index: u32) -> bool {
        self.words
            .get(index as usize / 64)
            .is_some_and(|word| word & (1u64 << (index % 64)) != 0)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// PyroWave frames decoded by the SDK on the GPU into plane sets. The records go to
/// the SDK as they complete (early decode) or when the frame does; the SDK runs the entropy
/// decoding and the inverse wavelets, and the presenter converts the planes to RGB.
pub struct GpuStream {
    pub(super) gpu: GpuDecoder,
    planes: std::sync::Arc<super::super::gpu_planes::Planes>,
    records: Records,
    early: Early,
    missed_start: bool,
    early_bytes: usize,
    first_block_us: u64,
    /// The records already given to the SDK for the frame in flight, by block index.
    pushed: BlockSet,
    /// Where the last frame's records came from (`Pyrowave::source`).
    pub(super) source: Source,
    stages: Stages<4>,
    /// The AMD GPU's clocks while the stream runs (None without amdgpu).
    #[cfg(target_os = "linux")]
    clocks: Option<super::super::gpu_clocks::Sampler>,
}

impl GpuStream {
    /// Creates the SDK decoder on `device` (the renderer's) with `slots` plane sets.
    #[cfg(windows)]
    pub fn new(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        width: usize,
        height: usize,
        chroma444: bool,
        ten_bit: bool,
        slots: usize,
    ) -> Result<Self, String> {
        let config = GpuConfig {
            width: width as u32,
            height: height as u32,
            chroma444,
            ten_bit,
            slots,
        };
        GpuDecoder::new(device, config).map(Self::with_decoder)
    }

    /// Metal shares the renderer's command queue. Linux shares its Vulkan device when possible
    /// and otherwise uses the driver's default device (`GpuDecoder::for_renderer`).
    #[cfg(any(target_os = "linux", pyrowave_metal))]
    pub fn new(
        device: *mut std::ffi::c_void,
        width: usize,
        height: usize,
        chroma444: bool,
        ten_bit: bool,
        slots: usize,
    ) -> Result<Self, String> {
        let config = GpuConfig {
            width: width as u32,
            height: height as u32,
            chroma444,
            ten_bit,
            slots,
        };
        GpuDecoder::for_renderer(device, config).map(Self::with_decoder)
    }

    /// macOS: the SDK decoder on a Vulkan device of its own on the bundled KosmicKrisp driver,
    /// its planes read back for the Metal renderer (`GpuDecoder::on_own_vulkan`).
    #[cfg(all(target_os = "macos", not(pyrowave_metal)))]
    pub fn new(
        width: usize,
        height: usize,
        chroma444: bool,
        ten_bit: bool,
        slots: usize,
    ) -> Result<Self, String> {
        let config = GpuConfig {
            width: width as u32,
            height: height as u32,
            chroma444,
            ten_bit,
            slots,
        };
        GpuDecoder::on_own_vulkan(super::super::pyrowave_sdk::Api::shared()?, config)
            .map(Self::with_decoder)
    }

    #[cfg(any(target_os = "ios", target_os = "tvos"))]
    pub fn new(
        _width: usize,
        _height: usize,
        _chroma444: bool,
        _ten_bit: bool,
        _slots: usize,
    ) -> Result<Self, String> {
        Err("PyroWave GPU SDK is not available on iOS.".into())
    }

    pub fn with_decoder(gpu: GpuDecoder) -> Self {
        let config = gpu.config();
        #[cfg(target_os = "linux")]
        let clocks = super::super::gpu_clocks::Sampler::start_for_device(gpu.pci_ids());
        Self {
            #[cfg(pyrowave_metal)]
            planes: super::super::gpu_planes::Planes::metal(config, gpu.textures.clone()),
            #[cfg(not(pyrowave_metal))]
            planes: super::super::gpu_planes::Planes::new(&gpu),
            records: Records::with_geometry(config.width, config.height, config.chroma444),
            gpu,
            early: Early::Off,
            missed_start: false,
            early_bytes: 0,
            first_block_us: 0,
            pushed: BlockSet::default(),
            source: Source::Frame,
            stages: Stages::new(GPU_STAGE_NAMES),
            #[cfg(target_os = "linux")]
            clocks,
        }
    }

    /// The SDK's own GPU time per frame over the stream (`pyrowave_sdk::pass_summary`), for the
    /// log beside the stages, whose "gpu" stage also holds the time the decode waited for the queue.
    pub fn pass_summary(&self) -> Option<String> {
        // Unix (Linux and macOS): a stalled watchdog decoder is never called again.
        #[cfg(unix)]
        if self.gpu.stalled() {
            return None;
        }
        #[cfg(pyrowave_metal)]
        return None;
        #[cfg(not(pyrowave_metal))]
        super::super::pyrowave_sdk::pass_summary(&self.gpu.performance_stats(false))
    }

    /// What the AMD GPU's clocks did during the stream (`gpu_clocks`), where they can be read:
    /// on Linux.
    pub fn clock_summary(&self) -> Option<String> {
        #[cfg(target_os = "linux")]
        {
            self.clocks
                .as_ref()
                .and_then(super::super::gpu_clocks::Sampler::summary)
        }
        #[cfg(not(target_os = "linux"))]
        None
    }

    #[cfg(all(test, not(target_os = "macos")))]
    pub fn planes(&self) -> &std::sync::Arc<super::super::gpu_planes::Planes> {
        &self.planes
    }

    /// The stream starts over on this decoder (a reconnect that reuses it): drops the packets of
    /// any frame still in flight and resets the recovery cache.
    pub fn flush(&mut self) {
        self.gpu.clear();
        let config = self.gpu.config();
        reset_flush_state(
            &mut self.records,
            config,
            &mut self.early,
            &mut self.missed_start,
            &mut self.early_bytes,
            &mut self.first_block_us,
            &mut self.pushed,
            &mut self.source,
        );
    }

    pub fn chunk(&mut self, first: bool, flags: u32, payload: &[u8]) {
        if first {
            let step = Instant::now();
            self.stages.reset();
            self.gpu.clear();
            self.records.begin_frame();
            self.pushed.clear();
            self.early = Early::Active;
            self.early_bytes = 4;
            self.first_block_us = 0;
            self.missed_start = false;
            self.stages.add(GPU_CLEAR, step);
        } else if self.early == Early::Off {
            self.missed_start = true;
            return;
        }
        if self.early != Early::Active {
            return;
        }
        let step = Instant::now();
        self.early_bytes += 8 + payload.len();
        if !self.records.feed_packet(flags, payload) {
            self.early = Early::Failed;
            return;
        }
        let Self {
            records,
            gpu,
            pushed,
            ..
        } = self;
        let mut failed = false;
        records.drain_new(|index, record| {
            if failed {
                return;
            }
            if !push_checked(gpu, record) {
                failed = true;
                return;
            }
            pushed.insert(index);
        });
        if failed {
            self.early = Early::Failed;
        }
        if !self.pushed.is_empty() && self.first_block_us == 0 {
            self.first_block_us = nightjar_core::session::now_us();
        }
        self.stages.add(GPU_PUSH, step);
    }

    /// Passes over a frame that a newer one replaces: nothing is decoded and no plane set is
    /// taken, and the records cache takes the frame as `frame` would have. The records its
    /// chunks pushed to the SDK go with the next frame, which clears them either way.
    pub fn skip(&mut self, data: &[u8]) {
        let early = std::mem::replace(&mut self.early, Early::Off);
        self.missed_start = false;
        self.source = Source::Frame;
        self.first_block_us = 0;
        pass_records(
            &mut self.records,
            early == Early::Active && self.early_bytes == data.len(),
            data,
        );
    }

    pub fn frame(
        &mut self,
        data: &[u8],
        evict: &mut dyn FnMut() -> bool,
    ) -> Result<Output, Failure> {
        let early = std::mem::replace(&mut self.early, Early::Off);
        let missed_start = std::mem::take(&mut self.missed_start);
        if early == Early::Off {
            self.stages.reset();
        }
        let records_envelope = data.starts_with(&[0, 0, 0, 0]);
        let whole_early =
            early == Early::Active && records_envelope && self.early_bytes == data.len();
        let mut slot = self.planes.acquire();
        while slot.is_none() && evict() {
            slot = self.planes.acquire();
        }
        let Some((lease, after)) = slot else {
            // Keep the records cache current, so the frames after this one recover from it.
            if whole_early {
                self.records.finish_frame(|_| true);
            } else if records_envelope {
                self.records.push_frame(data, |_| true);
            }
            return Err(Failure::NoPlanes);
        };
        if data.len() > rubylight_protocol::pyrowave::MAX_FRAME_BYTES {
            return Err(Failure::Frame(
                "PyroWave frame exceeds the packet budget".into(),
            ));
        }
        let mut finished = false;
        let mut source = Source::Frame;
        if early != Early::Off {
            // The chunks are the frame only if they add up to its envelope; the frame decides.
            if whole_early {
                let step = Instant::now();
                let Self {
                    records,
                    gpu,
                    pushed,
                    ..
                } = self;
                finished = records.finish_frame(|packet| {
                    if word(packet, 0) & HEADER_BIT != 0 || !pushed.contains(word(packet, 4) >> 8) {
                        push_checked(gpu, packet)
                    } else {
                        true
                    }
                });
                self.stages.add(GPU_PUSH, step);
            }
            source = if finished {
                Source::Early
            } else {
                Source::Fallback
            };
        } else if missed_start {
            source = Source::Fallback;
        }
        self.source = source;
        if !finished {
            let step = Instant::now();
            self.gpu.clear();
            let Self { records, gpu, .. } = self;
            let push = |packet: &[u8]| push_checked(gpu, packet);
            let valid = if records_envelope {
                records.push_frame(data, push)
            } else {
                push_container(data, push)
            };
            self.stages.add(GPU_PUSH, step);
            if !valid {
                return Err(Failure::Frame("Malformed PyroWave frame container, or a sequence that does not match the negotiated picture".into()));
            }
        }
        let loss_percent = if records_envelope {
            self.records.loss_percent
        } else {
            0.0
        };
        if !self.gpu.is_ready(true) {
            let why = "PyroWave frame holds no picture data".to_owned();
            return Err(if loss_percent > 0.0 {
                Failure::Loss(why)
            } else {
                Failure::Frame(why)
            });
        }
        let step = Instant::now();
        #[cfg(windows)]
        let fence_value = {
            let fence_value = self
                .gpu
                .decode(lease.set(), after)
                .map_err(|e| Failure::Device(e.to_string()))?;
            self.stages.add(GPU_SUBMIT, step);
            fence_value
        };
        // Unix (Linux and macOS): zero-copy Vulkan hands `(lease, decode_value)` directly to the
        // presenter (GPU timeline semaphore orders sampling); CPU readback blocks until the
        // readback buffer is filled.
        #[cfg(all(unix, not(pyrowave_metal)))]
        let fence_value = {
            let decoded = if self.gpu.images().is_some() {
                self.gpu.decode_into(lease.set(), after)
            } else {
                let gpu = &mut self.gpu;
                lease
                    .with_buffers(|[y, cb, cr]| gpu.decode([y, cb, cr]))
                    .unwrap_or_else(|| Err("the plane set has no CPU buffers".into()))
                    .map(|()| 0)
            };
            let fence_value = match decoded {
                Ok(value) => value,
                Err(e) => {
                    // A decode that missed its deadline may still write into this set once the
                    // device comes back: the set is never given back, so nothing reads or reuses it.
                    if self.gpu.stalled() {
                        std::mem::forget(lease);
                    }
                    return Err(Failure::Device(e.to_string()));
                }
            };
            let submitted = submit_split(step, self.gpu.submitted_at());
            self.stages.add_between(GPU_SUBMIT, step, submitted);
            self.stages.add(GPU_WAIT, submitted);
            fence_value
        };
        #[cfg(pyrowave_metal)]
        let fence_value = {
            debug_assert_eq!(after, 0);
            self.gpu.decode(lease.set()).map_err(Failure::Device)?;
            self.stages.add(GPU_SUBMIT, step);
            0
        };
        self.stages.commit();
        let first_block_us = if source == Source::Early {
            self.first_block_us
        } else {
            0
        };
        Ok(Output {
            picture: Picture::GpuPlanes { lease, fence_value },
            loss_percent,
            first_block_us,
        })
    }

    pub fn stage_summary(&self) -> Option<String> {
        self.stages.summary_of(GPU_STAGE_NAMES.len())
    }
}

/// Resets per-stream state on [`GpuStream::flush`].
#[allow(clippy::too_many_arguments)]
fn reset_flush_state(
    records: &mut Records,
    config: GpuConfig,
    early: &mut Early,
    missed_start: &mut bool,
    early_bytes: &mut usize,
    first_block_us: &mut u64,
    pushed: &mut BlockSet,
    source: &mut Source,
) {
    // A fresh recovery cache: no block of the last stream's frames can stand in for one the
    // new stream loses.
    *records = Records::with_geometry(config.width, config.height, config.chroma444);
    *early = Early::Off;
    *missed_start = false;
    *early_bytes = 0;
    *first_block_us = 0;
    pushed.clear();
    *source = Source::Frame;
}

#[cfg(test)]
mod flush_tests {
    use super::*;

    #[test]
    fn flush_resets_stream_state() {
        let config = GpuConfig {
            width: 1920,
            height: 1080,
            chroma444: false,
            ten_bit: false,
            slots: 4,
        };
        let mut records = Records::with_geometry(config.width, config.height, config.chroma444);
        let mut early = Early::Active;
        let mut missed_start = true;
        let mut early_bytes = 4096;
        let mut first_block_us = 123_456;
        let mut pushed = BlockSet::default();
        pushed.insert(7);
        let mut source = Source::Early;

        reset_flush_state(
            &mut records,
            config,
            &mut early,
            &mut missed_start,
            &mut early_bytes,
            &mut first_block_us,
            &mut pushed,
            &mut source,
        );

        assert!(early == Early::Off);
        assert!(!missed_start);
        assert_eq!((early_bytes, first_block_us), (0, 0));
        assert!(pushed.is_empty());
        assert_eq!(source, Source::Frame);
    }
}
