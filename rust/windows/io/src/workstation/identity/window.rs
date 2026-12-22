//! Read-only worker-side identity binding for one exact top-level application
//! window belonging to a pinned [`BoundProcess`].
//!
//! Binding and rechecking observe only window metadata: process/thread,
//! root/owner relationship, class name, styles, visibility/cloaking/iconic
//! state, client geometry, DPI, display affinity, desktop, and monitor
//! evidence. They never send messages, read window titles or content, mutate
//! OS state, grab focus, install hooks, enumerate unrelated windows, or log
//! identifiers.
//!
//! The binding is observation evidence only. It does not guarantee that an
//! HWND value will never be recycled after the binding is lost; consumers that
//! need a durable incarnation boundary must pin capture separately.

mod focus;
mod topology;

pub use focus::{FocusPin, WindowInput};
pub use topology::{ChildDisplayPin, ResizeDesktopObservation};

use super::{
    BoundProcess, WorkerIdentity, desktop_receives_input, raw, user_object_name, valid_process_pid,
};
use anyhow::{Context, Result, ensure};
use std::{ffi::c_void, mem::size_of};
use windows::Win32::{
    Foundation::{HANDLE, HWND, POINT, RECT},
    Graphics::{
        Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        Gdi::{
            ClientToScreen, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFO,
            MONITORINFOEXW, MonitorFromWindow,
        },
    },
    System::{
        StationsAndDesktops::GetThreadDesktop,
        Threading::{
            GetProcessInformation, PROCESS_PROTECTION_LEVEL_INFORMATION, PROTECTION_LEVEL_NONE,
            ProcessProtectionLevelInfo,
        },
    },
    UI::{
        HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
        WindowsAndMessaging::{
            GA_ROOT, GW_OWNER, GetAncestor, GetClassNameW, GetClientRect, GetWindow,
            GetWindowDisplayAffinity, GetWindowInfo, GetWindowThreadProcessId, IsIconic, IsWindow,
            IsWindowVisible, MONITORINFOF_PRIMARY, WDA_NONE, WINDOWINFO, WS_CHILD, WS_DISABLED,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_VISIBLE,
        },
    },
};

const MAX_CLASS_CHARS: usize = 512;
const MAX_DEVICE_CHARS: usize = 32;

#[derive(Clone, PartialEq, Eq)]
struct WindowProcessEvidence {
    pid: u32,
    protection_level: u32,
}

#[derive(Clone, PartialEq, Eq)]
struct WindowOwnerEvidence {
    handle: usize,
    pid: u32,
    thread_id: u32,
}

#[derive(Clone, PartialEq, Eq)]
struct WindowDesktopEvidence {
    name: String,
    receives_input: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct ClientGeometry {
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
}

#[derive(Clone, PartialEq, Eq)]
struct DisplayEvidence {
    monitor: usize,
    device: String,
    monitor_rect: [i32; 4],
    work_rect: [i32; 4],
    flags: u32,
    dpi_x: u32,
    dpi_y: u32,
}

#[derive(Clone, PartialEq, Eq)]
struct WindowEvidence {
    handle: usize,
    process: WindowProcessEvidence,
    thread_id: u32,
    owner: Option<WindowOwnerEvidence>,
    class_name: String,
    style: u32,
    ex_style: u32,
    visible: bool,
    root: usize,
    cloaked: u32,
    iconic: bool,
    desktop: WindowDesktopEvidence,
    display_affinity: u32,
    client: ClientGeometry,
    dpi: u32,
    display: DisplayEvidence,
}

/// Opaque read-only identity binding of one exact top-level application
/// window owned by a pinned [`BoundProcess`].
///
/// The binding records the process, window thread, root relationship, owner
/// relationship, class name, window styles, client geometry, DPI, display and
/// desktop evidence observed on the worker desktop. Always call
/// [`BoundWindow::recheck`] freshly before using the binding.
pub struct BoundWindow {
    worker: WorkerIdentity,
    process: BoundProcess,
    evidence: WindowEvidence,
    retired: std::cell::Cell<bool>,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn AttachConsole(pid: u32) -> i32;
    fn FreeConsole() -> i32;
    fn GetConsoleWindow() -> windows::Win32::Foundation::HWND;
    fn GetConsoleProcessList(pids: *mut u32, length: u32) -> u32;
}
struct Console;
impl Drop for Console {
    fn drop(&mut self) {
        // SAFETY: exactly balances this worker's successful attachment.
        unsafe {
            FreeConsole();
        }
    }
}

/// Ensure the limited worker has no inherited or hidden console attached so
/// `AttachConsole(shell)` can inspect an approved child-session terminal.
pub(crate) fn detach_process_console() {
    // SAFETY: `FreeConsole` is safe to call even when no console is attached
    // (it is a no-op returning 0); worker IPC runs exclusively over named pipes.
    unsafe {
        let _ = FreeConsole();
    }
}

fn console_window(
    host: u32,
    shell: u32,
    verify: impl FnMut(u32) -> Result<()>,
) -> Result<(HWND, u32)> {
    let mut pids = [0; 64];
    // SAFETY: only this console-free worker attaches. The guard detaches
    // on all exits, including failed identity validation.
    let hwnd = unsafe {
        ensure!(AttachConsole(shell) != 0);
        let _console = Console;
        let count = GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) as usize;
        let attached = pids.get(..count).context("console process limit")?;
        check_console_members(attached, shell, std::process::id(), verify)?;
        GetConsoleWindow()
    };
    let mut pid = 0;
    // SAFETY: this read-only query fills the local PID.
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&mut pid))
    };
    // Windows can attribute the visible console HWND to its first client.
    // Accept only the two pinned members of our private launch job.
    ensure!(pid == host || pid == shell);
    Ok((hwnd, pid))
}

fn check_console_members(
    pids: &[u32],
    shell: u32,
    worker: u32,
    mut verify: impl FnMut(u32) -> Result<()>,
) -> Result<()> {
    ensure!(pids.contains(&shell) && pids.contains(&worker));
    for &pid in pids {
        if pid != shell && pid != worker {
            verify(pid)?;
        }
    }
    Ok(())
}

#[test]
fn console_members_require_the_shell_worker_and_every_subprocess() {
    let mut verified = vec![];
    check_console_members(&[10, 11, 12, 13], 10, 11, |pid| {
        verified.push(pid);
        Ok(())
    })
    .unwrap();
    assert_eq!(verified, [12, 13]);
    for pids in [&[][..], &[10], &[11], &[10, 11, 12]] {
        assert!(check_console_members(pids, 10, 11, |_| anyhow::bail!("wrong logon")).is_err());
    }
}

impl WorkerIdentity {
    /// Bind one exact top-level application window of a process already
    /// approved by the caller. The binding is refused unless the pinned
    /// process and worker identities still match and the window is a visible,
    /// non-cloaked, non-iconic, interactive, capture-included, unprotected
    /// top-level root window on the worker's desktop with internally
    /// consistent process, thread, owner, class, client geometry, DPI and
    /// display evidence. Same-process owned dialogs remain independently
    /// bindable.
    pub fn bind_window(&self, process: &BoundProcess, hwnd: usize) -> Result<BoundWindow> {
        let evidence = self.observe_bound_window(process, hwnd)?;
        Ok(BoundWindow {
            worker: self.clone(),
            process: process.clone(),
            evidence,
            retired: std::cell::Cell::new(false),
        })
    }

    /// Resolve only the foreground process of this supervised child. Never
    /// use this to widen an individual application's input scope.
    pub fn desktop_foreground(&self) -> Result<BoundWindow> {
        self.require_supervised_child()?;
        // SAFETY: no process memory or user data is read, the PID is a local.
        let hwnd = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        let mut pid = 0;
        // SAFETY: this read-only query fills the local PID.
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&mut pid))
        };
        let window = self.bind_window(&self.bind_process(pid)?, hwnd.0 as usize)?;
        window.check_keyboard_target()?;
        Ok(window)
    }

    /// Resolve only the exact console of the pinned host and shell. Windows Terminal
    /// pseudoconsole handles that do not name a visible window fail closed.
    pub fn terminal_window(
        &self,
        host: &BoundProcess,
        shell: &BoundProcess,
    ) -> Result<BoundWindow> {
        self.require_supervised_child()?;
        self.recheck_process(host)?;
        self.recheck_process(shell)?;
        let (hwnd, owner) = console_window(host.pid(), shell.pid(), |pid| {
            self.bind_process(pid).map(|_| ())
        })?;
        let process = if owner == shell.pid() { shell } else { host };
        let window = self.bind_window(process, hwnd.0 as usize)?;
        self.recheck_process(host)?;
        self.recheck_process(shell)?;
        Ok(window)
    }

    fn observe_bound_window(&self, process: &BoundProcess, hwnd: usize) -> Result<WindowEvidence> {
        ensure!(
            valid_window_handle(hwnd),
            "workstation window handle is malformed"
        );
        ensure!(
            valid_process_pid(process.pid()),
            "workstation window process identity is invalid"
        );
        let expected_desktop = self.window_desktop_name()?;
        self.recheck_process(process)?;
        let first = observe_window(process, hwnd)?;
        validate_window_evidence(&first, process.pid(), expected_desktop)?;
        let second = observe_window(process, hwnd)?;
        validate_window_evidence(&second, process.pid(), expected_desktop)?;
        ensure!(
            first == second,
            "workstation window identity changed during observation"
        );
        self.recheck_process(process)?;
        Ok(first)
    }

    fn window_desktop_name(&self) -> Result<&str> {
        self.evidence
            .desktop
            .thread_desktop
            .as_deref()
            .filter(|name| !name.is_empty())
            .context("workstation worker desktop is unavailable")
    }
}

impl BoundWindow {
    pub(super) fn require_main_window(&self) -> Result<()> {
        validate_main_window(&self.evidence)
    }

    /// Selection and capture open are separate requests. An intervening
    /// second window, dialog or process change cancels the offer.
    pub fn recheck_application(&self, worker: &WorkerIdentity) -> Result<()> {
        self.recheck_worker(worker)?;
        let current = worker.application_window(&self.process)?;
        ensure!(
            current.evidence == self.evidence,
            "application window changed before capture"
        );
        self.recheck()
    }

    /// An approval cannot be consumed by another worker or a new logon.
    pub fn recheck_worker(&self, worker: &WorkerIdentity) -> Result<()> {
        if self.worker.evidence != worker.evidence {
            self.retired.set(true);
            anyhow::bail!("workstation window owner changed");
        }
        self.recheck()
    }

    /// Freshly revalidate the worker, the pinned process before and after
    /// observation, and all recorded window evidence. Any changed or
    /// inconsistent identity, geometry, DPI, desktop or display evidence is
    /// refused. A failed check permanently retires this binding, even if a
    /// window with the same observations appears again.
    pub fn recheck(&self) -> Result<()> {
        ensure!(
            !self.retired.replace(true),
            "workstation window binding retired"
        );
        let expected_desktop = self.worker.window_desktop_name()?;
        let fresh = self
            .worker
            .observe_bound_window(&self.process, self.evidence.handle)?;
        validate_window_recheck(&self.evidence, &fresh, self.process.pid(), expected_desktop)?;
        self.retired.set(false);
        Ok(())
    }

    /// Window handle recorded when this binding was observed. It is evidence,
    /// not a durable incarnation guarantee.
    pub fn handle(&self) -> usize {
        self.evidence.handle
    }

    /// Process id recorded for this window. It is evidence, not authority by
    /// itself; call [`BoundWindow::recheck`] before every use.
    pub fn pid(&self) -> u32 {
        self.evidence.process.pid
    }

    /// Open a process-only audio handle for the game that owns the pinned
    /// window. A caller cannot supply a different PID or creation time.
    /// The caller must independently verify a private output route.
    pub fn audio_process(&self) -> Result<crate::process::AudioProcess> {
        self.recheck()?;
        let process =
            crate::process::AudioProcess::open(butterpollo_session::audio_scope::Identity {
                pid: self.process.pid(),
                started: self.process.evidence.process.created,
            })?;
        self.recheck()?;
        Ok(process)
    }

    /// Physical client origin and window DPI from the same observation as size().
    pub fn client_origin(&self) -> (i32, i32) {
        (self.evidence.client.origin_x, self.evidence.client.origin_y)
    }

    pub fn dpi(&self) -> u32 {
        self.evidence.dpi
    }

    /// Client-area size in physical pixels recorded when this binding was
    /// observed.
    pub fn size(&self) -> (u32, u32) {
        (self.evidence.client.width, self.evidence.client.height)
    }
}

fn validate_window_evidence(
    evidence: &WindowEvidence,
    expected_pid: u32,
    expected_desktop: &str,
) -> Result<()> {
    ensure!(
        valid_process_pid(expected_pid),
        "workstation window process identity is invalid"
    );
    ensure!(
        !expected_desktop.is_empty() && !expected_desktop.contains('\0'),
        "workstation window desktop expectation is invalid"
    );
    ensure!(
        valid_window_handle(evidence.handle),
        "workstation window handle is malformed"
    );
    validate_process_evidence(&evidence.process, expected_pid)?;
    ensure!(
        evidence.thread_id != 0,
        "workstation window thread is unavailable"
    );
    validate_window_state(evidence)?;
    validate_owner(evidence, expected_pid)?;
    ensure!(
        valid_class_name(&evidence.class_name),
        "workstation window class is invalid"
    );
    validate_desktop(&evidence.desktop, expected_desktop)?;
    ensure!(
        evidence.display_affinity == WDA_NONE.0,
        "workstation window is excluded from capture"
    );
    validate_client_geometry(&evidence.client)?;
    ensure!(evidence.dpi != 0, "workstation window dpi is unavailable");
    validate_display(&evidence.display)
}

fn validate_window_recheck(
    expected: &WindowEvidence,
    fresh: &WindowEvidence,
    expected_pid: u32,
    expected_desktop: &str,
) -> Result<()> {
    validate_window_evidence(expected, expected_pid, expected_desktop)?;
    validate_window_evidence(fresh, expected_pid, expected_desktop)?;
    ensure!(expected == fresh, "workstation window identity changed");
    Ok(())
}

fn validate_process_evidence(process: &WindowProcessEvidence, expected_pid: u32) -> Result<()> {
    ensure!(
        valid_process_pid(process.pid),
        "workstation window process id is invalid"
    );
    ensure!(
        process.pid == expected_pid,
        "workstation window belongs to another process"
    );
    ensure!(
        process.protection_level == PROTECTION_LEVEL_NONE.0,
        "workstation window process is protected"
    );
    Ok(())
}

fn validate_window_state(evidence: &WindowEvidence) -> Result<()> {
    ensure!(
        evidence.root == evidence.handle,
        "workstation window is not a top-level root"
    );
    ensure!(
        evidence.style & WS_CHILD.0 == 0,
        "workstation window is a child window"
    );
    ensure!(
        evidence.visible && evidence.style & WS_VISIBLE.0 != 0,
        "workstation window is hidden"
    );
    ensure!(evidence.cloaked == 0, "workstation window is cloaked");
    ensure!(!evidence.iconic, "workstation window is minimized");
    Ok(())
}

// A dialog may be a valid independently bound surface, but cannot take the
// place of the application's main window in a saved workspace.
fn validate_main_window(evidence: &WindowEvidence) -> Result<()> {
    ensure!(
        evidence.owner.is_none()
            && evidence.style & WS_DISABLED.0 == 0
            && evidence.ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0
            && evidence.class_name != "#32770",
        "application requires an unambiguous main window"
    );
    Ok(())
}

fn validate_owner(evidence: &WindowEvidence, expected_pid: u32) -> Result<()> {
    let Some(owner) = &evidence.owner else {
        return Ok(());
    };
    ensure!(
        valid_window_handle(owner.handle) && owner.handle != evidence.handle,
        "workstation window owner handle is malformed or inconsistent"
    );
    ensure!(
        valid_process_pid(owner.pid) && owner.pid == expected_pid,
        "workstation window has a cross-process owner"
    );
    ensure!(
        owner.thread_id != 0,
        "workstation window owner thread is unavailable"
    );
    Ok(())
}

fn valid_class_name(class_name: &str) -> bool {
    !class_name.is_empty()
        && !class_name.contains('\0')
        && class_name.chars().count() <= MAX_CLASS_CHARS
}

fn validate_desktop(desktop: &WindowDesktopEvidence, expected: &str) -> Result<()> {
    ensure!(
        !desktop.name.is_empty() && !desktop.name.contains('\0'),
        "workstation window desktop is invalid"
    );
    ensure!(
        desktop.receives_input,
        "workstation window is on a non-interactive desktop"
    );
    ensure!(
        desktop.name.eq_ignore_ascii_case(expected),
        "workstation window is on a foreign desktop"
    );
    Ok(())
}

fn validate_client_geometry(client: &ClientGeometry) -> Result<()> {
    ensure!(
        client.width > 0
            && client.height > 0
            && client.width <= i32::MAX as u32
            && client.height <= i32::MAX as u32
            && i64::from(client.origin_x) + i64::from(client.width) <= i64::from(i32::MAX) + 1
            && i64::from(client.origin_y) + i64::from(client.height) <= i64::from(i32::MAX) + 1,
        "workstation window client geometry is malformed"
    );
    Ok(())
}

fn valid_rect(rect: [i32; 4]) -> bool {
    rect[2] > rect[0] && rect[3] > rect[1]
}

fn validate_display(display: &DisplayEvidence) -> Result<()> {
    ensure!(
        display.monitor != 0 && display.monitor != usize::MAX,
        "workstation window display handle is malformed"
    );
    ensure!(
        !display.device.is_empty()
            && !display.device.contains('\0')
            && display.device.chars().count() <= MAX_DEVICE_CHARS,
        "workstation window display name is invalid"
    );
    ensure!(
        valid_rect(display.monitor_rect),
        "workstation window display geometry is malformed"
    );
    ensure!(
        valid_rect(display.work_rect),
        "workstation window work area is malformed"
    );
    let [left, top, right, bottom] = display.monitor_rect;
    let [work_left, work_top, work_right, work_bottom] = display.work_rect;
    ensure!(
        work_left >= left && work_top >= top && work_right <= right && work_bottom <= bottom,
        "workstation window work area is inconsistent with the display"
    );
    ensure!(
        display.flags & !MONITORINFOF_PRIMARY == 0,
        "workstation window display flags are inconsistent"
    );
    ensure!(
        display.dpi_x != 0 && display.dpi_y != 0 && display.dpi_x == display.dpi_y,
        "workstation window display dpi is inconsistent"
    );
    Ok(())
}

fn observe_window(process: &BoundProcess, hwnd: usize) -> Result<WindowEvidence> {
    ensure!(
        valid_window_handle(hwnd),
        "workstation window handle is malformed"
    );
    let handle = hwnd_of(hwnd);
    // SAFETY: the handle value is only passed to read-only window queries; an
    // invalid or closed handle makes them fail without side effects.
    let exists = unsafe { IsWindow(Some(handle)) }.as_bool();
    ensure!(exists, "workstation window does not exist");
    let mut pid = 0u32;
    // SAFETY: `pid` is a live local out-pointer and the call only reads the
    // window's owning thread and process id.
    let thread_id = unsafe { GetWindowThreadProcessId(handle, Some(&mut pid)) };
    ensure!(
        thread_id != 0 && valid_process_pid(pid),
        "workstation window owner identity is unavailable"
    );
    ensure!(
        pid == process.pid(),
        "workstation window belongs to another process"
    );
    let process_evidence = observe_process_evidence(process, pid)?;

    let mut info = WINDOWINFO {
        cbSize: size_of::<WINDOWINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a live local with `cbSize` set; the call is read-only
    // and fills only fields of that structure.
    unsafe { GetWindowInfo(handle, &mut info) }
        .context("cannot read workstation window information")?;
    // SAFETY: both calls take the window handle by value and have no
    // preconditions beyond a live handle value.
    let root = unsafe { GetAncestor(handle, GA_ROOT) };
    ensure!(!root.is_invalid(), "workstation window root is unavailable");
    // SAFETY: these queries read window state only and take the handle by value.
    let visible = unsafe { IsWindowVisible(handle) }.as_bool();
    // SAFETY: see above.
    let iconic = unsafe { IsIconic(handle) }.as_bool();

    let mut cloaked = 0u32;
    // SAFETY: `cloaked` is a live local of the exact size passed; the DWM
    // attribute query is read-only.
    unsafe {
        DwmGetWindowAttribute(
            handle,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    }
    .context("cannot read workstation window cloaking state")?;

    let mut display_affinity = WDA_NONE.0;
    // SAFETY: `display_affinity` is a live local out-pointer; the call only
    // reads the window's display affinity.
    unsafe { GetWindowDisplayAffinity(handle, &mut display_affinity) }
        .context("cannot read workstation window display affinity")?;

    let class_name = window_class_name(handle)?;
    let owner = window_owner(handle, pid)?;
    let desktop = window_desktop(thread_id)?;
    let client = window_client_geometry(handle, &info)?;
    // SAFETY: GetDpiForWindow reads the window's DPI and has no preconditions.
    let dpi = unsafe { GetDpiForWindow(handle) };
    ensure!(dpi != 0, "workstation window dpi is unavailable");
    let display = window_display(handle)?;

    Ok(WindowEvidence {
        handle: hwnd,
        process: process_evidence,
        thread_id,
        owner,
        class_name,
        style: info.dwStyle.0,
        ex_style: info.dwExStyle.0,
        visible,
        root: handle_usize(root),
        cloaked,
        iconic,
        desktop,
        display_affinity,
        client,
        dpi,
        display,
    })
}

fn observe_process_evidence(process: &BoundProcess, pid: u32) -> Result<WindowProcessEvidence> {
    let mut info = PROCESS_PROTECTION_LEVEL_INFORMATION::default();
    // SAFETY: the pinned process handle is open, `info` is a live local of the
    // exact size passed, and the query is read-only.
    unsafe {
        GetProcessInformation(
            raw(process.process.as_ref()),
            ProcessProtectionLevelInfo,
            (&raw mut info).cast(),
            size_of::<PROCESS_PROTECTION_LEVEL_INFORMATION>() as u32,
        )
    }
    .context("workstation window process protection is unavailable")?;
    Ok(WindowProcessEvidence {
        pid,
        protection_level: info.ProtectionLevel.0,
    })
}

fn window_class_name(handle: HWND) -> Result<String> {
    let mut buffer = [0u16; MAX_CLASS_CHARS];
    // SAFETY: `buffer` is a live writable buffer whose length is passed to the
    // read-only class-name query.
    let copied = unsafe { GetClassNameW(handle, &mut buffer) };
    ensure!(copied > 0, "workstation window class is unavailable");
    let length = usize::try_from(copied).context("workstation window class is malformed")?;
    ensure!(
        length < buffer.len(),
        "workstation window class is malformed"
    );
    let units = &buffer[..length];
    ensure!(!units.contains(&0), "workstation window class is malformed");
    let class_name = String::from_utf16(units).context("workstation window class is malformed")?;
    ensure!(
        valid_class_name(&class_name),
        "workstation window class is invalid"
    );
    Ok(class_name)
}

fn window_owner(handle: HWND, expected_pid: u32) -> Result<Option<WindowOwnerEvidence>> {
    // SAFETY: `handle` is a window handle value passed by value and the query
    // only reads the owner relationship without sending a message.
    let owner = match unsafe { GetWindow(handle, GW_OWNER) } {
        Ok(owner) if !owner.is_invalid() => owner,
        Ok(_) => return Ok(None),
        Err(_) => {
            // GetWindow reports a NULL owner as an error through its wrapper;
            // confirm the window itself still exists before treating it as
            // unowned, otherwise a failure is unknown evidence.
            // SAFETY: the call only checks whether the handle still names a window.
            let exists = unsafe { IsWindow(Some(handle)) }.as_bool();
            ensure!(exists, "workstation window no longer exists");
            return Ok(None);
        }
    };
    let mut owner_pid = 0u32;
    // SAFETY: `owner_pid` is a live local out-pointer and the call only reads
    // the owner's owning thread and process id.
    let owner_thread = unsafe { GetWindowThreadProcessId(owner, Some(&mut owner_pid)) };
    ensure!(
        owner_thread != 0 && valid_process_pid(owner_pid),
        "workstation window owner identity is unavailable"
    );
    ensure!(
        owner_pid == expected_pid,
        "workstation window has a cross-process owner"
    );
    let owner_handle = handle_usize(owner);
    ensure!(
        valid_window_handle(owner_handle),
        "workstation window owner handle is malformed"
    );
    Ok(Some(WindowOwnerEvidence {
        handle: owner_handle,
        pid: owner_pid,
        thread_id: owner_thread,
    }))
}

fn window_desktop(thread_id: u32) -> Result<WindowDesktopEvidence> {
    // SAFETY: GetThreadDesktop returns a borrowed desktop handle for a live
    // thread id; it does not change thread or desktop state.
    let desktop = unsafe { GetThreadDesktop(thread_id) }
        .context("workstation window desktop is unavailable")?;
    ensure!(
        !desktop.is_invalid(),
        "workstation window desktop is unavailable"
    );
    let handle = HANDLE(desktop.0);
    let name =
        user_object_name(handle).context("workstation window desktop name is unavailable")?;
    let receives_input = desktop_receives_input(handle);
    Ok(WindowDesktopEvidence {
        name,
        receives_input,
    })
}

fn window_client_geometry(handle: HWND, info: &WINDOWINFO) -> Result<ClientGeometry> {
    let mut rect = RECT::default();
    // SAFETY: `rect` is a live local out-pointer; the call is read-only.
    unsafe { GetClientRect(handle, &mut rect) }
        .context("cannot read workstation window client area")?;
    ensure!(
        rect.left == 0 && rect.top == 0,
        "workstation window client geometry is malformed"
    );
    let width = rect
        .right
        .checked_sub(rect.left)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .context("workstation window client area is empty")?;
    let height = rect
        .bottom
        .checked_sub(rect.top)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .context("workstation window client area is empty")?;
    let mut origin = POINT { x: 0, y: 0 };
    // SAFETY: `origin` is a live local point; the call only converts the
    // client origin to screen coordinates.
    let origin_ok = unsafe { ClientToScreen(handle, &mut origin) }.as_bool();
    ensure!(origin_ok, "workstation window client origin is unavailable");
    let info_width = info
        .rcClient
        .right
        .checked_sub(info.rcClient.left)
        .and_then(|value| u32::try_from(value).ok());
    let info_height = info
        .rcClient
        .bottom
        .checked_sub(info.rcClient.top)
        .and_then(|value| u32::try_from(value).ok());
    ensure!(
        info.rcClient.left == origin.x
            && info.rcClient.top == origin.y
            && info_width == Some(width)
            && info_height == Some(height),
        "workstation window client geometry is inconsistent"
    );
    Ok(ClientGeometry {
        origin_x: origin.x,
        origin_y: origin.y,
        width,
        height,
    })
}

fn window_display(handle: HWND) -> Result<DisplayEvidence> {
    // SAFETY: MonitorFromWindow takes the window handle by value and only
    // selects an existing monitor handle.
    let monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONULL) };
    ensure!(
        !monitor.is_invalid(),
        "workstation window display is unavailable"
    );
    monitor_display(monitor)
}

fn monitor_display(monitor: HMONITOR) -> Result<DisplayEvidence> {
    ensure!(
        !monitor.is_invalid(),
        "workstation window display is unavailable"
    );
    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: `info` is a live local with the extended `cbSize` set and the
    // call only writes monitor information into it.
    let info_ok =
        unsafe { GetMonitorInfoW(monitor, (&mut info as *mut MONITORINFOEXW).cast()) }.as_bool();
    ensure!(
        info_ok,
        "workstation window display information is unavailable"
    );
    let device = monitor_device_name(&info.szDevice)?;
    let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
    // SAFETY: both out-pointers are live locals; the call only reads the
    // monitor's effective DPI.
    unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
        .context("workstation window display dpi is unavailable")?;
    Ok(DisplayEvidence {
        monitor: monitor.0 as usize,
        device,
        monitor_rect: rect_array(info.monitorInfo.rcMonitor),
        work_rect: rect_array(info.monitorInfo.rcWork),
        flags: info.monitorInfo.dwFlags,
        dpi_x,
        dpi_y,
    })
}

fn monitor_device_name(buffer: &[u16; MAX_DEVICE_CHARS]) -> Result<String> {
    let end = buffer
        .iter()
        .position(|unit| *unit == 0)
        .context("workstation window display name is unavailable")?;
    ensure!(end > 0, "workstation window display name is invalid");
    let name =
        String::from_utf16(&buffer[..end]).context("workstation window display name is invalid")?;
    ensure!(
        !name.is_empty() && !name.contains('\0') && name.chars().count() <= MAX_DEVICE_CHARS,
        "workstation window display name is invalid"
    );
    Ok(name)
}

fn rect_array(rect: RECT) -> [i32; 4] {
    [rect.left, rect.top, rect.right, rect.bottom]
}

fn valid_window_handle(hwnd: usize) -> bool {
    hwnd != 0 && hwnd <= isize::MAX as usize
}

fn hwnd_of(hwnd: usize) -> HWND {
    HWND(hwnd as *mut c_void)
}

fn handle_usize(handle: HWND) -> usize {
    handle.0 as usize
}

#[cfg(test)]
#[test]
#[ignore = "isolated interactive Windows console test, run alone in a dedicated test process"]
fn explicit_conhost_tracks_cmd_with_a_running_subprocess() -> Result<()> {
    use crate::process::ApplicationJob;
    use std::time::{Duration, Instant};
    use windows::Win32::System::Threading::{
        CREATE_NO_WINDOW, CreateProcessW, EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION,
    };
    use windows::core::{PCWSTR, PWSTR};
    let mut buffer = [0u16; 32768];
    // SAFETY: the OS writes only within the given slice.
    let len = unsafe {
        windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut buffer))
    } as usize;
    ensure!(len > 0 && len < buffer.len());
    let dir = String::from_utf16(&buffer[..len])?;
    let host = format!(r"{dir}\conhost.exe");
    let shell = format!(r"{dir}\cmd.exe");
    let timeout = format!(r"{dir}\timeout.exe");
    let mut command: Vec<u16> = format!(r#""{host}" "{shell}" /d /c ""{timeout}" /t 8 /nobreak""#)
        .encode_utf16()
        .chain([0])
        .collect();
    let exe: Vec<u16> = host.encode_utf16().chain([0]).collect();
    let job = ApplicationJob::new()?;
    let mut info = PROCESS_INFORMATION::default();
    job.with_startup(|startup| {
        // SAFETY: strings and the job attribute list live through creation.
        // The unpreserved test job owns the host, shell and timeout process.
        unsafe {
            CreateProcessW(
                PCWSTR(exe.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT,
                None,
                PCWSTR::null(),
                startup,
                &mut info,
            )?;
        }
        Ok(())
    })?;
    let _host = super::owned(info.hProcess);
    let _thread = super::owned(info.hThread);
    // SAFETY: this test runs alone. Detach just this test process.
    unsafe {
        FreeConsole();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let pids = job.process_ids()?;
        ensure!(
            Instant::now() < deadline,
            "missing console window or subprocess"
        );
        let find = |image: &str| {
            pids.iter().copied().find(|&pid| {
                crate::process::image_path(pid).is_some_and(|s| s.eq_ignore_ascii_case(image))
            })
        };
        if let (Some(cmd), Some(child)) = (find(&shell), find(&timeout)) {
            let mut seen = false;
            let (window, _) = console_window(info.dwProcessId, cmd, |pid| {
                ensure!(pid == child);
                seen = true;
                Ok(())
            })?;
            // SAFETY: read-only visibility check of the verified test window.
            if seen && unsafe { IsWindowVisible(window).as_bool() } {
                ensure!(
                    console_window(info.dwProcessId, cmd, |_| anyhow::bail!("reject")).is_err()
                );
                console_window(info.dwProcessId, cmd, |_| Ok(()))?;
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR};

    const PID: u32 = 5050;

    fn valid_evidence(pid: u32) -> WindowEvidence {
        WindowEvidence {
            handle: 0x1000,
            process: WindowProcessEvidence {
                pid,
                protection_level: PROTECTION_LEVEL_NONE.0,
            },
            thread_id: 0x22,
            owner: None,
            class_name: "RubylightTestWindow".into(),
            style: WS_VISIBLE.0,
            ex_style: 0,
            visible: true,
            root: 0x1000,
            cloaked: 0,
            iconic: false,
            desktop: WindowDesktopEvidence {
                name: "Default".into(),
                receives_input: true,
            },
            display_affinity: WDA_NONE.0,
            client: ClientGeometry {
                origin_x: 100,
                origin_y: 120,
                width: 640,
                height: 480,
            },
            dpi: 96,
            display: DisplayEvidence {
                monitor: 0x2000,
                device: r"\\.\DISPLAY1".into(),
                monitor_rect: [0, 0, 1920, 1080],
                work_rect: [0, 0, 1920, 1040],
                flags: MONITORINFOF_PRIMARY,
                dpi_x: 96,
                dpi_y: 96,
            },
        }
    }

    fn assert_invalid(label: &str, evidence: WindowEvidence) {
        assert!(
            validate_window_evidence(&evidence, PID, "Default").is_err(),
            "{label}"
        );
    }

    #[test]
    fn valid_window_evidence_and_same_process_owned_dialog_pass() {
        let window = valid_evidence(PID);
        validate_window_evidence(&window, PID, "Default").unwrap();
        assert!(validate_window_evidence(&window, PID + 1, "Default").is_err());
        assert!(validate_window_evidence(&window, 0, "Default").is_err());
        assert!(validate_window_evidence(&window, u32::MAX, "Default").is_err());
        assert!(validate_window_evidence(&window, PID, "").is_err());
        assert!(validate_window_evidence(&window, PID, "Default\0").is_err());
        assert!(validate_window_evidence(&window, PID, "Other").is_err());

        let mut case_variant = window.clone();
        case_variant.desktop.name = "default".into();
        validate_window_evidence(&case_variant, PID, "Default").unwrap();

        let mut dialog = window.clone();
        dialog.handle = 0x1100;
        dialog.root = 0x1100;
        dialog.thread_id = 0x33;
        dialog.class_name = "#32770".into();
        dialog.owner = Some(WindowOwnerEvidence {
            handle: 0x1000,
            pid: PID,
            thread_id: 0x22,
        });
        validate_window_evidence(&window, PID, "Default").unwrap();
        validate_window_evidence(&dialog, PID, "Default").unwrap();
        validate_main_window(&window).unwrap();
        assert!(validate_main_window(&dialog).is_err());
        dialog.class_name.clone_from(&window.class_name);
        assert!(validate_main_window(&dialog).is_err());
    }

    #[test]
    fn a_sole_dialog_or_utility_window_cannot_replace_the_main_application() {
        let mut window = valid_evidence(PID);
        for style in [WS_EX_TOOLWINDOW, WS_EX_NOACTIVATE] {
            window.ex_style = style.0;
            assert!(validate_main_window(&window).is_err());
        }
        window.ex_style = 0;
        window.style |= WS_DISABLED.0;
        assert!(validate_main_window(&window).is_err());
        window.style = WS_VISIBLE.0;
        window.class_name = "#32770".into();
        assert!(validate_main_window(&window).is_err());
    }

    #[test]
    fn invalid_or_unknown_window_evidence_is_rejected() {
        let mut cases: Vec<(&str, WindowEvidence)> = Vec::new();
        let mut evidence = valid_evidence(PID);
        evidence.handle = 0;
        cases.push(("zero handle", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.handle = usize::MAX;
        evidence.root = usize::MAX;
        cases.push(("sentinel handle", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.handle = (isize::MAX as usize).wrapping_add(1);
        evidence.root = evidence.handle;
        cases.push(("high-bit handle", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.process.pid = 0;
        cases.push(("zero pid", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.process.pid = PID + 1;
        cases.push(("wrong pid", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.process.protection_level = 1;
        cases.push(("protected process", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.thread_id = 0;
        cases.push(("zero thread", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.root = 0x1100;
        cases.push(("non-root", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.style |= WS_CHILD.0;
        cases.push(("child window", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.visible = false;
        cases.push(("hidden flag", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.style &= !WS_VISIBLE.0;
        cases.push(("missing visible style", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.cloaked = 2;
        cases.push(("cloaked", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.iconic = true;
        cases.push(("iconic", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.desktop.receives_input = false;
        cases.push(("non-interactive desktop", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.desktop.name = "Winlogon".into();
        cases.push(("foreign desktop", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.desktop.name = String::new();
        cases.push(("empty desktop", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.desktop.name = "Default\0".into();
        cases.push(("nul desktop", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display_affinity = WDA_EXCLUDEFROMCAPTURE.0;
        cases.push(("capture excluded", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display_affinity = WDA_MONITOR.0;
        cases.push(("monitor affinity", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.owner = Some(WindowOwnerEvidence {
            handle: evidence.handle,
            pid: PID,
            thread_id: 0x22,
        });
        cases.push(("self owner", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.owner = Some(WindowOwnerEvidence {
            handle: 0,
            pid: PID,
            thread_id: 0x22,
        });
        cases.push(("zero owner handle", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.owner = Some(WindowOwnerEvidence {
            handle: 0x1100,
            pid: PID + 1,
            thread_id: 0x33,
        });
        cases.push(("cross-process owner", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.owner = Some(WindowOwnerEvidence {
            handle: 0x1100,
            pid: PID,
            thread_id: 0,
        });
        cases.push(("zero owner thread", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.class_name = String::new();
        cases.push(("empty class", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.class_name = "A\0B".into();
        cases.push(("nul class", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.class_name = "a".repeat(MAX_CLASS_CHARS + 1);
        cases.push(("long class", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.client.width = 0;
        cases.push(("zero client width", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.client.height = 0;
        cases.push(("zero client height", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.client.width = u32::MAX;
        cases.push(("huge client width", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.client.origin_x = i32::MAX;
        cases.push(("overflowing client origin", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.dpi = 0;
        cases.push(("zero dpi", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display.monitor = 0;
        cases.push(("zero monitor", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display.monitor = usize::MAX;
        cases.push(("sentinel monitor", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display.device = String::new();
        cases.push(("empty device", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display.device = "A\0B".into();
        cases.push(("nul device", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display.device = "D".repeat(MAX_DEVICE_CHARS + 1);
        cases.push(("long device", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display.monitor_rect = [0, 0, 0, 1080];
        cases.push(("zero monitor width", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display.monitor_rect = [0, 1080, 1920, 0];
        cases.push(("inverted monitor height", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display.work_rect = [0, 0, 0, 100];
        cases.push(("zero work area", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display.work_rect = [0, 0, 2000, 1040];
        cases.push(("work area outside right", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display.work_rect = [0, 0, 1920, 1100];
        cases.push(("work area outside bottom", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display.flags = 2;
        cases.push(("unknown display flags", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display.dpi_x = 0;
        cases.push(("zero display dpi x", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display.dpi_y = 0;
        cases.push(("zero display dpi y", evidence));
        let mut evidence = valid_evidence(PID);
        evidence.display.dpi_y = 120;
        cases.push(("mismatched display dpi", evidence));

        for (label, evidence) in cases {
            assert_invalid(label, evidence);
        }
    }

    #[test]
    fn recheck_rejects_any_changed_valid_evidence() {
        let expected = valid_evidence(PID);
        validate_window_recheck(&expected, &expected.clone(), PID, "Default").unwrap();

        let mut cases: Vec<(&str, WindowEvidence)> = Vec::new();
        let mut fresh = expected.clone();
        fresh.handle = 0x1100;
        fresh.root = 0x1100;
        cases.push(("window handle", fresh));
        let mut fresh = expected.clone();
        fresh.thread_id = 0x23;
        cases.push(("window thread", fresh));
        let mut fresh = expected.clone();
        fresh.owner = Some(WindowOwnerEvidence {
            handle: 0x1200,
            pid: PID,
            thread_id: 0x33,
        });
        cases.push(("window owner", fresh));
        let mut fresh = expected.clone();
        fresh.class_name = "OtherWindowClass".into();
        cases.push(("window class", fresh));
        let mut fresh = expected.clone();
        fresh.style |= 0x0001_0000;
        cases.push(("window style", fresh));
        let mut fresh = expected.clone();
        fresh.ex_style = 0x0000_0100;
        cases.push(("window ex style", fresh));
        let mut fresh = expected.clone();
        fresh.desktop.name = "default".into();
        cases.push(("desktop name", fresh));
        let mut fresh = expected.clone();
        fresh.client.origin_x += 1;
        cases.push(("client origin", fresh));
        let mut fresh = expected.clone();
        fresh.client.height += 1;
        cases.push(("client size", fresh));
        let mut fresh = expected.clone();
        fresh.dpi = 120;
        fresh.display.dpi_x = 120;
        fresh.display.dpi_y = 120;
        cases.push(("window dpi", fresh));
        let mut fresh = expected.clone();
        fresh.display.monitor = 0x2001;
        cases.push(("display monitor", fresh));
        let mut fresh = expected.clone();
        fresh.display.device = r"\\.\DISPLAY2".into();
        cases.push(("display device", fresh));
        let mut fresh = expected.clone();
        fresh.display.monitor_rect = [-1920, 0, 0, 1080];
        fresh.display.work_rect = [-1920, 0, 0, 1040];
        cases.push(("display geometry", fresh));
        let mut fresh = expected.clone();
        fresh.display.flags = 0;
        cases.push(("display flags", fresh));

        for (label, fresh) in cases {
            validate_window_evidence(&fresh, PID, "Default").unwrap_or_else(|error| {
                panic!("changed case {label} should remain structurally valid: {error}")
            });
            assert!(
                validate_window_recheck(&expected, &fresh, PID, "Default").is_err(),
                "{label}"
            );
        }
    }

    #[test]
    fn errors_do_not_echo_window_identifiers_or_names() {
        let mut evidence = valid_evidence(PID);
        evidence.process.pid = 0x1357_2468;
        let error = validate_window_evidence(&evidence, PID, "Default")
            .unwrap_err()
            .to_string();
        assert!(!error.contains("1357"));
        assert!(!error.contains(&PID.to_string()));

        let bound = valid_evidence(PID);
        let mut evidence = bound.clone();
        evidence.handle = 0x2468_1357;
        evidence.root = evidence.handle;
        // A new top-level window may be valid by itself. Only a recheck
        // against the original binding can identify a changed handle.
        validate_window_evidence(&evidence, PID, "Default").unwrap();
        let error = validate_window_recheck(&bound, &evidence, PID, "Default")
            .unwrap_err()
            .to_string();
        assert!(!error.contains("2468"));
        assert!(!error.contains("1357"));
        assert!(!error.contains(&evidence.handle.to_string()));

        let mut evidence = valid_evidence(PID);
        evidence.desktop.name = "Winlogon".into();
        let error = validate_window_evidence(&evidence, PID, "Default")
            .unwrap_err()
            .to_string();
        assert!(!error.contains("Winlogon"));

        let mut evidence = valid_evidence(PID);
        evidence.owner = Some(WindowOwnerEvidence {
            handle: 0x1100,
            pid: 0x2468_1357,
            thread_id: 0x33,
        });
        let error = validate_window_evidence(&evidence, PID, "Default")
            .unwrap_err()
            .to_string();
        assert!(!error.contains("2468"));

        let mut evidence = valid_evidence(PID);
        evidence.display.device = "SecretDisplayName".repeat(3);
        let error = validate_window_evidence(&evidence, PID, "Default")
            .unwrap_err()
            .to_string();
        assert!(!error.contains("SecretDisplayName"));
    }
}
