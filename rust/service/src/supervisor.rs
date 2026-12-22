//! Service supervisor; the child is the Rust streaming executable in the active session.

use crate::{
    process::{Process, Signal},
    tasks,
};
use anyhow::{Context, Result};
use std::{
    ffi::{OsString, c_void},
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{DBG_TERMINATE_PROCESS, ERROR_CALL_NOT_IMPLEMENTED, NO_ERROR},
        System::{
            RemoteDesktop::WTSSESSION_NOTIFICATION,
            Services::{
                RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_POWEREVENT,
                SERVICE_ACCEPT_PRESHUTDOWN, SERVICE_ACCEPT_SESSIONCHANGE, SERVICE_ACCEPT_STOP,
                SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_POWEREVENT,
                SERVICE_CONTROL_PRESHUTDOWN, SERVICE_CONTROL_SESSIONCHANGE,
                SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING,
                SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE,
                SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW,
                SERVICE_WIN32_OWN_PROCESS, SetServiceStatus, StartServiceCtrlDispatcherW,
            },
            WindowsProgramming::QueryUnbiasedInterruptTime,
        },
        UI::WindowsAndMessaging::{
            PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, WTS_CONSOLE_CONNECT, WTS_SESSION_LOGON,
        },
    },
    core::{PCWSTR, PWSTR},
};
/// The service's name, kept from Apollo for migration compatibility; setup
/// and the host use the same (`butterpollo_windows::service::NAME`).
pub const NAME: &str = "ApolloService";
/// The exit code with which the host asks to be started again at once
/// (`butterpollo_windows::service::RESTART_EXIT_CODE`).
pub const RESTART_EXIT_CODE: u32 = 75;

#[derive(Default)]
struct RestartPolicy {
    failures: std::collections::VecDeque<Instant>,
}
/// How long failures count toward the restart cap: five failures inside
/// it mean the host cannot start (or stay up) and restarting it again
/// only churns. A session change resets the count (the user signing in
/// may have fixed what ailed the previous session's host).
const FAILURE_WINDOW: Duration = Duration::from_secs(300);
const FAILURE_CAP: usize = 5;
impl RestartPolicy {
    /// Count one failure (a crash, a Windows termination, a wedged host
    /// the watchdog ended, a launch that failed): the delay before the
    /// next start, or `None` when the cap is reached and restarting
    /// stops. The first failures retry in a second, a run of them in
    /// thirty.
    fn failure(&mut self, now: Instant) -> Option<Duration> {
        self.failures
            .retain(|failure| now.duration_since(*failure) < FAILURE_WINDOW);
        self.failures.push_back(now);
        if self.failures.len() >= FAILURE_CAP {
            None
        } else if self.failures.len() >= 3 {
            Some(Duration::from_secs(30))
        } else {
            Some(Duration::from_secs(1))
        }
    }
    fn exited(&mut self, code: u32, now: Instant) -> Option<Duration> {
        match code {
            // A clean exit stops the service, as it always has.
            0 => None,
            // The host asked for this restart itself; it is not a failure.
            RESTART_EXIT_CODE => Some(Duration::ZERO),
            // Every other ending - a crash or Windows terminating the
            // host - counts the same way toward the cap.
            _ => self.failure(now),
        }
    }
}

/// The restart-limit marker's path in the profile directory
/// (`crate::installed_profile()`, the host's `--config-dir`): the host reads
/// and deletes this same file at startup to surface the give-up once (see
/// `surface_service_restart_limit` in the host's `server.rs`).
fn restart_limit_marker(config: &std::path::Path) -> std::path::PathBuf {
    config.join("service-restart-limit.json")
}

/// Why restarting stopped, recorded for the host to surface at its next
/// start: the marker file in the profile directory says how often the host
/// failed. The give-up breaks the supervision loop, so nothing here revives
/// hosting on its own (no session-change listener remains): only restarting
/// the service itself (or Windows) starts the host again.
fn record_restart_limit(config: &std::path::Path, failures: usize, cause: &str) {
    tracing::error!(
        failures,
        cause,
        "the service host kept failing; the service stops restarting it. Restart the Rubylight service (or Windows) to host again"
    );
    let marker = restart_limit_marker(config);
    let body = format!("{{\"failures\":{failures},\"cause\":{cause:?},\"restarted\":false}}\n");
    if let Err(error) = std::fs::write(&marker, body) {
        tracing::error!(%error, "the restart-limit marker could not be written");
    }
}

/// How long the host's session journal may go without a heartbeat before
/// the host counts as wedged: three of its 60 s beats
/// (`session_state::HEARTBEAT_MS` in the host crate), so a host merely
/// busy for a minute is left alone.
const HEARTBEAT_STALE_MS: u64 = 180_000;

/// The supervisor's view of the host's journal heartbeat: watches the
/// `last_seen_unix_ms` a live session's journal beats with, through the
/// session file the host already writes. Only the states in which the
/// host ticks while a session runs are watched (preparing, launching,
/// streaming, stopping); a suspended or idle host beats nothing and is
/// never declared wedged, and neither is a host with no journal at all.
#[derive(Default)]
struct HeartbeatWatch {
    beat: Option<u64>,
    /// Unbiased active uptime (pauses across sleep/hibernate) when `beat` was first seen while watched.
    unchanged_since: Option<Duration>,
}
impl HeartbeatWatch {
    fn restarted(&mut self) {
        *self = Self::default();
    }
    /// Notes the journal's current beat (`None` for no journal, a journal
    /// without a beat yet, or an unwatched state) and whether the host is
    /// wedged: the same beat, already old, unchanged for the whole stale
    /// window. `now` is unbiased active uptime (pauses during sleep/hibernate),
    /// `now_ms` the wall clock the beat itself uses.
    fn stale(&mut self, beat: Option<u64>, watched: bool, now_ms: u64, now: Duration) -> bool {
        let Some(beat) = beat.filter(|beat| *beat > 0) else {
            self.beat = None;
            self.unchanged_since = None;
            return false;
        };
        if !watched {
            self.beat = Some(beat);
            self.unchanged_since = None;
            return false;
        }
        if self.beat != Some(beat) || self.unchanged_since.is_none() {
            self.beat = Some(beat);
            self.unchanged_since = Some(now);
            return false;
        }
        let unchanged = self.unchanged_since.is_some_and(|since| {
            now.saturating_sub(since) > Duration::from_millis(HEARTBEAT_STALE_MS)
        });
        unchanged && now_ms.saturating_sub(beat) > HEARTBEAT_STALE_MS
    }
}

/// Unbiased active uptime (in `Duration`), which pauses across S3 sleep, Modern
/// Standby, and hibernation so a healthy host resuming after >3 minutes is
/// never mistaken for wedged.
fn unbiased_uptime() -> Duration {
    let mut ticks = 0u64;
    // SAFETY: `ticks` is a live aligned `u64` out-parameter.
    if unsafe { QueryUnbiasedInterruptTime(&mut ticks) }.as_bool() {
        Duration::new(ticks / 10_000_000, ((ticks % 10_000_000) * 100) as u32)
    } else {
        Duration::ZERO
    }
}

/// The host journal's last heartbeat and whether its state is one whose
/// host ticks (`None` when there is no readable journal).
fn journal_beat(config: &std::path::Path) -> Option<(u64, bool)> {
    let bytes = std::fs::read(config.join("session.json")).ok()?;
    let journal: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let beat = journal.get("last_seen_unix_ms")?.as_u64()?;
    let watched = matches!(
        journal.get("state")?.as_str()?,
        "preparing" | "launching" | "streaming" | "stopping"
    );
    Some((beat, watched))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

#[derive(Debug, Default, PartialEq, Eq)]
struct StopTracker {
    checkpoint: u32,
}

impl StopTracker {
    fn next_if_stopping(&mut self, stopping: bool) -> Option<u32> {
        if !stopping {
            return None;
        }
        self.checkpoint = self.checkpoint.saturating_add(1);
        Some(self.checkpoint)
    }

    fn ensure_started(&mut self) -> Option<u32> {
        (self.checkpoint == 0).then(|| {
            self.checkpoint = 1;
            1
        })
    }
}

struct StatusState {
    handle: Option<SERVICE_STATUS_HANDLE>,
    tracker: StopTracker,
    stopped: bool,
}

// SAFETY: `SERVICE_STATUS_HANDLE` is thread-safe per MSDN (`SetServiceStatus`)
// and remains valid for the lifetime of the service process.
unsafe impl Send for StatusState {}

/// Process-lifetime service control state shared between `control_handler` and
/// `supervise`. Kept in a `OnceLock` (never freed while the process runs) so
/// repeated or late SCM control notifications (including `INTERROGATE` or
/// retried `STOP`) can never use-after-free or double-free the handler context.
struct ControlState {
    stop: AtomicBool,
    // Set once as the service stops, never reset: it ends the tasks that run
    // and the driver watch.
    stopping: Arc<Signal>,
    wake: Arc<Signal>,
    // Due as the user signs in at the console while a host runs; a host puts
    // back what an earlier one left as it starts (service_tasks.rs).
    restore: AtomicBool,
    // Set when Windows resumes from sleep/hibernate so HeartbeatWatch resets.
    power_resumed: AtomicBool,
    status: Mutex<StatusState>,
}

static CONTROL: OnceLock<ControlState> = OnceLock::new();

impl ControlState {
    fn new() -> Result<Self> {
        Ok(Self {
            stop: AtomicBool::new(false),
            stopping: Arc::new(Signal::new()?),
            wake: Arc::new(Signal::new()?),
            restore: AtomicBool::new(false),
            power_resumed: AtomicBool::new(false),
            status: Mutex::new(StatusState {
                handle: None,
                tracker: StopTracker::default(),
                stopped: false,
            }),
        })
    }

    fn attach_handle(&self, handle: SERVICE_STATUS_HANDLE) -> Result<()> {
        let mut st = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        st.handle = Some(handle);
        if self.stop.load(Ordering::Acquire) {
            if let Some(checkpoint) = st.tracker.ensure_started() {
                set_raw_status(handle, status(SERVICE_STOP_PENDING, checkpoint, 0))?;
            }
        } else {
            set_raw_status(handle, status(SERVICE_START_PENDING, 1, 0))?;
        }
        Ok(())
    }

    fn set_running(&self) -> Result<()> {
        let mut st = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(handle) = st.handle else {
            return Ok(());
        };
        if st.stopped {
            return Ok(());
        }
        if self.stop.load(Ordering::Acquire) || st.tracker.checkpoint != 0 {
            if let Some(checkpoint) = st.tracker.ensure_started() {
                set_raw_status(handle, status(SERVICE_STOP_PENDING, checkpoint, 0))?;
            }
            return Ok(());
        }
        set_raw_status(handle, status(SERVICE_RUNNING, 0, 0))
    }

    fn ensure_stop_pending(&self) -> Result<()> {
        let mut st = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(handle) = st.handle else {
            return Ok(());
        };
        if st.stopped {
            return Ok(());
        }
        if let Some(checkpoint) = st.tracker.ensure_started() {
            set_raw_status(handle, status(SERVICE_STOP_PENDING, checkpoint, 0))?;
        }
        Ok(())
    }

    fn report_stop_if_stopping(&self) -> Result<()> {
        let mut st = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(handle) = st.handle else {
            return Ok(());
        };
        if st.stopped {
            return Ok(());
        }
        if let Some(checkpoint) = st
            .tracker
            .next_if_stopping(self.stop.load(Ordering::Acquire))
        {
            set_raw_status(handle, status(SERVICE_STOP_PENDING, checkpoint, 0))?;
        }
        Ok(())
    }

    fn set_stopped(&self, exit_code: u32) -> Result<()> {
        let mut st = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        if st.stopped {
            return Ok(());
        }
        st.stopped = true;
        let Some(handle) = st.handle else {
            return Ok(());
        };
        set_raw_status(handle, status(SERVICE_STOPPED, 0, exit_code))
    }
}

fn set_raw_status(handle: SERVICE_STATUS_HANDLE, value: SERVICE_STATUS) -> Result<()> {
    // SAFETY: `handle` came from `RegisterServiceCtrlHandlerExW` and `value` is a live local.
    unsafe { SetServiceStatus(handle, &value) }.context("SetServiceStatus failed")
}

unsafe extern "system" fn control_handler(
    control: u32,
    event_type: u32,
    event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    let Some(state) = CONTROL.get() else {
        return ERROR_CALL_NOT_IMPLEMENTED.0;
    };
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN | SERVICE_CONTROL_PRESHUTDOWN => {
            state.stop.store(true, Ordering::Release);
            let _ = state.stopping.set();
            // Transition SCM to SERVICE_STOP_PENDING immediately so retries or
            // concurrent controls do not observe SERVICE_RUNNING while teardown starts.
            let _ = state.ensure_stop_pending();
            let _ = state.wake.set();
            NO_ERROR.0
        }
        SERVICE_CONTROL_SESSIONCHANGE => {
            if !event_data.is_null() {
                // SAFETY: SCM passes a valid `WTSSESSION_NOTIFICATION` for `SERVICE_CONTROL_SESSIONCHANGE`.
                let notif = unsafe {
                    std::ptr::read_unaligned(event_data.cast::<WTSSESSION_NOTIFICATION>())
                };
                if (notif.cbSize as usize) >= std::mem::size_of::<WTSSESSION_NOTIFICATION>() {
                    let console = crate::process::console_session();
                    if signs_in(event_type, notif.dwSessionId, console) {
                        state.restore.store(true, Ordering::Release);
                    }
                }
            }
            let _ = state.wake.set();
            NO_ERROR.0
        }
        SERVICE_CONTROL_POWEREVENT => {
            if matches!(event_type, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) {
                state.power_resumed.store(true, Ordering::Release);
                let _ = state.wake.set();
            }
            NO_ERROR.0
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
        _ => ERROR_CALL_NOT_IMPLEMENTED.0,
    }
}

fn shutdown_child(process: Process, mut on_progress: impl FnMut()) {
    let started = Instant::now();
    match process.shutdown_host_with(&mut on_progress) {
        Ok(outcome) => tracing::info!(
            pid = process.pid,
            elapsed_ms = started.elapsed().as_millis(),
            ?outcome,
            "service host stopped"
        ),
        Err(error) => {
            tracing::error!(pid=process.pid, %error, "service host shutdown failed; closing its owned job")
        }
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    if let Err(e) = supervise() {
        tracing::error!(error=%e,"Windows service failed");
    }
}

pub fn run() -> Result<()> {
    let mut name: Vec<u16> = NAME.encode_utf16().chain(std::iter::once(0)).collect();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR::null(),
            lpServiceProc: None,
        },
    ];
    // SAFETY: `table` is null-terminated and `name` stays alive until `StartServiceCtrlDispatcherW` returns.
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
        .context("StartServiceCtrlDispatcherW failed")?;
    Ok(())
}

fn status(state: SERVICE_STATUS_CURRENT_STATE, checkpoint: u32, exit_code: u32) -> SERVICE_STATUS {
    SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP
                | SERVICE_ACCEPT_PRESHUTDOWN
                | SERVICE_ACCEPT_SESSIONCHANGE
                | SERVICE_ACCEPT_POWEREVENT
        } else {
            0
        },
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: checkpoint,
        dwWaitHint: if checkpoint != 0 { 25_000 } else { 0 },
    }
}
/// Wait up to `timeout` for a worker that ends with the service, invoking
/// `on_progress` every `tick` while it stays alive.
fn join_bounded_with(
    worker: std::thread::JoinHandle<()>,
    timeout: Duration,
    what: &str,
    tick: Duration,
    mut on_progress: impl FnMut(),
) {
    let started = Instant::now();
    let mut next_tick = started + tick;
    while !worker.is_finished() && started.elapsed() < timeout {
        std::thread::sleep(Duration::from_millis(50));
        if !worker.is_finished() && Instant::now() >= next_tick {
            on_progress();
            next_tick = Instant::now() + tick;
        }
    }
    if worker.is_finished() {
        let _ = worker.join();
    } else {
        tracing::warn!("{what} did not end with the service");
    }
}

/// Whether a change of `session` may be the user signing in at the console
/// (session `console`), when what a Nucleus Co-op session left is put back
/// ([`tasks::restore_nucleus`]). Another user signing in remotely leaves the
/// console's session as it is.
fn signs_in(reason: u32, session: u32, console: u32) -> bool {
    session == console && matches!(reason, WTS_SESSION_LOGON | WTS_CONSOLE_CONNECT)
}
/// When the Nucleus Co-op restore ([`tasks::restore_nucleus`]) that a sign-in
/// asked for runs: on a worker, so that a stop, the host's exit or a session
/// change is handled while it runs, and only while a host runs. A request
/// waits for a restore that runs to finish, then runs again, since the
/// sign-in came after that one began. A host launched while one is due puts
/// it back itself as it starts (rust/host/src/service_tasks.rs), which serves
/// the request.
#[derive(Default)]
struct RestoreDue(bool);
impl RestoreDue {
    fn requested(&mut self) {
        self.0 = true;
    }
    fn launched(&mut self) {
        self.0 = false;
    }
    /// Whether to start the restore now: it is due, a host runs (`host`) and no
    /// restore runs (`running`).
    fn start(&mut self, host: bool, running: bool) -> bool {
        let start = self.0 && host && !running;
        if start {
            self.0 = false;
        }
        start
    }
}

fn supervise() -> Result<()> {
    let created = ControlState::new()?;
    let control = CONTROL.get_or_init(|| created);
    let service_name: Vec<u16> = NAME.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `service_name` is null-terminated UTF-16 and `control_handler` uses only `CONTROL`.
    let handle = unsafe {
        RegisterServiceCtrlHandlerExW(PCWSTR(service_name.as_ptr()), Some(control_handler), None)
    }
    .context("RegisterServiceCtrlHandlerExW failed")?;

    struct ReportStopped(&'static ControlState);
    impl Drop for ReportStopped {
        fn drop(&mut self) {
            let _ = self.0.set_stopped(1067);
        }
    }
    let _cleanup = ReportStopped(control);
    control.attach_handle(handle)?;

    let executable = std::env::current_exe()?
        .parent()
        .context("service directory unavailable")?
        .join("butterpollo.exe");
    let config = crate::installed_profile();
    // Interfaces come from bind_address and address_family (IPv4 by default).
    let args = vec![
        OsString::from("--config-dir"),
        config.clone().into_os_string(),
    ];
    control.set_running()?;
    tracing::info!(
        version = crate::SERVICE_VERSION,
        "Rubylight service started"
    );
    // An update that power loss or a crash interrupted is rolled back (or,
    // stopped before it changed a file, recorded as failed) before a host starts.
    if let Some(install) = executable.parent() {
        match crate::update_recovery::recover(&config, install) {
            Ok(Some(outcome)) => tracing::warn!(outcome, "interrupted update ended"),
            Ok(None) => {}
            // The host still starts: it serves the console that reports the
            // failure, and the next start or setup tries again. Stopping the
            // service here would leave no host at all, even for an unreadable
            // record.
            Err(error) => tracing::error!(
                error = %format!("{error:#}"),
                "rolling back an interrupted update failed"
            ),
        }
    }
    let driver_repair = if !control.stop.load(Ordering::Acquire) {
        executable.parent().and_then(|install| {
            crate::driver_watch::watch(install, &executable, control.stopping.clone())
        })
    } else {
        None
    };
    let mut child: Option<Process> = None;
    let mut session = u32::MAX;
    let mut restart = RestartPolicy::default();
    let mut heartbeat = HeartbeatWatch::default();
    let mut retry_at = Instant::now();
    let mut due = RestoreDue::default();
    // The restore's worker, and whether it still runs: it clears the flag,
    // then wakes this loop.
    let mut restorer: Option<std::thread::JoinHandle<()>> = None;
    let restoring = Arc::new(AtomicBool::new(false));
    let loop_result: Result<()> = (|| {
        loop {
            control.wake.reset()?;
            if control.stop.load(Ordering::Acquire) {
                break;
            }
            if control.power_resumed.swap(false, Ordering::AcqRel) {
                heartbeat.restarted();
            }
            let current = crate::process::console_session();
            if current != session {
                if let Some(process) = child.take() {
                    shutdown_child(process, || {
                        let _ = control.report_stop_if_stopping();
                    });
                    if control.stop.load(Ordering::Acquire) {
                        break;
                    }
                }
                session = current;
                restart = RestartPolicy::default();
                retry_at = Instant::now();
            }
            if let Some(process) = &child
                && let Some(code) = process.exit_code()?
            {
                child = None;
                let now = Instant::now();
                let Some(delay) = restart.exited(code, now) else {
                    // A clean exit stops the service; any other ending that
                    // reaches here exhausted the restart cap.
                    if code != 0 {
                        record_restart_limit(&config, restart.failures.len(), "host exit");
                    }
                    control.stop.store(true, Ordering::Release);
                    break;
                };
                if code == RESTART_EXIT_CODE {
                    tracing::info!("host requested a restart");
                } else if code == DBG_TERMINATE_PROCESS.0 as u32 {
                    tracing::info!(
                        code,
                        retry_seconds = delay.as_secs(),
                        "Windows terminated the host; retrying the console session"
                    );
                } else {
                    tracing::warn!(
                        code,
                        retry_seconds = delay.as_secs(),
                        "host exited unexpectedly"
                    );
                }
                retry_at = now + delay;
            }
            // A live-but-wedged host never exits, so the exit check above
            // cannot see it: its session journal stops beating instead. End
            // it (the journal makes the restart safe: the next host reports
            // the interrupted session) and count it as a failure.
            if let Some(process) = &child {
                let beat = journal_beat(&config);
                let wedged = heartbeat.stale(
                    beat.map(|(beat, _)| beat),
                    beat.is_some_and(|(_, watched)| watched),
                    now_ms(),
                    unbiased_uptime(),
                );
                if wedged {
                    tracing::error!(
                        pid = process.pid,
                        "the host's session journal stopped beating; it is wedged and will be restarted"
                    );
                    let process = child.take().expect("child checked above");
                    shutdown_child(process, || {
                        let _ = control.report_stop_if_stopping();
                    });
                    if control.stop.load(Ordering::Acquire) {
                        break;
                    }
                    match restart.failure(Instant::now()) {
                        Some(delay) => retry_at = Instant::now() + delay,
                        None => {
                            record_restart_limit(&config, restart.failures.len(), "wedged host");
                            control.stop.store(true, Ordering::Release);
                            break;
                        }
                    }
                }
            }
            // As the user signs in while a host runs: a session it runs holds its
            // file's lock, and the restore skips it. Without a host, the next one
            // puts it back as it starts.
            if control.restore.swap(false, Ordering::AcqRel) {
                due.requested();
            }
            let running = restoring.load(Ordering::Acquire);
            if !running && let Some(worker) = restorer.take() {
                let _ = worker.join();
            }
            if due.start(child.is_some(), running) && !control.stop.load(Ordering::Acquire) {
                restoring.store(true, Ordering::Release);
                let (host, profile) = (executable.clone(), config.clone());
                let (stopping, wake, restoring) = (
                    control.stopping.clone(),
                    control.wake.clone(),
                    restoring.clone(),
                );
                restorer = Some(std::thread::spawn(move || {
                    tasks::restore_nucleus(&host, &profile, &stopping);
                    restoring.store(false, Ordering::Release);
                    let _ = wake.set();
                }));
            }
            // A stop can arrive while a host shuts down above; a new host would
            // only delay it.
            if child.is_none()
                && session != u32::MAX
                && Instant::now() >= retry_at
                && !control.stop.load(Ordering::Acquire)
            {
                match Process::spawn_host(&executable, &args, executable.parent(), session) {
                    Ok(process) => {
                        tracing::info!(pid = process.pid, session, "service host launched");
                        child = Some(process);
                        heartbeat.restarted();
                        due.launched();
                        // Deliberately no restart-limit marker clear here: the host
                        // surfaces the previous give-up and deletes the marker at
                        // its own startup (`surface_service_restart_limit`), and
                        // clearing it right after spawn raced that surfacing and
                        // could delete the marker before the host ever read it.
                    }
                    Err(e) => {
                        tracing::warn!(error=%e,"service host launch failed");
                        // A host that cannot even start counts toward the same
                        // cap as one that crashes: five in the window and the
                        // service stops restarting it instead of churning.
                        match restart.failure(Instant::now()) {
                            Some(delay) => {
                                retry_at = Instant::now() + delay.max(Duration::from_secs(5))
                            }
                            None => {
                                record_restart_limit(
                                    &config,
                                    restart.failures.len(),
                                    "host launch",
                                );
                                control.stop.store(true, Ordering::Release);
                                break;
                            }
                        }
                    }
                }
            }
            let mut handles = vec![control.wake.raw()];
            let timeout = if let Some(process) = &child {
                handles.push(process.handle());
                // Not infinite: the loop must wake to check the host's
                // heartbeat (a wedged host never exits, so its handle alone
                // would wait forever).
                5_000
            } else if session == u32::MAX {
                1000
            } else {
                retry_at
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .min(u128::from(u32::MAX - 1)) as u32
            };
            // SAFETY: The event and optional child own these handles throughout the wait.
            if unsafe {
                windows::Win32::System::Threading::WaitForMultipleObjects(&handles, false, timeout)
            } == windows::Win32::Foundation::WAIT_FAILED
            {
                return Err(windows::core::Error::from_thread().into());
            }
        }
        Ok(())
    })();

    // Always tear down child processes and worker threads before reporting STOPPED,
    // even if the supervision loop exited via an error above.
    control.stop.store(true, Ordering::Release);
    let _ = control.stopping.set();
    if let Err(error) = control.ensure_stop_pending() {
        tracing::warn!(%error, "reporting StopPending failed; continuing teardown");
    }
    if let Some(process) = child.take() {
        shutdown_child(process, || {
            let _ = control.report_stop_if_stopping();
        });
    }
    // The restore's task has ended with its job; its worker reads what is left.
    if let Some(worker) = restorer.take() {
        join_bounded_with(
            worker,
            Duration::from_secs(10),
            "the co-op restore",
            crate::process::STOP_CHECKPOINT_INTERVAL,
            || {
                let _ = control.report_stop_if_stopping();
            },
        );
    }
    if let Some(worker) = driver_repair {
        join_bounded_with(
            worker,
            Duration::from_secs(10),
            "the driver watch",
            crate::process::STOP_CHECKPOINT_INTERVAL,
            || {
                let _ = control.report_stop_if_stopping();
            },
        );
    }
    // All process and job handles are released before SCM observes STOPPED.
    match loop_result {
        Ok(()) => {
            control.set_stopped(0)?;
            Ok(())
        }
        Err(error) => {
            let _ = control.set_stopped(1067);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT, WTS_SESSION_LOCK, WTS_SESSION_LOGOFF,
        WTS_SESSION_UNLOCK,
    };
    #[test]
    fn a_sign_in_at_the_console_puts_back_what_nucleus_left() {
        assert!(signs_in(WTS_SESSION_LOGON, 1, 1));
        assert!(signs_in(WTS_CONSOLE_CONNECT, 2, 2));
        // Someone signing in over Remote Desktop.
        assert!(!signs_in(WTS_SESSION_LOGON, 3, 1));
        for reason in [
            WTS_SESSION_LOCK,
            WTS_SESSION_UNLOCK,
            WTS_SESSION_LOGOFF,
            WTS_REMOTE_CONNECT,
            WTS_CONSOLE_DISCONNECT,
        ] {
            assert!(!signs_in(reason, 1, 1), "{reason:?}");
        }
    }
    #[test]
    fn the_restore_runs_only_with_a_host_and_no_request_is_lost() {
        let mut due = RestoreDue::default();
        assert!(!due.start(true, false), "nothing asked for it");
        // A sign-in while no host runs: no restore without a host.
        due.requested();
        assert!(!due.start(false, false));
        assert!(!due.start(false, false));
        // It stays due until the host that is launched next, which puts it
        // back itself as it starts.
        assert!(due.0);
        due.launched();
        assert!(!due.start(true, false));
        // A sign-in while a host runs starts it once.
        due.requested();
        assert!(due.start(true, false));
        assert!(!due.start(true, true));
        // Another while it runs waits for it, then runs again.
        due.requested();
        assert!(!due.start(true, true));
        assert!(!due.start(true, true));
        assert!(due.start(true, false));
        assert!(!due.start(true, false));
        // One that comes while a restore runs and the host restarts goes to
        // the new host (restores take the journal's lock in turn).
        due.requested();
        assert!(!due.start(false, true));
        assert!(!due.start(false, false));
        due.launched();
        assert!(!due.start(true, false));
    }
    #[test]
    fn windows_termination_counts_toward_the_same_cap_as_a_crash() {
        let mut policy = RestartPolicy::default();
        let now = Instant::now();
        // A Windows termination is a failure like any crash: quick
        // retries first, then the backoff, then the cap stops restarts.
        let expected = [
            Some(Duration::from_secs(1)),
            Some(Duration::from_secs(1)),
            Some(Duration::from_secs(30)),
            Some(Duration::from_secs(30)),
            None,
        ];
        for (second, want) in expected.iter().enumerate() {
            assert_eq!(
                policy.exited(
                    DBG_TERMINATE_PROCESS.0 as u32,
                    now + Duration::from_secs(second as u64)
                ),
                *want,
                "termination {second}"
            );
        }
        assert_eq!(policy.failures.len(), FAILURE_CAP);
    }
    #[test]
    fn requested_restarts_do_not_trigger_crash_backoff_or_stop_the_service() {
        let mut policy = RestartPolicy::default();
        let now = Instant::now();
        for second in 0..10 {
            assert_eq!(
                policy.exited(RESTART_EXIT_CODE, now + Duration::from_secs(second)),
                Some(Duration::ZERO)
            );
        }
        assert!(policy.failures.is_empty());
        assert_eq!(
            policy.exited(1, now + Duration::from_secs(10)),
            Some(Duration::from_secs(1))
        );
        assert_eq!(policy.exited(0, now + Duration::from_secs(11)), None);
    }
    #[test]
    fn repeated_crashes_back_off_and_old_failures_expire() {
        let mut policy = RestartPolicy::default();
        let now = Instant::now();
        for second in 0..3 {
            let expected = if second == 2 { 30 } else { 1 };
            assert_eq!(
                policy.exited(1, now + Duration::from_secs(second)),
                Some(Duration::from_secs(expected))
            );
        }
        assert_eq!(
            policy.exited(RESTART_EXIT_CODE, now + Duration::from_secs(3)),
            Some(Duration::ZERO)
        );
        assert_eq!(policy.failures.len(), 3);
        // Within the five-minute window the failures still count (and a
        // fourth backs off without yet reaching the cap).
        assert_eq!(
            policy.exited(1, now + Duration::from_secs(62)),
            Some(Duration::from_secs(30))
        );
        assert_eq!(policy.failures.len(), 4);
        // Once every failure is older than the window, the count restarts.
        assert_eq!(
            policy.exited(1, now + Duration::from_secs(62 + 301)),
            Some(Duration::from_secs(1))
        );
        assert_eq!(policy.failures.len(), 1);
    }
    #[test]
    fn a_wedged_hosts_beat_is_stale_only_when_watched_and_unchanged() {
        let mut watch = HeartbeatWatch::default();
        let started = Duration::from_secs(1_000);
        let beat = 1_000_000u64;
        // First sighting: never stale, however old the beat already is.
        assert!(!watch.stale(Some(beat), true, beat + 10 * HEARTBEAT_STALE_MS, started));
        // The same beat, unchanged past the window and itself old: stale.
        assert!(watch.stale(
            Some(beat),
            true,
            beat + HEARTBEAT_STALE_MS + 1,
            started + Duration::from_millis(HEARTBEAT_STALE_MS + 1)
        ));
        // A new beat clears it.
        assert!(!watch.stale(Some(beat + 60_000), true, beat + 120_000, started));
        // An unwatched state (suspended, say) beats nothing and is never
        // stale, however old its journal's last beat is.
        let mut suspended = HeartbeatWatch::default();
        assert!(!suspended.stale(Some(beat), false, beat + 10 * HEARTBEAT_STALE_MS, started));
        assert!(!suspended.stale(
            Some(beat),
            false,
            beat + 20 * HEARTBEAT_STALE_MS,
            started + Duration::from_secs(3600)
        ));
        // Transitioning back from unwatched to watched with the exact same beat
        // arms the timer instead of leaving `unchanged_since` permanently None.
        let resume_at = started + Duration::from_secs(3600);
        assert!(!suspended.stale(Some(beat), true, beat + 20 * HEARTBEAT_STALE_MS, resume_at));
        assert!(suspended.stale(
            Some(beat),
            true,
            beat + 20 * HEARTBEAT_STALE_MS + HEARTBEAT_STALE_MS + 1,
            resume_at + Duration::from_millis(HEARTBEAT_STALE_MS + 1)
        ));
        // No journal at all: nothing to watch.
        assert!(!suspended.stale(None, false, beat, started));
        assert!(!suspended.stale(Some(0), true, beat, started));
    }
    #[test]
    fn the_restart_limit_marker_is_recorded_for_the_host_to_surface() {
        let dir = std::env::temp_dir().join(format!(
            "rubylight-restart-limit-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = restart_limit_marker(&dir);
        assert_eq!(marker, dir.join("service-restart-limit.json"));
        assert!(!marker.exists());
        record_restart_limit(&dir, 5, "host exit");
        let body = std::fs::read_to_string(&marker).unwrap();
        assert!(body.contains("\"failures\":5"), "{body}");
        assert!(body.contains("\"restarted\":false"), "{body}");
        // The marker stays on disk for the host to surface and delete at its
        // startup: the supervisor must not clear it on spawn (that raced the
        // host's read and could swallow the give-up before it was shown).
        assert!(marker.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn stop_tracker_and_bounded_join_advance_checkpoints_while_waiting() {
        let mut tracker = StopTracker::default();
        assert_eq!(tracker.next_if_stopping(false), None);
        assert_eq!(tracker.ensure_started(), Some(1));
        assert_eq!(tracker.ensure_started(), None);
        assert_eq!(tracker.next_if_stopping(true), Some(2));
        assert_eq!(tracker.next_if_stopping(true), Some(3));

        // Transitioning to stop pending mid-shutdown starts at checkpoint 1, and ensure_started
        // preserves progress instead of resetting back to 1.
        let mut mid_shutdown = StopTracker::default();
        assert_eq!(mid_shutdown.next_if_stopping(true), Some(1));
        assert_eq!(mid_shutdown.ensure_started(), None);
        assert_eq!(mid_shutdown.next_if_stopping(true), Some(2));

        let worker = std::thread::spawn(|| std::thread::sleep(Duration::from_millis(120)));
        let mut ticks = 0u32;
        join_bounded_with(
            worker,
            Duration::from_secs(1),
            "test worker",
            Duration::from_millis(30),
            || ticks += 1,
        );
        assert!(ticks >= 2, "expected periodic ticks, got {ticks}");
    }
}
