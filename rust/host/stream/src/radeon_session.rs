//! The host's side of the Radeon controls (plan item A3, brief 4): which session changed
//! settings, and when they go back.
//!
//! `butterpollo_win_graphics::radeon::worker::Worker` owns the driver, the journal and the restore
//! rules (restore only while the setting still holds the written value, failures stay journaled
//! and the worker retries them). The host adds the link to the session: a write is made on
//! behalf of the device that owns the session (the journal's session id is that device's uuid),
//! and the settings go back when that session ends, whichever way it ends.
//!
//! The session state machine is the one source of truth for "ended": `Host::with_session` calls
//! [`Inner::sync`] after every step, so End session, Close game, the grace period running out,
//! a stock `/cancel` and a stream that ended with no grace all restore through the same line.
//! A device's settings go back only when it is gone from the session entirely (no stream, not
//! the owner, no retained display) and the session has settled. While another device launches
//! (Preparing, Launching, Stopping) nothing is restored, because that launch may fail and give
//! the session back to its owner. A Disconnect leaves a suspended session, which keeps its
//! settings. Unpair and disable have
//! their own hook ([`Inner::release_device`]) because they do not end the session by themselves,
//! and a clean shutdown flushes ([`Inner::shutdown`]).
//!
//! Restores run on a thread of their own: they take seconds, and `sync` runs under the session
//! lock.
use butterpollo_win_graphics::radeon::{
    BackendError, Change, Driver, Entry, ErrorKind, RestoreReport, Setting, WriteError,
    control::RestoreResult,
    model,
    worker::{Panel, Phase, RestoreTicket, Status, Worker},
};
use rubylight_native_api::radeon::{self as api, ControlState, Gpu};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Deref,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, mpsc},
    time::{Duration, Instant},
};

/// The host's worker, or one a test started.
#[derive(Clone)]
pub enum WorkerRef {
    Host(&'static Worker),
    #[cfg(any(test, feature = "test-support"))]
    Owned(Arc<Worker>),
}
impl Deref for WorkerRef {
    type Target = Worker;
    fn deref(&self) -> &Worker {
        match self {
            Self::Host(worker) => worker,
            #[cfg(any(test, feature = "test-support"))]
            Self::Owned(worker) => worker,
        }
    }
}

/// How long a reading may be reused. A client polling the panel causes one driver read a second
/// at most.
pub const CACHE: Duration = Duration::from_secs(1);
/// How long a read waits for the worker (a write or restore ahead of it, or the driver).
pub const READ_WAIT: Duration = if cfg!(any(test, feature = "test-support")) {
    Duration::from_secs(5)
} else {
    Duration::from_secs(10)
};

enum Message {
    /// Put a device's settings back, unless it wrote again after this generation was handed on.
    Restore(String, u64),
    /// Answer once every restore before this one has finished.
    Flush(mpsc::Sender<()>),
    /// Hold every later message until the sender is used or dropped. For tests of a restore
    /// that waits in the queue while its device writes again.
    #[cfg(any(test, feature = "test-support"))]
    Pause(mpsc::Receiver<()>),
}

/// What the panel shows, apart from the caller's own flags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub state: ControlState,
    pub reason: Option<String>,
    pub message: Option<String>,
    pub gpus: Vec<Gpu>,
    /// Each listed setting's driver label, by setting id: the wire `Setting`
    /// carries no label, but the couch menu draws rows by label. Empty when
    /// the panel was not read (recovering, unsupported, driver busy).
    pub labels: BTreeMap<String, String>,
}

/// A reading of the panel, when it was taken and the revision it carries.
pub struct Reading {
    pub at: Instant,
    pub view: Arc<View>,
    pub revision: u64,
}

pub fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

mod release;
pub use release::{VSYNC_SESSION, VsyncHold, wants_vsync};

#[derive(Default)]
pub struct Inner {
    /// The devices whose virtual-display streams hold Vertical sync forced on ([`VSYNC_SESSION`]).
    vsync_holders: Mutex<BTreeSet<String>>,
    /// The adapter the last hold named, to force Vertical sync again after a restore.
    vsync_adapter: Mutex<String>,
    /// The PC's own Vertical sync value the force replaced or waits for, since the first hold.
    vsync_original: Mutex<Option<model::Value>>,
    worker: OnceLock<WorkerRef>,
    /// Whose driver the worker controls; Radeon until the host's worker starts.
    driver: OnceLock<Driver>,
    /// Devices that may have settings changed in this run. A device leaves when its restore is
    /// handed on.
    written: Mutex<BTreeSet<String>>,
    /// Per device, how many times it noted a write. A restore handed on for an older generation
    /// is stale: the device wrote again since, and that write is the session's to put back.
    generations: Mutex<BTreeMap<String, u64>>,
    /// Held while a restore checks its generation and queues its job, and while a write notes
    /// itself and queues its apply. Either order is safe; what must not happen is a write
    /// slipping between the restore's check and its queueing, which would put the restore behind
    /// the write and undo it.
    queueing: Mutex<()>,
    /// Test hook: the restore thread stops between its check and its queueing.
    #[cfg(any(test, feature = "test-support"))]
    window: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    restorer: OnceLock<mpsc::Sender<Message>>,
    /// The newest reading. The lock is held through a read, so concurrent requests share it.
    pub cache: Mutex<Option<Reading>>,
    /// The revision the panel shows and the view it was counted for.
    pub revision: Mutex<(u64, Option<Arc<View>>)>,
    /// Per device, the settings its last restore could not put back, with why. The panel shows
    /// one only while the journal still holds an entry of that device (see [`Inner::failed`]).
    failures: Mutex<BTreeMap<String, Vec<(String, String)>>>,
    /// Held by the profile worker of `radeon_profile` while a profile job runs:
    /// one at a time per host.
    pub profiles: Mutex<()>,
    /// FIFO queue and actually-applied profile tracker for `radeon_profile`.
    pub(crate) profile_queue: Mutex<crate::radeon_profile::ProfileQueue>,
}

#[derive(Default)]
pub struct Radeon {
    inner: Arc<Inner>,
}
impl Deref for Radeon {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.inner
    }
}

impl Radeon {
    /// Use `worker` for every Radeon read, write and restore, and start the thread that runs
    /// restores. Returns false when one is attached already.
    pub fn attach(&self, worker: WorkerRef) -> bool {
        if self.inner.worker.set(worker.clone()).is_err() {
            return false;
        }
        let (sender, messages) = mpsc::channel();
        let inner = self.inner.clone();
        let spawned = std::thread::Builder::new()
            .name("radeon-restore".into())
            .spawn(move || restorer(&inner, &worker, &messages));
        match spawned {
            Ok(_) => {
                let _ = self.inner.restorer.set(sender);
            }
            Err(error) => tracing::error!(
                %error,
                "the Radeon restore thread could not start; settings are restored at the next host start"
            ),
        }
        true
    }
}

impl Inner {
    pub fn worker(&self) -> Option<&Worker> {
        self.worker.get().map(Deref::deref)
    }
    /// Whose driver settings the panel shows: "Radeon" or "NVIDIA" in its texts.
    pub fn driver(&self) -> Driver {
        self.driver.get().copied().unwrap_or_default()
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn status(&self) -> Option<butterpollo_win_graphics::radeon::worker::Status> {
        self.worker().map(Worker::status)
    }
    /// Whether the worker is still putting back what an earlier run left.
    #[cfg(any(test, feature = "test-support"))]
    pub fn recovering(&self) -> bool {
        self.status().is_some_and(|status| {
            status.phase == butterpollo_win_graphics::radeon::worker::Phase::Recovering
        })
    }

    /// `device` is about to change the settings `ids` (or has just): its session restores them
    /// when it ends.
    pub fn note_written(&self, device: &str, ids: &[String]) {
        *locked(&self.generations)
            .entry(device.to_owned())
            .or_default() += 1;
        locked(&self.written).insert(device.to_owned());
        // A new write to a setting is news of its own: an old failure is not about it. A failure
        // of another setting stays, as does nothing of a restore that failed as a whole ("*"),
        // which cannot be told from one about this write.
        let mut failures = locked(&self.failures);
        if let Some(list) = failures.get_mut(device) {
            list.retain(|(id, _)| id != "*" && !ids.contains(id));
            if list.is_empty() {
                failures.remove(device);
            }
        }
    }
    /// Write `changes` as `device`: note the device and queue the apply under one lock, so a
    /// restore that is about to be queued for the device's earlier session is either ahead of
    /// this write or skipped, never behind it. Then wait for the driver's read-back.
    pub fn apply(
        &self,
        device: &str,
        gpu: i32,
        changes: Vec<Change>,
    ) -> Result<Vec<Setting>, WriteError> {
        let Some(worker) = self.worker() else {
            return Err(WriteError {
                kind: ErrorKind::Unavailable,
                id: None,
                message: "this host has no Radeon controls".into(),
            });
        };
        let ids: Vec<String> = changes.iter().map(|change| change.id.clone()).collect();
        let ticket = {
            let _queueing = locked(&self.queueing);
            self.note_written(device, &ids);
            worker.queue_apply(device, gpu, changes)
        };
        ticket?.wait()
    }
    /// Forget what the panel showed, after a write or a restore.
    pub fn forget(&self) {
        *locked(&self.cache) = None;
    }
    /// The settings a restore could not put back, with why ("*" for a restore that failed as a
    /// whole). `pending` is the journal now: a failure counts only while the journal still holds
    /// an entry of the device it happened to, so a worker retry that succeeded ends it and
    /// another device's later write does not inherit it.
    pub fn failed(&self, pending: &[Entry]) -> BTreeMap<String, String> {
        locked(&self.failures)
            .iter()
            .filter(|(device, _)| pending.iter().any(|entry| entry.session == **device))
            .flat_map(|(device, list)| {
                list.iter().filter(move |(id, _)| {
                    id == "*"
                        || pending
                            .iter()
                            .any(|entry| entry.session == *device && entry.id == *id)
                })
            })
            .cloned()
            .collect()
    }

    fn generation(&self, device: &str) -> u64 {
        locked(&self.generations)
            .get(device)
            .copied()
            .unwrap_or_default()
    }

    fn dispatch(&self, device: String) {
        locked(&self.profile_queue).clear_device(&device);
        let Some(restorer) = self.restorer.get() else {
            tracing::error!(
                session = %device,
                "no Radeon restore thread; the settings stay journaled until the next host start"
            );
            return;
        };
        let generation = self.generation(&device);
        if restorer.send(Message::Restore(device, generation)).is_err() {
            tracing::error!(
                "the Radeon restore thread stopped; settings stay journaled until the next host start"
            );
        }
    }

    /// Put `device`'s settings back now and wait for the worker. The session goes on: its next
    /// write notes the device again.
    pub fn restore_now(&self, device: &str) -> anyhow::Result<RestoreReport> {
        let worker = self
            .worker()
            .ok_or_else(|| anyhow::anyhow!("this host has no Radeon controls"))?;
        let (generation, queued) = {
            let _queueing = locked(&self.queueing);
            (self.generation(device), worker.queue_restore(device))
        };
        let result = queued.and_then(RestoreTicket::wait);
        self.record(device, &result);
        if result.as_ref().is_ok_and(RestoreReport::is_clean) {
            let _queueing = locked(&self.queueing);
            if self.generation(device) == generation {
                locked(&self.written).remove(device);
                locked(&self.profile_queue).clear_device(device);
            }
        } else {
            // What stayed changed is still the session's to put back when it ends.
            locked(&self.written).insert(device.to_owned());
        }
        result
    }
    /// Put back only `ids` of `device`'s settings now and wait for the worker: what a game's
    /// profile changed, while the device's own panel writes stay for its session's end. The
    /// device stays noted, so the session still restores the rest.
    pub fn restore_settings(&self, device: &str, ids: &[String]) -> anyhow::Result<RestoreReport> {
        let worker = self
            .worker()
            .ok_or_else(|| anyhow::anyhow!("this host has no Radeon controls"))?;
        let result = worker.restore_settings(device, ids);
        self.record_of(device, Some(ids), &result);
        result
    }
    /// Remember what a restore could not put back, so the panel can say so.
    fn record(&self, device: &str, result: &anyhow::Result<RestoreReport>) {
        self.record_of(device, None, result);
    }
    /// As [`Inner::record`]; `only` names the settings a partial restore was about, so the
    /// failures of the others stay.
    fn record_of(
        &self,
        device: &str,
        only: Option<&[String]>,
        result: &anyhow::Result<RestoreReport>,
    ) {
        let mut failed: Vec<(String, String)> = match result {
            Ok(report) => report
                .failed()
                .map(|outcome| {
                    let why = match &outcome.result {
                        RestoreResult::Failed(why) => why.clone(),
                        _ => String::new(),
                    };
                    (outcome.id.clone(), why)
                })
                .collect(),
            Err(error) => vec![("*".into(), format!("{error:#}"))],
        };
        let mut failures = locked(&self.failures);
        if let Some(only) = only {
            let mut kept = failures.remove(device).unwrap_or_default();
            kept.retain(|(id, _)| id != "*" && !only.contains(id));
            kept.append(&mut failed);
            failed = kept;
        }
        if failed.is_empty() {
            failures.remove(device);
        } else {
            failures.insert(device.to_owned(), failed);
        }
        drop(failures);
        self.forget();
        self.after_restore(device, result);
    }
    /// Whether `device` may have settings changed that its session has not restored.
    pub fn holds(&self, device: &str) -> bool {
        locked(&self.written).contains(device)
    }
    /// Stop the restore thread after its next generation check, before it queues the restore,
    /// until the sender is used or dropped. The receiver says it got there. For tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn hold_restore_after_check(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (reached, arrived) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        *locked(&self.window) = Some((reached, wait));
        (arrived, release)
    }
    /// How often `device` noted a write. For tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn writes_noted(&self, device: &str) -> u64 {
        self.generation(device)
    }
    /// Stop the restore thread until the returned sender is dropped. For tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn pause_restores(&self) -> mpsc::Sender<()> {
        let (resume, wait) = mpsc::channel();
        if let Some(restorer) = self.restorer.get() {
            let _ = restorer.send(Message::Pause(wait));
        }
        resume
    }
    /// Wait until every restore handed on so far has finished, at most `wait`.
    pub fn flush(&self, wait: Duration) -> bool {
        let Some(restorer) = self.restorer.get() else {
            return true;
        };
        let (ack, done) = mpsc::channel();
        restorer.send(Message::Flush(ack)).is_ok() && done.recv_timeout(wait).is_ok()
    }
}

fn restorer(inner: &Inner, worker: &Worker, messages: &mpsc::Receiver<Message>) {
    while let Ok(message) = messages.recv() {
        match message {
            Message::Restore(device, generation) => {
                // No write may note itself between the check and the queueing.
                let queued = {
                    let _queueing = locked(&inner.queueing);
                    if inner.generation(&device) != generation {
                        tracing::info!(
                            session = %device,
                            "a Radeon restore was skipped: the device wrote again after its session ended"
                        );
                        continue;
                    }
                    #[cfg(any(test, feature = "test-support"))]
                    if let Some((reached, release)) = locked(&inner.window).take() {
                        let _ = reached.send(());
                        let _ = release.recv();
                    }
                    worker.queue_restore(&device)
                };
                // The worker logs a restore that fails, with the setting ids, and retries it.
                let result = queued.and_then(RestoreTicket::wait);
                inner.record(&device, &result);
            }
            Message::Flush(ack) => {
                let _ = ack.send(());
            }
            #[cfg(any(test, feature = "test-support"))]
            Message::Pause(resume) => {
                let _ = resume.recv();
            }
        }
    }
}

/// Start the host's worker, with the helper-process backend, and attach it.
pub fn start(
    radeon: &Radeon,
    directory: &std::path::Path,
    driver: Driver,
) -> Result<(), BackendError> {
    let worker = butterpollo_win_graphics::radeon::worker::start_host_with(
        directory,
        driver,
        crate::win_bridge::user_launcher(),
    );
    adopt(radeon, driver, worker.map(WorkerRef::Host))
}

/// Record whose GPU the host found, even when its worker did not start: a feature that needs
/// the worker then says so instead of taking the PC for a Radeon one.
fn adopt(
    radeon: &Radeon,
    driver: Driver,
    worker: Result<WorkerRef, BackendError>,
) -> Result<(), BackendError> {
    let _ = radeon.driver.set(driver);
    radeon.attach(worker?);
    Ok(())
}

/// The panel, read at most once a second. The lock stays held through a read, so a burst of
/// requests shares one driver read. The revision moves when what the panel shows changes.
pub fn current_view(h: &crate::state::Host) -> (Arc<View>, u64) {
    let mut cache = locked(&h.radeon.cache);
    if let Some(reading) = cache.as_ref()
        && reading.at.elapsed() < CACHE
    {
        return (reading.view.clone(), reading.revision);
    }
    store_in(h, &mut cache, read_view(h))
}

/// Keep `view` as the newest reading, as a write that read its settings back does.
pub fn store(h: &crate::state::Host, view: View) -> (Arc<View>, u64) {
    let mut cache = locked(&h.radeon.cache);
    store_in(h, &mut cache, view)
}

fn store_in(h: &crate::state::Host, cache: &mut Option<Reading>, view: View) -> (Arc<View>, u64) {
    let view = Arc::new(view);
    let revision = {
        let mut counted = locked(&h.radeon.revision);
        if counted.1.as_deref() != Some(&*view) {
            counted.0 += 1;
            counted.1 = Some(view.clone());
        }
        counted.0
    };
    *cache = Some(Reading {
        at: Instant::now(),
        view: view.clone(),
        revision,
    });
    (view, revision)
}

fn empty(state: ControlState, reason: &str, message: impl Into<String>) -> View {
    View {
        state,
        reason: Some(reason.into()),
        message: Some(message.into()),
        gpus: vec![],
        labels: BTreeMap::new(),
    }
}

fn read_view(h: &crate::state::Host) -> View {
    let Some(worker) = h.radeon.worker() else {
        return empty(
            ControlState::Unsupported,
            "no_radeon",
            "This host has no driver settings controls.",
        );
    };
    let status = worker.status();
    if status.phase == Phase::Recovering {
        return empty(
            ControlState::TemporarilyUnavailable,
            "recovering",
            format!(
                "The host is putting back {} settings from an earlier run. Try again in a moment.",
                h.radeon.driver().name()
            ),
        );
    }
    let adapter = h
        .config
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get("adapter_name", "")
        .to_owned();
    match worker.panel(Some(&adapter), READ_WAIT) {
        Ok(Some(panel)) => panel_view(
            &panel,
            &status,
            &h.radeon.failed(&panel.pending),
            h.radeon.driver(),
        ),
        Ok(None) => match h.radeon.driver() {
            Driver::Radeon => empty(
                ControlState::Unsupported,
                "no_amd_gpu",
                "AMD's driver lists no Radeon GPU on this PC.",
            ),
            Driver::Nvidia => empty(
                ControlState::Unsupported,
                "no_nvidia_gpu",
                "This PC has no NVIDIA GPU.",
            ),
        },
        Err(error) => {
            let driver = h.radeon.driver();
            tracing::warn!(%error, driver = driver.name(), "native API: the driver settings could not be read");
            let reason = match driver {
                Driver::Radeon => "adlx_unavailable",
                Driver::Nvidia => "nvapi_unavailable",
            };
            empty(
                ControlState::TemporarilyUnavailable,
                reason,
                format!("The {} driver could not be read: {error}", driver.name()),
            )
        }
    }
}

/// The five states of the whole panel: the most useful one any setting has.
fn panel_state(settings: &[api::Setting]) -> ControlState {
    [
        ControlState::Configurable,
        ControlState::ReadOnly,
        ControlState::NeedsExternalSetup,
        ControlState::TemporarilyUnavailable,
    ]
    .into_iter()
    .find(|state| settings.iter().any(|setting| setting.state == *state))
    .unwrap_or(ControlState::Unsupported)
}

pub fn panel_view(
    panel: &Panel,
    status: &Status,
    failed: &BTreeMap<String, String>,
    driver: Driver,
) -> View {
    let gpu = panel.gpu.id;
    let settings: Vec<api::Setting> = panel
        .settings
        .iter()
        .filter_map(|setting| setting_of(setting, gpu, &panel.pending, failed, driver))
        .collect();
    let message = failed
        .get("*")
        .map(|why| {
            format!(
                "{} settings could not be put back: {why}. The host tries again.",
                driver.name()
            )
        })
        .or_else(|| {
            (status.phase == Phase::Degraded)
                .then(|| status.error.clone())
                .flatten()
        })
        .or_else(|| {
            (status.phase == Phase::Degraded && status.unrestored > 0 && !panel.pending.is_empty())
                .then(|| {
                    format!(
                        "{} {} settings from an earlier session could not be put back. The host tries again.",
                        status.unrestored,
                        driver.name()
                    )
                })
        });
    View {
        state: panel_state(&settings),
        reason: message.as_ref().map(|_| "restore_failed".into()),
        message,
        // The labels the wire settings dropped, for the couch menu's rows:
        // every setting the panel lists (actions have no row).
        labels: panel
            .settings
            .iter()
            .filter(|setting| setting.kind != model::Kind::Action)
            .map(|setting| (setting.id.to_owned(), setting.label.to_owned()))
            .collect(),
        gpus: vec![api::Gpu {
            id: gpu,
            name: panel.gpu.name.clone(),
            driver: panel.gpu.driver.clone(),
            settings,
        }],
    }
}

fn value_of(value: &model::Value) -> api::Value {
    match value {
        model::Value::Bool(on) => api::Value::Bool(*on),
        model::Value::Int(number) => api::Value::Integer(*number),
        model::Value::Choice(text) => api::Value::Choice(text.clone()),
    }
}

/// `on_unless_app_specifies` as a label: "On unless app specifies".
fn label_of(option: &str) -> String {
    let mut text = option.replace('_', " ");
    if let Some(first) = text.get(..1) {
        text = first.to_uppercase() + &text[1..];
    }
    text
}

/// One setting as the API shows it. Actions have no value and are not listed.
fn setting_of(
    setting: &model::Setting,
    gpu: i32,
    pending: &[Entry],
    failed: &BTreeMap<String, String>,
    driver: Driver,
) -> Option<api::Setting> {
    let kind = match setting.kind {
        model::Kind::Toggle => api::Kind::Toggle,
        model::Kind::Integer => api::Kind::Integer,
        model::Kind::Choice => api::Kind::Choice,
        model::Kind::Action => return None,
    };
    let state = match setting.state {
        model::State::Configurable => ControlState::Configurable,
        model::State::ReadOnly => ControlState::ReadOnly,
        model::State::NeedsExternalSetup => ControlState::NeedsExternalSetup,
        model::State::Unsupported => ControlState::Unsupported,
        model::State::TemporarilyUnavailable => ControlState::TemporarilyUnavailable,
    };
    // Unsupported and unavailable settings show nothing a client could mistake for a value.
    let shown = !matches!(
        state,
        ControlState::Unsupported | ControlState::TemporarilyUnavailable
    );
    let entry = pending
        .iter()
        .find(|entry| entry.gpu == gpu && entry.id == setting.id);
    let (reason, mut message) = match state {
        ControlState::NeedsExternalSetup => (
            Some("external_setup"),
            Some(match driver {
                Driver::Radeon => format!(
                    "{} needs a one-time setup in AMD Software: Adrenalin Edition.",
                    setting.label
                ),
                Driver::Nvidia => format!("{} needs a newer NVIDIA driver.", setting.label),
            }),
        ),
        ControlState::TemporarilyUnavailable => (
            Some("driver_busy"),
            Some("The driver is busy. Try again in a moment.".to_owned()),
        ),
        ControlState::ReadOnly => (Some("read_only"), None),
        _ => (None, None),
    };
    let mut reason = reason.map(String::from);
    if let (Some(entry), Some(why)) = (entry, failed.get(setting.id)) {
        reason = Some("restore_failed".into());
        message = Some(format!(
            "{} could not be put back to {}: {why}. The host tries again.",
            setting.label,
            entry.original.display()
        ));
    }
    Some(api::Setting {
        id: setting.id.into(),
        group: setting.group.into(),
        kind,
        state,
        value: setting.value.as_ref().filter(|_| shown).map(value_of),
        range: setting
            .range
            .filter(|_| shown && kind == api::Kind::Integer)
            .map(|range| api::Range {
                min: range.min,
                max: range.max,
                step: range.step,
            }),
        options: if shown {
            setting
                .options
                .iter()
                .map(|option| api::Choice {
                    value: option.value.clone(),
                    label: label_of(&option.value),
                })
                .collect()
        } else {
            vec![]
        },
        unit: setting.unit.filter(|_| shown).map(String::from),
        restore: entry.map(|entry| api::Restore {
            original: value_of(&entry.original),
            written: value_of(&entry.written),
        }),
        reason,
        message,
    })
}
