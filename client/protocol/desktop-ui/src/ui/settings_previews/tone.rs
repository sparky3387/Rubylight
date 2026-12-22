//! The HDR studio calibration plate:
//! - Full atmospheric alpine sunset & lake reference scene inspired by Rubylight's Dawn/Rose/Obsidian
//!   palette, split by an interactive Before/After loupe comparing standard SDR highlight clipping
//!   and 8-bit sky banding (left) against the active output headroom (right).
//! - Integrated translucent luminance tone-curve HUD (`shown(x, clip)` vs the dashed linear ramp)
//!   plus a bottom luminance & chroma fidelity calibration strip.
//!
//! Hovering or dragging glides the Before/After split loupe right across the specular sun core and
//! sunlit mountain ridge. High Contrast renders pure opaque vector linework.

use super::*;

/// Where the ramp goes flat without HDR, as a part of the whole, and how wide the bend into it is.
pub(super) const CLIP: f32 = 0.56;
const KNEE: f32 = 0.07;
/// With HDR the curve reaches the top before it would bend.
pub(super) const WHOLE: f32 = 1.0 + KNEE;

pub(super) fn pose(hdr: bool) -> Pose {
    let mut pose = [0.0; POSE];
    pose[0] = if hdr { WHOLE } else { CLIP };
    pose
}

/// What the screen shows of brightness `x` when it goes flat at `clip`.
pub(super) fn shown(x: f32, clip: f32) -> f32 {
    if x <= clip - KNEE {
        x
    } else if x >= clip + KNEE {
        clip
    } else {
        let t = (x - (clip - KNEE)) / (2.0 * KNEE);
        clip - KNEE + 2.0 * KNEE * (t - t * t / 2.0)
    }
}

/// Evaluates a piecewise-linear alpine ridge profile `y` in `[0.0, 1.0]` for normalized `u`.
fn sample_profile(pts: &[(f32, f32)], u: f32) -> f32 {
    let u = u.clamp(0.0, 1.0);
    for w in pts.windows(2) {
        if u <= w[1].0 {
            let span = (w[1].0 - w[0].0).max(1e-5);
            let t = ((u - w[0].0) / span).clamp(0.0, 1.0);
            return w[0].1 + (w[1].1 - w[0].1) * t;
        }
    }
    pts.last().map_or(0.7, |p| p.1)
}

const FAR_RIDGE: [(f32, f32); 9] = [
    (0.00, 0.56),
    (0.14, 0.44),
    (0.28, 0.52),
    (0.43, 0.37),
    (0.56, 0.49),
    (0.70, 0.40),
    (0.84, 0.32),
    (0.94, 0.43),
    (1.00, 0.39),
];

const NEAR_RIDGE: [(f32, f32); 9] = [
    (0.00, 0.68),
    (0.12, 0.55),
    (0.25, 0.46),
    (0.39, 0.61),
    (0.53, 0.67),
    (0.68, 0.63),
    (0.81, 0.47),
    (0.92, 0.56),
    (1.00, 0.51),
];

/// Paints one side (`[x_min, x_max]`) of the sunset & mountain calibration plate at `hdr_t` (`0.0` =
/// SDR clipped baseline, `1.0` = full HDR dynamic range).
fn paint_scene_half(
    scene: Rect,
    x_min: f32,
    x_max: f32,
    hdr_t: f32,
    sun_pos: Pos2,
    ink: &Ink,
    out: &mut Vec<Shape>,
) {
    if x_max <= x_min + 0.5 {
        return;
    }
    let half = Rect::from_min_max(pos2(x_min, scene.top()), pos2(x_max, scene.bottom()));
    let lake_y = scene.top() + scene.height() * 0.72;
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(320);
    mesh.indices.reserve(640);

    // 1. Multi-stop sky gradient (quantized subtle 8-bit stepping when SDR, silky deep dynamic
    //    range ramp when HDR).
    let sdr_stops: [Color32; 5] = [
        Color32::from_rgb(38, 34, 52),
        Color32::from_rgb(76, 52, 68),
        Color32::from_rgb(138, 86, 98),
        Color32::from_rgb(186, 136, 132),
        Color32::from_rgb(206, 178, 168), // clipped flat ceiling
    ];
    let hdr_stops: [Color32; 5] = [
        Color32::from_rgb(9, 11, 24),
        Color32::from_rgb(42, 16, 46),
        Color32::from_rgb(142, 28, 72),
        Color32::from_rgb(236, 92, 102),
        Color32::from_rgb(255, 214, 162),
    ];
    let sky_h = lake_y - scene.top();
    let bands = if hdr_t < 0.25 { 6 } else { 16 };
    for b in 0..bands {
        let u0 = b as f32 / bands as f32;
        let u1 = (b + 1) as f32 / bands as f32;
        let sample_sky = |u: f32| -> Color32 {
            let scaled = u.clamp(0.0, 1.0) * 4.0;
            let idx = (scaled.floor() as usize).min(3);
            let frac = scaled - idx as f32;
            // Subtle stepped quantization on pure SDR so 8-bit banding vs smooth 10-bit HDR reads subtly.
            let q_frac = if hdr_t < 0.25 {
                (frac * 2.0).floor() / 2.0
            } else {
                frac
            };
            let c_sdr = mix_color(sdr_stops[idx], sdr_stops[idx + 1], q_frac);
            let c_hdr = mix_color(hdr_stops[idx], hdr_stops[idx + 1], frac);
            mix_color(c_sdr, c_hdr, hdr_t)
        };
        let top_c = sample_sky(u0);
        let bot_c = if hdr_t < 0.25 { top_c } else { sample_sky(u1) };
        let band_rect = Rect::from_min_max(
            pos2(x_min, scene.top() + u0 * sky_h),
            pos2(x_max, scene.top() + u1 * sky_h + 0.5),
        );
        push_vgrad(&mut mesh, band_rect, top_c, bot_c);
    }

    // 2. Specular sun orb: flat washed-out clipped disc in SDR vs multi-ring blazing highlight
    //    bloom + atmospheric scattering corona in HDR.
    let base_r = (scene.height() * 0.145).clamp(8.0, 17.0);
    if hdr_t > 0.05 {
        push_radial_glow_clipped(
            &mut mesh,
            sun_pos,
            base_r * (2.6 + 2.2 * hdr_t),
            Color32::from_rgba_unmultiplied(255, 110, 128, (95.0 * hdr_t) as u8),
            Color32::TRANSPARENT,
            28,
            (x_min, x_max),
        );
        push_radial_glow_clipped(
            &mut mesh,
            sun_pos,
            base_r * (1.5 + 0.9 * hdr_t),
            Color32::from_rgba_unmultiplied(255, 224, 176, (215.0 * hdr_t) as u8),
            Color32::TRANSPARENT,
            24,
            (x_min, x_max),
        );
    }
    // Outer sun body
    let sun_edge = mix_color(Color32::from_rgb(208, 184, 176), ink.dawn(), hdr_t);
    let sun_core = mix_color(
        Color32::from_rgb(214, 194, 188),
        Color32::from_rgb(255, 253, 246),
        hdr_t,
    );
    push_radial_glow_clipped(
        &mut mesh,
        sun_pos,
        base_r * (1.12 - 0.08 * hdr_t),
        sun_core,
        sun_edge,
        24,
        (x_min, x_max),
    );
    if hdr_t > 0.2 {
        // Blazing specular pinpoint + subtle horizontal lens flare streak
        push_radial_glow_clipped(
            &mut mesh,
            sun_pos,
            base_r * 0.62,
            Color32::from_rgba_unmultiplied(255, 255, 255, (245.0 * hdr_t) as u8),
            Color32::from_rgba_unmultiplied(255, 232, 200, (90.0 * hdr_t) as u8),
            18,
            (x_min, x_max),
        );
        let flare_w = base_r * 3.8 * hdr_t;
        let fl_l = (sun_pos.x - flare_w).max(x_min);
        let fl_r = (sun_pos.x + flare_w).min(x_max);
        if fl_r > fl_l + 1.0 {
            let fl_h = 1.6;
            let flare_c = Color32::from_rgba_unmultiplied(255, 240, 220, (120.0 * hdr_t) as u8);
            if sun_pos.x > fl_l {
                push_hgrad(
                    &mut mesh,
                    Rect::from_min_max(
                        pos2(fl_l, sun_pos.y - fl_h),
                        pos2(sun_pos.x.min(fl_r), sun_pos.y + fl_h),
                    ),
                    Color32::TRANSPARENT,
                    flare_c,
                );
            }
            if sun_pos.x < fl_r {
                push_hgrad(
                    &mut mesh,
                    Rect::from_min_max(
                        pos2(sun_pos.x.max(fl_l), sun_pos.y - fl_h),
                        pos2(fl_r, sun_pos.y + fl_h),
                    ),
                    flare_c,
                    Color32::TRANSPARENT,
                );
            }
        }
    }

    // 3. Layered paper-cut obsidian/wine mountain ridges (clamped cleanly to `[x_min, x_max]`).
    let push_ridge =
        |mesh: &mut Mesh, profile: &[(f32, f32)], top_col: Color32, bot_col: Color32| {
            let u_start = ((x_min - scene.left()) / scene.width()).clamp(0.0, 1.0);
            let u_end = ((x_max - scene.left()) / scene.width()).clamp(0.0, 1.0);
            let steps = 28;
            let first = mesh.vertices.len() as u32;
            for s in 0..=steps {
                let u = u_start + (u_end - u_start) * (s as f32 / steps as f32);
                let px = scene.left() + u * scene.width();
                let py = scene.top() + sample_profile(profile, u) * scene.height();
                mesh.colored_vertex(pos2(px, py), top_col);
                mesh.colored_vertex(pos2(px, lake_y + 1.0), bot_col);
            }
            for s in 0..steps as u32 {
                let a = first + s * 2;
                mesh.add_triangle(a, a + 2, a + 1);
                mesh.add_triangle(a + 1, a + 2, a + 3);
            }
        };
    let far_top = mix_color(Color32::from_rgb(92, 62, 82), ink.rose(), hdr_t * 0.72);
    let far_bot = mix_color(Color32::from_rgb(56, 40, 58), ink.wine(), hdr_t);
    push_ridge(&mut mesh, &FAR_RIDGE, far_top, far_bot);

    let near_top = mix_color(
        Color32::from_rgb(54, 42, 58),
        Color32::from_rgb(44, 16, 36),
        hdr_t,
    );
    let near_bot = mix_color(
        Color32::from_rgb(36, 32, 44),
        Color32::from_rgb(10, 9, 16),
        hdr_t,
    );
    push_ridge(&mut mesh, &NEAR_RIDGE, near_top, near_bot);

    // 4. Reflective alpine lake below `lake_y` with deep HDR contrast and sunlit water shimmer.
    let lake_rect = Rect::from_min_max(pos2(x_min, lake_y), pos2(x_max, half.bottom()));
    let lake_top = mix_color(
        Color32::from_rgb(66, 52, 66),
        Color32::from_rgb(58, 22, 44),
        hdr_t,
    );
    let lake_bot = mix_color(
        Color32::from_rgb(28, 26, 36),
        Color32::from_rgb(8, 10, 17),
        hdr_t,
    );
    push_vgrad(&mut mesh, lake_rect, lake_top, lake_bot);

    out.push(Shape::mesh(mesh));

    // Sun-kissed rim highlight along the near mountain peaks on HDR side.
    if hdr_t > 0.12 {
        let u_start = ((x_min - scene.left()) / scene.width()).clamp(0.0, 1.0);
        let u_end = ((x_max - scene.left()) / scene.width()).clamp(0.0, 1.0);
        let mut rim_pts = Vec::with_capacity(24);
        for s in 0..=22 {
            let u = u_start + (u_end - u_start) * (s as f32 / 22.0);
            rim_pts.push(pos2(
                scene.left() + u * scene.width(),
                scene.top() + sample_profile(&NEAR_RIDGE, u) * scene.height(),
            ));
        }
        out.push(Shape::line(
            rim_pts,
            Stroke::new(
                1.2,
                Color32::from_rgba_unmultiplied(255, 198, 162, (145.0 * hdr_t) as u8),
            ),
        ));
    }

    // Crisp shimmering water reflection streaks directly beneath the sun.
    for row in 0..5 {
        let ry = lake_y + 3.5 + row as f32 * ((scene.bottom() - lake_y - 6.0) / 4.5);
        let half_w = (base_r * (1.7 - row as f32 * 0.22)).max(4.0);
        let shift = if row % 2 == 0 { 2.0 } else { -2.5 };
        let rl = (sun_pos.x + shift - half_w).max(x_min + 2.0);
        let rr = (sun_pos.x + shift + half_w).min(x_max - 2.0);
        if rr > rl + 2.0 {
            let alpha = ((1.0 - row as f32 * 0.16) * (68.0 + 165.0 * hdr_t)) as u8;
            let c = mix_color(Color32::from_rgb(192, 168, 166), ink.dawn(), hdr_t);
            out.push(Shape::line_segment(
                [pos2(rl, ry), pos2(rr, ry)],
                Stroke::new(
                    if row == 0 { 1.8 } else { 1.2 },
                    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha),
                ),
            ));
        }
    }
}

pub(super) fn paint_interactive(
    pose: &Pose,
    rect: Rect,
    ink: &Ink,
    interaction: Interaction,
    out: &mut Vec<Shape>,
) {
    const STEPS: usize = 40;
    let clip = pose[0].clamp(0.2, WHOLE);
    let hdr_t = ((clip - CLIP) / (WHOLE - CLIP)).clamp(0.0, 1.0);
    let strip_h = 6.0;
    let scene = Rect::from_min_max(
        rect.min,
        pos2(
            rect.right(),
            (rect.bottom() - strip_h - 4.0).max(rect.top() + 24.0),
        ),
    );
    let strip = Rect::from_min_max(
        pos2(rect.left() + 6.0, scene.bottom() + 3.0),
        pos2(rect.right() - 6.0, rect.bottom() - 2.0),
    );
    let split_x = (scene.left() + interaction.split * scene.width())
        .clamp(scene.left() + 14.0, scene.right() - 14.0);
    let sun_pos = pos2(
        scene.left() + scene.width() * 0.64,
        scene.top() + scene.height() * 0.30,
    );

    // -----------------------------------------------------------------------
    // High Contrast: Pure crisp vector schematic (zero meshes, zero translucency)
    // -----------------------------------------------------------------------
    if ink.high {
        // Alpine ridge line art
        let mut ridge = Vec::with_capacity(NEAR_RIDGE.len());
        for &(u, v) in &NEAR_RIDGE {
            ridge.push(pos2(
                scene.left() + u * scene.width(),
                scene.top() + v * scene.height(),
            ));
        }
        out.push(Shape::line(ridge, Stroke::new(1.0, ink.quiet)));
        // Sun emblem
        let sun_r = (scene.height() * 0.11).clamp(5.0, 10.0);
        out.push(Shape::circle_stroke(
            sun_pos,
            sun_r,
            Stroke::new(1.5, ink.reference),
        ));
        for ray in 0..8 {
            let dir = Vec2::angled(ray as f32 * std::f32::consts::TAU / 8.0);
            out.push(Shape::line_segment(
                [sun_pos + dir * (sun_r + 3.0), sun_pos + dir * (sun_r + 6.0)],
                Stroke::new(1.2, ink.reference),
            ));
        }
        // Tone curve overlay
        let plot = scene.shrink2(vec2(10.0, 8.0));
        let at = |x: f32, y: f32| {
            pos2(
                plot.left() + x * plot.width(),
                plot.bottom() - y * plot.height(),
            )
        };
        out.push(Shape::line(
            vec![plot.left_top(), plot.left_bottom(), plot.right_bottom()],
            Stroke::new(1.0, ink.quiet),
        ));
        out.extend(Shape::dashed_line(
            &[at(0.0, 0.0), at(1.0, 1.0)],
            Stroke::new(1.5, ink.reference),
            5.0,
            4.0,
        ));
        let curve: Vec<Pos2> = (0..=STEPS)
            .map(|s| s as f32 / STEPS as f32)
            .map(|x| at(x, shown(x, clip)))
            .collect();
        out.push(Shape::line(curve, Stroke::new(2.5, ink.get)));
        out.push(Shape::line_segment(
            [
                pos2(strip.left(), strip.center().y),
                pos2(strip.right(), strip.center().y),
            ],
            Stroke::new(1.0, ink.quiet),
        ));
        paint_split_handle(split_x, scene, interaction, ink, out);
        return;
    }

    // -----------------------------------------------------------------------
    // Calibrated Studio Scene: Left = SDR Reference, Right = Active Output
    // -----------------------------------------------------------------------
    paint_scene_half(scene, scene.left(), split_x, 0.0, sun_pos, ink, out);
    paint_scene_half(scene, split_x, scene.right(), hdr_t, sun_pos, ink, out);

    // Compact bottom-left studio PiP tone-curve monitor so the entire upper-left SDR sky and
    // alpine ridge stay open for unobstructed Before/After comparison beside the split loupe.
    let scope_w = (scene.width() * 0.30).clamp(64.0, 130.0);
    let scope_h = (scene.height() * 0.52).clamp(38.0, 62.0);
    let plot = Rect::from_min_max(
        pos2(scene.left() + 10.0, scene.bottom() - scope_h - 6.0),
        pos2(scene.left() + 10.0 + scope_w, scene.bottom() - 6.0),
    );
    let mut hud_bg = Mesh::default();
    hud_bg.vertices.reserve(4);
    hud_bg.indices.reserve(6);
    push_vgrad(
        &mut hud_bg,
        plot.expand(4.0),
        Color32::from_rgba_unmultiplied(7, 9, 15, 155),
        Color32::from_rgba_unmultiplied(7, 9, 15, 210),
    );
    out.push(Shape::mesh(hud_bg));
    out.push(Shape::rect_stroke(
        plot.expand(4.0),
        CornerRadius::same(4),
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 30)),
        StrokeKind::Inside,
    ));

    // Precision tone-curve waveform inside the mini studio monitor scope.
    let at = |x: f32, y: f32| {
        pos2(
            plot.left() + x * plot.width(),
            plot.bottom() - y * plot.height(),
        )
    };
    // SDR ceiling hairline
    out.extend(Shape::dashed_line(
        &[at(0.0, CLIP), at(1.0, CLIP)],
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(235, 240, 248, 72)),
        3.0,
        3.0,
    ));
    // Linear "What the game draws" dashed diagonal
    out.extend(Shape::dashed_line(
        &[at(0.0, 0.0), at(1.0, 1.0)],
        Stroke::new(1.3, Color32::from_rgba_unmultiplied(226, 232, 244, 155)),
        4.0,
        3.0,
    ));
    let curve: Vec<Pos2> = (0..=STEPS)
        .map(|s| s as f32 / STEPS as f32)
        .map(|x| at(x, shown(x, clip)))
        .collect();
    let tip = curve.last().copied();
    // Translucent ruby area under the active tone curve
    let mut under = Vec::with_capacity(curve.len() + 1);
    under.extend_from_slice(&curve);
    under.push(at(1.0, 0.0));
    out.push(Shape::convex_polygon(
        under,
        Color32::from_rgba_unmultiplied(ink.get.r(), ink.get.g(), ink.get.b(), 56),
        Stroke::NONE,
    ));
    out.push(Shape::line(curve, Stroke::new(2.2, ink.get)));
    if let Some(tip) = tip {
        out.push(Shape::circle_filled(
            tip,
            4.5,
            Color32::from_rgba_unmultiplied(
                ink.ruby_bright().r(),
                ink.ruby_bright().g(),
                ink.ruby_bright().b(),
                110,
            ),
        ));
        out.push(Shape::circle_filled(
            tip,
            2.5,
            Color32::from_rgb(255, 248, 250),
        ));
    }

    // Bottom luminance + chroma calibration strip (shadow steps -> peak luminance + 4:4:4 chroma bars).
    let chroma_w = (strip.width() * 0.24).clamp(28.0, 68.0);
    let luma_rect = Rect::from_min_max(
        strip.min,
        pos2(strip.right() - chroma_w - 6.0, strip.bottom()),
    );
    let mut luma = Mesh::default();
    luma.vertices.reserve(4);
    luma.indices.reserve(6);
    let peak_col = mix_color(
        Color32::from_rgb(176, 178, 188),
        Color32::from_rgb(255, 244, 224),
        hdr_t,
    );
    push_hgrad(
        &mut luma,
        luma_rect,
        Color32::from_rgb(14, 16, 24),
        peak_col,
    );
    out.push(Shape::mesh(luma));
    // Crisp chroma fidelity swatch pips (red / amber / emerald / cyan / violet).
    let swatches = [
        mix_color(
            Color32::from_rgb(156, 76, 86),
            Color32::from_rgb(236, 54, 92),
            hdr_t,
        ),
        mix_color(
            Color32::from_rgb(168, 128, 86),
            Color32::from_rgb(248, 168, 72),
            hdr_t,
        ),
        mix_color(
            Color32::from_rgb(84, 142, 114),
            Color32::from_rgb(56, 214, 148),
            hdr_t,
        ),
        mix_color(
            Color32::from_rgb(84, 128, 156),
            Color32::from_rgb(64, 196, 248),
            hdr_t,
        ),
        mix_color(
            Color32::from_rgb(112, 92, 148),
            Color32::from_rgb(172, 108, 250),
            hdr_t,
        ),
    ];
    let sw_start = luma_rect.right() + 6.0;
    let sw_step = chroma_w / swatches.len() as f32;
    for (i, &col) in swatches.iter().enumerate() {
        let r = Rect::from_min_max(
            pos2(sw_start + i as f32 * sw_step + 0.5, strip.top()),
            pos2(sw_start + (i + 1) as f32 * sw_step - 1.0, strip.bottom()),
        );
        out.push(Shape::rect_filled(r, CornerRadius::same(1), col));
    }

    // Interactive Before/After split loupe handle across the scene.
    paint_split_handle(split_x, scene, interaction, ink, out);
}
