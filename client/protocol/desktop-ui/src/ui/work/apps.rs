//! Work Applications sub-view: search, pin, launch approved apps, create client shortcuts,
//! explicit app transfer/handoff confirmation, workstation-scoped Task Manager (PID + start-time
//! verified), and grant-gated Integrated Terminal launcher.

use egui::{Id, Label, Margin, RichText, Ui, vec2};

use crate::strings::{tr, trf};
use crate::theme::{
    ERROR, MOON, OK, ON_MOON, ON_SURFACE, ON_SURFACE_VARIANT, SURFACE_HIGH, WARN, regular,
    semibold, space, text,
};
use crate::ui::Icon;
use crate::ui::design_tokens as t;
use crate::ui::widgets::Tone;

use super::dialogs::WorkDialog;
use super::model::{
    AppHandoffPolicy, AppLaunchState, PresentationMode, WorkAppEntry, WorkHostState, WorkIntent,
    WorkProcessKind,
};
use super::{WorkUiState, badge, grant_locked_banner, section_heading, work_button, work_card};

pub const APP_SEARCH_ID: &str = "work-apps-search";
pub const OPEN_TERMINAL_ID: &str = "work-apps-open-terminal";
pub const APPS_MODE_DESKTOP_ID: &str = "work-apps-mode-desktop";
pub const APPS_MODE_APPS_ID: &str = "work-apps-mode-apps";

pub fn show(
    state: &mut WorkUiState,
    ui: &mut Ui,
    work: &WorkHostState,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    show_apps_card(state, ui, work, tv, intents);
    ui.add_space(space::M);
    show_task_manager_card(ui, work, tv, intents);
    ui.add_space(space::M);
    show_terminal_card(ui, work, tv, intents);
}

fn show_apps_card(
    state: &mut WorkUiState,
    ui: &mut Ui,
    work: &WorkHostState,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Approved applications"),
            Some(tr(
                "Launch multiple approved apps into separate native windows, or switch to Full Desktop.",
            )),
        );
        ui.add_space(space::S);

        let running_windows = work
            .apps
            .iter()
            .filter(|a| a.state == AppLaunchState::Running)
            .count();
        let can_control = work.grants.can_control();
        let can_multi_app = can_control && work.capabilities.multi_app;
        let can_desktop = can_control && work.capabilities.desktop_presentation;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
            let apps_selected = matches!(work.presentation, PresentationMode::AppWindows);
            let desktop_selected = matches!(work.presentation, PresentationMode::Desktop);
            let apps_btn = work_button(
                ui,
                Id::unique(APPS_MODE_APPS_ID),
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
            let desktop_btn = work_button(
                ui,
                Id::unique(APPS_MODE_DESKTOP_ID),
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
            if running_windows > 0 {
                let win_badge = if running_windows == 1 {
                    tr("1 active window").to_owned()
                } else {
                    trf("{} active windows", &[&running_windows.to_string()])
                };
                badge(ui, &win_badge, *OK, *ON_MOON);
            }
            if !work.capabilities.multi_app {
                badge(
                    ui,
                    tr("Multi-app windows unavailable on host"),
                    *SURFACE_HIGH,
                    *ON_SURFACE_VARIANT,
                );
            }
            if !work.capabilities.desktop_presentation {
                badge(
                    ui,
                    tr("Desktop presentation unavailable on host"),
                    *SURFACE_HIGH,
                    *ON_SURFACE_VARIANT,
                );
            }
        });
        ui.add_space(space::S);

        let search_edit = egui::TextEdit::singleline(&mut state.app_search)
            .id(Id::unique(APP_SEARCH_ID))
            .hint_text(tr("Search approved applications"))
            .desired_width(f32::INFINITY)
            .min_size(vec2(180.0, t::SIZE_TOUCH_MIN))
            .margin(Margin::symmetric(12, 8));
        ui.add(search_edit);

        let query = state.app_search.trim().to_ascii_lowercase();
        let mut filtered: Vec<&WorkAppEntry> = work
            .apps
            .iter()
            .filter(|app| {
                query.is_empty()
                    || app.name.to_ascii_lowercase().contains(&query)
                    || app.category.to_ascii_lowercase().contains(&query)
            })
            .collect();
        // Pinned apps appear first while preserving relative order.
        filtered.sort_by_key(|app| !app.pinned);

        ui.add_space(space::M);
        if filtered.is_empty() {
            ui.label(
                RichText::new(tr("No matching approved applications."))
                    .font(regular(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            return;
        }

        let can_control = work.grants.can_control();
        let shortcuts_supported = work.capabilities.app_shortcuts;
        for (idx, app) in filtered.iter().enumerate() {
            if idx > 0 {
                ui.add_space(space::S);
                ui.separator();
                ui.add_space(space::S);
            }
            show_app_row(
                state,
                ui,
                app,
                can_control,
                shortcuts_supported,
                tv,
                intents,
            );
        }
    });
}

fn show_app_row(
    state: &mut WorkUiState,
    ui: &mut Ui,
    app: &WorkAppEntry,
    can_control: bool,
    shortcuts_supported: bool,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
        let display_name = if app.name.is_empty() {
            trf("App #{}", &[&app.app_id.to_string()])
        } else {
            app.name.clone()
        };
        ui.label(
            RichText::new(&display_name)
                .font(semibold(text::CARD_TITLE))
                .color(*ON_SURFACE),
        );
        if !app.category.is_empty() {
            badge(ui, tr(&app.category), *SURFACE_HIGH, *ON_SURFACE_VARIANT);
        }
        let (state_text, bg, fg) = match app.state {
            AppLaunchState::Running => (tr("Running"), *OK, *ON_MOON),
            AppLaunchState::Preparing => (tr("Starting"), *MOON, *ON_MOON),
            AppLaunchState::Closed => (tr("Closed"), *SURFACE_HIGH, *ON_SURFACE_VARIANT),
            AppLaunchState::Uncertain => (tr("Uncertain"), *WARN, *ON_MOON),
        };
        badge(ui, state_text, bg, fg);
        if app.pinned {
            badge(ui, tr("Pinned"), *MOON, *ON_MOON);
        }
    });

    if let AppHandoffPolicy::RefusedSingleInstance { reason } = &app.handoff {
        ui.add_space(space::XS);
        ui.add(
            Label::new(
                RichText::new(trf("Single-instance launch refused: {}", &[reason]))
                    .font(regular(text::LABEL))
                    .color(*ERROR),
            )
            .wrap(),
        );
    }

    ui.add_space(space::XS);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
        let refused = matches!(app.handoff, AppHandoffPolicy::RefusedSingleInstance { .. });

        let launch_label = if matches!(app.handoff, AppHandoffPolicy::DocumentHandoff { .. }) {
            tr("New instance")
        } else {
            tr("Launch")
        };
        let launch = work_button(
            ui,
            Id::unique(("work-app-launch", app.app_id)),
            Some(Icon::Play),
            launch_label,
            Tone::Primary,
            can_control && !refused,
            tv,
        );
        if launch.clicked() && can_control && !refused {
            intents.push(WorkIntent::LaunchApp { app_id: app.app_id });
        }

        if let AppHandoffPolicy::DocumentHandoff {
            open_on_pc,
            document_hint,
            affects_original,
        } = &app.handoff
        {
            let transfer_label = if *open_on_pc {
                tr("Transfer from PC…")
            } else {
                tr("Transfer…")
            };
            let transfer = work_button(
                ui,
                Id::unique(("work-app-transfer", app.app_id)),
                Some(Icon::Link),
                transfer_label,
                Tone::Quiet,
                can_control,
                tv,
            );
            if transfer.clicked() && can_control {
                state.open_dialog(WorkDialog::AppTransfer {
                    app_id: app.app_id,
                    app_name: app.name.clone(),
                    document_hint: document_hint.clone(),
                    affects_original: affects_original.clone(),
                    close_original_after_verify: false,
                });
            }
        }

        if app.state == AppLaunchState::Running && can_control {
            let close = work_button(
                ui,
                Id::unique(("work-app-close", app.app_id)),
                Some(Icon::Close),
                tr("Close window"),
                Tone::Quiet,
                true,
                tv,
            );
            if close.clicked() {
                intents.push(WorkIntent::CloseAppWindow { app_id: app.app_id });
            }
        }

        let pin = work_button(
            ui,
            Id::unique(("work-app-pin", app.app_id)),
            Some(if app.pinned { Icon::StarOn } else { Icon::Star }),
            if app.pinned { tr("Unpin") } else { tr("Pin") },
            Tone::Quiet,
            true,
            tv,
        );
        if pin.clicked() {
            intents.push(WorkIntent::TogglePinApp {
                app_id: app.app_id,
                pinned: !app.pinned,
            });
        }

        if app.can_create_shortcut && shortcuts_supported {
            let shortcut = work_button(
                ui,
                Id::unique(("work-app-shortcut", app.app_id)),
                Some(Icon::Plus),
                tr("Create shortcut"),
                Tone::Quiet,
                !refused,
                tv,
            );
            if shortcut.clicked() && !refused {
                intents.push(WorkIntent::CreateAppShortcut { app_id: app.app_id });
            }
        }
    });
}

fn show_task_manager_card(
    ui: &mut Ui,
    work: &WorkHostState,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Workstation Task Manager"),
            Some(tr(
                "Scoped strictly to this workstation session. Every action verifies PID and start time.",
            )),
        );
        ui.add_space(space::S);

        if work.processes.is_empty() {
            ui.label(
                RichText::new(tr("No workstation processes reported."))
                    .font(regular(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            return;
        }

        let can_control = work.grants.can_control();
        for (idx, proc_entry) in work.processes.iter().enumerate() {
            if idx > 0 {
                ui.add_space(space::XS);
                ui.separator();
                ui.add_space(space::XS);
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                let proc_label = if proc_entry.label.is_empty() {
                    match proc_entry.kind {
                        WorkProcessKind::App => {
                            trf("Work app (PID {})", &[&proc_entry.pid.to_string()])
                        }
                        WorkProcessKind::Worker => trf(
                            "Workstation worker (PID {})",
                            &[&proc_entry.pid.to_string()],
                        ),
                    }
                } else {
                    proc_entry.label.clone()
                };
                ui.label(
                    RichText::new(&proc_label)
                        .font(semibold(text::LABEL))
                        .color(*ON_SURFACE),
                );
                let kind_label = match proc_entry.kind {
                    WorkProcessKind::App => tr("App"),
                    WorkProcessKind::Worker => tr("Worker"),
                };
                badge(ui, kind_label, *SURFACE_HIGH, *ON_SURFACE_VARIANT);
                let cpu_str = proc_entry
                    .cpu_pct
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.1}%"));
                let mem_str = proc_entry
                    .memory_mib
                    .map_or_else(|| "—".to_owned(), |m| format!("{m} MiB"));
                let proc_meta = format!(
                    "PID {} · {} {} · {}",
                    proc_entry.pid,
                    cpu_str,
                    tr("CPU"),
                    mem_str
                );
                ui.label(
                    RichText::new(proc_meta)
                        .font(regular(text::CAPTION))
                        .color(*ON_SURFACE_VARIANT),
                );

                // Never allow terminating the pinned worker or unverified/zero PIDs.
                let terminable = can_control
                    && proc_entry.can_terminate
                    && proc_entry.kind == WorkProcessKind::App
                    && proc_entry.pid != 0
                    && proc_entry.created_unix_ms != 0;
                if proc_entry.kind == WorkProcessKind::App {
                    let end_btn = work_button(
                        ui,
                        Id::unique((
                            "work-proc-terminate",
                            proc_entry.pid,
                            proc_entry.created_unix_ms,
                        )),
                        Some(Icon::Stop),
                        tr("End process"),
                        Tone::Danger,
                        terminable,
                        tv,
                    );
                    if end_btn.clicked() && terminable {
                        intents.push(WorkIntent::TerminateProcess {
                            pid: proc_entry.pid,
                            created_unix_ms: proc_entry.created_unix_ms,
                        });
                    }
                }
            });
        }
    });
}

fn show_terminal_card(ui: &mut Ui, work: &WorkHostState, tv: bool, intents: &mut Vec<WorkIntent>) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Integrated Terminal"),
            Some(tr(
                "Runs as the workstation user inside the isolated session, never as the host service.",
            )),
        );
        ui.add_space(space::S);

        // Strictly hidden/disabled unless both control and separate terminal grant are active.
        if !work.grants.can_open_terminal() {
            grant_locked_banner(
                ui,
                tr(
                    "Integrated Terminal is hidden until the PC owner enables the separate Terminal grant for this device.",
                ),
            );
            return;
        }

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
            if work.terminal.running {
                badge(ui, tr("Terminal running"), *OK, *ON_MOON);
            }
            let open = work_button(
                ui,
                Id::unique(OPEN_TERMINAL_ID),
                Some(Icon::Terminal),
                if work.terminal.running {
                    tr("Focus workstation terminal")
                } else {
                    tr("Open workstation terminal")
                },
                Tone::Primary,
                true,
                tv,
            );
            if open.clicked() {
                intents.push(WorkIntent::OpenTerminal);
            }
        });
        let term_note = work
            .terminal
            .note
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|n| tr(n).to_owned())
            .or_else(|| {
                work.terminal.running.then(|| {
                    work.terminal
                        .app_id
                        .map(|id| trf("Running (app #{})", &[&id.to_string()]))
                        .unwrap_or_else(|| tr("Running").to_owned())
                })
            });
        if let Some(note) = term_note {
            ui.add_space(space::XS);
            ui.label(
                RichText::new(note)
                    .font(regular(text::CAPTION))
                    .color(*ON_SURFACE_VARIANT),
            );
        }
    });
}
