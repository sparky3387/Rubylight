//! Visible, focusable Win32 test windows. SendInput is session-wide, so this
//! exercise requires an idle dedicated desktop. Never force foreground rights,
//! attach another queue, accept arbitrary keys, or log unmarked user input.
//! The child control changes focus within our own top-level window only.

use anyhow::{Result, ensure};
use butterpollo_win_io::process;
use serde_json::{Value, json};
use std::{
    cell::Cell,
    mem::size_of,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
        Graphics::Gdi::ClientToScreen,
        System::{
            LibraryLoader::GetModuleHandleW, SystemInformation::GetTickCount,
            Threading::GetCurrentThreadId,
        },
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{PCWSTR, w},
};

const CLASS: PCWSTR = w!("Rubylight.Workstation.Isolation");
const CONSOLE: usize = 0x524c_434f;
const CHILD: usize = 0x524c_4348;

#[derive(Clone, Copy)]
struct Expected {
    window: HWND,
    message: u32,
    key: usize,
    point: Option<POINT>,
    tag: usize,
}

impl Expected {
    fn matches(
        self,
        hwnd: HWND,
        message: u32,
        wp: WPARAM,
        lp: LPARAM,
        tag: usize,
        sent: bool,
    ) -> bool {
        !sent
            && self.window == hwnd
            && self.tag == tag
            && self.message == message
            && self.key == wp.0
            && self.point.is_none_or(|p| {
                i32::from(lp.0 as i16) == p.x && i32::from((lp.0 >> 16) as i16) == p.y
            })
    }
}

thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static FAILED: Cell<bool> = const { Cell::new(false) };
    static NEXT: Cell<Option<Expected>> = const { Cell::new(None) };
    static TRANSITION: Cell<Option<(HWND,HWND)>> = const { Cell::new(None) };
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if ARMED.get() {
        match message {
            WM_ACTIVATEAPP | WM_ACTIVATE if wp.0 & 0xffff == 0 => FAILED.set(true),
            WM_CANCELMODE | WM_CLOSE | WM_DESTROY => FAILED.set(true),
            WM_KILLFOCUS => {
                if TRANSITION.take() != Some((hwnd, HWND(wp.0 as _))) {
                    FAILED.set(true);
                }
            }
            WM_KEYFIRST..=WM_KEYLAST | WM_MOUSEFIRST..=WM_MOUSELAST => {
                // SAFETY: reads only the current thread's dispatch state.
                let (tag, sent) = unsafe {
                    (
                        GetMessageExtraInfo().0 as usize,
                        InSendMessageEx(None) != ISMEX_NOSEND,
                    )
                };
                // Windows can generate unmarked movement on show/repaint.
                // The live cursor is independently pinned at every checkpoint.
                if message == WM_MOUSEMOVE && tag != CONSOLE && tag != CHILD {
                    return LRESULT(0);
                }
                let matched = NEXT
                    .take()
                    .is_some_and(|expected| expected.matches(hwnd, message, wp, lp, tag, sent));
                if !matched {
                    FAILED.set(true);
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }
    // SAFETY: forward the original arguments unchanged.
    unsafe { DefWindowProcW(hwnd, message, wp, lp) }
}

fn quser_idle(output: &str, session: u32) -> bool {
    let mut rows = output
        .lines()
        .skip(1)
        .filter(|line| !line.trim().is_empty());
    let Some(row) = rows.next() else { return false };
    let fields = row.split_ascii_whitespace().collect::<Vec<_>>();
    let [_, "console", id, "Active" | "Aktiv", idle, ..] = fields.as_slice() else {
        return false;
    };
    if rows.next().is_some() || id.parse::<u32>() != Ok(session) {
        return false;
    }
    // quser emits minutes, H:MM, or D+HH:MM. A dot, "none", a
    // disconnected session or an unfamiliar locale cannot confirm idle.
    let decimal = |s: &str| {
        s.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| s.parse::<u32>().ok())
            .flatten()
    };
    let (days, clock) = match idle.split_once('+') {
        Some((d, clock)) => (decimal(d), clock),
        None => (Some(0), *idle),
    };
    let Some(days) = days else { return false };
    let Some((hours, minutes)) = clock.split_once(':') else {
        return !idle.contains('+') && matches!(decimal(clock), Some(10..=59));
    };
    minutes.len() == 2
        && matches!((decimal(hours), decimal(minutes)),
        (Some(h @ 0..=23), Some(m @ 0..=59)) if days > 0 || h > 0 || m >= 10)
}

fn confirmed_idle(checked: &std::ffi::OsStr) -> Result<()> {
    use std::{
        os::windows::process::CommandExt, path::PathBuf, process::Command, time::SystemTime,
    };
    use windows::Win32::System::{
        SystemInformation::GetSystemDirectoryW, Threading::CREATE_NO_WINDOW,
    };
    let session = process::current_session()?;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_secs();
    ensure!(
        // Both paired trials check console idleness twice. Marker privacy
        // and ownership are checked separately on each desktop.
        super::requested()?.is_some()
            && session != 0
            && session == process::console_session()
            && checked
                .to_str()
                .and_then(|s| s.parse().ok())
                .and_then(|unix| now.checked_sub(unix))
                .is_some_and(|age| age <= 60),
        "invalid or expired console idle confirmation"
    );
    let mut directory = [0; 32768];
    // SAFETY: the live UTF-16 output buffer is passed with its capacity.
    let length = unsafe { GetSystemDirectoryW(Some(&mut directory)) } as usize;
    ensure!(
        (1..directory.len()).contains(&length),
        "system directory unavailable"
    );
    let system = PathBuf::from(String::from_utf16(&directory[..length])?);
    let query = Command::new(system.join("quser.exe"))
        .arg(session.to_string())
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()?;
    ensure!(
        query.status.success() && quser_idle(&String::from_utf8_lossy(&query.stdout), session),
        "console idle time unconfirmed"
    );
    Ok(())
}

pub(in crate::link) fn idle() -> Result<()> {
    let mut last = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the initialized structure has the documented size.
    let elapsed = unsafe {
        ensure!(
            GetLastInputInfo(&mut last).as_bool(),
            "console input unavailable"
        );
        GetTickCount().wrapping_sub(last.dwTime)
    };
    if let Some(checked) = std::env::var_os("RUBYLIGHT_WORKSTATION_IDLE") {
        return confirmed_idle(&checked);
    }
    ensure!(elapsed >= 600_000, "console input within ten minutes");
    Ok(())
}

fn cursor() -> Result<POINT> {
    let mut point = POINT::default();
    // SAFETY: the output point is live.
    unsafe {
        GetCursorPos(&mut point)?;
    }
    Ok(point)
}

fn down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: fixed virtual key, no pointers or hooks.
    unsafe { GetAsyncKeyState(i32::from(key.0)) < 0 }
}

fn keyboard(key: VIRTUAL_KEY, up: bool, tag: usize) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                dwExtraInfo: tag,
                ..Default::default()
            },
        },
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, point: POINT, tag: usize) -> Result<INPUT> {
    let normalize = |v: i32, size: i32| -> Result<i32> {
        ensure!(
            v >= 0 && v < size && size < 32768,
            "pointer outside primary display"
        );
        Ok(((i64::from(v) * 65536 + 32768) / i64::from(size)) as i32)
    };
    // SAFETY: reads the current primary display dimensions only.
    let (width, height) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    Ok(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: normalize(point.x, width)?,
                dy: normalize(point.y, height)?,
                dwFlags: flags,
                dwExtraInfo: tag,
                ..Default::default()
            },
        },
    })
}

fn send(input: INPUT) -> Result<()> {
    // SAFETY: the array has one fully initialized INPUT of the declared size.
    let sent = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    ensure!(sent == 1, "input refused");
    Ok(())
}

pub(super) struct Window {
    instance: HINSTANCE,
    main: HWND,
    pane: HWND,
    focus: HWND,
    original: POINT,
    position: POINT,
    tag: usize,
    modifier: VIRTUAL_KEY,
    key: VIRTUAL_KEY,
    held: bool,
    key_down: bool,
    button: bool,
    trace: Vec<&'static str>,
}

impl Window {
    pub(super) fn open(console: bool) -> Result<Self> {
        ensure!(
            !process::elevated()?
                && !process::is_system()
                && (process::current_session()? == process::console_session()) == console,
            "limited trial session required"
        );
        if console {
            idle()?;
        }
        crate::input::check_desktop()?;
        ensure!(!ARMED.get(), "another trial active");
        let original = cursor()?;
        // SAFETY: static class/name strings and callback, no borrowed
        // parameters. Construct the RAII guard before creating either HWND.
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let class = WNDCLASSW {
                hInstance: instance,
                lpszClassName: CLASS,
                lpfnWndProc: Some(procedure),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(6usize as _),
                ..Default::default()
            };
            ensure!(RegisterClassW(&class) != 0, "cannot register test window");
            let mut window = Self {
                instance,
                main: HWND::default(),
                pane: HWND::default(),
                focus: HWND::default(),
                original,
                position: original,
                tag: if console { CONSOLE } else { CHILD },
                modifier: if console { VK_SHIFT } else { VK_CONTROL },
                key: if console { VK_F23 } else { VK_F24 },
                held: false,
                key_down: false,
                button: false,
                trace: Vec::new(),
            };
            let title = if console {
                w!("Rubylight console input test")
            } else {
                w!("Rubylight child input test")
            };
            window.main = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                CLASS,
                title,
                WS_CAPTION | WS_POPUP,
                64,
                64,
                400,
                260,
                None,
                None,
                Some(instance),
                None,
            )?;
            window.pane = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                w!("Focus target"),
                WS_CHILD | WS_VISIBLE | WS_BORDER,
                20,
                130,
                180,
                40,
                Some(window.main),
                None,
                Some(instance),
                None,
            )?;
            let _ = ShowWindow(window.main, SW_SHOW);
            // A headless launcher can supply SW_HIDE for the first ShowWindow.
            // Only show our own window. Windows still decides foreground rights.
            if !IsWindowVisible(window.main).as_bool() {
                let _ = ShowWindow(window.main, SW_SHOW);
            }
            let _ = SetForegroundWindow(window.main);
            let _ = SetFocus(Some(window.main));
            window.focus = window.main;
            FAILED.set(false);
            ARMED.set(true);
            // Activation by another input queue can complete asynchronously.
            // Pump our own queue without issuing input or retrying activation.
            let start = Instant::now();
            while GetForegroundWindow() != window.main
                && start.elapsed() < Duration::from_millis(450)
            {
                window.drain()?;
                std::thread::sleep(Duration::from_millis(5));
            }
            window.check()?;
            Ok(window)
        }
    }

    fn drain(&self) -> Result<()> {
        for _ in 0..256 {
            let mut message = MSG::default();
            // SAFETY: dispatch only messages retrieved on this thread. No
            // translation into printable text and no global hooks.
            unsafe {
                if !PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    ensure!(!FAILED.get(), "unexpected input or focus loss");
                    return Ok(());
                }
                ensure!(message.message != WM_QUIT, "trial window closed");
                DispatchMessageW(&message);
            }
        }
        anyhow::bail!("window queue did not drain")
    }

    pub(super) fn check(&self) -> Result<()> {
        self.drain()?;
        crate::input::check_desktop()?;
        // SAFETY: all handles are local to the trial and each PID output
        // is live. Check the keyboard target separately from foreground.
        unsafe {
            for hwnd in [self.main, self.pane] {
                let mut pid = 0;
                ensure!(
                    GetWindowThreadProcessId(hwnd, Some(&mut pid)) == GetCurrentThreadId()
                        && pid == std::process::id()
                        && IsWindowVisible(hwnd).as_bool()
                        && IsWindowEnabled(hwnd).as_bool(),
                    "trial window changed"
                );
            }
            ensure!(
                GetForegroundWindow() == self.main
                    && GetActiveWindow() == self.main
                    && GetFocus() == self.focus
                    && GetCapture().is_invalid()
                    && !IsIconic(self.main).as_bool(),
                "local foreground changed"
            );
        }
        ensure!(
            cursor()? == self.position
                && down(self.modifier) == self.held
                && down(self.key) == self.key_down
                && down(VK_LBUTTON) == self.button
                && [
                    VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN, VK_RBUTTON, VK_MBUTTON,
                    VK_F23, VK_F24
                ]
                .iter()
                .all(|&key| key == self.modifier || key == self.key || !down(key)),
            "unexpected pointer or held state"
        );
        Ok(())
    }

    fn dispatch(
        &mut self,
        input: INPUT,
        message: u32,
        key: usize,
        point: Option<POINT>,
        label: &'static str,
    ) -> Result<()> {
        NEXT.set(Some(Expected {
            window: self.focus,
            message,
            key,
            point,
            tag: self.tag,
        }));
        send(input)?;
        // A refused key-up must leave the guard armed for cleanup. Never
        // release a button whose down event we did not successfully submit.
        match message {
            WM_KEYDOWN | WM_KEYUP if key == usize::from(self.modifier.0) => {
                self.held = message == WM_KEYDOWN
            }
            WM_KEYDOWN | WM_KEYUP => self.key_down = message == WM_KEYDOWN,
            WM_LBUTTONDOWN | WM_LBUTTONUP => self.button = message == WM_LBUTTONDOWN,
            _ => {}
        }
        let start = Instant::now();
        while NEXT.get().is_some() {
            ensure!(
                start.elapsed() < Duration::from_millis(450),
                "marked event missing"
            );
            self.drain()?;
            std::thread::sleep(Duration::from_millis(2));
        }
        self.check()?;
        self.trace.push(label);
        Ok(())
    }

    fn press(&mut self, key: VIRTUAL_KEY, up: bool, label: &'static str) -> Result<()> {
        self.check()?;
        self.dispatch(
            keyboard(key, up, self.tag),
            if up { WM_KEYUP } else { WM_KEYDOWN },
            usize::from(key.0),
            None,
            label,
        )
    }

    fn change_focus(&mut self, next: HWND, label: &'static str) -> Result<()> {
        self.check()?;
        TRANSITION.set(Some((self.focus, next)));
        // SAFETY: both targets belong to this verified thread and window.
        unsafe {
            SetFocus(Some(next))?;
        }
        ensure!(TRANSITION.take().is_none(), "missing focus transition");
        self.focus = next;
        self.check()?;
        self.trace.push(label);
        Ok(())
    }

    pub(super) fn hold(&mut self) -> Result<()> {
        self.press(self.modifier, false, "hold")?;
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(10));
            self.check()?;
        }
        Ok(())
    }

    pub(super) fn exercise(&mut self, verify: &mut dyn FnMut() -> Result<()>) -> Result<()> {
        verify()?;
        self.hold()?;
        self.resumed()?;
        self.change_focus(self.pane, "focus_out")?;
        self.press(self.modifier, true, "release")?;
        self.change_focus(self.main, "focus_back")?;
        verify()?;
        let mut point = POINT::default();
        for (index, label) in ["move1", "move2", "move3"].into_iter().enumerate() {
            self.check()?;
            let x = if self.tag == CONSOLE {
                60 + 40 * index as i32
            } else {
                240 - 40 * index as i32
            };
            point = POINT {
                x,
                y: 40 + index as i32 * 20,
            };
            let mut screen = point;
            // SAFETY: use only an unobscured point on our own client area.
            unsafe {
                ensure!(
                    ClientToScreen(self.main, &mut screen).as_bool()
                        && WindowFromPoint(screen) == self.main,
                    "pointer target obscured"
                );
            }
            let input = mouse(
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_MOVE_NOCOALESCE,
                screen,
                self.tag,
            )?;
            self.position = screen;
            self.dispatch(input, WM_MOUSEMOVE, 0, Some(point), label)?;
        }
        verify()?;
        self.check()?;
        // SAFETY: hit test the actual cursor immediately before the click.
        let target = unsafe { WindowFromPoint(self.position) };
        ensure!(target == self.main, "click target changed");
        self.dispatch(
            mouse(MOUSEEVENTF_LEFTDOWN, self.position, self.tag)?,
            WM_LBUTTONDOWN,
            1,
            Some(point),
            "left_down",
        )?;
        self.dispatch(
            mouse(MOUSEEVENTF_LEFTUP, self.position, self.tag)?,
            WM_LBUTTONUP,
            0,
            Some(point),
            "left_up",
        )?;
        self.restore()?;
        self.check()
    }

    pub(super) fn disconnected(&mut self) -> Result<()> {
        self.press(self.modifier, true, "disconnect_release")
    }

    pub(super) fn resumed(&mut self) -> Result<()> {
        self.press(self.key, false, "down")?;
        self.press(self.key, true, "up")
    }

    fn restore(&mut self) -> Result<()> {
        if self.position != self.original {
            crate::input::check_desktop()?;
            ensure!(
                cursor()? == self.position,
                "pointer changed before restoration"
            );
            // SAFETY: return only the pointer this trial still controls.
            unsafe {
                SetCursorPos(self.original.x, self.original.y)?;
            }
            self.position = self.original;
        }
        Ok(())
    }

    pub(super) fn finish(&self) -> Result<Value> {
        self.check()?;
        ensure!(
            !self.held
                && !self.key_down
                && !self.button
                && self.position == self.original
                && self.focus == self.main,
            "unclean input state"
        );
        Ok(json!({
            "key":if self.key==VK_F23 {"f23"} else {"f24"},
            "modifier":if self.modifier==VK_SHIFT {"shift"} else {"ctrl"},
            "path":if self.tag==CONSOLE {"east"} else {"west"},
            "events":self.trace,"foreign_events":0,"foreground_lost":false,
            "released":true,"visible":true,"cursor_restored":true
        }))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        ARMED.set(false);
        NEXT.set(None);
        TRANSITION.set(None);
        if self.button
            && let Ok(input) = mouse(MOUSEEVENTF_LEFTUP, self.position, self.tag)
        {
            let _ = send(input);
        }
        for (held, key) in [(self.key_down, self.key), (self.held, self.modifier)] {
            if held {
                let _ = send(keyboard(key, true, self.tag));
            }
        }
        let _ = self.restore();
        // SAFETY: destroy the owned top level and its child before retiring
        // the private class, on the same thread that registered them.
        unsafe {
            if !self.main.is_invalid() {
                let _ = DestroyWindow(self.main);
            }
            let _ = UnregisterClassW(CLASS, Some(self.instance));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operator_confirmation_still_needs_ten_idle_console_minutes() {
        let query = |idle| format!("header\n>user console 1 Aktiv {idle} date time\r\n");
        for idle in ["10", "0:10", "10:44", "1+00:03"] {
            assert!(quser_idle(&query(idle), 1));
        }
        for idle in [
            ".", "none", "9", "0:09", "1:60", "1+2", "1:2", "x:20", "-1:15",
        ] {
            assert!(!quser_idle(&query(idle), 1));
        }
        let output = query("10:44");
        assert!(!quser_idle(&output, 2));
        assert!(!quser_idle(&output.replace("console", "rdp"), 1));
        assert!(!quser_idle(&output.replace("Aktiv", "Disc"), 1));
        assert!(!quser_idle(&format!("{output}extra session"), 1));
        assert!(quser_idle(&output.replace("Aktiv", "Active"), 1));
    }

    #[test]
    fn only_a_local_tag_at_the_exact_window_and_point_can_match() {
        let target = HWND(1usize as _);
        let other = HWND(2usize as _);
        let expected = Expected {
            window: target,
            message: WM_LBUTTONDOWN,
            key: 1,
            point: Some(POINT { x: 44, y: 28 }),
            tag: CHILD,
        };
        let point = LPARAM((28 << 16) | 44);
        assert!(expected.matches(target, WM_LBUTTONDOWN, WPARAM(1), point, CHILD, false));
        for tag in [0, CONSOLE] {
            assert!(!expected.matches(target, WM_LBUTTONDOWN, WPARAM(1), point, tag, false));
        }
        assert!(!expected.matches(other, WM_LBUTTONDOWN, WPARAM(1), point, CHILD, false));
        assert!(!expected.matches(target, WM_LBUTTONUP, WPARAM(1), point, CHILD, false));
        assert!(!expected.matches(target, WM_LBUTTONDOWN, WPARAM(1), point, CHILD, true));
        assert!(!expected.matches(target, WM_LBUTTONDOWN, WPARAM(1), LPARAM(0), CHILD, false));
    }
}
