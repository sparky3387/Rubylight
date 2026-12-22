//! The Quick Suspend watchdog and the recovery of a journal a host left behind.
//!
//! While a game is suspended the host keeps a helper process beside it
//! (`butterpollo.exe --quick-suspend-watch HOST_PID --config-dir PROFILE`),
//! started outside the host's job where Windows allows it, so that a service
//! stop that ends the host's job leaves it running. The helper waits for the
//! host to exit; if the host goes while the journal it wrote still names
//! processes, the helper resumes them. When the host resumes the game itself,
//! it tells the helper (a named event) and the helper exits.
//!
//! A host that starts recovers any journal a host that no longer runs left
//! ([`recover_at_start`]): after a reboot nothing it names still runs, and the
//! journal is simply cleared. The journal's reads and writes are serialised by
//! a named mutex, so the helper of a crashed host and the next host never act
//! on it at once.
//!
//! Both names live in `Global\`: after a user switch the service starts the
//! next host in another Windows session while the last host's helper may still
//! run, and a `Local\` name would give each its own mutex. Each object is made
//! with a descriptor that lets only SYSTEM, Administrators and the account that
//! made it wait for it and signal it, so a program of the signed-in user can
//! neither set the helper's event nor hold the journal's mutex; a name another
//! account took first fails loudly with access denied instead of waiting.
use super::{inspect::created_at, owned, raw, suspend};
use anyhow::{Context, Result, bail};
use butterpollo_session::quick_suspend::{self, Journal, Recovery, journal};
use std::{
    os::windows::io::OwnedHandle,
    path::Path,
    process::{Child, Command},
    sync::Mutex,
};
use windows::Win32::{
    Foundation::*,
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    },
    System::Threading::*,
};

/// This host's helper and the event that tells it nothing is suspended.
static WATCH: Mutex<Option<(Child, OwnedHandle)>> = Mutex::new(None);

/// What every opener of the journal's mutex asks for: wait for it, release it,
/// and read its owner to reject a name squatted by an untrusted account.
const MUTEX_RIGHTS: u32 = 0x0012_0001;
/// What every opener of the helper's event asks for: wait for it, set or reset it,
/// and read its owner to reject a name squatted by an untrusted account.
const EVENT_RIGHTS: u32 = 0x0012_0002;

/// A security descriptor that grants `rights` to SYSTEM, Administrators and
/// the object's owner (the account that made it), and nothing to anyone else.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn new(rights: u32) -> Result<Self> {
        let sddl: Vec<u16> =
            format!("D:P(A;;{rights:#x};;;SY)(A;;{rights:#x};;;BA)(A;;{rights:#x};;;OW)\0")
                .encode_utf16()
                .collect();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the string is NUL-terminated and outlives the call; the
        // descriptor it allocates is freed once, by Drop.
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
        // SAFETY: the descriptor came from ConvertStringSecurityDescriptorToSecurityDescriptorW
        // and is freed only here.
        let _ = unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The name of the event the host `host_pid` sets once nothing it suspended is left.
fn done_event_name(host_pid: u32) -> String {
    format!("Global\\Butterpollo.QuickSuspendWatch.{host_pid}")
}

/// The name of the journal's mutex for `profile`: FNV-1a over the lowercased
/// path, one lock per profile.
fn journal_lock_name(profile: &Path) -> String {
    let hash = profile
        .to_string_lossy()
        .to_lowercase()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("Global\\Butterpollo.QuickSuspendJournal.{hash:x}")
}

/// Reject a `Global\` kernel object pre-created (squatted) by an untrusted account.
fn verify_trusted_object(handle: HANDLE, label: &str) -> Result<()> {
    let owner =
        super::handle_owner(handle).with_context(|| format!("reading the owner of {label}"))?;
    if !super::trusted_owner(&owner)? {
        bail!("{label} is owned by an untrusted account ({owner})");
    }
    Ok(())
}

/// The event a host sets once nothing it suspended is left.
fn done_event(host_pid: u32) -> Result<OwnedHandle> {
    let name = wide(&done_event_name(host_pid));
    let descriptor = Descriptor::new(EVENT_RIGHTS)?;
    let attributes = descriptor.attributes();
    // SAFETY: the name and the attributes outlive the call, which copies the
    // descriptor; the handle is owned once.
    let event = owned(
        unsafe {
            CreateEventExW(
                Some(&attributes),
                windows::core::PCWSTR(name.as_ptr()),
                CREATE_EVENT_MANUAL_RESET,
                EVENT_RIGHTS,
            )
        }
        .context("opening the Quick Suspend watchdog's event")?,
    );
    verify_trusted_object(raw(&event), "the Quick Suspend watchdog's event")?;
    Ok(event)
}

/// The journal's lock: held while it is read and changed.
pub struct JournalLock(OwnedHandle);
impl Drop for JournalLock {
    fn drop(&mut self) {
        // SAFETY: `lock` acquired this mutex on this thread; the handle closes with `self.0`.
        unsafe {
            let _ = ReleaseMutex(raw(&self.0));
        }
    }
}

/// Take the lock of the journal in `profile`.
pub fn lock(profile: &Path) -> Result<JournalLock> {
    let name = wide(&journal_lock_name(profile));
    let descriptor = Descriptor::new(MUTEX_RIGHTS)?;
    let attributes = descriptor.attributes();
    // SAFETY: the name and the attributes outlive the call, which copies the
    // descriptor; the handle is owned at once and released by the guard only
    // after this thread acquired it.
    unsafe {
        let mutex = owned(
            CreateMutexExW(
                Some(&attributes),
                windows::core::PCWSTR(name.as_ptr()),
                0,
                MUTEX_RIGHTS,
            )
            .context("opening the Quick Suspend journal's lock")?,
        );
        verify_trusted_object(raw(&mutex), "the Quick Suspend journal's lock")?;
        let waited = WaitForSingleObject(raw(&mutex), 30_000);
        if waited != WAIT_OBJECT_0 && waited != WAIT_ABANDONED {
            bail!("the Quick Suspend journal is busy");
        }
        Ok(JournalLock(mutex))
    }
}

/// This process's identity: id and creation time.
pub fn me() -> (u32, u64) {
    let pid = std::process::id();
    (pid, super::creation_time(pid))
}

/// Start this host's helper for `profile` unless it runs. A suspend that
/// cannot start it does not suspend.
pub fn watch(profile: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt;
    let mut slot = WATCH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((child, _)) = slot.as_mut()
        && child.try_wait()?.is_none()
    {
        return Ok(());
    }
    let done = done_event(std::process::id())?;
    // SAFETY: the event is owned and open; a helper that ran before has exited.
    unsafe { ResetEvent(raw(&done))? };
    let spawn = |flags: u32| -> Result<Child> {
        Ok(Command::new(std::env::current_exe()?)
            .arg("--quick-suspend-watch")
            .arg(std::process::id().to_string())
            .arg("--config-dir")
            .arg(profile)
            .creation_flags(flags)
            .spawn()?)
    };
    // Out of the host's job, so that a service stop does not end it with the
    // host. A job that forbids that (a terminal, a launcher) refuses with
    // access denied; the helper then stays in it and still covers a crash.
    let child = spawn(CREATE_BREAKAWAY_FROM_JOB.0 | CREATE_NO_WINDOW.0)
        .or_else(|error| {
            tracing::warn!(%error, "the Quick Suspend watchdog cannot leave the host's job; a stop of the whole job ends it too, and the next start resumes the game");
            spawn(CREATE_NO_WINDOW.0)
        })
        .context("starting the Quick Suspend watchdog")?;
    *slot = Some((child, done));
    Ok(())
}

/// Tell this host's helper that nothing is suspended any more, and let it go.
pub fn release() {
    let taken = {
        let mut slot = WATCH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let taken = slot.take();
        if let Some((_, ref done)) = taken {
            // Signal under `WATCH` before releasing the lock so a concurrent `watch()`
            // cannot `ResetEvent` and spawn a new watchdog on this shared named event
            // before our `SetEvent` runs.
            // SAFETY: `done` is an owned, open event handle.
            let _ = unsafe { SetEvent(raw(done)) };
        }
        taken
    };
    let Some((child, _done)) = taken else {
        return;
    };
    // Drop `WATCH` before waiting on the process so concurrent `watch()`/`release()` callers are
    // never serialized behind up to 500 ms + 2 s of helper teardown. Keep `_done` alive across
    // child teardown so the named event object stays open while the child observes it.
    release_child(
        child,
        std::time::Duration::from_millis(500),
        std::time::Duration::from_secs(2),
    );
}

fn release_child(
    mut child: Child,
    grace: std::time::Duration,
    kill_wait: std::time::Duration,
) -> bool {
    use std::os::windows::io::AsRawHandle;
    let process = HANDLE(child.as_raw_handle());
    let grace_ms = grace.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    // SAFETY: `process` belongs to `child`, which outlives the wait.
    if unsafe { WaitForSingleObject(process, grace_ms) } == WAIT_OBJECT_0 {
        let _ = child.try_wait();
        return true;
    }
    tracing::warn!(
        "the Quick Suspend watchdog did not exit within {} ms; stopping it",
        grace_ms
    );
    let _ = child.kill();
    let kill_ms = kill_wait.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    // SAFETY: `process` belongs to `child`; bound the post-kill wait so an unkillable child
    // cannot hang `release()`.
    if unsafe { WaitForSingleObject(process, kill_ms) } == WAIT_OBJECT_0 {
        let _ = child.try_wait();
    } else {
        tracing::warn!(
            "the Quick Suspend watchdog did not exit within {} ms after kill",
            kill_ms
        );
    }
    false
}

/// The helper's work: wait for the host `host_pid` to exit or to say nothing
/// is suspended, and in the first case resume what its journal names.
pub fn wait_and_recover(host_pid: u32, profile: &Path) -> Result<Option<Recovery>> {
    let done = done_event(host_pid)?;
    let Some(owner) = ({
        let _lock = lock(profile)?;
        journal::load(profile)?
    }) else {
        return Ok(None);
    };
    if owner.host_pid != host_pid {
        return Ok(None);
    }
    // SAFETY: OpenProcess has no preconditions; the handle is owned at once.
    let host = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            host_pid,
        )
    }
    .ok()
    .map(owned);
    if let Some(host) = &host
        && created_at(raw(host)) == owner.host_started
    {
        // SAFETY: both handles are owned and open for the wait.
        let waited = unsafe { WaitForMultipleObjects(&[raw(host), raw(&done)], false, INFINITE) };
        if waited == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
            return Ok(None);
        }
        if waited != WAIT_OBJECT_0 {
            bail!("waiting for the host failed");
        }
    }
    let host = (owner.host_pid, owner.host_started);
    recover_owned(profile, |journal| {
        (journal.host_pid, journal.host_started) == host
    })
    .map(|found| found.map(|(_, recovery)| recovery))
}

/// At a host's start: resume what a journal of a host that no longer runs
/// names, and clear it. An unreadable journal is set aside (`.bad`) and
/// reported, never guessed at.
pub fn recover_at_start(profile: &Path) -> Result<Option<(Journal, Recovery)>> {
    let me = me();
    {
        let _lock = lock(profile)?;
        if let Err(error) = journal::load(profile) {
            let aside = journal::set_aside(profile)?;
            bail!("{error:#}; it was set aside as {}", aside.display());
        }
    }
    recover_owned(profile, |journal| {
        quick_suspend::stale(journal, me, suspend::alive)
    })
}

/// Recover the journal in `profile` when `owns` says it is this caller's to
/// recover: what resumed or exited leaves it, a process that failed to resume
/// stays for the next try.
fn recover_owned(
    profile: &Path,
    owns: impl Fn(&Journal) -> bool,
) -> Result<Option<(Journal, Recovery)>> {
    let _lock = lock(profile)?;
    let Some(journal) = journal::load(profile)? else {
        return Ok(None);
    };
    if !owns(&journal) {
        return Ok(None);
    }
    let recovery = quick_suspend::recover(&journal, &mut suspend::Thaw);
    if recovery.complete() {
        journal::remove(profile)?;
    } else {
        let mut left = journal.clone();
        left.processes = recovery
            .failed
            .iter()
            .map(|(record, _)| record.clone())
            .collect();
        journal::save(profile, &left)?;
    }
    Ok(Some((journal, recovery)))
}

#[cfg(test)]
mod tests {
    use super::super::suspend::tests::{sleeper, suspend_count};
    use super::*;
    use butterpollo_session::quick_suspend::Record;

    fn journal_for(host: (u32, u64), pid: u32, started: u64) -> Journal {
        let mut journal = Journal::new(host, "Test Game", 1);
        journal.processes.push(Record {
            pid,
            started,
            name: "PING.EXE".into(),
        });
        journal
    }

    #[test]
    fn a_journal_a_gone_host_left_is_resumed_and_cleared_at_start() {
        let profile = tempfile::tempdir().unwrap();
        let game = sleeper();
        let pid = game.0.id();
        let started = crate::process::creation_time(pid);
        // A host that crashed: its id and creation time no longer run.
        journal::save(
            profile.path(),
            &journal_for((u32::MAX - 3, 1), pid, started),
        )
        .unwrap();
        suspend::suspend(pid, started).unwrap();
        assert_eq!(suspend_count(pid), 1);
        let (journal, recovery) = recover_at_start(profile.path()).unwrap().unwrap();
        assert_eq!(journal.app_title, "Test Game");
        assert_eq!(recovery.resumed, ["PING.EXE"]);
        assert_eq!(suspend_count(pid), 0);
        assert_eq!(journal::load(profile.path()).unwrap(), None);
        // Nothing left: a second start finds nothing.
        assert_eq!(recover_at_start(profile.path()).unwrap(), None);
    }

    #[test]
    fn a_running_hosts_journal_is_left_alone_and_a_bad_one_set_aside() {
        let profile = tempfile::tempdir().unwrap();
        let other_host = sleeper();
        let host = (
            other_host.0.id(),
            crate::process::creation_time(other_host.0.id()),
        );
        journal::save(profile.path(), &journal_for(host, u32::MAX - 7, 1)).unwrap();
        assert_eq!(recover_at_start(profile.path()).unwrap(), None);
        assert!(journal::load(profile.path()).unwrap().is_some());
        // Its watchdog, once that host is gone, resumes and clears it.
        drop(other_host);
        let recovery = wait_and_recover(host.0, profile.path()).unwrap().unwrap();
        assert_eq!(recovery.gone, 1);
        assert_eq!(journal::load(profile.path()).unwrap(), None);
        // An unreadable journal is kept aside for a look, never guessed at.
        std::fs::write(journal::path(profile.path()), b"{").unwrap();
        assert!(recover_at_start(profile.path()).is_err());
        assert!(profile.path().join("quick-suspend.json.bad").exists());
        assert_eq!(journal::load(profile.path()).unwrap(), None);
    }

    #[test]
    fn the_lock_and_the_event_are_global_restricted_and_shared_by_every_opener() {
        let profile = tempfile::tempdir().unwrap();
        // One name in every Windows session, so a helper and the next host
        // after a user switch take the same lock.
        assert!(journal_lock_name(profile.path()).starts_with("Global\\"));
        assert!(done_event_name(7).starts_with("Global\\"));
        assert_eq!(
            journal_lock_name(Path::new(r"C:\Profile")),
            journal_lock_name(Path::new(r"c:\profile"))
        );
        // SYSTEM, Administrators and the object's owner, nobody else.
        let descriptor = Descriptor::new(MUTEX_RIGHTS).unwrap();
        let mut text = windows::core::PWSTR::null();
        // SAFETY: the descriptor is valid; the string it returns is freed once below.
        let sddl = unsafe {
            windows::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor.0,
                SDDL_REVISION_1,
                windows::Win32::Security::DACL_SECURITY_INFORMATION,
                &mut text,
                None,
            )
            .unwrap();
            let sddl = text.to_string().unwrap();
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
            sddl
        };
        assert_eq!(
            sddl,
            "D:P(A;;0x120001;;;SY)(A;;0x120001;;;BA)(A;;0x120001;;;OW)"
        );
        // Taken, let go and taken again by this account.
        drop(lock(profile.path()).unwrap());
        drop(lock(profile.path()).unwrap());
        // A second opener, as the helper is, shares the host's event.
        let pid = u32::MAX - 11;
        let host = done_event(pid).unwrap();
        let helper = done_event(pid).unwrap();
        // SAFETY: both handles are owned and open.
        unsafe {
            assert_eq!(WaitForSingleObject(raw(&helper), 0), WAIT_TIMEOUT);
            SetEvent(raw(&host)).unwrap();
            assert_eq!(WaitForSingleObject(raw(&helper), 0), WAIT_OBJECT_0);
        }
    }

    #[test]
    fn a_watchdog_ignores_another_hosts_journal() {
        let profile = tempfile::tempdir().unwrap();
        journal::save(profile.path(), &journal_for((7, 1), u32::MAX - 7, 1)).unwrap();
        assert_eq!(wait_and_recover(8, profile.path()).unwrap(), None);
        assert!(journal::load(profile.path()).unwrap().is_some());
    }

    #[test]
    fn wait_and_recover_locks_the_initial_journal_load_and_releases_before_waiting() {
        let profile = tempfile::tempdir().unwrap();
        let other_host = sleeper();
        let host = (
            other_host.0.id(),
            crate::process::creation_time(other_host.0.id()),
        );
        let done = done_event(host.0).unwrap();
        // SAFETY: `done` is an owned event handle.
        unsafe { ResetEvent(raw(&done)).unwrap() };
        journal::save(profile.path(), &journal_for(host, u32::MAX - 7, 1)).unwrap();

        // Hold the journal lock while spawning `wait_and_recover` so it must wait to load.
        let held = lock(profile.path()).unwrap();
        let dir = profile.path().to_path_buf();
        let watch = std::thread::spawn(move || wait_and_recover(host.0, &dir));
        // Give the thread a moment to block on `lock(profile)`, then release it.
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!watch.is_finished());
        drop(held);

        // Once the thread reaches WaitForMultipleObjects, the lock is free again.
        std::thread::sleep(std::time::Duration::from_millis(50));
        drop(lock(profile.path()).unwrap());
        assert!(!watch.is_finished());

        // Signal done so wait_and_recover exits cleanly without touching the sleeper.
        // SAFETY: `done` is an owned event handle.
        unsafe { SetEvent(raw(&done)).unwrap() };
        assert_eq!(watch.join().unwrap().unwrap(), None);
        drop(other_host);
    }

    #[test]
    fn release_drops_watch_lock_before_waiting_and_kills_stuck_child() {
        use std::os::windows::{io::AsHandle, process::CommandExt};
        use std::process::Stdio;

        let done = done_event(std::process::id()).unwrap();
        // SAFETY: `done` is an owned manual-reset event handle.
        unsafe { ResetEvent(raw(&done)).unwrap() };
        let notified = done.try_clone().unwrap();
        // Let release() own the timer directly so killing it cannot orphan a grandchild.
        let child = Command::new("ping.exe")
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .unwrap();
        let process = child.as_handle().try_clone_to_owned().unwrap();
        {
            let mut slot = WATCH
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some((child, done));
        }
        let releaser = std::thread::spawn(release);
        // release() signals the event just before waiting 500 ms for the child.
        // SAFETY: our copy keeps the event open for the wait.
        let signalled = unsafe { WaitForSingleObject(raw(&notified), 5_000) };
        // `SetEvent` runs immediately before dropping `WATCH`, so poll briefly (well below
        // the 500 ms child grace wait) to confirm `WATCH` is released before waiting on the child.
        let lock_deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
        let mut unlocked = false;
        while std::time::Instant::now() < lock_deadline {
            if WATCH.try_lock().is_ok_and(|slot| slot.is_none()) {
                unlocked = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        // SAFETY: the process handle is still owned here.
        let waiting = unsafe { WaitForSingleObject(raw(&process), 0) };
        let result = releaser.join();
        // SAFETY: our copy stays open after release() drops the child.
        let exited = unsafe { WaitForSingleObject(raw(&process), 0) };
        if exited == WAIT_TIMEOUT {
            // Clean up even if release() regresses. Assert its original result below.
            // SAFETY: the duplicated child handle retains termination and wait rights.
            unsafe {
                let _ = TerminateProcess(raw(&process), 1);
                WaitForSingleObject(raw(&process), 2_000);
            }
        }
        result.unwrap();
        assert_eq!(signalled, WAIT_OBJECT_0);
        assert!(unlocked);
        assert_eq!(waiting, WAIT_TIMEOUT);
        assert_eq!(exited, WAIT_OBJECT_0);
    }
}
