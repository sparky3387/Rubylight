//! Input event dispatch and shared per-session injection state.

use anyhow::{Context, Result, bail};
use butterpollo_input_policy::hid_keymap::HidKey;
use butterpollo_input_policy::input::Input as Event;
use butterpollo_input_policy::input_policy::{VHF_AUTO, gamepad_profile};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    mem::size_of,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Devices::DeviceAndDriverInstallation::*,
        Foundation::*,
        Storage::FileSystem::*,
        System::StationsAndDesktops::*,
        UI::{
            Controls::*,
            Input::{KeyboardAndMouse::*, Pointer::*},
            WindowsAndMessaging::*,
        },
    },
    core::{GUID, PCWSTR},
};

mod administrator;
mod desktop;
mod dispatch;
mod display_rect;
mod dualsense_pad;
mod gamepad_backend;
mod gamepad_thread;
mod gamepads;
mod keyboard_mouse;
mod keyboard_scale;
mod lock_curtain;
mod private_pad;
mod steam_deck_pad;
mod switch2_pad;
mod touch_pen;
mod usbip_pad;
mod vhf_input;
mod vigem;
mod virtual_hid;
mod virtual_route;
mod xinput_pad;
mod xinputhid_target;

pub use administrator::{administrator_needed, limit_gamepad};
pub use desktop::{
    desktop_refused, follow_input_desktop, input_desktop_name, keep_on_input_desktop,
    on_input_desktop, secure_desktop_shown,
};
use display_rect::{Lookup, current_rect, rect_interval, reread_rect};
pub use display_rect::{OsCursorReading, RectHooks, set_rect_hooks};
#[cfg(test)]
use display_rect::{RECT_INTERVAL, WINDOW_RECT_INTERVAL, confines, cursor_in_stream, display_rect};
/// Gated fake pads for other modules' tests.
#[cfg(test)]
pub(crate) use gamepad_thread::tests::fake as fake_pads;
pub use gamepad_thread::{GamepadThread, PadReport};
pub use gamepads::{Gamepads, open_interface};
use keyboard_mouse::{
    EXPLICIT_EXTENDED_KEY, inject, is_modifier, keyboard_identity, mapped_keyboard_identity,
};
pub use private_pad::PrivatePads;
pub(crate) use private_pad::{XUSB, owner as pad_owner};
use touch_pen::{inject_pointer, refresh_due};
pub use usbip_pad::UsbipDriver;
pub use usbip_pad::invalidate_usbip_cache;
pub(crate) use usbip_pad::usbip_exe;
pub(crate) use virtual_hid::recover_mouse_keys;
pub(crate) use xinput_pad::interfaces as device_interfaces;

static HELD: std::sync::Mutex<BTreeMap<(bool, u32), usize>> =
    std::sync::Mutex::new(BTreeMap::new());
/// Process-global delivery route for currently pressed physical keys (`true` = VHF keyboard,
/// `false` = `SendInput`), shared across all concurrent [`Injector`] instances so multi-client
/// key-ups always release on the exact route that pressed the key (lock order: `SEND_ORDER` ->
/// `HELD` -> `HELD_KEY_ROUTES`).
static HELD_KEY_ROUTES: std::sync::Mutex<BTreeMap<HidKey, bool>> =
    std::sync::Mutex::new(BTreeMap::new());
/// Separates virtual-mouse button identities from SendInput button identities in [`HELD`]
/// so mixed-mode multi-client streams never suppress or misroute each other's presses.
const VIRTUAL_BUTTON_FLAG: u32 = 1 << 16;
/// Keeps sends in the order of their HELD updates without holding HELD through
/// SendInput, which another injector's thread waited behind: a delayed send holds it
/// from its update to its send, and a pass's send waits for it. Taken before HELD.
static SEND_ORDER: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Tap a Windows virtual-key (press then release) on whichever desktop
/// currently receives input, following the secure desktop when Windows refuses
/// — so a SYSTEM host can drive the sign-in screen's credential UI while the
/// workstation is locked. Runs on a throwaway thread so the secure-desktop
/// attachment never leaks onto the caller's thread. `vk` is a VIRTUAL_KEY code.
pub fn tap_key_on_input_desktop(vk: u16) -> bool {
    std::thread::spawn(move || {
        let make = |down: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    dwFlags: if down {
                        KEYBD_EVENT_FLAGS(0)
                    } else {
                        KEYEVENTF_KEYUP
                    },
                    ..Default::default()
                },
            },
        };
        let down_ok = inject(&[make(true)]) == 1;
        std::thread::sleep(Duration::from_millis(40));
        let up_ok = inject(&[make(false)]) == 1;
        down_ok && up_ok
    })
    .join()
    .unwrap_or(false)
}

pub fn capabilities(config: &butterpollo_config::config::Config) -> u32 {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    let mut flags = 0;
    if config.boolean("mouse", true)
        && config.boolean("native_pen_touch", true)
        // SAFETY: The module and symbol names are terminated static strings; the returned address is only checked for presence.
        && unsafe {
            GetModuleHandleW(windows::core::w!("user32.dll")).is_ok_and(|module| {
                GetProcAddress(module, windows::core::s!("CreateSyntheticPointerDevice")).is_some()
            })
        }
    {
        flags |= 1;
    }
    if config.boolean("controller", true)
        && !matches!(
            config.get("gamepad", "auto"),
            "disabled" | "vhf_xbox" | "vhf_xbox_one" | "vigem_x360" | "xinput_x360"
        )
    {
        // Stock moonlight-common-c gates BOTH controller touchpad AND controller motion
        // (`LiSendControllerMotionEvent`, InputStream.c) on `LI_FF_CONTROLLER_TOUCH_EVENTS` (0x02).
        // Keep it advertised for Switch / Switch 2 profiles so stock Moonlight sends gyro and
        // accelerometer reports; touchpad events on Switch pads are ignored by `Gamepads`.
        // The virtual DualShock 4 and DualSense have one touch surface, so a client's second
        // touchpad (a Steam Deck's right trackpad) is placed on its right half.
        flags |= 2;
    }
    if config.boolean("mouse", true)
        && config.boolean("native_touchpad", true)
        && (vhf_input::touchpad_available() || usbip_pad::usbip_available_cached())
        && crate::process::is_console_session_for_virtual_hid_quiet()
    {
        // A tablet's physical touchpad, as Moonlight V+'s and Foundation Sunshine's packets
        // carry it: one contact (LI_FF_TOUCHPAD_EVENTS) or a whole frame
        // (LI_FF_TOUCHPAD_FRAME_EVENTS) each. Replays on the first-party VHF Precision
        // Touchpad (or usbip-win2 fallback); without either, or in a Remote Desktop /
        // non-console session where virtual HID targets the console, the client keeps its
        // touchpad a mouse.
        flags |= 0x10 | 0x20;
    }
    flags
}

/// Minimum hold duration for zero-gap synthetic key taps (e.g. Xbox Moonlight's on-screen
/// keyboard sending `KeyDown` + `KeyUp` back-to-back with 0 ms delay), ensuring frame-polled
/// games and overlays (`GetAsyncKeyState`, DirectInput, VHF HID) observe the press.
const DEFAULT_SYNTHETIC_TAP_HOLD: Duration = Duration::from_millis(12);
/// Releases arriving faster than this after key-down cannot come from a physical switch
/// and are treated as programmatic zero-gap taps.
const SYNTHETIC_TAP_THRESHOLD: Duration = Duration::from_millis(5);

struct DeferredKeyRelease {
    key: u32,
    flags: u8,
    due: Instant,
}

pub struct Injector {
    keys: BTreeSet<u32>,
    key_sources: BTreeMap<u32, u32>,
    /// When each held host key actually went down, to detect zero-gap synthetic taps.
    key_pressed_at: BTreeMap<u32, Instant>,
    /// Key releases deferred to maintain [`Self::synthetic_tap_hold`], stored in key-up arrival order.
    deferred_key_releases: VecDeque<DeferredKeyRelease>,
    /// Hold window applied to zero-gap synthetic taps (`0` in tests unless opted in).
    synthetic_tap_hold: Duration,
    buttons: BTreeSet<u8>,
    /// Subset of `buttons` pressed via the virtual mouse, so releases always return
    /// to the exact route that pressed them even if readiness changes or another client
    /// uses SendInput.
    virtual_buttons: BTreeSet<u8>,
    touches: BTreeMap<u32, POINTER_TOUCH_INFO>,
    /// The pass's touch moves not yet injected, by client id: they go out in one frame.
    touch_moves: BTreeMap<u32, POINTER_TOUCH_INFO>,
    /// Touches on their way to mouse input, with a mouse or trackpad touch profile.
    touch_profile: butterpollo_input_policy::touch_profile::TouchProfile,
    touch_device: Option<HSYNTHETICPOINTERDEVICE>,
    pen_device: Option<HSYNTHETICPOINTERDEVICE>,
    pen: POINTER_PEN_INFO,
    /// When touch contacts and the pen were last injected.
    touch_refreshed: std::time::Instant,
    pen_refreshed: std::time::Instant,
    /// The controllers' thread: a controller session's ([`Self::use_gamepads`]), or one of
    /// its own started with the first controller event.
    gamepads: Option<std::sync::Arc<GamepadThread>>,
    /// The `gamepad` profile its own thread opens.
    gamepad_profile: u16,
    /// What wakes the control socket wait, for whichever thread the controllers get.
    feedback_waker: Option<std::sync::Arc<std::net::UdpSocket>>,
    /// The display's desktop rectangle, None until the display exists.
    rect: Option<RECT>,
    policy: butterpollo_input_policy::input_policy::Policy,
    /// The layout that gives keys the client did not normalize their scan codes (None:
    /// the host's), and the one asked for since. It takes over once no key is held, so
    /// a release sends its press's scan code.
    layout: Option<crate::keylayout::Layout>,
    next_layout: Option<crate::keylayout::Layout>,
    key_flags: BTreeMap<u32, u8>,
    /// Repeating key, its flags, the modifiers pressed around it at key-down
    /// and when it repeats.
    repeat: Option<(u32, u8, u8, std::time::Instant)>,
    /// Repeatable keys held below the active repeater, oldest first: the last
    /// resumes repeating when the active key is released.
    repeat_stack: Vec<(u32, u8, u8, std::time::Instant)>,
    scroll: [i32; 2],
    haptics: bool,
    /// The display absolute input maps onto, and when its rectangle was read.
    output: String,
    /// The stream's size: clients place absolute input on the whole stream,
    /// including the bars around a display of another shape.
    stream: Option<(u32, u32)>,
    rect_read: std::time::Instant,
    /// The display is changing its size ([`Self::hold_positions`]).
    resizing: bool,
    lookup: Option<Lookup>,
    /// The virtual screen (every display), which an unconfined cursor's clip covers: read by
    /// `os_cursor` once after each read of the display's rectangle, not on every call.
    virtual_screen: Option<RECT>,
    /// When absolute input was last reported ignored for a missing display.
    display_warned: Option<std::time::Instant>,
    /// Whether the client last moved the mouse by absolute position, and a
    /// left-button release held back meanwhile.
    absolute: bool,
    left_release: Option<std::time::Instant>,
    left_release_virtual: bool,
    forced_route: std::cell::Cell<Option<MouseRoute>>,
    pending: Pending,
    /// SendInput, or a stand-in in tests.
    inject: fn(&[INPUT]) -> usize,
    /// `inject_pointer` for touch frames, or a stand-in in tests.
    inject_touch: unsafe fn(HSYNTHETICPOINTERDEVICE, &[POINTER_TYPE_INFO]) -> Result<()>,
    warnings: std::sync::Arc<butterpollo_session::session::Warnings>,
    /// This stream holds a share of the virtual mouse (`mouse_mode` auto or virtual_mouse):
    /// mouse input goes to it while it is plugged in.
    virtual_mouse: bool,
    /// True when the virtual mouse is backed by the first-party VHF driver instead of usbip-win2.
    vhf_mouse: bool,
    /// True when physical keyboard input is routed through the first-party VHF keyboard child.
    vhf_keyboard: bool,
    /// True when the virtual Precision Touchpad is backed by the first-party VHF driver.
    vhf_touchpad: bool,
    /// Timestamp when mid-stream VHF Precision Touchpad recovery started, allowing
    /// transient `NoDriver`/open errors during PnP restart to settle before falling back.
    vhf_touchpad_recovery_since: Option<Instant>,
    /// Whether mouse input last went to the virtual mouse, to log when that changes.
    virtual_mouse_routed: std::sync::atomic::AtomicBool,
    /// This stream holds a cursor-suppression wake reference (`virtual_hid::acquire_cursor_wake`).
    cursor_wake: bool,
    /// Keyboard input arrived since the last relative mouse move (or stream start), so Windows'
    /// "hide pointer while typing" (`SPI_GETMOUSEVANISH`) may have hidden the OS cursor and the
    /// next absolute mouse move should issue a one-shot zero-drift wake if the cursor is hidden.
    vanish_wake_pending: std::cell::Cell<virtual_hid::VanishWake>,
    /// This stream holds a share of the virtual touchpad (`native_touchpad`).
    touchpad: bool,
    /// The touchpad's plugging was reported.
    touchpad_reported: bool,
    /// The code of the warning last set for the touchpad, so each packet need not look it up.
    touchpad_warned: Option<&'static str>,
    /// Keyboard-to-Guide-button hotkey state (`guide_button_hotkey`).
    guide_hotkey: butterpollo_input_policy::guide_hotkey::GuideHotkeyState,
    /// Whether the connected paired client/guest has Controllers permission (`1 << 8`).
    client_controller_allowed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MouseRoute {
    /// Moves, scrolls, and unowned pairs: virtual mouse when ready, otherwise SendInput.
    #[default]
    Auto,
    /// Pressed via SendInput; must release via SendInput.
    Injection,
    /// Pressed via the virtual mouse; must release via the virtual mouse.
    Virtual,
}

/// Keyboard and mouse input of one pass of the control loop, sent in one
/// SendInput call: a call cost 31-36 us whether it carried one input or
/// eight.
#[derive(Default)]
struct Pending {
    inputs: Vec<INPUT>,
    /// Parallel to `inputs`: the delivery route each input requires.
    routes: Vec<MouseRoute>,
    /// Each event's end in `inputs`, and its press if it is one.
    events: Vec<(usize, Option<Press>)>,
    /// Why events of the pass failed.
    errors: Vec<anyhow::Error>,
    /// Reusable scratch buffer for gamepad/motion/arrival events batched in one pass.
    pad_batch: Vec<Event>,
}
impl Pending {
    fn sync_routes(&mut self) {
        if self.inputs.is_empty() {
            self.routes.clear();
        }
    }
    fn push_auto(&mut self, input: INPUT) {
        self.sync_routes();
        self.inputs.push(input);
        self.routes.push(MouseRoute::Auto);
    }
    fn push_routed(&mut self, input: INPUT, route: MouseRoute) {
        self.sync_routes();
        self.inputs.push(input);
        self.routes.push(route);
    }
}

/// A key or button press, recorded as held once Windows takes it.
struct Press {
    keyboard: bool,
    id: u32,
    /// Unmapped keyboard identity; unused for mouse presses.
    source: u32,
    flags: u8,
    /// Whether it was counted in HELD, to count it out if Windows refuses it.
    counted: bool,
    /// The modifiers pressed around a key that repeats.
    repeat: Option<u8>,
    /// The key meant for the virtual keyboard, which repeats what it takes by itself.
    virtual_key: Option<HidKey>,
}

impl Injector {
    pub fn new(output: &str, profile: &str) -> Result<Self> {
        Self::new_options(
            output,
            profile,
            &butterpollo_config::config::Config::default(),
        )
    }
    pub fn new_options(
        output: &str,
        profile: &str,
        config: &butterpollo_config::config::Config,
    ) -> Result<Self> {
        Self::new_options_reported(output, profile, config, Default::default())
    }
    pub fn new_options_reported(
        output: &str,
        profile: &str,
        config: &butterpollo_config::config::Config,
        warnings: std::sync::Arc<butterpollo_session::session::Warnings>,
    ) -> Result<Self> {
        let profile = gamepad_profile(profile);
        let policy = butterpollo_input_policy::input_policy::Policy::resolve(config)?;
        // Keyboard, relative mouse and controllers must work before the
        // stream's display exists: a controller's arrival is sent only once.
        let mut injector = Self {
            keys: BTreeSet::new(),
            key_sources: BTreeMap::new(),
            key_pressed_at: BTreeMap::new(),
            deferred_key_releases: VecDeque::new(),
            synthetic_tap_hold: if cfg!(test) {
                Duration::ZERO
            } else {
                DEFAULT_SYNTHETIC_TAP_HOLD
            },
            buttons: BTreeSet::new(),
            virtual_buttons: BTreeSet::new(),
            touches: BTreeMap::new(),
            touch_moves: BTreeMap::new(),
            touch_profile: Default::default(),
            touch_device: None,
            pen_device: None,
            pen: Default::default(),
            touch_refreshed: std::time::Instant::now(),
            pen_refreshed: std::time::Instant::now(),
            gamepads: None,
            gamepad_profile: profile,
            feedback_waker: None,
            policy,
            layout: None,
            next_layout: None,
            key_flags: BTreeMap::new(),
            repeat: None,
            repeat_stack: Vec::new(),
            scroll: [0; 2],
            haptics: true,
            rect: None,
            output: output.to_owned(),
            stream: None,
            rect_read: std::time::Instant::now(),
            resizing: false,
            lookup: None,
            virtual_screen: None,
            display_warned: None,
            absolute: false,
            left_release: None,
            left_release_virtual: false,
            forced_route: std::cell::Cell::new(None),
            pending: Pending::default(),
            inject,
            inject_touch: inject_pointer,
            warnings,
            virtual_mouse: false,
            vhf_mouse: false,
            vhf_keyboard: false,
            vhf_touchpad: false,
            vhf_touchpad_recovery_since: None,
            virtual_mouse_routed: std::sync::atomic::AtomicBool::new(false),
            cursor_wake: false,
            vanish_wake_pending: std::cell::Cell::new(virtual_hid::VanishWake::Armed),
            touchpad: false,
            touchpad_reported: false,
            touchpad_warned: None,
            guide_hotkey: Default::default(),
            client_controller_allowed: true,
        };
        injector.look_up(output);
        injector.start_virtual_devices();
        Ok(injector)
    }
    /// Updates whether the paired client/guest holds Controllers permission (`1 << 8`).
    /// If permission is revoked while `guide_button_hotkey` is held, releases Guide cleanly.
    pub fn set_client_controller_allowed(&mut self, allowed: bool) {
        self.client_controller_allowed = allowed;
        if !allowed
            && self.guide_hotkey.release()
            && let Some(gamepads) = &self.gamepads
        {
            gamepads.set_guide_override(false);
        }
    }
    /// The keyboard layout keys the client did not normalize go with (None: the host's),
    /// read by the control loop from the device's report (0x553E) and `keyboard_layout`.
    /// It takes over at [`Self::follow_keyboard_layout`].
    pub fn set_keyboard_layout(&mut self, layout: Option<crate::keylayout::Layout>) {
        self.next_layout = layout;
    }
    /// Each pass: the layout set last takes over once no key is held, so a release sends
    /// its press's scan code.
    pub fn follow_keyboard_layout(&mut self) {
        let klid = |layout: &Option<crate::keylayout::Layout>| layout.as_ref().map(|l| l.klid());
        if self.keys.is_empty() && klid(&self.layout) != klid(&self.next_layout) {
            self.layout = self.next_layout.clone();
            tracing::info!(layout = ?self.layout, "keys follow a keyboard layout");
        }
    }
    /// Compatibility wrapper for callers that still invoke this before [`Self::due`].
    /// [`Self::due`] now releases both virtual and injected deferred left-button releases
    /// under a single timestamp.
    pub fn flush_virtual_left_release(&mut self) -> Result<()> {
        if self.left_release_virtual
            && self
                .left_release
                .is_some_and(|due| std::time::Instant::now() >= due)
        {
            return self.release_deferred_left(false);
        }
        Ok(())
    }
    /// While Quick Suspend freezes the game, clears pending key repeats so `next_due()` never
    /// spins on past-due repeats, and releases any due deferred left-button click across both
    /// virtual and `SendInput` routes.
    pub fn flush_suspended(&mut self) -> Result<()> {
        self.repeat = None;
        self.repeat_stack.clear();
        let mut first = None;
        if self
            .left_release
            .is_some_and(|due| std::time::Instant::now() >= due)
            && let Err(error) = self.release_deferred_left(false)
        {
            first.get_or_insert(error);
        }
        if let Err(error) = self.release_due_deferred_keys() {
            first.get_or_insert(error);
        }
        first.map_or(Ok(()), Err)
    }
    pub fn refresh(&mut self) -> Result<()> {
        // Every step runs even when an earlier one fails; the first error is
        // reported. A failed step is not retried before its next due time.
        let mut first = None;
        let mut keep = |result: Result<()>| {
            if let Err(error) = result {
                first.get_or_insert(error);
            }
        };
        keep(self.due());
        let now = std::time::Instant::now();
        // A game can change its display's resolution or position mid-stream,
        // and the stream's display can appear after input began.
        self.settle_lookup(false);
        if !self.resizing && self.rect_read.elapsed() >= rect_interval(&self.output) {
            if self.rect.is_none() {
                self.resolve_rect();
            } else {
                self.rect_read = now;
                self.rect = reread_rect(&self.output, self.rect, current_rect(&self.output));
                // With it, `os_cursor` reads the virtual screen again on its next call.
                self.virtual_screen = None;
            }
        }
        if refresh_due(&mut self.touch_refreshed, now) {
            keep(self.inject_touches());
        }
        if refresh_due(&mut self.pen_refreshed, now)
            && self.pen.pointerInfo.pointerFlags != POINTER_FLAG_NONE
            && let Some(device) = self.pen_device
        {
            // SAFETY: The injector still owns the pen device and the borrowed frame is initialized as pen input.
            keep(unsafe {
                inject_pointer(
                    device,
                    &[POINTER_TYPE_INFO {
                        r#type: PT_PEN,
                        Anonymous: POINTER_TYPE_INFO_0 { penInfo: self.pen },
                    }],
                )
            });
        }
        first.map_or(Ok(()), Err)
    }
    fn flush_and_sync(&mut self) {
        let order = SEND_ORDER.lock().unwrap();
        self.flush_and_sync_locked(&order);
    }
    fn flush_and_sync_locked(&mut self, order: &std::sync::MutexGuard<'_, ()>) {
        self.flush_locked(order);
        self.pending.sync_routes();
        self.virtual_buttons
            .retain(|button| self.buttons.contains(button));
    }
    fn release_button_on_route(&self, button: u8, was_virtual: bool, teardown: bool) -> Result<()> {
        let order = SEND_ORDER.lock().unwrap();
        self.release_button_on_route_locked(&order, button, was_virtual, teardown)
    }
    fn with_forced_route<R>(&self, route: MouseRoute, f: impl FnOnce() -> R) -> R {
        struct ForcedRouteReset<'a>(&'a std::cell::Cell<Option<MouseRoute>>);
        impl Drop for ForcedRouteReset<'_> {
            fn drop(&mut self) {
                self.0.set(None);
            }
        }
        self.forced_route.set(Some(route));
        let _reset = ForcedRouteReset(&self.forced_route);
        f()
    }
    fn release_button_on_route_locked(
        &self,
        order: &std::sync::MutexGuard<'_, ()>,
        button: u8,
        was_virtual: bool,
        teardown: bool,
    ) -> Result<()> {
        let held_id = u32::from(button) | if was_virtual { VIRTUAL_BUTTON_FLAG } else { 0 };
        let route = if was_virtual {
            MouseRoute::Virtual
        } else {
            MouseRoute::Injection
        };
        self.with_forced_route(route, || {
            if teardown {
                self.release_owned_locked(order, false, held_id, Self::button(button, false))
            } else {
                self.held_locked(
                    order,
                    false,
                    held_id,
                    false,
                    true,
                    Self::button(button, false),
                )
            }
        })
    }
    fn release_deferred_left(&mut self, teardown: bool) -> Result<()> {
        let order = SEND_ORDER.lock().unwrap();
        self.release_deferred_left_locked(&order, teardown)
    }
    fn release_deferred_left_locked(
        &mut self,
        order: &std::sync::MutexGuard<'_, ()>,
        teardown: bool,
    ) -> Result<()> {
        if self.left_release.take().is_none() {
            return Ok(());
        }
        let was_virtual = std::mem::take(&mut self.left_release_virtual);
        self.release_button_on_route_locked(order, 1, was_virtual, teardown)
    }
    /// The controllers' thread, started here when the injector has none yet: making an
    /// injector starts no thread a controller session's would replace at once.
    fn gamepads(&mut self) -> std::io::Result<&std::sync::Arc<GamepadThread>> {
        if self.gamepads.is_none() {
            let gamepads = GamepadThread::new(
                self.gamepad_profile,
                self.policy.clone(),
                self.warnings.clone(),
            )?;
            if let Some(waker) = &self.feedback_waker {
                gamepads.set_feedback_waker(waker.clone());
            }
            if !self.haptics {
                gamepads.set_haptics(false);
            }
            self.gamepads = Some(std::sync::Arc::new(gamepads));
        }
        Ok(self.gamepads.as_ref().expect("started above"))
    }
    /// Feedback and motion-sensor requests from the virtual gamepads for the
    /// client, collected since the last call.
    pub fn controller_audio(&self, id: u16, kind: u16, payload: &[u8]) {
        if let Some(gamepads) = &self.gamepads {
            gamepads.audio(id, kind, payload);
        }
    }
    pub fn controller_audio_ready(&self, id: u16) -> bool {
        self.gamepads
            .as_ref()
            .is_some_and(|gamepads| gamepads.controller_audio_ready(id))
    }
    pub fn gamepad_reports(&self) -> impl Iterator<Item = PadReport> + '_ {
        self.gamepads.iter().flat_map(|gamepads| gamepads.reports())
    }
    /// Wake the control socket wait when the driver posts feedback. The socket
    /// must be connected and nonblocking before accepting controller input.
    pub fn set_feedback_waker(&mut self, waker: std::sync::Arc<std::net::UdpSocket>) {
        if let Some(gamepads) = &self.gamepads {
            gamepads.set_feedback_waker(waker.clone());
        }
        self.feedback_waker = Some(waker);
    }
    pub fn feedback_allowed(&self, kind: u16) -> bool {
        // 0x5504: Steam Controller haptics, withheld like rumble; its
        // settings (0x5505) are not feedback a player feels.
        !matches!(kind, 0x010b | 0x5500 | 0x5503 | 0x5504 | 0x5601)
            || (self.policy.forward_rumble && self.haptics)
    }
    /// The driver worker keeps ownership of its slots until unplug completes.
    /// Disconnecting a peer must not wait for that driver on the control thread.
    pub fn use_gamepads(&mut self, gamepads: std::sync::Arc<GamepadThread>) {
        if let Some(own) = self.gamepads.take() {
            drop(own.stop());
        }
        gamepads.activate();
        if let Some(waker) = &self.feedback_waker {
            gamepads.set_feedback_waker(waker.clone());
        }
        if !self.haptics {
            gamepads.set_haptics(false);
        }
        self.gamepads = Some(gamepads);
    }
    pub fn detach_gamepads(&mut self) {
        if let Some(gamepads) = &self.gamepads {
            gamepads.park();
            if std::sync::Arc::strong_count(gamepads) == 1 {
                drop(gamepads.stop());
            }
        }
    }
    /// Lets go of the mouse buttons, deferred left click, touches, pen and touchpad this
    /// injector holds while keeping its held keyboard keys and controllers: used when
    /// pointer ownership changes hands (`butterpollo_session::multiclient::Kbm`) so bumping
    /// the mouse during shared-keyboard co-op never drops held movement keys.
    pub fn release_mouse(&mut self) {
        if let Err(error) = self.release_pointers_with(false) {
            tracing::warn!(%error, "mouse release incomplete");
        }
    }
    /// Lets go of the keys, mouse buttons and touches this injector holds and keeps its
    /// controllers: used when a guest loses keyboard-and-mouse permission.
    pub fn release_keyboard_mouse(&mut self) {
        if let Err(error) = self.release_pointers_with(true) {
            tracing::warn!(%error, "keyboard and mouse release incomplete");
        }
    }
    pub fn release_all(&mut self) {
        if let Some(gamepads) = &self.gamepads {
            gamepads.release_all();
        }
        if let Err(error) = self.release_pointers_with(true) {
            tracing::warn!(%error, "input cleanup incomplete");
        }
    }
    fn release_pointers(&mut self) -> Result<()> {
        self.release_pointers_with(true)
    }
    fn release_pointers_with(&mut self, release_keys: bool) -> Result<()> {
        self.flush_and_sync();
        let mut failures: Vec<_> = std::mem::take(&mut self.pending.errors)
            .into_iter()
            .map(|error| format!("pending input: {error:#}"))
            .collect();
        let mut keep = |what: &str, result: Result<()>| {
            if let Err(error) = result {
                failures.push(format!("{what}: {error:#}"));
            }
        };
        self.scroll = [0; 2];
        if release_keys {
            self.repeat = None;
            self.repeat_stack.clear();
            // Every deferred key is still present in `self.keys` and `HELD` and will be
            // released in the loop below.
            self.deferred_key_releases.clear();
            self.key_pressed_at.clear();
            if self.guide_hotkey.release()
                && let Some(gamepads) = &self.gamepads
            {
                gamepads.set_guide_override(false);
            }
        }
        // The buttons a touch held are released below with the rest.
        self.touch_profile = Default::default();
        if self.left_release.is_some() {
            keep("deferred left button", self.release_deferred_left(true));
        }
        if release_keys {
            for key in &self.keys {
                keep(
                    &format!("key {key}"),
                    self.release_owned(
                        true,
                        *key,
                        self.key_scan(*key, false, self.key_flags.get(key).copied().unwrap_or(0)),
                    ),
                );
            }
        }
        for &button in &self.buttons {
            let was_virtual = self.virtual_buttons.contains(&button);
            keep(
                &format!("mouse button {button}"),
                self.release_button_on_route(button, was_virtual, true),
            );
        }
        // Lift contacts that are still down before their devices go away,
        // attempting every release even if an earlier device refused it.
        keep("touch contacts", self.cancel_touches());
        keep("pen", self.cancel_pen());
        if release_keys && self.vhf_keyboard && !self.keys.is_empty() {
            let _order = SEND_ORDER.lock().unwrap();
            let any_keyboard_held = HELD.lock().unwrap().keys().any(|(kbd, _)| *kbd);
            if !any_keyboard_held {
                let _ = vhf_input::VHF_KEYBOARD.release_all();
                HELD_KEY_ROUTES.lock().unwrap().retain(|_, vhf| !*vhf);
            }
        }
        if self.touchpad {
            if self.vhf_touchpad {
                vhf_input::VHF_TOUCHPAD.release_all(Instant::now());
            } else {
                virtual_hid::TOUCHPAD.with(|pad| pad.release_all(Instant::now()));
            }
        }
        if release_keys {
            self.keys.clear();
            self.key_sources.clear();
            self.key_flags.clear();
        }
        self.buttons.clear();
        self.virtual_buttons.clear();
        if !failures.is_empty() {
            bail!("{}", failures.join("; "));
        }
        Ok(())
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        if let Err(error) = self.release_pointers() {
            tracing::warn!(%error, "input cleanup incomplete during teardown");
        }
        // SAFETY: These synthetic device handles are owned by the injector and taken so each is destroyed exactly once.
        unsafe {
            if let Some(device) = self.touch_device.take() {
                DestroySyntheticPointerDevice(device);
            }
            if let Some(device) = self.pen_device.take() {
                DestroySyntheticPointerDevice(device);
            }
        }
        // After the buttons and keys above were released through them.
        if self.vhf_keyboard {
            vhf_input::VHF_KEYBOARD.release();
        }
        if self.virtual_mouse {
            if self.vhf_mouse {
                vhf_input::VHF_MOUSE.release();
            } else {
                virtual_hid::MOUSE.release();
            }
        }
        if self.cursor_wake {
            virtual_hid::release_cursor_wake();
        }
        if self.touchpad {
            if self.vhf_touchpad {
                vhf_input::VHF_TOUCHPAD.release();
            } else {
                virtual_hid::TOUCHPAD.release();
            }
        }
    }
}

#[cfg(test)]
#[path = "input/native_touch_tests.rs"]
mod native_touch_tests;

#[cfg(test)]
mod tests;
