//! Portable host MCP bridge core, safety-guard dispatcher, and Unix loopback IPC server.
//!
//! Connects the localhost MCP wire protocol (`rubylight_native_api::mcp_ipc`) to an
//! abstract [`HostMcpBackend`] so the exact same guardrail state machine, profile
//! separation, audit redaction, panic kill-switch, and stuck-key release logic runs
//! in Linux unit/E2E tests and inside the Windows Rubylight host runtime without
//! pulling in `rmcp` or transport dependencies.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    Arc, Mutex, MutexGuard, OnceLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::{SystemTime, UNIX_EPOCH};

use butterpollo_config::config::{Config, FOLDED_KEYS, RENAMED_KEYS};
use rubylight_native_api::mcp_ipc::{
    AgentActionEntry, AgentControlAction, AgentGuard, AgentGuardConfig, AgentHudSnapshot,
    AgentState, BridgeInfo, CaptureCrop, CaptureFormat, DevConfigAction, DevFaultKind, DevLogEntry,
    DisplayGeometry, FrameCaptureResult, HeldRelease, IPC_PROTOCOL_VERSION, MAX_AUDIT_ENTRIES,
    MAX_IPC_REQUEST_BYTES, MAX_IPC_RESPONSE_BYTES, McpErrorCode, McpIpcError, McpIpcRequest,
    McpIpcResponse, McpOp, McpProfile, McpResult, McpTarget, MouseActionKind, MouseActionReq,
    MouseButton, SessionStatusResult, TelemetrySnapshot, WatchdogReport, redact_clipboard_summary,
};
use rubylight_native_api::workstation_agent::WorkstationAgentAction;

use crate::config_ext::ConfigExt;

/// Current wall-clock time in milliseconds since the Unix epoch.
pub fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Metadata describing an active isolated spectator virtual display lease.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpectatorDisplayLeaseInfo {
    pub display_id: String,
    pub width: u32,
    pub height: u32,
    pub dpi_scale_pct: u32,
    pub isolated: bool,
}

/// Stable hardware/driver identity for an owned isolated spectator virtual
/// display captured from Windows DisplayConfig and the owned `Retained` lease.
///
/// Unlike an OS GDI display name (such as `\\.\DISPLAY9`), which Windows can
/// reassign to a physical monitor after a topology change or failed driver
/// heartbeat, verifying this identity against live DisplayConfig topology
/// prevents capture or input from ever resolving onto a reassigned physical
/// display or a different virtual display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpectatorMonitorIdentity {
    /// Stable Windows monitor `device_id` (`Monitor::device_id`).
    pub device_id: String,
    /// Stable monitor interface device path (`Monitor::monitor_device_path`,
    /// e.g. `\\?\DISPLAY#RBY0001#...`).
    pub monitor_device_path: String,
    /// DisplayConfig adapter LUID `(LowPart, HighPart)`.
    pub adapter_luid: (u32, i32),
    /// DisplayConfig target ID.
    pub target_id: u32,
    /// `Retained::capture_target().1` generation observed when verified.
    pub retained_generation: u64,
}

/// Coherent, atomically captured snapshot of the backend's active isolated
/// spectator virtual display lease so `lease_token`, `display_id`,
/// `generation`, `isolated_verified`, and `monitor_identity` can never disagree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpectatorSnapshot {
    pub lease_token: u64,
    pub display_id: String,
    pub generation: u64,
    pub isolated_verified: bool,
    pub monitor_identity: Option<SpectatorMonitorIdentity>,
}

/// Expected isolated spectator lease identity and topology generation carried
/// into capture and input execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpectatorLeaseExpectation {
    pub lease_token: u64,
    pub generation: u64,
}

/// Execution-time safety guard carried from [`HostMcpDispatcher`] into backend
/// capture and input execution so spectator revocation, lease replacement,
/// topology recovery, or human-input preemption between authorization and OS
/// execution always fails closed.
#[derive(Clone, Debug)]
pub struct ExecutionGuard {
    pub expected_spectator: Option<SpectatorLeaseExpectation>,
    pub expected_human_epoch: u64,
    human_epoch: Option<Arc<AtomicU64>>,
}

impl ExecutionGuard {
    /// Constructs a guard bound to an optional spectator lease expectation and
    /// a live monotonic human/control preemption epoch counter.
    pub fn new(
        expected_spectator: Option<SpectatorLeaseExpectation>,
        expected_human_epoch: u64,
        human_epoch: Option<Arc<AtomicU64>>,
    ) -> Self {
        Self {
            expected_spectator,
            expected_human_epoch,
            human_epoch,
        }
    }

    /// Constructs an unchecked guard for direct unit-test callers invoking
    /// backend methods outside [`HostMcpDispatcher`].
    pub fn unchecked() -> Self {
        Self {
            expected_spectator: None,
            expected_human_epoch: 0,
            human_epoch: None,
        }
    }

    /// Returns the live human/control preemption epoch if wired, otherwise
    /// [`Self::expected_human_epoch`].
    pub fn current_human_epoch(&self) -> u64 {
        self.human_epoch
            .as_ref()
            .map(|epoch| epoch.load(Ordering::Acquire))
            .unwrap_or(self.expected_human_epoch)
    }

    /// Fails closed with [`McpErrorCode::Preempted`] if human input, panic
    /// kill switch, disconnect, or control revocation advanced the preemption
    /// epoch since this operation was authorized.
    pub fn check_human_epoch(&self) -> Result<(), McpIpcError> {
        if self.current_human_epoch() != self.expected_human_epoch {
            return Err(McpIpcError::new(
                McpErrorCode::Preempted,
                "agent action aborted because human input or control revocation preempted the session",
            ));
        }
        Ok(())
    }
}

/// Full pre-fault session bitrate, FEC split, pacing, and controller ownership
/// snapshot captured before applying a temporary diagnostic bandwidth cap
/// (`dev_fault_inject`) so clearing or expiring the cap restores exact state
/// without clobbering intervening client bitrate changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitrateFaultSnapshot {
    pub bitrate_kbps: u32,
    pub applied_cap_kbps: u32,
    pub fec_split_launch: u32,
    pub fec_split_full: u32,
    pub client_bitrate_owned: bool,
    pub client_bitrate_rev: u64,
    pub link_sent_live: bool,
    pub congestion_active: bool,
    pub congestion_pacing_bps: u64,
}

/// Platform-agnostic host operations exposed behind [`HostMcpDispatcher`].
pub trait HostMcpBackend: Send + Sync {
    /// Returns `(streaming, mode, active_app, geometry)`.
    fn session_status(&self) -> (bool, String, Option<String>, DisplayGeometry);

    /// Optional bridge identity and capability metadata surfaced on
    /// `session_status` JSON responses as additive `bridge_info`.
    fn bridge_info(&self) -> Option<BridgeInfo> {
        None
    }

    /// Reports whether the host's physical human-input preemption monitor
    /// (e.g. Windows Raw Input mouse/keyboard watcher) is currently healthy
    /// and able to preempt agent control on physical user input.
    ///
    /// Defaults to `true` for mock/portable test backends. Real OS backends
    /// override this to reflect live monitor health so agent control fails
    /// closed when preemption monitoring is unavailable or exited.
    fn physical_input_monitor_healthy(&self) -> bool {
        true
    }

    /// Requests an isolated spectator virtual display lease from the host.
    ///
    /// Backends without an available virtual display driver must return an
    /// explicit [`McpIpcError`] rather than pretending isolation is active.
    fn request_spectator_display(&self) -> Result<SpectatorDisplayLeaseInfo, McpIpcError> {
        Err(McpIpcError::new(
            McpErrorCode::Unsupported,
            "spectator virtual display is not supported on this backend",
        ))
    }

    /// Requests an isolated spectator virtual display lease and returns both
    /// its geometry metadata and its coherent [`SpectatorSnapshot`] carrying a
    /// unique monotonic `lease_token` and topology `generation`.
    fn request_spectator_display_lease(
        &self,
    ) -> Result<(SpectatorDisplayLeaseInfo, Option<SpectatorSnapshot>), McpIpcError> {
        let info = self.request_spectator_display()?;
        let snapshot = self.spectator_snapshot();
        Ok((info, snapshot))
    }

    /// Releases a previously acquired spectator virtual display lease.
    fn release_spectator_display(&self, _display_id: &str) {}

    /// Releases a previously acquired spectator virtual display lease ONLY if
    /// the backend's currently active lease matches `expected_lease_token`
    /// (when nonzero), preventing stale disconnects from destroying a
    /// successor session's display even if the OS reused the output name.
    fn release_spectator_display_lease(&self, display_id: &str, expected_lease_token: u64) {
        let _ = expected_lease_token;
        self.release_spectator_display(display_id);
    }

    /// Atomically snapshots the backend's active spectator virtual display
    /// lease (`lease_token`, `display_id`, `generation`, `isolated_verified`)
    /// under one lock so status reporting, reuse paths, and execution guards
    /// never observe split or stale pre-recovery display metadata.
    fn spectator_snapshot(&self) -> Option<SpectatorSnapshot> {
        None
    }

    /// Reports live verification status for any active spectator virtual display lease.
    ///
    /// Backends with dynamic topology recovery must override this (or
    /// [`Self::spectator_snapshot`]) so a failed recovery immediately
    /// invalidates `spectator_isolated` in `SessionStatus` until re-verified.
    /// Returns `None` by default, deferring to the acquired lease's `isolated`
    /// flag and the `geometry.spectator_isolated` reported by
    /// [`Self::session_status`].
    fn spectator_isolation_verified(&self) -> Option<bool> {
        self.spectator_snapshot().map(|snap| snap.isolated_verified)
    }

    /// Returns the live verified spectator virtual display output identity, if
    /// active. Backends whose OS display recovery can rename the virtual output
    /// override this (or [`Self::spectator_snapshot`]) so `SessionStatus` and
    /// `active_spectator_display_id` never expose a stale pre-recovery output name.
    fn live_spectator_display_id(&self) -> Option<String> {
        self.spectator_snapshot()
            .filter(|snap| snap.isolated_verified)
            .map(|snap| snap.display_id)
    }

    /// Verifies [`ExecutionGuard`] against the live human preemption epoch and
    /// atomic [`Self::spectator_snapshot`] before executing capture or input.
    fn verify_execution_guard(&self, guard: &ExecutionGuard) -> Result<(), McpIpcError> {
        guard.check_human_epoch()?;
        if let Some(exp) = guard.expected_spectator {
            match self.spectator_snapshot() {
                Some(snap) => {
                    if !snap.isolated_verified {
                        return Err(McpIpcError::new(
                            McpErrorCode::Internal,
                            format!(
                                "spectator virtual display {} isolation is not verified; refusing to access physical display",
                                snap.display_id
                            ),
                        ));
                    }
                    if exp.lease_token != 0 && snap.lease_token != exp.lease_token {
                        return Err(McpIpcError::new(
                            McpErrorCode::Internal,
                            "spectator virtual display lease changed mid-action; refusing to fall back to physical display",
                        ));
                    }
                    if exp.generation != 0 && snap.generation != exp.generation {
                        return Err(McpIpcError::new(
                            McpErrorCode::Internal,
                            "spectator virtual display topology generation changed mid-action; refusing to access stale display",
                        ));
                    }
                }
                None => {
                    if exp.lease_token != 0 {
                        return Err(McpIpcError::new(
                            McpErrorCode::Internal,
                            "expected isolated spectator virtual display lease is no longer active; refusing to fall back to physical display",
                        ));
                    }
                    if self.spectator_isolation_verified() == Some(false) {
                        return Err(McpIpcError::new(
                            McpErrorCode::Internal,
                            "spectator virtual display isolation is not verified; refusing to access physical display",
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Captures the active frame as packed RGBA8 bytes: `(width, height, rgba, seq)`.
    fn capture_frame_rgba(&self) -> Result<(u32, u32, Vec<u8>, u64), McpIpcError>;

    /// Guarded variant of [`Self::capture_frame_rgba`] carrying expected
    /// spectator lease identity/generation and preemption epoch.
    fn capture_frame_rgba_guarded(
        &self,
        guard: &ExecutionGuard,
    ) -> Result<(u32, u32, Vec<u8>, u64), McpIpcError> {
        self.verify_execution_guard(guard)?;
        self.capture_frame_rgba()
    }

    /// Injects a validated mouse action mapped through `geom`.
    fn inject_mouse(&self, req: &MouseActionReq, geom: &DisplayGeometry)
    -> Result<(), McpIpcError>;

    /// Guarded variant of [`Self::inject_mouse`] carrying expected spectator
    /// lease identity/generation and preemption epoch.
    fn inject_mouse_guarded(
        &self,
        req: &MouseActionReq,
        geom: &DisplayGeometry,
        guard: &ExecutionGuard,
    ) -> Result<(), McpIpcError> {
        self.verify_execution_guard(guard)?;
        self.inject_mouse(req, geom)
    }

    /// Injects Unicode text into the active target surface.
    fn inject_text(&self, text: &str) -> Result<(), McpIpcError>;

    /// Guarded variant of [`Self::inject_text`] carrying expected spectator
    /// lease identity/generation and preemption epoch (re-checked before every
    /// chunk on OS backends).
    fn inject_text_guarded(&self, text: &str, guard: &ExecutionGuard) -> Result<(), McpIpcError> {
        self.verify_execution_guard(guard)?;
        self.inject_text(text)
    }

    /// Injects a key chord such as `["Ctrl", "Shift", "P"]`.
    fn inject_hotkey(&self, keys: &[String]) -> Result<(), McpIpcError>;

    /// Guarded variant of [`Self::inject_hotkey`] carrying expected spectator
    /// lease identity/generation and preemption epoch.
    fn inject_hotkey_guarded(
        &self,
        keys: &[String],
        guard: &ExecutionGuard,
    ) -> Result<(), McpIpcError> {
        self.verify_execution_guard(guard)?;
        self.inject_hotkey(keys)
    }

    /// Releases any held keyboard keys and mouse buttons tracked by [`AgentGuard`].
    fn release_held(&self, release: &HeldRelease);

    /// Reads the host clipboard text, or `None` if empty / non-text.
    fn clipboard_get(&self) -> Result<Option<String>, McpIpcError>;

    /// Replaces the host clipboard text.
    fn clipboard_set(&self, text: &str) -> Result<(), McpIpcError>;

    /// Invoked immediately when the panic kill switch fires (e.g. interrupts
    /// `WorkstationRuntime` and tears down active non-lease agent actions).
    ///
    /// Tracked spectator display leases are already released by token via
    /// [`Self::release_spectator_display_lease`] before this hook runs, so
    /// implementations must NOT unconditionally drop active spectator leases
    /// here (a concurrent local reset + fresh acquisition could otherwise be
    /// destroyed by an older panic hook).
    fn on_panic_kill_switch(&self);

    /// Returns a lock-free telemetry snapshot.
    fn telemetry(&self) -> TelemetrySnapshot;

    /// Returns up to `limit` buffered diagnostic log entries.
    fn logs(
        &self,
        level: Option<&str>,
        target_prefix: Option<&str>,
        limit: usize,
    ) -> Vec<DevLogEntry>;

    /// Inspects or updates developer configuration (Profile B only).
    fn dev_config(
        &self,
        action: DevConfigAction,
        patch: Option<&serde_json::Value>,
        profile: Option<&str>,
    ) -> Result<serde_json::Value, McpIpcError>;

    /// Injects or clears a diagnostic test fault (Profile B only).
    ///
    /// Backends must return [`McpErrorCode::Unsupported`] for any fault kind
    /// that is not genuinely wired to the transport/session rather than
    /// claiming it was applied.
    fn dev_fault_inject(
        &self,
        kind: DevFaultKind,
        value: Option<f64>,
        duration_ms: Option<u64>,
    ) -> Result<String, McpIpcError>;

    /// Sweeps any expired timed diagnostic faults (e.g. `bandwidth_cap_kbps`
    /// with `duration_ms`), restoring session state cleanly and returning the
    /// number of restored sessions.
    fn sweep_expired_faults(&self, _now_ms: u64) -> usize {
        0
    }

    /// Optional live diagnostic fault state surfaced as additive `dev_faults`
    /// on `session_status` JSON responses when the dev profile is enabled.
    fn dev_fault_state(&self) -> Option<serde_json::Value> {
        None
    }

    /// Reports virtual display, audio route, and watchdog health (Profile B only).
    fn dev_watchdogs(&self) -> WatchdogReport;
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PendingSpectator {
    conn_id: Option<u64>,
    attempt_id: u64,
    cancelled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TrackedSpectatorLease {
    info: SpectatorDisplayLeaseInfo,
    /// Unique monotonic backend lease token (`0` only for legacy stateless mock
    /// backends that do not implement `spectator_snapshot()`).
    lease_token: u64,
}

impl TrackedSpectatorLease {
    fn matches_identity(&self, other: &Self) -> bool {
        if self.lease_token != 0 || other.lease_token != 0 {
            self.lease_token == other.lease_token
        } else {
            self.info.display_id == other.info.display_id
        }
    }
}

/// Coherent snapshot of the host MCP bridge's effective session status,
/// guardrail HUD/config, redacted audit tail, and opaque pending approval
/// request identifier (populated only while awaiting approval).
#[derive(Clone, Debug, PartialEq)]
pub struct McpSessionStatus {
    pub streaming: bool,
    pub mode: String,
    pub active_app: Option<String>,
    pub geometry: DisplayGeometry,
    pub hud: AgentHudSnapshot,
    pub config: AgentGuardConfig,
    pub recent_audit: Vec<AgentActionEntry>,
    pub pending_request_id: Option<String>,
}

/// Typed failure for native and console agent-control mutations so HTTP layers
/// map disabled control to `503 Service Unavailable`, stale/missing approval
/// `request_id`s or state conflicts to `409 Conflict`, and backend/monitor
/// failures distinctly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentActionError {
    /// Host AI agent control is disabled (`mcp_agent_control_enabled = false`).
    Disabled,
    /// Mutation conflicted with live state (missing/blank/stale `request_id`,
    /// no pending approval request, kill switch active, or cooldown active).
    Conflict(String),
    /// Backend or safety-monitor failure (e.g. unhealthy preemption monitor or
    /// failed spectator display isolation verification).
    Internal(String),
}

impl std::fmt::Display for AgentActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled => f.write_str("host AI agent control is disabled"),
            Self::Conflict(msg) | Self::Internal(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for AgentActionError {}

fn map_mcp_to_agent_action_error(err: McpIpcError) -> AgentActionError {
    match err.code {
        McpErrorCode::Disabled => AgentActionError::Disabled,
        McpErrorCode::KillSwitch
        | McpErrorCode::Preempted
        | McpErrorCode::Busy
        | McpErrorCode::Invalid => AgentActionError::Conflict(err.message),
        _ => AgentActionError::Internal(err.message),
    }
}

#[derive(Default)]
struct LeaseState {
    control: Option<u64>,
    spectator: Option<u64>,
    spectator_lease: Option<TrackedSpectatorLease>,
    /// Tracks an in-flight `request_spectator_display_lease()` call until the
    /// backend returns so concurrent acquisitions are serialized and mid-call
    /// disconnects, kill-switch trips, or denials cancel and roll back only that attempt.
    pending_spectator: Option<PendingSpectator>,
    next_spectator_attempt: u64,
    /// Opaque per-instance unique monotonic identifier (`"req-<instance>-<n>"`)
    /// for the currently pending `AwaitingApproval` control request. Present
    /// only while awaiting approval and cleared on every exit from
    /// `AwaitingApproval`.
    pending_request_id: Option<String>,
}

fn ensure_control_owner(
    leases: &mut LeaseState,
    guard_state: AgentState,
    conn_id: Option<u64>,
) -> Result<(), McpIpcError> {
    if !matches!(
        guard_state,
        AgentState::Active | AgentState::AwaitingApproval | AgentState::HumanPaused
    ) {
        leases.control = None;
    }
    if guard_state != AgentState::AwaitingApproval {
        leases.pending_request_id = None;
    }
    if let (Some(cid), Some(owner)) = (conn_id, leases.control)
        && owner != cid
    {
        return Err(McpIpcError::new(
            McpErrorCode::Busy,
            "another MCP client holds the active agent control lease",
        ));
    }
    Ok(())
}

fn ensure_spectator_owner(leases: &LeaseState, conn_id: Option<u64>) -> Result<(), McpIpcError> {
    if let (Some(cid), Some(spec_owner)) = (conn_id, leases.spectator)
        && spec_owner != cid
    {
        return Err(McpIpcError::new(
            McpErrorCode::Busy,
            "another MCP client holds the active spectator display lease",
        ));
    }
    if let (Some(cid), Some(pending)) = (conn_id, leases.pending_spectator)
        && !pending.cancelled
        && pending.conn_id.is_some_and(|owner| owner != cid)
    {
        return Err(McpIpcError::new(
            McpErrorCode::Busy,
            "another MCP client is acquiring the spectator display lease",
        ));
    }
    Ok(())
}

/// Host MCP request dispatcher enforcing [`McpProfile`] separation and every
/// [`AgentGuard`] safety rule before invoking [`HostMcpBackend`].
///
/// Lock order is strictly `guard` before `leases` (never reversed), and both
/// mutexes are always released before calling into [`HostMcpBackend`] so slow
/// capture, clipboard, display, or injection operations never block panic
/// kill-switch handling, human-input preemption, or HUD snapshot polling.
pub struct HostMcpDispatcher {
    guard: Mutex<AgentGuard>,
    leases: Mutex<LeaseState>,
    human_epoch: Arc<AtomicU64>,
    request_id_prefix: String,
    next_request_gen: AtomicU64,
    backend: Arc<dyn HostMcpBackend>,
    allow_dev: bool,
}

impl HostMcpDispatcher {
    /// Creates a new dispatcher with explicit guard configuration and dev-profile opt-in.
    pub fn new(
        config: AgentGuardConfig,
        backend: Arc<dyn HostMcpBackend>,
        allow_dev: bool,
    ) -> Self {
        Self {
            guard: Mutex::new(AgentGuard::new(config)),
            leases: Mutex::new(LeaseState::default()),
            human_epoch: Arc::new(AtomicU64::new(0)),
            request_id_prefix: uuid::Uuid::new_v4().simple().to_string(),
            next_request_gen: AtomicU64::new(1),
            backend,
            allow_dev,
        }
    }

    /// Creates a fail-closed dispatcher (disabled by default, dev profile disabled).
    pub fn disabled(backend: Arc<dyn HostMcpBackend>) -> Self {
        Self::new(AgentGuardConfig::default(), backend, false)
    }

    /// Returns whether Profile B (`dev_*`) operations are permitted.
    pub fn allow_dev(&self) -> bool {
        self.allow_dev
    }

    /// Returns whether host AI agent control is live-enabled in guard configuration.
    pub fn is_agent_control_enabled(&self) -> bool {
        self.lock_guard().config().enabled
    }

    /// Returns the currently effective [`AgentGuardConfig`].
    pub fn config(&self) -> AgentGuardConfig {
        self.lock_guard().config().clone()
    }

    /// Returns the opaque generation ID of the currently pending approval
    /// request, or `None` when not awaiting approval.
    pub fn pending_request_id(&self, now_ms: u64) -> Option<String> {
        let guard = self.lock_guard();
        let leases = self.lock_leases();
        if guard.state(now_ms) == AgentState::AwaitingApproval {
            leases.pending_request_id.clone()
        } else {
            None
        }
    }

    fn sync_pending_request_id(
        &self,
        leases: &mut LeaseState,
        prev_state: AgentState,
        new_state: AgentState,
    ) {
        if new_state == AgentState::AwaitingApproval {
            if prev_state != AgentState::AwaitingApproval || leases.pending_request_id.is_none() {
                let req_gen = self.next_request_gen.fetch_add(1, Ordering::Relaxed);
                leases.pending_request_id =
                    Some(format!("req-{}-{req_gen}", self.request_id_prefix));
            }
        } else {
            leases.pending_request_id = None;
        }
    }

    /// Returns the monotonic human/control preemption epoch counter.
    pub fn human_epoch(&self) -> u64 {
        self.human_epoch.load(Ordering::Acquire)
    }

    fn bump_human_epoch(&self) {
        self.human_epoch.fetch_add(1, Ordering::AcqRel);
    }

    fn release_tracked_spectator(&self, lease: TrackedSpectatorLease) {
        self.backend
            .release_spectator_display_lease(&lease.info.display_id, lease.lease_token);
    }

    fn acquisition_is_verified(
        &self,
        info: &SpectatorDisplayLeaseInfo,
        snap: Option<&SpectatorSnapshot>,
    ) -> bool {
        info.isolated
            && match snap {
                Some(s) => s.isolated_verified,
                None => self.backend.spectator_isolation_verified().unwrap_or(true),
            }
    }

    /// Reads one coherent atomic [`SpectatorSnapshot`] from the backend and
    /// pairs it with `lease` so `display_id`, `isolated_verified`,
    /// `lease_token`, and `generation` can never disagree.
    fn coherent_spectator_status(
        &self,
        lease: &TrackedSpectatorLease,
        geometry_isolated: bool,
    ) -> (bool, Option<String>, Option<SpectatorSnapshot>) {
        if let Some(snap) = self.backend.spectator_snapshot() {
            if lease.lease_token != 0 && snap.lease_token != lease.lease_token {
                return (false, None, None);
            }
            let verified = snap.isolated_verified;
            let display_id = verified.then(|| snap.display_id.clone());
            return (verified, display_id, Some(snap));
        }
        if lease.lease_token != 0 {
            return (false, None, None);
        }
        let verified = self
            .backend
            .spectator_isolation_verified()
            .unwrap_or(lease.info.isolated && geometry_isolated);
        let display_id = verified.then(|| {
            self.backend
                .live_spectator_display_id()
                .unwrap_or_else(|| lease.info.display_id.clone())
        });
        (verified, display_id, None)
    }

    /// Returns the display ID of the currently held spectator virtual display lease, if any.
    pub fn active_spectator_display_id(&self) -> Option<String> {
        let lease = self.lock_leases().spectator_lease.clone()?;
        if let Some(snap) = self.backend.spectator_snapshot() {
            if lease.lease_token == 0 || snap.lease_token == lease.lease_token {
                return Some(snap.display_id);
            }
            return None;
        }
        if lease.lease_token != 0 {
            return None;
        }
        Some(
            self.backend
                .live_spectator_display_id()
                .unwrap_or(lease.info.display_id),
        )
    }

    /// Returns a lightweight safety HUD snapshot for the Host Web Console.
    pub fn hud_snapshot(&self, now_ms: u64) -> AgentHudSnapshot {
        self.lock_guard().hud_snapshot(now_ms)
    }

    /// Records human input and immediately releases any preempted agent inputs.
    pub fn note_human_input(&self, now_ms: u64) -> Option<HeldRelease> {
        let held = {
            let mut guard = self.lock_guard();
            let mut leases = self.lock_leases();
            let held = guard.note_human_input(now_ms);
            if guard.state(now_ms) != AgentState::AwaitingApproval {
                leases.pending_request_id = None;
            }
            if held.is_some() {
                self.bump_human_epoch();
            }
            held
        };
        if let Some(release) = held.as_ref().filter(|r| !r.is_empty()) {
            self.backend.release_held(release);
        }
        held
    }

    /// Immediately revokes active agent control, releases held inputs and any
    /// spectator virtual display lease, and advances the preemption epoch when
    /// the host's physical-input preemption monitor loses health or exits.
    pub fn on_physical_input_monitor_unhealthy(&self, now_ms: u64) -> HeldRelease {
        let (held, detached_spectator) = {
            let mut guard = self.lock_guard();
            let mut leases = self.lock_leases();
            let cur_state = guard.state(now_ms);
            let has_held = guard.held_keys_count() > 0 || guard.held_buttons_count() > 0;
            if cur_state != AgentState::Active && !has_held {
                return HeldRelease::default();
            }
            leases.control = None;
            leases.spectator = None;
            leases.pending_request_id = None;
            if let Some(pending) = leases.pending_spectator.as_mut() {
                pending.cancelled = true;
            }
            let detached = leases.spectator_lease.take();
            self.bump_human_epoch();
            let held = if cur_state == AgentState::Active {
                guard.deny_session(now_ms)
            } else {
                guard.on_client_disconnect(now_ms)
            };
            (held, detached)
        };
        if !held.is_empty() {
            self.backend.release_held(&held);
        }
        if let Some(lease) = detached_spectator {
            self.release_tracked_spectator(lease);
        }
        held
    }

    fn require_physical_input_monitor_healthy(&self, now_ms: u64) -> Result<(), McpIpcError> {
        if self.backend.physical_input_monitor_healthy() {
            return Ok(());
        }
        let _ = self.on_physical_input_monitor_unhealthy(now_ms);
        Err(McpIpcError::new(
            McpErrorCode::Internal,
            "physical input preemption monitor is unhealthy; refusing agent control until monitoring recovers",
        ))
    }

    /// Triggers the panic kill switch, releases held inputs and any spectator
    /// display lease, and notifies [`HostMcpBackend::on_panic_kill_switch`].
    pub fn trigger_panic_kill_switch(&self, now_ms: u64) -> HeldRelease {
        let (held, detached_spectator) = {
            let mut guard = self.lock_guard();
            let mut leases = self.lock_leases();
            leases.control = None;
            leases.spectator = None;
            leases.pending_request_id = None;
            if let Some(pending) = leases.pending_spectator.as_mut() {
                pending.cancelled = true;
            }
            let detached = leases.spectator_lease.take();
            self.bump_human_epoch();
            (guard.trigger_panic_kill_switch(now_ms), detached)
        };
        if !held.is_empty() {
            self.backend.release_held(&held);
        }
        if let Some(lease) = detached_spectator {
            self.release_tracked_spectator(lease);
        }
        self.backend.on_panic_kill_switch();
        held
    }

    /// Resets the panic kill switch after explicit local human UI action.
    pub fn reset_kill_local(&self) {
        self.lock_guard().reset_kill_switch(unix_time_ms());
    }

    /// Resets the panic kill switch after explicit human action.
    pub fn reset_kill_switch(&self) {
        self.reset_kill_local();
    }

    fn check_approval_request_match(
        guard: &AgentGuard,
        leases: &LeaseState,
        now_ms: u64,
        expected_request_id: Option<&str>,
    ) -> Result<AgentState, McpIpcError> {
        if !guard.config().enabled {
            return Err(McpIpcError::new(
                McpErrorCode::Disabled,
                "agent control is disabled",
            ));
        }
        let cur_state = guard.state(now_ms);
        if cur_state == AgentState::Killed {
            return Err(McpIpcError::new(
                McpErrorCode::KillSwitch,
                "panic kill switch is active; reset from the host or client UI",
            ));
        }
        if cur_state == AgentState::HumanPaused {
            let rem = guard.cooldown_remaining_ms(now_ms);
            return Err(McpIpcError::new(
                McpErrorCode::Preempted,
                format!("human takeover cooldown active ({rem} ms remaining)"),
            ));
        }
        if let Some(raw_expected) = expected_request_id {
            let expected = raw_expected.trim();
            if expected.is_empty() {
                return Err(McpIpcError::new(
                    McpErrorCode::Invalid,
                    "approval requires a non-empty request_id matching the current pending request",
                ));
            }
            if cur_state != AgentState::AwaitingApproval {
                return Err(McpIpcError::new(
                    McpErrorCode::Invalid,
                    "no pending agent session request to approve",
                ));
            }
            match leases.pending_request_id.as_deref() {
                Some(active_id) if active_id == expected => Ok(cur_state),
                Some(_) => Err(McpIpcError::new(
                    McpErrorCode::Invalid,
                    "stale approval request_id: pending agent control request changed",
                )),
                None => Err(McpIpcError::new(
                    McpErrorCode::Invalid,
                    "no pending agent session request to approve",
                )),
            }
        } else {
            Ok(cur_state)
        }
    }

    /// Approves a specific pending approval request atomically, verifying
    /// `expected_request_id` against the live pending request under the
    /// synchronized `guard` and `leases` locks (before and after any spectator
    /// virtual display acquisition).
    pub fn approve_local_for_request(
        &self,
        expected_request_id: &str,
        now_ms: u64,
    ) -> Result<AgentState, AgentActionError> {
        self.approve_local_inner(Some(expected_request_id), now_ms)
            .map_err(map_mcp_to_agent_action_error)
    }

    /// Synchronized entry point for paired remote Native API mutations
    /// (`POST /api/native/v1/workstation/agent`).
    ///
    /// Verifies live agent-control enablement inside the synchronized guard
    /// lock BEFORE mutating state or invoking [`HostMcpBackend::on_panic_kill_switch`],
    /// returning [`AgentActionError::Disabled`] (HTTP `503`) with zero side
    /// effects when disabled. For [`WorkstationAgentAction::Approve`], binds
    /// approval atomically to `request_id` (HTTP `409` on missing/stale ID).
    pub fn apply_native_agent_action(
        &self,
        action: WorkstationAgentAction,
        request_id: Option<&str>,
        now_ms: u64,
    ) -> Result<McpSessionStatus, AgentActionError> {
        match action {
            WorkstationAgentAction::Approve => {
                let _ = self.approve_local_for_request(request_id.unwrap_or(""), now_ms)?;
                Ok(self.effective_session_status(now_ms))
            }
            WorkstationAgentAction::Deny => {
                let (held, detached_spectator) = {
                    let mut guard = self.lock_guard();
                    let mut leases = self.lock_leases();
                    if !guard.config().enabled {
                        return Err(AgentActionError::Disabled);
                    }
                    leases.control = None;
                    leases.spectator = None;
                    leases.pending_request_id = None;
                    if let Some(pending) = leases.pending_spectator.as_mut() {
                        pending.cancelled = true;
                    }
                    let detached = leases.spectator_lease.take();
                    self.bump_human_epoch();
                    (guard.deny_session(now_ms), detached)
                };
                if !held.is_empty() {
                    self.backend.release_held(&held);
                }
                if let Some(lease) = detached_spectator {
                    self.release_tracked_spectator(lease);
                }
                Ok(self.effective_session_status(now_ms))
            }
            WorkstationAgentAction::Pause => {
                let held = {
                    let mut guard = self.lock_guard();
                    let mut leases = self.lock_leases();
                    if !guard.config().enabled {
                        return Err(AgentActionError::Disabled);
                    }
                    let held = guard.note_human_input(now_ms);
                    if guard.state(now_ms) != AgentState::AwaitingApproval {
                        leases.pending_request_id = None;
                    }
                    if held.is_some() {
                        self.bump_human_epoch();
                    }
                    held
                };
                if let Some(release) = held.as_ref().filter(|r| !r.is_empty()) {
                    self.backend.release_held(release);
                }
                Ok(self.effective_session_status(now_ms))
            }
            WorkstationAgentAction::Takeover => {
                let (held, detached_spectator) = {
                    let mut guard = self.lock_guard();
                    let mut leases = self.lock_leases();
                    if !guard.config().enabled {
                        return Err(AgentActionError::Disabled);
                    }
                    leases.control = None;
                    leases.spectator = None;
                    leases.pending_request_id = None;
                    if let Some(pending) = leases.pending_spectator.as_mut() {
                        pending.cancelled = true;
                    }
                    let detached = leases.spectator_lease.take();
                    self.bump_human_epoch();
                    (guard.trigger_panic_kill_switch(now_ms), detached)
                };
                if !held.is_empty() {
                    self.backend.release_held(&held);
                }
                if let Some(lease) = detached_spectator {
                    self.release_tracked_spectator(lease);
                }
                self.backend.on_panic_kill_switch();
                Ok(self.effective_session_status(now_ms))
            }
            WorkstationAgentAction::Reset => {
                {
                    let mut guard = self.lock_guard();
                    if !guard.config().enabled {
                        return Err(AgentActionError::Disabled);
                    }
                    guard.reset_kill_switch(now_ms);
                }
                Ok(self.effective_session_status(now_ms))
            }
        }
    }

    /// Approves a pending session request from the local human operator UI.
    ///
    /// Fails closed if the host's physical-input preemption monitor is
    /// unhealthy. When `prefer_spectator_virtual_display` is configured `true`
    /// and no verified spectator display lease is active yet, automatically
    /// acquires and verifies the spectator virtual display before activating
    /// control, failing closed (leaving the session unactivated) if acquisition
    /// or isolation verification fails.
    pub fn approve_local(&self, now_ms: u64) -> Result<AgentState, McpIpcError> {
        self.approve_local_inner(None, now_ms)
    }

    fn approve_local_inner(
        &self,
        expected_request_id: Option<&str>,
        now_ms: u64,
    ) -> Result<AgentState, McpIpcError> {
        let (prefer_spectator, existing_lease, control_owner) = {
            let mut guard = self.lock_guard();
            let leases = self.lock_leases();
            let cur_state =
                Self::check_approval_request_match(&guard, &leases, now_ms, expected_request_id)?;
            if !matches!(cur_state, AgentState::AwaitingApproval | AgentState::Active) {
                return guard.approve_session(now_ms);
            }
            (
                guard.config().prefer_spectator_virtual_display,
                leases.spectator_lease.clone(),
                leases.control,
            )
        };

        self.require_physical_input_monitor_healthy(now_ms)?;

        if !prefer_spectator {
            let mut guard = self.lock_guard();
            let mut leases = self.lock_leases();
            let _ =
                Self::check_approval_request_match(&guard, &leases, now_ms, expected_request_id)?;
            let state = guard.approve_session(now_ms)?;
            leases.pending_request_id = None;
            return Ok(state);
        }

        let existing_verified = existing_lease.and_then(|lease| {
            let (verified, live_id, _) = self.coherent_spectator_status(&lease, true);
            verified.then_some((lease, live_id))
        });

        if let Some((existing, _live_id)) = existing_verified {
            self.require_physical_input_monitor_healthy(now_ms)?;
            let mut guard = self.lock_guard();
            let mut leases = self.lock_leases();
            let _ =
                Self::check_approval_request_match(&guard, &leases, now_ms, expected_request_id)?;
            if leases
                .spectator_lease
                .as_ref()
                .is_some_and(|l| l.matches_identity(&existing))
            {
                let state = guard.approve_session(now_ms)?;
                leases.pending_request_id = None;
                if leases.spectator.is_none() && leases.control.is_some() {
                    leases.spectator = leases.control;
                }
                return Ok(state);
            }
        }

        struct PendingSpectatorGuard<'a> {
            leases: &'a Mutex<LeaseState>,
            attempt_id: u64,
            armed: bool,
        }
        impl Drop for PendingSpectatorGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    let mut leases = self
                        .leases
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if leases
                        .pending_spectator
                        .is_some_and(|p| p.attempt_id == self.attempt_id)
                    {
                        leases.pending_spectator = None;
                    }
                }
            }
        }

        let attempt_id = {
            let mut guard = self.lock_guard();
            let mut leases = self.lock_leases();
            let cur_state =
                Self::check_approval_request_match(&guard, &leases, now_ms, expected_request_id)?;
            if !guard.config().prefer_spectator_virtual_display
                || !matches!(cur_state, AgentState::AwaitingApproval | AgentState::Active)
            {
                let state = guard.approve_session(now_ms)?;
                leases.pending_request_id = None;
                return Ok(state);
            }
            if leases.pending_spectator.is_some() {
                return Err(McpIpcError::new(
                    McpErrorCode::Busy,
                    "another spectator virtual display acquisition is already in progress",
                ));
            }
            leases.next_spectator_attempt = leases.next_spectator_attempt.wrapping_add(1).max(1);
            let id = leases.next_spectator_attempt;
            leases.pending_spectator = Some(PendingSpectator {
                conn_id: control_owner,
                attempt_id: id,
                cancelled: false,
            });
            id
        };
        let mut pending_guard = PendingSpectatorGuard {
            leases: &self.leases,
            attempt_id,
            armed: true,
        };

        let (lease_info, snap) = self.backend.request_spectator_display_lease()?;
        let lease_token = snap.as_ref().map(|s| s.lease_token).unwrap_or(0);
        let verified = self.acquisition_is_verified(&lease_info, snap.as_ref());
        let tracked = TrackedSpectatorLease {
            info: lease_info,
            lease_token,
        };
        if !verified {
            self.release_tracked_spectator(tracked);
            return Err(McpIpcError::new(
                McpErrorCode::Internal,
                "spectator virtual display failed isolated arrangement verification",
            ));
        }

        let monitor_healthy = self.backend.physical_input_monitor_healthy();
        let commit_result = {
            let mut guard = self.lock_guard();
            let mut leases = self.lock_leases();
            let pending = leases.pending_spectator;
            let attempt_live = pending.is_some_and(|p| p.attempt_id == attempt_id && !p.cancelled);
            if pending.is_some_and(|p| p.attempt_id == attempt_id) {
                leases.pending_spectator = None;
            }
            pending_guard.armed = false;

            let rollback_err = if !monitor_healthy {
                Some(McpIpcError::new(
                    McpErrorCode::Internal,
                    "physical input preemption monitor became unhealthy while approving session",
                ))
            } else if !guard.config().enabled || !guard.config().prefer_spectator_virtual_display {
                Some(McpIpcError::new(
                    McpErrorCode::Disabled,
                    "spectator virtual display was disabled while approving session",
                ))
            } else if let Err(err) =
                Self::check_approval_request_match(&guard, &leases, now_ms, expected_request_id)
            {
                Some(err)
            } else if !attempt_live || leases.control != control_owner {
                Some(McpIpcError::new(
                    McpErrorCode::Busy,
                    "session approval cancelled because connection or session closed mid-call",
                ))
            } else {
                None
            };

            if let Some(err) = rollback_err {
                let release_display = leases
                    .spectator_lease
                    .as_ref()
                    .is_none_or(|active| !active.matches_identity(&tracked));
                Err((tracked, release_display, err))
            } else {
                match guard.approve_session(now_ms) {
                    Ok(state) => {
                        leases.pending_request_id = None;
                        if leases.control.is_some() {
                            leases.spectator = leases.control;
                        }
                        let new_tracked = tracked.clone();
                        let replaced = leases.spectator_lease.replace(tracked);
                        Ok((new_tracked, replaced, state))
                    }
                    Err(err) => {
                        let release_display = leases
                            .spectator_lease
                            .as_ref()
                            .is_none_or(|active| !active.matches_identity(&tracked));
                        Err((tracked, release_display, err))
                    }
                }
            }
        };

        match commit_result {
            Ok((new_tracked, replaced, state)) => {
                if let Some(old) = replaced
                    && !old.matches_identity(&new_tracked)
                {
                    self.release_tracked_spectator(old);
                }
                Ok(state)
            }
            Err((acquired, release_display, err)) => {
                if release_display {
                    self.release_tracked_spectator(acquired);
                }
                Err(err)
            }
        }
    }

    /// Approves a pending session request from the human operator UI.
    pub fn approve_session(&self, now_ms: u64) -> Result<AgentState, McpIpcError> {
        self.approve_local(now_ms)
    }

    /// Denies a pending or active session from the local human operator UI and
    /// releases any held inputs and spectator lease.
    pub fn deny_local(&self, now_ms: u64) -> HeldRelease {
        let (held, detached_spectator) = {
            let mut guard = self.lock_guard();
            let mut leases = self.lock_leases();
            leases.control = None;
            leases.spectator = None;
            leases.pending_request_id = None;
            if let Some(pending) = leases.pending_spectator.as_mut() {
                pending.cancelled = true;
            }
            let detached = leases.spectator_lease.take();
            self.bump_human_epoch();
            (guard.deny_session(now_ms), detached)
        };
        if !held.is_empty() {
            self.backend.release_held(&held);
        }
        if let Some(lease) = detached_spectator {
            self.release_tracked_spectator(lease);
        }
        held
    }

    /// Denies a pending or active session and releases any held inputs and spectator lease.
    pub fn deny_session(&self, now_ms: u64) -> HeldRelease {
        self.deny_local(now_ms)
    }

    /// Updates guardrail configuration and releases held inputs / spectator lease if disabled.
    pub fn update_config(&self, config: AgentGuardConfig) -> HeldRelease {
        let disabled = !config.enabled;
        let should_release_spectator = !config.enabled || !config.prefer_spectator_virtual_display;
        let (held, detached_spectator) = {
            let mut guard = self.lock_guard();
            let mut leases = self.lock_leases();
            if disabled {
                leases.control = None;
                leases.pending_request_id = None;
            }
            let detached = if should_release_spectator {
                leases.spectator = None;
                if let Some(pending) = leases.pending_spectator.as_mut() {
                    pending.cancelled = true;
                }
                leases.spectator_lease.take()
            } else {
                None
            };
            if disabled || detached.is_some() {
                self.bump_human_epoch();
            }
            (guard.update_config(config), detached)
        };
        if !held.is_empty() {
            self.backend.release_held(&held);
        }
        if let Some(lease) = detached_spectator {
            self.release_tracked_spectator(lease);
        }
        held
    }

    /// Runs the stuck-key/button watchdog sweep and releases timed-out inputs,
    /// and expires any timed diagnostic faults whose `duration_ms` elapsed.
    pub fn sweep_watchdog(&self, now_ms: u64) -> HeldRelease {
        let held = self.lock_guard().sweep_watchdog(now_ms);
        if !held.is_empty() {
            self.backend.release_held(&held);
        }
        let _ = self.backend.sweep_expired_faults(now_ms);
        held
    }

    /// Releases the active agent lease, any held inputs, and any spectator lease on disconnect.
    pub fn on_client_disconnect(&self, now_ms: u64) -> HeldRelease {
        let (held, detached_spectator) = {
            let mut guard = self.lock_guard();
            let mut leases = self.lock_leases();
            leases.control = None;
            leases.spectator = None;
            leases.pending_request_id = None;
            if let Some(pending) = leases.pending_spectator.as_mut() {
                pending.cancelled = true;
            }
            let detached = leases.spectator_lease.take();
            self.bump_human_epoch();
            (guard.on_client_disconnect(now_ms), detached)
        };
        if !held.is_empty() {
            self.backend.release_held(&held);
        }
        if let Some(lease) = detached_spectator {
            self.release_tracked_spectator(lease);
        }
        held
    }

    /// Releases control and/or spectator leases ONLY if owned by `conn_id`, so disconnecting
    /// a read-only probe (such as `--doctor`) never revokes another client's active lease
    /// or tears down its spectator virtual display.
    ///
    /// Detaches both the spectator owner and its lease atomically under one synchronized
    /// transition so backend teardown outside the lock can never tear down a subsequent
    /// client's freshly acquired spectator display.
    pub fn on_connection_disconnect(&self, conn_id: u64, now_ms: u64) -> HeldRelease {
        let (held, detached_spectator) = {
            let mut guard = self.lock_guard();
            let mut leases = self.lock_leases();
            let owns_control = leases.control == Some(conn_id);
            if owns_control {
                leases.control = None;
                leases.pending_request_id = None;
            }
            if let Some(pending) = leases.pending_spectator.as_mut()
                && pending.conn_id == Some(conn_id)
            {
                pending.cancelled = true;
            }
            let detached = if leases.spectator == Some(conn_id) {
                leases.spectator = None;
                leases.spectator_lease.take()
            } else {
                None
            };
            if owns_control || detached.is_some() {
                self.bump_human_epoch();
            }
            let held = if owns_control {
                guard.on_client_disconnect(now_ms)
            } else {
                HeldRelease::default()
            };
            (held, detached)
        };
        if !held.is_empty() {
            self.backend.release_held(&held);
        }
        if let Some(lease) = detached_spectator {
            self.release_tracked_spectator(lease);
        }
        held
    }

    /// Dispatches one JSON-encoded [`McpIpcRequest`] line and returns a JSON response line.
    pub fn handle_json_line(&self, line: &str, now_ms: u64) -> String {
        self.handle_json_line_for_conn(None, line, now_ms)
    }

    /// Connection-scoped variant of [`Self::handle_json_line`] tracking lease ownership by `conn_id`.
    pub fn handle_json_line_for_conn(
        &self,
        conn_id: Option<u64>,
        line: &str,
        now_ms: u64,
    ) -> String {
        let resp = if line.len() > MAX_IPC_REQUEST_BYTES {
            McpIpcResponse::err(
                0,
                McpErrorCode::Invalid,
                format!("request exceeds {MAX_IPC_REQUEST_BYTES} bytes"),
            )
        } else {
            match serde_json::from_str::<McpIpcRequest>(line) {
                Ok(req) => self.handle_request_for_conn(conn_id, req, now_ms),
                Err(err) => McpIpcResponse::err(
                    0,
                    McpErrorCode::Invalid,
                    format!("malformed MCP IPC request: {err}"),
                ),
            }
        };

        let is_session_status = matches!(resp.result, Some(McpResult::SessionStatus(_)));
        let encoded = match serde_json::to_value(&resp) {
            Ok(mut value) => {
                if resp.ok && is_session_status {
                    if let Some(mut info) = self.backend.bridge_info() {
                        info.effective_guard_config = Some(self.lock_guard().config().clone());
                        if let (Some(result_obj), Ok(info_val)) = (
                            value.get_mut("result").and_then(|v| v.as_object_mut()),
                            serde_json::to_value(info),
                        ) {
                            result_obj.insert("bridge_info".to_owned(), info_val);
                        }
                    }
                    if self.allow_dev {
                        let _ = self.backend.sweep_expired_faults(now_ms);
                        if let Some(faults_val) = self.backend.dev_fault_state()
                            && let Some(result_obj) =
                                value.get_mut("result").and_then(|v| v.as_object_mut())
                        {
                            result_obj.insert("dev_faults".to_owned(), faults_val);
                        }
                    }
                }
                serde_json::to_string(&value)
            }
            Err(err) => Err(err),
        };
        let encoded = match encoded {
            Ok(s) => s,
            Err(err) => {
                let fallback = McpIpcResponse::err(
                    resp.id,
                    McpErrorCode::Internal,
                    format!("failed to serialize MCP IPC response: {err}"),
                );
                serde_json::to_string(&fallback).unwrap_or_else(|_| {
                    r#"{"id":0,"ok":false,"error":{"code":"internal","message":"serialization failed"}}"#
                        .to_owned()
                })
            }
        };

        if encoded.len() > MAX_IPC_RESPONSE_BYTES {
            let too_big = McpIpcResponse::err(
                resp.id,
                McpErrorCode::Internal,
                format!("response exceeds {MAX_IPC_RESPONSE_BYTES} bytes"),
            );
            serde_json::to_string(&too_big).unwrap_or_else(|_| {
                r#"{"id":0,"ok":false,"error":{"code":"internal","message":"response too large"}}"#
                    .to_owned()
            })
        } else {
            encoded
        }
    }

    /// Dispatches one typed [`McpIpcRequest`].
    pub fn handle_request(&self, req: McpIpcRequest, now_ms: u64) -> McpIpcResponse {
        self.handle_request_for_conn(None, req, now_ms)
    }

    /// Connection-scoped variant of [`Self::handle_request`] tracking lease ownership by `conn_id`.
    pub fn handle_request_for_conn(
        &self,
        conn_id: Option<u64>,
        req: McpIpcRequest,
        now_ms: u64,
    ) -> McpIpcResponse {
        let id = req.id;
        if req.version != IPC_PROTOCOL_VERSION {
            return McpIpcResponse::err(
                id,
                McpErrorCode::Unsupported,
                format!(
                    "unsupported IPC protocol version {} (expected {IPC_PROTOCOL_VERSION})",
                    req.version
                ),
            );
        }

        if req.op.required_profile() == McpProfile::Dev {
            if !self.allow_dev {
                return McpIpcResponse::err(
                    id,
                    McpErrorCode::Disabled,
                    "dev profile is disabled on this host bridge",
                );
            }
            if req.profile != McpProfile::Dev {
                return McpIpcResponse::err(
                    id,
                    McpErrorCode::Unsupported,
                    "dev operation requires the dev MCP profile",
                );
            }
        }

        match self.dispatch_op(conn_id, req.op, now_ms) {
            Ok(result) => McpIpcResponse::ok(id, result),
            Err(err) => McpIpcResponse::err(id, err.code, err.message),
        }
    }

    fn effective_backend_session_status(&self) -> (bool, String, Option<String>, DisplayGeometry) {
        let (streaming, mode, active_app, mut geometry) = self.backend.session_status();
        let lease = self.lock_leases().spectator_lease.clone();
        if let Some(lease) = lease {
            let (verified, display_id, _) =
                self.coherent_spectator_status(&lease, geometry.spectator_isolated);
            geometry.spectator_isolated = verified;
            geometry.display_id = display_id;
        }
        (streaming, mode, active_app, geometry)
    }

    /// Returns a coherent [`McpSessionStatus`] combining display/spectator
    /// geometry with an atomic snapshot of guardrail HUD, config, recent audit
    /// entries, and `pending_request_id` (populated only while awaiting approval).
    pub fn effective_session_status(&self, now_ms: u64) -> McpSessionStatus {
        let (streaming, mode, active_app, geometry) = self.effective_backend_session_status();
        let guard = self.lock_guard();
        let leases = self.lock_leases();
        let hud = guard.hud_snapshot(now_ms);
        let config = guard.config().clone();
        let recent_audit = guard.audit_tail(MAX_AUDIT_ENTRIES);
        let pending_request_id = if hud.state == AgentState::AwaitingApproval {
            leases.pending_request_id.clone()
        } else {
            None
        };
        McpSessionStatus {
            streaming,
            mode,
            active_app,
            geometry,
            hud,
            config,
            recent_audit,
            pending_request_id,
        }
    }

    /// Builds an [`ExecutionGuard`] carrying the expected isolated spectator
    /// lease token/generation (when spectator isolation is active) and the
    /// live human/control preemption epoch counter. Fails closed whenever
    /// spectator isolation is configured `true` (or an active spectator lease
    /// is held) without a verified, token-matching backend snapshot.
    fn build_execution_guard(
        &self,
        prefer_spectator: bool,
        active_lease: Option<TrackedSpectatorLease>,
        expected_human_epoch: u64,
    ) -> Result<ExecutionGuard, McpIpcError> {
        let expected_spectator = if prefer_spectator {
            let Some(lease) = active_lease else {
                return Err(McpIpcError::new(
                    McpErrorCode::Internal,
                    "spectator isolation is enabled but no verified spectator virtual display lease is active; refusing to access physical display",
                ));
            };
            let (verified, live_id, snapshot) = self.coherent_spectator_status(&lease, true);
            if !verified {
                let id = live_id.unwrap_or(lease.info.display_id);
                return Err(McpIpcError::new(
                    McpErrorCode::Internal,
                    format!(
                        "spectator virtual display {id} isolation is not verified; refusing to access physical display"
                    ),
                ));
            }
            Some(match snapshot {
                Some(snap) => SpectatorLeaseExpectation {
                    lease_token: snap.lease_token,
                    generation: snap.generation,
                },
                None => SpectatorLeaseExpectation {
                    lease_token: lease.lease_token,
                    generation: 0,
                },
            })
        } else if let Some(lease) = active_lease {
            let (verified, live_id, snapshot) = self.coherent_spectator_status(&lease, true);
            if !verified {
                let id = live_id.unwrap_or(lease.info.display_id);
                return Err(McpIpcError::new(
                    McpErrorCode::Internal,
                    format!(
                        "spectator virtual display {id} isolation is not verified; refusing to access physical display"
                    ),
                ));
            }
            snapshot.map(|snap| SpectatorLeaseExpectation {
                lease_token: snap.lease_token,
                generation: snap.generation,
            })
        } else {
            None
        };

        let exec_guard = ExecutionGuard::new(
            expected_spectator,
            expected_human_epoch,
            Some(Arc::clone(&self.human_epoch)),
        );
        exec_guard.check_human_epoch()?;
        Ok(exec_guard)
    }

    fn dispatch_op(
        &self,
        conn_id: Option<u64>,
        op: McpOp,
        now_ms: u64,
    ) -> Result<McpResult, McpIpcError> {
        match op {
            McpOp::SessionStatus => {
                let (streaming, mode, active_app, geometry) =
                    self.effective_backend_session_status();
                let guard = self.lock_guard();
                let agent_state = guard.state(now_ms);
                Ok(McpResult::SessionStatus(SessionStatusResult {
                    target: McpTarget::Host,
                    streaming,
                    mode,
                    active_app,
                    geometry,
                    agent_state,
                    human_override_active: agent_state == AgentState::HumanPaused,
                    cooldown_remaining_ms: guard.cooldown_remaining_ms(now_ms),
                    takeover_hotkey: guard.config().panic_hotkey.clone(),
                    held_keys: guard.held_keys_count(),
                    held_buttons: guard.held_buttons_count(),
                    audit_count: guard.audit_len(),
                }))
            }
            McpOp::AgentControl {
                action,
                reason,
                limit,
            } => self.handle_agent_control(conn_id, action, reason, limit, now_ms),
            McpOp::ScreenCapture {
                crop,
                max_width,
                max_height,
                format,
                quality: _,
                raw_rgba,
            } => self.handle_screen_capture(
                conn_id, crop, max_width, max_height, format, raw_rgba, now_ms,
            ),
            McpOp::MouseAction(mouse_req) => self.handle_mouse_action(conn_id, mouse_req, now_ms),
            McpOp::KeyboardType { text } => {
                let summary = format!("{} chars", text.chars().count());
                let (prefer_spectator, active_lease, expected_human_epoch) = {
                    let mut guard = self.lock_guard();
                    let mut leases = self.lock_leases();
                    ensure_control_owner(&mut leases, guard.state(now_ms), conn_id)?;
                    guard.authorize_action(now_ms, "keyboard_type", &summary)?;
                    (
                        guard.config().prefer_spectator_virtual_display,
                        leases.spectator_lease.clone(),
                        self.human_epoch(),
                    )
                };
                self.require_physical_input_monitor_healthy(now_ms)?;
                let exec_guard = self.build_execution_guard(
                    prefer_spectator,
                    active_lease,
                    expected_human_epoch,
                )?;
                self.backend.inject_text_guarded(&text, &exec_guard)?;
                Ok(McpResult::Ack { detail: None })
            }
            McpOp::KeyboardHotkey { keys } => {
                if keys.is_empty() {
                    return Err(McpIpcError::new(
                        McpErrorCode::Invalid,
                        "hotkey must include at least one key",
                    ));
                }
                let summary = keys.join("+");
                let (prefer_spectator, active_lease, expected_human_epoch) = {
                    let mut guard = self.lock_guard();
                    let mut leases = self.lock_leases();
                    ensure_control_owner(&mut leases, guard.state(now_ms), conn_id)?;
                    if guard.is_panic_hotkey(&keys) {
                        return Err(McpIpcError::new(
                            McpErrorCode::Invalid,
                            "agent cannot invoke the panic kill-switch hotkey",
                        ));
                    }
                    guard.authorize_action(now_ms, "keyboard_hotkey", &summary)?;
                    (
                        guard.config().prefer_spectator_virtual_display,
                        leases.spectator_lease.clone(),
                        self.human_epoch(),
                    )
                };
                self.require_physical_input_monitor_healthy(now_ms)?;
                let exec_guard = self.build_execution_guard(
                    prefer_spectator,
                    active_lease,
                    expected_human_epoch,
                )?;
                self.backend.inject_hotkey_guarded(&keys, &exec_guard)?;
                Ok(McpResult::Ack { detail: None })
            }
            McpOp::ClipboardGet => {
                {
                    let mut guard = self.lock_guard();
                    let mut leases = self.lock_leases();
                    ensure_control_owner(&mut leases, guard.state(now_ms), conn_id)?;
                    guard.authorize_action(
                        now_ms,
                        "clipboard_get",
                        &redact_clipboard_summary(0),
                    )?;
                }
                self.require_physical_input_monitor_healthy(now_ms)?;
                let text = self.backend.clipboard_get()?.unwrap_or_default();
                Ok(McpResult::Clipboard { text })
            }
            McpOp::ClipboardSet { text } => {
                {
                    let mut guard = self.lock_guard();
                    let mut leases = self.lock_leases();
                    ensure_control_owner(&mut leases, guard.state(now_ms), conn_id)?;
                    guard.authorize_action(
                        now_ms,
                        "clipboard_set",
                        &redact_clipboard_summary(text.len()),
                    )?;
                }
                self.require_physical_input_monitor_healthy(now_ms)?;
                self.backend.clipboard_set(&text)?;
                Ok(McpResult::Ack { detail: None })
            }
            McpOp::DevTelemetry => Ok(McpResult::DevTelemetry(self.backend.telemetry())),
            McpOp::DevLogs {
                level,
                target,
                limit,
            } => Ok(McpResult::DevLogs {
                entries: self.backend.logs(
                    level.as_deref(),
                    target.as_deref(),
                    limit.unwrap_or(100),
                ),
            }),
            McpOp::DevConfig {
                action,
                key,
                value_json,
                profile,
            } => self.handle_dev_config(action, key, value_json, profile),
            McpOp::DevFaultInject {
                kind,
                value,
                duration_ms,
            } => {
                let _ = self.backend.sweep_expired_faults(now_ms);
                let detail = self.backend.dev_fault_inject(kind, value, duration_ms)?;
                Ok(McpResult::DevFaultInject {
                    applied: true,
                    detail: Some(detail),
                })
            }
            McpOp::DevWatchdogs => {
                let mut report = self.backend.dev_watchdogs();
                let guard = self.lock_guard();
                report.held_keys_count = guard.held_keys_count();
                report.held_buttons_count = guard.held_buttons_count();
                Ok(McpResult::DevWatchdogs(report))
            }
        }
    }

    fn handle_agent_control(
        &self,
        conn_id: Option<u64>,
        action: AgentControlAction,
        reason: Option<String>,
        limit: Option<usize>,
        now_ms: u64,
    ) -> Result<McpResult, McpIpcError> {
        let mut release = HeldRelease::default();
        let mut detached_spectator: Option<TrackedSpectatorLease> = None;
        let mut audit = None;
        let mut spectator_display_id = None;
        let mut detail = None;

        let (state, hud) = match action {
            AgentControlAction::RequestControl => {
                let (needs_monitor_check, direct_spectator_check) = {
                    let mut guard = self.lock_guard();
                    let mut leases = self.lock_leases();
                    let cur_state = guard.state(now_ms);
                    ensure_control_owner(&mut leases, cur_state, conn_id)?;
                    ensure_spectator_owner(&leases, conn_id)?;
                    if !guard.config().enabled
                        || matches!(cur_state, AgentState::Killed | AgentState::HumanPaused)
                    {
                        let state = guard.request_control(now_ms, reason.as_deref())?;
                        return Ok(McpResult::AgentControl {
                            state,
                            hud: Some(guard.hud_snapshot(now_ms)),
                            audit: None,
                            spectator_display_id: None,
                            detail: None,
                        });
                    }
                    let will_activate =
                        !guard.config().require_session_approval || cur_state == AgentState::Active;
                    if will_activate && guard.config().prefer_spectator_virtual_display {
                        (true, Some(leases.spectator_lease.clone()))
                    } else {
                        (true, None)
                    }
                };

                if needs_monitor_check {
                    self.require_physical_input_monitor_healthy(now_ms)?;
                }

                let Some(existing_lease) = direct_spectator_check else {
                    let mut guard = self.lock_guard();
                    let mut leases = self.lock_leases();
                    let prev_state = guard.state(now_ms);
                    ensure_control_owner(&mut leases, prev_state, conn_id)?;
                    ensure_spectator_owner(&leases, conn_id)?;
                    let state = guard.request_control(now_ms, reason.as_deref())?;
                    self.sync_pending_request_id(&mut leases, prev_state, state);
                    if matches!(state, AgentState::Active | AgentState::AwaitingApproval)
                        && conn_id.is_some()
                    {
                        leases.control = conn_id;
                    }
                    return Ok(McpResult::AgentControl {
                        state,
                        hud: Some(guard.hud_snapshot(now_ms)),
                        audit: None,
                        spectator_display_id: None,
                        detail: None,
                    });
                };

                let existing_verified = existing_lease.and_then(|lease| {
                    let (verified, live_id, _) = self.coherent_spectator_status(&lease, true);
                    verified.then(|| {
                        let id = live_id.unwrap_or_else(|| lease.info.display_id.clone());
                        (lease, id)
                    })
                });

                if let Some((existing, live_id)) = existing_verified {
                    self.require_physical_input_monitor_healthy(now_ms)?;
                    let mut guard = self.lock_guard();
                    let mut leases = self.lock_leases();
                    let prev_state = guard.state(now_ms);
                    ensure_control_owner(&mut leases, prev_state, conn_id)?;
                    ensure_spectator_owner(&leases, conn_id)?;
                    if leases
                        .spectator_lease
                        .as_ref()
                        .is_some_and(|l| l.matches_identity(&existing))
                    {
                        let state = guard.request_control(now_ms, reason.as_deref())?;
                        self.sync_pending_request_id(&mut leases, prev_state, state);
                        if matches!(state, AgentState::Active | AgentState::AwaitingApproval)
                            && conn_id.is_some()
                        {
                            leases.control = conn_id;
                            if leases.spectator.is_none() {
                                leases.spectator = conn_id;
                            }
                        }
                        spectator_display_id = Some(live_id);
                        (state, guard.hud_snapshot(now_ms))
                    } else {
                        return Err(McpIpcError::new(
                            McpErrorCode::Busy,
                            "spectator display lease changed while activating control; retry request_control",
                        ));
                    }
                } else {
                    struct PendingSpectatorGuard<'a> {
                        leases: &'a Mutex<LeaseState>,
                        attempt_id: u64,
                        armed: bool,
                    }
                    impl Drop for PendingSpectatorGuard<'_> {
                        fn drop(&mut self) {
                            if self.armed {
                                let mut leases = self
                                    .leases
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                if leases
                                    .pending_spectator
                                    .is_some_and(|p| p.attempt_id == self.attempt_id)
                                {
                                    leases.pending_spectator = None;
                                }
                            }
                        }
                    }

                    let attempt_id = {
                        let mut guard = self.lock_guard();
                        let mut leases = self.lock_leases();
                        let cur_state = guard.state(now_ms);
                        ensure_control_owner(&mut leases, cur_state, conn_id)?;
                        ensure_spectator_owner(&leases, conn_id)?;
                        if !guard.config().enabled
                            || matches!(cur_state, AgentState::Killed | AgentState::HumanPaused)
                        {
                            let _ = guard.request_control(now_ms, reason.as_deref())?;
                        }
                        if leases.pending_spectator.is_some() {
                            return Err(McpIpcError::new(
                                McpErrorCode::Busy,
                                "another MCP client is already acquiring a spectator display lease",
                            ));
                        }
                        leases.next_spectator_attempt =
                            leases.next_spectator_attempt.wrapping_add(1).max(1);
                        let id = leases.next_spectator_attempt;
                        leases.pending_spectator = Some(PendingSpectator {
                            conn_id,
                            attempt_id: id,
                            cancelled: false,
                        });
                        id
                    };
                    let mut pending_guard = PendingSpectatorGuard {
                        leases: &self.leases,
                        attempt_id,
                        armed: true,
                    };

                    let (lease_info, snap) = self.backend.request_spectator_display_lease()?;
                    let lease_token = snap.as_ref().map(|s| s.lease_token).unwrap_or(0);
                    let live_id = snap
                        .as_ref()
                        .map(|s| s.display_id.clone())
                        .unwrap_or_else(|| lease_info.display_id.clone());
                    let verified = self.acquisition_is_verified(&lease_info, snap.as_ref());
                    let tracked = TrackedSpectatorLease {
                        info: lease_info,
                        lease_token,
                    };
                    if !verified {
                        self.release_tracked_spectator(tracked);
                        return Err(McpIpcError::new(
                            McpErrorCode::Internal,
                            "spectator virtual display failed isolated arrangement verification",
                        ));
                    }

                    let monitor_healthy = self.backend.physical_input_monitor_healthy();
                    let commit_result = {
                        let mut guard = self.lock_guard();
                        let mut leases = self.lock_leases();
                        let pending = leases.pending_spectator;
                        let attempt_live =
                            pending.is_some_and(|p| p.attempt_id == attempt_id && !p.cancelled);
                        if pending.is_some_and(|p| p.attempt_id == attempt_id) {
                            leases.pending_spectator = None;
                        }
                        pending_guard.armed = false;
                        let post_state = guard.state(now_ms);
                        let rollback_err = if !monitor_healthy {
                            Some(McpIpcError::new(
                                McpErrorCode::Internal,
                                "physical input preemption monitor became unhealthy while activating control",
                            ))
                        } else if !guard.config().enabled
                            || !guard.config().prefer_spectator_virtual_display
                        {
                            Some(McpIpcError::new(
                                McpErrorCode::Disabled,
                                "spectator virtual display was disabled while activating control",
                            ))
                        } else if post_state == AgentState::Killed {
                            Some(McpIpcError::new(
                                McpErrorCode::KillSwitch,
                                "panic kill switch tripped while acquiring spectator display lease",
                            ))
                        } else if let Err(err) =
                            ensure_control_owner(&mut leases, post_state, conn_id)
                        {
                            Some(err)
                        } else if let Err(err) = ensure_spectator_owner(&leases, conn_id) {
                            Some(err)
                        } else if !attempt_live {
                            Some(McpIpcError::new(
                                McpErrorCode::Busy,
                                "control activation cancelled because connection or session closed mid-call",
                            ))
                        } else {
                            None
                        };

                        if let Some(err) = rollback_err {
                            let release_display = leases
                                .spectator_lease
                                .as_ref()
                                .is_none_or(|active| !active.matches_identity(&tracked));
                            Err((tracked, release_display, err))
                        } else {
                            match guard.request_control(now_ms, reason.as_deref()) {
                                Ok(state) => {
                                    self.sync_pending_request_id(&mut leases, post_state, state);
                                    if matches!(
                                        state,
                                        AgentState::Active | AgentState::AwaitingApproval
                                    ) && conn_id.is_some()
                                    {
                                        leases.control = conn_id;
                                    }
                                    if conn_id.is_some() {
                                        leases.spectator = conn_id;
                                    }
                                    let new_tracked = tracked.clone();
                                    let replaced = leases.spectator_lease.replace(tracked);
                                    Ok((
                                        live_id,
                                        new_tracked,
                                        replaced,
                                        state,
                                        guard.hud_snapshot(now_ms),
                                    ))
                                }
                                Err(err) => {
                                    let release_display = leases
                                        .spectator_lease
                                        .as_ref()
                                        .is_none_or(|active| !active.matches_identity(&tracked));
                                    Err((tracked, release_display, err))
                                }
                            }
                        }
                    };

                    match commit_result {
                        Ok((new_live_id, new_tracked, replaced, state, hud)) => {
                            if let Some(old) = replaced
                                && !old.matches_identity(&new_tracked)
                            {
                                self.release_tracked_spectator(old);
                            }
                            spectator_display_id = Some(new_live_id);
                            detail = Some(
                                "agent control activated on isolated spectator virtual display"
                                    .to_owned(),
                            );
                            (state, hud)
                        }
                        Err((acquired, release_display, err)) => {
                            if release_display {
                                self.release_tracked_spectator(acquired);
                            }
                            return Err(err);
                        }
                    }
                }
            }
            AgentControlAction::ReleaseControl => {
                let mut guard = self.lock_guard();
                let mut leases = self.lock_leases();
                ensure_control_owner(&mut leases, guard.state(now_ms), conn_id)?;
                ensure_spectator_owner(&leases, conn_id)?;
                leases.control = None;
                leases.spectator = None;
                leases.pending_request_id = None;
                if let Some(pending) = leases.pending_spectator.as_mut() {
                    pending.cancelled = true;
                }
                detached_spectator = leases.spectator_lease.take();
                self.bump_human_epoch();
                release = guard.release_control(now_ms);
                (guard.state(now_ms), guard.hud_snapshot(now_ms))
            }
            AgentControlAction::SelectSpectatorDisplay => {
                let check_spectator_preconditions = |guard: &AgentGuard,
                                                     leases: &mut LeaseState|
                 -> Result<(), McpIpcError> {
                    if !guard.config().enabled {
                        return Err(McpIpcError::new(
                            McpErrorCode::Disabled,
                            "MCP computer use is disabled in host configuration",
                        ));
                    }
                    if !guard.config().prefer_spectator_virtual_display {
                        return Err(McpIpcError::new(
                            McpErrorCode::Disabled,
                            "spectator virtual display is disabled (mcp_spectator_virtual_display = false)",
                        ));
                    }
                    let cur_state = guard.state(now_ms);
                    if cur_state == AgentState::Killed {
                        return Err(McpIpcError::new(
                            McpErrorCode::KillSwitch,
                            "panic kill switch is active; reset from the host or client UI",
                        ));
                    }
                    if cur_state == AgentState::AwaitingApproval {
                        return Err(McpIpcError::new(
                            McpErrorCode::Busy,
                            "agent session is awaiting human approval",
                        ));
                    }
                    ensure_control_owner(leases, cur_state, conn_id)?;
                    if let (Some(cid), Some(spec_owner)) = (conn_id, leases.spectator)
                        && spec_owner != cid
                    {
                        return Err(McpIpcError::new(
                            McpErrorCode::Busy,
                            "another MCP client holds the active spectator display lease",
                        ));
                    }
                    if leases.pending_spectator.is_some() {
                        return Err(McpIpcError::new(
                            McpErrorCode::Busy,
                            "another MCP client is already acquiring a spectator display lease",
                        ));
                    }
                    Ok(())
                };

                let existing = {
                    let guard = self.lock_guard();
                    let mut leases = self.lock_leases();
                    check_spectator_preconditions(&guard, &mut leases)?;
                    leases.spectator_lease.clone()
                };

                let existing_verified = existing.and_then(|lease| {
                    let (verified, live_id, _) = self.coherent_spectator_status(&lease, true);
                    verified.then(|| {
                        let id = live_id.unwrap_or_else(|| lease.info.display_id.clone());
                        (lease, id)
                    })
                });

                let mut reused_snapshot = None;
                if let Some((existing_lease, live_id)) = existing_verified {
                    let guard = self.lock_guard();
                    let mut leases = self.lock_leases();
                    check_spectator_preconditions(&guard, &mut leases)?;
                    if leases
                        .spectator_lease
                        .as_ref()
                        .is_some_and(|l| l.matches_identity(&existing_lease))
                    {
                        if leases.spectator.is_none() && conn_id.is_some() {
                            leases.spectator = conn_id;
                        }
                        spectator_display_id = Some(live_id);
                        detail = Some("spectator virtual display lease active".to_owned());
                        reused_snapshot = Some((guard.state(now_ms), guard.hud_snapshot(now_ms)));
                    }
                }

                if let Some(snapshot) = reused_snapshot {
                    snapshot
                } else {
                    struct PendingSpectatorGuard<'a> {
                        leases: &'a Mutex<LeaseState>,
                        attempt_id: u64,
                        armed: bool,
                    }
                    impl Drop for PendingSpectatorGuard<'_> {
                        fn drop(&mut self) {
                            if self.armed {
                                let mut leases = self
                                    .leases
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                if leases
                                    .pending_spectator
                                    .is_some_and(|p| p.attempt_id == self.attempt_id)
                                {
                                    leases.pending_spectator = None;
                                }
                            }
                        }
                    }

                    let attempt_id = {
                        let guard = self.lock_guard();
                        let mut leases = self.lock_leases();
                        check_spectator_preconditions(&guard, &mut leases)?;
                        leases.next_spectator_attempt =
                            leases.next_spectator_attempt.wrapping_add(1).max(1);
                        let id = leases.next_spectator_attempt;
                        leases.pending_spectator = Some(PendingSpectator {
                            conn_id,
                            attempt_id: id,
                            cancelled: false,
                        });
                        id
                    };
                    let mut pending_guard = PendingSpectatorGuard {
                        leases: &self.leases,
                        attempt_id,
                        armed: true,
                    };

                    let (lease_info, snap) = self.backend.request_spectator_display_lease()?;
                    let lease_token = snap.as_ref().map(|s| s.lease_token).unwrap_or(0);
                    let live_id = snap
                        .as_ref()
                        .map(|s| s.display_id.clone())
                        .unwrap_or_else(|| lease_info.display_id.clone());
                    let verified = self.acquisition_is_verified(&lease_info, snap.as_ref());
                    let tracked = TrackedSpectatorLease {
                        info: lease_info,
                        lease_token,
                    };
                    if !verified {
                        self.release_tracked_spectator(tracked);
                        return Err(McpIpcError::new(
                            McpErrorCode::Internal,
                            "spectator virtual display failed isolated arrangement verification",
                        ));
                    }

                    let commit_result = {
                        let guard = self.lock_guard();
                        let mut leases = self.lock_leases();
                        let pending = leases.pending_spectator;
                        let attempt_live =
                            pending.is_some_and(|p| p.attempt_id == attempt_id && !p.cancelled);
                        if pending.is_some_and(|p| p.attempt_id == attempt_id) {
                            leases.pending_spectator = None;
                        }
                        pending_guard.armed = false;
                        let post_state = guard.state(now_ms);
                        let rollback_err = if !guard.config().enabled
                            || !guard.config().prefer_spectator_virtual_display
                        {
                            Some(McpIpcError::new(
                                McpErrorCode::Disabled,
                                "spectator virtual display was disabled while acquiring lease",
                            ))
                        } else if post_state == AgentState::Killed {
                            Some(McpIpcError::new(
                                McpErrorCode::KillSwitch,
                                "panic kill switch tripped while acquiring spectator display lease",
                            ))
                        } else if post_state == AgentState::AwaitingApproval {
                            Some(McpIpcError::new(
                                McpErrorCode::Busy,
                                "agent session entered awaiting-approval while acquiring spectator display lease",
                            ))
                        } else if let Err(err) =
                            ensure_control_owner(&mut leases, post_state, conn_id)
                        {
                            Some(err)
                        } else if let (Some(cid), Some(spec_owner)) = (conn_id, leases.spectator)
                            && spec_owner != cid
                        {
                            Some(McpIpcError::new(
                                McpErrorCode::Busy,
                                "another MCP client holds the active spectator display lease",
                            ))
                        } else if !attempt_live {
                            Some(McpIpcError::new(
                                McpErrorCode::Busy,
                                "spectator display acquisition cancelled because connection or session closed mid-call",
                            ))
                        } else {
                            None
                        };

                        if let Some(err) = rollback_err {
                            let release_display = leases
                                .spectator_lease
                                .as_ref()
                                .is_none_or(|active| !active.matches_identity(&tracked));
                            Err((tracked, release_display, err))
                        } else {
                            if conn_id.is_some() {
                                leases.spectator = conn_id;
                            }
                            let new_tracked = tracked.clone();
                            let replaced = leases.spectator_lease.replace(tracked);
                            Ok((
                                live_id,
                                new_tracked,
                                replaced,
                                post_state,
                                guard.hud_snapshot(now_ms),
                            ))
                        }
                    };

                    match commit_result {
                        Ok((new_live_id, new_tracked, replaced, post_state, hud)) => {
                            if let Some(old) = replaced
                                && !old.matches_identity(&new_tracked)
                            {
                                self.release_tracked_spectator(old);
                            }
                            spectator_display_id = Some(new_live_id);
                            detail = Some("spectator virtual display lease acquired".to_owned());
                            (post_state, hud)
                        }
                        Err((acquired, release_display, err)) => {
                            if release_display {
                                self.release_tracked_spectator(acquired);
                            }
                            return Err(err);
                        }
                    }
                }
            }
            AgentControlAction::PauseForHuman => {
                let mut guard = self.lock_guard();
                let mut leases = self.lock_leases();
                ensure_control_owner(&mut leases, guard.state(now_ms), conn_id)?;
                if let Some(held) = guard.note_human_input(now_ms) {
                    self.bump_human_epoch();
                    release = held;
                }
                if guard.state(now_ms) != AgentState::AwaitingApproval {
                    leases.pending_request_id = None;
                }
                (guard.state(now_ms), guard.hud_snapshot(now_ms))
            }
            AgentControlAction::ApproveSession
            | AgentControlAction::DenySession
            | AgentControlAction::ResetKillSwitch => {
                return Err(McpIpcError::new(
                    McpErrorCode::Unsupported,
                    "human approval, denial, and kill-switch reset are local UI actions and cannot be triggered over MCP IPC",
                ));
            }
            AgentControlAction::Status => {
                let guard = self.lock_guard();
                (guard.state(now_ms), guard.hud_snapshot(now_ms))
            }
            AgentControlAction::AuditTail => {
                let guard = self.lock_guard();
                let entries = guard.audit_tail(limit.unwrap_or(MAX_AUDIT_ENTRIES));
                audit = Some(entries);
                (guard.state(now_ms), guard.hud_snapshot(now_ms))
            }
        };

        if !release.is_empty() {
            self.backend.release_held(&release);
        }
        if let Some(lease) = detached_spectator {
            self.release_tracked_spectator(lease);
        }

        Ok(McpResult::AgentControl {
            state,
            hud: Some(hud),
            audit,
            spectator_display_id,
            detail,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_screen_capture(
        &self,
        conn_id: Option<u64>,
        crop: Option<CaptureCrop>,
        max_width: Option<u32>,
        max_height: Option<u32>,
        format: Option<CaptureFormat>,
        raw_rgba: bool,
        now_ms: u64,
    ) -> Result<McpResult, McpIpcError> {
        if !raw_rgba && matches!(format, Some(CaptureFormat::Webp | CaptureFormat::Jpeg)) {
            return Err(McpIpcError::new(
                McpErrorCode::Unsupported,
                "only PNG and raw RGBA capture formats are supported by the host bridge",
            ));
        }

        let (prefer_spectator, active_lease, expected_human_epoch) = {
            let mut guard = self.lock_guard();
            let mut leases = self.lock_leases();
            ensure_control_owner(&mut leases, guard.state(now_ms), conn_id)?;
            guard.authorize_action(now_ms, "screen_capture", "frame")?;
            (
                guard.config().prefer_spectator_virtual_display,
                leases.spectator_lease.clone(),
                self.human_epoch(),
            )
        };

        self.require_physical_input_monitor_healthy(now_ms)?;
        let exec_guard =
            self.build_execution_guard(prefer_spectator, active_lease, expected_human_epoch)?;
        let (_, _, _, geometry) = self.effective_backend_session_status();
        let (src_w, src_h, src_rgba, seq) = self.backend.capture_frame_rgba_guarded(&exec_guard)?;
        let expected_len = (src_w as usize)
            .checked_mul(src_h as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| McpIpcError::new(McpErrorCode::Internal, "frame size overflow"))?;
        if src_rgba.len() != expected_len {
            return Err(McpIpcError::new(
                McpErrorCode::Internal,
                format!(
                    "captured RGBA buffer length {} does not match {src_w}x{src_h}x4",
                    src_rgba.len()
                ),
            ));
        }

        let (mut width, mut height, mut rgba) = match crop {
            Some(c) => crop_rgba(src_w, src_h, &src_rgba, c)?,
            None => (src_w, src_h, src_rgba),
        };

        if let Some((target_w, target_h)) = scaled_dimensions(width, height, max_width, max_height)
        {
            rgba = downscale_rgba_nearest(width, height, &rgba, target_w, target_h);
            width = target_w;
            height = target_h;
        }

        let frame_hash = fnv1a_64(&rgba);
        let (rgba_base64, encoded_base64, out_format) = if raw_rgba {
            (Some(base64_encode(&rgba)), None, None)
        } else {
            let png_bytes = encode_png(width, height, &rgba)?;
            (
                None,
                Some(base64_encode(&png_bytes)),
                Some(CaptureFormat::Png),
            )
        };

        Ok(McpResult::ScreenCapture(FrameCaptureResult {
            width,
            height,
            rgba_base64,
            encoded_base64,
            format: out_format,
            geometry,
            seq,
            frame_hash,
        }))
    }

    fn handle_mouse_action(
        &self,
        conn_id: Option<u64>,
        mouse_req: MouseActionReq,
        now_ms: u64,
    ) -> Result<McpResult, McpIpcError> {
        let (_, _, _, geom) = self.effective_backend_session_status();
        validate_mouse_req(&mouse_req, &geom)?;
        let summary = format!("{:?}", mouse_req.kind);
        let button = mouse_req.button.unwrap_or(MouseButton::Left);

        enum ButtonOp {
            Down {
                epoch: u64,
                previous_down_ms: Option<u64>,
            },
            Up {
                epoch: u64,
            },
            Other,
        }

        let precheck = {
            let guard = self.lock_guard();
            let leases = self.lock_leases();
            (
                guard.config().enabled && guard.state(now_ms) == AgentState::Active,
                guard.config().prefer_spectator_virtual_display,
                leases.spectator_lease.clone(),
                self.human_epoch(),
            )
        };
        if precheck.0 {
            self.require_physical_input_monitor_healthy(now_ms)?;
            let _ = self.build_execution_guard(precheck.1, precheck.2, precheck.3)?;
        }

        let (button_op, prefer_spectator, active_lease, expected_human_epoch) = {
            let mut guard = self.lock_guard();
            let mut leases = self.lock_leases();
            ensure_control_owner(&mut leases, guard.state(now_ms), conn_id)?;
            guard.authorize_action(now_ms, "mouse_action", &summary)?;
            let op = match mouse_req.kind {
                MouseActionKind::Down => {
                    let previous_down_ms = guard.note_button_down(button, now_ms);
                    ButtonOp::Down {
                        epoch: guard.preempt_epoch(),
                        previous_down_ms,
                    }
                }
                MouseActionKind::Up => ButtonOp::Up {
                    epoch: guard.preempt_epoch(),
                },
                MouseActionKind::Move
                | MouseActionKind::Click
                | MouseActionKind::DoubleClick
                | MouseActionKind::RightClick
                | MouseActionKind::Drag
                | MouseActionKind::Scroll => ButtonOp::Other,
            };
            (
                op,
                guard.config().prefer_spectator_virtual_display,
                leases.spectator_lease.clone(),
                self.human_epoch(),
            )
        };

        let inject_res = self
            .require_physical_input_monitor_healthy(now_ms)
            .and_then(|()| {
                self.build_execution_guard(prefer_spectator, active_lease, expected_human_epoch)
            })
            .and_then(|exec_guard| {
                self.backend
                    .inject_mouse_guarded(&mouse_req, &geom, &exec_guard)
            });

        if let Err(err) = inject_res {
            if let ButtonOp::Down {
                epoch,
                previous_down_ms,
            } = button_op
            {
                self.lock_guard()
                    .rollback_button_down(button, epoch, now_ms, previous_down_ms);
            }
            return Err(err);
        }

        match button_op {
            ButtonOp::Down { epoch, .. } => {
                let preempt_err = {
                    let guard = self.lock_guard();
                    let cur_state = guard.state(now_ms);
                    if guard.preempt_epoch() != epoch
                        || cur_state != AgentState::Active
                        || guard.held_buttons_count() == 0
                    {
                        let code = match cur_state {
                            AgentState::Killed => McpErrorCode::KillSwitch,
                            AgentState::Disabled => McpErrorCode::Disabled,
                            _ => McpErrorCode::Preempted,
                        };
                        Some(McpIpcError::new(
                            code,
                            "mouse down was preempted mid-injection; button released",
                        ))
                    } else {
                        None
                    }
                };
                if let Some(err) = preempt_err {
                    self.backend.release_held(&HeldRelease {
                        keys: Vec::new(),
                        buttons: vec![button],
                    });
                    return Err(err);
                }
            }
            ButtonOp::Up { epoch } => {
                let mut guard = self.lock_guard();
                if guard.preempt_epoch() == epoch {
                    guard.note_button_up(button, now_ms);
                }
            }
            ButtonOp::Other => {}
        }

        Ok(McpResult::Ack { detail: None })
    }

    fn handle_dev_config(
        &self,
        action: DevConfigAction,
        key: Option<String>,
        value_json: Option<String>,
        profile: Option<String>,
    ) -> Result<McpResult, McpIpcError> {
        let patch = match (key, value_json) {
            (Some(k), Some(raw)) => {
                let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(|err| {
                    McpIpcError::new(
                        McpErrorCode::Invalid,
                        format!("invalid value_json for key {k:?}: {err}"),
                    )
                })?;
                let mut map = serde_json::Map::new();
                map.insert(k, parsed);
                Some(serde_json::Value::Object(map))
            }
            (Some(k), None) => {
                let mut map = serde_json::Map::new();
                map.insert(k, serde_json::Value::Null);
                Some(serde_json::Value::Object(map))
            }
            (None, Some(raw)) => {
                let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(|err| {
                    McpIpcError::new(
                        McpErrorCode::Invalid,
                        format!("invalid value_json payload: {err}"),
                    )
                })?;
                Some(parsed)
            }
            (None, None) => None,
        };

        let value = self
            .backend
            .dev_config(action, patch.as_ref(), profile.as_deref())?;
        let json = serde_json::to_string(&value).map_err(|err| {
            McpIpcError::new(
                McpErrorCode::Internal,
                format!("failed to serialize dev config response: {err}"),
            )
        })?;
        Ok(McpResult::DevConfig {
            json: Some(json),
            applied: Some(matches!(
                action,
                DevConfigAction::Patch | DevConfigAction::SwitchProfile
            )),
            detail: None,
        })
    }

    fn lock_guard(&self) -> MutexGuard<'_, AgentGuard> {
        self.guard
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_leases(&self) -> MutexGuard<'_, LeaseState> {
        self.leases
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Drop for HostMcpDispatcher {
    fn drop(&mut self) {
        if let Some(lease) = self.lock_leases().spectator_lease.take() {
            self.release_tracked_spectator(lease);
        }
    }
}

fn validate_mouse_req(req: &MouseActionReq, geom: &DisplayGeometry) -> Result<(), McpIpcError> {
    let check_xy = |x: Option<f64>, y: Option<f64>, label: &str| -> Result<(), McpIpcError> {
        match (x, y) {
            (Some(px), Some(py)) => geom
                .logical_to_stream(px, py)
                .map(|_| ())
                .map_err(|msg| McpIpcError::new(McpErrorCode::Invalid, format!("{label}: {msg}"))),
            (None, None) if req.kind == MouseActionKind::Scroll => Ok(()),
            _ => Err(McpIpcError::new(
                McpErrorCode::Invalid,
                format!("{label} requires both x and y coordinates"),
            )),
        }
    };

    match req.kind {
        MouseActionKind::Scroll => check_xy(req.x, req.y, "scroll"),
        MouseActionKind::Drag => {
            check_xy(req.x, req.y, "drag start")?;
            check_xy(req.to_x, req.to_y, "drag end")
        }
        MouseActionKind::Move
        | MouseActionKind::Click
        | MouseActionKind::DoubleClick
        | MouseActionKind::RightClick
        | MouseActionKind::Down
        | MouseActionKind::Up => check_xy(req.x, req.y, "pointer"),
    }
}

fn crop_rgba(
    src_w: u32,
    src_h: u32,
    src: &[u8],
    crop: CaptureCrop,
) -> Result<(u32, u32, Vec<u8>), McpIpcError> {
    if crop.width == 0 || crop.height == 0 {
        return Err(McpIpcError::new(
            McpErrorCode::Invalid,
            "crop dimensions must be nonzero",
        ));
    }
    let end_x = crop
        .x
        .checked_add(crop.width)
        .ok_or_else(|| McpIpcError::new(McpErrorCode::Invalid, "crop x overflow"))?;
    let end_y = crop
        .y
        .checked_add(crop.height)
        .ok_or_else(|| McpIpcError::new(McpErrorCode::Invalid, "crop y overflow"))?;
    if end_x > src_w || end_y > src_h {
        return Err(McpIpcError::new(
            McpErrorCode::Invalid,
            "crop rectangle exceeds captured frame bounds",
        ));
    }

    let row_bytes = crop.width as usize * 4;
    let src_stride = src_w as usize * 4;
    let mut out = Vec::with_capacity(row_bytes * crop.height as usize);
    for y in crop.y..end_y {
        let start = y as usize * src_stride + crop.x as usize * 4;
        out.extend_from_slice(&src[start..start + row_bytes]);
    }
    Ok((crop.width, crop.height, out))
}

fn scaled_dimensions(
    width: u32,
    height: u32,
    max_width: Option<u32>,
    max_height: Option<u32>,
) -> Option<(u32, u32)> {
    if width == 0 || height == 0 {
        return None;
    }
    let scale_w = max_width
        .filter(|&mw| mw > 0 && mw < width)
        .map(|mw| f64::from(mw) / f64::from(width))
        .unwrap_or(1.0);
    let scale_h = max_height
        .filter(|&mh| mh > 0 && mh < height)
        .map(|mh| f64::from(mh) / f64::from(height))
        .unwrap_or(1.0);
    let scale = scale_w.min(scale_h);
    if scale >= 1.0 {
        return None;
    }
    let target_w = ((f64::from(width) * scale).round() as u32).max(1);
    let target_h = ((f64::from(height) * scale).round() as u32).max(1);
    if target_w == width && target_h == height {
        None
    } else {
        Some((target_w, target_h))
    }
}

fn downscale_rgba_nearest(src_w: u32, src_h: u32, src: &[u8], dst_w: u32, dst_h: u32) -> Vec<u8> {
    let mut out = vec![0u8; dst_w as usize * dst_h as usize * 4];
    for dy in 0..dst_h {
        let sy = ((u64::from(dy) * u64::from(src_h)) / u64::from(dst_h)) as usize;
        for dx in 0..dst_w {
            let sx = ((u64::from(dx) * u64::from(src_w)) / u64::from(dst_w)) as usize;
            let src_idx = (sy * src_w as usize + sx) * 4;
            let dst_idx = (dy as usize * dst_w as usize + dx as usize) * 4;
            out[dst_idx..dst_idx + 4].copy_from_slice(&src[src_idx..src_idx + 4]);
        }
    }
    out
}

fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, McpIpcError> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|err| {
            McpIpcError::new(
                McpErrorCode::Internal,
                format!("PNG header encode failed: {err}"),
            )
        })?;
        writer.write_image_data(rgba).map_err(|err| {
            McpIpcError::new(
                McpErrorCode::Internal,
                format!("PNG pixel encode failed: {err}"),
            )
        })?;
    }
    Ok(out)
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Axis-aligned pixel rectangle on the virtual desktop (origins may be negative
/// for monitors positioned left of or above the primary display).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopRect {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

impl DesktopRect {
    /// Exclusive right edge in virtual-desktop pixels.
    pub fn right(&self) -> i64 {
        i64::from(self.left) + i64::from(self.width)
    }

    /// Exclusive bottom edge in virtual-desktop pixels.
    pub fn bottom(&self) -> i64 {
        i64::from(self.top) + i64::from(self.height)
    }
}

/// Builds a consistent [`DisplayGeometry`] from physical pixel dimensions and
/// Windows DPI scale percentage (clamped to `100..=500`).
pub fn display_geometry_from_metrics(
    width: u32,
    height: u32,
    dpi_scale_pct: u32,
    display_id: Option<String>,
    spectator_isolated: bool,
) -> DisplayGeometry {
    let pct = dpi_scale_pct.clamp(100, 500);
    let dpi_scale = pct as f32 / 100.0;
    let logical_width = if width == 0 {
        0
    } else {
        ((f64::from(width) * 100.0) / f64::from(pct))
            .round()
            .max(1.0) as u32
    };
    let logical_height = if height == 0 {
        0
    } else {
        ((f64::from(height) * 100.0) / f64::from(pct))
            .round()
            .max(1.0) as u32
    };
    DisplayGeometry {
        stream_width: width,
        stream_height: height,
        logical_width,
        logical_height,
        dpi_scale,
        display_id,
        spectator_isolated,
    }
}

/// Converts packed 32-bit top-down BGRA pixels (as produced by Win32 GDI
/// `CreateDIBSection` + `BitBlt`) into opaque RGBA8 pixels (`alpha = 255`).
pub fn bgra_to_rgba_opaque(bgra: &[u8]) -> Result<Vec<u8>, McpIpcError> {
    let (pixels, rem) = bgra.as_chunks::<4>();
    if !rem.is_empty() {
        return Err(McpIpcError::new(
            McpErrorCode::Internal,
            "BGRA buffer length must be a multiple of 4",
        ));
    }
    let mut rgba = Vec::with_capacity(bgra.len());
    for &[b, g, r, _] in pixels {
        rgba.extend_from_slice(&[r, g, b, 255]);
    }
    Ok(rgba)
}

/// Maps validated logical pointer coordinates `(x, y)` through `geom` onto a
/// specific target `monitor` rectangle (clamped strictly inside `monitor`) and
/// then into Win32 `SendInput` `MOUSEEVENTF_VIRTUALDESK` absolute coordinates (`0..=65535`).
pub fn map_logical_to_virtual_desktop(
    geom: &DisplayGeometry,
    x: f64,
    y: f64,
    monitor: DesktopRect,
    virtual_screen: DesktopRect,
) -> Result<(i32, i32), McpIpcError> {
    if monitor.width == 0 || monitor.height == 0 {
        return Err(McpIpcError::new(
            McpErrorCode::Internal,
            "target monitor dimensions must be nonzero",
        ));
    }
    if virtual_screen.width == 0 || virtual_screen.height == 0 {
        return Err(McpIpcError::new(
            McpErrorCode::Internal,
            "virtual desktop dimensions must be nonzero",
        ));
    }
    let (stream_x, stream_y) = geom
        .logical_to_stream(x, y)
        .map_err(|msg| McpIpcError::new(McpErrorCode::Invalid, msg))?;

    let max_mx = i64::from(monitor.width - 1);
    let max_my = i64::from(monitor.height - 1);
    let rel_x = if geom.stream_width <= 1 {
        0
    } else {
        let denom = i64::from(geom.stream_width - 1);
        ((i64::from(stream_x) * max_mx + denom / 2) / denom).clamp(0, max_mx)
    };
    let rel_y = if geom.stream_height <= 1 {
        0
    } else {
        let denom = i64::from(geom.stream_height - 1);
        ((i64::from(stream_y) * max_my + denom / 2) / denom).clamp(0, max_my)
    };

    let clamped_x = (i64::from(monitor.left) + rel_x)
        .clamp(i64::from(monitor.left), i64::from(monitor.left) + max_mx);
    let clamped_y = (i64::from(monitor.top) + rel_y)
        .clamp(i64::from(monitor.top), i64::from(monitor.top) + max_my);

    let v_max_x = i64::from(virtual_screen.width.saturating_sub(1));
    let v_max_y = i64::from(virtual_screen.height.saturating_sub(1));
    let rx = (clamped_x - i64::from(virtual_screen.left)).clamp(0, v_max_x);
    let ry = (clamped_y - i64::from(virtual_screen.top)).clamp(0, v_max_y);

    let abs_x = if v_max_x == 0 {
        0
    } else {
        ((rx * 65535 + v_max_x / 2) / v_max_x).clamp(0, 65535)
    };
    let abs_y = if v_max_y == 0 {
        0
    } else {
        ((ry * 65535 + v_max_y / 2) / v_max_y).clamp(0, 65535)
    };
    Ok((abs_x as i32, abs_y as i32))
}

/// Maximum Unicode scalar count accepted by a single host `inject_text` call.
pub const MAX_INJECT_TEXT_CHARS: usize = 4096;

/// One portable keyboard event produced for Win32 `SendInput` text injection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKeyEvent {
    /// Standard virtual-key event (used for `\r\n`/`\n` -> `VK_RETURN` and `\t` -> `VK_TAB`).
    VirtualKey { vk: u16, down: bool },
    /// `KEYEVENTF_UNICODE` UTF-16 code unit event.
    Unicode { code_unit: u16, down: bool },
}

impl TextKeyEvent {
    /// Returns `true` for key-down events and `false` for key-up events.
    pub const fn is_down(&self) -> bool {
        match self {
            Self::VirtualKey { down, .. } | Self::Unicode { down, .. } => *down,
        }
    }
}

/// Converts UTF-8 text into an ordered sequence of Win32 keyboard events,
/// translating `\r\n` / `\n` / `\r` to `VK_RETURN` (`0x0D`), `\t` to
/// `VK_TAB` (`0x09`), and all other Unicode scalars to UTF-16 `KEYEVENTF_UNICODE`
/// code units (preserving surrogate-pair ordering).
pub fn build_text_events(text: &str) -> Result<Vec<TextKeyEvent>, McpIpcError> {
    if text.is_empty() {
        return Err(McpIpcError::new(
            McpErrorCode::Invalid,
            "text must be non-empty",
        ));
    }
    let char_count = text.chars().count();
    if char_count > MAX_INJECT_TEXT_CHARS {
        return Err(McpIpcError::new(
            McpErrorCode::Invalid,
            format!(
                "text exceeds maximum length of {MAX_INJECT_TEXT_CHARS} characters ({char_count} given)"
            ),
        ));
    }
    let mut events = Vec::with_capacity(char_count.saturating_mul(2));
    let mut chars = text.chars().peekable();
    let mut utf16 = [0u16; 2];
    while let Some(ch) = chars.next() {
        match ch {
            '\0' => {
                return Err(McpIpcError::new(
                    McpErrorCode::Invalid,
                    "text cannot contain NUL characters",
                ));
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                events.push(TextKeyEvent::VirtualKey {
                    vk: 0x0D,
                    down: true,
                });
                events.push(TextKeyEvent::VirtualKey {
                    vk: 0x0D,
                    down: false,
                });
            }
            '\n' => {
                events.push(TextKeyEvent::VirtualKey {
                    vk: 0x0D,
                    down: true,
                });
                events.push(TextKeyEvent::VirtualKey {
                    vk: 0x0D,
                    down: false,
                });
            }
            '\t' => {
                events.push(TextKeyEvent::VirtualKey {
                    vk: 0x09,
                    down: true,
                });
                events.push(TextKeyEvent::VirtualKey {
                    vk: 0x09,
                    down: false,
                });
            }
            other => {
                let encoded = other.encode_utf16(&mut utf16);
                for &code_unit in encoded.iter() {
                    events.push(TextKeyEvent::Unicode {
                        code_unit,
                        down: true,
                    });
                }
                for &code_unit in encoded.iter() {
                    events.push(TextKeyEvent::Unicode {
                        code_unit,
                        down: false,
                    });
                }
            }
        }
    }
    Ok(events)
}

/// Splits a [`TextKeyEvent`] stream into chunks of at most `max_chunk` events
/// (clamped to `>= 4`) without ever splitting a character or UTF-16 surrogate
/// pair's press/release group across chunk boundaries.
pub fn chunk_text_events(events: &[TextKeyEvent], max_chunk: usize) -> Vec<&[TextKeyEvent]> {
    let limit = max_chunk.max(4);
    let mut chunks = Vec::new();
    let mut start = 0usize;
    let mut last_safe = 0usize;
    for i in 0..events.len() {
        let is_safe_end =
            !events[i].is_down() && events.get(i + 1).is_none_or(|next| next.is_down());
        if is_safe_end {
            let candidate_end = i + 1;
            if candidate_end - start > limit && last_safe > start {
                chunks.push(&events[start..last_safe]);
                start = last_safe;
            }
            last_safe = candidate_end;
            if last_safe - start >= limit {
                chunks.push(&events[start..last_safe]);
                start = last_safe;
            }
        }
    }
    if start < events.len() {
        chunks.push(&events[start..]);
    }
    chunks
}

/// Maps a human-readable key name (e.g. `"Ctrl"`, `"Shift"`, `"P"`, `"F12"`, `"Enter"`)
/// to its Win32 virtual-key code (`VK_*`).
pub fn vk_from_key_name(name: &str) -> Option<u16> {
    let lower = name.trim().to_ascii_lowercase();
    if lower.len() == 1 {
        let b = lower.as_bytes()[0];
        if b.is_ascii_alphabetic() {
            return Some(u16::from(b.to_ascii_uppercase()));
        }
        if b.is_ascii_digit() {
            return Some(u16::from(b));
        }
        return match b {
            b'-' => Some(0xBD),
            b'=' => Some(0xBB),
            b'[' => Some(0xDB),
            b']' => Some(0xDD),
            b'\\' => Some(0xDC),
            b';' => Some(0xBA),
            b'\'' => Some(0xDE),
            b',' => Some(0xBC),
            b'.' => Some(0xBE),
            b'/' => Some(0xBF),
            b'`' => Some(0xC0),
            _ => None,
        };
    }
    match lower.as_str() {
        "ctrl" | "control" => Some(0x11),
        "lctrl" | "lcontrol" => Some(0xA2),
        "rctrl" | "rcontrol" => Some(0xA3),
        "shift" => Some(0x10),
        "lshift" => Some(0xA0),
        "rshift" => Some(0xA1),
        "alt" | "menu" => Some(0x12),
        "lalt" | "lmenu" => Some(0xA4),
        "ralt" | "rmenu" => Some(0xA5),
        "win" | "super" | "meta" | "lwin" => Some(0x5B),
        "rwin" => Some(0x5C),
        "esc" | "escape" => Some(0x1B),
        "enter" | "return" => Some(0x0D),
        "tab" => Some(0x09),
        "space" => Some(0x20),
        "backspace" | "bksp" => Some(0x08),
        "delete" | "del" => Some(0x2E),
        "insert" | "ins" => Some(0x2D),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "pgup" => Some(0x21),
        "pagedown" | "pgdn" => Some(0x22),
        "left" => Some(0x25),
        "up" => Some(0x26),
        "right" => Some(0x27),
        "down" => Some(0x28),
        "capslock" | "caps" => Some(0x14),
        "numlock" => Some(0x90),
        "scrolllock" => Some(0x91),
        "pause" => Some(0x13),
        "printscreen" | "prtsc" => Some(0x2C),
        "minus" => Some(0xBD),
        "plus" | "equal" | "equals" => Some(0xBB),
        "comma" => Some(0xBC),
        "period" => Some(0xBE),
        "slash" => Some(0xBF),
        "backslash" => Some(0xDC),
        "semicolon" => Some(0xBA),
        "grave" | "backtick" => Some(0xC0),
        s if s.starts_with('f') => s[1..]
            .parse::<u16>()
            .ok()
            .filter(|n| (1..=24).contains(n))
            .map(|n| 0x6F + n),
        _ => None,
    }
}

/// Returns `true` for Win32 virtual keys that require `KEYEVENTF_EXTENDEDKEY`.
pub const fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 | 0x2C | 0x2D | 0x2E | 0x5B | 0x5C | 0xA3 | 0xA5
    )
}

/// Resolves hotkey key names into distinct Win32 virtual-key codes in press order.
pub fn build_hotkey_vks(keys: &[String]) -> Result<Vec<u16>, McpIpcError> {
    if keys.is_empty() {
        return Err(McpIpcError::new(
            McpErrorCode::Invalid,
            "hotkey must include at least one key",
        ));
    }
    if keys.len() > 8 {
        return Err(McpIpcError::new(
            McpErrorCode::Invalid,
            "hotkey chord may contain at most 8 keys",
        ));
    }
    let mut vks = Vec::with_capacity(keys.len());
    for key in keys {
        let vk = vk_from_key_name(key).ok_or_else(|| {
            McpIpcError::new(
                McpErrorCode::Invalid,
                format!("unsupported hotkey key name: {key:?}"),
            )
        })?;
        if !vks.contains(&vk) {
            vks.push(vk);
        }
    }
    Ok(vks)
}

/// Builds the complete `(vk, down)` press-in-order / release-in-reverse-order
/// event sequence for a validated hotkey chord.
pub fn build_hotkey_sequence(keys: &[String]) -> Result<Vec<(u16, bool)>, McpIpcError> {
    let vks = build_hotkey_vks(keys)?;
    let mut seq = Vec::with_capacity(vks.len() * 2);
    for &vk in &vks {
        seq.push((vk, true));
    }
    for &vk in vks.iter().rev() {
        seq.push((vk, false));
    }
    Ok(seq)
}

/// Canonical set of host setting keys declared in `rust/core/config/settings.toml`.
pub fn known_config_keys() -> &'static BTreeSet<&'static str> {
    static KEYS: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    KEYS.get_or_init(|| {
        const SETTINGS_TOML: &str = include_str!("../../config/settings.toml");
        let mut keys = BTreeSet::new();
        for block in SETTINGS_TOML.split("[[setting]]").skip(1) {
            if let Some(key) = block
                .lines()
                .find_map(|raw| raw.trim().strip_prefix("key = \"")?.strip_suffix('"'))
            {
                keys.insert(key);
            }
        }
        keys
    })
}

/// Returns `true` if `key` is a known canonical setting or a supported renamed/folded alias.
pub fn is_known_config_key(key: &str) -> bool {
    known_config_keys().contains(key)
        || RENAMED_KEYS.iter().any(|(old, _)| *old == key)
        || FOLDED_KEYS.contains(&key)
}

/// Returns `true` if `key` holds credentials or webhook secrets that must never
/// be read or mutated through `dev_config`.
pub fn is_dev_config_restricted_key(key: &str) -> bool {
    key == "webhooks"
        || key == crate::steamgriddb::KEY_SETTING
        || crate::settings_backup::secret_key(key)
}

/// Returns `true` if `key` is a human-managed MCP safety/guardrail setting
/// that must never be modified through `dev_config` (read-only via `get`/`diff`).
pub fn is_dev_config_mcp_guard_key(key: &str) -> bool {
    key.trim().to_ascii_lowercase().starts_with("mcp_")
}

/// Serializes `config` to JSON after stripping secret and webhook keys.
pub fn sanitize_config_json(config: &Config) -> serde_json::Value {
    let mut sanitized = config.clone();
    sanitized
        .values
        .retain(|key, _| !is_dev_config_restricted_key(key));
    sanitized.json()
}

/// Compares `current` against `Config::default()` serialized as sanitized JSON,
/// returning structured changed fields `{ changed_count, changed }`.
pub fn dev_config_diff(current: &Config) -> serde_json::Value {
    let default_json = Config::default().json();
    let current_json = sanitize_config_json(current);
    let default_obj = default_json.as_object();
    let current_obj = current_json.as_object();

    let mut all_keys = BTreeSet::new();
    if let Some(obj) = default_obj {
        all_keys.extend(obj.keys().cloned());
    }
    if let Some(obj) = current_obj {
        all_keys.extend(obj.keys().cloned());
    }

    let mut changed = serde_json::Map::new();
    for key in all_keys {
        let def_val = default_obj
            .and_then(|o| o.get(&key))
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let cur_val = current_obj
            .and_then(|o| o.get(&key))
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        if def_val != cur_val {
            changed.insert(
                key,
                serde_json::json!({
                    "default": def_val,
                    "current": cur_val,
                }),
            );
        }
    }

    serde_json::json!({
        "changed_count": changed.len(),
        "changed": serde_json::Value::Object(changed),
    })
}

/// Validates and merges a JSON patch object into a cloned [`Config`], rejecting
/// unknown, secret, or invalid fields before persisting.
pub fn dev_config_validate_and_patch(
    current: &Config,
    patch: Option<&serde_json::Value>,
) -> Result<(Config, Vec<String>), McpIpcError> {
    let Some(map) = patch.and_then(serde_json::Value::as_object) else {
        return Err(McpIpcError::new(
            McpErrorCode::Invalid,
            "dev_config patch requires a JSON object",
        ));
    };
    if map.is_empty() {
        return Err(McpIpcError::new(
            McpErrorCode::Invalid,
            "dev_config patch object must contain at least one setting key",
        ));
    }

    for key in map.keys() {
        if is_dev_config_mcp_guard_key(key) {
            return Err(McpIpcError::new(
                McpErrorCode::Invalid,
                format!("MCP safety setting {key:?} is human-managed and read-only via dev_config"),
            ));
        }
        if is_dev_config_restricted_key(key) {
            return Err(McpIpcError::new(
                McpErrorCode::Invalid,
                format!("configuration key {key:?} cannot be modified via dev_config"),
            ));
        }
        if !is_known_config_key(key) {
            return Err(McpIpcError::new(
                McpErrorCode::Invalid,
                format!("unknown configuration key: {key:?}"),
            ));
        }
    }

    let mut next = current.clone();
    next.update(map).map_err(|err| {
        McpIpcError::new(
            McpErrorCode::Invalid,
            format!("invalid configuration patch: {err}"),
        )
    })?;
    next.check_saved(map.keys()).map_err(|err| {
        McpIpcError::new(
            McpErrorCode::Invalid,
            format!("configuration patch failed save validation: {err}"),
        )
    })?;
    let mut keys: Vec<String> = map.keys().cloned().collect();
    keys.sort();
    Ok((next, keys))
}

/// Switches between `"gaming"` (`stream_preset = "balanced"`) and `"workstation"`
/// (`stream_preset = "workstation"`) presets on a cloned [`Config`].
pub fn dev_config_switch_profile(
    current: &Config,
    profile: Option<&str>,
) -> Result<(Config, &'static str, &'static str), McpIpcError> {
    let (normalized_profile, stream_preset) = match profile.map(str::trim) {
        Some("gaming") => ("gaming", "balanced"),
        Some("workstation") => ("workstation", "workstation"),
        _ => {
            return Err(McpIpcError::new(
                McpErrorCode::Invalid,
                "switch_profile requires profile to be \"gaming\" or \"workstation\"",
            ));
        }
    };
    let patch = serde_json::json!({
        butterpollo_media_policy::stream_preset::SETTING: stream_preset,
    });
    let (next, _) = dev_config_validate_and_patch(current, Some(&patch))?;
    Ok((next, normalized_profile, stream_preset))
}

/// Runs a `sunshine.conf` text + JSON serialize/deserialize round-trip and
/// schema validation check on `current`.
pub fn dev_config_verify_migration(current: &Config) -> Result<serde_json::Value, McpIpcError> {
    let serialized_text = current.text();
    let (parsed, retired) = Config::parse_retiring(&serialized_text).map_err(|err| {
        McpIpcError::new(
            McpErrorCode::Internal,
            format!("config text round-trip failed: {err}"),
        )
    })?;

    let mut migrated_fields: Vec<String> = retired
        .iter()
        .map(|entry| {
            if entry.current.is_empty() {
                format!("{} (removed)", entry.key)
            } else {
                format!("{} ({} -> {})", entry.key, entry.value, entry.current)
            }
        })
        .collect();
    for &(old, new) in RENAMED_KEYS {
        if current.values.contains_key(old) && parsed.values.contains_key(new) {
            migrated_fields.push(format!("{old} -> {new}"));
        }
    }
    for &folded in FOLDED_KEYS {
        if current.values.contains_key(folded) && !parsed.values.contains_key(folded) {
            migrated_fields.push(format!("{folded} (folded)"));
        }
    }
    migrated_fields.sort();
    migrated_fields.dedup();

    let json_roundtrip = serde_json::to_string(&parsed)
        .ok()
        .and_then(|s| serde_json::from_str::<Config>(&s).ok())
        .is_some_and(|rt| rt.values == parsed.values);

    let mut errors = Vec::new();
    if let Err(err) = parsed.check_saved(parsed.values.keys()) {
        errors.push(err.to_string());
    }

    let mut unknown_keys = Vec::new();
    let mut validate_map = serde_json::Map::new();
    for (key, value) in &parsed.values {
        if is_dev_config_restricted_key(key) {
            continue;
        }
        if !is_known_config_key(key) {
            unknown_keys.push(key.clone());
            continue;
        }
        validate_map.insert(key.clone(), serde_json::Value::String(value.clone()));
    }
    if !validate_map.is_empty() {
        let mut probe = Config::default();
        if let Err(err) = probe.update(&validate_map) {
            errors.push(err.to_string());
        }
    }

    let valid = json_roundtrip && errors.is_empty() && unknown_keys.is_empty();
    Ok(serde_json::json!({
        "valid": valid,
        "schema_version": crate::settings_backup::VERSION,
        "host_version": env!("CARGO_PKG_VERSION"),
        "migrated_fields": migrated_fields,
        "unknown_keys": unknown_keys,
        "errors": errors,
        "roundtrip_ok": json_roundtrip,
        "key_count": parsed.values.len(),
    }))
}

/// Live diagnostic fault-injection parameters tracked by the host MCP `--dev` backend.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DevFaultState {
    pub bandwidth_cap_kbps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bandwidth_cap_expires_at_ms: Option<u64>,
    #[serde(skip)]
    pub saved_session_bitrates: BTreeMap<String, BitrateFaultSnapshot>,
    pub idr_requests_injected: u64,
}

impl DevFaultState {
    /// Validates a bandwidth cap in kbps (`1..=1_000_000`) and optional
    /// positive `duration_ms`, recording the cap and its expiry deadline.
    pub fn set_bandwidth_cap_kbps(
        &mut self,
        value: Option<f64>,
        duration_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<(u32, Option<u64>), McpIpcError> {
        let Some(raw) = value.filter(|v| v.is_finite() && (1.0..=1_000_000.0).contains(v)) else {
            return Err(McpIpcError::new(
                McpErrorCode::Invalid,
                "bandwidth_cap_kbps requires a finite value in 1..=1000000",
            ));
        };
        let expires_at_ms = match duration_ms {
            Some(0) => {
                return Err(McpIpcError::new(
                    McpErrorCode::Invalid,
                    "duration_ms must be greater than 0 when specified",
                ));
            }
            Some(ms) => Some(now_ms.saturating_add(ms)),
            None => None,
        };
        let kbps = raw.round().clamp(1.0, 1_000_000.0) as u32;
        self.bandwidth_cap_kbps = Some(kbps);
        self.bandwidth_cap_expires_at_ms = expires_at_ms;
        Ok((kbps, expires_at_ms))
    }

    /// Expires an active timed bandwidth cap if `now_ms >= bandwidth_cap_expires_at_ms`,
    /// returning the saved session snapshots to restore.
    pub fn expire_if_due(&mut self, now_ms: u64) -> Option<BTreeMap<String, BitrateFaultSnapshot>> {
        let deadline = self.bandwidth_cap_expires_at_ms?;
        if now_ms < deadline {
            return None;
        }
        self.bandwidth_cap_kbps = None;
        self.bandwidth_cap_expires_at_ms = None;
        Some(std::mem::take(&mut self.saved_session_bitrates))
    }

    /// Clears all active diagnostic fault parameters and returns any saved
    /// session bitrate snapshots to restore.
    pub fn clear_all(&mut self) -> BTreeMap<String, BitrateFaultSnapshot> {
        self.bandwidth_cap_kbps = None;
        self.bandwidth_cap_expires_at_ms = None;
        std::mem::take(&mut self.saved_session_bitrates)
    }

    /// Serializes the active fault parameters as JSON for `session_status` / replies.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_else(|_| serde_json::json!({}))
    }
}

#[cfg(unix)]
pub use unix_server::{UnixMcpBridgeServer, default_unix_socket_path};

#[cfg(unix)]
mod unix_server {
    use super::*;
    use std::io::{BufRead, BufReader, ErrorKind, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread::JoinHandle;
    use std::time::Duration;

    const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(15);
    const CLIENT_IO_TIMEOUT: Duration = Duration::from_millis(250);

    #[cfg(target_os = "linux")]
    mod peer_cred {
        use std::ffi::{c_int, c_void};
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;

        const SOL_SOCKET: c_int = 1;
        const SO_PEERCRED: c_int = 17;

        #[repr(C)]
        struct UCred {
            pid: i32,
            uid: u32,
            gid: u32,
        }

        unsafe extern "C" {
            fn getsockopt(
                sockfd: c_int,
                level: c_int,
                optname: c_int,
                optval: *mut c_void,
                optlen: *mut u32,
            ) -> c_int;
            fn geteuid() -> u32;
        }

        pub fn current_euid() -> u32 {
            // SAFETY: `geteuid` takes no arguments and cannot fail.
            unsafe { geteuid() }
        }

        pub fn same_user(stream: &UnixStream) -> bool {
            let mut cred = UCred {
                pid: 0,
                uid: u32::MAX,
                gid: u32::MAX,
            };
            let mut len = std::mem::size_of::<UCred>() as u32;
            // SAFETY: `stream` owns a valid Unix socket descriptor, `cred` is
            // initialized and properly aligned for `SO_PEERCRED`, and `len` is
            // set to its exact byte size.
            let rc = unsafe {
                getsockopt(
                    stream.as_raw_fd(),
                    SOL_SOCKET,
                    SO_PEERCRED,
                    (&raw mut cred).cast(),
                    &mut len,
                )
            };
            rc == 0 && len as usize == std::mem::size_of::<UCred>() && cred.uid == current_euid()
        }
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    mod peer_cred {
        use std::ffi::c_int;
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;

        unsafe extern "C" {
            fn getpeereid(s: c_int, euid: *mut u32, egid: *mut u32) -> c_int;
            fn geteuid() -> u32;
        }

        pub fn current_euid() -> u32 {
            // SAFETY: `geteuid` takes no arguments and cannot fail.
            unsafe { geteuid() }
        }

        pub fn same_user(stream: &UnixStream) -> bool {
            let (mut uid, mut gid) = (u32::MAX, u32::MAX);
            // SAFETY: `stream` owns a valid Unix socket descriptor and `uid`/`gid`
            // are valid writable stack locals.
            let rc = unsafe { getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
            rc == 0 && uid == current_euid()
        }
    }

    /// Returns the default Unix domain socket path for the host MCP bridge.
    pub fn default_unix_socket_path() -> PathBuf {
        if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR")
            && !runtime_dir.is_empty()
        {
            return PathBuf::from(runtime_dir)
                .join("rubylight")
                .join("mcp.sock");
        }
        std::env::temp_dir()
            .join(format!("rubylight-mcp-{}", peer_cred::current_euid()))
            .join("mcp.sock")
    }

    /// Localhost Unix domain socket server exposing a [`HostMcpDispatcher`] over
    /// newline-delimited JSON inside a `0700` directory with `SO_PEERCRED` same-UID
    /// verification and automatic socket unlink on drop.
    pub struct UnixMcpBridgeServer {
        path: PathBuf,
        shutdown: Arc<AtomicBool>,
        accept_thread: Option<JoinHandle<()>>,
    }

    impl UnixMcpBridgeServer {
        /// Binds `path` (creating its parent directory with mode `0700`) and spawns
        /// the accept loop thread.
        pub fn bind(
            path: impl Into<PathBuf>,
            dispatcher: Arc<HostMcpDispatcher>,
        ) -> std::io::Result<Self> {
            let path = path.into();
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
            }

            let listener = match UnixListener::bind(&path) {
                Ok(listener) => listener,
                Err(err) if err.kind() == ErrorKind::AddrInUse => {
                    if UnixStream::connect(&path).is_ok() {
                        return Err(std::io::Error::new(
                            ErrorKind::AddrInUse,
                            "another MCP bridge server is already listening on this socket",
                        ));
                    }
                    std::fs::remove_file(&path)?;
                    UnixListener::bind(&path)?
                }
                Err(err) => return Err(err),
            };

            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            listener.set_nonblocking(true)?;

            let shutdown = Arc::new(AtomicBool::new(false));
            let thread_shutdown = Arc::clone(&shutdown);
            let accept_thread = std::thread::Builder::new()
                .name("rubylight-mcp-unix".to_owned())
                .spawn(move || accept_loop(listener, dispatcher, thread_shutdown))?;

            Ok(Self {
                path,
                shutdown,
                accept_thread: Some(accept_thread),
            })
        }

        /// Returns the filesystem path of the bound Unix socket.
        pub fn path(&self) -> &Path {
            &self.path
        }

        /// Signals the accept loop to stop, joins it, and unlinks the socket file.
        pub fn shutdown(mut self) {
            self.stop_inner();
        }

        fn stop_inner(&mut self) {
            self.shutdown.store(true, Ordering::Release);
            if let Some(handle) = self.accept_thread.take() {
                let _ = handle.join();
            }
            if let Err(err) = std::fs::remove_file(&self.path)
                && err.kind() != ErrorKind::NotFound
            {
                tracing::debug!(path = %self.path.display(), %err, "failed to unlink MCP socket");
            }
        }
    }

    impl Drop for UnixMcpBridgeServer {
        fn drop(&mut self) {
            self.stop_inner();
        }
    }

    fn accept_loop(
        listener: UnixListener,
        dispatcher: Arc<HostMcpDispatcher>,
        shutdown: Arc<AtomicBool>,
    ) {
        use std::sync::atomic::AtomicUsize;

        const MAX_UNIX_CONNECTIONS: usize = 8;

        struct ConnSlot(Arc<AtomicUsize>);
        impl Drop for ConnSlot {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }

        let next_conn_id = AtomicU64::new(1);
        let active_conns = Arc::new(AtomicUsize::new(0));
        while !shutdown.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((stream, _)) => {
                    if !peer_cred::same_user(&stream) {
                        tracing::warn!("rejected MCP Unix socket connection from mismatched UID");
                        continue;
                    }
                    let prev = active_conns.fetch_add(1, Ordering::AcqRel);
                    if prev >= MAX_UNIX_CONNECTIONS {
                        active_conns.fetch_sub(1, Ordering::AcqRel);
                        tracing::warn!(
                            max = MAX_UNIX_CONNECTIONS,
                            "rejected MCP Unix socket connection: connection cap reached"
                        );
                        continue;
                    }
                    let slot = ConnSlot(Arc::clone(&active_conns));
                    let conn_id = next_conn_id.fetch_add(1, Ordering::Relaxed);
                    let conn_dispatcher = Arc::clone(&dispatcher);
                    let conn_shutdown = Arc::clone(&shutdown);
                    if let Err(err) = std::thread::Builder::new()
                        .name("rubylight-mcp-conn".to_owned())
                        .spawn(move || {
                            let _slot = slot;
                            serve_connection(stream, conn_id, conn_dispatcher, conn_shutdown)
                        })
                    {
                        tracing::warn!(%err, "failed to spawn MCP Unix socket connection thread");
                    }
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(ACCEPT_POLL_INTERVAL);
                }
                Err(err) => {
                    if !shutdown.load(Ordering::Acquire) {
                        tracing::warn!(%err, "MCP Unix socket accept failed");
                        std::thread::sleep(ACCEPT_POLL_INTERVAL);
                    }
                }
            }
        }
    }

    const PARTIAL_LINE_TIMEOUT: Duration = Duration::from_secs(5);

    fn serve_connection(
        stream: UnixStream,
        conn_id: u64,
        dispatcher: Arc<HostMcpDispatcher>,
        shutdown: Arc<AtomicBool>,
    ) {
        let _ = stream.set_read_timeout(Some(CLIENT_IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(CLIENT_IO_TIMEOUT));
        let Ok(mut writer) = stream.try_clone() else {
            dispatcher.on_connection_disconnect(conn_id, unix_time_ms());
            return;
        };
        let mut reader = BufReader::new(stream);
        let mut buf = Vec::with_capacity(1024);

        while !shutdown.load(Ordering::Acquire) {
            buf.clear();
            match read_bounded_line(&mut reader, &mut buf, MAX_IPC_REQUEST_BYTES, &shutdown) {
                Ok(LineRead::Eof) => break,
                Ok(LineRead::Timeout) => continue,
                Ok(LineRead::TooLong) => {
                    let resp = McpIpcResponse::err(
                        0,
                        McpErrorCode::Invalid,
                        format!("request exceeds {MAX_IPC_REQUEST_BYTES} bytes"),
                    );
                    if let Ok(line) = serde_json::to_string(&resp)
                        && (writer.write_all(line.as_bytes()).is_err()
                            || writer.write_all(b"\n").is_err()
                            || writer.flush().is_err())
                    {
                        break;
                    }
                }
                Ok(LineRead::Line) => {
                    let trimmed = match std::str::from_utf8(&buf) {
                        Ok(s) => s.trim_end_matches(['\r', '\n']).trim(),
                        Err(_) => {
                            let resp = McpIpcResponse::err(
                                0,
                                McpErrorCode::Invalid,
                                "request must be valid UTF-8",
                            );
                            if let Ok(line) = serde_json::to_string(&resp)
                                && (writer.write_all(line.as_bytes()).is_err()
                                    || writer.write_all(b"\n").is_err()
                                    || writer.flush().is_err())
                            {
                                break;
                            }
                            continue;
                        }
                    };
                    if trimmed.is_empty() {
                        continue;
                    }
                    let reply = dispatcher.handle_json_line_for_conn(
                        Some(conn_id),
                        trimmed,
                        unix_time_ms(),
                    );
                    if writer.write_all(reply.as_bytes()).is_err()
                        || writer.write_all(b"\n").is_err()
                        || writer.flush().is_err()
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }

        dispatcher.on_connection_disconnect(conn_id, unix_time_ms());
    }

    enum LineRead {
        Line,
        Eof,
        Timeout,
        TooLong,
    }

    fn read_bounded_line<R: BufRead>(
        reader: &mut R,
        out: &mut Vec<u8>,
        max_bytes: usize,
        shutdown: &AtomicBool,
    ) -> std::io::Result<LineRead> {
        let mut too_long = false;
        let mut partial_deadline: Option<std::time::Instant> = None;
        loop {
            if shutdown.load(Ordering::Acquire) {
                return Ok(LineRead::Eof);
            }
            let available = match reader.fill_buf() {
                Ok(bytes) => bytes,
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    if out.is_empty() && !too_long {
                        return Ok(LineRead::Timeout);
                    }
                    let deadline = *partial_deadline
                        .get_or_insert_with(|| std::time::Instant::now() + PARTIAL_LINE_TIMEOUT);
                    if shutdown.load(Ordering::Acquire) || std::time::Instant::now() >= deadline {
                        return Ok(LineRead::Eof);
                    }
                    continue;
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            };
            if available.is_empty() {
                return if too_long {
                    Ok(LineRead::TooLong)
                } else {
                    Ok(LineRead::Eof)
                };
            }
            partial_deadline = None;
            if let Some(pos) = available.iter().position(|&b| b == b'\n') {
                let take = pos + 1;
                if !too_long && out.len() + pos <= max_bytes {
                    out.extend_from_slice(&available[..take]);
                } else {
                    too_long = true;
                }
                reader.consume(take);
                return Ok(if too_long {
                    LineRead::TooLong
                } else {
                    LineRead::Line
                });
            }
            let len = available.len();
            if !too_long && out.len() + len <= max_bytes {
                out.extend_from_slice(available);
            } else {
                too_long = true;
            }
            reader.consume(len);
        }
    }

    #[cfg(test)]
    pub(super) fn read_bounded_line_for_test<R: BufRead>(
        reader: &mut R,
        out: &mut Vec<u8>,
        max_bytes: usize,
        shutdown: &AtomicBool,
    ) -> std::io::Result<bool> {
        read_bounded_line(reader, out, max_bytes, shutdown).map(|r| matches!(r, LineRead::Eof))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    type InjectMouseHook = Box<dyn FnOnce(&MouseActionReq) -> Result<(), McpIpcError> + Send>;
    type GuardCheckHook = Box<dyn FnOnce(&ExecutionGuard) + Send>;

    struct FakeBackendState {
        injected_mouse: Vec<MouseActionReq>,
        injected_text: Vec<String>,
        injected_hotkeys: Vec<Vec<String>>,
        released: Vec<HeldRelease>,
        clipboard: Option<String>,
        panic_calls: u64,
        faults: Vec<(DevFaultKind, Option<f64>, Option<u64>)>,
        fault_sweeps: Vec<u64>,
        physical_input_monitor_healthy: bool,
        spectator_supported: bool,
        spectator_return_unverified: bool,
        reuse_single_backend_display: bool,
        spectator_live_id: Option<String>,
        next_spectator_token: u64,
        active_spectator: Option<SpectatorSnapshot>,
        spectator_acquired: Vec<String>,
        spectator_released: Vec<String>,
        spectator_release_calls: Vec<(String, u64)>,
        spectator_isolation_verified: Option<bool>,
        session_geometry_isolated: Option<bool>,
        bridge_info: Option<BridgeInfo>,
        dev_faults: Option<serde_json::Value>,
        on_release_held: Option<Box<dyn FnOnce() + Send>>,
        on_request_spectator: Option<Box<dyn FnOnce() + Send>>,
        on_release_spectator: Option<Box<dyn FnOnce() + Send>>,
        on_inject_mouse: Option<InjectMouseHook>,
        on_before_capture: Option<GuardCheckHook>,
        on_before_mouse: Option<GuardCheckHook>,
        on_before_text: Option<GuardCheckHook>,
        on_before_hotkey: Option<GuardCheckHook>,
    }

    impl Default for FakeBackendState {
        fn default() -> Self {
            Self {
                injected_mouse: Vec::new(),
                injected_text: Vec::new(),
                injected_hotkeys: Vec::new(),
                released: Vec::new(),
                clipboard: None,
                panic_calls: 0,
                faults: Vec::new(),
                fault_sweeps: Vec::new(),
                physical_input_monitor_healthy: true,
                spectator_supported: false,
                spectator_return_unverified: false,
                reuse_single_backend_display: false,
                spectator_live_id: None,
                next_spectator_token: 1,
                active_spectator: None,
                spectator_acquired: Vec::new(),
                spectator_released: Vec::new(),
                spectator_release_calls: Vec::new(),
                spectator_isolation_verified: None,
                session_geometry_isolated: None,
                bridge_info: None,
                dev_faults: None,
                on_release_held: None,
                on_request_spectator: None,
                on_release_spectator: None,
                on_inject_mouse: None,
                on_before_capture: None,
                on_before_mouse: None,
                on_before_text: None,
                on_before_hotkey: None,
            }
        }
    }

    struct FakeBackend {
        state: Mutex<FakeBackendState>,
        seq: AtomicU64,
    }

    impl FakeBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(FakeBackendState::default()),
                seq: AtomicU64::new(1),
            })
        }

        fn state(&self) -> MutexGuard<'_, FakeBackendState> {
            self.state.lock().unwrap()
        }
    }

    impl HostMcpBackend for FakeBackend {
        fn session_status(&self) -> (bool, String, Option<String>, DisplayGeometry) {
            let isolated = self.state().session_geometry_isolated.unwrap_or(true);
            (
                true,
                "work".to_owned(),
                Some("Desktop".to_owned()),
                DisplayGeometry {
                    stream_width: 1920,
                    stream_height: 1080,
                    logical_width: 1280,
                    logical_height: 720,
                    dpi_scale: 1.5,
                    display_id: isolated.then(|| "spectator-1".to_owned()),
                    spectator_isolated: isolated,
                },
            )
        }

        fn bridge_info(&self) -> Option<BridgeInfo> {
            self.state().bridge_info.clone()
        }

        fn physical_input_monitor_healthy(&self) -> bool {
            self.state().physical_input_monitor_healthy
        }

        fn request_spectator_display(&self) -> Result<SpectatorDisplayLeaseInfo, McpIpcError> {
            self.request_spectator_display_lease().map(|(info, _)| info)
        }

        fn request_spectator_display_lease(
            &self,
        ) -> Result<(SpectatorDisplayLeaseInfo, Option<SpectatorSnapshot>), McpIpcError> {
            let (lease, snap, hook) = {
                let mut st = self.state();
                if !st.spectator_supported {
                    return Err(McpIpcError::new(
                        McpErrorCode::Unsupported,
                        "virtual display driver unavailable",
                    ));
                }
                let token = st.next_spectator_token;
                st.next_spectator_token = st.next_spectator_token.saturating_add(1);
                let id = if st.reuse_single_backend_display {
                    r"\\.\DISPLAY9".to_owned()
                } else {
                    format!("mcp-spec-{}", st.spectator_acquired.len() + 1)
                };
                let next_gen = st
                    .active_spectator
                    .as_ref()
                    .map(|s| s.generation.saturating_add(1))
                    .unwrap_or(1);
                st.spectator_acquired.push(id.clone());
                let isolated = !st.spectator_return_unverified;
                let snap = SpectatorSnapshot {
                    lease_token: token,
                    display_id: st.spectator_live_id.clone().unwrap_or_else(|| id.clone()),
                    generation: next_gen,
                    isolated_verified: st.spectator_isolation_verified.unwrap_or(isolated),
                    monitor_identity: None,
                };
                st.active_spectator = Some(snap.clone());
                let hook = st.on_request_spectator.take();
                (
                    SpectatorDisplayLeaseInfo {
                        display_id: id,
                        width: 1280,
                        height: 720,
                        dpi_scale_pct: 100,
                        isolated,
                    },
                    snap,
                    hook,
                )
            };
            if let Some(hook) = hook {
                hook();
            }
            Ok((lease, Some(snap)))
        }

        fn release_spectator_display(&self, display_id: &str) {
            self.release_spectator_display_lease(display_id, 0);
        }

        fn release_spectator_display_lease(&self, display_id: &str, expected_lease_token: u64) {
            let hook = {
                let mut st = self.state();
                st.spectator_release_calls
                    .push((display_id.to_owned(), expected_lease_token));
                let matches = match (st.active_spectator.as_ref(), expected_lease_token) {
                    (Some(_), 0) => true,
                    (Some(active), token) => active.lease_token == token,
                    (None, _) => false,
                };
                if matches {
                    st.active_spectator = None;
                    st.spectator_released.push(display_id.to_owned());
                }
                st.on_release_spectator.take()
            };
            if let Some(hook) = hook {
                hook();
            }
        }

        fn spectator_snapshot(&self) -> Option<SpectatorSnapshot> {
            let st = self.state();
            let active = st.active_spectator.as_ref()?;
            let display_id = st
                .spectator_live_id
                .clone()
                .unwrap_or_else(|| active.display_id.clone());
            let isolated_verified = st.spectator_isolation_verified.unwrap_or(
                active.isolated_verified && st.session_geometry_isolated.unwrap_or(true),
            );
            Some(SpectatorSnapshot {
                lease_token: active.lease_token,
                display_id,
                generation: active.generation,
                isolated_verified,
                monitor_identity: active.monitor_identity.clone(),
            })
        }

        fn spectator_isolation_verified(&self) -> Option<bool> {
            self.state().spectator_isolation_verified
        }

        fn live_spectator_display_id(&self) -> Option<String> {
            self.state().spectator_live_id.clone()
        }

        fn capture_frame_rgba(&self) -> Result<(u32, u32, Vec<u8>, u64), McpIpcError> {
            let (w, h) = (4u32, 4u32);
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    rgba.extend_from_slice(&[(x * 60) as u8, (y * 60) as u8, 128, 255]);
                }
            }
            let seq = self.seq.fetch_add(1, Ordering::Relaxed);
            Ok((w, h, rgba, seq))
        }

        fn capture_frame_rgba_guarded(
            &self,
            guard: &ExecutionGuard,
        ) -> Result<(u32, u32, Vec<u8>, u64), McpIpcError> {
            let hook = self.state().on_before_capture.take();
            if let Some(hook) = hook {
                hook(guard);
            }
            self.verify_execution_guard(guard)?;
            self.capture_frame_rgba()
        }

        fn inject_mouse(
            &self,
            req: &MouseActionReq,
            _geom: &DisplayGeometry,
        ) -> Result<(), McpIpcError> {
            let hook = {
                let mut st = self.state();
                st.injected_mouse.push(req.clone());
                st.on_inject_mouse.take()
            };
            if let Some(hook) = hook {
                return hook(req);
            }
            Ok(())
        }

        fn inject_mouse_guarded(
            &self,
            req: &MouseActionReq,
            geom: &DisplayGeometry,
            guard: &ExecutionGuard,
        ) -> Result<(), McpIpcError> {
            let hook = self.state().on_before_mouse.take();
            if let Some(hook) = hook {
                hook(guard);
            }
            self.verify_execution_guard(guard)?;
            self.inject_mouse(req, geom)
        }

        fn inject_text(&self, text: &str) -> Result<(), McpIpcError> {
            self.state().injected_text.push(text.to_owned());
            Ok(())
        }

        fn inject_text_guarded(
            &self,
            text: &str,
            guard: &ExecutionGuard,
        ) -> Result<(), McpIpcError> {
            let hook = self.state().on_before_text.take();
            if let Some(hook) = hook {
                hook(guard);
            }
            self.verify_execution_guard(guard)?;
            self.inject_text(text)
        }

        fn inject_hotkey(&self, keys: &[String]) -> Result<(), McpIpcError> {
            self.state().injected_hotkeys.push(keys.to_vec());
            Ok(())
        }

        fn inject_hotkey_guarded(
            &self,
            keys: &[String],
            guard: &ExecutionGuard,
        ) -> Result<(), McpIpcError> {
            let hook = self.state().on_before_hotkey.take();
            if let Some(hook) = hook {
                hook(guard);
            }
            self.verify_execution_guard(guard)?;
            self.inject_hotkey(keys)
        }

        fn release_held(&self, release: &HeldRelease) {
            let hook = {
                let mut st = self.state();
                st.released.push(release.clone());
                st.on_release_held.take()
            };
            if let Some(hook) = hook {
                hook();
            }
        }

        fn clipboard_get(&self) -> Result<Option<String>, McpIpcError> {
            Ok(self.state().clipboard.clone())
        }

        fn clipboard_set(&self, text: &str) -> Result<(), McpIpcError> {
            self.state().clipboard = Some(text.to_owned());
            Ok(())
        }

        fn on_panic_kill_switch(&self) {
            self.state().panic_calls += 1;
        }

        fn telemetry(&self) -> TelemetrySnapshot {
            TelemetrySnapshot {
                frames: 42,
                packets: 120,
                bytes: 90_000,
                idr_requests: 1,
                frames_lost_on_send: 0,
                frames_replaced: 0,
                fps: 60.0,
                capture_ms: 1.0,
                encode_ms: 2.0,
                network_ms: 0.5,
                decode_ms: 1.2,
                present_ms: 0.4,
                pacing_variance_ms: 0.1,
                jitter_buffer_ms: 2.0,
                packet_loss_pct: 0.0,
                bitrate_kbps: 20_000,
                codec: "hevc".to_owned(),
                chroma_444: true,
                hdr: false,
                mcp_idle_overhead_us: 0,
            }
        }

        fn logs(
            &self,
            _level: Option<&str>,
            _target_prefix: Option<&str>,
            limit: usize,
        ) -> Vec<DevLogEntry> {
            let entry = DevLogEntry {
                timestamp_ms: 123,
                level: "INFO".to_owned(),
                target: "butterpollo_session".to_owned(),
                message: "ready".to_owned(),
            };
            if limit == 0 { Vec::new() } else { vec![entry] }
        }

        fn dev_config(
            &self,
            action: DevConfigAction,
            patch: Option<&serde_json::Value>,
            profile: Option<&str>,
        ) -> Result<serde_json::Value, McpIpcError> {
            Ok(serde_json::json!({
                "action": format!("{action:?}"),
                "patch": patch,
                "profile": profile,
            }))
        }

        fn dev_fault_inject(
            &self,
            kind: DevFaultKind,
            value: Option<f64>,
            duration_ms: Option<u64>,
        ) -> Result<String, McpIpcError> {
            self.state().faults.push((kind, value, duration_ms));
            Ok(format!("injected {kind:?}"))
        }

        fn sweep_expired_faults(&self, now_ms: u64) -> usize {
            self.state().fault_sweeps.push(now_ms);
            0
        }

        fn dev_fault_state(&self) -> Option<serde_json::Value> {
            self.state().dev_faults.clone()
        }

        fn dev_watchdogs(&self) -> WatchdogReport {
            WatchdogReport {
                virtual_display_active: true,
                virtual_display_orphaned: false,
                audio_route_active: true,
                audio_restored_cleanly: true,
                held_keys_count: 0,
                held_buttons_count: 0,
                agent_watchdog_ok: true,
            }
        }
    }

    fn req(id: u64, profile: McpProfile, op: McpOp) -> McpIpcRequest {
        McpIpcRequest {
            id,
            version: IPC_PROTOCOL_VERSION,
            profile,
            op,
        }
    }

    fn agent_control_op(action: AgentControlAction, reason: Option<&str>) -> McpOp {
        McpOp::AgentControl {
            action,
            reason: reason.map(str::to_owned),
            limit: None,
        }
    }

    fn agent_control_req(
        id: u64,
        action: AgentControlAction,
        reason: Option<&str>,
    ) -> McpIpcRequest {
        req(
            id,
            McpProfile::ComputerUse,
            agent_control_op(action, reason),
        )
    }

    fn request_control_req(id: u64, reason: Option<&str>) -> McpIpcRequest {
        agent_control_req(id, AgentControlAction::RequestControl, reason)
    }

    fn select_spectator_req(id: u64) -> McpIpcRequest {
        agent_control_req(id, AgentControlAction::SelectSpectatorDisplay, None)
    }

    fn mouse_button_op(kind: MouseActionKind, x: f64, y: f64, button: MouseButton) -> McpOp {
        McpOp::MouseAction(MouseActionReq {
            kind,
            x: Some(x),
            y: Some(y),
            to_x: None,
            to_y: None,
            button: Some(button),
            scroll_x: 0,
            scroll_y: 0,
        })
    }

    fn mouse_button_req(
        id: u64,
        kind: MouseActionKind,
        x: f64,
        y: f64,
        button: MouseButton,
    ) -> McpIpcRequest {
        req(
            id,
            McpProfile::ComputerUse,
            mouse_button_op(kind, x, y, button),
        )
    }

    fn mouse_move_req(id: u64, x: f64, y: f64) -> McpIpcRequest {
        req(
            id,
            McpProfile::ComputerUse,
            McpOp::MouseAction(MouseActionReq {
                kind: MouseActionKind::Move,
                x: Some(x),
                y: Some(y),
                to_x: None,
                to_y: None,
                button: None,
                scroll_x: 0,
                scroll_y: 0,
            }),
        )
    }

    fn mouse_scroll_req(id: u64, scroll_x: i32, scroll_y: i32) -> McpIpcRequest {
        req(
            id,
            McpProfile::ComputerUse,
            McpOp::MouseAction(MouseActionReq {
                kind: MouseActionKind::Scroll,
                x: None,
                y: None,
                to_x: None,
                to_y: None,
                button: None,
                scroll_x,
                scroll_y,
            }),
        )
    }

    fn raw_capture_op() -> McpOp {
        McpOp::ScreenCapture {
            crop: None,
            max_width: None,
            max_height: None,
            format: None,
            quality: None,
            raw_rgba: true,
        }
    }

    fn raw_capture_req(id: u64) -> McpIpcRequest {
        req(id, McpProfile::ComputerUse, raw_capture_op())
    }

    fn type_req(id: u64, text: &str) -> McpIpcRequest {
        req(
            id,
            McpProfile::ComputerUse,
            McpOp::KeyboardType {
                text: text.to_owned(),
            },
        )
    }

    fn hotkey_req(id: u64, keys: &[&str]) -> McpIpcRequest {
        req(
            id,
            McpProfile::ComputerUse,
            McpOp::KeyboardHotkey {
                keys: keys.iter().map(|k| (*k).to_owned()).collect(),
            },
        )
    }

    fn status_req(id: u64) -> McpIpcRequest {
        req(id, McpProfile::ComputerUse, McpOp::SessionStatus)
    }

    fn enabled_cfg(require_approval: bool, max_per_sec: u32) -> AgentGuardConfig {
        AgentGuardConfig {
            enabled: true,
            require_session_approval: require_approval,
            max_actions_per_sec: max_per_sec,
            prefer_spectator_virtual_display: false,
            ..AgentGuardConfig::default()
        }
    }

    fn enabled_spectator_cfg(require_approval: bool, max_per_sec: u32) -> AgentGuardConfig {
        AgentGuardConfig {
            enabled: true,
            require_session_approval: require_approval,
            max_actions_per_sec: max_per_sec,
            prefer_spectator_virtual_display: true,
            ..AgentGuardConfig::default()
        }
    }

    #[test]
    fn disabled_by_default_rejects_control_and_dev_ops() {
        let backend = FakeBackend::new();
        let dispatcher = HostMcpDispatcher::disabled(backend);

        let r1 = dispatcher.handle_request(request_control_req(1, Some("test")), 10);
        assert!(!r1.ok);
        assert_eq!(r1.error.unwrap().code, McpErrorCode::Disabled);

        let r2 = dispatcher.handle_request(type_req(2, "hi"), 11);
        assert!(!r2.ok);
        assert_eq!(r2.error.unwrap().code, McpErrorCode::Disabled);

        let r3 = dispatcher.handle_request(req(3, McpProfile::Dev, McpOp::DevTelemetry), 12);
        assert!(!r3.ok);
        assert_eq!(r3.error.unwrap().code, McpErrorCode::Disabled);
        assert_eq!(dispatcher.hud_snapshot(12).state, AgentState::Disabled);
    }

    #[test]
    fn approval_flow_hitl_preemption_and_cooldown() {
        let backend = FakeBackend::new();
        let dispatcher = HostMcpDispatcher::new(enabled_cfg(true, 10), backend.clone(), false);

        let req_ctrl = dispatcher.handle_request(request_control_req(1, Some("assist")), 100);
        assert!(req_ctrl.ok);
        assert!(matches!(
            req_ctrl.result,
            Some(McpResult::AgentControl {
                state: AgentState::AwaitingApproval,
                ..
            })
        ));

        let blocked = dispatcher.handle_request(type_req(2, "early"), 101);
        assert_eq!(blocked.error.unwrap().code, McpErrorCode::AwaitingApproval);

        assert_eq!(dispatcher.approve_session(110).unwrap(), AgentState::Active);
        let down = dispatcher.handle_request(
            mouse_button_req(3, MouseActionKind::Down, 100.0, 200.0, MouseButton::Left),
            120,
        );
        assert!(down.ok);

        // Human input preempts immediately and releases held left button.
        let held = dispatcher
            .note_human_input(150)
            .expect("must preempt active agent");
        assert_eq!(held.buttons, vec![MouseButton::Left]);
        assert_eq!(backend.state().released.len(), 1);
        assert_eq!(dispatcher.hud_snapshot(150).state, AgentState::HumanPaused);

        let preempted = dispatcher.handle_request(type_req(4, "nope"), 200);
        assert_eq!(preempted.error.unwrap().code, McpErrorCode::Preempted);
        assert!(backend.state().injected_text.is_empty());

        // After 5s cooldown, state returns to Idle (not Active).
        assert_eq!(dispatcher.hud_snapshot(5_150).state, AgentState::Idle);
    }

    #[test]
    fn panic_kill_switch_triggers_backend_hook_and_releases_held_inputs() {
        let backend = FakeBackend::new();
        let dispatcher = HostMcpDispatcher::new(enabled_cfg(false, 10), backend.clone(), false);

        assert!(
            dispatcher
                .handle_request(request_control_req(1, None), 0)
                .ok
        );
        assert!(
            dispatcher
                .handle_request(
                    mouse_button_req(2, MouseActionKind::Down, 10.0, 20.0, MouseButton::Right),
                    10,
                )
                .ok
        );

        let held = dispatcher.trigger_panic_kill_switch(20);
        assert_eq!(held.buttons, vec![MouseButton::Right]);
        assert_eq!(backend.state().panic_calls, 1);
        assert_eq!(backend.state().released.len(), 1);
        assert_eq!(dispatcher.hud_snapshot(20).state, AgentState::Killed);

        let after_kill = dispatcher.handle_request(type_req(3, "blocked"), 25);
        assert_eq!(after_kill.error.unwrap().code, McpErrorCode::KillSwitch);

        dispatcher.reset_kill_switch();
        assert_eq!(dispatcher.hud_snapshot(30).state, AgentState::Idle);
    }

    #[test]
    fn rate_limit_clipboard_redaction_and_watchdog_release() {
        let backend = FakeBackend::new();
        let dispatcher = HostMcpDispatcher::new(enabled_cfg(false, 2), backend.clone(), false);

        assert!(
            dispatcher
                .handle_request(request_control_req(1, None), 100)
                .ok
        );

        let secret = "super-secret-token";
        assert!(
            dispatcher
                .handle_request(
                    req(
                        2,
                        McpProfile::ComputerUse,
                        McpOp::ClipboardSet {
                            text: secret.to_owned(),
                        },
                    ),
                    110,
                )
                .ok
        );
        assert!(
            dispatcher
                .handle_request(
                    mouse_button_req(3, MouseActionKind::Down, 50.0, 50.0, MouseButton::Middle),
                    120,
                )
                .ok
        );
        // Third action inside 1s window hits rate limit (max 2/s).
        let limited = dispatcher.handle_request(type_req(4, "x"), 130);
        assert_eq!(limited.error.unwrap().code, McpErrorCode::RateLimited);

        // Audit tail must never contain plaintext clipboard secret.
        let hud = dispatcher.hud_snapshot(140);
        for entry in &hud.recent_actions {
            assert!(!entry.summary.contains(secret));
        }
        assert!(
            hud.recent_actions
                .iter()
                .any(|e| e.tool == "clipboard_set" && e.summary == "<redacted 18 bytes>")
        );

        // Stuck-key watchdog releases held button after 5s idle.
        let released = dispatcher.sweep_watchdog(5_200);
        assert_eq!(released.buttons, vec![MouseButton::Middle]);
        assert_eq!(backend.state().released.len(), 1);
    }

    #[test]
    fn dev_gating_enforces_flag_and_profile_separation() {
        let backend = FakeBackend::new();
        let prod = HostMcpDispatcher::new(enabled_cfg(false, 10), backend.clone(), false);
        let denied = prod.handle_request(req(1, McpProfile::Dev, McpOp::DevTelemetry), 0);
        assert_eq!(denied.error.unwrap().code, McpErrorCode::Disabled);

        let dev = HostMcpDispatcher::new(enabled_cfg(false, 10), backend.clone(), true);
        let wrong_profile =
            dev.handle_request(req(2, McpProfile::ComputerUse, McpOp::DevTelemetry), 0);
        assert_eq!(wrong_profile.error.unwrap().code, McpErrorCode::Unsupported);

        let ok = dev.handle_request(req(3, McpProfile::Dev, McpOp::DevTelemetry), 0);
        assert!(ok.ok);
        assert!(matches!(ok.result, Some(McpResult::DevTelemetry(t)) if t.frames == 42));

        let watchdogs = dev.handle_request(req(4, McpProfile::Dev, McpOp::DevWatchdogs), 0);
        assert!(watchdogs.ok);
        let fault = dev.handle_request(
            req(
                5,
                McpProfile::Dev,
                McpOp::DevFaultInject {
                    kind: DevFaultKind::PacketLossPct,
                    value: Some(1.5),
                    duration_ms: None,
                },
            ),
            0,
        );
        assert!(fault.ok);
        assert_eq!(backend.state().faults.len(), 1);
    }

    #[test]
    fn screen_capture_supports_png_raw_crop_and_downscale() {
        let backend = FakeBackend::new();
        let dispatcher = HostMcpDispatcher::new(enabled_cfg(false, 10), backend, false);
        assert!(
            dispatcher
                .handle_request(request_control_req(1, None), 0)
                .ok
        );

        let png_resp = dispatcher.handle_request(
            req(
                2,
                McpProfile::ComputerUse,
                McpOp::ScreenCapture {
                    crop: Some(CaptureCrop {
                        x: 1,
                        y: 1,
                        width: 2,
                        height: 2,
                    }),
                    max_width: None,
                    max_height: None,
                    format: Some(CaptureFormat::Png),
                    quality: None,
                    raw_rgba: false,
                },
            ),
            10,
        );
        assert!(png_resp.ok);
        match png_resp.result.unwrap() {
            McpResult::ScreenCapture(cap) => {
                assert_eq!((cap.width, cap.height), (2, 2));
                assert_eq!(cap.format, Some(CaptureFormat::Png));
                assert!(cap.encoded_base64.is_some());
                assert!(cap.rgba_base64.is_none());
            }
            other => panic!("unexpected result: {other:?}"),
        }

        let raw_resp = dispatcher.handle_request(
            req(
                3,
                McpProfile::ComputerUse,
                McpOp::ScreenCapture {
                    crop: None,
                    max_width: Some(2),
                    max_height: Some(2),
                    format: None,
                    quality: None,
                    raw_rgba: true,
                },
            ),
            20,
        );
        assert!(raw_resp.ok);
        match raw_resp.result.unwrap() {
            McpResult::ScreenCapture(cap) => {
                assert_eq!((cap.width, cap.height), (2, 2));
                assert!(cap.rgba_base64.is_some());
            }
            other => panic!("unexpected result: {other:?}"),
        }

        let bad_fmt = dispatcher.handle_request(
            req(
                4,
                McpProfile::ComputerUse,
                McpOp::ScreenCapture {
                    crop: None,
                    max_width: None,
                    max_height: None,
                    format: Some(CaptureFormat::Webp),
                    quality: None,
                    raw_rgba: false,
                },
            ),
            30,
        );
        assert_eq!(bad_fmt.error.unwrap().code, McpErrorCode::Unsupported);
    }

    #[cfg(unix)]
    #[test]
    fn unix_bridge_round_trip_and_abrupt_disconnect_releases_held_inputs() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let socket_path = dir.path().join("mcp-private").join("mcp.sock");
        let backend = FakeBackend::new();
        let dispatcher = Arc::new(HostMcpDispatcher::new(
            enabled_cfg(false, 10),
            backend.clone(),
            true,
        ));
        let server = UnixMcpBridgeServer::bind(&socket_path, dispatcher.clone()).unwrap();

        let send_recv = |stream: &mut UnixStream, r: &McpIpcRequest| -> McpIpcResponse {
            let line = serde_json::to_string(r).unwrap();
            stream.write_all(line.as_bytes()).unwrap();
            stream.write_all(b"\n").unwrap();
            stream.flush().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut out = String::new();
            reader.read_line(&mut out).unwrap();
            serde_json::from_str(&out).unwrap()
        };

        {
            let mut client = UnixStream::connect(server.path()).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();

            let r1 = send_recv(&mut client, &request_control_req(1, Some("unix e2e")));
            assert!(r1.ok);

            let r2 = send_recv(
                &mut client,
                &mouse_button_req(2, MouseActionKind::Down, 25.0, 25.0, MouseButton::Left),
            );
            assert!(r2.ok);
            assert_eq!(
                dispatcher.hud_snapshot(unix_time_ms()).state,
                AgentState::Active
            );

            let r3 = send_recv(&mut client, &req(3, McpProfile::Dev, McpOp::DevTelemetry));
            assert!(r3.ok);
            assert!(matches!(r3.result, Some(McpResult::DevTelemetry(t)) if t.frames == 42));

            let bad_ver = send_recv(
                &mut client,
                &McpIpcRequest {
                    id: 4,
                    version: 999,
                    profile: McpProfile::ComputerUse,
                    op: McpOp::SessionStatus,
                },
            );
            assert!(!bad_ver.ok);
            assert_eq!(bad_ver.error.unwrap().code, McpErrorCode::Unsupported);

            // Drop client abruptly without ReleaseControl.
        }

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if !backend.state().released.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(backend.state().released.len(), 1);
        assert_eq!(backend.state().released[0].buttons, vec![MouseButton::Left]);
        assert_eq!(
            dispatcher.hud_snapshot(unix_time_ms()).state,
            AgentState::Idle
        );

        server.shutdown();
        assert!(!socket_path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn unix_bridge_enforces_disabled_dev_and_private_dir_mode() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixStream;

        let dir = tempfile::tempdir().unwrap();
        let private_dir = dir.path().join("sockdir");
        let socket_path = private_dir.join("mcp.sock");
        let backend = FakeBackend::new();
        let dispatcher = Arc::new(HostMcpDispatcher::disabled(backend));
        let server = UnixMcpBridgeServer::bind(&socket_path, dispatcher).unwrap();

        let dir_mode = std::fs::metadata(&private_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let sock_mode = std::fs::metadata(&socket_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(sock_mode, 0o600);

        let mut client = UnixStream::connect(server.path()).unwrap();
        let line = serde_json::to_string(&req(1, McpProfile::Dev, McpOp::DevTelemetry)).unwrap();
        client.write_all(line.as_bytes()).unwrap();
        client.write_all(b"\n").unwrap();
        client.flush().unwrap();
        let mut resp_line = String::new();
        BufReader::new(&client).read_line(&mut resp_line).unwrap();
        let resp: McpIpcResponse = serde_json::from_str(&resp_line).unwrap();
        assert!(!resp.ok);
        assert_eq!(resp.error.unwrap().code, McpErrorCode::Disabled);

        drop(server);
        assert!(!socket_path.exists());
    }

    #[test]
    fn spectator_display_lease_is_honest_and_released_on_stop() {
        let backend = FakeBackend::new();

        // Disabled config rejects selection before touching backend.
        let disabled = HostMcpDispatcher::disabled(backend.clone());
        let resp = disabled.handle_request(select_spectator_req(1), 0);
        assert_eq!(resp.error.unwrap().code, McpErrorCode::Disabled);
        assert!(backend.state().spectator_acquired.is_empty());

        // Enabled with prefer_spectator_virtual_display = false rejects honestly.
        let mut no_spec = enabled_cfg(false, 10);
        no_spec.prefer_spectator_virtual_display = false;
        let disp_no_spec = HostMcpDispatcher::new(no_spec, backend.clone(), false);
        let resp = disp_no_spec.handle_request(select_spectator_req(2), 10);
        assert_eq!(resp.error.unwrap().code, McpErrorCode::Disabled);

        // Backend without virtual display driver returns Unsupported (never fakes isolation).
        let disp = HostMcpDispatcher::new(enabled_spectator_cfg(false, 10), backend.clone(), false);
        let resp = disp.handle_request(select_spectator_req(3), 20);
        assert_eq!(resp.error.unwrap().code, McpErrorCode::Unsupported);
        assert!(disp.active_spectator_display_id().is_none());

        // When driver is available, lease is acquired, reflected in session_status, and released on kill/release/disconnect.
        backend.state().spectator_supported = true;
        let acquired = disp.handle_request(select_spectator_req(4), 30);
        assert!(acquired.ok);
        let Some(McpResult::AgentControl {
            spectator_display_id: Some(id),
            ..
        }) = acquired.result
        else {
            panic!("expected spectator_display_id");
        };
        assert_eq!(id, "mcp-spec-1");
        assert_eq!(
            disp.active_spectator_display_id().as_deref(),
            Some("mcp-spec-1")
        );

        let status = disp.handle_request(status_req(5), 31);
        match status.result.unwrap() {
            McpResult::SessionStatus(s) => {
                assert!(s.geometry.spectator_isolated);
                assert_eq!(s.geometry.display_id.as_deref(), Some("mcp-spec-1"));
            }
            other => panic!("unexpected result: {other:?}"),
        }

        disp.trigger_panic_kill_switch(40);
        assert!(disp.active_spectator_display_id().is_none());
        assert_eq!(backend.state().spectator_released, vec!["mcp-spec-1"]);

        // Re-acquire after kill switch reset, then verify disconnect releases it.
        disp.reset_kill_switch();
        let acquired2 = disp.handle_request(select_spectator_req(6), 50);
        assert!(acquired2.ok);
        assert_eq!(
            disp.active_spectator_display_id().as_deref(),
            Some("mcp-spec-2")
        );
        disp.on_client_disconnect(60);
        assert!(disp.active_spectator_display_id().is_none());
        assert_eq!(
            backend.state().spectator_released,
            vec!["mcp-spec-1", "mcp-spec-2"]
        );
    }

    #[test]
    fn handle_json_line_includes_bridge_info_on_session_status() {
        let backend = FakeBackend::new();
        backend.state().bridge_info = Some(BridgeInfo {
            target: McpTarget::Host,
            version: "8.0.0".to_owned(),
            build_sha: Some("deadbeef".to_owned()),
            run_id: None,
            session_id: Some("sess-1".to_owned()),
            capabilities: vec!["session_status".to_owned(), "agent_control".to_owned()],
            effective_guard_config: None,
            endpoint: "/tmp/test.sock".to_owned(),
        });
        let disp = HostMcpDispatcher::new(enabled_cfg(true, 12), backend, false);
        let line = serde_json::to_string(&status_req(7)).unwrap();
        let raw_out = disp.handle_json_line(&line, 100);
        let val: serde_json::Value = serde_json::from_str(&raw_out).unwrap();
        assert_eq!(val["ok"], serde_json::json!(true));
        let info = &val["result"]["bridge_info"];
        assert_eq!(info["target"], serde_json::json!("host"));
        assert_eq!(info["version"], serde_json::json!("8.0.0"));
        assert_eq!(info["endpoint"], serde_json::json!("/tmp/test.sock"));
        assert_eq!(
            info["effective_guard_config"]["max_actions_per_sec"],
            serde_json::json!(12)
        );
    }

    #[test]
    fn ipc_dispatch_rejects_human_only_approve_deny_and_reset_kill_while_local_methods_succeed() {
        let backend = FakeBackend::new();
        let disp = HostMcpDispatcher::new(enabled_cfg(true, 10), backend.clone(), false);

        // Request control -> AwaitingApproval.
        let req_ctrl = disp.handle_request(request_control_req(1, Some("assist")), 100);
        assert!(req_ctrl.ok);
        assert_eq!(disp.hud_snapshot(100).state, AgentState::AwaitingApproval);

        // IPC ApproveSession MUST be refused and leave state untouched.
        let ipc_approve = disp.handle_request(
            agent_control_req(2, AgentControlAction::ApproveSession, None),
            105,
        );
        assert!(!ipc_approve.ok);
        let err = ipc_approve.error.expect("IPC approve must fail");
        assert_eq!(err.code, McpErrorCode::Unsupported);
        assert!(err.message.contains("local UI actions"), "{}", err.message);
        assert_eq!(disp.hud_snapshot(105).state, AgentState::AwaitingApproval);

        // IPC DenySession MUST also be refused over raw JSON line dispatch.
        let deny_line =
            serde_json::to_string(&agent_control_req(3, AgentControlAction::DenySession, None))
                .unwrap();
        let deny_val: serde_json::Value =
            serde_json::from_str(&disp.handle_json_line(&deny_line, 106)).unwrap();
        assert_eq!(deny_val["ok"], serde_json::json!(false));
        assert_eq!(deny_val["error"]["code"], serde_json::json!("unsupported"));
        assert_eq!(disp.hud_snapshot(106).state, AgentState::AwaitingApproval);

        // Trusted local approval succeeds and activates agent control.
        assert_eq!(disp.approve_local(110).unwrap(), AgentState::Active);
        assert_eq!(disp.hud_snapshot(110).state, AgentState::Active);

        // Acquire a spectator lease and hold a button, then verify trusted local denial releases both.
        assert!(
            disp.handle_request(
                mouse_button_req(4, MouseActionKind::Down, 25.0, 25.0, MouseButton::Left),
                115,
            )
            .ok
        );
        let held = disp.deny_local(120);
        assert_eq!(held.buttons, vec![MouseButton::Left]);
        assert_eq!(disp.hud_snapshot(120).state, AgentState::Idle);

        // Trigger panic kill switch; IPC ResetKillSwitch MUST be refused and leave Killed.
        let _ = disp.trigger_panic_kill_switch(130);
        assert_eq!(disp.hud_snapshot(130).state, AgentState::Killed);
        let ipc_reset = disp.handle_request(
            agent_control_req(5, AgentControlAction::ResetKillSwitch, None),
            135,
        );
        assert!(!ipc_reset.ok);
        let reset_err = ipc_reset.error.expect("IPC reset kill must fail");
        assert_eq!(reset_err.code, McpErrorCode::Unsupported);
        assert!(
            reset_err.message.contains("local UI actions"),
            "{}",
            reset_err.message
        );
        assert_eq!(disp.hud_snapshot(135).state, AgentState::Killed);

        // Trusted local kill-switch reset succeeds.
        disp.reset_kill_local();
        assert_eq!(disp.hud_snapshot(140).state, AgentState::Idle);
    }

    #[test]
    fn spectator_isolation_invalidation_on_recovery_failure_and_restoration() {
        let backend = FakeBackend::new();
        backend.state().spectator_supported = true;
        backend.state().spectator_isolation_verified = Some(true);
        let disp = HostMcpDispatcher::new(enabled_spectator_cfg(false, 10), backend.clone(), false);

        // Acquire verified spectator lease.
        let acquired = disp.handle_request(select_spectator_req(1), 10);
        assert!(acquired.ok);
        assert_eq!(
            disp.active_spectator_display_id().as_deref(),
            Some("mcp-spec-1")
        );

        let check_status = |id, ts| match disp.handle_request(status_req(id), ts).result.unwrap() {
            McpResult::SessionStatus(s) => s.geometry,
            other => panic!("unexpected result: {other:?}"),
        };

        // Initially verified -> spectator_isolated is true with leased display_id.
        let initial = check_status(2, 11);
        assert!(initial.spectator_isolated);
        assert_eq!(initial.display_id.as_deref(), Some("mcp-spec-1"));

        // Backend topology recovery fails -> dispatcher must NOT force spectator_isolated = true.
        backend.state().spectator_isolation_verified = Some(false);
        let failed = check_status(3, 12);
        assert!(!failed.spectator_isolated);
        assert_eq!(failed.display_id, None);
        // Lease handle remains tracked so teardown/disconnect still cleans it up.
        assert_eq!(
            disp.active_spectator_display_id().as_deref(),
            Some("mcp-spec-1")
        );

        // Subsequent verified recovery restores spectator_isolated = true.
        backend.state().spectator_isolation_verified = Some(true);
        let restored = check_status(4, 13);
        assert!(restored.spectator_isolated);
        assert_eq!(restored.display_id.as_deref(), Some("mcp-spec-1"));

        // Even when a backend omits spectator_isolation_verified (None), a false
        // geometry.spectator_isolated from session_status() clears spectator_isolated.
        backend.state().spectator_isolation_verified = None;
        backend.state().session_geometry_isolated = Some(false);
        let fallback_failed = check_status(5, 14);
        assert!(!fallback_failed.spectator_isolated);
        assert_eq!(fallback_failed.display_id, None);

        backend.state().session_geometry_isolated = Some(true);
        let fallback_restored = check_status(6, 15);
        assert!(fallback_restored.spectator_isolated);
        assert_eq!(fallback_restored.display_id.as_deref(), Some("mcp-spec-1"));
    }

    #[test]
    fn probe_connection_disconnect_preserves_other_clients_lease_and_spectator_display() {
        let backend = FakeBackend::new();
        backend.state().spectator_supported = true;
        backend.state().spectator_isolation_verified = Some(true);
        let disp = HostMcpDispatcher::new(enabled_spectator_cfg(false, 10), backend.clone(), false);

        // Connection 1 acquires control lease + spectator display + holds a mouse button.
        assert!(
            disp.handle_request_for_conn(Some(1), request_control_req(1, Some("primary")), 10)
                .ok
        );
        assert!(
            disp.handle_request_for_conn(Some(1), select_spectator_req(2), 11)
                .ok
        );
        assert!(
            disp.handle_request_for_conn(
                Some(1),
                mouse_button_req(3, MouseActionKind::Down, 10.0, 10.0, MouseButton::Left),
                12,
            )
            .ok
        );

        // Connection 2 (--doctor probe) queries status and disconnects: MUST NOT revoke conn 1.
        assert!(disp.handle_request_for_conn(Some(2), status_req(4), 15).ok);
        let probe_released = disp.on_connection_disconnect(2, 16);
        assert!(probe_released.is_empty());
        assert_eq!(disp.hud_snapshot(16).state, AgentState::Active);
        assert_eq!(
            disp.active_spectator_display_id().as_deref(),
            Some("mcp-spec-1")
        );
        assert!(backend.state().spectator_released.is_empty());
        assert!(backend.state().released.is_empty());

        // Connection 1 disconnecting MUST revoke lease, release held button, and destroy spectator.
        let owner_released = disp.on_connection_disconnect(1, 20);
        assert_eq!(owner_released.buttons, vec![MouseButton::Left]);
        assert_eq!(disp.hud_snapshot(20).state, AgentState::Idle);
        assert_eq!(disp.active_spectator_display_id(), None);
        assert_eq!(backend.state().spectator_released, vec!["mcp-spec-1"]);
    }

    #[test]
    fn hotkey_rejects_default_and_configured_panic_hotkeys() {
        let backend = FakeBackend::new();
        let cfg = AgentGuardConfig {
            panic_hotkey: "Ctrl+Shift+F12".to_owned(),
            ..enabled_cfg(false, 10)
        };
        let disp = HostMcpDispatcher::new(cfg, backend.clone(), false);
        assert!(disp.handle_request(request_control_req(1, None), 10).ok);

        for blocked in [
            vec!["Ctrl".to_owned(), "Alt".to_owned(), "Esc".to_owned()],
            vec!["Escape".to_owned(), "LAlt".to_owned(), "Control".to_owned()],
            vec!["Shift".to_owned(), "Ctrl".to_owned(), "F12".to_owned()],
        ] {
            let resp = disp.handle_request(
                req(
                    2,
                    McpProfile::ComputerUse,
                    McpOp::KeyboardHotkey { keys: blocked },
                ),
                11,
            );
            assert!(!resp.ok);
            assert_eq!(resp.error.unwrap().code, McpErrorCode::Invalid);
        }
        assert!(backend.state().injected_hotkeys.is_empty());

        // Ordinary hotkey still succeeds.
        let allowed = disp.handle_request(hotkey_req(3, &["Ctrl", "C"]), 12);
        assert!(allowed.ok);
        assert_eq!(backend.state().injected_hotkeys.len(), 1);
    }

    #[test]
    fn concurrent_spectator_disconnect_never_tears_down_next_clients_display() {
        let backend = FakeBackend::new();
        backend.state().spectator_supported = true;
        backend.state().spectator_isolation_verified = Some(true);
        // Model a real single-display Windows backend that reuses the same OS
        // output name (`\\.\DISPLAY9`) with a fresh monotonic lease_token.
        backend.state().reuse_single_backend_display = true;
        let disp = Arc::new(HostMcpDispatcher::new(
            enabled_spectator_cfg(false, 20),
            backend.clone(),
            false,
        ));

        // Conn 1 acquires control lease, spectator display `\\.\DISPLAY9` (token 1), and holds a button.
        assert!(
            disp.handle_request_for_conn(Some(1), request_control_req(1, Some("conn1")), 10)
                .ok
        );
        assert!(
            disp.handle_request_for_conn(Some(1), select_spectator_req(2), 11)
                .ok
        );
        assert_eq!(
            disp.active_spectator_display_id().as_deref(),
            Some(r"\\.\DISPLAY9")
        );
        assert_eq!(backend.spectator_snapshot().unwrap().lease_token, 1);
        assert!(
            disp.handle_request_for_conn(
                Some(1),
                mouse_button_req(3, MouseActionKind::Down, 10.0, 10.0, MouseButton::Left),
                12,
            )
            .ok
        );

        // Interleave conn 2 acquiring spectator display (reusing `\\.\DISPLAY9` with
        // fresh token 2) right after conn 1 detaches under lock and right before conn 1
        // executes backend.release_spectator_display_lease(..., token = 1).
        let disp_for_hook = Arc::clone(&disp);
        backend.state().on_release_held = Some(Box::new(move || {
            let acquired =
                disp_for_hook.handle_request_for_conn(Some(2), select_spectator_req(4), 20);
            assert!(
                acquired.ok,
                "conn 2 should acquire a fresh spectator display after conn 1 detached"
            );
        }));

        let released = disp.on_connection_disconnect(1, 15);
        assert_eq!(released.buttons, vec![MouseButton::Left]);

        // Conn 1 issued release for stale token 1, which MUST be ignored by the backend
        // so conn 2's active lease (token 2 on the same `\\.\DISPLAY9` name!) stays alive!
        assert_eq!(
            backend.state().spectator_release_calls,
            vec![(r"\\.\DISPLAY9".to_owned(), 1)]
        );
        assert!(
            backend.state().spectator_released.is_empty(),
            "stale token 1 disconnect must NOT destroy conn 2's reused display"
        );
        assert_eq!(backend.spectator_snapshot().unwrap().lease_token, 2);
        assert_eq!(
            disp.active_spectator_display_id().as_deref(),
            Some(r"\\.\DISPLAY9")
        );

        // Conn 2 activates control and captures successfully on its intact lease.
        assert!(
            disp.handle_request_for_conn(Some(2), request_control_req(5, Some("conn2")), 21)
                .ok
        );
        assert!(
            disp.handle_request_for_conn(Some(2), raw_capture_req(6), 22)
                .ok
        );

        // Conn 1 disconnecting again is a no-op; conn 2 disconnecting releases token 2 cleanly.
        let _ = disp.on_connection_disconnect(1, 25);
        assert_eq!(backend.spectator_snapshot().unwrap().lease_token, 2);
        let _ = disp.on_connection_disconnect(2, 30);
        assert_eq!(disp.active_spectator_display_id(), None);
        assert!(backend.spectator_snapshot().is_none());
        assert_eq!(backend.state().spectator_released, vec![r"\\.\DISPLAY9"]);
        assert_eq!(
            backend.state().spectator_release_calls,
            vec![
                (r"\\.\DISPLAY9".to_owned(), 1),
                (r"\\.\DISPLAY9".to_owned(), 2),
            ]
        );
    }

    #[test]
    fn non_owner_connection_is_rejected_with_busy_on_all_active_lease_operations() {
        let backend = FakeBackend::new();
        backend.state().spectator_supported = true;
        backend.state().spectator_isolation_verified = Some(true);
        let disp = HostMcpDispatcher::new(enabled_spectator_cfg(false, 60), backend.clone(), false);

        // Conn 1 acquires control and spectator leases.
        assert!(
            disp.handle_request_for_conn(Some(1), request_control_req(1, Some("owner")), 10)
                .ok
        );
        assert!(
            disp.handle_request_for_conn(Some(1), select_spectator_req(2), 11)
                .ok
        );

        let non_owner_ops = vec![
            raw_capture_op(),
            mouse_button_op(MouseActionKind::Click, 10.0, 10.0, MouseButton::Left),
            McpOp::KeyboardType {
                text: "hijack".to_owned(),
            },
            McpOp::KeyboardHotkey {
                keys: vec!["Ctrl".to_owned(), "C".to_owned()],
            },
            McpOp::ClipboardGet,
            McpOp::ClipboardSet {
                text: "hijack".to_owned(),
            },
            agent_control_op(AgentControlAction::ReleaseControl, None),
            agent_control_op(AgentControlAction::PauseForHuman, None),
            agent_control_op(AgentControlAction::SelectSpectatorDisplay, None),
        ];

        for (idx, op) in non_owner_ops.into_iter().enumerate() {
            let resp = disp.handle_request_for_conn(
                Some(2),
                req(10 + idx as u64, McpProfile::ComputerUse, op),
                20 + idx as u64,
            );
            assert!(!resp.ok, "op #{idx} must fail for non-owner conn 2");
            assert_eq!(
                resp.error.unwrap().code,
                McpErrorCode::Busy,
                "op #{idx} must return Busy for non-owner conn 2"
            );
        }

        // Conn 1's active lease, spectator display, and backend state remain untouched.
        assert_eq!(disp.hud_snapshot(40).state, AgentState::Active);
        assert_eq!(
            disp.active_spectator_display_id().as_deref(),
            Some("mcp-spec-1")
        );
        assert!(backend.state().injected_mouse.is_empty());
        assert!(backend.state().injected_text.is_empty());
        assert!(backend.state().injected_hotkeys.is_empty());
        assert!(backend.state().clipboard.is_none());
        assert!(backend.state().spectator_released.is_empty());

        // Owner conn 1 can still execute actions and cleanly release control.
        assert!(
            disp.handle_request_for_conn(Some(1), type_req(50, "ok"), 50)
                .ok
        );
        assert!(
            disp.handle_request_for_conn(
                Some(1),
                agent_control_req(51, AgentControlAction::ReleaseControl, None),
                51,
            )
            .ok
        );
        assert_eq!(disp.hud_snapshot(52).state, AgentState::Idle);
        assert_eq!(disp.active_spectator_display_id(), None);
        assert_eq!(backend.state().spectator_released, vec!["mcp-spec-1"]);
    }

    #[test]
    fn select_spectator_display_blocked_on_kill_switch_awaiting_approval_and_rolled_back_mid_call()
    {
        // 1. Blocked immediately when Killed or AwaitingApproval.
        let backend = FakeBackend::new();
        backend.state().spectator_supported = true;
        let disp = Arc::new(HostMcpDispatcher::new(
            enabled_spectator_cfg(true, 10),
            backend.clone(),
            false,
        ));

        // RequestControl -> AwaitingApproval -> SelectSpectatorDisplay must fail with Busy.
        assert!(
            disp.handle_request_for_conn(Some(1), request_control_req(1, Some("pending")), 10)
                .ok
        );
        assert_eq!(disp.hud_snapshot(10).state, AgentState::AwaitingApproval);
        let awaiting_resp = disp.handle_request_for_conn(Some(1), select_spectator_req(2), 11);
        assert!(!awaiting_resp.ok);
        assert_eq!(awaiting_resp.error.unwrap().code, McpErrorCode::Busy);
        assert!(backend.state().spectator_acquired.is_empty());

        // Trigger panic kill switch -> SelectSpectatorDisplay must fail with KillSwitch.
        let _ = disp.trigger_panic_kill_switch(15);
        let killed_resp = disp.handle_request_for_conn(Some(1), select_spectator_req(3), 16);
        assert!(!killed_resp.ok);
        assert_eq!(killed_resp.error.unwrap().code, McpErrorCode::KillSwitch);
        assert!(backend.state().spectator_acquired.is_empty());

        // 2. Mid-call kill switch trips during request_spectator_display -> immediate rollback.
        disp.reset_kill_local();
        let disp_kill = Arc::clone(&disp);
        backend.state().on_request_spectator = Some(Box::new(move || {
            let _ = disp_kill.trigger_panic_kill_switch(25);
        }));
        let mid_kill_resp = disp.handle_request_for_conn(Some(1), select_spectator_req(4), 20);
        assert!(!mid_kill_resp.ok);
        assert_eq!(mid_kill_resp.error.unwrap().code, McpErrorCode::KillSwitch);
        assert_eq!(disp.active_spectator_display_id(), None);
        assert_eq!(backend.state().spectator_acquired, vec!["mcp-spec-1"]);
        assert_eq!(backend.state().spectator_released, vec!["mcp-spec-1"]);

        // 3. Mid-call connection disconnect during request_spectator_display -> immediate rollback.
        disp.reset_kill_local();
        let disp_disc = Arc::clone(&disp);
        backend.state().on_request_spectator = Some(Box::new(move || {
            let _ = disp_disc.on_connection_disconnect(1, 35);
        }));
        let mid_disc_resp = disp.handle_request_for_conn(Some(1), select_spectator_req(5), 30);
        assert!(!mid_disc_resp.ok);
        assert_eq!(mid_disc_resp.error.unwrap().code, McpErrorCode::Busy);
        assert_eq!(disp.active_spectator_display_id(), None);
        assert_eq!(
            backend.state().spectator_acquired,
            vec!["mcp-spec-1", "mcp-spec-2"]
        );
        assert_eq!(
            backend.state().spectator_released,
            vec!["mcp-spec-1", "mcp-spec-2"]
        );
    }

    #[test]
    fn failed_mouse_down_does_not_clear_button_after_preemption() {
        let cfg = enabled_spectator_cfg(false, 50);
        let backend = FakeBackend::new();
        backend.state().spectator_supported = true;
        let disp = Arc::new(HostMcpDispatcher::new(cfg, backend, false));

        let req_ctrl = disp.handle_request_for_conn(Some(1), request_control_req(1, None), 10);
        assert!(req_ctrl.ok);

        // Press Left, trigger human preemption (bumping preempt_epoch), then verify
        // rollback_button_down for the pre-preemption epoch cannot mutate a new press.
        {
            let mut g = disp.lock_guard();
            g.note_button_down(MouseButton::Left, 15);
            let old_epoch = g.preempt_epoch();
            let _ = g.note_human_input(20);
            let prev = g.note_button_down(MouseButton::Left, 25);
            g.rollback_button_down(MouseButton::Left, old_epoch, 15, None);
            assert_eq!(g.held_buttons_count(), 1);
            // Same epoch, stale timestamp also leaves the newer press intact.
            let new_epoch = g.preempt_epoch();
            g.rollback_button_down(MouseButton::Left, new_epoch, 15, None);
            assert_eq!(g.held_buttons_count(), 1);
            // Matching epoch and timestamp rolls back cleanly.
            g.rollback_button_down(MouseButton::Left, new_epoch, 25, prev);
            assert_eq!(g.held_buttons_count(), 0);
        }
    }

    #[test]
    fn pending_spectator_blocks_concurrent_acquire_until_cancelled_call_returns() {
        let mut cfg = enabled_cfg(false, 50);
        cfg.prefer_spectator_virtual_display = true;
        let backend = FakeBackend::new();
        backend.state().spectator_supported = true;
        let disp = Arc::new(HostMcpDispatcher::new(cfg, backend.clone(), false));

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        backend.state().on_request_spectator = Some(Box::new(move || {
            let _ = entered_tx.send(());
            let _ = resume_rx.recv_timeout(std::time::Duration::from_secs(5));
        }));

        let disp1 = Arc::clone(&disp);
        let t1 = std::thread::spawn(move || {
            disp1.handle_request_for_conn(Some(1), select_spectator_req(1), 10)
        });
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("first acquire entered backend");

        // Disconnect conn 1 while its backend call is still running.
        let _ = disp.on_connection_disconnect(1, 15);

        // Conn 2 must receive Busy until conn 1's in-flight backend call returns.
        let concurrent = disp.handle_request_for_conn(Some(2), select_spectator_req(2), 20);
        assert!(!concurrent.ok);
        assert_eq!(concurrent.error.unwrap().code, McpErrorCode::Busy);

        // Let conn 1 return: it must roll back its own lease and clear pending_spectator.
        let _ = resume_tx.send(());
        let resp1 = t1.join().expect("thread 1 joined");
        assert!(!resp1.ok);
        assert_eq!(resp1.error.unwrap().code, McpErrorCode::Busy);
        assert_eq!(backend.state().spectator_acquired, vec!["mcp-spec-1"]);
        assert_eq!(backend.state().spectator_released, vec!["mcp-spec-1"]);

        // Now conn 2 succeeds cleanly.
        let resp2 = disp.handle_request_for_conn(Some(2), select_spectator_req(3), 30);
        assert!(resp2.ok);
        assert_eq!(
            disp.active_spectator_display_id().as_deref(),
            Some("mcp-spec-2")
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_read_bounded_line_rejects_truncated_eof_and_exits_on_shutdown() {
        use std::io::{ErrorKind, Read};
        use std::sync::atomic::AtomicBool;

        struct PartialThenBlock {
            sent: bool,
            partial: &'static [u8],
            shutdown: Arc<AtomicBool>,
        }
        impl Read for PartialThenBlock {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if !self.sent {
                    self.sent = true;
                    buf[..self.partial.len()].copy_from_slice(self.partial);
                    return Ok(self.partial.len());
                }
                self.shutdown.store(true, Ordering::Release);
                Err(std::io::Error::from(ErrorKind::WouldBlock))
            }
        }

        // Truncated EOF mid-frame must return Eof, never Line.
        let shutdown = AtomicBool::new(false);
        let mut eof_reader = std::io::BufReader::new(&b"{\"id\":1"[..]);
        let mut out = Vec::new();
        assert!(matches!(
            unix_server::read_bounded_line_for_test(&mut eof_reader, &mut out, 1024, &shutdown),
            Ok(true)
        ));

        // Shutdown during partial WouldBlock must exit promptly as Eof.
        let shutdown2 = Arc::new(AtomicBool::new(false));
        let mut block_reader = std::io::BufReader::new(PartialThenBlock {
            sent: false,
            partial: b"{\"id\":1",
            shutdown: Arc::clone(&shutdown2),
        });
        out.clear();
        assert!(matches!(
            unix_server::read_bounded_line_for_test(&mut block_reader, &mut out, 1024, &shutdown2),
            Ok(true)
        ));
    }

    #[test]
    fn virtual_desktop_mapping_handles_negative_origins_hidpi_and_spectator_clamping() {
        // Primary monitor at (0, 0) 1920x1080, isolated spectator monitor to the left/above at (-1280, -720) 1280x720.
        let virtual_screen = DesktopRect {
            left: -1280,
            top: -720,
            width: 3200,
            height: 1800,
        };
        let spectator = DesktopRect {
            left: -1280,
            top: -720,
            width: 1280,
            height: 720,
        };
        let geom =
            display_geometry_from_metrics(1280, 720, 100, Some(r"\\.\DISPLAY9".to_owned()), true);
        assert_eq!(geom.stream_width, 1280);
        assert_eq!(geom.logical_width, 1280);
        assert_eq!(geom.dpi_scale, 1.0);

        // Top-left of spectator maps to (0, 0) on the virtual desktop.
        let (x0, y0) =
            map_logical_to_virtual_desktop(&geom, 0.0, 0.0, spectator, virtual_screen).unwrap();
        assert_eq!((x0, y0), (0, 0));

        // Bottom-right of spectator maps strictly inside spectator's sub-range (NEVER onto primary at x>=0!).
        let (x1, y1) =
            map_logical_to_virtual_desktop(&geom, 1279.0, 719.0, spectator, virtual_screen)
                .unwrap();
        let primary_start_abs_x = ((1280_i64 * 65535 + 1599) / 3199) as i32;
        assert!(
            x1 < primary_start_abs_x,
            "x1={x1} must stay strictly left of primary ({primary_start_abs_x})"
        );
        assert!(y1 < ((720_i64 * 65535 + 899) / 1799) as i32);

        // HiDPI 150% monitor placed to the right of primary at (1920, 0) 1920x1080 -> logical 1280x720.
        let right_monitor = DesktopRect {
            left: 1920,
            top: 0,
            width: 1920,
            height: 1080,
        };
        let wide_vscreen = DesktopRect {
            left: 0,
            top: 0,
            width: 3840,
            height: 1080,
        };
        let hidpi = display_geometry_from_metrics(1920, 1080, 150, None, false);
        assert_eq!((hidpi.logical_width, hidpi.logical_height), (1280, 720));
        assert_eq!(hidpi.dpi_scale, 1.5);
        let (rx_start, ry_start) =
            map_logical_to_virtual_desktop(&hidpi, 0.0, 0.0, right_monitor, wide_vscreen).unwrap();
        assert!(rx_start >= 32768);
        assert_eq!(ry_start, 0);
        let (rx_end, ry_end) =
            map_logical_to_virtual_desktop(&hidpi, 1279.0, 719.0, right_monitor, wide_vscreen)
                .unwrap();
        assert_eq!((rx_end, ry_end), (65535, 65535));

        // Out-of-bounds logical coordinates and zero rects are rejected.
        assert_eq!(
            map_logical_to_virtual_desktop(&hidpi, 1280.0, 10.0, right_monitor, wide_vscreen)
                .unwrap_err()
                .code,
            McpErrorCode::Invalid
        );
        assert_eq!(
            map_logical_to_virtual_desktop(&hidpi, -1.0, 10.0, right_monitor, wide_vscreen)
                .unwrap_err()
                .code,
            McpErrorCode::Invalid
        );
        let zero_rect = DesktopRect {
            left: 0,
            top: 0,
            width: 0,
            height: 720,
        };
        assert_eq!(
            map_logical_to_virtual_desktop(&hidpi, 10.0, 10.0, zero_rect, wide_vscreen)
                .unwrap_err()
                .code,
            McpErrorCode::Internal
        );
    }

    #[test]
    fn bgra_to_rgba_swizzles_channels_and_forces_opaque_alpha() {
        let bgra = [10u8, 20, 30, 0, 100, 150, 200, 42];
        let rgba = bgra_to_rgba_opaque(&bgra).unwrap();
        assert_eq!(rgba, vec![30, 20, 10, 255, 200, 150, 100, 255]);
        assert!(bgra_to_rgba_opaque(&[1, 2, 3]).is_err());
    }

    #[test]
    fn build_text_events_handles_utf16_surrogates_crlf_tab_chunking_and_limits() {
        let events = build_text_events("A\r\n\t🚀\n").unwrap();
        assert_eq!(
            events,
            vec![
                TextKeyEvent::Unicode {
                    code_unit: b'A' as u16,
                    down: true,
                },
                TextKeyEvent::Unicode {
                    code_unit: b'A' as u16,
                    down: false,
                },
                TextKeyEvent::VirtualKey {
                    vk: 0x0D,
                    down: true,
                },
                TextKeyEvent::VirtualKey {
                    vk: 0x0D,
                    down: false,
                },
                TextKeyEvent::VirtualKey {
                    vk: 0x09,
                    down: true,
                },
                TextKeyEvent::VirtualKey {
                    vk: 0x09,
                    down: false,
                },
                // 🚀 = U+1F680 -> UTF-16 surrogate pair [0xD83D, 0xDE80]: down, down, up, up.
                TextKeyEvent::Unicode {
                    code_unit: 0xD83D,
                    down: true,
                },
                TextKeyEvent::Unicode {
                    code_unit: 0xDE80,
                    down: true,
                },
                TextKeyEvent::Unicode {
                    code_unit: 0xD83D,
                    down: false,
                },
                TextKeyEvent::Unicode {
                    code_unit: 0xDE80,
                    down: false,
                },
                TextKeyEvent::VirtualKey {
                    vk: 0x0D,
                    down: true,
                },
                TextKeyEvent::VirtualKey {
                    vk: 0x0D,
                    down: false,
                },
            ]
        );

        // Chunking with small max_chunk NEVER splits a surrogate pair across chunks.
        let chunks = chunk_text_events(&events, 4);
        assert_eq!(chunks.iter().map(|c| c.len()).sum::<usize>(), events.len());
        for chunk in &chunks {
            let downs = chunk.iter().filter(|e| e.is_down()).count();
            let ups = chunk.iter().filter(|e| !e.is_down()).count();
            assert_eq!(
                downs, ups,
                "chunk must keep every down/up balanced: {chunk:?}"
            );
        }

        // Empty, NUL, and oversized text rejected cleanly.
        assert_eq!(
            build_text_events("").unwrap_err().code,
            McpErrorCode::Invalid
        );
        assert_eq!(
            build_text_events("abc\0def").unwrap_err().code,
            McpErrorCode::Invalid
        );
        let too_long = "x".repeat(MAX_INJECT_TEXT_CHARS + 1);
        assert_eq!(
            build_text_events(&too_long).unwrap_err().code,
            McpErrorCode::Invalid
        );
    }

    #[test]
    fn hotkey_sequence_presses_in_order_releases_in_reverse_and_rejects_invalid() {
        let keys: Vec<String> = ["Ctrl", "Shift", "P"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let seq = build_hotkey_sequence(&keys).unwrap();
        assert_eq!(
            seq,
            vec![
                (0x11, true),
                (0x10, true),
                (u16::from(b'P'), true),
                (u16::from(b'P'), false),
                (0x10, false),
                (0x11, false),
            ]
        );
        assert!(is_extended_vk(vk_from_key_name("Delete").unwrap()));
        assert!(is_extended_vk(vk_from_key_name("RAlt").unwrap()));
        assert!(!is_extended_vk(vk_from_key_name("A").unwrap()));

        assert_eq!(
            build_hotkey_sequence(&[]).unwrap_err().code,
            McpErrorCode::Invalid
        );
        assert_eq!(
            build_hotkey_sequence(&["Ctrl".to_owned(), "BogusKey".to_owned()])
                .unwrap_err()
                .code,
            McpErrorCode::Invalid
        );
        let too_many: Vec<String> = (1..=9).map(|i| format!("F{i}")).collect();
        assert_eq!(
            build_hotkey_sequence(&too_many).unwrap_err().code,
            McpErrorCode::Invalid
        );
    }

    #[test]
    fn dev_config_helpers_validate_diff_patch_profiles_and_migrations() {
        let base = Config::default();
        let diff_empty = dev_config_diff(&base);
        assert_eq!(diff_empty["changed_count"], serde_json::json!(0));

        // Valid patch updates known keys cleanly.
        let (patched, keys) = dev_config_validate_and_patch(
            &base,
            Some(&serde_json::json!({
                "min_log_level": "debug",
                "fec_percentage": 25,
            })),
        )
        .unwrap();
        assert_eq!(keys, vec!["fec_percentage", "min_log_level"]);
        assert_eq!(patched.get("min_log_level", ""), "debug");
        assert_eq!(patched.integer("fec_percentage", 0), 25);

        let diff = dev_config_diff(&patched);
        assert_eq!(diff["changed_count"], serde_json::json!(2));
        assert_eq!(
            diff["changed"]["min_log_level"]["current"],
            serde_json::json!("debug")
        );
        assert_eq!(
            diff["changed"]["fec_percentage"]["current"],
            serde_json::json!(25)
        );

        // Unknown fields, invalid values, and restricted secret keys MUST be rejected.
        assert_eq!(
            dev_config_validate_and_patch(
                &patched,
                Some(&serde_json::json!({ "totally_unknown_setting_xyz": 1 }))
            )
            .unwrap_err()
            .code,
            McpErrorCode::Invalid
        );
        assert_eq!(
            dev_config_validate_and_patch(
                &patched,
                Some(&serde_json::json!({ "fec_percentage": 999 }))
            )
            .unwrap_err()
            .code,
            McpErrorCode::Invalid
        );
        assert_eq!(
            dev_config_validate_and_patch(&patched, Some(&serde_json::json!({ "webhooks": "[]" })))
                .unwrap_err()
                .code,
            McpErrorCode::Invalid
        );
        assert_eq!(
            dev_config_validate_and_patch(
                &patched,
                Some(&serde_json::json!({ "steamgriddb_api_key": "secret" }))
            )
            .unwrap_err()
            .code,
            McpErrorCode::Invalid
        );

        // Switch profile between workstation and gaming.
        let (ws_cfg, ws_profile, ws_preset) =
            dev_config_switch_profile(&patched, Some("workstation")).unwrap();
        assert_eq!((ws_profile, ws_preset), ("workstation", "workstation"));
        assert_eq!(ws_cfg.get("stream_preset", ""), "workstation");

        let (gm_cfg, gm_profile, gm_preset) =
            dev_config_switch_profile(&ws_cfg, Some("gaming")).unwrap();
        assert_eq!((gm_profile, gm_preset), ("gaming", "balanced"));
        assert_eq!(gm_cfg.get("stream_preset", ""), "balanced");

        assert_eq!(
            dev_config_switch_profile(&gm_cfg, Some("turbo"))
                .unwrap_err()
                .code,
            McpErrorCode::Invalid
        );

        // Verify migration succeeds on clean config and reports migrated retired/renamed keys.
        let verified = dev_config_verify_migration(&gm_cfg).unwrap();
        assert_eq!(verified["valid"], serde_json::json!(true));
        assert_eq!(verified["roundtrip_ok"], serde_json::json!(true));
        assert!(verified["schema_version"].as_u64().unwrap() >= 1);

        let mut legacy = gm_cfg.clone();
        legacy
            .values
            .insert("capture".to_owned(), "wgcc".to_owned());
        legacy
            .values
            .insert("rtss_path".to_owned(), r"C:\RTSS".to_owned());
        let migrated = dev_config_verify_migration(&legacy).unwrap();
        assert_eq!(migrated["valid"], serde_json::json!(true));
        let fields = migrated["migrated_fields"].as_array().unwrap();
        assert!(
            fields
                .iter()
                .any(|v| v.as_str().is_some_and(|s| s.contains("capture"))),
            "expected retired capture migration in {fields:?}"
        );
        assert!(
            fields.iter().any(|v| v
                .as_str()
                .is_some_and(|s| s.contains("rtss_path -> rtss_install_path"))),
            "expected renamed rtss_path migration in {fields:?}"
        );
    }

    #[test]
    fn dev_fault_state_validates_bounds_and_surfaces_in_session_status_only_when_dev_enabled() {
        let mut faults = DevFaultState::default();
        assert_eq!(
            faults
                .set_bandwidth_cap_kbps(Some(8_000.0), Some(500), 1_000)
                .unwrap(),
            (8_000, Some(1_500))
        );
        let sample_snap = BitrateFaultSnapshot {
            bitrate_kbps: 20_000,
            applied_cap_kbps: 8_000,
            fec_split_launch: 20,
            fec_split_full: 0,
            client_bitrate_owned: false,
            client_bitrate_rev: 0,
            link_sent_live: true,
            congestion_active: true,
            congestion_pacing_bps: 0,
        };
        faults
            .saved_session_bitrates
            .insert("s1".to_owned(), sample_snap);

        assert!(
            faults
                .set_bandwidth_cap_kbps(Some(0.0), None, 1_000)
                .is_err()
        );
        assert!(
            faults
                .set_bandwidth_cap_kbps(Some(f64::NAN), None, 1_000)
                .is_err()
        );
        assert!(
            faults
                .set_bandwidth_cap_kbps(Some(5_000.0), Some(0), 1_000)
                .is_err()
        );

        // Before deadline: does not expire.
        assert!(faults.expire_if_due(1_499).is_none());
        assert_eq!(faults.bandwidth_cap_kbps, Some(8_000));

        let backend = FakeBackend::new();
        backend.state().dev_faults = Some(faults.to_json());

        // Non-dev dispatcher MUST NOT expose dev_faults in session_status JSON.
        let prod = HostMcpDispatcher::new(enabled_cfg(false, 10), backend.clone(), false);
        let status_line = serde_json::to_string(&status_req(1)).unwrap();
        let prod_json: serde_json::Value =
            serde_json::from_str(&prod.handle_json_line(&status_line, 10)).unwrap();
        assert!(prod_json["result"].get("dev_faults").is_none());

        // Dev dispatcher exposes dev_faults in session_status JSON and sweeps expired faults.
        let dev = HostMcpDispatcher::new(enabled_cfg(false, 10), backend.clone(), true);
        let dev_json: serde_json::Value =
            serde_json::from_str(&dev.handle_json_line(&status_line, 20)).unwrap();
        assert_eq!(
            dev_json["result"]["dev_faults"]["bandwidth_cap_kbps"],
            serde_json::json!(8000)
        );
        assert_eq!(
            dev_json["result"]["dev_faults"]["bandwidth_cap_expires_at_ms"],
            serde_json::json!(1500)
        );
        assert!(backend.state().fault_sweeps.contains(&20));

        // At deadline: expires and returns saved snapshots cleanly.
        let expired = faults
            .expire_if_due(1_500)
            .expect("must expire at deadline");
        assert_eq!(expired.get("s1"), Some(&sample_snap));
        assert_eq!(faults.bandwidth_cap_kbps, None);
        assert_eq!(faults.bandwidth_cap_expires_at_ms, None);

        // Clear all also returns saved snapshots and clears cap/expiry.
        faults
            .set_bandwidth_cap_kbps(Some(4_000.0), Some(1_000), 2_000)
            .unwrap();
        faults
            .saved_session_bitrates
            .insert("s1".to_owned(), sample_snap);
        let restored = faults.clear_all();
        assert_eq!(restored.get("s1"), Some(&sample_snap));
        assert_eq!(faults.bandwidth_cap_kbps, None);
        assert_eq!(faults.bandwidth_cap_expires_at_ms, None);
    }

    #[test]
    fn request_control_rejects_second_client_holding_spectator_or_pending_spectator() {
        let mut cfg = enabled_cfg(false, 50);
        cfg.prefer_spectator_virtual_display = true;
        let backend = FakeBackend::new();
        backend.state().spectator_supported = true;
        let disp = Arc::new(HostMcpDispatcher::new(cfg, backend.clone(), false));

        // Conn 1 acquires a spectator display while Idle (without holding control yet).
        let spec_resp = disp.handle_request_for_conn(Some(1), select_spectator_req(1), 10);
        assert!(spec_resp.ok);
        assert_eq!(
            disp.active_spectator_display_id().as_deref(),
            Some("mcp-spec-1")
        );

        // Conn 2 MUST NOT acquire control while Conn 1 owns the spectator display lease,
        // preventing split-brain control and ReleaseControl deadlock.
        let hijack =
            disp.handle_request_for_conn(Some(2), request_control_req(2, Some("hijack")), 15);
        assert!(!hijack.ok);
        assert_eq!(hijack.error.unwrap().code, McpErrorCode::Busy);

        // Conn 1 can still acquire and release control cleanly.
        let own_req =
            disp.handle_request_for_conn(Some(1), request_control_req(3, Some("legit")), 20);
        assert!(own_req.ok);
        let own_rel = disp.handle_request_for_conn(
            Some(1),
            agent_control_req(4, AgentControlAction::ReleaseControl, None),
            25,
        );
        assert!(own_rel.ok);
        assert_eq!(disp.active_spectator_display_id(), None);

        // Conn 2 MUST also be rejected with Busy while Conn 1 has an in-flight spectator acquire.
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        backend.state().on_request_spectator = Some(Box::new(move || {
            let _ = entered_tx.send(());
            let _ = resume_rx.recv_timeout(std::time::Duration::from_secs(5));
        }));

        let disp1 = Arc::clone(&disp);
        let t1 = std::thread::spawn(move || {
            disp1.handle_request_for_conn(Some(1), select_spectator_req(5), 30)
        });
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("conn 1 entered backend");

        let hijack_pending = disp.handle_request_for_conn(
            Some(2),
            request_control_req(6, Some("hijack-pending")),
            35,
        );
        assert!(!hijack_pending.ok);
        assert_eq!(hijack_pending.error.unwrap().code, McpErrorCode::Busy);

        let _ = resume_tx.send(());
        assert!(t1.join().unwrap().ok);
    }

    #[test]
    fn mouse_down_preempted_mid_injection_immediately_releases_button() {
        let cfg = enabled_cfg(false, 50);
        let backend = FakeBackend::new();
        let disp = Arc::new(HostMcpDispatcher::new(cfg, backend.clone(), false));

        assert!(
            disp.handle_request_for_conn(Some(1), request_control_req(1, None), 10)
                .ok
        );

        // Preempt via panic kill switch AFTER guard recorded Down and released its lock,
        // BEFORE inject_mouse(Down) finishes. The dispatcher must immediately send a
        // compensating release_held for the button once inject_mouse completes.
        let disp_kill = Arc::clone(&disp);
        backend.state().on_inject_mouse = Some(Box::new(move |_| {
            let _ = disp_kill.trigger_panic_kill_switch(15);
            Ok(())
        }));

        let resp = disp.handle_request_for_conn(
            Some(1),
            mouse_button_req(2, MouseActionKind::Down, 100.0, 100.0, MouseButton::Left),
            12,
        );
        assert!(!resp.ok);
        assert_eq!(resp.error.unwrap().code, McpErrorCode::KillSwitch);
        // First release_held came from trigger_panic_kill_switch (before inject_mouse finished),
        // second compensating release_held came after inject_mouse(Down) returned Ok.
        let releases = backend.state().released.clone();
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].buttons, vec![MouseButton::Left]);
        assert_eq!(releases[1].buttons, vec![MouseButton::Left]);
    }

    #[test]
    fn failed_mouse_up_preserves_held_button_for_watchdog_and_kill_switch() {
        let cfg = enabled_cfg(false, 50);
        let backend = FakeBackend::new();
        let disp = Arc::new(HostMcpDispatcher::new(cfg, backend.clone(), false));

        assert!(
            disp.handle_request_for_conn(Some(1), request_control_req(1, None), 10)
                .ok
        );

        // Press Left down successfully.
        assert!(
            disp.handle_request_for_conn(
                Some(1),
                mouse_button_req(2, MouseActionKind::Down, 100.0, 100.0, MouseButton::Left),
                15,
            )
            .ok
        );
        assert_eq!(disp.lock_guard().held_buttons_count(), 1);

        // Fail MouseActionKind::Up in backend: guard MUST keep Left tracked as held.
        backend.state().on_inject_mouse = Some(Box::new(|_| {
            Err(McpIpcError::new(
                McpErrorCode::Internal,
                "SendInput failed transiently",
            ))
        }));
        let failed_up = disp.handle_request_for_conn(
            Some(1),
            mouse_button_req(3, MouseActionKind::Up, 100.0, 100.0, MouseButton::Left),
            20,
        );
        assert!(!failed_up.ok);
        assert_eq!(disp.lock_guard().held_buttons_count(), 1);

        // Watchdog sweep now catches and releases the still-held button.
        let swept = disp.sweep_watchdog(10_000);
        assert_eq!(swept.buttons, vec![MouseButton::Left]);
        assert_eq!(disp.lock_guard().held_buttons_count(), 0);
    }

    #[test]
    fn failed_repeated_mouse_down_preserves_existing_held_button_for_cleanup() {
        let cfg = enabled_cfg(false, 50);
        let backend = FakeBackend::new();
        let disp = Arc::new(HostMcpDispatcher::new(cfg, backend.clone(), false));

        assert!(
            disp.handle_request_for_conn(Some(1), request_control_req(1, None), 10)
                .ok
        );

        let down_req =
            |id| mouse_button_req(id, MouseActionKind::Down, 100.0, 100.0, MouseButton::Left);

        // Initial Down succeeds -> Left is held.
        assert!(disp.handle_request_for_conn(Some(1), down_req(2), 20).ok);
        assert_eq!(disp.lock_guard().held_buttons_count(), 1);

        // Repeated Down fails in backend -> existing held Left button MUST be preserved.
        backend.state().on_inject_mouse = Some(Box::new(|_| {
            Err(McpIpcError::new(
                McpErrorCode::Internal,
                "transient SendInput failure on repeated down",
            ))
        }));
        let repeated = disp.handle_request_for_conn(Some(1), down_req(3), 30);
        assert!(!repeated.ok);
        assert_eq!(disp.lock_guard().held_buttons_count(), 1);

        // Disconnect releases the preserved held button.
        let released = disp.on_connection_disconnect(1, 40);
        assert_eq!(released.buttons, vec![MouseButton::Left]);
        assert_eq!(disp.lock_guard().held_buttons_count(), 0);
    }

    #[test]
    fn dev_config_patch_rejects_every_mcp_guard_setting() {
        let base = Config::default();

        // Collect every canonical mcp_* key from settings.toml.
        let mcp_keys: Vec<&str> = known_config_keys()
            .iter()
            .copied()
            .filter(|k| k.starts_with("mcp_"))
            .collect();
        assert!(
            mcp_keys.len() >= 6,
            "expected all canonical mcp_* settings in settings.toml, found {mcp_keys:?}"
        );
        for key in &mcp_keys {
            let patch = serde_json::json!({ (*key): false });
            let err = dev_config_validate_and_patch(&base, Some(&patch))
                .expect_err(&format!("dev_config patch must reject {key}"));
            assert_eq!(err.code, McpErrorCode::Invalid);
            assert!(
                err.message.contains("read-only") || err.message.contains("human-managed"),
                "error for {key} should explain human-managed read-only policy: {}",
                err.message
            );
        }

        // Also reject non-canonical / uppercase / alias mcp_* keys.
        for alias in [
            "mcp_enabled",
            "mcp_require_approval",
            "mcp_spectator_isolated",
            "mcp_human_cooldown_ms",
            "mcp_rate_limit_per_sec",
            "mcp_allow_dev",
            "MCP_COMPUTER_USE_ENABLED",
        ] {
            let patch = serde_json::json!({ alias: true });
            let err = dev_config_validate_and_patch(&base, Some(&patch))
                .expect_err(&format!("dev_config patch must reject {alias}"));
            assert_eq!(err.code, McpErrorCode::Invalid);
        }

        // Read-only inspection (sanitize_config_json / dev_config_diff) still works cleanly.
        let sanitized = sanitize_config_json(&base);
        assert!(sanitized.is_object());
    }

    #[test]
    fn request_control_and_approve_auto_acquire_spectator_and_fail_closed() {
        // 1. Direct activation (require_approval = false) auto-acquires spectator display.
        let backend = FakeBackend::new();
        let disp_unavail =
            HostMcpDispatcher::new(enabled_spectator_cfg(false, 20), backend.clone(), false);
        // Without virtual display support, RequestControl MUST fail closed and NOT activate.
        let fail_unavail = disp_unavail.handle_request_for_conn(
            Some(1),
            request_control_req(1, Some("auto-spectator")),
            10,
        );
        assert!(!fail_unavail.ok);
        assert_eq!(fail_unavail.error.unwrap().code, McpErrorCode::Unsupported);
        assert_eq!(disp_unavail.hud_snapshot(10).state, AgentState::Idle);
        assert!(disp_unavail.active_spectator_display_id().is_none());

        // With unverified spectator return, RequestControl MUST fail closed and release display.
        backend.state().spectator_supported = true;
        backend.state().spectator_return_unverified = true;
        let fail_unverified =
            disp_unavail.handle_request_for_conn(Some(1), request_control_req(2, None), 20);
        assert!(!fail_unverified.ok);
        assert_eq!(fail_unverified.error.unwrap().code, McpErrorCode::Internal);
        assert_eq!(disp_unavail.hud_snapshot(20).state, AgentState::Idle);
        assert_eq!(backend.state().spectator_released, vec!["mcp-spec-1"]);

        // With verified spectator support, RequestControl succeeds and acquires spectator automatically.
        backend.state().spectator_return_unverified = false;
        let ok_direct = disp_unavail.handle_request_for_conn(
            Some(1),
            request_control_req(3, Some("direct")),
            30,
        );
        assert!(ok_direct.ok);
        assert_eq!(disp_unavail.hud_snapshot(30).state, AgentState::Active);
        assert_eq!(
            disp_unavail.active_spectator_display_id().as_deref(),
            Some("mcp-spec-2")
        );

        // If isolation verification drops while Active, capture/mouse/keyboard MUST fail closed!
        backend.state().spectator_isolation_verified = Some(false);
        assert_eq!(
            disp_unavail
                .handle_request_for_conn(Some(1), type_req(4, "blocked"), 35)
                .error
                .unwrap()
                .code,
            McpErrorCode::Internal
        );
        assert_eq!(
            disp_unavail
                .handle_request_for_conn(Some(1), hotkey_req(5, &["Ctrl", "C"]), 36)
                .error
                .unwrap()
                .code,
            McpErrorCode::Internal
        );
        assert_eq!(
            disp_unavail
                .handle_request_for_conn(Some(1), mouse_scroll_req(6, 0, 1), 37)
                .error
                .unwrap()
                .code,
            McpErrorCode::Internal
        );
        assert!(backend.state().injected_text.is_empty());
        assert!(backend.state().injected_hotkeys.is_empty());
        assert!(backend.state().injected_mouse.is_empty());

        // 2. Post-approval activation (require_approval = true): RequestControl enters
        //    AwaitingApproval; approve_local auto-acquires spectator (failing closed if unavailable).
        let backend2 = FakeBackend::new();
        let disp_appr =
            HostMcpDispatcher::new(enabled_spectator_cfg(true, 20), backend2.clone(), false);
        let awaiting = disp_appr.handle_request_for_conn(
            Some(7),
            request_control_req(1, Some("needs-approval")),
            100,
        );
        assert!(awaiting.ok);
        assert_eq!(
            disp_appr.hud_snapshot(100).state,
            AgentState::AwaitingApproval
        );
        assert!(disp_appr.active_spectator_display_id().is_none());

        // Approve fails closed when virtual display driver is unavailable -> remains AwaitingApproval.
        let err_approve = disp_appr.approve_local(110).unwrap_err();
        assert_eq!(err_approve.code, McpErrorCode::Unsupported);
        assert_eq!(
            disp_appr.hud_snapshot(110).state,
            AgentState::AwaitingApproval
        );
        assert!(disp_appr.active_spectator_display_id().is_none());

        // Once virtual display driver is available, approve_local acquires spectator and activates!
        backend2.state().spectator_supported = true;
        assert_eq!(disp_appr.approve_local(120).unwrap(), AgentState::Active);
        assert_eq!(
            disp_appr.active_spectator_display_id().as_deref(),
            Some("mcp-spec-1")
        );

        // Live output rename propagates through active_spectator_display_id and SessionStatus.
        backend2.state().spectator_live_id = Some(r"\\.\DISPLAY11".to_owned());
        assert_eq!(
            disp_appr.active_spectator_display_id().as_deref(),
            Some(r"\\.\DISPLAY11")
        );
        let status = disp_appr.handle_request_for_conn(Some(7), status_req(2), 125);
        match status.result.unwrap() {
            McpResult::SessionStatus(s) => {
                assert!(s.geometry.spectator_isolated);
                assert_eq!(s.geometry.display_id.as_deref(), Some(r"\\.\DISPLAY11"));
            }
            other => panic!("unexpected result: {other:?}"),
        }

        // Disconnecting conn 7 releases both control and auto-acquired spectator display.
        let _ = disp_appr.on_connection_disconnect(7, 130);
        assert_eq!(disp_appr.hud_snapshot(130).state, AgentState::Idle);
        assert!(disp_appr.active_spectator_display_id().is_none());
        assert_eq!(backend2.state().spectator_released, vec!["mcp-spec-1"]);
    }

    #[test]
    fn dev_fault_inject_forwards_duration_ms_and_watchdog_sweeps_expired_faults() {
        let backend = FakeBackend::new();
        let disp = HostMcpDispatcher::new(enabled_cfg(false, 20), backend.clone(), true);

        let resp = disp.handle_request(
            req(
                1,
                McpProfile::Dev,
                McpOp::DevFaultInject {
                    kind: DevFaultKind::BandwidthCapKbps,
                    value: Some(4_000.0),
                    duration_ms: Some(1_500),
                },
            ),
            500,
        );
        assert!(resp.ok);
        assert_eq!(
            backend.state().faults,
            vec![(DevFaultKind::BandwidthCapKbps, Some(4_000.0), Some(1_500))]
        );

        let _ = disp.sweep_watchdog(2_000);
        assert!(backend.state().fault_sweeps.contains(&2_000));
    }

    #[test]
    fn physical_input_monitor_unhealthy_blocks_activation_revokes_active_and_recovers() {
        let backend = FakeBackend::new();
        backend.state().physical_input_monitor_healthy = false;
        let disp = HostMcpDispatcher::new(enabled_cfg(false, 20), backend.clone(), false);

        // 1. Direct RequestControl MUST fail closed when physical input monitor is unhealthy.
        let blocked =
            disp.handle_request_for_conn(Some(1), request_control_req(1, Some("no-monitor")), 10);
        assert!(!blocked.ok);
        assert_eq!(blocked.error.unwrap().code, McpErrorCode::Internal);
        assert_eq!(disp.hud_snapshot(10).state, AgentState::Idle);

        // 2. Once monitor recovers, activation succeeds and holds a mouse button.
        backend.state().physical_input_monitor_healthy = true;
        assert!(
            disp.handle_request_for_conn(Some(1), request_control_req(2, Some("recovered")), 20)
                .ok
        );
        assert_eq!(disp.hud_snapshot(20).state, AgentState::Active);
        assert!(
            disp.handle_request_for_conn(
                Some(1),
                mouse_button_req(3, MouseActionKind::Down, 10.0, 10.0, MouseButton::Left),
                21,
            )
            .ok
        );

        // 3. Losing monitor health while Active revokes control, releases held button,
        //    and bumps human_epoch so in-flight actions abort cleanly.
        let epoch_before = disp.human_epoch();
        backend.state().physical_input_monitor_healthy = false;
        let released = disp.on_physical_input_monitor_unhealthy(25);
        assert_eq!(released.buttons, vec![MouseButton::Left]);
        assert_eq!(disp.hud_snapshot(25).state, AgentState::Idle);
        assert!(disp.human_epoch() > epoch_before);

        // 4. Approval flow also fails closed if monitor dies while awaiting approval.
        let backend2 = FakeBackend::new();
        let disp2 = HostMcpDispatcher::new(enabled_cfg(true, 20), backend2.clone(), false);
        assert!(
            disp2
                .handle_request_for_conn(
                    Some(2),
                    request_control_req(1, Some("wait-approval")),
                    100
                )
                .ok
        );
        assert_eq!(disp2.hud_snapshot(100).state, AgentState::AwaitingApproval);
        backend2.state().physical_input_monitor_healthy = false;
        assert_eq!(
            disp2.approve_local(105).unwrap_err().code,
            McpErrorCode::Internal
        );
        assert_eq!(disp2.hud_snapshot(105).state, AgentState::AwaitingApproval);

        // Monitor recovers -> approve_local now activates cleanly.
        backend2.state().physical_input_monitor_healthy = true;
        assert_eq!(disp2.approve_local(110).unwrap(), AgentState::Active);
    }

    #[test]
    fn execution_guard_fails_closed_on_spectator_revocation_generation_change_and_human_preemption()
    {
        let backend = FakeBackend::new();
        backend.state().spectator_supported = true;
        let disp = Arc::new(HostMcpDispatcher::new(
            enabled_spectator_cfg(false, 50),
            backend.clone(),
            false,
        ));

        assert!(
            disp.handle_request_for_conn(Some(1), request_control_req(1, Some("guard-test")), 10)
                .ok
        );
        let initial_snap = backend.spectator_snapshot().unwrap();
        assert_eq!(initial_snap.lease_token, 1);
        assert_eq!(initial_snap.generation, 1);

        // 1. Revoking the spectator lease between dispatcher check and capture execution
        //    MUST fail closed (never falling back to physical desktop capture).
        let backend_rev = Arc::clone(&backend);
        backend.state().on_before_capture = Some(Box::new(move |guard| {
            let exp = guard
                .expected_spectator
                .expect("capture carries spectator expectation");
            assert_eq!(exp.lease_token, 1);
            assert_eq!(exp.generation, 1);
            backend_rev.state().active_spectator = None;
        }));
        let cap_err = disp.handle_request_for_conn(Some(1), raw_capture_req(2), 11);
        assert!(!cap_err.ok);
        assert_eq!(cap_err.error.unwrap().code, McpErrorCode::Internal);

        // Restore active snapshot for generation-mismatch test on mouse injection.
        backend.state().active_spectator = Some(initial_snap.clone());
        let backend_gen = Arc::clone(&backend);
        backend.state().on_before_mouse = Some(Box::new(move |guard| {
            assert_eq!(guard.expected_spectator.unwrap().generation, 1);
            backend_gen
                .state()
                .active_spectator
                .as_mut()
                .unwrap()
                .generation = 2;
        }));
        let mouse_err = disp.handle_request_for_conn(Some(1), mouse_move_req(3, 10.0, 10.0), 12);
        assert!(!mouse_err.ok);
        assert_eq!(mouse_err.error.unwrap().code, McpErrorCode::Internal);
        assert!(backend.state().injected_mouse.is_empty());

        // 2. Lease token replacement between dispatcher check and hotkey execution fails closed.
        let backend_tok = Arc::clone(&backend);
        backend.state().on_before_hotkey = Some(Box::new(move |guard| {
            assert_eq!(guard.expected_spectator.unwrap().lease_token, 1);
            backend_tok
                .state()
                .active_spectator
                .as_mut()
                .unwrap()
                .lease_token = 99;
        }));
        let hk_err = disp.handle_request_for_conn(Some(1), hotkey_req(4, &["Ctrl", "C"]), 13);
        assert!(!hk_err.ok);
        assert_eq!(hk_err.error.unwrap().code, McpErrorCode::Internal);
        assert!(backend.state().injected_hotkeys.is_empty());

        // 3. Human preemption between dispatcher authorization and text injection fails closed
        //    with Preempted and injects zero text.
        backend.state().active_spectator = Some(initial_snap);
        let disp_preempt = Arc::clone(&disp);
        backend.state().on_before_text = Some(Box::new(move |_guard| {
            let _ = disp_preempt.note_human_input(15);
        }));
        let text_err = disp.handle_request_for_conn(Some(1), type_req(5, "must-abort"), 14);
        assert!(!text_err.ok);
        assert_eq!(text_err.error.unwrap().code, McpErrorCode::Preempted);
        assert!(backend.state().injected_text.is_empty());
    }

    #[test]
    fn spectator_snapshot_keeps_display_id_and_verified_coherent_across_recovery_and_reuse() {
        let backend = FakeBackend::new();
        backend.state().spectator_supported = true;
        let disp = HostMcpDispatcher::new(enabled_spectator_cfg(false, 20), backend.clone(), false);

        // Acquire initial spectator display (`mcp-spec-1`).
        let first = disp.handle_request_for_conn(Some(1), select_spectator_req(1), 10);
        assert!(first.ok);
        match first.result.unwrap() {
            McpResult::AgentControl {
                spectator_display_id,
                ..
            } => assert_eq!(spectator_display_id.as_deref(), Some("mcp-spec-1")),
            other => panic!("unexpected result: {other:?}"),
        }

        // Simulate display topology recovery renaming the output to `\\.\DISPLAY12`
        // and bumping generation atomically on the backend.
        {
            let mut st = backend.state();
            let active = st.active_spectator.as_mut().unwrap();
            active.display_id = r"\\.\DISPLAY12".to_owned();
            active.generation += 1;
            active.isolated_verified = true;
        }

        // Calling SelectSpectatorDisplay again takes the reuse path and MUST return
        // the live post-recovery `\\.\DISPLAY12` (never the stale cached `mcp-spec-1`)
        // without allocating a second backend display.
        let reused = disp.handle_request_for_conn(Some(1), select_spectator_req(2), 11);
        assert!(reused.ok);
        assert_eq!(backend.state().spectator_acquired.len(), 1);
        match reused.result.unwrap() {
            McpResult::AgentControl {
                spectator_display_id,
                ..
            } => assert_eq!(spectator_display_id.as_deref(), Some(r"\\.\DISPLAY12")),
            other => panic!("unexpected result: {other:?}"),
        }

        // SessionStatus reports coherent `isolated_verified` + `\\.\DISPLAY12` from the same snapshot.
        let status = disp.handle_request_for_conn(Some(1), status_req(3), 12);
        match status.result.unwrap() {
            McpResult::SessionStatus(s) => {
                assert!(s.geometry.spectator_isolated);
                assert_eq!(s.geometry.display_id.as_deref(), Some(r"\\.\DISPLAY12"));
            }
            other => panic!("unexpected result: {other:?}"),
        }

        // RequestControl reuse path also returns the live post-recovery `\\.\DISPLAY12`.
        let ctrl = disp.handle_request_for_conn(Some(1), request_control_req(4, Some("reuse")), 13);
        assert!(ctrl.ok);
        assert_eq!(backend.state().spectator_acquired.len(), 1);
        match ctrl.result.unwrap() {
            McpResult::AgentControl {
                spectator_display_id,
                ..
            } => assert_eq!(spectator_display_id.as_deref(), Some(r"\\.\DISPLAY12")),
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn select_spectator_display_rejects_unverified_acquisition_and_releases_lease() {
        let backend = FakeBackend::new();
        backend.state().spectator_supported = true;
        // Case 1: info.isolated == true, but snapshot reports isolated_verified == false.
        backend.state().spectator_isolation_verified = Some(false);
        let disp = HostMcpDispatcher::new(enabled_spectator_cfg(false, 20), backend.clone(), false);

        let err1 = disp.handle_request_for_conn(Some(1), select_spectator_req(1), 10);
        assert!(!err1.ok);
        assert_eq!(err1.error.unwrap().code, McpErrorCode::Internal);
        assert!(disp.active_spectator_display_id().is_none());
        assert_eq!(
            backend.state().spectator_release_calls,
            vec![("mcp-spec-1".to_owned(), 1)]
        );
        assert!(backend.spectator_snapshot().is_none());

        // Case 2: info.isolated == false (spectator_return_unverified) also fails closed.
        {
            let mut st = backend.state();
            st.spectator_isolation_verified = None;
            st.spectator_return_unverified = true;
        }
        let err2 = disp.handle_request_for_conn(Some(1), select_spectator_req(2), 11);
        assert!(!err2.ok);
        assert_eq!(err2.error.unwrap().code, McpErrorCode::Internal);
        assert!(disp.active_spectator_display_id().is_none());
        assert_eq!(
            backend.state().spectator_release_calls,
            vec![("mcp-spec-1".to_owned(), 1), ("mcp-spec-2".to_owned(), 2)]
        );

        // Case 3: Pending attempt was cleaned up, so a subsequent verified acquisition succeeds.
        backend.state().spectator_return_unverified = false;
        let ok = disp.handle_request_for_conn(Some(1), select_spectator_req(3), 12);
        assert!(ok.ok);
        assert_eq!(
            disp.active_spectator_display_id().as_deref(),
            Some("mcp-spec-3")
        );
    }

    #[test]
    fn panic_kill_switch_preserves_successor_lease_acquired_after_local_reset() {
        let backend = FakeBackend::new();
        backend.state().spectator_supported = true;
        backend.state().reuse_single_backend_display = true;
        let disp = Arc::new(HostMcpDispatcher::new(
            enabled_spectator_cfg(false, 20),
            backend.clone(),
            false,
        ));

        // Predecessor session acquires control + spectator lease token 1.
        let r1 =
            disp.handle_request_for_conn(Some(1), request_control_req(1, Some("predecessor")), 10);
        assert!(r1.ok);
        assert_eq!(backend.spectator_snapshot().unwrap().lease_token, 1);

        // Simulate a concurrent local reset + successor acquisition arriving right
        // after tracked-lease release (token 1) and BEFORE `on_panic_kill_switch()`.
        let disp_hook = Arc::clone(&disp);
        backend.state().on_release_spectator = Some(Box::new(move || {
            disp_hook.reset_kill_local();
            let r2 = disp_hook.handle_request_for_conn(Some(2), select_spectator_req(2), 20);
            assert!(
                r2.ok,
                "successor acquisition after local reset must succeed"
            );
        }));

        let _ = disp.trigger_panic_kill_switch(15);

        // Only token 1 was released; on_panic_kill_switch ran; successor token 2 survived untouched.
        assert_eq!(backend.state().panic_calls, 1);
        assert_eq!(
            backend.state().spectator_release_calls,
            vec![(r"\\.\DISPLAY9".to_owned(), 1)]
        );
        let active = backend
            .spectator_snapshot()
            .expect("successor lease token 2 must survive older panic hook");
        assert_eq!(active.lease_token, 2);
        assert!(active.isolated_verified);
        assert_eq!(
            disp.active_spectator_display_id().as_deref(),
            Some(r"\\.\DISPLAY9")
        );
    }

    #[test]
    fn approve_binds_to_monotonic_pending_request_id_and_rejects_stale_or_missing_ids() {
        let backend = FakeBackend::new();
        let disp = HostMcpDispatcher::new(enabled_cfg(true, 10), backend.clone(), false);

        // Idle: no pending_request_id, approving with any ID returns Conflict.
        assert_eq!(disp.effective_session_status(10).pending_request_id, None);
        assert!(matches!(
            disp.approve_local_for_request("", 10),
            Err(AgentActionError::Conflict(_))
        ));
        assert!(matches!(
            disp.approve_local_for_request("req-1", 10),
            Err(AgentActionError::Conflict(_))
        ));

        // Requester A requests control -> gets unique opaque monotonic ID.
        let ra =
            disp.handle_request_for_conn(Some(1), request_control_req(1, Some("requester A")), 20);
        assert!(ra.ok);
        let status_a = disp.effective_session_status(20);
        assert_eq!(status_a.hud.state, AgentState::AwaitingApproval);
        let req_a = status_a
            .pending_request_id
            .expect("pending_request_id present while awaiting approval");
        assert!(req_a.starts_with("req-") && req_a.ends_with("-1") && req_a.len() > 8);

        // Missing or blank request_id returns Conflict and leaves A unapproved.
        assert!(matches!(
            disp.apply_native_agent_action(WorkstationAgentAction::Approve, None, 21),
            Err(AgentActionError::Conflict(_))
        ));
        assert!(matches!(
            disp.apply_native_agent_action(WorkstationAgentAction::Approve, Some("   "), 22),
            Err(AgentActionError::Conflict(_))
        ));
        assert_eq!(disp.hud_snapshot(22).state, AgentState::AwaitingApproval);

        // Requester A disconnects -> pending_request_id cleared.
        disp.on_connection_disconnect(1, 25);
        assert_eq!(disp.effective_session_status(25).pending_request_id, None);

        // Requester B requests control -> gets fresh monotonic ID (never reuses requester A's ID).
        let rb =
            disp.handle_request_for_conn(Some(2), request_control_req(2, Some("requester B")), 30);
        assert!(rb.ok);
        let status_b = disp.effective_session_status(30);
        assert_eq!(status_b.hud.state, AgentState::AwaitingApproval);
        let req_b = status_b
            .pending_request_id
            .expect("requester B must get a fresh pending_request_id");
        assert!(req_b.starts_with("req-") && req_b.ends_with("-2"));
        assert_ne!(req_a, req_b);

        // Stale approval carrying requester A's ID MUST be rejected with Conflict and leave B unapproved!
        let stale_err = disp
            .apply_native_agent_action(WorkstationAgentAction::Approve, Some(&req_a), 31)
            .unwrap_err();
        assert!(matches!(stale_err, AgentActionError::Conflict(_)));
        assert_eq!(disp.hud_snapshot(31).state, AgentState::AwaitingApproval);
        assert_eq!(
            disp.effective_session_status(31)
                .pending_request_id
                .as_deref(),
            Some(req_b.as_str())
        );

        // Matching approval carrying requester B's ID succeeds and clears pending_request_id!
        let approved = disp
            .apply_native_agent_action(WorkstationAgentAction::Approve, Some(&req_b), 32)
            .expect("matching request_id must approve requester B");
        assert_eq!(approved.hud.state, AgentState::Active);
        assert_eq!(approved.pending_request_id, None);

        // Replaying requester B's ID once already active returns Conflict.
        assert!(matches!(
            disp.apply_native_agent_action(WorkstationAgentAction::Approve, Some(&req_b), 33),
            Err(AgentActionError::Conflict(_))
        ));

        // Even if requester B disconnects and reconnects on the SAME conn_id, ID is monotonic.
        disp.on_connection_disconnect(2, 35);
        let rb2 = disp.handle_request_for_conn(
            Some(2),
            request_control_req(3, Some("requester B retry")),
            40,
        );
        assert!(rb2.ok);
        let req_b2 = disp
            .effective_session_status(40)
            .pending_request_id
            .expect("retry requester B must get a fresh pending_request_id");
        assert!(req_b2.starts_with("req-") && req_b2.ends_with("-3"));
        assert_ne!(req_b2, req_a);
        assert_ne!(req_b2, req_b);
    }

    #[test]
    fn recreated_dispatcher_generates_distinct_request_ids_and_rejects_previous_instance_approval()
    {
        let backend_1 = FakeBackend::new();
        let disp_1 = HostMcpDispatcher::new(enabled_cfg(true, 10), backend_1, false);
        assert!(
            disp_1
                .handle_request_for_conn(
                    Some(1),
                    request_control_req(1, Some("before host restart")),
                    10,
                )
                .ok
        );
        let id_1 = disp_1
            .pending_request_id(10)
            .expect("dispatcher 1 pending_request_id");
        assert!(id_1.starts_with("req-") && id_1.ends_with("-1"));

        // Simulate host restart / recreated HostMcpDispatcher: its first request MUST NOT
        // collide with id_1, and a stale approval carrying id_1 MUST be rejected with Conflict.
        let backend_2 = FakeBackend::new();
        let disp_2 = HostMcpDispatcher::new(enabled_cfg(true, 10), backend_2, false);
        assert!(
            disp_2
                .handle_request_for_conn(
                    Some(1),
                    request_control_req(1, Some("after host restart")),
                    20,
                )
                .ok
        );
        let id_2 = disp_2
            .pending_request_id(20)
            .expect("dispatcher 2 pending_request_id");
        assert!(id_2.starts_with("req-") && id_2.ends_with("-1"));
        assert_ne!(
            id_1, id_2,
            "recreated dispatcher must use a distinct per-instance request ID prefix"
        );

        assert!(matches!(
            disp_2.approve_local_for_request(&id_1, 21),
            Err(AgentActionError::Conflict(_))
        ));
        assert!(matches!(
            disp_2.apply_native_agent_action(WorkstationAgentAction::Approve, Some(&id_1), 22),
            Err(AgentActionError::Conflict(_))
        ));
        assert_eq!(disp_2.hud_snapshot(22).state, AgentState::AwaitingApproval);
        assert_eq!(
            disp_2.pending_request_id(22).as_deref(),
            Some(id_2.as_str())
        );

        let state = disp_2
            .approve_local_for_request(&id_2, 23)
            .expect("matching request_id on dispatcher 2 must succeed");
        assert_eq!(state, AgentState::Active);
        assert_eq!(disp_2.pending_request_id(23), None);
    }

    #[test]
    fn approve_rolls_back_spectator_when_requester_replaced_mid_acquisition() {
        let backend = FakeBackend::new();
        backend.state().spectator_supported = true;
        let disp = Arc::new(HostMcpDispatcher::new(
            enabled_spectator_cfg(true, 10),
            backend.clone(),
            false,
        ));

        // Requester A requests control (conn 1) -> gets opaque pending_request_id.
        assert!(
            disp.handle_request_for_conn(Some(1), request_control_req(1, Some("A")), 10)
                .ok
        );
        let req_a = disp
            .pending_request_id(10)
            .expect("requester A pending_request_id");
        assert!(req_a.starts_with("req-"));

        // While Approve(req_a) is acquiring the spectator virtual display outside locks,
        // requester A disconnects and requester B requests control (getting a new ID).
        let disp_hook = Arc::clone(&disp);
        backend.state().on_request_spectator = Some(Box::new(move || {
            disp_hook.on_connection_disconnect(1, 15);
            let rb =
                disp_hook.handle_request_for_conn(Some(2), request_control_req(2, Some("B")), 16);
            assert!(rb.ok);
        }));

        let err = disp.approve_local_for_request(&req_a, 20).unwrap_err();
        assert!(matches!(err, AgentActionError::Conflict(_)));
        assert_eq!(disp.hud_snapshot(20).state, AgentState::AwaitingApproval);
        let req_b = disp
            .pending_request_id(20)
            .expect("requester B pending_request_id");
        assert!(req_b.starts_with("req-"));
        assert_ne!(req_a, req_b);
        assert!(disp.active_spectator_display_id().is_none());
        assert_eq!(backend.state().spectator_released.len(), 1);
    }

    #[test]
    fn native_agent_actions_return_disabled_without_panic_when_disabled_while_local_panic_still_works()
     {
        let backend = FakeBackend::new();
        let disp = HostMcpDispatcher::new(AgentGuardConfig::default(), backend.clone(), true);
        assert!(!disp.is_agent_control_enabled());

        // Every native action (including Takeover!) MUST return Disabled without invoking
        // on_panic_kill_switch or mutating guard state away from Disabled.
        for (action, req_id) in [
            (WorkstationAgentAction::Takeover, None),
            (WorkstationAgentAction::Approve, Some("req-1")),
            (WorkstationAgentAction::Approve, None),
            (WorkstationAgentAction::Deny, None),
            (WorkstationAgentAction::Pause, None),
            (WorkstationAgentAction::Reset, None),
        ] {
            let err = disp
                .apply_native_agent_action(action, req_id, 100)
                .expect_err("disabled agent control must refuse native mutation");
            assert_eq!(err, AgentActionError::Disabled, "{action:?}");
        }
        assert_eq!(
            backend.state().panic_calls,
            0,
            "disabled native Takeover must NEVER invoke on_panic_kill_switch"
        );
        assert_eq!(disp.hud_snapshot(100).state, AgentState::Disabled);

        // Live disable after being enabled must also block Takeover without calling panic hook.
        disp.update_config(enabled_cfg(true, 10));
        assert!(disp.is_agent_control_enabled());
        disp.update_config(AgentGuardConfig::default());
        assert!(!disp.is_agent_control_enabled());
        assert_eq!(
            disp.apply_native_agent_action(WorkstationAgentAction::Takeover, None, 110),
            Err(AgentActionError::Disabled)
        );
        assert_eq!(backend.state().panic_calls, 0);

        // Independent local emergency kill switch (Ctrl+Alt+Esc / host console) STILL works!
        let _ = disp.trigger_panic_kill_switch(120);
        assert_eq!(backend.state().panic_calls, 1);
    }
}
