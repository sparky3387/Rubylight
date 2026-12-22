//! Interactive studio-grade preview visualizers for the settings whose effects are easier to see
//! than to read (`client/design/README.md`, Settings):
//! - Frame pacing & VRR as a calibrated dark oscilloscope + live gliding motion-target stage.
//! - HDR as a studio reference sunset calibration plate + live tone curve with an interactive
//!   Before/After split loupe.
//! - Upscaling & sharpness as an optical micro-detail split-lens comparator over enlarged stream
//!   pixels.
//! - Video scaling & position as an anodized display bezel framing an atmospheric widescreen game
//!   viewport with targeting reticle and corner mini-HUD brackets.
//!
//! Every visualizer springs smoothly to new values, animates fluidly at 60 fps while hovered or
//! scrubbed, freezes cleanly to an iconic rest frame when idle or under Reduced Motion, and drops
//! to crisp pure-vector line schematics in High Contrast. The words come translated from the
//! caller.

use super::*;
use crate::config::{FramePacing, Upscaling, VideoScaling};
use egui::{Mesh, Shape};

mod edge;
mod pacing;
mod screen;
mod strip;
fn target_split_for(
    picture: Picture,
    dragging: bool,
    hovered: bool,
    pointer_x: Option<f32>,
    pinned_split: Option<f32>,
) -> f32 {
    if dragging {
        pointer_x.or(pinned_split).unwrap_or(DEFAULT_SPLIT)
    } else if let Some(pinned) = pinned_split {
        pinned
    } else if picture.has_split() {
        if hovered {
            pointer_x.unwrap_or(DEFAULT_SPLIT)
        } else {
            DEFAULT_SPLIT
        }
    } else {
        pointer_x.unwrap_or(DEFAULT_SPLIT)
    }
}

fn preview_uses_live_clock(
    picture: Picture,
    motion_on: bool,
    paused: bool,
    hovered: bool,
    dragging: bool,
) -> bool {
    picture.has_animation() && motion_on && !paused && (hovered || dragging)
}

#[cfg(test)]
mod preview_polish_tests {
    use super::*;

    #[test]
    fn pinned_split_overrides_hover_and_static_previews_skip_live_clock() {
        let tone = Picture::Tone { hdr: true };
        let edge = Picture::Edge {
            upscaling: Upscaling::Fsr1,
            sharpness: 0.5,
        };
        let pacing = Picture::Pacing(FramePacing::Balanced, true);
        let screen = Picture::Screen {
            scaling: VideoScaling::Fit,
            top: false,
        };

        // Pinned split wins over hover when not actively dragging; dragging still follows pointer.
        assert_eq!(
            target_split_for(tone, false, true, Some(0.8), Some(0.25)),
            0.25
        );
        assert_eq!(
            target_split_for(edge, false, true, Some(0.8), Some(0.30)),
            0.30
        );
        assert_eq!(
            target_split_for(tone, true, true, Some(0.8), Some(0.25)),
            0.8
        );
        assert_eq!(target_split_for(tone, false, true, Some(0.8), None), 0.8);

        // Continuous phase clock is enabled ONLY for animated previews (Pacing/Screen), never Tone/Edge.
        assert!(!preview_uses_live_clock(tone, true, false, true, false));
        assert!(!preview_uses_live_clock(edge, true, false, true, true));
        assert!(preview_uses_live_clock(pacing, true, false, true, false));
        assert!(preview_uses_live_clock(screen, true, false, true, false));
        assert!(!preview_uses_live_clock(pacing, true, true, true, false));
        assert!(!preview_uses_live_clock(pacing, false, false, true, false));
    }
}

#[cfg(test)]
mod tests;
mod tone;

pub(in crate::ui) use strip::{recommended_hdr_picture, recommended_pacing_picture};

/// The numbers a picture is drawn from; a change of value springs each to its new place.
pub(in crate::ui) type Pose = [f32; POSE];
pub(in crate::ui) const POSE: usize = 16;

/// The studio viewport's widest width, and the minimum room reserved for the caption and legend.
const PICTURE_W: f32 = 460.0;
const WORDS_MIN: f32 = 164.0;
const PAD: f32 = 12.0;

/// Default Before/After split position at rest.
const DEFAULT_SPLIT: f32 = 0.48;

/// Live pointer/playback state passed into each preview visualizer.
#[derive(Clone, Copy, Debug)]
pub(in crate::ui) struct Interaction {
    /// Continuous motion clock in seconds (`0.0` at idle rest or under Reduced Motion).
    pub phase: f32,
    /// Horizontal split or timeline scrub position in `0.0..=1.0`.
    pub split: f32,
    /// Pointer is actively hovering or scrubbing inside the viewport.
    pub active: bool,
    /// Pointer is actively dragging inside the viewport.
    pub dragging: bool,
    /// Smooth `0.0..=1.0` hover lift.
    pub hover: f32,
    /// User clicked to pause live playback on Pacing.
    pub paused: bool,
    /// User toggled alignment/safe-guide overlay on Screen.
    pub guide: bool,
}

impl Default for Interaction {
    fn default() -> Self {
        Self {
            phase: 0.0,
            split: DEFAULT_SPLIT,
            active: false,
            dragging: false,
            hover: 0.0,
            paused: false,
            guide: false,
        }
    }
}

/// Per-card transient interaction state stored in egui's temp memory.
#[derive(Clone, Copy, Debug)]
struct StageState {
    phase: f32,
    last_time: f64,
    pinned_split: Option<f32>,
    paused: bool,
    guide: bool,
}

impl Default for StageState {
    fn default() -> Self {
        Self {
            phase: 0.0,
            last_time: 0.0,
            pinned_split: None,
            paused: false,
            guide: false,
        }
    }
}

/// What a card draws, for the value chosen.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(in crate::ui) enum Picture {
    /// Frames arriving and frames shown, against the screen's refreshes (`vsync` decides whether
    /// `FramePacing::Latency` presents immediately between refreshes or waits for the next refresh).
    Pacing(FramePacing, bool),
    /// VRR: frames shown evenly as the game draws them.
    PacingVrr,
    /// A highlight ramp & calibration plate: clipped without HDR, full headroom with it.
    Tone { hdr: bool },
    /// An edge on the stream's pixels, as soft as the upscaler leaves it; `sharpness` is 0 to 1.
    Edge {
        upscaling: Upscaling,
        sharpness: f32,
    },
    /// The picture inside a screen of another shape; `top` sits it at the screen's top.
    Screen { scaling: VideoScaling, top: bool },
}

impl Picture {
    /// Where the picture's numbers rest for this value.
    pub(in crate::ui) fn pose(self) -> Pose {
        match self {
            Picture::Pacing(choice, vsync) => pacing::pose(choice, vsync),
            Picture::PacingVrr => pacing::pose_vrr(),
            Picture::Tone { hdr } => tone::pose(hdr),
            Picture::Edge {
                upscaling,
                sharpness,
            } => edge::pose(upscaling, sharpness),
            Picture::Screen { scaling, top } => screen::pose(scaling, top),
        }
    }

    /// How many of the pose's numbers the picture reads: only those have springs.
    fn numbers(self) -> usize {
        match self {
            Picture::Pacing(_, _) | Picture::PacingVrr => 2 * pacing::FRAMES,
            Picture::Tone { .. } => 1,
            Picture::Edge { .. } => 2,
            Picture::Screen { .. } => 5,
        }
    }

    /// Whether this picture hosts a horizontal Before/After split comparator.
    fn has_split(self) -> bool {
        matches!(self, Picture::Tone { .. } | Picture::Edge { .. })
    }

    /// Whether this picture uses the continuous animation phase clock (`Pacing`, `PacingVrr`,
    /// `Screen`). Static split comparators (`Tone`, `Edge`) do not read `interaction.phase`.
    fn has_animation(self) -> bool {
        !self.has_split()
    }

    /// Canonical rest frame of the picture at `pose`, inside `rect`.
    #[cfg(test)]
    pub(in crate::ui) fn paint(self, pose: &Pose, rect: Rect, ink: &Ink, out: &mut Vec<Shape>) {
        self.paint_interactive(pose, rect, ink, Interaction::default(), out);
    }

    /// Live interactive frame of the picture at `pose`, inside `rect`.
    pub(in crate::ui) fn paint_interactive(
        self,
        pose: &Pose,
        rect: Rect,
        ink: &Ink,
        interaction: Interaction,
        out: &mut Vec<Shape>,
    ) {
        match self {
            Picture::Pacing(_, vsync) => {
                pacing::paint_interactive(pose, rect, ink, false, !vsync, interaction, out)
            }
            Picture::PacingVrr => {
                pacing::paint_interactive(pose, rect, ink, true, false, interaction, out)
            }
            Picture::Tone { .. } => tone::paint_interactive(pose, rect, ink, interaction, out),
            Picture::Edge { .. } => edge::paint_interactive(pose, rect, ink, interaction, out),
            Picture::Screen { .. } => screen::paint_interactive(pose, rect, ink, interaction, out),
        }
    }
}

/// The colours a picture is drawn in, for the look in use.
///
/// Field layout is shared with `controller_studio.rs`.
#[derive(Clone, Copy, Debug)]
pub(in crate::ui) struct Ink {
    /// What the player gets: Rubylight Ruby (or high-contrast accent).
    pub get: Color32,
    /// Translucent accent wash inside a shape or under a line. Clear in high contrast.
    pub wash: Color32,
    /// The reference: neutral outline / label colour.
    pub reference: Color32,
    /// The reference's quiet lines: a grid, the refreshes.
    pub quiet: Color32,
    /// High contrast: lines only, in the label colours (no meshes or translucent fills).
    pub high: bool,
}

impl Ink {
    pub(in crate::ui) fn now() -> Self {
        let high = high_contrast();
        let accent = if high { *ACCENT_TEXT } else { *MOON };
        Ink {
            get: accent,
            wash: if high {
                Color32::TRANSPARENT
            } else {
                accent.gamma_multiply(0.22)
            },
            reference: *OUTLINE,
            quiet: if high {
                *OUTLINE_VARIANT
            } else {
                OUTLINE.gamma_multiply(0.34)
            },
            high,
        }
    }

    pub(super) fn is_day(&self) -> bool {
        !self.high && look() == Look::Day
    }

    /// Deep calibrated studio monitor stage base (always dark obsidian/slate except HC pure black).
    pub(super) fn studio_bg(&self) -> Color32 {
        if self.high {
            Color32::BLACK
        } else if self.is_day() {
            Color32::from_rgb(16, 20, 30)
        } else {
            Color32::from_rgb(7, 9, 15)
        }
    }

    /// Subtle upper ambient studio stage tone for depth gradient.
    pub(super) fn studio_bg_top(&self) -> Color32 {
        if self.high {
            Color32::BLACK
        } else if self.is_day() {
            Color32::from_rgb(24, 30, 44)
        } else {
            Color32::from_rgb(15, 19, 30)
        }
    }

    /// Luminous pearl-white ink inside the dark calibrated studio viewport.
    pub(super) fn stage_ink(&self) -> Color32 {
        if self.high {
            self.reference
        } else {
            Color32::from_rgb(235, 240, 248)
        }
    }

    /// Muted cool slate ink for secondary calibration ticks inside the dark viewport.
    pub(super) fn stage_muted(&self) -> Color32 {
        if self.high {
            self.reference
        } else {
            Color32::from_rgb(142, 154, 176)
        }
    }

    /// Quiet hairline grid colour inside the dark viewport.
    pub(super) fn stage_quiet(&self) -> Color32 {
        if self.high {
            self.quiet
        } else {
            Color32::from_rgba_unmultiplied(154, 168, 196, 46)
        }
    }

    /// Luminous bright ruby highlight (for studio specular rims and glowing edges on dark glass).
    pub(super) fn ruby_bright(&self) -> Color32 {
        if self.high {
            self.get
        } else {
            Color32::from_rgb(255, 86, 126)
        }
    }

    /// Adaptive-sync cyan accent (VRR cadence / precision reticle detail).
    pub(super) fn cyan(&self) -> Color32 {
        if self.high {
            self.reference
        } else {
            Color32::from_rgb(86, 204, 242)
        }
    }

    /// Smooth-lock emerald accent (VRR sync dot / optimal lock indicator).
    pub(super) fn mint(&self) -> Color32 {
        if self.high {
            self.reference
        } else {
            Color32::from_rgb(74, 222, 168)
        }
    }

    /// Warm sunlit dawn gold (matching Rubylight's `--media-dawn` horizon palette).
    pub(super) fn dawn(&self) -> Color32 {
        if self.high {
            self.reference
        } else {
            Color32::from_rgb(252, 226, 196)
        }
    }

    /// Atmospheric twilight rose.
    pub(super) fn rose(&self) -> Color32 {
        if self.high {
            self.get
        } else {
            Color32::from_rgb(214, 58, 98)
        }
    }

    /// Deep silhouetted mountain wine.
    pub(super) fn wine(&self) -> Color32 {
        if self.high {
            Color32::BLACK
        } else {
            Color32::from_rgb(56, 18, 38)
        }
    }

    /// A shape of what the player gets: filled, or outlined where nothing is filled.
    pub(super) fn block(&self, rect: Rect, round: u8, out: &mut Vec<Shape>) {
        if self.high {
            out.push(Shape::rect_stroke(
                rect,
                CornerRadius::same(round),
                Stroke::new(1.5, self.get),
                StrokeKind::Inside,
            ));
        } else {
            out.push(Shape::rect_filled(
                rect,
                CornerRadius::same(round),
                self.get,
            ));
        }
    }
}

// ---------------------------------------------------------------------------
// Shared vector / mesh rendering primitives for studio visualizers
// ---------------------------------------------------------------------------

/// Linearly blends two opaque or premultiplied `Color32`s in sRGB channel space.
pub(super) fn mix_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    let ch = |x: u8, y: u8| {
        ((f32::from(x) * inv + f32::from(y) * t)
            .round()
            .clamp(0.0, 255.0)) as u8
    };
    Color32::from_rgba_premultiplied(
        ch(a.r(), b.r()),
        ch(a.g(), b.g()),
        ch(a.b(), b.b()),
        ch(a.a(), b.a()),
    )
}

/// Pushes a 2-triangle vertical gradient rectangle mesh (caller ensures `!ink.high`).
pub(super) fn push_vgrad(mesh: &mut Mesh, rect: Rect, top: Color32, bottom: Color32) {
    if !rect.is_positive() {
        return;
    }
    let first = mesh.vertices.len() as u32;
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(rect.right_bottom(), bottom);
    mesh.colored_vertex(rect.left_bottom(), bottom);
    mesh.add_triangle(first, first + 1, first + 2);
    mesh.add_triangle(first, first + 2, first + 3);
}

/// Pushes a 2-triangle horizontal gradient rectangle mesh (caller ensures `!ink.high`).
pub(super) fn push_hgrad(mesh: &mut Mesh, rect: Rect, left: Color32, right: Color32) {
    if !rect.is_positive() {
        return;
    }
    let first = mesh.vertices.len() as u32;
    mesh.colored_vertex(rect.left_top(), left);
    mesh.colored_vertex(rect.right_top(), right);
    mesh.colored_vertex(rect.right_bottom(), right);
    mesh.colored_vertex(rect.left_bottom(), left);
    mesh.add_triangle(first, first + 1, first + 2);
    mesh.add_triangle(first, first + 2, first + 3);
}

/// Appends a single coloured triangle clipped against the vertical band `[x_min, x_max]` using
/// stack buffers (zero heap allocations).
pub(super) fn push_tri_clipped_x(
    mesh: &mut Mesh,
    tri: [(Pos2, Color32); 3],
    x_min: f32,
    x_max: f32,
) {
    if x_max <= x_min + 0.01 {
        return;
    }
    let min_x = tri[0].0.x.min(tri[1].0.x).min(tri[2].0.x);
    let max_x = tri[0].0.x.max(tri[1].0.x).max(tri[2].0.x);
    if max_x <= x_min || min_x >= x_max {
        return;
    }
    if min_x >= x_min && max_x <= x_max {
        let first = mesh.vertices.len() as u32;
        mesh.colored_vertex(tri[0].0, tri[0].1);
        mesh.colored_vertex(tri[1].0, tri[1].1);
        mesh.colored_vertex(tri[2].0, tri[2].1);
        mesh.add_triangle(first, first + 1, first + 2);
        return;
    }

    #[inline]
    fn clip_plane(
        input: &[(Pos2, Color32)],
        plane_x: f32,
        keep_ge: bool,
        out: &mut [(Pos2, Color32); 5],
    ) -> usize {
        let n = input.len();
        if n == 0 {
            return 0;
        }
        let mut count = 0usize;
        for i in 0..n {
            let a = input[i];
            let b = input[if i + 1 == n { 0 } else { i + 1 }];
            let a_in = if keep_ge {
                a.0.x >= plane_x
            } else {
                a.0.x <= plane_x
            };
            let b_in = if keep_ge {
                b.0.x >= plane_x
            } else {
                b.0.x <= plane_x
            };
            if a_in {
                out[count] = a;
                count += 1;
            }
            if a_in != b_in {
                let dx = b.0.x - a.0.x;
                let t = if dx.abs() < 1e-6 {
                    0.0
                } else {
                    ((plane_x - a.0.x) / dx).clamp(0.0, 1.0)
                };
                let p = pos2(plane_x, a.0.y + (b.0.y - a.0.y) * t);
                let c = mix_color(a.1, b.1, t);
                out[count] = (p, c);
                count += 1;
            }
        }
        count
    }

    let mut stage1 = [(Pos2::ZERO, Color32::TRANSPARENT); 5];
    let n1 = if min_x < x_min {
        clip_plane(&tri, x_min, true, &mut stage1)
    } else {
        stage1[..3].copy_from_slice(&tri);
        3
    };
    if n1 < 3 {
        return;
    }
    let mut stage2 = [(Pos2::ZERO, Color32::TRANSPARENT); 5];
    let (poly, n2): (&[(Pos2, Color32)], usize) = if max_x > x_max {
        let count = clip_plane(&stage1[..n1], x_max, false, &mut stage2);
        (&stage2[..count], count)
    } else {
        (&stage1[..n1], n1)
    };
    if n2 < 3 {
        return;
    }
    let first = mesh.vertices.len() as u32;
    for &(p, c) in poly {
        mesh.colored_vertex(p, c);
    }
    for i in 1..(n2 as u32 - 1) {
        mesh.add_triangle(first, first + i, first + i + 1);
    }
}

/// Pushes a smooth radial feathered glow disc clipped to `[clip_x.0, clip_x.1]` (caller ensures `!ink.high`).
pub(super) fn push_radial_glow_clipped(
    mesh: &mut Mesh,
    center: Pos2,
    radius: f32,
    inner: Color32,
    outer: Color32,
    segments: usize,
    clip_x: (f32, f32),
) {
    let (x_min, x_max) = clip_x;
    if radius <= 0.5
        || segments < 6
        || x_max <= x_min
        || center.x + radius <= x_min
        || center.x - radius >= x_max
    {
        return;
    }
    let step = std::f32::consts::TAU / segments as f32;
    let (sin_d, cos_d) = step.sin_cos();

    // Unclipped fast path: emit a single shared-center triangle fan (1 + segments vertices).
    if center.x - radius >= x_min && center.x + radius <= x_max {
        let center_idx = mesh.vertices.len() as u32;
        mesh.colored_vertex(center, inner);
        let mut rx = radius;
        let mut ry = 0.0_f32;
        for _ in 0..segments {
            mesh.colored_vertex(pos2(center.x + rx, center.y + ry), outer);
            let nx = rx * cos_d - ry * sin_d;
            let ny = rx * sin_d + ry * cos_d;
            rx = nx;
            ry = ny;
        }
        let seg_u32 = segments as u32;
        for i in 0..seg_u32 {
            let next = if i + 1 == seg_u32 { 0 } else { i + 1 };
            mesh.add_triangle(center_idx, center_idx + 1 + i, center_idx + 1 + next);
        }
        return;
    }

    let mut rx = radius;
    let mut ry = 0.0_f32;
    let mut p0 = pos2(center.x + radius, center.y);
    for i in 0..segments {
        let p1 = if i + 1 == segments {
            pos2(center.x + radius, center.y)
        } else {
            let nx = rx * cos_d - ry * sin_d;
            let ny = rx * sin_d + ry * cos_d;
            rx = nx;
            ry = ny;
            pos2(center.x + rx, center.y + ry)
        };
        push_tri_clipped_x(
            mesh,
            [(center, inner), (p0, outer), (p1, outer)],
            x_min,
            x_max,
        );
        p0 = p1;
    }
}

/// Pushes a smooth vertical studio backdrop inside `rect` (non-HC only).
pub(super) fn paint_studio_backdrop(rect: Rect, ink: &Ink, out: &mut Vec<Shape>) {
    if ink.high {
        return;
    }
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(4);
    mesh.indices.reserve(6);
    push_vgrad(&mut mesh, rect, ink.studio_bg_top(), ink.studio_bg());
    out.push(Shape::mesh(mesh));
    // Subtle top studio specular catchlight rim.
    out.push(Shape::line_segment(
        [
            pos2(rect.left() + 6.0, rect.top() + 1.0),
            pos2(rect.right() - 6.0, rect.top() + 1.0),
        ],
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 22)),
    ));
}

/// Draws an interactive vertical Before/After split comparator line with a tactile circular `< >`
/// loupe handle. Respects High Contrast (opaque strokes only).
pub(super) fn paint_split_handle(
    x: f32,
    rect: Rect,
    interaction: Interaction,
    ink: &Ink,
    out: &mut Vec<Shape>,
) {
    let x = x.clamp(rect.left() + 10.0, rect.right() - 10.0);
    let cy = rect.center().y;
    let r = if interaction.dragging {
        9.5
    } else {
        8.5 + interaction.hover * 0.8
    };
    if ink.high {
        out.push(Shape::line_segment(
            [pos2(x, rect.top() + 2.0), pos2(x, cy - r - 1.0)],
            Stroke::new(2.0, ink.reference),
        ));
        out.push(Shape::line_segment(
            [pos2(x, cy + r + 1.0), pos2(x, rect.bottom() - 2.0)],
            Stroke::new(2.0, ink.reference),
        ));
        out.push(Shape::circle_filled(pos2(x, cy), r, Color32::BLACK));
        out.push(Shape::circle_stroke(
            pos2(x, cy),
            r,
            Stroke::new(1.8, ink.get),
        ));
        // Crisp < > chevrons
        for dir in [-1.0_f32, 1.0] {
            let bx = x + dir * 2.0;
            let tip = x + dir * 4.5;
            out.push(Shape::line(
                vec![pos2(bx, cy - 2.8), pos2(tip, cy), pos2(bx, cy + 2.8)],
                Stroke::new(1.5, ink.reference),
            ));
        }
        return;
    }
    // Dark casing behind the hairline for crisp readability over bright HDR sun or highlights.
    let casing = Color32::from_rgba_unmultiplied(5, 7, 12, 175);
    out.push(Shape::line_segment(
        [pos2(x, rect.top() + 2.0), pos2(x, rect.bottom() - 2.0)],
        Stroke::new(3.2, casing),
    ));
    let line_col = if interaction.dragging || interaction.active {
        Color32::from_rgb(255, 255, 255)
    } else {
        Color32::from_rgba_unmultiplied(245, 247, 250, 215)
    };
    out.push(Shape::line_segment(
        [pos2(x, rect.top() + 2.0), pos2(x, rect.bottom() - 2.0)],
        Stroke::new(1.3, line_col),
    ));
    // Tactile anodized loupe knob.
    let halo_alpha =
        (28.0 + interaction.hover * 52.0 + if interaction.dragging { 40.0 } else { 0.0 }) as u8;
    out.push(Shape::circle_filled(
        pos2(x, cy),
        r + 3.0,
        Color32::from_rgba_unmultiplied(
            ink.ruby_bright().r(),
            ink.ruby_bright().g(),
            ink.ruby_bright().b(),
            halo_alpha,
        ),
    ));
    out.push(Shape::circle_filled(
        pos2(x, cy),
        r,
        Color32::from_rgb(18, 22, 32),
    ));
    let rim = if interaction.dragging || interaction.active {
        ink.ruby_bright()
    } else {
        Color32::from_rgba_unmultiplied(238, 242, 250, 220)
    };
    out.push(Shape::circle_stroke(pos2(x, cy), r, Stroke::new(1.5, rim)));
    // Crisp < > chevrons
    for dir in [-1.0_f32, 1.0] {
        let bx = x + dir * 2.0;
        let tip = x + dir * 4.5;
        out.push(Shape::line(
            vec![pos2(bx, cy - 2.6), pos2(tip, cy), pos2(bx, cy + 2.6)],
            Stroke::new(1.4, Color32::from_rgb(245, 247, 250)),
        ));
    }
}

/// A mark of a picture, as the card's legend shows it beside its meaning.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::ui) enum Mark {
    /// Ruby pill: a frame shown, the picture as enlarged.
    Bar,
    /// Ruby curve: what you see.
    Line,
    /// Ruby viewport frame: the video.
    Box,
    /// Neutral luminous node: a frame arriving.
    Dot,
    /// Neutral calibration tick: a refresh.
    Tick,
    /// Neutral dashed ramp: what the game draws.
    Dashed,
    /// Neutral pixel calibration grid: the stream's pixels.
    Grid,
    /// Neutral display bezel: the screen.
    Outline,
}

impl Mark {
    /// The mark at legend size, in `rect`.
    fn paint(self, rect: Rect, ink: &Ink, out: &mut Vec<Shape>) {
        let c = rect.center();
        match self {
            Mark::Bar => {
                let pill = Rect::from_center_size(c, vec2(rect.width(), 8.0));
                ink.block(pill, 4, out);
                if !ink.high {
                    out.push(Shape::line_segment(
                        [
                            pos2(pill.left() + 3.0, pill.top() + 1.5),
                            pos2(pill.right() - 3.0, pill.top() + 1.5),
                        ],
                        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 110)),
                    ));
                }
            }
            Mark::Line => {
                let pts = [
                    pos2(rect.left(), c.y + 3.0),
                    pos2(c.x - 1.5, c.y - 1.0),
                    pos2(rect.right(), c.y - 3.0),
                ];
                out.push(Shape::line(pts.to_vec(), Stroke::new(2.2, ink.get)));
                out.push(Shape::circle_filled(pts[2], 2.0, ink.get));
            }
            Mark::Box => {
                let frame = Rect::from_center_size(c, vec2(rect.width(), 11.0));
                if !ink.high {
                    out.push(Shape::rect_filled(frame, CornerRadius::same(2), ink.wash));
                }
                out.push(Shape::rect_stroke(
                    frame,
                    CornerRadius::same(2),
                    Stroke::new(1.5, ink.get),
                    StrokeKind::Inside,
                ));
                out.push(Shape::circle_stroke(c, 2.4, Stroke::new(1.1, ink.get)));
            }
            Mark::Dot => {
                if !ink.high {
                    out.push(Shape::circle_filled(
                        c,
                        5.2,
                        ink.reference.gamma_multiply(0.24),
                    ));
                }
                out.push(Shape::circle_filled(c, 3.0, ink.reference));
            }
            Mark::Tick => {
                out.push(Shape::line_segment(
                    [pos2(c.x, rect.top() + 1.0), pos2(c.x, rect.bottom() - 1.0)],
                    Stroke::new(1.5, ink.reference),
                ));
            }
            Mark::Dashed => out.extend(Shape::dashed_line(
                &[pos2(rect.left(), c.y), pos2(rect.right(), c.y)],
                Stroke::new(1.5, ink.reference),
                4.0,
                3.0,
            )),
            Mark::Grid => {
                let cell = Rect::from_center_size(c, Vec2::splat(12.0));
                out.push(Shape::rect_stroke(
                    cell,
                    CornerRadius::same(2),
                    Stroke::new(1.1, ink.reference),
                    StrokeKind::Inside,
                ));
                out.push(Shape::line_segment(
                    [pos2(c.x, cell.top()), pos2(c.x, cell.bottom())],
                    Stroke::new(1.0, ink.reference),
                ));
                out.push(Shape::line_segment(
                    [pos2(cell.left(), c.y), pos2(cell.right(), c.y)],
                    Stroke::new(1.0, ink.reference),
                ));
            }
            Mark::Outline => {
                let frame = Rect::from_center_size(c, vec2(rect.width(), 11.0));
                out.push(Shape::rect_stroke(
                    frame,
                    CornerRadius::same(3),
                    Stroke::new(1.5, ink.reference),
                    StrokeKind::Inside,
                ));
                out.push(Shape::line_segment(
                    [
                        pos2(c.x - 3.5, frame.bottom() + 2.0),
                        pos2(c.x + 3.5, frame.bottom() + 2.0),
                    ],
                    Stroke::new(1.2, ink.reference),
                ));
            }
        }
    }
}

/// A row's preview card. The words are in the player's language already.
#[derive(Clone, Copy)]
pub(in crate::ui) struct Card<'a> {
    /// Names the card's springs: one per row.
    pub id: Id,
    /// The setting's name, for a screen reader.
    pub title: &'a str,
    /// The chosen value's name.
    pub caption: &'a str,
    /// What the picture's marks mean, what the player gets first.
    pub legend: &'a [(Mark, &'a str)],
    pub picture: Picture,
}

/// Neutral surface for contextual inline preview cards (zero stream-time glass/blur).
fn fill() -> Color32 {
    if high_contrast() {
        *SURFACE_LOWEST
    } else if look() == Look::Oled {
        Color32::from_rgb(8, 10, 15)
    } else {
        *SURFACE_LOW
    }
}

/// Flagship studio visualizer card height: generous enough for crisp layered calibration artwork
/// and interactive split loupes while keeping narrow layouts compact and clean.
pub(in crate::ui) const CARD_H: f32 = 152.0;

/// The interactive preview card: studio visualizer viewport on the left, value caption and legend
/// beside it. Does not steal keyboard focus from the setting row above; supports live pointer
/// hover, drag-scrubbing, and click play/pause or guide toggles.
pub(in crate::ui) fn card(ui: &mut Ui, card: &Card<'_>) -> Response {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), CARD_H), Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Image,
            true,
            format!("{}: {}", card.title, card.caption),
        )
    });
    // The springs step whether or not the card is on screen: one scrolled into view is at its value.
    let mut pose = card.picture.pose();
    for (at, value) in pose.iter_mut().enumerate().take(card.picture.numbers()) {
        *value = spring::animate(ui.ctx(), card.id.with(at), *value, spring::FOCUS);
    }
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let inner = rect.shrink(PAD);
    let width = (inner.width() - space::L - WORDS_MIN).clamp(112.0, PICTURE_W);
    let picture = Rect::from_min_size(inner.min, vec2(width, inner.height()));

    // Interactive pointer handling directly on the studio viewport (never steals keyboard focus).
    let stage_id = card.id.with("studio-stage");
    let stage = ui.interact(picture, stage_id, Sense::click_and_drag());
    let stage_cursor = match card.picture {
        Picture::Tone { .. } | Picture::Edge { .. } => egui::CursorIcon::ResizeHorizontal,
        Picture::Pacing(_, _) | Picture::PacingVrr => {
            if stage.dragged() {
                egui::CursorIcon::Grabbing
            } else {
                egui::CursorIcon::Grab
            }
        }
        Picture::Screen { .. } => egui::CursorIcon::PointingHand,
    };
    let stage = stage.on_hover_cursor(stage_cursor);

    let motion_on = spring::motion(ui.ctx());
    let now = ui.ctx().input(|i| i.time);
    let pointer_x = stage
        .interact_pointer_pos()
        .or_else(|| stage.hover_pos())
        .map(|p| ((p.x - picture.left()) / picture.width().max(1.0)).clamp(0.08, 0.92));

    let state_id = card.id.with("stage-state");
    let mut state = ui
        .ctx()
        .data(|d| d.get_temp::<StageState>(state_id))
        .unwrap_or_default();
    let hovered = stage.hovered();
    let dragging = stage.dragged();

    if stage.clicked() {
        match card.picture {
            Picture::Pacing(_, _) | Picture::PacingVrr => state.paused = !state.paused,
            Picture::Screen { .. } => state.guide = !state.guide,
            Picture::Tone { .. } | Picture::Edge { .. } => {
                // Click toggles between pinning at the clicked spot and returning to live hover-glide.
                if state.pinned_split.is_some() {
                    state.pinned_split = None;
                } else {
                    state.pinned_split = pointer_x;
                }
            }
        }
    }

    if dragging && let Some(nx) = pointer_x {
        state.pinned_split = Some(nx);
    }

    // Target split/scrub position: dragged position immediately, pinned split takes priority over
    // hover whenever not dragging, else hover-glide on Tone/Edge or rest.
    let target_split = target_split_for(
        card.picture,
        dragging,
        hovered,
        pointer_x,
        state.pinned_split,
    );
    let split = if dragging || !motion_on {
        target_split
    } else {
        spring::animate(
            ui.ctx(),
            card.id.with("split-spring"),
            target_split,
            spring::FOCUS,
        )
    };

    let hover = spring::animate(
        ui.ctx(),
        card.id.with("hover-spring"),
        if hovered || dragging { 1.0 } else { 0.0 },
        spring::FOCUS,
    );

    // Fluid 60 fps phase clock ONLY for animated picture types while hovered/active
    // (never spin static Tone/Edge comparators on hover).
    let live_clock =
        preview_uses_live_clock(card.picture, motion_on, state.paused, hovered, dragging);
    if live_clock {
        let dt = if state.last_time > 0.0 {
            ((now - state.last_time) as f32).clamp(0.0, 0.05)
        } else {
            1.0 / 60.0
        };
        state.phase = (state.phase + dt) % 600.0;
        state.last_time = now;
        ui.ctx().request_repaint();
    } else {
        state.last_time = 0.0;
        if !motion_on {
            state.phase = 0.0;
        }
    }
    ui.ctx().data_mut(|d| d.insert_temp(state_id, state));

    let interaction = Interaction {
        phase: if motion_on { state.phase } else { 0.0 },
        split,
        active: hovered || dragging,
        dragging,
        hover,
        paused: state.paused,
        guide: state.guide,
    };

    let ink = Ink::now();
    let round = CornerRadius::same(radius::CONTROL);
    let border = if high_contrast() {
        Stroke::new(1.5, crate::theme::obsidian_ruby::HC_RIM)
    } else if hovered || dragging {
        Stroke::new(1.0, tint(shade::TINT_SEPARATOR.get(), *MOON, 0.45))
    } else {
        Stroke::new(1.0, shade::TINT_SEPARATOR.get())
    };
    ui.painter()
        .rect(rect, round, fill(), border, StrokeKind::Inside);

    // Calibrated recessed studio viewport container.
    let stage_round = CornerRadius::same(radius::SMALL);
    let stage_border = if high_contrast() {
        Stroke::new(1.5, crate::theme::obsidian_ruby::HC_RIM)
    } else if hovered || dragging {
        Stroke::new(
            1.2,
            tint(Color32::from_rgb(66, 76, 98), ink.ruby_bright(), 0.42),
        )
    } else if ink.is_day() {
        Stroke::new(1.2, Color32::from_rgb(168, 176, 192))
    } else {
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 24))
    };
    ui.painter().rect(
        picture,
        stage_round,
        ink.studio_bg(),
        stage_border,
        StrokeKind::Inside,
    );

    let mut drawn = Vec::new();
    let paint_rect = if high_contrast() {
        picture.shrink(2.0)
    } else {
        picture
    };
    card.picture
        .paint_interactive(&pose, paint_rect, &ink, interaction, &mut drawn);
    ui.painter()
        .with_clip_rect(picture.shrink(0.5).intersect(ui.clip_rect()))
        .extend(drawn);

    // Subtle crisp inset glass rim on top of the painted artwork for studio polish.
    if !high_contrast() {
        ui.painter()
            .rect_stroke(picture, stage_round, stage_border, StrokeKind::Inside);
    }

    words(
        ui,
        card,
        Rect::from_min_max(pos2(picture.right() + space::L, inner.top()), inner.max),
        &ink,
    );
    response
}

/// The value's name and the legend, centred beside the studio viewport.
fn words(ui: &Ui, card: &Card<'_>, rect: Rect, ink: &Ink) {
    const SWATCH: Vec2 = vec2(20.0, 14.0);
    const LINE_GAP: f32 = 6.0;
    let painter = ui.painter();
    let name = painter.layout(
        card.caption.to_owned(),
        semibold(text::LABEL),
        *ON_SURFACE,
        rect.width(),
    );
    let room = (rect.width() - SWATCH.x - space::S).max(40.0);
    let lines: Vec<_> = card
        .legend
        .iter()
        .map(|(mark, meaning)| {
            (
                *mark,
                painter.layout(
                    (*meaning).to_owned(),
                    regular(text::CAPTION),
                    *ON_SURFACE_VARIANT,
                    room,
                ),
            )
        })
        .collect();
    let divider_h = 8.0;
    let tall = name.size().y
        + divider_h
        + lines
            .iter()
            .map(|(_, g)| g.size().y.max(SWATCH.y) + LINE_GAP)
            .sum::<f32>()
        - LINE_GAP;
    let mut y = (rect.center().y - tall / 2.0).max(rect.top());
    painter.galley(pos2(rect.left(), y), name.clone(), *ON_SURFACE);
    y += name.size().y + 3.0;
    // Crisp short hairline accent divider beneath the value title.
    let rule_w = (rect.width() * 0.45).clamp(32.0, 96.0);
    let rule_col = if ink.high {
        ink.quiet
    } else {
        shade::TINT_SEPARATOR.get()
    };
    painter.line_segment(
        [pos2(rect.left(), y), pos2(rect.left() + rule_w, y)],
        Stroke::new(1.0, rule_col),
    );
    y += divider_h - 3.0;
    let mut marks = Vec::new();
    for (mark, meaning) in lines {
        let first = meaning
            .rows
            .first()
            .map_or(meaning.size().y, |row| row.height());
        let line = first.max(SWATCH.y);
        mark.paint(
            Rect::from_center_size(pos2(rect.left() + SWATCH.x / 2.0, y + line / 2.0), SWATCH),
            ink,
            &mut marks,
        );
        painter.galley(
            pos2(rect.left() + SWATCH.x + space::S, y + (line - first) / 2.0),
            meaning.clone(),
            *ON_SURFACE_VARIANT,
        );
        y += meaning.size().y.max(SWATCH.y) + LINE_GAP;
    }
    painter.extend(marks);
}
