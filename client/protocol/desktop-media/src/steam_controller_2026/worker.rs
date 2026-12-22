//! Background `nightjar-sc26` HID worker thread and per-device blocking reader/writer actors.
//!
//! Owns all blocking HID enumeration, open/probe/keep-alive, report reading, output/feature
//! writes, and close cleanup off the UI/render main thread.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use nightjar_policy::sc26_hid::{
    self, AttributesBuilder, BATTERY_REPORT_ID, BATTERY_REPORT_SIZE, FEATURE_REPORT_SIZE,
    InputReport, WirelessEvent,
};

use crate::gamepad_types::MAX_PADS;
use crate::usb_arbitration::{self, PadIdentity, Registry};

use super::hid::{
    HidBackend, HidDevice, HidDeviceInfo, OpenFailureTracker, select_sc26_interfaces,
};
use super::mapping::{init_and_probe, restore_lizard_mode};
use super::{MAX_QUEUED_HAPTIC_CMDS, MAX_QUEUED_INPUT_EVENTS, MAX_REPORTS_PER_TICK};

pub(super) enum WorkerCmd {
    EnsureScanning {
        arbitration: Registry,
        force_scan: bool,
    },
    UpdateArbitration {
        seq: u64,
        arbitration: Registry,
    },
    PausePaths(Vec<String>),
    ResumePaths {
        paths: Vec<String>,
        arbitration: Registry,
    },
    ClosePath(String),
    WriteOutput {
        path: String,
        data: [u8; FEATURE_REPORT_SIZE],
        len: usize,
    },
    SendSettings {
        path: String,
        report: [u8; FEATURE_REPORT_SIZE],
        reapply_ble_link: bool,
    },
    SetImu {
        path: String,
        enabled: bool,
    },
    Reset {
        epoch: u64,
    },
    CloseAll {
        epoch: u64,
    },
    Shutdown,
}

pub(super) enum WorkerEvent {
    Opened {
        epoch: u64,
        info: HidDeviceInfo,
        attributes: AttributesBuilder,
        seen_generation: u64,
        linked: bool,
        initial_input: Option<InputReport>,
        initial_battery: Option<sc26_hid::BatteryReport>,
    },
    Linked {
        epoch: u64,
        path: String,
        attributes: AttributesBuilder,
    },
    Unlinked {
        epoch: u64,
        path: String,
    },
    Probed {
        epoch: u64,
        path: String,
        attributes: AttributesBuilder,
    },
    Vanished {
        epoch: u64,
        path: String,
    },
    Paused {
        epoch: u64,
        path: String,
        identity: PadIdentity,
    },
    Unpaused {
        epoch: u64,
        path: String,
    },
    Input {
        epoch: u64,
        path: Arc<str>,
        decoded: InputReport,
        at: Instant,
    },
    Battery {
        epoch: u64,
        path: String,
        battery: sc26_hid::BatteryReport,
    },
    Disconnected {
        epoch: u64,
        path: String,
    },
    PermissionRequired {
        epoch: u64,
        /// `Some(path)` for Linux `/dev/hidraw*` permission denials; `None` for macOS Input Monitoring.
        linux_hidraw_path: Option<String>,
    },
}

impl WorkerEvent {
    fn epoch(&self) -> u64 {
        match self {
            Self::Opened { epoch, .. }
            | Self::Linked { epoch, .. }
            | Self::Unlinked { epoch, .. }
            | Self::Probed { epoch, .. }
            | Self::Vanished { epoch, .. }
            | Self::Paused { epoch, .. }
            | Self::Unpaused { epoch, .. }
            | Self::Input { epoch, .. }
            | Self::Battery { epoch, .. }
            | Self::Disconnected { epoch, .. }
            | Self::PermissionRequired { epoch, .. } => *epoch,
        }
    }
}

pub(super) enum WorkerReport {
    Linked {
        path: String,
        attributes: AttributesBuilder,
    },
    Unlinked {
        path: String,
    },
    Input {
        path: Arc<str>,
        decoded: InputReport,
        at: Instant,
    },
    Battery {
        path: String,
        battery: sc26_hid::BatteryReport,
    },
    Disconnected {
        path: String,
    },
}

impl WorkerReport {
    pub(super) fn path(&self) -> &str {
        match self {
            Self::Linked { path, .. }
            | Self::Unlinked { path }
            | Self::Battery { path, .. }
            | Self::Disconnected { path } => path,
            Self::Input { path, .. } => path.as_ref(),
        }
    }
}

#[derive(Default)]
struct WorkerInbox {
    cmds: VecDeque<WorkerCmd>,
    haptic_count: usize,
}

#[derive(Default)]
struct WorkerOutbox {
    events: VecDeque<WorkerEvent>,
    input_count: usize,
}

pub(super) type Sc26Waker = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
pub(super) struct WorkerShared {
    inbox: Mutex<WorkerInbox>,
    inbox_wake: Condvar,
    outbox: Mutex<WorkerOutbox>,
    pub(super) waker: Mutex<Option<Sc26Waker>>,
    has_events: AtomicBool,
    pub(super) arbitration_acked: AtomicU64,
}

fn invoke_waker(shared: &WorkerShared) {
    let waker = shared
        .waker
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if let Some(wake) = waker {
        wake();
    }
}

struct WorkerDevice {
    info: HidDeviceInfo,
    device: Box<dyn HidDevice>,
    seen_generation: u64,
    linked: bool,
    last_keepalive_at: Instant,
    imu_enabled: bool,
}

impl WorkerDevice {
    fn is_ble(&self) -> bool {
        sc26_hid::is_sc26_ble(self.info.vid, self.info.pid)
    }

    fn is_puck(&self) -> bool {
        sc26_hid::is_sc26_puck(self.info.vid, self.info.pid)
    }

    fn sync_imu(&mut self, want: bool) {
        if !self.linked {
            self.imu_enabled = false;
            return;
        }
        if self.imu_enabled != want {
            let _ = self
                .device
                .send_feature_report(&sc26_hid::build_set_imu_mode_request(want));
            self.imu_enabled = want;
        }
    }
}

impl Drop for WorkerDevice {
    fn drop(&mut self) {
        if self.linked {
            restore_lizard_mode(self.device.as_mut());
        }
    }
}

/// Dedicated `nightjar-sc26` background worker owning all blocking `SDL_hid_*` enumeration,
/// `open`, `init_and_probe`, report reading, BLE keep-alive, output/feature writes, and BLE
/// close cleanup so the main render/present thread never stalls on HID I/O.
pub(super) struct Sc26Worker {
    pub(super) shared: Arc<WorkerShared>,
    thread: Option<JoinHandle<()>>,
}

impl Sc26Worker {
    pub(super) fn spawn(
        backend: Arc<dyn HidBackend>,
        arbitration: Registry,
        epoch: u64,
        rescan_interval: Duration,
        ble_keepalive_interval: Duration,
        waker: Option<Sc26Waker>,
    ) -> Option<Self> {
        let shared = Arc::new(WorkerShared::default());
        *shared.waker.lock().unwrap_or_else(|p| p.into_inner()) = waker;
        let worker_shared = Arc::clone(&shared);
        match std::thread::Builder::new()
            .name("nightjar-sc26".into())
            .spawn(move || {
                run_sc26_worker(
                    backend,
                    arbitration,
                    epoch,
                    rescan_interval,
                    ble_keepalive_interval,
                    worker_shared,
                );
            }) {
            Ok(thread) => Some(Self {
                shared,
                thread: Some(thread),
            }),
            Err(error) => {
                eprintln!("nightjar: SC26 HID worker thread failed: {error}");
                None
            }
        }
    }

    pub(super) fn send(&self, cmd: WorkerCmd) {
        let mut inbox = self.shared.inbox.lock().unwrap_or_else(|p| p.into_inner());
        if matches!(cmd, WorkerCmd::WriteOutput { .. }) {
            while inbox.haptic_count >= MAX_QUEUED_HAPTIC_CMDS {
                if let Some(pos) = inbox
                    .cmds
                    .iter()
                    .position(|c| matches!(c, WorkerCmd::WriteOutput { .. }))
                {
                    inbox.cmds.remove(pos);
                    inbox.haptic_count = inbox.haptic_count.saturating_sub(1);
                } else {
                    break;
                }
            }
            inbox.haptic_count += 1;
        }
        inbox.cmds.push_back(cmd);
        self.shared.inbox_wake.notify_one();
    }

    pub(super) fn has_events(&self) -> bool {
        self.shared.has_events.load(Ordering::Acquire)
    }

    pub(super) fn drain_events(&self, epoch: u64, into: &mut VecDeque<WorkerEvent>) {
        if !self.has_events() {
            return;
        }
        let mut outbox = self.shared.outbox.lock().unwrap_or_else(|p| p.into_inner());
        while let Some(ev) = outbox.events.pop_front() {
            if matches!(ev, WorkerEvent::Input { .. }) {
                outbox.input_count = outbox.input_count.saturating_sub(1);
            }
            if ev.epoch() == epoch {
                into.push_back(ev);
            }
        }
        self.shared.has_events.store(false, Ordering::Release);
    }

    pub(super) fn shutdown(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.send(WorkerCmd::Shutdown);
            let _ = thread.join();
        }
    }
}

impl Drop for Sc26Worker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn push_worker_event(shared: &WorkerShared, ev: WorkerEvent) {
    let notify = {
        let mut outbox = shared.outbox.lock().unwrap_or_else(|p| p.into_inner());
        let was_empty = outbox.events.is_empty();
        if matches!(ev, WorkerEvent::Input { .. }) {
            while outbox.input_count >= MAX_QUEUED_INPUT_EVENTS {
                if let Some(pos) = outbox
                    .events
                    .iter()
                    .position(|e| matches!(e, WorkerEvent::Input { .. }))
                {
                    outbox.events.remove(pos);
                    outbox.input_count = outbox.input_count.saturating_sub(1);
                } else {
                    break;
                }
            }
            outbox.input_count += 1;
        }
        outbox.events.push_back(ev);
        shared.has_events.store(true, Ordering::Release);
        was_empty
    };
    if notify {
        invoke_waker(shared);
    }
}

struct InitialWorkerReports {
    linked: bool,
    initial_input: Option<InputReport>,
    initial_battery: Option<sc26_hid::BatteryReport>,
}

fn drain_initial_worker_reports(
    dev: &mut dyn HidDevice,
    is_puck: bool,
) -> Option<InitialWorkerReports> {
    let mut buf = [0u8; FEATURE_REPORT_SIZE];
    let mut linked = !is_puck;
    let mut initial_input = None;
    let mut initial_battery = None;
    for _ in 0..MAX_REPORTS_PER_TICK {
        let len = match dev.read_timeout(&mut buf, 0) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return None,
        };
        let report = &buf[..len];
        match sc26_hid::decode_wireless_event(report) {
            Some(WirelessEvent::Disconnected) => {
                if is_puck {
                    linked = false;
                    initial_input = None;
                    initial_battery = None;
                    continue;
                }
                return None;
            }
            Some(WirelessEvent::Connected) => {
                if is_puck {
                    linked = true;
                }
                continue;
            }
            None => {}
        }
        if let Some(decoded) = sc26_hid::decode_input_report(report) {
            linked = true;
            initial_input = Some(decoded);
        } else if linked
            && len >= BATTERY_REPORT_SIZE
            && report[0] == BATTERY_REPORT_ID
            && let Some(battery) = sc26_hid::decode_battery_report(report)
        {
            initial_battery = Some(battery);
        }
    }
    Some(InitialWorkerReports {
        linked,
        initial_input,
        initial_battery,
    })
}

enum ActorCmd {
    WriteOutput {
        data: [u8; FEATURE_REPORT_SIZE],
        len: usize,
    },
    SendSettings {
        report: [u8; FEATURE_REPORT_SIZE],
        reapply_ble_link: bool,
    },
    SetImu(bool),
    Reset {
        reset_epoch: u64,
    },
    Stop,
}

#[derive(Default)]
struct ActorMailbox {
    cmds: VecDeque<ActorCmd>,
    haptic_count: usize,
    stopped: bool,
}

#[derive(Default)]
struct ActorShared {
    mailbox: Mutex<ActorMailbox>,
    wake: Condvar,
    exited: AtomicBool,
    self_disconnected: AtomicBool,
}

/// Per-device `nightjar-sc26` reader/writer thread so each controller blocks independently on its
/// own `read_timeout` without falling back to non-blocking `timeout_ms = 0` polling when multiple
/// controllers are open.
struct DeviceActor {
    info: HidDeviceInfo,
    seen_generation: u64,
    actor: Arc<ActorShared>,
    thread: Option<JoinHandle<()>>,
}

impl DeviceActor {
    fn spawn(
        dev: WorkerDevice,
        shared: Arc<WorkerShared>,
        epoch: u64,
        ble_keepalive_interval: Duration,
    ) -> Option<Self> {
        let info = dev.info.clone();
        let seen_generation = dev.seen_generation;
        let actor = Arc::new(ActorShared::default());
        let thread_actor = Arc::clone(&actor);
        let path = info.path.clone();
        match std::thread::Builder::new()
            .name("nightjar-sc26".into())
            .spawn(move || {
                run_device_actor(dev, shared, thread_actor, epoch, ble_keepalive_interval);
            }) {
            Ok(thread) => Some(Self {
                info,
                seen_generation,
                actor,
                thread: Some(thread),
            }),
            Err(error) => {
                eprintln!("nightjar: SC26 device actor thread failed for {path}: {error}",);
                None
            }
        }
    }

    fn pad_identity(&self) -> PadIdentity {
        PadIdentity {
            vid: self.info.vid,
            pid: self.info.pid,
            busid: self.info.busid.clone(),
            seen: self.seen_generation,
        }
    }

    fn has_exited(&self) -> bool {
        self.actor.exited.load(Ordering::Acquire)
    }

    fn send(&self, cmd: ActorCmd) {
        let mut mb = self.actor.mailbox.lock().unwrap_or_else(|p| p.into_inner());
        if mb.stopped {
            return;
        }
        if matches!(cmd, ActorCmd::Stop) {
            mb.stopped = true;
            self.actor.wake.notify_one();
            return;
        }
        if matches!(cmd, ActorCmd::WriteOutput { .. }) {
            while mb.haptic_count >= MAX_QUEUED_HAPTIC_CMDS {
                if let Some(pos) = mb
                    .cmds
                    .iter()
                    .position(|c| matches!(c, ActorCmd::WriteOutput { .. }))
                {
                    mb.cmds.remove(pos);
                    mb.haptic_count = mb.haptic_count.saturating_sub(1);
                } else {
                    break;
                }
            }
            mb.haptic_count += 1;
        }
        mb.cmds.push_back(cmd);
        self.actor.wake.notify_one();
    }

    fn stop_and_join(&mut self) -> bool {
        self.send(ActorCmd::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.actor.self_disconnected.load(Ordering::Acquire)
    }
}

impl Drop for DeviceActor {
    fn drop(&mut self) {
        let _ = self.stop_and_join();
    }
}

fn run_device_actor(
    mut dev: WorkerDevice,
    shared: Arc<WorkerShared>,
    actor: Arc<ActorShared>,
    epoch: u64,
    ble_keepalive_interval: Duration,
) {
    let mut buf = [0u8; FEATURE_REPORT_SIZE];
    let path_arc: Arc<str> = Arc::from(dev.info.path.as_str());
    let read_slice =
        (ble_keepalive_interval / 4).clamp(Duration::from_millis(2), Duration::from_millis(8));
    let blocking_ms = i32::try_from(read_slice.as_millis()).unwrap_or(8);

    loop {
        let (stopped, cmds) = {
            let mut mb = actor.mailbox.lock().unwrap_or_else(|p| p.into_inner());
            mb.haptic_count = 0;
            (mb.stopped, std::mem::take(&mut mb.cmds))
        };
        if stopped {
            break;
        }
        for cmd in cmds {
            match cmd {
                ActorCmd::WriteOutput { data, len } => {
                    let _ = dev.device.write_output(&data[..len]);
                }
                ActorCmd::SendSettings {
                    report,
                    reapply_ble_link,
                } => {
                    if dev.device.send_feature_report(&report).is_ok() && reapply_ble_link {
                        let _ =
                            dev.device
                                .send_feature_report(&sc26_hid::build_link_settings_request(
                                    true,
                                    dev.imu_enabled,
                                ));
                    }
                }
                ActorCmd::SetImu(enabled) => dev.sync_imu(enabled),
                ActorCmd::Reset { reset_epoch } => {
                    if reset_epoch == epoch && dev.linked {
                        dev.sync_imu(false);
                        let attributes = init_and_probe(dev.device.as_mut(), dev.info.pid);
                        push_worker_event(
                            &shared,
                            WorkerEvent::Probed {
                                epoch,
                                path: dev.info.path.clone(),
                                attributes,
                            },
                        );
                    }
                }
                ActorCmd::Stop => {}
            }
        }

        let now = Instant::now();
        if dev.linked
            && now.saturating_duration_since(dev.last_keepalive_at) >= ble_keepalive_interval
        {
            dev.last_keepalive_at = now;
            if dev.is_ble() {
                let imu_enabled = dev.imu_enabled;
                let _ = dev
                    .device
                    .send_feature_report(&sc26_hid::build_clear_digital_mappings_request());
                let _ = dev
                    .device
                    .send_feature_report(&sc26_hid::build_link_settings_request(true, imu_enabled));
            } else {
                // USB and Wireless Puck also keep SETTING_STEAM_WATCHDOG_ENABLE armed so a
                // crash recovers lizard mode; pet the watchdog without altering host-set IMU.
                let _ = dev
                    .device
                    .send_feature_report(&sc26_hid::build_disable_lizard_mode_request());
            }
        }

        let read_started = Instant::now();
        let mut timed_out_fast = false;
        let mut disconnected = false;
        for iter in 0..MAX_REPORTS_PER_TICK {
            let timeout_ms = if iter == 0 { blocking_ms } else { 0 };
            let len = match dev.device.read_timeout(&mut buf, timeout_ms) {
                Ok(0) => {
                    if iter == 0 && read_started.elapsed() < Duration::from_millis(1) {
                        timed_out_fast = true;
                    }
                    break;
                }
                Ok(n) => n,
                Err(_) => {
                    disconnected = true;
                    break;
                }
            };
            let report = &buf[..len];
            match sc26_hid::decode_wireless_event(report) {
                Some(WirelessEvent::Disconnected) => {
                    if dev.is_puck() {
                        if dev.linked {
                            dev.linked = false;
                            dev.imu_enabled = false;
                            push_worker_event(
                                &shared,
                                WorkerEvent::Unlinked {
                                    epoch,
                                    path: dev.info.path.clone(),
                                },
                            );
                        }
                        continue;
                    }
                    disconnected = true;
                    break;
                }
                Some(WirelessEvent::Connected) => {
                    if dev.is_puck() && !dev.linked {
                        dev.linked = true;
                        let pid = dev.info.pid;
                        let attributes = init_and_probe(dev.device.as_mut(), pid);
                        push_worker_event(
                            &shared,
                            WorkerEvent::Linked {
                                epoch,
                                path: dev.info.path.clone(),
                                attributes,
                            },
                        );
                    }
                    continue;
                }
                None => {}
            }
            if let Some(decoded) = sc26_hid::decode_input_report(report) {
                if dev.is_puck() && !dev.linked {
                    dev.linked = true;
                    let pid = dev.info.pid;
                    let attributes = init_and_probe(dev.device.as_mut(), pid);
                    push_worker_event(
                        &shared,
                        WorkerEvent::Linked {
                            epoch,
                            path: dev.info.path.clone(),
                            attributes,
                        },
                    );
                }
                push_worker_event(
                    &shared,
                    WorkerEvent::Input {
                        epoch,
                        path: Arc::clone(&path_arc),
                        decoded,
                        at: Instant::now(),
                    },
                );
            } else if dev.linked
                && len >= BATTERY_REPORT_SIZE
                && report[0] == BATTERY_REPORT_ID
                && let Some(battery) = sc26_hid::decode_battery_report(report)
            {
                push_worker_event(
                    &shared,
                    WorkerEvent::Battery {
                        epoch,
                        path: dev.info.path.clone(),
                        battery,
                    },
                );
            }
        }

        if disconnected {
            let path = dev.info.path.clone();
            actor.self_disconnected.store(true, Ordering::Release);
            drop(dev);
            push_worker_event(&shared, WorkerEvent::Disconnected { epoch, path });
            actor.exited.store(true, Ordering::Release);
            shared.inbox_wake.notify_one();
            return;
        }

        if timed_out_fast {
            let mb = actor.mailbox.lock().unwrap_or_else(|p| p.into_inner());
            if !mb.stopped && mb.cmds.is_empty() {
                drop(actor.wake.wait_timeout(mb, read_slice));
            }
        }
    }

    drop(dev);
    actor.exited.store(true, Ordering::Release);
}

fn run_sc26_worker(
    backend: Arc<dyn HidBackend>,
    mut arbitration: Registry,
    mut epoch: u64,
    rescan_interval: Duration,
    ble_keepalive_interval: Duration,
    shared: Arc<WorkerShared>,
) {
    let mut actors: Vec<DeviceActor> = Vec::new();
    let mut paused: Vec<(String, PadIdentity)> = Vec::new();
    let mut open_failures = OpenFailureTracker::default();
    let mut scanning = true;
    let mut force_scan = true;
    let mut last_scan: Option<Instant> = None;

    loop {
        let mut ai = 0;
        while ai < actors.len() {
            if actors[ai].has_exited() {
                let mut dead = actors.remove(ai);
                let _ = dead.stop_and_join();
            } else {
                ai += 1;
            }
        }

        let pending_cmds = {
            let mut inbox = shared.inbox.lock().unwrap_or_else(|p| p.into_inner());
            inbox.haptic_count = 0;
            std::mem::take(&mut inbox.cmds)
        };
        for cmd in pending_cmds {
            match cmd {
                WorkerCmd::Shutdown => {
                    actors.clear();
                    return;
                }
                WorkerCmd::CloseAll { epoch: new_epoch } => {
                    epoch = new_epoch;
                    actors.clear();
                    paused.clear();
                    open_failures.clear();
                    scanning = false;
                    force_scan = false;
                    last_scan = None;
                }
                WorkerCmd::EnsureScanning {
                    arbitration: reg,
                    force_scan: force,
                } => {
                    arbitration = reg;
                    if !scanning || force {
                        scanning = true;
                        force_scan = true;
                    }
                }
                WorkerCmd::UpdateArbitration {
                    seq,
                    arbitration: reg,
                } => {
                    arbitration = reg;
                    let forwarded = arbitration.forwarded();
                    if !actors.is_empty() || !paused.is_empty() {
                        let open: Vec<(usize, PadIdentity)> = actors
                            .iter()
                            .enumerate()
                            .map(|(i, a)| (i, a.pad_identity()))
                            .collect();
                        let pause_base = open.len();
                        let paused_ids: Vec<(usize, PadIdentity)> = paused
                            .iter()
                            .enumerate()
                            .map(|(i, (_, id))| (pause_base + i, id.clone()))
                            .collect();
                        let plan = usb_arbitration::plan(&open, &paused_ids, &forwarded);
                        let to_pause: Vec<String> = plan
                            .pause
                            .into_iter()
                            .filter_map(|i| actors.get(i).map(|a| a.info.path.clone()))
                            .collect();
                        for path in to_pause {
                            if let Some(pos) = actors.iter().position(|a| a.info.path == path) {
                                let mut gone = actors.remove(pos);
                                let identity = gone.pad_identity();
                                let _ = gone.stop_and_join();
                                if !paused.iter().any(|(p, _)| *p == path) {
                                    paused.push((path.clone(), identity.clone()));
                                }
                                push_worker_event(
                                    &shared,
                                    WorkerEvent::Paused {
                                        epoch,
                                        path,
                                        identity,
                                    },
                                );
                            }
                        }
                        let to_resume: Vec<String> = plan
                            .resume
                            .into_iter()
                            .filter_map(|i| {
                                i.checked_sub(pause_base)
                                    .and_then(|idx| paused.get(idx))
                                    .map(|(p, _)| p.clone())
                            })
                            .collect();
                        if !to_resume.is_empty() {
                            for path in to_resume {
                                paused.retain(|(p, _)| *p != path);
                                push_worker_event(&shared, WorkerEvent::Unpaused { epoch, path });
                            }
                            if scanning {
                                force_scan = true;
                            }
                        }
                    }
                    if seq != 0 {
                        shared.arbitration_acked.fetch_max(seq, Ordering::Release);
                        invoke_waker(&shared);
                    }
                }
                WorkerCmd::PausePaths(paths) => {
                    for path in paths {
                        if let Some(pos) = actors.iter().position(|a| a.info.path == path) {
                            let mut gone = actors.remove(pos);
                            let identity = gone.pad_identity();
                            let _ = gone.stop_and_join();
                            if !paused.iter().any(|(p, _)| *p == path) {
                                paused.push((path, identity));
                            }
                        }
                    }
                }
                WorkerCmd::ResumePaths {
                    paths,
                    arbitration: reg,
                } => {
                    arbitration = reg;
                    for path in &paths {
                        paused.retain(|(p, _)| p != path);
                    }
                    if scanning {
                        force_scan = true;
                    }
                }
                WorkerCmd::ClosePath(path) => {
                    let mut idx = 0;
                    while idx < actors.len() {
                        if actors[idx].info.path == path {
                            let mut gone = actors.remove(idx);
                            let _ = gone.stop_and_join();
                        } else {
                            idx += 1;
                        }
                    }
                }
                WorkerCmd::WriteOutput { path, data, len } => {
                    if let Some(actor) = actors.iter().find(|a| a.info.path == path) {
                        actor.send(ActorCmd::WriteOutput { data, len });
                    }
                }
                WorkerCmd::SendSettings {
                    path,
                    report,
                    reapply_ble_link,
                } => {
                    if let Some(actor) = actors.iter().find(|a| a.info.path == path) {
                        actor.send(ActorCmd::SendSettings {
                            report,
                            reapply_ble_link,
                        });
                    }
                }
                WorkerCmd::SetImu { path, enabled } => {
                    if let Some(actor) = actors.iter().find(|a| a.info.path == path) {
                        actor.send(ActorCmd::SetImu(enabled));
                    }
                }
                WorkerCmd::Reset { epoch: reset_epoch } => {
                    if reset_epoch == epoch {
                        for actor in &actors {
                            actor.send(ActorCmd::Reset { reset_epoch });
                        }
                    }
                }
            }
        }

        let now = Instant::now();
        let windows_usb_opening = cfg!(windows) && arbitration.any_opening();
        if scanning
            && !windows_usb_opening
            && (force_scan
                || last_scan.is_none_or(|at| now.saturating_duration_since(at) >= rescan_interval))
        {
            force_scan = false;
            last_scan = Some(now);
            let enumerated = select_sc26_interfaces(backend.enumerate_sc26());
            let present_paths: Vec<&str> = enumerated.iter().map(|d| d.path.as_str()).collect();
            open_failures.retain_present(&present_paths);
            let mut pi = 0;
            while pi < paused.len() {
                if !present_paths.contains(&paused[pi].0.as_str()) {
                    let (path, _) = paused.remove(pi);
                    push_worker_event(&shared, WorkerEvent::Unpaused { epoch, path });
                } else {
                    pi += 1;
                }
            }
            let mut di = 0;
            while di < actors.len() {
                if !present_paths.contains(&actors[di].info.path.as_str()) {
                    let mut gone = actors.remove(di);
                    let path = gone.info.path.clone();
                    if !gone.stop_and_join() {
                        push_worker_event(&shared, WorkerEvent::Vanished { epoch, path });
                    }
                } else {
                    di += 1;
                }
            }

            let forwarded = arbitration.forwarded();
            let generation = arbitration.generation();
            for info in enumerated {
                if actors.iter().any(|a| a.info.path == info.path)
                    || paused.iter().any(|(p, _)| *p == info.path)
                    || actors.len() >= MAX_PADS
                {
                    continue;
                }
                let identity = PadIdentity {
                    vid: info.vid,
                    pid: info.pid,
                    busid: info.busid.clone(),
                    seen: generation,
                };
                if !forwarded.is_empty() {
                    let mut open: Vec<(usize, PadIdentity)> = actors
                        .iter()
                        .enumerate()
                        .map(|(i, a)| (i, a.pad_identity()))
                        .collect();
                    let candidate_key = open.len();
                    open.push((candidate_key, identity.clone()));
                    let paused_ids: Vec<(usize, PadIdentity)> = paused
                        .iter()
                        .enumerate()
                        .map(|(i, (_, id))| (candidate_key + 1 + i, id.clone()))
                        .collect();
                    if usb_arbitration::plan(&open, &paused_ids, &forwarded)
                        .pause
                        .contains(&candidate_key)
                    {
                        paused.push((info.path.clone(), identity.clone()));
                        push_worker_event(
                            &shared,
                            WorkerEvent::Paused {
                                epoch,
                                path: info.path,
                                identity,
                            },
                        );
                        continue;
                    }
                }
                let mut device = match backend.open(&info.path) {
                    Ok(device) => {
                        open_failures.note_opened(&info.path, backend.as_ref());
                        device
                    }
                    Err(error) => {
                        let outcome =
                            open_failures.note_failed(&info.path, &error, backend.as_ref());
                        if outcome.logged {
                            eprintln!("nightjar: SC26 HID open failed for {}: {error}", info.path);
                        }
                        if outcome.emit_permission_notice {
                            push_worker_event(
                                &shared,
                                WorkerEvent::PermissionRequired {
                                    epoch,
                                    linux_hidraw_path: None,
                                },
                            );
                        } else if outcome.emit_hidraw_permission_notice {
                            push_worker_event(
                                &shared,
                                WorkerEvent::PermissionRequired {
                                    epoch,
                                    linux_hidraw_path: Some(info.path),
                                },
                            );
                        }
                        continue;
                    }
                };
                let is_puck = sc26_hid::is_sc26_puck(info.vid, info.pid);
                let (attributes, initial) = if is_puck {
                    let Some(initial) = drain_initial_worker_reports(device.as_mut(), true) else {
                        continue;
                    };
                    let attributes = if initial.linked {
                        init_and_probe(device.as_mut(), info.pid)
                    } else {
                        AttributesBuilder::for_pid(0, info.pid).unwrap_or_default()
                    };
                    (attributes, initial)
                } else {
                    let attributes = init_and_probe(device.as_mut(), info.pid);
                    let Some(initial) = drain_initial_worker_reports(device.as_mut(), false) else {
                        continue;
                    };
                    (attributes, initial)
                };
                let opened_info = info.clone();
                let worker_dev = WorkerDevice {
                    info,
                    device,
                    seen_generation: generation,
                    linked: initial.linked,
                    last_keepalive_at: Instant::now(),
                    imu_enabled: false,
                };
                let Some(actor) = DeviceActor::spawn(
                    worker_dev,
                    Arc::clone(&shared),
                    epoch,
                    ble_keepalive_interval,
                ) else {
                    continue;
                };
                actors.push(actor);
                push_worker_event(
                    &shared,
                    WorkerEvent::Opened {
                        epoch,
                        info: opened_info,
                        attributes,
                        seen_generation: generation,
                        linked: initial.linked,
                        initial_input: initial.initial_input,
                        initial_battery: initial.initial_battery,
                    },
                );
            }
        }

        let inbox = shared.inbox.lock().unwrap_or_else(|p| p.into_inner());
        if !inbox.cmds.is_empty() || actors.iter().any(|a| a.has_exited()) {
            continue;
        }
        if !scanning {
            drop(shared.inbox_wake.wait(inbox));
        } else {
            let wait = if windows_usb_opening {
                rescan_interval
            } else {
                last_scan
                    .and_then(|at| rescan_interval.checked_sub(at.elapsed()))
                    .unwrap_or(rescan_interval)
            };
            if !wait.is_zero() {
                drop(shared.inbox_wake.wait_timeout(inbox, wait));
            }
        }
    }
}
