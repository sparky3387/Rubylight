//! Holds back the controller that starts the sign-in screen's touch keyboard until the stream's
//! display has become the primary display.
//!
//! The sign-in screen's touch keyboard (TabTip, running as SYSTEM) starts with the PC's first
//! gamepad and takes its scale once, at its start, from the display that is primary then: every
//! size it draws (the gamepad PIN numpad among them) stays at that scale for its whole life,
//! and it serves every later stream until the PC sleeps or the host restarts. The host plugs in a
//! stream's first controller a few milliseconds after it lays out the stream's display, while
//! Windows may still be moving the primary display over to it; a keyboard that starts in those
//! milliseconds takes the scale of the display that was primary before (a physical monitor at
//! 100 or 150%) and shows a numpad of the wrong size on the stream (a quarter of a 250% screen,
//! or half of it the other way round).
//!
//! So when the next controller would start that keyboard (no SYSTEM touch keyboard runs) and the
//! primary display's scale differs from the stream display's, the host waits for the primary
//! display to take the stream display's scale, or to stay put for a moment (a layout that keeps
//! a physical monitor primary), before it plugs in the controller. Every other plug goes ahead at
//! once.
//!
//! A keyboard that already runs at another scale is replaced ([`replace_stale_keyboard`]): one
//! started while another layout was primary, such as on the physical monitor while an earlier
//! stream was ending (its controllers created again after a sleep start it there), would
//! otherwise serve this stream at the wrong size. The host ends it, and Windows starts a fresh one
//! at the stream's scale with the next first controller.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The longest the host holds a controller back.
const WAIT_LIMIT: Duration = Duration::from_secs(2);
/// How often the host looks while it waits.
const LOOK_EVERY: Duration = Duration::from_millis(10);
/// A primary display that stays the same this long is where the layout leaves it.
const STEADY_FOR: Duration = Duration::from_millis(250);
/// Time for Windows to finish the switch after the primary display has changed.
const SETTLE: Duration = Duration::from_millis(100);
/// The touch keyboard's process.
const KEYBOARD_PROCESS: &str = "TabTip.exe";

/// A display as the wait sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Display {
    /// GDI name, `\\.\DISPLAY5`.
    pub(super) name: String,
    /// Whether it is a Rubylight virtual display.
    pub(super) virtual_display: bool,
    pub(super) primary: bool,
    /// Effective DPI, when Windows gave it.
    pub(super) dpi: Option<u32>,
}

/// What the displays say about a keyboard started now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scale {
    /// It would start at a stream display's scale, or there is no stream display to match.
    Right,
    /// It would start at the primary display's `primary` DPI, not the stream display's `stream`.
    Wrong { primary: u32, stream: u32 },
}

/// Whether a keyboard started now takes a stream display's scale: the primary display's DPI
/// against the Rubylight virtual displays'.
pub(super) fn scale(displays: &[Display]) -> Scale {
    let Some(primary) = displays.iter().find(|d| d.primary).and_then(|d| d.dpi) else {
        return Scale::Right;
    };
    let mut streams = displays
        .iter()
        .filter(|d| d.virtual_display)
        .filter_map(|d| d.dpi)
        .peekable();
    match streams.peek().copied() {
        None => Scale::Right,
        Some(_) if streams.clone().any(|dpi| dpi == primary) => Scale::Right,
        Some(stream) => Scale::Wrong { primary, stream },
    }
}

/// The primary display's name and DPI, which tell a moving primary display from a steady one.
pub(super) fn primary_of(displays: &[Display]) -> Option<(&str, Option<u32>)> {
    displays
        .iter()
        .find(|d| d.primary)
        .map(|d| (d.name.as_str(), d.dpi))
}

/// The console session's sign-in keyboard: its process and the scale it started at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Keyboard {
    pub(super) pid: u32,
    /// The DPI it took at its start, which it keeps.
    pub(super) dpi: u32,
}

/// The keyboard that would serve the next controller at a scale other than `target`, the DPI a
/// keyboard started now takes.
pub(super) fn stale(keyboards: &[Keyboard], target: u32) -> Option<Keyboard> {
    keyboards
        .iter()
        .copied()
        .find(|keyboard| keyboard.dpi != target)
}

/// Whether every keyboard already has the scale a keyboard started now would take, without
/// waiting: the primary display is a stream display's scale, and every keyboard has it. Only then
/// is the answer sure without letting the layout settle first.
pub(super) fn surely_right(keyboards: &[Keyboard], displays: &[Display]) -> bool {
    scale(displays) == Scale::Right
        && primary_of(displays)
            .and_then(|(_, dpi)| dpi)
            .is_some_and(|primary| keyboards.iter().all(|keyboard| keyboard.dpi == primary))
}

/// How the layout settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Settled {
    /// The primary display took a stream display's scale.
    Right,
    /// The primary display stayed put at another scale.
    Steady,
    /// It was still changing at the limit.
    Moving,
}

/// Waits, at most [`WAIT_LIMIT`], until a keyboard started now would take a stream display's
/// scale, or the primary display stays put; returns how, after how long, and the displays then.
#[cfg(windows)]
fn settle(first: Vec<Display>) -> (Settled, Duration, Vec<Display>) {
    let started = Instant::now();
    if scale(&first) == Scale::Right {
        return (Settled::Right, Duration::ZERO, first);
    }
    let mut last = primary_of(&first).map(|(name, dpi)| (name.to_owned(), dpi));
    let mut steady_since = started;
    let mut now = first;
    while started.elapsed() < WAIT_LIMIT {
        std::thread::sleep(LOOK_EVERY);
        now = displays();
        let current = primary_of(&now).map(|(name, dpi)| (name.to_owned(), dpi));
        if current != last {
            last = current;
            steady_since = Instant::now();
        }
        match scale(&now) {
            Scale::Right => {
                std::thread::sleep(SETTLE);
                return (Settled::Right, started.elapsed(), now);
            }
            Scale::Wrong { .. } if steady_since.elapsed() >= STEADY_FOR => {
                return (Settled::Steady, started.elapsed(), now);
            }
            Scale::Wrong { .. } => {}
        }
    }
    (Settled::Moving, started.elapsed(), now)
}

/// Before a controller plugs in that would be served by the sign-in screen's touch keyboard
/// already running: when that keyboard started at another scale than a keyboard started now
/// takes, end it, so Windows starts a fresh one with the next first controller. Acts only while a
/// stream display exists, and only on the console session's keyboard. Returns the keyboard ended.
#[cfg(windows)]
pub(super) fn replace_stale_keyboard() -> Option<Keyboard> {
    let keyboards = sign_in_keyboards();
    if keyboards.is_empty() {
        return None;
    }
    let first = displays();
    if !first.iter().any(|d| d.virtual_display) || surely_right(&keyboards, &first) {
        return None;
    }
    let (_, waited, settled) = settle(first);
    let target = primary_of(&settled).and_then(|(_, dpi)| dpi)?;
    let stale = stale(&keyboards, target)?;
    if !super::lock_curtain::sign_in_in_front() {
        // A keyboard started now, with something else in front (the "I forgot my PIN" window,
        // the desktop), would never offer the gamepad PIN numpad: a wrong size beats none.
        replace_when_sign_in_in_front(
            "the sign-in screen's touch keyboard runs at another scale than the stream's, but the sign-in screen is not in front; replacing it once it is",
        );
        return None;
    }
    let ended = end_process(stale.pid);
    tracing::info!(
        pid = stale.pid,
        keyboard_dpi = stale.dpi,
        dpi = target,
        waited_ms = waited.as_millis() as u64,
        ended,
        "the sign-in screen's touch keyboard runs at another scale than the stream's; ended it so Windows starts a fresh one with the first controller and the gamepad PIN numpad is the right size"
    );
    ended.then_some(stale)
}

/// A sign-in keyboard to replace once the sign-in screen comes to the front: one started while
/// something else was in front (it serves the sign-in screen only in part, without the gamepad
/// PIN numpad, for its whole life), or one at another scale that could not be replaced then.
static PENDING: AtomicBool = AtomicBool::new(false);
/// The sign-in screen came to the front with [`PENDING`] set: the controllers' thread replaces the
/// keyboard ([`take_due`]).
static DUE: AtomicBool = AtomicBool::new(false);
/// A thread watches for the sign-in screen while [`PENDING`] is set.
static WATCHING: AtomicBool = AtomicBool::new(false);
/// How often that thread looks.
const WATCH_EVERY: Duration = Duration::from_millis(300);
/// Every this many looks it also checks that a sign-in keyboard is still there to replace.
const WATCH_KEYBOARD_EVERY: u32 = 20;

/// Before the PC's first controller plugs in: when no sign-in keyboard runs, this plug starts one,
/// and when the sign-in screen is not in front it starts without the gamepad PIN numpad; it is
/// replaced once the sign-in screen comes to the front.
#[cfg(windows)]
pub(super) fn note_first_plug() {
    if keyboard_running() || super::lock_curtain::sign_in_in_front() {
        return;
    }
    replace_when_sign_in_in_front(
        "the controller starts the sign-in screen's touch keyboard while the sign-in screen is not in front; replacing it once it is, so it offers the gamepad PIN numpad",
    );
}

/// Marks the sign-in keyboard for replacing once the sign-in screen is in front, and watches for it.
#[cfg(windows)]
fn replace_when_sign_in_in_front(why: &'static str) {
    if !PENDING.swap(true, Ordering::AcqRel) {
        tracing::info!("{why}");
    }
    if WATCHING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("sign-in-keyboard-watch".into())
        .spawn(|| {
            let mut looks = 0u32;
            while PENDING.load(Ordering::Acquire) {
                std::thread::sleep(WATCH_EVERY);
                looks = looks.wrapping_add(1);
                if super::lock_curtain::sign_in_in_front() {
                    PENDING.store(false, Ordering::Release);
                    DUE.store(true, Ordering::Release);
                    break;
                }
                if looks.is_multiple_of(WATCH_KEYBOARD_EVERY) && sign_in_keyboards().is_empty() {
                    // Gone (a sign-in ended it): the next first controller starts a fresh one.
                    PENDING.store(false, Ordering::Release);
                }
            }
            WATCHING.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        WATCHING.store(false, Ordering::Release);
    }
}

/// Whether the sign-in screen came to the front with a keyboard to replace; taking it clears it.
pub(super) fn take_due() -> bool {
    DUE.swap(false, Ordering::AcqRel)
}

/// With the sign-in screen in front: ends the console session's sign-in keyboards, so the next
/// first controller starts a fresh one that serves the sign-in screen in full. Returns one ended.
#[cfg(windows)]
pub(super) fn end_keyboards_for_sign_in() -> Option<Keyboard> {
    if !super::lock_curtain::sign_in_in_front() {
        replace_when_sign_in_in_front(
            "the sign-in screen left the front before its touch keyboard was replaced; replacing it once it is back",
        );
        return None;
    }
    let mut first = None;
    for keyboard in sign_in_keyboards() {
        let ended = end_process(keyboard.pid);
        tracing::info!(
            pid = keyboard.pid,
            dpi = keyboard.dpi,
            ended,
            "the sign-in screen came to the front; ended its touch keyboard, started while something else was in front, so Windows starts a fresh one that offers the gamepad PIN numpad"
        );
        if ended && first.is_none() {
            first = Some(keyboard);
        }
    }
    first
}

/// After the host plugged in a controller to start a fresh keyboard: logs, a few seconds later,
/// the scale it started at, or that none started.
#[cfg(windows)]
pub(super) fn report_fresh_keyboard(replaced: Keyboard) {
    let _ = std::thread::Builder::new()
        .name("keyboard-refresh-check".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(5));
            let keyboards = sign_in_keyboards();
            let primary = primary_of(&displays()).and_then(|(_, dpi)| dpi);
            match keyboards.first() {
                Some(fresh) => tracing::info!(
                    pid = fresh.pid,
                    dpi = fresh.dpi,
                    primary_dpi = primary,
                    replaced_pid = replaced.pid,
                    replaced_dpi = replaced.dpi,
                    "the sign-in screen's fresh touch keyboard started"
                ),
                None => tracing::warn!(
                    replaced_pid = replaced.pid,
                    "no fresh sign-in touch keyboard started after the controllers came back; Windows starts one with the next first controller"
                ),
            }
        });
}

/// Whether a monitor device path, `\\?\DISPLAY#RBY0001#1&28a6823a&0&UID258#{guid}`, names a
/// Rubylight virtual display (maker RBY).
pub(super) fn is_rubylight_monitor(path: &str) -> bool {
    path.split('#')
        .nth(1)
        .and_then(|hardware| hardware.get(..3))
        .is_some_and(|maker| maker.eq_ignore_ascii_case("RBY"))
}

/// Before the controller plugs in: when it would start the sign-in screen's touch keyboard at
/// a scale that is not the stream display's, wait until it would not. Returns at once otherwise.
#[cfg(windows)]
pub(super) fn wait_before_plug() {
    let first = displays();
    let Scale::Wrong { primary, stream } = scale(&first) else {
        return;
    };
    if keyboard_running() {
        return;
    }
    let (settled, waited, now) = settle(first);
    let waited_ms = waited.as_millis() as u64;
    match settled {
        Settled::Right => tracing::info!(
            waited_ms,
            was_dpi = primary,
            dpi = stream,
            "held the first controller back until the stream's display was primary, so the sign-in screen's touch keyboard starts at the stream's scale and its gamepad PIN numpad is the right size"
        ),
        Settled::Steady => tracing::info!(
            waited_ms,
            primary_dpi = primary_of(&now).and_then(|(_, dpi)| dpi),
            stream_dpi = stream,
            "the primary display kept a scale other than the stream display's; plugging in the first controller, so the sign-in screen's touch keyboard starts at the primary display's scale"
        ),
        Settled::Moving => tracing::warn!(
            primary_dpi = primary,
            stream_dpi = stream,
            "the primary display was still changing; plugging in the first controller anyway (the gamepad PIN numpad may be the wrong size until the PC sleeps or the host restarts)"
        ),
    }
}

/// Whether the sign-in screen's touch keyboard (TabTip as SYSTEM) already runs.
#[cfg(windows)]
fn keyboard_running() -> bool {
    let Ok(processes) = crate::process::processes() else {
        return false;
    };
    processes
        .iter()
        .filter(|p| p.name.eq_ignore_ascii_case(KEYBOARD_PROCESS))
        .any(|p| runs_as_system(p.pid))
}

/// The console session's sign-in keyboards (TabTip as SYSTEM) and the DPI each started at.
/// Another session's (a disconnected user's, or "I forgot my PIN"'s) serves no stream here.
#[cfg(windows)]
fn sign_in_keyboards() -> Vec<Keyboard> {
    let Ok(processes) = crate::process::processes() else {
        return Vec::new();
    };
    let console = crate::process::console_session();
    processes
        .iter()
        .filter(|p| p.name.eq_ignore_ascii_case(KEYBOARD_PROCESS))
        .filter(|p| crate::process::process_session(p.pid).is_ok_and(|s| s == console))
        .filter(|p| runs_as_system(p.pid))
        .filter_map(|p| started_dpi(p.pid).map(|dpi| Keyboard { pid: p.pid, dpi }))
        .collect()
}

/// The DPI process `pid` started at: its system DPI, which Windows fixes when it starts.
#[cfg(windows)]
fn started_dpi(pid: u32) -> Option<u32> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::Win32::{
        Foundation::HANDLE,
        System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        UI::HiDpi::GetSystemDpiForProcess,
    };
    // SAFETY: the handle is owned once and closed on drop; GetSystemDpiForProcess only reads.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let process = OwnedHandle::from_raw_handle(process.0);
        let dpi = GetSystemDpiForProcess(HANDLE(process.as_raw_handle()));
        (dpi != 0).then_some(dpi)
    }
}

/// Ends process `pid` and waits up to a second for it to go; whether it went.
#[cfg(windows)]
fn end_process(pid: u32) -> bool {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::Win32::{
        Foundation::{HANDLE, WAIT_OBJECT_0},
        System::Threading::{
            OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess,
            WaitForSingleObject,
        },
    };
    // SAFETY: the handle is owned once and closed on drop; it is only waited on and terminated.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) else {
            return false;
        };
        let process = OwnedHandle::from_raw_handle(process.0);
        let handle = HANDLE(process.as_raw_handle());
        if TerminateProcess(handle, 1).is_err() {
            return false;
        }
        WaitForSingleObject(handle, 1000) == WAIT_OBJECT_0
    }
}

/// Whether process `pid` runs as LocalSystem.
#[cfg(windows)]
fn runs_as_system(pid: u32) -> bool {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::Win32::{
        Foundation::HANDLE,
        Security::{
            GetTokenInformation, IsWellKnownSid, TOKEN_QUERY, TOKEN_USER, TokenUser,
            WinLocalSystemSid,
        },
        System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    // SAFETY: each handle is owned once and closed on drop; `buffer` is usize-aligned, writable
    // for the size passed, and holds a TOKEN_USER whose SID points into it once the call succeeds.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let process = OwnedHandle::from_raw_handle(process.0);
        let mut token = HANDLE::default();
        if OpenProcessToken(HANDLE(process.as_raw_handle()), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let token = OwnedHandle::from_raw_handle(token.0);
        let mut buffer = [0usize; 64];
        let mut needed = 0;
        if GetTokenInformation(
            HANDLE(token.as_raw_handle()),
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size_of::<[usize; 64]>() as u32,
            &mut needed,
        )
        .is_err()
        {
            return false;
        }
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        IsWellKnownSid(user.User.Sid, WinLocalSystemSid).as_bool()
    }
}

/// The active displays, their primary flag and effective DPI, read per-monitor aware.
#[cfg(windows)]
fn displays() -> Vec<Display> {
    use windows::Win32::{
        Foundation::{LPARAM, RECT},
        Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR},
        UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
    };
    unsafe extern "system" fn visit(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        data: LPARAM,
    ) -> windows::core::BOOL {
        // SAFETY: `data` is the live Vec passed below, for the synchronous enumeration only.
        unsafe { (*(data.0 as *mut Vec<HMONITOR>)).push(monitor) };
        true.into()
    }
    // SAFETY: the thread's DPI awareness is put back before returning; DPI values read
    // unaware would all be 96.
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: `handles` outlives the synchronous enumeration that fills it through `visit`.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(visit),
            LPARAM((&mut handles as *mut Vec<HMONITOR>) as isize),
        );
    }
    let listed = handles.into_iter().filter_map(display).collect();
    if !previous.is_invalid() {
        // SAFETY: `previous` is the context this thread had before.
        unsafe { SetThreadDpiAwarenessContext(previous) };
    }
    listed
}

/// One monitor's name, maker, primary flag and DPI.
#[cfg(windows)]
fn display(handle: windows::Win32::Graphics::Gdi::HMONITOR) -> Option<Display> {
    use windows::Win32::{
        Graphics::Gdi::{
            DISPLAY_DEVICEW, EnumDisplayDevicesW, GetMonitorInfoW, MONITORINFO, MONITORINFOEXW,
        },
        UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        UI::WindowsAndMessaging::{EDD_GET_DEVICE_INTERFACE_NAME, MONITORINFOF_PRIMARY},
    };
    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: `info` is a live MONITORINFOEXW whose cbSize says so; a stale handle only fails.
    if !unsafe { GetMonitorInfoW(handle, &mut info.monitorInfo) }.as_bool() {
        return None;
    }
    let end = info
        .szDevice
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.szDevice.len());
    let name = String::from_utf16_lossy(&info.szDevice[..end]);
    let mut virtual_display = false;
    for index in 0.. {
        let mut device = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: `info.szDevice` is NUL-terminated and `device` is live with its cb set.
        let found = unsafe {
            EnumDisplayDevicesW(
                windows::core::PCWSTR(info.szDevice.as_ptr()),
                index,
                &mut device,
                EDD_GET_DEVICE_INTERFACE_NAME,
            )
        };
        if !found.as_bool() {
            break;
        }
        let end = device
            .DeviceID
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(device.DeviceID.len());
        if is_rubylight_monitor(&String::from_utf16_lossy(&device.DeviceID[..end])) {
            virtual_display = true;
            break;
        }
    }
    let (mut x, mut y) = (0, 0);
    // SAFETY: both out-pointers are live locals; a stale handle only fails the call.
    let dpi = unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut x, &mut y) }
        .ok()
        .map(|()| x);
    Some(Display {
        name,
        virtual_display,
        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        dpi,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(name: &str, virtual_display: bool, primary: bool, dpi: u32) -> Display {
        Display {
            name: name.into(),
            virtual_display,
            primary,
            dpi: Some(dpi),
        }
    }

    #[test]
    fn a_monitor_still_primary_at_another_scale_is_wrong() {
        let displays = [
            display(r"\\.\DISPLAY1", false, true, 144),
            display(r"\\.\DISPLAY5", true, false, 240),
        ];
        assert_eq!(
            scale(&displays),
            Scale::Wrong {
                primary: 144,
                stream: 240
            }
        );
    }

    #[test]
    fn the_stream_display_primary_or_a_monitor_at_its_scale_is_right() {
        let switched = [
            display(r"\\.\DISPLAY1", false, false, 144),
            display(r"\\.\DISPLAY5", true, true, 240),
        ];
        assert_eq!(scale(&switched), Scale::Right);
        let same = [
            display(r"\\.\DISPLAY1", false, true, 96),
            display(r"\\.\DISPLAY5", true, false, 96),
        ];
        assert_eq!(scale(&same), Scale::Right);
    }

    #[test]
    fn without_a_stream_display_or_a_primary_there_is_nothing_to_match() {
        assert_eq!(
            scale(&[display(r"\\.\DISPLAY1", false, true, 144)]),
            Scale::Right
        );
        assert_eq!(
            scale(&[display(r"\\.\DISPLAY5", true, false, 240)]),
            Scale::Right
        );
        assert_eq!(scale(&[]), Scale::Right);
    }

    #[test]
    fn the_primary_is_named_with_its_dpi() {
        let displays = [
            display(r"\\.\DISPLAY1", false, false, 144),
            display(r"\\.\DISPLAY5", true, true, 240),
        ];
        assert_eq!(primary_of(&displays), Some((r"\\.\DISPLAY5", Some(240))));
    }

    #[test]
    fn a_keyboard_at_another_scale_than_a_new_one_would_take_is_stale() {
        let born_on_the_monitor = Keyboard { pid: 7, dpi: 96 };
        let born_on_the_stream = Keyboard { pid: 8, dpi: 288 };
        assert_eq!(
            stale(&[born_on_the_monitor], 288),
            Some(born_on_the_monitor)
        );
        assert_eq!(stale(&[born_on_the_stream], 288), None);
        // A layout that keeps the monitor primary starts keyboards at the monitor's scale.
        assert_eq!(stale(&[born_on_the_stream], 96), Some(born_on_the_stream));
        assert_eq!(stale(&[], 288), None);
    }

    #[test]
    fn only_a_keyboard_at_the_stream_primary_scale_is_surely_right() {
        let stream_primary = [
            display(r"\\.\DISPLAY1", false, false, 144),
            display(r"\\.\DISPLAY5", true, true, 288),
        ];
        let monitor_primary = [
            display(r"\\.\DISPLAY1", false, true, 96),
            display(r"\\.\DISPLAY5", true, false, 288),
        ];
        let right = Keyboard { pid: 1, dpi: 288 };
        let wrong = Keyboard { pid: 2, dpi: 96 };
        assert!(surely_right(&[right], &stream_primary));
        assert!(!surely_right(&[wrong], &stream_primary));
        assert!(!surely_right(&[right, wrong], &stream_primary));
        // The layout may still be moving to the stream display: not sure without settling.
        assert!(!surely_right(&[wrong], &monitor_primary));
        assert!(!surely_right(&[right], &monitor_primary));
    }

    #[test]
    fn a_due_replacement_is_taken_once() {
        DUE.store(true, Ordering::Release);
        assert!(take_due());
        assert!(!take_due(), "taken");
    }

    #[test]
    fn a_rubylight_monitor_has_maker_rby() {
        assert!(is_rubylight_monitor(
            r"\\?\DISPLAY#RBY0001#1&28a6823a&0&UID258#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"
        ));
        assert!(!is_rubylight_monitor(
            r"\\?\DISPLAY#GSM76E4#5&1b2b4a1f&0&UID37121#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"
        ));
        assert!(!is_rubylight_monitor(""));
    }
}
