//! Tests for tray icon retry logging, console URLs, and launch error notices.
use super::*;

#[test]
fn a_refused_tray_icon_is_logged_once_and_again_when_it_keeps_failing() {
    let start = Instant::now();
    let mut log = AddLog::default();
    assert!(!log.is_added());
    assert_eq!(log.attempt(false, start), Some(AddReport::Refused));
    // The 3 s retries say nothing more until a minute has passed, then once.
    assert_eq!(log.attempt(false, start + Duration::from_secs(3)), None);
    assert_eq!(
        log.attempt(false, start + ADD_REFUSED_LONG),
        Some(AddReport::StillRefused)
    );
    log.note_still_refused(true);
    assert_eq!(log.attempt(false, start + Duration::from_secs(120)), None);
    assert_eq!(
        log.attempt(true, start + Duration::from_secs(123)),
        Some(AddReport::Added(Some(Duration::from_secs(123))))
    );
    assert!(log.is_added());
    // Explorer restarting adds it again: no line; a later refusal is new.
    assert_eq!(log.attempt(true, start + Duration::from_secs(200)), None);
    assert_eq!(
        log.attempt(false, start + Duration::from_secs(300)),
        Some(AddReport::Refused)
    );
    assert!(!log.is_added());
}

#[test]
fn taskbar_creation_restarts_retries_only_when_it_gave_up_without_a_taskbar() {
    let start = Instant::now();
    let mut log = AddLog::default();
    assert_eq!(log.attempt(false, start), Some(AddReport::Refused));
    assert_eq!(
        log.attempt(false, start + ADD_REFUSED_LONG),
        Some(AddReport::StillRefused)
    );
    log.note_still_refused(false);
    log.on_taskbar_created();
    assert_eq!(
        log.attempt(false, start + Duration::from_secs(120)),
        Some(AddReport::Refused)
    );
    assert_eq!(
        log.attempt(false, start + Duration::from_secs(180)),
        Some(AddReport::StillRefused)
    );
    // Once it gave up with the taskbar present, another TaskbarCreated does not warn again,
    // yet still resets the retry budget so the new taskbar gets fresh attempts instead of giving
    // up after a single try.
    log.note_still_refused(true);
    log.on_taskbar_created();
    assert_eq!(log.attempt(false, start + Duration::from_secs(240)), None);
    assert!(!log.gave_up(start + Duration::from_secs(240)));
    assert!(log.gave_up(start + Duration::from_secs(240) + ADD_REFUSED_LONG));
}

#[test]
fn the_first_tray_icon_added_is_logged() {
    let mut log = AddLog::default();
    assert_eq!(
        log.attempt(true, Instant::now()),
        Some(AddReport::Added(None))
    );
    assert_eq!(log.attempt(true, Instant::now()), None);
}

#[test]
fn the_pairing_pages_lead_to_the_devices_page() {
    assert_eq!(console_url(47990, "/"), "https://localhost:47990/");
    assert_eq!(
        console_url(47990, PAGE_ENTER_PIN),
        "https://localhost:47990/devices?pair=pin"
    );
    assert_eq!(
        console_url(47990, PAGE_PAIR_QR),
        "https://localhost:47990/devices?pair=qr"
    );
    assert_eq!(
        console_url(47990, PAGE_BACKUP),
        "https://localhost:47990/troubleshoot#backup"
    );
    assert!(open_web_page(47990, "//evil.example/").is_err());
}

#[test]
fn launch_error_says_what_happened_and_what_to_do_with_a_signed_exit_code() {
    assert_eq!(
        launch_error_notice("Game", 1),
        (
            "Launch failed",
            "Game closed right after it started (exit code 1). Open the tray menu to end the stream.".into()
        )
    );
    assert!(
        launch_error_notice("Game", 0xc0000005)
            .1
            .contains("(exit code -1073741819).")
    );
}

#[test]
fn a_failed_launch_shows_while_its_app_still_runs() {
    let shown = |app: Option<&str>, failed: Option<&str>| Shown {
        icon: if app.is_some() {
            Icon::Streaming
        } else {
            Icon::Idle
        },
        app: app.map(str::to_owned),
        summary: None,
        failed: failed.map(str::to_owned),
        bitrate: None,
    };
    assert_eq!(shown(Some("Game"), Some("Game")).status(), Status::Error);
    assert_eq!(
        shown(Some("Other"), Some("Game")).status(),
        Status::Streaming
    );
    assert_eq!(shown(None, Some("Game")).status(), Status::Idle);
    assert_eq!(shown(Some("Game"), None).status(), Status::Streaming);
}

#[test]
fn fixed_menu_items_carry_mnemonics_and_app_names_escape() {
    assert_eq!(
        with_mnemonic("Open Rubylight", Action::Open),
        "&Open Rubylight"
    );
    assert_eq!(
        with_mnemonic("Quit Tom & Jerry", Action::QuitApp),
        "&Quit Tom && Jerry"
    );
    assert_eq!(
        with_mnemonic("Restart Rubylight", Action::Restart),
        "Res&tart Rubylight"
    );
    assert_eq!(
        with_mnemonic("Quit Rubylight", Action::Quit),
        "Q&uit Rubylight"
    );
    assert_eq!(
        with_mnemonic("50 Mbps", Action::SetBitrateKbps(50_000)),
        "50 Mbps"
    );

    // Every top-level menu entry across all host states must carry a unique mnemonic.
    let work = WorkStatus {
        controller: true,
        viewers: 1,
        shortcut: true,
        ..Default::default()
    };
    let items = status::menu_with_work(
        Status::Streaming,
        Some("Portal 2"),
        false,
        Some(status::LiveBitrate {
            current_kbps: 50_000,
            ceiling_kbps: 100_000,
        }),
        Some(work),
    );
    let mut seen = std::collections::HashSet::new();
    for item in &items {
        if let Item::Entry { action, label, .. } = item {
            let formatted = with_mnemonic(label, *action);
            let mut chars = formatted.chars().peekable();
            let mut mnemonic = None;
            while let Some(c) = chars.next() {
                if c == '&' {
                    if chars.peek() == Some(&'&') {
                        chars.next();
                    } else {
                        mnemonic = chars.next().map(|m| m.to_ascii_lowercase());
                        break;
                    }
                }
            }
            let key = mnemonic.unwrap_or_else(|| panic!("missing mnemonic for {label:?}"));
            assert!(
                seen.insert(key),
                "duplicate tray menu mnemonic '&{key}' on {label:?}"
            );
        }
    }
}

#[test]
fn tray_small_icon_scales_cleanly_at_100_150_and_200_percent_dpi() {
    assert_eq!(icon::small_icon_size_for_dpi(96), (16, 16));
    assert_eq!(icon::small_icon_size_for_dpi(144), (24, 24));
    assert_eq!(icon::small_icon_size_for_dpi(192), (32, 32));
}

#[test]
fn idle_tooltip_says_ready_and_custom_summaries_win() {
    assert_eq!(tooltip_text(None, Status::Idle, None), "Rubylight — Ready");
    assert_eq!(
        tooltip_text(None, Status::Streaming, None),
        "Rubylight — Streaming Desktop"
    );
    assert_eq!(
        tooltip_text(None, Status::Streaming, Some("Skybound")),
        "Rubylight — Streaming Skybound"
    );
    assert_eq!(
        tooltip_text(
            Some("Skybound on Handheld"),
            Status::Streaming,
            Some("Skybound")
        ),
        "Rubylight — Skybound on Handheld"
    );
    enable_dark_menus(false);
}
