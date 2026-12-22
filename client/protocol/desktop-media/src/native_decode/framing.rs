//! Annex-B NAL unit framing for the native decoders: a zero-allocation scanner over one access
//! unit yielding each NAL payload with its exact byte range in the unit. VideoToolbox
//! also uses this scanner when converting to length-prefixed samples.

use std::borrow::Cow;
use std::fmt::Debug;
use std::io::Cursor;
use std::marker::PhantomData;
use std::ops::Range;
use std::sync::LazyLock;

use cros_codecs::codec::h264::nalu::{Header as CrosNaluHeader, Nalu as CrosNalu};

/// Pre-built SIMD `00 00 01` finder shared across Annex-B scans.
static START_CODE: LazyLock<memchr::memmem::Finder<'static>> =
    LazyLock::new(|| memchr::memmem::Finder::new(&[0, 0, 1]));

/// One NAL unit of an Annex-B access unit, start code stripped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NalUnit<'a> {
    /// The NAL payload (header byte(s) plus RBSP), trailing zero bits trimmed.
    pub payload: &'a [u8],
    /// The payload's byte range in the access unit it was scanned from.
    pub range: Range<usize>,
    /// Length of the start code that introduced this unit (3 or 4).
    pub start_code_len: usize,
}

/// Zero-allocation Annex-B scanner: iterate an access unit's NAL units in order.
#[derive(Clone, Debug)]
pub struct AnnexB<'a> {
    data: &'a [u8],
    /// Where the next start-code search begins.
    scan: usize,
    /// (payload start, start-code length) of the unit currently open, if any.
    open: Option<(usize, usize)>,
    finished: bool,
}

impl<'a> AnnexB<'a> {
    /// A scanner over `data`; units before the first start code are ignored.
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            scan: 0,
            open: None,
            finished: false,
        }
    }
}

impl<'a> Iterator for AnnexB<'a> {
    type Item = NalUnit<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.finished {
                return None;
            }
            match find_start_code(self.data, self.scan) {
                Some((at, len)) => {
                    self.scan = at + len;
                    let previous = self.open.take();
                    self.open = Some((at + len, len));
                    if let Some((start, start_code_len)) = previous
                        && let Some(unit) = self.unit(start, at, start_code_len)
                    {
                        return Some(unit);
                    }
                    // Empty unit between two start codes: keep scanning.
                }
                None => {
                    self.finished = true;
                    let (start, start_code_len) = self.open.take()?;
                    return self.unit(start, self.data.len(), start_code_len);
                }
            }
        }
    }
}

impl<'a> AnnexB<'a> {
    /// The unit covering `start..end`, with Annex-B trailing zero bytes trimmed, or `None`
    /// when nothing but padding zeroes remains.
    fn unit(&self, start: usize, end: usize, start_code_len: usize) -> Option<NalUnit<'a>> {
        let mut end = end;
        while end > start && self.data[end - 1] == 0 {
            end -= 1;
        }
        if start >= end {
            return None;
        }
        Some(NalUnit {
            payload: &self.data[start..end],
            range: start..end,
            start_code_len,
        })
    }
}

/// Byte offset of the first `00 00 01` sequence at or after `from` in `data`.
#[inline]
pub(super) fn find_start_code_raw(data: &[u8], from: usize) -> Option<usize> {
    START_CODE.find(&data[from..]).map(|rel| from + rel)
}

/// The first start code at or after `from`: its position and length (3 for `00 00 01`, 4 for
/// `00 00 00 01`).
fn find_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    // Both prefixes end in 00 00 01. Search for that suffix in bulk, then
    // include the optional zero only when it belongs to this search window.
    let at = find_start_code_raw(data, from)?;
    if at > from && data[at - 1] == 0 {
        Some((at - 1, 4))
    } else {
        Some((at, 3))
    }
}

/// Single-pass SIMD Annex-B iterator producing `cros-codecs` `Nalu` values identical to
/// `while let Ok(nalu) = Nalu::next(&mut cursor)`, without `Nalu::next`'s scalar `windows(3)`
/// search or double-scanning of every payload.
pub(super) struct CrosAnnexB<'a, U> {
    data: &'a [u8],
    next_sc: Option<usize>,
    _marker: PhantomData<U>,
}

impl<'a, U> CrosAnnexB<'a, U> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            next_sc: find_start_code_raw(data, 0),
            _marker: PhantomData,
        }
    }
}

impl<'a, U: Debug + CrosNaluHeader> Iterator for CrosAnnexB<'a, U> {
    type Item = CrosNalu<'a, U>;

    fn next(&mut self) -> Option<Self::Item> {
        let sc_at = self.next_sc?;
        let start_code_offset = if sc_at > 0 && self.data[sc_at - 1] == 0 {
            sc_at - 1
        } else {
            sc_at
        };
        let nalu_offset = sc_at + 3;
        let mut cursor = Cursor::new(&self.data[nalu_offset..]);
        let Ok(hdr) = U::parse(&mut cursor) else {
            self.next_sc = None;
            return None;
        };
        let next_sc = find_start_code_raw(self.data, nalu_offset);
        self.next_sc = next_sc;
        let mut end = next_sc.unwrap_or(self.data.len());
        while end > nalu_offset && self.data[end - 1] == 0 {
            end -= 1;
        }
        let nal_size = if hdr.is_end() {
            hdr.len()
        } else {
            end - nalu_offset
        };
        Some(CrosNalu {
            header: hdr,
            data: Cow::Borrowed(&self.data[start_code_offset..nalu_offset + nal_size]),
            size: nal_size,
            offset: nalu_offset - start_code_offset,
        })
    }
}

/// All NAL units of an access unit, in order.
pub fn nal_units(au: &[u8]) -> AnnexB<'_> {
    AnnexB::new(au)
}

/// The H.264 NAL unit type (low 5 bits of the first payload byte).
pub fn h264_nal_type(payload: &[u8]) -> Option<u8> {
    payload.first().map(|b| b & 0x1F)
}

/// The HEVC NAL unit type (bits 1..7 of the first payload byte; needs the 2-byte header).
pub fn hevc_nal_type(payload: &[u8]) -> Option<u8> {
    payload.first().map(|b| (b >> 1) & 0x3F)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(au: &[u8]) -> Vec<(usize, usize, usize)> {
        nal_units(au)
            .map(|u| (u.range.start, u.range.end, u.start_code_len))
            .collect()
    }

    #[test]
    fn both_start_code_lengths_split_units() {
        // 4-byte then 3-byte start codes, with a trailing-zero pad before the second unit.
        let au = [0, 0, 0, 1, 0x67, 0xAA, 0, 0, 1, 0x68, 0xBB, 0xCC];
        let units: Vec<&[u8]> = nal_units(&au).map(|u| u.payload).collect();
        assert_eq!(units, [&[0x67, 0xAA][..], &[0x68, 0xBB, 0xCC][..]]);
        assert_eq!(ranges(&au), [(4, 6, 4), (9, 12, 3)]);
    }

    #[test]
    fn start_codes_across_search_boundaries_keep_their_lengths_and_payloads() {
        for pad in 0..=128 {
            let mut au = vec![0x55; pad];
            au.extend_from_slice(&[0, 0, 1, 0x41, 0, 0, 3, 1, 0, 0, 0, 0, 0, 1, 0x65, 0]);
            assert_eq!(
                ranges(&au),
                [(pad + 3, pad + 8, 3), (pad + 14, pad + 15, 4)]
            );
        }
    }

    #[test]
    fn ranges_stay_inside_the_access_unit() {
        let au = [0, 0, 1, 0x65, 0x11, 0x22, 0, 0, 0, 1, 0x41, 0x33];
        for unit in nal_units(&au) {
            assert_eq!(&au[unit.range.clone()], unit.payload);
        }
    }

    #[test]
    fn empty_and_start_code_free_inputs_yield_nothing() {
        assert_eq!(nal_units(&[]).count(), 0);
        assert_eq!(nal_units(&[1, 2, 3, 4]).count(), 0);
        assert_eq!(
            nal_units(&[0, 0, 1]).count(),
            0,
            "a bare start code opens no unit"
        );
        assert_eq!(
            nal_units(&[0, 0, 1, 0, 0, 1, 0x41]).count(),
            1,
            "empty units are skipped"
        );
        // A payload of pure zeroes trims away entirely.
        assert_eq!(nal_units(&[0, 0, 1, 0, 0, 0]).count(), 0);
    }

    #[test]
    fn nal_type_helpers_read_the_header_bits() {
        assert_eq!(h264_nal_type(&[0x67]), Some(7));
        assert_eq!(h264_nal_type(&[0x41]), Some(1));
        assert_eq!(h264_nal_type(&[]), None);
        assert_eq!(hevc_nal_type(&[39 << 1, 1]), Some(39));
        assert_eq!(hevc_nal_type(&[]), None);
    }
}
