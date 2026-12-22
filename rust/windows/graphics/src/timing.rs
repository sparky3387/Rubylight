//! Windows high-resolution waitable timers, event signals, and console display-awake guards.

use anyhow::Result;
use std::{
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        System::{Power::*, Threading::*},
    },
    core::PCWSTR,
};

/// Paced waits start with this wake lead and never exceed the maximum.
const PACED_LEAD_INITIAL_US: u32 = 300;
const PACED_LEAD_MAX_US: u32 = 1000;
/// One high-resolution waitable timer per media worker. Packet pacing must not
/// pay the coarse scheduler tick for every UDP datagram. The second field is
/// the measured wake lateness of paced waits, in microseconds.
pub struct Timer(HANDLE, AtomicU32);
/// Each capture consumer owns a separate unnamed event. Resetting it cannot
/// consume another client's notification, and publishing before a wait is safe.
pub struct Signal {
    handle: HANDLE,
    state: Mutex<()>,
    signaled: AtomicBool,
    external: AtomicBool,
}
/// Keep capture's display awake, as the C++ host does. The request belongs to
/// this thread and must be restored on the same thread, after capture ends.
pub struct DisplayAwake {
    previous: EXECUTION_STATE,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}
/// Pure console-session decision: the process is in the console session only
/// when its session id equals the active console session id. `u32::MAX`
/// means there is no console session and never matches, not even a process
/// reporting `u32::MAX`.
fn is_console_session(process_session: u32, console_session: u32) -> bool {
    console_session != u32::MAX && console_session == process_session
}
/// Whether this process runs in the active physical console session. A display-required
/// request from a Remote Desktop session would hold the console user's monitor on for the
/// whole stream (#265), so capture only asks for it in the console session. Query failure
/// fails open (the request behaves as before).
fn in_console_session() -> bool {
    // SAFETY: plain queries by value, no pointers to borrowed data beyond the out-param.
    unsafe {
        let mut session = 0u32;
        if windows::Win32::System::RemoteDesktop::ProcessIdToSessionId(
            GetCurrentProcessId(),
            &mut session,
        )
        .is_err()
        {
            return true;
        }
        is_console_session(
            session,
            windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId(),
        )
    }
}

impl DisplayAwake {
    pub fn enter() -> Result<Self> {
        let required = ES_CONTINUOUS
            | if in_console_session() {
                ES_DISPLAY_REQUIRED
            } else {
                EXECUTION_STATE(0)
            };
        // SAFETY: SetThreadExecutionState takes only flags by value and affects only this thread.
        let previous = unsafe { SetThreadExecutionState(required) };
        anyhow::ensure!(
            previous.0 != 0,
            "Windows rejected the display-awake request"
        );
        let guard = Self {
            previous,
            _thread: std::marker::PhantomData,
        };
        // Preserve any other requirement already owned by this thread, e.g.
        // a caller keeping the system awake. Drop also handles this error path.
        if previous & !required != EXECUTION_STATE(0) {
            anyhow::ensure!(
                // SAFETY: Flags only, by value; this changes only the calling thread's execution
                // state.
                unsafe { SetThreadExecutionState(previous | required) }.0 != 0,
                "Windows rejected the combined execution-state request"
            );
        }
        Ok(guard)
    }
}
impl Drop for DisplayAwake {
    fn drop(&mut self) {
        // SAFETY: Flags only; the guard is !Send, so this restores the state on the thread that set
        // it.
        unsafe {
            SetThreadExecutionState(self.previous | ES_CONTINUOUS);
        }
    }
}
// Windows event operations are thread-safe; ownership keeps the handle alive.
// SAFETY: Signal owns its event handle until Drop, and event calls may come from any thread.
unsafe impl Send for Signal {}
// SAFETY: SetEvent, ResetEvent and waits are thread-safe kernel calls, and none needs `&mut self`.
unsafe impl Sync for Signal {}
impl Signal {
    pub fn new() -> Result<Self> {
        // SAFETY: Null attributes and name create a new unnamed event; Signal owns the handle and
        // closes it only in Drop.
        let handle = unsafe { CreateEventW(None, true, false, PCWSTR::null())? };
        Ok(Self {
            handle,
            state: Mutex::new(()),
            signaled: AtomicBool::new(false),
            external: AtomicBool::new(false),
        })
    }
    pub fn set(&self) -> Result<()> {
        let _guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: `self.handle` is the event this Signal owns, open until Drop.
        unsafe {
            SetEvent(self.handle)?;
        }
        self.signaled.store(true, Ordering::Release);
        Ok(())
    }
    /// The event, to hand to another process or external Win32/GPU API.
    /// Once shared, [`Self::is_set`] falls back to querying the kernel event directly.
    pub(crate) fn raw(&self) -> HANDLE {
        self.external.store(true, Ordering::Release);
        self.handle
    }
    /// Whether the event is set, without waiting.
    pub(crate) fn is_set(&self) -> bool {
        if !self.external.load(Ordering::Acquire) {
            return self.signaled.load(Ordering::Acquire);
        }
        // SAFETY: `self.handle` is the event this Signal owns, open until Drop; a
        // zero timeout only reads its state.
        unsafe { WaitForSingleObject(self.handle, 0) == WAIT_OBJECT_0 }
    }
    /// Reset while holding the protected capture-image lock, before waiting.
    pub fn reset(&self) -> Result<()> {
        let _guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: `self.handle` is the event this Signal owns, open until Drop.
        unsafe {
            ResetEvent(self.handle)?;
        }
        self.signaled.store(false, Ordering::Release);
        Ok(())
    }
}
impl Drop for Signal {
    fn drop(&mut self) {
        // SAFETY: `self.handle` is owned by this Signal and closed exactly once, here.
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}
impl Timer {
    pub fn new() -> Result<Self> {
        // SAFETY: Null attributes and name create a new unnamed timer; Timer owns the handle and
        // closes it only in Drop.
        unsafe {
            let timer = CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0))?;
            Ok(Self(timer, AtomicU32::new(PACED_LEAD_INITIAL_US)))
        }
    }
    pub fn until(&self, deadline: Instant) {
        if self.wait_until(deadline, &[], arm_timer).is_err() {
            // A failed kernel wait must not turn a busy media worker into a spin loop.
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        }
    }
    /// A deadline wait that never returns early and avoids 500–1000 µs Windows timer
    /// overshoot on high-refresh (240–1000 Hz) streams by waking up to 600 µs early and
    /// spinning briefly on the monotonic QPC clock until `deadline`. Packet pacing uses
    /// `until_paced` instead: a yielding tail measured slower than the timer beside
    /// CPU-bound threads (`examples/pace_probe.rs`).
    pub fn until_precise(&self, deadline: Instant) {
        const SPIN_LEAD: Duration = Duration::from_micros(600);
        if let Some(wake) = deadline.checked_sub(SPIN_LEAD)
            && Instant::now() < wake
        {
            self.until(wake);
        }
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
    }
    /// Packet pacing without spinning: arm the timer early by the wake
    /// lateness this timer has measured (an average, at most 1 ms), so wakes
    /// land on the deadline on average. Returns up to that lead early; the
    /// pacer's accumulated deadline keeps the average rate exact, and an early
    /// send earns no extra credit.
    pub fn until_paced(&self, deadline: Instant) {
        let _ = self.wait_paced(deadline, None);
    }
    pub fn until_paced_or_signal(&self, deadline: Instant, signal: &Signal) -> Result<bool> {
        self.wait_paced(deadline, Some(signal))
    }
    fn wait_paced(&self, deadline: Instant, signal: Option<&Signal>) -> Result<bool> {
        let now = Instant::now();
        let lead_us = self.1.load(Ordering::Relaxed);
        let lead = Duration::from_micros(u64::from(lead_us));
        let Some(target) = deadline.checked_sub(lead) else {
            return Ok(false);
        };
        if target <= now {
            return Ok(false);
        }
        if let Some(signal) = signal {
            if self.until_or_signal(target, signal)? {
                return Ok(true);
            }
        } else {
            self.until(target);
        }
        let late = Instant::now()
            .saturating_duration_since(target)
            .as_micros()
            .min(u128::from(u32::MAX)) as u32;
        self.1.store(paced_lead(lead_us, late), Ordering::Relaxed);
        Ok(false)
    }
    /// Frame claims remain interruptible throughout their timer wait, and the
    /// last 400 µs spin on the monotonic QPC clock until `deadline` instead of
    /// waiting out Windows' 500–1000 µs timer overshoot. A signal arriving in
    /// the tail still ends the claim.
    pub fn until_or_signal_precise(&self, deadline: Instant, signal: &Signal) -> Result<bool> {
        const SPIN_LEAD: Duration = Duration::from_micros(400);
        if let Some(wake) = deadline.checked_sub(SPIN_LEAD)
            && Instant::now() < wake
            && self.until_or_signal(wake, signal)?
        {
            return Ok(true);
        }
        while Instant::now() < deadline {
            if signal.is_set() {
                return Ok(true);
            }
            std::hint::spin_loop();
        }
        Ok(signal.is_set())
    }
    /// Wait for capture or the precise encoder/static-frame deadline, without
    /// a coarse condition-variable timeout or a polling/spinning thread.
    pub fn until_or_signal(&self, deadline: Instant, signal: &Signal) -> Result<bool> {
        self.wait_until(deadline, &[signal], arm_timer)
    }
    /// Wait for `signal`, `extra` (such as an encoder's output event) or the
    /// deadline; true when either event ended the wait.
    pub fn until_or_signals(
        &self,
        deadline: Instant,
        signal: &Signal,
        extra: Option<&Signal>,
    ) -> Result<bool> {
        match extra {
            Some(extra) => self.wait_until(deadline, &[signal, extra], arm_timer),
            None => self.wait_until(deadline, &[signal], arm_timer),
        }
    }
    /// A deadline wait that `event`, when there is one, ends early.
    pub fn until_or_event(&self, deadline: Instant, event: Option<&Signal>) -> Result<bool> {
        match event {
            Some(event) => self.wait_until(deadline, &[event], arm_timer),
            None => {
                self.until(deadline);
                Ok(false)
            }
        }
    }
    /// Waits for the first of `signals` (lower indices win a tie) or the
    /// deadline; true when a signal ended the wait.
    fn wait_until(
        &self,
        deadline: Instant,
        signals: &[&Signal],
        arm: impl Fn(HANDLE, &i64) -> windows::core::Result<()>,
    ) -> Result<bool> {
        let mut handles = [HANDLE::default(); 3];
        for (handle, signal) in handles.iter_mut().zip(signals) {
            *handle = signal.handle;
        }
        anyhow::ensure!(signals.len() < handles.len(), "too many wait signals");
        let count = signals.len();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(false);
            }
            // Round up so converting to Windows' 100 ns units never expires early.
            let ticks = -(remaining.as_nanos().div_ceil(100).min(i64::MAX as u128) as i64);
            let armed = arm(self.0, &ticks).is_ok();
            // SAFETY: Every handle stays open for its owner's borrow. Signals come first so a
            // simultaneous deadline and recovery notification preserves the notification.
            // When the high-res timer is armed, wait with INFINITE so Windows does not arm a
            // second coarse millisecond timer alongside it.
            let result = unsafe {
                match (armed, count) {
                    (true, 0) => WaitForSingleObject(self.0, INFINITE),
                    (true, _) => {
                        handles[count] = self.0;
                        WaitForMultipleObjects(&handles[..=count], false, INFINITE)
                    }
                    // A timer unavailable after creation must still allow capture/recovery to
                    // interrupt its fallback wait; do not replace this with an ordinary sleep.
                    (false, 1..) => {
                        let timeout = remaining
                            .as_nanos()
                            .div_ceil(1_000_000)
                            .min(u128::from(u32::MAX - 1))
                            as u32;
                        WaitForMultipleObjects(&handles[..count], false, timeout)
                    }
                    (false, 0) => {
                        std::thread::sleep(remaining);
                        WAIT_TIMEOUT
                    }
                }
            };
            // WAIT_OBJECT_0 is 0: the first `count` results are the signals.
            if result.0 < WAIT_OBJECT_0.0 + count as u32 {
                return Ok(true);
            }
            if result != WAIT_TIMEOUT && !(armed && result.0 == WAIT_OBJECT_0.0 + count as u32) {
                return Err(windows::core::Error::from_thread().into());
            }
            // Recheck the monotonic deadline after an early timer or bounded timeout.
        }
    }
}
/// Sub-millisecond-safe wait on the calling thread using a high-resolution
/// waitable timer. Workstation polling loops use this instead of
/// `std::thread::sleep`, which rounds short waits to the coarse system timer
/// tick whenever the process has not raised its timer resolution.
pub fn wait(duration: Duration) {
    thread_local! {
        static TIMER: Option<Timer> = Timer::new().ok();
    }
    TIMER.with(|timer| match timer {
        Some(timer) => timer.until(Instant::now() + duration),
        None => std::thread::sleep(duration),
    });
}

/// One-eighth exponential average of measured lateness. A single long stall
/// moves the lead by at most 1/8 of the cap.
fn paced_lead(lead: u32, late_us: u32) -> u32 {
    let late = late_us.min(PACED_LEAD_MAX_US);
    ((lead * 7 + late) / 8).min(PACED_LEAD_MAX_US)
}
fn arm_timer(handle: HANDLE, ticks: &i64) -> windows::core::Result<()> {
    // SAFETY: The caller borrows the live timer, ticks outlives the call, and no completion
    // routine is registered.
    unsafe { SetWaitableTimer(handle, ticks, 0, None, None, false) }
}
impl Drop for Timer {
    fn drop(&mut self) {
        // SAFETY: `self.0` is owned by this Timer and closed exactly once, here.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
/// Process-wide CPU priority, power-throttling opt-out, and 1 ms timer
/// resolution while any session (video stream, controller-only, or mic-only)
/// is active. Refcounted so overlapping control and media scopes do not
/// prematurely drop `HIGH_PRIORITY_CLASS` back to `NORMAL_PRIORITY_CLASS`.
pub struct ProcessPriorityScope(());
#[derive(Default)]
struct ProcessPriority {
    count: usize,
    priority: u32,
    power: Option<PROCESS_POWER_THROTTLING_STATE>,
}
static PROCESS_PRIORITY: std::sync::Mutex<ProcessPriority> =
    std::sync::Mutex::new(ProcessPriority {
        count: 0,
        priority: 0,
        power: None,
    });
impl ProcessPriorityScope {
    pub fn enter() -> Self {
        let mut state = PROCESS_PRIORITY.lock().unwrap();
        if state.count == 0 {
            // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing, and the
            // other calls take only plain values or live locals.
            unsafe {
                let process = GetCurrentProcess();
                let mut power = PROCESS_POWER_THROTTLING_STATE {
                    Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                    ..Default::default()
                };
                if GetProcessInformation(
                    process,
                    ProcessPowerThrottling,
                    (&mut power as *mut PROCESS_POWER_THROTTLING_STATE).cast(),
                    size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
                )
                .is_ok()
                {
                    state.power = Some(power);
                }
                disable_power_throttling();
                let _ = windows::Win32::Media::timeBeginPeriod(1);
                state.priority = GetPriorityClass(process);
                if let Err(error) = SetPriorityClass(process, HIGH_PRIORITY_CLASS) {
                    tracing::debug!(%error, "high process priority unavailable");
                }
            }
        }
        state.count += 1;
        Self(())
    }
    /// How many active scopes currently hold elevated process scheduling.
    pub fn active() -> usize {
        PROCESS_PRIORITY.lock().unwrap().count
    }
}
impl Drop for ProcessPriorityScope {
    fn drop(&mut self) {
        let mut state = PROCESS_PRIORITY.lock().unwrap();
        state.count -= 1;
        if state.count == 0 {
            // SAFETY: The process pseudo handle needs no closing, the priority and power state were
            // saved by enter, and the calls take only plain values.
            unsafe {
                let process = GetCurrentProcess();
                if state.priority != 0 {
                    let _ = SetPriorityClass(process, PROCESS_CREATION_FLAGS(state.priority));
                }
                let power = state
                    .power
                    .take()
                    .unwrap_or(PROCESS_POWER_THROTTLING_STATE {
                        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                        ..Default::default()
                    });
                if let Err(error) = SetProcessInformation(
                    process,
                    ProcessPowerThrottling,
                    (&power as *const PROCESS_POWER_THROTTLING_STATE).cast(),
                    size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
                ) {
                    tracing::debug!(%error, "restoring process power throttling failed");
                }
                let _ = windows::Win32::Media::timeEndPeriod(1);
            }
        }
    }
}

/// Process-wide scheduling for the lifetime of at least one stream: a 1 ms
/// system timer, high priority class, and no power throttling. Without the
/// priority class, media threads (base 9 at normal class) wait behind a busy
/// game's threads; PyroWave frames that fill most of a period on the wire then
/// fall to about 58 fps at 144 Hz (issue #42, 2.5.6-2.5.8). Without these,
/// driver waits (an AMF output query, a DXGI acquire) and Windows 11 timer
/// coalescing can add a scheduler tick to a frame. Like the C++ host it also
/// schedules the compositor under MMCSS, puts connected Wi-Fi adapters in
/// media streaming mode, and turns on Mouse Keys when no mouse is connected,
/// because Windows otherwise hides the cursor the stream should show.
/// Restored after the last stream.
pub struct StreamingScope(());
#[derive(Default)]
struct Streams {
    count: usize,
    process_priority: Option<ProcessPriorityScope>,
    /// Optional Wi-Fi media streaming guard returned by the host on stream start.
    wlan: Option<Box<dyn Send>>,
    /// Mouse Keys as they were before the first stream turned them on.
    mouse_keys: Option<windows::Win32::UI::Accessibility::MOUSEKEYS>,
}
static STREAMS: std::sync::Mutex<Streams> = std::sync::Mutex::new(Streams {
    count: 0,
    process_priority: None,
    wlan: None,
    mouse_keys: None,
});
/// `uiParam` size required by `SystemParametersInfoW(SPI_GETMOUSEKEYS / SPI_SETMOUSEKEYS)`.
const fn mouse_keys_spi_size() -> u32 {
    size_of::<windows::Win32::UI::Accessibility::MOUSEKEYS>() as u32
}

/// Mouse Keys on, when Windows has no mouse and would hide the cursor;
/// returns the previous settings to restore.
fn force_cursor() -> Option<windows::Win32::UI::Accessibility::MOUSEKEYS> {
    use windows::Win32::UI::{Accessibility::*, WindowsAndMessaging::*};
    // SAFETY: Both MOUSEKEYS are locals with cbSize set, and they outlive the SystemParametersInfoW
    // calls that read and write them.
    unsafe {
        if GetSystemMetrics(SM_MOUSEPRESENT) != 0 {
            return None;
        }
        let size = mouse_keys_spi_size();
        let mut previous = MOUSEKEYS {
            cbSize: size,
            ..Default::default()
        };
        let mut enabled = MOUSEKEYS {
            cbSize: size,
            dwFlags: MKF_MOUSEKEYSON | MKF_AVAILABLE,
            iMaxSpeed: 10,
            iTimeToMaxSpeed: 1000,
            ..Default::default()
        };
        let result = SystemParametersInfoW(
            SPI_GETMOUSEKEYS,
            size,
            Some((&mut previous as *mut MOUSEKEYS).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .and_then(|()| {
            SystemParametersInfoW(
                SPI_SETMOUSEKEYS,
                size,
                Some((&mut enabled as *mut MOUSEKEYS).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        });
        match result {
            Ok(()) => {
                tracing::info!(
                    "no mouse connected; Mouse Keys are on while streaming so the cursor shows"
                );
                Some(previous)
            }
            Err(error) => {
                tracing::warn!(%error, "no mouse connected and Mouse Keys could not be turned on; the cursor may stay hidden");
                None
            }
        }
    }
}
/// QueryPerformanceFrequency in ticks per second. Zero if unavailable.
pub fn qpc_frequency() -> u64 {
    let mut frequency = 0i64;
    // SAFETY: writes only to the live local.
    let ok = unsafe {
        windows::Win32::System::Performance::QueryPerformanceFrequency(&mut frequency).is_ok()
    };
    if ok && frequency > 0 {
        frequency as u64
    } else {
        0
    }
}
/// QueryPerformanceCounter in milliseconds, the clock the Windows test receiver reads as
/// `clock_ms()`. Zero if the counter is unavailable.
pub fn qpc_ms() -> f64 {
    let (mut ticks, mut frequency) = (0, 0);
    // SAFETY: both calls write only to the live locals.
    let ok = unsafe {
        windows::Win32::System::Performance::QueryPerformanceCounter(&mut ticks).is_ok()
            && windows::Win32::System::Performance::QueryPerformanceFrequency(&mut frequency)
                .is_ok()
    };
    if ok && frequency > 0 {
        ticks as f64 * 1000. / frequency as f64
    } else {
        0.
    }
}
fn disable_power_throttling_with<E>(
    mut apply: impl FnMut(&PROCESS_POWER_THROTTLING_STATE) -> std::result::Result<(), E>,
) -> std::result::Result<u32, E> {
    let combined = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        StateMask: 0,
    };
    if apply(&combined).is_ok() {
        return Ok(combined.ControlMask);
    }
    // Windows 10 rejects Win11's IGNORE_TIMER_RESOLUTION bit with ERROR_INVALID_PARAMETER;
    // retry EXECUTION_SPEED alone so Win10 hosts still opt out of EcoQoS CPU throttling.
    let speed_only = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    apply(&speed_only)?;
    Ok(speed_only.ControlMask)
}
/// Windows 11 otherwise ignores timer requests from a process without a
/// visible window, and may run it on efficiency cores: the host, and the
/// capture helper in the user's session.
pub fn disable_power_throttling() {
    if let Err(error) = disable_power_throttling_with(|state| {
        // SAFETY: `state` is an initialised local that outlives the call, the size passed is its
        // size, and GetCurrentProcess returns a pseudo handle.
        unsafe {
            SetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                (state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        }
    }) {
        tracing::debug!(%error, "power throttling opt-out unavailable");
    }
}
impl StreamingScope {
    pub fn enter() -> Self {
        Self::enter_with(|| None)
    }
    /// Enter a streaming scope; `on_first` runs once when the first active stream enters
    /// and its guard is dropped when the last active stream leaves (used for Wi-Fi scan mode).
    pub fn enter_with(on_first: impl FnOnce() -> Option<Box<dyn Send>>) -> Self {
        let mut streams = STREAMS.lock().unwrap();
        if streams.count == 0 {
            // A reconnect may reuse capture after the last stream restored the process priority.
            if let Err(error) = crate::gpu_priority::resume() {
                tracing::debug!(%error, "resuming GPU process scheduling failed");
            }
            // SAFETY: DwmEnableMMCSS takes only a BOOL.
            unsafe {
                let _ = windows::Win32::Graphics::Dwm::DwmEnableMMCSS(true);
            }
            streams.wlan = on_first();
            if streams.mouse_keys.is_none() {
                streams.mouse_keys = force_cursor();
            }
            streams.process_priority = Some(ProcessPriorityScope::enter());
        }
        streams.count += 1;
        Self(())
    }
    /// How many streams hold a scope now.
    pub fn active() -> usize {
        STREAMS.lock().unwrap().count
    }
}
impl Drop for StreamingScope {
    fn drop(&mut self) {
        let mut streams = STREAMS.lock().unwrap();
        streams.count -= 1;
        if streams.count == 0 {
            streams.process_priority = None;
            // SAFETY: GPU priority restore and DwmEnableMMCSS take only plain values.
            unsafe {
                if let Err(error) = crate::gpu_priority::restore() {
                    tracing::debug!(%error, "restoring GPU process scheduling failed");
                }
                let _ = windows::Win32::Graphics::Dwm::DwmEnableMMCSS(false);
            }
            drop(streams.wlan.take());
            // Keep the original settings until they are back, as the C++ host does.
            if let Some(mut previous) = streams.mouse_keys
                // SAFETY: `previous` is a local MOUSEKEYS, its cbSize set by force_cursor, that
                // outlives the call.
                && unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
                        windows::Win32::UI::WindowsAndMessaging::SPI_SETMOUSEKEYS,
                        mouse_keys_spi_size(),
                        Some(
                            (&mut previous as *mut windows::Win32::UI::Accessibility::MOUSEKEYS)
                                .cast(),
                        ),
                        windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(
                            0,
                        ),
                    )
                }
                .is_ok()
            {
                streams.mouse_keys = None;
            }
        }
    }
}
#[cfg(test)]
mod tests;

#[cfg(test)]
mod signal_tests {
    use super::*;

    #[test]
    fn signal_is_set_uses_atomic_fast_path_and_falls_back_after_raw() -> Result<()> {
        let signal = Signal::new()?;
        assert!(!signal.external.load(Ordering::Acquire));
        assert!(!signal.is_set());

        signal.set()?;
        assert!(signal.is_set());
        assert!(!signal.external.load(Ordering::Acquire));

        signal.reset()?;
        assert!(!signal.is_set());

        // Handing out the raw handle enables the kernel WaitForSingleObject fallback so
        // external Win32/GPU setters and resetters are observed accurately.
        let handle = signal.raw();
        assert!(signal.external.load(Ordering::Acquire));
        assert!(!signal.is_set());

        // SAFETY: `handle` is owned by `signal`, which remains alive for this test.
        unsafe {
            SetEvent(handle)?;
        }
        assert!(
            !signal.signaled.load(Ordering::Acquire),
            "atomic mirror was not touched by external SetEvent"
        );
        assert!(
            signal.is_set(),
            "is_set must observe external SetEvent via WaitForSingleObject fallback"
        );

        // SAFETY: `handle` is owned by `signal`, which remains alive for this test.
        unsafe {
            ResetEvent(handle)?;
        }
        assert!(
            !signal.is_set(),
            "is_set must observe external ResetEvent via WaitForSingleObject fallback"
        );

        // Rust set()/reset() remain consistent with the fallback path after raw().
        signal.set()?;
        assert!(signal.is_set());
        signal.reset()?;
        assert!(!signal.is_set());
        Ok(())
    }

    #[test]
    fn concurrent_set_and_reset_never_desync_atomic_mirror_from_kernel_event() -> Result<()> {
        let signal = std::sync::Arc::new(Signal::new()?);
        for _ in 0..64 {
            let s1 = signal.clone();
            let s2 = signal.clone();
            let t1 = std::thread::spawn(move || -> Result<()> {
                for _ in 0..200 {
                    s1.set()?;
                }
                Ok(())
            });
            let t2 = std::thread::spawn(move || -> Result<()> {
                for _ in 0..200 {
                    s2.reset()?;
                }
                Ok(())
            });
            t1.join().unwrap()?;
            t2.join().unwrap()?;
            // SAFETY: `signal.handle` is owned by `signal`, which remains alive for this test.
            let kernel_set = unsafe { WaitForSingleObject(signal.handle, 0) == WAIT_OBJECT_0 };
            assert_eq!(
                signal.is_set(),
                kernel_set,
                "lock-free atomic mirror must match the kernel event after concurrent set/reset"
            );
        }
        Ok(())
    }
}
