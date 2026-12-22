//! Dynamic HDR metadata extraction from access-unit payloads, pure functions over bytes:
//! HDR10+ (ST 2094-40, `user_data_registered_itu_t_t35` SEI, country `0xB5`, terminal
//! provider `0x003C`, application 4) peak in nits, and the Dolby Vision RPU summary
//! (`vdr_rpu_profile`, base-layer full-range flag, L1 `max_pq`, `source_max_pq`).
//!
//! The native HEVC validator and VideoToolbox framer feed the same SEI/RPU reader as
//! they walk each access unit. HDR10+ MaxSCL follows `media::Frame::hdr10_plus_peak`:
//! FFmpeg stores `raw/100000`, so a 10000-nit PQ peak gives `raw / 10` nits.
//! All scans are bounded: a truncated or malformed message yields `None` for that piece,
//! never a partial peak and never a panic, so a picture without dynamic metadata decodes
//! exactly as before. AV1 metadata OBUs have their own reader below.

use super::framing::nal_units;
use super::types::Codec;

/// Per-access-unit dynamic HDR metadata.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SeiMetadata {
    /// HDR10+ first-window peak in nits (`raw MaxSCL / 10`), `None` without HDR10+ or at 0.
    pub hdr10_plus_peak: Option<f32>,
    /// Dolby Vision RPU summary, `None` without a usable RPU.
    pub dolby_vision: Option<DolbyVisionRaw>,
}

/// The Dolby Vision RPU fields the tone map consumes, mirroring what the FFmpeg path reads
/// from `AVDOVIMetadata` (`media::Frame::dolby_vision`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DolbyVisionRaw {
    pub vdr_rpu_profile: u8,
    pub bl_video_full_range_flag: bool,
    /// Level-1 `max_pq` (12-bit PQ) when the RPU carries display-management data.
    pub l1_max_pq: Option<u16>,
    /// `source_max_pq` (12-bit PQ); 0 when the RPU carries no source display metadata,
    /// matching FFmpeg's zero-defaulted field.
    pub source_max_pq: u16,
}

impl SeiMetadata {
    /// Consume one HEVC NAL during an existing Annex-B walk. Keep the first
    /// valid message of each kind even when other messages are truncated.
    pub(crate) fn observe_hevc(&mut self, payload: &[u8]) {
        match super::framing::hevc_nal_type(payload) {
            Some(39) if self.hdr10_plus_peak.is_none() => {
                self.hdr10_plus_peak = payload.get(2..).and_then(hdr10_plus_peak_from_sei_payload);
            }
            Some(62) if self.dolby_vision.is_none() => {
                self.dolby_vision = payload.get(2..).and_then(dolby_vision_from_rpu_payload);
            }
            _ => {}
        }
    }
}

/// Extracts HDR10+ and Dolby Vision metadata from one access unit by scanning its NAL
/// headers (bounded; stops as soon as both pieces for this codec are found). HEVC reads
/// prefix-SEI type 39 and RPU type 62; H.264 reads SEI type 6 for HDR10+ only; AV1 yields
/// nothing here because it uses OBUs.
pub fn sei_metadata(codec: Codec, au: &[u8]) -> SeiMetadata {
    let mut found = SeiMetadata::default();
    match codec {
        Codec::Hevc => {
            for unit in nal_units(au) {
                if found.hdr10_plus_peak.is_some() && found.dolby_vision.is_some() {
                    break;
                }
                found.observe_hevc(unit.payload);
            }
        }
        Codec::H264 => {
            for unit in nal_units(au) {
                if found.hdr10_plus_peak.is_some() {
                    break;
                }
                if super::framing::h264_nal_type(unit.payload) == Some(6) {
                    found.hdr10_plus_peak = unit
                        .payload
                        .get(1..)
                        .and_then(hdr10_plus_peak_from_sei_payload);
                }
            }
        }
        Codec::Av1 => {}
    }
    found
}

/// First window's largest MaxSCL of an SEI payload (the bytes after the NAL header) in nits.
pub fn hdr10_plus_peak_from_sei_payload(payload: &[u8]) -> Option<f32> {
    let mut reader = RbspReader::new(payload);
    loop {
        let first = reader.byte()?;
        if first == 0x80 {
            return None; // rbsp_trailing_bits: no HDR10+ message in this SEI
        }
        let payload_type = sei_varlen(&mut reader, first)?;
        let size_first = reader.byte()?;
        let payload_size = sei_varlen(&mut reader, size_first)?;
        if payload_type == 4 {
            // user_data_registered_itu_t_t35: HDR10+ is country US, provider 0x003C,
            // provider-oriented code 0x0001, application identifier 4.
            let start = reader.consumed;
            // Bound every T.35 read to this message's declared payload end, so a
            // truncated or short payload can never borrow bits from the next message.
            let end = start.checked_add((payload_size as usize).checked_mul(8)?)?;
            if let Some(peak) = hdr10_plus_peak_from_t35(&mut reader, end) {
                return Some(peak);
            }
            // Not HDR10+ (or malformed): resync at this message's end.
            if reader.consumed > end {
                return None;
            }
            reader.skip(end - reader.consumed)?;
        } else {
            reader.skip((payload_size as usize).checked_mul(8)?)?;
        }
    }
}

/// Whether `count` more bits fit before `end` (the payload's declared end in reader bits).
fn t35_fits(reader: &RbspReader<'_>, end: usize, count: usize) -> bool {
    reader
        .consumed
        .checked_add(count)
        .is_some_and(|stop| stop <= end)
}

/// Bounded RBSP byte read for the T.35 walk: `None` without consuming past `end`.
fn t35_byte(reader: &mut RbspReader<'_>, end: usize) -> Option<u8> {
    if !t35_fits(reader, end, 8) {
        return None;
    }
    reader.byte()
}

/// Bounded RBSP bit read for the T.35 walk: `None` without consuming past `end`.
fn t35_bits(reader: &mut RbspReader<'_>, end: usize, count: u32) -> Option<u32> {
    if !t35_fits(reader, end, count as usize) {
        return None;
    }
    reader.bits(count)
}

/// Bounded RBSP skip for the T.35 walk: `None` without consuming past `end`.
fn t35_skip(reader: &mut RbspReader<'_>, end: usize, count: usize) -> Option<()> {
    if !t35_fits(reader, end, count) {
        return None;
    }
    reader.skip(count)
}

/// The HDR10+ peak from one T.35 payload at the reader's byte-aligned start, bounded to
/// `end` (the payload's declared end), or `None` when the payload is not HDR10+ or is
/// truncated within its declared size. Field order mirrors FFmpeg's
/// `av_dynamic_hdr_plus_from_t35`: 6 header bytes, application version, `num_windows`
/// (2 bits), per-extra-window geometry (153 bits each, windows >= 2), targeted-display
/// luminance (27 bits) and its flag, the optional targeted actual-peak matrix
/// (5-bit rows/cols, then rows*cols 4-bit values, rows/cols in 2..=25) when the flag is
/// set, then the first window's three 17-bit MaxSCL values. FFmpeg stores MaxSCL as
/// `raw/100000` and `hdr10_plus_peak` maps it back with `10000 * num/den`, i.e.
/// `raw / 10` here; `media::Frame::hdr10_plus_peak` behaviour is mirrored exactly
/// (window 0 only, a zero peak is no peak).
pub(crate) fn hdr10_plus_peak_from_t35(reader: &mut RbspReader<'_>, end: usize) -> Option<f32> {
    const HEADER: [u8; 6] = [0xB5, 0x00, 0x3C, 0x00, 0x01, 0x04];
    for want in HEADER {
        if t35_byte(reader, end)? != want {
            return None;
        }
    }
    t35_byte(reader, end)?; // application_version
    let num_windows = t35_bits(reader, end, 2)?;
    if num_windows == 0 {
        return None;
    }
    for _ in 1..num_windows {
        // Extra-window geometry, in FFmpeg's field order (153 bits total).
        t35_skip(reader, end, 16)?; // window_upper_left_corner_x
        t35_skip(reader, end, 16)?; // window_upper_left_corner_y
        t35_skip(reader, end, 16)?; // window_lower_right_corner_x
        t35_skip(reader, end, 16)?; // window_lower_right_corner_y
        t35_skip(reader, end, 16)?; // center_of_ellipse_x
        t35_skip(reader, end, 16)?; // center_of_ellipse_y
        t35_skip(reader, end, 8)?; // rotation_angle
        t35_skip(reader, end, 16)?; // semimajor_axis_internal_ellipse
        t35_skip(reader, end, 16)?; // semimajor_axis_external_ellipse
        t35_skip(reader, end, 16)?; // semiminor_axis_external_ellipse
        t35_skip(reader, end, 1)?; // overlap_process_option
    }
    t35_skip(reader, end, 27)?; // targeted_system_display_maximum_luminance
    if t35_bits(reader, end, 1)? == 1 {
        // targeted_system_display_actual_peak_luminance_flag: matrix follows.
        let rows = t35_bits(reader, end, 5)?;
        let cols = t35_bits(reader, end, 5)?;
        if !(2..=25).contains(&rows) || !(2..=25).contains(&cols) {
            return None;
        }
        t35_skip(reader, end, (rows * cols * 4) as usize)?;
    }
    let mut peak = 0u32;
    for _ in 0..3 {
        peak = peak.max(t35_bits(reader, end, 17)?);
    }
    (peak > 0).then_some(peak as f32 / 10.0)
}

/// Skips one reshaping coefficient exactly as FFmpeg's `get_se_coef` reads it: Exp-Golomb
/// integer plus `coef_log2_denom` fraction bits (fixed point), or one 32-bit float.
fn skip_se_coef(reader: &mut RbspReader<'_>, fixed: bool, denom_bits: u32) -> Option<()> {
    if fixed {
        reader.se()?;
        reader.bits(denom_bits)?;
    } else {
        reader.bits(32)?;
    }
    Some(())
}

/// Same walk for FFmpeg's `get_ue_coef` (NLQ parameters).
fn skip_ue_coef(reader: &mut RbspReader<'_>, fixed: bool, denom_bits: u32) -> Option<()> {
    if fixed {
        reader.ue()?;
        reader.bits(denom_bits)?;
    } else {
        reader.bits(32)?;
    }
    Some(())
}

/// [`DolbyVisionRaw`] from one HEVC RPU payload (the bytes after the 2-byte NAL header),
/// walking only the fields FFmpeg's `ff_dovi_rpu_parse` needs to reach L1 and the source
/// maximum: the `0x19` prefix byte, type-2 header, reshaping mapping (skipped by count),
/// display-management data, and its version-1 extension blocks. Anything this stateless
/// walk cannot do — a `use_prev_vdr_rpu` frame, compressed DM above level 1, an unsupported
/// `rpu_format`, a mapping method past polynomial/MMR — yields `None`, never a guessed peak.
pub fn dolby_vision_from_rpu_payload(payload: &[u8]) -> Option<DolbyVisionRaw> {
    let mut reader = RbspReader::new(payload);
    if reader.byte()? != 25 {
        return None; // RPU NAL prefix byte
    }
    dolby_vision_from_rpu_body(&mut reader)
}

/// Extracts HDR10+ peak and Dolby Vision Profile 10.1 RPU metadata from one AV1
/// `OBU_METADATA` payload (starting at `metadata_type` LEB128).
pub fn av1_metadata_obu_sei(payload: &[u8]) -> SeiMetadata {
    let Some((metadata_type, rest)) = read_leb128(payload) else {
        return SeiMetadata::default();
    };
    if metadata_type != 4 {
        // Only METADATA_TYPE_ITUT_T35 carries HDR10+ or Dolby Vision RPUs.
        return SeiMetadata::default();
    }
    let mut found = SeiMetadata::default();
    if let Some(peak) = hdr10_plus_peak_from_t35(&mut RbspReader::raw(rest), rest.len() * 8) {
        found.hdr10_plus_peak = Some(peak);
    }
    if let Some(dovi) = dolby_vision_from_av1_t35(rest) {
        found.dolby_vision = Some(dovi);
    }
    found
}

fn read_leb128(data: &[u8]) -> Option<(u64, &[u8])> {
    let mut value = 0u64;
    for (i, &byte) in data.iter().take(8).enumerate() {
        value |= u64::from(byte & 0x7F) << (i * 7);
        if byte & 0x80 == 0 {
            return Some((value, &data[i + 1..]));
        }
    }
    None
}

fn read_emdf_variable(reader: &mut RbspReader<'_>, count: u32) -> Option<u32> {
    let mut value = 0u32;
    for _ in 0..8 {
        value = value.checked_shl(count)?.checked_add(reader.bits(count)?)?;
        if reader.bit()? == 0 {
            return Some(value);
        }
        value = value.checked_add(1)?;
    }
    None
}

/// Parses an AV1 ITU-T T.35 Dolby Vision Profile 10 EMDF container (`0xB5 0x00 0x3B 0x00 0x00 0x08 0x00`)
/// and extracts the embedded RPU body (which omits the HEVC `0x19` prefix and emulation prevention).
pub fn dolby_vision_from_av1_t35(t35: &[u8]) -> Option<DolbyVisionRaw> {
    const HEADER: [u8; 7] = [0xB5, 0x00, 0x3B, 0x00, 0x00, 0x08, 0x00];
    let body = t35.strip_prefix(&HEADER)?;
    let mut reader = RbspReader::raw(body);
    let version = reader.bits(2)?;
    if version == 3 {
        read_emdf_variable(&mut reader, 2)?;
    }
    let key_id = reader.bits(3)?;
    if key_id == 7 {
        read_emdf_variable(&mut reader, 3)?;
    }
    for _ in 0..64 {
        let mut payload_id = reader.bits(5)?;
        if payload_id == 0 {
            return None;
        }
        if payload_id == 31 {
            payload_id = payload_id.checked_add(read_emdf_variable(&mut reader, 5)?)?;
        }
        if reader.bit()? == 1 {
            reader.skip(12)?; // smploffste
        }
        if reader.bit()? == 1 {
            read_emdf_variable(&mut reader, 11)?; // duratione
        }
        if reader.bit()? == 1 {
            read_emdf_variable(&mut reader, 2)?; // groupide
        }
        if reader.bit()? == 1 {
            let codec_data_size = reader.bits(8)? as usize;
            reader.skip(codec_data_size.checked_mul(8)?)?;
        }
        let _discard_unknown = reader.bit()?;
        let payload_size = read_emdf_variable(&mut reader, 8)? as usize;
        if payload_size > 65_536 {
            return None;
        }
        if payload_id == 256 {
            let mut rpu_bytes = Vec::with_capacity(payload_size);
            for _ in 0..payload_size {
                rpu_bytes.push(reader.bits(8)? as u8);
            }
            return dolby_vision_from_rpu_body(&mut RbspReader::raw(&rpu_bytes));
        }
        reader.skip(payload_size.checked_mul(8)?)?;
    }
    None
}

fn dolby_vision_from_rpu_body(reader: &mut RbspReader<'_>) -> Option<DolbyVisionRaw> {
    if reader.bits(6)? != 2 {
        return None; // rpu_type
    }
    if reader.bits(11)? & 0x700 != 0 {
        return None; // rpu_format: only the format FFmpeg parses here
    }
    let profile = reader.bits(4)? as u8;
    reader.bits(4)?; // vdr_rpu_level
    if reader.bit()? == 0 {
        return None; // vdr_seq_info_present_flag: FFmpeg rejects RPUs without it
    }
    reader.bit()?; // chroma_resampling_explicit_filter_flag (no filter idc follows)
    let (fixed, denom_bits) = match reader.bits(2)? {
        0 => {
            let denom = reader.ue()?;
            if !(13..=32).contains(&denom) {
                return None;
            }
            (true, denom)
        }
        1 => (false, 32),
        _ => return None,
    };
    reader.bits(2)?; // vdr_rpu_normalized_idc
    let bl_full_range = reader.bit()? as u8;
    let bl_bit_depth_minus8 = reader.ue()?;
    if bl_bit_depth_minus8 > 8 {
        return None;
    }
    let el_bit_depth_minus8 = reader.ue()? & 0xFF;
    if el_bit_depth_minus8 > 8 {
        return None;
    }
    if reader.ue()? > 8 {
        return None; // vdr_bit_depth_minus8
    }
    let bl_bit_depth = bl_bit_depth_minus8 + 8;
    let el_bit_depth = el_bit_depth_minus8 + 8;
    reader.bit()?; // spatial_resampling_filter_flag
    let dm_compression = reader.bits(3)?;
    if dm_compression > 1 {
        return None;
    }
    reader.bit()?; // el_spatial_resampling_filter_flag
    let disable_residual = reader.bit()?;
    let dm_present = reader.bit()?;
    if reader.bit()? == 1 {
        // use_prev_vdr_rpu_flag: the mapping lives in an earlier RPU; a stateless
        // per-frame extractor cannot reuse it, so this frame carries no DV summary.
        return None;
    }

    // rpu_data_mapping: walked by count, values discarded.
    reader.ue()?; // vdr_rpu_id
    reader.ue()?; // mapping_color_space
    reader.ue()?; // mapping_chroma_format_idc
    let mut num_pivots = [0u32; 3];
    for slot in &mut num_pivots {
        let minus2 = reader.ue()?;
        if minus2 >= 32 {
            return None; // bounded walk: implausible pivot count
        }
        *slot = minus2 + 2;
        reader.skip((*slot * bl_bit_depth) as usize)?;
    }
    let use_nlq = disable_residual == 0;
    if use_nlq {
        if reader.bits(3)? != 0 {
            return None; // nlq_method_idc: only linear deadzone is walked
        }
        reader.skip((2 * bl_bit_depth) as usize)?;
    }
    if reader.ue()? > 0xFFFE || reader.ue()? > 0xFFFE {
        return None; // num_x/y_partitions_minus1 (FFmpeg validates the +1 sums)
    }
    for pivots in num_pivots {
        for _ in 0..pivots - 1 {
            match reader.ue()? {
                0 => {
                    // Polynomial: order, coefficients.
                    let order_minus1 = reader.ue()?;
                    if order_minus1 > 1 {
                        return None;
                    }
                    if order_minus1 == 0 && reader.bit()? == 1 {
                        return None; // linear interpolation: FFmpeg rejects it here too
                    }
                    for _ in 0..=order_minus1 + 1 {
                        skip_se_coef(reader, fixed, denom_bits)?;
                    }
                }
                1 => {
                    // MMR: order, constant, coefficients.
                    let order_minus1 = reader.bits(2)?;
                    if order_minus1 > 2 {
                        return None;
                    }
                    skip_se_coef(reader, fixed, denom_bits)?;
                    for _ in 0..order_minus1 + 1 {
                        for _ in 0..7 {
                            skip_se_coef(reader, fixed, denom_bits)?;
                        }
                    }
                }
                _ => return None,
            }
        }
    }
    if use_nlq {
        for _ in 0..3 {
            reader.skip(el_bit_depth as usize)?;
            skip_ue_coef(reader, fixed, denom_bits)?;
            skip_ue_coef(reader, fixed, denom_bits)?;
            skip_ue_coef(reader, fixed, denom_bits)?;
        }
    }

    let mut source_max_pq = 0u16;
    let mut l1_max_pq: Option<u16> = None;
    if dm_present == 1 {
        let affected = reader.ue()?;
        if affected != reader.ue()? {
            return None; // affected_dm_metadata_id != current_dm_metadata_id
        }
        reader.ue()?; // scene_refresh_flag
        if dm_compression == 0 {
            reader.skip(9 * 16 + 3 * 32 + 9 * 16)?; // ycc_to_rgb, offsets, rgb_to_lms
            reader.skip(16 + 16 + 16 + 32)?; // signal_eotf and its parameters
            if !(8..=16).contains(&reader.bits(5)?) {
                return None; // signal_bit_depth
            }
            reader.skip(2 + 2 + 2)?; // signal_color_space, chroma_format, full_range
            reader.skip(12)?; // source_min_pq
            source_max_pq = reader.bits(12)? as u16;
            reader.skip(10)?; // source_diagonal
        }
        // Version-1 extension blocks: ue(byte length), u8 level, payload. Only L1's
        // maximum PQ (12 bits after its minimum) is taken; other blocks skip by length.
        let num_ext_blocks = reader.ue()?;
        if num_ext_blocks > 64 {
            return None; // bounded walk
        }
        reader.align();
        for _ in 0..num_ext_blocks {
            let block_len = reader.ue()? as usize;
            let level = reader.bits(8)?;
            let start = reader.consumed;
            let block_bits = block_len.checked_mul(8)?;
            if level == 1 {
                if block_bits >= 36 {
                    reader.skip(12)?; // min_pq
                    l1_max_pq = Some(reader.bits(12)? as u16);
                }
                break;
            }
            let end = start.checked_add(block_bits)?;
            if reader.consumed > end {
                return None;
            }
            reader.skip(end - reader.consumed)?;
        }
    }
    Some(DolbyVisionRaw {
        vdr_rpu_profile: profile,
        bl_video_full_range_flag: bl_full_range != 0,
        l1_max_pq,
        source_max_pq,
    })
}

/// One SEI payloadType/payloadSize run starting from its first byte (0xFF bytes count 255
/// each, the final byte adds its value).
pub(crate) fn sei_varlen(reader: &mut RbspReader<'_>, first: u8) -> Option<u32> {
    let mut value = 0u32;
    let mut cur = first;
    loop {
        if cur == 0xFF {
            value = value.checked_add(255)?;
            cur = reader.byte()?;
        } else {
            return value.checked_add(u32::from(cur));
        }
    }
}

/// MSB-first bit reader over an RBSP byte stream (emulation-prevention bytes skipped on the
/// fly), returning `None` past the end so malformed SEI/RPU payloads stop the walk.
pub(crate) struct RbspReader<'a> {
    data: &'a [u8],
    pos: usize,
    zeros: u8,
    cur: u8,
    left: u32,
    unescape: bool,
    pub(crate) consumed: usize,
}

impl<'a> RbspReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            zeros: 0,
            cur: 0,
            left: 0,
            unescape: true,
            consumed: 0,
        }
    }

    /// Raw MSB-first bit reader without Annex-B `0x00 0x00 0x03` unescaping (used by AV1 OBUs).
    pub(crate) fn raw(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            zeros: 0,
            cur: 0,
            left: 0,
            unescape: false,
            consumed: 0,
        }
    }

    fn fetch_byte(&mut self) -> Option<u8> {
        loop {
            let byte = *self.data.get(self.pos)?;
            self.pos += 1;
            if self.unescape {
                if self.zeros >= 2 && byte == 3 {
                    self.zeros = 0;
                    continue;
                }
                self.zeros = if byte == 0 {
                    self.zeros.saturating_add(1)
                } else {
                    0
                };
            }
            return Some(byte);
        }
    }

    /// Next RBSP byte; byte reads only happen at a byte boundary (SEI message framing).
    pub(crate) fn byte(&mut self) -> Option<u8> {
        if self.left != 0 {
            return None;
        }
        let byte = self.fetch_byte()?;
        self.consumed += 8;
        Some(byte)
    }

    pub(crate) fn bits(&mut self, count: u32) -> Option<u32> {
        debug_assert!(count <= 32);
        let mut value = 0u32;
        let mut remaining = count;
        while remaining > 0 {
            if self.left == 0 {
                self.cur = self.fetch_byte()?;
                self.left = 8;
            }
            let take = remaining.min(self.left);
            let shift = self.left - take;
            value = (value << take) | ((u32::from(self.cur) >> shift) & ((1u32 << take) - 1));
            self.left -= take;
            remaining -= take;
            self.consumed += take as usize;
        }
        Some(value)
    }

    pub(crate) fn bit(&mut self) -> Option<u32> {
        self.bits(1)
    }

    pub(crate) fn skip(&mut self, count: usize) -> Option<()> {
        // Upper bound on remaining RBSP bits (emulation-prevention bytes can only
        // reduce the real count): reject impossible skips upfront in O(1) before
        // touching the loop.
        let max_available = self
            .data
            .len()
            .saturating_sub(self.pos)
            .saturating_mul(8)
            .saturating_add(self.left as usize);
        if count > max_available {
            return None;
        }
        let mut remaining = count;
        if self.left > 0 {
            let take = remaining.min(self.left as usize) as u32;
            self.left -= take;
            remaining -= take as usize;
            self.consumed += take as usize;
        }
        while remaining >= 8 {
            self.fetch_byte()?;
            remaining -= 8;
            self.consumed += 8;
        }
        if remaining > 0 {
            self.cur = self.fetch_byte()?;
            self.left = 8 - remaining as u32;
            self.consumed += remaining;
        }
        Some(())
    }

    pub(crate) fn align(&mut self) {
        self.consumed += self.left as usize;
        self.left = 0;
    }

    pub(crate) fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0u32;
        loop {
            if self.bit()? == 1 {
                break;
            }
            zeros += 1;
            if zeros >= 32 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        ((1u32 << zeros) - 1).checked_add(self.bits(zeros)?)
    }

    pub(crate) fn se(&mut self) -> Option<i64> {
        let code = i64::from(self.ue()?);
        Some(if code % 2 == 1 {
            (code + 1) / 2
        } else {
            -code / 2
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal MSB-first bit writer for crafting SEI/RPU payloads.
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
                if shift < 32 && (value >> shift) & 1 == 1 {
                    self.bytes[at] |= 0x80 >> (self.bit_pos % 8);
                }
                self.bit_pos += 1;
            }
        }

        fn write_bool(&mut self, value: bool) {
            self.write_bits(u32::from(value), 1);
        }

        fn ue(&mut self, value: u32) {
            let code = value + 1;
            let zeros = 31 - code.leading_zeros();
            for _ in 0..zeros {
                self.write_bool(false);
            }
            self.write_bits(code, zeros + 1);
        }

        fn se(&mut self, value: i32) {
            self.ue(if value > 0 {
                (2 * value - 1) as u32
            } else {
                (-2 * value) as u32
            });
        }

        fn align(&mut self) {
            while !self.bit_pos.is_multiple_of(8) {
                self.write_bool(false);
            }
        }

        fn zeros(&mut self, count: u32) {
            self.write_bits(0, count);
        }
    }

    /// Inserts emulation-prevention bytes (RBSP escaping) into a crafted payload.
    fn escape_rbsp(payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(payload.len() + 4);
        let mut zeros = 0;
        for &byte in payload {
            if zeros >= 2 && byte <= 3 {
                out.push(3);
                zeros = 0;
            }
            out.push(byte);
            zeros = if byte == 0 { zeros + 1 } else { 0 };
        }
        out
    }

    /// One HDR10+ T.35 SEI message payload (after type/size framing) with the given MaxSCL.
    fn hdr10plus_payload(maxscl: [u32; 3]) -> Vec<u8> {
        hdr10plus_payload_ext(1, None, maxscl)
    }

    /// HDR10+ T.35 payload in FFmpeg's field order: extra-window geometry, targeted
    /// luminance + flag, optional targeted-peak matrix, then first-window MaxSCL.
    fn hdr10plus_payload_ext(
        num_windows: u32,
        targeted_matrix: Option<(u32, u32)>,
        maxscl: [u32; 3],
    ) -> Vec<u8> {
        let mut bits = BitWriter::default();
        for byte in [0xB5u8, 0x00, 0x3C, 0x00, 0x01, 0x04, 0x01] {
            bits.write_bits(u32::from(byte), 8);
        }
        bits.write_bits(num_windows, 2); // num_windows
        for _ in 1..num_windows {
            bits.write_bits(100, 16); // window_upper_left_corner_x
            bits.write_bits(120, 16); // window_upper_left_corner_y
            bits.write_bits(500, 16); // window_lower_right_corner_x
            bits.write_bits(520, 16); // window_lower_right_corner_y
            bits.write_bits(300, 16); // center_of_ellipse_x
            bits.write_bits(320, 16); // center_of_ellipse_y
            bits.write_bits(45, 8); // rotation_angle
            bits.write_bits(200, 16); // semimajor_axis_internal_ellipse
            bits.write_bits(210, 16); // semimajor_axis_external_ellipse
            bits.write_bits(190, 16); // semiminor_axis_external_ellipse
            bits.write_bool(true); // overlap_process_option
        }
        bits.write_bits(0, 27); // targeted_system_display_maximum_luminance
        bits.write_bool(targeted_matrix.is_some()); // targeted actual-peak flag
        if let Some((rows, cols)) = targeted_matrix {
            bits.write_bits(rows, 5);
            bits.write_bits(cols, 5);
            for i in 0..rows * cols {
                bits.write_bits((i + 1) % 16, 4);
            }
        }
        for value in maxscl {
            bits.write_bits(value, 17);
        }
        bits.align();
        bits.bytes
    }

    fn sei_message(payload: &[u8]) -> Vec<u8> {
        sei_message_declared(payload, None)
    }

    fn sei_message_declared(payload: &[u8], declared_size: Option<u8>) -> Vec<u8> {
        let size = declared_size.unwrap_or(payload.len() as u8);
        let mut message = vec![0x04, size];
        message.extend_from_slice(payload);
        message.push(0x80); // rbsp_trailing_bits
        message
    }

    fn hevc_sei_au(maxscl: [u32; 3]) -> Vec<u8> {
        hevc_sei_au_payload(&hdr10plus_payload(maxscl), None)
    }

    fn hevc_sei_au_payload(payload: &[u8], declared_size: Option<u8>) -> Vec<u8> {
        let mut au = vec![0x00, 0x00, 0x00, 0x01, 39 << 1, 0x01];
        au.extend(escape_rbsp(&sei_message_declared(payload, declared_size)));
        au.extend_from_slice(&[0x00, 0x00, 0x01, 0x26, 0x01, 0xAF, 0x02]);
        au
    }

    fn h264_sei_au(maxscl: [u32; 3]) -> Vec<u8> {
        let mut au = vec![0x00, 0x00, 0x00, 0x01, 0x06];
        au.extend(escape_rbsp(&sei_message(&hdr10plus_payload(maxscl))));
        au.extend_from_slice(&[0x00, 0x00, 0x01, 0x65, 0x88]);
        au
    }

    #[test]
    fn hdr10plus_peak_is_the_first_windows_largest_maxscl_in_nits() {
        // FFmpeg maps MaxSCL raw/100000 back with 10000 * num/den: raw 9000 is 900 nits.
        let au = hevc_sei_au([4000, 9000, 2500]);
        let found = sei_metadata(Codec::Hevc, &au);
        assert_eq!(found.hdr10_plus_peak, Some(900.0));
        assert_eq!(found.dolby_vision, None);
        assert_eq!(
            sei_metadata(Codec::H264, &h264_sei_au([4000, 9000, 2500])).hdr10_plus_peak,
            Some(900.0)
        );
    }

    #[test]
    fn hevc_validation_collects_metadata_and_still_checks_later_nals() {
        let clip = crate::mp4::read(crate::latency_bench::HEVC_CLIP).unwrap();
        let hdr = hevc_sei_au([4000, 9000, 2500]);
        let mut au = vec![0, 0, 0, 1];
        au.extend_from_slice(nal_units(&hdr).next().unwrap().payload);
        au.extend_from_slice(&clip.samples[0]);
        let mut parser = crate::native_decode::HevcParser::new();
        let info = parser.parse_access_unit(&au).unwrap();
        assert_eq!(info.sei.hdr10_plus_peak, Some(900.0));
        let next = parser.parse_access_unit(&clip.samples[1]).unwrap();
        assert_eq!(next.sei.hdr10_plus_peak, None);

        au.extend_from_slice(&[0, 0, 1, 0x26]); // truncated two-byte HEVC header
        assert!(parser.parse_access_unit(&au).is_err());
    }

    #[test]
    fn hdr10plus_rejects_zero_wrong_provider_and_truncation() {
        assert_eq!(
            sei_metadata(Codec::Hevc, &hevc_sei_au([0, 0, 0])).hdr10_plus_peak,
            None,
            "zero peak is no peak"
        );
        let mut wrong = hevc_sei_au([4000, 9000, 2500]);
        let at = wrong
            .iter()
            .position(|&b| b == 0x3C)
            .expect("provider byte");
        wrong[at] = 0x3D;
        assert_eq!(
            sei_metadata(Codec::Hevc, &wrong).hdr10_plus_peak,
            None,
            "another provider's T.35"
        );
        let mut truncated = hevc_sei_au([4000, 9000, 2500]);
        let slice_at = truncated
            .windows(4)
            .position(|w| w == [0x00, 0x00, 0x01, 0x26])
            .expect("slice start");
        truncated.truncate(slice_at - 3);
        assert_eq!(
            sei_metadata(Codec::Hevc, &truncated).hdr10_plus_peak,
            None,
            "truncated mid-MaxSCL"
        );
    }

    #[test]
    fn hdr10plus_two_windows_skips_extra_window_geometry() {
        // The 153-bit geometry of window 1 precedes the targeted fields; reading MaxSCL
        // without skipping it fabricates a peak from geometry bits.
        let au = hevc_sei_au_payload(&hdr10plus_payload_ext(2, None, [1000, 5000, 2000]), None);
        assert_eq!(sei_metadata(Codec::Hevc, &au).hdr10_plus_peak, Some(500.0));
    }

    #[test]
    fn hdr10plus_targeted_actual_peak_matrix_is_skipped() {
        // Flag set: 5-bit rows/cols plus rows*cols 4-bit values precede MaxSCL.
        let au = hevc_sei_au_payload(
            &hdr10plus_payload_ext(1, Some((2, 3)), [3000, 8000, 1000]),
            None,
        );
        assert_eq!(sei_metadata(Codec::Hevc, &au).hdr10_plus_peak, Some(800.0));
    }

    #[test]
    fn hdr10plus_short_declared_payload_yields_no_peak() {
        // Declared payloadSize (8 bytes) ends mid targeted-luminance while the MaxSCL
        // bytes still follow in the stream: the bounded parser must not borrow them.
        let au = hevc_sei_au_payload(&hdr10plus_payload([4000, 9000, 2500]), Some(8));
        assert_eq!(
            sei_metadata(Codec::Hevc, &au).hdr10_plus_peak,
            None,
            "declared payload ends before MaxSCL"
        );
    }

    #[test]
    fn no_sei_means_no_metadata() {
        let sdr = [0x00, 0x00, 0x00, 0x01, 0x26, 0x01, 0xAF, 0x02];
        assert_eq!(sei_metadata(Codec::Hevc, &sdr), SeiMetadata::default());
        assert_eq!(
            sei_metadata(Codec::Av1, &sdr),
            SeiMetadata::default(),
            "AV1 deferred with its parser"
        );
        assert_eq!(sei_metadata(Codec::Hevc, &[]), SeiMetadata::default());
    }

    /// A minimal valid RPU (after the 2-byte NAL header) laid out exactly as the walk reads
    /// it: profile 8, full-range base layer, display management present.
    fn crafted_rpu() -> Vec<u8> {
        let mut w = BitWriter::default();
        w.write_bits(25, 8); // prefix byte
        w.write_bits(2, 6); // rpu_type
        w.write_bits(0, 11); // rpu_format (top bits clear)
        w.write_bits(8, 4); // vdr_rpu_profile
        w.write_bits(1, 4); // vdr_rpu_level
        w.write_bool(true); // vdr_seq_info_present_flag
        w.write_bool(false); // chroma_resampling_explicit_filter_flag
        w.write_bits(0, 2); // coefficient data type: fixed point
        w.ue(16); // coef_log2_denom
        w.write_bits(0, 2); // vdr_rpu_normalized_idc
        w.write_bool(true); // bl_video_full_range_flag
        w.ue(2); // bl_bit_depth_minus8 (10-bit)
        w.ue(2); // el_bit_depth_minus8
        w.ue(2); // vdr_bit_depth_minus8
        w.write_bool(false); // spatial_resampling_filter_flag
        w.write_bits(0, 3); // dm_compression
        w.write_bool(false); // el_spatial_resampling_filter_flag
        w.write_bool(true); // disable_residual_flag
        w.write_bool(true); // dm_present_flag
        w.write_bool(false); // use_prev_vdr_rpu_flag
        w.ue(0); // vdr_rpu_id
        w.ue(0); // mapping_color_space
        w.ue(0); // mapping_chroma_format_idc
        for _ in 0..3 {
            w.ue(0); // num_pivots_minus2 -> 2 pivots
            w.zeros(2 * 10); // pivot values at bl_bit_depth 10
        }
        w.ue(0); // num_x_partitions_minus1
        w.ue(0); // num_y_partitions_minus1
        for _ in 0..3 {
            for _ in 0..1 {
                w.ue(0); // polynomial
                w.ue(0); // order_minus1
                w.write_bool(false); // linear interpolation off
                for _ in 0..2 {
                    w.se(0);
                    w.zeros(16); // coef_log2_denom fraction bits
                }
            }
        }
        // Display management (uncompressed).
        w.ue(0); // affected_dm_metadata_id
        w.ue(0); // current_dm_metadata_id
        w.ue(0); // scene_refresh_flag field
        w.zeros(9 * 16 + 3 * 32 + 9 * 16);
        w.zeros(16 + 16 + 16 + 32);
        w.write_bits(10, 5); // signal_bit_depth
        w.zeros(2 + 2 + 2);
        w.zeros(12); // source_min_pq
        w.write_bits(3000, 12); // source_max_pq
        w.zeros(10); // source_diagonal
        // One version-1 extension block at level 1.
        w.ue(1); // num_ext_blocks
        w.align();
        w.ue(5); // block_len bytes (>= 36 bits of block payload)
        w.write_bits(1, 8); // level 1
        w.zeros(12); // min_pq
        w.write_bits(3500, 12); // L1 max_pq
        w.align();
        w.bytes
    }

    #[test]
    fn dolby_vision_rpu_reads_profile_range_and_maxima() {
        let payload = crafted_rpu();
        let parsed = dolby_vision_from_rpu_payload(&payload).expect("crafted RPU parses");
        assert_eq!(
            parsed,
            DolbyVisionRaw {
                vdr_rpu_profile: 8,
                bl_video_full_range_flag: true,
                l1_max_pq: Some(3500),
                source_max_pq: 3000
            }
        );
        // Through an access unit: type-62 NAL after the 2-byte header.
        let mut au = vec![0x00, 0x00, 0x00, 0x01, 62 << 1, 0x01];
        au.extend(escape_rbsp(&payload));
        au.extend_from_slice(&[0x00, 0x00, 0x01, 0x26, 0x01]);
        let found = sei_metadata(Codec::Hevc, &au);
        assert_eq!(found.dolby_vision, Some(parsed));
        assert_eq!(found.hdr10_plus_peak, None);
    }

    #[test]
    fn dolby_vision_rpu_truncations_yield_none() {
        let payload = crafted_rpu();
        for cut in [0usize, 3, 9, 21, 40] {
            assert_eq!(
                dolby_vision_from_rpu_payload(&payload[..cut.min(payload.len())]),
                None,
                "cut at {cut}"
            );
        }
        assert_eq!(dolby_vision_from_rpu_payload(&[]), None);
        assert_eq!(
            dolby_vision_from_rpu_payload(&[25]),
            None,
            "prefix alone is not an RPU"
        );
    }

    #[test]
    fn rbsp_reader_skip_rejects_large_and_u32_multiple_counts_without_hanging() {
        let data = [0xAA, 0xBB, 0xCC, 0xDD];
        // Both aligned (left == 0) and unaligned (left > 0) states must reject a
        // 2^32-bit skip (and larger multiples/offsets) immediately instead of
        // truncating `(remaining as u32)` to 0 and looping forever.
        let mut huge_skips = vec![usize::MAX];
        if let Ok(two_pow_32) = usize::try_from(1u64 << 32) {
            huge_skips.extend([two_pow_32, two_pow_32 + 3, two_pow_32 * 3]);
        }
        for skip_bits in huge_skips {
            let mut aligned = RbspReader::new(&data);
            assert_eq!(
                aligned.skip(skip_bits),
                None,
                "aligned skip({skip_bits:#x})"
            );

            let mut unaligned = RbspReader::new(&data);
            assert_eq!(unaligned.bits(3), Some(0b101));
            assert_eq!(
                unaligned.skip(skip_bits),
                None,
                "unaligned skip({skip_bits:#x})"
            );
        }

        // Zero-bit skip is a no-op whether aligned or mid-byte.
        let mut zero = RbspReader::new(&data);
        assert_eq!(zero.skip(0), Some(()));
        assert_eq!(zero.consumed, 0);
        assert_eq!(zero.bits(3), Some(0b101));
        assert_eq!(zero.skip(0), Some(()));
        assert_eq!(zero.consumed, 3);

        // Emulation-prevention byte (`00 00 03 01 AB` -> 4 RBSP bytes = 32 bits,
        // even though the raw slice has 5 bytes = 40 bits): skipping 33 bits passes
        // the raw upper-bound check and must still return None at unescaped EOF,
        // while skipping across `00 00 03` must preserve alignment and state.
        let escaped = [0x00, 0x00, 0x03, 0x01, 0xAB];
        let mut over = RbspReader::new(&escaped);
        assert_eq!(over.skip(33), None);
        let mut exact = RbspReader::new(&escaped);
        assert_eq!(exact.bits(4), Some(0));
        assert_eq!(exact.skip(20), Some(())); // finishes 0x00, skips 0x00, unescapes 0x03, skips 0x01
        assert_eq!(exact.consumed, 24);
        assert_eq!(exact.byte(), Some(0xAB));
        assert_eq!(exact.skip(1), None);
    }

    #[test]
    fn crafted_dv_rpu_with_u32_multiple_ext_block_len_returns_none_instantly() {
        // Craft a valid DV RPU header up to version-1 extension blocks, then emit a
        // non-L1 extension block with `ue() == 0x2000_0000` -> `block_bits == 2^32`.
        // Before the DDA-01 fix, `RbspReader::skip(0x1_0000_0000)` truncated
        // `remaining as u32` to 0 and spun forever at 100% CPU.
        let mut w = BitWriter::default();
        w.write_bits(25, 8); // prefix byte
        w.write_bits(2, 6); // rpu_type
        w.write_bits(0, 11); // rpu_format
        w.write_bits(8, 4); // vdr_rpu_profile
        w.write_bits(1, 4); // vdr_rpu_level
        w.write_bool(true); // vdr_seq_info_present_flag
        w.write_bool(false); // chroma_resampling_explicit_filter_flag
        w.write_bits(0, 2); // coefficient data type: fixed point
        w.ue(16); // coef_log2_denom
        w.write_bits(0, 2); // vdr_rpu_normalized_idc
        w.write_bool(true); // bl_video_full_range_flag
        w.ue(2); // bl_bit_depth_minus8 (10-bit)
        w.ue(2); // el_bit_depth_minus8
        w.ue(2); // vdr_bit_depth_minus8
        w.write_bool(false); // spatial_resampling_filter_flag
        w.write_bits(1, 3); // dm_compression = 1 (skips uncompressed matrix)
        w.write_bool(false); // el_spatial_resampling_filter_flag
        w.write_bool(true); // disable_residual_flag
        w.write_bool(true); // dm_present_flag
        w.write_bool(false); // use_prev_vdr_rpu_flag
        w.ue(0); // vdr_rpu_id
        w.ue(0); // mapping_color_space
        w.ue(0); // mapping_chroma_format_idc
        for _ in 0..3 {
            w.ue(0); // num_pivots_minus2 -> 2 pivots
            w.zeros(2 * 10);
        }
        w.ue(0); // num_x_partitions_minus1
        w.ue(0); // num_y_partitions_minus1
        for _ in 0..3 {
            w.ue(0); // polynomial
            w.ue(0); // order_minus1
            w.write_bool(false); // linear interpolation off
            for _ in 0..2 {
                w.se(0);
                w.zeros(16);
            }
        }
        // Display management (compressed = 1).
        w.ue(0); // affected_dm_metadata_id
        w.ue(0); // current_dm_metadata_id
        w.ue(0); // scene_refresh_flag
        w.ue(1); // num_ext_blocks
        w.align();
        w.ue(0x2000_0000); // block_len -> block_bits = 0x1_0000_0000 (2^32)
        w.write_bits(2, 8); // level 2 (non-L1 -> triggers skip of block_bits)
        w.write_bits(0xFF, 8); // trailing byte so left > 0 / reader not yet at EOF

        assert_eq!(dolby_vision_from_rpu_payload(&w.bytes), None);
    }

    #[test]
    fn crafted_hdr10plus_sei_with_huge_declared_payload_size_returns_none_instantly() {
        // Non-T.35 SEI message declaring an absurd payloadSize whose skip exceeds the
        // payload buffer, plus a malformed T.35 message (type 4) whose resync skip
        // exceeds the buffer: both must terminate immediately with None.
        let mut unknown_sei = vec![0x05]; // user_data_unregistered (not type 4)
        unknown_sei.extend(std::iter::repeat_n(0xFF, 16));
        unknown_sei.push(0x01); // payloadSize = 16 * 255 + 1 = 4081 bytes (32648 bits)
        unknown_sei.push(0xAA);
        assert_eq!(hdr10_plus_peak_from_sei_payload(&unknown_sei), None);

        let mut bad_t35_sei = vec![0x04]; // user_data_registered_itu_t_t35
        bad_t35_sei.extend(std::iter::repeat_n(0xFF, 16));
        bad_t35_sei.push(0x01);
        bad_t35_sei.extend_from_slice(&[0x00, 0x01, 0x02]); // wrong header -> resync skip
        assert_eq!(hdr10_plus_peak_from_sei_payload(&bad_t35_sei), None);
    }

    #[test]
    fn av1_profile_10_1_metadata_obu_extracts_dolby_vision() {
        // Real Rubylight host AV1 Dolby Vision Profile 10.1 OBU fixture (1-byte header + 2-byte LEB128 size).
        let obu = include_bytes!("../../tests/fixtures/dovi-101-rpu.bin");
        assert_eq!((obu[0] >> 3) & 0xF, 5, "fixture must be OBU_METADATA");
        let (_, payload) = read_leb128(&obu[1..]).expect("fixture OBU size");
        let sei = av1_metadata_obu_sei(payload);
        let dovi = sei
            .dolby_vision
            .expect("AV1 Dolby Vision 10.1 RPU must parse");
        assert!(dovi.l1_max_pq.is_some() || dovi.source_max_pq > 0);
        // Truncations must return None cleanly without panicking.
        for cut in [0usize, 1, 5, 10, 20, payload.len().saturating_sub(1)] {
            let _ = av1_metadata_obu_sei(&payload[..cut.min(payload.len())]);
        }
    }
}
