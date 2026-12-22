//! Exercise the same JSON, durable host catalog, attachment policy and
//! client reducer used by paired sync. Only provider observations are fixtures.

use super::{Loopback, SCOPE, accept, client, host};
use client::catalog::{Error, RestoreMode};
use host::{
    AccessPath::Lan,
    catalog::{Approved, WorkspaceStore},
};
use nightjar_policy::http::{
    Evidence, HostCapabilities,
    native_api::{
        error::ErrorCode,
        workspace::{Application, Layout, Placement, Template, WindowState, Workspace},
        workstation_workspaces::{Operation, Request, Response},
    },
};
use std::cell::Cell;

pub(super) fn capabilities() -> HostCapabilities {
    HostCapabilities::from_evidence(Evidence {
        paired: true,
        native_api_version: 1,
        native_capabilities: true,
        view_permission: true,
        workstation_workspaces_offered: true,
        ..Default::default()
    })
}

fn approved() -> Approved {
    Approved::from([(1, [9].into()), (2, Default::default())])
}

fn definition() -> Workspace {
    Workspace {
        name: "Code and notes".into(),
        template: Template::Development,
        applications: vec![
            Application {
                id: 1,
                reopen: Some(9),
            },
            Application {
                id: 2,
                reopen: None,
            },
        ],
    }
}

fn placement() -> Layout {
    let mut layout = Layout::single_display(1920, 1080);
    layout.windows.push(Placement {
        app_id: 1,
        display_id: 1,
        x: 1200,
        y: 450,
        width: 720,
        height: 630,
        state: WindowState::Normal,
        z_order: 0,
    });
    layout
}

fn exchange(
    store: &WorkspaceStore,
    ws: &host::Workstation,
    device: &str,
    request: &Request,
) -> Result<Response, ErrorCode> {
    let incoming = serde_json::from_slice(&serde_json::to_vec(request).unwrap()).unwrap();
    let result = store.execute(&incoming, || ws.workspace_permit(device, Lan, &approved()))?;
    Ok(serde_json::from_slice(&serde_json::to_vec(&result).unwrap()).unwrap())
}

fn bind(ws: &mut Loopback) {
    let token = ws.attachment.workspace_token();
    ws.client
        .bind_workspaces(&capabilities(), ws.stamp, &token)
        .unwrap();
}

fn refresh(store: &WorkspaceStore, ws: &mut Loopback) {
    let catalog = ws.client.workspaces().unwrap();
    let request = catalog.list().unwrap();
    let reply = exchange(store, &ws.host, "device", &request).unwrap();
    catalog.receive(&request, reply).unwrap();
}

#[test]
fn shared_workspace_survives_reload_and_handoff_but_geometry_stays_private() {
    let root = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(root.path());
    let mut ws = Loopback::new();
    bind(&mut ws);
    refresh(&store, &mut ws);
    let catalog = ws.client.workspaces().unwrap();
    let create = catalog.save(None, definition(), Some(placement())).unwrap();
    let saved = exchange(&store, &ws.host, "device", &create).unwrap();
    let retry = catalog.retry().unwrap();
    assert_eq!(exchange(&store, &ws.host, "device", retry).unwrap(), saved);
    catalog.receive(&create, saved.clone()).unwrap();
    let id = saved.entries[0].id;
    assert_eq!(saved.revision, 1);
    assert_eq!(catalog.autosave(id, placement()).unwrap(), None);
    let smaller = Layout::single_display(800, 600);
    let plan = catalog
        .restore(id, &smaller.displays, &[1], RestoreMode::Resume)
        .unwrap();
    assert!(plan.reopen.is_empty());
    assert!(plan.screens.layout.validate(&definition()).is_ok());
    let explicit = catalog
        .restore(id, &smaller.displays, &[1], RestoreMode::Explicit)
        .unwrap();
    assert_eq!(
        explicit.reopen,
        [Application {
            id: 2,
            reopen: None
        }]
    );
    let pending = catalog
        .autosave(id, explicit.screens.layout)
        .unwrap()
        .unwrap();
    let presentation = ws.attachment.presentation;
    ws.host.grant(
        "device-b",
        host::Permissions {
            viewer: Some(presentation),
            control: true,
            ..Default::default()
        },
    );
    let handoff = ws
        .host
        .handoff_control(&ws.attachment, "device-b", Lan, presentation, |_| {
            ws.client
                .handoff(ws.stamp.generation, ws.stamp.selection_revision)
                .unwrap();
            true
        })
        .unwrap();
    assert!(ws.client.workspaces().is_err());
    assert_eq!(
        exchange(&store, &ws.host, "device", &pending),
        Err(ErrorCode::PermissionRequired)
    );
    assert_eq!(
        exchange(&store, &ws.host, "device-b", &pending),
        Err(ErrorCode::NotSessionOwner)
    );

    let mut other = client::WorkSession::new();
    other.negotiate(client::WorkOffer::Compatible);
    let attach = other.begin_attach(SCOPE).unwrap().request;
    let stamp = accept(&ws.host, &mut other, attach, &handoff.attachment);
    other
        .bind_workspaces(
            &capabilities(),
            stamp,
            &handoff.attachment.workspace_token(),
        )
        .unwrap();
    let reopened = WorkspaceStore::new(root.path());
    let second = other.workspaces().unwrap();
    let list = second.list().unwrap();
    let reply = exchange(&reopened, &ws.host, "device-b", &list).unwrap();
    assert_eq!(reply.entries[0].workspace, definition());
    assert_eq!(reply.entries[0].layout, None);
    second.receive(&list, reply).unwrap();
    let update = second.autosave(id, smaller).unwrap().unwrap();
    second
        .receive(
            &update,
            exchange(&reopened, &ws.host, "device-b", &update).unwrap(),
        )
        .unwrap();

    let handback = ws
        .host
        .handoff_control(&handoff.attachment, "device", Lan, presentation, |_| true)
        .unwrap();
    let attach = ws.client.begin_attach(SCOPE).unwrap().request;
    ws.attachment = handback.attachment;
    ws.stamp = accept(&ws.host, &mut ws.client, attach, &ws.attachment);
    bind(&mut ws);
    refresh(&reopened, &mut ws);
    let catalog = ws.client.workspaces().unwrap();
    assert_eq!(catalog.entries().unwrap()[0].layout, Some(placement()));
    let delete = catalog.delete(id).unwrap();
    let removed = exchange(&reopened, &ws.host, "device", &delete).unwrap();
    assert!(removed.entries.is_empty());
    assert_eq!(removed.revision, 3);
    catalog.receive(&delete, removed).unwrap();
    assert!(catalog.entries().unwrap().is_empty());
}

#[test]
fn conflicting_mutations_do_not_replay_or_overwrite_and_invalid_content_never_persists() {
    let root = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(root.path());
    let mut ws = Loopback::new();
    bind(&mut ws);
    refresh(&store, &mut ws);
    let catalog = ws.client.workspaces().unwrap();
    let request = catalog.save(None, definition(), Some(placement())).unwrap();
    let mut wrong = request.clone();
    if let Operation::Save { workspace, .. } = &mut wrong.operation {
        workspace.applications[0].reopen = Some(999);
    }
    assert_eq!(
        exchange(&store, &ws.host, "device", &wrong),
        Err(ErrorCode::PermissionRequired)
    );
    assert!(!root.path().join("workspaces").exists());
    let snapshot = exchange(&store, &ws.host, "device", &request).unwrap();
    assert_eq!(
        exchange(&store, &ws.host, "device", &wrong),
        Err(ErrorCode::RevisionConflict)
    );
    let mut old = request.clone();
    old.request_id += 1;
    assert_eq!(
        exchange(&store, &ws.host, "device", &old),
        Err(ErrorCode::RevisionConflict)
    );
    let mut corrupt = snapshot.clone();
    corrupt.entries.push(snapshot.entries[0].clone());
    assert_eq!(catalog.receive(&request, corrupt), Err(Error::Invalid));
    assert_eq!(catalog.entries(), Err(Error::RefreshRequired));
    assert!(catalog.retry().is_none());
    assert_eq!(
        ws.client
            .workspace_refused(&request, ErrorCode::RevisionConflict),
        Err(Error::Stale)
    );
    assert_eq!(
        ws.client.workspaces().unwrap().entries(),
        Err(Error::RefreshRequired)
    );
    refresh(&store, &mut ws);
    let state = std::fs::read_dir(root.path().join("workspaces"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let raw = std::fs::read_to_string(&state).unwrap();
    assert!(!raw.contains(&request.attachment));
    assert!(!raw.contains("\"device\""));
    assert!(!format!("{:?}", ws.client).contains("Code and notes"));
    std::fs::write(&state, b"broken").unwrap();
    let delete = ws.client.workspaces().unwrap().delete(1).unwrap();
    assert_eq!(
        exchange(&store, &ws.host, "device", &delete),
        Err(ErrorCode::Internal)
    );
    assert_eq!(std::fs::read(state).unwrap(), b"broken");
}

#[test]
fn retry_of_an_accepted_save_checks_current_reopen_approval() {
    let root = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(root.path());
    let mut ws = Loopback::new();
    bind(&mut ws);
    refresh(&store, &mut ws);
    let catalog = ws.client.workspaces().unwrap();
    let save = catalog.save(None, definition(), Some(placement())).unwrap();
    let lost = exchange(&store, &ws.host, "device", &save).unwrap();
    let mut allowed = approved();
    allowed.get_mut(&1).unwrap().clear();
    let reply = store.execute(catalog.retry().unwrap(), || {
        ws.host.workspace_permit("device", Lan, &allowed)
    });
    assert_eq!(reply, Err(ErrorCode::NotFound));
    ws.client
        .workspace_refused(&save, ErrorCode::NotFound)
        .unwrap();
    assert_eq!(
        ws.client.workspaces().unwrap().entries(),
        Err(Error::RefreshRequired)
    );
    refresh(&store, &mut ws);
    assert_eq!(
        ws.client.workspaces().unwrap().entries().unwrap(),
        lost.entries
    );
}

#[test]
fn access_loss_during_write_prevents_commit_and_disconnect_retires_the_cache() {
    let root = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(root.path());
    let mut ws = Loopback::new();
    assert!(
        ws.client
            .bind_workspaces(&HostCapabilities::UNKNOWN, ws.stamp, "anything")
            .is_err()
    );
    bind(&mut ws);
    refresh(&store, &mut ws);
    let save = ws
        .client
        .workspaces()
        .unwrap()
        .save(None, definition(), None)
        .unwrap();
    let revoked = Cell::new(false);
    let result = store.execute(&save, || {
        if revoked.replace(true) {
            ws.host.revoke("device");
        }
        ws.host.workspace_permit("device", Lan, &approved())
    });
    assert_eq!(result, Err(ErrorCode::PermissionRequired));
    assert!(!root.path().join("workspaces").exists());
    ws.client.disconnect();
    assert!(ws.client.workspaces().is_err());
}

#[test]
fn delayed_capabilities_cannot_resurrect_a_revoked_sync_or_reuse_request_ids() {
    for refusal in [false, true] {
        let mut ws = Loopback::new();
        bind(&mut ws);
        let sent = ws.client.workspaces().unwrap().list().unwrap();
        if refusal {
            ws.client
                .workspace_refused(&sent, ErrorCode::PermissionRequired)
                .unwrap();
        } else {
            assert_eq!(
                ws.client
                    .bind_workspaces(&HostCapabilities::UNKNOWN, ws.stamp, &sent.attachment),
                Err(Error::Unavailable)
            );
        }
        assert_eq!(
            ws.client
                .bind_workspaces(&capabilities(), ws.stamp, &sent.attachment),
            Err(Error::Unavailable)
        );
        assert!(ws.client.workspaces().is_err());
    }
}

#[test]
fn revocation_during_disk_flush_discards_the_stage_and_preserves_the_old_revision() {
    let root = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(root.path());
    let mut ws = Loopback::new();
    bind(&mut ws);
    refresh(&store, &mut ws);
    let catalog = ws.client.workspaces().unwrap();
    let save = catalog.save(None, definition(), None).unwrap();
    let reply = exchange(&store, &ws.host, "device", &save).unwrap();
    let id = reply.entries[0].id;
    catalog.receive(&save, reply).unwrap();
    let delete = catalog.delete(id).unwrap();
    let directory = root.path().join("workspaces");
    let saved = std::fs::read_dir(&directory)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let before = std::fs::read(&saved).unwrap();
    let denied = store.execute(&delete, || {
        if std::fs::read_dir(&directory).unwrap().count() > 1 {
            ws.host.revoke("device");
        }
        ws.host.workspace_permit("device", Lan, &approved())
    });
    assert_eq!(denied, Err(ErrorCode::PermissionRequired));
    assert_eq!(std::fs::read(&saved).unwrap(), before);
    assert_eq!(std::fs::read_dir(directory).unwrap().count(), 1);
}

#[test]
fn racing_saves_commit_once_and_app_withdrawal_hides_private_entries() {
    let root = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(root.path());
    let mut ws = Loopback::new();
    bind(&mut ws);
    refresh(&store, &mut ws);
    let first = ws
        .client
        .workspaces()
        .unwrap()
        .save(None, definition(), Some(placement()))
        .unwrap();
    let mut second = first.clone();
    second.request_id += 1;
    if let Operation::Save { workspace, .. } = &mut second.operation {
        workspace.name = "Concurrent edit".into();
    }
    let barrier = std::sync::Barrier::new(2);
    let submit = |request: &Request| {
        barrier.wait();
        exchange(&store, &ws.host, "device", request)
    };
    let answers = std::thread::scope(|scope| {
        let a = scope.spawn(|| submit(&first));
        let b = submit(&second);
        [a.join().unwrap(), b]
    });
    let successful = answers
        .iter()
        .filter_map(|r| r.as_ref().ok())
        .collect::<Vec<_>>();
    assert_eq!(successful.len(), 1);
    let saved = successful[0];
    assert_eq!(saved.revision, 1);
    assert_eq!(saved.entries.len(), 1);
    assert!(answers.contains(&Err(ErrorCode::RevisionConflict)));

    let mut next = first;
    next.operation = Operation::List {};
    next.request_id += 2;
    let mut narrowed = approved();
    narrowed.get_mut(&1).unwrap().remove(&9);
    let visible = store
        .execute(&next, || ws.host.workspace_permit("device", Lan, &narrowed))
        .unwrap();
    assert!(visible.entries.is_empty());
    assert_eq!(visible.revision, 1);
    next.operation = Operation::Delete {
        expected_revision: 1,
        id: saved.entries[0].id,
    };
    next.request_id += 1;
    assert_eq!(
        store.execute(&next, || ws.host.workspace_permit("device", Lan, &narrowed)),
        Err(ErrorCode::NotFound)
    );
    next.operation = Operation::List {};
    next.request_id += 1;
    let restored = exchange(&store, &ws.host, "device", &next).unwrap();
    assert_eq!(restored.entries, saved.entries);
}

#[test]
fn catalog_binds_layout_to_certificate_and_refuses_a_regrant_during_publication() {
    use butterpollo_crypto::crypto::Identity;
    use butterpollo_session::{native::VIEW, state::Client};
    use host::{
        access::{AccessStore, Grant, Update},
        catalog::Endpoint,
    };
    use std::sync::{Arc, Mutex};

    let root = tempfile::tempdir().unwrap();
    let access = AccessStore::new(root.path());
    let device = Client {
        uuid: "device".into(),
        name: "Tablet".into(),
        enabled: true,
        perm: VIEW,
        cert: Identity::generate().unwrap().certificate,
        extra: Default::default(),
    };
    let grant = |client: &Client| {
        let clients = std::slice::from_ref(client);
        let old = access.snapshot(clients).unwrap();
        access
            .update(
                clients,
                Update::Grant {
                    expected_revision: old.revision,
                    id: old.devices[0].id.clone(),
                    grant: Grant {
                        control: true,
                        ..Grant::view_only()
                    },
                },
            )
            .unwrap();
    };
    let mut ws = Loopback::new();
    bind(&mut ws);
    let work = Arc::new(Mutex::new(ws.host));
    let live = work.clone();
    let endpoint = Endpoint::new(
        root.path(),
        move |device, path| {
            live.lock()
                .ok()?
                .workspace_permit(device, path, &approved())
        },
        move |device| {
            let mut guard = work.lock().unwrap();
            if let Some(device) = device {
                guard.revoke(device);
            } else {
                guard.detach();
            }
            true
        },
    );
    let authorize = || access.control_evidence(std::slice::from_ref(&device), &device, Lan);
    let catalog = ws.client.workspaces().unwrap();
    let list = catalog.list().unwrap();
    assert_eq!(
        endpoint.sync(&list, authorize),
        Err(ErrorCode::PermissionRequired)
    );
    grant(&device);
    assert!(
        access
            .control_evidence(
                std::slice::from_ref(&device),
                &device,
                host::AccessPath::Wan
            )
            .is_none()
    );
    let reply = endpoint.sync(&list, authorize).unwrap();
    catalog.receive(&list, reply).unwrap();
    let save = catalog.save(None, definition(), Some(placement())).unwrap();
    let calls = Cell::new(0);
    let failed = endpoint.sync(&save, || {
        calls.set(calls.get() + 1);
        if calls.get() == 3 {
            access
                .update(
                    std::slice::from_ref(&device),
                    Update::RevokeAll {
                        expected_revision: 1,
                    },
                )
                .unwrap();
            grant(&device);
        }
        authorize()
    });
    assert_eq!(failed, Err(ErrorCode::PermissionRequired));
    assert_eq!(
        std::fs::read_dir(root.path().join("workspaces"))
            .unwrap()
            .count(),
        0
    );
    let saved = endpoint.sync(&save, authorize).unwrap();
    assert_eq!(saved.entries[0].layout, Some(placement()));
    catalog.receive(&save, saved).unwrap();
    // Even if an outer fixture preserves a UUID and live token when replacing
    // a certificate, the new pairing must never inherit the old layout.
    let other = Client {
        cert: Identity::generate().unwrap().certificate,
        ..device.clone()
    };
    grant(&other);
    let list = catalog.list().unwrap();
    assert!(endpoint.sync(&list, authorize).is_err());
    let reply = endpoint
        .sync(&list, || {
            access.control_evidence(std::slice::from_ref(&other), &other, Lan)
        })
        .unwrap();
    assert_eq!(reply.entries[0].workspace, definition());
    assert_eq!(reply.entries[0].layout, None);
    let id = reply.entries[0].id;
    catalog.receive(&list, reply).unwrap();
    // Churn past the layout cap. Each fresh pairing sees a blank layout
    // until it explicitly saves, and old bindings cannot fill all slots.
    let mut current = other;
    for _ in 0..34 {
        host::access::renew_binding(&mut current);
        grant(&current);
        let authorize = || access.control_evidence(std::slice::from_ref(&current), &current, Lan);
        let refresh = catalog.list().unwrap();
        let reply = endpoint.sync(&refresh, authorize).unwrap();
        assert_eq!(reply.entries[0].layout, None);
        catalog.receive(&refresh, reply).unwrap();
        let save = catalog
            .save(Some(id), definition(), Some(placement()))
            .unwrap();
        let reply = endpoint.sync(&save, authorize).unwrap();
        assert_eq!(reply.entries[0].layout, Some(placement()));
        catalog.receive(&save, reply).unwrap();
    }
}

#[path = "catalog/panel.rs"]
mod panel;
