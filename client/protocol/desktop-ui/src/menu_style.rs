//! The in-stream menus in the moonlit glass: a panel at the right of the stream, its fill and rim
//! painted with no backdrop, tiles and rows as tinted controls, one round close, and the ways out
//! as capsules. Everything here is drawn only while a menu is open; a closed menu costs the stream
//! nothing: no blur, no layer, no texture bound.
//!
//! The states follow the launcher's: hover and press lift a control, and keyboard or controller
//! focus is the one amber ring around it, so nothing moves.

use egui::{
    Align, Color32, CornerRadius, Frame, Layout, Margin, Pos2, Rect, Response, RichText, Sense,
    Shape, Stroke, StrokeKind, Ui, vec2,
};

use crate::config::GamepadQuitCombo;
use crate::glyphs::{self, Icon, Piece, Style, icon};
use crate::shortcuts::{self, Action, Chord, Scope};
use crate::strings::tr;
use crate::theme::{
    ACCENT_TEXT, ERROR, ON_MOON, ON_MOON_CONTAINER, ON_SURFACE, ON_SURFACE_VARIANT, SURFACE_LOWEST,
    high_contrast, radius, regular, semibold, shade, space, text,
};
use crate::ui::{
    Tone, design_tokens as t, focus_ring, glass, lift_shapes, name_for_readers, toggle,
};

/// A row's inner padding left and right, so its icon, label and control sit inside its hover fill.
pub const PAD: f32 = 12.0;
/// Minimum height of a row or a way out.
const ROW: f32 = t::LAYOUT_TOUCH_MIN;
/// The icons' size.
const ICON: f32 = 18.0;
/// Where a row's label starts: after its padding, its icon and a gap.
const LABEL_X: f32 = PAD + ICON + PAD;

/// A group's caption: what the rows under it are about.
pub fn caption(ui: &mut Ui, label: &str) {
    ui.add_space(space::M);
    Frame::new()
        .inner_margin(Margin {
            left: PAD as i8,
            right: PAD as i8,
            top: 0,
            bottom: 0,
        })
        .show(ui, |ui| {
            let w = ui.available_width().max(40.0);
            ui.set_width(w);
            ui.set_max_width(w);
            ui.add(
                egui::Label::new(
                    RichText::new(label)
                        .font(semibold(text::LABEL))
                        .color(ON_SURFACE),
                )
                .wrap(),
            );
        });
    ui.add_space(space::XS);
}

/// Rows that belong together, on a tint with its rim (zero stream-time blur).
pub fn group<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let place = ui.painter().add(Shape::Noop);
    let shown = Frame::new().inner_margin(Margin::same(4)).show(ui, |ui| {
        let w = ui.available_width().max(80.0);
        ui.set_width(w);
        ui.set_max_width(w);
        add(ui)
    });
    let rect = shown.response.rect;
    let mut shapes = Vec::new();
    if high_contrast() {
        glass::solid(
            &mut shapes,
            ui.ctx(),
            rect,
            GROUP_CORNER,
            crate::theme::obsidian_ruby::GLASS_SOLID_FILL,
        );
        glass::rim(&mut shapes, ui.ctx(), rect, GROUP_CORNER, 2.0, &|_| {
            crate::theme::obsidian_ruby::GLASS_SOLID_RIM
        });
    } else {
        glass::solid(
            &mut shapes,
            ui.ctx(),
            rect,
            GROUP_CORNER,
            crate::theme::obsidian_ruby::DRAWER_CARD_FILL,
        );
        let rim_grad = glass::gradient(
            rect,
            180.0,
            &[
                (0.0, crate::theme::obsidian_ruby::DRAWER_PANEL_RIM_TOP),
                (0.35, crate::theme::obsidian_ruby::DRAWER_CARD_RIM),
                (1.0, crate::theme::obsidian_ruby::DRAWER_CARD_RIM),
            ],
        );
        glass::rim(&mut shapes, ui.ctx(), rect, GROUP_CORNER, 1.0, &rim_grad);
    }
    ui.painter().set(place, Shape::Vec(shapes));
    shown.inner
}

const GROUP_CORNER: f32 = 14.0;
const FOOTER_CORNER: f32 = 12.0;

/// A row's fill for its state: none at rest, a tint on hover, a stronger one while pressed.
fn fill(ui: &Ui, response: &Response) -> Color32 {
    if !ui.is_enabled() {
        Color32::TRANSPARENT
    } else if response.is_pointer_button_down_on() {
        shade::TINT_SEG_ON_FILL.get()
    } else if response.hovered() {
        shade::TINT_CONTROL_FILL.get()
    } else {
        Color32::TRANSPARENT
    }
}

/// The focus ring: the launcher's one amber ring around `rect`.
pub fn ring(ui: &Ui, rect: Rect, response: &Response, corner: u8) {
    focus_ring(ui, rect, response, corner);
}

/// What a row shows at its right edge.
enum Trail<'a> {
    None,
    /// A shortcut, as quiet text the way desktop menus show them.
    Keys(&'a str),
    /// A fold's chevron, down when open.
    Chevron(bool),
}

/// An action row: icon, label, and what it trails, across the menu's width. The label wraps if
/// the row is too narrow for it (German), and the row grows.
fn action_row(ui: &mut Ui, glyph: Icon, label: &str, trail: Trail<'_>, ink: Color32) -> Response {
    let width = ui.available_width();
    let enabled = ui.is_enabled();
    let dim = |c: Color32| if enabled { c } else { c.gamma_multiply(0.4) };
    let room = (width - LABEL_X - PAD).max(40.0);
    let keys = match trail {
        Trail::Keys(keys) => Some(ui.painter().layout(
            keys.to_owned(),
            regular(text::CAPTION),
            dim(*ON_SURFACE_VARIANT),
            room,
        )),
        _ => None,
    };
    let trail_w = match (&keys, &trail) {
        (Some(g), _) => g.size().x + space::M,
        (None, Trail::Chevron(_)) => ICON + space::S,
        _ => 0.0,
    };
    let galley = ui.painter().layout(
        label.to_owned(),
        regular(text::BODY),
        dim(ink),
        (room - trail_w).max(40.0),
    );
    // Keep a translated shortcut with its action. A long chord beside a wrapped
    // label otherwise leaves as little as a single word on each line.
    let stacked = keys.is_some() && (galley.rows.len() > 1 || galley.size().x + trail_w > room);
    let (galley, keys_h) = if stacked {
        (
            ui.painter()
                .layout(label.to_owned(), regular(text::BODY), dim(ink), room),
            keys.as_ref().map_or(0.0, |g| g.size().y + 2.0),
        )
    } else {
        (galley, 0.0)
    };
    let height = (galley.size().y + keys_h + 2.0 * 10.0).max(ROW);
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(radius::CONTROL),
        fill(ui, &response),
    );
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + PAD + ICON / 2.0, rect.center().y),
        vec2(ICON, ICON),
    );
    let icon_ink = if ink == *ON_SURFACE {
        *ON_SURFACE_VARIANT
    } else {
        ink
    };
    icon(painter, icon_rect, glyph, dim(icon_ink));
    painter.galley(
        Pos2::new(
            rect.left() + LABEL_X,
            rect.center().y - (galley.size().y + keys_h) / 2.0,
        ),
        galley,
        dim(ink),
    );
    match trail {
        Trail::Keys(_) => {
            if let Some(g) = keys {
                let at = if stacked {
                    Pos2::new(rect.left() + LABEL_X, rect.bottom() - 10.0 - g.size().y)
                } else {
                    Pos2::new(
                        rect.right() - PAD - g.size().x,
                        rect.center().y - g.size().y / 2.0,
                    )
                };
                painter.galley(at, g, dim(*ON_SURFACE_VARIANT));
            }
        }
        Trail::Chevron(open) => {
            let c = Pos2::new(rect.right() - PAD - ICON / 2.0, rect.center().y);
            let (a, b) = if open {
                (vec2(-4.5, -2.0), vec2(4.5, -2.0))
            } else {
                (vec2(-2.0, -4.5), vec2(-2.0, 4.5))
            };
            let tip = if open { vec2(0.0, 2.5) } else { vec2(2.5, 0.0) };
            painter.add(egui::Shape::line(
                vec![c + a, c + tip, c + b],
                Stroke::new(1.6, dim(*ON_SURFACE_VARIANT)),
            ));
        }
        Trail::None => {}
    }
    ring(ui, rect, &response, radius::CONTROL);
    response
}

fn keys_named_id() -> egui::Id {
    egui::Id::unique("menu-keys-named")
}

/// Whether the menu's rows name the keys that do them: where a keyboard is in hand
/// (`InputSource::names_keys`), set by the menu's owner each frame; named until it says.
pub fn set_keys_named(ctx: &egui::Context, named: bool) {
    ctx.data_mut(|d| d.insert_temp(keys_named_id(), named));
}

fn stream_keys(ui: &Ui, shortcut: Option<Action>) -> Option<String> {
    let named = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(keys_named_id()))
        .unwrap_or(true);
    shortcut
        .filter(|_| named)
        .and_then(|a| shortcuts::chord_for(Scope::Stream, a))
        .map(Chord::text)
}

/// An action: its icon, its label and, right, the keys that do it in a stream.
pub fn action(ui: &mut Ui, glyph: Icon, label: &str, shortcut: Option<Action>) -> Response {
    let keys = stream_keys(ui, shortcut);
    action_keys(ui, glyph, label, keys.as_deref())
}

/// An action with the keys it trails given as text (Esc for a page's way back).
pub fn action_keys(ui: &mut Ui, glyph: Icon, label: &str, keys: Option<&str>) -> Response {
    let response = action_row(
        ui,
        glyph,
        label,
        keys.map_or(Trail::None, Trail::Keys),
        *ON_SURFACE,
    );
    let spoken = keys
        .map(|k| format!("{label}, {k}"))
        .unwrap_or_else(|| label.to_owned());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &spoken));
    response
}

/// The way out of the stream, in the error colour: set apart under a line by its caller.
pub fn danger(ui: &mut Ui, glyph: Icon, label: &str, shortcut: Option<Action>) -> Response {
    let keys = stream_keys(ui, shortcut);
    let response = action_row(
        ui,
        glyph,
        label,
        keys.as_deref().map_or(Trail::None, Trail::Keys),
        *ERROR,
    );
    let spoken = keys
        .map(|k| format!("{label}, {k}"))
        .unwrap_or_else(|| label.to_owned());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &spoken));
    response
}

/// One of the ways out side by side under the grid, `width` wide: Disconnect a quiet capsule, ending
/// something on the PC a red one. The keys that do it show on hover and are read out with the label.
pub fn exit_button(
    ui: &mut Ui,
    width: f32,
    glyph: Icon,
    label: &str,
    keys: Option<&str>,
    tone: Tone,
) -> Response {
    exit_button_inked(ui, width, glyph, label, keys, tone, None)
}

/// [`exit_button`] for a way out that can't be taken back beside an everyday one: visually isolated
/// outlined soft-danger pill (`#331416` fill, 1 px `#66282B` hairline, `#FF7070` ink).
pub fn quiet_danger_exit_button(
    ui: &mut Ui,
    width: f32,
    glyph: Icon,
    label: &str,
    keys: Option<&str>,
) -> Response {
    exit_button_inked(ui, width, glyph, label, keys, Tone::Danger, Some(*ERROR))
}

fn exit_button_inked(
    ui: &mut Ui,
    width: f32,
    glyph: Icon,
    label: &str,
    keys: Option<&str>,
    tone: Tone,
    ink: Option<Color32>,
) -> Response {
    let enabled = ui.is_enabled();
    let (hovered, pressed) = (false, false);
    let base_ink = ink.unwrap_or(tone.colors(hovered, pressed).1);
    let ink = if enabled {
        base_ink
    } else {
        base_ink.gamma_multiply(0.4)
    };
    let mut job = egui::text::LayoutJob::simple(
        label.to_owned(),
        semibold(text::LABEL),
        ink,
        (width - 2.0 * PAD - ICON - space::S).max(space::L),
    );
    job.wrap.max_rows = 2;
    let galley = ui.painter().layout_job(job);
    let height = (galley.size().y + 2.0 * 10.0).max(ROW);
    let (rect, mut response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let r = FOOTER_CORNER;
    let mut shapes = Vec::new();
    if matches!(tone, Tone::Danger) {
        if high_contrast() {
            glass::solid(&mut shapes, ui.ctx(), rect, r, *SURFACE_LOWEST);
            glass::rim(&mut shapes, ui.ctx(), rect, r, 2.0, &|_| *ERROR);
        } else {
            glass::solid(
                &mut shapes,
                ui.ctx(),
                rect,
                r,
                shade::COLOR_DANGER_FILL.get(),
            );
            let line = shade::COLOR_DANGER_LINE.get();
            glass::rim(&mut shapes, ui.ctx(), rect, r, 1.0, &|_| line);
        }
    } else if high_contrast() {
        glass::solid(
            &mut shapes,
            ui.ctx(),
            rect,
            r,
            crate::theme::obsidian_ruby::GLASS_SOLID_FILL,
        );
        glass::rim(&mut shapes, ui.ctx(), rect, r, 2.0, &|_| {
            crate::theme::obsidian_ruby::GLASS_SOLID_RIM
        });
    } else {
        glass::solid(
            &mut shapes,
            ui.ctx(),
            rect,
            r,
            crate::theme::obsidian_ruby::DRAWER_CARD_FILL,
        );
        let rim_grad = glass::gradient(
            rect,
            180.0,
            &[
                (0.0, crate::theme::obsidian_ruby::DRAWER_PANEL_RIM_TOP),
                (0.4, crate::theme::obsidian_ruby::DRAWER_CARD_RIM),
                (1.0, crate::theme::obsidian_ruby::DRAWER_CARD_RIM),
            ],
        );
        glass::rim(&mut shapes, ui.ctx(), rect, r, 1.0, &rim_grad);
    }
    lift_shapes(
        &mut shapes,
        ui.ctx(),
        rect,
        r,
        enabled && response.hovered(),
        enabled && response.is_pointer_button_down_on(),
    );
    ui.painter().extend(shapes);
    let left = rect.center().x - (ICON + space::S + galley.size().x) / 2.0;
    icon(
        ui.painter(),
        Rect::from_center_size(
            Pos2::new(left + ICON / 2.0, rect.center().y),
            vec2(ICON, ICON),
        ),
        glyph,
        ink,
    );
    ui.painter().galley(
        Pos2::new(
            left + ICON + space::S,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        ink,
    );
    ring(ui, rect, &response, r as u8);
    if let Some(keys) = keys {
        response = response.on_hover_text(keys);
    }
    let spoken = keys
        .map(|k| format!("{label}, {k}"))
        .unwrap_or_else(|| label.to_owned());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, &spoken));
    response
}

/// A fold: a row that opens what is under it (a slider, a report, a list), its body lined up with
/// the label. Returns what the body returned, while open.
pub fn fold<R>(
    ui: &mut Ui,
    id: &str,
    glyph: Icon,
    label: &str,
    add: impl FnOnce(&mut Ui) -> R,
) -> Option<R> {
    let id = ui.make_persistent_id(id);
    let mut state =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
    let open = state.is_open();
    let response = action_row(ui, glyph, label, Trail::Chevron(open), *ON_SURFACE);
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::DisclosureTriangle, ui.is_enabled(), open, label)
    });
    if response.clicked() {
        state.toggle(ui);
    }
    state
        .show_body_unindented(ui, |ui| {
            Frame::new()
                .inner_margin(Margin {
                    left: LABEL_X as i8,
                    right: PAD as i8,
                    top: 4,
                    bottom: 8,
                })
                .show(ui, |ui| {
                    let w = ui.available_width().max(40.0);
                    ui.set_width(w);
                    ui.set_max_width(w);
                    add(ui)
                })
                .inner
        })
        .map(|r| r.inner)
}

/// A row: its icon and label left, its control (a list, a slider) right. Long labels wrap cleanly
/// inside the space left of `control`, and the row grows to fit.
pub fn row<R>(ui: &mut Ui, glyph: Icon, label: &str, control: impl FnOnce(&mut Ui) -> R) -> R {
    let width = ui.available_width();
    let enabled = ui.is_enabled();
    let dim = |c: Color32| if enabled { c } else { c.gamma_multiply(0.4) };
    ui.allocate_ui_with_layout(
        vec2(width, ROW),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.set_min_width(width);
            ui.set_max_width(width);
            ui.add_space(PAD);
            let before = ui.cursor().right();
            let out = control(ui);
            let had_control = (before - ui.cursor().right()).abs() > 0.5;
            if had_control {
                let extra_gap = (space::M - ui.spacing().item_spacing.x).max(0.0);
                if extra_gap > 0.0 {
                    ui.add_space(extra_gap);
                }
            }
            let left_w = ui.available_width().max(LABEL_X + 40.0);
            let label_w = (left_w - LABEL_X).max(40.0);
            let galley = ui.painter().layout(
                label.to_owned(),
                regular(text::BODY),
                dim(*ON_SURFACE),
                label_w,
            );
            let height = (galley.size().y + 20.0).max(ROW);
            let (rect, _) = ui.allocate_exact_size(vec2(left_w, height), Sense::hover());
            let icon_rect = Rect::from_center_size(
                Pos2::new(rect.left() + PAD + ICON / 2.0, rect.center().y),
                vec2(ICON, ICON),
            );
            icon(ui.painter(), icon_rect, glyph, dim(*ON_SURFACE_VARIANT));
            ui.painter().galley(
                Pos2::new(
                    rect.left() + LABEL_X,
                    rect.center().y - galley.size().y / 2.0,
                ),
                galley,
                dim(*ON_SURFACE),
            );
            out
        },
    )
    .inner
}

/// A switch row, as the launcher's settings have them; the response says when it changed.
/// Reserves the switch width on the right so long translated labels wrap cleanly without overlapping
/// the toggle, and keeps the icon and toggle vertically centered as the row grows.
pub fn switch(ui: &mut Ui, glyph: Icon, label: &str, on: &mut bool) -> Response {
    let width = ui.available_width();
    let enabled = ui.is_enabled();
    let dim = |c: Color32| if enabled { c } else { c.gamma_multiply(0.4) };
    let control_w = t::SIZE_SWITCH_W;
    let label_w = (width - LABEL_X - PAD - control_w - space::M).max(40.0);
    let galley = ui.painter().layout(
        label.to_owned(),
        regular(text::BODY),
        dim(*ON_SURFACE),
        label_w,
    );
    let height = (galley.size().y + 20.0).max(ROW);
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + PAD + ICON / 2.0, rect.center().y),
        vec2(ICON, ICON),
    );
    icon(ui.painter(), icon_rect, glyph, dim(*ON_SURFACE_VARIANT));
    ui.painter().galley(
        Pos2::new(
            rect.left() + LABEL_X,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        dim(*ON_SURFACE),
    );
    let switch_rect = Rect::from_center_size(
        Pos2::new(rect.right() - PAD - control_w / 2.0, rect.center().y),
        vec2(control_w, t::SIZE_SWITCH_H),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(switch_rect), |ui| {
        let response = toggle(ui, on);
        name_for_readers(ui, &response, label, "");
        response
    })
    .inner
}

/// The menu's one main action, across its width in amber (Return to stream), with its key right.
/// Disabled (Resume while End or Close game runs), it loses its amber for a tinted capsule's look
/// and takes no hover.
pub fn primary(ui: &mut Ui, label: &str, keys: Option<&str>) -> Response {
    let (rect, mut response) =
        ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
    let enabled = ui.is_enabled();
    let r = FOOTER_CORNER;
    let mut shapes = Vec::new();
    if enabled {
        glass::solid(&mut shapes, ui.ctx(), rect, r, *crate::theme::MOON);
        if high_contrast() {
            glass::rim(&mut shapes, ui.ctx(), rect, r, 1.5, &|_| {
                crate::theme::obsidian_ruby::HC_RIM
            });
        } else {
            let bevel = glass::gradient(
                rect,
                180.0,
                &[
                    (0.0, crate::theme::obsidian_ruby::PLAY_RIM_TOP),
                    (0.32, Color32::TRANSPARENT),
                    (0.75, Color32::TRANSPARENT),
                    (1.0, crate::theme::obsidian_ruby::NIGHT_PLAY_RIM_BOTTOM),
                ],
            );
            glass::rim(&mut shapes, ui.ctx(), rect, r, 1.0, &bevel);
        }
        lift_shapes(
            &mut shapes,
            ui.ctx(),
            rect,
            r,
            response.hovered(),
            response.is_pointer_button_down_on(),
        );
    } else if high_contrast() {
        glass::solid(
            &mut shapes,
            ui.ctx(),
            rect,
            r,
            crate::theme::obsidian_ruby::GLASS_SOLID_FILL,
        );
        glass::rim(&mut shapes, ui.ctx(), rect, r, 2.0, &|_| {
            crate::theme::obsidian_ruby::GLASS_SOLID_RIM
        });
    } else {
        glass::solid(
            &mut shapes,
            ui.ctx(),
            rect,
            r,
            crate::theme::obsidian_ruby::DRAWER_CARD_FILL,
        );
        glass::rim(&mut shapes, ui.ctx(), rect, r, 1.0, &|_| {
            crate::theme::obsidian_ruby::DRAWER_CARD_RIM
        });
    }
    ui.painter().extend(shapes);
    let ink = if enabled {
        *ON_MOON
    } else {
        ON_SURFACE.gamma_multiply(0.4)
    };
    let painter = ui.painter();
    let left = Rect::from_center_size(
        Pos2::new(rect.left() + PAD + 4.0 + ICON / 2.0, rect.center().y),
        vec2(ICON, ICON),
    );
    icon(painter, left, Icon::Play, ink);
    let keys_galley =
        keys.map(|k| painter.layout_no_wrap(k.to_owned(), semibold(text::CAPTION), ink));
    let cap_w = keys_galley
        .as_ref()
        .map_or(0.0, |g| g.size().x + 14.0 + space::S);
    let label_w = (rect.width() - (4.0 + LABEL_X) - PAD - cap_w).max(40.0);
    let mut job =
        egui::text::LayoutJob::simple_singleline(label.to_owned(), semibold(text::BODY), ink);
    job.wrap = egui::text::TextWrapping::truncate_at_width(label_w);
    let galley = painter.layout_job(job);
    let elided = galley.elided;
    painter.galley(
        Pos2::new(
            rect.left() + 4.0 + LABEL_X,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        ink,
    );
    if let Some(g) = keys_galley {
        let cap = Rect::from_min_size(
            Pos2::new(
                rect.right() - PAD - g.size().x - 14.0,
                rect.center().y - 12.0,
            ),
            vec2(g.size().x + 14.0, 24.0),
        );
        painter.rect_stroke(
            cap,
            CornerRadius::same(radius::SMALL),
            Stroke::new(1.0, ink.gamma_multiply(0.5)),
            StrokeKind::Inside,
        );
        painter.galley(crate::glyphs::centred_on_ink(&g, cap.center()), g, ink);
    }
    ring(ui, rect, &response, r as u8);
    if elided {
        response = response.on_hover_text(label);
    }
    let spoken = keys
        .map(|k| format!("{label}, {k}"))
        .unwrap_or_else(|| label.to_owned());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, &spoken));
    response
}

/// A tile's height in the stream menu's grid.
pub const TILE: f32 = 76.0;
/// The gap between tiles.
pub const TILE_GAP: f32 = 8.0;
/// A tile's corner.
const TILE_CORNER: f32 = 20.0;

/// A tile of the stream menu's grid: its icon over its label, a quieter line under that (a
/// shortcut's keys), and the controller button that runs it in the top left. On, the tile takes the
/// selected tint and its icon the moon.
pub fn tile(
    ui: &mut Ui,
    width: f32,
    glyph: Icon,
    label: &str,
    detail: Option<&str>,
    on: Option<bool>,
    hotkey: Option<&str>,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(width, TILE), Sense::click());
    let enabled = ui.is_enabled();
    let lit = on == Some(true);
    let mut shapes = Vec::new();
    if lit && high_contrast() {
        glass::solid(
            &mut shapes,
            ui.ctx(),
            rect,
            TILE_CORNER,
            t::SOLID_CONTROL_FILL,
        );
        glass::rim(&mut shapes, ui.ctx(), rect, TILE_CORNER, 2.0, &|_| {
            *ACCENT_TEXT
        });
    } else if lit {
        glass::solid(
            &mut shapes,
            ui.ctx(),
            rect,
            TILE_CORNER,
            shade::TINT_SELECTED_FILL.get(),
        );
        let line = shade::TINT_SELECTED_RIM_TOP.get();
        glass::rim(&mut shapes, ui.ctx(), rect, TILE_CORNER, 1.0, &|_| line);
    } else {
        glass::control(&mut shapes, ui.ctx(), rect, TILE_CORNER);
    }
    lift_shapes(
        &mut shapes,
        ui.ctx(),
        rect,
        TILE_CORNER,
        enabled && response.hovered(),
        enabled && response.is_pointer_button_down_on(),
    );
    ui.painter().extend(shapes);
    let ink = match (enabled, lit) {
        (false, _) => ON_SURFACE.gamma_multiply(0.4),
        (true, true) if !high_contrast() => *ON_MOON_CONTAINER,
        _ => *ON_SURFACE,
    };
    let painter = ui.painter();
    let mut job = egui::text::LayoutJob::simple(
        label.to_owned(),
        regular(text::LABEL),
        ink,
        width - 2.0 * space::S,
    );
    job.halign = Align::Center;
    job.wrap.max_rows = 2;
    let galley = painter.layout_job(job);
    let quiet = detail.map(|detail| {
        // Keys too wide for the tile close up (Ctrl+Shift+Esc under the German Task-Manager)
        // and then wrap, rather than end in an ellipsis.
        let room = width - 2.0 * space::S;
        let spaced = painter
            .layout_no_wrap(
                detail.to_owned(),
                regular(text::CAPTION),
                *ON_SURFACE_VARIANT,
            )
            .size()
            .x
            <= room;
        let keys = if spaced {
            detail.to_owned()
        } else {
            detail.replace(" + ", "+")
        };
        let mut job =
            egui::text::LayoutJob::simple(keys, regular(text::CAPTION), *ON_SURFACE_VARIANT, room);
        job.halign = Align::Center;
        job.wrap.max_rows = 2;
        painter.layout_job(job)
    });
    // Icon, label and keys sit together in the middle of the tile, however many rows they take. A
    // tile too full for its icon (a long name over long keys) keeps its words.
    let words = galley.size().y + quiet.as_ref().map_or(0.0, |g| g.size().y + 1.0);
    let room_for_icon = 22.0 + 6.0 + words <= TILE - 2.0 * space::XS;
    let block = if room_for_icon {
        22.0 + 6.0 + words
    } else {
        words
    };
    let top = rect.top() + ((TILE - block) / 2.0).max(space::XS);
    if room_for_icon {
        let icon_rect =
            Rect::from_min_size(Pos2::new(rect.center().x - 11.0, top), vec2(22.0, 22.0));
        icon(
            painter,
            icon_rect,
            glyph,
            if lit { *ACCENT_TEXT } else { ink },
        );
    }
    let label_top = if room_for_icon { top + 28.0 } else { top };
    painter.galley(Pos2::new(rect.center().x, label_top), galley.clone(), ink);
    if let Some(g) = quiet {
        painter.galley(
            Pos2::new(rect.center().x, label_top + galley.size().y + 1.0),
            g,
            *ON_SURFACE_VARIANT,
        );
    }
    if let Some(keys) = hotkey {
        let g = painter.layout_no_wrap(
            keys.to_owned(),
            semibold(text::CAPTION),
            *ON_SURFACE_VARIANT,
        );
        let cap = Rect::from_min_size(
            Pos2::new(rect.left() + 10.0, rect.top() + 8.0),
            vec2(g.size().x + 10.0, 16.0),
        );
        painter.rect_stroke(
            cap,
            CornerRadius::same(radius::SMALL),
            Stroke::new(1.0, ON_SURFACE_VARIANT.gamma_multiply(0.6)),
            StrokeKind::Inside,
        );
        painter.galley(
            crate::glyphs::centred_on_ink(&g, cap.center()),
            g,
            *ON_SURFACE_VARIANT,
        );
    }
    ring(ui, rect, &response, TILE_CORNER as u8);
    let mut spoken = label.to_owned();
    if let Some(detail) = detail {
        spoken = format!("{spoken}, {detail}");
    }
    if let Some(keys) = hotkey {
        spoken = format!("{spoken}, {keys}");
    }
    response.widget_info(|| match on {
        Some(on) => egui::WidgetInfo::selected(egui::Role::Switch, enabled, on, &spoken),
        None => egui::WidgetInfo::labeled(egui::Role::Button, enabled, &spoken),
    });
    response
}

/// A smaller action inside a fold or a group (Copy report, Apply): a filled button. A label wider
/// than the room (a PC command's name) ends in an ellipsis and shows whole on hover.
pub fn button(ui: &mut Ui, label: &str) -> Response {
    let enabled = ui.is_enabled();
    let ink = if enabled {
        *ON_SURFACE
    } else {
        ON_SURFACE.gamma_multiply(0.4)
    };
    let mut job =
        egui::text::LayoutJob::simple_singleline(label.to_owned(), semibold(text::LABEL), ink);
    job.wrap = egui::text::TextWrapping::truncate_at_width(
        (ui.available_width() - 2.0 * space::L).max(space::L),
    );
    let galley = ui.painter().layout_job(job);
    let size = vec2(
        (galley.size().x + 2.0 * space::L).min(ui.available_width()),
        36.0,
    );
    let (rect, mut response) = ui.allocate_exact_size(size, Sense::click());
    if galley.elided {
        response = response.on_hover_text(label);
    }
    let r = rect.height() / 2.0;
    let mut shapes = Vec::new();
    glass::control(&mut shapes, ui.ctx(), rect, r);
    lift_shapes(
        &mut shapes,
        ui.ctx(),
        rect,
        r,
        enabled && response.hovered(),
        enabled && response.is_pointer_button_down_on(),
    );
    ui.painter().extend(shapes);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, ink);
    ring(ui, rect, &response, r as u8);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    response
}

/// Space and a thin line between groups.
pub fn divider(ui: &mut Ui) {
    ui.add_space(space::S);
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 1.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, 0.0, shade::TINT_SEPARATOR.get());
    ui.add_space(space::S);
}

/// A quiet line under a row, indented to match row labels and wrapped cleanly inside the group.
fn quiet_line(ui: &mut Ui, text_: &str, color: Color32) {
    Frame::new()
        .inner_margin(Margin {
            left: LABEL_X as i8,
            right: PAD as i8,
            top: 2,
            bottom: 4,
        })
        .show(ui, |ui| {
            let w = ui.available_width().max(40.0);
            ui.set_width(w);
            ui.set_max_width(w);
            ui.add(
                egui::Label::new(
                    RichText::new(text_)
                        .font(regular(text::CAPTION))
                        .color(color),
                )
                .wrap(),
            );
        });
}

/// A quiet line under a row: a hint or why something is off, lined up with the labels.
pub fn note(ui: &mut Ui, text_: &str) {
    quiet_line(ui, text_, *ON_SURFACE_VARIANT);
}

/// Why something is off, in the error colour, lined up with the labels.
pub fn problem(ui: &mut Ui, text_: &str) {
    quiet_line(ui, text_, *ERROR);
}

/// Body text inside a fold.
pub fn text_block(ui: &mut Ui, text_: &str) {
    ui.add(
        egui::Label::new(
            RichText::new(text_)
                .font(regular(text::LABEL))
                .color(ON_SURFACE),
        )
        .wrap(),
    );
}

/// One shortcut on the sheet: what it does left, its keys or buttons right, one focus stop a
/// screen reader reads whole.
fn shortcut(ui: &mut Ui, label: &str, pieces: &[Piece], spoken: &str) {
    let width = ui.available_width();
    let glyphs_w = glyphs::width(ui, pieces);
    let galley = ui.painter().layout(
        label.to_owned(),
        regular(text::BODY),
        *ON_SURFACE,
        (width - 2.0 * PAD - glyphs_w - space::M).max(80.0),
    );
    let height = (galley.size().y + 16.0).max(ROW);
    let (rect, response) =
        ui.allocate_exact_size(vec2(width, height), Sense::focusable_noninteractive());
    ui.painter().galley(
        Pos2::new(rect.left() + PAD, rect.center().y - galley.size().y / 2.0),
        galley,
        *ON_SURFACE,
    );
    glyphs::paint(
        ui,
        Pos2::new(rect.right() - PAD - glyphs_w, rect.center().y),
        pieces,
    );
    ring(ui, rect, &response, radius::CONTROL);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{label}: {spoken}"))
    });
}

/// The stream's shortcuts, keyboard and controller, from the same list the key handling reads.
/// `controller_mouse` lists holding Start for the mouse when the stream offers it, `back_opens`
/// Select for the controls as the Help page does. Returns true when the back row was chosen.
pub fn sheet(
    ui: &mut Ui,
    style: Style,
    quit: GamepadQuitCombo,
    menu: crate::config::GamepadMenuCombo,
    back_opens: bool,
    controller_mouse: bool,
    from_menu: bool,
) -> bool {
    let back_label = if from_menu {
        tr("Back to Control Center")
    } else {
        tr("Return to stream")
    };
    let back = action_row(
        ui,
        if from_menu { Icon::Sliders } else { Icon::Play },
        back_label,
        Trail::Keys(shortcuts::Key::Escape.cap().as_ref()),
        *ON_SURFACE,
    );
    back.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, back_label));
    if ui.ctx().memory(|m| m.focused().is_none()) {
        back.request_focus();
    }
    caption(ui, tr("Keyboard"));
    let (chords, alone): (Vec<shortcuts::KeyBinding>, Vec<_>) = shortcuts::keys_in(Scope::Stream)
        .into_iter()
        .partition(|b| b.chords.iter().all(|c| c.is_nightjar()));
    // Said once above the chords that share Ctrl+Alt+Shift, while some do.
    if !chords.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(PAD);
            ui.label(
                RichText::new(tr("Hold"))
                    .font(regular(text::LABEL))
                    .color(ON_SURFACE_VARIANT),
            );
            let mut held = glyphs::chord(Chord::nightjar(shortcuts::Key::Tab), false);
            held.truncate(held.len() - 2);
            glyphs::show(ui, &held);
            ui.label(
                RichText::new(tr("and press:"))
                    .font(regular(text::LABEL))
                    .color(ON_SURFACE_VARIANT),
            );
        });
        ui.add_space(space::XS);
    }
    for binding in chords {
        let spoken = glyphs::spoken(&glyphs::chords(&binding.chords, false));
        shortcut(
            ui,
            tr(binding.action.label()),
            &glyphs::chords(&binding.chords, true),
            &spoken,
        );
    }
    for binding in alone {
        let pieces = glyphs::chords(&binding.chords, false);
        shortcut(
            ui,
            tr(binding.action.label()),
            &pieces,
            &glyphs::spoken(&pieces),
        );
    }
    caption(ui, tr("Controllers"));
    for binding in shortcuts::pad_in(Scope::Stream) {
        if binding.action == Action::ControllerMouse && !controller_mouse {
            continue;
        }
        let pieces = style.stream_press_with(binding, quit, back_opens, menu);
        shortcut(
            ui,
            tr(binding.action.label()),
            &pieces,
            &glyphs::spoken(&pieces),
        );
    }
    back.clicked()
}

#[cfg(test)]
mod tests;
