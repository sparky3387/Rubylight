//! Windows facilities setup needs: elevation, commands, services, registry,
//! processes, firewall rules, shortcuts and folder permissions.
mod pending_renames;
mod registry;
mod security;
mod services;

#[cfg(test)]
pub(crate) use pending_renames::{prune_pending_rename_words, rename_aside_for_delete};
pub use pending_renames::{prune_pending_renames, remove_file_later};
pub use registry::{
    Value, delete_key, delete_value, registry_dword, registry_string, registry_string_view,
    subkeys, values, write_key,
};
pub(crate) use security::other_writer;
#[cfg(test)]
pub(crate) use security::{INHERIT_OPERATIONS, trusted_folder};
pub use security::{
    Untrusted, create_restricted, inherit_contents, no_reparse_ancestors, no_reparse_points,
    restrict, restrict_except, trusted_ancestors, trusted_parents, trusted_tree,
};
pub use services::{
    delete_service, install_service, service_program, service_running, set_service_display_name,
    start_service, start_service_unless_disabled, stop_service, wait_stopped,
};

use crate::log::line;
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::Read,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use windows::{
    Win32::{Foundation::CloseHandle, System::Threading::*, UI::Shell::*},
    core::{HSTRING, PCWSTR},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// Run a program without a window, logging its command line and output.
/// Returns the exit code and the output (stdout, then stderr); a program
/// still running at `timeout` is killed.
pub fn run(program: &str, args: &[&str], timeout: Duration) -> Result<(i32, String)> {
    line(format!("> {program} {}", args.join(" ")));
    let mut command = Command::new(program);
    command.args(args);
    finish(command, program, timeout)
}
/// Run `program` directly via `CreateProcessW` (no `cmd.exe` shell parsing)
/// with `raw_args` appended verbatim to the command line. Used for legacy
/// uninstallers (including NSIS `_?=<folder>` with spaces or `&` in paths).
pub fn run_raw(program: &str, raw_args: &str, timeout: Duration) -> Result<(i32, String)> {
    line(format!("> {program} {raw_args}"));
    let mut command = Command::new(program);
    if !raw_args.is_empty() {
        command.raw_arg(raw_args);
    }
    finish(command, program, timeout)
}
/// Split a registry uninstall command line into `(executable, raw_arguments)`
/// without invoking `cmd.exe`. Relative `msiexec.exe` names are pinned to
/// `System32` so a planted `msiexec.exe` in Downloads is never executed.
pub fn split_command_line(command: &str) -> Option<(String, &str)> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (program, rest) = if let Some(after_quote) = trimmed.strip_prefix('"') {
        let close = after_quote.find('"')?;
        let prog = after_quote[..close].trim();
        let rest = after_quote[close + 1..].trim_start();
        (prog, rest)
    } else {
        let lower = trimmed.to_ascii_lowercase();
        let exe_end = lower.match_indices(".exe").find_map(|(pos, _)| {
            let end = pos + 4;
            let boundary = trimmed[end..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace);
            boundary.then_some(end)
        });
        if let Some(end) = exe_end {
            (trimmed[..end].trim(), trimmed[end..].trim_start())
        } else if let Some(space) = trimmed.find(char::is_whitespace) {
            (&trimmed[..space], trimmed[space..].trim_start())
        } else {
            (trimmed, "")
        }
    };
    if program.is_empty() {
        return None;
    }
    let resolved =
        if program.eq_ignore_ascii_case("msiexec.exe") || program.eq_ignore_ascii_case("msiexec") {
            system32("msiexec.exe")
        } else {
            program.to_owned()
        };
    Some((resolved, rest))
}
/// Run `cmd.exe /D /S /C "<line>"` with `line` passed through untouched, so
/// the quoted paths inside it reach cmd as written. `run` escapes embedded
/// quotes as `\"`, which cmd does not understand.
#[cfg(test)]
pub fn run_cmd(line_text: &str, timeout: Duration) -> Result<(i32, String)> {
    let program = system32("cmd.exe");
    line(format!("> {program} /D /S /C \"{line_text}\""));
    let mut command = Command::new(&program);
    command.raw_arg(cmd_line(line_text));
    finish(command, &program, timeout)
}
/// The arguments of `cmd.exe /D /S /C`: with /S, cmd removes only the outer
/// quotes and runs the rest as typed.
pub fn cmd_line(line_text: &str) -> String {
    format!("/D /S /C \"{line_text}\"")
}
fn finish(mut command: Command, program: &str, timeout: Duration) -> Result<(i32, String)> {
    let mut child = command
        // A PowerShell 7 parent (a script running setup) leaves its module
        // path behind, and Windows PowerShell 5.1 then fails to load its own
        // modules: the driver scripts could not check signatures.
        .env_remove("PSModulePath")
        // The host's plan for `--apply-wake-settings`: setup's own run plans
        // for this PC, never with a plan from the environment it inherited.
        .env_remove("BUTTERPOLLO_WAKE_FIX")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .with_context(|| format!("starting {program}"))?;
    // Readers report over a channel instead of being joined: a grandchild that inherited
    // stdout/stderr keeps the pipe open after the child dies (or is killed at the deadline),
    // and an unbounded join would hang setup forever past its own timeout. Collection below
    // is bounded by a short grace period; a still-blocked reader is abandoned.
    let (tx, rx) = std::sync::mpsc::channel::<(usize, String)>();
    let streams: Vec<Box<dyn Read + Send>> = [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    .collect();
    let reader_count = streams.len();
    for (index, mut stream) in streams.into_iter().enumerate() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            // Bounded: an abandoned reader (pipe held by a grandchild) must not buffer without limit.
            let _ = stream
                .by_ref()
                .take(4 * 1024 * 1024)
                .read_to_end(&mut bytes);
            let _ = tx.send((index, String::from_utf8_lossy(&bytes).into_owned()));
        });
    }
    drop(tx);
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut outputs: Vec<(usize, String)> = Vec::new();
    let grace_deadline = Instant::now() + Duration::from_secs(2);
    while outputs.len() < reader_count {
        let Some(remaining) = grace_deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        match rx.recv_timeout(remaining) {
            Ok(output) => outputs.push(output),
            Err(_) => break,
        }
    }
    outputs.sort_by_key(|(index, _)| *index);
    let mut text = String::new();
    for (_, output) in outputs {
        if !output.trim().is_empty() {
            line(output.trim_end());
            text.push_str(output.trim_end());
            text.push('\n');
        }
    }
    let Some(status) = status else {
        bail!("{program} did not finish within {} s", timeout.as_secs());
    };
    let code = status.code().unwrap_or(-1);
    line(format!("  exit code {code}"));
    Ok((code, text))
}
/// A program run as SYSTEM that had not finished at its deadline. Deleting
/// the task does not stop it: it goes on in the background, as the USB/IP
/// step did 40 s after setup gave up on it, so it has not failed (yet).
#[derive(Debug)]
pub struct StillRunning {
    pub program: String,
    pub seconds: u64,
}
impl std::fmt::Display for StillRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} was still running after {} s",
            self.program, self.seconds
        )
    }
}
impl std::error::Error for StillRunning {}
/// Run a program as LocalSystem through a one-time scheduled task and return
/// its exit code and output. Vibepollo's driver scripts run as SYSTEM under
/// Windows Installer: as an administrator, the display driver's health
/// check cannot open the driver and needlessly reinstalls it.
///
/// Task files live inside an administrators-only directory: `install\.staging\tasks`
/// when `install` itself is trusted (owned by SYSTEM/Administrators/TrustedInstaller
/// with no non-admin writer or reparse points), otherwise an ephemeral random
/// restricted directory created directly under `%ProgramData%` (never under an
/// unverified `ProgramData\Butterpollo`).
/// Whether `install` is an existing, administrators-only directory whose
/// ancestors are also trusted (fails closed on missing folders or ACL errors).
fn install_task_root_usable(install: &Path) -> bool {
    trusted_parents(install).is_ok() && trusted_dir_only(install).is_ok()
}
/// Create a fresh, administrators-only ephemeral task folder under
/// `fallback_root` after checking `fallback_root` and its ancestors
/// non-recursively (sibling junctions in `%ProgramData%` must not fail it).
fn create_ephemeral_task_root(fallback_root: &Path) -> Result<PathBuf> {
    let ephemeral = fallback_root.join(random_task_id()?);
    trusted_parents(&ephemeral)?;
    create_restricted(&ephemeral, false)?;
    Ok(ephemeral)
}
/// Whether the current process token runs as `NT AUTHORITY\SYSTEM` (`WinLocalSystemSid`).
pub fn is_local_system() -> bool {
    use windows::Win32::{
        Foundation::HANDLE,
        Security::{
            GetTokenInformation, IsWellKnownSid, TOKEN_QUERY, TOKEN_USER, TokenUser,
            WinLocalSystemSid,
        },
    };
    let mut token = HANDLE::default();
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle; `token` is closed before returning.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let mut needed = 0u32;
    // SAFETY: querying the required `TOKEN_USER` buffer byte count into `needed`.
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
    const { assert!(std::mem::align_of::<TOKEN_USER>() <= std::mem::align_of::<u64>()) };
    let mut buf = vec![0u64; (needed as usize).div_ceil(std::mem::size_of::<u64>())];
    let cap_bytes = buf.len() * std::mem::size_of::<u64>();
    let result = if needed as usize >= std::mem::size_of::<TOKEN_USER>()
        && cap_bytes >= needed as usize
        // SAFETY: `buf` is 8-byte aligned and holds at least `needed` bytes for `TOKEN_USER`.
        && unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                Some(buf.as_mut_ptr().cast()),
                needed,
                &mut needed,
            )
        }
        .is_ok()
    {
        // SAFETY: `GetTokenInformation(TokenUser, ...)` succeeded and wrote a properly aligned `TOKEN_USER`.
        let user = unsafe { &*buf.as_ptr().cast::<TOKEN_USER>() };
        // SAFETY: `user.User.Sid` points into `buf` for the duration of this call.
        unsafe { IsWellKnownSid(user.User.Sid, WinLocalSystemSid) }.as_bool()
    } else {
        false
    };
    // SAFETY: `token` was opened by `OpenProcessToken` above.
    let _ = unsafe { CloseHandle(token) };
    result
}

pub fn run_as_system(
    install: &Path,
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<(i32, String)> {
    // When already running as LocalSystem (e.g. `butterpollo-service.exe` invoking
    // `butterpollo-setup.exe --repair-drivers`), execute directly instead of creating a
    // scheduled task under `.staging\tasks`, which can fail in Session 0 (`G0-P1-CODE28-DRIVERS`).
    if is_local_system() {
        line(format!("as SYSTEM (direct)> {program} {args:?}"));
        return run(program, args, timeout);
    }
    if install_task_root_usable(install) {
        let staging = crate::install::staging_root(install);
        let staged = match std::fs::symlink_metadata(&staging) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                create_restricted(&staging, false)
            }
            Err(error) => Err(error.into()),
            Ok(_) => trusted_dir_only(&staging),
        };
        if let Err(err) = staged {
            line(format!(
                "staging task folder {} unavailable ({err:#}); falling back to ProgramData",
                staging.display()
            ));
        } else {
            let work = staging.join("tasks");
            let result = run_as_system_in(&work, program, args, timeout);
            let _ = std::fs::remove_dir(&work);
            let _ = std::fs::remove_dir(&staging);
            match result {
                Ok(ok) => return Ok(ok),
                Err(err) if err.is::<StillRunning>() => return Err(err),
                Err(err) => {
                    line(format!(
                        "scheduled task in {} failed ({err:#}); retrying via ProgramData",
                        work.display()
                    ));
                }
            }
        }
    }
    let root = program_data();
    let ephemeral = create_ephemeral_task_root(&root)?;
    let result = run_as_system_in(&ephemeral, program, args, timeout);
    // A task that is still running reads its script incrementally; deleting its folder
    // would corrupt the run in the background. Keep it, as run_as_system_in keeps run_dir.
    if !result
        .as_ref()
        .is_err_and(|error| error.is::<StillRunning>())
    {
        let _ = std::fs::remove_dir_all(&ephemeral);
    }
    result
}
/// Non-recursive trust check for an existing directory: must be a real
/// directory (no reparse point), owned by SYSTEM/Administrators/TrustedInstaller,
/// and writable by no other account.
pub(crate) fn trusted_dir_only(folder: &Path) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(folder)?;
    if metadata.file_attributes() & 0x400 != 0 {
        return Err(Untrusted(format!("{} is a reparse point", folder.display())).into());
    }
    ensure!(metadata.is_dir(), "{} is not a directory", folder.display());
    security::trusted_owner(folder, false)?;
    if let Some(writer) = security::other_writer(folder)? {
        return Err(Untrusted(format!(
            "{} may be changed by {writer}, not only Administrators, SYSTEM or TrustedInstaller",
            folder.display()
        ))
        .into());
    }
    Ok(())
}
/// Prepare `work` as a verified administrators-only root for SYSTEM task files.
/// A missing folder is created atomically with restricted permissions; an
/// existing one must pass [`trusted_tree`] (no reparse points, trusted owner,
/// no non-admin writers).
fn prepare_task_root(work: &Path) -> Result<()> {
    match std::fs::symlink_metadata(work) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return create_restricted(work, false);
        }
        Err(error) => return Err(error.into()),
        Ok(_) => trusted_tree(work, &[])?,
    }
    if let Ok(entries) = std::fs::read_dir(work) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with("ButterpolloSetup-")
                && task_log_completed(&entry.path())
            {
                // Only finished runs are purged: a still-running task reads its script
                // incrementally, and deleting it would corrupt that background run.
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    Ok(())
}
/// Cryptographically random task identifier so local users cannot pre-create
/// or guess task script / XML filenames.
fn random_task_id() -> Result<String> {
    // SAFETY: CoCreateGuid takes no inputs and returns a fresh 128-bit GUID.
    let guid = unsafe { windows::Win32::System::Com::CoCreateGuid() }
        .context("generating a setup task identifier")?;
    let [d0, d1, d2, d3, d4, d5, d6, d7] = guid.data4;
    Ok(format!(
        "ButterpolloSetup-{:08x}{:04x}{:04x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        guid.data1, guid.data2, guid.data3, d0, d1, d2, d3, d4, d5, d6, d7
    ))
}
/// Create a brand-new file (`create_new(true)`) so an existing file or symlink
/// is never opened or overwritten.
fn write_new_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}
fn run_as_system_in(
    work: &Path,
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<(i32, String)> {
    prepare_task_root(work)?;
    let id = random_task_id()?;
    let run_dir = work.join(&id);
    create_restricted(&run_dir, false)?;
    let log = run_dir.join("run.log");
    let script = run_dir.join("run.cmd");
    let definition = run_dir.join("task.xml");
    let result = (|| -> Result<(i32, String)> {
        validate_task_inputs(program, args, &log)?;
        write_new_file(&script, task_script(program, args, &log).as_bytes())?;
        write_new_file(&definition, &task_definition(&script))?;
        line(format!("as SYSTEM> {program} {args:?}"));
        let schtasks = system32("schtasks.exe");
        let (created, _) = run(
            &schtasks,
            &[
                "/Create",
                "/TN",
                &id,
                "/XML",
                &definition.display().to_string(),
                "/F",
            ],
            Duration::from_secs(60),
        )?;
        if created != 0 {
            bail!("creating the setup task failed ({created})");
        }
        let outcome = (|| -> Result<(i32, String)> {
            if run(&schtasks, &["/Run", "/TN", &id], Duration::from_secs(60))?.0 != 0 {
                bail!("starting the setup task failed");
            }
            let deadline = Instant::now() + timeout;
            loop {
                let text = std::fs::read(&log)
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                if let Some((output, code)) = parse_completed_task_log(&text) {
                    if !output.trim().is_empty() {
                        line(output.trim_end());
                    }
                    line(format!("  exit code {code}"));
                    return Ok((code, output.to_owned()));
                }
                if Instant::now() >= deadline {
                    return Err(StillRunning {
                        program: program.to_owned(),
                        seconds: timeout.as_secs(),
                    }
                    .into());
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        })();
        let _ = run(
            &schtasks,
            &["/Delete", "/TN", &id, "/F"],
            Duration::from_secs(60),
        );
        outcome
    })();
    if !result
        .as_ref()
        .is_err_and(|error| error.is::<StillRunning>())
    {
        let _ = std::fs::remove_dir_all(&run_dir);
    }
    result
}

/// Whether the task run in `dir` has finished, per its log's completion marker.
fn task_log_completed(dir: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    let Ok(dir_meta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if dir_meta.file_attributes() & 0x400 != 0 || !dir_meta.is_dir() {
        return false;
    }
    let log_path = dir.join("run.log");
    let Ok(log_meta) = std::fs::symlink_metadata(&log_path) else {
        return false;
    };
    if log_meta.file_attributes() & 0x400 != 0 || !log_meta.is_file() {
        return false;
    }
    std::fs::read(&log_path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .is_ok_and(|text| parse_completed_task_log(&text).is_some())
}

fn parse_completed_task_log(text: &str) -> Option<(&str, i32)> {
    let index = text.rfind("BUTTERPOLLO-EXIT=")?;
    let after = &text[index + "BUTTERPOLLO-EXIT=".len()..];
    let line_end = after.find('\n')?;
    let code = after[..line_end].trim().parse::<i32>().ok()?;
    Some((&text[..index], code))
}
/// The task file for schtasks /XML: UTF-16 with a byte order mark, as Task
/// Scheduler exports tasks. schtasks refuses UTF-8 ("unable to switch the
/// encoding"), which kept rc.22 to rc.25 from installing the drivers.
fn task_definition(script: &Path) -> Vec<u8> {
    let escape = |value: &str| {
        value
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let command = escape(&system32("cmd.exe"));
    let arguments = escape(&format!("/D /S /C \"\"{}\"\"", script.display()));
    // With no timer, a task left by interrupted setup cannot install drivers later.
    // Priority 4 is normal. A task otherwise runs at 7, below normal with low
    // I/O priority: on a busy PC the USB/IP step's checks took 11 minutes as
    // SYSTEM, against 3.6 s as an administrator.
    let text = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers />
  <Principals><Principal id="System"><UserId>S-1-5-18</UserId><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>4</Priority></Settings>
  <Actions Context="System"><Exec><Command>{command}</Command><Arguments>{arguments}</Arguments></Exec></Actions>
</Task>"#
    );
    [0xfeff_u16]
        .into_iter()
        .chain(text.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect()
}
fn validate_task_inputs(program: &str, args: &[&str], log: &Path) -> Result<()> {
    let log_str = log.to_string_lossy();
    for value in std::iter::once(program)
        .chain(args.iter().copied())
        .chain(std::iter::once(log_str.as_ref()))
    {
        if value.contains(['\r', '\n', '\0', '"']) {
            bail!("unsafe character in SYSTEM task command: {value:?}");
        }
    }
    Ok(())
}
fn task_script(program: &str, args: &[&str], log: &Path) -> String {
    let quote = |value: &str| format!("\"{}\"", value.replace('%', "%%"));
    let command = std::iter::once(program)
        .chain(args.iter().copied())
        .map(quote)
        .collect::<Vec<_>>()
        .join(" ");
    let log = quote(&log.display().to_string());
    // cmd otherwise reads the UTF-8 paths using the machine's ANSI code page.
    format!(
        "@echo off\r\nchcp 65001 > nul\r\n{command} > {log} 2>&1\r\n>> {log} echo BUTTERPOLLO-EXIT=%ERRORLEVEL%\r\n"
    )
}
pub fn elevated() -> bool {
    // SAFETY: IsUserAnAdmin takes no arguments and only reads the process token.
    unsafe { IsUserAnAdmin().as_bool() }
}
/// One argument as the started program reads it back: quoted when it is
/// empty or has a space, tab or quote, with the backslashes before a quote,
/// and before the closing one, doubled (a folder that ends in a backslash
/// would otherwise take the rest of the line with it).
fn argument(argument: &str) -> String {
    if !argument.is_empty() && !argument.contains([' ', '\t', '"']) {
        return argument.to_owned();
    }
    let mut quoted = String::from('"');
    let mut slashes = 0;
    for character in argument.chars() {
        match character {
            '\\' => slashes += 1,
            '"' => {
                quoted.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                quoted.push('"');
                slashes = 0;
            }
            other => {
                quoted.extend(std::iter::repeat_n('\\', slashes));
                quoted.push(other);
                slashes = 0;
            }
        }
    }
    quoted.extend(std::iter::repeat_n('\\', slashes * 2));
    quoted.push('"');
    quoted
}
/// Start this program again elevated with the same arguments and return its
/// exit code (1223 when the user declines the UAC prompt).
pub fn relaunch_elevated() -> Result<i32> {
    let exe = std::env::current_exe()?;
    let arguments: Vec<String> = std::env::args().skip(1).map(|a| argument(&a)).collect();
    let file = HSTRING::from(exe.as_os_str());
    let parameters = HSTRING::from(arguments.join(" "));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: windows::core::w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: 1,
        ..Default::default()
    };
    // SAFETY: `info` and the wide strings it points at outlive the call; the process handle it returns is closed before returning.
    unsafe {
        if let Err(error) = ShellExecuteExW(&mut info) {
            if error.code() == windows::Win32::Foundation::ERROR_CANCELLED.to_hresult() {
                return Ok(1223);
            }
            return Err(error.into());
        }
        let process = info.hProcess;
        // Finite, generously: an elevated install may run the driver
        // scripts and a previous host's uninstaller for a long while, but
        // the non-elevated parent must not wait forever on a wedged child.
        // WAIT_OBJECT_0 (0) and WAIT_ABANDONED (128) mean it finished.
        let waited = WaitForSingleObject(process, 2 * 60 * 60 * 1000);
        if waited.0 != 0 && waited.0 != 128 {
            let _ = CloseHandle(process);
            bail!(
                "the elevated setup did not finish within 2 hours; it may still be running — check for a Rubylight setup window before running setup again"
            );
        }
        let mut code = 0u32;
        let exit = GetExitCodeProcess(process, &mut code);
        let _ = CloseHandle(process);
        exit?;
        Ok(code as i32)
    }
}

/// Whether `error` means another setup holds the setup-wide lock:
/// `ERROR_SHARING_VIOLATION` (32) from the share-mode-0 lock file, or
/// `ERROR_LOCK_VIOLATION` (33).
pub fn setup_lock_contended(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}
/// Held for a whole setup run (install, update, move, uninstall, repairs).
/// Backed by a named kernel mutex in `Global\` restricted to SYSTEM and
/// Administrators so unprivileged users (who lack `SeCreateGlobalPrivilege`)
/// cannot squat, symlink, or DoS the setup lock in `%ProgramData%`.
pub struct SetupLock(windows::Win32::Foundation::HANDLE);

impl Drop for SetupLock {
    fn drop(&mut self) {
        // SAFETY: `self.0` is owned by this guard and was acquired in `try_setup_lock`.
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// Take the one setup at a time for a whole run (install, update, move,
/// uninstall, repairs). Held by `main` from dispatch to exit, so two setups
/// never stage, switch or remove under each other; the service's unattended
/// driver repair instead skips quietly when this is taken.
pub fn try_setup_lock() -> std::io::Result<SetupLock> {
    use windows::{
        Win32::{
            Foundation::{HLOCAL, LocalFree, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT},
            Security::{
                Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
                PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
            },
        },
        core::w,
    };
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `descriptor` is freed via `LocalFree` after `CreateMutexW`, which copies the
    // descriptor; `handle` is either transferred to `SetupLock` or closed before returning.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;;GA;;;SY)(A;;GA;;;BA)"),
            1,
            &mut descriptor,
            None,
        )
        .map_err(std::io::Error::from)?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let created = CreateMutexW(Some(&attributes), false, w!("Global\\RubylightSetup"));
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        let handle = created.map_err(std::io::Error::from)?;
        let waited = WaitForSingleObject(handle, 0);
        if waited == WAIT_OBJECT_0 || waited == WAIT_ABANDONED {
            return Ok(SetupLock(handle));
        }
        let err = if waited == WAIT_TIMEOUT {
            std::io::Error::from_raw_os_error(32)
        } else {
            std::io::Error::last_os_error()
        };
        let _ = CloseHandle(handle);
        Err(err)
    }
}
/// The `ButterpolloSetup-<guid>` task names in `schtasks /Query /FO CSV`
/// output (the first quoted field of each row, a root task path).
pub(crate) fn setup_task_names(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| {
            let name = line.split(',').next()?.trim().trim_matches('"');
            let name = name.strip_prefix('\\').unwrap_or(name);
            name.starts_with("ButterpolloSetup-")
                .then(|| name.to_owned())
        })
        .collect()
}
/// Whether a task folder (or, for an ephemeral root, the run folder inside
/// it) holds a completed run log.
fn task_folder_completed(dir: &Path) -> bool {
    if trusted_dir_only(dir).is_err() {
        return false;
    }
    if task_log_completed(dir) {
        return true;
    }
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let path = entry.path();
            trusted_dir_only(&path).is_ok() && task_log_completed(&path)
        })
    })
}
/// Sweep scheduled tasks and ephemeral folders an interrupted setup left
/// behind: `ButterpolloSetup-<guid>` tasks are deleted and their folders
/// removed, except a task whose run has not finished (its folder log has
/// no completion marker — a driver script may still be reading it in the
/// background). Called once at setup start, while this run holds the
/// setup-wide lock, so no live setup owns a task it could delete. Best
/// effort throughout: a listing failure never stops setup.
pub fn sweep_stale_setup_tasks() {
    let mut roots = vec![program_data()];
    if let Some(current) = crate::detect::scan().current().map(Path::to_path_buf) {
        roots.push(crate::install::staging_root(&current).join("tasks"));
    }
    let find_folder = |name: &str| -> Option<PathBuf> {
        for root in &roots {
            let direct = root.join(name);
            if trusted_dir_only(&direct).is_ok() {
                return Some(direct);
            }
            // An ephemeral root wraps the run folder: <root>\ButterpolloSetup-<id>\<name>.
            if let Ok(entries) = std::fs::read_dir(root) {
                for entry in entries.flatten() {
                    if !entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("ButterpolloSetup-")
                    {
                        continue;
                    }
                    let outer = entry.path();
                    if trusted_dir_only(&outer).is_err() {
                        continue;
                    }
                    let nested = outer.join(name);
                    if trusted_dir_only(&nested).is_ok() {
                        return Some(outer);
                    }
                }
            }
        }
        None
    };
    let schtasks = system32("schtasks.exe");
    match run(
        &schtasks,
        &["/Query", "/FO", "CSV", "/NH"],
        Duration::from_secs(60),
    ) {
        Ok((_, output)) => {
            for name in setup_task_names(&output) {
                if let Some(folder) = find_folder(&name)
                    && !task_folder_completed(&folder)
                {
                    line(format!(
                        "keeping the ButterpolloSetup task {name}: its run in {} has not finished",
                        folder.display()
                    ));
                    continue;
                }
                let _ = run(
                    &schtasks,
                    &["/Delete", "/TN", &name, "/F"],
                    Duration::from_secs(30),
                );
                if let Some(folder) = find_folder(&name)
                    && trusted_tree(&folder, &[]).is_ok()
                {
                    let _ = std::fs::remove_dir_all(&folder);
                }
            }
        }
        Err(error) => line(format!(
            "note: the leftover setup tasks could not be listed: {error:#}"
        )),
    }
    // Ephemeral roots whose task is already gone from the scheduler but
    // whose finished run left the folder behind.
    if let Ok(entries) = std::fs::read_dir(program_data()) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let path = entry.path();
            if name.to_string_lossy().starts_with("ButterpolloSetup-")
                && trusted_dir_only(&path).is_ok()
                && task_folder_completed(&path)
                && trusted_tree(&path, &[]).is_ok()
            {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }
}
/// End every process with this executable name (all sessions).
pub fn kill(names: &[&str]) {
    let taskkill = system32("taskkill.exe");
    for name in names {
        let _ = run(
            &taskkill,
            &["/F", "/T", "/IM", name],
            Duration::from_secs(20),
        );
    }
}
/// Whether a process with this executable name runs in a session that still
/// exists. A process list that cannot be read counts as running.
pub fn process_running(name: &str) -> bool {
    let tasklist = system32("tasklist.exe");
    run(
        &tasklist,
        &["/NH", "/FO", "CSV", "/FI", &format!("IMAGENAME eq {name}")],
        Duration::from_secs(20),
    )
    .map_or(true, |(code, output)| {
        code != 0 || live_process_listed(&output, name, session_gone)
    })
}
/// Whether `tasklist /FO CSV /NH` output lists `name` in a session that is
/// not gone. A row with an empty session name and a nonzero session number is
/// a candidate for a host left in a session that was signed out (stuck in a
/// pending driver request): it cannot answer or be stopped from user mode, and
/// no stream can run in it. Windows also leaves the session name empty for a
/// disconnected session that is still signed in, so `gone` has to confirm the
/// session no longer exists before such a row stops counting.
pub(crate) fn live_process_listed(output: &str, name: &str, gone: impl Fn(u32) -> bool) -> bool {
    let name = name.to_ascii_lowercase();
    output.lines().any(|row| {
        let fields: Vec<&str> = row.trim().trim_matches('"').split("\",\"").collect();
        if fields.len() < 4 || fields[0].to_ascii_lowercase() != name {
            return false;
        }
        let session = fields[3].trim().parse::<u32>().ok();
        let orphan_candidate = fields[2].trim().is_empty() && session != Some(0);
        match (orphan_candidate, session) {
            (true, Some(session)) => !gone(session),
            _ => true,
        }
    })
}
/// Whether Windows no longer lists this session (or lists it as down). A list
/// that cannot be read says the session is still there. Loads `wtsapi32.dll`
/// strictly from System32 so a planted DLL beside setup.exe in Downloads is
/// never loaded elevated (`wtsapi32.dll` is not a KnownDLL).
fn session_gone(session: u32) -> bool {
    use windows::{
        Win32::{
            Foundation::{FreeLibrary, HANDLE},
            System::{
                LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
                RemoteDesktop::{WTS_SESSION_INFOW, WTSDown},
            },
        },
        core::{BOOL, s, w},
    };
    type EnumerateSessionsW =
        unsafe extern "system" fn(HANDLE, u32, u32, *mut *mut WTS_SESSION_INFOW, *mut u32) -> BOOL;
    type FreeMemory = unsafe extern "system" fn(*mut std::ffi::c_void);
    let mut info: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: `wtsapi32.dll` is loaded from System32; WTS allocates `info` with `count`
    // entries which are copied out and freed once before freeing the library handle.
    let sessions = unsafe {
        let Ok(wtsapi) = LoadLibraryExW(w!("wtsapi32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
        else {
            return false;
        };
        let result = (|| {
            let enumerate = std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                EnumerateSessionsW,
            >(GetProcAddress(wtsapi, s!("WTSEnumerateSessionsW"))?);
            let free = std::mem::transmute::<unsafe extern "system" fn() -> isize, FreeMemory>(
                GetProcAddress(wtsapi, s!("WTSFreeMemory"))?,
            );
            if !enumerate(HANDLE::default(), 0, 1, &mut info, &mut count).as_bool() {
                return None;
            }
            let sessions = if info.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(info, count as usize)
                    .iter()
                    .map(|listed| (listed.SessionId, listed.State))
                    .collect::<Vec<_>>()
            };
            free(info.cast());
            Some(sessions)
        })();
        let _ = FreeLibrary(wtsapi);
        match result {
            Some(sessions) => sessions,
            None => return false,
        }
    };
    sessions_lack(&sessions, session, WTSDown)
}
pub(crate) fn sessions_lack<S: PartialEq>(sessions: &[(u32, S)], session: u32, down: S) -> bool {
    !sessions
        .iter()
        .any(|(id, state)| *id == session && *state != down)
}
pub fn system32(program: &str) -> String {
    let windows = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    format!("{windows}\\System32\\{program}")
}
/// Filesystem canonicalization returns verbatim paths. Shell tools and the
/// firewall require conventional drive/UNC paths instead. Keep file I/O's
/// canonical paths internal, and reject names whose meaning would change.
pub fn win32_path(path: &Path) -> Result<PathBuf> {
    use std::path::{Component, Prefix};
    let text = path
        .to_str()
        .context("the installation path is not valid Unicode")?;
    if let Some(verbatim) = text.strip_prefix(r"\\?\") {
        ensure!(
            !verbatim.contains('/') && !verbatim.split('\\').any(|part| matches!(part, "." | "..")),
            "the installation path cannot be represented without changing its meaning"
        );
    }
    let path = if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(disk) = text.strip_prefix(r"\\?\") {
        PathBuf::from(disk)
    } else {
        path.to_owned()
    };
    ensure!(
        path.is_absolute()
            && matches!(path.components().next(), Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::UNC(_, _))),
        "the installation path must be an absolute drive or network-share path"
    );
    for component in path.components() {
        if let Component::Normal(name) = component {
            let name = name
                .to_str()
                .context("invalid installation path component")?;
            ensure!(
                !name.ends_with(['.', ' ']),
                "the installation path contains a name unsupported by the Windows shell"
            );
        }
    }
    Ok(path)
}
/// Update the inbound application allowance, or create it on a fresh install.
/// A rejected replacement must leave any existing allowance intact.
pub fn firewall_allow(rule: &str, program: &Path) -> Result<()> {
    firewall_allow_with(rule, program, |args| {
        run(&system32("netsh.exe"), args, Duration::from_secs(60)).map(|(code, _)| code)
    })
}
fn firewall_allow_with(
    rule: &str,
    program: &Path,
    mut execute: impl FnMut(&[&str]) -> Result<i32>,
) -> Result<()> {
    let program = win32_path(program)?;
    let name = format!("name={rule}");
    let application = format!("program={}", program.display());
    let updated = execute(&[
        "advfirewall",
        "firewall",
        "set",
        "rule",
        &name,
        "dir=in",
        "new",
        "action=allow",
        &application,
        "enable=yes",
        "profile=any",
    ])?;
    if updated == 0 {
        return Ok(());
    }
    // A missing rule and other netsh errors share a nonzero exit code. Adding
    // the desired rule handles the former without destroying existing rules
    // when either operation is denied or its parameters are rejected.
    let code = execute(&[
        "advfirewall",
        "firewall",
        "add",
        "rule",
        &name,
        "dir=in",
        "action=allow",
        &application,
        "enable=yes",
        "profile=any",
    ])?;
    if code != 0 {
        bail!(
            "adding the firewall rule for {} failed ({code}); existing rules were kept; see the setup log",
            program.display()
        );
    }
    Ok(())
}
pub fn firewall_remove(rule: &str) {
    let _ = run(
        &system32("netsh.exe"),
        &[
            "advfirewall",
            "firewall",
            "delete",
            "rule",
            &format!("name={rule}"),
        ],
        Duration::from_secs(60),
    );
}

pub fn shortcut(link: &Path, target: &Path, description: &str) -> Result<()> {
    use windows::Win32::System::Com::*;
    if let Some(parent) = link.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // SAFETY: COM is initialised on this thread before the shell link is used and released after it is dropped.
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let result = (|| -> Result<()> {
            let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            shell.SetPath(&HSTRING::from(target.as_os_str()))?;
            if let Some(directory) = target.parent() {
                shell.SetWorkingDirectory(&HSTRING::from(directory.as_os_str()))?;
            }
            shell.SetDescription(&HSTRING::from(description))?;
            shell.SetIconLocation(&HSTRING::from(target.as_os_str()), 0)?;
            let file: IPersistFile = windows::core::Interface::cast(&shell)?;
            file.Save(&HSTRING::from(link.as_os_str()), true)?;
            Ok(())
        })();
        if initialized {
            CoUninitialize();
        }
        result
    }
}
/// IddCx 1.10 (virtual display driver INF minimum) ships with Windows 11 23H2 (build 22631).
pub const IDDCX_1_10_BUILD: u32 = 22631;
/// Current Windows build number from `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion`.
pub fn windows_build() -> Option<u32> {
    registry_string(
        windows::Win32::System::Registry::HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "CurrentBuildNumber",
    )?
    .trim()
    .parse()
    .ok()
}
/// Whether `rubylight-vdisplay` is supported on `build` (`None` fails open).
pub fn virtual_display_supported(build: Option<u32>) -> bool {
    build.is_none_or(|b| b >= IDDCX_1_10_BUILD)
}
pub fn program_data() -> PathBuf {
    PathBuf::from(std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into()))
}
/// Whether `path` is on a fixed drive of this PC (C:\, D:\), where the
/// service can run from; not a network share, mapped drive or USB stick.
pub fn local_drive(path: &Path) -> bool {
    const DRIVE_FIXED: u32 = 3;
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let letter = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
        _ => return false,
    };
    let root = wide(&format!("{}:\\", char::from(letter)));
    // SAFETY: `root` is NUL-terminated UTF-16 that outlives the call.
    unsafe {
        windows::Win32::Storage::FileSystem::GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_FIXED
    }
}
pub fn program_files() -> PathBuf {
    PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into()))
}

#[cfg(test)]
use security::{
    administrator_account, not_found, parent_mutator, system_drive_root, trusted_owner, vanished,
};
#[cfg(test)]
use services::{StartupPlan, open_service, service_start_type, startup_plan};
#[cfg(test)]
use windows::Win32::{
    Security::PSID,
    System::Services::{
        ChangeServiceConfigW, ENUM_SERVICE_TYPE, SERVICE_AUTO_START, SERVICE_DEMAND_START,
        SERVICE_DISABLED, SERVICE_ERROR, SERVICE_NO_CHANGE, SERVICE_START_TYPE,
    },
};

#[cfg(test)]
mod tests;
