//! The visible top-level windows with a title and the process each belongs to, for the host to
//! tell a launcher showing a prompt from a game (`butterpollo_session::launcher_prompt`). Read-only:
//! it never sends a message, a click or a key to any of them.

use windows::Win32::{
    Foundation::{HWND, LPARAM},
    Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
    UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GWL_EXSTYLE, GetForegroundWindow, GetWindow, GetWindowLongPtrW,
        GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        WS_EX_TOOLWINDOW,
    },
};

pub struct TopWindow {
    pub pid: u32,
    pub title: String,
    /// Whether it is the window in front.
    pub foreground: bool,
    /// Whether it is minimised, as a game is after an exclusive-fullscreen
    /// mode switch.
    pub minimized: bool,
    /// Whether the window has an owner (`GW_OWNER`), such as a dialog or popup.
    pub owned: bool,
    /// Whether it carries `WS_EX_TOOLWINDOW`.
    pub tool: bool,
    /// Whether DWM reports the window cloaked (`DWMWA_CLOAKED`).
    pub cloaked: bool,
}

/// The visible windows that have a title, on the desktop the signed-in user sees.
pub fn visible() -> Vec<TopWindow> {
    struct Scan {
        front: HWND,
        found: Vec<TopWindow>,
    }
    unsafe extern "system" fn visit(window: HWND, data: LPARAM) -> windows::core::BOOL {
        // SAFETY: EnumWindows passes the `&mut Scan` from `visible` as `data`, which outlives the
        // enumeration and is not otherwise used during it; `text` has the capacity passed.
        unsafe {
            let scan = &mut *(data.0 as *mut Scan);
            if IsWindowVisible(window).as_bool() {
                let length = GetWindowTextLengthW(window);
                if length > 0 {
                    let mut text = vec![0u16; length as usize + 1];
                    let copied = GetWindowTextW(window, &mut text).max(0) as usize;
                    let title = String::from_utf16_lossy(&text[..copied]);
                    if !title.trim().is_empty() {
                        let mut pid = 0;
                        GetWindowThreadProcessId(window, Some(&mut pid));
                        let owned =
                            GetWindow(window, GW_OWNER).is_ok_and(|owner| !owner.is_invalid());
                        let tool = (GetWindowLongPtrW(window, GWL_EXSTYLE) as u32
                            & WS_EX_TOOLWINDOW.0)
                            != 0;
                        let mut cloaked = 0u32;
                        let _ = DwmGetWindowAttribute(
                            window,
                            DWMWA_CLOAKED,
                            (&mut cloaked as *mut u32).cast(),
                            4,
                        );
                        scan.found.push(TopWindow {
                            pid,
                            title,
                            foreground: window == scan.front,
                            minimized: IsIconic(window).as_bool(),
                            owned,
                            tool,
                            cloaked: cloaked != 0,
                        });
                    }
                }
            }
            windows::core::BOOL(1)
        }
    }
    crate::input::follow_input_desktop();
    // SAFETY: GetForegroundWindow has no preconditions.
    let front = unsafe { GetForegroundWindow() };
    let mut scan = Scan {
        front,
        found: vec![],
    };
    // SAFETY: `scan` outlives the synchronous EnumWindows call that reads it through `visit`.
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM((&mut scan as *mut Scan) as isize));
    }
    scan.found
}

/// Front-to-back application windows for opt-in per-display audio. Keep
/// minimized and cloaked windows for the cross-display ambiguity check.
/// Never read or log window titles for audio.
pub fn audio_windows() -> anyhow::Result<Vec<butterpollo_session::audio_scope::DisplayWindow>> {
    use butterpollo_session::audio_scope::DisplayWindow;
    use windows::Win32::{
        Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
        },
        UI::WindowsAndMessaging::{GetShellWindow, WS_EX_NOACTIVATE},
    };
    unsafe extern "system" fn visit(window: HWND, data: LPARAM) -> windows::core::BOOL {
        // SAFETY: EnumWindows runs synchronously. All output pointers refer to live locals.
        unsafe {
            let windows = &mut *(data.0 as *mut Vec<DisplayWindow>);
            if !IsWindowVisible(window).as_bool() || window == GetShellWindow() {
                return true.into();
            }
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            let style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
            if pid == 0
                || style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0
                || GetWindow(window, GW_OWNER).is_ok_and(|owner| !owner.is_invalid())
            {
                return true.into();
            }
            let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL);
            let mut info = MONITORINFOEXW {
                monitorInfo: MONITORINFO {
                    cbSize: size_of::<MONITORINFOEXW>() as u32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let output =
                if GetMonitorInfoW(monitor, (&mut info as *mut MONITORINFOEXW).cast()).as_bool() {
                    crate::text::from_wide(&info.szDevice)
                } else {
                    String::new()
                };
            let mut cloaked = 0u32;
            // Skip untitled utility windows (including the taskbar) when choosing
            // an app. Retain them when checking for ambiguous process trees.
            let selectable = GetWindowTextLengthW(window) > 0
                && !IsIconic(window).as_bool()
                && DwmGetWindowAttribute(
                    window,
                    DWMWA_CLOAKED,
                    (&mut cloaked as *mut u32).cast(),
                    4,
                )
                .is_ok()
                && cloaked == 0;
            windows.push(DisplayWindow {
                pid,
                output,
                selectable,
            });
            true.into()
        }
    }
    anyhow::ensure!(
        crate::input::follow_input_desktop()
            && crate::input::input_desktop_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("Default")),
        "waiting for the signed-in desktop"
    );
    let mut found = Vec::new();
    // SAFETY: found lives for the entire synchronous call to visit.
    unsafe {
        EnumWindows(
            Some(visit),
            LPARAM((&mut found as *mut Vec<DisplayWindow>) as isize),
        )?
    };
    Ok(found)
}
