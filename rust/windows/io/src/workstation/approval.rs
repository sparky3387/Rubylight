//! Consent on the installed host's unlocked physical console. This is a
//! local question only. No pairing or Windows credentials are entered here.

mod console;

use butterpollo_session::workstation::provider::approval::ApprovalRequest;
use console::Console;
use std::cell::{Cell, RefCell};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT, WPARAM},
        Graphics::Gdi::{
            DT_CALCRECT, DT_EDITCONTROL, DT_NOPREFIX, DT_WORDBREAK, DrawTextW, GetDC,
            GetMonitorInfoW, HGDIOBJ, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
            ReleaseDC, SelectObject,
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            RemoteDesktop::{
                NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
                WTSUnRegisterSessionNotification,
            },
        },
        UI::{Input::KeyboardAndMouse::GetFocus, WindowsAndMessaging::*},
    },
    core::{PCWSTR, w},
};

// The named resource is embedded only in the host, never the launcher.
const TEXT: i32 = 101;
const ALLOW: i32 = 1001;
const TICK: usize = 1;

struct Dialog {
    request: ApprovalRequest,
    console: Console,
    window: Cell<Option<HWND>>,
    registered: Cell<bool>,
    allowed: Cell<bool>,
}

thread_local! {
    // One fresh thread per modal dialog. No raw application pointer passes
    // through a window message and no callback can reach another request.
    static DIALOG: RefCell<Option<Dialog>> = const { RefCell::new(None) };
}

/// The caller retains PendingApproval. Dropping it dismisses this window.
/// A missing resource, unavailable console or thread failure always denies.
pub fn show(request: ApprovalRequest) -> std::io::Result<()> {
    // Cancellation invalidates an answer immediately, but the previous
    // window can remain visible until its next timer tick. Never put a
    // replacement question over it or queue one for later presentation.
    static OPEN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    std::thread::Builder::new()
        .name("workstation-approval".into())
        .spawn(move || {
            let Ok(_window) = OPEN.try_lock() else {
                return;
            };
            if !request.current() {
                return;
            }
            let Ok(console) = Console::capture() else {
                return;
            };
            // SAFETY: None selects the current process module; no ownership transfer.
            let Ok(module) = (unsafe { GetModuleHandleW(None) }) else {
                return;
            };
            DIALOG.with(|slot| {
                let dialog = Dialog {
                    request,
                    console,
                    window: Cell::new(None),
                    registered: Cell::new(false),
                    allowed: Cell::new(false),
                };
                if slot.replace(Some(dialog)).is_some() {
                    return;
                }
                // SAFETY: The dialog procedure runs synchronously on this new
                // thread with the named resource in our own executable.
                let result = unsafe {
                    DialogBoxParamW(
                        Some(module.into()),
                        w!("WORK_APPROVAL"),
                        None,
                        Some(dialog_proc),
                        LPARAM(0),
                    )
                };
                if let Some(dialog) = slot.take()
                    && result == ALLOW as isize
                    && dialog.allowed.get()
                    && dialog.current()
                {
                    dialog.request.allow_once();
                }
            });
        })
        .map(drop)
}

impl Dialog {
    fn current(&self) -> bool {
        self.request.current() && self.console.recheck().is_ok() && self.request.current()
    }

    fn initialize(&self, hwnd: HWND) -> bool {
        if self.window.get().is_some() || !self.current() {
            return false;
        }
        self.window.set(Some(hwnd));
        // SAFETY: hwnd is our live top-level dialog, on the creating thread.
        unsafe {
            if WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION).is_err() {
                return false;
            }
            self.registered.set(true);
            if SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_err()
                || !excluded(hwnd)
                || SetTimer(Some(hwnd), TICK, 200, None) == 0
            {
                return false;
            }
        }
        let text =
            format!("{}\n\n{}", self.request.question(), self.request.body()).replace('\n', "\r\n");
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let len = wide.len();
        wide.push(0);
        // SAFETY: The template has a static control with id TEXT. The
        // NUL-terminated buffer stays alive throughout the synchronous call.
        unsafe {
            SetDlgItemTextW(hwnd, TEXT, PCWSTR(wide.as_ptr())).is_ok()
                && GetDlgItem(Some(hwnd), TEXT)
                    .is_ok_and(|control| text_fits(control, &mut wide[..len]))
        }
    }

    fn handle(&self, hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> isize {
        if message == WM_INITDIALOG {
            if !self.initialize(hwnd) || !on_screen(hwnd) {
                deny(hwnd);
            }
            return 1; // First tab stop and default button are both Deny.
        }
        if self.window.get() != Some(hwnd) {
            return 0;
        }
        match message {
            WM_TIMER if w.0 == TICK => {
                if !self.current() || !excluded(hwnd) {
                    deny(hwnd);
                }
            }
            WM_COMMAND => {
                // A close/escape, menu command or default Enter never grants
                // access. Require the exact focused Allow once button.
                // SAFETY: All HWNDs come from this live modal dialog.
                let explicit = unsafe {
                    w.0 == ALLOW as usize
                        && l.0 != 0
                        && GetForegroundWindow() == hwnd
                        && GetDlgItem(Some(hwnd), ALLOW)
                            .is_ok_and(|button| button.0 as isize == l.0 && button == GetFocus())
                };
                if explicit && on_screen(hwnd) && excluded(hwnd) && self.current() {
                    self.allowed.set(true);
                    // SAFETY: We are inside our modal dialog's procedure.
                    if unsafe { EndDialog(hwnd, ALLOW as isize) }.is_err() {
                        self.allowed.set(false);
                        deny(hwnd);
                    }
                } else {
                    deny(hwnd);
                }
            }
            WM_CLOSE | WM_WTSSESSION_CHANGE | WM_DISPLAYCHANGE | WM_DPICHANGED => deny(hwnd),
            WM_DESTROY => {
                // SAFETY: Stop only our own timer and successful registration.
                unsafe {
                    let _ = KillTimer(Some(hwnd), TICK);
                    if self.registered.replace(false) {
                        let _ = WTSUnRegisterSessionNotification(hwnd);
                    }
                }
                self.window.set(None);
                return 0;
            }
            _ => return 0,
        }
        1
    }
}

unsafe extern "system" fn dialog_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> isize {
    std::panic::catch_unwind(|| {
        DIALOG.with(|slot| {
            slot.borrow()
                .as_ref()
                .map_or(0, |d| d.handle(hwnd, message, w, l))
        })
    })
    .unwrap_or_else(|_| {
        deny(hwnd);
        1
    })
}

fn deny(hwnd: HWND) {
    // SAFETY: Called only on the owning thread during our modal procedure.
    let _ = unsafe { EndDialog(hwnd, IDCANCEL.0 as isize) };
}

fn excluded(hwnd: HWND) -> bool {
    let mut affinity = 0;
    // SAFETY: Live dialog and writable output for the duration of the call.
    unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }.is_ok()
        && affinity == WDA_EXCLUDEFROMCAPTURE.0
}

fn on_screen(hwnd: HWND) -> bool {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut rect = RECT::default();
    // SAFETY: Both APIs fill the provided stack structures synchronously.
    unsafe {
        if GetWindowRect(hwnd, &mut rect).is_err()
            || !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL), &mut info).as_bool()
        {
            return false;
        }
    }
    let area = info.rcWork;
    rect.left >= area.left
        && rect.top >= area.top
        && rect.right <= area.right
        && rect.bottom <= area.bottom
}

/// Refuse clipped permissions, including with larger accessibility fonts.
fn text_fits(control: HWND, text: &mut [u16]) -> bool {
    let mut rect = RECT::default();
    // SAFETY: The child static belongs to this dialog. Borrow its actual
    // font, restore the DC's old font and release the DC on every path.
    unsafe {
        if GetClientRect(control, &mut rect).is_err() {
            return false;
        }
        let mut needed = rect;
        let font = SendMessageW(control, WM_GETFONT, None, None);
        if font.0 == 0 {
            return false;
        }
        let dc = GetDC(Some(control));
        if dc.is_invalid() {
            return false;
        }
        let old = SelectObject(dc, HGDIOBJ(font.0 as _));
        let fits = if old.is_invalid() {
            false
        } else {
            let height = DrawTextW(
                dc,
                text,
                &mut needed,
                DT_EDITCONTROL | DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
            );
            SelectObject(dc, old);
            height > 0 && needed.right <= rect.right && needed.bottom <= rect.bottom
        };
        ReleaseDC(Some(control), dc);
        fits
    }
}
