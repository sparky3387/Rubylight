//! Worker-side clipboard privacy watch and separate opt-in two-session test.
//!
//! [`ClipboardPrivacyWatch`] runs inside an active, verified limited RDP child
//! worker on the live `WinSta0\Default` input desktop. Before reading clipboard
//! settings, it starts a dedicated WinRT UI thread that subscribes to
//! `Windows.ApplicationModel.DataTransfer.Clipboard::{HistoryEnabledChanged,
//! RoamingEnabledChanged}`. It then verifies repeatedly—bracketed by
//! [`WorkerIdentity::recheck`] before and after each check—that both
//! `IsHistoryEnabled` and `IsRoamingEnabled` are positively `false` with no
//! notifications, drift, or query uncertainty.
//!
//! Any notification, transient toggle, setting drift, unknown query result,
//! worker recheck failure, or wrong-thread call permanently invalidates the
//! watch. Dropping the watch revokes both subscriptions before uninitializing
//! WinRT/COM on that UI thread. The caller retains its audio apartment.
//!
//! The read-only watch is diagnostic evidence only. It never proves
//! clipboard isolation, exclusivity, absence of leakage, or workstation
//! authorization. It strictly never reads clipboard data, titles, formats, or
//! owners, never calls `OpenClipboard`, never writes or clears the clipboard,
//! installs no hooks, makes no OS changes, and emits no logs or error details
//! that could leak identifiers or clipboard state.

pub(super) mod bridge;
mod marker;
mod monitor;

pub use marker::DiagnosticMarker;

use crate::workstation::identity::{SettingsWorker, WatchRole, WorkerIdentity, WorkerObservation};
use anyhow::Result;
use butterpollo_media_policy::workstation::playback::PlaybackInvalidator;
use monitor::SettingsMonitor;
use std::{
    cell::RefCell,
    marker::PhantomData,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread::ThreadId,
};
use windows::{
    ApplicationModel::DataTransfer::Clipboard,
    Foundation::EventHandler,
    Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize},
    core::IInspectable,
};

/// Content-free diagnostic labels for a clipboard privacy watch refusal.
///
/// Each label identifies only the locally assigned failure stage. Unknown
/// errors map to [`Self::Unknown`]; no OS error, worker detail, identifier,
/// metadata or clipboard content is ever included.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipboardRefusal {
    WorkerIdentity,
    Runtime,
    HistorySubscription,
    RoamingSubscription,
    InvalidSubscriptionToken,
    SettingsQueryUnavailable,
    HistoryEnabled,
    RoamingEnabled,
    Notification,
    Drift,
    WrongThread,
    Invalid,
    Unknown,
}

impl ClipboardRefusal {
    /// Fixed local label for this refusal.
    pub fn code(self) -> &'static str {
        match self {
            Self::WorkerIdentity => "worker_identity",
            Self::Runtime => "runtime",
            Self::HistorySubscription => "history_subscription",
            Self::RoamingSubscription => "roaming_subscription",
            Self::InvalidSubscriptionToken => "invalid_subscription_token",
            Self::SettingsQueryUnavailable => "settings_query_unavailable",
            Self::HistoryEnabled => "history_enabled",
            Self::RoamingEnabled => "roaming_enabled",
            Self::Notification => "notification",
            Self::Drift => "drift",
            Self::WrongThread => "wrong_thread",
            Self::Invalid => "invalid",
            Self::Unknown => "unknown",
        }
    }

    /// Return only a locally typed refusal stage; unknown errors are generic.
    pub fn classify(error: &anyhow::Error) -> Self {
        error
            .downcast_ref::<Self>()
            .copied()
            .unwrap_or(Self::Unknown)
    }
}

impl std::fmt::Display for ClipboardRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "workstation clipboard privacy check failed at {}",
            self.code()
        )
    }
}

impl std::error::Error for ClipboardRefusal {}

fn refuse(refusal: ClipboardRefusal, message: &'static str) -> anyhow::Error {
    anyhow::Error::new(refusal).context(message)
}

fn require(condition: bool, refusal: ClipboardRefusal, message: &'static str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(refuse(refusal, message))
    }
}

fn worker_refusal(error: anyhow::Error) -> anyhow::Error {
    error.context(ClipboardRefusal::WorkerIdentity)
}

fn read_refusal(error: anyhow::Error) -> anyhow::Error {
    if ClipboardRefusal::classify(&error) == ClipboardRefusal::Unknown {
        error.context(ClipboardRefusal::SettingsQueryUnavailable)
    } else {
        error
    }
}

/// Opaque read-only worker-side watch confirming that Windows clipboard history
/// and clipboard roaming remain disabled without notifications.
///
/// Retain and call [`Self::recheck`] on the same thread that called
/// [`Self::acquire`]. Success confirms only that the verified worker stayed
/// valid and that `IsHistoryEnabled` and `IsRoamingEnabled` remained `false`
/// without notifications or query errors; it never proves clipboard isolation
/// or authorizes workstation use.
pub struct ClipboardPrivacyWatch {
    owner: ThreadId,
    worker: SettingsWorker,
    state: RefCell<ClipboardWatchCore>,
    events: Arc<AtomicU64>,
    monitor: SettingsMonitor,
    _not_send: PhantomData<Rc<()>>,
}

impl ClipboardPrivacyWatch {
    /// Verify the limited RDP worker on the live default desktop, initialize
    /// WinRT/COM on a dedicated thread, subscribe to `HistoryEnabledChanged` and
    /// `RoamingEnabledChanged` before initial reads, and confirm repeatedly
    /// that both `IsHistoryEnabled` and `IsRoamingEnabled` are `false` with no
    /// notifications and a still-valid worker.
    pub fn acquire(worker: &WorkerIdentity) -> Result<Self> {
        Self::start(SettingsWorker::Verified(worker.clone()), None)
    }

    pub(crate) fn acquire_watched(
        worker: &WorkerIdentity,
        invalidate: PlaybackInvalidator,
    ) -> Result<Self> {
        Self::start(SettingsWorker::Verified(worker.clone()), Some(invalidate))
    }

    /// Probe settings only. This watch cannot be used for a worker feed.
    pub fn observe(worker: &WorkerObservation) -> Result<Self> {
        Self::start(SettingsWorker::Diagnostic(worker.clone()), None)
    }

    fn start(worker: SettingsWorker, invalidate: Option<PlaybackInvalidator>) -> Result<Self> {
        worker.recheck().map_err(worker_refusal)?;
        let owner = std::thread::current().id();
        let events = Arc::new(AtomicU64::new(0));
        let monitor = SettingsMonitor::start_watched(&events, invalidate.clone())?;
        let state = run_acquire(&events, || worker.recheck(), || monitor.read())?;
        monitor.verified(std::time::Instant::now())?;
        Ok(Self {
            owner,
            worker,
            state: RefCell::new(state),
            events,
            monitor,
            _not_send: PhantomData,
        })
    }

    /// Fast rejection between full worker checks. A notification remains
    /// disqualifying even if both settings are disabled again immediately.
    pub(crate) fn unchanged(&self) -> bool {
        watch_unchanged(
            self.worker.role(),
            WatchRole::VerifiedFeed,
            self.owner,
            std::thread::current().id(),
            || self.monitor.healthy(),
            &self.events,
            &self.state,
        )
    }

    /// Fast read-only notification check for a diagnostic watch on its
    /// acquiring thread. Intended only to bracket fresh full [`Self::recheck`]
    /// calls; a quiet notification counter never proves clipboard state or
    /// grants authority.
    pub fn diagnostic_unchanged(&self) -> bool {
        watch_unchanged(
            self.worker.role(),
            WatchRole::Diagnostic,
            self.owner,
            std::thread::current().id(),
            || self.monitor.healthy(),
            &self.events,
            &self.state,
        )
    }

    /// Re-verify the limited RDP worker before and after re-reading
    /// `IsHistoryEnabled` and `IsRoamingEnabled` and checking the notification
    /// counter. Any notification, drift, unknown setting state, worker failure,
    /// or wrong-thread call permanently invalidates this watch.
    pub fn recheck(&self) -> Result<()> {
        let mut state = self.state.borrow_mut();
        run_recheck(
            self.owner,
            std::thread::current().id(),
            &mut state,
            &self.events,
            || self.worker.recheck(),
            || self.monitor.read(),
        )?;
        self.monitor.verified(std::time::Instant::now())
    }

    /// Only for non-content feed operations bracketed by live worker checks.
    /// A slow or idle monitor must complete fresh reads synchronously.
    /// Clipboard content operations always use `recheck` under their lock.
    pub(in crate::workstation) fn maintain_feed(&self) -> Result<()> {
        if !self.unchanged() {
            return Err(refuse(ClipboardRefusal::Invalid, "clipboard watch lost"));
        }
        if !self.monitor.recent()? {
            self.recheck()?;
        }
        require(
            self.unchanged(),
            ClipboardRefusal::Invalid,
            "clipboard watch lost",
        )
    }
}

/// Initializes the Windows Runtime and its paired single-threaded COM apartment
/// on the acquiring thread and balances it on drop on that same thread.
struct WinRtGuard {
    owner: ThreadId,
    _not_send: PhantomData<Rc<()>>,
}

impl WinRtGuard {
    fn new(owner: ThreadId) -> Result<Self> {
        // SAFETY: `RoInitialize` takes no pointers and initializes both WinRT
        // and COM in the single-threaded apartment on this thread. Both `S_OK`
        // and `S_FALSE` return `Ok(())` and must be balanced by one
        // `RoUninitialize` call on the same thread.
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.map_err(|_| {
            refuse(
                ClipboardRefusal::Runtime,
                "cannot initialize Windows Runtime for clipboard privacy watch",
            )
        })?;
        Ok(Self {
            owner,
            _not_send: PhantomData,
        })
    }
}

impl Drop for WinRtGuard {
    fn drop(&mut self) {
        if std::thread::current().id() == self.owner {
            // SAFETY: `WinRtGuard` is `!Send` and `!Sync`, and is constructed
            // only after a successful `RoInitialize` on `self.owner`. All event
            // subscriptions drop before this guard.
            unsafe {
                RoUninitialize();
            }
        }
    }
}

struct SubscriptionGuard<R: FnOnce(i64)> {
    owner: ThreadId,
    token: i64,
    revoke: Option<R>,
    _not_send: PhantomData<Rc<()>>,
}

impl<R: FnOnce(i64)> SubscriptionGuard<R> {
    fn new(owner: ThreadId, token: i64, revoke: R) -> Result<Self> {
        if token == 0 {
            return Err(refuse(
                ClipboardRefusal::InvalidSubscriptionToken,
                "clipboard privacy notification registration returned an invalid token",
            ));
        }
        Ok(Self {
            owner,
            token,
            revoke: Some(revoke),
            _not_send: PhantomData,
        })
    }
}

impl<R: FnOnce(i64)> Drop for SubscriptionGuard<R> {
    fn drop(&mut self) {
        if std::thread::current().id() == self.owner
            && let Some(revoke) = self.revoke.take()
        {
            revoke(self.token);
        }
    }
}

struct ClipboardSubscriptions {
    // Revoked in reverse subscription order while WinRT/COM is active.
    _roaming: SubscriptionGuard<fn(i64)>,
    _history: SubscriptionGuard<fn(i64)>,
}

fn revoke_history_enabled_changed(token: i64) {
    let _ = Clipboard::RemoveHistoryEnabledChanged(token);
}

fn revoke_roaming_enabled_changed(token: i64) {
    let _ = Clipboard::RemoveRoamingEnabledChanged(token);
}

impl ClipboardSubscriptions {
    fn subscribe(
        owner: ThreadId,
        events: &Arc<AtomicU64>,
        invalidate: Option<PlaybackInvalidator>,
    ) -> Result<Self> {
        let history_events = Arc::clone(events);
        let history_invalidate = invalidate.clone();
        let history_handler = EventHandler::<IInspectable>::new(move |_, _| {
            history_events.fetch_add(1, Ordering::SeqCst);
            if let Some(invalidate) = &history_invalidate {
                invalidate.invalidate();
            }
            Ok(())
        });
        let history_token = Clipboard::HistoryEnabledChanged(&history_handler).map_err(|_| {
            refuse(
                ClipboardRefusal::HistorySubscription,
                "cannot subscribe to clipboard history privacy notifications",
            )
        })?;
        let history = SubscriptionGuard::<fn(i64)>::new(
            owner,
            history_token,
            revoke_history_enabled_changed,
        )?;

        let roaming_events = Arc::clone(events);
        let roaming_handler = EventHandler::<IInspectable>::new(move |_, _| {
            roaming_events.fetch_add(1, Ordering::SeqCst);
            if let Some(invalidate) = &invalidate {
                invalidate.invalidate();
            }
            Ok(())
        });
        let roaming_token = Clipboard::RoamingEnabledChanged(&roaming_handler).map_err(|_| {
            refuse(
                ClipboardRefusal::RoamingSubscription,
                "cannot subscribe to clipboard roaming privacy notifications",
            )
        })?;
        let roaming = SubscriptionGuard::<fn(i64)>::new(
            owner,
            roaming_token,
            revoke_roaming_enabled_changed,
        )?;

        Ok(Self {
            _roaming: roaming,
            _history: history,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingState {
    Disabled,
    Enabled,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClipboardPrivacySnapshot {
    history: SettingState,
    roaming: SettingState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ClipboardWatchCore {
    baseline: ClipboardPrivacySnapshot,
    events: u64,
    invalid: bool,
}

impl ClipboardWatchCore {
    fn new(baseline: ClipboardPrivacySnapshot, events: u64) -> Result<Self> {
        validate_snapshot(baseline)?;
        Ok(Self {
            baseline,
            events,
            invalid: false,
        })
    }

    fn events(&self) -> u64 {
        self.events
    }

    fn is_invalid(&self) -> bool {
        self.invalid
    }

    fn invalidate(&mut self) {
        self.invalid = true;
    }

    fn verify(&mut self, snapshot: ClipboardPrivacySnapshot, events: u64) -> Result<()> {
        let result = (|| -> Result<()> {
            require(
                !self.invalid,
                ClipboardRefusal::Invalid,
                "workstation clipboard privacy watch is no longer valid",
            )?;
            require(
                events == self.events,
                ClipboardRefusal::Notification,
                "clipboard privacy notifications changed since watch acquisition",
            )?;
            validate_snapshot(snapshot)?;
            require(
                snapshot == self.baseline,
                ClipboardRefusal::Drift,
                "clipboard privacy state changed since watch acquisition",
            )?;
            Ok(())
        })();
        if result.is_err() {
            self.invalid = true;
        }
        result
    }
}

fn watch_unchanged(
    actual_role: WatchRole,
    expected_role: WatchRole,
    owner: ThreadId,
    current_thread: ThreadId,
    monitor_healthy: impl FnOnce() -> bool,
    events: &AtomicU64,
    state: &RefCell<ClipboardWatchCore>,
) -> bool {
    actual_role == expected_role
        && owner == current_thread
        && monitor_healthy()
        && events.load(Ordering::SeqCst) == 0
        && state
            .try_borrow()
            .is_ok_and(|state| !state.is_invalid() && state.events() == 0)
}

fn validate_snapshot(snapshot: ClipboardPrivacySnapshot) -> Result<()> {
    match snapshot.history {
        SettingState::Disabled => {}
        SettingState::Enabled => {
            return Err(refuse(
                ClipboardRefusal::HistoryEnabled,
                "workstation clipboard privacy watch requires clipboard history to be disabled",
            ));
        }
        SettingState::Unknown => {
            return Err(refuse(
                ClipboardRefusal::SettingsQueryUnavailable,
                "workstation clipboard history privacy state is unavailable",
            ));
        }
    }
    match snapshot.roaming {
        SettingState::Disabled => {}
        SettingState::Enabled => {
            return Err(refuse(
                ClipboardRefusal::RoamingEnabled,
                "workstation clipboard privacy watch requires clipboard roaming to be disabled",
            ));
        }
        SettingState::Unknown => {
            return Err(refuse(
                ClipboardRefusal::SettingsQueryUnavailable,
                "workstation clipboard roaming privacy state is unavailable",
            ));
        }
    }
    Ok(())
}

fn run_acquire(
    events: &AtomicU64,
    mut recheck_worker: impl FnMut() -> Result<()>,
    read: impl FnMut() -> Result<ClipboardPrivacySnapshot>,
) -> Result<ClipboardWatchCore> {
    // Any notification during registration or bracketing reads is a change.
    let baseline_events = 0;
    require(
        events.load(Ordering::SeqCst) == baseline_events,
        ClipboardRefusal::Notification,
        "clipboard privacy notifications changed during watch acquisition",
    )?;
    recheck_worker().map_err(worker_refusal)?;
    let snapshot = stable_snapshot(events, baseline_events, read)?;
    let core = ClipboardWatchCore::new(snapshot, baseline_events)?;
    recheck_worker().map_err(worker_refusal)?;
    require(
        events.load(Ordering::SeqCst) == baseline_events,
        ClipboardRefusal::Notification,
        "clipboard privacy notifications changed during watch acquisition",
    )?;
    Ok(core)
}

fn run_recheck(
    owner: ThreadId,
    current_thread: ThreadId,
    state: &mut ClipboardWatchCore,
    events: &AtomicU64,
    mut recheck_worker: impl FnMut() -> Result<()>,
    read: impl FnMut() -> Result<ClipboardPrivacySnapshot>,
) -> Result<()> {
    if current_thread != owner {
        state.invalidate();
        return Err(refuse(
            ClipboardRefusal::WrongThread,
            "workstation clipboard privacy watch must be rechecked on its acquiring thread",
        ));
    }
    require(
        !state.is_invalid(),
        ClipboardRefusal::Invalid,
        "workstation clipboard privacy watch is no longer valid",
    )?;
    let result = (|| -> Result<()> {
        let expected_events = state.events();
        require(
            events.load(Ordering::SeqCst) == expected_events,
            ClipboardRefusal::Notification,
            "clipboard privacy notifications changed since watch acquisition",
        )?;
        recheck_worker().map_err(worker_refusal)?;
        let snapshot = stable_snapshot(events, expected_events, read)?;
        let observed_events = events.load(Ordering::SeqCst);
        state.verify(snapshot, observed_events)?;
        recheck_worker().map_err(worker_refusal)?;
        require(
            events.load(Ordering::SeqCst) == expected_events,
            ClipboardRefusal::Notification,
            "clipboard privacy notifications changed during recheck",
        )?;
        Ok(())
    })();
    if result.is_err() {
        state.invalidate();
    }
    result
}

fn stable_snapshot(
    events: &AtomicU64,
    expected: u64,
    mut read: impl FnMut() -> Result<ClipboardPrivacySnapshot>,
) -> Result<ClipboardPrivacySnapshot> {
    require(
        events.load(Ordering::SeqCst) == expected,
        ClipboardRefusal::Notification,
        "clipboard privacy notifications changed since watch acquisition",
    )?;
    let first = read().map_err(read_refusal)?;
    validate_snapshot(first)?;
    require(
        events.load(Ordering::SeqCst) == expected,
        ClipboardRefusal::Notification,
        "clipboard privacy notifications changed during check",
    )?;
    let second = read().map_err(read_refusal)?;
    validate_snapshot(second)?;
    require(
        events.load(Ordering::SeqCst) == expected,
        ClipboardRefusal::Notification,
        "clipboard privacy notifications changed during check",
    )?;
    require(
        first == second,
        ClipboardRefusal::Drift,
        "clipboard privacy state changed during check",
    )?;
    Ok(first)
}

fn read_setting(query: impl FnOnce() -> windows::core::Result<bool>) -> SettingState {
    match query() {
        Ok(false) => SettingState::Disabled,
        Ok(true) => SettingState::Enabled,
        Err(_) => SettingState::Unknown,
    }
}

fn read_snapshot_with(
    read_history: impl FnMut() -> SettingState,
    read_roaming: impl FnMut() -> SettingState,
) -> Result<ClipboardPrivacySnapshot> {
    let snapshot = read_consistent_settings(read_history, read_roaming)?;
    validate_snapshot(snapshot)?;
    Ok(snapshot)
}

fn read_consistent_settings(
    mut read_history: impl FnMut() -> SettingState,
    mut read_roaming: impl FnMut() -> SettingState,
) -> Result<ClipboardPrivacySnapshot> {
    let history_before = read_history();
    let roaming_before = read_roaming();
    let history_after = read_history();
    let roaming_after = read_roaming();
    require(
        history_before == history_after,
        ClipboardRefusal::Drift,
        "clipboard history privacy state changed during check",
    )?;
    require(
        roaming_before == roaming_after,
        ClipboardRefusal::Drift,
        "clipboard roaming privacy state changed during check",
    )?;
    Ok(ClipboardPrivacySnapshot {
        history: history_before,
        roaming: roaming_before,
    })
}

fn read_snapshot() -> Result<ClipboardPrivacySnapshot> {
    read_snapshot_with(
        || read_setting(Clipboard::IsHistoryEnabled),
        || read_setting(Clipboard::IsRoamingEnabled),
    )
}

/// Only for the paired input diagnostic, which never accesses the clipboard.
/// Proves stability of the two settings, including when enabled. Deliberately
/// separate from the disabled-settings guard required for markers and feeds.
pub struct InputSettingsWatch {
    worker: WorkerObservation,
    events: Arc<AtomicU64>,
    monitor: SettingsMonitor,
    baseline: ClipboardPrivacySnapshot,
    invalid: std::cell::Cell<bool>,
    _not_send: PhantomData<Rc<()>>,
}

fn known_settings(snapshot: ClipboardPrivacySnapshot) -> Result<ClipboardPrivacySnapshot> {
    require(
        ![snapshot.history, snapshot.roaming].contains(&SettingState::Unknown),
        ClipboardRefusal::SettingsQueryUnavailable,
        "input trial cannot verify clipboard settings",
    )?;
    Ok(snapshot)
}

impl InputSettingsWatch {
    pub fn observe(worker: &WorkerObservation) -> Result<Self> {
        worker.recheck().map_err(worker_refusal)?;
        let events = Arc::new(AtomicU64::new(0));
        let monitor = SettingsMonitor::spawn(Arc::clone(&events), || {
            known_settings(read_consistent_settings(
                || read_setting(Clipboard::IsHistoryEnabled),
                || read_setting(Clipboard::IsRoamingEnabled),
            )?)
        })?;
        let baseline = monitor.read()?;
        let watch = Self {
            worker: worker.clone(),
            events,
            monitor,
            baseline,
            invalid: std::cell::Cell::new(false),
            _not_send: PhantomData,
        };
        watch.recheck()?;
        Ok(watch)
    }

    pub fn diagnostic_unchanged(&self) -> bool {
        !self.invalid.get() && self.monitor.healthy() && self.events.load(Ordering::SeqCst) == 0
    }

    pub fn recheck(&self) -> Result<()> {
        require(
            self.diagnostic_unchanged(),
            ClipboardRefusal::Notification,
            "input settings watch retired",
        )?;
        self.invalid.set(true);
        self.worker.recheck().map_err(worker_refusal)?;
        require(
            self.monitor.read()? == self.baseline,
            ClipboardRefusal::Drift,
            "input settings changed",
        )?;
        self.worker.recheck().map_err(worker_refusal)?;
        require(
            self.monitor.healthy() && self.events.load(Ordering::SeqCst) == 0,
            ClipboardRefusal::Notification,
            "input settings watch changed",
        )?;
        self.invalid.set(false);
        Ok(())
    }
}

#[cfg(test)]
mod interactive;

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;
    use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL, E_INVALIDARG};

    fn disabled_snapshot() -> ClipboardPrivacySnapshot {
        ClipboardPrivacySnapshot {
            history: SettingState::Disabled,
            roaming: SettingState::Disabled,
        }
    }

    fn classified<T>(result: Result<T>) -> ClipboardRefusal {
        let error = result
            .err()
            .expect("expected a clipboard privacy watch refusal");
        ClipboardRefusal::classify(&error)
    }

    #[test]
    fn input_only_stability_cannot_authorize_clipboard_access() {
        use SettingState::*;
        for history in [Disabled, Enabled, Unknown] {
            for roaming in [Disabled, Enabled, Unknown] {
                let pair = ClipboardPrivacySnapshot { history, roaming };
                assert_eq!(
                    known_settings(pair).is_ok(),
                    history != Unknown && roaming != Unknown
                );
                assert_eq!(
                    read_snapshot_with(|| history, || roaming).is_ok(),
                    pair == disabled_snapshot()
                );
                assert_eq!(
                    ClipboardWatchCore::new(pair, 0).is_ok(),
                    pair == disabled_snapshot()
                );
            }
        }
        let mut history = [Enabled, Disabled].into_iter();
        assert_eq!(
            classified(read_consistent_settings(
                || history.next().unwrap(),
                || Enabled
            )),
            ClipboardRefusal::Drift
        );
    }

    #[test]
    fn accepts_repeated_disabled_checks_and_brackets_worker_rechecks() {
        let base = disabled_snapshot();
        let mut core = ClipboardWatchCore::new(base, 0).unwrap();
        assert!(core.verify(base, 0).is_ok());
        assert!(core.verify(base, 0).is_ok());
        assert!(!core.is_invalid());

        let events = AtomicU64::new(0);
        let mut worker_checks = 0;
        let mut history_reads = 0;
        let mut roaming_reads = 0;
        let mut watch = run_acquire(
            &events,
            || {
                worker_checks += 1;
                Ok(())
            },
            || {
                read_snapshot_with(
                    || {
                        history_reads += 1;
                        SettingState::Disabled
                    },
                    || {
                        roaming_reads += 1;
                        SettingState::Disabled
                    },
                )
            },
        )
        .unwrap();
        assert_eq!(worker_checks, 2);
        assert_eq!(history_reads, 4);
        assert_eq!(roaming_reads, 4);

        let owner = std::thread::current().id();
        for round in 1..=3 {
            assert!(
                run_recheck(
                    owner,
                    owner,
                    &mut watch,
                    &events,
                    || {
                        worker_checks += 1;
                        Ok(())
                    },
                    || {
                        read_snapshot_with(
                            || {
                                history_reads += 1;
                                SettingState::Disabled
                            },
                            || {
                                roaming_reads += 1;
                                SettingState::Disabled
                            },
                        )
                    },
                )
                .is_ok()
            );
            assert_eq!(worker_checks, 2 + round * 2);
            assert_eq!(history_reads, 4 + round * 4);
            assert_eq!(roaming_reads, 4 + round * 4);
        }
    }

    #[test]
    fn read_setting_distinguishes_disabled_enabled_and_unknown_errors() {
        assert_eq!(read_setting(|| Ok(false)), SettingState::Disabled);
        assert_eq!(read_setting(|| Ok(true)), SettingState::Enabled);
        for code in [E_ACCESSDENIED, E_FAIL, E_INVALIDARG] {
            assert_eq!(
                read_setting(|| Err(windows::core::Error::from_hresult(code))),
                SettingState::Unknown
            );
        }
    }

    #[test]
    fn rejects_enabled_or_unknown_history_or_roaming_and_stays_sticky() {
        let owner = std::thread::current().id();
        let events = AtomicU64::new(0);
        let invalid_cases = [
            ClipboardPrivacySnapshot {
                history: SettingState::Enabled,
                roaming: SettingState::Disabled,
            },
            ClipboardPrivacySnapshot {
                history: SettingState::Disabled,
                roaming: SettingState::Enabled,
            },
            ClipboardPrivacySnapshot {
                history: SettingState::Enabled,
                roaming: SettingState::Enabled,
            },
            ClipboardPrivacySnapshot {
                history: SettingState::Unknown,
                roaming: SettingState::Disabled,
            },
            ClipboardPrivacySnapshot {
                history: SettingState::Disabled,
                roaming: SettingState::Unknown,
            },
            ClipboardPrivacySnapshot {
                history: SettingState::Unknown,
                roaming: SettingState::Unknown,
            },
            ClipboardPrivacySnapshot {
                history: SettingState::Enabled,
                roaming: SettingState::Unknown,
            },
            ClipboardPrivacySnapshot {
                history: SettingState::Unknown,
                roaming: SettingState::Enabled,
            },
        ];

        for bad in invalid_cases {
            assert!(validate_snapshot(bad).is_err());
            assert!(ClipboardWatchCore::new(bad, 0).is_err());
            assert!(run_acquire(&events, || Ok(()), || Ok(bad)).is_err());

            // Even with zero notifications (lost notification), observing an
            // enabled or unknown state during recheck permanently invalidates.
            let mut watch = ClipboardWatchCore::new(disabled_snapshot(), 0).unwrap();
            assert!(run_recheck(owner, owner, &mut watch, &events, || Ok(()), || Ok(bad)).is_err());
            assert!(watch.is_invalid());
            assert!(
                run_recheck(
                    owner,
                    owner,
                    &mut watch,
                    &events,
                    || Ok(()),
                    || Ok(disabled_snapshot()),
                )
                .is_err(),
                "returning to disabled must not revive an invalidated watch"
            );
        }
    }

    #[test]
    fn lost_notifications_and_bracketing_drift_invalidate_and_stay_sticky() {
        let owner = std::thread::current().id();
        let events = AtomicU64::new(0);

        // Lost notification: first read disabled, second read drifted or unknown.
        for second_state in [
            ClipboardPrivacySnapshot {
                history: SettingState::Enabled,
                roaming: SettingState::Disabled,
            },
            ClipboardPrivacySnapshot {
                history: SettingState::Disabled,
                roaming: SettingState::Enabled,
            },
            ClipboardPrivacySnapshot {
                history: SettingState::Unknown,
                roaming: SettingState::Disabled,
            },
            ClipboardPrivacySnapshot {
                history: SettingState::Disabled,
                roaming: SettingState::Unknown,
            },
        ] {
            let mut reads = 0;
            let acquire_drift = run_acquire(
                &events,
                || Ok(()),
                || {
                    reads += 1;
                    Ok(if reads == 1 {
                        disabled_snapshot()
                    } else {
                        second_state
                    })
                },
            );
            assert!(acquire_drift.is_err());
            assert_eq!(reads, 2);

            let mut watch = ClipboardWatchCore::new(disabled_snapshot(), 0).unwrap();
            let mut recheck_reads = 0;
            assert!(
                run_recheck(
                    owner,
                    owner,
                    &mut watch,
                    &events,
                    || Ok(()),
                    || {
                        recheck_reads += 1;
                        Ok(if recheck_reads == 1 {
                            disabled_snapshot()
                        } else {
                            second_state
                        })
                    },
                )
                .is_err()
            );
            assert!(watch.is_invalid());
            assert!(
                run_recheck(
                    owner,
                    owner,
                    &mut watch,
                    &events,
                    || Ok(()),
                    || Ok(disabled_snapshot()),
                )
                .is_err()
            );
        }

        // Lost notification with intra-snapshot drift between before/after reads.
        let mut history_calls = 0;
        let history_flip = read_snapshot_with(
            || {
                history_calls += 1;
                if history_calls == 1 {
                    SettingState::Disabled
                } else {
                    SettingState::Enabled
                }
            },
            || SettingState::Disabled,
        );
        assert!(history_flip.is_err());

        let mut roaming_calls = 0;
        let roaming_flip = read_snapshot_with(
            || SettingState::Disabled,
            || {
                roaming_calls += 1;
                if roaming_calls == 1 {
                    SettingState::Disabled
                } else {
                    SettingState::Unknown
                }
            },
        );
        assert!(roaming_flip.is_err());

        // Intra-snapshot drift during recheck is sticky.
        let mut watch = ClipboardWatchCore::new(disabled_snapshot(), 0).unwrap();
        let mut calls = 0;
        assert!(
            run_recheck(
                owner,
                owner,
                &mut watch,
                &events,
                || Ok(()),
                || {
                    read_snapshot_with(
                        || {
                            calls += 1;
                            if calls == 2 {
                                SettingState::Enabled
                            } else {
                                SettingState::Disabled
                            }
                        },
                        || SettingState::Disabled,
                    )
                },
            )
            .is_err()
        );
        assert!(watch.is_invalid());
        assert!(
            run_recheck(
                owner,
                owner,
                &mut watch,
                &events,
                || Ok(()),
                || Ok(disabled_snapshot()),
            )
            .is_err()
        );
    }

    #[test]
    fn transient_notifications_before_during_and_between_checks_stay_sticky() {
        let base = disabled_snapshot();
        let owner = std::thread::current().id();

        // Notification already arrived during registration before initial reads.
        let pre_event = AtomicU64::new(1);
        let mut worker_calls = 0;
        let mut reads = 0;
        assert!(
            run_acquire(
                &pre_event,
                || {
                    worker_calls += 1;
                    Ok(())
                },
                || {
                    reads += 1;
                    Ok(base)
                },
            )
            .is_err()
        );
        assert_eq!(worker_calls, 0);
        assert_eq!(reads, 0);

        // Notification arriving during the first read aborts before the second.
        let events = AtomicU64::new(0);
        let mut reads = 0;
        let between_reads = stable_snapshot(&events, 0, || {
            reads += 1;
            if reads == 1 {
                events.fetch_add(1, Ordering::SeqCst);
            }
            Ok(base)
        });
        assert!(between_reads.is_err());
        assert_eq!(reads, 1);

        // Notification arriving during the second read fails acquire.
        let events = AtomicU64::new(0);
        let mut reads = 0;
        let during_second = stable_snapshot(&events, 0, || {
            reads += 1;
            if reads == 2 {
                events.fetch_add(1, Ordering::SeqCst);
            }
            Ok(base)
        });
        assert!(during_second.is_err());
        assert_eq!(reads, 2);

        // Notification arriving during post-read worker recheck fails acquire.
        let events = AtomicU64::new(0);
        let mut calls = 0;
        let late_acquire_event = run_acquire(
            &events,
            || {
                calls += 1;
                if calls == 2 {
                    events.fetch_add(1, Ordering::SeqCst);
                }
                Ok(())
            },
            || Ok(base),
        );
        assert!(late_acquire_event.is_err());

        // Transient enable+disable between acquire and recheck: both settings
        // read Disabled again, but two notifications fired -> sticky failure.
        let mut watch = ClipboardWatchCore::new(base, 0).unwrap();
        let events = AtomicU64::new(2);
        let mut reads = 0;
        assert!(
            run_recheck(
                owner,
                owner,
                &mut watch,
                &events,
                || Ok(()),
                || {
                    reads += 1;
                    Ok(base)
                },
            )
            .is_err()
        );
        assert_eq!(reads, 0);
        assert!(watch.is_invalid());
        assert!(watch.verify(base, 0).is_err());

        // Notification arriving during post-read worker check of recheck is sticky.
        let mut watch = ClipboardWatchCore::new(base, 0).unwrap();
        let events = AtomicU64::new(0);
        let mut calls = 0;
        assert!(
            run_recheck(
                owner,
                owner,
                &mut watch,
                &events,
                || {
                    calls += 1;
                    if calls == 2 {
                        events.fetch_add(1, Ordering::SeqCst);
                    }
                    Ok(())
                },
                || Ok(base),
            )
            .is_err()
        );
        assert!(watch.is_invalid());
        let clean_events = AtomicU64::new(0);
        assert!(
            run_recheck(
                owner,
                owner,
                &mut watch,
                &clean_events,
                || Ok(()),
                || Ok(base),
            )
            .is_err()
        );
    }

    #[test]
    fn worker_invalidation_read_error_and_wrong_thread_permanently_invalidate() {
        let base = disabled_snapshot();
        let owner = std::thread::current().id();
        let other = std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap();
        let events = AtomicU64::new(0);

        // Pre-read worker failure in acquire never reads clipboard settings.
        let mut reads = 0;
        assert!(
            run_acquire(
                &events,
                || bail!("worker lost"),
                || {
                    reads += 1;
                    Ok(base)
                },
            )
            .is_err()
        );
        assert_eq!(reads, 0);

        // Post-read worker failure in acquire fails.
        let mut calls = 0;
        assert!(
            run_acquire(
                &events,
                || {
                    calls += 1;
                    if calls == 2 {
                        bail!("worker desktop lost");
                    }
                    Ok(())
                },
                || Ok(base),
            )
            .is_err()
        );

        // Pre-read worker failure in recheck is sticky.
        let mut watch = ClipboardWatchCore::new(base, 0).unwrap();
        assert!(
            run_recheck(
                owner,
                owner,
                &mut watch,
                &events,
                || bail!("worker desktop lost"),
                || Ok(base),
            )
            .is_err()
        );
        assert!(watch.is_invalid());
        assert!(run_recheck(owner, owner, &mut watch, &events, || Ok(()), || Ok(base)).is_err());

        // Post-read worker failure in recheck is sticky.
        let mut watch = ClipboardWatchCore::new(base, 0).unwrap();
        let mut calls = 0;
        assert!(
            run_recheck(
                owner,
                owner,
                &mut watch,
                &events,
                || {
                    calls += 1;
                    if calls == 2 {
                        bail!("worker session lost");
                    }
                    Ok(())
                },
                || Ok(base),
            )
            .is_err()
        );
        assert!(watch.is_invalid());
        assert!(run_recheck(owner, owner, &mut watch, &events, || Ok(()), || Ok(base)).is_err());

        // Read uncertainty during recheck is sticky.
        let mut watch = ClipboardWatchCore::new(base, 0).unwrap();
        assert!(
            run_recheck(
                owner,
                owner,
                &mut watch,
                &events,
                || Ok(()),
                || bail!("clipboard query failed"),
            )
            .is_err()
        );
        assert!(watch.is_invalid());
        assert!(run_recheck(owner, owner, &mut watch, &events, || Ok(()), || Ok(base)).is_err());

        // Wrong-thread recheck permanently invalidates even back on owner thread.
        let mut watch = ClipboardWatchCore::new(base, 0).unwrap();
        let mut worker_calls = 0;
        let mut reads = 0;
        assert!(
            run_recheck(
                owner,
                other,
                &mut watch,
                &events,
                || {
                    worker_calls += 1;
                    Ok(())
                },
                || {
                    reads += 1;
                    Ok(base)
                },
            )
            .is_err()
        );
        assert_eq!(worker_calls, 0);
        assert_eq!(reads, 0);
        assert!(watch.is_invalid());
        assert!(run_recheck(owner, owner, &mut watch, &events, || Ok(()), || Ok(base)).is_err());
    }

    #[test]
    fn subscription_guard_rejects_zero_token_and_revokes_in_reverse_on_owner_thread() {
        let owner = std::thread::current().id();
        let other = std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap();
        let revoked = RefCell::new(Vec::new());

        // Zero token is rejected without invoking revoke.
        assert!(
            SubscriptionGuard::new(owner, 0, |token| revoked.borrow_mut().push(token)).is_err()
        );
        assert!(revoked.borrow().is_empty());

        // Two subscriptions drop in reverse order on the owner thread.
        {
            let _history =
                SubscriptionGuard::new(owner, 11, |token| revoked.borrow_mut().push(token))
                    .unwrap();
            let _roaming =
                SubscriptionGuard::new(owner, 22, |token| revoked.borrow_mut().push(token))
                    .unwrap();
        }
        assert_eq!(*revoked.borrow(), vec![22, 11]);
        revoked.borrow_mut().clear();

        // Failed second subscription immediately revokes the first.
        let partial: Result<()> = (|| {
            let _history =
                SubscriptionGuard::new(owner, 33, |token| revoked.borrow_mut().push(token))?;
            let _roaming =
                SubscriptionGuard::new(owner, 0, |token| revoked.borrow_mut().push(token))?;
            Ok(())
        })();
        assert!(partial.is_err());
        assert_eq!(*revoked.borrow(), vec![33]);
        revoked.borrow_mut().clear();

        // Guard whose owner does not match the dropping thread skips revoke.
        {
            let _foreign =
                SubscriptionGuard::new(other, 44, |token| revoked.borrow_mut().push(token))
                    .unwrap();
        }
        assert!(revoked.borrow().is_empty());
    }

    #[test]
    fn refusal_codes_are_fixed_labels_and_unknown_errors_are_generic() {
        let cases = [
            (ClipboardRefusal::WorkerIdentity, "worker_identity"),
            (ClipboardRefusal::Runtime, "runtime"),
            (
                ClipboardRefusal::HistorySubscription,
                "history_subscription",
            ),
            (
                ClipboardRefusal::RoamingSubscription,
                "roaming_subscription",
            ),
            (
                ClipboardRefusal::InvalidSubscriptionToken,
                "invalid_subscription_token",
            ),
            (
                ClipboardRefusal::SettingsQueryUnavailable,
                "settings_query_unavailable",
            ),
            (ClipboardRefusal::HistoryEnabled, "history_enabled"),
            (ClipboardRefusal::RoamingEnabled, "roaming_enabled"),
            (ClipboardRefusal::Notification, "notification"),
            (ClipboardRefusal::Drift, "drift"),
            (ClipboardRefusal::WrongThread, "wrong_thread"),
            (ClipboardRefusal::Invalid, "invalid"),
            (ClipboardRefusal::Unknown, "unknown"),
        ];
        for (refusal, code) in cases {
            assert_eq!(refusal.code(), code);
            let error = refuse(refusal, "fixed clipboard privacy refusal");
            assert_eq!(ClipboardRefusal::classify(&error), refusal);
            assert_eq!(ClipboardRefusal::classify(&error).code(), code);
        }

        let unknown = anyhow::anyhow!("account S-1-5-21-secret clipboard content metadata");
        assert_eq!(
            ClipboardRefusal::classify(&unknown),
            ClipboardRefusal::Unknown
        );
        assert_eq!(
            ClipboardRefusal::classify(&unknown.context("identifier detail")),
            ClipboardRefusal::Unknown
        );
    }

    #[test]
    fn acquire_and_recheck_classify_real_failure_stages() {
        let owner = std::thread::current().id();
        let other = std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap();
        let base = disabled_snapshot();
        let events = AtomicU64::new(0);

        let subscription = SubscriptionGuard::new(owner, 0, |_: i64| {})
            .err()
            .expect("zero subscription token must be refused");
        assert_eq!(
            ClipboardRefusal::classify(&subscription),
            ClipboardRefusal::InvalidSubscriptionToken
        );

        assert_eq!(
            classified(run_acquire(&events, || bail!("worker lost"), || Ok(base))),
            ClipboardRefusal::WorkerIdentity
        );
        assert_eq!(
            classified(run_acquire(
                &events,
                || Ok(()),
                || Ok(ClipboardPrivacySnapshot {
                    history: SettingState::Enabled,
                    roaming: SettingState::Disabled,
                })
            )),
            ClipboardRefusal::HistoryEnabled
        );
        assert_eq!(
            classified(run_acquire(
                &events,
                || Ok(()),
                || Ok(ClipboardPrivacySnapshot {
                    history: SettingState::Disabled,
                    roaming: SettingState::Enabled,
                })
            )),
            ClipboardRefusal::RoamingEnabled
        );
        assert_eq!(
            classified(run_acquire(
                &events,
                || Ok(()),
                || Ok(ClipboardPrivacySnapshot {
                    history: SettingState::Unknown,
                    roaming: SettingState::Disabled,
                })
            )),
            ClipboardRefusal::SettingsQueryUnavailable
        );
        assert_eq!(
            classified(run_acquire(
                &events,
                || Ok(()),
                || Ok(ClipboardPrivacySnapshot {
                    history: SettingState::Disabled,
                    roaming: SettingState::Unknown,
                })
            )),
            ClipboardRefusal::SettingsQueryUnavailable
        );
        assert_eq!(
            classified(run_acquire(&events, || Ok(()), || bail!("query failed"))),
            ClipboardRefusal::SettingsQueryUnavailable
        );

        let mut watch = ClipboardWatchCore::new(base, 0).unwrap();
        assert_eq!(
            classified(run_recheck(
                owner,
                owner,
                &mut watch,
                &events,
                || bail!("worker lost"),
                || Ok(base)
            )),
            ClipboardRefusal::WorkerIdentity
        );
        assert!(watch.is_invalid());
        assert_eq!(
            classified(run_recheck(
                owner,
                owner,
                &mut watch,
                &events,
                || Ok(()),
                || Ok(base)
            )),
            ClipboardRefusal::Invalid
        );

        let mut watch = ClipboardWatchCore::new(base, 0).unwrap();
        assert_eq!(
            classified(run_recheck(
                owner,
                other,
                &mut watch,
                &events,
                || Ok(()),
                || Ok(base)
            )),
            ClipboardRefusal::WrongThread
        );
        assert!(watch.is_invalid());
    }

    #[test]
    fn notification_refusals_are_classified_and_stay_sticky() {
        let owner = std::thread::current().id();
        let base = disabled_snapshot();

        let pre_event = AtomicU64::new(1);
        let mut worker_calls = 0;
        let mut reads = 0;
        assert_eq!(
            classified(run_acquire(
                &pre_event,
                || {
                    worker_calls += 1;
                    Ok(())
                },
                || {
                    reads += 1;
                    Ok(base)
                },
            )),
            ClipboardRefusal::Notification
        );
        assert_eq!(worker_calls, 0);
        assert_eq!(reads, 0);

        let events = AtomicU64::new(0);
        let mut reads = 0;
        assert_eq!(
            classified(stable_snapshot(&events, 0, || {
                reads += 1;
                if reads == 1 {
                    events.fetch_add(1, Ordering::SeqCst);
                }
                Ok(base)
            })),
            ClipboardRefusal::Notification
        );
        assert_eq!(reads, 1);

        let events = AtomicU64::new(1);
        let mut watch = ClipboardWatchCore::new(base, 0).unwrap();
        assert_eq!(
            classified(run_recheck(
                owner,
                owner,
                &mut watch,
                &events,
                || Ok(()),
                || Ok(base),
            )),
            ClipboardRefusal::Notification
        );
        assert!(watch.is_invalid());

        let events = AtomicU64::new(0);
        let mut watch = ClipboardWatchCore::new(base, 0).unwrap();
        let mut calls = 0;
        assert_eq!(
            classified(run_recheck(
                owner,
                owner,
                &mut watch,
                &events,
                || {
                    calls += 1;
                    if calls == 2 {
                        events.fetch_add(1, Ordering::SeqCst);
                    }
                    Ok(())
                },
                || Ok(base),
            )),
            ClipboardRefusal::Notification
        );
        assert!(watch.is_invalid());
        assert_eq!(
            classified(run_recheck(
                owner,
                owner,
                &mut watch,
                &events,
                || Ok(()),
                || Ok(base),
            )),
            ClipboardRefusal::Invalid
        );
    }

    #[test]
    fn drift_refusals_are_classified_and_stay_sticky() {
        let owner = std::thread::current().id();
        let base = disabled_snapshot();
        let events = AtomicU64::new(0);

        let mut history_calls = 0;
        assert_eq!(
            classified(run_acquire(
                &events,
                || Ok(()),
                || {
                    read_snapshot_with(
                        || {
                            history_calls += 1;
                            if history_calls == 1 {
                                SettingState::Disabled
                            } else {
                                SettingState::Enabled
                            }
                        },
                        || SettingState::Disabled,
                    )
                }
            )),
            ClipboardRefusal::Drift
        );
        assert_eq!(history_calls, 2);

        let mut roaming_calls = 0;
        assert_eq!(
            classified(run_acquire(
                &events,
                || Ok(()),
                || {
                    read_snapshot_with(
                        || SettingState::Disabled,
                        || {
                            roaming_calls += 1;
                            if roaming_calls == 1 {
                                SettingState::Disabled
                            } else {
                                SettingState::Unknown
                            }
                        },
                    )
                }
            )),
            ClipboardRefusal::Drift
        );
        assert_eq!(roaming_calls, 2);

        let mut watch = ClipboardWatchCore::new(base, 0).unwrap();
        let mut calls = 0;
        assert_eq!(
            classified(run_recheck(
                owner,
                owner,
                &mut watch,
                &events,
                || Ok(()),
                || {
                    read_snapshot_with(
                        || {
                            calls += 1;
                            if calls == 2 {
                                SettingState::Enabled
                            } else {
                                SettingState::Disabled
                            }
                        },
                        || SettingState::Disabled,
                    )
                },
            )),
            ClipboardRefusal::Drift
        );
        assert!(watch.is_invalid());
        assert_eq!(
            classified(run_recheck(
                owner,
                owner,
                &mut watch,
                &events,
                || Ok(()),
                || Ok(base),
            )),
            ClipboardRefusal::Invalid
        );
    }

    #[test]
    fn clipboard_notification_checks_require_the_original_role_thread_and_live_monitor() {
        use WatchRole::{Diagnostic, VerifiedFeed};
        let owner = std::thread::current().id();
        let other = std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap();
        let events = AtomicU64::new(0);
        let state = RefCell::new(ClipboardWatchCore::new(disabled_snapshot(), 0).unwrap());
        let check = |actual, expected, thread, healthy| {
            watch_unchanged(actual, expected, owner, thread, || healthy, &events, &state)
        };
        assert!(!check(Diagnostic, VerifiedFeed, owner, true));
        assert!(!check(VerifiedFeed, Diagnostic, owner, true));
        for role in [Diagnostic, VerifiedFeed] {
            assert!(check(role, role, owner, true));
            assert!(!check(role, role, other, true));
            assert!(!check(role, role, owner, false));
            events.store(1, Ordering::SeqCst);
            assert!(!check(role, role, owner, true));
            events.store(0, Ordering::SeqCst);
            let _guard = state.borrow_mut();
            assert!(!check(role, role, owner, true));
        }
        state.borrow_mut().invalidate();
        assert!(!check(Diagnostic, Diagnostic, owner, true));
        assert!(!check(VerifiedFeed, VerifiedFeed, owner, true));
    }

    #[test]
    fn prior_clipboard_events_cannot_be_a_new_quiet_baseline() {
        let owner = std::thread::current().id();
        let state = RefCell::new(ClipboardWatchCore::new(disabled_snapshot(), 1).unwrap());
        for role in [WatchRole::VerifiedFeed, WatchRole::Diagnostic] {
            assert!(!watch_unchanged(
                role,
                role,
                owner,
                owner,
                || true,
                &AtomicU64::new(0),
                &state
            ));
        }
    }
}
