//! `GET` and `POST /workstation/agent`: host AI agent safety HUD status and
//! remote human-supervision controls (`approve`, `deny`, `pause`, `takeover`, `reset`).
use super::{
    Failure, Reply, caller, json, read_body, require, require_host_control, require_view_or_launch,
};
use axum::{
    Extension,
    extract::{Request, State},
    http::StatusCode,
};
use butterpollo_session::{
    mcp_bridge::{AgentActionError, McpSessionStatus, unix_time_ms},
    native::{
        self, LAUNCH,
        workstation_agent::{AgentProjectionInput, project_workstation_agent_status},
    },
    state::Client,
};
use butterpollo_stream::{
    mcp_bridge::{StreamMcpBridge, active_bridge},
    state::Shared,
    tls::Connection,
};
use rubylight_native_api::{
    error::ErrorCode,
    workstation_agent::{WorkstationAgentActionRequest, WorkstationAgentStatus},
};

fn require_read_access(client: &Client) -> Result<(), Failure> {
    if native::host_control(client) {
        return Ok(());
    }
    require_view_or_launch(client)
}

fn require_control_access(client: &Client) -> Result<(), Failure> {
    require(client, LAUNCH, "Launch applications")?;
    require_host_control(client)?;
    Ok(())
}

fn project_status(
    snap: McpSessionStatus,
    panic_hotkey_registered: bool,
    now_ms: u64,
) -> WorkstationAgentStatus {
    project_workstation_agent_status(Some(AgentProjectionInput {
        hud: snap.hud,
        config: snap.config,
        now_ms,
        recent_audit: snap.recent_audit,
        control_session_id: snap.geometry.display_id,
        pending_request_id: snap.pending_request_id,
        agent_name: None,
        panic_hotkey_registered,
        spectator_isolated: snap.geometry.spectator_isolated,
    }))
}

fn snapshot_status(bridge: &StreamMcpBridge, now_ms: u64) -> WorkstationAgentStatus {
    let snap = bridge.dispatcher().effective_session_status(now_ms);
    project_status(snap, bridge.panic_hotkey_registered(), now_ms)
}

fn map_action_error(error: AgentActionError) -> Failure {
    match error {
        AgentActionError::Disabled => Failure::new(
            ErrorCode::TemporarilyUnavailable,
            "Host AI agent control is disabled.",
        ),
        AgentActionError::Conflict(msg) => Failure::new(ErrorCode::RevisionConflict, msg),
        AgentActionError::Internal(msg) => Failure::new(ErrorCode::TemporarilyUnavailable, msg),
    }
}

/// `GET /workstation/agent`: returns the current host AI agent safety HUD status
/// (or `{ available: false, state: "disabled", ... }` when the host MCP bridge is not active).
pub async fn read(State(h): State<Shared>, Extension(c): Extension<Connection>) -> Reply {
    let client = caller(&h, &c)?;
    require_read_access(&client)?;
    let status = tokio::task::spawn_blocking(move || -> Result<WorkstationAgentStatus, Failure> {
        let client = caller(&h, &c)?;
        require_read_access(&client)?;
        let Some(bridge) = active_bridge(&h) else {
            return Ok(project_workstation_agent_status(None));
        };
        Ok(snapshot_status(&bridge, unix_time_ms()))
    })
    .await
    .map_err(|_| {
        Failure::new(
            ErrorCode::Internal,
            "Workstation agent status task terminated unexpectedly.",
        )
    })??;
    Ok(json(StatusCode::OK, &status))
}

/// `POST /workstation/agent` with `{"action": "approve" | "deny" | "pause" | "takeover" | "reset", "request_id": "..."}`.
pub async fn act(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    request: Request,
) -> Reply {
    let client = caller(&h, &c)?;
    require_control_access(&client)?;
    let bytes = read_body(request).await?;
    let req: WorkstationAgentActionRequest = serde_json::from_slice(&bytes).map_err(|error| {
        Failure::new(
            ErrorCode::InvalidRequest,
            format!("The body is not a workstation agent action request: {error}."),
        )
    })?;
    // Re-verify live pairing, Launch permission, and Host control AFTER the body arrives,
    // immediately before invoking the host MCP bridge, so a grant revoked while the body
    // streamed in can never approve, pause, take over, or reset the host agent.
    let status = tokio::task::spawn_blocking(move || -> Result<WorkstationAgentStatus, Failure> {
        let client = caller(&h, &c)?;
        require_control_access(&client)?;
        let Some(bridge) = active_bridge(&h) else {
            return Err(Failure::new(
                ErrorCode::TemporarilyUnavailable,
                "The host MCP bridge is not active.",
            ));
        };
        let now_ms = unix_time_ms();
        let updated = bridge
            .dispatcher()
            .apply_native_agent_action(req.action, req.request_id.as_deref(), now_ms)
            .map_err(map_action_error)?;
        Ok(project_status(
            updated,
            bridge.panic_hotkey_registered(),
            unix_time_ms(),
        ))
    })
    .await
    .map_err(|_| {
        Failure::new(
            ErrorCode::Internal,
            "Workstation agent control task terminated unexpectedly.",
        )
    })??;
    Ok(json(StatusCode::OK, &status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::header};
    use butterpollo_stream::{
        mcp_bridge::{StreamMcpBridge, install_bridge, remove_bridge},
        state::test_support::Fixture,
    };
    use rubylight_native_api::mcp_ipc::{
        AgentControlAction, AgentGuardConfig, AgentState, IPC_PROTOCOL_VERSION, McpIpcRequest,
        McpOp, McpProfile,
    };
    use rubylight_native_api::workstation_agent::WorkstationAgentState;
    use std::sync::Arc;
    use tokio::io::AsyncWriteExt;
    use tokio_util::io::ReaderStream;

    fn install_awaiting_bridge(f: &Fixture) -> Arc<StreamMcpBridge> {
        let cfg = AgentGuardConfig {
            enabled: true,
            require_session_approval: true,
            panic_hotkey: "Ctrl+Alt+Esc".to_owned(),
            prefer_spectator_virtual_display: false,
            ..Default::default()
        };
        let bridge = Arc::new(StreamMcpBridge::new(Arc::clone(&f.host), cfg, false));
        let resp = bridge.dispatcher().handle_request_for_conn(
            Some(1),
            McpIpcRequest {
                id: 1,
                version: IPC_PROTOCOL_VERSION,
                profile: McpProfile::ComputerUse,
                op: McpOp::AgentControl {
                    action: AgentControlAction::RequestControl,
                    reason: Some("permission race check".to_owned()),
                    limit: None,
                },
            },
            unix_time_ms(),
        );
        assert!(resp.ok);
        install_bridge(&f.host, Arc::clone(&bridge));
        bridge
    }

    fn post_json_request(body: impl Into<Body>) -> Request {
        Request::builder()
            .method("POST")
            .uri("/api/native/v1/workstation/agent")
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.into())
            .unwrap()
    }

    #[tokio::test]
    async fn act_rechecks_live_permissions_after_body_arrives() {
        // Case 1: LAUNCH revoked while the POST body streams in.
        let f = Fixture::new();
        let _ = f.client(LAUNCH);
        f.host.paired.write().unwrap().clients[0]
            .extra
            .insert("host_control".into(), serde_json::json!(true));
        let bridge = install_awaiting_bridge(&f);
        let live_req_id = snapshot_status(&bridge, unix_time_ms())
            .pending_request_id
            .expect("pending_request_id present while awaiting approval");
        let conn = f.connection(true);
        let (reader, mut writer) = tokio::io::duplex(256);
        let req = Request::builder()
            .method("POST")
            .uri("/api/native/v1/workstation/agent")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(ReaderStream::new(reader)))
            .unwrap();
        let h = f.host.clone();
        let task = tokio::spawn(async move { act(State(h), Extension(conn), req).await });
        writer.write_all(br#"{"action":"#).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        f.host.paired.write().unwrap().clients[0].perm = butterpollo_session::native::VIEW;
        writer
            .write_all(format!(r#""approve","request_id":"{live_req_id}"}}"#).as_bytes())
            .await
            .unwrap();
        drop(writer);
        let err = task.await.unwrap().unwrap_err();
        assert_eq!(err.0.code, ErrorCode::PermissionRequired);
        assert_eq!(
            bridge.hud_snapshot(unix_time_ms()).state,
            AgentState::AwaitingApproval
        );
        let _ = remove_bridge(&f.host);

        // Case 2: host_control revoked while the POST body streams in.
        let f = Fixture::new();
        let _ = f.client(LAUNCH);
        f.host.paired.write().unwrap().clients[0]
            .extra
            .insert("host_control".into(), serde_json::json!(true));
        let bridge = install_awaiting_bridge(&f);
        let conn = f.connection(true);
        let (reader, mut writer) = tokio::io::duplex(256);
        let req = Request::builder()
            .method("POST")
            .uri("/api/native/v1/workstation/agent")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(ReaderStream::new(reader)))
            .unwrap();
        let h = f.host.clone();
        let task = tokio::spawn(async move { act(State(h), Extension(conn), req).await });
        writer.write_all(br#"{"action":"#).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        f.host.paired.write().unwrap().clients[0]
            .extra
            .remove("host_control");
        writer.write_all(br#""takeover"}"#).await.unwrap();
        drop(writer);
        let err = task.await.unwrap().unwrap_err();
        assert_eq!(err.0.code, ErrorCode::HostControlRequired);
        assert_eq!(
            bridge.hud_snapshot(unix_time_ms()).state,
            AgentState::AwaitingApproval
        );
        let _ = remove_bridge(&f.host);
    }

    #[tokio::test]
    async fn approve_rejects_missing_or_stale_request_id_with_409_and_accepts_matching_id() {
        let f = Fixture::new();
        let _ = f.client(LAUNCH);
        f.host.paired.write().unwrap().clients[0]
            .extra
            .insert("host_control".into(), serde_json::json!(true));
        let bridge = install_awaiting_bridge(&f);

        // Requester A has a unique opaque pending_request_id.
        let status_a = snapshot_status(&bridge, unix_time_ms());
        let req_a = status_a
            .pending_request_id
            .expect("requester A pending_request_id");
        assert!(req_a.starts_with("req-") && req_a.len() > 8);

        // Missing or blank request_id returns HTTP 409 Conflict.
        for body in [
            r#"{"action":"approve"}"#,
            r#"{"action":"approve","request_id":"   "}"#,
        ] {
            let err = act(
                State(f.host.clone()),
                Extension(f.connection(true)),
                post_json_request(body),
            )
            .await
            .unwrap_err();
            assert_eq!(err.0.code.status(), 409);
            assert_eq!(err.0.code, ErrorCode::RevisionConflict);
        }

        // Requester A disconnects and Requester B requests control -> gets a distinct ID.
        bridge
            .dispatcher()
            .on_connection_disconnect(1, unix_time_ms());
        let resp_b = bridge.dispatcher().handle_request_for_conn(
            Some(2),
            McpIpcRequest {
                id: 2,
                version: IPC_PROTOCOL_VERSION,
                profile: McpProfile::ComputerUse,
                op: McpOp::AgentControl {
                    action: AgentControlAction::RequestControl,
                    reason: Some("requester B".to_owned()),
                    limit: None,
                },
            },
            unix_time_ms(),
        );
        assert!(resp_b.ok);
        let req_b = snapshot_status(&bridge, unix_time_ms())
            .pending_request_id
            .expect("requester B pending_request_id");
        assert!(req_b.starts_with("req-") && req_b.len() > 8);
        assert_ne!(req_a, req_b);

        // Stale req_a returns 409 Conflict and NEVER approves requester B.
        let stale = act(
            State(f.host.clone()),
            Extension(f.connection(true)),
            post_json_request(format!(r#"{{"action":"approve","request_id":"{req_a}"}}"#)),
        )
        .await
        .unwrap_err();
        assert_eq!(stale.0.code.status(), 409);
        assert_eq!(
            bridge.hud_snapshot(unix_time_ms()).state,
            AgentState::AwaitingApproval
        );
        assert_eq!(
            snapshot_status(&bridge, unix_time_ms())
                .pending_request_id
                .as_deref(),
            Some(req_b.as_str())
        );

        // Matching req_b approves requester B and clears pending_request_id.
        let ok_resp = act(
            State(f.host.clone()),
            Extension(f.connection(true)),
            post_json_request(format!(r#"{{"action":"approve","request_id":"{req_b}"}}"#)),
        )
        .await
        .expect("matching request_id must succeed");
        assert_eq!(ok_resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(ok_resp.into_body(), 16 * 1024)
            .await
            .unwrap();
        let active: WorkstationAgentStatus = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(active.state, WorkstationAgentState::Active);
        assert_eq!(active.pending_request_id, None);

        let _ = remove_bridge(&f.host);
    }

    #[tokio::test]
    async fn disabled_agent_control_returns_503_for_post_without_mutating_state() {
        let f = Fixture::new();
        let _ = f.client(LAUNCH);
        f.host.paired.write().unwrap().clients[0]
            .extra
            .insert("host_control".into(), serde_json::json!(true));
        // Bridge running for --dev diagnostics only while agent control is disabled.
        let bridge = Arc::new(StreamMcpBridge::new(
            Arc::clone(&f.host),
            AgentGuardConfig::default(),
            true,
        ));
        install_bridge(&f.host, Arc::clone(&bridge));

        for body in [
            r#"{"action":"takeover"}"#,
            r#"{"action":"approve","request_id":"req-1"}"#,
            r#"{"action":"deny"}"#,
            r#"{"action":"pause"}"#,
            r#"{"action":"reset"}"#,
        ] {
            let err = act(
                State(f.host.clone()),
                Extension(f.connection(true)),
                post_json_request(body),
            )
            .await
            .unwrap_err();
            assert_eq!(err.0.code.status(), 503, "{body}");
            assert_eq!(err.0.code, ErrorCode::TemporarilyUnavailable, "{body}");
        }
        assert_eq!(
            bridge.hud_snapshot(unix_time_ms()).state,
            AgentState::Disabled
        );

        let _ = remove_bridge(&f.host);
    }
}
