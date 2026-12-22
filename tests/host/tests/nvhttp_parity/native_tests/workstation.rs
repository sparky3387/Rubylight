//! Workstation control must be inaccessible with ordinary pairing and game
//! grants, and follow the live Work grant exactly once a provider registers.
use super::*;
use rubylight_native_api::{feature, workstation as wire};

fn routes() -> [(&'static str, &'static str); 7] {
    [
        ("GET", wire::STATUS_PATH),
        ("POST", wire::SESSION_PATH),
        ("POST", wire::VIEWERS_PATH),
        ("POST", wire::DISPLAYS_PATH),
        ("POST", wire::APPS_PATH),
        ("POST", wire::MANAGE_PATH),
        ("POST", wire::BROWSER_PATH),
    ]
}

async fn call(s: &Setup, connection: &Connection, method: &str, path: &str, body: &[u8]) -> Reply {
    send(
        &s.f,
        true,
        connection,
        method,
        &format!("{PREFIX}{path}"),
        Some("application/json"),
        body.to_vec(),
    )
    .await
}

#[tokio::test]
async fn workstation_control_requires_a_registered_provider() {
    for bits in [1, VIEW_BIT, ALL, u32::MAX] {
        let s = Setup::with(bits);
        assert!(s.host().work_runtime.get().is_none());
        assert!(s.host().workspaces.get().is_none());
        assert!(s.host().background_games.get().is_none());
        let caps = api(&s.f, &s.connection, "GET", "/capabilities").await;
        let capabilities: Capabilities = serde_json::from_slice(&caps.body).unwrap();
        assert!(
            !capabilities
                .features
                .iter()
                .any(|key| key == feature::WORKSTATION_CONTROL),
            "{bits}: no provider is registered, so the feature stays hidden"
        );
        for (method, path) in routes() {
            let reply = call(&s, &s.connection, method, path, br#"{"owner":true}"#).await;
            reply.assert_error(403, "permission_required");
            assert_eq!(
                reply.headers[header::CACHE_CONTROL],
                "no-store",
                "{method} {path} must never be cached"
            );
        }
    }
}

use butterpollo_session::workstation as host;

#[path = "workstation_live.rs"]
mod live;

fn register_provider(s: &Setup) -> host::access::Snapshot {
    live::register(s);
    s.host()
        .work_access
        .snapshot(std::slice::from_ref(&s.client))
        .unwrap()
}

fn grant_work(s: &Setup, control: bool, terminal: bool, approval: bool) {
    let snapshot = register_provider(s);
    let clients = std::slice::from_ref(&s.client);
    s.host()
        .work_access
        .update(
            clients,
            host::access::Update::Grant {
                id: snapshot.devices[0].id.clone(),
                expected_revision: snapshot.revision,
                grant: host::access::Grant {
                    view: true,
                    control,
                    terminal,
                    require_approval: approval,
                    ..Default::default()
                },
            },
        )
        .unwrap();
}

fn session_body(
    attachment: &str,
    request_id: u64,
    expected_generation: u64,
    expected_revision: u64,
    action: Value,
) -> Value {
    let mut body = json!({
        "generation": 1,
        "request_id": request_id,
        "expected_generation": expected_generation,
        "expected_revision": expected_revision,
        "action": action,
    });
    if !attachment.is_empty() {
        body["attachment"] = json!(attachment);
    }
    body
}

async fn post_json(s: &Setup, connection: &Connection, path: &str, body: Value) -> Reply {
    call(
        s,
        connection,
        "POST",
        path,
        &serde_json::to_vec(&body).unwrap(),
    )
    .await
}

#[tokio::test]
async fn workstation_control_follows_the_live_work_grant() {
    let s = Setup::with(VIEW_BIT);
    grant_work(&s, true, false, false);
    // An attachment alone cannot override missing or withdrawn PC-owner
    // permission; other paired devices with gaming grants never qualify.
    let other = other_device(&s.f, VIEW_BIT, true);
    for (connection, expected) in [(&s.connection, true), (&other, false)] {
        let caps = api(&s.f, connection, "GET", "/capabilities").await;
        let capabilities: Capabilities = serde_json::from_slice(&caps.body).unwrap();
        assert_eq!(
            capabilities
                .features
                .iter()
                .any(|key| key == feature::WORKSTATION_CONTROL),
            expected
        );
    }

    // A registered provider with no session is idle.
    let reply = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"").await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
    let status: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(status["phase"], "ended");
    assert_eq!(status["ready"], true);
    assert_eq!(status["controller"], Value::Null);
    assert_eq!(status["caller"]["role"], "control");
    assert_eq!(status["caller"]["control"], true);
    assert_eq!(status["caller"]["terminal"], false);
    assert_eq!(status["caller"]["approval_required"], false);

    // The session route answers structured refusals, never bare errors.
    let end_unconfirmed = session_body(
        "opaque",
        1,
        0,
        0,
        json!({"action": "end", "confirm_end": false}),
    );
    let reply = post_json(&s, &s.connection, wire::SESSION_PATH, end_unconfirmed).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(
        reply.json(),
        json!({"result": "refused", "request_id": 1,
            "reason": "confirm_required",
            "message": "Confirm that you want to end the workstation. Unsaved work may be lost."})
    );
    let end_confirmed = session_body(
        "opaque",
        2,
        0,
        0,
        json!({"action": "end", "confirm_end": true}),
    );
    let reply = post_json(&s, &s.connection, wire::SESSION_PATH, end_confirmed).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["result"], "refused");
    assert_eq!(reply.json()["reason"], "not_active");
    let stale = session_body(
        "opaque",
        3,
        5,
        0,
        json!({"action": "end", "confirm_end": true}),
    );
    let reply = post_json(&s, &s.connection, wire::SESSION_PATH, stale).await;
    assert_eq!(reply.json()["result"], "refused");
    assert_eq!(reply.json()["reason"], "revision_conflict");

    // The other routes map their refusals to HTTP errors.
    let list = json!({"attachment": "a", "generation": 1, "request_id": 5,
        "operation": {"op": "list"}});
    post_json(&s, &s.connection, wire::VIEWERS_PATH, list)
        .await
        .assert_error(409, "no_session");
    let launch = json!({"attachment": "a", "generation": 1, "request_id": 6,
        "operation": {"op": "launch", "app_id": 1}});
    post_json(&s, &s.connection, wire::APPS_PATH, launch)
        .await
        .assert_error(409, "no_session");
    let get = json!({"attachment": "a", "generation": 1, "request_id": 7,
        "operation": {"op": "get"}});
    post_json(&s, &s.connection, wire::DISPLAYS_PATH, get)
        .await
        .assert_error(409, "no_session");
    let issue = json!({"attachment": "a", "generation": 1, "request_id": 8,
        "operation": {"op": "issue", "seconds": 3600}});
    post_json(&s, &s.connection, wire::BROWSER_PATH, issue)
        .await
        .assert_error(409, "no_session");
    // Without the terminal grant, opening a terminal is 403 even for a controller.
    let terminal = json!({"attachment": "a", "generation": 1, "request_id": 9,
        "operation": {"op": "open_terminal"}});
    post_json(&s, &s.connection, wire::MANAGE_PATH, terminal)
        .await
        .assert_error(403, "permission_required");
    // Request misuse and oversize bodies fail loudly.
    let bad_lifetime = json!({"attachment": "a", "generation": 1, "request_id": 10,
        "operation": {"op": "issue", "seconds": 5}});
    post_json(&s, &s.connection, wire::BROWSER_PATH, bad_lifetime)
        .await
        .assert_error(400, "invalid_request");
    let typed = json!({"attachment": "a", "generation": 1, "request_id": 11,
        "operation": {"op": "list", "typo": true}});
    post_json(&s, &s.connection, wire::VIEWERS_PATH, typed)
        .await
        .assert_error(400, "invalid_request");
    let oversize = call(
        &s,
        &s.connection,
        "POST",
        wire::VIEWERS_PATH,
        &vec![b' '; 16 * 1024 + 1],
    )
    .await;
    oversize.assert_error(413, "too_large");

    // A viewer grant reads status and watches, but never mutates.
    let clients = std::slice::from_ref(&s.client);
    let access = &s.host().work_access;
    let snapshot = access.snapshot(clients).unwrap();
    access
        .update(
            clients,
            host::access::Update::Grant {
                id: snapshot.devices[0].id.clone(),
                expected_revision: snapshot.revision,
                grant: host::access::Grant {
                    view: true,
                    ..Default::default()
                },
            },
        )
        .unwrap();
    let caps = api(&s.f, &s.connection, "GET", "/capabilities").await;
    assert!(caps.text().contains(feature::WORKSTATION_CONTROL));
    let reply = call(&s, &s.connection, "GET", wire::STATUS_PATH, b"").await;
    let status: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(status["caller"]["role"], "viewer");
    assert_eq!(status["caller"]["control"], false);
    let start = session_body("", 12, 0, 0, json!({"action": "start"}));
    post_json(&s, &s.connection, wire::SESSION_PATH, start)
        .await
        .assert_error(403, "permission_required");
    let watch = session_body("", 13, 0, 0, json!({"action": "watch"}));
    let reply = post_json(&s, &s.connection, wire::SESSION_PATH, watch).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["result"], "refused");
    assert_eq!(reply.json()["reason"], "not_active");
    let launch = json!({"attachment": "a", "generation": 1, "request_id": 14,
        "operation": {"op": "launch", "app_id": 1}});
    post_json(&s, &s.connection, wire::APPS_PATH, launch)
        .await
        .assert_error(403, "permission_required");

    // The grant is read again on every request: revoking it cuts everything.
    let snapshot = access.snapshot(clients).unwrap();
    access
        .update(
            clients,
            host::access::Update::RevokeAll {
                expected_revision: snapshot.revision,
            },
        )
        .unwrap();
    for (method, path) in routes() {
        call(&s, &s.connection, method, path, br#"{"op":"list"}"#)
            .await
            .assert_error(403, "permission_required");
    }
    let caps = api(&s.f, &s.connection, "GET", "/capabilities").await;
    assert!(!caps.text().contains(feature::WORKSTATION_CONTROL));
}

#[tokio::test]
async fn second_screens_and_wan_peers_never_qualify() {
    let s = Setup::with(VIEW_BIT);
    grant_work(&s, true, false, false);
    let caps = api(&s.f, &s.connection, "GET", "/capabilities").await;
    assert!(caps.text().contains(feature::WORKSTATION_CONTROL));

    // A second-screen connection is never the verified device.
    // nvhttp derives the flag from each request, overriding the TLS extension.
    let reply = call(
        &s,
        &s.connection,
        "GET",
        &format!("{}?rlSecondScreen=1", wire::STATUS_PATH),
        b"",
    )
    .await;
    reply.assert_error(403, "permission_required");

    // The same device over the internet needs the separate WAN grant.
    let mut remote = s.connection.clone();
    remote.peer = "203.0.113.1:1234".parse().unwrap();
    let caps = api(&s.f, &remote, "GET", "/capabilities").await;
    assert!(!caps.text().contains(feature::WORKSTATION_CONTROL));
    call(&s, &remote, "GET", wire::STATUS_PATH, b"")
        .await
        .assert_error(403, "permission_required");
}
