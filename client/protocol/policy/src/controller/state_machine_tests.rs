//! Unit tests for `nightjar_policy::controller::state_machine`.

use super::*;

#[test]
fn quit_combo_mask_excludes_off_empty_unknown_and_desktop_default() {
    assert_eq!(quit_combo_mask("off"), 0);
    assert_eq!(quit_combo_mask(""), 0);
    assert_eq!(quit_combo_mask("start_select_lb_rb"), 0);
    assert_eq!(quit_combo_mask("unknown"), 0);

    let sh = button::LB | button::RB;
    assert_eq!(
        quit_combo_mask("select_lb_rb_y"),
        sh | button::BACK | button::Y
    );
    assert_eq!(
        quit_combo_mask("start_lb_rb_a"),
        sh | button::PLAY | button::A
    );
    assert_eq!(
        quit_combo_mask("start_lb_rb_b"),
        sh | button::PLAY | button::B
    );
    assert_eq!(quit_combo_mask("lb_rb_x_y"), sh | button::X | button::Y);
    assert_eq!(quit_combo_mask("lb_rb_a_b"), sh | button::A | button::B);
}

#[test]
fn quit_button_and_hold_release_state_transitions() {
    assert_eq!(quit_button_flag(keycode::BUTTON_START), button::PLAY);
    assert_eq!(quit_button_flag(keycode::MENU), button::PLAY);
    assert_eq!(quit_button_flag(keycode::BUTTON_SELECT), button::BACK);
    assert_eq!(quit_button_flag(keycode::BACK), button::BACK);
    assert_eq!(quit_button_flag(keycode::BUTTON_MODE), button::SPECIAL);
    assert_eq!(quit_button_flag(keycode::DPAD_UP), button::UP);
    assert_eq!(quit_button_flag(keycode::UNKNOWN), 0);

    let combo = "lb_rb_a_b";
    let mask = quit_combo_mask(combo);
    assert!(!hold_quit_combo(false, mask, "off"));
    assert!(!hold_quit_combo(false, button::LB | button::RB, combo));
    assert!(hold_quit_combo(false, mask, combo));
    assert_eq!(release_quit_combo(true, button::A), (true, false));
    assert_eq!(release_quit_combo(true, 0), (false, true));
    assert_eq!(release_quit_combo(false, 0), (false, false));
}

#[test]
fn menu_combo_tap_hold_and_start_long_press_boundaries() {
    assert!(should_arm_menu_combo(MENU_COMBO_MASK));
    assert!(!should_arm_menu_combo(MENU_COMBO_MASK | button::A));
    assert!(!should_arm_menu_combo(button::LB | button::RB));

    assert!(!should_open_menu_on_release(false, 0, true));
    assert!(!should_open_menu_on_release(true, button::A, true));
    assert!(!should_open_menu_on_release(true, 0, false));
    assert!(should_open_menu_on_release(true, 0, true));

    assert_eq!(tap_hold_remaining_ms(1000, 1000), 25);
    assert_eq!(tap_hold_remaining_ms(1000, 1024), 1);
    assert_eq!(tap_hold_remaining_ms(1000, 1025), 0);
    assert_eq!(tap_hold_remaining_ms(1000, 1050), -25);
    assert_eq!(tap_hold_remaining_ms(i64::MIN, i64::MAX), 25 - i64::MAX);

    assert!(!start_long_press_toggles_mouse(1000, 1750, true));
    assert!(start_long_press_toggles_mouse(1000, 1751, true));
    assert!(!start_long_press_toggles_mouse(1000, 2000, false));
}

#[test]
fn guide_hold_matches_java_state_machine_and_step_codec() {
    let mut hold = GuideHoldState::default();
    assert!(!hold.down(0, false));
    assert_eq!(hold.up(), GuideRelease::Pass);

    assert!(hold.down(1000, false));
    assert!(hold.active());
    assert!(hold.down(1000, true));
    assert_eq!(hold.up(), GuideRelease::Tap);
    assert!(!hold.expire());

    assert!(hold.down(1000, false));
    assert!(hold.expire());
    assert!(hold.active());
    assert_eq!(hold.up(), GuideRelease::Swallow);
    assert!(!hold.active());

    assert!(hold.down(1000, false));
    assert!(hold.expire());
    assert!(hold.down(1000, false));
    assert_eq!(hold.up(), GuideRelease::Tap);

    assert!(hold.down(1000, false));
    assert!(hold.cancel_pending());
    assert!(!hold.expire());
    assert!(hold.active());
    assert_eq!(hold.up(), GuideRelease::Swallow);

    assert!(hold.down(1000, false));
    assert!(hold.chord());
    assert!(!hold.chord());
    assert!(!hold.active());
    assert!(!hold.expire());
    assert_eq!(hold.up(), GuideRelease::Pass);

    let (bits, res) = guide_hold_step(0, GuideOp::Down, 500, false);
    assert_eq!((bits, res), (1, 1));
    let (bits, res) = guide_hold_step(bits, GuideOp::Up, 500, false);
    assert_eq!((bits, res), (0, GuideRelease::Tap as i32));
}

#[test]
fn usb_guide_hold_step_handles_tap_hold_and_chords() {
    // Press Guide with hold enabled -> held back, schedule timer.
    let s1 = usb_guide_hold_step(false, 0, false, button::SPECIAL, 1000, true);
    assert!(s1.guide_down);
    assert!(s1.schedule_hold);
    assert!(!s1.cancel_hold);
    assert_eq!(s1.out_buttons, 0);

    // Release before expire -> Guide tap.
    let s2 = usb_guide_hold_step(s1.guide_down, s1.guide_hold_bits, false, 0, 1000, true);
    assert!(!s2.guide_down);
    assert!(s2.guide_tapping);
    assert!(s2.cancel_hold);
    assert_eq!(s2.out_buttons, button::SPECIAL);

    // Guide + RB pressed in the same report -> chord immediately, no hold timer.
    let s3 = usb_guide_hold_step(false, 0, false, button::SPECIAL | button::RB, 1000, true);
    assert!(!s3.schedule_hold);
    assert!(s3.cancel_hold);
    assert_eq!(s3.out_buttons, button::SPECIAL | button::RB);

    // Hold disabled (hold_ms = 0) -> cancel timer and let Guide pass.
    let s4 = usb_guide_hold_step(false, 0, false, button::SPECIAL, 0, true);
    assert!(!s4.schedule_hold);
    assert!(s4.cancel_hold);
    assert_eq!(s4.out_buttons, button::SPECIAL);
}

#[test]
fn usb_guide_hold_step_ignores_sc26_capacitive_touch_and_keeps_digital_chords() {
    use rubylight_protocol::controller_identity::BUTTON_C;
    use rubylight_protocol::steam_controller as sc;

    let touch_flags = [
        sc::LEFT_GRIP_TOUCH_FLAG,
        sc::RIGHT_GRIP_TOUCH_FLAG,
        sc::LEFT_STICK_TOUCH_FLAG,
        sc::RIGHT_STICK_TOUCH_FLAG,
        crate::sc26_hid::TOUCH_ONLY_FLAGS,
    ];

    for touch in touch_flags {
        // Pressing Guide while touching capacitive grips/sticks still starts the hold timer.
        let s1 = usb_guide_hold_step_with_mask(
            false,
            0,
            false,
            button::SPECIAL | touch,
            1000,
            true,
            crate::sc26_hid::TOUCH_ONLY_FLAGS,
        );
        assert!(s1.guide_down, "touch={touch:#x}");
        assert!(s1.schedule_hold, "touch={touch:#x}");
        assert!(!s1.cancel_hold, "touch={touch:#x}");
        assert_eq!(
            s1.guide_hold_bits, 1,
            "hold stays pending for touch={touch:#x}"
        );
        assert_eq!(
            s1.out_buttons, touch,
            "Guide withheld while touch passes through"
        );

        // Additional capacitive touch bits arriving mid-hold do not cancel Guide hold.
        let s2 = usb_guide_hold_step_with_mask(
            s1.guide_down,
            s1.guide_hold_bits,
            s1.guide_tapping,
            button::SPECIAL | crate::sc26_hid::TOUCH_ONLY_FLAGS,
            1000,
            true,
            crate::sc26_hid::TOUCH_ONLY_FLAGS,
        );
        assert!(s2.guide_down);
        assert!(!s2.schedule_hold);
        assert!(
            !s2.cancel_hold,
            "capacitive touch must not cancel pending Guide hold"
        );
        assert_eq!(s2.guide_hold_bits, 1);
        assert_eq!(s2.out_buttons, crate::sc26_hid::TOUCH_ONLY_FLAGS);

        // Releasing Guide while capacitive touch stays active still emits the Guide tap.
        let s3 = usb_guide_hold_step_with_mask(
            s2.guide_down,
            s2.guide_hold_bits,
            s2.guide_tapping,
            touch,
            1000,
            true,
            crate::sc26_hid::TOUCH_ONLY_FLAGS,
        );
        assert!(!s3.guide_down);
        assert!(s3.guide_tapping);
        assert!(s3.cancel_hold);
        assert_eq!(s3.out_buttons, button::SPECIAL | touch);
    }

    // Digital buttons (e.g. A, RB, or SC26 pad click) still chord/cancel Guide hold even when
    // capacitive touch flags are also active.
    for digital in [button::A, button::RB, sc::LEFT_PAD_CLICK_FLAG] {
        let s1 = usb_guide_hold_step_with_mask(
            false,
            0,
            false,
            button::SPECIAL | crate::sc26_hid::TOUCH_ONLY_FLAGS,
            1000,
            true,
            crate::sc26_hid::TOUCH_ONLY_FLAGS,
        );
        let chord_flags = button::SPECIAL | crate::sc26_hid::TOUCH_ONLY_FLAGS | digital;
        let s2 = usb_guide_hold_step_with_mask(
            s1.guide_down,
            s1.guide_hold_bits,
            s1.guide_tapping,
            chord_flags,
            1000,
            true,
            crate::sc26_hid::TOUCH_ONLY_FLAGS,
        );
        assert!(!s2.schedule_hold, "digital={digital:#x}");
        assert!(
            s2.cancel_hold,
            "digital={digital:#x} must cancel pending Guide hold"
        );
        assert_eq!(s2.guide_hold_bits, 0);
        assert_eq!(s2.out_buttons, chord_flags);
    }

    // Non-SC26 controllers (e.g. Switch 2 Pro whose C-button shares 0x0040_0000 with
    // SC26 LEFT_GRIP_TOUCH_FLAG) must still cancel Guide hold on Guide + 0x0040_0000.
    let s1 = usb_guide_hold_step(false, 0, false, button::SPECIAL, 1000, true);
    assert!(s1.schedule_hold);
    let s2 = usb_guide_hold_step(
        s1.guide_down,
        s1.guide_hold_bits,
        s1.guide_tapping,
        button::SPECIAL | BUTTON_C,
        1000,
        true,
    );
    assert!(!s2.schedule_hold);
    assert!(
        s2.cancel_hold,
        "Switch 2 Pro C-button (0x0040_0000) must cancel Guide hold"
    );
    assert_eq!(s2.guide_hold_bits, 0);
    assert_eq!(s2.out_buttons, button::SPECIAL | BUTTON_C);
}

#[test]
fn mouse_packet_and_tick_steps_match_java_semantics() {
    let p1 = mouse_packet_step(button::A | button::UP | button::X | button::Y, 0, true, 1);
    assert!(p1.fixed_step_held);
    assert!(p1.step_changed);
    assert_eq!(p1.step, 2);
    assert_eq!(p1.left_btn, 1);
    assert_eq!(p1.right_btn, 0);
    assert!(p1.scroll_up);
    assert!(!p1.scroll_down);

    let p2 = mouse_packet_step(
        button::B | button::DOWN | button::LEFT,
        p1.last_input_map,
        true,
        p1.step,
    );
    assert!(!p2.fixed_step_held);
    assert!(!p2.step_changed);
    assert_eq!(p2.step, 2);
    assert_eq!(p2.left_btn, -1);
    assert_eq!(p2.right_btn, 1);
    assert!(p2.scroll_down);
    assert!(p2.hscroll_left);

    assert_eq!(MOUSE_EMULATION_REPORT_PERIOD_MS, 10);
    assert!((MOUSE_EMULATION_TIME_COMPENSATION - 0.2).abs() < 1e-6);
    assert_eq!(
        clamp_mouse_sensitivity_percent(5),
        MIN_MOUSE_SENSITIVITY_PERCENT
    );
    assert_eq!(
        clamp_mouse_sensitivity_percent(500),
        MAX_MOUSE_SENSITIVITY_PERCENT
    );
    assert_eq!(clamp_mouse_sensitivity_percent(135), 135);

    let t_right = mouse_tick_step(0x7FFE, 0, 0, -0x7FFE, ScrollStick::Right, 0, 100);
    assert!(t_right.has_move1 && !t_right.has_move2 && t_right.has_scroll);
    assert!((t_right.move1_x - 12.8).abs() < 1e-4);
    assert_eq!(t_right.move1_y, 0.0);
    assert!((t_right.scroll_v + 12.8).abs() < 1e-4);
    assert_eq!(t_right.scroll_h, 0.0);

    // Sub-pixel pointer motion keeps fractional delta (< 1 px), while scroll preserves the 1 px gate.
    let t_subpixel = mouse_tick_step(0x1800, 0, 0, 0x1800, ScrollStick::Right, 0, 100);
    assert!(t_subpixel.has_move1);
    assert!(t_subpixel.move1_x > 0.0 && t_subpixel.move1_x < 1.0);
    assert!(!t_subpixel.has_scroll);

    // Sensitivity scales pointer motion (including fixed-step) and leaves scroll untouched.
    let t_scaled = mouse_tick_step(0x7FFE, 0, 0, -0x7FFE, ScrollStick::Right, 0, 50);
    assert!((t_scaled.move1_x - 6.4).abs() < 1e-4);
    assert!((t_scaled.scroll_v + 12.8).abs() < 1e-4);

    let t_fixed = mouse_tick_step(0x7FFE, 0x7FFE, 0, 0, ScrollStick::None, 16, 150);
    assert!(t_fixed.has_move1);
    assert!((t_fixed.move1_x - 4.8).abs() < 1e-4);
    assert!((t_fixed.move1_y + 4.8).abs() < 1e-4);

    assert!(mouse_silenced(false, false));
    assert!(!mouse_silenced(false, true));
    assert!(!mouse_silenced(true, false));

    // Active mouse -> None; else lowest controller_number among eligible.
    assert_eq!(
        pick_menu_mouse_target(&[(false, 0, true), (true, 0, false)]),
        None
    );
    assert_eq!(
        pick_menu_mouse_target(&[(false, 0, false), (true, 2, false), (true, 0, false)]),
        Some(2)
    );
}

#[test]
fn usb_steer_capture_and_held_from_menu_lifecycle() {
    let mut states = UsbInputStates::default();

    // Game presses A before opening menu.
    assert_eq!(states.filter_game_buttons(1, button::A), button::A);

    // Entering steer_menu seeds menu_buttons from last_buttons (A), so A doesn't re-fire,
    // while newly pressed DOWN steers immediately.
    let (clear, keys, count) = states.steer_menu(1, button::A | button::DOWN);
    assert!(clear);
    assert_eq!(count, 1);
    assert_eq!(keys[0], keycode::DPAD_DOWN);

    // Returning to game suppresses buttons still held from the menu until released.
    assert_eq!(states.filter_game_buttons(1, button::A | button::DOWN), 0);
    assert_eq!(
        states.filter_game_buttons(1, button::DOWN | button::B),
        button::B
    );
    assert_eq!(states.filter_game_buttons(1, button::A), button::A);

    // Entering capture_pad seeds menu_buttons = buttons | last_buttons so held A isn't reported
    // as a newly pressed capture button.
    let cap1 = states.capture_pad(1, button::A, 0.7, 0.0, 1);
    assert!(cap1.entered);
    assert_eq!(cap1.changed_mask, 0);
    assert!(cap1.stick_changed);

    // Generation bump clears capture_stick so held stick reports again.
    let cap2 = states.capture_pad(1, button::A, 0.7, 0.0, 2);
    assert!(!cap2.entered);
    assert!(cap2.stick_changed);

    let (was_steering, menu_buttons, had_stick) = states.remove_pad(1);
    assert!(was_steering);
    assert_eq!(menu_buttons, button::A);
    assert!(had_stick);
}

#[test]
fn usb_steer_menu_steps_triggers_and_closes_on_guide_or_menu_combo() {
    let mut states = UsbInputStates::default();

    // Opening the menu via Guide hold leaves SPECIAL still down on the first report: releasing it
    // does not immediately close the menu, and an already-held LT does not step.
    let (clear, _, count) =
        states.steer_menu_with_triggers(2, button::SPECIAL, 0.8, 0.0, MENU_COMBO_MASK);
    assert!(clear);
    assert_eq!(count, 0);
    let (_, _, count) = states.steer_menu_with_triggers(2, 0, 0.1, 0.0, MENU_COMBO_MASK);
    assert_eq!(count, 0);

    // Pulling LT and RT steps once each and requires releasing below 0.25 before stepping again.
    let (_, keys, count) = states.steer_menu_with_triggers(2, 0, 0.6, 0.7, MENU_COMBO_MASK);
    assert_eq!(&keys[..count], &[keycode::BUTTON_L2, keycode::BUTTON_R2]);
    let (_, _, count) = states.steer_menu_with_triggers(2, 0, 0.4, 0.6, MENU_COMBO_MASK);
    assert_eq!(count, 0, "hysteresis holds until <= 0.25");
    let _ = states.steer_menu_with_triggers(2, 0, 0.1, 0.1, MENU_COMBO_MASK);
    let (_, keys, count) = states.steer_menu_with_triggers(2, 0, 0.6, 0.0, MENU_COMBO_MASK);
    assert_eq!(&keys[..count], &[keycode::BUTTON_L2]);

    // A fresh Guide press-and-release inside the menu emits BUTTON_MODE to close it.
    let (_, _, count) =
        states.steer_menu_with_triggers(2, button::SPECIAL, 0.0, 0.0, MENU_COMBO_MASK);
    assert_eq!(count, 0);
    let (_, keys, count) = states.steer_menu_with_triggers(2, 0, 0.0, 0.0, MENU_COMBO_MASK);
    assert_eq!(&keys[..count], &[keycode::BUTTON_MODE]);

    // Pressing MENU_COMBO_MASK suppresses LB/RB tile hotkeys and closes once released.
    let (_, _, count) =
        states.steer_menu_with_triggers(2, button::PLAY | button::LB, 0.0, 0.0, MENU_COMBO_MASK);
    assert_eq!(count, 0, "LB in a Start chord does not fire a tile hotkey");
    let (_, _, count) =
        states.steer_menu_with_triggers(2, MENU_COMBO_MASK, 0.0, 0.0, MENU_COMBO_MASK);
    assert_eq!(count, 0);
    let (_, keys, count) = states.steer_menu_with_triggers(2, 0, 0.0, 0.0, MENU_COMBO_MASK);
    assert_eq!(&keys[..count], &[keycode::BUTTON_MODE]);
}

/// The chosen menu combo arms the menu like the built-in one, never when it is the quit combo, and
/// closes a menu a USB pad steers without its shoulders running their tiles on the way.
#[test]
fn chosen_menu_combo_arms_and_closes_a_steered_menu() {
    let mask = menu_combo_mask("lb_rb_x_y", "off");
    assert_eq!(mask, button::LB | button::RB | button::X | button::Y);
    assert_eq!(menu_combo_mask("unset", "off"), 0, "Unset is no combo");
    assert_eq!(
        menu_combo_mask("start_select_lb_rb", "off"),
        MENU_COMBO_MASK,
        "the default, as before the setting"
    );
    assert_eq!(menu_combo_mask("", "off"), MENU_COMBO_MASK);
    assert_eq!(
        menu_combo_mask("start_select", "off"),
        button::PLAY | button::BACK
    );
    assert_eq!(
        menu_combo_mask("lb_rb_a_b", "lb_rb_a_b"),
        0,
        "the quit combo wins"
    );
    assert!(
        should_arm_menu_combo_with(mask, mask)
            && should_arm_menu_combo_with(MENU_COMBO_MASK, MENU_COMBO_MASK)
    );
    assert!(
        !should_arm_menu_combo_with(MENU_COMBO_MASK, mask),
        "the chosen combo replaces the default one"
    );
    assert!(should_arm_menu_combo_with(
        MENU_START_SELECT_MASK,
        MENU_START_SELECT_MASK
    ));
    assert!(
        !should_arm_menu_combo_with(MENU_COMBO_MASK, MENU_START_SELECT_MASK),
        "exactly the combo"
    );
    assert!(
        !should_arm_menu_combo_with(MENU_COMBO_MASK, 0),
        "Unset arms nothing"
    );
    assert!(!should_arm_menu_combo_with(button::LB | button::RB, mask));

    let mut states = UsbInputStates::default();
    let _ = states.steer_menu_with_triggers(4, 0, 0.0, 0.0, mask);
    let mut held = 0;
    let mut all = Vec::new();
    for b in [button::LB, button::RB, button::X, button::Y] {
        held |= b;
        let (_, keys, count) = states.steer_menu_with_triggers(4, held, 0.0, 0.0, mask);
        all.extend_from_slice(&keys[..count]);
    }
    assert_eq!(all, [keycode::BUTTON_MODE], "only the close goes out");
    // A shoulder alone runs its tile when let go.
    let _ = states.steer_menu_with_triggers(5, 0, 0.0, 0.0, mask);
    let (_, _, count) = states.steer_menu_with_triggers(5, button::LB, 0.0, 0.0, mask);
    assert_eq!(count, 0);
    let (_, keys, count) = states.steer_menu_with_triggers(5, 0, 0.0, 0.0, mask);
    assert_eq!(&keys[..count], [keycode::BUTTON_L1]);
    // Start+Select closes a steered menu; Start or Select alone still reaches it on release.
    let ss = MENU_START_SELECT_MASK;
    let _ = states.steer_menu_with_triggers(7, 0, 0.0, 0.0, ss);
    let (_, _, count) = states.steer_menu_with_triggers(7, button::PLAY, 0.0, 0.0, ss);
    assert_eq!(count, 0);
    let (_, keys, count) = states.steer_menu_with_triggers(7, ss, 0.0, 0.0, ss);
    assert_eq!(&keys[..count], [keycode::BUTTON_MODE]);
    // The built-in combo no longer closes a menu while one is chosen.
    let _ = states.steer_menu_with_triggers(6, 0, 0.0, 0.0, mask);
    let _ = states.steer_menu_with_triggers(6, MENU_COMBO_MASK, 0.0, 0.0, mask);
    let (_, keys, count) = states.steer_menu_with_triggers(6, 0, 0.0, 0.0, mask);
    assert!(
        !keys[..count].contains(&keycode::BUTTON_MODE),
        "{:?}",
        &keys[..count]
    );
}

#[test]
fn android_menu_and_quit_combos_are_mutually_exclusive() {
    let quit_combos = [
        "select_lb_rb_y",
        "start_lb_rb_a",
        "start_lb_rb_b",
        "lb_rb_x_y",
        "lb_rb_a_b",
    ];
    let menu_combos = [
        "start_select",
        "start_select_lb_rb",
        "select_lb_rb_y",
        "start_lb_rb_a",
        "start_lb_rb_b",
        "lb_rb_x_y",
        "lb_rb_a_b",
    ];

    // Android defaults: Start+Select+LB+RB opens the Control Center and quit is off.
    assert_eq!(
        menu_combo_mask("start_select_lb_rb", "off"),
        MENU_COMBO_MASK
    );
    assert_eq!(quit_combo_mask("off"), 0);

    // Inactive/invalid quit strings never suppress the menu combo, even if both strings match.
    for inactive_quit in ["", "off", "start_select_lb_rb", "unknown"] {
        assert_eq!(quit_combo_mask(inactive_quit), 0, "quit={inactive_quit}");
        assert_eq!(
            menu_combo_mask("start_select_lb_rb", inactive_quit),
            MENU_COMBO_MASK,
            "quit={inactive_quit}"
        );
        assert_eq!(
            menu_combo_mask(inactive_quit, inactive_quit),
            MENU_COMBO_MASK,
            "matching inactive quit={inactive_quit} must fall back to default menu combo"
        );
    }

    // For every active quit combo, a conflicting menu combo yields to quit (0), while every other
    // menu combo remains active and distinct from the quit combo.
    for quit in quit_combos {
        let qmask = quit_combo_mask(quit);
        assert_ne!(qmask, 0, "quit={quit}");
        assert_eq!(
            menu_combo_mask("unset", quit),
            0,
            "unset stays off alongside quit={quit}"
        );
        for menu in menu_combos {
            let mmask = menu_combo_mask(menu, quit);
            if menu == quit {
                assert_eq!(mmask, 0, "conflict ({menu}, {quit}) must let quit win");
            } else {
                assert_ne!(mmask, 0, "non-conflict ({menu}, {quit}) stays active");
                assert_ne!(mmask, qmask, "({menu}, {quit}) masks must stay distinct");
            }
        }
    }
}
