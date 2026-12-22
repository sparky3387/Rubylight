//! Shared Annex B, RBSP, bit-reader, and codec header parsing helpers for stream fixture tests.

pub(super) fn rbsp(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0u8;
    for &b in nal {
        if zeros == 2 && b == 3 {
            zeros = 0;
            continue;
        }
        out.push(b);
        zeros = if b == 0 { zeros.saturating_add(1) } else { 0 };
    }
    out
}

pub(super) fn annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if i + 4 <= data.len() && data[i..i + 4] == [0, 0, 0, 1] {
            starts.push((i, i + 4));
            i += 4;
        } else if data[i..i + 3] == [0, 0, 1] {
            starts.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(idx, &(_, payload))| {
            let end = starts.get(idx + 1).map_or(data.len(), |&(next, _)| next);
            &data[payload..end]
        })
        .collect()
}

pub(super) struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> Bits<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    pub(super) fn u(&mut self, n: usize) -> u32 {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | u32::from((self.data[self.bit / 8] >> (7 - (self.bit % 8))) & 1);
            self.bit += 1;
        }
        v
    }

    pub(super) fn ue(&mut self) -> u32 {
        let mut z = 0usize;
        while self.u(1) == 0 {
            z += 1;
        }
        if z == 0 {
            0
        } else {
            ((1u32 << z) - 1) + self.u(z)
        }
    }

    pub(super) fn se(&mut self) -> i32 {
        let k = self.ue();
        if k & 1 == 1 {
            k.div_ceil(2) as i32
        } else {
            -((k / 2) as i32)
        }
    }
}

pub(super) struct HevcSpsHeader {
    pub(super) profile_idc: u32,
    pub(super) level_idc: u32,
    pub(super) max_12bit: u32,
    pub(super) max_10bit: u32,
    pub(super) max_8bit: u32,
    pub(super) max_422: u32,
    pub(super) max_420: u32,
    pub(super) max_mono: u32,
    pub(super) intra: u32,
}

pub(super) fn hevc_sps_header(name: &str, bytes: &[u8]) -> HevcSpsHeader {
    let nals = annex_b_nals(bytes);
    let sps = nals
        .iter()
        .find(|n| (n[0] >> 1) & 0x3f == 33)
        .unwrap_or_else(|| panic!("{name}: no SPS"));
    let sps_rbsp = rbsp(&sps[2..]);
    let mut b = Bits::new(&sps_rbsp);
    let _vps_id = b.u(4);
    let _max_sub_layers_minus1 = b.u(3);
    let _temporal_nesting = b.u(1);
    let _profile_space = b.u(2);
    let _tier_flag = b.u(1);
    let profile_idc = b.u(5);
    let _compat = b.u(32);
    let _flags4 = b.u(4);
    let max_12bit = b.u(1);
    let max_10bit = b.u(1);
    let max_8bit = b.u(1);
    let max_422 = b.u(1);
    let max_420 = b.u(1);
    let max_mono = b.u(1);
    let intra = b.u(1);
    let _rest_constraints_hi = b.u(20);
    let _rest_constraints_lo = b.u(17);
    let level_idc = b.u(8);
    HevcSpsHeader {
        profile_idc,
        level_idc,
        max_12bit,
        max_10bit,
        max_8bit,
        max_422,
        max_420,
        max_mono,
        intra,
    }
}

pub(super) fn hevc_pps_transquant_bypass(name: &str, bytes: &[u8]) -> u32 {
    let nals = annex_b_nals(bytes);
    let pps = nals
        .iter()
        .find(|n| (n[0] >> 1) & 0x3f == 34)
        .unwrap_or_else(|| panic!("{name}: no PPS"));
    let pps_rbsp = rbsp(&pps[2..]);
    let mut b = Bits::new(&pps_rbsp);
    let _pps_id = b.ue();
    let _sps_id = b.ue();
    let _dep_slice = b.u(1);
    let _output_flag = b.u(1);
    let _extra_bits = b.u(3);
    let _sign_hide = b.u(1);
    let _cabac_init = b.u(1);
    let _ref_l0 = b.ue();
    let _ref_l1 = b.ue();
    let _init_qp = b.se();
    let _constrained_intra = b.u(1);
    let _transform_skip = b.u(1);
    if b.u(1) == 1 {
        let _diff_depth = b.ue();
    }
    let _cb_qp = b.se();
    let _cr_qp = b.se();
    let _slice_qp = b.u(1);
    let _wpred = b.u(1);
    let _wbipred = b.u(1);
    b.u(1)
}

pub(super) fn av1_seq_profile(bytes: &[u8]) -> Option<u8> {
    let mut pos = 0usize;
    while pos < bytes.len() {
        let header = bytes[pos];
        pos += 1;
        let obu_type = (header >> 3) & 0x0f;
        let has_ext = (header >> 2) & 1 != 0;
        let has_size = (header >> 1) & 1 != 0;
        if has_ext {
            pos += 1;
        }
        let size = if has_size {
            let mut val = 0usize;
            for shift in (0..56).step_by(7) {
                let byte = bytes[pos];
                pos += 1;
                val |= usize::from(byte & 0x7f) << shift;
                if byte & 0x80 == 0 {
                    break;
                }
            }
            val
        } else {
            bytes.len() - pos
        };
        if obu_type == 1 {
            return Some((bytes[pos] >> 5) & 0x07);
        }
        pos += size;
    }
    None
}
