//! Session-lock state for the stream: while the desktop is locked (logind `LockedHint` on
//! Linux, `com.apple.screenIsLocked/Unlocked` distributed notifications on macOS), the app
//! mutes the microphone and playback audio instead of streaming sound into a locked room.
//!
//! This module only observes and records the state ([`is_locked`]); the consuming hooks live
//! in the desktop app's session code (see the hook lines in the change report). Linux polls
//! `LockedHint` on a background thread over one reused system-bus connection (rebuilt with
//! backoff after an error; the login1 talk-name is already granted); macOS registers
//! DistributedNotificationCenter observers whose callbacks land on
//! the main queue, so delivery needs the main run loop to pump — device-verify that.

use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::sync::{Arc, Condvar, Mutex, PoisonError};

static LOCKED: AtomicBool = AtomicBool::new(false);

/// Whether the desktop session is currently locked.
pub fn is_locked() -> bool {
    LOCKED.load(Ordering::Acquire)
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn set_locked(locked: bool) {
    if LOCKED.swap(locked, Ordering::AcqRel) != locked {
        eprintln!(
            "nightjar: session {}",
            if locked {
                "locked: microphone and playback mute until unlock"
            } else {
                "unlocked"
            }
        );
    }
}

#[cfg(target_os = "macos")]
extern "C" fn on_lock_notification(locked: i32) {
    set_locked(locked != 0);
}

/// Synchronization state shared between [`SessionLock`] and the Linux logind poller thread.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct LockControl {
    stop: bool,
    finished: bool,
    in_dbus_call: bool,
}

#[cfg(target_os = "linux")]
type LockSync = (Mutex<LockControl>, Condvar);

/// Marks an in-flight synchronous D-Bus call while active so [`SessionLock::drop`] can detach
/// immediately without stalling the UI thread.
#[cfg(target_os = "linux")]
struct DbusCallGuard<'a>(&'a LockSync);

#[cfg(target_os = "linux")]
impl<'a> DbusCallGuard<'a> {
    fn enter(sync: &'a LockSync) -> Self {
        {
            sync.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .in_dbus_call = true;
        }
        sync.1.notify_all();
        Self(sync)
    }
}

#[cfg(target_os = "linux")]
impl Drop for DbusCallGuard<'_> {
    fn drop(&mut self) {
        self.0
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .in_dbus_call = false;
    }
}

/// Handle keeping the observers/poller alive; dropping it stops them.
pub struct SessionLock {
    #[cfg(target_os = "macos")]
    installed: bool,
    #[cfg(target_os = "linux")]
    sync: Arc<LockSync>,
    #[cfg(target_os = "linux")]
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SessionLock {
    /// Starts observing session lock state. Never fails: an observer that cannot start
    /// simply never reports locked (the stream behaves as before).
    pub fn start() -> Self {
        // A previous stream may have left this set (it ended while locked, observers gone):
        // start from unlocked; live transitions (and the Linux poller's first read) correct it.
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        set_locked(false);
        #[cfg(target_os = "macos")]
        {
            super::macos_activity::install_lock_observers(on_lock_notification);
            Self { installed: true }
        }
        #[cfg(target_os = "linux")]
        {
            let sync = Arc::new((Mutex::new(LockControl::default()), Condvar::new()));
            let thread_sync = sync.clone();
            let thread = std::thread::Builder::new()
                .name("nightjar-session-lock".into())
                .spawn(move || {
                    poll_logind_locked(&thread_sync);
                    let mut guard = thread_sync.0.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.finished = true;
                    thread_sync.1.notify_all();
                })
                .ok();
            Self { sync, thread }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Self {}
        }
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if self.installed {
            super::macos_activity::remove_lock_observers();
        }
        #[cfg(target_os = "linux")]
        {
            let in_dbus_call = {
                let mut guard = self.sync.0.lock().unwrap_or_else(PoisonError::into_inner);
                guard.stop = true;
                self.sync.1.notify_all();
                guard.in_dbus_call && !guard.finished
            };
            if let Some(thread) = self.thread.take() {
                if in_dbus_call {
                    // A synchronous zbus call is currently in flight (up to its 5 s method
                    // timeout): detach the poller thread immediately instead of stalling the UI
                    // thread; it will see `stop` and exit as soon as the call finishes.
                    return;
                }
                // Normal case: poller is sleeping on the Condvar and wakes in microseconds.
                if !join_with_timeout(thread, &self.sync, std::time::Duration::from_millis(200)) {
                    eprintln!(
                        "nightjar: session lock: poller did not stop promptly; \
                         detaching it (it exits after its in-flight logind call)"
                    );
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn set_locked_if_running(sync: &LockSync, locked: bool) {
    let guard = sync.0.lock().unwrap_or_else(PoisonError::into_inner);
    if !guard.stop {
        set_locked(locked);
    }
}

#[cfg(target_os = "linux")]
fn is_stopped(sync: &LockSync) -> bool {
    sync.0.lock().unwrap_or_else(PoisonError::into_inner).stop
}

/// Sleeps for `duration` on `sync`'s Condvar so `stop` wakes the poller in microseconds
/// instead of polling on fixed sleep slices. Returns true when stopped.
#[cfg(target_os = "linux")]
fn sleep_unless_stopped(sync: &LockSync, duration: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + duration;
    let (lock, wake) = sync;
    let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        if guard.stop {
            return true;
        }
        let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
            return guard.stop;
        };
        if remaining.is_zero() {
            return false;
        }
        let (next, _) = wake
            .wait_timeout(guard, remaining)
            .unwrap_or_else(PoisonError::into_inner);
        guard = next;
    }
}

/// Backoff after a failed connection generation: sleeps out the current backoff (unless
/// stopped), then doubles it up to 5 s. Returns true when stopped. A successful poll
/// resets the backoff to 1 s.
#[cfg(target_os = "linux")]
fn rebuild_backoff_sleep(sync: &LockSync, backoff: &mut std::time::Duration) -> bool {
    let stopped = sleep_unless_stopped(sync, *backoff);
    *backoff = (*backoff * 2).min(std::time::Duration::from_secs(5));
    stopped
}

/// Joins `thread` once `finished` is signaled via `sync`, waiting at most `timeout` without
/// polling. Detaches immediately if `in_dbus_call` is observed or the deadline passes.
#[cfg(target_os = "linux")]
fn join_with_timeout(
    thread: std::thread::JoinHandle<()>,
    sync: &LockSync,
    timeout: std::time::Duration,
) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    let (lock, wake) = sync;
    let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        if guard.finished {
            drop(guard);
            let _ = thread.join();
            return true;
        }
        if guard.in_dbus_call {
            return false;
        }
        let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
            return false;
        };
        if remaining.is_zero() {
            return false;
        }
        let (next, _) = wake
            .wait_timeout(guard, remaining)
            .unwrap_or_else(PoisonError::into_inner);
        guard = next;
    }
}

/// How many consecutive first-generation failures (no session found yet) before the
/// poller says lock muting is unavailable. Until then a failure is treated as transient:
/// the poller backs off and retries, so a logind or bus that is still starting when the
/// stream begins does not lose lock muting for the whole stream.
#[cfg(any(target_os = "linux", test))]
const FIRST_GENERATION_LOG_FAILURES: u32 = 3;

/// Counts one consecutive first-generation failure; returns true when this is the
/// failure to log (the [`FIRST_GENERATION_LOG_FAILURES`]-th in a row, so the log
/// appears once per run of failures, not on the first transient one).
#[cfg(any(target_os = "linux", test))]
fn first_generation_failed(consecutive: &mut u32) -> bool {
    *consecutive = consecutive.saturating_add(1);
    *consecutive == FIRST_GENERATION_LOG_FAILURES
}

/// Current effective UID on Linux without unsafe FFI, via `/proc/self`.
#[cfg(target_os = "linux")]
fn current_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").ok().map(|meta| meta.uid())
}

/// Validates a non-empty `XDG_SESSION_ID` value before calling `logind.Manager.GetSession`.
#[cfg(any(target_os = "linux", test))]
fn valid_xdg_session_id(raw: Option<&str>) -> Option<&str> {
    let id = raw?.trim();
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return None;
    }
    Some(id)
}

/// Resolves the logind session object path for this process:
/// 1. `Manager.GetSessionByPID(pid)`
/// 2. Validated `XDG_SESSION_ID` -> `Manager.GetSession(id)` (verified to belong to `current_uid()`)
/// 3. `Manager.GetUser(uid)` -> `User.Display` graphical session object path
#[cfg(target_os = "linux")]
fn resolve_logind_session(
    connection: &zbus::blocking::Connection,
    pid: u32,
) -> zbus::Result<String> {
    use zbus::blocking::Proxy;
    let manager = Proxy::new(
        connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )?;
    match manager.call::<_, _, zbus::zvariant::OwnedObjectPath>("GetSessionByPID", &(pid,)) {
        Ok(path) => return Ok(path.as_str().to_owned()),
        Err(ref err)
            if matches!(err, zbus::Error::MethodError(name, ..)
                if name.as_str() == "org.freedesktop.login1.NoSessionForPID") => {}
        Err(err) => return Err(err),
    }

    let uid = current_uid();
    let xdg_id = std::env::var("XDG_SESSION_ID").ok();
    if let Some(session_id) = valid_xdg_session_id(xdg_id.as_deref())
        && let Ok(path) =
            manager.call::<_, _, zbus::zvariant::OwnedObjectPath>("GetSession", &(session_id,))
    {
        let owned_by_user = uid.is_none_or(|expected| {
            Proxy::new(
                connection,
                "org.freedesktop.login1",
                path.as_str(),
                "org.freedesktop.login1.Session",
            )
            .and_then(|session| {
                session.get_property::<(u32, zbus::zvariant::OwnedObjectPath)>("User")
            })
            .is_ok_and(|(session_uid, _)| session_uid == expected)
        });
        if owned_by_user {
            return Ok(path.as_str().to_owned());
        }
    }

    if let Some(uid) = uid
        && let Ok(user_path) =
            manager.call::<_, _, zbus::zvariant::OwnedObjectPath>("GetUser", &(uid,))
        && let Ok(user) = Proxy::new(
            connection,
            "org.freedesktop.login1",
            user_path.as_str(),
            "org.freedesktop.login1.User",
        )
        && let Ok((display_id, display_path)) =
            user.get_property::<(String, zbus::zvariant::OwnedObjectPath)>("Display")
        && !display_id.is_empty()
        && display_path.as_str() != "/"
    {
        return Ok(display_path.as_str().to_owned());
    }

    // Re-return the original NoSessionForPID error so caller keeps its 60 s idle cadence.
    let path: zbus::zvariant::OwnedObjectPath = manager.call("GetSessionByPID", &(pid,))?;
    Ok(path.as_str().to_owned())
}

/// Linux: polls the session's `LockedHint` (logind) until `stop`, reusing one system-bus
/// connection for every poll on it and rebuilding that connection (with backoff) only
/// after an error. `PrepareForSleep` is not subscribed: `LockedHint` covers locking, and
/// sleep itself pauses the stream's threads.
#[cfg(target_os = "linux")]
fn poll_logind_locked(sync: &LockSync) {
    use zbus::blocking::{Proxy, connection::Builder};
    let pid = std::process::id();
    let mut session_path: Option<String> = None;
    let mut first_gen_failures: u32 = 0;
    let mut backoff = std::time::Duration::from_secs(1);
    'generations: while !is_stopped(sync) {
        // One connection generation: built here, then reused for every poll until an
        // error ends the generation (the old code built a fresh system-bus connection
        // every second).
        let connection = {
            let _busy = DbusCallGuard::enter(sync);
            Builder::system()
                .map(|builder| builder.method_timeout(std::time::Duration::from_secs(5)))
                .and_then(|builder| builder.build())
        };
        let connection = match connection {
            Ok(connection) => connection,
            Err(error) => {
                if session_path.is_none() && first_generation_failed(&mut first_gen_failures) {
                    eprintln!(
                        "nightjar: session lock: building the system-bus connection keeps failing ({error}); lock muting unavailable until it succeeds (still retrying)"
                    );
                }
                if rebuild_backoff_sleep(sync, &mut backoff) {
                    break;
                }
                continue;
            }
        };
        let path = loop {
            if let Some(path) = session_path.clone() {
                break path;
            }
            let found = {
                let _busy = DbusCallGuard::enter(sync);
                resolve_logind_session(&connection, pid)
            };
            let path = match found {
                Ok(path) => path,
                Err(error) => {
                    if first_generation_failed(&mut first_gen_failures) {
                        eprintln!(
                            "nightjar: session lock: finding this process's logind session (GetSessionByPID) keeps failing ({error}); lock muting unavailable until it succeeds (still retrying)"
                        );
                    }
                    // A Gamescope process may never belong to a logind session.
                    // This is a valid reply from a healthy bus. Keep the connection
                    // and check less often after the initial startup retries.
                    if matches!(&error, zbus::Error::MethodError(name, ..)
                        if name.as_str() == "org.freedesktop.login1.NoSessionForPID")
                    {
                        let delay = if first_gen_failures >= FIRST_GENERATION_LOG_FAILURES {
                            std::time::Duration::from_secs(60)
                        } else {
                            std::time::Duration::from_secs(1)
                        };
                        if sleep_unless_stopped(sync, delay) {
                            break 'generations;
                        }
                        continue;
                    }
                    if rebuild_backoff_sleep(sync, &mut backoff) {
                        break 'generations;
                    }
                    continue 'generations;
                }
            };
            session_path = Some(path.clone());
            break path;
        };
        let session = {
            let _busy = DbusCallGuard::enter(sync);
            zbus::blocking::proxy::Builder::<Proxy<'_>>::new(&connection)
                .destination("org.freedesktop.login1")
                .and_then(|b| b.path(path.as_str()))
                .and_then(|b| b.interface("org.freedesktop.login1.Session"))
                .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
                .and_then(|b| b.build())
        };
        let session = match session {
            Ok(session) => session,
            Err(_) => {
                if rebuild_backoff_sleep(sync, &mut backoff) {
                    break;
                }
                continue;
            }
        };
        while !is_stopped(sync) {
            let locked = {
                let _busy = DbusCallGuard::enter(sync);
                session.get_property::<bool>("LockedHint")
            };
            match locked {
                Ok(locked) => {
                    set_locked_if_running(sync, locked);
                    first_gen_failures = 0;
                    backoff = std::time::Duration::from_secs(1);
                }
                // The connection or cached session object path is suspect: invalidate both and rebuild.
                Err(_) => {
                    session_path = None;
                    break;
                }
            }
            if sleep_unless_stopped(sync, std::time::Duration::from_secs(1)) {
                break 'generations;
            }
        }
        if is_stopped(sync) {
            break;
        }
        if rebuild_backoff_sleep(sync, &mut backoff) {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_xdg_session_id_accepts_clean_ids_and_rejects_empty_or_malformed() {
        assert_eq!(valid_xdg_session_id(Some("2")), Some("2"));
        assert_eq!(
            valid_xdg_session_id(Some(" c12-graphical_1 ")),
            Some("c12-graphical_1")
        );
        assert_eq!(valid_xdg_session_id(None), None);
        assert_eq!(valid_xdg_session_id(Some("")), None);
        assert_eq!(valid_xdg_session_id(Some("   ")), None);
        assert_eq!(valid_xdg_session_id(Some("../bad/path")), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn poll_sleep_wakes_promptly_when_stopped() {
        let sync = Arc::new((Mutex::new(LockControl::default()), Condvar::new()));
        let setter = {
            let sync = sync.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(10));
                sync.0.lock().unwrap().stop = true;
                sync.1.notify_all();
            })
        };
        let started = std::time::Instant::now();
        assert!(sleep_unless_stopped(
            &sync,
            std::time::Duration::from_secs(30)
        ));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(200),
            "Condvar wait must wake promptly on stop, took {:?}",
            started.elapsed()
        );
        setter.join().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bounded_join_waits_for_finish_but_detaches_on_deadline_or_in_flight_dbus() {
        // A poller that flags itself finished is joined immediately via Condvar.
        let sync = Arc::new((Mutex::new(LockControl::default()), Condvar::new()));
        let thread = {
            let sync = sync.clone();
            std::thread::spawn(move || {
                sync.0.lock().unwrap().finished = true;
                sync.1.notify_all();
            })
        };
        assert!(join_with_timeout(
            thread,
            &sync,
            std::time::Duration::from_secs(2)
        ));

        // One with an in-flight D-Bus call detaches immediately without waiting for the deadline.
        let busy_sync = Arc::new((Mutex::new(LockControl::default()), Condvar::new()));
        busy_sync.0.lock().unwrap().in_dbus_call = true;
        let in_flight = std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(200));
        });
        let started = std::time::Instant::now();
        assert!(!join_with_timeout(
            in_flight,
            &busy_sync,
            std::time::Duration::from_secs(2)
        ));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(50),
            "in-flight D-Bus call must detach immediately, took {:?}",
            started.elapsed()
        );

        // One that never flags finished is detached at the deadline, not joined forever.
        let never = Arc::new((Mutex::new(LockControl::default()), Condvar::new()));
        let stuck = std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(200));
        });
        let started = std::time::Instant::now();
        assert!(!join_with_timeout(
            stuck,
            &never,
            std::time::Duration::from_millis(20)
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bounded_join_wakes_immediately_when_dbus_call_begins_mid_wait() {
        let sync = Arc::new((Mutex::new(LockControl::default()), Condvar::new()));
        let worker_sync = sync.clone();
        let worker = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(15));
            let _guard = DbusCallGuard::enter(&worker_sync);
            std::thread::sleep(std::time::Duration::from_millis(200));
        });
        let started = std::time::Instant::now();
        assert!(!join_with_timeout(
            worker,
            &sync,
            std::time::Duration::from_secs(2)
        ));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "DbusCallGuard::enter must wake join_with_timeout immediately, took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_transient_first_failure_is_not_the_giving_up_log() {
        // The first failure says nothing (the poller retries it); the third in a
        // row is the one the "unavailable" log is reserved for, and no later
        // failure repeats it until a success resets the count.
        let mut consecutive = 0;
        assert!(!first_generation_failed(&mut consecutive));
        assert!(!first_generation_failed(&mut consecutive));
        assert!(first_generation_failed(&mut consecutive));
        assert!(!first_generation_failed(&mut consecutive));
        consecutive = 0;
        assert!(!first_generation_failed(&mut consecutive));
    }

    #[test]
    fn lock_state_starts_unlocked_and_toggles() {
        set_locked(false);
        assert!(!is_locked());
        set_locked(true);
        assert!(is_locked());
        set_locked(false);
        assert!(!is_locked());
    }
}
