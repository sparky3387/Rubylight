//! Console owner operations. Keep Work settings in the same profile and
//! guard every save and irreversible action by the access journal revision.
use super::*;
use butterpollo_session::workstation::access::{AccessChange, AccessError, Snapshot, Update};
use serde::Deserialize;

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Custom {
    cpu_percent: Option<u32>,
    bandwidth_mbps: Option<u32>,
    max_fps: Option<u32>,
    gpu_limit_percent: Option<u32>,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Preserve,
    AutoDetach,
    IdleTimeout,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Idle {
    mode: Mode,
    timeout_minutes: Option<u32>,
    disconnect_on_lock: bool,
}
impl Default for Idle {
    fn default() -> Self {
        Self {
            mode: Mode::Preserve,
            timeout_minutes: None,
            disconnect_on_lock: true,
        }
    }
}
#[derive(Default)]
pub(super) struct IdleTimer {
    detached: Option<(u64, Instant)>,
}

#[derive(Debug, PartialEq, Eq)]
enum IdleAction {
    Detach,
    End(u64),
}

impl IdleTimer {
    /// The end timer belongs to a single continuous detached generation.
    /// Neither a quiet active visit nor an old visit's last input can start it.
    fn due(
        &mut self,
        policy: &Idle,
        phase: CoordinatorPhase,
        generation: u64,
        activity: Option<Instant>,
        pending: bool,
        now: Instant,
    ) -> Option<IdleAction> {
        if phase != CoordinatorPhase::Detached || policy.mode != Mode::IdleTimeout {
            self.detached = None;
        }
        let timeout = Duration::from_secs(u64::from(policy.timeout_minutes?) * 60);
        let (since, action) = match (policy.mode, phase) {
            (Mode::AutoDetach, CoordinatorPhase::Active) => (activity?, IdleAction::Detach),
            (Mode::IdleTimeout, CoordinatorPhase::Detached) => {
                let since = match self.detached {
                    Some((previous, since)) if previous == generation => since,
                    _ => now,
                };
                self.detached = Some((generation, since));
                (since, IdleAction::End(generation))
            }
            _ => return None,
        };
        (!pending && now.saturating_duration_since(since) >= timeout).then_some(action)
    }
}
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Preferences {
    custom_profile: Option<Custom>,
    idle_policy: Idle,
}
impl Preferences {
    pub(super) fn lock_policy(&self) -> LockPolicy {
        if self.idle_policy.disconnect_on_lock {
            LockPolicy::DisconnectOnLock
        } else {
            LockPolicy::ContinueIfVerified
        }
    }
    fn access(&self, snapshot: &Snapshot) -> Value {
        let mut v = json!(snapshot);
        v["idle_policy"] = json!(self.idle_policy);
        if let Some(custom) = &self.custom_profile {
            v["profile"] = json!("custom");
            v["custom_profile"] = json!(custom);
        }
        v
    }
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Management {
    #[serde(skip)]
    Status,
    Grant {
        expected_revision: u64,
        id: String,
        grant: butterpollo_session::workstation::access::Grant,
    },
    RevokeAll {
        expected_revision: u64,
    },
    Profile {
        expected_revision: u64,
        profile: String,
        custom_profile: Option<Custom>,
    },
    IdlePolicy {
        expected_revision: u64,
        idle_policy: Idle,
    },
    DisconnectController {
        expected_revision: u64,
        generation: u64,
    },
    RemoveViewer {
        expected_revision: u64,
        generation: u64,
        visit_id: String,
    },
    RevokeViewer {
        expected_revision: u64,
        generation: u64,
        visit_id: String,
        device_id: Option<String>,
    },
    EmergencyDisconnect {
        expected_revision: u64,
    },
    RestartSession {
        expected_revision: u64,
        generation: u64,
    },
    EndSession {
        expected_revision: u64,
        generation: u64,
    },
    TerminateProcess {
        expected_revision: u64,
        generation: u64,
        pid: u32,
        start_time_ms: u64,
    },
    DetachPeripheral {
        expected_revision: u64,
        generation: u64,
        kind: wire::PeripheralClass,
        attachment_id: Option<String>,
    },
    RevokePeripheral {
        expected_revision: u64,
        generation: u64,
        kind: wire::PeripheralClass,
        device_id: Option<String>,
    },
    Repair {
        expected_revision: u64,
        repair_id: String,
    },
}
fn map(e: AccessError) -> ErrorCode {
    match e {
        AccessError::Conflict => Conflict,
        AccessError::Invalid => Invalid,
        AccessError::Unavailable => Unavailable,
    }
}
fn snapshot(h: &Shared) -> Result<Snapshot, ErrorCode> {
    h.work_access
        .snapshot(&h.paired.read().map_err(|_| Unavailable)?.clients)
        .map_err(map)
}
fn save(h: &Shared, op: Update) -> Result<(Snapshot, AccessChange), ErrorCode> {
    h.work_access
        .update_with_target(&h.paired.read().map_err(|_| Unavailable)?.clients, op)
        .map_err(map)
}
pub(super) fn revoke_viewer(h: &Shared, id: &str) -> Result<(), ErrorCode> {
    let s = snapshot(h)?;
    save(
        h,
        Update::Grant {
            expected_revision: s.revision,
            id: id.to_owned(),
            grant: Default::default(),
        },
    )?;
    Ok(())
}
pub(super) fn displays(i: &Inventory) -> Vec<Value> {
    i.displays.iter().map(|d|json!({"id":d.id.to_string(),"label":format!("Display {}",d.id),
        "width":d.width,"height":d.height,"scale_percent":d.scale_pct,"orientation":d.orientation,"primary":d.primary})).collect()
}
const FILE: &str = "workstation-preferences.json";
impl Book {
    pub(super) fn load(h: &Shared) -> AnyResult<Self> {
        let preferences = match std::fs::read(h.directory.join(FILE)) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Preferences::default(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            preferences,
            ..Default::default()
        })
    }
    pub(super) fn idle<D: ChildDesktop>(&mut self, live: &mut Live<D>) {
        let Some(ws) = live.workstation() else {
            self.idle_timer = IdleTimer::default();
            return;
        };
        let last = self
            .visits
            .iter()
            .filter(|v| !v.fenced)
            .map(|v| v.last_active)
            .chain(self.browser_activity())
            .max();
        match self.idle_timer.due(
            &self.preferences.idle_policy,
            live.phase(),
            ws.generation(),
            last,
            live.admission_pending() || live.has_pending_cleanup(),
            Instant::now(),
        ) {
            Some(IdleAction::Detach) => {
                let _ = live.detach();
            }
            Some(IdleAction::End(generation)) => {
                let _ = live.end_locally(generation);
            }
            None => {}
        }
    }
}
impl<D: ChildDesktop> Engine<D> {
    pub(in crate::workstation) fn choices(
        &self,
    ) -> Option<butterpollo_media_policy::workstation::UserChoices> {
        self.book.lock().ok()?.preferences.choices()
    }
}
impl Preferences {
    pub(super) fn choices(&self) -> Option<butterpollo_media_policy::workstation::UserChoices> {
        let c = self.custom_profile.as_ref()?;
        Some(butterpollo_media_policy::workstation::UserChoices {
            max_fps: c.max_fps,
            max_bitrate_kbps: c.bandwidth_mbps.map(|n| n * 1000),
            ..Default::default()
        })
    }
}
impl<D: ChildDesktop> Engine<D> {
    pub(super) fn console(&self, h: &Shared, op: Management) -> Reply {
        use Management::*;
        let registered = runtime(h);
        let _management = registered.management.lock().map_err(|_| Unavailable)?;
        let s = snapshot(h)?;
        let (expected, generation) = match &op {
            Status => (s.revision, None),
            Grant {
                expected_revision, ..
            }
            | RevokeAll { expected_revision }
            | Profile {
                expected_revision, ..
            }
            | IdlePolicy {
                expected_revision, ..
            }
            | EmergencyDisconnect { expected_revision }
            | Repair {
                expected_revision, ..
            } => (*expected_revision, None),
            DisconnectController {
                expected_revision,
                generation,
            }
            | RemoveViewer {
                expected_revision,
                generation,
                ..
            }
            | RevokeViewer {
                expected_revision,
                generation,
                ..
            }
            | RestartSession {
                expected_revision,
                generation,
            }
            | EndSession {
                expected_revision,
                generation,
            }
            | TerminateProcess {
                expected_revision,
                generation,
                ..
            }
            | DetachPeripheral {
                expected_revision,
                generation,
                ..
            }
            | RevokePeripheral {
                expected_revision,
                generation,
                ..
            } => (*expected_revision, Some(*generation)),
        };
        if expected != s.revision {
            return Err(Conflict);
        }
        let advance = || {
            save(
                h,
                Update::Profile {
                    expected_revision: expected,
                    profile: s.profile,
                },
            )
            .map(|(s, _)| s)
        };
        // Interrupt and withdraw access before waiting for a worker or dialog.
        if matches!(op, EmergencyDisconnect { .. }) {
            let next = advance()?;
            crate::workstation::local::disconnect(h);
            return Ok(json!(next));
        }
        if matches!(op, Grant { .. } | RevokeAll { .. }) {
            let update = if let Grant {
                expected_revision,
                id,
                grant,
            } = op
            {
                Update::Grant {
                    expected_revision,
                    id,
                    grant,
                }
            } else {
                Update::RevokeAll {
                    expected_revision: expected,
                }
            };
            let (next, change) = save(h, update)?;
            runtime(h).notify();
            let target = match &change {
                AccessChange::Device(device) => Some(device.as_str()),
                _ => None,
            };
            if !h.workspaces.get().is_some_and(|e| e.invalidate(target)) {
                return Err(Unavailable);
            }
            return Ok(self
                .book
                .lock()
                .map_err(|_| Unavailable)?
                .preferences
                .access(&next));
        }
        let mut live = self.live.lock().map_err(|_| Unavailable)?;
        let mut book = self.book.lock().map_err(|_| Unavailable)?;
        book.prune(h, &mut live);
        let epoch = live.workstation().map_or(0, |s| s.generation());
        if generation.is_some_and(|n| n == 0 || n != epoch) {
            return Err(Conflict);
        }
        let mut update = Update::Profile {
            expected_revision: expected,
            profile: s.profile,
        };
        let mut prefs = book.preferences.clone();
        let mut preference = false;
        let mut viewer = None;
        let mut action = None;
        match &op {
            Status => {
                let inv = match self.inventory(&live) {
                    Ok(inv) => inv,
                    Err(error) => {
                        // The worker can exit between the last observation and
                        // this read. Only a proven isolation failure lets us
                        // show the repair controls without a live inventory.
                        let _ = live.recheck_isolation();
                        if live.phase() != CoordinatorPhase::Blocked {
                            return Err(error);
                        }
                        book.prune(h, &mut live);
                        Inventory::default()
                    }
                };
                let epoch = live.workstation().map_or(0, |s| s.generation());
                let scope = self.resources.services.presentation();
                let audience = book.audience(&scope);
                let presentation = if scope.starts_with("app-") {
                    "single_app"
                } else {
                    scope.as_str()
                };
                let affected_apps = self
                    .resources
                    .services
                    .provisioned()
                    .map(|(_, policy)| {
                        policy
                            .applications
                            .iter()
                            .filter(|a| {
                                inv.apps.iter().any(|app| {
                                    app.app_id == a.id && app.state == wire::AppState::Running
                                })
                            })
                            .map(|a| a.display_name())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let phase = match live.phase() {
                    CoordinatorPhase::Active => "active",
                    CoordinatorPhase::Starting => "starting",
                    CoordinatorPhase::Detached => "detached",
                    CoordinatorPhase::Blocked => "blocked",
                    _ => "idle",
                };
                let controller = audience.iter().find(|v| v["role"] == "controller");
                let viewers = audience
                    .iter()
                    .filter(|v| v["role"] == "viewer")
                    .collect::<Vec<_>>();
                let telemetry = inv.telemetry.map(|t| {
                    json!({
                        "sampled_at_ms": now().saturating_sub(t.sample_age_ms),
                        "bandwidth": {"value": t.bitrate_kbps, "scope":"workstation", "unit":"kbps"}
                    })
                });
                let processes = inv.processes.iter().map(|p| json!({
                    "pid": p.pid, "start_time_ms": p.created_unix_ms,
                    "protected": p.kind != wire::ProcessKind::App,
                    "name": if p.kind == wire::ProcessKind::App { "Application" } else { "Workstation worker" }
                })).collect::<Vec<_>>();
                let peripherals = inv
                    .peripherals
                    .iter()
                    .map(|p| {
                        json!({
                            "id": p.id.to_string(), "kind": p.class,
                            "label": format!("{:?}",p.class), "active": p.attached
                        })
                    })
                    .collect::<Vec<_>>();
                let repair = live.has_pending_cleanup().then(|| {
                    json!({
                        "id":"retry_cleanup", "label":"Retry cleanup",
                        "summary":"Restore changes still owned by this workstation."
                    })
                });
                return Ok(json!({
                    "enabled": true,
                    "access": book.preferences.access(&s),
                    "profile_capabilities": {
                        "cpu_percent": null, "gpu_limit_percent": null, "gpu_limit_supported": false,
                        "bandwidth_mbps": {"min":1, "max":1000, "step":1},
                        "max_fps": {"min":5, "max":240, "step":1}
                    },
                    "session": {
                        "generation": epoch, "phase": phase,
                        "controller": controller, "viewers": viewers, "telemetry": telemetry,
                        "presentation":presentation, "affected_apps":affected_apps
                    },
                    "processes": processes, "displays": displays(&inv),
                    "peripherals": peripherals, "repair": repair
                }));
            }
            Profile {
                profile,
                custom_profile,
                ..
            } => {
                if profile == "custom" {
                    let custom = custom_profile.as_ref().ok_or(Invalid)?;
                    if custom.gpu_limit_percent.is_some()
                        || custom.cpu_percent.is_some()
                        || custom.max_fps.is_some_and(|n| !(5..=240).contains(&n))
                        || custom
                            .bandwidth_mbps
                            .is_some_and(|n| !(1..=1000).contains(&n))
                    {
                        return Err(Invalid);
                    }
                    prefs.custom_profile = Some(custom.clone());
                    update = Update::Profile {
                        expected_revision: expected,
                        profile: Default::default(),
                    };
                } else {
                    if custom_profile.is_some() {
                        return Err(Invalid);
                    }
                    prefs.custom_profile = None;
                    update = Update::Profile {
                        expected_revision: expected,
                        profile: serde_json::from_value(json!(profile)).map_err(|_| Invalid)?,
                    };
                }
                preference = true;
            }
            IdlePolicy { idle_policy, .. } => {
                match (idle_policy.mode, idle_policy.timeout_minutes) {
                    (Mode::Preserve, None)
                    | (Mode::AutoDetach | Mode::IdleTimeout, Some(1..=1440)) => {}
                    _ => return Err(Invalid),
                }
                prefs.idle_policy = idle_policy.clone();
                preference = true;
            }
            RemoveViewer { visit_id, .. } | RevokeViewer { visit_id, .. } => {
                let id = visit_id.parse::<u64>().map_err(|_| Invalid)?;
                if let Some(v) = book
                    .visits
                    .iter()
                    .find(|v| v.visit == id && v.member.role == Role::Viewer)
                {
                    if let RevokeViewer { device_id, .. } = &op {
                        if device_id.as_ref().is_some_and(|d| d != &v.key) {
                            return Err(Conflict);
                        }
                        update = Update::Grant {
                            expected_revision: expected,
                            id: v.key.clone(),
                            grant: Default::default(),
                        };
                    }
                    viewer = Some(v.member.clone());
                } else if !book.has_viewer(id) {
                    return Err(Conflict);
                } else if let RevokeViewer {
                    device_id: Some(_), ..
                } = &op
                {
                    // Browser viewers have no paired device_id; reject unexpected filters.
                    return Err(Conflict);
                }
            }
            RevokePeripheral {
                device_id, kind, ..
            } => {
                let owner = book
                    .visits
                    .iter()
                    .find(|v| v.member.role == Role::Control)
                    .ok_or(Stale)?;
                if device_id.as_ref().is_some_and(|d| *d != owner.key) {
                    return Err(Conflict);
                }
                let mut g = s
                    .devices
                    .iter()
                    .find(|d| d.id == owner.key)
                    .ok_or(Conflict)?
                    .grant;
                use wire::PeripheralClass::*;
                match kind {
                    Playback => g.playback = false,
                    Microphone => g.microphone = false,
                    Webcam => g.webcam = false,
                    Printer => g.printer = false,
                    Usb => g.usb = false,
                    Tablet => g.tablet = false,
                    SecurityKey => g.security_key = false,
                    _ => return Err(Invalid),
                }
                update = Update::Grant {
                    expected_revision: expected,
                    id: owner.key.clone(),
                    grant: g,
                };
            }
            TerminateProcess {
                pid, start_time_ms, ..
            } => {
                verify_process(&live, &self.inventory(&live)?, *pid, *start_time_ms)?;
                action = Some(Action::Manage(wire::ManageOperation::TerminateProcess {
                    pid: *pid,
                    created_unix_ms: *start_time_ms,
                }));
            }
            DetachPeripheral {
                kind,
                attachment_id,
                ..
            } => {
                let items = self.inventory(&live)?;
                let mut matching = items.peripherals.iter().filter(|p| {
                    p.class == *kind
                        && p.attached
                        && attachment_id
                            .as_ref()
                            .is_none_or(|id| *id == p.id.to_string())
                });
                let peripheral = matching.next().ok_or(Conflict)?.id;
                if matching.next().is_some() {
                    return Err(Conflict);
                }
                action = Some(Action::Manage(wire::ManageOperation::DetachPeripheral {
                    peripheral,
                }));
            }
            RestartSession { .. } => action = Some(Action::RestartApps),
            Repair { repair_id, .. }
                if repair_id != "retry_cleanup" || !live.has_pending_cleanup() =>
            {
                return Err(Invalid);
            }
            _ => {}
        }
        let (next, change) = save(h, update)?;
        if preference {
            butterpollo_session::state::write_json(&h.directory.join(FILE), &prefs)
                .map_err(|_| Unavailable)?;
            if book.preferences.idle_policy != prefs.idle_policy {
                book.idle_timer = IdleTimer::default();
            }
            book.preferences = prefs;
            return Ok(book.preferences.access(&next));
        }
        if let AccessChange::Device(device) = change {
            runtime(h).notify();
            live.invalidate_access(Some(&device)).map_err(error)?;
        } else if let Some(action) = action {
            self.run(&mut live, action, || !h.work_access.disconnect_pending())?;
            if matches!(op, RestartSession { .. }) && live.phase() == CoordinatorPhase::Active {
                live.detach().map_err(error)?;
            }
        } else {
            match op {
                EndSession { .. } => {
                    // The PC owner may have requested End while a worker
                    // was exiting. Retry its exact outstanding cleanup under
                    // the validated generation before ending the desktop.
                    let pending = live.has_pending_cleanup();
                    if pending {
                        live.retry_cleanup().map_err(error)?;
                    }
                    if !pending || live.phase() != CoordinatorPhase::Ended {
                        live.end_locally(epoch).map_err(error)?;
                    }
                }
                DisconnectController { .. } => {
                    let owner = live
                        .workstation()
                        .and_then(|s| s.owner())
                        .ok_or(Conflict)?
                        .to_owned();
                    live.disconnect(&owner).map_err(error)?;
                }
                RemoveViewer { visit_id, .. } | RevokeViewer { visit_id, .. } => {
                    if let Some(member) = viewer {
                        live.disconnect(&member.device).map_err(error)?;
                    } else {
                        book.remove_browser(h, visit_id.parse().map_err(|_| Invalid)?);
                    }
                }
                Repair { .. } => live.retry_cleanup().map_err(error)?,
                _ => return Err(Invalid),
            }
        }
        book.prune(h, &mut live);
        book.update(h);
        Ok(book.preferences.access(&next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CoordinatorPhase::{Active, Blocked, Detached, Ended, Starting};

    fn policy(mode: Mode) -> Idle {
        Idle {
            mode,
            timeout_minutes: Some(1),
            ..Default::default()
        }
    }

    #[test]
    fn end_timeout_only_counts_uninterrupted_detachment_and_waits_for_approval() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut timer = IdleTimer::default();
        let policy = policy(Mode::IdleTimeout);
        for phase in [Active, Starting, Blocked, Ended] {
            assert_eq!(
                timer.due(&policy, phase, 7, Some(start), false, at(600)),
                None
            );
        }
        let mut poll = |phase, generation, pending, seconds| {
            timer.due(&policy, phase, generation, None, pending, at(seconds))
        };
        assert_eq!(poll(Detached, 8, false, 600), None);
        assert_eq!(poll(Detached, 8, false, 659), None);
        assert_eq!(poll(Active, 8, false, 660), None);
        assert_eq!(poll(Detached, 9, false, 661), None);
        // Even when admission and disconnect occurred between ticks, the
        // new generation cannot inherit a prior generation's idle time.
        assert_eq!(poll(Detached, 10, false, 721), None);
        assert_eq!(poll(Detached, 10, false, 780), None);
        assert_eq!(poll(Detached, 10, true, 781), None);
        assert_eq!(poll(Detached, 10, false, 782), Some(IdleAction::End(10)));
    }

    #[test]
    fn auto_detach_uses_latest_activity_and_never_ends_work() {
        let start = Instant::now();
        let now = start + Duration::from_secs(60);
        let mut timer = IdleTimer::default();
        let policy = policy(Mode::AutoDetach);
        let poll = |timer: &mut IdleTimer, phase, activity, pending| {
            timer.due(&policy, phase, 7, activity, pending, now)
        };
        assert_eq!(poll(&mut timer, Active, Some(now), false), None);
        assert_eq!(poll(&mut timer, Active, Some(start), true), None);
        assert_eq!(
            poll(&mut timer, Active, Some(start), false),
            Some(IdleAction::Detach)
        );
        assert_eq!(poll(&mut timer, Detached, Some(start), false), None);
        assert_eq!(
            timer.due(&Idle::default(), Active, 7, Some(start), false, now),
            None
        );
    }
}
