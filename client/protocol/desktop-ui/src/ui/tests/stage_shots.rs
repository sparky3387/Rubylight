//! Screenshots of the stage and what stands on it without art, in each look and window:
//! `NIGHTJAR_SHOTS=<dir> cargo test -p nightjar-desktop-ui --lib stage_screenshots -- --ignored`.
//! `NIGHTJAR_SHOTS_ONLY=<part of a name>[,<another>]` writes only the files whose name has one.

use super::*;
use crate::config::Theme;

/// The windows: the one the design is drawn in, the smallest SDL allows, and an ultrawide.
const WINDOWS: [(&str, [f32; 2], f32); 3] = [
    ("1280x800", [1280.0, 800.0], 1.5),
    ("small", [720.0, 480.0], 1.5),
    ("wide", [2560.0, 1080.0], 1.0),
];
const LOOKS: [(&str, Theme, bool); 4] = [
    ("night", Theme::Dark, false),
    ("day", Theme::Light, false),
    ("oled", Theme::Oled, false),
    ("high-contrast", Theme::Dark, true),
];

/// A launcher in `look` and `window` over `records`, searching the network as a fresh install does.
fn stage_frames(
    look: (Theme, bool),
    window: ([f32; 2], f32),
    console_home: bool,
    records: Vec<HostRecord>,
) -> Frames {
    crate::theme::own_palette();
    let ctx = egui::Context::default();
    crate::theme::apply(&ctx);
    let mut l = launcher(console_home, false);
    l.identity_ready = true;
    l.settings.theme = look.0;
    l.settings.high_contrast = look.1;
    if !console_home {
        l.go(Screen::Hosts);
    }
    let mut hosts = Hosts::without_discovery(records, Arc::new(|| {}));
    hosts.discovering = true;
    let mut f = Frames::over(ctx, l, hosts);
    f.size = window.0.into();
    f.native_ppp = window.1;
    f.shots = true;
    f
}

/// A page of PCs in every state a card has: no art anywhere, so the stage is all there is behind.
fn pcs(look: (Theme, bool), window: ([f32; 2], f32)) -> Frames {
    let records = vec![
        HostRecord {
            address: "192.0.2.10".into(),
            ..record("Living Room PC", true, true)
        },
        HostRecord {
            address: "192.0.2.11".into(),
            ..record("Office PC", true, true)
        },
        HostRecord {
            address: "192.0.2.12".into(),
            ..record("Studio", false, false)
        },
        HostRecord {
            address: "192.0.2.13".into(),
            ..record("Laptop", true, false)
        },
    ];
    let mut f = stage_frames(look, window, false, records);
    f.hosts.list[0].reach = Reach::Online;
    f.hosts.list[0].info = Some(answer(true, 0));
    f.hosts.list[1].reach = Reach::Offline;
    f.hosts.list[2].reach = Reach::Online;
    f.hosts.list[2].info = Some(answer(false, 0));
    f.hosts.list[3].reach = Reach::Unknown;
    f
}

/// The first run with these PCs found on the network, none of them paired yet.
fn found(look: (Theme, bool), window: ([f32; 2], f32), names: &[&str]) -> Frames {
    let records = names
        .iter()
        .enumerate()
        .map(|(n, name)| HostRecord {
            address: format!("192.0.2.{}", 12 + n),
            ..record(name, false, false)
        })
        .collect();
    let mut f = stage_frames(look, window, true, records);
    for host in &mut f.hosts.list {
        host.reach = Reach::Online;
        host.info = Some(answer(false, 0));
    }
    f
}

/// A paired PC's details page, the PC reporting its GPU and, with `limiter`, its frame limiter.
fn details_page(look: (Theme, bool), window: ([f32; 2], f32), limiter: bool) -> Frames {
    let status = "<FrameLimiterSupported>1</FrameLimiterSupported><FrameLimiterEnabled>1</FrameLimiterEnabled>\
        <VirtualDisplayFrameLimiterEnabled>0</VirtualDisplayFrameLimiterEnabled><FrameLimiterFpsLimitMilliHz>119880</FrameLimiterFpsLimitMilliHz>";
    let mut f = stage_frames(
        look,
        window,
        false,
        vec![HostRecord {
            address: "192.0.2.10".into(),
            ..record("Living Room PC", true, true)
        }],
    );
    f.hosts.list[0].reach = Reach::Online;
    let mut info = host_answer(
        "SUNSHINE_SERVER_FREE",
        &format!("{RUBYLIGHT}{}", if limiter { status } else { "" }),
    );
    info.gpu_type = Some("AMD Radeon RX 7900 XT".into());
    f.hosts.list[0].info = Some(info);
    let id = f.hosts.list[0].id;
    f.l.open(Screen::HostDetails(id));
    f
}

#[test]
#[ignore = "writes PNGs; set NIGHTJAR_SHOTS"]
fn stage_screenshots() {
    let Some(dir) = std::env::var_os("NIGHTJAR_SHOTS").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).expect("the folder for the screenshots");
    let only = std::env::var("NIGHTJAR_SHOTS_ONLY").unwrap_or_default();
    let shoot = |f: &mut Frames, name: String| {
        if !only.split(',').any(|part| name.contains(part)) {
            return;
        }
        // Past every fade and spring: what the page looks like at rest.
        for _ in 0..6 {
            f.settle();
        }
        f.shoot(&dir, &name);
    };
    for (look_name, theme, high) in LOOKS {
        for (window_name, size, ppp) in WINDOWS {
            let (look, window) = ((theme, high), (size, ppp));
            let named = |page: &str| format!("stage-{page}-{look_name}-{window_name}");
            shoot(&mut pcs(look, window), named("pcs"));
            shoot(&mut details_page(look, window, true), named("pc-details"));
            // The page after its remote check, scrolled down to what the check says.
            let mut checked = details_page(look, window, false);
            let id = checked.hosts.list[0].id;
            checked.l.remote.state = Some((
                id,
                crate::host_page::CheckState::Done(crate::host_page::report(relay_check())),
            ));
            checked.settle();
            checked.scroll_to_end();
            checked.frame(vec![egui::Event::PointerGone]);
            shoot(&mut checked, named("pc-details-checked"));
            shoot(
                &mut stage_frames(look, window, true, Vec::new()),
                named("first-run-scanning"),
            );
            let mut stopped = stage_frames(look, window, true, Vec::new());
            stopped.hosts.discovering = false;
            shoot(&mut stopped, named("first-run-no-search"));
            shoot(
                &mut found(look, window, &["Living Room PC"]),
                named("first-run-found"),
            );
            shoot(
                &mut found(look, window, &["Living Room PC", "Office PC", "Studio"]),
                named("first-run-found-three"),
            );
            // Pairing with the PC the first run found: its PIN, then the PC turning it down.
            let mut pairing = found(look, window, &["Living Room PC"]);
            let id = pairing.hosts.list[0].id;
            pairing.l.dialog = Dialog::Pairing {
                host: id,
                pin: "4071".into(),
            };
            pairing.l.focus_dialog = true;
            shoot(&mut pairing, named("pairing-pin"));
            let mut failed = found(look, window, &["Living Room PC"]);
            failed.l.pair_failed(id, "PIN rejected. Generate a new one-time PIN in the PC’s web UI and check the passphrase.", false);
            shoot(&mut failed, named("pairing-failed"));
        }
    }
}

/// Renders all 7 flagship desktop screens (Home, Library + inverted popover, Search stage,
/// Game Detail + IGDB rating rings, PCs, Settings, and zero-blur Control Center) for visual QA:
/// `NIGHTJAR_SHOTS=<dir> cargo test -p nightjar-desktop-ui --lib flagship_desktop_screenshots -- --ignored`.
#[test]
#[ignore = "writes PNGs; set NIGHTJAR_SHOTS"]
fn flagship_desktop_screenshots() {
    let Some(dir) = std::env::var_os("NIGHTJAR_SHOTS").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).expect("the folder for the screenshots");
    let settle_and_shoot = |f: &mut Frames, name: &str| {
        for _ in 0..8 {
            f.settle();
        }
        f.shoot(&dir, name);
    };

    // 1. Home with full-bleed sharp hero art, liquid-glass top chrome, and cover store micro-badges.
    let mut home = demo_frames(vec2(1280.0, 800.0));
    home.native_ppp = 1.5;
    home.shots = true;
    home.l.input_source = crate::input_source::InputSource::Pad(crate::glyphs::Style::Xbox);
    settle_and_shoot(&mut home, "home");

    // 2. Library with open inverted crisp-white platform dropdown popover over cover grid.
    let mut lib = demo_frames(vec2(1280.0, 800.0));
    lib.native_ppp = 1.5;
    lib.shots = true;
    lib.l.go(Screen::AllGames);
    for _ in 0..4 {
        lib.settle();
    }
    lib.l.library_popover = Some(crate::ui::LibraryPopover::Platform);
    settle_and_shoot(&mut lib, "library_popover");

    // 3. Magnified liquid-glass Search stage over deep midnight-indigo sky gradient.
    let mut search = demo_frames(vec2(1280.0, 800.0));
    search.native_ppp = 1.5;
    search.shots = true;
    search.l.input_source = crate::input_source::InputSource::Pad(crate::glyphs::Style::Xbox);
    search.l.screen_keyboard = true;
    search.l.go(Screen::AllGames);
    search.l.search_open = true;
    search.l.library_query = "a".into();
    settle_and_shoot(&mut search, "search");

    // 4. Game Detail for "Open World" (app 1002): full-bleed hero banner, floating < (B) pill,
    //    overlapping mini-cover, Ruby Play CTA, modular More details cards + IGDB rating rings.
    let mut detail = demo_frames(vec2(1280.0, 960.0));
    detail.native_ppp = 1.5;
    detail.shots = true;
    detail.l.input_source = crate::input_source::InputSource::Pad(crate::glyphs::Style::Xbox);
    let host_id = detail.hosts.list[0].id;
    detail.l.open(Screen::Game {
        host: host_id,
        app: 1002,
    });
    settle_and_shoot(&mut detail, "game_detail");

    // 5. PCs screen.
    let mut pcs_view = demo_frames(vec2(1280.0, 800.0));
    pcs_view.native_ppp = 1.5;
    pcs_view.shots = true;
    pcs_view.l.go(Screen::Hosts);
    settle_and_shoot(&mut pcs_view, "pcs");

    // 6. Settings screen (App section showing Interface sounds toggle and bold headings).
    let mut settings = demo_frames(vec2(1280.0, 800.0));
    settings.native_ppp = 1.5;
    settings.shots = true;
    settings.l.go(Screen::Settings);
    settings.l.settings_view.section = crate::strings::en("App");
    settle_and_shoot(&mut settings, "settings");

    // 7. Zero-blur Obsidian Ruby Control Center over stream preview.
    let mut cc = demo_frames(vec2(1280.0, 800.0));
    cc.native_ppp = 1.5;
    cc.shots = true;
    cc.l.demo_menu = Some(crate::ui::demo::DemoMenu::Grid);
    settle_and_shoot(&mut cc, "control_center");
}

/// Comprehensive UX audit matrix covering all 4 themes (Night, Day, OLED, High-Contrast),
/// 1280x800 Desktop & 1280x720 Handheld, German & Japanese stress, Stats HUD + Agent Safety HUD,
/// and On-Screen PC Virtual Keyboard:
/// `NIGHTJAR_SHOTS=<dir> cargo test -p nightjar-desktop-ui --lib audit_matrix_screenshots -- --ignored`.
#[test]
#[ignore = "writes PNGs; set NIGHTJAR_SHOTS"]
fn audit_matrix_screenshots() {
    use crate::config::Language;
    use crate::strings::Lang;
    use crate::theme::{self, Look};
    use crate::ui::pc_keyboard::{self, ModifierState, PcKeyboardLayout, PcKeyboardState};
    use crate::ui::stream_hud::{self, FloatingOrbState, Stats};
    use rubylight_native_api::mcp_ipc::{
        AgentActionEntry, AgentActionOutcome, AgentHudSnapshot, AgentState, DEFAULT_PANIC_HOTKEY,
    };

    let Some(dir) = std::env::var_os("NIGHTJAR_SHOTS").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).expect("the folder for the screenshots");

    let load_ja_font = |ctx: &egui::Context| {
        let font_path = std::env::var_os("NIGHTJAR_SHOTS_JA_FONT")
            .map(std::path::PathBuf::from)
            .filter(|p| p.exists())
            .or_else(|| {
                [
                    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
                    "/usr/share/fonts/wenquanyi/wqy-zenhei/wqy-zenhei.ttc",
                ]
                .into_iter()
                .map(std::path::PathBuf::from)
                .find(|p| p.exists())
            });
        if let Some(path) = font_path
            && let Ok(bytes) = std::fs::read(&path)
        {
            let font = egui::FontData::from_owned(bytes);
            ctx.data_mut(|d| d.insert_temp(theme::fonts_key(), Lang::Ja));
            ctx.set_fonts(theme::definitions(theme::SystemFonts {
                regular: Some(font.clone()),
                semibold: Some(font),
                ..Default::default()
            }));
        }
    };

    let settle_and_shoot = |f: &mut Frames, name: &str| {
        for _ in 0..8 {
            f.settle();
        }
        f.shoot(&dir, name);
    };

    // 1. Home across Day, OLED, High-Contrast (1280x800), plus 1280x720 Handheld, German, and Japanese.
    for (suffix, theme_cfg, high, size, lang) in [
        (
            "home-day-1280x800",
            Theme::Light,
            false,
            vec2(1280.0, 800.0),
            Language::English,
        ),
        (
            "home-oled-1280x800",
            Theme::Oled,
            false,
            vec2(1280.0, 800.0),
            Language::English,
        ),
        (
            "home-hc-1280x800",
            Theme::Dark,
            true,
            vec2(1280.0, 800.0),
            Language::English,
        ),
        (
            "home-handheld-1280x720",
            Theme::Dark,
            false,
            vec2(1280.0, 720.0),
            Language::English,
        ),
        (
            "home-de-1280x800",
            Theme::Dark,
            false,
            vec2(1280.0, 800.0),
            Language::German,
        ),
        (
            "home-ja-1280x800",
            Theme::Dark,
            false,
            vec2(1280.0, 800.0),
            Language::Japanese,
        ),
    ] {
        let mut f = demo_frames(size);
        f.native_ppp = 1.0;
        f.shots = true;
        f.l.settings.theme = theme_cfg;
        f.l.settings.high_contrast = high;
        f.l.settings.language = lang;
        f.l.input_source = crate::input_source::InputSource::Pad(crate::glyphs::Style::Xbox);
        if lang == Language::Japanese {
            load_ja_font(&f.ctx);
        }
        settle_and_shoot(&mut f, suffix);
    }

    // 2. Game Detail across Day, OLED, High-Contrast.
    for (suffix, theme_cfg, high) in [
        ("detail-day", Theme::Light, false),
        ("detail-oled", Theme::Oled, false),
        ("detail-hc", Theme::Dark, true),
    ] {
        let mut f = demo_frames(vec2(1280.0, 900.0));
        f.native_ppp = 1.0;
        f.shots = true;
        f.l.settings.theme = theme_cfg;
        f.l.settings.high_contrast = high;
        f.l.input_source = crate::input_source::InputSource::Pad(crate::glyphs::Style::PlayStation);
        let host_id = f.hosts.list[0].id;
        f.l.open(Screen::Game {
            host: host_id,
            app: 1002,
        });
        settle_and_shoot(&mut f, suffix);
    }

    // 3. Library + Popover across Day and High-Contrast.
    for (suffix, theme_cfg, high) in [
        ("library-popover-day", Theme::Light, false),
        ("library-popover-hc", Theme::Dark, true),
    ] {
        let mut f = demo_frames(vec2(1280.0, 800.0));
        f.native_ppp = 1.0;
        f.shots = true;
        f.l.settings.theme = theme_cfg;
        f.l.settings.high_contrast = high;
        f.l.go(Screen::AllGames);
        for _ in 0..4 {
            f.settle();
        }
        f.l.library_popover = Some(crate::ui::LibraryPopover::Platform);
        settle_and_shoot(&mut f, suffix);
    }

    // 4. Stream Stats HUD + Agent Safety HUD + Toast + Floating Orb (Night & High-Contrast).
    for (suffix, look, paused) in [
        ("hud-night-active", Look::Night, false),
        ("hud-night-paused", Look::Night, true),
        ("hud-hc-active", Look::HighContrast, false),
    ] {
        theme::own_look(look);
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        theme::set_over_video(&ctx, true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let lines = vec![
            (
                "Video".to_owned(),
                "2560×1440 · 120 FPS · HEVC HDR".to_owned(),
            ),
            (
                "Network".to_owned(),
                "4.2 ms RTT · 0.0% loss · 80 Mbps".to_owned(),
            ),
            (
                "Decoder".to_owned(),
                "1.1 ms · Vulkan Video (HW)".to_owned(),
            ),
            ("Frame pacing".to_owned(), "8.3 ms · 0 dropped".to_owned()),
        ];
        let hud_snap = AgentHudSnapshot {
            enabled: true,
            active: !paused,
            paused,
            state: if paused {
                AgentState::HumanPaused
            } else {
                AgentState::Active
            },
            takeover_hotkey: DEFAULT_PANIC_HOTKEY.to_owned(),
            cooldown_remaining_ms: if paused { 4200 } else { 0 },
            recent_actions: vec![
                AgentActionEntry {
                    timestamp_ms: 12_000,
                    tool: "mouse_click".to_owned(),
                    summary: "Clicked Play button at (640, 420)".to_owned(),
                    outcome: AgentActionOutcome::Allowed,
                },
                AgentActionEntry {
                    timestamp_ms: 14_000,
                    tool: "key_tap".to_owned(),
                    summary: "Pressed Return to confirm".to_owned(),
                    outcome: AgentActionOutcome::Allowed,
                },
            ],
        };
        let mut feed_open = !paused;
        let mut orb = FloatingOrbState::default();
        let (mut shapes, mut textures) = (Vec::new(), egui::TexturesDelta::default());
        for frame in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(f64::from(frame) * 0.05),
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| {
                // Simulated game frame: dark left half, bright right half to test contrast everywhere.
                let left = Rect::from_min_max(screen.min, pos2(screen.center().x, screen.max.y));
                let right = Rect::from_min_max(pos2(screen.center().x, screen.min.y), screen.max);
                ui.painter()
                    .rect_filled(left, 0.0, Color32::from_rgb(20, 26, 38));
                ui.painter()
                    .rect_filled(right, 0.0, Color32::from_rgb(218, 224, 232));
                if !paused {
                    stream_hud::stats(
                        ui.ctx(),
                        egui::Align2::LEFT_TOP,
                        vec2(16.0, 16.0),
                        Stats::Lines {
                            title: "Open World · Living Room PC",
                            lines: &lines,
                        },
                    );
                } else {
                    stream_hud::stats(
                        ui.ctx(),
                        egui::Align2::LEFT_TOP,
                        vec2(16.0, 16.0),
                        Stats::Compact {
                            mark: "●",
                            health: [0x5f, 0xd3, 0x8d],
                            text: "120 FPS · 4 ms · 0% loss",
                            notice: Some("Bitrate adjusted for Wi-Fi congestion"),
                        },
                    );
                }
                stream_hud::sw_decode_badge(ui.ctx(), "Software decoding active (AV1)");
                stream_hud::toast(ui.ctx(), "Display switched to 2560×1440 at 120 Hz");
                let _ =
                    stream_hud::agent_banner_with_rect(ui.ctx(), &hud_snap, &mut feed_open, 14.0);
                let _ = stream_hud::floating_orb(ui.ctx(), &mut orb);
            });
            textures.append(output.textures_delta);
            shapes = output.shapes;
        }
        let primitives = ctx.tessellate(shapes, 1.0);
        let mut canvas = crate::shot::Canvas::new(1280, 720);
        canvas.update_textures(&textures);
        canvas.paint(&primitives, 1.0);
        canvas.save(&dir.join(format!("{suffix}.png")));
        textures.clear();
        theme::own_palette();
    }

    // 5. On-Screen PC Virtual Keyboard across Night, Day, High-Contrast, and Compact PlayStation.
    for (suffix, look, layout, pad_style) in [
        (
            "keyboard-night-full",
            Look::Night,
            PcKeyboardLayout::Full,
            Some(crate::glyphs::Style::Xbox),
        ),
        ("keyboard-day-full", Look::Day, PcKeyboardLayout::Full, None),
        (
            "keyboard-hc-full",
            Look::HighContrast,
            PcKeyboardLayout::Full,
            Some(crate::glyphs::Style::Xbox),
        ),
        (
            "keyboard-night-compact-ps",
            Look::Night,
            PcKeyboardLayout::Compact,
            Some(crate::glyphs::Style::PlayStation),
        ),
    ] {
        theme::own_look(look);
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut kb = PcKeyboardState::default();
        kb.open(false);
        kb.set_layout(layout);
        kb.shift = ModifierState::Locked;
        kb.ctrl = ModifierState::Sticky;
        kb.pad_style = pad_style;
        let (mut shapes, mut textures) = (Vec::new(), egui::TexturesDelta::default());
        for frame in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(f64::from(frame) * 0.05),
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| {
                let bg = if look == Look::Day {
                    Color32::from_rgb(225, 229, 236)
                } else {
                    Color32::from_rgb(18, 22, 32)
                };
                ui.painter().rect_filled(screen, 0.0, bg);
                let _ = pc_keyboard::draw(ui.ctx(), &mut kb);
            });
            textures.append(output.textures_delta);
            shapes = output.shapes;
        }
        let primitives = ctx.tessellate(shapes, 1.0);
        let mut canvas = crate::shot::Canvas::new(1280, 720);
        canvas.update_textures(&textures);
        canvas.paint(&primitives, 1.0);
        canvas.save(&dir.join(format!("{suffix}.png")));
        textures.clear();
        theme::own_palette();
    }
}
