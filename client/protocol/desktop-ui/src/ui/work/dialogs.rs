//! Confirmed lifecycle and application handoff dialogs for Nightjar 8.0 Workstation Mode.
//!
//! Uses opaque neutral surfaces with fine dividers and ruby accents (zero blur). Destructive or
//! disruptive actions (`RestartWorkstation`, `EndWorkstation`, `AppTransfer`) always focus Cancel
//! by default and require explicit user confirmation before emitting a [`WorkIntent`].

use egui::{
    Align, Context, Frame, Id, Label, Layout, Margin, RichText, Shape, Stroke, StrokeKind, Ui,
};
use rubylight_native_api::workstation::MAX_REAUTHORIZE_VIEWERS;

use crate::strings::{tr, trf};
use crate::theme::{
    self, ACCENT_TEXT, ERROR, ON_SURFACE, ON_SURFACE_VARIANT, OUTLINE, OUTLINE_VARIANT, SURFACE,
    SURFACE_LOW, SURFACE_LOWEST, high_contrast, regular, semibold, space, text,
};
use crate::ui::Icon;
use crate::ui::design_tokens as t;
use crate::ui::widgets::{Size, Tone, button_with};

use super::model::{PresentationMode, WorkIntent};

pub const WORK_DIALOG_MODAL_ID: &str = "work-lifecycle-modal";
pub const WORK_DIALOG_CANCEL_ID: &str = "work-dialog-cancel";
pub const WORK_DIALOG_CONFIRM_RESTART_ID: &str = "work-dialog-confirm-restart";
pub const WORK_DIALOG_CONFIRM_END_ID: &str = "work-dialog-confirm-end";
pub const WORK_DIALOG_CONFIRM_TRANSFER_ID: &str = "work-dialog-confirm-transfer";
pub const WORK_DIALOG_CONFIRM_DESKTOP_SHARING_ID: &str = "work-dialog-confirm-desktop-sharing";
pub const WORK_DIALOG_REAUTHORIZE_DESKTOP_SHARING_ID: &str =
    "work-dialog-reauthorize-desktop-sharing";
pub const WORK_DIALOG_SEPARATE_INSTANCE_ID: &str = "work-dialog-separate-instance";
pub const WORK_DIALOG_TRANSFER_CLOSE_ID: &str = "work-dialog-transfer-close";

/// Pending confirmation dialog inside the Work destination or stream toolbar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkDialog {
    /// Confirmed restart of workstation applications only (never reboots the PC).
    RestartWorkstation {
        expected_generation: u64,
        expected_revision: u64,
        affected_apps: Vec<String>,
    },
    /// Distinct confirmed sign-out of the workstation session, warning about unsaved documents.
    EndWorkstation {
        expected_generation: u64,
        expected_revision: u64,
        running_apps: Vec<String>,
    },
    /// Explicit handoff confirmation distinguishing separate instance vs document/session transfer.
    AppTransfer {
        app_id: u64,
        app_name: String,
        document_hint: Option<String>,
        affects_original: String,
        close_original_after_verify: bool,
    },
    /// Explicit confirmation before switching from App windows to Full Desktop or Single Monitor
    /// while viewers watch, bound to the exact generation, revision, target, and viewer visit IDs.
    ConfirmDesktopSharing {
        expected_generation: u64,
        expected_revision: u64,
        target: PresentationMode,
        viewer_visit_ids: Vec<u64>,
        viewer_count: usize,
        viewer_names: Vec<String>,
    },
}

/// Manages one active Work confirmation dialog with Cancel focused by default on open.
#[derive(Clone, Debug, Default)]
pub struct WorkDialogState {
    active: Option<WorkDialog>,
    focus_cancel: bool,
}

impl WorkDialogState {
    pub fn open(&mut self, dialog: WorkDialog) {
        self.active = Some(dialog);
        self.focus_cancel = true;
    }

    pub fn close(&mut self) {
        self.active = None;
        self.focus_cancel = false;
    }

    pub fn is_open(&self) -> bool {
        self.active.is_some()
    }

    pub fn active(&self) -> Option<&WorkDialog> {
        self.active.as_ref()
    }

    /// Draws the active modal dialog if present and appends any confirmed [`WorkIntent`].
    pub fn show(&mut self, ctx: &Context, intents: &mut Vec<WorkIntent>) {
        let Some(mut dialog) = self.active.take() else {
            return;
        };
        let focus_cancel = std::mem::take(&mut self.focus_cancel);
        let screen = ctx.content_rect();
        let margin = crate::ui::DIALOG_MARGIN;
        let inner_width = (screen.width() - 2.0 * (margin + space::M)).clamp(240.0, 480.0);

        let mut cancelled = false;
        let mut emitted: Option<WorkIntent> = None;

        let modal = egui::Modal::new(Id::unique(WORK_DIALOG_MODAL_ID))
            .backdrop_color(t::COLOR_PAGE_DIM)
            .frame(Frame::new().inner_margin(Margin::ZERO))
            .show(ctx, |ui| {
                opaque_modal_surface(ui, margin, |ui| {
                    ui.set_width(inner_width);
                    match &mut dialog {
                        WorkDialog::RestartWorkstation {
                            expected_generation,
                            expected_revision,
                            affected_apps,
                        } => {
                            dialog_heading(ui, Icon::Refresh, *ACCENT_TEXT, tr("Restart workstation"));
                            ui.add_space(space::S);
                            body_text(
                                ui,
                                tr("Restarts workstation applications only and never reboots the PC."),
                                *ON_SURFACE,
                            );
                            ui.add_space(space::XS);
                            body_text(
                                ui,
                                tr("Save any open work before restarting. The local PC desktop and running games stay untouched."),
                                *ON_SURFACE_VARIANT,
                            );
                            ui.add_space(space::M);
                            app_list_box(ui, tr("Affected workstation apps"), affected_apps);
                            ui.add_space(space::L);
                            ui.separator();
                            ui.add_space(space::M);
                            let (cancel, confirm) = confirm_button_row(
                                ui,
                                focus_cancel,
                                WORK_DIALOG_CONFIRM_RESTART_ID,
                                tr("Restart workstation"),
                                Tone::Primary,
                            );
                            if cancel {
                                cancelled = true;
                            } else if confirm {
                                emitted = Some(WorkIntent::RestartConfirmed {
                                    expected_generation: *expected_generation,
                                    expected_revision: *expected_revision,
                                });
                            }
                        }
                        WorkDialog::EndWorkstation {
                            expected_generation,
                            expected_revision,
                            running_apps,
                        } => {
                            dialog_heading(ui, Icon::Power, *ERROR, tr("End workstation"));
                            ui.add_space(space::S);
                            body_text(
                                ui,
                                tr("Sign out of the workstation session? Unsaved documents will be lost."),
                                *ON_SURFACE,
                            );
                            ui.add_space(space::XS);
                            body_text(
                                ui,
                                tr("Use Disconnect instead if you want to leave your work running in the background."),
                                *ON_SURFACE_VARIANT,
                            );
                            if !running_apps.is_empty() {
                                ui.add_space(space::M);
                                app_list_box(ui, tr("Open workstation apps"), running_apps);
                            }
                            ui.add_space(space::L);
                            ui.separator();
                            ui.add_space(space::M);
                            let (cancel, confirm) = confirm_button_row(
                                ui,
                                focus_cancel,
                                WORK_DIALOG_CONFIRM_END_ID,
                                tr("End workstation"),
                                Tone::Danger,
                            );
                            if cancel {
                                cancelled = true;
                            } else if confirm {
                                emitted = Some(WorkIntent::EndConfirmed {
                                    expected_generation: *expected_generation,
                                    expected_revision: *expected_revision,
                                });
                            }
                        }
                        WorkDialog::AppTransfer {
                            app_id,
                            app_name,
                            document_hint,
                            affects_original,
                            close_original_after_verify,
                        } => {
                            dialog_heading(
                                ui,
                                Icon::App,
                                *ACCENT_TEXT,
                                &trf("Open or transfer {}", &[app_name]),
                            );
                            ui.add_space(space::S);
                            body_text(
                                ui,
                                tr("Separate instance is the default. Document handoff opens the work in the workstation and verifies it before offering to close the original on the PC."),
                                *ON_SURFACE,
                            );
                            if let Some(doc) = document_hint.as_deref().filter(|s| !s.is_empty()) {
                                ui.add_space(space::S);
                                body_text(
                                    ui,
                                    &trf("Document or session: {}", &[&doc]),
                                    *ON_SURFACE,
                                );
                            }
                            if !affects_original.is_empty() {
                                ui.add_space(space::XS);
                                body_text(ui, affects_original, *ON_SURFACE_VARIANT);
                            }
                            ui.add_space(space::M);
                            ui.add_enabled_ui(false, |ui| {
                                *close_original_after_verify = false;
                                let checkbox = ui.add(
                                    egui::Checkbox::new(
                                        close_original_after_verify,
                                        RichText::new(tr("Close original on PC after verifying handoff"))
                                            .font(regular(text::LABEL))
                                            .color(*ON_SURFACE_VARIANT),
                                    ),
                                );
                                checkbox.widget_info(|| {
                                    egui::WidgetInfo::selected(
                                        egui::Role::CheckBox,
                                        false,
                                        *close_original_after_verify,
                                        tr("Close original on PC after verifying handoff"),
                                    )
                                });
                                // Keep a predictable id for tests and keyboard navigation.
                                let _ = Id::unique(WORK_DIALOG_TRANSFER_CLOSE_ID);
                            });
                            ui.add_space(space::XS);
                            body_text(
                                ui,
                                tr("Automatic close of the original window on the physical PC is not supported by this host yet."),
                                *ON_SURFACE_VARIANT,
                            );
                            ui.add_space(space::L);
                            ui.separator();
                            ui.add_space(space::M);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(space::S, space::S);
                                let cancel_resp = button_with(
                                    ui,
                                    Some(Id::unique(WORK_DIALOG_CANCEL_ID)),
                                    None,
                                    tr("Cancel"),
                                    None,
                                    Tone::Quiet,
                                    dialog_button_size(),
                                );
                                if focus_cancel {
                                    cancel_resp.request_focus();
                                    cancel_resp.scroll_to_me(None);
                                }
                                if cancel_resp.clicked() {
                                    cancelled = true;
                                }
                                let separate_resp = button_with(
                                    ui,
                                    Some(Id::unique(WORK_DIALOG_SEPARATE_INSTANCE_ID)),
                                    None,
                                    tr("Open separate instance"),
                                    None,
                                    Tone::Quiet,
                                    dialog_button_size(),
                                );
                                if separate_resp.clicked() {
                                    emitted = Some(WorkIntent::LaunchApp { app_id: *app_id });
                                }
                                let transfer_resp = button_with(
                                    ui,
                                    Some(Id::unique(WORK_DIALOG_CONFIRM_TRANSFER_ID)),
                                    None,
                                    tr("Transfer to Work"),
                                    None,
                                    Tone::Primary,
                                    dialog_button_size(),
                                );
                                if transfer_resp.clicked() {
                                    emitted = Some(WorkIntent::TransferApp {
                                        app_id: *app_id,
                                        close_original_after_verify: *close_original_after_verify,
                                    });
                                }
                            });
                        }
                        WorkDialog::ConfirmDesktopSharing {
                            expected_generation,
                            expected_revision,
                            target,
                            viewer_visit_ids,
                            viewer_count,
                            viewer_names,
                        } => {
                            let heading = match target {
                                PresentationMode::SingleMonitor { .. } => {
                                    tr("Switch to monitor view while sharing?")
                                }
                                _ => tr("Switch to Full Desktop while sharing?"),
                            };
                            dialog_heading(ui, Icon::Monitor, *ERROR, heading);
                            ui.add_space(space::S);
                            let audience_msg = if *viewer_count == 1 {
                                tr("1 paired viewer is currently watching this workstation.")
                                    .to_owned()
                            } else {
                                trf(
                                    "{} paired viewers are currently watching this workstation.",
                                    &[&viewer_count.to_string()],
                                )
                            };
                            body_text(ui, &audience_msg, *ON_SURFACE);
                            ui.add_space(space::XS);
                            body_text(
                                ui,
                                tr("Disconnect attached viewers to keep background windows private, or explicitly keep and reauthorize only the listed viewers for Full Desktop."),
                                *ON_SURFACE_VARIANT,
                            );
                            if !viewer_names.is_empty() {
                                ui.add_space(space::M);
                                app_list_box(ui, tr("Current audience"), viewer_names);
                            }
                            ui.add_space(space::L);
                            ui.separator();
                            ui.add_space(space::M);
                            let mut unique_ids = std::collections::BTreeSet::new();
                            let can_reauthorize = !viewer_visit_ids.is_empty()
                                && viewer_visit_ids.len() <= MAX_REAUTHORIZE_VIEWERS
                                && viewer_visit_ids
                                    .iter()
                                    .all(|&vid| vid != 0 && unique_ids.insert(vid));
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(space::S, space::S);
                                let cancel_resp = button_with(
                                    ui,
                                    Some(Id::unique(WORK_DIALOG_CANCEL_ID)),
                                    None,
                                    tr("Cancel"),
                                    None,
                                    Tone::Quiet,
                                    dialog_button_size(),
                                );
                                if focus_cancel {
                                    cancel_resp.request_focus();
                                    cancel_resp.scroll_to_me(None);
                                }
                                if cancel_resp.clicked() {
                                    cancelled = true;
                                }
                                let reauth_resp = ui
                                    .add_enabled_ui(can_reauthorize, |ui| {
                                        button_with(
                                            ui,
                                            Some(Id::unique(
                                                WORK_DIALOG_REAUTHORIZE_DESKTOP_SHARING_ID,
                                            )),
                                            None,
                                            tr("Keep & reauthorize listed viewers"),
                                            None,
                                            Tone::Quiet,
                                            dialog_button_size(),
                                        )
                                    })
                                    .inner;
                                if reauth_resp.clicked() && can_reauthorize {
                                    emitted = Some(WorkIntent::ConfirmDesktopSwitch {
                                        target: *target,
                                        expected_generation: *expected_generation,
                                        expected_revision: *expected_revision,
                                        viewer_visit_ids: viewer_visit_ids.clone(),
                                        reauthorize_viewers: true,
                                    });
                                }
                                let disconnect_resp = button_with(
                                    ui,
                                    Some(Id::unique(WORK_DIALOG_CONFIRM_DESKTOP_SHARING_ID)),
                                    None,
                                    tr("Disconnect viewers & switch"),
                                    None,
                                    Tone::Danger,
                                    dialog_button_size(),
                                );
                                if disconnect_resp.clicked() {
                                    emitted = Some(WorkIntent::ConfirmDesktopSwitch {
                                        target: *target,
                                        expected_generation: *expected_generation,
                                        expected_revision: *expected_revision,
                                        viewer_visit_ids: viewer_visit_ids.clone(),
                                        reauthorize_viewers: false,
                                    });
                                }
                            });
                        }
                    }
                });
            });

        if let Some(intent) = emitted {
            intents.push(intent);
            return;
        }
        if !cancelled && !modal.should_close() {
            self.active = Some(dialog);
        }
    }
}

fn opaque_modal_surface(ui: &mut Ui, margin: f32, add: impl FnOnce(&mut Ui)) {
    let place = ui.painter().add(Shape::Noop);
    let rect = Frame::new()
        .inner_margin(Margin::same(margin as i8))
        .show(ui, add)
        .response
        .rect;
    let (fill, rim, stroke_w) = if high_contrast() {
        (*SURFACE_LOWEST, *OUTLINE, 2.0)
    } else {
        (*SURFACE_LOW, *OUTLINE_VARIANT, 1.0)
    };
    ui.painter().set(
        place,
        Shape::Vec(vec![
            Shape::rect_filled(rect, t::RADIUS_PANEL, fill),
            Shape::rect_stroke(
                rect,
                t::RADIUS_PANEL,
                Stroke::new(stroke_w, rim),
                StrokeKind::Inside,
            ),
        ]),
    );
}

fn dialog_heading(ui: &mut Ui, icon: Icon, icon_color: egui::Color32, title: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        let (area, _) =
            ui.allocate_exact_size(egui::Vec2::splat(text::TITLE), egui::Sense::hover());
        crate::ui::icons::paint(ui.painter(), icon, area, icon_color);
        ui.add(
            Label::new(
                RichText::new(title)
                    .font(theme::bold(text::TITLE))
                    .color(*ON_SURFACE),
            )
            .wrap(),
        );
    });
}

fn body_text(ui: &mut Ui, text_str: &str, color: egui::Color32) {
    ui.add(
        Label::new(
            RichText::new(text_str)
                .font(regular(text::BODY))
                .color(color),
        )
        .wrap(),
    );
}

fn app_list_box(ui: &mut Ui, heading: &str, apps: &[String]) {
    let place = ui.painter().add(Shape::Noop);
    let rect = Frame::new()
        .inner_margin(Margin::symmetric(space::M as i8, space::S as i8))
        .show(ui, |ui| {
            ui.set_width((ui.available_width()).max(0.0));
            ui.label(
                RichText::new(heading)
                    .font(semibold(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            ui.add_space(space::XS);
            if apps.is_empty() {
                ui.label(
                    RichText::new(tr("No running workstation apps reported."))
                        .font(regular(text::LABEL))
                        .color(*ON_SURFACE_VARIANT),
                );
            } else {
                for name in apps {
                    ui.label(
                        RichText::new(format!("• {name}"))
                            .font(regular(text::LABEL))
                            .color(*ON_SURFACE),
                    );
                }
            }
        })
        .response
        .rect;
    let fill = if high_contrast() {
        *SURFACE_LOWEST
    } else {
        *SURFACE
    };
    ui.painter().set(
        place,
        Shape::Vec(vec![
            Shape::rect_filled(rect, f32::from(theme::radius::CONTROL), fill),
            Shape::rect_stroke(
                rect,
                f32::from(theme::radius::CONTROL),
                Stroke::new(1.0, *OUTLINE_VARIANT),
                StrokeKind::Inside,
            ),
        ]),
    );
}

fn confirm_button_row(
    ui: &mut Ui,
    focus_cancel: bool,
    confirm_id: &'static str,
    confirm_label: &str,
    confirm_tone: Tone,
) -> (bool, bool) {
    let mut cancel_clicked = false;
    let mut confirm_clicked = false;
    let size = dialog_button_size();
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), size.height),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let confirm = button_with(
                ui,
                Some(Id::unique(confirm_id)),
                None,
                confirm_label,
                None,
                confirm_tone,
                size,
            );
            confirm_clicked = confirm.clicked();
            let cancel = button_with(
                ui,
                Some(Id::unique(WORK_DIALOG_CANCEL_ID)),
                None,
                tr("Cancel"),
                None,
                Tone::Quiet,
                size,
            );
            cancel_clicked = cancel.clicked();
            if focus_cancel {
                cancel.request_focus();
                cancel.scroll_to_me(None);
            }
        },
    );
    (cancel_clicked, confirm_clicked)
}

fn dialog_button_size() -> Size {
    Size {
        height: t::SIZE_TOUCH_MIN,
        radius: theme::radius::CONTROL,
        ..Size::CONTROL
    }
}
