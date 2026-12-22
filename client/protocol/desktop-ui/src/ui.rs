//! The launcher: PCs, pairing, apps, settings, and launch card. Collects [`Command`]s for `App::command`.

mod about;
mod cards;
mod chrome;
mod color_lut;
pub mod control_center;
pub mod control_center_cards;
mod controller_studio;
#[cfg(any(feature = "demo-library", test))]
pub mod demo;
#[allow(
    dead_code,
    reason = "generated: every token is listed, the pages use them as they are redesigned"
)]
pub(crate) mod design_tokens;
mod destinations;
mod dialogs;
pub mod doctor_card;
pub mod feedback_hook;
pub mod files;
mod first_run;
mod game;
mod game_detail_cards;
pub mod glass;
mod hdr_calibration;
mod help;
mod hero_stage;
mod home;
mod host_details_limiter;
pub mod hub_conflict;
mod icons;
mod latency_bench;
pub mod launch_curtain;
mod launch_scene;
mod library;
mod navigation;
pub mod numpad;
pub mod onscreen_pad;
mod pages;
pub mod party_audio;
pub mod pc_keyboard;
pub(crate) mod pcs;
pub mod viewport_scale;
pub use pcs::{DvrClipSource, DvrClips};
mod popover;
pub mod radial_wheel;
pub mod safe_area;
mod search;
mod settings;
pub use settings::ios::touch_mode_name;
mod settings_previews;
mod spring;
mod store_badges;
pub mod stream_hud;
mod types;
mod widgets;
pub mod work;

use egui::{
    Align, Align2, Color32, CornerRadius, Frame, Id, Key, Layout, Margin, Pos2, Rect, Response,
    RichText, Sense, Stroke, StrokeKind, TextureHandle, Ui, UiBuilder, Vec2, pos2, vec2,
};

use crate::config::{
    AudioChannels, CONTROL_CENTER_SCALE_STEPS, CardSize, CodecPreference, DecoderPreference,
    ErrorCorrection, HomeEnumLabel, HomeGroup, HomeLayout, HomeOrder, HostDisplay, Language,
    MouseMode, Overrides, Profiles, ReduceMotion, Settings, UI_ZOOM_STEPS, WindowMode, step_zoom,
};
use crate::console::{self, EndAction, GameState, Source};
use crate::hosts::{Apps, Art, Handed, Host, Hosts, PcPowerStep, Reach, SleepStep, UpdateStep};
use crate::stream_types::{
    Display, pyrowave_bitrate_warning, stream_mode, stream_mode_default_bitrate,
};
use crate::strings::{en, tr, trf};
use crate::theme::*;
pub use about::SOURCE as ABOUT_SOURCE;
use cards::*;
pub(crate) use chrome::{BACK_SIZE, PAGE_TITLE};
use dialogs::*;
pub use hdr_calibration::{HdrCalibrationNotice, calibration_notice};
pub use launch_scene::settings_line;
use library::*;
pub use library::{
    asked_start, at_sentence_start, join_target, playing_elsewhere, policy_role, running_name,
};
use nightjar_policy::http::PcPower;
pub use settings::{DISPLAY_CHOICES, pick_display_choice};
use widgets::*;
pub use widgets::{Combo, Tone};
pub(crate) use widgets::{
    DIALOG_MARGIN, ToTop, column, focus_ring, focus_ring_around, glass_behind, group_row,
    lift_shapes, name_for_readers, page_scroll_from, pin_key, pin_slots, primary_button,
    quiet_button, round_button, row, section, toggle,
};
/// The TV's warning for a stream above what its decoder is known to keep up with.
pub mod tv_stream {
    pub use super::settings::{
        decoder_falling_behind_warning, fall_behind_warning, stream_may_fall_behind,
    };
}
pub(crate) use icons::Icon;
use navigation::{destination_icon, page_area};
pub use types::{
    Command, ConnectingView, DESTINATIONS, Dialog, GUIDES, HubConflictChoice, McpBridgeStatus,
    Screen, UpdateCheckStatus, View, WakeAvailability, WakeRelayView, WakingView,
};

pub struct Launcher {
    pub screen: Screen,
    pub dialog: Dialog,
    /// The current connection attempt is recovering a stream that was already running.
    pub reconnecting: bool,
    pub settings: Settings,
    pub profiles: Profiles,
    pub network: crate::network_types::Network,
    pub ssid_supported: bool,
    home_wifi_name: String,
    /// Every PC's library merged, kept while the PCs and the hidden games are what it was made from.
    pub(crate) library: console::LibraryMemo,
    pub edit_settings: Settings,
    pub inherited_settings: Settings,
    pub edit_overrides: Overrides,
    /// The layers under the one being edited that can give an unchecked row its value, from the
    /// top, with what the row then says: the PC and the profile in use for a game, the profile
    /// for a PC, none for a profile.
    pub inherited_from: Vec<(Overrides, String)>,
    pub editing_app: Option<nightjar_policy::http::App>,
    pub edit_name: String,
    pub settings_dirty: bool,
    /// The settings page's open section, search and pending Reset all.
    settings_view: settings::SettingsView,
    /// The settings page where Custom… was chosen for the resolution and for the frame rate: its
    /// row shows there even at a preset, until a preset is chosen.
    custom_size: Option<Screen>,
    custom_fps: Option<Screen>,
    pub controller_key: String,
    /// Drawn on a TV (the webOS and Apple TV apps): Settings leaves out what only the desktop app
    /// does (`settings::tv`).
    pub tv: bool,
    /// Drawn on iOS / iPadOS: Settings hides desktop-only rows and exposes mobile touch,
    /// orientation, on-screen controls, and haptics settings (`settings::ios`).
    pub ios: bool,
    pub controller_mapping: crate::gamepad_types::Mapping,
    pub controller_test: bool,
    /// Physical pad and start time for leaving input capture without a keyboard.
    test_exit_hold: Option<(u8, f64)>,
    /// The device in the hand: what the button hints name.
    pub input_source: crate::input_source::InputSource,
    pub shortcuts: crate::shortcuts::Shortcuts,
    /// Games streamed before, latest first.
    pub recents: Vec<crate::config::Recent>,
    /// Starred games, newest star first.
    pub favourites: Vec<crate::config::Favourite>,
    /// The game chosen for "Startup screen".
    pub open_game: Option<crate::config::OpenGame>,
    /// Whether Nightjar starts at sign-in; None hides the row (no way to set it here).
    pub sign_in: Option<bool>,
    /// The games hidden on this device (hidden-games.json).
    pub hidden_games: Vec<crate::config::Favourite>,
    /// A PC's library page lists its hidden games too.
    show_hidden_apps: bool,
    logo: Option<TextureHandle>,
    focus_screen: bool,
    focus_dialog: bool,
    /// This frame's Escape came from a controller's B, which alone asks to close Nightjar where Back ends.
    pad_back: bool,
    /// The last Sleep PC token request's number.
    sleep_asks: u64,
    /// Messages that came while the user was busy with another dialog, shown once it closes.
    queued: std::collections::VecDeque<Dialog>,
    settings_return: Screen,
    /// Where Back goes: the screens left by moving forward, with the item that had focus.
    trail: Vec<(Screen, Option<String>)>,
    /// The item with focus on the current screen, by its key.
    focused_key: Option<String>,
    /// Where the open menu (PC options, a game's menu) is anchored.
    menu_anchor: Anchor,
    host_menu_page: HostMenuPage,
    /// The All games page's filter.
    library_filter: console::LibraryFilter,
    /// All games' genre and length filters, from IGDB's facts; None shows every game.
    genre_filter: Option<String>,
    length_filter: Option<nightjar_policy::game_info::library::Length>,
    /// Currently open inverted filter/sort popover on All games, if any.
    pub(crate) library_popover: Option<LibraryPopover>,
    /// The SteamGridDB and IGDB keys as Settings → Advanced edits them; taken in when a field is left.
    pub game_info_keys: nightjar_policy::game_info::job::Keys,
    /// The item to focus when the screen is drawn again after Back.
    restore_key: Option<String>,
    /// The cards a menu's Hide can take off this frame's screen, in the order drawn, with their game.
    cards: Vec<(String, String)>,
    /// Some PC has games to show, so Home has something on it: a native library, or the app list
    /// of a PC without one.
    home_ready: bool,
    /// No PC is known yet: Home is the PCs' first run (`Launcher::ui`).
    no_pcs: bool,
    /// Resolve the successful pairing's name from the current PC list on arrival.
    paired_notice: Option<u64>,
    /// Some PC has a native library: Home is where Back ends. App lists alone leave that to the
    /// list of PCs, as on Android.
    home_root: bool,
    /// The width the header's actions took last frame, to keep them at the right edge.
    header_width: f32,
    /// The game Home is about; the chrome's PC capsule speaks of its PC.
    hero: Option<home::Hero>,
    /// Current, eligible Work page only. The local preference lives on the PC record.
    work_host: Option<u64>,
    /// Only a check requested here should keep the Work action busy during a native read.
    work_check: Option<u64>,
    /// Origin for a controller step between paints. Only the live host can
    /// accept the choice, and every frame resolves eligibility afresh.
    home_tabs: Option<(Screen, u64)>,
    workspace_panel: crate::workspaces::WorkspacePanel,
    /// Nightjar 8.0 Work destination state (sub-tabs, search, drafts, confirmation dialogs).
    pub work_ui: work::WorkUiState,
    /// Typed Work intents emitted by `work_ui` for `nightjar-desktop` to dispatch.
    work_intents: Vec<work::HostWorkIntent>,
    /// The top bar's search field is open on All games, with these words.
    search_open: bool,
    search_focus: bool,
    /// All games was opened for the search, so leaving the search leaves it too.
    search_pushed: bool,
    library_query: String,
    /// How far under the chrome this page's content scrolls: an item revealed rests below it.
    scroll_inset: f32,
    /// How far Home has scrolled, for the scrim under the chrome.
    page_scrolled: f32,
    /// The stream menu's demo page, over its still.
    #[cfg(any(test, feature = "demo-library"))]
    pub demo_menu: Option<demo::DemoMenu>,
    #[cfg(any(test, feature = "demo-library"))]
    demo_video: Option<egui::TextureHandle>,
    /// The focus went up into the chrome: Home goes back to its start beneath it.
    page_to_top: bool,
    /// Back was used on the page header this frame.
    back_pressed: bool,
    /// The PC whose empty list is being read again: its page holds still until the answer.
    refreshing_empty: Option<u64>,
    /// The first run shows a found PC: when it first does, its Pair takes the focus.
    found_shown: bool,
    /// Play pressed before the PC's app list arrived: it starts when the list lands.
    pending_play: Option<library::PendingPlay>,
    /// Where the page's Back has its slot this frame: None on a page without one.
    back_slot: Option<f32>,
    /// The display's tearing support, for the VRR setting's note.
    pub tearing_supported: bool,
    /// A display of this computer shows HDR, read once when SDL starts (`sdl::any_display_hdr`).
    /// The simple layer's HDR Auto turns HDR on only when this is true; a test's launcher has none.
    pub hdr_display: bool,
    /// Re-reads `hdr_display` when the settings page opens (SDL is live; a test leaves this None).
    pub hdr_display_probe: Option<fn() -> bool>,
    /// `hdr_display` was read again for Home's setup card, once a run.
    setup_card_probed: bool,
    /// Where focus was when Up or Down was last pressed with the setup card on Home: a move from
    /// there across the card stops on its close button.
    setup_card_from: Option<Rect>,
    /// The renderer's Direct3D 11 device, which the PyroWave GPU decoder's settings probe runs on.
    pub gpu_device: Option<usize>,
    pub display: Display,
    /// The display's fullscreen modes in SDL's order, for fractional V-Sync's note (Windows' Fullscreen takes one); empty when unknown.
    pub fullscreen_modes: Vec<settings::FullscreenMode>,
    pub identity_ready: bool,
    /// Why this device's pairing key could not be read, when it could not: the first-run page says
    /// it instead of waiting for a key that will not come.
    pub identity_error: Option<String>,
    /// What this PC's power allows (`power::probe`): the Close Nightjar question offers these.
    /// Empty until known.
    pub power: Vec<crate::power_types::Offer>,
    /// The system's preferred languages, for the Language setting's default.
    pub system_languages: Vec<String>,
    /// Non-Latin-1 scripts required by shown PC names and game titles, cached by host/library signature.
    title_scripts: (u64, crate::theme::ScriptSet),
    /// The look and motion egui's style was last built for.
    look: Option<(crate::theme::Look, bool)>,
    /// Whether the system asks for light apps (`sdl::system_light`), for the System theme: the main
    /// loop keeps it current.
    pub system_light: bool,
    /// SDL can show an on-screen keyboard here (`SDL_HasScreenKeyboardSupport`), for Keyboard follows
    /// text fields' note; the main loop sets it.
    pub screen_keyboard: bool,
    /// SDL runs on a Wayland desktop, for HDR brightness follows the desktop's note.
    pub wayland: bool,
    /// The details page's remote access check.
    pub remote: crate::host_page::RemoteAccess,
    /// The details page's shared folder browser.
    pub folders: crate::folders_page::SharedFolders,
    /// The details page's Stream DVR clips browser (list, save to device, delete).
    pub dvr_clips: pcs::DvrClips,
    /// The details page's list of Nucleus Co-op sessions.
    pub coop: crate::coop_page::CoopSessions,
    /// The Files page and its transfers.
    pub files: files::Files,
    /// The latency benchmark page's test and results (`crate::latency_bench`); app/launcher.rs feeds it.
    pub latency_bench: crate::latency_bench_state::Bench,
    /// Per-display HDR calibration store (`hdr-calibration.json`).
    pub hdr_calibration_store: nightjar_policy::hdr_calibration::CalibrationStore,
    /// Per-display 3D LUT color calibration store (`color-luts.json`).
    pub color_lut_store: nightjar_policy::color_lut::ColorLutStore,
    /// Last plain-English `.cube` import/save error displayed inside the Color LUT modal.
    pub color_lut_error: Option<String>,
    /// Whether the active display's `(sdr, hdr)` assigned `.njlut` asset file is missing on disk.
    pub color_lut_missing_assets: (bool, bool),
    /// Renderer/mode note shown when 3D LUT calibration cannot run on the active renderer.
    pub color_lut_renderer_note: Option<String>,
    /// Active 3-step interactive HDR calibration wizard state.
    pub hdr_calibration: nightjar_policy::hdr_calibration::CalibrationSession,
    /// Normalized display id (`DisplayMatcher::id`) for the window's active monitor.
    pub current_display_id: String,
    /// Human-readable display name for the window's active monitor.
    pub current_display_name: String,
    /// True while SDL or direct KMS HDR planes are presenting true HDR output for `Screen::HdrCalibration`.
    pub hdr_calibration_output_hdr: bool,
    /// Fallback notice shown under the calibration badge when `hdr_calibration_output_hdr` is false.
    pub hdr_calibration_notice: HdrCalibrationNotice,
    /// A short notice over the launcher, such as the game quitting after leaving its stream.
    toast: Option<(String, std::time::Instant)>,
    /// Only explicit checks of an unreachable PC get a result, even if they finish between frames.
    pc_rechecks: Vec<pcs::Recheck>,
    /// The PIN lock; None in tests that do not look at it.
    pub pin: Option<crate::pin_ui::PinLock>,
    /// Live status of the desktop LAN wake relay, fed by `App`.
    pub wake_relay: WakeRelayView,
    /// Live status of the local MCP IPC bridge, fed by `App`.
    pub mcp_bridge_status: McpBridgeStatus,
    /// Per-pad hardware rumble capability (`pad.key -> supported`), fed by `App` for Controller Studio.
    pub pad_rumble_support: std::collections::BTreeMap<String, bool>,
    /// Live status of manual/automatic update checks, fed by `App`.
    pub update_status: UpdateCheckStatus,
}

const CONTENT_MAX: f32 = 1760.0;
/// Seconds a pairing link's question shows before Pair can be chosen.
const PAIR_LINK_DELAY: f64 = 1.0;
/// The column of settings rows takes what the page gives it up to this, so that on a very wide
/// window a row's label and its control stay in one glance. No window under about 1400 reaches it.
pub(crate) const SETTINGS_W: f32 = 1300.0;

/// The monitor's height in egui points, with the OS scale divided out (`gui::Gui` fills
/// `monitor_size` from the window's display). Where the platform reports none, the window's own
/// screen rect stands in; with neither, Auto stays at 100 %.
fn auto_zoom_now(ctx: &egui::Context) -> u32 {
    let (height, os_scale) = ctx.input(|i| {
        let viewport = i.viewport();
        let height = viewport
            .monitor_size
            .or_else(|| viewport.outer_rect.map(|rect| rect.size()))
            .map(|size| size.y);
        (height, viewport.native_pixels_per_point.unwrap_or(1.0))
    });
    viewport_scale::auto_percent(height, os_scale)
}

impl Launcher {
    /// Whether this platform and display offer VRR in the settings UI: matches `startup.rs`,
    /// where Linux checks DRM `vrr_capable` (plus opt-in GR10 dock recovery), Windows queries the
    /// DXGI swap chain, macOS requires a variable display + `NIGHTJAR_MAC_VRR=1`, and iOS leaves
    /// `tearing_supported` off.
    pub(in crate::ui) fn vrr_offered_for(tearing_supported: bool) -> bool {
        tearing_supported
    }

    /// Whether the current display actually supports VRR right now (without Linux dock-recovery
    /// opt-in overriding a negative connector capability check).
    pub(in crate::ui) fn vrr_capable(&self) -> bool {
        Self::vrr_offered_for(self.tearing_supported)
    }

    pub fn new(
        settings: Settings,
        profiles: Profiles,
        shortcuts: crate::shortcuts::Shortcuts,
        display: Display,
    ) -> Self {
        let more_settings = settings.settings_more_open;
        let more_sections = settings.settings_more_sections.clone();
        Self {
            screen: Screen::Hosts,
            dialog: Dialog::None,
            settings,
            profiles,
            network: crate::network_types::Network::default(),
            ssid_supported: crate::network_types::SSID_SUPPORTED,
            home_wifi_name: String::new(),
            library: console::LibraryMemo::default(),
            edit_settings: Settings::default(),
            inherited_settings: Settings::default(),
            edit_overrides: Overrides::default(),
            inherited_from: Vec::new(),
            editing_app: None,
            edit_name: String::new(),
            settings_dirty: false,
            settings_view: settings::SettingsView::remembered(more_settings, &more_sections),
            custom_size: None,
            custom_fps: None,
            controller_key: String::new(),
            tv: cfg!(target_os = "tvos"),
            ios: cfg!(target_os = "ios"),
            controller_mapping: crate::gamepad_types::Mapping::default(),
            controller_test: false,
            test_exit_hold: None,
            input_source: crate::input_source::InputSource::None,
            shortcuts,
            recents: Vec::new(),
            favourites: Vec::new(),
            open_game: None,
            sign_in: None,
            hidden_games: Vec::new(),
            show_hidden_apps: false,
            logo: None,
            focus_screen: true,
            focus_dialog: false,
            reconnecting: false,
            pad_back: false,
            sleep_asks: 0,
            queued: Default::default(),
            settings_return: Screen::Hosts,
            trail: Vec::new(),
            focused_key: None,
            menu_anchor: Anchor::Center,
            host_menu_page: HostMenuPage::Main(None),
            library_filter: console::LibraryFilter::All,
            genre_filter: None,
            length_filter: None,
            library_popover: None,
            game_info_keys: Default::default(),
            restore_key: None,
            cards: Vec::new(),
            home_ready: false,
            no_pcs: false,
            paired_notice: None,
            home_root: false,
            header_width: 0.0,
            hero: None,
            work_host: None,
            work_check: None,
            home_tabs: None,
            workspace_panel: Default::default(),
            work_ui: Default::default(),
            work_intents: Vec::new(),
            search_open: false,
            search_focus: false,
            search_pushed: false,
            library_query: String::new(),
            scroll_inset: 0.0,
            page_scrolled: 0.0,
            #[cfg(any(test, feature = "demo-library"))]
            demo_menu: None,
            #[cfg(any(test, feature = "demo-library"))]
            demo_video: None,
            page_to_top: false,
            back_pressed: false,
            refreshing_empty: None,
            found_shown: false,
            pending_play: None,
            back_slot: None,
            tearing_supported: false,
            hdr_display: false,
            hdr_display_probe: None,
            setup_card_probed: false,
            setup_card_from: None,
            gpu_device: None,
            display,
            fullscreen_modes: Vec::new(),
            identity_ready: false,
            identity_error: None,
            power: Vec::new(),
            system_languages: Vec::new(),
            title_scripts: (0, crate::theme::ScriptSet::default()),
            look: None,
            system_light: false,
            screen_keyboard: false,
            wayland: false,
            remote: Default::default(),
            folders: Default::default(),
            dvr_clips: Default::default(),
            coop: Default::default(),
            files: Default::default(),
            latency_bench: Default::default(),
            hdr_calibration_store: Default::default(),
            color_lut_store: Default::default(),
            color_lut_error: None,
            color_lut_missing_assets: (false, false),
            color_lut_renderer_note: None,
            hdr_calibration: Default::default(),
            current_display_id: "default".into(),
            current_display_name: String::new(),
            hdr_calibration_output_hdr: false,
            hdr_calibration_notice: HdrCalibrationNotice::None,
            toast: None,
            pc_rechecks: Vec::new(),
            pin: None,
            wake_relay: WakeRelayView::default(),
            mcp_bridge_status: McpBridgeStatus::Stopped,
            pad_rumble_support: std::collections::BTreeMap::new(),
            update_status: UpdateCheckStatus::Idle,
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, view: View<'_>) -> Vec<Command> {
        let mut commands = Vec::new();
        let ctx = ui.ctx().clone();
        feedback_hook::set_sounds_enabled(&ctx, self.settings.ui_sounds);
        numpad::set_pad_active(
            &ctx,
            matches!(self.input_source, crate::input_source::InputSource::Pad(_)),
        );
        if self.zoom_keys(&ctx) {
            commands.push(Command::SaveSettings);
        }
        self.sync_look(&ctx, view.hosts);
        // What had focus before this frame: a TV's arrows go from it (`gui::tv_focus`).
        let focus_before = ctx.memory(|m| m.focused());
        // A TV never leaves nothing focused, or the remote has nothing to move from: egui drops
        // focus on Escape (an Apple TV's Menu) and with a list's option when the list closes. Focus
        // goes back at once to the page's item it was last on (what opened the list or menu); with
        // that gone, a press puts it on the page's or dialog's first item, and does only that (a
        // controller's first press does the same, `controller_key`).
        if cfg!(target_os = "tvos") {
            let last_id = Id::unique("tv-last-focus");
            match focus_before {
                // A page's or the chrome's item, not a list's option or a menu's row: those are
                // gone once it closes, and focus goes back to what opened it.
                Some(id)
                    if ctx
                        .read_response(id)
                        .is_some_and(|r| r.layer_id.order <= egui::Order::Middle) =>
                {
                    ctx.data_mut(|d| d.insert_temp(last_id, id));
                }
                Some(_) => {}
                None => {
                    let pressed = ctx.input(|i| {
                        i.events.iter().any(|e| {
                            matches!(
                                e,
                                egui::Event::Key {
                                    key: Key::ArrowUp
                                        | Key::ArrowDown
                                        | Key::ArrowLeft
                                        | Key::ArrowRight
                                        | Key::Enter,
                                    pressed: true,
                                    ..
                                }
                            )
                        })
                    });
                    let last = ctx
                        .data(|d| d.get_temp::<Id>(last_id))
                        .filter(|id| ctx.read_response(*id).is_some());
                    if !egui::Popup::is_any_open(&ctx) && (pressed || last.is_some()) {
                        // Back at once on what opened the list or menu that closed; a press
                        // with that gone puts it on the page's or dialog's first item.
                        match last {
                            Some(id) => ctx.memory_mut(|m| {
                                m.request_focus(id);
                                m.move_focus(egui::FocusDirection::None);
                            }),
                            None if matches!(self.dialog, Dialog::None) => self.focus_screen = true,
                            None => self.focus_dialog = true,
                        }
                        ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter));
                    }
                }
            }
        }
        if self.screen == Screen::HdrCalibration {
            self.hdr_calibration_overlay(&ctx, &mut commands);
            self.draw_toast(&ctx);
            return commands;
        }
        #[cfg(any(test, feature = "demo-library"))]
        if let Some(menu) = self.demo_menu {
            self.demo_stream_menu(ui, menu);
            return commands;
        }
        // A check whose page was left is cancelled here. Settings opened over the page does not
        // leave it: Back returns to the page and its check.
        // The newest page is the one Back returns to: the trail ends with the latest.
        let page = std::iter::once(&self.screen)
            .chain(self.trail.iter().rev().map(|(screen, _)| screen))
            .find_map(|screen| match screen {
                Screen::HostDetails(id) => Some(*id),
                _ => None,
            });
        self.remote.poll(page);
        self.folders.poll(page);
        if let Some(toast) = self.dvr_clips.poll(page) {
            self.toast(toast);
        }
        // A co-op join that went through streams its slot: the session's entry, launched as any.
        if let Some((host, app)) = self.coop.poll(page) {
            commands.push(Command::Launch {
                host,
                app,
                resume: false,
            });
        }
        // Likewise a Files page that was left goes, once its transfers are done and a failure among
        // them has been shown.
        let files = std::iter::once(&self.screen)
            .chain(self.trail.iter().rev().map(|(screen, _)| screen))
            .find_map(|screen| match screen {
                Screen::Files(id) => Some(*id),
                _ => None,
            });
        self.files.poll(files);
        // The PIN screen and the PIN lock page cover the launcher while they are up. The polls
        // above run under them, so a check, transfer or join in flight still ends or is cancelled.
        if let Some(pin) = &mut self.pin {
            let pcs: Vec<(String, String)> = view
                .hosts
                .list
                .iter()
                .map(|h| (h.record.unique_id.clone(), h.display_name().to_owned()))
                .collect();
            if pin.up() {
                ui.painter().rect_filled(ctx.content_rect(), 0.0, *NIGHT);
            }
            if pin.ui(ui, &pcs, &mut commands) {
                return commands;
            }
        }
        self.update_pc_rechecks(&ctx, view.hosts);
        if let Some(pc) = self.paired_notice.take().and_then(|id| view.hosts.get(id)) {
            self.toast(trf("Paired with {}", &[&pc.display_name()]));
        }
        let sources: Vec<Source> = view.hosts.list.iter().map(Source::of).collect();
        self.home_ready = console::has_library(&sources);
        self.no_pcs = view.hosts.list.is_empty();
        self.home_root = console::has_native_library(&sources);
        // With a menu, inverted popover, or controller numpad open, Escape (B) only closes it.
        if self.screen != Screen::AllGames {
            self.library_popover = None;
        }
        let menu_open = egui::Popup::is_any_open(&ctx);
        let popover_open = self.library_popover.is_some();
        let numpad_open = numpad::is_open(&ctx);
        let work_dialog_open = self.work_ui.has_open_dialog();
        let escape = ctx.input(|i| i.key_pressed(Key::Escape))
            && !menu_open
            && !popover_open
            && !numpad_open
            && !work_dialog_open;
        let pad = std::mem::take(&mut self.pad_back);
        // From Play until the stream takes the window, or a failed start's card: the launch scene
        // covers the launcher whole.
        if self.scene_up(&view) {
            self.launch_scene(ui, &view, escape, &mut commands);
            self.button_hints(&ctx, &view);
            self.draw_toast(&ctx);
            return commands;
        }
        // On a settings page and on All games, Escape leaves the search before the page.
        if escape
            && view.connecting.is_none()
            && view.waking.is_none()
            && !(matches!(self.dialog, Dialog::None)
                && (self.escape_search() || self.escape_library_search()))
        {
            feedback_hook::report(&ctx, nightjar_policy::ui_feedback_contract::Event::Back);
            self.back(&mut commands, pad);
        } else if view.connecting.is_none() && view.waking.is_none() {
            self.help_keys(&ctx, &mut commands);
        }
        if self.screen == Screen::Hosts
            && matches!(self.dialog, Dialog::None)
            && view.connecting.is_none()
            && view.waking.is_none()
            && ctx.input(|i| i.modifiers.command && i.key_pressed(Key::N))
        {
            self.add_host_dialog();
        }
        let logo = self.logo(&ctx);
        let full = ui.max_rect();
        // Home's hero is known before anything is drawn: the backdrop and the chrome speak of it.
        let mut home_data =
            (self.screen == Screen::Home).then(|| home::HomeData::gather(self, &sources));
        if let Some(data) = &home_data {
            self.hero.clone_from(&data.hero);
        }
        // Home has nothing to say with no PCs: the first run is on PCs, where they are found.
        if self.screen == Screen::Home && view.hosts.list.is_empty() {
            self.go(Screen::Hosts);
        }
        self.sync_destination(ui, &view);
        self.layout_destination_bar(&ctx, &view);
        ui.painter().rect_filled(full, 0.0, *NIGHT);
        let (left, right) = chrome::page_margins(&ctx, full.width());
        let content = Rect::from_min_max(
            Pos2::new(full.left() + left, full.top() + chrome::page_top(&ctx)),
            Pos2::new(
                full.right() - right,
                full.bottom() - 16.0 - chrome::home_footer_height(&ctx),
            ),
        );
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(content)
                .layout(Layout::top_down(Align::Min)),
        );
        let ui = &mut child;
        self.cards.clear();
        let blocked = self.centered_dialog()
            || numpad_open
            || view.connecting.is_some()
            || view.waking.is_some();
        // Screens take focus only when nothing covers them.
        let held_focus = self.focus_screen;
        if blocked {
            self.focus_screen = false;
        }
        let brand = self.top_bar(ui, &view, blocked, &mut commands);
        self.settle_play(&view, &sources, &mut commands);
        self.back_slot = None;
        // Every page scrolls whole beneath the chrome, so whatever is revealed rests below it.
        self.scroll_inset = chrome::page_top(&ctx);
        let drawn_screen = self.screen;
        ui.add_enabled_ui(!blocked, |ui| {
            if let Some(pc) = self
                .destination_pc(&view)
                .filter(|pc| self.work_host == Some(pc.id))
            {
                let to_top = self.chrome_to_top();
                self.page_scrolled = page_scroll(ui, ("work", self.screen, pc.id), to_top, |ui| {
                    self.header(ui, &view, &mut commands);
                    self.work_page(ui, pc, &mut commands);
                });
            } else {
                match self.screen {
                    Screen::Home => {
                        let data = home_data
                            .take()
                            .unwrap_or_else(|| home::HomeData::gather(self, &sources));
                        self.home(ui, &view, &sources, data, &mut commands)
                    }
                    Screen::Settings
                    | Screen::HostSettings(_)
                    | Screen::AppSettings(_)
                    | Screen::ProfileSettings(_) => self.settings_page(ui, &view, &mut commands),
                    screen => {
                        let to_top = self.chrome_to_top();
                        self.page_scrolled = page_scroll(ui, page_area(screen), to_top, |ui| {
                            self.header(ui, &view, &mut commands);
                            match screen {
                                Screen::AllGames => self.all_games(ui, &view, &mut commands),
                                Screen::Game { host, app } => {
                                    self.game(ui, &view, host, app, &mut commands)
                                }
                                Screen::Hosts => self.hosts(ui, &view, &mut commands),
                                Screen::Apps(id) => self.apps(ui, &view, id, &mut commands),
                                Screen::HostDetails(id) => {
                                    self.host_details(ui, &view, id, &mut commands)
                                }
                                Screen::Files(id) => self.files_page(ui, &view, id, &mut commands),
                                Screen::Profiles => self.profiles_page(ui, &mut commands),
                                Screen::Controllers => {
                                    self.controllers_page(ui, view.pads, &mut commands)
                                }
                                Screen::Shortcuts => self.shortcuts_page(ui, &mut commands),
                                Screen::StreamHotkeys => {
                                    self.stream_hotkeys_page(ui, &mut commands)
                                }
                                Screen::Help => self.help_page(ui, &view, &mut commands),
                                Screen::About => self.about_page(ui, &mut commands),
                                Screen::LatencyBenchmark => {
                                    self.latency_benchmark_page(ui, &view, &mut commands)
                                }
                                Screen::Home
                                | Screen::Settings
                                | Screen::HostSettings(_)
                                | Screen::AppSettings(_)
                                | Screen::ProfileSettings(_)
                                | Screen::HdrCalibration => {}
                            }
                        });
                    }
                }
            }
            // Back, once the page it leaves is drawn: the next one starts in its own scroll area.
            if std::mem::take(&mut self.back_pressed) {
                feedback_hook::report(&ctx, nightjar_policy::ui_feedback_contract::Event::Back);
                self.back(&mut commands, false);
            }
            self.paint_brand(&ctx, brand, logo);
            // What rose over its neighbours, under the chrome and whatever covers the page.
            glass::flush_deferred(ui);
        });
        if blocked {
            self.focus_screen = held_focus;
        } else if self.restore_key.is_some() {
            // Header Back runs after the old page draws. Only discard a missing focus target
            // after its own page has had a pass to draw it, then fall back to the first item.
            if self.screen == drawn_screen {
                self.restore_key = None;
            }
            ctx.request_repaint();
        }
        // Main-menu tab switching uses shoulder bumpers (`LB`/`RB` -> `step_destination`) rather
        // than analog triggers, so Steam Deck / Steam Controller mouse layouts that bind `LT`/`RT`
        // to clicks never switch tabs out from under a click (`nightjar#418`). Focused numeric
        // sliders and the open numeric keypad still consume `KEY_TRIGGER_LEFT`/`KEY_TRIGGER_RIGHT`
        // for 10x coarse stepping.
        if commands
            .iter()
            .any(|c| matches!(c, Command::Launch { .. } | Command::LaunchInputOnly { .. }))
        {
            feedback_hook::report(
                &ctx,
                nightjar_policy::ui_feedback_contract::Event::LaunchStart,
            );
        }
        // A or a screen reader's click in an open menu closes it as a mouse click does (egui only
        // closes on the pointer), so the next B leaves the page rather than closing a used menu.
        let activated = ctx.input(|i| i.key_pressed(Key::Enter)
            || i.events.iter().any(|e| matches!(e, egui::Event::AccessKitActionRequest(r) if r.action == egui::accesskit::Action::Click)));
        if menu_open && activated && egui::Popup::is_any_open(&ctx) {
            egui::Popup::close_all(&ctx);
        }
        // A page action may just have opened a dialog, after the input check above.
        let centered = self.centered_dialog();
        self.dialogs(&ctx, &view, &mut commands);
        numpad::show(&ctx);
        // Disabled controls are still readable. Hide the page and its navigation together.
        // The numpad gives focus back to its owner in the very pass that closes it.
        if centered || view.waking.is_some() || numpad::is_open(&ctx) {
            ctx.accesskit_node_builder(ui.unique_id(), egui::accesskit::Node::set_hidden);
        }
        if let Some(waking_view) = &view.waking {
            waking(&ctx, waking_view, &mut commands);
        }
        self.button_hints(&ctx, &view);
        if chrome::home_footer_height(&ctx) > 0.0 {
            self.home_footer(ui, &view, blocked, &mut commands);
        } else if safe_area::uses_bottom_tab_bar(&ctx, full) {
            self.bottom_tab_bar(ui, blocked, &mut commands);
        } else if let Some(duo) = safe_area::duo(&ctx) {
            self.side_rail(ui, duo, blocked, &mut commands);
        }
        // A Files page left while it transfers: its transfers go on, and this opens it again. One
        // that failed meanwhile keeps it until the page shows the failure.
        let files_shown = match self.screen {
            Screen::Files(id) => Some(id),
            _ => None,
        };
        if let Some((host, away)) = self.files.running_away(files_shown)
            && files::running_button(&ctx, away)
        {
            if let Some(save) = self.screen.save_command() {
                commands.push(save);
            }
            commands.push(Command::OpenFiles(host));
        }
        // An Apple TV moves focus by row and column, past what egui's cone reaches. Menus,
        // dialogs, the numpad and open lists keep their own keys.
        if cfg!(target_os = "tvos")
            && !self.panel_is_up(&view)
            && !egui::Popup::is_any_open(&ctx)
            && self.library_popover.is_none()
            && !numpad::is_open(&ctx)
        {
            crate::gui::tv_focus(&ctx, focus_before);
        }
        if !self.panel_is_up(&view) && self.toast.is_none() {
            self.draw_pc_recheck(&ctx, view.hosts);
        }
        self.draw_toast(&ctx);
        commands
    }

    /// Drains all typed Work intents emitted since the last call.
    pub fn take_work_intents(&mut self) -> Vec<work::HostWorkIntent> {
        std::mem::take(&mut self.work_intents)
    }

    /// Inspects queued Work intents without draining them.
    pub fn work_intents(&self) -> &[work::HostWorkIntent] {
        &self.work_intents
    }

    /// Enqueues a typed Work intent (used by coordinator tests exercising stale-dialog guards).
    pub fn push_work_intent(&mut self, intent: work::HostWorkIntent) {
        self.work_intents.push(intent);
    }

    /// B2: Discards any queued launcher confirmation intents whose captured attachment binding
    /// does not match `current_attachment` so stale dialogs can never fire after transport loss
    /// or attachment replacement.
    pub fn discard_stale_work_confirmation_intents(
        &mut self,
        current_attachment: Option<work::WorkAttachmentTag>,
    ) {
        self.work_intents.retain(|item| {
            !item.intent.is_confirmation()
                || (item.attachment.is_some()
                    && item.attachment == current_attachment
                    && item.attachment.is_some_and(|tag| tag.host_id == item.host))
        });
    }

    /// A dialog or a connecting or waking card is over the page.
    fn panel_is_up(&self, view: &View<'_>) -> bool {
        !matches!(self.dialog, Dialog::None)
            || self.work_ui.has_open_dialog()
            || view.connecting.is_some()
            || view.waking.is_some()
    }

    /// A menu by its card leaves the page visible. A centered sheet dims it like a dialog.
    fn centered_dialog(&self) -> bool {
        match self.dialog {
            Dialog::None => false,
            Dialog::HostOptions { .. }
            | Dialog::PcSheet { .. }
            | Dialog::GameMenu { .. }
            | Dialog::HomeView
            | Dialog::ListView { .. } => self.menu_anchor == Anchor::Center,
            _ => true,
        }
    }

    /// Focus that went up into the chrome brings the page back to its top.
    fn chrome_to_top(&mut self) -> ToTop {
        if std::mem::take(&mut self.page_to_top) {
            ToTop::Glide
        } else {
            ToTop::No
        }
    }

    /// Under the chrome, below the top level: a row that leads back and names the page, with that
    /// page's actions at its right.
    fn header(&mut self, ui: &mut Ui, view: &View<'_>, commands: &mut Vec<Command>) {
        let title = match self.screen {
            Screen::Home | Screen::Hosts | Screen::Settings | Screen::Help => return,
            // Search stage renders its own circular close pill, bold heading, and magnified glass capsule.
            Screen::AllGames if self.search_open => return,
            // The page itself is headed by the game's title, beside its cover.
            Screen::Game { .. } => String::new(),
            Screen::Apps(id) if self.work_host == Some(id) => String::new(),
            Screen::AllGames => tr("All games").to_owned(),
            Screen::Apps(id) => {
                let name = view.hosts.get(id).map_or("", |h| h.display_name());
                // A compact or truncated PC selector still needs the name on the page.
                let named = ui.available_width() >= 760.0
                    && ui
                        .ctx()
                        .read_response(Id::unique("top-pc"))
                        .is_some_and(|pc| {
                            pc.rect.width() >= 96.0
                                && chrome::measure(ui, name, semibold(15.0))
                                    <= pc.rect.width() - 74.0 + 0.5
                        });
                if named {
                    tr("Library").to_owned()
                } else {
                    name.to_owned()
                }
            }
            Screen::HostDetails(id) | Screen::Files(id) => view
                .hosts
                .get(id)
                .map_or("", |h| h.display_name())
                .to_owned(),
            Screen::HostSettings(_) | Screen::AppSettings(_) | Screen::ProfileSettings(_) => {
                self.edit_name.clone()
            }
            Screen::Profiles => tr("Profiles").to_owned(),
            Screen::Controllers => tr("Button remapping").to_owned(),
            Screen::Shortcuts => tr("Keyboard shortcuts").to_owned(),
            Screen::StreamHotkeys => tr("Stream hotkeys").to_owned(),
            Screen::About => tr("About").to_owned(),
            Screen::LatencyBenchmark => tr("Latency benchmark").to_owned(),
            Screen::HdrCalibration => tr("HDR display calibration").to_owned(),
        };
        // Back names where it leads when that is a destination's page, so a screen reader tells
        // it from the destination of the same name in the row above.
        let said = match self.screen {
            Screen::Apps(_) if self.trail.last().is_none_or(|(s, _)| *s == Screen::Hosts) => {
                en("Back to PCs")
            }
            Screen::Profiles if matches!(self.trail.last(), Some((Screen::Game { .. }, _))) => {
                en("Back")
            }
            Screen::Profiles
            | Screen::Controllers
            | Screen::Shortcuts
            | Screen::StreamHotkeys
            | Screen::About
            | Screen::LatencyBenchmark
            | Screen::HdrCalibration => en("Back to Settings"),
            _ => en("Back"),
        };
        // iPhone Duo's Back stands on the side rail: the row keeps no room for it, and a page with
        // nothing else in its row has no row.
        let on_rail = safe_area::duo(ui.ctx()).is_some();
        // Work keeps Back alongside its PC heading instead of an otherwise empty title row.
        if on_rail || matches!(self.screen, Screen::Apps(id) if self.work_host == Some(id)) {
            let slot = Rect::from_min_size(ui.cursor().min, Vec2::splat(chrome::BACK_SIZE));
            if self.sticky_back(ui, slot, tr(said)).clicked() {
                self.back_pressed = true;
            }
            if title.is_empty() {
                return;
            }
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            let library = matches!(self.screen, Screen::Apps(_));
            let height = if library {
                library::tools_height(self.tv)
            } else {
                chrome::BACK_SIZE
            };
            ui.set_min_height(height);
            if !on_rail {
                let (row, _) =
                    ui.allocate_exact_size(vec2(chrome::BACK_SIZE, height), Sense::hover());
                let slot = Rect::from_center_size(row.center(), Vec2::splat(chrome::BACK_SIZE));
                if self.sticky_back(ui, slot, tr(said)).clicked() {
                    self.back_pressed = true;
                }
            }
            // A long name ends in an ellipsis before the page's actions.
            let gap = if library { space::M } else { 2.0 * space::M };
            let room = ui.available_width() - self.header_width - gap;
            // A folded Duo held upright has room for the actions alone: no title rather than three dots.
            if !title.is_empty() && (!on_rail || room >= 2.0 * chrome::BACK_SIZE) {
                // Keep a short PC name legible beside View and Refresh on a narrow screen.
                let mut font = bold(chrome::PAGE_TITLE);
                if library {
                    let width = chrome::measure(ui, &title, font.clone());
                    font.size =
                        (font.size * (room - 2.0) / width.max(1.0)).clamp(text::SECTION, font.size);
                }
                ui.allocate_ui(vec2(room.max(0.0), chrome::BACK_SIZE), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(title).font(font).color(PAPER)).truncate(),
                    );
                });
            }
            self.actions(ui, view, commands);
        });
        ui.add_space(space::L);
    }
}

/// [`Launcher::inherited_from`] for a game (`pc` is its PC's own settings) or a PC (`pc` None).
pub fn inherited_from(
    pc: Option<&Overrides>,
    profile: Option<&crate::config::Profile>,
) -> Vec<(Overrides, String)> {
    let pc = pc.map(|o| (o.clone(), tr("Set for this PC").to_owned()));
    let profile = profile.map(|p| (p.settings.clone(), trf("From profile {}", &[&p.name])));
    pc.into_iter().chain(profile).collect()
}

// The standalone raster fixtures still exercise the legacy backdrop renderer.
#[cfg(test)]
mod backdrop;
#[cfg(test)]
mod glass_shots;
#[cfg(test)]
use settings::*;
#[cfg(test)]
mod tests;
pub use settings::FullscreenMode;
