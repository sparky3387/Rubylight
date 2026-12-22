//! Ultra-low-latency NVENC rate-control configuration, single-frame VBV sizing,
//! budget-ceiling two-pass downgrade, zero-drain dynamic bitrate reconfiguration
//! invariants, spatial AQ strength validation, and SDK 13.0 temporal AQ gating.
//!
//! Verified against `rust/windows/abi/include/nvEncodeAPI.h` (SDK 13.0):
//! - `NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY = 3` (line 2210)
//! - `NV_ENC_MULTI_PASS_DISABLED = 0`, `NV_ENC_TWO_PASS_QUARTER_RESOLUTION = 1`,
//!   `NV_ENC_TWO_PASS_FULL_RESOLUTION = 2` (lines 281-286)
//! - `NV_ENC_RC_PARAMS` / `NV_ENC_RC_PARAMS_VER` (lines 1555-1630):
//!   `vbvBufferSize`, `vbvInitialDelay`, `enableAQ`, `enableLookahead`,
//!   `enableTemporalAQ`, `zeroReorderDelay`, `aqStrength` (4-bit, 0=auto, 1..=15),
//!   `lookaheadDepth`, `lowDelayKeyFrameScale`, `multiPass`
//! - `NV_ENC_CAPS_SUPPORT_DYN_BITRATE_CHANGE` (line 972),
//!   `NV_ENC_CAPS_SUPPORT_CUSTOM_VBV_BUF_SIZE` (line 1022),
//!   `NV_ENC_CAPS_SUPPORT_TEMPORAL_AQ` (line 1104)
//! - `NV_ENC_RECONFIGURE_PARAMS` / `NV_ENC_RECONFIGURE_PARAMS_VER` (lines 2302-2331)

use super::{MIN_VBV_BITS, Session};
use anyhow::{Result, bail};
use butterpollo_media_policy::nvenc::{
    Budget, RateControl, Tuning, effective_multipass, temporal_aq_allowed,
};
use butterpollo_win_abi::nvenc::*;

/// Ultra-low-latency tuning info (`nvEncodeAPI.h:2210`).
pub(super) const ULTRA_LOW_LATENCY_TUNING: NV_ENC_TUNING_INFO =
    NV_ENC_TUNING_INFO_NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY;

/// Maximum valid 4-bit spatial AQ strength (`nvEncodeAPI.h:1576-1577`: 1..=15,
/// with 0 letting the driver auto-select strength).
pub(super) const AQ_STRENGTH_MAX: u32 = 15;

/// Effective `NV_ENC_RC_PARAMS::aqStrength` (`nvEncodeAPI.h:1576-1577`):
/// zeroed when spatial AQ is disabled so no preset strength leaks, and clamped
/// to the 4-bit ABI range `0..=15` (`0` = driver auto) when enabled.
pub(super) const fn spatial_aq_strength(enabled: bool, preset_strength: u32) -> u32 {
    if !enabled {
        0
    } else if preset_strength > AQ_STRENGTH_MAX {
        AQ_STRENGTH_MAX
    } else {
        preset_strength
    }
}

/// Clamp a target frame cap in bytes into NVENC VBV bits within
/// `[MIN_VBV_BITS, ceiling]`.
pub(super) fn clamp_vbv_bits(bytes: u64, ceiling: u32) -> u32 {
    bytes
        .saturating_mul(8)
        .clamp(MIN_VBV_BITS, u64::from(ceiling.max(MIN_VBV_BITS as u32))) as u32
}

/// Summary of the rate-control decisions written into `NV_ENC_CONFIG`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct AppliedRateControl {
    pub(super) rate_control: RateControl,
    pub(super) multipass: u32,
    pub(super) temporal_aq: bool,
    pub(super) vbv_ceiling: u32,
}

/// Apply ultra-low-latency GOP, single-frame VBV, multipass budget-ceiling
/// guard, spatial AQ, and SDK 13.0-gated temporal AQ into `session.config`.
pub(super) fn configure_rate_control(
    session: &mut Session,
    tuning: &Tuning,
    budget: Budget,
) -> AppliedRateControl {
    // Low-latency infinite GOP, zero B-frames, progressive frames
    // (`nvEncodeAPI.h:2186-2191`). Must be written BEFORE evaluating
    // `temporal_aq_allowed` so preset B-frames/lookahead are cleared first.
    session.config.gopLength = u32::MAX;
    session.config.frameIntervalP = 1;
    session.config.frameFieldMode =
        _NV_ENC_PARAMS_FRAME_FIELD_MODE_NV_ENC_PARAMS_FRAME_FIELD_MODE_FRAME;

    let custom_vbv = session.optional_cap(_NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_CUSTOM_VBV_BUF_SIZE);
    let temporal_aq_cap = session.optional_cap(_NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_TEMPORAL_AQ);
    if !custom_vbv {
        tracing::warn!(
            "NVENC custom VBV unavailable; the driver controls buffering and may increase latency. Update the NVIDIA driver"
        );
    }
    session.rate_control = match tuning.rate_control {
        RateControl::Vbr { .. }
            if session
                .cap(_NV_ENC_CAPS_NV_ENC_CAPS_SUPPORTED_RATECONTROL_MODES)
                .unwrap_or(0)
                & _NV_ENC_PARAMS_RC_MODE_NV_ENC_PARAMS_RC_VBR as i32
                == 0 =>
        {
            tracing::warn!(
                "NVENC VBR rate control unavailable on this GPU; encoding at a constant bitrate. Update the NVIDIA driver or set nvenc_rate_control to cbr"
            );
            RateControl::Cbr
        }
        chosen => chosen,
    };

    let multipass = effective_multipass(tuning.multipass, tuning.frame_budget_guard, budget);
    if multipass != tuning.multipass {
        tracing::warn!(
            configured_multipass = tuning.multipass,
            effective_multipass = multipass,
            budget_ms = budget.budget_ms,
            estimated_ms = budget.estimated_ms,
            "NVENC frame budget guard downgraded two-pass encoding to single-pass because even P1 exceeds the frame budget"
        );
    }

    let rate_control = session.rate_control;
    let frame_interval_p = session.config.frameIntervalP;
    let rc = &mut session.config.rcParams;
    rc.version = session.api.structure(1, false);
    rc.averageBitRate = session.stream.bitrate_kbps * 1000;
    rc.maxBitRate = rate_control.max_bitrate(rc.averageBitRate);
    // Target quality is VBR-only and the console specifies whole QP steps.
    // Clear both parts of any fractional target inherited from the preset.
    (rc.rateControlMode, rc.targetQuality) = match rate_control {
        RateControl::Cbr => (_NV_ENC_PARAMS_RC_MODE_NV_ENC_PARAMS_RC_CBR, 0),
        RateControl::Vbr { target_quality, .. } => {
            (_NV_ENC_PARAMS_RC_MODE_NV_ENC_PARAMS_RC_VBR, target_quality)
        }
    };
    rc.targetQualityLSB = 0;
    rc.set_zeroReorderDelay(1);
    rc.set_enableLookahead(0);
    rc.lookaheadDepth = 0;
    rc.lowDelayKeyFrameScale = 1;
    rc.multiPass = multipass;

    // Spatial AQ (`nvEncodeAPI.h:1567,1576-1577`).
    let aq_strength = spatial_aq_strength(tuning.spatial_aq, rc.aqStrength());
    rc.set_enableAQ(u32::from(tuning.spatial_aq));
    rc.set_aqStrength(aq_strength);

    // SDK 13.0 opt-in temporal AQ strictly gated on zero lookahead & zero
    // B-frames (`nvEncodeAPI.h:1104,1569,1572,2187`).
    let temporal_aq = temporal_aq_allowed(
        tuning.temporal_aq,
        temporal_aq_cap,
        rc.enableLookahead(),
        frame_interval_p,
    );
    if tuning.temporal_aq && !temporal_aq {
        tracing::warn!(
            "NVENC temporal AQ unavailable; encoding without the requested quality feature. Update the NVIDIA driver or disable temporal AQ"
        );
    }
    rc.set_enableTemporalAQ(u32::from(temporal_aq));

    if custom_vbv {
        rc.vbvBufferSize = tuning.vbv(session.stream.bitrate_kbps, session.stream.fps_millihz());
        rc.vbvInitialDelay = rc.vbvBufferSize;
        session.vbv_ceiling = rc.vbvBufferSize;
        session.vbv_increase = tuning.vbv_increase;
    }
    if let Some(qp) = tuning.min_qp {
        rc.set_enableMinQP(1);
        rc.minQP = NV_ENC_QP {
            qpInterP: qp,
            qpInterB: qp,
            qpIntra: qp,
        };
    }

    AppliedRateControl {
        rate_control,
        multipass,
        temporal_aq,
        vbv_ceiling: session.vbv_ceiling,
    }
}

/// Update rate-control fields in `config` for a bitrate/VBV reconfigure while
/// preserving single-frame low-latency invariants (`vbvInitialDelay ==
/// vbvBufferSize`, `lowDelayKeyFrameScale == 1`, zero lookahead, zero reorder).
pub(super) fn apply_rc_reconfigure(
    config: &mut NV_ENC_CONFIG,
    rate_control: RateControl,
    bitrate: u32,
    vbv: u32,
) {
    let rc = &mut config.rcParams;
    rc.averageBitRate = bitrate;
    rc.maxBitRate = rate_control.max_bitrate(bitrate);
    rc.vbvBufferSize = vbv;
    if vbv > 0 {
        rc.vbvInitialDelay = vbv;
    }
    rc.lowDelayKeyFrameScale = 1;
    rc.set_zeroReorderDelay(1);
    rc.set_enableLookahead(0);
    rc.lookaheadDepth = 0;
}

/// Audit a prepared `NV_ENC_RECONFIGURE_PARAMS` + `NV_ENC_CONFIG` before
/// calling `nvEncReconfigureEncoder` (`nvEncodeAPI.h:2302-2331`):
/// - An in-place zero-drain reconfigure (`resetEncoder == 0`) requires
///   `NV_ENC_CAPS_SUPPORT_DYN_BITRATE_CHANGE` (`dynamic_bitrate`) unless it is
///   an explicit QP-map toggle (`qp_map_only`).
/// - Whenever `vbvBufferSize > 0`, `vbvInitialDelay` MUST match `vbvBufferSize`.
/// - Low-latency invariants (`enableLookahead == 0`, `zeroReorderDelay == 1`,
///   `frameIntervalP == 1`, `lowDelayKeyFrameScale == 1`) MUST stay intact.
pub(super) fn audit_reconfigure(
    params: &NV_ENC_RECONFIGURE_PARAMS,
    config: &NV_ENC_CONFIG,
    dynamic_bitrate: bool,
    qp_map_only: bool,
) -> Result<()> {
    let rc = &config.rcParams;
    if params.resetEncoder() == 0 && !dynamic_bitrate && !qp_map_only {
        bail!("in-place NVENC bitrate reconfigure requires NV_ENC_CAPS_SUPPORT_DYN_BITRATE_CHANGE");
    }
    if params.resetEncoder() == 0 && params.forceIDR() != 0 {
        bail!("in-place NVENC reconfigure must not set forceIDR without resetEncoder");
    }
    if rc.vbvBufferSize > 0 && rc.vbvInitialDelay != rc.vbvBufferSize {
        bail!(
            "NVENC reconfigure violated vbvInitialDelay ({}) == vbvBufferSize ({})",
            rc.vbvInitialDelay,
            rc.vbvBufferSize
        );
    }
    if rc.enableLookahead() != 0 || rc.zeroReorderDelay() != 1 || config.frameIntervalP != 1 {
        bail!("NVENC reconfigure broke zero-lookahead / zero-reorder low-latency invariants");
    }
    if rc.lowDelayKeyFrameScale != 1 {
        bail!(
            "NVENC reconfigure changed lowDelayKeyFrameScale to {} (expected 1)",
            rc.lowDelayKeyFrameScale
        );
    }
    Ok(())
}
