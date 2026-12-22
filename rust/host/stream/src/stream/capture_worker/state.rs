//! Capture-key deduplication, weak display-target tracking, and multi-consumer claim-grid
//! pacing state for [`super::Source`].

use super::super::*;
use std::sync::{
    Arc, Mutex, PoisonError, Weak,
    atomic::{AtomicU64, Ordering},
};

#[derive(Debug, PartialEq, Eq, Hash)]
pub(in crate::stream) struct CaptureKey {
    kind: String,
    output: String,
    /// The user's Capture method was Automatic, which the fullscreen fallback
    /// may move to Desktop Duplication. An explicit method never shares its
    /// capture, or the fallback would move it behind the user's back.
    automatic: bool,
    hdr: bool,
    adapter: String,
    adapter_id: String,
    /// A session following an app window (`capture_window = window`) or targeting a specific
    /// window must not share a capture source with a plain display stream or another session's
    /// window target.
    capture_window: bool,
    window_session: String,
    wgc_compute: bool,
    wgc_user_helper: bool,
    wgc_high_rate: bool,
    wgc_drain: bool,
    wgc_cursor: bool,
    wgc_helper_scheduling: bool,
    idd_hardware_cursor: bool,
    /// The zero-copy transports change how ring/helper textures are read, so a stream
    /// with the opposite setting must not silently share the first opener's transport.
    idd_push_zero_copy: bool,
    wgc_helper_zero_copy: bool,
    background: bool,
    /// Isolates live-switchable owner streams (plus joined guests of the same
    /// owner) from unrelated background, Remote Monitor, or owner sessions.
    switch_scope: Option<String>,
}

impl CaptureKey {
    pub(in crate::stream) fn new(
        kind: &str,
        output: &str,
        hdr: bool,
        config: &Config,
        phase: &str,
    ) -> Self {
        let capture_window = butterpollo_media_policy::app_window::settings(config).is_some();
        let is_window_target = butterpollo_win_graphics::capture::WindowTarget::parse(output)
            .ok()
            .flatten()
            .is_some();
        Self {
            kind: kind.into(),
            output: output.into(),
            automatic: butterpollo_media_policy::capture_policy::automatic_capture(
                config::capture_setting(config),
            ),
            hdr,
            adapter: config::adapter_name(config).into(),
            adapter_id: config::adapter_pnp_id(config).into(),
            capture_window,
            window_session: if capture_window || is_window_target {
                phase
            } else {
                ""
            }
            .into(),
            wgc_compute: config::wgc_compute_copy(config),
            wgc_user_helper: config::wgc_user_helper(config),
            wgc_high_rate: !matches!(kind, "ddx" | "dxgi") && config::wgc_high_rate_capture(config),
            wgc_drain: !matches!(kind, "ddx" | "dxgi") && config::wgc_drain_to_newest(config),
            wgc_cursor: !matches!(kind, "ddx" | "dxgi") && config::wgc_cursor_capture(config),
            wgc_helper_scheduling: !matches!(kind, "ddx" | "dxgi")
                && config::wgc_helper_streaming_scope(config),
            idd_hardware_cursor: config::idd_hardware_cursor(config),
            idd_push_zero_copy: kind == "idd-push" && config::idd_push_zero_copy(config),
            wgc_helper_zero_copy: !matches!(kind, "ddx" | "dxgi" | "idd-push")
                && config::wgc_helper_zero_copy(config),
            background: butterpollo_session::background::enabled(config),
            switch_scope: None,
        }
    }

    pub(in crate::stream) fn with_switch_scope(mut self, scope: Option<String>) -> Self {
        self.switch_scope = scope;
        self
    }
}

/// Weak references to every active stream's [`crate::display_session::Ready`] sharing a
/// [`super::Source`]. Holding weak refs ensures the capture worker never pins an exited
/// stream's display lease alive while another consumer stays attached.
pub(super) struct Targets {
    inner: Mutex<TargetsState>,
    attach_rev: AtomicU64,
}

pub(super) struct TargetWatch {
    attach_rev: u64,
    has_live: bool,
    primary: Weak<crate::display_session::Ready>,
    target_rev: Option<(Arc<AtomicU64>, u64)>,
    override_weak: Weak<crate::display_session::MonitorOverride>,
}

struct TargetsState {
    attached: Vec<Weak<crate::display_session::Ready>>,
    last_capture: (String, u64),
    last_display: (String, u64),
}

impl Targets {
    pub(super) fn new(prepared: &Arc<crate::display_session::Ready>) -> Self {
        Self {
            inner: Mutex::new(TargetsState {
                attached: vec![Arc::downgrade(prepared)],
                last_capture: prepared.capture_target(),
                last_display: prepared.display_target(),
            }),
            attach_rev: AtomicU64::new(0),
        }
    }

    pub(super) fn watch(&self) -> TargetWatch {
        let mut watch = TargetWatch {
            attach_rev: u64::MAX,
            has_live: false,
            primary: Weak::new(),
            target_rev: None,
            override_weak: Weak::new(),
        };
        watch.refresh(self);
        watch
    }

    pub(super) fn attach(&self, prepared: &Arc<crate::display_session::Ready>) {
        let capture = prepared.capture_target();
        let display = prepared.display_target();
        let weak = Arc::downgrade(prepared);
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        state.attached.retain(|entry| entry.strong_count() > 0);
        if !state.attached.iter().any(|entry| entry.ptr_eq(&weak)) {
            state.attached.push(weak);
        }
        state.last_capture = capture;
        state.last_display = display;
        self.attach_rev.fetch_add(1, Ordering::Release);
    }

    pub(super) fn prune(&self) {
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        state.attached.retain(|entry| entry.strong_count() > 0);
    }

    pub(super) fn capture_target(&self) -> (String, u64) {
        let (live, fallback) = {
            let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            state.attached.retain(|entry| entry.strong_count() > 0);
            let live = state.attached.iter().find_map(Weak::upgrade);
            (live, state.last_capture.clone())
        };
        let Some(ready) = live else {
            return fallback;
        };
        let target = ready.capture_target();
        drop(ready);
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_capture = target.clone();
        target
    }

    pub(super) fn target_revision(&self) -> u64 {
        let live = {
            let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            state.attached.retain(|entry| entry.strong_count() > 0);
            state.attached.iter().find_map(Weak::upgrade)
        };
        live.map_or(0, |ready| ready.target_revision())
    }

    pub(super) fn capture_target_with_override(&self) -> ((String, u64), bool) {
        let (live, fallback) = {
            let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            state.attached.retain(|entry| entry.strong_count() > 0);
            let live = state.attached.iter().find_map(Weak::upgrade);
            (live, state.last_capture.clone())
        };
        let Some(ready) = live else {
            return (fallback, false);
        };
        let (target, is_override) = ready.capture_target_with_override();
        drop(ready);
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_capture = target.clone();
        (target, is_override)
    }

    pub(super) fn clear_monitor_override_if(&self, output: &str) -> bool {
        let live = {
            let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            state.attached.retain(|entry| entry.strong_count() > 0);
            state.attached.iter().find_map(Weak::upgrade)
        };
        live.is_some_and(|ready| ready.clear_monitor_override_if(output))
    }

    pub(super) fn display_target(&self) -> (String, u64) {
        let (live, fallback) = {
            let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            state.attached.retain(|entry| entry.strong_count() > 0);
            let live = state.attached.iter().find_map(Weak::upgrade);
            (live, state.last_display.clone())
        };
        let Some(ready) = live else {
            return fallback;
        };
        let target = ready.display_target();
        drop(ready);
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_display = target.clone();
        target
    }
}

impl TargetWatch {
    /// Lock-free fast path for the capture loop's per-iteration target check: reads
    /// atomic target/override revisions without locking [`Targets::inner`] or
    /// pruning `Vec<Weak<_>>` unless `Targets::attach`, a target change, or a
    /// dropped primary `Ready` invalidates the cached handles.
    pub(super) fn revision(&mut self, targets: &Targets) -> u64 {
        let attach_rev = targets.attach_rev.load(Ordering::Acquire);
        if attach_rev == self.attach_rev {
            if !self.has_live {
                return 0;
            }
            if self.primary.strong_count() > 0
                && let Some((target_rev_atom, snapshot)) = &self.target_rev
                && target_rev_atom.load(Ordering::Acquire) == *snapshot
                && let Some(ov) = self.override_weak.upgrade()
            {
                return snapshot.wrapping_add(ov.revision());
            }
        }
        self.refresh(targets)
    }

    pub(super) fn refresh(&mut self, targets: &Targets) -> u64 {
        let (attach_rev, live) = {
            let mut state = targets.inner.lock().unwrap_or_else(PoisonError::into_inner);
            state.attached.retain(|entry| entry.strong_count() > 0);
            let attach_rev = targets.attach_rev.load(Ordering::Acquire);
            let live = state.attached.iter().find_map(Weak::upgrade);
            (attach_rev, live)
        };
        self.attach_rev = attach_rev;
        let Some(ready) = live else {
            self.has_live = false;
            self.primary = Weak::new();
            self.target_rev = None;
            self.override_weak = Weak::new();
            return 0;
        };
        let (atom, snapshot, ov_weak) = ready.target_revision_watch();
        let rev = snapshot.wrapping_add(ov_weak.upgrade().map_or(0, |ov| ov.revision()));
        self.has_live = true;
        self.primary = Arc::downgrade(&ready);
        self.target_rev = Some((atom, snapshot));
        self.override_weak = ov_weak;
        rev
    }
}

/// Per-consumer pacing registry for a shared [`butterpollo_win_graphics::capture::ClaimGrid`].
/// Always programs the shared grid from the fastest live consumer so a slower guest stream
/// never degrades a faster owner stream's claim cadence.
#[derive(Default)]
pub(super) struct ClaimGridTracker {
    consumers: Mutex<Vec<ConsumerGrid>>,
}

struct ConsumerGrid {
    consumer: Weak<capture::Consumer>,
    period: Duration,
    anchor: Instant,
}

impl ClaimGridTracker {
    pub(super) fn update(
        &self,
        grid: &Mutex<butterpollo_win_graphics::capture::ClaimGrid>,
        consumer: &Arc<capture::Consumer>,
        period: Duration,
        anchor: Instant,
    ) {
        let chosen = {
            let mut entries = self
                .consumers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            entries.retain(|entry| entry.consumer.strong_count() > 0);
            let weak = Arc::downgrade(consumer);
            if let Some(entry) = entries
                .iter_mut()
                .find(|entry| entry.consumer.ptr_eq(&weak))
            {
                entry.period = period;
                entry.anchor = anchor;
            } else {
                entries.push(ConsumerGrid {
                    consumer: weak,
                    period,
                    anchor,
                });
            }
            let mut best: Option<(Duration, Instant)> = None;
            for entry in entries.iter() {
                if best.is_none_or(|(best_period, _)| entry.period < best_period) {
                    best = Some((entry.period, entry.anchor));
                }
            }
            best
        };
        if let Some((best_period, best_anchor)) = chosen {
            let mut shared = grid.lock().unwrap_or_else(PoisonError::into_inner);
            shared.period = best_period;
            shared.anchor = best_anchor;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::stream) struct CursorPolicy {
    /// Whether `idd-push` should keep driver hardware cursor separation armed.
    pub(in crate::stream) idd_hardware_cursor: bool,
    /// Whether WGC / `WgcWorker` should keep OS cursor compositing enabled.
    pub(in crate::stream) wgc_cursor_capture: bool,
}

struct ConsumerCursorPolicy {
    consumer: Weak<capture::Consumer>,
    policy: CursorPolicy,
}

#[derive(Default)]
pub(super) struct CursorPolicyState {
    entries: Vec<ConsumerCursorPolicy>,
    revision: u64,
    last_desired: Option<CursorPolicy>,
}

/// Per-consumer desired cursor policy registry for a shared [`super::Source`].
///
/// Aggregates across all live consumers:
/// - `wgc_cursor_capture` is enabled if ANY live consumer requires OS cursor compositing in WGC.
/// - `idd_hardware_cursor` stays armed for `idd-push` (`true` across all consumers; streams
///   showing the cursor in video composite `image.cursor` directly on the encoder GPU).
#[derive(Default)]
pub(super) struct CursorPolicyTracker {
    state: Mutex<CursorPolicyState>,
    revision: AtomicU64,
}

impl CursorPolicyTracker {
    pub(super) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub(super) fn update(&self, consumer: &Arc<capture::Consumer>, policy: CursorPolicy) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let before = state.entries.len();
        state
            .entries
            .retain(|entry| entry.consumer.strong_count() > 0);
        let mut changed = state.entries.len() != before;
        let weak = Arc::downgrade(consumer);
        if let Some(entry) = state
            .entries
            .iter_mut()
            .find(|entry| entry.consumer.ptr_eq(&weak))
        {
            if entry.policy != policy {
                entry.policy = policy;
                changed = true;
            }
        } else {
            state.entries.push(ConsumerCursorPolicy {
                consumer: weak,
                policy,
            });
            changed = true;
        }
        if changed {
            state.revision = state.revision.wrapping_add(1);
            state.last_desired = Self::aggregate(&state.entries);
            self.revision.store(state.revision, Ordering::Release);
        }
    }

    pub(super) fn remove(&self, consumer: &Arc<capture::Consumer>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let weak = Arc::downgrade(consumer);
        let before = state.entries.len();
        state
            .entries
            .retain(|entry| entry.consumer.strong_count() > 0 && !entry.consumer.ptr_eq(&weak));
        if state.entries.len() != before {
            state.revision = state.revision.wrapping_add(1);
            state.last_desired = Self::aggregate(&state.entries);
            self.revision.store(state.revision, Ordering::Release);
        }
    }

    pub(super) fn prune(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let before = state.entries.len();
        state
            .entries
            .retain(|entry| entry.consumer.strong_count() > 0);
        if state.entries.len() != before {
            state.revision = state.revision.wrapping_add(1);
            state.last_desired = Self::aggregate(&state.entries);
            self.revision.store(state.revision, Ordering::Release);
            true
        } else {
            false
        }
    }

    pub(super) fn snapshot(&self) -> (u64, Option<CursorPolicy>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let before = state.entries.len();
        state
            .entries
            .retain(|entry| entry.consumer.strong_count() > 0);
        if state.entries.len() != before {
            state.revision = state.revision.wrapping_add(1);
            state.last_desired = Self::aggregate(&state.entries);
            self.revision.store(state.revision, Ordering::Release);
        }
        (state.revision, state.last_desired)
    }

    fn aggregate(entries: &[ConsumerCursorPolicy]) -> Option<CursorPolicy> {
        if entries.is_empty() {
            return None;
        }
        Some(CursorPolicy {
            idd_hardware_cursor: entries.iter().all(|entry| entry.policy.idd_hardware_cursor),
            wgc_cursor_capture: entries.iter().any(|entry| entry.policy.wgc_cursor_capture),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_key_separates_window_capture_and_window_targets_from_shared_display_streams() {
        let display_cfg = Config::default();
        let window_cfg = Config::parse("capture_window=window\n").unwrap();

        // Plain display streams with slot-aligned publish off share one capture across sessions.
        assert_eq!(
            CaptureKey::new("wgc", r"\\.\DISPLAY1", false, &display_cfg, "sess-a"),
            CaptureKey::new("wgc", r"\\.\DISPLAY1", false, &display_cfg, "sess-b"),
        );

        // A `capture_window=window` stream never shares a capture with a display stream or
        // another session's window capture.
        assert_ne!(
            CaptureKey::new("wgc", r"\\.\DISPLAY1", false, &display_cfg, "sess-a"),
            CaptureKey::new("wgc", r"\\.\DISPLAY1", false, &window_cfg, "sess-a"),
        );
        assert_ne!(
            CaptureKey::new("wgc", r"\\.\DISPLAY1", false, &window_cfg, "sess-a"),
            CaptureKey::new("wgc", r"\\.\DISPLAY1", false, &window_cfg, "sess-b"),
        );

        // Explicit `window:` targets are also isolated per session.
        assert_ne!(
            CaptureKey::new(
                "wgc",
                r"window:42@\\.\DISPLAY1",
                false,
                &display_cfg,
                "sess-a",
            ),
            CaptureKey::new(
                "wgc",
                r"window:42@\\.\DISPLAY1",
                false,
                &display_cfg,
                "sess-b",
            ),
        );
    }

    #[test]
    fn claim_grid_tracker_keeps_fastest_consumer_and_recovers_when_it_leaves() {
        let latest = Latest::new();
        let fast = latest.subscribe(Weak::new()).unwrap();
        let slow = latest.subscribe(Weak::new()).unwrap();

        let t0 = Instant::now();
        let t_fast = t0 + Duration::from_millis(8);
        let t_slow = t0 + Duration::from_millis(16);
        let fast_period = Duration::from_micros(8_333);
        let slow_period = Duration::from_micros(16_667);

        let grid = Mutex::new(butterpollo_win_graphics::capture::ClaimGrid {
            anchor: t0,
            period: slow_period,
        });
        let tracker = ClaimGridTracker::default();

        tracker.update(&grid, &fast, fast_period, t_fast);
        {
            let g = grid.lock().unwrap();
            assert_eq!(g.period, fast_period);
            assert_eq!(g.anchor, t_fast);
        }

        // A slower guest joining must not overwrite the 120 Hz owner's period or anchor.
        tracker.update(&grid, &slow, slow_period, t_slow);
        {
            let g = grid.lock().unwrap();
            assert_eq!(g.period, fast_period);
            assert_eq!(g.anchor, t_fast);
        }

        // Once the fast consumer exits, the remaining slow consumer cleanly takes over.
        drop(fast);
        let t_slow_2 = t0 + Duration::from_millis(33);
        tracker.update(&grid, &slow, slow_period, t_slow_2);
        {
            let g = grid.lock().unwrap();
            assert_eq!(g.period, slow_period);
            assert_eq!(g.anchor, t_slow_2);
        }
    }

    #[test]
    fn cursor_policy_tracker_keeps_cursor_visible_for_any_trackpad_consumer_and_recovers() {
        let latest = Latest::new();
        let owner = latest.subscribe(Weak::new()).unwrap();
        let guest = latest.subscribe(Weak::new()).unwrap();
        let tracker = CursorPolicyTracker::default();

        assert_eq!(tracker.snapshot().1, None);

        // Owner starts with client cursor active (`0x5540`) and WGC cursor disabled.
        tracker.update(
            &owner,
            CursorPolicy {
                idd_hardware_cursor: true,
                wgc_cursor_capture: false,
            },
        );
        assert_eq!(
            tracker.snapshot().1,
            Some(CursorPolicy {
                idd_hardware_cursor: true,
                wgc_cursor_capture: false,
            })
        );

        // Guest joins in Trackpad mode (`client_cursor == false`): host enables WGC cursor
        // compositing while keeping `idd_hardware_cursor` always-on so Trackpad composites
        // `image.cursor` on the GPU without disarming `idd-push` (`#222` / `#262`).
        tracker.update(
            &guest,
            CursorPolicy {
                idd_hardware_cursor: true,
                wgc_cursor_capture: true,
            },
        );
        assert_eq!(
            tracker.snapshot().1,
            Some(CursorPolicy {
                idd_hardware_cursor: true,
                wgc_cursor_capture: true,
            })
        );

        // Once guest switches to client cursor or exits, owner's policy restores cleanly.
        drop(guest);
        assert_eq!(
            tracker.snapshot().1,
            Some(CursorPolicy {
                idd_hardware_cursor: true,
                wgc_cursor_capture: false,
            })
        );
        tracker.remove(&owner);
        assert_eq!(tracker.snapshot().1, None);
    }

    #[test]
    fn automatic_mouse_does_not_thrash_cursor_policy_and_coexists_with_trackpad_guest() {
        let latest = Latest::new();
        let owner = latest.subscribe(Weak::new()).unwrap();
        let trackpad_guest = latest.subscribe(Weak::new()).unwrap();
        let tracker = CursorPolicyTracker::default();

        // Owner enables 0x5540 once in Automatic mouse mode (want_state = true):
        // Desktop Pointer <-> Captured transitions never re-send 0x5540, so the
        // desired CursorPolicy stays constant with zero revision churn.
        let automatic_policy = CursorPolicy {
            idd_hardware_cursor: true,
            wgc_cursor_capture: false,
        };
        tracker.update(&owner, automatic_policy);
        let (rev_after_enable, desired) = tracker.snapshot();
        assert_eq!(desired, Some(automatic_policy));

        // Repeated identical updates across Desktop Pointer <-> Captured frames do not bump revision.
        for _ in 0..10 {
            tracker.update(&owner, automatic_policy);
        }
        assert_eq!(tracker.snapshot().0, rev_after_enable);

        // A Trackpad guest joins (`client_cursor == false`): WGC enables cursor compositing
        // while `idd-push` keeps hardware cursor separation armed for GPU compositing (`#222`).
        tracker.update(
            &trackpad_guest,
            CursorPolicy {
                idd_hardware_cursor: true,
                wgc_cursor_capture: true,
            },
        );
        assert_eq!(
            tracker.snapshot().1,
            Some(CursorPolicy {
                idd_hardware_cursor: true,
                wgc_cursor_capture: true,
            })
        );
    }

    #[test]
    fn target_watch_tracks_changes_lock_free_and_refreshes_on_attach_or_primary_drop() {
        let fixture = crate::state::test_support::Fixture::new();
        let cfg = Config::default();
        let first = crate::display_session::test_support::retained_output(
            &fixture.host,
            &cfg,
            r"\\.\DISPLAY1",
        );
        let second = crate::display_session::test_support::retained_output(
            &fixture.host,
            &cfg,
            r"\\.\DISPLAY2",
        );

        let targets = Targets::new(&first);
        let mut watch = targets.watch();
        let rev0 = watch.revision(&targets);
        assert_eq!(rev0, targets.target_revision());

        // Steady-state checks and MonitorOverride updates read atomics without locking `Targets::inner`.
        {
            let _guard = targets.inner.lock().unwrap();
            assert_eq!(watch.revision(&targets), rev0);
            assert!(first.set_monitor_override(Some(r"\\.\DISPLAY3".into())));
            assert_ne!(watch.revision(&targets), rev0);
        }
        let rev_after_override = watch.revision(&targets);
        assert_eq!(rev_after_override, targets.target_revision());

        // Attaching another consumer bumps `attach_rev`, forcing a refresh on the next read.
        targets.attach(&second);
        assert_ne!(watch.attach_rev, targets.attach_rev.load(Ordering::Acquire));
        let _ = watch.revision(&targets);
        assert_eq!(watch.attach_rev, targets.attach_rev.load(Ordering::Acquire));

        // Dropping the primary refreshes `watch` onto `second`, and `prune` drops dead weak refs.
        drop(first);
        let rev_after_drop = watch.revision(&targets);
        assert_eq!(rev_after_drop, targets.target_revision());
        assert!(
            watch
                .primary
                .upgrade()
                .is_some_and(|r| Arc::ptr_eq(&r, &second))
        );
        targets.prune();
        assert_eq!(targets.inner.lock().unwrap().attached.len(), 1);
        assert_eq!(targets.capture_target().0, r"\\.\DISPLAY2");

        drop(second);
        assert_eq!(watch.revision(&targets), 0);
        targets.prune();
        assert!(targets.inner.lock().unwrap().attached.is_empty());
    }

    #[test]
    fn cursor_policy_tracker_revision_and_prune_stay_synced_without_snapshot() {
        let latest = Latest::new();
        let consumer = latest.subscribe(Weak::new()).unwrap();
        let tracker = CursorPolicyTracker::default();
        assert_eq!(tracker.revision(), 0);
        assert!(!tracker.prune());

        let policy = CursorPolicy {
            idd_hardware_cursor: true,
            wgc_cursor_capture: true,
        };
        tracker.update(&consumer, policy);
        let rev1 = tracker.revision();
        assert_ne!(rev1, 0);
        tracker.update(&consumer, policy);
        assert_eq!(tracker.revision(), rev1);
        assert!(!tracker.prune());

        drop(consumer);
        assert!(tracker.prune());
        let rev2 = tracker.revision();
        assert_ne!(rev2, rev1);
        assert_eq!(tracker.snapshot(), (rev2, None));
        assert!(!tracker.prune());
        assert_eq!(tracker.revision(), rev2);
    }
}
