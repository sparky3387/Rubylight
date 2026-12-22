//! Parity tests for `GET` and `POST /api/native/v1/workstation/agent`.
use super::*;
use butterpollo_session::mcp_bridge::unix_time_ms;
use butterpollo_stream::mcp_bridge::{StreamMcpBridge, install_bridge, remove_bridge};
use rubylight_native_api::mcp_ipc::{
    AgentControlAction, AgentGuardConfig, IPC_PROTOCOL_VERSION, McpIpcRequest, McpOp, McpProfile,
};
use rubylight_native_api::workstation_agent::{WorkstationAgentState, WorkstationAgentStatus};

async fn post_action(s: &Setup, body: &str) -> Reply {
    send(
        &s.f,
        true,
        &s.connection,
        "POST",
        &format!("{PREFIX}/workstation/agent"),
        Some("application/json"),
        body.as_bytes().to_vec(),
    )
    .await
}

#[tokio::test]
async fn workstation_agent_enforces_permissions_and_controls_live_bridge() {
    // List-only device is not advertised `workstation_agent` and gets 403 on GET.
    let list_only = Setup::with(LIST);
    let caps: Capabilities =
        serde_json::from_slice(&list_only.get("/capabilities").await.body).unwrap();
    assert!(!caps.features.iter().any(|f| f == "workstation_agent"));
    list_only
        .get("/workstation/agent")
        .await
        .assert_error(403, "permission_required");

    // Viewer is advertised `workstation_agent`, reads unavailable/disabled status with
    // Cache-Control: no-store, and gets 403 permission_required on POST without Launch.
    let viewer = Setup::with(LIST | VIEW_BIT);
    let caps: Capabilities =
        serde_json::from_slice(&viewer.get("/capabilities").await.body).unwrap();
    assert!(caps.features.iter().any(|f| f == "workstation_agent"));
    let reply = viewer.get("/workstation/agent").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
    let unavailable: WorkstationAgentStatus = serde_json::from_slice(&reply.body).unwrap();
    assert!(!unavailable.available);
    assert_eq!(unavailable.state, WorkstationAgentState::Disabled);
    post_action(&viewer, r#"{"action":"takeover"}"#)
        .await
        .assert_error(403, "permission_required");

    // Launcher without Host control gets 403 host_control_required on POST.
    let launcher = Setup::new();
    post_action(&launcher, r#"{"action":"takeover"}"#)
        .await
        .assert_error(403, "host_control_required");

    // With Host control, unknown fields/actions get 400 invalid_request and missing bridge gets 503.
    launcher.host_control(true);
    post_action(&launcher, r#"{"action":"takeover","extra":true}"#)
        .await
        .assert_error(400, "invalid_request");
    post_action(&launcher, r#"{"action":"resume"}"#)
        .await
        .assert_error(400, "invalid_request");
    post_action(&launcher, r#"{"action":"takeover"}"#)
        .await
        .assert_error(503, "temporarily_unavailable");

    // Install a live host MCP bridge and verify every state transition over HTTPS.
    let cfg = AgentGuardConfig {
        enabled: true,
        require_session_approval: true,
        panic_hotkey: "Ctrl+Alt+Esc".to_owned(),
        max_actions_per_sec: 15,
        prefer_spectator_virtual_display: false,
        ..Default::default()
    };
    let bridge = Arc::new(StreamMcpBridge::new(
        Arc::clone(launcher.host()),
        cfg,
        false,
    ));
    bridge.set_panic_hotkey_registered_for_test(true);
    install_bridge(launcher.host(), Arc::clone(&bridge));

    let request_control_for_conn = |conn_id: u64, id: u64, reason: &str| {
        let resp = bridge.dispatcher().handle_request_for_conn(
            Some(conn_id),
            McpIpcRequest {
                id,
                version: IPC_PROTOCOL_VERSION,
                profile: McpProfile::ComputerUse,
                op: McpOp::AgentControl {
                    action: AgentControlAction::RequestControl,
                    reason: Some(reason.to_owned()),
                    limit: None,
                },
            },
            unix_time_ms(),
        );
        assert!(resp.ok);
    };

    request_control_for_conn(1, 1, "Verify build output");
    let awaiting_reply = launcher.get("/workstation/agent").await;
    assert_eq!(awaiting_reply.status, StatusCode::OK);
    assert_eq!(awaiting_reply.headers[header::CACHE_CONTROL], "no-store");
    let awaiting: WorkstationAgentStatus = serde_json::from_slice(&awaiting_reply.body).unwrap();
    assert!(awaiting.available);
    assert_eq!(awaiting.state, WorkstationAgentState::AwaitingApproval);
    assert!(awaiting.awaiting_approval);
    assert_eq!(awaiting.reason.as_deref(), Some("Verify build output"));
    assert_eq!(awaiting.max_actions_per_sec, 15);
    assert!(awaiting.panic_hotkey_registered);
    let req_a = awaiting
        .pending_request_id
        .clone()
        .expect("pending_request_id present while awaiting approval");
    assert!(req_a.starts_with("req-") && req_a.len() > 8);

    // Missing or blank request_id on Approve returns 409 revision_conflict.
    post_action(&launcher, r#"{"action":"approve"}"#)
        .await
        .assert_error(409, "revision_conflict");
    post_action(&launcher, r#"{"action":"approve","request_id":"   "}"#)
        .await
        .assert_error(409, "revision_conflict");

    // Requester A disconnects and Requester B requests control -> gets a fresh request_id.
    bridge
        .dispatcher()
        .on_connection_disconnect(1, unix_time_ms());
    request_control_for_conn(2, 2, "Replacement requester B");
    let awaiting_b: WorkstationAgentStatus =
        serde_json::from_slice(&launcher.get("/workstation/agent").await.body).unwrap();
    assert_eq!(awaiting_b.state, WorkstationAgentState::AwaitingApproval);
    let req_b = awaiting_b
        .pending_request_id
        .clone()
        .expect("replacement requester B must get a fresh pending_request_id");
    assert!(req_b.starts_with("req-") && req_b.len() > 8);
    assert_ne!(req_a, req_b);

    // Stale Approve for requester A returns 409 and MUST NOT approve requester B.
    post_action(
        &launcher,
        &format!(r#"{{"action":"approve","request_id":"{req_a}"}}"#),
    )
    .await
    .assert_error(409, "revision_conflict");
    let still_waiting: WorkstationAgentStatus =
        serde_json::from_slice(&launcher.get("/workstation/agent").await.body).unwrap();
    assert_eq!(still_waiting.state, WorkstationAgentState::AwaitingApproval);
    assert_eq!(
        still_waiting.pending_request_id.as_deref(),
        Some(req_b.as_str())
    );

    // Matching Approve for requester B -> Active (clears pending_request_id).
    let approved_reply = post_action(
        &launcher,
        &format!(r#"{{"action":"approve","request_id":"{req_b}"}}"#),
    )
    .await;
    assert_eq!(
        approved_reply.status,
        StatusCode::OK,
        "{}",
        approved_reply.text()
    );
    assert_eq!(approved_reply.headers[header::CACHE_CONTROL], "no-store");
    let approved: WorkstationAgentStatus = serde_json::from_slice(&approved_reply.body).unwrap();
    assert_eq!(approved.state, WorkstationAgentState::Active);
    assert!(approved.active && !approved.awaiting_approval);
    assert_eq!(approved.pending_request_id, None);

    // Pause -> Paused.
    let paused_reply = post_action(&launcher, r#"{"action":"pause"}"#).await;
    assert_eq!(
        paused_reply.status,
        StatusCode::OK,
        "{}",
        paused_reply.text()
    );
    let paused: WorkstationAgentStatus = serde_json::from_slice(&paused_reply.body).unwrap();
    assert_eq!(paused.state, WorkstationAgentState::Paused);
    assert!(paused.paused && !paused.active);
    assert!(paused.cooldown_remaining_ms > 0);
    assert_eq!(paused.pending_request_id, None);

    // Takeover -> Killed.
    let killed_reply = post_action(&launcher, r#"{"action":"takeover"}"#).await;
    assert_eq!(
        killed_reply.status,
        StatusCode::OK,
        "{}",
        killed_reply.text()
    );
    let killed: WorkstationAgentStatus = serde_json::from_slice(&killed_reply.body).unwrap();
    assert_eq!(killed.state, WorkstationAgentState::Killed);
    assert!(killed.killed && !killed.active);
    assert_eq!(killed.pending_request_id, None);

    // Reset -> Idle.
    let reset_reply = post_action(&launcher, r#"{"action":"reset"}"#).await;
    assert_eq!(reset_reply.status, StatusCode::OK, "{}", reset_reply.text());
    let reset: WorkstationAgentStatus = serde_json::from_slice(&reset_reply.body).unwrap();
    assert_eq!(reset.state, WorkstationAgentState::Idle);
    assert!(!reset.killed && !reset.active);

    // Request again -> Deny -> Idle.
    request_control_for_conn(3, 3, "Retry task");
    let denied_reply = post_action(&launcher, r#"{"action":"deny"}"#).await;
    assert_eq!(
        denied_reply.status,
        StatusCode::OK,
        "{}",
        denied_reply.text()
    );
    let denied: WorkstationAgentStatus = serde_json::from_slice(&denied_reply.body).unwrap();
    assert_eq!(denied.state, WorkstationAgentState::Idle);
    assert!(!denied.awaiting_approval && !denied.active);
    assert_eq!(denied.pending_request_id, None);
    assert!(!denied.audit_tail.is_empty());

    // Live disable agent control (bridge stays registered, e.g. --dev diagnostics):
    // POST mutations including takeover MUST return 503 temporarily_unavailable without
    // transitioning to Killed or interrupting Workstation!
    bridge.update_config(AgentGuardConfig {
        enabled: false,
        prefer_spectator_virtual_display: false,
        ..Default::default()
    });
    for body in [
        r#"{"action":"takeover"}"#,
        r#"{"action":"approve","request_id":"req-3"}"#,
        r#"{"action":"deny"}"#,
        r#"{"action":"pause"}"#,
        r#"{"action":"reset"}"#,
    ] {
        post_action(&launcher, body)
            .await
            .assert_error(503, "temporarily_unavailable");
    }
    let disabled_status: WorkstationAgentStatus =
        serde_json::from_slice(&launcher.get("/workstation/agent").await.body).unwrap();
    assert_eq!(disabled_status.state, WorkstationAgentState::Disabled);
    assert!(!disabled_status.killed);
    assert_eq!(disabled_status.pending_request_id, None);

    let _ = remove_bridge(launcher.host());
}
