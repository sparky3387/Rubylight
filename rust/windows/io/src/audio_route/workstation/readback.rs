//! Check the exact original Windows playback inventory off the control pipe.
//! A stalled scan cannot extend the previous observation. Endpoint and volume
//! notifications invalidate the shared watch independently of this thread.
use super::{ComGuard, PinCore, PinRefusal, read_snapshot, stable_snapshot};
use anyhow::{Result, ensure};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicU64, Ordering},
    mpsc::{self, RecvTimeoutError},
};
use std::time::{Duration, Instant};

const READBACK_AGE: Duration = Duration::from_millis(100);
const RESCAN_DELAY: Duration = Duration::from_millis(30);
const WAIT_LIMIT: Duration = Duration::from_millis(250);

pub(super) struct Monitor {
    progress: Arc<Progress>,
    // Disconnect before dropping the handle. A stuck OS call must not hold
    // up session teardown. The scanner owns no endpoint or connection.
    _lifetime: mpsc::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

struct Progress {
    events: Arc<AtomicU64>,
    latest: Mutex<Option<Instant>>,
    changed: Condvar,
}

impl Progress {
    fn record(&self, now: Instant) -> Result<()> {
        let mut latest = self.latest.lock().map_err(|_| PinRefusal::Watch)?;
        ensure!(
            self.events.load(Ordering::SeqCst) == 0,
            PinRefusal::Notification
        );
        *latest = Some(now);
        self.changed.notify_all();
        Ok(())
    }

    fn retire(&self) {
        self.events.store(1, Ordering::SeqCst);
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.changed.notify_all();
    }

    fn fresh(&self, now: impl Fn() -> Instant, wait: Duration) -> Result<()> {
        let latest = self.latest.lock().map_err(|_| PinRefusal::Watch)?;
        let current = |at: Option<Instant>| {
            at.and_then(|at| now().checked_duration_since(at))
                .is_some_and(|age| age < READBACK_AGE)
        };
        let (latest, _) = self
            .changed
            .wait_timeout_while(latest, wait, |last| {
                self.events.load(Ordering::SeqCst) == 0 && !current(*last)
            })
            .map_err(|_| PinRefusal::Watch)?;
        ensure!(
            current(*latest) && self.events.load(Ordering::SeqCst) == 0,
            PinRefusal::Watch
        );
        Ok(())
    }
}

struct Retire(Arc<Progress>);

impl Drop for Retire {
    fn drop(&mut self) {
        self.0.retire();
    }
}

impl Monitor {
    pub(super) fn start(mut original: PinCore, events: Arc<AtomicU64>) -> Result<Self> {
        let progress = Arc::new(Progress {
            events,
            latest: Mutex::new(None),
            changed: Condvar::new(),
        });
        let (lifetime, stop) = mpsc::channel();
        let running = progress.clone();
        let thread = std::thread::Builder::new()
            .name("work-playback-check".into())
            .spawn(move || {
                let retire = Retire(running);
                let state = &retire.0;
                let mut scan = || -> Result<()> {
                    // This apartment gets a data-only copy of the original
                    // pin. Never move a COM interface across apartments.
                    let _com = ComGuard::new()?;
                    loop {
                        let started = Instant::now();
                        let snapshot =
                            stable_snapshot(&state.events, original.events, read_snapshot)?;
                        original.verify(&snapshot, state.events.load(Ordering::SeqCst))?;
                        state.record(started)?;
                        if !matches!(
                            stop.recv_timeout(RESCAN_DELAY),
                            Err(RecvTimeoutError::Timeout)
                        ) {
                            break;
                        }
                    }
                    Ok(())
                };
                if scan().is_err() {
                    tracing::warn!("Work playback inventory retired");
                }
            })?;
        let monitor = Self {
            progress,
            _lifetime: lifetime,
            thread,
        };
        monitor.check()?;
        Ok(monitor)
    }

    pub(super) fn check(&self) -> Result<()> {
        let result = self.progress.fresh(Instant::now, WAIT_LIMIT);
        if result.is_err() || self.thread.is_finished() {
            self.progress.retire();
            return Err(PinRefusal::Watch.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending() -> Arc<Progress> {
        Arc::new(Progress {
            events: Arc::new(AtomicU64::new(0)),
            latest: Mutex::new(None),
            changed: Condvar::new(),
        })
    }

    #[test]
    fn only_a_new_scan_can_renew_a_playback_inventory() {
        let p = pending();
        let now = Instant::now();
        assert!(p.fresh(|| now, Duration::ZERO).is_err());
        p.record(now).unwrap();
        for n in [0, 40, 99] {
            p.fresh(|| now + Duration::from_millis(n), Duration::ZERO)
                .unwrap();
        }
        assert!(p.fresh(|| now + READBACK_AGE, Duration::ZERO).is_err());
        p.record(now + READBACK_AGE).unwrap();
        p.fresh(|| now + READBACK_AGE, Duration::ZERO).unwrap();
        p.events.store(1, Ordering::SeqCst);
        assert!(p.fresh(|| now + READBACK_AGE, Duration::ZERO).is_err());
        assert!(p.record(Instant::now()).is_err());
    }

    #[test]
    fn exiting_scanner_permanently_retires_even_fresh_playback() {
        let p = pending();
        let now = Instant::now();
        p.record(now).unwrap();
        drop(Retire(p.clone()));
        assert!(p.fresh(|| now, Duration::ZERO).is_err());
        assert!(p.record(now).is_err());
    }
}
