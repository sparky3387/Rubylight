//! Local Games and Work navigation on Home and the selected PC's library.
//! The live host projection supplies eligibility. A remembered tab grants no access.

use super::*;
use nightjar_policy::workstation::{
    home::{Destination, resolve},
    panel::{State as PanelState, WorkspaceUi},
};

impl Launcher {
    /// Resolve again on each frame, including the first after a capability or pairing change.
    /// The normal startup, game, search, settings and deep-link routes keep their own screens.
    pub(super) fn destination_pc<'a>(&self, view: &'a View<'_>) -> Option<&'a Host> {
        // A removed PC must never inherit the next PC's workspace or its remembered choice.
        match self.screen {
            Screen::Apps(id) => view.hosts.get(id),
            Screen::Home => match self.work_host {
                Some(id) => view.hosts.get(id),
                None => self.capsule_host(view),
            },
            _ => None,
        }
        .filter(|pc| pc.work_available())
    }

    pub(super) fn sync_destination(&mut self, ui: &mut Ui, view: &View<'_>) {
        let pc = self.destination_pc(view);
        self.home_tabs = pc.map(|pc| (self.screen, pc.id));
        let selected = resolve(pc.is_some(), pc.is_some_and(|h| h.record.last_home_work));
        let next = pc.filter(|_| selected == Destination::Work).map(|h| h.id);
        if self.work_host != next {
            self.workspace_panel.show_bound(ui, None);
            self.work_ui.reset();
            // A picker opened in Work must never change to a game launcher while open.
            if let Some(id) = self.work_host
                && matches!(self.dialog, Dialog::PcSheet { current } if current == id)
            {
                self.close_dialog();
            }
            if matches!(self.screen, Screen::Home | Screen::Apps(_)) {
                // Keep Back's focus when returning from Details to the same PC.
                if self.work_host.is_some() || next.is_none() {
                    self.restore_key = None;
                }
                self.focus_screen = true;
            }
            self.work_host = next;
            self.work_check = None;
        }
        if self.work_host.is_some() {
            self.pending_play = None;
        }
        let ctx = ui.ctx();
        let route = Id::unique((self.screen, self.work_host));
        let key = Id::unique("launcher-route");
        let previous = ctx.data(|d| d.get_temp::<Id>(key));
        let now = ctx.input(|i| i.time);
        if previous != Some(route) {
            ctx.data_mut(|d| {
                d.insert_temp(key, route);
                if previous.is_some() {
                    d.insert_temp(Id::unique("route-arrival"), now);
                }
            });
        }
    }

    pub(super) fn destination_tabs(
        &mut self,
        ui: &mut Ui,
        pc: &Host,
        rect: Rect,
        sense: Sense,
        commands: &mut Vec<Command>,
    ) {
        let gap = 8.0;
        let width = (rect.width() - gap) / 2.0;
        let active = f32::from(self.work_host.is_some());
        let progress = spring::glide(ui.ctx(), Id::unique(("destination", pc.id)), active);
        let mark = Rect::from_min_size(
            rect.min + vec2(progress * (width + gap), 0.0),
            vec2(width, rect.height()),
        )
        .shrink2(vec2(0.0, 3.0));
        ui.painter()
            .rect_filled(mark, radius::CONTROL, *SURFACE_HIGH);
        ui.painter().hline(
            mark.x_range().shrink(width * 0.22),
            mark.bottom() - 1.5,
            Stroke::new(
                3.0,
                if high_contrast() {
                    *ON_SURFACE
                } else {
                    *ACCENT_TEXT
                },
            ),
        );
        let mut clicked = None;
        for (index, (work, label)) in [(false, tr("Games")), (true, tr("Work"))]
            .into_iter()
            .enumerate()
        {
            let selected = work == self.work_host.is_some();
            let slot = Rect::from_min_size(
                rect.min + vec2(index as f32 * (width + gap), 0.0),
                vec2(width, rect.height()),
            );
            let key = if work { "home-work" } else { "home-games" };
            let response = ui.interact(slot, Id::unique(key), sense);
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Button, sense.interactive(), selected, label)
            });
            self.focus_chrome(&response, key);
            if response.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let feel = glass::feel(ui.ctx(), &response, 1.0, 1.0);
            chrome::hover_lift(ui, slot, design_tokens::RADIUS_CONTROL, feel);
            let ink = if selected || response.hovered() {
                *ON_SURFACE
            } else {
                *ON_SURFACE_VARIANT
            };
            let font = if selected { bold(18.0) } else { semibold(18.0) };
            let name_w = chrome::measure(ui, label, font.clone());
            let mut font = font;
            font.size *= ((width - 10.0) / name_w.max(1.0)).clamp(0.8, 1.0);
            ui.painter().text(
                slot.center() - vec2(0.0, 2.0),
                Align2::CENTER_CENTER,
                label,
                font,
                ink,
            );
            focus_ring(ui, slot, &response, radius::CONTROL);
            if library::clicked_for(&response, (pc.id, &pc.record.unique_id)) && !selected {
                clicked = Some(work);
            }
        }
        if let Some(work) = clicked {
            self.select_home_tab(ui, pc.id, work, commands);
        }
    }

    fn select_home_tab(&mut self, ui: &mut Ui, host: u64, work: bool, commands: &mut Vec<Command>) {
        self.workspace_panel.show_bound(ui, None);
        self.work_ui.reset();
        self.work_host = work.then_some(host);
        self.work_check = None;
        self.pending_play = None;
        self.restore_key = None;
        self.focus_screen = true;
        self.page_to_top = true;
        commands.push(Command::RememberHome { host, work });
        ui.ctx().request_repaint();
    }

    /// The PC offers Work. Only a live controller view can supply a session and its actions.
    pub(super) fn work_page(&mut self, ui: &mut Ui, pc: &Host, commands: &mut Vec<Command>) {
        let page_width = ui.available_width();
        let width = page_width.min(design_tokens::LAYOUT_SETTINGS_MAX_WIDTH);
        let inset = (page_width - width) / 2.0;
        let area = ui.available_rect_before_wrap().shrink2(vec2(inset, 0.0));
        let in_library = matches!(self.screen, Screen::Apps(_));
        let back = if in_library && safe_area::duo(ui.ctx()).is_none() {
            (BACK_SIZE + space::M - inset).max(0.0)
        } else {
            0.0
        };
        let height = ui.ctx().content_rect().height();
        let roomy = width >= 540.0 && height >= 580.0;
        ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing =
                vec2(space::M, if roomy { space::S } else { space::XS });
            if roomy && !in_library {
                ui.add_space(((height - 600.0) * 0.24).clamp(space::L, 112.0));
            }
            if self.work_pc_heading(ui, pc, back) {
                self.open(Screen::HostDetails(pc.id));
                return;
            }
            divider(ui, roomy);

            if let Some(work) = pc.native.work.as_ref() {
                self.work_check = None;
                self.focus_screen = false;
                let intents =
                    self.work_ui
                        .show_bound(ui, pc, work, &mut self.workspace_panel, self.tv);
                self.work_intents.extend(intents);
            } else {
                self.work_ui.reset();
                let connection = pc
                    .native
                    .workspace
                    .as_deref()
                    .map(|session| session as &dyn WorkspaceUi);
                if self
                    .workspace_panel
                    .show_on_page(ui, connection, session_heading)
                {
                    self.work_check = None;
                    self.focus_screen = false;
                } else {
                    self.work_offer(ui, pc, roomy, commands);
                }
            }
        });
    }

    /// Keep a running game's title out of the PC status. The route and the PC
    /// name remain available to assistive technology even if the name is long.
    fn work_pc_heading(&mut self, ui: &mut Ui, pc: &Host, back: f32) -> bool {
        let details = Action::Details;
        let gap = ui.spacing().item_spacing.x;
        let details_width = details.width(ui, self.tv);
        let line = pc
            .path()
            .map(|path| trf("Online · {}", &[&tr(pcs::path_words(path))]));
        let status = line.as_deref().unwrap_or_else(|| tr("Online"));
        let height = button_size(self.tv).height;
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        // A PC page also has Back. Keep enough room for the name and status
        // when a translated Details label would take most of the remaining row.
        let compact = row.width() - back - details_width - gap < 120.0;
        let button = row.with_min_x(row.right() - if compact { height } else { details_width });
        let mut left = row.left() + back;
        let right = button.left() - gap;
        if right - left >= 285.0 {
            icons::paint(
                ui.painter(),
                Icon::Monitor,
                Rect::from_center_size(pos2(left + 20.0, row.center().y), Vec2::splat(40.0)),
                *ACCENT_TEXT,
            );
            left += 40.0 + gap;
        }
        let name_w = (right - left).max(0.0);
        let text_rect = Rect::from_min_size(pos2(left, row.top()), vec2(name_w, row.height()));
        let title = ui.interact(text_rect, Id::unique("work-pc-title"), Sense::hover());
        title.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Heading,
                true,
                format!("{}, {status}", pc.display_name()),
            )
        });
        let mut job = egui::text::LayoutJob::simple_singleline(
            pc.display_name().to_owned(),
            bold(text::TITLE),
            *ON_SURFACE,
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(name_w);
        let name = ui.painter().layout_job(job);
        if name.elided {
            title.on_hover_text(pc.display_name());
        }
        let status = if chrome::measure(ui, status, regular(text::LABEL)) + space::L <= name_w {
            status
        } else {
            tr("Online")
        };
        let y = row.center().y;
        ui.painter().galley(pos2(left, y - 25.0), name, *ON_SURFACE);
        let at = pos2(left, y + 15.0);
        ui.painter().circle_filled(at + vec2(4.0, 0.0), 4.0, *OK);
        ui.painter().text(
            at + vec2(space::L, 0.0),
            Align2::LEFT_CENTER,
            status,
            regular(text::LABEL),
            *ON_SURFACE_VARIANT,
        );
        if compact {
            let (key, icon, words) = details.parts();
            let response = quiet_icon(ui, button, Id::unique(key), icon, words, ui.is_enabled());
            self.focus_item(&response, key, false);
            return response.clicked();
        }
        ui.scope_builder(UiBuilder::new().max_rect(button), |ui| {
            self.work_action(ui, details, 0.0)
        })
        .inner
    }

    fn work_offer(&mut self, ui: &mut Ui, pc: &Host, roomy: bool, commands: &mut Vec<Command>) {
        let offers_control = pc
            .native
            .capabilities
            .as_ref()
            .is_some_and(nightjar_policy::http::NativeCapabilities::offers_workstation_control)
            && pc.info.as_ref().is_some_and(|info| {
                info.capabilities
                    .has(nightjar_policy::http::Feature::WorkstationControl)
            });
        let (title, body) = if pc.native.loading {
            (
                tr("Checking Work availability…"),
                tr("Waiting for this PC to report its Work capabilities and active session."),
            )
        } else if pc.work_available() && offers_control {
            (
                tr("No active Work session"),
                tr(
                    "Work is available on this PC, but no controller is attached yet. Check again to refresh.",
                ),
            )
        } else {
            (
                tr("No active Work session"),
                tr("This version of Nightjar can’t start a Work session."),
            )
        };
        let title_size = if roomy {
            design_tokens::TYPE_HERO_SIZE
        } else {
            // Keep at least thirteen full-width characters on one line on
            // narrow screens, without making the heading smaller than the PC.
            (ui.available_width() / 13.0).clamp(text::TITLE, text::LARGE_TITLE)
        };
        ui.heading(
            RichText::new(title)
                .font(bold(title_size))
                .color(ON_SURFACE),
        );
        ui.label(
            RichText::new(body)
                .font(regular(text::BODY))
                .color(ON_SURFACE_VARIANT),
        );
        ui.add_space(if roomy { space::M } else { space::S });
        // The user-requested check covers the initial PC poll and its native read.
        // Regular background reads never put the button into a busy state.
        let checking = pc.checking || (self.work_check == Some(pc.id) && pc.native.loading);
        let web_ui = crate::host_page::web_ui_url(pc);
        let lost_link =
            !matches!(web_ui, Some(Ok(_))) && self.focused_key.as_deref() == Some("work-web");
        let lost_control = match ui.ctx().read_response(Id::unique("work-check")) {
            // egui retires the previous panel's focus at the end of this frame.
            None => !ui.memory(|m| m.has_focus(Id::unique("work-pc-details"))),
            Some(check) => !check.enabled() && ui.memory(|m| m.focused().is_none()),
        };
        // A dropped controller view, a completed check or a vanished browser
        // link can remove the focused widget. Don't take focus back from a user
        // who already moved to another action while the PC was being checked.
        if !checking
            && ui.is_enabled()
            && matches!(self.dialog, Dialog::None)
            && (lost_link || lost_control)
        {
            self.focus_screen = true;
        }
        if !checking {
            self.work_check = None;
        }
        let check_width = Action::Check
            .width(ui, self.tv)
            .max(Action::Checking.width(ui, self.tv))
            .max(168.0);
        let gap = ui.spacing().item_spacing.x;
        let width = ui.available_width();
        let games_w = Action::Games.width(ui, self.tv);
        let pcs_w = Action::Pcs.width(ui, self.tv);
        let stack = check_width + games_w + pcs_w + 2.0 * gap > width;
        let (games_w, pcs_w) = if !stack {
            (games_w, pcs_w)
        } else if games_w + pcs_w + gap <= width {
            let games = ((width - gap) / 2.0).max(games_w).min(width - gap - pcs_w);
            (games, width - gap - games)
        } else {
            (width, width)
        };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.y = space::M;
            let check = if checking {
                Action::Checking
            } else {
                Action::Check
            };
            if self.work_action(ui, check, if stack { width } else { check_width }) {
                self.work_check = Some(pc.id);
                commands.push(Command::Refresh(pc.id));
            }
            if self.work_action(ui, Action::Games, games_w) {
                self.select_home_tab(ui, pc.id, false, commands);
            }
            if self.work_action(ui, Action::Pcs, pcs_w) {
                self.go_destination(Screen::Hosts, commands);
            }
        });
        // The web UI is a separate capability. Never infer a missing grant, or
        // offer a link the PC or the current device cannot open.
        if let Some(web_ui) = web_ui {
            divider(ui, roomy);
            icon_label(ui, Icon::Key, *ACCENT_TEXT, tr("The PC’s web UI"));
            let guidance = trf(
                "On {}, open Workstations → Device access and check access for this device.",
                &[&pc.display_name()],
            );
            ui.label(
                RichText::new(guidance)
                    .font(regular(text::BODY))
                    .color(ON_SURFACE_VARIANT),
            );
            if let Ok(url) = web_ui {
                if crate::device::HAS_BROWSER {
                    ui.add_space(space::XS);
                    if self.work_action(ui, Action::Web, if stack { width } else { 0.0 }) {
                        commands.push(Command::OpenWebUi(url));
                    }
                } else {
                    ui.label(
                        RichText::new(url)
                            .font(semibold(text::BODY))
                            .color(ON_SURFACE),
                    );
                }
            }
        }
    }

    fn work_action(&mut self, ui: &mut Ui, action: Action, min_width: f32) -> bool {
        let (key, icon, words) = action.parts();
        let tone = if action == Action::Check {
            Tone::Primary
        } else {
            Tone::Quiet
        };
        let size = button_size(self.tv);
        let response = ui.add_enabled(action != Action::Checking, |ui: &mut Ui| {
            button_at_least(
                ui,
                Some(Id::unique(key)),
                Some(icon),
                words,
                None,
                tone,
                size,
                min_width,
            )
        });
        self.focus_item(&response, key, action == Action::Check);
        response.clicked()
    }
}

fn session_heading(ui: &mut Ui, state: PanelState) {
    // Loading or retrying has its own status in the panel.
    if matches!(state, PanelState::Ready | PanelState::Saving) {
        icon_label(ui, Icon::Check, *OK, tr("Work session connected"));
        ui.add_space(space::S);
    }
}

fn divider(ui: &mut Ui, roomy: bool) {
    let gap = if roomy {
        space::L
    } else if ui.available_width() >= 420.0 || ui.ctx().content_rect().height() >= 800.0 {
        space::S
    } else {
        space::XS
    };
    ui.add_space(gap);
    ui.separator();
    ui.add_space(gap);
}

fn icon_label(ui: &mut Ui, icon: Icon, ink: Color32, words: &str) {
    ui.horizontal(|ui| {
        let (area, _) = ui.allocate_exact_size(Vec2::splat(text::TITLE), Sense::hover());
        icons::paint(ui.painter(), icon, area, ink);
        ui.add(
            egui::Label::new(
                RichText::new(words)
                    .font(semibold(text::SECTION))
                    .color(ON_SURFACE),
            )
            .wrap(),
        );
    });
}

fn button_size(tv: bool) -> Size {
    Size {
        height: design_tokens::SIZE_TOUCH_MIN * if tv { 1.5 } else { 1.0 },
        font: if tv { text::SECTION } else { text::LABEL },
        radius: radius::CONTROL,
        ..Size::CONTROL
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Details,
    Check,
    Checking,
    Games,
    Pcs,
    Web,
}

impl Action {
    fn parts(self) -> (&'static str, Icon, &'static str) {
        match self {
            Self::Details => ("work-pc-details", Icon::Info, tr("Details")),
            Self::Check => ("work-check", Icon::Refresh, tr("Check again")),
            Self::Checking => ("work-check", Icon::Refresh, tr("Checking…")),
            Self::Games => ("work-games", Icon::Gamepad, tr("Games")),
            Self::Pcs => ("work-pcs", Icon::Monitor, tr("Go to PCs")),
            Self::Web => ("work-web", Icon::Link, tr("Open in browser")),
        }
    }

    fn width(self, ui: &Ui, tv: bool) -> f32 {
        let size = button_size(tv);
        2.0 * size.pad + 18.0 + space::S + chrome::measure(ui, self.parts().2, semibold(size.font))
    }
}
