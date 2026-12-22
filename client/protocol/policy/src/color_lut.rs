//! Shared policy, Adobe `.cube` 1.0 parser, `NJLUT1` binary asset codec, and per-display
//! assignment store for Nightjar's client-side 3D LUT color calibration (`nightjar#356`).
//!
//! Pure logic: no filesystem I/O and no clock. Shared by Nightjar Desktop directly and by
//! Nightjar Android via `protocol/android/src/color_lut.rs`.
//!
//! Core color-pipeline contract:
//! - Adobe `.cube` entries are stored in R-fastest order (`index = (b * N + g) * N + r`), which
//!   maps directly to a 3D GPU texture `(x = R, y = G, z = B)` using hardware trilinear filtering
//!   and half-texel inset coordinates (`norm * ((N - 1) / N) + 0.5 / N`).
//! - Samples are encoded as IEEE-754 binary16 `RGBA16F` (alpha = `1.0` = `0x3C00`), preserving
//!   negative and `> 1.0` entries during storage and interpolation. Clamping to `[0, 1]` happens
//!   only at the final output stage where the presentation surface requires it.
//! - Each display has independent SDR and HDR10 (PQ) slots keyed by normalized [`DisplayMatcher`]
//!   identity, with foldable fallback (`builtin:<w>x<h>` -> `builtin`) on lookup and strictly
//!   exact-key removal so removing a panel-specific slot never disturbs `builtin` or the opposite
//!   dynamic-range slot.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::display_profile::DisplayMatcher;

/// Minimum supported 3D LUT grid size along each axis (`2x2x2`).
pub const MIN_LUT_SIZE: u32 = 2;
/// Maximum supported 3D LUT grid size along each axis (`65x65x65`).
pub const MAX_LUT_SIZE: u32 = 65;
/// Hard byte cap when reading an Adobe `.cube` file (16 MiB).
pub const MAX_CUBE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum accepted byte length for a single `.cube` text line.
pub const MAX_LINE_BYTES: usize = 4096;
/// Maximum character length of a sanitized LUT label / title.
pub const MAX_LABEL_CHARS: usize = 120;
/// Minimum accepted domain span (`domain_max[c] - domain_min[c]`) in `f32` so reciprocal scaling
/// is strictly finite without silent shader clamping.
pub const MIN_DOMAIN_SPAN: f32 = 1e-5;
/// Maximum finite magnitude representable in IEEE-754 binary16.
pub const F16_MAX_FINITE: f64 = 65_504.0;
/// Fixed magic bytes for Nightjar's authoritative binary 3D LUT asset format.
pub const NJLUT_MAGIC: &[u8; 6] = b"NJLUT1";
/// Current `NJLUT1` binary format version.
pub const NJLUT_VERSION: u16 = 1;
/// Byte length of the `NJLUT1` header (`magic[6] + ver[2] + size[4] + min[12] + max[12] + crc[4]`).
pub const NJLUT_HEADER_BYTES: usize = 40;
/// IEEE-754 binary16 encoding of `1.0`, stored in the alpha channel of every `RGBA16F` texel.
pub const NJLUT_ALPHA_ONE_F16: u16 = 0x3C00;
/// Current JSON schema version of [`ColorLutStore`].
pub const STORE_VERSION: u32 = 1;
/// Exact length of a canonical lowercase-hex `file_id` (`[0-9a-f]{32}`).
pub const FILE_ID_LEN: usize = 32;

// SMPTE ST 2084 constants (single precision matching GPU shaders).
const PQ_M1: f32 = 2610.0 / 16384.0;
const PQ_M2: f32 = (2523.0 / 4096.0) * 128.0;
const PQ_C1: f32 = 3424.0 / 4096.0;
const PQ_C2: f32 = (2413.0 / 4096.0) * 32.0;
const PQ_C3: f32 = (2392.0 / 4096.0) * 32.0;

// Rec.709 / sRGB <-> Rec.2020 linear primary matrices (ITU-R BT.2087, matching pq_present.hlsl
// and scanout_present.hlsl).
const BT709_TO_BT2020: [[f32; 3]; 3] = [
    [0.627_404, 0.329_283, 0.043_313],
    [0.069_097, 0.919_540, 0.011_362],
    [0.016_391, 0.088_013, 0.895_595],
];

const BT2020_TO_BT709: [[f32; 3]; 3] = [
    [1.660_491, -0.587_641, -0.072_850],
    [-0.124_550, 1.132_9, -0.008_349],
    [-0.018_151, -0.100_579, 1.118_73],
];

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0u32;
    while i < 256 {
        let mut crc = i;
        let mut bit = 0;
        while bit < 8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i as usize] = crc;
        i += 1;
    }
    table
};

/// Standard IEEE 802.3 CRC-32 checksum over two contiguous slices (`header` followed by `payload`).
#[must_use]
pub fn crc32_ieee(a: &[u8], b: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in a.iter().chain(b.iter()) {
        let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

/// True when `bits` encodes a finite IEEE-754 binary16 value (not `NaN` or `±Inf`).
#[must_use]
pub const fn f16_is_finite(bits: u16) -> bool {
    (bits & 0x7C00) != 0x7C00
}

/// Converts a finite `f32` to IEEE-754 binary16 with round-to-nearest-even.
///
/// Returns `None` for `NaN`, `±Inf`, or magnitudes that overflow finite binary16 (`|v| > 65504.0`).
#[must_use]
pub fn f32_to_f16(v: f32) -> Option<u16> {
    if !v.is_finite() || f64::from(v.abs()) > F16_MAX_FINITE {
        return None;
    }
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let abs_bits = bits & 0x7FFF_FFFF;
    let exp = ((abs_bits >> 23) & 0xFF) as i32 - 127;
    let mant = abs_bits & 0x007F_FFFF;

    if exp > 15 {
        return None;
    }
    if exp >= -14 {
        let lsb = (mant >> 13) & 1;
        let rounded = mant + 0x0000_0FFF + lsb;
        let half_exp = (exp + 15) as u32 + (rounded >> 23);
        if half_exp >= 31 {
            return None;
        }
        let half_mant = (rounded >> 13) & 0x03FF;
        return Some(sign | ((half_exp as u16) << 10) | (half_mant as u16));
    }
    if exp >= -25 {
        let sig = mant | 0x0080_0000;
        let shift = (-1 - exp) as u32;
        let lsb = (sig >> shift) & 1;
        let half = 1u32 << (shift - 1);
        let rem = sig & ((1u32 << shift) - 1);
        let mut sub = sig >> shift;
        if rem > half || (rem == half && lsb != 0) {
            sub += 1;
        }
        return Some(sign | (sub as u16));
    }
    Some(sign)
}

/// Converts an IEEE-754 binary16 bit pattern to `f32`.
#[must_use]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1F);
    let mant = u32::from(bits & 0x03FF);

    if exp == 0 {
        if mant == 0 {
            return f32::from_bits(sign);
        }
        let mut m = mant;
        let mut e = 127u32 - 14;
        while (m & 0x0400) == 0 {
            m <<= 1;
            e -= 1;
        }
        m &= 0x03FF;
        return f32::from_bits(sign | (e << 23) | (m << 13));
    }
    if exp == 31 {
        return f32::from_bits(sign | 0x7F80_0000 | (mant << 13));
    }
    f32::from_bits(sign | ((exp + (127 - 15)) << 23) | (mant << 13))
}

/// Validates a canonical `file_id`: strictly 32 lowercase ASCII hex characters (`[0-9a-f]{32}`).
#[must_use]
pub fn is_valid_file_id(id: &str) -> bool {
    id.len() == FILE_ID_LEN && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Sanitizes a user-visible LUT title or filename: removes control and bidi override characters,
/// collapses internal whitespace to single spaces, trims, and bounds to [`MAX_LABEL_CHARS`].
#[must_use]
pub fn sanitize_label(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_space = true;
    let mut count = 0usize;
    for ch in raw.chars() {
        let is_bidi = matches!(
            ch,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        );
        if is_bidi {
            continue;
        }
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space && count < MAX_LABEL_CHARS {
                out.push(' ');
                count += 1;
                prev_space = true;
            }
            continue;
        }
        if count >= MAX_LABEL_CHARS {
            break;
        }
        out.push(ch);
        count += 1;
        prev_space = false;
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Validates that `domain_min` and `domain_max` are finite in `f32`, strictly ordered, have at
/// least [`MIN_DOMAIN_SPAN`] width per channel, and produce a finite reciprocal.
#[must_use]
pub fn validate_domain(domain_min: [f32; 3], domain_max: [f32; 3]) -> Option<[f32; 3]> {
    let mut inv_span = [0.0f32; 3];
    for c in 0..3 {
        let lo = domain_min[c];
        let hi = domain_max[c];
        if !lo.is_finite() || !hi.is_finite() {
            return None;
        }
        let span = hi - lo;
        if !span.is_finite() || span < MIN_DOMAIN_SPAN {
            return None;
        }
        let inv = 1.0f32 / span;
        if !inv.is_finite() {
            return None;
        }
        inv_span[c] = inv;
    }
    Some(inv_span)
}

/// Exact payload byte count (`8 * size^3`) for a valid 3D LUT size, or `None` if out of bounds.
#[must_use]
pub fn rgba16f_payload_len(size: u32) -> Option<usize> {
    if !(MIN_LUT_SIZE..=MAX_LUT_SIZE).contains(&size) {
        return None;
    }
    let n = usize::try_from(size).ok()?;
    n.checked_mul(n)?.checked_mul(n)?.checked_mul(8)
}

/// Structured error returned when parsing an Adobe `.cube` file fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CubeError {
    FileTooLarge {
        bytes: usize,
        max: usize,
    },
    InvalidUtf8,
    LineTooLong {
        line: usize,
    },
    OneDimensionalNotSupported {
        line: usize,
    },
    DuplicateDirective {
        line: usize,
        directive: String,
    },
    ConflictingDomain {
        line: usize,
    },
    HeaderAfterData {
        line: usize,
    },
    UnknownDirective {
        line: usize,
        directive: String,
    },
    InvalidDirectiveArgs {
        line: usize,
        directive: String,
    },
    InvalidSize {
        line: usize,
    },
    MissingSizeBeforeData {
        line: usize,
    },
    MissingSize,
    InvalidDomain {
        line: Option<usize>,
    },
    MalformedRow {
        line: usize,
    },
    InvalidSample {
        line: usize,
    },
    TooManyRows {
        line: usize,
        expected: usize,
    },
    RowCountMismatch {
        line: usize,
        expected: usize,
        actual: usize,
    },
}

impl fmt::Display for CubeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FileTooLarge { max, .. } => {
                write!(f, "LUT file exceeds the {} MiB limit", max / (1024 * 1024))
            }
            Self::InvalidUtf8 => write!(f, "LUT file is not valid UTF-8 text"),
            Self::LineTooLong { line } => write!(f, "Line {line} is too long"),
            Self::OneDimensionalNotSupported { line } => write!(
                f,
                "1D and shaper+3D LUTs are not supported (line {line}); export a 3D .cube LUT"
            ),
            Self::DuplicateDirective { line, directive } => {
                write!(f, "Duplicate {directive} directive on line {line}")
            }
            Self::ConflictingDomain { line } => write!(
                f,
                "Conflicting domain directive on line {line} (cannot mix LUT_3D_INPUT_RANGE with DOMAIN_MIN/DOMAIN_MAX)"
            ),
            Self::HeaderAfterData { line } => {
                write!(f, "Header directive after LUT data on line {line}")
            }
            Self::UnknownDirective { line, directive } => {
                write!(f, "Unsupported directive '{directive}' on line {line}")
            }
            Self::InvalidDirectiveArgs { line, directive } => {
                write!(f, "Invalid {directive} values on line {line}")
            }
            Self::InvalidSize { line } => write!(
                f,
                "LUT_3D_SIZE on line {line} must be an integer between {MIN_LUT_SIZE} and {MAX_LUT_SIZE}"
            ),
            Self::MissingSizeBeforeData { line } => {
                write!(f, "LUT data found before LUT_3D_SIZE on line {line}")
            }
            Self::MissingSize => write!(f, "Missing LUT_3D_SIZE directive"),
            Self::InvalidDomain { line: Some(line) } => {
                write!(f, "Invalid domain bounds on line {line}")
            }
            Self::InvalidDomain { line: None } => {
                write!(
                    f,
                    "DOMAIN_MAX must exceed DOMAIN_MIN by at least {MIN_DOMAIN_SPAN} on every channel"
                )
            }
            Self::MalformedRow { line } => {
                write!(f, "Expected 3 numeric RGB values on line {line}")
            }
            Self::InvalidSample { line } => {
                write!(f, "Sample on line {line} is not a finite half-float value")
            }
            Self::TooManyRows { line, expected } => {
                write!(f, "Too many LUT rows at line {line} (expected {expected})")
            }
            Self::RowCountMismatch {
                line,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "Expected {expected} LUT rows, found {actual} (ended at line {line})"
                )
            }
        }
    }
}

impl std::error::Error for CubeError {}

/// Structured error returned when decoding an `NJLUT1` binary asset fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NjlutError {
    TooShort,
    InvalidMagic,
    UnsupportedVersion(u16),
    InvalidSize(u32),
    LengthMismatch { expected: usize, actual: usize },
    InvalidDomain,
    ChecksumMismatch,
    InvalidTexel(usize),
}

impl fmt::Display for NjlutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => write!(f, "LUT binary file is truncated"),
            Self::InvalidMagic => write!(f, "LUT binary file has an invalid header"),
            Self::UnsupportedVersion(v) => write!(f, "Unsupported LUT binary version {v}"),
            Self::InvalidSize(n) => write!(f, "Invalid LUT grid size {n}"),
            Self::LengthMismatch { expected, actual } => {
                write!(
                    f,
                    "LUT binary length mismatch (expected {expected}, got {actual})"
                )
            }
            Self::InvalidDomain => write!(f, "LUT binary domain bounds are invalid"),
            Self::ChecksumMismatch => write!(f, "LUT binary checksum mismatch (corrupt file)"),
            Self::InvalidTexel(idx) => {
                write!(f, "LUT binary contains invalid texel at index {idx}")
            }
        }
    }
}

impl std::error::Error for NjlutError {}

/// Parsed and GPU-ready 3D LUT (`RGBA16F`, R-fastest order).
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedLut {
    pub title: Option<String>,
    pub size: u32,
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
    /// Tightly packed little-endian `RGBA16F` texels (`8 * size^3` bytes), alpha = `0x3C00`.
    pub rgba16f: Vec<u8>,
}

impl ParsedLut {
    /// Returns `[1.0 / (domain_max[c] - domain_min[c]); 3]`.
    #[must_use]
    pub fn domain_inv_span(&self) -> [f32; 3] {
        [
            1.0 / (self.domain_max[0] - self.domain_min[0]),
            1.0 / (self.domain_max[1] - self.domain_min[1]),
            1.0 / (self.domain_max[2] - self.domain_min[2]),
        ]
    }

    /// Serializes this LUT into the authoritative `NJLUT1` binary asset format.
    #[must_use]
    pub fn to_njlut_bytes(&self) -> Vec<u8> {
        let mut header = [0u8; NJLUT_HEADER_BYTES];
        header[0..6].copy_from_slice(NJLUT_MAGIC);
        header[6..8].copy_from_slice(&NJLUT_VERSION.to_le_bytes());
        header[8..12].copy_from_slice(&self.size.to_le_bytes());
        for c in 0..3 {
            let lo = 12 + c * 4;
            let hi = 24 + c * 4;
            header[lo..lo + 4].copy_from_slice(&self.domain_min[c].to_le_bytes());
            header[hi..hi + 4].copy_from_slice(&self.domain_max[c].to_le_bytes());
        }
        let crc = crc32_ieee(&header[0..36], &self.rgba16f);
        header[36..40].copy_from_slice(&crc.to_le_bytes());

        let mut out = Vec::with_capacity(NJLUT_HEADER_BYTES + self.rgba16f.len());
        out.extend_from_slice(&header);
        out.extend_from_slice(&self.rgba16f);
        out
    }

    /// Decodes and strictly validates an `NJLUT1` binary asset.
    pub fn from_njlut_bytes(bytes: &[u8]) -> Result<Self, NjlutError> {
        if bytes.len() < NJLUT_HEADER_BYTES {
            return Err(NjlutError::TooShort);
        }
        if &bytes[0..6] != NJLUT_MAGIC {
            return Err(NjlutError::InvalidMagic);
        }
        let version = u16::from_le_bytes([bytes[6], bytes[7]]);
        if version != NJLUT_VERSION {
            return Err(NjlutError::UnsupportedVersion(version));
        }
        let size = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let payload_len = rgba16f_payload_len(size).ok_or(NjlutError::InvalidSize(size))?;
        let expected_len = NJLUT_HEADER_BYTES + payload_len;
        if bytes.len() != expected_len {
            return Err(NjlutError::LengthMismatch {
                expected: expected_len,
                actual: bytes.len(),
            });
        }
        let mut domain_min = [0.0f32; 3];
        let mut domain_max = [0.0f32; 3];
        for c in 0..3 {
            let lo = 12 + c * 4;
            let hi = 24 + c * 4;
            domain_min[c] =
                f32::from_le_bytes([bytes[lo], bytes[lo + 1], bytes[lo + 2], bytes[lo + 3]]);
            domain_max[c] =
                f32::from_le_bytes([bytes[hi], bytes[hi + 1], bytes[hi + 2], bytes[hi + 3]]);
        }
        if validate_domain(domain_min, domain_max).is_none() {
            return Err(NjlutError::InvalidDomain);
        }
        let stored_crc = u32::from_le_bytes([bytes[36], bytes[37], bytes[38], bytes[39]]);
        let payload = &bytes[NJLUT_HEADER_BYTES..];
        let computed_crc = crc32_ieee(&bytes[0..36], payload);
        if stored_crc != computed_crc {
            return Err(NjlutError::ChecksumMismatch);
        }
        for (idx, chunk) in payload.as_chunks::<8>().0.iter().enumerate() {
            let r = u16::from_le_bytes([chunk[0], chunk[1]]);
            let g = u16::from_le_bytes([chunk[2], chunk[3]]);
            let b = u16::from_le_bytes([chunk[4], chunk[5]]);
            let a = u16::from_le_bytes([chunk[6], chunk[7]]);
            if !f16_is_finite(r)
                || !f16_is_finite(g)
                || !f16_is_finite(b)
                || a != NJLUT_ALPHA_ONE_F16
            {
                return Err(NjlutError::InvalidTexel(idx));
            }
        }
        Ok(Self {
            title: None,
            size,
            domain_min,
            domain_max,
            rgba16f: payload.to_vec(),
        })
    }

    /// Reads one texel `(r, g, b)` at integer grid coordinates `(x=R, y=G, z=B)`.
    #[must_use]
    pub fn texel(&self, x: u32, y: u32, z: u32) -> [f32; 3] {
        let n = self.size as usize;
        let idx = ((z as usize * n + y as usize) * n + x as usize) * 8;
        let r = u16::from_le_bytes([self.rgba16f[idx], self.rgba16f[idx + 1]]);
        let g = u16::from_le_bytes([self.rgba16f[idx + 2], self.rgba16f[idx + 3]]);
        let b = u16::from_le_bytes([self.rgba16f[idx + 4], self.rgba16f[idx + 5]]);
        [f16_to_f32(r), f16_to_f32(g), f16_to_f32(b)]
    }

    /// Reference trilinear evaluation matching the GPU shader (`applyLut3D`), preserving negative
    /// and `> 1.0` interpolated outputs without premature entry clamping.
    #[must_use]
    pub fn sample_trilinear(&self, rgb: [f32; 3]) -> [f32; 3] {
        let inv = self.domain_inv_span();
        let max_idx = (self.size - 1) as f32;
        let mut coords = [0.0f32; 3];
        for c in 0..3 {
            let norm = ((rgb[c] - self.domain_min[c]) * inv[c]).clamp(0.0, 1.0);
            coords[c] = norm * max_idx;
        }
        let x0 = (coords[0].floor() as u32).min(self.size - 1);
        let y0 = (coords[1].floor() as u32).min(self.size - 1);
        let z0 = (coords[2].floor() as u32).min(self.size - 1);
        let x1 = (x0 + 1).min(self.size - 1);
        let y1 = (y0 + 1).min(self.size - 1);
        let z1 = (z0 + 1).min(self.size - 1);
        let fx = coords[0] - x0 as f32;
        let fy = coords[1] - y0 as f32;
        let fz = coords[2] - z0 as f32;

        let lerp = |a: [f32; 3], b: [f32; 3], t: f32| -> [f32; 3] {
            [
                a[0] + (b[0] - a[0]) * t,
                a[1] + (b[1] - a[1]) * t,
                a[2] + (b[2] - a[2]) * t,
            ]
        };

        let c000 = self.texel(x0, y0, z0);
        let c100 = self.texel(x1, y0, z0);
        let c010 = self.texel(x0, y1, z0);
        let c110 = self.texel(x1, y1, z0);
        let c001 = self.texel(x0, y0, z1);
        let c101 = self.texel(x1, y0, z1);
        let c011 = self.texel(x0, y1, z1);
        let c111 = self.texel(x1, y1, z1);

        let c00 = lerp(c000, c100, fx);
        let c10 = lerp(c010, c110, fx);
        let c01 = lerp(c001, c101, fx);
        let c11 = lerp(c011, c111, fx);
        let c0 = lerp(c00, c10, fy);
        let c1 = lerp(c01, c11, fy);
        lerp(c0, c1, fz)
    }
}

fn parse_finite_f32(token: &str) -> Option<f32> {
    let v: f64 = token.parse().ok()?;
    if !v.is_finite() {
        return None;
    }
    let f = v as f32;
    f.is_finite().then_some(f)
}

fn parse_f16_sample(token: &str) -> Option<u16> {
    let v: f64 = token.parse().ok()?;
    if !v.is_finite() || v.abs() > F16_MAX_FINITE {
        return None;
    }
    f32_to_f16(v as f32)
}

/// Parses and strictly validates an Adobe `.cube` 1.0 3D LUT file from raw UTF-8 bytes.
pub fn parse_cube_bytes(bytes: &[u8]) -> Result<ParsedLut, CubeError> {
    if bytes.len() > MAX_CUBE_BYTES {
        return Err(CubeError::FileTooLarge {
            bytes: bytes.len(),
            max: MAX_CUBE_BYTES,
        });
    }
    let text = std::str::from_utf8(bytes).map_err(|_| CubeError::InvalidUtf8)?;
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);

    let mut title: Option<String> = None;
    let mut title_seen = false;
    let mut size: Option<u32> = None;
    let mut expected_rows = 0usize;
    let mut domain_min = [0.0f32; 3];
    let mut domain_max = [1.0f32; 3];
    let mut domain_min_seen = false;
    let mut domain_max_seen = false;
    let mut input_range_seen = false;
    let mut domain_line: Option<usize> = None;
    let mut domain_validated = false;
    let mut last_line = 0usize;
    let mut row_count = 0usize;
    let mut rgba16f: Vec<u8> = Vec::new();

    for (idx, raw_line) in text.split('\n').enumerate() {
        let line = idx + 1;
        last_line = line;
        let raw_line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if raw_line.len() > MAX_LINE_BYTES {
            return Err(CubeError::LineTooLong { line });
        }
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let first_token = trimmed.split_ascii_whitespace().next().unwrap_or("");
        let first_byte = first_token.as_bytes()[0];
        let is_non_finite_literal = first_token.eq_ignore_ascii_case("nan")
            || first_token.eq_ignore_ascii_case("inf")
            || first_token.eq_ignore_ascii_case("infinity");
        let is_directive =
            (first_byte.is_ascii_alphabetic() || first_byte == b'_') && !is_non_finite_literal;

        if is_directive {
            if row_count > 0 {
                return Err(CubeError::HeaderAfterData { line });
            }
            let mut parts = trimmed.split_ascii_whitespace();
            let keyword = parts.next().unwrap_or("");
            match keyword {
                "TITLE" => {
                    if title_seen {
                        return Err(CubeError::DuplicateDirective {
                            line,
                            directive: "TITLE".to_owned(),
                        });
                    }
                    title_seen = true;
                    let rest = trimmed["TITLE".len()..].trim();
                    let Some(inner) = rest.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
                    else {
                        return Err(CubeError::InvalidDirectiveArgs {
                            line,
                            directive: "TITLE".to_owned(),
                        });
                    };
                    let clean = sanitize_label(inner);
                    if clean.is_empty() {
                        return Err(CubeError::InvalidDirectiveArgs {
                            line,
                            directive: "TITLE".to_owned(),
                        });
                    }
                    title = Some(clean);
                }
                "LUT_1D_SIZE" | "LUT_1D_INPUT_RANGE" => {
                    return Err(CubeError::OneDimensionalNotSupported { line });
                }
                "LUT_3D_SIZE" => {
                    if size.is_some() {
                        return Err(CubeError::DuplicateDirective {
                            line,
                            directive: "LUT_3D_SIZE".to_owned(),
                        });
                    }
                    let arg = parts.next().ok_or(CubeError::InvalidSize { line })?;
                    if parts.next().is_some() {
                        return Err(CubeError::InvalidSize { line });
                    }
                    let n: u32 = arg.parse().map_err(|_| CubeError::InvalidSize { line })?;
                    let payload_bytes =
                        rgba16f_payload_len(n).ok_or(CubeError::InvalidSize { line })?;
                    size = Some(n);
                    expected_rows = payload_bytes / 8;
                    rgba16f.reserve_exact(payload_bytes);
                }
                "DOMAIN_MIN" => {
                    if domain_min_seen {
                        return Err(CubeError::DuplicateDirective {
                            line,
                            directive: "DOMAIN_MIN".to_owned(),
                        });
                    }
                    if input_range_seen {
                        return Err(CubeError::ConflictingDomain { line });
                    }
                    let vals: Vec<&str> = parts.collect();
                    if vals.len() != 3 {
                        return Err(CubeError::InvalidDirectiveArgs {
                            line,
                            directive: "DOMAIN_MIN".to_owned(),
                        });
                    }
                    for c in 0..3 {
                        domain_min[c] =
                            parse_finite_f32(vals[c]).ok_or(CubeError::InvalidDirectiveArgs {
                                line,
                                directive: "DOMAIN_MIN".to_owned(),
                            })?;
                    }
                    domain_min_seen = true;
                    domain_line = Some(line);
                }
                "DOMAIN_MAX" => {
                    if domain_max_seen {
                        return Err(CubeError::DuplicateDirective {
                            line,
                            directive: "DOMAIN_MAX".to_owned(),
                        });
                    }
                    if input_range_seen {
                        return Err(CubeError::ConflictingDomain { line });
                    }
                    let vals: Vec<&str> = parts.collect();
                    if vals.len() != 3 {
                        return Err(CubeError::InvalidDirectiveArgs {
                            line,
                            directive: "DOMAIN_MAX".to_owned(),
                        });
                    }
                    for c in 0..3 {
                        domain_max[c] =
                            parse_finite_f32(vals[c]).ok_or(CubeError::InvalidDirectiveArgs {
                                line,
                                directive: "DOMAIN_MAX".to_owned(),
                            })?;
                    }
                    domain_max_seen = true;
                    domain_line = Some(line);
                }
                "LUT_3D_INPUT_RANGE" => {
                    if input_range_seen {
                        return Err(CubeError::DuplicateDirective {
                            line,
                            directive: "LUT_3D_INPUT_RANGE".to_owned(),
                        });
                    }
                    if domain_min_seen || domain_max_seen {
                        return Err(CubeError::ConflictingDomain { line });
                    }
                    let vals: Vec<&str> = parts.collect();
                    if vals.len() != 2 {
                        return Err(CubeError::InvalidDirectiveArgs {
                            line,
                            directive: "LUT_3D_INPUT_RANGE".to_owned(),
                        });
                    }
                    let lo = parse_finite_f32(vals[0]).ok_or(CubeError::InvalidDirectiveArgs {
                        line,
                        directive: "LUT_3D_INPUT_RANGE".to_owned(),
                    })?;
                    let hi = parse_finite_f32(vals[1]).ok_or(CubeError::InvalidDirectiveArgs {
                        line,
                        directive: "LUT_3D_INPUT_RANGE".to_owned(),
                    })?;
                    domain_min = [lo; 3];
                    domain_max = [hi; 3];
                    input_range_seen = true;
                    domain_line = Some(line);
                }
                other => {
                    return Err(CubeError::UnknownDirective {
                        line,
                        directive: sanitize_label(other),
                    });
                }
            }
            continue;
        }

        if size.is_none() {
            return Err(CubeError::MissingSizeBeforeData { line });
        }
        if !domain_validated {
            if validate_domain(domain_min, domain_max).is_none() {
                return Err(CubeError::InvalidDomain { line: domain_line });
            }
            domain_validated = true;
        }
        if row_count >= expected_rows {
            return Err(CubeError::TooManyRows {
                line,
                expected: expected_rows,
            });
        }

        let mut parts = trimmed.split_ascii_whitespace();
        let (Some(rs), Some(gs), Some(bs), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(CubeError::MalformedRow { line });
        };

        let r = parse_f16_sample(rs).ok_or(CubeError::InvalidSample { line })?;
        let g = parse_f16_sample(gs).ok_or(CubeError::InvalidSample { line })?;
        let b = parse_f16_sample(bs).ok_or(CubeError::InvalidSample { line })?;
        rgba16f.extend_from_slice(&r.to_le_bytes());
        rgba16f.extend_from_slice(&g.to_le_bytes());
        rgba16f.extend_from_slice(&b.to_le_bytes());
        rgba16f.extend_from_slice(&NJLUT_ALPHA_ONE_F16.to_le_bytes());
        row_count += 1;
    }

    let size = size.ok_or(CubeError::MissingSize)?;
    if validate_domain(domain_min, domain_max).is_none() {
        return Err(CubeError::InvalidDomain { line: domain_line });
    }
    if row_count != expected_rows {
        return Err(CubeError::RowCountMismatch {
            line: last_line.max(1),
            expected: expected_rows,
            actual: row_count,
        });
    }

    Ok(ParsedLut {
        title,
        size,
        domain_min,
        domain_max,
        rgba16f,
    })
}

/// Which dynamic-range slot a 3D LUT belongs to on a display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LutKind {
    Sdr,
    Hdr,
}

impl LutKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sdr => "sdr",
            Self::Hdr => "hdr",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "sdr" => Some(Self::Sdr),
            "hdr" | "hdr10" => Some(Self::Hdr),
            _ => None,
        }
    }
}

/// Effective transfer function of the presented video signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StreamTransfer {
    Sdr,
    Pq,
    Hlg,
    DolbyVision,
}

impl StreamTransfer {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "sdr" => Some(Self::Sdr),
            "pq" | "hdr10" => Some(Self::Pq),
            "hlg" => Some(Self::Hlg),
            "dolby_vision" | "dv" => Some(Self::DolbyVision),
            _ => None,
        }
    }
}

/// Outcome of resolving whether a 3D LUT applies to a display and presented stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveLutDecision {
    /// Apply the returned slot (`Sdr` or `Hdr`).
    Apply(LutKind),
    /// No enabled LUT applies to this display and dynamic range.
    None,
    /// Display has an enabled HDR10 LUT, bypassed because the stream is HLG passthrough.
    BypassHlg,
    /// Display has an enabled HDR10 LUT, bypassed because the stream is Dolby Vision.
    BypassDolbyVision,
}

impl ActiveLutDecision {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Apply(LutKind::Sdr) => "apply_sdr",
            Self::Apply(LutKind::Hdr) => "apply_hdr",
            Self::None => "none",
            Self::BypassHlg => "bypass_hlg",
            Self::BypassDolbyVision => "bypass_dolby_vision",
        }
    }
}

/// One imported 3D LUT assigned to a display's SDR or HDR10 slot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LutSlot {
    /// Canonical 32-char lowercase hex asset ID (`<file_id>.njlut` in app-private storage).
    pub file_id: String,
    /// Sanitized user-visible filename or `.cube` title.
    pub label: String,
    /// Grid dimension `N` (`2..=65`).
    pub size: u32,
    /// Whether this assigned LUT is enabled (instant enable/disable without deleting the asset).
    pub enabled: bool,
}

impl LutSlot {
    /// Constructs a validated slot, returning `None` if `file_id` or `size` is invalid.
    #[must_use]
    pub fn new(file_id: impl Into<String>, label: &str, size: u32, enabled: bool) -> Option<Self> {
        let file_id = file_id.into();
        if !is_valid_file_id(&file_id) || !(MIN_LUT_SIZE..=MAX_LUT_SIZE).contains(&size) {
            return None;
        }
        let clean = sanitize_label(label);
        let label = if clean.is_empty() {
            format!("{size}x{size}x{size} LUT")
        } else {
            clean
        };
        Some(Self {
            file_id,
            label,
            size,
            enabled,
        })
    }

    fn is_valid(&self) -> bool {
        is_valid_file_id(&self.file_id) && (MIN_LUT_SIZE..=MAX_LUT_SIZE).contains(&self.size)
    }
}

/// Saved SDR and HDR10 3D LUT assignments for one display identity.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayLutEntry {
    pub display_id: String,
    pub display_name: String,
    pub sdr: Option<LutSlot>,
    pub hdr: Option<LutSlot>,
}

impl DisplayLutEntry {
    #[must_use]
    pub fn slot(&self, kind: LutKind) -> Option<&LutSlot> {
        match kind {
            LutKind::Sdr => self.sdr.as_ref(),
            LutKind::Hdr => self.hdr.as_ref(),
        }
    }

    pub fn slot_mut(&mut self, kind: LutKind) -> &mut Option<LutSlot> {
        match kind {
            LutKind::Sdr => &mut self.sdr,
            LutKind::Hdr => &mut self.hdr,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sdr.is_none() && self.hdr.is_none()
    }
}

/// Versioned per-display 3D LUT store keyed by normalized [`DisplayMatcher`] identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorLutStore {
    pub version: u32,
    pub displays: BTreeMap<String, DisplayLutEntry>,
}

impl Default for ColorLutStore {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            displays: BTreeMap::new(),
        }
    }
}

fn normalize_display_key(display_id: &str) -> Option<String> {
    let trimmed = display_id.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_lowercase())
    }
}

fn is_foldable_builtin_key(normalized_key: &str) -> bool {
    normalized_key.starts_with(DisplayMatcher::BUILT_IN_PANEL)
        && normalized_key.len() > DisplayMatcher::BUILT_IN_PANEL.len()
}

impl ColorLutStore {
    /// Parses a JSON store, normalizing keys and dropping any slots with invalid `file_id` or size.
    #[must_use]
    pub fn from_json(raw: &str) -> Option<Self> {
        let parsed: Self = serde_json::from_str(raw).ok()?;
        if parsed.version > STORE_VERSION {
            return None;
        }
        let mut clean = Self::default();
        for (raw_key, mut entry) in parsed.displays {
            let key_source = if entry.display_id.trim().is_empty() {
                raw_key.as_str()
            } else {
                entry.display_id.as_str()
            };
            let Some(key) = normalize_display_key(key_source) else {
                continue;
            };
            entry.display_id = key.clone();
            let clean_name = sanitize_label(&entry.display_name);
            entry.display_name = if clean_name.is_empty() {
                key.clone()
            } else {
                clean_name
            };
            if let Some(slot) = entry.sdr.as_mut() {
                if !slot.is_valid() {
                    entry.sdr = None;
                } else {
                    slot.label = sanitize_label(&slot.label);
                }
            }
            if let Some(slot) = entry.hdr.as_mut() {
                if !slot.is_valid() {
                    entry.hdr = None;
                } else {
                    slot.label = sanitize_label(&slot.label);
                }
            }
            if !entry.is_empty() {
                clean.displays.insert(key, entry);
            }
        }
        Some(clean)
    }

    /// Strictly parses a JSON store for mutating operations, refusing unreadable JSON, non-object
    /// / positional-array encodings at any level, missing or unknown/misspelled fields, duplicate
    /// JSON keys, unsupported versions, invalid/colliding display keys, invalid slots, or empty
    /// display entries so a subsequent mutation can never silently drop assignments and
    /// garbage-collect their assets.
    #[must_use]
    pub fn from_json_strict(raw: &str) -> Option<Self> {
        struct StrictLutSlot {
            file_id: String,
            label: String,
            size: u32,
            enabled: bool,
        }

        impl<'de> Deserialize<'de> for StrictLutSlot {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct Visitor;

                impl<'de> serde::de::Visitor<'de> for Visitor {
                    type Value = StrictLutSlot;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("a JSON object representing a LUT slot")
                    }

                    fn visit_map<A: serde::de::MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<Self::Value, A::Error> {
                        const FIELDS: &[&str] = &["file_id", "label", "size", "enabled"];
                        let mut file_id = None;
                        let mut label = None;
                        let mut size = None;
                        let mut enabled = None;
                        while let Some(key) = map.next_key::<String>()? {
                            match key.as_str() {
                                "file_id" => {
                                    if file_id.is_some() {
                                        return Err(serde::de::Error::duplicate_field("file_id"));
                                    }
                                    file_id = Some(map.next_value()?);
                                }
                                "label" => {
                                    if label.is_some() {
                                        return Err(serde::de::Error::duplicate_field("label"));
                                    }
                                    label = Some(map.next_value()?);
                                }
                                "size" => {
                                    if size.is_some() {
                                        return Err(serde::de::Error::duplicate_field("size"));
                                    }
                                    size = Some(map.next_value()?);
                                }
                                "enabled" => {
                                    if enabled.is_some() {
                                        return Err(serde::de::Error::duplicate_field("enabled"));
                                    }
                                    enabled = Some(map.next_value()?);
                                }
                                _ => return Err(serde::de::Error::unknown_field(&key, FIELDS)),
                            }
                        }
                        Ok(StrictLutSlot {
                            file_id: file_id
                                .ok_or_else(|| serde::de::Error::missing_field("file_id"))?,
                            label: label.ok_or_else(|| serde::de::Error::missing_field("label"))?,
                            size: size.ok_or_else(|| serde::de::Error::missing_field("size"))?,
                            enabled: enabled
                                .ok_or_else(|| serde::de::Error::missing_field("enabled"))?,
                        })
                    }
                }

                deserializer.deserialize_map(Visitor)
            }
        }

        struct StrictDisplayLutEntry {
            display_id: String,
            display_name: String,
            sdr: Option<StrictLutSlot>,
            hdr: Option<StrictLutSlot>,
        }

        impl<'de> Deserialize<'de> for StrictDisplayLutEntry {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct Visitor;

                impl<'de> serde::de::Visitor<'de> for Visitor {
                    type Value = StrictDisplayLutEntry;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("a JSON object representing a display LUT entry")
                    }

                    fn visit_map<A: serde::de::MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<Self::Value, A::Error> {
                        const FIELDS: &[&str] = &["display_id", "display_name", "sdr", "hdr"];
                        let mut display_id = None;
                        let mut display_name = None;
                        let mut sdr: Option<Option<StrictLutSlot>> = None;
                        let mut hdr: Option<Option<StrictLutSlot>> = None;
                        while let Some(key) = map.next_key::<String>()? {
                            match key.as_str() {
                                "display_id" => {
                                    if display_id.is_some() {
                                        return Err(serde::de::Error::duplicate_field(
                                            "display_id",
                                        ));
                                    }
                                    display_id = Some(map.next_value()?);
                                }
                                "display_name" => {
                                    if display_name.is_some() {
                                        return Err(serde::de::Error::duplicate_field(
                                            "display_name",
                                        ));
                                    }
                                    display_name = Some(map.next_value()?);
                                }
                                "sdr" => {
                                    if sdr.is_some() {
                                        return Err(serde::de::Error::duplicate_field("sdr"));
                                    }
                                    sdr = Some(map.next_value()?);
                                }
                                "hdr" => {
                                    if hdr.is_some() {
                                        return Err(serde::de::Error::duplicate_field("hdr"));
                                    }
                                    hdr = Some(map.next_value()?);
                                }
                                _ => return Err(serde::de::Error::unknown_field(&key, FIELDS)),
                            }
                        }
                        Ok(StrictDisplayLutEntry {
                            display_id: display_id.unwrap_or_default(),
                            display_name: display_name.unwrap_or_default(),
                            sdr: sdr.flatten(),
                            hdr: hdr.flatten(),
                        })
                    }
                }

                deserializer.deserialize_map(Visitor)
            }
        }

        struct UniqueDisplays(Vec<(String, StrictDisplayLutEntry)>);

        impl<'de> Deserialize<'de> for UniqueDisplays {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct Visitor;

                impl<'de> serde::de::Visitor<'de> for Visitor {
                    type Value = UniqueDisplays;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("a JSON object mapping unique display keys to LUT entries")
                    }

                    fn visit_map<A: serde::de::MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<Self::Value, A::Error> {
                        let mut seen = BTreeSet::new();
                        let mut entries = Vec::new();
                        while let Some((k, v)) =
                            map.next_entry::<String, StrictDisplayLutEntry>()?
                        {
                            if !seen.insert(k.clone()) {
                                return Err(serde::de::Error::custom(format!(
                                    "duplicate display key '{k}'"
                                )));
                            }
                            entries.push((k, v));
                        }
                        Ok(UniqueDisplays(entries))
                    }
                }

                deserializer.deserialize_map(Visitor)
            }
        }

        struct StrictColorLutStore {
            version: u32,
            displays: UniqueDisplays,
        }

        impl<'de> Deserialize<'de> for StrictColorLutStore {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct Visitor;

                impl<'de> serde::de::Visitor<'de> for Visitor {
                    type Value = StrictColorLutStore;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("a JSON object representing a color LUT store")
                    }

                    fn visit_map<A: serde::de::MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<Self::Value, A::Error> {
                        const FIELDS: &[&str] = &["version", "displays"];
                        let mut version = None;
                        let mut displays = None;
                        while let Some(key) = map.next_key::<String>()? {
                            match key.as_str() {
                                "version" => {
                                    if version.is_some() {
                                        return Err(serde::de::Error::duplicate_field("version"));
                                    }
                                    version = Some(map.next_value()?);
                                }
                                "displays" => {
                                    if displays.is_some() {
                                        return Err(serde::de::Error::duplicate_field("displays"));
                                    }
                                    displays = Some(map.next_value()?);
                                }
                                _ => return Err(serde::de::Error::unknown_field(&key, FIELDS)),
                            }
                        }
                        Ok(StrictColorLutStore {
                            version: version
                                .ok_or_else(|| serde::de::Error::missing_field("version"))?,
                            displays: displays
                                .ok_or_else(|| serde::de::Error::missing_field("displays"))?,
                        })
                    }
                }

                deserializer.deserialize_map(Visitor)
            }
        }

        let parsed: StrictColorLutStore = serde_json::from_str(raw).ok()?;
        if parsed.version == 0 || parsed.version > STORE_VERSION {
            return None;
        }
        let mut clean = Self::default();
        for (raw_key, raw_entry) in parsed.displays.0 {
            let norm_raw = normalize_display_key(&raw_key)?;
            let key = if raw_entry.display_id.trim().is_empty() {
                norm_raw
            } else {
                let norm_entry = normalize_display_key(&raw_entry.display_id)?;
                if norm_entry != norm_raw {
                    return None;
                }
                norm_entry
            };
            if clean.displays.contains_key(&key) {
                return None;
            }
            let clean_name = sanitize_label(&raw_entry.display_name);
            let display_name = if clean_name.is_empty() {
                key.clone()
            } else {
                clean_name
            };
            let convert_slot = |slot: StrictLutSlot| -> Option<LutSlot> {
                let out = LutSlot {
                    file_id: slot.file_id,
                    label: sanitize_label(&slot.label),
                    size: slot.size,
                    enabled: slot.enabled,
                };
                out.is_valid().then_some(out)
            };
            let sdr = match raw_entry.sdr {
                Some(slot) => Some(convert_slot(slot)?),
                None => None,
            };
            let hdr = match raw_entry.hdr {
                Some(slot) => Some(convert_slot(slot)?),
                None => None,
            };
            let entry = DisplayLutEntry {
                display_id: key.clone(),
                display_name,
                sdr,
                hdr,
            };
            if entry.is_empty() {
                return None;
            }
            clean.displays.insert(key, entry);
        }
        Some(clean)
    }

    /// Serializes this store to deterministic JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| r#"{"version":1,"displays":{}}"#.to_owned())
    }

    /// Looks up the exact display entry (no foldable `builtin` fallback).
    #[must_use]
    pub fn get_exact(&self, display_id: &str) -> Option<&DisplayLutEntry> {
        let key = normalize_display_key(display_id)?;
        self.displays.get(&key)
    }

    /// Looks up the effective entry for `display_id`, falling back to generic `builtin` when
    /// `display_id` is a specific foldable panel (`builtin:<w>x<h>`) with no panel-specific entry.
    ///
    /// Returns `(entry, matched_key, is_fallback)`.
    #[must_use]
    pub fn resolve_display<'a>(
        &'a self,
        display_id: &str,
    ) -> Option<(&'a DisplayLutEntry, &'a str, bool)> {
        let key = normalize_display_key(display_id)?;
        if let Some((k, entry)) = self.displays.get_key_value(&key) {
            return Some((entry, k.as_str(), false));
        }
        if is_foldable_builtin_key(&key)
            && let Some((k, entry)) = self.displays.get_key_value(DisplayMatcher::BUILT_IN)
        {
            return Some((entry, k.as_str(), true));
        }
        None
    }

    /// Resolves the active LUT slot for a display and presented stream.
    #[must_use]
    pub fn resolve_active(
        &self,
        display_id: &str,
        output_is_hdr: bool,
        transfer: StreamTransfer,
    ) -> (ActiveLutDecision, Option<&LutSlot>) {
        let entry = self.resolve_display(display_id).map(|(e, _, _)| e);
        resolve_active_slot(entry, output_is_hdr, transfer)
    }

    /// Assigns `slot` to `(display_id, kind)`. Never mutates other displays or the opposite slot.
    pub fn set_slot(
        &mut self,
        display_id: &str,
        display_name: &str,
        kind: LutKind,
        slot: LutSlot,
    ) -> bool {
        let Some(key) = normalize_display_key(display_id) else {
            return false;
        };
        if !slot.is_valid() {
            return false;
        }
        let clean_name = sanitize_label(display_name);
        let name = if clean_name.is_empty() {
            display_id.trim().to_owned()
        } else {
            clean_name
        };
        let entry = self
            .displays
            .entry(key.clone())
            .or_insert_with(|| DisplayLutEntry {
                display_id: key,
                display_name: name.clone(),
                sdr: None,
                hdr: None,
            });
        entry.display_name = name;
        *entry.slot_mut(kind) = Some(slot);
        true
    }

    /// Toggles `enabled` on the exact `(display_id, kind)` slot. Returns `false` if absent.
    pub fn set_enabled(&mut self, display_id: &str, kind: LutKind, enabled: bool) -> bool {
        let Some(key) = normalize_display_key(display_id) else {
            return false;
        };
        let Some(entry) = self.displays.get_mut(&key) else {
            return false;
        };
        let Some(slot) = entry.slot_mut(kind).as_mut() else {
            return false;
        };
        slot.enabled = enabled;
        true
    }

    /// Removes ONLY the exact `(display_id, kind)` slot.
    ///
    /// Never removes a fallback `builtin` entry when `display_id` is a panel-specific foldable ID,
    /// and preserves the opposite SDR/HDR slot. Drops the display entry only when both slots are empty.
    pub fn remove_slot(&mut self, display_id: &str, kind: LutKind) -> bool {
        let Some(key) = normalize_display_key(display_id) else {
            return false;
        };
        let Some(entry) = self.displays.get_mut(&key) else {
            return false;
        };
        let existed = entry.slot_mut(kind).take().is_some();
        if entry.is_empty() {
            self.displays.remove(&key);
        }
        existed
    }

    /// Returns all currently referenced canonical `file_id`s for unreferenced-file GC.
    #[must_use]
    pub fn referenced_file_ids(&self) -> Vec<&str> {
        let mut ids = Vec::new();
        for entry in self.displays.values() {
            if let Some(s) = &entry.sdr {
                ids.push(s.file_id.as_str());
            }
            if let Some(h) = &entry.hdr {
                ids.push(h.file_id.as_str());
            }
        }
        ids
    }
}

/// Pure slot resolution for effective displayed color.
///
/// Rules:
/// - `output_is_hdr == false` (native SDR, 10-bit SDR, or HDR tone-mapped to SDR output) OR
///   `transfer == StreamTransfer::Sdr` (SDR content displayed on a linear HDR desktop without
///   SDR-to-HDR conversion) -> selects the enabled `sdr` slot.
/// - `output_is_hdr == true && transfer == StreamTransfer::Pq` -> selects the enabled `hdr` slot.
/// - `output_is_hdr == true && transfer == StreamTransfer::Hlg` -> bypasses (`BypassHlg` if an HDR
///   LUT is enabled, else `None`).
/// - `output_is_hdr == true && transfer == StreamTransfer::DolbyVision` -> bypasses
///   (`BypassDolbyVision` if an HDR LUT is enabled, else `None`).
#[must_use]
pub fn resolve_active_slot(
    entry: Option<&DisplayLutEntry>,
    output_is_hdr: bool,
    transfer: StreamTransfer,
) -> (ActiveLutDecision, Option<&LutSlot>) {
    let Some(entry) = entry else {
        return (ActiveLutDecision::None, None);
    };
    if !output_is_hdr || matches!(transfer, StreamTransfer::Sdr) {
        return match entry.sdr.as_ref().filter(|s| s.enabled) {
            Some(slot) => (ActiveLutDecision::Apply(LutKind::Sdr), Some(slot)),
            None => (ActiveLutDecision::None, None),
        };
    }
    match transfer {
        StreamTransfer::Pq => match entry.hdr.as_ref().filter(|s| s.enabled) {
            Some(slot) => (ActiveLutDecision::Apply(LutKind::Hdr), Some(slot)),
            None => (ActiveLutDecision::None, None),
        },
        StreamTransfer::Hlg => {
            let decision = if entry.hdr.as_ref().is_some_and(|s| s.enabled) {
                ActiveLutDecision::BypassHlg
            } else {
                ActiveLutDecision::None
            };
            (decision, None)
        }
        StreamTransfer::DolbyVision => {
            let decision = if entry.hdr.as_ref().is_some_and(|s| s.enabled) {
                ActiveLutDecision::BypassDolbyVision
            } else {
                ActiveLutDecision::None
            };
            (decision, None)
        }
        StreamTransfer::Sdr => unreachable!(),
    }
}

// --- Reference Color-Space Math (matches desktop lut3d.hlsl & Android shaders) ---

#[must_use]
pub fn mul3x3(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

/// Converts linear BT.709 RGB (preserving negative wide-gamut components) to linear BT.2020 RGB.
#[must_use]
pub fn bt709_to_bt2020(rgb: [f32; 3]) -> [f32; 3] {
    mul3x3(&BT709_TO_BT2020, rgb)
}

/// Converts linear BT.2020 RGB to linear BT.709 RGB (preserving negative wide-gamut components).
#[must_use]
pub fn bt2020_to_bt709(rgb: [f32; 3]) -> [f32; 3] {
    mul3x3(&BT2020_TO_BT709, rgb)
}

/// SMPTE ST 2084 inverse EOTF (normalized linear luminance `[0, 1]` where `1.0 = 10,000 nits` -> PQ `[0, 1]`).
#[must_use]
pub fn linear_to_pq(y: f32) -> f32 {
    let x = y.clamp(0.0, 1.0);
    if x <= 0.0 {
        return 0.0;
    }
    let ym1 = x.powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * ym1) / (1.0 + PQ_C3 * ym1))
        .powf(PQ_M2)
        .clamp(0.0, 1.0)
}

/// SMPTE ST 2084 EOTF (PQ `[0, 1]` -> normalized linear luminance `[0, 1]` where `1.0 = 10,000 nits`).
#[must_use]
pub fn pq_to_linear(pq: f32) -> f32 {
    let e = pq.clamp(0.0, 1.0);
    if e <= 0.0 {
        return 0.0;
    }
    let ep = e.powf(1.0 / PQ_M2);
    let num = (ep - PQ_C1).max(0.0);
    let den = (PQ_C2 - PQ_C3 * ep).max(1e-7);
    (num / den).powf(1.0 / PQ_M1).clamp(0.0, 1.0)
}

/// Evaluates an HDR10 PQ 3D LUT on a linear BT.709 RGB sample with explicit input and output
/// luminance unit scaling (e.g. `80.0` for absolute scRGB or `203.0` for SDR-white-relative
/// intermediates). Preserves negative linear BT.709 components across both matrices so wide-gamut
/// BT.2020 primaries do not suffer hue shifts.
#[must_use]
pub fn eval_hdr_linear709_lut(
    lut: &ParsedLut,
    linear709: [f32; 3],
    input_unit_nits: f32,
    output_unit_nits: f32,
) -> [f32; 3] {
    let raw2020 = bt709_to_bt2020(linear709);
    let linear2020 = [
        raw2020[0].max(0.0),
        raw2020[1].max(0.0),
        raw2020[2].max(0.0),
    ];
    let in_scale = input_unit_nits / 10_000.0;
    let pq_in = [
        linear_to_pq(linear2020[0] * in_scale),
        linear_to_pq(linear2020[1] * in_scale),
        linear_to_pq(linear2020[2] * in_scale),
    ];
    let pq_out = lut.sample_trilinear(pq_in);
    let nits2020 = [
        pq_to_linear(pq_out[0].clamp(0.0, 1.0)) * 10_000.0,
        pq_to_linear(pq_out[1].clamp(0.0, 1.0)) * 10_000.0,
        pq_to_linear(pq_out[2].clamp(0.0, 1.0)) * 10_000.0,
    ];
    let out709 = bt2020_to_bt709(nits2020);
    let inv_out = 1.0 / output_unit_nits;
    [
        out709[0] * inv_out,
        out709[1] * inv_out,
        out709[2] * inv_out,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity_cube(size: u32) -> String {
        let mut s = format!("TITLE \"Identity {size}\"\nLUT_3D_SIZE {size}\n");
        let denom = (size - 1) as f32;
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    s.push_str(&format!(
                        "{:.6} {:.6} {:.6}\n",
                        r as f32 / denom,
                        g as f32 / denom,
                        b as f32 / denom
                    ));
                }
            }
        }
        s
    }

    #[test]
    fn crc32_matches_standard_ieee_vector() {
        assert_eq!(crc32_ieee(b"123456789", b""), 0xCBF4_3926);
        assert_eq!(crc32_ieee(b"1234", b"56789"), 0xCBF4_3926);
    }

    #[test]
    fn f16_round_trip_and_overflow_checks() {
        assert_eq!(f32_to_f16(0.0), Some(0x0000));
        assert_eq!(f32_to_f16(-0.0), Some(0x8000));
        assert_eq!(f32_to_f16(1.0), Some(0x3C00));
        assert_eq!(f32_to_f16(-1.0), Some(0xBC00));
        assert_eq!(f32_to_f16(0.5), Some(0x3800));
        assert_eq!(f32_to_f16(2.0), Some(0x4000));
        assert_eq!(f32_to_f16(-0.25), Some(0xB400));
        assert_eq!(f32_to_f16(65_504.0), Some(0x7BFF));
        assert_eq!(f32_to_f16(-65_504.0), Some(0xFBFF));

        assert_eq!(f16_to_f32(0x3C00), 1.0);
        assert_eq!(f16_to_f32(0xBC00), -1.0);
        assert_eq!(f16_to_f32(0x7BFF), 65_504.0);
        // Min positive subnormal: 2^-24.
        assert_eq!(f16_to_f32(0x0001), 2.0f32.powi(-24));
        assert_eq!(f32_to_f16(2.0f32.powi(-24)), Some(0x0001));
        assert_eq!(f32_to_f16(2.0f32.powi(-26)), Some(0x0000));

        assert_eq!(f32_to_f16(65_505.0), None);
        assert_eq!(f32_to_f16(-70_000.0), None);
        assert_eq!(f32_to_f16(f32::NAN), None);
        assert_eq!(f32_to_f16(f32::INFINITY), None);
        assert_eq!(f32_to_f16(f32::NEG_INFINITY), None);
    }

    #[test]
    fn parses_identity_cube_and_round_trips_njlut1() {
        let cube = format!(
            "\u{FEFF}# comment\r\n{}",
            identity_cube(17).replace('\n', "\r\n")
        );
        let lut = parse_cube_bytes(cube.as_bytes()).expect("valid 17^3 identity cube");
        assert_eq!(lut.title.as_deref(), Some("Identity 17"));
        assert_eq!(lut.size, 17);
        assert_eq!(lut.domain_min, [0.0; 3]);
        assert_eq!(lut.domain_max, [1.0; 3]);
        assert_eq!(lut.rgba16f.len(), 17 * 17 * 17 * 8);

        // Verify identity across corners and interior samples within half-float tolerance.
        for sample in [
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.18, 0.5, 0.87],
        ] {
            let out = lut.sample_trilinear(sample);
            for c in 0..3 {
                assert!(
                    (out[c] - sample[c]).abs() < 1e-3,
                    "identity mismatch at {sample:?} ch {c}: {out:?}"
                );
            }
        }

        // NJLUT1 round-trip & integrity checks.
        let bytes = lut.to_njlut_bytes();
        let decoded = ParsedLut::from_njlut_bytes(&bytes).expect("valid NJLUT1");
        assert_eq!(decoded.size, lut.size);
        assert_eq!(decoded.domain_min, lut.domain_min);
        assert_eq!(decoded.domain_max, lut.domain_max);
        assert_eq!(decoded.rgba16f, lut.rgba16f);

        // Corrupt a payload byte -> checksum mismatch.
        let mut bad_crc = bytes.clone();
        bad_crc[NJLUT_HEADER_BYTES + 2] ^= 0x01;
        assert_eq!(
            ParsedLut::from_njlut_bytes(&bad_crc),
            Err(NjlutError::ChecksumMismatch)
        );

        // Corrupt alpha to non-1.0 AND recompute CRC -> InvalidTexel.
        let mut bad_alpha = bytes.clone();
        bad_alpha[NJLUT_HEADER_BYTES + 6] = 0x00;
        bad_alpha[NJLUT_HEADER_BYTES + 7] = 0x00;
        let crc = crc32_ieee(&bad_alpha[0..36], &bad_alpha[NJLUT_HEADER_BYTES..]);
        bad_alpha[36..40].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(
            ParsedLut::from_njlut_bytes(&bad_alpha),
            Err(NjlutError::InvalidTexel(0))
        );

        // Corrupt a channel to NaN (0x7E00) AND recompute CRC -> InvalidTexel.
        let mut bad_nan = bytes.clone();
        bad_nan[NJLUT_HEADER_BYTES] = 0x00;
        bad_nan[NJLUT_HEADER_BYTES + 1] = 0x7E;
        let crc = crc32_ieee(&bad_nan[0..36], &bad_nan[NJLUT_HEADER_BYTES..]);
        bad_nan[36..40].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(
            ParsedLut::from_njlut_bytes(&bad_nan),
            Err(NjlutError::InvalidTexel(0))
        );

        // Truncated & bad magic.
        assert_eq!(
            ParsedLut::from_njlut_bytes(&bytes[..bytes.len() - 1]),
            Err(NjlutError::LengthMismatch {
                expected: bytes.len(),
                actual: bytes.len() - 1,
            })
        );
        let mut bad_magic = bytes;
        bad_magic[0] = b'X';
        assert_eq!(
            ParsedLut::from_njlut_bytes(&bad_magic),
            Err(NjlutError::InvalidMagic)
        );
    }

    #[test]
    fn exact_65_cubed_payload_is_2197000_bytes() {
        assert_eq!(rgba16f_payload_len(65), Some(2_197_000));
        assert_eq!(rgba16f_payload_len(1), None);
        assert_eq!(rgba16f_payload_len(66), None);
    }

    #[test]
    fn r_fastest_asymmetric_2x2x2_and_out_of_range_preservation() {
        // Asymmetric 2x2x2 cube encoding distinct outputs at (r=1,g=0,b=0), (0,1,0), (0,0,1)
        // plus negative and >1.0 entries to verify no premature clamping.
        let cube = "\
LUT_3D_SIZE 2
LUT_3D_INPUT_RANGE -0.5 1.5
# b=0, g=0, r=0..1
-0.25 0.0 0.0
1.25 0.1 0.2
# b=0, g=1, r=0..1
0.3 1.5 0.4
0.5 0.6 0.7
# b=1, g=0, r=0..1
0.8 0.9 1.75
0.2 0.3 0.4
# b=1, g=1, r=0..1
0.1 0.2 0.3
1.0 1.0 1.0
";
        let lut = parse_cube_bytes(cube.as_bytes()).expect("valid asymmetric cube");
        assert_eq!(lut.domain_min, [-0.5; 3]);
        assert_eq!(lut.domain_max, [1.5; 3]);
        // Exact texels prove R-fastest order: (x=R, y=G, z=B) within binary16 precision.
        let approx = |a: [f32; 3], b: [f32; 3]| {
            (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3 && (a[2] - b[2]).abs() < 1e-3
        };
        assert!(approx(lut.texel(0, 0, 0), [-0.25, 0.0, 0.0]));
        assert!(approx(lut.texel(1, 0, 0), [1.25, 0.1, 0.2]));
        assert!(approx(lut.texel(0, 1, 0), [0.3, 1.5, 0.4]));
        assert!(approx(lut.texel(0, 0, 1), [0.8, 0.9, 1.75]));

        // Midpoint along R (input r = 0.5 in [-0.5, 1.5] -> norm = 0.5) averages -0.25 and 1.25 = 0.5!
        // Had -0.25 or 1.25 been clamped to [0, 1], this would be 0.5 only accidentally; test norm 0.25:
        // -0.25 * 0.75 + 1.25 * 0.25 = +0.125 (clamped [0,1] would give 0.25!).
        let q = lut.sample_trilinear([0.0, -0.5, -0.5]);
        assert!((q[0] - 0.125).abs() < 1e-3, "got {q:?}");
        // Exact negative corner preserved:
        let neg = lut.sample_trilinear([-0.5, -0.5, -0.5]);
        assert!((neg[0] - (-0.25)).abs() < 1e-3, "got {neg:?}");
        // Exact >1.0 corner preserved:
        let over = lut.sample_trilinear([-0.5, -0.5, 1.5]);
        assert!((over[2] - 1.75).abs() < 1e-3, "got {over:?}");
    }

    #[test]
    fn rejects_invalid_cube_inputs_with_specific_errors() {
        // 1D and shaper+3D rejected.
        let shaper = "LUT_1D_SIZE 32\nLUT_3D_SIZE 2\n";
        assert!(matches!(
            parse_cube_bytes(shaper.as_bytes()),
            Err(CubeError::OneDimensionalNotSupported { line: 1 })
        ));

        // Conflicting domain & input range.
        let conflict = "LUT_3D_SIZE 2\nDOMAIN_MIN 0 0 0\nLUT_3D_INPUT_RANGE 0 1\n";
        assert!(matches!(
            parse_cube_bytes(conflict.as_bytes()),
            Err(CubeError::ConflictingDomain { line: 3 })
        ));

        // Duplicate directive.
        let dup = "LUT_3D_SIZE 2\nLUT_3D_SIZE 2\n";
        assert!(matches!(
            parse_cube_bytes(dup.as_bytes()),
            Err(CubeError::DuplicateDirective { line: 2, .. })
        ));

        // Header after data.
        let late = "LUT_3D_SIZE 2\n0 0 0\nTITLE \"Late\"\n";
        assert!(matches!(
            parse_cube_bytes(late.as_bytes()),
            Err(CubeError::HeaderAfterData { line: 3 })
        ));

        // Unknown directive.
        let unk = "LUT_3D_SIZE 2\nUNKNOWN_KEY 1\n";
        assert!(matches!(
            parse_cube_bytes(unk.as_bytes()),
            Err(CubeError::UnknownDirective { line: 2, .. })
        ));

        // Scientific notation accepted; NaN / Inf / f16 overflow rejected.
        let sci =
            "LUT_3D_SIZE 2\n1.5e-2 2.5E-1 0.0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n0 0 0\n1 1 1\n";
        assert!(parse_cube_bytes(sci.as_bytes()).is_ok());

        let nan = "LUT_3D_SIZE 2\nNaN 0 0\n";
        assert!(matches!(
            parse_cube_bytes(nan.as_bytes()),
            Err(CubeError::InvalidSample { line: 2 })
        ));
        let overflow = "LUT_3D_SIZE 2\n70000.0 0 0\n";
        assert!(matches!(
            parse_cube_bytes(overflow.as_bytes()),
            Err(CubeError::InvalidSample { line: 2 })
        ));

        // Reject malformed TITLE directives (empty, unquoted, or unterminated quote).
        for bad_title in ["TITLE\n", "TITLE unquoted\n", "TITLE \"unterminated\n"] {
            assert!(
                matches!(
                    parse_cube_bytes(format!("{bad_title}LUT_3D_SIZE 2\n0 0 0\n").as_bytes()),
                    Err(CubeError::InvalidDirectiveArgs { line: 1, ref directive }) if directive == "TITLE"
                ),
                "expected InvalidDirectiveArgs for {bad_title:?}"
            );
        }

        // Tiny / inverted domain span rejected with directive line number preserved.
        let tiny_domain = "LUT_3D_SIZE 2\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1e-7 1 1\n0 0 0\n";
        assert!(matches!(
            parse_cube_bytes(tiny_domain.as_bytes()),
            Err(CubeError::InvalidDomain { line: Some(3) })
        ));

        // Row count mismatch & too many rows (preserving EOF line number).
        let short = "LUT_3D_SIZE 2\n0 0 0\n";
        assert_eq!(
            parse_cube_bytes(short.as_bytes()),
            Err(CubeError::RowCountMismatch {
                line: 3,
                expected: 8,
                actual: 1
            })
        );
        let extra = format!("{}0 0 0\n", identity_cube(2));
        assert!(matches!(
            parse_cube_bytes(extra.as_bytes()),
            Err(CubeError::TooManyRows { expected: 8, .. })
        ));
    }

    #[test]
    fn store_isolation_foldable_fallback_and_safe_removal() {
        let mut store = ColorLutStore::default();
        let id_a = "0123456789abcdef0123456789abcdef";
        let id_b = "fedcba9876543210fedcba9876543210";
        let id_c = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

        assert!(store.set_slot(
            "builtin",
            "Built-in display",
            LutKind::Sdr,
            LutSlot::new(id_a, "builtin-sdr.cube", 33, true).unwrap(),
        ));
        assert!(store.set_slot(
            "builtin:2156x1968",
            "Inner display",
            LutKind::Sdr,
            LutSlot::new(id_b, "inner-sdr.cube", 33, true).unwrap(),
        ));
        assert!(store.set_slot(
            "builtin:2156x1968",
            "Inner display",
            LutKind::Hdr,
            LutSlot::new(id_c, "inner-hdr.cube", 33, true).unwrap(),
        ));

        // Cover screen falls back to generic builtin; external never falls back to builtin.
        let (dec_cover, slot_cover) =
            store.resolve_active("builtin:2376x968", false, StreamTransfer::Sdr);
        assert_eq!(dec_cover, ActiveLutDecision::Apply(LutKind::Sdr));
        assert_eq!(slot_cover.unwrap().file_id, id_a);

        let (dec_ext, slot_ext) =
            store.resolve_active("external:LG OLED", false, StreamTransfer::Sdr);
        assert_eq!(dec_ext, ActiveLutDecision::None);
        assert!(slot_ext.is_none());

        // Inner screen uses its own panel-specific slots.
        let (dec_inner_hdr, slot_inner_hdr) =
            store.resolve_active("builtin:2156x1968", true, StreamTransfer::Pq);
        assert_eq!(dec_inner_hdr, ActiveLutDecision::Apply(LutKind::Hdr));
        assert_eq!(slot_inner_hdr.unwrap().file_id, id_c);

        // HLG and Dolby Vision bypass cleanly when HDR10 LUT is enabled.
        assert_eq!(
            store.resolve_active("builtin:2156x1968", true, StreamTransfer::Hlg),
            (ActiveLutDecision::BypassHlg, None)
        );
        assert_eq!(
            store.resolve_active("builtin:2156x1968", true, StreamTransfer::DolbyVision),
            (ActiveLutDecision::BypassDolbyVision, None)
        );

        // HDR tone-mapped to SDR output uses the SDR slot, never the HDR slot.
        let (dec_tm, slot_tm) =
            store.resolve_active("builtin:2156x1968", false, StreamTransfer::Pq);
        assert_eq!(dec_tm, ActiveLutDecision::Apply(LutKind::Sdr));
        assert_eq!(slot_tm.unwrap().file_id, id_b);

        // Safe removal: removing inner SDR keeps inner HDR AND never deletes generic builtin!
        assert!(store.remove_slot("builtin:2156x1968", LutKind::Sdr));
        assert!(store.get_exact("builtin").is_some());
        assert!(store.get_exact("builtin:2156x1968").unwrap().hdr.is_some());
        assert!(store.get_exact("builtin:2156x1968").unwrap().sdr.is_none());
        // Removing a non-existent panel-specific slot on cover screen never removes builtin!
        assert!(!store.remove_slot("builtin:2376x968", LutKind::Sdr));
        assert!(store.get_exact("builtin").is_some());

        // Lenient read drops invalid file_ids; strict mutation parser refuses lossy normalization.
        let corrupt_json = r#"{"version":1,"displays":{"builtin":{"display_id":"builtin","display_name":"Screen","sdr":{"file_id":"../escape","label":"bad","size":33,"enabled":true},"hdr":null}}}"#;
        let parsed = ColorLutStore::from_json(corrupt_json).unwrap();
        assert!(parsed.displays.is_empty());
        assert!(ColorLutStore::from_json_strict(corrupt_json).is_none());
        let mixed_corrupt = r#"{"version":1,"displays":{"builtin":{"display_id":"builtin","display_name":"Screen","sdr":{"file_id":"0123456789abcdef0123456789abcdef","label":"good","size":33,"enabled":true},"hdr":{"file_id":"bad","label":"corrupt","size":33,"enabled":true}}}}"#;
        assert!(ColorLutStore::from_json_strict(mixed_corrupt).is_none());
        // Duplicate raw display keys, case-colliding keys, missing/misspelled fields, and mismatched
        // entry display_id must all be rejected by strict parsing.
        let dup_raw_key = r#"{"version":1,"displays":{"builtin":{"display_id":"builtin","display_name":"A","sdr":{"file_id":"0123456789abcdef0123456789abcdef","label":"a","size":17,"enabled":true}},"builtin":{"display_id":"builtin","display_name":"B","sdr":{"file_id":"fedcba9876543210fedcba9876543210","label":"b","size":17,"enabled":true}}}}"#;
        assert!(ColorLutStore::from_json_strict(dup_raw_key).is_none());
        let dup_case_key = r#"{"version":1,"displays":{"BuiltIn":{"display_id":"BuiltIn","display_name":"A","sdr":{"file_id":"0123456789abcdef0123456789abcdef","label":"a","size":17,"enabled":true}},"builtin":{"display_id":"builtin","display_name":"B","sdr":{"file_id":"fedcba9876543210fedcba9876543210","label":"b","size":17,"enabled":true}}}}"#;
        assert!(ColorLutStore::from_json_strict(dup_case_key).is_none());
        let misspelled_displays = r#"{"version":1,"display":{"builtin":{"display_id":"builtin","display_name":"A","sdr":{"file_id":"0123456789abcdef0123456789abcdef","label":"a","size":17,"enabled":true}}}}"#;
        assert!(ColorLutStore::from_json_strict(misspelled_displays).is_none());
        assert!(ColorLutStore::from_json_strict("{}").is_none());
        assert!(ColorLutStore::from_json_strict(r#"{"version":1}"#).is_none());
        let mismatched_id = r#"{"version":1,"displays":{"hdmi:1":{"display_id":"builtin","display_name":"A","sdr":{"file_id":"0123456789abcdef0123456789abcdef","label":"a","size":17,"enabled":true}}}}"#;
        assert!(ColorLutStore::from_json_strict(mismatched_id).is_none());
        let unknown_slot_field = r#"{"version":1,"displays":{"builtin":{"display_id":"builtin","display_name":"A","sdr":{"file_id":"0123456789abcdef0123456789abcdef","label":"a","size":17,"enabled":true,"extra":1}}}}"#;
        assert!(ColorLutStore::from_json_strict(unknown_slot_field).is_none());
        // Positional JSON arrays must be rejected at store, display entry, and slot levels.
        assert!(ColorLutStore::from_json_strict(r#"[1,{}]"#).is_none());
        let entry_array = r#"{"version":1,"displays":{"builtin":["builtin","A",{"file_id":"0123456789abcdef0123456789abcdef","label":"a","size":17,"enabled":true},null]}}"#;
        assert!(ColorLutStore::from_json_strict(entry_array).is_none());
        let slot_array = r#"{"version":1,"displays":{"builtin":{"display_id":"builtin","display_name":"A","sdr":["0123456789abcdef0123456789abcdef","a",17,true],"hdr":null}}}"#;
        assert!(ColorLutStore::from_json_strict(slot_array).is_none());
        let dup_slot_field = r#"{"version":1,"displays":{"builtin":{"display_id":"builtin","display_name":"A","sdr":null,"sdr":{"file_id":"0123456789abcdef0123456789abcdef","label":"a","size":17,"enabled":true}}}}"#;
        assert!(ColorLutStore::from_json_strict(dup_slot_field).is_none());
        assert!(
            ColorLutStore::from_json_strict(r#"{"version":1,"version":1,"displays":{}}"#).is_none()
        );
        let valid_json = store.to_json();
        assert_eq!(ColorLutStore::from_json_strict(&valid_json), Some(store));

        // Empty or whitespace-only quoted TITLE is rejected.
        for bad_title in [
            "TITLE \"\"\nLUT_3D_SIZE 2\n",
            "TITLE \"   \"\nLUT_3D_SIZE 2\n",
        ] {
            assert!(matches!(
                parse_cube_bytes(bad_title.as_bytes()),
                Err(CubeError::InvalidDirectiveArgs { line: 1, .. })
            ));
        }
    }

    #[test]
    fn hdr_linear709_math_handles_white_units_and_negative_bt709_primaries() {
        let lut = parse_cube_bytes(identity_cube(33).as_bytes()).unwrap();

        // 80, 203, 1000, and 4000 nit white patches across both 80-nit scRGB and 203-nit relative linear.
        for unit_nits in [80.0f32, 203.0f32] {
            for target_nits in [80.0f32, 203.0, 1000.0, 4000.0] {
                let lin = target_nits / unit_nits;
                let out = eval_hdr_linear709_lut(&lut, [lin, lin, lin], unit_nits, unit_nits);
                for (c, &val) in out.iter().enumerate() {
                    let rel_err = (val - lin).abs() / lin.max(1e-3);
                    assert!(
                        rel_err < 0.015,
                        "unit={unit_nits} target={target_nits} ch={c}: expected {lin}, got {val}"
                    );
                }
            }
        }

        // Saturated BT.2020 primary red at 1000 nits has negative linear BT.709 G and B components!
        // Preserving them before bt709_to_bt2020 and after bt2020_to_bt709 must round-trip cleanly.
        let bt2020_red_nits = [1000.0f32, 0.0, 0.0];
        let lin709_red = bt2020_to_bt709(bt2020_red_nits);
        assert!(lin709_red[1] < -100.0 && lin709_red[2] < -10.0);
        let in_scrgb = [
            lin709_red[0] / 80.0,
            lin709_red[1] / 80.0,
            lin709_red[2] / 80.0,
        ];
        let out_scrgb = eval_hdr_linear709_lut(&lut, in_scrgb, 80.0, 80.0);
        assert!(
            out_scrgb[1] < -1.0,
            "negative BT.709 green must survive: {out_scrgb:?}"
        );
        for c in 0..3 {
            assert!(
                (out_scrgb[c] - in_scrgb[c]).abs() < 0.15,
                "BT.2020 red ch {c}: expected {}, got {}",
                in_scrgb[c],
                out_scrgb[c]
            );
        }
    }
}
