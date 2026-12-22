//! oneVPL encoder parameters, extended buffers, and pure rate-control helpers.

#![allow(non_upper_case_globals)]

use anyhow::{Result, bail, ensure};
use butterpollo_media_policy::rtsp::Negotiated;
use butterpollo_win_abi::qsv::*;
use std::mem::{size_of, zeroed};

/// The oneVPL status values this backend interprets.
pub(super) const OK: mfxStatus = mfxStatus_MFX_ERR_NONE;
pub(super) const ERR_NOT_ENOUGH_BUFFER: mfxStatus = mfxStatus_MFX_ERR_NOT_ENOUGH_BUFFER;
pub(super) const ERR_MORE_DATA: mfxStatus = mfxStatus_MFX_ERR_MORE_DATA;
pub(super) const ERR_DEVICE_LOST: mfxStatus = mfxStatus_MFX_ERR_DEVICE_LOST;
pub(super) const ERR_GPU_HANG: mfxStatus = mfxStatus_MFX_ERR_GPU_HANG;
pub(super) const WRN_IN_EXECUTION: mfxStatus = mfxStatus_MFX_WRN_IN_EXECUTION;
pub(super) const WRN_DEVICE_BUSY: mfxStatus = mfxStatus_MFX_WRN_DEVICE_BUSY;
pub(super) const WRN_PARTIAL_ACCELERATION: mfxStatus = mfxStatus_MFX_WRN_PARTIAL_ACCELERATION;

pub(super) fn status_name(status: mfxStatus) -> &'static str {
    match status {
        mfxStatus_MFX_ERR_NONE => "MFX_ERR_NONE",
        mfxStatus_MFX_ERR_UNKNOWN => "MFX_ERR_UNKNOWN",
        mfxStatus_MFX_ERR_NULL_PTR => "MFX_ERR_NULL_PTR",
        mfxStatus_MFX_ERR_UNSUPPORTED => "MFX_ERR_UNSUPPORTED",
        mfxStatus_MFX_ERR_MEMORY_ALLOC => "MFX_ERR_MEMORY_ALLOC",
        mfxStatus_MFX_ERR_NOT_ENOUGH_BUFFER => "MFX_ERR_NOT_ENOUGH_BUFFER",
        mfxStatus_MFX_ERR_INVALID_HANDLE => "MFX_ERR_INVALID_HANDLE",
        mfxStatus_MFX_ERR_LOCK_MEMORY => "MFX_ERR_LOCK_MEMORY",
        mfxStatus_MFX_ERR_NOT_INITIALIZED => "MFX_ERR_NOT_INITIALIZED",
        mfxStatus_MFX_ERR_NOT_FOUND => "MFX_ERR_NOT_FOUND",
        mfxStatus_MFX_ERR_MORE_DATA => "MFX_ERR_MORE_DATA",
        mfxStatus_MFX_ERR_MORE_SURFACE => "MFX_ERR_MORE_SURFACE",
        mfxStatus_MFX_ERR_ABORTED => "MFX_ERR_ABORTED",
        mfxStatus_MFX_ERR_DEVICE_LOST => "MFX_ERR_DEVICE_LOST",
        mfxStatus_MFX_ERR_INCOMPATIBLE_VIDEO_PARAM => "MFX_ERR_INCOMPATIBLE_VIDEO_PARAM",
        mfxStatus_MFX_ERR_INVALID_VIDEO_PARAM => "MFX_ERR_INVALID_VIDEO_PARAM",
        mfxStatus_MFX_ERR_UNDEFINED_BEHAVIOR => "MFX_ERR_UNDEFINED_BEHAVIOR",
        mfxStatus_MFX_ERR_DEVICE_FAILED => "MFX_ERR_DEVICE_FAILED",
        mfxStatus_MFX_ERR_MORE_BITSTREAM => "MFX_ERR_MORE_BITSTREAM",
        mfxStatus_MFX_ERR_GPU_HANG => "MFX_ERR_GPU_HANG",
        mfxStatus_MFX_ERR_REALLOC_SURFACE => "MFX_ERR_REALLOC_SURFACE",
        mfxStatus_MFX_ERR_RESOURCE_MAPPED => "MFX_ERR_RESOURCE_MAPPED",
        mfxStatus_MFX_ERR_NOT_IMPLEMENTED => "MFX_ERR_NOT_IMPLEMENTED",
        mfxStatus_MFX_ERR_MORE_EXTBUFFER => "MFX_ERR_MORE_EXTBUFFER",
        mfxStatus_MFX_WRN_IN_EXECUTION => "MFX_WRN_IN_EXECUTION",
        mfxStatus_MFX_WRN_DEVICE_BUSY => "MFX_WRN_DEVICE_BUSY",
        mfxStatus_MFX_WRN_VIDEO_PARAM_CHANGED => "MFX_WRN_VIDEO_PARAM_CHANGED",
        mfxStatus_MFX_WRN_PARTIAL_ACCELERATION => "MFX_WRN_PARTIAL_ACCELERATION",
        mfxStatus_MFX_WRN_INCOMPATIBLE_VIDEO_PARAM => "MFX_WRN_INCOMPATIBLE_VIDEO_PARAM",
        mfxStatus_MFX_WRN_VALUE_NOT_CHANGED => "MFX_WRN_VALUE_NOT_CHANGED",
        mfxStatus_MFX_WRN_OUT_OF_RANGE => "MFX_WRN_OUT_OF_RANGE",
        mfxStatus_MFX_WRN_FILTER_SKIPPED => "MFX_WRN_FILTER_SKIPPED",
        mfxStatus_MFX_ERR_NONE_PARTIAL_OUTPUT => "MFX_ERR_NONE_PARTIAL_OUTPUT",
        mfxStatus_MFX_WRN_ALLOC_TIMEOUT_EXPIRED => "MFX_WRN_ALLOC_TIMEOUT_EXPIRED",
        _ => "unknown MFX status",
    }
}

fn status_hint(status: mfxStatus) -> &'static str {
    match status {
        mfxStatus_MFX_ERR_UNSUPPORTED | mfxStatus_MFX_ERR_NOT_IMPLEMENTED => {
            " (this GPU or driver does not support the requested encoder)"
        }
        mfxStatus_MFX_ERR_INCOMPATIBLE_VIDEO_PARAM | mfxStatus_MFX_ERR_INVALID_VIDEO_PARAM => {
            " (the requested stream parameters are not supported)"
        }
        mfxStatus_MFX_ERR_DEVICE_LOST | mfxStatus_MFX_ERR_GPU_HANG => {
            " (the Intel graphics device was lost or stopped responding)"
        }
        mfxStatus_MFX_WRN_PARTIAL_ACCELERATION => {
            " (the driver would use software or partial acceleration, which Quick Sync refuses)"
        }
        _ => "",
    }
}

pub(super) fn mfx_error(status: mfxStatus, operation: &'static str) -> anyhow::Error {
    anyhow::anyhow!(
        "Intel Quick Sync {operation} failed: {}{} ({status})",
        status_name(status),
        status_hint(status)
    )
}

// bindgen emits signed C enums for MSVC and unsigned ones for MinGW.
// oneVPL consumes the same 32-bit pattern for codec, format and buffer IDs.
fn vpl_id(value: impl Into<i64>) -> u32 {
    value.into() as u32
}

pub(super) fn codec_id(codec: u8) -> Result<u32> {
    Ok(match codec {
        0 => vpl_id(MFX_CODEC_AVC),
        1 => vpl_id(MFX_CODEC_HEVC),
        2 => vpl_id(MFX_CODEC_AV1),
        _ => bail!("Intel Quick Sync does not encode this codec"),
    })
}

pub(super) fn codec_profile(coded: &Negotiated) -> Result<u16> {
    let ten = coded.ten_bit();
    Ok(match coded.codec {
        0 if ten => bail!("Intel Quick Sync H.264 does not encode 10-bit streams"),
        0 => MFX_PROFILE_AVC_HIGH as u16,
        1 if ten => MFX_PROFILE_HEVC_MAIN10 as u16,
        1 => MFX_PROFILE_HEVC_MAIN as u16,
        2 => MFX_PROFILE_AV1_MAIN as u16,
        _ => bail!("Intel Quick Sync does not encode this codec"),
    })
}

pub(super) fn fourcc(coded: &Negotiated) -> u32 {
    if coded.ten_bit() {
        vpl_id(MFX_FOURCC_P010)
    } else {
        vpl_id(MFX_FOURCC_NV12)
    }
}

/// The coded picture's own settings: packed 4:4:4 streams code a larger
/// 4:2:0 picture, as the AMF and NVENC backends do.
pub(super) fn coded_config(config: &Negotiated) -> Result<Negotiated> {
    config.validate()?;
    if config.yuv444 {
        bail!("Intel Quick Sync supports only 4:2:0; turn off YUV 4:4:4 or use PyroWave for 4:4:4");
    }
    if config.codec > 2 {
        bail!("Intel Quick Sync does not encode PyroWave streams");
    }
    let mut coded = config.clone();
    if config.chroma_packing != 0 {
        (coded.width, coded.height) = config.coded_size();
        coded.sdr_10bit = config.ten_bit();
        coded.hdr = false;
        coded.csc_mode = 3;
        coded.chroma_packing = 0;
    }
    if coded.ten_bit() && coded.codec == 0 {
        bail!("Intel Quick Sync H.264 does not encode 10-bit or HDR streams");
    }
    if coded.width == 0
        || coded.height == 0
        || !coded.width.is_multiple_of(2)
        || !coded.height.is_multiple_of(2)
    {
        bail!("Intel Quick Sync requires an even, nonzero picture size for NV12/P010");
    }
    if coded.width > 65520 || coded.height > 65520 {
        bail!(
            "Intel Quick Sync cannot encode a {}x{} picture",
            coded.width,
            coded.height
        );
    }
    Ok(coded)
}

/// The scaled CBR fields. BRC values are 16-bit and scaled by
/// `BRCParamMultiplier`, so high bitrates stay representable without changing
/// the requested rate materially.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RateFields {
    pub(super) multiplier: u16,
    pub(super) initial_delay_kb: u16,
    pub(super) buffer_size_kb: u16,
    pub(super) target_kbps: u16,
    pub(super) max_kbps: u16,
}

/// How many frames of CBR VBV buffer each stream preset requests:
/// - `lowest_latency`: 1 frame (`frame_kb`) for tightest latency ceiling.
/// - `reference`: 5 frames (`frame_kb * 5`, matching NVENC's `+400%` headroom) so
///   complex keyframes keep detail without hitting a 2-frame cap.
/// - `balanced` / `workstation` (default): 2 frames (`frame_kb * 2`).
fn vbv_frames_for_preset(stream_preset: &str) -> u64 {
    match stream_preset {
        "lowest_latency" => 1,
        "reference" => 5,
        _ => 2,
    }
}

pub(super) fn rate_fields(bitrate_kbps: u32, fps_millihz: u32, stream_preset: &str) -> RateFields {
    let bitrate = bitrate_kbps.max(1);
    let multiplier = bitrate.div_ceil(60_000).clamp(1, 65_535) as u16;
    let scale = u32::from(multiplier);
    // Both TargetKbps and MaxKbps are ceilings supplied by the stream.
    // Quantize down by less than one unit instead of exceeding either.
    let field = (bitrate / scale).clamp(1, 65_535) as u16;
    let fps = u64::from(fps_millihz.max(1000));
    let frame_kb = ((u64::from(bitrate) * 1000).div_ceil(8 * fps)).max(1);
    let vbv_frames = vbv_frames_for_preset(stream_preset);
    let buffer_actual = frame_kb
        .saturating_mul(vbv_frames)
        .min(u64::from(u16::MAX) * u64::from(scale));
    let buffer_size_kb = (buffer_actual.div_ceil(u64::from(scale)) as u32).clamp(1, 65_535) as u16;
    let initial_delay_kb = (buffer_size_kb / 2).max(1);
    RateFields {
        multiplier,
        initial_delay_kb,
        buffer_size_kb,
        target_kbps: field,
        max_kbps: field,
    }
}

pub(super) fn frame_info(coded: &Negotiated) -> mfxFrameInfo {
    let mut info: mfxFrameInfo = unsafe {
        // SAFETY: mfxFrameInfo is a plain C struct of integers and nested unions; all-zero is a
        // valid empty initializer before the fields below are filled.
        zeroed()
    };
    info.BitDepthLuma = if coded.ten_bit() { 10 } else { 8 };
    info.BitDepthChroma = info.BitDepthLuma;
    // D3D11 P010 stores its ten significant bits in the high bits of each word.
    info.Shift = u16::from(coded.ten_bit());
    info.FourCC = fourcc(coded);
    info.__bindgen_anon_1 = mfxFrameInfo__bindgen_ty_1 {
        __bindgen_anon_1: mfxFrameInfo__bindgen_ty_1__bindgen_ty_1 {
            Width: coded.width.next_multiple_of(16) as u16,
            Height: coded.height.next_multiple_of(16) as u16,
            CropX: 0,
            CropY: 0,
            CropW: coded.width as u16,
            CropH: coded.height as u16,
        },
    };
    info.FrameRateExtN = coded.fps_millihz();
    info.FrameRateExtD = 1000;
    info.PicStruct = MFX_PICSTRUCT_PROGRESSIVE as u16;
    info.ChromaFormat = MFX_CHROMAFORMAT_YUV420 as u16;
    info
}

/// Extended buffers attached to the encoder's initial and reset parameters.
pub(super) struct ExtBuffers {
    coding: mfxExtCodingOption,
    coding2: mfxExtCodingOption2,
    coding3: mfxExtCodingOption3,
    signal: mfxExtVideoSignalInfo,
    reset: mfxExtEncoderResetOption,
}

impl ExtBuffers {
    pub(super) fn new(coded: &Negotiated) -> Self {
        // SAFETY: every extension buffer is a C struct of integers and arrays; zeroing gives
        // reserved fields their documented zero value before the used fields are set.
        let mut ext: Self = unsafe { zeroed() };
        ext.coding.Header = mfxExtBuffer {
            BufferId: vpl_id(MFX_EXTBUFF_CODING_OPTION),
            BufferSz: size_of::<mfxExtCodingOption>() as u32,
        };
        ext.coding.NalHrdConformance = MFX_CODINGOPTION_OFF as u16;
        ext.coding.PicTimingSEI = MFX_CODINGOPTION_OFF as u16;

        ext.coding2.Header = mfxExtBuffer {
            BufferId: vpl_id(MFX_EXTBUFF_CODING_OPTION2),
            BufferSz: size_of::<mfxExtCodingOption2>() as u32,
        };
        ext.coding2.IntRefType = MFX_REFRESH_NO as u16;
        ext.coding2.BRefType = MFX_B_REF_OFF as u16;
        ext.coding2.AdaptiveI = MFX_CODINGOPTION_OFF as u16;
        ext.coding2.AdaptiveB = MFX_CODINGOPTION_OFF as u16;
        if coded.codec == 0 {
            ext.coding2.RepeatPPS = MFX_CODINGOPTION_ON as u16;
        }
        ext.coding2.BufferingPeriodSEI = MFX_BPSEI_DEFAULT as u16;

        ext.coding3.Header = mfxExtBuffer {
            BufferId: vpl_id(MFX_EXTBUFF_CODING_OPTION3),
            BufferSz: size_of::<mfxExtCodingOption3>() as u32,
        };
        ext.coding3.ScenarioInfo = MFX_SCENARIO_GAME_STREAMING as u16;
        ext.coding3.ContentInfo = MFX_CONTENT_FULL_SCREEN_VIDEO as u16;
        // LowDelayBRC is for VBR/VCM. Keep CBR and HRD options consistent.
        if coded.codec == 1 {
            ext.coding3.GPB = MFX_CODINGOPTION_OFF as u16;
        }

        ext.signal.Header = mfxExtBuffer {
            BufferId: vpl_id(MFX_EXTBUFF_VIDEO_SIGNAL_INFO),
            BufferSz: size_of::<mfxExtVideoSignalInfo>() as u32,
        };
        ext.signal.VideoFormat = 5; // unspecified in H.264/HEVC/AV1 VUI
        ext.signal.VideoFullRange = u16::from(coded.full_range());
        ext.signal.ColourDescriptionPresent = 1;
        ext.signal.ColourPrimaries = if coded.hdr || coded.color_matrix() == 2 {
            9 // BT.2020
        } else if coded.color_matrix() == 0 {
            6 // SMPTE 170M
        } else {
            1 // BT.709
        };
        ext.signal.TransferCharacteristics = if coded.hlg() {
            18 // ARIB STD-B67 HLG
        } else if coded.hdr {
            16 // SMPTE ST 2084 PQ
        } else {
            match coded.color_matrix() {
                0 => 6,  // SMPTE 170M
                2 => 14, // BT.2020 10-bit
                _ => 1,  // BT.709
            }
        };
        ext.signal.MatrixCoefficients = match coded.color_matrix() {
            0 => 6,
            2 => 9,
            _ => 1,
        };

        ext.reset = reset_option();
        ext.reset.StartNewSequence = MFX_CODINGOPTION_ON as u16;
        ext
    }

    /// Stable pointers to the attached buffers. The returned array must stay
    /// alive while the parameter pointing to it is used.
    pub(super) fn pointers(
        &mut self,
        codec: u8,
        coding1: bool,
        coding2: bool,
        coding3: bool,
        reset: bool,
    ) -> ([*mut mfxExtBuffer; 5], u16) {
        let mut ptrs = [std::ptr::null_mut(); 5];
        let mut count = 0;
        // AV1 has neither NAL units nor PPS headers.
        if codec != 2 {
            if coding1 {
                ptrs[count] = &raw mut self.coding.Header;
                count += 1;
            }
            if coding2 {
                ptrs[count] = &raw mut self.coding2.Header;
                count += 1;
            }
        }
        if coding3 {
            ptrs[count] = &raw mut self.coding3.Header;
            count += 1;
        }
        ptrs[count] = &raw mut self.signal.Header;
        count += 1;
        if reset {
            ptrs[count] = &raw mut self.reset.Header;
            count += 1;
        }
        (ptrs, count as u16)
    }
}

/// Query mode 1 expects the option header with all other fields zero.
pub(super) fn reset_option() -> mfxExtEncoderResetOption {
    mfxExtEncoderResetOption {
        Header: mfxExtBuffer {
            BufferId: vpl_id(MFX_EXTBUFF_ENCODER_RESET_OPTION),
            BufferSz: size_of::<mfxExtEncoderResetOption>() as u32,
        },
        StartNewSequence: 0,
        reserved: [0; 11],
    }
}

pub(super) fn video_param(
    coded: &Negotiated,
    bitrate_kbps: u32,
    stream_preset: &str,
) -> Result<mfxVideoParam> {
    let rate = rate_fields(bitrate_kbps, coded.fps_millihz(), stream_preset);
    let mut mfx: mfxInfoMFX = unsafe {
        // SAFETY: mfxInfoMFX is a C struct of integer fields and unions; zeroing initializes its
        // reserved fields and the unused decode/JPEG union members.
        zeroed()
    };
    mfx.BRCParamMultiplier = rate.multiplier;
    mfx.FrameInfo = frame_info(coded);
    mfx.CodecId = codec_id(coded.codec)?;
    mfx.CodecProfile = codec_profile(coded)?;
    mfx.CodecLevel = MFX_LEVEL_UNKNOWN as u16;
    mfx.NumThread = 0;
    mfx.__bindgen_anon_1 = mfxInfoMFX__bindgen_ty_1 {
        __bindgen_anon_1: mfxInfoMFX__bindgen_ty_1__bindgen_ty_1 {
            TargetUsage: MFX_TARGETUSAGE_BEST_SPEED as u16,
            GopPicSize: u16::MAX,
            GopRefDist: 1,
            GopOptFlag: MFX_GOP_CLOSED as u16,
            IdrInterval: if coded.codec == 1 { 1 } else { 0 },
            RateControlMethod: MFX_RATECONTROL_CBR as u16,
            __bindgen_anon_1: mfxInfoMFX__bindgen_ty_1__bindgen_ty_1__bindgen_ty_1 {
                InitialDelayInKB: rate.initial_delay_kb,
            },
            BufferSizeInKB: rate.buffer_size_kb,
            __bindgen_anon_2: mfxInfoMFX__bindgen_ty_1__bindgen_ty_1__bindgen_ty_2 {
                TargetKbps: rate.target_kbps,
            },
            __bindgen_anon_3: mfxInfoMFX__bindgen_ty_1__bindgen_ty_1__bindgen_ty_3 {
                MaxKbps: rate.max_kbps,
            },
            NumSlice: coded.slices.clamp(1, 16) as u16,
            // RTSP's maxNumReferenceFrames is a decoder limit. Zero leaves
            // the choice to the driver only if the client set no ceiling.
            NumRefFrame: coded.references as u16,
            EncodedOrder: 0,
        },
    };
    let mut param: mfxVideoParam = unsafe {
        // SAFETY: mfxVideoParam is a C struct of integer fields and a union; zeroing initializes
        // reserved fields before the encoding member is written.
        zeroed()
    };
    param.AsyncDepth = 1;
    param.__bindgen_anon_1 = mfxVideoParam__bindgen_ty_1 { mfx };
    param.IOPattern = MFX_IOPATTERN_IN_SYSTEM_MEMORY as u16;
    Ok(param)
}

/// Check both the corrected Query result and the encoder's working parameters
/// after Init or Reset. Return the actual CBR target in Kbps, including scaling.
pub(super) fn validate_param(
    param: &mfxVideoParam,
    coded: &Negotiated,
    requested_kbps: u32,
    stream_preset: &str,
) -> Result<u32> {
    // SAFETY: the caller passes the encoding variant of mfxVideoParam.
    let mfx = unsafe { param.__bindgen_anon_1.mfx };
    let frame = mfx.FrameInfo;
    // SAFETY: progressive video uses the frame geometry and encoding variants.
    let (info, enc) = unsafe {
        (
            frame.__bindgen_anon_1.__bindgen_anon_1,
            mfx.__bindgen_anon_1.__bindgen_anon_1,
        )
    };
    ensure!(
        mfx.CodecId == codec_id(coded.codec)? && mfx.CodecProfile == codec_profile(coded)?,
        "Intel Quick Sync changed the requested codec or profile"
    );
    let depth = if coded.ten_bit() { 10 } else { 8 };
    ensure!(
        param.IOPattern == MFX_IOPATTERN_IN_SYSTEM_MEMORY as u16
            && frame.FourCC == fourcc(coded)
            && frame.ChromaFormat == MFX_CHROMAFORMAT_YUV420 as u16
            && frame.PicStruct == MFX_PICSTRUCT_PROGRESSIVE as u16
            && frame.Shift == u16::from(coded.ten_bit())
            && frame.BitDepthLuma == depth
            && frame.BitDepthChroma == depth,
        "Intel Quick Sync changed the requested {depth}-bit 4:2:0 system-memory input format"
    );
    ensure!(
        u32::from(info.Width) == coded.width.next_multiple_of(16)
            && u32::from(info.Height) == coded.height.next_multiple_of(16)
            && info.CropX == 0
            && info.CropY == 0
            && u32::from(info.CropW) == coded.width
            && u32::from(info.CropH) == coded.height,
        "Intel Quick Sync does not support {}x{} (the driver requires {}x{})",
        coded.width,
        coded.height,
        info.Width,
        info.Height
    );
    // Drivers may normalize 59.940 Hz to 60000/1001. Compare at the
    // precision negotiated by the client.
    let denominator = u64::from(frame.FrameRateExtD);
    ensure!(
        denominator != 0
            && (u64::from(frame.FrameRateExtN) * 1000 + denominator / 2) / denominator
                == u64::from(coded.fps_millihz()),
        "Intel Quick Sync changed the requested frame rate"
    );
    ensure!(
        param.AsyncDepth == 1 && enc.GopRefDist == 1 && enc.EncodedOrder == 0,
        "Intel Quick Sync cannot keep the requested low-delay encoding order"
    );
    ensure!(
        coded.references == 0 || (1..=coded.references).contains(&u32::from(enc.NumRefFrame)),
        "Intel Quick Sync returned {} references for a client limit of {}",
        enc.NumRefFrame,
        coded.references
    );
    ensure!(
        enc.RateControlMethod == MFX_RATECONTROL_CBR as u16,
        "Intel Quick Sync did not accept constant bitrate encoding"
    );
    let scale = u32::from(mfx.BRCParamMultiplier.max(1));
    // SAFETY: CBR selects the bitrate members of both unions.
    let (target, maximum) = unsafe {
        (
            u32::from(enc.__bindgen_anon_2.TargetKbps) * scale,
            u32::from(enc.__bindgen_anon_3.MaxKbps) * scale,
        )
    };
    let rate = rate_fields(requested_kbps, coded.fps_millihz(), stream_preset);
    // A zero MaxKbps is unspecified in CBR. Any explicit maximum must
    // respect the wire budget, including when a driver changes the scale.
    ensure!(
        target == u32::from(rate.target_kbps) * u32::from(rate.multiplier)
            && (maximum == 0 || (target..=requested_kbps).contains(&maximum)),
        "Intel Quick Sync returned a {target} Kbps target and {maximum} Kbps maximum for a {requested_kbps} Kbps request"
    );
    Ok(target)
}

/// Reuses the encoder's initialized parameter set for a rate change, updating
/// only the scaled CBR fields so Reset does not lose profile/level choices the
/// runtime accepted during Query/Init.
pub(super) fn reset_param(
    base: &mfxVideoParam,
    coded: &Negotiated,
    bitrate_kbps: u32,
    stream_preset: &str,
) -> Result<mfxVideoParam> {
    let rate = rate_fields(bitrate_kbps, coded.fps_millihz(), stream_preset);
    let mut param = *base;
    param.ExtParam = std::ptr::null_mut();
    param.NumExtParam = 0;
    // SAFETY: `base` was produced by Query/Init for this codec, so its active `mfx` encoding
    // union is initialized; writing the same active fields keeps the union valid.
    unsafe {
        let mfx = &mut param.__bindgen_anon_1.mfx;
        mfx.BRCParamMultiplier = rate.multiplier;
        let enc = &mut mfx.__bindgen_anon_1.__bindgen_anon_1;
        enc.__bindgen_anon_1.InitialDelayInKB = rate.initial_delay_kb;
        enc.BufferSizeInKB = rate.buffer_size_kb;
        enc.__bindgen_anon_2.TargetKbps = rate.target_kbps;
        enc.__bindgen_anon_3.MaxKbps = rate.max_kbps;
    }
    Ok(param)
}

/// Whether Init/Query/Reset reported that the driver would not stay on the
/// hardware path. Software and partial acceleration are refused rather than
/// silently accepted.
pub(super) fn ensure_hardware(status: mfxStatus, operation: &'static str) -> Result<()> {
    if status == WRN_PARTIAL_ACCELERATION {
        bail!(
            "Intel Quick Sync {operation} refused software/partial acceleration (MFX_WRN_PARTIAL_ACCELERATION); hardware encoding is unavailable on this GPU or driver"
        );
    }
    if status < 0 {
        return Err(mfx_error(status, operation));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(codec: u8, ten: bool, yuv444: bool, chroma_packing: u8) -> Negotiated {
        Negotiated {
            width: 1920,
            height: 1080,
            fps: 60,
            codec,
            hdr: ten,
            yuv444,
            chroma_packing,
            ..Negotiated::default()
        }
    }

    #[test]
    fn rate_fields_scale_high_bitrates_inside_16_bit_fields() {
        let low = rate_fields(20_000, 60_000, "balanced");
        assert_eq!(low.multiplier, 1);
        assert_eq!(low.target_kbps, 20_000);
        assert_eq!(low.max_kbps, 20_000);
        assert!(low.buffer_size_kb >= 80);
        assert!(low.initial_delay_kb <= low.buffer_size_kb);

        let lowest = rate_fields(20_000, 60_000, "lowest_latency");
        let workstation = rate_fields(20_000, 60_000, "workstation");
        let reference = rate_fields(20_000, 60_000, "reference");
        assert_eq!(lowest.buffer_size_kb, 42);
        assert_eq!(workstation.buffer_size_kb, low.buffer_size_kb);
        assert_eq!(low.buffer_size_kb, 84);
        assert_eq!(reference.buffer_size_kb, 210);

        let max = rate_fields(2_000_000, 60_000, "balanced");
        assert!(max.multiplier > 1);
        let applied_max = u64::from(max.target_kbps) * u64::from(max.multiplier);
        assert!(applied_max <= 2_000_000 && 2_000_000 - applied_max < u64::from(max.multiplier));
        assert!(max.target_kbps > 0);
        assert!(max.max_kbps > 0);
        assert!(max.buffer_size_kb > 0);
        assert!(max.initial_delay_kb <= max.buffer_size_kb);

        // Low frame rates have a larger per-frame VBV and still fit the scaled field.
        let slow = rate_fields(2_000_000, 1_000, "balanced");
        assert!(u64::from(slow.buffer_size_kb) * u64::from(slow.multiplier) >= 250_000);
        let slow_ref = rate_fields(2_000_000, 1_000, "reference");
        assert!(slow_ref.buffer_size_kb > slow.buffer_size_kb);
    }

    #[test]
    fn coded_config_handles_packed_444_and_refuses_native_444() {
        let packed = stream(1, true, false, 1);
        let coded = coded_config(&packed).unwrap();
        assert_eq!((coded.width, coded.height), packed.coded_size());
        assert!(!coded.hdr);
        assert!(coded.sdr_10bit);
        assert_eq!(coded.chroma_packing, 0);
        assert_eq!(fourcc(&coded).to_le_bytes(), MFX_FOURCC_P010.to_le_bytes());
        assert_eq!(coded.codec, 1);
        assert_eq!(
            codec_profile(&coded).unwrap(),
            MFX_PROFILE_HEVC_MAIN10 as u16
        );

        let native_444 = stream(0, false, true, 0);
        assert!(coded_config(&native_444).is_err());
        let h264_10 = stream(0, true, false, 0);
        assert!(coded_config(&h264_10).is_err());
        let odd = Negotiated {
            width: 641,
            ..stream(1, false, false, 0)
        };
        assert!(coded_config(&odd).is_err());
    }

    #[test]
    fn video_param_is_low_latency_cbr_with_per_frame_keyframes() {
        let coded = coded_config(&stream(1, false, false, 0)).unwrap();
        let p = video_param(&coded, 20_000, "balanced").unwrap();
        // Read the active union member; `video_param` just wrote it.
        // SAFETY: the union was initialized with `mfx` above.
        let mfx = unsafe { p.__bindgen_anon_1.mfx };
        // SAFETY: `mfx` was initialized with its encoding union member above.
        let enc = unsafe { mfx.__bindgen_anon_1.__bindgen_anon_1 };
        assert_eq!(p.AsyncDepth, 1);
        assert_eq!(p.IOPattern, MFX_IOPATTERN_IN_SYSTEM_MEMORY as u16);
        assert_eq!(mfx.CodecId.to_le_bytes(), MFX_CODEC_HEVC.to_le_bytes());
        assert_eq!(mfx.CodecProfile, MFX_PROFILE_HEVC_MAIN as u16);
        assert_eq!(enc.GopRefDist, 1);
        assert_eq!(enc.RateControlMethod, MFX_RATECONTROL_CBR as u16);
        assert_eq!(enc.IdrInterval, 1);
        // SAFETY: the frame info union was initialized above.
        let info = unsafe { mfx.FrameInfo.__bindgen_anon_1.__bindgen_anon_1 };
        assert_eq!((info.Width, info.Height), (1920, 1088));
        assert_eq!((info.CropW, info.CropH), (1920, 1080));
        assert_eq!(
            mfx.FrameInfo.FourCC.to_le_bytes(),
            MFX_FOURCC_NV12.to_le_bytes()
        );
        assert_eq!(mfx.FrameInfo.FrameRateExtN, 60_000);
        assert_eq!(mfx.FrameInfo.FrameRateExtD, 1000);
    }

    #[test]
    fn client_limits_allow_equivalent_driver_rates_and_fewer_references() {
        let mut coded = stream(1, true, false, 0);
        coded.references = 2;
        coded.rate_millihz = 59_940;
        let mut param = video_param(&coded, 90_000, "balanced").unwrap();
        // SAFETY: video_param wrote the active encoding variant and CBR fields.
        unsafe {
            let mfx = &mut param.__bindgen_anon_1.mfx;
            mfx.FrameInfo.FrameRateExtN = 60_000;
            mfx.FrameInfo.FrameRateExtD = 1_001;
            mfx.BRCParamMultiplier = 3;
            let enc = &mut mfx.__bindgen_anon_1.__bindgen_anon_1;
            assert_eq!(enc.NumRefFrame, 2);
            enc.NumRefFrame = 1;
            enc.__bindgen_anon_2.TargetKbps = 30_000;
            enc.__bindgen_anon_3.MaxKbps = 30_000;
        }
        assert_eq!(
            validate_param(&param, &coded, 90_000, "balanced").unwrap(),
            90_000
        );
        let mut bad = param;
        bad.__bindgen_anon_1.mfx.FrameInfo.FrameRateExtD = 1_000;
        assert!(validate_param(&bad, &coded, 90_000, "balanced").is_err());
        bad = param;
        bad.__bindgen_anon_1
            .mfx
            .__bindgen_anon_1
            .__bindgen_anon_1
            .__bindgen_anon_3
            .MaxKbps = 30_001;
        assert!(validate_param(&bad, &coded, 90_000, "balanced").is_err());
        bad = param;
        bad.AsyncDepth = 2;
        assert!(validate_param(&bad, &coded, 90_000, "balanced").is_err());
    }

    #[test]
    fn extended_buffers_carry_color_and_low_latency_hints() {
        let coded = coded_config(&stream(2, true, false, 0)).unwrap();
        let mut ext = ExtBuffers::new(&coded);
        let (ptrs, count) = ext.pointers(coded.codec, true, true, true, false);
        assert_eq!(count, 2);
        assert!(ptrs[..count as usize].iter().all(|p| !p.is_null()));
        assert_eq!(ext.pointers(coded.codec, true, true, false, false).1, 1);
        assert_eq!(ext.signal.ColourDescriptionPresent, 1);
        assert_eq!(ext.signal.ColourPrimaries, 9);
        assert_eq!(ext.signal.TransferCharacteristics, 16);
        assert_eq!(ext.signal.MatrixCoefficients, 9);
        assert_eq!(frame_info(&coded).Shift, 1);
        let mut avc = ExtBuffers::new(&stream(0, false, false, 0));
        let (_, reset_count) = avc.pointers(0, true, true, true, true);
        assert_eq!(reset_count, 5);
        assert_eq!(avc.coding2.RepeatPPS, MFX_CODINGOPTION_ON as u16);
        assert_eq!(avc.pointers(0, true, true, false, false).1, 3);
        assert_eq!(avc.pointers(0, true, false, false, false).1, 2);
        assert_eq!(avc.pointers(0, false, false, false, false).1, 1);
    }
}
