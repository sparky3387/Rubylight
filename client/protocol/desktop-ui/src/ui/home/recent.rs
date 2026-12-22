//! Recently played on Home. Keep the whole cover and the game's own PC together, with
//! separate targets for opening its page, starting it and opening its menu.

use super::*;

const HEIGHT: f32 = 88.0;
const ACTION: f32 = 48.0;
const INSET: f32 = 8.0;
/// The widest a card gets on a wide window.
pub(super) const WIDEST: f32 = 500.0;

pub(super) fn gap(width: f32) -> f32 {
    if width < 550.0 { space::M } else { CARD_GAP }
}

pub(super) struct RecentCard<'a> {
    pub key: String,
    pub host: u64,
    pub app: u32,
    pub title: &'a str,
    pub entry: Option<&'a console::Entry>,
    pub playing: Option<console::Playing>,
}

/// Fit three at 960 px. Balance two rows when a fourth column would leave one game alone.
pub(super) fn card_width(width: f32, count: usize, widest: f32) -> f32 {
    // At phone widths use a square crop above a pair of full touch targets.
    if width < 550.0 {
        let gap = gap(width);
        let fit = ((width + gap) / (2.0 * ACTION + gap))
            .floor()
            .clamp(1.0, 3.0);
        return ((width + gap) / fit - gap).floor().min(180.0);
    }
    let fit = ((width + CARD_GAP) / (280.0 + CARD_GAP)).floor().max(1.0) as usize;
    let rows = count.div_ceil(fit);
    let columns = count.div_ceil(rows) as f32;
    ((width + CARD_GAP) / columns - CARD_GAP)
        .floor()
        .min(widest)
}

impl Launcher {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn recent_card(
        &mut self,
        ui: &mut Ui,
        view: &View<'_>,
        source: &Source<'_>,
        item: &RecentCard<'_>,
        width: f32,
        first: bool,
        commands: &mut Vec<Command>,
    ) {
        let Some(host) = view.hosts.get(item.host) else {
            return;
        };
        let id = Id::unique(("recent-card", item.host, item.app));
        let small = width < 240.0;
        let height = if small { width + 32.0 + ACTION } else { HEIGHT };
        let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        let dot_at = if small {
            rect.right_bottom() - Vec2::splat(ACTION)
        } else {
            pos2(rect.right() - ACTION, rect.center().y - ACTION / 2.0)
        };
        let dots_rect = Rect::from_min_size(dot_at, Vec2::splat(ACTION));
        let button_rect = Rect::from_min_size(
            pos2(
                if small {
                    rect.left()
                } else {
                    dots_rect.left() - ACTION - 4.0
                },
                dot_at.y,
            ),
            Vec2::splat(ACTION),
        );
        let body = if small {
            rect.with_max_y(button_rect.top() - 3.0)
        } else {
            rect.with_max_x(button_rect.left() - 5.0)
        };
        let card = ui
            .interact(body, id, Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let reveal = |r: &Response| {
            r.clone()
                .with_new_rect(rect.with_max_y(rect.bottom() + 72.0))
        };
        if let Some(entry) = item.entry {
            self.focus_card(&reveal(&card), &item.key, &entry.key, first);
        } else {
            self.focus_item(&reveal(&card), &item.key, first);
        }
        let copy = item.entry.and_then(|e| {
            e.copies
                .iter()
                .find(|c| c.host == item.host && c.app_id == item.app)
        });
        let has_cover = copy.is_some_and(|c| c.has_cover);
        let art = shown_cover_art(view, item.host, item.app, has_cover);
        let playing = item.playing.is_some();
        let fact = match item.playing {
            Some(console::Playing::Running) => Some(tr("Running").to_owned()),
            Some(console::Playing::Suspended) => Some(tr("Suspended").to_owned()),
            None if !source.online => Some(tr("Offline").to_owned()),
            None => copy
                .and_then(|c| c.playtime_minutes)
                .and_then(hero_stage::format_playtime),
        };
        let line = fact.as_ref().map_or_else(
            || source.name.to_owned(),
            |f| format!("{} · {f}", source.name),
        );
        let said = format!("{}, {line}", item.title);
        let same_pc = source.online
            && self
                .hero
                .as_ref()
                .is_some_and(|hero| hero.host == source.id);
        let line = if same_pc {
            fact.clone().unwrap_or_default()
        } else {
            line
        };
        card.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &said));
        let image = if small {
            Rect::from_min_size(rect.min, Vec2::splat(width))
        } else {
            let h = HEIGHT - INSET * 2.0;
            Rect::from_min_size(rect.min + vec2(INSET, INSET), Vec2::splat(h))
        };
        if ui.is_rect_visible(rect.expand(8.0)) {
            let painter = ui.painter_at(rect.expand(8.0));
            if !small {
                let mut bg = Vec::new();
                glass::group(
                    &mut bg,
                    ui.ctx(),
                    rect,
                    f32::from(radius::PANEL),
                    rows_fill(),
                );
                lift_shapes(
                    &mut bg,
                    ui.ctx(),
                    rect,
                    f32::from(radius::PANEL),
                    card.hovered(),
                    card.is_pointer_button_down_on(),
                );
                painter.extend(bg);
            } else if card.hovered() {
                painter.rect_filled(body.expand(3.0), radius::PANEL, *SURFACE);
            }
            if matches!(art, None | Some(Art::Missing)) {
                // This card already has a title. Use the same quiet tile as
                // the library without typesetting a second copy in miniature.
                let mut shapes = Vec::new();
                cards::cover_shapes_with_title(
                    ui,
                    &mut shapes,
                    image,
                    image.width(),
                    t::RADIUS_COVER,
                    id,
                    item.title,
                    art,
                    1.0,
                    false,
                );
                let glyph = Rect::from_center_size(
                    image.center(),
                    Vec2::splat(image.width().min(112.0) * 0.36),
                );
                shapes.extend(icons::shapes(Icon::Gamepad, glyph, Color32::WHITE));
                if playing {
                    cards::running_dot(&mut shapes, image);
                }
                painter.extend(shapes);
            } else if let Some(Art::Ready(texture)) = art.filter(|_| !playing) {
                crate::hosts::cover_used(ui.ctx(), texture);
                let mut shapes = Vec::new();
                // Portrait covers often carry their title across the very top.
                // Leave that line out of the square and use the label below.
                let uv = cover_uv(texture.size_vec2(), image.size());
                let uv = if crate::ambient::is_app_cover(ui.ctx(), texture) {
                    uv
                } else {
                    uv.translate(vec2(0.0, (1.0 - uv.height()) * 0.28))
                };
                glass::image(
                    &mut shapes,
                    ui.ctx(),
                    image,
                    t::RADIUS_COVER,
                    texture.id(),
                    uv,
                    Color32::WHITE,
                );
                glass::cover_finish(&mut shapes, ui.ctx(), image, t::RADIUS_COVER, 1.0);
                painter.extend(shapes);
            } else {
                paint_cover(
                    ui,
                    image,
                    Id::unique(("cover-in", item.host, item.app)),
                    item.title,
                    art,
                    playing,
                );
            }
            if has_cover {
                request_cover(ui, view, item.host, item.app, &card, commands);
            }
            let words = if small {
                body.with_min_y(image.bottom())
            } else {
                body.with_min_x(image.right() + space::M)
            };
            let words = words.expand2(vec2(CARD_PAD, 0.0));
            let stacked = !same_pc && !small && width < 330.0 && fact.is_some();
            let title_y = if small {
                16.0
            } else if stacked {
                21.0
            } else if line.is_empty() {
                44.0
            } else {
                31.0
            };
            let title_cut = card_line(
                &painter,
                words,
                title_y,
                item.title,
                semibold(if small { 13.0 } else { 16.0 }),
                *ON_SURFACE,
            );
            let line_cut = if small {
                true
            } else if stacked {
                card_line(
                    &painter,
                    words,
                    44.0,
                    source.name,
                    regular(text::LABEL),
                    *ON_SURFACE_VARIANT,
                );
                card_line(
                    &painter,
                    words,
                    65.0,
                    fact.as_deref().unwrap_or_default(),
                    regular(text::LABEL),
                    *ON_SURFACE_VARIANT,
                )
            } else {
                card_line(
                    &painter,
                    words,
                    56.0,
                    &line,
                    regular(text::LABEL),
                    *ON_SURFACE_VARIANT,
                )
            };
            if title_cut || line_cut {
                card.clone().on_hover_text(&said);
            }
            focus_ring(ui, body, &card, radius::PANEL);
        }
        let page = Screen::Game {
            host: item.host,
            app: item.app,
        };
        if card.clicked() {
            self.open(page);
        }
        let menu = Dialog::GameMenu {
            host: item.host,
            game: GameTarget::Library {
                app: item.app,
                favourite: false,
            },
        };
        // Resolve the original app on activation. No app-list fetches or classic app-list
        // projections for games the player is only browsing.
        let other_device = playing
            && console::runs_for_another_device(
                source,
                item.app,
                host.info
                    .as_ref()
                    .map(|info| (info.current_game != 0).then_some(info.current_game)),
            );
        let playable = source.online
            && source.paired
            && library::has_list_access(host)
            && !matches!(host.apps, Apps::Failed(_))
            && if playing {
                source
                    .library
                    .is_some_and(|l| l.games.iter().any(|g| g.app_id == item.app))
                    && console::detail(source, item.app, host.native_api()).can_start
            } else {
                copy.is_some_and(|c| c.installed)
            };
        let (action, icon) = if !playable {
            (en("Details"), Icon::Info)
        } else if playing && !other_device {
            (en("Resume"), Icon::Play)
        } else {
            (en("Play"), Icon::Play)
        };
        let waiting = self.playing_soon(item.host, item.app);
        // Preserve the pad sequence Details → Play → Options on both arrangements.
        if card.has_focus() && !waiting && ui.input(|i| i.key_pressed(Key::ArrowDown)) {
            ui.memory_mut(|m| {
                m.move_focus(egui::FocusDirection::None);
                m.request_focus(id.with("play"));
            });
        }
        let label = if waiting {
            tr("Loading…")
        } else {
            tr(action)
        };
        let spoken = format!("{label}, {}", item.title);
        let active = small
            || high_contrast()
            || waiting
            || ui.rect_contains_pointer(rect)
            || ui.memory(|m| {
                [id, id.with("play"), id.with("options")]
                    .into_iter()
                    .any(|key| m.has_focus(key))
            });
        let button = contextual_icon(
            ui,
            button_rect,
            id.with("play"),
            icon,
            &spoken,
            !waiting,
            active,
        );
        let action_key = format!("{}:play", item.key);
        self.focus_item(&reveal(&button), &action_key, false);
        if clicked_for(
            &button,
            (
                &host.record.unique_id,
                copy.map(|c| &c.install_id),
                item.title,
                label,
            ),
        ) {
            let game = source
                .library
                .and_then(|l| l.games.iter().find(|g| g.app_id == item.app));
            let launch = game
                .filter(|_| playable)
                .map(|g| (g, self.play_state(host, source, g)));
            if let Some((game, state)) = launch.filter(|(_, state)| state.could_play(host)) {
                self.press_play(host, game, &state, commands);
            } else {
                self.open(page);
            }
        }
        let dots = contextual_icon(
            ui,
            dots_rect,
            id.with("options"),
            Icon::Dots,
            &format!("{}, {}", tr("Options"), item.title),
            true,
            active,
        );
        let options_key = format!("{}:options", item.key);
        self.focus_item(&reveal(&dots), &options_key, false);
        if let Some(anchor) = menu_request_going(ui, &button, None, action) {
            self.open_menu(menu, anchor, action_key);
        } else if let Some(anchor) = menu_request(ui, &card, Some(&dots)) {
            self.open_menu(
                menu,
                anchor,
                if dots.has_focus() {
                    options_key
                } else {
                    item.key.clone()
                },
            );
        }
    }
}
