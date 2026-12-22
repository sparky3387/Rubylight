//! Opaque Windows identity evidence for the limited workstation child worker,
//! the parent-side worker peer binding, and the app processes bound to the
//! worker.
//!
//! `WorkerIdentity::capture` runs inside the ordinary, non-elevated child RDP
//! worker and records its account, logon, session, worker process instance and
//! live interactive `WinSta0`/`Default` desktop evidence. `recheck` requires
//! fresh matching evidence, and `bind_process`/`recheck_process` bind another
//! process to the same account, logon, session and process instance while
//! rejecting PID reuse and the worker itself.
//!
//! [`WorkerPeer::bind`] runs on the limited local parent console side to
//! independently pin the worker process handle, PID, creation time, exact same
//! executable, non-elevated same-account token, active physical console and
//! child RDP sessions, and both logon times. Because the parent cannot observe
//! the child session's desktop, [`WorkerPeer::session_evidence`] sets the
//! expected `WinSta0\Default` desktop label and callers must require separate
//! worker-side desktop attestation from [`WorkerIdentity`].
//!
//! This verifies identity only. It does not establish input, audio, media or
//! filesystem isolation, never changes OS state or a process, never launches
//! or signs out sessions, and exposes no account identifiers, logon timestamps
//! or serialization.

mod application;
mod launch;
mod peer;
mod supervised;
mod window;

pub use launch::{ApprovedExecutable, PreparedApplication};
pub use peer::WorkerPeer;
pub(super) use supervised::WorkerProcess;
pub(crate) use window::detach_process_console;
pub use window::{BoundWindow, ChildDisplayPin, FocusPin, ResizeDesktopObservation, WindowInput};

use anyhow::{Context, Result, ensure};
use std::{
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::Arc,
};
use windows::{
    Win32::{
        Foundation::{ERROR_NO_TOKEN, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Security::{
            GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_STATISTICS, TokenElevation,
            TokenPrimary, TokenSessionId, TokenStatistics,
        },
        System::{
            StationsAndDesktops::{
                CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetProcessWindowStation,
                GetThreadDesktop, GetUserObjectInformationW, HDESK, OpenInputDesktop, UOI_FLAGS,
                UOI_IO, UOI_NAME, USEROBJECTFLAGS,
            },
            Threading::{
                GetCurrentThread, GetCurrentThreadId, GetProcessTimes, OpenProcess,
                OpenProcessToken, OpenThreadToken, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_SYNCHRONIZE, WaitForSingleObject,
            },
        },
        UI::WindowsAndMessaging::WSF_VISIBLE,
    },
    core::BOOL,
};

const PROTOCOL_CONSOLE: u16 = 0;
const PROTOCOL_RDP: u16 = 2;
const SYSTEM_SID: &str = "S-1-5-18";
const LOCAL_SERVICE_SID: &str = "S-1-5-19";
const NETWORK_SERVICE_SID: &str = "S-1-5-20";

#[derive(Clone, PartialEq, Eq)]
struct ProcessEvidence {
    pid: u32,
    created: u64,
    session_id: u32,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TokenEvidence {
    pub(crate) account_sid: String,
    pub(crate) authentication_id: u64,
    pub(crate) session_id: u32,
    pub(crate) elevated: bool,
    pub(crate) primary: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct LogonEvidence {
    session_id: u32,
    time: i64,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct DesktopEvidence {
    pub(super) window_station: Option<String>,
    pub(super) window_station_visible: bool,
    pub(super) thread_desktop: Option<String>,
    pub(super) thread_receives_input: bool,
    pub(super) input_desktop: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
struct WorkerEvidence {
    parent: u32,
    child: u32,
    process: ProcessEvidence,
    token: TokenEvidence,
    logon: LogonEvidence,
    parent_logon: LogonEvidence,
    desktop: DesktopEvidence,
}

#[derive(Clone, PartialEq, Eq)]
struct BoundEvidence {
    process: ProcessEvidence,
    token: TokenEvidence,
}

/// Opaque identity of the limited ordinary-user child worker, captured inside
/// that worker. It proves identity within the observed Windows session and
/// desktop only; it is not an isolation or authorization certificate.
#[derive(Clone)]
pub struct WorkerIdentity {
    evidence: WorkerEvidence,
    relationship: supervised::Relationship,
}

/// Opaque identity of one app process bound to a [`WorkerIdentity`]. It keeps
/// the original process object open and records its PID, creation time,
/// account, logon and session evidence so PID reuse and token changes fail.
/// Always call [`WorkerIdentity::recheck_process`] freshly before use.
#[derive(Clone)]
pub struct BoundProcess {
    evidence: BoundEvidence,
    process: Arc<OwnedHandle>,
}

impl BoundProcess {
    pub fn creation_stamp(&self) -> u64 {
        self.evidence.process.created
    }

    /// PID recorded when this process identity was bound. It is not authority
    /// by itself; call [`WorkerIdentity::recheck_process`] before every use.
    pub fn pid(&self) -> u32 {
        self.evidence.process.pid
    }

    /// Only the originally pinned kernel object can prove exit. An observation
    /// error cannot grant permission to start another instance of this app.
    pub fn exited(&self) -> Result<bool> {
        process_exited(&self.process, 0)
    }
}

fn process_exited(process: &OwnedHandle, wait_ms: u32) -> Result<bool> {
    // SAFETY: the query handle owns SYNCHRONIZE access for this whole wait.
    match unsafe { WaitForSingleObject(raw(process), wait_ms) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => anyhow::bail!("cannot determine process lifetime"),
    }
}

// A driver or Windows account query can include private details. Keep
// diagnostics typed all the way through nested anyhow contexts.
#[derive(Debug)]
struct WorkerCheck(&'static str);

impl std::fmt::Display for WorkerCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for WorkerCheck {}

/// Local probe evidence only. Windows can hide the child ID from a limited
/// child. The probe must separately obtain fresh confirmation from a pinned
/// console peer for each check. This type cannot bind, launch, or control apps,
/// open device routes or be converted to a WorkerIdentity.
#[derive(Clone)]
pub struct WorkerObservation(WorkerEvidence);

/// Read-only settings observers can operate in a diagnostic, but only
/// watches backed by a full worker identity can be used by a private feed.
pub(crate) enum SettingsWorker {
    Verified(WorkerIdentity),
    Diagnostic(WorkerObservation),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WatchRole {
    VerifiedFeed,
    Diagnostic,
}

impl SettingsWorker {
    pub(crate) fn role(&self) -> WatchRole {
        match self {
            Self::Verified(_) => WatchRole::VerifiedFeed,
            Self::Diagnostic(_) => WatchRole::Diagnostic,
        }
    }

    pub(crate) fn recheck(&self) -> Result<()> {
        match self {
            Self::Verified(worker) => worker.recheck(),
            Self::Diagnostic(worker) => worker.recheck(),
        }
    }
}

impl WorkerObservation {
    /// Opaque comparison value for the diagnostic's pinned console peer.
    /// No account, identifier or logon time is returned in a report.
    pub fn confirmation(
        &self,
    ) -> Result<butterpollo_session::workstation::supervisor::confirmation::Identity> {
        self.recheck()?;
        supervised::local_stamp(&self.0).map_err(|_| anyhow::anyhow!("unknown worker observation"))
    }

    pub fn capture(parent: u32, child: u32) -> Result<Self> {
        let local = Self(observe_worker(parent, child, Observer::LocalView)?);
        local.recheck()?;
        Ok(local)
    }

    pub fn recheck(&self) -> Result<()> {
        let fresh = observe_worker(self.0.parent, self.0.child, Observer::LocalView)?;
        validate_worker_recheck(&self.0, &fresh)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Observer {
    Parent,
    Worker,
    // Only the observation-only probe and the private SYSTEM-backed
    // corroboration path may consume an incomplete view of the parent.
    LocalView,
}

impl WorkerIdentity {
    pub(in crate::workstation) fn require_supervised_child(&self) -> Result<()> {
        ensure!(
            matches!(self.relationship, supervised::Relationship::Supervised(_))
                && self.evidence.child > 1
                && self.evidence.child != self.evidence.parent
        );
        self.recheck()
    }

    /// Only a fixed local label may leave a failed observation.
    pub fn refusal(error: &anyhow::Error) -> Option<&'static str> {
        error.downcast_ref::<WorkerCheck>().map(|stage| stage.0)
    }

    /// Capture the worker's identity inside the limited ordinary-user child.
    /// `parent` and `child` are the active console and active RDP child session
    /// IDs. SYSTEM, service, elevated and console tokens, a different child or
    /// changed parent, a non-active/non-RDP child, missing account/logon/
    /// session/process-creation evidence, or a missing interactive
    /// `WinSta0`/`Default` input desktop are refused.
    pub fn capture(parent: u32, child: u32) -> Result<Self> {
        let first = observe_worker(parent, child, Observer::Worker)?;
        let second = observe_worker(parent, child, Observer::Worker)?;
        ensure!(
            first == second,
            "workstation worker identity changed during capture"
        );
        Ok(Self {
            evidence: first,
            relationship: supervised::Relationship::Direct,
        })
    }

    /// Require fresh Windows evidence matching the captured worker identity:
    /// token, account, logon, session pair, process instance, desktop and
    /// active RDP child state.
    pub fn recheck(&self) -> Result<()> {
        self.relationship.recheck(&self.evidence)
    }

    /// Bind another process that must currently have the same account, logon,
    /// session and non-elevated ordinary-user token as this worker. The worker
    /// itself and invalid PID are rejected, and the process instance is pinned
    /// by an open query-only handle plus its creation time.
    pub fn bind_process(&self, pid: u32) -> Result<BoundProcess> {
        self.recheck()?;
        ensure!(
            valid_process_pid(pid) && pid != self.evidence.process.pid && pid != std::process::id(),
            "workstation cannot bind the worker process or an invalid process id"
        );
        let handle = open_process(pid)?;
        let evidence = observe_handle_process(pid, &handle)?;
        validate_bound_process_evidence(&evidence, &self.evidence)?;
        let fresh = observe_process(pid, &self.evidence)?;
        validate_bound_process_recheck(&evidence, &fresh, &self.evidence)?;
        ensure!(
            process_creation(&handle)? == evidence.process.created,
            "workstation process changed during binding"
        );
        Ok(BoundProcess {
            evidence,
            process: Arc::new(handle),
        })
    }

    /// Freshly revalidate both the worker and a previously bound process. The
    /// pinned handle must still refer to the same live process instance, and a
    /// freshly opened process must still have the recorded PID, creation time,
    /// account, logon, session and non-elevated token evidence.
    pub fn recheck_process(&self, process: &BoundProcess) -> Result<()> {
        self.recheck()?;
        validate_bound_process_evidence(&process.evidence, &self.evidence)?;
        let pinned_token = token_evidence(raw(&process.process))?;
        ensure!(
            process_creation(&process.process)? == process.evidence.process.created
                && pinned_token == process.evidence.token,
            "workstation process exited or changed identity"
        );
        let fresh = observe_process(process.evidence.process.pid, &self.evidence)?;
        validate_bound_process_recheck(&process.evidence, &fresh, &self.evidence)
    }
}

fn valid_session_id(session: u32) -> bool {
    session != 0 && session != u32::MAX
}

fn valid_process_pid(pid: u32) -> bool {
    pid != 0 && pid != u32::MAX
}

fn validate_session_ids(parent: u32, child: u32) -> Result<()> {
    ensure!(
        valid_session_id(parent) && valid_session_id(child) && parent != child,
        "workstation requires distinct non-zero parent and child sessions"
    );
    Ok(())
}

fn valid_sid_syntax(sid: &str) -> bool {
    sid.strip_prefix("S-1-")
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(authority, ids)| {
            if !authority
                .parse::<u64>()
                .is_ok_and(|value| value < 1 << 48 && value.to_string() == authority)
            {
                return false;
            }
            let mut count = 0usize;
            ids.split('-').all(|field| {
                count += 1;
                count <= 15
                    && field
                        .parse::<u32>()
                        .is_ok_and(|value| value.to_string() == field)
            })
        })
}

fn is_service_account_sid(sid: &str) -> bool {
    [
        SYSTEM_SID,
        LOCAL_SERVICE_SID,
        NETWORK_SERVICE_SID,
        "S-1-0-0",
        "S-1-1-0",
        "S-1-5-7",
        "S-1-5-11",
    ]
    .iter()
    .any(|special| sid.eq_ignore_ascii_case(special))
        || sid.starts_with("S-1-5-32-")
        || sid.starts_with("S-1-5-80-")
        || sid.starts_with("S-1-5-90-")
        || sid.starts_with("S-1-5-96-")
}

pub(crate) fn valid_user_sid(sid: &str) -> bool {
    valid_sid_syntax(sid) && !is_service_account_sid(sid)
}

pub(crate) fn validate_limited_token(
    token: &TokenEvidence,
    expected_session: u32,
    role: &str,
) -> Result<()> {
    ensure!(
        valid_session_id(expected_session) && valid_user_sid(&token.account_sid),
        "workstation {role} requires a signed-in user account"
    );
    ensure!(
        !token.elevated,
        "workstation {role} requires a limited non-elevated token"
    );
    ensure!(token.primary, "workstation {role} requires a primary token");
    ensure!(
        token.authentication_id != 0,
        "workstation {role} logon identity is missing"
    );
    ensure!(
        token.session_id == expected_session,
        "workstation {role} token session does not match the expected session"
    );
    Ok(())
}

fn validate_worker_token(token: &TokenEvidence, child: u32) -> Result<()> {
    validate_limited_token(token, child, "worker")
}

fn validate_process_basics(process: &ProcessEvidence, expected_session: u32) -> Result<()> {
    ensure!(
        valid_process_pid(process.pid),
        "workstation process id is invalid"
    );
    ensure!(
        process.created != 0,
        "workstation process creation time is missing"
    );
    ensure!(
        process.session_id == expected_session,
        "workstation process session does not match the expected session"
    );
    Ok(())
}

fn validate_logon_evidence(logon: &LogonEvidence, child: u32) -> Result<()> {
    ensure!(
        logon.session_id == child && logon.time > 0,
        "workstation worker account logon proof is missing or changed"
    );
    Ok(())
}

pub(super) fn validate_desktop_evidence(desktop: &DesktopEvidence) -> Result<()> {
    ensure!(
        desktop
            .window_station
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case("WinSta0"))
            && desktop.window_station_visible,
        "workstation worker is not on an interactive window station"
    );
    let thread = desktop
        .thread_desktop
        .as_deref()
        .context("workstation worker thread desktop is unavailable")?;
    let input = desktop
        .input_desktop
        .as_deref()
        .context("workstation worker input desktop is unavailable")?;
    ensure!(
        desktop.thread_receives_input
            && thread.eq_ignore_ascii_case("Default")
            && input.eq_ignore_ascii_case("Default")
            && thread.eq_ignore_ascii_case(input),
        "workstation worker is not on the live default input desktop"
    );
    Ok(())
}

fn validate_worker_principal(evidence: &WorkerEvidence) -> Result<()> {
    validate_session_ids(evidence.parent, evidence.child)?;
    validate_worker_token(&evidence.token, evidence.child)?;
    validate_process_basics(&evidence.process, evidence.child)?;
    validate_logon_evidence(&evidence.logon, evidence.child)?;
    validate_logon_evidence(&evidence.parent_logon, evidence.parent)
}

fn validate_worker_evidence(evidence: &WorkerEvidence) -> Result<()> {
    validate_worker_principal(evidence)?;
    validate_desktop_evidence(&evidence.desktop)
}

pub(super) fn validate_console_pair(
    snapshot: &super::Inventory,
    parent: u32,
    child: u32,
    direct_console: u32,
) -> Result<()> {
    validate_session_pair_inventory(snapshot, parent, child, direct_console, Observer::Parent)
}

fn validate_session_pair_inventory(
    snapshot: &super::Inventory,
    parent: u32,
    child: u32,
    direct_console: u32,
    observer: Observer,
) -> Result<()> {
    use super::{ConnectionStatus, SessionProtocol};
    validate_session_ids(parent, child)?;
    ensure!(
        direct_console == parent && snapshot.console_session_id == Some(parent),
        "workstation parent console session changed"
    );
    ensure!(
        snapshot.child_sessions_enabled == Some(true)
            && match (snapshot.child_session_id_known, snapshot.child_session_id) {
                (true, Some(id)) => id == child,
                (false, None) => observer == Observer::LocalView,
                _ => false,
            },
        "workstation child sessions are disabled or another child is active"
    );
    ensure!(
        snapshot
            .sessions
            .iter()
            .filter(|session| session.session_id != parent)
            .all(|session| !session.is_console_session),
        "workstation inventory reports a conflicting physical console session"
    );
    // A limited worker may lack permission to query the parent; the parent
    // console process must always prove its own console account match.
    let mut parents = snapshot.sessions.iter().filter(|s| s.session_id == parent);
    if let Some(console) = parents.next() {
        let identified = console.protocol == SessionProtocol::Console
            && console.protocol_type == Some(PROTOCOL_CONSOLE);
        let hidden = observer == Observer::LocalView
            && console.protocol == SessionProtocol::Unknown
            && console.protocol_type.is_none();
        ensure!(
            parents.next().is_none()
                && console.is_console_session
                && console.connection_status == ConnectionStatus::Active
                && (identified || hidden)
                && console.belongs_to_console_account != Some(false)
                && (observer != Observer::Parent
                    || console.belongs_to_console_account == Some(true)),
            "workstation parent physical console changed"
        );
    } else {
        ensure!(observer == Observer::LocalView, "missing physical console");
    }
    let mut matching_children = snapshot
        .sessions
        .iter()
        .filter(|session| session.session_id == child);
    let child_entry = matching_children
        .next()
        .context("workstation child session is missing from the inventory")?;
    ensure!(
        matching_children.next().is_none(),
        "workstation child session is duplicated in the inventory"
    );
    ensure!(
        !child_entry.is_console_session
            && child_entry.connection_status == ConnectionStatus::Active
            && child_entry.protocol == SessionProtocol::RemoteDesktop
            && child_entry.protocol_type == Some(PROTOCOL_RDP)
            && child_entry.belongs_to_console_account != Some(false),
        "workstation child is not an active RDP child of the console account"
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_session_inventory(
    snapshot: &super::Inventory,
    parent: u32,
    child: u32,
    direct_current: u32,
    direct_console: u32,
    process_session: u32,
    token_session: u32,
    observer: Observer,
) -> Result<()> {
    validate_session_ids(parent, child)?;
    ensure!(
        direct_current == child && process_session == child && token_session == child,
        "workstation worker session does not match the child session"
    );
    ensure!(
        snapshot.current_session_id == child,
        "workstation current session does not match the child session"
    );
    validate_session_pair_inventory(snapshot, parent, child, direct_console, observer)
}

fn validate_worker_recheck(expected: &WorkerEvidence, fresh: &WorkerEvidence) -> Result<()> {
    validate_worker_evidence(expected)?;
    validate_worker_evidence(fresh)?;
    ensure!(fresh == expected, "workstation worker identity changed");
    Ok(())
}

fn validate_bound_process_evidence(target: &BoundEvidence, worker: &WorkerEvidence) -> Result<()> {
    validate_worker_evidence(worker)?;
    validate_worker_token(&target.token, worker.child)?;
    validate_process_basics(&target.process, worker.child)?;
    ensure!(
        target.process.pid != worker.process.pid,
        "workstation cannot bind the worker process"
    );
    ensure!(
        target.token.account_sid == worker.token.account_sid,
        "workstation process account does not match the worker"
    );
    ensure!(
        target.token.authentication_id == worker.token.authentication_id,
        "workstation process logon does not match the worker"
    );
    ensure!(
        target.token.session_id == worker.token.session_id,
        "workstation process token session does not match the worker"
    );
    Ok(())
}

fn validate_bound_process_recheck(
    expected: &BoundEvidence,
    fresh: &BoundEvidence,
    worker: &WorkerEvidence,
) -> Result<()> {
    validate_bound_process_evidence(expected, worker)?;
    validate_bound_process_evidence(fresh, worker)?;
    ensure!(fresh == expected, "workstation process identity changed");
    Ok(())
}

pub(crate) fn ensure_no_thread_impersonation(role: &str) -> Result<()> {
    // A process token can be ordinary even when its calling thread is
    // impersonating another account. An access error is not proof of absence.
    let mut thread_token = HANDLE::default();
    // SAFETY: the pseudo handle refers to this thread and the output is a
    // live local. On success take ownership and release the token immediately.
    match unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut thread_token) } {
        Ok(()) => {
            drop(owned(thread_token));
            anyhow::bail!("unexpected impersonation on workstation {role}");
        }
        Err(e) if e.code() == windows::core::HRESULT::from_win32(ERROR_NO_TOKEN.0) => Ok(()),
        Err(_) => anyhow::bail!("workstation {role} thread identity unavailable"),
    }
}

fn inventory_refusal(
    snapshot: &super::Inventory,
    parent: u32,
    child: u32,
    observer: Observer,
) -> WorkerCheck {
    WorkerCheck(if snapshot.child_sessions_enabled != Some(true) {
        "worker_child_feature"
    } else if !snapshot.child_session_id_known && observer != Observer::LocalView {
        "worker_child_query"
    } else if (snapshot.child_session_id_known || snapshot.child_session_id.is_some())
        && snapshot.child_session_id != Some(child)
    {
        "worker_child_binding"
    } else if !snapshot
        .sessions
        .iter()
        .any(|entry| entry.session_id == parent)
    {
        "worker_parent_missing"
    } else if !snapshot
        .sessions
        .iter()
        .any(|entry| entry.session_id == child)
    {
        "worker_child_missing"
    } else {
        "worker_pair"
    })
}

fn observe_worker(parent: u32, child: u32, observer: Observer) -> Result<WorkerEvidence> {
    let evidence = sample_worker(parent, child, observer)?;
    validate_desktop_evidence(&evidence.desktop).context(WorkerCheck("worker_desktop"))?;
    Ok(evidence)
}

// Only initial sign-in can use a sample before its input desktop is ready.
fn sample_worker(parent: u32, child: u32, observer: Observer) -> Result<WorkerEvidence> {
    validate_session_ids(parent, child).context(WorkerCheck("worker_sessions"))?;
    ensure_no_thread_impersonation("worker").context(WorkerCheck("worker_thread"))?;
    let pid = std::process::id();
    ensure!(
        valid_process_pid(pid),
        "workstation worker process id is invalid"
    );
    let handle = open_process(pid).context(WorkerCheck("worker_process"))?;
    let created = process_creation(&handle).context(WorkerCheck("worker_creation"))?;
    let token = token_evidence(raw(&handle)).context(WorkerCheck("worker_token"))?;
    let process_session =
        crate::process::process_session(pid).context(WorkerCheck("worker_process_session"))?;
    let direct_current =
        crate::process::current_session().context(WorkerCheck("worker_current_session"))?;
    let direct_console = crate::process::console_session();
    // A normal user cannot always get another session's token. Require
    // the WTS domain/account and logon time for BOTH sessions independently.
    let logon =
        observe_logon(child, &token.account_sid).context(WorkerCheck("worker_child_logon"))?;
    let parent_logon =
        observe_logon(parent, &token.account_sid).context(WorkerCheck("worker_parent_logon"))?;
    let desktop = observe_desktop();
    let snapshot = super::inventory().context(WorkerCheck("worker_inventory"))?;
    validate_session_inventory(
        &snapshot,
        parent,
        child,
        direct_current,
        direct_console,
        process_session,
        token.session_id,
        observer,
    )
    .with_context(|| inventory_refusal(&snapshot, parent, child, observer))?;
    let evidence = WorkerEvidence {
        parent,
        child,
        process: ProcessEvidence {
            pid,
            created,
            session_id: process_session,
        },
        token,
        logon,
        parent_logon,
        desktop,
    };
    validate_worker_principal(&evidence).context(WorkerCheck("worker_evidence"))?;
    ensure!(
        crate::process::current_session().context(WorkerCheck("worker_current_session"))?
            == direct_current
            && crate::process::console_session() == direct_console
            && super::logon_time(child) == Some(evidence.logon.time)
            && super::logon_time(parent) == Some(evidence.parent_logon.time),
        WorkerCheck("worker_changed")
    );
    Ok(evidence)
}

fn observe_process(pid: u32, worker: &WorkerEvidence) -> Result<BoundEvidence> {
    let handle = open_process(pid)?;
    let evidence = observe_handle_process(pid, &handle)?;
    validate_bound_process_evidence(&evidence, worker)?;
    Ok(evidence)
}

fn observe_handle_process(pid: u32, handle: &OwnedHandle) -> Result<BoundEvidence> {
    let created = process_creation(handle)?;
    let token = token_evidence(raw(handle))?;
    let session_id = crate::process::process_session(pid)?;
    Ok(BoundEvidence {
        process: ProcessEvidence {
            pid,
            created,
            session_id,
        },
        token,
    })
}

fn observe_logon(child: u32, account_sid: &str) -> Result<LogonEvidence> {
    let first = super::logon_time(child).context("workstation logon proof is missing")?;
    let matched =
        super::caller_account_matches(child).context("workstation account proof is missing")?;
    ensure!(
        matched == account_sid,
        "workstation account proof does not match the worker token"
    );
    let second = super::logon_time(child).context("workstation logon proof is missing")?;
    ensure!(
        first == second,
        "workstation logon changed during identity verification"
    );
    Ok(LogonEvidence {
        session_id: child,
        time: first,
    })
}

pub(super) fn observe_desktop() -> DesktopEvidence {
    // SAFETY: GetProcessWindowStation returns a borrowed handle owned by this process.
    let station = unsafe { GetProcessWindowStation() }
        .ok()
        .filter(|handle| !handle.is_invalid());
    let (window_station, station_visible) = match station {
        Some(handle) => {
            let object = HANDLE(handle.0);
            (user_object_name(object), window_station_visible(object))
        }
        None => (None, false),
    };
    // SAFETY: GetCurrentThreadId has no preconditions and GetThreadDesktop returns
    // a borrowed handle for the calling thread.
    let thread = unsafe { GetThreadDesktop(GetCurrentThreadId()) }
        .ok()
        .filter(|handle| !handle.is_invalid());
    let thread_desktop = thread.and_then(|handle| user_object_name(HANDLE(handle.0)));
    let thread_receives_input =
        thread.is_some_and(|handle| desktop_receives_input(HANDLE(handle.0)));
    // SAFETY: OpenInputDesktop requests read-only object access and its new desktop
    // handle is owned once by OwnedDesktop for the duration of the name lookup.
    let input_desktop =
        unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) }
            .ok()
            .filter(|handle| !handle.is_invalid())
            .and_then(|handle| {
                let desktop = OwnedDesktop(handle);
                user_object_name(HANDLE((desktop.0).0))
            });
    DesktopEvidence {
        window_station,
        window_station_visible: station_visible,
        thread_desktop,
        thread_receives_input,
        input_desktop,
    }
}

struct OwnedDesktop(HDESK);

impl Drop for OwnedDesktop {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by OpenInputDesktop and is closed exactly once.
        unsafe {
            let _ = CloseDesktop(self.0);
        }
    }
}

fn user_object_name(handle: HANDLE) -> Option<String> {
    let mut buffer = [0u16; 256];
    let mut needed = 0u32;
    // SAFETY: `handle` is a live user-object handle for this call, `buffer` is
    // writable for its exact byte length, and `needed` is a local out-parameter.
    unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_NAME,
            Some(buffer.as_mut_ptr().cast()),
            size_of_val(&buffer) as u32,
            Some(&mut needed),
        )
    }
    .ok()?;
    if needed == 0 || needed as usize > size_of_val(&buffer) {
        return None;
    }
    let end = buffer.iter().position(|unit| *unit == 0)?;
    if end == 0 {
        return None;
    }
    String::from_utf16(&buffer[..end]).ok()
}

fn window_station_visible(handle: HANDLE) -> bool {
    let mut flags = USEROBJECTFLAGS::default();
    let mut needed = 0u32;
    // SAFETY: `handle` is a borrowed window-station handle live for this call
    // and `flags` is writable for its exact byte length.
    let ok = unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_FLAGS,
            Some((&raw mut flags).cast()),
            size_of::<USEROBJECTFLAGS>() as u32,
            Some(&mut needed),
        )
    }
    .is_ok();
    ok && needed as usize == size_of::<USEROBJECTFLAGS>()
        && (flags.dwFlags & (WSF_VISIBLE as u32)) != 0
}

fn desktop_receives_input(handle: HANDLE) -> bool {
    let mut flag = BOOL(0);
    // SAFETY: `handle` is a borrowed thread-desktop handle live for this call
    // and `flag` is a writable local BOOL.
    let ok = unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_IO,
            Some((&raw mut flag).cast()),
            size_of::<BOOL>() as u32,
            None,
        )
    }
    .is_ok();
    ok && flag.as_bool()
}

fn owned(handle: HANDLE) -> OwnedHandle {
    // SAFETY: callers pass a freshly opened handle they own and close it once here.
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

fn open_process(pid: u32) -> Result<OwnedHandle> {
    ensure!(valid_process_pid(pid), "workstation process id is invalid");
    // SAFETY: OpenProcess opens only a query/synchronize handle to the named
    // process; the returned handle is owned once by OwnedHandle.
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )
    }
    .context("cannot open workstation process identity")?;
    Ok(owned(handle))
}

fn process_creation(handle: &OwnedHandle) -> Result<u64> {
    // SAFETY: a zero-time wait on an open process handle only observes whether
    // that process object is still running.
    let state = unsafe { WaitForSingleObject(raw(handle), 0) };
    ensure!(state == WAIT_TIMEOUT, "workstation process is not running");
    let mut created = FILETIME::default();
    let (mut exited, mut kernel, mut user) = (created, created, created);
    // SAFETY: `handle` is open and every out-pointer is a live local FILETIME.
    unsafe {
        GetProcessTimes(
            raw(handle),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    }
    .context("cannot read workstation process creation time")?;
    Ok(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

pub(crate) fn token_evidence(process: HANDLE) -> Result<TokenEvidence> {
    let mut raw_token = HANDLE::default();
    // SAFETY: `process` is a live process handle for this call; on success Windows
    // writes an owned token handle exactly once.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw_token) }
        .context("cannot open workstation token identity")?;
    read_token(&owned(raw_token))
}

/// The installed host observes WTS credentials only as identity evidence.
/// The owned token is closed here and never handed to a helper or retained.
pub(super) fn session_principal(session: u32) -> Result<(String, u64)> {
    ensure_no_thread_impersonation("supervisor")?;
    let mut handle = HANDLE::default();
    // SAFETY: the session is checked by the host. On success WTS returns one
    // owned token in the live out-parameter, released after the query.
    unsafe { windows::Win32::System::RemoteDesktop::WTSQueryUserToken(session, &mut handle) }
        .context("cannot identify the signed-in workstation user")?;
    let token = read_token(&owned(handle))?;
    validate_limited_token(&token, session, "helper")?;
    Ok((token.account_sid, token.authentication_id))
}

pub(crate) fn read_token(token: &OwnedHandle) -> Result<TokenEvidence> {
    let account_sid = crate::process::token_user_sid(token)
        .context("cannot read workstation account identity")?;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut bytes = 0u32;
    // SAFETY: `token` is a live query handle and `elevation` is a local
    // TOKEN_ELEVATION of the exact length passed.
    unsafe {
        GetTokenInformation(
            raw(token),
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut bytes,
        )
    }
    .context("cannot read workstation token elevation")?;
    ensure!(
        bytes as usize >= size_of::<TOKEN_ELEVATION>(),
        "workstation token elevation evidence is missing"
    );
    let mut session_id = 0u32;
    bytes = 0;
    // SAFETY: `token` is a live query handle and `session_id` is a local u32 of
    // the exact length passed.
    unsafe {
        GetTokenInformation(
            raw(token),
            TokenSessionId,
            Some((&raw mut session_id).cast()),
            size_of::<u32>() as u32,
            &mut bytes,
        )
    }
    .context("cannot read workstation token session")?;
    ensure!(
        bytes as usize >= size_of::<u32>(),
        "workstation token session evidence is missing"
    );
    let mut statistics = TOKEN_STATISTICS::default();
    bytes = 0;
    // SAFETY: `token` is a live query handle and `statistics` is a local
    // TOKEN_STATISTICS of the exact length passed.
    unsafe {
        GetTokenInformation(
            raw(token),
            TokenStatistics,
            Some((&raw mut statistics).cast()),
            size_of::<TOKEN_STATISTICS>() as u32,
            &mut bytes,
        )
    }
    .context("cannot read workstation token logon identity")?;
    ensure!(
        bytes as usize >= size_of::<TOKEN_STATISTICS>(),
        "workstation token logon evidence is missing"
    );
    let authentication_id = (u64::from(statistics.AuthenticationId.HighPart as u32) << 32)
        | u64::from(statistics.AuthenticationId.LowPart);
    Ok(TokenEvidence {
        account_sid,
        authentication_id,
        session_id,
        elevated: elevation.TokenIsElevated != 0,
        primary: statistics.TokenType == TokenPrimary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{ConnectionStatus, Inventory, SessionInfo, SessionProtocol};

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

    fn valid_snapshot() -> Inventory {
        Inventory {
            console_session_id: Some(1),
            current_session_id: 2,
            child_sessions_enabled: Some(true),
            child_session_id: Some(2),
            child_session_id_known: true,
            sessions: vec![session(1, true), session(2, false)],
        }
    }

    pub(super) fn valid_worker() -> WorkerEvidence {
        WorkerEvidence {
            parent: 1,
            child: 2,
            process: ProcessEvidence {
                pid: 4242,
                created: 0x1234_5678,
                session_id: 2,
            },
            token: TokenEvidence {
                account_sid: "S-1-5-21-1000-2000-3000-1001".into(),
                authentication_id: 0x1122_3344,
                session_id: 2,
                elevated: false,
                primary: true,
            },
            parent_logon: LogonEvidence {
                session_id: 1,
                time: 12345,
            },
            logon: LogonEvidence {
                session_id: 2,
                time: 0x9876_5432,
            },
            desktop: DesktopEvidence {
                window_station: Some("WinSta0".into()),
                window_station_visible: true,
                thread_desktop: Some("Default".into()),
                thread_receives_input: true,
                input_desktop: Some("Default".into()),
            },
        }
    }

    fn valid_bound(worker: &WorkerEvidence) -> BoundEvidence {
        BoundEvidence {
            process: ProcessEvidence {
                pid: 5050,
                created: 0x8765_4321,
                session_id: worker.child,
            },
            token: TokenEvidence {
                account_sid: worker.token.account_sid.clone(),
                authentication_id: worker.token.authentication_id,
                session_id: worker.child,
                elevated: false,
                primary: true,
            },
        }
    }

    #[test]
    fn identity_diagnostics_cannot_echo_system_errors() {
        let err = anyhow::anyhow!("sensitive name or worker_parent_logon");
        assert_eq!(WorkerIdentity::refusal(&err), None);
        let err = err
            .context(WorkerCheck("worker_token"))
            .context("stage=logon_identity");
        assert_eq!(WorkerIdentity::refusal(&err), Some("worker_token"));
    }

    fn check_snapshot(snapshot: &Inventory) -> Result<()> {
        validate_session_inventory(snapshot, 1, 2, 2, 1, 2, 2, Observer::Worker)
    }

    #[test]
    fn hidden_child_relation_is_local_observation_only() {
        let check = |s: &Inventory, who| validate_session_pair_inventory(s, 1, 2, 1, who);
        let mut s = valid_snapshot();
        s.child_session_id = None;
        s.child_session_id_known = false;
        assert!(check(&s, Observer::LocalView).is_ok());
        assert!(check(&s, Observer::Worker).is_err());
        assert!(check(&s, Observer::Parent).is_err());
        s.sessions[0].protocol = SessionProtocol::Unknown;
        s.sessions[0].protocol_type = None;
        assert!(check(&s, Observer::LocalView).is_ok());
        s.sessions[0].belongs_to_console_account = Some(false);
        assert!(check(&s, Observer::LocalView).is_err());
        s.sessions.remove(0);
        assert!(check(&s, Observer::LocalView).is_ok());
        s.sessions[0].connection_status = ConnectionStatus::Disconnected;
        assert!(check(&s, Observer::LocalView).is_err());
        s.sessions[0].connection_status = ConnectionStatus::Active;
        s.child_sessions_enabled = None;
        assert!(check(&s, Observer::LocalView).is_err());
        s.child_sessions_enabled = Some(true);
        for (known, id) in [(true, None), (true, Some(3)), (false, Some(2))] {
            s.child_session_id_known = known;
            s.child_session_id = id;
            assert!(check(&s, Observer::LocalView).is_err());
        }
    }

    #[test]
    fn limited_worker_token_must_be_ordinary_primary_and_in_child_session() {
        let valid = valid_worker();
        validate_worker_token(&valid.token, valid.child).unwrap();
        for (index, sid) in [
            "",
            "S-1-5-18",
            "s-1-5-18",
            "S-1-5-19",
            "S-1-5-20",
            "S-1-5",
            "S-1-5-",
            "S-1-5-018",
            "S-1-5-+18",
            "S-1-5-21-4294967296",
            "not-a-sid",
        ]
        .into_iter()
        .enumerate()
        {
            let mut token = valid.token.clone();
            token.account_sid = sid.into();
            assert!(
                validate_worker_token(&token, valid.child).is_err(),
                "bad account case {index}"
            );
        }
        let mut token = valid.token.clone();
        token.elevated = true;
        assert!(validate_worker_token(&token, valid.child).is_err());
        let mut token = valid.token.clone();
        token.primary = false;
        assert!(validate_worker_token(&token, valid.child).is_err());
        let mut token = valid.token.clone();
        token.authentication_id = 0;
        assert!(validate_worker_token(&token, valid.child).is_err());
        let mut token = valid.token.clone();
        token.session_id = valid.parent;
        assert!(validate_worker_token(&token, valid.child).is_err());
    }

    #[test]
    fn worker_session_must_be_active_rdp_child_of_active_console_parent() {
        check_snapshot(&valid_snapshot()).unwrap();

        for (parent, child) in [(0, 2), (u32::MAX, 2), (1, 0), (1, u32::MAX), (2, 2)] {
            assert!(
                validate_session_inventory(
                    &valid_snapshot(),
                    parent,
                    child,
                    2,
                    1,
                    2,
                    2,
                    Observer::Worker
                )
                .is_err(),
                "session pair {parent}/{child}"
            );
        }
        for args in [
            (1, 2, 1, 1, 2, 2),
            (1, 2, 2, 2, 2, 2),
            (1, 2, 2, 1, 1, 2),
            (1, 2, 2, 1, 2, 1),
        ] {
            assert!(
                validate_session_inventory(
                    &valid_snapshot(),
                    args.0,
                    args.1,
                    args.2,
                    args.3,
                    args.4,
                    args.5,
                    Observer::Worker,
                )
                .is_err()
            );
        }

        let mut snapshot = valid_snapshot();
        snapshot.console_session_id = None;
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.console_session_id = Some(2);
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.current_session_id = 1;
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.child_sessions_enabled = Some(false);
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.child_sessions_enabled = None;
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.child_session_id = Some(3);
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.child_session_id = Some(2);
        snapshot.child_sessions_enabled = None;
        assert!(check_snapshot(&snapshot).is_err());

        let mut snapshot = valid_snapshot();
        snapshot.child_session_id_known = false;
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.child_session_id = None;
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.sessions.push(session(1, true));
        assert!(check_snapshot(&snapshot).is_err());
        let mut fresh = valid_worker();
        fresh.parent_logon.time += 1;
        assert!(validate_worker_recheck(&valid_worker(), &fresh).is_err());

        let mut snapshot = valid_snapshot();
        snapshot.sessions[1].belongs_to_console_account = Some(false);
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.sessions[1].belongs_to_console_account = Some(true);
        check_snapshot(&snapshot).unwrap();

        let mut snapshot = valid_snapshot();
        snapshot.sessions[0].is_console_session = false;
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.sessions[0].connection_status = ConnectionStatus::Connected;
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.sessions[0].protocol = SessionProtocol::RemoteDesktop;
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.sessions[0].protocol_type = Some(PROTOCOL_RDP);
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.sessions[0].protocol = SessionProtocol::Unknown;
        snapshot.sessions[0].protocol_type = None;
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.sessions.remove(0);
        assert!(check_snapshot(&snapshot).is_err());

        let mut snapshot = valid_snapshot();
        snapshot.sessions.push(session(4, true));
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.sessions.pop();
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.sessions.push(session(2, false));
        assert!(check_snapshot(&snapshot).is_err());

        let mut snapshot = valid_snapshot();
        snapshot.sessions[1].is_console_session = true;
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.sessions[1].connection_status = ConnectionStatus::Disconnected;
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.sessions[1].connection_status = ConnectionStatus::Unknown;
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.sessions[1].protocol = SessionProtocol::Console;
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.sessions[1].protocol = SessionProtocol::Other;
        assert!(check_snapshot(&snapshot).is_err());
        let mut snapshot = valid_snapshot();
        snapshot.sessions[1].protocol = SessionProtocol::Unknown;
        assert!(check_snapshot(&snapshot).is_err());
        for protocol in [None, Some(PROTOCOL_CONSOLE), Some(1), Some(3)] {
            let mut snapshot = valid_snapshot();
            snapshot.sessions[1].protocol_type = protocol;
            assert!(check_snapshot(&snapshot).is_err());
        }
    }

    #[test]
    fn worker_requires_account_logon_process_and_live_default_desktop_proofs() {
        let worker = valid_worker();
        validate_worker_evidence(&worker).unwrap();

        let mut evidence = worker.clone();
        evidence.process.pid = 0;
        assert!(validate_worker_evidence(&evidence).is_err());
        let mut evidence = worker.clone();
        evidence.process.pid = u32::MAX;
        assert!(validate_worker_evidence(&evidence).is_err());
        let mut evidence = worker.clone();
        evidence.process.created = 0;
        assert!(validate_worker_evidence(&evidence).is_err());
        let mut evidence = worker.clone();
        evidence.process.session_id = 1;
        assert!(validate_worker_evidence(&evidence).is_err());

        let mut evidence = worker.clone();
        evidence.logon.session_id = 1;
        assert!(validate_worker_evidence(&evidence).is_err());
        let mut evidence = worker.clone();
        evidence.logon.time = 0;
        assert!(validate_worker_evidence(&evidence).is_err());
        let mut evidence = worker.clone();
        evidence.logon.time = -1;
        assert!(validate_worker_evidence(&evidence).is_err());

        let desktop_cases: Vec<(&str, DesktopEvidence)> = vec![
            (
                "missing station",
                DesktopEvidence {
                    window_station: None,
                    ..worker.desktop.clone()
                },
            ),
            (
                "wrong station",
                DesktopEvidence {
                    window_station: Some("Service-0x0-3e7$".into()),
                    ..worker.desktop.clone()
                },
            ),
            (
                "hidden station",
                DesktopEvidence {
                    window_station_visible: false,
                    ..worker.desktop.clone()
                },
            ),
            (
                "missing thread",
                DesktopEvidence {
                    thread_desktop: None,
                    ..worker.desktop.clone()
                },
            ),
            (
                "wrong thread",
                DesktopEvidence {
                    thread_desktop: Some("Winlogon".into()),
                    ..worker.desktop.clone()
                },
            ),
            (
                "no input flag",
                DesktopEvidence {
                    thread_receives_input: false,
                    ..worker.desktop.clone()
                },
            ),
            (
                "missing input",
                DesktopEvidence {
                    input_desktop: None,
                    ..worker.desktop.clone()
                },
            ),
            (
                "secure input",
                DesktopEvidence {
                    input_desktop: Some("Winlogon".into()),
                    ..worker.desktop.clone()
                },
            ),
            (
                "other input",
                DesktopEvidence {
                    input_desktop: Some("Default2".into()),
                    ..worker.desktop.clone()
                },
            ),
        ];
        for (label, desktop) in desktop_cases {
            let mut evidence = worker.clone();
            evidence.desktop = desktop;
            assert!(validate_worker_evidence(&evidence).is_err(), "{label}");
        }
        let mut evidence = worker.clone();
        evidence.desktop.window_station = Some("winsta0".into());
        evidence.desktop.thread_desktop = Some("default".into());
        evidence.desktop.input_desktop = Some("DEFAULT".into());
        validate_worker_evidence(&evidence).unwrap();
    }

    #[test]
    fn recheck_rejects_every_single_identity_difference() {
        let expected = valid_worker();
        validate_worker_recheck(&expected, &expected.clone()).unwrap();

        let mut cases: Vec<(&str, WorkerEvidence)> = Vec::new();
        let mut evidence = expected.clone();
        evidence.parent = 4;
        cases.push(("parent session", evidence));
        let mut evidence = expected.clone();
        evidence.process.pid = 4343;
        cases.push(("worker pid", evidence));
        let mut evidence = expected.clone();
        evidence.process.created = 0x1234_5679;
        cases.push(("worker creation", evidence));
        let mut evidence = expected.clone();
        evidence.token.account_sid = "S-1-5-21-1000-2000-3000-1002".into();
        cases.push(("account", evidence));
        let mut evidence = expected.clone();
        evidence.token.authentication_id = 0x1122_3345;
        cases.push(("logon id", evidence));
        let mut evidence = expected.clone();
        evidence.logon.time = 0x9876_5433;
        cases.push(("logon time", evidence));
        let mut evidence = expected.clone();
        evidence.desktop.window_station = Some("winsta0".into());
        cases.push(("desktop evidence", evidence));
        let mut evidence = expected.clone();
        evidence.token.elevated = true;
        cases.push(("fresh elevated", evidence));
        for (label, fresh) in cases {
            assert!(
                validate_worker_recheck(&expected, &fresh).is_err(),
                "{label}"
            );
        }
    }

    #[test]
    fn bound_process_requires_same_identity_and_rejects_worker_and_pid_reuse() {
        let worker = valid_worker();
        let valid = valid_bound(&worker);
        validate_bound_process_evidence(&valid, &worker).unwrap();

        let mut cases: Vec<(&str, BoundEvidence)> = Vec::new();
        let mut target = valid.clone();
        target.process.pid = 0;
        cases.push(("zero pid", target));
        let mut target = valid.clone();
        target.process.pid = u32::MAX;
        cases.push(("sentinel pid", target));
        let mut target = valid.clone();
        target.process.pid = worker.process.pid;
        cases.push(("worker itself", target));
        let mut target = valid.clone();
        target.process.created = 0;
        cases.push(("missing creation", target));
        let mut target = valid.clone();
        target.process.session_id = worker.parent;
        cases.push(("process session", target));
        let mut target = valid.clone();
        target.token.account_sid = "S-1-5-21-1000-2000-3000-1002".into();
        cases.push(("account", target));
        let mut target = valid.clone();
        target.token.authentication_id = 0x1122_3345;
        cases.push(("logon", target));
        let mut target = valid.clone();
        target.token.session_id = worker.parent;
        cases.push(("token session", target));
        let mut target = valid.clone();
        target.token.elevated = true;
        cases.push(("elevated", target));
        let mut target = valid.clone();
        target.token.primary = false;
        cases.push(("impersonation token", target));
        let mut target = valid.clone();
        target.token.account_sid = SYSTEM_SID.into();
        cases.push(("system", target));
        let mut target = valid.clone();
        target.token.authentication_id = 0;
        cases.push(("missing logon id", target));
        for (label, target) in cases {
            assert!(
                validate_bound_process_evidence(&target, &worker).is_err(),
                "{label}"
            );
        }

        let mut other_worker = worker.clone();
        other_worker.token.account_sid = "S-1-5-21-1000-2000-3000-1002".into();
        assert!(validate_bound_process_evidence(&valid, &other_worker).is_err());
        let mut other_worker = worker.clone();
        other_worker.token.authentication_id = 0x9999;
        assert!(validate_bound_process_evidence(&valid, &other_worker).is_err());
    }

    #[test]
    fn process_recheck_rejects_pid_reuse_or_any_fresh_identity_difference() {
        let worker = valid_worker();
        let expected = valid_bound(&worker);
        validate_bound_process_recheck(&expected, &expected.clone(), &worker).unwrap();

        let mut cases: Vec<(&str, BoundEvidence)> = Vec::new();
        let mut fresh = expected.clone();
        fresh.process.created = 0x8765_4322;
        cases.push(("same pid new creation time", fresh));
        let mut fresh = expected.clone();
        fresh.process.pid = 5051;
        cases.push(("new pid same creation time", fresh));
        let mut fresh = expected.clone();
        fresh.token.account_sid = "S-1-5-21-1000-2000-3000-1002".into();
        cases.push(("account", fresh));
        let mut fresh = expected.clone();
        fresh.token.authentication_id = 0x5566;
        cases.push(("logon", fresh));
        let mut fresh = expected.clone();
        fresh.token.elevated = true;
        cases.push(("elevated", fresh));
        let mut fresh = expected.clone();
        fresh.token.primary = false;
        cases.push(("impersonation token", fresh));
        let mut fresh = expected.clone();
        fresh.process.session_id = worker.parent;
        cases.push(("session", fresh));
        let mut fresh = expected.clone();
        fresh.token.session_id = worker.parent;
        cases.push(("token session", fresh));
        for (label, fresh) in cases {
            assert!(
                validate_bound_process_recheck(&expected, &fresh, &worker).is_err(),
                "{label}"
            );
        }
    }

    #[test]
    fn identity_errors_do_not_echo_account_sid_or_logon_values() {
        let worker = valid_worker();
        for sid in [SYSTEM_SID, LOCAL_SERVICE_SID, NETWORK_SERVICE_SID] {
            let mut token = worker.token.clone();
            token.account_sid = sid.into();
            let error = validate_worker_token(&token, worker.child)
                .unwrap_err()
                .to_string();
            assert!(!error.contains(sid), "error echoed a service SID");
            assert!(!error.contains("S-1-"), "error echoed a SID prefix");
        }
        let mut target = valid_bound(&worker);
        target.token.account_sid = "S-1-5-21-9999-8888-7777-6666".into();
        let error = validate_bound_process_evidence(&target, &worker)
            .unwrap_err()
            .to_string();
        assert!(!error.contains("S-1-"), "error echoed a SID prefix");
        assert!(!error.contains("9999"), "error echoed a SID value");
        let mut evidence = worker.clone();
        evidence.logon.time = 0;
        let error = validate_worker_evidence(&evidence).unwrap_err().to_string();
        assert!(!error.contains("9876"), "error echoed a logon timestamp");
        let mut evidence = worker.clone();
        evidence.desktop.thread_desktop = Some("Winlogon".into());
        let error = validate_worker_evidence(&evidence).unwrap_err().to_string();
        assert!(!error.contains("Winlogon"), "error echoed a desktop name");
    }
}
