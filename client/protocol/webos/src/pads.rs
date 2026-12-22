//! The game controllers plugged into the TV, kept as the desktop app keeps them
//! (`desktop-media/src/gamepad.rs`, which drives SDL3; this is SDL2's controller API): each
//! controller's state goes through its saved mapping and the Controller settings
//! (`nightjar_desktop_config::gamepad_types`) on its way to the PC. Holding Guide or pressing Back
//! (as the settings choose) opens the Control Center, Start+Back opens it too, the quit combo
//! leaves the stream, holding Start switches the controller mouse, and the PC's rumble is shaped by
//! the Vibration setting. Motion and the touchpad reach the PC where SDL reports them.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nightjar_core::input::InputQueue;
use nightjar_core::input::packets::{button, capability, motion_type, mouse_button, touch_event};
use nightjar_desktop_config::config::{AnalogScrolling, Settings};
use nightjar_desktop_config::gamepad_types::{
    CTYPE_NINTENDO, CTYPE_PS, CTYPE_UNKNOWN, CTYPE_XBOX, MAX_PADS, Mapping, PadSettings, Report, clickpad,
    host_buttons, quit_mask,
};
use nightjar_desktop_config::pads_view::{PadBrand, PadEntry, PadsView};
use nightjar_policy::controllers::Controllers;
use nightjar_policy::rumble::{self, RumbleFeel};

use crate::input::Nav;
use crate::sdl::{self, Controller, Sdl, pad};

/// What a controller asked the app to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// The quit combo: leave the stream.
    Quit,
    /// Open the Control Center.
    Menu,
    /// The controller mouse went on or off.
    Mouse(bool),
}

/// How long a short Guide press stays down for the PC.
const GUIDE_TAP: Duration = Duration::from_millis(50);
/// How long Start is held to switch the controller mouse.
const MOUSE_HOLD: Duration = Duration::from_millis(750);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Guide {
    Up,
    /// Held since then, not sent yet: it opens the Control Center once held long enough.
    Held(Instant),
    /// It opened the Control Center; its release is Nightjar's.
    Opened,
    /// A short press, sent down at this time; it goes up after [`GUIDE_TAP`].
    Tapped(Instant),
    /// Pressed with other buttons: a chord the PC gets.
    Passed,
}

/// The controller mouse of one controller (the desktop's `controller_mouse::Mouse`).
#[derive(Default)]
struct Mouse {
    active: bool,
    /// Switched on from the Control Center, which works with holding Start off in the settings.
    from_menu: bool,
    start: Option<Instant>,
    last_tick: Option<Instant>,
    buttons: u32,
    step: u8,
}

fn movement(stick: (i16, i16)) -> (i16, i16) {
    let (x, y) = (f32::from(stick.0) * 4.0 / 32766.0, f32::from(stick.1) * 4.0 / 32766.0);
    let speed = x * x + y * y;
    ((x * speed) as i16, (y * speed) as i16)
}

impl Mouse {
    fn release(&mut self, queue: &mut InputQueue) {
        for (flag, b) in [(button::A, mouse_button::LEFT), (button::B, mouse_button::RIGHT)] {
            if self.buttons & flag != 0 {
                let _ = queue.send_mouse_button(b, false);
            }
        }
        self.buttons = 0;
        self.start = None;
        self.last_tick = None;
    }

    fn set(&mut self, on: bool, queue: &mut InputQueue) {
        self.release(queue);
        self.active = on;
        self.from_menu = on;
    }

    fn update(&mut self, report: Report, enabled: bool, precision: bool, now: Instant, queue: &mut InputQueue) -> Option<bool> {
        let mut changed = None;
        if enabled {
            if report.buttons & button::PLAY != 0 {
                self.start.get_or_insert(now);
            } else if self.start.take().is_some_and(|at| now.duration_since(at) >= MOUSE_HOLD) {
                self.release(queue);
                self.active = !self.active;
                self.from_menu = false;
                changed = Some(self.active);
            }
        } else if self.active && !self.from_menu {
            self.release(queue);
            self.active = false;
            changed = Some(false);
        }
        if !self.active {
            return changed;
        }
        let pressed = report.buttons & !self.buttons;
        let released = self.buttons & !report.buttons;
        for (flag, b) in [(button::A, mouse_button::LEFT), (button::B, mouse_button::RIGHT)] {
            if (pressed | released) & flag != 0 {
                let _ = queue.send_mouse_button(b, pressed & flag != 0);
            }
        }
        if precision && pressed & button::Y != 0 {
            self.step = if self.step >= 128 { 1 } else { self.step.max(1) * 2 };
        }
        if pressed & button::UP != 0 {
            let _ = queue.send_scroll(1);
        }
        if pressed & button::DOWN != 0 {
            let _ = queue.send_scroll(-1);
        }
        if pressed & button::LEFT != 0 {
            let _ = queue.send_hscroll(-1);
        }
        if pressed & button::RIGHT != 0 {
            let _ = queue.send_hscroll(1);
        }
        self.buttons = report.buttons;
        changed
    }

    fn tick(&mut self, report: Report, scrolling: AnalogScrolling, precision: bool, now: Instant, queue: &mut InputQueue) {
        if !self.active || self.last_tick.is_some_and(|at| now.duration_since(at) < Duration::from_millis(50)) {
            return;
        }
        self.last_tick = Some(now);
        let (pointer, scroll) = match scrolling {
            AnalogScrolling::Right => (report.ls, Some(report.rs)),
            AnalogScrolling::Left => (report.rs, Some(report.ls)),
            AnalogScrolling::Off => (report.ls, None),
        };
        let step = if precision && self.buttons & button::X != 0 {
            i16::from(self.step.max(1))
        } else {
            0
        };
        for stick in [Some(pointer), (scrolling == AnalogScrolling::Off).then_some(report.rs)]
            .into_iter()
            .flatten()
        {
            let (mut x, mut y) = movement(stick);
            if step != 0 {
                x = x.signum() * step;
                y = y.signum() * step;
            }
            if x != 0 || y != 0 {
                let _ = queue.send_mouse_move(x, -y);
            }
        }
        if let Some(stick) = scroll {
            let (x, y) = movement(stick);
            if x != 0 {
                let _ = queue.send_high_res_hscroll(x);
            }
            if y != 0 {
                let _ = queue.send_high_res_scroll(y);
            }
        }
    }
}

/// The touchpad as the PC's mouse (the desktop's `controller_mouse::Touchpad`).
#[derive(Default)]
struct Touchpad {
    contacts: BTreeMap<(i32, i32), (f32, f32)>,
    remainder: (f32, f32),
    button: Option<u8>,
}

impl Touchpad {
    fn release(&mut self, queue: &mut InputQueue) {
        if let Some(b) = self.button.take() {
            let _ = queue.send_mouse_button(b, false);
        }
        self.contacts.clear();
        self.remainder = (0.0, 0.0);
    }

    fn button(&mut self, down: bool, queue: &mut InputQueue) {
        if down && self.button.is_none() {
            let b = if self.contacts.len() > 1 { mouse_button::RIGHT } else { mouse_button::LEFT };
            if queue.send_mouse_button(b, true).is_ok() {
                self.button = Some(b);
            }
        } else if !down && let Some(b) = self.button.take() {
            let _ = queue.send_mouse_button(b, false);
        }
    }

    fn touch(&mut self, kind: u32, key: (i32, i32), x: f32, y: f32, queue: &mut InputQueue) {
        if kind == sdl::CONTROLLERTOUCHPADUP {
            self.contacts.remove(&key);
            self.remainder = (0.0, 0.0);
        } else if kind == sdl::CONTROLLERTOUCHPADDOWN {
            self.contacts.insert(key, (x, y));
            self.remainder = (0.0, 0.0);
        } else if let Some(previous) = self.contacts.get_mut(&key) {
            let delta = (x - previous.0, y - previous.1);
            *previous = (x, y);
            if self.contacts.first_key_value().is_some_and(|(first, _)| *first == key) {
                let scrolling = self.contacts.len() > 1;
                let (dx, dy) = if scrolling {
                    (delta.0 * 720.0, -delta.1 * 720.0)
                } else {
                    (delta.0 * 1920.0, delta.1 * 1080.0)
                };
                let (dx, dy) = (dx + self.remainder.0, dy + self.remainder.1);
                self.remainder = (dx.fract(), dy.fract());
                if scrolling {
                    if dx.abs() >= 1.0 {
                        let _ = queue.send_high_res_hscroll(dx as i16);
                    }
                    if dy.abs() >= 1.0 {
                        let _ = queue.send_high_res_scroll(dy as i16);
                    }
                } else if dx.abs() >= 1.0 || dy.abs() >= 1.0 {
                    let _ = queue.send_mouse_move(dx as i16, dy as i16);
                }
            }
        }
    }
}

/// The physical state the Controller test page reads.
type Raw = Arc<Mutex<(u32, [i16; 6])>>;

struct Pad {
    controller: Controller,
    /// The player slot it holds here.
    index: u8,
    /// The gamepad number the PC knows it as: its slot, or 0 for every controller with One player.
    sent_as: u8,
    key: String,
    mapping: Mapping,
    raw: Raw,
    raw_buttons: u32,
    raw_axes: [i16; 6],
    report: Report,
    clickpad_swallowed: u32,
    back_waiting: bool,
    guide: Guide,
    guide_bit: u32,
    mouse: Mouse,
    touchpad: Touchpad,
    contacts: Vec<(u8, u32)>,
    /// For menu navigation with the stick: independent X/Y latched directions (-1, 0, +1)
    /// with engage/release hysteresis so diagonal tilts do not oscillate between axes.
    stick_nav: [i8; 2],
}

impl Pad {
    fn brand(&self) -> PadBrand {
        match self.controller.kind {
            pad::TYPE_PS3 | pad::TYPE_PS4 | pad::TYPE_PS5 => PadBrand::PlayStation,
            pad::TYPE_NINTENDO_SWITCH_PRO => PadBrand::Nintendo,
            // The Joy-Con types of SDL 2.24+.
            8..=10 => PadBrand::Nintendo,
            _ => PadBrand::Xbox,
        }
    }

    fn detected_kind(&self) -> u8 {
        match self.controller.kind {
            pad::TYPE_XBOX360 | pad::TYPE_XBOXONE => CTYPE_XBOX,
            pad::TYPE_PS3 | pad::TYPE_PS4 | pad::TYPE_PS5 => CTYPE_PS,
            pad::TYPE_NINTENDO_SWITCH_PRO | 8..=10 => CTYPE_NINTENDO,
            _ => CTYPE_UNKNOWN,
        }
    }

    fn has_touchpad_click(&self) -> bool {
        matches!(self.controller.kind, pad::TYPE_PS3 | pad::TYPE_PS4 | pad::TYPE_PS5)
            || self.controller.buttons & (1 << pad::TOUCHPAD) != 0
    }

    fn update(&mut self, settings: PadSettings) {
        if let Ok(mut raw) = self.raw.lock() {
            *raw = (self.raw_buttons, self.raw_axes);
        }
        let state = self.mapping.apply(self.raw_buttons, self.raw_axes, settings);
        let buttons = if self.mapping.emulates_clickpad(self.has_touchpad_click()) {
            clickpad(state.buttons, &mut self.clickpad_swallowed)
        } else {
            state.buttons
        };
        self.report = Report { buttons, ..state };
    }

    fn release_mouse_and_touch(&mut self, queue: &mut InputQueue) {
        self.mouse.release(queue);
        self.touchpad.release(queue);
        for &(touchpad, finger) in &self.contacts {
            let _ = queue.send_controller_touch(
                self.sent_as,
                touch_event::CANCEL,
                touchpad,
                finger,
                0.0,
                0.0,
                0.0,
            );
        }
        self.contacts.clear();
    }
}

/// The game controllers plugged into the TV, each in a player slot.
pub struct Pads {
    pads: BTreeMap<i32, Pad>,
    /// The Controller buttons page's mappings, by controller model.
    pub mappings: BTreeMap<String, Mapping>,
    settings: PadSettings,
    controllers: Controllers,
    quit: u32,
    back_opens_menu: bool,
    guide_hold: Option<Duration>,
    mouse_emulation: bool,
    analog_scrolling: AnalogScrolling,
    precision: bool,
    touchpad_as_mouse: bool,
    motion: bool,
    disable_rumble: bool,
    rumble_feel: RumbleFeel,
}

impl Default for Pads {
    fn default() -> Self {
        Self {
            pads: BTreeMap::new(),
            mappings: BTreeMap::new(),
            settings: PadSettings::default(),
            controllers: Controllers::PlayerEach,
            quit: 0,
            back_opens_menu: false,
            guide_hold: None,
            mouse_emulation: true,
            analog_scrolling: AnalogScrolling::default(),
            precision: false,
            touchpad_as_mouse: false,
            motion: false,
            disable_rumble: false,
            rumble_feel: RumbleFeel::default(),
        }
    }
}

impl Pads {
    /// Takes the Controller settings; the next state each controller sends follows them.
    pub fn configure(&mut self, settings: &Settings) {
        self.settings = PadSettings::from(settings);
        self.controllers = Controllers::from_saved(settings.controllers, settings.multi_controller);
        self.quit = quit_mask(settings.gamepad_quit_combo);
        self.back_opens_menu = settings.back_opens_menu;
        self.guide_hold = (settings.guide_hold_ms > 0).then(|| Duration::from_millis(u64::from(settings.guide_hold_ms)));
        self.mouse_emulation = settings.controller_mouse;
        self.analog_scrolling = settings.analog_scrolling;
        self.precision = settings.mouse_fixed_step;
        self.touchpad_as_mouse = settings.gamepad_touchpad_as_mouse;
        self.motion = settings.controller_motion;
        self.disable_rumble = settings.disable_rumble;
        self.rumble_feel = settings.rumble_feel;
        let one_player = self.controllers == Controllers::OnePlayer;
        for pad in self.pads.values_mut() {
            pad.sent_as = if one_player { 0 } else { pad.index };
            if self.guide_hold.is_none() && matches!(pad.guide, Guide::Held(_) | Guide::Opened) {
                pad.guide = Guide::Up;
            }
        }
    }

    /// Takes the saved mappings; each controller streams with its model's.
    pub fn set_mappings(&mut self, mappings: BTreeMap<String, Mapping>) {
        for pad in self.pads.values_mut() {
            pad.mapping = mappings.get(&pad.key).cloned().unwrap_or_default();
        }
        self.mappings = mappings;
    }

    /// The controllers for the launcher's Controller pages.
    pub fn view(&self) -> PadsView {
        PadsView {
            pads: self
                .pads
                .values()
                .map(|pad| {
                    let raw = pad.raw.clone();
                    PadEntry {
                        index: pad.index,
                        key: pad.key.clone(),
                        name: pad.controller.name.clone(),
                        brand: pad.brand(),
                        read_raw: Some(Arc::new(move || raw.lock().map(|r| *r).unwrap_or_default())),
                    }
                })
                .collect(),
            mappings: self.mappings.clone(),
            swap_face_buttons: self.settings.swap,
        }
    }

    /// Opens a plugged-in controller; returns its name and instance id.
    pub fn added(&mut self, sdl: &Sdl, device_index: i32) -> Option<(String, i32)> {
        let controller = Controller::open(sdl, device_index)?;
        if self.pads.contains_key(&controller.instance_id) {
            controller.close(sdl);
            return None;
        }
        let used: Vec<u8> = self.pads.values().map(|p| p.index).collect();
        let Some(index) = (0..MAX_PADS as u8).find(|i| !used.contains(i)) else {
            controller.close(sdl);
            return None;
        };
        let key = if controller.vendor != 0 || controller.product != 0 {
            format!("usb:{:04x}:{:04x}", controller.vendor, controller.product)
        } else {
            format!("name:{}", controller.name)
        };
        crate::logf!(
            "controller {index}: {} ({key}, type {}, sensors {}/{}, touchpads {})",
            controller.name,
            controller.kind,
            controller.accel,
            controller.gyro,
            controller.touchpads
        );
        let name = controller.name.clone();
        let instance_id = controller.instance_id;
        let mapping = self.mappings.get(&key).cloned().unwrap_or_default();
        let sent_as = if self.controllers == Controllers::OnePlayer { 0 } else { index };
        self.pads.insert(
            instance_id,
            Pad {
                controller,
                index,
                sent_as,
                key,
                mapping,
                raw: Raw::default(),
                raw_buttons: 0,
                raw_axes: [0; 6],
                report: Report::default(),
                clickpad_swallowed: 0,
                back_waiting: false,
                guide: Guide::Up,
                guide_bit: 1 << pad::GUIDE,
                mouse: Mouse::default(),
                touchpad: Touchpad::default(),
                contacts: Vec::new(),
                stick_nav: [0, 0],
            },
        );
        Some((name, instance_id))
    }

    /// Releases held controller-mouse buttons, touchpad-as-mouse buttons, and active controller
    /// touchpad contacts for `instance_id` before removing the controller.
    pub fn release_mouse(&mut self, queue: &mut InputQueue, instance_id: i32) {
        if let Some(pad) = self.pads.get_mut(&instance_id) {
            pad.release_mouse_and_touch(queue);
        }
    }

    /// Forgets a removed controller; returns the gamepad number the PC knew it as.
    pub fn removed(&mut self, sdl: &Sdl, instance_id: i32) -> Option<u8> {
        let pad = self.pads.remove(&instance_id)?;
        pad.controller.close(sdl);
        Some(pad.sent_as)
    }

    pub fn close_all(&mut self, sdl: &Sdl) {
        for pad in self.pads.values() {
            pad.controller.close(sdl);
        }
        self.pads.clear();
    }

    /// The gamepads the PC sees: none with Controllers off, player 1 alone with One player.
    fn mask(&self) -> u16 {
        match self.controllers {
            Controllers::Off => 0,
            Controllers::OnePlayer => u16::from(!self.pads.is_empty()),
            Controllers::PlayerEach => self.pads.values().fold(0, |m, p| m | (1 << p.index)),
        }
    }

    /// The gamepads a stream starts with: player 1 at least, unless controllers are off.
    pub fn launch_mask(&self) -> u16 {
        match self.controllers {
            Controllers::Off => 0,
            _ => self.mask().max(1),
        }
    }

    fn sends(&self) -> bool {
        self.controllers != Controllers::Off
    }

    pub fn count(&self) -> usize {
        self.pads.len()
    }

    /// Whether the currently configured controller settings swap the south/east face buttons.
    pub fn swap_face_buttons(&self) -> bool {
        self.settings.swap
    }

    /// The glyph brand (`Xbox`, `PlayStation`, `Nintendo`) for `instance_id`, if connected.
    pub fn brand(&self, instance_id: i32) -> Option<PadBrand> {
        self.pads.get(&instance_id).map(Pad::brand)
    }

    /// Whether LT / RT are currently pulled past the release threshold on any connected controller.
    pub fn triggers_held(&self) -> [bool; 2] {
        let mut held = [false; 2];
        for pad in self.pads.values() {
            held[0] |= pad.raw_axes[usize::from(pad::AXIS_TRIGGERLEFT)] > crate::input::Triggers::RELEASED;
            held[1] |= pad.raw_axes[usize::from(pad::AXIS_TRIGGERRIGHT)] > crate::input::Triggers::RELEASED;
        }
        held
    }

    /// Releases every held button, stick, trigger, controller-mouse button and touchpad contact on
    /// the PC (when opening the Control Center or ending a stream).
    pub fn release(&mut self, queue: &mut InputQueue) {
        let (mask, sends) = (self.mask(), self.sends());
        for pad in self.pads.values_mut() {
            pad.release_mouse_and_touch(queue);
            pad.raw_buttons = 0;
            pad.raw_axes = [0; 6];
            pad.clickpad_swallowed = 0;
            pad.back_waiting = false;
            pad.guide = Guide::Up;
            pad.report = Report::default();
            Self::send(queue, pad, mask, sends);
        }
    }

    /// Stops rumble on every connected controller (when opening the Control Center or ending a
    /// stream).
    pub fn stop_rumble(&self, sdl: &Sdl) {
        for pad in self.pads.values().filter(|p| p.controller.rumble) {
            pad.controller.rumble(sdl, 0, 0);
        }
    }

    /// Announces every controller to a stream that just started.
    pub fn announce_all(&mut self, queue: &mut InputQueue) {
        let ids: Vec<i32> = self.pads.keys().copied().collect();
        for id in ids {
            if let Some(pad) = self.pads.get_mut(&id) {
                pad.raw_buttons = 0;
                pad.raw_axes = [0; 6];
                pad.update(self.settings);
            }
            self.announce(queue, id);
        }
    }

    pub fn announce(&mut self, queue: &mut InputQueue, instance_id: i32) {
        if !self.sends() {
            return;
        }
        let mask = self.mask();
        let motion = self.motion;
        let Some(pad) = self.pads.get(&instance_id) else {
            return;
        };
        let c = &pad.controller;
        let kind = pad.mapping.arrival_type(pad.detected_kind());
        let mut supported = 0u32;
        for (i, flag) in nightjar_desktop_config::gamepad_types::BUTTON_MAP.iter().enumerate() {
            if c.buttons & (1 << i) != 0 {
                supported |= pad.mapping.buttons[i].unwrap_or(*flag);
            }
        }
        let mut caps = 0u16;
        if c.triggers {
            caps |= capability::ANALOG_TRIGGERS;
        }
        if c.rumble {
            caps |= capability::RUMBLE;
        }
        if c.touchpads > 0 {
            caps |= capability::TOUCHPAD;
        }
        if c.touchpads > 1 {
            caps |= capability::DUAL_TOUCHPAD;
        }
        if motion && c.accel {
            caps |= capability::ACCEL;
        }
        if motion && c.gyro {
            caps |= capability::GYRO;
        }
        let caps = pad.mapping.arrival_capabilities(caps);
        if c.vendor != 0 {
            let _ = queue.send_controller_identity(pad.sent_as, c.vendor, c.product);
        }
        let _ = queue.send_controller_arrival(pad.sent_as, mask, kind, supported, caps);
    }

    pub fn send_removed(&self, queue: &mut InputQueue, number: u8) {
        if !self.sends() {
            return;
        }
        if self.controllers == Controllers::OnePlayer && !self.pads.is_empty() {
            // Other controllers share player 1 (`self.mask() == 1`); resend the active (or first
            // remaining) pad's report so stuck buttons/axes from the disconnected controller clear
            // immediately without detaching Slot 0.
            if let Some(pad) = self
                .pads
                .values()
                .find(|p| !p.mouse.active && p.report != Report::default())
                .or_else(|| self.pads.values().next())
            {
                Self::send(queue, pad, self.mask(), true);
            }
            return;
        }
        let _ = queue.send_controller(u16::from(number), self.mask(), 0, 0, 0, (0, 0), (0, 0));
    }

    fn send(queue: &mut InputQueue, pad: &Pad, mask: u16, sends: bool) {
        if !sends {
            return;
        }
        let report = if pad.mouse.active { Report::default() } else { pad.report };
        let _ = queue.send_controller(
            u16::from(pad.sent_as),
            mask,
            host_buttons(report.buttons, queue.controller_identity()),
            report.lt,
            report.rt,
            report.ls,
            report.rs,
        );
    }

    /// Outside a stream: keeps the physical state for the Controller test page.
    pub fn observe_button(&mut self, instance_id: i32, b: u8, down: bool) {
        if let Some(pad) = self.pads.get_mut(&instance_id)
            && b < 21
        {
            if down {
                pad.raw_buttons |= 1 << b;
            } else {
                pad.raw_buttons &= !(1 << b);
            }
            pad.update(self.settings);
        }
    }

    pub fn observe_axis(&mut self, instance_id: i32, axis: u8, value: i16) {
        if let Some(pad) = self.pads.get_mut(&instance_id)
            && let Some(slot) = pad.raw_axes.get_mut(usize::from(axis))
        {
            *slot = value;
            pad.update(self.settings);
        }
    }

    /// A button press or release in a stream; what it asks the app to do, if anything.
    pub fn button(&mut self, queue: &mut InputQueue, instance_id: i32, b: u8, down: bool) -> Option<Action> {
        let (settings, mask, sends) = (self.settings, self.mask(), self.sends());
        let (guide_hold, quit, back_opens_menu) = (self.guide_hold, self.quit, self.back_opens_menu);
        let (mouse_emulation, precision) = (self.mouse_emulation, self.precision);
        let menu = nightjar_desktop_config::shortcuts::stream_controls_mask();
        let pad = self.pads.get_mut(&instance_id)?;
        if b >= 21 {
            return None;
        }
        if self.touchpad_as_mouse && b == pad::TOUCHPAD {
            pad.touchpad.button(down, queue);
            return None;
        }
        let flag = 1u32 << b;
        // With "Back button as Guide" Back is the PC's Guide, held for the Control Center like
        // Guide; its bit stays Back's for the local chords below.
        let guide = b == pad::GUIDE || (settings.back_as_guide && b == pad::BACK);
        if guide_hold.is_some() && guide {
            let now = Instant::now();
            match (down, pad.guide) {
                (true, held) => {
                    if matches!(held, Guide::Tapped(_)) {
                        pad.raw_buttons &= !pad.guide_bit;
                        pad.update(settings);
                        Self::send(queue, pad, mask, sends);
                    }
                    if pad.raw_buttons != 0 {
                        pad.guide = Guide::Passed;
                    } else {
                        pad.guide = Guide::Held(now);
                        pad.guide_bit = flag;
                        return None;
                    }
                }
                (false, Guide::Held(_)) => {
                    // Let go before the Control Center: the PC gets the whole press.
                    pad.raw_buttons |= flag;
                    pad.guide_bit = flag;
                    pad.guide = Guide::Tapped(now);
                    pad.update(settings);
                    Self::send(queue, pad, mask, sends);
                    return None;
                }
                (false, Guide::Opened | Guide::Tapped(_)) => {
                    if pad.guide == Guide::Opened {
                        pad.guide = Guide::Up;
                    }
                    return None;
                }
                (false, Guide::Up | Guide::Passed) => pad.guide = Guide::Up,
            }
        } else if down && matches!(pad.guide, Guide::Held(_)) {
            // Another button while Guide is held: a chord for the PC, Guide first.
            pad.raw_buttons |= pad.guide_bit;
            pad.guide = Guide::Passed;
        }
        if back_opens_menu && b == pad::BACK {
            // Back is Nightjar's and never reaches the PC. Pressed while only buttons of a quit
            // combo with Back are held, it waits for the combo's last button.
            if !down {
                return std::mem::take(&mut pad.back_waiting).then_some(Action::Menu);
            }
            let held = pad.raw_buttons | flag;
            if held != quit && held != menu {
                pad.back_waiting = pad.raw_buttons != 0 && held & !quit == 0;
                return (!pad.back_waiting).then_some(Action::Menu);
            }
            pad.back_waiting = true;
        } else if down {
            pad.raw_buttons |= flag;
        } else {
            pad.raw_buttons &= !flag;
        }
        let held = pad.raw_buttons | if pad.back_waiting { 1 << pad::BACK } else { 0 };
        if down && (held == quit || held == menu) {
            let action = if held == quit { Action::Quit } else { Action::Menu };
            pad.raw_buttons = 0;
            pad.back_waiting = false;
            pad.raw_axes = [0; 6];
            pad.mouse.release(queue);
            pad.touchpad.release(queue);
            pad.update(settings);
            Self::send(queue, pad, mask, sends);
            return Some(action);
        }
        pad.update(settings);
        let action = pad.mouse.update(pad.report, mouse_emulation, precision, Instant::now(), queue);
        Self::send(queue, pad, mask, sends);
        action.map(Action::Mouse)
    }

    pub fn axis(&mut self, queue: &mut InputQueue, instance_id: i32, axis: u8, value: i16) {
        let (settings, mask, sends) = (self.settings, self.mask(), self.sends());
        let Some(pad) = self.pads.get_mut(&instance_id) else {
            return;
        };
        let Some(slot) = pad.raw_axes.get_mut(usize::from(axis)) else {
            return;
        };
        *slot = value;
        pad.update(settings);
        Self::send(queue, pad, mask, sends);
    }

    /// A finger on a controller's touchpad: the PC's touchpad, or its mouse with the setting.
    pub fn touchpad(&mut self, queue: &mut InputQueue, event: &sdl::Event) {
        let (as_mouse, sends) = (self.touchpad_as_mouse, self.sends());
        let Some(pad) = self.pads.get_mut(&event.controller_which()) else {
            return;
        };
        let kind = event.kind();
        let (touchpad, finger, x, y, pressure) = event.controller_touchpad();
        if as_mouse {
            pad.touchpad.touch(kind, (touchpad, finger), x, y, queue);
            return;
        }
        if !sends || pad.mapping.drops_motion_and_touchpad() {
            return;
        }
        let contact = (touchpad as u8, finger as u32);
        let phase = match kind {
            sdl::CONTROLLERTOUCHPADDOWN => {
                if !pad.contacts.contains(&contact) && pad.contacts.len() < 8 {
                    pad.contacts.push(contact);
                }
                touch_event::DOWN
            }
            sdl::CONTROLLERTOUCHPADUP => {
                pad.contacts.retain(|&c| c != contact);
                touch_event::UP
            }
            _ => touch_event::MOVE,
        };
        let _ = queue.send_controller_touch(pad.sent_as, phase, contact.0, contact.1, x, y, pressure);
    }

    /// A motion sensor's reading, which the PC asked for.
    pub fn sensor(&mut self, queue: &mut InputQueue, event: &sdl::Event) {
        if !self.motion || !self.sends() {
            return;
        }
        let Some(pad) = self.pads.get(&event.controller_which()) else {
            return;
        };
        if pad.mapping.drops_motion_and_touchpad() {
            return;
        }
        let (sensor, [x, y, z]) = event.controller_sensor();
        match sensor {
            sdl::SENSOR_ACCEL => {
                let _ = queue.send_controller_motion(pad.sent_as, motion_type::ACCEL, x, y, z);
            }
            sdl::SENSOR_GYRO => {
                let deg = 57.295_78;
                let [x, y, z] = pad.mapping.map_gyro([x * deg, y * deg, z * deg]);
                let _ = queue.send_controller_motion(pad.sent_as, motion_type::GYRO, x, y, z);
            }
            _ => {}
        }
    }

    /// The PC asks for a controller's motion sensor at `rate_hz` (0 stops it).
    pub fn set_motion(&self, sdl: &Sdl, number: u16, kind: u8, rate_hz: u16) {
        if !self.motion {
            return;
        }
        let sensor = match kind {
            motion_type::ACCEL => sdl::SENSOR_ACCEL,
            motion_type::GYRO => sdl::SENSOR_GYRO,
            _ => return,
        };
        for pad in self.pads.values().filter(|p| u16::from(p.sent_as) == number) {
            let on = rate_hz != 0 && !pad.mapping.drops_motion_and_touchpad();
            if !pad.controller.set_sensor(sdl, sensor, on) && on {
                crate::logf!("controller {}: motion sensor {sensor} did not start", pad.index);
            }
        }
    }

    /// Stops every motion sensor (the stream ended).
    pub fn stop_motion(&self, sdl: &Sdl) {
        for pad in self.pads.values() {
            if pad.controller.accel {
                pad.controller.set_sensor(sdl, sdl::SENSOR_ACCEL, false);
            }
            if pad.controller.gyro {
                pad.controller.set_sensor(sdl, sdl::SENSOR_GYRO, false);
            }
        }
    }

    /// Holding Guide, on the app's tick: true when a Guide held for the setting's time opens the
    /// Control Center. A short press's release goes out here once the PC has seen it down.
    pub fn guide_tick(&mut self, queue: &mut InputQueue, now: Instant) -> bool {
        let (settings, mask, sends) = (self.settings, self.mask(), self.sends());
        let mut open = false;
        for pad in self.pads.values_mut() {
            match pad.guide {
                Guide::Held(at) if self.guide_hold.is_some_and(|hold| now.duration_since(at) >= hold) => {
                    pad.guide = Guide::Opened;
                    open = true;
                }
                Guide::Tapped(at) if now.duration_since(at) >= GUIDE_TAP => {
                    pad.raw_buttons &= !pad.guide_bit;
                    pad.guide = Guide::Up;
                    pad.update(settings);
                    Self::send(queue, pad, mask, sends);
                }
                _ => {}
            }
        }
        open
    }

    pub fn mouse_active(&self) -> bool {
        self.pads.values().any(|p| p.mouse.active)
    }

    /// The Control Center's switch: the controller mouse off for all, or on for the first
    /// controller. The PC sees the controller let go first.
    pub fn toggle_mouse(&mut self, queue: &mut InputQueue) -> bool {
        let (mask, sends) = (self.mask(), self.sends());
        if self.mouse_active() {
            for pad in self.pads.values_mut().filter(|p| p.mouse.active) {
                pad.mouse.set(false, queue);
                Self::send(queue, pad, mask, sends);
            }
            return false;
        }
        let Some(pad) = self.pads.values_mut().next() else {
            return false;
        };
        pad.mouse.set(true, queue);
        Self::send(queue, pad, mask, sends);
        true
    }

    /// Every stream starts with the controllers playing, not as a mouse.
    pub fn mouse_off(&mut self, queue: &mut InputQueue) {
        for pad in self.pads.values_mut() {
            pad.mouse.release(queue);
            pad.mouse.active = false;
            pad.mouse.from_menu = false;
            pad.touchpad.release(queue);
        }
    }

    /// Every 50 ms while the controller mouse is on: the sticks move and scroll.
    pub fn mouse_tick(&mut self, queue: &mut InputQueue, now: Instant) {
        let (scrolling, precision) = (self.analog_scrolling, self.precision);
        for pad in self.pads.values_mut() {
            pad.mouse.tick(pad.report, scrolling, precision, now, queue);
        }
    }

    /// What switching the controller mouse says, in the controller's own button names.
    pub fn mouse_toast(&self, active: bool) -> String {
        let (left, right, start) =
            PadBrand::mouse_toast_labels(self.pads.values().map(Pad::brand), self.settings.swap);
        match (active, self.mouse_emulation) {
            (true, true) => format!(
                "Controller mouse enabled. {left}/{right} click; D-pad scrolls. Hold {start} to return to gamepad."
            ),
            (true, false) => format!("Controller mouse enabled. {left}/{right} click; D-pad scrolls."),
            (false, _) => "Controller mouse disabled.".to_owned(),
        }
    }

    /// The left stick as menu navigation: independent X/Y latching with hysteresis so slight
    /// diagonal tilts never bounce between directions.
    pub fn stick_nav(&mut self, instance_id: i32, axis: u8, value: i16) -> Option<Nav> {
        const ENGAGE: i32 = 24_000;
        const RELEASE: i32 = 12_000;
        let pad = self.pads.get_mut(&instance_id)?;
        let (slot, neg, pos) = match axis {
            pad::AXIS_LEFTX => (0, Nav::Left, Nav::Right),
            pad::AXIS_LEFTY => (1, Nav::Up, Nav::Down),
            _ => return None,
        };
        let v = i32::from(value);
        let prev = pad.stick_nav[slot];
        let next = if v <= -ENGAGE {
            -1
        } else if v >= ENGAGE {
            1
        } else if v.abs() < RELEASE {
            0
        } else {
            prev
        };
        if next == prev {
            return None;
        }
        pad.stick_nav[slot] = next;
        match next {
            -1 => Some(neg),
            1 => Some(pos),
            _ => None,
        }
    }

    /// Rumble the host asked for on gamepad `number`, shaped by the Vibration setting.
    pub fn rumble(&self, sdl: &Sdl, number: u16, low: u16, high: u16) {
        if !rumble::allows(self.disable_rumble) {
            return;
        }
        let (low, high) = (rumble::shape(low, self.rumble_feel), rumble::shape(high, self.rumble_feel));
        for pad in self
            .pads
            .values()
            .filter(|p| u16::from(p.sent_as) == number && p.controller.rumble)
        {
            pad.controller.rumble(sdl, low, high);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nightjar_core::control::HostCapabilities;

    fn test_pad(instance_id: i32, index: u8, buttons: u32) -> Pad {
        Pad {
            controller: Controller {
                handle: std::ptr::NonNull::dangling(),
                instance_id,
                name: format!("Test Pad {instance_id}"),
                vendor: 0,
                product: 0,
                kind: 0,
                rumble: false,
                buttons: 0,
                triggers: false,
                accel: false,
                gyro: false,
                touchpads: 0,
            },
            index,
            sent_as: 0,
            key: format!("test:{instance_id}"),
            mapping: Mapping::default(),
            raw: Raw::default(),
            raw_buttons: 0,
            raw_axes: [0; 6],
            report: Report {
                buttons,
                ..Report::default()
            },
            clickpad_swallowed: 0,
            back_waiting: false,
            guide: Guide::Up,
            guide_bit: 1 << pad::GUIDE,
            mouse: Mouse::default(),
            touchpad: Touchpad::default(),
            contacts: Vec::new(),
            stick_nav: [0, 0],
        }
    }

    fn drain_controller_reports(queue: &mut InputQueue) -> Vec<(u16, u16, u16)> {
        let mut out = Vec::new();
        queue.drain(Instant::now(), false, &mut out);
        out.into_iter()
            .filter(|pkt| pkt.data.len() >= 18)
            .map(|pkt| {
                let number = u16::from_le_bytes([pkt.data[10], pkt.data[11]]);
                let mask = u16::from_le_bytes([pkt.data[12], pkt.data[13]]);
                let buttons = u16::from_le_bytes([pkt.data[16], pkt.data[17]]);
                (number, mask, buttons)
            })
            .collect()
    }

    #[test]
    fn one_player_send_removed_clears_stuck_input_and_preserves_remaining_active_pad() {
        let mut pads = Pads {
            controllers: Controllers::OnePlayer,
            ..Default::default()
        };
        let mut queue = InputQueue::new(&HostCapabilities {
            app_version: [7, 1, 431, -1],
            feature_flags: 0x03,
            ..Default::default()
        });

        // Disconnecting an active pad while another neutral pad remains sends a neutral report on Slot 0.
        pads.pads.insert(2, test_pad(2, 1, 0));
        pads.send_removed(&mut queue, 0);
        assert_eq!(drain_controller_reports(&mut queue), vec![(0, 1, 0)]);

        // If a remaining pad has live buttons held, its report is sent instead of zeroing active input.
        pads.pads.insert(3, test_pad(3, 2, button::B));
        pads.send_removed(&mut queue, 0);
        assert_eq!(drain_controller_reports(&mut queue), vec![(0, 1, button::B as u16)]);

        // Once the last pad is removed, Slot 0 clears with active mask 0.
        pads.pads.clear();
        pads.send_removed(&mut queue, 0);
        assert_eq!(drain_controller_reports(&mut queue), vec![(0, 0, 0)]);
    }
}
