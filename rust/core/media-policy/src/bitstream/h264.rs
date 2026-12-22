//! Renumbers H.264 frame_num past the frames a client never decoded.
//!
//! A Moonlight client decodes nothing from its first lost frame until the
//! frame that repairs it from a long-term reference: it drops them. The
//! repair's frame_num then jumps, and FFmpeg's d3d11va and dxva2 decoding,
//! which fill such a gap with copies of the last frame, showed the long-term
//! reference itself instead of every picture from the repair on
//! (rust/PERFORMANCE.md, October 28). The host knows how many frames the
//! client skipped since the last IDR, so it writes each later frame_num as if
//! they had never existed. References name long-term pictures by index and
//! short-term ones by difference, so the pictures stay as they were.
use super::rbsp::{Reader, Result, Scratch, Unsupported, splice_into};
#[cfg(test)]
use super::rbsp::{escape, unescape, units};

/// RBSP bytes unescaped before looking further: frame_num comes within the
/// first few.
const PREFIX: usize = 64;

#[derive(Default)]
pub struct FrameNumbers {
    /// log2_max_frame_num and separate_colour_plane_flag by SPS id.
    sps: Vec<Option<(u32, bool)>>,
    pps: Vec<Option<usize>>,
    /// Reusable scratch buffers so steady-state slice rewriting allocates nothing.
    rbsp: Scratch,
}

impl FrameNumbers {
    /// The buffer with frame_num lowered by `skipped`, the frames since the
    /// last IDR that the client's decoder never saw; `None` when nothing in
    /// it changes. An error leaves the stream unrenumberable.
    pub fn rewrite(&mut self, bytes: &[u8], skipped: u64) -> Result<Option<Vec<u8>>> {
        let mut output = Vec::new();
        Ok(self
            .rewrite_into(bytes, skipped, &mut output)?
            .then_some(output))
    }

    /// Parses `bytes` and records the edits needed to lower its frame numbers,
    /// without assembling an output buffer. Returns `false` when nothing in
    /// the frame changes (so no output buffer needs to be acquired); when
    /// `true`, [`apply_planned_into`](Self::apply_planned_into) writes the
    /// rewritten frame. Parameter sets are always parsed and remembered.
    pub fn plan_rewrite(&mut self, bytes: &[u8], skipped: u64) -> Result<bool> {
        self.rbsp.begin(bytes);
        for index in 0..self.rbsp.nals.len() {
            let (start, end) = self.rbsp.nals[index];
            if let Some((head, rest)) = self.unit_into(&bytes[start..end], skipped)? {
                self.rbsp.push_edit(start, end, head, rest);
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
    pub fn rewrite_into(
        &mut self,
        bytes: &[u8],
        skipped: u64,
        output: &mut Vec<u8>,
    ) -> Result<bool> {
        output.clear();
        if !self.plan_rewrite(bytes, skipped)? {
            return Ok(false);
        }
        self.apply_planned_into(bytes, output)?;
        Ok(true)
    }

    fn unit_into(
        &mut self,
        nal: &[u8],
        skipped: u64,
    ) -> Result<Option<(std::ops::Range<usize>, usize)>> {
        if nal.len() < 2 {
            return Ok(None);
        }
        match nal[0] & 31 {
            7 => {
                self.rbsp.unescape(&nal[1..], usize::MAX);
                let (id, sps) = sequence_parameter_set(&self.rbsp.rbsp)?;
                self.sps.resize(self.sps.len().max(id + 1), None);
                self.sps[id] = Some(sps);
                Ok(None)
            }
            8 => {
                self.rbsp.unescape(&nal[1..], PREFIX);
                let (id, sps) = {
                    let mut reader = Reader::new(&self.rbsp.rbsp);
                    let id = reader.ue_max(255, "PPS id")? as usize;
                    let sps = reader.ue_max(31, "SPS id")? as usize;
                    (id, sps)
                };
                self.pps.resize(self.pps.len().max(id + 1), None);
                self.pps[id] = Some(sps);
                Ok(None)
            }
            kind @ (1 | 5) => {
                if nal[0] & 0x60 == 0 {
                    return Err(Unsupported("non-reference H.264 frame"));
                }
                if kind == 5 {
                    return Ok(None);
                }
                self.slice_into(nal, skipped)
            }
            2..=4 | 14 | 20 => Err(Unsupported("H.264 data partitions or layers")),
            _ => Ok(None),
        }
    }

    fn slice_into(
        &mut self,
        nal: &[u8],
        skipped: u64,
    ) -> Result<Option<(std::ops::Range<usize>, usize)>> {
        self.rbsp.unescape(&nal[1..], PREFIX);
        let (bits, at, number) = {
            let mut reader = Reader::new(&self.rbsp.rbsp);
            reader.ue()?;
            reader.ue()?;
            let pps = reader.ue_max(255, "PPS id")? as usize;
            let &(bits, separate_colour_plane) = self
                .pps
                .get(pps)
                .copied()
                .flatten()
                .and_then(|sps| self.sps.get(sps))
                .and_then(Option::as_ref)
                .ok_or(Unsupported("slice before its parameter sets"))?;
            let period = 1u64 << bits;
            if skipped.is_multiple_of(period) {
                return Ok(None);
            }
            if separate_colour_plane {
                reader.skip(2)?;
            }
            let at = reader.at;
            let number = u64::from(reader.bits(bits)?);
            (bits, at, number)
        };
        let period = 1u64 << bits;
        let renumbered = (number + period - skipped % period) % period;
        let edit_from = at / 8;
        let edit_to = (at + bits as usize).saturating_sub(1) / 8;
        let edit_len = (edit_to - edit_from + 1).min(8);
        let mut orig_slice = [0u8; 8];
        orig_slice[..edit_len].copy_from_slice(&self.rbsp.rbsp[edit_from..edit_from + edit_len]);
        for bit in 0..bits as usize {
            let (byte, mask) = ((at + bit) / 8, 0x80u8 >> ((at + bit) % 8));
            if (renumbered >> (bits as usize - 1 - bit)) & 1 == 1 {
                self.rbsp.rbsp[byte] |= mask;
            } else {
                self.rbsp.rbsp[byte] &= !mask;
            }
        }
        // Re-escape up to a byte that is non-zero before and after the edit,
        // so no escape in the bytes kept spans the seam.
        let orig_at = |idx: usize, fallback: &[u8]| -> u8 {
            if idx >= edit_from && idx < edit_from + edit_len {
                orig_slice[idx - edit_from]
            } else {
                fallback[idx]
            }
        };
        let seam = |rbsp: &[u8]| -> Option<usize> {
            ((at + bits as usize).div_ceil(8)..=rbsp.len())
                .find(|&end| end > 0 && rbsp[end - 1] != 0 && orig_at(end - 1, rbsp) != 0)
        };
        let end = match seam(&self.rbsp.rbsp) {
            Some(end) => end,
            None => {
                let prefix_len = self.rbsp.rbsp.len();
                debug_assert!(prefix_len <= PREFIX);
                let mut edited_prefix = [0u8; PREFIX];
                edited_prefix[..prefix_len].copy_from_slice(&self.rbsp.rbsp);
                self.rbsp.unescape(&nal[1..], usize::MAX);
                self.rbsp.rbsp[..prefix_len].copy_from_slice(&edited_prefix[..prefix_len]);
                seam(&self.rbsp.rbsp).ok_or(Unsupported("H.264 slice of zero bytes"))?
            }
        };
        let (head, rest) = splice_into(
            nal,
            1,
            &self.rbsp.rbsp[..end],
            &self.rbsp.from,
            end,
            &mut self.rbsp.heads,
        );
        Ok(Some((head, rest)))
    }
}

pub(super) struct SpsHeader {
    pub id: usize,
    pub profile: u32,
    pub log2_max_frame_num: u32,
    pub separate_colour_plane: bool,
    pub gaps_bit: usize,
    pub frame_mbs_only: Result<bool>,
}

/// Shared H.264 SPS RBSP parser returning syntax fields needed by both
/// `FrameNumbers` and `h264_reference_recovery`.
pub(super) fn parse_sps(rbsp: &[u8], stop_on_poc0: bool) -> Result<SpsHeader> {
    let mut reader = Reader::new(rbsp);
    let profile = reader.bits(8)?;
    reader.skip(16)?;
    let id = reader.ue_max(31, "SPS id")? as usize;
    let mut separate_colour_plane = false;
    if [
        100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135, 144,
    ]
    .contains(&profile)
    {
        let chroma = reader.ue_max(3, "chroma format")?;
        if chroma == 3 {
            separate_colour_plane = reader.flag()?;
        }
        reader.ue()?;
        reader.ue()?;
        reader.skip(1)?;
        if reader.flag()? {
            for index in 0..if chroma == 3 { 12 } else { 8 } {
                if !reader.flag()? {
                    continue;
                }
                let (mut last, mut next) = (8i32, 8i32);
                for _ in 0..if index < 6 { 16 } else { 64 } {
                    if next != 0 {
                        next = (last + reader.se()?).rem_euclid(256);
                    }
                    if next != 0 {
                        last = next;
                    }
                }
            }
        }
    }
    let log2_max_frame_num = reader.ue_max(12, "frame_num length")? + 4;
    let poc_type = reader.ue()?;
    match poc_type {
        // POC type 0 counts its own low bits, which a gap would also break.
        0 if stop_on_poc0 => return Err(Unsupported("H.264 POC type 0")),
        0 => {
            reader.ue()?;
        }
        1 => {
            reader.skip(1)?;
            reader.se()?;
            reader.se()?;
            for _ in 0..reader.ue_max(255, "POC cycle")? {
                reader.se()?;
            }
        }
        2 => {}
        _ => return Err(Unsupported("H.264 POC type")),
    }
    reader.ue()?;
    let gaps_bit = reader.at;
    reader.skip(1)?;
    let frame_mbs_only = (|| {
        reader.ue()?;
        reader.ue()?;
        reader.flag()
    })();
    Ok(SpsHeader {
        id,
        profile,
        log2_max_frame_num,
        separate_colour_plane,
        gaps_bit,
        frame_mbs_only,
    })
}

/// The SPS id, log2_max_frame_num and separate_colour_plane_flag.
fn sequence_parameter_set(rbsp: &[u8]) -> Result<(usize, (u32, bool))> {
    let sps = parse_sps(rbsp, true)?;
    if !sps.frame_mbs_only? {
        return Err(Unsupported("H.264 field coding"));
    }
    Ok((sps.id, (sps.log2_max_frame_num, sps.separate_colour_plane)))
}

#[cfg(test)]
mod scratch_tests;
#[cfg(test)]
mod tests;
