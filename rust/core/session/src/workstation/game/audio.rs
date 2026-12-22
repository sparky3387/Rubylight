//! Background game sound follows its one approved window. Only the worker
//! can provide an encoded packet. A failed route ends the feed, so there is
//! no opportunity to substitute a desktop mix or restart the RTP counter.

use super::{
    AccessUnit, Coordinator, CoordinatorError, GameWindow, ProviderError, WindowSource,
    WorkstationProvider, unavailable,
};
use butterpollo_crypto::aead_media::MediaSuite;
use butterpollo_media_policy::{audio::OpusLayout, packet::AudioPacketizer};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(in crate::workstation) const MAX_BYTES: usize = 1276;
pub(in crate::workstation) const EXPIRY: Duration = Duration::from_millis(50);

/// The worker receives only these two negotiated stereo Opus settings.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Format {
    packet_ms: u8,
    high_quality: bool,
}

/// One Opus frame from the pinned process. Keep its capture age through
/// worker IPC. No plaintext accessor outside the workstation.
pub struct Packet {
    pub(in crate::workstation) format: Format,
    pub(in crate::workstation) captured: Instant,
    pub(in crate::workstation) bytes: Zeroizing<Vec<u8>>,
}

impl Format {
    pub fn new(packet_ms: u8, high_quality: bool) -> Result<Self, ProviderError> {
        if !matches!(packet_ms, 5 | 10 | 20) {
            return Err(ProviderError::Unavailable);
        }
        Ok(Self {
            packet_ms,
            high_quality,
        })
    }

    pub fn packet_ms(self) -> u8 {
        self.packet_ms
    }

    pub fn high_quality(self) -> bool {
        self.high_quality
    }

    pub fn frames(self) -> usize {
        usize::from(self.packet_ms) * 48
    }

    pub fn layout(self) -> Result<OpusLayout, ProviderError> {
        let mut layout = OpusLayout::select(2, self.high_quality, None)
            .map_err(|_| ProviderError::Unavailable)?;
        // At 512 kbit/s a 20 ms CBR packet would need Opus padding and a
        // different frame-count code. Stay within one unpadded frame.
        layout.bitrate = layout
            .bitrate
            .min(MAX_BYTES as i32 * 8000 / i32::from(self.packet_ms));
        Ok(layout)
    }

    pub fn packet(self, captured: Instant, opus: Vec<u8>) -> Result<Packet, ProviderError> {
        let bytes = Zeroizing::new(opus);
        // RFC 6716 §3.1. Require one CELT frame of the negotiated duration.
        // Bandwidth and stereo coding may change with the source material.
        let toc = match self.packet_ms {
            5 => 0x88,
            10 => 0x90,
            20 => 0x98,
            _ => return Err(ProviderError::Unavailable),
        };
        if !(2..=MAX_BYTES).contains(&bytes.len())
            || bytes[0] & 0x9b != toc
            || Instant::now()
                .checked_duration_since(captured)
                .is_none_or(|age| age >= EXPIRY)
        {
            return Err(ProviderError::Unavailable);
        }
        Ok(Packet {
            format: self,
            captured,
            bytes,
        })
    }
}

pub(super) struct Sender {
    packetizer: AudioPacketizer,
    packets: Vec<Vec<u8>>,
}

impl<S: WindowSource<Encoded = AccessUnit>, P, A> GameWindow<S, P, A> {
    /// Poll the same authenticated worker as video. An idle source or a
    /// missing first picture emits nothing. No microphone or Work audio
    /// permission is implied. The caller must enqueue the whole batch.
    pub fn poll_audio<H: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<H>,
        send: impl FnOnce(&[Vec<u8>]) -> bool,
    ) -> Result<bool, CoordinatorError> {
        let result = self.audio_live(host, send);
        self.finish_poll(result)
    }

    fn audio_live<H: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<H>,
        send: impl FnOnce(&[Vec<u8>]) -> bool,
    ) -> Result<bool, CoordinatorError> {
        let session = &self.session;
        let n = &session.config;
        if session.stopping() || session.roams() != 0 {
            return Err(CoordinatorError::NotOwned);
        }
        if n.encryption & 4 == 0 || !n.audio_aead || n.audio_channels != 2 || n.audio_codec > 1 {
            return Err(unavailable());
        }
        let format =
            Format::new(n.audio_packet_ms, n.audio_quality).map_err(CoordinatorError::Provider)?;
        let Some(packet) = self.feed.game_audio(host, &self.receiver, format)? else {
            return Ok(false);
        };
        if packet.format != format {
            return Err(unavailable());
        }
        let sender = self.audio.get_or_insert_with(|| {
            let suite = if n.uses_chacha20() {
                MediaSuite::ChaCha20Poly1305
            } else {
                MediaSuite::Aes128Gcm
            };
            let mut packetizer = AudioPacketizer::with_aead(
                session.launch.key,
                session.launch.key_id,
                suite,
                u32::from(format.packet_ms()),
            );
            // The AEAD sealer has its own key schedule.
            packetizer.key.fill(0);
            Sender {
                packetizer,
                packets: Vec::new(),
            }
        });
        sender.packetizer.set_redundant(
            n.audio_redundancy && session.audio_redundancy_active.load(Ordering::Relaxed),
        );
        sender
            .packetizer
            .encode_into(&packet.bytes, &mut sender.packets)
            .map_err(|_| unavailable())?;
        self.feed.recheck_game_audio(host, &self.receiver)?;
        if session.stopping() || session.roams() != 0 || packet.captured.elapsed() >= EXPIRY {
            return Err(unavailable());
        }
        if !send(&sender.packets) {
            return Err(unavailable());
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_fresh_single_negotiated_opus_frame_can_cross_the_worker_pipe() {
        let format = Format::new(5, false).unwrap();
        let now = Instant::now();
        for bytes in [
            vec![],
            vec![0xec],
            vec![0xf4, 1],
            vec![0x84, 1],
            vec![0xed, 1, 2],
            vec![0xee, 1, 2],
            vec![0xef, 1, 2],
            vec![0xec; MAX_BYTES + 1],
        ] {
            assert!(format.packet(now, bytes).is_err());
        }
        for stamp in [now - EXPIRY, now + Duration::from_secs(5)] {
            assert!(format.packet(stamp, vec![0xec, 1]).is_err());
        }
        for toc in [0x88, 0x8c, 0xa8, 0xcc, 0xe8, 0xec] {
            assert!(format.packet(Instant::now(), vec![toc; MAX_BYTES]).is_ok());
        }
    }

    #[test]
    fn stereo_frames_match_the_request_across_all_opus_toc_values() {
        for ms in 0..=u8::MAX {
            if !matches!(ms, 5 | 10 | 20) {
                assert!(Format::new(ms, false).is_err());
                continue;
            }
            for quality in [false, true] {
                let format = Format::new(ms, quality).unwrap();
                let layout = format.layout().unwrap();
                assert_eq!((layout.channels, layout.streams, layout.coupled), (2, 1, 1));
                assert_eq!(format.frames(), usize::from(ms) * 48);
                assert_eq!(
                    layout.bitrate,
                    match (quality, ms) {
                        (false, _) => 96_000,
                        (true, 20) => 510_400,
                        _ => 512_000,
                    }
                );
                for toc in 0..=u8::MAX {
                    let config = toc >> 3;
                    let expected = config >= 16
                        && toc & 3 == 0
                        && [0, 5, 10, 20][usize::from(config % 4)] == ms;
                    assert_eq!(
                        format.packet(Instant::now(), vec![toc, 1]).is_ok(),
                        expected,
                        "duration {ms} toc {toc}"
                    );
                }
            }
        }
    }
}
