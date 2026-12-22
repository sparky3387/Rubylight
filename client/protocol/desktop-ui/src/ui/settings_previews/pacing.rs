//! The Frame pacing & VRR studio visualizer:
//! - Upper band: a live gliding motion-target runway whose puck and trailing motion ghosts are
//!   driven directly by the chosen pacing schedule, revealing uneven jitter / tearing vs tight
//!   refresh lock vs velvety even smoothness vs VRR adaptive sync at a glance.
//! - Lower band: a precision dark frame-time oscilloscope showing incoming frames (luminous pearl
//!   nodes), curved arrival-to-present latency vectors, calibrated screen refresh rails, and
//!   bevelled luminous frame cadence pills.
//!
//! Hovering runs the 60 fps motion puck and playhead scanline; dragging scrubs frame-by-frame
//! across the timeline; clicking toggles live playback. Reduced Motion freezes to an iconic rest
//! frame; High Contrast drops to crisp opaque vector linework.

use super::*;

/// The refreshes across the canonical pose, and the frames it follows.
const REFRESHES: f32 = 16.0;
/// Visual timeline span (in refresh intervals) so even Smoothest's buffered tail never clips at
/// the viewport's right border.
const DISPLAY_SPAN: f32 = 19.4;
pub(super) const FRAMES: usize = 8;
/// The refreshes a frame is due: the screen refreshes twice for each.
const DUE: f32 = 2.0;

/// When each frame arrives, in refreshes: the third late, the fourth right behind it.
pub(super) const ARRIVES: [f32; FRAMES] = [0.6, 2.7, 5.35, 5.8, 8.7, 10.6, 12.8, 14.5];

/// When each frame is shown, in refreshes, then whether it is shown at all (1) or a newer one
/// took its turn (0).
pub(super) fn pose(choice: FramePacing, vsync: bool) -> Pose {
    let mut shown = [0.0; FRAMES];
    let mut kept = [1.0; FRAMES];
    let refresh = |frame: usize| ARRIVES[frame].ceil();
    for frame in 0..FRAMES {
        let before = frame.checked_sub(1).map(|earlier| shown[earlier]);
        shown[frame] = match choice {
            // At once when V-Sync is off; at the next refresh (newest frame) while V-Sync is on.
            FramePacing::Latency if !vsync => ARRIVES[frame] + 0.1,
            FramePacing::Latency => {
                if frame + 1 < FRAMES && refresh(frame + 1) == refresh(frame) {
                    kept[frame] = 0.0;
                }
                refresh(frame)
            }
            // At the next refresh, and only the newest: a frame with a newer one behind it by then is passed over.
            FramePacing::Balanced => {
                if frame + 1 < FRAMES && refresh(frame + 1) == refresh(frame) {
                    kept[frame] = 0.0;
                }
                refresh(frame)
            }
            // No sooner after the one before than a frame lasts.
            FramePacing::CapFps => {
                before.map_or(refresh(frame), |earlier| refresh(frame).max(earlier + DUE))
            }
            // A frame held back, so each takes its whole turn.
            FramePacing::Smoothness => before.map_or(refresh(frame) + DUE, |earlier| earlier + DUE),
        };
    }
    let mut pose = [0.0; POSE];
    pose[..FRAMES].copy_from_slice(&shown);
    pose[FRAMES..2 * FRAMES].copy_from_slice(&kept);
    pose
}

/// VRR: frames shown evenly as the game draws them, a little after.
pub(super) fn pose_vrr() -> Pose {
    let mut pose = [0.0; POSE];
    for frame in 0..FRAMES {
        pose[frame] = DUE * frame as f32 + 1.9;
        pose[FRAMES + frame] = 1.0;
    }
    pose
}

/// Evaluates the screen-presented motion position (`0..=1`) and latency offset at timeline time `t`.
fn sample_motion(shown: &[f32], kept: &[f32], t: f32) -> (f32, Option<usize>, bool) {
    let mut active_idx = None;
    for frame in 0..FRAMES {
        if kept[frame] > 0.5 && shown[frame] <= t {
            active_idx = Some(frame);
        }
    }
    let Some(idx) = active_idx else {
        return (0.04, None, false);
    };
    let next_time = (idx + 1..FRAMES)
        .find(|&n| kept[n] > 0.5)
        .map_or(shown[idx] + DUE, |n| shown[n]);
    let hold = (next_time - shown[idx]).max(0.25);
    let local = ((t - shown[idx]) / hold).clamp(0.0, 1.0);
    // Discrete step per displayed frame with subtle optical eye-tracking interpolation across the hold.
    let frame_u = (idx as f32 + local * 0.18) / (FRAMES as f32);
    let tearing = shown[idx].fract().abs() > 0.04 && (1.0 - shown[idx].fract().abs()) > 0.04;
    (
        (0.08 + frame_u * 0.84).clamp(0.06, 0.94),
        Some(idx),
        tearing,
    )
}

pub(super) fn paint_interactive(
    pose: &Pose,
    rect: Rect,
    ink: &Ink,
    vrr: bool,
    immediate_tearing: bool,
    interaction: Interaction,
    out: &mut Vec<Shape>,
) {
    paint_studio_backdrop(rect, ink, out);

    let (shown, kept) = (&pose[..FRAMES], &pose[FRAMES..2 * FRAMES]);
    let pad_x = 12.0_f32.min(rect.width() * 0.06);
    let inner_l = rect.left() + pad_x;
    let inner_r = rect.right() - pad_x;
    let span_w = (inner_r - inner_l).max(20.0);
    let x = |refresh: f32| inner_l + (refresh / DISPLAY_SPAN) * span_w;

    // Split viewport into top Gliding Motion-Target Runway (38%) and bottom Oscilloscope (62%).
    let split_y = rect.top() + rect.height() * 0.39;
    let runway = Rect::from_min_max(
        pos2(inner_l, rect.top() + 7.0),
        pos2(inner_r, split_y - 5.0),
    );
    let scope = Rect::from_min_max(
        pos2(inner_l, split_y + 5.0),
        pos2(inner_r, rect.bottom() - 7.0),
    );

    // Determine active timeline cursor `play_t`:
    // - Dragging scrubs across all refreshes.
    // - Hovering advances smoothly at 60 fps (unless paused).
    // - Rest sits at an iconic showcase instant right after the jitter cluster (`t = 10.1`) so
    //   even a still card shows cadence differences immediately.
    let play_t = if interaction.dragging {
        (interaction.split * DISPLAY_SPAN).clamp(0.4, DISPLAY_SPAN - 0.5)
    } else if interaction.phase > 0.0 {
        let cycle = DISPLAY_SPAN - 1.2;
        0.8 + ((interaction.phase * 3.2) % cycle)
    } else {
        10.1
    };

    // Subtle hairline separator between runway and oscilloscope.
    out.push(Shape::line_segment(
        [
            pos2(rect.left() + 8.0, split_y),
            pos2(rect.right() - 8.0, split_y),
        ],
        Stroke::new(
            1.0,
            if ink.high {
                ink.quiet
            } else {
                ink.stage_quiet()
            },
        ),
    ));

    // -----------------------------------------------------------------------
    // 1. Top Band: Live Gliding Motion-Target Runway
    // -----------------------------------------------------------------------
    let track_cy = runway.center().y;
    let track_h = (runway.height() * 0.48).clamp(10.0, 18.0);
    let track = Rect::from_center_size(
        pos2(runway.center().x, track_cy),
        vec2(runway.width(), track_h),
    );
    if ink.high {
        out.push(Shape::rect_stroke(
            track,
            CornerRadius::same(4),
            Stroke::new(1.0, ink.quiet),
            StrokeKind::Inside,
        ));
    } else {
        out.push(Shape::rect_filled(
            track,
            CornerRadius::same(5),
            Color32::from_rgba_unmultiplied(4, 6, 11, 210),
        ));
        out.push(Shape::rect_stroke(
            track,
            CornerRadius::same(5),
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 22)),
            StrokeKind::Inside,
        ));
    }
    // Fine graduation marks along the runway rail.
    let grad_steps = 16;
    for step in 1..grad_steps {
        let gx = track.left() + (step as f32 / grad_steps as f32) * track.width();
        let major = step % 4 == 0;
        let half = if major {
            track_h * 0.28
        } else {
            track_h * 0.14
        };
        out.push(Shape::line_segment(
            [pos2(gx, track_cy - half), pos2(gx, track_cy + half)],
            Stroke::new(
                1.0,
                if ink.high {
                    ink.quiet
                } else if major {
                    Color32::from_rgba_unmultiplied(154, 168, 196, 65)
                } else {
                    Color32::from_rgba_unmultiplied(154, 168, 196, 28)
                },
            ),
        ));
    }

    // Ideal network reference marker gliding ahead of the displayed puck (gap visualizes latency).
    let ideal_u = (0.08 + (play_t / REFRESHES).clamp(0.0, 1.0) * 0.84).clamp(0.06, 0.94);
    let ideal_x = track.left() + ideal_u * track.width();
    out.push(Shape::line_segment(
        [
            pos2(ideal_x, track.top() - 2.0),
            pos2(ideal_x, track.bottom() + 2.0),
        ],
        Stroke::new(
            1.2,
            if ink.high {
                ink.reference
            } else {
                Color32::from_rgba_unmultiplied(210, 220, 238, 120)
            },
        ),
    ));

    // Trailing motion cadence ghosts: sample 5 historical instants behind `play_t` so uneven
    // frame pacing bunches its ghosts while Smoothness/VRR produces silk-even spacing.
    let (puck_u, active_frame, has_tear) = sample_motion(shown, kept, play_t);
    let puck_x = track.left() + puck_u * track.width();
    let puck_r = (track_h * 0.34).clamp(3.2, 5.8);

    // Subtle latency tether between ideal network position and displayed puck.
    if (ideal_x - puck_x).abs() > 3.0 {
        out.push(Shape::line_segment(
            [pos2(puck_x, track_cy), pos2(ideal_x, track_cy)],
            Stroke::new(
                1.2,
                if ink.high {
                    ink.reference
                } else {
                    Color32::from_rgba_unmultiplied(235, 240, 248, 70)
                },
            ),
        ));
    }

    for ghost in (1..=4).rev() {
        let past_t = (play_t - ghost as f32 * (DUE * 0.92)).max(0.0);
        let (gu, _, _) = sample_motion(shown, kept, past_t);
        let gx = track.left() + gu * track.width();
        let fade = 1.0 - (ghost as f32 / 5.2);
        let gr = puck_r * (0.58 + 0.34 * fade);
        if ink.high {
            out.push(Shape::circle_stroke(
                pos2(gx, track_cy),
                gr,
                Stroke::new(1.0, ink.get),
            ));
        } else {
            let base = if vrr { ink.cyan() } else { ink.ruby_bright() };
            out.push(Shape::circle_filled(
                pos2(gx, track_cy),
                gr,
                Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), (fade * 95.0) as u8),
            ));
        }
    }

    // Leading aerodynamic motion puck.
    let puck_center = pos2(puck_x, track_cy);
    if ink.high {
        out.push(Shape::circle_filled(puck_center, puck_r, ink.get));
        out.push(Shape::circle_stroke(
            puck_center,
            puck_r + 2.0,
            Stroke::new(1.4, ink.reference),
        ));
    } else {
        let accent = if vrr { ink.mint() } else { ink.ruby_bright() };
        let mut glow = Mesh::default();
        glow.vertices.reserve(24);
        glow.indices.reserve(64);
        push_radial_glow_clipped(
            &mut glow,
            puck_center,
            puck_r * 3.1,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 130),
            Color32::TRANSPARENT,
            20,
            (track.left(), track.right()),
        );
        out.push(Shape::mesh(glow));
        // Aerodynamic chevron/orb puck
        out.push(Shape::circle_filled(puck_center, puck_r, accent));
        out.push(Shape::circle_filled(
            puck_center,
            puck_r * 0.48,
            Color32::from_rgb(255, 248, 250),
        ));
        if immediate_tearing || has_tear {
            // Subtle crisp horizontal tear-shear line cutting across the puck when V-Sync is off.
            out.push(Shape::line_segment(
                [
                    pos2(puck_x - puck_r * 1.9, track_cy),
                    pos2(puck_x + puck_r * 1.9, track_cy),
                ],
                Stroke::new(1.2, Color32::from_rgba_unmultiplied(255, 214, 102, 220)),
            ));
        }
    }

    // Compact playback glyph pill in the top-right corner of the runway (vector icon only).
    let badge_c = pos2(runway.right() - 9.0, runway.top() + 5.5);
    if !ink.high {
        out.push(Shape::circle_filled(
            badge_c,
            6.5,
            Color32::from_rgba_unmultiplied(18, 23, 35, if interaction.active { 235 } else { 150 }),
        ));
        out.push(Shape::circle_stroke(
            badge_c,
            6.5,
            Stroke::new(
                1.0,
                Color32::from_rgba_unmultiplied(
                    235,
                    240,
                    248,
                    if interaction.active { 120 } else { 42 },
                ),
            ),
        ));
    }
    let glyph_col = if ink.high {
        ink.reference
    } else if interaction.active && !interaction.paused {
        ink.ruby_bright()
    } else {
        ink.stage_muted()
    };
    if interaction.active && !interaction.paused {
        // Pause bars (currently playing)
        out.push(Shape::line_segment(
            [
                pos2(badge_c.x - 2.0, badge_c.y - 2.6),
                pos2(badge_c.x - 2.0, badge_c.y + 2.6),
            ],
            Stroke::new(1.4, glyph_col),
        ));
        out.push(Shape::line_segment(
            [
                pos2(badge_c.x + 2.0, badge_c.y - 2.6),
                pos2(badge_c.x + 2.0, badge_c.y + 2.6),
            ],
            Stroke::new(1.4, glyph_col),
        ));
    } else {
        // Play triangle
        let tri = vec![
            pos2(badge_c.x - 1.8, badge_c.y - 2.8),
            pos2(badge_c.x + 2.8, badge_c.y),
            pos2(badge_c.x - 1.8, badge_c.y + 2.8),
        ];
        if ink.high {
            out.push(Shape::closed_line(tri, Stroke::new(1.2, glyph_col)));
        } else {
            out.push(Shape::convex_polygon(tri, glyph_col, Stroke::NONE));
        }
    }

    // -----------------------------------------------------------------------
    // 2. Bottom Band: Calibrated Frame-Time Oscilloscope
    // -----------------------------------------------------------------------
    let dots_y = scope.top() + 7.0;
    let bar_top = scope.bottom() - 28.0;
    let bar_bottom = scope.bottom() - 7.0;
    let bar_mid = (bar_top + bar_bottom) * 0.5;
    let bar_half_h = (bar_bottom - bar_top) * 0.5;

    // Refresh rails: adaptive cyan-mint ticks aligned to each presented frame for VRR, or fixed
    // vertical display refresh gridlines for fixed-refresh modes. In High Contrast, ticks frame
    // above and below the cadence lane cleanly without striking through hollow pills.
    let push_tick = |at: f32, col: Color32, width: f32, out: &mut Vec<Shape>| {
        if ink.high {
            out.push(Shape::line_segment(
                [pos2(at, bar_top - 6.0), pos2(at, bar_top - 2.0)],
                Stroke::new(width, col),
            ));
            out.push(Shape::line_segment(
                [pos2(at, bar_bottom + 2.0), pos2(at, bar_bottom + 6.0)],
                Stroke::new(width, col),
            ));
        } else {
            out.push(Shape::line_segment(
                [pos2(at, bar_top - 6.0), pos2(at, bar_bottom + 5.0)],
                Stroke::new(width, col),
            ));
        }
    };
    if vrr {
        for &time in shown.iter().take(FRAMES) {
            let at = x(time).round() + 0.5;
            let col = if ink.high {
                ink.quiet
            } else {
                Color32::from_rgba_unmultiplied(ink.cyan().r(), ink.cyan().g(), ink.cyan().b(), 110)
            };
            push_tick(at, col, 1.2, out);
        }
    } else {
        for refresh in 0..=DISPLAY_SPAN.floor() as usize {
            let at = x(refresh as f32).round() + 0.5;
            let major = refresh % 2 == 0;
            let col = if ink.high {
                ink.quiet
            } else if major {
                Color32::from_rgba_unmultiplied(154, 168, 196, 64)
            } else {
                Color32::from_rgba_unmultiplied(154, 168, 196, 26)
            };
            push_tick(at, col, 1.0, out);
        }
    }

    // Subtle baseline rail along arrival row and cadence floor.
    out.push(Shape::line_segment(
        [pos2(inner_l, dots_y), pos2(inner_r, dots_y)],
        Stroke::new(
            1.0,
            if ink.high {
                ink.quiet
            } else {
                Color32::from_rgba_unmultiplied(154, 168, 196, 28)
            },
        ),
    ));
    out.push(Shape::line_segment(
        [
            pos2(inner_l, bar_bottom + 4.5),
            pos2(inner_r, bar_bottom + 4.5),
        ],
        Stroke::new(
            1.0,
            if ink.high {
                ink.quiet
            } else {
                Color32::from_rgba_unmultiplied(154, 168, 196, 36)
            },
        ),
    ));

    // Playhead scanline across the oscilloscope when hovering, playing, or scrubbing.
    if interaction.active || interaction.phase > 0.0 {
        let scan_x = x(play_t);
        out.push(Shape::line_segment(
            [pos2(scan_x, scope.top()), pos2(scan_x, scope.bottom())],
            Stroke::new(
                1.2,
                if ink.high {
                    ink.reference
                } else {
                    Color32::from_rgba_unmultiplied(245, 247, 250, 120)
                },
            ),
        ));
    }

    const GAP: f32 = 2.5;
    let mut pill_sheens = if !ink.high {
        let mut m = Mesh::default();
        m.vertices.reserve(FRAMES * 4);
        m.indices.reserve(FRAMES * 6);
        Some(m)
    } else {
        None
    };
    let mut pill_overlays: [Option<(Rect, bool)>; FRAMES] = [None; FRAMES];
    for frame in 0..FRAMES {
        let here = kept[frame].clamp(0.0, 1.0);
        let arrives = pos2(x(ARRIVES[frame]), dots_y);
        let is_selected =
            active_frame == Some(frame) && (interaction.active || interaction.phase > 0.0);

        // Smooth curved S-connector from incoming network node to displayed frame leading edge.
        if here > 0.02 {
            let start = arrives + vec2(0.0, 4.0);
            let end = pos2(x(shown[frame]) + 2.0, bar_top - 2.0);
            let mid_y = (start.y + end.y) * 0.5;
            let mut curve = Vec::with_capacity(7);
            for s in 0..=6 {
                let u = s as f32 / 6.0;
                // Smooth cubic Hermite interpolation (vertical tangent at endpoints).
                let ease = u * u * (3.0 - 2.0 * u);
                let px = start.x + (end.x - start.x) * ease;
                let py = if u < 0.5 {
                    start.y + (mid_y - start.y) * (u * 2.0)
                } else {
                    mid_y + (end.y - mid_y) * ((u - 0.5) * 2.0)
                };
                curve.push(pos2(px, py));
            }
            let conn_col = if ink.high {
                ink.reference
            } else if is_selected {
                Color32::from_rgba_unmultiplied(245, 247, 250, 210)
            } else {
                Color32::from_rgba_unmultiplied(178, 190, 212, (115.0 * here) as u8)
            };
            out.push(Shape::line(
                curve,
                Stroke::new(if is_selected { 1.5 } else { 1.1 }, conn_col),
            ));
        }

        // Incoming network arrival telemetry node.
        if here > 0.5 {
            if !ink.high {
                out.push(Shape::circle_filled(
                    arrives,
                    5.2,
                    Color32::from_rgba_unmultiplied(
                        220,
                        228,
                        244,
                        if is_selected { 72 } else { 30 },
                    ),
                ));
            }
            out.push(Shape::circle_filled(
                arrives,
                if is_selected { 3.4 } else { 2.8 },
                if ink.high {
                    ink.reference
                } else {
                    ink.stage_ink()
                },
            ));
        } else {
            // Passed-over late frame: crisp hollow ring.
            out.push(Shape::circle_stroke(
                arrives,
                3.0,
                Stroke::new(
                    1.4,
                    if ink.high {
                        ink.reference
                    } else {
                        ink.stage_muted()
                    },
                ),
            ));
        }

        if here <= 0.02 {
            continue;
        }

        // Displayed frame cadence pill: width equals exact on-screen hold time.
        let until = (frame + 1..FRAMES)
            .find(|&next| kept[next] > 0.5)
            .map_or(shown[frame] + DUE, |next| shown[next]);
        let left = x(shown[frame]);
        let right = (x(until) - GAP).max(left + 4.0);
        let half = bar_half_h * here;
        let pill = Rect::from_min_max(pos2(left, bar_mid - half), pos2(right, bar_mid + half));

        if ink.high {
            out.push(Shape::rect_stroke(
                pill,
                CornerRadius::same(4),
                Stroke::new(if is_selected { 2.2 } else { 1.5 }, ink.get),
                StrokeKind::Inside,
            ));
            if is_selected {
                out.push(Shape::line_segment(
                    [
                        pos2(pill.left() + 3.0, pill.center().y),
                        pos2(pill.right() - 3.0, pill.center().y),
                    ],
                    Stroke::new(1.5, ink.reference),
                ));
            }
        } else {
            // Ambient glow beneath pill
            let glow_col = if vrr {
                Color32::from_rgba_unmultiplied(
                    ink.cyan().r(),
                    ink.cyan().g(),
                    ink.cyan().b(),
                    if is_selected { 78 } else { 32 },
                )
            } else {
                Color32::from_rgba_unmultiplied(
                    ink.get.r(),
                    ink.get.g(),
                    ink.get.b(),
                    if is_selected { 92 } else { 42 },
                )
            };
            out.push(Shape::rect_filled(
                pill.expand2(vec2(1.5, 2.0)),
                CornerRadius::same(6),
                glow_col,
            ));

            // Main ruby pill body (preserving `ink.get` for tests & brand unity)
            let body_col = if is_selected {
                ink.ruby_bright()
            } else {
                ink.get
            };
            out.push(Shape::rect_filled(pill, CornerRadius::same(4), body_col));

            // Batch all pill metallic sheens into a single Mesh (pills are disjoint).
            let inner = pill.shrink(1.0);
            if inner.is_positive()
                && let Some(sheens) = pill_sheens.as_mut()
            {
                let top_hi = Color32::from_rgba_unmultiplied(
                    255,
                    255,
                    255,
                    if is_selected { 76 } else { 44 },
                );
                let bot_sh = Color32::from_rgba_unmultiplied(12, 4, 10, 72);
                push_vgrad(sheens, inner, top_hi, bot_sh);
            }
            pill_overlays[frame] = Some((pill, is_selected));
        }
    }
    if let Some(sheens) = pill_sheens
        && !sheens.vertices.is_empty()
    {
        out.push(Shape::mesh(sheens));
    }
    for (pill, is_selected) in pill_overlays.into_iter().flatten() {
        // Crisp specular top catchlight + subtle VRR cyan edge pip
        if pill.width() > 8.0 {
            out.push(Shape::line_segment(
                [
                    pos2(pill.left() + 3.0, pill.top() + 1.5),
                    pos2(pill.right() - 3.0, pill.top() + 1.5),
                ],
                Stroke::new(
                    1.1,
                    Color32::from_rgba_unmultiplied(
                        255,
                        240,
                        245,
                        if is_selected { 210 } else { 125 },
                    ),
                ),
            ));
        }
        if vrr {
            out.push(Shape::line_segment(
                [
                    pos2(pill.left() + 1.5, pill.top() + 3.0),
                    pos2(pill.left() + 1.5, pill.bottom() - 3.0),
                ],
                Stroke::new(1.5, ink.cyan()),
            ));
        }
        if is_selected {
            out.push(Shape::rect_stroke(
                pill,
                CornerRadius::same(4),
                Stroke::new(1.2, Color32::from_rgba_unmultiplied(255, 255, 255, 220)),
                StrokeKind::Inside,
            ));
        }
    }
}
