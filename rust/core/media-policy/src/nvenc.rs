//! Reviewed NVENC driver versions and bounded reference recovery.
use crate::rtsp::Negotiated;
use anyhow::Result;
use butterpollo_config::config::{Config, unquote};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ApiVersion(pub u8, pub u8);
impl ApiVersion {
    pub const COMPILED: Self = Self(13, 0);
    pub const fn packed(self) -> u32 {
        self.0 as u32 | ((self.1 as u32) << 24)
    }
    pub const fn from_driver(value: u32) -> Self {
        Self((value >> 4) as u8, (value & 15) as u8)
    }
    pub const fn structure(self, revision: u32, extended: bool) -> u32 {
        self.packed() | (revision << 16) | (7 << 28) | if extended { 1 << 31 } else { 0 }
    }
    pub fn candidates(codec: u8, maximum: Self) -> impl Iterator<Item = Self> {
        [
            Self(13, 0),
            Self(12, 2),
            Self(12, 1),
            Self(12, 0),
            Self(11, 0),
        ]
        .into_iter()
        // AV1 arrived with API 12.0, whose AV1 configuration and picture
        // structures have the revisions 12.1 kept (`config`, `picture`).
        .filter(move |v| {
            *v <= maximum && *v <= Self::COMPILED && codec <= 2 && (codec != 2 || *v >= Self(12, 0))
        })
    }
    pub const fn modern_depth(self) -> bool {
        self.0 > 12 || (self.0 == 12 && self.1 >= 2)
    }
    pub const fn initialize(self) -> u32 {
        self.structure(
            if self.modern_depth() {
                7
            } else if self.0 == 12 && self.1 == 1 {
                6
            } else {
                5
            },
            true,
        )
    }
    pub const fn config(self) -> u32 {
        self.structure(
            if self.modern_depth() {
                9
            } else if self.0 == 11 {
                7
            } else {
                8
            },
            true,
        )
    }
    pub const fn preset(self) -> u32 {
        self.structure(if self.modern_depth() { 5 } else { 4 }, true)
    }
    pub const fn reconfigure(self) -> u32 {
        self.structure(if self.modern_depth() { 2 } else { 1 }, true)
    }
    pub const fn register(self) -> u32 {
        self.structure(
            if self.modern_depth() {
                5
            } else if self.0 == 11 {
                3
            } else {
                4
            },
            false,
        )
    }
    pub const fn picture(self) -> u32 {
        self.structure(
            if self.modern_depth() {
                7
            } else if self.0 == 11 {
                4
            } else {
                6
            },
            true,
        )
    }
    pub const fn lock(self) -> u32 {
        self.structure(
            if self.0 == 11 || (self.0 == 12 && self.1 == 1) {
                1
            } else {
                2
            },
            self.0 > 12 || (self.0 == 12 && self.1 >= 1),
        )
    }
    pub const fn event(self) -> u32 {
        self.structure(if self.modern_depth() { 2 } else { 1 }, false)
    }
    /// A session on an `ID3D12Device`, with fence points on the input and the
    /// output: API 12.0 (driver 522.25) and newer. SDK 11.1 had the interface
    /// with other structure layouts, and no reviewed candidate uses them.
    pub const fn d3d12(self) -> bool {
        self.0 >= 12
    }
    /// Per-block statistics (`enableOutputStats`, `outputStatsPtr`): API 12.1
    /// (driver 531.61) and newer.
    pub const fn block_stats(self) -> bool {
        self.0 > 12 || (self.0 == 12 && self.1 >= 1)
    }
}

/// Why NVENC as this host builds it cannot encode `codec` in native 4:4:4,
/// before any driver is asked; None for H.264 (High 4:4:4) and HEVC (Rext),
/// which the GPU's `NV_ENC_CAPS_SUPPORT_YUV444_ENCODE` then decides. The SDK
/// headers this host uses (13.0, `rust/windows/abi/include/nvEncodeAPI.h`) say
/// of `NV_ENC_CONFIG_AV1::chromaFormatIDC` "yuv444 input currently not
/// supported" and define no AV1 profile beyond Main, so AV1 4:4:4 is refused
/// rather than configured from a guess.
pub fn sdk_444_refusal(codec: u8) -> Option<&'static str> {
    match codec {
        0 | 1 => None,
        2 => Some(
            "NVENC SDK 13.0, which this host is built with, encodes AV1 in 4:2:0 only. Choose HEVC for YUV 4:4:4",
        ),
        _ => Some("NVENC encodes 4:4:4 in H.264 and HEVC only"),
    }
}

/// The input a native 4:4:4 session reads, chosen as LizardByte Sunshine
/// feeds NVENC (`src/nvenc/nvenc_utils.cpp`, `nvenc_d3d11_native.cpp` and
/// `nvenc_d3d11_on_cuda.cpp` at ec2676b60bb8220a1807fc761bc2157e5e6dba63,
/// GPL-3.0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input444 {
    /// 8-bit: one packed AYUV texture on the D3D12 compute device or the D3D11
    /// device (`NV_ENC_BUFFER_FORMAT_AYUV`).
    Ayuv,
    /// 10-bit: the Y, U and V planes stacked in one 16-bit texture three
    /// pictures tall, each code in the upper ten bits, copied through CUDA
    /// and read as `NV_ENC_BUFFER_FORMAT_YUV444_10BIT`. No D3D11 surface
    /// format holds planar 4:4:4, so NVENC cannot register it directly.
    Planar16,
}

/// The native 4:4:4 input for a stream's bit depth.
pub const fn input_444(ten_bit: bool) -> Input444 {
    if ten_bit {
        Input444::Planar16
    } else {
        Input444::Ayuv
    }
}

/// Whether NVENC can convert and encode a stream on the D3D12 compute path:
/// every 4:2:0 or packed 4:4:4 stream, and 8-bit native 4:4:4 (`AYUV`).
/// 10-bit native 4:4:4 stays on D3D11 + CUDA because NVENC's D3D12 interface
/// refuses `YUV444_10BIT` ("Invalid buffer format", Rubylight #150).
pub const fn supports_d3d12_compute(yuv444: bool, ten_bit: bool) -> bool {
    !(yuv444 && ten_bit)
}

/// The block edge of NVENC's per-picture QP delta map: a 16x16 macroblock
/// for H.264, the 32x32 CTB for HEVC (the only CTB size NVENC codes) and a
/// 64x64 superblock for AV1.
pub fn delta_block(codec: u8) -> u32 {
    match codec {
        0 => 16,
        1 => 32,
        _ => 64,
    }
}

/// The QP delta map's size in blocks for a coded picture.
pub fn delta_grid(codec: u8, width: u32, height: u32) -> (u32, u32) {
    let block = delta_block(codec);
    (width.div_ceil(block), height.div_ceil(block))
}

/// QP per importance step. AMF's ROI map moved block QP by about half a QP
/// per step on the RX 7900 XT (docs/encoder-focus-design.md, section 2), so
/// the same map weighs blocks alike on both encoders.
pub const FOCUS_QP_PER_STEP: f64 = 0.5;
/// AV1's map is in q-index, about four steps per QP, as AMF's AV1 feedback.
pub const FOCUS_Q_INDEX_SCALE: f64 = 4.0;

/// NVENC's `qpDeltaMap` for an encoder focus importance map (0..=10 per
/// [`crate::encoder_focus::block`], row by row) of a `width` x `height`
/// coded picture, written into `out`. A more important block gets a lower
/// QP. The offsets are centred on the picture's mean importance, so the map
/// moves bits between blocks without moving the frame's QP away from the
/// rate control's choice, which the one-frame VBV holds. HEVC's 32x32 CTBs
/// each take the 64x64 block they lie in.
pub fn focus_deltas(
    codec: u8,
    (width, height): (u32, u32),
    map: &[u32],
    (columns, rows): (u32, u32),
    out: &mut Vec<i8>,
) -> std::result::Result<(), String> {
    let expected = crate::encoder_focus::grid(codec, width, height);
    if (columns, rows) != expected || map.len() != columns as usize * rows as usize {
        return Err(format!(
            "encoder focus map is {columns}x{rows} blocks ({} values), but NVENC codes {width}x{height} in {}x{} focus blocks",
            map.len(),
            expected.0,
            expected.1
        ));
    }
    let (map_block, block) = (crate::encoder_focus::block(codec), delta_block(codec));
    let (wide, high) = delta_grid(codec, width, height);
    let cell = |x: u32, y: u32| {
        let column = (x * block / map_block).min(columns - 1);
        let row = (y * block / map_block).min(rows - 1);
        map[(row * columns + column) as usize].min(10)
    };
    out.clear();
    out.reserve(wide as usize * high as usize);
    let mut sum = 0u64;
    for y in 0..high {
        for x in 0..wide {
            sum += u64::from(cell(x, y));
        }
    }
    let mean = sum as f64 / f64::from((wide * high).max(1));
    let scale = FOCUS_QP_PER_STEP * if codec == 2 { FOCUS_Q_INDEX_SCALE } else { 1. };
    for y in 0..high {
        for x in 0..wide {
            let delta = ((mean - f64::from(cell(x, y))) * scale).round();
            out.push(delta.clamp(-51., 51.) as i8);
        }
    }
    Ok(())
}

/// How NVENC spends bits: a constant bitrate, or a variable one up to
/// `peak_percent` of the stream's rate (150 unless `nvenc_peak_bitrate_ratio`
/// says otherwise) that aims at `target_quality` (0: the driver picks). The VBR
/// choice and its 1.5 times default follow Foundation Sunshine
/// (AlkaidLab/foundation-sunshine, GPL-3.0, src/nvenc/nvenc_base.cpp).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateControl {
    Cbr,
    Vbr {
        target_quality: u8,
        peak_percent: u16,
    },
}
/// The VBR peak over the stream's bitrate when `nvenc_peak_bitrate_ratio` is unset.
pub const VBR_PEAK_PERCENT: u16 = 150;
/// The peaks `nvenc_peak_bitrate_ratio` offers, as multiples of the stream's bitrate.
pub const VBR_PEAKS: [(&str, u16); 5] = [
    ("1", 100),
    ("1.25", 125),
    ("1.5", 150),
    ("2", 200),
    ("3", 300),
];
impl RateControl {
    /// The peak a VBR stream may reach over its average, in bits per second.
    pub fn max_bitrate(self, average: u32) -> u32 {
        match self {
            Self::Cbr => average,
            Self::Vbr { peak_percent, .. } => {
                (u64::from(average) * u64::from(peak_percent) / 100).min(u64::from(u32::MAX)) as u32
            }
        }
    }
}

/// Whether NVENC AV1 can accept 8-bit `NV12` input and perform hardware 8->10-bit
/// upconversion internally (`nvEncodeAPI.h:2116-2119`: "HW will do the bitdepth
/// conversion internally from inputBitDepth -> outputBitDepth if bit depths differ.
/// Support for 8 bit input to 10 bit encode conversion only").
///
/// Eligible only for AV1 10-bit SDR (`sdr_10bit && !hdr && !yuv444 && chroma_packing == 0`)
/// on API 12.2+ (`modern_depth`). Never applied to HEVC (`nvEncodeAPI.h:2007` documents
/// software conversion for HEVC), HDR (which needs full 10-bit PQ/HLG input precision),
/// native 4:4:4, or packed 4:4:4.
pub const fn av1_hw_8_to_10_input(
    codec: u8,
    api: ApiVersion,
    sdr_10bit: bool,
    hdr: bool,
    yuv444: bool,
    chroma_packing: u8,
) -> bool {
    codec == 2 && api.modern_depth() && sdr_10bit && !hdr && !yuv444 && chroma_packing == 0
}

/// Pixel-rate threshold (500 Mpix/s) above which multi-engine `auto` split-frame
/// encoding engages even below NVIDIA's implicit 2112/2048-row height floor
/// (e.g. 1440p144 = 530.8 Mpix/s, 1440p240 = 884.7 Mpix/s, 4K120 = 995.3 Mpix/s,
/// while 4K60 = 497.7 Mpix/s stays on implicit/driver-decides).
pub const SPLIT_PIXEL_RATE_THRESHOLD: u64 = 500_000_000;

/// Whether `(width, height, fps_millihz)` meets [`SPLIT_PIXEL_RATE_THRESHOLD`].
pub const fn split_pixel_rate_exceeded(width: u32, height: u32, fps_millihz: u32) -> bool {
    (width as u64)
        .saturating_mul(height as u64)
        .saturating_mul(fps_millihz as u64)
        >= SPLIT_PIXEL_RATE_THRESHOLD * 1000
}

/// `splitEncodeMode` for split-frame encoding switched off.
pub const SPLIT_DISABLED: u32 = 15;

/// Whether this codec and GPU can spread one frame over several NVENC
/// engines at all: HEVC and AV1 from API 12.2, with more than one engine and
/// without HEVC weighted prediction. API 12.1 is excluded because Rubylight
/// always sets a fixed slice mode there, which keeps the driver from
/// splitting (see [`Tuning::slice_mode`]).
pub fn split_capable(codec: u8, api: ApiVersion, engines: u32, weighted: bool) -> bool {
    codec != 0 && api.modern_depth() && engines > 1 && !(codec == 1 && weighted)
}
/// Whether NVIDIA's implicit `NV_ENC_SPLIT_AUTO_MODE` engages at `preset`:
/// a frame at least 2112 rows high for HEVC or 2048 for AV1, at the
/// ultra-low-latency presets P1 to P4.
pub fn split_implicit(codec: u8, height: u32, preset: usize) -> bool {
    preset <= 4 && height >= if codec == 1 { 2112 } else { 2048 }
}
/// The effective split decision for one session: whether split-frame
/// encoding gives the multi-engine speedup at a given preset.
#[derive(Clone, Copy, Debug)]
pub struct SplitContext {
    pub codec: u8,
    pub api: ApiVersion,
    pub engines: u32,
    pub weighted: bool,
    pub subframe: bool,
    pub slices: u32,
    pub mode: u32,
    pub height: u32,
}
impl SplitContext {
    pub fn engages(&self, preset: usize) -> bool {
        split_capable(self.codec, self.api, self.engines, self.weighted)
            && !self.subframe
            && self.slices <= 1
            && match self.mode {
                1..=4 => true,
                0 => split_implicit(self.codec, self.height, preset),
                _ => false,
            }
    }
    /// Whether HEVC split encoding keeps slice delivery off: they exclude
    /// each other (`NV_ENC_INITIALIZE_PARAMS::splitEncodeMode`, "not
    /// supported if ... subframe mode"), and split wins where it would
    /// engage without subframe readback at `preset` or at a faster one the
    /// frame budget guard (`guard`) may choose.
    ///
    /// Before API 12.2 the session never writes `splitEncodeMode`, so what
    /// the driver does by default is unknown: there any split setting but
    /// disabled on several engines keeps slices off, as it always did.
    pub fn excludes_subframe(&self, preset: usize, guard: bool) -> bool {
        if !self.api.modern_depth() {
            return self.codec == 1 && self.mode != SPLIT_DISABLED && self.engines > 1;
        }
        // The guard picks from P1 to `preset`, and a split that engages at a
        // preset engages at every faster one.
        let fastest = if guard { 1 } else { preset.clamp(1, 7) };
        self.codec == 1
            && Self {
                subframe: false,
                ..*self
            }
            .engages(fastest)
    }
}

#[derive(Clone, Debug)]
pub struct Tuning {
    pub preset: usize,
    pub multipass: u32,
    pub vbv_increase: u32,
    pub weighted_prediction: bool,
    pub spatial_aq: bool,
    pub temporal_aq: bool,
    pub min_qp: Option<u32>,
    pub cavlc: bool,
    pub filler: bool,
    pub split: u32,
    /// `nvenc_split_encode = driver_decides`: pure implicit split, without the
    /// budget forcing `auto` applies.
    pub split_driver_decides: bool,
    pub rate_control: RateControl,
    /// Lower `preset` when its estimated encode time misses the frame budget
    /// ([`frame_budget`]).
    pub frame_budget_guard: bool,
    /// Blocks a P-frame is sent in as its slices leave the encoder
    /// ([`crate::encoder_policy::slice_delivery`]), the same setting as AMF's.
    pub slice_blocks: u8,
    /// `qpMapMode` is the delta map from the start: the focus probe's own
    /// session. A stream turns it on when focus does.
    pub qp_map: bool,
    /// Per-block QP statistics for `encoder_focus_verify` and the probe.
    pub block_stats: bool,
    /// `stream_preset = lowest_latency`: caps D3D12 async submission overlap to
    /// one frame in flight (`d3d12_max_in_flight(true) == 1`).
    pub lowest_latency: bool,
}
impl Tuning {
    pub fn new(config: &Config, stream: &Negotiated) -> Result<Self> {
        let preset = crate::stream_preset::selected(config);
        let lowest_latency = preset.id == "lowest_latency";
        // Probes can pass raw host settings. Streams have already filled the
        // preset after applying overrides, so reuse their config unchanged.
        let mut config = std::borrow::Cow::Borrowed(config);
        if preset
            .settings
            .keys()
            .any(|key| config.get(key, "").is_empty())
        {
            crate::stream_preset::fill(config.to_mut());
        }
        // Foundation Sunshine's resolve_two_pass (src/nvenc/frame_budget.cpp).
        // Use the negotiated rate so 120000/1001 Hz also qualifies.
        let high_refresh = matches!(stream.codec, 1 | 2)
            && stream.fps_millihz() >= 119_880
            && config.boolean("nvenc_high_refresh", false);
        // An explicit pass count wins over the high-refresh default.
        let (default_pass, default_mode) = if high_refresh || lowest_latency {
            ("disabled", MULTI_PASS_DISABLED)
        } else {
            ("quarter_res", MULTI_PASS_QUARTER_RES)
        };
        let multipass = match unquote(config.get("nvenc_twopass", default_pass)) {
            "disabled" => MULTI_PASS_DISABLED,
            "quarter_res" => MULTI_PASS_QUARTER_RES,
            "full_res" => MULTI_PASS_FULL_RES,
            other => {
                butterpollo_config::config::fallback("nvenc_twopass", other, default_pass);
                default_mode
            }
        };
        let (split, split_driver_decides) = match unquote(config.get("nvenc_split_encode", "auto"))
        {
            "disabled" | "false" => (SPLIT_DISABLED, false),
            "auto" => (0, false),
            // Vibepollo's name for implicit split: the driver decides alone,
            // without the budget-forced split `auto` may apply.
            "driver_decides" => (0, true),
            "forced" | "enabled" | "true" => (1, false),
            // Foundation Sunshine's fixed strip counts; the driver encodes
            // fewer strips on a GPU with fewer NVENC engines.
            "two_strips" => (2, false),
            "three_strips" => (3, false),
            "four_strips" => (4, false),
            other => {
                butterpollo_config::config::fallback("nvenc_split_encode", other, "auto");
                (0, false)
            }
        };
        let rate_control = match unquote(config.get("nvenc_rate_control", "cbr")) {
            "cbr" => RateControl::Cbr,
            "vbr" => RateControl::Vbr {
                target_quality: config
                    .integer("nvenc_target_quality", 0)
                    .clamp(0, if stream.codec == 2 { 63 } else { 51 })
                    as u8,
                peak_percent: {
                    let value = unquote(config.get("nvenc_peak_bitrate_ratio", "1.5").trim());
                    match VBR_PEAKS.iter().find(|(name, _)| *name == value) {
                        Some((_, percent)) => *percent,
                        None => {
                            butterpollo_config::config::fallback(
                                "nvenc_peak_bitrate_ratio",
                                value,
                                "1.5",
                            );
                            VBR_PEAK_PERCENT
                        }
                    }
                },
            },
            other => {
                butterpollo_config::config::fallback("nvenc_rate_control", other, "cbr");
                RateControl::Cbr
            }
        };
        // Each codec's own value; 0 (the default) leaves the encoder's minimum alone.
        let min_qp = {
            let key = match stream.codec {
                0 => "nvenc_min_qp_h264",
                1 => "nvenc_min_qp_hevc",
                _ => "nvenc_min_qp_av1",
            };
            let qp = config
                .integer(key, 0)
                .clamp(0, if stream.codec == 2 { 255 } else { 51 }) as u32;
            (qp > 0).then_some(qp)
        };
        Ok(Self {
            preset: config.integer("nvenc_preset", 1).clamp(1, 7) as usize,
            multipass,
            vbv_increase: config.integer("nvenc_vbv_increase", 0).clamp(0, 400) as u32,
            weighted_prediction: config.boolean("nvenc_weighted_prediction", false),
            spatial_aq: config.boolean("nvenc_spatial_aq", true),
            temporal_aq: config.boolean("nvenc_temporal_aq", false),
            min_qp,
            cavlc: config.boolean("nvenc_h264_cavlc", false),
            filler: config.boolean("nvenc_insert_filler_data", false),
            split,
            split_driver_decides,
            rate_control,
            frame_budget_guard: true,
            slice_blocks: crate::encoder_policy::slice_delivery(stream),
            qp_map: false,
            block_stats: config.boolean("encoder_focus_verify", false),
            lowest_latency,
        })
    }
    /// Bounded D3D12 async submission overlap (`1..=2`) for this tuning.
    pub const fn d3d12_max_in_flight(&self) -> usize {
        d3d12_max_in_flight(self.lowest_latency)
    }
    /// Slices per frame when NVENC returns them as they finish: at least one
    /// per block, as AMF sets its slice count.
    pub fn subframe_slices(&self, slices: u32) -> u32 {
        u32::from(self.slice_blocks).max(slices).max(2)
    }
    /// H.264 and HEVC set a slice count only for several slices, or with
    /// split encoding off: a fixed slice mode keeps the driver from
    /// splitting a frame across NVENC engines (Foundation Sunshine). Drivers
    /// before API 12.2 always take it. `split` is the effective mode, which a
    /// budget-forced `auto` session may have raised to 1.
    pub fn slice_mode(&self, slices: u32, api: ApiVersion, split: u32) -> bool {
        slices > 1 || split == SPLIT_DISABLED || !api.modern_depth()
    }
    /// Recompute the one-frame VBV ceiling in bits from bitrate, frame rate and
    /// configured headroom (`vbv_increase` percent).
    pub fn vbv_bits(bitrate_kbps: u32, rate_millihz: u32, vbv_increase: u32) -> u32 {
        (u64::from(bitrate_kbps) * 1_000_000 * u64::from(100 + vbv_increase)
            / u64::from(rate_millihz.max(1))
            / 100)
            .min(u64::from(u32::MAX)) as u32
    }
    pub fn vbv(&self, bitrate_kbps: u32, rate_millihz: u32) -> u32 {
        Self::vbv_bits(bitrate_kbps, rate_millihz, self.vbv_increase)
    }
}

/// Estimated encode time per megapixel on one NVENC engine, by preset P1 to
/// P7, in milliseconds. Foundation Sunshine's calibration (src/nvenc/
/// frame_budget.cpp), rounded up to stay safe on older GPUs.
const ENCODE_MS_PER_MPIX: [f64; 8] = [0., 0.7, 0.8, 0.9, 1.0, 1.1, 1.2, 1.4];
/// The share of a frame interval encoding may take; capture, the game and
/// the network need the rest.
const BUDGET_SHARE: f64 = 0.65;
/// Throughput multiplier when split encoding spreads a frame over two NVENC engines (Ada).
const MULTI_ENGINE_SPEEDUP_2: f64 = 1.75;
/// Throughput multiplier when split encoding spreads a frame over three or more NVENC engines (Blackwell).
const MULTI_ENGINE_SPEEDUP_3: f64 = 2.45;

/// Effective split-encode throughput multiplier for `engines` NVENC engines.
pub const fn multi_engine_speedup(engines: u32) -> f64 {
    if engines >= 3 {
        MULTI_ENGINE_SPEEDUP_3
    } else if engines == 2 {
        MULTI_ENGINE_SPEEDUP_2
    } else {
        1.0
    }
}

/// What the frame budget guard decided for a session.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Budget {
    pub configured: usize,
    pub effective: usize,
    /// The encode time a frame may take.
    pub budget_ms: f64,
    /// The estimate at `effective`, and at `configured`.
    pub estimated_ms: f64,
    pub configured_ms: f64,
    /// Even P1 is estimated over the budget.
    pub over_at_floor: bool,
    /// Whether the estimate used the multi-engine speedup.
    pub split: bool,
    /// The NVENC engine count the estimate used.
    pub engines: u32,
}

/// Foundation Sunshine's frame budget guard: the slowest preset up to
/// `preset` whose estimated encode time fits [`BUDGET_SHARE`] of the frame
/// interval, P1 at the least. `split_at` says whether split-frame encoding is
/// expected to spread a candidate preset over `engines`; with the guard off
/// the preset stands and the numbers still say what it costs.
pub fn frame_budget(
    preset: usize,
    (width, height): (u32, u32),
    fps: f64,
    split_at: impl Fn(usize) -> bool,
    engines: u32,
    guard: bool,
) -> Budget {
    let configured = preset.clamp(1, 7);
    let engines = engines.max(1);
    let mut budget = Budget {
        configured,
        effective: configured,
        budget_ms: 0.,
        estimated_ms: 0.,
        configured_ms: 0.,
        over_at_floor: false,
        split: split_at(configured) && engines > 1,
        engines,
    };
    if fps.is_nan() || fps <= 0. || width == 0 || height == 0 {
        return budget;
    }
    budget.budget_ms = 1000. / fps * BUDGET_SHARE;
    let estimate = |preset: usize| {
        let speedup = if split_at(preset) && engines > 1 {
            multi_engine_speedup(engines)
        } else {
            1.
        };
        ENCODE_MS_PER_MPIX[preset] * f64::from(width) * f64::from(height) / 1e6 / speedup
    };
    budget.configured_ms = estimate(configured);
    let fitting = (1..=configured)
        .rev()
        .find(|&preset| estimate(preset) <= budget.budget_ms)
        .unwrap_or(1);
    budget.over_at_floor = estimate(fitting) > budget.budget_ms;
    if guard {
        budget.effective = fitting;
        budget.estimated_ms = estimate(fitting);
    } else {
        budget.estimated_ms = budget.configured_ms;
    }
    budget.split = split_at(budget.effective) && engines > 1;
    budget
}

/// Minimum bounded async submission depth on the D3D12 NVENC ring.
pub const D3D12_MIN_IN_FLIGHT: usize = 1;
/// Default bounded async submission depth on the D3D12 NVENC ring.
pub const D3D12_DEFAULT_IN_FLIGHT: usize = 2;
/// Maximum bounded async submission depth on the D3D12 NVENC ring.
pub const D3D12_MAX_IN_FLIGHT: usize = 2;

/// Bounded D3D12 async submission overlap: `1` in Lowest-latency mode so no
/// second picture queues behind an active encode, `2` by default so GPU
/// conversion of frame N+1 overlaps encoding of frame N without deep queue
/// build-up. Always clamped to `1..=2`.
pub const fn d3d12_max_in_flight(lowest_latency: bool) -> usize {
    let target = if lowest_latency {
        D3D12_MIN_IN_FLIGHT
    } else {
        D3D12_DEFAULT_IN_FLIGHT
    };
    if target < D3D12_MIN_IN_FLIGHT {
        D3D12_MIN_IN_FLIGHT
    } else if target > D3D12_MAX_IN_FLIGHT {
        D3D12_MAX_IN_FLIGHT
    } else {
        target
    }
}

/// `NV_ENC_MULTI_PASS_DISABLED` (`nvEncodeAPI.h:283`).
pub const MULTI_PASS_DISABLED: u32 = 0;
/// `NV_ENC_TWO_PASS_QUARTER_RESOLUTION` (`nvEncodeAPI.h:284`).
pub const MULTI_PASS_QUARTER_RES: u32 = 1;
/// `NV_ENC_TWO_PASS_FULL_RESOLUTION` (`nvEncodeAPI.h:285`).
pub const MULTI_PASS_FULL_RES: u32 = 2;

/// Effective `NV_ENC_RC_PARAMS::multiPass` after checking the frame budget
/// guard ceiling: when `frame_budget_guard` is active and even P1 is estimated
/// over budget (`budget.over_at_floor`), downgrade two-pass encoding to single
/// pass (`NV_ENC_MULTI_PASS_DISABLED`) to reclaim pass latency without
/// switching encoders.
pub const fn effective_multipass(configured: u32, frame_budget_guard: bool, budget: Budget) -> u32 {
    if frame_budget_guard && budget.over_at_floor && configured != MULTI_PASS_DISABLED {
        MULTI_PASS_DISABLED
    } else {
        configured
    }
}

/// Whether SDK 13.0 opt-in temporal AQ (`NV_ENC_RC_PARAMS::enableTemporalAQ`,
/// `nvEncodeAPI.h:1572`) is eligible on a low-latency session: strictly gated
/// on user opt-in, driver capability (`NV_ENC_CAPS_SUPPORT_TEMPORAL_AQ`,
/// `nvEncodeAPI.h:1104`), zero lookahead (`enable_lookahead == 0`), and zero
/// B-frames (`frame_interval_p == 1`).
pub const fn temporal_aq_allowed(
    requested: bool,
    driver_supported: bool,
    enable_lookahead: u32,
    frame_interval_p: i32,
) -> bool {
    requested && driver_supported && enable_lookahead == 0 && frame_interval_p == 1
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    AlreadyApplied,
    Invalidate { first: u64, last: u64 },
    Idr,
}

/// One retained reference frame entry tracked inside [`DpbTracker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DpbSlot {
    pub frame: u64,
    pub idr: bool,
    pub valid: bool,
}

/// Explicit decoded-picture-buffer (DPB) slot tracker matching the encoder's
/// retained reference depth (`maxNumRefFrames` / `maxNumRefFramesInDPB`).
///
/// Tracks which completed reference timestamps remain live in the DPB and which
/// were already invalidated via `nvEncInvalidateRefFrames`, so recovery calls
/// invalidate only live retained DPB frames and avoid unnecessary IDR resets
/// whenever an older valid anchor still survives in the DPB.
#[derive(Clone, Debug, Default)]
pub struct DpbTracker {
    capacity: u32,
    slots: VecDeque<DpbSlot>,
}

impl DpbTracker {
    pub fn new(capacity: u32) -> Self {
        Self {
            capacity,
            slots: VecDeque::with_capacity(capacity as usize),
        }
    }

    pub fn set_capacity(&mut self, capacity: u32) {
        self.capacity = capacity;
        self.evict_excess();
    }

    pub fn capacity(&self) -> u32 {
        self.capacity
    }

    pub fn is_tracking(&self) -> bool {
        self.capacity > 0 && !self.slots.is_empty()
    }

    /// Record a completed frame in the DPB. An IDR clears prior GOP references;
    /// inter frames push into the bounded live DPB, evicting the oldest slot
    /// once live entries exceed `capacity`.
    pub fn record(&mut self, frame: u64, idr: bool) {
        if self.capacity == 0 || frame == 0 {
            return;
        }
        if idr {
            self.slots.clear();
        } else if self.slots.back().is_some_and(|slot| slot.frame == frame) {
            return;
        }
        self.slots.push_back(DpbSlot {
            frame,
            idr,
            valid: true,
        });
        self.evict_excess();
    }

    /// Mark retained DPB frames in `first..=last` invalid and remove them from
    /// the live DPB, returning the exact timestamps that were live and needed
    /// invalidation.
    pub fn invalidate_range(&mut self, first: u64, last: u64) -> Vec<u64> {
        let mut removed = Vec::new();
        self.slots.retain(|slot| {
            if slot.valid && slot.frame >= first && slot.frame <= last {
                removed.push(slot.frame);
                false
            } else {
                true
            }
        });
        removed
    }

    /// Whether at least one valid reference anchor strictly older than `first`
    /// remains live in the DPB after invalidating `first..=last`.
    pub fn has_valid_anchor_before(&self, first: u64) -> bool {
        self.slots
            .iter()
            .any(|slot| slot.valid && slot.frame < first)
    }

    /// Live retained DPB timestamps inside `first..=last`, in ascending order.
    pub fn retained_in_range(&self, first: u64, last: u64) -> Vec<u64> {
        self.slots
            .iter()
            .filter(|slot| slot.valid && slot.frame >= first && slot.frame <= last)
            .map(|slot| slot.frame)
            .collect()
    }

    /// Number of valid reference frames currently retained in the DPB.
    pub fn valid_count(&self) -> usize {
        self.slots.iter().filter(|slot| slot.valid).count()
    }

    /// Live retained frame timestamps in ascending order.
    pub fn valid_frames(&self) -> Vec<u64> {
        self.slots
            .iter()
            .filter(|slot| slot.valid)
            .map(|slot| slot.frame)
            .collect()
    }

    fn evict_excess(&mut self) {
        let limit = self.capacity as usize;
        while self.slots.len() > limit {
            self.slots.pop_front();
        }
    }
}

#[derive(Default)]
pub struct References {
    last: u64,
    last_idr: u64,
    covered: Option<(u64, u64)>,
    confirmation: bool,
    dpb: DpbTracker,
}
impl References {
    pub fn with_capacity(retained: u32) -> Self {
        Self {
            dpb: DpbTracker::new(retained),
            ..Self::default()
        }
    }
    pub fn set_capacity(&mut self, retained: u32) {
        self.dpb.set_capacity(retained);
    }
    pub fn dpb(&self) -> &DpbTracker {
        &self.dpb
    }
    pub fn completed(&mut self, frame: u64, idr: bool) {
        self.last = frame;
        if idr {
            self.last_idr = frame;
            self.covered = None;
            self.confirmation = false;
        }
        self.dpb.record(frame, idr);
    }
    /// Exact frame timestamps inside `first..=last` to pass to
    /// `nvEncInvalidateRefFrames`. When DPB tracking is enabled, only live
    /// retained DPB slots are returned.
    pub fn retained_in_range(&self, first: u64, last: u64) -> Vec<u64> {
        if self.dpb.is_tracking() {
            self.dpb.retained_in_range(first, last)
        } else if first <= last {
            (first..=last).collect()
        } else {
            Vec::new()
        }
    }
    pub fn plan(&self, first: u64, last: u64, retained: u32, supported: bool) -> Recovery {
        if !supported || first == 0 || last < first || last > self.last {
            return Recovery::Idr;
        }
        // Delayed feedback for an older GOP cannot poison the current one.
        // A lost IDR itself has no retained independent anchor.
        if last < self.last_idr {
            return Recovery::AlreadyApplied;
        }
        if first <= self.last_idr {
            return Recovery::Idr;
        }
        if self
            .covered
            .is_some_and(|(start, end)| first >= start && last <= end)
        {
            return Recovery::AlreadyApplied;
        }
        if self.dpb.is_tracking() {
            if !self.dpb.has_valid_anchor_before(first) {
                return Recovery::Idr;
            }
            if self.dpb.retained_in_range(first, last).is_empty() {
                return Recovery::AlreadyApplied;
            }
            let live = self.dpb.retained_in_range(first, self.last);
            return match (live.first().copied(), live.last().copied()) {
                (Some(inv_first), Some(inv_last)) => Recovery::Invalidate {
                    first: inv_first,
                    last: inv_last,
                },
                _ => Recovery::AlreadyApplied,
            };
        }
        if self.last.saturating_sub(first).saturating_add(1) >= u64::from(retained) {
            return Recovery::Idr;
        }
        Recovery::Invalidate {
            first,
            last: self.last,
        }
    }
    pub fn applied(&mut self, first: u64, last: u64) {
        self.covered = match self.covered {
            Some((prev_start, prev_end))
                if first <= prev_end.saturating_add(1) && last >= prev_start =>
            {
                Some((prev_start.min(first), prev_end.max(last)))
            }
            _ => Some((first, last)),
        };
        self.confirmation = true;
        self.dpb.invalidate_range(first, last);
    }
    pub fn confirmation(&mut self, idr: bool) -> bool {
        let pending = std::mem::take(&mut self.confirmation);
        pending && !idr
    }
    /// What [`Self::confirmation`] returns for the next frame, without taking it.
    pub fn confirming(&self, idr: bool) -> bool {
        self.confirmation && !idr
    }
}

#[cfg(test)]
mod tests;
