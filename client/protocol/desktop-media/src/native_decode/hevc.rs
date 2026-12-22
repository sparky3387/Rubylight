//! HEVC access-unit parsing for the native decoders. SPS/PPS/slice-header syntax is
//! delegated to `cros-codecs` 0.0.6's stateless parser with default features only (as in
//! `h264.rs`); this module maps its results onto `HevcPictureInfo` and derives the full POC
//! in `poc.rs` (the crate computes final POC only inside its reorder-oriented DPB).
//!
//! # Panic guard (the reason this module is not a thin wrapper)
//!
//! cros-codecs 0.0.6's H.265 parser indexes `data[hdr_len..]` with the 2-byte NAL header
//! length (`parser.rs` `parse_slice_header`, and the same shape in `parse_vps` /
//! `parse_sps` / `parse_pps`): a slice NAL payload shorter than its header panics there
//! (reproduced on crafted input in Phase 1). So before any cros call, [`HevcParser`]
//! pre-scans the access unit with `framing::AnnexB` and returns
//! [`ParseError::Malformed`] when *any* NAL payload is shorter than the 2-byte HEVC
//! header. It also rejects `max_sub_layers_minus1 > 6` in VPS/SPS NALs up front: the
//! parser's profile-tier-level sub-layer arrays hold 6 entries and its SPS/VPS
//! sub-layer ordering arrays 7, both indexed by that 3-bit field.
//!
//! `catch_unwind` around the cros calls would be the usual second line of defence, but
//! it is dead code here: the client workspace sets `panic = "abort"` in both
//! `[profile.dev]` and `[profile.release]` (`client/protocol/Cargo.toml`, mirrored by
//! the root workspace's release profile), so a panic in the parser aborts the process
//! instead of unwinding to a catch. The guard above plus the every-prefix fuzz test
//! (each of the 94,995 prefixes of the HEVC clip's first access unit must return, Ok or
//! Err) are the robustness evidence.
//!
//! Residual risk, stated plainly (audited against cros-codecs 0.0.6 `parser.rs`):
//! PPS tile counts are now pre-validated here — a partial PPS walk up to the tile
//! fields rejects `num_tile_columns_minus1 >= 19` / `num_tile_rows_minus1 >= 21`,
//! the points where cros indexes its `[19]`/`[21]` column-width/row-height arrays
//! (uniform and non-uniform spacing alike); PPS fields after the tile counts are
//! not walked. Palette predictor initializers `[128]` are safe by cros's own
//! bounds (SPS: `palette_max_size <= 64` plus a delta bounded by `128 - that`;
//! PPS: the count is bounded by their sum and indexed exclusively), `segment_address`
//! is bounds-checked by cros against the picture size, and the SPS long-term arrays
//! are `[32]` read under a 32 cap. The slice long-term class is guarded by a
//! count walk: cros's slice-header long-term arrays hold 16 entries (`[16]`)
//! while its reads allow `num_long_term_sps + num_long_term_pics` up to 32,
//! so a crafted slice header signalling more than 16 long-term pictures would
//! panic inside cros. Both counts are zero unless the SPS signals
//! `long_term_ref_pics_present_flag`, so when it does (and the picture is not
//! IDR, whose headers carry no long-term block) this module walks the slice
//! header prefix cros would parse — including a slice-signalled
//! `st_ref_pic_set` — and refuses the access unit only when the slice's own
//! total exceeds 16, or the count cannot be determined before cros would
//! index past its arrays (fail closed). Streams at or under 16 entries parse
//! and mirror their long-term entries normally. Arbitrary adversarial streams are outside
//! the proven envelope beyond these guards; the bundled clips and
//! Rubylight's own encodes are inside it.
//!
//! Malformed-stream abort risk: this parser runs only when a native rung that uses
//! it is enabled by the environment (`NIGHTJAR_NATIVE_DECODER=1`, opt-in; the
//! default FFmpeg path never reaches cros HEVC parsing). The workspace builds with
//! `panic = "abort"`, so any residual cros panic not covered by the guards above
//! would abort the client process instead of falling back to FFmpeg. That
//! abort-on-crafted-stream behaviour is the stated residual risk of enabling
//! the native HEVC rung; the known slice long-term `[16]` class is refused
//! before cros sees the slice (counts past 16 entries, or undeterminable
//! ones), so it can no longer abort the process.
//!
//! # What Vulkan needs that cros-codecs does not expose (Phase 2 gaps)
//!
//! Mirrored here: the full `ProfileTierLevel`, SPS/PPS scalars, scaling lists, SPS
//! short-term/long-term sets, slice-header fields (RPS indices, long-term entries,
//! collocated picture, QP deltas, deblocking, entry points, pred-weight table),
//! per-slice `segment_address` + header extent accounting, and the resolved
//! sub-layer `max_dec_pic_buffering_minus1` for the picture's temporal id.
//! Not exposed by cros (or deliberately not mirrored), so a `vk_decode` builder must
//! construct or refuse them:
//!
//! - Resolved reference picture lists (RefPicList0/1 entries as DPB slots/POCs):
//!   cros gives RPS deltas + used-by flags, list-modification entries, active counts
//!   and the collocated index; list construction is the DPB's job (as for H.264).
//! - The full POC MSB: derived in `poc.rs` from `slice_pic_order_cnt_lsb` with the
//!   simplified `PrevTid0Pic` handling documented there.
//! - `num_padding_bytes` and the exact slice-data feed offset: not exposed; the
//!   `header_bit_size` + emulation-prevention accounting in `HevcSliceInfo` is what
//!   Phase 2 recomputes the offset from (same as H.264 `SliceInfo`).
//! - HRD parameter sets (VPS/VUI): parsed by cros, only the present flags mirrored.
//! - Multilayer / 3D SPS/PPS extensions: cros rejects them with an error, which this
//!   module surfaces as `Malformed`.
//! - SCC palette predictor initializers (SPS and PPS): mirrored from cros
//!   (`[[u32; 128]; 3]` / `[[u8; 128]; 3]`) into the SCC extension structs, so
//!   session builders hand the signalled entries to the driver instead of
//!   refusing palette streams.
//! - VPS layer sets and VPS HRD: not mirrored (only the buffering/reorder arrays
//!   and the profile-tier-level in `HevcVpsParams` — cros exposes and parses
//!   the VPS PTL, and it is mirrored independently of the SPS PTL); slice
//!   long-term arrays are cros's 16-entry ones, where the std slice header
//!   carries 32 — slices signalling more than 16 entries (or an
//!   undeterminable count) are refused before cros slice parsing, while
//!   counts at or under 16 mirror normally (see the residual-risk note).

use std::borrow::Cow;

use cros_codecs::codec::h265::parser::{
    Nalu, NaluHeader, NaluType, Parser as CrosParser, Pps as CrosPps,
    SliceHeader as CrosSliceHeader, SliceType as CrosSliceType, Sps as CrosSps, Vps as CrosVps,
};

use super::framing;
use super::hdr;
use super::poc::HevcPocState;
use super::types::{
    Codec, HevcParams, HevcPictureInfo, HevcPpsRangeExtension, HevcPpsSccExtension,
    HevcPredWeightTable, HevcProfileTierLevel, HevcRefPicListModification, HevcScalingLists,
    HevcShortTermRefPicSet, HevcSliceInfo, HevcSpsRangeExtension, HevcSpsSccExtension,
    HevcVpsParams, HevcVuiParams, ParseError, SliceKind,
};

/// Upper bound on slice segments per picture accepted in one access unit (as `h264.rs`).
const MAX_SLICES_PER_PICTURE: usize = 4096;

/// HEVC Table 7-5 default 4x4 scaling list.
pub(crate) const HEVC_DEFAULT_SCALING_LIST_4X4: [u8; 16] = [16; 16];
/// HEVC Table 7-6 default scaling list, intra matrices (`matrixId` 0..2).
pub(crate) const HEVC_DEFAULT_SCALING_LIST_INTRA: [u8; 64] = [
    16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 17, 16, 17, 16, 17, 18, 17, 18, 18, 17, 18, 21, 19, 20,
    21, 20, 19, 21, 24, 22, 22, 24, 24, 22, 22, 24, 25, 25, 27, 30, 27, 25, 25, 29, 31, 35, 35, 31,
    29, 36, 41, 44, 41, 36, 47, 54, 54, 47, 65, 70, 65, 88, 88, 115,
];
/// HEVC Table 7-6 default scaling list, inter matrices (`matrixId` 3..5).
pub(crate) const HEVC_DEFAULT_SCALING_LIST_INTER: [u8; 64] = [
    16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 17, 17, 17, 17, 17, 18, 18, 18, 18, 18, 18, 20, 20, 20,
    20, 20, 20, 20, 24, 24, 24, 24, 24, 24, 24, 24, 25, 25, 25, 25, 25, 25, 25, 28, 28, 28, 28, 28,
    28, 33, 33, 33, 33, 33, 41, 41, 41, 41, 54, 54, 54, 71, 71, 91,
];

/// HEVC §7.4.5 Table 7-5/7-6 default scaling lists active when `scaling_list_enabled_flag`
/// is true and neither the SPS nor the PPS carries explicit `scaling_list_data( )`. The
/// parser's `ScalingLists::default()` is all-zero (cros fills defaults only per signalled
/// matrix), so D3D12VA and VA-API qmatrix builders supply these instead.
pub(crate) fn hevc_default_scaling_lists() -> HevcScalingLists {
    let table_for = |matrix: usize| {
        if matrix < 3 {
            HEVC_DEFAULT_SCALING_LIST_INTRA
        } else {
            HEVC_DEFAULT_SCALING_LIST_INTER
        }
    };
    // Every default list's inferred DC coefficient is 16 (`- 8` = 8).
    HevcScalingLists {
        scaling_list_dc_coef_minus8_16x16: [8; 6],
        scaling_list_dc_coef_minus8_32x32: [8; 6],
        scaling_list_4x4: [HEVC_DEFAULT_SCALING_LIST_4X4; 6],
        scaling_list_8x8: std::array::from_fn(table_for),
        scaling_list_16x16: std::array::from_fn(table_for),
        scaling_list_32x32: std::array::from_fn(table_for),
    }
}

/// The LSB of long-term entry `index` for `info`: for an SPS-indexed entry
/// (`index < num_long_term_sps`) the SPS array value at `lt_idx_sps[index]`
/// (HEVC §7.4.8 derives `PocLsbLt` exactly there, and parser-built pictures
/// already carry the same value in `poc_lsb_lt`), falling back to the
/// picture's signalled array when the SPS index cannot be resolved.
pub(super) fn long_term_lsb_lt(info: &HevcPictureInfo, index: usize) -> i32 {
    if index < usize::from(info.num_long_term_sps)
        && let Some(&sps_idx) = info.lt_idx_sps.get(index)
        && let Some(&lsb) = info.params.lt_ref_pic_poc_lsb_sps.get(usize::from(sps_idx))
    {
        return lsb as i32;
    }
    info.poc_lsb_lt.get(index).copied().unwrap_or(0) as i32
}

/// Whether long-term entry `index` is used by the current picture: for an
/// SPS-indexed entry the SPS `used_by_curr_pic_lt_sps_flag` at
/// `lt_idx_sps[index]` (the §7.4.8 derivation source), falling back to the
/// picture's signalled array when the SPS index cannot be resolved.
pub(super) fn long_term_used(info: &HevcPictureInfo, index: usize) -> bool {
    if index < usize::from(info.num_long_term_sps)
        && let Some(&sps_idx) = info.lt_idx_sps.get(index)
        && let Some(&used) = info
            .params
            .used_by_curr_pic_lt_sps_flag
            .get(usize::from(sps_idx))
    {
        return used;
    }
    info.used_by_curr_pic_lt
        .get(index)
        .copied()
        .unwrap_or(false)
}

/// Derive the full POC when the picture identifies the long-term reference's
/// MSB cycle. The parser has already accumulated the deltas (H.265 7-52).
/// Without a cycle, match the LSB against retained pictures in the DPB.
/// A malformed cycle outside the POC range must never wrap onto a real slot.
pub(super) fn long_term_poc(info: &HevcPictureInfo, index: usize) -> Option<i32> {
    if !*info.delta_poc_msb_present_flag.get(index)? {
        return None;
    }
    let bits = u32::from(info.params.log2_max_pic_order_cnt_lsb_minus4) + 4;
    if bits > 16 {
        return None;
    }
    let cycle = i64::from(*info.delta_poc_msb_cycle_lt.get(index)?);
    let msb = i64::from(info.poc) - i64::from(info.pic_order_cnt_lsb);
    i32::try_from(msb - (cycle << bits) + i64::from(long_term_lsb_lt(info, index))).ok()
}

/// Stateful HEVC parser: parameter sets register as their NAL units are seen and stay
/// active across access units, as does the POC derivation's previous-picture anchor.
#[derive(Debug)]
pub struct HevcParser {
    cros: CrosParser,
    poc: HevcPocState,
    params: Option<HevcParams>,
    /// SPS id the cached `params` (and POC state) belong to; a change resets POC state.
    sequence_sps_id: Option<u8>,
    /// A VPS/SPS/PPS NAL was parsed since `params` was built.
    params_dirty: bool,
    /// Reusable per-AU Annex-B start-code spans `(start_code_offset, nalu_offset, trimmed_end)`
    /// captured during the single SIMD pre-validation scan so `cros` dispatch never rescans `au`.
    nalus_scratch: Vec<(usize, usize, usize)>,
}

impl Default for HevcParser {
    fn default() -> Self {
        Self {
            cros: CrosParser::default(),
            poc: HevcPocState::new(),
            params: None,
            sequence_sps_id: None,
            params_dirty: false,
            nalus_scratch: Vec::new(),
        }
    }
}

/// The pic-wide slice-header data `HevcPictureInfo` is built from (the first
/// independent slice segment's; dependent segments carry defaults in cros).
struct FirstSlice {
    header: CrosSliceHeader,
    nal_unit_type: u8,
    nuh_layer_id: u8,
    temporal_id_plus1: u8,
    is_idr: bool,
    is_irap: bool,
    is_reference: bool,
    pic_parameter_set_id: u8,
}

impl HevcParser {
    /// A parser with no stream state yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses one Annex-B HEVC access unit. Malformed input returns `Err` (never
    /// panics on the paths the tests exercise; see the module header for the guard
    /// design and its stated limits).
    pub fn parse_access_unit(&mut self, au: &[u8]) -> Result<HevcPictureInfo, ParseError> {
        let mut spans = std::mem::take(&mut self.nalus_scratch);
        let result = self.parse_access_unit_with_spans(au, &mut spans);
        self.nalus_scratch = spans;
        result
    }

    fn parse_access_unit_with_spans(
        &mut self,
        au: &[u8],
        spans: &mut Vec<(usize, usize, usize)>,
    ) -> Result<HevcPictureInfo, ParseError> {
        let sei = prevalidate_into(au, spans)?;
        let mut first: Option<FirstSlice> = None;
        let mut slices: Vec<HevcSliceInfo> = Vec::new();
        for &(start_code_offset, nalu_offset, trimmed_end) in spans.iter() {
            let &[b0, b1, ..] = &au[nalu_offset..trimmed_end] else {
                return Err(ParseError::Malformed(
                    "HEVC NAL unit shorter than its 2-byte header".into(),
                ));
            };
            let raw_type = (b0 >> 1) & 0x3F;
            if raw_type > 47 {
                break;
            }
            let Ok(type_) = NaluType::try_from(u32::from(raw_type)) else {
                break;
            };
            let header = NaluHeader {
                type_,
                nuh_layer_id: ((b0 & 1) << 5) | (b1 >> 3),
                nuh_temporal_id_plus1: b1 & 0x07,
            };
            let nal_size = if matches!(type_, NaluType::EosNut | NaluType::EobNut) {
                2
            } else {
                trimmed_end - nalu_offset
            };
            let nalu = Nalu {
                header,
                data: Cow::Borrowed(&au[start_code_offset..nalu_offset + nal_size]),
                size: nal_size,
                offset: nalu_offset - start_code_offset,
            };
            match nalu.header.type_ {
                NaluType::VpsNut => {
                    self.cros
                        .parse_vps(&nalu)
                        .map_err(|e| ParseError::Malformed(brief(e)))?;
                    self.params_dirty = true;
                }
                NaluType::SpsNut => {
                    self.cros
                        .parse_sps(&nalu)
                        .map_err(|e| ParseError::Malformed(brief(e)))?;
                    self.params_dirty = true;
                }
                NaluType::PpsNut => {
                    self.cros
                        .parse_pps(&nalu)
                        .map_err(|e| ParseError::Malformed(brief(e)))?;
                    self.params_dirty = true;
                }
                NaluType::TrailN
                | NaluType::TrailR
                | NaluType::TsaN
                | NaluType::TsaR
                | NaluType::StsaN
                | NaluType::StsaR
                | NaluType::RadlN
                | NaluType::RadlR
                | NaluType::RaslN
                | NaluType::RaslR
                | NaluType::BlaWLp
                | NaluType::BlaWRadl
                | NaluType::BlaNLp
                | NaluType::IdrWRadl
                | NaluType::IdrNLp
                | NaluType::CraNut => {
                    if slices.len() >= MAX_SLICES_PER_PICTURE {
                        return Err(ParseError::Malformed(
                            "too many slice segments in one access unit".into(),
                        ));
                    }
                    let nal_range = cros_nal_range(au, &nalu)?;
                    let nal_unit_type = nalu.header.type_ as u8;
                    let nuh_layer_id = nalu.header.nuh_layer_id;
                    let temporal_id_plus1 = nalu.header.nuh_temporal_id_plus1;
                    let is_idr = nalu.header.type_.is_idr();
                    let is_irap = nalu.header.type_.is_irap();
                    // Sub-layer non-reference NAL types (TRAIL_N et al.) are the
                    // pictures HEVC does not keep for reference.
                    let is_reference = !nalu.header.type_.is_slnr();
                    // The slice-head mini-walk (first-segment bit + pps id)
                    // drives both guards below: the long-term refusal before
                    // cros, and first-segment selection after it.
                    let slice_head = slice_first_and_pps_id(&au[nal_range.clone()], is_irap);
                    // Slice long-term panic guard (module header): never hand
                    // cros a slice signalling more long-term entries than its
                    // [16] slice arrays hold (panic=abort) — a header walk
                    // counts the slice's own entries first, so streams at or
                    // under 16 parse normally. IDR slices signal no long-term
                    // syntax at all, and a walk that cannot determine the
                    // count fails closed (refuses) rather than letting cros
                    // discover it by indexing out of bounds.
                    if slice_uses_long_term_sps(&self.cros, slice_head) && !is_idr {
                        let pps = slice_head
                            .and_then(|(_, pps_id)| u8::try_from(pps_id).ok())
                            .and_then(|pps_id| self.cros.get_pps(pps_id));
                        let exceeds = match pps {
                            Some(pps) => match slice_long_term_total(
                                &au[nal_range.clone()],
                                is_irap,
                                &pps.sps,
                                pps.dependent_slice_segments_enabled_flag,
                                pps.num_extra_slice_header_bits,
                                pps.output_flag_present_flag,
                            ) {
                                Some(total) => total > 16,
                                None => true,
                            },
                            None => false,
                        };
                        if exceeds {
                            return Err(ParseError::Malformed(
                                "HEVC slice refuses: its long-term entry count exceeds \
                                 cros-codecs' [16] slice arrays (or cannot be \
                                 determined before parsing)"
                                    .into(),
                            ));
                        }
                    }
                    let slice = match self.cros.parse_slice_header(nalu) {
                        Ok(slice) => slice,
                        Err(e) => {
                            return Err(if self.params.is_none() && !self.params_dirty {
                                ParseError::MissingParameterSets
                            } else {
                                ParseError::Malformed(brief(e))
                            });
                        }
                    };
                    let header = &slice.header;
                    let entry_point_offset_minus1: Vec<u32> = header
                        .entry_point_offset_minus1
                        .iter()
                        .take(usize::try_from(header.num_entry_point_offsets).unwrap_or(usize::MAX))
                        .copied()
                        .collect();
                    let entry_point_offsets =
                        cumulative_entry_point_offsets(&entry_point_offset_minus1);
                    slices.push(HevcSliceInfo {
                        nal_range,
                        segment_address: header.segment_address,
                        first_slice_segment_in_pic_flag: header.first_slice_segment_in_pic_flag,
                        dependent_slice_segment_flag: header.dependent_slice_segment_flag,
                        header_bit_size: header.header_bit_size as usize,
                        header_emulation_prevention_bytes: header.n_emulation_prevention_bytes
                            as usize,
                        entry_point_offset_minus1,
                        entry_point_offsets,
                    });
                    // Only the segment that starts the picture may supply the
                    // pic-wide header: a dependent (or merely non-first
                    // independent) segment before it carries cros defaults
                    // for POC/RPS and must never be selected.
                    let starts_picture = slice_head.is_some_and(|(first_flag, _)| first_flag);
                    if first.is_none() && starts_picture {
                        first = Some(FirstSlice {
                            pic_parameter_set_id: slice.header.pic_parameter_set_id,
                            header: slice.header,
                            nal_unit_type,
                            nuh_layer_id,
                            temporal_id_plus1,
                            is_idr,
                            is_irap,
                            is_reference,
                        });
                    }
                }
                _ => {}
            }
        }
        let first = match first {
            Some(first) => first,
            None if slices.is_empty() => return Err(ParseError::NoVclNal),
            None => {
                return Err(ParseError::Malformed(
                    "HEVC access unit has slice segments but none starts the \
                     picture (no first_slice_segment_in_pic_flag segment)"
                        .into(),
                ));
            }
        };
        let params = self.active_params(first.pic_parameter_set_id)?;
        let temporal_id = first.temporal_id_plus1.saturating_sub(1);
        let slice_type_raw = first.header.type_ as u8;
        let slice_type = match first.header.type_ {
            CrosSliceType::B => SliceKind::B,
            CrosSliceType::P => SliceKind::P,
            CrosSliceType::I => SliceKind::I,
        };
        let poc = self.poc.compute(
            params.log2_max_pic_order_cnt_lsb_minus4,
            if first.is_idr {
                None
            } else {
                Some(u32::from(first.header.pic_order_cnt_lsb))
            },
            temporal_id,
            first.is_idr,
        );
        // The current picture's RPS: the SPS set it names, or the set signalled
        // directly in the slice header (cros leaves the header copy unresolved
        // when the SPS flag is set, so the SPS copy is the resolved one either way).
        let mut rps = if first.header.short_term_ref_pic_set_sps_flag {
            params
                .short_term_ref_pic_sets
                .get(usize::from(first.header.short_term_ref_pic_set_idx))
                .cloned()
                .unwrap_or_default()
        } else {
            map_rps(&first.header.short_term_ref_pic_set)
        };
        if !first.header.short_term_ref_pic_set_sps_flag && rps.inter_ref_pic_set_prediction_flag {
            // Reconstruct the per-reference flags against the referenced SPS
            // set (cros resolved the deltas but dropped the bits; see
            // `reconstruct_inter_prediction_flags`). cros already validated
            // the reference index while parsing this header, so a missing
            // mirror here is an internal inconsistency, refused visibly.
            let ref_idx = u32::from(first.header.curr_rps_idx)
                .checked_sub(u32::from(rps.delta_idx_minus1) + 1)
                .ok_or_else(|| {
                    ParseError::Malformed(
                        "HEVC slice-signalled inter-predicted RPS references a set \
                         before the first SPS set"
                            .into(),
                    )
                })?;
            let reference = usize::try_from(ref_idx)
                .ok()
                .and_then(|index| params.short_term_ref_pic_sets.get(index))
                .ok_or_else(|| {
                    ParseError::Malformed(
                        "HEVC slice-signalled inter-predicted RPS references a missing \
                         SPS short-term set"
                            .into(),
                    )
                })?;
            reconstruct_inter_prediction_flags(&mut rps, reference)?;
        }
        let short_term_ref_poc_deltas: Vec<i32> = rps
            .delta_poc_s0
            .iter()
            .chain(rps.delta_poc_s1.iter())
            .copied()
            .collect();
        let rps_num_used_by_curr_pic_s0 =
            rps.used_by_curr_pic_s0.iter().filter(|&&used| used).count() as u32;
        let rps_num_used_by_curr_pic_s1 =
            rps.used_by_curr_pic_s1.iter().filter(|&&used| used).count() as u32;
        let num_long_term =
            usize::from(first.header.num_long_term_sps + first.header.num_long_term_pics);
        let sublayer = sublayer_index(&params, temporal_id);
        // Slice-signalled RPS accounting for DXVA (see the fields in
        // `types.rs`): cros measured `st_rps_bits` as the bit-consumption
        // delta around its `st_ref_pic_set` parse (emulation-prevention
        // bytes excluded), which is exactly the RBSP bit count the DXVA
        // driver needs, so the measured count stays authoritative even
        // though the per-entry `use_delta_flag` bits are now reconstructed
        // into the mirror above. The referenced
        // set's count follows FFmpeg's `ff_hevc_decode_short_term_rps`:
        // only the predicted branch assigns it, from the SPS set at
        // `StRpsIdx - (delta_idx_minus1 + 1)` (for a slice,
        // `StRpsIdx == CurrRpsIdx == num_short_term_ref_pic_sets`, so the
        // index always lands in the SPS sets); the explicit branch
        // leaves it 0. IDR pictures signal no RPS syntax at all, and SPS
        // sets signal none in the slice header, so both stay `None`.
        let slice_signalled = !first.is_idr && !first.header.short_term_ref_pic_set_sps_flag;
        let slice_rps_bit_length = slice_signalled.then_some(first.header.st_rps_bits);
        let slice_rps_ref_delta_count = if !slice_signalled {
            None
        } else if first
            .header
            .short_term_ref_pic_set
            .inter_ref_pic_set_prediction_flag
        {
            let ref_rps_idx = u32::from(first.header.curr_rps_idx)
                .checked_sub(u32::from(first.header.short_term_ref_pic_set.delta_idx_minus1) + 1);
            ref_rps_idx
                .and_then(|index| usize::try_from(index).ok())
                .and_then(|index| params.short_term_ref_pic_sets.get(index))
                .map(|set| set.num_delta_pocs)
        } else {
            Some(0)
        };
        let pred_weight = pred_weight_table(&params, slice_type, &first.header.pred_weight_table);
        let max_dec_pic_buffering_minus1 = u32::from(params.max_dec_pic_buffering_minus1[sublayer]);
        let max_num_reorder_pics = u32::from(params.max_num_reorder_pics[sublayer]);
        let max_latency_increase_plus1 = u32::from(params.max_latency_increase_plus1[sublayer]);
        let num_entry_point_offsets = first.header.num_entry_point_offsets;
        let entry_point_offset_minus1: Vec<u32> = first
            .header
            .entry_point_offset_minus1
            .iter()
            .take(usize::try_from(num_entry_point_offsets).unwrap_or(usize::MAX))
            .copied()
            .collect();
        Ok(HevcPictureInfo {
            codec: Codec::Hevc,
            params,
            poc,
            pic_order_cnt_lsb: u32::from(first.header.pic_order_cnt_lsb),
            poc_lsb_present: !first.is_idr,
            nal_unit_type: first.nal_unit_type,
            nuh_layer_id: first.nuh_layer_id,
            temporal_id_plus1: first.temporal_id_plus1,
            slice_type,
            slice_type_raw,
            is_idr: first.is_idr,
            is_irap: first.is_irap,
            is_reference: first.is_reference,
            first_slice_segment_in_pic_flag: first.header.first_slice_segment_in_pic_flag,
            dependent_slice_segment_flag: first.header.dependent_slice_segment_flag,
            no_output_of_prior_pics_flag: first.header.no_output_of_prior_pics_flag,
            pic_output_flag: first.header.pic_output_flag,
            colour_plane_id: first.header.colour_plane_id,
            short_term_ref_pic_set_sps_flag: first.header.short_term_ref_pic_set_sps_flag,
            short_term_ref_pic_set_idx: first.header.short_term_ref_pic_set_idx,
            curr_rps_idx: first.header.curr_rps_idx,
            slice_rps_bit_length,
            slice_rps_ref_delta_count,
            short_term_ref_pic_set: rps,
            short_term_ref_poc_deltas,
            rps_num_used_by_curr_pic_s0,
            rps_num_used_by_curr_pic_s1,
            num_pic_total_curr: first.header.num_pic_total_curr,
            num_long_term_sps: first.header.num_long_term_sps,
            num_long_term_pics: first.header.num_long_term_pics,
            lt_idx_sps: first
                .header
                .lt_idx_sps
                .iter()
                .take(num_long_term)
                .copied()
                .collect(),
            poc_lsb_lt: first
                .header
                .poc_lsb_lt
                .iter()
                .take(num_long_term)
                .copied()
                .collect(),
            used_by_curr_pic_lt: first
                .header
                .used_by_curr_pic_lt
                .iter()
                .take(num_long_term)
                .copied()
                .collect(),
            delta_poc_msb_present_flag: first
                .header
                .delta_poc_msb_present_flag
                .iter()
                .take(num_long_term)
                .copied()
                .collect(),
            delta_poc_msb_cycle_lt: first
                .header
                .delta_poc_msb_cycle_lt
                .iter()
                .take(num_long_term)
                .copied()
                .collect(),
            temporal_mvp_enabled_flag: first.header.temporal_mvp_enabled_flag,
            sao_luma_flag: first.header.sao_luma_flag,
            sao_chroma_flag: first.header.sao_chroma_flag,
            num_ref_idx_active_override_flag: first.header.num_ref_idx_active_override_flag,
            num_ref_idx_l0_active_minus1: first.header.num_ref_idx_l0_active_minus1,
            num_ref_idx_l1_active_minus1: first.header.num_ref_idx_l1_active_minus1,
            ref_pic_list_modification: HevcRefPicListModification {
                ref_pic_list_modification_flag_l0: first
                    .header
                    .ref_pic_list_modification
                    .ref_pic_list_modification_flag_l0,
                list_entry_l0: first.header.ref_pic_list_modification.list_entry_l0,
                ref_pic_list_modification_flag_l1: first
                    .header
                    .ref_pic_list_modification
                    .ref_pic_list_modification_flag_l1,
                list_entry_l1: first.header.ref_pic_list_modification.list_entry_l1,
            },
            mvd_l1_zero_flag: first.header.mvd_l1_zero_flag,
            cabac_init_flag: first.header.cabac_init_flag,
            collocated_from_l0_flag: first.header.collocated_from_l0_flag,
            collocated_ref_idx: first.header.collocated_ref_idx,
            pred_weight_table: pred_weight,
            five_minus_max_num_merge_cand: first.header.five_minus_max_num_merge_cand,
            use_integer_mv_flag: first.header.use_integer_mv_flag,
            slice_qp_delta: first.header.qp_delta,
            slice_cb_qp_offset: first.header.cb_qp_offset,
            slice_cr_qp_offset: first.header.cr_qp_offset,
            slice_act_y_qp_offset: first.header.slice_act_y_qp_offset,
            slice_act_cb_qp_offset: first.header.slice_act_cb_qp_offset,
            slice_act_cr_qp_offset: first.header.slice_act_cr_qp_offset,
            cu_chroma_qp_offset_enabled_flag: first.header.cu_chroma_qp_offset_enabled_flag,
            deblocking_filter_override_flag: first.header.deblocking_filter_override_flag,
            deblocking_filter_disabled_flag: first.header.deblocking_filter_disabled_flag,
            beta_offset_div2: first.header.beta_offset_div2,
            tc_offset_div2: first.header.tc_offset_div2,
            loop_filter_across_slices_enabled_flag: first
                .header
                .loop_filter_across_slices_enabled_flag,
            num_entry_point_offsets,
            offset_len_minus1: first.header.offset_len_minus1,
            entry_point_offset_minus1,
            max_dec_pic_buffering_minus1,
            max_num_reorder_pics,
            max_latency_increase_plus1,
            slices,
            sei,
        })
    }

    /// The cached session parameters for `pps_id`, rebuilding from the registered
    /// SPS/PPS when a parameter set arrived (or a different PPS is now in use). A new
    /// SPS id starts a new sequence, which resets POC state before the picture that
    /// uses it is derived (as in `h264.rs`).
    fn active_params(&mut self, pps_id: u8) -> Result<HevcParams, ParseError> {
        let stale = self.params_dirty || self.params.as_ref().is_none_or(|p| p.pps_id != pps_id);
        if !stale {
            return Ok(self.params.as_ref().expect("checked above").clone());
        }
        let pps = self
            .cros
            .get_pps(pps_id)
            .ok_or(ParseError::MissingParameterSets)?;
        let params = build_params(&pps.sps, pps)?;
        if self.sequence_sps_id != Some(params.sps_id) {
            self.poc.reset();
            self.sequence_sps_id = Some(params.sps_id);
        }
        self.params = Some(params.clone());
        self.params_dirty = false;
        Ok(params)
    }
}

/// The pre-validation scan: every NAL in the unit must carry a full 2-byte header,
/// VPS/SPS `max_sub_layers_minus1` must fit the parser's fixed sub-layer arrays, and
/// a PPS's tile counts must fit cros's `[19]`/`[21]` tile-width/height arrays.
/// Collect HDR metadata and record every start-code span into `spans` in one SIMD pass
/// so downstream `cros` parsing never rescans `au`.
/// Runs before any cros call on this access unit (see the module header).
fn prevalidate_into(
    au: &[u8],
    spans: &mut Vec<(usize, usize, usize)>,
) -> Result<hdr::SeiMetadata, ParseError> {
    spans.clear();
    let mut sei = hdr::SeiMetadata::default();
    let mut next_sc = framing::find_start_code_raw(au, 0);
    while let Some(sc_at) = next_sc {
        let start_code_offset = if sc_at > 0 && au[sc_at - 1] == 0 {
            sc_at - 1
        } else {
            sc_at
        };
        let nalu_offset = sc_at + 3;
        next_sc = framing::find_start_code_raw(au, nalu_offset);
        let mut end = next_sc.unwrap_or(au.len());
        while end > nalu_offset && au[end - 1] == 0 {
            end -= 1;
        }
        if end <= nalu_offset {
            continue;
        }
        let payload = &au[nalu_offset..end];
        if payload.len() < 2 {
            return Err(ParseError::Malformed(
                "HEVC NAL unit shorter than its 2-byte header".into(),
            ));
        }
        spans.push((start_code_offset, nalu_offset, end));
        sei.observe_hevc(payload);
        validate_sub_layer_count(payload)?;
        validate_pps_tile_counts(payload)?;
    }
    Ok(sei)
}

/// `max_sub_layers_minus1` is the 3-bit field right after the VPS id (SPS: bits 4..7
/// of the first RBSP byte; VPS: bits 12..15, after base-layer flags and
/// `max_layers_minus1`). Only the first two RBSP bytes are read, with emulation
/// prevention removed; too-short payloads pass through so the parser returns its
/// own truncated-stream error instead.
fn validate_sub_layer_count(payload: &[u8]) -> Result<(), ParseError> {
    let Some(nal_type) = framing::hevc_nal_type(payload) else {
        return Ok(());
    };
    let is_sps = match nal_type {
        32 => false, // VPS_NUT
        33 => true,  // SPS_NUT
        _ => return Ok(()),
    };
    let mut rbsp = [0u8; 2];
    let mut got = 0usize;
    let mut zeros = 0u8;
    for &byte in payload.get(2..).unwrap_or(&[]) {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        rbsp[got] = byte;
        got += 1;
        zeros = if byte == 0 {
            zeros.saturating_add(1)
        } else {
            0
        };
        if got == rbsp.len() {
            break;
        }
    }
    // SPS needs only the first byte; VPS needs both.
    if got == 0 || (!is_sps && got < 2) {
        return Ok(());
    }
    let value = if is_sps {
        (rbsp[0] >> 1) & 0x7
    } else {
        (rbsp[1] >> 1) & 0x7
    };
    if value > 6 {
        return Err(ParseError::Malformed(
            "HEVC max_sub_layers_minus1 exceeds the parser's sub-layer arrays".into(),
        ));
    }
    Ok(())
}

/// Minimal RBSP bit reader for the PPS tile-count pre-scan below: emulation prevention
/// is stripped up front, and every read returns `None` past the end of the RBSP (the
/// caller then passes the NAL through so cros returns its own truncated-stream error).
/// Streams bits on demand past the 2-byte NAL header while stripping `00 00 03`
/// emulation-prevention bytes, avoiding whole-slice heap allocation and full-payload scans.
struct RbspBits<'a> {
    bytes: &'a [u8],
    pos: usize,
    zeros: u8,
    cur: u8,
    bits_left: u8,
}

impl<'a> RbspBits<'a> {
    fn new(payload: &'a [u8]) -> Self {
        Self {
            bytes: payload.get(2..).unwrap_or(&[]),
            pos: 0,
            zeros: 0,
            cur: 0,
            bits_left: 0,
        }
    }

    fn next_rbsp_byte(&mut self) -> Option<u8> {
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            self.pos += 1;
            if self.zeros >= 2 && byte == 3 {
                self.zeros = 0;
                continue;
            }
            self.zeros = if byte == 0 {
                self.zeros.saturating_add(1)
            } else {
                0
            };
            return Some(byte);
        }
        None
    }

    fn bit(&mut self) -> Option<u32> {
        if self.bits_left == 0 {
            self.cur = self.next_rbsp_byte()?;
            self.bits_left = 8;
        }
        self.bits_left -= 1;
        Some(u32::from((self.cur >> self.bits_left) & 1))
    }

    fn bits(&mut self, count: usize) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            value = (value << 1) | self.bit()?;
        }
        Some(value)
    }

    /// Unsigned Exp-Golomb. An overlong code (more than 31 leading zeros) saturates to
    /// `u32::MAX` after consuming its suffix bits, so a tile count read through it is
    /// refused by the bounds check instead of wrapping into range.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        loop {
            if self.bit()? == 1 {
                break;
            }
            zeros += 1;
            if zeros > 31 {
                let _ = self.bits(zeros)?;
                return Some(u32::MAX);
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let suffix = self.bits(zeros)?;
        let value = ((1u64 << zeros) - 1).saturating_add(u64::from(suffix));
        Some(value.min(u64::from(u32::MAX)) as u32)
    }

    /// Signed Exp-Golomb: only the bit consumption matters to the walker (the parsed
    /// value is never used), and `se(v)` consumes exactly one `ue` code.
    fn se(&mut self) -> Option<i32> {
        self.ue()?;
        Some(0)
    }
}

/// The `(num_tile_columns_minus1, num_tile_rows_minus1)` a PPS signals, read by a
/// partial walk that stops at the tile fields (HEVC §7.4.7 syntax up to
/// `tiles_enabled_flag`, mirroring cros's `parse_pps` order). `None` when the PPS does
/// not enable tiles or the RBSP ends first — both pass through to cros's own handling.
fn pps_tile_counts(payload: &[u8]) -> Option<(u32, u32)> {
    let mut r = RbspBits::new(payload);
    r.ue()?; // pic_parameter_set_id
    r.ue()?; // seq_parameter_set_id
    r.bit()?; // dependent_slice_segments_enabled_flag
    r.bit()?; // output_flag_present_flag
    r.bits(3)?; // num_extra_slice_header_bits
    r.bit()?; // sign_data_hiding_enabled_flag
    r.bit()?; // cabac_init_present_flag
    r.ue()?; // num_ref_idx_l0_default_active_minus1
    r.ue()?; // num_ref_idx_l1_default_active_minus1
    r.se()?; // init_qp_minus26
    r.bit()?; // constrained_intra_pred_flag
    r.bit()?; // transform_skip_enabled_flag
    if r.bit()? == 1 {
        r.ue()?; // diff_cu_qp_delta_depth
    }
    r.se()?; // cb_qp_offset
    r.se()?; // cr_qp_offset
    r.bit()?; // slice_chroma_qp_offsets_present_flag
    r.bit()?; // weighted_pred_flag
    r.bit()?; // weighted_bipred_flag
    r.bit()?; // transquant_bypass_enabled_flag
    if r.bit()? == 0 {
        return None; // tiles_enabled_flag clear: no tile fields follow
    }
    r.bit()?; // entropy_coding_sync_enabled_flag
    let columns = r.ue()?;
    let rows = r.ue()?;
    Some((columns, rows))
}

/// cros indexes `column_width_minus1[num_tile_columns_minus1]` (19 entries) and
/// `row_height_minus1[num_tile_rows_minus1]` (21 entries) while parsing a PPS —
/// in both the uniform-spacing loop (`j < num_tile_columns_minus1 + 1`) and the
/// non-uniform one — so a count at or past the array length panics there. Reject
/// those counts up front; a PPS whose RBSP ends before the tile fields passes
/// through so the parser returns its own truncated-stream error instead.
fn validate_pps_tile_counts(payload: &[u8]) -> Result<(), ParseError> {
    if framing::hevc_nal_type(payload) != Some(34) {
        return Ok(()); // PPS_NUT only
    }
    if let Some((columns, rows)) = pps_tile_counts(payload)
        && (columns >= 19 || rows >= 21)
    {
        return Err(ParseError::Malformed(format!(
            "HEVC PPS tile counts ({columns} columns, {rows} rows) exceed the parser's \
             tile-width/height arrays [19]/[21]"
        )));
    }
    Ok(())
}

/// The `(first_slice_segment_in_pic_flag, pic_parameter_set_id)` a slice
/// segment header signals, read by the smallest possible walk (HEVC §7.3.6
/// order, mirroring cros's `parse_slice_header` head):
/// `first_slice_segment_in_pic_flag`, then `no_output_of_prior_pics_flag` for
/// IRAP pictures, then the ue(v) id. `None` when the RBSP ends first — the
/// caller then passes the NAL through so cros returns its own
/// truncated-stream error.
fn slice_first_and_pps_id(payload: &[u8], is_irap: bool) -> Option<(bool, u32)> {
    let mut r = RbspBits::new(payload);
    let first = r.bit()? == 1; // first_slice_segment_in_pic_flag
    if is_irap {
        r.bit()?; // no_output_of_prior_pics_flag
    }
    Some((first, r.ue()?))
}

/// Whether the slice segment with this mini-walk head belongs to an SPS
/// signalling `long_term_ref_pics_present_flag` (resolvable only once its PPS
/// was parsed, which the access-unit loop guarantees for slices after the
/// parameter sets). Both slice long-term counts are zero without that flag,
/// so this is the cheap exact pre-check for cros's `[16]` slice long-term
/// panic class.
fn slice_uses_long_term_sps(cros: &CrosParser, head: Option<(bool, u32)>) -> bool {
    let Some((_, pps_id)) = head else {
        return false;
    };
    let Ok(pps_id) = u8::try_from(pps_id) else {
        return false;
    };
    cros.get_pps(pps_id)
        .is_some_and(|pps| pps.sps.long_term_ref_pics_present_flag)
}

/// `ceil(log2(value))` for `value >= 1` (0 otherwise): the fixed-width field
/// sizes cros derives from counts via `(value as f64).log2().ceil()`
/// (`segment_address`, the SPS RPS index), computed without floats.
fn ceil_log2(value: u32) -> usize {
    if value <= 1 {
        0
    } else {
        (32 - (value - 1).leading_zeros()) as usize
    }
}

/// Walks a slice-signalled `st_ref_pic_set( )` exactly as cros's
/// `parse_short_term_ref_pic_set` consumes it (the bit counts only, for the
/// long-term walk below): the inter-prediction branch reads one flag pair
/// per referenced position, the explicit branch one Exp-Golomb delta and one
/// used bit per entry. `None` when the RBSP ends first or the referenced set
/// cannot be resolved — the caller fails closed.
fn walk_slice_st_ref_pic_set(r: &mut RbspBits<'_>, sps: &CrosSps, st_rps_idx: u32) -> Option<()> {
    let inter = if st_rps_idx != 0 {
        r.bit()? == 1
    } else {
        false
    };
    if inter {
        let mut delta_idx_minus1 = 0u32;
        if st_rps_idx == u32::from(sps.num_short_term_ref_pic_sets) {
            delta_idx_minus1 = r.ue()?;
        }
        r.bit()?; // delta_rps_sign
        r.ue()?; // abs_delta_rps_minus1
        let ref_idx = st_rps_idx.checked_sub(delta_idx_minus1.checked_add(1)?)? as usize;
        let reference = sps.short_term_ref_pic_set.get(ref_idx)?;
        for _ in 0..=reference.num_delta_pocs {
            let used = r.bit()? == 1;
            if !used {
                r.bit()?; // use_delta_flag
            }
        }
    } else {
        let num_negative = r.ue()?;
        let num_positive = r.ue()?;
        for _ in 0..num_negative {
            r.ue()?;
            r.bit()?;
        }
        for _ in 0..num_positive {
            r.ue()?;
            r.bit()?;
        }
    }
    Some(())
}

/// The total long-term entry count (`num_long_term_sps + num_long_term_pics`)
/// a slice segment header signals, walked with the smallest syntax prefix
/// that reaches the counts (HEVC §7.3.6 order, mirroring cros's
/// `parse_slice_header` up to its long-term block): returns `Some(total)` —
/// 0 for dependent segments and for SPSs without long-term pictures, whose
/// headers cros parses without touching the `[16]` arrays — and `None` when
/// the walk cannot determine the count (truncated RBSP, unresolvable
/// referenced RPS). IDR pictures never reach this walk (their headers carry
/// no long-term block; the caller skips them).
fn slice_long_term_total(
    payload: &[u8],
    is_irap: bool,
    sps: &CrosSps,
    dependent_enabled: bool,
    num_extra_slice_header_bits: u8,
    output_flag_present: bool,
) -> Option<u32> {
    let mut r = RbspBits::new(payload);
    let first = r.bit()? == 1; // first_slice_segment_in_pic_flag
    if is_irap {
        r.bit()?; // no_output_of_prior_pics_flag
    }
    r.ue()?; // pic_parameter_set_id (the caller resolved the PPS from it)
    let mut dependent = false;
    if !first {
        if dependent_enabled {
            dependent = r.bit()? == 1; // dependent_slice_segment_flag
        }
        r.bits(ceil_log2(sps.pic_size_in_ctbs_y))?; // segment_address
    }
    if dependent {
        return Some(0);
    }
    r.bits(usize::from(num_extra_slice_header_bits))?;
    r.ue()?; // slice_type
    if output_flag_present {
        r.bit()?; // pic_output_flag
    }
    if sps.separate_colour_plane_flag {
        r.bits(2)?; // colour_plane_id
    }
    r.bits(usize::from(sps.log2_max_pic_order_cnt_lsb_minus4) + 4)?; // slice_pic_order_cnt_lsb
    let sps_flag = r.bit()? == 1; // short_term_ref_pic_set_sps_flag
    if !sps_flag {
        walk_slice_st_ref_pic_set(&mut r, sps, u32::from(sps.num_short_term_ref_pic_sets))?;
    } else if sps.num_short_term_ref_pic_sets > 1 {
        r.bits(ceil_log2(u32::from(sps.num_short_term_ref_pic_sets)))?;
    }
    if !sps.long_term_ref_pics_present_flag {
        return Some(0);
    }
    let num_long_term_sps = if sps.num_long_term_ref_pics_sps > 0 {
        r.ue()?
    } else {
        0
    };
    let num_long_term_pics = r.ue()?;
    num_long_term_sps.checked_add(num_long_term_pics)
}

/// Display size from coded size minus conformance crops, with checked
/// arithmetic throughout. cros's `visible_rectangle()` subtracts the
/// unbounded `read_ue` conformance offsets unchecked (panic in debug, wrap
/// to huge dimensions in release on a crafted SPS), and this module never
/// calls it: crop units follow the spec table by `chroma_array_type`
/// (mirroring cros's constants), and any overflow, underflow or zero result
/// is a typed `Malformed` refusal instead.
fn display_size(
    coded_width: u32,
    coded_height: u32,
    chroma_array_type: u8,
    conf_win_left_offset: u32,
    conf_win_right_offset: u32,
    conf_win_top_offset: u32,
    conf_win_bottom_offset: u32,
) -> Result<(u32, u32), ParseError> {
    const SUB_WIDTH_C: [u32; 5] = [1, 2, 2, 1, 1];
    const SUB_HEIGHT_C: [u32; 5] = [1, 2, 1, 1, 1];
    let refuse = |why: &str| {
        ParseError::Malformed(format!(
            "HEVC conformance window refuses: {why} (coded {coded_width}x{coded_height}, \
             chroma_array_type {chroma_array_type}, offsets left {conf_win_left_offset} \
             right {conf_win_right_offset} top {conf_win_top_offset} \
             bottom {conf_win_bottom_offset})"
        ))
    };
    let unit_x = SUB_WIDTH_C
        .get(usize::from(chroma_array_type))
        .copied()
        .ok_or_else(|| refuse("chroma_array_type has no crop-unit entry"))?;
    let unit_y = SUB_HEIGHT_C
        .get(usize::from(chroma_array_type))
        .copied()
        .ok_or_else(|| refuse("chroma_array_type has no crop-unit entry"))?;
    let crop = |unit: u32, first: u32, second: u32| -> Option<u32> {
        unit.checked_mul(first).and_then(|value| {
            unit.checked_mul(second)
                .and_then(|other| value.checked_add(other))
        })
    };
    let horizontal = crop(unit_x, conf_win_left_offset, conf_win_right_offset)
        .ok_or_else(|| refuse("horizontal crop overflows"))?;
    let vertical = crop(unit_y, conf_win_top_offset, conf_win_bottom_offset)
        .ok_or_else(|| refuse("vertical crop overflows"))?;
    let width = coded_width
        .checked_sub(horizontal)
        .filter(|&value| value > 0)
        .ok_or_else(|| refuse("horizontal crop consumes the coded width"))?;
    let height = coded_height
        .checked_sub(vertical)
        .filter(|&value| value > 0)
        .ok_or_else(|| refuse("vertical crop consumes the coded height"))?;
    Ok((width, height))
}

/// The sub-layer ordering slot for a picture: its temporal id when the SPS signals
/// per-sub-layer values, else the highest slot (whose values then apply to every
/// sub-layer). Clamped to the arrays the parser stored.
fn sublayer_index(params: &HevcParams, temporal_id: u8) -> usize {
    let index = if params.sub_layer_ordering_info_present_flag {
        temporal_id.min(params.max_sub_layers_minus1)
    } else {
        params.max_sub_layers_minus1
    };
    usize::from(index.min(6))
}

/// The pred-weight table, present only when weighted prediction applies to this
/// slice type (the same condition cros uses to parse it).
fn pred_weight_table(
    params: &HevcParams,
    slice_type: SliceKind,
    table: &cros_codecs::codec::h265::parser::PredWeightTable,
) -> Option<HevcPredWeightTable> {
    let applies = (params.weighted_pred_flag && slice_type == SliceKind::P)
        || (params.weighted_bipred_flag && slice_type == SliceKind::B);
    applies.then_some(HevcPredWeightTable {
        luma_log2_weight_denom: table.luma_log2_weight_denom,
        delta_chroma_log2_weight_denom: table.delta_chroma_log2_weight_denom,
        chroma_log2_weight_denom: table.chroma_log2_weight_denom,
        luma_weight_l0_flag: table.luma_weight_l0_flag,
        chroma_weight_l0_flag: table.chroma_weight_l0_flag,
        delta_luma_weight_l0: table.delta_luma_weight_l0,
        luma_offset_l0: table.luma_offset_l0,
        delta_chroma_weight_l0: table.delta_chroma_weight_l0,
        delta_chroma_offset_l0: table.delta_chroma_offset_l0,
        luma_weight_l1_flag: table.luma_weight_l1_flag,
        chroma_weight_l1_flag: table.chroma_weight_l1_flag,
        delta_luma_weight_l1: table.delta_luma_weight_l1,
        luma_offset_l1: table.luma_offset_l1,
        delta_chroma_weight_l1: table.delta_chroma_weight_l1,
        delta_chroma_offset_l1: table.delta_chroma_offset_l1,
    })
}

/// Cumulative entry-point positions from the signalled
/// `entry_point_offset_minus1[i]` values: each value plus 1 is subset `i`'s
/// size in bytes (HEVC slice-segment-header semantics; cros-codecs exposes the
/// raw signalled values), so the offset of subset `i + 1` relative to the
/// slice data start is the prefix sum through `i`. Saturating arithmetic keeps
/// the result monotonic for a crafted maximal (32-bit) signalled value instead
/// of wrapping.
fn cumulative_entry_point_offsets(entry_point_offset_minus1: &[u32]) -> Vec<u32> {
    let mut total = 0u32;
    let mut offsets = Vec::with_capacity(entry_point_offset_minus1.len());
    for &minus1 in entry_point_offset_minus1 {
        total = total.saturating_add(minus1.saturating_add(1));
        offsets.push(total);
    }
    offsets
}

/// Trims a cros-codecs error string to a bounded message for `ParseError::Malformed`.
fn brief(error: String) -> String {
    error.chars().take(160).collect()
}

/// The NAL payload's range in AU coordinates (as `h264.rs`'s helper).
fn cros_nal_range(
    au: &[u8],
    nalu: &cros_codecs::codec::h265::parser::Nalu<'_>,
) -> Result<std::ops::Range<usize>, ParseError> {
    let base = au.as_ptr() as usize;
    let start = (nalu.data.as_ptr() as usize)
        .checked_sub(base)
        .ok_or_else(|| ParseError::Malformed("nal unit outside access unit".into()))?
        + nalu.offset;
    let end = start
        .checked_add(nalu.size)
        .ok_or_else(|| ParseError::Malformed("nal unit overflows access unit".into()))?;
    if end > au.len() {
        return Err(ParseError::Malformed(
            "nal unit overruns access unit".into(),
        ));
    }
    Ok(start..end)
}

fn map_rps(rps: &cros_codecs::codec::h265::parser::ShortTermRefPicSet) -> HevcShortTermRefPicSet {
    let negative = usize::from(rps.num_negative_pics);
    let positive = usize::from(rps.num_positive_pics);
    HevcShortTermRefPicSet {
        inter_ref_pic_set_prediction_flag: rps.inter_ref_pic_set_prediction_flag,
        delta_idx_minus1: rps.delta_idx_minus1,
        delta_rps_sign: rps.delta_rps_sign,
        abs_delta_rps_minus1: rps.abs_delta_rps_minus1,
        num_negative_pics: rps.num_negative_pics,
        num_positive_pics: rps.num_positive_pics,
        used_by_curr_pic_s0: rps
            .used_by_curr_pic_s0
            .iter()
            .take(negative)
            .copied()
            .collect(),
        used_by_curr_pic_s1: rps
            .used_by_curr_pic_s1
            .iter()
            .take(positive)
            .copied()
            .collect(),
        delta_poc_s0: rps.delta_poc_s0.iter().take(negative).copied().collect(),
        delta_poc_s1: rps.delta_poc_s1.iter().take(positive).copied().collect(),
        num_delta_pocs: rps.num_delta_pocs,
        // The inter-predicted per-reference flags are reconstructed against
        // the referenced set by `reconstruct_inter_prediction_flags` (cros
        // discards the signalled bits); they stay empty here and for
        // explicit sets.
        used_by_curr_pic_flag: Vec::new(),
        use_delta_flag: Vec::new(),
    }
}

/// Reconstructs `used_by_curr_pic_flag[j]` / `use_delta_flag[j]` (over the
/// referenced set's positions, HEVC §7.4.8) for an inter-predicted set from
/// its resolved deltas, which came from cros-codecs: cros applies the
/// derivation with local-only flags and never retains them
/// (`ShortTermRefPicSet` has no such fields), but the derivation is
/// invertible — every referenced entry (and the `deltaRps` entry itself)
/// shifts by `deltaRps`, lands in the derived set exactly when its shifted
/// delta is non-zero and `use_delta_flag[j]` is set, and carries the derived
/// entry's used-by-current bit. Entries shifted to delta 0 never land, so
/// they reconstruct as unused (which derives identically). A derived entry
/// matching no shifted referenced entry cannot have come from this
/// referenced set and refuses `Malformed` instead of guessing flags.
fn reconstruct_inter_prediction_flags(
    set: &mut HevcShortTermRefPicSet,
    reference: &HevcShortTermRefPicSet,
) -> Result<(), ParseError> {
    if !set.inter_ref_pic_set_prediction_flag {
        return Ok(());
    }
    let refuse = |why: &str| {
        ParseError::Malformed(format!(
            "HEVC inter-predicted short-term RPS refuses: {why} (referenced set has \
             {} negative / {} positive pics)",
            reference.num_negative_pics, reference.num_positive_pics
        ))
    };
    let ref_negative = usize::from(reference.num_negative_pics);
    let ref_positive = usize::from(reference.num_positive_pics);
    if reference.delta_poc_s0.len() != ref_negative
        || reference.delta_poc_s1.len() != ref_positive
        || reference.num_delta_pocs != (ref_negative + ref_positive) as u32
    {
        return Err(refuse(
            "referenced set's mirror vectors disagree with its counts",
        ));
    }
    if set.delta_poc_s0.len() != usize::from(set.num_negative_pics)
        || set.delta_poc_s1.len() != usize::from(set.num_positive_pics)
        || set.used_by_curr_pic_s0.len() != usize::from(set.num_negative_pics)
        || set.used_by_curr_pic_s1.len() != usize::from(set.num_positive_pics)
    {
        return Err(refuse(
            "derived set's mirror vectors disagree with its counts",
        ));
    }
    let delta_rps =
        (1 - 2 * i32::from(set.delta_rps_sign)) * (i32::from(set.abs_delta_rps_minus1) + 1);
    // Shifted delta per referenced position: negatives, positives, then the
    // `deltaRps` entry itself (all checked against the resolved set below).
    let mut shifted: Vec<i32> = Vec::with_capacity(ref_negative + ref_positive + 1);
    for &delta in &reference.delta_poc_s0 {
        shifted.push(
            delta
                .checked_add(delta_rps)
                .ok_or_else(|| refuse("a referenced delta shifted by deltaRps overflows"))?,
        );
    }
    for &delta in &reference.delta_poc_s1 {
        shifted.push(
            delta
                .checked_add(delta_rps)
                .ok_or_else(|| refuse("a referenced delta shifted by deltaRps overflows"))?,
        );
    }
    shifted.push(delta_rps);
    let derived_negative = set.delta_poc_s0.len();
    let mut matched = vec![false; derived_negative + set.delta_poc_s1.len()];
    let mut used_by_curr_pic_flag = vec![false; shifted.len()];
    let mut use_delta_flag = vec![false; shifted.len()];
    for (position, &value) in shifted.iter().enumerate() {
        if value == 0 {
            continue;
        }
        let (deltas, used, base) = if value < 0 {
            (&set.delta_poc_s0, &set.used_by_curr_pic_s0, 0usize)
        } else {
            (
                &set.delta_poc_s1,
                &set.used_by_curr_pic_s1,
                derived_negative,
            )
        };
        let Some(index) = deltas.iter().enumerate().find_map(|(index, &delta)| {
            (delta == value && !matched[base + index]).then_some(index)
        }) else {
            continue;
        };
        matched[base + index] = true;
        use_delta_flag[position] = true;
        used_by_curr_pic_flag[position] = used[index];
    }
    if matched.iter().any(|&seen| !seen) {
        return Err(refuse(
            "a derived entry matches no entry shifted from the referenced set",
        ));
    }
    set.used_by_curr_pic_flag = used_by_curr_pic_flag;
    set.use_delta_flag = use_delta_flag;
    Ok(())
}

fn map_scaling_lists(lists: &cros_codecs::codec::h265::parser::ScalingLists) -> HevcScalingLists {
    HevcScalingLists {
        scaling_list_dc_coef_minus8_16x16: lists.scaling_list_dc_coef_minus8_16x16,
        scaling_list_dc_coef_minus8_32x32: lists.scaling_list_dc_coef_minus8_32x32,
        scaling_list_4x4: lists.scaling_list_4x4,
        scaling_list_8x8: lists.scaling_list_8x8,
        scaling_list_16x16: lists.scaling_list_16x16,
        scaling_list_32x32: lists.scaling_list_32x32,
    }
}

fn map_profile_tier_level(
    ptl: &cros_codecs::codec::h265::parser::ProfileTierLevel,
) -> HevcProfileTierLevel {
    let mut sub_layer_level_idc = [0u32; 6];
    for (slot, level) in sub_layer_level_idc
        .iter_mut()
        .zip(ptl.sub_layer_level_idc.iter())
    {
        *slot = *level as u32;
    }
    HevcProfileTierLevel {
        general_profile_space: ptl.general_profile_space,
        general_tier_flag: ptl.general_tier_flag,
        general_profile_idc: ptl.general_profile_idc,
        general_profile_compatibility_flag: ptl.general_profile_compatibility_flag,
        general_progressive_source_flag: ptl.general_progressive_source_flag,
        general_interlaced_source_flag: ptl.general_interlaced_source_flag,
        general_non_packed_constraint_flag: ptl.general_non_packed_constraint_flag,
        general_frame_only_constraint_flag: ptl.general_frame_only_constraint_flag,
        general_max_12bit_constraint_flag: ptl.general_max_12bit_constraint_flag,
        general_max_10bit_constraint_flag: ptl.general_max_10bit_constraint_flag,
        general_max_8bit_constraint_flag: ptl.general_max_8bit_constraint_flag,
        general_max_422chroma_constraint_flag: ptl.general_max_422chroma_constraint_flag,
        general_max_420chroma_constraint_flag: ptl.general_max_420chroma_constraint_flag,
        general_max_monochrome_constraint_flag: ptl.general_max_monochrome_constraint_flag,
        general_intra_constraint_flag: ptl.general_intra_constraint_flag,
        general_lower_bit_rate_constraint_flag: ptl.general_lower_bit_rate_constraint_flag,
        general_max_14bit_constraint_flag: ptl.general_max_14bit_constraint_flag,
        general_one_picture_only_constraint_flag: ptl.general_one_picture_only_constraint_flag,
        general_inbld_flag: ptl.general_inbld_flag,
        general_level_idc: ptl.general_level_idc as u32,
        sub_layer_profile_present_flag: ptl.sub_layer_profile_present_flag,
        sub_layer_level_present_flag: ptl.sub_layer_level_present_flag,
        sub_layer_profile_space: ptl.sub_layer_profile_space,
        sub_layer_tier_flag: ptl.sub_layer_tier_flag,
        sub_layer_profile_idc: ptl.sub_layer_profile_idc,
        sub_layer_profile_compatibility_flag: ptl.sub_layer_profile_compatibility_flag,
        sub_layer_progressive_source_flag: ptl.sub_layer_progressive_source_flag,
        sub_layer_interlaced_source_flag: ptl.sub_layer_interlaced_source_flag,
        sub_layer_non_packed_constraint_flag: ptl.sub_layer_non_packed_constraint_flag,
        sub_layer_frame_only_constraint_flag: ptl.sub_layer_frame_only_constraint_flag,
        sub_layer_max_12bit_constraint_flag: ptl.sub_layer_max_12bit_constraint_flag,
        sub_layer_max_10bit_constraint_flag: ptl.sub_layer_max_10bit_constraint_flag,
        sub_layer_max_8bit_constraint_flag: ptl.sub_layer_max_8bit_constraint_flag,
        sub_layer_max_422chroma_constraint_flag: ptl.sub_layer_max_422chroma_constraint_flag,
        sub_layer_max_420chroma_constraint_flag: ptl.sub_layer_max_420chroma_constraint_flag,
        sub_layer_max_monochrome_constraint_flag: ptl.sub_layer_max_monochrome_constraint_flag,
        sub_layer_intra_constraint_flag: ptl.sub_layer_intra_constraint_flag,
        sub_layer_one_picture_only_constraint_flag: ptl.sub_layer_one_picture_only_constraint_flag,
        sub_layer_lower_bit_rate_constraint_flag: ptl.sub_layer_lower_bit_rate_constraint_flag,
        sub_layer_max_14bit_constraint_flag: ptl.sub_layer_max_14bit_constraint_flag,
        sub_layer_inbld_flag: ptl.sub_layer_inbld_flag,
        sub_layer_level_idc,
    }
}

/// Mirrors the active SPS/PPS into `HevcParams` (owned copies; the cros types stay
/// in the parser's registry).
fn build_params(sps: &CrosSps, pps: &CrosPps) -> Result<HevcParams, ParseError> {
    // Checked display size (see `display_size`): the `read_ue` conformance
    // offsets are unbounded, so cros's unchecked rectangle must not be used.
    let (display_width, display_height) = display_size(
        u32::from(sps.pic_width_in_luma_samples),
        u32::from(sps.pic_height_in_luma_samples),
        sps.chroma_array_type,
        sps.conf_win_left_offset,
        sps.conf_win_right_offset,
        sps.conf_win_top_offset,
        sps.conf_win_bottom_offset,
    )?;
    let vps = sps.vps.as_ref().map(|vps| map_vps(vps));
    let sps_range_extension = sps.range_extension_flag.then(|| {
        let ext = &sps.range_extension;
        HevcSpsRangeExtension {
            transform_skip_rotation_enabled_flag: ext.transform_skip_rotation_enabled_flag,
            transform_skip_context_enabled_flag: ext.transform_skip_context_enabled_flag,
            implicit_rdpcm_enabled_flag: ext.implicit_rdpcm_enabled_flag,
            explicit_rdpcm_enabled_flag: ext.explicit_rdpcm_enabled_flag,
            extended_precision_processing_flag: ext.extended_precision_processing_flag,
            intra_smoothing_disabled_flag: ext.intra_smoothing_disabled_flag,
            high_precision_offsets_enabled_flag: ext.high_precision_offsets_enabled_flag,
            persistent_rice_adaptation_enabled_flag: ext.persistent_rice_adaptation_enabled_flag,
            cabac_bypass_alignment_enabled_flag: ext.cabac_bypass_alignment_enabled_flag,
        }
    });
    let sps_scc_extension = sps.scc_extension_flag.then(|| {
        let ext = &sps.scc_extension;
        HevcSpsSccExtension {
            curr_pic_ref_enabled_flag: ext.curr_pic_ref_enabled_flag,
            palette_mode_enabled_flag: ext.palette_mode_enabled_flag,
            palette_max_size: ext.palette_max_size,
            delta_palette_max_predictor_size: ext.delta_palette_max_predictor_size,
            palette_predictor_initializers_present_flag: ext
                .palette_predictor_initializers_present_flag,
            num_palette_predictor_initializer_minus1: ext.num_palette_predictor_initializer_minus1,
            palette_predictor_initializer: ext.palette_predictor_initializer,
            motion_vector_resolution_control_idc: ext.motion_vector_resolution_control_idc,
            intra_boundary_filtering_disabled_flag: ext.intra_boundary_filtering_disabled_flag,
        }
    });
    let pps_range_extension = pps.range_extension_flag.then(|| {
        let ext = &pps.range_extension;
        HevcPpsRangeExtension {
            log2_max_transform_skip_block_size_minus2: ext
                .log2_max_transform_skip_block_size_minus2,
            cross_component_prediction_enabled_flag: ext.cross_component_prediction_enabled_flag,
            chroma_qp_offset_list_enabled_flag: ext.chroma_qp_offset_list_enabled_flag,
            diff_cu_chroma_qp_offset_depth: ext.diff_cu_chroma_qp_offset_depth,
            chroma_qp_offset_list_len_minus1: ext.chroma_qp_offset_list_len_minus1,
            cb_qp_offset_list: ext.cb_qp_offset_list,
            cr_qp_offset_list: ext.cr_qp_offset_list,
            log2_sao_offset_scale_luma: ext.log2_sao_offset_scale_luma,
            log2_sao_offset_scale_chroma: ext.log2_sao_offset_scale_chroma,
        }
    });
    let pps_scc_extension = pps.scc_extension_flag.then(|| {
        let ext = &pps.scc_extension;
        HevcPpsSccExtension {
            curr_pic_ref_enabled_flag: ext.curr_pic_ref_enabled_flag,
            residual_adaptive_colour_transform_enabled_flag: ext
                .residual_adaptive_colour_transform_enabled_flag,
            slice_act_qp_offsets_present_flag: ext.slice_act_qp_offsets_present_flag,
            act_y_qp_offset_plus5: ext.act_y_qp_offset_plus5,
            act_cb_qp_offset_plus5: ext.act_cb_qp_offset_plus5,
            act_cr_qp_offset_plus3: ext.act_cr_qp_offset_plus3,
            palette_predictor_initializers_present_flag: ext
                .palette_predictor_initializers_present_flag,
            num_palette_predictor_initializers: ext.num_palette_predictor_initializers,
            monochrome_palette_flag: ext.monochrome_palette_flag,
            luma_bit_depth_entry_minus8: ext.luma_bit_depth_entry_minus8,
            chroma_bit_depth_entry_minus8: ext.chroma_bit_depth_entry_minus8,
            palette_predictor_initializer: ext.palette_predictor_initializer,
        }
    });
    Ok(HevcParams {
        vps,
        video_parameter_set_id: sps.video_parameter_set_id,
        sps_id: sps.seq_parameter_set_id,
        pps_id: pps.pic_parameter_set_id,
        max_sub_layers_minus1: sps.max_sub_layers_minus1,
        temporal_id_nesting_flag: sps.temporal_id_nesting_flag,
        profile_tier_level: map_profile_tier_level(&sps.profile_tier_level),
        chroma_format_idc: sps.chroma_format_idc,
        chroma_array_type: sps.chroma_array_type,
        separate_colour_plane_flag: sps.separate_colour_plane_flag,
        coded_width: u32::from(sps.pic_width_in_luma_samples),
        coded_height: u32::from(sps.pic_height_in_luma_samples),
        display_width,
        display_height,
        conformance_window_flag: sps.conformance_window_flag,
        conf_win_left_offset: sps.conf_win_left_offset,
        conf_win_right_offset: sps.conf_win_right_offset,
        conf_win_top_offset: sps.conf_win_top_offset,
        conf_win_bottom_offset: sps.conf_win_bottom_offset,
        bit_depth_luma_minus8: sps.bit_depth_luma_minus8,
        bit_depth_chroma_minus8: sps.bit_depth_chroma_minus8,
        log2_max_pic_order_cnt_lsb_minus4: sps.log2_max_pic_order_cnt_lsb_minus4,
        sub_layer_ordering_info_present_flag: sps.sub_layer_ordering_info_present_flag,
        max_dec_pic_buffering_minus1: sps.max_dec_pic_buffering_minus1,
        max_num_reorder_pics: sps.max_num_reorder_pics,
        max_latency_increase_plus1: sps.max_latency_increase_plus1,
        log2_min_luma_coding_block_size_minus3: sps.log2_min_luma_coding_block_size_minus3,
        log2_diff_max_min_luma_coding_block_size: sps.log2_diff_max_min_luma_coding_block_size,
        log2_min_luma_transform_block_size_minus2: sps.log2_min_luma_transform_block_size_minus2,
        log2_diff_max_min_luma_transform_block_size: sps
            .log2_diff_max_min_luma_transform_block_size,
        max_transform_hierarchy_depth_inter: sps.max_transform_hierarchy_depth_inter,
        max_transform_hierarchy_depth_intra: sps.max_transform_hierarchy_depth_intra,
        scaling_list_enabled_flag: sps.scaling_list_enabled_flag,
        scaling_list_data_present_flag: sps.scaling_list_data_present_flag,
        scaling_lists: map_scaling_lists(&sps.scaling_list),
        amp_enabled_flag: sps.amp_enabled_flag,
        sample_adaptive_offset_enabled_flag: sps.sample_adaptive_offset_enabled_flag,
        pcm_enabled_flag: sps.pcm_enabled_flag,
        pcm_sample_bit_depth_luma_minus1: sps.pcm_sample_bit_depth_luma_minus1,
        pcm_sample_bit_depth_chroma_minus1: sps.pcm_sample_bit_depth_chroma_minus1,
        log2_min_pcm_luma_coding_block_size_minus3: sps.log2_min_pcm_luma_coding_block_size_minus3,
        log2_diff_max_min_pcm_luma_coding_block_size: sps
            .log2_diff_max_min_pcm_luma_coding_block_size,
        pcm_loop_filter_disabled_flag: sps.pcm_loop_filter_disabled_flag,
        num_short_term_ref_pic_sets: sps.num_short_term_ref_pic_sets,
        short_term_ref_pic_sets: {
            let mut sets: Vec<HevcShortTermRefPicSet> = sps
                .short_term_ref_pic_set
                .iter()
                .take(usize::from(sps.num_short_term_ref_pic_sets))
                .map(map_rps)
                .collect();
            // Inter-predicted SPS sets reference the preceding SPS set
            // (`delta_idx_minus1` is slice-only syntax and reads 0 here):
            // reconstruct their per-reference flags against it.
            for index in 0..sets.len() {
                if !sets[index].inter_ref_pic_set_prediction_flag {
                    continue;
                }
                let ref_idx = index
                    .checked_sub(usize::from(sets[index].delta_idx_minus1) + 1)
                    .ok_or_else(|| {
                        ParseError::Malformed(
                            "HEVC SPS inter-predicted short-term RPS references a set \
                             before the first SPS set"
                                .into(),
                        )
                    })?;
                let reference = sets.get(ref_idx).cloned().ok_or_else(|| {
                    ParseError::Malformed(
                        "HEVC SPS inter-predicted short-term RPS references a missing \
                         SPS short-term set"
                            .into(),
                    )
                })?;
                reconstruct_inter_prediction_flags(&mut sets[index], &reference)?;
            }
            sets
        },
        long_term_ref_pics_present_flag: sps.long_term_ref_pics_present_flag,
        num_long_term_ref_pics_sps: sps.num_long_term_ref_pics_sps,
        lt_ref_pic_poc_lsb_sps: sps
            .lt_ref_pic_poc_lsb_sps
            .iter()
            .take(usize::from(sps.num_long_term_ref_pics_sps))
            .copied()
            .collect(),
        used_by_curr_pic_lt_sps_flag: sps
            .used_by_curr_pic_lt_sps_flag
            .iter()
            .take(usize::from(sps.num_long_term_ref_pics_sps))
            .copied()
            .collect(),
        temporal_mvp_enabled_flag: sps.temporal_mvp_enabled_flag,
        strong_intra_smoothing_enabled_flag: sps.strong_intra_smoothing_enabled_flag,
        vui: sps.vui_parameters_present_flag.then(|| {
            let vui = &sps.vui_parameters;
            HevcVuiParams {
                aspect_ratio_info_present_flag: vui.aspect_ratio_info_present_flag,
                aspect_ratio_idc: vui.aspect_ratio_idc,
                sar_width: vui.sar_width,
                sar_height: vui.sar_height,
                overscan_info_present_flag: vui.overscan_info_present_flag,
                overscan_appropriate_flag: vui.overscan_appropriate_flag,
                video_signal_type_present_flag: vui.video_signal_type_present_flag,
                video_format: vui.video_format,
                video_full_range_flag: vui.video_full_range_flag,
                colour_description_present_flag: vui.colour_description_present_flag,
                colour_primaries: vui.colour_primaries,
                transfer_characteristics: vui.transfer_characteristics,
                matrix_coeffs: vui.matrix_coeffs,
                chroma_loc_info_present_flag: vui.chroma_loc_info_present_flag,
                chroma_sample_loc_type_top_field: vui.chroma_sample_loc_type_top_field,
                chroma_sample_loc_type_bottom_field: vui.chroma_sample_loc_type_bottom_field,
                neutral_chroma_indication_flag: vui.neutral_chroma_indication_flag,
                field_seq_flag: vui.field_seq_flag,
                frame_field_info_present_flag: vui.frame_field_info_present_flag,
                default_display_window_flag: vui.default_display_window_flag,
                def_disp_win_left_offset: vui.def_disp_win_left_offset,
                def_disp_win_right_offset: vui.def_disp_win_right_offset,
                def_disp_win_top_offset: vui.def_disp_win_top_offset,
                def_disp_win_bottom_offset: vui.def_disp_win_bottom_offset,
                timing_info_present_flag: vui.timing_info_present_flag,
                num_units_in_tick: vui.num_units_in_tick,
                time_scale: vui.time_scale,
                poc_proportional_to_timing_flag: vui.poc_proportional_to_timing_flag,
                num_ticks_poc_diff_one_minus1: vui.num_ticks_poc_diff_one_minus1,
                hrd_parameters_present_flag: vui.hrd_parameters_present_flag,
                bitstream_restriction_flag: vui.bitstream_restriction_flag,
                tiles_fixed_structure_flag: vui.tiles_fixed_structure_flag,
                motion_vectors_over_pic_boundaries_flag: vui
                    .motion_vectors_over_pic_boundaries_flag,
                restricted_ref_pic_lists_flag: vui.restricted_ref_pic_lists_flag,
                min_spatial_segmentation_idc: vui.min_spatial_segmentation_idc,
                max_bytes_per_pic_denom: vui.max_bytes_per_pic_denom,
                max_bits_per_min_cu_denom: vui.max_bits_per_min_cu_denom,
                log2_max_mv_length_horizontal: vui.log2_max_mv_length_horizontal,
                log2_max_mv_length_vertical: vui.log2_max_mv_length_vertical,
            }
        }),
        extension_present_flag: sps.extension_present_flag,
        range_extension: sps_range_extension,
        scc_extension_flag: sps.scc_extension_flag,
        scc_extension: sps_scc_extension,
        dependent_slice_segments_enabled_flag: pps.dependent_slice_segments_enabled_flag,
        output_flag_present_flag: pps.output_flag_present_flag,
        num_extra_slice_header_bits: pps.num_extra_slice_header_bits,
        sign_data_hiding_enabled_flag: pps.sign_data_hiding_enabled_flag,
        cabac_init_present_flag: pps.cabac_init_present_flag,
        num_ref_idx_l0_default_active_minus1: pps.num_ref_idx_l0_default_active_minus1,
        num_ref_idx_l1_default_active_minus1: pps.num_ref_idx_l1_default_active_minus1,
        init_qp_minus26: pps.init_qp_minus26,
        constrained_intra_pred_flag: pps.constrained_intra_pred_flag,
        transform_skip_enabled_flag: pps.transform_skip_enabled_flag,
        cu_qp_delta_enabled_flag: pps.cu_qp_delta_enabled_flag,
        diff_cu_qp_delta_depth: pps.diff_cu_qp_delta_depth,
        cb_qp_offset: pps.cb_qp_offset,
        cr_qp_offset: pps.cr_qp_offset,
        slice_chroma_qp_offsets_present_flag: pps.slice_chroma_qp_offsets_present_flag,
        weighted_pred_flag: pps.weighted_pred_flag,
        weighted_bipred_flag: pps.weighted_bipred_flag,
        transquant_bypass_enabled_flag: pps.transquant_bypass_enabled_flag,
        tiles_enabled_flag: pps.tiles_enabled_flag,
        entropy_coding_sync_enabled_flag: pps.entropy_coding_sync_enabled_flag,
        num_tile_columns_minus1: pps.num_tile_columns_minus1,
        num_tile_rows_minus1: pps.num_tile_rows_minus1,
        uniform_spacing_flag: pps.uniform_spacing_flag,
        column_width_minus1: pps
            .column_width_minus1
            .iter()
            .take(usize::from(pps.num_tile_columns_minus1))
            .copied()
            .collect(),
        row_height_minus1: pps
            .row_height_minus1
            .iter()
            .take(usize::from(pps.num_tile_rows_minus1))
            .copied()
            .collect(),
        loop_filter_across_tiles_enabled_flag: pps.loop_filter_across_tiles_enabled_flag,
        loop_filter_across_slices_enabled_flag: pps.loop_filter_across_slices_enabled_flag,
        deblocking_filter_control_present_flag: pps.deblocking_filter_control_present_flag,
        deblocking_filter_override_enabled_flag: pps.deblocking_filter_override_enabled_flag,
        deblocking_filter_disabled_flag: pps.deblocking_filter_disabled_flag,
        beta_offset_div2: pps.beta_offset_div2,
        tc_offset_div2: pps.tc_offset_div2,
        pps_scaling_list_data_present_flag: pps.scaling_list_data_present_flag,
        pps_scaling_lists: map_scaling_lists(&pps.scaling_list),
        lists_modification_present_flag: pps.lists_modification_present_flag,
        log2_parallel_merge_level_minus2: pps.log2_parallel_merge_level_minus2,
        slice_segment_header_extension_present_flag: pps
            .slice_segment_header_extension_present_flag,
        pps_extension_present_flag: pps.extension_present_flag,
        pps_range_extension,
        pps_scc_extension_flag: pps.scc_extension_flag,
        pps_scc_extension,
    })
}

fn map_vps(vps: &CrosVps) -> HevcVpsParams {
    HevcVpsParams {
        video_parameter_set_id: vps.video_parameter_set_id,
        max_layers_minus1: vps.max_layers_minus1,
        max_sub_layers_minus1: vps.max_sub_layers_minus1,
        temporal_id_nesting_flag: vps.temporal_id_nesting_flag,
        profile_tier_level: map_profile_tier_level(&vps.profile_tier_level),
        sub_layer_ordering_info_present_flag: vps.sub_layer_ordering_info_present_flag,
        max_dec_pic_buffering_minus1: vps.max_dec_pic_buffering_minus1,
        max_num_reorder_pics: vps.max_num_reorder_pics,
        max_latency_increase_plus1: vps.max_latency_increase_plus1,
        max_layer_id: vps.max_layer_id,
    }
}

#[cfg(test)]
#[path = "hevc_tests.rs"]
mod tests;

#[cfg(test)]
mod span_validation_tests {
    use super::*;
    use crate::latency_bench::HEVC_CLIP;

    #[test]
    fn consecutive_start_codes_and_empty_nals_never_panic_or_enter_spans() {
        let mut parser = HevcParser::new();
        for empty_au in [
            &[0, 0, 1, 0, 0, 1][..],
            &[0, 0, 0, 1, 0, 0, 1][..],
            &[0, 0, 1, 0, 0, 0, 1][..],
            &[0, 0, 1, 0, 0, 0][..],
            &[0, 0, 1, 0, 0, 1, 0, 0, 1][..],
        ] {
            let mut spans = Vec::new();
            prevalidate_into(empty_au, &mut spans).expect("empty spans are skipped");
            assert!(
                spans.is_empty(),
                "empty NAL spans must not be recorded: {empty_au:?}"
            );
            assert_eq!(
                parser.parse_access_unit(empty_au),
                Err(ParseError::NoVclNal),
                "empty-only AU must return NoVclNal without panicking: {empty_au:?}"
            );
        }

        // Consecutive start codes ahead of a real HEVC IDR access unit previously pushed a
        // zero-length span, read `00 00` from the next start code as a TrailN header, and
        // aborted inside cros-codecs on `data[2..]`.
        let clip = crate::mp4::read(HEVC_CLIP).unwrap();
        let mut prefixed = vec![0, 0, 1, 0, 0, 1];
        prefixed.extend_from_slice(&clip.samples[0]);
        let info = parser
            .parse_access_unit(&prefixed)
            .expect("empty leading NAL span is skipped before valid AU");
        assert!(info.is_idr);
        assert_eq!(info.poc, 0);

        let mut prefixed_4byte = vec![0, 0, 1, 0, 0, 0, 1];
        prefixed_4byte.extend_from_slice(&clip.samples[0]);
        let info = parser
            .parse_access_unit(&prefixed_4byte)
            .expect("zero-padded empty span is skipped before valid AU");
        assert!(info.is_idr);
        assert_eq!(info.poc, 0);
    }

    #[test]
    fn one_byte_truncated_nals_between_or_after_start_codes_are_rejected() {
        let mut parser = HevcParser::new();
        for malformed in [
            // Empty span followed by 1-byte truncated NAL.
            &[0, 0, 1, 0, 0, 1, 0x02][..],
            // 1-byte NAL followed immediately by another start code and valid header bytes.
            &[0, 0, 1, 0x02, 0, 0, 1, 0x28, 0x01, 0xAA][..],
            // 2 bytes whose trailing zero is stripped by Annex-B trimming, leaving < 2 bytes.
            &[0, 0, 1, 0x40, 0x00, 0, 0, 1, 0x28, 0x01, 0xAA][..],
            &[0, 0, 0, 1, 0x02, 0x00][..],
        ] {
            assert!(
                matches!(
                    parser.parse_access_unit(malformed),
                    Err(ParseError::Malformed(_))
                ),
                "truncated <2-byte NAL must return Malformed: {malformed:?}"
            );
        }
    }
}
