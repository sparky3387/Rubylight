//! Stream overlay state and rendering: performance HUD, toasts, launch curtain scene, and
//! Control Center pages (grid, shortcuts editor, PC commands, Stream Doctor, guests, audio).

use std::time::Instant;

use egui::{Align2, vec2};
use nightjar_desktop_ui::glyphs::Icon;
use nightjar_desktop_ui::input_source::InputSource;
use nightjar_desktop_ui::menu_style;
use nightjar_desktop_ui::session_page::HostExit;
use nightjar_desktop_ui::stream_menu::{self, Chosen};
use nightjar_desktop_ui::stream_overlay_widgets::bitrate_slider;
use nightjar_desktop_ui::ui::control_center as center;
use nightjar_desktop_ui::ui::control_center_cards as cards;
use nightjar_desktop_ui::ui::stream_hud;
use nightjar_policy::control_center::{Gates, Module, Surface};
use nightjar_policy::stream_menu::Cell;

use crate::logf;

use super::App;

/// The Control Center's page during a stream.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MenuPage {
    Grid,
    Confirm(HostExit),
    /// The saved key shortcuts, to send one to the PC.
    Shortcuts,
    /// A shortcut being added or changed (`Overlay::draft`).
    Editor,
    /// The commands the PC offers, and one asked about before it runs.
    Commands,
    ConfirmCommand(usize),
    /// The Stream Doctor's card: why the stream stutters, and what to do.
    Doctor,
}

pub(super) struct Overlay {
    pub(super) open: bool,
    pub(super) center: center::State,
    pub(super) page: MenuPage,
    /// Focus the page's first control on the next frame (just opened or changed).
    pub(super) focus_first: bool,
    /// Last focused widget in the Control Center scroll area, so scrolling follows remote/pad focus.
    pub(super) menu_focus: Option<egui::Id>,
    /// LT/RT trigger hysteresis for stepping Control Center tabs.
    pub(super) triggers: crate::input::Triggers,
    pub(super) toast: Option<(String, Instant)>,
    pub(super) stats: Vec<(String, String)>,
    pub(super) sample: Option<(Instant, u64, u64)>,
    pub(super) poor: bool,
    /// The bitrate the Picture card's slider shows, and a change on its way to the PC.
    pub(super) bitrate_kbps: u32,
    pub(super) bitrate_busy: bool,
    /// A sent shortcut's keys, let go of shortly after (with their modifier mask).
    pub(super) shortcut_held: Option<(Vec<u16>, Instant)>,
    /// What the stream measured once a second, for the Stream Doctor.
    pub(super) health: nightjar_policy::health::StreamHealth,
    pub(super) started: Instant,
    /// Consecutive 1-second ticks after startup grace where the TV decoder fell behind.
    pub(super) decoder_behind_ticks: u8,
    /// Once-per-stream guard for the live TV decoder warning toast (Rubylight #248).
    pub(super) decoder_behind_warned: bool,
    /// The bitrate before the Doctor's step down, for its Undo.
    pub(super) doctor_undo_kbps: Option<u32>,
    /// The shortcut the Editor page writes.
    pub(super) draft: stream_menu::Draft,
    pub(super) health_drops: u64,
    /// The launch curtain while it is down: the PC's desktop stays hidden until the game is in front.
    pub(super) curtain: Option<nightjar_policy::launch_curtain::Curtain>,
    /// The host lifts its own curtain when told (`dismiss_launch_curtain`).
    pub(super) curtain_native: bool,
    pub(super) suspend: crate::extras::QuickSuspend,
    pub(super) replay: crate::extras::InstantReplay,
    pub(super) host_audio: crate::extras::HostAudio,
    /// Controller settings was chosen once: the page says the stream ends before it leaves for them.
    pub(super) settings_asked: bool,
    pub(super) guests: crate::guests::Guests,
    /// A join request came in: the Guests page opens on the next frame.
    pub(super) select_guests: bool,
}

impl Default for Overlay {
    fn default() -> Self {
        Self {
            open: false,
            center: center::State::default(),
            page: MenuPage::Grid,
            focus_first: true,
            menu_focus: None,
            triggers: crate::input::Triggers::default(),
            toast: None,
            stats: Vec::new(),
            sample: None,
            poor: false,
            bitrate_kbps: 0,
            bitrate_busy: false,
            shortcut_held: None,
            health: nightjar_policy::health::StreamHealth::default(),
            started: Instant::now(),
            decoder_behind_ticks: 0,
            decoder_behind_warned: false,
            doctor_undo_kbps: None,
            draft: stream_menu::Draft::default(),
            health_drops: 0,
            curtain: None,
            curtain_native: false,
            suspend: crate::extras::QuickSuspend::default(),
            replay: crate::extras::InstantReplay::default(),
            host_audio: crate::extras::HostAudio::default(),
            settings_asked: false,
            guests: crate::guests::Guests::default(),
            select_guests: false,
        }
    }
}

impl<'a> App<'a> {
    /// The launch curtain over the PC's desktop while the game starts.
    pub(super) fn draw_curtain(&mut self, ui: &mut egui::Ui) {
        let (Some(running), Some(c)) = (&self.running, self.overlay.curtain.as_ref()) else {
            return;
        };
        if !c.down() {
            return;
        }
        let (host_id, app_id) = self
            .running_launch
            .map_or((0, 0), |spec| (spec.host, spec.app));
        let host = self.model.get(host_id);
        let pc = host.map_or_else(String::new, |h| h.display_name().to_owned());
        let view = c.view();
        let swap = self.pads.swap_face_buttons();
        let go_hint = self.input_source.go(swap);
        let cancel_hint = self.input_source.back(swap);
        let pressed = nightjar_desktop_ui::ui::launch_curtain::show(
            ui,
            &nightjar_desktop_ui::ui::launch_curtain::Scene {
                game: &running.app_name,
                pc: &pc,
                host_id,
                app_id,
                art: host.and_then(|h| h.art.get(&app_id)),
                view: &view,
                go_hint: &go_hint,
                cancel_hint: &cancel_hint,
            },
        );
        match pressed {
            Some(nightjar_desktop_ui::ui::launch_curtain::Pressed::ShowScreen) => {
                self.curtain_show_screen()
            }
            Some(nightjar_desktop_ui::ui::launch_curtain::Pressed::Cancel) => self.curtain_cancel(),
            None => {}
        }
    }

    pub(super) fn draw_overlay(&mut self, ctx: &egui::Context) {
        let Some(running) = &self.running else {
            return;
        };
        let title = running.app_name.clone();
        let line = format!(
            "{}×{} · {} fps · {}",
            running.width, running.height, running.fps, running.codec
        );
        let runtime_bitrate = running.runtime_bitrate;
        let commands: Vec<String> = running.server_commands.clone();
        if self.launcher.settings.overlay && !self.overlay.stats.is_empty() {
            stream_hud::stats(
                ctx,
                Align2::LEFT_TOP,
                vec2(24.0, 24.0),
                stream_hud::Stats::Lines {
                    title: &title,
                    lines: &self.overlay.stats,
                },
            );
        }
        if should_show_poor_connection_toast(
            self.overlay.poor,
            self.launcher.settings.hide_connection_warnings,
        ) {
            stream_hud::toast(ctx, "Poor connection");
        } else if let Some((text, _)) = &self.overlay.toast {
            stream_hud::toast(ctx, text);
        }
        if !self.overlay.open {
            return;
        }
        let available = stream_menu::Available {
            keyboard: self.sdl.has_screen_keyboard(),
            mouse: (self.pads.count() > 0).then(|| self.pads.mouse_active()),
            overlay: self.launcher.settings.overlay,
            shortcuts: true,
            microphone: None,
            quality: runtime_bitrate,
            clipboard: false,
            image_clipboard: false,
            party_audio: false,
            commands: commands.iter().any(|c| !c.is_empty()),
            session: false,
            host_audio: self.overlay.host_audio.shown(),
            controller_audio: false,
            usb: false,
            controller_settings: true,
            guests: self.overlay.guests.shown(),
            suspend: self.overlay.suspend.tile(),
            dvr: self.overlay.replay.offer(),
            exits: self.exits(),
            ..Default::default()
        };
        let shortcuts = &self.launcher.shortcuts;
        // The editor works on a copy, kept when it saves or deletes.
        let mut edited_shortcuts =
            (self.overlay.page == MenuPage::Editor).then(|| shortcuts.clone());
        let mut draft = std::mem::take(&mut self.overlay.draft);
        let mut editor_done = None;
        let gates = Gates {
            stream_dvr: available.dvr.is_some(),
            ..Gates::default()
        };
        let dock = stream_menu::dock(
            &available,
            shortcuts.data.len(),
            &Default::default(),
            &gates,
        );
        let page = self.overlay.page;
        let focus_first = std::mem::take(&mut self.overlay.focus_first);
        let heading = match page {
            MenuPage::Grid => title.clone(),
            MenuPage::Confirm(_) => "Quit the game?".to_owned(),
            MenuPage::Shortcuts => "Keyboard shortcuts".to_owned(),
            MenuPage::Editor if draft.id.is_some() => "Edit shortcut".to_owned(),
            MenuPage::Editor => "New shortcut".to_owned(),
            MenuPage::Commands | MenuPage::ConfirmCommand(_) => "PC commands".to_owned(),
            MenuPage::Doctor => "Stream Doctor".to_owned(),
        };
        // The Doctor's verdict, from what this stream measured.
        let (diagnosis, technical) = if page == MenuPage::Doctor {
            let report = self
                .overlay
                .health
                .report(self.overlay.started.elapsed().as_millis() as u64);
            let facts = nightjar_policy::doctor_v2::StreamFacts {
                width: running.width,
                height: running.height,
                fps: running.fps,
                hdr: running.media.hdr_active(),
                ten_bit: false,
                pyrowave: false,
                packed_from_memory: false,
                screen_width: self.launcher.display.width,
                screen_height: self.launcher.display.height,
            };
            let device = nightjar_policy::doctor_v2::DeviceFacts {
                platform: nightjar_policy::doctor_v2::Platform::Linux,
                constrained: true,
                metalfx: false,
                upscaler: nightjar_policy::doctor_v2::ActiveUpscaler::Off,
                receive_buffer: None,
                wireless: false,
                wifi_keepawake_active: false,
            };
            let can = nightjar_policy::doctor_v2::Abilities {
                bitrate: runtime_bitrate,
                live_kbps: self.overlay.bitrate_kbps,
                resize: false,
                wifi_keepawake: false,
            };
            let diagnosis =
                nightjar_policy::doctor_v2::diagnose(&report, None, &facts, &device, &can);
            let technical = self
                .overlay
                .stats
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join("\n");
            (Some(diagnosis), technical)
        } else {
            (None, String::new())
        };
        let doctor_busy = self.overlay.bitrate_busy;
        let undo_bitrate = self.overlay.doctor_undo_kbps.is_some();
        let mut doctor_action = None;
        let frame = center::Frame {
            title: &heading,
            line: &line,
            telemetry_dot: None,
            surface: Surface::Baked,
            input: self.input_source,
            sub_page: page != MenuPage::Grid,
        };
        let (mut chosen, mut confirmed, mut leave) = (None, None, None);
        let (mut send, mut run, mut next) = (None, None, None);
        let mut kbps = self.overlay.bitrate_kbps;
        let slider_enabled = !self.overlay.bitrate_busy;
        let mut slid = false;
        let overlay_on = self.launcher.settings.overlay;
        let mut row_chosen: Option<&'static str> = None;
        let settings_asked = self.overlay.settings_asked;
        let audio_switches = self.overlay.host_audio.switches();
        let audio_problem = self.overlay.host_audio.problem();
        let mut audio_set: Option<(&'static str, bool)> = None;
        let mut guest_actions: Vec<nightjar_desktop_ui::stream_overlay_widgets::GuestUiAction> =
            Vec::new();
        if std::mem::take(&mut self.overlay.select_guests) && page == MenuPage::Grid {
            // Who waits to join is on the Control Center's Guests page.
            self.overlay.center.select(ctx, Module::Guests);
        }
        let guests_read = self.overlay.guests.read().cloned();
        let may_invite = self.overlay.guests.may_invite();
        let invite = &self.overlay.guests.invite;
        let invite_view = || match invite {
            crate::guests::Invite::None => {
                nightjar_desktop_ui::stream_overlay_widgets::GuestsInviteView::None
            }
            crate::guests::Invite::Making => {
                nightjar_desktop_ui::stream_overlay_widgets::GuestsInviteView::Making
            }
            crate::guests::Invite::Made(made) => {
                nightjar_desktop_ui::stream_overlay_widgets::GuestsInviteView::Made(made)
            }
        };
        let back_hint = match self.input_source {
            InputSource::Pad(_) => {
                let spoken = nightjar_desktop_ui::glyphs::spoken(
                    &self.input_source.back(self.pads.swap_face_buttons()),
                );
                if spoken.is_empty() {
                    "BACK".to_owned()
                } else {
                    spoken
                }
            }
            _ => "BACK".to_owned(),
        };
        let menu_focus = &mut self.overlay.menu_focus;
        let shown = center::show(
            ctx,
            &mut self.overlay.center,
            &dock,
            &frame,
            |ui, tab| {
                nightjar_desktop_ui::gui::follow_focus(ui, menu_focus);
                match page {
                    MenuPage::Grid => {
                        chosen =
                            stream_menu::tab_cards(ui, &dock, tab, shortcuts, None, focus_first);
                        let pages = || tab.modules().iter().filter_map(|m| dock.page(*m));
                        let slider = pages().any(|p| {
                            p.cards.iter().any(|cell| {
                                matches!(cell, Cell::Tile { id, .. } if *id == stream_menu::SLIDER)
                            })
                        });
                        if slider && runtime_bitrate {
                            ui.add_space(cards::GAP);
                            cards::wide(ui, Icon::Gauge, "Quality", None, |ui| {
                                slid = bitrate_slider(ui, &mut kbps, slider_enabled);
                            });
                        }
                        // The page's rows, as the desktop draws them (app/control_center/pages.rs), for
                        // what a TV does: exporting statistics and Help are the desktop's.
                        let rows: Vec<&'static str> = pages()
                            .flat_map(|p| p.rows.iter().copied())
                            .filter(|id| {
                                matches!(
                                    *id,
                                    "picture"
                                        | "reconnect"
                                        | "night_mode"
                                        | "guests"
                                        | "controller_settings"
                                )
                            })
                            .collect();
                        if tab == center::DrawerTab::Picture {
                            ui.add_space(cards::GAP);
                            if menu_style::action(
                                ui,
                                Icon::Gauge,
                                "Why did my stream stutter?",
                                None,
                            )
                            .clicked()
                            {
                                next = Some(MenuPage::Doctor);
                            }
                        }
                        if !rows.is_empty() {
                            ui.add_space(cards::GAP);
                            menu_style::group(ui, |ui| {
                                for id in rows {
                                    if id == "guests" {
                                        match &guests_read {
                                            Some(read) => guest_actions.extend(
                                                nightjar_desktop_ui::stream_overlay_widgets::show_guests(
                                                    ui,
                                                    read,
                                                    may_invite,
                                                    invite_view(),
                                                ),
                                            ),
                                            None => {
                                                ui.weak("Waiting for the PC…");
                                            }
                                        }
                                        continue;
                                    }
                                    if id == "night_mode" {
                                        // The PC's night mode and headphone surround, as it answered
                                        // when the Control Center opened.
                                        for switch in &audio_switches {
                                            let mut on = switch.on;
                                            let label = crate::extras::audio_label(switch.id);
                                            let changed = ui
                                                .add_enabled_ui(switch.enabled, |ui| {
                                                    menu_style::switch(
                                                        ui,
                                                        Icon::Speaker,
                                                        label,
                                                        &mut on,
                                                    )
                                                })
                                                .inner
                                                .changed();
                                            if changed {
                                                audio_set = Some((switch.id, on));
                                            }
                                            if let Some(note) = &switch.note {
                                                menu_style::note(ui, note);
                                            }
                                        }
                                        if let Some(problem) = audio_problem {
                                            menu_style::note(ui, problem);
                                        }
                                        continue;
                                    }
                                    let clicked = match id {
                                        // The controller editor is Settings' Controller section, as on
                                        // the desktop: the first choice says that the stream ends and
                                        // the game keeps running, the second leaves for it.
                                        "controller_settings" if settings_asked => {
                                            menu_style::note(
                                                ui,
                                                "Opening controller settings leaves the stream; the game keeps running on the PC.",
                                            );
                                            menu_style::action(
                                                ui,
                                                Icon::Controller,
                                                "Leave and open controller settings",
                                                None,
                                            )
                                            .clicked()
                                        }
                                        "controller_settings" => menu_style::action(
                                            ui,
                                            Icon::Controller,
                                            "Controller settings",
                                            None,
                                        )
                                        .clicked(),
                                        "picture" => {
                                            let label = if overlay_on {
                                                "Performance overlay: On"
                                            } else {
                                                "Performance overlay: Off"
                                            };
                                            menu_style::action(ui, Icon::Overlay, label, None)
                                                .clicked()
                                        }
                                        _ => menu_style::action(
                                            ui,
                                            Icon::Reconnect,
                                            "Reconnect",
                                            None,
                                        )
                                        .clicked(),
                                    };
                                    if clicked {
                                        row_chosen = Some(id);
                                    }
                                }
                            });
                        }
                    }
                    MenuPage::Confirm(exit) => {
                        confirmed =
                            stream_menu::confirm(ui, exit, focus_first).map(|yes| (exit, yes));
                    }
                    MenuPage::Doctor => {
                        if let Some(diagnosis) = &diagnosis {
                            doctor_action = nightjar_desktop_ui::ui::doctor_card::show(
                                ui,
                                &nightjar_desktop_ui::ui::doctor_card::View {
                                    diagnosis,
                                    host: None,
                                    owner: true,
                                    upscaler: nightjar_policy::doctor_v2::ActiveUpscaler::Off,
                                    busy: doctor_busy,
                                    undo_bitrate,
                                    undo_wifi_keepawake: false,
                                    undo_resolution: false,
                                    replaced: false,
                                    technical: &technical,
                                    extra_advice: &[],
                                },
                            );
                        }
                        ui.add_space(nightjar_desktop_ui::theme::space::M);
                        let back = menu_style::action(ui, Icon::Back, "Back", None);
                        if focus_first {
                            back.request_focus();
                        }
                        if back.clicked() {
                            next = Some(MenuPage::Grid);
                        }
                    }
                    MenuPage::Shortcuts => {
                        match stream_menu::shortcuts_page(ui, shortcuts, focus_first) {
                            Some(stream_menu::ShortcutChoice::Send(shortcut)) => {
                                send = Some(shortcut.keys.clone())
                            }
                            Some(stream_menu::ShortcutChoice::Edit(index)) => {
                                draft = stream_menu::Draft::edit(&shortcuts.data[index]);
                                next = Some(MenuPage::Editor);
                            }
                            Some(stream_menu::ShortcutChoice::Add) => {
                                draft = stream_menu::Draft::default();
                                next = Some(MenuPage::Editor);
                            }
                            None => {}
                        }
                    }
                    MenuPage::Editor => {
                        if let Some(saved) = edited_shortcuts.as_mut() {
                            match stream_menu::editor(ui, &mut draft, saved, focus_first) {
                                stream_menu::Edited::Stay => {}
                                done => editor_done = Some(done),
                            }
                        }
                    }
                    MenuPage::Commands => {
                        let mut focused_first = false;
                        for (index, name) in commands.iter().enumerate() {
                            if !name.is_empty() {
                                let resp = menu_style::action(ui, Icon::Terminal, name, None);
                                if focus_first && !focused_first {
                                    resp.request_focus();
                                    focused_first = true;
                                }
                                if resp.clicked() {
                                    next = Some(MenuPage::ConfirmCommand(index));
                                }
                            }
                        }
                        ui.add_space(nightjar_desktop_ui::theme::space::M);
                        let back = menu_style::action(ui, Icon::Back, "Back", None);
                        if focus_first && !focused_first {
                            back.request_focus();
                        }
                        if back.clicked() {
                            next = Some(MenuPage::Grid);
                        }
                    }
                    MenuPage::ConfirmCommand(index) => {
                        let name = commands.get(index).cloned().unwrap_or_default();
                        menu_style::text_block(ui, &format!("Run ‘{name}’ on the PC?"));
                        ui.horizontal(|ui| {
                            let yes = menu_style::button(ui, "Run command");
                            let no = menu_style::button(ui, "Cancel");
                            if focus_first {
                                no.request_focus();
                            }
                            if yes.clicked() {
                                run = Some(index);
                            }
                            if no.clicked() {
                                next = Some(MenuPage::Commands);
                            }
                        });
                    }
                }
            },
            |ui| {
                if page == MenuPage::Grid {
                    leave = stream_menu::dock_footer(ui, &dock, Some(back_hint.as_str()));
                }
            },
        );
        let acted = slid
            || kbps != self.overlay.bitrate_kbps
            || doctor_action.is_some()
            || audio_set.is_some()
            || !guest_actions.is_empty()
            || row_chosen.is_some()
            || shown.scrim_clicked
            || chosen.is_some()
            || confirmed.is_some()
            || leave.is_some()
            || send.is_some()
            || run.is_some()
            || next.is_some();
        self.overlay.bitrate_kbps = kbps;
        if slid {
            self.set_bitrate(kbps);
        }
        match doctor_action {
            Some(nightjar_desktop_ui::ui::doctor_card::Action::Apply(
                nightjar_policy::doctor_v2::Remedy::BitrateStepdown { target_kbps, .. },
            )) => {
                self.overlay.doctor_undo_kbps = Some(self.overlay.bitrate_kbps);
                self.set_bitrate(target_kbps);
            }
            Some(nightjar_desktop_ui::ui::doctor_card::Action::UndoBitrate) => {
                if let Some(kbps) = self.overlay.doctor_undo_kbps.take() {
                    self.set_bitrate(kbps);
                }
            }
            Some(_) => self.unavailable(),
            None => {}
        }
        if let Some((id, on)) = audio_set {
            self.set_host_audio(id, on);
        }
        for action in guest_actions {
            use nightjar_desktop_ui::stream_overlay_widgets::GuestUiAction;
            match action {
                GuestUiAction::Guest(action) => self.guest_action(action),
                GuestUiAction::CreateInvite => self.create_invite(),
                GuestUiAction::ResetInvite => {
                    self.overlay.guests.invite = crate::guests::Invite::None
                }
                GuestUiAction::Toast(text) => self.toast(text.to_owned()),
            }
        }
        match row_chosen {
            Some("controller_settings") if !self.overlay.settings_asked => {
                self.overlay.settings_asked = true
            }
            Some("controller_settings") => {
                // Disconnect: the game keeps running on the PC.
                self.end_stream(false, None);
                self.launcher.open_settings_section("Controller");
            }
            Some("picture") => self.menu_chosen(Chosen::Tile("overlay")),
            Some("reconnect") => self.reconnect(),
            _ => {}
        }
        if shown.scrim_clicked {
            self.close_menu();
        }
        if let Some(Chosen::Tile("bitrate")) = chosen {
            self.overlay.center.select(ctx, Module::Picture);
        } else if let Some(chosen) = chosen {
            self.menu_chosen(chosen);
        }
        if let Some((exit, yes)) = confirmed {
            self.menu_confirmed(exit, yes);
        }
        if let Some(leave) = leave {
            self.menu_leave(leave);
        }
        self.overlay.draft = draft;
        match editor_done {
            Some(stream_menu::Edited::Changed) => {
                if let Some(saved) = edited_shortcuts {
                    self.launcher.shortcuts = saved;
                    if let Err(e) = self.store.save_shortcuts(&self.launcher.shortcuts) {
                        logf!("saving shortcuts failed: {e}");
                    }
                }
                next = Some(MenuPage::Shortcuts);
            }
            Some(_) => next = Some(MenuPage::Shortcuts),
            None => {}
        }
        if let Some(keys) = send {
            self.close_menu();
            self.send_shortcut(&keys);
        }
        if let Some(index) = run {
            self.run_command(index);
            self.overlay.page = MenuPage::Commands;
            self.overlay.focus_first = true;
        }
        if let Some(page) = next {
            self.overlay.page = page;
            self.overlay.focus_first = true;
        }
        if acted {
            self.dirty = true;
        }
    }
}

/// Whether the live `"Poor connection"` HUD toast should be drawn; suppressed by default while
/// `hide_connection_warnings` is enabled (the Stream Doctor still receives `poor_connection`).
pub(super) fn should_show_poor_connection_toast(poor: bool, hide_warnings: bool) -> bool {
    poor && !hide_warnings
}
