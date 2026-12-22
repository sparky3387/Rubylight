//! Ignored Windows Gate 0 fixture. Run only on an idle, isolated lab desktop
//! with a separate console monitor, no FIDO device and blocked RDP ingress.
//! Stage the test exe and Gate0.dll (see webauthn_dvc.cpp) read-only together.
//! Use --ignored --exact connect::webauthn_dvc::{owner,worker} --nocapture,
//! one process per role. Launch the limited worker only in the freshly
//! reported child. Both roles require RUBYLIGHT_WEBAUTHN_TRIAL=gate0.
//! Set RUBYLIGHT_WEBAUTHN_CHILD to that numeric ID in the worker. To test
//! explicit cancellation instead of channel closure, additionally set
//! RUBYLIGHT_WEBAUTHN_CANCEL=1 for both. The fixed, synthetic wire fixture
//! is specific to the measured Windows build. Test completion by itself
//! says nothing about physical key access or console isolation.

use anyhow::{Context, Result, bail, ensure};
use butterpollo_win_io::{
    process,
    workstation::{
        ConnectionStatus, Inventory, ProbeLogon, SessionProtocol, identity::WorkerObservation,
        inventory, rdp,
    },
};
use libloading::Library;
use std::{
    io::Write,
    os::windows::ffi::OsStrExt,
    thread::sleep,
    time::{Duration, Instant},
};
use windows::{Win32::System::RemoteDesktop::WTSLogoffSession, core::HRESULT};

type Start = unsafe extern "system" fn(*const u16, i32) -> HRESULT;
type Poll = unsafe extern "system" fn(i32, *mut i16, *mut i32) -> HRESULT;
type Action = unsafe extern "system" fn() -> HRESULT;
type Child = unsafe extern "system" fn(i32) -> HRESULT;

fn cancel_mode() -> Result<i32> {
    match std::env::var("RUBYLIGHT_WEBAUTHN_CANCEL").as_deref() {
        Ok("1") => Ok(1),
        Err(std::env::VarError::NotPresent) => Ok(0),
        _ => bail!("unsupported cancellation mode"),
    }
}

fn fixture() -> Result<(Library, Vec<u16>)> {
    ensure!(
        std::env::var("RUBYLIGHT_WEBAUTHN_TRIAL").as_deref() == Ok("gate0")
            && !process::elevated()?
            && !process::is_system(),
        "only a limited, opt-in trial is supported"
    );
    let path = std::env::current_exe()?.with_file_name("Gate0.dll");
    ensure!(
        !path.as_os_str().encode_wide().any(|c| c == u16::from(b',')),
        "PluginDlls requires an unambiguous single path"
    );
    let wide = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the operator stages the trusted native companion alongside
    // this test executable. Dependencies are restricted to System32.
    let dll = unsafe {
        libloading::os::windows::Library::load_with_flags(
            path,
            windows::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32.0,
        )?
    };
    Ok((dll.into(), wide))
}

fn console(s: &Inventory, parent: ProbeLogon) -> bool {
    parent.unchanged()
        && s.console_session_id == Some(parent.session())
        && s.current_session_id == parent.session()
        && s.sessions.iter().any(|entry| {
            entry.session_id == parent.session()
                && entry.connection_status == ConnectionStatus::Active
                && entry.protocol == SessionProtocol::Console
                && entry.is_console_session
                && entry.belongs_to_console_account == Some(true)
        })
}

fn bound(s: &Inventory, parent: ProbeLogon, child: ProbeLogon) -> Result<ConnectionStatus> {
    let id = child.session();
    ensure!(
        id > 1
            && id != u32::MAX
            && id != parent.session()
            && console(s, parent)
            && child.unchanged()
            && s.child_session_id_known
            && s.child_session_id == Some(id)
            && s.child_sessions_enabled == Some(true)
            && s.sessions.len() == 2,
        "session binding changed"
    );
    let entry = s
        .sessions
        .iter()
        .find(|e| {
            e.session_id == id
                && !e.is_console_session
                && e.belongs_to_console_account != Some(false)
        })
        .context("child changed")?;
    if entry.connection_status == ConnectionStatus::Active
        && entry.protocol != SessionProtocol::RemoteDesktop
    {
        return Ok(ConnectionStatus::Unknown);
    }
    Ok(entry.connection_status)
}

fn pump(poll: Poll, action: i32) -> Result<(i16, bool)> {
    let mut state = 0;
    let mut done = 0;
    // SAFETY: the control and message pump stay on this test's STA.
    unsafe { poll(action, &mut state, &mut done) }.ok()?;
    Ok((state, done != 0))
}

fn watch(
    poll: Poll,
    parent: ProbeLogon,
    started: u64,
    owned: &mut Option<ProbeLogon>,
) -> Result<()> {
    let start = Instant::now();
    loop {
        let (state, _) = pump(poll, 0)?;
        let s = inventory()?;
        ensure!(console(&s, parent), "console changed");
        if state == 1
            && let Some(id) = s.child_session_id
            && let Some(child) = ProbeLogon::observe(id)
            && child.started_during(started, process::now())
            && bound(&s, parent, child)? == ConnectionStatus::Active
        {
            *owned = Some(child);
            break;
        }
        ensure!(
            state != 0 || start.elapsed() < Duration::from_secs(3),
            "control disconnected"
        );
        ensure!(
            start.elapsed() < Duration::from_secs(25),
            "child connection timed out"
        );
        sleep(Duration::from_millis(25));
    }
    let child = owned.context("no fresh child")?;
    let limit = Instant::now() + Duration::from_secs(33);
    let mut ready = false;
    loop {
        ensure!(
            bound(&inventory()?, parent, child)? == ConnectionStatus::Active,
            "child lost"
        );
        let (state, done) = pump(poll, 1)?;
        ensure!(state == 1, "control lost");
        if !ready {
            println!(
                "{}",
                serde_json::json!({"event":"child_ready","child":child.session(),
                "connect_ms":start.elapsed().as_millis()})
            );
            std::io::stdout().flush()?;
            ready = true;
        }
        if done {
            sleep(Duration::from_millis(250));
            return Ok(());
        }
        ensure!(Instant::now() < limit, "worker did not finish in time");
        sleep(Duration::from_millis(20));
    }
}

fn cleanup(poll: Poll, parent: ProbeLogon, owned: Option<ProbeLogon>) -> Result<()> {
    let (state, _) = pump(poll, 0)?;
    let live = state == 1
        && owned.is_some_and(|c| {
            inventory()
                .and_then(|s| bound(&s, parent, c))
                .is_ok_and(|s| s == ConnectionStatus::Active)
        });
    if state != 0 {
        pump(poll, -1)?;
    }
    let limit = Instant::now() + Duration::from_secs(16);
    let mut logged_off = false;
    loop {
        let (state, _) = pump(poll, 0)?;
        let s = inventory()?;
        ensure!(console(&s, parent), "console changed during cleanup");
        if state == 0 && s.check_child_parent().is_ok() {
            return Ok(());
        }
        if state == 0 && !logged_off {
            let child = owned.context("refusing to adopt a child")?;
            ensure!(live, "unverified disconnect");
            match bound(&s, parent, child)? {
                ConnectionStatus::Disconnected => {
                    ensure!(
                        bound(&inventory()?, parent, child)? == ConnectionStatus::Disconnected
                            && child.still_disconnected(),
                        "lost disconnected child"
                    );
                    // SAFETY: only the pinned, new same-account RDP child, after
                    // our own disconnect and an immediate fresh logon check.
                    unsafe { WTSLogoffSession(None, child.session(), false) }?;
                    logged_off = true;
                }
                ConnectionStatus::Unknown | ConnectionStatus::Active => (),
                _ => bail!("unexpected child state"),
            }
        }
        ensure!(Instant::now() < limit, "child cleanup timed out");
        sleep(Duration::from_millis(50));
    }
}

#[test]
#[ignore = "limited interactive console with blocked ingress, independent monitor and trusted DLL"]
fn owner() -> Result<()> {
    let before = inventory()?;
    before.check_child_parent()?;
    rdp::check()?;
    let parent = ProbeLogon::observe(before.current_session_id).context("parent logon")?;
    let (dll, path) = fixture()?;
    let cancel = cancel_mode()?;
    // SAFETY: the three exports in webauthn_dvc.cpp share this thread and
    // the module stays loaded through teardown. The path is NUL terminated.
    let (start, poll, stop) = unsafe {
        (
            *dll.get::<Start>(b"Start")?,
            *dll.get::<Poll>(b"Poll")?,
            *dll.get::<Action>(b"Stop")?,
        )
    };
    inventory()?.check_child_parent()?;
    ensure!(parent.unchanged(), "console changed");
    let started = process::now();
    // SAFETY: validated as above.
    unsafe { start(path.as_ptr(), cancel) }.ok()?;
    let mut child = None;
    let result = watch(poll, parent, started, &mut child);
    let cleared = cleanup(poll, parent, child);
    // SAFETY: Start succeeded on this thread, and the control is no longer used.
    let completion = unsafe { stop() };
    cleared?;
    println!(r#"{{"event":"restored"}}"#);
    result?;
    completion.ok().context("expected DVC operation missing")
}

#[test]
#[ignore = "limited worker in this trial's freshly reported child only"]
fn worker() -> Result<()> {
    let parent = process::console_session();
    let child = process::current_session()?;
    ensure!(child > 1 && child != parent, "refusing console");
    let expected = std::env::var("RUBYLIGHT_WEBAUTHN_CHILD")?.parse::<u32>()?;
    ensure!(child == expected, "different child");
    let (dll, _) = fixture()?;
    let cancel = cancel_mode()?;
    let limit = Instant::now() + Duration::from_secs(12);
    let observation = loop {
        match WorkerObservation::capture(parent, child) {
            Ok(view) => break view,
            Err(e) if Instant::now() >= limit => return Err(e),
            Err(_) => sleep(Duration::from_millis(100)),
        }
    };
    // A native API can block even with its own cancellation ID and deadline.
    let _guard = super::sign_in_deadline(Duration::from_secs(10), || true)?;
    observation.recheck()?;
    println!(
        "{}",
        serde_json::json!({"event":"worker","child":child,"console":parent})
    );
    // SAFETY: this fixed export makes only a negative assertion after a
    // separate DVC echo from the freshly verified, still connected owner.
    unsafe { dll.get::<Child>(b"Child")?(cancel) }.ok()?;
    observation.recheck()
}
