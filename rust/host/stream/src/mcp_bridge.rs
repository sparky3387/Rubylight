//! Host stream runtime wiring for the portable MCP bridge core.
//!
//! Connects [`butterpollo_session::mcp_bridge::HostMcpDispatcher`] to the live
//! [`Host`] session registry, lock-free [`butterpollo_session::session::Stats::mcp_snapshot`],
//! opt-in [`crate::logging`] developer log ring, [`WorkstationRuntime::interrupt`]
//! panic kill-switch hook, direct Windows GDI screen capture, Win32 `SendInput`
//! mouse/text/hotkey injection, Windows clipboard, held-input release, isolated
//! spectator virtual display leases, live `--dev` configuration/fault diagnostics,
//! and the local Windows named-pipe / Unix socket IPC server.
//!
//! This module lives outside `stream/**` and never reads raw `Config` fields on
//! the media hot path. The bridge stays disabled by default until explicitly
//! opted in via CLI flags or host configuration.

use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex, OnceLock, RwLock, Weak,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use butterpollo_config::config::Config;
use butterpollo_session::mcp_bridge::{
    BitrateFaultSnapshot, DesktopRect, DevFaultState, ExecutionGuard, HostMcpBackend,
    HostMcpDispatcher, SpectatorDisplayLeaseInfo, SpectatorMonitorIdentity, SpectatorSnapshot,
    TextKeyEvent, build_text_events, chunk_text_events, dev_config_diff, dev_config_switch_profile,
    dev_config_validate_and_patch, dev_config_verify_migration, display_geometry_from_metrics,
    sanitize_config_json, unix_time_ms, vk_from_key_name,
};
use rubylight_native_api::mcp_ipc::{
    AgentGuardConfig, AgentHudSnapshot, AgentState, BridgeInfo, DevConfigAction, DevFaultKind,
    DevLogEntry, DisplayGeometry, HeldRelease, McpErrorCode, McpIpcError, McpTarget,
    MouseActionReq, TelemetrySnapshot, WatchdogReport, default_host_endpoint,
};

use crate::logging;
use crate::state::Host;

type ActiveBridgeEntry = (Weak<Host>, Arc<StreamMcpBridge>);

fn bridge_registry() -> &'static RwLock<Vec<ActiveBridgeEntry>> {
    static REGISTRY: OnceLock<RwLock<Vec<ActiveBridgeEntry>>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(Vec::new()))
}

/// Registers the active [`StreamMcpBridge`] for `host` so web and lifecycle
/// modules can read HUD snapshots and invoke safety controls without holding
/// extra fields on [`Host`].
pub fn install_bridge(host: &Arc<Host>, bridge: Arc<StreamMcpBridge>) {
    let mut reg = bridge_registry()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reg.retain(|(weak, _)| weak.strong_count() > 0 && !weak.ptr_eq(&Arc::downgrade(host)));
    reg.push((Arc::downgrade(host), bridge));
}

/// Returns the active [`StreamMcpBridge`] registered for `host`, if any.
pub fn active_bridge(host: &Arc<Host>) -> Option<Arc<StreamMcpBridge>> {
    let target = Arc::downgrade(host);
    let reg = bridge_registry()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reg.iter()
        .find(|(weak, _)| weak.ptr_eq(&target))
        .map(|(_, bridge)| Arc::clone(bridge))
}

/// Unregisters and returns the active [`StreamMcpBridge`] for `host`, if any.
pub fn remove_bridge(host: &Arc<Host>) -> Option<Arc<StreamMcpBridge>> {
    let target = Arc::downgrade(host);
    let mut reg = bridge_registry()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reg.retain(|(weak, _)| weak.strong_count() > 0);
    let pos = reg.iter().position(|(weak, _)| weak.ptr_eq(&target))?;
    Some(reg.swap_remove(pos).1)
}

/// Win32 `RegisterHotKey` modifier flags (portable numeric values so parsing is
/// tested identically on Linux and Windows).
pub const HOTKEY_MOD_ALT: u32 = 0x0001;
pub const HOTKEY_MOD_CONTROL: u32 = 0x0002;
pub const HOTKEY_MOD_SHIFT: u32 = 0x0004;
pub const HOTKEY_MOD_WIN: u32 = 0x0008;
pub const HOTKEY_MOD_NOREPEAT: u32 = 0x4000;

/// Parsed Win32 global hotkey modifiers and virtual-key code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub modifiers: u32,
    pub vk: u32,
}

/// Parses a configured global panic shortcut (e.g. `Ctrl+Alt+Esc`) into Win32
/// `RegisterHotKey` modifiers + virtual key. Requires at least one modifier, no
/// duplicate modifiers, and exactly one non-modifier trigger key.
pub fn parse_panic_hotkey(spec: &str) -> Option<ParsedHotkey> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut modifiers = 0u32;
    let mut vk: Option<u32> = None;
    for raw in trimmed.split('+') {
        let token = raw.trim();
        if token.is_empty() {
            return None;
        }
        let lower = token.to_ascii_lowercase();
        let mod_bit = match lower.as_str() {
            "ctrl" | "control" => Some(HOTKEY_MOD_CONTROL),
            "alt" | "menu" => Some(HOTKEY_MOD_ALT),
            "shift" => Some(HOTKEY_MOD_SHIFT),
            "win" | "super" | "meta" => Some(HOTKEY_MOD_WIN),
            _ => None,
        };
        if let Some(bit) = mod_bit {
            if modifiers & bit != 0 {
                return None;
            }
            modifiers |= bit;
            continue;
        }
        if matches!(
            lower.as_str(),
            "lctrl"
                | "lcontrol"
                | "rctrl"
                | "rcontrol"
                | "lshift"
                | "rshift"
                | "lalt"
                | "lmenu"
                | "ralt"
                | "rmenu"
                | "lwin"
                | "rwin"
        ) {
            return None;
        }
        if vk.is_some() {
            return None;
        }
        vk = Some(u32::from(vk_from_key_name(&lower)?));
    }
    if modifiers == 0 {
        return None;
    }
    Some(ParsedHotkey {
        modifiers: modifiers | HOTKEY_MOD_NOREPEAT,
        vk: vk?,
    })
}

type SpectatorRecoverySlot = Arc<
    Mutex<
        Option<(
            Weak<butterpollo_win_display::display_arrangement::Lease>,
            Weak<butterpollo_win_display::display::Retained>,
        )>,
    >,
>;

enum SpectatorArrangementLease {
    Live(Arc<butterpollo_win_display::display_arrangement::Lease>),
    #[cfg(test)]
    Test(butterpollo_media_policy::display_policy::Arrangement),
}

impl SpectatorArrangementLease {
    fn is_isolated(&self) -> bool {
        match self {
            Self::Live(lease) => {
                lease.arrangement()
                    == butterpollo_media_policy::display_policy::Arrangement::Isolated
            }
            #[cfg(test)]
            Self::Test(arrangement) => {
                *arrangement == butterpollo_media_policy::display_policy::Arrangement::Isolated
            }
        }
    }
}

/// Marker written to Win32 `SendInput` `dwExtraInfo` (32-bit safe so it
/// survives truncation into `RAWMOUSE::ulExtraInformation` and
/// `RAWKEYBOARD::ExtraInformation`).
pub const AGENT_SENDINPUT_EXTRA_INFO: usize = 0x524C_4D43;

/// Win32 `RI_KEY_TERMSRV_SET_LED` / `RI_KEY_TERMSRV_SHADOW` bits (non-physical sync flags).
const RAW_KEY_SYNTHETIC_FLAGS_MASK: u16 = 0x0008 | 0x0010;

/// Portable summary of a Win32 `WM_INPUT` raw-input packet used to decide
/// whether real physical human input arrived and must preempt the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawInputEvent {
    Mouse {
        has_device: bool,
        button_flags: u16,
        last_x: i32,
        last_y: i32,
        extra_info: u32,
    },
    Keyboard {
        has_device: bool,
        vkey: u16,
        flags: u16,
        extra_info: u32,
    },
    Other,
}

/// Returns `true` iff `event` represents real physical human input that must
/// preempt an active or held-input agent session.
///
/// Rejects synthetic `SendInput` packets (`has_device == false`, i.e. `hDevice == NULL`),
/// packets carrying [`AGENT_SENDINPUT_EXTRA_INFO`], zero-delta mouse no-op packets,
/// empty/overrun keyboard packets (`vkey == 0 || vkey == 0xFF`), and terminal-services
/// LED/shadow sync packets.
pub fn is_physical_human_raw_input(event: RawInputEvent) -> bool {
    let agent_tag = AGENT_SENDINPUT_EXTRA_INFO as u32;
    match event {
        RawInputEvent::Mouse {
            has_device,
            button_flags,
            last_x,
            last_y,
            extra_info,
        } => {
            if !has_device || extra_info == agent_tag {
                return false;
            }
            button_flags != 0 || last_x != 0 || last_y != 0
        }
        RawInputEvent::Keyboard {
            has_device,
            vkey,
            flags,
            extra_info,
        } => {
            if !has_device
                || extra_info == agent_tag
                || vkey == 0
                || vkey == 0xFF
                || (flags & RAW_KEY_SYNTHETIC_FLAGS_MASK) != 0
            {
                return false;
            }
            true
        }
        RawInputEvent::Other => false,
    }
}

/// Returns `true` iff virtual-desktop pixel `(x, y)` lies strictly inside `rect`.
pub fn point_in_desktop_rect(x: i32, y: i32, rect: DesktopRect) -> bool {
    let px = i64::from(x);
    let py = i64::from(y);
    px >= i64::from(rect.left)
        && px < rect.right()
        && py >= i64::from(rect.top)
        && py < rect.bottom()
}

/// Validates that keyboard injection is confined to the verified isolated
/// spectator monitor by confirming that the foreground window is non-null and
/// its `HMONITOR` matches the spectator display's `HMONITOR` (fail closed).
pub fn check_spectator_foreground_monitor(
    spectator_id: &str,
    spectator_hmonitor: Option<usize>,
    fg_hwnd: Option<usize>,
    fg_hmonitor: Option<usize>,
) -> Result<(), McpIpcError> {
    let Some(expected_mon) = spectator_hmonitor.filter(|&h| h != 0) else {
        return Err(McpIpcError::new(
            McpErrorCode::Internal,
            format!(
                "cannot resolve HMONITOR for isolated spectator display {spectator_id}; refusing keyboard injection"
            ),
        ));
    };
    let Some(_) = fg_hwnd.filter(|&h| h != 0) else {
        return Err(McpIpcError::new(
            McpErrorCode::Invalid,
            format!(
                "cannot inject keyboard input: no foreground window is focused on isolated spectator display {spectator_id} (click inside the spectator display first to focus a window there)"
            ),
        ));
    };
    let Some(actual_mon) = fg_hmonitor.filter(|&h| h != 0) else {
        return Err(McpIpcError::new(
            McpErrorCode::Invalid,
            format!(
                "refusing keyboard input: focused window's monitor could not be verified on isolated spectator display {spectator_id} (click inside the spectator display first to focus a window there)"
            ),
        ));
    };
    if actual_mon != expected_mon {
        return Err(McpIpcError::new(
            McpErrorCode::Invalid,
            format!(
                "refusing keyboard input: foreground window is outside isolated spectator display {spectator_id} (click inside the spectator display first to focus a window there)"
            ),
        ));
    }
    Ok(())
}

/// Validates that a coordinate-free scroll action (`x == None && y == None`)
/// does not scroll on a physical monitor while spectator isolation is active.
pub fn check_spectator_scroll_cursor(
    spectator_id: &str,
    monitor: DesktopRect,
    cursor: Option<(i32, i32)>,
) -> Result<(), McpIpcError> {
    let Some((cx, cy)) = cursor else {
        return Err(McpIpcError::new(
            McpErrorCode::Invalid,
            format!(
                "refusing coordinate-free scroll: cannot verify pointer position inside isolated spectator display {spectator_id}; pass explicit (x, y) coordinates inside the spectator display"
            ),
        ));
    };
    if !point_in_desktop_rect(cx, cy, monitor) {
        return Err(McpIpcError::new(
            McpErrorCode::Invalid,
            format!(
                "refusing coordinate-free scroll: pointer ({cx}, {cy}) is outside isolated spectator display {spectator_id}; pass explicit (x, y) coordinates inside the spectator display"
            ),
        ));
    }
    Ok(())
}

const TEXT_INPUT_CHUNK_SIZE: usize = 64;

/// Runs UTF-16/virtual-key text injection chunk by chunk, re-running
/// `pre_chunk_check` (spectator lease token/generation, foreground monitor, and
/// human preemption epoch) before EVERY chunk so mid-text preemption or
/// focus/lease loss fails closed before injecting further input.
fn send_text_guarded_chunks(
    text: &str,
    max_chunk: usize,
    mut pre_chunk_check: impl FnMut() -> Result<(), McpIpcError>,
    mut emit_chunk: impl FnMut(&[TextKeyEvent]) -> Result<(), McpIpcError>,
) -> Result<(), McpIpcError> {
    let events = build_text_events(text)?;
    for chunk in chunk_text_events(&events, max_chunk) {
        pre_chunk_check()?;
        emit_chunk(chunk)?;
    }
    Ok(())
}

/// Independent retry decision for the Windows Raw Input subscription and
/// global panic hotkey so failure of either subsystem never suppresses retries
/// of the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WatcherSyncPlan {
    retry_raw_input: bool,
    retry_hotkey: bool,
}

fn plan_watcher_sync(
    enabled: bool,
    desired_hotkey_spec: Option<&str>,
    current_hotkey_spec: Option<&str>,
    hotkey_alive: bool,
    raw_input_alive: bool,
) -> WatcherSyncPlan {
    if !enabled {
        return WatcherSyncPlan {
            retry_raw_input: false,
            retry_hotkey: false,
        };
    }
    let retry_raw_input = !raw_input_alive;
    let retry_hotkey = desired_hotkey_spec.is_some()
        && (!hotkey_alive || current_hotkey_spec != desired_hotkey_spec);
    WatcherSyncPlan {
        retry_raw_input,
        retry_hotkey,
    }
}

/// Tracks whether the host's physical-input preemption monitor (Windows shared
/// Raw Input subscription) is enforced and currently healthy.
struct PhysicalInputMonitorTracker {
    enforced: AtomicBool,
    healthy: AtomicBool,
    live_flags: Mutex<Option<(Arc<AtomicBool>, Arc<AtomicBool>)>>,
}

impl PhysicalInputMonitorTracker {
    fn new() -> Self {
        Self {
            enforced: AtomicBool::new(false),
            healthy: AtomicBool::new(true),
            live_flags: Mutex::new(None),
        }
    }

    fn set_enforced(&self, enforced: bool) {
        self.enforced.store(enforced, Ordering::Release);
        if enforced {
            self.healthy.store(false, Ordering::Release);
        }
    }

    #[cfg(windows)]
    fn attach_subscription(
        &self,
        health_flag: Arc<AtomicBool>,
        alive_flag: Arc<AtomicBool>,
        healthy: bool,
    ) {
        *self
            .live_flags
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((health_flag, alive_flag));
        self.healthy.store(healthy, Ordering::Release);
    }

    fn detach_unhealthy(&self) {
        *self
            .live_flags
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.healthy.store(false, Ordering::Release);
    }

    #[cfg(test)]
    fn set_test_state(&self, enforced: bool, healthy: bool) {
        *self
            .live_flags
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.enforced.store(enforced, Ordering::Release);
        self.healthy.store(healthy, Ordering::Release);
    }

    fn is_healthy(&self) -> bool {
        if !self.enforced.load(Ordering::Acquire) {
            return true;
        }
        let guard = self
            .live_flags
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.as_ref() {
            Some((health, alive)) => {
                alive.load(Ordering::Acquire) && health.load(Ordering::Acquire)
            }
            None => self.healthy.load(Ordering::Acquire),
        }
    }
}

/// Tracks whether the global panic shortcut worker is registered and alive,
/// checking the live [`windows_hotkey::PanicHotkeyHandle`] atomic flag directly
/// so an unexpected hotkey worker exit triggers watchdog retries immediately
/// even while Raw Input remains healthy.
struct HotkeyLivenessTracker {
    registered: AtomicBool,
    live_alive: Mutex<Option<Arc<AtomicBool>>>,
}

impl HotkeyLivenessTracker {
    fn new() -> Self {
        Self {
            registered: AtomicBool::new(false),
            live_alive: Mutex::new(None),
        }
    }

    #[cfg(any(windows, test))]
    fn attach(&self, alive: Arc<AtomicBool>) {
        let is_alive = alive.load(Ordering::Acquire);
        *self
            .live_alive
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(alive);
        self.registered.store(is_alive, Ordering::Release);
    }

    fn clear(&self) {
        *self
            .live_alive
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.registered.store(false, Ordering::Release);
    }

    #[cfg(any(test, feature = "test-support"))]
    fn set_registered_for_test(&self, registered: bool) {
        *self
            .live_alive
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.registered.store(registered, Ordering::Release);
    }

    fn is_registered(&self) -> bool {
        if !self.registered.load(Ordering::Acquire) {
            return false;
        }
        let guard = self
            .live_alive
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.as_ref() {
            Some(alive) => alive.load(Ordering::Acquire),
            None => true,
        }
    }
}

/// Live DisplayConfig monitor descriptor evaluated by
/// [`extract_spectator_identity`] and [`match_spectator_monitor`].
#[derive(Clone, Debug, PartialEq, Eq)]
struct LiveMonitorCandidate {
    display_name: String,
    device_id: String,
    monitor_device_path: String,
    adapter_luid: (u32, i32),
    target_id: u32,
    is_rubylight: bool,
    is_known_physical: bool,
    /// Driver-backed ownership verified via `Retained::owns_monitor`
    /// (delegating to `VirtualDisplay::owns_monitor` for this retained lease).
    driver_owned: bool,
    rect: Option<DesktopRect>,
    dpi_scale_pct: u32,
}

#[cfg(windows)]
fn live_monitor_candidates(
    monitors: &[butterpollo_win_display::display::Monitor],
    retained: &butterpollo_win_display::display::Retained,
) -> Vec<LiveMonitorCandidate> {
    butterpollo_win_display::display::placed(monitors)
        .into_iter()
        .map(|p| {
            let (rect, dpi_scale_pct) = match p.geometry {
                Some(g) if g.width > 0 && g.height > 0 => (
                    Some(DesktopRect {
                        left: g.x,
                        top: g.y,
                        width: g.width,
                        height: g.height,
                    }),
                    g.scale.unwrap_or(100),
                ),
                _ => (None, 100),
            };
            LiveMonitorCandidate {
                display_name: p.monitor.display_name.clone(),
                device_id: p.monitor.device_id.clone(),
                monitor_device_path: p.monitor.monitor_device_path.clone(),
                adapter_luid: (p.monitor.adapter.LowPart, p.monitor.adapter.HighPart),
                target_id: p.monitor.target,
                is_rubylight: p.monitor.is_rubylight(),
                is_known_physical: p.monitor.is_known_physical(),
                driver_owned: retained.owns_monitor(p.monitor),
                rect,
                dpi_scale_pct,
            }
        })
        .collect()
}

/// Captures the unique stable DisplayConfig hardware/driver identity for the
/// owned Rubylight virtual display at `display_id`. Rejects physical,
/// non-driver-owned (including unrelated Rubylight virtual displays reassigned
/// the same OS display name), missing, incomplete, or ambiguous monitor entries.
fn extract_spectator_identity(
    candidates: &[LiveMonitorCandidate],
    display_id: &str,
    retained_generation: u64,
) -> Option<SpectatorMonitorIdentity> {
    if display_id.trim().is_empty() {
        return None;
    }
    let mut matches = candidates
        .iter()
        .filter(|m| m.display_name.eq_ignore_ascii_case(display_id));
    let m = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    if !m.driver_owned
        || !m.is_rubylight
        || m.is_known_physical
        || m.device_id.trim().is_empty()
        || m.monitor_device_path.trim().is_empty()
    {
        return None;
    }
    if candidates.iter().filter(|other| other.driver_owned).count() != 1 {
        return None;
    }
    let dup_identity = candidates
        .iter()
        .filter(|other| {
            other
                .monitor_device_path
                .eq_ignore_ascii_case(&m.monitor_device_path)
                || (other.adapter_luid == m.adapter_luid && other.target_id == m.target_id)
        })
        .count()
        != 1;
    if dup_identity {
        return None;
    }
    Some(SpectatorMonitorIdentity {
        device_id: m.device_id.clone(),
        monitor_device_path: m.monitor_device_path.clone(),
        adapter_luid: m.adapter_luid,
        target_id: m.target_id,
        retained_generation,
    })
}

/// Evaluates strict active-route topology enumeration for spectator display
/// acquisition or recovery: fails closed if strict route enumeration returned
/// `Err`, if `Arrangement::Isolated` does not match, if `Retained`'s target
/// drifted during verification, or if no uniquely driver-owned Rubylight
/// monitor matches `display_id`.
fn evaluate_spectator_acquisition(
    strict_candidates: Result<&[LiveMonitorCandidate], &str>,
    display_id: &str,
    retained_generation: u64,
    arrangement_matches: bool,
    target_stable: bool,
) -> (bool, Option<SpectatorMonitorIdentity>) {
    let Ok(candidates) = strict_candidates else {
        return (false, None);
    };
    let identity = extract_spectator_identity(candidates, display_id, retained_generation);
    (arrangement_matches && target_stable, identity)
}

/// Evaluates a live strict active-route topology query for an active spectator
/// lease: fails closed on any incomplete DisplayConfig query error before
/// verifying exact driver-owned monitor identity and geometry.
fn verify_live_spectator_query(
    expected_display_id: &str,
    expected_identity: Option<&SpectatorMonitorIdentity>,
    retained_target: Option<(&str, u64)>,
    live_query: Result<(&[LiveMonitorCandidate], bool), &str>,
) -> Result<(DesktopRect, u32), String> {
    let (candidates, arrangement_matches) = live_query.map_err(|err| {
        format!(
            "Windows DisplayConfig strict active-route topology query failed while verifying spectator display {expected_display_id}: {err}; refusing incomplete topology or GDI fallback"
        )
    })?;
    match_spectator_monitor(
        expected_display_id,
        expected_identity,
        retained_target,
        Some(candidates),
        arrangement_matches,
    )
}

fn retained_target_matches_state(
    state: &SpectatorDisplayState,
    retained_output: &str,
    retained_generation: u64,
) -> bool {
    let Some(id) = state.stable_identity.as_ref() else {
        return false;
    };
    !retained_output.trim().is_empty()
        && retained_output.eq_ignore_ascii_case(&state.output_name)
        && retained_generation == id.retained_generation
}

/// Verifies that the live Windows DisplayConfig topology STILL maps
/// `expected_display_id` to the exact owned Rubylight virtual display hardware
/// identity (`device_id`, `monitor_device_path`, `adapter_luid`, `target_id`),
/// that `Retained::capture_target()` has not drifted before recovery, and that
/// `Arrangement::Isolated` still matches current topology. Never falls back to
/// name-only or GDI-only matching.
fn match_spectator_monitor(
    expected_display_id: &str,
    expected_identity: Option<&SpectatorMonitorIdentity>,
    retained_target: Option<(&str, u64)>,
    topology_monitors: Option<&[LiveMonitorCandidate]>,
    arrangement_matches_topology: bool,
) -> Result<(DesktopRect, u32), String> {
    if expected_display_id.trim().is_empty() {
        return Err(
            "spectator virtual display id is empty; refusing to fall back to physical display"
                .to_owned(),
        );
    }
    let Some(expected) = expected_identity else {
        return Err(format!(
            "spectator virtual display {expected_display_id} has no verified stable hardware identity; refusing name-only resolution"
        ));
    };
    if expected.device_id.trim().is_empty() || expected.monitor_device_path.trim().is_empty() {
        return Err(format!(
            "spectator virtual display {expected_display_id} stable hardware identity is incomplete; refusing resolution"
        ));
    }
    if let Some((ret_output, ret_gen)) = retained_target
        && (!ret_output.eq_ignore_ascii_case(expected_display_id)
            || ret_gen != expected.retained_generation)
    {
        return Err(format!(
            "owned retained spectator virtual display changed before recovery re-verification (expected {expected_display_id} gen {}, live {ret_output} gen {ret_gen}); refusing stale display",
            expected.retained_generation
        ));
    }
    let Some(monitors) = topology_monitors else {
        return Err(format!(
            "Windows DisplayConfig topology unavailable while verifying spectator display {expected_display_id}; refusing GDI name-only fallback"
        ));
    };
    if !arrangement_matches_topology {
        return Err(format!(
            "spectator virtual display {expected_display_id} no longer matches verified Arrangement::Isolated topology; refusing display access"
        ));
    }
    let mut name_matches = monitors
        .iter()
        .filter(|m| m.display_name.eq_ignore_ascii_case(expected_display_id));
    let Some(candidate) = name_matches.next() else {
        return Err(format!(
            "spectator virtual display {expected_display_id} is no longer present in active Windows DisplayConfig topology; refusing GDI fallback"
        ));
    };
    if name_matches.next().is_some() {
        return Err(format!(
            "ambiguous Windows DisplayConfig entries for spectator display {expected_display_id}; refusing display access"
        ));
    }
    if !candidate.is_rubylight || candidate.is_known_physical {
        return Err(format!(
            "display {expected_display_id} now resolves to a non-Rubylight/physical monitor ({}); refusing to access physical display",
            candidate.monitor_device_path
        ));
    }
    if !candidate.driver_owned {
        return Err(format!(
            "display {expected_display_id} is not owned by the active retained spectator virtual display driver lease ({}); refusing reassigned virtual display",
            candidate.monitor_device_path
        ));
    }
    if candidate.device_id != expected.device_id
        || !candidate
            .monitor_device_path
            .eq_ignore_ascii_case(&expected.monitor_device_path)
        || candidate.adapter_luid != expected.adapter_luid
        || candidate.target_id != expected.target_id
    {
        return Err(format!(
            "display {expected_display_id} stable hardware identity changed (expected target {}/{:?}, live {}/{:?}); refusing reassigned display",
            expected.target_id, expected.adapter_luid, candidate.target_id, candidate.adapter_luid
        ));
    }
    if monitors.iter().filter(|other| other.driver_owned).count() != 1 {
        return Err(format!(
            "ambiguous driver-owned active routes for spectator display {expected_display_id}; refusing display access"
        ));
    }
    let dup_identity = monitors
        .iter()
        .filter(|other| {
            other
                .monitor_device_path
                .eq_ignore_ascii_case(&expected.monitor_device_path)
                || (other.adapter_luid == expected.adapter_luid
                    && other.target_id == expected.target_id)
        })
        .count()
        != 1;
    if dup_identity {
        return Err(format!(
            "ambiguous hardware route for spectator display {expected_display_id}; refusing display access"
        ));
    }
    let Some(rect) = candidate.rect.filter(|r| r.width > 0 && r.height > 0) else {
        return Err(format!(
            "spectator virtual display {expected_display_id} has no active desktop geometry; refusing GDI fallback"
        ));
    };
    Ok((rect, candidate.dpi_scale_pct))
}

/// Live, atomically updated identity and isolation state for an active
/// spectator virtual display lease. Updated inside the Windows display
/// recovery callback whenever recovery re-enumerates the virtual output name.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SpectatorDisplayState {
    lease_token: u64,
    output_name: String,
    generation: u64,
    isolated_verified: bool,
    stable_identity: Option<SpectatorMonitorIdentity>,
}

struct SpectatorDisplayLease {
    initial_display_id: String,
    state: Arc<Mutex<SpectatorDisplayState>>,
    retained: Arc<butterpollo_win_display::display::Retained>,
    arrangement: Option<SpectatorArrangementLease>,
    recovery_slot: SpectatorRecoverySlot,
}

impl SpectatorDisplayLease {
    #[cfg(windows)]
    fn arrangement_live(&self) -> Option<Arc<butterpollo_win_display::display_arrangement::Lease>> {
        match self.arrangement.as_ref() {
            Some(SpectatorArrangementLease::Live(arr)) => Some(Arc::clone(arr)),
            _ => None,
        }
    }

    fn snapshot_locked(
        &self,
        st: &mut SpectatorDisplayState,
        live_target: Option<&(String, u64)>,
    ) -> SpectatorSnapshot {
        if let Some((ret_out, ret_gen)) = live_target
            && st.isolated_verified
            && !retained_target_matches_state(st, ret_out, *ret_gen)
        {
            st.isolated_verified = false;
            st.stable_identity = None;
            st.generation = st.generation.saturating_add(1);
        }
        let arrangement_isolated = self
            .arrangement
            .as_ref()
            .is_some_and(SpectatorArrangementLease::is_isolated);
        let has_required_identity = match self.arrangement {
            Some(SpectatorArrangementLease::Live(_)) => st.stable_identity.is_some(),
            #[cfg(test)]
            Some(SpectatorArrangementLease::Test(_)) => true,
            None => false,
        };
        let verified = st.isolated_verified && arrangement_isolated && has_required_identity;
        SpectatorSnapshot {
            lease_token: st.lease_token,
            display_id: st.output_name.clone(),
            generation: st.generation,
            isolated_verified: verified,
            monitor_identity: verified.then(|| st.stable_identity.clone()).flatten(),
        }
    }

    fn snapshot(&self) -> SpectatorSnapshot {
        let live_target = matches!(self.arrangement, Some(SpectatorArrangementLease::Live(_)))
            .then(|| self.retained.capture_target());
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.snapshot_locked(&mut st, live_target.as_ref())
    }

    fn info_from_snapshot(&self, snap: &SpectatorSnapshot) -> SpectatorDisplayLeaseInfo {
        let (w, h, _, _) = self.retained.mode;
        SpectatorDisplayLeaseInfo {
            display_id: snap.display_id.clone(),
            width: w,
            height: h,
            dpi_scale_pct: 100,
            isolated: snap.isolated_verified,
        }
    }

    fn snapshot_and_info(&self) -> (SpectatorSnapshot, SpectatorDisplayLeaseInfo) {
        let snap = self.snapshot();
        let info = self.info_from_snapshot(&snap);
        (snap, info)
    }

    /// Atomically verifies the existing lease is still verified at
    /// `(expected_prev_token, expected_prev_generation)`, mints `new_token`,
    /// bumps `generation`, and derives both [`SpectatorSnapshot`] and
    /// [`SpectatorDisplayLeaseInfo`] from that single lock acquisition.
    fn retokenize_snapshot_and_info(
        &self,
        new_token: u64,
        expected_prev_token: u64,
        expected_prev_generation: u64,
    ) -> Option<(SpectatorSnapshot, SpectatorDisplayLeaseInfo)> {
        let live_target = matches!(self.arrangement, Some(SpectatorArrangementLease::Live(_)))
            .then(|| self.retained.capture_target());
        let snap = {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let current = self.snapshot_locked(&mut st, live_target.as_ref());
            if !current.isolated_verified
                || current.lease_token != expected_prev_token
                || current.generation != expected_prev_generation
            {
                return None;
            }
            st.lease_token = new_token;
            st.generation = st.generation.saturating_add(1).max(1);
            self.snapshot_locked(&mut st, live_target.as_ref())
        };
        let info = self.info_from_snapshot(&snap);
        Some((snap, info))
    }

    fn info(&self) -> SpectatorDisplayLeaseInfo {
        self.snapshot_and_info().1
    }
}

fn verify_isolated_placement(
    arrangement: butterpollo_media_policy::display_policy::Arrangement,
    topology_verified: bool,
) -> bool {
    arrangement == butterpollo_media_policy::display_policy::Arrangement::Isolated
        && topology_verified
}

fn run_spectator_recovery_step(
    state: &Mutex<SpectatorDisplayState>,
    reapply_and_verify: impl FnOnce()
        -> anyhow::Result<(String, Option<SpectatorMonitorIdentity>, bool)>,
) -> anyhow::Result<()> {
    // Invalidate immediately before reapplying or querying topology and bump
    // generation so any concurrent reader sees spectator_isolated = false
    // until the refreshed output identity is verified.
    {
        let mut st = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.isolated_verified = false;
        st.stable_identity = None;
        st.generation = st.generation.saturating_add(1);
    }
    let (new_output, new_identity, verified) = reapply_and_verify()?;
    let mut st = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !new_output.trim().is_empty() && st.output_name != new_output {
        st.output_name = new_output;
    }
    st.generation = st.generation.saturating_add(1);
    if verified && new_identity.is_some() {
        st.stable_identity = new_identity;
        st.isolated_verified = true;
        Ok(())
    } else {
        st.stable_identity = None;
        st.isolated_verified = false;
        anyhow::bail!("spectator virtual display recovery failed isolated arrangement verification")
    }
}

fn release_spectator_resources(mut lease: SpectatorDisplayLease) {
    // Clear the recovery callback slot and verification state first (waiting
    // for any in-flight recovery step to finish) so Arc::try_unwrap succeeds
    // and calls owned.end(retained) instead of racing reapply() against drop.
    {
        let mut st = lease
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.isolated_verified = false;
        st.stable_identity = None;
        st.generation = st.generation.saturating_add(1);
    }
    {
        let mut slot = lease
            .recovery_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.take();
        let mut st = lease
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.isolated_verified = false;
        st.stable_identity = None;
        st.generation = st.generation.saturating_add(1);
    }
    let arrangement = lease.arrangement.take();
    let retained = lease.retained;
    match arrangement {
        Some(SpectatorArrangementLease::Live(arr)) => match Arc::try_unwrap(arr) {
            Ok(owned) => owned.end(retained),
            Err(shared) => {
                drop(shared);
                drop(retained);
            }
        },
        #[cfg(test)]
        Some(SpectatorArrangementLease::Test(_)) => {
            drop(retained);
        }
        None => {
            drop(retained);
        }
    }
}

/// Host stream backend implementing [`HostMcpBackend`] against [`Host`].
///
/// Lock order invariants:
/// - Spectator lifecycle: `spectator_lifecycle` -> `spectator_lease` -> `lease.state`
/// - Dev-fault lifecycle: `dev_fault_lifecycle` -> `dev_faults` -> `host.sessions` / `session.{link_rate, congestion}`
pub struct StreamMcpBackend {
    host: Arc<Host>,
    endpoint: RwLock<String>,
    allow_dev: AtomicBool,
    watchdog_swept: AtomicBool,
    frame_seq: AtomicU64,
    next_spectator_token: AtomicU64,
    spectator_lifecycle: Mutex<()>,
    spectator_lease: Mutex<Option<SpectatorDisplayLease>>,
    dev_fault_lifecycle: Mutex<()>,
    dev_faults: Mutex<DevFaultState>,
    physical_input_monitor: Arc<PhysicalInputMonitorTracker>,
}

impl StreamMcpBackend {
    /// Creates a new backend bound to `host`.
    pub fn new(host: Arc<Host>) -> Self {
        Self {
            host,
            endpoint: RwLock::new(default_host_endpoint()),
            allow_dev: AtomicBool::new(false),
            watchdog_swept: AtomicBool::new(false),
            frame_seq: AtomicU64::new(1),
            next_spectator_token: AtomicU64::new(1),
            spectator_lifecycle: Mutex::new(()),
            spectator_lease: Mutex::new(None),
            dev_fault_lifecycle: Mutex::new(()),
            dev_faults: Mutex::new(DevFaultState::default()),
            physical_input_monitor: Arc::new(PhysicalInputMonitorTracker::new()),
        }
    }

    fn set_runtime_metadata(&self, endpoint: String, allow_dev: bool) {
        *self
            .endpoint
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = endpoint;
        self.allow_dev.store(allow_dev, Ordering::Release);
    }

    fn mark_watchdog_sweep(&self) {
        self.watchdog_swept.store(true, Ordering::Release);
    }

    fn active_session(&self) -> Option<Arc<crate::state::Session>> {
        let sessions = self
            .host
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sessions
            .active
            .values()
            .find(|s| !s.stopping())
            .or_else(|| sessions.active.values().next())
            .cloned()
    }

    fn active_sessions(&self) -> Vec<Arc<crate::state::Session>> {
        let sessions = self
            .host
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sessions
            .active
            .values()
            .filter(|s| !s.stopping())
            .cloned()
            .collect()
    }

    fn spectator_lease_info(&self) -> Option<SpectatorDisplayLeaseInfo> {
        let guard = self
            .spectator_lease
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.as_ref().map(SpectatorDisplayLease::info)
    }

    fn invalidate_spectator_lease(&self, expected_token: u64, reason: &str) {
        let guard = self
            .spectator_lease
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(lease) = guard.as_ref() else {
            return;
        };
        let mut st = lease
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if st.lease_token == expected_token {
            let was_verified = st.isolated_verified;
            st.isolated_verified = false;
            st.stable_identity = None;
            st.generation = st.generation.saturating_add(1);
            if was_verified {
                tracing::warn!(
                    lease_token = st.lease_token,
                    display_id = %st.output_name,
                    generation = st.generation,
                    reason,
                    "invalidated MCP spectator virtual display isolation after live topology/identity mismatch"
                );
            }
        }
    }

    fn has_any_spectator_display(&self) -> bool {
        self.spectator_lease
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    /// Enforces execution-time safety guards: checks the live human preemption
    /// epoch AND verifies that any expected spectator lease (or active backend
    /// spectator lease) is still active, verified isolated, and matches the
    /// exact `lease_token` and `generation` (fail closed, never falling back to
    /// physical displays).
    fn verified_spectator_for_guard(
        &self,
        guard: &ExecutionGuard,
    ) -> Result<Option<SpectatorSnapshot>, McpIpcError> {
        guard.check_human_epoch()?;
        let snapshot = self.spectator_snapshot();
        if let Some(exp) = guard.expected_spectator {
            let Some(snap) = snapshot else {
                return Err(McpIpcError::new(
                    McpErrorCode::Internal,
                    "expected isolated spectator virtual display lease is no longer active; refusing to fall back to physical display",
                ));
            };
            if !snap.isolated_verified {
                return Err(McpIpcError::new(
                    McpErrorCode::Internal,
                    format!(
                        "spectator virtual display {} isolation is not verified; refusing to access physical display",
                        snap.display_id
                    ),
                ));
            }
            if snap.lease_token != exp.lease_token {
                return Err(McpIpcError::new(
                    McpErrorCode::Internal,
                    format!(
                        "spectator virtual display lease token mismatch (expected {}, active {}); refusing to access display",
                        exp.lease_token, snap.lease_token
                    ),
                ));
            }
            if snap.generation != exp.generation {
                return Err(McpIpcError::new(
                    McpErrorCode::Internal,
                    format!(
                        "spectator virtual display generation changed (expected {}, active {}); refusing to access stale display",
                        exp.generation, snap.generation
                    ),
                ));
            }
            return Ok(Some(snap));
        }
        match snapshot {
            Some(snap) if snap.isolated_verified => Ok(Some(snap)),
            Some(snap) => Err(McpIpcError::new(
                McpErrorCode::Internal,
                format!(
                    "spectator virtual display {} isolation is not verified; refusing to access physical display",
                    snap.display_id
                ),
            )),
            None => Ok(None),
        }
    }

    #[cfg(windows)]
    fn active_stream_output(&self, session: Option<&crate::state::Session>) -> Option<String> {
        let output = session?.output.read().ok()?.clone();
        (!output.is_empty() && !output.starts_with("window:")).then_some(output)
    }

    #[cfg(windows)]
    fn resolve_live_spectator_monitor(
        &self,
        snap: &SpectatorSnapshot,
        retained: &butterpollo_win_display::display::Retained,
        arrangement: &butterpollo_win_display::display_arrangement::Lease,
    ) -> Result<windows_capture::ResolvedMonitor, McpIpcError> {
        let (ret_out, ret_gen) = retained.capture_target();
        let retained_outputs = crate::remote_display::outputs(&self.host);
        let live_query = (|| -> anyhow::Result<(Vec<LiveMonitorCandidate>, bool)> {
            let topology = butterpollo_win_display::display::Topology::query()?;
            let monitors = topology.active_monitors_strict()?;
            let current_nodes = topology.nodes_of_monitors(&monitors)?;
            let arrangement_matches = arrangement.matches_current(
                &current_nodes,
                &monitors,
                &snap.display_id,
                &retained_outputs,
            );
            let candidates = live_monitor_candidates(&monitors, retained);
            let (post_out, post_gen) = retained.capture_target();
            if !post_out.eq_ignore_ascii_case(&ret_out) || post_gen != ret_gen {
                anyhow::bail!(
                    "owned retained spectator virtual display changed during topology verification (pre {ret_out} gen {ret_gen}, post {post_out} gen {post_gen})"
                );
            }
            Ok((candidates, arrangement_matches))
        })();
        let live_err;
        let query_ref = match &live_query {
            Ok((candidates, arrangement_matches)) => {
                Ok((candidates.as_slice(), *arrangement_matches))
            }
            Err(err) => {
                live_err = format!("{err:#}");
                Err(live_err.as_str())
            }
        };
        let (rect, dpi_scale_pct) = match verify_live_spectator_query(
            &snap.display_id,
            snap.monitor_identity.as_ref(),
            Some((&ret_out, ret_gen)),
            query_ref,
        ) {
            Ok(matched) => matched,
            Err(reason) => {
                self.invalidate_spectator_lease(snap.lease_token, &reason);
                return Err(McpIpcError::new(McpErrorCode::Internal, reason));
            }
        };
        let Some(hmonitor) =
            windows_capture::resolve_hmonitor_for_spectator(&snap.display_id, rect)
        else {
            let reason = format!(
                "GDI monitor handle/bounds disagree with verified DisplayConfig geometry for spectator display {}; refusing display access",
                snap.display_id
            );
            self.invalidate_spectator_lease(snap.lease_token, &reason);
            return Err(McpIpcError::new(McpErrorCode::Internal, reason));
        };
        Ok(windows_capture::ResolvedMonitor {
            rect,
            dpi_scale_pct,
            hmonitor: Some(hmonitor),
        })
    }

    /// Resolves and live-verifies the owned isolated spectator virtual display
    /// against `ExecutionGuard`, `Retained::capture_target()`, driver-backed
    /// `Retained::owns_monitor()`, complete strict Windows DisplayConfig
    /// active-route enumeration (`Topology::active_monitors_strict`, verifying
    /// `device_id`, `monitor_device_path`, `adapter_luid`, `target_id`,
    /// `is_rubylight`), `Arrangement::Isolated` ownership, and strict GDI
    /// `HMONITOR` bounds. Fails closed and invalidates cached isolation
    /// immediately on any mismatch; returns `Ok(None)` only when neither
    /// `guard` nor the backend has a spectator lease.
    #[cfg(windows)]
    fn resolve_spectator_monitor(
        &self,
        guard: &ExecutionGuard,
    ) -> Result<Option<(windows_capture::ResolvedMonitor, SpectatorSnapshot)>, McpIpcError> {
        let Some(snap) = self.verified_spectator_for_guard(guard)? else {
            return Ok(None);
        };
        let handles = {
            let locked = self
                .spectator_lease
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            locked.as_ref().and_then(|lease| {
                let arr = lease.arrangement_live()?;
                Some((Arc::clone(&lease.retained), arr))
            })
        };
        let Some((retained, arrangement)) = handles else {
            let reason = format!(
                "spectator virtual display {} has no live verified display arrangement lease; refusing to fall back to physical display",
                snap.display_id
            );
            self.invalidate_spectator_lease(snap.lease_token, &reason);
            return Err(McpIpcError::new(McpErrorCode::Internal, reason));
        };
        let monitor = self.resolve_live_spectator_monitor(&snap, &retained, &arrangement)?;
        let _ = self.verified_spectator_for_guard(guard)?;
        Ok(Some((monitor, snap)))
    }

    #[cfg(windows)]
    fn resolve_target_monitor(
        &self,
        guard: &ExecutionGuard,
    ) -> Result<(windows_capture::ResolvedMonitor, Option<SpectatorSnapshot>), McpIpcError> {
        if let Some((monitor, snap)) = self.resolve_spectator_monitor(guard)? {
            return Ok((monitor, Some(snap)));
        }
        let session = self.active_session();
        let active_output = self.active_stream_output(session.as_deref());
        let monitor = windows_capture::resolve_active_or_primary_monitor(active_output.as_deref())
            .ok_or_else(|| {
                McpIpcError::new(
                    McpErrorCode::Internal,
                    "no active Windows display available for MCP capture or input",
                )
            })?;
        Ok((monitor, None))
    }

    fn restore_bitrate_snapshots(
        &self,
        saved: &BTreeMap<String, BitrateFaultSnapshot>,
    ) -> (usize, usize) {
        if saved.is_empty() {
            return (0, 0);
        }
        let sessions = self.active_sessions();
        let mut restored = 0usize;
        let mut skipped = 0usize;
        for session in &sessions {
            if let Some(&snapshot) = saved.get(&session.launch.id) {
                if session.restore_dev_bandwidth_cap(snapshot) {
                    restored += 1;
                } else {
                    skipped += 1;
                }
            }
        }
        (restored, skipped)
    }

    fn sweep_expired_faults_locked(
        &self,
        _lifecycle: &std::sync::MutexGuard<'_, ()>,
        now_ms: u64,
    ) -> usize {
        let expired = {
            let mut faults = self
                .dev_faults
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            faults.expire_if_due(now_ms)
        };
        let Some(saved) = expired else {
            return 0;
        };
        let (restored, _) = self.restore_bitrate_snapshots(&saved);
        restored
    }

    fn clear_active_faults(&self) {
        let _lifecycle = self
            .dev_fault_lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let saved = {
            let mut faults = self
                .dev_faults
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            faults.clear_all()
        };
        let _ = self.restore_bitrate_snapshots(&saved);
    }

    fn display_geometry(&self, active_session: Option<&crate::state::Session>) -> DisplayGeometry {
        let spectator_entry = {
            let guard = self
                .spectator_lease
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.as_ref().map(|lease| {
                let (snap, info) = lease.snapshot_and_info();
                #[cfg(windows)]
                let live_handles = lease
                    .arrangement_live()
                    .map(|arr| (Arc::clone(&lease.retained), arr));
                #[cfg(not(windows))]
                let live_handles: Option<()> = None;
                (snap, info, live_handles)
            })
        };
        if let Some((snap, lease, live_handles)) = spectator_entry {
            if snap.isolated_verified {
                #[cfg(windows)]
                if let Some((retained, arrangement)) = live_handles {
                    return match self.resolve_live_spectator_monitor(&snap, &retained, &arrangement)
                    {
                        Ok(mon) => display_geometry_from_metrics(
                            mon.rect.width,
                            mon.rect.height,
                            mon.dpi_scale_pct,
                            Some(snap.display_id),
                            true,
                        ),
                        Err(_) => {
                            let (w, h) = active_session
                                .map(|s| (s.config.width, s.config.height))
                                .unwrap_or((0, 0));
                            display_geometry_from_metrics(w, h, 100, None, false)
                        }
                    };
                }
                #[cfg(not(windows))]
                let _ = live_handles;
                return display_geometry_from_metrics(
                    lease.width,
                    lease.height,
                    lease.dpi_scale_pct,
                    Some(lease.display_id),
                    true,
                );
            }
            let (w, h) = active_session
                .map(|s| (s.config.width, s.config.height))
                .unwrap_or((0, 0));
            return display_geometry_from_metrics(w, h, 100, None, false);
        }

        #[cfg(windows)]
        let resolved = {
            let active_output = self.active_stream_output(active_session);
            windows_capture::resolve_active_or_primary_monitor(active_output.as_deref())
        };
        #[cfg(not(windows))]
        let resolved: Option<(u32, u32, u32)> = None;

        if let Some(session) = active_session {
            #[cfg(windows)]
            let (w, h, scale_pct) = match resolved {
                Some(mon) => {
                    let w = if session.config.width > 0 {
                        session.config.width
                    } else {
                        mon.rect.width
                    };
                    let h = if session.config.height > 0 {
                        session.config.height
                    } else {
                        mon.rect.height
                    };
                    (w, h, mon.dpi_scale_pct)
                }
                None => (session.config.width, session.config.height, 100),
            };
            #[cfg(not(windows))]
            let (w, h, scale_pct) = {
                let _ = resolved;
                (session.config.width, session.config.height, 100)
            };
            return display_geometry_from_metrics(w, h, scale_pct, None, false);
        }

        #[cfg(windows)]
        if let Some(mon) = resolved {
            return display_geometry_from_metrics(
                mon.rect.width,
                mon.rect.height,
                mon.dpi_scale_pct,
                None,
                false,
            );
        }

        display_geometry_from_metrics(0, 0, 100, None, false)
    }

    fn require_dev_enabled(&self) -> Result<(), McpIpcError> {
        if !self.allow_dev.load(Ordering::Acquire) {
            return Err(McpIpcError::new(
                McpErrorCode::Disabled,
                "dev profile is disabled on this host backend",
            ));
        }
        Ok(())
    }

    fn update_host_config<T>(
        &self,
        mutator: impl FnOnce(&Config) -> Result<(Config, T), McpIpcError>,
    ) -> Result<(u64, T), McpIpcError> {
        let _save = self
            .host
            .config_save
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let current = if self.host.port_override.is_some() {
            Config::load(&self.host.config_path).map_err(|err| {
                McpIpcError::new(
                    McpErrorCode::Internal,
                    format!("failed to load host config before update: {err}"),
                )
            })?
        } else {
            self.host
                .config
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        };
        let (mut next, extra) = mutator(&current)?;
        butterpollo_session::state::atomic_write(&self.host.config_path, next.text().as_bytes())
            .map_err(|err| {
                McpIpcError::new(
                    McpErrorCode::Internal,
                    format!(
                        "failed to persist host config to {}: {err}",
                        self.host.config_path.display()
                    ),
                )
            })?;
        logging::apply(next.log_level());
        if let Some(port) = self.host.port_override {
            next.values.insert("port".into(), port.to_string());
        }
        *self
            .host
            .config
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = next;
        let new_version = self.host.config_version.fetch_add(1, Ordering::Release) + 1;
        self.host
            .metadata
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        self.host.wake_maintenance();
        Ok((new_version, extra))
    }

    fn drop_spectator_lease(&self, display_id: Option<&str>) {
        let _lifecycle = self
            .spectator_lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let removed = {
            let mut guard = self
                .spectator_lease
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let matches = match (guard.as_ref(), display_id) {
                (Some(current), Some(expected)) => {
                    current.initial_display_id == expected
                        || current.snapshot().display_id == expected
                }
                (Some(_), None) => true,
                (None, _) => false,
            };
            if matches { guard.take() } else { None }
        };
        // Drop the isolated arrangement lease and Retained display outside `spectator_lease`,
        // still serialized under `spectator_lifecycle` so acquisition cannot race teardown.
        if let Some(lease) = removed {
            let snap = lease.snapshot();
            tracing::info!(
                lease_token = snap.lease_token,
                display_id = %snap.display_id,
                generation = snap.generation,
                verified_isolated = snap.isolated_verified,
                "released MCP spectator virtual display lease"
            );
            release_spectator_resources(lease);
        }
    }

    fn drop_spectator_lease_by_token(&self, expected_token: u64) {
        let _lifecycle = self
            .spectator_lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let removed = {
            let mut guard = self
                .spectator_lease
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.as_ref() {
                Some(current) => {
                    let active_token = current.snapshot().lease_token;
                    if active_token == expected_token {
                        guard.take()
                    } else {
                        tracing::debug!(
                            expected_token,
                            active_token,
                            "ignoring stale MCP spectator display release for superseded lease token"
                        );
                        None
                    }
                }
                None => None,
            }
        };
        if let Some(lease) = removed {
            let snap = lease.snapshot();
            tracing::info!(
                lease_token = snap.lease_token,
                display_id = %snap.display_id,
                generation = snap.generation,
                verified_isolated = snap.isolated_verified,
                "released MCP spectator virtual display lease"
            );
            release_spectator_resources(lease);
        }
    }

    fn session_uses_virtual_display(session: &crate::state::Session) -> bool {
        let prep = session
            .launch
            .preparation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        prep.as_ref()
            .is_some_and(|p| p.prepared().on_virtual_display())
    }
}

impl Drop for StreamMcpBackend {
    fn drop(&mut self) {
        self.drop_spectator_lease(None);
    }
}

impl HostMcpBackend for StreamMcpBackend {
    fn session_status(&self) -> (bool, String, Option<String>, DisplayGeometry) {
        let active = self.active_session();
        let mode = if self.host.work_runtime.get().is_some() {
            "work".to_owned()
        } else {
            "desktop".to_owned()
        };
        let geometry = self.display_geometry(active.as_deref());
        let Some(session) = active else {
            return (false, mode, None, geometry);
        };
        let active_app = (session.launch.app_id != 0).then(|| session.launch.app_id.to_string());
        (!session.stopping(), mode, active_app, geometry)
    }

    fn bridge_info(&self) -> Option<BridgeInfo> {
        let endpoint = self
            .endpoint
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let allow_dev = self.allow_dev.load(Ordering::Acquire);
        let mut capabilities = vec!["session_status".to_owned(), "agent_control".to_owned()];
        if allow_dev {
            capabilities.extend([
                "dev_telemetry".to_owned(),
                "dev_logs".to_owned(),
                "dev_config".to_owned(),
                "dev_config_get".to_owned(),
                "dev_config_diff".to_owned(),
                "dev_config_patch".to_owned(),
                "dev_config_switch_profile".to_owned(),
                "dev_config_verify_migration".to_owned(),
                "dev_fault_inject".to_owned(),
                "dev_watchdogs".to_owned(),
            ]);
        }
        #[cfg(windows)]
        {
            capabilities.extend([
                "screen_capture".to_owned(),
                "mouse_action".to_owned(),
                "keyboard_type".to_owned(),
                "keyboard_hotkey".to_owned(),
                "clipboard_get".to_owned(),
                "clipboard_set".to_owned(),
                "release_held".to_owned(),
            ]);
            if butterpollo_win_display::display::virtual_display_available() {
                capabilities.push("spectator_virtual_display".to_owned());
            }
        }
        Some(BridgeInfo {
            target: McpTarget::Host,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            build_sha: option_env!("RUBYLIGHT_BUILD_SHA").map(str::to_owned),
            run_id: std::env::var("RUBYLIGHT_RUN_ID")
                .ok()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    std::env::var("RUBYLIGHT_MCP_RUN_ID")
                        .ok()
                        .filter(|s| !s.is_empty())
                }),
            session_id: self.active_session().map(|s| s.launch.id.clone()),
            capabilities,
            effective_guard_config: None,
            endpoint,
        })
    }

    fn physical_input_monitor_healthy(&self) -> bool {
        self.physical_input_monitor.is_healthy()
    }

    fn request_spectator_display(&self) -> Result<SpectatorDisplayLeaseInfo, McpIpcError> {
        self.request_spectator_display_lease().map(|(info, _)| info)
    }

    fn request_spectator_display_lease(
        &self,
    ) -> Result<(SpectatorDisplayLeaseInfo, Option<SpectatorSnapshot>), McpIpcError> {
        #[cfg(windows)]
        {
            // Serialize acquisition against teardown so a successor can never
            // steal an in-teardown lease and a stale disconnect can never
            // destroy a successor's freshly minted lease token.
            let _lifecycle = self
                .spectator_lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            // Check any existing spectator lease outside `spectator_lease` lock
            // (still serialized under `_lifecycle`) so live DisplayConfig
            // identity verification never holds the mutex across OS calls.
            let reuse_candidate = {
                let guard = self
                    .spectator_lease
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.as_ref().map(|existing| {
                    let prev_snap = existing.snapshot();
                    let live_handles = existing
                        .arrangement_live()
                        .map(|arr| (Arc::clone(&existing.retained), arr));
                    (prev_snap, live_handles)
                })
            };
            let live_reuse_ok = match reuse_candidate.as_ref() {
                Some((prev_snap, Some((retained, arrangement)))) if prev_snap.isolated_verified => {
                    self.resolve_live_spectator_monitor(prev_snap, retained, arrangement)
                        .is_ok()
                }
                Some((prev_snap, None)) => prev_snap.isolated_verified,
                _ => false,
            };
            let stale_unverified = {
                let mut guard = self
                    .spectator_lease
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(existing) = guard.as_ref() {
                    if live_reuse_ok && let Some((prev_snap, _)) = reuse_candidate.as_ref() {
                        let new_token = self.next_spectator_token.fetch_add(1, Ordering::AcqRel);
                        if let Some((snap, info)) = existing.retokenize_snapshot_and_info(
                            new_token,
                            prev_snap.lease_token,
                            prev_snap.generation,
                        ) {
                            tracing::info!(
                                prev_lease_token = prev_snap.lease_token,
                                lease_token = snap.lease_token,
                                display_id = %snap.display_id,
                                generation = snap.generation,
                                "re-tokenized verified isolated MCP spectator virtual display lease"
                            );
                            return Ok((info, Some(snap)));
                        }
                    }
                    guard.take()
                } else {
                    None
                }
            };
            if let Some(old) = stale_unverified {
                release_spectator_resources(old);
            }

            if !butterpollo_win_display::display::virtual_display_available() {
                return Err(McpIpcError::new(
                    McpErrorCode::Unsupported,
                    "virtual display driver is not installed or unavailable for spectator isolation",
                ));
            }
            let (width, height, fps) = self
                .active_session()
                .map(|s| {
                    (
                        s.config.width.max(640),
                        s.config.height.max(480),
                        s.config.fps.clamp(30, 120),
                    )
                })
                .unwrap_or((1280, 720, 60));
            let lease_id = format!("mcp-spectator-{}", uuid::Uuid::new_v4());
            let _com = butterpollo_win_graphics::capture::ComGuard::new().map_err(|err| {
                McpIpcError::new(
                    McpErrorCode::Internal,
                    format!("failed to initialize COM for spectator virtual display: {err}"),
                )
            })?;
            // Snapshot pre-creation display topology so Arrangement::Isolated can restore cleanly.
            let original = butterpollo_win_display::display::Snapshot::capture().map_err(|err| {
                McpIpcError::new(
                    McpErrorCode::Internal,
                    format!(
                        "failed to snapshot display topology before spectator display creation: {err}"
                    ),
                )
            })?;
            let lease_token = self.next_spectator_token.fetch_add(1, Ordering::AcqRel);
            let recovery_slot: SpectatorRecoverySlot = Arc::new(Mutex::new(None));
            let recovery_ref = Arc::clone(&recovery_slot);
            let spectator_state = Arc::new(Mutex::new(SpectatorDisplayState {
                lease_token,
                output_name: String::new(),
                generation: 0,
                isolated_verified: false,
                stable_identity: None,
            }));
            let recovery_state = Arc::clone(&spectator_state);
            let host_weak = Arc::downgrade(&self.host);
            let rate = butterpollo_media_policy::framegen::Rate(fps.checked_mul(1000).ok_or_else(
                || McpIpcError::new(McpErrorCode::Invalid, "spectator display refresh overflow"),
            )?);
            let retained = Arc::new(
                butterpollo_win_display::display::Retained::create_options(
                    &lease_id,
                    width,
                    height,
                    rate,
                    false,
                    &butterpollo_win_display::display::VirtualOptions::default(),
                    Some(Box::new(move || {
                        // Hold the recovery slot lock across reapply/verify so
                        // release_spectator_resources waits instead of dropping
                        // retained out from under an active recovery step.
                        let slot = recovery_ref
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        let Some((lease, disp)) = slot.as_ref().and_then(|(lease_w, disp_w)| {
                            Some((lease_w.upgrade()?, disp_w.upgrade()?))
                        }) else {
                            let mut st = recovery_state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            st.isolated_verified = false;
                            st.stable_identity = None;
                            st.generation = st.generation.saturating_add(1);
                            return Ok(());
                        };
                        run_spectator_recovery_step(&recovery_state, || {
                            let (output, retained_gen) = disp.capture_target();
                            let retained_outputs = host_weak
                                .upgrade()
                                .map(|h| crate::remote_display::outputs(&h))
                                .unwrap_or_default();
                            lease.reapply(&output, &retained_outputs)?;
                            let (topology_verified, identity) =
                                match (|| -> anyhow::Result<(bool, Option<SpectatorMonitorIdentity>)> {
                                    let topology =
                                        butterpollo_win_display::display::Topology::query()?;
                                    let monitors = topology.active_monitors_strict()?;
                                    let current_nodes = topology.nodes_of_monitors(&monitors)?;
                                    let matches = lease.matches_current(
                                        &current_nodes,
                                        &monitors,
                                        &output,
                                        &retained_outputs,
                                    );
                                    let candidates = live_monitor_candidates(&monitors, &disp);
                                    let (post_out, post_gen) = disp.capture_target();
                                    let target_stable = post_out.eq_ignore_ascii_case(&output)
                                        && post_gen == retained_gen;
                                    Ok(evaluate_spectator_acquisition(
                                        Ok(&candidates),
                                        &output,
                                        retained_gen,
                                        matches,
                                        target_stable,
                                    ))
                                })() {
                                    Ok(res) => res,
                                    Err(err) => {
                                        let msg = format!("{err:#}");
                                        tracing::warn!(
                                            display_id = %output,
                                            error = %msg,
                                            "strict active-route topology enumeration failed during spectator display recovery"
                                        );
                                        evaluate_spectator_acquisition(
                                            Err(msg.as_str()),
                                            &output,
                                            retained_gen,
                                            false,
                                            false,
                                        )
                                    }
                                };
                            let verified = verify_isolated_placement(
                                lease.arrangement(),
                                topology_verified && identity.is_some(),
                            );
                            if !verified {
                                tracing::warn!(
                                    display_id = %output,
                                    arrangement = ?lease.arrangement(),
                                    topology_verified,
                                    has_identity = identity.is_some(),
                                    "spectator virtual display recovery could not re-verify Arrangement::Isolated; isolation remains invalidated"
                                );
                            }
                            Ok((output, identity, verified))
                        })
                    })),
                )
                .map_err(|err| {
                    McpIpcError::new(
                        McpErrorCode::Internal,
                        format!("failed to create isolated spectator virtual display: {err}"),
                    )
                })?,
            );
            let (display_id, retained_gen) = retained.capture_target();
            let retained_outputs = crate::remote_display::outputs(&self.host);
            let arrangement_lease =
                match butterpollo_win_display::display_arrangement::Lease::acquire(
                    &display_id,
                    butterpollo_media_policy::display_policy::Arrangement::Isolated,
                    &retained_outputs,
                    true,
                    Some(original),
                    &lease_id,
                ) {
                    Ok(lease) => lease,
                    Err(err) => {
                        drop(retained);
                        return Err(McpIpcError::new(
                            McpErrorCode::Internal,
                            format!(
                                "failed to acquire isolated display arrangement lease for spectator display: {err}"
                            ),
                        ));
                    }
                };
            let (topology_verified, stable_identity, diag_matches, diag_stable) =
                match (|| -> anyhow::Result<(bool, Option<SpectatorMonitorIdentity>, bool, bool)> {
                    let topology = butterpollo_win_display::display::Topology::query()?;
                    let monitors = topology.active_monitors_strict()?;
                    let current_nodes = topology.nodes_of_monitors(&monitors)?;
                    let matches = arrangement_lease.matches_current(
                        &current_nodes,
                        &monitors,
                        &display_id,
                        &retained_outputs,
                    );
                    let candidates = live_monitor_candidates(&monitors, &retained);
                    let (post_out, post_gen) = retained.capture_target();
                    let target_stable =
                        post_out.eq_ignore_ascii_case(&display_id) && post_gen == retained_gen;
                    let (verified, identity) = evaluate_spectator_acquisition(
                        Ok(&candidates),
                        &display_id,
                        retained_gen,
                        matches,
                        target_stable,
                    );
                    Ok((verified, identity, matches, target_stable))
                })() {
                    Ok(res) => res,
                    Err(err) => {
                        let msg = format!("{err:#}");
                        tracing::warn!(
                            display_id = %display_id,
                            error = %msg,
                            "strict active-route topology enumeration failed during spectator display acquisition"
                        );
                        let (verified, identity) = evaluate_spectator_acquisition(
                            Err(msg.as_str()),
                            &display_id,
                            retained_gen,
                            false,
                            false,
                        );
                        (verified, identity, false, false)
                    }
                };
            if !verify_isolated_placement(
                arrangement_lease.arrangement(),
                topology_verified && stable_identity.is_some(),
            ) {
                let actual = arrangement_lease.arrangement();
                tracing::warn!(
                    display_id = %display_id,
                    arrangement = ?actual,
                    topology_verified,
                    arrangement_matches = diag_matches,
                    target_stable = diag_stable,
                    has_identity = stable_identity.is_some(),
                    "spectator virtual display could not be verified in Arrangement::Isolated; releasing display"
                );
                arrangement_lease.end(retained);
                return Err(McpIpcError::new(
                    McpErrorCode::Internal,
                    "spectator virtual display failed isolated arrangement verification",
                ));
            }
            let arrangement_arc = Arc::new(arrangement_lease);
            {
                let mut slot = recovery_slot
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *slot = Some((Arc::downgrade(&arrangement_arc), Arc::downgrade(&retained)));
                let mut st = spectator_state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                st.lease_token = lease_token;
                st.output_name = display_id.clone();
                st.generation = st.generation.saturating_add(1).max(1);
                st.isolated_verified = true;
                st.stable_identity = stable_identity;
            }
            let lease_entry = SpectatorDisplayLease {
                initial_display_id: display_id.clone(),
                state: spectator_state,
                retained,
                arrangement: Some(SpectatorArrangementLease::Live(arrangement_arc)),
                recovery_slot,
            };
            // Derive BOTH snapshot and lease info from ONE single atomic snapshot read.
            let (snap, info) = lease_entry.snapshot_and_info();
            if !snap.isolated_verified {
                release_spectator_resources(lease_entry);
                return Err(McpIpcError::new(
                    McpErrorCode::Internal,
                    "spectator virtual display lost isolated verification during acquisition",
                ));
            }
            let previous = {
                let mut guard = self
                    .spectator_lease
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.replace(lease_entry)
            };
            if let Some(old) = previous {
                release_spectator_resources(old);
            }
            tracing::info!(
                lease_token = snap.lease_token,
                display_id = %snap.display_id,
                generation = snap.generation,
                width,
                height,
                fps,
                "acquired verified isolated MCP spectator virtual display lease"
            );
            Ok((info, Some(snap)))
        }
        #[cfg(not(windows))]
        {
            Err(McpIpcError::new(
                McpErrorCode::Unsupported,
                "spectator virtual display requires Windows virtual display driver",
            ))
        }
    }

    fn release_spectator_display(&self, display_id: &str) {
        self.drop_spectator_lease(Some(display_id));
    }

    fn release_spectator_display_lease(&self, display_id: &str, expected_lease_token: u64) {
        if expected_lease_token != 0 {
            self.drop_spectator_lease_by_token(expected_lease_token);
        } else {
            self.drop_spectator_lease(Some(display_id));
        }
    }

    fn spectator_snapshot(&self) -> Option<SpectatorSnapshot> {
        let guard = self
            .spectator_lease
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.as_ref().map(SpectatorDisplayLease::snapshot)
    }

    fn spectator_isolation_verified(&self) -> Option<bool> {
        Some(
            self.spectator_snapshot()
                .is_some_and(|snap| snap.isolated_verified),
        )
    }

    fn live_spectator_display_id(&self) -> Option<String> {
        self.spectator_snapshot()
            .filter(|snap| snap.isolated_verified)
            .map(|snap| snap.display_id)
    }

    fn capture_frame_rgba(&self) -> Result<(u32, u32, Vec<u8>, u64), McpIpcError> {
        self.capture_frame_rgba_guarded(&ExecutionGuard::unchecked())
    }

    fn capture_frame_rgba_guarded(
        &self,
        guard: &ExecutionGuard,
    ) -> Result<(u32, u32, Vec<u8>, u64), McpIpcError> {
        let _ = self.verified_spectator_for_guard(guard)?;
        #[cfg(windows)]
        {
            let (monitor, spectator) = self.resolve_target_monitor(guard)?;
            guard.check_human_epoch()?;
            let rgba = windows_capture::capture_rect_rgba(monitor.rect)?;
            // Re-verify spectator stable hardware identity, token/generation,
            // and preemption epoch after BitBlt so a mid-capture revocation,
            // topology reassignment, or human takeover fails closed.
            if spectator.is_some() {
                let Some((post_monitor, _)) = self.resolve_spectator_monitor(guard)? else {
                    return Err(McpIpcError::new(
                        McpErrorCode::Internal,
                        "isolated spectator virtual display lease vanished mid-capture; refusing to return frame",
                    ));
                };
                if post_monitor.rect != monitor.rect {
                    return Err(McpIpcError::new(
                        McpErrorCode::Internal,
                        "isolated spectator virtual display geometry changed mid-capture; refusing to return frame",
                    ));
                }
            } else {
                let _ = self.verified_spectator_for_guard(guard)?;
            }
            let seq = self.frame_seq.fetch_add(1, Ordering::Relaxed);
            Ok((monitor.rect.width, monitor.rect.height, rgba, seq))
        }
        #[cfg(not(windows))]
        {
            Err(McpIpcError::new(
                McpErrorCode::Unsupported,
                "direct host screen capture is only available on Windows",
            ))
        }
    }

    fn inject_mouse(
        &self,
        req: &MouseActionReq,
        geom: &DisplayGeometry,
    ) -> Result<(), McpIpcError> {
        self.inject_mouse_guarded(req, geom, &ExecutionGuard::unchecked())
    }

    fn inject_mouse_guarded(
        &self,
        req: &MouseActionReq,
        geom: &DisplayGeometry,
        guard: &ExecutionGuard,
    ) -> Result<(), McpIpcError> {
        let _ = self.verified_spectator_for_guard(guard)?;
        #[cfg(windows)]
        {
            let (monitor, spectator) = self.resolve_target_monitor(guard)?;
            if req.kind == rubylight_native_api::mcp_ipc::MouseActionKind::Scroll
                && req.x.is_none()
                && req.y.is_none()
                && let Some(ref snap) = spectator
            {
                check_spectator_scroll_cursor(
                    &snap.display_id,
                    monitor.rect,
                    windows_capture::cursor_pos(),
                )?;
            }
            let expect_spectator = spectator.is_some();
            windows_input::send_mouse(req, geom, monitor.rect, || {
                if expect_spectator {
                    let Some((live_monitor, _)) = self.resolve_spectator_monitor(guard)? else {
                        return Err(McpIpcError::new(
                            McpErrorCode::Internal,
                            "isolated spectator virtual display lease vanished before mouse injection",
                        ));
                    };
                    if live_monitor.rect != monitor.rect {
                        return Err(McpIpcError::new(
                            McpErrorCode::Internal,
                            "isolated spectator virtual display geometry changed before mouse injection",
                        ));
                    }
                    Ok(())
                } else {
                    self.verified_spectator_for_guard(guard).map(|_| ())
                }
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (req, geom);
            Err(McpIpcError::new(
                McpErrorCode::Unsupported,
                "direct host mouse injection is only available on Windows",
            ))
        }
    }

    fn inject_text(&self, text: &str) -> Result<(), McpIpcError> {
        self.inject_text_guarded(text, &ExecutionGuard::unchecked())
    }

    fn inject_text_guarded(&self, text: &str, guard: &ExecutionGuard) -> Result<(), McpIpcError> {
        let _ = self.verified_spectator_for_guard(guard)?;
        #[cfg(windows)]
        {
            windows_input::send_text(text, || {
                if let Some((monitor, snap)) = self.resolve_spectator_monitor(guard)? {
                    windows_capture::verify_foreground_on_spectator(&snap.display_id, &monitor)?;
                }
                Ok(())
            })
        }
        #[cfg(not(windows))]
        {
            let _ = text;
            Err(McpIpcError::new(
                McpErrorCode::Unsupported,
                "direct host text injection is only available on Windows",
            ))
        }
    }

    fn inject_hotkey(&self, keys: &[String]) -> Result<(), McpIpcError> {
        self.inject_hotkey_guarded(keys, &ExecutionGuard::unchecked())
    }

    fn inject_hotkey_guarded(
        &self,
        keys: &[String],
        guard: &ExecutionGuard,
    ) -> Result<(), McpIpcError> {
        let _ = self.verified_spectator_for_guard(guard)?;
        #[cfg(windows)]
        {
            if let Some((monitor, snap)) = self.resolve_spectator_monitor(guard)? {
                windows_capture::verify_foreground_on_spectator(&snap.display_id, &monitor)?;
            }
            let _ = self.verified_spectator_for_guard(guard)?;
            windows_input::send_hotkey(keys)
        }
        #[cfg(not(windows))]
        {
            let _ = keys;
            Err(McpIpcError::new(
                McpErrorCode::Unsupported,
                "direct host hotkey injection is only available on Windows",
            ))
        }
    }

    fn release_held(&self, release: &HeldRelease) {
        if release.is_empty() {
            return;
        }
        #[cfg(windows)]
        {
            let (sent, expected, unmapped_keys) = windows_input::release_inputs(release);
            if sent < expected || !unmapped_keys.is_empty() {
                tracing::warn!(
                    sent,
                    expected,
                    unmapped = ?unmapped_keys,
                    keys = release.keys.len(),
                    buttons = release.buttons.len(),
                    "MCP guard released held inputs with partial completion"
                );
            } else {
                tracing::info!(
                    sent,
                    keys = release.keys.len(),
                    buttons = release.buttons.len(),
                    "MCP guard released held inputs"
                );
            }
        }
        #[cfg(not(windows))]
        {
            tracing::warn!(
                keys = release.keys.len(),
                buttons = release.buttons.len(),
                "MCP guard requested release of held inputs on non-Windows host"
            );
        }
    }

    fn clipboard_get(&self) -> Result<Option<String>, McpIpcError> {
        #[cfg(windows)]
        {
            butterpollo_win_io::clipboard::read()
                .map(|text| (!text.is_empty()).then_some(text))
                .map_err(|err| {
                    McpIpcError::new(
                        McpErrorCode::Internal,
                        format!("host clipboard read failed: {err}"),
                    )
                })
        }
        #[cfg(not(windows))]
        {
            Err(McpIpcError::new(
                McpErrorCode::Unsupported,
                "host clipboard is only available on Windows",
            ))
        }
    }

    fn clipboard_set(&self, text: &str) -> Result<(), McpIpcError> {
        #[cfg(windows)]
        {
            butterpollo_win_io::clipboard::write(text).map_err(|err| {
                McpIpcError::new(
                    McpErrorCode::Internal,
                    format!("host clipboard write failed: {err}"),
                )
            })
        }
        #[cfg(not(windows))]
        {
            let _ = text;
            Err(McpIpcError::new(
                McpErrorCode::Unsupported,
                "host clipboard is only available on Windows",
            ))
        }
    }

    fn on_panic_kill_switch(&self) {
        // Tracked spectator display leases are released by token in
        // `HostMcpDispatcher::trigger_panic_kill_switch` (and in-flight
        // acquisitions roll back by token on cancellation). Never issue an
        // unconditional `drop_spectator_lease(None)` here so a concurrent
        // local reset + successor acquisition can never be destroyed by an
        // older panic cleanup call.
        if let Some(workstation) = self.host.work_runtime.get() {
            workstation.interrupt();
        }
    }

    fn telemetry(&self) -> TelemetrySnapshot {
        let Some(session) = self.active_session() else {
            return TelemetrySnapshot {
                frames: 0,
                packets: 0,
                bytes: 0,
                idr_requests: 0,
                frames_lost_on_send: 0,
                frames_replaced: 0,
                fps: 0.0,
                capture_ms: 0.0,
                encode_ms: 0.0,
                network_ms: 0.0,
                decode_ms: 0.0,
                present_ms: 0.0,
                pacing_variance_ms: 0.0,
                jitter_buffer_ms: 0.0,
                packet_loss_pct: 0.0,
                bitrate_kbps: 0,
                codec: "none".to_owned(),
                chroma_444: false,
                hdr: false,
                mcp_idle_overhead_us: 0,
            };
        };
        let codec = codec_name(session.config.codec);
        let bitrate_kbps = session.bitrate.load(Ordering::Relaxed);
        let chroma_444 = session.config.chroma() != "420";
        let hdr = session.hdr_active();
        session
            .stats
            .mcp_snapshot(codec, bitrate_kbps, chroma_444, hdr)
    }

    fn logs(
        &self,
        level: Option<&str>,
        target_prefix: Option<&str>,
        limit: usize,
    ) -> Vec<DevLogEntry> {
        logging::tail_dev_logs(level, target_prefix, limit)
    }

    fn dev_config(
        &self,
        action: DevConfigAction,
        patch: Option<&serde_json::Value>,
        profile: Option<&str>,
    ) -> Result<serde_json::Value, McpIpcError> {
        self.require_dev_enabled()?;
        match action {
            DevConfigAction::Get => {
                let current = self
                    .host
                    .config
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                let preset = butterpollo_media_policy::stream_preset::selected(&current)
                    .id
                    .as_str();
                let active_profile = if preset == "workstation" {
                    "workstation"
                } else {
                    "gaming"
                };
                Ok(serde_json::json!({
                    "config_version": self.host.config_version.load(Ordering::Acquire),
                    "workstation_registered": self.host.work_runtime.get().is_some(),
                    "dev_log_ring_enabled": logging::dev_log_ring_enabled(),
                    "spectator_lease_active": self
                        .spectator_lease_info()
                        .is_some_and(|lease| lease.isolated),
                    "watchdog_swept": self.watchdog_swept.load(Ordering::Acquire),
                    "stream_preset": preset,
                    "active_profile": active_profile,
                    "config": sanitize_config_json(&current),
                }))
            }
            DevConfigAction::Diff => {
                let current = self
                    .host
                    .config
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                let mut diff = dev_config_diff(&current);
                if let Some(obj) = diff.as_object_mut() {
                    obj.insert(
                        "config_version".to_owned(),
                        serde_json::json!(self.host.config_version.load(Ordering::Acquire)),
                    );
                }
                Ok(diff)
            }
            DevConfigAction::Patch => {
                let (new_version, keys) = self
                    .update_host_config(|current| dev_config_validate_and_patch(current, patch))?;
                Ok(serde_json::json!({
                    "applied": true,
                    "config_version": new_version,
                    "keys": keys,
                    "config_path": self.host.config_path.display().to_string(),
                }))
            }
            DevConfigAction::SwitchProfile => {
                let (new_version, (normalized_profile, stream_preset)) =
                    self.update_host_config(|current| {
                        let (next, normalized, preset) =
                            dev_config_switch_profile(current, profile)?;
                        Ok((next, (normalized, preset)))
                    })?;
                Ok(serde_json::json!({
                    "applied": true,
                    "profile": normalized_profile,
                    "stream_preset": stream_preset,
                    "config_version": new_version,
                }))
            }
            DevConfigAction::VerifyMigration => {
                let current = self
                    .host
                    .config
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                dev_config_verify_migration(&current)
            }
        }
    }

    fn dev_fault_inject(
        &self,
        kind: DevFaultKind,
        value: Option<f64>,
        duration_ms: Option<u64>,
    ) -> Result<String, McpIpcError> {
        self.require_dev_enabled()?;
        let now_ms = unix_time_ms();
        // Hold `dev_fault_lifecycle` across expiry sweep, extract, restore,
        // and replacement so a concurrent cap replacement can NEVER snapshot
        // an expiring cap as the session's original baseline.
        let lifecycle = self
            .dev_fault_lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = self.sweep_expired_faults_locked(&lifecycle, now_ms);
        match kind {
            DevFaultKind::IdrRequest => {
                let sessions = self.active_sessions();
                let mut requested_ids = Vec::with_capacity(sessions.len());
                for session in &sessions {
                    session.request_idr();
                    requested_ids.push(session.launch.id.clone());
                }
                let snapshot = {
                    let mut faults = self
                        .dev_faults
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    faults.idr_requests_injected = faults.idr_requests_injected.saturating_add(1);
                    faults.to_json()
                };
                Ok(serde_json::json!({
                    "applied": true,
                    "kind": "idr_request",
                    "active_session": !requested_ids.is_empty(),
                    "session_ids": requested_ids,
                    "faults": snapshot,
                })
                .to_string())
            }
            DevFaultKind::BandwidthCapKbps => {
                let sessions = self.active_sessions();
                let (cap_kbps, expires_at_ms, snapshot) = {
                    let mut faults = self
                        .dev_faults
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let (cap_kbps, expires_at_ms) =
                        faults.set_bandwidth_cap_kbps(value, duration_ms, now_ms)?;
                    for session in &sessions {
                        if let Some(existing) =
                            faults.saved_session_bitrates.get_mut(&session.launch.id)
                        {
                            session.update_dev_bandwidth_cap(existing, cap_kbps);
                        } else {
                            let snap = session.apply_dev_bandwidth_cap(cap_kbps);
                            faults
                                .saved_session_bitrates
                                .insert(session.launch.id.clone(), snap);
                        }
                    }
                    (cap_kbps, expires_at_ms, faults.to_json())
                };
                Ok(serde_json::json!({
                    "applied": true,
                    "kind": "bandwidth_cap_kbps",
                    "bandwidth_cap_kbps": cap_kbps,
                    "duration_ms": duration_ms,
                    "bandwidth_cap_expires_at_ms": expires_at_ms,
                    "active_session": !sessions.is_empty(),
                    "faults": snapshot,
                })
                .to_string())
            }
            DevFaultKind::PacketLossPct => Err(McpIpcError::new(
                McpErrorCode::Unsupported,
                "packet_loss_pct fault injection is not implemented on the host UDP transport; supported host faults are idr_request, bandwidth_cap_kbps (with optional duration_ms), and clear_all",
            )),
            DevFaultKind::JitterMs => Err(McpIpcError::new(
                McpErrorCode::Unsupported,
                "jitter_ms fault injection is not implemented on the host UDP transport; supported host faults are idr_request, bandwidth_cap_kbps (with optional duration_ms), and clear_all",
            )),
            DevFaultKind::DisconnectReconnect => Err(McpIpcError::new(
                McpErrorCode::Unsupported,
                "disconnect_reconnect fault injection is not implemented on the host (stopping a stream does not initiate a client reconnect); supported host faults are idr_request, bandwidth_cap_kbps (with optional duration_ms), and clear_all",
            )),
            DevFaultKind::ClearAll => {
                let (saved_bitrates, snapshot) = {
                    let mut faults = self
                        .dev_faults
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let saved = faults.clear_all();
                    (saved, faults.to_json())
                };
                let (restored_sessions, skipped_modified_sessions) =
                    self.restore_bitrate_snapshots(&saved_bitrates);
                Ok(serde_json::json!({
                    "applied": true,
                    "kind": "clear_all",
                    "restored_sessions": restored_sessions,
                    "skipped_modified_sessions": skipped_modified_sessions,
                    "faults": snapshot,
                })
                .to_string())
            }
        }
    }

    fn sweep_expired_faults(&self, now_ms: u64) -> usize {
        let lifecycle = self
            .dev_fault_lifecycle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.sweep_expired_faults_locked(&lifecycle, now_ms)
    }

    fn dev_fault_state(&self) -> Option<serde_json::Value> {
        self.allow_dev.load(Ordering::Acquire).then(|| {
            let lifecycle = self
                .dev_fault_lifecycle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = self.sweep_expired_faults_locked(&lifecycle, unix_time_ms());
            self.dev_faults
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .to_json()
        })
    }

    fn dev_watchdogs(&self) -> WatchdogReport {
        let active_session = self.active_session();
        let has_session = active_session.is_some();
        let retained_monitors = !self
            .host
            .monitors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty();
        let spectator_held = self.has_any_spectator_display();
        let session_virtual = active_session
            .as_deref()
            .is_some_and(Self::session_uses_virtual_display);
        let orphaned_app_display = !has_session
            && self
                .host
                .app_display
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .values()
                .any(|(ready, _)| !ready.kept_for_reconnect() && ready.active_streams() == 0);
        let audio_route_active = self
            .host
            .app_audio
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some();
        WatchdogReport {
            virtual_display_active: retained_monitors || spectator_held || session_virtual,
            virtual_display_orphaned: orphaned_app_display,
            audio_route_active,
            audio_restored_cleanly: !audio_route_active || has_session,
            held_keys_count: 0,
            held_buttons_count: 0,
            agent_watchdog_ok: self.watchdog_swept.load(Ordering::Acquire)
                && !self.host.stop.load(Ordering::Acquire),
        }
    }
}

enum BridgeServerHandle {
    #[cfg(unix)]
    Unix(butterpollo_session::mcp_bridge::UnixMcpBridgeServer),
    #[cfg(windows)]
    WindowsPipe(windows_pipe::WindowsNamedPipeMcpServer),
}

impl BridgeServerHandle {
    fn shutdown(self) {
        match self {
            #[cfg(unix)]
            Self::Unix(server) => server.shutdown(),
            #[cfg(windows)]
            Self::WindowsPipe(server) => server.shutdown(),
        }
    }
}

#[derive(Default)]
struct HotkeyWatcherState {
    registered_spec: Option<String>,
    #[cfg(windows)]
    handle: Option<windows_hotkey::PanicHotkeyHandle>,
}

#[derive(Default)]
struct RawInputWatcherState {
    #[cfg(windows)]
    subscription: Option<butterpollo_win_io::local_input::RawInputSubscription>,
}

/// High-level host stream wrapper around [`HostMcpDispatcher`] and its local
/// IPC server handle.
pub struct StreamMcpBridge {
    backend: Arc<StreamMcpBackend>,
    dispatcher: Arc<HostMcpDispatcher>,
    server: Mutex<Option<BridgeServerHandle>>,
    endpoint: String,
    watchdog_stop: Arc<AtomicBool>,
    watchdog_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    server_running: AtomicBool,
    panic_hotkey: HotkeyLivenessTracker,
    raw_input_watcher_active: Arc<AtomicBool>,
    hotkey_watcher: Mutex<HotkeyWatcherState>,
    raw_input_watcher: Mutex<RawInputWatcherState>,
}

impl StreamMcpBridge {
    /// Creates a bridge with explicit guard configuration and dev-profile opt-in.
    /// When `allow_dev` is `true`, enables the opt-in tracing ring buffer in
    /// [`crate::logging`].
    pub fn new(host: Arc<Host>, config: AgentGuardConfig, allow_dev: bool) -> Self {
        if allow_dev {
            logging::set_dev_log_ring_enabled(true);
        }
        let endpoint = default_host_endpoint();
        let backend = Arc::new(StreamMcpBackend::new(host));
        backend.set_runtime_metadata(endpoint.clone(), allow_dev);
        let dispatcher = Arc::new(HostMcpDispatcher::new(
            config,
            Arc::clone(&backend) as Arc<dyn HostMcpBackend>,
            allow_dev,
        ));
        Self {
            backend,
            dispatcher,
            server: Mutex::new(None),
            endpoint,
            watchdog_stop: Arc::new(AtomicBool::new(false)),
            watchdog_thread: Mutex::new(None),
            server_running: AtomicBool::new(false),
            panic_hotkey: HotkeyLivenessTracker::new(),
            raw_input_watcher_active: Arc::new(AtomicBool::new(false)),
            hotkey_watcher: Mutex::new(HotkeyWatcherState::default()),
            raw_input_watcher: Mutex::new(RawInputWatcherState::default()),
        }
    }

    /// Creates a fail-closed bridge (agent control disabled, dev profile disabled,
    /// tracing ring untouched).
    pub fn disabled(host: Arc<Host>) -> Self {
        let endpoint = default_host_endpoint();
        let backend = Arc::new(StreamMcpBackend::new(host));
        backend.set_runtime_metadata(endpoint.clone(), false);
        let dispatcher = Arc::new(HostMcpDispatcher::disabled(
            Arc::clone(&backend) as Arc<dyn HostMcpBackend>
        ));
        Self {
            backend,
            dispatcher,
            server: Mutex::new(None),
            endpoint,
            watchdog_stop: Arc::new(AtomicBool::new(false)),
            watchdog_thread: Mutex::new(None),
            server_running: AtomicBool::new(false),
            panic_hotkey: HotkeyLivenessTracker::new(),
            raw_input_watcher_active: Arc::new(AtomicBool::new(false)),
            hotkey_watcher: Mutex::new(HotkeyWatcherState::default()),
            raw_input_watcher: Mutex::new(RawInputWatcherState::default()),
        }
    }

    /// Starts the platform-appropriate local IPC server (owner-only Windows
    /// named pipe or `0700`/`0600` Unix domain socket), shared Windows Raw
    /// Input subscription, global panic hotkey listener, and watchdog sweep
    /// thread.
    pub fn start_server(
        host: Arc<Host>,
        config: AgentGuardConfig,
        allow_dev: bool,
        endpoint_override: Option<std::path::PathBuf>,
    ) -> Result<Arc<Self>, McpIpcError> {
        let resolved_endpoint = endpoint_override
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(default_host_endpoint);
        if allow_dev {
            logging::set_dev_log_ring_enabled(true);
        }
        let hotkey_enabled = config.enabled;
        let panic_hotkey = config.panic_hotkey.clone();
        let backend = Arc::new(StreamMcpBackend::new(Arc::clone(&host)));
        backend.set_runtime_metadata(resolved_endpoint.clone(), allow_dev);
        // Require a healthy Windows physical-input Raw Input subscription
        // before activating agent control on the live host server.
        backend.physical_input_monitor.set_enforced(cfg!(windows));
        let dispatcher = Arc::new(HostMcpDispatcher::new(
            config,
            Arc::clone(&backend) as Arc<dyn HostMcpBackend>,
            allow_dev,
        ));

        #[cfg(windows)]
        let server_handle = {
            let server = windows_pipe::WindowsNamedPipeMcpServer::bind(
                &resolved_endpoint,
                Arc::clone(&dispatcher),
            )?;
            BridgeServerHandle::WindowsPipe(server)
        };
        #[cfg(unix)]
        let server_handle = {
            let server = butterpollo_session::mcp_bridge::UnixMcpBridgeServer::bind(
                &resolved_endpoint,
                Arc::clone(&dispatcher),
            )
            .map_err(|err| {
                McpIpcError::new(
                    McpErrorCode::Internal,
                    format!("failed to bind host MCP Unix socket {resolved_endpoint}: {err}"),
                )
            })?;
            BridgeServerHandle::Unix(server)
        };

        let watchdog_stop = Arc::new(AtomicBool::new(false));
        let bridge = Arc::new(Self {
            backend,
            dispatcher,
            server: Mutex::new(Some(server_handle)),
            endpoint: resolved_endpoint.clone(),
            watchdog_stop: Arc::clone(&watchdog_stop),
            watchdog_thread: Mutex::new(None),
            server_running: AtomicBool::new(true),
            panic_hotkey: HotkeyLivenessTracker::new(),
            raw_input_watcher_active: Arc::new(AtomicBool::new(false)),
            hotkey_watcher: Mutex::new(HotkeyWatcherState::default()),
            raw_input_watcher: Mutex::new(RawInputWatcherState::default()),
        });
        bridge.sync_watchers(hotkey_enabled, &panic_hotkey);

        let weak_bridge = Arc::downgrade(&bridge);
        let watchdog_thread = std::thread::Builder::new()
            .name("rubylight-mcp-watchdog".to_owned())
            .spawn(move || {
                let mut retry_ticks: u32 = 0;
                while !watchdog_stop.load(Ordering::Acquire) {
                    let Some(live) = weak_bridge.upgrade() else {
                        break;
                    };
                    let now = unix_time_ms();
                    let _ = live.dispatcher.sweep_watchdog(now);
                    live.backend.mark_watchdog_sweep();
                    let cfg = live.dispatcher.config();
                    if cfg.enabled && live.server_running.load(Ordering::Acquire) {
                        if !live.backend.physical_input_monitor_healthy() {
                            live.raw_input_watcher_active
                                .store(false, Ordering::Release);
                            let _ = live.dispatcher.on_physical_input_monitor_unhealthy(now);
                        }
                        retry_ticks = retry_ticks.wrapping_add(1);
                        if retry_ticks >= 20 {
                            retry_ticks = 0;
                            if !live.raw_input_watcher_active() || !live.panic_hotkey_registered() {
                                live.sync_watchers(true, &cfg.panic_hotkey);
                            }
                        }
                    } else {
                        retry_ticks = 0;
                    }
                    drop(live);
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            })
            .ok();
        *bridge
            .watchdog_thread
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = watchdog_thread;

        install_bridge(&host, Arc::clone(&bridge));
        tracing::info!(
            endpoint = %resolved_endpoint,
            allow_dev,
            panic_hotkey_registered = bridge.panic_hotkey_registered(),
            raw_input_watcher_active = bridge.raw_input_watcher_active(),
            "host MCP bridge started"
        );
        Ok(bridge)
    }

    /// Synchronizes the shared Windows Raw Input subscription and the global
    /// panic hotkey independently so failure of either never suppresses retries
    /// of the other.
    fn sync_watchers(&self, enabled: bool, spec: &str) {
        self.sync_raw_input_watcher(enabled);
        self.sync_panic_hotkey_only(enabled, spec);
    }

    fn sync_raw_input_watcher(&self, enabled: bool) {
        #[cfg(windows)]
        {
            let mut state = self
                .raw_input_watcher
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !enabled {
                state.subscription.take();
                self.backend.physical_input_monitor.detach_unhealthy();
                self.raw_input_watcher_active
                    .store(false, Ordering::Release);
                return;
            }
            let alive = state
                .subscription
                .as_ref()
                .is_some_and(|sub| sub.is_alive());
            let plan = plan_watcher_sync(true, None, None, true, alive);
            if !plan.retry_raw_input {
                let healthy = state
                    .subscription
                    .as_ref()
                    .is_some_and(|sub| sub.is_healthy());
                self.raw_input_watcher_active
                    .store(healthy, Ordering::Release);
                return;
            }

            // Previous subscription missing or exited unexpectedly: drop and re-subscribe
            // to the single process-wide Raw Input hub without disturbing PanicHotkeyHandle.
            state.subscription.take();
            self.backend.physical_input_monitor.detach_unhealthy();
            self.raw_input_watcher_active
                .store(false, Ordering::Release);

            let human_dispatcher = Arc::clone(&self.dispatcher);
            let unhealthy_dispatcher = Arc::clone(&self.dispatcher);
            let raw_active_flag = Arc::clone(&self.raw_input_watcher_active);
            match butterpollo_win_io::local_input::subscribe_raw_input_monitored(
                move |packet| {
                    use butterpollo_win_io::local_input::RawInputPacket;
                    let event = match packet {
                        RawInputPacket::Mouse {
                            has_device,
                            button_flags,
                            last_x,
                            last_y,
                            extra_info,
                            ..
                        } => RawInputEvent::Mouse {
                            has_device,
                            button_flags,
                            last_x,
                            last_y,
                            extra_info,
                        },
                        RawInputPacket::Keyboard {
                            has_device,
                            vkey,
                            flags,
                            extra_info,
                            ..
                        } => RawInputEvent::Keyboard {
                            has_device,
                            vkey,
                            flags,
                            extra_info,
                        },
                    };
                    if is_physical_human_raw_input(event) {
                        let _ = human_dispatcher.note_human_input(unix_time_ms());
                    }
                },
                move || {
                    raw_active_flag.store(false, Ordering::Release);
                    tracing::warn!(
                        "shared Windows Raw Input hub lost registration or exited; revoking active MCP agent control"
                    );
                    let _ =
                        unhealthy_dispatcher.on_physical_input_monitor_unhealthy(unix_time_ms());
                },
            ) {
                Ok(sub) => {
                    let healthy = sub.is_healthy();
                    self.backend.physical_input_monitor.attach_subscription(
                        sub.health_flag(),
                        sub.alive_flag(),
                        healthy,
                    );
                    self.raw_input_watcher_active
                        .store(healthy, Ordering::Release);
                    state.subscription = Some(sub);
                    tracing::info!(
                        healthy,
                        "subscribed MCP bridge to shared Windows Raw Input hub"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        "failed to subscribe MCP bridge to shared Windows Raw Input hub; agent control will fail closed until retry succeeds"
                    );
                    self.backend.physical_input_monitor.detach_unhealthy();
                    self.raw_input_watcher_active
                        .store(false, Ordering::Release);
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (enabled, &self.raw_input_watcher);
            self.raw_input_watcher_active
                .store(false, Ordering::Release);
        }
    }

    fn sync_panic_hotkey_only(&self, enabled: bool, spec: &str) {
        let desired_spec = enabled
            .then(|| spec.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut state = self
            .hotkey_watcher
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !enabled || desired_spec.is_none() {
            #[cfg(windows)]
            {
                state.handle.take();
            }
            state.registered_spec = None;
            self.panic_hotkey.clear();
            return;
        }
        #[cfg(windows)]
        {
            let alive = state.handle.as_ref().is_some_and(|h| h.is_alive());
            let plan = plan_watcher_sync(
                true,
                desired_spec.as_deref(),
                state.registered_spec.as_deref(),
                alive,
                true,
            );
            if !plan.retry_hotkey {
                if let Some(ref handle) = state.handle {
                    self.panic_hotkey.attach(handle.alive_flag());
                }
                return;
            }
            state.handle.take();
            state.registered_spec = None;
            self.panic_hotkey.clear();

            if let Some(ref hotkey_spec) = desired_spec {
                let takeover_dispatcher = Arc::clone(&self.dispatcher);
                let handle = windows_hotkey::PanicHotkeyHandle::register(
                    hotkey_spec,
                    Arc::new(move || {
                        let _ = takeover_dispatcher.trigger_panic_kill_switch(unix_time_ms());
                    }),
                );
                if let Some(handle) = handle.filter(|h| h.is_alive()) {
                    self.panic_hotkey.attach(handle.alive_flag());
                    state.registered_spec = Some(hotkey_spec.clone());
                    state.handle = Some(handle);
                } else {
                    self.panic_hotkey.clear();
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (
                &desired_spec,
                plan_watcher_sync(
                    enabled,
                    desired_spec.as_deref(),
                    state.registered_spec.as_deref(),
                    false,
                    false,
                ),
            );
            state.registered_spec = None;
            self.panic_hotkey.clear();
        }
    }

    /// Returns whether the configured global panic shortcut (e.g. `Ctrl+Alt+Esc`)
    /// is currently registered with the OS and its worker thread is still alive.
    pub fn panic_hotkey_registered(&self) -> bool {
        self.panic_hotkey.is_registered()
    }

    /// Returns whether the Windows physical mouse/keyboard Raw Input preemption
    /// watcher is currently active and healthy.
    pub fn raw_input_watcher_active(&self) -> bool {
        self.raw_input_watcher_active.load(Ordering::Acquire)
            && self.backend.physical_input_monitor_healthy()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn set_panic_hotkey_registered_for_test(&self, registered: bool) {
        self.panic_hotkey.set_registered_for_test(registered);
    }

    /// Returns the resolved IPC endpoint path (pipe or Unix socket).
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Updates guardrail configuration live, releasing held inputs and spectator
    /// lease if disabled and re-syncing watchers independently when running.
    pub fn update_config(&self, config: AgentGuardConfig) -> HeldRelease {
        let enabled = config.enabled;
        let panic_hotkey = config.panic_hotkey.clone();
        let held = self.dispatcher.update_config(config);
        if self.server_running.load(Ordering::Acquire) {
            self.sync_watchers(enabled, &panic_hotkey);
        }
        held
    }

    /// Returns the underlying portable [`HostMcpDispatcher`].
    pub fn dispatcher(&self) -> &Arc<HostMcpDispatcher> {
        &self.dispatcher
    }

    /// Returns a lightweight safety HUD snapshot for the Host Web Console.
    pub fn hud_snapshot(&self, now_ms: u64) -> AgentHudSnapshot {
        self.dispatcher.hud_snapshot(now_ms)
    }

    /// Records human input and immediately releases any preempted agent inputs.
    pub fn note_human_input(&self, now_ms: u64) -> Option<HeldRelease> {
        self.dispatcher.note_human_input(now_ms)
    }

    /// Immediately takes over control for the local human operator: releases
    /// held inputs, drops any spectator lease, kills agent control, and
    /// interrupts [`crate::workstation::WorkstationRuntime`] when present.
    pub fn human_takeover(&self, now_ms: u64) -> HeldRelease {
        self.trigger_panic_kill_switch(now_ms)
    }

    /// Triggers the panic kill switch, releasing held inputs and interrupting
    /// [`crate::workstation::WorkstationRuntime`] when present.
    pub fn trigger_panic_kill_switch(&self, now_ms: u64) -> HeldRelease {
        self.dispatcher.trigger_panic_kill_switch(now_ms)
    }

    /// Approves a pending agent control request from the trusted local UI.
    pub fn approve_local(&self, now_ms: u64) -> Result<AgentState, McpIpcError> {
        self.dispatcher.approve_local(now_ms)
    }

    /// Denies a pending or active agent session from the trusted local UI.
    pub fn deny_local(&self, now_ms: u64) -> HeldRelease {
        self.dispatcher.deny_local(now_ms)
    }

    /// Resets the panic kill switch from the trusted local UI.
    pub fn reset_kill_local(&self) {
        self.dispatcher.reset_kill_local();
    }

    /// Reads live lock-free telemetry from the active session (or zeroes when idle).
    pub fn telemetry(&self) -> TelemetrySnapshot {
        self.backend.telemetry()
    }

    /// Reads recent log entries from the opt-in developer log ring.
    pub fn logs(
        &self,
        level: Option<&str>,
        target_prefix: Option<&str>,
        limit: usize,
    ) -> Vec<DevLogEntry> {
        logging::tail_dev_logs(level, target_prefix, limit)
    }

    /// Cleanly stops the IPC server, global panic hotkey, shared Raw Input
    /// subscription, watchdog thread, and any held spectator lease.
    pub fn shutdown(&self) {
        self.server_running.store(false, Ordering::Release);
        self.watchdog_stop.store(true, Ordering::Release);
        self.panic_hotkey.clear();
        self.raw_input_watcher_active
            .store(false, Ordering::Release);
        if let Some(join) = self
            .watchdog_thread
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            && join.thread().id() != std::thread::current().id()
        {
            let _ = join.join();
        }
        {
            let mut hk = self
                .hotkey_watcher
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            hk.registered_spec = None;
            #[cfg(windows)]
            {
                hk.handle.take();
            }
        }
        #[cfg(windows)]
        {
            self.raw_input_watcher
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .subscription
                .take();
        }
        self.backend.physical_input_monitor.detach_unhealthy();
        if let Some(handle) = self
            .server
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            handle.shutdown();
        }
        self.backend.clear_active_faults();
        let _ = self.dispatcher.on_client_disconnect(unix_time_ms());
        self.backend.drop_spectator_lease(None);
    }
}

impl Drop for StreamMcpBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn codec_name(codec: u8) -> &'static str {
    match codec {
        0 => "h264",
        1 => "hevc",
        2 => "av1",
        3 => "pyrowave",
        _ => "unknown",
    }
}

/// Safe Win32 GDI screen capture (`GetDC` -> `CreateCompatibleDC` -> top-down
/// 32-bit `CreateDIBSection` -> `BitBlt(SRCCOPY | CAPTUREBLT)` -> RGBA8) and
/// monitor bounds resolution with strict RAII drop guards so zero GDI handles
/// can ever leak and zero DXGI/encoder contention occurs.
#[cfg(windows)]
mod windows_capture {
    use std::ffi::c_void;

    use butterpollo_session::mcp_bridge::{DesktopRect, bgra_to_rgba_opaque};
    use rubylight_native_api::mcp_ipc::{McpErrorCode, McpIpcError};

    const BI_RGB: u32 = 0;
    const DIB_RGB_COLORS: u32 = 0;
    const SRCCOPY: u32 = 0x00CC_0020;
    const CAPTUREBLT: u32 = 0x4000_0000;
    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;
    const MONITORINFOF_PRIMARY: u32 = 0x0000_0001;
    const CCHDEVICENAME: usize = 32;
    const HGDI_ERROR: *mut c_void = -1isize as *mut c_void;
    const MAX_CAPTURE_DIM: u32 = 16_384;

    #[derive(Clone, Debug)]
    pub(super) struct ResolvedMonitor {
        pub(super) rect: DesktopRect,
        pub(super) dpi_scale_pct: u32,
        pub(super) hmonitor: Option<usize>,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    #[allow(dead_code, reason = "Win32 MONITORINFOEXW FFI layout")]
    struct MonitorInfoExW {
        cb_size: u32,
        rc_monitor: Rect,
        rc_work: Rect,
        dw_flags: u32,
        sz_device: [u16; CCHDEVICENAME],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code, reason = "Win32 BITMAPINFOHEADER FFI layout")]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    #[allow(dead_code, reason = "Win32 RGBQUAD FFI layout")]
    struct RgbQuad {
        rgb_blue: u8,
        rgb_green: u8,
        rgb_red: u8,
        rgb_reserved: u8,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code, reason = "Win32 BITMAPINFO FFI layout")]
    struct BitmapInfo {
        bmi_header: BitmapInfoHeader,
        bmi_colors: [RgbQuad; 1],
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDC(h_wnd: *mut c_void) -> *mut c_void;
        fn ReleaseDC(h_wnd: *mut c_void, h_dc: *mut c_void) -> i32;
        fn GetSystemMetrics(n_index: i32) -> i32;
        fn EnumDisplayMonitors(
            hdc: *mut c_void,
            lprc_clip: *const Rect,
            lpfn_enum: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut Rect, isize) -> i32,
            dw_data: isize,
        ) -> i32;
        fn GetMonitorInfoW(h_monitor: *mut c_void, lpmi: *mut MonitorInfoExW) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
        fn DeleteDC(hdc: *mut c_void) -> i32;
        fn CreateDIBSection(
            hdc: *mut c_void,
            pbmi: *const BitmapInfo,
            usage: u32,
            ppv_bits: *mut *mut c_void,
            h_section: *mut c_void,
            offset: u32,
        ) -> *mut c_void;
        fn SelectObject(hdc: *mut c_void, h: *mut c_void) -> *mut c_void;
        fn DeleteObject(ho: *mut c_void) -> i32;
        fn BitBlt(
            hdc: *mut c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            hdc_src: *mut c_void,
            x1: i32,
            y1: i32,
            rop: u32,
        ) -> i32;
        fn GdiFlush() -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLastError() -> u32;
    }

    struct GdiMonitor {
        hmonitor: usize,
        device_name: String,
        rect: DesktopRect,
        primary: bool,
    }

    unsafe extern "system" fn enum_monitor_proc(
        h_monitor: *mut c_void,
        _hdc: *mut c_void,
        _rect: *mut Rect,
        dw_data: isize,
    ) -> i32 {
        let mut info = MonitorInfoExW {
            cb_size: std::mem::size_of::<MonitorInfoExW>() as u32,
            rc_monitor: Rect::default(),
            rc_work: Rect::default(),
            dw_flags: 0,
            sz_device: [0u16; CCHDEVICENAME],
        };
        // SAFETY: `h_monitor` is supplied by Windows during `EnumDisplayMonitors`,
        // and `info` has `cb_size` initialized to `size_of::<MonitorInfoExW>()`.
        let ok = unsafe { GetMonitorInfoW(h_monitor, &mut info) };
        if ok != 0 {
            let width = info.rc_monitor.right.saturating_sub(info.rc_monitor.left);
            let height = info.rc_monitor.bottom.saturating_sub(info.rc_monitor.top);
            if width > 0 && height > 0 {
                let end = info
                    .sz_device
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(info.sz_device.len());
                let device_name = String::from_utf16_lossy(&info.sz_device[..end]);
                // SAFETY: `dw_data` points to the live `Vec<GdiMonitor>` stack local
                // in `enumerate_gdi_monitors` for the duration of `EnumDisplayMonitors`.
                let out = unsafe { &mut *(dw_data as *mut Vec<GdiMonitor>) };
                out.push(GdiMonitor {
                    hmonitor: h_monitor as usize,
                    device_name,
                    rect: DesktopRect {
                        left: info.rc_monitor.left,
                        top: info.rc_monitor.top,
                        width: width as u32,
                        height: height as u32,
                    },
                    primary: (info.dw_flags & MONITORINFOF_PRIMARY) != 0,
                });
            }
        }
        1
    }

    fn enumerate_gdi_monitors() -> Vec<GdiMonitor> {
        let mut monitors: Vec<GdiMonitor> = Vec::new();
        let data = (&raw mut monitors) as isize;
        // SAFETY: `enum_monitor_proc` runs synchronously inside `EnumDisplayMonitors`
        // while `monitors` remains pinned on this stack frame.
        unsafe {
            let _ = EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                enum_monitor_proc,
                data,
            );
        }
        monitors
    }

    fn resolve_hmonitor_for_rect(
        gdi: &[GdiMonitor],
        display_id: Option<&str>,
        rect: DesktopRect,
    ) -> Option<usize> {
        if let Some(id) = display_id
            && let Some(m) = gdi.iter().find(|m| m.device_name.eq_ignore_ascii_case(id))
            && m.hmonitor != 0
        {
            return Some(m.hmonitor);
        }
        if let Some(m) = gdi.iter().find(|m| m.rect == rect)
            && m.hmonitor != 0
        {
            return Some(m.hmonitor);
        }
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW as WinGetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO,
            MonitorFromRect,
        };
        let win_rect = RECT {
            left: rect.left,
            top: rect.top,
            right: i32::try_from(rect.right()).ok()?,
            bottom: i32::try_from(rect.bottom()).ok()?,
        };
        // SAFETY: `win_rect` is a valid stack `RECT` and `MONITOR_DEFAULTTONULL` returns null on miss.
        let hmon = unsafe { MonitorFromRect(&win_rect, MONITOR_DEFAULTTONULL) };
        if hmon.is_invalid() || hmon.0.is_null() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `hmon` is valid and `info.cbSize` is set to `size_of::<MONITORINFO>()`.
        if !unsafe { WinGetMonitorInfoW(hmon, &mut info) }.as_bool() {
            return None;
        }
        let matches_exact = info.rcMonitor.left == win_rect.left
            && info.rcMonitor.top == win_rect.top
            && info.rcMonitor.right == win_rect.right
            && info.rcMonitor.bottom == win_rect.bottom;
        matches_exact.then_some(hmon.0 as usize)
    }

    /// Strict GDI `HMONITOR` lookup for an already DisplayConfig-verified
    /// isolated spectator display. Requires a unique GDI monitor matching BOTH
    /// `display_id` (`szDevice`) AND the exact DisplayConfig `rect` — never
    /// falls back to a name-only or different-rect monitor.
    pub(super) fn resolve_hmonitor_for_spectator(
        display_id: &str,
        rect: DesktopRect,
    ) -> Option<usize> {
        if display_id.trim().is_empty() || rect.width == 0 || rect.height == 0 {
            return None;
        }
        let gdi = enumerate_gdi_monitors();
        let mut matches = gdi.iter().filter(|m| {
            m.device_name.eq_ignore_ascii_case(display_id) && m.rect == rect && m.hmonitor != 0
        });
        let found = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some(found.hmonitor)
    }

    /// Resolves a non-spectator stream display by ID/name.
    /// Returns `None` if that exact display cannot be found — never falls back.
    pub(super) fn resolve_monitor_by_id(display_id: &str) -> Option<ResolvedMonitor> {
        if display_id.trim().is_empty() {
            return None;
        }
        let gdi = enumerate_gdi_monitors();
        if let Ok(monitors) = butterpollo_win_display::display::monitors() {
            let placed = butterpollo_win_display::display::placed(&monitors);
            if let Some(found) = placed.into_iter().find_map(|p| {
                if !p.monitor.matches(display_id) {
                    return None;
                }
                let g = p.geometry?;
                if g.width == 0 || g.height == 0 {
                    return None;
                }
                let rect = DesktopRect {
                    left: g.x,
                    top: g.y,
                    width: g.width,
                    height: g.height,
                };
                let hmonitor = resolve_hmonitor_for_rect(&gdi, Some(display_id), rect);
                Some(ResolvedMonitor {
                    rect,
                    dpi_scale_pct: g.scale.unwrap_or(100),
                    hmonitor,
                })
            }) {
                return Some(found);
            }
        }
        gdi.into_iter().find_map(|m| {
            m.device_name
                .eq_ignore_ascii_case(display_id)
                .then(|| ResolvedMonitor {
                    rect: m.rect,
                    dpi_scale_pct: butterpollo_win_display::display::output_scale(&m.device_name)
                        .unwrap_or(100),
                    hmonitor: (m.hmonitor != 0).then_some(m.hmonitor),
                })
        })
    }

    /// Verifies that the active foreground window is on the isolated spectator
    /// display's `HMONITOR` before allowing keyboard injection (fail closed).
    pub(super) fn verify_foreground_on_spectator(
        spectator_id: &str,
        monitor: &ResolvedMonitor,
    ) -> Result<(), McpIpcError> {
        use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromWindow};
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

        // SAFETY: `GetForegroundWindow` has no preconditions and returns null if unfocused.
        let fg = unsafe { GetForegroundWindow() };
        let fg_hwnd = (!fg.is_invalid() && !fg.0.is_null()).then_some(fg.0 as usize);
        let fg_hmonitor = fg_hwnd.and_then(|_| {
            // SAFETY: `fg` is a non-null HWND returned by `GetForegroundWindow`.
            let mon = unsafe { MonitorFromWindow(fg, MONITOR_DEFAULTTONULL) };
            (!mon.is_invalid() && !mon.0.is_null()).then_some(mon.0 as usize)
        });
        super::check_spectator_foreground_monitor(
            spectator_id,
            monitor.hmonitor,
            fg_hwnd,
            fg_hmonitor,
        )
    }

    /// Queries the current Win32 virtual-desktop pointer coordinates.
    pub(super) fn cursor_pos() -> Option<(i32, i32)> {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

        let mut pt = POINT::default();
        // SAFETY: `pt` is a valid writable `POINT` stack local.
        unsafe { GetCursorPos(&mut pt) }.ok()?;
        Some((pt.x, pt.y))
    }

    /// Resolves the active stream display (if provided and present) or the primary monitor.
    pub(super) fn resolve_active_or_primary_monitor(
        active_output: Option<&str>,
    ) -> Option<ResolvedMonitor> {
        if let Some(output) = active_output
            && let Some(mon) = resolve_monitor_by_id(output)
        {
            return Some(mon);
        }
        let gdi = enumerate_gdi_monitors();
        if let Ok(monitors) = butterpollo_win_display::display::monitors() {
            let placed = butterpollo_win_display::display::placed(&monitors);
            let pick = placed
                .iter()
                .find(|p| p.monitor.primary && p.geometry.is_some())
                .or_else(|| placed.iter().find(|p| p.geometry.is_some()));
            if let Some(p) = pick
                && let Some(g) = p.geometry
                && g.width > 0
                && g.height > 0
            {
                let rect = DesktopRect {
                    left: g.x,
                    top: g.y,
                    width: g.width,
                    height: g.height,
                };
                let hmonitor = resolve_hmonitor_for_rect(&gdi, None, rect);
                return Some(ResolvedMonitor {
                    rect,
                    dpi_scale_pct: g.scale.unwrap_or(100),
                    hmonitor,
                });
            }
        }
        if let Some(m) = gdi.iter().find(|m| m.primary).or_else(|| gdi.first()) {
            return Some(ResolvedMonitor {
                rect: m.rect,
                dpi_scale_pct: butterpollo_win_display::display::output_scale(&m.device_name)
                    .unwrap_or(100),
                hmonitor: (m.hmonitor != 0).then_some(m.hmonitor),
            });
        }
        // SAFETY: `GetSystemMetrics` reads read-only display dimensions without pointers.
        let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        if cx > 0 && cy > 0 {
            Some(ResolvedMonitor {
                rect: DesktopRect {
                    left: 0,
                    top: 0,
                    width: cx as u32,
                    height: cy as u32,
                },
                dpi_scale_pct: 100,
                hmonitor: None,
            })
        } else {
            None
        }
    }

    struct ScreenDc(*mut c_void);

    impl ScreenDc {
        fn acquire() -> Result<Self, McpIpcError> {
            // SAFETY: `GetDC(null)` acquires the virtual desktop display DC; released in `Drop`.
            let hdc = unsafe { GetDC(std::ptr::null_mut()) };
            if hdc.is_null() {
                // SAFETY: `GetLastError` reads thread-local error state.
                let err = unsafe { GetLastError() };
                return Err(McpIpcError::new(
                    McpErrorCode::Internal,
                    format!("GetDC(NULL) failed with Win32 error {err}"),
                ));
            }
            Ok(Self(hdc))
        }
    }

    impl Drop for ScreenDc {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was returned by `GetDC(NULL)` and is released exactly once.
                unsafe {
                    let _ = ReleaseDC(std::ptr::null_mut(), self.0);
                }
            }
        }
    }

    struct MemoryDc(*mut c_void);

    impl MemoryDc {
        fn create(reference: *mut c_void) -> Result<Self, McpIpcError> {
            // SAFETY: `reference` is a live display DC; returned DC is deleted in `Drop`.
            let hdc = unsafe { CreateCompatibleDC(reference) };
            if hdc.is_null() {
                // SAFETY: `GetLastError` reads thread-local error state.
                let err = unsafe { GetLastError() };
                return Err(McpIpcError::new(
                    McpErrorCode::Internal,
                    format!("CreateCompatibleDC failed with Win32 error {err}"),
                ));
            }
            Ok(Self(hdc))
        }
    }

    impl Drop for MemoryDc {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was created by `CreateCompatibleDC` and is deleted once.
                unsafe {
                    let _ = DeleteDC(self.0);
                }
            }
        }
    }

    struct OwnedBitmap(*mut c_void);

    impl OwnedBitmap {
        fn create_top_down_bgra(
            hdc: *mut c_void,
            width: i32,
            height: i32,
        ) -> Result<(Self, *mut c_void), McpIpcError> {
            let bmi = BitmapInfo {
                bmi_header: BitmapInfoHeader {
                    bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    bi_width: width,
                    bi_height: -height, // negative height requests top-down scanline order
                    bi_planes: 1,
                    bi_bit_count: 32,
                    bi_compression: BI_RGB,
                    bi_size_image: 0,
                    bi_x_pels_per_meter: 0,
                    bi_y_pels_per_meter: 0,
                    bi_clr_used: 0,
                    bi_clr_important: 0,
                },
                bmi_colors: [RgbQuad::default()],
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            // SAFETY: `hdc` is live, `bmi` describes a 32-bit BI_RGB top-down DIB,
            // `bits` receives the GDI-owned pixel buffer pointer valid while the HBITMAP lives.
            let hbmp = unsafe {
                CreateDIBSection(
                    hdc,
                    &bmi,
                    DIB_RGB_COLORS,
                    &mut bits,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if hbmp.is_null() || bits.is_null() {
                // SAFETY: `GetLastError` reads thread-local error state.
                let err = unsafe { GetLastError() };
                if !hbmp.is_null() {
                    // SAFETY: Clean up the bitmap if GDI returned a handle without bits.
                    unsafe {
                        let _ = DeleteObject(hbmp);
                    }
                }
                return Err(McpIpcError::new(
                    McpErrorCode::Internal,
                    format!("CreateDIBSection({width}x{height}) failed with Win32 error {err}"),
                ));
            }
            Ok((Self(hbmp), bits))
        }
    }

    impl Drop for OwnedBitmap {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was created by `CreateDIBSection`, has already been
                // deselected by `SelectedObject::drop`, and is deleted once here.
                unsafe {
                    let _ = DeleteObject(self.0);
                }
            }
        }
    }

    struct SelectedObject<'a> {
        hdc: *mut c_void,
        prev: *mut c_void,
        _bitmap: &'a OwnedBitmap,
    }

    impl<'a> SelectedObject<'a> {
        fn select(hdc: *mut c_void, bitmap: &'a OwnedBitmap) -> Result<Self, McpIpcError> {
            // SAFETY: `hdc` is a live memory DC and `bitmap.0` is an unselected DIB section.
            let prev = unsafe { SelectObject(hdc, bitmap.0) };
            if prev.is_null() || prev == HGDI_ERROR {
                // SAFETY: `GetLastError` reads thread-local error state.
                let err = unsafe { GetLastError() };
                return Err(McpIpcError::new(
                    McpErrorCode::Internal,
                    format!("SelectObject(DIB) failed with Win32 error {err}"),
                ));
            }
            Ok(Self {
                hdc,
                prev,
                _bitmap: bitmap,
            })
        }
    }

    impl Drop for SelectedObject<'_> {
        fn drop(&mut self) {
            // SAFETY: Restores the original GDI bitmap into `self.hdc` before
            // `_bitmap` (`OwnedBitmap`) and `MemoryDc` drop.
            unsafe {
                let _ = SelectObject(self.hdc, self.prev);
            }
        }
    }

    /// Captures `rect` from the Windows virtual desktop as opaque RGBA8 pixels.
    pub(super) fn capture_rect_rgba(rect: DesktopRect) -> Result<Vec<u8>, McpIpcError> {
        if rect.width == 0 || rect.height == 0 {
            return Err(McpIpcError::new(
                McpErrorCode::Invalid,
                "capture rectangle dimensions must be nonzero",
            ));
        }
        if rect.width > MAX_CAPTURE_DIM || rect.height > MAX_CAPTURE_DIM {
            return Err(McpIpcError::new(
                McpErrorCode::Invalid,
                format!(
                    "capture rectangle {}x{} exceeds limit {MAX_CAPTURE_DIM}x{MAX_CAPTURE_DIM}",
                    rect.width, rect.height
                ),
            ));
        }
        let byte_len = (rect.width as usize)
            .checked_mul(rect.height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| {
                McpIpcError::new(McpErrorCode::Internal, "capture buffer size overflow")
            })?;
        let width_i32 = i32::try_from(rect.width)
            .map_err(|_| McpIpcError::new(McpErrorCode::Invalid, "capture width overflow"))?;
        let height_i32 = i32::try_from(rect.height)
            .map_err(|_| McpIpcError::new(McpErrorCode::Invalid, "capture height overflow"))?;

        let screen_dc = ScreenDc::acquire()?;
        let mem_dc = MemoryDc::create(screen_dc.0)?;
        let (dib, bits_ptr) = OwnedBitmap::create_top_down_bgra(mem_dc.0, width_i32, height_i32)?;
        let _selected = SelectedObject::select(mem_dc.0, &dib)?;

        // SAFETY: `mem_dc` has the `width_i32 x height_i32` top-down DIB selected and
        // `screen_dc` is the live virtual-desktop DC.
        let blt_ok = unsafe {
            BitBlt(
                mem_dc.0,
                0,
                0,
                width_i32,
                height_i32,
                screen_dc.0,
                rect.left,
                rect.top,
                SRCCOPY | CAPTUREBLT,
            )
        };
        if blt_ok == 0 {
            // SAFETY: `GetLastError` reads thread-local error state.
            let err = unsafe { GetLastError() };
            return Err(McpIpcError::new(
                McpErrorCode::Internal,
                format!(
                    "GDI BitBlt({}, {}, {}x{}) failed with Win32 error {err}",
                    rect.left, rect.top, rect.width, rect.height
                ),
            ));
        }
        // SAFETY: Flush batched GDI operations before reading directly from the DIB buffer.
        unsafe {
            let _ = GdiFlush();
        }
        // SAFETY: `bits_ptr` points to `byte_len` contiguous initialized BGRA8 bytes owned
        // by `dib`, which remains alive and selected until after `bgra_to_rgba_opaque` returns.
        let bgra =
            unsafe { std::slice::from_raw_parts(bits_ptr.cast::<u8>().cast_const(), byte_len) };
        bgra_to_rgba_opaque(bgra)
    }
}

/// Real Win32 `SendInput` injection and held-input release helper for mouse
/// actions (virtual-desktop clamped), UTF-16 Unicode text, key chords with
/// reverse-order unwind on partial failure, and explicit KEYUP / MOUSEUP release.
#[cfg(windows)]
mod windows_input {
    use butterpollo_session::mcp_bridge::{
        DesktopRect, TextKeyEvent, build_hotkey_vks, is_extended_vk,
        map_logical_to_virtual_desktop, vk_from_key_name,
    };
    use rubylight_native_api::mcp_ipc::{
        DisplayGeometry, HeldRelease, McpErrorCode, McpIpcError, MouseActionKind, MouseActionReq,
        MouseButton,
    };

    const INPUT_MOUSE: u32 = 0;
    const INPUT_KEYBOARD: u32 = 1;
    const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
    const KEYEVENTF_KEYUP: u32 = 0x0002;
    const KEYEVENTF_UNICODE: u32 = 0x0004;
    const MOUSEEVENTF_MOVE: u32 = 0x0001;
    const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
    const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
    const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
    const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
    const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
    const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
    const MOUSEEVENTF_XDOWN: u32 = 0x0080;
    const MOUSEEVENTF_XUP: u32 = 0x0100;
    const MOUSEEVENTF_WHEEL: u32 = 0x0800;
    const MOUSEEVENTF_HWHEEL: u32 = 0x1000;
    const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
    const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
    const XBUTTON1: u32 = 0x0001;
    const XBUTTON2: u32 = 0x0002;
    const WHEEL_DELTA: i32 = 120;
    const SM_XVIRTUALSCREEN: i32 = 76;
    const SM_YVIRTUALSCREEN: i32 = 77;
    const SM_CXVIRTUALSCREEN: i32 = 78;
    const SM_CYVIRTUALSCREEN: i32 = 79;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MouseInput {
        dx: i32,
        dy: i32,
        mouse_data: u32,
        dw_flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct KeybdInput {
        w_vk: u16,
        w_scan: u16,
        dw_flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code, reason = "Win32 HARDWAREINPUT FFI layout")]
    struct HardwareInput {
        u_msg: u32,
        w_param_l: u16,
        w_param_h: u16,
    }

    #[repr(C)]
    #[allow(dead_code, reason = "Win32 INPUT union FFI layout")]
    union InputUnion {
        mi: MouseInput,
        ki: KeybdInput,
        hi: HardwareInput,
    }

    #[repr(C)]
    struct Input {
        r#type: u32,
        u: InputUnion,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SendInput(c_inputs: u32, p_inputs: *const Input, cb_size: i32) -> u32;
        fn GetSystemMetrics(n_index: i32) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLastError() -> u32;
    }

    fn mouse_input(dx: i32, dy: i32, mouse_data: u32, dw_flags: u32) -> Input {
        Input {
            r#type: INPUT_MOUSE,
            u: InputUnion {
                mi: MouseInput {
                    dx,
                    dy,
                    mouse_data,
                    dw_flags,
                    time: 0,
                    dw_extra_info: super::AGENT_SENDINPUT_EXTRA_INFO,
                },
            },
        }
    }

    fn mouse_move_abs(abs_x: i32, abs_y: i32) -> Input {
        mouse_input(
            abs_x,
            abs_y,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        )
    }

    fn mouse_button_input(button: MouseButton, down: bool) -> Input {
        let (dw_flags, mouse_data) = match (button, down) {
            (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (MouseButton::X1, true) => (MOUSEEVENTF_XDOWN, XBUTTON1),
            (MouseButton::X1, false) => (MOUSEEVENTF_XUP, XBUTTON1),
            (MouseButton::X2, true) => (MOUSEEVENTF_XDOWN, XBUTTON2),
            (MouseButton::X2, false) => (MOUSEEVENTF_XUP, XBUTTON2),
        };
        mouse_input(0, 0, mouse_data, dw_flags)
    }

    fn key_vk_input(vk: u16, down: bool) -> Input {
        let mut dw_flags = if down { 0 } else { KEYEVENTF_KEYUP };
        if is_extended_vk(vk) {
            dw_flags |= KEYEVENTF_EXTENDEDKEY;
        }
        Input {
            r#type: INPUT_KEYBOARD,
            u: InputUnion {
                ki: KeybdInput {
                    w_vk: vk,
                    w_scan: 0,
                    dw_flags,
                    time: 0,
                    dw_extra_info: super::AGENT_SENDINPUT_EXTRA_INFO,
                },
            },
        }
    }

    fn key_unicode_input(code_unit: u16, down: bool) -> Input {
        let dw_flags = if down {
            KEYEVENTF_UNICODE
        } else {
            KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
        };
        Input {
            r#type: INPUT_KEYBOARD,
            u: InputUnion {
                ki: KeybdInput {
                    w_vk: 0,
                    w_scan: code_unit,
                    dw_flags,
                    time: 0,
                    dw_extra_info: super::AGENT_SENDINPUT_EXTRA_INFO,
                },
            },
        }
    }

    fn text_event_to_input(ev: TextKeyEvent) -> Input {
        match ev {
            TextKeyEvent::VirtualKey { vk, down } => key_vk_input(vk, down),
            TextKeyEvent::Unicode { code_unit, down } => key_unicode_input(code_unit, down),
        }
    }

    fn send_raw(inputs: &[Input]) -> u32 {
        if inputs.is_empty() {
            return 0;
        }
        // SAFETY: `inputs` is a valid contiguous slice of `Input` structs sized
        // identically to Win32 `INPUT`.
        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<Input>() as i32,
            )
        }
    }

    fn send_all(inputs: &[Input], context: &str) -> Result<(), McpIpcError> {
        let expected = inputs.len() as u32;
        let sent = send_raw(inputs);
        if sent < expected {
            // SAFETY: `GetLastError` reads thread-local error state.
            let err = unsafe { GetLastError() };
            return Err(McpIpcError::new(
                McpErrorCode::Internal,
                format!(
                    "{context}: SendInput injected {sent}/{expected} events (Win32 error {err})"
                ),
            ));
        }
        Ok(())
    }

    fn send_click_once(button: MouseButton) -> Result<(), McpIpcError> {
        let pair = [
            mouse_button_input(button, true),
            mouse_button_input(button, false),
        ];
        let sent = send_raw(&pair);
        if sent < 2 {
            // SAFETY: `GetLastError` reads thread-local error state.
            let err = unsafe { GetLastError() };
            if sent == 1 {
                // Button down succeeded while up failed: release best-effort to avoid stuck button.
                let up = [mouse_button_input(button, false)];
                let _ = send_raw(&up);
            }
            return Err(McpIpcError::new(
                McpErrorCode::Internal,
                format!("mouse click SendInput injected {sent}/2 events (Win32 error {err})"),
            ));
        }
        Ok(())
    }

    fn virtual_screen_rect() -> Result<DesktopRect, McpIpcError> {
        // SAFETY: `GetSystemMetrics` reads read-only virtual desktop metrics without pointers.
        let (left, top, width, height) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        if width <= 0 || height <= 0 {
            return Err(McpIpcError::new(
                McpErrorCode::Internal,
                format!("invalid Windows virtual desktop metrics: {width}x{height}"),
            ));
        }
        Ok(DesktopRect {
            left,
            top,
            width: width as u32,
            height: height as u32,
        })
    }

    pub(super) fn send_mouse(
        req: &MouseActionReq,
        geom: &DisplayGeometry,
        monitor: DesktopRect,
        mut pre_step_check: impl FnMut() -> Result<(), McpIpcError>,
    ) -> Result<(), McpIpcError> {
        let virtual_screen = virtual_screen_rect()?;
        let start = match (req.x, req.y) {
            (Some(x), Some(y)) => Some(map_logical_to_virtual_desktop(
                geom,
                x,
                y,
                monitor,
                virtual_screen,
            )?),
            (None, None) => None,
            _ => {
                return Err(McpIpcError::new(
                    McpErrorCode::Invalid,
                    "x and y coordinates must both be provided or both omitted",
                ));
            }
        };
        let button = req.button.unwrap_or(MouseButton::Left);
        pre_step_check()?;

        match req.kind {
            MouseActionKind::Move => {
                let (ax, ay) = start.ok_or_else(|| {
                    McpIpcError::new(McpErrorCode::Invalid, "move requires x and y coordinates")
                })?;
                send_all(&[mouse_move_abs(ax, ay)], "mouse move")
            }
            MouseActionKind::Click => {
                if let Some((ax, ay)) = start {
                    send_all(&[mouse_move_abs(ax, ay)], "mouse click move")?;
                }
                pre_step_check()?;
                send_click_once(button)
            }
            MouseActionKind::DoubleClick => {
                if let Some((ax, ay)) = start {
                    send_all(&[mouse_move_abs(ax, ay)], "mouse double_click move")?;
                }
                pre_step_check()?;
                send_click_once(button)?;
                pre_step_check()?;
                send_click_once(button)
            }
            MouseActionKind::RightClick => {
                if let Some((ax, ay)) = start {
                    send_all(&[mouse_move_abs(ax, ay)], "mouse right_click move")?;
                }
                pre_step_check()?;
                send_click_once(MouseButton::Right)
            }
            MouseActionKind::Down => {
                let mut inputs = Vec::with_capacity(2);
                if let Some((ax, ay)) = start {
                    inputs.push(mouse_move_abs(ax, ay));
                }
                inputs.push(mouse_button_input(button, true));
                send_all(&inputs, "mouse down")
            }
            MouseActionKind::Up => {
                let mut inputs = Vec::with_capacity(2);
                if let Some((ax, ay)) = start {
                    inputs.push(mouse_move_abs(ax, ay));
                }
                inputs.push(mouse_button_input(button, false));
                send_all(&inputs, "mouse up")
            }
            MouseActionKind::Drag => {
                let (sx, sy) = start.ok_or_else(|| {
                    McpIpcError::new(McpErrorCode::Invalid, "drag requires start x and y")
                })?;
                let (ex, ey) = match (req.to_x, req.to_y) {
                    (Some(tx), Some(ty)) => {
                        map_logical_to_virtual_desktop(geom, tx, ty, monitor, virtual_screen)?
                    }
                    _ => {
                        return Err(McpIpcError::new(
                            McpErrorCode::Invalid,
                            "drag requires to_x and to_y coordinates",
                        ));
                    }
                };
                let start_pair = [mouse_move_abs(sx, sy), mouse_button_input(button, true)];
                send_all(&start_pair, "mouse drag start")?;
                if let Err(err) = pre_step_check() {
                    // Release pressed button immediately without moving cursor on preemption.
                    let up = [mouse_button_input(button, false)];
                    let _ = send_raw(&up);
                    return Err(err);
                }
                let end_pair = [mouse_move_abs(ex, ey), mouse_button_input(button, false)];
                let sent_end = send_raw(&end_pair);
                if sent_end < 2 {
                    // SAFETY: `GetLastError` reads thread-local error state.
                    let err = unsafe { GetLastError() };
                    // Always attempt to release the pressed button so drag never leaves it stuck.
                    let up = [mouse_button_input(button, false)];
                    let _ = send_raw(&up);
                    return Err(McpIpcError::new(
                        McpErrorCode::Internal,
                        format!(
                            "mouse drag end SendInput injected {sent_end}/2 events (Win32 error {err})"
                        ),
                    ));
                }
                Ok(())
            }
            MouseActionKind::Scroll => {
                let mut inputs = Vec::with_capacity(3);
                if let Some((ax, ay)) = start {
                    inputs.push(mouse_move_abs(ax, ay));
                }
                if req.scroll_y != 0 {
                    let delta = req.scroll_y.saturating_mul(WHEEL_DELTA) as u32;
                    inputs.push(mouse_input(0, 0, delta, MOUSEEVENTF_WHEEL));
                }
                if req.scroll_x != 0 {
                    let delta = req.scroll_x.saturating_mul(WHEEL_DELTA) as u32;
                    inputs.push(mouse_input(0, 0, delta, MOUSEEVENTF_HWHEEL));
                }
                if inputs.is_empty() {
                    return Ok(());
                }
                send_all(&inputs, "mouse scroll")
            }
        }
    }

    pub(super) fn send_text(
        text: &str,
        pre_chunk_check: impl FnMut() -> Result<(), McpIpcError>,
    ) -> Result<(), McpIpcError> {
        super::send_text_guarded_chunks(
            text,
            super::TEXT_INPUT_CHUNK_SIZE,
            pre_chunk_check,
            |chunk| {
                let inputs: Vec<Input> = chunk.iter().copied().map(text_event_to_input).collect();
                let expected = inputs.len() as u32;
                let sent = send_raw(&inputs);
                if sent < expected {
                    // SAFETY: `GetLastError` reads thread-local error state.
                    let err = unsafe { GetLastError() };
                    // Release only events pressed in `chunk[..sent]` that were not yet released.
                    let mut held: Vec<TextKeyEvent> = Vec::new();
                    for &ev in &chunk[..sent as usize] {
                        if ev.is_down() {
                            held.push(ev);
                        } else if let Some(pos) = held.iter().rposition(|h| match (h, ev) {
                            (
                                TextKeyEvent::VirtualKey { vk: a, .. },
                                TextKeyEvent::VirtualKey { vk: b, .. },
                            ) => *a == b,
                            (
                                TextKeyEvent::Unicode { code_unit: a, .. },
                                TextKeyEvent::Unicode { code_unit: b, .. },
                            ) => *a == b,
                            _ => false,
                        }) {
                            held.remove(pos);
                        }
                    }
                    let cleanup: Vec<Input> = held
                        .into_iter()
                        .rev()
                        .map(|ev| match ev {
                            TextKeyEvent::VirtualKey { vk, .. } => key_vk_input(vk, false),
                            TextKeyEvent::Unicode { code_unit, .. } => {
                                key_unicode_input(code_unit, false)
                            }
                        })
                        .collect();
                    if !cleanup.is_empty() {
                        let _ = send_raw(&cleanup);
                    }
                    return Err(McpIpcError::new(
                        McpErrorCode::Internal,
                        format!(
                            "keyboard text SendInput injected {sent}/{expected} events (Win32 error {err})"
                        ),
                    ));
                }
                Ok(())
            },
        )
    }

    pub(super) fn send_hotkey(keys: &[String]) -> Result<(), McpIpcError> {
        let vks = build_hotkey_vks(keys)?;
        let downs: Vec<Input> = vks.iter().map(|&vk| key_vk_input(vk, true)).collect();
        let sent_down = send_raw(&downs);
        if sent_down < downs.len() as u32 {
            // SAFETY: `GetLastError` reads thread-local error state.
            let err = unsafe { GetLastError() };
            let rollback: Vec<Input> = vks[..sent_down as usize]
                .iter()
                .rev()
                .map(|&vk| key_vk_input(vk, false))
                .collect();
            if !rollback.is_empty() {
                let _ = send_raw(&rollback);
            }
            return Err(McpIpcError::new(
                McpErrorCode::Internal,
                format!(
                    "keyboard hotkey press SendInput injected {sent_down}/{} events (Win32 error {err})",
                    downs.len()
                ),
            ));
        }

        let ups: Vec<Input> = vks
            .iter()
            .rev()
            .map(|&vk| key_vk_input(vk, false))
            .collect();
        let sent_up = send_raw(&ups);
        if sent_up < ups.len() as u32 {
            // SAFETY: `GetLastError` reads thread-local error state.
            let err = unsafe { GetLastError() };
            for remaining in &ups[sent_up as usize..] {
                let _ = send_raw(std::slice::from_ref(remaining));
            }
            return Err(McpIpcError::new(
                McpErrorCode::Internal,
                format!(
                    "keyboard hotkey release SendInput injected {sent_up}/{} events (Win32 error {err})",
                    ups.len()
                ),
            ));
        }
        Ok(())
    }

    pub(super) fn release_inputs(release: &HeldRelease) -> (u32, u32, Vec<String>) {
        let mut inputs = Vec::with_capacity(release.buttons.len() + release.keys.len());
        let mut unmapped_keys = Vec::new();

        for &button in &release.buttons {
            inputs.push(mouse_button_input(button, false));
        }

        for key in &release.keys {
            if let Some(vk) = vk_from_key_name(key) {
                inputs.push(key_vk_input(vk, false));
            } else {
                unmapped_keys.push(key.clone());
            }
        }

        if inputs.is_empty() {
            return (0, 0, unmapped_keys);
        }
        let expected = inputs.len() as u32;
        let sent = send_raw(&inputs);
        (sent, expected, unmapped_keys)
    }
}

/// Real owner-only Windows named-pipe server using `default_host_endpoint()`,
/// `PIPE_REJECT_REMOTE_CLIENTS`, `FILE_FLAG_FIRST_PIPE_INSTANCE`, and a
/// protected DACL restricted to `SYSTEM` and the signed-in user SID.
#[cfg(windows)]
pub mod windows_pipe {
    use super::*;
    use std::ffi::c_void;
    use std::time::{Duration, Instant};

    use rubylight_native_api::mcp_ipc::{MAX_IPC_REQUEST_BYTES, McpIpcResponse};

    /// Dedicated legacy prefix retained for compatibility probes.
    pub const MCP_PIPE_PREFIX: &str = r"\\.\pipe\Rubylight.Mcp.";

    const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;
    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
    const PIPE_NOWAIT: u32 = 0x0000_0001;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
    const SDDL_REVISION_1: u32 = 1;
    const ERROR_BROKEN_PIPE: u32 = 109;
    const ERROR_NO_DATA: u32 = 232;
    const ERROR_PIPE_CONNECTED: u32 = 535;
    const ERROR_PIPE_LISTENING: u32 = 536;
    const ERROR_PIPE_NOT_CONNECTED: u32 = 233;
    const PIPE_BUFFER_BYTES: u32 = 64 * 1024;
    const MAX_PIPE_INSTANCES: u32 = 8;
    const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(15);
    const CLIENT_POLL_INTERVAL: Duration = Duration::from_millis(5);
    const WRITE_DEADLINE: Duration = Duration::from_secs(2);

    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut c_void,
        b_inherit_handle: i32,
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_security_descriptor: *const u16,
            string_sd_revision: u32,
            security_descriptor: *mut *mut c_void,
            security_descriptor_size: *mut u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateNamedPipeW(
            lp_name: *const u16,
            dw_open_mode: u32,
            dw_pipe_mode: u32,
            n_max_instances: u32,
            n_out_buffer_size: u32,
            n_in_buffer_size: u32,
            n_default_time_out: u32,
            lp_security_attributes: *const SecurityAttributes,
        ) -> *mut c_void;
        fn ConnectNamedPipe(h_named_pipe: *mut c_void, lp_overlapped: *mut c_void) -> i32;
        fn DisconnectNamedPipe(h_named_pipe: *mut c_void) -> i32;
        fn PeekNamedPipe(
            h_named_pipe: *mut c_void,
            lp_buffer: *mut c_void,
            n_buffer_size: u32,
            lp_bytes_read: *mut u32,
            lp_total_bytes_avail: *mut u32,
            lp_bytes_left_this_message: *mut u32,
        ) -> i32;
        fn ReadFile(
            h_file: *mut c_void,
            lp_buffer: *mut c_void,
            n_number_of_bytes_to_read: u32,
            lp_number_of_bytes_read: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        fn WriteFile(
            h_file: *mut c_void,
            lp_buffer: *const c_void,
            n_number_of_bytes_to_write: u32,
            lp_number_of_bytes_written: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
        fn GetLastError() -> u32;
    }

    struct OwnedPipe(*mut c_void);
    // SAFETY: Win32 named-pipe handles are process-global kernel objects safe to
    // transfer exclusively to a single server thread.
    unsafe impl Send for OwnedPipe {}

    impl Drop for OwnedPipe {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: `self.0` is uniquely owned and closed once here.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct OwnedDescriptor(*mut c_void);

    impl Drop for OwnedDescriptor {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
                unsafe {
                    let _ = LocalFree(self.0);
                }
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Validates a local Windows named-pipe path.
    pub fn validate_pipe_path(path: &str) -> Result<(), McpIpcError> {
        if !path.starts_with(r"\\.\pipe\")
            || path.len() <= r"\\.\pipe\".len()
            || path.contains('\0')
        {
            return Err(McpIpcError::new(
                McpErrorCode::Invalid,
                format!("invalid Windows MCP named-pipe path: {path}"),
            ));
        }
        Ok(())
    }

    /// Builds a validated local pipe name under [`MCP_PIPE_PREFIX`].
    pub fn pipe_name(suffix: &str) -> Result<String, McpIpcError> {
        if suffix.is_empty()
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(McpIpcError::new(
                McpErrorCode::Invalid,
                "invalid MCP named-pipe suffix",
            ));
        }
        Ok(format!("{MCP_PIPE_PREFIX}{suffix}"))
    }

    fn create_owner_only_pipe(path: &str, first_instance: bool) -> Result<OwnedPipe, McpIpcError> {
        validate_pipe_path(path)?;
        let sid = butterpollo_win_io::process::user_sid().ok_or_else(|| {
            McpIpcError::new(
                McpErrorCode::Internal,
                "cannot resolve signed-in user SID for owner-only MCP named pipe",
            )
        })?;
        // Protected DACL matching `butterpollo_win_io::ipc`: SYSTEM full control,
        // exact signed-in user read/write only; no anonymous or remote access.
        let sddl = to_wide(&format!("D:P(A;;GA;;;SY)(A;;GRGW;;;{sid})"));
        let mut raw_sd: *mut c_void = std::ptr::null_mut();
        // SAFETY: `sddl` is NUL-terminated and outlives the call; `raw_sd` is
        // immediately wrapped in `OwnedDescriptor` so it is always freed once.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut raw_sd,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || raw_sd.is_null() {
            let err = unsafe { GetLastError() };
            return Err(McpIpcError::new(
                McpErrorCode::Internal,
                format!("ConvertStringSecurityDescriptorToSecurityDescriptorW failed: {err}"),
            ));
        }
        let descriptor = OwnedDescriptor(raw_sd);
        let sa = SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: descriptor.0,
            b_inherit_handle: 0,
        };
        let wide_name = to_wide(path);
        let open_mode = if first_instance {
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            PIPE_ACCESS_DUPLEX
        };
        // SAFETY: `wide_name` and `sa` (plus its security descriptor) stay alive
        // throughout `CreateNamedPipeW`. The returned handle is owned once.
        let handle = unsafe {
            CreateNamedPipeW(
                wide_name.as_ptr(),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                MAX_PIPE_INSTANCES,
                PIPE_BUFFER_BYTES,
                PIPE_BUFFER_BYTES,
                0,
                &sa,
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            let err = unsafe { GetLastError() };
            return Err(McpIpcError::new(
                McpErrorCode::Internal,
                format!("CreateNamedPipeW({path}) failed with Win32 error {err}"),
            ));
        }
        Ok(OwnedPipe(handle))
    }

    /// Live Windows named-pipe server serving newline-delimited JSON requests
    /// to a [`HostMcpDispatcher`].
    pub struct WindowsNamedPipeMcpServer {
        pipe_path: String,
        shutdown: Arc<AtomicBool>,
        worker: Option<std::thread::JoinHandle<()>>,
    }

    impl WindowsNamedPipeMcpServer {
        /// Creates the owner-only named pipe at `pipe_path` and starts serving.
        pub fn bind(
            pipe_path: &str,
            dispatcher: Arc<HostMcpDispatcher>,
        ) -> Result<Self, McpIpcError> {
            let pipe = create_owner_only_pipe(pipe_path, true)?;
            let shutdown = Arc::new(AtomicBool::new(false));
            let worker_shutdown = Arc::clone(&shutdown);
            let path_owned = pipe_path.to_owned();
            let loop_path = path_owned.clone();
            let worker = std::thread::Builder::new()
                .name("rubylight-mcp-pipe".to_owned())
                .spawn(move || serve_loop(loop_path, pipe, dispatcher, worker_shutdown))
                .map_err(|err| {
                    McpIpcError::new(
                        McpErrorCode::Internal,
                        format!("failed to spawn MCP named-pipe thread: {err}"),
                    )
                })?;
            Ok(Self {
                pipe_path: path_owned,
                shutdown,
                worker: Some(worker),
            })
        }

        /// Returns the bound Windows named-pipe path.
        pub fn pipe_path(&self) -> &str {
            &self.pipe_path
        }

        /// Signals shutdown and joins the pipe worker thread.
        pub fn shutdown(mut self) {
            self.stop_inner();
        }

        fn stop_inner(&mut self) {
            self.shutdown.store(true, Ordering::Release);
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    impl Drop for WindowsNamedPipeMcpServer {
        fn drop(&mut self) {
            self.stop_inner();
        }
    }

    fn serve_loop(
        pipe_path: String,
        first_pipe: OwnedPipe,
        dispatcher: Arc<HostMcpDispatcher>,
        shutdown: Arc<AtomicBool>,
    ) {
        let mut next_conn_id = 1u64;
        let mut listening: Option<OwnedPipe> = Some(first_pipe);
        let mut workers: Vec<std::thread::JoinHandle<()>> = Vec::new();

        while !shutdown.load(Ordering::Acquire) {
            workers.retain(|h| !h.is_finished());

            let pipe_handle = match listening.as_ref() {
                Some(pipe) => pipe.0,
                None => {
                    if workers.len() >= MAX_PIPE_INSTANCES as usize {
                        std::thread::sleep(ACCEPT_POLL_INTERVAL);
                        continue;
                    }
                    match create_owner_only_pipe(&pipe_path, false) {
                        Ok(next) => listening = Some(next),
                        Err(err) => {
                            tracing::warn!(error = %err.message, "MCP named-pipe instance creation failed");
                            std::thread::sleep(ACCEPT_POLL_INTERVAL);
                        }
                    }
                    continue;
                }
            };

            // SAFETY: `pipe_handle` is valid and uniquely owned by `listening` on this thread.
            let connected = unsafe { ConnectNamedPipe(pipe_handle, std::ptr::null_mut()) };
            if connected == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_PIPE_LISTENING {
                    std::thread::sleep(ACCEPT_POLL_INTERVAL);
                    continue;
                }
                if err == ERROR_NO_DATA {
                    // Peer connected and closed before `ConnectNamedPipe` observed it.
                    // Reset the instance (or drop it so a fresh instance is created) instead
                    // of spinning forever logging `ERROR_NO_DATA`.
                    // SAFETY: `pipe_handle` is valid and uniquely owned by `listening`.
                    let disconnected = unsafe { DisconnectNamedPipe(pipe_handle) };
                    if disconnected == 0 {
                        listening = None;
                    }
                    continue;
                }
                if err != ERROR_PIPE_CONNECTED {
                    tracing::warn!(win32_error = err, "MCP named-pipe connect failed");
                    listening = None;
                    std::thread::sleep(ACCEPT_POLL_INTERVAL);
                    continue;
                }
            }

            let client_pipe = listening.take().expect("listening pipe present");
            let conn_id = next_conn_id;
            next_conn_id = next_conn_id.wrapping_add(1).max(1);
            let conn_dispatcher = Arc::clone(&dispatcher);
            let conn_shutdown = Arc::clone(&shutdown);
            match std::thread::Builder::new()
                .name("rubylight-mcp-pipe-conn".to_owned())
                .spawn(move || {
                    let client_pipe = client_pipe;
                    serve_connected_client(
                        client_pipe.0,
                        conn_id,
                        &conn_dispatcher,
                        &conn_shutdown,
                    );
                    let _ = conn_dispatcher.on_connection_disconnect(conn_id, unix_time_ms());
                    // SAFETY: `client_pipe.0` is valid and uniquely owned by this worker thread.
                    unsafe {
                        let _ = DisconnectNamedPipe(client_pipe.0);
                    }
                    drop(client_pipe);
                }) {
                Ok(handle) => workers.push(handle),
                Err(err) => {
                    tracing::warn!(%err, "failed to spawn MCP named-pipe client worker");
                    // `client_pipe` was moved into the closure and closed on drop.
                }
            }
        }

        drop(listening);
        for handle in workers {
            let _ = handle.join();
        }
    }

    fn serve_connected_client(
        handle: *mut c_void,
        conn_id: u64,
        dispatcher: &HostMcpDispatcher,
        shutdown: &AtomicBool,
    ) {
        let mut pending: Vec<u8> = Vec::with_capacity(1024);
        let mut chunk = [0u8; 4096];
        let mut overflow = false;

        while !shutdown.load(Ordering::Acquire) {
            let mut avail: u32 = 0;
            // SAFETY: `handle` is live and `avail` is a writable local.
            let peek_ok = unsafe {
                PeekNamedPipe(
                    handle,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut avail,
                    std::ptr::null_mut(),
                )
            };
            if peek_ok == 0 {
                // `PeekNamedPipe` succeeds with `avail == 0` on a live idle `PIPE_NOWAIT`
                // pipe; failure with `ERROR_BROKEN_PIPE`, `ERROR_PIPE_NOT_CONNECTED`, or
                // `ERROR_NO_DATA` ("pipe is being closed") means the peer disconnected.
                let _ = unsafe { GetLastError() };
                break;
            }
            if avail == 0 {
                std::thread::sleep(CLIENT_POLL_INTERVAL);
                continue;
            }

            let to_read = (avail as usize).min(chunk.len()) as u32;
            let mut read: u32 = 0;
            // SAFETY: `chunk` is live and `to_read <= chunk.len()`.
            let read_ok = unsafe {
                ReadFile(
                    handle,
                    chunk.as_mut_ptr().cast(),
                    to_read,
                    &mut read,
                    std::ptr::null_mut(),
                )
            };
            if read_ok == 0 {
                let err = unsafe { GetLastError() };
                if matches!(err, ERROR_NO_DATA) {
                    std::thread::sleep(CLIENT_POLL_INTERVAL);
                    continue;
                }
                break;
            }
            if read == 0 {
                continue;
            }

            for &byte in &chunk[..read as usize] {
                if byte == b'\n' {
                    if overflow {
                        let resp = McpIpcResponse::err(
                            0,
                            McpErrorCode::Invalid,
                            format!("request exceeds {MAX_IPC_REQUEST_BYTES} bytes"),
                        );
                        if let Ok(line) = serde_json::to_string(&resp)
                            && !write_line(handle, &line, shutdown)
                        {
                            return;
                        }
                        overflow = false;
                        pending.clear();
                        continue;
                    }
                    let line_res = std::str::from_utf8(&pending);
                    let reply = match line_res {
                        Ok(s) => {
                            let trimmed = s.trim_end_matches('\r').trim();
                            if trimmed.is_empty() {
                                pending.clear();
                                continue;
                            }
                            dispatcher.handle_json_line_for_conn(
                                Some(conn_id),
                                trimmed,
                                unix_time_ms(),
                            )
                        }
                        Err(_) => {
                            let resp = McpIpcResponse::err(
                                0,
                                McpErrorCode::Invalid,
                                "request must be valid UTF-8",
                            );
                            serde_json::to_string(&resp).unwrap_or_default()
                        }
                    };
                    pending.clear();
                    if !reply.is_empty() && !write_line(handle, &reply, shutdown) {
                        return;
                    }
                } else if !overflow {
                    if pending.len() < MAX_IPC_REQUEST_BYTES {
                        pending.push(byte);
                    } else {
                        overflow = true;
                        pending.clear();
                    }
                }
            }
        }
    }

    fn pipe_peer_closed(handle: *mut c_void) -> bool {
        let mut avail: u32 = 0;
        // SAFETY: `handle` is live and `avail` is a writable local.
        let peek_ok = unsafe {
            PeekNamedPipe(
                handle,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut avail,
                std::ptr::null_mut(),
            )
        };
        if peek_ok != 0 {
            return false;
        }
        let err = unsafe { GetLastError() };
        matches!(
            err,
            ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA
        )
    }

    fn write_line(handle: *mut c_void, line: &str, shutdown: &AtomicBool) -> bool {
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        let deadline = Instant::now() + WRITE_DEADLINE;
        let mut offset = 0usize;
        while offset < bytes.len() {
            if shutdown.load(Ordering::Acquire) || Instant::now() >= deadline {
                return false;
            }
            let mut written: u32 = 0;
            let slice = &bytes[offset..];
            // SAFETY: `slice` stays live during `WriteFile`.
            let ok = unsafe {
                WriteFile(
                    handle,
                    slice.as_ptr().cast(),
                    slice.len().min(u32::MAX as usize) as u32,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_NO_DATA {
                    if pipe_peer_closed(handle) || Instant::now() >= deadline {
                        return false;
                    }
                    std::thread::sleep(CLIENT_POLL_INTERVAL);
                    continue;
                }
                return false;
            }
            if written == 0 {
                if pipe_peer_closed(handle) || Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(CLIENT_POLL_INTERVAL);
                continue;
            }
            offset += written as usize;
        }
        true
    }
}

/// Global Windows panic-hotkey (`RegisterHotKey` / `UnregisterHotKey`) listener
/// running on its own hidden `HWND_MESSAGE` message-pump thread.
///
/// Physical mouse/keyboard Raw Input preemption is handled separately via the
/// single process-wide [`butterpollo_win_io::local_input`] hub so this thread
/// never competes for `RegisterRawInputDevices` or calls `RIDEV_REMOVE`.
///
/// Started ONLY while the host MCP bridge is enabled, adding zero overhead to
/// the default streaming path, and stopped cleanly on drop via `PostMessageW(WM_CLOSE)`
/// plus a shutdown event and `thread::join()`.
#[cfg(windows)]
mod windows_hotkey {
    use super::parse_panic_hotkey;
    use std::{
        ffi::c_void,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
        time::Duration,
    };
    use windows::{
        Win32::{
            Foundation::{
                CloseHandle, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND,
                LPARAM, LRESULT, WAIT_EVENT, WAIT_OBJECT_0, WPARAM,
            },
            System::{
                LibraryLoader::GetModuleHandleW,
                Threading::{CreateEventW, INFINITE, SetEvent},
            },
            UI::{
                Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey},
                WindowsAndMessaging::{
                    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, HWND_MESSAGE,
                    MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostMessageW,
                    QS_ALLINPUT, RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE,
                    WM_HOTKEY, WM_QUIT, WNDCLASSW,
                },
            },
        },
        core::{PCWSTR, w},
    };

    /// Distinct from privacy curtain's `0x524C` hotkey identifier.
    const MCP_PANIC_HOTKEY_ID: i32 = 0x524D;
    const MCP_HOTKEY_WATCHER_CLASS: PCWSTR = w!("RubylightMcpPanicHotkey");
    const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);

    unsafe extern "system" fn hotkey_watcher_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: Arguments are passed directly by Windows for this window procedure.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    struct ShutdownEvent(HANDLE);

    impl ShutdownEvent {
        fn new() -> Option<Self> {
            // SAFETY: Unnamed manual-reset event, initially nonsignaled.
            unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
                .ok()
                .map(Self)
        }

        fn set(&self) {
            // SAFETY: `self.0` stays open until the last `Arc<ShutdownEvent>` drops.
            unsafe {
                let _ = SetEvent(self.0);
            }
        }
    }

    impl Drop for ShutdownEvent {
        fn drop(&mut self) {
            // SAFETY: `self.0` is owned by this value and closed once here.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    // SAFETY: Win32 event handles are thread-safe kernel objects.
    unsafe impl Send for ShutdownEvent {}
    // SAFETY: `SetEvent` and `MsgWaitForMultipleObjects` are safe across threads.
    unsafe impl Sync for ShutdownEvent {}

    struct AliveGuard(Arc<AtomicBool>);

    impl Drop for AliveGuard {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    struct HotkeyReady {
        hwnd: isize,
    }

    pub(super) struct PanicHotkeyHandle {
        shutdown: Arc<ShutdownEvent>,
        hwnd: isize,
        alive: Arc<AtomicBool>,
        worker: Option<thread::JoinHandle<()>>,
    }

    impl PanicHotkeyHandle {
        pub(super) fn is_alive(&self) -> bool {
            self.alive.load(Ordering::Acquire)
        }

        pub(super) fn alive_flag(&self) -> Arc<AtomicBool> {
            Arc::clone(&self.alive)
        }

        pub(super) fn register(
            spec: &str,
            on_takeover: Arc<dyn Fn() + Send + Sync>,
        ) -> Option<Self> {
            let Some(parsed) = parse_panic_hotkey(spec) else {
                tracing::warn!(
                    hotkey = %spec,
                    "invalid MCP panic_hotkey configuration; global panic shortcut not registered"
                );
                return None;
            };
            let Some(shutdown) = ShutdownEvent::new().map(Arc::new) else {
                tracing::warn!(
                    "failed to allocate shutdown event for Windows MCP panic hotkey watcher"
                );
                return None;
            };
            let worker_shutdown = Arc::clone(&shutdown);
            let alive = Arc::new(AtomicBool::new(true));
            let worker_alive = Arc::clone(&alive);
            let spec_owned = spec.to_owned();
            let (ready_tx, ready_rx) = mpsc::sync_channel::<Option<HotkeyReady>>(1);
            let worker = match thread::Builder::new()
                .name("rubylight-mcp-hotkey".to_owned())
                .spawn(move || {
                    let _alive_guard = AliveGuard(worker_alive);
                    // SAFETY: Window creation, RegisterHotKey, message pumping, and
                    // cleanup all execute exclusively on this thread.
                    unsafe {
                        let Ok(module) = GetModuleHandleW(None) else {
                            tracing::warn!(
                                "GetModuleHandleW failed starting Windows MCP panic hotkey watcher"
                            );
                            let _ = ready_tx.send(None);
                            return;
                        };
                        let class = WNDCLASSW {
                            lpfnWndProc: Some(hotkey_watcher_wnd_proc),
                            hInstance: HINSTANCE(module.0),
                            lpszClassName: MCP_HOTKEY_WATCHER_CLASS,
                            ..Default::default()
                        };
                        if RegisterClassW(&class) == 0 {
                            let err = GetLastError();
                            if err != ERROR_CLASS_ALREADY_EXISTS {
                                tracing::warn!(
                                    win32_error = err.0,
                                    "RegisterClassW failed for Windows MCP panic hotkey watcher"
                                );
                                let _ = ready_tx.send(None);
                                return;
                            }
                        }
                        let hwnd = match CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            MCP_HOTKEY_WATCHER_CLASS,
                            w!("Rubylight MCP panic hotkey"),
                            WINDOW_STYLE(0),
                            0,
                            0,
                            0,
                            0,
                            Some(HWND_MESSAGE),
                            None,
                            Some(HINSTANCE(module.0)),
                            None,
                        ) {
                            Ok(hwnd) => hwnd,
                            Err(err) => {
                                tracing::warn!(
                                    %err,
                                    "CreateWindowExW(HWND_MESSAGE) failed for Windows MCP panic hotkey watcher"
                                );
                                let _ = ready_tx.send(None);
                                return;
                            }
                        };

                        if let Err(err) = RegisterHotKey(
                            Some(hwnd),
                            MCP_PANIC_HOTKEY_ID,
                            HOT_KEY_MODIFIERS(parsed.modifiers),
                            parsed.vk,
                        ) {
                            tracing::warn!(
                                hotkey = %spec_owned,
                                %err,
                                "failed to register global MCP panic hotkey; Pause and Take over UI controls remain active"
                            );
                            let _ = DestroyWindow(hwnd);
                            let _ = ready_tx.send(None);
                            return;
                        }
                        tracing::info!(
                            hotkey = %spec_owned,
                            "registered global MCP panic hotkey"
                        );

                        let _ = ready_tx.send(Some(HotkeyReady {
                            hwnd: hwnd.0 as isize,
                        }));

                        let handles = [worker_shutdown.0];
                        let mut msg = MSG::default();
                        'pump: loop {
                            let waited = MsgWaitForMultipleObjects(
                                Some(&handles),
                                false,
                                INFINITE,
                                QS_ALLINPUT,
                            );
                            if waited == WAIT_OBJECT_0 {
                                break;
                            }
                            if waited != WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
                                break;
                            }
                            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                                if msg.message == WM_QUIT || msg.message == WM_CLOSE {
                                    break 'pump;
                                }
                                if msg.message == WM_HOTKEY
                                    && msg.wParam.0 == MCP_PANIC_HOTKEY_ID as usize
                                {
                                    tracing::warn!(
                                        hotkey = %spec_owned,
                                        "global MCP panic hotkey triggered; invoking human takeover"
                                    );
                                    on_takeover();
                                }
                                let _ = DispatchMessageW(&msg);
                            }
                        }

                        let _ = UnregisterHotKey(Some(hwnd), MCP_PANIC_HOTKEY_ID);
                        let _ = DestroyWindow(hwnd);
                    }
                }) {
                Ok(handle) => handle,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "failed to spawn Windows MCP panic hotkey watcher thread"
                    );
                    return None;
                }
            };

            match ready_rx.recv_timeout(STARTUP_TIMEOUT) {
                Ok(Some(ready)) => Some(Self {
                    shutdown,
                    hwnd: ready.hwnd,
                    alive,
                    worker: Some(worker),
                }),
                Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let _ = worker.join();
                    None
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    tracing::warn!(
                        "Windows MCP panic hotkey watcher thread did not report startup in time; disabling"
                    );
                    shutdown.set();
                    let _ = thread::Builder::new()
                        .name("rubylight-mcp-hotkey-reaper".to_owned())
                        .spawn(move || {
                            drop(ready_rx);
                            let _ = worker.join();
                        });
                    None
                }
            }
        }
    }

    impl Drop for PanicHotkeyHandle {
        fn drop(&mut self) {
            self.shutdown.set();
            if self.hwnd != 0 {
                // SAFETY: `self.hwnd` is the message-only window owned by `self.worker`;
                // posting `WM_CLOSE` wakes the pump immediately before joining.
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(self.hwnd as *mut c_void)),
                        WM_CLOSE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_support::Fixture;
    use butterpollo_media_policy::display_policy::Arrangement;
    use rubylight_native_api::mcp_ipc::{
        AgentControlAction, IPC_PROTOCOL_VERSION, McpIpcRequest, McpOp, McpProfile,
    };

    #[test]
    fn spectator_isolated_is_false_without_verified_isolated_lease_and_true_only_when_verified() {
        let f = Fixture::new();
        let backend = StreamMcpBackend::new(Arc::clone(&f.host));

        // 1. No spectator lease at all -> spectator_isolated: false, display_id: None.
        let (_, _, _, geom) = backend.session_status();
        assert!(!geom.spectator_isolated);
        assert_eq!(geom.display_id, None);
        assert!(backend.spectator_lease_info().is_none());

        // 2. Placement verification helper rejects any non-Isolated arrangement or failed topology check.
        assert!(verify_isolated_placement(Arrangement::Isolated, true));
        assert!(!verify_isolated_placement(Arrangement::Isolated, false));
        assert!(!verify_isolated_placement(Arrangement::Extended, true));
        assert!(!verify_isolated_placement(Arrangement::Exclusive, true));
        assert!(!verify_isolated_placement(Arrangement::Primary, true));
        assert!(!verify_isolated_placement(
            Arrangement::PrimaryIsolated,
            true
        ));

        let make_inert = |id: &str| {
            let mut retained = butterpollo_win_display::display::Retained::inert(id);
            retained.mode = (1280, 720, 60_000, false);
            Arc::new(retained)
        };

        let test_identity = |retained_gen: u64| SpectatorMonitorIdentity {
            device_id: "{rby-spec-1}".to_owned(),
            monitor_device_path:
                r"\\?\DISPLAY#RBY0001#1&28a6823a&0&UID258#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"
                    .to_owned(),
            adapter_luid: (0x100, 0),
            target_id: 258,
            retained_generation: retained_gen,
        };

        let make_state = |output: &str, generation: u64, isolated_verified: bool| {
            Arc::new(Mutex::new(SpectatorDisplayState {
                lease_token: 1,
                output_name: output.to_owned(),
                generation,
                isolated_verified,
                stable_identity: isolated_verified.then(|| test_identity(0)),
            }))
        };

        // 3. Retained display present WITHOUT an arrangement lease -> spectator_isolated MUST be false!
        *backend.spectator_lease.lock().unwrap() = Some(SpectatorDisplayLease {
            initial_display_id: r"\\.\DISPLAY9".to_owned(),
            state: make_state(r"\\.\DISPLAY9", 1, true),
            retained: make_inert(r"\\.\DISPLAY9"),
            arrangement: None,
            recovery_slot: Arc::new(Mutex::new(None)),
        });
        assert!(!backend.spectator_lease_info().unwrap().isolated);
        assert_eq!(backend.spectator_isolation_verified(), Some(false));
        let (_, _, _, unleased_geom) = backend.session_status();
        assert!(!unleased_geom.spectator_isolated);
        assert_eq!(unleased_geom.display_id, None);

        // 4. Retained display with a non-Isolated arrangement lease -> spectator_isolated MUST be false!
        *backend.spectator_lease.lock().unwrap() = Some(SpectatorDisplayLease {
            initial_display_id: r"\\.\DISPLAY9".to_owned(),
            state: make_state(r"\\.\DISPLAY9", 1, true),
            retained: make_inert(r"\\.\DISPLAY9"),
            arrangement: Some(SpectatorArrangementLease::Test(Arrangement::Extended)),
            recovery_slot: Arc::new(Mutex::new(None)),
        });
        assert!(!backend.spectator_lease_info().unwrap().isolated);
        assert_eq!(backend.spectator_isolation_verified(), Some(false));
        let (_, _, _, extended_geom) = backend.session_status();
        assert!(!extended_geom.spectator_isolated);
        assert_eq!(extended_geom.display_id, None);

        // 5. Retained display with Isolated lease but unverified topology -> spectator_isolated MUST be false!
        *backend.spectator_lease.lock().unwrap() = Some(SpectatorDisplayLease {
            initial_display_id: r"\\.\DISPLAY9".to_owned(),
            state: make_state(r"\\.\DISPLAY9", 1, false),
            retained: make_inert(r"\\.\DISPLAY9"),
            arrangement: Some(SpectatorArrangementLease::Test(Arrangement::Isolated)),
            recovery_slot: Arc::new(Mutex::new(None)),
        });
        assert!(!backend.spectator_lease_info().unwrap().isolated);
        assert_eq!(backend.spectator_isolation_verified(), Some(false));
        let (_, _, _, unverified_geom) = backend.session_status();
        assert!(!unverified_geom.spectator_isolated);
        assert_eq!(unverified_geom.display_id, None);

        // 6. Both Retained display AND verified Arrangement::Isolated lease -> spectator_isolated: true!
        let live_state = make_state(r"\\.\DISPLAY9", 1, true);
        *backend.spectator_lease.lock().unwrap() = Some(SpectatorDisplayLease {
            initial_display_id: r"\\.\DISPLAY9".to_owned(),
            state: Arc::clone(&live_state),
            retained: make_inert(r"\\.\DISPLAY9"),
            arrangement: Some(SpectatorArrangementLease::Test(Arrangement::Isolated)),
            recovery_slot: Arc::new(Mutex::new(None)),
        });
        assert!(backend.spectator_lease_info().unwrap().isolated);
        assert_eq!(backend.spectator_isolation_verified(), Some(true));
        let (_, _, _, verified_geom) = backend.session_status();
        assert!(verified_geom.spectator_isolated);
        assert_eq!(verified_geom.display_id.as_deref(), Some(r"\\.\DISPLAY9"));
        assert_eq!(verified_geom.stream_width, 1280);
        assert_eq!(verified_geom.stream_height, 720);

        // 7. Recovery failure invalidates isolated_verified immediately on both backend & dispatcher;
        //    verified recovery publishes updated output identity & bumps generation atomically.
        let backend_arc = Arc::new(backend);
        let dispatcher = HostMcpDispatcher::new(
            AgentGuardConfig {
                enabled: true,
                prefer_spectator_virtual_display: true,
                ..Default::default()
            },
            Arc::clone(&backend_arc) as Arc<dyn HostMcpBackend>,
            false,
        );
        // Populate the dispatcher's cached spectator_lease via SelectSpectatorDisplay
        // (reuses the verified lease on Windows) so we verify the dispatcher does not
        // force spectator_isolated = true or stale output IDs from its cache after recovery.
        let select_resp = dispatcher.handle_request(
            McpIpcRequest {
                id: 0,
                version: IPC_PROTOCOL_VERSION,
                profile: McpProfile::ComputerUse,
                op: McpOp::AgentControl {
                    action: AgentControlAction::SelectSpectatorDisplay,
                    reason: None,
                    limit: None,
                },
            },
            99,
        );
        #[cfg(windows)]
        {
            assert!(select_resp.ok);
            assert_eq!(
                dispatcher.active_spectator_display_id().as_deref(),
                Some(r"\\.\DISPLAY9")
            );
        }
        #[cfg(not(windows))]
        let _ = select_resp;
        let status_geom = |id| match dispatcher
            .handle_request(
                McpIpcRequest {
                    id,
                    version: IPC_PROTOCOL_VERSION,
                    profile: McpProfile::ComputerUse,
                    op: McpOp::SessionStatus,
                },
                100 + id,
            )
            .result
            .unwrap()
        {
            rubylight_native_api::mcp_ipc::McpResult::SessionStatus(s) => s.geometry,
            other => panic!("unexpected result: {other:?}"),
        };
        assert!(status_geom(1).spectator_isolated);

        // Failed reapply error -> isolated_verified cleared to false and generation bumped.
        let gen_before = live_state.lock().unwrap().generation;
        assert!(
            run_spectator_recovery_step(&live_state, || anyhow::bail!("reapply failed")).is_err()
        );
        assert!(!live_state.lock().unwrap().isolated_verified);
        assert!(live_state.lock().unwrap().generation > gen_before);
        assert!(!backend_arc.spectator_lease_info().unwrap().isolated);
        assert_eq!(backend_arc.spectator_isolation_verified(), Some(false));
        assert!(!backend_arc.session_status().3.spectator_isolated);
        assert!(!status_geom(2).spectator_isolated);

        // Topology check returns false -> stays false even if output renamed.
        let gen_fail = live_state.lock().unwrap().generation;
        assert!(
            run_spectator_recovery_step(&live_state, || Ok((
                r"\\.\DISPLAY10".to_owned(),
                Some(test_identity(1)),
                false
            )))
            .is_err()
        );
        assert!(!live_state.lock().unwrap().isolated_verified);
        assert!(live_state.lock().unwrap().stable_identity.is_none());
        assert!(live_state.lock().unwrap().generation > gen_fail);
        assert!(!status_geom(3).spectator_isolated);

        // Verified recovery with missing stable identity -> stays false (never name-only).
        assert!(
            run_spectator_recovery_step(&live_state, || Ok((
                r"\\.\DISPLAY11".to_owned(),
                None,
                true
            )))
            .is_err()
        );
        assert!(!live_state.lock().unwrap().isolated_verified);

        // Verified recovery with renamed output + fresh stable identity -> cleared before closure runs,
        // restored to true with updated output name, identity, and higher generation after Ok((_, Some(_), true)).
        let gen_pre_ok = live_state.lock().unwrap().generation;
        run_spectator_recovery_step(&live_state, || {
            assert!(!live_state.lock().unwrap().isolated_verified);
            Ok((r"\\.\DISPLAY11".to_owned(), Some(test_identity(2)), true))
        })
        .unwrap();
        {
            let st = live_state.lock().unwrap();
            assert!(st.isolated_verified);
            assert_eq!(st.output_name, r"\\.\DISPLAY11");
            assert_eq!(st.stable_identity, Some(test_identity(2)));
            assert!(st.generation > gen_pre_ok);
        }
        let refreshed_info = backend_arc.spectator_lease_info().unwrap();
        assert!(refreshed_info.isolated);
        assert_eq!(refreshed_info.display_id, r"\\.\DISPLAY11");
        assert_eq!(
            backend_arc.live_spectator_display_id().as_deref(),
            Some(r"\\.\DISPLAY11")
        );
        assert_eq!(
            backend_arc.session_status().3.display_id.as_deref(),
            Some(r"\\.\DISPLAY11")
        );
        let recovered_geom = status_geom(4);
        assert!(recovered_geom.spectator_isolated);
        assert_eq!(recovered_geom.display_id.as_deref(), Some(r"\\.\DISPLAY11"));

        // 8. Releasing spectator display by original pre-recovery ID STILL drops the renamed lease cleanly.
        backend_arc.release_spectator_display(r"\\.\DISPLAY9");
        assert!(!live_state.lock().unwrap().isolated_verified);
        let (_, _, _, after_release) = backend_arc.session_status();
        assert!(!after_release.spectator_isolated);
        assert_eq!(after_release.display_id, None);
    }

    #[test]
    fn parse_panic_hotkey_handles_default_custom_and_invalid_combos() {
        // Default Ctrl+Alt+Esc (including case/whitespace variations).
        let default_expected = ParsedHotkey {
            modifiers: HOTKEY_MOD_CONTROL | HOTKEY_MOD_ALT | HOTKEY_MOD_NOREPEAT,
            vk: 0x1B,
        };
        assert_eq!(parse_panic_hotkey("Ctrl+Alt+Esc"), Some(default_expected));
        assert_eq!(
            parse_panic_hotkey("  control + ALT + escape "),
            Some(default_expected)
        );

        // Custom combos.
        assert_eq!(
            parse_panic_hotkey("Ctrl+Shift+F12"),
            Some(ParsedHotkey {
                modifiers: HOTKEY_MOD_CONTROL | HOTKEY_MOD_SHIFT | HOTKEY_MOD_NOREPEAT,
                vk: 0x7B,
            })
        );
        assert_eq!(
            parse_panic_hotkey("Win+Alt+Pause"),
            Some(ParsedHotkey {
                modifiers: HOTKEY_MOD_WIN | HOTKEY_MOD_ALT | HOTKEY_MOD_NOREPEAT,
                vk: 0x13,
            })
        );
        assert_eq!(
            parse_panic_hotkey("Alt+X"),
            Some(ParsedHotkey {
                modifiers: HOTKEY_MOD_ALT | HOTKEY_MOD_NOREPEAT,
                vk: u32::from(b'X'),
            })
        );
        assert_eq!(
            parse_panic_hotkey("Shift+Ctrl+9"),
            Some(ParsedHotkey {
                modifiers: HOTKEY_MOD_SHIFT | HOTKEY_MOD_CONTROL | HOTKEY_MOD_NOREPEAT,
                vk: u32::from(b'9'),
            })
        );

        // Invalid combos MUST return None.
        for bad in [
            "",
            "   ",
            "Esc",
            "A",
            "Ctrl+Alt",
            "Ctrl++Esc",
            "Ctrl+Alt+",
            "+Alt+Esc",
            "Ctrl+Ctrl+Esc",
            "Ctrl+Alt+A+B",
            "Ctrl+LCtrl",
            "Ctrl+NotAKey",
            "Ctrl+F25",
        ] {
            assert_eq!(
                parse_panic_hotkey(bad),
                None,
                "invalid panic_hotkey {bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn stream_mcp_bridge_human_takeover_kills_agent_and_defaults_hotkey_unregistered() {
        let f = Fixture::new();
        let cfg = AgentGuardConfig {
            enabled: true,
            require_session_approval: false,
            prefer_spectator_virtual_display: false,
            ..Default::default()
        };
        let bridge = StreamMcpBridge::new(Arc::clone(&f.host), cfg, false);
        assert!(!bridge.panic_hotkey_registered());

        let resp = bridge.dispatcher().handle_request(
            McpIpcRequest {
                id: 1,
                version: IPC_PROTOCOL_VERSION,
                profile: McpProfile::ComputerUse,
                op: McpOp::AgentControl {
                    action: AgentControlAction::RequestControl,
                    reason: None,
                    limit: None,
                },
            },
            100,
        );
        assert!(resp.ok);
        assert_eq!(bridge.hud_snapshot(100).state, AgentState::Active);

        let _ = bridge.human_takeover(110);
        assert_eq!(bridge.hud_snapshot(110).state, AgentState::Killed);

        bridge.reset_kill_local();
        assert_eq!(bridge.hud_snapshot(120).state, AgentState::Idle);
    }

    #[cfg(windows)]
    #[test]
    fn windows_named_pipe_allows_concurrent_probe_without_revoking_owner_lease() {
        use std::io::{BufRead, BufReader, Write};

        let f = Fixture::new();
        let cfg = AgentGuardConfig {
            enabled: true,
            require_session_approval: false,
            prefer_spectator_virtual_display: false,
            ..Default::default()
        };
        let pipe_path = windows_pipe::pipe_name(&format!(
            "test-concurrent-{}",
            uuid::Uuid::new_v4().simple()
        ))
        .expect("pipe name");
        let bridge = StreamMcpBridge::start_server(
            Arc::clone(&f.host),
            cfg,
            false,
            Some(std::path::PathBuf::from(&pipe_path)),
        )
        .expect("start windows named pipe bridge");

        let send = |file: &mut std::fs::File, id: u64, op: McpOp| -> serde_json::Value {
            let req = McpIpcRequest {
                id,
                version: IPC_PROTOCOL_VERSION,
                profile: McpProfile::ComputerUse,
                op,
            };
            let mut line = serde_json::to_vec(&req).unwrap();
            line.push(b'\n');
            file.write_all(&line).unwrap();
            file.flush().unwrap();
            let mut reader = BufReader::new(file.try_clone().unwrap());
            let mut out = String::new();
            reader.read_line(&mut out).unwrap();
            serde_json::from_str(&out).unwrap()
        };

        let open_pipe = || {
            for _ in 0..40 {
                if let Ok(file) = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&pipe_path)
                {
                    return file;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            panic!("failed to open named pipe {pipe_path}");
        };

        let mut owner = open_pipe();
        let r1 = send(
            &mut owner,
            1,
            McpOp::AgentControl {
                action: AgentControlAction::RequestControl,
                reason: Some("owner".to_owned()),
                limit: None,
            },
        );
        assert_eq!(r1["ok"], serde_json::json!(true));
        assert_eq!(
            bridge.hud_snapshot(unix_time_ms()).state,
            AgentState::Active
        );

        // Concurrent probe connects while owner stays connected, queries SessionStatus, and disconnects.
        let mut probe = open_pipe();
        let r_probe = send(&mut probe, 2, McpOp::SessionStatus);
        assert_eq!(r_probe["ok"], serde_json::json!(true));
        drop(probe);
        std::thread::sleep(std::time::Duration::from_millis(80));
        assert_eq!(
            bridge.hud_snapshot(unix_time_ms()).state,
            AgentState::Active,
            "disconnecting a concurrent probe must not revoke owner's active lease"
        );

        // Disconnecting owner revokes lease cleanly.
        drop(owner);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while bridge.hud_snapshot(unix_time_ms()).state != AgentState::Idle
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(bridge.hud_snapshot(unix_time_ms()).state, AgentState::Idle);
        bridge.shutdown();
        let _ = remove_bridge(&f.host);
    }

    #[cfg(windows)]
    #[test]
    fn windows_named_pipe_recovers_from_immediate_close_and_releases_lease_on_unread_close() {
        use std::io::{BufRead, BufReader, Write};

        let f = Fixture::new();
        let cfg = AgentGuardConfig {
            enabled: true,
            require_session_approval: false,
            prefer_spectator_virtual_display: false,
            ..Default::default()
        };
        let pipe_path =
            windows_pipe::pipe_name(&format!("test-nodata-{}", uuid::Uuid::new_v4().simple()))
                .expect("pipe name");
        let bridge = StreamMcpBridge::start_server(
            Arc::clone(&f.host),
            cfg,
            false,
            Some(std::path::PathBuf::from(&pipe_path)),
        )
        .expect("start windows named pipe bridge");

        let open_pipe = || {
            for _ in 0..40 {
                if let Ok(file) = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&pipe_path)
                {
                    return file;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            panic!("failed to open named pipe {pipe_path}");
        };

        // Connect and close immediately several times to exercise `ConnectNamedPipe` `ERROR_NO_DATA`.
        for _ in 0..5 {
            let ephemeral = open_pipe();
            drop(ephemeral);
        }

        // Subsequent client must still connect, acquire control, and receive a valid response.
        let mut owner = open_pipe();
        let req = McpIpcRequest {
            id: 1,
            version: IPC_PROTOCOL_VERSION,
            profile: McpProfile::ComputerUse,
            op: McpOp::AgentControl {
                action: AgentControlAction::RequestControl,
                reason: Some("nodata-test".to_owned()),
                limit: None,
            },
        };
        let mut line = serde_json::to_vec(&req).unwrap();
        line.push(b'\n');
        owner.write_all(&line).unwrap();
        owner.flush().unwrap();
        let mut reader = BufReader::new(owner.try_clone().unwrap());
        let mut out = String::new();
        reader.read_line(&mut out).unwrap();
        let reply: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(reply["ok"], serde_json::json!(true));
        assert_eq!(
            bridge.hud_snapshot(unix_time_ms()).state,
            AgentState::Active
        );

        // Send a request whose reply will never be read and immediately drop both handles.
        let req2 = McpIpcRequest {
            id: 2,
            version: IPC_PROTOCOL_VERSION,
            profile: McpProfile::ComputerUse,
            op: McpOp::SessionStatus,
        };
        let mut line2 = serde_json::to_vec(&req2).unwrap();
        line2.push(b'\n');
        let _ = owner.write_all(&line2);
        drop(reader);
        drop(owner);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while bridge.hud_snapshot(unix_time_ms()).state != AgentState::Idle
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            bridge.hud_snapshot(unix_time_ms()).state,
            AgentState::Idle,
            "worker must exit cleanly and release lease when peer closes without reading reply"
        );
        bridge.shutdown();
        let _ = remove_bridge(&f.host);
    }

    #[test]
    fn stream_mcp_backend_dev_config_and_fault_inject_enforce_dev_gate_and_mutate_cleanly() {
        let f = Fixture::new();
        let backend = StreamMcpBackend::new(Arc::clone(&f.host));

        // 1. Fail closed when allow_dev == false.
        assert_eq!(
            backend
                .dev_config(DevConfigAction::Get, None, None)
                .unwrap_err()
                .code,
            McpErrorCode::Disabled
        );
        assert_eq!(
            backend
                .dev_fault_inject(DevFaultKind::IdrRequest, None, None)
                .unwrap_err()
                .code,
            McpErrorCode::Disabled
        );
        assert!(backend.dev_fault_state().is_none());

        // 2. Enable dev profile and verify get / diff / patch / switch_profile / verify_migration.
        backend.set_runtime_metadata(default_host_endpoint(), true);
        let initial_ver = f.host.config_version.load(Ordering::Acquire);
        let got = backend
            .dev_config(DevConfigAction::Get, None, None)
            .unwrap();
        assert_eq!(got["config_version"], serde_json::json!(initial_ver));
        assert_eq!(got["active_profile"], serde_json::json!("gaming"));

        // Patch validates, rejects unknown keys and MCP safety keys, persists to config_path, and bumps config_version.
        assert_eq!(
            backend
                .dev_config(
                    DevConfigAction::Patch,
                    Some(&serde_json::json!({ "unknown_dev_key": 1 })),
                    None,
                )
                .unwrap_err()
                .code,
            McpErrorCode::Invalid
        );
        assert_eq!(
            backend
                .dev_config(
                    DevConfigAction::Patch,
                    Some(&serde_json::json!({ "mcp_require_session_approval": false })),
                    None,
                )
                .unwrap_err()
                .code,
            McpErrorCode::Invalid
        );
        let patched = backend
            .dev_config(
                DevConfigAction::Patch,
                Some(&serde_json::json!({
                    "min_log_level": "debug",
                    "fec_percentage": 25,
                })),
                None,
            )
            .unwrap();
        assert_eq!(patched["applied"], serde_json::json!(true));
        let ver_after_patch = f.host.config_version.load(Ordering::Acquire);
        assert_eq!(ver_after_patch, initial_ver + 1);
        let persisted = Config::load(&f.host.config_path).unwrap();
        assert_eq!(persisted.get("min_log_level", ""), "debug");
        assert_eq!(persisted.integer("fec_percentage", 0), 25);

        let diff = backend
            .dev_config(DevConfigAction::Diff, None, None)
            .unwrap();
        assert!(diff["changed_count"].as_u64().unwrap() >= 2);
        assert_eq!(
            diff["changed"]["min_log_level"]["current"],
            serde_json::json!("debug")
        );

        // Switch profile workstation <-> gaming.
        let ws = backend
            .dev_config(DevConfigAction::SwitchProfile, None, Some("workstation"))
            .unwrap();
        assert_eq!(ws["profile"], serde_json::json!("workstation"));
        assert_eq!(ws["stream_preset"], serde_json::json!("workstation"));
        assert_eq!(
            f.host.config.read().unwrap().get("stream_preset", ""),
            "workstation"
        );

        let gm = backend
            .dev_config(DevConfigAction::SwitchProfile, None, Some("gaming"))
            .unwrap();
        assert_eq!(gm["profile"], serde_json::json!("gaming"));
        assert_eq!(gm["stream_preset"], serde_json::json!("balanced"));

        // Verify migration round-trip & schema validation.
        let migration = backend
            .dev_config(DevConfigAction::VerifyMigration, None, None)
            .unwrap();
        assert_eq!(migration["valid"], serde_json::json!(true));
        assert_eq!(migration["roundtrip_ok"], serde_json::json!(true));

        // 3. Honest dev fault injection against a live stream session.
        let client = f.client(u32::MAX);
        let session = f.session(client, butterpollo_session::session::Role::Stream);
        session.configure_link_rate(true, 0);
        session.configure_congestion(true, 0, false);
        session.bitrate.store(20_000, Ordering::Release);
        session.idr.store(false, Ordering::Release);
        let before_idr = session.stats.idr_requests.load(Ordering::Relaxed);
        let before_pair = session.client_bitrate();

        let idr_reply: serde_json::Value = serde_json::from_str(
            &backend
                .dev_fault_inject(DevFaultKind::IdrRequest, None, None)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(idr_reply["applied"], serde_json::json!(true));
        assert_eq!(idr_reply["active_session"], serde_json::json!(true));
        assert!(session.idr.load(Ordering::Acquire));
        assert_eq!(
            session.stats.idr_requests.load(Ordering::Relaxed),
            before_idr + 1
        );

        // Unimplemented UDP/reconnect faults MUST return Unsupported (never claim applied).
        assert_eq!(
            backend
                .dev_fault_inject(DevFaultKind::PacketLossPct, Some(3.5), None)
                .unwrap_err()
                .code,
            McpErrorCode::Unsupported
        );
        assert_eq!(
            backend
                .dev_fault_inject(DevFaultKind::JitterMs, Some(15.0), None)
                .unwrap_err()
                .code,
            McpErrorCode::Unsupported
        );
        assert_eq!(
            backend
                .dev_fault_inject(DevFaultKind::DisconnectReconnect, None, None)
                .unwrap_err()
                .code,
            McpErrorCode::Unsupported
        );
        assert!(!session.stopping());

        // Bandwidth cap with duration_ms applies cap and auto-expires on sweep_expired_faults.
        let cap_reply: serde_json::Value = serde_json::from_str(
            &backend
                .dev_fault_inject(DevFaultKind::BandwidthCapKbps, Some(5_000.0), Some(1_000))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(cap_reply["bandwidth_cap_kbps"], serde_json::json!(5_000));
        let expires_at = cap_reply["bandwidth_cap_expires_at_ms"].as_u64().unwrap();
        assert_eq!(session.bitrate.load(Ordering::Acquire), 5_000);
        assert!(session.congestion_active());

        let fault_state = backend.dev_fault_state().unwrap();
        assert_eq!(fault_state["bandwidth_cap_kbps"], serde_json::json!(5_000));

        // Sweeping at deadline restores full bitrate + FEC share + controller ownership cleanly.
        assert_eq!(
            backend.sweep_expired_faults(expires_at.saturating_sub(1)),
            0
        );
        assert_eq!(session.bitrate.load(Ordering::Acquire), 5_000);
        assert_eq!(backend.sweep_expired_faults(expires_at), 1);
        assert_eq!(session.client_bitrate(), before_pair);
        assert!(session.congestion_active());
        assert!(session.link_sent.live());
        assert!(backend.dev_fault_state().unwrap()["bandwidth_cap_kbps"].is_null());

        // ClearAll also restores capped bitrate cleanly.
        let _ = backend
            .dev_fault_inject(DevFaultKind::BandwidthCapKbps, Some(4_000.0), None)
            .unwrap();
        assert_eq!(session.bitrate.load(Ordering::Acquire), 4_000);
        let cleared: serde_json::Value = serde_json::from_str(
            &backend
                .dev_fault_inject(DevFaultKind::ClearAll, None, None)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(cleared["restored_sessions"], serde_json::json!(1));
        assert_eq!(session.client_bitrate(), before_pair);
        assert!(session.congestion_active());
        assert!(session.link_sent.live());
    }

    #[test]
    fn spectator_unverified_or_missing_bounds_fails_closed_for_capture_and_input() {
        let f = Fixture::new();
        let backend = StreamMcpBackend::new(Arc::clone(&f.host));
        let mut retained = butterpollo_win_display::display::Retained::inert(r"\\.\DISPLAY99");
        retained.mode = (1280, 720, 60_000, false);

        // Unverified spectator lease -> capture, mouse, text, and hotkey MUST fail closed!
        let state = Arc::new(Mutex::new(SpectatorDisplayState {
            lease_token: 1,
            output_name: r"\\.\DISPLAY99".to_owned(),
            generation: 1,
            isolated_verified: false,
            stable_identity: None,
        }));
        *backend.spectator_lease.lock().unwrap() = Some(SpectatorDisplayLease {
            initial_display_id: r"\\.\DISPLAY99".to_owned(),
            state: Arc::clone(&state),
            retained: Arc::new(retained),
            arrangement: Some(SpectatorArrangementLease::Test(Arrangement::Isolated)),
            recovery_slot: Arc::new(Mutex::new(None)),
        });
        let geom =
            display_geometry_from_metrics(1280, 720, 100, Some(r"\\.\DISPLAY99".to_owned()), true);
        let mouse_req = MouseActionReq {
            kind: rubylight_native_api::mcp_ipc::MouseActionKind::Move,
            x: Some(10.0),
            y: Some(10.0),
            to_x: None,
            to_y: None,
            button: None,
            scroll_x: 0,
            scroll_y: 0,
        };
        assert_eq!(
            backend.capture_frame_rgba().unwrap_err().code,
            McpErrorCode::Internal
        );
        assert_eq!(
            backend.inject_mouse(&mouse_req, &geom).unwrap_err().code,
            McpErrorCode::Internal
        );
        assert_eq!(
            backend.inject_text("hi").unwrap_err().code,
            McpErrorCode::Internal
        );
        assert_eq!(
            backend
                .inject_hotkey(&["Ctrl".to_owned(), "C".to_owned()])
                .unwrap_err()
                .code,
            McpErrorCode::Internal
        );

        // Even when marked verified, a non-existent display_id MUST fail closed on capture,
        // mouse, text, and hotkey rather than falling back to any physical display.
        state.lock().unwrap().isolated_verified = true;
        let expected_missing = if cfg!(windows) {
            McpErrorCode::Internal
        } else {
            McpErrorCode::Unsupported
        };
        assert_eq!(
            backend.capture_frame_rgba().unwrap_err().code,
            expected_missing
        );
        assert_eq!(
            backend.inject_mouse(&mouse_req, &geom).unwrap_err().code,
            expected_missing
        );
        assert_eq!(
            backend.inject_text("hi").unwrap_err().code,
            expected_missing
        );
        assert_eq!(
            backend
                .inject_hotkey(&["Ctrl".to_owned(), "C".to_owned()])
                .unwrap_err()
                .code,
            expected_missing
        );
    }

    #[test]
    fn raw_input_filter_distinguishes_physical_human_input_from_synthetic_and_noops() {
        let agent_tag = AGENT_SENDINPUT_EXTRA_INFO as u32;

        // Synthetic SendInput (hDevice == NULL) MUST NOT preempt.
        assert!(!is_physical_human_raw_input(RawInputEvent::Mouse {
            has_device: false,
            button_flags: 0x0001,
            last_x: 12,
            last_y: -4,
            extra_info: 0,
        }));
        assert!(!is_physical_human_raw_input(RawInputEvent::Keyboard {
            has_device: false,
            vkey: 0x41,
            flags: 0,
            extra_info: 0,
        }));

        // Events tagged with our own AGENT_SENDINPUT_EXTRA_INFO MUST NOT preempt even if has_device were true.
        assert!(!is_physical_human_raw_input(RawInputEvent::Mouse {
            has_device: true,
            button_flags: 0x0001,
            last_x: 5,
            last_y: 0,
            extra_info: agent_tag,
        }));
        assert!(!is_physical_human_raw_input(RawInputEvent::Keyboard {
            has_device: true,
            vkey: 0x41,
            flags: 0,
            extra_info: agent_tag,
        }));

        // Zero-delta mouse packet with no button/wheel flags MUST NOT preempt.
        assert!(!is_physical_human_raw_input(RawInputEvent::Mouse {
            has_device: true,
            button_flags: 0,
            last_x: 0,
            last_y: 0,
            extra_info: 0,
        }));

        // Physical mouse movement, button press, and wheel MUST preempt.
        assert!(is_physical_human_raw_input(RawInputEvent::Mouse {
            has_device: true,
            button_flags: 0,
            last_x: 1,
            last_y: 0,
            extra_info: 0,
        }));
        assert!(is_physical_human_raw_input(RawInputEvent::Mouse {
            has_device: true,
            button_flags: 0x0001,
            last_x: 0,
            last_y: 0,
            extra_info: 0,
        }));
        assert!(is_physical_human_raw_input(RawInputEvent::Mouse {
            has_device: true,
            button_flags: 0x0400, // RI_MOUSE_WHEEL
            last_x: 0,
            last_y: 0,
            extra_info: 0,
        }));

        // Physical keyboard make/break MUST preempt; empty/overrun/termsrv sync packets MUST NOT.
        assert!(is_physical_human_raw_input(RawInputEvent::Keyboard {
            has_device: true,
            vkey: 0x41, // 'A'
            flags: 0,   // RI_KEY_MAKE
            extra_info: 0,
        }));
        assert!(is_physical_human_raw_input(RawInputEvent::Keyboard {
            has_device: true,
            vkey: 0x41,
            flags: 1, // RI_KEY_BREAK
            extra_info: 0,
        }));
        assert!(!is_physical_human_raw_input(RawInputEvent::Keyboard {
            has_device: true,
            vkey: 0,
            flags: 0,
            extra_info: 0,
        }));
        assert!(!is_physical_human_raw_input(RawInputEvent::Keyboard {
            has_device: true,
            vkey: 0xFF,
            flags: 0,
            extra_info: 0,
        }));
        assert!(!is_physical_human_raw_input(RawInputEvent::Keyboard {
            has_device: true,
            vkey: 0x14,
            flags: 0x08, // RI_KEY_TERMSRV_SET_LED
            extra_info: 0,
        }));
        assert!(!is_physical_human_raw_input(RawInputEvent::Other));
    }

    #[test]
    fn spectator_foreground_and_scroll_cursor_confinement_fail_closed() {
        let spec_id = r"\\.\DISPLAY9";
        let spec_mon = Some(0x1111_usize);
        let phys_mon = Some(0x2222_usize);

        // Keyboard confinement: missing HMONITOR, null foreground HWND, null foreground monitor,
        // or physical foreground monitor MUST all fail closed.
        assert_eq!(
            check_spectator_foreground_monitor(spec_id, None, Some(0xAAA), spec_mon)
                .unwrap_err()
                .code,
            McpErrorCode::Internal
        );
        assert_eq!(
            check_spectator_foreground_monitor(spec_id, spec_mon, None, spec_mon)
                .unwrap_err()
                .code,
            McpErrorCode::Invalid
        );
        assert_eq!(
            check_spectator_foreground_monitor(spec_id, spec_mon, Some(0xAAA), None)
                .unwrap_err()
                .code,
            McpErrorCode::Invalid
        );
        assert_eq!(
            check_spectator_foreground_monitor(spec_id, spec_mon, Some(0xAAA), phys_mon)
                .unwrap_err()
                .code,
            McpErrorCode::Invalid
        );
        // Exact match succeeds.
        assert!(
            check_spectator_foreground_monitor(spec_id, spec_mon, Some(0xAAA), spec_mon).is_ok()
        );

        // Coordinate-free scroll confinement: spectator placed at (2560, 0, 1280x720).
        let spec_rect = DesktopRect {
            left: 2560,
            top: 0,
            width: 1280,
            height: 720,
        };
        // Cursor query failure or pointer on physical monitor (0..2560) fails closed.
        assert_eq!(
            check_spectator_scroll_cursor(spec_id, spec_rect, None)
                .unwrap_err()
                .code,
            McpErrorCode::Invalid
        );
        assert_eq!(
            check_spectator_scroll_cursor(spec_id, spec_rect, Some((500, 300)))
                .unwrap_err()
                .code,
            McpErrorCode::Invalid
        );
        // Exclusive right/bottom edges fail closed.
        assert_eq!(
            check_spectator_scroll_cursor(spec_id, spec_rect, Some((3840, 100)))
                .unwrap_err()
                .code,
            McpErrorCode::Invalid
        );
        assert_eq!(
            check_spectator_scroll_cursor(spec_id, spec_rect, Some((2600, 720)))
                .unwrap_err()
                .code,
            McpErrorCode::Invalid
        );
        // Inclusive interior and top-left / bottom-right-minus-1 corners succeed.
        assert!(check_spectator_scroll_cursor(spec_id, spec_rect, Some((2560, 0))).is_ok());
        assert!(check_spectator_scroll_cursor(spec_id, spec_rect, Some((3839, 719))).is_ok());
    }

    #[test]
    fn independent_watcher_retry_never_suppresses_raw_input_or_hotkey_retries() {
        // Hotkey succeeded while Raw Input failed -> MUST still retry Raw Input without touching hotkey.
        assert_eq!(
            plan_watcher_sync(
                true,
                Some("Ctrl+Alt+Esc"),
                Some("Ctrl+Alt+Esc"),
                true,
                false
            ),
            WatcherSyncPlan {
                retry_raw_input: true,
                retry_hotkey: false,
            }
        );
        // Raw Input succeeded while hotkey failed -> MUST still retry hotkey without touching Raw Input.
        assert_eq!(
            plan_watcher_sync(true, Some("Ctrl+Alt+Esc"), None, false, true),
            WatcherSyncPlan {
                retry_raw_input: false,
                retry_hotkey: true,
            }
        );
        // Hotkey spec changed while Raw Input is healthy -> retry ONLY hotkey.
        assert_eq!(
            plan_watcher_sync(
                true,
                Some("Ctrl+Shift+F12"),
                Some("Ctrl+Alt+Esc"),
                true,
                true
            ),
            WatcherSyncPlan {
                retry_raw_input: false,
                retry_hotkey: true,
            }
        );
        // Both healthy & spec unchanged -> no-op.
        assert_eq!(
            plan_watcher_sync(true, Some("Ctrl+Alt+Esc"), Some("Ctrl+Alt+Esc"), true, true),
            WatcherSyncPlan {
                retry_raw_input: false,
                retry_hotkey: false,
            }
        );
        // Disabled -> neither retries.
        assert_eq!(
            plan_watcher_sync(false, Some("Ctrl+Alt+Esc"), None, false, false),
            WatcherSyncPlan {
                retry_raw_input: false,
                retry_hotkey: false,
            }
        );

        // End-to-end health gate on StreamMcpBridge: unhealthy monitor blocks activation,
        // losing health revokes active control, and recovery allows activation again.
        let f = Fixture::new();
        let cfg = AgentGuardConfig {
            enabled: true,
            require_session_approval: false,
            prefer_spectator_virtual_display: false,
            ..Default::default()
        };
        let bridge = StreamMcpBridge::new(Arc::clone(&f.host), cfg, false);
        bridge
            .backend
            .physical_input_monitor
            .set_test_state(true, false);
        assert!(!bridge.backend.physical_input_monitor_healthy());

        let blocked = bridge.dispatcher().handle_request(
            McpIpcRequest {
                id: 1,
                version: IPC_PROTOCOL_VERSION,
                profile: McpProfile::ComputerUse,
                op: McpOp::AgentControl {
                    action: AgentControlAction::RequestControl,
                    reason: Some("unhealthy".to_owned()),
                    limit: None,
                },
            },
            100,
        );
        assert!(!blocked.ok);
        assert_eq!(blocked.error.unwrap().code, McpErrorCode::Internal);
        assert_eq!(bridge.hud_snapshot(100).state, AgentState::Idle);

        // Monitor recovers -> RequestControl succeeds.
        bridge
            .backend
            .physical_input_monitor
            .set_test_state(true, true);
        let ok = bridge.dispatcher().handle_request(
            McpIpcRequest {
                id: 2,
                version: IPC_PROTOCOL_VERSION,
                profile: McpProfile::ComputerUse,
                op: McpOp::AgentControl {
                    action: AgentControlAction::RequestControl,
                    reason: Some("healthy".to_owned()),
                    limit: None,
                },
            },
            110,
        );
        assert!(ok.ok);
        assert_eq!(bridge.hud_snapshot(110).state, AgentState::Active);

        // Monitor exits unexpectedly -> active control revoked immediately.
        bridge
            .backend
            .physical_input_monitor
            .set_test_state(true, false);
        let _ = bridge.dispatcher().on_physical_input_monitor_unhealthy(120);
        assert_eq!(bridge.hud_snapshot(120).state, AgentState::Idle);
    }

    #[test]
    fn send_text_guarded_chunks_aborts_on_mid_text_preemption_or_spectator_revocation() {
        use butterpollo_session::mcp_bridge::SpectatorLeaseExpectation;

        let f = Fixture::new();
        let backend = StreamMcpBackend::new(Arc::clone(&f.host));
        let mut retained = butterpollo_win_display::display::Retained::inert(r"\\.\DISPLAY9");
        retained.mode = (1280, 720, 60_000, false);
        let state = Arc::new(Mutex::new(SpectatorDisplayState {
            lease_token: 7,
            output_name: r"\\.\DISPLAY9".to_owned(),
            generation: 3,
            isolated_verified: true,
            stable_identity: None,
        }));
        *backend.spectator_lease.lock().unwrap() = Some(SpectatorDisplayLease {
            initial_display_id: r"\\.\DISPLAY9".to_owned(),
            state: Arc::clone(&state),
            retained: Arc::new(retained),
            arrangement: Some(SpectatorArrangementLease::Test(Arrangement::Isolated)),
            recovery_slot: Arc::new(Mutex::new(None)),
        });

        let human_epoch = Arc::new(AtomicU64::new(10));
        let guard = ExecutionGuard::new(
            Some(SpectatorLeaseExpectation {
                lease_token: 7,
                generation: 3,
            }),
            10,
            Some(Arc::clone(&human_epoch)),
        );

        // 1. Mid-text human preemption after chunk 1 aborts before chunk 2 is emitted.
        let mut emitted_chunks = 0usize;
        let long_text = "abcdefghijklmnopqrstuvwxyz";
        let res_preempt = send_text_guarded_chunks(
            long_text,
            8,
            || backend.verified_spectator_for_guard(&guard).map(|_| ()),
            |_chunk| {
                emitted_chunks += 1;
                if emitted_chunks == 1 {
                    human_epoch.fetch_add(1, Ordering::AcqRel);
                }
                Ok(())
            },
        );
        assert_eq!(res_preempt.unwrap_err().code, McpErrorCode::Preempted);
        assert_eq!(
            emitted_chunks, 1,
            "human preemption mid-text must stop before emitting chunk 2"
        );

        // 2. Mid-text spectator lease revocation aborts before chunk 2 (NEVER falls back to physical monitor!).
        let guard2 = ExecutionGuard::new(
            Some(SpectatorLeaseExpectation {
                lease_token: 7,
                generation: 3,
            }),
            11,
            Some(Arc::clone(&human_epoch)),
        );
        let mut emitted2 = 0usize;
        let res_revoke = send_text_guarded_chunks(
            long_text,
            8,
            || backend.verified_spectator_for_guard(&guard2).map(|_| ()),
            |_chunk| {
                emitted2 += 1;
                if emitted2 == 1 {
                    backend.drop_spectator_lease_by_token(7);
                }
                Ok(())
            },
        );
        assert_eq!(res_revoke.unwrap_err().code, McpErrorCode::Internal);
        assert_eq!(
            emitted2, 1,
            "spectator revocation mid-text must fail closed before emitting chunk 2"
        );

        // 3. After spectator lease is completely gone, guarded capture/mouse/text/hotkey
        //    with expected_spectator MUST fail closed (never falling back to physical displays).
        let geom =
            display_geometry_from_metrics(1280, 720, 100, Some(r"\\.\DISPLAY9".to_owned()), true);
        let mouse_req = MouseActionReq {
            kind: rubylight_native_api::mcp_ipc::MouseActionKind::Move,
            x: Some(10.0),
            y: Some(10.0),
            to_x: None,
            to_y: None,
            button: None,
            scroll_x: 0,
            scroll_y: 0,
        };
        assert_eq!(
            backend
                .capture_frame_rgba_guarded(&guard2)
                .unwrap_err()
                .code,
            McpErrorCode::Internal
        );
        assert_eq!(
            backend
                .inject_mouse_guarded(&mouse_req, &geom, &guard2)
                .unwrap_err()
                .code,
            McpErrorCode::Internal
        );
        assert_eq!(
            backend.inject_text_guarded("hi", &guard2).unwrap_err().code,
            McpErrorCode::Internal
        );
        assert_eq!(
            backend
                .inject_hotkey_guarded(&["Ctrl".to_owned(), "C".to_owned()], &guard2)
                .unwrap_err()
                .code,
            McpErrorCode::Internal
        );
    }

    #[test]
    fn stream_mcp_backend_stale_lease_token_release_never_destroys_successor_lease() {
        let f = Fixture::new();
        let backend = StreamMcpBackend::new(Arc::clone(&f.host));
        let mut retained = butterpollo_win_display::display::Retained::inert(r"\\.\DISPLAY9");
        retained.mode = (1280, 720, 60_000, false);

        // Active lease belongs to successor session with token 2 on `\\.\DISPLAY9`.
        let state = Arc::new(Mutex::new(SpectatorDisplayState {
            lease_token: 2,
            output_name: r"\\.\DISPLAY9".to_owned(),
            generation: 5,
            isolated_verified: true,
            stable_identity: None,
        }));
        *backend.spectator_lease.lock().unwrap() = Some(SpectatorDisplayLease {
            initial_display_id: r"\\.\DISPLAY9".to_owned(),
            state: Arc::clone(&state),
            retained: Arc::new(retained),
            arrangement: Some(SpectatorArrangementLease::Test(Arrangement::Isolated)),
            recovery_slot: Arc::new(Mutex::new(None)),
        });

        // Stale disconnect from predecessor session (token 1, same display name!) MUST be ignored.
        backend.release_spectator_display_lease(r"\\.\DISPLAY9", 1);
        let snap = backend
            .spectator_snapshot()
            .expect("successor lease must survive stale token 1 release");
        assert_eq!(snap.lease_token, 2);
        assert_eq!(snap.display_id, r"\\.\DISPLAY9");
        assert_eq!(snap.generation, 5);
        assert!(snap.isolated_verified);

        // Matching token 2 release tears down cleanly.
        backend.release_spectator_display_lease(r"\\.\DISPLAY9", 2);
        assert!(backend.spectator_snapshot().is_none());
    }

    #[test]
    fn concurrent_dev_fault_expiry_and_replacement_preserves_true_original_bitrate() {
        let f = Fixture::new();
        let backend = Arc::new(StreamMcpBackend::new(Arc::clone(&f.host)));
        backend.set_runtime_metadata(default_host_endpoint(), true);

        let client = f.client(u32::MAX);
        let session = f.session(client, butterpollo_session::session::Role::Stream);
        session.configure_link_rate(true, 0);
        session.configure_congestion(true, 0, false);
        session.bitrate.store(20_000, Ordering::Release);
        let original_pair = session.client_bitrate();

        // Race expiry sweep against concurrent bandwidth cap replacement across many rounds.
        for _ in 0..32 {
            let cap_reply: serde_json::Value = serde_json::from_str(
                &backend
                    .dev_fault_inject(DevFaultKind::BandwidthCapKbps, Some(5_000.0), Some(1_000))
                    .unwrap(),
            )
            .unwrap();
            let expires_at = cap_reply["bandwidth_cap_expires_at_ms"].as_u64().unwrap();
            assert_eq!(session.bitrate.load(Ordering::Acquire), 5_000);

            let barrier = Arc::new(std::sync::Barrier::new(2));
            let b_sweep = Arc::clone(&backend);
            let bar_sweep = Arc::clone(&barrier);
            let t_sweep = std::thread::spawn(move || {
                bar_sweep.wait();
                b_sweep.sweep_expired_faults(expires_at);
            });

            let b_replace = Arc::clone(&backend);
            let bar_replace = Arc::clone(&barrier);
            let t_replace = std::thread::spawn(move || {
                bar_replace.wait();
                b_replace
                    .dev_fault_inject(DevFaultKind::BandwidthCapKbps, Some(3_000.0), None)
                    .unwrap();
            });

            t_sweep.join().unwrap();
            t_replace.join().unwrap();

            assert_eq!(session.bitrate.load(Ordering::Acquire), 3_000);
            let _ = backend
                .dev_fault_inject(DevFaultKind::ClearAll, None, None)
                .unwrap();
            assert_eq!(
                session.client_bitrate(),
                original_pair,
                "concurrent expiry + replacement must NEVER snapshot the expiring 5000 kbps cap as baseline"
            );
            assert!(session.congestion_active());
            assert!(session.link_sent.live());
        }
    }

    #[test]
    fn spectator_monitor_identity_rejects_reassigned_physical_or_drifted_display_and_accepts_exact_match()
     {
        let rect = DesktopRect {
            left: 3840,
            top: 0,
            width: 1280,
            height: 720,
        };
        let owned_vdd = LiveMonitorCandidate {
            display_name: r"\\.\DISPLAY9".to_owned(),
            device_id: "{rby-spectator-258}".to_owned(),
            monitor_device_path:
                r"\\?\DISPLAY#RBY0001#1&28a6823a&0&UID258#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"
                    .to_owned(),
            adapter_luid: (0x100, 0),
            target_id: 258,
            is_rubylight: true,
            is_known_physical: false,
            driver_owned: true,
            rect: Some(rect),
            dpi_scale_pct: 125,
        };
        let physical_primary = LiveMonitorCandidate {
            display_name: r"\\.\DISPLAY1".to_owned(),
            device_id: "{del-physical-1}".to_owned(),
            monitor_device_path:
                r"\\?\DISPLAY#DEL408A#5&1234&0&UID1#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"
                    .to_owned(),
            adapter_luid: (0x200, 0),
            target_id: 1,
            is_rubylight: false,
            is_known_physical: true,
            driver_owned: false,
            rect: Some(DesktopRect {
                left: 0,
                top: 0,
                width: 2560,
                height: 1440,
            }),
            dpi_scale_pct: 100,
        };

        // 1. Capture stable identity succeeds ONLY for the unique Rubylight virtual monitor.
        let expected_id = extract_spectator_identity(
            &[physical_primary.clone(), owned_vdd.clone()],
            r"\\.\DISPLAY9",
            4,
        )
        .expect("owned Rubylight virtual monitor identity");
        assert!(
            extract_spectator_identity(std::slice::from_ref(&physical_primary), r"\\.\DISPLAY1", 4)
                .is_none(),
            "physical display must never yield spectator identity"
        );

        // 2. Exact stable identity + Retained target + Arrangement::Isolated succeeds.
        assert_eq!(
            match_spectator_monitor(
                r"\\.\DISPLAY9",
                Some(&expected_id),
                Some((r"\\.\DISPLAY9", 4)),
                Some(&[physical_primary.clone(), owned_vdd.clone()]),
                true,
            ),
            Ok((rect, 125))
        );

        // 3. Matching OS display name (`\\.\DISPLAY9`) reassigned to a PHYSICAL monitor MUST fail closed!
        let physical_reassigned = LiveMonitorCandidate {
            display_name: r"\\.\DISPLAY9".to_owned(),
            ..physical_primary.clone()
        };
        assert!(
            match_spectator_monitor(
                r"\\.\DISPLAY9",
                Some(&expected_id),
                Some((r"\\.\DISPLAY9", 4)),
                Some(&[physical_reassigned]),
                true,
            )
            .is_err(),
            "physical monitor reusing \\\\.\\DISPLAY9 must be rejected"
        );

        // 4. Matching OS display name whose adapter_luid / target_id / device_id / path changed MUST fail closed!
        let different_target = LiveMonitorCandidate {
            target_id: 259,
            ..owned_vdd.clone()
        };
        assert!(
            match_spectator_monitor(
                r"\\.\DISPLAY9",
                Some(&expected_id),
                Some((r"\\.\DISPLAY9", 4)),
                Some(&[different_target]),
                true,
            )
            .is_err()
        );
        let different_adapter = LiveMonitorCandidate {
            adapter_luid: (0x999, 0),
            ..owned_vdd.clone()
        };
        assert!(
            match_spectator_monitor(
                r"\\.\DISPLAY9",
                Some(&expected_id),
                Some((r"\\.\DISPLAY9", 4)),
                Some(&[different_adapter]),
                true,
            )
            .is_err()
        );

        // 5. Missing stable identity, unavailable DisplayConfig (no GDI name-only fallback!),
        //    broken arrangement, or drifted Retained generation before recovery MUST fail closed!
        assert!(
            match_spectator_monitor(
                r"\\.\DISPLAY9",
                None,
                Some((r"\\.\DISPLAY9", 4)),
                Some(std::slice::from_ref(&owned_vdd)),
                true,
            )
            .is_err()
        );
        assert!(
            match_spectator_monitor(
                r"\\.\DISPLAY9",
                Some(&expected_id),
                Some((r"\\.\DISPLAY9", 4)),
                None,
                true,
            )
            .is_err()
        );
        assert!(
            match_spectator_monitor(
                r"\\.\DISPLAY9",
                Some(&expected_id),
                Some((r"\\.\DISPLAY9", 4)),
                Some(std::slice::from_ref(&owned_vdd)),
                false,
            )
            .is_err()
        );
        assert!(
            match_spectator_monitor(
                r"\\.\DISPLAY9",
                Some(&expected_id),
                Some((r"\\.\DISPLAY9", 5)),
                Some(&[owned_vdd]),
                true,
            )
            .is_err()
        );

        // 6. Topology/identity mismatch immediately invalidates isolated_verified + stable_identity
        //    and bumps generation for the matching lease token without disturbing a successor token.
        let f = Fixture::new();
        let backend = StreamMcpBackend::new(Arc::clone(&f.host));
        let mut retained = butterpollo_win_display::display::Retained::inert(r"\\.\DISPLAY9");
        retained.mode = (1280, 720, 60_000, false);
        let state = Arc::new(Mutex::new(SpectatorDisplayState {
            lease_token: 4,
            output_name: r"\\.\DISPLAY9".to_owned(),
            generation: 2,
            isolated_verified: true,
            stable_identity: Some(expected_id),
        }));
        *backend.spectator_lease.lock().unwrap() = Some(SpectatorDisplayLease {
            initial_display_id: r"\\.\DISPLAY9".to_owned(),
            state: Arc::clone(&state),
            retained: Arc::new(retained),
            arrangement: Some(SpectatorArrangementLease::Test(Arrangement::Isolated)),
            recovery_slot: Arc::new(Mutex::new(None)),
        });
        // Mismatched token leaves token 4 verified.
        backend.invalidate_spectator_lease(3, "stale token");
        assert!(backend.spectator_snapshot().unwrap().isolated_verified);
        // Matching token invalidates immediately.
        backend.invalidate_spectator_lease(4, "reassigned to physical monitor");
        let invalidated = backend.spectator_snapshot().unwrap();
        assert!(!invalidated.isolated_verified);
        assert!(invalidated.monitor_identity.is_none());
        assert_eq!(invalidated.generation, 3);
    }

    #[test]
    fn spectator_rejects_other_rby_virtual_display_without_driver_ownership_across_lifecycle() {
        let rect = DesktopRect {
            left: 3840,
            top: 0,
            width: 1280,
            height: 720,
        };
        let owned_vdd = LiveMonitorCandidate {
            display_name: r"\\.\DISPLAY9".to_owned(),
            device_id: "{rby-spectator-258}".to_owned(),
            monitor_device_path:
                r"\\?\DISPLAY#RBY0001#1&28a6823a&0&UID258#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"
                    .to_owned(),
            adapter_luid: (0x100, 0),
            target_id: 258,
            is_rubylight: true,
            is_known_physical: false,
            driver_owned: true,
            rect: Some(rect),
            dpi_scale_pct: 100,
        };
        // A DIFFERENT Rubylight (`RBY`) virtual display (e.g. another session's
        // VDD) that Windows reassigned the same OS display name (`\\.\DISPLAY9`).
        // `is_rubylight == true` and `is_known_physical == false`, but driver
        // ownership (`Retained::owns_monitor`) is `false`!
        let foreign_rby_same_name = LiveMonitorCandidate {
            display_name: r"\\.\DISPLAY9".to_owned(),
            device_id: "{rby-other-session-301}".to_owned(),
            monitor_device_path:
                r"\\?\DISPLAY#RBY0001#1&28a6823a&0&UID301#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"
                    .to_owned(),
            adapter_luid: (0x100, 0),
            target_id: 301,
            is_rubylight: true,
            is_known_physical: false,
            driver_owned: false,
            rect: Some(rect),
            dpi_scale_pct: 100,
        };
        let physical_primary = LiveMonitorCandidate {
            display_name: r"\\.\DISPLAY1".to_owned(),
            device_id: "{del-physical-1}".to_owned(),
            monitor_device_path:
                r"\\?\DISPLAY#DEL408A#5&1234&0&UID1#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"
                    .to_owned(),
            adapter_luid: (0x200, 0),
            target_id: 1,
            is_rubylight: false,
            is_known_physical: true,
            driver_owned: false,
            rect: Some(DesktopRect {
                left: 0,
                top: 0,
                width: 2560,
                height: 1440,
            }),
            dpi_scale_pct: 100,
        };

        // 1. Acquisition MUST reject another RBY virtual display reassigned `\\.\DISPLAY9`.
        let foreign_topology = [physical_primary.clone(), foreign_rby_same_name.clone()];
        assert!(
            extract_spectator_identity(&foreign_topology, r"\\.\DISPLAY9", 1).is_none(),
            "unrelated RBY display with driver_owned=false must never establish spectator identity"
        );
        let (acq_ok, acq_id) =
            evaluate_spectator_acquisition(Ok(&foreign_topology), r"\\.\DISPLAY9", 1, true, true);
        assert!(acq_id.is_none());
        assert!(
            !verify_isolated_placement(Arrangement::Isolated, acq_ok && acq_id.is_some()),
            "acquisition must fail closed when \\\\.\\DISPLAY9 belongs to another RBY virtual display"
        );

        // Establish a legitimate verified identity for the real driver-owned display.
        let valid_topology = [physical_primary.clone(), owned_vdd.clone()];
        let expected_id = extract_spectator_identity(&valid_topology, r"\\.\DISPLAY9", 1)
            .expect("driver-owned RBY virtual display establishes identity");

        // 2. Recovery MUST reject another RBY virtual display reassigned `\\.\DISPLAY9`
        //    and leave isolation invalidated.
        let state = Mutex::new(SpectatorDisplayState {
            lease_token: 7,
            output_name: r"\\.\DISPLAY9".to_owned(),
            generation: 2,
            isolated_verified: true,
            stable_identity: Some(expected_id.clone()),
        });
        let recovery_err = run_spectator_recovery_step(&state, || {
            let (ok, id) = evaluate_spectator_acquisition(
                Ok(&foreign_topology),
                r"\\.\DISPLAY9",
                2,
                true,
                true,
            );
            let verified = verify_isolated_placement(Arrangement::Isolated, ok && id.is_some());
            Ok((r"\\.\DISPLAY9".to_owned(), id, verified))
        });
        assert!(
            recovery_err.is_err(),
            "recovery must fail closed when another RBY virtual display took \\\\.\\DISPLAY9"
        );
        let after_recovery = state.lock().unwrap().clone();
        assert!(!after_recovery.isolated_verified);
        assert!(after_recovery.stable_identity.is_none());
        assert_eq!(after_recovery.generation, 4);

        // 3. Live verification MUST reject:
        //    (a) another RBY virtual display reassigned `\\.\DISPLAY9` (`driver_owned == false`),
        //    (b) even a matching hardware identity once `driver_owned == false`,
        //    (c) ambiguous topologies where two routes claim `driver_owned == true`.
        assert!(
            verify_live_spectator_query(
                r"\\.\DISPLAY9",
                Some(&expected_id),
                Some((r"\\.\DISPLAY9", 1)),
                Ok((&foreign_topology, true)),
            )
            .is_err(),
            "live verification must reject another RBY display reassigned \\\\.\\DISPLAY9"
        );
        let unowned_same_identity = LiveMonitorCandidate {
            driver_owned: false,
            ..owned_vdd.clone()
        };
        let err = match_spectator_monitor(
            r"\\.\DISPLAY9",
            Some(&expected_id),
            Some((r"\\.\DISPLAY9", 1)),
            Some(&[physical_primary.clone(), unowned_same_identity]),
            true,
        )
        .expect_err(
            "live verification must require driver-backed ownership even if identity matches",
        );
        assert!(
            err.contains("not owned by the active retained spectator virtual display driver lease"),
            "unexpected error: {err}"
        );
        let second_driver_owned = LiveMonitorCandidate {
            display_name: r"\\.\DISPLAY10".to_owned(),
            device_id: "{rby-dup-owned-302}".to_owned(),
            monitor_device_path:
                r"\\?\DISPLAY#RBY0001#1&28a6823a&0&UID302#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"
                    .to_owned(),
            target_id: 302,
            ..owned_vdd.clone()
        };
        assert!(
            extract_spectator_identity(
                &[owned_vdd.clone(), second_driver_owned.clone()],
                r"\\.\DISPLAY9",
                1,
            )
            .is_none(),
            "ambiguous multiple driver-owned routes must be rejected during identity extraction"
        );
        assert!(
            match_spectator_monitor(
                r"\\.\DISPLAY9",
                Some(&expected_id),
                Some((r"\\.\DISPLAY9", 1)),
                Some(&[owned_vdd, second_driver_owned]),
                true,
            )
            .is_err(),
            "ambiguous multiple driver-owned routes must be rejected during live verification"
        );
    }

    #[test]
    fn spectator_verification_fails_closed_when_strict_active_route_query_fails() {
        let expected_id = SpectatorMonitorIdentity {
            device_id: "{rby-spectator-258}".to_owned(),
            monitor_device_path:
                r"\\?\DISPLAY#RBY0001#1&28a6823a&0&UID258#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"
                    .to_owned(),
            adapter_luid: (0x100, 0),
            target_id: 258,
            retained_generation: 3,
        };

        for err_msg in [
            "DisplayConfig source-name query failed for adapter (0x200, 0) source 1",
            "DisplayConfig target-name query failed for adapter (0x200, 0) target 1",
        ] {
            // 1. Acquisition fails closed on incomplete active-route enumeration.
            let (acq_ok, acq_id) =
                evaluate_spectator_acquisition(Err(err_msg), r"\\.\DISPLAY9", 3, true, true);
            assert!(!acq_ok);
            assert!(acq_id.is_none());
            assert!(!verify_isolated_placement(
                Arrangement::Isolated,
                acq_ok && acq_id.is_some()
            ));

            // 2. Recovery fails closed on incomplete active-route enumeration.
            let state = Mutex::new(SpectatorDisplayState {
                lease_token: 9,
                output_name: r"\\.\DISPLAY9".to_owned(),
                generation: 1,
                isolated_verified: true,
                stable_identity: Some(expected_id.clone()),
            });
            let rec = run_spectator_recovery_step(&state, || {
                let (ok, id) =
                    evaluate_spectator_acquisition(Err(err_msg), r"\\.\DISPLAY9", 3, true, true);
                let verified = verify_isolated_placement(Arrangement::Isolated, ok && id.is_some());
                Ok((r"\\.\DISPLAY9".to_owned(), id, verified))
            });
            assert!(rec.is_err());
            let st = state.lock().unwrap().clone();
            assert!(!st.isolated_verified);
            assert!(st.stable_identity.is_none());
            assert_eq!(st.generation, 3);

            // 3. Live verification fails closed instead of accepting an incomplete candidate list.
            let live_err = verify_live_spectator_query(
                r"\\.\DISPLAY9",
                Some(&expected_id),
                Some((r"\\.\DISPLAY9", 3)),
                Err(err_msg),
            )
            .expect_err("incomplete strict active-route query must fail closed");
            assert!(
                live_err.contains(err_msg),
                "error should propagate strict query failure reason: {live_err}"
            );
        }
    }

    #[test]
    fn dead_hotkey_worker_triggers_watchdog_retry_while_raw_input_stays_healthy() {
        let f = Fixture::new();
        let cfg = AgentGuardConfig {
            enabled: true,
            panic_hotkey: "Ctrl+Alt+Esc".to_owned(),
            ..Default::default()
        };
        let bridge = StreamMcpBridge::new(Arc::clone(&f.host), cfg, false);

        // Simulate both Raw Input and the panic hotkey worker starting up healthy.
        bridge
            .backend
            .physical_input_monitor
            .set_test_state(true, true);
        bridge
            .raw_input_watcher_active
            .store(true, Ordering::Release);
        let hotkey_alive = Arc::new(AtomicBool::new(true));
        bridge.panic_hotkey.attach(Arc::clone(&hotkey_alive));

        assert!(bridge.raw_input_watcher_active());
        assert!(bridge.panic_hotkey_registered());
        assert_eq!(
            plan_watcher_sync(
                true,
                Some("Ctrl+Alt+Esc"),
                Some("Ctrl+Alt+Esc"),
                bridge.panic_hotkey_registered(),
                bridge.raw_input_watcher_active(),
            ),
            WatcherSyncPlan {
                retry_raw_input: false,
                retry_hotkey: false,
            }
        );

        // Simulate `AliveGuard::drop` clearing the hotkey worker's liveness atomic
        // on unexpected thread exit while Raw Input remains completely healthy.
        hotkey_alive.store(false, Ordering::Release);

        assert!(
            bridge.raw_input_watcher_active(),
            "Raw Input remains healthy"
        );
        assert!(
            !bridge.panic_hotkey_registered(),
            "exited hotkey worker must immediately report unregistered"
        );
        assert!(
            !bridge.raw_input_watcher_active() || !bridge.panic_hotkey_registered(),
            "watchdog predicate must wake sync_watchers even while Raw Input stays healthy"
        );
        assert_eq!(
            plan_watcher_sync(
                true,
                Some("Ctrl+Alt+Esc"),
                Some("Ctrl+Alt+Esc"),
                bridge.panic_hotkey_registered(),
                bridge.raw_input_watcher_active(),
            ),
            WatcherSyncPlan {
                retry_raw_input: false,
                retry_hotkey: true,
            }
        );
    }

    #[test]
    fn panic_kill_switch_preserves_successor_spectator_lease_while_interrupting_workstation() {
        use crate::workstation::{
            WorkstationRuntime,
            recovery::{Mutation, Outcome, Recovery},
            worker::{self, Action, Inventory},
        };
        use butterpollo_session::workstation::{
            self as ws,
            child::{ChildDesktop, ChildSessions},
            provider::{ProviderFrame, ProviderSession},
        };
        use std::net::TcpListener;

        fn test_evidence(sample: u64) -> ws::IsolationEvidence {
            ws::IsolationEvidence {
                sample,
                session: ws::SessionEvidence {
                    target: ws::SessionIdentity {
                        provider: "test".into(),
                        session_id: 2,
                        account: "account".into(),
                        logon_id: 7,
                        desktop: "default".into(),
                        worker_pid: 11,
                        worker_created: 12,
                    },
                    console_session_id: 1,
                    console_account: "account".into(),
                    target_active: true,
                    console_active: true,
                },
                media: ws::MediaBoundary {
                    display_lease: 1,
                    audio_lease: 2,
                    display_bound: true,
                    audio_bound: true,
                },
                input: ws::InputBoundary {
                    desktop_lease: 3,
                    targets_worker: true,
                    console_isolated: true,
                    supported: true,
                },
                clipboard: ws::ClipboardBoundary {
                    clipboard_lease: 4,
                    isolated: true,
                },
                device: ws::DeviceBoundary {
                    device_lease: 5,
                    isolated: true,
                },
            }
        }

        struct TestDesktop;
        impl ChildDesktop for TestDesktop {
            fn connect(&mut self, _: u64) -> worker::Result<ChildSessions> {
                Ok(ChildSessions {
                    parent: 1,
                    child: 2,
                })
            }
            fn recheck(&mut self, g: u64) -> worker::Result<ChildSessions> {
                self.connect(g)
            }
            fn pinned_worker(&self, _: u64) -> worker::Result<Option<ws::SessionEvidence>> {
                Ok(Some(test_evidence(1).session))
            }
            fn end(&mut self, _: u64) -> worker::Result<()> {
                Ok(())
            }
        }

        struct InterruptSpy {
            interrupted: Arc<AtomicBool>,
        }
        impl Recovery for InterruptSpy {
            fn restore_if_owned(&self, _: &Mutation) -> anyhow::Result<Outcome> {
                Ok(Outcome::AlreadyReleased)
            }
        }
        impl worker::Services for InterruptSpy {
            fn interrupt(&self) {
                self.interrupted.store(true, Ordering::Release);
            }
            fn approved(&self) -> Option<ws::catalog::Approved> {
                Some(Default::default())
            }
            fn observe(&self, _: &ProviderSession) -> worker::Result<ws::IsolationEvidence> {
                Ok(test_evidence(2))
            }
            fn first_frame(
                &self,
                s: &ProviderSession,
                presentation: ws::PresentationId,
            ) -> worker::Result<ProviderFrame> {
                Ok(ProviderFrame {
                    identity: s.identity.clone(),
                    presentation,
                    sequence: 1,
                })
            }
            fn effects(&self, _: u64, _: ws::Effects) -> worker::Result<()> {
                Ok(())
            }
            fn shutdown(&self, _: u64) -> worker::Result<()> {
                Ok(())
            }
            fn inventory(&self, _: &ProviderSession) -> worker::Result<Inventory> {
                Ok(Inventory::default())
            }
            fn plan(&self, _: u64, _: &Action) -> worker::Result<Vec<Mutation>> {
                Ok(vec![])
            }
            fn execute(
                &self,
                _: &ProviderSession,
                _: &Action,
                _: &dyn Fn() -> bool,
            ) -> worker::Result<()> {
                Ok(())
            }
        }

        let f = Fixture::new();
        let interrupted = Arc::new(AtomicBool::new(false));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        WorkstationRuntime::register_test(
            &f.host,
            &test_evidence(1),
            Arc::new(InterruptSpy {
                interrupted: Arc::clone(&interrupted),
            }),
            listener,
            TestDesktop,
        )
        .unwrap();

        let backend = StreamMcpBackend::new(Arc::clone(&f.host));
        let make_lease = |token: u64, output: &str| {
            let mut retained = butterpollo_win_display::display::Retained::inert(output);
            retained.mode = (1280, 720, 60_000, false);
            SpectatorDisplayLease {
                initial_display_id: output.to_owned(),
                state: Arc::new(Mutex::new(SpectatorDisplayState {
                    lease_token: token,
                    output_name: output.to_owned(),
                    generation: 1,
                    isolated_verified: true,
                    stable_identity: None,
                })),
                retained: Arc::new(retained),
                arrangement: Some(SpectatorArrangementLease::Test(Arrangement::Isolated)),
                recovery_slot: Arc::new(Mutex::new(None)),
            }
        };

        // 1. Predecessor lease (token 1) is released by token during panic kill switch.
        *backend.spectator_lease.lock().unwrap() = Some(make_lease(1, r"\\.\DISPLAY9"));
        backend.release_spectator_display_lease(r"\\.\DISPLAY9", 1);
        assert!(backend.spectator_snapshot().is_none());

        // 2. Concurrent local reset + successor acquisition mints token 2 BEFORE older
        //    `on_panic_kill_switch()` runs.
        *backend.spectator_lease.lock().unwrap() = Some(make_lease(2, r"\\.\DISPLAY9"));

        // 3. Older `on_panic_kill_switch()` executes: workstation interrupt MUST fire,
        //    while successor spectator lease token 2 MUST survive untouched!
        backend.on_panic_kill_switch();
        assert!(
            interrupted.load(Ordering::Acquire),
            "on_panic_kill_switch must still interrupt active WorkstationRuntime"
        );
        let surviving = backend
            .spectator_snapshot()
            .expect("successor spectator lease token 2 must survive on_panic_kill_switch");
        assert_eq!(surviving.lease_token, 2);
        assert_eq!(surviving.display_id, r"\\.\DISPLAY9");
        assert!(surviving.isolated_verified);
    }

    #[test]
    fn spectator_single_snapshot_derivation_stays_consistent_across_recovery() {
        let mut retained = butterpollo_win_display::display::Retained::inert(r"\\.\DISPLAY9");
        retained.mode = (1920, 1080, 60_000, false);
        let state = Arc::new(Mutex::new(SpectatorDisplayState {
            lease_token: 10,
            output_name: r"\\.\DISPLAY9".to_owned(),
            generation: 2,
            isolated_verified: true,
            stable_identity: None,
        }));
        let lease = SpectatorDisplayLease {
            initial_display_id: r"\\.\DISPLAY9".to_owned(),
            state: Arc::clone(&state),
            retained: Arc::new(retained),
            arrangement: Some(SpectatorArrangementLease::Test(Arrangement::Isolated)),
            recovery_slot: Arc::new(Mutex::new(None)),
        };

        // 1. `snapshot_and_info()` derives info directly from the single snapshot read.
        let (snap, info) = lease.snapshot_and_info();
        assert_eq!(info.display_id, snap.display_id);
        assert_eq!(info.isolated, snap.isolated_verified);
        assert_eq!((info.width, info.height), (1920, 1080));

        // 2. `retokenize_snapshot_and_info` atomically mints a new token and returns
        //    consistent (snap, info) from the same lock acquisition.
        let (re_snap, re_info) = lease
            .retokenize_snapshot_and_info(11, 10, 2)
            .expect("matching token/generation retokenizes cleanly");
        assert_eq!(re_snap.lease_token, 11);
        assert_eq!(re_snap.generation, 3);
        assert_eq!(re_info.display_id, re_snap.display_id);
        assert_eq!(re_info.isolated, re_snap.isolated_verified);
        assert!(re_info.isolated);

        // 3. If recovery changed generation or invalidated isolation before retokenize,
        //    `retokenize_snapshot_and_info` refuses to return mismatched metadata.
        {
            let mut st = state.lock().unwrap();
            st.output_name = r"\\.\DISPLAY12".to_owned();
            st.generation = 4;
            st.isolated_verified = false;
        }
        assert!(
            lease.retokenize_snapshot_and_info(12, 11, 3).is_none(),
            "stale pre-recovery token/generation must not retokenize"
        );
        assert!(
            lease.retokenize_snapshot_and_info(12, 11, 4).is_none(),
            "unverified lease must not retokenize"
        );
        let (unv_snap, unv_info) = lease.snapshot_and_info();
        assert_eq!(unv_info.display_id, unv_snap.display_id);
        assert_eq!(unv_info.isolated, unv_snap.isolated_verified);
        assert!(!unv_info.isolated);
    }
}
