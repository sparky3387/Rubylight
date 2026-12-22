//! AV1 access-unit parsing for the native decoders. Sequence/frame-header syntax (all of it
//! *before* any entropy-coded tile data: the parser never arithmetic-decodes pixels) is
//! delegated to `cros-codecs` 0.0.6's AV1 parser with default features only (as in `h264.rs` /
//! `hevc.rs`); this module maps its results onto `Av1PictureInfo`, walks tile groups itself for
//! exact byte ranges, and tracks reference-slot order hints the way cros's
//! `ref_frame_update` maintains them.
//!
//! The access units are low-overhead OBU streams (`mp4::read` samples): a temporal-delimiter
//! OBU, an optional sequence header, then one or more pictures, each a frame OBU or a
//! frame-header OBU plus its tile-group OBUs. Encoders with picture reordering (SVT-AV1's
//! hierarchical structure, for example) pack several coded pictures into one access unit —
//! hidden frames (`show_frame` clear) decoded as references — followed by further pictures
//! and by `show_existing_frame` headers that present an earlier hidden frame, so
//! [`Av1Parser::parse_access_unit_multi`] returns every picture in the unit in decode
//! order. A split header/tile-group across access units, a new picture starting before
//! the previous one completes, or a sequence header/temporal delimiter in the middle of a
//! picture is `Malformed`, not a guess. Annex-B AV1 framing is not accepted (the OBU walk
//! below only understands the low-overhead form the pipeline hands over).
//!
//! # Panic guard (the reason this module is not a thin wrapper)
//!
//! The client workspace sets `panic = "abort"`, so a cros panic aborts the process and
//! `catch_unwind` is dead code. Before any cros call, [`Av1Parser`] therefore pre-validates
//! the whole access unit itself. The classes it kills, found by auditing the cros 0.0.6
//! source (`codec/av1/parser.rs`) and by the every-prefix fuzz test below:
//!
//! 1. OBU structure: forbidden bit set, reserved header bit set (cros *asserts* it is zero,
//!    line 1772), missing size field (cros asserts it in low-overhead mode, line 1826),
//!    unterminated/overlong leb128, or an OBU size overrunning the access unit (cros slices
//!    `data[start..start + size]` unchecked, line 1875). All are rejected by the OBU walk
//!    before cros sees a byte.
//! 2. Sequence headers signalling decoder-model info: cros writes
//!    `fh.buffer_removal_time[op_num]` into a default-empty `Vec` (line 3523) — a guaranteed
//!    panic when a frame header then signals `buffer_removal_time_present`. Such sequences
//!    are rejected up front from a minimal pre-scan of the sequence header (the flag sits
//!    right after the optional timing info). Moonlight encoders do not signal a decoder
//!    model; the mirrored `decoder_model_info` shape stays `None` until cros fixes this.
//! 3. Oversized frames: cros's tile-info parser writes per-superblock tile starts into
//!    fixed `[MAX_TILE_COLS + 1]` / `[MAX_TILE_ROWS + 1]` arrays with no bound check in the
//!    non-uniform-spacing loops (lines 2357ff). The pre-scan checks the decoded
//!    `max_frame_width_minus_1 + 1` / `max_frame_height_minus_1 + 1` against the 64-superblock
//!    bounds (4096 with 64x64 superblocks, 8192 with 128x128) rather than rejecting wide
//!    bit-width syntax elements such as `frame_width_bits_minus_1 == 15` that real encoders
//!    emit for 1080p/4K streams. (Frame headers with `frame_size_override_flag` in valid
//!    bitstreams are bounded by those sequence maximums.) Wider streams are outside the
//!    proven envelope, stated plainly.
//! 4. Tile-group headers: `tg_start`/`tg_end` are read with `tile_cols_log2 +
//!    tile_rows_log2` bits and index `mi_row_starts[tile_row + 1]` unchecked (line 3830),
//!    tile rows divide by `tile_cols` (0 before any frame header, line 3812), and the
//!    remaining-size accounting underflows `u64` subtractions (lines 3808, 3821). This
//!    module *walks tile groups itself* (header bits, byte alignment, per-tile size fields,
//!    checked arithmetic) and rejects out-of-range groups before cros parses them; the
//!    walk's result is cross-checked against cros's own tile list, and a mismatch is an
//!    error. A standalone tile-group OBU with no preceding frame header in the access unit
//!    is rejected rather than reaching the divide-by-zero.
//! 5. Frame OBUs (`frame_header_obu` + embedded tile group as one OBU) parse the frame
//!    header via `cros.parse_frame_header_obu(&obu)` first, so the tile walk knows
//!    `header_bytes` and the tile grid before `cros` touches the tile bytes. With
//!    `seen_frame_header` now set, the subsequent `cros.parse_obu(obu)` reuses the
//!    parsed header and validates/consumes the tile group in place without cloning `CrosParser`.
//!
//! 6. Known residual class (not guarded, deliberately; deferred, not fixed here): cros's
//!    global-motion shear setup computes `w = warp_params[3] * warp_params[4]` in `i32`
//!    (parser.rs line 2908) and then `w * div_factor` in `i32` inside the `round2signed`
//!    argument (line 2914), where `div_factor` comes from `resolve_divisor(warp_params[2])`
//!    (helpers.rs line 167; its table bound is `8192..=16384` in magnitude for the
//!    spec-decoded `warp_params[2]` range). The alpha parameters 3/4 are themselves
//!    spec-bounded (12-bit signed subexp, shifted by one: each within about `+-8192`, so the
//!    first product fits), so the overflow to guard is precisely the second multiply, when
//!    `|warp_params[3] * warp_params[4]| * |div_factor| > i32::MAX` — reachable with
//!    e.g. rotation/zoom parameters of only a few hundred each. Two early-outs bound the
//!    class: intra frames return before any shear setup, and the all-default parameter set
//!    returns before the multiplies. A precise pre-scan guard would have to walk the
//!    uncompressed frame header from the frame type through reference selection and order
//!    hints, frame sizes, quantization, segmentation, tile info, CDEF, loop filter,
//!    loop restoration, tx mode and reference/skip-mode params, and track the primary
//!    reference's saved global-motion parameters (the subexp predictor in
//!    `read_global_param`) — effectively re-implementing cros's `parse_frame_header_obu`
//!    up to global motion here, a divergence risk worse than this LOW class. The clean fix
//!    is upstream in cros (widen the line-2914 product to `i64`, as the gamma computation
//!    at line 2904 already does for its product). Until then it is documented instead: a
//!    single-byte mutation probe over the clip's AU0/AU1 header regions (2,048 mutations)
//!    found exactly this one instance and no other panic. In release builds (the shipped
//!    configuration, overflow checks off) the multiply wraps and only the resulting
//!    internal `warp_valid` flag is wrong (it is not mirrored into `Av1PictureInfo`); in
//!    debug builds it aborts. Real encoders do not signal shear products anywhere near
//!    the overflow, and Rubylight's own encodes are inside the proven envelope;
//!    adversarial crafted streams are outside it. There is no pre-validation guard for
//!    this class and none is claimed.
//!
//! Malformed-stream abort risk: this parser runs only when a native rung that uses it
//! is enabled by the environment (`NIGHTJAR_NATIVE_DECODER=1`, opt-in; the default
//! FFmpeg path never reaches cros AV1 parsing). The workspace builds with
//! `panic = "abort"`, so a residual cros panic aborts the client process instead of
//! falling back to FFmpeg. For the known global-motion shear class specifically, the
//! behaviour splits by build: in release builds (overflow checks off, the shipped
//! configuration) the `i32` multiply wraps — only the resulting `warp_valid` flag is
//! wrong and decoding continues — while in debug builds the overflow check aborts.
//! Any other unguarded crafted-header panic aborts in both. That crash-instead-of-
//! fallback behaviour on crafted streams is the stated residual risk of enabling the
//! native AV1 rung.
//!
//! State hygiene: structural validation (`walk_obus_into` and single-picture OBU checks)
//! runs before mutating `cros`, so refused multi-picture units and guard failures leave
//! sequence/reference state untouched; mid-AU `cros` errors clear any partial
//! `seen_frame_header` flag before returning `Err`. Residual risk, stated plainly (as in `hevc.rs`): cros-codecs 0.0.6 is
//! not hardened against every crafted header — a few entropy-parameter readers
//! (subexp/global-motion) rely on bounded-symbol arguments that hold for the values the
//! syntax can signal but were not fuzz-proven one by one. The bundled clips and Rubylight's
//! own encodes are inside the proven envelope; the every-prefix test over the clip's first
//! access unit (plus the crafted-guard tests) is the evidence.
//!
//! # What Vulkan needs that cros-codecs does not expose (Phase 2 gaps)
//!
//! Mirrored here: the full sequence header `StdVideoDecodeAV1SequenceHeader` consumes
//! (operating points with level/tier/idc and per-op delay flags, timing info, colour
//! description, tool enables, order-hint bits, screen-content/integer-MV forcing), the
//! picture-info fields (frame type, show/showable, order hint, primary ref frame + slot,
//! refresh flags, signalled `ref_order_hint[8]`, resolved `ref_frame_idx[7]`,
//! error-resilient, allow-screen-content-tools, frame-size-override, sizes,
//! `render_and_frame_size_different`), the tile grid (`StdVideoDecodeAV1TileInfo` inputs),
//! and exact tile-group/tile byte ranges inside the access unit for submit.
//!
//! Not exposed by cros (or deliberately not mirrored), so a `vk_decode` builder must
//! construct or refuse them:
//!
//! - Per-tile MI starts from cros's `Tile` are wrong (its `mi_col_start` reads
//!   `mi_row_starts`, line 3831); ranges here are recomputed from the frame header's
//!   `TileInfo` arrays, which are correct.
//! - `buffer_removal_time` values and decoder-model sequences (guard 2 above).
//! - Operating-point selection other than 0: cros always chooses operating point 0, and
//!   its `read_obu` silently drops extension-header OBUs outside that point's layers.
//! - Entropy-side frame-header state with no `StdVideoDecodeAV1*` field is not
//!   mirrored (`frame_presentation_time`, `display_frame_id`, segmentation
//!   `seg_id_pre_skip`/`last_active_seg_id`, global-motion validity flags,
//!   loop-restoration shifts): a hardware session derives these from the
//!   submitted bitstream itself. Everything the std structs *do* carry is now
//!   mirrored (loop filter, quantization deltas, segmentation features, CDEF,
//!   loop restoration, global motion, film grain parameters, interpolation
//!   filter/TxMode/skip-mode and the misc picture flags) for `vk_decode_av1`.
//!   The one std field cros computes but does not expose is
//!   `expectedFrameId[8]` (a local in its frame-id check): sequences signalling
//!   frame-id numbers are refused by the Vulkan session builder, which names
//!   the field, rather than guessing the values.
//! - AV1 HDR metadata OBUs: cros discards metadata payloads (`ParsedObu::Metadata` carries
//!   nothing), and `hdr.rs` has no OBU walker, so `Av1PictureInfo::sei` is always the
//!   default. The follow-up is an OBU walk for metadata type ITU-T T.35 (HDR10+ provider
//!   0x003C / Dolby Vision 0x003B) reusing `hdr`'s T.35 peak reader; HEVC SEI extraction
//!   already exists. Not faked here.
//!
//! # Reference-slot order hints (state simplifications)
//!
//! Slots 0..8 mirror cros's `ref_info`: after a picture completes, every slot in
//! `refresh_frame_flags` is recorded with the picture's `order_hint` (the same update
//! `ref_frame_update` performs; `show_existing_frame` non-key records nothing, mirroring
//! cros's early-out). `slot_order_hints` in `Av1FrameInfo` is the snapshot *before* that
//! update. Simplifications: error-resilient invalidation (cros marks a slot invalid when
//! the signalled `ref_order_hint` disagrees with its tracked hint) is not mirrored — the
//! tracked hint stays the last refreshed one; with `reduced_still_picture_header` order
//! hints are disabled (bits = 0) and the snapshot is still reported. A new sequence header
//! clears the mirror.

use std::ops::Range;

use cros_codecs::codec::av1::parser::{
    BitDepth, FrameHeaderObu as CrosFrameHeader, FrameType as CrosFrameType, ObuAction, ParsedObu,
    Parser as CrosParser, SequenceHeaderObu as CrosSequence, TileInfo as CrosTileInfo,
};

use super::types::{
    Av1CdefInfo, Av1DecoderModelInfo, Av1FilmGrainInfo, Av1FrameInfo, Av1FrameType,
    Av1GlobalMotionInfo, Av1LoopFilterInfo, Av1LoopRestorationInfo, Av1OperatingPoint,
    Av1PictureInfo, Av1SegmentationInfo, Av1SeqParams, Av1TileGroupInfo, Av1TileInfo, Av1TileRange,
    Av1TimingInfo, Codec, ParseError,
};

/// `PRIMARY_REF_NONE`: no primary reference frame is selected.
const PRIMARY_REF_NONE: u32 = 7;
/// Reference slots tracked (AV1 `NUM_REF_FRAMES`).
const NUM_REF_FRAMES: usize = 8;
/// Stateful AV1 parser: sequence state (inside the cros parser) and the reference-slot
/// order-hint mirror carry across access units, reusing an internal OBU walk scratch buffer.
#[derive(Clone)]
pub struct Av1Parser {
    cros: CrosParser,
    params: Option<Av1SeqParams>,
    /// Tracked order hint per reference slot; the last picture refreshed into the slot.
    slot_order_hints: [Option<u32>; NUM_REF_FRAMES],
    /// Tracked `current_frame_id` per reference slot for `expectedFrameId[8]` reconstruction.
    slot_frame_ids: [u32; NUM_REF_FRAMES],
    /// Reused per-AU OBU index table to avoid per-frame `Vec` allocations.
    obus_scratch: Vec<WalkedObu>,
}

impl Default for Av1Parser {
    fn default() -> Self {
        Self {
            cros: CrosParser::default(),
            params: None,
            slot_order_hints: [None; NUM_REF_FRAMES],
            slot_frame_ids: [0; NUM_REF_FRAMES],
            obus_scratch: Vec::new(),
        }
    }
}

impl std::fmt::Debug for Av1Parser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Av1Parser")
            .field("params", &self.params)
            .field("slot_order_hints", &self.slot_order_hints)
            .finish_non_exhaustive()
    }
}

/// Parsed `timing_info()` from a sequence header that sets `timing_info_present_flag`,
/// paired with the payload bit range `[6..end)` covering `timing_info()` and the
/// trailing `decoder_model_info_present_flag` bit (always `0`, since guard 2 rejects `1`).
/// `cros-codecs` 0.0.6 calls `read_bits::<u32>(32)` inside `parse_timing_info`, which its
/// own `BitReader` rejects (`> 31 bits`); we strip those bits before handing the OBU to
/// `cros` and restore the exact parsed `Av1TimingInfo` onto `Av1SeqParams`.
#[derive(Clone, Debug)]
struct ScannedTimingInfo {
    timing: Av1TimingInfo,
    strip_bits: Range<usize>,
}

/// One OBU located by the structural pre-validation walk.
#[derive(Clone)]
struct WalkedObu {
    obu_type: u8,
    /// Whole OBU (header + size field + payload) in AU coordinates.
    range: Range<usize>,
    /// Payload only, in AU coordinates.
    payload_range: Range<usize>,
    /// Present for sequence headers that signal `timing_info_present_flag = 1`.
    timing_override: Option<ScannedTimingInfo>,
}

/// The tile-group walk result (offsets relative to the tile-group data start).
struct TileWalk {
    tile_start_and_end_present_flag: bool,
    tg_start: u32,
    tg_end: u32,
    tiles: Vec<TileWalkEntry>,
}

struct TileWalkEntry {
    tile_index: u32,
    tile_row: u32,
    tile_col: u32,
    offset: usize,
    size: usize,
}

impl Av1Parser {
    /// A parser with no stream state yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses one low-overhead OBU access unit into its single picture info. An access
    /// unit carrying more than one picture (see [`Self::parse_access_unit_multi`]) is
    /// `Malformed` here, exactly as before multi-picture support, so existing callers
    /// never silently drop the trailing pictures: use the multi entry point for those.
    /// Malformed input returns `Err` (never panics on the paths the tests exercise; see
    /// the module header for the guard design and its stated limits). Structural
    /// pre-validation and multi-picture rejections leave parser state untouched.
    pub fn parse_access_unit(&mut self, au: &[u8]) -> Result<Av1PictureInfo, ParseError> {
        let mut obus = std::mem::take(&mut self.obus_scratch);
        let result = (|| {
            walk_obus_into(au, &mut obus)?;
            let mut picture_starts = 0usize;
            for obu in &obus {
                if obu.obu_type == 3 || obu.obu_type == 6 {
                    picture_starts += 1;
                    if picture_starts > 1 {
                        return Err(ParseError::Malformed(
                            "more than one picture in the access unit".into(),
                        ));
                    }
                }
            }
            let mut pictures = self.parse_inner_checked(au, &obus)?;
            if pictures.len() != 1 {
                return Err(ParseError::Malformed(
                    "more than one picture in the access unit".into(),
                ));
            }
            Ok(pictures.remove(0))
        })();
        self.obus_scratch = obus;
        result
    }

    /// Parses one low-overhead OBU access unit into every picture it carries, in decode
    /// order. Encoders with picture reordering pack hidden reference frames and
    /// `show_existing_frame` headers presenting them into a single access unit; each
    /// picture gets the sequence parameters in force when it completes (a sequence
    /// header between pictures applies to the later ones).
    pub fn parse_access_unit_multi(
        &mut self,
        au: &[u8],
    ) -> Result<Vec<Av1PictureInfo>, ParseError> {
        let mut obus = std::mem::take(&mut self.obus_scratch);
        let result = (|| {
            walk_obus_into(au, &mut obus)?;
            self.parse_inner_checked(au, &obus)
        })();
        self.obus_scratch = obus;
        result
    }

    fn parse_inner_checked(
        &mut self,
        au: &[u8],
        obus: &[WalkedObu],
    ) -> Result<Vec<Av1PictureInfo>, ParseError> {
        let mut opened_header = false;
        let result = self.parse_inner(au, obus, &mut opened_header);
        if result.is_err() && opened_header {
            self.clear_incomplete_frame_header();
        }
        result
    }

    fn clear_incomplete_frame_header(&mut self) {
        // A Temporal Delimiter OBU clears `cros.seen_frame_header` without altering
        // `sequence_header` or `ref_info`, preventing a mid-AU failure from leaking a stale
        // `last_frame_header` into the next access unit if it omits a temporal delimiter.
        if let Ok(ObuAction::Process(td)) = self.cros.read_obu(&[0x12, 0x00]) {
            let _ = self.cros.parse_obu(td);
        }
    }

    fn parse_inner(
        &mut self,
        au: &[u8],
        obus: &[WalkedObu],
        opened_header: &mut bool,
    ) -> Result<Vec<Av1PictureInfo>, ParseError> {
        let mut pending: Option<CrosFrameHeader> = None;
        let mut pending_header_range: Option<Range<usize>> = None;
        let mut pending_snapshot: [Option<u32>; NUM_REF_FRAMES] = [None; NUM_REF_FRAMES];
        let mut pending_frame_ids: [u32; NUM_REF_FRAMES] = [0; NUM_REF_FRAMES];
        let mut pending_sei = crate::native_decode::hdr::SeiMetadata::default();
        let mut pictures: Vec<Av1PictureInfo> = Vec::new();
        let mut tile_groups: Vec<Av1TileGroupInfo> = Vec::new();

        for walked in obus {
            let rewritten_seq;
            let (obu_slice, expected_len) = if walked.obu_type == 1 {
                if let Some(scanned) = &walked.timing_override {
                    rewritten_seq = strip_sequence_header_timing(
                        &au[walked.range.clone()],
                        walked.payload_range.start - walked.range.start,
                        scanned.strip_bits.clone(),
                    )?;
                    (rewritten_seq.as_slice(), rewritten_seq.len())
                } else {
                    (
                        &au[walked.range.start..],
                        walked.range.end - walked.range.start,
                    )
                }
            } else {
                (
                    &au[walked.range.start..],
                    walked.range.end - walked.range.start,
                )
            };
            let obu = match self
                .cros
                .read_obu(obu_slice)
                .map_err(|e| ParseError::Malformed(brief(e)))?
            {
                ObuAction::Process(obu) => obu,
                // cros drops extension OBUs outside the chosen operating point; the
                // walked length (not cros's header-only drop length) advances us.
                ObuAction::Drop(_) => continue,
            };
            if obu.bytes_used != expected_len {
                return Err(ParseError::Malformed(
                    "cros and the OBU walk disagree on an OBU length".into(),
                ));
            }
            match walked.obu_type {
                1 => {
                    // Sequence header. Between pictures of a multi-picture access
                    // unit it applies to the pictures that follow it.
                    if pending.is_some() {
                        return Err(ParseError::Malformed(
                            "sequence header in the middle of a picture".into(),
                        ));
                    }
                    match self.cros.parse_obu(obu) {
                        Ok(ParsedObu::SequenceHeader(seq)) => {
                            let mut params = map_seq_params(&seq);
                            if let Some(scanned) = &walked.timing_override {
                                params.timing_info_present_flag = true;
                                params.timing_info = Some(scanned.timing.clone());
                            }
                            // AV1 permits repeating an identical sequence header within a coded
                            // video sequence; only reset reference mirrors on an actual sequence
                            // boundary so repeated headers do not erase live reference IDs/hints.
                            if self.params.as_ref() != Some(&params) {
                                self.slot_order_hints = [None; NUM_REF_FRAMES];
                                self.slot_frame_ids = [0; NUM_REF_FRAMES];
                            }
                            self.params = Some(params);
                        }
                        Ok(_) => {
                            return Err(ParseError::Malformed(
                                "sequence header OBU did not produce a sequence header".into(),
                            ));
                        }
                        Err(e) => return Err(ParseError::Malformed(brief(e))),
                    }
                }
                2 => {
                    // Temporal delimiter: at the start of the access unit, or
                    // between two complete pictures of a multi-picture unit.
                    if pending.is_some() {
                        return Err(ParseError::Malformed(
                            "temporal delimiter in the middle of a picture".into(),
                        ));
                    }
                    self.cros
                        .parse_obu(obu)
                        .map_err(|e| ParseError::Malformed(brief(e)))?;
                }
                3 => {
                    // Frame header OBU.
                    if pending.is_some() {
                        return Err(ParseError::Malformed(
                            "a second picture starts before the previous picture \
                             is complete"
                                .into(),
                        ));
                    }
                    if self.params.is_none() {
                        return Err(ParseError::MissingParameterSets);
                    }
                    // `cros.parse_frame_header_obu` sets `seen_frame_header = true` before
                    // parsing completes, so mark `opened_header` before calling into `cros`.
                    *opened_header = true;
                    let fh = match self.cros.parse_obu(obu) {
                        Ok(ParsedObu::FrameHeader(fh)) => fh,
                        Ok(_) => {
                            return Err(ParseError::Malformed(
                                "frame header OBU did not produce a frame header".into(),
                            ));
                        }
                        Err(e) => return Err(ParseError::Malformed(brief(e))),
                    };
                    pending_snapshot = self.slot_order_hints;
                    pending_frame_ids = self.slot_frame_ids;
                    if fh.show_existing_frame {
                        *opened_header = false;
                        let cros_fh = self.prepare_cros_ref_update(&fh);
                        self.cros
                            .ref_frame_update(&cros_fh)
                            .map_err(|e| ParseError::Malformed(brief(e)))?;
                        self.apply_refresh(&fh);
                        let frame_ids_present = self
                            .params
                            .as_ref()
                            .is_some_and(|p| p.frame_id_numbers_present_flag);
                        let frame = map_frame_info(
                            &fh,
                            &pending_snapshot,
                            &pending_frame_ids,
                            frame_ids_present,
                            walked.range.clone(),
                        );
                        pictures.push(self.completed_picture(
                            frame,
                            std::mem::take(&mut tile_groups),
                            std::mem::take(&mut pending_sei),
                        )?);
                    } else {
                        pending_header_range = Some(walked.range.clone());
                        pending = Some(fh);
                    }
                }
                6 => {
                    // Frame OBU: header plus embedded tile group.
                    if pending.is_some() {
                        return Err(ParseError::Malformed(
                            "a second picture starts before the previous picture \
                             is complete"
                                .into(),
                        ));
                    }
                    if self.params.is_none() {
                        return Err(ParseError::MissingParameterSets);
                    }
                    // Parse just the header on `self.cros` first to learn `header_bytes`
                    // + tile grid, walk the tile group ourselves, and then let `parse_obu`
                    // reuse `seen_frame_header`/`last_frame_header` to parse the tile group.
                    // `cros.parse_frame_header_obu` sets `seen_frame_header = true` up front,
                    // so mark `opened_header` before calling it.
                    *opened_header = true;
                    let probed = self
                        .cros
                        .parse_frame_header_obu(&obu)
                        .map_err(|e| ParseError::Malformed(brief(e)))?;
                    *opened_header = !probed.show_existing_frame;
                    let header_bytes = probed.header_bytes;
                    let payload = &au[walked.payload_range.clone()];
                    let tg_data = payload.get(header_bytes..).ok_or_else(|| {
                        ParseError::Malformed("frame header overruns its frame OBU".into())
                    })?;
                    let walk = walk_tile_group(tg_data, &probed.tile_info)?;
                    let snapshot = self.slot_order_hints;
                    let frame_ids_snapshot = self.slot_frame_ids;
                    let frame_obu = match self.cros.parse_obu(obu) {
                        Ok(ParsedObu::Frame(frame)) => frame,
                        Ok(_) => {
                            return Err(ParseError::Malformed(
                                "frame OBU did not produce a frame".into(),
                            ));
                        }
                        Err(e) => return Err(ParseError::Malformed(brief(e))),
                    };
                    check_tile_group(&frame_obu.tile_group, &walk)?;
                    tile_groups.push(tile_group_info(
                        &walk,
                        &probed.tile_info,
                        walked.payload_range.start + header_bytes..walked.payload_range.end,
                        walked.payload_range.start + header_bytes,
                    ));
                    let fh = frame_obu.header;
                    if walk.tg_end + 1 == walk_tiles_total(&probed.tile_info) {
                        *opened_header = false;
                        let cros_fh = self.prepare_cros_ref_update(&fh);
                        self.cros
                            .ref_frame_update(&cros_fh)
                            .map_err(|e| ParseError::Malformed(brief(e)))?;
                        self.apply_refresh(&fh);
                        let frame_ids_present = self
                            .params
                            .as_ref()
                            .is_some_and(|p| p.frame_id_numbers_present_flag);
                        let frame = map_frame_info(
                            &fh,
                            &snapshot,
                            &frame_ids_snapshot,
                            frame_ids_present,
                            walked.range.clone(),
                        );
                        pictures.push(self.completed_picture(
                            frame,
                            std::mem::take(&mut tile_groups),
                            std::mem::take(&mut pending_sei),
                        )?);
                    } else {
                        pending_header_range = Some(walked.range.clone());
                        pending = Some(fh);
                        pending_snapshot = snapshot;
                        pending_frame_ids = frame_ids_snapshot;
                    }
                }
                4 => {
                    // Tile-group OBU.
                    let payload = &au[walked.payload_range.clone()];
                    let (walk, total_tiles) = {
                        let Some(fh) = pending.as_ref() else {
                            return Err(ParseError::Malformed(
                                "tile group OBU without a preceding frame header".into(),
                            ));
                        };
                        (
                            walk_tile_group(payload, &fh.tile_info)?,
                            walk_tiles_total(&fh.tile_info),
                        )
                    };
                    let tg = match self.cros.parse_obu(obu) {
                        Ok(ParsedObu::TileGroup(tg)) => tg,
                        Ok(_) => {
                            return Err(ParseError::Malformed(
                                "tile group OBU did not produce a tile group".into(),
                            ));
                        }
                        Err(e) => return Err(ParseError::Malformed(brief(e))),
                    };
                    check_tile_group(&tg, &walk)?;
                    tile_groups.push(tile_group_info(
                        &walk,
                        &pending.as_ref().expect("checked above").tile_info,
                        walked.range.clone(),
                        walked.payload_range.start,
                    ));
                    if walk.tg_end + 1 == total_tiles {
                        *opened_header = false;
                        let fh = pending.take().expect("checked above");
                        let header_range = pending_header_range
                            .take()
                            .expect("pending carries its range");
                        let cros_fh = self.prepare_cros_ref_update(&fh);
                        self.cros
                            .ref_frame_update(&cros_fh)
                            .map_err(|e| ParseError::Malformed(brief(e)))?;
                        self.apply_refresh(&fh);
                        let frame_ids_present = self
                            .params
                            .as_ref()
                            .is_some_and(|p| p.frame_id_numbers_present_flag);
                        let frame = map_frame_info(
                            &fh,
                            &pending_snapshot,
                            &pending_frame_ids,
                            frame_ids_present,
                            header_range,
                        );
                        pictures.push(self.completed_picture(
                            frame,
                            std::mem::take(&mut tile_groups),
                            std::mem::take(&mut pending_sei),
                        )?);
                    }
                }
                5 => {
                    // Metadata OBU: extract HDR10+ and Dolby Vision 10.1 T.35 payloads so native
                    // AV1 pipelines report dynamic HDR and bypass HDR10 3D LUTs on Dolby Vision.
                    let meta = crate::native_decode::hdr::av1_metadata_obu_sei(
                        &au[walked.payload_range.clone()],
                    );
                    if pending_sei.hdr10_plus_peak.is_none() {
                        pending_sei.hdr10_plus_peak = meta.hdr10_plus_peak;
                    }
                    if pending_sei.dolby_vision.is_none() {
                        pending_sei.dolby_vision = meta.dolby_vision;
                    }
                    self.cros
                        .parse_obu(obu)
                        .map_err(|e| ParseError::Malformed(brief(e)))?;
                }
                _ => {
                    // Redundant frame header (7), tile list (8), reserved and padding OBUs:
                    // cros accepts them without payload parsing; tile/picture state is untouched.
                    self.cros
                        .parse_obu(obu)
                        .map_err(|e| ParseError::Malformed(brief(e)))?;
                }
            }
        }

        if pending.is_some() {
            return Err(ParseError::Malformed(
                "incomplete picture: tile groups are missing".into(),
            ));
        }
        if pictures.is_empty() {
            return Err(ParseError::NoVclNal);
        }
        Ok(pictures)
    }

    /// Builds the info for one completed picture with the sequence parameters
    /// in force at its completion (a sequence header between pictures of one
    /// access unit therefore applies only to the pictures after it).
    fn completed_picture(
        &self,
        frame: Av1FrameInfo,
        tile_groups: Vec<Av1TileGroupInfo>,
        sei: crate::native_decode::hdr::SeiMetadata,
    ) -> Result<Av1PictureInfo, ParseError> {
        let params = self
            .params
            .clone()
            .ok_or(ParseError::MissingParameterSets)?;
        let slice_ranges = tile_groups.iter().map(|tg| tg.obu_range.clone()).collect();
        Ok(Av1PictureInfo {
            codec: Codec::Av1,
            params,
            frame,
            tile_groups,
            slice_ranges,
            sei,
        })
    }

    /// Normalizes a parsed `cros-codecs` frame header before calling `cros.ref_frame_update`:
    /// - Pinned `cros-codecs 0.0.6` (`parser.rs:3946`) saves `fh.display_frame_id` (always 0 on
    ///   coded frames) into `ref_info.display_frame_id`, then validates `show_existing_frame`
    ///   against `ref_info.display_frame_id` (`parser.rs:3329`), breaking nonzero frame IDs.
    /// - Its `load_reference_frame` also omits `order_hint` and `current_frame_id`, so showing an
    ///   existing keyframe (`refresh_frame_flags == 0xFF`) would otherwise overwrite `cros`'s
    ///   eight reference slots with zero `order_hint` and zero `ref_frame_id`.
    fn prepare_cros_ref_update(&self, fh: &CrosFrameHeader) -> CrosFrameHeader {
        let mut normalized = fh.clone();
        if normalized.show_existing_frame {
            let idx = normalized.frame_to_show_map_idx as usize;
            if let Some(hint) = self.slot_order_hints[idx] {
                normalized.order_hint = hint;
            }
            let frame_id = self.slot_frame_ids[idx];
            normalized.current_frame_id = frame_id;
            normalized.display_frame_id = frame_id;
        } else {
            normalized.display_frame_id = normalized.current_frame_id;
        }
        normalized
    }

    /// The slot-mirror half of cros's `ref_frame_update` (same early-out).
    fn apply_refresh(&mut self, fh: &CrosFrameHeader) {
        if fh.show_existing_frame && fh.frame_type != CrosFrameType::KeyFrame {
            return;
        }
        let refreshed_order_hint = if fh.show_existing_frame {
            self.slot_order_hints[fh.frame_to_show_map_idx as usize].unwrap_or(fh.order_hint)
        } else {
            fh.order_hint
        };
        let refreshed_frame_id = if fh.show_existing_frame {
            self.slot_frame_ids[fh.frame_to_show_map_idx as usize]
        } else {
            fh.current_frame_id
        };
        for slot in 0..NUM_REF_FRAMES {
            if (fh.refresh_frame_flags >> slot) & 1 != 0 {
                self.slot_order_hints[slot] = Some(refreshed_order_hint);
                self.slot_frame_ids[slot] = refreshed_frame_id;
            }
        }
    }
}

/// Trims a cros-codecs error string to a bounded message for `ParseError::Malformed`.
fn brief(error: String) -> String {
    error.chars().take(160).collect()
}

/// The structural OBU walk: every OBU in the access unit must fit, carry a clean header
/// and a sized payload, and (for sequence headers) pass the sequence pre-scan guards.
/// Runs before any cros call on this access unit (see the module header).
fn walk_obus_into(au: &[u8], obus: &mut Vec<WalkedObu>) -> Result<(), ParseError> {
    obus.clear();
    let mut pos = 0usize;
    while pos < au.len() {
        let start = pos;
        let header = au[pos];
        pos += 1;
        if header >> 7 != 0 {
            return Err(ParseError::Malformed("AV1 OBU forbidden bit set".into()));
        }
        let obu_type = (header >> 3) & 0xF;
        let extension_flag = (header >> 2) & 1;
        let has_size_field = (header >> 1) & 1;
        if header & 1 != 0 {
            // cros asserts this bit is zero (parser.rs parse_obu_header).
            return Err(ParseError::Malformed("AV1 OBU reserved bit set".into()));
        }
        if extension_flag == 1 {
            if pos >= au.len() {
                return Err(ParseError::Malformed(
                    "truncated AV1 OBU extension header".into(),
                ));
            }
            pos += 1;
        }
        if has_size_field == 0 {
            // Low-overhead streams always size their OBUs; cros asserts it too.
            return Err(ParseError::Malformed("AV1 OBU without a size field".into()));
        }
        // leb128 size: at most 8 bytes, must terminate inside the access unit.
        let mut size: u64 = 0;
        let mut count = 0u32;
        loop {
            let Some(&byte) = au.get(pos) else {
                return Err(ParseError::Malformed("truncated AV1 leb128 size".into()));
            };
            pos += 1;
            if count >= 8 {
                return Err(ParseError::Malformed("AV1 leb128 size too long".into()));
            }
            size |= u64::from(byte & 0x7F) << (7 * count);
            count += 1;
            if byte & 0x80 == 0 {
                break;
            }
            if count == 8 {
                return Err(ParseError::Malformed("AV1 leb128 size too long".into()));
            }
        }
        let payload_start = pos;
        let payload_end = payload_start
            .checked_add(usize::try_from(size).map_err(|_| {
                ParseError::Malformed("AV1 OBU size overflows the access unit".into())
            })?)
            .ok_or_else(|| {
                ParseError::Malformed("AV1 OBU size overflows the access unit".into())
            })?;
        if payload_end > au.len() {
            return Err(ParseError::Malformed(
                "AV1 OBU size overruns the access unit".into(),
            ));
        }
        let timing_override = if obu_type == 1 {
            scan_sequence_header(&au[payload_start..payload_end])?
        } else {
            None
        };
        obus.push(WalkedObu {
            obu_type,
            range: start..payload_end,
            payload_range: payload_start..payload_end,
            timing_override,
        });
        pos = payload_end;
    }
    Ok(())
}

#[cfg(test)]
fn walk_obus(au: &[u8]) -> Result<Vec<WalkedObu>, ParseError> {
    let mut obus = Vec::new();
    walk_obus_into(au, &mut obus)?;
    Ok(obus)
}

/// Minimal MSB-first bit reader for the pre-scans; every read is bounds-checked.
struct BitScan<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitScan<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read(&mut self, bits: usize) -> Result<u32, ParseError> {
        let mut value = 0u32;
        for _ in 0..bits {
            let byte = self
                .data
                .get(self.pos / 8)
                .ok_or_else(|| ParseError::Malformed("truncated AV1 header in pre-scan".into()))?;
            let bit = (byte >> (7 - (self.pos % 8))) & 1;
            value = (value << 1) | u32::from(bit);
            self.pos += 1;
        }
        Ok(value)
    }

    fn skip(&mut self, bits: usize) -> Result<(), ParseError> {
        self.read(bits)?;
        Ok(())
    }

    fn read_uvlc(&mut self) -> Result<u32, ParseError> {
        let mut leading_zeroes = 0usize;
        loop {
            if self.read(1)? != 0 {
                break;
            }
            leading_zeroes += 1;
            if leading_zeroes > 32 || self.pos > self.data.len() * 8 {
                return Err(ParseError::Malformed(
                    "AV1 uvlc in pre-scan too long".into(),
                ));
            }
        }
        if leading_zeroes >= 32 {
            return Ok(u32::MAX);
        }
        let value = self.read(leading_zeroes)?;
        Ok(value.wrapping_add((1u32 << leading_zeroes) - 1))
    }
}

/// The sequence-header pre-scan: rejects decoder-model sequences (guard 2) and maximum
/// frame dimensions that would overflow cros's fixed tile arrays (guard 3), and extracts
/// `timing_info()` so `cros-codecs` 0.0.6's 31-bit reader limit on the 32-bit timing
/// fields can be bypassed without losing timing metadata. Reads only the syntax up to
/// `use_128x128_superblock`, which is all the guards need.
fn scan_sequence_header(payload: &[u8]) -> Result<Option<ScannedTimingInfo>, ParseError> {
    let mut r = BitScan::new(payload);
    r.read(3)?; // seq_profile
    r.read(1)?; // still_picture
    let reduced_still_picture_header = r.read(1)? == 1;
    let (max_frame_width_minus_1, max_frame_height_minus_1);
    let mut timing_override = None;
    if reduced_still_picture_header {
        r.read(5)?; // operating_points[0].seq_level_idx
        let width_bits_minus_1 = r.read(4)?;
        let height_bits_minus_1 = r.read(4)?;
        max_frame_width_minus_1 = r.read(usize::try_from(width_bits_minus_1).unwrap_or(0) + 1)?;
        max_frame_height_minus_1 = r.read(usize::try_from(height_bits_minus_1).unwrap_or(0) + 1)?;
    } else {
        if r.read(1)? == 1 {
            // timing_info_present_flag (bit 5 of payload).
            let strip_start = r.pos;
            let num_units_in_display_tick = r.read(32)?;
            let time_scale = r.read(32)?;
            if num_units_in_display_tick == 0 || time_scale == 0 {
                return Err(ParseError::Malformed(
                    "AV1 timing_info num_units_in_display_tick and time_scale must be non-zero"
                        .into(),
                ));
            }
            let equal_picture_interval = r.read(1)? == 1;
            let num_ticks_per_picture_minus_1 = if equal_picture_interval {
                let value = r.read_uvlc()?;
                if value == u32::MAX {
                    return Err(ParseError::Malformed(
                        "AV1 timing_info num_ticks_per_picture_minus_1 must be < 2^32 - 1".into(),
                    ));
                }
                value
            } else {
                0
            };
            if r.read(1)? == 1 {
                // decoder_model_info_present_flag: cros indexes an empty Vec with the
                // buffer-removal times of such streams (module header, guard 2).
                return Err(ParseError::Malformed(
                    "AV1 sequence signals decoder model info (parser panic guard)".into(),
                ));
            }
            let strip_end = r.pos;
            timing_override = Some(ScannedTimingInfo {
                timing: Av1TimingInfo {
                    num_units_in_display_tick,
                    time_scale,
                    equal_picture_interval,
                    num_ticks_per_picture_minus_1,
                },
                strip_bits: strip_start..strip_end,
            });
        }
        let initial_display_delay_present = r.read(1)?;
        let operating_points_cnt_minus_1 = r.read(5)?;
        for _ in 0..=operating_points_cnt_minus_1 {
            r.skip(12)?; // operating_point_idc
            let level = r.read(5)?;
            if level > 7 {
                r.skip(1)?; // seq_tier
            }
            // decoder_model_present_for_this_op cannot be set (guard above returned).
            if initial_display_delay_present == 1 && r.read(1)? == 1 {
                r.skip(4)?; // initial_display_delay_minus_1
            }
        }
        let width_bits_minus_1 = r.read(4)?;
        let height_bits_minus_1 = r.read(4)?;
        max_frame_width_minus_1 = r.read(usize::try_from(width_bits_minus_1).unwrap_or(0) + 1)?;
        max_frame_height_minus_1 = r.read(usize::try_from(height_bits_minus_1).unwrap_or(0) + 1)?;
        if r.read(1)? == 1 {
            // frame_id_numbers_present_flag
            r.skip(4)?;
            r.skip(3)?;
        }
    }
    let use_128x128_superblock = r.read(1)? == 1;
    let max_dim = if use_128x128_superblock { 8192 } else { 4096 };
    if max_frame_width_minus_1 >= max_dim || max_frame_height_minus_1 >= max_dim {
        return Err(ParseError::Malformed(
            "AV1 max frame dimensions exceed the tile-array panic guard".into(),
        ));
    }
    Ok(timing_override)
}

/// Rewrites a sequence-header OBU with `timing_info_present_flag` cleared and the
/// `[strip_bits.start..strip_bits.end)` `timing_info() + decoder_model_info_present_flag`
/// bits removed so `cros-codecs` 0.0.6 can parse the remaining sequence syntax without
/// hitting its 31-bit reader limit. Outside `parse_timing_info`, `cros` only inspects
/// `timing_info` when `decoder_model_info_present_flag` is set (already refused by guard 2).
fn strip_sequence_header_timing(
    obu: &[u8],
    payload_offset: usize,
    strip_bits: Range<usize>,
) -> Result<Vec<u8>, ParseError> {
    let header_len = if obu.first().is_some_and(|&b| b & 0x04 != 0) {
        2
    } else {
        1
    };
    let payload = obu.get(payload_offset..).ok_or_else(|| {
        ParseError::Malformed("AV1 sequence header payload offset out of range".into())
    })?;
    let last_nz = payload.iter().rposition(|&b| b != 0).ok_or_else(|| {
        ParseError::Malformed("AV1 sequence header missing trailing_one_bit".into())
    })?;
    let trailing_one_bit = last_nz * 8 + (7 - payload[last_nz].trailing_zeros() as usize);
    if strip_bits.start != 6 || strip_bits.end > trailing_one_bit {
        return Err(ParseError::Malformed(
            "truncated AV1 sequence header after timing_info".into(),
        ));
    }

    let mut new_payload = Vec::with_capacity(payload.len());
    let mut cur_byte = 0u8;
    let mut bits_in_byte = 0u8;
    let mut push_bit = |bit: u8| {
        cur_byte = (cur_byte << 1) | (bit & 1);
        bits_in_byte += 1;
        if bits_in_byte == 8 {
            new_payload.push(cur_byte);
            cur_byte = 0;
            bits_in_byte = 0;
        }
    };
    let bit_at = |pos: usize| (payload[pos / 8] >> (7 - (pos % 8))) & 1;

    // seq_profile (3), still_picture (1), reduced_still_picture_header (1)
    for pos in 0..5 {
        push_bit(bit_at(pos));
    }
    // timing_info_present_flag = 0
    push_bit(0);
    // Everything after decoder_model_info_present_flag through trailing_one_bit.
    for pos in strip_bits.end..=trailing_one_bit {
        push_bit(bit_at(pos));
    }
    if bits_in_byte > 0 {
        new_payload.push(cur_byte << (8 - bits_in_byte));
    }

    let mut out = Vec::with_capacity(header_len + 5 + new_payload.len());
    out.extend_from_slice(&obu[..header_len]);
    let mut size = new_payload.len();
    loop {
        let mut byte = (size & 0x7F) as u8;
        size >>= 7;
        if size != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if size == 0 {
            break;
        }
    }
    out.extend_from_slice(&new_payload);
    Ok(out)
}

/// Total tiles in the grid (checked; the caller validated the grid via the header parse).
fn walk_tiles_total(tile_info: &CrosTileInfo) -> u32 {
    tile_info.tile_cols.saturating_mul(tile_info.tile_rows)
}

/// The tile-group walk (module header, guard 4): mirrors the AV1 tile_group_obu syntax
/// with checked arithmetic. `data` is the tile-group payload (for a frame OBU, the bytes
/// after the frame header). Returns tile offsets relative to `data`.
fn walk_tile_group(data: &[u8], tile_info: &CrosTileInfo) -> Result<TileWalk, ParseError> {
    let num_tiles = tile_info
        .tile_cols
        .checked_mul(tile_info.tile_rows)
        .ok_or_else(|| ParseError::Malformed("AV1 tile count overflows".into()))?;
    if num_tiles == 0 || tile_info.tile_cols == 0 {
        return Err(ParseError::Malformed("AV1 tile info with no tiles".into()));
    }
    let mut r = BitScan::new(data);
    let mut present = false;
    let (mut tg_start, mut tg_end) = (0u32, num_tiles - 1);
    if num_tiles > 1 {
        present = r.read(1)? == 1;
        if present {
            let tile_bits = (tile_info.tile_cols_log2 + tile_info.tile_rows_log2) as usize;
            tg_start = r.read(tile_bits)?;
            tg_end = r.read(tile_bits)?;
        }
    }
    // byte_alignment: pad to the next byte boundary.
    let header_bytes = r.pos.div_ceil(8);
    if header_bytes > data.len() {
        return Err(ParseError::Malformed(
            "truncated AV1 tile group header".into(),
        ));
    }
    if tg_start > tg_end || tg_end >= num_tiles {
        return Err(ParseError::Malformed(
            "AV1 tile group start/end out of range".into(),
        ));
    }
    let mut tiles = Vec::new();
    let mut pos = header_bytes;
    let mut tile_num = tg_start;
    loop {
        let tile_row = tile_num / tile_info.tile_cols;
        let tile_col = tile_num % tile_info.tile_cols;
        if tile_num == tg_end {
            tiles.push(TileWalkEntry {
                tile_index: tile_num,
                tile_row,
                tile_col,
                offset: pos,
                size: data.len() - pos,
            });
            break;
        }
        let size_bytes = tile_info.tile_size_bytes as usize;
        if size_bytes == 0 {
            return Err(ParseError::Malformed(
                "AV1 tile size field missing for a multi-tile group".into(),
            ));
        }
        let size_field = data
            .get(pos..pos + size_bytes)
            .ok_or_else(|| ParseError::Malformed("truncated AV1 tile size field".into()))?;
        let mut tile_size: u64 = 0;
        for (i, &byte) in size_field.iter().enumerate() {
            tile_size |= u64::from(byte) << (8 * i);
        }
        tile_size += 1;
        let tile_size = usize::try_from(tile_size)
            .map_err(|_| ParseError::Malformed("AV1 tile size overflows usize".into()))?;
        pos += size_bytes;
        if tile_size > data.len() - pos {
            return Err(ParseError::Malformed(
                "AV1 tile size overruns its tile group".into(),
            ));
        }
        tiles.push(TileWalkEntry {
            tile_index: tile_num,
            tile_row,
            tile_col,
            offset: pos,
            size: tile_size,
        });
        pos += tile_size;
        tile_num += 1;
    }
    Ok(TileWalk {
        tile_start_and_end_present_flag: present,
        tg_start,
        tg_end,
        tiles,
    })
}

/// Cross-checks cros's tile list against the walk; any disagreement is a parse error
/// (the walk is the authority for ranges).
fn check_tile_group(
    tg: &cros_codecs::codec::av1::parser::TileGroupObu<'_>,
    walk: &TileWalk,
) -> Result<(), ParseError> {
    if tg.tile_start_and_end_present_flag != walk.tile_start_and_end_present_flag
        || tg.tg_start != walk.tg_start
        || tg.tg_end != walk.tg_end
        || tg.tiles.len() != walk.tiles.len()
    {
        return Err(ParseError::Malformed(
            "tile group walk disagrees with the parser".into(),
        ));
    }
    for (want, got) in walk.tiles.iter().zip(tg.tiles.iter()) {
        if got.tile_offset as usize != want.offset
            || got.tile_size as usize != want.size
            || got.tile_row != want.tile_row
            || got.tile_col != want.tile_col
        {
            return Err(ParseError::Malformed(
                "tile group walk disagrees with the parser".into(),
            ));
        }
    }
    Ok(())
}

/// Builds the `Av1TileGroupInfo` for one walked group. `base` is the AU offset of
/// `data`'s first byte; `obu_range` is stored verbatim.
fn tile_group_info(
    walk: &TileWalk,
    tile_info: &CrosTileInfo,
    obu_range: Range<usize>,
    base: usize,
) -> Av1TileGroupInfo {
    let tiles = walk
        .tiles
        .iter()
        .map(|tile| {
            let row = tile.tile_row as usize;
            let col = tile.tile_col as usize;
            Av1TileRange {
                tile_index: tile.tile_index,
                tile_row: tile.tile_row,
                tile_col: tile.tile_col,
                mi_row_start: tile_info.mi_row_starts.get(row).copied().unwrap_or(0),
                mi_row_end: tile_info.mi_row_starts.get(row + 1).copied().unwrap_or(0),
                mi_col_start: tile_info.mi_col_starts.get(col).copied().unwrap_or(0),
                mi_col_end: tile_info.mi_col_starts.get(col + 1).copied().unwrap_or(0),
                range: base + tile.offset..base + tile.offset + tile.size,
            }
        })
        .collect();
    Av1TileGroupInfo {
        obu_range,
        tile_start_and_end_present_flag: walk.tile_start_and_end_present_flag,
        tg_start: walk.tg_start,
        tg_end: walk.tg_end,
        tiles,
    }
}

fn map_seq_params(seq: &CrosSequence) -> Av1SeqParams {
    let cc = &seq.color_config;
    let bit_depth = match seq.bit_depth {
        BitDepth::Depth8 => 8,
        BitDepth::Depth10 => 10,
        BitDepth::Depth12 => 12,
    };
    Av1SeqParams {
        seq_profile: seq.seq_profile as u8,
        still_picture: seq.still_picture,
        reduced_still_picture_header: seq.reduced_still_picture_header,
        frame_width_bits_minus_1: seq.frame_width_bits_minus_1,
        frame_height_bits_minus_1: seq.frame_height_bits_minus_1,
        max_frame_width: u32::from(seq.max_frame_width_minus_1) + 1,
        max_frame_height: u32::from(seq.max_frame_height_minus_1) + 1,
        frame_id_numbers_present_flag: seq.frame_id_numbers_present_flag,
        delta_frame_id_length_minus_2: seq.delta_frame_id_length_minus_2,
        additional_frame_id_length_minus_1: seq.additional_frame_id_length_minus_1,
        use_128x128_superblock: seq.use_128x128_superblock,
        enable_filter_intra: seq.enable_filter_intra,
        enable_intra_edge_filter: seq.enable_intra_edge_filter,
        enable_interintra_compound: seq.enable_interintra_compound,
        enable_masked_compound: seq.enable_masked_compound,
        enable_warped_motion: seq.enable_warped_motion,
        enable_order_hint: seq.enable_order_hint,
        enable_dual_filter: seq.enable_dual_filter,
        enable_jnt_comp: seq.enable_jnt_comp,
        enable_ref_frame_mvs: seq.enable_ref_frame_mvs,
        seq_choose_screen_content_tools: seq.seq_choose_screen_content_tools,
        seq_force_screen_content_tools: seq.seq_force_screen_content_tools,
        seq_choose_integer_mv: seq.seq_choose_integer_mv,
        seq_force_integer_mv: seq.seq_force_integer_mv,
        order_hint_bits_minus_1: seq.order_hint_bits_minus_1,
        order_hint_bits: seq.order_hint_bits,
        enable_superres: seq.enable_superres,
        enable_cdef: seq.enable_cdef,
        enable_restoration: seq.enable_restoration,
        film_grain_params_present: seq.film_grain_params_present,
        operating_points_cnt_minus_1: seq.operating_points_cnt_minus_1,
        operating_points: seq
            .operating_points
            .iter()
            .take(seq.operating_points_cnt_minus_1 as usize + 1)
            .map(|op| Av1OperatingPoint {
                seq_level_idx: op.seq_level_idx,
                seq_tier: op.seq_tier,
                idc: op.idc,
                decoder_model_present_for_this_op: op.decoder_model_present_for_this_op,
                decoder_buffer_delay: op.decoder_buffer_delay,
                encoder_buffer_delay: op.encoder_buffer_delay,
                low_delay_mode_flag: op.low_delay_mode_flag,
                initial_display_delay_present_for_this_op: op
                    .initial_display_delay_present_for_this_op,
                initial_display_delay_minus_1: op.initial_display_delay_minus_1,
            })
            .collect(),
        timing_info_present_flag: seq.timing_info_present_flag,
        timing_info: seq.timing_info_present_flag.then(|| {
            let ti = &seq.timing_info;
            Av1TimingInfo {
                num_units_in_display_tick: ti.num_units_in_display_tick,
                time_scale: ti.time_scale,
                equal_picture_interval: ti.equal_picture_interval,
                num_ticks_per_picture_minus_1: ti.num_ticks_per_picture_minus_1,
            }
        }),
        decoder_model_info_present_flag: seq.decoder_model_info_present_flag,
        decoder_model_info: seq.decoder_model_info_present_flag.then(|| {
            let dm = &seq.decoder_model_info;
            Av1DecoderModelInfo {
                buffer_delay_length_minus_1: dm.buffer_delay_length_minus_1,
                num_units_in_decoding_tick: dm.num_units_in_decoding_tick,
                buffer_removal_time_length_minus_1: dm.buffer_removal_time_length_minus_1,
                frame_presentation_time_length_minus_1: dm.frame_presentation_time_length_minus_1,
            }
        }),
        initial_display_delay_present_flag: seq.initial_display_delay_present_flag,
        color_description_present_flag: cc.color_description_present_flag,
        color_primaries: cc.color_primaries as u8,
        transfer_characteristics: cc.transfer_characteristics as u8,
        matrix_coefficients: cc.matrix_coefficients as u8,
        color_range: cc.color_range,
        mono_chrome: cc.mono_chrome,
        chroma_subsampling_x: cc.subsampling_x,
        chroma_subsampling_y: cc.subsampling_y,
        chroma_sample_position: cc.chroma_sample_position as u8,
        separate_uv_delta_q: cc.separate_uv_delta_q,
        high_bitdepth: cc.high_bitdepth,
        twelve_bit: cc.twelve_bit,
        bit_depth,
    }
}

fn map_frame_info(
    fh: &CrosFrameHeader,
    slot_snapshot: &[Option<u32>; NUM_REF_FRAMES],
    slot_frame_ids: &[u32; NUM_REF_FRAMES],
    frame_id_numbers_present: bool,
    header_obu_range: Range<usize>,
) -> Av1FrameInfo {
    let primary_ref_slot = if fh.primary_ref_frame != PRIMARY_REF_NONE {
        Some(fh.ref_frame_idx[fh.primary_ref_frame as usize])
    } else {
        None
    };
    let primary_ref_order_hint = primary_ref_slot.and_then(|slot| slot_snapshot[slot as usize]);
    let order_hint = if fh.show_existing_frame {
        slot_snapshot[fh.frame_to_show_map_idx as usize].unwrap_or(fh.order_hint)
    } else {
        fh.order_hint
    };
    let mut expected_frame_id = [0u32; NUM_REF_FRAMES];
    if frame_id_numbers_present
        && !fh.show_existing_frame
        && !matches!(
            fh.frame_type,
            CrosFrameType::KeyFrame | CrosFrameType::IntraOnlyFrame
        )
    {
        for i in 0..7 {
            expected_frame_id[i] = slot_frame_ids[fh.ref_frame_idx[i] as usize];
        }
    }
    let ti = &fh.tile_info;
    Av1FrameInfo {
        frame_type: match fh.frame_type {
            CrosFrameType::KeyFrame => Av1FrameType::KeyFrame,
            CrosFrameType::InterFrame => Av1FrameType::InterFrame,
            CrosFrameType::IntraOnlyFrame => Av1FrameType::IntraOnlyFrame,
            CrosFrameType::SwitchFrame => Av1FrameType::SwitchFrame,
        },
        show_existing_frame: fh.show_existing_frame,
        frame_to_show_map_idx: fh.frame_to_show_map_idx,
        show_frame: fh.show_frame,
        showable_frame: fh.showable_frame,
        order_hint,
        primary_ref_frame: fh.primary_ref_frame,
        primary_ref_slot,
        primary_ref_order_hint,
        refresh_frame_flags: fh.refresh_frame_flags,
        ref_frame_indices: fh.ref_frame_idx,
        ref_order_hint: fh.ref_order_hint,
        slot_order_hints: *slot_snapshot,
        order_hints: fh.order_hints,
        expected_frame_id,
        render_width: fh.render_width,
        render_height: fh.render_height,
        frame_width: fh.frame_width,
        frame_height: fh.frame_height,
        upscaled_width: fh.upscaled_width,
        tile_info: Av1TileInfo {
            uniform_tile_spacing_flag: ti.uniform_tile_spacing_flag,
            tile_cols: ti.tile_cols,
            tile_rows: ti.tile_rows,
            tile_cols_log2: ti.tile_cols_log2,
            tile_rows_log2: ti.tile_rows_log2,
            tile_size_bytes: ti.tile_size_bytes,
            context_update_tile_id: ti.context_update_tile_id,
            width_in_sbs_minus_1: ti
                .width_in_sbs_minus_1
                .iter()
                .take(ti.tile_cols as usize)
                .copied()
                .collect(),
            height_in_sbs_minus_1: ti
                .height_in_sbs_minus_1
                .iter()
                .take(ti.tile_rows as usize)
                .copied()
                .collect(),
            mi_col_starts: ti
                .mi_col_starts
                .iter()
                .take(ti.tile_cols as usize + 1)
                .copied()
                .collect(),
            mi_row_starts: ti
                .mi_row_starts
                .iter()
                .take(ti.tile_rows as usize + 1)
                .copied()
                .collect(),
        },
        error_resilient_mode: fh.error_resilient_mode,
        allow_screen_content_tools: fh.allow_screen_content_tools,
        force_integer_mv: fh.force_integer_mv,
        allow_intrabc: fh.allow_intrabc,
        frame_size_override_flag: fh.frame_size_override_flag,
        render_and_frame_size_different: fh.render_and_frame_size_different,
        disable_cdf_update: fh.disable_cdf_update,
        frame_refs_short_signaling: fh.frame_refs_short_signaling,
        last_frame_idx: fh.last_frame_idx,
        gold_frame_idx: fh.gold_frame_idx,
        current_frame_id: fh.current_frame_id,
        base_q_idx: fh.quantization_params.base_q_idx,
        header_bytes: fh.header_bytes,
        header_obu_range,
        use_superres: fh.use_superres,
        is_filter_switchable: fh.is_filter_switchable,
        allow_high_precision_mv: fh.allow_high_precision_mv,
        is_motion_mode_switchable: fh.is_motion_mode_switchable,
        use_ref_frame_mvs: fh.use_ref_frame_mvs,
        disable_frame_end_update_cdf: fh.disable_frame_end_update_cdf,
        allow_warped_motion: fh.allow_warped_motion,
        reduced_tx_set: fh.reduced_tx_set,
        reference_select: fh.reference_select,
        skip_mode_present: fh.skip_mode_present,
        buffer_removal_time_present_flag: fh.buffer_removal_time_present_flag,
        interpolation_filter: fh.interpolation_filter as u32,
        tx_mode: fh.tx_mode as u32,
        skip_mode_frame: [
            u8::try_from(fh.skip_mode_frame[0]).unwrap_or(u8::MAX),
            u8::try_from(fh.skip_mode_frame[1]).unwrap_or(u8::MAX),
        ],
        superres_denom: fh.superres_denom,
        // `cros-codecs` stores `ref_frame_sign_bias[i]` for `i in 0..7` (LAST_FRAME..ALTREF_FRAME).
        // Shift into AV1 / Vulkan reference-name indices: 0 = INTRA_FRAME (false), 1..=7 = LAST..ALTREF.
        ref_frame_sign_bias: [
            false,
            fh.ref_frame_sign_bias[0],
            fh.ref_frame_sign_bias[1],
            fh.ref_frame_sign_bias[2],
            fh.ref_frame_sign_bias[3],
            fh.ref_frame_sign_bias[4],
            fh.ref_frame_sign_bias[5],
            fh.ref_frame_sign_bias[6],
        ],
        delta_q_present: fh.quantization_params.delta_q_present,
        delta_q_res: fh.quantization_params.delta_q_res,
        diff_uv_delta: fh.quantization_params.diff_uv_delta,
        using_qmatrix: fh.quantization_params.using_qmatrix,
        qm_y: fh.quantization_params.qm_y,
        qm_u: fh.quantization_params.qm_u,
        qm_v: fh.quantization_params.qm_v,
        delta_q_y_dc: fh.quantization_params.delta_q_y_dc,
        delta_q_u_dc: fh.quantization_params.delta_q_u_dc,
        delta_q_u_ac: fh.quantization_params.delta_q_u_ac,
        delta_q_v_dc: fh.quantization_params.delta_q_v_dc,
        delta_q_v_ac: fh.quantization_params.delta_q_v_ac,
        loop_filter: Av1LoopFilterInfo {
            loop_filter_level: fh.loop_filter_params.loop_filter_level,
            loop_filter_sharpness: fh.loop_filter_params.loop_filter_sharpness,
            loop_filter_delta_enabled: fh.loop_filter_params.loop_filter_delta_enabled,
            loop_filter_delta_update: fh.loop_filter_params.loop_filter_delta_update,
            loop_filter_ref_deltas: fh.loop_filter_params.loop_filter_ref_deltas,
            loop_filter_mode_deltas: fh.loop_filter_params.loop_filter_mode_deltas,
            delta_lf_present: fh.loop_filter_params.delta_lf_present,
            delta_lf_res: fh.loop_filter_params.delta_lf_res,
            delta_lf_multi: fh.loop_filter_params.delta_lf_multi,
        },
        segmentation: Av1SegmentationInfo {
            segmentation_enabled: fh.segmentation_params.segmentation_enabled,
            segmentation_update_map: fh.segmentation_params.segmentation_update_map,
            segmentation_temporal_update: fh.segmentation_params.segmentation_temporal_update,
            segmentation_update_data: fh.segmentation_params.segmentation_update_data,
            feature_enabled: fh.segmentation_params.feature_enabled,
            feature_data: fh.segmentation_params.feature_data,
        },
        cdef: Av1CdefInfo {
            cdef_damping: fh.cdef_params.cdef_damping,
            cdef_bits: fh.cdef_params.cdef_bits,
            cdef_y_pri_strength: fh.cdef_params.cdef_y_pri_strength,
            cdef_y_sec_strength: fh.cdef_params.cdef_y_sec_strength,
            cdef_uv_pri_strength: fh.cdef_params.cdef_uv_pri_strength,
            cdef_uv_sec_strength: fh.cdef_params.cdef_uv_sec_strength,
        },
        loop_restoration: Av1LoopRestorationInfo {
            frame_restoration_type: [
                fh.loop_restoration_params.frame_restoration_type[0] as u32,
                fh.loop_restoration_params.frame_restoration_type[1] as u32,
                fh.loop_restoration_params.frame_restoration_type[2] as u32,
            ],
            loop_restoration_size: fh.loop_restoration_params.loop_restoration_size,
            uses_lr: fh.loop_restoration_params.uses_lr,
            uses_chroma_lr: fh.loop_restoration_params.uses_chroma_lr,
        },
        global_motion: Av1GlobalMotionInfo {
            gm_type: std::array::from_fn(|index| fh.global_motion_params.gm_type[index] as u32),
            gm_params: fh.global_motion_params.gm_params,
        },
        film_grain: Av1FilmGrainInfo {
            apply_grain: fh.film_grain_params.apply_grain,
            update_grain: fh.film_grain_params.update_grain,
            chroma_scaling_from_luma: fh.film_grain_params.chroma_scaling_from_luma,
            overlap_flag: fh.film_grain_params.overlap_flag,
            clip_to_restricted_range: fh.film_grain_params.clip_to_restricted_range,
            grain_scaling_minus_8: fh.film_grain_params.grain_scaling_minus_8,
            ar_coeff_lag: fh.film_grain_params.ar_coeff_lag as u8,
            ar_coeff_shift_minus_6: fh.film_grain_params.ar_coeff_shift_minus_6,
            grain_scale_shift: fh.film_grain_params.grain_scale_shift,
            grain_seed: fh.film_grain_params.grain_seed,
            film_grain_params_ref_idx: fh.film_grain_params.film_grain_params_ref_idx,
            num_y_points: fh.film_grain_params.num_y_points,
            point_y_value: fh.film_grain_params.point_y_value,
            point_y_scaling: fh.film_grain_params.point_y_scaling,
            num_cb_points: fh.film_grain_params.num_cb_points,
            point_cb_value: fh.film_grain_params.point_cb_value,
            point_cb_scaling: fh.film_grain_params.point_cb_scaling,
            num_cr_points: fh.film_grain_params.num_cr_points,
            point_cr_value: fh.film_grain_params.point_cr_value,
            point_cr_scaling: fh.film_grain_params.point_cr_scaling,
            ar_coeffs_y_plus_128: fh.film_grain_params.ar_coeffs_y_plus_128,
            ar_coeffs_cb_plus_128: fh.film_grain_params.ar_coeffs_cb_plus_128,
            ar_coeffs_cr_plus_128: fh.film_grain_params.ar_coeffs_cr_plus_128,
            cb_mult: fh.film_grain_params.cb_mult,
            cb_luma_mult: fh.film_grain_params.cb_luma_mult,
            cb_offset: fh.film_grain_params.cb_offset,
            cr_mult: fh.film_grain_params.cr_mult,
            cr_luma_mult: fh.film_grain_params.cr_luma_mult,
            cr_offset: fh.film_grain_params.cr_offset,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::latency_bench::AV1_CLIP;

    /// The SVT-AV1 Profile 0 10-bit fixture (also the Vulkan gate's clip): its mp4
    /// samples pack several coded pictures per sample (hidden frames plus
    /// `show_existing_frame` headers), unlike the low-delay bench clip above.
    const AV1_PROFILE0_10BIT_CLIP: &[u8] =
        include_bytes!("../../tests/fixtures/av1-profile0-10bit.mp4");

    /// Multi-picture access units: every picture in the SVT-AV1 10-bit fixture
    /// parses in decode order (hidden frames and show-existing headers included),
    /// the single-picture API still refuses those units without committing state,
    /// and the shown pictures (coded `show_frame` frames plus show-existing
    /// presentations) run one per sample in display order.
    #[test]
    fn profile0_10bit_clip_multi_picture_access_units_parse() {
        let clip = crate::mp4::read(AV1_PROFILE0_10BIT_CLIP).unwrap();
        assert_eq!(clip.codec, crate::mp4::Codec::Av1);
        let mut parser = Av1Parser::new();
        let mut counts = Vec::new();
        let mut shown_order_hints = Vec::new();
        let mut total = 0usize;
        for (index, au) in clip.samples.iter().enumerate() {
            let pictures = parser
                .parse_access_unit_multi(au)
                .unwrap_or_else(|e| panic!("AU {index}: {e}"));
            assert!(!pictures.is_empty(), "AU {index} carries a picture");
            counts.push(pictures.len());
            for info in &pictures {
                total += 1;
                eprintln!(
                    "AV1 10-bit AU{index} pic: type={:?} show={} showable={} \
                     show_existing={} to_show={} order_hint={} tiles={} \
                     header_range={:?}",
                    info.frame.frame_type,
                    info.frame.show_frame,
                    info.frame.showable_frame,
                    info.frame.show_existing_frame,
                    info.frame.frame_to_show_map_idx,
                    info.frame.order_hint,
                    info.tile_groups.len(),
                    info.frame.header_obu_range,
                );
                assert_eq!(info.params.seq_profile, 0, "AU {index}: profile 0");
                assert_eq!(info.params.bit_depth, 10, "AU {index}: 10-bit");
                assert!(
                    info.frame.header_obu_range.end <= au.len(),
                    "AU {index}: header range inside the AU"
                );
                if info.frame.show_existing_frame || info.frame.show_frame {
                    shown_order_hints.push(info.frame.order_hint);
                }
            }
        }
        eprintln!("AV1 10-bit pictures per AU: {counts:?} total {total}");
        eprintln!("AV1 10-bit shown order hints: {shown_order_hints:?}");
        // The SVT hierarchical GOP packs its whole reorder group into AU1
        // (hints 16, 8, 4, 2 hidden, then 1 shown), then alternates
        // show-existing AUs (presenting hints 2, 4, 6, ...) with coded-frame
        // AUs carrying the next hidden+shown pairs — pinned from the fixture:
        // 35 coded/presenting pictures for 24 shown frames.
        assert_eq!(
            counts,
            [
                1, 5, 1, 1, 1, 2, 1, 1, 1, 3, 1, 1, 1, 2, 1, 1, 1, 3, 1, 1, 1, 2, 1, 1
            ],
            "pictures per AU"
        );
        assert_eq!(total, 35, "coded pictures + show-existing presentations");
        assert_eq!(
            shown_order_hints,
            (0..24).collect::<Vec<u32>>(),
            "shown pictures are presented in hint order, one per sample"
        );
        assert_eq!(
            shown_order_hints.len(),
            clip.samples.len(),
            "one shown picture per mp4 sample"
        );
        let mut display = shown_order_hints.clone();
        display.sort_unstable();
        assert_eq!(
            display,
            (0..clip.samples.len() as u32).collect::<Vec<u32>>(),
            "shown pictures cover display positions 0..N in order-hint order"
        );
        // The single-picture API still refuses a multi-picture unit (the
        // pre-multi behaviour existing callers rely on) and leaves the
        // parser state untouched, so the multi entry point right after it
        // parses the same unit correctly.
        let mut parser = Av1Parser::new();
        parser
            .parse_access_unit(&clip.samples[0])
            .expect("AU0 is a single-picture unit");
        assert_eq!(
            parser.parse_access_unit(&clip.samples[1]),
            Err(ParseError::Malformed(
                "more than one picture in the access unit".into()
            )),
            "AU1 packs several pictures: the single-picture API refuses it"
        );
        let pictures = parser
            .parse_access_unit_multi(&clip.samples[1])
            .expect("AU1 parses as a multi-picture unit after the refused single parse");
        assert_eq!(
            pictures.len(),
            counts[1],
            "state was not committed by the Err"
        );
    }

    // The bundled AV1 clip (1920x1080, 24 pictures): AU0 carries a temporal
    // delimiter, a sequence header and a frame OBU; later AUs are a temporal
    // delimiter and a frame OBU. The first AU's sequence/frame fields are
    // printed by the test below (run --nocapture) and pinned by assertion.
    #[test]
    fn every_av1_clip_access_unit_parses() {
        let clip = crate::mp4::read(AV1_CLIP).unwrap();
        assert_eq!(clip.codec, crate::mp4::Codec::Av1);
        assert_eq!(clip.samples.len(), 24);
        let mut parser = Av1Parser::new();
        let mut first_params: Option<Av1SeqParams> = None;
        let mut frame_types = Vec::new();
        let mut order_hints = Vec::new();
        for (index, au) in clip.samples.iter().enumerate() {
            let info = parser
                .parse_access_unit(au)
                .unwrap_or_else(|e| panic!("AU {index}: {e}"));
            if index == 0 {
                let p = &info.params;
                let f = &info.frame;
                let op = &p.operating_points[0];
                eprintln!(
                    "AV1 clip AU0: profile {} still {} reduced {} level {} tier {} max {}x{} \
                     bit_depth {} subsampling {}/{} chroma_pos {} color_desc {} primaries {} \
                     transfer {} matrix {} color_range {} mono {} order_hint_bits {} \
                     frame_id_present {} film_grain {} frame_type {:?} show {} showable {} \
                     order_hint {} primary {} refresh {:#x} ref_idx {:?} frame {}x{} render {}x{} \
                     tiles {}x{} tile_size_bytes {} tg {} header_bytes {} q {} \
                     ext_resilient {} au_len {} first_tg_range {:?} first_tile_range {:?}",
                    p.seq_profile,
                    p.still_picture,
                    p.reduced_still_picture_header,
                    op.seq_level_idx,
                    op.seq_tier,
                    p.max_frame_width,
                    p.max_frame_height,
                    p.bit_depth,
                    p.chroma_subsampling_x,
                    p.chroma_subsampling_y,
                    p.chroma_sample_position,
                    p.color_description_present_flag,
                    p.color_primaries,
                    p.transfer_characteristics,
                    p.matrix_coefficients,
                    p.color_range,
                    p.mono_chrome,
                    p.order_hint_bits,
                    p.frame_id_numbers_present_flag,
                    p.film_grain_params_present,
                    f.frame_type,
                    f.show_frame,
                    f.showable_frame,
                    f.order_hint,
                    f.primary_ref_frame,
                    f.refresh_frame_flags,
                    f.ref_frame_indices,
                    f.frame_width,
                    f.frame_height,
                    f.render_width,
                    f.render_height,
                    f.tile_info.tile_cols,
                    f.tile_info.tile_rows,
                    f.tile_info.tile_size_bytes,
                    info.tile_groups.len(),
                    f.header_bytes,
                    f.base_q_idx,
                    f.error_resilient_mode,
                    au.len(),
                    info.slice_ranges.first(),
                    info.tile_groups[0].tiles.first().map(|t| t.range.clone()),
                );
                // The clip's first sequence header, pinned: profile 0, level 3.1
                // (seq_level_idx 9), tier 0, 8-bit 4:2:0 at 1920x1080, 7 order-hint
                // bits, no frame-id numbers, no film grain, no decoder model.
                assert_eq!(p.seq_profile, 0, "AU0: profile 0");
                assert_eq!(op.seq_level_idx, 9, "AU0: level 3.1");
                assert_eq!(op.seq_tier, 0, "AU0: tier 0");
                assert_eq!((p.max_frame_width, p.max_frame_height), (1920, 1080), "AU0");
                assert_eq!(p.bit_depth, 8, "AU0: 8-bit");
                assert!(
                    p.chroma_subsampling_x && p.chroma_subsampling_y,
                    "AU0: 4:2:0 subsampling"
                );
                assert_eq!(p.order_hint_bits, 7, "AU0");
                assert!(!p.frame_id_numbers_present_flag, "AU0");
                assert!(!p.film_grain_params_present, "AU0");
                assert!(!p.decoder_model_info_present_flag, "AU0");
                assert!(!f.show_existing_frame, "AU0: coded key frame");
                assert_eq!(f.tile_info.tile_cols, 1, "AU0: one tile column");
                assert_eq!(f.tile_info.tile_rows, 1, "AU0: one tile row");
                assert_eq!(f.refresh_frame_flags, 0xFF, "AU0: key frame refreshes all");
                assert_eq!(f.primary_ref_frame, 7, "AU0: PRIMARY_REF_NONE");
                first_params = Some(p.clone());
            } else {
                assert_eq!(
                    info.params,
                    *first_params.as_ref().expect("AU0 params recorded"),
                    "AU {index}: sequence parameters stay constant across this clip"
                );
            }
            assert_eq!(info.codec, Codec::Av1, "AU {index}");
            assert_eq!(
                (info.frame.render_width, info.frame.render_height),
                (1920, 1080),
                "AU {index}"
            );
            assert_eq!(
                (info.frame.frame_width, info.frame.frame_height),
                (1920, 1080),
                "AU {index}"
            );
            assert!(info.frame.show_frame, "AU {index}: low-delay clip shows");
            assert!(!info.tile_groups.is_empty(), "AU {index} has tile data");
            assert_eq!(
                info.slice_ranges.len(),
                info.tile_groups.len(),
                "AU {index}"
            );
            for tg in &info.tile_groups {
                assert!(
                    tg.obu_range.start < tg.obu_range.end && tg.obu_range.end <= au.len(),
                    "AU {index} tile group range inside the AU"
                );
                assert!(!tg.tiles.is_empty(), "AU {index} tg has tiles");
                for tile in &tg.tiles {
                    assert!(
                        tile.range.start < tile.range.end && tile.range.end <= au.len(),
                        "AU {index} tile range inside the AU"
                    );
                    assert!(
                        tg.obu_range.start <= tile.range.start
                            && tile.range.end <= tg.obu_range.end,
                        "AU {index} tile inside its group"
                    );
                }
            }
            frame_types.push(info.frame.frame_type);
            order_hints.push(info.frame.order_hint);
        }
        eprintln!("AV1 clip frame types: {frame_types:?}");
        eprintln!("AV1 clip order hints: {order_hints:?}");
        assert_eq!(
            frame_types[0],
            Av1FrameType::KeyFrame,
            "AU0 is the key frame"
        );
        assert!(
            frame_types[1..]
                .iter()
                .all(|t| *t == Av1FrameType::InterFrame),
            "later pictures are inter frames: {frame_types:?}"
        );
        // This low-delay clip codes in output order: order hints run 0..24 exactly.
        assert_eq!(
            order_hints,
            (0..24).collect::<Vec<u32>>(),
            "order hints in decoding order"
        );
    }

    // Every prefix length of AU0: Ok or Err are both fine, a panic is not. The
    // parser state is rebuilt per prefix because a truncated stream legitimately
    // desynchronises it. Completion is the assertion: with panic=abort the test
    // binary aborts on any cros panic the guards missed.
    #[test]
    fn no_prefix_of_the_first_av1_access_unit_panics() {
        let clip = crate::mp4::read(AV1_CLIP).unwrap();
        let au = &clip.samples[0];
        eprintln!("AV1 AU0 prefix fuzz: {} prefixes", au.len() + 1);
        for len in 0..=au.len() {
            let mut parser = Av1Parser::new();
            let _ = parser.parse_access_unit(&au[..len]);
        }
    }

    #[test]
    fn truncated_and_malformed_obu_headers_are_errors() {
        let mut parser = Av1Parser::new();
        // Empty access unit: no picture.
        assert_eq!(parser.parse_access_unit(&[]), Err(ParseError::NoVclNal));
        // Reserved header bit set (0x0B: sequence header, sized, reserved=1): cros
        // asserts on this bit; the walk rejects it first.
        assert!(matches!(
            parser.parse_access_unit(&[0x0B, 0x01, 0xAA]),
            Err(ParseError::Malformed(_))
        ));
        // Forbidden bit set (0x8A).
        assert!(matches!(
            parser.parse_access_unit(&[0x8A, 0x01, 0xAA]),
            Err(ParseError::Malformed(_))
        ));
        // No size field (0x08: sequence header, unsized).
        assert!(matches!(
            parser.parse_access_unit(&[0x08, 0xAA]),
            Err(ParseError::Malformed(_))
        ));
        // leb128 size overruns the access unit.
        assert!(matches!(
            parser.parse_access_unit(&[0x0A, 0x7F, 0xAA]),
            Err(ParseError::Malformed(_))
        ));
        // Unterminated leb128.
        assert!(matches!(
            parser.parse_access_unit(&[0x0A, 0xFF]),
            Err(ParseError::Malformed(_))
        ));
        // Extension header truncated (0x0E: extension flag set, no second byte).
        assert!(matches!(
            parser.parse_access_unit(&[0x0E]),
            Err(ParseError::Malformed(_))
        ));
    }

    /// Minimal MSB-first bit writer for crafting sequence-header guard cases.
    #[derive(Default)]
    struct BitWriter {
        bytes: Vec<u8>,
        bit_pos: usize,
    }

    impl BitWriter {
        fn write_bits(&mut self, value: u32, count: u32) {
            for written in 0..count {
                let shift = count - 1 - written;
                let at = self.bit_pos / 8;
                if at == self.bytes.len() {
                    self.bytes.push(0);
                }
                if (value >> shift) & 1 == 1 {
                    self.bytes[at] |= 0x80 >> (self.bit_pos % 8);
                }
                self.bit_pos += 1;
            }
        }

        fn finish(mut self) -> Vec<u8> {
            while !self.bit_pos.is_multiple_of(8) {
                self.write_bits(0, 1);
            }
            self.bytes
        }
    }

    /// Wraps a sequence-header payload in a one-OBU access unit.
    fn seq_header_au(payload: &[u8]) -> Vec<u8> {
        assert!(payload.len() < 128, "one-byte leb128 in the crafted cases");
        let mut au = vec![0x0A, payload.len() as u8];
        au.extend_from_slice(payload);
        au
    }

    #[test]
    fn decoder_model_sequences_are_rejected_by_the_panic_guard() {
        // seq_profile 0, still 0, reduced 0, timing present, equal interval 0,
        // decoder_model_info_present 1: cros would index an empty Vec for this
        // sequence's buffer-removal times (av1.rs module header, guard 2).
        let mut w = BitWriter::default();
        w.write_bits(0, 3);
        w.write_bits(0, 1);
        w.write_bits(0, 1);
        w.write_bits(1, 1); // timing_info_present_flag
        w.write_bits(1, 32); // num_units_in_display_tick
        w.write_bits(90000, 32); // time_scale
        w.write_bits(0, 1); // equal_picture_interval
        w.write_bits(1, 1); // decoder_model_info_present_flag
        let au = seq_header_au(&w.finish());
        let mut parser = Av1Parser::new();
        assert!(
            matches!(parser.parse_access_unit(&au), Err(ParseError::Malformed(_))),
            "decoder-model sequence must be refused before cros indexes its empty Vec"
        );
    }

    fn seq_header_payload_up_to_sb(
        width_bits_minus_1: u32,
        height_bits_minus_1: u32,
        max_width_minus_1: u32,
        max_height_minus_1: u32,
        use_128x128_superblock: bool,
    ) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.write_bits(0, 3); // seq_profile
        w.write_bits(0, 1); // still_picture
        w.write_bits(0, 1); // reduced_still_picture_header
        w.write_bits(0, 1); // timing_info_present_flag
        w.write_bits(0, 1); // initial_display_delay_present_flag
        w.write_bits(0, 5); // operating_points_cnt_minus_1
        w.write_bits(0, 12); // operating_point_idc
        w.write_bits(0, 5); // seq_level_idx (<= 7: no tier bit)
        w.write_bits(width_bits_minus_1, 4);
        w.write_bits(height_bits_minus_1, 4);
        w.write_bits(max_width_minus_1, width_bits_minus_1 + 1);
        w.write_bits(max_height_minus_1, height_bits_minus_1 + 1);
        w.write_bits(0, 1); // frame_id_numbers_present_flag
        w.write_bits(u32::from(use_128x128_superblock), 1);
        w.finish()
    }

    #[test]
    fn oversized_frame_dimensions_are_rejected_by_the_panic_guard() {
        // 4097px wide with 64x64 superblocks overflows cros's 64-superblock tile arrays.
        let payload = seq_header_payload_up_to_sb(15, 15, 4096, 1079, false);
        let au = seq_header_au(&payload);
        let mut parser = Av1Parser::new();
        assert!(
            matches!(parser.parse_access_unit(&au), Err(ParseError::Malformed(_))),
            "oversized frame dimensions must be refused before cros writes its tile arrays"
        );

        // 8193px wide even with 128x128 superblocks overflows cros's 64-superblock tile arrays.
        let payload_128 = seq_header_payload_up_to_sb(15, 15, 8192, 4319, true);
        let err = scan_sequence_header(&payload_128).unwrap_err();
        assert!(matches!(err, ParseError::Malformed(_)));
    }

    #[test]
    fn wide_frame_bit_fields_for_1080p_and_4k_are_accepted() {
        // Real hardware encoders commonly signal `frame_*_bits_minus_1 = 15` (16-bit fields)
        // for 1080p/4K streams; the guard must inspect the decoded max dimensions instead.
        assert!(
            scan_sequence_header(&seq_header_payload_up_to_sb(15, 15, 3839, 2159, false)).is_ok()
        );
        assert!(
            scan_sequence_header(&seq_header_payload_up_to_sb(15, 15, 8191, 4319, true)).is_ok()
        );

        // Full reduced-still-picture sequence header with 16-bit size fields at 3840x2160.
        let mut w = BitWriter::default();
        w.write_bits(0, 3); // seq_profile
        w.write_bits(1, 1); // still_picture
        w.write_bits(1, 1); // reduced_still_picture_header
        w.write_bits(8, 5); // seq_level_idx
        w.write_bits(15, 4); // frame_width_bits_minus_1
        w.write_bits(15, 4); // frame_height_bits_minus_1
        w.write_bits(3839, 16); // max_frame_width_minus_1 (3840)
        w.write_bits(2159, 16); // max_frame_height_minus_1 (2160)
        w.write_bits(0, 1); // use_128x128_superblock
        w.write_bits(0, 1); // enable_filter_intra
        w.write_bits(0, 1); // enable_intra_edge_filter
        w.write_bits(0, 1); // enable_superres
        w.write_bits(0, 1); // enable_cdef
        w.write_bits(0, 1); // enable_restoration
        w.write_bits(0, 1); // high_bitdepth
        w.write_bits(0, 1); // mono_chrome
        w.write_bits(0, 1); // color_description_present_flag
        w.write_bits(0, 1); // color_range
        w.write_bits(0, 2); // chroma_sample_position
        w.write_bits(0, 1); // separate_uv_delta_q
        w.write_bits(0, 1); // film_grain_params_present
        w.write_bits(1, 1); // trailing_one_bit
        let au = seq_header_au(&w.finish());
        let mut parser = Av1Parser::new();
        assert!(
            matches!(parser.parse_access_unit(&au), Err(ParseError::NoVclNal)),
            "16-bit size fields for 4K sequence header must pass sequence parse (NoVclNal without a picture)"
        );
        let parsed_params = parser.params.as_ref().expect("sequence params retained");
        assert_eq!(
            (
                parsed_params.max_frame_width,
                parsed_params.max_frame_height
            ),
            (3840, 2160)
        );
    }

    #[test]
    fn a_tile_group_before_any_frame_header_is_an_error() {
        let clip = crate::mp4::read(AV1_CLIP).unwrap();
        // AU0's temporal delimiter + sequence header, then a lone tile group OBU
        // (type 4, one payload byte): cros would divide by tile_cols == 0.
        let mut parser = Av1Parser::new();
        let au0 = &clip.samples[0];
        let obus = walk_obus(au0).expect("clip AU0 walks cleanly");
        let seq_end = obus[1].range.end; // temporal delimiter, then the sequence OBU
        let mut au = au0[..seq_end].to_vec();
        au.extend_from_slice(&[0x22, 0x01, 0x00]);
        assert!(
            matches!(parser.parse_access_unit(&au), Err(ParseError::Malformed(_))),
            "tile group without a frame header must be refused before the divide"
        );
    }

    #[test]
    fn corrupt_frame_obu_clears_incomplete_frame_header_without_cloning() {
        let clip = crate::mp4::read(AV1_CLIP).unwrap();
        let mut parser = Av1Parser::new();
        let au0_info = parser
            .parse_access_unit(&clip.samples[0])
            .expect("AU0 parses");
        assert_eq!(au0_info.frame.order_hint, 0);

        // Extract AU1's uncompressed frame header and wrap it as a standalone FrameHeader
        // OBU (type 3, no trailing_one_bit), so `cros.parse_frame_header_obu` sets
        // `seen_frame_header = true` before failing at trailing_bits — leaving
        // `last_frame_header` stale at AU0 unless `clear_incomplete_frame_header` runs.
        let au1_info = {
            let mut tmp = Av1Parser::new();
            tmp.parse_access_unit(&clip.samples[0])
                .expect("reference AU0 parses");
            tmp.parse_access_unit(&clip.samples[1])
                .expect("reference AU1 parses")
        };
        let au1_obus = walk_obus(&clip.samples[1]).expect("AU1 walks");
        let au1_frame = au1_obus
            .iter()
            .find(|o| o.obu_type == 6)
            .expect("AU1 carries a Frame OBU");
        let bad_payload = &clip.samples[1][au1_frame.payload_range.start
            ..au1_frame.payload_range.start + au1_info.frame.header_bytes];
        assert!(bad_payload.len() < 128);
        let mut incomplete_hdr = vec![0x1A, bad_payload.len() as u8]; // FrameHeader OBU, has_size_field=1
        incomplete_hdr.extend_from_slice(bad_payload);

        assert!(
            matches!(
                parser.parse_access_unit(&incomplete_hdr),
                Err(ParseError::Malformed(_))
            ),
            "FrameHeader OBU without trailing_one_bit must fail after setting seen_frame_header"
        );

        // Feed AU1's complete Frame OBU (still order_hint 1), then AU2's Frame OBU *without*
        // a Temporal Delimiter: `seen_frame_header` must have been cleared on Err, so AU1
        // and AU2 each parse their own headers cleanly instead of reusing a stale header.
        let bare_frame_au1 = &clip.samples[1][au1_frame.range.clone()];
        let recovered_1 = parser
            .parse_access_unit(bare_frame_au1)
            .expect("AU1 without TD parses cleanly after incomplete-picture failure");
        assert_eq!(recovered_1.frame.order_hint, 1);

        let au2_obus = walk_obus(&clip.samples[2]).expect("AU2 walks");
        let au2_frame = au2_obus
            .iter()
            .find(|o| o.obu_type == 6)
            .expect("AU2 carries a Frame OBU");
        let bare_frame_au2 = &clip.samples[2][au2_frame.range.clone()];
        let recovered_2 = parser
            .parse_access_unit(bare_frame_au2)
            .expect("AU2 without TD parses cleanly after recovery");
        assert_eq!(recovered_2.frame.order_hint, 2);
    }

    #[test]
    fn sequence_header_with_timing_info_parses_and_preserves_32bit_fields() {
        // Real AMD AMF AV1 streams set `timing_info_present_flag = 1` with 32-bit
        // `num_units_in_display_tick` and `time_scale`, which `cros-codecs` 0.0.6's
        // 31-bit reader rejects. Inject `timing_info` into the real AV1 clip's AU0
        // sequence header (both equal_picture_interval=false and =true) and verify
        // the full AU0 + AU1 parse cleanly and preserve exact 32-bit timing values.
        let clip = crate::mp4::read(AV1_CLIP).unwrap();
        let au0 = &clip.samples[0];
        let obus = walk_obus(au0).expect("clip AU0 walks");
        let seq_obu = obus.iter().find(|o| o.obu_type == 1).expect("AU0 has seq");
        let orig_payload = &au0[seq_obu.payload_range.clone()];
        let last_nz = orig_payload.iter().rposition(|&b| b != 0).unwrap();
        let orig_trailing_one = last_nz * 8 + (7 - orig_payload[last_nz].trailing_zeros() as usize);

        let build_au_with_timing = |ticks: u32,
                                    scale: u32,
                                    equal: bool,
                                    ticks_per_pic_m1: u32,
                                    decoder_model: bool|
         -> Vec<u8> {
            let mut w = BitWriter::default();
            let bit_at = |pos: usize| u32::from((orig_payload[pos / 8] >> (7 - (pos % 8))) & 1);
            // seq_profile(3), still_picture(1), reduced_still_picture_header(1)=0
            for pos in 0..5 {
                w.write_bits(bit_at(pos), 1);
            }
            assert_eq!(bit_at(4), 0, "fixture uses full sequence header");
            assert_eq!(bit_at(5), 0, "fixture starts without timing_info");
            w.write_bits(1, 1); // timing_info_present_flag = 1
            w.write_bits(ticks, 32);
            w.write_bits(scale, 32);
            w.write_bits(u32::from(equal), 1);
            if equal {
                // Encode uvlc(ticks_per_pic_m1): for small values v = ticks_per_pic_m1 + 1.
                let v = ticks_per_pic_m1 + 1;
                let leading = 31 - v.leading_zeros();
                for _ in 0..leading {
                    w.write_bits(0, 1);
                }
                w.write_bits(1, 1);
                if leading > 0 {
                    w.write_bits(v - (1 << leading), leading);
                }
            }
            w.write_bits(u32::from(decoder_model), 1); // decoder_model_info_present_flag
            for pos in 6..=orig_trailing_one {
                w.write_bits(bit_at(pos), 1);
            }
            let new_payload = w.finish();
            let mut au = Vec::new();
            au.extend_from_slice(&au0[..seq_obu.range.start]);
            au.push(au0[seq_obu.range.start]); // OBU header byte (has_size_field=1)
            assert!(new_payload.len() < 128);
            au.push(new_payload.len() as u8);
            au.extend_from_slice(&new_payload);
            au.extend_from_slice(&au0[seq_obu.range.end..]);
            au
        };

        // Case 1: equal_picture_interval = false, typical AMF 1/120000 timing.
        let au_case1 = build_au_with_timing(1, 120_000, false, 0, false);
        let mut p1 = Av1Parser::new();
        let pic1 = p1
            .parse_access_unit(&au_case1)
            .expect("timing_info (equal=false) parses");
        assert!(pic1.params.timing_info_present_flag);
        assert_eq!(
            pic1.params.timing_info,
            Some(Av1TimingInfo {
                num_units_in_display_tick: 1,
                time_scale: 120_000,
                equal_picture_interval: false,
                num_ticks_per_picture_minus_1: 0,
            })
        );
        p1.parse_access_unit(&clip.samples[1])
            .expect("following inter frame still parses");

        // Case 2: equal_picture_interval = true with MSB-set 32-bit values and non-zero uvlc.
        let au_case2 = build_au_with_timing(0x8000_0001, 0xFFFF_FFFE, true, 5, false);
        let mut p2 = Av1Parser::new();
        let pic2 = p2
            .parse_access_unit(&au_case2)
            .expect("timing_info (equal=true, MSB set) parses");
        assert_eq!(
            pic2.params.timing_info,
            Some(Av1TimingInfo {
                num_units_in_display_tick: 0x8000_0001,
                time_scale: 0xFFFF_FFFE,
                equal_picture_interval: true,
                num_ticks_per_picture_minus_1: 5,
            })
        );

        // Case 3: decoder_model_info_present_flag = 1 is still refused by guard 2.
        let au_case3 = build_au_with_timing(1, 60_000, false, 0, true);
        let mut p3 = Av1Parser::new();
        assert!(
            matches!(
                p3.parse_access_unit(&au_case3),
                Err(ParseError::Malformed(_))
            ),
            "decoder_model_info_present_flag must remain rejected"
        );

        // Case 4: zero display tick or time_scale is invalid per AV1 §6.4.1.
        let au_zero_tick = build_au_with_timing(0, 60_000, false, 0, false);
        let au_zero_scale = build_au_with_timing(1, 0, false, 0, false);
        assert!(matches!(
            Av1Parser::new().parse_access_unit(&au_zero_tick),
            Err(ParseError::Malformed(_))
        ));
        assert!(matches!(
            Av1Parser::new().parse_access_unit(&au_zero_scale),
            Err(ParseError::Malformed(_))
        ));

        // Case 5: repeating an identical sequence header preserves reference slot hints/IDs.
        let mut p5 = Av1Parser::new();
        p5.parse_access_unit(&au_case1)
            .expect("initial keyframe parses");
        assert!(p5.slot_order_hints[0].is_some());
        let obus1 = walk_obus(&au_case1).unwrap();
        let seq1 = obus1.iter().find(|o| o.obu_type == 1).unwrap();
        let mut repeated_seq_plus_inter = Vec::new();
        repeated_seq_plus_inter.extend_from_slice(&au_case1[seq1.range.clone()]);
        repeated_seq_plus_inter.extend_from_slice(&clip.samples[1]);
        let inter_after_repeat = p5
            .parse_access_unit(&repeated_seq_plus_inter)
            .expect("repeated identical sequence header keeps live references");
        assert_eq!(inter_after_repeat.frame.slot_order_hints[0], Some(0));
    }

    /// Regression test for `cros-codecs 0.0.6`'s `display_frame_id` & `show_existing_frame`
    /// keyframe `order_hint` bugs:
    /// 1. A coded hidden keyframe with `frame_id_numbers_present_flag=1`, nonzero
    ///    `current_frame_id=7`, and nonzero `order_hint=12` followed by `show_existing_frame`
    ///    carrying `display_frame_id=7` MUST parse cleanly and restore `order_hint=12` and
    ///    `frame_id=7` into all 8 slots (both Nightjar's mirror and `cros`'s internal state).
    /// 2. A `show_existing_frame` carrying wrong `display_frame_id=0` MUST be rejected.
    /// 3. A subsequent inter frame referencing slot 0 MUST observe `expected_frame_id[0] == 7`
    ///    and `slot_order_hints[0] == Some(12)`.
    #[test]
    fn show_existing_frame_with_nonzero_frame_id_and_keyframe_order_hint() {
        #[derive(Default)]
        struct BitWriter {
            bytes: Vec<u8>,
            cur: u8,
            bits: u8,
        }
        impl BitWriter {
            fn write_bits(&mut self, value: u32, count: u32) {
                for shift in (0..count).rev() {
                    self.cur = (self.cur << 1) | (((value >> shift) & 1) as u8);
                    self.bits += 1;
                    if self.bits == 8 {
                        self.bytes.push(self.cur);
                        self.cur = 0;
                        self.bits = 0;
                    }
                }
            }
            fn finish_obu_payload(mut self) -> Vec<u8> {
                // AV1 trailing_bits(): one 1-bit followed by zero padding to byte boundary.
                self.write_bits(1, 1);
                if self.bits > 0 {
                    self.bytes.push(self.cur << (8 - self.bits));
                }
                self.bytes
            }
        }
        fn wrap_obu(obu_type: u8, payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(2 + payload.len());
            out.push((obu_type << 3) | 0b10); // has_size_field = 1
            assert!(payload.len() < 128);
            out.push(payload.len() as u8);
            out.extend_from_slice(payload);
            out
        }

        // Minimal 64x64 8-bit 4:2:0 sequence header with frame_id_numbers_present_flag=1
        // (delta_frame_id_length_minus_2=4 -> 6 bits, additional_frame_id_length_minus_1=2 -> 3 bits,
        // total id_len = 9 bits) and enable_order_hint=1 (order_hint_bits_minus_1=7 -> 8 bits).
        let seq_payload = {
            let mut w = BitWriter::default();
            w.write_bits(0, 3); // seq_profile = 0
            w.write_bits(0, 1); // still_picture = 0
            w.write_bits(0, 1); // reduced_still_picture_header = 0
            w.write_bits(0, 1); // timing_info_present_flag = 0
            w.write_bits(0, 1); // initial_display_delay_present_flag = 0
            w.write_bits(0, 5); // operating_points_cnt_minus_1 = 0
            w.write_bits(0, 12); // operating_point_idc[0]
            w.write_bits(0, 5); // seq_level_idx[0] = 2.0
            w.write_bits(6 - 1, 4); // frame_width_bits_minus_1 = 5 (6 bits -> max 64)
            w.write_bits(6 - 1, 4); // frame_height_bits_minus_1 = 5
            w.write_bits(63, 6); // max_frame_width_minus_1 = 63
            w.write_bits(63, 6); // max_frame_height_minus_1 = 63
            w.write_bits(1, 1); // frame_id_numbers_present_flag = 1
            w.write_bits(4, 4); // delta_frame_id_length_minus_2 = 4 (delta=6)
            w.write_bits(2, 3); // additional_frame_id_length_minus_1 = 2 (id_len=9)
            w.write_bits(0, 1); // use_128x128_superblock = 0
            w.write_bits(0, 1); // enable_filter_intra = 0
            w.write_bits(0, 1); // enable_intra_edge_filter = 0
            w.write_bits(0, 1); // enable_interintra_compound = 0
            w.write_bits(0, 1); // enable_masked_compound = 0
            w.write_bits(0, 1); // enable_warped_motion = 0
            w.write_bits(0, 1); // enable_dual_filter = 0
            w.write_bits(1, 1); // enable_order_hint = 1
            w.write_bits(0, 1); // enable_jnt_comp = 0
            w.write_bits(0, 1); // enable_ref_frame_mvs = 0
            w.write_bits(1, 1); // seq_choose_screen_content_tools = 1
            w.write_bits(1, 1); // seq_choose_integer_mv = 1
            w.write_bits(7, 3); // order_hint_bits_minus_1 = 7 (8 bits)
            w.write_bits(0, 1); // enable_superres = 0
            w.write_bits(0, 1); // enable_cdef = 0
            w.write_bits(0, 1); // enable_restoration = 0
            // color_config(): 8-bit 4:2:0
            w.write_bits(0, 1); // high_bitdepth = 0
            w.write_bits(0, 1); // mono_chrome = 0
            w.write_bits(0, 1); // color_description_present_flag = 0
            w.write_bits(0, 1); // color_range = 0
            w.write_bits(0, 2); // chroma_sample_position = 0
            w.write_bits(0, 1); // separate_uv_delta_q = 0
            w.write_bits(0, 1); // film_grain_params_present = 0
            w.finish_obu_payload()
        };
        let seq_obu = wrap_obu(1, &seq_payload);

        // Hidden keyframe (show_frame=0, showable_frame=1) in slot 2 with frame_id=7, order_hint=12.
        let hidden_key_hdr = {
            let mut w = BitWriter::default();
            w.write_bits(0, 1); // show_existing_frame = 0
            w.write_bits(0, 2); // frame_type = KEY_FRAME (0)
            w.write_bits(0, 1); // show_frame = 0
            w.write_bits(1, 1); // showable_frame = 1
            w.write_bits(0, 1); // error_resilient_mode = 0
            w.write_bits(1, 1); // disable_cdf_update = 1
            w.write_bits(0, 1); // allow_screen_content_tools = 0
            w.write_bits(7, 9); // current_frame_id = 7 (AV1 §5.9.2: before frame_size_override_flag)
            w.write_bits(0, 1); // frame_size_override_flag = 0
            w.write_bits(12, 8); // order_hint = 12
            w.write_bits(1 << 2, 8); // refresh_frame_flags = slot 2 only (non-shown keyframe)
            // render_size(): render_and_frame_size_different = 0
            w.write_bits(0, 1);
            // tile_info(): 1x1 tile (uniform_tile_spacing_flag = 1)
            w.write_bits(1, 1);
            // quantization_params(): base_q_idx=100, diff_uv_delta=0, delta_q_y_dc=0, delta_q_u_dc=0, delta_q_u_ac=0, using_qmatrix=0
            w.write_bits(100, 8);
            w.write_bits(0, 1); // y_dc
            w.write_bits(0, 1); // u_dc
            w.write_bits(0, 1); // u_ac
            w.write_bits(0, 1); // using_qmatrix = 0
            // segmentation_params(): segmentation_enabled = 0
            w.write_bits(0, 1);
            // delta_q_params(): delta_q_present = 0
            w.write_bits(0, 1);
            // loop_filter_params(): level[0..2]=0, sharpness=0, delta_enabled=0
            w.write_bits(0, 6);
            w.write_bits(0, 6);
            w.write_bits(0, 3);
            w.write_bits(0, 1);
            // tx_mode_select = 0 (TX_MODE_LARGEST), reduced_tx_set = 0
            w.write_bits(0, 1);
            w.write_bits(0, 1);
            w.finish_obu_payload()
        };
        let hidden_key_au = [
            seq_obu.as_slice(),
            &wrap_obu(3, &hidden_key_hdr),
            &wrap_obu(4, &[0x80]), // minimal 1-tile tile group
        ]
        .concat();

        let build_show_existing = |slot: u32, display_id: u32| -> Vec<u8> {
            let mut w = BitWriter::default();
            w.write_bits(1, 1); // show_existing_frame = 1
            w.write_bits(slot, 3); // frame_to_show_map_idx
            w.write_bits(display_id, 9); // display_frame_id
            wrap_obu(3, &w.finish_obu_payload())
        };

        // Case A: wrong display_frame_id = 0 MUST be rejected (cros-codecs 0.0.6 used to accept 0).
        let mut p_bad = Av1Parser::new();
        p_bad
            .parse_access_unit(&hidden_key_au)
            .expect("hidden keyframe parses");
        let bad_show = build_show_existing(2, 0);
        assert!(
            matches!(
                p_bad.parse_access_unit(&bad_show),
                Err(ParseError::Malformed(_))
            ),
            "wrong display_frame_id=0 must be rejected when slot holds frame_id=7"
        );

        // Case B: valid display_frame_id = 7 MUST succeed and refresh all 8 slots with hint=12, id=7.
        let mut p_ok = Av1Parser::new();
        p_ok.parse_access_unit(&hidden_key_au)
            .expect("hidden keyframe parses");
        let good_show = build_show_existing(2, 7);
        let shown = p_ok
            .parse_access_unit(&good_show)
            .expect("show_existing_frame with matching display_frame_id=7 must succeed");
        assert!(shown.frame.show_existing_frame);
        assert_eq!(shown.frame.order_hint, 12);

        // Inter frame with current_frame_id = 8, order_hint = 13, referencing slot 0 (which was
        // refreshed to frame_id=7, order_hint=12 by the show_existing keyframe from slot 2).
        // `cros` validates delta_frame_id=1 against `ref_info[0].ref_frame_id` AND computes
        // `fh.order_hints[LAST]` from `ref_info[0].ref_order_hint`, proving BOTH `cros`'s
        // internal state and Nightjar's mirror restored the keyframe's hint and frame ID.
        let inter_hdr = {
            let mut w = BitWriter::default();
            w.write_bits(0, 1); // show_existing_frame = 0
            w.write_bits(1, 2); // frame_type = INTER_FRAME (1)
            w.write_bits(1, 1); // show_frame = 1
            w.write_bits(0, 1); // error_resilient_mode = 0
            w.write_bits(1, 1); // disable_cdf_update = 1
            w.write_bits(0, 1); // allow_screen_content_tools = 0
            w.write_bits(8, 9); // current_frame_id = 8 (AV1 §5.9.2: before frame_size_override_flag)
            w.write_bits(0, 1); // frame_size_override_flag = 0
            w.write_bits(13, 8); // order_hint = 13
            w.write_bits(7, 3); // primary_ref_frame = PRIMARY_REF_NONE (7)
            w.write_bits(0, 8); // refresh_frame_flags = 0
            // frame_refs_short_signaling = 0, then 7 ref_frame_idx (3 bits each) + delta_frame_id_minus_1 (6 bits each)
            w.write_bits(0, 1); // frame_refs_short_signaling = 0
            for _ in 0..7 {
                w.write_bits(0, 3); // ref_frame_idx[i] = slot 0
                w.write_bits(0, 6); // delta_frame_id_minus_1 = 0 -> delta = 1 -> expected = 8 - 1 = 7
            }
            w.write_bits(0, 1); // render_and_frame_size_different = 0
            w.write_bits(0, 1); // allow_high_precision_mv = 0
            w.write_bits(1, 1); // is_filter_switchable = 1
            w.write_bits(0, 1); // is_motion_mode_switchable = 0
            w.write_bits(1, 1); // tile_info: uniform_tile_spacing_flag = 1
            w.write_bits(100, 8); // base_q_idx
            w.write_bits(0, 1); // y_dc
            w.write_bits(0, 1); // u_dc
            w.write_bits(0, 1); // u_ac
            w.write_bits(0, 1); // using_qmatrix
            w.write_bits(0, 1); // segmentation_enabled
            w.write_bits(0, 1); // delta_q_present
            w.write_bits(0, 6); // lf[0]
            w.write_bits(0, 6); // lf[1]
            w.write_bits(0, 3); // sharpness
            w.write_bits(0, 1); // delta_enabled
            w.write_bits(0, 1); // tx_mode_select
            w.write_bits(0, 1); // reference_select = 0
            w.write_bits(0, 1); // reduced_tx_set = 0
            // global_motion_params(): 7 refs, each is_global = 0
            for _ in 0..7 {
                w.write_bits(0, 1);
            }
            w.finish_obu_payload()
        };
        let inter_au = [&wrap_obu(3, &inter_hdr)[..], &wrap_obu(4, &[0x80])[..]].concat();
        let inter = p_ok
            .parse_access_unit(&inter_au)
            .expect("following inter frame must parse against restored slot 0 (hint=12, id=7)");
        assert_eq!(inter.frame.slot_order_hints[0], Some(12));
        assert_eq!(
            inter.frame.order_hints[1], 12,
            "cros's internal ref_info[0].ref_order_hint must be 12, not 0"
        );
        assert_eq!(inter.frame.expected_frame_id[0], 7);
    }

    #[test]
    fn dolby_vision_10_1_metadata_obu_populates_picture_sei() {
        let av1 = include_bytes!("../../../../app/src/main/assets/packed444/av1-10.bin").as_slice();
        assert_eq!(&av1[..2], &[0x12, 0]);
        let mut plain_parser = Av1Parser::new();
        let plain_pic = plain_parser
            .parse_access_unit(av1)
            .expect("plain AV1 parses");
        assert_eq!(plain_pic.sei.dolby_vision, None);

        let av1_dv = [
            &av1[..2],
            include_bytes!("../../tests/fixtures/dovi-101-rpu.bin"),
            &av1[2..],
        ]
        .concat();
        let mut dv_parser = Av1Parser::new();
        let dv_pic = dv_parser
            .parse_access_unit(&av1_dv)
            .expect("AV1 with DV 10.1 OBU parses");
        let dovi = dv_pic
            .sei
            .dolby_vision
            .expect("AV1 parser must extract Dolby Vision 10.1 metadata");
        assert_eq!(dovi.l1_max_pq, Some(3079));
    }
}
