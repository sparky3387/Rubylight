//! Work Devices sub-view: per-class peripheral forwarding switches & active/recording status
//! strictly gated by live host grants, clipboard read/write & notifications toggles, and opt-in
//! remembered device identities.

use egui::{Id, Label, RichText, Ui, vec2};

use crate::strings::tr;
use crate::theme::{
    ERROR_CONTAINER, MOON, OK, ON_ERROR_CONTAINER, ON_MOON, ON_SURFACE, ON_SURFACE_VARIANT,
    SURFACE_HIGH, WARN, regular, semibold, space, text,
};
use crate::ui::Icon;
use crate::ui::widgets::Tone;

use super::model::{PeripheralClass, WorkHostState, WorkIntent};
use super::{badge, section_heading, work_button, work_card};

pub const CLIPBOARD_READ_ID: &str = "work-device-clipboard-read";
pub const CLIPBOARD_WRITE_ID: &str = "work-device-clipboard-write";
pub const NOTIFICATIONS_ID: &str = "work-device-notifications";
pub const REMEMBER_IDENTITIES_ID: &str = "work-device-remember-identities";
pub const MIC_MUTE_ID: &str = "work-device-mic-mute";

pub fn show(ui: &mut Ui, work: &WorkHostState, tv: bool, intents: &mut Vec<WorkIntent>) {
    show_peripherals_card(ui, work, tv, intents);
    ui.add_space(space::M);
    show_clipboard_and_notifications_card(ui, work, tv, intents);
}

fn show_peripherals_card(
    ui: &mut Ui,
    work: &WorkHostState,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Workstation peripherals"),
            Some(tr(
                "Each device class requires an explicit grant on the PC. Forwarding detaches automatically on disconnect or revocation.",
            )),
        );
        if work.sharing_active || !work.viewers.is_empty() || work.any_recording_active() {
            ui.add_space(space::S);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                if work.sharing_active || !work.viewers.is_empty() {
                    badge(ui, tr("Sharing active"), *MOON, *ON_MOON);
                }
                if work.any_recording_active() {
                    badge(
                        ui,
                        tr("Recording active"),
                        *ERROR_CONTAINER,
                        *ON_ERROR_CONTAINER,
                    );
                } else if work.microphone_attached() && work.device_settings.mic_muted {
                    badge(ui, tr("Microphone muted"), *SURFACE_HIGH, *ON_SURFACE);
                }
            });
        }
        ui.add_space(space::M);

        for (class_idx, class) in PeripheralClass::ALL.iter().copied().enumerate() {
            if class_idx > 0 {
                ui.add_space(space::S);
                ui.separator();
                ui.add_space(space::S);
            }
            let granted = work.grants.has_peripheral(class);
            let host_supported = match class {
                PeripheralClass::Microphone => work.capabilities.microphone,
                PeripheralClass::Tablet => work.capabilities.pen_input,
                PeripheralClass::SecurityKey => work.capabilities.security_key,
                _ => true,
            };
            let class_usable = granted && host_supported;
            let matching: Vec<_> = work
                .peripherals
                .iter()
                .filter(|dev| dev.class == class)
                .collect();

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                ui.label(
                    RichText::new(tr(class.label()))
                        .font(semibold(text::CARD_TITLE))
                        .color(*ON_SURFACE),
                );
                if granted {
                    badge(ui, tr("Granted"), *OK, *ON_MOON);
                } else {
                    badge(
                        ui,
                        tr("Not granted on PC"),
                        *SURFACE_HIGH,
                        *ON_SURFACE_VARIANT,
                    );
                }
                if !host_supported {
                    let cap_label = match class {
                        PeripheralClass::Microphone => tr("Unavailable on host"),
                        PeripheralClass::Tablet => tr("Pen input unavailable on host"),
                        PeripheralClass::SecurityKey => tr("Host verification pending"),
                        _ => tr("Unavailable on host"),
                    };
                    badge(ui, cap_label, *SURFACE_HIGH, *ON_SURFACE_VARIANT);
                }
            });

            if matching.is_empty() {
                ui.add_space(space::XS);
                let hint = if !granted {
                    tr(
                        "Enable this peripheral class in Workstations → Device access on the PC to attach devices.",
                    )
                } else if class == PeripheralClass::SecurityKey {
                    tr(
                        "Security keys are controller-only and separate from USB forwarding. Prompts appear when a workstation app asks for a key.",
                    )
                } else {
                    tr("No devices detected in this class.")
                };
                ui.label(
                    RichText::new(hint)
                        .font(regular(text::CAPTION))
                        .color(*ON_SURFACE_VARIANT),
                );
                continue;
            }

            for dev in matching {
                ui.add_space(space::XS);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
                    let dev_name = if dev.name.is_empty() {
                        format!("{} #{}", tr(dev.class.label()), dev.id)
                    } else {
                        dev.name.clone()
                    };
                    ui.label(
                        RichText::new(&dev_name)
                            .font(semibold(text::LABEL))
                            .color(*ON_SURFACE),
                    );
                    if dev.attached {
                        badge(ui, tr("Attached"), *MOON, *ON_MOON);
                    }
                    let is_mic = dev.class == PeripheralClass::Microphone;
                    if is_mic && dev.attached && work.device_settings.mic_muted {
                        badge(ui, tr("Muted"), *SURFACE_HIGH, *ON_SURFACE);
                    } else if dev.active_recording
                        || (dev.attached && dev.class.is_recording_class())
                    {
                        badge(ui, tr("Recording"), *ERROR_CONTAINER, *ON_ERROR_CONTAINER);
                    }
                    if dev.remembered {
                        badge(ui, tr("Remembered"), *SURFACE_HIGH, *ON_SURFACE);
                    }

                    if is_mic && dev.attached && granted {
                        let mute_btn = work_button(
                            ui,
                            Id::unique(MIC_MUTE_ID),
                            Some(Icon::Mic),
                            if work.device_settings.mic_muted {
                                tr("Unmute")
                            } else {
                                tr("Mute")
                            },
                            if work.device_settings.mic_muted {
                                Tone::Selected
                            } else {
                                Tone::Quiet
                            },
                            true,
                            tv,
                        );
                        if mute_btn.clicked() {
                            intents.push(WorkIntent::ToggleMicrophoneMute);
                        }
                    }

                    let toggle_label = if dev.attached {
                        tr("Detach")
                    } else {
                        tr("Attach")
                    };
                    let toggle_btn = work_button(
                        ui,
                        Id::unique(("work-peripheral-toggle", dev.id)),
                        Some(peripheral_icon(class)),
                        toggle_label,
                        if dev.attached {
                            Tone::Quiet
                        } else {
                            Tone::Primary
                        },
                        if dev.attached { granted } else { class_usable },
                        tv,
                    );
                    // Strictly refuse to emit TogglePeripheral unless live grant (and host capability for attach) permits this class.
                    if toggle_btn.clicked() && (if dev.attached { granted } else { class_usable }) {
                        intents.push(WorkIntent::TogglePeripheral {
                            peripheral_id: dev.id,
                            class,
                            attach: !dev.attached,
                        });
                    }

                    if work.device_settings.remember_identities_opt_in {
                        let rem_btn = work_button(
                            ui,
                            Id::unique(("work-peripheral-remember", dev.id)),
                            None,
                            if dev.remembered {
                                tr("Forget device")
                            } else {
                                tr("Remember device")
                            },
                            Tone::Quiet,
                            granted,
                            tv,
                        );
                        if rem_btn.clicked() && granted {
                            intents.push(WorkIntent::SetPeripheralRemembered {
                                peripheral_id: dev.id,
                                remembered: !dev.remembered,
                            });
                        }
                    }
                });
            }
        }
    });
}

fn show_clipboard_and_notifications_card(
    ui: &mut Ui,
    work: &WorkHostState,
    tv: bool,
    intents: &mut Vec<WorkIntent>,
) {
    work_card(ui, |ui| {
        section_heading(
            ui,
            tr("Clipboard, notifications, and remembered devices"),
            Some(tr(
                "Clipboard directions and notifications are independently granted on the PC.",
            )),
        );
        ui.add_space(space::S);

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
            if work.device_settings.privacy_verified {
                badge(ui, tr("Clipboard privacy verified"), *OK, *ON_MOON);
            } else {
                badge(ui, tr("Clipboard privacy unverified"), *WARN, *ON_MOON);
            }
            badge(ui, tr("Text · 1 MiB"), *SURFACE_HIGH, *ON_SURFACE);
            if work.capabilities.clipboard_image {
                badge(ui, tr("RGBA images · 32 MiB"), *OK, *ON_MOON);
            } else {
                badge(
                    ui,
                    tr("RGBA images unavailable on host"),
                    *SURFACE_HIGH,
                    *ON_SURFACE_VARIANT,
                );
            }
        });

        ui.add_space(space::M);
        toggle_row(
            ui,
            Id::unique(CLIPBOARD_READ_ID),
            tr("Read workstation clipboard (PC → this device)"),
            work.device_settings.clipboard_read_enabled,
            work.grants.can_clipboard_read(),
            tr("Requires Clipboard read grant on the PC."),
            tv,
            |next| intents.push(WorkIntent::SetClipboardRead(next)),
        );

        ui.add_space(space::S);
        ui.separator();
        ui.add_space(space::S);

        toggle_row(
            ui,
            Id::unique(CLIPBOARD_WRITE_ID),
            tr("Send local clipboard to workstation (this device → PC)"),
            work.device_settings.clipboard_write_enabled,
            work.grants.can_clipboard_write(),
            tr("Requires Clipboard write grant on the PC."),
            tv,
            |next| intents.push(WorkIntent::SetClipboardWrite(next)),
        );

        ui.add_space(space::S);
        ui.separator();
        ui.add_space(space::S);

        toggle_row(
            ui,
            Id::unique(NOTIFICATIONS_ID),
            tr("Workstation notifications (opt-in)"),
            work.device_settings.notifications_enabled,
            work.grants.notifications,
            tr("Requires Notifications grant on the PC."),
            tv,
            |next| intents.push(WorkIntent::SetNotifications(next)),
        );

        ui.add_space(space::S);
        ui.separator();
        ui.add_space(space::S);

        toggle_row(
            ui,
            Id::unique(REMEMBER_IDENTITIES_ID),
            tr("Remember approved peripheral identities (opt-in)"),
            work.device_settings.remember_identities_opt_in,
            work.grants.can_control(),
            tr("Requires Work control grant on the PC."),
            tv,
            |next| intents.push(WorkIntent::SetRememberIdentitiesOptIn(next)),
        );
    });
}

#[allow(clippy::too_many_arguments)]
fn toggle_row(
    ui: &mut Ui,
    id: Id,
    title: &str,
    enabled_now: bool,
    granted: bool,
    locked_hint: &str,
    tv: bool,
    on_toggle: impl FnOnce(bool),
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(space::S, space::XS);
        ui.add(
            Label::new(
                RichText::new(title)
                    .font(semibold(text::LABEL))
                    .color(*ON_SURFACE),
            )
            .wrap(),
        );
        let label = if !granted {
            tr("Not granted")
        } else if enabled_now {
            tr("On")
        } else {
            tr("Off")
        };
        let btn = work_button(
            ui,
            id,
            None,
            label,
            if granted && enabled_now {
                Tone::Selected
            } else {
                Tone::Quiet
            },
            granted,
            tv,
        );
        if btn.clicked() && granted {
            on_toggle(!enabled_now);
        }
    });
    if !granted {
        ui.add_space(space::XS);
        ui.label(
            RichText::new(locked_hint)
                .font(regular(text::CAPTION))
                .color(*ON_SURFACE_VARIANT),
        );
    }
}

fn peripheral_icon(class: PeripheralClass) -> Icon {
    match class {
        PeripheralClass::Playback => Icon::Speaker,
        PeripheralClass::Microphone => Icon::Mic,
        PeripheralClass::Webcam => Icon::Video,
        PeripheralClass::Printer => Icon::Folder,
        PeripheralClass::Usb => Icon::Link,
        PeripheralClass::Tablet => Icon::Pencil,
        PeripheralClass::SecurityKey => Icon::Key,
    }
}
