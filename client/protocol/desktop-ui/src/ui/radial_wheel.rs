//! Nightjar 8.0 "Hold Start" 8-sector Radial Quick Wheel HUD overlay for Desktop.
//!
//! Renders a zero-blur Smoked Obsidian annular quick wheel (`SURFACE_HUD_FILL` / `SURFACE_HUD_RIM`)
//! driven by [`nightjar_policy::radial_wheel::RadialWheelState`], with High-Contrast (`>= 7:1`
//! WCAG AAA) support, dynamic controller/keyboard/remote glyphs via
//! [`nightjar_policy::input_glyphs`], and a 2-second cancelable Disconnect countdown ring.
//!
//! Inspired by Moonlight V+'s Start-hold wheel overlay (qiin2333/moonlight-vplus, GPL-3.0).

use std::f32::consts::{FRAC_PI_2, TAU};
use std::sync::LazyLock;

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{
    Color32, Context, Id, Order, Pos2, Rect, Sense, Shape, Stroke, UiBuilder, Vec2, pos2, vec2,
};
use nightjar_policy::input_glyphs::{self, Glyph, Hint, Source, Style};
use nightjar_policy::radial_wheel::{
    DISCONNECT_COUNTDOWN_MS, Phase, RadialWheelState, SECTOR_COUNT, Sector, sector_from_vector,
};

use super::control_center_cards::line;
use super::safe_area;
use crate::glyphs::{self, Icon};
use crate::input_source::InputSource;
use crate::strings::{en, tr, trf};
use crate::theme::{bold, high_contrast, obsidian_ruby as ob, regular, semibold};

/// Angular sweep of each of the 8 sectors (45 degrees).
const SECTOR_SWEEP_DEG: f32 = 360.0 / (SECTOR_COUNT as f32);
/// Angular gap between adjacent wedges in degrees.
const SECTOR_GAP_DEG: f32 = 2.6;
/// Tessellation subdivisions along each wedge's inner and outer arcs.
const WEDGE_ARC_STEPS: usize = 16;
/// Tessellation subdivisions along the selected sector's outer accent arc.
const ACCENT_ARC_STEPS: usize = 18;

/// Precomputed unit-circle directions for one radial sector (eliminates ~430 `sincosf` calls/frame).
struct SectorUnitGeom {
    arc: [Vec2; WEDGE_ARC_STEPS + 1],
    accent: [Vec2; ACCENT_ARC_STEPS + 1],
    mid: Vec2,
}

static WHEEL_UNIT_GEOM: LazyLock<[SectorUnitGeom; SECTOR_COUNT]> = LazyLock::new(|| {
    std::array::from_fn(|idx| {
        let sector = Sector::ALL[idx];
        let center_deg = -90.0 + sector.angle_deg();
        let start_deg = center_deg - SECTOR_SWEEP_DEG * 0.5 + SECTOR_GAP_DEG * 0.5;
        let end_deg = center_deg + SECTOR_SWEEP_DEG * 0.5 - SECTOR_GAP_DEG * 0.5;
        let start_rad = start_deg.to_radians();
        let end_rad = end_deg.to_radians();
        let arc = std::array::from_fn(|i| {
            let t = i as f32 / WEDGE_ARC_STEPS as f32;
            let (s, c) = (start_rad + (end_rad - start_rad) * t).sin_cos();
            vec2(c, s)
        });
        let accent_start = (start_deg + 2.0).to_radians();
        let accent_sweep = (end_deg - start_deg - 4.0).to_radians();
        let accent = std::array::from_fn(|i| {
            let t = i as f32 / ACCENT_ARC_STEPS as f32;
            let (s, c) = (accent_start + accent_sweep * t).sin_cos();
            vec2(c, s)
        });
        let (ms, mc) = center_deg.to_radians().sin_cos();
        SectorUnitGeom {
            arc,
            accent,
            mid: vec2(mc, ms),
        }
    })
});

/// Live feature states reflected as subtle indicators / labels on the 8 radial wheel sectors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WheelToggles {
    pub controller_mouse_active: bool,
    pub virtual_keyboard_visible: bool,
    pub stats_overlay_visible: bool,
    pub dvr_available: bool,
    pub mic_available: bool,
    pub mic_muted: bool,
}

/// Snapshot handed to [`draw`] for one frame of the radial quick wheel overlay.
#[derive(Clone, Copy, Debug)]
pub struct View {
    pub state: RadialWheelState,
    pub now_ms: u64,
    pub toggles: WheelToggles,
    pub input: InputSource,
    /// Style of the controller holding Start (if known), used for Start/Back glyph names.
    pub pad_style: Option<Style>,
    pub swap_face_buttons: bool,
}

/// Pointer/touch interaction emitted by [`draw`] on the current frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Hover(Option<Sector>),
    Select(Sector),
    Cancel,
}

/// Zero-blur palette for the radial wheel (Night Smoked Obsidian vs High Contrast AAA).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Palette {
    scrim: Color32,
    wedge_fill: Color32,
    wedge_unavailable_fill: Color32,
    wedge_selected_fill: Color32,
    wedge_selected_unavailable_fill: Color32,
    wedge_danger_fill: Color32,
    wedge_rim: Color32,
    wedge_unavailable_rim: Color32,
    wedge_rim_width: f32,
    accent_arc: Color32,
    accent_arc_width: f32,
    label_ink: Color32,
    icon_ink: Color32,
    unavailable_ink: Color32,
    selected_ink: Color32,
    danger_ink: Color32,
    active_dot: Color32,
    hub_fill: Color32,
    hub_rim_neutral: Color32,
    hub_rim_selected: Color32,
    hub_rim_width: f32,
    hub_title_ink: Color32,
    hub_sub_ink: Color32,
    countdown_track: Color32,
    countdown_arc: Color32,
    countdown_width: f32,
}

const fn pm_channel(c: u8, a: u8) -> u8 {
    ((c as u16 * a as u16 + 127) / 255) as u8
}

const fn pm_rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    Color32::from_rgba_premultiplied(pm_channel(r, a), pm_channel(g, a), pm_channel(b, a), a)
}

fn palette(hc: bool) -> Palette {
    if hc {
        Palette {
            scrim: pm_rgba(0x00, 0x00, 0x00, 0xCC),
            wedge_fill: Color32::BLACK,
            wedge_unavailable_fill: Color32::from_rgb(0x14, 0x14, 0x18),
            // HC_RUBY_FILL (#9E0D32) with #FFFFFF ink = 8.21:1 (>= 7:1 AAA).
            wedge_selected_fill: ob::HC_RUBY_FILL,
            wedge_selected_unavailable_fill: Color32::from_rgb(0x28, 0x28, 0x30),
            // Deep crimson (#8C1D18) with #FFFFFF ink = 9.11:1 (>= 7:1 AAA).
            wedge_danger_fill: Color32::from_rgb(0x8C, 0x1D, 0x18),
            wedge_rim: Color32::WHITE,
            wedge_unavailable_rim: Color32::from_rgb(0xA6, 0xA6, 0xB2),
            wedge_rim_width: 2.0,
            accent_arc: Color32::WHITE,
            accent_arc_width: 3.5,
            label_ink: Color32::WHITE,
            icon_ink: Color32::WHITE,
            unavailable_ink: Color32::from_rgb(0xB8, 0xB8, 0xC4),
            selected_ink: Color32::WHITE,
            danger_ink: Color32::WHITE,
            active_dot: ob::HC_RUBY_TEXT,
            hub_fill: Color32::BLACK,
            hub_rim_neutral: Color32::WHITE,
            hub_rim_selected: ob::HC_RIM,
            hub_rim_width: 2.5,
            hub_title_ink: Color32::WHITE,
            hub_sub_ink: ob::HC_RUBY_TEXT,
            countdown_track: pm_rgba(0xFF, 0xFF, 0xFF, 0x66),
            countdown_arc: ob::HC_RUBY_TEXT,
            countdown_width: 4.5,
        }
    } else {
        Palette {
            scrim: ob::DRAWER_SCRIM,
            wedge_fill: ob::SURFACE_HUD_FILL,
            wedge_unavailable_fill: pm_rgba(0x0E, 0x10, 0x16, 0xB8),
            // Opaque Rubylight Ruby (#CE1E49) at 92% alpha with crisp white ink.
            wedge_selected_fill: pm_rgba(0xCE, 0x1E, 0x49, 0xEB),
            wedge_selected_unavailable_fill: pm_rgba(0x26, 0x29, 0x36, 0xE6),
            // Rich danger crimson (#B51936) at 92% alpha with crisp white ink.
            wedge_danger_fill: pm_rgba(0xB5, 0x19, 0x36, 0xEB),
            wedge_rim: ob::SURFACE_HUD_RIM,
            wedge_unavailable_rim: pm_rgba(0xFF, 0xFF, 0xFF, 0x24),
            wedge_rim_width: 1.25,
            accent_arc: ob::RUBY_TEXT,
            accent_arc_width: 3.0,
            label_ink: ob::SURFACE_HUD_LABEL,
            icon_ink: ob::DRAWER_LABEL_SECONDARY,
            unavailable_ink: Color32::from_rgb(0x7C, 0x82, 0x94),
            selected_ink: ob::RUBY_ON_FILL,
            danger_ink: ob::RUBY_ON_FILL,
            active_dot: ob::RUBY_TEXT,
            hub_fill: pm_rgba(0x0E, 0x10, 0x16, 0xF0),
            hub_rim_neutral: ob::RUBY_TEXT,
            hub_rim_selected: ob::SURFACE_HUD_RIM,
            hub_rim_width: 1.8,
            hub_title_ink: ob::SURFACE_HUD_LABEL,
            hub_sub_ink: ob::RUBY_TEXT,
            countdown_track: pm_rgba(0xFF, 0x75, 0x96, 0x44),
            countdown_arc: Color32::from_rgb(0xFF, 0x4F, 0x73),
            countdown_width: 4.5,
        }
    }
}

/// Geometry of the 8-sector annular wheel centered in `usable`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub center: Pos2,
    pub outer_r: f32,
    pub inner_r: f32,
    pub hub_r: f32,
}

impl Geometry {
    pub fn fit(usable: Rect) -> Self {
        let min_dim = usable.width().min(usable.height()).max(160.0);
        let outer_r = (min_dim * 0.34).clamp(132.0, 212.0);
        let inner_r = outer_r * 0.44;
        let hub_r = inner_r * 0.86;
        Self {
            center: usable.center(),
            outer_r,
            inner_r,
            hub_r,
        }
    }

    /// Hit-tests `pos` against the wheel: `Some(Some(sector))` inside a wedge, `Some(None)` on
    /// the center cancel hub, or `None` outside the wheel ring.
    pub fn hit_test(self, pos: Pos2) -> Option<Option<Sector>> {
        let delta = pos - self.center;
        let dist = delta.length();
        if dist <= self.hub_r {
            return Some(None);
        }
        if dist >= self.inner_r * 0.96 && dist <= self.outer_r * 1.12 {
            return Some(Some(sector_from_vector(delta.x, delta.y)));
        }
        None
    }
}

/// Localized short label for one radial quick-wheel sector.
pub fn sector_label(sector: Sector, toggles: WheelToggles) -> &'static str {
    match sector {
        Sector::ControlCenter => tr(en("Control Center")),
        Sector::ControllerMouse => tr(en("Mouse")),
        Sector::VirtualKeyboard => tr(en("Keyboard")),
        Sector::StatsOverlay => tr(en("Stats")),
        Sector::Screenshot => tr(en("Screenshot")),
        Sector::SaveClip => tr(en("Save clip")),
        Sector::MicMute => {
            if toggles.mic_muted {
                tr(en("Unmute mic"))
            } else {
                tr(en("Mute mic"))
            }
        }
        Sector::Disconnect => tr(en("Disconnect")),
    }
}

/// Icon for one radial quick-wheel sector.
pub const fn sector_icon(sector: Sector) -> Icon {
    match sector {
        Sector::ControlCenter => Icon::Sliders,
        Sector::ControllerMouse => Icon::Mouse,
        Sector::VirtualKeyboard => Icon::Keyboard,
        Sector::StatsOverlay => Icon::Overlay,
        Sector::Screenshot => Icon::Image,
        Sector::SaveClip => Icon::Download,
        Sector::MicMute => Icon::Microphone,
        Sector::Disconnect => Icon::Leave,
    }
}

/// Whether `sector` represents an active toggle state right now.
pub const fn sector_active(sector: Sector, toggles: WheelToggles) -> bool {
    match sector {
        Sector::ControllerMouse => toggles.controller_mouse_active,
        Sector::VirtualKeyboard => toggles.virtual_keyboard_visible,
        Sector::StatsOverlay => toggles.stats_overlay_visible,
        Sector::MicMute => toggles.mic_available && toggles.mic_muted,
        _ => false,
    }
}

/// Whether `sector` is currently available on this stream (e.g. `SaveClip` requires Stream DVR).
pub const fn sector_available(sector: Sector, toggles: WheelToggles) -> bool {
    match sector {
        Sector::SaveClip => toggles.dvr_available,
        _ => true,
    }
}

/// Dynamic button name for the Start button from the active controller style.
pub fn start_button_label(input: InputSource, pad_style: Option<Style>) -> &'static str {
    match input {
        InputSource::Pad(style) => style.0.start(),
        _ => pad_style.unwrap_or(Style::Xbox).start(),
    }
}

/// Dynamic cancel/back glyph for the active input device; returns `None` for mouse/touch so no
/// controller or keyboard hint is shown when using a pointer or finger.
pub fn cancel_glyph_label(
    input: InputSource,
    pad_style: Option<Style>,
    swap_face_buttons: bool,
) -> Option<String> {
    let source = match input {
        InputSource::None => match pad_style {
            Some(style) => Source::Pad(style),
            None => Source::Mouse,
        },
        other => other.shared(),
    };
    let glyph = input_glyphs::glyph(source, Hint::Back, swap_face_buttons)?;
    Some(match glyph {
        Glyph::Button(text) | Glyph::Key(text) => text.to_owned(),
        Glyph::Enter => tr("Enter").to_owned(),
        Glyph::Escape => crate::shortcuts::Key::Escape.cap().into_owned(),
        Glyph::RemoteOk => tr("OK").to_owned(),
        Glyph::RemoteHoldOk => format!("{} {}", tr("Hold"), tr("OK")),
        Glyph::RemoteBack => tr("Back").to_owned(),
    })
}

/// Appends one smooth annular sector wedge into a shared [`Mesh`] using precomputed unit vectors.
fn push_annular_wedge(
    mesh: &mut Mesh,
    center: Pos2,
    inner_r: f32,
    outer_r: f32,
    dirs: &[Vec2; WEDGE_ARC_STEPS + 1],
    fill: Color32,
) {
    let base = mesh.vertices.len() as u32;
    for &dir in dirs {
        mesh.vertices.push(Vertex {
            pos: center + dir * outer_r,
            uv: WHITE_UV,
            color: fill,
        });
        mesh.vertices.push(Vertex {
            pos: center + dir * inner_r,
            uv: WHITE_UV,
            color: fill,
        });
    }
    for i in 0..WEDGE_ARC_STEPS as u32 {
        let o0 = base + i * 2;
        let i0 = o0 + 1;
        let o1 = o0 + 2;
        let i1 = o0 + 3;
        mesh.indices.extend_from_slice(&[o0, i0, o1, o1, i0, i1]);
    }
}

/// Builds a closed polyline outline for one annular sector wedge from precomputed unit vectors.
fn annular_wedge_outline(
    center: Pos2,
    inner_r: f32,
    outer_r: f32,
    dirs: &[Vec2; WEDGE_ARC_STEPS + 1],
    stroke: Stroke,
) -> Shape {
    let mut pts = Vec::with_capacity((WEDGE_ARC_STEPS + 1) * 2 + 1);
    for &dir in dirs {
        pts.push(center + dir * outer_r);
    }
    for &dir in dirs.iter().rev() {
        pts.push(center + dir * inner_r);
    }
    if let Some(&first) = pts.first() {
        pts.push(first);
    }
    Shape::line(pts, stroke)
}

/// Builds an open circular arc polyline from `start_rad` across `sweep_rad` using rotation
/// recurrence (2 `sin_cos` calls total instead of `steps + 1`).
fn arc_polyline(
    center: Pos2,
    radius: f32,
    start_rad: f32,
    sweep_rad: f32,
    steps: usize,
    stroke: Stroke,
) -> Shape {
    let steps = steps.max(4);
    let mut pts = Vec::with_capacity(steps + 1);
    let (s0, c0) = start_rad.sin_cos();
    let (sd, cd) = (sweep_rad / steps as f32).sin_cos();
    let mut rx = c0 * radius;
    let mut ry = s0 * radius;
    pts.push(pos2(center.x + rx, center.y + ry));
    for _ in 0..steps {
        let nx = rx * cd - ry * sd;
        let ny = rx * sd + ry * cd;
        rx = nx;
        ry = ny;
        pts.push(pos2(center.x + rx, center.y + ry));
    }
    Shape::line(pts, stroke)
}

/// Draws the Hold-Start 8-sector Radial Quick Wheel (or its 2-second Disconnect countdown ring)
/// over the live stream with zero blur and returns any pointer/touch interaction.
pub fn draw(ctx: &Context, view: &View) -> Action {
    if !view.state.is_overlay_visible() {
        return Action::None;
    }
    let screen = ctx.content_rect();
    let usable = safe_area::safe_area(ctx).inset_rect(screen);
    let geom = Geometry::fit(usable);
    let pal = palette(high_contrast());
    let countdown = view.state.phase() == Phase::DisconnectCountdown;
    let selected = view.state.selected_sector();
    let mut action = Action::None;

    egui::Area::new(Id::unique("radial-quick-wheel"))
        .order(Order::Foreground)
        .fixed_pos(screen.min)
        .constrain(false)
        .fade_in(false)
        .show(ctx, |ui| {
            ui.set_clip_rect(screen);
            let resp = ui.interact(screen, Id::unique("radial-quick-wheel-hit"), Sense::click());
            let hover_mem_id = Id::unique("radial-quick-wheel-last-hover-pos");
            let last_hover_pos = ui.ctx().data(|d| d.get_temp::<Pos2>(hover_mem_id));
            let pointer_moved = ui.ctx().input(|i| {
                i.pointer.delta() != egui::Vec2::ZERO
                    || i.events
                        .iter()
                        .any(|ev| matches!(ev, egui::Event::PointerMoved(_)))
            });
            if !countdown && let Some(pointer_pos) = resp.hover_pos() {
                if pointer_moved && last_hover_pos != Some(pointer_pos) {
                    if let Some(hit) = geom.hit_test(pointer_pos)
                        && hit != selected
                    {
                        action = Action::Hover(hit);
                    }
                    ui.ctx()
                        .data_mut(|d| d.insert_temp(hover_mem_id, pointer_pos));
                } else if last_hover_pos.is_none() {
                    // Record the stationary cursor position on open so it never steals stick/D-pad selection.
                    ui.ctx()
                        .data_mut(|d| d.insert_temp(hover_mem_id, pointer_pos));
                }
            }
            if resp.clicked() {
                if countdown {
                    action = Action::Cancel;
                } else if let Some(pos) = resp.interact_pointer_pos() {
                    action = match geom.hit_test(pos) {
                        Some(Some(sector)) => Action::Select(sector),
                        Some(None) | None => Action::Cancel,
                    };
                } else {
                    action = Action::Cancel;
                }
            }

            let painter = ui.painter();
            painter.rect_filled(screen, 0, pal.scrim);

            // Paint all 8 annular sectors clockwise from North (-90 deg) with a single batched fill mesh.
            let unit_geom = &*WHEEL_UNIT_GEOM;
            let icon_size = (geom.outer_r * 0.115).clamp(16.0, 22.0);
            let label_font_size = (geom.outer_r * 0.068).clamp(11.0, 14.0);
            let label_max_w = (geom.outer_r - geom.inner_r) * 1.05;
            let content_r = (geom.inner_r + geom.outer_r) * 0.53;

            let mut wedges_mesh = Mesh::default();
            wedges_mesh
                .vertices
                .reserve(SECTOR_COUNT * (WEDGE_ARC_STEPS + 1) * 2);
            wedges_mesh
                .indices
                .reserve(SECTOR_COUNT * WEDGE_ARC_STEPS * 6);
            for (idx, sector) in Sector::ALL.into_iter().enumerate() {
                let is_selected = selected == Some(sector);
                let is_danger = sector == Sector::Disconnect;
                let is_available = sector_available(sector, view.toggles);
                let fill = if !is_available {
                    if is_selected {
                        pal.wedge_selected_unavailable_fill
                    } else {
                        pal.wedge_unavailable_fill
                    }
                } else if is_selected {
                    if is_danger {
                        pal.wedge_danger_fill
                    } else {
                        pal.wedge_selected_fill
                    }
                } else {
                    pal.wedge_fill
                };
                push_annular_wedge(
                    &mut wedges_mesh,
                    geom.center,
                    geom.inner_r,
                    geom.outer_r,
                    &unit_geom[idx].arc,
                    fill,
                );
            }
            painter.add(Shape::mesh(wedges_mesh));

            for (idx, sector) in Sector::ALL.into_iter().enumerate() {
                let ug = &unit_geom[idx];
                let is_selected = selected == Some(sector);
                let is_danger = sector == Sector::Disconnect;
                let is_available = sector_available(sector, view.toggles);
                let rim_color = if is_available {
                    pal.wedge_rim
                } else {
                    pal.wedge_unavailable_rim
                };

                painter.add(annular_wedge_outline(
                    geom.center,
                    geom.inner_r,
                    geom.outer_r,
                    &ug.arc,
                    Stroke::new(pal.wedge_rim_width, rim_color),
                ));

                if is_selected && is_available {
                    let accent_r = geom.outer_r - pal.accent_arc_width * 0.5;
                    let mut pts = Vec::with_capacity(ACCENT_ARC_STEPS + 1);
                    for &dir in &ug.accent {
                        pts.push(geom.center + dir * accent_r);
                    }
                    painter.add(Shape::line(
                        pts,
                        Stroke::new(pal.accent_arc_width, pal.accent_arc),
                    ));
                }

                // Position icon + crisp 1-line label centered inside the wedge.
                let anchor = geom.center + ug.mid * content_r;
                let ink = if !is_available {
                    pal.unavailable_ink
                } else if is_selected {
                    if is_danger {
                        pal.danger_ink
                    } else {
                        pal.selected_ink
                    }
                } else {
                    pal.label_ink
                };
                let icon_ink = if !is_available {
                    pal.unavailable_ink
                } else if is_selected {
                    ink
                } else {
                    pal.icon_ink
                };
                let label_text = sector_label(sector, view.toggles);
                let label_font = if is_selected {
                    semibold(label_font_size)
                } else {
                    regular(label_font_size)
                };
                let galley = line(ui, label_text, label_font, ink, label_max_w);
                let gap = 4.0;
                let total_h = icon_size + gap + galley.size().y;
                let top_y = anchor.y - total_h * 0.5;
                let icon_rect = Rect::from_center_size(
                    pos2(anchor.x, top_y + icon_size * 0.5),
                    vec2(icon_size, icon_size),
                );
                glyphs::icon(painter, icon_rect, sector_icon(sector), icon_ink);
                painter.galley(
                    pos2(anchor.x - galley.size().x * 0.5, top_y + icon_size + gap),
                    galley,
                    ink,
                );

                // Subtle active dot when a toggle sector (Mouse, Keyboard, Stats, Mic muted) is active.
                if sector_active(sector, view.toggles) {
                    let dot_color = if is_selected { ink } else { pal.active_dot };
                    painter.circle_filled(
                        pos2(icon_rect.right() + 4.0, icon_rect.top() + 3.0),
                        3.0,
                        dot_color,
                    );
                }
            }

            // Center hub (cancel target or 2-second Disconnect countdown ring).
            painter.circle_filled(geom.center, geom.hub_r, pal.hub_fill);
            let hub_text_w = (geom.hub_r * 1.62).max(60.0);
            let title_size = (geom.hub_r * 0.23).clamp(13.0, 17.0);
            let sub_size = (geom.hub_r * 0.165).clamp(10.5, 13.0);

            if countdown {
                let remaining_ms = view.state.disconnect_remaining_ms(view.now_ms);
                let progress = view.state.disconnect_progress(view.now_ms);
                let ring_r = geom.hub_r - pal.countdown_width * 0.5;
                painter.circle_stroke(
                    geom.center,
                    ring_r,
                    Stroke::new(pal.countdown_width, pal.countdown_track),
                );
                let remaining_sweep = TAU * (1.0 - progress).clamp(0.0, 1.0);
                if remaining_sweep > 0.02 {
                    painter.add(arc_polyline(
                        geom.center,
                        ring_r,
                        -FRAC_PI_2,
                        remaining_sweep,
                        48,
                        Stroke::new(pal.countdown_width, pal.countdown_arc),
                    ));
                }

                let secs = format!("{:.1}s", remaining_ms as f32 / 1000.0);
                let secs_g = line(
                    ui,
                    &secs,
                    bold((title_size * 1.35).clamp(18.0, 24.0)),
                    pal.hub_title_ink,
                    hub_text_w,
                );
                let heading_g = line(
                    ui,
                    tr(en("Disconnecting")),
                    semibold(sub_size),
                    pal.hub_title_ink,
                    hub_text_w,
                );
                let cancel_text =
                    match cancel_glyph_label(view.input, view.pad_style, view.swap_face_buttons) {
                        Some(glyph) => trf(en("Press {} to cancel"), &[&glyph]),
                        None => tr(en("Click to cancel")).to_owned(),
                    };
                let cancel_g = line(
                    ui,
                    &cancel_text,
                    regular(sub_size),
                    pal.hub_sub_ink,
                    hub_text_w,
                );

                let secs_sz = secs_g.size();
                let heading_sz = heading_g.size();
                let cancel_sz = cancel_g.size();
                let total_h = secs_sz.y + 2.0 + heading_sz.y + 4.0 + cancel_sz.y;
                let mut y = geom.center.y - total_h * 0.5;
                painter.galley(
                    pos2(geom.center.x - secs_sz.x * 0.5, y),
                    secs_g,
                    pal.hub_title_ink,
                );
                y += secs_sz.y + 2.0;
                painter.galley(
                    pos2(geom.center.x - heading_sz.x * 0.5, y),
                    heading_g,
                    pal.hub_title_ink,
                );
                y += heading_sz.y + 4.0;
                painter.galley(
                    pos2(geom.center.x - cancel_sz.x * 0.5, y),
                    cancel_g,
                    pal.hub_sub_ink,
                );
            } else {
                let rim_color = if selected.is_none() {
                    pal.hub_rim_neutral
                } else {
                    pal.hub_rim_selected
                };
                painter.circle_stroke(
                    geom.center,
                    geom.hub_r,
                    Stroke::new(pal.hub_rim_width, rim_color),
                );
                let title_text = match selected {
                    Some(sector) => sector_label(sector, view.toggles),
                    None => tr("Cancel"),
                };
                let sub_text = match selected {
                    Some(sector) if !sector_available(sector, view.toggles) => {
                        tr("Unavailable").to_owned()
                    }
                    Some(_) => {
                        let start = start_button_label(view.input, view.pad_style);
                        trf(en("Release {}"), &[&start])
                    }
                    None => tr(en("Stick or D-pad")).to_owned(),
                };
                let title_g = line(
                    ui,
                    title_text,
                    bold(title_size),
                    pal.hub_title_ink,
                    hub_text_w,
                );
                let sub_g = line(
                    ui,
                    &sub_text,
                    regular(sub_size),
                    pal.hub_sub_ink,
                    hub_text_w,
                );
                let title_sz = title_g.size();
                let sub_sz = sub_g.size();
                let total_h = title_sz.y + 4.0 + sub_sz.y;
                let top_y = geom.center.y - total_h * 0.5;
                painter.galley(
                    pos2(geom.center.x - title_sz.x * 0.5, top_y),
                    title_g,
                    pal.hub_title_ink,
                );
                painter.galley(
                    pos2(geom.center.x - sub_sz.x * 0.5, top_y + title_sz.y + 4.0),
                    sub_g,
                    pal.hub_sub_ink,
                );
            }

            // Accessible widget description for screen readers (formatted lazily only when queried).
            let toggles = view.toggles;
            let state_copy = view.state;
            let now_ms = view.now_ms;
            resp.widget_info(move || {
                let a11y_label = if countdown {
                    let secs = format!(
                        "{:.1}s",
                        state_copy
                            .disconnect_remaining_ms(now_ms)
                            .min(DISCONNECT_COUNTDOWN_MS) as f32
                            / 1000.0
                    );
                    format!("{}, {secs}", tr(en("Disconnecting")))
                } else if let Some(sector) = selected {
                    sector_label(sector, toggles).to_owned()
                } else {
                    tr("Cancel").to_owned()
                };
                egui::WidgetInfo::labeled(egui::Role::Dialog, true, a11y_label)
            });
            ui.scope_builder(UiBuilder::new().max_rect(screen), |_| {});
        });

    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glyphs::Style as UiStyle;
    use crate::ui::design_tokens as tokens;

    fn rel_luminance(c: Color32) -> f64 {
        let to_lin = |u: u8| {
            let s = f64::from(u) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        let [r, g, b, _] = c.to_srgba_unmultiplied();
        0.2126 * to_lin(r) + 0.7152 * to_lin(g) + 0.0722 * to_lin(b)
    }

    fn contrast(fg: Color32, bg: Color32) -> f64 {
        let (l1, l2) = (rel_luminance(fg), rel_luminance(bg));
        let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn wcag_contrast_meets_night_4_5_and_high_contrast_7_0() {
        let night = palette(false);
        // Composite wedge over worst-case white background to verify readability over bright game frames.
        let composite_on = |fg: Color32, bg: Color32| {
            let [fr, fg_, fb, fa] = fg.to_srgba_unmultiplied();
            let [br, bg_, bb, _] = bg.to_srgba_unmultiplied();
            let a = f32::from(fa) / 255.0;
            let mix = |f: u8, b: u8| (f32::from(f) * a + f32::from(b) * (1.0 - a)).round() as u8;
            Color32::from_rgb(mix(fr, br), mix(fg_, bg_), mix(fb, bb))
        };
        let night_wedge_on_white = composite_on(night.wedge_fill, Color32::WHITE);
        assert!(
            contrast(night.label_ink, night_wedge_on_white) >= 4.5,
            "Night wedge label contrast over white must be >= 4.5"
        );
        assert!(
            contrast(
                night.selected_ink,
                composite_on(night.wedge_selected_fill, Color32::BLACK)
            ) >= 4.5,
            "Night selected wedge label contrast must be >= 4.5"
        );
        assert!(
            contrast(
                night.danger_ink,
                composite_on(night.wedge_danger_fill, Color32::BLACK)
            ) >= 4.5,
            "Night danger wedge label contrast must be >= 4.5"
        );
        assert!(
            contrast(
                night.hub_title_ink,
                composite_on(night.hub_fill, Color32::WHITE)
            ) >= 4.5,
            "Night hub title contrast over white must be >= 4.5"
        );

        let hc = palette(true);
        assert!(
            contrast(hc.label_ink, hc.wedge_fill) >= 7.0,
            "HC wedge label contrast must be >= 7.0"
        );
        assert!(
            contrast(hc.selected_ink, hc.wedge_selected_fill) >= 7.0,
            "HC selected wedge contrast must be >= 7.0"
        );
        assert!(
            contrast(hc.danger_ink, hc.wedge_danger_fill) >= 7.0,
            "HC danger wedge contrast must be >= 7.0"
        );
        assert!(
            contrast(hc.hub_title_ink, hc.hub_fill) >= 7.0,
            "HC hub title contrast must be >= 7.0"
        );
        assert!(
            contrast(hc.hub_sub_ink, hc.hub_fill) >= 7.0,
            "HC hub subtitle contrast must be >= 7.0"
        );
    }

    #[test]
    fn zero_blur_hud_tokens_remain_blur_free() {
        assert_eq!(tokens::SURFACE_HUD_BLUR, 0.0);
        assert_eq!(tokens::SURFACE_HUD_SHADOW_BLUR, 0.0);
    }

    #[test]
    fn dynamic_input_glyphs_follow_device_and_hide_for_mouse() {
        assert_eq!(
            start_button_label(InputSource::Pad(UiStyle::Xbox), None),
            "Start"
        );
        assert_eq!(
            start_button_label(InputSource::Pad(UiStyle::PlayStation), None),
            "Options"
        );
        assert_eq!(
            start_button_label(InputSource::Pad(UiStyle::Nintendo), None),
            "+"
        );

        assert_eq!(
            cancel_glyph_label(InputSource::Pad(UiStyle::Xbox), None, false).as_deref(),
            Some("B")
        );
        assert_eq!(
            cancel_glyph_label(InputSource::Pad(UiStyle::PlayStation), None, false).as_deref(),
            Some("○")
        );
        assert_eq!(
            cancel_glyph_label(InputSource::Pad(UiStyle::Nintendo), None, false).as_deref(),
            Some("A")
        );
        assert_eq!(
            cancel_glyph_label(InputSource::Pad(UiStyle::Nintendo), None, true).as_deref(),
            Some("B")
        );
        assert_eq!(
            cancel_glyph_label(InputSource::Keyboard, None, false).as_deref(),
            Some("Esc")
        );
        // Mouse / touch with no owning controller gets NO button hint.
        assert_eq!(cancel_glyph_label(InputSource::None, None, false), None);
    }

    #[test]
    fn hit_test_maps_all_8_sectors_and_center_hub() {
        let g = Geometry::fit(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0)));
        assert_eq!(g.hit_test(g.center), Some(None));
        let mid_r = (g.inner_r + g.outer_r) * 0.5;
        for sector in Sector::ALL {
            let rad = (-90.0 + sector.angle_deg()).to_radians();
            let pt = g.center + vec2(rad.cos(), rad.sin()) * mid_r;
            assert_eq!(g.hit_test(pt), Some(Some(sector)), "{sector:?}");
        }
        assert_eq!(g.hit_test(pos2(4.0, 4.0)), None);
    }

    #[test]
    fn stationary_pointer_does_not_override_gamepad_selection_and_dvr_dims_save_clip() {
        crate::theme::own_palette();
        assert!(!sector_available(
            Sector::SaveClip,
            WheelToggles {
                dvr_available: false,
                ..WheelToggles::default()
            }
        ));
        assert!(sector_available(
            Sector::SaveClip,
            WheelToggles {
                dvr_available: true,
                ..WheelToggles::default()
            }
        ));

        let ctx = Context::default();
        crate::theme::apply(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let g = Geometry::fit(screen);
        let mid_r = (g.inner_r + g.outer_r) * 0.5;
        let south_rad = (-90.0 + Sector::Screenshot.angle_deg()).to_radians();
        let screenshot_pt = g.center + vec2(south_rad.cos(), south_rad.sin()) * mid_r;
        let east_rad = (-90.0 + Sector::VirtualKeyboard.angle_deg()).to_radians();
        let kb_pt = g.center + vec2(east_rad.cos(), east_rad.sin()) * mid_r;

        // Place pointer over Screenshot before the wheel opens.
        let mut init_out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events: vec![egui::Event::PointerMoved(screenshot_pt)],
                ..Default::default()
            },
            |_| {},
        );
        init_out.textures_delta.clear();

        let mut state = RadialWheelState::new();
        state.on_start_down(true, 1, false, 0);
        state.poll(true, 500);
        state.set_selected_sector(Some(Sector::SaveClip));

        let view = View {
            state,
            now_ms: 500,
            toggles: WheelToggles {
                dvr_available: false,
                ..WheelToggles::default()
            },
            input: InputSource::Pad(UiStyle::Xbox),
            pad_style: Some(Style::Xbox),
            swap_face_buttons: false,
        };

        // Stationary pointer frames (no PointerMoved): must NOT emit Action::Hover and once
        // the Area finishes its initial sizing pass must show "Unavailable" in the hub when
        // SaveClip is selected without DVR.
        fn collect_texts(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => out.push(t.galley.text().to_owned()),
                egui::Shape::Vec(v) => {
                    for child in v {
                        collect_texts(child, out);
                    }
                }
                _ => {}
            }
        }
        let mut action = Action::None;
        let mut texts = Vec::new();
        for _ in 0..2 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    action = draw(ui.ctx(), &view);
                },
            );
            out.textures_delta.clear();
            assert_eq!(
                action,
                Action::None,
                "stationary cursor over another sector must not override gamepad selection"
            );
            texts.clear();
            for clipped in &out.shapes {
                collect_texts(&clipped.shape, &mut texts);
            }
        }
        assert!(
            texts.iter().any(|t| t == "Unavailable"),
            "SaveClip selected without DVR must display Unavailable: {texts:?}"
        );

        // Actual pointer motion to VirtualKeyboard DOES update hover selection.
        let mut move_out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events: vec![egui::Event::PointerMoved(kb_pt)],
                ..Default::default()
            },
            |ui| {
                action = draw(ui.ctx(), &view);
            },
        );
        move_out.textures_delta.clear();
        assert_eq!(action, Action::Hover(Some(Sector::VirtualKeyboard)));
    }

    /// Visual review screenshots of the 8-sector Desktop Radial Quick Wheel:
    /// `NIGHTJAR_SHOTS=/tmp/desktop-features-review cargo test -p nightjar-desktop-ui --lib radial_wheel_screenshots -- --ignored`.
    #[test]
    #[ignore = "writes screenshots to NIGHTJAR_SHOTS"]
    fn radial_wheel_screenshots() {
        let dir =
            std::path::PathBuf::from(std::env::var("NIGHTJAR_SHOTS").expect("NIGHTJAR_SHOTS"));
        std::fs::create_dir_all(&dir).expect("create screenshot dir");

        let cases = [
            (
                "radial-wheel-night-selected.png",
                false,
                false,
                UiStyle::Xbox,
            ),
            (
                "radial-wheel-night-countdown.png",
                false,
                true,
                UiStyle::PlayStation,
            ),
            (
                "radial-wheel-hc-selected.png",
                true,
                false,
                UiStyle::Nintendo,
            ),
            ("radial-wheel-hc-countdown.png", true, true, UiStyle::Xbox),
        ];

        for (file, hc, countdown, style) in cases {
            crate::theme::own_look(if hc {
                crate::theme::Look::HighContrast
            } else {
                crate::theme::Look::Night
            });
            let ctx = Context::default();
            crate::theme::apply(&ctx);
            crate::theme::set_over_video(&ctx, true);

            let mut wheel = RadialWheelState::new();
            wheel.on_start_down(true, 1, false, 0);
            wheel.on_hold_expired(1);
            if countdown {
                wheel.start_disconnect_countdown(1_000);
            } else {
                wheel.set_selected_sector(Some(Sector::Screenshot));
            }
            let view = View {
                state: wheel,
                now_ms: 1_650,
                toggles: WheelToggles {
                    controller_mouse_active: false,
                    virtual_keyboard_visible: false,
                    stats_overlay_visible: true,
                    dvr_available: true,
                    mic_available: true,
                    mic_muted: true,
                },
                input: InputSource::Pad(style),
                pad_style: Some(style.0),
                swap_face_buttons: false,
            };

            let size = vec2(1280.0, 720.0);
            let mut textures = egui::TexturesDelta::default();
            let mut shapes = Vec::new();
            for _ in 0..3 {
                let raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    ..Default::default()
                };
                let output = ctx.run_ui(raw, |ui| {
                    // Subtle game-like dark slate gradient backdrop so HUD contrast is clear.
                    let rect = ui.ctx().content_rect();
                    ui.painter()
                        .rect_filled(rect, 0, Color32::from_rgb(0x1D, 0x24, 0x33));
                    ui.painter().circle_filled(
                        pos2(rect.center().x - 240.0, rect.center().y - 120.0),
                        220.0,
                        Color32::from_rgb(0x35, 0x45, 0x60),
                    );
                    ui.painter().circle_filled(
                        pos2(rect.center().x + 260.0, rect.center().y + 110.0),
                        190.0,
                        Color32::from_rgb(0x4A, 0x28, 0x3A),
                    );
                    let _ = draw(ui.ctx(), &view);
                });
                textures.append(output.textures_delta);
                shapes = output.shapes;
            }
            let primitives = ctx.tessellate(shapes, 1.0);
            let mut canvas = crate::shot::Canvas::new(1280, 720);
            canvas.update_textures(&textures);
            textures.clear();
            canvas.paint(&primitives, 1.0);
            canvas.save(&dir.join(file));
        }
        crate::theme::own_palette();
    }
}
