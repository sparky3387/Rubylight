//! Single diagnostic burst. No user-provided samples, frequency or gain.

use super::Stage;
use anyhow::{Result, ensure};
use windows::{
    Win32::Media::Audio::{WAVEFORMATEX, WAVEFORMATEXTENSIBLE},
    core::GUID,
};

const FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const PEAK: f32 = 0.006; // below -44 dBFS
const FORMAT: Stage = Stage("tone_format");

pub(super) struct Burst {
    rate: u32,
    stride: usize,
    bytes: Vec<u8>,
    submitted: usize,
}

impl Burst {
    /// SAFETY: format must be a live GetMixFormat allocation including cbSize bytes.
    pub(super) unsafe fn prepare(format: *const WAVEFORMATEX) -> Result<Self> {
        // SAFETY: the base header is present. Read the packed extension only
        // after checking the tag and advertised length.
        let f = unsafe { format.read_unaligned() };
        let subtype = match (f.wFormatTag, f.cbSize) {
            (1, 0) => PCM,
            (3, 0) => FLOAT,
            (0xfffe, 22) => {
                // SAFETY: the checked extension contains the valid-bits field and subtype.
                let ext = unsafe { format.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() };
                ensure!(
                    // SAFETY: this is the valid-bits field of the checked PCM/float extension.
                    unsafe { ext.Samples.wValidBitsPerSample } == f.wBitsPerSample,
                    FORMAT
                );
                ext.SubFormat
            }
            _ => return Err(FORMAT.into()),
        };
        let rate = f.nSamplesPerSec;
        let channels = f.nChannels;
        ensure!(
            (subtype == FLOAT && f.wBitsPerSample == 32)
                || (subtype == PCM && f.wBitsPerSample == 16),
            FORMAT
        );
        ensure!(
            matches!(channels, 1 | 2)
                && (16_000..=96_000).contains(&rate)
                && f.nBlockAlign == channels * (f.wBitsPerSample / 8)
                && f.nAvgBytesPerSec == rate * u32::from(f.nBlockAlign),
            FORMAT
        );
        let stride = usize::from(f.nBlockAlign);
        let count = rate * 3 / 10;
        let fade = rate / 100;
        let mut bytes = Vec::with_capacity(stride * count as usize);
        for i in 0..count {
            let gain = PEAK * i.min(count - 1 - i).min(fade) as f32 / fade as f32;
            let sample = gain * (i as f32 * std::f32::consts::TAU * 660.0 / rate as f32).sin();
            for _ in 0..channels {
                if subtype == FLOAT {
                    bytes.extend(sample.to_le_bytes());
                } else {
                    bytes.extend(((sample * i16::MAX as f32) as i16).to_le_bytes());
                }
            }
        }
        Ok(Self {
            rate,
            stride,
            bytes,
            submitted: 0,
        })
    }

    pub(super) fn check_buffer(&self, frames: u32) -> Result<()> {
        ensure!(frames > 0 && frames <= self.rate / 4, Stage("buffer_size"));
        Ok(())
    }

    pub(super) fn finished(&self) -> bool {
        self.submitted == self.bytes.len()
    }

    /// SAFETY: destination must be a fresh WASAPI buffer for exactly frames
    /// frames with this format. The caller has checked the buffer size.
    pub(super) unsafe fn fill(&mut self, destination: *mut u8, frames: u32) {
        let size = frames as usize * self.stride;
        let take = size.min(self.bytes.len() - self.submitted);
        // SAFETY: the owned sample vector and driver buffer cannot overlap.
        // Initialize every byte, including silence in the final partial block.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.bytes.as_ptr().add(self.submitted),
                destination,
                take,
            );
            std::ptr::write_bytes(destination.add(take), 0, size - take);
        }
        self.submitted += take;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mix() -> WAVEFORMATEXTENSIBLE {
        let mut mix = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: 0xfffe,
                nChannels: 2,
                nSamplesPerSec: 48000,
                nAvgBytesPerSec: 384000,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: 22,
            },
            SubFormat: FLOAT,
            ..Default::default()
        };
        mix.Samples.wValidBitsPerSample = 32;
        mix
    }

    #[test]
    fn bounded_burst_is_identical_across_buffers_and_cannot_loop() {
        let mix = mix();
        // SAFETY: full base and extension are live; cast from the full struct so provenance
        // covers the trailing `WAVEFORMATEXTENSIBLE` fields.
        let mut burst = unsafe { Burst::prepare((&raw const mix).cast::<WAVEFORMATEX>()) }.unwrap();
        assert_eq!(burst.bytes.len(), 14400 * 8);
        assert!(burst.check_buffer(12001).is_err());
        let mut out = vec![255; 8 * 511 * 31];
        for block in out.as_chunks_mut::<{ 8 * 511 }>().0 {
            // SAFETY: writable 511-frame stereo block.
            unsafe { burst.fill(block.as_mut_ptr(), 511) };
        }
        assert!(burst.finished());
        assert_eq!(out[..burst.bytes.len()], burst.bytes);
        assert!(out[burst.bytes.len()..].iter().all(|b| *b == 0));
        let samples: Vec<_> = out
            .as_chunks::<8>()
            .0
            .iter()
            .map(|p| {
                assert_eq!(p[..4], p[4..]);
                f32::from_le_bytes(p[..4].try_into().unwrap()).abs()
            })
            .collect();
        assert!(samples.iter().all(|x| *x <= PEAK));
        assert!(samples.iter().any(|x| *x > 0.0059));
        assert_eq!((samples[0], samples[14399]), (0.0, 0.0));
    }

    #[test]
    fn reject_ambiguous_format_before_playback() {
        let check = |m: WAVEFORMATEXTENSIBLE| {
            // SAFETY: all test headers reference a complete format; cast from the full struct
            // so provenance covers the trailing `WAVEFORMATEXTENSIBLE` fields.
            unsafe { Burst::prepare((&raw const m).cast::<WAVEFORMATEX>()) }
        };
        let edits: [fn(&mut WAVEFORMATEXTENSIBLE); 8] = [
            |m: &mut WAVEFORMATEXTENSIBLE| m.Format.cbSize = 21,
            |m| m.Format.nChannels = 6,
            |m| m.Format.nBlockAlign = 1,
            |m| m.Format.nAvgBytesPerSec = 1,
            |m| m.Format.nSamplesPerSec = 0,
            |m| m.Samples.wValidBitsPerSample = 16,
            |m| m.SubFormat = PCM,
            |m| m.SubFormat = GUID::zeroed(),
        ];
        for edit in edits {
            let mut m = mix();
            edit(&mut m);
            assert!(check(m).is_err());
        }
        let mut m = mix();
        m.Format = WAVEFORMATEX {
            wFormatTag: 1,
            nChannels: 1,
            nSamplesPerSec: 44100,
            nAvgBytesPerSec: 88200,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let pcm = check(m).unwrap();
        assert_eq!(pcm.bytes.len(), 13230 * 2);
        assert!(
            pcm.bytes
                .as_chunks::<2>()
                .0
                .iter()
                .all(|s| i16::from_le_bytes(*s).unsigned_abs() <= 197)
        );
    }
}
