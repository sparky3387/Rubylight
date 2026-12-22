//! Widens the HEVC picture order count AMF writes in four bits.
//!
//! A decoder derives each picture's POC from the low bits its slices carry,
//! taking the value nearest the last picture it decoded (H.265 8.3.1). AMF
//! writes four (`log2_max_pic_order_cnt_lsb_minus4 = 0`), so a client that
//! drops more than 8 frames before a long-term-reference repair derives a POC
//! 16 too low and looks for a reference it never had (rust/PERFORMANCE.md,
//! October 27). The host sees every picture and so knows every POC: it writes
//! the SPS with [`POC_LSB_BITS`] and each slice header's POC and long-term
//! references to match, which leaves the pictures as they were and lets a
//! repair reach a decoder up to [`ORDER_WINDOW`] frames after its last one.
use super::rbsp::{Reader, Result, Scratch, TRUNCATED, Unsupported, ceil_log2, splice_into};
#[cfg(test)]
use super::rbsp::{Replacement, Writer, unescape, units};

/// Low bits of the POC in the rewritten stream: x265's default, and well
/// within the 16 the standard allows.
pub const POC_LSB_BITS: u32 = 8;
/// How many frames after its last picture a decoder still derives a POC.
pub const ORDER_WINDOW: u64 = 1 << (POC_LSB_BITS - 1);
/// Slice headers end long before this; entry points and extensions included.
const HEADER_LIMIT: usize = 4096;
/// The RBSP bytes read first: a header without many entry points fits.
const HEADER_FIRST: usize = 256;

#[derive(Clone, Default)]
struct Rps {
    /// DeltaPocS0 and UsedByCurrPicS0, nearest first.
    negative: Vec<(i32, bool)>,
    positive: Vec<(i32, bool)>,
}
impl Rps {
    fn len(&self) -> usize {
        self.negative.len() + self.positive.len()
    }
    fn deltas(&self) -> impl Iterator<Item = &(i32, bool)> {
        self.negative.iter().chain(&self.positive)
    }
}

struct Sps {
    lsb_bits: u32,
    separate_colour_plane: bool,
    chroma: bool,
    address_bits: u32,
    sao: bool,
    temporal_mvp: bool,
    long_term: bool,
    sets: Vec<Rps>,
}

struct Pps {
    sps: usize,
    dependent_slices: bool,
    output_flag: bool,
    extra_bits: usize,
    cabac_init: bool,
    l0_default: u32,
    l1_default: u32,
    chroma_offsets: bool,
    deblocking_override: bool,
    deblocking_disabled: bool,
    loop_filter_across_slices: bool,
    entry_points: bool,
    lists_modification: bool,
    header_extension: bool,
}

/// The POC and full long-term POCs of the picture being rewritten, for its
/// later slices.
struct Picture {
    poc: i64,
    long_term: Vec<(u32, i64)>,
}

/// Rewrites AMF's HEVC output in order, one buffer at a time.
#[derive(Default)]
pub struct PictureOrder {
    sps: Vec<Option<Sps>>,
    pps: Vec<Option<Pps>>,
    /// prevTid0Pic's POC and setOfPrevPocVals (H.265 8.3.1, 7.4.7.1).
    previous: Option<i64>,
    known: Vec<i64>,
    picture: Option<Picture>,
    after_end_of_sequence: bool,
    /// Reusable scratch buffers so steady-state slice rewriting allocates nothing.
    rbsp: Scratch,
    known_scratch: Vec<i64>,
    long_term: Vec<(u32, bool, Option<u32>)>,
    resolved: Vec<(u32, i64)>,
}

impl PictureOrder {
    /// The buffer with its POC widened, `None` when nothing in it changes.
    /// An error leaves the stream unrewritable: what came before already was.
    pub fn rewrite(&mut self, bytes: &[u8]) -> Result<Option<Vec<u8>>> {
        let mut output = Vec::new();
        Ok(self.rewrite_into(bytes, &mut output)?.then_some(output))
    }

    /// Parses `bytes` and records the edits needed to widen its POC, without
    /// assembling an output buffer. Returns `false` when nothing in the frame
    /// changes (so no output buffer needs to be acquired); when `true`,
    /// [`apply_planned_into`](Self::apply_planned_into) writes the rewritten
    /// frame. Parameter sets and IRAP picture order state are always parsed
    /// and remembered.
    pub fn plan_rewrite(&mut self, bytes: &[u8]) -> Result<bool> {
        self.rbsp.begin(bytes);
        for index in 0..self.rbsp.nals.len() {
            let (start, end) = self.rbsp.nals[index];
            match self.unit_into(&bytes[start..end]) {
                Ok(Some((head, rest))) => self.rbsp.push_edit(start, end, head, rest),
                Ok(None) => {}
                Err(error) => {
                    self.rbsp.edits.clear();
                    return Err(error);
                }
            }
        }
        Ok(!self.rbsp.edits.is_empty())
    }

    /// Assembles the edits planned by [`plan_rewrite`](Self::plan_rewrite)
    /// into `output`, which is cleared first and keeps its capacity, so a
    /// pooled buffer takes a frame without a new allocation. `bytes` must be
    /// the same frame passed to `plan_rewrite`; when nothing was planned,
    /// `output` is left empty.
    pub fn apply_planned_into(&mut self, bytes: &[u8], output: &mut Vec<u8>) -> Result<()> {
        output.clear();
        if !self.rbsp.edits.is_empty() {
            self.rbsp.assemble(bytes, output);
        }
        Ok(())
    }

    /// [`rewrite`](Self::rewrite) into `output`, which is cleared first and
    /// keeps its capacity, so a pooled buffer takes a frame without a new
    /// allocation. `false` when nothing changes, with `output` left empty.
    pub fn rewrite_into(&mut self, bytes: &[u8], output: &mut Vec<u8>) -> Result<bool> {
        output.clear();
        if !self.plan_rewrite(bytes)? {
            return Ok(false);
        }
        self.apply_planned_into(bytes, output)?;
        Ok(true)
    }

    #[cfg(test)]
    fn unit(&mut self, nal: &[u8]) -> Result<Option<Replacement>> {
        self.rbsp.heads.clear();
        Ok(self
            .unit_into(nal)?
            .map(|(range, rest)| (self.rbsp.heads[range].to_vec(), rest)))
    }

    fn unit_into(&mut self, nal: &[u8]) -> Result<Option<(std::ops::Range<usize>, usize)>> {
        if nal.len() < 3 {
            return Ok(None);
        }
        if nal[0] & 1 != 0 || nal[1] >> 3 != 0 {
            return Err(Unsupported("layered HEVC"));
        }
        match (nal[0] >> 1) & 63 {
            kind @ 0..=21 => match self.slice_into(kind, nal, HEADER_FIRST) {
                Err(TRUNCATED) if nal.len() > 2 + HEADER_FIRST => {
                    self.slice_into(kind, nal, HEADER_LIMIT)
                }
                result => result,
            },
            22..=31 => Err(Unsupported("reserved HEVC slice type")),
            33 => self.parameter_set_into(nal),
            34 => {
                self.rbsp.unescape(&nal[2..], usize::MAX);
                let (id, pps) = picture_parameter_set(&self.rbsp.rbsp)?;
                self.pps.resize_with(self.pps.len().max(id + 1), || None);
                self.pps[id] = Some(pps);
                Ok(None)
            }
            36 => {
                self.after_end_of_sequence = true;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn parameter_set_into(
        &mut self,
        nal: &[u8],
    ) -> Result<Option<(std::ops::Range<usize>, usize)>> {
        self.rbsp.unescape(&nal[2..], usize::MAX);
        let (id, sps, field) = sequence_parameter_set(&self.rbsp.rbsp)?;
        let widen = sps.lsb_bits < POC_LSB_BITS;
        self.sps.resize_with(self.sps.len().max(id + 1), || None);
        self.sps[id] = Some(sps);
        if !widen {
            return Ok(None);
        }
        let rbsp = &self.rbsp.rbsp;
        let stop = rbsp
            .iter()
            .rposition(|&byte| byte != 0)
            .map(|index| index * 8 + 7 - rbsp[index].trailing_zeros() as usize)
            .ok_or(Unsupported("SPS without trailing bits"))?;
        self.rbsp.writer.clear();
        self.rbsp.writer.copy(rbsp, 0, field.0);
        self.rbsp.writer.ue(POC_LSB_BITS - 4);
        self.rbsp.writer.copy(rbsp, field.1, stop);
        let finished = self.rbsp.writer.finish_in_place();
        let head_start = self.rbsp.heads.len();
        self.rbsp.heads.extend_from_slice(&nal[..2]);
        super::rbsp::escape(finished, &mut self.rbsp.heads);
        Ok(Some((head_start..self.rbsp.heads.len(), nal.len())))
    }

    /// A slice's header rewritten from its first `limit` RBSP bytes. Nothing
    /// changes before the header has parsed, so a cut one can be read again.
    fn slice_into(
        &mut self,
        kind: u8,
        nal: &[u8],
        limit: usize,
    ) -> Result<Option<(std::ops::Range<usize>, usize)>> {
        let temporal_id = (nal[1] & 7)
            .checked_sub(1)
            .ok_or(Unsupported("NAL temporal id zero"))?;
        self.rbsp.unescape(&nal[2..], limit);
        let rbsp = &self.rbsp.rbsp;
        let mut reader = Reader::new(rbsp);
        let first = reader.flag()?;
        if (16..=23).contains(&kind) {
            reader.skip(1)?;
        }
        let pps_id = reader.ue_max(63, "PPS id")? as usize;
        let pps = self
            .pps
            .get(pps_id)
            .and_then(Option::as_ref)
            .ok_or(Unsupported("slice before its PPS"))?;
        let sps = self
            .sps
            .get(pps.sps)
            .and_then(Option::as_ref)
            .ok_or(Unsupported("slice before its SPS"))?;
        if sps.lsb_bits >= POC_LSB_BITS {
            return Ok(None);
        }
        let mut dependent = false;
        if !first {
            if pps.dependent_slices {
                dependent = reader.flag()?;
            }
            reader.skip(sps.address_bits as usize)?;
        }
        if dependent {
            // Takes its header, POC included, from the segment before it.
            return Ok(None);
        }
        reader.skip(pps.extra_bits)?;
        let slice_type = reader.ue_max(2, "slice type")?;
        if pps.output_flag {
            reader.skip(1)?;
        }
        if sps.separate_colour_plane {
            reader.skip(2)?;
        }
        if kind == 19 || kind == 20 {
            if first {
                let picture = self.picture.get_or_insert_with(|| Picture {
                    poc: 0,
                    long_term: Vec::new(),
                });
                picture.poc = 0;
                picture.long_term.clear();
                self.previous = Some(0);
                self.known.clear();
                self.known.push(0);
                self.after_end_of_sequence = false;
            }
            return Ok(None);
        }
        let poc_at = reader.at;
        let lsb = reader.bits(sps.lsb_bits)?;
        let owned_rps;
        let short_term: &Rps = if !reader.flag()? {
            owned_rps = short_term_set(&mut reader, sps.sets.len(), sps.sets.len(), &sps.sets)?;
            &owned_rps
        } else {
            let bits = ceil_log2(sps.sets.len() as u32);
            let index = reader.bits(bits)? as usize;
            sps.sets
                .get(index)
                .ok_or(Unsupported("short-term set index"))?
        };
        let long_term_at = reader.at;
        self.long_term.clear();
        if sps.long_term {
            for _ in 0..reader.ue_max(32, "long-term pictures")? {
                let lsb = reader.bits(sps.lsb_bits)?;
                let used = reader.flag()?;
                let cycle = if reader.flag()? {
                    Some(reader.ue_max(1 << 24, "MSB cycle")?)
                } else {
                    None
                };
                self.long_term.push((lsb, used, cycle));
            }
        }
        let long_term_end = reader.at;
        let used = short_term.deltas().filter(|(_, used)| *used).count()
            + self.long_term.iter().filter(|(_, used, _)| *used).count();
        let end = rest_of_header(&mut reader, sps, pps, slice_type, used as u32)?;

        let max = 1i64 << sps.lsb_bits;
        let picture = if first {
            let msb = if (16..=18).contains(&kind)
                || (kind == 21 && (self.previous.is_none() || self.after_end_of_sequence))
            {
                0
            } else {
                let previous = self
                    .previous
                    .ok_or(Unsupported("picture before any IRAP"))?;
                let (previous_lsb, lsb) = (previous.rem_euclid(max), i64::from(lsb));
                let msb = previous - previous_lsb;
                if lsb < previous_lsb && previous_lsb - lsb >= max / 2 {
                    msb + max
                } else if lsb > previous_lsb && lsb - previous_lsb > max / 2 {
                    msb - max
                } else {
                    msb
                }
            };
            let poc = msb + i64::from(lsb);
            let mut cycle = 0i64;
            self.resolved.clear();
            for (index, &(lt_lsb, _, delta)) in self.long_term.iter().enumerate() {
                let full = match delta {
                    Some(delta) => {
                        cycle = if index == 0 {
                            i64::from(delta)
                        } else {
                            cycle + i64::from(delta)
                        };
                        i64::from(lt_lsb) + poc - cycle * max - i64::from(lsb)
                    }
                    None => {
                        let mut matches = self
                            .known
                            .iter()
                            .filter(|&&known| known.rem_euclid(max) == i64::from(lt_lsb));
                        match (matches.next(), matches.next()) {
                            (Some(&known), None) => known,
                            _ => return Err(Unsupported("long-term reference not unique")),
                        }
                    }
                };
                self.resolved.push((lt_lsb, full));
            }
            self.known_scratch.clear();
            self.known_scratch.push(poc);
            self.known_scratch.extend(
                short_term
                    .deltas()
                    .map(|(delta, _)| poc + i64::from(*delta)),
            );
            self.known_scratch
                .extend(self.resolved.iter().map(|(_, full)| *full));
            let sub_layer_non_reference = kind <= 14 && kind.is_multiple_of(2);
            if temporal_id == 0 && !sub_layer_non_reference && !(6..=9).contains(&kind) {
                self.previous = Some(poc);
                std::mem::swap(&mut self.known, &mut self.known_scratch);
            } else {
                self.known.push(poc);
            }
            self.after_end_of_sequence = false;
            let picture = self.picture.get_or_insert_with(|| Picture {
                poc: 0,
                long_term: Vec::new(),
            });
            picture.poc = poc;
            std::mem::swap(&mut picture.long_term, &mut self.resolved);
            &*picture
        } else {
            let picture = self
                .picture
                .as_ref()
                .ok_or(Unsupported("slice without its picture's first slice"))?;
            if picture.poc.rem_euclid(max) != i64::from(lsb)
                || picture.long_term.len() != self.long_term.len()
                || picture
                    .long_term
                    .iter()
                    .zip(&self.long_term)
                    .any(|((first, _), (this, _, _))| first != this)
            {
                return Err(Unsupported("slices of one picture disagree"));
            }
            picture
        };

        let wide = 1i64 << POC_LSB_BITS;
        let writer = &mut self.rbsp.writer;
        writer.clear();
        writer.copy(rbsp, 0, poc_at);
        writer.bits(POC_LSB_BITS, picture.poc.rem_euclid(wide) as u32);
        writer.copy(rbsp, poc_at + sps.lsb_bits as usize, long_term_at);
        if sps.long_term {
            writer.ue(self.long_term.len() as u32);
            // Every entry names its MSB, so the reference resolves from the
            // POC alone, whatever else a lossy client still holds.
            let mut previous = 0;
            for ((_, full), (_, used, _)) in picture.long_term.iter().zip(&self.long_term) {
                writer.bits(POC_LSB_BITS, full.rem_euclid(wide) as u32);
                writer.flag(*used);
                writer.flag(true);
                let cycle = picture.poc.div_euclid(wide) - full.div_euclid(wide);
                let delta = u32::try_from(cycle - previous)
                    .map_err(|_| Unsupported("long-term references out of order"))?;
                writer.ue(delta);
                previous = cycle;
            }
        }
        writer.copy(rbsp, long_term_end, end);
        let header = writer.finish_in_place();
        let length = end / 8 + 1;
        Ok(Some(splice_into(
            nal,
            2,
            header,
            &self.rbsp.from,
            length,
            &mut self.rbsp.heads,
        )))
    }
}

fn profile_tier_level(reader: &mut Reader, sub_layers: u32) -> Result<u32> {
    let profile = reader.bits(8)? & 31;
    reader.skip(32 + 4 + 43 + 1 + 8)?;
    let mut present = Vec::new();
    for _ in 0..sub_layers {
        present.push((reader.flag()?, reader.flag()?));
    }
    if sub_layers > 0 {
        reader.skip(2 * (8 - sub_layers as usize))?;
    }
    for (profile, level) in present {
        reader.skip(if profile { 88 } else { 0 } + if level { 8 } else { 0 })?;
    }
    Ok(profile)
}

fn scaling_list_data(reader: &mut Reader) -> Result<()> {
    for size in 0..4 {
        let mut matrix = 0;
        while matrix < 6 {
            if !reader.flag()? {
                reader.ue()?;
            } else {
                if size > 1 {
                    reader.se()?;
                }
                for _ in 0..64.min(1 << (4 + (size << 1))) {
                    reader.se()?;
                }
            }
            matrix += if size == 3 { 3 } else { 1 };
        }
    }
    Ok(())
}

/// st_ref_pic_set(`index`) of `count` in the SPS, and its derivation (H.265
/// 7.3.7, 7.4.8). The slice header's own set has `index == count`.
fn short_term_set(reader: &mut Reader, index: usize, count: usize, sets: &[Rps]) -> Result<Rps> {
    let parsing_slice = index == count;
    if index != 0 && reader.flag()? {
        let delta_index = if parsing_slice {
            reader.ue_max(63, "RPS delta index")? as usize + 1
        } else {
            1
        };
        let reference = index
            .checked_sub(delta_index)
            .and_then(|index| sets.get(index))
            .ok_or(Unsupported("RPS reference"))?;
        let sign = reader.flag()?;
        let magnitude = reader.ue_max(1 << 15, "RPS delta")? as i32 + 1;
        let delta = if sign { -magnitude } else { magnitude };
        let mut used = Vec::with_capacity(reference.len() + 1);
        for _ in 0..=reference.len() {
            let current = reader.flag()?;
            used.push((current, current || reader.flag()?));
        }
        let negatives = reference.negative.len();
        let mut set = Rps::default();
        for (index, &(base, _)) in reference.positive.iter().enumerate().rev() {
            let (current, kept) = used[negatives + index];
            if base + delta < 0 && kept {
                set.negative.push((base + delta, current));
            }
        }
        let (current, kept) = used[reference.len()];
        if delta < 0 && kept {
            set.negative.push((delta, current));
        }
        for (index, &(base, _)) in reference.negative.iter().enumerate() {
            let (current, kept) = used[index];
            if base + delta < 0 && kept {
                set.negative.push((base + delta, current));
            }
        }
        for (index, &(base, _)) in reference.negative.iter().enumerate().rev() {
            let (current, kept) = used[index];
            if base + delta > 0 && kept {
                set.positive.push((base + delta, current));
            }
        }
        if delta > 0 && kept {
            set.positive.push((delta, current));
        }
        for (index, &(base, _)) in reference.positive.iter().enumerate() {
            let (current, kept) = used[negatives + index];
            if base + delta > 0 && kept {
                set.positive.push((base + delta, current));
            }
        }
        if set.len() > 16 {
            return Err(Unsupported("RPS over 16 pictures"));
        }
        return Ok(set);
    }
    let negatives = reader.ue_max(16, "RPS size")?;
    let positives = reader.ue_max(16, "RPS size")?;
    let mut set = Rps::default();
    let mut poc = 0i32;
    for _ in 0..negatives {
        poc -= reader.ue_max(1 << 15, "RPS delta")? as i32 + 1;
        set.negative.push((poc, reader.flag()?));
    }
    poc = 0;
    for _ in 0..positives {
        poc += reader.ue_max(1 << 15, "RPS delta")? as i32 + 1;
        set.positive.push((poc, reader.flag()?));
    }
    Ok(set)
}

/// The SPS, its id and the bit range of log2_max_pic_order_cnt_lsb_minus4.
fn sequence_parameter_set(rbsp: &[u8]) -> Result<(usize, Sps, (usize, usize))> {
    let mut reader = Reader::new(rbsp);
    reader.skip(4)?;
    let sub_layers = reader.bits(3)?;
    if sub_layers > 6 {
        return Err(Unsupported("SPS sub-layers"));
    }
    reader.skip(1)?;
    // Main, Main 10 and Main Still Picture: no range or screen content
    // extension adds slice header syntax.
    if !(1..=3).contains(&profile_tier_level(&mut reader, sub_layers)?) {
        return Err(Unsupported("HEVC profile other than Main or Main 10"));
    }
    let id = reader.ue_max(15, "SPS id")? as usize;
    let chroma_format = reader.ue_max(3, "chroma format")?;
    let separate_colour_plane = chroma_format == 3 && reader.flag()?;
    let width = reader.ue()?;
    let height = reader.ue()?;
    if reader.flag()? {
        for _ in 0..4 {
            reader.ue()?;
        }
    }
    reader.ue()?;
    reader.ue()?;
    let field_start = reader.at;
    let lsb_bits = reader.ue_max(12, "POC LSB length")? + 4;
    let field = (field_start, reader.at);
    let all_sub_layers = reader.flag()?;
    for _ in if all_sub_layers { 0 } else { sub_layers }..=sub_layers {
        reader.ue()?;
        reader.ue()?;
        reader.ue()?;
    }
    let min_block = reader.ue_max(3, "coding block size")? + 3;
    let ctb = min_block + reader.ue_max(3, "coding block size")?;
    if ctb > 6 {
        return Err(Unsupported("CTB over 64"));
    }
    for _ in 0..4 {
        reader.ue()?;
    }
    if reader.flag()? && reader.flag()? {
        scaling_list_data(&mut reader)?;
    }
    reader.skip(1)?;
    let sao = reader.flag()?;
    if reader.flag()? {
        reader.skip(8)?;
        reader.ue()?;
        reader.ue()?;
        reader.skip(1)?;
    }
    let count = reader.ue_max(64, "short-term sets")? as usize;
    let mut sets = Vec::with_capacity(count);
    for index in 0..count {
        let set = short_term_set(&mut reader, index, count, &sets)?;
        sets.push(set);
    }
    let long_term = reader.flag()?;
    if long_term && reader.ue()? > 0 {
        return Err(Unsupported("long-term pictures listed in the SPS"));
    }
    let temporal_mvp = reader.flag()?;
    let size = |samples: u32| samples.div_ceil(1 << ctb);
    let ctbs = size(width)
        .checked_mul(size(height))
        .ok_or(Unsupported("picture size"))?;
    let sps = Sps {
        lsb_bits,
        separate_colour_plane,
        chroma: chroma_format != 0 && !separate_colour_plane,
        address_bits: ceil_log2(ctbs),
        sao,
        temporal_mvp,
        long_term,
        sets,
    };
    Ok((id, sps, field))
}

fn picture_parameter_set(rbsp: &[u8]) -> Result<(usize, Pps)> {
    let mut reader = Reader::new(rbsp);
    let id = reader.ue_max(63, "PPS id")? as usize;
    let sps = reader.ue_max(15, "SPS id")? as usize;
    let dependent_slices = reader.flag()?;
    let output_flag = reader.flag()?;
    let extra_bits = reader.bits(3)? as usize;
    reader.skip(1)?;
    let cabac_init = reader.flag()?;
    let l0_default = reader.ue_max(14, "reference count")?;
    let l1_default = reader.ue_max(14, "reference count")?;
    reader.se()?;
    reader.skip(2)?;
    if reader.flag()? {
        reader.ue()?;
    }
    reader.se()?;
    reader.se()?;
    let chroma_offsets = reader.flag()?;
    let (weighted, weighted_bipred) = (reader.flag()?, reader.flag()?);
    if weighted || weighted_bipred {
        return Err(Unsupported("weighted prediction"));
    }
    reader.skip(1)?;
    let tiles = reader.flag()?;
    let wavefronts = reader.flag()?;
    if tiles {
        let columns = reader.ue_max(64, "tile columns")?;
        let rows = reader.ue_max(64, "tile rows")?;
        if !reader.flag()? {
            for _ in 0..columns + rows {
                reader.ue()?;
            }
        }
        reader.skip(1)?;
    }
    let loop_filter_across_slices = reader.flag()?;
    let (mut deblocking_override, mut deblocking_disabled) = (false, false);
    if reader.flag()? {
        deblocking_override = reader.flag()?;
        deblocking_disabled = reader.flag()?;
        if !deblocking_disabled {
            reader.se()?;
            reader.se()?;
        }
    }
    if reader.flag()? {
        scaling_list_data(&mut reader)?;
    }
    let lists_modification = reader.flag()?;
    reader.ue()?;
    let header_extension = reader.flag()?;
    if reader.flag()? {
        let (range, _multilayer, _three_d, screen_content) = (
            reader.flag()?,
            reader.flag()?,
            reader.flag()?,
            reader.flag()?,
        );
        if range || screen_content {
            return Err(Unsupported("PPS range or screen content extension"));
        }
    }
    let pps = Pps {
        sps,
        dependent_slices,
        output_flag,
        extra_bits,
        cabac_init,
        l0_default,
        l1_default,
        chroma_offsets,
        deblocking_override,
        deblocking_disabled,
        loop_filter_across_slices,
        entry_points: tiles || wavefronts,
        lists_modification,
        header_extension,
    };
    Ok((id, pps))
}

/// Parses the slice header after its reference picture sets, through the
/// alignment bit, and returns where that bit starts (H.265 7.3.6.1).
fn rest_of_header(
    reader: &mut Reader,
    sps: &Sps,
    pps: &Pps,
    slice_type: u32,
    used: u32,
) -> Result<usize> {
    let temporal_mvp = sps.temporal_mvp && reader.flag()?;
    let (mut sao_luma, mut sao_chroma) = (false, false);
    if sps.sao {
        sao_luma = reader.flag()?;
        if sps.chroma {
            sao_chroma = reader.flag()?;
        }
    }
    let bidirectional = slice_type == 0;
    if slice_type < 2 {
        let (mut l0, mut l1) = (pps.l0_default, pps.l1_default);
        if reader.flag()? {
            l0 = reader.ue_max(14, "reference count")?;
            if bidirectional {
                l1 = reader.ue_max(14, "reference count")?;
            }
        }
        if pps.lists_modification && used > 1 {
            let bits = ceil_log2(used) as usize;
            if reader.flag()? {
                reader.skip(bits * (l0 as usize + 1))?;
            }
            if bidirectional && reader.flag()? {
                reader.skip(bits * (l1 as usize + 1))?;
            }
        }
        if bidirectional {
            reader.skip(1)?;
        }
        if pps.cabac_init {
            reader.skip(1)?;
        }
        if temporal_mvp {
            let from_l0 = !bidirectional || reader.flag()?;
            if (from_l0 && l0 > 0) || (!from_l0 && l1 > 0) {
                reader.ue()?;
            }
        }
        reader.ue()?;
    }
    reader.se()?;
    if pps.chroma_offsets {
        reader.se()?;
        reader.se()?;
    }
    let mut deblocking_disabled = pps.deblocking_disabled;
    if pps.deblocking_override && reader.flag()? {
        deblocking_disabled = reader.flag()?;
        if !deblocking_disabled {
            reader.se()?;
            reader.se()?;
        }
    }
    if pps.loop_filter_across_slices && (sao_luma || sao_chroma || !deblocking_disabled) {
        reader.skip(1)?;
    }
    if pps.entry_points {
        let offsets = reader.ue_max(1 << 16, "entry points")? as usize;
        if offsets > 0 {
            let bits = reader.ue_max(31, "entry point length")? as usize + 1;
            reader.skip(offsets * bits)?;
        }
    }
    if pps.header_extension {
        let length = reader.ue_max(256, "slice header extension")? as usize;
        reader.skip(length * 8)?;
    }
    let end = reader.at;
    if !reader.flag()? {
        return Err(Unsupported("slice header alignment"));
    }
    while !reader.at.is_multiple_of(8) {
        if reader.flag()? {
            return Err(Unsupported("slice header alignment"));
        }
    }
    Ok(end)
}

#[cfg(test)]
mod plan_rewrite_tests {
    use super::*;

    const STREAM: &[u8] = include_bytes!("fixtures/amf-hevc-ltr.bin");

    fn annex_b_nal(stream: &[u8], (start, end): (usize, usize)) -> Vec<u8> {
        let mut nal = Vec::with_capacity(4 + (end - start));
        nal.extend_from_slice(&[0, 0, 0, 1]);
        nal.extend_from_slice(&stream[start..end]);
        nal
    }

    #[test]
    fn plan_rewrite_skips_output_on_unchanged_nals_while_tracking_state() {
        let nals = units(STREAM);
        assert!(nals.len() >= 10, "expected VPS/SPS/PPS/IDR + P-slices");

        // 1. Standalone unchanged NALs (VPS, PPS, IDR) on a 4-bit AMF stream must
        //    plan no edits while still recording PPS and IRAP POC state so later
        //    P-slices rewrite cleanly.
        let mut planned = PictureOrder::default();
        let mut reference = PictureOrder::default();

        // VPS: unchanged
        let vps = annex_b_nal(STREAM, nals[0]);
        assert_eq!(planned.plan_rewrite(&vps), Ok(false));
        let mut out = vec![0xEE; 7];
        planned.apply_planned_into(&vps, &mut out).unwrap();
        assert!(out.is_empty());
        let mut ref_out = vec![0xDD; 5];
        assert_eq!(reference.rewrite_into(&vps, &mut ref_out), Ok(false));
        assert!(ref_out.is_empty());

        // SPS (4-bit -> 8-bit): edit needed
        let sps = annex_b_nal(STREAM, nals[1]);
        assert_eq!(planned.plan_rewrite(&sps), Ok(true));
        planned.apply_planned_into(&sps, &mut out).unwrap();
        assert_eq!(reference.rewrite_into(&sps, &mut ref_out), Ok(true));
        assert_eq!(out, ref_out);

        // PPS: unchanged, must still be recorded in `self.pps`
        let pps = annex_b_nal(STREAM, nals[2]);
        assert_eq!(planned.plan_rewrite(&pps), Ok(false));
        assert!(
            planned.pps.iter().any(Option::is_some),
            "PPS must be tracked when plan_rewrite returns false"
        );
        out.extend_from_slice(&[0xAA; 4]);
        planned.apply_planned_into(&pps, &mut out).unwrap();
        assert!(out.is_empty());
        assert_eq!(reference.rewrite_into(&pps, &mut ref_out), Ok(false));

        // IDR: unchanged, must still initialize IRAP POC state (`previous == Some(0)`)
        let idr = annex_b_nal(STREAM, nals[3]);
        assert_eq!(planned.plan_rewrite(&idr), Ok(false));
        assert_eq!(planned.previous, Some(0));
        out.extend_from_slice(&[0xBB; 4]);
        planned.apply_planned_into(&idr, &mut out).unwrap();
        assert!(out.is_empty());
        assert_eq!(reference.rewrite_into(&idr, &mut ref_out), Ok(false));

        // Subsequent P-slices: edits needed and match `rewrite_into` byte-for-byte.
        for &(start, end) in &nals[4..12] {
            let slice = annex_b_nal(STREAM, (start, end));
            assert_eq!(planned.plan_rewrite(&slice), Ok(true));
            planned.apply_planned_into(&slice, &mut out).unwrap();
            assert_eq!(reference.rewrite_into(&slice, &mut ref_out), Ok(true));
            assert_eq!(out, ref_out);
        }

        // 2. Already-widened stream (`lsb_bits >= POC_LSB_BITS`): zero edits across
        //    the entire stream and every individual NAL, while still recording SPS/PPS.
        let widened = PictureOrder::default().rewrite(STREAM).unwrap().unwrap();
        let mut wide_whole = PictureOrder::default();
        assert_eq!(wide_whole.plan_rewrite(&widened), Ok(false));
        assert!(
            wide_whole
                .sps
                .iter()
                .flatten()
                .any(|s| s.lsb_bits >= POC_LSB_BITS)
        );
        assert!(wide_whole.pps.iter().any(Option::is_some));
        let mut wide_out = vec![0xCC; 9];
        wide_whole
            .apply_planned_into(&widened, &mut wide_out)
            .unwrap();
        assert!(wide_out.is_empty());

        let mut wide_nal = PictureOrder::default();
        for unit in units(&widened) {
            let nal = annex_b_nal(&widened, unit);
            assert_eq!(wide_nal.plan_rewrite(&nal), Ok(false));
            wide_out.extend_from_slice(&[0x55; 3]);
            wide_nal.apply_planned_into(&nal, &mut wide_out).unwrap();
            assert!(wide_out.is_empty());
        }
    }

    #[test]
    fn plan_rewrite_apply_matches_rewrite_and_rewrite_into_byte_for_byte() {
        // 1. Whole-stream comparison against `rewrite` and `rewrite_into`.
        let expected = PictureOrder::default().rewrite(STREAM).unwrap().unwrap();
        let mut whole_planned = PictureOrder::default();
        assert_eq!(whole_planned.plan_rewrite(STREAM), Ok(true));
        let mut whole_out = vec![0xEE; 11];
        whole_planned
            .apply_planned_into(STREAM, &mut whole_out)
            .unwrap();
        assert_eq!(whole_out, expected);

        // 2. Frame-by-frame / NAL-by-NAL comparison against `rewrite_into`, reusing
        //    a single output buffer across edited units.
        let nals = units(STREAM);
        let mut rewrite_order = PictureOrder::default();
        let mut plan_order = PictureOrder::default();
        let mut planned_buf = Vec::with_capacity(64 * 1024);
        let initial_cap = planned_buf.capacity();
        let mut by_plan = Vec::new();
        let mut cursor = 0usize;
        for &(_start, end) in &nals {
            let unit_slice = &STREAM[cursor..end];
            cursor = end;
            let mut rewritten = vec![0xAB; 5];
            let changed = rewrite_order
                .rewrite_into(unit_slice, &mut rewritten)
                .unwrap();
            let planned_changed = plan_order.plan_rewrite(unit_slice).unwrap();
            assert_eq!(planned_changed, changed);
            if planned_changed {
                plan_order
                    .apply_planned_into(unit_slice, &mut planned_buf)
                    .unwrap();
                assert_eq!(planned_buf, rewritten);
                by_plan.extend_from_slice(&planned_buf);
            } else {
                assert!(rewritten.is_empty());
                by_plan.extend_from_slice(unit_slice);
            }
        }
        assert_eq!(by_plan, expected);
        assert_eq!(
            planned_buf.capacity(),
            initial_cap,
            "pooled output buffer must keep its capacity without reallocating"
        );
    }

    #[test]
    fn plan_rewrite_clears_partial_edits_on_error() {
        let nals = units(STREAM);
        let mut malformed = annex_b_nal(STREAM, nals[1]); // valid 4-bit SPS (queues an edit)
        // Reserved HEVC slice NAL type 22 (`(22 << 1) = 44`), layer 0, tid 1.
        malformed.extend_from_slice(&[0, 0, 0, 1, 22 << 1, 0x01, 0x80]);

        let mut order = PictureOrder::default();
        assert!(order.plan_rewrite(&malformed).is_err());
        let mut out = vec![0xFF; 8];
        order.apply_planned_into(&malformed, &mut out).unwrap();
        assert!(
            out.is_empty(),
            "a failed plan_rewrite must clear earlier edits in the same buffer"
        );
    }
}

#[cfg(test)]
mod scratch_tests;
#[cfg(test)]
mod tests;
