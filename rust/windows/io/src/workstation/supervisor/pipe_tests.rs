//! Run only the signed-in console's own test binary under an isolated SYSTEM
//! task. No installed host, child-session feature, desktop or RDP connection.
//! The outer (session zero) task is also a real wrong-session server.

use super::*;
use crate::process::{self, Process, Target};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, GetLastError},
    Storage::FileSystem::WRITE_DAC,
    System::{Pipes::WaitNamedPipeW, Threading::GetProcessHandleCount},
};

const TEST: &str = "ipc::workstation::pipe_tests::isolated_system_channels";
const ROLE: &str = "RL_PIPE_TEST_ROLE";
const LIMIT: Duration = Duration::from_secs(12);
const PREFIXES: [&str; 3] = [
    WORKSTATION_PIPE_PREFIX,
    WORKSTATION_CONFIRMATION_PIPE_PREFIX,
    WORKSTATION_MEDIA_PIPE_PREFIX,
];

fn spawn(target: Target, role: &str, ids: &[String; 3], server: u32) -> Result<Process> {
    let exe = std::env::current_exe()?;
    Process::spawn(
        &exe,
        &[
            "--ignored".into(),
            "--exact".into(),
            TEST.into(),
            "--test-threads=1".into(),
        ],
        exe.parent(),
        target,
        &BTreeMap::from([
            (ROLE.into(), role.into()),
            ("RL_PIPE_TEST_NAMES".into(), ids.join(",")),
            ("RL_PIPE_TEST_SERVER".into(), server.to_string()),
        ]),
        true,
    )
}

fn names() -> Result<([String; 3], u32)> {
    let ids = std::env::var("RL_PIPE_TEST_NAMES")?;
    let ids = ids
        .split(',')
        .map(str::to_owned)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| anyhow::anyhow!("expected three test pipes"))?;
    Ok((ids, std::env::var("RL_PIPE_TEST_SERVER")?.parse()?))
}

fn wait_until(mut ready: impl FnMut() -> Result<bool>) -> Result<()> {
    let start = Instant::now();
    while !ready()? {
        ensure!(start.elapsed() < LIMIT, "pipe fixture timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

fn reaped(child: &Process, code: u32) -> Result<()> {
    ensure!(child.wait(LIMIT)? == code, "unexpected test process exit");
    wait_until(|| Ok(child.active_processes()? == 0 && child.process_ids()?.is_empty()))
}

fn handles() -> Result<u32> {
    let mut count = 0;
    // SAFETY: the pseudo handle is current and the output lives through the call.
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count)? };
    Ok(count)
}

fn absent(names: &[String; 3]) -> Result<()> {
    for (prefix, id) in PREFIXES.into_iter().zip(names) {
        let path = to_wide(&build_workstation_pipe_name(prefix, id)?);
        // SAFETY: the name is live and terminated. A busy or accessible
        // instance is a failure, even when no client can read its messages.
        unsafe {
            ensure!(
                !WaitNamedPipeW(PCWSTR(path.as_ptr()), 1).as_bool()
                    && GetLastError() == ERROR_FILE_NOT_FOUND,
                "test pipe survived teardown"
            );
        }
    }
    Ok(())
}

fn denied_admin_access(prefix: &str, id: &str) -> Result<()> {
    let path = to_wide(&build_workstation_pipe_name(prefix, id)?);
    // SAFETY: opens only the private test object and never modifies its DACL.
    let result = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            WRITE_DAC.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
            None,
        )
    };
    match result {
        Ok(handle) => {
            drop(owned(handle));
            bail!("limited client received WRITE_DAC")
        }
        Err(error) => ensure!(
            error.code() == windows::core::HRESULT::from_win32(ERROR_ACCESS_DENIED.0),
            "DACL refusal not observed"
        ),
    }
    Ok(())
}

fn limited(case: &str) -> Result<()> {
    ensure!(
        !process::is_system()
            && !process::elevated()?
            && process::current_session()? == process::console_session(),
        "expected limited console test process"
    );
    let (ids, pid) = names()?;
    let mut clients = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        let expected = if case == "pid" { pid ^ 1 } else { pid };
        if matches!(case, "crash" | "timeout") {
            denied_admin_access(PREFIXES[i], id)?;
        }
        let client = match i {
            0 => Pipe::workstation_client(id, expected),
            1 => Pipe::workstation_confirmation_client(id, expected),
            _ => WorkstationMedia::client(id, expected).map(|media| media.0),
        };
        let reason = match case {
            "pid" => "workstation pipe server identity mismatch",
            "session" => "workstation pipe server session does not match the active console",
            "owner" => "workstation pipe is not owned by LocalSystem",
            "crash" | "timeout" => {
                let pipe = client?;
                pipe.send_bytes(b"ready")?;
                clients.push(pipe);
                continue;
            }
            _ => bail!("invalid test case"),
        };
        ensure!(
            client.err().is_some_and(|e| e.to_string() == reason),
            "wrong rejection stage"
        );
    }
    if !clients.is_empty() {
        for pipe in &clients {
            wait_until(|| Ok(pipe.receive_bytes()?.is_some_and(|msg| msg == b"confirmed")))?;
        }
        if case == "crash" {
            // Skip Rust destruction while all three live handles are open.
            std::process::exit(91);
        }
        clients[0].send_bytes(b"waiting")?;
        std::thread::sleep(LIMIT);
        bail!("supervisor failed to reap stalled peer");
    }
    Ok(())
}

fn limited_peer(case: &str, ids: &[String; 3], pid: u32) -> Result<Process> {
    let child = spawn(Target::User { elevated: false }, case, ids, pid)?;
    ensure!(
        process::process_session(child.pid)? == process::console_session()
            && !child.elevated()?
            && process::creation_time(child.pid) != 0,
        "test peer changed"
    );
    Ok(child)
}

fn round(case: &str) -> Result<()> {
    let (owner, id) = Pipe::workstation_server()?;
    let confirm = Pipe::workstation_confirmation_server(&id)?;
    let (media, media_id) = WorkstationMedia::server()?;
    let ids = [id.clone(), id, media_id];
    let child = limited_peer(case, &ids, std::process::id())?;
    if case == "pid" {
        reaped(&child, 0)?;
    } else {
        for pipe in [&owner, &confirm, &media.0] {
            wait_until(|| pipe.connected(child.pid))?;
            ensure!(
                pipe.connected(std::process::id()).is_err(),
                "wrong client PID accepted"
            );
            ensure!(pipe.connected(child.pid)?, "client lost");
            wait_until(|| Ok(pipe.receive_bytes()?.is_some_and(|msg| msg == b"ready")))?;
            pipe.send_bytes(b"confirmed")?;
        }
        match case {
            "crash" => reaped(&child, 91)?,
            "timeout" => {
                wait_until(|| Ok(owner.receive_bytes()?.is_some_and(|msg| msg == b"waiting")))?;
                ensure!(
                    child.wait(Duration::from_millis(100)).is_err() && child.exit_code()?.is_none(),
                    "expected a real stalled peer"
                );
                child.stop()?;
                reaped(&child, 0)?;
            }
            _ => bail!("invalid supervised case"),
        }
    }
    drop((owner, confirm, media, child));
    absent(&ids)
}

fn foreign_servers(case: &str, target: Target) -> Result<()> {
    let sid = observe_console_user_token(process::console_session())?.account_sid;
    let mut descriptor = build_workstation_sddl(&sid)?;
    if case == "owner" {
        descriptor = descriptor.replacen("O:SY", "O:BA", 1);
    }
    let mut servers = Vec::new();
    let mut ids = [String::new(), String::new(), String::new()];
    for (prefix, id) in PREFIXES.into_iter().zip(&mut ids) {
        let (server, name) =
            create_endpoint(prefix, None, PIPE_BUFFER_BYTES, "fixture", &descriptor)?;
        servers.push(server);
        *id = name;
    }
    // Session zero cannot launch a limited console token directly. The
    // console SYSTEM copy launches the client, keeping the real server PID.
    let child = spawn(target, case, &ids, std::process::id())?;
    reaped(&child, 0)?;
    drop((servers, child));
    absent(&ids)
}

fn console() -> Result<()> {
    validate_server_host(&observe_server_host()?)?;
    let (ids, pid) = names()?;
    ensure!(
        process::process_session(pid)? == 0,
        "missing session zero fixture"
    );
    reaped(&limited_peer("session", &ids, pid)?, 0).context("session rejection")?;
    foreign_servers("owner", Target::User { elevated: false }).context("owner rejection")?;
    round("pid").context("pid rejection")?;
    let baseline = handles()?;
    for case in ["crash", "timeout", "crash", "timeout"] {
        round(case).with_context(|| format!("{case} cleanup"))?;
        ensure!(handles()? == baseline, "test handle count changed");
    }
    Ok(())
}

#[test]
#[ignore = "isolated SYSTEM scheduled task only, use system-pipes.ps1"]
fn isolated_system_channels() -> Result<()> {
    let role = std::env::var(ROLE).unwrap_or_default();
    if !process::is_system() {
        return limited(&role);
    }
    let result = if role == "session" {
        console()
    } else {
        ensure!(
            role.is_empty() && process::current_session()? == 0,
            "start the fixture as SYSTEM in session zero"
        );
        ensure!(
            Pipe::workstation_server().is_err(),
            "service session unexpectedly authorized"
        );
        foreign_servers("session", Target::SystemSession(process::console_session()))
    };
    if let Err(error) = &result {
        std::fs::write(
            std::env::current_exe()?.with_extension(if role.is_empty() {
                "task.log"
            } else {
                "console.log"
            }),
            format!("{error:#}"),
        )?;
    }
    result
}
