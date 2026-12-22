//! Out-of-process display recovery watchdog, named journal mutex, and process identity checks.

use super::{Journal, recover};
use anyhow::{Context, Result, bail};
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    process::{Child, Command},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use windows::Win32::{
    Foundation::*,
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    },
    System::Threading::*,
};

static WATCH: Mutex<Option<(Child, OwnedHandle)>> = Mutex::new(None);
static WATCH_GENERATION: AtomicU64 = AtomicU64::new(0);
const WATCH_GEN_ENV: &str = "BUTTERPOLLO_DISPLAY_WATCH_GEN";

/// Wait and release rights for the cross-session display recovery journal mutex.
const MUTEX_RIGHTS: u32 = 0x0010_0001;
/// Wait and signal/reset rights for the display watchdog completion event.
const EVENT_RIGHTS: u32 = 0x0010_0002;

/// Security descriptor granting `rights` to SYSTEM, Administrators, and the object's owner.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn new(rights: u32) -> Result<Self> {
        let sddl = wide_nul(&format!(
            "D:P(A;;{rights:#x};;;SY)(A;;{rights:#x};;;BA)(A;;{rights:#x};;;OW)"
        ));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is NUL-terminated and outlives the call; Drop frees `descriptor` once.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                windows::core::PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )?;
        }
        Ok(Self(descriptor))
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: `self.0` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
        let _ = unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

fn wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn watch_done_names(pid: u32) -> (String, String) {
    (
        format!("Global\\Butterpollo.DisplayWatch.{pid}"),
        format!("Local\\Butterpollo.DisplayWatch.{pid}"),
    )
}

fn watch_done_names_for(pid: u32, generation: u64) -> (String, String) {
    (
        format!("Global\\Butterpollo.DisplayWatch.{pid}.{generation}"),
        format!("Local\\Butterpollo.DisplayWatch.{pid}.{generation}"),
    )
}

fn journal_lock_names(path: &Path) -> (String, String) {
    let hash = butterpollo_crypto::crypto::hash(path.to_string_lossy().to_lowercase().as_bytes());
    let suffix = format!(
        "Butterpollo.DisplayJournal.{:x}",
        u64::from_le_bytes(hash[..8].try_into().unwrap())
    );
    (format!("Global\\{suffix}"), format!("Local\\{suffix}"))
}

fn create_global_or_local<T>(
    global: &str,
    local: &str,
    mut create: impl FnMut(&[u16]) -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    let global_w = wide_nul(global);
    match create(&global_w) {
        Ok(handle) => Ok(handle),
        Err(error) if error.code() == ERROR_ACCESS_DENIED.to_hresult() => {
            tracing::debug!(
                %error,
                global,
                local,
                "Global\\ display sync object access denied; falling back to Local\\"
            );
            let local_w = wide_nul(local);
            create(&local_w)
        }
        Err(error) => Err(error),
    }
}

fn watch_done_with_names(global: &str, local: &str) -> Result<OwnedHandle> {
    let descriptor = Descriptor::new(EVENT_RIGHTS)?;
    let attributes = descriptor.attributes();
    let event = create_global_or_local(global, local, |name| {
        // SAFETY: `name` is NUL-terminated and `attributes` outlives the call, which copies the descriptor.
        unsafe {
            CreateEventExW(
                Some(&attributes),
                windows::core::PCWSTR(name.as_ptr()),
                CREATE_EVENT_MANUAL_RESET,
                EVENT_RIGHTS,
            )
        }
    })
    .context("opening display watch event")?;
    // SAFETY: `event` was freshly returned by CreateEventExW and is owned exactly once.
    Ok(unsafe { OwnedHandle::from_raw_handle(event.0) })
}

pub(super) fn watch_done(pid: u32) -> Result<OwnedHandle> {
    let (global, local) = watch_done_names(pid);
    watch_done_with_names(&global, &local)
}

pub(super) fn watch_done_for(pid: u32, generation: u64) -> Result<OwnedHandle> {
    let (global, local) = watch_done_names_for(pid, generation);
    watch_done_with_names(&global, &local)
}

pub(super) fn finish_watch(path: &Path) -> Result<()> {
    let guard = lock(path)?;
    let journal: Journal = serde_json::from_slice(&std::fs::read(path)?)?;
    if !journal.entries.is_empty() {
        return Ok(());
    }
    let mut watch = crate::lock_unpoisoned(&WATCH);
    let Some((process, event)) = watch.as_mut() else {
        return Ok(());
    };
    // SAFETY: The owned event remains live until the watcher exits.
    unsafe { SetEvent(HANDLE(event.as_raw_handle()))? };
    drop(guard);
    // Keep WATCH locked so a new watcher cannot reset this event before the old
    // watcher observes it. Native process exit must not hold the journal lock.
    wait_for_watch(process)?;
    watch.take();
    Ok(())
}

/// How long a killed watcher may take to go. Termination is asynchronous and
/// on a busy PC took longer than 100 ms; only a stalled watcher waits this.
pub(super) const KILLED_WATCH_EXIT_MS: u32 = 2000;

pub(super) fn wait_for_watch(process: &mut Child) -> Result<()> {
    let handle = HANDLE(process.as_raw_handle());
    stop_watch(
        // SAFETY: Child owns the process handle for the entire bounded wait,
        // and still after requesting termination.
        |ms| unsafe { WaitForSingleObject(handle, ms) },
        || Ok(process.kill()?),
    )
}

/// [`wait_for_watch`] with the process wait and kill passed in.
pub(super) fn stop_watch(
    mut wait: impl FnMut(u32) -> WAIT_EVENT,
    kill: impl FnOnce() -> Result<()>,
) -> Result<()> {
    match wait(100) {
        WAIT_OBJECT_0 => {}
        WAIT_TIMEOUT => {
            // Its journal is empty; a stalled watcher has nothing left to restore.
            tracing::warn!("display recovery helper did not exit within 100 ms; stopping it");
            kill()?;
            // Termination is asynchronous. Keep the signaled watcher registered
            // unless it exits, so a new watcher cannot reuse its named event.
            match wait(KILLED_WATCH_EXIT_MS) {
                WAIT_OBJECT_0 => {}
                WAIT_TIMEOUT => bail!(
                    "display recovery helper did not stop within {KILLED_WATCH_EXIT_MS} ms of being killed"
                ),
                _ => return Err(windows::core::Error::from_thread().into()),
            }
        }
        _ => return Err(windows::core::Error::from_thread().into()),
    }
    Ok(())
}

pub(super) struct JournalLock(OwnedHandle);
impl Drop for JournalLock {
    fn drop(&mut self) {
        // SAFETY: lock() acquired this mutex on the current thread, and its local
        // guard owns the handle until this single release before closing.
        unsafe {
            let _ = ReleaseMutex(HANDLE(self.0.as_raw_handle()));
        }
    }
}

pub(super) fn lock(path: &Path) -> Result<JournalLock> {
    let (global, local) = journal_lock_names(path);
    let descriptor = Descriptor::new(MUTEX_RIGHTS)?;
    let attributes = descriptor.attributes();
    let mutex = create_global_or_local(&global, &local, |name| {
        // SAFETY: `name` is NUL-terminated and `attributes` outlives the call, which copies the descriptor.
        unsafe {
            CreateMutexExW(
                Some(&attributes),
                windows::core::PCWSTR(name.as_ptr()),
                0,
                MUTEX_RIGHTS,
            )
        }
    })
    .context("opening display journal mutex")?;
    // SAFETY: `mutex` was freshly returned by CreateMutexExW and is owned once.
    let handle = unsafe { OwnedHandle::from_raw_handle(mutex.0) };
    // SAFETY: `handle` remains owned across this bounded wait and by `JournalLock` afterwards.
    let result = unsafe { WaitForSingleObject(HANDLE(handle.as_raw_handle()), 30_000) };
    if result != WAIT_OBJECT_0 && result != WAIT_ABANDONED {
        bail!("display journal is busy");
    }
    Ok(JournalLock(handle))
}

pub(super) fn identity(pid: u32) -> Result<Option<u64>> {
    // SAFETY: OpenProcess supplies an owned query handle; the four initialized outputs
    // remain writable for GetProcessTimes, and the handle is closed exactly once afterward.
    unsafe {
        if pid == 0 {
            return Ok(None);
        }
        let process = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(handle) => handle,
            Err(e) if e.code() == windows::core::HRESULT::from_win32(ERROR_INVALID_PARAMETER.0) => {
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        let (mut created, mut exited, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let result = GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user);
        let _ = CloseHandle(process);
        result?;
        if exited.dwLowDateTime != 0 || exited.dwHighDateTime != 0 {
            return Ok(None);
        }
        Ok(Some(
            u64::from(created.dwLowDateTime) | (u64::from(created.dwHighDateTime) << 32),
        ))
    }
}

pub(super) fn watch(path: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let mut child = crate::lock_unpoisoned(&WATCH);
    if let Some((process, event)) = child.as_mut()
        && process.try_wait()?.is_none()
    {
        // SAFETY: The watcher entry owns the event for this nonblocking check.
        if unsafe { WaitForSingleObject(HANDLE(event.as_raw_handle()), 0) } != WAIT_OBJECT_0 {
            return Ok(());
        }
        // Previous watcher is stalled after being signaled to stop; start a
        // replacement with a fresh per-spawn event name instead of locking out
        // display recovery until host restart.
        tracing::warn!(
            "previous display recovery helper is still stopping; starting replacement watcher with a unique event"
        );
    }
    let generation = WATCH_GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    let done = watch_done_for(std::process::id(), generation)?;
    // SAFETY: This new watcher owns the uniquely named event until it exits.
    unsafe { ResetEvent(HANDLE(done.as_raw_handle()))? };
    let spawn = |flags: u32| -> Result<std::process::Child> {
        Ok(Command::new(std::env::current_exe()?)
            .arg("--display-watch")
            .arg(std::process::id().to_string())
            .arg("--config-dir")
            .arg(path.parent().context("journal directory missing")?)
            .env(WATCH_GEN_ENV, generation.to_string())
            .creation_flags(flags)
            .spawn()?)
    };
    // Escape the host's job, otherwise a service stop would also kill recovery.
    // A job that forbids breaking away (a launcher, a terminal) refuses that
    // with access denied; fall back to job-bound with a visible warning so
    // the helper still covers a host crash.
    let started = spawn(CREATE_BREAKAWAY_FROM_JOB.0 | CREATE_NO_WINDOW.0).or_else(|error| {
        tracing::warn!(
            %error,
            "display recovery helper cannot leave the host's job; running job-bound"
        );
        spawn(CREATE_NO_WINDOW.0)
    });
    *child = Some((
        started.context("cannot start the display recovery helper")?,
        done,
    ));
    Ok(())
}

pub fn wait_and_recover(pid: u32, directory: &Path) -> Result<()> {
    let path = directory.join("display-recovery.json");
    let owner: Journal = {
        let _guard = lock(&path)?;
        if path.exists() {
            serde_json::from_slice(&std::fs::read(&path)?)?
        } else {
            Journal::default()
        }
    };
    if owner.pid != pid {
        return Ok(());
    }
    let done = match std::env::var(WATCH_GEN_ENV)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        Some(generation) => watch_done_for(pid, generation)?,
        None => watch_done(pid)?,
    };
    // SAFETY: The successfully opened process handle has synchronization rights and
    // remains owned until the wait finishes; every exit path closes it exactly once.
    unsafe {
        match OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        ) {
            Ok(process) => {
                let identity = identity(pid);
                if identity.is_err() {
                    let _ = CloseHandle(process);
                }
                let result = if identity? == Some(owner.started) {
                    WaitForMultipleObjects(
                        &[process, HANDLE(done.as_raw_handle())],
                        false,
                        u32::MAX,
                    )
                } else {
                    WAIT_OBJECT_0
                };
                let _ = CloseHandle(process);
                if result == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
                    return Ok(());
                }
                if result != WAIT_OBJECT_0 {
                    bail!("display watcher wait failed");
                }
            }
            Err(e) if e.code() == windows::core::HRESULT::from_win32(ERROR_INVALID_PARAMETER.0) => {
            }
            Err(e) => return Err(e.into()),
        }
    }
    let _guard = lock(&path)?;
    if path.exists() {
        let journal: Journal = serde_json::from_slice(&std::fs::read(&path)?)?;
        // A newly started host may already have reclaimed the journal.
        if journal.pid != pid {
            return Ok(());
        }
    }
    recover(&path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_and_watch_names_prefer_global_namespace_with_local_fallback() {
        let (global_lock, local_lock) = journal_lock_names(Path::new(
            r"C:\ProgramData\Butterpollo\config\display-recovery.json",
        ));
        let (global_lower, local_lower) = journal_lock_names(Path::new(
            r"c:\programdata\butterpollo\config\display-recovery.json",
        ));
        assert!(global_lock.starts_with("Global\\Butterpollo.DisplayJournal."));
        assert!(local_lock.starts_with("Local\\Butterpollo.DisplayJournal."));
        assert_eq!(global_lock, global_lower);
        assert_eq!(local_lock, local_lower);

        let (global_watch, local_watch) = watch_done_names(42);
        assert_eq!(global_watch, "Global\\Butterpollo.DisplayWatch.42");
        assert_eq!(local_watch, "Local\\Butterpollo.DisplayWatch.42");

        let (global_gen1, local_gen1) = watch_done_names_for(42, 1);
        let (global_gen2, local_gen2) = watch_done_names_for(42, 2);
        assert_eq!(global_gen1, "Global\\Butterpollo.DisplayWatch.42.1");
        assert_eq!(local_gen1, "Local\\Butterpollo.DisplayWatch.42.1");
        assert_ne!(global_gen1, global_gen2);
        assert_ne!(local_gen1, local_gen2);
    }

    #[test]
    fn create_global_or_local_falls_back_only_on_access_denied() {
        let mut tried = Vec::new();
        let ok = create_global_or_local("Global\\Test", "Local\\Test", |name| {
            let s = String::from_utf16_lossy(&name[..name.len() - 1]);
            tried.push(s.clone());
            if s.starts_with("Global\\") {
                Err(windows::core::Error::from_hresult(
                    ERROR_ACCESS_DENIED.to_hresult(),
                ))
            } else {
                Ok(123u32)
            }
        })
        .unwrap();
        assert_eq!(ok, 123);
        assert_eq!(tried, ["Global\\Test", "Local\\Test"]);

        // Non-access-denied errors must not silently fall back to Local\.
        let mut tried = Vec::new();
        let err = create_global_or_local("Global\\Test", "Local\\Test", |name| {
            let s = String::from_utf16_lossy(&name[..name.len() - 1]);
            tried.push(s);
            Err::<u32, _>(windows::core::Error::from_hresult(
                ERROR_INVALID_PARAMETER.to_hresult(),
            ))
        })
        .unwrap_err();
        assert_eq!(err.code(), ERROR_INVALID_PARAMETER.to_hresult());
        assert_eq!(tried, ["Global\\Test"]);
    }

    #[test]
    fn sync_descriptors_restrict_access_to_system_admins_and_owner() {
        use windows::Win32::Security::{
            Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW,
            DACL_SECURITY_INFORMATION,
        };

        for (rights, expected) in [
            (
                MUTEX_RIGHTS,
                "D:P(A;;0x100001;;;SY)(A;;0x100001;;;BA)(A;;0x100001;;;OW)",
            ),
            (
                EVENT_RIGHTS,
                "D:P(A;;0x100002;;;SY)(A;;0x100002;;;BA)(A;;0x100002;;;OW)",
            ),
        ] {
            let descriptor = Descriptor::new(rights).unwrap();
            let mut text = windows::core::PWSTR::null();
            // SAFETY: `descriptor.0` is a valid security descriptor and `text` is freed once via LocalFree.
            let sddl = unsafe {
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    descriptor.0,
                    SDDL_REVISION_1,
                    DACL_SECURITY_INFORMATION,
                    &mut text,
                    None,
                )
                .unwrap();
                let sddl = text.to_string().unwrap();
                let _ = LocalFree(Some(HLOCAL(text.0.cast())));
                sddl
            };
            assert_eq!(sddl, expected);
        }
    }

    #[test]
    fn journal_mutex_is_shared_reentrant_and_blocks_write_dac() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("display-recovery.json");
        let guard = lock(&path).unwrap();
        let reentrant = lock(&path).unwrap();
        drop(reentrant);
        let (global, local) = journal_lock_names(&path);
        // Re-opening via the created namespace grants wait/release and denies WRITE_DAC.
        let opened = [global, local].into_iter().find_map(|candidate| {
            let wide = wide_nul(&candidate);
            // SAFETY: `wide` is NUL-terminated; any opened handle is closed below.
            unsafe {
                OpenMutexW(
                    SYNCHRONIZATION_ACCESS_RIGHTS(MUTEX_RIGHTS),
                    false,
                    windows::core::PCWSTR(wide.as_ptr()),
                )
                .ok()
                .map(|handle| (candidate, wide, handle))
            }
        });
        let (name, wide, handle) = opened.expect("created journal mutex must be openable");
        // SAFETY: `handle` and `wide` are valid; `handle` is closed once here.
        unsafe {
            let _ = CloseHandle(handle);
            let denied = OpenMutexW(
                SYNCHRONIZATION_ACCESS_RIGHTS(MUTEX_RIGHTS | 0x0004_0000),
                false,
                windows::core::PCWSTR(wide.as_ptr()),
            );
            assert!(denied.is_err(), "{name}: WRITE_DAC must be denied");
        }

        // Cross-thread mutual exclusion: another thread blocks until `guard` drops.
        let path_other = path.clone();
        let acquired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let acquired_other = acquired.clone();
        let waiter = std::thread::spawn(move || {
            let _other = lock(&path_other).unwrap();
            acquired_other.store(true, std::sync::atomic::Ordering::Release);
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!acquired.load(std::sync::atomic::Ordering::Acquire));
        drop(guard);
        waiter.join().unwrap();
        assert!(acquired.load(std::sync::atomic::Ordering::Acquire));
    }
}
