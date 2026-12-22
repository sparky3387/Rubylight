//! Library search, result count and keyboard or controller hand-off into the results.

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{
    Align, Color32, Frame, Id, Key, Layout, Modifiers, Rect, Sense, Shape, Ui, Vec2, pos2, vec2,
};

use super::design_tokens as t;
use super::glass::{self, Material};
use super::icons::{self, Icon};
use crate::input_source::InputSource;
use crate::theme::{ON_SURFACE, ON_SURFACE_VARIANT, bold, regular, semibold};

/// Stable widget ID of the single active Search `TextEdit`.
pub(super) const STAGE_SEARCH_ID: &str = "stage-search-input";

/// Translated labels passed from `ui/library.rs` so the localization scanner tracks every string.
pub(super) struct StageLabels<'a> {
    pub title: &'a str,
    pub count: String,
    pub hint: &'a str,
}

/// Actions emitted by [`stage_bar`] for `Launcher::all_games` to process.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct StageBarOutcome {
    pub close_clicked: bool,
    pub step_to_results: bool,
    pub close_empty_enter: bool,
}

/// The edge of a horizontally scrolled filter row fades into the page color.
pub(super) fn dissolve_right(_screen: Rect, rect: Rect) -> Vec<Shape> {
    let color = *crate::theme::NIGHT;
    let mut mesh = Mesh::with_texture(egui::TextureId::default());
    for (pos, color) in [
        (rect.left_top(), Color32::TRANSPARENT),
        (rect.right_top(), color),
        (rect.right_bottom(), color),
        (rect.left_bottom(), Color32::TRANSPARENT),
    ] {
        mesh.vertices.push(Vertex {
            pos,
            uv: WHITE_UV,
            color,
        });
    }
    mesh.indices.extend([0, 1, 2, 0, 2, 3]);
    vec![Shape::mesh(mesh)]
}

/// One search field with results and a way back.
#[allow(clippy::too_many_arguments)]
pub(super) fn stage_bar(
    ui: &mut Ui,
    query: &mut String,
    focus_request: &mut bool,
    labels: &StageLabels<'_>,
    source: InputSource,
    swap_face_buttons: bool,
    blocked: bool,
) -> StageBarOutcome {
    let mut outcome = StageBarOutcome::default();
    let ctx = ui.ctx().clone();
    let max_w = ui.available_width();
    let bar_w = max_w.min(820.0);

    ui.horizontal(|ui| {
        ui.set_min_height(42.0);
        ui.spacing_mut().item_spacing.x = 14.0;

        // Back returns to the place that opened search.
        let (close_slot, _) =
            ui.allocate_exact_size(Vec2::splat(t::SIZE_TOUCH_MIN), Sense::hover());
        let close_resp = ui.interact(
            close_slot,
            Id::unique("stage-search-close"),
            if blocked {
                Sense::hover()
            } else {
                Sense::click()
            },
        );
        close_resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, !blocked, crate::strings::tr("Back"))
        });
        let feel = glass::feel(&ctx, &close_resp, 1.0, 1.0);
        let r = t::RADIUS_CONTROL;
        let mut shapes = Vec::new();
        glass::without_backdrop(&mut shapes, &ctx, close_slot, r, Material::Chrome);
        super::lift_shapes(&mut shapes, &ctx, close_slot, r, feel.hovered, feel.pressed);
        shapes.extend(icons::shapes(
            Icon::Close,
            Rect::from_center_size(close_slot.center(), Vec2::splat(16.0)),
            *ON_SURFACE,
        ));
        if feel.focused {
            glass::focus(&mut shapes, &ctx, close_slot, r, false);
        }
        ui.painter().extend(shapes);
        if close_resp.clicked() {
            outcome.close_clicked = true;
        }

        ui.label(
            egui::RichText::new(labels.title)
                .font(bold(24.0))
                .color(*ON_SURFACE),
        );

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                egui::RichText::new(&labels.count)
                    .font(semibold(13.5))
                    .color(*ON_SURFACE_VARIANT),
            );
        });
    });

    ui.add_space(14.0);

    let pill_h = t::SIZE_TOUCH_MIN;
    let (pill_rect, _) = ui.allocate_exact_size(vec2(bar_w, pill_h), Sense::hover());
    let r = t::RADIUS_CONTROL;
    let mut bg = Vec::new();
    glass::control(&mut bg, &ctx, pill_rect, r);
    ui.painter().extend(bg);
    let icon_rect = Rect::from_center_size(
        pos2(pill_rect.left() + 29.0, pill_rect.center().y),
        Vec2::splat(22.0),
    );
    icons::paint(ui.painter(), Icon::Search, icon_rect, *ON_SURFACE);

    // Keep a full touch target for clearing text, even beside the controller hint.
    let mut right_edge = pill_rect.right() - 16.0;
    if matches!(source, InputSource::Pad(_)) {
        let badge_w = 28.0;
        let badge_rect = Rect::from_center_size(
            pos2(right_edge - badge_w / 2.0, pill_rect.center().y),
            vec2(badge_w, 28.0),
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(badge_rect), |ui| {
            ui.centered_and_justified(|ui| {
                crate::glyphs::show(ui, &source.more(swap_face_buttons));
            });
        });
        right_edge = badge_rect.left() - 8.0;
    }

    if !query.is_empty() && !blocked {
        let target = t::SIZE_TOUCH_MIN;
        let clear_rect = Rect::from_center_size(
            pos2(right_edge + 4.0 - target / 2.0, pill_rect.center().y),
            Vec2::splat(target),
        );
        let clear_resp = ui.interact(clear_rect, Id::unique("stage-search-clear"), Sense::click());
        clear_resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, crate::strings::tr("Clear search"))
        });
        let feel = glass::feel(&ctx, &clear_resp, 1.0, 1.0);
        if feel.hovered || feel.pressed {
            let mut hl = Vec::new();
            super::lift_shapes(&mut hl, &ctx, clear_rect, 14.0, feel.hovered, feel.pressed);
            ui.painter().extend(hl);
        }
        icons::paint(
            ui.painter(),
            Icon::Close,
            Rect::from_center_size(clear_rect.center(), Vec2::splat(14.0)),
            *ON_SURFACE_VARIANT,
        );
        if clear_resp.has_focus() {
            super::widgets::paint_focus_ring(ui.painter(), clear_rect.shrink(5.0), r as u8);
        }
        if clear_resp.clicked() {
            query.clear();
            *focus_request = true;
        }
        right_edge = clear_rect.left() - 8.0;
    }

    let field_rect = Rect::from_min_max(
        pos2(icon_rect.right() + 14.0, pill_rect.top() + 2.0),
        pos2(
            right_edge.max(icon_rect.right() + 60.0),
            pill_rect.bottom() - 2.0,
        ),
    );
    let field_id = Id::unique(STAGE_SEARCH_ID);

    // Intercept ArrowDown before TextEdit consumes it so D-pad / keyboard steps cleanly into results.
    let had_focus = ctx.memory(|m| m.has_focus(field_id));
    if !blocked && had_focus && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
        ui.memory_mut(|m| m.surrender_focus(field_id));
        outcome.step_to_results = true;
    }

    let edit = egui::TextEdit::singleline(query)
        .id(field_id)
        .interactive(!blocked)
        .frame(Frame::NONE)
        .hint_text(super::widgets::hint(labels.hint, regular(18.0)))
        .font(regular(18.0))
        .text_color(*ON_SURFACE)
        .margin(egui::Margin::ZERO)
        .align(egui::Align2::LEFT_CENTER)
        .min_size(field_rect.size())
        .desired_width(field_rect.width());
    let resp = ui.put(field_rect, edit);
    ctx.accesskit_node_builder(resp.id, |node| node.set_label(labels.hint));
    if !blocked && std::mem::take(focus_request) {
        resp.request_focus();
    }
    if resp.has_focus() && !blocked {
        super::widgets::paint_focus_ring(ui.painter(), pill_rect, r as u8);
    }
    // Single-line TextEdit surrenders focus on Enter; route empty Enter to close_search and
    // non-empty Enter straight into the results grid / keyboard.
    if !blocked && resp.lost_focus() && ctx.input(|i| i.key_pressed(Key::Enter)) {
        if query.is_empty() {
            outcome.close_empty_enter = true;
        } else {
            outcome.step_to_results = true;
        }
    }

    ui.add_space(12.0);
    outcome
}
