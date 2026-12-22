//! Work Displays sub-view: virtual monitor layout diagram, Match client monitors, per-display
//! scale/rotation/primary controls, saved layout switcher, and single-monitor screen switcher.

use egui::{Align2, Id, Label, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::strings::{tr, trf};
use crate::theme::{
    self, ACCENT_TEXT, MOON, ON_MOON, ON_SURFACE, ON_SURFACE_VARIANT, OUTLINE, OUTLINE_VARIANT,
    SURFACE_HIGH, SURFACE_LOW, SURFACE_LOWEST, high_contrast, regular, semibold, space, text,
};
use crate::ui::Icon;
use crate::ui::widgets::Tone;

use super::dialogs::WorkDialog;
use super::model::{PresentationMode, WorkDisplayEntry, WorkHostState, WorkIntent};
use super::{WorkUiState, badge, section_heading, work_button, work_card};

pub const MATCH_CLIENT_ID: &str = "work-displays-match-client";
pub const APPLY_DISPLAYS_ID: &str = "work-displays-apply";

const SCALE_STEPS: [u16; 9] = [100, 125, 150, 175, 200, 250, 300, 400, 500];
const RESOLUTION_PRESETS: [(u32, u32); 5] = [
    (1920, 1080),
    (2560, 1440),
    (3840, 2160),
    (2560, 1080),
    (3440, 1440),
];
const POSITION_NUDGE_PX: i32 = 320;
const DIMENSION_STEP_PX: u32 = 64;
const SCALE_FINE_STEP_PCT: u16 = 5;

pub fn show(
    state: &mut WorkUiState,
    ui: &mut Ui,
    work: &WorkHostState,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    let can_control = work.grants.can_control();
    let multi_display = work.capabilities.multi_display;

    if !multi_display && state.display_draft.len() > 1 {
        // Keep the single primary panel matching Decision 1A host validation.
        if let Some(primary) = state
            .display_draft
            .iter()
            .find(|d| d.primary)
            .or_else(|| state.display_draft.first())
            .cloned()
        {
            state.display_draft = vec![primary];
        }
    }
    if !multi_display && let Some(single) = state.display_draft.first_mut() {
        single.normalize_single_panel();
    }

    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Virtual monitor layout"),
            Some(tr(
                "Match this device’s monitors or customize virtual workstation screens without touching the PC’s physical display.",
            )),
        );
        if !multi_display {
            ui.add_space(space::XS);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                badge(
                    ui,
                    tr("Single primary display"),
                    *SURFACE_HIGH,
                    *ON_SURFACE,
                );
                ui.add(
                    Label::new(
                        RichText::new(tr(
                            "This workstation host supports one primary virtual display at origin (0, 0). Multi-monitor layouts are not available on this host yet.",
                        ))
                        .font(regular(text::CAPTION))
                        .color(*ON_SURFACE_VARIANT),
                    )
                    .wrap(),
                );
            });
        }
        ui.add_space(space::S);
        draw_layout_canvas(ui, &state.display_draft, work.active_display_id);
        ui.add_space(space::M);

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
            let match_btn = work_button(
                ui,
                Id::unique(MATCH_CLIENT_ID),
                Some(Icon::Monitor),
                tr("Match client monitors"),
                Tone::Primary,
                can_control,
                tv,
            );
            if match_btn.clicked() && can_control {
                intents.push(WorkIntent::MatchClientMonitors);
            }

            let apply_btn = work_button(
                ui,
                Id::unique(APPLY_DISPLAYS_ID),
                Some(Icon::Check),
                tr("Apply display layout"),
                Tone::Quiet,
                can_control && !state.display_draft.is_empty(),
                tv,
            );
            if apply_btn.clicked() && can_control && !state.display_draft.is_empty() {
                let mut displays = state.display_draft.clone();
                if !multi_display {
                    displays.truncate(1);
                    if let Some(d) = displays.first_mut() {
                        d.normalize_single_panel();
                    }
                } else {
                    for d in &mut displays {
                        d.ensure_valid_dimensions();
                    }
                }
                intents.push(WorkIntent::ApplyDisplays {
                    expected_revision: work.revision,
                    displays,
                });
            }
        });

        if let Some(notice) = work.status_notice.as_deref().filter(|s| !s.is_empty()) {
            ui.add_space(space::S);
            ui.add(
                Label::new(
                    RichText::new(tr(notice))
                        .font(semibold(text::LABEL))
                        .color(*ACCENT_TEXT),
                )
                .wrap(),
            );
        }
    });

    ui.add_space(space::M);
    show_single_monitor_switcher(state, ui, work, tv, intents);

    ui.add_space(space::M);
    show_saved_layouts_card(ui, work, can_control, tv, intents);

    ui.add_space(space::M);
    show_per_display_controls(state, ui, can_control, multi_display, tv);
}

fn draw_layout_canvas(ui: &mut Ui, displays: &[WorkDisplayEntry], active_id: Option<u64>) {
    let canvas_h = 152.0;
    let width = ui.available_width().max(220.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, canvas_h), Sense::hover());
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Image,
            true,
            if displays.len() == 1 {
                tr("Virtual display layout with 1 monitor").to_owned()
            } else {
                trf(
                    "Virtual display layout with {} monitors",
                    &[&displays.len().to_string()],
                )
            },
        )
    });

    let bg = if high_contrast() {
        *SURFACE_LOWEST
    } else {
        *SURFACE_LOW
    };
    ui.painter()
        .rect_filled(rect, f32::from(theme::radius::CONTROL), bg);
    ui.painter().rect_stroke(
        rect,
        f32::from(theme::radius::CONTROL),
        Stroke::new(1.0, *OUTLINE_VARIANT),
        StrokeKind::Inside,
    );

    if displays.is_empty() {
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            tr("No virtual displays configured"),
            regular(text::LABEL),
            *ON_SURFACE_VARIANT,
        );
        return;
    }

    let mut min_x = i64::MAX;
    let mut min_y = i64::MAX;
    let mut max_x = i64::MIN;
    let mut max_y = i64::MIN;
    for d in displays {
        let (w, h) = effective_dims(d);
        min_x = min_x.min(i64::from(d.x));
        min_y = min_y.min(i64::from(d.y));
        max_x = max_x.max(i64::from(d.x) + i64::from(w));
        max_y = max_y.max(i64::from(d.y) + i64::from(h));
    }
    let span_x = (max_x - min_x).max(1) as f32;
    let span_y = (max_y - min_y).max(1) as f32;
    let inner = rect.shrink2(vec2(space::L, space::M));
    let scale = (inner.width() / span_x).min(inner.height() / span_y);
    let total_w = span_x * scale;
    let total_h = span_y * scale;
    let origin = pos2(
        inner.center().x - total_w / 2.0,
        inner.center().y - total_h / 2.0,
    );

    for (index, d) in displays.iter().enumerate() {
        let (w, h) = effective_dims(d);
        let tile = Rect::from_min_size(
            pos2(
                origin.x + (i64::from(d.x) - min_x) as f32 * scale,
                origin.y + (i64::from(d.y) - min_y) as f32 * scale,
            ),
            vec2((w as f32 * scale).max(48.0), (h as f32 * scale).max(32.0)),
        )
        .shrink(2.0);
        let highlighted = d.primary || active_id == Some(d.id);
        let tile_fill = if high_contrast() {
            *SURFACE_LOWEST
        } else {
            *SURFACE_HIGH
        };
        let tile_rim = if highlighted {
            if high_contrast() { *OUTLINE } else { *MOON }
        } else {
            *OUTLINE_VARIANT
        };
        ui.painter().rect_filled(tile, 6.0, tile_fill);
        ui.painter().rect_stroke(
            tile,
            6.0,
            Stroke::new(if highlighted { 2.0 } else { 1.0 }, tile_rim),
            StrokeKind::Inside,
        );
        let title = if d.label.is_empty() {
            trf("Display {}", &[&(index + 1).to_string()])
        } else {
            d.label.clone()
        };
        let clipped = ui.painter().with_clip_rect(tile.shrink(3.0));
        if tile.width() < 115.0 {
            clipped.text(
                pos2(tile.center().x, tile.center().y - 13.0),
                Align2::CENTER_CENTER,
                title,
                semibold(text::CAPTION),
                *ON_SURFACE,
            );
            clipped.text(
                pos2(tile.center().x, tile.center().y),
                Align2::CENTER_CENTER,
                format!("{}×{}", d.width, d.height),
                regular(text::CAPTION - 1.5),
                *ON_SURFACE_VARIANT,
            );
            clipped.text(
                pos2(tile.center().x, tile.center().y + 12.0),
                Align2::CENTER_CENTER,
                format!("{}%", d.scale_pct),
                regular(text::CAPTION - 1.5),
                *ON_SURFACE_VARIANT,
            );
        } else {
            let subtitle = format!("{}×{} · {}%", d.width, d.height, d.scale_pct);
            clipped.text(
                pos2(tile.center().x, tile.center().y - 7.0),
                Align2::CENTER_CENTER,
                title,
                semibold(text::CAPTION),
                *ON_SURFACE,
            );
            clipped.text(
                pos2(tile.center().x, tile.center().y + 7.0),
                Align2::CENTER_CENTER,
                subtitle,
                regular(text::CAPTION - 1.0),
                *ON_SURFACE_VARIANT,
            );
        }
    }
}

/// Host `WorkDisplay` width and height ALREADY match `orientation`
/// (`rust/host/stream/src/workstation/services/displays.rs`); never double-swap.
fn effective_dims(d: &WorkDisplayEntry) -> (u32, u32) {
    (d.width, d.height)
}

fn show_single_monitor_switcher(
    state: &mut WorkUiState,
    ui: &mut Ui,
    work: &WorkHostState,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Single-monitor screen switcher"),
            Some(tr(
                "Jump between extra virtual screens when working from one physical monitor.",
            )),
        );
        ui.add_space(space::S);
        let can_switch_desktop =
            work.grants.can_control() && work.capabilities.desktop_presentation;
        if !work.capabilities.desktop_presentation {
            badge(
                ui,
                tr("Desktop presentation unavailable on host"),
                *SURFACE_HIGH,
                *ON_SURFACE_VARIANT,
            );
            ui.add_space(space::S);
        }
        if work.displays.is_empty() {
            ui.label(
                RichText::new(tr("No virtual displays available."))
                    .font(regular(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
            for (idx, disp) in work.displays.iter().enumerate() {
                let active = work.active_display_id == Some(disp.id);
                let label = if disp.label.is_empty() {
                    trf("Display {}", &[&(idx + 1).to_string()])
                } else {
                    disp.label.clone()
                };
                let btn = work_button(
                    ui,
                    Id::unique(("work-displays-switch", disp.id)),
                    Some(Icon::Monitor),
                    &label,
                    if active { Tone::Selected } else { Tone::Quiet },
                    can_switch_desktop,
                    tv,
                );
                if btn.clicked() && can_switch_desktop {
                    let target = PresentationMode::SingleMonitor {
                        display_id: disp.id,
                    };
                    let non_self: Vec<_> = work.viewers.iter().filter(|v| !v.is_self).collect();
                    if !non_self.is_empty()
                        && matches!(work.presentation, PresentationMode::AppWindows)
                    {
                        state.open_dialog(WorkDialog::ConfirmDesktopSharing {
                            expected_generation: work.generation,
                            expected_revision: work.revision,
                            target,
                            viewer_visit_ids: non_self.iter().map(|v| v.visit_id).collect(),
                            viewer_count: non_self.len(),
                            viewer_names: non_self.iter().map(|v| v.device.clone()).collect(),
                        });
                    } else {
                        intents.push(WorkIntent::SelectActiveDisplay {
                            display_id: disp.id,
                        });
                    }
                }
            }
        });
    });
}

fn show_saved_layouts_card(
    ui: &mut Ui,
    work: &WorkHostState,
    can_control: bool,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Saved display layouts"),
            Some(tr(
                "Switch between remembered monitor arrangements for this device.",
            )),
        );
        ui.add_space(space::S);
        let supported = work.capabilities.saved_layouts;
        if !supported {
            badge(
                ui,
                tr("Unavailable on host"),
                *SURFACE_HIGH,
                *ON_SURFACE_VARIANT,
            );
            ui.add_space(space::XS);
            ui.add(
                Label::new(
                    RichText::new(tr(
                        "Saved display layout switching is not yet supported by this host.",
                    ))
                    .font(regular(text::CAPTION))
                    .color(*ON_SURFACE_VARIANT),
                )
                .wrap(),
            );
            if work.saved_layouts.is_empty() {
                return;
            }
            ui.add_space(space::S);
        }
        if work.saved_layouts.is_empty() {
            ui.label(
                RichText::new(tr("No saved display layouts yet."))
                    .font(regular(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            return;
        }
        let usable = can_control && supported;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
            for layout in &work.saved_layouts {
                let text_label = format!("{} ({})", layout.name, layout.display_count);
                let btn = work_button(
                    ui,
                    Id::unique(("work-displays-layout", layout.id.as_str())),
                    None,
                    &text_label,
                    if layout.active {
                        Tone::Selected
                    } else {
                        Tone::Quiet
                    },
                    usable,
                    tv,
                );
                if btn.clicked() && usable {
                    intents.push(WorkIntent::ApplySavedLayout {
                        layout_id: layout.id.clone(),
                    });
                }
            }
        });
    });
}

fn show_per_display_controls(
    state: &mut WorkUiState,
    ui: &mut Ui,
    can_control: bool,
    multi_display: bool,
    tv: bool,
) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Per-display arrangement, resolution, scale, and rotation"),
            Some(if multi_display {
                tr(
                    "Adjust position, resolution, scale, rotation, or primary display, then choose Apply display layout above.",
                )
            } else {
                tr(
                    "Adjust resolution (200–8192 px, even width), scale (100–500%), and rotation, then choose Apply display layout above.",
                )
            }),
        );
        ui.add_space(space::S);
        if state.display_draft.is_empty() {
            ui.label(
                RichText::new(tr("No displays to configure."))
                    .font(regular(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            return;
        }

        let mut make_primary: Option<u64> = None;
        let show_multi_controls = multi_display && state.display_draft.len() > 1;
        for idx in 0..state.display_draft.len() {
            if idx > 0 {
                ui.add_space(space::S);
                ui.separator();
                ui.add_space(space::S);
            }
            let disp = &mut state.display_draft[idx];
            let title = if disp.label.is_empty() {
                trf("Display {}", &[&(idx + 1).to_string()])
            } else {
                disp.label.clone()
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                ui.label(
                    RichText::new(&title)
                        .font(semibold(text::CARD_TITLE))
                        .color(*ON_SURFACE),
                );
                if disp.primary {
                    badge(ui, tr("Primary"), *MOON, *ON_MOON);
                }
                let disp_meta = format!(
                    "{}×{} @ {} Hz · {}% · {} · ({}, {})",
                    disp.width,
                    disp.height,
                    disp.refresh_hz,
                    disp.scale_pct,
                    tr(disp.orientation.label()),
                    disp.x,
                    disp.y,
                );
                ui.label(
                    RichText::new(disp_meta)
                        .font(regular(text::CAPTION))
                        .color(*ON_SURFACE_VARIANT),
                );
            });
            ui.add_space(space::XS);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);

                let res_btn = work_button(
                    ui,
                    Id::unique(("work-display-resolution", disp.id)),
                    Some(Icon::Monitor),
                    &format!("{}: {}×{}", tr("Resolution"), disp.width, disp.height),
                    Tone::Quiet,
                    can_control,
                    tv,
                );
                if res_btn.clicked() && can_control {
                    let cur_long = disp.width.max(disp.height);
                    let cur_short = disp.width.min(disp.height);
                    let next_idx = RESOLUTION_PRESETS
                        .iter()
                        .position(|&(w, h)| w == cur_long && h == cur_short)
                        .map_or(0, |pos| (pos + 1) % RESOLUTION_PRESETS.len());
                    let (w, h) = RESOLUTION_PRESETS[next_idx];
                    disp.apply_resolution_preset(w, h);
                }

                let w_minus = work_button(
                    ui,
                    Id::unique(("work-display-width-minus", disp.id)),
                    None,
                    &format!("{} −", tr("Width")),
                    Tone::Quiet,
                    can_control && disp.width > WorkDisplayEntry::MIN_DIM,
                    tv,
                );
                if w_minus.clicked() && can_control {
                    disp.width = WorkDisplayEntry::clamp_even_width(
                        disp.width.saturating_sub(DIMENSION_STEP_PX),
                    );
                    if !disp.orientation.matches_dimensions(disp.width, disp.height) {
                        disp.height = WorkDisplayEntry::clamp_height(disp.width);
                    }
                }
                let w_plus = work_button(
                    ui,
                    Id::unique(("work-display-width-plus", disp.id)),
                    None,
                    &format!("{} +", tr("Width")),
                    Tone::Quiet,
                    can_control && disp.width < WorkDisplayEntry::MAX_DIM,
                    tv,
                );
                if w_plus.clicked() && can_control {
                    disp.width = WorkDisplayEntry::clamp_even_width(
                        disp.width.saturating_add(DIMENSION_STEP_PX),
                    );
                    if !disp.orientation.matches_dimensions(disp.width, disp.height) {
                        disp.height = WorkDisplayEntry::clamp_height(disp.width);
                    }
                }

                let h_minus = work_button(
                    ui,
                    Id::unique(("work-display-height-minus", disp.id)),
                    None,
                    &format!("{} −", tr("Height")),
                    Tone::Quiet,
                    can_control && disp.height > WorkDisplayEntry::MIN_DIM,
                    tv,
                );
                if h_minus.clicked() && can_control {
                    disp.height = WorkDisplayEntry::clamp_height(
                        disp.height.saturating_sub(DIMENSION_STEP_PX),
                    );
                    if !disp.orientation.matches_dimensions(disp.width, disp.height) {
                        disp.width = WorkDisplayEntry::clamp_even_width(disp.height);
                    }
                }
                let h_plus = work_button(
                    ui,
                    Id::unique(("work-display-height-plus", disp.id)),
                    None,
                    &format!("{} +", tr("Height")),
                    Tone::Quiet,
                    can_control && disp.height < WorkDisplayEntry::MAX_DIM,
                    tv,
                );
                if h_plus.clicked() && can_control {
                    disp.height = WorkDisplayEntry::clamp_height(
                        disp.height.saturating_add(DIMENSION_STEP_PX),
                    );
                    if !disp.orientation.matches_dimensions(disp.width, disp.height) {
                        disp.width = WorkDisplayEntry::clamp_even_width(disp.height);
                    }
                }

                let scale_btn = work_button(
                    ui,
                    Id::unique(("work-display-scale", disp.id)),
                    None,
                    &format!("{}: {}%", tr("Scale"), disp.scale_pct),
                    Tone::Quiet,
                    can_control,
                    tv,
                );
                if scale_btn.clicked() && can_control {
                    let next_idx = SCALE_STEPS
                        .iter()
                        .position(|&s| s == disp.scale_pct)
                        .map_or(0, |pos| (pos + 1) % SCALE_STEPS.len());
                    disp.scale_pct = SCALE_STEPS[next_idx];
                }

                let scale_minus = work_button(
                    ui,
                    Id::unique(("work-display-scale-minus", disp.id)),
                    None,
                    &format!("{} −", tr("Scale")),
                    Tone::Quiet,
                    can_control && disp.scale_pct > WorkDisplayEntry::MIN_SCALE_PCT,
                    tv,
                );
                if scale_minus.clicked() && can_control {
                    disp.scale_pct = disp
                        .scale_pct
                        .saturating_sub(SCALE_FINE_STEP_PCT)
                        .max(WorkDisplayEntry::MIN_SCALE_PCT);
                }

                let scale_plus = work_button(
                    ui,
                    Id::unique(("work-display-scale-plus", disp.id)),
                    None,
                    &format!("{} +", tr("Scale")),
                    Tone::Quiet,
                    can_control && disp.scale_pct < WorkDisplayEntry::MAX_SCALE_PCT,
                    tv,
                );
                if scale_plus.clicked() && can_control {
                    disp.scale_pct = disp
                        .scale_pct
                        .saturating_add(SCALE_FINE_STEP_PCT)
                        .min(WorkDisplayEntry::MAX_SCALE_PCT);
                }

                let rot_btn = work_button(
                    ui,
                    Id::unique(("work-display-rotate", disp.id)),
                    Some(Icon::Refresh),
                    &format!("{}: {}", tr("Rotation"), tr(disp.orientation.label())),
                    Tone::Quiet,
                    can_control,
                    tv,
                );
                if rot_btn.clicked() && can_control {
                    disp.set_orientation_preserving_aspect(disp.orientation.next());
                }

                if show_multi_controls {
                    let left_btn = work_button(
                        ui,
                        Id::unique(("work-display-pos-left", disp.id)),
                        None,
                        "X −",
                        Tone::Quiet,
                        can_control,
                        tv,
                    );
                    if left_btn.clicked() && can_control {
                        disp.x = disp.x.saturating_sub(POSITION_NUDGE_PX);
                    }

                    let right_btn = work_button(
                        ui,
                        Id::unique(("work-display-pos-right", disp.id)),
                        None,
                        "X +",
                        Tone::Quiet,
                        can_control,
                        tv,
                    );
                    if right_btn.clicked() && can_control {
                        disp.x = disp.x.saturating_add(POSITION_NUDGE_PX);
                    }

                    let up_btn = work_button(
                        ui,
                        Id::unique(("work-display-pos-up", disp.id)),
                        None,
                        "Y −",
                        Tone::Quiet,
                        can_control,
                        tv,
                    );
                    if up_btn.clicked() && can_control {
                        disp.y = disp.y.saturating_sub(POSITION_NUDGE_PX);
                    }

                    let down_btn = work_button(
                        ui,
                        Id::unique(("work-display-pos-down", disp.id)),
                        None,
                        "Y +",
                        Tone::Quiet,
                        can_control,
                        tv,
                    );
                    if down_btn.clicked() && can_control {
                        disp.y = disp.y.saturating_add(POSITION_NUDGE_PX);
                    }

                    if !disp.primary {
                        let primary_btn = work_button(
                            ui,
                            Id::unique(("work-display-primary", disp.id)),
                            Some(Icon::Star),
                            tr("Set primary"),
                            Tone::Quiet,
                            can_control,
                            tv,
                        );
                        if primary_btn.clicked() && can_control {
                            make_primary = Some(disp.id);
                        }
                    }
                }
            });

            // Fine 1% custom scale slider covering the full 100..=500% host integer range.
            ui.add_space(space::XS);
            ui.add_enabled_ui(can_control, |ui| {
                ui.add(
                    egui::Slider::new(
                        &mut disp.scale_pct,
                        WorkDisplayEntry::MIN_SCALE_PCT..=WorkDisplayEntry::MAX_SCALE_PCT,
                    )
                    .suffix("%")
                    .text(tr("Custom scale")),
                );
            });
            if !multi_display {
                disp.normalize_single_panel();
            }
        }

        if let Some(target_id) = make_primary {
            for disp in &mut state.display_draft {
                disp.primary = disp.id == target_id;
            }
        }
    });
}
