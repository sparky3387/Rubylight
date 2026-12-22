//! Combine the limited worker's local evidence with a fresh observation by
//! the installed console host. Neither endpoint can choose the other's target.

use super::{
    Arc, BoundEvidence, DesktopEvidence, Observer, OwnedHandle, WorkerEvidence, WorkerIdentity,
    observe_handle_process, observe_worker, open_process, sample_worker, validate_desktop_evidence,
    validate_process_basics, validate_worker_recheck, validate_worker_token,
};
use crate::ipc::Pipe;
use anyhow::{Context, Result, ensure};
use butterpollo_session::workstation::{
    child::ChildSessions,
    presentation::bridge::Port,
    provider::ProviderError,
    supervisor::{WorkerStamp, confirmation::Identity, handshake::Link},
};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

type PrivateResult<T> = Result<T, ProviderError>;

/// Only a limited helper which has verified the control channel may open
/// this second SYSTEM-owned channel. It carries no app commands.
pub(super) struct ConsolePipe(Pipe);

impl Port for ConsolePipe {
    fn wait_for_retry(&self, delay: std::time::Duration) {
        crate::workstation::supervisor::wait_for_pipe(delay);
    }

    fn try_send(&mut self, data: &[u8]) -> PrivateResult<bool> {
        self.0
            .send_bytes(data)
            .map_err(|_| ProviderError::Unavailable)?;
        Ok(true)
    }
    fn try_receive(&mut self) -> PrivateResult<Option<Vec<u8>>> {
        self.0
            .receive_bytes()
            .map_err(|_| ProviderError::Unavailable)
    }
}

#[derive(Clone)]
pub(super) enum Relationship {
    Direct,
    // Every bound app and device watch shares the same sequence and
    // invalidation. Losing the console can never select Direct.
    Supervised(Arc<Mutex<Option<Confirmation>>>),
}

pub(super) struct Confirmation {
    link: Link<ConsolePipe>,
    verified: Option<Instant>,
}

// Each capture, focus pin and input action nests a number of process
// checks. The SYSTEM peer monitors both logons independently throughout
// the interval. Never extend it on the strength of a local check.
const CONFIRM_INTERVAL: Duration = Duration::from_millis(100);

fn check_local(expected: &WorkerEvidence) -> Result<()> {
    super::ensure_no_thread_impersonation("worker")?;
    let pid = std::process::id();
    let current = observe_handle_process(pid, &open_process(pid)?)?;
    let active = |id, time| {
        super::super::logon_snapshot(id) == Some((time, super::super::ConnectionStatus::Active))
    };
    ensure!(
        current.process == expected.process
            && current.token == expected.token
            && crate::process::console_session() == expected.parent
            && active(expected.parent, expected.parent_logon.time)
            && active(expected.child, expected.logon.time)
            && super::observe_desktop() == expected.desktop,
        "workstation worker context changed"
    );
    Ok(())
}

pub(super) fn local_stamp(e: &WorkerEvidence) -> PrivateResult<Identity> {
    Identity::new(
        ChildSessions {
            parent: e.parent,
            child: e.child,
        },
        WorkerStamp {
            pid: e.process.pid,
            created: e.process.created,
            logon: e.token.authentication_id,
        },
        e.parent_logon.time,
        e.logon.time,
    )
}

// Before the first successful desktop sample Windows can deny access to
// OpenInputDesktop. Never wait through an observed lock or desktop switch.
fn startup_ready(desktop: &DesktopEvidence) -> Result<bool> {
    if desktop.input_desktop.is_none()
        && desktop.window_station_visible
        && desktop
            .window_station
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("WinSta0"))
        && desktop
            .thread_desktop
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("Default"))
    {
        return Ok(false);
    }
    validate_desktop_evidence(desktop)?;
    Ok(true)
}

impl WorkerIdentity {
    pub(in crate::workstation) fn capture_supervised(
        pair: ChildSessions,
        control_id: &str,
        host: u32,
    ) -> Result<Self> {
        let pipe = Pipe::workstation_confirmation_client(control_id, host)?;
        let mut link = Link::new(ConsolePipe(pipe));
        let evidence = link
            .enter(|| {
                let evidence = sample_worker(pair.parent, pair.child, Observer::LocalView)
                    .map_err(|_| ProviderError::Unavailable)?;
                let ready =
                    startup_ready(&evidence.desktop).map_err(|_| ProviderError::Unavailable)?;
                Ok((local_stamp(&evidence)?, ready.then_some(evidence)))
            })
            .map_err(|_| anyhow::anyhow!("workstation sign-in could not be verified"))?;
        let identity = Self {
            evidence,
            relationship: Relationship::Supervised(Arc::new(Mutex::new(Some(Confirmation {
                link,
                verified: None,
            })))),
        };
        identity.recheck()?;
        Ok(identity)
    }
}

impl Relationship {
    pub(super) fn recheck(&self, expected: &WorkerEvidence) -> Result<()> {
        let Self::Supervised(shared) = self else {
            let fresh = observe_worker(expected.parent, expected.child, Observer::Worker)?;
            return validate_worker_recheck(expected, &fresh);
        };
        let mut guard = shared
            .lock()
            .map_err(|_| anyhow::anyhow!("workstation check interrupted"))?;
        // Taking the link makes any failure permanent across all clones.
        let mut confirmation = guard.take().context("workstation confirmation lost")?;
        if confirmation
            .verified
            .is_some_and(|at| at.elapsed() < CONFIRM_INTERVAL)
        {
            check_local(expected)?;
            confirmation
                .link
                .check_open()
                .map_err(|_| anyhow::anyhow!("workstation supervisor lost"))?;
            if confirmation
                .verified
                .is_some_and(|at| at.elapsed() < CONFIRM_INTERVAL)
            {
                *guard = Some(confirmation);
                return Ok(());
            }
        }
        let sample = || -> Result<WorkerEvidence> {
            let fresh = observe_worker(expected.parent, expected.child, Observer::LocalView)?;
            validate_worker_recheck(expected, &fresh)?;
            Ok(fresh)
        };
        let started = Instant::now();
        let local = sample()?;
        local_stamp(&local)
            .and_then(|stamp| confirmation.link.confirm(stamp))
            .map_err(|_| anyhow::anyhow!("workstation console confirmation failed"))?;
        sample()?;
        confirmation.verified = Some(started);
        *guard = Some(confirmation);
        Ok(())
    }
}

/// A second, query-only reference to the exact process launched by the
/// supervisor. The thread servicing confirmations holds no job or launch rights.
pub(in crate::workstation) struct WorkerProcess {
    handle: OwnedHandle,
    expected: BoundEvidence,
}

fn verify_launched(
    evidence: &BoundEvidence,
    stamp: WorkerStamp,
    child: u32,
    account: &str,
) -> Result<()> {
    validate_worker_token(&evidence.token, child)?;
    validate_process_basics(&evidence.process, child)?;
    ensure!(
        evidence.process.pid == stamp.pid
            && evidence.process.created == stamp.created
            && evidence.token.authentication_id == stamp.logon
            && evidence.token.account_sid == account,
        "workstation worker does not match the launched process"
    );
    Ok(())
}

impl WorkerProcess {
    /// Only used after a failed release. A broken pipe or reused PID
    /// cannot establish that the originally pinned worker is gone.
    pub(in crate::workstation) fn confirm_exit(&self) -> Result<bool> {
        super::process_exited(&self.handle, 250)
    }

    pub(in crate::workstation) fn pin(
        stamp: WorkerStamp,
        child: u32,
        account: &str,
    ) -> Result<Self> {
        let handle = open_process(stamp.pid)?;
        let expected = observe_handle_process(stamp.pid, &handle)?;
        verify_launched(&expected, stamp, child, account)?;
        Ok(Self { handle, expected })
    }

    pub(in crate::workstation) fn recheck(&self) -> Result<()> {
        ensure!(
            observe_handle_process(self.expected.process.pid, &self.handle)? == self.expected,
            "workstation worker process changed"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::valid_worker;
    use super::*;

    #[test]
    fn only_initial_missing_input_desktop_may_wait() {
        let mut desktop = valid_worker().desktop;
        assert!(startup_ready(&desktop).unwrap());
        desktop.input_desktop = Some("Winlogon".into());
        assert!(startup_ready(&desktop).is_err());
        desktop.input_desktop = None;
        assert!(!startup_ready(&desktop).unwrap());
        assert!(validate_desktop_evidence(&desktop).is_err());
        desktop.thread_desktop = None;
        assert!(startup_ready(&desktop).is_err());
        let mut desktop = valid_worker().desktop;
        desktop.thread_receives_input = false;
        assert!(startup_ready(&desktop).is_err());
        desktop.input_desktop = None;
        desktop.window_station_visible = false;
        assert!(startup_ready(&desktop).is_err());
    }

    #[test]
    fn process_stamp_needs_the_expected_ordinary_child_principal() {
        let worker = valid_worker();
        let bound = BoundEvidence {
            process: worker.process,
            token: worker.token,
        };
        let stamp = WorkerStamp {
            pid: bound.process.pid,
            created: bound.process.created,
            logon: bound.token.authentication_id,
        };
        let check =
            |e: &BoundEvidence| verify_launched(e, stamp, worker.child, &bound.token.account_sid);
        check(&bound).unwrap();
        let changes: [fn(&mut BoundEvidence); 8] = [
            |e: &mut BoundEvidence| e.process.pid += 1,
            |e| e.process.created += 1,
            |e| e.process.session_id += 1,
            |e| e.token.elevated = true,
            |e| e.token.primary = false,
            |e| e.token.session_id += 1,
            |e| e.token.authentication_id += 1,
            |e| e.token.account_sid.push('1'),
        ];
        for change in changes {
            let mut altered = bound.clone();
            change(&mut altered);
            assert!(check(&altered).is_err());
        }
    }
}
