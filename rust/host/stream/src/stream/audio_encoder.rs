//! The audio thread's encoder: Opus for every stock client, or the PCM, AC3 or E-AC3
//! passthrough a client picked in its ANNOUNCE (`x-rl-audio.codec`).

use super::audio_sink::{AudioSendLoss, AudioSink};
use anyhow::{Context, Result, bail};
use butterpollo_media_policy::{
    audio_passthrough::{self, Codec},
    rtsp::Negotiated,
};
use butterpollo_win_graphics::ffmpeg::Ac3Encoder;
use butterpollo_win_io::audio::Opus;
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

/// The wait before a failed FFmpeg probe runs again, doubled after each failure up to
/// [`PROBE_RETRY_MAX`].
const PROBE_RETRY: Duration = Duration::from_secs(10);
const PROBE_RETRY_MAX: Duration = Duration::from_secs(600);

static PROBES: LazyLock<Probes> = LazyLock::new(Probes::default);

enum Probe {
    Ready,
    Failed {
        error: String,
        retry_at: Instant,
        backoff: Duration,
    },
}

/// Whether FFmpeg's AC3 or E-AC3 encoder opens for a channel count, so DESCRIBE and ANNOUNCE
/// don't load FFmpeg each time: a success is kept, a failure until its retry is due, which
/// waits twice as long after each failure (FFmpeg's libraries may be put back while the host
/// runs).
#[derive(Default)]
struct Probes {
    entries: Mutex<HashMap<(PathBuf, &'static str, u8), Probe>>,
}

impl Probes {
    /// The cached result for `codec` and `channels`, or `probe`'s, run with whether it is a
    /// retry. Concurrent callers wait for one probe.
    fn get(
        &self,
        directory: &Path,
        codec: Codec,
        channels: u8,
        now: Instant,
        probe: impl FnOnce(bool) -> Result<()>,
    ) -> Result<()> {
        let key = (directory.to_owned(), codec.name(), channels);
        let mut entries = self.entries.lock().unwrap();
        let backoff = match entries.get(&key) {
            Some(Probe::Ready) => return Ok(()),
            Some(Probe::Failed {
                error, retry_at, ..
            }) if now < *retry_at => bail!("{error}"),
            Some(Probe::Failed { backoff, .. }) => (*backoff * 2).min(PROBE_RETRY_MAX),
            None => PROBE_RETRY,
        };
        let result = probe(backoff > PROBE_RETRY);
        entries.insert(
            key,
            match &result {
                Ok(()) => Probe::Ready,
                Err(error) => Probe::Failed {
                    error: format!("{error:#}"),
                    retry_at: now + backoff,
                    backoff,
                },
            },
        );
        result
    }

    /// The kept result for `codec` and `channels` without probing: `None` while none is kept
    /// or a failure's retry is due.
    fn peek(&self, directory: &Path, codec: Codec, channels: u8, now: Instant) -> Option<bool> {
        let key = (directory.to_owned(), codec.name(), channels);
        match self.entries.lock().unwrap().get(&key) {
            Some(Probe::Ready) => Some(true),
            Some(Probe::Failed { retry_at, .. }) if now < *retry_at => Some(false),
            _ => None,
        }
    }
}

/// The `audio_ext` AC3 and E-AC3 bits that can carry `channels` and whose FFmpeg encoder opens
/// for them ([`dolby_ready`]; blocking): what DESCRIBE offers and ANNOUNCE accepts for a
/// launch, so a 7.1 launch isn't offered the E-AC3 FFmpeg can't encode.
pub(crate) fn dolby_codecs(directory: &Path, channels: u8) -> u8 {
    dolby_bits(channels, |codec| {
        Some(dolby_ready(directory, codec, channels).is_ok())
    })
    .unwrap_or_default()
}

/// [`dolby_codecs`] from the kept probes, without loading FFmpeg: `None` while a probe is due.
pub(crate) fn dolby_codecs_probed(directory: &Path, channels: u8) -> Option<u8> {
    dolby_bits(channels, |codec| {
        PROBES.peek(directory, codec, channels, Instant::now())
    })
}

/// Maximum channel count supported by FFmpeg's built-in AC3 and E-AC3 encoders (5.1).
/// Probing FFmpeg for 7.1 E-AC3 always fails with `Invalid argument (-22)` (#299).
const FFMPEG_DOLBY_MAX_CHANNELS: u8 = 6;

/// The AC3 and E-AC3 bits that fit `channels` and `opens`, or `None` when `opens` doesn't know.
fn dolby_bits(channels: u8, mut opens: impl FnMut(Codec) -> Option<bool>) -> Option<u8> {
    use rubylight_protocol::audio_ext::{CODEC_AC3, CODEC_EAC3, channels_fit};
    if channels > FFMPEG_DOLBY_MAX_CHANNELS {
        return Some(0);
    }
    let mut bits = 0;
    for (bit, codec) in [(CODEC_AC3, Codec::Ac3), (CODEC_EAC3, Codec::Eac3)] {
        if channels_fit(bit, channels) && opens(codec)? {
            bits |= bit;
        }
    }
    Some(bits)
}

/// The folder FFmpeg's libraries load from: the host executable's.
pub(crate) fn ffmpeg_directory() -> Result<PathBuf> {
    let exe = std::env::current_exe()
        .context("the host's own path, where FFmpeg's libraries load from, is unknown")?;
    exe.parent().map(Path::to_owned).with_context(|| {
        format!(
            "{} has no folder for FFmpeg's libraries to load from",
            exe.display()
        )
    })
}

/// A launch's `surroundAudioInfo` (mask << 16 | count). Java clients build it as an `int`, so
/// 7.1.4's mask 0xF63F can arrive negative (`-163643380`): the signed form is read as the same
/// 32 bits. `None` for anything that isn't a 32-bit number.
pub(crate) fn surround_audio_info(value: &str) -> Option<u32> {
    let value = value.parse::<i64>().ok()?;
    (i64::from(i32::MIN)..=i64::from(u32::MAX))
        .contains(&value)
        .then_some(value as u32)
}

/// The channel count a launch's `surroundAudioInfo` asks for, read as `/launch` reads it: 2, 6,
/// 8 or 12 (7.1.4), and stereo for anything else.
pub(crate) fn launch_channels(options: &BTreeMap<String, String>) -> u8 {
    surround_channels(options.get("surroundAudioInfo").map(String::as_str))
}

/// [`launch_channels`] from the `surroundAudioInfo` value itself.
pub(crate) fn surround_channels(info: Option<&str>) -> u8 {
    let channels = info
        .and_then(surround_audio_info)
        .map_or(2, |info| info & 0xffff);
    match channels {
        2 | 6 | 8 | 12 => channels as u8,
        _ => 2,
    }
}

/// Opens FFmpeg's encoder for `codec` and `channels` once (blocking), and again after a failure
/// once its retry is due. A failure is logged, as a warning the first time.
fn dolby_ready(directory: &Path, codec: Codec, channels: u8) -> Result<()> {
    PROBES.get(directory, codec, channels, Instant::now(), |retry| {
        let result = dolby(directory, codec, channels).map(drop);
        if let Err(error) = &result {
            let error = format!("{error:#}");
            let codec = codec.name();
            if retry {
                tracing::debug!(%error, codec, channels, "FFmpeg's encoder still does not open");
            } else {
                tracing::warn!(%error, codec, channels, "FFmpeg's encoder does not open: the codec is not offered for these channels");
            }
        }
        result
    })
}

pub(super) enum AudioEncoder {
    Opus(Opus),
    Pcm {
        buf: Vec<u8>,
        format: Option<audio_passthrough::PcmFormat>,
    },
    Dolby {
        encoder: Box<Ac3Encoder>,
        /// True when negotiated via `x-ss-audio-codec-accept` (one whole syncframe per datagram).
        unchunked: bool,
        /// The next frame's [`rubylight_protocol::audio_ext::ChunkHeader`] index.
        frame: u16,
        /// Reusable encoded frame buffer.
        encoded: Vec<u8>,
        /// Reusable RTP chunk buffers.
        chunks: Vec<Vec<u8>>,
    },
}

impl AudioEncoder {
    /// The passthrough encoder for `codec` (chunked high quality); Opus is opened by `open_audio_encoder`.
    #[cfg(test)]
    pub(super) fn passthrough(
        directory: &Path,
        codec: Codec,
        channels: u8,
        pcm_format: Option<audio_passthrough::PcmFormat>,
    ) -> Result<Self> {
        Self::passthrough_with_quality(directory, codec, channels, true, false, pcm_format)
    }

    /// The passthrough encoder for `codec`, honoring client-selected Dolby `high_quality`,
    /// unchunked (`x-ss-audio`) vs chunked (`x-rl-audio`) framing, and Hi-Res PCM format.
    pub(super) fn passthrough_with_quality(
        directory: &Path,
        codec: Codec,
        channels: u8,
        high_quality: bool,
        unchunked: bool,
        pcm_format: Option<audio_passthrough::PcmFormat>,
    ) -> Result<Self> {
        Ok(match codec {
            Codec::Opus => bail!("Opus is not a passthrough codec"),
            Codec::Pcm => Self::Pcm {
                buf: Vec::new(),
                format: pcm_format,
            },
            Codec::Ac3 | Codec::Eac3 => Self::Dolby {
                encoder: Box::new(dolby_with_quality(
                    directory,
                    codec,
                    channels,
                    high_quality,
                    unchunked,
                )?),
                unchunked,
                frame: 0,
                encoded: Vec::new(),
                chunks: Vec::new(),
            },
        })
    }

    /// Encodes one packet's samples (one AC3 frame for AC3 and E-AC3) and sends it, returning
    /// how many RTP packets did not go out and why. An Opus packet is also copied to Stream
    /// DVR's tap while it runs (one relaxed load otherwise).
    pub(super) fn send(
        &mut self,
        output: &mut dyn AudioSink,
        samples: &[f32],
        captured: Instant,
        position: u64,
        dvr: &butterpollo_session::session::dvr_tap::DvrTap,
    ) -> Result<AudioSendLoss> {
        match self {
            Self::Opus(opus) => {
                let packet = opus.encode_frame(samples)?;
                dvr.audio(packet, captured, position, samples.len());
                output.send(packet, captured, position)
            }
            Self::Pcm { buf, format } => {
                match format {
                    Some(fmt) => audio_passthrough::pcm_into(samples, *fmt, buf),
                    None => audio_passthrough::pcm_s16le_into(samples, buf),
                }
                output.send(buf, captured, position)
            }
            Self::Dolby {
                encoder,
                unchunked,
                frame,
                encoded,
                chunks,
            } => {
                encoder.encode_into(samples, encoded)?;
                if *unchunked {
                    if !audio_passthrough::audio_packet_fits(encoded.len()) {
                        tracing::warn!(
                            bytes = encoded.len(),
                            limit = audio_passthrough::MAX_DOLBY_PACKET_SIZE,
                            "dropping oversized unchunked Dolby frame"
                        );
                        return Ok(AudioSendLoss::default());
                    }
                    output.send(encoded, captured, position)
                } else {
                    let count = audio_passthrough::chunks_into(encoded, *frame, chunks);
                    *frame = frame.wrapping_add(1);
                    output.send_frame(&chunks[..count], captured, position)
                }
            }
        }
    }
}

/// FFmpeg's AC3 or E-AC3 encoder at the protocol's high-quality bitrate for `channels`.
fn dolby(directory: &Path, codec: Codec, channels: u8) -> Result<Ac3Encoder> {
    dolby_with_quality(directory, codec, channels, true, false)
}

/// FFmpeg's AC3 or E-AC3 encoder at the negotiated quality bitrate for `channels`.
fn dolby_with_quality(
    directory: &Path,
    codec: Codec,
    channels: u8,
    high_quality: bool,
    unchunked: bool,
) -> Result<Ac3Encoder> {
    let Some(bitrate) = codec.bitrate_for_quality(channels, high_quality, unchunked) else {
        bail!("{} cannot carry {channels} audio channels", codec.name());
    };
    Ac3Encoder::new(directory, codec == Codec::Eac3, channels, bitrate)
}

/// Refuses an ANNOUNCE whose passthrough codec this host can't encode for its channels (FFmpeg
/// has no E-AC3 7.1) by opening the encoder the stream would use, once per codec and channel
/// count ([`dolby_ready`]; blocking), so the client hears why before it sets up its audio, and
/// no stream starts with other audio than it picked.
pub(crate) fn check_announce(directory: &Path, n: &Negotiated) -> Result<()> {
    check(directory, n.audio_codec, n.audio_channels)
}

fn check(directory: &Path, bits: u8, channels: u8) -> Result<()> {
    let codec = Codec::from_announce(bits, channels)?;
    match codec {
        Codec::Opus | Codec::Pcm => Ok(()),
        Codec::Ac3 | Codec::Eac3 if channels > FFMPEG_DOLBY_MAX_CHANNELS => bail!(
            "this host cannot encode {} for {channels} audio channels: FFmpeg's encoder supports at most {FFMPEG_DOLBY_MAX_CHANNELS} channels",
            codec.name()
        ),
        Codec::Ac3 | Codec::Eac3 => dolby_ready(directory, codec, channels).with_context(|| {
            format!(
                "this host cannot encode {} for {channels} audio channels",
                codec.name()
            )
        }),
    }
}

#[cfg(test)]
mod tests;
