//! NVENC API 12.2+ split-frame mutual-exclusion invariants, explicit DPB slot
//! tracking for `nvEncInvalidateRefFrames`, and intra-refresh coordination.
//!
//! Verified against `rust/windows/abi/include/nvEncodeAPI.h` (SDK 13.0):
//! - `NV_ENC_SPLIT_ENCODE_MODE` (`AUTO=0`, `AUTO_FORCED=1`, `TWO=2`, `THREE=3`,
//!   `FOUR=4`, `DISABLE=15`, lines 2219-2227)
//! - `NV_ENC_INITIALIZE_PARAMS::splitEncodeMode` mutual exclusions with H.264,
//!   HEVC `enableWeightedPrediction`, `enableSubFrameWrite`, and
//!   `enableOutputInVidmem` (lines 2246-2262)
//! - `NV_ENC_CAPS_SUPPORT_INTRA_REFRESH` (line 1014),
//!   `NV_ENC_CAPS_SINGLE_SLICE_INTRA_REFRESH` (line 1180),
//!   `NV_ENC_CONFIG_H264` / `NV_ENC_CONFIG_HEVC` intra-refresh fields
//!   (lines 1831-1869, 1935-1966)
//! - `NvEncInvalidateRefFrames(void* encoder, uint64_t invalidRefFrameTimeStamp)`
//!   (lines 4224-4255)

use super::{Recovery, SPLIT_DISABLED, Session};
use anyhow::{Result, bail};
use butterpollo_media_policy::nvenc::{ApiVersion, SplitContext, Tuning};
use butterpollo_win_abi::nvenc::*;
use std::time::Instant;

/// Periodic intra-refresh cycle length (frames) when enabled without slice
/// delivery (`intraRefreshCnt < intraRefreshPeriod`, `nvEncodeAPI.h:1867-1869`).
pub(super) const INTRA_REFRESH_PERIOD: u32 = 300;
pub(super) const INTRA_REFRESH_COUNT: u32 = 299;

/// Resolved split-frame encoding and subframe readback plan for a session.
#[derive(Clone, Copy, Debug)]
pub(super) struct SplitPlan {
    pub(super) engines: u32,
    pub(super) weighted: bool,
    pub(super) split: u32,
    pub(super) split_reason: &'static str,
    pub(super) subframe: bool,
    pub(super) subframe_slices: u32,
    pub(super) split_context: SplitContext,
}

/// Resolve engine count, weighted prediction, API 12.2+ `splitEncodeMode`, and
/// `enableSubFrameWrite` mutual exclusions (`nvEncodeAPI.h:2246-2261`).
pub(super) fn resolve_split_and_subframe(session: &Session, tuning: &Tuning) -> SplitPlan {
    let readback = tuning.slice_blocks > 0
        && session.stream.codec < 2
        && session.optional_cap(_NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_SUBFRAME_READBACK);
    let engines = session
        .cap(_NV_ENC_CAPS_NV_ENC_CAPS_NUM_ENCODER_ENGINES)
        .unwrap_or(1)
        .max(1) as u32;
    let weighted = tuning.weighted_prediction
        && session.d3d12.is_none()
        && session.optional_cap(_NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_WEIGHTED_PREDICTION);
    let split_capable = butterpollo_media_policy::nvenc::split_capable(
        session.stream.codec,
        session.api,
        engines,
        weighted,
    );
    let mut split = tuning.split;
    let mut split_reason = if split == SPLIT_DISABLED {
        "disabled"
    } else if split == 0 {
        if tuning.split_driver_decides {
            "driver_decides"
        } else {
            "implicit"
        }
    } else {
        "forced"
    };
    if !split_capable && split != SPLIT_DISABLED {
        split_reason = if session.stream.codec == 0 {
            "h264"
        } else if !session.api.modern_depth() {
            "api"
        } else if engines <= 1 {
            "one_engine"
        } else {
            "weighted"
        };
    } else if split == 0 && !tuning.split_driver_decides && session.stream.slices <= 1 {
        let one_engine = butterpollo_media_policy::nvenc::frame_budget(
            tuning.preset,
            (session.stream.width, session.stream.height),
            f64::from(session.stream.fps_millihz()) / 1000.,
            |_| false,
            engines,
            false,
        );
        if one_engine.configured_ms > one_engine.budget_ms {
            split = 1;
            split_reason = "budget";
        } else if butterpollo_media_policy::nvenc::split_pixel_rate_exceeded(
            session.stream.width,
            session.stream.height,
            session.stream.fps_millihz(),
        ) {
            split = 1;
            split_reason = "pixel_rate";
        }
    } else if split == 0 && session.stream.slices > 1 {
        split_reason = "client_slices";
    }

    // HEVC split encoding and subframe readback exclude each other
    // (`nvEncodeAPI.h:2258`). Split wins where it engages; otherwise slices
    // leave as they finish.
    let splits = SplitContext {
        codec: session.stream.codec,
        api: session.api,
        engines,
        weighted,
        subframe: false,
        slices: session.stream.slices,
        mode: split,
        height: session.stream.height,
    }
    .excludes_subframe(tuning.preset, tuning.frame_budget_guard);
    let subframe = readback && !splits && session.d3d12.is_none();

    if tuning.slice_blocks > 0 && session.stream.codec < 2 && session.d3d12.is_some() {
        tracing::info!(
            blocks = tuning.slice_blocks,
            "slice delivery is on, but NVENC on the D3D12 conversion returns whole frames; frames leave whole"
        );
    } else if readback && splits {
        tracing::info!(
            blocks = tuning.slice_blocks,
            "slice delivery is on, but HEVC split encoding uses this GPU's NVENC engines and cannot return slices as they finish; frames leave whole"
        );
    } else if tuning.slice_blocks > 0 && !subframe {
        tracing::warn!(
            blocks = tuning.slice_blocks,
            "slice delivery is on, but this NVENC driver cannot return a frame's slices as they finish; frames leave whole. Update the NVIDIA driver"
        );
    }

    let subframe_slices = if subframe {
        tuning.subframe_slices(session.stream.slices)
    } else {
        0
    };
    // AUTO (0) still lets the driver split HEVC at high resolutions.
    // Both subframe readback and weighted prediction exclude even that mode.
    let split = if session.stream.codec == 1 && (subframe || weighted) && session.api.modern_depth()
    {
        split_reason = if subframe { "subframe" } else { "weighted" };
        SPLIT_DISABLED
    } else {
        split
    };
    let split_context = SplitContext {
        codec: session.stream.codec,
        api: session.api,
        engines,
        weighted,
        subframe,
        slices: session.stream.slices,
        mode: split,
        height: session.stream.height,
    };

    SplitPlan {
        engines,
        weighted,
        split,
        split_reason,
        subframe,
        subframe_slices,
        split_context,
    }
}

/// Write `enableWeightedPrediction`, `splitEncodeMode`, `reportSliceOffsets`,
/// and `enableSubFrameWrite` into `init`, then audit every SDK 13.0 mutual
/// exclusion invariant before calling `nvEncInitializeEncoder`.
pub(super) fn apply_split_and_subframe(
    api: ApiVersion,
    codec: u8,
    plan: &SplitPlan,
    init: &mut NV_ENC_INITIALIZE_PARAMS,
) -> Result<()> {
    init.set_enableWeightedPrediction(u32::from(plan.weighted));
    if codec != 0 && api.modern_depth() {
        init.set_splitEncodeMode(plan.split);
    }
    init.set_reportSliceOffsets(u32::from(plan.subframe));
    init.set_enableSubFrameWrite(u32::from(plan.subframe));
    verify_split_invariants(api, codec, init)
}

/// Enforce `nvEncodeAPI.h:2246-2262` mutual-exclusion invariants for
/// `splitEncodeMode`, `enableSubFrameWrite`, `enableWeightedPrediction`,
/// `enableEncodeAsync`, and `enableOutputInVidmem`.
pub(super) fn verify_split_invariants(
    api: ApiVersion,
    codec: u8,
    init: &NV_ENC_INITIALIZE_PARAMS,
) -> Result<()> {
    let mode = init.splitEncodeMode();
    if init.enableSubFrameWrite() != 0 && init.enableEncodeAsync != 0 {
        bail!("NVENC enableSubFrameWrite/reportSliceOffsets requires enableEncodeAsync == 0");
    }
    if codec == 0 && mode != 0 {
        bail!("NVENC splitEncodeMode is not applicable to H.264 (got {mode})");
    }
    if !api.modern_depth() && mode != 0 {
        bail!(
            "NVENC splitEncodeMode requires API 12.2+ (got {mode} on {}.{})",
            api.0,
            api.1
        );
    }
    let split_active = mode != SPLIT_DISABLED && (mode != 0 || api.modern_depth());
    if codec == 1 && init.enableSubFrameWrite() != 0 && split_active {
        bail!("NVENC HEVC splitEncodeMode ({mode}) cannot combine with enableSubFrameWrite");
    }
    if codec == 1 && init.enableWeightedPrediction() != 0 && split_active {
        bail!("NVENC HEVC splitEncodeMode ({mode}) cannot combine with enableWeightedPrediction");
    }
    if init.enableOutputInVidmem() != 0 && split_active && mode != 0 {
        bail!("NVENC splitEncodeMode ({mode}) cannot combine with enableOutputInVidmem");
    }
    Ok(())
}

/// Resolved intra-refresh settings coordinated against slice delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct IntraRefreshPlan {
    pub(super) enabled: bool,
    pub(super) single_slice: bool,
    pub(super) period: u32,
    pub(super) count: u32,
}

/// Coordinate periodic intra-refresh when slice delivery (`subframe`) is off
/// (`nvEncodeAPI.h:1014,1180,1831-1869,1935-1966`).
pub(super) fn resolve_intra_refresh(session: &Session) -> IntraRefreshPlan {
    let enabled = session.stream.intra_refresh
        && !session.subframe
        && session.optional_cap(_NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_INTRA_REFRESH);
    let single_slice =
        enabled && session.optional_cap(_NV_ENC_CAPS_NV_ENC_CAPS_SINGLE_SLICE_INTRA_REFRESH);
    if session.stream.intra_refresh && session.subframe {
        tracing::warn!(
            "video_slice_delivery is on: intra refresh is off for this stream and a lost frame is recovered with a keyframe"
        );
    } else if session.stream.intra_refresh && !enabled {
        tracing::warn!(
            "NVENC intra-refresh unavailable; keeping IDR recovery, which can cause larger recovery frames. Reduce bitrate on lossy links or update the NVIDIA driver"
        );
    }
    IntraRefreshPlan {
        enabled,
        single_slice,
        period: if enabled { INTRA_REFRESH_PERIOD } else { 0 },
        count: if enabled { INTRA_REFRESH_COUNT } else { 0 },
    }
}

pub(super) fn apply_h264_intra_refresh(codec: &mut NV_ENC_CONFIG_H264, plan: IntraRefreshPlan) {
    codec.set_enableIntraRefresh(u32::from(plan.enabled));
    codec.set_singleSliceIntraRefresh(u32::from(plan.single_slice));
    if plan.enabled {
        debug_assert!(plan.count < plan.period);
        codec.intraRefreshPeriod = plan.period;
        codec.intraRefreshCnt = plan.count;
        codec.set_outputRecoveryPointSEI(1);
    }
}

pub(super) fn apply_hevc_intra_refresh(codec: &mut NV_ENC_CONFIG_HEVC, plan: IntraRefreshPlan) {
    codec.set_enableIntraRefresh(u32::from(plan.enabled));
    codec.set_singleSliceIntraRefresh(u32::from(plan.single_slice));
    if plan.enabled {
        debug_assert!(plan.count < plan.period);
        codec.intraRefreshPeriod = plan.period;
        codec.intraRefreshCnt = plan.count;
        codec.set_outputRecoveryPointSEI(1);
    }
}

/// DPB-aware reference frame invalidation (`nvEncodeAPI.h:4224-4255`):
/// preserves pre-drain fast paths, drains pending frames when recovery is
/// actionable, and calls `nvEncInvalidateRefFrames` strictly for live retained
/// DPB frames so already-invalidated or evicted slots are skipped and valid
/// older anchors avoid unnecessary IDR resets.
pub(super) fn invalidate_session(session: &mut Session, first: u64, last: u64) -> Result<bool> {
    if !session.invalidation || first == 0 || last < first || last >= session.next {
        return Ok(false);
    }
    if last < session.last_idr
        || session
            .references
            .plan(first, last, session.retained, session.invalidation)
            == Recovery::AlreadyApplied
    {
        return Ok(true);
    }
    if first <= session.last_idr
        && !session
            .pending
            .iter()
            .any(|p| p.frame > last && (p.idr || p.cut_limit.is_some()))
    {
        session.rfi_fallbacks += 1;
        tracing::debug!(
            first,
            last,
            fallbacks = session.rfi_fallbacks,
            "NVENC RFI span crosses keyframe; falling back to IDR"
        );
        return Ok(false);
    }
    let started = Instant::now();
    session.drain()?;
    let drain_ms = started.elapsed().as_secs_f64() * 1e3;
    let _guard = session.guard()?;
    match session
        .references
        .plan(first, last, session.retained, session.invalidation)
    {
        Recovery::AlreadyApplied => {
            tracing::debug!(
                first,
                last,
                drain_ms,
                "NVENC RFI drain completed; invalidation already covered"
            );
            Ok(true)
        }
        Recovery::Idr => {
            session.rfi_fallbacks += 1;
            tracing::debug!(
                first,
                last,
                drain_ms,
                fallbacks = session.rfi_fallbacks,
                "NVENC RFI drain finished; falling back to IDR"
            );
            Ok(false)
        }
        Recovery::Invalidate {
            first: inv_first,
            last: inv_last,
        } => {
            let frames = session.references.retained_in_range(inv_first, inv_last);
            for frame in &frames {
                session.check(
                    // SAFETY: `plan` returns Invalidate only when `session.invalidation`,
                    // which requires `nvEncInvalidateRefFrames`, is set.
                    unsafe {
                        (session.functions.nvEncInvalidateRefFrames.unwrap())(session.raw, *frame)
                    },
                    "invalidate lost reference",
                )?;
            }
            session.references.applied(first.min(inv_first), inv_last);
            tracing::debug!(
                first = inv_first,
                last = inv_last,
                invalidated = frames.len(),
                dpb_anchors = session.references.dpb().valid_count(),
                drain_ms,
                "NVENC RFI invalidated retained DPB reference frames"
            );
            Ok(true)
        }
    }
}
