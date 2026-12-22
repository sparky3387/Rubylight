//! Latch WTS transitions between challenges on the console verifier thread.
//! A disconnect followed by a reconnect cannot restore the old binding.

use anyhow::{Result, ensure};
use std::cell::Cell;
use windows::{
    Win32::{
        Foundation::{
            ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            RemoteDesktop::{
                NOTIFY_FOR_ALL_SESSIONS, WTSRegisterSessionNotification,
                WTSUnRegisterSessionNotification,
            },
        },
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

// Each verifier owns one thread and one message-only window. No process
// handle or pointer is placed in a window property or a message.
thread_local! {
    static CHILD: Cell<Option<u32>> = const { Cell::new(None) };
}

fn lost(child: u32, kind: u32, session: u32) -> bool {
    match kind {
        // The physical console's lock policy is evaluated separately.
        WTS_SESSION_LOCK | WTS_SESSION_UNLOCK => session == child,
        WTS_CONSOLE_CONNECT
        | WTS_CONSOLE_DISCONNECT
        | WTS_REMOTE_CONNECT
        | WTS_REMOTE_DISCONNECT
        | WTS_SESSION_LOGOFF
        | WTS_SESSION_LOGON
        | WTS_SESSION_REMOTE_CONTROL => true,
        _ => false,
    }
}

unsafe extern "system" fn window(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if message == WM_WTSSESSION_CHANGE {
        if CHILD
            .get()
            .is_some_and(|child| lost(child, w.0 as u32, l.0 as u32))
        {
            CHILD.set(None);
        }
        return LRESULT(0);
    }
    if message == WM_DESTROY {
        CHILD.set(None);
    }
    // SAFETY: Forward this window's original arguments.
    unsafe { DefWindowProcW(hwnd, message, w, l) }
}

pub(super) struct Watch(HWND);

impl Watch {
    pub(super) fn start(child: u32) -> Result<Self> {
        ensure!(CHILD.get().is_none());
        // SAFETY: This thread owns the class registration, window and
        // notification registration. Windows copies the class descriptor.
        unsafe {
            let class = WNDCLASSW {
                lpfnWndProc: Some(window),
                hInstance: HINSTANCE(GetModuleHandleW(None)?.0),
                lpszClassName: w!("ButterpolloWorkSessionWatch"),
                ..Default::default()
            };
            ensure!(RegisterClassW(&class) != 0 || GetLastError() == ERROR_CLASS_ALREADY_EXISTS);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class.lpszClassName,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(class.hInstance),
                None,
            )?;
            CHILD.set(Some(child));
            let guard = Self(hwnd);
            WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_ALL_SESSIONS)?;
            Ok(guard)
        }
    }

    pub(super) fn check(&self) -> Result<()> {
        // SAFETY: Only dispatch events belonging to this thread's window.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, Some(self.0), 0, 0, PM_REMOVE).as_bool() {
                ensure!(msg.message != WM_QUIT);
                DispatchMessageW(&msg);
            }
        }
        ensure!(CHILD.get().is_some(), "workstation session changed");
        Ok(())
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        CHILD.set(None);
        // SAFETY: The verifier tears down its own registration and window.
        unsafe {
            let _ = WTSUnRegisterSessionNotification(self.0);
            let _ = DestroyWindow(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connecting_or_switching_a_session_breaks_continuity() {
        for kind in [
            WTS_SESSION_LOGON,
            WTS_SESSION_LOGOFF,
            WTS_REMOTE_CONNECT,
            WTS_REMOTE_DISCONNECT,
            WTS_CONSOLE_CONNECT,
            WTS_CONSOLE_DISCONNECT,
            WTS_SESSION_REMOTE_CONTROL,
        ] {
            for session in [1, 2, 3] {
                assert!(lost(2, kind, session));
            }
        }
        assert!(lost(2, WTS_SESSION_LOCK, 2));
        assert!(!lost(2, WTS_SESSION_LOCK, 1));
    }
}
