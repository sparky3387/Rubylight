//! Pure Native API v1 projection for `/api/native/v1/workstation/agent`.
//!
//! Turns the host MCP bridge's guardrail snapshot, configuration, and audit tail
//! into [`WorkstationAgentStatus`] without HTTP or Windows dependencies.

use rubylight_native_api::mcp_ipc::{
    AgentActionEntry, AgentActionOutcome, AgentGuardConfig, AgentHudSnapshot, AgentState,
    DEFAULT_PANIC_HOTKEY,
};
use rubylight_native_api::workstation_agent::{
    MAX_AUDIT_TAIL, WorkstationAgentAuditRow, WorkstationAgentState, WorkstationAgentStatus,
};

/// Sliding window duration used to measure recent agent actions per second.
const RATE_WINDOW_MS: u64 = 1_000;

/// Pure inputs gathered from the active host MCP bridge for projecting
/// [`WorkstationAgentStatus`].
#[derive(Clone, Debug)]
pub struct AgentProjectionInput {
    pub hud: AgentHudSnapshot,
    pub config: AgentGuardConfig,
    pub now_ms: u64,
    /// Full bounded audit tail (up to `MAX_AUDIT_ENTRIES`) for rate calculation and reason lookup.
    pub recent_audit: Vec<AgentActionEntry>,
    pub control_session_id: Option<String>,
    pub pending_request_id: Option<String>,
    pub agent_name: Option<String>,
    pub panic_hotkey_registered: bool,
    pub spectator_isolated: bool,
}

fn map_state(state: AgentState) -> WorkstationAgentState {
    match state {
        AgentState::Disabled => WorkstationAgentState::Disabled,
        AgentState::Idle => WorkstationAgentState::Idle,
        AgentState::AwaitingApproval => WorkstationAgentState::AwaitingApproval,
        AgentState::Active => WorkstationAgentState::Active,
        AgentState::HumanPaused => WorkstationAgentState::Paused,
        AgentState::Killed => WorkstationAgentState::Killed,
    }
}

fn outcome_wire(outcome: AgentActionOutcome) -> &'static str {
    match outcome {
        AgentActionOutcome::Allowed => "allowed",
        AgentActionOutcome::Denied => "denied",
        AgentActionOutcome::Preempted => "preempted",
        AgentActionOutcome::RateLimited => "rate_limited",
        AgentActionOutcome::Error => "error",
    }
}

fn is_counted_action_tool(tool: &str) -> bool {
    !matches!(
        tool,
        "agent_control" | "human_override" | "panic_kill_switch" | "watchdog"
    )
}

fn is_session_end_entry(entry: &AgentActionEntry) -> bool {
    entry.tool == "panic_kill_switch"
        || entry.tool == "human_override"
        || (entry.tool == "agent_control"
            && matches!(
                entry.summary.as_str(),
                "control released"
                    | "session denied"
                    | "client disconnected; lease and held inputs released"
                    | "kill switch reset by human"
            ))
}

fn extract_reason(state: WorkstationAgentState, audit: &[AgentActionEntry]) -> Option<String> {
    match state {
        WorkstationAgentState::AwaitingApproval => {
            for entry in audit.iter().rev() {
                if is_session_end_entry(entry) {
                    return None;
                }
                if entry.tool == "agent_control"
                    && let Some(raw) = entry.summary.strip_prefix("awaiting approval: ")
                {
                    let trimmed = raw.trim();
                    return (!trimmed.is_empty()).then(|| trimmed.to_owned());
                }
            }
            None
        }
        WorkstationAgentState::Active => {
            for entry in audit.iter().rev() {
                if is_session_end_entry(entry) {
                    return None;
                }
                if entry.tool == "agent_control"
                    && let Some(raw) = entry
                        .summary
                        .strip_prefix("activated: ")
                        .or_else(|| entry.summary.strip_prefix("awaiting approval: "))
                {
                    let trimmed = raw.trim();
                    return (!trimmed.is_empty()).then(|| trimmed.to_owned());
                }
            }
            None
        }
        WorkstationAgentState::Paused => audit.iter().rev().find_map(|entry| {
            (entry.tool == "human_override" && !entry.summary.trim().is_empty())
                .then(|| entry.summary.clone())
        }),
        WorkstationAgentState::Killed => audit.iter().rev().find_map(|entry| {
            (entry.tool == "panic_kill_switch" && !entry.summary.trim().is_empty())
                .then(|| entry.summary.clone())
        }),
        WorkstationAgentState::Disabled
        | WorkstationAgentState::Idle
        | WorkstationAgentState::Unknown => None,
    }
}

/// Projects an optional active host MCP bridge snapshot into [`WorkstationAgentStatus`].
///
/// Returns [`WorkstationAgentStatus::unavailable`] when no host MCP bridge is running.
pub fn project_workstation_agent_status(
    input: Option<AgentProjectionInput>,
) -> WorkstationAgentStatus {
    let Some(input) = input else {
        return WorkstationAgentStatus::unavailable();
    };
    let state = map_state(input.hud.state);
    let active = state == WorkstationAgentState::Active;
    let paused = state == WorkstationAgentState::Paused;
    let awaiting_approval = state == WorkstationAgentState::AwaitingApproval;
    let killed = state == WorkstationAgentState::Killed;

    let audit_source = if input.recent_audit.is_empty() {
        input.hud.recent_actions.as_slice()
    } else {
        input.recent_audit.as_slice()
    };

    let actions_per_sec = audit_source
        .iter()
        .filter(|entry| {
            entry.outcome == AgentActionOutcome::Allowed
                && is_counted_action_tool(&entry.tool)
                && input.now_ms >= entry.timestamp_ms
                && input.now_ms.saturating_sub(entry.timestamp_ms) < RATE_WINDOW_MS
        })
        .count()
        .min(u32::MAX as usize) as u32;

    let panic_hotkey = if !input.hud.takeover_hotkey.trim().is_empty() {
        input.hud.takeover_hotkey
    } else if !input.config.panic_hotkey.trim().is_empty() {
        input.config.panic_hotkey
    } else {
        DEFAULT_PANIC_HOTKEY.to_owned()
    };

    let tail_start = audit_source.len().saturating_sub(MAX_AUDIT_TAIL);
    let audit_tail = audit_source[tail_start..]
        .iter()
        .map(|entry| WorkstationAgentAuditRow {
            timestamp_ms: entry.timestamp_ms,
            tool: entry.tool.clone(),
            outcome: outcome_wire(entry.outcome).to_owned(),
            summary: entry.summary.clone(),
        })
        .collect();

    let has_session_context = active || paused || awaiting_approval;
    let control_session_id = input
        .control_session_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let pending_request_id = if awaiting_approval {
        input
            .pending_request_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let agent_name = if has_session_context {
        input
            .agent_name
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| Some("MCP Computer Use".to_owned()))
    } else {
        None
    };
    let reason = extract_reason(state, audit_source);

    WorkstationAgentStatus {
        available: true,
        state,
        active,
        paused,
        awaiting_approval,
        killed,
        control_session_id,
        pending_request_id,
        agent_name,
        reason,
        actions_per_sec,
        max_actions_per_sec: input.config.max_actions_per_sec,
        panic_hotkey,
        panic_hotkey_registered: input.panic_hotkey_registered,
        spectator_isolated: input.spectator_isolated,
        cooldown_remaining_ms: input.hud.cooldown_remaining_ms,
        audit_tail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(ts: u64, tool: &str, summary: &str, outcome: AgentActionOutcome) -> AgentActionEntry {
        AgentActionEntry {
            timestamp_ms: ts,
            tool: tool.to_owned(),
            summary: summary.to_owned(),
            outcome,
        }
    }

    #[test]
    fn none_projects_to_unavailable_disabled_status() {
        let status = project_workstation_agent_status(None);
        assert!(!status.available);
        assert_eq!(status.state, WorkstationAgentState::Disabled);
        assert!(!status.active && !status.paused && !status.awaiting_approval && !status.killed);
        assert_eq!(status.panic_hotkey, DEFAULT_PANIC_HOTKEY);
        assert!(status.audit_tail.is_empty());
    }

    #[test]
    fn active_projection_computes_rate_caps_audit_tail_and_extracts_reason() {
        let audit = vec![
            entry(
                9_000,
                "agent_control",
                "awaiting approval: Run tests",
                AgentActionOutcome::Allowed,
            ),
            entry(
                9_100,
                "mouse_action",
                "stale click",
                AgentActionOutcome::Allowed,
            ),
            entry(
                10_200,
                "screen_capture",
                "1280x720",
                AgentActionOutcome::Allowed,
            ),
            entry(
                10_400,
                "mouse_action",
                "click (10, 20)",
                AgentActionOutcome::Allowed,
            ),
            entry(
                10_500,
                "clipboard_set",
                "<redacted 12 bytes>",
                AgentActionOutcome::Allowed,
            ),
            entry(
                10_600,
                "mouse_action",
                "blocked",
                AgentActionOutcome::RateLimited,
            ),
            entry(
                10_700,
                "keyboard_type",
                "4 chars",
                AgentActionOutcome::Allowed,
            ),
        ];
        let hud = AgentHudSnapshot {
            enabled: true,
            active: true,
            paused: false,
            state: AgentState::Active,
            takeover_hotkey: "Ctrl+Alt+F12".to_owned(),
            cooldown_remaining_ms: 0,
            recent_actions: audit.clone(),
        };
        let status = project_workstation_agent_status(Some(AgentProjectionInput {
            hud,
            config: AgentGuardConfig {
                enabled: true,
                max_actions_per_sec: 12,
                panic_hotkey: "Ctrl+Alt+F12".to_owned(),
                ..Default::default()
            },
            now_ms: 11_000,
            recent_audit: audit,
            control_session_id: Some("spectator-2".to_owned()),
            pending_request_id: Some("req-stale".to_owned()),
            agent_name: None,
            panic_hotkey_registered: true,
            spectator_isolated: true,
        }));

        assert!(status.available);
        assert_eq!(status.state, WorkstationAgentState::Active);
        assert!(status.active && !status.paused && !status.awaiting_approval && !status.killed);
        assert_eq!(status.actions_per_sec, 4);
        assert_eq!(status.max_actions_per_sec, 12);
        assert_eq!(status.control_session_id.as_deref(), Some("spectator-2"));
        assert_eq!(status.pending_request_id, None);
        assert_eq!(status.agent_name.as_deref(), Some("MCP Computer Use"));
        assert_eq!(status.reason.as_deref(), Some("Run tests"));
        assert_eq!(status.panic_hotkey, "Ctrl+Alt+F12");
        assert!(status.panic_hotkey_registered);
        assert!(status.spectator_isolated);
        assert_eq!(status.audit_tail.len(), MAX_AUDIT_TAIL);
        assert_eq!(status.audit_tail[0].tool, "screen_capture");
        assert_eq!(status.audit_tail[2].summary, "<redacted 12 bytes>");
        assert_eq!(status.audit_tail[3].outcome, "rate_limited");
    }

    #[test]
    fn awaiting_paused_and_killed_states_project_flags_and_reasons() {
        let base_cfg = AgentGuardConfig {
            enabled: true,
            ..Default::default()
        };

        let awaiting = project_workstation_agent_status(Some(AgentProjectionInput {
            hud: AgentHudSnapshot {
                enabled: true,
                active: false,
                paused: false,
                state: AgentState::AwaitingApproval,
                takeover_hotkey: String::new(),
                cooldown_remaining_ms: 0,
                recent_actions: vec![entry(
                    1_000,
                    "agent_control",
                    "awaiting approval: Deploy check",
                    AgentActionOutcome::Allowed,
                )],
            },
            config: base_cfg.clone(),
            now_ms: 1_100,
            recent_audit: Vec::new(),
            control_session_id: None,
            pending_request_id: Some("  req-12  ".to_owned()),
            agent_name: Some("Claude".to_owned()),
            panic_hotkey_registered: false,
            spectator_isolated: false,
        }));
        assert_eq!(awaiting.state, WorkstationAgentState::AwaitingApproval);
        assert!(awaiting.awaiting_approval && !awaiting.active);
        assert_eq!(awaiting.pending_request_id.as_deref(), Some("req-12"));
        assert_eq!(awaiting.agent_name.as_deref(), Some("Claude"));
        assert_eq!(awaiting.reason.as_deref(), Some("Deploy check"));
        assert_eq!(awaiting.panic_hotkey, DEFAULT_PANIC_HOTKEY);

        let paused = project_workstation_agent_status(Some(AgentProjectionInput {
            hud: AgentHudSnapshot {
                enabled: true,
                active: false,
                paused: true,
                state: AgentState::HumanPaused,
                takeover_hotkey: DEFAULT_PANIC_HOTKEY.to_owned(),
                cooldown_remaining_ms: 3_500,
                recent_actions: vec![entry(
                    2_000,
                    "human_override",
                    "human input preempted agent control",
                    AgentActionOutcome::Preempted,
                )],
            },
            config: base_cfg.clone(),
            now_ms: 2_500,
            recent_audit: Vec::new(),
            control_session_id: None,
            pending_request_id: Some("req-should-clear".to_owned()),
            agent_name: None,
            panic_hotkey_registered: true,
            spectator_isolated: false,
        }));
        assert_eq!(paused.state, WorkstationAgentState::Paused);
        assert!(paused.paused && !paused.active && !paused.killed);
        assert_eq!(paused.pending_request_id, None);
        assert_eq!(paused.cooldown_remaining_ms, 3_500);
        assert_eq!(
            paused.reason.as_deref(),
            Some("human input preempted agent control")
        );

        let killed = project_workstation_agent_status(Some(AgentProjectionInput {
            hud: AgentHudSnapshot {
                enabled: true,
                active: false,
                paused: false,
                state: AgentState::Killed,
                takeover_hotkey: DEFAULT_PANIC_HOTKEY.to_owned(),
                cooldown_remaining_ms: 0,
                recent_actions: vec![entry(
                    3_000,
                    "panic_kill_switch",
                    "panic hotkey triggered; all inputs released",
                    AgentActionOutcome::Preempted,
                )],
            },
            config: base_cfg,
            now_ms: 3_100,
            recent_audit: Vec::new(),
            control_session_id: None,
            pending_request_id: Some("req-should-clear".to_owned()),
            agent_name: None,
            panic_hotkey_registered: true,
            spectator_isolated: false,
        }));
        assert_eq!(killed.state, WorkstationAgentState::Killed);
        assert!(killed.killed && !killed.active && !killed.paused);
        assert_eq!(killed.pending_request_id, None);
        assert_eq!(
            killed.reason.as_deref(),
            Some("panic hotkey triggered; all inputs released")
        );
        assert!(killed.agent_name.is_none());
    }

    #[test]
    fn extract_reason_ignores_non_control_tools_and_prior_session_reasons() {
        let base_cfg = AgentGuardConfig {
            enabled: true,
            ..Default::default()
        };

        // 1. Blank reason on a new session MUST NOT fall back to a previous ended session's reason.
        let prior_and_blank = vec![
            entry(
                1_000,
                "agent_control",
                "awaiting approval: Deploy production",
                AgentActionOutcome::Allowed,
            ),
            entry(
                1_500,
                "agent_control",
                "control released",
                AgentActionOutcome::Allowed,
            ),
            entry(
                2_000,
                "agent_control",
                "awaiting approval:    ",
                AgentActionOutcome::Allowed,
            ),
        ];
        let awaiting = project_workstation_agent_status(Some(AgentProjectionInput {
            hud: AgentHudSnapshot {
                enabled: true,
                active: false,
                paused: false,
                state: AgentState::AwaitingApproval,
                takeover_hotkey: DEFAULT_PANIC_HOTKEY.to_owned(),
                cooldown_remaining_ms: 0,
                recent_actions: Vec::new(),
            },
            config: base_cfg.clone(),
            now_ms: 2_100,
            recent_audit: prior_and_blank,
            control_session_id: None,
            pending_request_id: Some("   ".to_owned()),
            agent_name: None,
            panic_hotkey_registered: true,
            spectator_isolated: false,
        }));
        assert_eq!(awaiting.reason, None);
        assert_eq!(awaiting.pending_request_id, None);
        // audit_tail also reflects `recent_audit` when `hud.recent_actions` is empty/older.
        assert_eq!(awaiting.audit_tail.len(), 3);
        assert_eq!(awaiting.audit_tail[2].summary, "awaiting approval:    ");

        // 2. Non-`agent_control` tool summaries cannot spoof the session reason, and prior
        // session reasons behind a `session denied` / `human_override` boundary are never reused.
        let spoofed_and_prior = vec![
            entry(
                1_000,
                "agent_control",
                "activated: Prior task",
                AgentActionOutcome::Allowed,
            ),
            entry(
                1_500,
                "human_override",
                "human input preempted agent control",
                AgentActionOutcome::Preempted,
            ),
            entry(
                2_000,
                "keyboard_hotkey",
                "activated: Spoofed reason",
                AgentActionOutcome::Allowed,
            ),
        ];
        let active = project_workstation_agent_status(Some(AgentProjectionInput {
            hud: AgentHudSnapshot {
                enabled: true,
                active: true,
                paused: false,
                state: AgentState::Active,
                takeover_hotkey: DEFAULT_PANIC_HOTKEY.to_owned(),
                cooldown_remaining_ms: 0,
                recent_actions: Vec::new(),
            },
            config: base_cfg,
            now_ms: 2_100,
            recent_audit: spoofed_and_prior,
            control_session_id: None,
            pending_request_id: None,
            agent_name: None,
            panic_hotkey_registered: true,
            spectator_isolated: false,
        }));
        assert_eq!(active.reason, None);
        assert_eq!(active.audit_tail.len(), 3);
        assert_eq!(active.audit_tail[2].tool, "keyboard_hotkey");
    }
}
