//! In-process GUI wake-relay worker (`settings.wake_relay`) in `hosts/wake_relay_worker.rs`.
//! Coordinates access to `wake-relay.json` via `wake-relay.lock`, pauses while streaming
//! (`self.streaming.is_some()`), and stops cleanly on toggle-off, Leave, or app exit.

mod shared;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use nightjar_core::http::ClientIdentity;
use nightjar_core::wake_relay::driver::{
    self, Ask, Driver, Nat, Outcome, RelayStatus, Status, UdpLan, WakeRelayPeer,
};
use nightjar_core::wake_relay::saved;
use nightjar_desktop_config::config::HostRecord;
use nightjar_desktop_config::hosts_types::Waker;
use nightjar_desktop_config::strings::{tr, trf};
use nightjar_desktop_ui::ui::WakeRelayView;

pub(crate) use shared::{
    LeaveReport, LeaveStep, RelayProcessLock, ask, display_name, interfaces, leave_saved, paired,
    paired_in, try_acquire_process_lock,
};
#[cfg(test)]
pub(crate) use shared::{interface_of, left_already, on_this_network};

const POLL_TICK: Duration = Duration::from_millis(500);
const CONFLICT_RETRY: Duration = Duration::from_secs(2);
const HOSTS_REFRESH: Duration = Duration::from_secs(15);

fn has_saved_assignments(dir: &Path) -> bool {
    saved::load(dir).is_ok_and(|s| {
        s.hosts
            .iter()
            .any(|h| h.assignment.is_some() || h.refused.is_some())
    })
}

fn wake_summary(status: Status) -> &'static str {
    match status {
        Status::PacketSent => tr("magic packets sent"),
        Status::WaitingForBoot => tr("waiting for the PC"),
        Status::HostAwake => tr("awake"),
        Status::TimedOut => tr("no answer in time"),
        Status::RateLimited => tr("rate limited"),
        Status::RejectedAuth => tr("rejected authorization"),
        Status::RejectedReplay => tr("rejected clock or replay"),
        Status::TargetNotOnLan => tr("not on this network"),
    }
}

trait RelayPeerHandle: Send {
    fn set_enrollments(&self, enrollments: Vec<nightjar_core::wake_relay::driver::Enrollment>);
    fn status(&self) -> RelayStatus;
    fn stop(&self);
}

impl RelayPeerHandle for WakeRelayPeer {
    fn set_enrollments(&self, enrollments: Vec<nightjar_core::wake_relay::driver::Enrollment>) {
        WakeRelayPeer::set_enrollments(self, enrollments);
    }
    fn status(&self) -> RelayStatus {
        WakeRelayPeer::status(self)
    }
    fn stop(&self) {
        WakeRelayPeer::stop(self);
    }
}

trait WorkerBackend: Send + Sync + 'static {
    fn try_lock(&self, dir: &Path) -> io::Result<Option<RelayProcessLock>>;
    fn has_lan(&self) -> bool;
    fn start_peer(&self) -> io::Result<Box<dyn RelayPeerHandle>>;
    fn load_saved(&self, dir: &Path) -> io::Result<saved::Saved>;
    fn save_saved(&self, dir: &Path, saved: &saved::Saved) -> io::Result<()>;
    fn paired_hosts(&self, dir: &Path, read_only: bool) -> Vec<HostRecord>;
    fn ask_host(&self, identity: &Arc<ClientIdentity>, record: &HostRecord, asking: Ask)
    -> Outcome;
    fn leave_hosts(
        &self,
        saved: &saved::Saved,
        identity: &Arc<ClientIdentity>,
        dir: &Path,
        read_only: bool,
    ) -> LeaveReport;
}

struct LiveBackend;

impl WorkerBackend for LiveBackend {
    fn try_lock(&self, dir: &Path) -> io::Result<Option<RelayProcessLock>> {
        try_acquire_process_lock(dir)
    }
    fn has_lan(&self) -> bool {
        !interfaces().is_empty()
    }
    fn start_peer(&self) -> io::Result<Box<dyn RelayPeerHandle>> {
        WakeRelayPeer::start(driver::relay_config(), Arc::new(UdpLan::new(interfaces)))
            .map(|peer| Box::new(peer) as Box<dyn RelayPeerHandle>)
    }
    fn load_saved(&self, dir: &Path) -> io::Result<saved::Saved> {
        saved::load(dir)
    }
    fn save_saved(&self, dir: &Path, saved: &saved::Saved) -> io::Result<()> {
        saved::save(dir, saved)
    }
    fn paired_hosts(&self, dir: &Path, read_only: bool) -> Vec<HostRecord> {
        paired_in(dir, read_only)
    }
    fn ask_host(
        &self,
        identity: &Arc<ClientIdentity>,
        record: &HostRecord,
        asking: Ask,
    ) -> Outcome {
        ask(identity, record, asking, None)
    }
    fn leave_hosts(
        &self,
        saved: &saved::Saved,
        identity: &Arc<ClientIdentity>,
        dir: &Path,
        read_only: bool,
    ) -> LeaveReport {
        leave_saved(saved, identity, dir, read_only)
    }
}

#[derive(Default)]
struct SharedState {
    enabled: bool,
    streaming: bool,
    shutdown: bool,
    worker_done: bool,
    identity: Option<Arc<ClientIdentity>>,
    reenroll_seq: u64,
    seen_reenroll: u64,
    leave_seq: u64,
    seen_leave: u64,
    status: WakeRelayView,
    leave_done: Option<Result<(), String>>,
}

/// Manages the background GUI wake relay thread when `settings.wake_relay` is on.
pub struct WakeRelayController {
    store_dir: PathBuf,
    read_only: bool,
    waker: Waker,
    shared: Arc<Mutex<SharedState>>,
    wake: Arc<(Mutex<()>, Condvar)>,
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    backend: Arc<dyn WorkerBackend>,
}

impl WakeRelayController {
    pub fn new(store_dir: PathBuf, read_only: bool, waker: Waker) -> Self {
        Self::with_backend(store_dir, read_only, waker, Arc::new(LiveBackend))
    }

    fn with_backend(
        store_dir: PathBuf,
        read_only: bool,
        waker: Waker,
        backend: Arc<dyn WorkerBackend>,
    ) -> Self {
        let has_saved = has_saved_assignments(&store_dir);
        Self {
            store_dir,
            read_only,
            waker,
            shared: Arc::new(Mutex::new(SharedState {
                status: WakeRelayView {
                    has_saved,
                    ..WakeRelayView::default()
                },
                ..SharedState::default()
            })),
            wake: Arc::new((Mutex::new(()), Condvar::new())),
            stop_flag: Arc::new(AtomicBool::new(false)),
            worker: None,
            backend,
        }
    }

    /// Synchronizes desired enabled/streaming/identity state and manages worker lifecycle.
    pub fn sync(&mut self, enabled: bool, streaming: bool, identity: Option<Arc<ClientIdentity>>) {
        let (should_run, worker_done, notify) = {
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            let leave_pending = st.leave_seq > st.seen_leave || st.status.busy;
            let effective_enabled = enabled && !leave_pending;
            let was_active = st.enabled
                || st.status.running
                || st.status.paused_for_stream
                || st.status.conflict;
            let changed = st.enabled != effective_enabled
                || st.streaming != streaming
                || st.identity.is_some() != identity.is_some();
            st.enabled = effective_enabled;
            st.streaming = streaming;
            st.identity = identity;
            let should_run = !st.shutdown && (st.enabled || leave_pending);
            if !st.enabled && !leave_pending && was_active {
                st.status.running = false;
                st.status.paused_for_stream = false;
                st.status.conflict = false;
                st.status.error = None;
            }
            (should_run, st.worker_done, changed)
        };
        if notify {
            self.notify_worker();
        }
        if should_run && (worker_done || self.worker.as_ref().is_none_or(JoinHandle::is_finished)) {
            if let Some(old) = self.worker.take() {
                let _ = old.join();
            }
            self.spawn_worker();
        }
    }

    pub fn reenroll(&mut self) {
        {
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            st.reenroll_seq += 1;
        }
        self.notify_worker();
    }

    pub fn request_leave(&mut self, identity: Option<Arc<ClientIdentity>>) {
        let worker_done = {
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            st.leave_seq += 1;
            st.status.busy = true;
            st.enabled = false;
            if let Some(id) = identity {
                st.identity = Some(id);
            }
            st.worker_done
        };
        self.notify_worker();
        if worker_done || self.worker.as_ref().is_none_or(JoinHandle::is_finished) {
            if let Some(old) = self.worker.take() {
                let _ = old.join();
            }
            self.spawn_worker();
        }
    }

    pub fn take_leave_finished(&mut self) -> Option<Result<(), String>> {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .leave_done
            .take()
    }

    pub fn status(&self) -> WakeRelayView {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status
            .clone()
    }

    pub fn stop_and_join(&mut self) {
        {
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            st.shutdown = true;
            st.enabled = false;
        }
        self.stop_flag.store(true, Ordering::Release);
        self.notify_worker();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }

    fn notify_worker(&self) {
        let (lock, cvar) = &*self.wake;
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        cvar.notify_all();
    }

    fn spawn_worker(&mut self) {
        self.stop_flag.store(false, Ordering::Release);
        {
            let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            st.worker_done = false;
        }
        let shared = self.shared.clone();
        let wake = self.wake.clone();
        let dir = self.store_dir.clone();
        let read_only = self.read_only;
        let waker = self.waker.clone();
        let backend = self.backend.clone();
        let stop_flag = self.stop_flag.clone();
        match std::thread::Builder::new()
            .name("wake-relay-gui".into())
            .spawn(move || {
                run_worker_loop(
                    &dir, read_only, &shared, &wake, &waker, &*backend, &stop_flag,
                );
            }) {
            Ok(handle) => self.worker = Some(handle),
            Err(e) => {
                let mut st = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                st.status.error = Some(e.to_string());
                st.status.busy = false;
                (self.waker)();
            }
        }
    }
}

impl Drop for WakeRelayController {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

struct ActiveRelay {
    driver: Driver,
    peer: Option<Box<dyn RelayPeerHandle>>,
    _lock: RelayProcessLock,
    last_hosts_sync: Option<Instant>,
}

fn update_view(shared: &Mutex<SharedState>, waker: &Waker, next: WakeRelayView) {
    let changed = {
        let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
        let differs = st.status != next;
        st.status = next;
        differs
    };
    if changed {
        (waker)();
    }
}

fn wait_for(wake: &(Mutex<()>, Condvar), duration: Duration) {
    let (lock, cvar) = wake;
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let _ = cvar.wait_timeout(guard, duration);
}

fn driver_has_saved(driver: &Driver) -> bool {
    driver
        .hosts()
        .iter()
        .any(|h| h.devices.is_some() || h.refused.is_some() || h.off.is_some())
}

fn build_active_view(
    driver: &Driver,
    peer_status: &RelayStatus,
    paused_for_stream: bool,
) -> WakeRelayView {
    let views = driver.hosts();
    let refused = views.iter().filter(|h| h.refused.is_some()).count();
    let has_saved = views
        .iter()
        .any(|h| h.devices.is_some() || h.refused.is_some() || h.off.is_some());
    let error = peer_status
        .stun_error
        .as_ref()
        .or(peer_status.dht_error.as_ref())
        .cloned();
    let last_wake = peer_status
        .last_wake
        .as_ref()
        .map(|(pc, _, status)| format!("{pc}: {}", wake_summary(*status)));
    WakeRelayView {
        running: true,
        paused_for_stream,
        conflict: false,
        targets: peer_status.targets,
        devices: peer_status.devices,
        refused,
        last_wake,
        symmetric_nat: peer_status.nat == Nat::Symmetric,
        error,
        has_saved,
        busy: false,
    }
}

/// Blocks while streaming is active until `sync` clears streaming, disables/shuts down the worker,
/// or requests Leave. Acquires `wake.0` before checking `shared` so transitions never miss a wake.
fn wait_streaming_wake(
    wake: &(Mutex<()>, Condvar),
    shared: &Mutex<SharedState>,
    stop_flag: &AtomicBool,
) {
    let (lock, cvar) = wake;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if stop_flag.load(Ordering::Acquire) {
            return;
        }
        {
            let st = shared.lock().unwrap_or_else(|e| e.into_inner());
            if !st.streaming || !st.enabled || st.shutdown || st.leave_seq > st.seen_leave {
                return;
            }
        }
        guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
    }
}

fn run_worker_loop(
    dir: &Path,
    read_only: bool,
    shared: &Mutex<SharedState>,
    wake: &(Mutex<()>, Condvar),
    waker: &Waker,
    backend: &dyn WorkerBackend,
    stop_flag: &AtomicBool,
) {
    let mut active: Option<ActiveRelay> = None;
    let mut last_peer_status = RelayStatus::default();
    loop {
        let (
            enabled,
            streaming,
            shutdown,
            identity,
            reenroll_seq,
            seen_reenroll,
            leave_seq,
            seen_leave,
        ) = {
            let st = shared.lock().unwrap_or_else(|e| e.into_inner());
            (
                st.enabled,
                st.streaming,
                st.shutdown,
                st.identity.clone(),
                st.reenroll_seq,
                st.seen_reenroll,
                st.leave_seq,
                st.seen_leave,
            )
        };
        if shutdown || stop_flag.load(Ordering::Acquire) {
            break;
        }
        if leave_seq > seen_leave {
            if let Some(mut running) = active.take() {
                if let Some(peer) = running.peer.take() {
                    peer.stop();
                }
                if running.driver.take_changed() {
                    let _ = backend.save_saved(dir, &running.driver.saved());
                }
            }
            let outcome = perform_leave(dir, read_only, identity.as_ref(), backend);
            let has_saved = has_saved_assignments(dir);
            {
                let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                st.seen_leave = leave_seq;
                st.enabled = false;
                st.worker_done = true;
                st.leave_done = Some(outcome.clone());
                st.status = WakeRelayView {
                    has_saved,
                    error: outcome.err(),
                    ..WakeRelayView::default()
                };
            }
            (waker)();
            return;
        }
        if !enabled {
            if let Some(mut relay) = active.take() {
                if let Some(peer) = relay.peer.take() {
                    peer.stop();
                }
                if relay.driver.take_changed() {
                    let _ = backend.save_saved(dir, &relay.driver.saved());
                }
            }
            let has_saved = has_saved_assignments(dir);
            let notify_exit = {
                let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
                if !st.shutdown
                    && !stop_flag.load(Ordering::Acquire)
                    && (st.leave_seq > st.seen_leave || st.enabled)
                {
                    continue;
                }
                st.worker_done = true;
                let leave_pending = st.leave_seq > st.seen_leave;
                let final_view = WakeRelayView {
                    has_saved,
                    busy: leave_pending,
                    ..WakeRelayView::default()
                };
                let changed = st.status != final_view;
                st.status = final_view;
                changed
            };
            if notify_exit {
                (waker)();
            }
            return;
        }
        if reenroll_seq > seen_reenroll && !streaming {
            if let Some(mut old) = active.take() {
                if let Some(peer) = old.peer.take() {
                    peer.stop();
                }
                if old.driver.take_changed() {
                    let _ = backend.save_saved(dir, &old.driver.saved());
                }
            }
            if !start_active(dir, backend, true, &mut active, shared, waker) {
                wait_for(wake, CONFLICT_RETRY);
                continue;
            }
            let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
            st.seen_reenroll = reenroll_seq;
        }
        if active.is_none() && streaming {
            wait_streaming_wake(wake, shared, stop_flag);
            continue;
        }
        if active.is_none()
            && !streaming
            && !start_active(dir, backend, false, &mut active, shared, waker)
        {
            wait_for(wake, CONFLICT_RETRY);
            continue;
        }
        if let Some(relay) = active.as_mut() {
            if streaming {
                if let Some(peer) = relay.peer.take() {
                    last_peer_status = peer.status();
                    peer.stop();
                }
                let next = build_active_view(&relay.driver, &last_peer_status, true);
                update_view(shared, waker, next);
                wait_streaming_wake(wake, shared, stop_flag);
                continue;
            }
            if relay.peer.is_none() {
                if !backend.has_lan() {
                    let next = WakeRelayView {
                        running: false,
                        error: Some(
                            tr("This computer has no active IPv4 network for magic packets.")
                                .to_owned(),
                        ),
                        has_saved: driver_has_saved(&relay.driver),
                        ..WakeRelayView::default()
                    };
                    update_view(shared, waker, next);
                    wait_for(wake, CONFLICT_RETRY);
                    continue;
                }
                match backend.start_peer() {
                    Ok(peer) => {
                        peer.set_enrollments(relay.driver.enrollments());
                        relay.peer = Some(peer);
                    }
                    Err(e) => {
                        let next = WakeRelayView {
                            running: false,
                            error: Some(trf("Could not start wake relay socket: {}", &[&e])),
                            has_saved: driver_has_saved(&relay.driver),
                            ..WakeRelayView::default()
                        };
                        update_view(shared, waker, next);
                        wait_for(wake, CONFLICT_RETRY);
                        continue;
                    }
                }
            }
            if let Some(identity) = identity.as_ref() {
                let hosts_due = relay
                    .last_hosts_sync
                    .is_none_or(|synced| synced.elapsed() >= HOSTS_REFRESH);
                let ask_due = !relay.driver.due(driver::unix_now()).is_empty();
                if hosts_due || ask_due {
                    let records = backend.paired_hosts(dir, read_only);
                    let listed: Vec<(String, String)> = records
                        .iter()
                        .map(|r| (r.unique_id.clone(), display_name(r)))
                        .collect();
                    let _ = relay.driver.set_hosts(&listed);
                    relay.last_hosts_sync = Some(Instant::now());
                    for (id, asking) in relay.driver.due(driver::unix_now()) {
                        let st = shared.lock().unwrap_or_else(|e| e.into_inner());
                        if !st.enabled
                            || st.streaming
                            || st.shutdown
                            || st.leave_seq > st.seen_leave
                        {
                            break;
                        }
                        drop(st);
                        let Some(record) = records.iter().find(|r| r.unique_id == id) else {
                            continue;
                        };
                        let outcome = backend.ask_host(identity, record, asking);
                        let _ = relay.driver.on_result(&id, outcome, driver::unix_now());
                    }
                }
            }
            if relay.driver.take_changed() {
                if let Some(peer) = relay.peer.as_ref() {
                    peer.set_enrollments(relay.driver.enrollments());
                }
                if let Err(e) = backend.save_saved(dir, &relay.driver.saved()) {
                    eprintln!(
                        "nightjar: wake-relay: {} cannot be saved: {e}",
                        saved::FILE_NAME
                    );
                }
            }
            if let Some(peer) = relay.peer.as_ref() {
                last_peer_status = peer.status();
            }
            let next = build_active_view(&relay.driver, &last_peer_status, false);
            update_view(shared, waker, next);
        }
        wait_for(wake, POLL_TICK);
    }
    if let Some(mut relay) = active.take() {
        if let Some(peer) = relay.peer.take() {
            peer.stop();
        }
        if relay.driver.take_changed() {
            let _ = backend.save_saved(dir, &relay.driver.saved());
        }
    }
    let has_saved = has_saved_assignments(dir);
    let notify_exit = {
        let mut st = shared.lock().unwrap_or_else(|e| e.into_inner());
        st.worker_done = true;
        let final_view = WakeRelayView {
            has_saved,
            busy: st.leave_seq > st.seen_leave,
            ..WakeRelayView::default()
        };
        let changed = st.status != final_view;
        st.status = final_view;
        changed
    };
    if notify_exit {
        (waker)();
    }
}

fn start_active(
    dir: &Path,
    backend: &dyn WorkerBackend,
    enroll_again: bool,
    active: &mut Option<ActiveRelay>,
    shared: &Mutex<SharedState>,
    waker: &Waker,
) -> bool {
    let lock = match backend.try_lock(dir) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            update_view(
                shared,
                waker,
                WakeRelayView {
                    conflict: true,
                    has_saved: has_saved_assignments(dir),
                    ..WakeRelayView::default()
                },
            );
            return false;
        }
        Err(e) => {
            update_view(
                shared,
                waker,
                WakeRelayView {
                    error: Some(e.to_string()),
                    has_saved: has_saved_assignments(dir),
                    ..WakeRelayView::default()
                },
            );
            return false;
        }
    };
    let saved = match backend.load_saved(dir) {
        Ok(saved) => saved,
        Err(e) => {
            update_view(
                shared,
                waker,
                WakeRelayView {
                    error: Some(e.to_string()),
                    has_saved: true,
                    ..WakeRelayView::default()
                },
            );
            return false;
        }
    };
    let driver = Driver::new(saved, enroll_again);
    *active = Some(ActiveRelay {
        driver,
        peer: None,
        _lock: lock,
        last_hosts_sync: None,
    });
    true
}

fn perform_leave(
    dir: &Path,
    read_only: bool,
    identity: Option<&Arc<ClientIdentity>>,
    backend: &dyn WorkerBackend,
) -> Result<(), String> {
    let _lock = match backend.try_lock(dir) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            return Err(tr(
                "Another Nightjar wake relay is running. Stop nightjar wake-relay first.",
            )
            .to_owned());
        }
        Err(e) => return Err(e.to_string()),
    };
    let saved = backend.load_saved(dir).map_err(|e| e.to_string())?;
    let Some(identity) = identity else {
        let _ = saved::remove(dir);
        return Ok(());
    };
    let report = backend.leave_hosts(&saved, identity, dir, read_only);
    if let Some(err) = report.remove_error {
        return Err(err);
    }
    if report.had_failures {
        let details: Vec<String> = report
            .steps
            .into_iter()
            .filter_map(|step| match step {
                LeaveStep::NotPaired { name } => Some(trf(
                    "{}: not paired anymore; remove it in the PC’s console",
                    &[&name],
                )),
                LeaveStep::Failed { name, why } => Some(format!("{name}: {why}")),
                _ => None,
            })
            .collect();
        if !details.is_empty() {
            return Err(details.join("\n"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod no_poll_disk_io_tests {
    use super::*;
    use nightjar_core::http::native_api::wake_relay::RelayAssignment;
    use std::sync::atomic::AtomicUsize;

    struct CountingPeer;
    impl RelayPeerHandle for CountingPeer {
        fn set_enrollments(&self, _: Vec<nightjar_core::wake_relay::driver::Enrollment>) {}
        fn status(&self) -> RelayStatus {
            RelayStatus {
                targets: 1,
                devices: 1,
                ..RelayStatus::default()
            }
        }
        fn stop(&self) {}
    }

    struct CountingBackend {
        loads: AtomicUsize,
        starts: AtomicUsize,
    }

    impl WorkerBackend for CountingBackend {
        fn try_lock(&self, dir: &Path) -> io::Result<Option<RelayProcessLock>> {
            try_acquire_process_lock(dir)
        }
        fn has_lan(&self) -> bool {
            true
        }
        fn start_peer(&self) -> io::Result<Box<dyn RelayPeerHandle>> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(CountingPeer))
        }
        fn load_saved(&self, dir: &Path) -> io::Result<saved::Saved> {
            self.loads.fetch_add(1, Ordering::SeqCst);
            saved::load(dir)
        }
        fn save_saved(&self, dir: &Path, saved: &saved::Saved) -> io::Result<()> {
            saved::save(dir, saved)
        }
        fn paired_hosts(&self, _dir: &Path, _read_only: bool) -> Vec<HostRecord> {
            Vec::new()
        }
        fn ask_host(&self, _: &Arc<ClientIdentity>, _: &HostRecord, _: Ask) -> Outcome {
            Outcome::Unreachable("offline".into())
        }
        fn leave_hosts(
            &self,
            _: &saved::Saved,
            _: &Arc<ClientIdentity>,
            _: &Path,
            _: bool,
        ) -> LeaveReport {
            LeaveReport {
                steps: Vec::new(),
                remove_error: None,
                had_failures: false,
            }
        }
    }

    fn saved_with_assignment() -> saved::Saved {
        let host_id = "01".repeat(32);
        saved::Saved {
            hosts: vec![saved::SavedHost {
                host: host_id.clone(),
                name: "Living Room".into(),
                assignment: Some(RelayAssignment {
                    target_id: host_id,
                    target_name: "Living Room".into(),
                    epoch: 1,
                    secret: "22".repeat(32),
                    macs: vec!["AA:BB:CC:DD:EE:FF".into()],
                    broadcasts: Vec::new(),
                    address: None,
                    http_port: 47989,
                    devices: vec!["33".repeat(32)],
                    refresh_seconds: 300,
                }),
                refused: None,
            }],
        }
    }

    #[test]
    fn active_and_streaming_views_use_memory_and_park_on_condvar_without_disk_reads() {
        let dir = std::env::temp_dir().join(format!(
            "nightjar-wr-nodisk-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let seed = saved_with_assignment();
        saved::save(&dir, &seed).unwrap();

        // Driver::hosts() sets devices=None when off.is_some(); driver_has_saved must stay true.
        let host_id = "01".repeat(32);
        let mut drv = Driver::new(seed, false);
        let _ = drv.set_hosts(&[(host_id.clone(), "Living Room".into())]);
        let _ = drv.on_result(&host_id, Outcome::NotOffered("off on PC".into()), 1);
        assert!(
            drv.hosts()
                .iter()
                .all(|h| h.devices.is_none() && h.off.is_some())
        );
        let view = build_active_view(&drv, &RelayStatus::default(), false);
        assert!(view.has_saved);

        let backend = Arc::new(CountingBackend {
            loads: AtomicUsize::new(0),
            starts: AtomicUsize::new(0),
        });
        let mut ctrl =
            WakeRelayController::with_backend(dir.clone(), false, Arc::new(|| {}), backend.clone());
        ctrl.sync(true, false, None);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !ctrl.status().running && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ctrl.status().running);
        assert_eq!(backend.loads.load(Ordering::SeqCst), 1);

        // Delete wake-relay.json on disk: active polling and streaming must NEVER re-read it.
        let _ = std::fs::remove_file(dir.join(saved::FILE_NAME));
        ctrl.sync(true, true, None);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !ctrl.status().paused_for_stream && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ctrl.status().paused_for_stream);
        assert!(
            ctrl.status().has_saved,
            "build_active_view must keep has_saved=true in memory without reading wake-relay.json"
        );
        assert_eq!(backend.loads.load(Ordering::SeqCst), 1);

        // Ending streaming wakes the parked condvar immediately (< POLL_TICK = 500 ms).
        let started_resume = Instant::now();
        ctrl.sync(true, false, None);
        let deadline = Instant::now() + Duration::from_secs(3);
        while (ctrl.status().paused_for_stream || backend.starts.load(Ordering::SeqCst) < 2)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!ctrl.status().paused_for_stream);
        assert!(
            started_resume.elapsed() < POLL_TICK,
            "streaming condvar wake took {:?}",
            started_resume.elapsed()
        );

        ctrl.stop_and_join();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
