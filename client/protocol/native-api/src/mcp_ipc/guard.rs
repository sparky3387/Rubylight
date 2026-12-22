//! Non-negotiable MCP safety guardrail state machine.
//!
//! Enforces disabled-by-default agent control, explicit per-session human
//! approval, immediate human-input preemption with cooldown, global panic
//! kill switch, sliding 1-second rate limiting, stuck-key/button watchdog
//! release, disconnect cleanup, and a bounded redacted audit ring buffer.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use super::{
    AgentActionEntry, AgentActionOutcome, AgentHudSnapshot, AgentState, DEFAULT_PANIC_HOTKEY,
    McpErrorCode, McpIpcError, MouseButton, redact_clipboard_summary,
};

/// Maximum number of entries retained in the in-memory audit ring buffer.
pub const MAX_AUDIT_ENTRIES: usize = 64;
/// Number of most-recent audit entries included in [`AgentHudSnapshot`].
pub const HUD_AUDIT_TAIL_LEN: usize = 5;
/// Lower clamp bound for [`AgentGuardConfig::max_actions_per_sec`].
pub const MIN_MAX_ACTIONS_PER_SEC: u32 = 1;
/// Upper clamp bound for [`AgentGuardConfig::max_actions_per_sec`].
pub const MAX_MAX_ACTIONS_PER_SEC: u32 = 60;
/// Sliding window duration used for per-second action rate limiting.
const RATE_LIMIT_WINDOW_MS: u64 = 1_000;

/// Configuration for [`AgentGuard`].
///
/// Defaults are fail-closed: agent control starts disabled, requires explicit
/// human session approval, rate-limits actions to 10/s, pauses 5 s on human
/// input, releases stuck inputs after 5 s of inactivity, and prefers an
/// isolated spectator virtual display.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentGuardConfig {
    pub enabled: bool,
    pub require_session_approval: bool,
    pub panic_hotkey: String,
    pub human_takeover_cooldown_ms: u64,
    pub max_actions_per_sec: u32,
    pub stuck_key_timeout_ms: u64,
    pub prefer_spectator_virtual_display: bool,
}

impl Default for AgentGuardConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            require_session_approval: true,
            panic_hotkey: DEFAULT_PANIC_HOTKEY.to_owned(),
            human_takeover_cooldown_ms: 5_000,
            max_actions_per_sec: 10,
            stuck_key_timeout_ms: 5_000,
            prefer_spectator_virtual_display: true,
        }
    }
}

impl AgentGuardConfig {
    fn normalized(mut self) -> Self {
        self.max_actions_per_sec = self
            .max_actions_per_sec
            .clamp(MIN_MAX_ACTIONS_PER_SEC, MAX_MAX_ACTIONS_PER_SEC);
        if self.panic_hotkey.trim().is_empty() {
            self.panic_hotkey = DEFAULT_PANIC_HOTKEY.to_owned();
        }
        self
    }
}

/// Held keyboard keys and mouse buttons that the host or client input injector
/// must release immediately.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldRelease {
    pub keys: Vec<String>,
    pub buttons: Vec<MouseButton>,
}

impl HeldRelease {
    /// Returns `true` when no keys or mouse buttons need releasing.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty()
    }
}

/// Stateful safety guardrail shared by Nightjar Desktop and Rubylight Host.
pub struct AgentGuard {
    config: AgentGuardConfig,
    state: AgentState,
    preempt_epoch: u64,
    resume_after_ms: Option<u64>,
    last_activity_ms: u64,
    held_keys: BTreeMap<String, u64>,
    held_buttons: BTreeMap<MouseButton, u64>,
    action_timestamps_ms: VecDeque<u64>,
    audit: VecDeque<AgentActionEntry>,
}

impl AgentGuard {
    /// Creates a new guardrail starting in [`AgentState::Disabled`] (unless
    /// `config.enabled` is `true`, in which case it starts in [`AgentState::Idle`]).
    pub fn new(config: AgentGuardConfig) -> Self {
        let config = config.normalized();
        let state = if config.enabled {
            AgentState::Idle
        } else {
            AgentState::Disabled
        };
        Self {
            config,
            state,
            preempt_epoch: 0,
            resume_after_ms: None,
            last_activity_ms: 0,
            held_keys: BTreeMap::new(),
            held_buttons: BTreeMap::new(),
            action_timestamps_ms: VecDeque::new(),
            audit: VecDeque::new(),
        }
    }

    /// Returns the normalized active configuration.
    pub fn config(&self) -> &AgentGuardConfig {
        &self.config
    }

    /// Monotonically incremented whenever control is preempted, denied, killed,
    /// disabled, or disconnected. Callers can compare this to drop stale queued actions.
    pub fn preempt_epoch(&self) -> u64 {
        self.preempt_epoch
    }

    /// Number of currently tracked held keyboard keys.
    pub fn held_keys_count(&self) -> usize {
        self.held_keys.len()
    }

    /// Number of currently tracked held mouse buttons.
    pub fn held_buttons_count(&self) -> usize {
        self.held_buttons.len()
    }

    /// Number of entries currently stored in the bounded audit ring buffer.
    pub fn audit_len(&self) -> usize {
        self.audit.len()
    }

    /// Updates guardrail configuration.
    ///
    /// Disabling immediately revokes any active lease, clears the rate-limit
    /// window, increments `preempt_epoch`, and returns all held keys/buttons to release.
    pub fn update_config(&mut self, config: AgentGuardConfig) -> HeldRelease {
        let config = config.normalized();
        let was_enabled = self.config.enabled;
        let now_enabled = config.enabled;
        self.config = config;

        if !now_enabled {
            self.state = AgentState::Disabled;
            self.resume_after_ms = None;
            self.action_timestamps_ms.clear();
            self.preempt_epoch = self.preempt_epoch.saturating_add(1);
            return self.release_all_held();
        }

        if !was_enabled && self.state == AgentState::Disabled {
            self.state = AgentState::Idle;
            self.resume_after_ms = None;
        }
        HeldRelease::default()
    }

    /// Returns remaining human-takeover cooldown in milliseconds at `now_ms`.
    pub fn cooldown_remaining_ms(&self, now_ms: u64) -> u64 {
        if self.state != AgentState::HumanPaused {
            return 0;
        }
        self.resume_after_ms
            .map(|end| end.saturating_sub(now_ms))
            .unwrap_or(0)
    }

    /// Returns the effective [`AgentState`] at `now_ms`.
    ///
    /// After a human-takeover cooldown expires, `HumanPaused` reports as
    /// [`AgentState::Idle`], requiring a fresh [`Self::request_control`] before
    /// actions can resume.
    pub fn state(&self, now_ms: u64) -> AgentState {
        if !self.config.enabled {
            return AgentState::Disabled;
        }
        if self.state == AgentState::HumanPaused && now_ms >= self.resume_after_ms.unwrap_or(0) {
            return AgentState::Idle;
        }
        self.state
    }

    /// Requests an agent control lease.
    ///
    /// Transitions to [`AgentState::AwaitingApproval`] when
    /// `require_session_approval` is enabled, otherwise directly to
    /// [`AgentState::Active`].
    pub fn request_control(
        &mut self,
        now_ms: u64,
        reason: Option<&str>,
    ) -> Result<AgentState, McpIpcError> {
        self.expire_cooldown_if_elapsed(now_ms);
        let summary = reason.unwrap_or("request_control");

        if !self.config.enabled {
            self.push_audit(now_ms, "agent_control", summary, AgentActionOutcome::Denied);
            return Err(McpIpcError::new(
                McpErrorCode::Disabled,
                "agent control is disabled",
            ));
        }

        if self.state == AgentState::Killed {
            self.push_audit(now_ms, "agent_control", summary, AgentActionOutcome::Denied);
            return Err(McpIpcError::new(
                McpErrorCode::KillSwitch,
                "panic kill switch is active; reset from the host or client UI",
            ));
        }

        if self.state == AgentState::HumanPaused {
            let rem = self.cooldown_remaining_ms(now_ms);
            self.push_audit(
                now_ms,
                "agent_control",
                format!("blocked by human cooldown ({rem} ms remaining)"),
                AgentActionOutcome::Preempted,
            );
            return Err(McpIpcError::new(
                McpErrorCode::Preempted,
                format!("human takeover cooldown active ({rem} ms remaining)"),
            ));
        }

        match self.state {
            AgentState::Active => Ok(AgentState::Active),
            AgentState::AwaitingApproval => Ok(AgentState::AwaitingApproval),
            AgentState::Idle | AgentState::Disabled => {
                if self.config.require_session_approval {
                    self.state = AgentState::AwaitingApproval;
                    self.push_audit(
                        now_ms,
                        "agent_control",
                        format!("awaiting approval: {summary}"),
                        AgentActionOutcome::Allowed,
                    );
                    Ok(AgentState::AwaitingApproval)
                } else {
                    self.state = AgentState::Active;
                    self.last_activity_ms = now_ms;
                    self.push_audit(
                        now_ms,
                        "agent_control",
                        format!("activated: {summary}"),
                        AgentActionOutcome::Allowed,
                    );
                    Ok(AgentState::Active)
                }
            }
            AgentState::HumanPaused | AgentState::Killed => unreachable!("handled above"),
        }
    }

    /// Approves a pending [`AgentState::AwaitingApproval`] lease request.
    pub fn approve_session(&mut self, now_ms: u64) -> Result<AgentState, McpIpcError> {
        self.expire_cooldown_if_elapsed(now_ms);

        if !self.config.enabled {
            return Err(McpIpcError::new(
                McpErrorCode::Disabled,
                "agent control is disabled",
            ));
        }
        if self.state == AgentState::Killed {
            return Err(McpIpcError::new(
                McpErrorCode::KillSwitch,
                "panic kill switch is active; reset from the host or client UI",
            ));
        }
        if self.state == AgentState::HumanPaused {
            let rem = self.cooldown_remaining_ms(now_ms);
            return Err(McpIpcError::new(
                McpErrorCode::Preempted,
                format!("human takeover cooldown active ({rem} ms remaining)"),
            ));
        }

        match self.state {
            AgentState::AwaitingApproval => {
                self.state = AgentState::Active;
                self.last_activity_ms = now_ms;
                self.push_audit(
                    now_ms,
                    "agent_control",
                    "session approved",
                    AgentActionOutcome::Allowed,
                );
                Ok(AgentState::Active)
            }
            AgentState::Active => Ok(AgentState::Active),
            AgentState::Idle | AgentState::Disabled => Err(McpIpcError::new(
                McpErrorCode::Invalid,
                "no pending agent session request to approve",
            )),
            AgentState::HumanPaused | AgentState::Killed => unreachable!("handled above"),
        }
    }

    /// Denies a pending or active agent session and returns any held inputs to release.
    pub fn deny_session(&mut self, now_ms: u64) -> HeldRelease {
        if self.config.enabled && self.state != AgentState::Killed {
            self.state = AgentState::Idle;
        }
        self.resume_after_ms = None;
        self.action_timestamps_ms.clear();
        self.preempt_epoch = self.preempt_epoch.saturating_add(1);
        self.push_audit(
            now_ms,
            "agent_control",
            "session denied",
            AgentActionOutcome::Denied,
        );
        self.release_all_held()
    }

    /// Voluntarily releases control and returns any held inputs to release.
    ///
    /// Does not clear an active human-takeover cooldown or kill switch.
    pub fn release_control(&mut self, now_ms: u64) -> HeldRelease {
        self.expire_cooldown_if_elapsed(now_ms);
        if self.config.enabled
            && self.state != AgentState::Killed
            && self.state != AgentState::HumanPaused
        {
            self.state = AgentState::Idle;
            self.resume_after_ms = None;
        }
        self.action_timestamps_ms.clear();
        self.push_audit(
            now_ms,
            "agent_control",
            "control released",
            AgentActionOutcome::Allowed,
        );
        self.release_all_held()
    }

    /// Records local human input.
    ///
    /// If the agent is [`AgentState::Active`] or holding any keys/buttons,
    /// immediately preempts into [`AgentState::HumanPaused`], increments
    /// `preempt_epoch`, sets the cooldown deadline, and returns `Some(HeldRelease)`.
    /// If already in an active [`AgentState::HumanPaused`] cooldown, refreshes
    /// the cooldown deadline and returns `Some(HeldRelease)`.
    ///
    /// Does not downgrade [`AgentState::Killed`] or [`AgentState::Disabled`],
    /// and does not block [`AgentState::AwaitingApproval`] when no inputs are held
    /// so the human can click Approve.
    pub fn note_human_input(&mut self, now_ms: u64) -> Option<HeldRelease> {
        let has_held = !self.held_keys.is_empty() || !self.held_buttons.is_empty();

        if !self.config.enabled || self.state == AgentState::Killed {
            return has_held.then(|| self.release_all_held());
        }

        let in_active_pause =
            self.state == AgentState::HumanPaused && now_ms < self.resume_after_ms.unwrap_or(0);

        if self.state == AgentState::Active || in_active_pause || has_held {
            let was_paused = in_active_pause;
            self.state = AgentState::HumanPaused;
            self.resume_after_ms =
                Some(now_ms.saturating_add(self.config.human_takeover_cooldown_ms));
            self.action_timestamps_ms.clear();
            self.preempt_epoch = self.preempt_epoch.saturating_add(1);
            let held = self.release_all_held();
            if !was_paused || !held.is_empty() {
                self.push_audit(
                    now_ms,
                    "human_override",
                    "human input preempted agent control",
                    AgentActionOutcome::Preempted,
                );
            }
            return Some(held);
        }

        if self.state == AgentState::HumanPaused {
            // Cooldown had already expired and nothing is held.
            self.state = AgentState::Idle;
            self.resume_after_ms = None;
        }
        None
    }

    /// Triggers the global panic kill switch immediately.
    ///
    /// Enters [`AgentState::Killed`], increments `preempt_epoch`, clears rate-limit
    /// state, logs an audit entry, and returns all held keys/buttons to release.
    pub fn trigger_panic_kill_switch(&mut self, now_ms: u64) -> HeldRelease {
        self.state = AgentState::Killed;
        self.resume_after_ms = None;
        self.action_timestamps_ms.clear();
        self.preempt_epoch = self.preempt_epoch.saturating_add(1);
        let held = self.release_all_held();
        self.push_audit(
            now_ms,
            "panic_kill_switch",
            "panic hotkey triggered; all inputs released",
            AgentActionOutcome::Preempted,
        );
        held
    }

    /// Explicit human-side reset from [`AgentState::Killed`] back to
    /// [`AgentState::Idle`] (or [`AgentState::Disabled`] if disabled).
    pub fn reset_kill_switch(&mut self, now_ms: u64) {
        if self.state == AgentState::Killed {
            self.state = if self.config.enabled {
                AgentState::Idle
            } else {
                AgentState::Disabled
            };
            self.resume_after_ms = None;
            self.action_timestamps_ms.clear();
            self.push_audit(
                now_ms,
                "agent_control",
                "kill switch reset by human",
                AgentActionOutcome::Allowed,
            );
        }
    }

    /// Returns `true` when `keys` matches the hardcoded `Ctrl+Alt+Esc` panic chord
    /// or this guardrail's configured `panic_hotkey`.
    pub fn is_panic_hotkey(&self, keys: &[String]) -> bool {
        hotkey_matches_panic(keys, Some(&self.config.panic_hotkey))
    }

    /// Authorizes one agent action against enabled state, active lease, cooldown
    /// expiry, and the sliding 1-second rate limit.
    ///
    /// Always records a redacted audit entry (clipboard contents are redacted to
    /// `"<redacted N bytes>"`).
    pub fn authorize_action(
        &mut self,
        now_ms: u64,
        tool: &str,
        summary: &str,
    ) -> Result<(), McpIpcError> {
        let audit_summary = sanitize_audit_summary(tool, summary);

        if !self.config.enabled {
            self.push_audit(now_ms, tool, audit_summary, AgentActionOutcome::Denied);
            return Err(McpIpcError::new(
                McpErrorCode::Disabled,
                "agent control is disabled",
            ));
        }

        if self.state == AgentState::Killed {
            self.push_audit(now_ms, tool, audit_summary, AgentActionOutcome::Denied);
            return Err(McpIpcError::new(
                McpErrorCode::KillSwitch,
                "panic kill switch is active; reset from the host or client UI",
            ));
        }

        if self.state == AgentState::HumanPaused {
            if now_ms < self.resume_after_ms.unwrap_or(0) {
                let rem = self.cooldown_remaining_ms(now_ms);
                self.push_audit(now_ms, tool, audit_summary, AgentActionOutcome::Preempted);
                return Err(McpIpcError::new(
                    McpErrorCode::Preempted,
                    format!("human takeover cooldown active ({rem} ms remaining)"),
                ));
            }
            self.state = AgentState::Idle;
            self.resume_after_ms = None;
            self.push_audit(now_ms, tool, audit_summary, AgentActionOutcome::Preempted);
            return Err(McpIpcError::new(
                McpErrorCode::Preempted,
                "human takeover ended the session; request control again",
            ));
        }

        if self.state == AgentState::AwaitingApproval {
            self.push_audit(now_ms, tool, audit_summary, AgentActionOutcome::Denied);
            return Err(McpIpcError::new(
                McpErrorCode::AwaitingApproval,
                "waiting for human session approval",
            ));
        }

        if self.state != AgentState::Active {
            self.push_audit(now_ms, tool, audit_summary, AgentActionOutcome::Denied);
            return Err(McpIpcError::new(
                McpErrorCode::AwaitingApproval,
                "agent control lease is not active (state is idle); call agent_control with action \"request_control\" first",
            ));
        }

        while let Some(&oldest) = self.action_timestamps_ms.front() {
            if now_ms.saturating_sub(oldest) >= RATE_LIMIT_WINDOW_MS {
                self.action_timestamps_ms.pop_front();
            } else {
                break;
            }
        }

        if self.action_timestamps_ms.len() >= self.config.max_actions_per_sec as usize {
            self.push_audit(now_ms, tool, audit_summary, AgentActionOutcome::RateLimited);
            return Err(McpIpcError::new(
                McpErrorCode::RateLimited,
                format!(
                    "rate limit exceeded ({}/s)",
                    self.config.max_actions_per_sec
                ),
            ));
        }

        self.action_timestamps_ms.push_back(now_ms);
        self.last_activity_ms = now_ms;
        self.push_audit(now_ms, tool, audit_summary, AgentActionOutcome::Allowed);
        Ok(())
    }

    /// Tracks a key pressed down by the agent.
    pub fn note_key_down(&mut self, key: String, now_ms: u64) {
        self.held_keys.insert(key, now_ms);
        self.last_activity_ms = now_ms;
    }

    /// Tracks a key released by the agent.
    pub fn note_key_up(&mut self, key: &str, now_ms: u64) {
        self.held_keys.remove(key);
        self.last_activity_ms = now_ms;
    }

    /// Tracks a mouse button pressed down by the agent, returning any previous
    /// held timestamp for `btn` so callers can restore it if injection fails.
    pub fn note_button_down(&mut self, btn: MouseButton, now_ms: u64) -> Option<u64> {
        let previous = self.held_buttons.insert(btn, now_ms);
        self.last_activity_ms = now_ms;
        previous
    }

    /// Tracks a mouse button released by the agent.
    pub fn note_button_up(&mut self, btn: MouseButton, now_ms: u64) {
        self.held_buttons.remove(&btn);
        self.last_activity_ms = now_ms;
    }

    /// Rolls back a failed `Down` injection only if no preemption occurred and
    /// no newer press overwrote the held timestamp for `btn`.
    ///
    /// When `previous_down_ms` is `Some(ts)`, restores the prior held timestamp
    /// instead of removing `btn` so disconnect and watchdog cleanup still
    /// release an already-held button.
    pub fn rollback_button_down(
        &mut self,
        btn: MouseButton,
        expected_epoch: u64,
        expected_down_ms: u64,
        previous_down_ms: Option<u64>,
    ) {
        if self.preempt_epoch == expected_epoch
            && self.held_buttons.get(&btn).copied() == Some(expected_down_ms)
        {
            match previous_down_ms {
                Some(prev) => {
                    self.held_buttons.insert(btn, prev);
                }
                None => {
                    self.held_buttons.remove(&btn);
                }
            }
        }
    }

    /// Releases any held keys or mouse buttons if the agent has been inactive
    /// for at least `stuck_key_timeout_ms`.
    pub fn sweep_watchdog(&mut self, now_ms: u64) -> HeldRelease {
        if self.held_keys.is_empty() && self.held_buttons.is_empty() {
            return HeldRelease::default();
        }
        if now_ms.saturating_sub(self.last_activity_ms) >= self.config.stuck_key_timeout_ms {
            let held = self.release_all_held();
            self.push_audit(
                now_ms,
                "watchdog",
                format!(
                    "released {} keys and {} buttons after idle timeout",
                    held.keys.len(),
                    held.buttons.len()
                ),
                AgentActionOutcome::Preempted,
            );
            return held;
        }
        HeldRelease::default()
    }

    /// Releases the agent lease and all held keys/buttons immediately when an
    /// MCP client disconnects.
    ///
    /// Preserves [`AgentState::Killed`], [`AgentState::Disabled`], and any
    /// still-active human-takeover cooldown.
    pub fn on_client_disconnect(&mut self, now_ms: u64) -> HeldRelease {
        self.expire_cooldown_if_elapsed(now_ms);
        let held = self.release_all_held();
        self.action_timestamps_ms.clear();
        self.preempt_epoch = self.preempt_epoch.saturating_add(1);
        if self.config.enabled
            && self.state != AgentState::Killed
            && self.state != AgentState::HumanPaused
        {
            self.state = AgentState::Idle;
            self.resume_after_ms = None;
        }
        self.push_audit(
            now_ms,
            "agent_control",
            "client disconnected; lease and held inputs released",
            AgentActionOutcome::Preempted,
        );
        held
    }

    /// Returns a lightweight HUD snapshot containing the last
    /// [`HUD_AUDIT_TAIL_LEN`] (5) audit entries.
    pub fn hud_snapshot(&self, now_ms: u64) -> AgentHudSnapshot {
        let state = self.state(now_ms);
        AgentHudSnapshot {
            enabled: self.config.enabled,
            active: state == AgentState::Active,
            paused: state == AgentState::HumanPaused,
            state,
            takeover_hotkey: self.config.panic_hotkey.clone(),
            cooldown_remaining_ms: self.cooldown_remaining_ms(now_ms),
            recent_actions: self.audit_tail(HUD_AUDIT_TAIL_LEN),
        }
    }

    /// Returns up to `limit` most-recent entries from the bounded audit ring
    /// buffer in chronological order (oldest first).
    pub fn audit_tail(&self, limit: usize) -> Vec<AgentActionEntry> {
        let skip = self.audit.len().saturating_sub(limit);
        self.audit.iter().skip(skip).cloned().collect()
    }

    fn expire_cooldown_if_elapsed(&mut self, now_ms: u64) {
        if self.state == AgentState::HumanPaused && now_ms >= self.resume_after_ms.unwrap_or(0) {
            self.state = AgentState::Idle;
            self.resume_after_ms = None;
        }
    }

    fn release_all_held(&mut self) -> HeldRelease {
        let keys = std::mem::take(&mut self.held_keys).into_keys().collect();
        let buttons = std::mem::take(&mut self.held_buttons).into_keys().collect();
        HeldRelease { keys, buttons }
    }

    fn push_audit(
        &mut self,
        timestamp_ms: u64,
        tool: &str,
        summary: impl Into<String>,
        outcome: AgentActionOutcome,
    ) {
        if self.audit.len() >= MAX_AUDIT_ENTRIES {
            self.audit.pop_front();
        }
        self.audit.push_back(AgentActionEntry {
            timestamp_ms,
            tool: tool.to_owned(),
            summary: summary.into(),
            outcome,
        });
    }
}

const MOD_CTRL: u8 = 0b0001;
const MOD_ALT: u8 = 0b0010;
const MOD_SHIFT: u8 = 0b0100;
const MOD_META: u8 = 0b1000;

fn parse_hotkey_token(token: &str) -> Option<(u8, Option<String>)> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let mod_bit = match lower.as_str() {
        "ctrl" | "control" | "lctrl" | "lcontrol" | "rctrl" | "rcontrol" => MOD_CTRL,
        "alt" | "menu" | "lalt" | "lmenu" | "ralt" | "rmenu" => MOD_ALT,
        "shift" | "lshift" | "rshift" => MOD_SHIFT,
        "win" | "super" | "meta" | "lwin" | "rwin" | "cmd" | "command" | "gui" | "lgui"
        | "rgui" => MOD_META,
        _ => 0,
    };
    if mod_bit != 0 {
        return Some((mod_bit, None));
    }
    let canonical = match lower.as_str() {
        "esc" | "escape" => "esc",
        "enter" | "return" => "enter",
        "bksp" | "backspace" => "backspace",
        "del" | "delete" => "delete",
        "ins" | "insert" => "insert",
        "pgup" | "pageup" => "pageup",
        "pgdn" | "pagedown" => "pagedown",
        "caps" | "capslock" => "capslock",
        "prtsc" | "printscreen" => "printscreen",
        "spacebar" => "space",
        other => other,
    };
    Some((0, Some(canonical.to_owned())))
}

fn parse_hotkey_parts<'a>(tokens: impl IntoIterator<Item = &'a str>) -> (u8, BTreeSet<String>) {
    let mut mods = 0u8;
    let mut keys = BTreeSet::new();
    for raw in tokens {
        for piece in raw.split('+') {
            if let Some((mod_bit, key)) = parse_hotkey_token(piece) {
                mods |= mod_bit;
                if let Some(k) = key {
                    keys.insert(k);
                }
            }
        }
    }
    (mods, keys)
}

/// Returns `true` when `keys` matches the hardcoded `Ctrl+Alt+Esc` kill-switch chord
/// or an optional configured `panic_hotkey` spec (such as `"Ctrl+Shift+F12"`).
pub fn hotkey_matches_panic(keys: &[String], configured_panic_hotkey: Option<&str>) -> bool {
    if keys.is_empty() {
        return false;
    }
    let (mods, non_mods) = parse_hotkey_parts(keys.iter().map(String::as_str));
    if (mods & MOD_CTRL) != 0 && (mods & MOD_ALT) != 0 && non_mods.contains("esc") {
        return true;
    }
    if let Some(spec) = configured_panic_hotkey {
        let (spec_mods, spec_keys) = parse_hotkey_parts(std::iter::once(spec));
        if spec_mods != 0
            && !spec_keys.is_empty()
            && (mods & spec_mods) == spec_mods
            && spec_keys.is_subset(&non_mods)
        {
            return true;
        }
    }
    false
}

fn sanitize_audit_summary(tool: &str, summary: &str) -> String {
    let is_clipboard = matches!(tool, "clipboard_get" | "clipboard_set");
    if is_clipboard && !is_already_redacted(summary) {
        return redact_clipboard_summary(summary.len());
    }
    summary.to_owned()
}

fn is_already_redacted(summary: &str) -> bool {
    summary
        .strip_prefix("<redacted ")
        .and_then(|s| s.strip_suffix(" bytes>"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled_config(require_approval: bool) -> AgentGuardConfig {
        AgentGuardConfig {
            enabled: true,
            require_session_approval: require_approval,
            ..AgentGuardConfig::default()
        }
    }

    #[test]
    fn default_config_is_fail_closed_disabled() {
        let cfg = AgentGuardConfig::default();
        assert!(!cfg.enabled);
        assert!(cfg.require_session_approval);
        assert_eq!(cfg.panic_hotkey, DEFAULT_PANIC_HOTKEY);
        assert_eq!(cfg.human_takeover_cooldown_ms, 5_000);
        assert_eq!(cfg.max_actions_per_sec, 10);
        assert_eq!(cfg.stuck_key_timeout_ms, 5_000);
        assert!(cfg.prefer_spectator_virtual_display);

        let mut guard = AgentGuard::new(cfg);
        assert_eq!(guard.state(0), AgentState::Disabled);
        let err = guard.request_control(0, Some("test")).unwrap_err();
        assert_eq!(err.code, McpErrorCode::Disabled);
        let err = guard
            .authorize_action(0, "mouse_action", "click")
            .unwrap_err();
        assert_eq!(err.code, McpErrorCode::Disabled);
    }

    #[test]
    fn max_actions_per_sec_clamped_and_blank_hotkey_restored() {
        let low = AgentGuard::new(AgentGuardConfig {
            max_actions_per_sec: 0,
            panic_hotkey: "   ".to_owned(),
            ..enabled_config(false)
        });
        assert_eq!(low.config().max_actions_per_sec, 1);
        assert_eq!(low.config().panic_hotkey, DEFAULT_PANIC_HOTKEY);

        let high = AgentGuard::new(AgentGuardConfig {
            max_actions_per_sec: 999,
            ..enabled_config(false)
        });
        assert_eq!(high.config().max_actions_per_sec, 60);
    }

    #[test]
    fn approval_flow_and_deny_flow() {
        let mut guard = AgentGuard::new(enabled_config(true));
        assert_eq!(guard.state(0), AgentState::Idle);
        assert_eq!(
            guard.request_control(10, Some("assist")).unwrap(),
            AgentState::AwaitingApproval
        );

        // Human mouse movement while awaiting approval must NOT block approval.
        assert!(guard.note_human_input(15).is_none());
        assert_eq!(guard.state(15), AgentState::AwaitingApproval);

        // Actions denied until approved.
        assert_eq!(
            guard
                .authorize_action(20, "keyboard_type", "hi")
                .unwrap_err()
                .code,
            McpErrorCode::AwaitingApproval
        );

        // Approve transitions to Active.
        assert_eq!(guard.approve_session(30).unwrap(), AgentState::Active);
        assert!(guard.authorize_action(35, "keyboard_type", "hi").is_ok());

        // Deny releases held inputs and returns to Idle.
        guard.note_key_down("Shift".to_owned(), 40);
        guard.note_button_down(MouseButton::Left, 40);
        let held = guard.deny_session(45);
        assert_eq!(held.keys, vec!["Shift".to_owned()]);
        assert_eq!(held.buttons, vec![MouseButton::Left]);
        assert_eq!(guard.state(45), AgentState::Idle);
        assert_eq!(
            guard.approve_session(50).unwrap_err().code,
            McpErrorCode::Invalid
        );
    }

    #[test]
    fn human_input_preempts_refreshes_cooldown_and_requires_new_request() {
        let mut guard = AgentGuard::new(enabled_config(false));
        assert_eq!(
            guard.request_control(100, None).unwrap(),
            AgentState::Active
        );
        guard.note_key_down("Ctrl".to_owned(), 110);
        guard.note_button_down(MouseButton::Right, 110);
        let epoch_before = guard.preempt_epoch();

        let held = guard
            .note_human_input(200)
            .expect("must preempt active agent");
        assert_eq!(held.keys, vec!["Ctrl".to_owned()]);
        assert_eq!(held.buttons, vec![MouseButton::Right]);
        assert_eq!(guard.state(200), AgentState::HumanPaused);
        assert_eq!(guard.cooldown_remaining_ms(200), 5_000);
        assert!(guard.preempt_epoch() > epoch_before);

        // Further human input refreshes cooldown deadline.
        let held2 = guard
            .note_human_input(1_000)
            .expect("must refresh cooldown");
        assert!(held2.is_empty());
        assert_eq!(guard.cooldown_remaining_ms(1_000), 5_000);
        assert_eq!(guard.cooldown_remaining_ms(5_999), 1);

        // release_control must not clear active human cooldown.
        let _ = guard.release_control(2_000);
        assert_eq!(guard.state(2_000), AgentState::HumanPaused);
        assert_eq!(
            guard.request_control(5_999, None).unwrap_err().code,
            McpErrorCode::Preempted
        );
        assert_eq!(
            guard
                .authorize_action(5_999, "mouse_action", "move")
                .unwrap_err()
                .code,
            McpErrorCode::Preempted
        );

        // At cooldown expiry, state becomes Idle (does NOT silently resume Active).
        assert_eq!(guard.state(6_000), AgentState::Idle);
        assert_eq!(
            guard
                .authorize_action(6_000, "mouse_action", "move")
                .unwrap_err()
                .code,
            McpErrorCode::Preempted
        );
        assert_eq!(
            guard.request_control(6_000, None).unwrap(),
            AgentState::Active
        );
        assert!(
            guard
                .authorize_action(6_001, "mouse_action", "move")
                .is_ok()
        );
    }

    #[test]
    fn panic_kill_switch_and_reset() {
        let mut guard = AgentGuard::new(enabled_config(false));
        assert_eq!(guard.request_control(0, None).unwrap(), AgentState::Active);
        guard.note_key_down("Alt".to_owned(), 10);
        guard.note_button_down(MouseButton::Left, 10);

        let held = guard.trigger_panic_kill_switch(20);
        assert_eq!(held.keys, vec!["Alt".to_owned()]);
        assert_eq!(held.buttons, vec![MouseButton::Left]);
        assert_eq!(guard.state(20), AgentState::Killed);

        // Human input must NOT downgrade Killed -> HumanPaused.
        assert!(guard.note_human_input(30).is_none());
        assert_eq!(guard.state(30), AgentState::Killed);

        assert_eq!(
            guard.request_control(40, None).unwrap_err().code,
            McpErrorCode::KillSwitch
        );
        assert_eq!(
            guard
                .authorize_action(40, "mouse_action", "click")
                .unwrap_err()
                .code,
            McpErrorCode::KillSwitch
        );

        guard.reset_kill_switch(48);
        assert_eq!(guard.state(50), AgentState::Idle);
        let reset_entry = guard.audit_tail(1).pop().expect("reset audit entry");
        assert_eq!(reset_entry.timestamp_ms, 48);
        assert_eq!(reset_entry.summary, "kill switch reset by human");
        assert_eq!(guard.request_control(50, None).unwrap(), AgentState::Active);
    }

    #[test]
    fn panic_hotkey_matching_blocks_default_and_configured_hotkeys() {
        let guard = AgentGuard::new(AgentGuardConfig {
            enabled: true,
            panic_hotkey: "Ctrl+Shift+F12".to_owned(),
            ..AgentGuardConfig::default()
        });
        assert!(guard.is_panic_hotkey(&["Ctrl".to_owned(), "Alt".to_owned(), "Esc".to_owned()]));
        assert!(guard.is_panic_hotkey(&[
            "escape".to_owned(),
            "lalt".to_owned(),
            "rcontrol".to_owned()
        ]));
        assert!(guard.is_panic_hotkey(&[
            "f12".to_owned(),
            "Shift".to_owned(),
            "Control".to_owned()
        ]));
        assert!(!guard.is_panic_hotkey(&["Ctrl".to_owned(), "C".to_owned()]));
        assert!(!guard.is_panic_hotkey(&["Ctrl".to_owned(), "Shift".to_owned(), "P".to_owned()]));
        assert!(hotkey_matches_panic(
            &["Super".to_owned(), "Menu".to_owned(), "Pause".to_owned()],
            Some("Win+Alt+Pause")
        ));
        // Superset chords containing a configured custom panic hotkey MUST also match
        // so an agent cannot trigger the OS panic hotkey by adding extra keys or modifiers.
        assert!(guard.is_panic_hotkey(&[
            "Ctrl".to_owned(),
            "Shift".to_owned(),
            "F12".to_owned(),
            "A".to_owned(),
        ]));
        assert!(guard.is_panic_hotkey(&[
            "Ctrl".to_owned(),
            "Shift".to_owned(),
            "Alt".to_owned(),
            "F12".to_owned(),
        ]));
        assert!(hotkey_matches_panic(
            &[
                "Win".to_owned(),
                "Alt".to_owned(),
                "Shift".to_owned(),
                "Pause".to_owned(),
                "X".to_owned(),
            ],
            Some("Win+Alt+Pause")
        ));
        // Strict subsets of a custom panic hotkey must NOT match.
        assert!(!guard.is_panic_hotkey(&["Ctrl".to_owned(), "F12".to_owned()]));
        assert!(!guard.is_panic_hotkey(&["Shift".to_owned(), "F12".to_owned()]));
        assert!(!guard.is_panic_hotkey(&["Ctrl".to_owned(), "Shift".to_owned(), "A".to_owned()]));
    }

    #[test]
    fn disable_via_update_config_revokes_lease_and_releases_held() {
        let mut guard = AgentGuard::new(enabled_config(false));
        assert_eq!(guard.request_control(0, None).unwrap(), AgentState::Active);
        guard.note_key_down("Space".to_owned(), 5);
        guard.note_button_down(MouseButton::Middle, 5);
        let epoch_before = guard.preempt_epoch();

        let held = guard.update_config(AgentGuardConfig::default());
        assert_eq!(held.keys, vec!["Space".to_owned()]);
        assert_eq!(held.buttons, vec![MouseButton::Middle]);
        assert_eq!(guard.state(10), AgentState::Disabled);
        assert!(guard.preempt_epoch() > epoch_before);
        assert_eq!(guard.held_keys_count(), 0);
        assert_eq!(guard.held_buttons_count(), 0);
    }

    #[test]
    fn sliding_window_rate_limit_boundary() {
        let mut guard = AgentGuard::new(AgentGuardConfig {
            max_actions_per_sec: 3,
            ..enabled_config(false)
        });
        guard.request_control(0, None).unwrap();

        assert!(guard.authorize_action(1_000, "mouse_action", "1").is_ok());
        assert!(guard.authorize_action(1_200, "mouse_action", "2").is_ok());
        assert!(guard.authorize_action(1_500, "mouse_action", "3").is_ok());
        assert_eq!(
            guard
                .authorize_action(1_999, "mouse_action", "4")
                .unwrap_err()
                .code,
            McpErrorCode::RateLimited
        );
        // At t = 2000, action at t = 1000 falls out of the 1-second window.
        assert!(guard.authorize_action(2_000, "mouse_action", "4").is_ok());
        assert_eq!(
            guard
                .authorize_action(2_001, "mouse_action", "5")
                .unwrap_err()
                .code,
            McpErrorCode::RateLimited
        );
    }

    #[test]
    fn watchdog_releases_stuck_keys_and_buttons() {
        let mut guard = AgentGuard::new(enabled_config(false));
        guard.request_control(0, None).unwrap();
        guard.note_key_down("W".to_owned(), 100);
        guard.note_button_down(MouseButton::Left, 100);

        assert!(guard.sweep_watchdog(5_099).is_empty());
        assert_eq!(guard.held_keys_count(), 1);
        assert_eq!(guard.held_buttons_count(), 1);

        let held = guard.sweep_watchdog(5_100);
        assert_eq!(held.keys, vec!["W".to_owned()]);
        assert_eq!(held.buttons, vec![MouseButton::Left]);
        assert_eq!(guard.held_keys_count(), 0);
        assert_eq!(guard.held_buttons_count(), 0);
    }

    #[test]
    fn disconnect_releases_lease_and_held_inputs() {
        let mut guard = AgentGuard::new(enabled_config(false));
        guard.request_control(0, None).unwrap();
        guard.note_key_down("Meta".to_owned(), 10);
        guard.note_button_down(MouseButton::X1, 10);
        let epoch_before = guard.preempt_epoch();

        let held = guard.on_client_disconnect(20);
        assert_eq!(held.keys, vec!["Meta".to_owned()]);
        assert_eq!(held.buttons, vec![MouseButton::X1]);
        assert_eq!(guard.state(20), AgentState::Idle);
        assert!(guard.preempt_epoch() > epoch_before);
        assert_eq!(guard.held_keys_count(), 0);
        assert_eq!(guard.held_buttons_count(), 0);
    }

    #[test]
    fn audit_ring_cap_64_hud_tail_5_and_clipboard_redaction() {
        let mut guard = AgentGuard::new(AgentGuardConfig {
            max_actions_per_sec: 60,
            ..enabled_config(false)
        });
        guard.request_control(0, None).unwrap();

        for i in 0..100u64 {
            assert!(
                guard
                    .authorize_action(i * 50, "mouse_action", &format!("move {i}"))
                    .is_ok()
            );
        }
        assert_eq!(guard.audit_len(), MAX_AUDIT_ENTRIES);
        let all = guard.audit_tail(100);
        assert_eq!(all.len(), 64);
        assert_eq!(all.last().unwrap().summary, "move 99");
        assert_eq!(all.first().unwrap().summary, "move 36");

        let hud = guard.hud_snapshot(5_000);
        assert_eq!(hud.recent_actions.len(), HUD_AUDIT_TAIL_LEN);
        assert_eq!(hud.recent_actions[0].summary, "move 95");
        assert_eq!(hud.recent_actions[4].summary, "move 99");

        // Clipboard values must always be redacted in audit and HUD.
        let secret = "super-secret-token";
        assert!(
            guard
                .authorize_action(6_000, "clipboard_set", secret)
                .is_ok()
        );
        let last = guard.hud_snapshot(6_000).recent_actions.pop().unwrap();
        assert_eq!(last.summary, format!("<redacted {} bytes>", secret.len()));
        assert!(!last.summary.contains("super-secret"));

        // Pre-redacted clipboard summaries must not be double-redacted.
        assert!(
            guard
                .authorize_action(6_050, "clipboard_get", "<redacted 42 bytes>")
                .is_ok()
        );
        let last = guard.hud_snapshot(6_050).recent_actions.pop().unwrap();
        assert_eq!(last.summary, "<redacted 42 bytes>");
    }

    #[test]
    fn rollback_failed_repeated_button_down_preserves_existing_held_button() {
        let mut guard = AgentGuard::new(enabled_config(false));
        guard.request_control(0, None).unwrap();

        // First press fails -> no prior held button -> rollback removes it cleanly.
        let epoch0 = guard.preempt_epoch();
        let prev0 = guard.note_button_down(MouseButton::Right, 10);
        assert_eq!(prev0, None);
        guard.rollback_button_down(MouseButton::Right, epoch0, 10, prev0);
        assert_eq!(guard.held_buttons_count(), 0);

        // First press succeeds for Left at t=100.
        let prev1 = guard.note_button_down(MouseButton::Left, 100);
        assert_eq!(prev1, None);
        assert_eq!(guard.held_buttons_count(), 1);

        // Repeated press for Left at t=200 fails -> rollback MUST restore t=100, NOT clear Left.
        let epoch1 = guard.preempt_epoch();
        let prev2 = guard.note_button_down(MouseButton::Left, 200);
        assert_eq!(prev2, Some(100));
        guard.rollback_button_down(MouseButton::Left, epoch1, 200, prev2);
        assert_eq!(guard.held_buttons_count(), 1);

        // Same-millisecond repeated press failing also preserves Left.
        let prev3 = guard.note_button_down(MouseButton::Left, 100);
        assert_eq!(prev3, Some(100));
        guard.rollback_button_down(MouseButton::Left, epoch1, 100, prev3);
        assert_eq!(guard.held_buttons_count(), 1);

        // Disconnect still releases the preserved Left button.
        let disconnected = guard.on_client_disconnect(250);
        assert_eq!(disconnected.buttons, vec![MouseButton::Left]);
        assert_eq!(guard.held_buttons_count(), 0);

        // Re-verify watchdog cleanup also releases a preserved repeated-down button.
        guard.request_control(300, None).unwrap();
        assert_eq!(guard.note_button_down(MouseButton::Middle, 310), None);
        let ep = guard.preempt_epoch();
        let prior = guard.note_button_down(MouseButton::Middle, 350);
        assert_eq!(prior, Some(310));
        guard.rollback_button_down(MouseButton::Middle, ep, 350, prior);
        assert_eq!(guard.held_buttons_count(), 1);
        let swept = guard.sweep_watchdog(6_000);
        assert_eq!(swept.buttons, vec![MouseButton::Middle]);
        assert_eq!(guard.held_buttons_count(), 0);
    }
}
