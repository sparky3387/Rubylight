//! Home's hero stage: its width and place, the one amber control, the focus order, the narrow
//! window, the states without art and without games, and its screenshots:
//! `NIGHTJAR_SHOTS=<dir> cargo test -p nightjar-desktop-ui --lib hero_stage_screenshots -- --ignored`.

use super::*;
use crate::config::Theme;
use crate::theme::Look;

/// The demo's hero (its running game) and its app id.
const HERO_APP: i32 = 1001;

fn focused(f: &Frames) -> Option<Id> {
    f.ctx.memory(|m| m.focused())
}

fn rect_of(f: &Frames, id: Id) -> Rect {
    f.ctx
        .read_response(id)
        .unwrap_or_else(|| panic!("{id:?} was laid out"))
        .rect
}

fn stage(f: &Frames) -> hero_stage::Placed {
    hero_stage::placed(&f.ctx).expect("Home drew its hero stage")
}

/// The meshes filled with Play's Rubylight Ruby: each is one primary Play CTA.
fn primary_controls(f: &Frames) -> usize {
    let mut found = meshes_holding(&f.shapes, shade::PLAY_FILL_TOP.get());
    for rect in meshes_holding(&f.shapes, shade::PLAY_FILL_BOTTOM.get()) {
        if !found.contains(&rect) {
            found.push(rect);
        }
    }
    found.len()
}

#[test]
fn feature_crop_keeps_the_source_aspect_and_excludes_the_upper_title_band() {
    let destination = vec2(600.0, 216.0);
    for source in [vec2(400.0, 600.0), vec2(1600.0, 800.0), vec2(2000.0, 300.0)] {
        let uv = hero_stage::landscape_uv(source, destination);
        assert!(Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)).contains_rect(uv));
        let aspect = uv.width() * source.x / (uv.height() * source.y);
        assert!((aspect - destination.x / destination.y).abs() < 0.001);
        if source.y > source.x {
            assert!(uv.center().y > 0.5 && uv.top() > 0.3);
        }
    }
}

#[test]
fn phone_art_is_edge_to_edge_and_the_bookmark_never_uses_an_old_running_flag() {
    let mut f = demo_frames(vec2(393.0, 852.0));
    let photo = stage(&f).header;
    assert_eq!((photo.left(), photo.right()), (0.0, f.size.x));
    let marked = |f: &Frames| {
        rects_filled(f, crate::theme::obsidian_ruby::RUBY_FILL)
            .iter()
            .any(|r| r.top() == photo.top() && r.width() == 34.0 && photo.contains_rect(*r))
    };
    assert!(marked(&f));
    let play = rect_of(&f, Id::unique("hero-play"));
    let menu = rect_of(&f, Id::unique("hero-options"));
    assert!(play.top() > photo.bottom() && play.right() < menu.left() && play.height() >= 48.0);
    let pc = &mut f.hosts.list[0];
    let current = pc.info.as_ref().unwrap().current_game;
    pc.info.as_mut().unwrap().current_game = 0;
    pc.native.library_live = false;
    f.settle();
    assert!(!marked(&f));
    // Live, the library marks the PC's game running for every device, while serverinfo names it
    // to its owner alone: another device's game earns no bookmark here.
    f.hosts.list[0].native.library_live = true;
    f.settle();
    assert!(!marked(&f));
    f.hosts.list[0].info.as_mut().unwrap().current_game = current;
    f.settle();
    assert!(marked(&f));
    f.hosts.list[0].reach = Reach::Offline;
    f.settle();
    assert!(!marked(&f));
}

#[test]
fn duo_keeps_the_home_actions_and_first_shelf_clear_of_the_fold() {
    use super::super::safe_area::{Duo, MobileContext, set_mobile_context};

    let mut f = demo_frames(vec2(669.0, 951.0));
    for (y, tabs, below) in [
        (455.5, false, false),
        (455.5, true, false),
        (344.5, true, false),
        (250.5, true, true),
        (395.5, true, false),
    ] {
        if tabs {
            let pc = &mut f.hosts.list[0];
            let native = files::tests::native(r#""workstation.workspaces.v1""#, false, false);
            crate::hosts::merge_native(pc.info.as_mut().unwrap(), Some(&native));
            pc.native.work_offered = true;
            pc.native.capabilities = Some(native);
        }
        let fold = Rect::from_min_size(pos2(0.0, y), vec2(f.size.x, 40.0));
        let mobile = MobileContext {
            touch_device: true,
            duo: Some(Duo {
                fold: Some(fold),
                ..Default::default()
            }),
            ..Default::default()
        };
        set_mobile_context(&f.ctx, mobile.with_rail_room(f.size, false));
        f.settle();
        assert_eq!(f.ctx.read_response(Id::unique("home-work")).is_some(), tabs);
        let at = stage(&f);
        let play = rect_of(&f, Id::unique("hero-play"));
        let menu = rect_of(&f, Id::unique("hero-options"));
        assert!(at.header.bottom() < play.top() && play.right() < menu.left());
        for rect in [at.header, play, menu] {
            assert!(rect.height() >= design_tokens::SIZE_TOUCH_MIN, "{rect:?}");
            let ring = rect.expand(design_tokens::FOCUS_RING_WIDTH + design_tokens::FOCUS_GAP);
            if below {
                assert!(ring.top() >= fold.bottom(), "{ring:?} {fold:?}");
            } else {
                assert!(ring.bottom() <= fold.top(), "{ring:?} {fold:?}");
            }
        }
        let shelf = f
            .placed
            .iter()
            .find(|(t, ..)| t == "Recently played")
            .unwrap()
            .1;
        assert!(
            shelf.top() > fold.bottom() && shelf.top() > play.bottom(),
            "{shelf:?} {fold:?}"
        );
    }

    // Scrolling moves the whole row without growing the crop back into the gap.
    let before = stage(&f);
    wheel(&mut f, pos2(550.0, 650.0), -100.0);
    let after = stage(&f);
    assert!(after.stage.top() < before.stage.top() - 50.0);
    assert!((after.header.height() - before.header.height()).abs() < 1.0);
}

#[test]
fn desktop_icon_and_both_lines_of_its_label_fit_home_and_the_pc_screen() {
    let mut f = home_with_games(1);
    f.size = vec2(1280.0, 720.0);
    let mut image = egui::ColorImage::filled([60, 80], Color32::DARK_GRAY);
    for row in 14..58 {
        image.pixels[row * 60 + 15..row * 60 + 45].fill(Color32::WHITE);
    }
    let texture = f
        .ctx
        .load_texture("desktop", image.clone(), egui::TextureOptions::LINEAR);
    crate::ambient::register_cover(&f.ctx, Some(texture.id()), None, &image);
    let pc = &mut f.hosts.list[0];
    let lib = Arc::make_mut(pc.native.library.as_mut().unwrap());
    lib.revision = "desktop".into();
    lib.games[0].artwork.cover = Some("cover".into());
    lib.games[0].running = true;
    pc.info.as_mut().unwrap().current_game = 1000;
    Arc::make_mut(&mut pc.art).insert(1000, Art::Ready(texture.clone()));
    for screen in [Screen::Home, Screen::Hosts] {
        f.l.go(screen);
        f.settle();
        let meshes = meshes_drawn(&f);
        let (picture, clip) = meshes
            .iter()
            .filter(|(m, _)| m.texture_id == texture.id())
            .find(|(m, _)| {
                m.vertices.iter().any(|v| v.uv.x < 0.1) && m.vertices.iter().any(|v| v.uv.x > 0.9)
            })
            .expect("app cover");
        let uv = Rect::from_points(&picture.vertices.iter().map(|v| v.uv).collect::<Vec<_>>());
        // Desktop, Steam and Virtual Desktop occupy rows 142 through 575 of 800.
        assert!(uv.top() < 0.16 && uv.bottom() > 0.74, "{uv:?}");
        assert!(clip.expand(1.0).contains_rect(picture.calc_bounds()));
    }
    // A custom poster can also be 3:4. Its bottom caption must survive on the PC.
    image.pixels[74 * 60 + 10..74 * 60 + 50].fill(Color32::WHITE);
    let poster = f
        .ctx
        .load_texture("poster", image.clone(), egui::TextureOptions::LINEAR);
    assert!(!crate::ambient::is_app_cover(&f.ctx, &poster));
    crate::ambient::register_cover(&f.ctx, Some(poster.id()), None, &image);
    assert!(!crate::ambient::is_app_cover(&f.ctx, &poster));
    Arc::make_mut(&mut f.hosts.list[0].art).insert(1000, Art::Ready(poster.clone()));
    f.settle();
    assert!(
        meshes_drawn(&f)
            .iter()
            .any(|(m, _)| m.texture_id == poster.id() && m.vertices.iter().any(|v| v.uv.y > 0.99))
    );
}

#[test]
fn the_feature_uses_a_landscape_crop_of_the_games_cover_only_when_enabled() {
    let mut f = demo_frames(vec2(1280.0, 800.0));
    let host = &f.hosts.list[0];
    let id = host.id;
    let Art::Ready(cover) = host.art[&HERO_APP].clone() else {
        panic!("demo cover")
    };
    let Art::Ready(banner) = host.hero_art[&HERO_APP].clone() else {
        panic!("demo banner")
    };
    for enabled in [true, false, true] {
        f.l.settings.home_artwork = enabled;
        f.settle();
        let row = stage(&f);
        let meshes = meshes_drawn(&f);
        assert!(row.stage.height() <= 244.0);
        assert!(meshes.iter().all(|(m, _)| m.texture_id != banner.id()));
        // The anti-aliased edges include a half-pixel transparent fringe.
        let shown = meshes.iter().any(|(m, _)| {
            m.texture_id == cover.id()
                && row.stage.expand(0.5).contains_rect(m.calc_bounds())
                && m.calc_bounds().width() > m.calc_bounds().height() * 2.0
        });
        assert_eq!(shown, enabled);
        assert!(
            meshes
                .iter()
                .any(|(m, _)| host_art(&f, m.texture_id)
                    && m.calc_bounds().top() > row.stage.bottom())
        );
    }
    f.l.open(Screen::Game {
        host: id,
        app: HERO_APP as u32,
    });
    f.settle();
    let meshes = meshes_drawn(&f);
    assert!(meshes.iter().all(|(m, _)| m.texture_id != banner.id()));
    assert!(
        meshes
            .iter()
            .any(|(m, _)| m.texture_id == cover.id() && m.calc_bounds().width() < 110.0)
    );
}

fn host_art(f: &Frames, texture: egui::TextureId) -> bool {
    f.hosts.list[0]
        .art
        .values()
        .any(|art| matches!(art, Art::Ready(t) if t.id() == texture))
}

/// The demo with its hero's cover gone: the PC has no art for it.
fn demo_without_art(size: Vec2) -> Frames {
    let mut f = demo_frames(size);
    let pc = &mut f.hosts.list[0];
    Arc::make_mut(&mut pc.art).insert(HERO_APP, Art::Missing);
    Arc::make_mut(&mut pc.hero_art).remove(&HERO_APP);
    Arc::make_mut(&mut pc.ambient).remove(&HERO_APP);
    Arc::make_mut(&mut pc.ambient_glow).remove(&HERO_APP);
    f.settle();
    f
}

fn contrast(a: Color32, b: Color32) -> f32 {
    let (a, b) = (cards::tile_luminance(a), cards::tile_luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn on_an_ultrawide_the_stage_keeps_its_width_and_stands_in_the_middle() {
    let f = demo_frames(vec2(2560.0, 1080.0));
    let at = stage(&f);
    assert_eq!(
        at.stage.width(),
        design_tokens::LAYOUT_STAGE_MAX_WIDTH,
        "{at:?}"
    );
    assert!(
        (at.stage.center().x - 1280.0).abs() < 1.0,
        "centred: {at:?}"
    );
    let header = rect_of(&f, Id::unique("hero-cover"));
    assert!(at.stage.contains_rect(header));
    assert!(header.right() < rect_of(&f, Id::unique("hero-play")).left());
    assert_eq!(at.stage.height(), 244.0);
}

#[test]
fn home_has_one_primary_control_whatever_the_heros_state() {
    // Resume is primary. A separate menu keeps Quit away from an accidental press.
    let mut f = demo_frames(vec2(1280.0, 800.0));
    assert!(
        shows(&f, "Resume")
            && !shows(&f, "Quit game")
            && f.ctx.read_response(Id::unique("hero-options")).is_some(),
        "{:?}",
        f.drawn
    );
    assert_eq!(primary_controls(&f), 1, "running");
    f.l.settings.theme = Theme::Light;
    f.settle();
    assert_eq!(primary_controls(&f), 1, "by day");
    // Idle: Play and the star.
    let f = home_with_games(3);
    assert!(
        shows(&f, "Play") && f.ctx.read_response(Id::unique("hero-star")).is_some(),
        "{:?}",
        f.drawn
    );
    assert_eq!(primary_controls(&f), 1, "idle");
    // Something stops Play: Try again is the one quiet action, never a second amber one.
    let mut f = home_with_games(1);
    f.hosts.list[0].apps = Apps::Failed("The PC did not answer".into());
    f.l.refocus();
    f.settle();
    assert!(
        shows(&f, "Try again") && f.ctx.read_response(Id::unique("hero-star")).is_none(),
        "{:?}",
        f.drawn
    );
    assert!(primary_controls(&f) <= 1, "with a problem");
}

#[test]
fn the_second_action_is_try_again_then_options_then_the_star() {
    use hero_stage::{Second, second_action};
    assert_eq!(second_action(false, true, true, true), Second::Retry);
    assert_eq!(
        second_action(true, true, false, true),
        Second::Star,
        "away, Play is the way back"
    );
    assert_eq!(second_action(false, false, true, true), Second::Options);
    assert_eq!(second_action(false, false, false, true), Second::Star);
    assert_eq!(second_action(false, false, false, false), Second::None);
}

#[test]
fn play_has_the_focus_first_then_tab_walks_the_second_action_the_header_and_recent_shelf() {
    let mut f = demo_frames(vec2(1280.0, 800.0));
    f.l.input_source = crate::input_source::InputSource::Keyboard;
    f.settle();
    assert_eq!(focused(&f), Some(Id::unique("hero-play")), "Play first");
    f.press(Key::Tab);
    assert_eq!(
        focused(&f),
        Some(Id::unique("hero-options")),
        "then the one quiet action"
    );
    f.press(Key::Tab);
    assert_eq!(
        focused(&f),
        Some(Id::unique("hero-cover")),
        "then the hero header"
    );
    f.press(Key::Tab);
    let at = focused(&f)
        .and_then(|id| f.ctx.read_response(id))
        .expect("focus")
        .rect;
    assert!(
        at.top() > stage(&f).stage.bottom(),
        "then the leading Recently played shelf under the hero: {at:?}"
    );
}

#[test]
fn recently_played_flows_directly_beneath_the_hero_without_side_box() {
    let f = demo_frames(vec2(1280.0, 800.0));
    let at = stage(&f);
    assert!(shows(&f, "Recently played"), "{:?}", f.drawn);
    let head = f
        .placed
        .iter()
        .find(|(t, ..)| t == "Recently played")
        .expect("Recently played heading")
        .1;
    assert!(
        head.top() >= at.stage.bottom(),
        "Recently played sits cleanly below the hero stage: {head:?} vs {at:?}"
    );
    assert!(
        head.bottom() < 800.0,
        "Recently played heading is well above the fold"
    );
}

/// One game highlighted on Home and three more on the same PC. No artwork is required.
fn recent_games() -> (Frames, Id) {
    let mut f = home_with_games(4);
    let pc = &mut f.hosts.list[0];
    let id = Id::unique(("recent-card", pc.id, 1001_u32));
    pc.apps = Apps::Loaded(Arc::new((1000..1004).map(game).collect()));
    f.l.recents = (0..4)
        .map(|i| crate::config::Recent {
            host: pc.record.unique_id.clone(),
            install_id: format!("install-{i}"),
            app_id: 1000 + i,
            title: String::new(),
            at: 100 - u64::from(i),
        })
        .collect();
    f.settle();
    (f, id)
}

#[test]
fn recent_card_opens_the_game_or_plays_it_without_leaving_home() {
    let (mut f, id) = recent_games();
    let pc = f.hosts.list[0].id;
    let play = rect_of(&f, id.with("play"));
    let commands = f.click_at(play.center(), egui::PointerButton::Primary);
    assert_eq!(f.l.screen, Screen::Home);
    assert!(
        commands.iter().any(
            |c| matches!(c, Command::Launch { host, app: 1001, resume: false } if *host == pc)
        )
    );
    let cover = rect_of(&f, id).left_center() + vec2(36.0, 0.0);
    f.click_at(cover, egui::PointerButton::Primary);
    assert_eq!(
        f.l.screen,
        Screen::Game {
            host: pc,
            app: 1001
        }
    );
}

#[test]
fn recent_card_resumes_the_original_pc_even_with_the_same_game_on_two_pcs() {
    let mut f = home_with_games(1);
    let mut hosts = Hosts::without_discovery(
        vec![record("Desk", true, true), record("Den", true, false)],
        Arc::new(|| {}),
    );
    for (n, pc) in hosts.list.iter_mut().enumerate() {
        pc.reach = Reach::Online;
        pc.info = Some(answer(true, 1000));
        pc.native.library = f.hosts.list[0].native.library.clone();
        Arc::make_mut(pc.native.library.as_mut().unwrap()).games[0].running = true;
        pc.apps = Apps::Loaded(Arc::new(vec![game(1000)]));
        pc.record.unique_id = format!("pc-{n}");
    }
    f.hosts = hosts;
    f.settle();
    let second = f.hosts.list[1].id;
    let id = Id::unique(("recent-card", second, 1000_u32));
    let resume = rect_of(&f, id.with("play"));
    let commands = f.click_at(resume.center(), egui::PointerButton::Primary);
    assert!(commands.iter().any(
        |c| matches!(c, Command::Launch { host, app: 1000, resume: true } if *host == second)
    ));
}

#[test]
fn recent_card_play_waits_for_the_app_list_and_launches_once() {
    let (mut f, id) = recent_games();
    let pc = f.hosts.list[0].id;
    f.hosts.list[0].apps = Apps::NotLoaded;
    f.settle();
    let commands = f.click_at(
        rect_of(&f, id.with("play")).center(),
        egui::PointerButton::Primary,
    );
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, Command::LoadApps(host) if *host == pc))
    );
    assert!(f.l.playing_soon(pc, 1001));
    f.hosts.list[0].apps = Apps::Loaded(Arc::new(vec![nightjar_policy::http::App {
        uuid: "install-1".into(),
        ..game(42)
    }]));
    let commands = f.frame(Vec::new());
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, Command::Launch { host, app: 42, resume: false } if *host == pc))
    );
    assert!(
        !f.frame(Vec::new())
            .iter()
            .any(|c| matches!(c, Command::Launch { .. }))
    );
}

#[test]
fn opening_a_recent_games_offline_details_never_starts_it_on_reconnect() {
    let (mut f, id) = recent_games();
    let host = f.hosts.list[0].id;
    f.hosts.list[0].reach = Reach::Offline;
    f.settle();
    f.ctx.memory_mut(|m| m.request_focus(id.with("play")));
    f.settle();
    assert!(f.ctx.memory(|m| m.has_focus(id.with("play"))));
    f.hosts.list[0].reach = Reach::Online;
    let commands = f.press(Key::Enter);
    assert!(!commands.iter().any(|c| matches!(c, Command::Launch { .. })));
    let commands = f.press(Key::Enter);
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, Command::Launch { host: id, app: 1001, .. } if *id == host))
    );
}

#[test]
fn recent_card_keeps_long_names_clear_of_actions_and_opens_details_offline() {
    let (mut f, id) = recent_games();
    let pc = &mut f.hosts.list[0];
    let host = pc.id;
    pc.record.name = "Living room computer for the whole family".repeat(4);
    pc.reach = Reach::Offline;
    let library = Arc::make_mut(pc.native.library.as_mut().unwrap());
    library.games[1].title = "Space adventure with a very long title".repeat(4);
    f.size = vec2(960.0, 600.0);
    f.settle();
    let card = rect_of(&f, id);
    let action = rect_of(&f, id.with("play"));
    for prefix in ["Space adventure", "Living room", "Offline"] {
        let (_, text, _) = f
            .placed
            .iter()
            .find(|(t, r, _)| t.starts_with(prefix) && card.contains(r.center()))
            .unwrap_or_else(|| panic!("{prefix} on {card:?}: {:?}", f.drawn));
        assert!(
            card.contains_rect(*text) && text.right() < action.left(),
            "{prefix} at {text:?}"
        );
    }
    let commands = f.click_at(action.center(), egui::PointerButton::Primary);
    assert_eq!(f.l.screen, Screen::Game { host, app: 1001 });
    assert!(!commands.iter().any(|c| matches!(c, Command::Launch { .. })));
}

#[test]
fn recent_card_dots_and_secondary_click_open_the_same_menu() {
    let (mut f, id) = recent_games();
    for (point, button) in [
        (
            rect_of(&f, id.with("options")).center(),
            egui::PointerButton::Primary,
        ),
        (rect_of(&f, id).center(), egui::PointerButton::Secondary),
    ] {
        let commands = f.click_at(point, button);
        assert!(matches!(
            f.l.dialog,
            Dialog::GameMenu {
                game: GameTarget::Library { app: 1001, .. },
                ..
            }
        ));
        assert_eq!(f.l.screen, Screen::Home);
        assert!(!commands.iter().any(|c| matches!(c, Command::Launch { .. })));
        f.press(Key::Escape);
    }
}

#[test]
fn recent_card_is_reachable_by_pad_from_the_hero() {
    let (mut f, id) = recent_games();
    f.l.input_source = crate::input_source::InputSource::Pad(crate::glyphs::Style::Xbox);
    f.ctx
        .memory_mut(|m| m.request_focus(Id::unique("hero-play")));
    f.settle();
    pad_press(&mut f, Key::ArrowDown);
    assert_eq!(focused(&f), Some(id));
    pad_press(&mut f, Key::ArrowDown);
    assert_eq!(focused(&f), Some(id.with("play")));
    pad_press(&mut f, Key::ArrowRight);
    assert_eq!(focused(&f), Some(id.with("options")));
}

#[test]
fn store_heading_opens_just_its_games_and_back_restores_focus() {
    let mut f = store_mix();
    let id = Id::unique("heading:row:store:steam");
    let rect = rect_of(&f, id);
    assert!(rect.height() >= 48.0);
    f.ctx.memory_mut(|m| m.request_focus(id));
    f.settle();
    pad_press(&mut f, Key::Enter);
    assert_eq!(f.l.screen, Screen::AllGames);
    assert_eq!(
        f.l.library_filter,
        console::LibraryFilter::Store("steam".into())
    );
    pad_press(&mut f, Key::Escape);
    assert_eq!(f.l.screen, Screen::Home);
    assert_eq!(focused(&f), Some(id));
}

#[test]
fn recent_card_options_and_play_keep_the_normal_controller_and_replacement_checks() {
    let (mut f, id) = recent_games();
    f.hosts.list[0].info = Some(answer(true, 1000));
    f.l.input_source = crate::input_source::InputSource::Pad(crate::glyphs::Style::Xbox);
    f.ctx.memory_mut(|m| m.request_focus(id.with("play")));
    f.settle();
    f.press(Key::F2);
    assert!(matches!(
        f.l.dialog,
        Dialog::GameMenu {
            game: GameTarget::Library { app: 1001, .. },
            ..
        }
    ));
    f.press(Key::Escape);
    assert_eq!(focused(&f), Some(id.with("play")));
    let commands = f.press(Key::Enter);
    assert!(!commands.iter().any(|c| matches!(c, Command::Launch { .. })));
    assert!(matches!(
        f.l.dialog,
        Dialog::ConfirmQuit {
            start: Some((1001, _)),
            ..
        }
    ));
}

#[test]
fn recent_cards_keep_cover_and_controls_in_their_row_at_960_and_wrap_below_it() {
    let (mut f, id) = recent_games();
    for (width, wrapped) in [(1280.0, false), (960.0, false), (720.0, true)] {
        f.size = vec2(width, 800.0);
        f.settle();
        let first = rect_of(&f, id);
        let last = rect_of(
            &f,
            Id::unique(("recent-card", f.hosts.list[0].id, 1003_u32)),
        );
        assert_eq!(
            last.top() > first.bottom(),
            wrapped,
            "{width}: {first:?}, {last:?}"
        );
        let play = rect_of(&f, id.with("play"));
        let menu = rect_of(&f, id.with("options"));
        assert!(first.right() < play.left() && play.right() < menu.left());
        assert!(
            first.y_range().contains(play.center().y) && first.y_range().contains(menu.center().y)
        );
        assert!(play.width() >= 48.0 && menu.width() >= 48.0);
        assert!(last.right() < width);
    }
}

#[test]
fn nothing_on_the_stage_is_cut_off_at_960x600() {
    for language in [
        crate::config::Language::English,
        crate::config::Language::German,
    ] {
        let mut f = demo_frames(vec2(960.0, 600.0));
        f.l.settings.language = language;
        f.settle();
        f.settle();
        let what = format!("Home at 960x600 in {language:?}");
        let window = Rect::from_min_size(Pos2::ZERO, f.size);
        let at = stage(&f);
        let hero = Rect::from_min_max(
            pos2(0.0, at.stage.top()),
            pos2(window.right(), at.stage.bottom()),
        );
        let mut seen = 0;
        for (text, rect, clip) in f
            .placed
            .iter()
            .filter(|(t, r, _)| !t.trim().is_empty() && hero.contains(r.center()))
        {
            seen += 1;
            assert!(
                rect.left() >= clip.left() - 1.0 && rect.right() <= clip.right() + 1.0,
                "{what}: {text:?} runs past its clip: {rect:?} {clip:?}"
            );
            assert!(
                rect.left() >= at.stage.left() - 1.0 && rect.right() <= at.stage.right() + 1.0,
                "{what}: {text:?} leaves the stage: {rect:?} {at:?}"
            );
            assert!(
                rect.bottom() <= window.bottom(),
                "{what}: {text:?} under the window's foot: {rect:?}"
            );
        }
        assert!(
            seen >= 4,
            "{what}: title, facts, and buttons: {:?}",
            f.placed
        );
        for id in ["hero-play", "hero-options", "hero-cover"] {
            let rect = rect_of(&f, Id::unique(id));
            assert!(window.contains_rect(rect), "{what}: {id} {rect:?}");
        }
        let play = rect_of(&f, Id::unique("hero-play"));
        let end = rect_of(&f, Id::unique("hero-options"));
        assert!(
            play.right() < end.left()
                && end.right() <= at.stage.right()
                && at.header.right() < play.left(),
            "{what}: {play:?} {end:?} {at:?}"
        );
        assert!(
            at.stage.top() >= chrome::PAGE_TOP - 1.0,
            "{what}: under the chrome"
        );
    }
}

#[test]
fn a_game_without_art_keeps_its_title_and_actions_without_an_empty_photo() {
    let f = demo_frames(vec2(1280.0, 800.0));
    let expected = stage(&f);
    let f = demo_without_art(vec2(1280.0, 800.0));
    let placed = stage(&f);
    assert!(placed.stage.height() < expected.stage.height());
    assert!(
        placed
            .stage
            .contains_rect(rect_of(&f, Id::unique("hero-play")))
    );
    assert!(placed.header.right() < rect_of(&f, Id::unique("hero-play")).left());
    assert!(shows(&f, "Racing Game"), "its title: {:?}", f.drawn);
}

#[test]
fn with_no_games_home_is_the_dark_stage_and_one_line() {
    let line =
        "No games to show yet. They appear here once a PC that shares its game library is online.";
    let f = home_with_stores(&[]);
    assert!(hero_stage::placed(&f.ctx).is_none(), "no hero");
    assert!(shows(&f, line), "{:?}", f.drawn);
    assert_eq!(primary_controls(&f), 0, "nothing to play");
    let words = f
        .placed
        .iter()
        .find(|(t, ..)| t == line)
        .map(|p| p.1)
        .expect("the line");
    let way = f
        .placed
        .iter()
        .find(|(t, ..)| t == "Go to PCs")
        .map(|p| p.1)
        .expect("the way to games");
    let middle = f.size.x / 2.0;
    assert!(
        (words.center().x - middle).abs() < 2.0 && (way.center().x - middle).abs() < 2.0,
        "centred: {words:?} {way:?}"
    );
    assert!(
        words.bottom() + 12.0 <= way.top(),
        "the way under the line, apart: {words:?} {way:?}"
    );
    // The stage keeps the compact hero's height: the PCs' shelf starts under it, not under the button.
    let pcs = f
        .placed
        .iter()
        .filter(|(t, ..)| t == "PCs")
        .map(|p| p.1)
        .find(|r| r.top() > way.bottom())
        .expect("the PCs' shelf");
    assert!(
        pcs.top() >= chrome::PAGE_TOP + 156.0,
        "under the compact stage: {pcs:?}, the way {way:?}"
    );
    assert_eq!(
        f.drawn.iter().filter(|t| *t == line).count(),
        1,
        "said once: {:?}",
        f.drawn
    );
}

#[test]
fn compact_hero_puts_continue_and_first_shelf_above_the_fold_at_720p() {
    let f = demo_frames(vec2(1280.0, 720.0));
    let at = stage(&f);
    let foot = at.stage.bottom();
    assert!(
        foot <= 310.0,
        "compact hero finishes well above half of 720p: foot={foot} ({at:?})"
    );
    // At least one library shelf heading sits visibly above the 720p fold.
    let shelf = f
        .placed
        .iter()
        .filter(|(t, r, _)| r.top() > foot && r.bottom() < 720.0 && !t.trim().is_empty())
        .count();
    assert!(
        shelf > 0,
        "first library shelf sits above the 720p fold under foot={foot}"
    );
}

#[test]
fn the_compact_row_reads_on_every_surface() {
    for look in [Look::Night, Look::Day, Look::Oled, Look::HighContrast] {
        crate::theme::own_look(look);
        let minimum = if look == Look::HighContrast { 7.0 } else { 4.5 };
        for ink in [*ON_SURFACE, hero_stage::facts_ink()] {
            assert!(contrast(ink, *SURFACE) >= minimum, "{look:?} {ink:?}");
        }
    }
    crate::theme::own_look(Look::Day);
    assert_eq!(
        hero_stage::facts_ink(),
        *ON_SURFACE,
        "by day the facts take the full label colour"
    );
    crate::theme::own_look(Look::Night);
    assert_eq!(hero_stage::facts_ink(), *ON_SURFACE_VARIANT);
    crate::theme::own_palette();
}

/// Home's hero in each look and window, with art, without it, and with no games at all.
#[test]
#[ignore = "writes PNGs; set NIGHTJAR_SHOTS"]
fn hero_stage_screenshots() {
    const WINDOWS: [(&str, [f32; 2]); 4] = [
        ("1280x800", [1280.0, 800.0]),
        ("1920x1080", [1920.0, 1080.0]),
        ("2560x1080", [2560.0, 1080.0]),
        ("960x600", [960.0, 600.0]),
    ];
    const LOOKS: [(&str, Theme, bool); 4] = [
        ("night", Theme::Dark, false),
        ("day", Theme::Light, false),
        ("oled", Theme::Oled, false),
        ("high-contrast", Theme::Dark, true),
    ];
    let Some(dir) = std::env::var_os("NIGHTJAR_SHOTS").map(std::path::PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).expect("the folder for the screenshots");
    let only = std::env::var("NIGHTJAR_SHOTS_ONLY").unwrap_or_default();
    for (look_name, theme, high) in LOOKS {
        for (window_name, size) in WINDOWS {
            let want = |state: &str| {
                let name = format!("hero-{state}-{look_name}-{window_name}");
                only.is_empty() || only.split(',').any(|p| name.contains(p))
            };
            if !["art", "cover", "no-art", "no-games"].into_iter().any(want) {
                continue;
            }
            let size = Vec2::from(size);
            let mut empty = home_with_stores(&[]);
            empty.size = size;
            for (state, mut f) in [
                ("art", demo_frames(size)),
                ("no-art", demo_without_art(size)),
                ("no-games", empty),
            ] {
                if !want(state) {
                    continue;
                }
                f.l.settings.theme = theme;
                f.l.settings.high_contrast = high;
                // Past every fade and spring: what the page looks like at rest.
                for _ in 0..6 {
                    f.settle();
                }
                f.shoot(&dir, &format!("hero-{state}-{look_name}-{window_name}"));
            }
        }
    }
}
