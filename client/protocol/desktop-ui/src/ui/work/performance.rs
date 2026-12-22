//! Work Performance sub-view: adaptive workstation quality modes with lossless compatibility
//! gating, host resource profiles (`Balanced`, `Protect local gaming`, `Workstation priority`,
//! `Custom` provider-enforced caps), live scoped telemetry, and connection diagnostics with safe
//! recovery steps.

use egui::{Id, Label, RichText, Ui, vec2};

use crate::strings::{tr, trf};
use crate::theme::{
    ERROR, ERROR_CONTAINER, OK, ON_ERROR_CONTAINER, ON_MOON, ON_SURFACE, ON_SURFACE_VARIANT,
    SURFACE_HIGH, WARN, regular, semibold, space, text,
};
use crate::ui::Icon;
use crate::ui::widgets::Tone;

use super::model::{
    LosslessCompatibility, WorkHostState, WorkIntent, WorkQualityMode, WorkResourceProfile,
};
use super::{WorkUiState, badge, section_heading, work_button, work_card};

pub const BATTERY_SAVER_ID: &str = "work-perf-battery-saver";
pub const APPLY_CAPS_ID: &str = "work-perf-apply-caps";
pub const RUN_DIAGNOSTICS_ID: &str = "work-perf-run-diagnostics";

pub fn show(
    state: &mut WorkUiState,
    ui: &mut Ui,
    work: &WorkHostState,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    show_quality_card(ui, work, tv, intents);
    ui.add_space(space::M);
    show_resource_profile_card(state, ui, work, tv, intents);
    ui.add_space(space::M);
    show_telemetry_card(ui, work);
    ui.add_space(space::M);
    show_diagnostics_card(ui, work, tv, intents);
}

fn show_quality_card(ui: &mut Ui, work: &WorkHostState, tv: bool, intents: &mut Vec<WorkIntent>) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Adaptive workstation quality"),
            Some(tr(
                "Preserves explicit choices and leaves the default game path untouched.",
            )),
        );
        ui.add_space(space::M);

        let can_control = work.grants.can_control();
        let quality_supported = work.capabilities.host_quality_controls;
        if !quality_supported {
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
                        "Host quality profile switching is not yet supported by this host.",
                    ))
                    .font(regular(text::CAPTION))
                    .color(*ON_SURFACE_VARIANT),
                )
                .wrap(),
            );
            ui.add_space(space::S);
        }
        for (idx, mode) in WorkQualityMode::ALL.iter().copied().enumerate() {
            if idx > 0 {
                ui.add_space(space::XS);
            }
            let selected = work.quality_mode == mode;
            let compatible =
                mode != WorkQualityMode::LosslessDesktop || work.lossless_compat.is_compatible();
            let selectable = can_control && quality_supported && compatible;

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                let btn = work_button(
                    ui,
                    Id::unique(mode.key()),
                    None,
                    tr(mode.label()),
                    if selected {
                        Tone::Selected
                    } else {
                        Tone::Quiet
                    },
                    selectable,
                    tv,
                );
                if btn.clicked() && selectable && !selected {
                    intents.push(WorkIntent::SetQualityMode(mode));
                }

                if mode == WorkQualityMode::LosslessDesktop {
                    match &work.lossless_compat {
                        LosslessCompatibility::Compatible => {
                            badge(ui, tr("Lossless compatible"), *OK, *ON_MOON);
                        }
                        LosslessCompatibility::Incompatible { reason } => {
                            badge(
                                ui,
                                tr("Incompatible"),
                                *ERROR_CONTAINER,
                                *ON_ERROR_CONTAINER,
                            );
                            ui.add(
                                Label::new(
                                    RichText::new(reason)
                                        .font(regular(text::CAPTION))
                                        .color(*ERROR),
                                )
                                .wrap(),
                            );
                        }
                    }
                }
            });
            ui.add(
                Label::new(
                    RichText::new(tr(mode.description()))
                        .font(regular(text::CAPTION))
                        .color(*ON_SURFACE_VARIANT),
                )
                .wrap(),
            );
        }

        ui.add_space(space::M);
        ui.separator();
        ui.add_space(space::S);

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
            ui.label(
                RichText::new(tr("Battery-saving policy"))
                    .font(semibold(text::LABEL))
                    .color(*ON_SURFACE),
            );
            let btn = work_button(
                ui,
                Id::unique(BATTERY_SAVER_ID),
                None,
                if work.battery_saver {
                    tr("On")
                } else {
                    tr("Off")
                },
                if work.battery_saver {
                    Tone::Selected
                } else {
                    Tone::Quiet
                },
                quality_supported,
                tv,
            );
            if btn.clicked() && quality_supported {
                intents.push(WorkIntent::SetBatterySaver(!work.battery_saver));
            }
        });
        ui.label(
            RichText::new(tr("Reduces idle and background work without silently overriding your quality selection."))
                .font(regular(text::CAPTION))
                .color(*ON_SURFACE_VARIANT),
        );
    });
}

fn show_resource_profile_card(
    state: &mut WorkUiState,
    ui: &mut Ui,
    work: &WorkHostState,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Resource profile"),
            Some(tr(
                "Balanced protects local gaming automatically under contention. Never applies a global game limiter or changes physical displays.",
            )),
        );
        ui.add_space(space::M);

        let can_control = work.grants.can_control();
        let resource_supported = work.capabilities.host_resource_controls;
        let resource_usable = can_control && resource_supported;
        if !resource_supported {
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
                        "Host resource profile enforcement is not yet supported by this host.",
                    ))
                    .font(regular(text::CAPTION))
                    .color(*ON_SURFACE_VARIANT),
                )
                .wrap(),
            );
            ui.add_space(space::S);
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
            for profile in WorkResourceProfile::ALL {
                let selected = work.resource_profile == profile;
                let btn = work_button(
                    ui,
                    Id::unique(profile.key()),
                    None,
                    tr(profile.label()),
                    if selected {
                        Tone::Selected
                    } else {
                        Tone::Quiet
                    },
                    resource_usable,
                    tv,
                );
                if btn.clicked() && resource_usable && !selected {
                    intents.push(WorkIntent::SetResourceProfile(profile));
                }
            }
        });

        ui.add_space(space::S);
        ui.add(
            Label::new(
                RichText::new(tr(work.resource_profile.description()))
                    .font(regular(text::CAPTION))
                    .color(*ON_SURFACE_VARIANT),
            )
            .wrap(),
        );

        if work.resource_profile == WorkResourceProfile::Custom {
            ui.add_space(space::M);
            ui.separator();
            ui.add_space(space::S);
            ui.label(
                RichText::new(tr("Custom provider-enforced caps"))
                    .font(semibold(text::LABEL))
                    .color(*ON_SURFACE),
            );
            ui.add_space(space::XS);

            ui.add_enabled_ui(resource_usable, |ui| {
                ui.add(
                    egui::Slider::new(&mut state.custom_caps_draft.cpu_cap_pct, 20..=100)
                        .text(tr("CPU cap (%)")),
                );
                ui.add(
                    egui::Slider::new(&mut state.custom_caps_draft.bandwidth_mbps, 5..=200)
                        .text(tr("Bandwidth cap (Mbps)")),
                );
                ui.add(
                    egui::Slider::new(&mut state.custom_caps_draft.max_fps, 15..=120)
                        .text(tr("Max frame rate (FPS)")),
                );

                // Only offer GPU cap control when the host provider can enforce it.
                if state.custom_caps_draft.can_enforce_gpu_cap {
                    let mut gpu_pct = state.custom_caps_draft.gpu_cap_pct.unwrap_or(50);
                    if ui
                        .add(egui::Slider::new(&mut gpu_pct, 15..=100).text(tr("GPU cap (%)")))
                        .changed()
                    {
                        state.custom_caps_draft.gpu_cap_pct = Some(gpu_pct);
                    }
                } else {
                    ui.label(
                        RichText::new(tr("GPU cap is unavailable because this provider cannot enforce per-session GPU quotas."))
                            .font(regular(text::CAPTION))
                            .color(*ON_SURFACE_VARIANT),
                    );
                }
            });

            ui.add_space(space::S);
            let apply = work_button(
                ui,
                Id::unique(APPLY_CAPS_ID),
                Some(Icon::Check),
                tr("Apply custom caps"),
                Tone::Primary,
                resource_usable,
                tv,
            );
            if apply.clicked() && resource_usable {
                let mut caps = state.custom_caps_draft;
                if !caps.can_enforce_gpu_cap {
                    caps.gpu_cap_pct = None;
                }
                intents.push(WorkIntent::ApplyCustomResourceCaps(caps));
            }
        }
    });
}

fn show_telemetry_card(ui: &mut Ui, work: &WorkHostState) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Live scoped telemetry"),
            Some(tr(
                "Reports measurements attributed only to the workstation session or its stream.",
            )),
        );
        ui.add_space(space::S);

        let Some(tel) = &work.telemetry else {
            ui.label(
                RichText::new(tr(
                    "Telemetry appears while a workstation session is running.",
                ))
                .font(regular(text::LABEL))
                .color(*ON_SURFACE_VARIANT),
            );
            return;
        };

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
            let scope = if tel.scope_label.is_empty() {
                tr("Workstation session scope")
            } else {
                tr(&tel.scope_label)
            };
            badge(ui, scope, *SURFACE_HIGH, *ON_SURFACE);
            if tel.contention_throttled {
                badge(ui, tr("Protecting local gaming"), *WARN, *ON_MOON);
            }
        });

        ui.add_space(space::M);
        egui::Grid::new("work-telemetry-grid")
            .num_columns(2)
            .spacing(vec2(space::XL, space::XS))
            .show(ui, |ui| {
                let cpu_text = tel
                    .cpu_pct
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.1}%"));
                let gpu_text = tel
                    .gpu_pct
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.1}%"));
                let vram_text = match (tel.vram_used_mib, tel.vram_total_mib) {
                    (Some(u), Some(tot)) => format!("{u} / {tot} MiB"),
                    (Some(u), None) => format!("{u} MiB"),
                    _ => "—".to_owned(),
                };
                let ram_text = match (tel.ram_used_mib, tel.ram_total_mib) {
                    (Some(u), Some(tot)) => format!("{u} / {tot} MiB"),
                    (Some(u), None) => format!("{u} MiB"),
                    _ => "—".to_owned(),
                };
                let encode_text = match tel.encode_ms {
                    Some(ms) => format!("{:.1} FPS · {ms:.1} ms", tel.video_fps),
                    None => format!("{:.1} FPS · —", tel.video_fps),
                };
                metric_row(ui, tr("CPU"), &cpu_text);
                metric_row(ui, tr("GPU"), &gpu_text);
                metric_row(ui, tr("Video memory (VRAM)"), &vram_text);
                metric_row(ui, tr("Memory (RAM)"), &ram_text);
                metric_row(
                    ui,
                    tr("Bandwidth"),
                    &format!(
                        "{:.1} Mbps ({} kbps)",
                        tel.bandwidth_kbps as f32 / 1000.0,
                        tel.bandwidth_kbps
                    ),
                );
                metric_row(ui, tr("Video / Encode"), &encode_text);
                metric_row(
                    ui,
                    tr("Isolation sample age"),
                    &trf("{} ms", &[&tel.sample_age_ms.to_string()]),
                );
            });
    });
}

fn show_diagnostics_card(
    ui: &mut Ui,
    work: &WorkHostState,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Connection diagnostics and recovery"),
            Some(tr(
                "Direct offline LAN, VPN, or separately authorized WAN — never falls back to a gaming guest seat.",
            )),
        );
        ui.add_space(space::S);

        let diag = &work.diagnostics;
        let path_label = if diag.path_label.is_empty() {
            tr("Paired TLS 1.3 (rubylight-work/1)")
        } else {
            tr(&diag.path_label)
        };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
            badge(ui, path_label, *SURFACE_HIGH, *ON_SURFACE);
            if diag.healthy {
                badge(ui, tr("Healthy"), *OK, *ON_MOON);
            } else {
                badge(ui, tr("Action needed"), *WARN, *ON_MOON);
            }
        });

        let summary_text = if diag.summary.is_empty() {
            if diag.healthy {
                tr("Host workstation control reachable")
            } else {
                tr("Workstation is blocked or not ready on the PC")
            }
        } else {
            tr(&diag.summary)
        };
        ui.add_space(space::S);
        ui.add(
            Label::new(
                RichText::new(summary_text)
                    .font(regular(text::BODY))
                    .color(*ON_SURFACE),
            )
            .wrap(),
        );

        let default_recovery = if !diag.healthy && diag.recovery_steps.is_empty() {
            vec![
                tr("Confirm the PC has a verified Work provider and active grant for this device.")
                    .to_owned(),
                tr("Refresh workstation status after resolving any isolation warning on the PC.")
                    .to_owned(),
            ]
        } else {
            diag.recovery_steps
                .iter()
                .map(|s| tr(s).to_owned())
                .collect()
        };
        if !default_recovery.is_empty() {
            ui.add_space(space::S);
            ui.label(
                RichText::new(tr("Safe recovery steps"))
                    .font(semibold(text::LABEL))
                    .color(*ON_SURFACE_VARIANT),
            );
            for (idx, step) in default_recovery.iter().enumerate() {
                ui.add(
                    Label::new(
                        RichText::new(format!("{}. {step}", idx + 1))
                            .font(regular(text::LABEL))
                            .color(*ON_SURFACE),
                    )
                    .wrap(),
                );
            }
        }

        ui.add_space(space::M);
        let run = work_button(
            ui,
            Id::unique(RUN_DIAGNOSTICS_ID),
            Some(Icon::Network),
            tr("Run connection diagnostics"),
            Tone::Quiet,
            true,
            tv,
        );
        if run.clicked() {
            intents.push(WorkIntent::RunConnectionDiagnostics);
        }
    });
}

fn metric_row(ui: &mut Ui, label: &str, value: &str) {
    ui.label(
        RichText::new(label)
            .font(semibold(text::LABEL))
            .color(*ON_SURFACE_VARIANT),
    );
    ui.label(
        RichText::new(value)
            .font(semibold(text::LABEL))
            .color(*ON_SURFACE),
    );
    ui.end_row();
}
