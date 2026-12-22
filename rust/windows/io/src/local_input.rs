//! Process-wide Windows Raw Input hub and local-mouse detector.
//!
//! Windows permits only one `RegisterRawInputDevices` target HWND per HID usage
//! class per process: a second registration steals `WM_INPUT` from the first and
//! `RIDEV_REMOVE` kills it for the whole process. This module therefore hosts a
//! single reference-counted hidden `HWND_MESSAGE` hub registering mouse (`1:2`)
//! and keyboard (`1:6`) with `RIDEV_INPUTSINK | RIDEV_DEVNOTIFY` on the first
//! subscriber and calling `RIDEV_REMOVE` + `DestroyWindow` only when the last
//! subscriber drops.
//!
//! Raw input from a physical device names that device; input from `SendInput`,
//! which the host injects for clients or MCP agents, names none (`hDevice == NULL`).
//! The host's own virtual devices (the virtual mouse, precision touchpad, and
//! keyboard) do name one, and are a stream's input too, not the PC's.
//! While a guest holds the mouse pointer (`butterpollo_session::multiclient::Kbm`),
//! [`watch`] listens to local physical mouse packets only (ignoring keyboards so
//! local typing never steals pointer ownership or drops a guest's held keys).
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{
            ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT,
            WPARAM,
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            StationsAndDesktops::{GetThreadDesktop, GetUserObjectInformationW, HDESK, UOI_NAME},
            Threading::GetCurrentThreadId,
        },
        UI::{
            Input::{
                GetRawInputData, GetRawInputDeviceInfoW, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE,
                RAWINPUTHEADER, RID_INPUT, RIDEV_DEVNOTIFY, RIDEV_INPUTSINK, RIDEV_REMOVE,
                RIDI_DEVICENAME, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE, RegisterRawInputDevices,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GIDC_ARRIVAL,
                GIDC_REMOVAL, GetMessageW, HWND_MESSAGE, MSG, PostMessageW, PostThreadMessageW,
                RegisterClassW, SetTimer, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_INPUT,
                WM_INPUT_DEVICE_CHANGE, WM_QUIT, WM_TIMER, WNDCLASSW,
            },
        },
    },
    core::{PCWSTR, w},
};

/// Queued re-dispatch of `WM_INPUT_DEVICE_CHANGE` (which Windows sends directly
/// to the `WndProc` instead of posting to `GetMessageW`).
const WM_DEVICE_CHANGE_QUEUED: u32 = WM_APP + 1;
const LOCAL_INPUT_CLASS: PCWSTR = w!("RubylightLocalInput");

fn queue_device_change_message(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    post: impl FnOnce(HWND, u32, WPARAM, LPARAM),
) -> bool {
    if msg == WM_INPUT_DEVICE_CHANGE {
        post(hwnd, WM_DEVICE_CHANGE_QUEUED, wparam, lparam);
        true
    } else {
        false
    }
}

unsafe extern "system" fn local_input_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if queue_device_change_message(hwnd, msg, wparam, lparam, |hwnd, queued, wp, lp| {
        // SAFETY: `hwnd` is a live message-only window owned by this pump thread.
        let _ = unsafe { PostMessageW(Some(hwnd), queued, wp, lp) };
    }) {
        return LRESULT(0);
    }
    // SAFETY: arguments are the ones Windows passed to this window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// The most often `on_input` is called: a moving mouse sends hundreds of events a second.
const NOTICE_EVERY: Duration = Duration::from_millis(100);
const SWITCH_DELAY: Duration = Duration::from_millis(200);
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(2);

/// Decoded Win32 `WM_INPUT` packet delivered by the process-wide Raw Input hub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawInputPacket {
    Mouse {
        /// True when `RAWINPUTHEADER::hDevice` is non-null/valid (not `SendInput`).
        has_device: bool,
        /// True when `hDevice` resolved to a local physical device (neither
        /// `SendInput` nor one of Rubylight's own virtual HID devices).
        is_local_device: bool,
        button_flags: u16,
        last_x: i32,
        last_y: i32,
        extra_info: u32,
    },
    Keyboard {
        /// True when `RAWINPUTHEADER::hDevice` is non-null/valid (not `SendInput`).
        has_device: bool,
        /// True when `hDevice` resolved to a local physical device (neither
        /// `SendInput` nor one of Rubylight's own virtual HID devices).
        is_local_device: bool,
        vkey: u16,
        flags: u16,
        extra_info: u32,
    },
}

type PacketCallback = Arc<dyn Fn(RawInputPacket) + Send + Sync>;
type UnhealthyCallback = Arc<dyn Fn() + Send + Sync>;

struct SubscriberEntry {
    id: u64,
    on_packet: PacketCallback,
    on_unhealthy: Option<UnhealthyCallback>,
}

#[derive(Default)]
struct SubscriberTable {
    next_sub_id: u64,
    entries: Vec<SubscriberEntry>,
}

impl SubscriberTable {
    fn insert(
        &mut self,
        on_packet: PacketCallback,
        on_unhealthy: Option<UnhealthyCallback>,
    ) -> u64 {
        self.next_sub_id = self.next_sub_id.wrapping_add(1).max(1);
        let id = self.next_sub_id;
        self.entries.push(SubscriberEntry {
            id,
            on_packet,
            on_unhealthy,
        });
        id
    }

    fn remove(&mut self, id: u64) -> usize {
        self.entries.retain(|e| e.id != id);
        self.entries.len()
    }

    fn packet_callbacks(&self) -> Vec<PacketCallback> {
        self.entries
            .iter()
            .map(|e| Arc::clone(&e.on_packet))
            .collect()
    }

    fn unhealthy_callbacks(&self) -> Vec<UnhealthyCallback> {
        self.entries
            .iter()
            .filter_map(|e| e.on_unhealthy.as_ref().map(Arc::clone))
            .collect()
    }
}

fn dispatch_packet(subscribers: &Mutex<SubscriberTable>, packet: RawInputPacket) {
    let callbacks = subscribers
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .packet_callbacks();
    for cb in callbacks {
        cb(packet);
    }
}

fn notify_unhealthy(subscribers: &Mutex<SubscriberTable>) {
    let callbacks = subscribers
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .unhealthy_callbacks();
    for cb in callbacks {
        cb();
    }
}

trait HubRunner: Send + 'static {
    fn stop(self);
}

struct LiveHub<R: HubRunner> {
    hub_id: u64,
    subscribers: Arc<Mutex<SubscriberTable>>,
    healthy: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    runner: Option<R>,
}

struct RawInputHubState<R: HubRunner> {
    next_hub_id: u64,
    live: Option<LiveHub<R>>,
}

struct RawInputHub<R: HubRunner> {
    state: Mutex<RawInputHubState<R>>,
}

impl<R: HubRunner> RawInputHub<R> {
    fn new() -> Self {
        Self {
            state: Mutex::new(RawInputHubState {
                next_hub_id: 0,
                live: None,
            }),
        }
    }

    fn subscribe(
        self: &Arc<Self>,
        on_packet: PacketCallback,
        on_unhealthy: Option<UnhealthyCallback>,
        start_runner: impl FnOnce(
            Arc<Mutex<SubscriberTable>>,
            Arc<AtomicBool>,
            Arc<AtomicBool>,
        ) -> Result<R>,
    ) -> Result<RawInputSubscription> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let existing_dead = if let Some(live) = state.live.as_ref() {
            if live.alive.load(Ordering::Acquire) {
                let sub_id = live
                    .subscribers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(on_packet, on_unhealthy);
                let hub_id = live.hub_id;
                let healthy = Arc::clone(&live.healthy);
                let alive = Arc::clone(&live.alive);
                let hub = Arc::clone(self);
                return Ok(RawInputSubscription {
                    healthy,
                    alive,
                    unsubscribe: Some(Box::new(move || hub.unsubscribe(hub_id, sub_id))),
                });
            }
            true
        } else {
            false
        };
        if existing_dead {
            // Previous hub exited unexpectedly: reap its exited runner before
            // starting a fresh Raw Input window so `RIDEV_REMOVE` never races
            // against a fresh `RegisterRawInputDevices`.
            if let Some(mut dead) = state.live.take()
                && let Some(runner) = dead.runner.take()
            {
                runner.stop();
            }
        }

        state.next_hub_id = state.next_hub_id.wrapping_add(1).max(1);
        let hub_id = state.next_hub_id;
        let subscribers = Arc::new(Mutex::new(SubscriberTable::default()));
        let sub_id = subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(on_packet, on_unhealthy);
        let healthy = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));
        let runner = start_runner(
            Arc::clone(&subscribers),
            Arc::clone(&healthy),
            Arc::clone(&alive),
        )?;
        state.live = Some(LiveHub {
            hub_id,
            subscribers,
            healthy: Arc::clone(&healthy),
            alive: Arc::clone(&alive),
            runner: Some(runner),
        });
        let hub = Arc::clone(self);
        Ok(RawInputSubscription {
            healthy,
            alive,
            unsubscribe: Some(Box::new(move || hub.unsubscribe(hub_id, sub_id))),
        })
    }

    fn unsubscribe(&self, hub_id: u64, sub_id: u64) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(live) = state.live.as_mut() else {
            return;
        };
        if live.hub_id != hub_id {
            return;
        }
        let remaining = live
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(sub_id);
        if remaining == 0 {
            let mut dead = state.live.take().expect("live hub present");
            dead.healthy.store(false, Ordering::Release);
            dead.alive.store(false, Ordering::Release);
            if let Some(runner) = dead.runner.take() {
                // Held under `self.state` so `RIDEV_REMOVE` + `DestroyWindow`
                // completes before any subsequent subscriber can call
                // `RegisterRawInputDevices`.
                runner.stop();
            }
        }
    }
}

/// Active subscription to the process-wide Windows Raw Input hub.
///
/// Dropping the last live subscription unregisters Raw Input (`RIDEV_REMOVE`)
/// and destroys the hidden message window cleanly.
pub struct RawInputSubscription {
    healthy: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    unsubscribe: Option<Box<dyn FnOnce() + Send>>,
}

impl RawInputSubscription {
    /// Returns `true` while the shared Raw Input pump is alive and registered.
    pub fn is_healthy(&self) -> bool {
        self.alive.load(Ordering::Acquire) && self.healthy.load(Ordering::Acquire)
    }

    /// Returns `true` while the shared Raw Input watcher thread is still running
    /// (including transient desktop-switch retries).
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Clones the live atomic health flag updated directly by the pump thread.
    pub fn health_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.healthy)
    }

    /// Clones the live atomic liveness flag cleared immediately if the watcher exits.
    pub fn alive_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.alive)
    }
}

impl Drop for RawInputSubscription {
    fn drop(&mut self) {
        if let Some(unsub) = self.unsubscribe.take() {
            unsub();
        }
    }
}

#[derive(Default)]
struct Control {
    stopped: bool,
    pump_tid: Option<u32>,
}

struct WindowsHubRunner {
    control: Arc<(Mutex<Control>, Condvar)>,
    thread: Option<thread::JoinHandle<()>>,
}

impl HubRunner for WindowsHubRunner {
    fn stop(mut self) {
        {
            let mut guard = self
                .control
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.stopped = true;
            if let Some(tid) = guard.pump_tid.take() {
                // SAFETY: posts WM_QUIT to the active pump thread so it exits GetMessageW.
                let _ = unsafe { PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)) };
            }
            self.control.1.notify_all();
        }
        if let Some(thread) = self.thread.take()
            && thread.thread().id() != thread::current().id()
        {
            let _ = thread.join();
        }
    }
}

fn global_hub() -> &'static Arc<RawInputHub<WindowsHubRunner>> {
    static HUB: OnceLock<Arc<RawInputHub<WindowsHubRunner>>> = OnceLock::new();
    HUB.get_or_init(|| Arc::new(RawInputHub::new()))
}

/// Watches the PC's own mouse until dropped.
pub struct Watch {
    _subscription: RawInputSubscription,
}

#[derive(Default)]
struct DeviceCache {
    known: HashMap<isize, bool>,
}

impl DeviceCache {
    fn is_local(&mut self, handle: isize, resolve_name: impl FnOnce() -> Option<String>) -> bool {
        if let Some(&local) = self.known.get(&handle) {
            return local;
        }
        let Some(name) = resolve_name() else {
            // Never cache transient `GetRawInputDeviceInfoW` failures or treat them as local.
            return false;
        };
        // A device plugged in later can be given a handle again; a handful of handles at most.
        if self.known.len() >= 64 {
            self.known.clear();
        }
        let local = !hosts_own(&name);
        self.known.insert(handle, local);
        local
    }

    fn handle_device_change(&mut self, wparam: usize, lparam: isize) {
        if wparam == GIDC_REMOVAL as usize || wparam == GIDC_ARRIVAL as usize {
            self.known.remove(&lparam);
        }
    }
}

fn handle_wm_input(
    last: &mut Option<Instant>,
    now: Instant,
    from_local: impl FnOnce() -> bool,
    on_input: impl FnOnce(),
) {
    if last.is_some_and(|at| now.saturating_duration_since(at) < NOTICE_EVERY) {
        return;
    }
    if from_local() {
        *last = Some(now);
        on_input();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PumpOutcome {
    Stopped,
    SwitchDesktop,
    FailedStartup,
    FailedTransient { entered_loop: bool },
}

fn wait_for_retry(control: &(Mutex<Control>, Condvar), delay: Duration) -> bool {
    let mut guard = control.0.lock().unwrap();
    let deadline = Instant::now() + delay;
    while !guard.stopped {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        let (next, _) = control.1.wait_timeout(guard, left).unwrap();
        guard = next;
    }
    false
}

fn run_watcher_loop(
    control: &(Mutex<Control>, Condvar),
    mut run_pump: impl FnMut(
        Option<Instant>,
        DeviceCache,
    ) -> (PumpOutcome, Option<Instant>, DeviceCache),
) {
    let mut last: Option<Instant> = None;
    let mut known = DeviceCache::default();
    let mut backoff = SWITCH_DELAY;
    loop {
        if control.0.lock().unwrap().stopped {
            break;
        }
        let (outcome, next_last, next_known) = run_pump(last, known);
        last = next_last;
        known = next_known;
        match outcome {
            PumpOutcome::Stopped | PumpOutcome::FailedStartup => break,
            PumpOutcome::SwitchDesktop => {
                backoff = SWITCH_DELAY;
                if !wait_for_retry(control, SWITCH_DELAY) {
                    break;
                }
            }
            PumpOutcome::FailedTransient { entered_loop } => {
                if entered_loop {
                    backoff = SWITCH_DELAY;
                }
                let delay = backoff;
                backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                if !wait_for_retry(control, delay) {
                    break;
                }
            }
        }
    }
}

fn handle_local_mouse_packet(
    last: &mut Option<Instant>,
    now: Instant,
    packet: RawInputPacket,
    on_input: impl FnOnce(),
) {
    // Keyboards are ignored for local-mouse watch: local typing never steals
    // pointer ownership or drops a guest's held keys during shared-keyboard co-op.
    handle_wm_input(
        last,
        now,
        || {
            matches!(
                packet,
                RawInputPacket::Mouse {
                    is_local_device: true,
                    ..
                }
            )
        },
        on_input,
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DesktopPollAction {
    StayHealthy,
    SwitchDesktop,
    DesktopInaccessible,
}

fn desktop_name(desktop: HDESK) -> Option<String> {
    let mut name = [0u16; 256];
    // SAFETY: `desktop` is a live desktop handle and `name` is a writable UTF-16 buffer of exact byte length.
    unsafe {
        GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            size_of_val(&name) as u32,
            None,
        )
    }
    .ok()?;
    let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
    let parsed = String::from_utf16_lossy(&name[..end]);
    (!parsed.is_empty()).then_some(parsed)
}

fn current_thread_desktop_name() -> Option<String> {
    // SAFETY: `GetCurrentThreadId` returns the live calling thread ID; `GetThreadDesktop`
    // returns a Windows-owned desktop handle that must not be closed.
    unsafe { GetThreadDesktop(GetCurrentThreadId()) }
        .ok()
        .and_then(desktop_name)
}

/// Verifies that the pump thread actually attached to the active input desktop
/// before registering Raw Input or publishing `healthy = true`.
fn verify_attached_input_desktop(
    followed: bool,
    thread_desktop: Option<String>,
    input_desktop: Option<String>,
) -> std::result::Result<String, String> {
    if !followed {
        return Err(
            "failed to attach local input watcher thread to active input desktop".to_owned(),
        );
    }
    let Some(thread_name) = thread_desktop.filter(|name| !name.is_empty()) else {
        return Err(
            "failed to query attached thread desktop name for local input watcher".to_owned(),
        );
    };
    let Some(input_name) = input_desktop.filter(|name| !name.is_empty()) else {
        return Err("active input desktop is unreadable for local input watcher".to_owned());
    };
    if !thread_name.eq_ignore_ascii_case(&input_name) {
        return Err(format!(
            "local input watcher thread desktop ({thread_name}) does not match active input desktop ({input_name})"
        ));
    }
    Ok(thread_name)
}

/// Evaluates one desktop-poll timer tick against the desktop this pump
/// registered on. An unreadable/inaccessible input desktop (`None` or empty)
/// is treated as unhealthy (`DesktopInaccessible`) instead of ignored.
fn evaluate_desktop_poll(
    attached_desktop: &str,
    current_input_desktop: Option<&str>,
) -> DesktopPollAction {
    let Some(current) = current_input_desktop.filter(|name| !name.is_empty()) else {
        return DesktopPollAction::DesktopInaccessible;
    };
    if current.eq_ignore_ascii_case(attached_desktop) {
        DesktopPollAction::StayHealthy
    } else {
        DesktopPollAction::SwitchDesktop
    }
}

#[allow(clippy::too_many_arguments)]
fn run_pump_attempt_with<W>(
    is_startup: bool,
    control: &(Mutex<Control>, Condvar),
    subscribers: &Mutex<SubscriberTable>,
    healthy: &AtomicBool,
    pump_tid: Option<u32>,
    follow_desktop: impl FnOnce() -> bool,
    thread_desktop: impl FnOnce() -> Option<String>,
    mut input_desktop: impl FnMut() -> Option<String>,
    create_window: impl FnOnce() -> std::result::Result<W, String>,
    on_ready: impl FnOnce(std::result::Result<(), String>),
    mut pump_loop: impl FnMut(&W, &str, &mut dyn FnMut() -> DesktopPollAction) -> bool,
    destroy_window: impl FnOnce(W),
) -> PumpOutcome {
    let desktop_at_start = match verify_attached_input_desktop(
        follow_desktop(),
        thread_desktop(),
        input_desktop(),
    ) {
        Ok(name) => name,
        Err(error) => {
            healthy.store(false, Ordering::Release);
            if is_startup {
                notify_unhealthy(subscribers);
                on_ready(Err(error));
                return PumpOutcome::FailedStartup;
            }
            tracing::debug!(
                %error,
                "local input watcher could not follow active input desktop; staying unhealthy and retrying"
            );
            return PumpOutcome::FailedTransient {
                entered_loop: false,
            };
        }
    };
    let window = match create_window() {
        Ok(window) => window,
        Err(error) => {
            healthy.store(false, Ordering::Release);
            if is_startup {
                on_ready(Err(error));
                return PumpOutcome::FailedStartup;
            }
            tracing::debug!(
                %error,
                "local input watcher failed to create window on desktop switch; retrying"
            );
            return PumpOutcome::FailedTransient {
                entered_loop: false,
            };
        }
    };
    {
        let mut guard = control
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.stopped {
            drop(guard);
            destroy_window(window);
            on_ready(Ok(()));
            return PumpOutcome::Stopped;
        }
        guard.pump_tid = pump_tid;
    }
    healthy.store(true, Ordering::Release);
    on_ready(Ok(()));
    let switch_desktop = pump_loop(&window, &desktop_at_start, &mut || {
        let action = evaluate_desktop_poll(&desktop_at_start, input_desktop().as_deref());
        if action != DesktopPollAction::StayHealthy {
            healthy.store(false, Ordering::Release);
        }
        action
    });
    let stopped = {
        let mut guard = control
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.pump_tid = None;
        guard.stopped
    };
    healthy.store(false, Ordering::Release);
    destroy_window(window);
    if !stopped {
        notify_unhealthy(subscribers);
    }
    if stopped {
        PumpOutcome::Stopped
    } else if switch_desktop {
        PumpOutcome::SwitchDesktop
    } else {
        PumpOutcome::FailedTransient { entered_loop: true }
    }
}

fn start_windows_hub_runner(
    subscribers: Arc<Mutex<SubscriberTable>>,
    healthy: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
) -> Result<WindowsHubRunner> {
    const DESKTOP_CHECK_TIMER: usize = 1;
    let create_window = || -> windows::core::Result<HWND> {
        // SAFETY: Creates and cleans up a message-only window owned by the calling pump thread.
        unsafe {
            let module = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(local_input_wnd_proc),
                hInstance: HINSTANCE(module.0),
                lpszClassName: LOCAL_INPUT_CLASS,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                let err = GetLastError();
                if err != ERROR_CLASS_ALREADY_EXISTS {
                    return Err(windows::core::Error::from_hresult(err.to_hresult()));
                }
            }
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                LOCAL_INPUT_CLASS,
                w!("Rubylight local input"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(HINSTANCE(module.0)),
                None,
            )?;
            if let Err(error) = register(window) {
                let _ = DestroyWindow(window);
                return Err(error);
            }
            if SetTimer(Some(window), DESKTOP_CHECK_TIMER, 2000, None) == 0 {
                let err = GetLastError();
                unregister();
                let _ = DestroyWindow(window);
                return Err(windows::core::Error::from_hresult(err.to_hresult()));
            }
            Ok(window)
        }
    };

    struct WatcherExitGuard {
        control: Arc<(Mutex<Control>, Condvar)>,
        subscribers: Arc<Mutex<SubscriberTable>>,
        healthy: Arc<AtomicBool>,
        alive: Arc<AtomicBool>,
        started_ok: Arc<AtomicBool>,
    }

    impl Drop for WatcherExitGuard {
        fn drop(&mut self) {
            self.healthy.store(false, Ordering::Release);
            self.alive.store(false, Ordering::Release);
            let stopped = self
                .control
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .stopped;
            if !stopped && self.started_ok.load(Ordering::Acquire) {
                notify_unhealthy(&self.subscribers);
            }
        }
    }

    let control = Arc::new((Mutex::new(Control::default()), Condvar::new()));
    let thread_control = Arc::clone(&control);
    let started_ok = Arc::new(AtomicBool::new(false));
    let thread_started_ok = Arc::clone(&started_ok);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    let thread = thread::Builder::new()
        .name("local-input".into())
        .spawn(move || {
            let _exit_guard = WatcherExitGuard {
                control: Arc::clone(&thread_control),
                subscribers: Arc::clone(&subscribers),
                healthy: Arc::clone(&healthy),
                alive: Arc::clone(&alive),
                started_ok: Arc::clone(&thread_started_ok),
            };
            let mut ready_tx = Some(ready_tx);
            run_watcher_loop(&thread_control, |last, known| {
                let pump_control = Arc::clone(&thread_control);
                let pump_subscribers = Arc::clone(&subscribers);
                let pump_healthy = Arc::clone(&healthy);
                let pump_last = last;
                let mut pump_known = known;
                let is_startup = ready_tx.is_some();
                let (pump_ready_tx, pump_ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
                let Ok(pump) = thread::Builder::new()
                    .name("local-input-pump".into())
                    .spawn(move || {
                        // SAFETY: reads the calling pump thread's Win32 thread id.
                        let tid = unsafe { GetCurrentThreadId() };
                        let outcome = run_pump_attempt_with(
                            is_startup,
                            &pump_control,
                            &pump_subscribers,
                            &pump_healthy,
                            Some(tid),
                            crate::input::follow_input_desktop,
                            current_thread_desktop_name,
                            crate::input::input_desktop_name,
                            || {
                                create_window()
                                    .map_err(|error| format!("registering local input watcher: {error}"))
                            },
                            |res| {
                                let _ = pump_ready_tx.send(res);
                            },
                            |_window, attached_desktop, check_desktop| {
                                let mut switch_desktop = false;
                                let mut message = MSG::default();
                                // SAFETY: `message` is a local MSG; GetMessageW returns 0 on WM_QUIT and -1 on error.
                                while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
                                    if pump_control
                                        .0
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                                        .stopped
                                    {
                                        break;
                                    }
                                    if message.message == WM_INPUT {
                                        if let Some(packet) = read_raw_input_packet(
                                            HRAWINPUT(message.lParam.0 as *mut _),
                                            &mut pump_known,
                                        ) {
                                            dispatch_packet(&pump_subscribers, packet);
                                        }
                                    } else if message.message == WM_DEVICE_CHANGE_QUEUED {
                                        pump_known.handle_device_change(
                                            message.wParam.0,
                                            message.lParam.0,
                                        );
                                    } else if message.message == WM_TIMER
                                        && message.wParam.0 == DESKTOP_CHECK_TIMER
                                    {
                                        match check_desktop() {
                                            DesktopPollAction::StayHealthy => {}
                                            DesktopPollAction::SwitchDesktop => {
                                                switch_desktop = true;
                                                break;
                                            }
                                            DesktopPollAction::DesktopInaccessible => {
                                                tracing::debug!(
                                                    attached_desktop,
                                                    "active input desktop became inaccessible; marking local input watcher unhealthy until access returns"
                                                );
                                                break;
                                            }
                                        }
                                    }
                                    // SAFETY: dispatches the message; DefWindowProc frees raw input buffer.
                                    unsafe { DispatchMessageW(&message) };
                                }
                                switch_desktop
                            },
                            |window| {
                                unregister();
                                // SAFETY: `window` was created above on this pump thread and is destroyed once here.
                                let _ = unsafe { DestroyWindow(window) };
                            },
                        );
                        (outcome, pump_last, pump_known)
                    })
                else {
                    let outcome = if let Some(tx) = ready_tx.take() {
                        let _ = tx.send(Err("starting the local input pump".into()));
                        PumpOutcome::FailedStartup
                    } else {
                        PumpOutcome::FailedTransient {
                            entered_loop: false,
                        }
                    };
                    return (outcome, last, DeviceCache::default());
                };
                if let Some(tx) = ready_tx.take() {
                    let result = pump_ready_rx
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap_or_else(|e| Err(e.to_string()));
                    let failed = result.is_err();
                    if !failed {
                        thread_started_ok.store(true, Ordering::Release);
                    }
                    let _ = tx.send(result);
                    if failed {
                        let _ = pump.join();
                        return (PumpOutcome::FailedStartup, last, DeviceCache::default());
                    }
                }
                match pump.join() {
                    Ok((outcome, next_last, next_known)) => (outcome, next_last, next_known),
                    Err(_) => {
                        healthy.store(false, Ordering::Release);
                        let stopped = thread_control
                            .0
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .stopped;
                        if !stopped {
                            notify_unhealthy(&subscribers);
                        }
                        let outcome = if stopped {
                            PumpOutcome::Stopped
                        } else {
                            PumpOutcome::FailedTransient {
                                entered_loop: false,
                            }
                        };
                        (outcome, last, DeviceCache::default())
                    }
                }
            });
        })
        .context("starting the local input watcher")?;
    let runner = WindowsHubRunner {
        control,
        thread: Some(thread),
    };
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(runner),
        Ok(Err(err)) => {
            runner.stop();
            Err(anyhow::Error::msg(err))
        }
        Err(error) => {
            runner.stop();
            Err(anyhow::Error::from(error).context("the local input watcher did not start"))
        }
    }
}

/// Subscribes to the process-wide shared Windows Raw Input hub (mouse +
/// keyboard `RIDEV_INPUTSINK | RIDEV_DEVNOTIFY`).
///
/// The first subscriber starts the hidden message window and registers Raw
/// Input; subsequent subscribers attach without re-registering; dropping the
/// last subscriber unregisters (`RIDEV_REMOVE`) and destroys the window.
pub fn subscribe_raw_input(
    on_packet: impl Fn(RawInputPacket) + Send + Sync + 'static,
) -> Result<RawInputSubscription> {
    global_hub().subscribe(Arc::new(on_packet), None, start_windows_hub_runner)
}

/// Subscribes to the process-wide shared Windows Raw Input hub with an
/// additional `on_unhealthy` callback invoked immediately if the pump loses
/// registration (e.g. desktop switch or unexpected thread exit).
pub fn subscribe_raw_input_monitored(
    on_packet: impl Fn(RawInputPacket) + Send + Sync + 'static,
    on_unhealthy: impl Fn() + Send + Sync + 'static,
) -> Result<RawInputSubscription> {
    global_hub().subscribe(
        Arc::new(on_packet),
        Some(Arc::new(on_unhealthy)),
        start_windows_hub_runner,
    )
}

/// Calls `on_input` when someone uses the PC's own mouse, at most every
/// [`NOTICE_EVERY`]. Input a program injects or keyboard input never calls it.
pub fn watch(on_input: impl Fn() + Send + 'static) -> Result<Watch> {
    let state = Arc::new(Mutex::new((None::<Instant>, on_input)));
    let subscription = subscribe_raw_input(move |packet| {
        if !matches!(
            packet,
            RawInputPacket::Mouse {
                is_local_device: true,
                ..
            }
        ) {
            return;
        }
        let mut guard = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (last, cb) = &mut *guard;
        handle_local_mouse_packet(last, Instant::now(), packet, &*cb);
    })?;
    Ok(Watch {
        _subscription: subscription,
    })
}

/// Registers mouse (`1:2`) and keyboard (`1:6`) Raw Input on the shared hidden
/// window, plus device arrival/removal notifications so freed handles are
/// evicted before Windows reuses them.
fn register(window: HWND) -> windows::core::Result<()> {
    let devices = [
        RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 2,
            dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
            hwndTarget: window,
        },
        RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 6,
            dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
            hwndTarget: window,
        },
    ];
    // SAFETY: the array lives across the call and its element size is passed.
    unsafe { RegisterRawInputDevices(&devices, size_of::<RAWINPUTDEVICE>() as u32) }
}

/// Unregisters both mouse (`1:2`) and keyboard (`1:6`) Raw Input classes for
/// this process on hub teardown or desktop switch.
fn unregister() {
    let devices = [
        RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 2,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: HWND::default(),
        },
        RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 6,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: HWND::default(),
        },
    ];
    // SAFETY: `RIDEV_REMOVE` with null `hwndTarget` unregisters both classes cleanly.
    let _ = unsafe { RegisterRawInputDevices(&devices, size_of::<RAWINPUTDEVICE>() as u32) };
}

/// Decodes one `WM_INPUT` packet and resolves whether its `hDevice` belongs to
/// a local physical device (neither `SendInput` nor the host's virtual HID
/// mouse/touchpad/keyboard).
fn read_raw_input_packet(input: HRAWINPUT, cache: &mut DeviceCache) -> Option<RawInputPacket> {
    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: `raw` is a properly aligned `RAWINPUT` buffer for mouse/keyboard packets.
    let read = unsafe {
        GetRawInputData(
            input,
            RID_INPUT,
            Some((&raw mut raw).cast()),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if read == u32::MAX || (read as usize) < size_of::<RAWINPUTHEADER>() {
        return None;
    }
    let hdevice = raw.header.hDevice;
    let has_device = !hdevice.is_invalid() && !hdevice.0.is_null();
    let is_local_device = has_device && cache.is_local(hdevice.0 as isize, || device_name(hdevice));
    if raw.header.dwType == RIM_TYPEMOUSE.0 {
        // SAFETY: `dwType == RIM_TYPEMOUSE` guarantees `raw.data.mouse` is active.
        let mouse = unsafe { raw.data.mouse };
        // SAFETY: `Anonymous.Anonymous` (`usButtonFlags`/`usButtonData`) overlaps `ulButtons`.
        let button_flags = unsafe { mouse.Anonymous.Anonymous.usButtonFlags };
        Some(RawInputPacket::Mouse {
            has_device,
            is_local_device,
            button_flags,
            last_x: mouse.lLastX,
            last_y: mouse.lLastY,
            extra_info: mouse.ulExtraInformation,
        })
    } else if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
        // SAFETY: `dwType == RIM_TYPEKEYBOARD` guarantees `raw.data.keyboard` is active.
        let kb = unsafe { raw.data.keyboard };
        Some(RawInputPacket::Keyboard {
            has_device,
            is_local_device,
            vkey: kb.VKey,
            flags: kb.Flags,
            extra_info: kb.ExtraInformation,
        })
    } else {
        None
    }
}

/// Whether raw input device `name` (its interface path, `\\?\HID#VID_1209&PID_52B1&Col01#...`)
/// is one of the host's own virtual devices.
fn hosts_own(name: &str) -> bool {
    use butterpollo_input_policy::virtual_hid::{MOUSE_PRODUCT, TOUCHPAD_PRODUCT, VENDOR};
    use rubylight_vgamepad_proto::profiles::vhid_input::KEYBOARD_PRODUCT_ID;
    let name = name.to_ascii_uppercase();
    [MOUSE_PRODUCT, TOUCHPAD_PRODUCT, KEYBOARD_PRODUCT_ID]
        .iter()
        .any(|product| name.contains(&format!("VID_{VENDOR:04X}&PID_{product:04X}")))
}

/// The device's interface path, or `None` when `GetRawInputDeviceInfoW` fails.
fn device_name(device: HANDLE) -> Option<String> {
    let mut size = 0u32;
    // SAFETY: a null buffer asks for the name's length in characters.
    let query = unsafe { GetRawInputDeviceInfoW(Some(device), RIDI_DEVICENAME, None, &mut size) };
    if query == u32::MAX || size == 0 {
        return None;
    }
    let mut buffer = vec![0u16; size as usize + 1];
    // SAFETY: the buffer holds at least `size` UTF-16 code units.
    let read = unsafe {
        GetRawInputDeviceInfoW(
            Some(device),
            RIDI_DEVICENAME,
            Some(buffer.as_mut_ptr().cast()),
            &mut size,
        )
    };
    if read == u32::MAX {
        return None;
    }
    Some(
        String::from_utf16_lossy(&buffer[..(read as usize).min(buffer.len())])
            .trim_end_matches('\0')
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hosts_virtual_mouse_touchpad_and_keyboard_are_not_the_pcs_own() {
        assert!(hosts_own(
            r"\\?\HID#VID_1209&PID_52B1&Col01#1&2d595ca7&0&0000#{378de44c-56ef-11d1-bc8c-00a0c91405dd}"
        ));
        assert!(hosts_own(r"\\?\hid#vid_1209&pid_52b2&col02#1&1#{4d1e55b2}"));
        assert!(hosts_own(
            r"\\?\HID#VID_1209&PID_52B3&Col01#1&2d595ca7&0&0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}"
        ));
        assert!(!hosts_own(
            r"\\?\HID#VID_046D&PID_C08B&MI_00#7&1#{378de44c}"
        ));
        assert!(!hosts_own(""), "an unreadable name counts as the PC's own");
    }

    #[test]
    fn device_cache_never_caches_query_errors_and_evicts_on_device_change() {
        let mut cache = DeviceCache::default();
        let handle = 0x1234isize;

        // Transient error (`None`) returns `false` and MUST NOT poison the cache.
        assert!(!cache.is_local(handle, || None));
        assert!(!cache.known.contains_key(&handle));

        // Later successful query of the host's virtual mouse caches `false`.
        assert!(!cache.is_local(handle, || Some(
            r"\\?\HID#VID_1209&PID_52B1&Col01#1&1".to_owned()
        )));
        assert_eq!(cache.known.get(&handle), Some(&false));

        // Unrelated message does not evict; GIDC_REMOVAL evicts so a reused handle re-queries.
        cache.handle_device_change(0, handle);
        assert_eq!(cache.known.get(&handle), Some(&false));
        cache.handle_device_change(GIDC_REMOVAL as usize, handle);
        assert!(!cache.known.contains_key(&handle));

        // Same handle value reused by a physical local mouse resolves to `true` and caches it.
        assert!(cache.is_local(handle, || Some(
            r"\\?\HID#VID_046D&PID_C08B&MI_00#7&1".to_owned()
        )));
        assert_eq!(cache.known.get(&handle), Some(&true));

        // Sent WM_INPUT_DEVICE_CHANGE reposts queued WM_DEVICE_CHANGE_QUEUED for GetMessageW.
        let mut posted = None;
        assert!(queue_device_change_message(
            HWND::default(),
            WM_INPUT_DEVICE_CHANGE,
            WPARAM(GIDC_REMOVAL as usize),
            LPARAM(handle),
            |_, msg, wp, lp| posted = Some((msg, wp.0, lp.0)),
        ));
        assert_eq!(
            posted,
            Some((WM_DEVICE_CHANGE_QUEUED, GIDC_REMOVAL as usize, handle))
        );
        // Once queued, GetMessageW -> handle_device_change evicts the handle.
        if let Some((_, wp, lp)) = posted {
            cache.handle_device_change(wp, lp);
        }
        assert!(!cache.known.contains_key(&handle));
        assert!(!queue_device_change_message(
            HWND::default(),
            WM_DEVICE_CHANGE_QUEUED,
            WPARAM(0),
            LPARAM(0),
            |_, _, _, _| panic!("queued message must fall through to DefWindowProcW"),
        ));
    }

    #[test]
    fn wm_input_throttle_skips_device_lookup_within_notice_window() {
        let t0 = Instant::now();
        let mut last = Some(t0);
        let mut lookups = 0usize;
        let mut notices = 0usize;

        handle_wm_input(
            &mut last,
            t0 + Duration::from_millis(5),
            || {
                lookups += 1;
                true
            },
            || notices += 1,
        );
        assert_eq!(lookups, 0, "throttled WM_INPUT must skip GetRawInputData");
        assert_eq!(notices, 0);

        handle_wm_input(
            &mut last,
            t0 + NOTICE_EVERY,
            || {
                lookups += 1;
                false
            },
            || notices += 1,
        );
        assert_eq!(lookups, 1);
        assert_eq!(notices, 0);
        assert_eq!(last, Some(t0));

        handle_wm_input(
            &mut last,
            t0 + NOTICE_EVERY + Duration::from_millis(1),
            || {
                lookups += 1;
                true
            },
            || notices += 1,
        );
        assert_eq!(lookups, 2);
        assert_eq!(notices, 1);
        assert_eq!(last, Some(t0 + NOTICE_EVERY + Duration::from_millis(1)));
    }

    #[test]
    fn watcher_loop_retries_transient_desktop_switch_errors_and_stops_on_startup_failure() {
        // 1. Initial startup failure exits immediately without retrying.
        let control = (Mutex::new(Control::default()), Condvar::new());
        let mut startup_attempts = 0usize;
        run_watcher_loop(&control, |last, cache| {
            startup_attempts += 1;
            (PumpOutcome::FailedStartup, last, cache)
        });
        assert_eq!(startup_attempts, 1);

        // 2. Desktop-switch transient create_window failure retries and recovers cleanly.
        let control = (Mutex::new(Control::default()), Condvar::new());
        let mut attempts = 0usize;
        run_watcher_loop(&control, |last, cache| {
            attempts += 1;
            let outcome = match attempts {
                1 => PumpOutcome::SwitchDesktop,
                2 => PumpOutcome::FailedTransient {
                    entered_loop: false,
                },
                _ => PumpOutcome::Stopped,
            };
            (outcome, last, cache)
        });
        assert_eq!(attempts, 3);
    }

    #[test]
    fn shared_raw_input_hub_refcounts_subscribers_and_tears_down_only_on_last_drop() {
        use std::sync::atomic::AtomicUsize;

        type SharedSubs = Arc<Mutex<Option<Arc<Mutex<SubscriberTable>>>>>;

        struct FakeRunner {
            stops: Arc<AtomicUsize>,
        }
        impl HubRunner for FakeRunner {
            fn stop(self) {
                self.stops.fetch_add(1, Ordering::AcqRel);
            }
        }

        let hub = Arc::new(RawInputHub::<FakeRunner>::new());
        let starts = Arc::new(AtomicUsize::new(0));
        let stops = Arc::new(AtomicUsize::new(0));
        let active_subs: SharedSubs = Arc::new(Mutex::new(None));

        let start_fn =
            |starts: Arc<AtomicUsize>, stops: Arc<AtomicUsize>, active_subs: SharedSubs| {
                move |subs: Arc<Mutex<SubscriberTable>>,
                      healthy: Arc<AtomicBool>,
                      alive: Arc<AtomicBool>| {
                    starts.fetch_add(1, Ordering::AcqRel);
                    healthy.store(true, Ordering::Release);
                    alive.store(true, Ordering::Release);
                    *active_subs.lock().unwrap() = Some(subs);
                    Ok(FakeRunner { stops })
                }
            };

        let seen1 = Arc::new(Mutex::new(Vec::<RawInputPacket>::new()));
        let seen1_cb = Arc::clone(&seen1);
        let sub1 = hub
            .subscribe(
                Arc::new(move |pkt| seen1_cb.lock().unwrap().push(pkt)),
                None,
                start_fn(
                    Arc::clone(&starts),
                    Arc::clone(&stops),
                    Arc::clone(&active_subs),
                ),
            )
            .expect("first subscriber starts hub");
        assert_eq!(starts.load(Ordering::Acquire), 1);
        assert_eq!(stops.load(Ordering::Acquire), 0);
        assert!(sub1.is_healthy());

        let seen2 = Arc::new(Mutex::new(Vec::<RawInputPacket>::new()));
        let seen2_cb = Arc::clone(&seen2);
        let sub2 = hub
            .subscribe(
                Arc::new(move |pkt| seen2_cb.lock().unwrap().push(pkt)),
                None,
                start_fn(
                    Arc::clone(&starts),
                    Arc::clone(&stops),
                    Arc::clone(&active_subs),
                ),
            )
            .expect("second subscriber attaches without re-registering");
        assert_eq!(starts.load(Ordering::Acquire), 1);
        assert_eq!(stops.load(Ordering::Acquire), 0);
        assert!(sub2.is_healthy());

        let mouse_pkt = RawInputPacket::Mouse {
            has_device: true,
            is_local_device: true,
            button_flags: 0x0001,
            last_x: 5,
            last_y: -2,
            extra_info: 0,
        };
        dispatch_packet(active_subs.lock().unwrap().as_ref().unwrap(), mouse_pkt);
        assert_eq!(seen1.lock().unwrap().len(), 1);
        assert_eq!(seen2.lock().unwrap().len(), 1);

        // Dropping subscriber 1 MUST keep the shared hub alive for subscriber 2.
        drop(sub1);
        assert_eq!(stops.load(Ordering::Acquire), 0);
        assert!(sub2.is_healthy());

        let kb_pkt = RawInputPacket::Keyboard {
            has_device: true,
            is_local_device: true,
            vkey: 0x41,
            flags: 0,
            extra_info: 0,
        };
        dispatch_packet(active_subs.lock().unwrap().as_ref().unwrap(), kb_pkt);
        assert_eq!(seen1.lock().unwrap().len(), 1);
        assert_eq!(seen2.lock().unwrap().len(), 2);

        // Dropping the last subscriber tears down the hub cleanly.
        drop(sub2);
        assert_eq!(stops.load(Ordering::Acquire), 1);

        // A later subscriber starts a fresh hub instance cleanly.
        let sub3 = hub
            .subscribe(
                Arc::new(|_| {}),
                None,
                start_fn(
                    Arc::clone(&starts),
                    Arc::clone(&stops),
                    Arc::clone(&active_subs),
                ),
            )
            .expect("fresh subscriber restarts hub after teardown");
        assert_eq!(starts.load(Ordering::Acquire), 2);
        assert_eq!(stops.load(Ordering::Acquire), 1);
        drop(sub3);
        assert_eq!(stops.load(Ordering::Acquire), 2);
    }

    #[test]
    fn shared_raw_input_hub_recovers_after_unexpected_exit_and_ignores_stale_drop() {
        use std::sync::atomic::AtomicUsize;

        type HubHandles = (
            Arc<Mutex<SubscriberTable>>,
            Arc<AtomicBool>,
            Arc<AtomicBool>,
        );
        type CapturedHub = Arc<Mutex<Option<HubHandles>>>;

        struct FakeRunner {
            stops: Arc<AtomicUsize>,
        }
        impl HubRunner for FakeRunner {
            fn stop(self) {
                self.stops.fetch_add(1, Ordering::AcqRel);
            }
        }

        let hub = Arc::new(RawInputHub::<FakeRunner>::new());
        let starts = Arc::new(AtomicUsize::new(0));
        let stops = Arc::new(AtomicUsize::new(0));
        let unhealthy_hits = Arc::new(AtomicUsize::new(0));
        let captured: CapturedHub = Arc::new(Mutex::new(None));

        let make_starter =
            |starts: Arc<AtomicUsize>, stops: Arc<AtomicUsize>, captured: CapturedHub| {
                move |subs: Arc<Mutex<SubscriberTable>>,
                      healthy: Arc<AtomicBool>,
                      alive: Arc<AtomicBool>| {
                    starts.fetch_add(1, Ordering::AcqRel);
                    healthy.store(true, Ordering::Release);
                    alive.store(true, Ordering::Release);
                    *captured.lock().unwrap() = Some((subs, healthy, alive));
                    Ok(FakeRunner { stops })
                }
            };

        let hits = Arc::clone(&unhealthy_hits);
        let sub1 = hub
            .subscribe(
                Arc::new(|_| {}),
                Some(Arc::new(move || {
                    hits.fetch_add(1, Ordering::AcqRel);
                })),
                make_starter(
                    Arc::clone(&starts),
                    Arc::clone(&stops),
                    Arc::clone(&captured),
                ),
            )
            .expect("sub1");
        assert!(sub1.is_healthy());

        // Simulate unexpected pump exit on hub #1.
        {
            let (subs, healthy, alive) = captured.lock().unwrap().as_ref().unwrap().clone();
            healthy.store(false, Ordering::Release);
            alive.store(false, Ordering::Release);
            notify_unhealthy(&subs);
        }
        assert!(!sub1.is_healthy());
        assert!(!sub1.is_alive());
        assert_eq!(unhealthy_hits.load(Ordering::Acquire), 1);

        // Retry subscriber starts a fresh hub #2 and reaps dead hub #1.
        let sub2 = hub
            .subscribe(
                Arc::new(|_| {}),
                None,
                make_starter(
                    Arc::clone(&starts),
                    Arc::clone(&stops),
                    Arc::clone(&captured),
                ),
            )
            .expect("sub2 recovers cleanly");
        assert_eq!(starts.load(Ordering::Acquire), 2);
        assert_eq!(stops.load(Ordering::Acquire), 1);
        assert!(sub2.is_healthy());

        // Dropping stale sub1 from hub #1 MUST NOT tear down hub #2.
        drop(sub1);
        assert_eq!(stops.load(Ordering::Acquire), 1);
        assert!(sub2.is_healthy());

        // Dropping sub2 tears down hub #2 cleanly.
        drop(sub2);
        assert_eq!(stops.load(Ordering::Acquire), 2);
    }

    #[test]
    fn local_mouse_watch_filter_ignores_keyboard_and_non_local_devices_and_throttles() {
        let t0 = Instant::now();
        let mut last = None;
        let mut calls = 0usize;

        // Keyboard packets never trigger local-mouse takeover.
        handle_local_mouse_packet(
            &mut last,
            t0,
            RawInputPacket::Keyboard {
                has_device: true,
                is_local_device: true,
                vkey: 0x41,
                flags: 0,
                extra_info: 0,
            },
            || calls += 1,
        );
        assert_eq!(calls, 0);

        // SendInput / host virtual HID mouse packets never trigger local-mouse takeover.
        handle_local_mouse_packet(
            &mut last,
            t0,
            RawInputPacket::Mouse {
                has_device: false,
                is_local_device: false,
                button_flags: 1,
                last_x: 10,
                last_y: 0,
                extra_info: 0,
            },
            || calls += 1,
        );
        handle_local_mouse_packet(
            &mut last,
            t0,
            RawInputPacket::Mouse {
                has_device: true,
                is_local_device: false,
                button_flags: 0,
                last_x: 10,
                last_y: 0,
                extra_info: 0,
            },
            || calls += 1,
        );
        assert_eq!(calls, 0);

        // Local physical mouse triggers once, then respects NOTICE_EVERY throttle.
        let local_mouse = RawInputPacket::Mouse {
            has_device: true,
            is_local_device: true,
            button_flags: 0,
            last_x: 3,
            last_y: 0,
            extra_info: 0,
        };
        handle_local_mouse_packet(&mut last, t0, local_mouse, || calls += 1);
        assert_eq!(calls, 1);
        handle_local_mouse_packet(
            &mut last,
            t0 + Duration::from_millis(20),
            local_mouse,
            || calls += 1,
        );
        assert_eq!(calls, 1);
        handle_local_mouse_packet(&mut last, t0 + NOTICE_EVERY, local_mouse, || calls += 1);
        assert_eq!(calls, 2);
    }

    #[test]
    fn initial_desktop_follow_failure_never_publishes_healthy_and_notifies_unhealthy() {
        use std::sync::atomic::AtomicUsize;

        for (label, followed, thread_desk, input_desk) in [
            (
                "follow_input_desktop returned false",
                false,
                Some("Default".to_owned()),
                Some("Default".to_owned()),
            ),
            (
                "active input desktop unreadable",
                true,
                Some("Default".to_owned()),
                None,
            ),
            (
                "thread desktop does not match active input desktop",
                true,
                Some("Default".to_owned()),
                Some("Winlogon".to_owned()),
            ),
        ] {
            let control = (Mutex::new(Control::default()), Condvar::new());
            let subscribers = Mutex::new(SubscriberTable::default());
            let unhealthy_hits = Arc::new(AtomicUsize::new(0));
            let hits = Arc::clone(&unhealthy_hits);
            subscribers.lock().unwrap().insert(
                Arc::new(|_| {}),
                Some(Arc::new(move || {
                    hits.fetch_add(1, Ordering::AcqRel);
                })),
            );
            let healthy = AtomicBool::new(false);
            let mut window_created = false;
            let mut ready_result = None;

            let outcome = run_pump_attempt_with(
                true,
                &control,
                &subscribers,
                &healthy,
                Some(1),
                || followed,
                || thread_desk,
                || input_desk.clone(),
                || -> std::result::Result<(), String> {
                    window_created = true;
                    Ok(())
                },
                |res| ready_result = Some(res),
                |_, _, _| unreachable!("pump loop must not run on wrong desktop"),
                |_| unreachable!("window must not be created on wrong desktop"),
            );

            assert_eq!(outcome, PumpOutcome::FailedStartup, "{label}");
            assert!(
                !window_created,
                "{label}: must not register Raw Input on wrong desktop"
            );
            assert!(
                !healthy.load(Ordering::Acquire),
                "{label}: must never publish healthy = true"
            );
            assert!(
                ready_result.expect("ready callback called").is_err(),
                "{label}: startup must fail closed"
            );
            assert_eq!(
                unhealthy_hits.load(Ordering::Acquire),
                1,
                "{label}: must notify subscribers unhealthy"
            );
        }
    }

    #[test]
    fn desktop_poll_timer_marks_unhealthy_on_inaccessible_or_switched_desktop_and_recovers() {
        use std::sync::atomic::AtomicUsize;

        let control = (Mutex::new(Control::default()), Condvar::new());
        let subscribers = Mutex::new(SubscriberTable::default());
        let unhealthy_hits = Arc::new(AtomicUsize::new(0));
        let hits = Arc::clone(&unhealthy_hits);
        subscribers.lock().unwrap().insert(
            Arc::new(|_| {}),
            Some(Arc::new(move || {
                hits.fetch_add(1, Ordering::AcqRel);
            })),
        );
        let healthy = AtomicBool::new(false);
        let mut attempts = 0usize;
        let mut windows_created = 0usize;
        let mut windows_destroyed = 0usize;

        run_watcher_loop(&control, |last, cache| {
            attempts += 1;
            let outcome = match attempts {
                // Attempt 1 (startup): registers on Default, stays healthy while Default is readable,
                // then immediately marks unhealthy and fires on_unhealthy when desktop becomes unreadable (`None`).
                1 => {
                    let mut polls = [Some("Default"), Some("Default"), None].into_iter();
                    run_pump_attempt_with(
                        true,
                        &control,
                        &subscribers,
                        &healthy,
                        Some(10),
                        || true,
                        || Some("Default".to_owned()),
                        || polls.next().flatten().map(str::to_owned),
                        || {
                            windows_created += 1;
                            Ok(1u32)
                        },
                        |res| assert!(res.is_ok()),
                        |_, attached, check_desktop| {
                            assert_eq!(attached, "Default");
                            assert!(healthy.load(Ordering::Acquire));
                            assert_eq!(check_desktop(), DesktopPollAction::StayHealthy);
                            assert!(healthy.load(Ordering::Acquire));
                            assert_eq!(check_desktop(), DesktopPollAction::DesktopInaccessible);
                            assert!(
                                !healthy.load(Ordering::Acquire),
                                "inaccessible desktop poll must clear healthy immediately"
                            );
                            false
                        },
                        |_| windows_destroyed += 1,
                    )
                }
                // Attempt 2 (retry while desktop is still inaccessible): follow fails -> stays unhealthy,
                // does not create window or publish healthy, and retries.
                2 => {
                    assert_eq!(unhealthy_hits.load(Ordering::Acquire), 1);
                    assert!(!healthy.load(Ordering::Acquire));
                    run_pump_attempt_with(
                        false,
                        &control,
                        &subscribers,
                        &healthy,
                        Some(20),
                        || false,
                        || Some("Default".to_owned()),
                        || None,
                        || -> std::result::Result<u32, String> {
                            panic!("must not create window while follow_input_desktop fails");
                        },
                        |_| {},
                        |_, _, _| panic!("must not enter pump loop while follow fails"),
                        |_| panic!("no window to destroy"),
                    )
                }
                // Attempt 3 (desktop access returns on Default -> healthy restored!),
                // then timer observes switch to Winlogon -> immediately marks unhealthy & fires on_unhealthy.
                3 => {
                    assert!(!healthy.load(Ordering::Acquire));
                    let mut polls = [Some("Default"), Some("Winlogon")].into_iter();
                    run_pump_attempt_with(
                        false,
                        &control,
                        &subscribers,
                        &healthy,
                        Some(30),
                        || true,
                        || Some("Default".to_owned()),
                        || polls.next().flatten().map(str::to_owned),
                        || {
                            windows_created += 1;
                            Ok(3u32)
                        },
                        |res| assert!(res.is_ok()),
                        |_, attached, check_desktop| {
                            assert_eq!(attached, "Default");
                            assert!(
                                healthy.load(Ordering::Acquire),
                                "healthy must recover once follow + registration succeed"
                            );
                            assert_eq!(check_desktop(), DesktopPollAction::SwitchDesktop);
                            assert!(!healthy.load(Ordering::Acquire));
                            true
                        },
                        |_| windows_destroyed += 1,
                    )
                }
                // Attempt 4 (follows Winlogon successfully -> healthy restored, then stops cleanly).
                _ => {
                    assert_eq!(unhealthy_hits.load(Ordering::Acquire), 2);
                    assert!(!healthy.load(Ordering::Acquire));
                    run_pump_attempt_with(
                        false,
                        &control,
                        &subscribers,
                        &healthy,
                        Some(40),
                        || true,
                        || Some("Winlogon".to_owned()),
                        || Some("Winlogon".to_owned()),
                        || {
                            windows_created += 1;
                            Ok(4u32)
                        },
                        |res| assert!(res.is_ok()),
                        |_, attached, check_desktop| {
                            assert_eq!(attached, "Winlogon");
                            assert!(healthy.load(Ordering::Acquire));
                            assert_eq!(check_desktop(), DesktopPollAction::StayHealthy);
                            control.0.lock().unwrap().stopped = true;
                            false
                        },
                        |_| windows_destroyed += 1,
                    )
                }
            };
            (outcome, last, cache)
        });

        assert_eq!(attempts, 4);
        assert_eq!(windows_created, 3);
        assert_eq!(windows_destroyed, 3);
        assert_eq!(unhealthy_hits.load(Ordering::Acquire), 2);
        assert!(!healthy.load(Ordering::Acquire));
    }
}
