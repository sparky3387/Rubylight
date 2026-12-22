//! `GET` and `POST /workstation/agent`: host AI agent safety HUD status and
//! remote human-supervision controls (`approve`, `deny`, `pause`, `takeover`, `reset`).
//!
//! Advertised by [`crate::feature::WORKSTATION_AGENT`].

use serde::{Deserialize, Serialize};

use crate::mcp_ipc::{
    AgentActionEntry, AgentActionOutcome, AgentHudSnapshot, AgentState, DEFAULT_PANIC_HOTKEY,
};

/// Path under [`crate::PREFIX`] for reading the host AI agent HUD and invoking controls.
pub const PATH: &str = "/workstation/agent";

/// Maximum number of recent redacted audit rows returned in [`WorkstationAgentStatus::audit_tail`].
pub const MAX_AUDIT_TAIL: usize = 5;

/// Lifecycle state of the host AI agent safety guard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkstationAgentState {
    Disabled,
    Idle,
    AwaitingApproval,
    Active,
    Paused,
    Killed,
    /// A state added by a newer host.
    #[serde(other)]
    Unknown,
}

/// One redacted audit entry returned in [`WorkstationAgentStatus::audit_tail`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkstationAgentAuditRow {
    pub timestamp_ms: u64,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub summary: String,
}

/// `GET /workstation/agent` and `POST /workstation/agent` response body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkstationAgentStatus {
    /// True when the host MCP bridge is running.
    pub available: bool,
    pub state: WorkstationAgentState,
    pub active: bool,
    pub paused: bool,
    pub awaiting_approval: bool,
    pub killed: bool,
    #[serde(default)]
    pub control_session_id: Option<String>,
    /// Opaque, monotonic, non-reusable identifier for the currently pending
    /// approval request. Present only while [`Self::awaiting_approval`] is
    /// `true`; `None` once active, denied, paused, killed, or idle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_request_id: Option<String>,
    #[serde(default)]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub actions_per_sec: u32,
    #[serde(default)]
    pub max_actions_per_sec: u32,
    #[serde(default)]
    pub panic_hotkey: String,
    #[serde(default)]
    pub panic_hotkey_registered: bool,
    #[serde(default)]
    pub spectator_isolated: bool,
    #[serde(default)]
    pub cooldown_remaining_ms: u64,
    #[serde(default)]
    pub audit_tail: Vec<WorkstationAgentAuditRow>,
}

impl WorkstationAgentStatus {
    /// Status returned when the host MCP bridge is not running.
    pub fn unavailable() -> Self {
        Self {
            available: false,
            state: WorkstationAgentState::Disabled,
            active: false,
            paused: false,
            awaiting_approval: false,
            killed: false,
            control_session_id: None,
            pending_request_id: None,
            agent_name: None,
            reason: None,
            actions_per_sec: 0,
            max_actions_per_sec: 0,
            panic_hotkey: DEFAULT_PANIC_HOTKEY.to_owned(),
            panic_hotkey_registered: false,
            spectator_isolated: false,
            cooldown_remaining_ms: 0,
            audit_tail: Vec::new(),
        }
    }

    /// Projects this remote host status into the shared [`AgentHudSnapshot`] consumed by
    /// Nightjar's stream/Work HUD banners and panic hotkey matching.
    pub fn to_hud_snapshot(&self) -> AgentHudSnapshot {
        let state = match self.state {
            WorkstationAgentState::Disabled => AgentState::Disabled,
            WorkstationAgentState::Idle => AgentState::Idle,
            WorkstationAgentState::AwaitingApproval => AgentState::AwaitingApproval,
            WorkstationAgentState::Active => AgentState::Active,
            WorkstationAgentState::Paused => AgentState::HumanPaused,
            WorkstationAgentState::Killed => AgentState::Killed,
            WorkstationAgentState::Unknown => {
                if !self.available {
                    AgentState::Disabled
                } else if self.killed {
                    AgentState::Killed
                } else if self.awaiting_approval {
                    AgentState::AwaitingApproval
                } else if self.paused {
                    AgentState::HumanPaused
                } else if self.active {
                    AgentState::Active
                } else {
                    AgentState::Idle
                }
            }
        };
        let takeover_hotkey = if self.panic_hotkey.trim().is_empty() {
            DEFAULT_PANIC_HOTKEY.to_owned()
        } else {
            self.panic_hotkey.clone()
        };
        let start = self.audit_tail.len().saturating_sub(MAX_AUDIT_TAIL);
        let recent_actions = self.audit_tail[start..]
            .iter()
            .map(|row| AgentActionEntry {
                timestamp_ms: row.timestamp_ms,
                tool: row.tool.clone(),
                summary: row.summary.clone(),
                outcome: match row.outcome.trim().to_ascii_lowercase().as_str() {
                    "allowed" => AgentActionOutcome::Allowed,
                    "denied" => AgentActionOutcome::Denied,
                    "preempted" => AgentActionOutcome::Preempted,
                    "rate_limited" => AgentActionOutcome::RateLimited,
                    _ => AgentActionOutcome::Error,
                },
            })
            .collect();
        AgentHudSnapshot {
            enabled: self.available && state != AgentState::Disabled,
            active: state == AgentState::Active,
            paused: state == AgentState::HumanPaused,
            state,
            takeover_hotkey,
            cooldown_remaining_ms: self.cooldown_remaining_ms,
            recent_actions,
        }
    }
}

/// Human-supervision control action sent to `POST /workstation/agent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkstationAgentAction {
    Approve,
    Deny,
    Pause,
    Takeover,
    Reset,
}

/// `POST /workstation/agent` request body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkstationAgentActionRequest {
    pub action: WorkstationAgentAction,
    /// Opaque pending request identifier copied from
    /// [`WorkstationAgentStatus::pending_request_id`]. Required for
    /// [`WorkstationAgentAction::Approve`]; omitted or ignored for other actions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_decodes_fixture_and_ignores_unknown_fields_and_states() {
        let status: WorkstationAgentStatus =
            serde_json::from_str(include_str!("../tests/fixtures/workstation_agent.json")).unwrap();
        assert!(status.available);
        assert_eq!(status.state, WorkstationAgentState::Active);
        assert!(status.active);
        assert!(!status.paused);
        assert!(!status.awaiting_approval);
        assert!(!status.killed);
        assert_eq!(status.pending_request_id, None);
        assert_eq!(status.actions_per_sec, 3);
        assert_eq!(status.max_actions_per_sec, 10);
        assert_eq!(status.panic_hotkey, "Ctrl+Alt+Esc");
        assert!(status.panic_hotkey_registered);
        assert!(status.spectator_isolated);
        assert_eq!(status.audit_tail.len(), 2);

        let hud = status.to_hud_snapshot();
        assert!(hud.enabled);
        assert!(hud.active);
        assert!(!hud.paused);
        assert_eq!(hud.state, AgentState::Active);
        assert_eq!(hud.recent_actions.len(), 2);
        assert_eq!(hud.recent_actions[0].outcome, AgentActionOutcome::Allowed);

        let newer: WorkstationAgentStatus = serde_json::from_str(
            r#"{
                "available": true,
                "state": "supervising",
                "active": false,
                "paused": true,
                "awaiting_approval": false,
                "killed": false,
                "panic_hotkey": "",
                "future_metric": 42
            }"#,
        )
        .unwrap();
        assert_eq!(newer.state, WorkstationAgentState::Unknown);
        let fallback_hud = newer.to_hud_snapshot();
        assert_eq!(fallback_hud.state, AgentState::HumanPaused);
        assert_eq!(fallback_hud.takeover_hotkey, DEFAULT_PANIC_HOTKEY);
    }

    #[test]
    fn action_request_is_strict_and_rejects_unknown_fields_and_actions() {
        for (wire, expected) in [
            ("approve", WorkstationAgentAction::Approve),
            ("deny", WorkstationAgentAction::Deny),
            ("pause", WorkstationAgentAction::Pause),
            ("takeover", WorkstationAgentAction::Takeover),
            ("reset", WorkstationAgentAction::Reset),
        ] {
            let parsed: WorkstationAgentActionRequest =
                serde_json::from_str(&format!(r#"{{"action":"{wire}"}}"#)).unwrap();
            assert_eq!(parsed.action, expected);
            assert_eq!(parsed.request_id, None);
        }

        let bound_approve: WorkstationAgentActionRequest =
            serde_json::from_str(r#"{"action":"approve","request_id":"req-7"}"#).unwrap();
        assert_eq!(bound_approve.action, WorkstationAgentAction::Approve);
        assert_eq!(bound_approve.request_id.as_deref(), Some("req-7"));
        assert_eq!(
            serde_json::to_string(&bound_approve).unwrap(),
            r#"{"action":"approve","request_id":"req-7"}"#
        );

        let takeover_json = serde_json::to_string(&WorkstationAgentActionRequest {
            action: WorkstationAgentAction::Takeover,
            request_id: None,
        })
        .unwrap();
        assert_eq!(takeover_json, r#"{"action":"takeover"}"#);

        assert!(
            serde_json::from_str::<WorkstationAgentActionRequest>(
                r#"{"action":"takeover","force":true}"#,
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<WorkstationAgentActionRequest>(
                r#"{"action":"approve","request_id":"req-7","force":true}"#,
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<WorkstationAgentActionRequest>(r#"{"action":"resume"}"#)
                .is_err()
        );
        assert!(serde_json::from_str::<WorkstationAgentActionRequest>(r#"{}"#).is_err());
    }

    #[test]
    fn status_round_trips_optional_pending_request_id_without_breaking_active_wire() {
        let active_status: WorkstationAgentStatus =
            serde_json::from_str(include_str!("../tests/fixtures/workstation_agent.json")).unwrap();
        let active_val = serde_json::to_value(&active_status).unwrap();
        assert!(active_val.get("pending_request_id").is_none());

        let awaiting: WorkstationAgentStatus = serde_json::from_str(
            r#"{
                "available": true,
                "state": "awaiting_approval",
                "active": false,
                "paused": false,
                "awaiting_approval": true,
                "killed": false,
                "pending_request_id": "req-42",
                "panic_hotkey": "Ctrl+Alt+Esc",
                "audit_tail": []
            }"#,
        )
        .unwrap();
        assert_eq!(awaiting.pending_request_id.as_deref(), Some("req-42"));
        let round = serde_json::to_value(&awaiting).unwrap();
        assert_eq!(round["pending_request_id"], "req-42");
    }
}
