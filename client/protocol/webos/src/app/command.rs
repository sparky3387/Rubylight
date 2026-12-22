//! Launcher UI command dispatch, host power/pairing requests, per-host/per-app record
//! persistence, and stream launch orchestration.

use std::time::Instant;

use nightjar_core::session::Interrupt;
use nightjar_desktop_ui::hosts_model::Apps;
use nightjar_desktop_ui::ui::{Command, ConnectingView, Dialog, Screen};

use crate::logf;
use crate::settings::StreamOptions;
use crate::stream::{self, LaunchIntent};

use super::{App, Connecting, Event, LaunchSpec, Launcher, UiHosts, send_event};

/// Check the same profile and selected PC override as the launcher's Wake up action.
pub(super) fn wake_allowed(launcher: &Launcher, model: &UiHosts, host: u64) -> bool {
    launcher.wake_enabled_for(model.get(host).map(|h| &h.record))
}

impl<'a> App<'a> {
    pub(super) fn toast(&mut self, text: String) {
        if self.streaming() {
            self.overlay.toast = Some((text, Instant::now()));
        } else {
            self.launcher.toast(text);
        }
        self.dirty = true;
    }

    pub(super) fn unavailable(&mut self) {
        self.toast("Not available on the TV.".to_owned());
    }

    pub(super) fn command(&mut self, command: Command) {
        match command {
            Command::Launch { host, app, resume }
            | Command::LaunchUnasked { host, app, resume } => self.launch(
                host,
                app,
                LaunchIntent {
                    resume_only: resume,
                    ..Default::default()
                },
            ),
            Command::StreamHereToo { host, app, resume } => self.launch(
                host,
                app,
                LaunchIntent {
                    join_running: true,
                    resume_only: resume,
                    ..Default::default()
                },
            ),
            Command::QuitAndLaunch { host, app, .. } => self.launch(
                host,
                app,
                LaunchIntent {
                    confirm_replace: true,
                    ..Default::default()
                },
            ),
            Command::ContinueHere { host, app } => self.launch(
                host,
                app,
                LaunchIntent {
                    resume_only: true,
                    continue_here: true,
                    ..Default::default()
                },
            ),
            Command::StreamTooAfterFailedMove { host, app } => self.launch(
                host,
                app,
                LaunchIntent {
                    join_running: true,
                    resume_only: true,
                    ..Default::default()
                },
            ),
            Command::ConfirmReplace => {
                if let Some(mut spec) = self.pending_replace.take() {
                    spec.intent.confirm_replace = true;
                    self.launch(spec.host, spec.app, spec.intent);
                }
            }
            Command::RetryLaunch => {
                if let Some(spec) = self.failed.take() {
                    self.launch(spec.host, spec.app, spec.intent);
                }
            }
            Command::CancelConnect => {
                if let Some(connecting) = self.connecting.take() {
                    connecting.interrupt.interrupt();
                    self.restore_pads();
                }
            }
            Command::QuitApp { host, .. } | Command::CloseGame(host) => {
                if let Some(uuid) = self.uuid_of(host) {
                    self.toast("Closing the game on the PC…".to_owned());
                    self.hosts.quit_app(&uuid);
                }
            }
            Command::Pair(host) => {
                if let Some(uuid) = self.uuid_of(host) {
                    let pin = nightjar_core::hosts::pairing::random_pin();
                    self.launcher.dialog = Dialog::Pairing {
                        host,
                        pin: pin.clone(),
                    };
                    self.hosts.pair(&uuid, pin);
                }
            }
            Command::CancelPair => {}
            Command::SleepOffer { host, ask } => self.power(host, ask, None, None),
            Command::Sleep {
                host,
                ask,
                token,
                at,
            } => {
                let at = self.handed_at(ask, at);
                self.power(host, ask, None, Some((token, at)));
            }
            Command::PcPowerOffer { host, ask, action } => {
                self.power(host, ask, Some(action), None)
            }
            Command::PcPower {
                host,
                ask,
                action,
                token,
                at,
            } => {
                let at = self.handed_at(ask, at);
                self.power(host, ask, Some(action), Some((token, at)));
            }
            Command::InstallUpdate { host } => {
                if let Some(uuid) = self.uuid_of(host) {
                    let name = self.host_name(host);
                    let client = self.hosts.client(&uuid);
                    let send = crate::power::sender(self.tx.clone());
                    std::thread::spawn(move || {
                        crate::power::install_update(client, uuid, name, |answer| {
                            send(answer);
                            crate::sdl::wake();
                        });
                    });
                }
            }
            Command::ApprovePairing {
                host,
                request,
                name,
                pin,
            } => {
                self.answer_pairing(host, request, name, Some(pin));
            }
            Command::DenyPairing {
                host,
                request,
                name,
            } => {
                self.answer_pairing(host, request, name, None);
            }
            Command::Unpair(host) => {
                if let Some(uuid) = self.uuid_of(host) {
                    self.hosts.unpair(&uuid);
                }
            }
            Command::Remove(host) => {
                if let Some(uuid) = self.uuid_of(host) {
                    self.hosts.remove(&uuid);
                    self.ids.remove(&uuid);
                }
                self.sync_model();
            }
            Command::Rename { host, alias } => {
                if let Some(uuid) = self.uuid_of(host) {
                    self.hosts.rename(&uuid, &alias);
                }
            }
            Command::AddHost(text) => {
                let text = text.trim().to_owned();
                if !text.is_empty() {
                    self.launcher.dialog = Dialog::None;
                    self.hosts.add_manual(text.clone());
                    self.launcher.toast(format!("Looking for a PC at {text}…"));
                }
            }
            Command::Wake(host) => {
                if !wake_allowed(&self.launcher, &self.model, host) {
                    self.launcher
                        .toast("Wake-on-LAN is turned off in Settings.".to_owned());
                    return;
                }
                if let Some(uuid) = self.uuid_of(host) {
                    self.hosts.wake(&uuid);
                    self.launcher.toast(
                        "Wake-on-LAN sent. The PC can take a minute to come online.".to_owned(),
                    );
                }
            }
            Command::CancelWake => {}
            Command::Refresh(host) | Command::ReadAppsAgain(host) => {
                if let Some(uuid) = self.uuid_of(host) {
                    self.hosts.refresh(&uuid);
                    self.hosts.load_apps(&uuid);
                }
            }
            Command::LoadApps(host) => {
                if matches!(self.model.get(host).map(|h| &h.apps), Some(Apps::NotLoaded)) {
                    self.load_apps(host);
                }
            }
            Command::OpenApps(host) => {
                if !matches!(self.model.get(host).map(|h| &h.apps), Some(Apps::Loaded(_))) {
                    self.load_apps(host);
                }
                self.launcher.open(Screen::Apps(host));
            }
            Command::RequestArt { host, app, version } => {
                let uuid = self.uuid_of(host);
                if let (Some(uuid), Some(h)) = (uuid, self.model.get_mut(host))
                    && let Some(version) = h.begin_art(app, &version)
                {
                    self.hosts.load_cover(&uuid, app, &version);
                }
            }
            Command::SaveSettings => {
                if let Err(e) = self.store.save_settings(&self.launcher.settings) {
                    logf!("saving settings failed: {e}");
                }
                self.pads.configure(&self.launcher.settings);
                self.pads_view = self.pads.view();
            }
            Command::ControllerSettings => {
                self.command(Command::SaveSettings);
                self.launcher.open(Screen::Controllers);
                if self.launcher.controller_key.is_empty()
                    && let Some(pad) = self.pads_view.pads.first()
                {
                    let (key, name) = (pad.key.clone(), pad.name.clone());
                    self.command(Command::EditController { key, name });
                }
            }
            Command::EditController { key, name } => {
                self.command(Command::SaveControllerMapping);
                self.launcher.controller_mapping =
                    self.pads.mappings.get(&key).cloned().unwrap_or_default();
                self.launcher.controller_mapping.name = name;
                self.launcher.controller_key = key;
            }
            Command::SaveControllerMapping => {
                if !self.launcher.controller_key.is_empty() {
                    let mut mappings = self.pads.mappings.clone();
                    mappings.insert(
                        self.launcher.controller_key.clone(),
                        self.launcher.controller_mapping.clone(),
                    );
                    if let Err(e) = self.store.save_controller_mappings(&mappings) {
                        self.launcher
                            .message("Could not save controller mapping", e.to_string());
                    }
                    self.pads.set_mappings(mappings);
                    self.pads_view = self.pads.view();
                }
            }
            Command::HostSettings(host) => {
                if let Some(h) = self.model.get(host) {
                    self.launcher.open_host_settings(host, h);
                }
            }
            Command::AppSettings { host, app } => {
                if let Some(h) = self.model.get(host) {
                    self.launcher.open_app_settings(host, h, app);
                }
            }
            Command::SaveHostSettings(_)
            | Command::SaveAppSettings(_)
            | Command::SetQuitOnLeave { .. }
            | Command::PinAddress { .. }
            | Command::WakeAddresses { .. } => {
                self.apply_record_command(command);
            }
            // A profile's own settings page, as the desktop opens it (desktop/src/app/command.rs).
            Command::ProfileSettings(id) => {
                if let Some(profile) = self.launcher.profiles.entries.iter().find(|p| p.id == id) {
                    let name = profile.name.clone();
                    let overrides = profile.settings.clone();
                    self.launcher.inherited_settings = self.launcher.settings.clone();
                    self.launcher.edit_settings =
                        overrides.apply(&self.launcher.inherited_settings);
                    self.launcher.edit_overrides = overrides;
                    self.launcher.inherited_from = Vec::new();
                    self.launcher.edit_name = format!("{name} settings");
                    self.launcher.go(Screen::ProfileSettings(id));
                }
            }
            Command::SaveProfile(id) => {
                // The page's changes go into the profile before it is written.
                let overrides = self.launcher.edit_overrides.clone();
                if let Some(profile) = self
                    .launcher
                    .profiles
                    .entries
                    .iter_mut()
                    .find(|p| p.id == id)
                {
                    profile.settings = overrides;
                }
                self.command(Command::SaveProfiles);
            }
            Command::SaveProfiles => {
                if let Err(e) = self.store.save_profiles(&self.launcher.profiles) {
                    logf!("saving profiles failed: {e}");
                    self.launcher
                        .message("Could not save profiles", e.to_string());
                }
            }
            Command::ToggleFavourite(entry) => {
                nightjar_policy::console::toggle_favourite(&mut self.launcher.favourites, entry);
                if let Err(e) = self.store.save_favourites(&self.launcher.favourites) {
                    logf!("saving favourites failed: {e}");
                }
            }
            Command::SetHidden { games, hidden } => {
                if nightjar_policy::console::set_hidden(
                    &mut self.launcher.hidden_games,
                    games,
                    hidden,
                ) && let Err(e) = self.store.save_hidden_games(&self.launcher.hidden_games)
                {
                    logf!("saving hidden games failed: {e}");
                }
            }
            Command::Shortcuts => self.launcher.open(Screen::Shortcuts),
            Command::SaveShortcuts => {
                if let Err(e) = self.store.save_shortcuts(&self.launcher.shortcuts) {
                    logf!("saving shortcuts failed: {e}");
                }
            }
            Command::SearchAgain => {
                self.launcher
                    .toast("Nightjar keeps looking for PCs on this network.".to_owned());
            }
            Command::Quit => self.quit = true,
            // Game facts, sign-in and the start screen are the desktop's: nothing to do here.
            Command::OpenOnStart(_)
            | Command::SetSignIn(_)
            | Command::SetGameInfoKeys(_)
            | Command::WantFacts(_)
            | Command::PinPassed
            | Command::PinCancelled => {}
            Command::OpenWebUi(url) => self.launcher.message("Open on another device", url),
            _ => self.unavailable(),
        }
    }

    fn host_name(&self, id: u64) -> String {
        self.model
            .get(id)
            .map(|h| h.display_name().to_owned())
            .unwrap_or_default()
    }

    /// The token time an offer kept, or the interface's monotonic copy of it.
    fn handed_at(
        &mut self,
        ask: u64,
        at: nightjar_desktop_ui::hosts_model::Handed,
    ) -> nightjar_core::hosts::power::Handed {
        self.handed
            .remove(&ask)
            .unwrap_or_else(|| nightjar_core::hosts::power::Handed::from_instant(at.0))
    }

    /// Asks the PC for a sleep (`action: None`) or power token, or spends one, on a worker.
    fn power(
        &mut self,
        host: u64,
        ask: u64,
        action: Option<nightjar_core::http::PcPower>,
        token: Option<(String, nightjar_core::hosts::power::Handed)>,
    ) {
        let Some(uuid) = self.uuid_of(host) else {
            return;
        };
        let name = self.host_name(host);
        let client = self.hosts.client(&uuid);
        let send = crate::power::sender(self.tx.clone());
        std::thread::spawn(move || {
            crate::power::run(client, uuid, ask, name, action, token, |answer| {
                send(answer);
                crate::sdl::wake();
            });
        });
    }

    /// Approves (with the PIN the device shows) or denies a device waiting to pair with the PC.
    fn answer_pairing(&mut self, host: u64, request: String, name: String, pin: Option<String>) {
        let Some(uuid) = self.uuid_of(host) else {
            return;
        };
        let client = self.hosts.client(&uuid);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let denied = pin.is_none();
            let result = client.and_then(|c| {
                match &pin {
                    Some(pin) => c.approve_pairing(&request, pin).map(|_| ()),
                    None => c.deny_pairing(&request).map(|_| ()),
                }
                .map_err(|e| e.to_string())
            });
            send_event(
                &tx,
                Event::PairingAnswer {
                    uuid,
                    request,
                    name,
                    denied,
                    result,
                },
            );
        });
    }

    /// A per-PC or per-game setting changed in the interface: written to `hosts.json`, which the
    /// engine's host manager then reads again.
    fn apply_record_command(&mut self, command: Command) {
        match command {
            // What the PC's or the game's settings page edited, into its record, as the desktop does.
            Command::SaveHostSettings(host) => {
                let overrides = &self.launcher.edit_overrides;
                if let Some(h) = self.model.get_mut(host) {
                    h.record.settings = (!overrides.is_empty()).then(|| overrides.clone());
                }
            }
            Command::SaveAppSettings(host) => {
                if let (Some(h), Some(app)) =
                    (self.model.get_mut(host), self.launcher.editing_app.as_ref())
                {
                    h.record.save_app_settings(
                        &app.uuid,
                        app.id,
                        self.launcher.edit_overrides.clone(),
                    );
                }
            }
            Command::SetQuitOnLeave {
                host,
                uuid,
                id,
                enabled,
            } => {
                if let Some(h) = self.model.get_mut(host) {
                    h.record.set_quit_on_leave(&uuid, id, enabled);
                }
            }
            Command::PinAddress { host, address } => {
                if let Some(h) = self.model.get_mut(host) {
                    h.record.pinned_address = address;
                }
            }
            Command::WakeAddresses { host, macs } => {
                if let Some(h) = self.model.get_mut(host) {
                    h.record.own_wake_macs = macs;
                }
            }
            _ => {}
        }
        let records: Vec<_> = self.model.list.iter().map(|h| h.record.clone()).collect();
        match self.store.save_hosts(&records) {
            Ok(()) => self.hosts.reload(),
            Err(e) => logf!("saving the PCs failed: {e}"),
        }
    }

    pub(super) fn launch(&mut self, host: u64, app_id: i32, intent: LaunchIntent) {
        if self.connecting.is_some() || self.running.is_some() {
            return;
        }
        let Some(h) = self.model.get(host) else {
            return;
        };
        let Some(uuid) = self.uuid_of(host) else {
            return;
        };
        let app = match &h.apps {
            Apps::Loaded(apps) => apps.iter().find(|a| a.id == app_id).cloned(),
            _ => None,
        };
        let Some(app) = app else {
            self.launcher.message(
                "Can’t start",
                "The game is not in the PC’s list. Load the games again.",
            );
            return;
        };
        let Some(address) = self.hosts.address(&uuid) else {
            return;
        };
        // The PC's and the game's own settings over the shared ones, as the desktop starts them.
        let mut settings = h.record.settings(&self.launcher.settings);
        if let Some(overrides) = h.record.app_settings(&app.uuid, app.id) {
            settings = overrides.apply(&settings);
        }
        let mut options =
            StreamOptions::from_settings(&settings, self.launcher.display, self.multichannel);
        let is_legacy_ndl = crate::ndl::media_path() == crate::ndl::MediaPath::Legacy;
        let legacy_adjusted = is_legacy_ndl && options.limit_to_legacy_for(&settings);
        // Chosen on another device: the TV has no PyroWave decoder, and says so (below).
        let pyrowave = settings.codec.is_pyrowave();
        let (width, height, fps, bitrate_kbps) = (
            options.width,
            options.height,
            options.fps,
            options.bitrate_kbps,
        );
        // The controllers and mouse/keyboard modes follow this PC's and game's own settings.
        self.pads.configure(&settings);
        self.stream_mouse_mode = settings.mouse_mode;
        self.stream_capture_system_keys = settings.capture_system_keys;
        logf!(
            "launch {} on {}: {}x{}@{} {} kbps {}",
            app.name,
            h.display_name(),
            options.width,
            options.height,
            options.fps,
            options.bitrate_kbps,
            options.codec_name()
        );
        self.next_session_id += 1;
        let session_id = self.next_session_id;
        let interrupt = Interrupt::default();
        self.connecting = Some(Connecting {
            session_id,
            view: ConnectingView {
                app: app.name.clone(),
                host: h.display_name().to_owned(),
                stage: "Connecting".to_owned(),
                host_id: host,
                app_id,
                notice: None,
            },
            interrupt: interrupt.clone(),
            launch: LaunchSpec {
                host,
                app: app_id,
                intent,
            },
            pending_events: Vec::new(),
        });
        let request = stream::Request {
            session_id,
            uuid: uuid.clone(),
            address,
            app,
            options,
            gamepad_mask: self.pads.launch_mask(),
            intent,
        };
        stream::start(
            self.hosts.selected_client(&uuid),
            request,
            self.tx.clone(),
            interrupt,
        );
        // One toast shows at a time, so what the start has to say goes in one.
        let mut notices = Vec::new();
        if legacy_adjusted {
            logf!(
                "legacy NDL v1 path: adjusted stream to {}x{}@{} H.264 stereo at {} kbps",
                width,
                height,
                fps,
                bitrate_kbps
            );
            notices.push("This TV’s legacy decoder supports H.264 up to 1080p60 with stereo audio; stream settings were adjusted to match.");
        } else if !is_legacy_ndl
            && self.legacy_panel_limits
            && (settings.width == 0 || settings.height == 0 || settings.fps == 0)
        {
            logf!("panel: older webOS TV caps Native at 1080p and Automatic at 60 fps");
            notices.push("On older webOS TVs, Native uses up to 1080p and Automatic up to 60 fps. Choose a resolution or frame rate in Settings to change it.");
        }
        if pyrowave && !legacy_adjusted {
            logf!("codec: PyroWave needs a GPU decoder this TV lacks; this stream uses Automatic");
            notices.push("PyroWave isn’t available on a TV: this stream uses Automatic.");
        }
        // Above 4K60 the TV's decoder may fall behind: logged at every start, toasted only when
        // stream warnings are opted in.
        if nightjar_desktop_ui::ui::tv_stream::stream_may_fall_behind(width, height, fps) {
            logf!("stream {width}x{height}@{fps} is above 4K60: the decoder may fall behind");
            notices.push(nightjar_desktop_ui::ui::tv_stream::fall_behind_warning());
        }
        // Always surface forced legacy setting adjustments even if connection warnings are hidden.
        if let Some(text) = pre_stream_warning_toast(
            settings.hide_connection_warnings && !legacy_adjusted,
            &notices,
        ) {
            self.toast(text);
        }
        self.dirty = true;
    }
}

/// Joins pre-stream warning notices into a toast only when warnings are explicitly enabled.
pub(super) fn pre_stream_warning_toast(hide_warnings: bool, notices: &[&str]) -> Option<String> {
    (!hide_warnings && !notices.is_empty()).then(|| notices.join(" "))
}
