//! Verification of the approved application sources that may contribute to
//! the isolated Work playback mix. The audio thread owns capture and never
//! re-resolves approvals or processes; this bounded verifier returns only
//! exact pinned identities after fresh worker/token/executable checks.

use super::WindowOffers;
use anyhow::Result;
use butterpollo_session::audio_scope::Identity;
use butterpollo_win_io::workstation::{
    identity::{BoundProcess, WorkerIdentity},
    supervisor::PlaybackSource,
};

fn identity(process: &BoundProcess) -> Identity {
    Identity {
        pid: process.pid(),
        started: process.creation_stamp(),
    }
}

/// A signaled handle for the original process is conclusive even when
/// it exits during a token, image or audio check. A failed exit query
/// or a failed check on a running process still rejects the observation.
fn while_running<T>(
    exited: impl Fn() -> Result<bool>,
    read: impl FnOnce() -> Result<T>,
) -> Result<Option<T>> {
    if exited()? {
        return Ok(None);
    }
    let result = read();
    if exited()? {
        return Ok(None);
    }
    result.map(Some)
}

impl WindowOffers {
    pub(in crate::workstation) fn verified_playback_sources(
        &mut self,
        w: &WorkerIdentity,
    ) -> Result<Vec<PlaybackSource>> {
        let mut verified = Vec::with_capacity(self.approved.len());
        for (&app, approval) in &self.approved {
            if Some(app) == self.local.terminal || approval.withdrawn.get() {
                continue;
            }
            let Some(running) = self.running.target(app) else {
                continue;
            };
            let process = &running.process;
            let present = while_running(
                || process.exited(),
                || {
                    // Both the original token and the current process instance
                    // must match the approved job.
                    w.recheck_process(process)?;
                    approval.executable.verify_instance(process)?;
                    Ok(identity(process))
                },
            )?;
            if let Some(identity) = present {
                verified.push(PlaybackSource { app, identity });
            }
        }
        Ok(verified)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn only_a_proven_exit_can_retire_a_source_during_process_recheck() {
        let exited = Cell::new(false);
        let sample = while_running(
            || Ok(exited.get()),
            || {
                exited.set(true);
                anyhow::bail!("process exited during check")
            },
        );
        assert!(matches!(sample, Ok(None::<()>)));
        assert!(matches!(
            while_running(
                || Ok(true),
                || -> Result<()> { panic!("opened retired source") }
            ),
            Ok(None)
        ));
        let denied = || -> Result<()> { anyhow::bail!("wrong process") };
        assert!(while_running(|| Ok(false), denied).is_err());
        assert!(while_running(|| anyhow::bail!("lost process handle"), denied).is_err());
        let again = Cell::new(false);
        // Even data read successfully must not escape after the source exits.
        assert_eq!(
            while_running(
                || Ok(again.get()),
                || {
                    again.set(true);
                    Ok(1)
                }
            )
            .unwrap(),
            None
        );
    }
}
