//! Unit tests for LG webOS app scheduling, input mode/text handling, decoder health, and host
//! record conversion.

use std::time::{Duration, Instant};

use egui::Pos2;
use nightjar_desktop_config::config::{MouseMode, Settings};

use crate::keyboard::Keyboard;

use super::events::tv_decoder_behind_tick;
use super::input::{StreamInputMode, apply_text_input};
use super::render::{WaitSchedule, duration_to_wait_ms, should_draw_frame};
use super::session::{server_command_payload, stream_controls_hint};
use super::{Event, host_record_from_entry};

#[test]
fn wake_command_applies_the_active_profile_and_the_selected_pcs_override() {
    use super::command::wake_allowed;
    use super::{Display, Launcher, UiHosts};
    use nightjar_desktop_config::config::{HostRecord, Profile};

    let display = Display {
        width: 1920,
        height: 1080,
        refresh_hz: 60.0,
        refresh_reported: true,
    };
    let mut launcher = Launcher::new(
        Settings::default(),
        Default::default(),
        Default::default(),
        display,
    );
    launcher.tv = true;
    let setting =
        |on: bool| serde_json::from_value(serde_json::json!({"wake_on_lan": on})).unwrap();
    let mut model = UiHosts::without_discovery(
        vec![HostRecord::default(), HostRecord::default()],
        std::sync::Arc::new(|| {}),
    );
    let (a, b) = (model.list[0].id, model.list[1].id);
    launcher.settings.wake_on_lan = true;
    model.list[0].record.settings = Some(setting(false));
    assert!(!wake_allowed(&launcher, &model, a));
    assert!(wake_allowed(&launcher, &model, b));
    launcher.profiles.entries = vec![Profile::new(1, "Quiet", setting(false))];
    launcher.profiles.active = Some(1);
    model.list[0].record.settings = Some(setting(true));
    assert!(wake_allowed(&launcher, &model, a));
    assert!(!wake_allowed(&launcher, &model, b));
    launcher.settings.wake_on_lan = false;
    assert!(wake_allowed(&launcher, &model, a));
}

#[test]
fn stream_controls_hint_names_start_plus_back_not_quit_combo() {
    for capture in [false, true] {
        let with_pad = stream_controls_hint(1, capture);
        assert!(
            with_pad.contains("Start + Back"),
            "hint must name Start + Back: {with_pad}"
        );
        assert!(
            !with_pad.contains("LB") && !with_pad.contains("RB"),
            "hint must never tell users to press the Quit combo: {with_pad}"
        );
        let remote_only = stream_controls_hint(0, capture);
        assert!(remote_only.contains("BACK"));
        assert!(!remote_only.contains("LB"));
    }
    assert!(stream_controls_hint(0, true).contains("Hold BACK"));
    assert!(stream_controls_hint(0, true).contains("Ctrl+Alt+Shift+Tab"));
    assert!(!stream_controls_hint(0, false).contains("Hold BACK"));
}

#[test]
fn stream_input_mode_hides_cursor_and_tracks_mouse_and_meta_capture() {
    // Inactive (menu, Control Center, curtain, on-screen keyboard, or exit) restores all.
    assert_eq!(
        StreamInputMode::for_state(false, MouseMode::Capture, true),
        StreamInputMode::default()
    );
    // Active stream in Captured mode hides cursor, enables relative mode, and captures Meta.
    assert_eq!(
        StreamInputMode::for_state(true, MouseMode::Capture, true),
        StreamInputMode {
            cursor_hidden: true,
            relative_mouse: true,
            capture_meta: true,
        }
    );
    // Active stream in Desktop pointer (Absolute) mode still hides TV cursor without relative warp.
    assert_eq!(
        StreamInputMode::for_state(true, MouseMode::Absolute, false),
        StreamInputMode {
            cursor_hidden: true,
            relative_mouse: false,
            capture_meta: false,
        }
    );
    // Automatic mode (no host cursor-shape surface on webOS) falls back to Captured (relative).
    assert_eq!(
        StreamInputMode::for_state(true, MouseMode::Automatic, true),
        StreamInputMode {
            cursor_hidden: true,
            relative_mouse: true,
            capture_meta: true,
        }
    );
}

#[test]
fn duration_to_wait_ms_avoids_sub_ms_busy_spin() {
    assert_eq!(duration_to_wait_ms(Duration::ZERO), 0);
    assert_eq!(duration_to_wait_ms(Duration::from_micros(250)), 1);
    assert_eq!(duration_to_wait_ms(Duration::from_millis(200)), 200);
}

#[test]
fn key_text_pending_survives_unrelated_events_and_avoids_doubled_chars() {
    let mut kb = Keyboard::default();
    let mut input = Vec::new();

    // Simulate KEYDOWN('a') pushing fallback text and recording its slot.
    kb.take_pending();
    kb.key_text(input.len());
    input.push(egui::Event::Text("a".into()));

    // Simulate unrelated MOUSEMOTION arriving between KEYDOWN and TEXTINPUT.
    // Crucially, MOUSEMOTION must NOT call kb.take_pending().
    input.push(egui::Event::PointerMoved(Pos2::new(100.0, 200.0)));

    // Simulate TEXTINPUT("A") arriving with layout/Shift applied: replaces slot 0 in place.
    let slot = kb.take_pending();
    assert_eq!(slot, Some(0));
    assert!(apply_text_input(&mut input, "A".into(), slot));

    let texts: Vec<&str> = input
        .iter()
        .filter_map(|e| match e {
            egui::Event::Text(s) => Some(s.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        texts,
        vec!["A"],
        "character must be replaced once, not doubled"
    );
}

#[test]
fn early_stream_events_carry_session_id_for_buffering() {
    assert_eq!(
        Event::ConnectionPoor {
            session_id: 7,
            poor: true,
        }
        .stream_session_id(),
        Some(7)
    );
    assert_eq!(
        Event::StreamEnded {
            session_id: 7,
            message: "ended".into(),
        }
        .stream_session_id(),
        Some(7)
    );
    assert_eq!(
        Event::Motion {
            session_id: 7,
            controller: 0,
            kind: 1,
            rate_hz: 250,
        }
        .stream_session_id(),
        Some(7)
    );
    // Connect-lifecycle events must NOT be buffered as stream events.
    assert_eq!(
        Event::Stage {
            session_id: 7,
            stage: "Connecting".into(),
        }
        .stream_session_id(),
        None
    );
    assert_eq!(
        Event::ConfirmReplace { session_id: 7 }.stream_session_id(),
        None
    );
    assert_eq!(
        Event::StreamFailed {
            session_id: 7,
            message: "nope".into(),
        }
        .stream_session_id(),
        None
    );
}

#[test]
fn tv_decoder_behind_tick_detects_throughput_buffer_and_submit_stalls() {
    let frame_60 = 1000.0 / 60.0;
    let frame_120 = 1000.0 / 120.0;
    // Healthy 60 fps and 120 fps streams do not trigger.
    assert!(!tv_decoder_behind_tick(
        60.0,
        60.0,
        frame_60,
        16.0,
        0.0,
        Some(1.0)
    ));
    assert!(!tv_decoder_behind_tick(
        120.0,
        118.0,
        frame_120,
        16.0,
        0.0,
        Some(1.5)
    ));
    // Low static desktop FPS (< 15 fps) does not trigger.
    assert!(!tv_decoder_behind_tick(
        10.0,
        6.0,
        frame_60,
        100.0,
        0.0,
        Some(20.0)
    ));
    // Decoded FPS falling behind received FPS triggers.
    assert!(tv_decoder_behind_tick(
        120.0,
        90.0,
        frame_120,
        16.0,
        0.0,
        Some(1.0)
    ));
    // Saturated TV buffer without network loss triggers; with network loss it does not.
    assert!(tv_decoder_behind_tick(
        60.0,
        60.0,
        frame_60,
        80.0,
        0.0,
        Some(1.0)
    ));
    assert!(!tv_decoder_behind_tick(
        60.0,
        60.0,
        frame_60,
        80.0,
        5.0,
        Some(1.0)
    ));
    // High NDL submit latency (>= 80% of frame interval) triggers.
    assert!(tv_decoder_behind_tick(
        120.0,
        120.0,
        frame_120,
        8.0,
        0.0,
        Some(7.0)
    ));
}

#[test]
fn wait_schedule_and_needs_frame_wake_while_in_controller_test() {
    let now = Instant::now();
    let idle = WaitSchedule {
        has_waker: true,
        ..WaitSchedule::default()
    };
    assert_eq!(idle.wait_ms(now), 200);
    let mut dirty = false;
    let mut repaint_at = None;
    assert!(!should_draw_frame(
        &mut dirty,
        false,
        &mut repaint_at,
        false,
        now
    ));

    // Controller Test caps SDL wait to <= 16 ms and always ticks frames even when no new
    // SDL events arrive (so holding East animates and exits reliably at 1.2 s).
    let testing = WaitSchedule {
        in_controller_test: true,
        ..idle
    };
    assert_eq!(testing.wait_ms(now), 16);
    assert!(should_draw_frame(
        &mut dirty,
        false,
        &mut repaint_at,
        true,
        now
    ));

    // Explicit egui `repaint_at` also wakes `wait_ms` and triggers `should_draw_frame` on time.
    let scheduled = WaitSchedule {
        repaint_at: Some(now + Duration::from_millis(12)),
        ..idle
    };
    assert_eq!(scheduled.wait_ms(now), 12);
    repaint_at = Some(now + Duration::from_millis(12));
    assert!(!should_draw_frame(
        &mut dirty,
        false,
        &mut repaint_at,
        false,
        now
    ));
    assert!(should_draw_frame(
        &mut dirty,
        false,
        &mut repaint_at,
        false,
        now + Duration::from_millis(12)
    ));
    assert!(repaint_at.is_none());
}

#[test]
fn server_command_payload_guards_u8_range() {
    assert_eq!(server_command_payload(0, true), Some(vec![0]));
    assert_eq!(server_command_payload(255, false), Some(vec![255, 0, 0, 0]));
    assert_eq!(server_command_payload(256, true), None);
    assert_eq!(server_command_payload(256, false), None);
}

#[test]
fn host_record_from_entry_preserves_shared_and_extra_fields() {
    let mut entry = nightjar_core::hosts::HostEntry::default();
    entry.shared.unique_id = "pc-1".to_owned();
    entry.shared.name = "LivingRoom".to_owned();
    entry.shared.quit_on_leave.insert("id:42".to_owned());
    entry.extra.insert(
        "app_settings".to_owned(),
        serde_json::json!({ "id:42": { "hdr": true } }),
    );
    entry
        .extra
        .insert("custom_flag".to_owned(), serde_json::json!(true));
    let record = host_record_from_entry(&entry);
    assert_eq!(record.unique_id, "pc-1");
    assert_eq!(record.name, "LivingRoom");
    assert!(record.quits_on_leave("", 42));
    assert!(
        record
            .app_settings("", 42)
            .is_some_and(|o| o.apply(&Settings::default()).hdr)
    );
    assert_eq!(
        record.extra.get("custom_flag"),
        Some(&serde_json::json!(true))
    );
}

#[test]
fn clamp_abs_mouse_prevents_i16_wraparound() {
    assert_eq!(
        super::input::clamp_abs_mouse(40_000, -40_000, 50_000, 0),
        (i16::MAX, i16::MIN, i16::MAX, 1)
    );
    assert_eq!(
        super::input::clamp_abs_mouse(120, 340, 1920, 1080),
        (120, 340, 1920, 1080)
    );
}

#[test]
fn webos_stream_warnings_and_hints_are_suppressed_by_default_and_available_on_opt_in() {
    use super::command::pre_stream_warning_toast;
    use super::events::{stream_start_controls_toast, tv_decoder_behind_toast};
    use super::overlay::should_show_poor_connection_toast;

    let defaults = Settings::default();
    assert!(defaults.hide_connection_warnings);
    assert!(!should_show_poor_connection_toast(
        true,
        defaults.hide_connection_warnings
    ));
    assert!(should_show_poor_connection_toast(true, false));
    assert!(!should_show_poor_connection_toast(false, false));

    assert_eq!(
        stream_start_controls_toast(defaults.hide_connection_warnings, 1, false),
        None
    );
    assert!(
        stream_start_controls_toast(false, 1, false).is_some_and(|s| s.contains("Start + Back"))
    );

    assert_eq!(
        tv_decoder_behind_toast(defaults.hide_connection_warnings),
        None
    );
    assert!(tv_decoder_behind_toast(false).is_some());

    let notices = [
        "On older webOS TVs, Native uses up to 1080p and Automatic up to 60 fps.",
        nightjar_desktop_ui::ui::tv_stream::fall_behind_warning(),
    ];
    assert_eq!(
        pre_stream_warning_toast(defaults.hide_connection_warnings, &notices),
        None
    );
    assert!(pre_stream_warning_toast(false, &notices).is_some_and(|s| s.contains("1080p")));
    assert_eq!(pre_stream_warning_toast(false, &[]), None);
}
