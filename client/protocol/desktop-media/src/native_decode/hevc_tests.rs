//! Unit tests for the Phase 1 HEVC bitstream parser (`native_decode/hevc.rs`).

use super::*;
use crate::latency_bench::HEVC_CLIP;

// The bundled HEVC clip (1920x1080, 24 pictures): AU0 carries VPS/SPS/PPS/SEI
// plus an IDR_N_LP slice, every later AU is one TRAIL_R slice. The first SPS's
// profile/level/size/tier are printed by the test below (run --nocapture);
// they are asserted, not assumed blindly, when they change.
#[test]
fn every_hevc_clip_access_unit_parses_with_strictly_increasing_poc() {
    let clip = crate::mp4::read(HEVC_CLIP).unwrap();
    assert_eq!(clip.codec, crate::mp4::Codec::Hevc);
    assert_eq!(clip.samples.len(), 24);
    let mut parser = HevcParser::new();
    let mut pocs = Vec::new();
    let mut first_params: Option<HevcParams> = None;
    for (index, au) in clip.samples.iter().enumerate() {
        let info = parser
            .parse_access_unit(au)
            .unwrap_or_else(|e| panic!("AU {index}: {e}"));
        if index == 0 {
            let ptl = &info.params.profile_tier_level;
            eprintln!(
                "HEVC clip AU0: profile {} level {} tier {} coded {}x{} display {}x{} \
                 bit_depth_minus8 {}/{} chroma {} log2_max_poc_lsb_minus4 {} \
                 max_dec_pic_buffering_minus1 {:?} nal {} slice_type {:?} temporal_id_plus1 {} rps_deltas {:?}",
                ptl.general_profile_idc,
                ptl.general_level_idc,
                ptl.general_tier_flag,
                info.params.coded_width,
                info.params.coded_height,
                info.params.display_width,
                info.params.display_height,
                info.params.bit_depth_luma_minus8,
                info.params.bit_depth_chroma_minus8,
                info.params.chroma_format_idc,
                info.params.log2_max_pic_order_cnt_lsb_minus4,
                info.params.max_dec_pic_buffering_minus1,
                info.nal_unit_type,
                info.slice_type,
                info.temporal_id_plus1,
                info.short_term_ref_poc_deltas,
            );
            // The clip's first SPS, pinned: Main profile, level 4.1, tier 0,
            // 8-bit 4:2:0, MaxPicOrderCntLsb = 2^(4+4) = 256.
            assert_eq!(ptl.general_profile_idc, 1, "AU0: Main profile");
            assert_eq!(ptl.general_level_idc, 123, "AU0: level 4.1");
            assert!(!ptl.general_tier_flag, "AU0: tier 0");
            assert_eq!(info.params.bit_depth_luma_minus8, 0, "AU0: 8-bit luma");
            assert_eq!(info.params.bit_depth_chroma_minus8, 0, "AU0: 8-bit chroma");
            assert_eq!(info.params.chroma_format_idc, 1, "AU0: 4:2:0");
            assert_eq!(info.params.log2_max_pic_order_cnt_lsb_minus4, 4, "AU0");
            first_params = Some(info.params.clone());
        } else {
            assert_eq!(
                info.params,
                *first_params.as_ref().expect("AU0 params recorded"),
                "AU {index}: parameter sets stay constant across this clip"
            );
        }
        assert_eq!(info.codec, Codec::Hevc, "AU {index}");
        assert_eq!(
            (info.params.display_width, info.params.display_height),
            (1920, 1080),
            "AU {index}"
        );
        assert!(
            info.params.coded_width >= info.params.display_width
                && info.params.coded_height >= info.params.display_height,
            "AU {index}: coded size covers the display size"
        );
        assert_eq!(
            info.is_idr,
            index == 0,
            "AU {index}: only the first picture is an IDR"
        );
        assert_eq!(
            info.nal_unit_type,
            if index == 0 { 20 } else { 1 },
            "AU {index}: IDR_N_LP then TRAIL_R (mp4.rs clip layout)"
        );
        assert!(info.is_reference, "AU {index}: IDR/TRAIL_R are references");
        assert_eq!(info.slices.len(), 1, "AU {index}: one slice segment");
        for slice in &info.slices {
            assert!(
                slice.nal_range.start < slice.nal_range.end,
                "AU {index} slice range"
            );
            assert!(
                slice.nal_range.end <= au.len(),
                "AU {index} slice range inside the AU"
            );
            // The range starts at the NAL header byte: type in bits 1..7.
            assert_eq!(
                (au[slice.nal_range.start] >> 1) & 0x3F,
                info.nal_unit_type,
                "AU {index} slice range starts at its NAL header"
            );
            assert_eq!(slice.segment_address, 0, "AU {index} first CTB");
            assert!(slice.first_slice_segment_in_pic_flag, "AU {index}");
        }
        pocs.push(info.poc);
    }
    eprintln!("HEVC clip POC sequence (decoding order): {pocs:?}");
    assert_eq!(pocs.first(), Some(&0), "POC sequence {pocs:?}");
    // This low-delay clip codes in output order at POC step 1: the derived
    // sequence is exactly 0..24 (strictly increasing, no wrap at 256).
    assert_eq!(
        pocs,
        (0..24).collect::<Vec<i32>>(),
        "POC sequence in decoding order"
    );
}

/// Slice-signalled RPS accounting: the parser mirrors cros's measured
/// `st_rps_bits` and derives the referenced-set delta count, so the D3D12VA
/// builder can fill `wNumBitsForShortTermRPSInSlice` /
/// `ucNumDeltaPocsOfRefRpsIdx` instead of refusing. For explicit sets the
/// measured bit count is cross-checked against an independent Exp-Golomb
/// recount from the resolved set (the measured count stays authoritative
/// for inter-predicted sets, whose mirror flags the parser reconstructs
/// separately, so only its referenced-set derivation is checked here).
#[test]
fn slice_signalled_rps_fields_match_the_clip_syntax() {
    fn ue_bits(value: u32) -> u32 {
        2 * (32 - (value + 1).leading_zeros()) - 1
    }
    fn explicit_rps_bits(info: &HevcPictureInfo) -> u32 {
        let set = &info.short_term_ref_pic_set;
        // cros reads `inter_ref_pic_set_prediction_flag` only when
        // `st_rps_idx != 0`, and for a slice `st_rps_idx` is the SPS
        // short_term_ref_pic_set count.
        let mut bits = u32::from(info.params.num_short_term_ref_pic_sets > 0)
            + ue_bits(u32::from(set.num_negative_pics))
            + ue_bits(u32::from(set.num_positive_pics));
        let mut prev = 0i32;
        for &delta in &set.delta_poc_s0 {
            bits += ue_bits((prev - delta - 1) as u32) + 1;
            prev = delta;
        }
        let mut prev = 0i32;
        for &delta in &set.delta_poc_s1 {
            bits += ue_bits((delta - prev - 1) as u32) + 1;
            prev = delta;
        }
        bits
    }

    let clip = crate::mp4::read(HEVC_CLIP).unwrap();
    let mut parser = HevcParser::new();
    let mut slice_signalled = 0usize;
    for (index, au) in clip.samples.iter().enumerate() {
        let info = parser
            .parse_access_unit(au)
            .unwrap_or_else(|e| panic!("AU {index}: {e}"));
        if info.is_idr || info.short_term_ref_pic_set_sps_flag {
            assert_eq!(info.slice_rps_bit_length, None, "AU {index}");
            assert_eq!(info.slice_rps_ref_delta_count, None, "AU {index}");
            continue;
        }
        slice_signalled += 1;
        let bits = info
            .slice_rps_bit_length
            .unwrap_or_else(|| panic!("AU {index}: slice RPS bit length present"));
        assert!(bits > 0, "AU {index}: slice RPS consumes bits");
        let set = &info.short_term_ref_pic_set;
        if set.inter_ref_pic_set_prediction_flag {
            let ref_idx = usize::from(info.curr_rps_idx)
                .checked_sub(usize::from(set.delta_idx_minus1) + 1)
                .expect("AU: referenced RPS index in range");
            let expected = info.params.short_term_ref_pic_sets[ref_idx].num_delta_pocs;
            assert_eq!(
                info.slice_rps_ref_delta_count,
                Some(expected),
                "AU {index}: referenced SPS set's delta count"
            );
        } else {
            assert_eq!(
                info.slice_rps_ref_delta_count,
                Some(0),
                "AU {index}: explicit set carries no referenced count"
            );
            assert_eq!(
                bits,
                explicit_rps_bits(&info),
                "AU {index}: cros measured bits match the Exp-Golomb recount"
            );
        }
        if index == 1 {
            eprintln!(
                "HEVC clip AU1 slice RPS: bits={bits} ref_delta={:?} inter={} \
                 curr_rps_idx={} delta_idx_minus1={} sps_sets={}",
                info.slice_rps_ref_delta_count,
                set.inter_ref_pic_set_prediction_flag,
                info.curr_rps_idx,
                set.delta_idx_minus1,
                info.params.num_short_term_ref_pic_sets,
            );
            assert_eq!(bits, 6, "AU1: ue(1) + ue(0) + ue(0) + 1 used bit");
            assert_eq!(info.slice_rps_ref_delta_count, Some(0));
        }
    }
    assert!(
        slice_signalled > 0,
        "the clip signals its RPS in slice headers (AU1 on)"
    );
}

/// cros-codecs discards the inter-predicted `used_by_curr_pic_flag` /
/// `use_delta_flag` bits while resolving deltas, so the parser
/// reconstructs them against the referenced set. Synthetic pair
/// (hand-derived): referenced S0 [-1,-4] / S1 [2] shifted by deltaRps +1
/// sends -1->0 (dropped by the derivation), -4->-3, 2->3, and the self
/// entry to +1; signalling used [0,1,0,0] / use_delta [0,1,1,0] over
/// positions (S0, S0, S1, self) therefore derives S0 [-3] used and
/// S1 [3] unused — and the zero-crossing entry, whose signalled bits the
/// resolved deltas cannot distinguish, reconstructs as unused.
#[test]
fn inter_predicted_rps_flags_reconstruct_from_resolved_deltas() {
    let reference = HevcShortTermRefPicSet {
        num_negative_pics: 2,
        num_positive_pics: 1,
        used_by_curr_pic_s0: vec![true, true],
        used_by_curr_pic_s1: vec![false],
        delta_poc_s0: vec![-1, -4],
        delta_poc_s1: vec![2],
        num_delta_pocs: 3,
        ..Default::default()
    };
    let mut derived = HevcShortTermRefPicSet {
        inter_ref_pic_set_prediction_flag: true,
        delta_rps_sign: false,
        abs_delta_rps_minus1: 0,
        num_negative_pics: 1,
        num_positive_pics: 1,
        used_by_curr_pic_s0: vec![true],
        used_by_curr_pic_s1: vec![false],
        delta_poc_s0: vec![-3],
        delta_poc_s1: vec![3],
        num_delta_pocs: 2,
        ..Default::default()
    };
    reconstruct_inter_prediction_flags(&mut derived, &reference).unwrap();
    assert_eq!(derived.used_by_curr_pic_flag, [false, true, false, false]);
    assert_eq!(derived.use_delta_flag, [false, true, true, false]);

    // A derived entry no referenced entry shifts to cannot be inverted.
    let mut bogus = derived.clone();
    bogus.delta_poc_s1 = vec![4];
    bogus.used_by_curr_pic_flag.clear();
    bogus.use_delta_flag.clear();
    assert!(
        matches!(
            reconstruct_inter_prediction_flags(&mut bogus, &reference),
            Err(ParseError::Malformed(_))
        ),
        "a derived delta outside the shifted referenced set refuses"
    );

    // Explicit sets keep empty mirror flags.
    let mut explicit = reference.clone();
    reconstruct_inter_prediction_flags(&mut explicit, &reference).unwrap();
    assert!(explicit.used_by_curr_pic_flag.is_empty());
    assert!(explicit.use_delta_flag.is_empty());
}

/// Bounded deterministic prefix-length sampler for the truncation fuzz
/// below: every length up to 4096 (parameter sets and NAL headers are
/// exhausted there), then every 61st length, ±3 around every Annex-B
/// start-code offset, and the last 64 lengths. Deduplicated and sorted.
///
/// Sampling is sound for the "no truncated prefix panics" invariant: the
/// parser is deterministic, and a panic class (indexing past a truncated
/// header, an unbounded count walking off an array) triggers across a
/// *range* of lengths rather than at one magic byte, while every
/// structural boundary — short prefixes, each NAL start, the tail — is
/// still sampled exactly. The previous every-length loop parsed
/// Σlen ≈ 4.5 GB for this ~95 KB AU (fresh parser per byte, O(n²)) and
/// timed out the 60 s gate.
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

// Sampled prefix lengths of AU0 (see `sampled_prefix_lengths`): Ok or Err
// are both fine, a panic is not. The parser state is rebuilt per prefix
// because a truncated stream legitimately desynchronises it. Completion
// is the assertion: with the workspace's panic=abort the test binary
// aborts on any cros panic.
#[test]
fn no_prefix_of_the_first_hevc_access_unit_panics() {
    let clip = crate::mp4::read(HEVC_CLIP).unwrap();
    let au = &clip.samples[0];
    let lengths = sampled_prefix_lengths(au);
    assert!(
        lengths.len() > au.len() / 100,
        "sampler must keep a reasonable fraction ({} of {})",
        lengths.len(),
        au.len() + 1
    );
    eprintln!(
        "HEVC AU0 prefix fuzz: {} of {} prefixes sampled",
        lengths.len(),
        au.len() + 1
    );
    for len in lengths {
        let mut parser = HevcParser::new();
        let _ = parser.parse_access_unit(&au[..len]);
    }
}

#[test]
fn a_nal_shorter_than_its_header_is_an_error_not_the_cros_panic() {
    let mut parser = HevcParser::new();
    // One-byte TRAIL_R payload: header byte only, no second header byte.
    let au = [0, 0, 0, 1, 1 << 1];
    assert!(
        matches!(parser.parse_access_unit(&au), Err(ParseError::Malformed(_))),
        "short slice NAL must be a ParseError, not data[hdr_len..]"
    );
    // Same for a one-byte VPS payload after a valid start code.
    let au = [0, 0, 0, 1, 32 << 1];
    assert!(matches!(
        parser.parse_access_unit(&au),
        Err(ParseError::Malformed(_))
    ));
}

#[test]
fn an_out_of_range_sub_layer_count_is_rejected_before_the_parser_indexes_it() {
    let mut parser = HevcParser::new();
    // SPS RBSP first byte 0x0E: vps id 0, max_sub_layers_minus1 = 7, nesting 0.
    // cros would index its 6-entry sub-layer arrays at 6; the guard refuses.
    let au = [0, 0, 0, 1, 33 << 1, 0x01, 0x0E, 0xFF, 0xFF, 0xFF, 0xFF];
    assert!(matches!(
        parser.parse_access_unit(&au),
        Err(ParseError::Malformed(_))
    ));
    // VPS RBSP: id/flags/max_layers in byte 0, max_sub_layers_minus1=7 in byte 1.
    let au = [0, 0, 0, 1, 32 << 1, 0x01, 0x00, 0x0E, 0xFF, 0xFF];
    assert!(matches!(
        parser.parse_access_unit(&au),
        Err(ParseError::Malformed(_))
    ));
}

/// Builds a one-NAL PPS access unit signalling `tiles` with the given tile counts
/// (the PPS syntax prefix the pre-scan walks; trailing fields are absent, so cros
/// itself would reject the unit — what is asserted is only whether the pre-scan's
/// tile guard fires first and names the tile arrays).
fn pps_au(columns_minus1: u32, rows_minus1: u32, tiles_enabled: bool) -> Vec<u8> {
    fn ue(bits: &mut Vec<bool>, value: u32) {
        let code_num = value + 1;
        let leading_zeros = 31 - code_num.leading_zeros();
        for _ in 0..leading_zeros {
            bits.push(false);
        }
        for shift in (0..=leading_zeros).rev() {
            bits.push((code_num >> shift) & 1 == 1);
        }
    }
    fn bit(bits: &mut Vec<bool>, value: bool) {
        bits.push(value);
    }
    let mut bits = Vec::new();
    ue(&mut bits, 0); // pic_parameter_set_id
    ue(&mut bits, 0); // seq_parameter_set_id
    bit(&mut bits, false); // dependent_slice_segments_enabled_flag
    bit(&mut bits, false); // output_flag_present_flag
    for _ in 0..3 {
        bit(&mut bits, false); // num_extra_slice_header_bits
    }
    bit(&mut bits, false); // sign_data_hiding_enabled_flag
    bit(&mut bits, false); // cabac_init_present_flag
    ue(&mut bits, 0); // num_ref_idx_l0_default_active_minus1
    ue(&mut bits, 0); // num_ref_idx_l1_default_active_minus1
    ue(&mut bits, 0); // init_qp_minus26 (se)
    bit(&mut bits, false); // constrained_intra_pred_flag
    bit(&mut bits, false); // transform_skip_enabled_flag
    bit(&mut bits, false); // cu_qp_delta_enabled_flag
    ue(&mut bits, 0); // cb_qp_offset (se)
    ue(&mut bits, 0); // cr_qp_offset (se)
    bit(&mut bits, false); // slice_chroma_qp_offsets_present_flag
    bit(&mut bits, false); // weighted_pred_flag
    bit(&mut bits, false); // weighted_bipred_flag
    bit(&mut bits, false); // transquant_bypass_enabled_flag
    bit(&mut bits, tiles_enabled);
    bit(&mut bits, false); // entropy_coding_sync_enabled_flag
    if tiles_enabled {
        ue(&mut bits, columns_minus1);
        ue(&mut bits, rows_minus1);
    }
    let mut packed = vec![0u8; bits.len().div_ceil(8)];
    for (index, &value) in bits.iter().enumerate() {
        if value {
            packed[index / 8] |= 1 << (7 - (index % 8));
        }
    }
    let mut au = vec![0, 0, 0, 1, 34 << 1, 0x01]; // PPS_NUT
    au.extend(packed);
    // RBSP trailing bits (stop bit + alignment), as every real PPS carries: without
    // them a final all-zero packed byte is Annex-B trailing zeros and the framing
    // scan strips it out from under the tile fields.
    au.push(0x80);
    au
}

#[test]
fn pps_tile_counts_beyond_the_parser_arrays_are_rejected_before_it_indexes_them() {
    let parse = |au: &[u8]| HevcParser::new().parse_access_unit(au);
    // 19 tile columns indexes column_width_minus1[19] in cros's [19] array.
    match parse(&pps_au(19, 0, true)) {
        Err(ParseError::Malformed(message)) => {
            assert!(message.contains("tile"), "named guard: {message}");
        }
        other => panic!("19 tile columns must be refused by the guard, got {other:?}"),
    }
    // 21 tile rows likewise indexes row_height_minus1[21] in cros's [21] array.
    match parse(&pps_au(0, 21, true)) {
        Err(ParseError::Malformed(message)) => {
            assert!(message.contains("tile"), "named guard: {message}");
        }
        other => panic!("21 tile rows must be refused by the guard, got {other:?}"),
    }
    // The boundary counts (18/20) pass the guard; the truncated PPS then fails
    // inside cros for an unrelated reason (no SPS registered), not at a tile array.
    for (columns, rows) in [(18, 20), (18, 0), (0, 20)] {
        match parse(&pps_au(columns, rows, true)) {
            Err(ParseError::Malformed(message)) => {
                assert!(
                    !message.contains("tile"),
                    "boundary {columns}/{rows} passes the tile guard: {message}"
                );
            }
            other => panic!("boundary {columns}/{rows} must reach the parser, got {other:?}"),
        }
    }
    // Tiles disabled: no tile fields follow, so nothing is guarded.
    match parse(&pps_au(19, 21, false)) {
        Err(ParseError::Malformed(message)) => {
            assert!(
                !message.contains("tile"),
                "tiles-disabled PPS is not tile-guarded: {message}"
            );
        }
        other => panic!("tiles-disabled PPS must reach the parser, got {other:?}"),
    }
}

#[test]
fn a_slice_without_parameter_sets_is_missing_parameter_sets() {
    let clip = crate::mp4::read(HEVC_CLIP).unwrap();
    let mut parser = HevcParser::new();
    // Samples[1] is a bare TRAIL_R slice with no VPS/SPS/PPS.
    assert_eq!(
        parser.parse_access_unit(&clip.samples[1]),
        Err(ParseError::MissingParameterSets)
    );
}

#[test]
fn an_idr_reanchors_poc_state() {
    let clip = crate::mp4::read(HEVC_CLIP).unwrap();
    let mut parser = HevcParser::new();
    let mut last_poc = i32::MIN;
    for au in &clip.samples {
        last_poc = parser.parse_access_unit(au).expect("clip AU parses").poc;
    }
    assert!(last_poc > 0, "clip advanced the POC state to {last_poc}");
    // Re-feeding AU0 (same SPS id, so this exercises the IDR re-anchor; the
    // sps-id-change path resets via HevcPocState::reset in active_params,
    // unit-tested in poc.rs) returns POC 0 again rather than continuing.
    let info = parser
        .parse_access_unit(&clip.samples[0])
        .expect("AU0 reparse parses");
    assert!(info.is_idr);
    assert_eq!(info.poc, 0);
}

#[test]
fn conformance_crops_are_checked_not_subtracted_unchecked() {
    // Valid cropped window, 4:2:0 units (2, 2): 1920-2*(1+2) x 1088-2*(3+4).
    assert_eq!(display_size(1920, 1088, 1, 1, 2, 3, 4), Ok((1914, 1074)));
    assert_eq!(display_size(1920, 1080, 1, 0, 0, 0, 0), Ok((1920, 1080)));
    // Monochrome/separate units (1, 1).
    assert_eq!(display_size(100, 100, 0, 10, 10, 5, 5), Ok((80, 90)));
    // Oversize offsets on any side refuse with a typed error.
    for (left, right, top, bottom) in [
        (2000, 0, 0, 0),
        (0, 2000, 0, 0),
        (0, 0, 2000, 0),
        (0, 0, 0, 2000),
    ] {
        assert!(
            matches!(
                display_size(1920, 1080, 1, left, right, top, bottom),
                Err(ParseError::Malformed(_))
            ),
            "oversize offsets {left}/{right}/{top}/{bottom} must refuse"
        );
    }
    // Absurd (overflow-sized) offsets refuse instead of wrapping.
    assert!(matches!(
        display_size(1920, 1080, 1, 0, u32::MAX, 0, 0),
        Err(ParseError::Malformed(_))
    ));
    // A crop consuming the whole picture refuses (zero display).
    assert!(matches!(
        display_size(100, 100, 1, 25, 25, 0, 0),
        Err(ParseError::Malformed(_))
    ));
    // Unknown chroma array type refuses.
    assert!(matches!(
        display_size(100, 100, 5, 0, 0, 0, 0),
        Err(ParseError::Malformed(_))
    ));
}

/// The bench clip's slice segments signal tile/WPP entry points: the parser
/// mirrors the raw `entry_point_offset_minus1` values per slice segment and
/// derives the cumulative byte positions relative to the slice data start
/// (prefix sums of minus1 + 1), so a VA-API subsets buffer and a monotonicity
/// check both have grounded inputs. Regression for VA-API HEVC refusing these
/// tiled streams wholesale.
#[test]
fn clip_slices_carry_entry_point_offsets() {
    let clip = crate::mp4::read(HEVC_CLIP).unwrap();
    let mut parser = HevcParser::new();
    for (index, au) in clip.samples.iter().enumerate().take(2) {
        let info = parser.parse_access_unit(au).expect("clip AU parses");
        assert!(
            info.params.tiles_enabled_flag || info.params.entropy_coding_sync_enabled_flag,
            "AU{index} signals tiles or WPP sync"
        );
        assert_eq!(info.slices.len(), 1, "AU{index} is one slice segment");
        let slice = &info.slices[0];
        assert!(
            !slice.entry_point_offsets.is_empty(),
            "AU{index} entry points are present"
        );
        assert_eq!(
            slice.entry_point_offset_minus1.len(),
            slice.entry_point_offsets.len(),
            "AU{index}: raw and cumulative forms agree in length"
        );
        if index == 0 {
            assert_eq!(
                slice.entry_point_offset_minus1.len() as u32,
                info.num_entry_point_offsets,
                "the pic-wide count is the first segment's count"
            );
            assert_eq!(
                slice.entry_point_offset_minus1, info.entry_point_offset_minus1,
                "the pic-wide minus-1 values are the first segment's"
            );
        }
        // Cumulative derivation: each step adds that subset's size.
        let mut total = 0u32;
        for (position, (&minus1, &offset)) in slice
            .entry_point_offset_minus1
            .iter()
            .zip(slice.entry_point_offsets.iter())
            .enumerate()
        {
            total += minus1 + 1;
            assert_eq!(
                offset, total,
                "AU{index} offset {position} is the prefix sum"
            );
            if position > 0 {
                assert!(
                    offset > slice.entry_point_offsets[position - 1],
                    "AU{index} offsets strictly increase at {position}"
                );
            }
        }
        // The last subset still starts inside this segment's NAL payload.
        let nal_len = slice.nal_range.end - slice.nal_range.start;
        assert!(
            (*slice.entry_point_offsets.last().unwrap() as usize) < nal_len,
            "AU{index} last entry point starts inside the NAL ({nal_len} bytes)"
        );
    }
}

#[test]
fn slice_pps_id_mini_walk_reads_the_clip_slices() {
    let clip = crate::mp4::read(HEVC_CLIP).unwrap();
    let mut parser = HevcParser::new();
    let first = parser.parse_access_unit(&clip.samples[0]).unwrap();
    let first_payload = &clip.samples[0][first.slices[0].nal_range.clone()];
    assert_eq!(
        slice_first_and_pps_id(first_payload, first.is_irap),
        Some((true, u32::from(first.params.pps_id))),
        "AU0 IDR slice: first bit, IRAP bit, ue pps id"
    );
    assert!(
        !slice_uses_long_term_sps(
            &parser.cros,
            slice_first_and_pps_id(first_payload, first.is_irap)
        ),
        "the clip SPS signals no long-term pictures"
    );
    let second = parser.parse_access_unit(&clip.samples[1]).unwrap();
    let second_payload = &clip.samples[1][second.slices[0].nal_range.clone()];
    assert_eq!(
        slice_first_and_pps_id(second_payload, second.is_irap),
        Some((true, u32::from(second.params.pps_id))),
        "AU1 trail slice: first bit, ue pps id (no IRAP bit)"
    );
    assert!(
        !slice_uses_long_term_sps(
            &parser.cros,
            slice_first_and_pps_id(second_payload, second.is_irap)
        ),
        "AU1 also resolves against the clip's non-long-term SPS"
    );
    assert_eq!(
        slice_first_and_pps_id(&[0, 1], false),
        None,
        "truncated RBSP passes through"
    );
}

/// The long-term count walk mirrors cros's slice-header prefix: an
/// SPS-flagged RPS reaches the counts directly, a slice-signalled
/// explicit RPS and an inter-predicted one are walked bit-exactly, and a
/// dependent segment signals no long-term syntax at all (total 0).
#[test]
fn slice_long_term_walk_counts_entries_before_cros() {
    fn push_ue(bits: &mut Vec<bool>, value: u32) {
        let code = value + 1;
        let zeros = (32 - code.leading_zeros()) as usize - 1;
        bits.extend(vec![false; zeros]);
        for shift in (0..=zeros).rev() {
            bits.push((code >> shift) & 1 == 1);
        }
    }
    fn lt_sps() -> CrosSps {
        CrosSps {
            long_term_ref_pics_present_flag: true,
            num_long_term_ref_pics_sps: 2,
            pic_size_in_ctbs_y: 1,
            ..Default::default()
        }
    }
    // Common head: first segment, pps 0, slice_type ue(1), poc_lsb 4 bits.
    let head = |bits: &mut Vec<bool>| {
        bits.push(true);
        push_ue(bits, 0);
        push_ue(bits, 1);
        bits.extend([false; 4]);
    };

    // SPS-flagged RPS (no SPS sets, so no index bits): ue(2) + ue(15) = 17
    // entries — past cros's [16] arrays — and ue(2) + ue(1) = 3 under it.
    let mut bits = Vec::new();
    head(&mut bits);
    bits.push(true);
    push_ue(&mut bits, 2);
    push_ue(&mut bits, 15);
    let payload = pack_nal([0x02, 0x01], &bits);
    assert_eq!(
        slice_long_term_total(&payload, false, &lt_sps(), false, 0, false),
        Some(17),
        "SPS-flagged slice total counts past the [16] guard"
    );
    let mut bits = Vec::new();
    head(&mut bits);
    bits.push(true);
    push_ue(&mut bits, 2);
    push_ue(&mut bits, 1);
    let payload = pack_nal([0x02, 0x01], &bits);
    assert_eq!(
        slice_long_term_total(&payload, false, &lt_sps(), false, 0, false),
        Some(3)
    );

    // Slice-signalled explicit RPS: num_neg ue(1) + entry ue(0)/used,
    // num_pos ue(0), then ue(1) + ue(1) = 2 long-term entries.
    let mut bits = Vec::new();
    head(&mut bits);
    bits.push(false);
    push_ue(&mut bits, 1);
    push_ue(&mut bits, 0);
    push_ue(&mut bits, 0);
    bits.push(true);
    push_ue(&mut bits, 1);
    push_ue(&mut bits, 1);
    let payload = pack_nal([0x02, 0x01], &bits);
    assert_eq!(
        slice_long_term_total(&payload, false, &lt_sps(), false, 0, false),
        Some(2),
        "explicit slice RPS walk lands on the long-term counts"
    );

    // Slice-signalled inter-predicted RPS against SPS set 0
    // (`num_delta_pocs = 1`): inter bit, ue(delta_idx 0), sign, ue(abs 0),
    // positions used [0, 1] (one use_delta bit), then ue(16) + ue(1) = 17.
    let mut sps = lt_sps();
    sps.num_short_term_ref_pic_sets = 1;
    sps.short_term_ref_pic_set = vec![cros_codecs::codec::h265::parser::ShortTermRefPicSet {
        num_delta_pocs: 1,
        ..Default::default()
    }];
    let mut bits = Vec::new();
    head(&mut bits);
    bits.push(false);
    bits.push(true);
    push_ue(&mut bits, 0);
    bits.push(false);
    push_ue(&mut bits, 0);
    bits.extend([false, true, true]);
    push_ue(&mut bits, 16);
    push_ue(&mut bits, 1);
    let payload = pack_nal([0x02, 0x01], &bits);
    assert_eq!(
        slice_long_term_total(&payload, false, &sps, false, 0, false),
        Some(17),
        "predicted slice RPS walk lands on the long-term counts"
    );

    // Dependent non-first segment: no long-term syntax (total 0), even
    // with garbage after the dependent bit. Bits: first=0, pps ue(0),
    // dependent=1, then padding garbage (pic_size_in_ctbs_y = 1, so the
    // segment address consumes 0 bits either way).
    let mut bits = vec![false];
    push_ue(&mut bits, 0);
    bits.push(true);
    bits.extend([true, false, true]);
    let payload = pack_nal([0x02, 0x01], &bits);
    assert_eq!(
        slice_long_term_total(&payload, false, &lt_sps(), true, 0, false),
        Some(0),
        "dependent segments signal no long-term entries"
    );
}

#[test]
fn the_clip_vps_ptl_is_mirrored_from_cros() {
    let clip = crate::mp4::read(HEVC_CLIP).unwrap();
    let mut parser = HevcParser::new();
    let info = parser.parse_access_unit(&clip.samples[0]).unwrap();
    let vps = info.params.vps.expect("clip AU0 carries a VPS");
    // cros parses the VPS PTL itself; the clip signals the same values in
    // VPS and SPS, and both mirrors must carry them.
    assert_eq!(vps.profile_tier_level.general_profile_idc, 1);
    assert_eq!(
        vps.profile_tier_level.general_level_idc,
        info.params.profile_tier_level.general_level_idc
    );
    assert_eq!(
        vps.profile_tier_level.general_tier_flag,
        info.params.profile_tier_level.general_tier_flag
    );
}

/// RBSP bits of a NAL payload (header stripped, emulation prevention
/// removed, trailing stop bit and padding trimmed).
fn nal_rbsp_bits(nal: &[u8]) -> Vec<bool> {
    let mut bytes = Vec::new();
    let mut zeros = 0u8;
    for &byte in &nal[2..] {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        bytes.push(byte);
        zeros = if byte == 0 {
            zeros.saturating_add(1)
        } else {
            0
        };
    }
    let mut bits: Vec<bool> = bytes
        .iter()
        .flat_map(|byte| (0..8).rev().map(move |shift| (byte >> shift) & 1 == 1))
        .collect();
    while bits.last() == Some(&false) {
        bits.pop();
    }
    bits.pop(); // rbsp_stop_one_bit
    bits
}

/// Packs RBSP bits behind a 2-byte NAL header with a fresh trailing stop
/// bit, byte alignment and emulation prevention.
fn pack_nal(header: [u8; 2], bits: &[bool]) -> Vec<u8> {
    let mut all: Vec<bool> = bits.to_vec();
    all.push(true);
    while !all.len().is_multiple_of(8) {
        all.push(false);
    }
    let mut out = header.to_vec();
    let mut zeros = 0u8;
    for chunk in all.chunks(8) {
        let mut byte = 0u8;
        for (index, &bit) in chunk.iter().enumerate() {
            if bit {
                byte |= 1 << (7 - index);
            }
        }
        if zeros >= 2 && byte <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(byte);
        zeros = if byte == 0 {
            zeros.saturating_add(1)
        } else {
            0
        };
    }
    out
}

/// Rewrites a clip slice NAL as a non-first segment of the same picture:
/// first-slice bit cleared, then (when the PPS signals dependent
/// segments) the dependent bit, then `segment_address` in the
/// picture-size bit width cros reads. The rest of the header survives
/// verbatim, so cros parses the segment as a real mid-picture segment.
fn mid_picture_segment(
    source_nal: &[u8],
    dependent_enabled: bool,
    dependent: bool,
    address_bits: usize,
) -> Vec<u8> {
    let mut bits = nal_rbsp_bits(source_nal);
    assert!(bits[0], "source segment starts its picture");
    bits[0] = false;
    // Skip the ue(v) pps id (these TRAIL sources are not IRAP: no
    // no-output bit precedes it).
    let mut at = 1;
    while !bits[at] {
        at += 1;
    }
    at += 1; // leading zeros + the terminating 1
    let mut insert: Vec<bool> = Vec::new();
    if dependent_enabled {
        insert.push(dependent);
    }
    for shift in (0..address_bits).rev() {
        insert.push((1u32 >> shift) & 1 == 1); // segment_address = 1
    }
    bits.splice(at..at, insert);
    pack_nal([source_nal[0], source_nal[1]], &bits)
}

fn segment_address_bits(params: &HevcParams) -> usize {
    let ctb_log2 = 3
        + u32::from(params.log2_min_luma_coding_block_size_minus3)
        + u32::from(params.log2_diff_max_min_luma_coding_block_size);
    let cols = params.coded_width.div_ceil(1 << ctb_log2);
    let rows = params.coded_height.div_ceil(1 << ctb_log2);
    let pic_size = cols * rows;
    if pic_size <= 1 {
        0
    } else {
        (pic_size - 1).ilog2() as usize + 1
    }
}

#[test]
fn non_first_segments_before_the_first_do_not_supply_the_picture_header() {
    let clip = crate::mp4::read(HEVC_CLIP).unwrap();
    // Reference parse: AU1's own picture identity (POC and LSB) after AU0.
    let mut reference = HevcParser::new();
    reference.parse_access_unit(&clip.samples[0]).unwrap();
    let expected = reference.parse_access_unit(&clip.samples[1]).unwrap();

    // AU0 without its IDR slice: the parameter sets alone.
    let au0_units: Vec<_> = framing::nal_units(&clip.samples[0]).collect();
    let idr_unit = au0_units
        .iter()
        .find(|unit| framing::hevc_nal_type(unit.payload) == Some(20))
        .expect("AU0 carries an IDR slice");
    let prefix = &clip.samples[0][..idr_unit.range.start - idr_unit.start_code_len];
    let au1_nal = framing::nal_units(&clip.samples[1])
        .next()
        .expect("AU1 has a slice")
        .payload
        .to_vec();
    let au2_nal = framing::nal_units(&clip.samples[2])
        .next()
        .expect("AU2 has a slice")
        .payload
        .to_vec();

    let dependent_enabled = expected.params.dependent_slice_segments_enabled_flag;
    let address_bits = segment_address_bits(&expected.params);
    let mut au: Vec<u8> = prefix.to_vec();
    if dependent_enabled {
        // A dependent segment signalling a later POC (AU2's header)
        // ahead of the first segment.
        au.extend_from_slice(&[0, 0, 0, 1]);
        au.extend_from_slice(&mid_picture_segment(&au2_nal, true, true, address_bits));
    }
    // An independent but non-first segment (also AU2's header).
    au.extend_from_slice(&[0, 0, 0, 1]);
    au.extend_from_slice(&mid_picture_segment(
        &au2_nal,
        dependent_enabled,
        false,
        address_bits,
    ));
    // The real first segment (AU1 verbatim).
    au.extend_from_slice(&[0, 0, 0, 1]);
    au.extend_from_slice(&au1_nal);

    let mut parser = HevcParser::new();
    let info = parser
        .parse_access_unit(&au)
        .expect("AU with a real first segment parses");
    let expected_segments = 2 + usize::from(dependent_enabled);
    assert_eq!(info.slices.len(), expected_segments);
    assert_eq!(
        info.pic_order_cnt_lsb, expected.pic_order_cnt_lsb,
        "POC derives from the first segment, not an earlier mid-picture one"
    );
    assert_eq!(info.poc, expected.poc);
    assert!(
        !info.slices[0].first_slice_segment_in_pic_flag,
        "the spliced segments really are non-first in the AU"
    );
}

#[test]
fn an_access_unit_with_no_first_segment_is_refused() {
    let clip = crate::mp4::read(HEVC_CLIP).unwrap();
    let mut reference = HevcParser::new();
    let first = reference.parse_access_unit(&clip.samples[0]).unwrap();
    let au0_units: Vec<_> = framing::nal_units(&clip.samples[0]).collect();
    let idr_unit = au0_units
        .iter()
        .find(|unit| framing::hevc_nal_type(unit.payload) == Some(20))
        .expect("AU0 carries an IDR slice");
    let prefix = &clip.samples[0][..idr_unit.range.start - idr_unit.start_code_len];
    let au1_nal = framing::nal_units(&clip.samples[1])
        .next()
        .expect("AU1 has a slice")
        .payload
        .to_vec();

    let mut au: Vec<u8> = prefix.to_vec();
    au.extend_from_slice(&[0, 0, 0, 1]);
    au.extend_from_slice(&mid_picture_segment(
        &au1_nal,
        first.params.dependent_slice_segments_enabled_flag,
        false,
        segment_address_bits(&first.params),
    ));

    let mut parser = HevcParser::new();
    match parser.parse_access_unit(&au) {
        Err(ParseError::Malformed(message)) => {
            assert!(
                message.contains("none starts the picture"),
                "refusal names the missing first segment: {message}"
            );
        }
        other => panic!("AU without a first segment must refuse, got {other:?}"),
    }
}

#[test]
fn rbsp_bits_streams_past_epb_and_stops_at_header_prefix() {
    // 2-byte NAL header + RBSP bytes containing `00 00 03 00` emulation prevention,
    // `ue(0)` = 1, `ue(2)` = 011, then trailing garbage bytes that should never be needed.
    // Byte 2: 0x00, Byte 3: 0x00, Byte 4: 0x03 (EPB), Byte 5: 0x00, Byte 6: 0b1_011_0000 (0xB0)
    let payload = [0x02, 0x01, 0x00, 0x00, 0x03, 0x00, 0xB0, 0xFF, 0xFF];
    let mut r = RbspBits::new(&payload);
    assert_eq!(r.bits(8), Some(0x00));
    assert_eq!(r.bits(8), Some(0x00));
    // EPB 0x03 after 0x00 0x00 must be skipped cleanly, yielding 0x00 then 0xB0.
    assert_eq!(r.bits(8), Some(0x00));
    assert_eq!(r.ue(), Some(0));
    assert_eq!(r.ue(), Some(2));
    assert_eq!(r.bits(4), Some(0));
    // Trailing bytes only consumed on demand.
    assert_eq!(r.bits(16), Some(0xFFFF));
    assert_eq!(r.bit(), None);
}

#[test]
fn hevc_rps_delta_idx_overflow_returns_none() {
    let sps = CrosSps {
        num_short_term_ref_pic_sets: 1,
        ..Default::default()
    };
    // 2-byte NAL header + inter=1 bit, then overlong ue(v) (>=32 zero bits + 32 suffix bits ->
    // saturates to u32::MAX), then delta_rps_sign=1, abs_delta_rps_minus1=ue(0)=1.
    let payload = [
        0x02, 0x01, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0,
    ];
    let mut r = RbspBits::new(&payload);
    assert_eq!(walk_slice_st_ref_pic_set(&mut r, &sps, 1), None);
}
