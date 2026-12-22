//! What the audio device plays between packets. A lost packet, and a device that asks for more
//! than is queued, are both filled with Opus packet loss concealment, one packet's length at a
//! time, instead of silence, fading quickly out to silence past [`PLC_FULL_MS`] so sustained
//! outages never warble. A packet whose time concealment already played (or that overflows the
//! queue) is still decoded so stateful codecs (Opus) stay in sync with the encoder, then its PCM
//! is skipped so riding out a single late burst never adds latency. Bursts that keep coming
//! within [`BURSTS_MS`] keep their late packets instead and raise the active cushion target
//! (`lead`), holding it across [`CUSHION_HOLD_MS`] of clean arrivals before stepping down one
//! packet every [`CUSHION_STEP_MS`] so periodic jitter never falls into a starve/trim sawtooth.
//! Silence is played only before the first packet and after an outage longer than concealment
//! covers. PCM has no concealment: what it lacks is filled with silence on the same terms. A
//! device clock slower than the host's builds up a surplus above the active cushion; it is
//! trimmed a packet at a time, faded, long before the queue's limit.

use super::pipeline::AudioDecoder;

/// Silence led with on an empty queue (the start, or after an outage), in ms, or the device's
/// own buffer when that is longer: enough that the next packet's jitter does not starve the
/// device again. Concealment keeps this cushion from then on.
const LEAD_MS: usize = 10;
/// Clean delivery (zero starves/concealments and no bursts), in ms of packets, after which the
/// active target lead steps down from `base_lead` to one packet (or the device period).
const CLEAN_REDUCE_MS: usize = 4000;
/// Concealment duration played at full gain before fading out, in ms: keeps single-packet loss
/// seamless while preventing multi-packet Opus pitch-repetition warble.
const PLC_FULL_MS: usize = 10;
/// The longest outage concealed, in ms. Concealment fades linearly from full gain at
/// [`PLC_FULL_MS`] to silence here; past it the device plays silence and the next packet starts
/// again with the lead.
const CONCEAL_MS: usize = 40;
/// Most audio queued before packets are dropped, in ms (plus one packet): enough to ride out
/// scheduling jitter, short enough to stay in sync.
const QUEUE_MS: usize = 40;
/// A queue more than a packet above the active lead for this long, in ms of packets, is surplus
/// a slow device clock built up (35 ppm measured: about 2 ms a minute), and one packet goes.
/// Steady state never stays there: any packet within a packet of the lead starts the count again.
const TRIM_AFTER_MS: usize = 2000;
/// The fade from a trimmed packet into the next, in ms.
const FADE_MS: usize = 5;
/// A starved device this soon after the last time, in ms of packets, is in a run of late bursts:
/// the packets concealment stood in for are kept, not skipped, so the queue and cushion target
/// grow by them.
const BURSTS_MS: usize = 5000;
/// Clean delivery, in ms of packets, across which a burst-grown cushion target (`lead > base_lead`)
/// is held before stepping down by one packet.
const CUSHION_HOLD_MS: usize = 5000;
/// Clean delivery between subsequent one-packet step-downs of a burst-grown cushion target, in ms.
const CUSHION_STEP_MS: usize = 2000;

/// What one packet did.
#[derive(Debug, PartialEq, Eq)]
pub enum Fed {
    /// `pcm()` holds `lead` samples per channel of silence, then the packet. `underrun` says the
    /// device ran dry before it.
    Play { lead: usize, underrun: bool },
    /// Dropped to stay in sync: the queue was full, or concealment already played its time.
    Dropped,
    /// Dropped as clock drift surplus; the next packet fades in from it.
    Trimmed,
    /// The decoder refused it.
    Failed,
}

pub struct Playout {
    decoder: AudioDecoder,
    pcm: Vec<f32>,
    /// Samples (per channel) `pcm` holds.
    len: usize,
    /// Audio sample rate in Hz (48000 for Opus / standard PCM, up to 192000 for Hi-Res PCM).
    sample_rate: usize,
    /// Per-channel capacity of `pcm` (120 ms at `sample_rate`).
    buf_frames: usize,
    /// Samples per channel in one packet.
    frame: usize,
    max_queued: usize,
    /// Baseline samples per channel of silence led with on startup and post-outage recovery.
    base_lead: usize,
    /// Minimum samples per channel of target lead on sustained clean delivery.
    min_lead: usize,
    /// Upper bound on burst-grown target lead so `lead + frame` always stays below `max_queued`.
    max_lead: usize,
    /// Active target lead (samples per channel) for empty-queue silence and drift trimming.
    lead: usize,
    /// Consecutive samples per channel of clean packet delivery without starves or bursts.
    clean_samples: usize,
    /// Packets whose time concealment played; they are skipped when they arrive.
    owed: usize,
    /// Samples concealed since a packet last played.
    run: usize,
    /// A packet played, so there is something to conceal from.
    primed: bool,
    /// The device ran dry with nothing concealed for it.
    dry: bool,
    /// The device asks for what it lacks (`starve`); without that, an empty queue means it ran
    /// dry.
    asks: bool,
    concealed: u64,
    /// Samples per channel of packets seen above the trim line in a row.
    above: usize,
    /// Samples per channel of packets seen since the device last started to starve on a late
    /// burst.
    since_starved: usize,
    /// The device starved twice within `BURSTS_MS`: late packets are kept.
    bursts: bool,
    /// A run of bursts started since the last `take_bursts_started`, for the log.
    bursts_started: bool,
    /// The start of the packet trimmed last (interleaved), which the next one fades in from: it
    /// continues what already played.
    trim_head: Vec<f32>,
    /// "Mute in background" while the window is not focused: what is put out is silence, while
    /// decoding, timing and concealment go on, so the sound comes back in step.
    muted: bool,
    /// Audio is currently routed to an external sink (such as DualSense USB headphones) instead of
    /// the main SDL/WASAPI output: suppress `starve()` and empty-queue silence lead while
    /// preserving `self.run` so consecutive lost packets still fade smoothly to silence via PLC.
    external_routed: bool,
}

fn ms_to_frames(sample_rate: usize, ms: usize) -> usize {
    (sample_rate.saturating_mul(ms)).div_ceil(1000).max(1)
}

/// Baseline lead, low-jitter minimum lead, maximum burst-grown lead, and maximum queued samples
/// per channel for `frame` and a device period of `device_frames` samples per channel (0 when
/// unknown).
fn cushion(
    sample_rate: usize,
    buf_frames: usize,
    frame: usize,
    device_frames: usize,
) -> (usize, usize, usize, usize) {
    let base_lead = ms_to_frames(sample_rate, LEAD_MS)
        .max(device_frames)
        .min(buf_frames - frame);
    let min_lead = frame.max(device_frames).min(base_lead);
    // Above the trim line (`drift`) by the device's own take at least: a queue that sits just
    // over the line peaks a device period higher between its requests.
    let max_queued = ms_to_frames(sample_rate, QUEUE_MS).max(2 * base_lead + frame) + frame;
    let max_lead = max_queued
        .saturating_sub(base_lead + 2 * frame)
        .max(base_lead)
        .min(buf_frames - frame);
    (base_lead, min_lead, max_lead, max_queued)
}

impl Playout {
    /// `device_frames` is how much the device takes at once (0 when unknown), at 48 kHz.
    #[cfg(test)]
    pub fn new(decoder: AudioDecoder, packet_ms: u32, device_frames: usize) -> Self {
        Self::with_sample_rate(
            decoder,
            48_000,
            48 * packet_ms.max(1) as usize,
            device_frames,
        )
    }

    /// Like [`Self::new`], parameterized by `sample_rate` in Hz and exact `frame_samples` per
    /// wire packet (e.g. `setup.samples_per_frame` for Hi-Res PCM).
    pub fn with_sample_rate(
        decoder: AudioDecoder,
        sample_rate: u32,
        frame_samples: usize,
        device_frames: usize,
    ) -> Self {
        let sample_rate = (sample_rate as usize).max(1000);
        let buf_frames = ms_to_frames(sample_rate, 120);
        let frame = frame_samples.clamp(1, buf_frames.saturating_sub(1).max(1));
        let (base_lead, min_lead, max_lead, max_queued) =
            cushion(sample_rate, buf_frames, frame, device_frames);
        Self {
            pcm: vec![0.0; buf_frames * decoder.channels()],
            decoder,
            len: 0,
            sample_rate,
            buf_frames,
            frame,
            max_queued,
            base_lead,
            min_lead,
            max_lead,
            lead: base_lead,
            clean_samples: 0,
            owed: 0,
            run: 0,
            primed: false,
            dry: false,
            asks: true,
            concealed: 0,
            above: 0,
            since_starved: usize::MAX,
            bursts: false,
            bursts_started: false,
            trim_head: Vec::new(),
            muted: false,
            external_routed: false,
        }
    }

    pub fn channels(&self) -> usize {
        self.decoder.channels()
    }

    /// Recomputes lead and maximum queue depth after the output reopens with a new period size.
    pub fn set_device_frames(&mut self, device_frames: usize) {
        let (base_lead, min_lead, max_lead, max_queued) =
            cushion(self.sample_rate, self.buf_frames, self.frame, device_frames);
        self.base_lead = base_lead;
        self.min_lead = min_lead;
        self.max_lead = max_lead;
        self.max_queued = max_queued;
        self.lead = if self.lead > base_lead {
            self.lead.min(max_lead)
        } else if self.clean_samples >= ms_to_frames(self.sample_rate, CLEAN_REDUCE_MS) {
            min_lead
        } else {
            base_lead
        };
    }

    /// Advances the decoder through a dropped real packet so stateful codecs (Opus) stay in sync
    /// with the encoder and do not warble when playback resumes.
    fn decode_discard(&mut self, packet: &[u8]) {
        let channels = self.decoder.channels();
        let _ = self
            .decoder
            .decode(Some(packet), &mut self.pcm[..self.buf_frames * channels]);
    }

    /// Silences what is put out from the next call on, or stops silencing it.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    /// Marks audio as routed to an external sink (e.g. DualSense USB headphones) instead of the
    /// main SDL/WASAPI output. Clears main-sink buffering/trim state on entry while preserving
    /// `self.run` so sustained packet loss still fades Opus PLC smoothly to silence.
    pub fn set_external_routed(&mut self, routed: bool) {
        if self.external_routed == routed {
            return;
        }
        self.external_routed = routed;
        if routed {
            self.dry = false;
            self.owed = 0;
            self.above = 0;
            self.since_starved = usize::MAX;
            self.bursts = false;
            self.trim_head.clear();
        }
    }

    /// Whether audio is currently routed to an external sink.
    pub fn is_external_routed(&self) -> bool {
        self.external_routed
    }

    /// Active target cushion lead in samples per channel.
    pub fn target_lead(&self) -> usize {
        self.lead
    }

    /// What the last call put out, interleaved.
    pub fn pcm(&self) -> &[f32] {
        &self.pcm[..self.len * self.decoder.channels()]
    }

    /// One packet from the stream, or `None` for a lost one, with `queued` samples per channel
    /// waiting in the device.
    pub fn packet(&mut self, packet: Option<&[u8]>, queued: usize) -> Fed {
        self.len = 0;
        if !self.external_routed && queued > self.max_queued {
            if let Some(bytes) = packet {
                self.decode_discard(bytes);
            }
            return Fed::Dropped;
        }
        self.since_starved = self.since_starved.saturating_add(self.frame);
        if self.owed > 0 && packet.is_none() {
            // The device starved on a loss the receiver waited for, not a late burst: concealed
            // as ever, and not counted towards a run of bursts.
            self.bursts = false;
            self.since_starved = usize::MAX;
        }
        if self.owed > 0 {
            self.owed -= 1;
            self.clean_samples = 0;
            if !self.bursts {
                if let Some(bytes) = packet {
                    self.decode_discard(bytes);
                }
                return Fed::Dropped;
            }
        }
        if self.owed == 0
            && self.bursts
            && self.since_starved >= ms_to_frames(self.sample_rate, BURSTS_MS)
        {
            self.bursts = false;
        }
        let underrun_now = !self.external_routed && !self.asks && self.primed && queued == 0;
        self.dry |= underrun_now;
        if packet.is_none() || underrun_now || self.bursts {
            self.clean_samples = 0;
            self.lead = self.lead.max(self.base_lead);
        }
        let lead = if !self.external_routed && queued == 0 && (!self.primed || self.dry) {
            self.lead
        } else {
            0
        };
        let channels = self.decoder.channels();
        // A lost packet is concealed for exactly its own length: given the whole buffer, Opus
        // would conceal 120 ms.
        let frame = if packet.is_some() {
            self.buf_frames - lead
        } else {
            self.frame
        };
        let out = &mut self.pcm[lead * channels..(lead + frame) * channels];
        let samples = self.decoder.decode(packet, out);
        if samples <= 0 {
            return Fed::Failed;
        }
        let samples = samples as usize;
        if packet.is_none() {
            let run_before = self.run;
            fade_plc(
                &mut self.pcm[lead * channels..(lead + samples) * channels],
                channels,
                run_before,
                self.sample_rate,
            );
        }
        if packet.is_some() && !self.dry && !self.bursts {
            if self.lead > self.base_lead && queued < self.base_lead {
                // Jitter dipped into the grown cushion without starving: keep holding it.
                self.clean_samples = 0;
            } else {
                self.clean_samples = self.clean_samples.saturating_add(samples);
                if self.lead > self.base_lead {
                    if self.clean_samples >= ms_to_frames(self.sample_rate, CUSHION_HOLD_MS) {
                        self.lead = self.lead.saturating_sub(self.frame).max(self.base_lead);
                        self.clean_samples = if self.lead > self.base_lead {
                            ms_to_frames(self.sample_rate, CUSHION_HOLD_MS - CUSHION_STEP_MS)
                        } else {
                            0
                        };
                    }
                } else if self.clean_samples >= ms_to_frames(self.sample_rate, CLEAN_REDUCE_MS) {
                    self.lead = self.min_lead;
                }
            }
        }
        // Decoded all the same: the decoder goes on from it without a gap.
        if !self.external_routed && packet.is_some() && self.drift(queued) {
            self.run = 0;
            let head = samples.min(ms_to_frames(self.sample_rate, FADE_MS)) * channels;
            self.trim_head.clear();
            self.trim_head.extend_from_slice(&self.pcm[..head]);
            return Fed::Trimmed;
        }
        if lead == 0 && !self.trim_head.is_empty() {
            crossfade(
                &self.trim_head,
                &mut self.pcm[..samples * channels],
                channels,
            );
        }
        self.trim_head.clear();
        self.pcm[..lead * channels].fill(0.0);
        self.len = lead + samples;
        if self.muted {
            self.pcm[..self.len * channels].fill(0.0);
        }
        if packet.is_some() {
            self.run = 0;
            self.primed = true;
        } else {
            self.run = self.run.saturating_add(samples);
            self.concealed += 1;
        }
        let underrun = std::mem::take(&mut self.dry) && lead > 0;
        Fed::Play { lead, underrun }
    }

    /// Whether this packet is clock drift surplus: the queue stayed more than a packet above the
    /// lead for `TRIM_AFTER_MS` of packets.
    fn drift(&mut self, queued: usize) -> bool {
        if queued <= self.lead + self.frame {
            self.above = 0;
            return false;
        }
        self.above += self.frame;
        if self.above < ms_to_frames(self.sample_rate, TRIM_AFTER_MS) {
            return false;
        }
        self.above = 0;
        true
    }

    /// The device needs `needed` samples per channel beyond what is queued. Returns the
    /// concealment for them, in whole packets, or nothing before the first packet and past the
    /// longest outage concealed.
    pub fn starve(&mut self, needed: usize) -> &[f32] {
        if self.external_routed {
            return &[];
        }
        self.len = 0;
        if needed == 0 || !self.primed {
            return &[];
        }
        self.clean_samples = 0;
        self.lead = self.lead.max(self.base_lead);
        let room = ms_to_frames(self.sample_rate, CONCEAL_MS).saturating_sub(self.run) / self.frame;
        let frames = needed.div_ceil(self.frame).min(room);
        if frames == 0 {
            // Past what concealment rides out: what arrives next is new, not late.
            self.owed = 0;
            self.dry = true;
            return &[];
        }
        if self.run == 0 {
            // A packet played since the last time: this is a new late burst.
            let bursts = self.since_starved < ms_to_frames(self.sample_rate, BURSTS_MS);
            self.bursts_started |= bursts && !self.bursts;
            self.bursts = bursts;
            self.since_starved = 0;
        }
        let channels = self.decoder.channels();
        let samples = self
            .decoder
            .decode(None, &mut self.pcm[..frames * self.frame * channels]);
        if samples <= 0 {
            self.dry = true;
            return &[];
        }
        let samples = samples as usize;
        let run_before = self.run;
        fade_plc(
            &mut self.pcm[..samples * channels],
            channels,
            run_before,
            self.sample_rate,
        );
        self.len = samples;
        self.run += samples;
        let packets = samples / self.frame;
        if self.bursts {
            self.lead = self
                .lead
                .saturating_add(packets * self.frame)
                .min(self.max_lead);
            self.above = 0;
        }
        self.owed += packets;
        self.concealed += packets as u64;
        if self.muted {
            self.pcm[..samples * channels].fill(0.0);
        }
        self.pcm()
    }

    /// Playback moved elsewhere (or stopped): nothing is concealed until a packet plays again.
    pub fn stop(&mut self) {
        self.primed = false;
        self.dry = false;
        self.owed = 0;
        self.run = 0;
        self.above = 0;
        self.since_starved = usize::MAX;
        self.bursts = false;
        self.lead = self.base_lead;
        self.clean_samples = 0;
        self.trim_head.clear();
        self.external_routed = false;
    }

    /// The device never calls `starve`: only lost packets are concealed.
    pub fn without_requests(&mut self) {
        self.asks = false;
    }

    /// Whether a run of late bursts started since the last call.
    pub fn take_bursts_started(&mut self) -> bool {
        std::mem::take(&mut self.bursts_started)
    }

    /// Packets concealed since the last call.
    pub fn take_concealed(&mut self) -> u64 {
        std::mem::take(&mut self.concealed)
    }
}

/// Fades Opus packet-loss concealment linearly from full gain at [`PLC_FULL_MS`] down to
/// silence at [`CONCEAL_MS`] so sustained outages never warble.
fn fade_plc(pcm: &mut [f32], channels: usize, run_before: usize, sample_rate: usize) {
    let full = ms_to_frames(sample_rate, PLC_FULL_MS);
    let end = ms_to_frames(sample_rate, CONCEAL_MS);
    let span = end.saturating_sub(full).max(1) as f32;
    let frames = pcm.len() / channels;
    for frame in 0..frames {
        let pos = run_before.saturating_add(frame);
        if pos < full {
            continue;
        }
        let gain = if pos >= end {
            0.0
        } else {
            1.0 - (pos - full) as f32 / span
        };
        let base = frame * channels;
        for sample in &mut pcm[base..base + channels] {
            *sample *= gain;
        }
    }
}

/// Fades `pcm` in from `head` over the frames both have, as Android's trim and stall fade-in do.
fn crossfade(head: &[f32], pcm: &mut [f32], channels: usize) {
    let frames = head.len().min(pcm.len()) / channels;
    if frames == 0 {
        return;
    }
    let inv_frames = 1.0 / frames as f32;
    let total = frames * channels;
    for (frame_idx, (dst_frame, src_frame)) in pcm[..total]
        .chunks_exact_mut(channels)
        .zip(head[..total].chunks_exact(channels))
        .enumerate()
    {
        let step = frame_idx as f32 * inv_frames;
        let inv_step = 1.0 - step;
        for (sample, &from) in dst_frame.iter_mut().zip(src_frame) {
            *sample = *sample * step + from * inv_step;
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod external_route_tests {
    use super::*;
    use std::ffi::c_void;

    unsafe extern "C" {
        fn opus_encoder_create(
            rate: i32,
            channels: i32,
            application: i32,
            error: *mut i32,
        ) -> *mut c_void;
        fn opus_encoder_destroy(encoder: *mut c_void);
        fn opus_encode_float(
            encoder: *mut c_void,
            pcm: *const f32,
            samples: i32,
            data: *mut u8,
            length: i32,
        ) -> i32;
    }

    fn opus_tone_packets(count: usize) -> Vec<Vec<u8>> {
        let mut error = 0;
        let encoder = unsafe { opus_encoder_create(48_000, 2, 2051, &mut error) };
        assert!(!encoder.is_null(), "Opus encoder failed ({error})");
        let packets = (0..count)
            .map(|n| {
                let pcm: Vec<f32> = (0..240)
                    .flat_map(|i| {
                        let t = (n * 240 + i) as f32 / 48_000.0;
                        let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.5;
                        [v, v]
                    })
                    .collect();
                let mut packet = vec![0u8; 1275];
                let length = unsafe {
                    opus_encode_float(encoder, pcm.as_ptr(), 240, packet.as_mut_ptr(), 1275)
                };
                assert!(length > 0);
                packet.truncate(length as usize);
                packet
            })
            .collect();
        unsafe { opus_encoder_destroy(encoder) };
        packets
    }

    #[test]
    fn external_routed_suppresses_starve_and_fades_sustained_opus_plc_to_silence() {
        let source = opus_tone_packets(24);
        let mut playout = Playout::new(
            AudioDecoder::Opus(
                crate::media::OpusDecoder::new(2, 1, 1, &[0, 1]).expect("Opus decoder"),
            ),
            5,
            480,
        );
        // Also cover the `without_requests()` path so `queued == 0` never triggers false underruns.
        playout.without_requests();

        // Transition into external routing after priming.
        assert!(matches!(
            playout.packet(Some(&source[0]), 0),
            Fed::Play { lead: 480, .. }
        ));
        playout.set_external_routed(true);
        assert!(playout.is_external_routed());

        for pkt in &source[1..6] {
            assert_eq!(
                playout.packet(Some(pkt), 0),
                Fed::Play {
                    lead: 0,
                    underrun: false,
                },
                "externally routed packets must omit speaker lead and never report underrun"
            );
            assert_eq!(playout.pcm().len(), 240 * 2);
            assert!(
                playout.starve(480).is_empty(),
                "SDL/WASAPI starve callbacks must be suppressed while externally routed"
            );
        }
        assert_eq!(playout.take_concealed(), 0);

        let rms = |s: &[f32]| -> f32 {
            (s.iter().map(|v| v * v).sum::<f32>() / s.len().max(1) as f32).sqrt()
        };

        // Sustained packet loss (10 x 5 ms = 50 ms > CONCEAL_MS = 40 ms): `self.run` must
        // accumulate across lost packets so `fade_plc` fades smoothly to exact silence.
        let mut lost_rms = Vec::new();
        for _ in 0..10 {
            assert_eq!(
                playout.packet(None, 0),
                Fed::Play {
                    lead: 0,
                    underrun: false,
                }
            );
            assert_eq!(playout.pcm().len(), 240 * 2);
            lost_rms.push(rms(playout.pcm()));
            assert!(playout.starve(480).is_empty());
        }
        assert!(
            lost_rms[0] > 0.1,
            "first lost packet keeps full-gain Opus PLC ({})",
            lost_rms[0]
        );
        assert!(
            lost_rms[7] < lost_rms[0] * 0.25,
            "PLC must fade down across CONCEAL_MS (first={}, block7={})",
            lost_rms[0],
            lost_rms[7]
        );
        assert_eq!(
            lost_rms[8], 0.0,
            "PLC past CONCEAL_MS must be exact silence"
        );
        assert_eq!(lost_rms[9], 0.0, "sustained PLC must stay silent");
        assert_eq!(playout.take_concealed(), 10);

        // Next real packets reset `run` immediately and converge CELT energy prediction back to
        // full tone without prepending speaker lead.
        for pkt in &source[6..23] {
            assert_eq!(
                playout.packet(Some(pkt), 0),
                Fed::Play {
                    lead: 0,
                    underrun: false,
                }
            );
            assert_eq!(playout.run, 0);
        }
        let recovered_rms = rms(playout.pcm());
        assert!(
            recovered_rms > 0.1,
            "recovered tone must return to full amplitude ({recovered_rms})"
        );

        // Transition back to the main sink (`true -> false`): `stop()` resets speaker lead and
        // re-enables `starve()`.
        playout.set_external_routed(false);
        playout.stop();
        assert!(!playout.is_external_routed());
        assert_eq!(
            playout.packet(Some(&source[23]), 0),
            Fed::Play {
                lead: 480,
                underrun: false,
            }
        );
        assert!(!playout.starve(240).is_empty());
    }
}
