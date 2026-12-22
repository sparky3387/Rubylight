//! H.264 picture order count derivation (spec §8.2.1, types 0/1/2). The semantics follow the
//! stateless decoder in `cros-codecs` 0.0.6 (`decoder/stateless/h264.rs`,
//! `compute_pic_order_count`, BSD-3-Clause) — reimplemented here as a small pure state machine
//! because that derivation lives inside the crate's reorder-oriented PictureData/DPB machinery,
//! while this layer needs the value per picture for a strict 0-reorder DPB. One deliberate
//! deviation: the type-1 expected-delta loop sums only the offsets before the current cycle
//! position (the spec's `frameNumInPicOrderCntCycle` bound), where the crate sums the whole
//! cycle. Type 1 is not emitted by the encoders this client streams from (type 0/2) and no
//! bundled clip exercises it; the derivation is still unit-tested below.
//!
//! Field pictures take their field's order count as the picture POC; the streaming use case
//! (and every bundled clip) is frame pictures, where POC is the top field's.
//!
//! The HEVC derivation (`HevcPocState`, §8.3.1) sits at the bottom of this module: IDR is
//! POC 0, every other picture derives its MSB from the previous temporal-id-0 picture
//! (`PrevTid0Pic`, with the simplification documented there).

use super::types::H264Params;

/// One picture's derived order counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Poc {
    /// LSB as signalled (type 0) or the picture POC's low bits (types 1/2).
    pub lsb: u32,
    /// MSB from the type-0 wrap derivation; 0 for types 1/2.
    pub msb: i32,
    pub top: i32,
    pub bottom: i32,
    /// The picture POC: `bottom` for a bottom field, `top` otherwise.
    pub picture: i32,
}

/// Stateless-between-pictures POC inputs for one slice header.
#[derive(Clone, Copy, Debug)]
pub struct PocInput {
    pub frame_num: u32,
    pub pic_order_cnt_lsb: u16,
    pub delta_pic_order_cnt_bottom: i32,
    pub delta_pic_order_cnt0: i32,
    pub delta_pic_order_cnt1: i32,
    pub is_idr: bool,
    pub is_reference: bool,
    pub field_pic_flag: bool,
    pub bottom_field_flag: bool,
    /// The current picture's marking contains MMCO op 5 (affects *subsequent* pictures).
    pub current_has_mmco_5: bool,
}

/// Cross-picture POC state: previous reference picture (type 0) and previous picture in
/// decoding order (types 1/2 frame-num tracking). Reset by construction or `reset`.
#[derive(Clone, Copy, Debug, Default)]
pub struct PocState {
    prev_ref_poc_lsb: i32,
    prev_ref_poc_msb: i32,
    prev_ref_top_field_order_cnt: i32,
    prev_ref_is_bottom_field: bool,
    prev_ref_has_mmco_5: bool,
    prev_frame_num: u32,
    prev_frame_num_offset: i32,
    prev_has_mmco_5: bool,
}

impl PocState {
    /// Fresh state, as at the first IDR of a stream.
    pub fn new() -> Self {
        Self::default()
    }

    /// Derives this picture's POC and advances the state. `params` is the active SPS detail.
    pub fn compute(&mut self, params: &H264Params, input: PocInput) -> Poc {
        let poc = match params.pic_order_cnt_type {
            0 => self.compute_type0(params, &input),
            1 => self.compute_type1(params, &input),
            // Unknown types fall through to the type-2 derivation, which needs no SPS POC
            // fields; the parser only accepts spec SPS values on real streams.
            _ => self.compute_type2(params, &input),
        };
        self.advance(params, &input, &poc);
        poc
    }

    fn compute_type0(&self, params: &H264Params, input: &PocInput) -> Poc {
        let (prev_lsb, prev_msb) = if input.is_idr {
            (0, 0)
        } else if self.prev_ref_has_mmco_5 {
            // After MMCO 5 the previous reference picture is the rebased current picture
            // stored by `advance`: prev_lsb is its rebased top field order count (0 for
            // a bottom field) with MSB 0.
            if self.prev_ref_is_bottom_field {
                (0, 0)
            } else {
                (self.prev_ref_top_field_order_cnt, 0)
            }
        } else {
            (self.prev_ref_poc_lsb, self.prev_ref_poc_msb)
        };
        let max_lsb = 1i32 << (params.log2_max_pic_order_cnt_lsb_minus4 + 4);
        let lsb = i32::from(input.pic_order_cnt_lsb);
        let msb = if lsb < prev_lsb && prev_lsb - lsb >= max_lsb / 2 {
            prev_msb + max_lsb
        } else if lsb > prev_lsb && lsb - prev_lsb > max_lsb / 2 {
            prev_msb - max_lsb
        } else {
            prev_msb
        };
        let top = msb + lsb;
        let bottom = if !input.field_pic_flag {
            top + input.delta_pic_order_cnt_bottom
        } else if input.bottom_field_flag {
            msb + lsb
        } else {
            top + input.delta_pic_order_cnt_bottom
        };
        let picture = if input.field_pic_flag && input.bottom_field_flag {
            bottom
        } else {
            top
        };
        Poc {
            lsb: input.pic_order_cnt_lsb as u32,
            msb,
            top,
            bottom,
            picture,
        }
    }

    fn compute_type1(&self, params: &H264Params, input: &PocInput) -> Poc {
        let max_frame_num = 1i32 << (params.log2_max_frame_num_minus4 + 4);
        let prev_offset = if self.prev_has_mmco_5 {
            0
        } else {
            self.prev_frame_num_offset
        };
        let frame_num_offset = if input.is_idr {
            0
        } else if self.prev_frame_num > input.frame_num {
            prev_offset + max_frame_num
        } else {
            prev_offset
        };
        let cycle = params.num_ref_frames_in_pic_order_cnt_cycle as i32;
        let mut abs_frame_num = if cycle != 0 {
            frame_num_offset + input.frame_num as i32
        } else {
            0
        };
        if !input.is_reference && abs_frame_num > 0 {
            abs_frame_num -= 1;
        }
        let mut expected = 0i32;
        if abs_frame_num > 0 && cycle > 0 {
            let cycle_cnt = (abs_frame_num - 1) / cycle;
            let in_cycle = (abs_frame_num - 1) % cycle;
            expected = cycle_cnt * params.expected_delta_per_pic_order_cnt_cycle;
            for &offset in params
                .offset_for_ref_frame
                .iter()
                .take((in_cycle.max(0) as usize) + 1)
            {
                expected += offset;
            }
        }
        if !input.is_reference {
            expected += params.offset_for_non_ref_pic;
        }
        let (top, bottom) = if !input.field_pic_flag {
            let top = expected + input.delta_pic_order_cnt0;
            (
                top,
                top + params.offset_for_top_to_bottom_field + input.delta_pic_order_cnt1,
            )
        } else if input.bottom_field_flag {
            let bottom =
                expected + params.offset_for_top_to_bottom_field + input.delta_pic_order_cnt0;
            (bottom - params.offset_for_top_to_bottom_field, bottom)
        } else {
            let top = expected + input.delta_pic_order_cnt0;
            (top, top + params.offset_for_top_to_bottom_field)
        };
        let picture = if input.field_pic_flag && input.bottom_field_flag {
            bottom
        } else {
            top
        };
        Poc {
            lsb: picture as u32,
            msb: 0,
            top,
            bottom,
            picture,
        }
    }

    fn compute_type2(&self, params: &H264Params, input: &PocInput) -> Poc {
        let max_frame_num = 1i32 << (params.log2_max_frame_num_minus4 + 4);
        let prev_offset = if self.prev_has_mmco_5 {
            0
        } else {
            self.prev_frame_num_offset
        };
        let frame_num_offset = if input.is_idr {
            0
        } else if self.prev_frame_num > input.frame_num {
            prev_offset + max_frame_num
        } else {
            prev_offset
        };
        let picture = if input.is_idr {
            0
        } else {
            let base = 2 * (frame_num_offset + input.frame_num as i32);
            if input.is_reference {
                base
            } else {
                base - 1
            }
        };
        Poc {
            lsb: picture as u32,
            msb: 0,
            top: picture,
            bottom: picture,
            picture,
        }
    }

    /// Stores this picture as the previous-picture / previous-reference-picture source for the
    /// next derivation. Type 1/2 frame-num offset is recomputed from the stored values on the
    /// next call; the offset itself is re-derived there, so `advance` only records lsb/msb,
    /// the previous frame_num and this picture's offset contribution via `frame_num_offset`.
    ///
    /// A picture carrying MMCO op 5 is stored rebased (§8.2.5.3): after its decoding it is
    /// inferred to have frame_num 0, and its order counts are reduced by
    /// `tempPicOrderCnt = PicOrderCnt(curr)` (top/bottom minus that value, picture POC 0) —
    /// the mutation cros-codecs applies in `mmco_op_5` before filling its previous-picture
    /// state. So the stored state is frame_num 0, offset 0, POC 0, top-field POC rebased
    /// (0 for frame/top pictures), and MSB 0.
    fn advance(&mut self, params: &H264Params, input: &PocInput, poc: &Poc) {
        if input.current_has_mmco_5 {
            self.prev_frame_num = 0;
            self.prev_frame_num_offset = 0;
            self.prev_has_mmco_5 = true;
            if input.is_reference {
                self.prev_ref_poc_lsb = 0;
                self.prev_ref_poc_msb = 0;
                self.prev_ref_top_field_order_cnt = poc.top - poc.picture;
                self.prev_ref_is_bottom_field = input.field_pic_flag && input.bottom_field_flag;
                self.prev_ref_has_mmco_5 = true;
            }
            return;
        }
        // Recompute the offset this picture used, mirroring compute_type1/2, for the next call.
        let max_frame_num = 1i32 << (params.log2_max_frame_num_minus4 + 4);
        let prev_offset = if self.prev_has_mmco_5 {
            0
        } else {
            self.prev_frame_num_offset
        };
        self.prev_frame_num_offset = if input.is_idr {
            0
        } else if self.prev_frame_num > input.frame_num {
            prev_offset + max_frame_num
        } else {
            prev_offset
        };
        self.prev_frame_num = input.frame_num;
        self.prev_has_mmco_5 = input.current_has_mmco_5;
        if input.is_reference {
            self.prev_ref_poc_lsb = poc.lsb as i32;
            self.prev_ref_poc_msb = poc.msb;
            self.prev_ref_top_field_order_cnt = poc.top;
            self.prev_ref_is_bottom_field = input.field_pic_flag && input.bottom_field_flag;
            self.prev_ref_has_mmco_5 = input.current_has_mmco_5;
        }
    }
}

/// Cross-picture HEVC POC state (spec §8.3.1): the previous temporal-sub-layer-0
/// picture in decoding order (`PrevTid0Pic`) anchors the MSB derivation.
#[derive(Clone, Copy, Debug, Default)]
pub struct HevcPocState {
    prev_tid0_poc_lsb: i32,
    prev_tid0_poc: i32,
    has_prev_tid0: bool,
}

impl HevcPocState {
    /// Fresh state, as at the first IDR of a stream.
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets the previous picture (a new SPS sequence starts here).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Derives this picture's POC and advances the state. `pic_order_cnt_lsb`
    /// is `None` only for IDR (the syntax element is absent there; POC is 0).
    ///
    /// Deliberate simplification of §8.3.1, documented: the spec takes
    /// `PrevTid0Pic` from the previous *reference* picture with temporal id 0
    /// (excluding parameter-set/SEI/audit NAL types, which carry no picture
    /// here anyway); this state anchors on any previous temporal-id-0 picture.
    /// The bundled clips (and Rubylight's low-delay encodes) keep every picture
    /// a reference at temporal id 0, where the two readings coincide. A stream
    /// relying on non-reference temporal-id-0 pictures as POC anchors would
    /// derive a different msb after an lsb wrap; such streams are not fed to
    /// the native decoder today.
    pub fn compute(
        &mut self,
        log2_max_pic_order_cnt_lsb_minus4: u8,
        pic_order_cnt_lsb: Option<u32>,
        temporal_id: u8,
        is_idr: bool,
    ) -> i32 {
        // cros-codecs bounds the SPS value to 12; the clamp only keeps a stray
        // caller from overflowing the shift.
        let bits = (u32::from(log2_max_pic_order_cnt_lsb_minus4) + 4).min(24);
        let max_lsb = 1i32 << bits;
        let (lsb, poc) = if is_idr {
            (0, 0)
        } else if let Some(lsb) = pic_order_cnt_lsb {
            let lsb = lsb as i32;
            let poc = if self.has_prev_tid0 {
                let prev_lsb = self.prev_tid0_poc_lsb;
                // PrevTid0Pic's msb, by the spec's wrap comparisons.
                let prev_msb = self.prev_tid0_poc - prev_lsb;
                let msb = if lsb < prev_lsb && prev_lsb - lsb >= max_lsb / 2 {
                    prev_msb + max_lsb
                } else if lsb > prev_lsb && lsb - prev_lsb > max_lsb / 2 {
                    prev_msb - max_lsb
                } else {
                    prev_msb
                };
                msb + lsb
            } else {
                lsb
            };
            (lsb, poc)
        } else {
            (0, 0)
        };
        if temporal_id == 0 {
            self.prev_tid0_poc_lsb = lsb;
            self.prev_tid0_poc = poc;
            self.has_prev_tid0 = true;
        }
        poc
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(pic_order_cnt_type: u8) -> H264Params {
        H264Params {
            sps_id: 0,
            pps_id: 0,
            log2_max_frame_num_minus4: 0,
            pic_order_cnt_type,
            log2_max_pic_order_cnt_lsb_minus4: 0,
            delta_pic_order_always_zero_flag: false,
            offset_for_non_ref_pic: -2,
            offset_for_top_to_bottom_field: 1,
            num_ref_frames_in_pic_order_cnt_cycle: 0,
            offset_for_ref_frame: Vec::new(),
            expected_delta_per_pic_order_cnt_cycle: 0,
            frame_mbs_only_flag: true,
            mb_adaptive_frame_field_flag: false,
            direct_8x8_inference_flag: true,
            gaps_in_frame_num_value_allowed_flag: false,
            entropy_coding_mode_flag: true,
            bottom_field_pic_order_in_frame_present_flag: false,
            weighted_pred_flag: false,
            weighted_bipred_idc: 0,
            num_ref_idx_l0_default_active_minus1: 0,
            num_ref_idx_l1_default_active_minus1: 0,
            deblocking_filter_control_present_flag: true,
            redundant_pic_cnt_present_flag: false,
            transform_8x8_mode_flag: false,
            pic_init_qp_minus26: 0,
            constraint_set0_flag: false,
            constraint_set1_flag: false,
            constraint_set2_flag: false,
            constraint_set3_flag: false,
            constraint_set4_flag: false,
            constraint_set5_flag: false,
            separate_colour_plane_flag: false,
            qpprime_y_zero_transform_bypass_flag: false,
            pic_width_in_mbs_minus1: 119,
            pic_height_in_map_units_minus1: 67,
            frame_cropping_flag: false,
            frame_crop_left_offset: 0,
            frame_crop_right_offset: 0,
            frame_crop_top_offset: 0,
            frame_crop_bottom_offset: 0,
            seq_scaling_matrix_present_flag: false,
            scaling_lists_4x4: [[0; 16]; 6],
            scaling_lists_8x8: [[0; 64]; 6],
            pic_scaling_matrix_present_flag: false,
            pps_scaling_lists_4x4: [[0; 16]; 6],
            pps_scaling_lists_8x8: [[0; 64]; 6],
            vui: None,
            constrained_intra_pred_flag: false,
            pic_init_qs_minus26: 0,
            chroma_qp_index_offset: 0,
            second_chroma_qp_index_offset: 0,
        }
    }

    fn input(frame_num: u32, lsb: u16, is_idr: bool, is_reference: bool) -> PocInput {
        PocInput {
            frame_num,
            pic_order_cnt_lsb: lsb,
            delta_pic_order_cnt_bottom: 0,
            delta_pic_order_cnt0: 0,
            delta_pic_order_cnt1: 0,
            is_idr,
            is_reference,
            field_pic_flag: false,
            bottom_field_flag: false,
            current_has_mmco_5: false,
        }
    }

    #[test]
    fn type2_streams_step_by_two_and_wrap_with_frame_num() {
        let params = params(2);
        let mut state = PocState::new();
        assert_eq!(state.compute(&params, input(0, 0, true, true)).picture, 0);
        assert_eq!(state.compute(&params, input(1, 0, false, true)).picture, 2);
        // Non-reference pictures sit one below the even step.
        assert_eq!(state.compute(&params, input(2, 0, false, false)).picture, 3);
        assert_eq!(state.compute(&params, input(3, 0, false, true)).picture, 6);
        // frame_num wraps at 2^(0+4) = 16; POC keeps climbing.
        let mut last = 0;
        for frame_num in 4..16 {
            last = state
                .compute(&params, input(frame_num, 0, false, true))
                .picture;
        }
        assert_eq!(last, 30);
        assert_eq!(state.compute(&params, input(0, 0, false, true)).picture, 32);
        // An IDR re-bases the count.
        assert_eq!(state.compute(&params, input(0, 0, true, true)).picture, 0);
    }

    #[test]
    fn type0_wraps_msb_in_both_directions() {
        // log2_max_pic_order_cnt_lsb_minus4 = 0, MaxPicOrderCntLsb = 16.
        let params = params(0);
        let mut state = PocState::new();
        let poc = |state: &mut PocState, frame_num: u32, lsb: u16, idr: bool| {
            state.compute(&params, input(frame_num, lsb, idr, true))
        };
        assert_eq!(poc(&mut state, 0, 0, true).picture, 0);
        assert_eq!(poc(&mut state, 1, 2, false).picture, 2);
        // LSBs step by 2 up to the wrap boundary (a jump over half the range would wrap down).
        for (frame_num, lsb) in [(2, 4), (3, 6), (4, 8), (5, 10), (6, 12), (7, 14)] {
            assert_eq!(
                poc(&mut state, frame_num, lsb, false).picture,
                i32::from(lsb)
            );
        }
        // 14 -> 0 crosses half the range: MSB advances by 16.
        let wrapped = poc(&mut state, 8, 0, false);
        assert_eq!((wrapped.msb, wrapped.picture), (16, 16));
        assert_eq!(poc(&mut state, 9, 4, false).picture, 20);
        // Backwards past the lower half boundary drops the MSB again.
        let back = poc(&mut state, 10, 14, false);
        assert_eq!((back.msb, back.picture), (0, 14));
    }

    #[test]
    fn type0_ignores_non_reference_pictures_as_wrap_anchors() {
        let params = params(0);
        let mut state = PocState::new();
        assert_eq!(state.compute(&params, input(0, 0, true, true)).picture, 0);
        // A non-reference picture with an out-of-order LSB must not become the anchor.
        assert_eq!(state.compute(&params, input(1, 8, false, false)).picture, 8);
        // Next reference is still measured from the IDR (lsb 0): 2 stays small, no wrap.
        assert_eq!(state.compute(&params, input(2, 2, false, true)).picture, 2);
    }

    #[test]
    fn type1_accumulates_the_offset_cycle() {
        let mut params = params(1);
        params.num_ref_frames_in_pic_order_cnt_cycle = 2;
        params.offset_for_ref_frame = vec![2, 4];
        params.expected_delta_per_pic_order_cnt_cycle = 6;
        let mut state = PocState::new();
        // IDR at frame_num 0: abs_frame_num 0, delta0 0.
        assert_eq!(state.compute(&params, input(0, 0, true, true)).picture, 0);
        // abs 1: cycle 0, in_cycle 0 -> expected = offset[0] (2), plus delta0 (2).
        let mut second = input(1, 0, false, true);
        second.delta_pic_order_cnt0 = 2;
        assert_eq!(state.compute(&params, second).picture, 4);
        // abs 2: cycle 0, in_cycle 1 -> expected = offset[0]+offset[1] (6), plus delta0 (2).
        let mut third = input(2, 0, false, true);
        third.delta_pic_order_cnt0 = 2;
        assert_eq!(state.compute(&params, third).picture, 8);
        // abs 3: cycle 1, in_cycle 0 -> expected = full cycle (6) + offset[0] (2), plus delta0 (2).
        let mut fourth = input(3, 0, false, true);
        fourth.delta_pic_order_cnt0 = 2;
        assert_eq!(state.compute(&params, fourth).picture, 10);
    }

    #[test]
    fn type0_bottom_field_delta_applies_to_frame_pictures() {
        let params = params(0);
        let mut state = PocState::new();
        let mut first = input(0, 4, true, true);
        first.delta_pic_order_cnt_bottom = 1;
        let poc = state.compute(&params, first);
        assert_eq!((poc.top, poc.bottom, poc.picture), (4, 5, 4));
    }

    #[test]
    fn mmco5_rebases_the_stored_previous_picture_state() {
        // Type 0 (MaxPicOrderCntLsb = 16): step POC up to 14, wrap to 16 on the
        // MMCO-5 picture, then continue from the rebased anchor at zero.
        let type0_params = params(0);
        let mut state = PocState::new();
        assert_eq!(
            state
                .compute(&type0_params, input(0, 0, true, true))
                .picture,
            0
        );
        for frame_num in 1..8u32 {
            let lsb = (frame_num * 2) as u16;
            assert_eq!(
                state
                    .compute(&type0_params, input(frame_num, lsb, false, true))
                    .picture,
                i32::from(lsb)
            );
        }
        let mut mmco5 = input(8, 0, false, true);
        mmco5.current_has_mmco_5 = true;
        assert_eq!(state.compute(&type0_params, mmco5).picture, 16);
        assert_eq!(state.prev_frame_num, 0, "rebased frame_num (§8.2.5.3)");
        assert_eq!(state.prev_frame_num_offset, 0, "rebased frame-num offset");
        assert_eq!(state.prev_ref_poc_lsb, 0, "rebased POC is 0");
        assert_eq!(
            state.prev_ref_top_field_order_cnt, 0,
            "rebased top field POC"
        );
        assert_eq!(state.prev_ref_poc_msb, 0, "rebased MSB");
        // Following pictures derive exactly as a fresh sequence anchored at zero.
        let mut fresh = PocState::new();
        assert_eq!(
            fresh
                .compute(&type0_params, input(0, 0, true, true))
                .picture,
            0
        );
        for (frame_num, lsb) in [(9, 2u16), (10, 4)] {
            let rebased = state.compute(&type0_params, input(frame_num, lsb, false, true));
            let anchored = fresh.compute(&type0_params, input(frame_num, lsb, false, true));
            assert_eq!(rebased.picture, anchored.picture);
            assert_eq!(rebased.picture, i32::from(lsb));
        }

        // Type 2: the rebased prev frame_num (0) stops the next picture (frame_num
        // restarted at 0) from picking up a spurious MaxFrameNum wrap offset.
        let type2_params = params(2);
        let mut state = PocState::new();
        assert_eq!(
            state
                .compute(&type2_params, input(0, 0, true, true))
                .picture,
            0
        );
        for frame_num in 1..5u32 {
            assert_eq!(
                state
                    .compute(&type2_params, input(frame_num, 0, false, true))
                    .picture,
                frame_num as i32 * 2
            );
        }
        let mut mmco5 = input(5, 0, false, true);
        mmco5.current_has_mmco_5 = true;
        assert_eq!(state.compute(&type2_params, mmco5).picture, 10);
        assert_eq!(state.prev_frame_num, 0);
        assert_eq!(state.prev_frame_num_offset, 0);
        assert_eq!(
            state
                .compute(&type2_params, input(0, 0, false, true))
                .picture,
            0,
            "next picture starts from the rebased anchor, not a wrapped offset"
        );
        assert_eq!(
            state
                .compute(&type2_params, input(1, 0, false, true))
                .picture,
            2
        );
    }

    #[test]
    fn hevc_poc_wraps_against_the_previous_temporal_id_0_picture() {
        // log2_max_pic_order_cnt_lsb_minus4 = 0, MaxPicOrderCntLsb = 16.
        let mut state = HevcPocState::new();
        let at = |state: &mut HevcPocState, lsb: u32, tid: u8, idr: bool| {
            state.compute(0, Some(lsb), tid, idr)
        };
        assert_eq!(at(&mut state, 0, 0, true), 0, "IDR is POC 0");
        assert_eq!(at(&mut state, 2, 0, false), 2);
        // A temporal-id-1 picture derives from the tid-0 anchor (lsb 2) but
        // does not become the anchor itself.
        assert_eq!(at(&mut state, 4, 1, false), 4);
        assert_eq!(at(&mut state, 6, 0, false), 6);
        // lsb steps by 2 to the wrap boundary.
        for lsb in [8u32, 10, 12, 14] {
            assert_eq!(at(&mut state, lsb, 0, false), lsb as i32);
        }
        // 14 -> 0 crosses half the range: msb advances by 16.
        assert_eq!(at(&mut state, 0, 0, false), 16);
        assert_eq!(at(&mut state, 2, 0, false), 18);
        // Backwards past the lower half boundary drops the msb again.
        assert_eq!(at(&mut state, 14, 0, false), 14);
        // Reset (new SPS sequence) forgets the anchor: lsb reads bare.
        state.reset();
        assert_eq!(at(&mut state, 6, 0, false), 6);
    }
}
