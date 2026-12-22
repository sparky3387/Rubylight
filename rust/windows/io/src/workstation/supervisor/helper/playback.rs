//! Dedicated low-latency Work application playback. The bounded-period
//! verifier on the helper control thread owns every full identity, endpoint
//! and approval check; the audio thread only services its own binary pipe,
//! checks the cheap `PlaybackGate` fence, and reads already-verified process
//! loopback sources. Capture timestamps stay attached to their original
//! samples and expired blocks are dropped, never rebased.

use super::super::service::{
    self,
    media_wire::{self, PlaybackReq, PlaybackRespKind},
};
use super::super::wait_for_pipe;
use crate::audio::{ProcessActivation, TimedProcessLoopback};
use crate::os_helpers::ComGuard;
use crate::process::AudioProcess;
use anyhow::{Result, ensure};
use butterpollo_media_policy::workstation::playback::{BLOCK_EXPIRY, PlaybackGate};
use butterpollo_session::{
    audio_scope::Identity, workstation::provider::audio::MAX_PLAYBACK_BLOCKS,
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

const FRAMES: usize = 240;
const SAMPLES: usize = 2 * FRAMES;
#[cfg(test)]
const PERIOD: Duration = Duration::from_millis(5);
const ACTIVE_POLL: Duration = Duration::from_micros(250);
const IDLE_POLL: Duration = Duration::from_millis(2);
const REPLY_TIMEOUT: Duration = Duration::from_secs(1);

/// One approved running child process whose audio belongs to the Work mix.
/// The verifier returns this only after fresh process, executable and worker
/// checks; the audio thread re-pins the exact PID and creation time when it
/// opens the process loopback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaybackSource {
    pub app: u64,
    pub identity: Identity,
}

struct PlaybackShared {
    gate: PlaybackGate<Vec<PlaybackSource>>,
    stop_route: AtomicU64,
    stop_all: AtomicU64,
    shutdown: AtomicBool,
}

pub(super) struct PlaybackServer {
    shared: Arc<PlaybackShared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl PlaybackServer {
    pub(super) fn start(
        pipe: crate::ipc::WorkstationMedia,
        gate: PlaybackGate<Vec<PlaybackSource>>,
        generation: u64,
    ) -> Result<Self> {
        let shared = Arc::new(PlaybackShared {
            gate,
            stop_route: AtomicU64::new(0),
            stop_all: AtomicU64::new(0),
            shutdown: AtomicBool::new(false),
        });
        let thread_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("work-playback".into())
            .spawn(move || {
                if let Err(error) = serve(pipe, generation, &thread_shared) {
                    thread_shared.gate.invalidate();
                    tracing::warn!(%error, "Work playback channel stopped");
                }
            })?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    pub(super) fn stop_route(&self, route: u64) {
        if route != 0 {
            match self.shared.stop_route.compare_exchange(
                0,
                route,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {}
                Err(existing) if existing == route => {}
                Err(_) => self.stop_all(),
            }
        }
    }

    pub(super) fn stop_all(&self) {
        self.shared.stop_all.fetch_add(1, Ordering::AcqRel);
    }

    pub(super) fn invalidate(&self) {
        self.shared.gate.invalidate();
    }
}

impl Drop for PlaybackServer {
    fn drop(&mut self) {
        self.shared.gate.invalidate();
        self.shared.shutdown.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(
    pipe: crate::ipc::WorkstationMedia,
    generation: u64,
    shared: &PlaybackShared,
) -> Result<()> {
    ensure!(generation != 0, "invalid playback generation");
    let _com = ComGuard::new()?;
    let mut sequence = 0u64;
    let mut engine = Engine::default();
    let mut seen_stop_all = 0u64;
    let mut last_message = Instant::now();
    let mut rx_buf = Zeroizing::new(Vec::with_capacity(media_wire::PLAYBACK_REQ_LEN));
    while !shared.shutdown.load(Ordering::Acquire) {
        let stop_all = shared.stop_all.load(Ordering::Acquire);
        let stop = shared.stop_route.swap(0, Ordering::AcqRel);
        if stop_all != seen_stop_all {
            seen_stop_all = stop_all;
            engine.stop_all();
        } else if stop != 0 {
            engine.stop_route(stop);
        }
        if !pipe.try_receive_into(&mut rx_buf)? {
            wait_for_pipe(if last_message.elapsed() < Duration::from_millis(50) {
                ACTIVE_POLL
            } else {
                IDLE_POLL
            });
            continue;
        }
        last_message = Instant::now();
        let (req_generation, seq, request) = media_wire::decode_playback_request(&rx_buf)?;
        rx_buf.clear();
        ensure!(
            req_generation == generation && sequence.checked_add(1) == Some(seq),
            "workstation playback sequence changed"
        );
        match request {
            PlaybackReq::Pull { route, limit } => {
                // Single round-trip pull: the host checked its grant and pin
                // right before sending this request and rechecks on receipt.
                let began = Instant::now();
                if !shared.gate.is_valid(began) {
                    // Transient fence expiry or an in-flight control RPC must
                    // not tear down live TimedProcessLoopback handles. Keep
                    // withholding output until the bounded verifier republishes;
                    // explicit revocation or route loss uses stop_route/stop_all.
                    engine.clear_mixed();
                    media_wire::write_playback_resp_header(
                        &mut engine.output_buf,
                        generation,
                        seq,
                        PlaybackRespKind::Audio { count: 0 },
                    )?;
                } else {
                    let count = engine.playback(
                        route,
                        usize::from(limit),
                        began,
                        generation,
                        seq,
                        &shared.gate,
                    )?;
                    if count == 0 || !shared.gate.is_valid(Instant::now()) {
                        engine.clear_mixed();
                        media_wire::write_playback_resp_header(
                            &mut engine.output_buf,
                            generation,
                            seq,
                            PlaybackRespKind::Audio { count: 0 },
                        )?;
                    }
                }
            }
            PlaybackReq::Stop { route } => {
                engine.stop_route(route);
                media_wire::write_playback_resp_header(
                    &mut engine.output_buf,
                    generation,
                    seq,
                    PlaybackRespKind::Done,
                )?;
            }
        }
        let sent =
            service::write_bytes_retry(&pipe, &engine.output_buf, Instant::now() + REPLY_TIMEOUT)?;
        engine.output_buf.zeroize();
        engine.output_buf.clear();
        ensure!(sent, "workstation playback reply timed out");
        sequence = seq;
    }
    engine.clear();
    Ok(())
}

struct Engine {
    route: Option<u64>,
    mix: Mix,
    mixed: Vec<Option<Stereo>>,
    read_buf: Vec<Stereo>,
    samples_buf: Zeroizing<Vec<f32>>,
    output_buf: Zeroizing<Vec<u8>>,
    expected: BTreeMap<u64, Identity>,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            route: None,
            mix: Mix::default(),
            mixed: Vec::with_capacity(MAX_PLAYBACK_BLOCKS),
            read_buf: Vec::with_capacity(MAX_PLAYBACK_BLOCKS),
            samples_buf: Zeroizing::new(Vec::with_capacity(SAMPLES)),
            output_buf: Zeroizing::new(Vec::with_capacity(
                media_wire::PLAYBACK_RESP_HEADER_LEN
                    + MAX_PLAYBACK_BLOCKS * (media_wire::PLAYBACK_BLOCK_HEADER_LEN + SAMPLES * 2),
            )),
            expected: BTreeMap::new(),
        }
    }
}

impl Engine {
    fn clear_mixed(&mut self) {
        self.mixed.clear();
        self.read_buf.clear();
        self.samples_buf.zeroize();
        self.samples_buf.clear();
    }

    fn clear(&mut self) {
        self.mix.0.clear();
        self.clear_mixed();
    }

    fn stop_route(&mut self, route: u64) {
        if self.route == Some(route) {
            self.route = None;
            self.clear();
        }
    }

    fn stop_all(&mut self) {
        self.route = None;
        self.clear();
    }

    fn playback(
        &mut self,
        route: u64,
        limit: usize,
        began: Instant,
        generation: u64,
        sequence: u64,
        gate: &PlaybackGate<Vec<PlaybackSource>>,
    ) -> Result<usize> {
        ensure!((1..=MAX_PLAYBACK_BLOCKS).contains(&limit));
        let Some(sources) = gate.snapshot(Instant::now()) else {
            // Keep live loopback handles on transient fence expiry; withhold output.
            self.clear_mixed();
            return Ok(0);
        };
        if self.route != Some(route) {
            self.route = Some(route);
            self.clear();
        }
        self.expected.clear();
        for source in &sources {
            self.expected.insert(source.app, source.identity);
        }
        self.mix
            .0
            .retain(|app, source| self.expected.get(app) == Some(&source.identity));
        self.mixed.clear();
        self.mixed.resize_with(limit, || None);
        for source in &sources {
            let blocks = self.mix.0.entry(source.app).or_insert_with(|| Source {
                identity: source.identity,
                capture: Capture::RetryAt(began),
            });
            if blocks.identity != source.identity {
                continue;
            }
            let ready = blocks.read(limit, &mut self.read_buf, &mut self.samples_buf);
            if ready.is_err() {
                blocks.retry();
                self.read_buf.clear();
                self.samples_buf.zeroize();
                self.samples_buf.clear();
            } else if !self.read_buf.is_empty() {
                mix_into(&mut self.mixed, &mut self.read_buf);
            }
        }
        if !gate.is_valid(Instant::now()) {
            self.clear_mixed();
            return Ok(0);
        }
        let count = encode_packets(
            &self.mixed,
            began,
            generation,
            sequence,
            &mut self.output_buf,
        )?;
        self.clear_mixed();
        Ok(count)
    }
}

#[derive(Default)]
struct Mix(BTreeMap<u64, Source>);

struct Source {
    identity: Identity,
    capture: Capture,
}

enum Capture {
    Opening(ProcessActivation),
    Live(Box<TimedProcessLoopback>),
    RetryAt(Instant),
}

struct Stereo {
    at: Instant,
    samples: [f32; SAMPLES],
}

impl Drop for Stereo {
    fn drop(&mut self) {
        self.samples.zeroize();
    }
}

// Align the newest complete blocks from different application processes.
// A silent or still opening app must not truncate another source's output.
fn mix_into(output: &mut [Option<Stereo>], source: &mut Vec<Stereo>) {
    for (slot, block) in output.iter_mut().rev().zip(source.drain(..).rev()) {
        match slot {
            None => *slot = Some(block),
            Some(mixed) => {
                mixed.at = mixed.at.min(block.at);
                for (out, sample) in mixed.samples.iter_mut().zip(&block.samples) {
                    *out += sample;
                }
            }
        }
    }
}

fn encode_packets(
    mixed: &[Option<Stereo>],
    began: Instant,
    generation: u64,
    sequence: u64,
    out: &mut Vec<u8>,
) -> Result<usize> {
    let mut latest = began;
    let mut ages = [0u32; MAX_PLAYBACK_BLOCKS];
    let mut indices = [0usize; MAX_PLAYBACK_BLOCKS];
    let mut count = 0usize;
    for (idx, slot) in mixed.iter().enumerate().rev() {
        let Some(block) = slot.as_ref() else {
            continue;
        };
        if count >= MAX_PLAYBACK_BLOCKS {
            break;
        }
        // Clamp conservatively across sources. Starting a new RPC or
        // mixing a later source must never make older samples younger.
        latest = latest.min(block.at);
        let age = began.checked_duration_since(latest).unwrap_or_default();
        if age >= BLOCK_EXPIRY {
            break;
        }
        ages[count] = age.as_nanos().div_ceil(1000) as u32;
        indices[count] = idx;
        count += 1;
    }
    media_wire::write_playback_resp_header(
        out,
        generation,
        sequence,
        PlaybackRespKind::Audio { count: count as u8 },
    )?;
    for k in (0..count).rev() {
        let block = mixed[indices[k]].as_ref().expect("indexed mixed block");
        media_wire::append_playback_block_f32(out, ages[k], &block.samples)?;
    }
    Ok(count)
}

impl Source {
    fn retry(&mut self) {
        // Activation or a read can fail for one process independently of
        // the pinned desktop and endpoint. Never substitute a device mix.
        tracing::warn!("Work application loopback unavailable, retrying");
        self.capture = Capture::RetryAt(Instant::now() + Duration::from_secs(1));
    }

    fn read(
        &mut self,
        limit: usize,
        output: &mut Vec<Stereo>,
        samples: &mut Zeroizing<Vec<f32>>,
    ) -> Result<()> {
        output.clear();
        let retry = match &self.capture {
            Capture::RetryAt(at) => Some(*at),
            _ => None,
        };
        if let Some(at) = retry {
            if Instant::now() < at {
                return Ok(());
            }
            let pinned = AudioProcess::open(self.identity)?;
            self.capture = match ProcessActivation::new(pinned) {
                Ok(activation) => Capture::Opening(activation),
                Err(error) => {
                    self.retry();
                    return Err(error);
                }
            };
        }
        if let Capture::Opening(open) = &self.capture {
            let Some(capture) = open.poll(2)? else {
                return Ok(());
            };
            self.capture = Capture::Live(Box::new(TimedProcessLoopback::new(capture)?));
        }
        let Capture::Live(capture) = &mut self.capture else {
            return Ok(());
        };
        ensure!(capture.process_identity() == Some(self.identity));
        for _ in 0..limit {
            samples.clear();
            let captured = capture.read_into(FRAMES, samples)?;
            let ready = !samples.is_empty();
            let remaining = capture.queued_frames_48k();
            if let Some(at) = fresh(captured, Instant::now()) {
                ensure!(samples.len() == SAMPLES && samples.iter().all(|n| n.is_finite()));
                let mut block = Stereo {
                    at,
                    samples: [0.; SAMPLES],
                };
                block.samples.copy_from_slice(samples);
                output.push(block);
            }
            samples.zeroize();
            if !ready || remaining < FRAMES as u64 {
                break;
            }
        }
        Ok(())
    }
}

fn fresh(captured: Option<Instant>, now: Instant) -> Option<Instant> {
    captured.filter(|at| {
        now.checked_duration_since(*at)
            .is_some_and(|age| age < BLOCK_EXPIRY)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_media_policy::workstation::playback::CaptureTimes;

    fn decode_packets(mixed: &[Option<Stereo>], began: Instant) -> Vec<service::PlaybackPacket> {
        let mut buf = Vec::new();
        encode_packets(mixed, began, 1, 1, &mut buf).unwrap();
        let (_, _, media_wire::PlaybackResp::Audio(packets)) =
            media_wire::decode_playback_response(&buf).unwrap()
        else {
            panic!("expected audio response");
        };
        packets
    }

    #[test]
    fn short_and_silent_sources_preserve_the_longer_stream_and_clip_the_sum() {
        let start = Instant::now();
        let now = start + PERIOD * 3;
        let sample = |n, value| Stereo {
            at: start + PERIOD * n,
            samples: [value; SAMPLES],
        };
        let mut mix = vec![None, None, None];
        let mut src_a = vec![sample(0, -0.5), sample(1, 0.75)];
        let mut src_b = vec![sample(2, 0.5)];
        let mut empty = Vec::new();
        mix_into(&mut mix, &mut src_a);
        mix_into(&mut mix, &mut src_b);
        mix_into(&mut mix, &mut empty);
        let frames = decode_packets(&mix, now);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].age_us, 15000);
        assert_eq!(frames[0].samples, vec![-16383; SAMPLES]);
        assert_eq!(frames[1].age_us, 10000);
        assert_eq!(frames[1].samples, vec![32767; SAMPLES]);
    }

    #[test]
    fn capture_age_is_preserved_and_expired_blocks_are_dropped() {
        let start = Instant::now();
        let old = Stereo {
            at: start,
            samples: [0.25; SAMPLES],
        };
        let fresh_block = Stereo {
            at: start + PERIOD * 8,
            samples: [0.5; SAMPLES],
        };
        let later = start + PERIOD * 10;
        // The old block is 50 ms old (>= BLOCK_EXPIRY) and must be dropped;
        // the fresh block keeps its own 10 ms original age.
        let frames = decode_packets(&[Some(old), Some(fresh_block)], later);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].age_us, 10000);
        assert_eq!(frames[0].samples, vec![16383; SAMPLES]);

        let start = Instant::now();
        let mut times = CaptureTimes::default();
        times.push(480, Some(start), 480);
        let read = start + PERIOD * 2;
        assert_eq!(fresh(times.read(240, 240), read), Some(start));
        assert_eq!(fresh(times.read(240, 0), read), Some(start + PERIOD));
        let later = start + BLOCK_EXPIRY * 2;
        times.push(480, Some(later), 480);
        assert_eq!(fresh(times.read(240, 240), later + PERIOD), Some(later));
        assert_eq!(fresh(Some(later), later + BLOCK_EXPIRY), None);
    }

    #[test]
    fn a_partial_packet_and_a_stall_do_not_refresh_stale_audio() {
        let start = Instant::now();
        let mut times = CaptureTimes::default();
        times.push(120, Some(start), 120);
        assert!(fresh(times.read(0, 120), start + PERIOD).is_none());
        times.push(120, Some(start + PERIOD), 240);
        assert!(fresh(times.read(240, 0), start + BLOCK_EXPIRY).is_none());
        let later = start + BLOCK_EXPIRY * 4;
        times.push(960, Some(start), 960);
        assert!(fresh(times.read(240, 240), later).is_none());
        assert!(fresh(times.read(240, 0), later).is_none());
        times.push(240, Some(later), 240);
        assert_eq!(fresh(times.read(240, 0), later + PERIOD), Some(later));
        assert!(fresh(Some(later + PERIOD), later).is_none());
    }
}
