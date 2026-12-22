//! The Video scaling & position studio visualizer:
//! - A sleek anodized display bezel with recessed dark cavity and minimalist studio stand.
//! - Inside the video frame: a widescreen 21:9 atmospheric horizon landscape, 4 miniature corner
//!   game-HUD brackets, and a precision center targeting reticle (circular when aspect is preserved,
//!   visibly squashed into an oval under Stretch).
//! - Outside the bezel in Fill mode: dimmed hatched crop overflow wings showing the exact game HUD
//!   and horizon edges that get cropped off.
//!
//! Hovering illuminates active dimension/crop guides and subtle parallax; clicking toggles a
//! precision safe-area & alignment guide grid. High Contrast renders pure opaque linework.

use super::*;

const SCREEN: f32 = 16.0 / 9.0;
/// The video's shape, wider than the screen so Fit has bars to show.
const VIDEO: f32 = 2.4;
/// How wide Fill makes the video, in screen widths, and how tall Fit leaves it, in screen heights.
pub(super) const FILL_W: f32 = VIDEO / SCREEN;
pub(super) const FIT_H: f32 = SCREEN / VIDEO;
/// The video at its own size, smaller than the screen.
const OWN: f32 = 0.6;
/// The circle's radius, as a part of the video's height.
const CIRCLE: f32 = 0.3;

/// The video's width in screen widths, its height in screen heights, how far its middle sits from
/// the screen's (in screen heights, up is negative), and the circle's two radii in screen heights.
pub(super) fn pose(scaling: VideoScaling, top: bool) -> Pose {
    let (w, h, squeeze) = match scaling {
        VideoScaling::Fit => (1.0, FIT_H, 1.0),
        VideoScaling::Fill => (FILL_W, 1.0, 1.0),
        VideoScaling::Stretch => (1.0, 1.0, 1.0 / FILL_W),
        VideoScaling::Native => (OWN, OWN * FIT_H, 1.0),
    };
    // Only a video with room above it can sit at the top.
    let up = if top && h < 1.0 {
        -(1.0 - h) / 2.0
    } else {
        0.0
    };
    let mut pose = [0.0; POSE];
    pose[..5].copy_from_slice(&[w, h, up, CIRCLE * h * squeeze, CIRCLE * h]);
    pose
}

/// Evaluates a stylized sci-fi mountain/horizon ridge inside the video frame (`u in 0..1`).
fn video_ridge(u: f32) -> f32 {
    const PTS: [(f32, f32); 9] = [
        (0.00, 0.72),
        (0.11, 0.54),
        (0.24, 0.63),
        (0.37, 0.44),
        (0.50, 0.58),
        (0.64, 0.47),
        (0.77, 0.62),
        (0.89, 0.50),
        (1.00, 0.68),
    ];
    let u = u.clamp(0.0, 1.0);
    for w in PTS.windows(2) {
        if u <= w[1].0 {
            let t = ((u - w[0].0) / (w[1].0 - w[0].0).max(1e-5)).clamp(0.0, 1.0);
            return w[0].1 + (w[1].1 - w[0].1) * t;
        }
    }
    0.68
}

pub(super) fn paint_interactive(
    pose: &Pose,
    rect: Rect,
    ink: &Ink,
    interaction: Interaction,
    out: &mut Vec<Shape>,
) {
    paint_studio_backdrop(rect, ink, out);

    // Room on the sides for Fill's cropped wings and below for the minimalist anodized stand.
    let stand_h = 8.0;
    let avail_h = (rect.height() - stand_h - 14.0).max(32.0);
    let avail_w = (rect.width() - 20.0).max(48.0);
    let width = (avail_w / (FILL_W + 0.10)).min(avail_h * SCREEN);
    let height = width / SCREEN;
    let center = pos2(rect.center().x, rect.center().y - stand_h * 0.35);
    let screen = Rect::from_center_size(center, vec2(width, height));
    let middle = screen.center() + vec2(0.0, pose[2] * screen.height());
    let video = Rect::from_center_size(
        middle,
        vec2(pose[0] * screen.width(), pose[1] * screen.height()),
    );
    let seen = video.intersect(screen);

    // Subtle parallax motion inside the viewport only while hovered/live.
    let drift = if interaction.phase > 0.0 {
        (interaction.phase * 1.4).sin() * 2.5
    } else {
        0.0
    };

    // -----------------------------------------------------------------------
    // 1. Hardware Monitor Stand & Outer Anodized Bezel
    // -----------------------------------------------------------------------
    let bezel = screen.expand2(vec2(5.0, 4.5));
    let neck_w = (width * 0.14).clamp(12.0, 24.0);
    let foot_w = (width * 0.34).clamp(28.0, 62.0);
    let foot_y = bezel.bottom() + 6.5;

    if ink.high {
        out.push(Shape::line_segment(
            [pos2(center.x, bezel.bottom()), pos2(center.x, foot_y)],
            Stroke::new(1.5, ink.quiet),
        ));
        out.push(Shape::line_segment(
            [
                pos2(center.x - foot_w * 0.5, foot_y),
                pos2(center.x + foot_w * 0.5, foot_y),
            ],
            Stroke::new(2.0, ink.reference),
        ));
    } else {
        // Soft ground shadow + anodized aluminum stand neck batched into one pre-sized mesh
        let mut stand_mesh = Mesh::default();
        stand_mesh.vertices.reserve(32);
        stand_mesh.indices.reserve(72);
        push_radial_glow_clipped(
            &mut stand_mesh,
            pos2(center.x, foot_y + 1.5),
            foot_w * 0.85,
            Color32::from_rgba_unmultiplied(0, 0, 0, 120),
            Color32::TRANSPARENT,
            18,
            (rect.left(), rect.right()),
        );
        let neck = Rect::from_min_max(
            pos2(center.x - neck_w * 0.5, bezel.bottom() - 1.0),
            pos2(center.x + neck_w * 0.5, foot_y),
        );
        push_vgrad(
            &mut stand_mesh,
            neck,
            Color32::from_rgb(24, 30, 42),
            Color32::from_rgb(48, 56, 74),
        );
        out.push(Shape::mesh(stand_mesh));
        let foot = Rect::from_min_max(
            pos2(center.x - foot_w * 0.5, foot_y - 1.5),
            pos2(center.x + foot_w * 0.5, foot_y + 1.5),
        );
        out.push(Shape::rect_filled(
            foot,
            CornerRadius::same(2),
            Color32::from_rgb(66, 76, 98),
        ));
        out.push(Shape::line_segment(
            [
                pos2(foot.left() + 2.0, foot.top() + 0.5),
                pos2(foot.right() - 2.0, foot.top() + 0.5),
            ],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 75)),
        ));
        // Outer metallic monitor shell
        out.push(Shape::rect_filled(
            bezel,
            CornerRadius::same(6),
            Color32::from_rgb(24, 29, 41),
        ));
        out.push(Shape::rect_stroke(
            bezel,
            CornerRadius::same(6),
            Stroke::new(1.1, Color32::from_rgba_unmultiplied(210, 220, 238, 62)),
            StrokeKind::Inside,
        ));
        // Recessed deep black OLED screen cavity (letterbox bars / 1:1 surround)
        out.push(Shape::rect_filled(
            screen,
            CornerRadius::same(2),
            Color32::from_rgb(4, 6, 10),
        ));
    }

    // -----------------------------------------------------------------------
    // 2. Cropped Overflow Wings (when Fill extends past the display bezel)
    // -----------------------------------------------------------------------
    let crops_left = video.left() < screen.left() - 1.0;
    let crops_right = video.right() > screen.right() + 1.0;
    let cut_col = if ink.high {
        ink.get
    } else {
        let a = (145.0 + interaction.hover * 75.0) as u8;
        Color32::from_rgba_unmultiplied(
            ink.ruby_bright().r(),
            ink.ruby_bright().g(),
            ink.ruby_bright().b(),
            a,
        )
    };
    let cut = Stroke::new(1.3, cut_col);

    let paint_crop_wing = |wing: Rect, is_left: bool, out: &mut Vec<Shape>| {
        if !ink.high {
            let fill_a = (30.0 + interaction.hover * 28.0) as u8;
            out.push(Shape::rect_filled(
                wing,
                CornerRadius::same(2),
                Color32::from_rgba_unmultiplied(ink.get.r(), ink.get.g(), ink.get.b(), fill_a),
            ));
            // Subtle diagonal shear hatching inside cropped wing
            let step = 8.0;
            let mut sx = wing.left() - wing.height();
            while sx < wing.right() {
                let p0 = pos2(sx, wing.bottom());
                let p1 = pos2(sx + wing.height(), wing.top());
                // Clip segment to `wing`
                let t0 = ((wing.left() - p0.x) / (p1.x - p0.x)).clamp(0.0, 1.0);
                let t1 = ((wing.right() - p0.x) / (p1.x - p0.x)).clamp(0.0, 1.0);
                if t1 > t0 + 0.01 {
                    let a = pos2(p0.x + (p1.x - p0.x) * t0, p0.y + (p1.y - p0.y) * t0);
                    let b = pos2(p0.x + (p1.x - p0.x) * t1, p0.y + (p1.y - p0.y) * t1);
                    out.push(Shape::line_segment(
                        [a, b],
                        Stroke::new(
                            1.0,
                            Color32::from_rgba_unmultiplied(
                                ink.ruby_bright().r(),
                                ink.ruby_bright().g(),
                                ink.ruby_bright().b(),
                                52,
                            ),
                        ),
                    ));
                }
                sx += step;
            }
            // Ghosted mini HUD bar cropped outside the screen so players immediately see HUD loss!
            let hud_x = if is_left {
                wing.left() + 4.0
            } else {
                wing.right() - 14.0
            };
            if wing.width() > 14.0 {
                out.push(Shape::rect_filled(
                    Rect::from_min_size(pos2(hud_x, wing.top() + 5.0), vec2(10.0, 3.0)),
                    CornerRadius::same(1),
                    Color32::from_rgba_unmultiplied(235, 240, 248, 85),
                ));
                out.push(Shape::rect_filled(
                    Rect::from_min_size(pos2(hud_x, wing.bottom() - 8.0), vec2(10.0, 3.0)),
                    CornerRadius::same(1),
                    Color32::from_rgba_unmultiplied(235, 240, 248, 70),
                ));
            }
        }
        let pts = if is_left {
            [
                pos2(screen.left(), wing.top()),
                wing.left_top(),
                wing.left_bottom(),
                pos2(screen.left(), wing.bottom()),
            ]
        } else {
            [
                pos2(screen.right(), wing.top()),
                wing.right_top(),
                wing.right_bottom(),
                pos2(screen.right(), wing.bottom()),
            ]
        };
        out.extend(Shape::dashed_line(&pts, cut, 4.0, 3.0));
    };

    if crops_left {
        paint_crop_wing(
            Rect::from_min_max(video.left_top(), pos2(screen.left(), video.bottom())),
            true,
            out,
        );
    }
    if crops_right {
        paint_crop_wing(
            Rect::from_min_max(pos2(screen.right(), video.top()), video.right_bottom()),
            false,
            out,
        );
    }

    // -----------------------------------------------------------------------
    // 3. Visible Atmospheric Game Viewport inside `seen`
    // -----------------------------------------------------------------------
    if seen.is_positive() {
        let horizon_y = video.top() + video.height() * 0.64;
        if !ink.high {
            let mut scene_mesh = Mesh::default();
            scene_mesh.vertices.reserve(128);
            scene_mesh.indices.reserve(256);
            // Deep atmospheric game sky gradient mapped to `seen`
            let sky_r = Rect::from_min_max(
                seen.left_top(),
                pos2(seen.right(), horizon_y.min(seen.bottom())),
            );
            push_vgrad(
                &mut scene_mesh,
                sky_r,
                Color32::from_rgb(13, 18, 36),
                Color32::from_rgb(108, 28, 62),
            );
            // Warm glowing horizon sun clipped cleanly to `seen`
            let orb = pos2(middle.x + drift, horizon_y - video.height() * 0.14);
            let orb_r = (video.height() * 0.24).clamp(6.0, 18.0);
            push_radial_glow_clipped(
                &mut scene_mesh,
                orb,
                orb_r * 2.2,
                Color32::from_rgba_unmultiplied(248, 128, 122, 130),
                Color32::TRANSPARENT,
                22,
                (seen.left(), seen.right()),
            );
            push_radial_glow_clipped(
                &mut scene_mesh,
                orb,
                orb_r * 0.72,
                Color32::from_rgba_unmultiplied(255, 228, 198, 215),
                Color32::from_rgba_unmultiplied(248, 132, 118, 0),
                18,
                (seen.left(), seen.right()),
            );
            // Distant game mountain range sampled in full `video` U coordinates (so Fill truly crops it!)
            let u0 = ((seen.left() - video.left()) / video.width().max(1.0)).clamp(0.0, 1.0);
            let u1 = ((seen.right() - video.left()) / video.width().max(1.0)).clamp(0.0, 1.0);
            let steps = 22;
            let first = scene_mesh.vertices.len() as u32;
            for s in 0..=steps {
                let u = u0 + (u1 - u0) * (s as f32 / steps as f32);
                let px = seen.left() + (s as f32 / steps as f32) * seen.width();
                let py = (video.top() + video_ridge(u) * video.height())
                    .clamp(seen.top(), seen.bottom());
                scene_mesh.colored_vertex(pos2(px, py), Color32::from_rgb(46, 18, 38));
                scene_mesh.colored_vertex(pos2(px, seen.bottom()), Color32::from_rgb(10, 12, 22));
            }
            for s in 0..steps as u32 {
                let a = first + s * 2;
                scene_mesh.add_triangle(a, a + 2, a + 1);
                scene_mesh.add_triangle(a + 1, a + 2, a + 3);
            }
            out.push(Shape::mesh(scene_mesh));

            // Subtle perspective ground lines in lower third
            let ground_top = (video.top() + video.height() * 0.72).clamp(seen.top(), seen.bottom());
            if seen.bottom() > ground_top + 4.0 {
                out.push(Shape::line_segment(
                    [
                        pos2(seen.left() + 1.0, ground_top),
                        pos2(seen.right() - 1.0, ground_top),
                    ],
                    Stroke::new(1.0, Color32::from_rgba_unmultiplied(248, 148, 140, 58)),
                ));
                for k in -2..=2 {
                    let gx_top = middle.x + k as f32 * (video.width() * 0.08);
                    let gx_bot = middle.x + k as f32 * (video.width() * 0.22);
                    if gx_top >= seen.left() && gx_top <= seen.right() {
                        out.push(Shape::line_segment(
                            [
                                pos2(gx_top, ground_top),
                                pos2(gx_bot.clamp(seen.left(), seen.right()), seen.bottom()),
                            ],
                            Stroke::new(1.0, Color32::from_rgba_unmultiplied(248, 120, 138, 34)),
                        ));
                    }
                }
            }

            // Miniature corner game-HUD bars anchored to `video` (visible in Fit/Stretch/1:1,
            // naturally cropped away in Fill!).
            let hud_pad = 5.0;
            let bar_w = (video.width() * 0.11).clamp(8.0, 18.0);
            let hud_col = Color32::from_rgba_unmultiplied(238, 242, 250, 165);
            let hud_accent = Color32::from_rgba_unmultiplied(
                ink.ruby_bright().r(),
                ink.ruby_bright().g(),
                ink.ruby_bright().b(),
                210,
            );
            // Top-left health & stamina bars
            let tl_x = video.left() + hud_pad;
            let tl_y = video.top() + hud_pad;
            if tl_x + bar_w < seen.right() && tl_x >= seen.left() + 1.0 {
                out.push(Shape::rect_filled(
                    Rect::from_min_size(pos2(tl_x, tl_y), vec2(bar_w, 2.5)),
                    CornerRadius::same(1),
                    hud_accent,
                ));
                out.push(Shape::rect_filled(
                    Rect::from_min_size(pos2(tl_x, tl_y + 4.0), vec2(bar_w * 0.65, 2.0)),
                    CornerRadius::same(1),
                    hud_col,
                ));
            }
            // Top-right mini radar ring
            let tr_c = pos2(video.right() - hud_pad - 4.5, video.top() + hud_pad + 4.5);
            if tr_c.x - 4.5 >= seen.left() && tr_c.x + 4.5 <= seen.right() {
                out.push(Shape::circle_stroke(tr_c, 4.2, Stroke::new(1.0, hud_col)));
                out.push(Shape::circle_filled(
                    tr_c + vec2(1.0, -1.0),
                    1.3,
                    ink.cyan(),
                ));
            }
            // Bottom-left / bottom-right corner L-brackets
            let br = 4.5;
            if video.left() + hud_pad >= seen.left() {
                let p = pos2(video.left() + hud_pad, video.bottom() - hud_pad);
                out.push(Shape::line(
                    vec![pos2(p.x, p.y - br), p, pos2(p.x + br, p.y)],
                    Stroke::new(1.1, hud_col),
                ));
            }
            if video.right() - hud_pad <= seen.right() {
                let p = pos2(video.right() - hud_pad, video.bottom() - hud_pad);
                out.push(Shape::line(
                    vec![pos2(p.x - br, p.y), p, pos2(p.x, p.y - br)],
                    Stroke::new(1.1, hud_col),
                ));
            }
        }

        // Precision Aspect-Ratio Targeting Reticle (true circle in Fit/Fill/1:1; squashed oval in Stretch!)
        let rx = pose[3] * screen.height();
        let ry = pose[4] * screen.height();
        let stretched = (rx - ry).abs() > 1.5;
        let reticle_col = if ink.high {
            ink.get
        } else if stretched {
            Color32::from_rgb(255, 198, 112)
        } else {
            Color32::from_rgba_unmultiplied(248, 250, 255, 230)
        };
        if !ink.high {
            out.push(Shape::ellipse_filled(
                middle,
                vec2(rx, ry),
                Color32::from_rgba_unmultiplied(ink.get.r(), ink.get.g(), ink.get.b(), 28),
            ));
        }
        out.push(Shape::ellipse_stroke(
            middle,
            vec2(rx, ry),
            Stroke::new(1.6, reticle_col),
        ));
        // Inner secondary reticle ring + precision crosshairs
        out.push(Shape::ellipse_stroke(
            middle,
            vec2(rx * 0.45, ry * 0.45),
            Stroke::new(
                1.0,
                if ink.high {
                    ink.reference
                } else {
                    Color32::from_rgba_unmultiplied(245, 247, 250, 125)
                },
            ),
        ));
        let tick = 3.5;
        let tick_col = if ink.high { ink.reference } else { reticle_col };
        out.push(Shape::line_segment(
            [
                pos2(middle.x - rx - tick, middle.y),
                pos2(middle.x - rx + 2.0, middle.y),
            ],
            Stroke::new(1.1, tick_col),
        ));
        out.push(Shape::line_segment(
            [
                pos2(middle.x + rx - 2.0, middle.y),
                pos2(middle.x + rx + tick, middle.y),
            ],
            Stroke::new(1.1, tick_col),
        ));
        out.push(Shape::line_segment(
            [
                pos2(middle.x, middle.y - ry - tick),
                pos2(middle.x, middle.y - ry + 2.0),
            ],
            Stroke::new(1.1, tick_col),
        ));
        out.push(Shape::line_segment(
            [
                pos2(middle.x, middle.y + ry - 2.0),
                pos2(middle.x, middle.y + ry + tick),
            ],
            Stroke::new(1.1, tick_col),
        ));
        out.push(Shape::circle_filled(
            middle,
            1.8,
            if ink.high { ink.get } else { ink.ruby_bright() },
        ));

        // Stretch distortion axis hint arrows when stretched & hovered
        if stretched && (interaction.active || interaction.guide) {
            let arrow_col = if ink.high {
                ink.reference
            } else {
                Color32::from_rgba_unmultiplied(255, 198, 112, 220)
            };
            for dir in [-1.0_f32, 1.0] {
                let tip_x = middle.x + dir * (rx + 9.0);
                out.push(Shape::line(
                    vec![
                        pos2(tip_x - dir * 3.0, middle.y - 3.0),
                        pos2(tip_x, middle.y),
                        pos2(tip_x - dir * 3.0, middle.y + 3.0),
                    ],
                    Stroke::new(1.3, arrow_col),
                ));
            }
        }

        // Optional interactive safe-area / rule-of-thirds overlay on click toggle.
        if interaction.guide {
            let safe = screen.shrink2(vec2(screen.width() * 0.06, screen.height() * 0.07));
            let gcol = if ink.high {
                ink.quiet
            } else {
                Color32::from_rgba_unmultiplied(ink.cyan().r(), ink.cyan().g(), ink.cyan().b(), 150)
            };
            out.extend(Shape::dashed_line(
                &[
                    safe.left_top(),
                    safe.right_top(),
                    safe.right_bottom(),
                    safe.left_bottom(),
                    safe.left_top(),
                ],
                Stroke::new(1.0, gcol),
                3.0,
                3.0,
            ));
        }

        // Interactive letterbox / 1:1 margin indicator ticks inside empty dark bars.
        let top_bar = seen.top() - screen.top();
        let bot_bar = screen.bottom() - seen.bottom();
        if !ink.high && (interaction.hover > 0.05 || top_bar > 5.0 || bot_bar > 5.0) {
            let bar_a = (46.0 + interaction.hover * 95.0) as u8;
            let bar_col = Color32::from_rgba_unmultiplied(186, 198, 220, bar_a);
            if top_bar > 4.0 {
                let mid_y = (screen.top() + seen.top()) * 0.5;
                out.push(Shape::line_segment(
                    [pos2(center.x - 10.0, mid_y), pos2(center.x + 10.0, mid_y)],
                    Stroke::new(1.0, bar_col),
                ));
            }
            if bot_bar > 4.0 {
                let mid_y = (seen.bottom() + screen.bottom()) * 0.5;
                out.push(Shape::line_segment(
                    [pos2(center.x - 10.0, mid_y), pos2(center.x + 10.0, mid_y)],
                    Stroke::new(1.0, bar_col),
                ));
            }
        }

        // CANONICAL CONTRACT: the visible video frame stroke (`ink.get`, width `2.0`) — also
        // read by `preview_tests::video_drawn` to verify smooth spring transitions & reduced motion.
        out.push(Shape::rect_stroke(
            seen,
            CornerRadius::same(2),
            Stroke::new(2.0, ink.get),
            StrokeKind::Inside,
        ));
    }

    // Crisp outer display aperture frame (matching the `Screen` legend mark).
    out.push(Shape::rect_stroke(
        screen,
        CornerRadius::same(4),
        Stroke::new(
            1.8,
            if ink.high {
                ink.reference
            } else {
                Color32::from_rgb(174, 184, 204)
            },
        ),
        StrokeKind::Outside,
    ));
}
