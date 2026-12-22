//! Answer one pinned worker's requests on a separate local channel. The
//! control thread can be waiting for Enter or a media reply, so it must
//! never be responsible for satisfying an in-flight identity check.

use super::{ChildSessions, Helper, LaunchTarget, POLL, Pipe, WorkerStamp, identity, private};
use anyhow::{Context, Result, ensure};
use butterpollo_session::workstation::supervisor::confirmation::{Identity, Server};
use std::{
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

mod changes;

const VERIFY_INTERVAL: Duration = Duration::from_millis(50);

// Shared only by the launch target for this one child and its clones. The
// monitor alone publishes full WTS logon readbacks. No foreground request
// can extend their lifetime or revive a stopped monitor.
#[derive(Clone, Default)]
pub(super) struct Readback(Arc<Mutex<State>>);

#[derive(Default)]
enum State {
    #[default]
    Starting,
    Verified(Instant),
    Lost,
}

impl Readback {
    fn active(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        let state = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("confirmation lost"))?;
        ensure!(
            !matches!(*state, State::Lost),
            "workstation confirmation ended"
        );
        Ok(state)
    }

    pub(super) fn recent(&self, now: Instant) -> Result<bool> {
        Ok(matches!(*self.active()?, State::Verified(at) if
            now.checked_duration_since(at).is_some_and(|age| age < VERIFY_INTERVAL)))
    }

    fn record(&self, started: Instant) -> Result<()> {
        *self.active()? = State::Verified(started);
        Ok(())
    }

    fn stop(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = State::Lost;
    }
}

struct Guard(Readback);
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// A verifier holds a query handle to the worker. It has no reference to
/// the process job, control channel, or any of the application's resources.
pub(super) struct Console {
    readback: Readback,
    thread: JoinHandle<()>,
}

impl Console {
    pub(super) fn start(pipe: Pipe, helper: &Helper) -> Result<Self> {
        ensure!(helper.target.is_worker(), "missing confirmation target");
        let target = helper.target.clone();
        let stamp = helper.stamp();
        let process = identity::WorkerProcess::pin(stamp, target.session(), target.account_sid())?;
        let readback = target.readback.clone();
        let thread = thread::Builder::new()
            .name("workstation-confirm".into())
            .spawn(move || {
                // Any failure closes the one-use server permanently. The
                // helper observes channel loss, including during startup.
                let _ = serve(pipe, target, stamp, process);
            })?;
        Ok(Self { readback, thread })
    }

    pub(super) fn running(&self) -> bool {
        !self.thread.is_finished() && self.readback.active().is_ok()
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        // Only a bounded nonblocking write may hold this lock. Do not wait
        // on an OS observation. If it returns late it cannot issue a reply.
        self.readback.stop();
        self.thread.thread().unpark();
    }
}

fn serve(
    pipe: Pipe,
    target: LaunchTarget,
    stamp: WorkerStamp,
    process: identity::WorkerProcess,
) -> Result<()> {
    let _guard = Guard(target.readback.clone());
    let worker = target.worker.as_ref().context("missing worker logon")?;
    let pair = ChildSessions {
        parent: target.console.session,
        child: worker.session,
    };
    let active = || target.readback.active().is_ok();
    let mut server = Server::default();
    let start = Instant::now();
    while active() && !pipe.connected(stamp.pid)? {
        ensure!(
            start.elapsed() < Duration::from_secs(30),
            "worker confirmation startup expired"
        );
        thread::park_timeout(POLL);
    }
    // Keep monitoring the original pair even while the worker is in an
    // input or capture call. A failed check closes this one-use channel.
    let changes = changes::Watch::start(pair.child)?;
    let mut recent = None::<Instant>;
    let verify = || -> Result<()> {
        let started = Instant::now();
        process.recheck()?;
        target.check_pair(pair)?;
        process.recheck()?;
        changes.check()?;
        target.readback.record(started)
    };
    while active() {
        changes.check()?;
        let Some(request) = pipe.receive_bytes()? else {
            if !target.readback.recent(Instant::now())? {
                verify()?;
            }
            // Avoid a tight polling loop when detached, while keeping
            // adjacent checks within a capture operation responsive.
            super::wait_for_pipe(
                if recent.is_some_and(|t| t.elapsed() < Duration::from_millis(25)) {
                    Duration::from_micros(250)
                } else {
                    POLL
                },
            );
            continue;
        };
        let response = server
            .answer(&request, || {
                private(verify())?;
                Identity::new(pair, stamp, target.console.time, worker.time)
            })
            .map_err(|_| anyhow::anyhow!("workstation confirmation refused"))?;
        ensure!(pipe.connected(stamp.pid)?, "worker confirmation peer lost");
        let _sending = target.readback.active()?;
        pipe.send_bytes(&response)?;
        recent = Some(Instant::now());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_logon_readback_is_per_worker_expires_from_start_and_cannot_be_revived() {
        let pin = Readback::default();
        let guard = Guard(pin.clone());
        let other = Readback::default();
        let start = Instant::now();
        assert!(!pin.recent(start).unwrap());
        pin.record(start).unwrap();
        assert!(!other.recent(start).unwrap());
        assert!(
            pin.recent(start + VERIFY_INTERVAL - Duration::from_millis(1))
                .unwrap()
        );
        assert!(!pin.recent(start + VERIFY_INTERVAL).unwrap());
        assert!(!pin.recent(start - Duration::from_millis(1)).unwrap());
        drop(guard);
        assert!(pin.recent(start).is_err());
        assert!(pin.record(start).is_err());
        assert!(pin.clone().recent(start + VERIFY_INTERVAL).is_err());
    }
}
