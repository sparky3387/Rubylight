//! The Upscaling & Sharpness optical comparator:
//! - Magnifies a high-contrast diagonal architectural silhouette + fine geometric micro-detail
//!   lines over an enlarged stream pixel grid.
//! - Splits the viewport with an interactive optical loupe:
//!   - Left: soft bilinear enlargement baseline (`SOFT` pixel transition across stream pixels).
//!   - Right: active upscaler & sharpness output — crisp edge micro-contrast as sharpness rises,
//!     and a realistic bright ringing halo when pushed past `HALO_FROM` (70%).
//!
//! Hovering or dragging glides the optical split lens across the detail edge. High Contrast
//! renders crisp pure-vector linework with zero meshes or translucent fills.

use super::*;

/// The grid's rows: the stream's pixels as the picture enlarges them.
const ROWS: f32 = 5.0;
/// How wide the edge's blend is, in stream pixels, as enlarged plainly and as sharp as it gets.
pub(super) const SOFT: f32 = 1.5;
pub(super) const CRISP: f32 = 0.12;
/// The sharpness from which a halo starts to show.
const HALO_FROM: f32 = 0.7;

/// The blend's width in stream pixels, then how strong the halo is (0 to 1).
pub(super) fn pose(upscaling: Upscaling, sharpness: f32) -> Pose {
    let sharpness = sharpness.clamp(0.0, 1.0);
    let mut pose = [0.0; POSE];
    (pose[0], pose[1]) = if upscaling.is_shader() {
        (
            1.1 + (CRISP - 1.1) * sharpness,
            ((sharpness - HALO_FROM) / (1.0 - HALO_FROM)).max(0.0),
        )
    } else if upscaling == Upscaling::Bilinear {
        (SOFT, 0.0)
    } else {
        // The vendor's own enhancement: sharp, with no strength of ours to set.
        (0.3, 0.0)
    };
    pose
}

/// Evaluates an oblique diagonal architectural spire / detail edge clipped cleanly to `[x_min, x_max]`.
fn paint_optical_half(
    rect: Rect,
    x_min: f32,
    x_max: f32,
    blend_px: f32,
    halo: f32,
    ink: &Ink,
    out: &mut Vec<Shape>,
) {
    if x_max <= x_min + 0.5 {
        return;
    }
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(256);
    mesh.indices.reserve(480);
    let half_rect = Rect::from_min_max(pos2(x_min, rect.top()), pos2(x_max, rect.bottom()));

    // 1. Deep nocturnal sky backdrop on the upper-left side of the spire.
    push_vgrad(
        &mut mesh,
        half_rect,
        Color32::from_rgb(10, 14, 24),
        Color32::from_rgb(18, 22, 34),
    );

    // Subtle radial ruby atmosphere behind the diagonal spire
    push_radial_glow_clipped(
        &mut mesh,
        pos2(
            rect.left() + rect.width() * 0.65,
            rect.top() + rect.height() * 0.62,
        ),
        rect.height() * 1.15,
        Color32::from_rgba_unmultiplied(ink.get.r(), ink.get.g(), ink.get.b(), 64),
        Color32::TRANSPARENT,
        24,
        (x_min, x_max),
    );

    // 2. Primary dramatic diagonal bright edge (rising to the right; glowing ruby-peach architectural
    //    surface on the lower-right side, deep obsidian shadow on upper-left).
    let along = vec2(0.84, -0.54).normalized();
    let across = vec2(-along.y, along.x);
    let far = rect.width() + rect.height();
    let at = |run: f32, off: f32| rect.center() + along * run + across * off;

    let mut push_band_clipped = |off0: f32, off1: f32, c0: Color32, c1: Color32| {
        let p00 = at(-far, off0);
        let p10 = at(far, off0);
        let p11 = at(far, off1);
        let p01 = at(-far, off1);
        push_tri_clipped_x(&mut mesh, [(p00, c0), (p10, c0), (p11, c1)], x_min, x_max);
        push_tri_clipped_x(&mut mesh, [(p00, c0), (p11, c1), (p01, c1)], x_min, x_max);
    };

    let crispness = (1.0 - (blend_px / (rect.height() / ROWS * SOFT))).clamp(0.0, 1.0);
    let surface_edge = mix_color(
        Color32::from_rgb(188, 44, 84),
        ink.ruby_bright(),
        crispness * 0.65,
    );
    let surface_mid = mix_color(Color32::from_rgb(112, 24, 54), ink.get, 0.55);
    let surface_deep = Color32::from_rgb(48, 14, 30);

    // Transition blur ramp across `[-blend/2, +blend/2]`
    let half_b = (blend_px * 0.5).max(0.8);
    push_band_clipped(-half_b, half_b, Color32::TRANSPARENT, surface_edge);
    // Rich shaded illuminated bevel beneath the edge
    push_band_clipped(half_b, half_b + 14.0, surface_edge, surface_mid);
    push_band_clipped(half_b + 14.0, far, surface_mid, surface_deep);

    // 3. Secondary fine micro-contrast architectural ribs parallel to the main spire edge:
    //    these blur into soft streaks on the left (Bilinear) and snap razor-crisp on the right!
    let rib_soft = (blend_px * 0.42).max(0.75);
    for (idx, rib_off) in [18.0_f32, 32.0, 44.0].into_iter().enumerate() {
        let rib_strength = if idx == 0 {
            0.85
        } else if idx == 1 {
            0.55
        } else {
            0.35
        };
        let alpha = ((72.0 + 135.0 * crispness) * rib_strength) as u8;
        let rib_col = Color32::from_rgba_unmultiplied(255, 224, 214, alpha);
        push_band_clipped(rib_off - rib_soft, rib_off, Color32::TRANSPARENT, rib_col);
        push_band_clipped(rib_off, rib_off + rib_soft, rib_col, Color32::TRANSPARENT);
    }

    // 4. Crisp specular bevel gleam right along the sharpened edge (or oversharpening white-pink
    //    ringing halo when `halo > 0.0`!).
    if crispness > 0.25 && halo <= 0.01 {
        let bevel_a = ((crispness - 0.25) / 0.75 * 140.0) as u8;
        let bevel_c = Color32::from_rgba_unmultiplied(255, 226, 216, bevel_a);
        push_band_clipped(half_b - 0.8, half_b + 1.2, bevel_c, Color32::TRANSPARENT);
    }
    if halo > 0.01 {
        // Dark undershoot ring on the dark side + glaring bright overshoot ring on the bright side.
        let dark_ring = Color32::from_rgba_unmultiplied(0, 0, 0, (185.0 * halo) as u8);
        push_band_clipped(
            -half_b - 4.5,
            -half_b - 1.5,
            Color32::TRANSPARENT,
            dark_ring,
        );
        push_band_clipped(
            -half_b - 1.5,
            -half_b + 0.5,
            dark_ring,
            Color32::TRANSPARENT,
        );

        let bright_ring = Color32::from_rgba_unmultiplied(255, 246, 250, (235.0 * halo) as u8);
        push_band_clipped(half_b, half_b + 2.2, bright_ring, bright_ring);
        push_band_clipped(
            half_b + 2.2,
            half_b + 6.5,
            bright_ring,
            Color32::TRANSPARENT,
        );
    }

    // 5. Crisp geometric micro-HUD emblem & parallel fine detail bars in the upper-left dark sky
    //    (soft/blurred on Bilinear side, razor-sharp studio vector contrast on sharpened side).
    let emblem_c = pos2(
        rect.left() + rect.width() * 0.30,
        rect.top() + rect.height() * 0.32,
    );
    let em_r = (rect.height() * 0.13).clamp(7.0, 13.0);
    let em_blur = (blend_px * 0.38).max(0.6);
    push_radial_glow_clipped(
        &mut mesh,
        emblem_c,
        em_r * 1.45 + em_blur,
        Color32::from_rgba_unmultiplied(
            ink.cyan().r(),
            ink.cyan().g(),
            ink.cyan().b(),
            (32.0 + 38.0 * crispness) as u8,
        ),
        Color32::TRANSPARENT,
        20,
        (x_min, x_max),
    );
    // Diamond crest polygon clipped cleanly to `[x_min, x_max]`
    let d_r = em_r * 0.72;
    let d_top = pos2(emblem_c.x, emblem_c.y - d_r);
    let d_right = pos2(emblem_c.x + d_r, emblem_c.y);
    let d_bot = pos2(emblem_c.x, emblem_c.y + d_r);
    let d_left = pos2(emblem_c.x - d_r, emblem_c.y);
    let d_col = Color32::from_rgba_unmultiplied(210, 232, 252, (95.0 + 135.0 * crispness) as u8);
    let d_edge = Color32::from_rgba_unmultiplied(
        ink.cyan().r(),
        ink.cyan().g(),
        ink.cyan().b(),
        (65.0 + 140.0 * crispness) as u8,
    );
    push_tri_clipped_x(
        &mut mesh,
        [(emblem_c, d_col), (d_top, d_edge), (d_right, d_edge)],
        x_min,
        x_max,
    );
    push_tri_clipped_x(
        &mut mesh,
        [(emblem_c, d_col), (d_right, d_edge), (d_bot, d_edge)],
        x_min,
        x_max,
    );
    push_tri_clipped_x(
        &mut mesh,
        [(emblem_c, d_col), (d_bot, d_edge), (d_left, d_edge)],
        x_min,
        x_max,
    );
    push_tri_clipped_x(
        &mut mesh,
        [(emblem_c, d_col), (d_left, d_edge), (d_top, d_edge)],
        x_min,
        x_max,
    );

    // Three micro-contrast horizontal detail bars right next to the crest (crossing the split zone)
    let bar_l = emblem_c.x + d_r + 8.0;
    let bar_r = (bar_l + rect.width() * 0.24).min(rect.right() - 12.0);
    for row in 0..3 {
        let by = emblem_c.y - 6.0 + row as f32 * 6.0;
        let len_scale = [1.0_f32, 0.74, 0.52][row];
        let br = bar_l + (bar_r - bar_l) * len_scale;
        let bl_c = bar_l.max(x_min);
        let br_c = br.min(x_max);
        if br_c > bl_c + 0.5 {
            let core_h = 1.1;
            let blur_h = (blend_px * 0.24).max(0.6);
            let bar_col =
                Color32::from_rgba_unmultiplied(228, 236, 248, (90.0 + 140.0 * crispness) as u8);
            push_vgrad(
                &mut mesh,
                Rect::from_min_max(pos2(bl_c, by - core_h - blur_h), pos2(br_c, by - core_h)),
                Color32::TRANSPARENT,
                bar_col,
            );
            push_vgrad(
                &mut mesh,
                Rect::from_min_max(pos2(bl_c, by - core_h), pos2(br_c, by + core_h)),
                bar_col,
                bar_col,
            );
            push_vgrad(
                &mut mesh,
                Rect::from_min_max(pos2(bl_c, by + core_h), pos2(br_c, by + core_h + blur_h)),
                bar_col,
                Color32::TRANSPARENT,
            );
        }
    }

    out.push(Shape::mesh(mesh));
}

pub(super) fn paint_interactive(
    pose: &Pose,
    rect: Rect,
    ink: &Ink,
    interaction: Interaction,
    out: &mut Vec<Shape>,
) {
    let cell_h = rect.height() / ROWS;
    let columns = (rect.width() / cell_h).round().max(1.0);
    let cell_w = rect.width() / columns;
    let active_blend = pose[0].max(0.02) * cell_h;
    let soft_blend = SOFT * cell_h;
    let halo = pose[1].clamp(0.0, 1.0);
    let split_x = (rect.left() + interaction.split * rect.width())
        .clamp(rect.left() + 14.0, rect.right() - 14.0);

    let along = vec2(0.84, -0.54).normalized();
    let across = vec2(-along.y, along.x);
    let far = rect.width() + rect.height();
    let at = |run: f32, off: f32| rect.center() + along * run + across * off;

    // -----------------------------------------------------------------------
    // High Contrast: Pure crisp vector pixel schematic (zero meshes/alpha)
    // -----------------------------------------------------------------------
    if ink.high {
        out.push(Shape::rect_stroke(
            rect,
            CornerRadius::ZERO,
            Stroke::new(1.0, ink.quiet),
            StrokeKind::Inside,
        ));
        for column in 1..columns as usize {
            let x = (rect.left() + column as f32 * cell_w).round() + 0.5;
            out.push(Shape::line_segment(
                [pos2(x, rect.top()), pos2(x, rect.bottom())],
                Stroke::new(1.0, ink.quiet),
            ));
        }
        for row in 1..ROWS as usize {
            let y = (rect.top() + row as f32 * cell_h).round() + 0.5;
            out.push(Shape::line_segment(
                [pos2(rect.left(), y), pos2(rect.right(), y)],
                Stroke::new(1.0, ink.quiet),
            ));
        }
        let push_clipped_seg =
            |a: Pos2, b: Pos2, x_min: f32, x_max: f32, stroke: Stroke, out: &mut Vec<Shape>| {
                let dx = b.x - a.x;
                if dx.abs() < 1e-4 {
                    if a.x >= x_min && a.x <= x_max {
                        out.push(Shape::line_segment([a, b], stroke));
                    }
                    return;
                }
                let t0 = ((x_min - a.x) / dx).clamp(0.0, 1.0);
                let t1 = ((x_max - a.x) / dx).clamp(0.0, 1.0);
                let (lo, hi) = if t0 <= t1 { (t0, t1) } else { (t1, t0) };
                if hi > lo + 1e-4 {
                    out.push(Shape::line_segment(
                        [
                            pos2(a.x + dx * lo, a.y + (b.y - a.y) * lo),
                            pos2(a.x + dx * hi, a.y + (b.y - a.y) * hi),
                        ],
                        stroke,
                    ));
                }
            };
        // Left side: wide soft Bilinear baseline; Right side: active sharpened convergence.
        for (blend, x0, x1) in [
            (soft_blend, rect.left(), split_x),
            (active_blend, split_x, rect.right()),
        ] {
            for off in [-blend / 2.0, blend / 2.0] {
                push_clipped_seg(
                    at(-far, off),
                    at(far, off),
                    x0,
                    x1,
                    Stroke::new(2.0, ink.get),
                    out,
                );
            }
            let mut off = blend / 2.0 + 9.0;
            while off < far {
                push_clipped_seg(
                    at(-far, off),
                    at(far, off),
                    x0,
                    x1,
                    Stroke::new(1.0, ink.get),
                    out,
                );
                off += 9.0;
            }
        }
        paint_split_handle(split_x, rect, interaction, ink, out);
        return;
    }

    // -----------------------------------------------------------------------
    // Calibrated Optical Split View: Left = Soft Source, Right = Active Output
    // -----------------------------------------------------------------------
    paint_optical_half(rect, rect.left(), split_x, soft_blend, 0.0, ink, out);
    paint_optical_half(rect, split_x, rect.right(), active_blend, halo, ink, out);

    // Refined enlarged source pixel grid overlay (subtly clearer on left source side, ultra-fine
    // calibration hairlines on right sharpened output side).
    let left_grid = Color32::from_rgba_unmultiplied(190, 204, 228, 34);
    let right_grid = Color32::from_rgba_unmultiplied(190, 204, 228, 18);
    for column in 1..columns as usize {
        let x = (rect.left() + column as f32 * cell_w).round() + 0.5;
        let col = if x < split_x { left_grid } else { right_grid };
        out.push(Shape::line_segment(
            [pos2(x, rect.top()), pos2(x, rect.bottom())],
            Stroke::new(1.0, col),
        ));
    }
    for row in 1..ROWS as usize {
        let y = (rect.top() + row as f32 * cell_h).round() + 0.5;
        if split_x > rect.left() + 1.0 {
            out.push(Shape::line_segment(
                [pos2(rect.left(), y), pos2(split_x, y)],
                Stroke::new(1.0, left_grid),
            ));
        }
        if split_x < rect.right() - 1.0 {
            out.push(Shape::line_segment(
                [pos2(split_x, y), pos2(rect.right(), y)],
                Stroke::new(1.0, right_grid),
            ));
        }
    }
    // Crisp micro-crosshairs at pixel intersections on the source side for laboratory precision.
    let cross_col = Color32::from_rgba_unmultiplied(220, 230, 248, 55);
    for column in 1..columns as usize {
        let x = (rect.left() + column as f32 * cell_w).round() + 0.5;
        if x > split_x - 3.0 {
            break;
        }
        for row in 1..ROWS as usize {
            let y = (rect.top() + row as f32 * cell_h).round() + 0.5;
            out.push(Shape::line_segment(
                [pos2(x - 2.0, y), pos2(x + 2.0, y)],
                Stroke::new(1.0, cross_col),
            ));
            out.push(Shape::line_segment(
                [pos2(x, y - 2.0), pos2(x, y + 2.0)],
                Stroke::new(1.0, cross_col),
            ));
        }
    }

    // Subtle optical magnifier ring centered on the edge intersection with `split_x` when hovered/active.
    if interaction.hover > 0.04 {
        let edge_y_at_split = rect.center().y + (split_x - rect.center().x) * (along.y / along.x);
        let lens_c = pos2(
            split_x,
            edge_y_at_split.clamp(rect.top() + 18.0, rect.bottom() - 18.0),
        );
        let lens_r = (rect.height() * 0.28).clamp(16.0, 28.0);
        out.push(Shape::circle_stroke(
            lens_c,
            lens_r,
            Stroke::new(
                1.2,
                Color32::from_rgba_unmultiplied(245, 247, 250, (95.0 * interaction.hover) as u8),
            ),
        ));
    }

    // Interactive Before/After split loupe handle.
    paint_split_handle(split_x, rect, interaction, ink, out);
}
