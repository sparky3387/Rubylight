//! The compact Home row for a running, recently played or installed game.

#[cfg(test)]
use egui::Rangef;

use super::chrome::{capsule_width, play_button, play_width};
use super::design_tokens as t;
use super::home::HomeData;
use super::pcs::PcAction;
use super::*;

const HERO_PLAY_H: f32 = 48.0;
const BUTTON_GAP: f32 = 14.0;
const SPLIT_AT: f32 = 640.0;
const COPY_GAP: f32 = 26.0;

/// Match the destination's aspect exactly. Place the visible strip below the
/// centre of a portrait cover to keep its title out of the landscape crop.
pub(super) fn landscape_uv(art: Vec2, size: Vec2) -> Rect {
    let uv = cover_uv(art, size);
    uv.translate(vec2(0.0, (1.0 - uv.height()) * 0.13))
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) struct Placed {
    pub stage: Rect,
    pub header: Rect,
    pub words: Rangef,
}

/// Keep destructive commands in Options, clear of Resume. A failed list read
/// gives the same slot to Try again, and an idle game can be starred directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Second {
    Retry,
    Options,
    Star,
    None,
}

pub(in crate::ui) fn second_action(away: bool, problem: bool, ends: bool, star: bool) -> Second {
    if !away && problem {
        Second::Retry
    } else if ends {
        Second::Options
    } else if star {
        Second::Star
    } else {
        Second::None
    }
}

pub(in crate::ui) fn facts_ink() -> Color32 {
    if look() == Look::Day {
        *ON_SURFACE
    } else {
        *ON_SURFACE_VARIANT
    }
}

/// Formats a positive play time in minutes concisely using existing localized units ("45 min", "2.5 h", "42 h").
pub(in crate::ui) fn format_playtime(minutes: u64) -> Option<String> {
    if minutes == 0 {
        return None;
    }
    if minutes < 60 {
        return Some(trf("{} min", &[&minutes.to_string()]));
    }
    let hours = if minutes >= 600 || minutes.is_multiple_of(60) {
        ((minutes + 30) / 60).to_string()
    } else {
        let rounded = ((minutes as f64 / 60.0) * 10.0).round() / 10.0;
        if (rounded - rounded.round()).abs() < 0.05 {
            (rounded.round() as u64).to_string()
        } else {
            format!("{rounded:.1}")
        }
    };
    Some(trf("{} h", &[&hours]))
}

/// Compact metadata under the hero title: PC name, cached genres (up to two), play time, and recency.
fn played_line(
    entry: Option<&console::Entry>,
    sources: &[Source<'_>],
    recents: &[crate::config::Recent],
    game: Option<&rubylight_native_api::library::Game>,
    source: Option<&Source<'_>>,
    hosts: &crate::hosts_model::Hosts,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(game) = game {
        let store_ref = game
            .store
            .as_ref()
            .map(|s| (s.source.as_str(), s.id.as_str()));
        let looked_up = crate::hosts::game_of(&game.title, game.game_id.as_deref(), store_ref);
        let facts_key = nightjar_policy::game_info::names::key(&looked_up.name, looked_up.steam);
        if let Some(facts) = hosts.facts(&facts_key) {
            if let Some(year) = facts.release_year {
                parts.push(year.to_string());
            }
            for genre in facts.genres.iter().take(2).filter(|g| !g.is_empty()) {
                parts.push(genre.clone());
            }
        }
        let minutes = source
            .and_then(|s| s.playtime_minutes)
            .and_then(|m| m.get(&game.install_id).copied())
            .filter(|&m| m > 0)
            .or_else(|| {
                entry.and_then(|e| {
                    e.copies
                        .iter()
                        .filter_map(|c| {
                            sources
                                .iter()
                                .find(|s| s.id == c.host)
                                .and_then(|s| s.playtime_minutes)
                                .and_then(|m| m.get(&c.install_id).copied())
                        })
                        .max()
                })
            });
        if let Some(text) = minutes.and_then(format_playtime) {
            parts.push(text);
        }
    }
    if parts.is_empty() {
        let played = entry
            .map(|e| {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                console::list_line(e, console::last_played(e, sources, recents), now)
            })
            .unwrap_or_default();
        if !played.is_empty() {
            parts.push(played);
        }
    }
    parts.join(" · ")
}

fn live_running(host: Option<&Host>, state: Option<&PlayState>) -> bool {
    let Some((host, state)) = host.zip(state) else {
        return false;
    };
    if host.reach != Reach::Online || !host.paired() || state.detail.state == GameState::Suspended {
        return false;
    }
    // A cached library may still carry a running flag. Only the live
    // library/session or a matching current app earns the bookmark.
    let matched = state
        .classic
        .as_ref()
        .is_some_and(|app| library::is_running_entry(host, app));
    matched
        || (state.detail.state == GameState::Running
            && host.native.error.is_none()
            && (host.native.library_live
                || host.native.session.as_ref().is_some_and(|s| s.game_running)))
}

/// A non-interactive marker over artwork. The actual state is also in the spoken label.
fn running_bookmark(shapes: &mut Vec<egui::Shape>, photo: Rect, phone: bool) {
    use egui::Shape;
    let w = if phone { 34.0 } else { 38.0 };
    let flag = Rect::from_min_size(
        pos2(photo.right() - w - 20.0, photo.top()),
        vec2(w, w * 1.18),
    );
    let end = flag.bottom() + 8.0;
    let fill = crate::theme::obsidian_ruby::RUBY_FILL;
    // Crisp dark edge behind the ruby ribbon so it stays sharp against warm sunset artwork.
    let edge = Color32::from_black_alpha(150);
    let outline_flag = Rect::from_min_max(
        pos2(flag.left() - 1.5, flag.top()),
        pos2(flag.right() + 1.5, flag.bottom() + 1.0),
    );
    shapes.push(Shape::rect_filled(outline_flag, 0.0, edge));
    for (x, dx) in [(flag.left(), -1.5), (flag.right(), 1.5)] {
        shapes.push(Shape::convex_polygon(
            vec![
                pos2(x + dx, flag.bottom()),
                pos2(x + dx, end + 1.5),
                flag.center_bottom() + vec2(0.0, 1.5),
            ],
            edge,
            Stroke::NONE,
        ));
    }
    shapes.push(Shape::rect_filled(flag, 0.0, fill));
    for x in [flag.left(), flag.right()] {
        shapes.push(Shape::convex_polygon(
            vec![pos2(x, flag.bottom()), pos2(x, end), flag.center_bottom()],
            fill,
            Stroke::NONE,
        ));
    }
    let display = Rect::from_center_size(flag.center() - vec2(3.0, 2.0), vec2(16.0, 12.0));
    for r in [display, display.translate(vec2(6.0, 4.0))] {
        shapes.push(Shape::rect_filled(r, 2.0, fill));
        shapes.push(Shape::rect_stroke(
            r,
            2.0,
            Stroke::new(1.5, Color32::WHITE),
            StrokeKind::Inside,
        ));
    }
}

fn line(ui: &Ui, at: Pos2, width: f32, text: &str, font: egui::FontId, ink: Color32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, ink);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(1.0));
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(at, galley, ink);
}

impl Launcher {
    /// The picture opens details, Play starts the game. Both keep their own focus
    /// target and menu. Without artwork the title remains the details target.
    pub(super) fn hero_stage(
        &mut self,
        ui: &mut Ui,
        view: &View<'_>,
        sources: &[Source<'_>],
        home: &HomeData,
        first: &mut bool,
        commands: &mut Vec<Command>,
    ) {
        let Some(hero) = &home.hero else {
            if home.library.shown().is_empty() && !library_loading(view) {
                self.empty_stage(ui, view, commands);
            }
            return;
        };
        let entry = home.library.shown_entry_for(hero.host, hero.app);
        let page = ui.available_rect_before_wrap();
        let width = page.width().min(t::LAYOUT_STAGE_MAX_WIDTH);
        let source = sources.iter().find(|s| s.id == hero.host);
        let game = source
            .and_then(|s| s.library)
            .and_then(|l| l.games.iter().find(|g| g.app_id == hero.app));
        let host = view.hosts.get(hero.host);
        let played = played_line(entry, sources, &self.recents, game, source, view.hosts);
        let state = host
            .zip(source)
            .zip(game)
            .map(|((h, s), g)| self.play_state(h, s, g));
        let problem = host
            .zip(state.as_ref())
            .and_then(|(h, state)| state.list_problem(h));
        let has_cover = game.is_some_and(|g| g.artwork.cover.is_some());
        let art = shown_cover_art(view, hero.host, hero.app, has_cover);
        let wants_art = self.settings.home_artwork && has_cover;
        let mut illustrated =
            wants_art && matches!(art, Some(Art::Ready(_) | Art::Loading | Art::Dropped));
        let origin = pos2(page.center().x - width / 2.0, page.top());
        let stacked = width < SPLIT_AT;
        let screen = ui.ctx().content_rect();
        let full_bleed = stacked && safe_area::duo(ui.ctx()).is_none() && !self.tv;
        let shot_w = if full_bleed {
            screen.width()
        } else if stacked {
            width
        } else {
            (width * 0.51).round().min(720.0)
        };
        let shot_h = if stacked {
            (shot_w * 0.475).clamp(128.0, 218.0)
        } else {
            (shot_w * 0.36).clamp(176.0, 244.0)
        };
        let shot_at = if full_bleed {
            pos2(screen.left(), origin.y - 12.0)
        } else {
            origin
        };
        let mut shot = Rect::from_min_size(shot_at, vec2(shot_w, shot_h));
        let left = if illustrated && !stacked {
            shot.right() + COPY_GAP
        } else {
            origin.x
        };
        let room = origin.x + width - left;
        let title_size = if stacked {
            (width * 0.1).clamp(28.0, 36.0)
        } else {
            (width * 0.035).clamp(30.0, 42.0)
        };
        let status_top = title_size * 1.16 + 5.0;
        let facts_top = status_top + 24.0;
        let copy_h = if stacked {
            status_top + 19.0
        } else {
            facts_top + 19.0
        };
        let warning = problem.as_ref().map(|why| {
            ui.painter().layout(
                why.clone(),
                regular(t::TYPE_SUB_SIZE),
                *ERROR,
                room.max(1.0),
            )
        });
        let warning_h = warning.as_ref().map_or(0.0, |w| w.size().y + space::S);
        let buttons_top = copy_h + warning_h + if stacked { 20.0 } else { space::L };
        let content_h = buttons_top + HERO_PLAY_H;
        // Measure the Duo hinge in the scrolling page so the crop stays fixed
        // while scrolling and accounts for any notices above this game.
        let fold = safe_area::duo_fold_across(ui.ctx())
            .map(|fold| fold.translate(vec2(0.0, ui.max_rect().top() - screen.top())));
        let mut top = origin.y;
        if stacked && let Some(fold) = fold {
            // Reserve the title, any warning, and full-size controls first.
            // A very shallow pane can show the title alone as the details target.
            let room = fold.top() - space::S - origin.y - content_h;
            shot.set_height(shot_h.min((room - space::L).max(0.0)));
            illustrated &= shot.height() >= t::SIZE_TOUCH_MIN + space::S;
            if room < 0.0 {
                top = top.max(fold.bottom() + space::S);
            }
        }
        if illustrated {
            top = if stacked {
                shot.bottom() + space::L
            } else {
                origin.y + ((shot_h - content_h) * 0.5).max(0.0)
            };
        }
        let mut words = Rect::from_min_size(pos2(left, top), vec2(room, copy_h));
        let mut bottom = words.bottom();
        if let (Some(host), Some(source), Some(game), Some(state)) =
            (host, source, game, state.as_ref())
        {
            let beside = !illustrated && !stacked && warning.is_none();
            let inner = if beside {
                words
            } else {
                Rect::from_min_size(pos2(left, top + buttons_top), vec2(room, HERO_PLAY_H))
            };
            let actions = self.hero_actions(
                ui,
                host,
                source,
                game,
                state,
                problem.is_some(),
                inner,
                beside,
                first,
                commands,
            );
            if beside && actions.top() < words.bottom() {
                words.max.x = actions.left() - BUTTON_GAP;
            }
            bottom = bottom.max(actions.bottom());
        }
        if let Some(warning) = warning {
            ui.painter()
                .galley(words.left_bottom() + vec2(0.0, space::S), warning, *ERROR);
        }
        if illustrated {
            bottom = bottom.max(shot.bottom());
        }
        let stage = Rect::from_min_max(origin, pos2(origin.x + width, bottom));
        let _ = ui.allocate_exact_size(stage.size(), Sense::hover());
        let running = live_running(host, state.as_ref());
        if illustrated {
            let mut shapes = Vec::new();
            let radius = if full_bleed { 0.0 } else { t::RADIUS_PANEL };
            if let Some(Art::Ready(texture)) = art {
                crate::hosts::cover_used(ui.ctx(), texture);
                if crate::ambient::is_app_cover(ui.ctx(), texture) {
                    pcs::paint_app_cover(
                        &mut shapes,
                        ui.ctx(),
                        shot,
                        radius,
                        texture,
                        Color32::WHITE,
                    );
                } else {
                    glass::image(
                        &mut shapes,
                        ui.ctx(),
                        shot,
                        radius,
                        texture.id(),
                        landscape_uv(texture.size_vec2(), shot.size()),
                        Color32::WHITE,
                    );
                }
            } else {
                glass::solid(
                    &mut shapes,
                    ui.ctx(),
                    shot,
                    radius,
                    shade::COVER_PLACEHOLDER.get(),
                );
                shapes.extend(icons::shapes(
                    Icon::Gamepad,
                    Rect::from_center_size(shot.center(), Vec2::splat(28.0)),
                    *ON_SURFACE_VARIANT,
                ));
            }
            if !full_bleed {
                glass::cover_finish(&mut shapes, ui.ctx(), shot, radius, 1.0);
            }
            if running {
                running_bookmark(&mut shapes, shot, full_bleed);
            }
            ui.painter().extend(shapes);
        }
        let status = match state.as_ref().map(|s| s.detail.state) {
            _ if running => tr("Running").to_owned(),
            Some(GameState::Suspended)
                if host.is_some_and(|h| h.reach == Reach::Online && h.paired()) =>
            {
                tr("Suspended").to_owned()
            }
            _ => host.map_or_else(String::new, |h| host_status(h).0),
        };
        let status_line = match host {
            Some(h) => format!("{} · {status}", h.display_name()),
            None => status,
        };
        let store = game
            .and_then(|g| g.store.as_ref())
            .map(|s| console::store_name(&s.source, &s.name))
            .unwrap_or_default();
        let facts = if store.is_empty() || played.starts_with(&store) {
            played
        } else if played.is_empty() {
            store
        } else {
            format!("{store} · {played}")
        };
        line(
            ui,
            words.min,
            words.width(),
            &hero.title,
            bold(title_size),
            *ON_SURFACE,
        );
        let status_indent = if running {
            let dot_y = words.min.y + status_top + 9.5;
            ui.painter()
                .circle_filled(pos2(words.min.x + 4.0, dot_y), 3.75, *OK);
            14.0
        } else {
            0.0
        };
        line(
            ui,
            words.min + vec2(status_indent, status_top),
            (words.width() - status_indent).max(1.0),
            &status_line,
            regular(16.0),
            *ON_SURFACE_VARIANT,
        );
        if !stacked {
            line(
                ui,
                words.min + vec2(0.0, facts_top),
                words.width(),
                &facts,
                regular(t::TYPE_SUB_SIZE),
                facts_ink(),
            );
        }
        let detail_rect = if illustrated { shot } else { words };
        // Clicking the hero title/header opens Game Detail; right-click opens its context menu.
        // Tab walks Play -> second action -> hero header (`hero-cover`) -> leading shelf.
        let mut detail = ui.interact(detail_rect, Id::unique("hero-cover"), Sense::click());
        if illustrated {
            // The title shares the picture's action without introducing another tab stop.
            detail = detail.union(ui.interact(words, Id::unique("hero-title"), Sense::CLICK));
        }
        let detail = detail.on_hover_cursor(egui::CursorIcon::PointingHand);
        detail.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Button,
                true,
                format!("{}, {status_line}", hero.title),
            )
        });
        if detail.has_focus() {
            let mut out = Vec::new();
            let ring = if full_bleed {
                detail_rect.shrink(8.0)
            } else {
                detail_rect
            };
            glass::focus(&mut out, ui.ctx(), ring, t::RADIUS_PANEL, false);
            ui.painter().extend(out);
        }
        self.focus_item(&detail, "hero-cover", false);
        if detail.clicked() {
            self.open(Screen::Game {
                host: hero.host,
                app: hero.app,
            });
        }
        if let Some(anchor) = menu_request(ui, &detail, None) {
            let target = GameTarget::Library {
                app: hero.app,
                favourite: false,
            };
            self.open_menu(
                Dialog::GameMenu {
                    host: hero.host,
                    game: target,
                },
                anchor,
                "hero-cover".into(),
            );
        }
        if wants_art {
            request_cover(ui, view, hero.host, hero.app, &detail, commands);
        }
        #[cfg(test)]
        ui.ctx().data_mut(|d| {
            d.insert_temp(
                placed_id(),
                Placed {
                    stage,
                    header: detail_rect,
                    words: words.x_range(),
                },
            )
        });
        if let Some(fold) = fold {
            ui.add_space((fold.bottom() + space::S - stage.bottom()).max(0.0));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn hero_actions(
        &mut self,
        ui: &mut Ui,
        host: &Host,
        source: &Source<'_>,
        game: &rubylight_native_api::library::Game,
        state: &PlayState,
        problem: bool,
        inner: Rect,
        beside: bool,
        first: &mut bool,
        commands: &mut Vec<Command>,
    ) -> Rect {
        // Play starts from the PC's app list: read it while the player is here, not on the press.
        if state.detail.can_start && matches!(host.apps, Apps::NotLoaded) {
            commands.push(Command::LoadApps(host.id));
        }
        let away = host.reach == Reach::Offline || (host.reach == Reach::Online && !host.paired());
        let (label, icon, enabled, working, away_action) = if away {
            let action = self.pc_action(host);
            let icon = match action {
                PcAction::Pair => Icon::Lock,
                other => other.icon().unwrap_or(Icon::Refresh),
            };
            let checking = action.checking(host);
            let words = if checking {
                tr("Checking…")
            } else {
                action.words()
            };
            (words, icon, !checking, checking, Some(action))
        } else {
            let label = if state.resumes {
                tr("Resume")
            } else {
                tr("Play")
            };
            (
                label,
                Icon::Play,
                state.could_play(host),
                self.playing_soon(host.id, game.app_id),
                None,
            )
        };
        let star = console::favourite_of(source, game);
        let second = second_action(
            away,
            problem,
            state.detail.end != EndAction::None,
            star.is_some(),
        );
        let second_w = match second {
            Second::Retry => capsule_width(ui, tr("Try again")),
            Second::Options | Second::Star => HERO_PLAY_H,
            Second::None => 0.0,
        };
        let spare = inner.width() - second_w - BUTTON_GAP;
        let normal = play_width(ui, label);
        let play_w = if !beside && spare >= normal {
            spare.min(if inner.width() < 500.0 { 350.0 } else { 246.0 })
        } else {
            normal.min(inner.width())
        };
        let total = play_w
            + if second_w > 0.0 {
                BUTTON_GAP + second_w
            } else {
                0.0
            };
        let fits_beside = beside && inner.width() >= total + 194.0;
        let left = if fits_beside {
            inner.right() - total
        } else {
            inner.left()
        };
        let buttons_y = if beside && !fits_beside {
            inner.bottom() + BUTTON_GAP
        } else {
            inner.center().y - HERO_PLAY_H / 2.0
        };
        let play_rect = Rect::from_min_size(pos2(left, buttons_y), vec2(play_w, HERO_PLAY_H));
        let play = play_button(
            ui,
            play_rect,
            Id::unique("hero-play"),
            icon,
            label,
            enabled,
            working,
        );
        let play_first = *first && enabled;
        if play_first {
            *first = false;
        }
        self.focus_item(&play, "hero-play", play_first);
        if game_action_clicked(&play, host, game, label, working) {
            match away_action {
                Some(action) => commands.push(action.command(host.id)),
                None => self.press_play(host, game, state, commands),
            }
        }
        let target = GameTarget::Library {
            app: game.app_id,
            favourite: false,
        };
        if away_action.is_none() {
            let go = if state.resumes {
                en("Resume")
            } else {
                en("Play")
            };
            if let Some(anchor) = menu_request_going(ui, &play, None, go) {
                self.open_menu(
                    Dialog::GameMenu {
                        host: host.id,
                        game: target,
                    },
                    anchor,
                    "hero-play".into(),
                );
            }
        }
        let next = if total > inner.width() {
            pos2(left, play_rect.bottom() + BUTTON_GAP)
        } else {
            pos2(play_rect.right() + BUTTON_GAP, buttons_y)
        };
        let mut row_end = play_rect.right();
        match second {
            Second::Retry => {
                let rect =
                    Rect::from_min_size(next, vec2(second_w.min(inner.width()), HERO_PLAY_H));
                row_end = rect.right();
                self.list_retry(
                    ui,
                    rect,
                    "hero-retry",
                    std::mem::take(first),
                    host.id,
                    commands,
                );
            }
            Second::Options => {
                let rect = Rect::from_min_size(next, Vec2::splat(HERO_PLAY_H));
                row_end = rect.right();
                let options = quiet_icon(
                    ui,
                    rect,
                    Id::unique("hero-options"),
                    Icon::Dots,
                    tr("Options"),
                    true,
                );
                self.focus_item(&options, "hero-options", std::mem::take(first));
                let requested = menu_request_going(ui, &options, None, en("Options"));
                if let Some(anchor) =
                    requested.or_else(|| options.clicked().then_some(Anchor::Below(rect)))
                {
                    self.open_menu(
                        Dialog::GameMenu {
                            host: host.id,
                            game: target,
                        },
                        anchor,
                        "hero-options".into(),
                    );
                }
            }
            Second::Star => {
                let starred = console::is_starred(source, game, &self.favourites);
                let (said, going) = if starred {
                    (tr("Remove from favourites"), en("Remove from favourites"))
                } else {
                    (tr("Add to favourites"), en("Add to favourites"))
                };
                let glyph = if starred { Icon::StarOn } else { Icon::Star };
                let rect = Rect::from_min_size(next, Vec2::splat(HERO_PLAY_H));
                row_end = rect.right();
                let r = quiet_icon(ui, rect, Id::unique("hero-star"), glyph, said, true);
                let star_first = std::mem::take(first);
                self.focus_item(&r, "hero-star", star_first);
                if let Some(anchor) = menu_request_going(ui, &r, None, going) {
                    self.open_menu(
                        Dialog::GameMenu {
                            host: host.id,
                            game: target,
                        },
                        anchor,
                        "hero-star".into(),
                    );
                }
                if r.clicked()
                    && let Some(star) = star
                {
                    commands.push(Command::ToggleFavourite(star));
                }
            }
            Second::None => {}
        }
        // Where the button hints go on a TV while focus is on these buttons: beside them
        // (`buttons_row`); with focus further down the page they stay with what has it.
        let on_hero = ui.ctx().memory(|m| m.focused()).is_some_and(|id| {
            ["hero-play", "hero-star", "hero-options", "hero-retry"]
                .into_iter()
                .any(|name| id == Id::unique(name))
        });
        if on_hero {
            let pass = ui.ctx().cumulative_pass_nr();
            let row = Rect::from_min_max(play_rect.min, pos2(row_end, play_rect.bottom()));
            ui.ctx()
                .data_mut(|d| d.insert_temp(buttons_row_id(), (pass, row)));
        }

        let foot = if second == Second::None {
            play_rect.bottom()
        } else {
            next.y + HERO_PLAY_H
        };
        Rect::from_min_max(play_rect.min, pos2(row_end.max(play_rect.right()), foot))
    }

    /// No games at all: the dark stage and one line, with the way to games under it.
    fn empty_stage(&mut self, ui: &mut Ui, view: &View<'_>, commands: &mut Vec<Command>) {
        let page = ui.available_rect_before_wrap();
        let stage_w = page.width().min(t::LAYOUT_STAGE_MAX_WIDTH);
        let height = 152.0;
        let (block, _) = ui.allocate_exact_size(vec2(page.width(), height), Sense::hover());
        let ink = *ON_SURFACE_VARIANT;
        let words = tr(
            "No games to show yet. They appear here once a PC that shares its game library is online.",
        );
        let mut job = egui::text::LayoutJob::simple(
            words.to_owned(),
            regular(t::TYPE_HEADLINE_SIZE),
            ink,
            stage_w.min(t::LAYOUT_SETTINGS_MAX_WIDTH),
        );
        job.halign = Align::Center;
        let line = ui.painter().layout_job(job);
        let line_h = line.size().y;
        let top =
            block.top() + ((height - line_h - 2.0 * space::S - CONTROL_HEIGHT) * 0.45).max(0.0);
        ui.painter().galley(pos2(block.center().x, top), line, ink);
        let way = Rect::from_min_max(
            pos2(block.left(), top + line_h + space::S),
            block.right_bottom(),
        );
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(way)
                .layout(Layout::top_down(Align::Center)),
            |ui| self.empty_library_way(ui, view, commands),
        );
        let rest = block.bottom() - ui.cursor().top();
        if rest > 0.0 {
            ui.add_space(rest);
        }
    }
}

fn buttons_row_id() -> Id {
    Id::unique("hero-buttons-row")
}

/// The hero's row of buttons, where this pass drew one: the design's TV Home names its buttons
/// beside them ("Select Play · Hold Select Favourite") and not in a corner over the shelves.
pub(in crate::ui) fn buttons_row(ctx: &egui::Context) -> Option<Rect> {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<(u64, Rect)>(buttons_row_id()))
        .filter(|row| row.0 == pass)
        .map(|row| row.1)
}

#[cfg(test)]
fn placed_id() -> Id {
    Id::unique("hero-stage-placed")
}

/// Where the last frame placed the stage, for a test.
#[cfg(test)]
pub(in crate::ui) fn placed(ctx: &egui::Context) -> Option<Placed> {
    ctx.data(|d| d.get_temp(placed_id()))
}

#[cfg(test)]
mod playtime_tests {
    use super::format_playtime;

    #[test]
    fn format_playtime_covers_minutes_tenths_and_whole_hours() {
        assert_eq!(format_playtime(0), None);
        assert_eq!(format_playtime(45).as_deref(), Some("45 min"));
        assert_eq!(format_playtime(60).as_deref(), Some("1 h"));
        assert_eq!(format_playtime(90).as_deref(), Some("1.5 h"));
        assert_eq!(format_playtime(150).as_deref(), Some("2.5 h"));
        assert_eq!(format_playtime(600).as_deref(), Some("10 h"));
        assert_eq!(format_playtime(2520).as_deref(), Some("42 h"));
    }
}
