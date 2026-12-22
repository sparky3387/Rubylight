//! The launcher's size on the desktop (Nightjar #146): the Interface size setting's Auto (its
//! default, stored as 0) through `nightjar_policy::viewport_scale`, the rule Android shares. A
//! screen its system left unscaled and taller than 1600 points (a 4K monitor or TV at 100 %, a
//! Steam Deck docked to one) fits the interface to its height, so it reads as on 1080p; any size
//! the user chose applies exactly as before.

use nightjar_policy::viewport_scale::{FormFactor, Viewport, scale};

/// The interface size a TV's 1920×1080 plane gets: Nightjar's TV rule (as on Android TV), rounded to
/// an Interface size step. The webOS app starts at it; on Apple TV it is Auto's size.
pub fn tv_percent() -> u32 {
    let viewport = Viewport {
        width_dp: 1920.0,
        height_dp: 1080.0,
        dpi: 0.0,
        form: FormFactor::Tv,
        user_scale_pct: 100,
        tv_compact: false,
    };
    let percent = (scale(&viewport).ui * 100.0).round() as u32;
    crate::config::UI_ZOOM_STEPS
        .iter()
        .copied()
        .min_by_key(|step| step.abs_diff(percent))
        .unwrap_or(150)
}

/// Auto's size in percent for a monitor `height_points` tall (the OS scale divided out) at the
/// OS scale `os_scale`. A system that already scales its screen keeps 100 %, and so does a screen
/// whose size is not known. An Apple TV is a TV at couch distance whatever its scale: the TV size.
pub fn auto_percent(height_points: Option<f32>, os_scale: f32) -> u32 {
    if cfg!(target_os = "tvos") {
        return tv_percent();
    }
    let Some(height) = height_points.filter(|h| h.is_finite() && *h > 0.0) else {
        return 100;
    };
    if os_scale > 1.01 {
        return 100;
    }
    let viewport = Viewport {
        // Only the height decides on the desktop; a 16:9 width keeps the layout's other numbers sane.
        width_dp: height * 16.0 / 9.0,
        height_dp: height,
        dpi: 0.0,
        form: FormFactor::Desktop,
        user_scale_pct: 100,
        tv_compact: false,
    };
    let largest = crate::config::UI_ZOOM_STEPS
        .iter()
        .copied()
        .max()
        .unwrap_or(250);
    // Never past the largest size the setting offers, as before.
    ((scale(&viewport).ui * 100.0).round() as u32).min(largest)
}

/// The launcher's zoom in percent for the Interface size setting `ui_zoom` (0 is Auto): Auto
/// follows the screen, any other size is that step exactly.
pub fn zoom_percent(ui_zoom: u32, height_points: Option<f32>, os_scale: f32) -> u32 {
    if ui_zoom == 0 {
        auto_percent(height_points, os_scale)
    } else {
        crate::config::nearest_zoom(ui_zoom)
    }
}

/// The stream overlay's zoom in percent: when the Control Center is visible and its own size is
/// chosen (non-zero), that size applies without scaling the stream or launcher; otherwise it
/// follows `ui_zoom` (and Auto).
pub fn overlay_zoom_percent(
    menu_visible: bool,
    ui_zoom: u32,
    control_center_scale: u32,
    height_points: Option<f32>,
    os_scale: f32,
) -> u32 {
    if menu_visible && control_center_scale != 0 {
        crate::config::nearest_control_center_scale(control_center_scale)
    } else {
        zoom_percent(ui_zoom, height_points, os_scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_size_is_unchanged_on_ordinary_screens() {
        assert_eq!(zoom_percent(0, Some(1080.0), 1.0), 100, "1080p");
        assert_eq!(
            zoom_percent(0, Some(800.0), 1.0),
            100,
            "a Deck's own 1280x800 panel"
        );
        assert_eq!(
            zoom_percent(0, Some(1440.0), 1.0),
            100,
            "1440p unscaled keeps today's size"
        );
        assert_eq!(zoom_percent(0, Some(1600.0), 1.0), 100, "2560x1600");
        assert_eq!(zoom_percent(0, None, 1.0), 100, "an unknown screen");
    }

    #[test]
    fn the_default_size_fits_an_unscaled_4k_screen() {
        assert_eq!(
            zoom_percent(0, Some(2160.0), 1.0),
            200,
            "4K at 100 %, a docked Deck on a TV"
        );
        assert_eq!(
            zoom_percent(0, Some(1440.0), 1.5),
            100,
            "4K at 150 %: the OS already scales"
        );
        assert_eq!(zoom_percent(0, Some(1080.0), 2.0), 100, "4K at 200 %");
        assert_eq!(
            zoom_percent(0, Some(1728.0), 1.25),
            100,
            "4K at 125 %: the OS scales too"
        );
        assert_eq!(
            zoom_percent(0, Some(4320.0), 1.0),
            250,
            "8K: the largest size the setting has"
        );
    }

    #[test]
    fn a_size_the_user_chose_is_exact() {
        // The setting's steps are 85, 100, 115, 130, 150, 200 and 250 %; each applies as it is.
        for step in crate::config::UI_ZOOM_STEPS {
            assert_eq!(zoom_percent(step, Some(1080.0), 1.0), step);
            assert_eq!(
                zoom_percent(step, Some(2160.0), 1.0),
                step,
                "{step} % even on 4K"
            );
        }
        assert_eq!(
            zoom_percent(125, Some(2160.0), 1.0),
            130,
            "a hand-written size snaps to its step, as before"
        );
        assert_eq!(
            zoom_percent(100, Some(2160.0), 1.0),
            100,
            "a chosen 100 % is not Auto"
        );
        assert_eq!(zoom_percent(85, Some(800.0), 1.0), 85);
    }

    #[test]
    fn control_center_scale_applies_only_while_menu_is_open() {
        assert_eq!(
            overlay_zoom_percent(false, 0, 75, Some(1080.0), 1.0),
            100,
            "closed menu follows launcher Auto"
        );
        assert_eq!(
            overlay_zoom_percent(false, 130, 75, Some(1080.0), 1.0),
            130,
            "closed menu follows launcher ui_zoom"
        );
        assert_eq!(
            overlay_zoom_percent(true, 130, 0, Some(1080.0), 1.0),
            130,
            "Auto Control Center follows ui_zoom"
        );
        assert_eq!(
            overlay_zoom_percent(true, 0, 0, Some(2160.0), 1.0),
            200,
            "Auto Control Center follows Auto 4K"
        );
        assert_eq!(
            overlay_zoom_percent(true, 130, 75, Some(1080.0), 1.0),
            75,
            "explicit 75 % overrides ui_zoom"
        );
        assert_eq!(
            overlay_zoom_percent(true, 0, 145, Some(2160.0), 1.0),
            150,
            "hand-written step snaps to nearest Control Center step"
        );
    }
}
