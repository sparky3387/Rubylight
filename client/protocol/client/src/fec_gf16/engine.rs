//! Fast GF(2^16) Leopard-RS decoder and [`Engine`] implementation for [`super::Gf16Decoder`].
//!
//! Eliminates the dominant bottlenecks of `reed_solomon_simd::ReedSolomonDecoder`:
//! 1. **Folded truncated `eval_poly`**: uses Kronecker factorization of the 65,536-point
//!    Walsh-Hadamard transform to evaluate the erasure locator in `O(M log M)` instead of
//!    `O(65536 log 65536)` whenever `truncated_size <= 32768` (`M = truncated_size.next_power_of_two()`),
//!    using a single 128 KiB folded `log_walsh` table (portable across all architectures, with
//!    AVX2 vectorization on x86_64).
//! 2. **Strip-tiled GFNI HighRate pipeline (x86_64)**: processes 256-byte (AVX-512F+GFNI) or
//!    64-byte (AVX2+GFNI) chunk strips end-to-end (`load+mul -> IFFT -> SIMD formal derivative ->
//!    FFT -> reveal+store`) inside an L2-resident tile buffer (`<= 256 KiB` for 1 MiB frames),
//!    precomputing shard GFNI matrices once per block, pruning empty IFFT subtrees and clean FFT
//!    subtrees via prefix sums, synthesizing butterfly twiddles on the fly from a 2 KiB L1-resident
//!    nibble basis (replacing the 8 MiB `Mul128` table), and fusing both layers of every radix-4
//!    butterfly in registers.

use std::sync::OnceLock;

use reed_solomon_simd::engine::{
    DefaultEngine, Engine, GF_ORDER, GfElement, ShardsRefMut, tables, utils,
};
use reed_solomon_simd::rate::{DefaultRateDecoder, RateDecoder};

use crate::fec::FecError;

#[inline(always)]
fn add_mod(x: GfElement, y: GfElement) -> GfElement {
    let sum = u32::from(x) + u32::from(y);
    (sum + (sum >> 16)) as GfElement
}

#[inline(always)]
fn sub_mod(x: GfElement, y: GfElement) -> GfElement {
    let dif = u32::from(x).wrapping_sub(u32::from(y));
    dif.wrapping_add(dif >> 16) as GfElement
}

/// Folded `log_walsh` sums for every power-of-two `M` in `2..=32768`.
/// Level `M` is stored at `table[M .. 2 * M]`, where
/// `table[M + j] = sum_{b=0}^{65536/M - 1} log_walsh[b * M + j] (mod 65535)`.
fn folded_log_walsh() -> &'static [GfElement; GF_ORDER] {
    static FOLDED: OnceLock<Box<[GfElement; GF_ORDER]>> = OnceLock::new();
    FOLDED.get_or_init(|| {
        let log_walsh = tables::get_log_walsh();
        let mut table = vec![0u16; GF_ORDER].into_boxed_slice();
        let half = GF_ORDER / 2;
        for j in 0..half {
            table[half + j] = add_mod(log_walsh[j], log_walsh[j + half]);
        }
        let mut m = half / 2;
        while m >= 2 {
            let parent = m * 2;
            for j in 0..m {
                table[m + j] = add_mod(table[parent + j], table[parent + m + j]);
            }
            m >>= 1;
        }
        table.try_into().expect("GF_ORDER elements")
    })
}

/// Scalar in-place `M`-point FWHT mod 65535 (`M` is a power of two >= 2).
fn fwht_small_scalar(data: &mut [GfElement]) {
    let len = data.len();
    debug_assert!(len.is_power_of_two() && len >= 2);
    let mut dist = 1usize;
    let mut dist4 = 4usize;
    while dist4 <= len {
        for r in (0..len).step_by(dist4) {
            for off in r..r + dist {
                let a0 = data[off];
                let a1 = data[off + dist];
                let a2 = data[off + dist * 2];
                let a3 = data[off + dist * 3];
                let s0 = add_mod(a0, a1);
                let d0 = sub_mod(a0, a1);
                let s1 = add_mod(a2, a3);
                let d1 = sub_mod(a2, a3);
                data[off] = add_mod(s0, s1);
                data[off + dist] = add_mod(d0, d1);
                data[off + dist * 2] = sub_mod(s0, s1);
                data[off + dist * 3] = sub_mod(d0, d1);
            }
        }
        dist = dist4;
        dist4 <<= 2;
    }
    if dist < len {
        for off in 0..dist {
            let a = data[off];
            let b = data[off + dist];
            data[off] = add_mod(a, b);
            data[off + dist] = sub_mod(a, b);
        }
    }
}

fn fwht_small(data: &mut [GfElement]) {
    #[cfg(target_arch = "x86_64")]
    if data.len() >= 64 && is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 support verified above.
        unsafe {
            x86::fwht_avx2(data);
        }
        return;
    }
    fwht_small_scalar(data);
}

/// Evaluates the folded erasure polynomial on `erasures[..m]` where `m` is a power of two in
/// `2..=32768` and all entries beyond `m` are implicitly zero.
fn eval_poly_folded(erasures: &mut [GfElement]) {
    let m = erasures.len();
    debug_assert!(m.is_power_of_two() && (2..GF_ORDER).contains(&m));
    let folded = &folded_log_walsh()[m..m * 2];
    fwht_small(erasures);
    for (e, &factor) in erasures.iter_mut().zip(folded.iter()) {
        let product = u32::from(*e) * u32::from(factor);
        *e = add_mod(product as GfElement, (product >> 16) as GfElement);
    }
    fwht_small(erasures);
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use std::arch::x86_64::*;
    use std::sync::OnceLock;

    use reed_solomon_simd::engine::{
        GF_MODULUS, GF_ORDER, GfElement, ShardsRefMut,
        tables::{self, Exp, Skew},
    };

    use super::{add_mod, eval_poly_folded, sub_mod};

    #[repr(C, align(32))]
    #[derive(Clone, Copy)]
    struct AlignedMat([u64; 4]);

    pub(super) struct GfniTables {
        /// `basis[nibble_pos][nibble_val]` holds `[A_ll, A_lh, A_hl, A_hh]` for multiplying by
        /// Cantor-basis element `(nibble_val << (4 * nibble_pos))`. Total size: 2 KiB (L1-resident).
        basis: [[AlignedMat; 16]; 4],
    }

    pub(super) fn gfni_tables() -> &'static GfniTables {
        static TABLES: OnceLock<GfniTables> = OnceLock::new();
        TABLES.get_or_init(|| {
            let exp_log = tables::get_exp_log();
            let exp = &exp_log.exp;
            let log = &exp_log.log;
            let mut basis = [[AlignedMat([0; 4]); 16]; 4];
            for (pos, nib_table) in basis.iter_mut().enumerate() {
                for (val, entry) in nib_table.iter_mut().enumerate().skip(1) {
                    let elem = (val << (pos * 4)) as GfElement;
                    let log_c = log[usize::from(elem)];
                    let mut a_ll = 0u64;
                    let mut a_lh = 0u64;
                    let mut a_hl = 0u64;
                    let mut a_hh = 0u64;
                    for in_bit in 0..8usize {
                        let col_lo = tables::mul(1u16 << in_bit, log_c, exp, log);
                        let col_hi = tables::mul(1u16 << (in_bit + 8), log_c, exp, log);
                        for out_bit in 0..8usize {
                            let bit_pos = 8 * (7 - out_bit) + in_bit;
                            if ((col_lo >> out_bit) & 1) != 0 {
                                a_ll |= 1u64 << bit_pos;
                            }
                            if ((col_lo >> (out_bit + 8)) & 1) != 0 {
                                a_hl |= 1u64 << bit_pos;
                            }
                            if ((col_hi >> out_bit) & 1) != 0 {
                                a_lh |= 1u64 << bit_pos;
                            }
                            if ((col_hi >> (out_bit + 8)) & 1) != 0 {
                                a_hh |= 1u64 << bit_pos;
                            }
                        }
                    }
                    *entry = AlignedMat([a_ll, a_lh, a_hl, a_hh]);
                }
            }
            GfniTables { basis }
        })
    }

    // -----------------------------------------------------------------------
    // 256-bit AVX2 + GFNI primitives (used for both strip-tiled AVX2 and Engine)
    // -----------------------------------------------------------------------

    #[derive(Clone, Copy)]
    struct GfniMat256 {
        ll: __m256i,
        lh: __m256i,
        hl: __m256i,
        hh: __m256i,
    }

    #[repr(C, align(32))]
    #[derive(Clone, Copy)]
    pub(super) struct Tile256 {
        lo: [u8; 32],
        hi: [u8; 32],
    }

    impl Tile256 {
        const ZERO: Self = Self {
            lo: [0; 32],
            hi: [0; 32],
        };
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn synth_mat_256(tables: &GfniTables, exp: &Exp, log_m: GfElement) -> GfniMat256 {
        let m = usize::from(exp[usize::from(log_m)]);
        // SAFETY: `AlignedMat` is 32-byte aligned.
        let (m0, m1, m2, m3) = unsafe {
            (
                _mm256_load_si256(tables.basis[0][m & 0xF].0.as_ptr().cast()),
                _mm256_load_si256(tables.basis[1][(m >> 4) & 0xF].0.as_ptr().cast()),
                _mm256_load_si256(tables.basis[2][(m >> 8) & 0xF].0.as_ptr().cast()),
                _mm256_load_si256(tables.basis[3][(m >> 12) & 0xF].0.as_ptr().cast()),
            )
        };
        let mats = _mm256_xor_si256(_mm256_xor_si256(m0, m1), _mm256_xor_si256(m2, m3));
        GfniMat256 {
            ll: _mm256_permute4x64_epi64::<0x00>(mats),
            lh: _mm256_permute4x64_epi64::<0x55>(mats),
            hl: _mm256_permute4x64_epi64::<0xAA>(mats),
            hh: _mm256_permute4x64_epi64::<0xFF>(mats),
        }
    }

    #[inline]
    #[target_feature(enable = "avx2,gfni")]
    unsafe fn mul_256(v_lo: __m256i, v_hi: __m256i, mat: GfniMat256) -> (__m256i, __m256i) {
        let p_lo = _mm256_xor_si256(
            _mm256_gf2p8affine_epi64_epi8::<0>(v_lo, mat.ll),
            _mm256_gf2p8affine_epi64_epi8::<0>(v_hi, mat.lh),
        );
        let p_hi = _mm256_xor_si256(
            _mm256_gf2p8affine_epi64_epi8::<0>(v_lo, mat.hl),
            _mm256_gf2p8affine_epi64_epi8::<0>(v_hi, mat.hh),
        );
        (p_lo, p_hi)
    }

    #[inline]
    #[target_feature(enable = "avx2,gfni")]
    unsafe fn muladd_256(
        x_lo: __m256i,
        x_hi: __m256i,
        y_lo: __m256i,
        y_hi: __m256i,
        mat: GfniMat256,
    ) -> (__m256i, __m256i) {
        let (p_lo, p_hi) = unsafe { mul_256(y_lo, y_hi, mat) };
        (_mm256_xor_si256(x_lo, p_lo), _mm256_xor_si256(x_hi, p_hi))
    }

    #[inline]
    #[target_feature(enable = "avx512f,avx512vl,gfni")]
    unsafe fn muladd_256_vl(
        x_lo: __m256i,
        x_hi: __m256i,
        y_lo: __m256i,
        y_hi: __m256i,
        mat: GfniMat256,
    ) -> (__m256i, __m256i) {
        let a_lo = _mm256_gf2p8affine_epi64_epi8::<0>(y_lo, mat.ll);
        let b_lo = _mm256_gf2p8affine_epi64_epi8::<0>(y_hi, mat.lh);
        let a_hi = _mm256_gf2p8affine_epi64_epi8::<0>(y_lo, mat.hl);
        let b_hi = _mm256_gf2p8affine_epi64_epi8::<0>(y_hi, mat.hh);
        (
            _mm256_ternarylogic_epi64::<0x96>(x_lo, a_lo, b_lo),
            _mm256_ternarylogic_epi64::<0x96>(x_hi, a_hi, b_hi),
        )
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn xor_chunks(dst: &mut [[u8; 64]], src: &[[u8; 64]]) {
        debug_assert_eq!(dst.len(), src.len());
        for (d, s) in dst.iter_mut().zip(src.iter()) {
            let dp = d.as_mut_ptr().cast::<__m256i>();
            let sp = s.as_ptr().cast::<__m256i>();
            unsafe {
                let d0 = _mm256_loadu_si256(dp);
                let d1 = _mm256_loadu_si256(dp.add(1));
                let s0 = _mm256_loadu_si256(sp);
                let s1 = _mm256_loadu_si256(sp.add(1));
                _mm256_storeu_si256(dp, _mm256_xor_si256(d0, s0));
                _mm256_storeu_si256(dp.add(1), _mm256_xor_si256(d1, s1));
            }
        }
    }

    #[target_feature(enable = "avx2,gfni")]
    pub(super) unsafe fn mul_avx2_gfni(
        tables: &GfniTables,
        exp: &Exp,
        x: &mut [[u8; 64]],
        log_m: GfElement,
    ) {
        if log_m == 0 || log_m == GF_MODULUS {
            return;
        }
        unsafe {
            let mat = synth_mat_256(tables, exp, log_m);
            for chunk in x.iter_mut() {
                let ptr = chunk.as_mut_ptr().cast::<__m256i>();
                let v_lo = _mm256_loadu_si256(ptr);
                let v_hi = _mm256_loadu_si256(ptr.add(1));
                let (p_lo, p_hi) = mul_256(v_lo, v_hi, mat);
                _mm256_storeu_si256(ptr, p_lo);
                _mm256_storeu_si256(ptr.add(1), p_hi);
            }
        }
    }

    // -----------------------------------------------------------------------
    // 512-bit AVX-512F + GFNI strip-tiled HighRate decoder (256 B / shard / strip)
    // -----------------------------------------------------------------------

    #[derive(Clone, Copy)]
    struct GfniMat512 {
        ll: __m512i,
        lh: __m512i,
        hl: __m512i,
        hh: __m512i,
    }

    /// 256-byte aligned strip slot: four 64-byte chunks stored as two 512-bit `(lo, hi)` pairs
    /// (`[lo0, hi0]` = chunks 0..2, `[lo1, hi1]` = chunks 2..4), amortizing twiddle synthesis,
    /// recursion, and strided shard passes across four contiguous cache lines.
    #[repr(C, align(64))]
    #[derive(Clone, Copy)]
    pub(super) struct Tile512 {
        lo0: [u8; 64],
        hi0: [u8; 64],
        lo1: [u8; 64],
        hi1: [u8; 64],
    }

    impl Tile512 {
        const ZERO: Self = Self {
            lo0: [0; 64],
            hi0: [0; 64],
            lo1: [0; 64],
            hi1: [0; 64],
        };
    }

    /// Reusable scratch buffers for strip-tiled HighRate decoding (zero steady-state allocs).
    #[derive(Default)]
    pub(super) struct TiledScratch {
        pub(super) tile_512: Vec<Tile512>,
        pub(super) tile_256: Vec<Tile256>,
        pub(super) erasures: Vec<GfElement>,
        pub(super) load_mats: Vec<[u64; 4]>,
        pub(super) reveal_list: Vec<(usize, usize, [u64; 4], bool)>,
        pub(super) missing_prefix: Vec<u32>,
        pub(super) present_prefix: Vec<u32>,
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn synth_mat_raw(tables: &GfniTables, exp: &Exp, log_m: GfElement) -> [u64; 4] {
        let m = usize::from(exp[usize::from(log_m)]);
        // SAFETY: `AlignedMat` is 32-byte aligned.
        let (m0, m1, m2, m3) = unsafe {
            (
                _mm256_load_si256(tables.basis[0][m & 0xF].0.as_ptr().cast()),
                _mm256_load_si256(tables.basis[1][(m >> 4) & 0xF].0.as_ptr().cast()),
                _mm256_load_si256(tables.basis[2][(m >> 8) & 0xF].0.as_ptr().cast()),
                _mm256_load_si256(tables.basis[3][(m >> 12) & 0xF].0.as_ptr().cast()),
            )
        };
        let mats = _mm256_xor_si256(_mm256_xor_si256(m0, m1), _mm256_xor_si256(m2, m3));
        let mut out = [0u64; 4];
        unsafe {
            _mm256_storeu_si256(out.as_mut_ptr().cast(), mats);
        }
        out
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    unsafe fn broadcast_mat_512(m: &[u64; 4]) -> GfniMat512 {
        GfniMat512 {
            ll: _mm512_set1_epi64(m[0] as i64),
            lh: _mm512_set1_epi64(m[1] as i64),
            hl: _mm512_set1_epi64(m[2] as i64),
            hh: _mm512_set1_epi64(m[3] as i64),
        }
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn broadcast_mat_256(m: &[u64; 4]) -> GfniMat256 {
        GfniMat256 {
            ll: _mm256_set1_epi64x(m[0] as i64),
            lh: _mm256_set1_epi64x(m[1] as i64),
            hl: _mm256_set1_epi64x(m[2] as i64),
            hh: _mm256_set1_epi64x(m[3] as i64),
        }
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    unsafe fn synth_mat_512(tables: &GfniTables, exp: &Exp, log_m: GfElement) -> GfniMat512 {
        let m = usize::from(exp[usize::from(log_m)]);
        // SAFETY: `AlignedMat` is 32-byte aligned.
        let (m0, m1, m2, m3) = unsafe {
            (
                _mm256_load_si256(tables.basis[0][m & 0xF].0.as_ptr().cast()),
                _mm256_load_si256(tables.basis[1][(m >> 4) & 0xF].0.as_ptr().cast()),
                _mm256_load_si256(tables.basis[2][(m >> 8) & 0xF].0.as_ptr().cast()),
                _mm256_load_si256(tables.basis[3][(m >> 12) & 0xF].0.as_ptr().cast()),
            )
        };
        let mats = _mm256_xor_si256(_mm256_xor_si256(m0, m1), _mm256_xor_si256(m2, m3));
        let lo128 = _mm256_castsi256_si128(mats);
        let hi128 = _mm256_extracti128_si256::<1>(mats);
        GfniMat512 {
            ll: _mm512_broadcastq_epi64(lo128),
            lh: _mm512_broadcastq_epi64(_mm_unpackhi_epi64(lo128, lo128)),
            hl: _mm512_broadcastq_epi64(hi128),
            hh: _mm512_broadcastq_epi64(_mm_unpackhi_epi64(hi128, hi128)),
        }
    }

    #[inline]
    #[target_feature(enable = "avx512f,gfni")]
    unsafe fn mul_512(v_lo: __m512i, v_hi: __m512i, mat: GfniMat512) -> (__m512i, __m512i) {
        let p_lo = _mm512_xor_si512(
            _mm512_gf2p8affine_epi64_epi8::<0>(v_lo, mat.ll),
            _mm512_gf2p8affine_epi64_epi8::<0>(v_hi, mat.lh),
        );
        let p_hi = _mm512_xor_si512(
            _mm512_gf2p8affine_epi64_epi8::<0>(v_lo, mat.hl),
            _mm512_gf2p8affine_epi64_epi8::<0>(v_hi, mat.hh),
        );
        (p_lo, p_hi)
    }

    #[inline]
    #[target_feature(enable = "avx512f,gfni")]
    unsafe fn muladd_512(
        x_lo: __m512i,
        x_hi: __m512i,
        y_lo: __m512i,
        y_hi: __m512i,
        mat: GfniMat512,
    ) -> (__m512i, __m512i) {
        let a_lo = _mm512_gf2p8affine_epi64_epi8::<0>(y_lo, mat.ll);
        let b_lo = _mm512_gf2p8affine_epi64_epi8::<0>(y_hi, mat.lh);
        let a_hi = _mm512_gf2p8affine_epi64_epi8::<0>(y_lo, mat.hl);
        let b_hi = _mm512_gf2p8affine_epi64_epi8::<0>(y_hi, mat.hh);
        (
            _mm512_ternarylogic_epi64::<0x96>(x_lo, a_lo, b_lo),
            _mm512_ternarylogic_epi64::<0x96>(x_hi, a_hi, b_hi),
        )
    }

    #[inline]
    #[target_feature(enable = "avx512f,gfni")]
    unsafe fn radix4_fft_pair_512(
        p0: *mut __m512i,
        p1: *mut __m512i,
        p2: *mut __m512i,
        p3: *mut __m512i,
        m01: GfniMat512,
        m02: GfniMat512,
        m23: GfniMat512,
    ) {
        unsafe {
            let x0_lo = _mm512_load_si512(p0);
            let x0_hi = _mm512_load_si512(p0.add(1));
            let x1_lo = _mm512_load_si512(p1);
            let x1_hi = _mm512_load_si512(p1.add(1));
            let x2_lo = _mm512_load_si512(p2);
            let x2_hi = _mm512_load_si512(p2.add(1));
            let x3_lo = _mm512_load_si512(p3);
            let x3_hi = _mm512_load_si512(p3.add(1));

            let (x0_lo, x0_hi) = muladd_512(x0_lo, x0_hi, x2_lo, x2_hi, m02);
            let (x1_lo, x1_hi) = muladd_512(x1_lo, x1_hi, x3_lo, x3_hi, m02);
            let x2_lo = _mm512_xor_si512(x2_lo, x0_lo);
            let x2_hi = _mm512_xor_si512(x2_hi, x0_hi);
            let x3_lo = _mm512_xor_si512(x3_lo, x1_lo);
            let x3_hi = _mm512_xor_si512(x3_hi, x1_hi);

            let (x0_lo, x0_hi) = muladd_512(x0_lo, x0_hi, x1_lo, x1_hi, m01);
            let x1_lo = _mm512_xor_si512(x1_lo, x0_lo);
            let x1_hi = _mm512_xor_si512(x1_hi, x0_hi);
            let (x2_lo, x2_hi) = muladd_512(x2_lo, x2_hi, x3_lo, x3_hi, m23);
            let x3_lo = _mm512_xor_si512(x3_lo, x2_lo);
            let x3_hi = _mm512_xor_si512(x3_hi, x2_hi);

            _mm512_store_si512(p0, x0_lo);
            _mm512_store_si512(p0.add(1), x0_hi);
            _mm512_store_si512(p1, x1_lo);
            _mm512_store_si512(p1.add(1), x1_hi);
            _mm512_store_si512(p2, x2_lo);
            _mm512_store_si512(p2.add(1), x2_hi);
            _mm512_store_si512(p3, x3_lo);
            _mm512_store_si512(p3.add(1), x3_hi);
        }
    }

    #[inline]
    #[target_feature(enable = "avx512f,gfni")]
    unsafe fn radix4_fft_pair_512_opt(
        p0: *mut __m512i,
        p1: *mut __m512i,
        p2: *mut __m512i,
        p3: *mut __m512i,
        m01: Option<GfniMat512>,
        m02: Option<GfniMat512>,
        m23: Option<GfniMat512>,
    ) {
        unsafe {
            let mut x0_lo = _mm512_load_si512(p0);
            let mut x0_hi = _mm512_load_si512(p0.add(1));
            let mut x1_lo = _mm512_load_si512(p1);
            let mut x1_hi = _mm512_load_si512(p1.add(1));
            let mut x2_lo = _mm512_load_si512(p2);
            let mut x2_hi = _mm512_load_si512(p2.add(1));
            let mut x3_lo = _mm512_load_si512(p3);
            let mut x3_hi = _mm512_load_si512(p3.add(1));

            if let Some(m) = m02 {
                (x0_lo, x0_hi) = muladd_512(x0_lo, x0_hi, x2_lo, x2_hi, m);
                (x1_lo, x1_hi) = muladd_512(x1_lo, x1_hi, x3_lo, x3_hi, m);
            }
            x2_lo = _mm512_xor_si512(x2_lo, x0_lo);
            x2_hi = _mm512_xor_si512(x2_hi, x0_hi);
            x3_lo = _mm512_xor_si512(x3_lo, x1_lo);
            x3_hi = _mm512_xor_si512(x3_hi, x1_hi);

            if let Some(m) = m01 {
                (x0_lo, x0_hi) = muladd_512(x0_lo, x0_hi, x1_lo, x1_hi, m);
            }
            x1_lo = _mm512_xor_si512(x1_lo, x0_lo);
            x1_hi = _mm512_xor_si512(x1_hi, x0_hi);

            if let Some(m) = m23 {
                (x2_lo, x2_hi) = muladd_512(x2_lo, x2_hi, x3_lo, x3_hi, m);
            }
            x3_lo = _mm512_xor_si512(x3_lo, x2_lo);
            x3_hi = _mm512_xor_si512(x3_hi, x2_hi);

            _mm512_store_si512(p0, x0_lo);
            _mm512_store_si512(p0.add(1), x0_hi);
            _mm512_store_si512(p1, x1_lo);
            _mm512_store_si512(p1.add(1), x1_hi);
            _mm512_store_si512(p2, x2_lo);
            _mm512_store_si512(p2.add(1), x2_hi);
            _mm512_store_si512(p3, x3_lo);
            _mm512_store_si512(p3.add(1), x3_hi);
        }
    }

    #[inline]
    #[target_feature(enable = "avx512f,gfni")]
    unsafe fn radix4_ifft_pair_512(
        p0: *mut __m512i,
        p1: *mut __m512i,
        p2: *mut __m512i,
        p3: *mut __m512i,
        m01: GfniMat512,
        m02: GfniMat512,
        m23: GfniMat512,
    ) {
        unsafe {
            let x0_lo = _mm512_load_si512(p0);
            let x0_hi = _mm512_load_si512(p0.add(1));
            let x1_lo = _mm512_load_si512(p1);
            let x1_hi = _mm512_load_si512(p1.add(1));
            let x2_lo = _mm512_load_si512(p2);
            let x2_hi = _mm512_load_si512(p2.add(1));
            let x3_lo = _mm512_load_si512(p3);
            let x3_hi = _mm512_load_si512(p3.add(1));

            let x1_lo = _mm512_xor_si512(x1_lo, x0_lo);
            let x1_hi = _mm512_xor_si512(x1_hi, x0_hi);
            let (x0_lo, x0_hi) = muladd_512(x0_lo, x0_hi, x1_lo, x1_hi, m01);

            let x3_lo = _mm512_xor_si512(x3_lo, x2_lo);
            let x3_hi = _mm512_xor_si512(x3_hi, x2_hi);
            let (x2_lo, x2_hi) = muladd_512(x2_lo, x2_hi, x3_lo, x3_hi, m23);

            let x2_lo = _mm512_xor_si512(x2_lo, x0_lo);
            let x2_hi = _mm512_xor_si512(x2_hi, x0_hi);
            let x3_lo = _mm512_xor_si512(x3_lo, x1_lo);
            let x3_hi = _mm512_xor_si512(x3_hi, x1_hi);
            let (x0_lo, x0_hi) = muladd_512(x0_lo, x0_hi, x2_lo, x2_hi, m02);
            let (x1_lo, x1_hi) = muladd_512(x1_lo, x1_hi, x3_lo, x3_hi, m02);

            _mm512_store_si512(p0, x0_lo);
            _mm512_store_si512(p0.add(1), x0_hi);
            _mm512_store_si512(p1, x1_lo);
            _mm512_store_si512(p1.add(1), x1_hi);
            _mm512_store_si512(p2, x2_lo);
            _mm512_store_si512(p2.add(1), x2_hi);
            _mm512_store_si512(p3, x3_lo);
            _mm512_store_si512(p3.add(1), x3_hi);
        }
    }

    #[inline]
    #[target_feature(enable = "avx512f,gfni")]
    unsafe fn radix4_ifft_pair_512_opt(
        p0: *mut __m512i,
        p1: *mut __m512i,
        p2: *mut __m512i,
        p3: *mut __m512i,
        m01: Option<GfniMat512>,
        m02: Option<GfniMat512>,
        m23: Option<GfniMat512>,
    ) {
        unsafe {
            let mut x0_lo = _mm512_load_si512(p0);
            let mut x0_hi = _mm512_load_si512(p0.add(1));
            let mut x1_lo = _mm512_load_si512(p1);
            let mut x1_hi = _mm512_load_si512(p1.add(1));
            let mut x2_lo = _mm512_load_si512(p2);
            let mut x2_hi = _mm512_load_si512(p2.add(1));
            let mut x3_lo = _mm512_load_si512(p3);
            let mut x3_hi = _mm512_load_si512(p3.add(1));

            x1_lo = _mm512_xor_si512(x1_lo, x0_lo);
            x1_hi = _mm512_xor_si512(x1_hi, x0_hi);
            if let Some(m) = m01 {
                (x0_lo, x0_hi) = muladd_512(x0_lo, x0_hi, x1_lo, x1_hi, m);
            }

            x3_lo = _mm512_xor_si512(x3_lo, x2_lo);
            x3_hi = _mm512_xor_si512(x3_hi, x2_hi);
            if let Some(m) = m23 {
                (x2_lo, x2_hi) = muladd_512(x2_lo, x2_hi, x3_lo, x3_hi, m);
            }

            x2_lo = _mm512_xor_si512(x2_lo, x0_lo);
            x2_hi = _mm512_xor_si512(x2_hi, x0_hi);
            x3_lo = _mm512_xor_si512(x3_lo, x1_lo);
            x3_hi = _mm512_xor_si512(x3_hi, x1_hi);
            if let Some(m) = m02 {
                (x0_lo, x0_hi) = muladd_512(x0_lo, x0_hi, x2_lo, x2_hi, m);
                (x1_lo, x1_hi) = muladd_512(x1_lo, x1_hi, x3_lo, x3_hi, m);
            }

            _mm512_store_si512(p0, x0_lo);
            _mm512_store_si512(p0.add(1), x0_hi);
            _mm512_store_si512(p1, x1_lo);
            _mm512_store_si512(p1.add(1), x1_hi);
            _mm512_store_si512(p2, x2_lo);
            _mm512_store_si512(p2.add(1), x2_hi);
            _mm512_store_si512(p3, x3_lo);
            _mm512_store_si512(p3.add(1), x3_hi);
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[target_feature(enable = "avx512f,gfni")]
    unsafe fn tile512_fft_rec(
        tables: &GfniTables,
        exp: &Exp,
        skew: &Skew,
        tile: &mut [Tile512],
        missing_prefix: &[u32],
        pos: usize,
        size: usize,
        skew_delta: usize,
    ) {
        if size <= 1 || missing_prefix[pos + size] == missing_prefix[pos] {
            return;
        }
        unsafe {
            let base_ptr = tile.as_mut_ptr();
            if size == 2 {
                let log_m = skew[skew_delta];
                let px = base_ptr.add(pos).cast::<__m512i>();
                let py = base_ptr.add(pos + 1).cast::<__m512i>();
                if log_m == GF_MODULUS {
                    for half in [0usize, 2] {
                        let hx = px.add(half);
                        let hy = py.add(half);
                        _mm512_store_si512(
                            hy,
                            _mm512_xor_si512(_mm512_load_si512(hy), _mm512_load_si512(hx)),
                        );
                        _mm512_store_si512(
                            hy.add(1),
                            _mm512_xor_si512(
                                _mm512_load_si512(hy.add(1)),
                                _mm512_load_si512(hx.add(1)),
                            ),
                        );
                    }
                } else {
                    let mat = synth_mat_512(tables, exp, log_m);
                    for half in [0usize, 2] {
                        let hx = px.add(half);
                        let hy = py.add(half);
                        let x_lo = _mm512_load_si512(hx);
                        let x_hi = _mm512_load_si512(hx.add(1));
                        let y_lo = _mm512_load_si512(hy);
                        let y_hi = _mm512_load_si512(hy.add(1));
                        let (x_lo, x_hi) = muladd_512(x_lo, x_hi, y_lo, y_hi, mat);
                        _mm512_store_si512(hx, x_lo);
                        _mm512_store_si512(hx.add(1), x_hi);
                        _mm512_store_si512(hy, _mm512_xor_si512(y_lo, x_lo));
                        _mm512_store_si512(hy.add(1), _mm512_xor_si512(y_hi, x_hi));
                    }
                }
                return;
            }

            let dist = size >> 2;
            let base = dist + skew_delta - 1;
            let log_m01 = skew[base];
            let log_m02 = skew[base + dist];
            let log_m23 = skew[base + dist * 2];

            if dist == 1 {
                // Leaf radix-4: skip whichever (0,1) or (2,3) output pair has zero missing shards.
                let need_01 = missing_prefix[pos + 2] > missing_prefix[pos];
                let need_23 = missing_prefix[pos + 4] > missing_prefix[pos + 2];
                let m02 = (log_m02 != GF_MODULUS).then(|| synth_mat_512(tables, exp, log_m02));
                let m01 =
                    (need_01 && log_m01 != GF_MODULUS).then(|| synth_mat_512(tables, exp, log_m01));
                let m23 =
                    (need_23 && log_m23 != GF_MODULUS).then(|| synth_mat_512(tables, exp, log_m23));
                let p0_base = base_ptr.add(pos).cast::<__m512i>();
                let p1_base = base_ptr.add(pos + 1).cast::<__m512i>();
                let p2_base = base_ptr.add(pos + 2).cast::<__m512i>();
                let p3_base = base_ptr.add(pos + 3).cast::<__m512i>();
                for half in [0usize, 2] {
                    let p0 = p0_base.add(half);
                    let p1 = p1_base.add(half);
                    let p2 = p2_base.add(half);
                    let p3 = p3_base.add(half);
                    let mut x0_lo = _mm512_load_si512(p0);
                    let mut x0_hi = _mm512_load_si512(p0.add(1));
                    let mut x1_lo = _mm512_load_si512(p1);
                    let mut x1_hi = _mm512_load_si512(p1.add(1));
                    let mut x2_lo = _mm512_load_si512(p2);
                    let mut x2_hi = _mm512_load_si512(p2.add(1));
                    let mut x3_lo = _mm512_load_si512(p3);
                    let mut x3_hi = _mm512_load_si512(p3.add(1));

                    if let Some(m) = m02 {
                        (x0_lo, x0_hi) = muladd_512(x0_lo, x0_hi, x2_lo, x2_hi, m);
                        (x1_lo, x1_hi) = muladd_512(x1_lo, x1_hi, x3_lo, x3_hi, m);
                    }
                    if need_23 {
                        x2_lo = _mm512_xor_si512(x2_lo, x0_lo);
                        x2_hi = _mm512_xor_si512(x2_hi, x0_hi);
                        x3_lo = _mm512_xor_si512(x3_lo, x1_lo);
                        x3_hi = _mm512_xor_si512(x3_hi, x1_hi);
                        if let Some(m) = m23 {
                            (x2_lo, x2_hi) = muladd_512(x2_lo, x2_hi, x3_lo, x3_hi, m);
                        }
                        x3_lo = _mm512_xor_si512(x3_lo, x2_lo);
                        x3_hi = _mm512_xor_si512(x3_hi, x2_hi);
                        _mm512_store_si512(p2, x2_lo);
                        _mm512_store_si512(p2.add(1), x2_hi);
                        _mm512_store_si512(p3, x3_lo);
                        _mm512_store_si512(p3.add(1), x3_hi);
                    }
                    if need_01 {
                        if let Some(m) = m01 {
                            (x0_lo, x0_hi) = muladd_512(x0_lo, x0_hi, x1_lo, x1_hi, m);
                        }
                        x1_lo = _mm512_xor_si512(x1_lo, x0_lo);
                        x1_hi = _mm512_xor_si512(x1_hi, x0_hi);
                        _mm512_store_si512(p0, x0_lo);
                        _mm512_store_si512(p0.add(1), x0_hi);
                        _mm512_store_si512(p1, x1_lo);
                        _mm512_store_si512(p1.add(1), x1_hi);
                    }
                }
                return;
            }

            if log_m01 != GF_MODULUS && log_m02 != GF_MODULUS && log_m23 != GF_MODULUS {
                let m01 = synth_mat_512(tables, exp, log_m01);
                let m02 = synth_mat_512(tables, exp, log_m02);
                let m23 = synth_mat_512(tables, exp, log_m23);
                for i in 0..dist {
                    let p0 = base_ptr.add(pos + i).cast::<__m512i>();
                    let p1 = base_ptr.add(pos + i + dist).cast::<__m512i>();
                    let p2 = base_ptr.add(pos + i + dist * 2).cast::<__m512i>();
                    let p3 = base_ptr.add(pos + i + dist * 3).cast::<__m512i>();
                    radix4_fft_pair_512(p0, p1, p2, p3, m01, m02, m23);
                    radix4_fft_pair_512(p0.add(2), p1.add(2), p2.add(2), p3.add(2), m01, m02, m23);
                }
            } else {
                let m01 = (log_m01 != GF_MODULUS).then(|| synth_mat_512(tables, exp, log_m01));
                let m02 = (log_m02 != GF_MODULUS).then(|| synth_mat_512(tables, exp, log_m02));
                let m23 = (log_m23 != GF_MODULUS).then(|| synth_mat_512(tables, exp, log_m23));
                for i in 0..dist {
                    let p0 = base_ptr.add(pos + i).cast::<__m512i>();
                    let p1 = base_ptr.add(pos + i + dist).cast::<__m512i>();
                    let p2 = base_ptr.add(pos + i + dist * 2).cast::<__m512i>();
                    let p3 = base_ptr.add(pos + i + dist * 3).cast::<__m512i>();
                    radix4_fft_pair_512_opt(p0, p1, p2, p3, m01, m02, m23);
                    radix4_fft_pair_512_opt(
                        p0.add(2),
                        p1.add(2),
                        p2.add(2),
                        p3.add(2),
                        m01,
                        m02,
                        m23,
                    );
                }
            }

            for q in 0..4usize {
                let q_start = q * dist;
                let sub_pos = pos + q_start;
                if missing_prefix[sub_pos + dist] > missing_prefix[sub_pos] {
                    tile512_fft_rec(
                        tables,
                        exp,
                        skew,
                        tile,
                        missing_prefix,
                        sub_pos,
                        dist,
                        skew_delta + q_start,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[target_feature(enable = "avx512f,gfni")]
    unsafe fn tile512_ifft_rec_even(
        tables: &GfniTables,
        exp: &Exp,
        skew: &Skew,
        tile: &mut [Tile512],
        present_prefix: &[u32],
        pos: usize,
        size: usize,
        skew_delta: usize,
    ) {
        if size <= 1 || present_prefix[pos + size] == present_prefix[pos] {
            return;
        }
        unsafe {
            let dist = size >> 2;
            if dist > 1 {
                for q in 0..4usize {
                    let q_start = q * dist;
                    let sub_pos = pos + q_start;
                    if present_prefix[sub_pos + dist] > present_prefix[sub_pos] {
                        tile512_ifft_rec_even(
                            tables,
                            exp,
                            skew,
                            tile,
                            present_prefix,
                            sub_pos,
                            dist,
                            skew_delta + q_start,
                        );
                    }
                }
            }
            let base = dist + skew_delta - 1;
            let log_m01 = skew[base];
            let log_m02 = skew[base + dist];
            let log_m23 = skew[base + dist * 2];
            let base_ptr = tile.as_mut_ptr();

            if log_m01 != GF_MODULUS && log_m02 != GF_MODULUS && log_m23 != GF_MODULUS {
                let m01 = synth_mat_512(tables, exp, log_m01);
                let m02 = synth_mat_512(tables, exp, log_m02);
                let m23 = synth_mat_512(tables, exp, log_m23);
                for i in 0..dist {
                    let p0 = base_ptr.add(pos + i).cast::<__m512i>();
                    let p1 = base_ptr.add(pos + i + dist).cast::<__m512i>();
                    let p2 = base_ptr.add(pos + i + dist * 2).cast::<__m512i>();
                    let p3 = base_ptr.add(pos + i + dist * 3).cast::<__m512i>();
                    radix4_ifft_pair_512(p0, p1, p2, p3, m01, m02, m23);
                    radix4_ifft_pair_512(p0.add(2), p1.add(2), p2.add(2), p3.add(2), m01, m02, m23);
                }
            } else {
                let m01 = (log_m01 != GF_MODULUS).then(|| synth_mat_512(tables, exp, log_m01));
                let m02 = (log_m02 != GF_MODULUS).then(|| synth_mat_512(tables, exp, log_m02));
                let m23 = (log_m23 != GF_MODULUS).then(|| synth_mat_512(tables, exp, log_m23));
                for i in 0..dist {
                    let p0 = base_ptr.add(pos + i).cast::<__m512i>();
                    let p1 = base_ptr.add(pos + i + dist).cast::<__m512i>();
                    let p2 = base_ptr.add(pos + i + dist * 2).cast::<__m512i>();
                    let p3 = base_ptr.add(pos + i + dist * 3).cast::<__m512i>();
                    radix4_ifft_pair_512_opt(p0, p1, p2, p3, m01, m02, m23);
                    radix4_ifft_pair_512_opt(
                        p0.add(2),
                        p1.add(2),
                        p2.add(2),
                        p3.add(2),
                        m01,
                        m02,
                        m23,
                    );
                }
            }
        }
    }

    #[target_feature(enable = "avx512f,gfni")]
    unsafe fn tile512_ifft(
        tables: &GfniTables,
        exp: &Exp,
        skew: &Skew,
        tile: &mut [Tile512],
        present_prefix: &[u32],
        size: usize,
    ) {
        if size <= 1 || present_prefix[size] == 0 {
            return;
        }
        unsafe {
            if (size.trailing_zeros() & 1) == 1 {
                let half = size >> 1;
                if half > 1 {
                    if present_prefix[half] > 0 {
                        tile512_ifft_rec_even(tables, exp, skew, tile, present_prefix, 0, half, 0);
                    }
                    if present_prefix[size] > present_prefix[half] {
                        tile512_ifft_rec_even(
                            tables,
                            exp,
                            skew,
                            tile,
                            present_prefix,
                            half,
                            half,
                            half,
                        );
                    }
                }
                let log_m = skew[half - 1];
                let base_ptr = tile.as_mut_ptr();
                if log_m == GF_MODULUS {
                    for i in 0..half {
                        let px = base_ptr.add(i).cast::<__m512i>();
                        let py = base_ptr.add(half + i).cast::<__m512i>();
                        for k in 0..4usize {
                            _mm512_store_si512(
                                py.add(k),
                                _mm512_xor_si512(
                                    _mm512_load_si512(py.add(k)),
                                    _mm512_load_si512(px.add(k)),
                                ),
                            );
                        }
                    }
                } else {
                    let mat = synth_mat_512(tables, exp, log_m);
                    for i in 0..half {
                        let px = base_ptr.add(i).cast::<__m512i>();
                        let py = base_ptr.add(half + i).cast::<__m512i>();
                        for half_off in [0usize, 2] {
                            let hx = px.add(half_off);
                            let hy = py.add(half_off);
                            let x_lo = _mm512_load_si512(hx);
                            let x_hi = _mm512_load_si512(hx.add(1));
                            let y_lo = _mm512_xor_si512(_mm512_load_si512(hy), x_lo);
                            let y_hi = _mm512_xor_si512(_mm512_load_si512(hy.add(1)), x_hi);
                            let (x_lo, x_hi) = muladd_512(x_lo, x_hi, y_lo, y_hi, mat);
                            _mm512_store_si512(hx, x_lo);
                            _mm512_store_si512(hx.add(1), x_hi);
                            _mm512_store_si512(hy, y_lo);
                            _mm512_store_si512(hy.add(1), y_hi);
                        }
                    }
                }
            } else {
                tile512_ifft_rec_even(tables, exp, skew, tile, present_prefix, 0, size, 0);
            }
        }
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    unsafe fn tile512_formal_derivative(tile: &mut [Tile512]) {
        let len = tile.len();
        let base = tile.as_mut_ptr();
        unsafe {
            for i in 1..len {
                let width = 1usize << i.trailing_zeros();
                let mut d = base.add(i - width).cast::<__m512i>();
                let mut s = base.add(i).cast::<__m512i>();
                for _ in 0..width {
                    _mm512_store_si512(
                        d,
                        _mm512_xor_si512(_mm512_load_si512(d), _mm512_load_si512(s)),
                    );
                    _mm512_store_si512(
                        d.add(1),
                        _mm512_xor_si512(_mm512_load_si512(d.add(1)), _mm512_load_si512(s.add(1))),
                    );
                    _mm512_store_si512(
                        d.add(2),
                        _mm512_xor_si512(_mm512_load_si512(d.add(2)), _mm512_load_si512(s.add(2))),
                    );
                    _mm512_store_si512(
                        d.add(3),
                        _mm512_xor_si512(_mm512_load_si512(d.add(3)), _mm512_load_si512(s.add(3))),
                    );
                    d = d.add(4);
                    s = s.add(4);
                }
            }
        }
    }

    /// Loads four complete 64-byte chunks (256 bytes) from `shard` at byte offset `off`.
    #[inline]
    #[target_feature(enable = "avx512f")]
    unsafe fn load_strip_512_fast(
        shard: &[u8],
        off: usize,
    ) -> (__m512i, __m512i, __m512i, __m512i) {
        unsafe {
            let p = shard.as_ptr().add(off).cast::<__m256i>();
            let a_lo0 = _mm256_loadu_si256(p);
            let a_hi0 = _mm256_loadu_si256(p.add(1));
            let a_lo1 = _mm256_loadu_si256(p.add(2));
            let a_hi1 = _mm256_loadu_si256(p.add(3));
            let b_lo0 = _mm256_loadu_si256(p.add(4));
            let b_hi0 = _mm256_loadu_si256(p.add(5));
            let b_lo1 = _mm256_loadu_si256(p.add(6));
            let b_hi1 = _mm256_loadu_si256(p.add(7));
            (
                _mm512_inserti64x4::<1>(_mm512_castsi256_si512(a_lo0), a_lo1),
                _mm512_inserti64x4::<1>(_mm512_castsi256_si512(a_hi0), a_hi1),
                _mm512_inserti64x4::<1>(_mm512_castsi256_si512(b_lo0), b_lo1),
                _mm512_inserti64x4::<1>(_mm512_castsi256_si512(b_hi0), b_hi1),
            )
        }
    }

    /// Loads the final (partial) 4-chunk strip from `shard` starting at chunk `c0`.
    #[inline]
    #[target_feature(enable = "avx512f")]
    unsafe fn load_strip_512_tail(
        shard: &[u8],
        c0: usize,
        whole_chunks: usize,
        tail_len: usize,
    ) -> (__m512i, __m512i, __m512i, __m512i) {
        let mut tmp = Tile512::ZERO;
        for k in 0..4usize {
            let c = c0 + k;
            let off = c * 64;
            let dst_lo = if k < 2 { &mut tmp.lo0 } else { &mut tmp.lo1 };
            let dst_hi = if k < 2 { &mut tmp.hi0 } else { &mut tmp.hi1 };
            let lane = (k & 1) * 32;
            if c < whole_chunks {
                dst_lo[lane..lane + 32].copy_from_slice(&shard[off..off + 32]);
                dst_hi[lane..lane + 32].copy_from_slice(&shard[off + 32..off + 64]);
            } else if c == whole_chunks && tail_len > 0 {
                let half = tail_len / 2;
                dst_lo[lane..lane + half].copy_from_slice(&shard[off..off + half]);
                dst_hi[lane..lane + half].copy_from_slice(&shard[off + half..off + tail_len]);
            }
        }
        unsafe {
            let tp = std::ptr::from_ref(&tmp).cast::<__m512i>();
            (
                _mm512_load_si512(tp),
                _mm512_load_si512(tp.add(1)),
                _mm512_load_si512(tp.add(2)),
                _mm512_load_si512(tp.add(3)),
            )
        }
    }

    /// Writes four complete 64-byte chunks (256 bytes) into missing `shard` at byte offset `off`.
    #[inline]
    #[target_feature(enable = "avx512f")]
    unsafe fn store_strip_512_fast(
        shard: &mut [u8],
        off: usize,
        lo0: __m512i,
        hi0: __m512i,
        lo1: __m512i,
        hi1: __m512i,
    ) {
        unsafe {
            let p = shard.as_mut_ptr().add(off).cast::<__m256i>();
            _mm256_storeu_si256(p, _mm512_castsi512_si256(lo0));
            _mm256_storeu_si256(p.add(1), _mm512_castsi512_si256(hi0));
            _mm256_storeu_si256(p.add(2), _mm512_extracti64x4_epi64::<1>(lo0));
            _mm256_storeu_si256(p.add(3), _mm512_extracti64x4_epi64::<1>(hi0));
            _mm256_storeu_si256(p.add(4), _mm512_castsi512_si256(lo1));
            _mm256_storeu_si256(p.add(5), _mm512_castsi512_si256(hi1));
            _mm256_storeu_si256(p.add(6), _mm512_extracti64x4_epi64::<1>(lo1));
            _mm256_storeu_si256(p.add(7), _mm512_extracti64x4_epi64::<1>(hi1));
        }
    }

    /// Writes the final (partial) 4-chunk strip into missing `shard` starting at chunk `c0`.
    #[inline]
    #[target_feature(enable = "avx512f")]
    #[allow(clippy::too_many_arguments)]
    unsafe fn store_strip_512_tail(
        shard: &mut [u8],
        c0: usize,
        whole_chunks: usize,
        tail_len: usize,
        lo0: __m512i,
        hi0: __m512i,
        lo1: __m512i,
        hi1: __m512i,
    ) {
        let mut tmp = Tile512::ZERO;
        unsafe {
            let tp = std::ptr::from_mut(&mut tmp).cast::<__m512i>();
            _mm512_store_si512(tp, lo0);
            _mm512_store_si512(tp.add(1), hi0);
            _mm512_store_si512(tp.add(2), lo1);
            _mm512_store_si512(tp.add(3), hi1);
        }
        for k in 0..4usize {
            let c = c0 + k;
            let off = c * 64;
            let src_lo = if k < 2 { &tmp.lo0 } else { &tmp.lo1 };
            let src_hi = if k < 2 { &tmp.hi0 } else { &tmp.hi1 };
            let lane = (k & 1) * 32;
            if c < whole_chunks {
                shard[off..off + 32].copy_from_slice(&src_lo[lane..lane + 32]);
                shard[off + 32..off + 64].copy_from_slice(&src_hi[lane..lane + 32]);
            } else if c == whole_chunks && tail_len > 0 {
                let half = tail_len / 2;
                shard[off..off + half].copy_from_slice(&src_lo[lane..lane + half]);
                shard[off + half..off + tail_len].copy_from_slice(&src_hi[lane..lane + half]);
            }
        }
    }

    /// Populates `erasures`, `present_prefix`, `missing_prefix`, `load_mats`, and `reveal_list`
    /// once per block before entering the strip loop.
    #[target_feature(enable = "avx2")]
    unsafe fn prepare_high_rate_metadata(
        tables: &GfniTables,
        exp: &Exp,
        scratch: &mut TiledScratch,
        parity_count: usize,
        have: &[bool],
        recovery_have: &[bool],
    ) -> (usize, usize, usize) {
        let original_count = have.len();
        let chunk_size = parity_count.next_power_of_two();
        let original_end = chunk_size + original_count;
        let work_count = original_end.next_power_of_two();

        scratch.erasures.clear();
        scratch.erasures.resize(work_count, 0);
        for (j, &present) in recovery_have.iter().enumerate() {
            if !present {
                scratch.erasures[j] = 1;
            }
        }
        scratch.erasures[parity_count..chunk_size].fill(1);
        for (i, &present) in have.iter().enumerate() {
            if !present {
                scratch.erasures[chunk_size + i] = 1;
            }
        }
        eval_poly_folded(&mut scratch.erasures);

        scratch.present_prefix.clear();
        scratch.present_prefix.resize(work_count + 1, 0);
        scratch.missing_prefix.clear();
        scratch.missing_prefix.resize(work_count + 1, 0);
        let mut p_acc = 0u32;
        let mut m_acc = 0u32;
        for slot in 0..work_count {
            if slot < parity_count {
                p_acc += u32::from(recovery_have[slot]);
            } else if slot >= chunk_size && slot < original_end {
                let present = have[slot - chunk_size];
                p_acc += u32::from(present);
                m_acc += u32::from(!present);
            }
            scratch.present_prefix[slot + 1] = p_acc;
            scratch.missing_prefix[slot + 1] = m_acc;
        }

        scratch.load_mats.resize(original_end, [0u64; 4]);
        for (j, &present) in recovery_have.iter().enumerate() {
            if present {
                let log_m = scratch.erasures[j];
                if log_m != 0 && log_m != GF_MODULUS {
                    scratch.load_mats[j] = unsafe { synth_mat_raw(tables, exp, log_m) };
                }
            }
        }
        scratch.reveal_list.clear();
        for (i, &present) in have.iter().enumerate() {
            let slot = chunk_size + i;
            let log_m = scratch.erasures[slot];
            if present {
                if log_m != 0 && log_m != GF_MODULUS {
                    scratch.load_mats[slot] = unsafe { synth_mat_raw(tables, exp, log_m) };
                }
            } else {
                let rev_log_m = GF_MODULUS - log_m;
                let is_id = rev_log_m == 0 || rev_log_m == GF_MODULUS;
                let mat = if is_id {
                    [0u64; 4]
                } else {
                    unsafe { synth_mat_raw(tables, exp, rev_log_m) }
                };
                scratch.reveal_list.push((i, slot, mat, is_id));
            }
        }

        (chunk_size, original_end, work_count)
    }

    /// Complete strip-tiled AVX-512F+GFNI HighRate reconstruction directly on caller shards.
    #[target_feature(enable = "avx512f,gfni")]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn decode_high_rate_avx512_gfni<'a>(
        tables: &GfniTables,
        exp: &Exp,
        skew: &Skew,
        scratch: &mut TiledScratch,
        parity_count: usize,
        shard_bytes: usize,
        have: &[bool],
        mut get_orig: impl FnMut(usize) -> &'a [u8],
        mut write_orig: impl FnMut(usize, &mut dyn FnMut(&mut [u8])),
        recovery_have: &[bool],
        mut get_rec: impl FnMut(usize) -> &'a [u8],
    ) {
        let (chunk_size, original_end, work_count) = unsafe {
            prepare_high_rate_metadata(tables, exp, scratch, parity_count, have, recovery_have)
        };
        if scratch.reveal_list.is_empty() {
            return;
        }

        scratch.tile_512.resize(work_count, Tile512::ZERO);
        let tile = &mut scratch.tile_512[..work_count];
        let erasures = &scratch.erasures;
        let load_mats = &scratch.load_mats;
        let reveal_list = &scratch.reveal_list;
        let present_prefix = &scratch.present_prefix;
        let missing_prefix = &scratch.missing_prefix;
        let zero = _mm512_setzero_si512();

        let whole_chunks = shard_bytes / 64;
        let tail_len = shard_bytes % 64;
        let total_chunks = whole_chunks + usize::from(tail_len > 0);
        let strips = total_chunks.div_ceil(4);
        let orig_count = have.len();

        for strip in 0..strips {
            let c0 = strip * 4;
            let off = c0 * 64;
            let is_fast = c0 + 3 < whole_chunks;
            let tile_ptr = tile.as_mut_ptr();

            // 1. Fused load + multiply into L2-resident 256-byte tile (branch hoisted per strip)
            if is_fast {
                for (j, &present) in recovery_have.iter().enumerate() {
                    unsafe {
                        let dst = tile_ptr.add(j).cast::<__m512i>();
                        if present {
                            let (lo0, hi0, lo1, hi1) = load_strip_512_fast(get_rec(j), off);
                            let log_m = erasures[j];
                            let (lo0, hi0, lo1, hi1) = if log_m == 0 || log_m == GF_MODULUS {
                                (lo0, hi0, lo1, hi1)
                            } else {
                                let mat = broadcast_mat_512(&load_mats[j]);
                                let (a_lo, a_hi) = mul_512(lo0, hi0, mat);
                                let (b_lo, b_hi) = mul_512(lo1, hi1, mat);
                                (a_lo, a_hi, b_lo, b_hi)
                            };
                            _mm512_store_si512(dst, lo0);
                            _mm512_store_si512(dst.add(1), hi0);
                            _mm512_store_si512(dst.add(2), lo1);
                            _mm512_store_si512(dst.add(3), hi1);
                        } else {
                            _mm512_store_si512(dst, zero);
                            _mm512_store_si512(dst.add(1), zero);
                            _mm512_store_si512(dst.add(2), zero);
                            _mm512_store_si512(dst.add(3), zero);
                        }
                    }
                }
            } else {
                for (j, &present) in recovery_have.iter().enumerate() {
                    unsafe {
                        let dst = tile_ptr.add(j).cast::<__m512i>();
                        if present {
                            let (lo0, hi0, lo1, hi1) =
                                load_strip_512_tail(get_rec(j), c0, whole_chunks, tail_len);
                            let log_m = erasures[j];
                            let (lo0, hi0, lo1, hi1) = if log_m == 0 || log_m == GF_MODULUS {
                                (lo0, hi0, lo1, hi1)
                            } else {
                                let mat = broadcast_mat_512(&load_mats[j]);
                                let (a_lo, a_hi) = mul_512(lo0, hi0, mat);
                                let (b_lo, b_hi) = mul_512(lo1, hi1, mat);
                                (a_lo, a_hi, b_lo, b_hi)
                            };
                            _mm512_store_si512(dst, lo0);
                            _mm512_store_si512(dst.add(1), hi0);
                            _mm512_store_si512(dst.add(2), lo1);
                            _mm512_store_si512(dst.add(3), hi1);
                        } else {
                            _mm512_store_si512(dst, zero);
                            _mm512_store_si512(dst.add(1), zero);
                            _mm512_store_si512(dst.add(2), zero);
                            _mm512_store_si512(dst.add(3), zero);
                        }
                    }
                }
            }

            for slot in parity_count..chunk_size {
                unsafe {
                    let dst = tile_ptr.add(slot).cast::<__m512i>();
                    _mm512_store_si512(dst, zero);
                    _mm512_store_si512(dst.add(1), zero);
                    _mm512_store_si512(dst.add(2), zero);
                    _mm512_store_si512(dst.add(3), zero);
                }
            }

            if is_fast {
                for (i, &present) in have.iter().enumerate() {
                    let slot = chunk_size + i;
                    if i + 4 < orig_count && have[i + 4] {
                        let pf = get_orig(i + 4).as_ptr();
                        unsafe {
                            _mm_prefetch::<_MM_HINT_T0>(pf.add(off).cast());
                            _mm_prefetch::<_MM_HINT_T0>(pf.add(off + 128).cast());
                        }
                    }
                    unsafe {
                        let dst = tile_ptr.add(slot).cast::<__m512i>();
                        if present {
                            let (lo0, hi0, lo1, hi1) = load_strip_512_fast(get_orig(i), off);
                            let log_m = erasures[slot];
                            let (lo0, hi0, lo1, hi1) = if log_m == 0 || log_m == GF_MODULUS {
                                (lo0, hi0, lo1, hi1)
                            } else {
                                let mat = broadcast_mat_512(&load_mats[slot]);
                                let (a_lo, a_hi) = mul_512(lo0, hi0, mat);
                                let (b_lo, b_hi) = mul_512(lo1, hi1, mat);
                                (a_lo, a_hi, b_lo, b_hi)
                            };
                            _mm512_store_si512(dst, lo0);
                            _mm512_store_si512(dst.add(1), hi0);
                            _mm512_store_si512(dst.add(2), lo1);
                            _mm512_store_si512(dst.add(3), hi1);
                        } else {
                            _mm512_store_si512(dst, zero);
                            _mm512_store_si512(dst.add(1), zero);
                            _mm512_store_si512(dst.add(2), zero);
                            _mm512_store_si512(dst.add(3), zero);
                        }
                    }
                }
            } else {
                for (i, &present) in have.iter().enumerate() {
                    let slot = chunk_size + i;
                    unsafe {
                        let dst = tile_ptr.add(slot).cast::<__m512i>();
                        if present {
                            let (lo0, hi0, lo1, hi1) =
                                load_strip_512_tail(get_orig(i), c0, whole_chunks, tail_len);
                            let log_m = erasures[slot];
                            let (lo0, hi0, lo1, hi1) = if log_m == 0 || log_m == GF_MODULUS {
                                (lo0, hi0, lo1, hi1)
                            } else {
                                let mat = broadcast_mat_512(&load_mats[slot]);
                                let (a_lo, a_hi) = mul_512(lo0, hi0, mat);
                                let (b_lo, b_hi) = mul_512(lo1, hi1, mat);
                                (a_lo, a_hi, b_lo, b_hi)
                            };
                            _mm512_store_si512(dst, lo0);
                            _mm512_store_si512(dst.add(1), hi0);
                            _mm512_store_si512(dst.add(2), lo1);
                            _mm512_store_si512(dst.add(3), hi1);
                        } else {
                            _mm512_store_si512(dst, zero);
                            _mm512_store_si512(dst.add(1), zero);
                            _mm512_store_si512(dst.add(2), zero);
                            _mm512_store_si512(dst.add(3), zero);
                        }
                    }
                }
            }

            for slot in original_end..work_count {
                unsafe {
                    let dst = tile_ptr.add(slot).cast::<__m512i>();
                    _mm512_store_si512(dst, zero);
                    _mm512_store_si512(dst.add(1), zero);
                    _mm512_store_si512(dst.add(2), zero);
                    _mm512_store_si512(dst.add(3), zero);
                }
            }

            // 2. Pruned IFFT -> SIMD formal derivative -> pruned FFT completely inside L2 cache
            unsafe {
                tile512_ifft(tables, exp, skew, tile, present_prefix, work_count);
                tile512_formal_derivative(tile);
                tile512_fft_rec(tables, exp, skew, tile, missing_prefix, 0, work_count, 0);
            }

            // 3. Fused reveal multiply + store directly into missing caller shards
            // Re-derive a fresh read pointer after `&mut tile` reborrows in step 2.
            let tile_ptr = tile.as_ptr();
            if is_fast {
                for &(orig_idx, slot, ref raw_mat, is_id) in reveal_list {
                    let (lo0, hi0, lo1, hi1) = unsafe {
                        let src = tile_ptr.add(slot).cast::<__m512i>();
                        let lo0 = _mm512_load_si512(src);
                        let hi0 = _mm512_load_si512(src.add(1));
                        let lo1 = _mm512_load_si512(src.add(2));
                        let hi1 = _mm512_load_si512(src.add(3));
                        if is_id {
                            (lo0, hi0, lo1, hi1)
                        } else {
                            let mat = broadcast_mat_512(raw_mat);
                            let (a_lo, a_hi) = mul_512(lo0, hi0, mat);
                            let (b_lo, b_hi) = mul_512(lo1, hi1, mat);
                            (a_lo, a_hi, b_lo, b_hi)
                        }
                    };
                    write_orig(orig_idx, &mut |dst_shard| unsafe {
                        store_strip_512_fast(dst_shard, off, lo0, hi0, lo1, hi1);
                    });
                }
            } else {
                for &(orig_idx, slot, ref raw_mat, is_id) in reveal_list {
                    let (lo0, hi0, lo1, hi1) = unsafe {
                        let src = tile_ptr.add(slot).cast::<__m512i>();
                        let lo0 = _mm512_load_si512(src);
                        let hi0 = _mm512_load_si512(src.add(1));
                        let lo1 = _mm512_load_si512(src.add(2));
                        let hi1 = _mm512_load_si512(src.add(3));
                        if is_id {
                            (lo0, hi0, lo1, hi1)
                        } else {
                            let mat = broadcast_mat_512(raw_mat);
                            let (a_lo, a_hi) = mul_512(lo0, hi0, mat);
                            let (b_lo, b_hi) = mul_512(lo1, hi1, mat);
                            (a_lo, a_hi, b_lo, b_hi)
                        }
                    };
                    write_orig(orig_idx, &mut |dst_shard| unsafe {
                        store_strip_512_tail(
                            dst_shard,
                            c0,
                            whole_chunks,
                            tail_len,
                            lo0,
                            hi0,
                            lo1,
                            hi1,
                        );
                    });
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // 256-bit AVX2 + GFNI strip-tiled HighRate decoder (64 B / shard / strip)
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    #[target_feature(enable = "avx2,gfni")]
    unsafe fn tile256_fft_rec(
        tables: &GfniTables,
        exp: &Exp,
        skew: &Skew,
        tile: &mut [Tile256],
        missing_prefix: &[u32],
        pos: usize,
        size: usize,
        skew_delta: usize,
    ) {
        if size <= 1 || missing_prefix[pos + size] == missing_prefix[pos] {
            return;
        }
        unsafe {
            let base_ptr = tile.as_mut_ptr();
            if size == 2 {
                let log_m = skew[skew_delta];
                let px = base_ptr.add(pos).cast::<__m256i>();
                let py = base_ptr.add(pos + 1).cast::<__m256i>();
                let x_lo = _mm256_load_si256(px);
                let x_hi = _mm256_load_si256(px.add(1));
                let y_lo = _mm256_load_si256(py);
                let y_hi = _mm256_load_si256(py.add(1));
                if log_m == GF_MODULUS {
                    _mm256_store_si256(py, _mm256_xor_si256(y_lo, x_lo));
                    _mm256_store_si256(py.add(1), _mm256_xor_si256(y_hi, x_hi));
                } else {
                    let mat = synth_mat_256(tables, exp, log_m);
                    let (x_lo, x_hi) = muladd_256(x_lo, x_hi, y_lo, y_hi, mat);
                    _mm256_store_si256(px, x_lo);
                    _mm256_store_si256(px.add(1), x_hi);
                    _mm256_store_si256(py, _mm256_xor_si256(y_lo, x_lo));
                    _mm256_store_si256(py.add(1), _mm256_xor_si256(y_hi, x_hi));
                }
                return;
            }
            let dist = size >> 2;
            let base = dist + skew_delta - 1;
            let log_m01 = skew[base];
            let log_m02 = skew[base + dist];
            let log_m23 = skew[base + dist * 2];
            let m01 = (log_m01 != GF_MODULUS).then(|| synth_mat_256(tables, exp, log_m01));
            let m02 = (log_m02 != GF_MODULUS).then(|| synth_mat_256(tables, exp, log_m02));
            let m23 = (log_m23 != GF_MODULUS).then(|| synth_mat_256(tables, exp, log_m23));
            for i in 0..dist {
                let p0 = base_ptr.add(pos + i).cast::<__m256i>();
                let p1 = base_ptr.add(pos + i + dist).cast::<__m256i>();
                let p2 = base_ptr.add(pos + i + dist * 2).cast::<__m256i>();
                let p3 = base_ptr.add(pos + i + dist * 3).cast::<__m256i>();

                let mut x0_lo = _mm256_load_si256(p0);
                let mut x0_hi = _mm256_load_si256(p0.add(1));
                let mut x1_lo = _mm256_load_si256(p1);
                let mut x1_hi = _mm256_load_si256(p1.add(1));
                let mut x2_lo = _mm256_load_si256(p2);
                let mut x2_hi = _mm256_load_si256(p2.add(1));
                let mut x3_lo = _mm256_load_si256(p3);
                let mut x3_hi = _mm256_load_si256(p3.add(1));

                if let Some(m) = m02 {
                    (x0_lo, x0_hi) = muladd_256(x0_lo, x0_hi, x2_lo, x2_hi, m);
                    (x1_lo, x1_hi) = muladd_256(x1_lo, x1_hi, x3_lo, x3_hi, m);
                }
                x2_lo = _mm256_xor_si256(x2_lo, x0_lo);
                x2_hi = _mm256_xor_si256(x2_hi, x0_hi);
                x3_lo = _mm256_xor_si256(x3_lo, x1_lo);
                x3_hi = _mm256_xor_si256(x3_hi, x1_hi);

                if let Some(m) = m01 {
                    (x0_lo, x0_hi) = muladd_256(x0_lo, x0_hi, x1_lo, x1_hi, m);
                }
                x1_lo = _mm256_xor_si256(x1_lo, x0_lo);
                x1_hi = _mm256_xor_si256(x1_hi, x0_hi);

                if let Some(m) = m23 {
                    (x2_lo, x2_hi) = muladd_256(x2_lo, x2_hi, x3_lo, x3_hi, m);
                }
                x3_lo = _mm256_xor_si256(x3_lo, x2_lo);
                x3_hi = _mm256_xor_si256(x3_hi, x2_hi);

                _mm256_store_si256(p0, x0_lo);
                _mm256_store_si256(p0.add(1), x0_hi);
                _mm256_store_si256(p1, x1_lo);
                _mm256_store_si256(p1.add(1), x1_hi);
                _mm256_store_si256(p2, x2_lo);
                _mm256_store_si256(p2.add(1), x2_hi);
                _mm256_store_si256(p3, x3_lo);
                _mm256_store_si256(p3.add(1), x3_hi);
            }
            if dist > 1 {
                for q in 0..4usize {
                    let q_start = q * dist;
                    let sub_pos = pos + q_start;
                    if missing_prefix[sub_pos + dist] > missing_prefix[sub_pos] {
                        tile256_fft_rec(
                            tables,
                            exp,
                            skew,
                            tile,
                            missing_prefix,
                            sub_pos,
                            dist,
                            skew_delta + q_start,
                        );
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[target_feature(enable = "avx2,gfni")]
    unsafe fn tile256_ifft_rec_even(
        tables: &GfniTables,
        exp: &Exp,
        skew: &Skew,
        tile: &mut [Tile256],
        present_prefix: &[u32],
        pos: usize,
        size: usize,
        skew_delta: usize,
    ) {
        if size <= 1 || present_prefix[pos + size] == present_prefix[pos] {
            return;
        }
        unsafe {
            let dist = size >> 2;
            if dist > 1 {
                for q in 0..4usize {
                    let q_start = q * dist;
                    let sub_pos = pos + q_start;
                    if present_prefix[sub_pos + dist] > present_prefix[sub_pos] {
                        tile256_ifft_rec_even(
                            tables,
                            exp,
                            skew,
                            tile,
                            present_prefix,
                            sub_pos,
                            dist,
                            skew_delta + q_start,
                        );
                    }
                }
            }
            let base = dist + skew_delta - 1;
            let log_m01 = skew[base];
            let log_m02 = skew[base + dist];
            let log_m23 = skew[base + dist * 2];
            let m01 = (log_m01 != GF_MODULUS).then(|| synth_mat_256(tables, exp, log_m01));
            let m02 = (log_m02 != GF_MODULUS).then(|| synth_mat_256(tables, exp, log_m02));
            let m23 = (log_m23 != GF_MODULUS).then(|| synth_mat_256(tables, exp, log_m23));
            let base_ptr = tile.as_mut_ptr();
            for i in 0..dist {
                let p0 = base_ptr.add(pos + i).cast::<__m256i>();
                let p1 = base_ptr.add(pos + i + dist).cast::<__m256i>();
                let p2 = base_ptr.add(pos + i + dist * 2).cast::<__m256i>();
                let p3 = base_ptr.add(pos + i + dist * 3).cast::<__m256i>();

                let mut x0_lo = _mm256_load_si256(p0);
                let mut x0_hi = _mm256_load_si256(p0.add(1));
                let mut x1_lo = _mm256_load_si256(p1);
                let mut x1_hi = _mm256_load_si256(p1.add(1));
                let mut x2_lo = _mm256_load_si256(p2);
                let mut x2_hi = _mm256_load_si256(p2.add(1));
                let mut x3_lo = _mm256_load_si256(p3);
                let mut x3_hi = _mm256_load_si256(p3.add(1));

                x1_lo = _mm256_xor_si256(x1_lo, x0_lo);
                x1_hi = _mm256_xor_si256(x1_hi, x0_hi);
                if let Some(m) = m01 {
                    (x0_lo, x0_hi) = muladd_256(x0_lo, x0_hi, x1_lo, x1_hi, m);
                }

                x3_lo = _mm256_xor_si256(x3_lo, x2_lo);
                x3_hi = _mm256_xor_si256(x3_hi, x2_hi);
                if let Some(m) = m23 {
                    (x2_lo, x2_hi) = muladd_256(x2_lo, x2_hi, x3_lo, x3_hi, m);
                }

                x2_lo = _mm256_xor_si256(x2_lo, x0_lo);
                x2_hi = _mm256_xor_si256(x2_hi, x0_hi);
                x3_lo = _mm256_xor_si256(x3_lo, x1_lo);
                x3_hi = _mm256_xor_si256(x3_hi, x1_hi);
                if let Some(m) = m02 {
                    (x0_lo, x0_hi) = muladd_256(x0_lo, x0_hi, x2_lo, x2_hi, m);
                    (x1_lo, x1_hi) = muladd_256(x1_lo, x1_hi, x3_lo, x3_hi, m);
                }

                _mm256_store_si256(p0, x0_lo);
                _mm256_store_si256(p0.add(1), x0_hi);
                _mm256_store_si256(p1, x1_lo);
                _mm256_store_si256(p1.add(1), x1_hi);
                _mm256_store_si256(p2, x2_lo);
                _mm256_store_si256(p2.add(1), x2_hi);
                _mm256_store_si256(p3, x3_lo);
                _mm256_store_si256(p3.add(1), x3_hi);
            }
        }
    }

    #[target_feature(enable = "avx2,gfni")]
    unsafe fn tile256_ifft(
        tables: &GfniTables,
        exp: &Exp,
        skew: &Skew,
        tile: &mut [Tile256],
        present_prefix: &[u32],
        size: usize,
    ) {
        if size <= 1 || present_prefix[size] == 0 {
            return;
        }
        unsafe {
            if (size.trailing_zeros() & 1) == 1 {
                let half = size >> 1;
                if half > 1 {
                    if present_prefix[half] > 0 {
                        tile256_ifft_rec_even(tables, exp, skew, tile, present_prefix, 0, half, 0);
                    }
                    if present_prefix[size] > present_prefix[half] {
                        tile256_ifft_rec_even(
                            tables,
                            exp,
                            skew,
                            tile,
                            present_prefix,
                            half,
                            half,
                            half,
                        );
                    }
                }
                let log_m = skew[half - 1];
                let base_ptr = tile.as_mut_ptr();
                if log_m == GF_MODULUS {
                    for i in 0..half {
                        let px = base_ptr.add(i).cast::<__m256i>();
                        let py = base_ptr.add(half + i).cast::<__m256i>();
                        _mm256_store_si256(
                            py,
                            _mm256_xor_si256(_mm256_load_si256(py), _mm256_load_si256(px)),
                        );
                        _mm256_store_si256(
                            py.add(1),
                            _mm256_xor_si256(
                                _mm256_load_si256(py.add(1)),
                                _mm256_load_si256(px.add(1)),
                            ),
                        );
                    }
                } else {
                    let mat = synth_mat_256(tables, exp, log_m);
                    for i in 0..half {
                        let px = base_ptr.add(i).cast::<__m256i>();
                        let py = base_ptr.add(half + i).cast::<__m256i>();
                        let x_lo = _mm256_load_si256(px);
                        let x_hi = _mm256_load_si256(px.add(1));
                        let y_lo = _mm256_xor_si256(_mm256_load_si256(py), x_lo);
                        let y_hi = _mm256_xor_si256(_mm256_load_si256(py.add(1)), x_hi);
                        let (x_lo, x_hi) = muladd_256(x_lo, x_hi, y_lo, y_hi, mat);
                        _mm256_store_si256(px, x_lo);
                        _mm256_store_si256(px.add(1), x_hi);
                        _mm256_store_si256(py, y_lo);
                        _mm256_store_si256(py.add(1), y_hi);
                    }
                }
            } else {
                tile256_ifft_rec_even(tables, exp, skew, tile, present_prefix, 0, size, 0);
            }
        }
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn tile256_formal_derivative(tile: &mut [Tile256]) {
        let len = tile.len();
        let base = tile.as_mut_ptr();
        unsafe {
            for i in 1..len {
                let width = 1usize << i.trailing_zeros();
                let mut d = base.add(i - width).cast::<__m256i>();
                let mut s = base.add(i).cast::<__m256i>();
                for _ in 0..width {
                    _mm256_store_si256(
                        d,
                        _mm256_xor_si256(_mm256_load_si256(d), _mm256_load_si256(s)),
                    );
                    _mm256_store_si256(
                        d.add(1),
                        _mm256_xor_si256(_mm256_load_si256(d.add(1)), _mm256_load_si256(s.add(1))),
                    );
                    d = d.add(2);
                    s = s.add(2);
                }
            }
        }
    }

    /// Complete strip-tiled AVX2+GFNI HighRate reconstruction directly on caller shards.
    #[target_feature(enable = "avx2,gfni")]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn decode_high_rate_avx2_gfni<'a>(
        tables: &GfniTables,
        exp: &Exp,
        skew: &Skew,
        scratch: &mut TiledScratch,
        parity_count: usize,
        shard_bytes: usize,
        have: &[bool],
        mut get_orig: impl FnMut(usize) -> &'a [u8],
        mut write_orig: impl FnMut(usize, &mut dyn FnMut(&mut [u8])),
        recovery_have: &[bool],
        mut get_rec: impl FnMut(usize) -> &'a [u8],
    ) {
        let (chunk_size, original_end, work_count) = unsafe {
            prepare_high_rate_metadata(tables, exp, scratch, parity_count, have, recovery_have)
        };
        if scratch.reveal_list.is_empty() {
            return;
        }

        scratch.tile_256.resize(work_count, Tile256::ZERO);
        let tile = &mut scratch.tile_256[..work_count];
        let erasures = &scratch.erasures;
        let load_mats = &scratch.load_mats;
        let reveal_list = &scratch.reveal_list;
        let present_prefix = &scratch.present_prefix;
        let missing_prefix = &scratch.missing_prefix;
        let zero = _mm256_setzero_si256();

        let whole_chunks = shard_bytes / 64;
        let tail_len = shard_bytes % 64;
        let total_chunks = whole_chunks + usize::from(tail_len > 0);

        for c in 0..total_chunks {
            let off = c * 64;
            let is_full = c < whole_chunks;
            let tile_ptr = tile.as_mut_ptr();

            let load_chunk = |shard: &[u8]| -> (__m256i, __m256i) {
                if is_full {
                    unsafe {
                        let p = shard.as_ptr().add(off).cast::<__m256i>();
                        (_mm256_loadu_si256(p), _mm256_loadu_si256(p.add(1)))
                    }
                } else {
                    let mut tmp = Tile256::ZERO;
                    let half = tail_len / 2;
                    tmp.lo[..half].copy_from_slice(&shard[off..off + half]);
                    tmp.hi[..half].copy_from_slice(&shard[off + half..off + tail_len]);
                    unsafe {
                        let tp = std::ptr::from_ref(&tmp).cast::<__m256i>();
                        (_mm256_load_si256(tp), _mm256_load_si256(tp.add(1)))
                    }
                }
            };

            for (j, &present) in recovery_have.iter().enumerate() {
                unsafe {
                    let dst = tile_ptr.add(j).cast::<__m256i>();
                    if present {
                        let (lo, hi) = load_chunk(get_rec(j));
                        let log_m = erasures[j];
                        let (lo, hi) = if log_m == 0 || log_m == GF_MODULUS {
                            (lo, hi)
                        } else {
                            let mat = broadcast_mat_256(&load_mats[j]);
                            mul_256(lo, hi, mat)
                        };
                        _mm256_store_si256(dst, lo);
                        _mm256_store_si256(dst.add(1), hi);
                    } else {
                        _mm256_store_si256(dst, zero);
                        _mm256_store_si256(dst.add(1), zero);
                    }
                }
            }
            for slot in parity_count..chunk_size {
                unsafe {
                    let dst = tile_ptr.add(slot).cast::<__m256i>();
                    _mm256_store_si256(dst, zero);
                    _mm256_store_si256(dst.add(1), zero);
                }
            }
            for (i, &present) in have.iter().enumerate() {
                let slot = chunk_size + i;
                unsafe {
                    let dst = tile_ptr.add(slot).cast::<__m256i>();
                    if present {
                        let (lo, hi) = load_chunk(get_orig(i));
                        let log_m = erasures[slot];
                        let (lo, hi) = if log_m == 0 || log_m == GF_MODULUS {
                            (lo, hi)
                        } else {
                            let mat = broadcast_mat_256(&load_mats[slot]);
                            mul_256(lo, hi, mat)
                        };
                        _mm256_store_si256(dst, lo);
                        _mm256_store_si256(dst.add(1), hi);
                    } else {
                        _mm256_store_si256(dst, zero);
                        _mm256_store_si256(dst.add(1), zero);
                    }
                }
            }
            for slot in original_end..work_count {
                unsafe {
                    let dst = tile_ptr.add(slot).cast::<__m256i>();
                    _mm256_store_si256(dst, zero);
                    _mm256_store_si256(dst.add(1), zero);
                }
            }

            unsafe {
                tile256_ifft(tables, exp, skew, tile, present_prefix, work_count);
                tile256_formal_derivative(tile);
                tile256_fft_rec(tables, exp, skew, tile, missing_prefix, 0, work_count, 0);
            }

            // Re-derive a fresh read pointer after `&mut tile` reborrows above.
            let tile_ptr = tile.as_ptr();
            for &(orig_idx, slot, ref raw_mat, is_id) in reveal_list {
                let (lo, hi) = unsafe {
                    let src = tile_ptr.add(slot).cast::<__m256i>();
                    let lo = _mm256_load_si256(src);
                    let hi = _mm256_load_si256(src.add(1));
                    if is_id {
                        (lo, hi)
                    } else {
                        let mat = broadcast_mat_256(raw_mat);
                        mul_256(lo, hi, mat)
                    }
                };
                write_orig(orig_idx, &mut |dst_shard| {
                    if is_full {
                        unsafe {
                            let p = dst_shard.as_mut_ptr().add(off).cast::<__m256i>();
                            _mm256_storeu_si256(p, lo);
                            _mm256_storeu_si256(p.add(1), hi);
                        }
                    } else {
                        let mut tmp = Tile256::ZERO;
                        unsafe {
                            let tp = std::ptr::from_mut(&mut tmp).cast::<__m256i>();
                            _mm256_store_si256(tp, lo);
                            _mm256_store_si256(tp.add(1), hi);
                        }
                        let half = tail_len / 2;
                        dst_shard[off..off + half].copy_from_slice(&tmp.lo[..half]);
                        dst_shard[off + half..off + tail_len].copy_from_slice(&tmp.hi[..half]);
                    }
                });
            }
        }
    }

    // -----------------------------------------------------------------------
    // ShardsRefMut-based GFNI FFT/IFFT kernels (for LowRate / Engine trait)
    // -----------------------------------------------------------------------

    macro_rules! define_gfni_fft_kernels {
        ($mod_name:ident, $features:literal, $muladd:ident) => {
            pub(super) mod $mod_name {
                use super::*;

                #[inline]
                #[target_feature(enable = $features)]
                unsafe fn fft_1layer(
                    tables: &GfniTables,
                    exp: &Exp,
                    x: &mut [[u8; 64]],
                    y: &mut [[u8; 64]],
                    log_m: GfElement,
                ) {
                    unsafe {
                        if log_m == GF_MODULUS {
                            xor_chunks(y, x);
                            return;
                        }
                        let mat = synth_mat_256(tables, exp, log_m);
                        for (xc, yc) in x.iter_mut().zip(y.iter_mut()) {
                            let xp = xc.as_mut_ptr().cast::<__m256i>();
                            let yp = yc.as_mut_ptr().cast::<__m256i>();
                            let x_lo = _mm256_loadu_si256(xp);
                            let x_hi = _mm256_loadu_si256(xp.add(1));
                            let y_lo = _mm256_loadu_si256(yp);
                            let y_hi = _mm256_loadu_si256(yp.add(1));
                            let (x_lo, x_hi) = $muladd(x_lo, x_hi, y_lo, y_hi, mat);
                            let y_lo = _mm256_xor_si256(y_lo, x_lo);
                            let y_hi = _mm256_xor_si256(y_hi, x_hi);
                            _mm256_storeu_si256(xp, x_lo);
                            _mm256_storeu_si256(xp.add(1), x_hi);
                            _mm256_storeu_si256(yp, y_lo);
                            _mm256_storeu_si256(yp.add(1), y_hi);
                        }
                    }
                }

                #[inline]
                #[target_feature(enable = $features)]
                unsafe fn fft_2layer_fused_opt(
                    s0: &mut [[u8; 64]],
                    s1: &mut [[u8; 64]],
                    s2: &mut [[u8; 64]],
                    s3: &mut [[u8; 64]],
                    m02: Option<GfniMat256>,
                    m01: Option<GfniMat256>,
                    m23: Option<GfniMat256>,
                ) {
                    let n = s0.len();
                    unsafe {
                        for c in 0..n {
                            let p0 = s0.get_unchecked_mut(c).as_mut_ptr().cast::<__m256i>();
                            let p1 = s1.get_unchecked_mut(c).as_mut_ptr().cast::<__m256i>();
                            let p2 = s2.get_unchecked_mut(c).as_mut_ptr().cast::<__m256i>();
                            let p3 = s3.get_unchecked_mut(c).as_mut_ptr().cast::<__m256i>();

                            let mut x0_lo = _mm256_loadu_si256(p0);
                            let mut x0_hi = _mm256_loadu_si256(p0.add(1));
                            let mut x1_lo = _mm256_loadu_si256(p1);
                            let mut x1_hi = _mm256_loadu_si256(p1.add(1));
                            let mut x2_lo = _mm256_loadu_si256(p2);
                            let mut x2_hi = _mm256_loadu_si256(p2.add(1));
                            let mut x3_lo = _mm256_loadu_si256(p3);
                            let mut x3_hi = _mm256_loadu_si256(p3.add(1));

                            if let Some(m) = m02 {
                                (x0_lo, x0_hi) = $muladd(x0_lo, x0_hi, x2_lo, x2_hi, m);
                                (x1_lo, x1_hi) = $muladd(x1_lo, x1_hi, x3_lo, x3_hi, m);
                            }
                            x2_lo = _mm256_xor_si256(x2_lo, x0_lo);
                            x2_hi = _mm256_xor_si256(x2_hi, x0_hi);
                            x3_lo = _mm256_xor_si256(x3_lo, x1_lo);
                            x3_hi = _mm256_xor_si256(x3_hi, x1_hi);

                            if let Some(m) = m01 {
                                (x0_lo, x0_hi) = $muladd(x0_lo, x0_hi, x1_lo, x1_hi, m);
                            }
                            x1_lo = _mm256_xor_si256(x1_lo, x0_lo);
                            x1_hi = _mm256_xor_si256(x1_hi, x0_hi);

                            if let Some(m) = m23 {
                                (x2_lo, x2_hi) = $muladd(x2_lo, x2_hi, x3_lo, x3_hi, m);
                            }
                            x3_lo = _mm256_xor_si256(x3_lo, x2_lo);
                            x3_hi = _mm256_xor_si256(x3_hi, x2_hi);

                            _mm256_storeu_si256(p0, x0_lo);
                            _mm256_storeu_si256(p0.add(1), x0_hi);
                            _mm256_storeu_si256(p1, x1_lo);
                            _mm256_storeu_si256(p1.add(1), x1_hi);
                            _mm256_storeu_si256(p2, x2_lo);
                            _mm256_storeu_si256(p2.add(1), x2_hi);
                            _mm256_storeu_si256(p3, x3_lo);
                            _mm256_storeu_si256(p3.add(1), x3_hi);
                        }
                    }
                }

                #[inline]
                #[target_feature(enable = $features)]
                unsafe fn ifft_2layer_fused_opt(
                    s0: &mut [[u8; 64]],
                    s1: &mut [[u8; 64]],
                    s2: &mut [[u8; 64]],
                    s3: &mut [[u8; 64]],
                    m01: Option<GfniMat256>,
                    m23: Option<GfniMat256>,
                    m02: Option<GfniMat256>,
                ) {
                    let n = s0.len();
                    unsafe {
                        for c in 0..n {
                            let p0 = s0.get_unchecked_mut(c).as_mut_ptr().cast::<__m256i>();
                            let p1 = s1.get_unchecked_mut(c).as_mut_ptr().cast::<__m256i>();
                            let p2 = s2.get_unchecked_mut(c).as_mut_ptr().cast::<__m256i>();
                            let p3 = s3.get_unchecked_mut(c).as_mut_ptr().cast::<__m256i>();

                            let mut x0_lo = _mm256_loadu_si256(p0);
                            let mut x0_hi = _mm256_loadu_si256(p0.add(1));
                            let mut x1_lo = _mm256_loadu_si256(p1);
                            let mut x1_hi = _mm256_loadu_si256(p1.add(1));
                            let mut x2_lo = _mm256_loadu_si256(p2);
                            let mut x2_hi = _mm256_loadu_si256(p2.add(1));
                            let mut x3_lo = _mm256_loadu_si256(p3);
                            let mut x3_hi = _mm256_loadu_si256(p3.add(1));

                            x1_lo = _mm256_xor_si256(x1_lo, x0_lo);
                            x1_hi = _mm256_xor_si256(x1_hi, x0_hi);
                            if let Some(m) = m01 {
                                (x0_lo, x0_hi) = $muladd(x0_lo, x0_hi, x1_lo, x1_hi, m);
                            }

                            x3_lo = _mm256_xor_si256(x3_lo, x2_lo);
                            x3_hi = _mm256_xor_si256(x3_hi, x2_hi);
                            if let Some(m) = m23 {
                                (x2_lo, x2_hi) = $muladd(x2_lo, x2_hi, x3_lo, x3_hi, m);
                            }

                            x2_lo = _mm256_xor_si256(x2_lo, x0_lo);
                            x2_hi = _mm256_xor_si256(x2_hi, x0_hi);
                            x3_lo = _mm256_xor_si256(x3_lo, x1_lo);
                            x3_hi = _mm256_xor_si256(x3_hi, x1_hi);
                            if let Some(m) = m02 {
                                (x0_lo, x0_hi) = $muladd(x0_lo, x0_hi, x2_lo, x2_hi, m);
                                (x1_lo, x1_hi) = $muladd(x1_lo, x1_hi, x3_lo, x3_hi, m);
                            }

                            _mm256_storeu_si256(p0, x0_lo);
                            _mm256_storeu_si256(p0.add(1), x0_hi);
                            _mm256_storeu_si256(p1, x1_lo);
                            _mm256_storeu_si256(p1.add(1), x1_hi);
                            _mm256_storeu_si256(p2, x2_lo);
                            _mm256_storeu_si256(p2.add(1), x2_hi);
                            _mm256_storeu_si256(p3, x3_lo);
                            _mm256_storeu_si256(p3.add(1), x3_hi);
                        }
                    }
                }

                #[allow(clippy::too_many_arguments)]
                #[target_feature(enable = $features)]
                unsafe fn fft_rec(
                    tables: &GfniTables,
                    exp: &Exp,
                    skew: &Skew,
                    data: &mut ShardsRefMut,
                    pos: usize,
                    size: usize,
                    truncated_size: usize,
                    skew_delta: usize,
                ) {
                    if size <= 1 || truncated_size == 0 {
                        return;
                    }
                    unsafe {
                        if size == 2 {
                            let log_m = skew[skew_delta];
                            let (x, y) = data.dist2_mut(pos, 1);
                            fft_1layer(tables, exp, x, y, log_m);
                            return;
                        }
                        let dist = size >> 2;
                        let base = dist + skew_delta - 1;
                        let log_m01 = skew[base];
                        let log_m02 = skew[base + dist];
                        let log_m23 = skew[base + dist * 2];
                        let m01 =
                            (log_m01 != GF_MODULUS).then(|| synth_mat_256(tables, exp, log_m01));
                        let m02 =
                            (log_m02 != GF_MODULUS).then(|| synth_mat_256(tables, exp, log_m02));
                        let m23 =
                            (log_m23 != GF_MODULUS).then(|| synth_mat_256(tables, exp, log_m23));
                        for i in 0..dist {
                            let (s0, s1, s2, s3) = data.dist4_mut(pos + i, dist);
                            fft_2layer_fused_opt(s0, s1, s2, s3, m02, m01, m23);
                        }
                        if dist > 1 {
                            for q in 0..4usize {
                                let q_start = q * dist;
                                if q_start >= truncated_size {
                                    break;
                                }
                                let q_trunc = (truncated_size - q_start).min(dist);
                                fft_rec(
                                    tables,
                                    exp,
                                    skew,
                                    data,
                                    pos + q_start,
                                    dist,
                                    q_trunc,
                                    skew_delta + q_start,
                                );
                            }
                        }
                    }
                }

                #[allow(clippy::too_many_arguments)]
                #[target_feature(enable = $features)]
                unsafe fn ifft_rec_even(
                    tables: &GfniTables,
                    exp: &Exp,
                    skew: &Skew,
                    data: &mut ShardsRefMut,
                    pos: usize,
                    size: usize,
                    truncated_size: usize,
                    skew_delta: usize,
                ) {
                    if size <= 1 || truncated_size == 0 {
                        return;
                    }
                    unsafe {
                        let dist = size >> 2;
                        if dist > 1 {
                            for q in 0..4usize {
                                let q_start = q * dist;
                                if q_start >= truncated_size {
                                    break;
                                }
                                let q_trunc = (truncated_size - q_start).min(dist);
                                ifft_rec_even(
                                    tables,
                                    exp,
                                    skew,
                                    data,
                                    pos + q_start,
                                    dist,
                                    q_trunc,
                                    skew_delta + q_start,
                                );
                            }
                        }
                        let base = dist + skew_delta - 1;
                        let log_m01 = skew[base];
                        let log_m02 = skew[base + dist];
                        let log_m23 = skew[base + dist * 2];
                        let m01 =
                            (log_m01 != GF_MODULUS).then(|| synth_mat_256(tables, exp, log_m01));
                        let m02 =
                            (log_m02 != GF_MODULUS).then(|| synth_mat_256(tables, exp, log_m02));
                        let m23 =
                            (log_m23 != GF_MODULUS).then(|| synth_mat_256(tables, exp, log_m23));
                        for i in 0..dist {
                            let (s0, s1, s2, s3) = data.dist4_mut(pos + i, dist);
                            ifft_2layer_fused_opt(s0, s1, s2, s3, m01, m23, m02);
                        }
                    }
                }

                #[allow(clippy::too_many_arguments)]
                #[target_feature(enable = $features)]
                pub(in super::super) unsafe fn fft(
                    tables: &GfniTables,
                    exp: &Exp,
                    skew: &Skew,
                    data: &mut ShardsRefMut,
                    pos: usize,
                    size: usize,
                    truncated_size: usize,
                    skew_delta: usize,
                ) {
                    unsafe {
                        fft_rec(
                            tables,
                            exp,
                            skew,
                            data,
                            pos,
                            size,
                            truncated_size,
                            skew_delta,
                        );
                    }
                }

                #[allow(clippy::too_many_arguments)]
                #[target_feature(enable = $features)]
                pub(in super::super) unsafe fn ifft(
                    tables: &GfniTables,
                    exp: &Exp,
                    skew: &Skew,
                    data: &mut ShardsRefMut,
                    pos: usize,
                    size: usize,
                    truncated_size: usize,
                    skew_delta: usize,
                ) {
                    if size <= 1 || truncated_size == 0 {
                        return;
                    }
                    unsafe {
                        if (size.trailing_zeros() & 1) == 1 {
                            let half = size >> 1;
                            if half > 1 {
                                ifft_rec_even(
                                    tables,
                                    exp,
                                    skew,
                                    data,
                                    pos,
                                    half,
                                    truncated_size.min(half),
                                    skew_delta,
                                );
                                if truncated_size > half {
                                    ifft_rec_even(
                                        tables,
                                        exp,
                                        skew,
                                        data,
                                        pos + half,
                                        half,
                                        truncated_size - half,
                                        skew_delta + half,
                                    );
                                }
                            }
                            let log_m = skew[half + skew_delta - 1];
                            if log_m == GF_MODULUS {
                                let (a, mut b) = data.split_at_mut(pos + half);
                                for i in 0..half {
                                    xor_chunks(&mut b[i], &a[pos + i]);
                                }
                            } else {
                                let mat = synth_mat_256(tables, exp, log_m);
                                let (mut a, mut b) = data.split_at_mut(pos + half);
                                for i in 0..half {
                                    for (xc, yc) in a[pos + i].iter_mut().zip(b[i].iter_mut()) {
                                        let xp = xc.as_mut_ptr().cast::<__m256i>();
                                        let yp = yc.as_mut_ptr().cast::<__m256i>();
                                        let x_lo = _mm256_loadu_si256(xp);
                                        let x_hi = _mm256_loadu_si256(xp.add(1));
                                        let y_lo = _mm256_loadu_si256(yp);
                                        let y_hi = _mm256_loadu_si256(yp.add(1));
                                        let y_lo = _mm256_xor_si256(y_lo, x_lo);
                                        let y_hi = _mm256_xor_si256(y_hi, x_hi);
                                        let (x_lo, x_hi) = $muladd(x_lo, x_hi, y_lo, y_hi, mat);
                                        _mm256_storeu_si256(xp, x_lo);
                                        _mm256_storeu_si256(xp.add(1), x_hi);
                                        _mm256_storeu_si256(yp, y_lo);
                                        _mm256_storeu_si256(yp.add(1), y_hi);
                                    }
                                }
                            }
                        } else {
                            ifft_rec_even(
                                tables,
                                exp,
                                skew,
                                data,
                                pos,
                                size,
                                truncated_size,
                                skew_delta,
                            );
                        }
                    }
                }
            }
        };
    }

    define_gfni_fft_kernels!(avx2_gfni, "avx2,gfni", muladd_256);
    define_gfni_fft_kernels!(avx512vl_gfni, "avx512f,avx512vl,gfni", muladd_256_vl);

    // -----------------------------------------------------------------------
    // AVX2 FWHT mod 65535
    // -----------------------------------------------------------------------

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn add_mod_avx2(a: __m256i, b: __m256i, ones: __m256i) -> __m256i {
        let s = _mm256_add_epi16(a, b);
        let sat = _mm256_adds_epu16(a, b);
        let no_carry = _mm256_cmpeq_epi16(s, sat);
        _mm256_add_epi16(_mm256_add_epi16(s, ones), no_carry)
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn sub_mod_avx2(a: __m256i, b: __m256i, ones: __m256i) -> __m256i {
        let d = _mm256_sub_epi16(a, b);
        let sat = _mm256_subs_epu16(a, b);
        let no_borrow = _mm256_cmpeq_epi16(d, sat);
        _mm256_sub_epi16(_mm256_sub_epi16(d, ones), no_borrow)
    }

    /// AVX2-accelerated in-place `M`-point FWHT mod 65535 (`M` power of two >= 2).
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn fwht_avx2(data: &mut [GfElement]) {
        let len = data.len();
        debug_assert!(len.is_power_of_two() && len >= 2);
        let mut dist = 1usize;
        let mut dist4 = 4usize;
        while dist4 <= len && dist < 16 {
            for r in (0..len).step_by(dist4) {
                for off in r..r + dist {
                    let a0 = data[off];
                    let a1 = data[off + dist];
                    let a2 = data[off + dist * 2];
                    let a3 = data[off + dist * 3];
                    let s0 = add_mod(a0, a1);
                    let d0 = sub_mod(a0, a1);
                    let s1 = add_mod(a2, a3);
                    let d1 = sub_mod(a2, a3);
                    data[off] = add_mod(s0, s1);
                    data[off + dist] = add_mod(d0, d1);
                    data[off + dist * 2] = sub_mod(s0, s1);
                    data[off + dist * 3] = sub_mod(d0, d1);
                }
            }
            dist = dist4;
            dist4 <<= 2;
        }
        unsafe {
            let ones = _mm256_set1_epi16(1);
            let base = data.as_mut_ptr();
            while dist4 <= len {
                for r in (0..len).step_by(dist4) {
                    let mut off = r;
                    let end = r + dist;
                    while off < end {
                        let p0 = base.add(off).cast::<__m256i>();
                        let p1 = base.add(off + dist).cast::<__m256i>();
                        let p2 = base.add(off + dist * 2).cast::<__m256i>();
                        let p3 = base.add(off + dist * 3).cast::<__m256i>();

                        let a0 = _mm256_loadu_si256(p0);
                        let a1 = _mm256_loadu_si256(p1);
                        let a2 = _mm256_loadu_si256(p2);
                        let a3 = _mm256_loadu_si256(p3);

                        let s0 = add_mod_avx2(a0, a1, ones);
                        let d0 = sub_mod_avx2(a0, a1, ones);
                        let s1 = add_mod_avx2(a2, a3, ones);
                        let d1 = sub_mod_avx2(a2, a3, ones);

                        _mm256_storeu_si256(p0, add_mod_avx2(s0, s1, ones));
                        _mm256_storeu_si256(p1, add_mod_avx2(d0, d1, ones));
                        _mm256_storeu_si256(p2, sub_mod_avx2(s0, s1, ones));
                        _mm256_storeu_si256(p3, sub_mod_avx2(d0, d1, ones));
                        off += 16;
                    }
                }
                dist = dist4;
                dist4 <<= 2;
            }
            if dist < len {
                if dist >= 16 {
                    let mut off = 0usize;
                    while off < dist {
                        let p0 = base.add(off).cast::<__m256i>();
                        let p1 = base.add(off + dist).cast::<__m256i>();
                        let a = _mm256_loadu_si256(p0);
                        let b = _mm256_loadu_si256(p1);
                        _mm256_storeu_si256(p0, add_mod_avx2(a, b, ones));
                        _mm256_storeu_si256(p1, sub_mod_avx2(a, b, ones));
                        off += 16;
                    }
                } else {
                    for off in 0..dist {
                        let a = data[off];
                        let b = data[off + dist];
                        data[off] = add_mod(a, b);
                        data[off + dist] = sub_mod(a, b);
                    }
                }
            }
        }
    }

    /// Full 65,536-point `eval_poly` using AVX2 FWHT (used by LowRateDecoder).
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn eval_poly_full_avx2(erasures: &mut [GfElement; GF_ORDER]) {
        let log_walsh = tables::get_log_walsh();
        unsafe {
            fwht_avx2(erasures);
        }
        for (e, &factor) in erasures.iter_mut().zip(log_walsh.iter()) {
            let product = u32::from(*e) * u32::from(factor);
            *e = add_mod(product as GfElement, (product >> 16) as GfElement);
        }
        unsafe {
            fwht_avx2(erasures);
        }
    }
}

/// Fast runtime-dispatched [`Engine`] used for fallback / LowRate paths.
pub(super) struct FastGf16Engine(Backend);

enum Backend {
    #[cfg(target_arch = "x86_64")]
    Avx512VlGfni {
        tables: &'static x86::GfniTables,
        exp: &'static tables::Exp,
        skew: &'static tables::Skew,
    },
    #[cfg(target_arch = "x86_64")]
    Avx2Gfni {
        tables: &'static x86::GfniTables,
        exp: &'static tables::Exp,
        skew: &'static tables::Skew,
    },
    Fallback(DefaultEngine),
}

impl FastGf16Engine {
    pub(super) fn new() -> Self {
        #[cfg(target_arch = "x86_64")]
        {
            if is_x86_feature_detected!("avx512f")
                && is_x86_feature_detected!("avx512vl")
                && is_x86_feature_detected!("gfni")
            {
                return Self(Backend::Avx512VlGfni {
                    tables: x86::gfni_tables(),
                    exp: &tables::get_exp_log().exp,
                    skew: tables::get_skew(),
                });
            }
            if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("gfni") {
                return Self(Backend::Avx2Gfni {
                    tables: x86::gfni_tables(),
                    exp: &tables::get_exp_log().exp,
                    skew: tables::get_skew(),
                });
            }
        }
        Self(Backend::Fallback(DefaultEngine::new()))
    }
}

impl Engine for FastGf16Engine {
    fn fft(
        &self,
        data: &mut ShardsRefMut,
        pos: usize,
        size: usize,
        truncated_size: usize,
        skew_delta: usize,
    ) {
        match &self.0 {
            #[cfg(target_arch = "x86_64")]
            Backend::Avx512VlGfni { tables, exp, skew } => unsafe {
                x86::avx512vl_gfni::fft(
                    tables,
                    exp,
                    skew,
                    data,
                    pos,
                    size,
                    truncated_size,
                    skew_delta,
                );
            },
            #[cfg(target_arch = "x86_64")]
            Backend::Avx2Gfni { tables, exp, skew } => unsafe {
                x86::avx2_gfni::fft(
                    tables,
                    exp,
                    skew,
                    data,
                    pos,
                    size,
                    truncated_size,
                    skew_delta,
                );
            },
            Backend::Fallback(engine) => engine.fft(data, pos, size, truncated_size, skew_delta),
        }
    }

    fn ifft(
        &self,
        data: &mut ShardsRefMut,
        pos: usize,
        size: usize,
        truncated_size: usize,
        skew_delta: usize,
    ) {
        match &self.0 {
            #[cfg(target_arch = "x86_64")]
            Backend::Avx512VlGfni { tables, exp, skew } => unsafe {
                x86::avx512vl_gfni::ifft(
                    tables,
                    exp,
                    skew,
                    data,
                    pos,
                    size,
                    truncated_size,
                    skew_delta,
                );
            },
            #[cfg(target_arch = "x86_64")]
            Backend::Avx2Gfni { tables, exp, skew } => unsafe {
                x86::avx2_gfni::ifft(
                    tables,
                    exp,
                    skew,
                    data,
                    pos,
                    size,
                    truncated_size,
                    skew_delta,
                );
            },
            Backend::Fallback(engine) => engine.ifft(data, pos, size, truncated_size, skew_delta),
        }
    }

    fn mul(&self, x: &mut [[u8; 64]], log_m: GfElement) {
        match &self.0 {
            #[cfg(target_arch = "x86_64")]
            Backend::Avx512VlGfni { tables, exp, .. } | Backend::Avx2Gfni { tables, exp, .. } => unsafe {
                x86::mul_avx2_gfni(tables, exp, x, log_m);
            },
            Backend::Fallback(engine) => engine.mul(x, log_m),
        }
    }

    fn eval_poly(erasures: &mut [GfElement; GF_ORDER], truncated_size: usize) {
        if truncated_size == 0 {
            return;
        }
        if truncated_size == 1 {
            erasures[0] = 0;
            return;
        }
        let m = truncated_size.next_power_of_two();
        if m < GF_ORDER {
            eval_poly_folded(&mut erasures[..m]);
            return;
        }
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 support verified above.
            unsafe {
                x86::eval_poly_full_avx2(erasures);
            }
            return;
        }
        utils::eval_poly(erasures, truncated_size);
    }
}

/// Reusable state for [`super::Gf16Decoder`]: uses the L2-resident strip-tiled GFNI HighRate
/// pipeline on x86_64 GFNI CPUs and [`DefaultRateDecoder<FastGf16Engine>`] elsewhere.
#[derive(Default)]
pub(super) struct FastGf16DecoderState {
    fallback: Option<DefaultRateDecoder<FastGf16Engine>>,
    #[cfg(target_arch = "x86_64")]
    tiled: x86::TiledScratch,
    #[cfg(target_arch = "x86_64")]
    rec_present: Vec<bool>,
    #[cfg(target_arch = "x86_64")]
    rec_map: Vec<usize>,
}

impl FastGf16DecoderState {
    #[cfg(target_arch = "x86_64")]
    fn can_use_tiled_high_rate(data_shards: usize, parity_shards: usize) -> bool {
        if parity_shards == 0 || data_shards == 0 || parity_shards > data_shards {
            return false;
        }
        let chunk_size = parity_shards.next_power_of_two();
        let original_end = chunk_size.saturating_add(data_shards);
        let work_count = original_end.next_power_of_two();
        (2..GF_ORDER).contains(&work_count)
    }

    pub(super) fn reconstruct_slices(
        &mut self,
        parity_count: usize,
        data: &mut [&mut [u8]],
        have: &[bool],
        recovery: &[(usize, &[u8])],
    ) -> Result<(), FecError> {
        let shard_bytes = data[0].len();
        #[cfg(target_arch = "x86_64")]
        if Self::can_use_tiled_high_rate(data.len(), parity_count) {
            let has_avx512_gfni =
                is_x86_feature_detected!("avx512f") && is_x86_feature_detected!("gfni");
            let has_avx2_gfni = !has_avx512_gfni
                && is_x86_feature_detected!("avx2")
                && is_x86_feature_detected!("gfni");
            if has_avx512_gfni || has_avx2_gfni {
                self.rec_present.clear();
                self.rec_present.resize(parity_count, false);
                self.rec_map.clear();
                self.rec_map.resize(parity_count, 0);
                for (pos, &(idx, _)) in recovery.iter().enumerate() {
                    if self.rec_present[idx] {
                        return Err(FecError::BadShards);
                    }
                    self.rec_present[idx] = true;
                    self.rec_map[idx] = pos;
                }
                let tables = x86::gfni_tables();
                let exp = &tables::get_exp_log().exp;
                let skew = tables::get_skew();
                let data_ptr = data.as_mut_ptr();
                let data_len = data.len();
                // SAFETY: `get_orig` only reads indices with `have[i] == true`, and `write_orig`
                // only writes indices with `have[i] == false`, so reads and writes are strictly
                // disjoint across `data[..data_len]`.
                let get_orig = |i: usize| -> &[u8] {
                    debug_assert!(i < data_len && have[i]);
                    unsafe { &*data_ptr.add(i) }
                };
                let write_orig = |i: usize, f: &mut dyn FnMut(&mut [u8])| {
                    debug_assert!(i < data_len && !have[i]);
                    let shard: &mut [u8] = unsafe { &mut *data_ptr.add(i) };
                    f(shard);
                };
                let rec_map = &self.rec_map;
                let get_rec = |j: usize| -> &[u8] { recovery[rec_map[j]].1 };
                if has_avx512_gfni {
                    unsafe {
                        x86::decode_high_rate_avx512_gfni(
                            tables,
                            exp,
                            skew,
                            &mut self.tiled,
                            parity_count,
                            shard_bytes,
                            have,
                            get_orig,
                            write_orig,
                            &self.rec_present,
                            get_rec,
                        );
                    }
                } else {
                    unsafe {
                        x86::decode_high_rate_avx2_gfni(
                            tables,
                            exp,
                            skew,
                            &mut self.tiled,
                            parity_count,
                            shard_bytes,
                            have,
                            get_orig,
                            write_orig,
                            &self.rec_present,
                            get_rec,
                        );
                    }
                }
                return Ok(());
            }
        }

        let failed = |_| FecError::BadShards;
        let decoder = match self.fallback.as_mut() {
            Some(decoder) => {
                decoder
                    .reset(data.len(), parity_count, shard_bytes)
                    .map_err(failed)?;
                decoder
            }
            None => self.fallback.insert(
                DefaultRateDecoder::new(
                    data.len(),
                    parity_count,
                    shard_bytes,
                    FastGf16Engine::new(),
                    None,
                )
                .map_err(failed)?,
            ),
        };
        for (index, shard) in data.iter().enumerate().filter(|&(index, _)| have[index]) {
            decoder
                .add_original_shard(index, &**shard)
                .map_err(failed)?;
        }
        for &(index, bytes) in recovery {
            decoder.add_recovery_shard(index, bytes).map_err(failed)?;
        }
        let restored = decoder.decode().map_err(|_| FecError::TooFewShards)?;
        for (index, shard) in data
            .iter_mut()
            .enumerate()
            .filter(|(index, _)| !have[*index])
        {
            shard.copy_from_slice(
                restored
                    .restored_original(index)
                    .ok_or(FecError::TooFewShards)?,
            );
        }
        Ok(())
    }

    pub(super) fn reconstruct_flat(
        &mut self,
        shard_bytes: usize,
        data: &mut [u8],
        have: &[bool],
        parity: &[u8],
        parity_have: &[bool],
    ) -> Result<(), FecError> {
        let data_shards = have.len();
        let parity_shards = parity_have.len();
        #[cfg(target_arch = "x86_64")]
        if Self::can_use_tiled_high_rate(data_shards, parity_shards) {
            let has_avx512_gfni =
                is_x86_feature_detected!("avx512f") && is_x86_feature_detected!("gfni");
            let has_avx2_gfni = !has_avx512_gfni
                && is_x86_feature_detected!("avx2")
                && is_x86_feature_detected!("gfni");
            if has_avx512_gfni || has_avx2_gfni {
                let tables = x86::gfni_tables();
                let exp = &tables::get_exp_log().exp;
                let skew = tables::get_skew();
                let data_ptr = data.as_mut_ptr();
                // SAFETY: `get_orig` reads only slots with `have[i] == true`, and `write_orig`
                // writes only slots with `have[i] == false` in `data[..data_shards * shard_bytes]`.
                let get_orig = |i: usize| -> &[u8] {
                    debug_assert!(i < data_shards && have[i]);
                    unsafe {
                        std::slice::from_raw_parts(data_ptr.add(i * shard_bytes), shard_bytes)
                    }
                };
                let write_orig = |i: usize, f: &mut dyn FnMut(&mut [u8])| {
                    debug_assert!(i < data_shards && !have[i]);
                    let shard = unsafe {
                        std::slice::from_raw_parts_mut(data_ptr.add(i * shard_bytes), shard_bytes)
                    };
                    f(shard);
                };
                let get_rec =
                    |j: usize| -> &[u8] { &parity[j * shard_bytes..(j + 1) * shard_bytes] };
                if has_avx512_gfni {
                    unsafe {
                        x86::decode_high_rate_avx512_gfni(
                            tables,
                            exp,
                            skew,
                            &mut self.tiled,
                            parity_shards,
                            shard_bytes,
                            have,
                            get_orig,
                            write_orig,
                            parity_have,
                            get_rec,
                        );
                    }
                } else {
                    unsafe {
                        x86::decode_high_rate_avx2_gfni(
                            tables,
                            exp,
                            skew,
                            &mut self.tiled,
                            parity_shards,
                            shard_bytes,
                            have,
                            get_orig,
                            write_orig,
                            parity_have,
                            get_rec,
                        );
                    }
                }
                return Ok(());
            }
        }

        let failed = |_| FecError::BadShards;
        let decoder = match self.fallback.as_mut() {
            Some(decoder) => {
                decoder
                    .reset(data_shards, parity_shards, shard_bytes)
                    .map_err(failed)?;
                decoder
            }
            None => self.fallback.insert(
                DefaultRateDecoder::new(
                    data_shards,
                    parity_shards,
                    shard_bytes,
                    FastGf16Engine::new(),
                    None,
                )
                .map_err(failed)?,
            ),
        };
        for (index, shard) in data.chunks_exact(shard_bytes).enumerate() {
            if have[index] {
                decoder.add_original_shard(index, shard).map_err(failed)?;
            }
        }
        for (index, shard) in parity.chunks_exact(shard_bytes).enumerate() {
            if parity_have[index] {
                decoder.add_recovery_shard(index, shard).map_err(failed)?;
            }
        }
        let restored = decoder.decode().map_err(|_| FecError::TooFewShards)?;
        for (index, shard) in data.chunks_exact_mut(shard_bytes).enumerate() {
            if !have[index] {
                shard.copy_from_slice(
                    restored
                        .restored_original(index)
                        .ok_or(FecError::TooFewShards)?,
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reed_solomon_simd::ReedSolomonEncoder;
    use reed_solomon_simd::engine::GF_MODULUS;

    fn mod_65535(v: GfElement) -> GfElement {
        if v == GF_MODULUS { 0 } else { v }
    }

    #[test]
    fn folded_eval_poly_matches_reference_across_all_sizes() {
        let sizes = [
            1, 2, 3, 4, 7, 8, 15, 16, 31, 32, 63, 64, 127, 128, 255, 256, 511, 512, 912, 1024,
            2047, 4096, 8193, 16384, 32768, GF_ORDER,
        ];
        for &trunc in &sizes {
            let mut fast = [0u16; GF_ORDER];
            let mut state = (trunc as u32).wrapping_mul(0x9E37_79B9) ^ 0x1234_5678;
            for slot in &mut fast[..trunc] {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                *slot = ((state >> 29) == 0) as u16;
            }
            let mut reference = fast;
            FastGf16Engine::eval_poly(&mut fast, trunc);
            utils::eval_poly(&mut reference, trunc);
            for i in 0..trunc {
                assert_eq!(
                    mod_65535(fast[i]),
                    mod_65535(reference[i]),
                    "mismatch at trunc={trunc}, i={i}: fast={} ref={}",
                    fast[i],
                    reference[i]
                );
            }
        }
    }

    #[test]
    fn engine_mul_fft_ifft_bit_exact_with_default_engine() {
        let fast = FastGf16Engine::new();
        let reference = DefaultEngine::new();

        for &log_m in &[0u16, 1, 2, 7, 255, 1024, 12345, 32768, 65534, GF_MODULUS] {
            let mut a = [[0u8; 64]; 5];
            for (c, chunk) in a.iter_mut().enumerate() {
                for (b, byte) in chunk.iter_mut().enumerate() {
                    *byte = ((c * 73 + b * 29 + usize::from(log_m)) & 0xFF) as u8;
                }
            }
            let mut b = a;
            fast.mul(&mut a, log_m);
            reference.mul(&mut b, log_m);
            assert_eq!(a, b, "mul mismatch for log_m={log_m}");
        }

        let cases = [
            (2, 2, 0),
            (4, 3, 0),
            (8, 5, 8),
            (16, 12, 0),
            (32, 25, 32),
            (64, 50, 0),
            (128, 114, 0),
            (256, 200, 256),
            (512, 410, 0),
            (1024, 912, 0),
        ];
        for (size, trunc, skew_delta) in cases {
            let shard_len_64 = 3;
            let mut buf_a = vec![[0u8; 64]; size * shard_len_64];
            for s in 0..trunc {
                for c in 0..shard_len_64 {
                    for (k, byte) in buf_a[s * shard_len_64 + c].iter_mut().enumerate() {
                        *byte = ((s * 131 + c * 41 + k * 17 + skew_delta) & 0xFF) as u8;
                    }
                }
            }
            let mut buf_b = buf_a.clone();
            {
                let mut sa = ShardsRefMut::new(size, shard_len_64, &mut buf_a);
                let mut sb = ShardsRefMut::new(size, shard_len_64, &mut buf_b);
                fast.ifft(&mut sa, 0, size, trunc, skew_delta);
                reference.ifft(&mut sb, 0, size, trunc, skew_delta);
            }
            assert_eq!(buf_a, buf_b, "ifft mismatch for size={size}");
            {
                let mut sa = ShardsRefMut::new(size, shard_len_64, &mut buf_a);
                let mut sb = ShardsRefMut::new(size, shard_len_64, &mut buf_b);
                fast.fft(&mut sa, 0, size, trunc, skew_delta);
                reference.fft(&mut sb, 0, size, trunc, skew_delta);
            }
            assert_eq!(
                &buf_a[..trunc * shard_len_64],
                &buf_b[..trunc * shard_len_64],
                "fft mismatch for size={size}"
            );
        }
    }

    #[test]
    fn strip_tiled_high_rate_matches_reference_all_shard_lengths() {
        // Test even/odd chunk counts, tails across 64/128/256-byte strip boundaries, sparse 1-loss
        // (exercises FFT subtree pruning), and odd/even work_count down to work_count = 2.
        let shapes = [
            (1, 1, 2),
            (2, 2, 64),
            (3, 2, 2),
            (5, 3, 62),
            (10, 4, 64),
            (17, 5, 66),
            (33, 9, 128),
            (65, 16, 190),
            (80, 12, 254),
            (80, 12, 256),
            (80, 12, 258),
            (95, 19, 510),
            (95, 19, 1392),
            (130, 30, 1408),
            (400, 80, 1390),
        ];
        let mut state = FastGf16DecoderState::default();
        for (orig, rec, shard_bytes) in shapes {
            let mut encoder = ReedSolomonEncoder::new(orig, rec, shard_bytes).unwrap();
            let mut original = vec![0u8; orig * shard_bytes];
            for (i, b) in original.iter_mut().enumerate() {
                *b = ((i * 37) ^ (i >> 5) ^ orig) as u8;
            }
            for s in original.chunks_exact(shard_bytes) {
                encoder.add_original_shard(s).unwrap();
            }
            let result = encoder.encode().unwrap();
            let mut parity = Vec::with_capacity(rec * shard_bytes);
            for p in result.recovery_iter() {
                parity.extend_from_slice(p);
            }

            // Pattern 1: dense loss up to parity limit
            let mut damaged = original.clone();
            let mut have = vec![true; orig];
            let mut missing = 0;
            for i in 0..orig {
                if missing < rec && (i % 3 == 0 || i + 1 == orig) {
                    have[i] = false;
                    damaged[i * shard_bytes..(i + 1) * shard_bytes].fill(0xEE);
                    missing += 1;
                }
            }
            let mut parity_have = vec![false; rec];
            for p in parity_have.iter_mut().take(missing) {
                *p = true;
            }
            state
                .reconstruct_flat(shard_bytes, &mut damaged, &have, &parity, &parity_have)
                .unwrap();
            assert_eq!(
                damaged, original,
                "flat strip-tiled dense mismatch for ({orig}, {rec}, {shard_bytes})"
            );

            // Pattern 2: single missing shard (exercises aggressive FFT leaf/subtree pruning)
            let mut damaged_sparse = original.clone();
            let mut have_sparse = vec![true; orig];
            let victim = orig / 2;
            have_sparse[victim] = false;
            damaged_sparse[victim * shard_bytes..(victim + 1) * shard_bytes].fill(0xAA);
            let mut parity_sparse = vec![false; rec];
            parity_sparse[rec - 1] = true;
            state
                .reconstruct_flat(
                    shard_bytes,
                    &mut damaged_sparse,
                    &have_sparse,
                    &parity,
                    &parity_sparse,
                )
                .unwrap();
            assert_eq!(
                damaged_sparse, original,
                "flat strip-tiled sparse mismatch for ({orig}, {rec}, {shard_bytes})"
            );

            // Also explicitly test the 256-bit AVX2+GFNI strip-tiled kernel on AVX-512 hosts
            // where the dispatcher picks the 512-bit kernel by default.
            #[cfg(target_arch = "x86_64")]
            if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("gfni") {
                let mut damaged_256 = original.clone();
                for (i, &present) in have.iter().enumerate() {
                    if !present {
                        damaged_256[i * shard_bytes..(i + 1) * shard_bytes].fill(0x55);
                    }
                }
                let tables = x86::gfni_tables();
                let exp = &tables::get_exp_log().exp;
                let skew = tables::get_skew();
                let data_ptr = damaged_256.as_mut_ptr();
                let get_orig = |i: usize| -> &[u8] {
                    unsafe {
                        std::slice::from_raw_parts(data_ptr.add(i * shard_bytes), shard_bytes)
                    }
                };
                let write_orig = |i: usize, f: &mut dyn FnMut(&mut [u8])| {
                    let shard = unsafe {
                        std::slice::from_raw_parts_mut(data_ptr.add(i * shard_bytes), shard_bytes)
                    };
                    f(shard);
                };
                let get_rec =
                    |j: usize| -> &[u8] { &parity[j * shard_bytes..(j + 1) * shard_bytes] };
                unsafe {
                    x86::decode_high_rate_avx2_gfni(
                        tables,
                        exp,
                        skew,
                        &mut state.tiled,
                        rec,
                        shard_bytes,
                        &have,
                        get_orig,
                        write_orig,
                        &parity_have,
                        get_rec,
                    );
                }
                assert_eq!(
                    damaged_256, original,
                    "avx2 strip-tiled dense mismatch for ({orig}, {rec}, {shard_bytes})"
                );
            }
        }
    }
}
