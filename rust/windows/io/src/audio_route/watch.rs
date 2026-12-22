//! Event-driven background retry for audio defaults that could not be restored at
//! stream end (for example, an HDMI TV/receiver that was powered off while Windows
//! kept `Steam Streaming Speakers` as default, issue #200).
//!
//! When no audio restore journal is pending, the watcher thread parks indefinitely
//! with no `IMMNotificationClient` callback registered and zero CPU/timer cost.
//! Once a restore fails (or starts pending on boot), the watcher registers
//! `EndpointWatch`, debounces endpoint arrivals/state changes/manual default
//! switches, retries recovery, clears crash-recovery hooks on success, and drops
//! the listener as soon as no pending journal remains.

use super::{
    has_pending_playback, hooks,
    microphone::{microphone_pending, recover_microphone_quiet_report},
    notify::EndpointWatch,
    recover_quiet_report,
};
use anyhow::Result;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle, Thread},
    time::{Duration, Instant},
};

/// Coalesce rapid HDMI/EDID audio endpoint bursts into a single restore pass.
const DEBOUNCE: Duration = Duration::from_millis(250);
/// Graduated settle retry delays after a display/endpoint transition or event
/// (~15.75 s total) before falling back to `SAFETY_POLL`. HDMI/GPU audio
/// endpoints often take 1.5-4 s after display wake to pass EDID/ELD handshake
/// and accept `IPolicyConfig::SetDefaultEndpoint`, frequently without a second
/// `IMMNotificationClient` notification event.
const SETTLE_SCHEDULE: &[Duration] = &[
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];
/// Safety-net poll while a restore is pending in case Windows missed an endpoint
/// event or a stream was active when the endpoint returned.
const SAFETY_POLL: Duration = Duration::from_secs(30);
/// Ignore `OnDefaultDeviceChanged` echoes shortly after a failed recovery pass
/// that invoked `IPolicyConfig::SetDefaultEndpoint`, so Windows' own asynchronous
/// default-change notifications cannot cancel `SETTLE_SCHEDULE` backoff and
/// retrigger a 250 ms retry loop (#259).
const SELF_ECHO_COOLDOWN: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoverOutcome {
    /// No pending playback or microphone restore remains.
    Resolved,
    /// Still pending; this pass did not invoke `SetDefaultEndpoint`.
    PendingNoSwitch,
    /// Still pending; this pass invoked `SetDefaultEndpoint`, which causes
    /// Windows to emit asynchronous `OnDefaultDeviceChanged` notifications.
    PendingAttemptedSwitch,
}

struct WatchSignal {
    pending: AtomicBool,
    transition_fired: AtomicBool,
    event_fired: AtomicBool,
    default_event_fired: AtomicBool,
    ignore_default_until: Mutex<Option<Instant>>,
    resolved_fired: AtomicBool,
    stop: AtomicBool,
    thread: Mutex<Option<Thread>>,
}

impl WatchSignal {
    fn new(initially_pending: bool) -> Self {
        Self {
            pending: AtomicBool::new(initially_pending),
            transition_fired: AtomicBool::new(initially_pending),
            event_fired: AtomicBool::new(false),
            default_event_fired: AtomicBool::new(false),
            ignore_default_until: Mutex::new(None),
            resolved_fired: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            thread: Mutex::new(None),
        }
    }

    fn unpark(&self) {
        if let Some(thread) = self.thread.lock().unwrap().as_ref() {
            thread.unpark();
        }
    }

    fn arm(&self) {
        self.pending.store(true, Ordering::Release);
        self.transition_fired.store(true, Ordering::Release);
        self.unpark();
    }

    fn notify_resolved(&self) {
        self.resolved_fired.store(true, Ordering::Release);
        self.unpark();
    }

    fn notify_endpoint_event(&self) {
        self.event_fired.store(true, Ordering::Release);
        self.unpark();
    }

    fn notify_default_event(&self) {
        let suppressed = self
            .ignore_default_until
            .lock()
            .unwrap()
            .is_some_and(|until| Instant::now() < until);
        if suppressed {
            return;
        }
        self.default_event_fired.store(true, Ordering::Release);
        self.unpark();
    }

    fn has_wake_event(&self) -> bool {
        self.event_fired.load(Ordering::Acquire) || self.default_event_fired.load(Ordering::Acquire)
    }

    fn take_wake_event(&self) -> bool {
        let topology = self.event_fired.swap(false, Ordering::AcqRel);
        let default = self.default_event_fired.swap(false, Ordering::AcqRel);
        topology || default
    }

    fn suppress_self_default_echo(&self, cooldown: Duration) {
        // Set the deadline BEFORE clearing `default_event_fired` so callbacks
        // that fired during `try_recover()` are cleared and callbacks arriving
        // asynchronously right afterward are suppressed on entry.
        if !cooldown.is_zero() {
            *self.ignore_default_until.lock().unwrap() = Some(Instant::now() + cooldown);
        }
        self.default_event_fired.store(false, Ordering::Release);
    }

    fn clear_self_default_echo(&self) {
        *self.ignore_default_until.lock().unwrap() = None;
        self.default_event_fired.store(false, Ordering::Release);
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.unpark();
    }
}

static ACTIVE_WATCH: Mutex<Option<Arc<WatchSignal>>> = Mutex::new(None);

/// Notify the host's pending-audio watcher (if running) that a playback or
/// microphone default restore did not complete and should retry when the
/// previous endpoint returns.
pub(super) fn arm_pending_restore() {
    if let Some(signal) = ACTIVE_WATCH.lock().unwrap().as_ref() {
        signal.arm();
    }
}

/// Wake the host's pending-audio watcher (if running) after a restore succeeds so
/// it can immediately drop its endpoint notification registration and sleep.
pub(super) fn notify_restore_resolved() {
    if let Some(signal) = ACTIVE_WATCH.lock().unwrap().as_ref() {
        signal.notify_resolved();
    }
}

fn has_pending_restore(directory: &Path) -> bool {
    has_pending_playback(directory)
        || microphone_pending(directory)
            .map(|pending| pending.is_some())
            .unwrap_or(false)
}

fn try_recover_once(directory: &Path) -> RecoverOutcome {
    let mut attempted_switch = false;
    if has_pending_playback(directory) {
        let (result, switched) = recover_quiet_report(directory);
        attempted_switch |= switched;
        match result {
            Ok(()) => {
                let _ = hooks::mark_audio(false);
            }
            Err(error) => {
                tracing::debug!(
                    error = %format!("{error:#}"),
                    "deferred playback audio restore still waiting for previous device"
                );
            }
        }
    }
    let mic_pending = microphone_pending(directory)
        .map(|pending| pending.is_some())
        .unwrap_or(false);
    if mic_pending {
        let (result, switched) = recover_microphone_quiet_report(directory);
        attempted_switch |= switched;
        match result {
            Ok(()) => {
                let _ = hooks::mark_microphone(false);
            }
            Err(error) => {
                tracing::debug!(
                    error = %format!("{error:#}"),
                    "deferred microphone restore still waiting for previous device"
                );
            }
        }
    }
    if !has_pending_restore(directory) {
        RecoverOutcome::Resolved
    } else if attempted_switch {
        RecoverOutcome::PendingAttemptedSwitch
    } else {
        RecoverOutcome::PendingNoSwitch
    }
}

struct WatchTimings {
    debounce: Duration,
    settle_schedule: &'static [Duration],
    safety_poll: Duration,
    self_echo_cooldown: Duration,
}

impl Default for WatchTimings {
    fn default() -> Self {
        Self {
            debounce: DEBOUNCE,
            settle_schedule: SETTLE_SCHEDULE,
            safety_poll: SAFETY_POLL,
            self_echo_cooldown: SELF_ECHO_COOLDOWN,
        }
    }
}

/// Background watcher that retries deferred audio/microphone default restores
/// whenever Windows notifies of endpoint arrivals, state changes, or manual
/// default switches. Dropping it stops and joins the watcher thread cleanly.
pub struct PendingRestoreWatch {
    signal: Arc<WatchSignal>,
    join: Option<JoinHandle<()>>,
}

impl PendingRestoreWatch {
    /// Start watching `directory` for pending audio/microphone restores.
    /// When nothing is pending, the thread parks with no COM callbacks active.
    pub fn start(directory: PathBuf) -> Self {
        let initially_pending = has_pending_restore(&directory);
        let signal = Arc::new(WatchSignal::new(initially_pending));
        *ACTIVE_WATCH.lock().unwrap() = Some(signal.clone());
        let thread_signal = signal.clone();
        let join = thread::Builder::new()
            .name("audio-restore-watch".into())
            .spawn(move || {
                *thread_signal.thread.lock().unwrap() = Some(thread::current());
                let _com = match crate::os_helpers::ComGuard::new() {
                    Ok(com) => Some(com),
                    Err(error) => {
                        tracing::warn!(
                            error = %format!("{error:#}"),
                            "audio restore watcher could not initialize COM; falling back to periodic checks"
                        );
                        None
                    }
                };
                run_watch_loop(
                    &thread_signal,
                    WatchTimings::default(),
                    || has_pending_restore(&directory),
                    || try_recover_once(&directory),
                    EndpointWatch::new_restore_watch,
                );
            });
        let join = match join {
            Ok(handle) => Some(handle),
            Err(error) => {
                tracing::warn!(%error, "could not start deferred audio restore watcher thread");
                None
            }
        };
        Self { signal, join }
    }
}

impl Drop for PendingRestoreWatch {
    fn drop(&mut self) {
        {
            let mut active = ACTIVE_WATCH.lock().unwrap();
            if active
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &self.signal))
            {
                *active = None;
            }
        }
        self.signal.stop();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Park until `deadline` elapses or `should_wake()` becomes `true`.
///
/// Checking `Instant::now()` on every wake ensures a pre-armed thread park
/// token (e.g. an `unpark()` that fired while `try_recover()` was running) or
/// a spurious wakeup from `thread::park_timeout` cannot bypass backoff waits.
fn park_until(deadline: Instant, mut should_wake: impl FnMut() -> bool) {
    loop {
        if should_wake() {
            return;
        }
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        thread::park_timeout(deadline.saturating_duration_since(now));
    }
}

/// Coalesce bursty endpoint events until `debounce` elapses quietly, bounded by
/// `4 * debounce`. Uses actual elapsed time (`Instant::now()`) so a pre-armed
/// park token cannot collapse the debounce window to 0 ms.
fn debounce_events(signal: &WatchSignal, debounce: Duration) {
    if debounce.is_zero() {
        return;
    }
    let start = Instant::now();
    let debounce_cap = start + debounce.saturating_mul(4);
    let mut quiet_deadline = start + debounce;
    loop {
        if signal.stop.load(Ordering::Acquire) || signal.resolved_fired.load(Ordering::Acquire) {
            return;
        }
        let now = Instant::now();
        if now >= debounce_cap {
            return;
        }
        if signal.take_wake_event() {
            quiet_deadline = (now + debounce).min(debounce_cap);
        }
        if now >= quiet_deadline {
            return;
        }
        thread::park_timeout(quiet_deadline.saturating_duration_since(now));
    }
}

fn run_watch_loop<W>(
    signal: &Arc<WatchSignal>,
    timings: WatchTimings,
    mut is_pending: impl FnMut() -> bool,
    mut try_recover: impl FnMut() -> RecoverOutcome,
    mut register: impl FnMut(super::notify::Wake, super::notify::Wake) -> Result<W>,
) {
    let mut registration: Option<W> = None;
    let mut settle_index: usize = 0;
    let mut was_pending = false;

    while !signal.stop.load(Ordering::Acquire) {
        let pending = signal.pending.load(Ordering::Acquire) || is_pending();
        if !pending {
            registration = None;
            settle_index = 0;
            was_pending = false;
            signal.transition_fired.store(false, Ordering::Release);
            signal.event_fired.store(false, Ordering::Release);
            signal.clear_self_default_echo();
            signal.resolved_fired.store(false, Ordering::Release);
            if !signal.pending.load(Ordering::Acquire) && !signal.stop.load(Ordering::Acquire) {
                thread::park();
            }
            continue;
        }
        signal.pending.store(true, Ordering::Release);
        if !was_pending {
            was_pending = true;
            settle_index = 0;
        }

        if registration.is_none() {
            let topology_signal = signal.clone();
            let default_signal = signal.clone();
            match register(
                Arc::new(move || topology_signal.notify_endpoint_event()),
                Arc::new(move || default_signal.notify_default_event()),
            ) {
                Ok(watch) => {
                    registration = Some(watch);
                }
                Err(error) => {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        "could not register audio endpoint watcher; retrying on safety poll"
                    );
                }
            }
        }

        signal.resolved_fired.store(false, Ordering::Release);

        if signal.transition_fired.swap(false, Ordering::AcqRel) {
            settle_index = 0;
            *signal.ignore_default_until.lock().unwrap() = None;
        }

        if signal.take_wake_event() {
            // Coalesce bursty HDMI/driver endpoint events before calling Policy.
            // Do NOT blindly overwrite event flags past `debounce_cap`: if a
            // new event arrives late in the coalesce window or past the cap, it
            // stays armed for the next pass instead of being dropped.
            debounce_events(signal, timings.debounce);
            if signal.stop.load(Ordering::Acquire) {
                break;
            }
            settle_index = 0;
        }

        match try_recover() {
            RecoverOutcome::Resolved => {
                tracing::info!("deferred audio default restore completed");
                signal.pending.store(false, Ordering::Release);
                signal.transition_fired.store(false, Ordering::Release);
                signal.resolved_fired.store(false, Ordering::Release);
                signal.clear_self_default_echo();
                registration = None;
                settle_index = 0;
                was_pending = false;
                continue;
            }
            RecoverOutcome::PendingAttemptedSwitch => {
                // `SetDefaultEndpoint` causes Windows to emit `OnDefaultDeviceChanged`
                // asynchronously even when the switch is ignored. Suppress our own
                // default-change echoes so the watcher follows `SETTLE_SCHEDULE` and
                // `SAFETY_POLL` instead of retriggering itself every 250 ms (#259).
                signal.suppress_self_default_echo(timings.self_echo_cooldown);
            }
            RecoverOutcome::PendingNoSwitch => {}
        }

        let delay = if let Some(&delay) = timings.settle_schedule.get(settle_index) {
            settle_index = settle_index.saturating_add(1);
            delay
        } else {
            timings.safety_poll
        };
        let wait_deadline = Instant::now() + delay;
        park_until(wait_deadline, || {
            signal.has_wake_event()
                || signal.transition_fired.load(Ordering::Acquire)
                || signal.resolved_fired.load(Ordering::Acquire)
                || signal.stop.load(Ordering::Acquire)
        });
    }
    drop(registration);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct FakeRegistration {
        active: Arc<AtomicBool>,
    }

    impl Drop for FakeRegistration {
        fn drop(&mut self) {
            self.active.store(false, Ordering::Release);
        }
    }

    #[test]
    fn watcher_registers_only_while_pending_retries_on_event_and_disarms_on_success() {
        let signal = Arc::new(WatchSignal::new(false));
        let registered = Arc::new(AtomicBool::new(false));
        let register_count = Arc::new(AtomicUsize::new(0));
        let recover_attempts = Arc::new(AtomicUsize::new(0));
        let allow_success = Arc::new(AtomicBool::new(false));
        let wake_slot: Arc<Mutex<Option<super::super::notify::Wake>>> = Arc::new(Mutex::new(None));

        let t_signal = signal.clone();
        let t_registered = registered.clone();
        let t_reg_count = register_count.clone();
        let t_attempts = recover_attempts.clone();
        let t_allow = allow_success.clone();
        let t_wake = wake_slot.clone();

        let join = thread::spawn(move || {
            const SCHEDULE: &[Duration] = &[Duration::from_millis(30), Duration::from_millis(60)];
            *t_signal.thread.lock().unwrap() = Some(thread::current());
            let pending_flag = Arc::new(AtomicBool::new(false));
            let p_check = pending_flag.clone();
            run_watch_loop(
                &t_signal,
                WatchTimings {
                    debounce: Duration::from_millis(10),
                    settle_schedule: SCHEDULE,
                    safety_poll: Duration::from_secs(5),
                    self_echo_cooldown: Duration::from_millis(50),
                },
                move || p_check.load(Ordering::Acquire),
                move || {
                    t_attempts.fetch_add(1, Ordering::AcqRel);
                    let ok = t_allow.load(Ordering::Acquire);
                    if ok {
                        pending_flag.store(false, Ordering::Release);
                        RecoverOutcome::Resolved
                    } else {
                        RecoverOutcome::PendingNoSwitch
                    }
                },
                move |wake, _default_wake| {
                    t_reg_count.fetch_add(1, Ordering::AcqRel);
                    t_registered.store(true, Ordering::Release);
                    *t_wake.lock().unwrap() = Some(wake);
                    Ok(FakeRegistration {
                        active: t_registered.clone(),
                    })
                },
            );
        });

        // Give the thread a moment to park idle: no listener should register.
        thread::sleep(Duration::from_millis(30));
        assert!(!registered.load(Ordering::Acquire));
        assert_eq!(register_count.load(Ordering::Acquire), 0);

        // Arm pending restore (e.g. HDMI TV was off at stream end).
        signal.arm();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !registered.load(Ordering::Acquire) || recover_attempts.load(Ordering::Acquire) == 0 {
            assert!(
                Instant::now() < deadline,
                "watcher did not arm and try recovery"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(register_count.load(Ordering::Acquire), 1);

        // Simulate HDMI TV turning back on -> endpoint notification fires.
        allow_success.store(true, Ordering::Release);
        let wake = wake_slot.lock().unwrap().clone().unwrap();
        wake();

        // Watcher retries, succeeds, and drops its endpoint registration.
        let deadline = Instant::now() + Duration::from_secs(2);
        while registered.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "watcher did not disarm after recovery"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!signal.pending.load(Ordering::Acquire));

        signal.stop();
        join.join().unwrap();
    }

    #[test]
    fn graduated_settle_recovers_delayed_hdmi_endpoint_without_second_event() {
        assert_eq!(
            SETTLE_SCHEDULE,
            [
                Duration::from_millis(250),
                Duration::from_millis(500),
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(4),
                Duration::from_secs(8),
            ]
        );
        let signal = Arc::new(WatchSignal::new(false));
        let registered = Arc::new(AtomicBool::new(false));
        let recover_attempts = Arc::new(AtomicUsize::new(0));
        let t_signal = signal.clone();
        let t_registered = registered.clone();
        let t_attempts = recover_attempts.clone();

        let join = thread::spawn(move || {
            const SCHEDULE: &[Duration] = &[
                Duration::from_millis(10),
                Duration::from_millis(20),
                Duration::from_millis(40),
                Duration::from_millis(80),
            ];
            *t_signal.thread.lock().unwrap() = Some(thread::current());
            let pending_flag = Arc::new(AtomicBool::new(true));
            let p_check = pending_flag.clone();
            run_watch_loop(
                &t_signal,
                WatchTimings {
                    debounce: Duration::from_millis(10),
                    settle_schedule: SCHEDULE,
                    safety_poll: Duration::from_secs(30),
                    self_echo_cooldown: Duration::from_millis(50),
                },
                move || p_check.load(Ordering::Acquire),
                move || {
                    let attempt = t_attempts.fetch_add(1, Ordering::AcqRel) + 1;
                    // Succeed only on the 4th attempt (simulating delayed HDMI
                    // endpoint readiness with ZERO IMMNotificationClient events).
                    let ok = attempt >= 4;
                    if ok {
                        pending_flag.store(false, Ordering::Release);
                        RecoverOutcome::Resolved
                    } else {
                        RecoverOutcome::PendingAttemptedSwitch
                    }
                },
                move |_wake, _default_wake| {
                    t_registered.store(true, Ordering::Release);
                    Ok(FakeRegistration {
                        active: t_registered.clone(),
                    })
                },
            );
        });

        thread::sleep(Duration::from_millis(20));
        signal.arm();
        let deadline = Instant::now() + Duration::from_secs(2);
        while registered.load(Ordering::Acquire) || recover_attempts.load(Ordering::Acquire) < 4 {
            assert!(
                Instant::now() < deadline,
                "graduated settle schedule did not recover before safety_poll (attempts={})",
                recover_attempts.load(Ordering::Acquire)
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!signal.pending.load(Ordering::Acquire));
        assert_eq!(recover_attempts.load(Ordering::Acquire), 4);

        signal.stop();
        join.join().unwrap();
    }

    #[test]
    fn events_arriving_during_debounce_are_not_lost_and_recover() {
        let signal = Arc::new(WatchSignal::new(false));
        let registered = Arc::new(AtomicBool::new(false));
        let recover_attempts = Arc::new(AtomicUsize::new(0));
        let allow_success = Arc::new(AtomicBool::new(false));
        let wake_slot: Arc<Mutex<Option<super::super::notify::Wake>>> = Arc::new(Mutex::new(None));

        let t_signal = signal.clone();
        let t_registered = registered.clone();
        let t_attempts = recover_attempts.clone();
        let t_allow = allow_success.clone();
        let t_wake = wake_slot.clone();

        let join = thread::spawn(move || {
            const SCHEDULE: &[Duration] = &[Duration::from_secs(10)];
            *t_signal.thread.lock().unwrap() = Some(thread::current());
            let pending_flag = Arc::new(AtomicBool::new(true));
            let p_check = pending_flag.clone();
            run_watch_loop(
                &t_signal,
                WatchTimings {
                    debounce: Duration::from_millis(25),
                    settle_schedule: SCHEDULE,
                    safety_poll: Duration::from_secs(30),
                    self_echo_cooldown: Duration::from_millis(50),
                },
                move || p_check.load(Ordering::Acquire),
                move || {
                    t_attempts.fetch_add(1, Ordering::AcqRel);
                    let ok = t_allow.load(Ordering::Acquire);
                    if ok {
                        pending_flag.store(false, Ordering::Release);
                        RecoverOutcome::Resolved
                    } else {
                        RecoverOutcome::PendingNoSwitch
                    }
                },
                move |wake, _default_wake| {
                    t_registered.store(true, Ordering::Release);
                    *t_wake.lock().unwrap() = Some(wake);
                    Ok(FakeRegistration {
                        active: t_registered.clone(),
                    })
                },
            );
        });

        thread::sleep(Duration::from_millis(15));
        signal.arm();
        let deadline = Instant::now() + Duration::from_secs(2);
        while recover_attempts.load(Ordering::Acquire) == 0 || wake_slot.lock().unwrap().is_none() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }

        // First endpoint event enters the 25 ms debounce window.
        let wake = wake_slot.lock().unwrap().clone().unwrap();
        wake();
        // A second event arrives mid-debounce once the endpoint becomes ready:
        // it must not be cleared before recovery runs.
        thread::sleep(Duration::from_millis(8));
        allow_success.store(true, Ordering::Release);
        wake();

        let deadline = Instant::now() + Duration::from_secs(2);
        while registered.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "event arriving during debounce was lost"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!signal.pending.load(Ordering::Acquire));

        signal.stop();
        join.join().unwrap();
    }

    #[test]
    fn property_value_changed_does_not_wake_pending_restore_watch() {
        use super::super::notify::EndpointEvents;
        use std::{cell::RefCell, rc::Rc, sync::mpsc};
        use windows::{
            Win32::{
                Foundation::PROPERTYKEY,
                Media::Audio::{DEVICE_STATE_ACTIVE, IMMNotificationClient},
            },
            core::w,
        };

        struct LocalEvents {
            client: Rc<RefCell<Option<IMMNotificationClient>>>,
        }
        impl EndpointEvents for LocalEvents {
            fn register(&self, client: &IMMNotificationClient) -> Result<()> {
                *self.client.borrow_mut() = Some(client.clone());
                Ok(())
            }
            fn unregister(&self, _client: &IMMNotificationClient) -> Result<()> {
                *self.client.borrow_mut() = None;
                Ok(())
            }
        }

        let signal = Arc::new(WatchSignal::new(false));
        let recover_attempts = Arc::new(AtomicUsize::new(0));
        let allow_success = Arc::new(AtomicBool::new(false));
        let (wake_tx, wake_rx) = mpsc::channel();

        let t_signal = signal.clone();
        let t_attempts = recover_attempts.clone();
        let t_allow = allow_success.clone();

        let join = thread::spawn(move || {
            const SCHEDULE: &[Duration] = &[Duration::from_secs(10)];
            *t_signal.thread.lock().unwrap() = Some(thread::current());
            let pending_flag = Arc::new(AtomicBool::new(true));
            let p_check = pending_flag.clone();
            run_watch_loop(
                &t_signal,
                WatchTimings {
                    debounce: Duration::from_millis(10),
                    settle_schedule: SCHEDULE,
                    safety_poll: Duration::from_secs(30),
                    self_echo_cooldown: Duration::from_millis(50),
                },
                move || p_check.load(Ordering::Acquire),
                move || {
                    t_attempts.fetch_add(1, Ordering::AcqRel);
                    let ok = t_allow.load(Ordering::Acquire);
                    if ok {
                        pending_flag.store(false, Ordering::Release);
                        RecoverOutcome::Resolved
                    } else {
                        RecoverOutcome::PendingNoSwitch
                    }
                },
                move |wake, default_wake| {
                    let _ = wake_tx.send((wake, default_wake));
                    Ok(())
                },
            );
        });

        signal.arm();
        let (wake, default_wake) = wake_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("watcher did not register EndpointWatch");
        let held = Rc::new(RefCell::new(None));
        let watch = EndpointWatch::register_restore_watch(
            Box::new(LocalEvents {
                client: held.clone(),
            }),
            wake,
            default_wake,
        )
        .unwrap();
        let client = held.borrow().clone().unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        while recover_attempts.load(Ordering::Acquire) < 1 {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }

        // Fire a burst of OnPropertyValueChanged callbacks (as Windows emits
        // when format/volume changes on Steam Streaming Speakers): must NOT wake.
        let id = w!("{0.0.0.00000000}.{steam}");
        for _ in 0..10 {
            // SAFETY: `id` is a static NUL-terminated string and `client` is live.
            unsafe {
                client
                    .OnPropertyValueChanged(id, PROPERTYKEY::default())
                    .unwrap();
            }
        }
        thread::sleep(Duration::from_millis(60));
        assert_eq!(
            recover_attempts.load(Ordering::Acquire),
            1,
            "OnPropertyValueChanged must not wake PendingRestoreWatch"
        );

        // Device state change (e.g. headset/TV becomes active) DOES wake and recover.
        allow_success.store(true, Ordering::Release);
        // SAFETY: `id` is a static NUL-terminated string and `client` is live.
        unsafe {
            client
                .OnDeviceStateChanged(id, DEVICE_STATE_ACTIVE)
                .unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while signal.pending.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "OnDeviceStateChanged did not wake PendingRestoreWatch"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(recover_attempts.load(Ordering::Acquire), 2);

        drop(client);
        drop(watch);
        signal.stop();
        join.join().unwrap();
    }

    #[test]
    fn pre_armed_unpark_token_does_not_bypass_debounce_or_settle_backoff() {
        let signal = Arc::new(WatchSignal::new(false));
        let timestamps: Arc<Mutex<Vec<Instant>>> = Arc::new(Mutex::new(Vec::new()));
        let wake_slot: Arc<Mutex<Option<super::super::notify::Wake>>> = Arc::new(Mutex::new(None));

        let t_signal = signal.clone();
        let t_timestamps = timestamps.clone();
        let t_wake = wake_slot.clone();

        let debounce = Duration::from_millis(45);
        let join = thread::spawn(move || {
            const SCHEDULE: &[Duration] = &[
                Duration::from_millis(50),
                Duration::from_millis(100),
                Duration::from_millis(200),
            ];
            *t_signal.thread.lock().unwrap() = Some(thread::current());
            let fire_during_first = Arc::new(AtomicBool::new(true));
            let wake_in_recover = t_wake.clone();
            run_watch_loop(
                &t_signal,
                WatchTimings {
                    debounce,
                    settle_schedule: SCHEDULE,
                    safety_poll: Duration::from_secs(30),
                    self_echo_cooldown: Duration::from_millis(50),
                },
                || true,
                move || {
                    t_timestamps.lock().unwrap().push(Instant::now());
                    // Simulate an endpoint event arriving *during* try_recover() on
                    // attempt 1, leaving the thread's park token pre-armed when the
                    // next loop iteration enters debounce.
                    if fire_during_first.swap(false, Ordering::AcqRel)
                        && let Some(wake) = wake_in_recover.lock().unwrap().clone()
                    {
                        wake();
                    }
                    RecoverOutcome::PendingNoSwitch
                },
                move |wake, _default_wake| {
                    *t_wake.lock().unwrap() = Some(wake);
                    Ok(())
                },
            );
        });

        signal.arm();
        // Wait for attempt 1 + debounced attempt 2.
        let deadline = Instant::now() + Duration::from_secs(2);
        while timestamps.lock().unwrap().len() < 2 {
            assert!(Instant::now() < deadline, "debounced retry did not run");
            thread::sleep(Duration::from_millis(5));
        }

        // Attempt 2 must have waited at least the debounce window despite the
        // pre-armed park token left by wake() firing inside attempt 1.
        let gap_1_to_2 = {
            let ts = timestamps.lock().unwrap();
            ts[1].saturating_duration_since(ts[0])
        };
        assert!(
            gap_1_to_2 >= Duration::from_millis(35),
            "pre-armed park token collapsed debounce window to {gap_1_to_2:?}"
        );

        // Now bombard the thread with stray unpark() tokens for 180 ms while
        // SETTLE_SCHEDULE is [50ms, 100ms, 200ms] (so after attempt 2, attempt 3
        // is at +50ms, attempt 4 is at +150ms, attempt 5 is at +350ms).
        // Without elapsed-time enforcement, stray unparks would spin dozens of times.
        let start_bombard = Instant::now();
        while start_bombard.elapsed() < Duration::from_millis(180) {
            signal.unpark();
            thread::sleep(Duration::from_millis(5));
        }

        let ts = timestamps.lock().unwrap().clone();
        signal.stop();
        join.join().unwrap();

        assert!(
            ts.len() <= 5,
            "stray unpark tokens bypassed SETTLE_SCHEDULE backoff: {} attempts in ~225ms ({ts:?})",
            ts.len()
        );
        // Verify consecutive settle gaps after attempt 2 respect backoff (>= 35ms, >= 75ms).
        if ts.len() >= 3 {
            let gap_2_to_3 = ts[2].saturating_duration_since(ts[1]);
            assert!(
                gap_2_to_3 >= Duration::from_millis(35),
                "first settle wait was cut short to {gap_2_to_3:?}"
            );
        }
        if ts.len() >= 4 {
            let gap_3_to_4 = ts[3].saturating_duration_since(ts[2]);
            assert!(
                gap_3_to_4 >= Duration::from_millis(75),
                "second settle wait was cut short to {gap_3_to_4:?}"
            );
        }
    }

    #[test]
    fn self_default_change_echo_after_attempted_switch_respects_backoff_while_external_events_wake()
    {
        let signal = Arc::new(WatchSignal::new(false));
        let attempts = Arc::new(AtomicUsize::new(0));
        let allow_success = Arc::new(AtomicBool::new(false));
        let topology_slot: Arc<Mutex<Option<super::super::notify::Wake>>> =
            Arc::new(Mutex::new(None));
        let default_slot: Arc<Mutex<Option<super::super::notify::Wake>>> =
            Arc::new(Mutex::new(None));

        let t_signal = signal.clone();
        let t_attempts = attempts.clone();
        let t_allow = allow_success.clone();
        let t_topology = topology_slot.clone();
        let t_default = default_slot.clone();

        let join = thread::spawn(move || {
            const SCHEDULE: &[Duration] = &[Duration::from_secs(10)];
            *t_signal.thread.lock().unwrap() = Some(thread::current());
            let pending_flag = Arc::new(AtomicBool::new(true));
            let p_check = pending_flag.clone();
            let default_echo = t_default.clone();
            run_watch_loop(
                &t_signal,
                WatchTimings {
                    debounce: Duration::from_millis(15),
                    settle_schedule: SCHEDULE,
                    safety_poll: Duration::from_secs(30),
                    self_echo_cooldown: Duration::from_millis(80),
                },
                move || p_check.load(Ordering::Acquire),
                move || {
                    t_attempts.fetch_add(1, Ordering::AcqRel);
                    if t_allow.load(Ordering::Acquire) {
                        pending_flag.store(false, Ordering::Release);
                        return RecoverOutcome::Resolved;
                    }
                    // Simulate Windows emitting OnDefaultDeviceChanged during our own
                    // SetDefaultEndpoint call (issue #259).
                    if let Some(wake) = default_echo.lock().unwrap().clone() {
                        wake();
                    }
                    RecoverOutcome::PendingAttemptedSwitch
                },
                move |on_topology, on_default| {
                    *t_topology.lock().unwrap() = Some(on_topology);
                    *t_default.lock().unwrap() = Some(on_default);
                    Ok(())
                },
            );
        });

        signal.arm();
        let deadline = Instant::now() + Duration::from_secs(2);
        while attempts.load(Ordering::Acquire) < 1 || default_slot.lock().unwrap().is_none() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }

        // Fire delayed async OnDefaultDeviceChanged echoes within the 80 ms cooldown:
        // neither the in-call echo nor these delayed echoes may retrigger recovery.
        let on_default = default_slot.lock().unwrap().clone().unwrap();
        thread::sleep(Duration::from_millis(15));
        on_default();
        thread::sleep(Duration::from_millis(15));
        on_default();
        thread::sleep(Duration::from_millis(30));
        assert_eq!(
            attempts.load(Ordering::Acquire),
            1,
            "self-triggered OnDefaultDeviceChanged echoes must not bypass backoff (#259)"
        );

        // Once the self-echo cooldown expires, a manual user default switch DOES wake
        // and resolve the pending restore promptly without waiting for the 10 s settle.
        thread::sleep(Duration::from_millis(45));
        allow_success.store(true, Ordering::Release);
        on_default();
        let deadline = Instant::now() + Duration::from_secs(2);
        while signal.pending.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "external OnDefaultDeviceChanged after cooldown did not wake watcher"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(attempts.load(Ordering::Acquire), 2);
        assert!(topology_slot.lock().unwrap().is_some());

        signal.stop();
        join.join().unwrap();
    }
}
