//! Work audio playback and microphone adapter bridging `nightjar_core::work_audio`
//! 5 ms PCM blocks (48 kHz stereo playback = 480 i16 samples; 48 kHz mono mic =
//! 240 i16 samples) with strict 8-block / 50 ms bounded buffering, a dedicated
//! SDL3 audio playback stream (`SdlWorkAudioSink`) isolated from GameStream audio,
//! and immediate sample wipe on teardown.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::{volatile_zero_i16, volatile_zero_i16_spare_capacity, volatile_zero_i16_vec_full};
use nightjar_core::work_audio::{
    Block, Direction, Error as AudioError, MAX_PLAYBACK_BLOCKS, PLAYBACK_EXPIRY,
};
use sdl3_sys::everything::*;

/// Work audio sample rate (48 kHz).
pub const WORK_AUDIO_SAMPLE_RATE: u32 = 48_000;
/// Stereo channels for Work playback.
pub const WORK_PLAYBACK_CHANNELS: u8 = 2;
/// Mono channel for Work microphone capture.
pub const WORK_MIC_CHANNELS: u8 = 1;
/// Exact PCM samples per 5 ms stereo playback block (`48000 * 0.005 * 2 = 480`).
pub const WORK_PLAYBACK_BLOCK_SAMPLES: usize = 480;
/// Exact PCM samples per 5 ms mono microphone block (`48000 * 0.005 * 1 = 240`).
pub const WORK_MIC_BLOCK_SAMPLES: usize = 240;
/// Exact byte length of one 5 ms stereo playback block (`480 * 2 = 960`).
const PLAYBACK_BLOCK_BYTES: i32 = (WORK_PLAYBACK_BLOCK_SAMPLES * 2) as i32;
/// Exact byte length of one 5 ms mono microphone block (`240 * 2 = 480`).
const MIC_BLOCK_BYTES: i32 = (WORK_MIC_BLOCK_SAMPLES * 2) as i32;
/// Maximum queued bytes in SDL's playback stream (8 blocks * 480 samples * 2 bytes = 40 ms).
const MAX_SDL_QUEUED_BYTES: i32 = (MAX_PLAYBACK_BLOCKS * WORK_PLAYBACK_BLOCK_SAMPLES * 2) as i32;
/// Low-latency target depth retained after trimming oldest excess audio (4 blocks = 20 ms).
const TARGET_SDL_PLAYBACK_BYTES: i32 = (4 * WORK_PLAYBACK_BLOCK_SAMPLES * 2) as i32;
const TARGET_SDL_MIC_BYTES: i32 = (4 * WORK_MIC_BLOCK_SAMPLES * 2) as i32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SdlQueueAction {
    Enqueue,
    TrimOldestAndEnqueue { drain_bytes: i32 },
    ClearAndEnqueue,
}

fn sdl_queue_action(queued: i32, incoming: i32) -> SdlQueueAction {
    if queued < 0 {
        SdlQueueAction::ClearAndEnqueue
    } else if queued.saturating_add(incoming) > MAX_SDL_QUEUED_BYTES {
        let target_before = (TARGET_SDL_PLAYBACK_BYTES - incoming.max(0)).max(0);
        let raw_excess = queued.saturating_sub(target_before);
        let aligned = if raw_excess <= 0 {
            0
        } else {
            let blocks = (raw_excess as u32).div_ceil(PLAYBACK_BLOCK_BYTES as u32);
            (blocks
                .saturating_mul(PLAYBACK_BLOCK_BYTES as u32)
                .min(queued as u32) as i32)
                .min((queued / PLAYBACK_BLOCK_BYTES) * PLAYBACK_BLOCK_BYTES)
        };
        SdlQueueAction::TrimOldestAndEnqueue {
            drain_bytes: aligned,
        }
    } else {
        SdlQueueAction::Enqueue
    }
}

fn mic_discard_bytes(available: i32) -> i32 {
    if available <= MAX_SDL_MIC_QUEUED_BYTES {
        return 0;
    }
    let excess = available - TARGET_SDL_MIC_BYTES;
    ((excess / MIC_BLOCK_BYTES) * MIC_BLOCK_BYTES)
        .max(0)
        .min(available)
}

/// Discards approximately `drain_bytes` (measured in `queued`'s input byte units)
/// from the front of a bound SDL3 playback stream in frame-aligned destination units.
/// Returns `true` when oldest audio was drained; `false` if the caller should clear.
unsafe fn drain_oldest_playback_bytes(
    stream: *mut SDL_AudioStream,
    queued: i32,
    drain_bytes: i32,
) -> bool {
    if drain_bytes <= 0 || queued <= 0 {
        return true;
    }
    let mut dst_spec = SDL_AudioSpec {
        format: SDL_AUDIO_UNKNOWN,
        channels: 0,
        freq: 0,
    };
    // SAFETY: caller guarantees `stream` is a valid live SDL3 audio stream.
    if !unsafe { SDL_GetAudioStreamFormat(stream, std::ptr::null_mut(), &mut dst_spec) } {
        return false;
    }
    let dst_sample_bytes = (dst_spec.format.0 & 0xFF) as i32 / 8;
    let dst_frame_bytes = dst_sample_bytes.saturating_mul(dst_spec.channels);
    if dst_frame_bytes <= 0 || dst_frame_bytes > 4096 {
        return false;
    }
    // SAFETY: caller guarantees `stream` is a valid live SDL3 audio stream.
    let available = unsafe { SDL_GetAudioStreamAvailable(stream) };
    if available <= 0 {
        return false;
    }
    let target_dst = ((available as i64 * drain_bytes as i64) / queued as i64) as i32;
    let max_aligned = (available / dst_frame_bytes) * dst_frame_bytes;
    let mut remaining = {
        let frames = (target_dst.max(dst_frame_bytes) as u32).div_ceil(dst_frame_bytes as u32);
        let bytes = frames.saturating_mul(dst_frame_bytes as u32);
        (bytes.min(max_aligned as u32)) as i32
    };
    let mut scratch = [0u8; 4096];
    let max_chunk = (scratch.len() as i32 / dst_frame_bytes) * dst_frame_bytes;
    let mut drained_any = false;
    while remaining >= dst_frame_bytes {
        let chunk = remaining.min(max_chunk);
        // SAFETY: `scratch` has at least `chunk` writable bytes.
        let got = unsafe { SDL_GetAudioStreamData(stream, scratch.as_mut_ptr().cast(), chunk) };
        if got <= 0 {
            break;
        }
        drained_any = true;
        remaining -= got;
    }
    drained_any
}
/// Maximum queued bytes in SDL's microphone capture stream (8 blocks * 240 samples * 2 bytes = 40 ms).
const MAX_SDL_MIC_QUEUED_BYTES: i32 = (MAX_PLAYBACK_BLOCKS * WORK_MIC_BLOCK_SAMPLES * 2) as i32;
/// Retry cooldown after an SDL audio open failure on headless/audio-less systems.
const AUDIO_OPEN_RETRY_COOLDOWN: Duration = Duration::from_secs(2);

/// Audio playback output sink receiving fresh 5 ms 48 kHz stereo `i16` PCM blocks
/// from [`WorkAudioAdapter`]. Never shared with GameStream audio pipelines.
pub trait WorkAudioSink {
    /// Opens/resumes the playback stream when `active` is true, or flushes and
    /// tears down immediately when `active` is false.
    fn set_active(&mut self, active: bool) -> Result<(), String>;

    /// Delivers one 5 ms stereo `i16` PCM block (480 samples) to the output stream.
    fn write_playback_pcm(&mut self, samples: &[i16]) -> Result<(), String>;

    /// Immediately clears all queued device audio and pauses/destroys the stream.
    fn flush_and_stop(&mut self);
}

/// Headless no-op audio sink for unit tests that do not inspect PCM delivery.
#[derive(Default)]
pub struct NoopWorkAudioSink {
    pub active: bool,
    pub blocks_written: u64,
    pub flush_count: u64,
}

impl WorkAudioSink for NoopWorkAudioSink {
    fn set_active(&mut self, active: bool) -> Result<(), String> {
        self.active = active;
        if !active {
            self.flush_count += 1;
        }
        Ok(())
    }

    fn write_playback_pcm(&mut self, samples: &[i16]) -> Result<(), String> {
        if !self.active || samples.len() != WORK_PLAYBACK_BLOCK_SAMPLES {
            return Err("inactive or invalid block".into());
        }
        self.blocks_written += 1;
        Ok(())
    }

    fn flush_and_stop(&mut self) {
        self.active = false;
        self.flush_count += 1;
    }
}

/// Finalizes an opened SDL3 audio stream by resuming its device; on failure destroys the stream
/// and records the retry cooldown so a permanently paused stream is never cached.
unsafe fn finish_open_stream(
    stream: *mut SDL_AudioStream,
    retry_after: &mut Option<Instant>,
    now: Instant,
) -> Result<*mut SDL_AudioStream, String> {
    if stream.is_null() {
        *retry_after = Some(now + AUDIO_OPEN_RETRY_COOLDOWN);
        return Err(crate::sdl::error());
    }
    // SAFETY: `stream` is non-null and owned exclusively by the caller.
    let resumed = unsafe { SDL_ResumeAudioStreamDevice(stream) };
    if !resumed {
        let err = crate::sdl::error();
        // SAFETY: `stream` is owned exclusively here and failed to resume.
        unsafe {
            SDL_DestroyAudioStream(stream);
        }
        *retry_after = Some(now + AUDIO_OPEN_RETRY_COOLDOWN);
        return Err(err);
    }
    *retry_after = None;
    Ok(stream)
}

#[cfg(test)]
fn finish_open_result(
    resume_ok: bool,
    retry_after: &mut Option<Instant>,
    now: Instant,
) -> Result<(), &'static str> {
    if !resume_ok {
        *retry_after = Some(now + AUDIO_OPEN_RETRY_COOLDOWN);
        return Err("resume failed");
    }
    *retry_after = None;
    Ok(())
}

/// Dedicated SDL3 audio playback stream for Workstation Mode (`48 kHz`, stereo `S16`).
///
/// Created strictly when Work playback consent is active, bounded to 40 ms inside
/// SDL's stream buffer, and immediately cleared, paused, and destroyed on detach,
/// revocation, focus loss, `ReleaseInput`, or playback grant loss.
pub struct SdlWorkAudioSink {
    stream: *mut SDL_AudioStream,
    active: bool,
    retry_after: Option<Instant>,
}

impl Default for SdlWorkAudioSink {
    fn default() -> Self {
        Self::new()
    }
}

impl SdlWorkAudioSink {
    pub fn new() -> Self {
        Self {
            stream: std::ptr::null_mut(),
            active: false,
            retry_after: None,
        }
    }

    pub fn is_open(&self) -> bool {
        !self.stream.is_null()
    }

    fn ensure_open(&mut self) -> Result<*mut SDL_AudioStream, String> {
        if !self.stream.is_null() {
            return Ok(self.stream);
        }
        let now = Instant::now();
        if self.retry_after.is_some_and(|until| now < until) {
            return Err("SDL audio open cooling down".into());
        }
        // SAFETY: lazily initializes SDL audio subsystem on the main thread if needed.
        unsafe {
            if SDL_WasInit(SDL_INIT_AUDIO) == 0 && !SDL_InitSubSystem(SDL_INIT_AUDIO) {
                self.retry_after = Some(now + AUDIO_OPEN_RETRY_COOLDOWN);
                return Err(crate::sdl::error());
            }
        }
        let spec = SDL_AudioSpec {
            format: SDL_AUDIO_S16,
            channels: i32::from(WORK_PLAYBACK_CHANNELS),
            freq: WORK_AUDIO_SAMPLE_RATE as i32,
        };
        // SAFETY: opens a dedicated push-only playback stream isolated from GameStream audio.
        let stream = unsafe {
            SDL_OpenAudioDeviceStream(
                SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK,
                &spec,
                None,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: `stream` is either null or owned exclusively by `self`.
        let stream = unsafe { finish_open_stream(stream, &mut self.retry_after, now)? };
        self.stream = stream;
        Ok(stream)
    }
}

impl WorkAudioSink for SdlWorkAudioSink {
    fn set_active(&mut self, active: bool) -> Result<(), String> {
        if !active {
            self.flush_and_stop();
            return Ok(());
        }
        self.active = true;
        self.ensure_open().map(|_| ())
    }

    fn write_playback_pcm(&mut self, samples: &[i16]) -> Result<(), String> {
        if !self.active {
            return Err("Work audio playback is not active".into());
        }
        if samples.len() != WORK_PLAYBACK_BLOCK_SAMPLES {
            return Err("Work audio block length mismatch".into());
        }
        let stream = self.ensure_open()?;
        let byte_len = std::mem::size_of_val(samples) as i32;
        // SAFETY: `stream` is a live dedicated SDL3 audio stream owned by `self`.
        unsafe {
            let queued = SDL_GetAudioStreamQueued(stream);
            match sdl_queue_action(queued, byte_len) {
                SdlQueueAction::Enqueue => {
                    if !SDL_PutAudioStreamData(stream, samples.as_ptr().cast(), byte_len) {
                        return Err(crate::sdl::error());
                    }
                }
                SdlQueueAction::TrimOldestAndEnqueue { drain_bytes } => {
                    if !drain_oldest_playback_bytes(stream, queued, drain_bytes) {
                        let _ = SDL_ClearAudioStream(stream);
                    }
                    if !SDL_PutAudioStreamData(stream, samples.as_ptr().cast(), byte_len) {
                        return Err(crate::sdl::error());
                    }
                }
                SdlQueueAction::ClearAndEnqueue => {
                    let _ = SDL_ClearAudioStream(stream);
                    if !SDL_PutAudioStreamData(stream, samples.as_ptr().cast(), byte_len) {
                        return Err(crate::sdl::error());
                    }
                }
            }
        }
        Ok(())
    }

    fn flush_and_stop(&mut self) {
        self.active = false;
        self.retry_after = None;
        if !self.stream.is_null() {
            // SAFETY: `stream` is owned by `self`; clear queued PCM, pause, and destroy immediately.
            unsafe {
                let _ = SDL_ClearAudioStream(self.stream);
                let _ = SDL_PauseAudioStreamDevice(self.stream);
                SDL_DestroyAudioStream(self.stream);
            }
            self.stream = std::ptr::null_mut();
        }
    }
}

impl Drop for SdlWorkAudioSink {
    fn drop(&mut self) {
        self.flush_and_stop();
    }
}

/// Isolated microphone capture source delivering 48 kHz mono `i16` PCM samples
/// for `nightjar_core::work_audio::Direction::Microphone` (`240` samples per 5 ms block).
/// Never shared with GameStream voice pipelines.
pub trait WorkMicSource {
    /// Opens/resumes the capture stream when `active` is true, or immediately clears,
    /// pauses, and destroys the capture stream when `active` is false.
    fn set_active(&mut self, active: bool) -> Result<(), String>;

    /// Enables or disables instant local mute without releasing the host peripheral grant.
    /// While muted, no microphone audio is captured or returned.
    fn set_muted(&mut self, muted: bool);

    /// True when local mute is currently active.
    fn is_muted(&self) -> bool;

    /// True when the capture stream is actively open and capturing (not muted).
    fn is_capturing(&self) -> bool;

    /// Appends freshly captured 48 kHz mono `i16` samples into `out` (bounded to <= 40 ms).
    fn read_mic_pcm(&mut self, out: &mut Vec<i16>) -> Result<usize, String>;

    /// Immediately clears queued PCM, pauses, and destroys the recording stream.
    fn flush_and_stop(&mut self);
}

/// Deterministic headless microphone source for unit tests (supports scripted PCM frames).
#[derive(Default)]
pub struct NoopWorkMicSource {
    pub active: bool,
    pub muted: bool,
    pub flush_count: u64,
    pub scripted_pcm: VecDeque<i16>,
}

impl NoopWorkMicSource {
    pub fn push_scripted_samples(&mut self, samples: &[i16]) {
        self.scripted_pcm.extend(samples.iter().copied());
    }

    fn wipe_scripted_pcm(&mut self) {
        let (front, back) = self.scripted_pcm.as_mut_slices();
        volatile_zero_i16(front);
        volatile_zero_i16(back);
        self.scripted_pcm.clear();
    }
}

impl Drop for NoopWorkMicSource {
    fn drop(&mut self) {
        self.wipe_scripted_pcm();
    }
}

impl WorkMicSource for NoopWorkMicSource {
    fn set_active(&mut self, active: bool) -> Result<(), String> {
        self.active = active;
        if !active {
            self.flush_and_stop();
        }
        Ok(())
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.wipe_scripted_pcm();
    }

    fn is_muted(&self) -> bool {
        self.muted
    }

    fn is_capturing(&self) -> bool {
        self.active && !self.muted
    }

    fn read_mic_pcm(&mut self, out: &mut Vec<i16>) -> Result<usize, String> {
        if !self.active || self.muted {
            self.wipe_scripted_pcm();
            return Ok(0);
        }
        let cap = WORK_MIC_BLOCK_SAMPLES * MAX_PLAYBACK_BLOCKS;
        let count = self.scripted_pcm.len().min(cap);
        out.reserve(count);
        for _ in 0..count {
            if let Some(s) = self.scripted_pcm.pop_front() {
                out.push(s);
            }
        }
        Ok(count)
    }

    fn flush_and_stop(&mut self) {
        self.active = false;
        self.wipe_scripted_pcm();
        self.flush_count += 1;
    }
}

/// Dedicated SDL3 recording stream for Workstation Mode (`48 kHz`, mono `S16`).
///
/// SDL3's `SDL_AudioStream` automatically converts any mono or stereo hardware
/// microphone rate/channel layout into `48 kHz` mono `i16` matching `work_audio`
/// `Direction::Microphone` 5 ms (`240`-sample) frames. Destroyed immediately on
/// mute, revoke, detach, handoff, focus loss, or drop so OS microphone indicators
/// clear promptly.
pub struct SdlWorkMicSource {
    stream: *mut SDL_AudioStream,
    active: bool,
    muted: bool,
    retry_after: Option<Instant>,
}

impl Default for SdlWorkMicSource {
    fn default() -> Self {
        Self::new()
    }
}

impl SdlWorkMicSource {
    pub fn new() -> Self {
        Self {
            stream: std::ptr::null_mut(),
            active: false,
            muted: false,
            retry_after: None,
        }
    }

    pub fn is_open(&self) -> bool {
        !self.stream.is_null()
    }

    fn close_stream(&mut self) {
        if !self.stream.is_null() {
            // SAFETY: `stream` is owned exclusively by `self`; clear, pause, and destroy immediately.
            unsafe {
                let _ = SDL_ClearAudioStream(self.stream);
                let _ = SDL_PauseAudioStreamDevice(self.stream);
                SDL_DestroyAudioStream(self.stream);
            }
            self.stream = std::ptr::null_mut();
        }
    }

    fn ensure_open(&mut self) -> Result<*mut SDL_AudioStream, String> {
        if !self.stream.is_null() {
            return Ok(self.stream);
        }
        let now = Instant::now();
        if self.retry_after.is_some_and(|until| now < until) {
            return Err("SDL recording open cooling down".into());
        }
        // SAFETY: lazily initializes SDL audio subsystem on the main thread if needed.
        unsafe {
            if SDL_WasInit(SDL_INIT_AUDIO) == 0 && !SDL_InitSubSystem(SDL_INIT_AUDIO) {
                self.retry_after = Some(now + AUDIO_OPEN_RETRY_COOLDOWN);
                return Err(crate::sdl::error());
            }
        }
        // Request 48 kHz mono S16 output from SDL3's automatic device resampler/downmixer.
        let spec = SDL_AudioSpec {
            format: SDL_AUDIO_S16,
            channels: i32::from(WORK_MIC_CHANNELS),
            freq: WORK_AUDIO_SAMPLE_RATE as i32,
        };
        // SAFETY: opens a dedicated pull-mode recording stream isolated from GameStream audio.
        let stream = unsafe {
            SDL_OpenAudioDeviceStream(
                SDL_AUDIO_DEVICE_DEFAULT_RECORDING,
                &spec,
                None,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: `stream` is either null or owned exclusively by `self`.
        let stream = unsafe { finish_open_stream(stream, &mut self.retry_after, now)? };
        self.stream = stream;
        Ok(stream)
    }
}

impl WorkMicSource for SdlWorkMicSource {
    fn set_active(&mut self, active: bool) -> Result<(), String> {
        if !active {
            self.flush_and_stop();
            return Ok(());
        }
        self.active = true;
        if self.muted {
            self.close_stream();
            return Ok(());
        }
        self.ensure_open().map(|_| ())
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        if muted {
            // Destroy recording stream immediately on mute so the OS mic indicator turns off.
            self.close_stream();
        } else if self.active {
            let _ = self.ensure_open();
        }
    }

    fn is_muted(&self) -> bool {
        self.muted
    }

    fn is_capturing(&self) -> bool {
        self.active && !self.muted && !self.stream.is_null()
    }

    fn read_mic_pcm(&mut self, out: &mut Vec<i16>) -> Result<usize, String> {
        if !self.active || self.muted {
            return Ok(0);
        }
        let stream = self.ensure_open()?;
        // SAFETY: `stream` is a live dedicated SDL3 capture stream owned by `self`.
        let mut available = unsafe { SDL_GetAudioStreamAvailable(stream) };
        if available <= 0 {
            return Ok(0);
        }
        let mut discard = mic_discard_bytes(available);
        if discard >= MIC_BLOCK_BYTES {
            // Drain only the oldest excess block-aligned speech back to target depth
            // instead of clearing the latest 40 ms, zeroizing the drained scratch buffer.
            let mut drain_buf = [0i16; WORK_MIC_BLOCK_SAMPLES];
            while discard >= MIC_BLOCK_BYTES {
                let chunk = discard.min(MIC_BLOCK_BYTES);
                // SAFETY: `drain_buf` has `MIC_BLOCK_BYTES` writable bytes.
                let got =
                    unsafe { SDL_GetAudioStreamData(stream, drain_buf.as_mut_ptr().cast(), chunk) };
                volatile_zero_i16(&mut drain_buf);
                if got <= 0 {
                    break;
                }
                discard -= got;
            }
            // SAFETY: `stream` is owned by `self`.
            available = unsafe { SDL_GetAudioStreamAvailable(stream) };
            if available <= 0 {
                return Ok(0);
            }
        }
        // Drain in full 5 ms mono block multiples unless flushing to avoid partial-block churn.
        if available < MIC_BLOCK_BYTES {
            return Ok(0);
        }
        let bytes_to_read =
            (available.min(MAX_SDL_MIC_QUEUED_BYTES) / MIC_BLOCK_BYTES) * MIC_BLOCK_BYTES;
        if bytes_to_read <= 0 {
            return Ok(0);
        }
        let sample_count = (bytes_to_read as usize) / 2;
        let start = out.len();
        out.resize(start + sample_count, 0);
        // SAFETY: `out[start..]` has exactly `bytes_to_read` writable bytes.
        let got = unsafe {
            SDL_GetAudioStreamData(stream, out[start..].as_mut_ptr().cast(), bytes_to_read)
        };
        if got < 0 {
            volatile_zero_i16(&mut out[start..]);
            out.truncate(start);
            volatile_zero_i16_spare_capacity(out);
            return Err(crate::sdl::error());
        }
        let actual_samples = (got as usize) / 2;
        if start + actual_samples < out.len() {
            volatile_zero_i16(&mut out[start + actual_samples..]);
        }
        out.truncate(start + actual_samples);
        volatile_zero_i16_spare_capacity(out);
        Ok(actual_samples)
    }

    fn flush_and_stop(&mut self) {
        self.active = false;
        self.retry_after = None;
        self.close_stream();
    }
}

impl Drop for SdlWorkMicSource {
    fn drop(&mut self) {
        self.flush_and_stop();
    }
}

struct BufferedBlock {
    received_at: Instant,
    samples: [i16; WORK_PLAYBACK_BLOCK_SAMPLES],
}

impl Drop for BufferedBlock {
    fn drop(&mut self) {
        volatile_zero_i16(&mut self.samples);
    }
}

/// Bounded local playout and microphone capture bridge for Workstation Mode.
///
/// Enforces the exact `work_audio` 8-block / 50 ms freshness contract on the
/// desktop media boundary so stale audio never accumulates and `teardown()`
/// wipes all queued PCM immediately.
pub struct WorkAudioAdapter {
    playback_enabled: bool,
    mic_enabled: bool,
    mic_muted: bool,
    playback_queue: VecDeque<BufferedBlock>,
    mic_staging: Vec<i16>,
    mic_scratch: Vec<i16>,
    last_time: Option<Instant>,
    dropped_overflow: u64,
    dropped_expired: u64,
}

impl Default for WorkAudioAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkAudioAdapter {
    pub fn new() -> Self {
        Self {
            playback_enabled: false,
            mic_enabled: false,
            mic_muted: false,
            playback_queue: VecDeque::with_capacity(MAX_PLAYBACK_BLOCKS),
            mic_staging: Vec::with_capacity(WORK_MIC_BLOCK_SAMPLES * 2),
            mic_scratch: Vec::with_capacity(WORK_MIC_BLOCK_SAMPLES * 2),
            last_time: None,
            dropped_overflow: 0,
            dropped_expired: 0,
        }
    }

    pub fn playback_enabled(&self) -> bool {
        self.playback_enabled
    }

    pub fn mic_enabled(&self) -> bool {
        self.mic_enabled
    }

    pub fn mic_muted(&self) -> bool {
        self.mic_muted
    }

    /// Synchronously zeroizes and clears all staged microphone PCM buffers.
    pub fn wipe_mic_buffers(&mut self) {
        self.clear_microphone();
    }

    pub fn set_playback_enabled(&mut self, enabled: bool) {
        self.playback_enabled = enabled;
        if !enabled {
            self.clear_playback();
        }
    }

    pub fn set_mic_enabled(&mut self, enabled: bool) {
        self.mic_enabled = enabled;
        if !enabled {
            self.clear_microphone();
        }
    }

    pub fn queued_playback_blocks(&self) -> usize {
        self.playback_queue.len()
    }

    pub fn dropped_overflow_blocks(&self) -> u64 {
        self.dropped_overflow
    }

    pub fn dropped_expired_blocks(&self) -> u64 {
        self.dropped_expired
    }

    fn advance_clock(&mut self, now: Instant) -> Result<(), AudioError> {
        if self.last_time.is_some_and(|prev| now < prev) {
            return Err(AudioError::Stale);
        }
        self.last_time = Some(now);
        self.purge_expired(now);
        Ok(())
    }

    fn purge_expired(&mut self, now: Instant) {
        while let Some(front) = self.playback_queue.front_mut() {
            if now.saturating_duration_since(front.received_at) >= PLAYBACK_EXPIRY {
                volatile_zero_i16(&mut front.samples);
                if let Some(popped) = self.playback_queue.pop_front() {
                    // Slot in `VecDeque` was just volatile-zeroed in place; skip `Drop`'s duplicate wipe.
                    std::mem::forget(popped);
                }
                self.dropped_expired += 1;
            } else {
                break;
            }
        }
    }

    /// Pushes one 5 ms stereo playback PCM block (480 `i16` samples) into the
    /// bounded queue. Drops expired blocks (>= 50 ms old) and evicts the oldest
    /// block when already at `MAX_PLAYBACK_BLOCKS` (8).
    pub fn push_playback_block(
        &mut self,
        samples: &[i16],
        received_at: Instant,
        now: Instant,
    ) -> Result<(), AudioError> {
        if !self.playback_enabled {
            return Err(AudioError::Denied);
        }
        if samples.len() != WORK_PLAYBACK_BLOCK_SAMPLES {
            return Err(AudioError::Invalid);
        }
        if received_at > now {
            return Err(AudioError::Stale);
        }
        self.advance_clock(now)?;
        if now.duration_since(received_at) >= PLAYBACK_EXPIRY {
            self.dropped_expired += 1;
            return Ok(());
        }
        if self.playback_queue.len() >= MAX_PLAYBACK_BLOCKS {
            if let Some(front) = self.playback_queue.front_mut() {
                volatile_zero_i16(&mut front.samples);
            }
            if let Some(popped) = self.playback_queue.pop_front() {
                std::mem::forget(popped);
            }
            self.dropped_overflow += 1;
        }
        let inline: [i16; WORK_PLAYBACK_BLOCK_SAMPLES] =
            samples.try_into().map_err(|_| AudioError::Invalid)?;
        self.playback_queue.push_back(BufferedBlock {
            received_at,
            samples: inline,
        });
        Ok(())
    }

    fn pop_buffered_block(&mut self, now: Instant) -> Result<BufferedBlock, AudioError> {
        if !self.playback_enabled {
            return Err(AudioError::Denied);
        }
        let had_any = !self.playback_queue.is_empty();
        self.advance_clock(now)?;
        if let Some(front) = self.playback_queue.front_mut() {
            let copied = BufferedBlock {
                received_at: front.received_at,
                samples: front.samples,
            };
            volatile_zero_i16(&mut front.samples);
            if let Some(popped) = self.playback_queue.pop_front() {
                std::mem::forget(popped);
            }
            Ok(copied)
        } else if had_any {
            Err(AudioError::Stale)
        } else {
            Err(AudioError::Unavailable)
        }
    }

    /// Pops the next fresh 5 ms playback PCM block for output delivery.
    /// Returns `Err(AudioError::Stale)` if blocks were discarded due to >= 50 ms
    /// expiry, or `Err(AudioError::Unavailable)` when empty.
    pub fn pop_playback_block(&mut self, now: Instant) -> Result<Vec<i16>, AudioError> {
        self.pop_buffered_block(now)
            .map(|block| block.samples.to_vec())
    }

    /// Stages captured 48 kHz mono microphone samples and yields sealed 5 ms
    /// [`Block`]s (240 samples each) ready for `Channels::microphone`.
    /// Never retains more than `MAX_PLAYBACK_BLOCKS` worth of mic audio.
    pub fn push_mic_samples(&mut self, samples: &[i16]) -> Result<Vec<Block>, AudioError> {
        if !self.mic_enabled || self.mic_muted {
            self.clear_microphone();
            return Err(AudioError::Denied);
        }
        let max_staging = WORK_MIC_BLOCK_SAMPLES * MAX_PLAYBACK_BLOCKS;
        self.mic_staging.extend_from_slice(samples);
        if self.mic_staging.len() > max_staging {
            let excess = self.mic_staging.len() - max_staging;
            volatile_zero_i16(&mut self.mic_staging[..excess]);
            self.mic_staging.drain(..excess);
            volatile_zero_i16_spare_capacity(&mut self.mic_staging);
        }
        let mut blocks = Vec::new();
        let mut offset = 0usize;
        while self.mic_staging.len() - offset >= WORK_MIC_BLOCK_SAMPLES {
            let end = offset + WORK_MIC_BLOCK_SAMPLES;
            match Block::new(Direction::Microphone, &self.mic_staging[offset..end]) {
                Ok(block) => blocks.push(block),
                Err(err) => {
                    self.clear_microphone();
                    return Err(err);
                }
            }
            offset = end;
        }
        if offset > 0 {
            if offset == self.mic_staging.len() {
                volatile_zero_i16_vec_full(&mut self.mic_staging);
            } else {
                volatile_zero_i16(&mut self.mic_staging[..offset]);
                self.mic_staging.drain(..offset);
                // H6: Zeroize the entire spare capacity vacated by `drain(..)` so no residual
                // PCM samples survive past `self.mic_staging.len()`.
                volatile_zero_i16_spare_capacity(&mut self.mic_staging);
            }
        }
        Ok(blocks)
    }

    /// Atomically updates microphone mute state on `source` and synchronously wipes
    /// all adapter staging buffers so zero pre-mute PCM can survive a quick mute/unmute.
    pub fn set_mic_muted_with_source<M: WorkMicSource + ?Sized>(
        &mut self,
        source: &mut M,
        muted: bool,
    ) {
        self.mic_muted = muted;
        self.clear_microphone();
        if muted {
            source.set_muted(true);
        } else if self.mic_enabled {
            source.set_muted(false);
        } else {
            source.set_muted(false);
            source.flush_and_stop();
        }
    }

    /// Wipes and drops all queued playback PCM blocks immediately.
    pub fn clear_playback(&mut self) {
        while let Some(front) = self.playback_queue.front_mut() {
            volatile_zero_i16(&mut front.samples);
            if let Some(popped) = self.playback_queue.pop_front() {
                std::mem::forget(popped);
            }
        }
    }

    /// Wipes the entire allocated staging and scratch capacities and clears all staged microphone samples.
    pub fn clear_microphone(&mut self) {
        volatile_zero_i16_vec_full(&mut self.mic_staging);
        volatile_zero_i16_vec_full(&mut self.mic_scratch);
    }

    /// Immediately stops both playback and microphone capture and wipes all
    /// buffered samples (used on focus loss, ReleaseInput, disconnect, handoff,
    /// or revocation).
    pub fn teardown(&mut self) {
        self.playback_enabled = false;
        self.mic_enabled = false;
        self.mic_muted = false;
        self.clear_playback();
        self.clear_microphone();
        self.last_time = None;
    }

    /// Tears down local audio state and immediately flushes/destroys the output `sink`.
    pub fn teardown_with_sink<S: WorkAudioSink + ?Sized>(&mut self, sink: &mut S) {
        self.teardown();
        sink.flush_and_stop();
    }

    /// Tears down local audio state and immediately flushes/destroys both `sink` and `mic`.
    pub fn teardown_with_io<S: WorkAudioSink + ?Sized, M: WorkMicSource + ?Sized>(
        &mut self,
        sink: &mut S,
        mic: &mut M,
    ) {
        self.teardown();
        sink.flush_and_stop();
        mic.flush_and_stop();
    }

    /// Drains freshly captured 48 kHz mono PCM from `source` into sealed 5 ms
    /// [`Block`]s ready for `Channels::microphone`.
    ///
    /// Strictly gated by `mic_enabled` and `!source.is_muted()`: whenever mic consent
    /// is off, immediately flushes/stops `source` and yields zero blocks. Temporary
    /// PCM scratch buffers are zeroized immediately after staging.
    pub fn drain_mic_from_source<M: WorkMicSource + ?Sized>(
        &mut self,
        source: &mut M,
    ) -> Vec<Block> {
        if !self.mic_enabled {
            self.clear_microphone();
            source.flush_and_stop();
            return Vec::new();
        }
        if self.mic_muted || source.is_muted() {
            self.clear_microphone();
            source.set_muted(true);
            return Vec::new();
        }
        if source.set_active(true).is_err() {
            self.clear_microphone();
            source.flush_and_stop();
            return Vec::new();
        }
        let mut scratch = std::mem::take(&mut self.mic_scratch);
        scratch.clear();
        let read = match source.read_mic_pcm(&mut scratch) {
            Ok(n) => n,
            Err(_) => {
                volatile_zero_i16_vec_full(&mut scratch);
                self.mic_scratch = scratch;
                self.clear_microphone();
                source.flush_and_stop();
                return Vec::new();
            }
        };
        if read == 0 {
            if !scratch.is_empty() {
                volatile_zero_i16_vec_full(&mut scratch);
            }
            self.mic_scratch = scratch;
            return Vec::new();
        }
        let blocks = match self.push_mic_samples(&scratch) {
            Ok(b) => b,
            Err(_) => {
                self.clear_microphone();
                Vec::new()
            }
        };
        volatile_zero_i16_vec_full(&mut scratch);
        self.mic_scratch = scratch;
        blocks
    }

    /// Drains all currently queued fresh 5 ms playback PCM blocks into `sink`.
    ///
    /// Strictly gated by `playback_enabled`: whenever playback consent is off,
    /// immediately flushes and stops `sink` and delivers zero blocks. Temporary
    /// PCM buffers are zeroed immediately after handoff to `sink`.
    pub fn drain_playback_to_sink<S: WorkAudioSink + ?Sized>(
        &mut self,
        now: Instant,
        sink: &mut S,
    ) -> usize {
        if !self.playback_enabled {
            sink.flush_and_stop();
            return 0;
        }
        // Advance/purge first so an empty or fully expired queue stays silent
        // and never opens or writes to the audio sink.
        if self.advance_clock(now).is_err() || self.playback_queue.is_empty() {
            return 0;
        }
        if sink.set_active(true).is_err() {
            return 0;
        }
        let mut delivered = 0;
        while let Some(front) = self.playback_queue.front_mut() {
            if now.saturating_duration_since(front.received_at) >= PLAYBACK_EXPIRY {
                volatile_zero_i16(&mut front.samples);
                if let Some(popped) = self.playback_queue.pop_front() {
                    // Backing slot inside `VecDeque` was just volatile-zeroed in place; skip
                    // `BufferedBlock::drop`'s redundant volatile wipe on the already-zeroed copy.
                    std::mem::forget(popped);
                }
                self.dropped_expired += 1;
                continue;
            }
            let wrote = sink.write_playback_pcm(&front.samples).is_ok();
            volatile_zero_i16(&mut front.samples);
            if let Some(popped) = self.playback_queue.pop_front() {
                // Backing slot inside `VecDeque` was just volatile-zeroed in place; skip
                // `BufferedBlock::drop`'s redundant volatile wipe on the already-zeroed copy.
                std::mem::forget(popped);
            }
            if wrote {
                delivered += 1;
            } else {
                break;
            }
        }
        delivered
    }

    /// Returns the freshness limit enforced by this adapter (`50 ms`).
    pub const fn expiry() -> Duration {
        PLAYBACK_EXPIRY
    }
}

impl Drop for WorkAudioAdapter {
    fn drop(&mut self) {
        self.teardown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_playback_to_sink_enforces_grant_lifecycle_and_flush_on_loss() {
        let mut audio = WorkAudioAdapter::new();
        let mut sink = NoopWorkAudioSink::default();
        let t0 = Instant::now();
        let block = vec![11i16; WORK_PLAYBACK_BLOCK_SAMPLES];

        // Playback disabled: drain immediately flushes/stops sink and writes nothing.
        assert_eq!(audio.drain_playback_to_sink(t0, &mut sink), 0);
        assert!(!sink.active);
        assert_eq!(sink.blocks_written, 0);
        assert_eq!(sink.flush_count, 1);

        // Enable playback grant and enqueue two fresh 5 ms blocks.
        audio.set_playback_enabled(true);
        audio.push_playback_block(&block, t0, t0).unwrap();
        audio
            .push_playback_block(&block, t0, t0 + Duration::from_millis(5))
            .unwrap();
        assert_eq!(
            audio.drain_playback_to_sink(t0 + Duration::from_millis(10), &mut sink),
            2
        );
        assert!(sink.active);
        assert_eq!(sink.blocks_written, 2);
        assert_eq!(audio.queued_playback_blocks(), 0);

        // Revoking playback grant immediately clears queued audio and flushes/stops sink.
        audio
            .push_playback_block(
                &block,
                t0 + Duration::from_millis(15),
                t0 + Duration::from_millis(15),
            )
            .unwrap();
        assert_eq!(audio.queued_playback_blocks(), 1);
        audio.set_playback_enabled(false);
        assert_eq!(audio.queued_playback_blocks(), 0);
        assert_eq!(
            audio.drain_playback_to_sink(t0 + Duration::from_millis(20), &mut sink),
            0
        );
        assert!(!sink.active);
        assert_eq!(sink.flush_count, 2);

        // Re-enable, queue, then teardown_with_sink flushes immediately.
        audio.set_playback_enabled(true);
        audio
            .push_playback_block(
                &block,
                t0 + Duration::from_millis(25),
                t0 + Duration::from_millis(25),
            )
            .unwrap();
        assert_eq!(
            audio.drain_playback_to_sink(t0 + Duration::from_millis(25), &mut sink),
            1
        );
        assert!(sink.active);
        audio.teardown_with_sink(&mut sink);
        assert!(!audio.playback_enabled());
        assert!(!sink.active);
        assert_eq!(sink.flush_count, 3);
    }

    #[test]
    fn playback_queue_enforces_8_block_bound_and_50ms_expiry() {
        let mut audio = WorkAudioAdapter::new();
        let t0 = Instant::now();
        let block = vec![42i16; WORK_PLAYBACK_BLOCK_SAMPLES];

        // Denied until playback consent is active.
        assert_eq!(
            audio.push_playback_block(&block, t0, t0),
            Err(AudioError::Denied)
        );

        audio.set_playback_enabled(true);
        // Wrong sample length rejected.
        assert_eq!(
            audio.push_playback_block(&[1, 2, 3], t0, t0),
            Err(AudioError::Invalid)
        );

        // Push 11 blocks (3 over MAX_PLAYBACK_BLOCKS=8): oldest 3 dropped.
        for i in 1..=(MAX_PLAYBACK_BLOCKS + 3) {
            let mut b = vec![0i16; WORK_PLAYBACK_BLOCK_SAMPLES];
            b[0] = i as i16;
            audio.push_playback_block(&b, t0, t0).unwrap();
            assert!(audio.queued_playback_blocks() <= MAX_PLAYBACK_BLOCKS);
        }
        assert_eq!(audio.queued_playback_blocks(), MAX_PLAYBACK_BLOCKS);
        assert_eq!(audio.dropped_overflow_blocks(), 3);

        // First popped block is #4 (1, 2, 3 were evicted).
        let first = audio
            .pop_playback_block(t0 + Duration::from_millis(10))
            .unwrap();
        assert_eq!(first[0], 4);

        // At 50 ms expiry, all remaining blocks stamped at t0 are dropped.
        let t_expired = t0 + PLAYBACK_EXPIRY;
        assert_eq!(audio.pop_playback_block(t_expired), Err(AudioError::Stale));
        assert_eq!(audio.queued_playback_blocks(), 0);
        assert_eq!(audio.dropped_expired_blocks(), 7);

        // Already-expired incoming block is dropped without entering queue.
        audio.push_playback_block(&block, t0, t_expired).unwrap();
        assert_eq!(audio.queued_playback_blocks(), 0);
    }

    #[test]
    fn playback_freshness_survives_push_to_sink_and_empty_queue_stays_silent() {
        let mut audio = WorkAudioAdapter::new();
        let mut sink = NoopWorkAudioSink::default();
        let base = Instant::now();
        let block = vec![17i16; WORK_PLAYBACK_BLOCK_SAMPLES];

        audio.set_playback_enabled(true);
        // Enabled playback with no fresh block must not open/start the sink.
        assert_eq!(audio.drain_playback_to_sink(base, &mut sink), 0);
        assert!(!sink.active);
        assert_eq!(sink.blocks_written, 0);
        assert_eq!(sink.flush_count, 0);

        // A block timestamped with its local first-byte receipt time is
        // discarded at >= 50 ms on the way to the sink.
        audio
            .push_playback_block(&block, base, base + Duration::from_millis(10))
            .unwrap();
        let _ = audio.drain_playback_to_sink(base + Duration::from_millis(49), &mut sink);
        assert_eq!(sink.blocks_written, 1);
        assert!(sink.active);

        audio
            .push_playback_block(
                &block,
                base + Duration::from_millis(60),
                base + Duration::from_millis(60),
            )
            .unwrap();
        let expired_at = base + Duration::from_millis(60) + PLAYBACK_EXPIRY;
        assert_eq!(audio.drain_playback_to_sink(expired_at, &mut sink), 0);
        // The already-expired block is discarded before writing to the sink.
        assert_eq!(sink.blocks_written, 1);

        // Incoming already-expired blocks never start playback.
        audio.teardown_with_sink(&mut sink);
        let mut fresh_sink = NoopWorkAudioSink::default();
        audio.set_playback_enabled(true);
        let late = expired_at + Duration::from_millis(10);
        audio.push_playback_block(&block, base, late).unwrap();
        assert_eq!(audio.drain_playback_to_sink(late, &mut fresh_sink), 0);
        assert!(!fresh_sink.active);
        assert_eq!(fresh_sink.blocks_written, 0);
        assert_eq!(audio.dropped_expired_blocks(), 2);
    }

    #[test]
    fn sdl_queue_trims_oldest_to_target_depth() {
        let block_bytes = (WORK_PLAYBACK_BLOCK_SAMPLES * 2) as i32;
        assert_eq!(MAX_PLAYBACK_BLOCKS, 8);
        assert_eq!(
            MAX_SDL_QUEUED_BYTES,
            block_bytes * MAX_PLAYBACK_BLOCKS as i32
        );
        assert_eq!(sdl_queue_action(0, block_bytes), SdlQueueAction::Enqueue);
        assert_eq!(
            sdl_queue_action(MAX_SDL_QUEUED_BYTES - block_bytes, block_bytes),
            SdlQueueAction::Enqueue
        );
        // At 8 blocks queued + 1 incoming (9 > 8), trim oldest 5 blocks so 3 old + 1 new = 4 blocks (20 ms).
        assert_eq!(
            sdl_queue_action(MAX_SDL_QUEUED_BYTES, block_bytes),
            SdlQueueAction::TrimOldestAndEnqueue {
                drain_bytes: block_bytes * 5
            }
        );
        // Large backlog trims down to target depth in whole blocks rather than clearing or dropping newest.
        assert_eq!(
            sdl_queue_action(MAX_SDL_QUEUED_BYTES * 2 + 1, block_bytes),
            SdlQueueAction::TrimOldestAndEnqueue {
                drain_bytes: block_bytes * 14
            }
        );
        assert_eq!(
            sdl_queue_action(-1, block_bytes),
            SdlQueueAction::ClearAndEnqueue
        );

        // Microphone backlog trimming discards only oldest whole 5 ms blocks back to 20 ms target.
        assert_eq!(mic_discard_bytes(0), 0);
        assert_eq!(mic_discard_bytes(MAX_SDL_MIC_QUEUED_BYTES), 0);
        assert_eq!(
            mic_discard_bytes(MAX_SDL_MIC_QUEUED_BYTES + MIC_BLOCK_BYTES),
            MIC_BLOCK_BYTES * 5
        );
        assert_eq!(
            mic_discard_bytes(MAX_SDL_MIC_QUEUED_BYTES * 2 + 100),
            MIC_BLOCK_BYTES * 12
        );
    }

    #[test]
    fn microphone_and_teardown_clear_all_state() {
        let mut audio = WorkAudioAdapter::new();
        let samples = vec![123i16; WORK_MIC_BLOCK_SAMPLES * 2 + 10];
        assert_eq!(
            audio.push_mic_samples(&samples).err(),
            Some(AudioError::Denied)
        );

        audio.set_mic_enabled(true);
        let blocks = audio.push_mic_samples(&samples).unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].samples().len(), WORK_MIC_BLOCK_SAMPLES);
        assert_eq!(blocks[0].direction(), Direction::Microphone);

        audio.set_playback_enabled(true);
        let t0 = Instant::now();
        audio
            .push_playback_block(&vec![7i16; WORK_PLAYBACK_BLOCK_SAMPLES], t0, t0)
            .unwrap();
        assert_eq!(audio.queued_playback_blocks(), 1);

        audio.teardown();
        assert!(!audio.playback_enabled());
        assert!(!audio.mic_enabled());
        assert_eq!(audio.queued_playback_blocks(), 0);
        assert_eq!(
            audio.push_mic_samples(&[0; 240]).err(),
            Some(AudioError::Denied)
        );
    }

    #[test]
    fn drain_mic_from_source_enforces_grant_mute_and_flush_on_revocation() {
        let mut audio = WorkAudioAdapter::new();
        let mut mic = NoopWorkMicSource::default();
        mic.push_scripted_samples(&vec![321i16; WORK_MIC_BLOCK_SAMPLES * 2]);

        // Disabled mic immediately flushes/stops source and produces zero blocks.
        assert!(audio.drain_mic_from_source(&mut mic).is_empty());
        assert!(!mic.active);
        assert_eq!(mic.flush_count, 1);

        // Enable mic grant -> drains exact 5 ms (240-sample) Microphone blocks.
        audio.set_mic_enabled(true);
        mic.push_scripted_samples(&vec![77i16; WORK_MIC_BLOCK_SAMPLES * 2 + 20]);
        let blocks = audio.drain_mic_from_source(&mut mic);
        assert!(mic.active);
        assert!(mic.is_capturing());
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].direction(), Direction::Microphone);
        assert_eq!(blocks[0].samples().len(), WORK_MIC_BLOCK_SAMPLES);

        // Local mute suppresses capture without dropping the host grant.
        mic.set_muted(true);
        mic.push_scripted_samples(&vec![99i16; WORK_MIC_BLOCK_SAMPLES]);
        assert!(!mic.is_capturing());
        assert!(audio.drain_mic_from_source(&mut mic).is_empty());

        // Unmute resumes clean capture.
        mic.set_muted(false);
        mic.push_scripted_samples(&vec![55i16; WORK_MIC_BLOCK_SAMPLES]);
        let resumed = audio.drain_mic_from_source(&mut mic);
        assert_eq!(resumed.len(), 1);
        assert_eq!(resumed[0].samples()[0], 55);

        // Grant revocation flushes/stops mic immediately.
        audio.set_mic_enabled(false);
        assert!(audio.drain_mic_from_source(&mut mic).is_empty());
        assert!(!mic.active);
        assert_eq!(mic.flush_count, 2);

        // Teardown with both sink and mic stops both.
        let mut sink = NoopWorkAudioSink::default();
        audio.set_playback_enabled(true);
        audio.set_mic_enabled(true);
        let _ = sink.set_active(true);
        let _ = mic.set_active(true);
        audio.teardown_with_io(&mut sink, &mut mic);
        assert!(!sink.active);
        assert!(!mic.active);
    }

    #[test]
    fn mic_mute_and_quick_unmute_leaks_zero_pre_mute_pcm() {
        let mut audio = WorkAudioAdapter::new();
        let mut mic = NoopWorkMicSource::default();
        audio.set_mic_enabled(true);
        mic.set_active(true).unwrap();

        // Stage partial (< 240 samples) pre-mute PCM inside adapter staging AND inside mic source.
        assert!(audio.push_mic_samples(&[999i16; 120]).unwrap().is_empty());
        mic.push_scripted_samples(&[888i16; WORK_MIC_BLOCK_SAMPLES]);

        // Synchronously mute, then immediately unmute without an intermediate drain tick.
        audio.set_mic_muted_with_source(&mut mic, true);
        assert!(mic.is_muted());
        assert!(!mic.is_capturing());
        audio.set_mic_muted_with_source(&mut mic, false);
        assert!(!mic.is_muted());

        // Only fresh post-unmute samples may ever emerge.
        mic.push_scripted_samples(&[42i16; WORK_MIC_BLOCK_SAMPLES]);
        let blocks = audio.drain_mic_from_source(&mut mic);
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].samples().iter().all(|&s| s == 42));
    }

    #[test]
    fn h6_drained_pcm_spare_capacity_is_volatile_zeroized() {
        let mut audio = WorkAudioAdapter::new();
        audio.set_mic_enabled(true);

        // Push 2 full blocks (480 samples) of non-zero sentinel PCM, then verify the ENTIRE
        // backing allocation (`0..capacity`, including spare capacity past `len()`) is zeroed!
        let sentinel = vec![0x5A5Ai16; WORK_MIC_BLOCK_SAMPLES * 2];
        let blocks = audio.push_mic_samples(&sentinel).unwrap();
        assert_eq!(blocks.len(), 2);
        assert!(audio.mic_staging.is_empty());
        assert!(audio.mic_staging.capacity() >= WORK_MIC_BLOCK_SAMPLES * 2);

        let cap = audio.mic_staging.capacity();
        // SAFETY: `mic_staging` owns a live heap allocation of `cap` `i16` elements, and
        // `volatile_zero_i16_spare_capacity` initialized every element in `0..cap` to `0i16`.
        let backing = unsafe { std::slice::from_raw_parts(audio.mic_staging.as_ptr(), cap) };
        assert!(
            backing.iter().all(|&sample| sample == 0),
            "drained PCM Vec spare capacity must contain zero residual samples"
        );

        // Also test partial staging + wipe_mic_buffers zeroes full backing capacity.
        assert!(
            audio
                .push_mic_samples(&[0x3C3Ci16; WORK_MIC_BLOCK_SAMPLES / 2])
                .unwrap()
                .is_empty()
        );
        audio.wipe_mic_buffers();
        let cap_after_wipe = audio.mic_staging.capacity();
        // SAFETY: `volatile_zero_i16_vec_full` initialized all `0..cap_after_wipe` slots to `0`.
        let backing_after_wipe =
            unsafe { std::slice::from_raw_parts(audio.mic_staging.as_ptr(), cap_after_wipe) };
        assert!(
            backing_after_wipe.iter().all(|&sample| sample == 0),
            "wiped PCM Vec spare capacity must contain zero residual samples"
        );
    }

    #[test]
    fn finish_open_result_arms_cooldown_on_resume_failure() {
        let now = Instant::now();
        let mut retry_after = None;
        assert!(finish_open_result(false, &mut retry_after, now).is_err());
        assert_eq!(retry_after, Some(now + AUDIO_OPEN_RETRY_COOLDOWN));
        assert!(finish_open_result(true, &mut retry_after, now).is_ok());
        assert_eq!(retry_after, None);
    }

    #[test]
    fn drain_playback_drops_out_of_order_expired_block_behind_fresh_front() {
        #[derive(Default)]
        struct RecordingSink {
            active: bool,
            blocks: Vec<Vec<i16>>,
        }
        impl WorkAudioSink for RecordingSink {
            fn set_active(&mut self, active: bool) -> Result<(), String> {
                self.active = active;
                Ok(())
            }
            fn write_playback_pcm(&mut self, samples: &[i16]) -> Result<(), String> {
                assert!(self.active);
                self.blocks.push(samples.to_vec());
                Ok(())
            }
            fn flush_and_stop(&mut self) {
                self.active = false;
            }
        }

        let mut audio = WorkAudioAdapter::new();
        audio.set_playback_enabled(true);
        let t0 = Instant::now();
        let fresh1 = vec![11i16; WORK_PLAYBACK_BLOCK_SAMPLES];
        let older_expired = vec![22i16; WORK_PLAYBACK_BLOCK_SAMPLES];
        let fresh3 = vec![33i16; WORK_PLAYBACK_BLOCK_SAMPLES];

        // Queue a fresh block (`t0 + 40 ms`), then an out-of-order older block (`t0 + 10 ms`,
        // still fresh at `t0 + 40 ms`), then another fresh block (`t0 + 45 ms`).
        audio
            .push_playback_block(
                &fresh1,
                t0 + Duration::from_millis(40),
                t0 + Duration::from_millis(40),
            )
            .unwrap();
        audio
            .push_playback_block(
                &older_expired,
                t0 + Duration::from_millis(10),
                t0 + Duration::from_millis(40),
            )
            .unwrap();
        audio
            .push_playback_block(
                &fresh3,
                t0 + Duration::from_millis(45),
                t0 + Duration::from_millis(45),
            )
            .unwrap();

        // At `t0 + 65 ms`: `fresh1` (25 ms old) and `fresh3` (20 ms old) are fresh, while the
        // middle out-of-order block is 55 ms old (>= 50 ms PLAYBACK_EXPIRY) and must be dropped.
        let mut sink = RecordingSink::default();
        let delivered = audio.drain_playback_to_sink(t0 + Duration::from_millis(65), &mut sink);
        assert_eq!(delivered, 2);
        assert_eq!(audio.queued_playback_blocks(), 0);
        assert_eq!(audio.dropped_expired_blocks(), 1);
        assert_eq!(sink.blocks.len(), 2);
        assert!(sink.blocks[0].iter().all(|&s| s == 11));
        assert!(sink.blocks[1].iter().all(|&s| s == 33));
    }
}
