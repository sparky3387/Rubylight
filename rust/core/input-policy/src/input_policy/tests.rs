use super::*;

#[test]
fn sdl_gamepad_compatibility_follows_attached_xbox_pads_and_explicit_choices() {
    let config = Config::default();
    for (count, automatic) in [(0, false), (1, true), (4, true), (5, false), (16, false)] {
        assert_eq!(sdl_gamepad_compatibility(&config, count), automatic);
        for (mode, expected) in [("auto", automatic), ("on", true), ("off", false)] {
            let mut config = Config::parse(&format!("sdl_gamepad_compatibility={mode}\n")).unwrap();
            assert_eq!(
                sdl_gamepad_compatibility(&config, count),
                expected,
                "{mode} {count}"
            );
            config.values.insert("controller".into(), "false".into());
            assert!(!sdl_gamepad_compatibility(&config, count));
        }
    }
}

/// #74: the chosen ViGEmBus pad is the only one its driver is asked for,
/// whatever the client is, and the retired names stay VHF pads.
#[test]
fn vigem_x360_is_chosen_by_name_only_and_never_replaced() {
    assert_eq!(gamepad_profile("vigem_x360"), VIGEM_X360);
    assert_eq!(gamepad_profile("x360"), VHF_XBOX_ONE);
    let policy = Policy::resolve(&Config::default()).unwrap();
    for kind in 0..=4 {
        for caps in [0, 8, 0x30, 0x38] {
            assert_eq!(
                policy.controller_profile(VIGEM_X360, kind, caps, VIGEM_PROFILES, false),
                Some(VIGEM_X360)
            );
        }
    }
    assert_eq!(policy.session_pad, VHF_XBOX_SERIES);
    for other in ["vhf_ds5", "usbip_ds5", "x360"] {
        let config = Config::parse(&format!("gamepad={other}\n")).unwrap();
        assert_eq!(
            Policy::resolve(&config).unwrap().session_pad,
            VHF_XBOX_SERIES
        );
    }
    let config = Config::parse("gamepad=vigem_x360\n").unwrap();
    assert_eq!(Policy::resolve(&config).unwrap().session_pad, VIGEM_X360);
}
/// #108: the ViGEmBus DualShock 4 is chosen by name only, whatever the client
/// is; a co-op session, which needs XInput, gets ViGEmBus's Xbox 360 pad.
#[test]
fn vigem_ds4_is_chosen_by_name_only_and_never_replaced() {
    assert_eq!(gamepad_profile("vigem_ds4"), VIGEM_DS4);
    assert_eq!(gamepad_profile("ds4"), VHF_DS4);
    let policy = Policy::resolve(&Config::default()).unwrap();
    for kind in 0..=4 {
        for caps in [0, 8, 0x30, 0x38] {
            assert_eq!(
                policy.controller_profile(VIGEM_DS4, kind, caps, VIGEM_PROFILES, false),
                Some(VIGEM_DS4)
            );
            // Automatic never picks a ViGEmBus pad.
            assert!(!matches!(
                policy.controller_profile(0, kind, caps, VIGEM_PROFILES, false),
                Some(VIGEM_X360 | VIGEM_DS4)
            ));
        }
    }
    let config = Config::parse("gamepad=vigem_ds4\n").unwrap();
    let policy = Policy::resolve(&config).unwrap();
    assert_eq!(policy.session_pad, VIGEM_X360);
    // Vibepollo's default: Back also clicks the touchpad.
    assert!(policy.ds4_back_as_touchpad_click);
    let config = Config::parse("ds4_back_as_touchpad_click=false\n").unwrap();
    assert!(!Policy::resolve(&config).unwrap().ds4_back_as_touchpad_click);
}
#[test]
fn only_a_switch2_pro_or_the_named_choice_gets_the_usb_switch2_pad() {
    assert_eq!(gamepad_profile("usbip_switch2"), USBIP_SWITCH2);
    let pro = Some((0x057E, 0x2069));
    assert!(wants_switch2(0, pro));
    assert!(wants_switch2(VHF_AUTO, pro));
    // A Switch 1 Pro Controller and controllers without an identity stay as they were.
    assert!(!wants_switch2(0, Some((0x057E, 0x2009))));
    assert!(!wants_switch2(0, None));
    // A pad chosen by name wins over the identity, and the named Switch 2 pad
    // is every controller's.
    assert!(!wants_switch2(VHF_SWITCH, pro));
    assert!(!wants_switch2(VHF_XBOX_SERIES, pro));
    assert!(wants_switch2(USBIP_SWITCH2, None));
}
#[test]
fn retired_vigem_choices_select_the_vhf_pad_of_their_family() {
    assert_eq!(gamepad_profile("x360"), VHF_XBOX_ONE);
    assert_eq!(gamepad_profile("ds4"), VHF_DS4);
    assert_eq!(gamepad_profile("vhf_xbox_one"), VHF_XBOX_ONE);
    assert_eq!(gamepad_profile("vhf_ds4"), VHF_DS4);
    assert_eq!(gamepad_profile("auto"), 0);
    let policy = Policy::resolve(&Config::default()).unwrap();
    let vhf = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6);
    // Whatever the client is, including an Android phone with no motion
    // or touchpad and one that sends no arrival at all.
    for kind in 0..=4 {
        for caps in [0, 8, 0x30, 0x38] {
            assert_eq!(
                policy.controller_profile(gamepad_profile("x360"), kind, caps, vhf, false),
                Some(VHF_XBOX_ONE)
            );
            assert_eq!(
                policy.controller_profile(gamepad_profile("ds4"), kind, caps, vhf, false),
                Some(VHF_DS4)
            );
        }
    }
    // A driver without the Xbox One profile still gives an Xbox pad.
    assert_eq!(
        policy.controller_profile(gamepad_profile("x360"), 1, 0, 1 << 3, false),
        Some(VHF_XBOX_SERIES)
    );
}
#[test]
fn independent_controllers_match_client_type_and_available_driver_profiles() {
    let policy = Policy::resolve(&Config::default()).unwrap();
    let all = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6);
    assert_eq!(policy.controller_profile(0, 1, 0x4, all, false), Some(4));
    assert_eq!(policy.controller_profile(0, 2, 0, all, false), Some(6));
    assert_eq!(policy.controller_profile(0, 3, 0x30, all, false), Some(7));
    assert_eq!(policy.controller_profile(0, 0, 8, all, false), Some(6));
    assert_eq!(policy.controller_profile(5, 3, 0, all, false), Some(5));
    assert_eq!(policy.controller_profile(0, 2, 0, 1 << 3, false), Some(4));
    // An Xbox-type controller with motion or a touchpad (a Steam Deck), as
    // in Vibepollo; without either it stays an Xbox pad.
    assert_eq!(
        policy.controller_profile(0, 1, 0x30 | 8, all, false),
        Some(6)
    );
    assert_eq!(policy.controller_profile(0, 1, 0x30, all, false), Some(6));
    let plain =
        Policy::resolve(&Config::parse("motion_as_ds4=false\ntouchpad_as_ds4=false\n").unwrap())
            .unwrap();
    assert_eq!(
        plain.controller_profile(0, 1, 0x30 | 8, all, false),
        Some(4)
    );
}
#[test]
fn a_nintendo_controller_keeps_its_gyro_on_a_driver_without_the_switch_profile() {
    let policy = Policy::resolve(&Config::default()).unwrap();
    let no_switch = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5);
    assert_eq!(
        policy.controller_profile(0, 3, 0x30, no_switch, false),
        Some(VHF_DUALSENSE)
    );
    assert_eq!(
        policy.controller_profile(0, 3, 0x30, (1 << 3) | (1 << 4), false),
        Some(VHF_DS4)
    );
    // Without motion sensors, or with only Xbox pads, it is an Xbox pad.
    assert_eq!(
        policy.controller_profile(0, 3, 0, no_switch, false),
        Some(VHF_XBOX_SERIES)
    );
    assert_eq!(
        policy.controller_profile(0, 3, 0x30, 1 << 3, false),
        Some(VHF_XBOX_SERIES)
    );
    // A PlayStation controller whose DualSense is missing keeps motion on a DS4.
    assert_eq!(
        policy.controller_profile(0, 2, 0x30, (1 << 3) | (1 << 4), false),
        Some(VHF_DS4)
    );
}
#[test]
fn a_steam_deck_with_its_sensors_gets_a_dualsense_and_without_them_an_xbox_pad() {
    let policy = Policy::resolve(&Config::default()).unwrap();
    let vhf = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6);
    // What Moonlight announces for a Deck with Steam Input off: gyro and
    // accelerometer, and with SDL 3 both trackpads.
    for caps in [0x30, 0x38, 0x138] {
        assert_eq!(
            policy.controller_profile(0, CTYPE_STEAM, caps, vhf, false),
            Some(VHF_DUALSENSE)
        );
    }
    assert_eq!(
        policy.controller_profile(0, CTYPE_STEAM, 0, vhf, false),
        Some(4)
    );
    let plain =
        Policy::resolve(&Config::parse("motion_as_ds4=false\ntouchpad_as_ds4=false\n").unwrap())
            .unwrap();
    assert_eq!(
        plain.controller_profile(0, CTYPE_STEAM, 0x138, vhf, false),
        Some(4)
    );
    // An explicit profile is kept.
    assert_eq!(
        policy.controller_profile(VHF_DS4, CTYPE_STEAM, 0x138, vhf, false),
        Some(VHF_DS4)
    );
}
/// On-screen Steam Controller controls (grip and stick touch; older Nightjar versions added a
/// touchpad, 0x608) never make player 1 a DualSense through that touchpad under Automatic: it
/// has none of their back buttons or grips, and Xbox-only games would lose the controller.
#[test]
fn on_screen_steam_controls_never_pick_a_dualsense_by_their_touchpad() {
    let policy = Policy::resolve(&Config::default()).unwrap();
    let vhf = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6) | (1 << 8);
    for kind in [0, 1] {
        for caps in [0x608, 0x600, 0x208, 0x408, 0x200, 0x400] {
            assert_eq!(
                policy.controller_profile(0, kind, caps, vhf, false),
                Some(VHF_XBOX_SERIES),
                "kind {kind}, capabilities {caps:#x}"
            );
            assert!(steam_controls(kind, caps));
        }
        // Motion still selects a DualSense: a pad sharing player 1 keeps its gyro.
        for caps in [0x630, 0x638] {
            assert_eq!(
                policy.controller_profile(0, kind, caps, vhf, false),
                Some(VHF_DUALSENSE)
            );
        }
        // A touchpad without them is a DualSense, as before.
        assert_eq!(
            policy.controller_profile(0, kind, 8, vhf, false),
            Some(VHF_DUALSENSE)
        );
        assert!(!steam_controls(kind, 0x138));
    }
    // PlayStation, Nintendo and Steam controllers keep their pads.
    assert_eq!(
        policy.controller_profile(0, 2, 0x608, vhf, false),
        Some(VHF_DUALSENSE)
    );
    assert_eq!(
        policy.controller_profile(0, 3, 0x608, vhf, false),
        Some(VHF_SWITCH)
    );
    assert_eq!(
        policy.controller_profile(0, CTYPE_STEAM, 0x608, vhf, false),
        Some(VHF_DUALSENSE)
    );
    for kind in [2, 3, CTYPE_STEAM] {
        assert!(!steam_controls(kind, 0x608));
    }
    // A type chosen by name is kept.
    for named in [VHF_DUALSENSE, VHF_DS4, VHF_STEAM_CONTROLLER] {
        assert_eq!(
            policy.controller_profile(named, 1, 0x608, vhf, false),
            Some(named)
        );
    }
}

#[test]
fn individual_joycon_identities_select_joycon_profiles_and_fall_back_to_switch_pro() {
    use rubylight_protocol::controller_identity::{
        NINTENDO, SWITCH_JOYCON_LEFT, SWITCH_JOYCON_PAIR, SWITCH_JOYCON_RIGHT, SWITCH2_JOYCON_LEFT,
        SWITCH2_JOYCON_RIGHT,
    };
    let policy = Policy::resolve(&Config::default()).unwrap();
    let base_vhf = (1 << (VHF_XBOX_SERIES - 1))
        | (1 << (VHF_DS4 - 1))
        | (1 << (VHF_DUALSENSE - 1))
        | (1 << (VHF_SWITCH - 1));
    let full_vhf =
        base_vhf | (1 << (VHF_SWITCH_JOYCON_LEFT - 1)) | (1 << (VHF_SWITCH_JOYCON_RIGHT - 1));

    // Individual Joy-Con (L) / (R) get dedicated VHF Joy-Con profiles when the driver offers them.
    for pid in [SWITCH_JOYCON_LEFT, SWITCH2_JOYCON_LEFT] {
        assert_eq!(
            policy.controller_profile_for(0, 3, 0x30, Some((NINTENDO, pid)), full_vhf, false),
            Some(VHF_SWITCH_JOYCON_LEFT)
        );
        assert_eq!(
            policy.controller_profile_for(0, 3, 0x30, Some((NINTENDO, pid)), base_vhf, false),
            Some(VHF_SWITCH),
            "older drivers without Joy-Con profiles fall back to Switch Pro before DualSense"
        );
        assert_eq!(
            pad_back_grips(0, Some((NINTENDO, pid))),
            PADDLES[1] | PADDLES[3]
        );
    }
    for pid in [SWITCH_JOYCON_RIGHT, SWITCH2_JOYCON_RIGHT] {
        assert_eq!(
            policy.controller_profile_for(0, 3, 0x30, Some((NINTENDO, pid)), full_vhf, false),
            Some(VHF_SWITCH_JOYCON_RIGHT)
        );
        assert_eq!(
            policy.controller_profile_for(0, 3, 0x30, Some((NINTENDO, pid)), base_vhf, false),
            Some(VHF_SWITCH),
            "older drivers without Joy-Con profiles fall back to Switch Pro before DualSense"
        );
        assert_eq!(
            pad_back_grips(0, Some((NINTENDO, pid))),
            PADDLES[0] | PADDLES[2]
        );
    }
    // Combined Joy-Con pair (0x2008) and Switch Pro (0x2009) stay on Switch Pro.
    for pid in [SWITCH_JOYCON_PAIR, 0x2009] {
        assert_eq!(
            policy.controller_profile_for(0, 3, 0x30, Some((NINTENDO, pid)), full_vhf, false),
            Some(VHF_SWITCH)
        );
    }
    // Explicit host gamepad setting overrides Automatic Joy-Con selection.
    assert_eq!(
        policy.controller_profile_for(
            VHF_SWITCH,
            3,
            0x30,
            Some((NINTENDO, SWITCH_JOYCON_RIGHT)),
            full_vhf,
            false
        ),
        Some(VHF_SWITCH)
    );
}
/// Under Automatic, on-screen Steam Controller controls get a Steam Controller when the
/// stream's app starts through Steam, Steam was running as the controller connected and the
/// driver has one. Otherwise, the Desktop and a program started directly included, they get
/// the pad they would get without Steam, never a DualSense for their touchpad.
#[test]
fn on_screen_steam_controls_get_a_steam_controller_in_a_steam_app_while_steam_runs() {
    let desktop = Policy::resolve(&Config::default()).unwrap();
    assert!(!desktop.steam_app, "only the host sets it, from the launch");
    let mut policy = desktop.clone();
    policy.steam_app = true;
    let vhf = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6);
    let with_steam = vhf | (1 << (VHF_STEAM_CONTROLLER - 1));
    for kind in [0, 1] {
        // An older Nightjar's 0x608, the new 0x600, either touch alone, and with motion.
        for caps in [0x608, 0x600, 0x208, 0x408, 0x630] {
            assert_eq!(
                policy.controller_profile(0, kind, caps, with_steam, true),
                Some(VHF_STEAM_CONTROLLER),
                "kind {kind}, capabilities {caps:#x}"
            );
            let otherwise = if caps & 0x30 != 0 {
                VHF_DUALSENSE
            } else {
                VHF_XBOX_SERIES
            };
            // Steam was not running, or the driver has no Steam Controller.
            assert_eq!(
                policy.controller_profile(0, kind, caps, with_steam, false),
                Some(otherwise),
                "kind {kind}, capabilities {caps:#x}"
            );
            assert_eq!(
                policy.controller_profile(0, kind, caps, vhf, true),
                Some(otherwise),
                "kind {kind}, capabilities {caps:#x}"
            );
            // The Desktop or a program started directly, though Steam runs.
            assert_eq!(
                desktop.controller_profile(0, kind, caps, with_steam, true),
                Some(otherwise),
                "kind {kind}, capabilities {caps:#x}"
            );
        }
    }
    // Without motion selecting a DualSense, a driver lacking the profile gives an Xbox pad.
    let mut plain = Policy::resolve(&Config::parse("motion_as_ds4=false\n").unwrap()).unwrap();
    plain.steam_app = true;
    assert_eq!(
        plain.controller_profile(0, 1, 0x630, vhf, true),
        Some(VHF_XBOX_SERIES)
    );
    assert_eq!(
        plain.controller_profile(0, 1, 0x630, with_steam, true),
        Some(VHF_STEAM_CONTROLLER)
    );
    // Types chosen by name, PlayStation, Nintendo and Steam controllers, and pads without the
    // controls get what they got before, Steam or not.
    for named in [VHF_XBOX_SERIES, VHF_DS4, VHF_DUALSENSE] {
        assert_eq!(
            policy.controller_profile(named, 1, 0x600, with_steam, true),
            Some(named)
        );
    }
    assert_eq!(
        policy.controller_profile(0, 2, 0x608, with_steam, true),
        Some(VHF_DUALSENSE)
    );
    assert_eq!(
        policy.controller_profile(0, 3, 0x608, with_steam, true),
        Some(VHF_SWITCH)
    );
    // A Steam Deck (without SC26-only settings/attributes capabilities) keeps its DualSense
    // fallback; a physical Steam Controller (2026) with its SC26 capabilities selects
    // VHF_STEAM_CONTROLLER when Steam is running and the driver offers it (nightjar#395).
    assert_eq!(
        policy.controller_profile(0, CTYPE_STEAM, 0x608, with_steam, true),
        Some(VHF_DUALSENSE)
    );
    assert_eq!(
        policy.controller_profile(0, CTYPE_STEAM, 0x7e08, with_steam, true),
        Some(VHF_STEAM_CONTROLLER)
    );
    assert_eq!(
        policy.controller_profile(0, CTYPE_STEAM, 0, with_steam, true),
        Some(VHF_XBOX_SERIES)
    );
    assert_eq!(
        policy.controller_profile(0, 1, 8, with_steam, true),
        Some(VHF_DUALSENSE)
    );
    assert_eq!(
        policy.controller_profile(0, 1, 0, with_steam, true),
        Some(VHF_XBOX_SERIES)
    );
}

#[test]
fn physical_steam_controller_2026_selects_vhf_steam_and_avoids_steam_deck_under_automatic() {
    use rubylight_protocol::controller_identity::{
        STEAM_CONTROLLER_2026_BLE, STEAM_CONTROLLER_2026_PUCK, STEAM_CONTROLLER_2026_USB,
        STEAM_DECK, VALVE,
    };
    use rubylight_protocol::steam_controller::{
        LI_CCAP_STEAM_ATTRIBUTES, LI_CCAP_STEAM_HAPTIC, LI_CCAP_STEAM_SETTINGS,
    };
    let desktop = Policy::resolve(&Config::default()).unwrap();
    let mut steam_app = desktop.clone();
    steam_app.steam_app = true;
    let vhf = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6);
    let with_steam = vhf | (1 << (VHF_STEAM_CONTROLLER - 1));
    let sc26_full = 0x7f7b;
    let sc26_ble_no_motion = 0x7f4b;

    // Physical SC26 over USB, BLE, wireless puck (28de:1304, nightjar#395), or pre-attach
    // without identity: never attaches as Steam Deck under Auto, and selects VHF_STEAM_CONTROLLER
    // on both Desktop and Steam apps whenever Steam is running and the driver supports it.
    for (caps, identity) in [
        (sc26_full, Some((VALVE, STEAM_CONTROLLER_2026_USB))),
        (sc26_full, Some((VALVE, STEAM_CONTROLLER_2026_PUCK))),
        (sc26_ble_no_motion, Some((VALVE, STEAM_CONTROLLER_2026_BLE))),
        (0x0138, Some((VALVE, STEAM_CONTROLLER_2026_PUCK))),
        (sc26_full, None),
        (sc26_ble_no_motion, None),
        (LI_CCAP_STEAM_SETTINGS, None),
        (LI_CCAP_STEAM_ATTRIBUTES, None),
    ] {
        assert!(
            is_physical_steam_controller(CTYPE_STEAM, caps, identity),
            "caps={caps:#x}, identity={identity:?}"
        );
        assert!(
            !wants_steam_deck(0, DeckPad::Auto, Some((CTYPE_STEAM, caps)), identity),
            "Auto must not attach Steam Deck for physical SC26: caps={caps:#x}, id={identity:?}"
        );
        assert!(
            wants_steam_deck(0, DeckPad::SteamDeck, Some((CTYPE_STEAM, caps)), identity),
            "explicit steam_deck_controller=steam_deck still overrides"
        );
        for policy in [&desktop, &steam_app] {
            assert_eq!(
                policy.controller_profile_for(0, CTYPE_STEAM, caps, identity, with_steam, true),
                Some(VHF_STEAM_CONTROLLER),
                "caps={caps:#x}, id={identity:?}"
            );
            // Without Steam running or without driver support, falls back to DualSense/Xbox.
            let expected_fallback = if caps & 0x38 != 0 {
                VHF_DUALSENSE
            } else {
                VHF_XBOX_SERIES
            };
            assert_eq!(
                policy.controller_profile_for(0, CTYPE_STEAM, caps, identity, with_steam, false),
                Some(expected_fallback),
                "Steam not running fallback: caps={caps:#x}"
            );
            assert_eq!(
                policy.controller_profile_for(0, CTYPE_STEAM, caps, identity, vhf, true),
                Some(expected_fallback),
                "old driver fallback: caps={caps:#x}"
            );
            // Explicit profile choice is always respected.
            assert_eq!(
                policy.controller_profile_for(
                    VHF_XBOX_SERIES,
                    CTYPE_STEAM,
                    caps,
                    identity,
                    with_steam,
                    true
                ),
                Some(VHF_XBOX_SERIES)
            );
            assert_eq!(
                policy.controller_profile_for(
                    VHF_STEAM_CONTROLLER,
                    CTYPE_STEAM,
                    caps,
                    identity,
                    with_steam,
                    false
                ),
                Some(VHF_STEAM_CONTROLLER)
            );
        }
    }

    // Client-side connect_as overrides (Xbox, PlayStation, Nintendo) must be respected even when
    // ControllerIdentity reported the physical SC26 VID/PID, and PS 0x4000 speaker must never
    // collide with LI_CCAP_STEAM_ATTRIBUTES.
    let puck = Some((VALVE, STEAM_CONTROLLER_2026_PUCK));
    assert!(!is_physical_steam_controller(1, 0x0007, puck));
    assert!(!is_physical_steam_controller(
        2,
        LI_CCAP_STEAM_ATTRIBUTES,
        puck
    ));
    assert!(!is_physical_steam_controller(3, 0x0030, puck));
    assert_eq!(
        desktop.controller_profile_for(0, 1, 0x0007, puck, with_steam, true),
        Some(VHF_XBOX_SERIES)
    );
    assert_eq!(
        desktop.controller_profile_for(0, 2, LI_CCAP_STEAM_ATTRIBUTES, puck, with_steam, true),
        Some(VHF_DUALSENSE)
    );

    // Genuine Steam Deck (with or without identity), legacy 2015 Steam Controller, and a non-SC26
    // controller pinned to LI_CTYPE_STEAM (which only adds LI_CCAP_STEAM_HAPTIC) are not SC26 and
    // preserve their existing Deck/fallback paths.
    for (caps, identity) in [
        (0x0138, Some((VALVE, STEAM_DECK))),
        (0x7f7b, Some((VALVE, STEAM_DECK))),
        (0x0138, None),
        (0x0007, None),
        (0x0608, None),
        (0x0008, Some((VALVE, 0x1102))),
        (0x0008, Some((VALVE, 0x1142))),
        (LI_CCAP_STEAM_HAPTIC, Some((0x045E, 0x0B12))),
        (0x1e00, None),
    ] {
        assert!(
            !is_physical_steam_controller(CTYPE_STEAM, caps, identity),
            "must not classify as SC26: caps={caps:#x}, id={identity:?}"
        );
        assert!(
            wants_steam_deck(0, DeckPad::Auto, Some((CTYPE_STEAM, caps)), identity),
            "Deck Auto must still apply: caps={caps:#x}, id={identity:?}"
        );
        assert!(
            !wants_steam_deck(0, DeckPad::VirtualPad, Some((CTYPE_STEAM, caps)), identity),
            "VirtualPad disables Deck"
        );
        assert!(
            !wants_steam_deck(
                VHF_STEAM_CONTROLLER,
                DeckPad::SteamDeck,
                Some((CTYPE_STEAM, caps)),
                identity
            ),
            "named vhf_steam disables Deck"
        );
    }
}
#[test]
fn the_steam_controller_and_a_switch2_pro_carry_their_back_grips() {
    let all = PADDLES.iter().fold(0, |mask, flag| mask | flag);
    assert_eq!(pad_back_grips(VHF_STEAM_CONTROLLER, None), all);
    assert_eq!(pad_back_grips(USBIP_SWITCH2, None), PADDLES[0] | PADDLES[1]);
    use rubylight_protocol::controller_identity::{NINTENDO, SWITCH2_PRO};
    // Automatic: a client's Switch 2 Pro Controller becomes one.
    assert_eq!(
        pad_back_grips(0, Some((NINTENDO, SWITCH2_PRO))),
        PADDLES[0] | PADDLES[1]
    );
    assert_eq!(pad_back_grips(0, None), 0);
    assert_eq!(
        pad_back_grips(VHF_XBOX_SERIES, Some((NINTENDO, SWITCH2_PRO))),
        0
    );
}

#[test]
fn back_grips_pass_through_until_mapped() {
    let all = PADDLES.iter().fold(0, |mask, flag| mask | flag);
    let policy = Policy::resolve(&Config::default()).unwrap();
    assert_eq!(policy.back_grips, [None; 4]);
    assert_eq!(policy.unmapped_back_grips(), all);
    assert_eq!(
        policy.map_back_grips(all | 0x1000, 7, 9),
        (all | 0x1000, 7, 9)
    );
}
#[test]
fn touchpad_click_and_misc_reach_the_pad_unchanged() {
    // A client's remapped extra buttons arrive as these flags; the VHF
    // driver gets them as they are, so nothing on the way may drop them.
    let extended = 0x10_0000 | 0x20_0000;
    let mapped = Policy::resolve(
        &Config::parse("back_grip_r4=a\nback_grip_l4=b\nback_grip_r5=x\nback_grip_l5=y\n").unwrap(),
    )
    .unwrap();
    for policy in [Policy::resolve(&Config::default()).unwrap(), mapped] {
        assert_eq!(policy.map_back_grips(extended, 0, 0), (extended, 0, 0));
    }
    let mut back = BackButton::default();
    let timeout = Some(Duration::from_millis(500));
    assert_eq!(
        back.update(extended | 0x20, Duration::ZERO, timeout),
        extended | 0x20
    );
    assert_eq!(
        back.update(extended, Duration::from_millis(10), timeout),
        extended
    );
}
#[test]
fn mapped_back_grips_press_their_button_or_trigger_instead() {
    let policy = Policy::resolve(
        &Config::parse("back_grip_r4=a\nback_grip_l4=lt\nback_grip_r5=rt\nback_grip_l5=nonsense\n")
            .unwrap(),
    )
    .unwrap();
    let [r4, l4, r5, l5] = PADDLES;
    assert_eq!(
        policy.back_grips,
        [
            Some(GripTarget::Buttons(0x1000)),
            Some(GripTarget::LeftTrigger),
            Some(GripTarget::RightTrigger),
            None
        ]
    );
    assert_eq!(policy.unmapped_back_grips(), l5);
    // R4 presses A; held with A itself, A stays down.
    assert_eq!(policy.map_back_grips(r4, 0, 0), (0x1000, 0, 0));
    assert_eq!(policy.map_back_grips(r4 | 0x1000, 0, 0), (0x1000, 0, 0));
    // The trigger grips pull their trigger all the way, whatever it was at.
    assert_eq!(policy.map_back_grips(l4 | 0x10, 40, 50), (0x10, 255, 50));
    assert_eq!(policy.map_back_grips(r5, 40, 50), (0, 40, 255));
    // Released grips press nothing; the unmapped one passes through.
    assert_eq!(policy.map_back_grips(0x2000, 40, 50), (0x2000, 40, 50));
    assert_eq!(policy.map_back_grips(l5, 0, 0), (l5, 0, 0));
    // Every value the console offers maps to something.
    for value in [
        "a",
        "b",
        "x",
        "y",
        "lb",
        "rb",
        "lt",
        "rt",
        "l3",
        "r3",
        "back",
        "start",
        "guide",
        "dpad_up",
        "dpad_down",
        "dpad_left",
        "dpad_right",
        "touchpad",
        "misc",
    ] {
        assert!(grip_target("back_grip_r4", value).is_some(), "{value}");
    }
    assert_eq!(grip_target("back_grip_r4", "none"), None);
}
#[test]
fn the_steam_input_hint_names_a_deck_whose_sensors_did_not_arrive() {
    for name in ["steamdeck", "Steam Deck", "steam-deck (OLED)"] {
        let hint = steam_input_hint(name, 0x47).unwrap();
        assert!(hint.starts_with(name));
        assert!(hint.contains("disable Steam Input"));
        assert!(steam_input_hint(name, 0x03).is_some());
    }
    // A Deck that passes its own controls on, and other devices.
    assert_eq!(steam_input_hint("Steam Deck", 0x138), None);
    assert_eq!(steam_input_hint("Steam Deck", 0x30), None);
    assert_eq!(steam_input_hint("Pixel 8", 0), None);
    assert_eq!(steam_input_hint("Deck", 0), None);
}
#[test]
fn the_steam_deck_controller_setting_falls_back_to_auto() {
    assert_eq!(deck_pad("auto"), DeckPad::Auto);
    assert_eq!(deck_pad("steam_deck"), DeckPad::SteamDeck);
    assert_eq!(deck_pad("virtual_pad"), DeckPad::VirtualPad);
    assert_eq!(deck_pad("dualsense"), DeckPad::Auto);
    let policy = Policy::resolve(&Default::default()).unwrap();
    assert_eq!(policy.steam_deck, DeckPad::Auto);
}
#[test]
fn retired_dualsense_gain_does_not_change_pad_hardware() {
    let saved = Config::parse("dualsense_haptics_gain = 2.5\n").unwrap();
    assert!(!saved.values.contains_key("dualsense_haptics_gain"));
    let default = Policy::resolve(&Config::default()).unwrap();
    assert!(default.same_pad_hardware(&Policy::resolve(&saved).unwrap()));
}
#[test]
fn key_repeat_delay_follows_vibepollo() {
    let delay = |value: &str| {
        let config = Config::parse(&format!("key_repeat_delay={value}\n")).unwrap();
        Policy::resolve(&config).unwrap().repeat_delay
    };
    assert_eq!(delay("0"), None);
    assert_eq!(delay("-5"), Some(Duration::from_millis(250)));
    assert_eq!(delay("250"), Some(Duration::from_millis(250)));
    assert_eq!(delay("999999"), Some(Duration::from_millis(60000)));
    assert_eq!(
        Policy::resolve(&Config::default()).unwrap().repeat_delay,
        Some(Duration::from_millis(250))
    );
}
#[test]
fn the_absolute_left_release_delay_is_fixed_at_two_milliseconds() {
    assert_eq!(
        Policy::resolve(&Config::default())
            .unwrap()
            .left_release_delay,
        Duration::from_millis(2)
    );
}
#[test]
fn key_repeat_frequency_cannot_overflow_the_repeat_timer() {
    let period = |value: &str| {
        let config = Config::parse(&format!("key_repeat_frequency={value}\n")).unwrap();
        Policy::resolve(&config).unwrap().repeat_period
    };
    let default = Duration::from_secs_f64(1.0 / 30.0);
    for value in ["0", "1e-30", "5e-324", "NaN", "inf", "-1", "1001"] {
        assert_eq!(period(value), default, "{value}");
    }
    for value in ["1e-19", "1e-15", "0.001"] {
        assert!(
            std::time::Instant::now()
                .checked_add(period(value))
                .is_some()
        );
    }
    assert_eq!(period("0.5"), Duration::from_secs(2));
    assert_eq!(period("1000"), Duration::from_millis(1));
}
#[test]
fn a_quoted_key_repeat_frequency_is_read_like_the_console_shows_it() {
    let config = Config::parse("key_repeat_frequency=\"30\"\n").unwrap();
    assert_eq!(
        Policy::resolve(&config).unwrap().repeat_period,
        Duration::from_secs_f64(1.0 / 30.0)
    );
    let config = Config::parse("key_repeat_frequency=\" 12.5 \"\n").unwrap();
    assert_eq!(
        Policy::resolve(&config).unwrap().repeat_period,
        Duration::from_millis(80)
    );
}
#[test]
fn held_back_emits_one_home_pulse_and_requires_release_before_rearming() {
    let mut button = BackButton::default();
    let delay = Some(Duration::from_millis(500));
    let at = Duration::from_millis;
    assert_eq!(button.update(0x20 | 0x1000, at(0), delay), 0x1020);
    assert_eq!(button.poll(at(499), delay), None);
    assert_eq!(button.poll(at(500), delay), Some(0x1400));
    assert_eq!(button.update(0x20 | 0x2000, at(550), delay), 0x2400);
    assert_eq!(button.poll(at(600), delay), Some(0x2000));
    assert_eq!(button.poll(at(5000), delay), None);
    assert_eq!(button.update(0, at(5001), delay), 0);
    assert_eq!(button.update(0x20, at(5002), None), 0x20);
    assert_eq!(button.poll(at(8000), None), None);
}
#[test]
fn disabled_devices_and_explicit_right_alt_mapping_keep_legacy_precedence() {
    let p=Policy::resolve(&Config::parse("keyboard=disabled\nmouse=enabled\ncontroller=false\nkeybindings=[165,166]\nkey_rightalt_to_key_win=true\n").unwrap()).unwrap();
    assert!(!p.allows(&Input::Text("a".into())));
    assert!(p.allows(&Input::Relative { x: 2, y: -3 }));
    assert!(!p.allows(&Input::Arrival {
        id: 0,
        kind: 0,
        capabilities: 0,
        buttons: 0
    }));
    assert_eq!(p.key(0xa5), 0xa6);
    assert_eq!(p.key(0x11), 0xa2);
}

#[test]
fn mouse_mode_defaults_to_auto_and_reads_foundations_names() {
    assert_eq!(
        Policy::resolve(&Config::default()).unwrap().mouse_mode,
        MouseMode::Auto
    );
    for (value, mode) in [
        ("auto", MouseMode::Auto),
        ("virtual_mouse", MouseMode::VirtualMouse),
        ("vmouse", MouseMode::VirtualMouse),
        ("injection", MouseMode::Injection),
        ("SendInput", MouseMode::Injection),
        ("nonsense", MouseMode::Auto),
    ] {
        let config = Config::parse(&format!(
            "mouse_mode = {value}
"
        ))
        .unwrap();
        assert_eq!(MouseMode::resolve(&config), mode, "{value}");
    }
    assert!(MouseMode::Auto.wants_virtual());
    assert!(!MouseMode::Injection.wants_virtual());
}

#[test]
fn touchpad_packets_need_the_mouse_and_native_touchpad() {
    let touchpad = Input::Touchpad {
        frame: true,
        buttons: 0,
        width_mm: 0,
        height_mm: 0,
        contacts: [crate::virtual_hid::Contact {
            event: 0,
            id: 0,
            x: 0.,
            y: 0.,
        }; 5],
        contacts_len: 0,
    };
    assert!(
        Policy::resolve(&Config::default())
            .unwrap()
            .allows(&touchpad)
    );
    for text in [
        "native_touchpad = false
",
        "mouse = false
",
    ] {
        let policy = Policy::resolve(&Config::parse(text).unwrap()).unwrap();
        assert!(!policy.allows(&touchpad), "{text}");
    }
}

#[test]
fn back_button_timeout_is_off_by_default_and_clamps_to_sixty_seconds() {
    let resolved = |text: &str| {
        Policy::resolve(&Config::parse(text).unwrap())
            .unwrap()
            .back_button_timeout
    };
    assert_eq!(resolved(""), None);
    assert_eq!(resolved("back_button_timeout = -1\n"), None);
    assert_eq!(resolved("back_button_timeout = -50\n"), None);
    assert_eq!(resolved("back_button_timeout = bogus\n"), None);
    assert_eq!(resolved("back_button_timeout = 0\n"), Some(Duration::ZERO));
    assert_eq!(
        resolved("back_button_timeout = 500\n"),
        Some(Duration::from_millis(500))
    );
    assert_eq!(
        resolved("back_button_timeout = 999999\n"),
        Some(Duration::from_millis(60000))
    );
}

#[test]
fn guide_button_chord_parses_single_buttons_aliases_and_chords_and_rejects_invalid() {
    assert_eq!(GuideButtonChord::default().buttons(), BACK_BUTTON_MASK);
    assert_eq!(GuideButtonChord::default().to_string(), "back");
    assert_eq!(
        GuideButtonChord::parse("").unwrap(),
        GuideButtonChord::default()
    );
    assert_eq!(
        GuideButtonChord::parse("   ").unwrap(),
        GuideButtonChord::default()
    );
    assert_eq!(
        GuideButtonChord::parse("Select").unwrap(),
        GuideButtonChord::default()
    );

    let quad = GuideButtonChord::parse(" LB + rb + Start + select ").unwrap();
    assert_eq!(quad.buttons(), 0x0100 | 0x0200 | 0x0010 | 0x0020);
    assert_eq!(quad.to_string(), "lb+rb+start+back");
    assert_eq!(GuideButtonChord::parse("l1+r1+menu+view").unwrap(), quad);
    assert_eq!(
        GuideButtonChord::parse("r4+l4").unwrap().buttons(),
        PADDLES[0] | PADDLES[1]
    );
    assert_eq!(
        GuideButtonChord::parse("dpad_up+a+touchpad+misc")
            .unwrap()
            .buttons(),
        0x0001 | 0x1000 | 0x10_0000 | 0x20_0000
    );

    // Invalid inputs fail with clear messages.
    for bad in [
        "guide", "lb+guide", "home", "steam", "lb+", "+rb", "lb++rb", "lt+rt", "bogus",
    ] {
        assert!(GuideButtonChord::parse(bad).is_err(), "{bad}");
    }

    // Invalid config value falls back to default Back/Select.
    let cfg = Config::parse("guide_button_chord = bogus\n").unwrap();
    assert_eq!(guide_button_chord(&cfg), GuideButtonChord::default());

    // A paddle bound to guide_button_chord with back_button_timeout enabled suppresses the
    // unmapped-back-grip hint, while keeping the hint when timeout is off.
    let active = Policy::resolve(
        &Config::parse("back_button_timeout = 500\nguide_button_chord = r4\n").unwrap(),
    )
    .unwrap();
    assert_eq!(active.unmapped_back_grips() & PADDLES[0], 0);
    assert_ne!(active.unmapped_back_grips() & PADDLES[1], 0);
    let inactive = Policy::resolve(
        &Config::parse("back_button_timeout = -1\nguide_button_chord = r4\n").unwrap(),
    )
    .unwrap();
    assert_ne!(inactive.unmapped_back_grips() & PADDLES[0], 0);
}

#[test]
fn multi_button_guide_chord_fires_on_hold_and_suppresses_staggered_release() {
    let chord = GuideButtonChord::parse("lb+rb+start+select")
        .unwrap()
        .buttons();
    let mut state = BackButton::default();
    let delay = Some(Duration::from_millis(500));
    let at = Duration::from_millis;

    // Staggered press of LB -> LB+RB -> LB+RB+Start passes through until the full chord is held.
    assert_eq!(state.update_with_chord(0x0100, at(0), delay, chord), 0x0100);
    assert_eq!(
        state.update_with_chord(0x0300, at(10), delay, chord),
        0x0300
    );
    assert_eq!(
        state.update_with_chord(0x0310, at(20), delay, chord),
        0x0310
    );

    // Full chord + unrelated button A arms at t=30.
    assert_eq!(
        state.update_with_chord(chord | 0x1000, at(30), delay, chord),
        chord | 0x1000
    );
    assert_eq!(state.poll_with_chord(at(529), delay, chord), None);

    // At t=530, Guide pulses on and all four chord buttons are suppressed while A stays held.
    assert_eq!(
        state.poll_with_chord(at(530), delay, chord),
        Some(0x1000 | 0x0400)
    );

    // Staggered finger release (LB lifted first, then RB+Start still down) must NOT leak RB/Start/Select.
    assert_eq!(
        state.update_with_chord(0x0230 | 0x1000, at(560), delay, chord),
        0x1000 | 0x0400
    );
    assert_eq!(state.poll_with_chord(at(630), delay, chord), Some(0x1000));
    assert_eq!(
        state.update_with_chord(0x0010, at(650), delay, chord),
        0x0000,
        "remaining Start stays suppressed until every button in the chord is released"
    );

    // Once all four chord buttons are released, pressing Start alone works normally again and the
    // chord re-arms cleanly.
    assert_eq!(state.update_with_chord(0, at(680), delay, chord), 0);
    assert_eq!(
        state.update_with_chord(0x0010, at(700), delay, chord),
        0x0010
    );

    // 0 ms timeout fires immediately when the full chord is pressed.
    assert_eq!(
        state.update_with_chord(chord, at(800), Some(Duration::ZERO), chord),
        0x0400
    );
    assert_eq!(
        state.poll_with_chord(at(900), Some(Duration::ZERO), chord),
        Some(0)
    );

    // Changing trigger_mask live while suppressed clears suppression so buttons never stick.
    assert_eq!(
        state.update_with_chord(0x0010, at(950), delay, 0x0040),
        0x0010
    );

    // Enabling back_button_timeout live while the chord is already held arms immediately on poll:
    // both 0 ms (immediate) and positive hold durations fire without waiting for a new report.
    let mut live_zero = BackButton::default();
    assert_eq!(
        live_zero.update_with_chord(chord, at(0), None, chord),
        chord
    );
    assert_eq!(
        live_zero.poll_with_chord(at(50), Some(Duration::ZERO), chord),
        Some(0x0400)
    );
    assert_eq!(
        live_zero.poll_with_chord(at(150), Some(Duration::ZERO), chord),
        Some(0)
    );

    let mut live_delayed = BackButton::default();
    assert_eq!(
        live_delayed.update_with_chord(chord, at(0), None, chord),
        chord
    );
    assert_eq!(
        live_delayed.poll_with_chord(at(100), Some(Duration::from_millis(500)), chord),
        None
    );
    assert_eq!(
        live_delayed.poll_with_chord(at(599), Some(Duration::from_millis(500)), chord),
        None
    );
    assert_eq!(
        live_delayed.poll_with_chord(at(600), Some(Duration::from_millis(500)), chord),
        Some(0x0400)
    );
    // Disabling live restores held physical buttons once the 100 ms Guide pulse completes.
    assert_eq!(
        live_delayed.poll_with_chord(at(700), None, chord),
        Some(chord)
    );
}
