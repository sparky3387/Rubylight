//! Headless checks of stream startup, interruption, cancellation and recovery on the same PC.

use super::super::launch_scene::CardTest;
use super::*;
use crate::conn_test::Outcome;

fn interrupted() -> (Frames, ConnectingView) {
    let (mut f, mut launch) = launching();
    f.ctx.enable_accesskit();
    f.l.reconnecting = true;
    launch.stage = "Starting the app on the PC".into();
    f.connecting = Some(launch.clone());
    f.settle();
    (f, launch)
}

#[test]
fn the_interruption_survives_the_workers_stage_changes_until_cancelled() {
    let (mut f, mut launch) = interrupted();
    assert!(shows(&f, "Reconnecting…") && !shows(&f, "Starting the app on the PC"));
    for stage in ["Reconnecting · attempt 2 of 5", "Starting video"] {
        launch.stage = stage.into();
        f.connecting = Some(launch.clone());
        f.settle();
        for word in [
            "Connection interrupted",
            "Stop reconnecting",
            "Racing Game",
            "Living Room PC",
            stage,
        ] {
            assert!(shows(&f, word), "{word}: {:?}", f.drawn);
        }
        let speech = format!("Racing Game, Living Room PC, Connection interrupted, {stage}");
        assert!(
            f.access
                .as_ref()
                .unwrap()
                .nodes
                .iter()
                .any(|(_, n)| n.label().or(n.value()) == Some(speech.as_str()))
        );
        assert!(unnamed(&f).is_empty());
        assert_eq!(
            f.ctx.memory(|m| m.focused()),
            Some(Id::unique("launch-cancel"))
        );
    }
    for key in [Key::Enter, Key::Escape] {
        let events = f.l.controller_key(&f.ctx, key);
        assert!(matches!(
            f.frame(events).as_slice(),
            [Command::CancelConnect]
        ));
        f.settle();
    }
}

#[test]
fn reconnect_failure_does_not_offer_to_start_another_game_or_quit() {
    let (mut f, launch) = interrupted();
    f.connecting = None;
    f.l.reconnecting = false;
    f.l.connection_failed(launch, "The PC could not be reached.".into(), None, true);
    f.settle();
    assert!(shows(&f, "Connection interrupted") && shows(&f, "Reconnect"));
    assert!(!shows(&f, "Try again") && !shows(&f, "The stream could not start"));
    assert_eq!(
        f.l.message_shown().as_deref(),
        Some("Connection interrupted: The PC could not be reached.")
    );
    assert_eq!(
        f.ctx.memory(|m| m.focused()),
        Some(Id::unique("launch-retry"))
    );
    assert!(matches!(
        f.frame(tap_key(Key::Enter).to_vec()).as_slice(),
        [Command::RetryLaunch]
    ));
    assert!(f.no_dialog());
}

#[test]
fn backing_out_wins_if_an_activation_arrives_in_the_same_frame() {
    let (mut f, launch) = interrupted();
    let both = || [tap_key(Key::Escape), tap_key(Key::Enter)].concat();
    assert!(matches!(
        f.frame(both()).as_slice(),
        [Command::CancelConnect]
    ));
    f.connecting = None;
    f.l.start_failed(launch, "The PC could not be reached.", None);
    f.settle();
    assert!(f.frame(both()).is_empty());
    assert!(f.no_dialog());
}

#[test]
fn a_new_app_is_chosen_only_on_the_original_pc() {
    for reason in [
        nightjar_policy::continue_here::APP_GONE,
        "The PC’s app list has no entry for this game.",
    ] {
        let (mut f, launch) = launching();
        let host = launch.host_id;
        f.connecting = None;
        f.l.start_failed(launch, reason, None);
        f.settle();
        assert!(
            shows(&f, "Choose an app") && !shows(&f, "Try again") && !shows(&f, "Test the network")
        );
        let commands = f.frame(tap_key(Key::Enter).to_vec());
        assert!(matches!(commands.as_slice(), [Command::OpenApps(id)] if *id == host));
    }
}

#[test]
fn a_removed_or_unpaired_pc_cannot_be_retried_from_a_stale_card() {
    for removed in [true, false] {
        let (mut f, launch) = launching();
        f.connecting = None;
        f.l.connection_failed(launch, "The PC could not be reached.".into(), None, true);
        f.settle();
        if removed {
            // A different PC occupies the first position now.
            f.hosts.list[0].id += 1;
        } else {
            f.hosts.list[0].record.server_certificate = None;
        }
        f.settle();
        assert!(shows(
            &f,
            if removed {
                "This PC is no longer in your list."
            } else {
                "Pair with this PC first"
            }
        ));
        assert!(!shows(&f, "Reconnect") && !shows(&f, "Test the network"));
        assert_eq!(
            f.ctx.memory(|m| m.focused()),
            Some(Id::unique("launch-back"))
        );
        assert!(f.frame(tap_key(Key::Enter).to_vec()).is_empty());
        assert!(f.no_dialog());
    }
}

#[test]
fn a_decoder_blocker_points_to_stream_settings() {
    let (mut f, launch) = launching();
    f.connecting = None;
    f.l.start_failed(launch, "No video decoder on this device can play this stream. Choose another Video codec in Settings, then start the stream again.", None);
    f.settle();
    assert!(
        shows(&f, "Stream settings") && !shows(&f, "Test the network") && !shows(&f, "Try again")
    );
    assert!(f.frame(tap_key(Key::Enter).to_vec()).is_empty());
    assert_eq!(f.l.screen, Screen::Settings);
}

#[test]
fn a_pending_port_check_is_neither_a_success_nor_a_second_request() {
    let (mut f, launch) = launching();
    f.connecting = None;
    f.l.start_failed(
        launch,
        "The PC did not answer.",
        Some(settings_line((1920, 1080, 60, 20_000))),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let Dialog::ConnectFailed { test, .. } = &mut f.l.dialog else {
        unreachable!()
    };
    *test = CardTest::Running(rx);
    f.settle();
    let row = f.ctx.read_response(Id::unique("launch-test")).unwrap();
    let clear = "No blocked ports were found. Check that the PC is online.";
    assert!(shows(&f, "Testing…") && !shows(&f, clear));
    assert!(
        f.click_at(row.rect.center(), egui::PointerButton::Primary)
            .is_empty()
    );
    tx.send(Outcome::Clear).unwrap();
    f.settle();
    assert!(shows(&f, clear) && !shows(&f, "Testing…"));
    let (_, rect, clip) = f.placed.iter().find(|(t, ..)| t == "Back").unwrap();
    assert!(
        clip.contains_rect(*rect),
        "a new detail must not push Back outside the card"
    );
}

#[test]
fn a_short_window_keeps_stop_visible_with_an_advisory_and_long_names() {
    let (mut f, mut launch) = interrupted();
    f.size = vec2(480.0, 320.0);
    f.l.settings.language = Language::German;
    launch.app = "A game with a very long edition and expansion title".repeat(2);
    launch.host = "A gaming computer with a very long name".repeat(2);
    launch.stage = "Verbindung wird wiederhergestellt · Versuch 2 von 5".into();
    launch.notice = Some("Steam Performance Overlay is off. ".repeat(10));
    f.connecting = Some(launch);
    f.settle();
    let cancel = f.ctx.read_response(Id::unique("launch-cancel")).unwrap();
    assert!(cancel.has_focus());
    assert!(
        f.ctx.content_rect().contains_rect(cancel.rect.expand(5.0)),
        "{:?}",
        cancel.rect
    );
}

#[test]
fn wheel_scrolling_can_reveal_the_whole_diagnostic_without_moving_focus() {
    let (mut f, launch) = launching();
    f.size = vec2(720.0, 480.0);
    f.l.settings.reduce_motion = ReduceMotion::Reduce;
    f.connecting = None;
    f.l.start_failed(launch, "The PC did not answer. ".repeat(120), None);
    f.settle();
    assert!(
        f.ctx
            .read_response(Id::unique("launch-retry"))
            .unwrap()
            .has_focus()
    );
    f.frame(vec![egui::Event::PointerMoved(pos2(360.0, 120.0))]);
    f.frame(vec![egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: vec2(0.0, 1000.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    }]);
    for _ in 0..10 {
        f.settle();
    }
    let (_, rect, clip) = f
        .placed
        .iter()
        .find(|(t, ..)| t == "The stream could not start")
        .unwrap();
    assert!(
        clip.contains_rect(*rect),
        "the start of the message should stay on screen"
    );
    f.press(Key::Tab);
    let test = f.ctx.read_response(Id::unique("launch-test")).unwrap();
    assert!(test.has_focus() && f.ctx.content_rect().contains_rect(test.rect));
}

#[test]
fn the_actions_fit_small_windows_and_scroll_to_keyboard_focus() {
    let (mut f, launch) = launching();
    f.size = vec2(720.0, 480.0);
    f.l.settings.language = Language::German;
    f.l.settings.reduce_motion = ReduceMotion::Reduce;
    f.connecting = None;
    f.l.connection_failed(
        launch,
        "The PC did not answer. ".repeat(30),
        Some(settings_line((3840, 2160, 120, 45_000))),
        true,
    );
    for id in [
        "launch-retry",
        "launch-settings",
        "launch-test",
        "launch-back",
    ] {
        f.settle();
        let response = f.ctx.read_response(Id::unique(id)).expect(id);
        assert!(
            response.has_focus(),
            "{id} in {:?}",
            f.ctx.memory(|m| m.focused())
        );
        assert!(response.rect.height() >= 48.0);
        assert!(
            f.ctx.content_rect().contains_rect(response.rect),
            "{id}: {:?}",
            response.rect
        );
        f.press(Key::Tab);
    }
}

#[test]
#[ignore = "writes PNGs with NIGHTJAR_SHOTS"]
fn launch_scene_screenshots() {
    use crate::config::Theme;
    let dir = std::path::PathBuf::from(std::env::var_os("NIGHTJAR_SHOTS").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    for (name, width, height, scale, theme, language, failure) in [
        (
            "start",
            1280.,
            800.,
            1.,
            Theme::Dark,
            Language::English,
            false,
        ),
        (
            "retry",
            1280.,
            720.,
            1.,
            Theme::Dark,
            Language::English,
            false,
        ),
        (
            "retry-de",
            720.,
            480.,
            1.,
            Theme::Light,
            Language::German,
            false,
        ),
        (
            "failed-de",
            1280.,
            720.,
            1.,
            Theme::Light,
            Language::German,
            true,
        ),
        (
            "failed-ja",
            720.,
            480.,
            1.,
            Theme::Oled,
            Language::Japanese,
            true,
        ),
        (
            "failed-4k",
            1920.,
            1080.,
            2.,
            Theme::Dark,
            Language::English,
            true,
        ),
        (
            "failed-hc",
            840.,
            480.,
            1.,
            Theme::Dark,
            Language::German,
            true,
        ),
        (
            "failed-small",
            390.,
            695.,
            1.,
            Theme::Dark,
            Language::English,
            true,
        ),
    ] {
        let (mut f, mut launch) = launching();
        f.size = vec2(width, height);
        f.native_ppp = scale;
        f.l.settings.ui_zoom = 100;
        f.l.settings.language = language;
        f.l.settings.theme = theme;
        f.l.settings.reduce_motion = ReduceMotion::Reduce;
        f.l.settings.high_contrast = name == "failed-hc";
        f.settle();
        if language == Language::Japanese {
            let Some(path) = std::env::var_os("NIGHTJAR_SHOTS_JA_FONT") else {
                continue;
            };
            let font = egui::FontData::from_owned(std::fs::read(path).unwrap());
            f.ctx
                .data_mut(|d| d.insert_temp(crate::theme::fonts_key(), crate::strings::Lang::Ja));
            f.ctx
                .set_fonts(crate::theme::definitions(crate::theme::SystemFonts {
                    regular: Some(font.clone()),
                    semibold: Some(font),
                    ..Default::default()
                }));
        }
        if failure {
            f.connecting = None;
            let body = format!(
                "{}\n\n{}",
                tr("The PC did not answer in time."),
                tr(
                    "Automatic reconnecting stopped. Your game was not quit; check the connection and try again."
                )
            );
            f.l.connection_failed(
                launch,
                body,
                Some(settings_line((1920, 1080, 60, 20_000))),
                true,
            );
            if let Dialog::ConnectFailed { test, .. } = &mut f.l.dialog {
                *test = CardTest::Done(Outcome::Clear);
            }
        } else {
            f.l.reconnecting = name != "start";
            launch.stage = if f.l.reconnecting {
                trf(
                    "Reconnecting · attempt {} of {}",
                    &[&2, &nightjar_policy::recovery::MAX_ATTEMPTS],
                )
            } else {
                "Starting video".into()
            };
            f.connecting = Some(launch);
        }
        f.settle();
        f.settle();
        f.shoot(&dir, &format!("launch-{name}"));
    }
}
