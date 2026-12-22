//! The launcher's building blocks: buttons, switches, chips, the focus ring, scroll areas,
//! section headings and rows.

use super::*;

/// A switch in the brand colours; returns whether it changed.
pub(crate) fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let size = vec2(design_tokens::SIZE_SWITCH_W, design_tokens::SIZE_SWITCH_H);
    let (rect, mut response) = ui.allocate_exact_size(size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
        super::feedback_hook::report(
            ui.ctx(),
            nightjar_policy::ui_feedback_contract::Event::Toggle,
        );
    }
    // A switch with its state for screen readers; the row names it (name_for_readers).
    response
        .widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, ui.is_enabled(), *on, ""));
    let t = ui.ctx().animate_bool_responsive(response.id, *on);
    let enabled = ui.is_enabled();
    let round = rect.height() / 2.0;
    let track = if *on {
        *MOON
    } else if high_contrast() {
        *SURFACE_HIGHEST
    } else {
        shade::TINT_TRACK_FILL.get()
    };
    let track = if enabled {
        track
    } else {
        track.gamma_multiply(0.4)
    };
    let mut shapes = Vec::new();
    glass::solid(&mut shapes, ui.ctx(), rect, round, track);
    if high_contrast() {
        glass::rim(&mut shapes, ui.ctx(), rect, round, 1.5, &|_| {
            design_tokens::HC_COLOR_RIM
        });
    } else if !*on {
        // Off-state track border keeps the pill silhouette distinct over Smoked Obsidian dark panels.
        let rim = crate::theme::OUTLINE.gamma_multiply(if enabled { 0.72 } else { 0.36 });
        glass::rim(&mut shapes, ui.ctx(), rect, round, 1.25, &|_| rim);
    }
    let thumb = round - 3.0;
    let knob_x = egui::lerp(rect.left() + round..=rect.right() - round, t);
    let knob_fill = if enabled {
        knob()
    } else {
        knob().gamma_multiply(0.6)
    };
    shapes.push(egui::Shape::circle_filled(
        Pos2::new(knob_x, rect.center().y),
        thumb,
        knob_fill,
    ));
    ui.painter().extend(shapes);
    focus_ring(ui, rect, &response, round as u8);
    response
}

/// The focus language of every page: a dark gap, an amber ring and a warm halo outside the element,
/// at its own rounding. Only focus draws it (hover lifts the fill instead), and it sits outside the
/// element, so nothing resizes or moves when focus arrives.
pub(crate) fn focus_ring(ui: &Ui, rect: Rect, response: &Response, radius: u8) {
    if let Some(bounds) = focus_bounds(ui.ctx(), rect, response) {
        paint_focus_ring(ui.painter(), bounds, radius);
    }
}

/// Keep the new outline at full contrast while the gap settles. The previous
/// ring disappears immediately, so adjacent actions never both look focused.
pub(super) fn focus_bounds(ctx: &egui::Context, rect: Rect, response: &Response) -> Option<Rect> {
    let focused = response.has_focus();
    let t = spring::glide(ctx, response.id.with("focus-gap"), f32::from(focused));
    focused.then(|| rect.expand(1.5 * (1.0 - t)))
}

/// [`focus_ring`] for a spot inside a widget, such as a slider's thumb.
pub(crate) fn focus_ring_around(ui: &Ui, rect: Rect, radius: u8) {
    paint_focus_ring(ui.painter(), rect, radius);
}

pub(crate) fn paint_focus_ring(painter: &egui::Painter, rect: Rect, radius: u8) {
    let mut shapes = Vec::new();
    glass::focus(&mut shapes, painter.ctx(), rect, f32::from(radius), false);
    painter.extend(shapes);
}

/// What a tinted surface or control takes under the pointer or while held: one lift for all of them.
pub(crate) fn lift_shapes(
    out: &mut Vec<egui::Shape>,
    ctx: &egui::Context,
    rect: Rect,
    r: f32,
    hovered: bool,
    pressed: bool,
) {
    let lift = if pressed {
        shade::PRESS_FILL_LIFT.get()
    } else if super::safe_area::shows_hover(ctx, hovered) {
        shade::HOVER_FILL_LIFT.get()
    } else {
        return;
    };
    glass::solid(out, ctx, rect, r, lift);
}

/// Interpolate from rest through hover to the held tint without moving the hit box.
pub(super) fn paint_lift(
    out: &mut Vec<egui::Shape>,
    ctx: &egui::Context,
    rect: Rect,
    r: f32,
    lift: f32,
) {
    if lift <= 0.0 {
        return;
    }
    let hover = shade::HOVER_FILL_LIFT.get();
    let fill = if lift <= 1.0 {
        hover.gamma_multiply(lift)
    } else {
        hover.lerp_to_gamma(shade::PRESS_FILL_LIFT.get(), lift - 1.0)
    };
    glass::solid(out, ctx, rect, r, fill);
}

/// Whether the widget about to be added was hovered (or focused) and pressed last frame: how a
/// control picks its fill before egui knows this frame's answer.
pub(super) fn last_state(ui: &Ui) -> (bool, bool) {
    let id = ui.next_auto_id();
    ui.ctx().read_response(id).map_or((false, false), |r| {
        (r.hovered() || r.has_focus(), r.is_pointer_button_down_on())
    })
}

/// What a button is filled with, and so how it reacts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    /// The one main action: amber.
    Primary,
    /// A second choice beside it (Cancel).
    Quiet,
    /// A page action in the header (Add PC, Refresh).
    Raised,
    /// No fill until pointed at: back links, menu rows.
    Plain,
    /// A small pill (filters, section jumps).
    Chip,
    /// A chip that is the current choice.
    Selected,
    /// The top bar's destination of the page shown: raised, its icon amber.
    Current,
    /// The action that can't be taken back (Remove PC, Quit game): the one red control.
    Danger,
}

impl Tone {
    /// Fill and text colour for the state.
    pub(crate) fn colors(self, hovered: bool, pressed: bool) -> (Color32, Color32) {
        let surface = |base: Role, text: Role| (*state_fill(base, hovered, pressed), *text);
        match self {
            Tone::Primary => {
                let fill = if pressed {
                    tint(*MOON, Color32::BLACK, 0.12)
                } else if hovered {
                    tint(*MOON, Color32::WHITE, 0.16)
                } else {
                    *MOON
                };
                // The amber it is painted in is the same in every look, and so is the ink on it.
                (fill, glass::on_play())
            }
            Tone::Quiet | Tone::Current | Tone::Raised => surface(SURFACE_HIGH, ON_SURFACE),
            Tone::Chip => surface(SURFACE, ON_SURFACE),
            Tone::Plain => {
                let fill = if pressed {
                    *SURFACE_HIGHEST
                } else if hovered {
                    *SURFACE_HIGH
                } else {
                    Color32::TRANSPARENT
                };
                (
                    fill,
                    if hovered || pressed {
                        *ON_SURFACE
                    } else {
                        *ON_SURFACE_VARIANT
                    },
                )
            }
            Tone::Selected => {
                let fill = if hovered || pressed {
                    tint(*MOON_CONTAINER, *MOON, 0.14)
                } else {
                    *MOON_CONTAINER
                };
                (fill, *ON_MOON_CONTAINER)
            }
            Tone::Danger if high_contrast() => (*SURFACE_LOWEST, *ERROR),
            Tone::Danger => (
                shade::COLOR_DANGER_FILL.get(),
                shade::COLOR_ON_DANGER_FILL.get(),
            ),
        }
    }
}

/// A button's size: its height, side padding, rounding and type.
#[derive(Clone, Copy)]
pub(crate) struct Size {
    pub height: f32,
    pub pad: f32,
    pub radius: u8,
    pub font: f32,
}

impl Size {
    pub(crate) const CONTROL: Size = Size {
        height: CONTROL_HEIGHT,
        pad: 16.0,
        radius: 22,
        font: text::LABEL,
    };
    pub(crate) const CHIP: Size = Size {
        height: 34.0,
        pad: 14.0,
        radius: 17,
        font: text::LABEL,
    };
    /// iPhone Duo's section chips, a size down, so more of the one line they stand on shows.
    pub(crate) const DUO_CHIP: Size = Size {
        height: 32.0,
        pad: 11.0,
        radius: 16,
        font: text::CAPTION,
    };
}

/// A button drawn the launcher's way: solid amber for the one main action, a tinted capsule with its
/// rim for the rest, a lift on hover and press, the focus ring outside it, an optional icon before
/// the words.
/// The words are shown as given (translate them first).
pub(crate) fn button(
    ui: &mut Ui,
    icon: Option<Icon>,
    words: &str,
    tone: Tone,
    size: Size,
) -> Response {
    button_with(ui, None, icon, words, None, tone, size)
}

/// [`button`] with a count after the words, in a quieter colour (a filter chip's games). With an
/// `id` the button is that one wherever it lands in its row, so the focus stays on it when the
/// buttons before it change; without, it is known by its place.
pub(crate) fn button_with(
    ui: &mut Ui,
    id: Option<egui::Id>,
    icon: Option<Icon>,
    words: &str,
    count: Option<usize>,
    tone: Tone,
    size: Size,
) -> Response {
    button_at_least(ui, id, icon, words, count, tone, size, 0.0)
}

/// [`button_with`] at least `min_width` wide, its content in the middle: the keys of a pad line up.
#[allow(clippy::too_many_arguments)]
pub(crate) fn button_at_least(
    ui: &mut Ui,
    id: Option<egui::Id>,
    icon: Option<Icon>,
    words: &str,
    count: Option<usize>,
    tone: Tone,
    size: Size,
    min_width: f32,
) -> Response {
    let (hovered, pressed) = match id {
        Some(id) => ui.ctx().read_response(id).map_or((false, false), |r| {
            (r.hovered() || r.has_focus(), r.is_pointer_button_down_on())
        }),
        None => last_state(ui),
    };
    let enabled = ui.is_enabled();
    // A switched-off primary action (Play for a game the PC lacks) goes grey, so faded amber
    // never reads as something to press. Red the same.
    let tone = if enabled || !matches!(tone, Tone::Primary | Tone::Danger) {
        tone
    } else {
        Tone::Raised
    };
    let (fill, ink) = tone.colors(hovered && enabled, pressed && enabled);
    let galley = ui
        .painter()
        .layout_no_wrap(words.to_owned(), semibold(size.font), ink);
    let count = count.map(|n| {
        ui.painter()
            .layout_no_wrap(n.to_string(), regular(size.font), ink.gamma_multiply(0.72))
    });
    let icon_w = if icon.is_some() {
        18.0 + if words.is_empty() { 0.0 } else { 8.0 }
    } else {
        0.0
    };
    let count_w = count.as_ref().map_or(0.0, |c| 6.0 + c.size().x);
    let pad = if words.is_empty() {
        (size.height - 18.0) / 2.0
    } else {
        size.pad
    };
    let content = icon_w + galley.size().x + count_w;
    let width = (pad * 2.0 + content).max(min_width);
    let (rect, response) = match id {
        Some(id) => {
            let (_, rect) = ui.allocate_space(vec2(width, size.height));
            (rect, ui.interact(rect, id, Sense::click()))
        }
        None => ui.allocate_exact_size(vec2(width, size.height), Sense::click()),
    };
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, words));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let r = f32::from(size.radius.min(radius::CONTROL));
        let mut shapes = Vec::new();
        let ctx = ui.ctx();
        match tone {
            Tone::Primary => {
                glass::play(&mut shapes, ctx, rect, r);
                lift_shapes(
                    &mut shapes,
                    ctx,
                    rect,
                    r,
                    hovered && enabled,
                    pressed && enabled,
                );
            }
            Tone::Quiet | Tone::Raised | Tone::Current | Tone::Chip => {
                glass::control(&mut shapes, ctx, rect, r);
                lift_shapes(
                    &mut shapes,
                    ctx,
                    rect,
                    r,
                    hovered && enabled,
                    pressed && enabled,
                );
            }
            Tone::Selected => {
                if high_contrast() {
                    glass::solid(&mut shapes, ctx, rect, r, fill);
                    glass::rim(&mut shapes, ctx, rect, r, 1.5, &|_| {
                        crate::theme::obsidian_ruby::HC_RIM
                    });
                } else {
                    glass::solid(&mut shapes, ctx, rect, r, shade::TINT_SELECTED_FILL.get());
                    let hairline = shade::TINT_SELECTED_RIM_TOP.get();
                    glass::rim(&mut shapes, ctx, rect, r, 1.0, &|_| hairline);
                }
                lift_shapes(
                    &mut shapes,
                    ctx,
                    rect,
                    r,
                    hovered && enabled,
                    pressed && enabled,
                );
            }
            // No fill until pointed at.
            Tone::Plain => lift_shapes(
                &mut shapes,
                ctx,
                rect,
                r,
                hovered && enabled,
                pressed && enabled,
            ),
            Tone::Danger => {
                // Visually isolated outlined soft-danger style for Quit game / Delete / Unpair / Remove PC.
                if high_contrast() {
                    glass::solid(&mut shapes, ctx, rect, r, *SURFACE_LOWEST);
                    glass::rim(&mut shapes, ctx, rect, r, 2.0, &|_| *ERROR);
                } else {
                    glass::solid(&mut shapes, ctx, rect, r, fill);
                    let line = shade::COLOR_DANGER_LINE.get();
                    glass::rim(&mut shapes, ctx, rect, r, 1.0, &|_| line);
                }
                lift_shapes(
                    &mut shapes,
                    ctx,
                    rect,
                    r,
                    hovered && enabled,
                    pressed && enabled,
                );
            }
        }
        painter.extend(shapes);
        let mut x = rect.center().x - content / 2.0;
        if let Some(icon) = icon {
            let icon_ink = if tone == Tone::Current {
                *ACCENT_TEXT
            } else {
                ink
            };
            icons::paint(
                painter,
                icon,
                Rect::from_center_size(Pos2::new(x + 9.0, rect.center().y), Vec2::splat(18.0)),
                icon_ink,
            );
            x += icon_w;
        }
        let words_w = galley.size().x;
        painter.galley(
            Pos2::new(x, rect.center().y - galley.size().y / 2.0),
            galley,
            ink,
        );
        if let Some(count) = count {
            x += words_w + 6.0;
            painter.galley(
                Pos2::new(x, rect.center().y - count.size().y / 2.0),
                count,
                ink,
            );
        }
    }
    if let Some(bounds) = focus_bounds(ui.ctx(), rect, &response) {
        let mut shapes = Vec::new();
        glass::focus(
            &mut shapes,
            ui.ctx(),
            bounds,
            f32::from(size.radius.min(radius::CONTROL)),
            tone == Tone::Primary,
        );
        ui.painter().extend(shapes);
    }
    if response.clicked() {
        super::feedback_hook::report(
            ui.ctx(),
            nightjar_policy::ui_feedback_contract::Event::Confirm,
        );
    }
    response
}

pub(crate) fn primary_button(ui: &mut Ui, text: &str) -> Response {
    button(ui, None, tr(text), Tone::Primary, Size::CONTROL)
}

pub(crate) fn quiet_button(ui: &mut Ui, text: &str) -> Response {
    button(ui, None, tr(text), Tone::Quiet, Size::CONTROL)
}

pub(crate) fn danger_button(ui: &mut Ui, text: &str) -> Response {
    button(ui, None, tr(text), Tone::Danger, Size::CONTROL)
}

/// A dialog's frame: the panel's glass behind `add`, as wide as `add` makes it, with its margin.
/// Over a stream its menu has its own ([`crate::menu_style`]).
pub(crate) const DIALOG_MARGIN: f32 = 28.0;

/// What the page under a dialog is dimmed by.
pub(crate) const DIALOG_SCRIM: Color32 = Color32::from_rgba_premultiplied(0, 0, 0, 150);

/// A dialog: centred on a dimmed page, on the panel's glass. Everything that interrupts the page
/// comes through here, so they are one surface. On the live tier the page under the bar and the
/// dim is blurred too (`glass::page_behind`); elsewhere, and over a stream, the dim is all there is.
pub(crate) fn modal(ctx: &egui::Context, name: &str, add: impl FnOnce(&mut Ui)) {
    let id = egui::Id::unique(name);
    let mut dialog = egui::Modal::new(id);
    if super::safe_area::duo(ctx).is_some() {
        // Where it was drawn last, for its size; a dialog's first pass is not shown.
        let size = ctx
            .memory(|m| m.area_rect(id))
            .map_or(Vec2::ZERO, |r| r.size());
        let middle =
            super::safe_area::duo_dialog_room(ctx, size).center() - ctx.content_rect().center();
        dialog =
            dialog.area(egui::Modal::default_area(id).anchor(egui::Align2::CENTER_CENTER, middle));
    }
    dialog
        .frame(egui::Frame::new().inner_margin(egui::Margin::same(DIALOG_MARGIN as i8)))
        .backdrop_color(DIALOG_SCRIM)
        .show(ctx, |ui| {
            glass::page_behind(ui.ctx(), ui.opacity());
            glass_behind(
                ui,
                glass::Material::Panel,
                design_tokens::RADIUS_PANEL,
                DIALOG_MARGIN,
                add,
            )
        });
}

/// Makes a dialog `width` wide. iPhone Duo's outer screen is narrower than most dialogs: there one
/// is as wide as the screen leaves room for, so its text and its buttons stay on it.
pub(crate) fn dialog_width(ui: &mut Ui, width: f32) {
    let width = if super::safe_area::duo(ui.ctx()).is_some() {
        width.min(ui.ctx().content_rect().width() - 2.0 * (DIALOG_MARGIN + space::M))
    } else {
        width
    };
    ui.set_width(width);
}

/// Draws `add` with a glass `material` under it, sized to what it drew, `margin` around that.
pub(crate) fn glass_behind<R>(
    ui: &mut Ui,
    material: glass::Material,
    radius: f32,
    margin: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let place = ui.painter().add(egui::Shape::Noop);
    let inner = add(ui);
    let mut out = Vec::new();
    glass::surface(
        &mut out,
        ui.ctx(),
        ui.min_rect().expand(margin),
        radius,
        material,
    );
    ui.painter().set(place, egui::Shape::Vec(out));
    inner
}

/// The size of a PIN's slot and the gap between slots.
const PIN_SLOT: Vec2 = vec2(64.0, 76.0);
const PIN_SLOT_GAP: f32 = 12.0;

/// A PIN's slots: `digits` so far (a dot for each while `hidden`), the next one focused, narrower
/// when eight must fit. A screen reader hears the count, never a digit of a hidden PIN.
pub(crate) fn pin_slots(
    ui: &mut Ui,
    digits: &[char],
    count: usize,
    hidden: bool,
    tallest: f32,
    said: &str,
) {
    let room = ui.available_width();
    let gaps = PIN_SLOT_GAP * (count.max(1) - 1) as f32;
    let width = PIN_SLOT.x.min((room - gaps) / count.max(1) as f32);
    let scale = width / PIN_SLOT.x;
    let size = vec2(width, (PIN_SLOT.y * scale.max(0.75)).min(tallest));
    let (row, response) = ui.allocate_exact_size(vec2(room, size.y), Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, said));
    let left = row.center().x - (width * count as f32 + gaps) / 2.0;
    let r = 20.0 * scale;
    let mut out = Vec::new();
    let ctx = ui.ctx();
    for n in 0..count {
        let slot = Rect::from_min_size(
            Pos2::new(left + n as f32 * (width + PIN_SLOT_GAP), row.top()),
            size,
        );
        if n == digits.len() {
            glass::focus(&mut out, ctx, slot, r, false);
        }
        glass::control(&mut out, ctx, slot, r);
        match digits.get(n) {
            Some(_) if hidden => out.push(egui::Shape::circle_filled(
                slot.center(),
                8.0 * scale,
                *ON_SURFACE,
            )),
            Some(digit) => {
                let galley = ui.painter().layout_no_wrap(
                    digit.to_string(),
                    semibold(36.0 * scale),
                    *ON_SURFACE,
                );
                out.push(egui::Shape::galley(
                    slot.center() - galley.size() / 2.0,
                    galley,
                    *ON_SURFACE,
                ));
            }
            None => {}
        }
    }
    ui.painter().extend(out);
}

/// A key of a PIN's pad: a tinted capsule, an icon or a digit in its middle, known to a screen
/// reader by `said`.
pub(crate) fn pin_key(
    ui: &mut Ui,
    icon: Option<Icon>,
    words: &str,
    said: &str,
    tone: Tone,
    size: Vec2,
) -> Response {
    let radius = (size.y / 2.0) as u8;
    let look = Size {
        height: size.y,
        pad: 0.0,
        radius,
        font: 24.0,
    };
    let response = button_at_least(ui, None, icon, words, None, tone, look, size.x);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), said));
    response
}

/// A small keyboard on screen, for a controller where the system shows none: digits, letters with
/// a one-time Shift, `.`, `:`, `-` and Space, and Delete for the last character. Each key types
/// into `text`, up to `limit` characters. Returns the first key, to take the focus.
pub(super) fn text_pad(ui: &mut Ui, text: &mut String, limit: Option<usize>) -> Response {
    const ROWS: [&str; 4] = ["1234567890", "qwertyuiop", "asdfghjkl:", "zxcvbnm.-"];
    let (key, gap) = (vec2(36.0, 40.0), 4.0);
    let shift_id = Id::unique("text-pad-shift");
    let mut shift = ui.data(|d| d.get_temp::<bool>(shift_id)).unwrap_or(false);
    let room = limit.is_none_or(|most| text.chars().count() < most);
    let mut first = None;
    let mut typed = None;
    let mut erase = false;
    let indent = ((ui.available_width() - key.x * 10.0 - gap * 9.0) / 2.0).max(0.0);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = vec2(gap, gap);
        for (n, row) in ROWS.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.add_space(indent);
                if n == 3 {
                    let r = pin_key(
                        ui,
                        None,
                        "Aa",
                        tr("Shift"),
                        if shift { Tone::Selected } else { Tone::Quiet },
                        key,
                    );
                    if r.clicked() {
                        shift = !shift;
                    }
                }
                for c in row.chars() {
                    let c = if shift { c.to_ascii_uppercase() } else { c };
                    let word = c.to_string();
                    let r = pin_key(ui, None, &word, &word, Tone::Quiet, key);
                    if r.clicked() {
                        typed = Some(c);
                    }
                    first.get_or_insert(r);
                }
            });
        }
        ui.horizontal(|ui| {
            ui.add_space(indent);
            let space = pin_key(
                ui,
                None,
                tr("Space"),
                tr("Space"),
                Tone::Quiet,
                vec2(key.x * 5.0 + gap * 4.0, key.y),
            );
            if space.clicked() {
                typed = Some(' ');
            }
            if pin_key(ui, None, "+", "+", Tone::Quiet, key).clicked() {
                typed = Some('+');
            }
            let said = tr("Delete");
            if pin_key(
                ui,
                Some(Icon::Backspace),
                "",
                said,
                Tone::Quiet,
                vec2(key.x * 2.0 + gap, key.y),
            )
            .on_hover_text(said)
            .clicked()
            {
                erase = true;
            }
        });
    });
    if let Some(c) = typed.filter(|_| room) {
        text.push(c);
        // Shift holds for one letter, as on a phone.
        if c.is_ascii_alphabetic() {
            shift = false;
        }
    }
    if erase {
        text.pop();
    }
    ui.data_mut(|d| d.insert_temp(shift_id, shift));
    first.expect("the pad has keys")
}

/// A round icon button in a corner of a surface (a sheet's close): `rect` is its place.
pub(crate) fn round_button(ui: &mut Ui, rect: Rect, icon: Icon, said: &str) -> Response {
    round_button_working(ui, rect, icon, said, false)
}

/// [`round_button`] with a spinner for its icon while what it does is `working`.
pub(crate) fn round_button_working(
    ui: &mut Ui,
    rect: Rect,
    icon: Icon,
    said: &str,
    working: bool,
) -> Response {
    const SPIN: f32 = 9.0;
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let response = pin_key(
        &mut child,
        (!working).then_some(icon),
        "",
        said,
        Tone::Quiet,
        rect.size(),
    )
    .on_hover_text(said);
    if working {
        let spin = Rect::from_center_size(rect.center(), Vec2::splat(SPIN * 2.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(spin), |ui| {
            spinner(ui, SPIN)
        });
    }
    response
}

pub(super) fn text_button(ui: &mut Ui, text: &str) -> Response {
    button(
        ui,
        None,
        tr(text),
        Tone::Plain,
        Size {
            height: 36.0,
            pad: 12.0,
            ..Size::CONTROL
        },
    )
}

/// A link in running text (How to connect): ruby text accent, underlined while pointed at.
pub(super) fn link_button(ui: &mut Ui, text: &str) -> Response {
    let words = RichText::new(tr(text))
        .color(ACCENT_TEXT)
        .font(semibold(text::LABEL));
    let hovered = last_state(ui).0;
    let button = egui::Button::new(if hovered { words.underline() } else { words })
        .frame(false)
        .min_size(vec2(0.0, 32.0));
    let response = ui
        .add(button)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    focus_ring(ui, response.rect, &response, radius::CONTROL);
    response
}

/// How to connect: the pairing guide Android's help opens, wherever PCs are still to find.
pub(super) fn how_to_connect(ui: &mut Ui, commands: &mut Vec<Command>) -> Response {
    let help = link_button(ui, "How to connect");
    if help.clicked() {
        commands.push(Command::OpenGuide("pairing.md"));
    }
    help
}

/// A spinning arc. With reduced motion (egui's animation time is 0) the arc stands still and
/// nothing asks for the next frame.
pub(super) fn spinner(ui: &mut Ui, radius: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(radius * 2.0), Sense::hover());
    let still = ui.style().animation_time <= 0.0;
    let t = if still {
        0.0
    } else {
        ui.input(|i| i.time) as f32
    };
    let center = rect.center();
    let start = t * 4.0;
    let points: Vec<Pos2> = (0..=24)
        .map(|i| {
            let a = start + i as f32 / 24.0 * std::f32::consts::PI * 1.4;
            center + radius * 0.8 * vec2(a.cos(), a.sin())
        })
        .collect();
    let ring = if high_contrast() { *ACCENT_TEXT } else { *MOON };
    ui.painter()
        .add(egui::Shape::line(points, Stroke::new(2.5, ring)));
    if !still {
        ui.ctx().request_repaint();
    }
}

/// What a page's scroll position does this frame.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToTop {
    No,
    Glide,
    Now,
}

/// A page that scrolls whole: the area is the window, so what it holds passes beneath the chrome and
/// runs out at the window's edges, and the wheel works anywhere on it. Only the words and covers keep
/// the margin. Returns how far it has scrolled.
pub(super) fn page_scroll(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug + Copy,
    to_top: ToTop,
    add: impl FnOnce(&mut Ui),
) -> f32 {
    let top = chrome::page_top(ui.ctx());
    page_scroll_from(ui, id, to_top, top, add)
}

/// [`page_scroll`] for a page whose head starts `top` down, with no chrome to clear.
pub(crate) fn page_scroll_from(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug + Copy,
    to_top: ToTop,
    top: f32,
    add: impl FnOnce(&mut Ui),
) -> f32 {
    let full = ui.ctx().content_rect();
    let (left, right) = chrome::page_margins(ui.ctx(), full.width());
    ui.scope_builder(egui::UiBuilder::new().max_rect(full), |ui| {
        let mut area = egui::ScrollArea::vertical().id_salt(id).auto_shrink(false);
        if to_top == ToTop::Now {
            area = area.vertical_scroll_offset(0.0);
        }
        // iPhone Duo: the bar only shows how far the page is, beside the rail rather than in the strip
        // outside it, where a thumb aiming at the rail dragged the page instead. The page itself
        // scrolls under the finger.
        let bar_margin = ui.spacing().scroll.bar_outer_margin;
        if super::safe_area::duo(ui.ctx()).is_some() {
            area = area.scroll_source(egui::scroll_area::ScrollSource {
                scroll_bar: false,
                ..Default::default()
            });
            ui.spacing_mut().scroll.bar_outer_margin =
                super::safe_area::page_bar_margin(ui.ctx(), right);
        }
        let list = area.show(ui, |ui| {
            ui.spacing_mut().scroll.bar_outer_margin = bar_margin;
            crate::gui::follow_focus_under(ui, id, top);
            let page = ui.available_rect_before_wrap();
            if to_top == ToTop::Glide {
                ui.scroll_to_rect(
                    Rect::from_min_size(page.min, Vec2::splat(1.0)),
                    Some(Align::TOP),
                );
            }
            let inside = Rect::from_min_max(
                Pos2::new(page.left() + left, page.top()),
                Pos2::new(page.right() - right, page.bottom()),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(inside), |ui| {
                ui.add_space(top);
                // Replace the outgoing page immediately, including revoked Work content.
                // Only the incoming page settles. Hit targets stay at their final positions.
                let arrival = Id::unique("route-arrival");
                if let Some(start) = ui.ctx().data(|d| d.get_temp::<f64>(arrival)) {
                    let t = ((ui.input(|i| i.time) - start) / f64::from(spring::GLIDE_SECONDS))
                        .clamp(0.0, 1.0) as f32;
                    if t < 1.0 && spring::motion(ui.ctx()) && !high_contrast() {
                        ui.multiply_opacity(1.0 - 0.18 * (1.0 - t).powi(3));
                        ui.ctx().request_repaint();
                    } else {
                        ui.ctx().data_mut(|d| d.remove::<f64>(arrival));
                    }
                }
                add(ui);
                flush_group_run(ui.ctx());
                // Room past the last row for the screen's bottom safe area too (a TV's overscan, a
                // home indicator), so the page scrolls its last focus clear of it.
                ui.add_space(
                    space::XXL
                        + safe_area::safe_area(ui.ctx()).bottom
                        + chrome::home_footer_height(ui.ctx()),
                );
            });
        });
        ui.spacing_mut().scroll.bar_outer_margin = bar_margin;
        scroll_bottom_fade(ui, &list, crate::theme::shade::TINT_FADE.get());
        list.state.clamped_offset().y
    })
    .inner
}

/// Room for the caret at a field's start: a hint begins after it, so the caret of an empty field
/// never covers its first letter ("|P address or name").
const CARET_ROOM: f32 = 4.0;

/// A field's hint in `font` (the field's own), clear of the caret, in the colour fields give hints.
pub(super) fn hint(text: &str, font: egui::FontId) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        text,
        CARET_ROOM,
        egui::TextFormat::simple(font, Color32::PLACEHOLDER),
    );
    job
}

/// A button without a persistent box. Its hit area stays at least a touch target.
pub(super) fn quiet_icon(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    glyph: Icon,
    label: &str,
    enabled: bool,
) -> Response {
    contextual_icon(ui, rect, id, glyph, label, enabled, true)
}

/// A contextual action remains in the tab order and accessibility tree while
/// its parent is at rest. Pointer, touch and keyboard always reveal the target.
pub(super) fn contextual_icon(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    glyph: Icon,
    label: &str,
    enabled: bool,
    active: bool,
) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui
        .interact(rect, id, sense)
        .on_hover_text(label)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if response.hovered() || response.has_focus() {
        ui.painter()
            .rect_filled(rect, radius::CONTROL, *SURFACE_HIGH);
    } else if !active && !super::safe_area::is_touch_device(ui.ctx()) {
        return response;
    }
    let ink = if enabled { *ON_SURFACE } else { *OUTLINE };
    icons::paint(
        ui.painter(),
        glyph,
        Rect::from_center_size(rect.center(), Vec2::splat(21.0)),
        ink,
    );
    focus_ring(ui, rect, &response, radius::CONTROL);
    response
}

/// A column of rows `width` wide in a page that scrolls whole.
pub(crate) fn column(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui)) {
    ui.vertical(|ui| {
        ui.set_max_width(width.min(ui.available_width()));
        add(ui);
        flush_group_run(ui.ctx());
    });
}

/// Shades the edge of a scroll area that has more beyond it into `fill` (what it sits on), so a
/// row cut there reads as "more" and not as broken. Over the rows only, not the scroll bar.
pub(super) fn scroll_fades<R>(
    ui: &Ui,
    list: &egui::scroll_area::ScrollAreaOutput<R>,
    fill: Color32,
) {
    let scroll = ui.spacing().scroll;
    let view = list.inner_rect;
    let view = Rect::from_min_max(
        view.min,
        Pos2::new(
            view.right() - scroll.bar_width - scroll.bar_outer_margin,
            view.bottom(),
        ),
    );
    let offset = list.state.clamped_offset().y;
    if offset > 0.5 {
        let rect = Rect::from_min_size(view.min, vec2(view.width(), space::XL));
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(rect.left_top(), fill);
        mesh.colored_vertex(rect.right_top(), fill);
        mesh.colored_vertex(rect.left_bottom(), Color32::TRANSPARENT);
        mesh.colored_vertex(rect.right_bottom(), Color32::TRANSPARENT);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(1, 3, 2);
        ui.painter().add(mesh);
    }
    scroll_bottom_fade(ui, list, fill);
}

/// Shades only the bottom edge of a scroll area when more content lies below `list.inner_rect`.
pub(super) fn scroll_bottom_fade<R>(
    ui: &Ui,
    list: &egui::scroll_area::ScrollAreaOutput<R>,
    fill: Color32,
) {
    let scroll = ui.spacing().scroll;
    let view = list.inner_rect;
    let view = Rect::from_min_max(
        view.min,
        Pos2::new(
            view.right() - scroll.bar_width - scroll.bar_outer_margin,
            view.bottom(),
        ),
    );
    let offset = list.state.clamped_offset().y;
    let hidden = list.content_size.y - list.inner_rect.height();
    if offset < hidden - 0.5 {
        let rect = Rect::from_min_max(Pos2::new(view.left(), view.bottom() - space::XL), view.max);
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(rect.left_top(), Color32::TRANSPARENT);
        mesh.colored_vertex(rect.right_top(), Color32::TRANSPARENT);
        mesh.colored_vertex(rect.left_bottom(), fill);
        mesh.colored_vertex(rect.right_bottom(), fill);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(1, 3, 2);
        ui.painter().add(mesh);
    }
}

/// Dissolves the right end of a line that scrolls sideways into the screen's backdrop, while the
/// line has more beyond it.
pub(super) fn scroll_right_fade<R>(ui: &Ui, line: &egui::scroll_area::ScrollAreaOutput<R>) {
    scroll_right_fade_into(ui, line, |rect| {
        super::glass::dissolve_right(ui.ctx(), rect)
    });
}

/// [`scroll_right_fade`] into the backdrop `dissolve` draws.
pub(super) fn scroll_right_fade_into<R>(
    ui: &Ui,
    line: &egui::scroll_area::ScrollAreaOutput<R>,
    dissolve: impl FnOnce(Rect) -> Vec<egui::Shape>,
) {
    // The area is as tall as the page; the line itself only as its content.
    let view = Rect::from_min_size(
        line.inner_rect.min,
        vec2(line.inner_rect.width(), line.content_size.y),
    );
    let hidden = line.content_size.x - view.width();
    if line.state.clamped_offset().x < hidden - 0.5 {
        let rect = Rect::from_min_max(
            Pos2::new(view.right() - 2.0 * space::XL, view.top()),
            view.max,
        );
        ui.painter().extend(dissolve(rect));
    }
}

pub(crate) fn section(ui: &mut Ui, title: &str) {
    section_at(ui, title, &mut None);
}

/// A section heading, white as every label (amber is the action's); scrolls itself to the top when `jump` names it (a section chip was used).
pub(super) fn section_at(ui: &mut Ui, title: &str, jump: &mut Option<&'static str>) {
    let below = chrome::page_top(ui.ctx());
    section_below(ui, title, jump, below);
}

/// [`section_at`] for a page that keeps `below` of the window's top over its rows (the chrome, and
/// what the page pins under it): a jump lands the heading there.
pub(super) fn section_below(ui: &mut Ui, title: &str, jump: &mut Option<&'static str>, below: f32) {
    ui.add_space(space::M);
    if jump.is_some_and(|j| j == title) {
        // It lands below the chrome, not beneath it.
        let at = ui.cursor().top() - below;
        ui.scroll_to_rect(
            Rect::from_min_size(Pos2::new(ui.cursor().left(), at), Vec2::splat(1.0)),
            Some(Align::TOP),
        );
        *jump = None;
    }
    ui.label(
        RichText::new(tr(title))
            .font(semibold(text::SECTION))
            .color(ON_SURFACE),
    );
    ui.add_space(space::XS);
}

/// Opaque cards and grouped rows stay the same color on every page (crisp white in Day mode).
pub(super) fn group_fill() -> Color32 {
    if !high_contrast() && look() == Look::Day {
        *SURFACE_LOWEST
    } else {
        *SURFACE
    }
}

pub(super) fn rows_fill() -> Color32 {
    if !high_contrast() && look() == Look::Day {
        *SURFACE_LOWEST
    } else {
        *SURFACE_LOW
    }
}

/// The run of rows being drawn: rows that follow each other share one rounded group, with a
/// separator between them, whichever page or scope draws them. Its background mesh and tint note
/// are deferred until the run ends ([`flush_group_run`]) so a K-row group builds its geometry once
/// instead of K times.
#[derive(Clone, Copy)]
struct RowRun {
    pass: u64,
    layer: egui::LayerId,
    clip_rect: Rect,
    background: egui::layers::ShapeIdx,
    top: f32,
    bottom: f32,
    left: f32,
    right: f32,
}

fn row_run_id() -> egui::Id {
    egui::Id::unique("settings-row-run")
}

fn paint_row_run(ctx: &egui::Context, run: RowRun) {
    let group = Rect::from_min_max(
        Pos2::new(run.left, run.top),
        Pos2::new(run.right, run.bottom),
    );
    let mut shapes = Vec::new();
    glass::group(
        &mut shapes,
        ctx,
        group,
        f32::from(radius::PANEL),
        rows_fill(),
    );
    ctx.layer_painter(run.layer)
        .with_clip_rect(run.clip_rect)
        .set(run.background, egui::Shape::Vec(shapes));
}

/// Paints any pending [`group_row`] card background for the current pass and clears the active run.
pub(crate) fn flush_group_run(ctx: &egui::Context) {
    let id = row_run_id();
    let pass = ctx.cumulative_pass_nr();
    let pending = ctx.data_mut(|d| {
        let current = d.get_temp::<RowRun>(id)?;
        d.remove::<RowRun>(id);
        (current.pass == pass).then_some(current)
    });
    if let Some(run) = pending {
        paint_row_run(ctx, run);
    }
}

/// Tightened height for single-line settings and PC details rows (36 px inner + 2×6 px padding).
pub(crate) const GROUP_ROW_H: f32 = 48.0;

/// A settings row's inner margin, across and down. On an Apple TV every control is reached by
/// focus, and its ring stands 6 out from the control (gap and ring): the row leaves it clear of the
/// row's edges and the lines between rows, as a pointer's hover needs no room.
const ROW_MARGIN: (i8, i8) = if cfg!(target_os = "tvos") {
    (28, 12)
} else {
    (16, 6)
};

/// One row of a settings group, as wide as the column up to [`SETTINGS_W`]. A row placed right
/// after another joins its group. `add` draws what the row holds, inside its margins.
pub(crate) fn group_row(ui: &mut Ui, add: impl FnOnce(&mut Ui)) -> Rect {
    let run_id = row_run_id();
    let ctx = ui.ctx();
    let pass = ctx.cumulative_pass_nr();
    let hook_id = egui::Id::unique("settings-row-run-end-pass");
    if !ctx.data(|d| d.get_temp::<bool>(hook_id)).unwrap_or(false) {
        ctx.data_mut(|d| d.insert_temp(hook_id, true));
        ctx.on_end_pass(
            "nightjar-group-row-flush",
            std::sync::Arc::new(|ui: &mut Ui| flush_group_run(ui.ctx())),
        );
    }
    let gap = ui.spacing().item_spacing.y;
    let width = ui.available_width().min(SETTINGS_W);
    let (left, top) = (ui.cursor().left(), ui.cursor().top());
    let prev = ui
        .data(|d| d.get_temp::<RowRun>(run_id))
        .filter(|run| run.pass == pass);
    let earlier = prev.filter(|run| {
        run.layer == ui.layer_id()
            && (run.bottom + gap - top).abs() < 0.5
            && (run.left - left).abs() < 0.5
            && (run.right - (left + width)).abs() < 0.5
    });
    if earlier.is_none()
        && let Some(finished) = prev
    {
        paint_row_run(ctx, finished);
    }
    // Not this `ui`'s painter: a switched-off row would fade the whole group with it.
    let clip_rect = ui.clip_rect();
    let painter = ctx.layer_painter(ui.layer_id()).with_clip_rect(clip_rect);
    let run = match earlier {
        Some(run) => {
            ui.add_space(-gap);
            let line = Rect::from_min_max(
                Pos2::new(run.left + f32::from(ROW_MARGIN.0) + 2.0, run.bottom - 0.5),
                Pos2::new(run.right, run.bottom + 0.5),
            );
            painter.rect_filled(line, CornerRadius::ZERO, shade::TINT_SEPARATOR.get());
            run
        }
        None => RowRun {
            pass,
            layer: ui.layer_id(),
            clip_rect,
            background: painter.add(egui::Shape::Noop),
            top,
            bottom: top,
            left,
            right: left + width,
        },
    };
    let rect = Frame::new()
        // iPhone Duo: room between the controls of two rows for a fingertip.
        .inner_margin(Margin::symmetric(
            ROW_MARGIN.0,
            if super::safe_area::duo(ui.ctx()).is_some() {
                12
            } else {
                ROW_MARGIN.1
            },
        ))
        .show(ui, |ui| {
            // The frame's margin comes on top of the width set inside it.
            ui.set_width(width - 2.0 * f32::from(ROW_MARGIN.0));
            ui.set_min_height(36.0);
            add(ui);
        })
        .response
        .rect;
    let run = RowRun {
        bottom: rect.bottom(),
        ..run
    };
    ui.data_mut(|d| d.insert_temp(run_id, run));
    rect
}

/// A list choice in a row: egui's combo box as a tinted capsule with a chevron, in the focus
/// language of every other control. What it opens is egui's own list, in the launcher's style.
pub struct Combo<'a>(egui::ComboBox<'a>);

impl<'a> Combo<'a> {
    pub fn from_id_salt(id: impl egui::AsIdSalt) -> Self {
        Self(
            egui::ComboBox::from_id_salt(id).icon(|ui, rect, visuals, _open| {
                let at = Rect::from_center_size(rect.center(), Vec2::splat(16.0));
                icons::paint(ui.painter(), Icon::Down, at, visuals.fg_stroke.color);
            }),
        )
    }

    pub fn selected_text(self, text: impl egui::IntoAtoms<'a>) -> Self {
        Self(self.0.selected_text(text))
    }

    pub fn height(self, height: f32) -> Self {
        Self(self.0.height(height))
    }

    pub fn width(self, width: f32) -> Self {
        Self(self.0.width(width))
    }

    pub fn show_ui<R>(
        self,
        ui: &mut Ui,
        add: impl FnOnce(&mut Ui) -> R,
    ) -> egui::InnerResponse<Option<R>> {
        let under = ui.painter().add(egui::Shape::Noop);
        // The id egui will give the list's first option, read before it is drawn so a controller
        // or the keyboard can land on it the moment the list opens (`combo_focus`).
        let mut first_option = None;
        let shown = ui.scope(|ui| {
            ui.spacing_mut().interact_size.y = COMBO_HEIGHT;
            let widgets = &mut ui.visuals_mut().widgets;
            for look in [
                &mut widgets.inactive,
                &mut widgets.hovered,
                &mut widgets.active,
                &mut widgets.open,
            ] {
                look.weak_bg_fill = Color32::TRANSPARENT;
                look.bg_stroke = Stroke::NONE;
            }
            // A list taller than the screen (Resolution on a TV at 200 %) scrolls to the entry the
            // arrow keys or a controller moved to, as the pages and menus do.
            self.0.show_ui(ui, |ui| {
                first_option = Some(ui.next_auto_id());
                // egui treats Left in a menu as "return to the parent menu". A combo has
                // no parent menu. Keep the option focused while the list is still open.
                if ui.input(|i| i.key_pressed(Key::ArrowLeft)) {
                    ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
                }
                crate::gui::follow_focus_under(ui, "combo-list", 0.0);
                let contents = add(ui);
                // Space also picks an option. Close only when it was pressed inside the list,
                // so Space on the button can still open it.
                if ui.input(|i| i.key_pressed(Key::Space))
                    && let Some(id) = ui.memory(|m| m.focused())
                    && ui
                        .ctx()
                        .read_response(id)
                        .is_some_and(|r| r.layer_id == ui.layer_id() && r.clicked())
                {
                    ui.close();
                }
                contents
            })
        });
        let response = &shown.inner.response;
        combo_focus(ui, response, first_option);
        if super::safe_area::duo(ui.ctx()).is_some()
            && ui.layer_id().order == egui::Order::Background
            && egui::ComboBox::is_open(ui.ctx(), response.id)
        {
            // iPhone Duo: a tap beside the open list only closes it. Over the page and under the list,
            // this takes the tap that would also have worked the control it landed on.
            let screen = ui.ctx().content_rect();
            egui::Area::new(response.id.with("list-shield"))
                .order(egui::Order::Middle)
                .fixed_pos(screen.min)
                .show(ui.ctx(), |ui| {
                    ui.allocate_exact_size(screen.size(), Sense::click());
                });
        }
        let (rect, round) = (response.rect, response.rect.height() / 2.0);
        let mut shapes = Vec::new();
        glass::control(&mut shapes, ui.ctx(), rect, round);
        let lifted = response.hovered() || response.has_focus();
        lift_shapes(
            &mut shapes,
            ui.ctx(),
            rect,
            round,
            lifted && ui.is_enabled(),
            response.is_pointer_button_down_on(),
        );
        ui.painter().set(under, egui::Shape::Vec(shapes));
        focus_ring(ui, rect, response, round as u8);
        shown.inner
    }
}

/// egui leaves focus on the combo button when its list opens, so a controller or the keyboard has
/// to press Down once before the first option is highlighted, as if an empty option sat above it.
/// When the list opens from a key press (not a pointer click), move focus onto its first option at
/// once. On Escape or acceptance, return to the button before the focused option disappears.
fn combo_focus(ui: &Ui, button: &Response, first_option: Option<egui::Id>) {
    let open = egui::ComboBox::is_open(ui.ctx(), button.id);
    let was_open = ui.data_mut(|d| {
        let key = button.id.with("combo-was-open");
        let was = d.get_temp::<bool>(key).unwrap_or(false);
        d.insert_temp(key, open);
        was
    });
    let Some(first) = first_option else { return };
    let by_key = ui.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Space));
    if open && !was_open && by_key {
        ui.ctx().memory_mut(|m| m.request_focus(first));
        ui.ctx().request_repaint();
    } else if was_open && (by_key || ui.input(|i| {
        i.key_pressed(Key::Escape)
            || i.events.iter().any(|e| matches!(e, egui::Event::AccessKitActionRequest(r) if r.action == egui::accesskit::Action::Click))
    })) {
        // Escape clears egui focus. Enter and a screen reader's click close the popup after
        // the page draws. Return to this control so the next D-pad press carries on here.
        button.request_focus();
        ui.ctx().request_repaint();
    }
}

pub(super) const COMBO_HEIGHT: f32 = 36.0;

/// Buttons side by side, which go on in a second line where iPhone Duo's closed screen has no room.
pub(super) fn button_line<R>(
    ui: &mut Ui,
    add: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<R> {
    if super::safe_area::duo_narrow(ui.ctx()) {
        ui.horizontal_wrapped(add)
    } else {
        ui.horizontal(add)
    }
}

/// Whether a row's control, as wide as it was drawn last, has room beside `label` alone.
fn fits_beside(ui: &Ui, label: &str) -> bool {
    let control = ui
        .data(|d| d.get_temp::<f32>(Id::unique(("row-control-width", label))))
        .unwrap_or(0.0);
    let words = ui
        .painter()
        .layout_no_wrap(tr(label).to_owned(), semibold(text::BODY), *ON_SURFACE)
        .size()
        .x;
    words + control + 3.0 * space::L <= ui.available_width()
}

/// A settings row: label and description on the left, the control on the right.
/// Every row takes the settings column's width at most, so rows line up on every page.
pub(crate) fn row(
    ui: &mut Ui,
    label: &str,
    description: &str,
    control: impl FnOnce(&mut Ui) -> Response,
) -> Response {
    let mut out = None;
    let under = super::safe_area::duo_narrow(ui.ctx())
        && (!description.is_empty() || !fits_beside(ui, label));
    let room = Id::unique(("row-control-width", label));
    group_row(ui, |ui| {
        if under {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(tr(label))
                        .font(semibold(text::BODY))
                        .color(ON_SURFACE),
                );
                if !description.is_empty() {
                    ui.label(
                        RichText::new(tr(description))
                            .font(regular(text::CAPTION))
                            .color(ON_SURFACE_VARIANT),
                    );
                }
                ui.add_space(space::XS);
                let held = ui.horizontal(|ui| {
                    let response = control(ui);
                    name_for_readers(ui, &response, label, description);
                    out = Some(response);
                });
                ui.data_mut(|d| d.insert_temp(room, held.response.rect.width()));
            });
            return;
        }
        ui.horizontal(|ui| {
            let control_width = 240.0;
            if description.is_empty() {
                // A label alone stands in the middle of the row, beside its control.
                ui.set_min_height(36.0);
                ui.label(
                    RichText::new(tr(label))
                        .font(semibold(text::BODY))
                        .color(ON_SURFACE),
                );
            } else {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.set_width((ui.available_width() - control_width - 16.0).max(200.0));
                    ui.label(
                        RichText::new(tr(label))
                            .font(semibold(text::BODY))
                            .color(ON_SURFACE),
                    );
                    ui.label(
                        RichText::new(tr(description))
                            .font(regular(text::CAPTION))
                            .color(ON_SURFACE_VARIANT),
                    );
                });
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let response = control(ui);
                name_for_readers(ui, &response, label, description);
                if super::safe_area::duo_narrow(ui.ctx()) {
                    ui.data_mut(|d| d.insert_temp(room, response.rect.width()));
                }
                out = Some(response);
            });
        });
    });
    out.expect("control drawn")
}

/// A row's switch, list or slider has no text of its own: a screen reader says the row's label for
/// it, and its description, as Android's preferences read their title and summary.
pub(crate) fn name_for_readers(ui: &Ui, response: &Response, label: &str, description: &str) {
    ui.ctx().accesskit_node_builder(response.id, |node| {
        if node.role() != egui::Role::Label
            && node.label().is_none_or(|l| l.trim().is_empty())
            && node.labelled_by().is_empty()
        {
            node.set_label(tr(label));
        }
        if node.description().is_none() {
            node.set_description(tr(description));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_row_builds_background_and_tint_once_per_contiguous_run() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut group1 = Rect::NOTHING;
        let mut group2 = Rect::NOTHING;
        let mut tinted_in_pass = Vec::new();
        let mut output = ctx.run_ui(input, |ui| {
            column(ui, SETTINGS_W, |ui| {
                let a = group_row(ui, |ui| {
                    ui.label("a");
                });
                let _b = group_row(ui, |ui| {
                    ui.label("b");
                });
                let c = group_row(ui, |ui| {
                    ui.label("c");
                });
                group1 = Rect::from_min_max(
                    Pos2::new(a.left(), a.top()),
                    Pos2::new(a.right(), c.bottom()),
                );
                ui.add_space(24.0);
                let d = group_row(ui, |ui| {
                    ui.label("d");
                });
                let e = group_row(ui, |ui| {
                    ui.label("e");
                });
                group2 = Rect::from_min_max(
                    Pos2::new(d.left(), d.top()),
                    Pos2::new(d.right(), e.bottom()),
                );
            });
            // column() flushed the final run before the pass ended, so ambient/tinted sees both cards.
            tinted_in_pass = glass::tinted(ui.ctx());
        });
        output.textures_delta.clear();
        assert_eq!(
            tinted_in_pass.len(),
            2,
            "expected 1 tint per contiguous group (2 total), got {tinted_in_pass:?}"
        );
        assert!(
            (tinted_in_pass[0].top() - group1.top()).abs() < 0.5
                && (tinted_in_pass[0].bottom() - group1.bottom()).abs() < 0.5
        );
        assert!(
            (tinted_in_pass[1].top() - group2.top()).abs() < 0.5
                && (tinted_in_pass[1].bottom() - group2.bottom()).abs() < 0.5
        );

        // Standalone group_row outside column/page_scroll still flushes via on_end_pass.
        let bare_ctx = egui::Context::default();
        let bare_input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };
        let mut bare_out = bare_ctx.run_ui(bare_input, |ui| {
            group_row(ui, |ui| {
                ui.label("solo");
            });
        });
        bare_out.textures_delta.clear();
        let has_mesh = bare_out.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Mesh(_) => true,
            egui::Shape::Vec(v) => v.iter().any(|inner| matches!(inner, egui::Shape::Mesh(_))),
            _ => false,
        });
        assert!(
            has_mesh,
            "standalone group_row background must be flushed at end of pass"
        );
    }

    #[test]
    fn a_tap_beside_an_open_list_only_closes_it_on_a_duo() {
        use super::super::safe_area::{Duo, MobileContext, set_mobile_context};
        for duo in [true, false] {
            let ctx = egui::Context::default();
            set_mobile_context(
                &ctx,
                MobileContext {
                    touch_device: true,
                    duo: duo.then(Duo::default),
                    ..MobileContext::default()
                },
            );
            let (mut on, mut right, mut time) = (false, false, 0.0);
            let mut frame = |events: Vec<egui::Event>| {
                time += 0.05;
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 600.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                };
                let (mut switch, mut list) = (Rect::NOTHING, None);
                let mut output = ctx.run_ui(input, |ui| {
                    group_row(ui, |ui| switch = toggle(ui, &mut on).rect);
                    group_row(ui, |ui| {
                        let shown =
                            Combo::from_id_salt("side")
                                .selected_text("Left")
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut right, true, "Right");
                                });
                        list = Some(shown.response);
                    });
                });
                output.textures_delta.clear();
                let list = list.expect("the list's button");
                (
                    switch,
                    list.rect,
                    egui::ComboBox::is_open(&ctx, list.id),
                    on,
                )
            };
            let tap = |pos| {
                let button = |pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                };
                [
                    vec![egui::Event::PointerMoved(pos), button(true)],
                    vec![button(false), egui::Event::PointerGone],
                    vec![],
                    vec![],
                ]
            };
            frame(vec![]);
            let (switch, list, ..) = frame(vec![]);
            assert_eq!(
                list.top() - switch.bottom() > 20.0,
                duo,
                "{switch:?} {list:?}"
            );
            for events in tap(list.center()) {
                frame(events);
            }
            assert!(frame(vec![]).2, "the list opened");
            for events in tap(switch.center()) {
                frame(events);
            }
            let (_, _, open, on) = frame(vec![]);
            assert!(!open, "the tap closed the list");
            assert_eq!(on, !duo, "the switch under it, on a Duo: {duo}");
            for events in tap(switch.center()) {
                frame(events);
            }
            assert_eq!(frame(vec![]).3, duo, "the next tap reaches the switch");
        }
    }

    #[test]
    fn a_fingertip_that_rolls_a_little_still_taps_on_a_duo() {
        use super::super::safe_area::{Duo, MobileContext, set_mobile_context};
        for (duo, moved, taps) in [(true, 8.5, true), (true, 14.0, false), (false, 8.5, false)] {
            let ctx = egui::Context::default();
            set_mobile_context(
                &ctx,
                MobileContext {
                    touch_device: true,
                    duo: duo.then(Duo::default),
                    ..MobileContext::default()
                },
            );
            let (mut clicked, mut time) = (false, 0.0);
            let mut frame = |events: Vec<egui::Event>| {
                time += 0.05;
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                };
                let mut rect = Rect::NOTHING;
                let mut output = ctx.run_ui(input, |ui| {
                    let response = button_at_least(
                        ui,
                        None,
                        None,
                        "Right",
                        None,
                        Tone::Chip,
                        Size::CONTROL,
                        120.0,
                    );
                    clicked |= response.clicked();
                    rect = response.rect;
                });
                output.textures_delta.clear();
                rect
            };
            frame(vec![]);
            let from = frame(vec![]).center();
            let to = from + vec2(0.0, moved);
            let button = |pos, pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(vec![egui::Event::PointerMoved(from), button(from, true)]);
            frame(vec![egui::Event::PointerMoved(to)]);
            frame(vec![button(to, false), egui::Event::PointerGone]);
            assert_eq!(clicked, taps, "on a Duo: {duo}, moved {moved}");
        }
    }

    /// On iPhone Duo's closed screen a row's button goes under its words, which it used to cover.
    #[test]
    fn a_rows_button_goes_under_its_words_on_a_closed_duo() {
        use super::super::safe_area::{Duo, MobileContext, set_mobile_context};
        for (duo, width, under) in [
            (true, 466.0, true),
            (true, 951.0, false),
            (false, 466.0, false),
        ] {
            let ctx = egui::Context::default();
            set_mobile_context(
                &ctx,
                MobileContext {
                    touch_device: true,
                    duo: duo.then(Duo::default),
                    ..MobileContext::default()
                },
            );
            let (mut page, mut button, mut last) = (Rect::NOTHING, Rect::NOTHING, Rect::NOTHING);
            for _ in 0..3 {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 678.0))),
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    ui.set_max_width(width - 120.0);
                    page = ui.max_rect();
                    button = row(ui, "The PC's web UI", "Manage the PC's apps, paired devices and streaming settings in its web UI.", |ui| quiet_button(ui, "Open in browser")).rect;
                    last = row(ui, "Frame limiter", "", |ui| quiet_button(ui, "Edit")).rect;
                });
                output.textures_delta.clear();
            }
            assert_eq!(
                button.left() - page.left() < 40.0,
                under,
                "on a Duo: {duo}, {width} wide: {button:?}"
            );
            assert!(page.contains_rect(button), "{button:?} in {page:?}");
            assert!(
                last.left() > page.center().x,
                "a short label keeps its control beside it"
            );
        }
    }
}
