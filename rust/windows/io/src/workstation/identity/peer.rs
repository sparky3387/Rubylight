//! Parent-side identity checks for a limited child worker.
//!
//! The caller supplies the expected PID and creation time. A successful
//! binding pins the process object, compares both tokens and observes both
//! logons again through a freshly opened handle. SessionEvidence carries the
//! PID, creation time and logon LUID internally. It uses a fresh opaque value
//! for the matching account so the Windows SID never leaves the binding.
//!
//! The parent can verify the process but cannot inspect the remote input
//! desktop. The worker must attest the expected `WinSta0\Default` desktop
//! with [`super::WorkerIdentity`] before allowing any I/O.

use super::super::{ConnectionStatus, Inventory, logon_snapshot};
use super::{
    LogonEvidence, ProcessEvidence, TokenEvidence, ensure_no_thread_impersonation, observe_logon,
    open_process, process_creation, raw, token_evidence, valid_process_pid, validate_console_pair,
    validate_limited_token, validate_logon_evidence, validate_process_basics, validate_session_ids,
    validate_worker_token,
};
use anyhow::{Context, Result, ensure};
use butterpollo_session::workstation::{SessionEvidence, SessionIdentity};
use std::{fmt::Write as _, os::windows::io::OwnedHandle, sync::Arc};
use windows::{
    Win32::{
        Foundation::ERROR_INSUFFICIENT_BUFFER,
        System::{
            Com::CoCreateGuid,
            Threading::{GetProcessId, PROCESS_NAME_NATIVE, QueryFullProcessImageNameW},
        },
    },
    core::PWSTR,
};

const PROVIDER_NAME: &str = "native child session";
const EXPECTED_WORKER_DESKTOP: &str = r"WinSta0\Default";
const ACCOUNT_SURROGATE_PREFIX: &str = "workstation-account-";
const ACCOUNT_SURROGATE_HEX_LEN: usize = 32;

#[derive(Clone, PartialEq, Eq)]
struct PeerProcessEvidence {
    process: ProcessEvidence,
    token: TokenEvidence,
    executable: String,
}

#[derive(Clone, PartialEq, Eq)]
struct PeerEvidence {
    parent: u32,
    child: u32,
    parent_side: PeerProcessEvidence,
    worker: PeerProcessEvidence,
    parent_logon: LogonEvidence,
    child_logon: LogonEvidence,
}

/// Parent-side opaque identity binding for one limited ordinary-user child RDP
/// worker process.
///
/// Holding this binding pins the original worker process object via a
/// query/synchronize-only handle so Windows cannot recycle its PID while bound.
/// It provides session and process identity evidence only: it cannot observe
/// the child session's desktop from the parent, never establishes media, input,
/// clipboard, device or filesystem isolation, and never exposes real Windows
/// account identifiers or logon timestamps.
///
/// Always pair [`WorkerPeer`] with separate worker-side desktop attestation via
/// [`super::WorkerIdentity`] inside the child session.
#[derive(Clone)]
pub struct WorkerPeer {
    evidence: PeerEvidence,
    worker: Arc<OwnedHandle>,
    account_surrogate: String,
}

impl WorkerPeer {
    /// Fresh process and session evidence for the diagnostic challenge.
    /// The child must independently attest its current desktop.
    pub fn confirmation(
        &self,
    ) -> Result<butterpollo_session::workstation::supervisor::confirmation::Identity> {
        use butterpollo_session::workstation::{
            child::ChildSessions,
            supervisor::{WorkerStamp, confirmation::Identity},
        };
        self.recheck()?;
        let e = &self.evidence;
        Identity::new(
            ChildSessions {
                parent: e.parent,
                child: e.child,
            },
            WorkerStamp {
                pid: e.worker.process.pid,
                created: e.worker.process.created,
                logon: e.worker.token.authentication_id,
            },
            e.parent_logon.time,
            e.child_logon.time,
        )
        .map_err(|_| anyhow::anyhow!("worker confirmation unavailable"))
    }

    /// Bind an expected child workstation worker from the limited local parent
    /// console process.
    ///
    /// Independently verifies and pins:
    /// * distinct valid `parent` (active physical console) and `child` (active
    ///   RDP child) sessions with child sessions enabled and unambiguous
    ///   session inventory;
    /// * the limited non-elevated primary parent token with no thread
    ///   impersonation and matching parent/child WTS logon proofs;
    /// * the live worker process handle for `pid` matching the exact expected
    ///   `created` stamp, `child` session, non-elevated primary token, same
    ///   real Windows account SID as the parent, distinct child logon LUID,
    ///   and the exact same canonical NT executable path as the parent;
    /// * consistency across a fresh re-open of `pid` before returning.
    ///
    /// Refuses SYSTEM, service, elevated, impersonated, unknown, stale-logon,
    /// self-bound, replaced or ambiguous identities.
    pub fn bind(parent: u32, child: u32, pid: u32, created: u64) -> Result<Self> {
        validate_session_ids(parent, child)?;
        ensure!(
            valid_process_pid(pid) && pid != std::process::id(),
            "workstation parent cannot bind itself or an invalid worker process id"
        );
        ensure!(created != 0, "workstation worker creation time is missing");
        ensure_no_thread_impersonation("parent")?;

        let worker_handle = open_process(pid)?;
        let first = observe_peer_with_handle(parent, child, pid, created, &worker_handle)?;
        let reopened = open_process(pid)?;
        let second = observe_peer_with_handle(parent, child, pid, created, &reopened)?;
        validate_peer_recheck(&first, &second)?;
        verify_pinned_handle(&worker_handle, &first.worker)?;
        let account_surrogate = new_account_surrogate()?;
        validate_account_surrogate(&account_surrogate, &first.parent_side.token.account_sid)?;

        Ok(Self {
            evidence: first,
            worker: Arc::new(worker_handle),
            account_surrogate,
        })
    }

    /// Freshly revalidate the pinned worker process handle, re-open the worker
    /// PID, and verify that the parent, worker, executable, token, real SID
    /// match, active console and child RDP sessions, and both logon times are
    /// unchanged.
    pub fn recheck(&self) -> Result<()> {
        validate_peer_evidence(&self.evidence, self.evidence.worker.process.created)?;
        verify_pinned_handle(&self.worker, &self.evidence.worker)?;
        let reopened = open_process(self.evidence.worker.process.pid)?;
        let fresh = observe_peer_with_handle(
            self.evidence.parent,
            self.evidence.child,
            self.evidence.worker.process.pid,
            self.evidence.worker.process.created,
            &reopened,
        )?;
        validate_peer_recheck(&self.evidence, &fresh)?;
        verify_pinned_handle(&self.worker, &self.evidence.worker)
    }

    /// Between full peer observations, verify the live process objects and
    /// both original sign-ins. The desktop owner checks RDP and the complete
    /// session inventory on either side of this call. This is only for the
    /// already bound pair, never for establishing a new identity.
    pub(in crate::workstation) fn check_pins(&self) -> Result<()> {
        let e = &self.evidence;
        ensure_no_thread_impersonation("parent")?;
        ensure!(
            std::process::id() == e.parent_side.process.pid
                && crate::process::current_session()? == e.parent
                && crate::process::console_session() == e.parent
        );
        verify_pinned_handle(&open_process(std::process::id())?, &e.parent_side)?;
        verify_pinned_handle(&self.worker, &e.worker)?;
        ensure!(
            logon_snapshot(e.parent) == Some((e.parent_logon.time, ConnectionStatus::Active))
                && logon_snapshot(e.child) == Some((e.child_logon.time, ConnectionStatus::Active))
                && crate::process::console_session() == e.parent,
            "workstation peer sign-in changed"
        );
        verify_pinned_handle(&open_process(e.worker.process.pid)?, &e.worker)
    }

    /// Revalidate this peer binding and emit parent-side [`SessionEvidence`]
    /// for the portable session policy.
    ///
    /// This represents session and worker-process identity evidence only, never
    /// isolation. Account fields carry this binding's session-specific opaque
    /// surrogate after verifying the real Windows SID match internally. Because
    /// the parent console process cannot observe the child session's window
    /// station or active input desktop, `target.desktop` is set to the expected
    /// `WinSta0\Default` value and MUST be attested separately by
    /// [`super::WorkerIdentity`] inside the child session.
    pub fn session_evidence(&self) -> Result<SessionEvidence> {
        self.recheck()?;
        build_session_evidence(&self.evidence, &self.account_surrogate)
    }
}

fn validate_executable_path(path: &str) -> Result<()> {
    const DEVICE_PREFIX: &str = r"\Device\";
    let rest = path
        .get(..DEVICE_PREFIX.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(DEVICE_PREFIX))
        .and_then(|_| path.get(DEVICE_PREFIX.len()..))
        .context("workstation process executable path is invalid")?;
    ensure!(
        !rest.is_empty() && !path.contains('\0'),
        "workstation process executable path is invalid"
    );
    let mut parts = 0usize;
    for component in rest.split('\\') {
        ensure!(
            !component.is_empty() && component != "." && component != "..",
            "workstation process executable path is invalid"
        );
        parts += 1;
    }
    ensure!(parts >= 2, "workstation process executable path is invalid");
    Ok(())
}

fn validate_same_executable(parent: &str, worker: &str) -> Result<()> {
    validate_executable_path(parent)?;
    validate_executable_path(worker)?;
    // These are NT paths from handles. Folding case can conflate two
    // executables in a case-sensitive directory.
    ensure!(
        parent == worker,
        "workstation worker executable does not match the parent"
    );
    Ok(())
}

fn format_account_surrogate(bytes: [u8; 16]) -> Result<String> {
    ensure!(
        bytes.iter().any(|&byte| byte != 0),
        "workstation account surrogate entropy is missing"
    );
    let mut surrogate =
        String::with_capacity(ACCOUNT_SURROGATE_PREFIX.len() + ACCOUNT_SURROGATE_HEX_LEN);
    surrogate.push_str(ACCOUNT_SURROGATE_PREFIX);
    for byte in bytes {
        let _ = write!(&mut surrogate, "{byte:02x}");
    }
    Ok(surrogate)
}

fn new_account_surrogate() -> Result<String> {
    // SAFETY: CoCreateGuid generates a fresh random GUID with no preconditions.
    let guid = unsafe { CoCreateGuid() }
        .map_err(|_| anyhow::anyhow!("cannot create workstation account surrogate"))?;
    let mut bytes = [0u8; 16];
    bytes[..4].copy_from_slice(&guid.data1.to_be_bytes());
    bytes[4..6].copy_from_slice(&guid.data2.to_be_bytes());
    bytes[6..8].copy_from_slice(&guid.data3.to_be_bytes());
    bytes[8..].copy_from_slice(&guid.data4);
    format_account_surrogate(bytes)
}

fn validate_account_surrogate(surrogate: &str, real_sid: &str) -> Result<()> {
    let hex = surrogate
        .strip_prefix(ACCOUNT_SURROGATE_PREFIX)
        .context("workstation account surrogate is invalid")?;
    ensure!(
        hex.len() == ACCOUNT_SURROGATE_HEX_LEN
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            && hex.bytes().any(|byte| byte != b'0')
            && !surrogate.eq_ignore_ascii_case(real_sid),
        "workstation account surrogate is invalid"
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_parent_session_inventory(
    snapshot: &Inventory,
    parent: u32,
    child: u32,
    direct_current: u32,
    direct_console: u32,
    parent_process_session: u32,
    parent_token_session: u32,
    worker_process_session: u32,
    worker_token_session: u32,
) -> Result<()> {
    validate_session_ids(parent, child)?;
    ensure!(
        direct_current == parent
            && parent_process_session == parent
            && parent_token_session == parent
            && snapshot.current_session_id == parent,
        "workstation parent session does not match the active console"
    );
    ensure!(
        worker_process_session == child && worker_token_session == child,
        "workstation worker session does not match the child session"
    );
    validate_console_pair(snapshot, parent, child, direct_console)
}

fn validate_peer_evidence(evidence: &PeerEvidence, expected_worker_created: u64) -> Result<()> {
    validate_session_ids(evidence.parent, evidence.child)?;
    validate_limited_token(&evidence.parent_side.token, evidence.parent, "parent")?;
    validate_process_basics(&evidence.parent_side.process, evidence.parent)?;
    validate_logon_evidence(&evidence.parent_logon, evidence.parent)?;

    validate_worker_token(&evidence.worker.token, evidence.child)?;
    validate_process_basics(&evidence.worker.process, evidence.child)?;
    ensure!(
        expected_worker_created != 0 && evidence.worker.process.created == expected_worker_created,
        "workstation worker creation time does not match"
    );
    validate_logon_evidence(&evidence.child_logon, evidence.child)?;
    // Both timestamps use the Windows FILETIME epoch. A process from a
    // previous logon cannot be adopted even if its session ID matches.
    ensure!(
        evidence.worker.process.created >= evidence.child_logon.time as u64
            && evidence.parent_side.process.created >= evidence.parent_logon.time as u64,
        "workstation process predates its current logon"
    );

    ensure!(
        evidence.worker.process.pid != evidence.parent_side.process.pid,
        "workstation parent cannot bind itself as the worker"
    );
    ensure!(
        evidence.worker.token.account_sid == evidence.parent_side.token.account_sid,
        "workstation worker account does not match the parent"
    );
    // Windows LSA logon LUIDs belong to a single session; identical LUIDs
    // across distinct parent and child sessions indicate an ambiguous token.
    ensure!(
        evidence.worker.token.authentication_id != evidence.parent_side.token.authentication_id,
        "workstation worker logon identity is ambiguous with the parent"
    );
    validate_same_executable(
        &evidence.parent_side.executable,
        &evidence.worker.executable,
    )
}

fn validate_peer_recheck(expected: &PeerEvidence, fresh: &PeerEvidence) -> Result<()> {
    validate_peer_evidence(expected, expected.worker.process.created)?;
    validate_peer_evidence(fresh, expected.worker.process.created)?;
    ensure!(
        fresh == expected,
        "workstation worker peer identity changed"
    );
    Ok(())
}

fn build_session_evidence(
    evidence: &PeerEvidence,
    account_surrogate: &str,
) -> Result<SessionEvidence> {
    validate_peer_evidence(evidence, evidence.worker.process.created)?;
    validate_account_surrogate(account_surrogate, &evidence.parent_side.token.account_sid)?;
    let session_evidence = SessionEvidence {
        target: SessionIdentity {
            provider: PROVIDER_NAME.into(),
            session_id: evidence.child,
            account: account_surrogate.to_owned(),
            logon_id: evidence.worker.token.authentication_id,
            desktop: EXPECTED_WORKER_DESKTOP.into(),
            worker_pid: evidence.worker.process.pid,
            worker_created: evidence.worker.process.created,
        },
        target_active: true,
        console_session_id: evidence.parent,
        console_account: account_surrogate.to_owned(),
        console_active: true,
    };
    ensure!(
        session_evidence.verify().is_ok(),
        "workstation session evidence is incomplete"
    );
    Ok(session_evidence)
}

fn handle_process_id(handle: &OwnedHandle) -> Result<u32> {
    // SAFETY: `handle` is an open query-limited process handle live for this call.
    let pid = unsafe { GetProcessId(raw(handle)) };
    ensure!(
        valid_process_pid(pid),
        "cannot read workstation process id from handle"
    );
    Ok(pid)
}

fn process_image_path(handle: &OwnedHandle) -> Result<String> {
    let mut capacity = 1024usize;
    loop {
        let mut buffer = vec![0u16; capacity];
        let mut size = buffer.len() as u32;
        // SAFETY: `handle` is a live query-limited process handle, `buffer` is
        // writable for `size` UTF-16 code units, and `size` is a live local.
        match unsafe {
            QueryFullProcessImageNameW(
                raw(handle),
                PROCESS_NAME_NATIVE,
                PWSTR(buffer.as_mut_ptr()),
                &mut size,
            )
        } {
            Ok(()) => {
                let len = size as usize;
                ensure!(
                    len > 0 && len < buffer.len() && !buffer[..len].contains(&0),
                    "workstation process executable path is invalid"
                );
                let path = String::from_utf16(&buffer[..len])
                    .context("workstation process executable path is invalid")?;
                validate_executable_path(&path)?;
                return Ok(path);
            }
            Err(error)
                if error.code()
                    == windows::core::HRESULT::from_win32(ERROR_INSUFFICIENT_BUFFER.0)
                    && capacity < 32768 =>
            {
                capacity = (capacity * 2).min(32768);
            }
            Err(_) => anyhow::bail!("cannot read workstation process executable"),
        }
    }
}

fn verify_pinned_handle(handle: &OwnedHandle, expected: &PeerProcessEvidence) -> Result<()> {
    ensure!(
        handle_process_id(handle)? == expected.process.pid
            && process_creation(handle)? == expected.process.created
            && token_evidence(raw(handle))? == expected.token
            && process_image_path(handle)? == expected.executable,
        "workstation worker exited or changed identity"
    );
    Ok(())
}

fn observe_peer_with_handle(
    parent: u32,
    child: u32,
    worker_pid: u32,
    expected_worker_created: u64,
    worker_handle: &OwnedHandle,
) -> Result<PeerEvidence> {
    validate_session_ids(parent, child)?;
    ensure_no_thread_impersonation("parent")?;

    let parent_pid = std::process::id();
    ensure!(
        valid_process_pid(parent_pid) && valid_process_pid(worker_pid) && worker_pid != parent_pid,
        "workstation parent cannot bind itself or an invalid worker process id"
    );
    ensure!(
        expected_worker_created != 0,
        "workstation worker creation time is missing"
    );

    let parent_handle = open_process(parent_pid)?;
    ensure!(
        handle_process_id(&parent_handle)? == parent_pid,
        "workstation parent process identity is invalid"
    );
    let parent_created = process_creation(&parent_handle)?;
    let parent_token = token_evidence(raw(&parent_handle))?;
    let parent_executable = process_image_path(&parent_handle)?;
    let parent_process_session = crate::process::process_session(parent_pid)?;

    ensure!(
        handle_process_id(worker_handle)? == worker_pid,
        "workstation worker handle does not match the expected process id"
    );
    let worker_created = process_creation(worker_handle)?;
    ensure!(
        worker_created == expected_worker_created,
        "workstation worker creation time does not match"
    );
    let worker_token = token_evidence(raw(worker_handle))?;
    let worker_executable = process_image_path(worker_handle)?;
    let worker_process_session = crate::process::process_session(worker_pid)?;

    let direct_current = crate::process::current_session()?;
    let direct_console = crate::process::console_session();
    let parent_logon = observe_logon(parent, &parent_token.account_sid)?;
    let child_logon = observe_logon(child, &parent_token.account_sid)?;
    let snapshot = super::super::inventory()?;

    validate_parent_session_inventory(
        &snapshot,
        parent,
        child,
        direct_current,
        direct_console,
        parent_process_session,
        parent_token.session_id,
        worker_process_session,
        worker_token.session_id,
    )?;

    let evidence = PeerEvidence {
        parent,
        child,
        parent_side: PeerProcessEvidence {
            process: ProcessEvidence {
                pid: parent_pid,
                created: parent_created,
                session_id: parent_process_session,
            },
            token: parent_token,
            executable: parent_executable,
        },
        worker: PeerProcessEvidence {
            process: ProcessEvidence {
                pid: worker_pid,
                created: worker_created,
                session_id: worker_process_session,
            },
            token: worker_token,
            executable: worker_executable,
        },
        parent_logon,
        child_logon,
    };
    validate_peer_evidence(&evidence, expected_worker_created)?;

    ensure!(
        crate::process::current_session()? == direct_current
            && crate::process::console_session() == direct_console
            && logon_snapshot(parent)
                == Some((evidence.parent_logon.time, ConnectionStatus::Active))
            && logon_snapshot(child) == Some((evidence.child_logon.time, ConnectionStatus::Active))
            && process_creation(&parent_handle)? == parent_created
            && process_creation(worker_handle)? == expected_worker_created,
        "workstation worker peer identity changed during verification"
    );
    Ok(evidence)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        SessionInfo, SessionProtocol,
        identity::{
            LOCAL_SERVICE_SID, NETWORK_SERVICE_SID, PROTOCOL_CONSOLE, PROTOCOL_RDP, SYSTEM_SID,
        },
    };

    const PARENT_EXE: &str = r"\Device\HarddiskVolume3\Program Files\Rubylight\rubylight.exe";
    const USER_SID: &str = "S-1-5-21-1000-2000-3000-1001";
    const OTHER_SID: &str = "S-1-5-21-1000-2000-3000-1002";

    fn session(id: u32, console: bool) -> SessionInfo {
        SessionInfo {
            session_id: id,
            connection_status: ConnectionStatus::Active,
            connection_status_code: 0,
            protocol: if console {
                SessionProtocol::Console
            } else {
                SessionProtocol::RemoteDesktop
            },
            protocol_type: Some(if console {
                PROTOCOL_CONSOLE
            } else {
                PROTOCOL_RDP
            }),
            is_console_session: console,
            belongs_to_console_account: console.then_some(true),
        }
    }

    fn valid_parent_snapshot() -> Inventory {
        Inventory {
            console_session_id: Some(1),
            current_session_id: 1,
            child_sessions_enabled: Some(true),
            child_session_id: Some(2),
            child_session_id_known: true,
            sessions: vec![session(1, true), session(2, false)],
        }
    }

    fn check_parent_snapshot(snapshot: &Inventory) -> Result<()> {
        validate_parent_session_inventory(snapshot, 1, 2, 1, 1, 1, 1, 2, 2)
    }

    fn valid_peer() -> PeerEvidence {
        PeerEvidence {
            parent: 1,
            child: 2,
            parent_side: PeerProcessEvidence {
                process: ProcessEvidence {
                    pid: 1111,
                    created: 0x1000_2000,
                    session_id: 1,
                },
                token: TokenEvidence {
                    account_sid: USER_SID.into(),
                    authentication_id: 0x00AA_BBCC,
                    session_id: 1,
                    elevated: false,
                    primary: true,
                },
                executable: PARENT_EXE.into(),
            },
            worker: PeerProcessEvidence {
                process: ProcessEvidence {
                    pid: 4242,
                    created: 0x1234_5678,
                    session_id: 2,
                },
                token: TokenEvidence {
                    account_sid: USER_SID.into(),
                    authentication_id: 0x1122_3344,
                    session_id: 2,
                    elevated: false,
                    primary: true,
                },
                executable: PARENT_EXE.into(),
            },
            parent_logon: LogonEvidence {
                session_id: 1,
                time: 12345,
            },
            child_logon: LogonEvidence {
                session_id: 2,
                time: 0x1000_3000,
            },
        }
    }

    #[test]
    fn parent_session_inventory_requires_active_console_parent_and_active_rdp_child() {
        check_parent_snapshot(&valid_parent_snapshot()).unwrap();

        for (parent, child) in [(0, 2), (u32::MAX, 2), (1, 0), (1, u32::MAX), (2, 2)] {
            assert!(
                validate_parent_session_inventory(
                    &valid_parent_snapshot(),
                    parent,
                    child,
                    1,
                    1,
                    1,
                    1,
                    2,
                    2,
                )
                .is_err(),
                "invalid session pair {parent}/{child}"
            );
        }

        for args in [
            (2, 1, 1, 1, 2, 2),
            (1, 2, 1, 1, 2, 2),
            (1, 1, 2, 1, 2, 2),
            (1, 1, 1, 2, 2, 2),
            (1, 1, 1, 1, 1, 2),
            (1, 1, 1, 1, 2, 1),
        ] {
            assert!(
                validate_parent_session_inventory(
                    &valid_parent_snapshot(),
                    1,
                    2,
                    args.0,
                    args.1,
                    args.2,
                    args.3,
                    args.4,
                    args.5,
                )
                .is_err()
            );
        }

        let mut snapshot = valid_parent_snapshot();
        snapshot.current_session_id = 2;
        assert!(check_parent_snapshot(&snapshot).is_err());

        let mut snapshot = valid_parent_snapshot();
        snapshot.console_session_id = None;
        assert!(check_parent_snapshot(&snapshot).is_err());

        let mut snapshot = valid_parent_snapshot();
        snapshot.console_session_id = Some(2);
        assert!(check_parent_snapshot(&snapshot).is_err());

        let mut snapshot = valid_parent_snapshot();
        snapshot.child_sessions_enabled = Some(false);
        assert!(check_parent_snapshot(&snapshot).is_err());

        let mut snapshot = valid_parent_snapshot();
        snapshot.child_sessions_enabled = None;
        assert!(check_parent_snapshot(&snapshot).is_err());

        let mut snapshot = valid_parent_snapshot();
        snapshot.child_session_id_known = false;
        assert!(check_parent_snapshot(&snapshot).is_err());

        let mut snapshot = valid_parent_snapshot();
        snapshot.child_session_id = None;
        assert!(check_parent_snapshot(&snapshot).is_err());

        let mut snapshot = valid_parent_snapshot();
        snapshot.child_session_id = Some(3);
        assert!(check_parent_snapshot(&snapshot).is_err());

        // Parent console account proof must be explicitly known as true.
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions[0].belongs_to_console_account = None;
        assert!(check_parent_snapshot(&snapshot).is_err());
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions[0].belongs_to_console_account = Some(false);
        assert!(check_parent_snapshot(&snapshot).is_err());

        // Child account match may be unknown in WTS inventory (proven via process tokens
        // and WTS logon separately) or explicitly true, never false.
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions[1].belongs_to_console_account = Some(true);
        check_parent_snapshot(&snapshot).unwrap();
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions[1].belongs_to_console_account = Some(false);
        assert!(check_parent_snapshot(&snapshot).is_err());

        // Conflicting, duplicated, missing, disconnected or wrong-protocol entries.
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions.push(session(4, true));
        assert!(check_parent_snapshot(&snapshot).is_err());
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions.push(session(1, true));
        assert!(check_parent_snapshot(&snapshot).is_err());
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions.push(session(2, false));
        assert!(check_parent_snapshot(&snapshot).is_err());
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions.remove(0);
        assert!(check_parent_snapshot(&snapshot).is_err());
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions.pop();
        assert!(check_parent_snapshot(&snapshot).is_err());

        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions[0].connection_status = ConnectionStatus::Disconnected;
        assert!(check_parent_snapshot(&snapshot).is_err());
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions[0].protocol = SessionProtocol::RemoteDesktop;
        assert!(check_parent_snapshot(&snapshot).is_err());
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions[0].protocol_type = Some(PROTOCOL_RDP);
        assert!(check_parent_snapshot(&snapshot).is_err());

        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions[1].is_console_session = true;
        assert!(check_parent_snapshot(&snapshot).is_err());
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions[1].connection_status = ConnectionStatus::Disconnected;
        assert!(check_parent_snapshot(&snapshot).is_err());
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions[1].connection_status = ConnectionStatus::Unknown;
        assert!(check_parent_snapshot(&snapshot).is_err());
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions[1].protocol = SessionProtocol::Console;
        assert!(check_parent_snapshot(&snapshot).is_err());
        let mut snapshot = valid_parent_snapshot();
        snapshot.sessions[1].protocol = SessionProtocol::Unknown;
        assert!(check_parent_snapshot(&snapshot).is_err());
        for protocol in [None, Some(PROTOCOL_CONSOLE), Some(1), Some(3)] {
            let mut snapshot = valid_parent_snapshot();
            snapshot.sessions[1].protocol_type = protocol;
            assert!(check_parent_snapshot(&snapshot).is_err());
        }
    }

    #[test]
    fn peer_evidence_rejects_mismatched_executable_token_system_and_ambiguous_identities() {
        let valid = valid_peer();
        validate_peer_evidence(&valid, valid.worker.process.created).unwrap();

        // A path differing only in case might be a different executable.
        let mut mixed_case = valid.clone();
        mixed_case.worker.executable =
            r"\device\harddiskvolume3\Program Files\Rubylight\RUBYLIGHT.EXE".into();
        assert!(validate_peer_evidence(&mixed_case, mixed_case.worker.process.created).is_err());

        let mut entra = valid.clone();
        entra.parent_side.token.account_sid = "S-1-12-1-1000-2000-3000-4000".into();
        entra.worker.token.account_sid = "S-1-12-1-1000-2000-3000-4000".into();
        validate_peer_evidence(&entra, entra.worker.process.created).unwrap();

        // Expected creation time mismatches.
        assert!(validate_peer_evidence(&valid, 0).is_err());
        assert!(validate_peer_evidence(&valid, valid.worker.process.created + 1).is_err());

        // Non-user / SYSTEM / service / malformed SIDs on either side.
        for bad_sid in [
            "",
            SYSTEM_SID,
            LOCAL_SERVICE_SID,
            NETWORK_SERVICE_SID,
            "S-1-0-0",
            "S-1-1-0",
            "S-1-5-7",
            "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
            "S-1-5-90-0-1",
            "S-1-5-96-0-1",
            "not-a-sid",
        ] {
            let mut both = valid.clone();
            both.parent_side.token.account_sid = bad_sid.into();
            both.worker.token.account_sid = bad_sid.into();
            assert!(
                validate_peer_evidence(&both, both.worker.process.created).is_err(),
                "rejected SID case"
            );
        }

        // Executable path mismatches and malformed paths.
        for bad_exe in [
            "",
            r"C:\Program Files\Rubylight\rubylight.exe",
            r"\Device\HarddiskVolume3",
            r"\Device\HarddiskVolume3\",
            r"\Device\HarddiskVolume3\\rubylight.exe",
            r"\Device\HarddiskVolume3\..\rubylight.exe",
            r"\Device\HarddiskVolume3\.\rubylight.exe",
            "\x5cDevice\x5cHarddiskVolume3\x5crubylight.exe\0",
            r"\Device\HarddiskVolume3\Program Files\Rubylight\other.exe",
            r"\Device\HarddiskVolume4\Program Files\Rubylight\rubylight.exe",
        ] {
            let mut mismatch = valid.clone();
            mismatch.worker.executable = bad_exe.into();
            assert!(validate_peer_evidence(&mismatch, mismatch.worker.process.created).is_err());
        }

        let mut cases: Vec<(&str, PeerEvidence)> = Vec::new();
        let mut peer = valid.clone();
        peer.worker.process.pid = peer.parent_side.process.pid;
        cases.push(("self-bind parent pid", peer));
        let mut peer = valid.clone();
        peer.worker.process.pid = 0;
        cases.push(("zero worker pid", peer));
        let mut peer = valid.clone();
        peer.worker.process.pid = u32::MAX;
        cases.push(("sentinel worker pid", peer));
        let mut peer = valid.clone();
        peer.worker.process.created = 0;
        cases.push(("zero worker created", peer));
        let mut peer = valid.clone();
        peer.worker.process.session_id = valid.parent;
        cases.push(("worker process in parent session", peer));
        let mut peer = valid.clone();
        peer.parent_side.process.pid = 0;
        cases.push(("zero parent pid", peer));
        let mut peer = valid.clone();
        peer.parent_side.process.created = 0;
        cases.push(("zero parent created", peer));
        let mut peer = valid.clone();
        peer.parent_side.process.session_id = valid.child;
        cases.push(("parent process in child session", peer));
        let mut peer = valid.clone();
        peer.worker.token.account_sid = OTHER_SID.into();
        cases.push(("different worker SID", peer));
        let mut peer = valid.clone();
        peer.worker.token.elevated = true;
        cases.push(("elevated worker", peer));
        let mut peer = valid.clone();
        peer.worker.token.primary = false;
        cases.push(("impersonation worker token", peer));
        let mut peer = valid.clone();
        peer.worker.token.authentication_id = 0;
        cases.push(("missing worker auth id", peer));
        let mut peer = valid.clone();
        peer.worker.token.session_id = valid.parent;
        cases.push(("worker token in parent session", peer));
        let mut peer = valid.clone();
        peer.parent_side.token.elevated = true;
        cases.push(("elevated parent", peer));
        let mut peer = valid.clone();
        peer.parent_side.token.primary = false;
        cases.push(("impersonation parent token", peer));
        let mut peer = valid.clone();
        peer.parent_side.token.authentication_id = 0;
        cases.push(("missing parent auth id", peer));
        let mut peer = valid.clone();
        peer.parent_side.token.session_id = valid.child;
        cases.push(("parent token in child session", peer));
        let mut peer = valid.clone();
        peer.worker.token.authentication_id = peer.parent_side.token.authentication_id;
        cases.push(("ambiguous shared logon luid", peer));
        let mut peer = valid.clone();
        peer.parent_logon.time = 0;
        cases.push(("missing parent logon time", peer));
        let mut peer = valid.clone();
        peer.parent_logon.time = -1;
        cases.push(("negative parent logon time", peer));
        let mut peer = valid.clone();
        peer.parent_logon.session_id = valid.child;
        cases.push(("wrong parent logon session", peer));
        let mut peer = valid.clone();
        peer.child_logon.time = 0;
        cases.push(("missing child logon time", peer));
        let mut peer = valid.clone();
        peer.child_logon.time = -5;
        cases.push(("negative child logon time", peer));
        let mut peer = valid.clone();
        peer.child_logon.session_id = valid.parent;
        cases.push(("wrong child logon session", peer));

        for (label, candidate) in cases {
            let expected_created = candidate.worker.process.created;
            assert!(
                validate_peer_evidence(&candidate, expected_created).is_err(),
                "{label}"
            );
        }
    }

    #[test]
    fn matching_session_numbers_cannot_adopt_processes_from_an_earlier_logon() {
        let mut peer = valid_peer();
        let created = peer.worker.process.created;
        peer.child_logon.time = created as i64 + 1;
        assert!(validate_peer_evidence(&peer, created).is_err());
        peer.child_logon.time = created as i64;
        validate_peer_evidence(&peer, created).unwrap();
        peer.parent_logon.time = peer.parent_side.process.created as i64 + 1;
        assert!(validate_peer_evidence(&peer, created).is_err());
    }

    #[test]
    fn peer_recheck_rejects_replacements_stale_logon_and_any_identity_drift() {
        let expected = valid_peer();
        validate_peer_recheck(&expected, &expected.clone()).unwrap();

        let mut cases: Vec<(&str, PeerEvidence)> = Vec::new();
        let mut fresh = expected.clone();
        fresh.parent = 3;
        cases.push(("parent session changed", fresh));
        let mut fresh = expected.clone();
        fresh.child = 4;
        cases.push(("child session changed", fresh));
        let mut fresh = expected.clone();
        fresh.parent_side.process.pid += 1;
        cases.push(("parent pid changed", fresh));
        let mut fresh = expected.clone();
        fresh.parent_side.process.created += 1;
        cases.push(("parent creation changed", fresh));
        let mut fresh = expected.clone();
        fresh.parent_side.token.authentication_id += 1;
        cases.push(("parent logon luid changed", fresh));
        let mut fresh = expected.clone();
        fresh.parent_side.token.elevated = true;
        cases.push(("parent elevated", fresh));
        let mut fresh = expected.clone();
        fresh.parent_side.executable =
            r"\Device\HarddiskVolume3\Program Files\Rubylight\RUBYLIGHT.EXE".into();
        cases.push(("parent executable drift", fresh));
        let mut fresh = expected.clone();
        fresh.worker.process.pid += 1;
        cases.push(("worker pid replaced", fresh));
        let mut fresh = expected.clone();
        fresh.worker.process.created += 1;
        cases.push(("worker pid reused with new creation time", fresh));
        let mut fresh = expected.clone();
        fresh.worker.token.account_sid = OTHER_SID.into();
        cases.push(("worker account changed", fresh));
        let mut fresh = expected.clone();
        fresh.worker.token.authentication_id += 1;
        cases.push(("worker logon luid replaced", fresh));
        let mut fresh = expected.clone();
        fresh.worker.token.elevated = true;
        cases.push(("worker became elevated", fresh));
        let mut fresh = expected.clone();
        fresh.worker.token.primary = false;
        cases.push(("worker token no longer primary", fresh));
        let mut fresh = expected.clone();
        fresh.worker.executable =
            r"\Device\HarddiskVolume3\Program Files\Rubylight\other.exe".into();
        cases.push(("worker executable replaced", fresh));
        let mut fresh = expected.clone();
        fresh.parent_logon.time += 1;
        cases.push(("stale parent logon time", fresh));
        let mut fresh = expected.clone();
        fresh.child_logon.time += 1;
        cases.push(("stale child logon time", fresh));

        for (label, fresh) in cases {
            assert!(validate_peer_recheck(&expected, &fresh).is_err(), "{label}");
        }
    }

    #[test]
    fn session_evidence_uses_opaque_surrogate_and_expected_desktop_after_sid_check() {
        let peer = valid_peer();
        assert!(format_account_surrogate([0u8; 16]).is_err());

        let first_surrogate =
            format_account_surrogate([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16])
                .unwrap();
        let second_surrogate =
            format_account_surrogate([16, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1])
                .unwrap();

        let evidence = build_session_evidence(&peer, &first_surrogate).unwrap();
        assert_eq!(evidence.target.provider, PROVIDER_NAME);
        assert_eq!(evidence.target.session_id, peer.child);
        assert_eq!(evidence.console_session_id, peer.parent);
        assert!(evidence.target_active);
        assert!(evidence.console_active);
        assert_eq!(evidence.target.desktop, EXPECTED_WORKER_DESKTOP);
        assert_eq!(evidence.target.worker_pid, peer.worker.process.pid);
        assert_eq!(evidence.target.worker_created, peer.worker.process.created);
        assert_eq!(
            evidence.target.logon_id,
            peer.worker.token.authentication_id
        );
        assert_eq!(evidence.target.account, first_surrogate);
        assert_eq!(evidence.console_account, first_surrogate);

        // The emitted evidence passes portable SessionEvidence::verify() without
        // exposing real SIDs, usernames or executable paths.
        let verified = evidence.verify().unwrap();
        assert_eq!(verified.identity().session_id, peer.child);
        let debug_repr = format!("{evidence:?}");
        assert!(!debug_repr.contains("S-1-"));
        assert!(!debug_repr.contains("1001"));
        assert!(!debug_repr.contains("HarddiskVolume"));

        // Distinct session-specific surrogates produce distinct verified sessions.
        let other_evidence = build_session_evidence(&peer, &second_surrogate).unwrap();
        assert_ne!(
            verified,
            other_evidence.verify().unwrap(),
            "separate bindings must not share a reusable account surrogate"
        );

        // Reject invalid or SID-leaking surrogates and invalid peer evidence.
        for bad_surrogate in [
            "",
            "   ",
            USER_SID,
            "workstation-account-",
            "workstation-account-00000000000000000000000000000000",
            "workstation-account-0123456789ABCDEF0123456789abcdef",
            "workstation-account-0123456789abcdef0123456789abcdeg",
            "workstation-account-0123456789abcdef",
            "other-prefix-0123456789abcdef0123456789abcdef",
        ] {
            assert!(build_session_evidence(&peer, bad_surrogate).is_err());
        }

        let mut mismatched_sid = peer.clone();
        mismatched_sid.worker.token.account_sid = OTHER_SID.into();
        assert!(build_session_evidence(&mismatched_sid, &first_surrogate).is_err());
    }

    #[test]
    fn peer_errors_never_echo_sids_logons_pids_executables_or_surrogates() {
        let mut peer = valid_peer();
        peer.parent_side.token.account_sid = "S-1-5-21-9999-8888-7777-6666".into();
        peer.worker.token.account_sid = "S-1-5-21-5555-4444-3333-2222".into();
        peer.parent_side.executable = r"\Device\HarddiskVolume9\SecretParent\App.exe".into();
        peer.worker.executable = r"\Device\HarddiskVolume8\SecretWorker\Other.exe".into();
        peer.worker.process.pid = 42424;
        peer.worker.process.created = 0xDEADBEEF;
        peer.worker.token.authentication_id = 0xCAFEBABE;
        peer.child_logon.time = 987_654_321;

        let bad_surrogate = "workstation-account-0123456789abcdef0123456789abcdeg";
        let errors = [
            validate_peer_evidence(&peer, peer.worker.process.created)
                .unwrap_err()
                .to_string(),
            validate_same_executable(&peer.parent_side.executable, &peer.worker.executable)
                .unwrap_err()
                .to_string(),
            validate_account_surrogate(bad_surrogate, &peer.parent_side.token.account_sid)
                .unwrap_err()
                .to_string(),
            {
                let mut system_peer = valid_peer();
                system_peer.parent_side.token.account_sid = SYSTEM_SID.into();
                system_peer.worker.token.account_sid = SYSTEM_SID.into();
                validate_peer_evidence(&system_peer, system_peer.worker.process.created)
                    .unwrap_err()
                    .to_string()
            },
            {
                let mut stale = valid_peer();
                stale.child_logon.time = 987_654_321;
                validate_peer_recheck(&valid_peer(), &stale)
                    .unwrap_err()
                    .to_string()
            },
        ];

        for error in errors {
            for forbidden in [
                "S-1-",
                "9999",
                "5555",
                "SecretParent",
                "SecretWorker",
                "42424",
                "DEADBEEF",
                "CAFEBABE",
                "987654321",
                "0123456789abcdef",
            ] {
                assert!(
                    !error.contains(forbidden),
                    "peer error leaked sensitive value"
                );
            }
        }
    }
}
