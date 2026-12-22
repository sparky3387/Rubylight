//! "Send system keys" on macOS: while the stream holds the keyboard ([`hold`]: input captured,
//! the setting on, its window in front), the Mac's own shortcuts go to the PC as the keys they
//! are. Command goes as the Windows key, which a Mac PC reads as Command, so Command+Q quits
//! the PC's app and Command+Space opens the PC's Spotlight. `macos_system_keys.m` explains how:
//!
//! - Command shortcuts of the menu bar (Command+Q, Command+W, Command+H, Command+M): a local
//!   event monitor keeps them from the menu after SDL has queued the key, scoped to the stream's
//!   key window and skipped while a text field or IME composition is active.
//! - WindowServer's global shortcuts (Command+Tab, Command+Space, Mission Control, Spaces, the
//!   screenshot keys, input sources): off for the whole login session while held, restoring the
//!   mode that was saved before disabling.
//!
//! The global shortcuts belong to the session, not the window, so they follow the window's focus
//! through [`hold`] and [`release`], AppKit's deactivation and termination observers, and the
//! [`MacSystemKeysGuard`] teardown guard. A main loop that stopped beating ([`super::alive`]) for
//! [`super::ALIVE_MS`] gives them back to the Mac until it beats again, as the Windows hook lets
//! keys through. A watcher thread retries a refused restore (never giving up while ownership is
//! held); WindowServer itself gives them back when the process ends.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use super::{MAC_HOTKEYS_DISABLE, MacGlobalAction, MacGlobalState};

unsafe extern "C" {
    fn nj_macos_install_menu_key_monitor(
        held: extern "C" fn() -> bool,
        on_deactivate: extern "C" fn(),
    );
    fn nj_macos_set_held_window(ns_window: *mut c_void);
    fn nj_macos_get_global_hotkeys_mode(out_mode: *mut i32) -> i32;
    fn nj_macos_set_global_hotkeys_mode(mode: i32) -> i32;
}

/// The stream holds the keyboard ([`hold`]).
static WANTED: AtomicBool = AtomicBool::new(false);
/// The main loop's last beat, in [`now_ms`] milliseconds.
static BEAT: AtomicU64 = AtomicU64::new(0);

/// The global shortcuts and the watcher thread.
struct Global {
    /// Ownership, saved mode and failure state of WindowServer's global shortcuts.
    state: MacGlobalState,
    /// The watcher thread runs.
    watching: bool,
}

static GLOBAL: Mutex<Global> = Mutex::new(Global {
    state: MacGlobalState::new(),
    watching: false,
});

/// How often the watcher looks at the beat while the global shortcuts are off.
const WATCH_MS: u64 = 250;

fn now_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn global() -> MutexGuard<'static, Global> {
    GLOBAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn beating() -> bool {
    super::beating(now_ms(), BEAT.load(Ordering::Acquire))
}

/// The main loop beats once per pass.
pub fn alive() {
    BEAT.store(now_ms(), Ordering::Release);
}

/// Whether the menu bar's Command shortcuts go to the PC now; AppKit asks at each press with
/// Command held, on the main thread.
extern "C" fn menu_keys_held() -> bool {
    WANTED.load(Ordering::Acquire) && beating()
}

/// The main thread check for clearing the weak `NSWindow` reference safely.
fn is_main_thread() -> bool {
    // SAFETY: `pthread_main_np` takes no arguments and never fails.
    unsafe { libc::pthread_main_np() != 0 }
}

fn release_on_main() {
    // SAFETY: main thread; clears the weak NSWindow reference without touching the window.
    unsafe { nj_macos_set_held_window(std::ptr::null_mut()) };
}

/// AppKit says the app or stream window stopped being frontmost: give the Mac's shortcuts back.
extern "C" fn on_deactivate() {
    release();
}

/// The stream holds the keyboard in `cocoa_window` (its live SDL `NSWindow`), or no longer does.
/// Only `held && !cocoa_window.is_null()` activates; anything else releases. Called on the main
/// thread from the stream's capture/focus handling.
pub fn hold(cocoa_window: *mut c_void, held: bool) {
    let held = held && !cocoa_window.is_null();
    if held {
        alive();
        static MONITOR: Once = Once::new();
        // SAFETY: main thread; installs the local monitor and AppKit observers once.
        MONITOR.call_once(|| unsafe {
            nj_macos_install_menu_key_monitor(menu_keys_held, on_deactivate)
        });
        // SAFETY: main thread; the window is SDL's live NSWindow.
        unsafe { nj_macos_set_held_window(cocoa_window) };
        WANTED.store(true, Ordering::Release);
    } else {
        // SAFETY: main thread; clears the weak NSWindow reference.
        unsafe { nj_macos_set_held_window(std::ptr::null_mut()) };
        WANTED.store(false, Ordering::Release);
    }
    let mut global = global();
    if held && !global.watching && !global.state.disable_unavailable() {
        match std::thread::Builder::new()
            .name("nightjar-mac-keys".into())
            .spawn(watch)
        {
            Ok(_) => global.watching = true,
            Err(error) => {
                // Without the watcher a frozen stream would keep them: leave them on.
                eprintln!(
                    "nightjar: system keys: Command+Tab and the Mac's other shortcuts stay with this Mac: watcher thread: {error}"
                );
                global.state.note_disable_failed();
            }
        }
    }
    follow(&mut global);
}

/// Gives the Mac's global shortcuts back now. Safe from any thread, including a `Drop` or an
/// AppKit notification callback; the weak `NSWindow` reference is cleared only on the main
/// thread.
pub fn release() {
    WANTED.store(false, Ordering::Release);
    if is_main_thread() {
        release_on_main();
    }
    let mut global = global();
    follow(&mut global);
}

/// Restores the Mac's global shortcuts when the stream or its event filter drops, even when
/// `Streaming::finish` never runs.
#[derive(Default)]
pub struct MacSystemKeysGuard;

impl MacSystemKeysGuard {
    pub fn new() -> Self {
        Self
    }
}

impl Drop for MacSystemKeysGuard {
    fn drop(&mut self) {
        release();
    }
}

/// The watcher: gives the global shortcuts back while the main loop is stopped, takes them again
/// when it beats, and ends once they are on and nothing holds them.
fn watch() {
    loop {
        std::thread::sleep(Duration::from_millis(WATCH_MS));
        let mut global = global();
        follow(&mut global);
        if !global.state.needs_watcher(WANTED.load(Ordering::Acquire)) {
            global.watching = false;
            return;
        }
    }
}

/// Turns WindowServer's global shortcuts on or off as [`MacGlobalState`] says.
fn follow(global: &mut Global) {
    let wanted = WANTED.load(Ordering::Acquire);
    let Some(action) = global.state.next_action(wanted, beating()) else {
        return;
    };
    match action {
        MacGlobalAction::Disable => {
            let mut current = MAC_HOTKEYS_DISABLE;
            // SAFETY: looks the private calls up once; any thread.
            let read_result = unsafe { nj_macos_get_global_hotkeys_mode(&mut current) };
            if read_result != 0 {
                // Never disable global hot keys when the prior mode cannot be read: otherwise
                // releasing could overwrite a mode another application had set. Menu-bar
                // interception stays active.
                global.state.note_disable_failed();
                if read_result == -1 {
                    eprintln!(
                        "nightjar: system keys: this macOS has no CGSGetGlobalHotKeyOperatingMode; Command+Tab and Command+Space stay with this Mac"
                    );
                } else {
                    eprintln!(
                        "nightjar: system keys: WindowServer would not report the global shortcut mode (CGError {read_result}); Command+Tab and Command+Space stay with this Mac"
                    );
                }
                return;
            }
            let Some(prior) = MacGlobalState::disable_prior(Some(current)) else {
                // Already off before this stream: not ours to claim or restore later.
                return;
            };
            // SAFETY: looks the private calls up once; any thread.
            let result = unsafe { nj_macos_set_global_hotkeys_mode(MAC_HOTKEYS_DISABLE) };
            if result == 0 {
                global.state.note_disabled(prior);
                eprintln!(
                    "nightjar: system keys: Command+Tab, Command+Space and the Mac's other shortcuts go to the PC"
                );
            } else {
                global.state.note_disable_failed();
                if result == -1 {
                    eprintln!(
                        "nightjar: system keys: this macOS has no CGSGetGlobalHotKeyOperatingMode or CGSSetGlobalHotKeyOperatingMode; Command+Tab and Command+Space stay with this Mac"
                    );
                } else {
                    eprintln!(
                        "nightjar: system keys: WindowServer kept Command+Tab and Command+Space with this Mac (CGError {result})"
                    );
                }
            }
        }
        MacGlobalAction::Restore { mode } => {
            // SAFETY: looks the private calls up once; any thread.
            let result = unsafe { nj_macos_set_global_hotkeys_mode(mode) };
            if result == 0 {
                global.state.note_restored();
                eprintln!(
                    "nightjar: system keys: Command+Tab, Command+Space and the Mac's other shortcuts are this Mac's again"
                );
            } else if global.state.note_restore_failed() {
                eprintln!(
                    "nightjar: system keys: WindowServer has not given Command+Tab and Command+Space back yet (CGError {result}); asking again"
                );
            }
        }
    }
}
