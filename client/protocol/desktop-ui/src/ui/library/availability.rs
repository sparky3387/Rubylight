//! A single PC's library. Reachability, pairing and app-list access take priority over a
//! previous list or a read still in flight. Opening this page never starts a stream or a wake.

use super::*;
use nightjar_policy::http::PERMISSION_LIST;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Availability {
    Checking,
    Offline,
    Pair,
    Permission,
    Unread,
    Loading,
    Failed,
    Empty,
    Ready,
}

impl Availability {
    pub(super) fn of(host: &Host, refreshing_empty: Option<u64>) -> Self {
        match host.reach {
            Reach::Unknown => return Self::Checking,
            Reach::Offline => {
                return if host.checking {
                    Self::Checking
                } else {
                    Self::Offline
                };
            }
            Reach::Online => {}
        }
        if !host.paired() {
            return Self::Pair;
        }
        if !has_list_access(host) {
            return Self::Permission;
        }
        match &host.apps {
            Apps::NotLoaded => Self::Unread,
            Apps::Loading if refreshing_empty == Some(host.id) => Self::Empty,
            Apps::Loading => Self::Loading,
            Apps::Failed(_) => Self::Failed,
            Apps::Loaded(apps) if apps.is_empty() => Self::Empty,
            Apps::Loaded(_) => Self::Ready,
        }
    }

    fn checking(self, host: &Host) -> bool {
        !matches!(self, Self::Ready | Self::Loading | Self::Pair)
            && (host.checking || (self == Self::Empty && matches!(host.apps, Apps::Loading)))
    }

    fn may_show_saved(self, host: &Host) -> bool {
        matches!(
            self,
            Self::Offline | Self::Checking | Self::Unread | Self::Failed | Self::Loading
        ) && host.paired()
            && has_list_access(host)
    }

    fn message(self) -> (Icon, &'static str, &'static str) {
        match self {
            Self::Checking => (Icon::Network, tr("Connecting"), ""),
            Self::Offline => (
                Icon::Unlink,
                tr("PC unreachable"),
                tr("Check that the PC is awake, connected and running its streaming app."),
            ),
            Self::Pair => (Icon::Key, tr("Pair with this PC first"), ""),
            Self::Permission => (
                Icon::Lock,
                tr("Library access required"),
                tr("In the PC’s streaming app, allow this device to list apps, then refresh here."),
            ),
            Self::Unread => (Icon::Grid, tr("Library"), ""),
            Self::Loading => (Icon::Refresh, tr("Loading the library…"), ""),
            Self::Failed => (
                Icon::Info,
                tr("Library unavailable"),
                tr(
                    "Couldn’t load the library. Check the PC’s streaming app and connection, then try again.",
                ),
            ),
            Self::Empty => (
                Icon::Grid,
                tr("No apps shared yet"),
                tr("On the PC, add a game or app in the streaming app, then refresh here."),
            ),
            Self::Ready => unreachable!("a live library has its own grid"),
        }
    }
}

/// Hosts that omit Permission allow the usual app-list request.
pub(in crate::ui) fn has_list_access(host: &Host) -> bool {
    host.info
        .as_ref()
        .is_none_or(|info| info.capabilities.has_permission(PERMISSION_LIST))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Wake,
    Pair,
    Check,
    Retry,
    Refresh,
    Checking,
    Pcs,
}

impl Action {
    fn parts(self) -> (&'static str, Icon, &'static str) {
        match self {
            Self::Wake => ("library-wake", Icon::Power, tr("Wake up")),
            Self::Pair => ("library-pair", Icon::Key, tr("Pair")),
            Self::Check => ("library-check", Icon::Refresh, tr("Check again")),
            Self::Retry => ("library-check", Icon::Refresh, tr("Try again")),
            Self::Refresh => ("library-check", Icon::Refresh, tr("Refresh")),
            Self::Checking => ("library-check", Icon::Refresh, tr("Checking…")),
            Self::Pcs => ("library-pcs", Icon::Monitor, tr("Go to PCs")),
        }
    }
}

impl Launcher {
    /// Resolve Wake-on-LAN for the launcher and its command handler. Without a
    /// PC this gives the active profile's default. Most frames have no override.
    pub fn wake_enabled_for(&self, record: Option<&crate::config::HostRecord>) -> bool {
        let profile = self
            .active_profile()
            .filter(|p| p.settings.has(&["wake_on_lan"]))
            .map(|p| p.settings.apply(&self.settings));
        let base = profile.as_ref().unwrap_or(&self.settings);
        record
            .and_then(|r| r.settings.as_ref())
            .filter(|pc| pc.has(&["wake_on_lan"]))
            .map_or(base.wake_on_lan, |pc| pc.apply(base).wake_on_lan)
    }

    pub fn wake_availability(&self, record: &crate::config::HostRecord) -> WakeAvailability {
        if !self.wake_enabled_for(Some(record)) {
            WakeAvailability::Disabled
        } else if record.can_wake() {
            WakeAvailability::Ready
        } else {
            WakeAvailability::NoAddress
        }
    }

    /// A saved MAC alone does not mean this PC can be offered Wake up.
    pub(in crate::ui) fn can_wake(&self, host: &Host) -> bool {
        self.wake_availability(&host.record) == WakeAvailability::Ready
    }

    /// A check, wake or refresh may replace the focused button or a whole grid. Hand focus to
    /// the new content only when the user has not moved to a persistent control in the meantime.
    pub(super) fn library_focus(&mut self, ui: &Ui, host: &Host, state: Availability) {
        use Availability::*;
        if !ui.is_enabled() {
            return;
        }
        let next = (state, state.checking(host));
        let last = ui.ctx().data_mut(|data| {
            let previous =
                data.get_temp_mut_or_insert_with(Id::unique(("apps-state", host.id)), || next);
            std::mem::replace(previous, next)
        });
        if last == next || self.restore_key.is_some() {
            return;
        }
        let Some(key) = self.focused_key.as_deref() else {
            return;
        };
        let grid = matches!(state, Ready | Loading);
        let gone = match key {
            "library-pcs" => grid,
            "apps-refresh" | "apps-view" => !grid,
            "apps-resume" | "apps-quit" => matches!(state, Offline | Permission | Pair | Checking),
            "library-check" if !grid && state != Pair && !next.1 => {
                // A failed check must never leave a repeated button press aimed at Wake up.
                self.restore_key = Some(key.to_owned());
                true
            }
            _ if key.starts_with("saved:") => {
                if state == Ready {
                    self.restore_key = Some(key.replacen("saved:", "app:", 1));
                }
                matches!(state, Ready | Empty | Permission | Pair)
            }
            _ if key.starts_with("app:") => {
                if state.may_show_saved(host) && host.library().is_some() {
                    self.restore_key = Some(key.replacen("app:", "saved:", 1));
                }
                state != Ready
            }
            _ => key.starts_with("library-") || key == "show-hidden",
        };
        if gone {
            self.focus_screen = true;
        }
    }

    pub(super) fn library_status(
        &mut self,
        ui: &mut Ui,
        view: &View<'_>,
        host: &Host,
        state: Availability,
        commands: &mut Vec<Command>,
    ) {
        use Availability::*;
        let saved = if state.may_show_saved(host) {
            self.saved_apps(view, host)
        } else {
            Vec::new()
        };
        if state == Loading && saved.is_empty() {
            ui.spacing_mut().item_spacing.y = GRID_ROW_GAP;
            loading_covers(
                ui,
                tr("Loading the library…"),
                LOADING_ROWS,
                false,
                self.cover_widest(),
            );
            return;
        }

        let wake = state == Offline && self.can_wake(host);
        let actions: &[Action] = match state {
            Loading => &[],
            Pair => &[Action::Pair, Action::Pcs],
            Offline if wake => &[Action::Wake, Action::Check, Action::Pcs],
            _ if state.checking(host) => &[Action::Checking, Action::Pcs],
            Offline | Checking => &[Action::Check, Action::Pcs],
            Failed => &[Action::Retry, Action::Pcs],
            _ => &[Action::Refresh, Action::Pcs],
        };
        let (icon, title, guidance) = state.message();
        let roomy = ui.available_width() >= 700.0 && saved.is_empty();
        let body = if self.tv {
            text::TITLE
        } else if roomy {
            text::SECTION
        } else {
            text::BODY
        };
        let width = ui
            .available_width()
            .min(if self.tv { 720.0 } else { 580.0 });
        if saved.is_empty() {
            let factor = if roomy { 0.43 } else { 0.30 };
            ui.add_space(((ui.ctx().content_rect().height() - 490.0) * factor).clamp(0.0, 280.0));
        }
        let left = if saved.is_empty() {
            (ui.available_width() - width) / 2.0
        } else {
            0.0
        };
        let origin = ui.cursor().min + vec2(left, 0.0);
        let panel = Rect::from_min_size(origin, vec2(width, ui.available_height()));
        ui.scope_builder(UiBuilder::new().max_rect(panel), |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing = vec2(space::M, space::S);
            let heading = if roomy {
                t::TYPE_HERO_SIZE
            } else {
                (width / 12.0).clamp(text::SECTION, text::LARGE_TITLE)
            };
            ui.horizontal(|ui| {
                let (mark, _) = ui.allocate_exact_size(Vec2::splat(heading), Sense::hover());
                icons::paint(ui.painter(), icon, mark, *ACCENT_TEXT);
                ui.vertical(|ui| {
                    ui.heading(RichText::new(title).font(bold(heading)).color(ON_SURFACE))
                });
            });
            if !guidance.is_empty() {
                ui.label(
                    RichText::new(guidance)
                        .font(regular(body))
                        .color(ON_SURFACE_VARIANT),
                );
            }
            if state == Failed
                && let Apps::Failed(why) = &host.apps
                && !why.trim().is_empty()
            {
                ui.label(
                    RichText::new(tr(why))
                        .font(regular(text::LABEL))
                        .color(ERROR),
                );
            }
            if !actions.is_empty() {
                ui.add_space(if roomy { space::L } else { space::M });
                self.library_actions(ui, host, state, actions, commands);
            }
        });
        if !saved.is_empty() {
            ui.add_space(space::L);
            ui.separator();
            ui.add_space(space::S);
            ui.label(
                RichText::new(tr("Showing the last saved list."))
                    .font(semibold(text::BODY))
                    .color(ON_SURFACE_VARIANT),
            );
            ui.add_space(space::M);
            self.saved_grid(ui, view, host.id, &saved, commands);
        }
    }

    fn library_actions(
        &mut self,
        ui: &mut Ui,
        host: &Host,
        state: Availability,
        actions: &[Action],
        commands: &mut Vec<Command>,
    ) {
        let id = host.id;
        let size = Size {
            height: if self.tv { 64.0 } else { ACTION_H },
            font: if self.tv { text::SECTION } else { text::LABEL },
            ..Size::CONTROL
        };
        let width = ui.available_width();
        let gap = ui.spacing().item_spacing.x;
        let measure = |action: Action| {
            chrome::measure(ui, action.parts().2, semibold(size.font)) + size.pad * 2.0 + 26.0
        };
        // Hold the first button's space even while Refresh changes to Checking.
        let primary = measure(actions[0])
            .max(measure(Action::Checking))
            .max(150.0)
            .min(width);
        let secondary = actions[1..]
            .iter()
            .map(|action| measure(*action))
            .sum::<f32>();
        let stacked = primary + secondary + gap * (actions.len() - 1) as f32 > width;
        let split = stacked && actions.len() == 3 && secondary + gap <= width;
        let left = if split {
            ((width - gap) / 2.0)
                .max(measure(actions[1]))
                .min(width - gap - measure(actions[2]))
        } else {
            width
        };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.y = gap;
            for (index, &action) in actions.iter().enumerate() {
                let (key, icon, words) = action.parts();
                let min_width = match index {
                    0 if !stacked => primary,
                    _ if !stacked => 0.0,
                    1 if split => left,
                    2 if split => width - left - gap,
                    _ => width,
                };
                let tone = if index == 0 {
                    Tone::Primary
                } else {
                    Tone::Quiet
                };
                let button = ui.add_enabled(action != Action::Checking, |ui: &mut Ui| {
                    button_at_least(
                        ui,
                        Some(Id::unique((key, id))),
                        Some(icon),
                        words,
                        None,
                        tone,
                        size,
                        min_width,
                    )
                });
                if action != Action::Pcs {
                    ui.ctx().accesskit_node_builder(button.id, |node| {
                        node.set_description(host.display_name())
                    });
                }
                self.focus_item(&button, key, index == 0);
                if index > 0 && button.has_focus() {
                    self.focus_screen = false;
                }
                if button.clicked() {
                    match action {
                        Action::Pcs => self.go_destination(Screen::Hosts, commands),
                        Action::Wake | Action::Pair => {
                            // Their modal temporarily owns input. Restore the page on cancel.
                            self.focus_screen = true;
                            commands.push(if action == Action::Wake {
                                Command::Wake(id)
                            } else {
                                Command::Pair(id)
                            });
                        }
                        Action::Check | Action::Retry | Action::Refresh => {
                            self.refreshing_empty = (state == Availability::Empty).then_some(id);
                            commands.push(Command::Refresh(id));
                        }
                        Action::Checking => {}
                    }
                }
            }
        });
    }
}

struct SavedGame<'a> {
    app: u32,
    title: &'a str,
    details: bool,
}

impl Launcher {
    /// Prefer the PC's own saved titles. The merged library is useful for hidden-game filtering
    /// but its preferred copy can belong to a different PC.
    fn saved_apps<'a>(&self, view: &View<'_>, host: &'a Host) -> Vec<SavedGame<'a>> {
        let cached = host.library().filter(|l| !l.games.is_empty());
        if cached.is_none() && !matches!(&host.apps, Apps::Loaded(apps) if !apps.is_empty()) {
            return Vec::new();
        }
        let sources: Vec<_> = view.hosts.list.iter().map(Source::of).collect();
        let library = self.library.get(&sources, &self.hidden_games);
        if let Some(saved) = cached {
            return saved
                .games
                .iter()
                .filter(|game| library.shown_entry_for(host.id, game.app_id).is_some())
                .map(|game| SavedGame {
                    app: game.app_id,
                    title: &game.title,
                    details: true,
                })
                .collect();
        }
        // A PC can drop out after /applist arrived but before its native library did.
        // These names have no corresponding detail page yet. Keep them read-only.
        let Apps::Loaded(apps) = &host.apps else {
            return Vec::new();
        };
        let list = self.library.pc_apps(
            &Source::of(host),
            apps,
            &library,
            false,
            console::Sort::of(&self.settings),
            &self.hidden_games,
        );
        list.indices
            .iter()
            .map(|&index| &apps[index])
            .filter(|app| app.control == nightjar_policy::http::AppControl::None)
            .map(|app| SavedGame {
                app: app.id as u32,
                title: &app.name,
                details: false,
            })
            .collect()
    }

    fn saved_grid(
        &mut self,
        ui: &mut Ui,
        view: &View<'_>,
        host: u64,
        games: &[SavedGame<'_>],
        commands: &mut Vec<Command>,
    ) {
        let slots = self.app_slots(ui, games.len());
        let columns = slots.columns;
        ui.spacing_mut().item_spacing.y = GRID_ROW_GAP;
        let mut pinned = Vec::new();
        for key in [&self.restore_key, &self.focused_key].into_iter().flatten() {
            if let Some(id) = key
                .strip_prefix("saved:")
                .and_then(|id| id.parse::<u32>().ok())
                && let Some(i) = games.iter().position(|g| g.app == id)
            {
                push_pinned_row(&mut pinned, Some(i / columns));
            }
        }
        draw_culled_rows(
            ui,
            games.len().div_ceil(columns),
            slots.height,
            &pinned,
            |ui, row| {
                let start = row * columns;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = POSTER_GAP;
                    for game in &games[start..(start + columns).min(games.len())] {
                        let app = game.app;
                        let art = shown_art(view, host, app);
                        let response = ui.add_enabled(game.details, |ui: &mut Ui| {
                            let cover = Id::unique(("saved-cover", host, app));
                            if slots.compact {
                                let status = game.details.then_some(compact::Status::Details);
                                slots.card(ui, cover, game.title, art, status, false).0
                            } else {
                                bare_poster(ui, cover, game.title, art, Badge::None, slots.width)
                            }
                        });
                        request_cover(ui, view, host, app, &response, commands);
                        let key = format!("saved:{app}");
                        self.focus_card(&response, &key, &key, false);
                        if response.clicked() {
                            self.open(Screen::Game { host, app });
                        }
                    }
                });
            },
        );
    }
}
