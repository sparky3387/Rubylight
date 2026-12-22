//! SDL input handling for the LG webOS app: remote, USB keyboard, mouse, gamepads, stream
//! input mode transitions, and on-screen keyboard text routing.

use std::time::{Duration, Instant};

use egui::{Key, Modifiers, PointerButton, Pos2, vec2};
use nightjar_desktop_config::config::MouseMode;
use nightjar_desktop_ui::input_source::InputSource;
use nightjar_desktop_ui::ui::Screen;

use crate::input::{self, Nav};
use crate::logf;
use crate::pads::Action as PadAction;
use crate::sdl::{self, Event as SdlEvent};

use super::overlay::MenuPage;
use super::{App, LAUNCHER_AWAKE};

impl<'a> App<'a> {
    /// Synchronises SDL's pointer visibility, relative mouse mode, and webOS Meta-key policy
    /// with whether input is currently going to the streamed game (pausing cleanly while the
    /// Control Center, launch curtain, or on-screen keyboard is up, and restoring on stream end
    /// or exit).
    pub(super) fn sync_stream_input_mode(&mut self) {
        let keyboard_up = self.stream_keyboard_up();
        let desired = StreamInputMode::for_state(
            self.streaming_input() && !keyboard_up,
            self.stream_mouse_mode,
            self.stream_capture_system_keys,
        );
        let current = self.applied_input_mode;
        if desired == current {
            return;
        }
        // Leave relative mode before restoring the cursor surface so SDL redraws the normal cursor.
        if !desired.relative_mouse && current.relative_mouse {
            let _ = self.sdl.set_relative_mouse_mode(false);
        }
        if !desired.cursor_hidden && current.cursor_hidden {
            self.sdl.show_cursor(true);
        }
        if desired.cursor_hidden && !current.cursor_hidden {
            self.sdl.show_cursor(false);
            self.sdl.hide_pointer();
        }
        if desired.relative_mouse && !current.relative_mouse
            && !self.sdl.set_relative_mouse_mode(true)
        {
            logf!("SDL_SetRelativeMouseMode(true) failed: {}", self.sdl.error());
        }
        if desired.capture_meta != current.capture_meta {
            self.sdl.hint(
                "SDL_WEBOS_ACCESS_POLICY_KEYS_META",
                if desired.capture_meta { "true" } else { "false" },
            );
        }
        self.applied_input_mode = desired;
    }

    fn egui_key(&mut self, key: Key, pressed: bool, repeat: bool) {
        self.input.push(egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat,
            modifiers: Modifiers::NONE,
        });
        self.dirty = true;
    }

    fn set_input_source(&mut self, source: InputSource) {
        self.input_source = source;
        self.launcher.input_source = source;
    }

    fn pad_input_source(&self, instance_id: i32) -> InputSource {
        let style = self
            .pads
            .brand(instance_id)
            .map(|brand| nightjar_desktop_ui::glyphs::Style::of_brands([brand]))
            .unwrap_or_else(|| nightjar_desktop_ui::glyphs::Style::of(&self.pads_view));
        InputSource::Pad(style)
    }

    pub(super) fn in_controller_test(&self) -> bool {
        !self.streaming()
            && self.launcher.screen == Screen::Controllers
            && self.launcher.controller_test
    }

    /// Restores the launcher's global controller settings (undoing any per-PC/per-game override
    /// applied while launching or streaming) and refreshes the UI's controller view.
    pub(super) fn restore_pads(&mut self) {
        self.pads.configure(&self.launcher.settings);
        self.pads_view = self.pads.view();
    }

    /// Releases every held gamepad button/axis/touch, keyboard key, mouse button and rumble motor
    /// on the PC (when opening the Control Center, ending a stream, or shutting down).
    pub(super) fn release_stream_inputs(&mut self) {
        self.release_shortcut();
        let keys = std::mem::take(&mut self.held_keys);
        let mouse = std::mem::take(&mut self.held_mouse_buttons);
        if let Some(running) = &self.running {
            let pads = &mut self.pads;
            running.session.input(|q| {
                pads.release(q);
                for vk in keys {
                    let _ = q.send_keyboard(0x8000 | vk, false, 0, 0);
                }
                for button in mouse {
                    let _ = q.send_mouse_button(button, false);
                }
            });
        }
        self.pads.stop_rumble(self.sdl);
    }

    /// A navigation press for the interface: through the launcher, which focuses a page's first
    /// item when nothing has focus, as the desktop does for a controller. While the Control Center
    /// is open and nothing holds focus (and no popup is open), recovers focus with Tab.
    fn nav_tap(&mut self, key: Key) {
        let events = if self.streaming() {
            let lost = self.overlay.open
                && matches!(
                    key,
                    Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight | Key::Enter
                )
                && self.egui.memory(|m| m.focused().is_none())
                && !egui::Popup::is_any_open(&self.egui);
            if lost {
                self.overlay.focus_first = true;
                self.egui.request_repaint();
                nightjar_desktop_ui::gui::tap(Key::Tab).to_vec()
            } else {
                nightjar_desktop_ui::gui::tap(key).to_vec()
            }
        } else {
            self.launcher.controller_key(&self.egui, key)
        };
        self.input.extend(events);
        self.dirty = true;
    }

    fn nav_key(nav: Nav) -> Option<Key> {
        Some(match nav {
            Nav::Up => Key::ArrowUp,
            Nav::Down => Key::ArrowDown,
            Nav::Left => Key::ArrowLeft,
            Nav::Right => Key::ArrowRight,
            Nav::Ok => Key::Enter,
            Nav::Back => Key::Escape,
            Nav::Menu => Key::F2,
            Nav::Delete => Key::Backspace,
            Nav::Digit(_) | Nav::Dot => return None,
        })
    }

    pub fn sdl_event(&mut self, e: &SdlEvent) {
        match e.kind() {
            sdl::USEREVENT => {}
            sdl::QUIT | sdl::APP_TERMINATING => self.quit = true,
            sdl::APP_WILL_ENTER_BACKGROUND => self.went_to_background(),
            sdl::APP_DID_ENTER_FOREGROUND => {
                self.dirty = true;
                for uuid in self.ids.keys() {
                    self.hosts.refresh(uuid);
                }
            }
            sdl::WINDOWEVENT => match e.window_event() {
                sdl::WINDOWEVENT_HIDDEN | sdl::WINDOWEVENT_MINIMIZED => self.went_to_background(),
                sdl::WINDOWEVENT_CLOSE => self.quit = true,
                sdl::WINDOWEVENT_SIZE_CHANGED => self.dirty = true,
                _ => self.dirty = true,
            },
            sdl::KEYDOWN => {
                self.keyboard.take_pending();
                self.key(true, e.key());
            }
            sdl::KEYUP => self.key(false, e.key()),
            sdl::TEXTINPUT => {
                let key_text = self.keyboard.take_pending();
                self.text_input(e.text(), key_text);
            }
            sdl::MOUSEMOTION => {
                let (x, y, xrel, yrel) = e.motion();
                if self.streaming_input() {
                    if self.stream_mouse_mode != MouseMode::Absolute {
                        let dx = xrel.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                        let dy = yrel.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                        if dx != 0 || dy != 0 {
                            self.with_input(|q| {
                                let _ = q.send_mouse_move(dx, dy);
                            });
                        }
                    } else {
                        let (w, h) = self.window;
                        let (cx, cy, cw, ch) = clamp_abs_mouse(x, y, w, h);
                        self.with_input(|q| {
                            let _ = q.send_mouse_position(cx, cy, cw, ch);
                        });
                    }
                } else {
                    self.set_input_source(InputSource::None);
                    let at = self.point(x, y);
                    self.input.push(egui::Event::PointerMoved(at));
                    self.dirty = true;
                }
            }
            sdl::MOUSEBUTTONDOWN | sdl::MOUSEBUTTONUP => {
                let down = e.kind() == sdl::MOUSEBUTTONDOWN;
                let (b, x, y) = e.mouse_button();
                if self.streaming_input() {
                    let (w, h) = self.window;
                    if let Some(button) = input::mouse_button_for(b) {
                        if down {
                            self.held_mouse_buttons.insert(button);
                        } else {
                            self.held_mouse_buttons.remove(&button);
                        }
                        let send_abs = self.stream_mouse_mode == MouseMode::Absolute;
                        let (cx, cy, cw, ch) = clamp_abs_mouse(x, y, w, h);
                        self.with_input(|q| {
                            if send_abs {
                                let _ = q.send_mouse_position(cx, cy, cw, ch);
                            }
                            let _ = q.send_mouse_button(button, down);
                        });
                    }
                } else {
                    let button = match b {
                        3 => PointerButton::Secondary,
                        2 => PointerButton::Middle,
                        _ => PointerButton::Primary,
                    };
                    let pos = self.point(x, y);
                    if !down {
                        self.keyboard.clicked(pos);
                    }
                    self.input.push(egui::Event::PointerButton {
                        pos,
                        button,
                        pressed: down,
                        modifiers: Modifiers::NONE,
                    });
                    self.dirty = true;
                }
            }
            sdl::MOUSEWHEEL => {
                let (x, y) = e.wheel();
                if self.streaming_input() {
                    self.with_input(|q| {
                        let _ = q.send_scroll(y.clamp(-127, 127) as i8);
                    });
                } else {
                    self.input.push(egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Line,
                        delta: vec2(x as f32, y as f32),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        modifiers: Modifiers::NONE,
                    });
                    self.dirty = true;
                }
            }
            sdl::CONTROLLERDEVICEADDED => {
                if let Some((name, instance_id)) = self.pads.added(self.sdl, e.controller_which()) {
                    self.pads_view = self.pads.view();
                    self.toast(format!("Controller connected: {name}"));
                    if let Some(running) = &self.running {
                        let pads = &mut self.pads;
                        running.session.input(|q| pads.announce(q, instance_id));
                    }
                }
            }
            sdl::CONTROLLERDEVICEREMOVED => {
                let which = e.controller_which();
                if let Some(running) = &self.running {
                    let pads = &mut self.pads;
                    running.session.input(|q| pads.release_mouse(q, which));
                }
                if let Some(number) = self.pads.removed(self.sdl, which) {
                    self.pads_view = self.pads.view();
                    self.toast("Controller disconnected".to_owned());
                    if let Some(running) = &self.running {
                        let pads = &self.pads;
                        running.session.input(|q| pads.send_removed(q, number));
                    }
                }
            }
            sdl::CONTROLLERBUTTONDOWN | sdl::CONTROLLERBUTTONUP => {
                let down = e.kind() == sdl::CONTROLLERBUTTONDOWN;
                if down {
                    self.launcher_awake_until = Some(Instant::now() + LAUNCHER_AWAKE);
                }
                let which = e.controller_which();
                let button = e.controller_button();
                if self.running.is_some() && !self.overlay.open && self.curtain_down() {
                    if down {
                        self.set_input_source(self.pad_input_source(which));
                        let swap = self.pads.swap_face_buttons();
                        let (ok, back) = if swap {
                            (sdl::pad::B, sdl::pad::A)
                        } else {
                            (sdl::pad::A, sdl::pad::B)
                        };
                        if button == ok {
                            self.curtain_show_screen();
                        } else if button == back || button == sdl::pad::BACK {
                            self.curtain_cancel();
                        }
                    }
                } else if self.streaming_input() {
                    if button == sdl::pad::GUIDE || button == sdl::pad::BACK {
                        self.guide_check_until = Some(Instant::now() + Duration::from_secs(2));
                    }
                    let mut action = None;
                    if let Some(running) = &self.running {
                        let pads = &mut self.pads;
                        action = running.session.input(|q| pads.button(q, which, button, down));
                    }
                    self.pad_action(action);
                } else {
                    // The Controller test page shows what the controller sends.
                    self.pads.observe_button(which, button, down);
                    if down && !self.in_controller_test() {
                        self.set_input_source(self.pad_input_source(which));
                        if matches!(button, sdl::pad::LEFTSHOULDER | sdl::pad::RIGHTSHOULDER) {
                            let forward = button == sdl::pad::RIGHTSHOULDER;
                            if self.overlay.open {
                                if self.overlay.page == MenuPage::Grid {
                                    self.overlay.center.request_step(forward);
                                }
                            } else if !self.streaming() && self.connecting.is_none() {
                                let mut commands = Vec::new();
                                self.launcher
                                    .step_destination(&self.egui, forward, &mut commands);
                                for command in commands {
                                    self.command(command);
                                }
                            }
                        } else {
                            let swap = if self.streaming() {
                                self.pads.swap_face_buttons()
                            } else {
                                self.launcher.settings.swap_face_buttons
                            };
                            if let Some(key) =
                                input::nav_for_button(button, swap).and_then(Self::nav_key)
                            {
                                self.nav(key);
                            }
                        }
                    }
                    self.dirty = true;
                }
            }
            sdl::CONTROLLERAXISMOTION => {
                let which = e.controller_which();
                let (axis, value) = e.controller_axis();
                if self.streaming_input() {
                    if let Some(running) = &self.running {
                        let pads = &mut self.pads;
                        running.session.input(|q| pads.axis(q, which, axis, value));
                    }
                } else {
                    self.pads.observe_axis(which, axis, value);
                    if self.overlay.open
                        && matches!(axis, sdl::pad::AXIS_TRIGGERLEFT | sdl::pad::AXIS_TRIGGERRIGHT)
                    {
                        let right = axis == sdl::pad::AXIS_TRIGGERRIGHT;
                        if let Some(forward) = self.overlay.triggers.pull(right, value)
                            && self.overlay.page == MenuPage::Grid
                        {
                            self.set_input_source(self.pad_input_source(which));
                            self.overlay.center.request_step(forward);
                            self.dirty = true;
                        }
                    } else if !self.in_controller_test()
                        && let Some(key) =
                            self.pads.stick_nav(which, axis, value).and_then(Self::nav_key)
                    {
                        self.set_input_source(self.pad_input_source(which));
                        self.nav(key);
                    }
                    if self.launcher.screen == Screen::Controllers {
                        self.dirty = true;
                    }
                }
            }
            sdl::CONTROLLERTOUCHPADDOWN | sdl::CONTROLLERTOUCHPADMOTION | sdl::CONTROLLERTOUCHPADUP => {
                if self.streaming_input()
                    && let Some(running) = &self.running
                {
                    let pads = &mut self.pads;
                    running.session.input(|q| pads.touchpad(q, e));
                }
            }
            sdl::CONTROLLERSENSORUPDATE => {
                if self.streaming_input()
                    && let Some(running) = &self.running
                {
                    let pads = &mut self.pads;
                    running.session.input(|q| pads.sensor(q, e));
                }
            }
            _ => {}
        }
    }

    /// What a controller asked for in a stream.
    fn pad_action(&mut self, action: Option<PadAction>) {
        match action {
            Some(PadAction::Menu) => self.open_menu(),
            Some(PadAction::Quit) => self.end_stream(false, None),
            Some(PadAction::Mouse(on)) => {
                let text = self.pads.mouse_toast(on);
                self.toast(text);
            }
            None => {}
        }
    }

    /// A window position in the interface's points.
    fn point(&self, x: i32, y: i32) -> Pos2 {
        Pos2::new(x as f32 * self.points_per_pixel, y as f32 * self.points_per_pixel)
    }

    pub(super) fn with_input(&self, f: impl FnOnce(&mut nightjar_core::input::InputQueue)) {
        if let Some(running) = &self.running {
            running.session.input(f);
        }
    }

    fn key(&mut self, down: bool, key: sdl::Key) {
        if self.running.is_some() && !self.overlay.open && self.curtain_down() {
            if down && !key.repeat {
                match input::nav_for_key(&key) {
                    Some(Nav::Back) => self.curtain_cancel(),
                    Some(Nav::Ok) => self.curtain_show_screen(),
                    _ => {}
                }
            }
            return;
        }
        if self.streaming_input() {
            if self.stream_keyboard_up() {
                // Back closes the keyboard, not the stream: the Control Center stays shut.
                if input::is_back_key(&key) {
                    if down && !key.repeat {
                        self.close_stream_keyboard();
                    }
                    return;
                }
                // Its text arrives as TEXTINPUT; Backspace, Enter and shortcuts stay keys.
                if input::types_text(&key) {
                    return;
                }
            }
            if input::is_exit_key(&key) || input::is_menu_chord(&key) {
                // Long-press Back (Exit) or Ctrl+Alt+Shift+Tab always opens the Control Center.
                if down && !key.repeat {
                    self.open_menu();
                }
                return;
            }
            if input::is_back_key(&key) {
                if self.stream_capture_system_keys {
                    // SDL-webOS delivers USB keyboard Esc and TV remote BACK identically as
                    // SCANCODE_WEBOS_BACK / SCANCODE_AC_BACK with no device id on SDL_KeyboardEvent.
                    // Forward as Esc when Send system keys is on; only send release if pressed
                    // while streaming so closing the on-screen keyboard never leaks a stray Esc up.
                    let send = if down {
                        self.held_keys.insert(input::VK_ESCAPE);
                        true
                    } else {
                        self.held_keys.remove(&input::VK_ESCAPE)
                    };
                    if send {
                        let modifiers = input::modifiers(key.modifiers);
                        self.with_input(|q| {
                            let _ = q.send_keyboard(0x8000 | input::VK_ESCAPE, down, modifiers, 0);
                        });
                    }
                } else if down && !key.repeat {
                    // A held Back repeats; only its first press opens the Control Center.
                    self.open_menu();
                }
                return;
            }
            if let Some(vk) = input::virtual_key_for(&key) {
                if down {
                    self.held_keys.insert(vk);
                } else {
                    self.held_keys.remove(&vk);
                }
                let modifiers = input::modifiers(key.modifiers);
                self.with_input(|q| {
                    let _ = q.send_keyboard(0x8000 | vk, down, modifiers, 0);
                });
            }
            return;
        }
        self.set_input_source(InputSource::Keyboard);
        let mut nav = input::nav_for_key(&key);
        // A held Back must not close what its first press opened.
        if key.repeat && matches!(nav, Some(Nav::Back)) {
            return;
        }
        // In a text field a keyboard's Space types a space rather than choosing.
        if nav == Some(Nav::Ok) && key.keycode == 0x20 && self.keyboard.typing() {
            nav = None;
        }
        match nav {
            Some(Nav::Digit(d)) => {
                if down {
                    self.key_text(char::from(b'0' + d).to_string());
                }
            }
            Some(Nav::Dot) => {
                if down {
                    self.key_text(".".into());
                }
            }
            Some(nav) => {
                let Some(k) = Self::nav_key(nav) else {
                    return;
                };
                if matches!(nav, Nav::Up | Nav::Down | Nav::Left | Nav::Right) {
                    self.sdl.hide_pointer();
                    self.keyboard.arrowed();
                }
                if nav == Nav::Ok {
                    // OK on a text field opens the TV's keyboard; its release stays here too.
                    if down && !key.repeat && self.keyboard.open_on_ok(self.sdl) {
                        self.dirty = true;
                        return;
                    }
                    if !down && self.keyboard.take_ok_release() {
                        return;
                    }
                }
                if down {
                    if self.overlay.open && nav == Nav::Back {
                        self.menu_back();
                        return;
                    }
                    if key.repeat {
                        self.egui_key(k, true, true);
                    } else {
                        self.nav(k);
                    }
                }
            }
            None => {
                // A USB keyboard's letters and signs, for the address and name fields.
                let k = key.keycode;
                if down && (0x20..0x7F).contains(&k) {
                    let mut c = (k as u8) as char;
                    if key.modifiers & sdl::KMOD_SHIFT != 0 {
                        c = c.to_ascii_uppercase();
                    }
                    self.key_text(c.to_string());
                }
            }
        }
        self.dirty = true;
    }

    /// Text a key press gives, until SDL's own text for the same press replaces it.
    fn key_text(&mut self, text: String) {
        self.keyboard.key_text(self.input.len());
        self.input.push(egui::Event::Text(text));
    }

    /// Text from the TV's keyboard, or SDL's text for the key press just handled (with the
    /// keyboard layout and Shift applied), which replaces that press's own.
    fn text_input(&mut self, text: String, key_text: Option<usize>) {
        if self.streaming_input() {
            if self.stream_keyboard_up() {
                let text: String = text.chars().filter(|c| !c.is_control()).collect();
                self.with_input(|q| {
                    let _ = q.send_text(&text);
                });
            }
            return;
        }
        if apply_text_input(&mut self.input, text, key_text) {
            self.dirty = true;
        }
    }

    /// Opens the TV's keyboard over the stream, its text typed on the PC.
    pub(super) fn open_stream_keyboard(&mut self) {
        self.close_menu();
        if !self.sdl.has_screen_keyboard() {
            self.toast("This TV has no on-screen keyboard.".to_owned());
            return;
        }
        self.sdl.start_text();
        self.stream_keyboard = true;
        self.sync_stream_input_mode();
        self.toast("Type on the PC. BACK closes the keyboard.".to_owned());
    }

    pub(super) fn close_stream_keyboard(&mut self) {
        if std::mem::take(&mut self.stream_keyboard) {
            self.sdl.stop_text();
            self.sync_stream_input_mode();
        }
    }

    /// Whether the stream's keyboard is still up: the TV can close it on its own (its close key).
    fn stream_keyboard_up(&mut self) -> bool {
        if self.stream_keyboard && !self.sdl.text_active() {
            self.stream_keyboard = false;
        }
        self.stream_keyboard
    }

    fn nav(&mut self, key: Key) {
        if matches!(key, Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight) {
            self.keyboard.arrowed();
        }
        if self.overlay.open && key == Key::Escape {
            self.menu_back();
            return;
        }
        self.nav_tap(key);
    }
}

/// SDL pointer, relative-mouse, and Meta-key state applied during streaming input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct StreamInputMode {
    pub(super) cursor_hidden: bool,
    pub(super) relative_mouse: bool,
    pub(super) capture_meta: bool,
}

impl StreamInputMode {
    /// Computes the desired SDL input mode for whether input is actively reaching the stream.
    pub(super) fn for_state(active: bool, mouse_mode: MouseMode, capture_system_keys: bool) -> Self {
        if !active {
            return Self::default();
        }
        Self {
            cursor_hidden: true,
            relative_mouse: mouse_mode != MouseMode::Absolute,
            capture_meta: capture_system_keys,
        }
    }
}

/// Clamps absolute mouse coordinates and reference window dimensions into `i16` range
/// so huge coordinates never wrap negative.
pub(super) fn clamp_abs_mouse(x: i32, y: i32, w: i32, h: i32) -> (i16, i16, i16, i16) {
    (
        x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
        y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
        w.clamp(1, i32::from(i16::MAX)) as i16,
        h.clamp(1, i32::from(i16::MAX)) as i16,
    )
}

/// Applies an `SDL_TEXTINPUT` payload into `input`, replacing the pending `KEYDOWN` fallback slot
/// when present.
pub(super) fn apply_text_input(input: &mut Vec<egui::Event>, text: String, key_text: Option<usize>) -> bool {
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    if text.is_empty() {
        return false;
    }
    match key_text.and_then(|at| input.get_mut(at)) {
        Some(egui::Event::Text(own)) => *own = text,
        _ => input.push(egui::Event::Text(text)),
    }
    true
}
