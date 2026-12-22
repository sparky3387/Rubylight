//! Work Overview sub-view: PC readiness summary, controller & viewer roster, auth/approval
//! notices, explicit Start/Resume/Watch/Continue here actions, recent workspaces, and the live
//! `WorkspacePanel`.
//!
//! Viewing or restoring this tab never auto-starts a stream.

use egui::{Id, Label, Margin, RichText, Ui, vec2};
use nightjar_policy::workstation::panel::{State as PanelState, WorkspaceUi};
use rubylight_native_api::workspace::Template;

use crate::hosts::Host;
use crate::strings::{en, tr, trf};
use crate::theme::{
    ACCENT_TEXT, ERROR, MOON, OK, ON_MOON, ON_SURFACE, ON_SURFACE_VARIANT, SURFACE_HIGH, WARN,
    bold, regular, semibold, space, text,
};
use crate::ui::Icon;
use crate::ui::design_tokens as t;
use crate::ui::widgets::Tone;

use super::dialogs::WorkDialog;
use super::model::{PresentationMode, ViewerChoices, WorkHostState, WorkIntent, WorkSessionPhase};
use super::{WorkUiState, badge, section_heading, work_button, work_card};

pub const ACTION_START_ID: &str = "work-action-start";
pub const ACTION_RESUME_ID: &str = "work-action-resume";
pub const ACTION_WATCH_ID: &str = "work-action-watch";
pub const ACTION_HANDOFF_ID: &str = "work-action-handoff";
pub const ACTION_DISCONNECT_ID: &str = "work-action-disconnect";
pub const ACTION_RESTART_ID: &str = "work-action-restart";
pub const ACTION_END_ID: &str = "work-action-end";
pub const ACTION_REFRESH_ID: &str = "work-action-refresh";
pub const OVERVIEW_MODE_DESKTOP_ID: &str = "work-overview-mode-desktop";
pub const OVERVIEW_MODE_APPS_ID: &str = "work-overview-mode-apps";
pub const INVITE_INPUT_ID: &str = "work-overview-invite-input";
pub const INVITE_SUBMIT_ID: &str = "work-overview-invite-submit";

pub fn show(
    state: &mut WorkUiState,
    ui: &mut Ui,
    pc: &Host,
    work: &WorkHostState,
    workspace_panel: &mut crate::workspaces::WorkspacePanel,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    let connection = pc
        .native
        .workspace
        .as_deref()
        .map(|session| session as &dyn WorkspaceUi);
    show_readiness_and_actions(state, ui, work, tv, intents);
    ui.add_space(space::M);
    show_members_card(state, ui, pc, work, tv, intents);
    ui.add_space(space::M);
    show_recent_workspaces_card(ui, work, connection.is_some(), tv, intents);

    // Integrate the controller-bound WorkspacePanel cleanly when attached.
    if connection.is_some() {
        ui.add_space(space::M);
        workspace_panel.show_on_page(ui, connection, |ui, panel_state| {
            if matches!(panel_state, PanelState::Ready | PanelState::Saving) {
                badge(ui, tr("Workspaces synced"), *OK, *ON_MOON);
                ui.add_space(space::S);
            }
        });
    } else {
        workspace_panel.show_bound(ui, None);
    }
}

fn show_readiness_and_actions(
    state: &mut WorkUiState,
    ui: &mut Ui,
    work: &WorkHostState,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    work_card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
            let (phase_label, phase_bg, phase_fg) = phase_badge(work.phase);
            badge(ui, tr(phase_label), phase_bg, phase_fg);
            if work.readiness.isolation_verified {
                badge(ui, tr("Isolation verified"), *OK, *ON_MOON);
            } else {
                badge(ui, tr("Isolation unverified"), *WARN, *ON_MOON);
            }
            if work.grants.wan {
                badge(ui, tr("WAN granted"), *SURFACE_HIGH, *ON_SURFACE);
            }
        });

        ui.add_space(space::S);
        let summary = if work.readiness.summary.is_empty() {
            default_phase_summary(work.phase)
        } else {
            tr(&work.readiness.summary)
        };
        ui.add(
            Label::new(
                RichText::new(summary)
                    .font(bold(text::TITLE))
                    .color(*ON_SURFACE),
            )
            .wrap(),
        );

        let provider_label = if work.readiness.session_provider.is_empty() {
            if work.readiness.isolation_verified {
                tr("Verified workstation")
            } else {
                ""
            }
        } else {
            tr(&work.readiness.session_provider)
        };
        let meta_parts: Vec<&str> = [
            work.readiness.windows_edition.as_str(),
            provider_label,
            work.readiness.encoder.as_str(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect();
        if !meta_parts.is_empty() {
            ui.add_space(space::XS);
            ui.add(
                Label::new(
                    RichText::new(meta_parts.join(" · "))
                        .font(regular(text::LABEL))
                        .color(*ON_SURFACE_VARIANT),
                )
                .wrap(),
            );
        }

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

        // Local auth / host approval notices before starting.
        if work.grants.local_auth_required {
            ui.add_space(space::S);
            ui.add(
                Label::new(
                    RichText::new(tr("Local biometric or PIN verification on this device is required before attaching."))
                        .font(regular(text::LABEL))
                        .color(*WARN),
                )
                .wrap(),
            );
        }
        if work.grants.approval_required {
            ui.add_space(space::XS);
            ui.add(
                Label::new(
                    RichText::new(tr("Local approval on the PC is required before starting, resuming, or taking control."))
                        .font(regular(text::LABEL))
                        .color(*WARN),
                )
                .wrap(),
            );
        }

        // V1: Render localized readiness checks cleanly (either explicit items or derived from host status).
        let localized_checks = build_localized_readiness_checks(work);
        if !localized_checks.is_empty() {
            ui.add_space(space::S);
            for (ready, label, detail) in localized_checks {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    let (mark, color) = if ready { ("●", *OK) } else { ("▲", *ERROR) };
                    ui.label(RichText::new(mark).font(semibold(text::LABEL)).color(color));
                    ui.label(
                        RichText::new(label)
                            .font(semibold(text::LABEL))
                            .color(*ON_SURFACE),
                    );
                    if let Some(detail) = detail.as_deref().filter(|s| !s.is_empty()) {
                        ui.label(
                            RichText::new(detail)
                                .font(regular(text::CAPTION))
                                .color(*ON_SURFACE_VARIANT),
                        );
                    }
                });
            }
        }

        let next_step_text = work
            .readiness
            .next_step
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(tr)
            .or_else(|| {
                let needs_remediation = work.phase == WorkSessionPhase::Blocked
                    || (work.phase == WorkSessionPhase::Active && !work.readiness.ready);
                needs_remediation.then(|| {
                    tr("Check Rubylight Console -> Workstations on the PC to verify isolation and grants.")
                })
            });
        if let Some(next_step) = next_step_text {
            ui.add_space(space::S);
            ui.add(
                Label::new(
                    RichText::new(trf("Next step: {}", &[&next_step]))
                        .font(regular(text::LABEL))
                        .color(*ON_SURFACE_VARIANT),
                )
                .wrap(),
            );
        }

        ui.add_space(space::M);
        ui.separator();
        ui.add_space(space::M);

        // Primary session actions: explicit user click/Enter only (never auto-triggered).
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::S);

            match work.phase {
                WorkSessionPhase::Idle | WorkSessionPhase::Ended => {
                    if work.grants.can_control() {
                        let start = work_button(
                            ui,
                            Id::unique(ACTION_START_ID),
                            Some(Icon::Play),
                            tr("Start"),
                            Tone::Primary,
                            true,
                            tv,
                        );
                        if start.clicked() {
                            intents.push(WorkIntent::Start);
                        }
                    } else if work.grants.can_watch() {
                        ui.label(
                            RichText::new(tr("Waiting for a controller to start a workstation session."))
                                .font(regular(text::LABEL))
                                .color(*ON_SURFACE_VARIANT),
                        );
                    }
                }
                WorkSessionPhase::Detached => {
                    if work.grants.can_control() {
                        let resume = work_button(
                            ui,
                            Id::unique(ACTION_RESUME_ID),
                            Some(Icon::Play),
                            tr("Resume"),
                            Tone::Primary,
                            true,
                            tv,
                        );
                        if resume.clicked() {
                            intents.push(WorkIntent::Resume);
                        }
                    } else if work.grants.can_watch() {
                        ui.label(
                            RichText::new(tr("Waiting for a controller to resume the workstation session."))
                                .font(regular(text::LABEL))
                                .color(*ON_SURFACE_VARIANT),
                        );
                    }
                }
                WorkSessionPhase::Active => {
                    if work.self_is_controller() {
                        let disconnect = work_button(
                            ui,
                            Id::unique(ACTION_DISCONNECT_ID),
                            Some(Icon::Unlink),
                            tr("Disconnect"),
                            Tone::Primary,
                            true,
                            tv,
                        )
                        .on_hover_text(tr("Leaves your workstation running on the PC."));
                        if disconnect.clicked() {
                            intents.push(WorkIntent::Disconnect);
                        }
                        let restart = work_button(
                            ui,
                            Id::unique(ACTION_RESTART_ID),
                            Some(Icon::Refresh),
                            tr("Restart workstation"),
                            Tone::Quiet,
                            true,
                            tv,
                        );
                        if restart.clicked() {
                            state.open_dialog(WorkDialog::RestartWorkstation {
                                expected_generation: work.generation,
                                expected_revision: work.revision,
                                affected_apps: work.running_app_names(),
                            });
                        }
                        let end = work_button(
                            ui,
                            Id::unique(ACTION_END_ID),
                            Some(Icon::Power),
                            tr("End workstation"),
                            Tone::Danger,
                            true,
                            tv,
                        );
                        if end.clicked() {
                            state.open_dialog(WorkDialog::EndWorkstation {
                                expected_generation: work.generation,
                                expected_revision: work.revision,
                                running_apps: work.running_app_names(),
                            });
                        }
                    } else {
                        if work.grants.can_control() && !work.self_is_viewer() {
                            let handoff = work_button(
                                ui,
                                Id::unique(ACTION_HANDOFF_ID),
                                Some(Icon::Link),
                                tr("Continue here"),
                                Tone::Primary,
                                work.readiness.ready,
                                tv,
                            );
                            if handoff.clicked() && work.readiness.ready {
                                intents.push(WorkIntent::Handoff);
                            }
                        }
                        if work.self_is_viewer() {
                            let disconnect = work_button(
                                ui,
                                Id::unique(ACTION_DISCONNECT_ID),
                                Some(Icon::Unlink),
                                tr("Disconnect"),
                                Tone::Quiet,
                                true,
                                tv,
                            );
                            if disconnect.clicked() {
                                intents.push(WorkIntent::Disconnect);
                            }
                        } else if work.grants.can_watch() {
                            let watch = work_button(
                                ui,
                                Id::unique(ACTION_WATCH_ID),
                                Some(Icon::Eye),
                                tr("Watch"),
                                if work.grants.can_control() {
                                    Tone::Quiet
                                } else {
                                    Tone::Primary
                                },
                                work.readiness.ready,
                                tv,
                            );
                            if watch.clicked() && work.readiness.ready {
                                intents.push(WorkIntent::Watch);
                            }
                        }
                    }
                }
                WorkSessionPhase::Checking | WorkSessionPhase::Starting => {
                    ui.label(
                        RichText::new(tr("Verifying workstation boundaries…"))
                            .font(regular(text::LABEL))
                            .color(*ON_SURFACE_VARIANT),
                    );
                }
                WorkSessionPhase::Blocked => {
                    ui.label(
                        RichText::new(tr("Delivery stopped because isolation or authorization changed. Check the PC before resuming."))
                            .font(regular(text::LABEL))
                            .color(*ERROR),
                    );
                }
            }

            let refresh = work_button(
                ui,
                Id::unique(ACTION_REFRESH_ID),
                Some(Icon::Refresh),
                tr("Refresh status"),
                Tone::Quiet,
                true,
                tv,
            );
            if refresh.clicked() {
                intents.push(WorkIntent::RefreshStatus);
            }
        });

        if work.self_is_controller() || work.self_is_viewer() {
            ui.add_space(space::XS);
            ui.label(
                RichText::new(tr(
                    "Disconnect leaves work running on the PC. End workstation signs out.",
                ))
                .font(regular(text::CAPTION))
                .color(*ON_SURFACE_VARIANT),
            );
        }

        if work.phase == WorkSessionPhase::Active
            && work.grants.can_control()
            && work.self_is_controller()
        {
            ui.add_space(space::S);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                ui.label(
                    RichText::new(tr("Presentation"))
                        .font(semibold(text::LABEL))
                        .color(*ON_SURFACE_VARIANT),
                );
                let desktop_selected = matches!(work.presentation, PresentationMode::Desktop);
                let apps_selected = matches!(work.presentation, PresentationMode::AppWindows);
                let can_desktop = work.capabilities.desktop_presentation;
                let can_multi_app = work.capabilities.multi_app;

                let desktop_btn = work_button(
                    ui,
                    Id::unique(OVERVIEW_MODE_DESKTOP_ID),
                    Some(Icon::Monitor),
                    tr("Full Desktop"),
                    if desktop_selected {
                        Tone::Selected
                    } else {
                        Tone::Quiet
                    },
                    can_desktop || desktop_selected,
                    tv,
                );
                if desktop_btn.clicked() && can_desktop && !desktop_selected {
                    let non_self: Vec<_> = work.viewers.iter().filter(|v| !v.is_self).collect();
                    if !non_self.is_empty() {
                        state.open_dialog(WorkDialog::ConfirmDesktopSharing {
                            expected_generation: work.generation,
                            expected_revision: work.revision,
                            target: PresentationMode::Desktop,
                            viewer_visit_ids: non_self.iter().map(|v| v.visit_id).collect(),
                            viewer_count: non_self.len(),
                            viewer_names: non_self.iter().map(|v| v.device.clone()).collect(),
                        });
                    } else {
                        intents.push(WorkIntent::SwitchPresentation(PresentationMode::Desktop));
                    }
                }

                let apps_btn = work_button(
                    ui,
                    Id::unique(OVERVIEW_MODE_APPS_ID),
                    Some(Icon::App),
                    tr("App windows"),
                    if apps_selected {
                        Tone::Selected
                    } else {
                        Tone::Quiet
                    },
                    can_multi_app || apps_selected,
                    tv,
                );
                if apps_btn.clicked() && can_multi_app && !apps_selected {
                    intents.push(WorkIntent::SwitchPresentation(PresentationMode::AppWindows));
                }
                if !can_desktop {
                    badge(
                        ui,
                        tr("Desktop presentation unavailable on host"),
                        *SURFACE_HIGH,
                        *ON_SURFACE_VARIANT,
                    );
                }
                if !can_multi_app {
                    badge(
                        ui,
                        tr("Multi-app windows unavailable on host"),
                        *SURFACE_HIGH,
                        *ON_SURFACE_VARIANT,
                    );
                }
            });
        }
    });
}

fn show_members_card(
    state: &mut WorkUiState,
    ui: &mut Ui,
    pc: &Host,
    work: &WorkHostState,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Controller and audience"),
            Some(tr(
                "One remote input owner at a time. Additional authorized devices can watch read-only.",
            )),
        );
        ui.add_space(space::S);

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            ui.label(
                RichText::new(tr("Controller:"))
                    .font(semibold(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            if let Some(controller) = &work.controller {
                let name = if controller.is_self {
                    trf("{} (this device)", &[&controller.device])
                } else {
                    controller.device.clone()
                };
                ui.label(
                    RichText::new(name)
                        .font(semibold(text::LABEL))
                        .color(*ON_SURFACE),
                );
                if !controller.since_label.is_empty() {
                    ui.label(
                        RichText::new(tr(&controller.since_label))
                            .font(regular(text::CAPTION))
                            .color(*ON_SURFACE_VARIANT),
                    );
                }
            } else {
                ui.label(
                    RichText::new(tr("None attached"))
                        .font(regular(text::LABEL))
                        .color(*ON_SURFACE_VARIANT),
                );
            }
        });

        ui.add_space(space::S);
        ui.label(
            RichText::new(trf("Viewers ({})", &[&work.viewers.len().to_string()]))
                .font(semibold(text::LABEL))
                .color(*ON_SURFACE_VARIANT),
        );
        if work.viewers.is_empty() {
            ui.label(
                RichText::new(tr("No viewers attached."))
                    .font(regular(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
        } else {
            for viewer in &work.viewers {
                ui.add_space(space::XS);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    let label = if viewer.is_self {
                        trf("{} (this device)", &[&viewer.device])
                    } else {
                        viewer.device.clone()
                    };
                    ui.label(
                        RichText::new(label)
                            .font(semibold(text::LABEL))
                            .color(*ON_SURFACE),
                    );
                    if !viewer.since_label.is_empty() {
                        ui.label(
                            RichText::new(tr(&viewer.since_label))
                                .font(regular(text::CAPTION))
                                .color(*ON_SURFACE_VARIANT),
                        );
                    }
                    if work.grants.can_control()
                        && work.self_is_controller()
                        && !viewer.is_self
                        && viewer.visit_id != 0
                    {
                        let remove = work_button(
                            ui,
                            Id::unique(("work-overview-remove-viewer", viewer.visit_id)),
                            Some(Icon::Close),
                            tr("Remove"),
                            Tone::Danger,
                            true,
                            tv,
                        );
                        if remove.clicked() {
                            intents.push(WorkIntent::RemoveViewer {
                                visit_id: viewer.visit_id,
                            });
                        }
                    }
                });
            }
        }

        if work.phase == WorkSessionPhase::Active
            && work.grants.can_control()
            && work.self_is_controller()
            && state
                .active_attachment()
                .is_some_and(|tag| tag.host_id == pc.id && tag.generation == work.generation)
        {
            ui.add_space(space::M);
            ui.separator();
            ui.add_space(space::S);
            state.viewers.show(ui, &work.viewer_choices, tv, intents);
            state.browser.show(ui, pc, work, tv, intents);
        } else {
            state.viewers = ViewerPicker::default();
        }
    });
}

#[derive(Clone, Default)]
pub(super) struct ViewerPicker {
    expanded: bool,
    manual_key: String,
}

impl std::fmt::Debug for ViewerPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewerPicker")
            .field("expanded", &self.expanded)
            .finish_non_exhaustive()
    }
}

impl ViewerPicker {
    fn show(
        &mut self,
        ui: &mut Ui,
        choices: &ViewerChoices,
        tv: bool,
        intents: &mut Vec<WorkIntent>,
    ) {
        ui.horizontal_wrapped(|ui| {
            if work_button(
                ui,
                Id::unique("work-viewer-picker"),
                Some(Icon::Plus),
                tr("Invite viewer"),
                Tone::Quiet,
                true,
                tv,
            )
            .clicked()
            {
                self.expanded = !self.expanded;
                self.manual_key.clear();
                if self.expanded {
                    intents.push(WorkIntent::RefreshViewers);
                }
            }
            if self.expanded
                && work_button(
                    ui,
                    Id::unique("work-viewer-refresh"),
                    Some(Icon::Refresh),
                    tr("Refresh"),
                    Tone::Quiet,
                    true,
                    tv,
                )
                .clicked()
            {
                intents.push(WorkIntent::RefreshViewers);
            }
        });
        if !self.expanded {
            return;
        }
        ui.add_space(space::XS);
        match choices {
            ViewerChoices::Unloaded => {
                ui.label(tr("Loading…"));
            }
            ViewerChoices::Manual => self.manual(ui, tv, intents),
            ViewerChoices::Devices(devices) if devices.is_empty() => {
                ui.add(Label::new(tr("No paired devices are available to invite.")).wrap());
            }
            ViewerChoices::Devices(devices) => {
                ui.add(
                    Label::new(
                        RichText::new(tr("On the invited device, choose Watch within 60 seconds."))
                            .font(regular(text::LABEL))
                            .color(*ON_SURFACE_VARIANT),
                    )
                    .wrap(),
                );
                for device in devices {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                        ui.add(
                            Label::new(
                                RichText::new(&device.name)
                                    .font(semibold(text::LABEL))
                                    .color(*ON_SURFACE),
                            )
                            .wrap(),
                        );
                        if device.invited {
                            badge(ui, tr("Invited"), *SURFACE_HIGH, *ON_SURFACE_VARIANT);
                        }
                        if work_button(
                            ui,
                            Id::unique(("work-viewer-invite", &device.device)),
                            Some(Icon::Plus),
                            if device.invited {
                                tr("Invite again")
                            } else {
                                tr("Invite")
                            },
                            Tone::Quiet,
                            true,
                            tv,
                        )
                        .clicked()
                        {
                            intents.push(WorkIntent::InviteViewer {
                                device: device.device.clone(),
                            });
                        }
                    });
                }
            }
        }
    }

    fn manual(&mut self, ui: &mut Ui, tv: bool, intents: &mut Vec<WorkIntent>) {
        let label = ui.add(Label::new(tr("Paired device key to invite as viewer")).wrap());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
            let edit = egui::TextEdit::singleline(&mut self.manual_key)
                .id(Id::unique(INVITE_INPUT_ID))
                .char_limit(256)
                .min_size(vec2(220.0_f32.min(ui.available_width()), t::SIZE_TOUCH_MIN))
                .margin(Margin::symmetric(10, 8));
            ui.add(edit).labelled_by(label.id);
            let trimmed = self.manual_key.trim();
            if work_button(
                ui,
                Id::unique(INVITE_SUBMIT_ID),
                Some(Icon::Plus),
                tr("Invite"),
                Tone::Quiet,
                !trimmed.is_empty(),
                tv,
            )
            .clicked()
                && !trimmed.is_empty()
            {
                let device = trimmed.to_owned();
                self.manual_key.clear();
                intents.push(WorkIntent::InviteViewer { device });
            }
        });
    }
}

fn show_recent_workspaces_card(
    ui: &mut Ui,
    work: &WorkHostState,
    workspace_attached: bool,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Recent workspaces"),
            Some(tr(
                "Named arrangements of approved apps and displays. Restoring never runs without confirmation.",
            )),
        );
        ui.add_space(space::S);
        if work.recent_workspaces.is_empty() {
            ui.label(
                RichText::new(tr("No recent workspaces yet."))
                    .font(regular(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            return;
        }
        if !workspace_attached {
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
                        "Workspace restore requires an active workspace catalog connection on this host.",
                    ))
                    .font(regular(text::CAPTION))
                    .color(*ON_SURFACE_VARIANT),
                )
                .wrap(),
            );
            ui.add_space(space::S);
        }
        let restore_usable = work.readiness.ready && workspace_attached;
        for ws in &work.recent_workspaces {
            ui.add_space(space::XS);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                ui.label(
                    RichText::new(&ws.name)
                        .font(semibold(text::CARD_TITLE))
                        .color(*ON_SURFACE),
                );
                badge(
                    ui,
                    tr(template_label(ws.template)),
                    *SURFACE_HIGH,
                    *ON_SURFACE,
                );
                let apps_txt = if ws.apps == 1 {
                    tr("1 app").to_owned()
                } else {
                    trf("{} apps", &[&ws.apps.to_string()])
                };
                let displays_txt = if ws.displays == 1 {
                    tr("1 display").to_owned()
                } else {
                    trf("{} displays", &[&ws.displays.to_string()])
                };
                ui.label(
                    RichText::new(format!("{apps_txt} · {displays_txt}"))
                        .font(regular(text::CAPTION))
                        .color(*ON_SURFACE_VARIANT),
                );
                if work.grants.can_control() {
                    let restore = work_button(
                        ui,
                        Id::unique(("work-overview-restore-ws", ws.key.as_str())),
                        Some(Icon::Play),
                        tr("Restore"),
                        Tone::Quiet,
                        restore_usable,
                        tv,
                    );
                    if restore.clicked() && restore_usable {
                        intents.push(WorkIntent::RestoreWorkspace {
                            key: ws.key.clone(),
                        });
                    }
                }
            });
        }
    });
}

fn phase_badge(phase: WorkSessionPhase) -> (&'static str, egui::Color32, egui::Color32) {
    match phase {
        WorkSessionPhase::Idle => (en("Ready to start"), *SURFACE_HIGH, *ON_SURFACE),
        WorkSessionPhase::Checking => (en("Checking"), *SURFACE_HIGH, *ON_SURFACE),
        WorkSessionPhase::Starting => (en("Starting"), *MOON, *ON_MOON),
        WorkSessionPhase::Active => (en("Active"), *OK, *ON_MOON),
        WorkSessionPhase::Detached => (en("Running (detached)"), *MOON, *ON_MOON),
        WorkSessionPhase::Blocked => (en("Blocked"), *ERROR, *ON_MOON),
        WorkSessionPhase::Ended => (en("Ended"), *SURFACE_HIGH, *ON_SURFACE_VARIANT),
    }
}

fn build_localized_readiness_checks(work: &WorkHostState) -> Vec<(bool, String, Option<String>)> {
    if !work.readiness.checks.is_empty() {
        return work
            .readiness
            .checks
            .iter()
            .map(|c| {
                (
                    c.ready,
                    tr(&c.label).to_owned(),
                    c.detail.as_deref().map(|d| tr(d).to_owned()),
                )
            })
            .collect();
    }
    let display_count = if work.readiness.display_count > 0 {
        work.readiness.display_count
    } else {
        work.displays.len() as u32
    };
    let mut checks = vec![(
        work.readiness.isolation_verified,
        tr("Session isolation").to_owned(),
        Some(
            if work.readiness.isolation_verified {
                tr("Verified by host")
            } else {
                tr("Verification required on PC")
            }
            .to_owned(),
        ),
    )];
    if matches!(
        work.phase,
        WorkSessionPhase::Active | WorkSessionPhase::Detached
    ) {
        let displays_detail = if display_count == 1 {
            tr("1 virtual display").to_owned()
        } else {
            trf("{} virtual displays", &[&display_count.to_string()])
        };
        checks.push((
            work.readiness.ready,
            tr("Workstation displays").to_owned(),
            Some(displays_detail),
        ));
    }
    // M2: Match runtime.rs:1367–1381 honestly — never show green "Isolated child channel ready"
    // from host capability alone; require controller role, live grant, capability, AND bound channel!
    let has_cap = work.capabilities.security_key;
    let has_grant = work
        .grants
        .has_peripheral(super::model::PeripheralClass::SecurityKey);
    if has_cap || has_grant {
        let is_controller = work.self_is_controller();
        let is_viewer = work.self_is_viewer();
        let (ready, detail) = if !has_cap {
            (
                false,
                if !work.readiness.isolation_verified {
                    tr("Waiting for host isolation verification")
                } else {
                    tr("Unavailable on host")
                },
            )
        } else if is_viewer || !work.grants.can_control() {
            (false, tr("View-only · controller required"))
        } else if !has_grant {
            (false, tr("Not granted for this device"))
        } else if !is_controller || !work.readiness.webauthn_channel_bound {
            (false, tr("Pending controller channel negotiation"))
        } else {
            (true, tr("Isolated child channel ready"))
        };
        checks.push((
            ready,
            tr("Security keys (WebAuthn)").to_owned(),
            Some(detail.to_owned()),
        ));
    }
    checks
}

fn default_phase_summary(phase: WorkSessionPhase) -> &'static str {
    match phase {
        WorkSessionPhase::Idle => tr("Workstation ready to start"),
        WorkSessionPhase::Checking => tr("Checking workstation readiness"),
        WorkSessionPhase::Starting => tr("Starting workstation session"),
        WorkSessionPhase::Active => tr("Workstation session active"),
        WorkSessionPhase::Detached => tr("Workstation running in background"),
        WorkSessionPhase::Blocked => tr("Workstation paused for safety"),
        WorkSessionPhase::Ended => tr("Workstation ended · ready to start"),
    }
}

fn template_label(template: Template) -> &'static str {
    match template {
        Template::Development => en("Development"),
        Template::Office => en("Office"),
        Template::Creative => en("Creative"),
        Template::General => en("General"),
    }
}
