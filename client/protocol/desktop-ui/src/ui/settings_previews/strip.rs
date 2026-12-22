//! Contextual preview picture helpers for Recommended settings rows (Stream smoothness and HDR),
//! replacing the former static top preview strip so visual diagrams appear only beside their own
//! controls on deliberate interaction.

use super::Picture;
use crate::config::Settings;
use nightjar_policy::simple_profile as simple;

/// Builds the pacing diagram picture for Recommended's `Stream smoothness` row, switching to the
/// VRR cadence diagram when VRR is active and not in windowed fallback.
pub(in crate::ui) fn recommended_pacing_picture(
    s: &Settings,
    vrr_capable: bool,
    windowed: bool,
) -> Picture {
    if s.vrr && vrr_capable && !windowed {
        Picture::PacingVrr
    } else {
        Picture::Pacing(s.frame_pacing, s.vsync)
    }
}

/// Builds the tone-ramp diagram picture for Recommended's `HDR` row, reflecting whether HDR is
/// active on the stream or enabled automatically on an HDR-capable display.
pub(in crate::ui) fn recommended_hdr_picture(
    s: &Settings,
    hdr_custom: bool,
    choice: simple::Hdr,
    hdr_display: bool,
) -> Picture {
    let hdr_effective = s.hdr || (!hdr_custom && choice == simple::Hdr::Auto && hdr_display);
    Picture::Tone { hdr: hdr_effective }
}
