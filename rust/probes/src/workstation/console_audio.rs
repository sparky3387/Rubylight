//! Continuity of the console's audio sessions during the silent child probe.
//! This is diagnostic evidence only. No identifier goes into the report.

use super::MAX_SPEAKER_SESSIONS;
use anyhow::{Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicU8, Ordering},
};

#[derive(Debug)]
pub(super) struct AudioStage(pub(super) &'static str);

impl std::fmt::Display for AudioStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for AudioStage {}

/// Preserve the first reason a console watch stopped, even if a session
/// immediately returns to idle. The Windows callbacks do no I/O or device queries.
#[derive(Default)]
pub(super) struct AudioChanges {
    failure: AtomicU8,
    speaker_creations: AtomicU8,
    // Zero outside the speaker diagnostic's fixed pre-worker interval.
    // One means armed, each observed system sound transition adds one.
    startup: AtomicU8,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct AudioChange(u8);

impl AudioChanges {
    pub const ENDPOINT: AudioChange = AudioChange(1);
    pub const CREATED: AudioChange = AudioChange(2);
    pub const RENDER_ACTIVE: AudioChange = AudioChange(3);
    pub const INACTIVE: AudioChange = AudioChange(4);
    pub const STATE: AudioChange = AudioChange(5);
    pub const DISCONNECTED: AudioChange = AudioChange(6);
    pub const GROUPING: AudioChange = AudioChange(7);
    const FAILED_READ: AudioChange = AudioChange(8);

    pub const CAPTURE_ACTIVE: AudioChange = AudioChange(9);
    pub const SYSTEM_RENDER_ACTIVE: AudioChange = AudioChange(10);
    pub const SYSTEM_CAPTURE_ACTIVE: AudioChange = AudioChange(11);

    pub const SPEAKER_SYSTEM_ACTIVE: AudioChange = AudioChange(12);
    const MULTIPLE: AudioChange = AudioChange(13);
    pub const DEFAULT_CHANGED: AudioChange = AudioChange(14);
    pub const PROPERTY_CHANGED: AudioChange = AudioChange(15);
    pub const REFERENCE_FAILED: AudioChange = AudioChange(16);
    pub const EXPIRED: AudioChange = AudioChange(17);

    // The control can open separate sessions during setup and playback.
    // A positive result requires independent attribution of every session.
    pub fn speaker_created(&self) -> Option<usize> {
        match self
            .speaker_creations
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_SPEAKER_SESSIONS).then_some(n + 1)
            }) {
            Ok(index) => Some(usize::from(index)),
            Err(_) => {
                self.record(Self::MULTIPLE);
                None
            }
        }
    }

    pub fn activation(render: bool, system: bool) -> AudioChange {
        match (render, system) {
            (true, false) => Self::RENDER_ACTIVE,
            (false, false) => Self::CAPTURE_ACTIVE,
            (true, true) => Self::SYSTEM_RENDER_ACTIVE,
            (false, true) => Self::SYSTEM_CAPTURE_ACTIVE,
        }
    }

    pub fn begin_startup(&self) {
        self.startup.store(1, Ordering::Release);
    }

    pub fn finish_startup(&self) -> Result<u8> {
        self.startup
            .swap(0, Ordering::AcqRel)
            .checked_sub(1)
            .ok_or_else(|| AudioStage("invalidated_inventory").into())
    }

    pub fn session_state(&self, source: AudioChange, cause: AudioChange) {
        // Keep transitions on the original, non-target system render sessions
        // separate until the worker is allowed to start. Closing the window and
        // a racing notification are ordered by the same atomic operation.
        if source == Self::SYSTEM_RENDER_ACTIVE
            && matches!(cause, Self::SYSTEM_RENDER_ACTIVE | Self::INACTIVE)
            && self
                .startup
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                    if value == 0 {
                        None
                    } else {
                        value.checked_add(1)
                    }
                })
                .is_ok()
        {
            return;
        }
        self.record(cause);
    }

    pub fn record(&self, cause: AudioChange) {
        let _ = self
            .failure
            .compare_exchange(0, cause.0, Ordering::Release, Ordering::Relaxed);
    }

    pub fn unexpected_creation(&self) -> bool {
        self.failure.load(Ordering::Acquire) == Self::CREATED.0
    }

    pub fn check(&self) -> Result<()> {
        let cause = match AudioChange(self.failure.load(Ordering::Acquire)) {
            AudioChange(0) => return Ok(()),
            Self::ENDPOINT => "notification_endpoint",
            Self::SPEAKER_SYSTEM_ACTIVE => "notification_speaker_system_active",
            Self::DEFAULT_CHANGED => "notification_default",
            Self::PROPERTY_CHANGED => "notification_property",
            Self::REFERENCE_FAILED => "speaker_reference",
            Self::MULTIPLE => "multiple_speaker_sessions",
            Self::CREATED => "notification_session_created",
            Self::RENDER_ACTIVE => "notification_render_active",
            Self::CAPTURE_ACTIVE => "notification_capture_active",
            Self::SYSTEM_RENDER_ACTIVE => "notification_system_render_active",
            Self::SYSTEM_CAPTURE_ACTIVE => "notification_system_capture_active",
            Self::INACTIVE => "notification_session_inactive",
            Self::STATE => "notification_session_state",
            Self::EXPIRED => "notification_session_expired",
            Self::DISCONNECTED => "notification_session_disconnected",
            Self::GROUPING => "notification_session_grouping",
            _ => "invalidated_inventory",
        };
        Err(AudioStage(cause).into())
    }
}

/// GetProcessId's successful shared-session status only identifies the
/// creator. Even an idle system sound cannot exclude a provider stream.
fn owner_issue(
    provider: u32,
    pid: u32,
    shared: bool,
    system_sound: bool,
    active: bool,
) -> Option<&'static str> {
    if pid == provider {
        return Some("provider_session");
    }
    if shared {
        return Some(match (system_sound, active) {
            (true, true) => "shared_system_sounds_active",
            (true, false) => "shared_system_sounds_idle",
            (false, true) => "shared_session_active",
            (false, false) => "shared_session_idle",
        });
    }
    matches!(pid, 0 | u32::MAX).then_some("unattributed_session")
}

#[derive(Default, PartialEq, Eq)]
pub(super) struct Snapshot {
    devices: [BTreeSet<String>; 2],
    sessions: BTreeMap<String, Session>,
}

#[derive(PartialEq, Eq)]
struct Session {
    endpoint: String,
    pid: u32,
    shared: bool,
    active: bool,
    system_sound: bool,
}

/// Only the explicitly routed probe may add a session. Keep the original
/// inventory, including every system-sounds session, under the same checks.
pub(super) struct SpeakerTrace {
    endpoint: String,
    instances: BTreeMap<String, (bool, u32)>,
    notices: BTreeSet<String>,
}

/// Baseline for one pair of settings confirmations. Session tokens never
/// leave this module and the per-instance counts cannot span a replacement.
pub(super) struct Activity(BTreeMap<String, u32>);

impl SpeakerTrace {
    pub fn new(endpoint: String) -> Self {
        Self {
            endpoint,
            instances: BTreeMap::new(),
            notices: BTreeSet::new(),
        }
    }

    #[cfg(windows)]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    fn validate(&self, session: &Session) -> Result<()> {
        ensure!(
            session.endpoint == self.endpoint,
            AudioStage("unexpected_output_device")
        );
        ensure!(
            !session.shared && !session.system_sound,
            AudioStage("unexpected_shared_output")
        );
        ensure!(
            session.pid == std::process::id(),
            AudioStage("unexpected_application_output")
        );
        Ok(())
    }

    /// A setup session can end between two enumerations. Attribute every
    /// creation directly, but count activity only in fresh live inventories.
    pub fn created(&mut self, baseline: &Snapshot, notification: Snapshot) -> Result<()> {
        ensure!(
            notification.sessions.len() == 1,
            AudioStage("speaker_reference")
        );
        for (id, session) in notification.sessions {
            self.validate(&session)?;
            ensure!(
                !baseline.sessions.contains_key(&id)
                    && (self.instances.contains_key(&id)
                        || self.instances.len() < usize::from(MAX_SPEAKER_SESSIONS))
                    && self.notices.insert(id.clone()),
                AudioStage("unexpected_speaker_session")
            );
            self.instances.entry(id).or_default();
        }
        Ok(())
    }

    pub fn sample(&mut self, baseline: &Snapshot, now: &mut Snapshot) -> Result<()> {
        ensure!(
            baseline.devices[1].contains(&self.endpoint),
            AudioStage("device_identity")
        );
        for (id, (ended, _)) in &mut self.instances {
            *ended |= !now.sessions.contains_key(id);
        }
        for (id, session) in &now.sessions {
            if baseline.sessions.contains_key(id) {
                continue;
            }
            self.validate(session)?;
            ensure!(
                self.instances.contains_key(id)
                    || self.instances.len() < usize::from(MAX_SPEAKER_SESSIONS),
                AudioStage("multiple_speaker_sessions")
            );
            let (ended, active) = self.instances.entry(id.clone()).or_default();
            ensure!(!*ended, AudioStage("unexpected_speaker_session"));
            *active += u32::from(session.active);
        }
        now.sessions
            .retain(|id, _| !self.instances.contains_key(id));
        Ok(())
    }

    pub fn counts(&self, changed: &AudioChanges) -> (u8, usize, u32) {
        (
            changed.speaker_creations.load(Ordering::Acquire),
            self.instances.len(),
            self.instances
                .values()
                .map(|(_, active)| *active)
                .max()
                .unwrap_or_default(),
        )
    }

    pub fn activity(&self) -> Activity {
        Activity(
            self.instances
                .iter()
                .map(|(id, (_, count))| (id.clone(), *count))
                .collect(),
        )
    }

    pub fn active_since(&self, baseline: Activity) -> u32 {
        self.instances
            .iter()
            .map(|(id, (_, count))| {
                count.saturating_sub(baseline.0.get(id).copied().unwrap_or_default())
            })
            .max()
            .unwrap_or_default()
    }

    pub fn result(&self, changed: &AudioChanges) -> &'static str {
        let (notices, instances, active) = self.counts(changed);
        if self.notices.len() != instances {
            return "unconfirmed";
        }
        super::speaker_route(notices.into(), instances as u64, active.into())
    }
}

impl Snapshot {
    pub fn new_session_reason(&self, now: &Self) -> Option<&'static str> {
        let added = now
            .sessions
            .iter()
            .filter(|(id, _)| !self.sessions.contains_key(*id));
        let mut reason = None;
        for (_, session) in added {
            if !self.devices[1].contains(&session.endpoint) {
                return Some("unexpected_capture_session");
            }
            if session.pid == std::process::id() && !session.shared && !session.system_sound {
                return Some("unexpected_provider_output");
            }
            reason = Some(if session.shared || session.system_sound {
                "unexpected_shared_output"
            } else {
                "unexpected_application_output"
            });
        }
        reason
    }

    #[cfg(windows)]
    pub fn outputs(&self) -> &BTreeSet<String> {
        &self.devices[1]
    }

    pub fn device(&mut self, render: bool, id: &str) -> Result<()> {
        ensure!(
            !id.is_empty() && !self.devices.iter().any(|ids| ids.contains(id)),
            AudioStage("duplicate_device")
        );
        self.devices[usize::from(render)].insert(id.to_owned());
        Ok(())
    }

    pub fn session(
        &mut self,
        endpoint: &str,
        instance: String,
        pid: u32,
        shared: bool,
        active: bool,
        system_sound: bool,
    ) -> Result<()> {
        ensure!(self.sessions.len() < 4096, AudioStage("session_limit"));
        ensure!(
            !instance.is_empty() && !self.sessions.contains_key(&instance),
            AudioStage("duplicate_session")
        );
        self.sessions.insert(
            instance,
            Session {
                endpoint: endpoint.to_owned(),
                pid,
                shared,
                active,
                system_sound,
            },
        );
        Ok(())
    }

    /// Gather every blocker before reporting one. Endpoint enumeration
    /// order must not let an idle system sound hide an active application.
    fn issues(&self) -> impl Iterator<Item = &'static str> {
        let provider = std::process::id();
        self.sessions
            .values()
            .filter_map(move |s| owner_issue(provider, s.pid, s.shared, s.system_sound, s.active))
    }

    pub fn require_attribution(&self) -> Result<()> {
        if let Some(issue) = self.issues().min_by_key(|issue| match *issue {
            "provider_session" => 0,
            "unattributed_session" => 1,
            "shared_session_active" => 2,
            "shared_system_sounds_active" => 3,
            "shared_session_idle" => 4,
            _ => 5,
        }) {
            return Err(AudioStage(issue).into());
        }
        Ok(())
    }

    /// An explicitly muted inventory can answer whether Windows exposes a
    /// child render endpoint even when each console device has a dormant
    /// cross-process system-sounds session. It cannot attribute that audio.
    /// Never label these samples as the attributed console watch.
    pub fn watch_label(&self, mode: super::AudioTest) -> Result<&'static str> {
        if mode == super::AudioTest::Attributed {
            self.require_attribution()?;
            return Ok(super::SESSION_WATCH);
        }
        let mut idle = BTreeSet::new();
        for s in self.sessions.values() {
            if let Some(issue) = owner_issue(
                std::process::id(),
                s.pid,
                s.shared,
                s.system_sound,
                s.active,
            ) {
                ensure!(
                    s.shared
                        && s.system_sound
                        && !s.active
                        && s.pid != std::process::id()
                        && s.pid != u32::MAX
                        && self.devices.iter().any(|ids| ids.contains(&s.endpoint))
                        && idle.insert(&s.endpoint),
                    AudioStage(issue)
                );
            }
        }
        ensure!(
            !self.devices[1].is_empty()
                && idle.len() == self.devices.iter().map(BTreeSet::len).sum::<usize>(),
            AudioStage("incomplete_system_sounds_inventory")
        );
        // A known application has a valid owner, but its audio would still
        // contaminate a playback measurement. Never stop or mute it here.
        if matches!(
            mode,
            super::AudioTest::Speakers | super::AudioTest::Tone | super::AudioTest::ChildSink
        ) {
            ensure!(
                !self.sessions.values().any(|session| session.active),
                AudioStage("application_active")
            );
        }
        Ok(if mode == super::AudioTest::ChildSink {
            super::CHILD_SINK_WATCH
        } else if matches!(mode, super::AudioTest::Speakers | super::AudioTest::Tone) {
            super::SPEAKER_WATCH
        } else {
            super::MUTED_INVENTORY
        })
    }

    /// Check the notification latch on both sides of each complete inventory.
    /// No later sample can repair an interrupted watch.
    pub fn recheck(
        &self,
        changed: &AudioChanges,
        read: impl FnOnce() -> Result<Self>,
    ) -> Result<()> {
        changed.check()?;
        let result = read().and_then(|current| {
            ensure!(
                current.devices == self.devices,
                AudioStage("topology_changed")
            );
            ensure!(
                current.sessions == self.sessions,
                AudioStage("sessions_changed")
            );
            changed.check()?;
            Ok(())
        });
        if result.is_err() {
            changed.record(AudioChanges::FAILED_READ);
        }
        result
    }
}

/// Only a complete, unchanged inventory may report blocker counts. A
/// disconnected property readback is independent of session attribution.
pub(super) fn guard_report(inventory: Result<(Snapshot, u32)>, silent: bool) -> serde_json::Value {
    let muted_inventory = silent
        && inventory.as_ref().is_ok_and(|(snapshot, samples)| {
            *samples >= 5
                && snapshot
                    .watch_label(super::AudioTest::MutedInventory)
                    .is_ok()
        });
    let quiet_console = muted_inventory
        && inventory
            .as_ref()
            .is_ok_and(|(snapshot, _)| snapshot.watch_label(super::AudioTest::Speakers).is_ok());
    let counts = inventory.as_ref().ok().map(|(snapshot, _)| {
        let mut counts = BTreeMap::<_, u32>::new();
        for issue in snapshot.issues() {
            *counts.entry(issue).or_default() += 1;
        }
        counts
    });
    let attributed = inventory.and_then(|(snapshot, samples)| {
        snapshot.require_attribution()?;
        Ok(samples)
    });
    let refusal = attributed.as_ref().err().map(|error| {
        error
            .downcast_ref::<AudioStage>()
            .map_or("unknown", |stage| stage.0)
    });
    serde_json::json!({
        "silent_playback_binding": if silent { "retained_while_disconnected" } else { "unconfirmed" },
        "muted_inventory_preflight": muted_inventory,
        "quiet_console_preflight": quiet_console,
        "console_session_samples": attributed.as_ref().ok(),
        "console_session_watch": attributed.as_ref().ok().map(|_| super::SESSION_WATCH),
        "console_session_issues": counts,
        "console_refusal": refusal,
        "routing_enabled": false,
        "isolation_verified": false
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn startup_reports_system_transitions_and_never_waives_live_or_capture_changes() {
        let changes = AudioChanges::default();
        changes.begin_startup();
        changes.session_state(
            AudioChanges::SYSTEM_RENDER_ACTIVE,
            AudioChanges::SYSTEM_RENDER_ACTIVE,
        );
        changes.session_state(AudioChanges::SYSTEM_RENDER_ACTIVE, AudioChanges::INACTIVE);
        assert_eq!(changes.finish_startup().unwrap(), 2);
        changes.check().unwrap();
        changes.session_state(
            AudioChanges::SYSTEM_RENDER_ACTIVE,
            AudioChanges::SYSTEM_RENDER_ACTIVE,
        );
        assert!(changes.check().is_err());
        for source in [
            AudioChanges::SPEAKER_SYSTEM_ACTIVE,
            AudioChanges::SYSTEM_CAPTURE_ACTIVE,
            AudioChanges::RENDER_ACTIVE,
            AudioChanges::CAPTURE_ACTIVE,
        ] {
            let changes = AudioChanges::default();
            changes.begin_startup();
            changes.session_state(source, source);
            assert!(changes.check().is_err());
        }
    }

    #[test]
    fn active_samples_cannot_be_borrowed_from_startup_or_a_different_session() {
        let mut trace = SpeakerTrace::new("speaker".to_owned());
        trace.instances.insert("first".into(), (false, 10));
        assert_eq!(trace.active_since(trace.activity()), 0);
        let start = trace.activity();
        trace.instances.insert("first".into(), (true, 11));
        trace.instances.insert("second".into(), (false, 1));
        assert_eq!(trace.active_since(start), 1);
        let next = trace.activity();
        trace.instances.insert("second".into(), (false, 3));
        assert_eq!(trace.active_since(next), 2);
    }

    #[test]
    fn only_a_new_unshared_provider_instance_on_the_pinned_output_can_be_counted() {
        let baseline = || {
            let mut s = Snapshot::default();
            s.device(true, "speaker").unwrap();
            s.device(true, "other").unwrap();
            for id in ["speaker", "other"] {
                s.session(id, id.into(), 0, true, false, true).unwrap();
            }
            s
        };
        let start = baseline();
        assert_eq!(
            start
                .watch_label(super::super::AudioTest::Speakers)
                .unwrap(),
            super::super::SPEAKER_WATCH
        );
        let provider = std::process::id();
        let sample = |id: &str, endpoint: &str, pid, shared, system| {
            let mut now = baseline();
            now.session(endpoint, id.into(), pid, shared, true, system)
                .unwrap();
            now
        };
        let changed = AudioChanges::default();
        let mut trace = SpeakerTrace::new("speaker".to_owned());
        assert_eq!(trace.result(&changed), "no_provider_session");
        for mut now in [
            sample("a", "other", provider, false, false),
            sample("a", "speaker", other_pid(), false, false),
            sample("a", "speaker", provider, true, false),
            sample("a", "speaker", provider, false, true),
        ] {
            assert!(trace.sample(&start, &mut now).is_err());
        }
        let _ = changed.speaker_created();
        let notice = |id: &str, pid| {
            let mut observed = Snapshot::default();
            observed
                .session("speaker", id.into(), pid, false, false, false)
                .unwrap();
            observed
        };
        assert!(trace.created(&start, notice("a", other_pid())).is_err());
        trace.created(&start, notice("a", provider)).unwrap();
        assert!(trace.created(&start, notice("a", provider)).is_err());
        for expected in ["unconfirmed", "provider_active"] {
            let mut now = sample("a", "speaker", provider, false, false);
            trace.sample(&start, &mut now).unwrap();
            assert!(start == now);
            assert_eq!(trace.result(&changed), expected);
        }
        let _ = changed.speaker_created();
        assert_eq!(trace.result(&changed), "unconfirmed");
        let mut both = sample("a", "speaker", provider, false, false);
        both.session("speaker", "b".into(), provider, false, false, false)
            .unwrap();
        trace.sample(&start, &mut both).unwrap();
        assert!(both == start);
        assert_eq!(trace.counts(&changed), (2, 2, 3));
        assert_eq!(trace.result(&changed), "unconfirmed");
        trace.created(&start, notice("b", provider)).unwrap();
        assert_eq!(trace.result(&changed), "provider_active");
        let _ = changed.speaker_created();
        trace.created(&start, notice("setup", provider)).unwrap();
        assert_eq!(trace.counts(&changed), (3, 3, 3));
        assert_eq!(trace.result(&changed), "provider_active");
        trace.sample(&start, &mut baseline()).unwrap();
        assert!(
            trace
                .sample(&start, &mut sample("a", "speaker", provider, false, false))
                .is_err()
        );
        for _ in 3..MAX_SPEAKER_SESSIONS {
            let _ = changed.speaker_created();
        }
        changed.check().unwrap();
        let _ = changed.speaker_created();
        assert!(changed.check().is_err());
        assert!(!changed.unexpected_creation());
        assert_eq!(
            start.new_session_reason(&sample("b", "other", provider, false, false)),
            Some("unexpected_provider_output")
        );
        assert_eq!(
            start
                .watch_label(super::super::AudioTest::ChildSink)
                .unwrap(),
            super::super::CHILD_SINK_WATCH
        );
    }

    use super::*;
    fn other_pid() -> u32 {
        if std::process::id() == 5 { 6 } else { 5 }
    }

    fn sample() -> Snapshot {
        let mut s = Snapshot::default();
        s.device(true, "render").unwrap();
        s.device(false, "capture").unwrap();
        s.session(
            "render",
            "private-instance".into(),
            other_pid(),
            false,
            false,
            false,
        )
        .unwrap();
        s
    }

    #[test]
    fn shared_or_unknown_owners_never_clear_the_console_check() {
        for active in [true, false] {
            for system in [true, false] {
                assert!(owner_issue(9, 8, false, system, active).is_none());
                for invalid in [0, u32::MAX] {
                    assert!(owner_issue(9, invalid, false, system, active).is_some());
                }
                assert!(owner_issue(9, 9, false, system, active).is_some());
                let label = owner_issue(9, 8, true, system, active).unwrap();
                assert!(label.starts_with("shared_"));
                assert_eq!(label.contains("system_sounds"), system);
                assert_eq!(label.ends_with("_active"), active);
                assert_eq!(
                    owner_issue(9, 9, true, system, active),
                    Some("provider_session")
                );
            }
        }
    }

    #[test]
    fn muted_inventory_never_establishes_console_attribution() {
        use super::super::{AudioTest, MUTED_INVENTORY};
        let snapshot = || {
            let mut s = sample();
            s.session("render", "windows1".into(), 0, true, false, true)
                .unwrap();
            s.session("capture", "windows2".into(), other_pid(), true, false, true)
                .unwrap();
            s
        };
        assert_eq!(
            snapshot().watch_label(AudioTest::MutedInventory).unwrap(),
            MUTED_INVENTORY
        );
        assert!(snapshot().watch_label(AudioTest::Attributed).is_err());
        assert!(sample().watch_label(AudioTest::MutedInventory).is_err());
        assert!(
            Snapshot::default()
                .watch_label(AudioTest::MutedInventory)
                .is_err()
        );
        for (samples, retained) in [(4, true), (5, false), (5, true)] {
            let report = guard_report(Ok((snapshot(), samples)), retained);
            assert_eq!(
                report["muted_inventory_preflight"],
                samples == 5 && retained
            );
            assert_eq!(report["quiet_console_preflight"], samples == 5 && retained);
            assert_eq!(report["console_refusal"], "shared_system_sounds_idle");
            assert!(report["console_session_watch"].is_null());
            assert!(report["console_session_samples"].is_null());
            assert_eq!(report["routing_enabled"], false);
            assert_eq!(report["isolation_verified"], false);
        }
        for change in [
            |s: &mut Session| s.active = true,
            |s: &mut Session| s.pid = std::process::id(),
            |s: &mut Session| s.pid = u32::MAX,
            |s: &mut Session| s.shared = false,
            |s: &mut Session| s.system_sound = false,
            |s: &mut Session| s.endpoint = "render".into(),
            |s: &mut Session| s.endpoint = "unknown".into(),
        ] {
            let mut bad = snapshot();
            change(bad.sessions.get_mut("windows2").unwrap());
            assert!(bad.watch_label(AudioTest::MutedInventory).is_err());
            let changed = AudioChanges::default();
            assert!(snapshot().recheck(&changed, || Ok(bad)).is_err());
            assert!(snapshot().recheck(&changed, || Ok(snapshot())).is_err());
        }
        let mut bad = snapshot();
        bad.session("render", "other".into(), other_pid(), true, false, false)
            .unwrap();
        assert!(bad.watch_label(AudioTest::MutedInventory).is_err());
        for endpoint in ["render", "capture"] {
            let mut active = snapshot();
            let instance = active.sessions.get_mut("private-instance").unwrap();
            instance.endpoint = endpoint.into();
            instance.active = true;
            assert!(active.watch_label(AudioTest::MutedInventory).is_ok());
            for mode in [AudioTest::Speakers, AudioTest::ChildSink, AudioTest::Tone] {
                assert_eq!(
                    active.watch_label(mode).unwrap_err().to_string(),
                    "application_active"
                );
            }
            let report = guard_report(Ok((active, 5)), true);
            assert_eq!(report["quiet_console_preflight"], false);
            assert_eq!(report["muted_inventory_preflight"], true);
            assert!(!report.to_string().contains("private-instance"));
        }
    }

    #[test]
    fn guard_counts_every_blocker_without_authorizing_ambiguous_audio() {
        for silent in [true, false] {
            let mut s = sample();
            s.session("render", "first".into(), 0, true, false, true)
                .unwrap();
            assert!(s.require_attribution().is_err());
            for id in ["second", "third"] {
                s.session("capture", id.into(), other_pid(), true, true, false)
                    .unwrap();
            }
            assert_eq!(
                s.require_attribution().unwrap_err().to_string(),
                "shared_session_active"
            );
            s.session(
                "render",
                "last".into(),
                std::process::id(),
                false,
                false,
                false,
            )
            .unwrap();
            let report = guard_report(Ok((s, 5)), silent);
            assert_eq!(
                report["console_session_issues"],
                serde_json::json!({
                    "provider_session": 1, "shared_session_active": 2, "shared_system_sounds_idle": 1
                })
            );
            assert_eq!(report["console_refusal"], "provider_session");
            assert_eq!(
                report["silent_playback_binding"] == "retained_while_disconnected",
                silent
            );
            assert!(report["console_session_samples"].is_null());
            assert!(report["console_session_watch"].is_null());
            assert_eq!(report["isolation_verified"], false);
            assert_eq!(report["routing_enabled"], false);
            for private in ["private-instance", "render", "capture", "first", "last"] {
                assert!(!report.to_string().contains(private));
            }
        }
    }

    #[test]
    fn guard_preserves_independent_disconnected_result_on_incomplete_inventory() {
        for stage in [None, Some("notification"), Some("session_unsubscribe")] {
            let detail = anyhow::anyhow!("sensitive endpoint");
            let error = match stage {
                Some(stage) => detail.context(AudioStage(stage)),
                None => detail,
            };
            let report = guard_report(Err(error), true);
            assert_eq!(report["console_refusal"], stage.unwrap_or("unknown"));
            assert_eq!(
                report["silent_playback_binding"],
                "retained_while_disconnected"
            );
            assert!(report["console_session_issues"].is_null());
            assert!(report["console_session_samples"].is_null());
            assert!(report["console_session_watch"].is_null());
            assert!(!report.to_string().contains("sensitive"));
        }
        let report = guard_report(Ok((sample(), 5)), false);
        assert_eq!(report["silent_playback_binding"], "unconfirmed");
        assert_eq!(report["console_session_issues"], serde_json::json!({}));
        assert!(report["console_refusal"].is_null());
        assert_eq!(report["console_session_samples"], 5);
        assert_eq!(report["console_session_watch"], super::super::SESSION_WATCH);
        assert_eq!(report["isolation_verified"], false);
        assert_eq!(report["routing_enabled"], false);
    }

    #[test]
    fn session_and_endpoint_identity_and_state_cannot_drift() {
        let expected = sample();
        let changes: &[fn(&mut Snapshot)] = &[
            |s| s.sessions.values_mut().next().unwrap().active = true,
            |s| s.sessions.values_mut().next().unwrap().pid += 1,
            |s| s.sessions.values_mut().next().unwrap().shared = true,
            |s| s.sessions.values_mut().next().unwrap().system_sound = true,
            |s| s.sessions.values_mut().next().unwrap().endpoint = "capture".into(),
            |s| {
                let (_, old) = s.sessions.pop_first().unwrap();
                s.sessions.insert("new".into(), old);
            },
            |s| s.sessions.clear(),
            |s| s.devices.swap(0, 1),
            |s| s.device(false, "added").unwrap(),
            |s| {
                s.session("capture", "new".into(), 42, false, true, false)
                    .unwrap()
            },
        ];
        for change in changes {
            let changed = AudioChanges::default();
            expected.recheck(&changed, || Ok(sample())).unwrap();
            let mut observed = sample();
            change(&mut observed);
            let error = expected.recheck(&changed, || Ok(observed)).unwrap_err();
            assert!(!error.to_string().contains("private-instance"));
            assert!(
                expected
                    .recheck(&changed, || panic!("reused invalid watch"))
                    .is_err()
            );
        }
        let mut s = sample();
        assert!(s.device(false, "render").is_err());
        assert!(
            s.session("capture", "private-instance".into(), 7, false, false, false)
                .is_err()
        );
    }

    #[test]
    fn first_audio_event_wins_and_blocks_every_further_read() {
        for (cause, expected) in [
            (AudioChanges::ENDPOINT, "notification_endpoint"),
            (AudioChanges::CREATED, "notification_session_created"),
            (
                AudioChanges::activation(true, false),
                "notification_render_active",
            ),
            (
                AudioChanges::activation(false, false),
                "notification_capture_active",
            ),
            (
                AudioChanges::activation(true, true),
                "notification_system_render_active",
            ),
            (
                AudioChanges::activation(false, true),
                "notification_system_capture_active",
            ),
            (AudioChanges::INACTIVE, "notification_session_inactive"),
            (AudioChanges::STATE, "notification_session_state"),
            (AudioChanges::EXPIRED, "notification_session_expired"),
            (
                AudioChanges::DISCONNECTED,
                "notification_session_disconnected",
            ),
            (AudioChanges::GROUPING, "notification_session_grouping"),
        ] {
            let changed = AudioChanges::default();
            let baseline = sample();
            let interrupted = baseline.recheck(&changed, || {
                changed.record(cause);
                changed.record(AudioChanges::INACTIVE);
                Ok(sample())
            });
            assert_eq!(interrupted.unwrap_err().to_string(), expected);
            let retry = baseline.recheck(&changed, || panic!("invalid inventory was read"));
            let report = guard_report(retry.map(|()| (baseline, 5)), true);
            assert_eq!(report["console_refusal"], expected);
            assert_eq!(report["muted_inventory_preflight"], false);
            assert!(report["console_session_watch"].is_null());
        }
    }

    #[test]
    fn transient_notification_or_read_failure_stops_a_stable_inventory() {
        let expected = sample();
        for notify in [false, true] {
            let changed = AudioChanges::default();
            let result = expected.recheck(&changed, || {
                if notify {
                    changed.record(AudioChanges::ENDPOINT);
                    return Ok(sample());
                }
                Err(AudioStage("control").into())
            });
            assert!(result.is_err());
            assert!(expected.recheck(&changed, || Ok(sample())).is_err());
        }
    }
}
