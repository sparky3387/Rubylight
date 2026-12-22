use super::*;
use crate::state::test_support::Fixture;
use butterpollo_input_policy::couch_menu::chord;
use butterpollo_session::native::{LAUNCH, VIEW};

#[test]
fn couch_menu_refuses_input_only_and_tiny_streams() {
    assert_eq!(refusal(Role::Stream, [1920, 1080]), None);
    assert_eq!(refusal(Role::RemoteMonitor, [1280, 720]), None);
    assert!(
        refusal(Role::InputOnly, [1920, 1080])
            .unwrap()
            .contains("input-only")
    );
    assert_eq!(
        refusal(Role::Stream, [64, 64]).unwrap(),
        "couch menu: stream too small (64x64)"
    );
}

#[derive(Default)]
struct FakeGame {
    log: Vec<String>,
}
impl Game for FakeGame {
    fn release_all(&mut self) {
        self.log.push("release".into());
    }
    fn apply_all(&mut self, events: &[Input]) -> Vec<anyhow::Error> {
        self.log.push(format!("apply {}", events.len()));
        vec![]
    }
    fn pointer(&mut self) -> Option<(f32, f32)> {
        None
    }
}

fn pad(buttons: u32) -> Input {
    Input::Controller {
        id: 0,
        active: 1,
        buttons,
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    }
}

fn followed(f: &Fixture, role: Role) -> (Arc<Session>, PeerMenu) {
    let s = f.session(f.client(VIEW | LAUNCH), role);
    let mut peer = PeerMenu::default();
    let made = peer.follow(&s, || crate::stream::effective_config(&f.host, &s.launch));
    assert_eq!(made, role != Role::InputOnly);
    (s, peer)
}

#[test]
fn couch_menu_chord_releases_the_game_once_before_the_kept_events() {
    let f = Fixture::new();
    let (s, mut peer) = followed(&f, Role::Stream);
    let mut game = FakeGame::default();
    let start = Instant::now();
    let mut events = vec![pad(chord::LS_CLK), pad(chord::PAD_CHORD)];
    let batch = apply_batch(&mut peer, Some(&mut game), &mut events, start);
    assert!(batch.nav.is_empty());
    assert_eq!(game.log, ["apply 2"]);
    // The hold completes on an empty batch at the due time.
    let due = start + chord::PAD_HOLD;
    assert_eq!(peer.next_due(), Some(due));
    let mut events = vec![];
    let batch = apply_batch(&mut peer, Some(&mut game), &mut events, due);
    assert_eq!(batch.nav, [Nav::Opened]);
    assert_eq!(game.log, ["apply 2", "apply 0", "release"]);
    assert!(menu::Shared::is_open(s.couch_menu.load()));
    // Nothing reaches the game while the menu is open.
    let mut events = vec![pad(0x1000)];
    apply_batch(
        &mut peer,
        Some(&mut game),
        &mut events,
        due + Duration::from_millis(10),
    );
    assert_eq!(game.log.last().unwrap(), "apply 0");
    // Closed from elsewhere, the peer tells the worker.
    s.couch_menu.close();
    let mut events = vec![];
    let batch = apply_batch(
        &mut peer,
        Some(&mut game),
        &mut events,
        due + Duration::from_millis(20),
    );
    assert_eq!(batch.nav, [Nav::Closed]);
}

#[test]
fn keyboard_chord_in_single_batch_releases_preceding_modifiers() {
    let f = Fixture::new();
    let (s, mut peer) = followed(&f, Role::Stream);
    let mut game = FakeGame::default();
    let now = Instant::now();
    let key = |code: u16, modifiers: u8| Input::Keyboard {
        key: code,
        modifiers,
        flags: 0,
        down: true,
    };
    let mut events = vec![
        key(0xA2, chord::MODIFIER_CTRL),
        key(0xA4, chord::MODIFIER_CTRL | chord::MODIFIER_ALT),
        key(chord::VK_BACK, chord::MODIFIER_CTRL | chord::MODIFIER_ALT),
    ];
    let batch = apply_batch(&mut peer, Some(&mut game), &mut events, now);
    assert_eq!(batch.nav, [Nav::Opened]);
    assert!(menu::Shared::is_open(s.couch_menu.load()));
    // The two modifier presses before Backspace are applied first and then
    // released immediately so Ctrl and Alt never stay stuck while the menu is up.
    assert_eq!(game.log, ["apply 2", "release"]);
}

#[test]
fn couch_menu_focus_moves_tick_and_game_input_does_not() {
    let f = Fixture::new();
    let (_s, mut peer) = followed(&f, Role::Stream);
    let mut game = FakeGame::default();
    let now = Instant::now();
    // Game input while closed: no navigation, no tick.
    let mut events = vec![pad(0x1000)];
    let batch = apply_batch(&mut peer, Some(&mut game), &mut events, now);
    assert!(batch.nav.is_empty() && !batch.tick);
    // Open with the keyboard chord in one batch.
    let key = |code: u16, modifiers: u8| Input::Keyboard {
        key: code,
        modifiers,
        flags: 0,
        down: true,
    };
    let mut events = vec![
        key(0xA2, chord::MODIFIER_CTRL),
        key(0xA4, chord::MODIFIER_CTRL | chord::MODIFIER_ALT),
        key(chord::VK_BACK, chord::MODIFIER_CTRL | chord::MODIFIER_ALT),
    ];
    let batch = apply_batch(&mut peer, Some(&mut game), &mut events, now);
    assert_eq!(batch.nav, [Nav::Opened]);
    // An arrow key while open is a focus move: navigation and a tick ask.
    let mut events = vec![key(0x26, 0)]; // VK_UP
    let batch = apply_batch(
        &mut peer,
        Some(&mut game),
        &mut events,
        now + Duration::from_millis(10),
    );
    assert_eq!(batch.nav, [Nav::Up]);
    assert!(batch.tick);
    // Enter is an accept (it may arm a confirm): also a tick.
    let mut events = vec![key(0x0D, 0)]; // VK_RETURN
    let batch = apply_batch(
        &mut peer,
        Some(&mut game),
        &mut events,
        now + Duration::from_millis(20),
    );
    assert_eq!(batch.nav, [Nav::Accept]);
    assert!(batch.tick);
}

#[test]
fn couch_menu_preset_write_saves_the_devices_preset_and_refuses_bad_values() {
    let f = Fixture::new();
    let client = f.client(VIEW | LAUNCH);
    f.host.paired.write().unwrap().clients[0]
        .extra
        .insert("host_control".into(), serde_json::json!(true));
    let s = f.session(client.clone(), Role::Stream);
    let strings = strings("en", &[]).unwrap();
    let preset = |value: &str| Action::Change {
        target: Target::Preset,
        change: rubylight_native_api::radeon::Change {
            id: "stream_preset".into(),
            value: rubylight_native_api::radeon::Value::Choice(value.into()),
        },
    };
    // An unknown preset is refused before anything is saved.
    let failure = act(&f.host, &s, &preset("fastest"), &strings).unwrap_err();
    assert_eq!(failure.code(), ErrorCode::InvalidValue);
    let saved = f.host.paired.read().unwrap().clients[0]
        .extra
        .get("config_overrides")
        .cloned();
    assert_eq!(saved, None, "nothing was saved");
    // A known one lands in the device's own overrides, as the editor saves it.
    act(&f.host, &s, &preset("reference"), &strings).unwrap();
    assert_eq!(
        f.host.paired.read().unwrap().clients[0].extra["config_overrides"],
        serde_json::json!({"stream_preset": "reference"})
    );
}

#[test]
fn couch_menu_preset_and_radeon_writes_need_host_control() {
    let f = Fixture::new();
    let client = f.client(VIEW | LAUNCH);
    let s = f.session(client, Role::Stream);
    let strings = strings("en", &[]).unwrap();
    let failure = act(
        &f.host,
        &s,
        &Action::Change {
            target: Target::Preset,
            change: rubylight_native_api::radeon::Change {
                id: "stream_preset".into(),
                value: rubylight_native_api::radeon::Value::Choice("balanced".into()),
            },
        },
        &strings,
    )
    .unwrap_err();
    assert_eq!(failure.code(), ErrorCode::HostControlRequired);
    let failure = act(&f.host, &s, &Action::RestoreRadeon { gpu: 0 }, &strings).unwrap_err();
    assert_eq!(failure.code(), ErrorCode::HostControlRequired);
}

#[test]
fn couch_menu_radeon_page_keeps_the_driver_labels() {
    let f = Fixture::new();
    let client = f.client(VIEW | LAUNCH);
    let s = f.session(client, Role::Stream);
    let setting = |id: &str| rubylight_native_api::radeon::Setting {
        id: id.into(),
        group: "graphics".into(),
        kind: rubylight_native_api::radeon::Kind::Toggle,
        state: rubylight_native_api::radeon::ControlState::Configurable,
        value: Some(rubylight_native_api::radeon::Value::Bool(true)),
        range: None,
        options: vec![],
        unit: None,
        restore: None,
        reason: None,
        message: None,
    };
    let view = crate::radeon_session::View {
        state: rubylight_native_api::radeon::ControlState::Configurable,
        reason: None,
        message: None,
        gpus: vec![rubylight_native_api::radeon::Gpu {
            id: 3,
            name: "AMD Radeon RX 7900 XT".into(),
            driver: "radeon".into(),
            settings: vec![setting("graphics.anti_lag"), setting("graphics.chill")],
        }],
        labels: [("graphics.anti_lag".into(), "Anti-Lag".into())]
            .into_iter()
            .collect(),
    };
    let page = radeon_page(&f.host, &s, &view).unwrap();
    assert_eq!(page.gpu, 3);
    assert_eq!(page.settings[0].label, "Anti-Lag");
    assert_eq!(
        page.settings[1].label, "graphics.chill",
        "the id when unlabelled"
    );
    // No GPU listed (recovering or unsupported): no page.
    let empty = crate::radeon_session::View {
        gpus: vec![],
        ..view.clone()
    };
    assert!(radeon_page(&f.host, &s, &empty).is_none());
}

#[test]
fn couch_menu_text_scale_maps_the_setting_to_layout_steps() {
    let mut config = Config::default();
    assert_eq!(text_scale(&config), None, "unset is automatic");
    for (value, step) in [("small", 1), ("normal", 2), ("large", 3)] {
        config
            .values
            .insert("couch_menu_text_scale".into(), value.into());
        assert_eq!(text_scale(&config), Some(step), "{value}");
    }
    config
        .values
        .insert("couch_menu_text_scale".into(), "huge".into());
    assert_eq!(text_scale(&config), None, "an unreadable name is automatic");
}

#[test]
fn couch_menu_off_or_input_only_makes_no_filter_and_forwards_everything() {
    let f = Fixture::new();
    f.host
        .config
        .write()
        .unwrap()
        .values
        .insert("couch_menu".into(), "false".into());
    let s = f.session(f.client(VIEW | LAUNCH), Role::Stream);
    let mut peer = PeerMenu::default();
    assert!(!peer.follow(&s, || crate::stream::effective_config(&f.host, &s.launch)));
    // The same session is followed once.
    assert!(!peer.follow(&s, || panic!("read again")));
    let mut game = FakeGame::default();
    let start = Instant::now();
    let mut events = vec![pad(chord::PAD_CHORD)];
    apply_batch(&mut peer, Some(&mut game), &mut events, start);
    assert_eq!(peer.next_due(), None);
    assert_eq!(game.log, ["apply 1"]);
    let (_, input_only) = followed(&f, Role::InputOnly);
    assert!(input_only.filter.is_none());
}

/// A panel laid out for a 1920x1080 stream.
fn frame(origin: [u32; 2], size: [u32; 2]) -> Frame {
    Frame {
        origin,
        size,
        target: [1920, 1080],
        scale: 1,
        rgba: vec![255; (size[0] * size[1] * 4) as usize].into(),
    }
}

#[test]
fn couch_menu_video_overlay_follows_the_shared_state() {
    let shared = menu::Shared::new();
    let mut video = VideoOverlay::default();
    video.poll(&shared, [1920, 1080]);
    assert!(!video.dirty && !video.has_overlay());
    shared.open().unwrap();
    video.poll(&shared, [1920, 1080]);
    // Open with nothing drawn yet: no panel.
    assert!(!video.dirty && !video.has_overlay());
    assert!(shared.publish(frame([64, 64], [256, 128])));
    video.poll(&shared, [1920, 1080]);
    assert!(video.dirty && video.has_overlay());
    video.dirty = false;
    video.poll(&shared, [1920, 1080]);
    assert!(!video.dirty);
    // After a rebuild to a size the panel misses, it waits for a redraw.
    assert!(video.for_encoder([1920, 1080]).is_some());
    assert!(video.for_encoder([128, 128]).is_none());
    assert!(shared.publish(frame([64, 64], [256, 128])));
    video.poll(&shared, [1920, 1080]);
    assert!(video.dirty && video.has_overlay());
    video.dirty = false;
    shared.close();
    video.poll(&shared, [1920, 1080]);
    assert!(video.dirty && !video.has_overlay());
}

#[test]
fn couch_menu_panel_outside_the_stream_closes_the_menu() {
    let shared = menu::Shared::new();
    let mut video = VideoOverlay::default();
    shared.open().unwrap();
    assert!(shared.publish(frame([1792, 1024], [256, 128])));
    video.poll(&shared, [1920, 1080]);
    assert!(!video.has_overlay());
    assert!(!menu::Shared::is_open(shared.load()));
}

#[test]
fn couch_menu_panel_for_another_mode_waits_instead_of_closing() {
    let shared = menu::Shared::new();
    let mut video = VideoOverlay::default();
    shared.open().unwrap();
    // The client asked for 4K and the worker drew for it, but the
    // encoder refused the mode and the stream stayed at 1080p.
    let uhd = Frame {
        target: [3840, 2160],
        ..frame([1792, 1024], [256, 128])
    };
    assert!(shared.publish(uhd));
    video.poll(&shared, [1920, 1080]);
    assert!(!video.dirty && !video.has_overlay());
    assert!(menu::Shared::is_open(shared.load()), "the menu stays open");
    // A mode the stream does take shows the same panel.
    video.poll(&shared, [3840, 2160]);
    assert!(video.dirty && video.has_overlay());
    video.dirty = false;
    // The worker redraws at the mode the stream kept.
    video.poll(&shared, [1920, 1080]);
    assert!(video.dirty && !video.has_overlay());
    video.dirty = false;
    assert!(shared.publish(frame([832, 464], [256, 128])));
    video.poll(&shared, [1920, 1080]);
    assert!(video.dirty && video.has_overlay());
    video.dirty = false;
    // A rebuild to a mode the encoder then refuses drops the panel; the
    // stream back at the old mode shows it again.
    assert!(video.for_encoder([960, 540]).is_none());
    video.poll(&shared, [1920, 1080]);
    assert!(video.dirty && video.has_overlay());
    assert!(menu::Shared::is_open(shared.load()));
}

#[test]
fn couch_menu_strings_are_complete_in_english_and_german() {
    for locale in ["en", "de-DE", "fr"] {
        strings(locale, items::ITEMS).unwrap();
        for key in butterpollo_session::couch_menu_model::items::ALL {
            let path = butterpollo_session::couch_menu_model::items::label_path(key);
            let label = i18n::catalogue(locale, &path).unwrap();
            assert_eq!(menu::font::uncovered(&label), None, "{path}");
        }
        for key in ["curtain_blank", "curtain_poster"] {
            let path = format!("couch_menu/{key}");
            let label = i18n::catalogue(locale, &path).unwrap();
            assert_eq!(menu::font::uncovered(&label), None, "{path}");
        }
    }
    assert_eq!(strings("de", &[]).unwrap().title, "Host-Menü");
    assert_eq!(strings("fr", &[]).unwrap().title, "Menu de l'hôte");
    assert_eq!(strings("ja", &[]).unwrap().title, "Host menu");
}

#[test]
fn a_second_screens_menu_disconnects_its_own_stream_not_the_first_screens() {
    let f = Fixture::new();
    let device = f.client(VIEW | LAUNCH);
    let first = f.session(device.clone(), Role::Stream);
    let second = f.session(device.clone().second_screen(), Role::Stream);
    assert_eq!(client(&f.host, &first, "").unwrap().uuid, device.uuid);
    assert_eq!(
        client(&f.host, &second, "").unwrap().uuid,
        butterpollo_session::state::second_screen_uuid(&device.uuid)
    );
    act(
        &f.host,
        &second,
        &Action::Disconnect,
        &strings("en", &[]).unwrap(),
    )
    .unwrap();
    assert!(second.stopping());
    assert!(!first.stopping());
}

#[test]
fn couch_menu_request_needs_an_own_session_that_can_show_it() {
    let f = Fixture::new();
    let client = f.client(VIEW | LAUNCH);
    let code = |result: Result<bool, Failure>| result.unwrap_err().code();
    assert_eq!(code(request(&f.host, &client, true)), ErrorCode::NoSession);
    let other = Client {
        uuid: "other-device".into(),
        ..client.clone()
    };
    let s = f.session(client.clone(), Role::Stream);
    PeerMenu::default().follow(&s, || crate::stream::effective_config(&f.host, &s.launch));
    assert_eq!(
        code(request(&f.host, &other, true)),
        ErrorCode::NotSessionOwner
    );
    assert!(request(&f.host, &client, true).unwrap());
    assert!(request(&f.host, &client, true).unwrap(), "idempotent");
    assert!(!request(&f.host, &client, false).unwrap());
    assert!(!request(&f.host, &client, false).unwrap(), "idempotent");
}

#[test]
fn couch_menu_config_change_applies_mid_stream_on_a_version_change() {
    let key = "couch_menu";
    let f = Fixture::new();
    let client = f.client(VIEW | LAUNCH);
    let set = |value: &str| {
        f.host
            .config
            .write()
            .unwrap()
            .values
            .insert(key.into(), value.into());
    };
    set("false");
    let s = f.session(client.clone(), Role::Stream);
    let mut peer = PeerMenu::default();
    assert!(!peer.follow_at(&s, 1, || crate::stream::effective_config(
        &f.host, &s.launch
    )));
    // Turned on mid-stream at the same revision: still refused, as read.
    set("true");
    assert_eq!(
        request(&f.host, &client, true).unwrap_err().code(),
        ErrorCode::TemporarilyUnavailable,
        "{key}"
    );
    assert!(!menu::Shared::is_open(s.couch_menu.load()), "{key}");
    // The revision moves (a configuration save): the peer re-reads, makes
    // its filter again and the menu opens.
    assert!(
        peer.follow_at(&s, 2, || crate::stream::effective_config(
            &f.host, &s.launch
        )),
        "a filter was made"
    );
    assert!(request(&f.host, &client, true).unwrap());
    // Turned off again at a new revision: the filter goes and the open
    // menu closes with the refusal.
    set("false");
    assert!(!peer.follow_at(&s, 3, || crate::stream::effective_config(
        &f.host, &s.launch
    )));
    assert!(!menu::Shared::is_open(s.couch_menu.load()), "{key}");
    assert_eq!(
        request(&f.host, &client, true).unwrap_err().code(),
        ErrorCode::TemporarilyUnavailable,
        "{key}"
    );
    // Closing works with the menu off.
    assert!(!request(&f.host, &client, false).unwrap());
}

#[test]
fn couch_menu_request_waits_for_the_control_peer() {
    let f = Fixture::new();
    let client = f.client(VIEW | LAUNCH);
    let s = f.session(client.clone(), Role::Stream);
    assert_eq!(
        request(&f.host, &client, true).unwrap_err().code(),
        ErrorCode::TemporarilyUnavailable
    );
    assert!(!menu::Shared::is_open(s.couch_menu.load()));
    let mut peer = PeerMenu::default();
    assert!(peer.follow(&s, || crate::stream::effective_config(&f.host, &s.launch)));
    assert!(request(&f.host, &client, true).unwrap());
    // On at stream start, a later change waits for the next stream.
    f.host
        .config
        .write()
        .unwrap()
        .values
        .insert("couch_menu".into(), "false".into());
    assert!(!request(&f.host, &client, false).unwrap());
    assert!(request(&f.host, &client, true).unwrap());
}

#[test]
fn couch_menu_request_refuses_an_input_only_session() {
    let f = Fixture::new();
    let client = f.client(VIEW | LAUNCH);
    let s = f.session(client.clone(), Role::InputOnly);
    assert!(!PeerMenu::default().follow(&s, || panic!("an input-only stream reads no config")));
    let failure = request(&f.host, &client, true).unwrap_err();
    assert_eq!(failure.code(), ErrorCode::TemporarilyUnavailable);
    assert!(
        failure.message().contains("input-only"),
        "{}",
        failure.message()
    );
}

#[test]
fn couch_menu_free_text_is_transliterated_to_the_atlas() {
    assert_eq!(ascii_name("Lock — PC…"), "Lock - PC...");
    assert_eq!(ascii_name("Café € “x”"), "Café EUR \"x\"");
    assert_eq!(ascii_name("naïve ▸"), "naïve ?");
}

#[test]
fn couch_menu_worker_draws_the_open_menu_and_closes_on_back() {
    let f = Fixture::new();
    let (s, _peer) = followed(&f, Role::Stream);
    let mut workers = Workers::default();
    s.couch_menu.open().unwrap();
    workers.send(&f.host, &s, vec![Nav::Opened]);
    let drawn = |want: bool| {
        let until = Instant::now() + Duration::from_secs(5);
        while s.couch_menu.frame().is_some() != want && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        s.couch_menu.frame().is_some() == want
    };
    assert!(drawn(true), "the worker drew the main page");
    let mode = s.stream_mode();
    let panel = s.couch_menu.frame().unwrap();
    Overlay::new(1, panel.origin, panel.size, panel.scale, panel.rgba.clone())
        .validate([mode.width, mode.height])
        .unwrap();
    // Back on the main page is Back to game.
    workers.send(&f.host, &s, vec![Nav::Back]);
    let until = Instant::now() + Duration::from_secs(5);
    while menu::Shared::is_open(s.couch_menu.load()) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!menu::Shared::is_open(s.couch_menu.load()));
    assert!(drawn(false), "a closed menu has no panel");
    workers.retain(|_| false);
}

#[test]
fn couch_menu_snapshot_and_act_wire_live_items_and_hide_on_monitor_sessions() {
    use butterpollo_config::config::PrivacyCurtainMode;
    use butterpollo_media_policy::audio_dsp::Settings as AudioSettings;
    use butterpollo_session::couch_menu_model::model::{Control, items as model_items};
    use rubylight_native_api::radeon::{Change, Value};

    let f = Fixture::new();
    let client = f.client(VIEW | LAUNCH);
    let s = f.session(client.clone(), Role::Stream);
    let mut cache = SnapshotCache::default();
    let effective = crate::stream::effective_config(&f.host, &s.launch).ok();

    // Without privacy-curtain lease or DVR armed, only the two live audio items appear.
    let snap = snapshot(
        &f.host,
        &s,
        items::ITEMS,
        "en",
        &mut cache,
        effective.as_ref(),
    );
    let ids: Vec<&str> = snap.items.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            model_items::AUDIO_NIGHT_MODE,
            model_items::AUDIO_HEADPHONE_SURROUND,
        ]
    );

    // Register a privacy-curtain lease and arm DVR: all four live items appear in menu order.
    let curtain_cfg = Config::parse("privacy_curtain_mode = off\n").unwrap();
    let _curtain_guard = f.host.privacy_curtain.begin_stream(
        s.launch.id.clone(),
        &curtain_cfg,
        None,
        &f.host.directory,
    );
    let dvr_cfg = Config::parse("dvr_enabled = true\ndvr_ring_seconds = 30\n").unwrap();
    *f.host.config.write().unwrap() = dvr_cfg.clone();
    let _dvr = crate::stream::dvr::start(&f.host, &s, &dvr_cfg).expect("dvr armed");

    let snap = snapshot(
        &f.host,
        &s,
        items::ITEMS,
        "de",
        &mut cache,
        effective.as_ref(),
    );
    let ids: Vec<&str> = snap.items.iter().map(|row| row.id.as_str()).collect();
    let labels: Vec<&str> = snap.items.iter().map(|row| row.label.as_str()).collect();
    assert_eq!(
        ids,
        [
            model_items::AUDIO_NIGHT_MODE,
            model_items::AUDIO_HEADPHONE_SURROUND,
            model_items::PRIVACY_CURTAIN,
            model_items::SAVE_CLIP,
        ]
    );
    assert_eq!(
        labels,
        [
            "Nachtmodus",
            "Kopfhörer-Surround",
            "Sichtschutz",
            "Clip speichern",
        ]
    );

    // Dispatching `Action::Change { target: Target::Item, .. }` through `act()` toggles
    // Night mode, Headphone surround, and Privacy curtain live without host_control.
    let en = strings("en", items::ITEMS).unwrap();
    act(
        &f.host,
        &s,
        &Action::Change {
            target: Target::Item,
            change: Change {
                id: model_items::AUDIO_NIGHT_MODE.into(),
                value: Value::Bool(true),
            },
        },
        &en,
    )
    .unwrap();
    act(
        &f.host,
        &s,
        &Action::Change {
            target: Target::Item,
            change: Change {
                id: model_items::AUDIO_HEADPHONE_SURROUND.into(),
                value: Value::Bool(true),
            },
        },
        &en,
    )
    .unwrap();
    act(
        &f.host,
        &s,
        &Action::Change {
            target: Target::Item,
            change: Change {
                id: model_items::PRIVACY_CURTAIN.into(),
                value: Value::Choice("blank".into()),
            },
        },
        &en,
    )
    .unwrap();

    let live_audio = s.audio.settings(AudioSettings::default());
    assert!(live_audio.night_mode);
    assert!(live_audio.headphone_surround);
    assert_eq!(
        f.host.privacy_curtain.snapshot(true).mode,
        PrivacyCurtainMode::Blank
    );

    // Readback in the next snapshot reflects the live updates.
    let updated = snapshot(
        &f.host,
        &s,
        items::ITEMS,
        "en",
        &mut cache,
        effective.as_ref(),
    );
    assert_eq!(updated.items[0].control, Control::Toggle(true));
    assert_eq!(updated.items[1].control, Control::Toggle(true));
    assert!(matches!(
        updated.items[2].control,
        Control::Choice { index: 1, .. }
    ));

    // A monitor-only session hides all four live items.
    let monitor = f.session(client, Role::RemoteMonitor);
    let monitor_snap = snapshot(&f.host, &monitor, items::ITEMS, "en", &mut cache, None);
    assert!(monitor_snap.items.is_empty());

    crate::stream::dvr::end(&f.host, &s);
}

#[test]
fn nav_channel_preserves_closed_and_opened_through_full_queue_and_action_drain() {
    let channel = Arc::new(NavChannel::default());
    let sender = NavSender(channel.clone());
    let receiver = NavReceiver(channel);

    // Consecutive Hover events coalesce instead of filling the queue.
    assert!(sender.send(&[
        Nav::Hover { x: 0.1, y: 0.1 },
        Nav::Hover { x: 0.2, y: 0.2 },
        Nav::Hover { x: 0.3, y: 0.3 },
    ]));
    assert_eq!(receiver.try_recv(), Some(Nav::Hover { x: 0.3, y: 0.3 }));
    assert_eq!(receiver.try_recv(), None);

    // Fill the queue completely with non-lifecycle navs, then send Closed and Opened.
    let flood = vec![Nav::Down; NAV_QUEUE + 8];
    assert!(sender.send(&flood));
    assert!(sender.send(&[Nav::Closed]));
    assert_eq!(receiver.drain_preserving_lifecycle(), Some(Nav::Closed));

    // Closed followed by Opened while an action ran resolves to Opened.
    assert!(sender.send(&flood));
    assert!(sender.send(&[Nav::Closed, Nav::Up, Nav::Opened, Nav::Down]));
    assert_eq!(receiver.drain_preserving_lifecycle(), Some(Nav::Opened));

    // Only stale non-lifecycle navs drain to None.
    assert!(sender.send(&[Nav::Up, Nav::Down]));
    assert_eq!(receiver.drain_preserving_lifecycle(), None);
}

#[test]
fn peer_menu_preserves_open_filter_across_unrelated_config_version_bumps() {
    let f = Fixture::new();
    let client = f.client(VIEW | LAUNCH);
    let s = f.session(client, Role::Stream);
    let mut peer = PeerMenu::default();
    assert!(peer.follow_at(&s, 1, || crate::stream::effective_config(
        &f.host, &s.launch
    )));

    // Open the menu through the filter.
    let mut game = FakeGame::default();
    let now = Instant::now();
    let key = |code: u16, modifiers: u8| Input::Keyboard {
        key: code,
        modifiers,
        flags: 0,
        down: true,
    };
    let mut events = vec![
        key(0xA2, chord::MODIFIER_CTRL),
        key(0xA4, chord::MODIFIER_CTRL | chord::MODIFIER_ALT),
        key(chord::VK_BACK, chord::MODIFIER_CTRL | chord::MODIFIER_ALT),
    ];
    let batch = apply_batch(&mut peer, Some(&mut game), &mut events, now);
    assert_eq!(batch.nav, [Nav::Opened]);
    assert!(menu::Shared::is_open(s.couch_menu.load()));

    // An unrelated config revision bump keeps the existing Filter intact instead of
    // recreating it and emitting a duplicate Nav::Opened / release_game.
    f.host
        .config
        .write()
        .unwrap()
        .values
        .insert("locale".into(), "de".into());
    assert!(
        !peer.follow_at(&s, 2, || crate::stream::effective_config(
            &f.host, &s.launch
        )),
        "existing filter must be preserved when couch menu triggers did not change"
    );
    let mut empty = vec![];
    let after = apply_batch(
        &mut peer,
        Some(&mut game),
        &mut empty,
        now + Duration::from_millis(10),
    );
    assert!(
        after.nav.is_empty(),
        "must not re-emit Nav::Opened on unrelated config save: {:?}",
        after.nav
    );
    assert!(menu::Shared::is_open(s.couch_menu.load()));
}

#[test]
fn couch_menu_preset_change_updates_live_snapshot_immediately() {
    use butterpollo_session::couch_menu_model::model::Control;

    let f = Fixture::new();
    let client = f.client(VIEW | LAUNCH);
    f.host.paired.write().unwrap().clients[0]
        .extra
        .insert("host_control".into(), serde_json::json!(true));
    let s = f.session(client, Role::Stream);
    let en = strings("en", items::ITEMS).unwrap();

    act(
        &f.host,
        &s,
        &Action::Change {
            target: Target::Preset,
            change: rubylight_native_api::radeon::Change {
                id: "stream_preset".into(),
                value: rubylight_native_api::radeon::Value::Choice("reference".into()),
            },
        },
        &en,
    )
    .unwrap();

    // Live effective config reads the updated paired client override immediately
    // rather than staying frozen on the launch-time client snapshot.
    let live = live_effective_config(&f.host, &s).expect("live effective config");
    let preset = preset_setting(&live).expect("preset row");
    let Control::Choice { index, options } = preset.control else {
        panic!("expected choice control");
    };
    assert_eq!(options[index].value, "reference");
}

#[test]
fn couch_menu_worker_closes_shared_overlay_when_control_peer_disconnects() {
    let f = Fixture::new();
    let (s, _peer) = followed(&f, Role::Stream);
    let mut workers = Workers::default();
    s.couch_menu.open().unwrap();
    workers.send(&f.host, &s, vec![Nav::Opened]);

    let until = Instant::now() + Duration::from_secs(5);
    while s.couch_menu.frame().is_none() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(s.couch_menu.frame().is_some());

    // Dropping the worker (control peer disconnect) closes the overlay and frees its frame.
    workers.retain(|_| false);
    let until = Instant::now() + Duration::from_secs(5);
    while (menu::Shared::is_open(s.couch_menu.load()) || s.couch_menu.frame().is_some())
        && Instant::now() < until
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!menu::Shared::is_open(s.couch_menu.load()));
    assert!(s.couch_menu.frame().is_none());
}

#[test]
fn couch_menu_own_stream_prefers_remote_monitor_over_input_only() {
    let f = Fixture::new();
    let client = f.client(VIEW | LAUNCH);
    let _input_only = f.session(client.clone(), Role::InputOnly);
    let monitor = f.session(client.clone(), Role::RemoteMonitor);

    let chosen = own_stream(&f.host, &client).expect("chooses a live session");
    assert_eq!(chosen.launch.id, monitor.launch.id);
    assert_eq!(chosen.launch.role, Role::RemoteMonitor);
}

#[test]
fn couch_menu_snapshot_cache_invalidates_when_current_app_changes() {
    let f = Fixture::new();
    let client = f.client(VIEW | LAUNCH | (1 << 20));
    f.host.config.write().unwrap().values.insert(
        "server_cmd".into(),
        r#"[{"name":"Lock — PC…","cmd":"echo lock"}]"#.into(),
    );
    let s = f.session(client, Role::Stream);
    let mut cache = SnapshotCache::default();

    // Without a running app, the global command appears (transliterated to the atlas).
    let first = snapshot(&f.host, &s, items::ITEMS, "en", &mut cache, None);
    assert_eq!(first.commands, ["Lock - PC..."]);

    // Starting an app with `allow-client-commands = false` must invalidate the cache
    // even when `config_version` did not change.
    let mut app = f.host.apps.read().unwrap()[0].clone();
    app.extra
        .insert("allow-client-commands".into(), serde_json::json!(false));
    let running = crate::process::RunningApp::with_environment(&app, Default::default()).unwrap();
    *f.host.current_app.lock().unwrap() = Some(running);

    let second = snapshot(&f.host, &s, items::ITEMS, "en", &mut cache, None);
    assert!(
        second.commands.is_empty(),
        "cache must invalidate when running app changes: {:?}",
        second.commands
    );

    *f.host.current_app.lock().unwrap() = None;
}
