//! Reusable inverted crisp-white popover menu and dropdown trigger pill.
//!
//! Matches high-contrast inverted popover craft: pure white card (`#FFFFFF`) with crisp dark
//! charcoal selected pill (`#2B2F3A` + white ink, zero cramped checkmark), clean right-aligned
//! tabular counts without parentheses, full-screen click-absorbing backdrop so outside clicks
//! never pass through to cards underneath, and strict keyboard/gamepad focus trapping.

use egui::{
    Color32, Context, CornerRadius, Id, Key, Modifiers, Order, Rect, Response, Sense, Shape,
    Stroke, StrokeKind, Ui, pos2, vec2,
};

use super::design_tokens as t;
use super::feedback_hook;
use super::glass::{self, Material};
use super::icons::{self, Icon};
use super::store_badges::{self, StoreKind};
use crate::theme::{Look, ON_SURFACE, high_contrast, look, regular, semibold};

/// Resolved palette for the inverted popover surface in the active [`Look`].
#[derive(Clone, Copy, Debug)]
pub struct PopoverPalette {
    pub fill: Color32,
    pub ink: Color32,
    pub ink_secondary: Color32,
    pub selected_fill: Color32,
    pub selected_ink: Color32,
    pub selected_count_ink: Color32,
    pub hover_fill: Color32,
    pub separator: Color32,
}

impl PopoverPalette {
    pub fn current() -> Self {
        match look() {
            Look::HighContrast => Self {
                fill: t::HC_POPOVER_FILL,
                ink: t::HC_POPOVER_INK,
                ink_secondary: t::HC_POPOVER_INK_SECONDARY,
                selected_fill: t::HC_POPOVER_SELECTED_FILL,
                selected_ink: t::HC_POPOVER_SELECTED_INK,
                selected_count_ink: t::HC_POPOVER_SELECTED_INK,
                hover_fill: Color32::from_gray(232),
                separator: Color32::BLACK,
            },
            Look::Day => Self {
                fill: Color32::from_rgb(0x14, 0x17, 0x20),
                ink: Color32::from_rgb(0xF5, 0xF7, 0xFA),
                ink_secondary: Color32::from_rgb(0x9A, 0xA3, 0xB5),
                selected_fill: Color32::WHITE,
                selected_ink: Color32::from_rgb(0x0B, 0x0D, 0x12),
                selected_count_ink: Color32::from_rgb(0x4B, 0x55, 0x63),
                hover_fill: Color32::from_rgb(0x1F, 0x24, 0x33),
                separator: Color32::from_rgba_unmultiplied(255, 255, 255, 28),
            },
            Look::Night | Look::Oled => Self {
                fill: Color32::WHITE,
                ink: Color32::from_rgb(0x0B, 0x0D, 0x12),
                ink_secondary: Color32::from_rgb(0x6B, 0x72, 0x80),
                selected_fill: Color32::from_rgb(0x2B, 0x2F, 0x3A),
                selected_ink: Color32::WHITE,
                selected_count_ink: Color32::from_rgb(0xD5, 0xD9, 0xE2),
                hover_fill: Color32::from_rgb(0xF1, 0xF3, 0xF7),
                separator: Color32::from_rgba_unmultiplied(0, 0, 0, 22),
            },
        }
    }
}

/// Optional leading graphic on a popover trigger or item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopoverLeading {
    None,
    Icon(Icon),
    Store(StoreKind),
}

/// One selectable entry inside an inverted popover menu.
#[derive(Clone, Debug)]
pub struct PopoverItem {
    pub id: String,
    pub label: String,
    pub count: Option<usize>,
    pub selected: bool,
    pub leading: PopoverLeading,
}

/// Exact horizontal width of [`trigger`] for right-aligned header placement.
pub fn trigger_width(ui: &Ui, leading: PopoverLeading, label: &str) -> f32 {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), semibold(14.0), *ON_SURFACE);
    let leading_w = if leading == PopoverLeading::None {
        0.0
    } else {
        22.0
    };
    (16.0 + leading_w + galley.size().x + 32.0).max(96.0)
}

/// Draws a filter/sort dropdown trigger pill.
///
/// When `open` or `inverted` is true, renders as a crisp pure-white inverted pill (`#FFFFFF` +
/// `#0B0D12` ink) with an up-chevron `^` when open; otherwise renders as a frosted liquid-glass
/// pill with a specular top bevel and down-chevron.
pub fn trigger(
    ui: &mut Ui,
    id: Id,
    leading: PopoverLeading,
    label: &str,
    open: bool,
    inverted: bool,
) -> Response {
    let palette = PopoverPalette::current();
    let use_inverted = open || inverted;
    let ink = if use_inverted {
        palette.ink
    } else {
        *ON_SURFACE
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), semibold(14.0), ink);
    let height = 38.0;
    let leading_w = if leading == PopoverLeading::None {
        0.0
    } else {
        22.0
    };
    let width = (16.0 + leading_w + galley.size().x + 32.0).max(96.0);
    let (slot, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let response = ui.interact(slot, id, Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let feel = glass::feel(ui.ctx(), &response, t::FOCUS_SCALE_CONTROL, 1.0);
    let rect = glass::scaled_rect(slot, feel.scale);
    let r = t::RADIUS_CONTROL;

    let mut shapes = Vec::new();
    if use_inverted {
        glass::solid(&mut shapes, ui.ctx(), rect, r, palette.fill);
        if high_contrast() {
            glass::rim(&mut shapes, ui.ctx(), rect, r, 2.0, &|_| Color32::BLACK);
        }
    } else {
        glass::without_backdrop(&mut shapes, ui.ctx(), rect, r, Material::Chip);
        let lift = if feel.pressed {
            crate::theme::shade::PRESS_FILL_LIFT.get()
        } else if feel.hovered {
            crate::theme::shade::HOVER_FILL_LIFT.get()
        } else {
            Color32::TRANSPARENT
        };
        if lift.a() > 0 {
            glass::solid(&mut shapes, ui.ctx(), rect, r, lift);
        }
    }
    if feel.focused {
        glass::focus(&mut shapes, ui.ctx(), rect, r, false);
    }

    let mut cursor_x = rect.left() + 15.0;
    match leading {
        PopoverLeading::None => {}
        PopoverLeading::Icon(ic) => {
            let icon_r =
                Rect::from_center_size(pos2(cursor_x + 7.5, rect.center().y), vec2(15.0, 15.0));
            shapes.extend(icons::shapes(ic, icon_r, ink));
            cursor_x += 22.0;
        }
        PopoverLeading::Store(kind) => {
            let icon_r =
                Rect::from_center_size(pos2(cursor_x + 7.5, rect.center().y), vec2(15.0, 15.0));
            shapes.extend(store_badges::glyph_shapes(icon_r, kind, ink));
            cursor_x += 22.0;
        }
    }

    let text_pos = pos2(cursor_x, rect.center().y - galley.size().y / 2.0);
    shapes.push(Shape::galley(text_pos, galley, ink));
    let chevron_rect =
        Rect::from_center_size(pos2(rect.right() - 17.0, rect.center().y), vec2(13.0, 13.0));
    let chevron = if open { Icon::Up } else { Icon::Down };
    shapes.extend(icons::shapes(chevron, chevron_rect, ink));

    if feel.focused {
        glass::defer_focused(ui, shapes);
    } else {
        ui.painter().extend(shapes);
    }
    if response.clicked() {
        feedback_hook::report(
            ui.ctx(),
            nightjar_policy::ui_feedback_contract::Event::Confirm,
        );
    }
    response
}

/// Renders an open inverted popover menu anchored under `anchor`.
///
/// - Renders a transparent full-screen `Order::Foreground` click-absorbing `Area` behind the
///   popover card so outside clicks ONLY dismiss the popover and NEVER hit cards underneath.
/// - Traps keyboard and gamepad focus (`Up`/`Down` navigate rows; `ArrowLeft`, `ArrowRight`,
///   `Tab`, and `Shift+Tab` are consumed so focus never escapes).
/// - Returns `Some(index)` when the user selects an item, updating `*open` to `false`.
pub fn menu(
    ctx: &Context,
    id: Id,
    anchor: Rect,
    items: &[PopoverItem],
    open: &mut bool,
) -> Option<usize> {
    if !*open || items.is_empty() {
        return None;
    }
    let palette = PopoverPalette::current();
    let screen = ctx.content_rect();
    let row_h = 44.0;
    let row_gap = 3.0;
    let pad_y = 10.0;
    let pad_x = 10.0;
    let width = anchor.width().max(264.0).min(screen.width() - 24.0);
    let max_h = (screen.height() - 48.0).max(row_h * 3.0);
    let content_h =
        items.len() as f32 * row_h + (items.len().saturating_sub(1) as f32) * row_gap + pad_y * 2.0;
    let height = content_h.min(max_h);

    // Inside the screen's safe area (a TV's overscan) as the pages are.
    let safe = super::safe_area::safe_area(ctx);
    let (left, right) = (
        super::chrome::side_clear(safe.left),
        super::chrome::side_clear(safe.right),
    );
    let (left, right) = (
        screen.left() + left.max(12.0),
        screen.right() - right.max(12.0),
    );
    let bottom = screen.bottom() - safe.bottom.max(12.0);
    let x = anchor.left().clamp(left, (right - width).max(left));
    let below_y = anchor.bottom() + 8.0;
    let y = if below_y + height <= bottom {
        below_y
    } else {
        (anchor.top() - height - 8.0).max(screen.top() + safe.top + 12.0)
    };
    let popup_rect = Rect::from_min_size(pos2(x, y), vec2(width, height));

    let init_id = id.with("init-focus");
    let last_focus_id = id.with("last-focus");
    let needs_init = ctx.data(|d| !d.get_temp::<bool>(init_id).unwrap_or(false));
    let item_ids: Vec<Id> = items
        .iter()
        .enumerate()
        .map(|(i, item)| id.with(("row", i, &item.id)))
        .collect();

    if needs_init {
        let focus_idx = items.iter().position(|it| it.selected).unwrap_or(0);
        ctx.memory_mut(|m| m.request_focus(item_ids[focus_idx]));
        ctx.data_mut(|d| {
            d.insert_temp(init_id, true);
            d.remove::<Id>(last_focus_id);
        });
    }

    // Escape dismisses cleanly and returns focus to trigger.
    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        *open = false;
        ctx.data_mut(|d| {
            d.remove::<bool>(init_id);
            d.remove::<Id>(last_focus_id);
        });
        ctx.memory_mut(|m| m.request_focus(id));
        feedback_hook::report(ctx, nightjar_policy::ui_feedback_contract::Event::Back);
        return None;
    }

    // Consume horizontal & Tab navigation so D-pad/keyboard focus stays strictly trapped inside.
    let trapped_nav = ctx.input_mut(|i| {
        let mut ate = false;
        ate |= i.consume_key(Modifiers::NONE, Key::ArrowLeft);
        ate |= i.consume_key(Modifiers::NONE, Key::ArrowRight);
        ate |= i.consume_key(Modifiers::NONE, Key::Tab);
        ate |= i.consume_key(Modifiers::SHIFT, Key::Tab);
        ate
    });

    // Intercept Up / Down inside the popover so keyboard & gamepad stay strictly within the menu.
    let focused_idx = ctx
        .memory(|m| m.focused())
        .and_then(|f| item_ids.iter().position(|candidate| *candidate == f));
    let cur_idx =
        focused_idx.unwrap_or_else(|| items.iter().position(|it| it.selected).unwrap_or(0));
    if focused_idx.is_none() || trapped_nav {
        ctx.memory_mut(|m| {
            m.request_focus(item_ids[cur_idx]);
            m.move_focus(egui::FocusDirection::None);
        });
    }
    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
        let next = (cur_idx + 1) % item_ids.len();
        ctx.memory_mut(|m| m.request_focus(item_ids[next]));
        feedback_hook::report(ctx, nightjar_policy::ui_feedback_contract::Event::FocusTick);
    } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
        let prev = if cur_idx == 0 {
            item_ids.len() - 1
        } else {
            cur_idx - 1
        };
        ctx.memory_mut(|m| m.request_focus(item_ids[prev]));
        feedback_hook::report(ctx, nightjar_policy::ui_feedback_contract::Event::FocusTick);
    }

    // Transparent full-screen foreground backdrop absorbs outside clicks so cards behind the
    // popover NEVER receive click-through events.
    let backdrop_resp = egui::Area::new(id.with("backdrop"))
        .order(Order::Foreground)
        .fixed_pos(screen.min)
        .constrain(false)
        .interactable(true)
        .show(ctx, |ui| {
            let catch = ui.allocate_rect(screen, Sense::click());
            catch.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Button,
                    true,
                    crate::strings::tr("Close menu"),
                )
            });
            catch
        })
        .inner;

    let mut chosen = None;
    let area = egui::Area::new(id.with("area"))
        .order(Order::Foreground)
        .fixed_pos(popup_rect.min)
        .constrain(false)
        .interactable(true)
        .show(ctx, |ui| {
            ui.set_min_size(popup_rect.size());
            ui.set_max_size(popup_rect.size());
            let r = t::RADIUS_PANEL;
            let mut bg = Vec::new();
            if high_contrast() {
                glass::solid(&mut bg, ui.ctx(), popup_rect, r, palette.fill);
                glass::rim(&mut bg, ui.ctx(), popup_rect, r, 2.0, &|_| {
                    palette.separator
                });
            } else if look() == Look::Day {
                glass::solid(&mut bg, ui.ctx(), popup_rect, r, palette.fill);
                let rim_grad = glass::gradient(
                    popup_rect,
                    180.0,
                    &[
                        (0.0, crate::theme::obsidian_ruby::DRAWER_PANEL_RIM_TOP),
                        (0.3, palette.separator),
                        (1.0, palette.separator),
                    ],
                );
                glass::rim(&mut bg, ui.ctx(), popup_rect, r, 1.0, &rim_grad);
            } else {
                // Zero-blur crisp dark outer separation ring so the white popover reads clearly
                // even over bright covers (Frost line, Bright water).
                glass::rim(
                    &mut bg,
                    ui.ctx(),
                    popup_rect.expand(1.0),
                    r + 1.0,
                    1.0,
                    &|_| Color32::from_rgba_unmultiplied(5, 6, 8, 190),
                );
                glass::solid(&mut bg, ui.ctx(), popup_rect, r, palette.fill);
                glass::rim(&mut bg, ui.ctx(), popup_rect, r, 1.0, &|_| {
                    palette.separator
                });
            }
            ui.painter().extend(bg);

            let inner = popup_rect.shrink2(vec2(pad_x, pad_y));
            ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                let prev_focus = ui.ctx().data(|d| d.get_temp::<Id>(last_focus_id));
                let mut focused_now = None;
                egui::ScrollArea::vertical()
                    .id_salt(id.with("scroll"))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = row_gap;
                        for (idx, item) in items.iter().enumerate() {
                            let row_w = ui.available_width();
                            let (row_rect, _) =
                                ui.allocate_exact_size(vec2(row_w, row_h), Sense::hover());
                            let row_id = item_ids[idx];
                            let resp = ui.interact(row_rect, row_id, Sense::click());
                            resp.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::Role::Button,
                                    true,
                                    item.selected,
                                    item.label.clone(),
                                )
                            });
                            let focused = resp.has_focus();
                            if focused {
                                focused_now = Some(row_id);
                                if prev_focus != Some(row_id) {
                                    resp.scroll_to_me(None);
                                }
                            }
                            let hovered = resp.hovered();

                            let fill = if item.selected {
                                Some(palette.selected_fill)
                            } else if hovered || focused {
                                Some(palette.hover_fill)
                            } else {
                                None
                            };
                            if let Some(bg_fill) = fill {
                                ui.painter()
                                    .rect_filled(row_rect, CornerRadius::same(12), bg_fill);
                            }
                            // On a TV focus has to read from across the room, the chosen row too:
                            // a ring outside the row in the popover's ink.
                            if focused && cfg!(target_os = "tvos") {
                                ui.painter().rect_stroke(
                                    row_rect.expand(3.0),
                                    CornerRadius::same(15),
                                    Stroke::new(3.0, palette.ink),
                                    StrokeKind::Outside,
                                );
                            } else if focused && !item.selected {
                                ui.painter().rect_stroke(
                                    row_rect.shrink(1.0),
                                    CornerRadius::same(12),
                                    Stroke::new(
                                        if high_contrast() { 3.0 } else { 2.0 },
                                        palette.selected_fill,
                                    ),
                                    StrokeKind::Inside,
                                );
                            } else if focused && high_contrast() {
                                ui.painter().rect_stroke(
                                    row_rect.shrink(1.5),
                                    CornerRadius::same(12),
                                    Stroke::new(2.5, palette.selected_ink),
                                    StrokeKind::Inside,
                                );
                            }

                            let ink = if item.selected {
                                palette.selected_ink
                            } else {
                                palette.ink
                            };
                            let count_ink = if item.selected {
                                palette.selected_count_ink
                            } else {
                                palette.ink_secondary
                            };
                            let mut cursor_x = row_rect.left() + 14.0;
                            match item.leading {
                                PopoverLeading::None => {}
                                PopoverLeading::Icon(ic) => {
                                    let r = Rect::from_center_size(
                                        pos2(cursor_x + 8.5, row_rect.center().y),
                                        vec2(17.0, 17.0),
                                    );
                                    icons::paint(ui.painter(), ic, r, ink);
                                    cursor_x += 28.0;
                                }
                                PopoverLeading::Store(kind) => {
                                    let r = Rect::from_center_size(
                                        pos2(cursor_x + 8.5, row_rect.center().y),
                                        vec2(17.0, 17.0),
                                    );
                                    store_badges::paint_glyph(ui.painter(), r, kind, ink);
                                    cursor_x += 28.0;
                                }
                            }

                            // Right-aligned tabular count WITHOUT parentheses or cramped checkmark.
                            let right_pad = 16.0;
                            let count_w = if let Some(n) = item.count {
                                let g = ui.painter().layout_no_wrap(
                                    n.to_string(),
                                    regular(14.0),
                                    count_ink,
                                );
                                let w = g.size().x;
                                ui.painter().galley(
                                    pos2(
                                        row_rect.right() - right_pad - w,
                                        row_rect.center().y - g.size().y / 2.0,
                                    ),
                                    g,
                                    count_ink,
                                );
                                w + 12.0
                            } else {
                                0.0
                            };

                            let label_font = semibold(14.5);
                            let max_label_w =
                                (row_rect.right() - right_pad - count_w - cursor_x).max(40.0);
                            let mut job = egui::text::LayoutJob::single_section(
                                item.label.clone(),
                                egui::TextFormat::simple(label_font, ink),
                            );
                            job.wrap = egui::text::TextWrapping {
                                max_width: max_label_w,
                                max_rows: 1,
                                break_anywhere: true,
                                overflow_character: Some('…'),
                            };
                            let galley = ui.painter().layout_job(job);
                            ui.painter().galley(
                                pos2(cursor_x, row_rect.center().y - galley.size().y / 2.0),
                                galley,
                                ink,
                            );

                            let activated = resp.clicked()
                                || (focused
                                    && ctx.input_mut(|i| {
                                        i.consume_key(Modifiers::NONE, Key::Enter)
                                            || i.consume_key(Modifiers::NONE, Key::Space)
                                    }));
                            if activated {
                                chosen = Some(idx);
                            }
                        }
                    });
                ui.ctx().data_mut(|d| {
                    if let Some(fid) = focused_now {
                        d.insert_temp(last_focus_id, fid);
                    } else {
                        d.remove::<Id>(last_focus_id);
                    }
                });
            });
        });

    // Keep the popover card strictly above its transparent click-absorbing backdrop.
    ctx.move_to_top(area.response.layer_id);

    if chosen.is_some() {
        *open = false;
        ctx.data_mut(|d| {
            d.remove::<bool>(init_id);
            d.remove::<Id>(last_focus_id);
        });
        ctx.memory_mut(|m| m.request_focus(id));
        feedback_hook::report(ctx, nightjar_policy::ui_feedback_contract::Event::Confirm);
        return chosen;
    }

    // Outside click caught by the foreground backdrop dismisses without passing through.
    if backdrop_resp.clicked() || backdrop_resp.secondary_clicked() {
        *open = false;
        ctx.data_mut(|d| {
            d.remove::<bool>(init_id);
            d.remove::<Id>(last_focus_id);
        });
        ctx.memory_mut(|m| m.request_focus(id));
    }

    None
}

/// Resets cached popover focus initialization when closing programmatically.
pub fn reset_focus_state(ctx: &Context, id: Id) {
    ctx.data_mut(|d| {
        d.remove::<bool>(id.with("init-focus"));
        d.remove::<Id>(id.with("last-focus"));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_scroll_is_not_snapped_back_while_focus_remains_unchanged() {
        let ctx = Context::default();
        crate::theme::own_palette();
        crate::theme::apply(&ctx);
        let id = Id::unique("test-scroll-popover");
        let items: Vec<PopoverItem> = (0..30)
            .map(|i| PopoverItem {
                id: format!("item-{i}"),
                label: format!("Item {i}"),
                count: None,
                selected: i == 0,
                leading: PopoverLeading::None,
            })
            .collect();
        let anchor = Rect::from_min_size(pos2(20.0, 20.0), vec2(180.0, 32.0));
        let mut open = true;
        let run = |raw: egui::RawInput, open: &mut bool| {
            let mut out = ctx.run_ui(raw, |ui| {
                let _ = menu(ui.ctx(), id, anchor, &items, open);
            });
            out.textures_delta.clear();
        };
        let base_input = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
            ..Default::default()
        };

        // Initial frames establish focus on item 0.
        run(base_input(), &mut open);
        run(base_input(), &mut open);
        let row0_id = id.with(("row", 0usize, &"item-0".to_owned()));
        let row25_id = id.with(("row", 25usize, &"item-25".to_owned()));
        let row_top = |rid: Id| ctx.read_response(rid).map(|r| r.rect.top());
        let top_initial = row_top(row0_id).expect("row 0 laid out");

        // Scroll downward over the open popup with mouse wheel while focus stays on row 0.
        let mut wheel = base_input();
        wheel
            .events
            .push(egui::Event::PointerMoved(pos2(100.0, 150.0)));
        wheel.events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -120.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: Modifiers::NONE,
        });
        run(wheel, &mut open);
        run(base_input(), &mut open);
        run(base_input(), &mut open);
        let top_after_wheel = row_top(row0_id).expect("row 0 top after wheel");
        assert!(
            top_after_wheel < top_initial - 20.0,
            "expected wheel scroll to keep list scrolled up ({top_after_wheel} vs {top_initial})"
        );

        // Moving keyboard focus to another row still scrolls to keep the focused row visible.
        ctx.memory_mut(|m| m.request_focus(row25_id));
        run(base_input(), &mut open);
        run(base_input(), &mut open);
        let top_after_jump = row_top(row0_id).expect("row 0 top after focus jump");
        assert!(
            top_after_jump < top_after_wheel - 20.0,
            "moving focus to row 25 should scroll further ({top_after_jump} vs {top_after_wheel})"
        );
    }
}
