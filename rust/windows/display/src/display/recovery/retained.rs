//! Long-lived retained virtual display lease and background heartbeat worker.

use super::super::*;
use super::Guard;

/// A monitor lease outlives a streaming session. The feeder owns only the guard,
/// so dropping the final lease stops it before removing VDD.
pub struct Retained {
    pub output: String,
    pub mode: (u32, u32, u32, bool),
    guard: std::sync::Arc<std::sync::Mutex<Option<Guard>>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    active: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Retained {
    pub fn stream_started(&self) {
        self.active
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
    }
    pub fn stream_stopped(&self) {
        self.active
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
    pub fn capture_target(&self) -> (String, u64) {
        crate::lock_unpoisoned(&self.guard).as_ref().map_or_else(
            || (self.output.clone(), 0),
            |guard| (guard.output.clone(), guard.generation),
        )
    }
    pub fn current_output(&self) -> String {
        crate::lock_unpoisoned(&self.guard)
            .as_ref()
            .map_or_else(|| self.output.clone(), |g| g.output.clone())
    }
    /// Whether `monitor` is the active display owned by this retained virtual
    /// display lease, verified via the underlying driver-backed
    /// `VirtualDisplay::owns_monitor` route and device-path check at the
    /// guard's current output name and generation (with no pending recovery
    /// restore). Returns `false` for inert/released leases and for any other
    /// monitor, including another Rubylight virtual display reassigned the
    /// same OS display name.
    pub fn owns_monitor(&self, monitor: &Monitor) -> bool {
        crate::lock_unpoisoned(&self.guard)
            .as_ref()
            .is_some_and(|guard| {
                guard
                    .virtual_warm_state(std::slice::from_ref(monitor))
                    .is_some()
            })
    }
    /// A lease with no display behind it, for the host's tests: it holds
    /// no guard or worker, so dropping it touches nothing.
    #[doc(hidden)]
    pub fn inert(output: &str) -> Self {
        Self {
            output: output.to_owned(),
            mode: (0, 0, 0, false),
            guard: Default::default(),
            stop: Default::default(),
            active: Default::default(),
            worker: None,
        }
    }
    pub fn create(id: &str, width: u32, height: u32, fps: u32, hdr: bool) -> Result<Self> {
        Self::create_rate(
            id,
            width,
            height,
            butterpollo_media_policy::framegen::Rate(
                fps.checked_mul(1000).context("refresh overflow")?,
            ),
            hdr,
        )
    }
    pub fn create_rate(
        id: &str,
        width: u32,
        height: u32,
        rate: butterpollo_media_policy::framegen::Rate,
        hdr: bool,
    ) -> Result<Self> {
        Self::create_options(
            id,
            width,
            height,
            rate,
            hdr,
            &VirtualOptions::default(),
            None,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub fn create_options(
        id: &str,
        width: u32,
        height: u32,
        rate: butterpollo_media_policy::framegen::Rate,
        hdr: bool,
        options: &VirtualOptions,
        on_recovery: Option<Box<dyn Fn() -> Result<()> + Send>>,
    ) -> Result<Self> {
        let guard = Guard::new_virtual_options(
            "",
            true,
            id,
            width,
            height,
            rate,
            Some(hdr),
            None,
            None,
            options,
        )?;
        let output = guard.output.clone();
        let guard = std::sync::Arc::new(std::sync::Mutex::new(Some(guard)));
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let worker_guard = guard.clone();
        let worker_stop = stop.clone();
        let worker_active = active.clone();
        let worker = std::thread::Builder::new()
            .name("monitor-lease".into())
            .spawn(move || {
                let mut pending = false;
                let mut retry_at = Instant::now();
                let mut heartbeat =
                    butterpollo_media_policy::display_policy::HeartbeatThrottle::default();
                while !worker_stop.load(std::sync::atomic::Ordering::Acquire) {
                    // Windows refuses display configuration from the normal
                    // desktop while it is locked.
                    crate::desktop::keep_on_input_desktop();
                    let (result, restoring) = {
                        let mut guard = crate::lock_unpoisoned(&worker_guard);
                        let result = guard.as_mut().map(Guard::feed).transpose();
                        let restoring = guard.as_ref().is_some_and(|guard| guard.restore_pending);
                        (result, restoring)
                    };
                    let retry_feed = restoring || result.is_err();
                    match result {
                        Ok(Some(true)) => {
                            let _ = heartbeat.note_ok();
                            pending = true;
                            retry_at = Instant::now();
                        }
                        Err(e) => {
                            if heartbeat.note_error(&e.to_string()) {
                                tracing::warn!(error=%e,"retained monitor lease heartbeat failed");
                            }
                        }
                        _ => {
                            let _ = heartbeat.note_ok();
                        }
                    }
                    if pending && Instant::now() >= retry_at {
                        retry_at = Instant::now() + Duration::from_secs(1);
                        match on_recovery.as_ref().map(|callback| callback()).transpose() {
                            Ok(applied) => {
                                pending = false;
                                // Applying the layout can recall a saved mode.
                                if applied.is_some()
                                    && let Some(guard) =
                                        crate::lock_unpoisoned(&worker_guard).as_ref()
                                {
                                    guard.apply_virtual_mode("after layout recovery");
                                }
                            }
                            Err(error) => {
                                tracing::warn!(%error, "retained monitor layout recovery failed")
                            }
                        }
                    }
                    let base = lease_wait(
                        retry_feed,
                        pending,
                        Instant::now(),
                        retry_at,
                        worker_active.load(std::sync::atomic::Ordering::Acquire) != 0,
                    );
                    std::thread::park_timeout(heartbeat.next_tick(base, Duration::from_secs(1)));
                }
            })?;
        Ok(Self {
            output,
            mode: (width, height, rate.0, hdr),
            guard,
            stop,
            active,
            worker: Some(worker),
        })
    }
}
impl Drop for Retained {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !worker.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if !worker.is_finished() {
                // The worker owns the guard until the driver returns. Taking
                // its lock here would turn a bounded join into another hang.
                tracing::error!(
                    "display teardown did not return within five seconds; retaining its lease in the driver worker"
                );
                return;
            }
            let _ = worker.join();
        }
        crate::lock_unpoisoned(&self.guard).take();
    }
}

fn lease_wait(
    retry_feed: bool,
    pending: bool,
    now: Instant,
    retry_at: Instant,
    active: bool,
) -> Duration {
    if retry_feed || (pending && now >= retry_at) {
        return Duration::from_millis(25);
    }
    let cadence = Duration::from_millis(if active { 100 } else { 250 });
    if pending {
        cadence.min(retry_at.saturating_duration_since(now))
    } else {
        cadence
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_wait_respects_recovery_backoff_until_retry_at() {
        let now = Instant::now();
        let later = now + Duration::from_secs(1);

        // During 1 s recovery backoff, idle/active cadence replaces 40 Hz polling.
        assert_eq!(
            lease_wait(false, true, now, later, false),
            Duration::from_millis(250)
        );
        assert_eq!(
            lease_wait(false, true, now, later, true),
            Duration::from_millis(100)
        );
        // When remaining backoff is shorter than cadence, wake exactly at `retry_at`.
        assert_eq!(
            lease_wait(false, true, now, now + Duration::from_millis(40), false),
            Duration::from_millis(40)
        );
        // Due retry or failed feed keeps the fast 25 ms retry interval.
        assert_eq!(
            lease_wait(false, true, later, later, false),
            Duration::from_millis(25)
        );
        assert_eq!(
            lease_wait(true, true, now, later, false),
            Duration::from_millis(25)
        );
    }

    #[test]
    fn inert_retained_lease_never_claims_monitor_ownership() {
        let retained = Retained::inert(r"\\.\DISPLAY9");
        let mut rby_monitor = monitor("{rby-other}", 1, false);
        rby_monitor.display_name = r"\\.\DISPLAY9".into();
        rby_monitor.monitor_device_path =
            r"\\?\DISPLAY#RBY0001#1&28a6823a&0&UID258#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"
                .into();
        assert!(rby_monitor.is_rubylight());
        assert!(
            !retained.owns_monitor(&rby_monitor),
            "inert retained lease without a live driver-backed VirtualDisplay must fail closed"
        );
    }
}
