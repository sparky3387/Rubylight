//! Workstation sync must be inaccessible with ordinary pairing and game grants.
use super::*;
use rubylight_native_api::{feature, workstation_workspaces::PATH};

#[tokio::test]
async fn workstation_workspaces_require_a_live_work_attachment() {
    for bits in [1, VIEW_BIT, ALL, u32::MAX] {
        let s = Setup::with(bits);
        let caps = api(&s.f, &s.connection, "GET", "/capabilities").await;
        let capabilities: Capabilities = serde_json::from_slice(&caps.body).unwrap();
        assert!(
            !capabilities
                .features
                .iter()
                .any(|key| key == feature::WORKSTATION_WORKSPACES)
        );
        let reply = send(
            &s.f,
            true,
            &s.connection,
            "POST",
            &format!("{PREFIX}{PATH}"),
            Some("application/json"),
            br#"{"owner":true}"#.to_vec(),
        )
        .await;
        reply.assert_error(403, "permission_required");
        assert!(!s.f.host.directory.join("workspaces").exists());
    }
}

use butterpollo_session::workstation as host;

fn evidence(sample: u64) -> host::IsolationEvidence {
    host::IsolationEvidence {
        sample,
        session: host::SessionEvidence {
            target: host::SessionIdentity {
                provider: "test".into(),
                session_id: 2,
                account: "test".into(),
                logon_id: 1,
                desktop: "test".into(),
                worker_pid: 42,
                worker_created: 1,
            },
            target_active: true,
            console_account: "test".into(),
            console_session_id: 1,
            console_active: true,
        },
        media: host::MediaBoundary {
            display_lease: 13,
            audio_lease: 11,
            display_bound: true,
            audio_bound: true,
        },
        input: host::InputBoundary {
            desktop_lease: 12,
            targets_worker: true,
            console_isolated: true,
            supported: true,
        },
        clipboard: host::ClipboardBoundary {
            clipboard_lease: 14,
            isolated: true,
        },
        device: host::DeviceBoundary {
            device_lease: 15,
            isolated: true,
        },
    }
}

async fn sync(s: &Setup, connection: &Connection, request: &Value) -> Reply {
    send(
        &s.f,
        true,
        connection,
        "POST",
        &format!("{PREFIX}{PATH}"),
        Some("application/json"),
        serde_json::to_vec(request).unwrap(),
    )
    .await
}

#[tokio::test]
async fn workspace_discovery_and_post_follow_the_same_live_tls_controller() {
    use host::{
        AccessPath::Lan, LockPolicy, Permissions, PresentationId, Workstation, catalog::Endpoint,
    };
    let s = Setup::with(VIEW_BIT);
    let mut policy =
        Workstation::start(evidence(1).verify().unwrap(), LockPolicy::DisconnectOnLock);
    let presentation = PresentationId::new();
    policy.grant(
        &s.client.uuid,
        Permissions {
            viewer: Some(presentation),
            control: true,
            ..Default::default()
        },
    );
    let attachment = policy
        .admit(&s.client.uuid, host::Role::Control, Lan, presentation)
        .unwrap();
    let live = Arc::new(std::sync::Mutex::new(policy));
    let endpoint = Endpoint::new(
        &s.host().directory,
        {
            let live = live.clone();
            move |device, path| {
                live.lock()
                    .ok()?
                    .workspace_permit(device, path, &Default::default())
            }
        },
        {
            let live = live.clone();
            move |device| {
                let mut work = live.lock().unwrap();
                if let Some(device) = device {
                    work.revoke(device);
                } else {
                    work.detach();
                }
                true
            }
        },
    );
    assert!(s.host().workspaces.set(endpoint).is_ok());
    // An attachment alone cannot override missing or withdrawn PC-owner permission.
    let caps = api(&s.f, &s.connection, "GET", "/capabilities").await;
    assert!(!caps.text().contains(feature::WORKSTATION_WORKSPACES));
    let clients = std::slice::from_ref(&s.client);
    let access = &s.host().work_access;
    let snapshot = access.snapshot(clients).unwrap();
    let grant = |revision, approval| host::access::Update::Grant {
        id: snapshot.devices[0].id.clone(),
        expected_revision: revision,
        grant: host::access::Grant {
            view: true,
            control: true,
            require_approval: approval,
            ..Default::default()
        },
    };
    access
        .update(clients, grant(snapshot.revision, false))
        .unwrap();
    let other = other_device(&s.f, VIEW_BIT, true);
    for (connection, expected) in [(&s.connection, true), (&other, false)] {
        let caps = api(&s.f, connection, "GET", "/capabilities").await;
        let capabilities: Capabilities = serde_json::from_slice(&caps.body).unwrap();
        assert_eq!(
            capabilities
                .features
                .iter()
                .any(|key| key == feature::WORKSTATION_WORKSPACES),
            expected
        );
    }
    let body = json!({"attachment": attachment.workspace_token(), "generation":attachment.generation,
        "request_id":3,"operation":{"op":"list"}});
    let reply = sync(&s, &s.connection, &body).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        reply.json(),
        json!({"generation":attachment.generation,"request_id":3,"revision":0,"entries":[]})
    );
    sync(&s, &other, &body)
        .await
        .assert_error(403, "permission_required");
    let mut wrong = body.clone();
    wrong["generation"] = json!(attachment.generation + 1);
    sync(&s, &s.connection, &wrong)
        .await
        .assert_error(ErrorCode::NotSessionOwner.status(), "not_session_owner");
    wrong["device"] = json!("claimed");
    sync(&s, &s.connection, &wrong)
        .await
        .assert_error(400, "invalid_request");
    let oversize = send(
        &s.f,
        true,
        &s.connection,
        "POST",
        &format!("{PREFIX}{PATH}"),
        Some("application/json"),
        vec![b' '; 16 * 1024 + 1],
    )
    .await;
    oversize.assert_error(413, "too_large");
    let mut remote = s.connection.clone();
    remote.peer = "203.0.113.1:1234".parse().unwrap();
    sync(&s, &remote, &body)
        .await
        .assert_error(403, "permission_required");
    access.update(clients, grant(1, true)).unwrap();
    sync(&s, &s.connection, &body)
        .await
        .assert_error(403, "permission_required");
    access
        .update(
            clients,
            host::access::Update::RevokeAll {
                expected_revision: 2,
            },
        )
        .unwrap();
    sync(&s, &s.connection, &body)
        .await
        .assert_error(403, "permission_required");
    access.update(clients, grant(3, false)).unwrap();
    assert!(
        s.host()
            .workspaces
            .get()
            .unwrap()
            .invalidate(Some(&s.client.uuid))
    );
    sync(&s, &s.connection, &body)
        .await
        .assert_error(403, "permission_required");
    let caps = api(&s.f, &s.connection, "GET", "/capabilities").await;
    assert!(!caps.text().contains(feature::WORKSTATION_WORKSPACES));
}
