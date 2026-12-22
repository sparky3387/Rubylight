//! The Controller section, the controller editor: every controller setting in one place. Its main rows
//! (Controllers, the buttons page and its test, the dead zones and vibration), then the
//! Controllers, Control Center and USB groups. Android's Controller section shows the same rows
//! (`StreamSettings.SECTIONS`, "controller") directly in the top-level settings rail.

use super::*;

pub(in crate::ui) fn studio_labels() -> crate::ui::controller_studio::Labels<'static> {
    crate::ui::controller_studio::Labels {
        title: tr("Controller Studio"),
        scope: tr("Applies to every game"),
        stick_response: tr("Stick response"),
        stick_deadzone: tr("Stick dead zone"),
        trigger_deadzone: tr("Trigger dead zone"),
        motion: tr("Motion"),
        touchpad: tr("Touchpad input"),
        vibration: tr("Vibration"),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_controller_section(
    ui: &mut Ui,
    hosts: &Hosts,
    screen: Screen,
    pads: &crate::pads_view::PadsView,
    pad_rumble_support: &std::collections::BTreeMap<String, bool>,
    open: &str,
    s: &mut Settings,
    rows: &mut Rows<'_>,
    layered: bool,
    links: &mut Vec<(&'static str, Response)>,
    style: crate::glyphs::Style,
    commands: &mut Vec<Command>,
    open_controllers: &mut Option<bool>,
) {
    rows.section(ui, en("Controller"));
    if open == en("Controller") && !rows.searching() {
        if let Some(pad_key) = crate::ui::controller_studio::show(
            ui,
            s,
            style,
            pads,
            pad_rumble_support,
            layered,
            &studio_labels(),
        ) {
            commands.push(Command::TestControllerRumble { pad_key });
        }
        ui.add_space(space::M);
    }
    setting_row(
        ui,
        s,
        rows,
        &["controllers", "multi_controller"],
        "Controllers",
        "Separate players assigns each controller its own slot. Single player combines all controllers into Player 1; Off disables controller input.",
        |ui, s| {
            let current = Controllers::from_saved(s.controllers, s.multi_controller);
            let mut choice = current;
            let response = Combo::from_id_salt("controllers")
                .selected_text(tr(controllers_name(current)))
                .show_ui(ui, |ui| {
                    for each in Controllers::ALL {
                        ui.selectable_value(&mut choice, each, tr(controllers_name(each)));
                    }
                })
                .response;
            if choice != current {
                (s.controllers, s.multi_controller) = choice.to_saved(s.multi_controller);
            }
            response
        },
    );
    if !layered {
        rows.action("controller_buttons");
        setting_row(
            ui,
            s,
            rows,
            &[],
            "Button remapping",
            "Remap buttons and sticks or change the controller type reported to the PC when games show the wrong button icons.",
            |ui, _| {
                let button = quiet_button(ui, "Button remapping");
                if button.clicked() {
                    *open_controllers = Some(false);
                }
                links.push(("controllers-link", button.clone()));
                button
            },
        );
        rows.action("controller_test");
        setting_row(
            ui,
            s,
            rows,
            &[],
            "Controller test",
            "Test live button presses, stick movement, triggers, rumble, and motion sensors.",
            |ui, _| {
                let button = quiet_button(ui, "Test");
                if button.clicked() {
                    *open_controllers = Some(true);
                }
                links.push(("controller-test-link", button.clone()));
                button
            },
        );
    }
    // Main rows while controllers reach the PC, then the rest of the group behind the fold.
    rows.when(s.controllers);
    // For every controller whose buttons page sets none of its own.
    setting_row(
        ui,
        s,
        rows,
        &["deadzone"],
        "Stick dead zone",
        "Ignores small stick movement near the center. Raise to fix stick drift; games may still apply their own dead zone.",
        |ui, s| {
            slider(
                ui,
                &mut s.deadzone,
                crate::config::DEADZONE,
                1.0,
                percent,
                |rail| rail,
                |field| field.suffix("%"),
            )
        },
    );
    setting_row(
        ui,
        s,
        rows,
        &["trigger_deadzone"],
        "Trigger dead zone",
        "Ignores accidental light trigger touches. Raise if triggers activate on their own.",
        |ui, s| {
            slider(
                ui,
                &mut s.trigger_deadzone,
                0..=u32::from(crate::gamepad_types::MAX_TRIGGER_DEADZONE),
                1.0,
                percent,
                |rail| rail,
                |field| field.suffix("%"),
            )
        },
    );
    // Off stops every vibration a game asks for; the others shape it. Stored in the two fields as before.
    setting_row(
        ui,
        s,
        rows,
        &["disable_rumble", "rumble_feel"],
        "Vibration",
        "Adjusts rumble intensity. Standard uses the game's original vibration; Strong boosts weak rumble for small motors, Subtle softens harsh rumble.",
        |ui, s| {
            let current = vibration_choice(s);
            let mut choice = current;
            let response = Combo::from_id_salt("vibration")
                .selected_text(vibration_name(current))
                .show_ui(ui, |ui| {
                    for each in VIBRATION_CHOICES {
                        ui.selectable_value(&mut choice, each, vibration_name(each));
                    }
                })
                .response;
            if choice != current {
                set_vibration_choice(s, choice);
            }
            response
        },
    );
    if rows.ios {
        rows.group(en("On-screen controls"));
        setting_row(
            ui,
            s,
            rows,
            &["show_onscreen_controls"],
            "On-screen controls",
            "Show a virtual touch gamepad overlay during streams.",
            |ui, s| toggle(ui, &mut s.show_onscreen_controls),
        );
        rows.when(s.show_onscreen_controls);
        setting_row(
            ui,
            s,
            rows,
            &["osc_auto_hide"],
            "Auto-hide with physical controller",
            "Hide the virtual gamepad automatically while a Bluetooth or USB controller is connected.",
            |ui, s| toggle(ui, &mut s.osc_auto_hide),
        );
        setting_row(
            ui,
            s,
            rows,
            &["osc_only_l3_r3"],
            "Only show L3 and R3",
            "Show only stick-click buttons on screen for grips or controllers missing L3 and R3.",
            |ui, s| toggle(ui, &mut s.osc_only_l3_r3),
        );
        setting_row(
            ui,
            s,
            rows,
            &["osc_opacity"],
            "On-screen controls opacity",
            "Transparency of the virtual touch gamepad overlay.",
            |ui, s| {
                slider(
                    ui,
                    &mut s.osc_opacity,
                    10..=100,
                    5.0,
                    percent,
                    |rail| rail.step_by(5.0),
                    |field| field.suffix("%"),
                )
            },
        );
        setting_row(
            ui,
            s,
            rows,
            &["osc_scale"],
            "On-screen controls size",
            "Overall scale of virtual gamepad buttons and thumbsticks.",
            |ui, s| {
                slider(
                    ui,
                    &mut s.osc_scale,
                    50..=180,
                    5.0,
                    percent,
                    |rail| rail.step_by(5.0),
                    |field| field.suffix("%"),
                )
            },
        );
        setting_row(
            ui,
            s,
            rows,
            &["osc_stick_mode"],
            "Virtual stick mode",
            "Floating centers the stick where your thumb lands; Fixed keeps the stick anchored in place.",
            |ui, s| {
                use nightjar_policy::onscreen_pad::OscStickMode as M;
                Combo::from_id_salt("osc-stick-mode")
                    .selected_text(tr(super::ios::osc_stick_mode_name(s.osc_stick_mode)))
                    .show_ui(ui, |ui| {
                        for mode in [M::Floating, M::Fixed] {
                            ui.selectable_value(
                                &mut s.osc_stick_mode,
                                mode,
                                tr(super::ios::osc_stick_mode_name(mode)),
                            );
                        }
                    })
                    .response
            },
        );
        setting_row(
            ui,
            s,
            rows,
            &["osc_haptics"],
            "On-screen button haptics",
            "Play subtle haptic feedback when pressing virtual gamepad buttons.",
            |ui, s| toggle(ui, &mut s.osc_haptics),
        );
        rows.always();
        setting_row(
            ui,
            s,
            rows,
            &["device_haptics_fallback"],
            "Device haptics fallback",
            "Play game rumble on this device’s Taptic Engine when no rumble-capable controller is connected.",
            |ui, s| toggle(ui, &mut s.device_haptics_fallback),
        );
        setting_row(
            ui,
            s,
            rows,
            &["gamepad_motion_fallback"],
            "Use device motion sensor",
            "Send this device’s gyroscope and accelerometer when a connected controller has no motion sensor.",
            |ui, s| toggle(ui, &mut s.gamepad_motion_fallback),
        );
    }
    rows.group(en("Controllers"));
    rows.when(s.controllers);
    let extended_controllers = offers_extended_emulated_controllers(screen, hosts);
    setting_row(
        ui,
        s,
        rows,
        &["emulated_controller"],
        "Emulated controller",
        "Controller model emulated on the PC. Automatic uses the PC’s setting or each controller’s Connect as choice.",
        |ui, s| {
            Combo::from_id_salt("emulated-controller")
                .selected_text(emulated_controller_name(&s.emulated_controller))
                .height(480.0)
                .show_ui(ui, |ui| {
                    for (value, label) in EMULATED_CONTROLLER_BASE {
                        let selected = emulated_controller_matches(&s.emulated_controller, value);
                        if ui.selectable_label(selected, tr(label)).clicked() {
                            s.emulated_controller = value.to_owned();
                        }
                    }
                    for (value, label) in EMULATED_CONTROLLER_EXTENDED {
                        let selected = emulated_controller_matches(&s.emulated_controller, value);
                        if !extended_controllers && !selected {
                            continue;
                        }
                        if ui.selectable_label(selected, tr(label)).clicked() {
                            s.emulated_controller = value.to_owned();
                        }
                    }
                })
                .response
        },
    );
    setting_row(
        ui,
        s,
        rows,
        &["stick_outer_deadzone"],
        "Stick outer dead zone",
        "Reaches 100% stick input before hitting the outer rim. Raise only if a worn stick cannot reach full speed at the edge.",
        |ui, s| {
            slider(
                ui,
                &mut s.stick_outer_deadzone,
                0..=u32::from(crate::gamepad_types::MAX_STICK_OUTER_DEADZONE),
                1.0,
                percent,
                |rail| rail,
                |field| field.suffix("%"),
            )
        },
    );
    setting_row(
        ui,
        s,
        rows,
        &["controller_motion"],
        "Motion controls",
        "Sends controller gyro and accelerometer data for motion aiming. Turn off if games switch to wrong PlayStation button prompts.",
        |ui, s| toggle(ui, &mut s.controller_motion),
    );
    setting_row(
        ui,
        s,
        rows,
        &["swap_face_buttons"],
        "Nintendo button layout",
        "Swaps A/B and X/Y so Nintendo controllers match the letters printed on their buttons.",
        |ui, s| toggle(ui, &mut s.swap_face_buttons),
    );
    setting_row(
        ui,
        s,
        rows,
        &["gamepad_quit_combo"],
        "Stream exit shortcut",
        "Hold this button combo to exit the stream without opening the Control Center. Pick a combo your games do not use.",
        |ui, s| {
            // The Control Center's combo is not offered here: one combination does one thing.
            let menu = s.gamepad_menu_combo;
            Combo::from_id_salt("gamepad-quit-combo")
                .selected_text(style.quit_combo(s.gamepad_quit_combo))
                .show_ui(ui, |ui| {
                    for combo in crate::config::GamepadQuitCombo::ALL
                        .into_iter()
                        .filter(|&combo| Some(combo) != menu.quit())
                    {
                        ui.selectable_value(
                            &mut s.gamepad_quit_combo,
                            combo,
                            style.quit_combo(combo),
                        );
                    }
                })
                .response
        },
    );
    // Reset (or a file) can give the exit shortcut the Control Center's combo; that one goes back to its
    // default, Start+Select, which no exit shortcut is.
    resolve_combo_conflict(s, rows);
    setting_row(
        ui,
        s,
        rows,
        &["controller_mouse"],
        "Controller mouse mode",
        "Hold Start to toggle between gamepad and mouse mode. Turn off if triggered accidentally; the Control Center Mouse tile still works.",
        |ui, s| toggle(ui, &mut s.controller_mouse),
    );
    rows.when(s.controller_mouse);
    setting_row(
        ui,
        s,
        rows,
        &["analog_scrolling"],
        "Mouse-mode scroll stick",
        "Choose which stick scrolls in controller mouse mode while the other moves the cursor.",
        |ui, s| {
            use crate::config::AnalogScrolling;
            Combo::from_id_salt("analog-scrolling")
                .selected_text(scrolling_name(s.analog_scrolling))
                .show_ui(ui, |ui| {
                    for stick in [
                        AnalogScrolling::Off,
                        AnalogScrolling::Left,
                        AnalogScrolling::Right,
                    ] {
                        ui.selectable_value(&mut s.analog_scrolling, stick, scrolling_name(stick));
                    }
                })
                .response
        },
    );
    setting_row(
        ui,
        s,
        rows,
        &["mouse_fixed_step"],
        "Step-based controller mouse",
        "In controller mouse mode, hold X to nudge the cursor in fixed pixel steps for tiny UI targets. Press Y to cycle step size (1-128 px).",
        |ui, s| toggle(ui, &mut s.mouse_fixed_step),
    );
    setting_row(
        ui,
        s,
        rows,
        &["mouse_emulation_sensitivity"],
        "Controller mouse sensitivity",
        "Cursor speed in controller mouse mode. Lower values make fine aiming easier.",
        |ui, s| {
            slider(
                ui,
                &mut s.mouse_emulation_sensitivity,
                (nightjar_policy::controller::state_machine::MIN_MOUSE_SENSITIVITY_PERCENT as u32)
                    ..=(nightjar_policy::controller::state_machine::MAX_MOUSE_SENSITIVITY_PERCENT
                        as u32),
                5.0,
                percent,
                |rail| rail,
                |field| field.suffix("%"),
            )
        },
    );
    rows.always();
    rows.when(s.controllers);
    setting_row(
        ui,
        s,
        rows,
        &["gamepad_radial_wheel"],
        "Hold Start radial wheel",
        "Hold Start to open an 8-sector quick wheel for Control Center, mouse mode, keyboard, stats, screenshot, clip, mic mute, and disconnect. Short-tapping Start still goes to the game, and leaving this off keeps Hold Start for controller mouse mode.",
        |ui, s| toggle(ui, &mut s.gamepad_radial_wheel),
    );
    setting_row(
        ui,
        s,
        rows,
        &["gamepad_touchpad_as_mouse"],
        "Controller touchpad as mouse",
        "Use a DualSense or DualShock touchpad as a mouse. Turn off for games that use native touchpad input.",
        |ui, s| toggle(ui, &mut s.gamepad_touchpad_as_mouse),
    );
    setting_row(
        ui,
        s,
        rows,
        &["background_controllers"],
        "Background controller input",
        "Keep sending controller input to the stream even when Nightjar is not the focused window.",
        |ui, s| toggle(ui, &mut s.background_controllers),
    );
    rows.always();
    if !layered {
        setting_row(
            ui,
            s,
            rows,
            &["disable_ui_gamepad"],
            "Disable controller UI navigation",
            "Stops controllers from navigating Nightjar's launcher menus while preserving full in-stream controller input. Useful on desktops where controllers wake menus unintentionally.",
            |ui, s| toggle(ui, &mut s.disable_ui_gamepad),
        );
    }
    // How the stream menu opens and what it holds, as Android's Stream menu group. Android's
    // floating menu button has no desktop row: a window has a pointer and keys to open the menu.
    rows.group(en("Control Center"));
    rows.when(s.controllers);
    setting_row(
        ui,
        s,
        rows,
        &["gamepad_menu_combo"],
        "Buttons to show/hide the Control Center",
        "Hold this button combo to open the Control Center, and again to close it. Pick a combo your games do not use; the stream exit shortcut can’t be picked.",
        |ui, s| {
            // The quit combo is not offered here: one combination does one thing.
            let quit = s.gamepad_quit_combo;
            Combo::from_id_salt("gamepad-menu-combo")
                .selected_text(menu_combo_name(s.gamepad_menu_combo, style))
                .show_ui(ui, |ui| {
                    for combo in crate::config::GamepadMenuCombo::ALL
                        .into_iter()
                        .filter(|combo| combo.quit() != Some(quit))
                    {
                        ui.selectable_value(
                            &mut s.gamepad_menu_combo,
                            combo,
                            menu_combo_name(combo, style),
                        );
                    }
                })
                .response
        },
    );
    resolve_combo_conflict(s, rows);
    rows.always();
    setting_row(
        ui,
        s,
        rows,
        &["control_center_scale"],
        "Control Center size",
        "Adjusts the size of the in-stream Control Center without scaling the game video. Auto follows Interface scale.",
        |ui, s| {
            let name = |scale: u32| {
                if scale == 0 {
                    tr("Auto (follows Interface scale)").to_owned()
                } else {
                    format!("{}%", crate::config::nearest_control_center_scale(scale))
                }
            };
            Combo::from_id_salt("control-center-scale")
                .selected_text(name(s.control_center_scale))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut s.control_center_scale, 0, name(0));
                    for step in CONTROL_CENTER_SCALE_STEPS {
                        ui.selectable_value(&mut s.control_center_scale, step, name(step));
                    }
                })
                .response
        },
    );
    rows.when(s.controllers);
    setting_row(
        ui,
        s,
        rows,
        &["guide_hold_ms"],
        "Guide hold for Control Center",
        "How long to hold the Guide button to open the Control Center (short presses go to the PC). Set to Off if games use long Guide presses.",
        |ui, s| {
            Combo::from_id_salt("guide-hold")
                .selected_text(guide_hold_name(s.guide_hold_ms))
                .show_ui(ui, |ui| {
                    for ms in crate::config::GUIDE_HOLD_MS {
                        ui.selectable_value(&mut s.guide_hold_ms, ms, guide_hold_name(ms));
                    }
                })
                .response
        },
    );
    setting_row(
        ui,
        s,
        rows,
        &["back_opens_menu", "back_as_guide"],
        "Back button",
        "Choose what the Back/Select button does: send Back to the PC, open Control Center, or send Guide (Home/PS).",
        |ui, s| {
            let current = BackButton::from_saved(s.back_opens_menu, s.back_as_guide);
            let mut choice = current;
            let response = Combo::from_id_salt("back-button")
                .selected_text(tr(back_button_name(current)))
                .show_ui(ui, |ui| {
                    for each in BackButton::ALL {
                        ui.selectable_value(&mut choice, each, tr(back_button_name(each)));
                    }
                })
                .response;
            if choice != current {
                (s.back_opens_menu, s.back_as_guide) = choice.to_saved();
            }
            response
        },
    );
    for (hotkey, label) in [
        (Hotkey::Y, en("Y in the Control Center")),
        (Hotkey::X, en("X in the Control Center")),
        (Hotkey::Lb, en("LB in the Control Center")),
        (Hotkey::Rb, en("RB in the Control Center")),
    ] {
        let differs =
            s.stream_menu_buttons.get(&hotkey) != rows.defaults.stream_menu_buttons.get(&hotkey);
        rows.defer_reset();
        rows.custom_reset(en("Default"), differs);
        setting_row(
            ui,
            s,
            rows,
            &["stream_menu_buttons"],
            label,
            "Shortcut action for this button while the Control Center is open. Actions that leave the stream ask for confirmation first.",
            |ui, s| stream_menu_button(ui, s, hotkey),
        );
        if rows.take_reset() {
            match rows.defaults.stream_menu_buttons.get(&hotkey) {
                Some(v) => {
                    s.stream_menu_buttons.insert(hotkey, v.clone());
                }
                None => {
                    s.stream_menu_buttons.remove(&hotkey);
                }
            }
        }
    }
    rows.always();
    rows.group(en("USB"));
    rows.when(s.controllers);
    setting_row(
        ui,
        s,
        rows,
        &["controller_audio"],
        "USB DualSense audio and haptics",
        "Enables waveform haptics, speaker, headset, and microphone on a wired DualSense controller. Requires PC support.",
        |ui, s| toggle(ui, &mut s.controller_audio),
    );
    rows.always();
    setting_row(
        ui,
        s,
        rows,
        &["usb_forwarding"],
        "USB forwarding",
        "Forward plugged-in USB devices (such as drawing tablets or security keys) to the PC from the Control Center. Requires PC support.",
        |ui, s| toggle(ui, &mut s.usb_forwarding),
    );
}

fn resolve_combo_conflict(s: &mut Settings, rows: &mut Rows<'_>) {
    if s.gamepad_menu_combo.quit() != Some(s.gamepad_quit_combo) {
        return;
    }
    s.gamepad_menu_combo = crate::config::GamepadMenuCombo::default();
    if let Some((inherited, overrides)) = &mut rows.layer {
        if s.gamepad_menu_combo == inherited.gamepad_menu_combo {
            overrides.clear(&["gamepad_menu_combo"]);
        } else {
            overrides.capture(s, &["gamepad_menu_combo"]);
        }
    }
}
