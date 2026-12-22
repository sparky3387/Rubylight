//! Keep both settings subscriptions on the inventory thread. Each console
//! confirmation needs a fresh result from the very same pair of watches.

use super::{INPUT_CONFIRMATIONS, PATTERN_CONFIRMATIONS, SETTINGS_CONFIRMATIONS};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    time::{Duration, Instant},
};

const REPLY_LIMIT: Duration = Duration::from_secs(2);
const WATCH_LIMIT: Duration = Duration::from_secs(20);

/// The console knows which RDP mode it requested. An empty render list in
/// the child cannot turn a silent-playback experiment into an audio-off run.
pub(super) fn confirmation_limit(silent_audio: bool) -> u64 {
    if silent_audio {
        SETTINGS_CONFIRMATIONS
    } else {
        SETTINGS_CONFIRMATIONS + INPUT_CONFIRMATIONS.max(PATTERN_CONFIRMATIONS)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Exercise {
    Input,
    Pattern,
    Paired,
}

impl Exercise {
    fn checks(self) -> u64 {
        match self {
            Self::Paired => 2,
            Self::Input => INPUT_CONFIRMATIONS,
            Self::Pattern => PATTERN_CONFIRMATIONS,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Refusal {
    Audio,
    Clipboard,
    Worker,
    Timeout,
    Stopped,
}

impl Refusal {
    fn code(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Clipboard => "clipboard",
            Self::Worker => "worker",
            Self::Timeout => "timeout",
            Self::Stopped => "stopped",
        }
    }
}

type Check = Result<(), Refusal>;
type Reply = SyncSender<Check>;

/// Audio can change while the STA processes a clipboard query, and vice
/// versa. Check both notification counters around the blocking reads.
pub(super) fn check_both(
    audio_quiet: impl Fn() -> bool,
    privacy_quiet: impl Fn() -> bool,
    audio_off: impl FnOnce() -> bool,
    privacy_off: impl FnOnce() -> bool,
) -> Check {
    let unchanged = || {
        if !audio_quiet() {
            Err(Refusal::Audio)
        } else if !privacy_quiet() {
            Err(Refusal::Clipboard)
        } else {
            Ok(())
        }
    };
    unchanged()?;
    if !audio_off() {
        return Err(Refusal::Audio);
    }
    unchanged()?;
    if !privacy_off() {
        return Err(Refusal::Clipboard);
    }
    unchanged()
}

pub(super) struct Watch {
    request: SyncSender<Reply>,
    checks: Cell<u64>,
    refusal: Cell<Option<Refusal>>,
    limit: u64,
}

pub(super) struct Monitor {
    requests: Receiver<Reply>,
    limit: u64,
}

pub(super) fn pair(exercise: Exercise) -> (Watch, Monitor) {
    let (request, requests) = mpsc::sync_channel(1);
    let limit = exercise.checks();
    (
        Watch {
            request,
            checks: Cell::new(0),
            refusal: Cell::new(None),
            limit,
        },
        Monitor { requests, limit },
    )
}

impl Monitor {
    /// The caller borrows its thread-affine subscriptions for this loop.
    /// Stop on the first failure or when the exercise drops its sender.
    pub(super) fn serve(self, mut recheck: impl FnMut() -> Check) {
        let deadline = Instant::now() + WATCH_LIMIT;
        for _ in 0..self.limit {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let Ok(reply) = self.requests.recv_timeout(left) else {
                break;
            };
            let result = recheck();
            if Instant::now() >= deadline || reply.try_send(result).is_err() || result.is_err() {
                break;
            }
        }
    }
}

impl Watch {
    fn query(&self, timeout: Duration) -> Check {
        // A late reply cannot satisfy any later request, even on timeout.
        let deadline = Instant::now() + timeout;
        let (send, receive) = mpsc::sync_channel(1);
        self.request.try_send(send).map_err(|_| Refusal::Stopped)?;
        let result = receive.recv_timeout(timeout).map_err(|e| match e {
            RecvTimeoutError::Disconnected => Refusal::Stopped,
            RecvTimeoutError::Timeout => Refusal::Timeout,
        })?;
        if Instant::now() >= deadline {
            return Err(Refusal::Timeout);
        }
        result
    }

    pub(super) fn confirm(&self, console: impl FnOnce() -> Result<()>) -> Result<()> {
        self.confirm_with(console, REPLY_LIMIT)
    }

    fn confirm_with(&self, console: impl FnOnce() -> Result<()>, timeout: Duration) -> Result<()> {
        ensure!(self.refusal.get().is_none(), "action watch retired");
        self.refusal.set(Some(Refusal::Worker));
        let checks = self.checks.get();
        ensure!(checks < self.limit, "action watch exhausted");
        console()?;
        if let Err(reason) = self.query(timeout) {
            self.refusal.set(Some(reason));
            anyhow::bail!("action watch lost");
        }
        self.checks.set(checks + 1);
        self.refusal.set(None);
        Ok(())
    }

    pub(super) fn finish(self) -> Value {
        json!({
            "version": 1, "mode": "audio_off", "checks": self.checks.get(),
            "refusal": self.refusal.get().map(Refusal::code), "isolation_verified": false
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{rc::Rc, thread};

    #[test]
    fn silent_playback_allows_settings_only_even_if_the_child_has_no_endpoints() {
        use super::super::{Action, ConnectionCheck, action};
        for mode in ["--automatic", "--prompt"] {
            for flag in [None, Some("--silent-audio"), Some("--inspect-muted")] {
                let mut args = vec!["observe".into(), mode.into(), "--link".into()];
                if let Some(flag) = flag {
                    args.push(flag.into());
                }
                let Action::Connect {
                    allow_prompt,
                    check: ConnectionCheck::Linked { audio },
                } = action(&args).unwrap()
                else {
                    panic!("expected a linked observation")
                };
                assert_eq!(allow_prompt, mode == "--prompt");
                let limit = confirmation_limit(audio.is_some());
                assert_eq!(limit, if flag.is_some() { 2 } else { 15 });
                for exercise in [Exercise::Input, Exercise::Pattern, Exercise::Paired] {
                    assert_eq!(
                        SETTINGS_CONFIRMATIONS + exercise.checks() <= limit,
                        flag.is_none()
                    );
                }
            }
        }
    }

    #[test]
    fn console_and_inventory_are_paired_once_per_checkpoint_on_distinct_threads() {
        for exercise in [Exercise::Input, Exercise::Pattern, Exercise::Paired] {
            let (watch, monitor) = pair(exercise);
            let inventory = thread::current().id();
            let actions = thread::spawn(move || {
                for _ in 0..exercise.checks() {
                    watch
                        .confirm(|| {
                            assert_ne!(thread::current().id(), inventory);
                            Ok(())
                        })
                        .unwrap();
                }
                watch.finish()
            });
            // Model resources that cannot move to the action thread.
            let reads = Rc::new(Cell::new(0));
            monitor.serve(|| {
                assert_eq!(thread::current().id(), inventory);
                reads.set(reads.get() + 1);
                Ok(())
            });
            assert_eq!(reads.get(), exercise.checks());
            assert_eq!(
                actions.join().unwrap(),
                json!({
                    "version":1, "mode":"audio_off", "checks":exercise.checks(),
                    "refusal":null, "isolation_verified":false
                })
            );
        }
    }

    #[test]
    fn notifications_during_the_other_read_retire_both_observations() {
        for audio_changed in [false, true] {
            let (watch, monitor) = pair(Exercise::Input);
            let observer = thread::spawn(move || {
                let mut n = 0;
                monitor.serve(|| {
                    n += 1;
                    if n < 4 {
                        return Ok(());
                    }
                    let audio = Cell::new(true);
                    let privacy = Cell::new(true);
                    check_both(
                        || audio.get(),
                        || privacy.get(),
                        || {
                            privacy.set(audio_changed);
                            true
                        },
                        || {
                            assert!(audio_changed, "read continued after notification");
                            audio.set(false);
                            true
                        },
                    )
                });
                n
            });
            for _ in 0..3 {
                watch.confirm(|| Ok(())).unwrap();
            }
            assert!(watch.confirm(|| Ok(())).is_err());
            assert!(watch.confirm(|| panic!("retried confirmation")).is_err());
            let report = watch.finish();
            assert_eq!(report["checks"], 3);
            assert_eq!(
                report["refusal"],
                if audio_changed { "audio" } else { "clipboard" }
            );
            assert_eq!(observer.join().unwrap(), 4);
        }
    }

    #[test]
    fn full_rechecks_and_notifications_are_both_required() {
        for fail in 0..4 {
            let check = check_both(
                || fail != 0,
                || fail != 1,
                || {
                    assert!(fail >= 2);
                    fail != 2
                },
                || {
                    assert_eq!(fail, 3);
                    false
                },
            );
            assert_eq!(
                check.err().unwrap().code(),
                if fail % 2 == 0 { "audio" } else { "clipboard" }
            );
        }
    }

    #[test]
    fn stopped_monitor_bad_console_and_late_reply_cannot_revive_a_watch() {
        let (watch, monitor) = pair(Exercise::Pattern);
        drop(monitor);
        assert!(watch.confirm(|| Ok(())).is_err());
        assert_eq!(watch.finish()["refusal"], "stopped");

        let (watch, monitor) = pair(Exercise::Pattern);
        assert!(watch.confirm(|| anyhow::bail!("private marker")).is_err());
        assert!(watch.confirm(|| panic!("console failure retried")).is_err());
        let report = watch.finish();
        assert_eq!(report["refusal"], "worker");
        assert!(!report.to_string().contains("private marker"));
        monitor.serve(|| panic!("queried after console refusal"));

        let (watch, monitor) = pair(Exercise::Pattern);
        assert!(watch.confirm_with(|| Ok(()), Duration::ZERO).is_err());
        let late = monitor.requests.try_recv().unwrap();
        assert!(late.try_send(Ok(())).is_err());
        assert!(watch.confirm(|| panic!("resumed after timeout")).is_err());
        let report = watch.finish();
        assert_eq!(report["checks"], 0);
        assert_eq!(report["refusal"], "timeout");
    }

    #[test]
    fn extra_confirmation_invalidates_even_a_complete_report() {
        let (watch, monitor) = pair(Exercise::Pattern);
        let observer = thread::spawn(move || monitor.serve(|| Ok(())));
        for _ in 0..PATTERN_CONFIRMATIONS {
            watch.confirm(|| Ok(())).unwrap();
        }
        assert!(watch.confirm(|| panic!("too many confirmations")).is_err());
        assert_eq!(watch.finish()["refusal"], "worker");
        observer.join().unwrap();
    }
}
