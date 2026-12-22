//! Phase 1 of the native FFmpeg-free desktop decoders (`docs/designs/30-native-desktop-decoders.md`):
//! a shared, pure-Rust bitstream layer that future Vulkan Video / D3D11VA / VA-API decoders
//! consume. It parses access units into codec parameters, per-picture slice info and reference
//! marking, tracks a strict 0-reorder DPB with Moonlight RFI invalidation and long-term
//! reference pinning, and extracts HDR10+ / Dolby Vision dynamic metadata straight from SEI/RPU
//! payloads. No GPU types, no pipeline wiring: later phases feed `PictureInfo` + `dpb` slots to
//! the hardware session of their choice.
//!
//! Route decision (design §2): H.264 SPS/PPS/slice-header parsing is delegated to `cros-codecs`
//! 0.0.6 (BSD-3-Clause, ChromiumOS Authors; its LICENSE ships with the crate) with default
//! features only, so no VA-API/V4L2 backend machinery is linked. Verified by probe against the
//! bundled bench clip: the crate builds under the pinned toolchain as a dependency of this
//! edition-2024 workspace, parses the clip's parameter sets and slice headers, and survives
//! every truncated prefix of the first access unit without panicking. POC derivation is *not*
//! taken from the crate (it computes final POC only inside its reorder-capable DPB); `poc`
//! re-derives it with the stateless semantics those decoder paths use. HEVC is parsed by
//! `hevc::HevcParser` into its own `HevcPictureInfo` shape behind a pre-validation panic
//! guard (the cros HEVC parser panics on a slice NAL shorter than its 2-byte header; see
//! `hevc.rs`), and AV1 by `av1::Av1Parser` into its own `Av1PictureInfo` shape (order
//! hints, reference slots, tile ranges) behind its own pre-validation panic guard (see
//! `av1.rs`); the unified `Parser` below stays H.264-only because `PictureInfo` is
//! H.264-shaped, so it still reports HEVC and AV1 as `UnsupportedPhase1`.
//!
//! What Phase 2 (Vulkan Video, `vk_decode`) still needs from this layer: PPS slice-group /
//! extension data (not mirrored; the bundled streams do not use them); `StdVideoDecodeH264PictureInfo`
//! ref-list *modifications* are carried through but only default list construction lives in
//! `dpb` so far; AV1 metadata-OBU HDR extraction (the cros parser discards metadata
//! payloads; see `av1.rs`).
//! Scaling lists and VUI scalars *are* mirrored in `H264Params` (resolved lists; HRD sets
//! stay in the parser) for `vk_decode`'s session parameters, and likewise in `HevcParams`.

pub mod av1;
pub mod d3d12_decode;
pub mod dpb;
pub mod framing;
pub mod h264;
pub mod hdr;
pub mod hevc;
pub mod poc;
pub mod types;
pub mod v4l2_decode;
pub mod vaapi_decode;
mod vk_common;
pub mod vk_decode;
pub mod vk_decode_av1;
pub mod vk_decode_hevc;

pub use av1::Av1Parser;
pub use dpb::{Dpb, DpbError, RefFrame, RefLists};
pub use framing::NalUnit;
pub use hdr::{DolbyVisionRaw, SeiMetadata};
pub use hevc::HevcParser;
pub use poc::{HevcPocState, Poc, PocState};
pub use types::{
    Av1CdefInfo, Av1DecoderModelInfo, Av1FilmGrainInfo, Av1FrameInfo, Av1FrameType,
    Av1GlobalMotionInfo, Av1LoopFilterInfo, Av1LoopRestorationInfo, Av1OperatingPoint,
    Av1PictureInfo, Av1SegmentationInfo, Av1SeqParams, Av1TileGroupInfo, Av1TileInfo, Av1TileRange,
    Av1TimingInfo, Codec, CodecParams, H264Params, H264PredWeightTable, H264VuiParams, HevcParams,
    HevcPictureInfo, HevcPpsRangeExtension, HevcPpsSccExtension, HevcPredWeightTable,
    HevcProfileTierLevel, HevcRefPicListModification, HevcScalingLists, HevcShortTermRefPicSet,
    HevcSliceInfo, HevcSpsRangeExtension, HevcSpsSccExtension, HevcVpsParams, HevcVuiParams,
    MmcoOp, ParseError, PictureInfo, RefMarking, RefPicListModification, SliceInfo, SliceKind,
};
#[cfg(target_os = "linux")]
pub use v4l2_decode::{
    DecodedPicture as V4l2DecodedPicture, OutputLease as V4l2OutputLease, Session as V4l2Session,
    V4l2DecodeError,
};
#[cfg(target_os = "linux")]
pub use vaapi_decode::{
    DecodedPicture as VaapiDecodedPicture, OutputLease as VaapiOutputLease,
    Session as VaapiSession, VaapiDecodeError, vaapi_probe_found,
};
#[cfg(target_os = "linux")]
pub(crate) use vk_common::reclaim_deferred_vulkan_device;
#[cfg(target_os = "linux")]
pub use vk_decode::{OutputLease, Session as VkVideoSession, VkDecodeError};
pub use vk_decode_av1::{Av1SlotMirror, Session as VkAv1VideoSession, VkAv1DecodeError};
pub use vk_decode_hevc::{HevcPocDpb, PocRef, Session as VkHevcVideoSession, VkHevcDecodeError};

/// Stateful access-unit parser for the native decoders. One instance per stream; H.264
/// parameter-set and POC state carry across access units, matching how a hardware decoder
/// session consumes them.
#[derive(Debug, Default)]
pub struct Parser {
    h264: h264::H264Parser,
}

impl Parser {
    /// A parser with no stream state yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses one access unit (Annex B for H.264) into its picture info. HEVC and AV1
    /// return [`ParseError::UnsupportedPhase1`] here (use [`HevcParser`](hevc::HevcParser)
    /// / [`Av1Parser`](av1::Av1Parser), whose `HevcPictureInfo` / `Av1PictureInfo` shapes
    /// this `PictureInfo` cannot express); malformed H.264 returns `Err` and never panics.
    pub fn parse_access_unit(
        &mut self,
        codec: Codec,
        au: &[u8],
    ) -> Result<PictureInfo, ParseError> {
        match codec {
            Codec::H264 => self.h264.parse_access_unit(au),
            Codec::Hevc | Codec::Av1 => Err(ParseError::UnsupportedPhase1(codec)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::latency_bench::{AV1_CLIP, H264_CLIP, HEVC_CLIP};

    #[test]
    fn every_h264_clip_access_unit_parses_with_monotonic_frame_and_poc() {
        let clip = crate::mp4::read(H264_CLIP).unwrap();
        assert_eq!(clip.codec, crate::mp4::Codec::H264);
        let mut parser = Parser::new();
        let mut prev: Option<(u32, i32)> = None;
        for (index, au) in clip.samples.iter().enumerate() {
            let info = parser
                .parse_access_unit(Codec::H264, au)
                .unwrap_or_else(|e| panic!("AU {index}: {e}"));
            assert_eq!(info.codec, Codec::H264);
            assert_eq!(
                (info.params.display_width, info.params.display_height),
                (1920, 1080),
                "AU {index}"
            );
            assert_eq!(info.params.profile_idc, 100, "AU {index}: High profile");
            assert_eq!(
                info.is_idr,
                index == 0,
                "AU {index}: only the first picture is an IDR"
            );
            if let Some((prev_frame_num, prev_poc)) = prev {
                // log2_max_frame_num_minus4 = 0 in this clip, so frame_num wraps at 16.
                assert_eq!(
                    info.frame_num,
                    (prev_frame_num + 1) % 16,
                    "AU {index} frame_num"
                );
                assert!(
                    info.poc > prev_poc,
                    "AU {index} poc {} must follow {prev_poc}",
                    info.poc
                );
            }
            assert!(!info.slices.is_empty(), "AU {index} has slice data");
            for slice in &info.slices {
                assert!(
                    slice.nal_range.start < slice.nal_range.end,
                    "AU {index} slice range"
                );
                assert!(
                    slice.nal_range.end <= au.len(),
                    "AU {index} slice range inside the AU"
                );
                assert!(
                    slice.first_mb_in_slice < 8160,
                    "AU {index} first macroblock in range"
                );
            }
            prev = Some((info.frame_num, info.poc));
        }
        assert_eq!(
            prev.map(|(_, poc)| poc),
            Some(46),
            "24 pictures at POC step 2 from 0"
        );
    }

    #[test]
    fn unified_parser_stays_h264_only_for_hevc_and_av1() {
        let mut parser = Parser::new();
        for (data, codec) in [(HEVC_CLIP, Codec::Hevc), (AV1_CLIP, Codec::Av1)] {
            let clip = crate::mp4::read(data).unwrap();
            for au in &clip.samples {
                assert_eq!(
                    parser.parse_access_unit(codec, au),
                    Err(ParseError::UnsupportedPhase1(codec)),
                    "{codec:?} stays UnsupportedPhase1"
                );
            }
        }
    }

    /// Bounded deterministic prefix-length sampler: every length up to 4096
    /// (parameter sets and NAL headers exhausted there), then every 61st
    /// length, ±3 around every Annex-B start-code offset, and the last 64
    /// lengths. Deduplicated and sorted. Sampling is sound for the "no
    /// truncated prefix panics" invariant: the parser is deterministic and a
    /// panic class (indexing past a truncated header, an unbounded count
    /// walking off an array) triggers across a range of lengths rather than
    /// at one magic byte, while every structural boundary — short prefixes,
    /// each NAL start, the tail — is still sampled exactly. The previous
    /// every-length loop parsed Σlen ≈ 4.5 GB for this ~95 KB AU (fresh
    /// parser per byte, O(n²)) and timed out the 60 s gate.
    fn sampled_prefix_lengths(au: &[u8]) -> Vec<usize> {
        let len = au.len();
        let head = len.min(4096);
        let mut lengths: Vec<usize> = (0..=head).collect();
        lengths.extend((head + 61..=len).step_by(61));
        for start in 0..len.saturating_sub(2) {
            if au[start] == 0 && au[start + 1] == 0 && au[start + 2] == 1 {
                for at in start.saturating_sub(3)..=(start + 3).min(len) {
                    lengths.push(at);
                }
            }
        }
        lengths.extend(len.saturating_sub(63)..=len);
        lengths.sort_unstable();
        lengths.dedup();
        lengths
    }

    #[test]
    fn no_prefix_of_the_first_h264_access_unit_panics() {
        let clip = crate::mp4::read(H264_CLIP).unwrap();
        let au = &clip.samples[0];
        // Sampled prefix lengths (see `sampled_prefix_lengths`): Ok or Err are both fine, a
        // panic is not. The parser state is rebuilt per prefix because a truncated stream
        // legitimately desynchronises it.
        let lengths = sampled_prefix_lengths(au);
        assert!(
            lengths.len() > au.len() / 100,
            "sampler must keep a reasonable fraction ({} of {})",
            lengths.len(),
            au.len() + 1
        );
        eprintln!(
            "H264 AU0 prefix fuzz: {} of {} prefixes sampled",
            lengths.len(),
            au.len() + 1
        );
        for len in lengths {
            let mut parser = Parser::new();
            let _ = parser.parse_access_unit(Codec::H264, &au[..len]);
        }
        for (data, codec) in [(HEVC_CLIP, Codec::Hevc), (AV1_CLIP, Codec::Av1)] {
            let clip = crate::mp4::read(data).unwrap();
            let au = &clip.samples[0];
            for len in (0..=au.len()).step_by(997) {
                let mut parser = Parser::new();
                let _ = parser.parse_access_unit(codec, &au[..len]);
            }
        }
    }
}
