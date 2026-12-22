//! Windows cursor suppression wake-up, mouse-vanish tracking, and Mouse Keys crash-safe fallback.

use super::slot::MOUSE;
use anyhow::{Result, bail};
use butterpollo_input_policy::virtual_hid::HidMouse;
use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use windows::Win32::UI::{
    Accessibility::MOUSEKEYS, Input::KeyboardAndMouse::*, WindowsAndMessaging::*,
};

pub(super) const MKF_MOUSEKEYSON: u32 = 0x0000_0001;
pub(super) const MKF_AVAILABLE: u32 = 0x0000_0002;

const CURSOR_WAKE_INTERVAL_MS: u64 = 250;
pub(super) const VANISH_KEY_GRACE: Duration = Duration::from_millis(50);
static WAKE_EPOCH: OnceLock<Instant> = OnceLock::new();
static LAST_CURSOR_WAKE_MS: AtomicU64 = AtomicU64::new(0);
static CURSOR_WAKE_USERS: AtomicUsize = AtomicUsize::new(0);
static SAVED_MOUSE_KEYS: Mutex<Option<MOUSEKEYS>> = Mutex::new(None);

/// The host configuration directory holding the Mouse Keys recovery journal,
/// set by [`recover_mouse_keys`] at startup. Until then persistence is a no-op
/// and the in-process saved slot above is the only restore.
static MOUSE_KEYS_DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
/// Recovery journal file name beside the other `*-recovery.json` journals.
const MOUSE_KEYS_JOURNAL: &str = "mouse-keys-recovery.json";

/// The Mouse Keys settings in force before the fallback turned them on,
/// journalled so a crash (which never reaches the in-process restore) still
/// leaves a way back at the next startup.
///
/// The fields map onto `windows` 0.62's `MOUSEKEYS` (`dwFlags`, `iMaxSpeed`,
/// `iTimeToMaxSpeed`, `iCtrlSpeed`): there is no `iTime2MaxSpeed` in that
/// SDK struct, so the earlier guessed field is dropped in favour of the real
/// `iCtrlSpeed`, and `dwReserved1`/`dwReserved2` (reserved, unused) restore
/// as zero via `Default`. No shipped build ever wrote the guessed key (that
/// code never compiled), so the rename needs no migration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct MouseKeysJournal {
    version: u32,
    flags: u32,
    max_speed: u32,
    time_to_max_speed: u32,
    pub(super) ctrl_speed: u32,
}

impl MouseKeysJournal {
    pub(super) fn from_mouse_keys(saved: &MOUSEKEYS) -> Self {
        Self {
            version: 1,
            flags: saved.dwFlags,
            max_speed: saved.iMaxSpeed,
            time_to_max_speed: saved.iTimeToMaxSpeed,
            ctrl_speed: saved.iCtrlSpeed,
        }
    }

    pub(super) fn to_mouse_keys(self) -> MOUSEKEYS {
        MOUSEKEYS {
            cbSize: size_of::<MOUSEKEYS>() as u32,
            dwFlags: self.flags,
            iMaxSpeed: self.max_speed,
            iTimeToMaxSpeed: self.time_to_max_speed,
            iCtrlSpeed: self.ctrl_speed,
            ..Default::default()
        }
    }
}

fn persist_mouse_keys(saved: &MOUSEKEYS) {
    let Some(directory) = MOUSE_KEYS_DIRECTORY.get() else {
        return;
    };
    let journal = MouseKeysJournal::from_mouse_keys(saved);
    if let Err(error) =
        butterpollo_session::state::write_json(&directory.join(MOUSE_KEYS_JOURNAL), &journal)
    {
        tracing::warn!(%error, "Mouse Keys recovery journal could not be written; a crash would leave Mouse Keys on");
    }
}

fn clear_mouse_keys_journal() {
    if let Some(directory) = MOUSE_KEYS_DIRECTORY.get() {
        let _ = std::fs::remove_file(directory.join(MOUSE_KEYS_JOURNAL));
    }
}

/// Restores Mouse Keys settings a crashed host left behind in
/// `mouse-keys-recovery.json` under `directory`, and remembers the directory
/// for later journal writes. The startup recovery call passes it in.
pub(crate) fn recover_mouse_keys(directory: &Path) -> Result<bool> {
    let _ = MOUSE_KEYS_DIRECTORY.set(directory.to_path_buf());
    let path = directory.join(MOUSE_KEYS_JOURNAL);
    if !path.exists() {
        return Ok(false);
    }
    let bytes = std::fs::read(&path)?;
    let journal: MouseKeysJournal = match serde_json::from_slice::<MouseKeysJournal>(&bytes) {
        Ok(journal) if journal.version == 1 => journal,
        Ok(_) => {
            tracing::warn!("ignoring unsupported Mouse Keys recovery journal");
            let _ = std::fs::remove_file(&path);
            return Ok(false);
        }
        Err(error) => {
            tracing::warn!(%error, "ignoring unreadable Mouse Keys recovery journal");
            let _ = std::fs::remove_file(&path);
            return Ok(false);
        }
    };
    let mut saved = journal.to_mouse_keys();
    // SAFETY: `saved` is a valid initialized `MOUSEKEYS` struct with `cbSize` set.
    // No `SPIF_SENDCHANGE`, as in `restore_mouse_keys_if_saved`.
    let applied = unsafe {
        SystemParametersInfoW(
            SPI_SETMOUSEKEYS,
            saved.cbSize,
            Some((&mut saved as *mut MOUSEKEYS).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    if !applied {
        bail!("saved Mouse Keys settings could not be restored; journal kept for the next startup");
    }
    let _ = std::fs::remove_file(&path);
    tracing::info!("restored Mouse Keys settings left by a previous host");
    Ok(true)
}

/// Pending state for waking a cursor hidden by Windows' "hide pointer while typing"
/// (`SPI_GETMOUSEVANISH`) on absolute-only pointer streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::input) enum VanishWake {
    Idle,
    /// Armed at stream start or when `Local cursor` turns on (no post-key-down grace needed).
    Armed,
    /// Armed by a key-down at `Instant`; keeps watching across [`VANISH_KEY_GRACE`] in case
    /// async `VHF_KEYBOARD` delivery reaches `win32k` after an immediate absolute move.
    AfterKeyDown(Instant),
}

/// Pure decision helper for whether Windows may be suppressing the OS cursor after a
/// `SendInput` mouse move (`CURSOR_SUPPRESSED` or no physical/virtual mouse present).
pub(super) const fn should_wake_suppressed_cursor(cursor_flags: u32, mouse_present: bool) -> bool {
    (cursor_flags & CURSOR_SUPPRESSED.0) != 0 || !mouse_present
}

/// Pure decision helper for whether an absolute pointer move (e.g. Android `Local cursor`
/// sending only `Input::Absolute`) should wake Windows' cursor: covers both `CURSOR_SUPPRESSED`
/// / mouseless desktops and a one-shot wake after typing when Windows' "hide pointer while
/// typing" (`SPI_GETMOUSEVANISH`) hid the cursor (`CURSOR_SHOWING == 0` from a valid
/// `GetCursorInfo` reading).
pub(super) const fn should_wake_cursor(
    cursor_flags: Option<u32>,
    mouse_present: bool,
    vanish_wake_pending: bool,
    mouse_vanish_enabled: bool,
) -> bool {
    let flags = match cursor_flags {
        Some(f) => f,
        None => 0,
    };
    should_wake_suppressed_cursor(flags, mouse_present)
        || (vanish_wake_pending
            && mouse_vanish_enabled
            && matches!(cursor_flags, Some(f) if (f & CURSOR_SHOWING.0) == 0))
}

/// Resolves whether to evaluate a vanish wake now and the next [`VanishWake`] state.
pub(super) fn resolve_vanish_wake(
    state: VanishWake,
    cursor_flags: Option<u32>,
    now: Instant,
) -> (bool, VanishWake) {
    match state {
        VanishWake::Idle => (false, VanishWake::Idle),
        VanishWake::Armed => (true, VanishWake::Idle),
        VanishWake::AfterKeyDown(at) => {
            if cursor_flags.is_some_and(|f| (f & CURSOR_SHOWING.0) != 0)
                && now.saturating_duration_since(at) < VANISH_KEY_GRACE
            {
                (false, VanishWake::AfterKeyDown(at))
            } else {
                (true, VanishWake::Idle)
            }
        }
    }
}

/// Whether `inputs` contains at least one mouse move (`MOUSEEVENTF_MOVE`).
#[cfg(test)]
pub(in crate::input) fn has_mouse_move(inputs: &[INPUT]) -> bool {
    inputs.iter().any(|input| {
        input.r#type == INPUT_MOUSE
            // SAFETY: `input.Anonymous.mi` is valid when `input.r#type == INPUT_MOUSE`.
            && unsafe { input.Anonymous.mi.dwFlags }.contains(MOUSEEVENTF_MOVE)
    })
}

/// Whether `inputs` contains at least one relative mouse move (`MOUSEEVENTF_MOVE` without
/// `MOUSEEVENTF_ABSOLUTE`).
pub(in crate::input) fn has_relative_mouse_move(inputs: &[INPUT]) -> bool {
    inputs.iter().any(|input| {
        if input.r#type != INPUT_MOUSE {
            return false;
        }
        // SAFETY: `input.Anonymous.mi` is valid when `input.r#type == INPUT_MOUSE`.
        let flags = unsafe { input.Anonymous.mi.dwFlags };
        flags.contains(MOUSEEVENTF_MOVE) && !flags.contains(MOUSEEVENTF_ABSOLUTE)
    })
}

/// Whether `inputs` contains at least one absolute mouse move
/// (`MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE`).
#[cfg(test)]
pub(in crate::input) fn has_absolute_mouse_move(inputs: &[INPUT]) -> bool {
    inputs.iter().any(|input| {
        if input.r#type != INPUT_MOUSE {
            return false;
        }
        // SAFETY: `input.Anonymous.mi` is valid when `input.r#type == INPUT_MOUSE`.
        let flags = unsafe { input.Anonymous.mi.dwFlags };
        flags.contains(MOUSEEVENTF_MOVE) && flags.contains(MOUSEEVENTF_ABSOLUTE)
    })
}

/// Tracks whether keyboard input may have triggered Windows' `SPI_GETMOUSEVANISH` cursor hide
/// since the last relative mouse move (which clears vanish natively).
#[cfg(test)]
pub(in crate::input) fn update_vanish_wake_pending(
    mut state: VanishWake,
    inputs: &[INPUT],
    now: Instant,
) -> VanishWake {
    for input in inputs {
        if input.r#type == INPUT_KEYBOARD {
            // SAFETY: `input.Anonymous.ki` is valid when `input.r#type == INPUT_KEYBOARD`.
            let flags = unsafe { input.Anonymous.ki.dwFlags };
            if !flags.contains(KEYEVENTF_KEYUP) {
                state = VanishWake::AfterKeyDown(now);
            }
        } else if input.r#type == INPUT_MOUSE {
            // SAFETY: `input.Anonymous.mi` is valid when `input.r#type == INPUT_MOUSE`.
            let flags = unsafe { input.Anonymous.mi.dwFlags };
            if flags.contains(MOUSEEVENTF_MOVE) && !flags.contains(MOUSEEVENTF_ABSOLUTE) {
                state = VanishWake::Idle;
            }
        }
    }
    state
}

/// Single-pass post-delivery scan updating [`VanishWake`] and reporting whether
/// `inputs` contained any absolute or relative mouse moves, reading `Instant::now()`
/// lazily only when a key-down is present.
pub(in crate::input) fn scan_delivered_cursor_wake(
    mut state: VanishWake,
    inputs: &[INPUT],
) -> (VanishWake, bool, bool) {
    let mut has_abs = false;
    let mut has_rel = false;
    let mut now = None;
    for input in inputs {
        if input.r#type == INPUT_KEYBOARD {
            // SAFETY: `input.Anonymous.ki` is valid when `input.r#type == INPUT_KEYBOARD`.
            let flags = unsafe { input.Anonymous.ki.dwFlags };
            if !flags.contains(KEYEVENTF_KEYUP) {
                state = VanishWake::AfterKeyDown(*now.get_or_insert_with(Instant::now));
            }
        } else if input.r#type == INPUT_MOUSE {
            // SAFETY: `input.Anonymous.mi` is valid when `input.r#type == INPUT_MOUSE`.
            let flags = unsafe { input.Anonymous.mi.dwFlags };
            if flags.contains(MOUSEEVENTF_MOVE) {
                if flags.contains(MOUSEEVENTF_ABSOLUTE) {
                    has_abs = true;
                } else {
                    has_rel = true;
                    state = VanishWake::Idle;
                }
            }
        }
    }
    (state, has_abs, has_rel)
}

pub(in crate::input) fn acquire_cursor_wake() {
    CURSOR_WAKE_USERS.fetch_add(1, Ordering::AcqRel);
}

pub(in crate::input) fn release_cursor_wake() {
    let prev = CURSOR_WAKE_USERS.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        restore_mouse_keys_if_saved();
    }
}

pub(super) fn restore_mouse_keys_in(
    saved_slot: &Mutex<Option<MOUSEKEYS>>,
    mut set_mouse_keys: impl FnMut(&mut MOUSEKEYS) -> bool,
) -> bool {
    let mut guard = saved_slot.lock().unwrap();
    let Some(mut saved) = guard.take() else {
        return false;
    };
    saved.cbSize = size_of::<MOUSEKEYS>() as u32;
    let ok = set_mouse_keys(&mut saved);
    if !ok {
        // Retain saved settings so a subsequent stream end (e.g. after unlocking a
        // secure desktop) can retry restoring Mouse Keys instead of stranding it on.
        *guard = Some(saved);
    }
    ok
}

fn restore_mouse_keys_if_saved() {
    let restored = restore_mouse_keys_in(&SAVED_MOUSE_KEYS, |saved| {
        // SAFETY: `saved` is a valid initialized `MOUSEKEYS` struct with `cbSize` set.
        // Do not pass `SPIF_SENDCHANGE`: broadcasting synchronous `WM_SETTINGCHANGE`
        // to every top-level HWND can stall the ENet control thread for 5+ seconds.
        unsafe {
            SystemParametersInfoW(
                SPI_SETMOUSEKEYS,
                saved.cbSize,
                Some((saved as *mut MOUSEKEYS).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        }
        .is_ok()
    });
    if restored {
        clear_mouse_keys_journal();
    }
}

#[cfg(test)]
pub(super) fn enable_mouse_keys_fallback_in(
    saved_slot: &Mutex<Option<MOUSEKEYS>>,
    wake_users: &AtomicUsize,
    get_mouse_keys: impl FnMut(&mut MOUSEKEYS) -> bool,
    set_mouse_keys: impl FnMut(&mut MOUSEKEYS) -> bool,
    persist: impl FnOnce(&MOUSEKEYS),
) {
    enable_mouse_keys_fallback_with(
        saved_slot,
        wake_users,
        get_mouse_keys,
        set_mouse_keys,
        persist,
        || {},
    );
}

pub(super) fn enable_mouse_keys_fallback_with(
    saved_slot: &Mutex<Option<MOUSEKEYS>>,
    wake_users: &AtomicUsize,
    mut get_mouse_keys: impl FnMut(&mut MOUSEKEYS) -> bool,
    mut set_mouse_keys: impl FnMut(&mut MOUSEKEYS) -> bool,
    persist: impl FnOnce(&MOUSEKEYS),
    clear_journal: impl FnOnce(),
) {
    let mut guard = saved_slot.lock().unwrap();
    if wake_users.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut mk = MOUSEKEYS {
        cbSize: size_of::<MOUSEKEYS>() as u32,
        ..Default::default()
    };
    if !get_mouse_keys(&mut mk) {
        return;
    }
    if mk.dwFlags & MKF_MOUSEKEYSON != 0 {
        return;
    }
    let prior = mk;
    mk.dwFlags |= MKF_MOUSEKEYSON | MKF_AVAILABLE;
    mk.iMaxSpeed = mk.iMaxSpeed.max(10);
    mk.iTimeToMaxSpeed = mk.iTimeToMaxSpeed.max(1000);
    // Journal the settings being replaced before turning Mouse Keys on, so a
    // crash from here on still restores them at the next startup.
    let wrote_journal = if guard.is_none() {
        persist(&prior);
        true
    } else {
        false
    };
    if set_mouse_keys(&mut mk) {
        if guard.is_none() {
            *guard = Some(prior);
        }
        tracing::info!(
            "enabled Windows Mouse Keys fallback to keep the OS cursor visible without a physical mouse"
        );
    } else if wrote_journal && guard.is_none() {
        clear_journal();
    }
}

fn enable_mouse_keys_fallback() {
    enable_mouse_keys_fallback_with(
        &SAVED_MOUSE_KEYS,
        &CURSOR_WAKE_USERS,
        |mk| {
            // SAFETY: `mk` is a live `MOUSEKEYS` buffer with `cbSize` initialized.
            unsafe {
                SystemParametersInfoW(
                    SPI_GETMOUSEKEYS,
                    mk.cbSize,
                    Some((mk as *mut MOUSEKEYS).cast()),
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                )
            }
            .is_ok()
        },
        |mk| {
            // SAFETY: `mk` is a live `MOUSEKEYS` buffer with `cbSize` initialized.
            // Do not pass `SPIF_SENDCHANGE` on the input thread (see `restore_mouse_keys_if_saved`).
            unsafe {
                SystemParametersInfoW(
                    SPI_SETMOUSEKEYS,
                    mk.cbSize,
                    Some((mk as *mut MOUSEKEYS).cast()),
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                )
            }
            .is_ok()
        },
        persist_mouse_keys,
        clear_mouse_keys_journal,
    );
}

fn query_mouse_vanish_enabled() -> bool {
    let mut vanish: i32 = 0;
    // SAFETY: `vanish` is a live `BOOL`-sized out-parameter for `SPI_GETMOUSEVANISH`.
    unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSEVANISH,
            0,
            Some((&mut vanish as *mut i32).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok()
        && vanish != 0
}

fn send_zero_drift_relative_wake() {
    let inputs = [
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 1,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: -1,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    // SAFETY: `inputs` is a valid two-element `INPUT` slice matching `size_of::<INPUT>()`.
    let _ = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
}

/// Wakes Windows' suppressed or mouse-vanished cursor on absolute pointer moves (`Op::Absolute`
/// via VHF/USB-IP or `SendInput(MOUSEEVENTF_ABSOLUTE)`). Relative mouse moves clear both
/// `CURSOR_SUPPRESSED` and `SPI_GETMOUSEVANISH` natively, whereas absolute pointer reports do
/// not, leaving client-drawn cursors (`Local cursor`) hidden after typing or display changes.
pub(in crate::input) fn wake_suppressed_cursor_for_absolute(
    vanish_pending: &std::cell::Cell<VanishWake>,
) {
    if cfg!(test) {
        return;
    }
    let state = vanish_pending.get();
    let interval_ms = if state == VanishWake::Idle {
        CURSOR_WAKE_INTERVAL_MS
    } else {
        // Bound `GetCursorInfo` + `GetSystemMetrics` probes during the post-keydown vanish
        // grace window so 1000 Hz absolute mouse moves while typing do not run Win32 queries
        // on every packet.
        16
    };
    let now_ms = WAKE_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1;
    let prev = LAST_CURSOR_WAKE_MS.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev) < interval_ms
        || LAST_CURSOR_WAKE_MS
            .compare_exchange(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    let mut ci = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `ci` is a live `CURSORINFO` buffer with `cbSize` initialized.
    let cursor_flags = unsafe { GetCursorInfo(&mut ci) }
        .is_ok()
        .then_some(ci.flags.0);
    let (vanish_now, next_state) = resolve_vanish_wake(state, cursor_flags, Instant::now());
    vanish_pending.set(next_state);
    // SAFETY: GetSystemMetrics takes a metric constant and borrows nothing.
    let mouse_present = unsafe { GetSystemMetrics(SM_MOUSEPRESENT) != 0 };
    let suppressed = should_wake_suppressed_cursor(cursor_flags.unwrap_or(0), mouse_present);
    let vanish_enabled = vanish_now
        && cursor_flags.is_some_and(|f| (f & CURSOR_SHOWING.0) == 0)
        && query_mouse_vanish_enabled();
    if !should_wake_cursor(cursor_flags, mouse_present, vanish_now, vanish_enabled) {
        if !suppressed {
            restore_mouse_keys_if_saved();
        }
        return;
    }
    if !super::super::vhf_input::VHF_MOUSE.wake_cursor()
        && (!MOUSE.ready() || MOUSE.with(HidMouse::wake_cursor).is_none())
    {
        if suppressed {
            enable_mouse_keys_fallback();
        }
        if vanish_enabled || cursor_flags.is_some_and(|f| (f & CURSOR_SUPPRESSED.0) != 0) {
            send_zero_drift_relative_wake();
        }
    }
}

/// Wakes Windows' suppressed hardware/software cursor when mouse moves fall back to
/// `SendInput` on Windows 11 systems with no physical mouse (`SM_MOUSEPRESENT == 0`) or
/// while `CURSOR_SUPPRESSED` is active (`IsCursorVisible == 0` in IddCx). Throttled to
/// avoid overhead on 1000 Hz pointer polling.
pub(in crate::input) fn wake_suppressed_cursor_if_needed() {
    if cfg!(test) {
        return;
    }
    let now_ms = WAKE_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1;
    let prev = LAST_CURSOR_WAKE_MS.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev) < CURSOR_WAKE_INTERVAL_MS
        || LAST_CURSOR_WAKE_MS
            .compare_exchange(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    let mut ci = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `ci` is a live `CURSORINFO` buffer with `cbSize` initialized.
    let cursor_flags = if unsafe { GetCursorInfo(&mut ci) }.is_ok() {
        ci.flags.0
    } else {
        0
    };
    // SAFETY: GetSystemMetrics takes a metric constant and borrows nothing.
    let mouse_present = unsafe { GetSystemMetrics(SM_MOUSEPRESENT) != 0 };
    if !should_wake_suppressed_cursor(cursor_flags, mouse_present) {
        restore_mouse_keys_if_saved();
        return;
    }
    if !super::super::vhf_input::VHF_MOUSE.wake_cursor()
        && (!MOUSE.ready() || MOUSE.with(HidMouse::wake_cursor).is_none())
    {
        enable_mouse_keys_fallback();
    }
}
