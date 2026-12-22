//! Local minidumps for unhandled native exceptions and Rust panics.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    io::{BufRead, Read, Write},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        OnceLock,
        atomic::{AtomicU32, Ordering},
    },
};
use windows::Win32::{
    Foundation::*,
    Storage::FileSystem::WriteFile,
    System::{
        Diagnostics::{
            Debug::*,
            ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
        },
        Threading::*,
    },
};

static REPORTER: OnceLock<Reporter> = OnceLock::new();
static WRITING: AtomicU32 = AtomicU32::new(0);

struct Reporter {
    child: Child,
    completed: OwnedHandle,
    directory: PathBuf,
}
impl Reporter {
    fn wait(&self) -> bool {
        // SAFETY: both handles are owned by `self.child` and `self.completed`, open while `self`
        // lives.
        unsafe {
            let process = HANDLE(self.child.as_raw_handle());
            if WaitForMultipleObjects(
                &[HANDLE(self.completed.as_raw_handle()), process],
                false,
                30_000,
            ) == WAIT_OBJECT_0
            {
                return true;
            }
            // The exception pointers cannot outlive the thread waiting here.
            let _ = TerminateProcess(process, 1);
            let _ = WaitForSingleObject(process, INFINITE);
            false
        }
    }
}
impl Drop for Reporter {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Serialize, Deserialize)]
struct Startup {
    parent: u32,
    completed: usize,
    directory: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DumpOutcome {
    NotStarted,
    Completed,
    Aborted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PanicHookAction {
    RunPrevious,
    TerminateImmediately,
}

fn panic_hook_action(outcome: DumpOutcome) -> PanicHookAction {
    match outcome {
        DumpOutcome::Aborted => PanicHookAction::TerminateImmediately,
        DumpOutcome::NotStarted | DumpOutcome::Completed => PanicHookAction::RunPrevious,
    }
}

fn dump_outcome(exceptions: *const EXCEPTION_POINTERS) -> DumpOutcome {
    let Some(reporter) = REPORTER.get() else {
        return DumpOutcome::NotStarted;
    };
    // SAFETY: GetCurrentThreadId has no preconditions.
    let thread = unsafe { GetCurrentThreadId() };
    while let Err(owner) = WRITING.compare_exchange(0, thread, Ordering::Acquire, Ordering::Relaxed)
    {
        if owner == thread {
            return DumpOutcome::NotStarted;
        }
        // A second crashing thread must not exit the process during a report.
        // SAFETY: Sleep has no preconditions.
        unsafe { Sleep(1) };
    }
    // No allocation, DLL loading or stdio locks on the faulting thread. The
    // helper reads these pointers while this thread keeps their storage alive.
    let mut request = [0u8; 12];
    request[..4].copy_from_slice(&thread.to_le_bytes());
    request[4..].copy_from_slice(&(exceptions as u64).to_le_bytes());
    let mut written = 0;
    // SAFETY: the stdin pipe handle is owned by the reporter child, which lives in REPORTER for the
    // rest of the process, and `request` and `written` outlive the call.
    let sent = unsafe {
        WriteFile(
            HANDLE(reporter.child.stdin.as_ref().unwrap().as_raw_handle()),
            Some(&request),
            Some(&mut written),
            None,
        )
        .is_ok()
            && written as usize == request.len()
    };
    let outcome = if !sent {
        DumpOutcome::NotStarted
    } else if reporter.wait() {
        DumpOutcome::Completed
    } else {
        // The helper may have died or been terminated while peer threads stay suspended.
        DumpOutcome::Aborted
    };
    WRITING.store(0, Ordering::Release);
    outcome
}

fn dump(exceptions: *const EXCEPTION_POINTERS) -> bool {
    dump_outcome(exceptions) == DumpOutcome::Completed
}
unsafe extern "system" fn unhandled(exceptions: *const EXCEPTION_POINTERS) -> i32 {
    dump(exceptions);
    1 // EXCEPTION_EXECUTE_HANDLER
}
pub fn initialize(directory: &Path) -> Result<()> {
    ensure!(
        REPORTER.get().is_none(),
        "crash reporting already initialized"
    );
    let directory = directory.join("crashes");
    std::fs::create_dir_all(&directory)?;
    prune_dumps(&directory);
    // SAFETY: CreateEventW returns a new event handle that nothing else owns.
    let completed =
        unsafe { OwnedHandle::from_raw_handle(CreateEventW(None, false, false, None)?.0) };
    let mut command = Command::new(std::env::current_exe()?);
    #[cfg(not(test))]
    command.arg("--crash-reporter");
    #[cfg(test)]
    command.args(["--exact", "crash::tests::reporter_process", "--ignored"]);
    // Start before a crash: creating a process can itself need the loader or heap.
    let mut reporter = Reporter {
        child: command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .context("starting crash reporter")?,
        completed,
        directory,
    };
    let mut remote = HANDLE::default();
    // SAFETY: both source handles are owned by `reporter`, and `remote` is a valid out-pointer.
    unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            HANDLE(reporter.completed.as_raw_handle()),
            HANDLE(reporter.child.as_raw_handle()),
            &mut remote,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        )?;
    }
    let startup = Startup {
        parent: std::process::id(),
        completed: remote.0 as usize,
        directory: reporter.directory.clone(),
    };
    let input = reporter.child.stdin.as_mut().unwrap();
    serde_json::to_writer(&mut *input, &startup)?;
    input.write_all(b"\n")?;
    ensure!(reporter.wait(), "crash reporter did not initialize");
    REPORTER
        .set(reporter)
        .map_err(|_| anyhow::anyhow!("crash reporting already initialized"))?;
    // SAFETY: `unhandled` has the signature the filter expects and stays valid for the whole
    // process.
    unsafe {
        SetUnhandledExceptionFilter(Some(unhandled));
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(reporter) = REPORTER.get() {
            let _ = std::fs::write(reporter.directory.join("panic.txt"), info.to_string());
        }
        if panic_hook_action(dump_outcome(std::ptr::null())) == PanicHookAction::RunPrevious {
            previous(info);
        } else {
            // Peer threads may still be suspended after a timed-out or terminated helper, so
            // invoking `previous` can deadlock on heap, loader, or stderr locks.
            // SAFETY: GetCurrentProcess returns the current process pseudo-handle.
            unsafe {
                let _ = TerminateProcess(GetCurrentProcess(), 101);
            }
            std::process::abort();
        }
    }));
    Ok(())
}

/// Crash dumps kept in the crashes directory: the newest few, and none older than the age cap.
/// Minidumps can hold memory contents, so they do not accumulate without bound on the PC.
const MAX_DUMPS: usize = 5;
const MAX_DUMP_AGE: std::time::Duration = std::time::Duration::from_secs(90 * 24 * 60 * 60);

/// Best-effort retention sweep of the crashes directory: deletes `.dmp` files beyond the newest
/// [`MAX_DUMPS`] or older than [`MAX_DUMP_AGE`]. Never fails startup; reports once what it removed.
fn prune_dumps(directory: &Path) {
    let now = std::time::SystemTime::now();
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let dumps: Vec<(PathBuf, std::time::SystemTime)> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "dmp"))
        .filter_map(|entry| {
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((entry.path(), modified))
        })
        .collect();
    let remove = select_dumps_to_delete(dumps, now);
    let mut removed = 0;
    for path in &remove {
        if std::fs::remove_file(path).is_ok() {
            removed += 1;
        }
    }
    if removed > 0 {
        tracing::warn!(
            "butterpollo: removed {removed} old crash dump(s) from {}",
            directory.display()
        );
    }
}

/// Which dumps a sweep removes: every `.dmp` past the newest [`MAX_DUMPS`], and any older than
/// [`MAX_DUMP_AGE`] at `now`, newest first.
fn select_dumps_to_delete(
    mut dumps: Vec<(PathBuf, std::time::SystemTime)>,
    now: std::time::SystemTime,
) -> Vec<PathBuf> {
    dumps.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    dumps
        .iter()
        .enumerate()
        .filter(|(index, (_, modified))| {
            *index >= MAX_DUMPS
                || now
                    .duration_since(*modified)
                    .is_ok_and(|age| age > MAX_DUMP_AGE)
        })
        .map(|(_, (path, _))| path.clone())
        .collect()
}

/// Private helper entry point; stdin and the completion event belong to the host.
pub fn reporter() -> Result<()> {
    let mut input = std::io::stdin().lock();
    let mut line = String::new();
    input.read_line(&mut line)?;
    let startup: Startup = serde_json::from_str(&line)?;
    // SAFETY: the host duplicated this event into this process for the helper alone, so it is ours
    // to own.
    let completed = unsafe { OwnedHandle::from_raw_handle(startup.completed as *mut _) };
    // SAFETY: OpenProcess returns a new process handle that nothing else owns.
    let process = unsafe {
        OwnedHandle::from_raw_handle(
            OpenProcess(
                PROCESS_QUERY_INFORMATION | PROCESS_VM_READ,
                false,
                startup.parent,
            )?
            .0,
        )
    };
    // SAFETY: `completed` is an owned event handle, open for the call.
    unsafe { SetEvent(HANDLE(completed.as_raw_handle()))? };
    loop {
        let mut request = [0u8; 12];
        if let Err(error) = input.read_exact(&mut request) {
            if error.kind() == std::io::ErrorKind::UnexpectedEof {
                return Ok(());
            }
            return Err(error.into());
        }
        let thread = u32::from_le_bytes(request[..4].try_into().unwrap());
        let exceptions = u64::from_le_bytes(request[4..].try_into().unwrap());
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis();
        let path = startup
            .directory
            .join(format!("butterpollo.{}.{stamp}.dmp", startup.parent));
        let mut result = Ok(());
        for attempt in 1..=3 {
            result = write(&process, startup.parent, thread, exceptions, &path)
                .with_context(|| format!("writing {} (attempt {attempt})", path.display()));
            if result.is_ok() {
                break;
            }
        }
        if let Err(error) = &result {
            // An empty dump says nothing; keep why it failed instead.
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::write(path.with_extension("error.txt"), format!("{error:#}"));
        }
        result?;
        // SAFETY: `completed` is an owned event handle, open for the call.
        unsafe { SetEvent(HANDLE(completed.as_raw_handle()))? };
    }
}

fn write(process: &OwnedHandle, id: u32, thread: u32, exceptions: u64, path: &Path) -> Result<()> {
    let file = std::fs::File::create(path)?;
    let exception = (exceptions != 0)
        .then(|| Exception::read(process, exceptions))
        .transpose()
        .context("reading the exception from the host")?;
    let pointers = exception.as_ref().map(|exception| EXCEPTION_POINTERS {
        ExceptionRecord: (&raw const exception.record).cast_mut(),
        ContextRecord: (&raw const exception.context).cast_mut(),
    });
    let info = pointers
        .as_ref()
        .map(|pointers| MINIDUMP_EXCEPTION_INFORMATION {
            ThreadId: thread,
            ExceptionPointers: (&raw const *pointers).cast_mut(),
            ClientPointers: false.into(),
        });
    {
        let _still = Suspended::threads(id, thread);
        // SAFETY: `process` and `file` are owned open handles, and `info` and the copies it
        // points to outlive the call.
        unsafe {
            // DbgHelp must never suspend threads in its own process: one of
            // them may own a loader/heap lock that the dump writer needs.
            MiniDumpWriteDump(
                HANDLE(process.as_raw_handle()),
                id,
                HANDLE(file.as_raw_handle()),
                MiniDumpNormal | MiniDumpWithThreadInfo | MiniDumpWithUnloadedModules,
                info.as_ref().map(|i| i as *const _),
                None,
                None,
            )?;
        }
    }
    file.sync_all()?;
    Ok(())
}

/// The exception, copied out of the host. Left to read it from the host (ClientPointers),
/// DbgHelp failed every dump with ERROR_PARTIAL_COPY on a CI runner whose CPU has AMX
/// (XState features 0x608e7), likely sizing the context's XSAVE area beyond what the host
/// wrote. A plain CONTEXT holds every register a stack trace needs.
struct Exception {
    record: EXCEPTION_RECORD,
    context: CONTEXT,
}
impl Exception {
    fn read(process: &OwnedHandle, address: u64) -> Result<Self> {
        let pointers: EXCEPTION_POINTERS = read_host(process, address)?;
        let mut record: EXCEPTION_RECORD = read_host(process, pointers.ExceptionRecord as u64)?;
        // A chained record would point into the host.
        record.ExceptionRecord = std::ptr::null_mut();
        let mut context: CONTEXT = read_host(process, pointers.ContextRecord as u64)?;
        context.ContextFlags.0 &= !(CONTEXT_XSTATE_AMD64.0 & !CONTEXT_AMD64.0);
        Ok(Self { record, context })
    }
}
fn read_host<T: Copy + Default>(process: &OwnedHandle, address: u64) -> Result<T> {
    let mut value = T::default();
    // SAFETY: `process` is an owned open handle, and the read fills at most `value`'s own bytes,
    // which plain-data Windows structs accept in any pattern.
    unsafe {
        ReadProcessMemory(
            HANDLE(process.as_raw_handle()),
            address as *const _,
            (&raw mut value).cast(),
            size_of::<T>(),
            None,
        )?;
    }
    Ok(value)
}

/// The host's threads, held still while DbgHelp reads them: a thread that exits or frees memory
/// mid-dump fails MiniDumpWriteDump and leaves an empty file. The reporting thread is left
/// running so its timeout still works if this helper hangs.
struct Suspended(Vec<OwnedHandle>);
impl Suspended {
    fn threads(process: u32, except: u32) -> Self {
        let mut threads = Vec::new();
        // SAFETY: the snapshot and thread handles are new handles owned here, `entry` outlives
        // each call, and each thread is suspended once and resumed once on drop.
        unsafe {
            let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else {
                return Self(threads);
            };
            let snapshot = OwnedHandle::from_raw_handle(snapshot.0);
            let mut entry = THREADENTRY32 {
                dwSize: size_of::<THREADENTRY32>() as u32,
                ..Default::default()
            };
            let mut found = Thread32First(HANDLE(snapshot.as_raw_handle()), &mut entry);
            while found.is_ok() {
                if entry.th32OwnerProcessID == process
                    && entry.th32ThreadID != except
                    && let Ok(handle) = OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID)
                {
                    let handle = OwnedHandle::from_raw_handle(handle.0);
                    if SuspendThread(HANDLE(handle.as_raw_handle())) != u32::MAX {
                        threads.push(handle);
                    }
                }
                found = Thread32Next(HANDLE(snapshot.as_raw_handle()), &mut entry);
            }
        }
        Self(threads)
    }
}
impl Drop for Suspended {
    fn drop(&mut self) {
        for thread in &self.0 {
            // SAFETY: each handle is an owned thread handle this helper suspended once.
            unsafe { ResumeThread(HANDLE(thread.as_raw_handle())) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "subprocess entry point"]
    fn reporter_process() {
        std::process::exit(if reporter().is_ok() { 0 } else { 1 });
    }

    #[test]
    #[ignore = "subprocess entry point"]
    fn crashing_process() {
        let directory = PathBuf::from(std::env::var_os("BUTTERPOLLO_CRASH_TEST_DIR").unwrap());
        // SAFETY: SetErrorMode only changes this process's error mode.
        unsafe { SetErrorMode(SEM_NOGPFAULTERRORBOX) };
        initialize(&directory).unwrap();
        std::fs::write(
            directory.join("thread.txt"),
            // SAFETY: GetCurrentThreadId has no preconditions.
            unsafe { GetCurrentThreadId() }.to_string(),
        )
        .unwrap();
        match std::env::var("BUTTERPOLLO_CRASH_TEST").unwrap().as_str() {
            // SAFETY: `Some(&[0x1234, 0x5678])` lives for the call and RaiseException copies it.
            "native" => unsafe { RaiseException(0xe042_5050, 1, Some(&[0x1234, 0x5678])) },
            "panic" => panic!("crash report regression"),
            "heap" => {
                use windows::Win32::System::Memory::*;
                // SAFETY: CreateEventW returns a new event handle that nothing else owns.
                let ready = unsafe {
                    OwnedHandle::from_raw_handle(CreateEventW(None, false, false, None).unwrap().0)
                };
                // SAFETY: CreateEventW returns a new event handle that nothing else owns.
                let release = unsafe {
                    OwnedHandle::from_raw_handle(CreateEventW(None, false, false, None).unwrap().0)
                };
                let ready_worker = ready.try_clone().unwrap();
                let release_worker = release.try_clone().unwrap();
                // SAFETY: the heap handle is the process heap and is unlocked once, and both event
                // handles are clones owned by the closure.
                let thread = std::thread::spawn(move || unsafe {
                    let heap = GetProcessHeap().unwrap();
                    HeapLock(heap).unwrap();
                    SetEvent(HANDLE(ready_worker.as_raw_handle())).unwrap();
                    WaitForSingleObject(HANDLE(release_worker.as_raw_handle()), INFINITE);
                    HeapUnlock(heap).unwrap();
                });
                // SAFETY: `ready` is an owned event handle, open for the wait.
                unsafe { WaitForSingleObject(HANDLE(ready.as_raw_handle()), INFINITE) };
                let written = dump(std::ptr::null());
                // SAFETY: `release` is an owned event handle, open for the call.
                unsafe { SetEvent(HANDLE(release.as_raw_handle())).unwrap() };
                thread.join().unwrap();
                assert!(written);
            }
            mode => panic!("unknown crash test {mode}"),
        }
    }

    #[test]
    fn retention_keeps_the_newest_few_and_drops_aged_dumps() {
        let now = std::time::SystemTime::now();
        let day = Duration::from_secs(24 * 60 * 60);
        let dump = |name: &str, age: Duration| (PathBuf::from(name), now - age);
        // Seven fresh dumps: only the two oldest go.
        let fresh: Vec<_> = (0..7)
            .map(|i| dump(&format!("fresh{i}.dmp"), day * (i as u32 + 1)))
            .collect();
        let mut gone = select_dumps_to_delete(fresh, now);
        gone.sort();
        assert_eq!(
            gone,
            vec![PathBuf::from("fresh5.dmp"), PathBuf::from("fresh6.dmp")]
        );
        // Within the count, anything past the age cap still goes.
        let aged = vec![dump("today.dmp", day), dump("old.dmp", MAX_DUMP_AGE + day)];
        assert_eq!(
            select_dumps_to_delete(aged, now),
            vec![PathBuf::from("old.dmp")]
        );
        // The sweep itself removes files from a real directory, bounded to the cap.
        let dir = tempfile::tempdir().unwrap();
        for i in 0..7 {
            std::fs::write(dir.path().join(format!("butterpollo.1.{i}.dmp")), b"MDMP").unwrap();
        }
        std::fs::write(dir.path().join("panic.txt"), b"kept").unwrap();
        prune_dumps(dir.path());
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left.len(), 6, "{left:?}");
        assert!(left.iter().any(|name| name == "panic.txt"), "{left:?}");
    }

    fn report(mode: &str) -> (tempfile::TempDir, Vec<u8>) {
        let directory = tempfile::tempdir().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash::tests::crashing_process", "--ignored"])
            .env("BUTTERPOLLO_CRASH_TEST_DIR", directory.path())
            .env("BUTTERPOLLO_CRASH_TEST", mode)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(40);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("{mode} crash report timed out");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            status.code().unwrap() as u32,
            match mode {
                "native" => 0xe042_5050,
                "panic" => 101,
                "heap" => 0,
                _ => unreachable!(),
            }
        );
        let files: Vec<_> = std::fs::read_dir(directory.path().join("crashes"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        let reports: Vec<_> = files
            .iter()
            .filter(|path| path.extension().is_some_and(|ext| ext == "dmp"))
            .collect();
        let errors: Vec<_> = files
            .iter()
            .filter(|path| path.to_string_lossy().ends_with(".error.txt"))
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect();
        assert_eq!(reports.len(), 1, "reporter errors: {errors:?}");
        let bytes = std::fs::read(reports[0]).unwrap();
        assert_eq!(&bytes[..4], b"MDMP");
        assert!(bytes.len() > 32);
        (directory, bytes)
    }

    fn read<T: Copy>(bytes: &[u8], offset: u32) -> T {
        let bytes = &bytes[offset as usize..][..size_of::<T>()];
        // SAFETY: the slice above is exactly size_of::<T>() bytes, and callers only read plain-data
        // minidump structs, which are valid for any bit pattern.
        unsafe { bytes.as_ptr().cast::<T>().read_unaligned() }
    }

    #[test]
    fn native_report_has_the_windows_minidump_signature() {
        let (directory, bytes) = report("native");
        let header: MINIDUMP_HEADER = read(&bytes, 0);
        let exception = (0..header.NumberOfStreams)
            .map(|index| {
                read::<MINIDUMP_DIRECTORY>(
                    &bytes,
                    header.StreamDirectoryRva + index * size_of::<MINIDUMP_DIRECTORY>() as u32,
                )
            })
            .find(|stream| stream.StreamType == ExceptionStream.0 as u32)
            .unwrap();
        let exception: MINIDUMP_EXCEPTION_STREAM = read(&bytes, exception.Location.Rva);
        let thread = std::fs::read_to_string(directory.path().join("thread.txt"))
            .unwrap()
            .parse::<u32>()
            .unwrap();
        assert_eq!({ exception.ThreadId }, thread);
        assert_eq!({ exception.ExceptionRecord.ExceptionCode }, 0xe042_5050);
        assert_eq!({ exception.ExceptionRecord.NumberParameters }, 2);
        assert_eq!(
            &{ exception.ExceptionRecord.ExceptionInformation }[..2],
            &[0x1234, 0x5678]
        );
        let context: CONTEXT = read(&bytes, exception.ThreadContext.Rva);
        assert_ne!(context.Rip, 0);
        assert_eq!({ exception.ExceptionRecord.ExceptionAddress }, context.Rip);
    }

    #[test]
    fn panic_still_produces_a_report() {
        let (directory, _) = report("panic");
        let panic = std::fs::read_to_string(directory.path().join("crashes/panic.txt")).unwrap();
        assert!(panic.contains("crash report regression"));
    }

    #[test]
    fn report_does_not_need_the_target_process_heap() {
        report("heap");
    }

    #[test]
    fn aborted_dump_skips_previous_panic_hook_to_avoid_suspended_thread_deadlock() {
        assert_eq!(
            panic_hook_action(DumpOutcome::NotStarted),
            PanicHookAction::RunPrevious
        );
        assert_eq!(
            panic_hook_action(DumpOutcome::Completed),
            PanicHookAction::RunPrevious
        );
        assert_eq!(
            panic_hook_action(DumpOutcome::Aborted),
            PanicHookAction::TerminateImmediately
        );
    }
}
