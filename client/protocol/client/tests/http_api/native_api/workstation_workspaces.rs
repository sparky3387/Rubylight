//! Paired Work controller workspace sync against the mock host of `http_api/native_api.rs`: the typed
//! POST path, body, structured errors and no fallback on refusal.

use super::*;
use nightjar_core::http::native_api::workstation_workspaces::{
    MAX_REQUEST_BYTES, Operation, Request, Response,
};

fn list_request(request_id: u64) -> Request {
    Request {
        attachment: "opaque-private-attachment".into(),
        generation: 2,
        request_id,
        operation: Operation::List {},
    }
}

#[test]
fn workstation_workspaces_posts_the_typed_request_and_preserves_refusals() {
    let host = serve(|method, path, body| {
        assert_eq!(method, "POST");
        assert_eq!(path, "/api/native/v1/workstation/workspaces");
        let request: Request = serde_json::from_slice(body).unwrap();
        match request.request_id {
            3 => (200, fixture("workstation_workspaces")),
            _ => (
                409,
                error_body(ErrorCode::RevisionConflict, "The attachment is stale."),
            ),
        }
    });
    let client = paired_client(&host);

    let request = list_request(3);
    let expected: Response = serde_json::from_str(&fixture("workstation_workspaces")).unwrap();
    assert_eq!(client.workstation_workspaces(&request).unwrap(), expected);

    // A stale attachment/generation refusal is returned as a structured API error, without a
    // retry, fallback or cached answer.
    let stale = list_request(4);
    match client.workstation_workspaces(&stale) {
        Err(Error::Api { status: 409, error }) => {
            assert_eq!(error.code, ErrorCode::RevisionConflict);
            assert_eq!(error.message, "The attachment is stale.");
        }
        other => panic!("{other:?}"),
    }

    let seen = host.seen.lock().unwrap();
    assert_eq!(
        seen.iter()
            .map(|s| format!("{} {}", s.method, s.path))
            .collect::<Vec<_>>(),
        [
            "POST /api/native/v1/workstation/workspaces",
            "POST /api/native/v1/workstation/workspaces"
        ]
    );
    assert_eq!(seen.len(), 2, "one attempt per call");
    for request in seen.iter() {
        assert_eq!(
            request.client_certificate.as_deref(),
            Some(client_identity().certificate_der())
        );
        assert!(request.query.contains("uniqueid="));
        assert_eq!(request.content_type.as_deref(), Some("application/json"));
        assert!(!request.query.contains("opaque-private-attachment"));
    }
    assert_eq!(
        serde_json::from_slice::<Value>(&seen[0].body).unwrap(),
        serde_json::json!({
            "attachment": "opaque-private-attachment",
            "generation": 2,
            "request_id": 3,
            "operation": { "op": "list" }
        })
    );
}

#[test]
fn workstation_workspaces_fails_closed_when_over_limit_unpaired_or_offline() {
    let host = serve(|_, _, _| (200, fixture("workstation_workspaces")));
    let client = paired_client(&host);
    let over = Request {
        attachment: "x".repeat(MAX_REQUEST_BYTES),
        generation: 1,
        request_id: 1,
        operation: Operation::List {},
    };
    assert!(matches!(
        client.workstation_workspaces(&over),
        Err(Error::InvalidArgument(_))
    ));
    assert!(host.seen.lock().unwrap().is_empty(), "nothing was sent");

    let unpaired = HostClient::new("127.0.0.1", 1, client_identity())
        .unwrap()
        .with_https_port(host.port);
    assert!(matches!(
        unpaired.workstation_workspaces(&list_request(1)),
        Err(Error::NotPaired)
    ));
    assert!(host.seen.lock().unwrap().is_empty());

    // A paired client pointing at a closed listener: offline is an error, never a fallback.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_port = closed.local_addr().unwrap().port();
    drop(closed);
    let offline = HostClient::new("127.0.0.1", 1, client_identity())
        .unwrap()
        .with_https_port(closed_port)
        .with_server_certificate_pem(host_identity().certificate_pem())
        .unwrap()
        .workstation_workspaces(&list_request(1))
        .unwrap_err();
    assert!(matches!(offline, Error::Io(_)), "{offline:?}");
}

use nightjar_core::workspaces::WorkspaceConnection;
use nightjar_policy::{
    http::{Evidence, HostCapabilities},
    workstation::{
        AttachmentResponse, AttachmentResult, FrameStamp, PresentationId, Role, Scope, WorkOffer,
        panel::{Action, Intent, Scene, State, WorkspaceUi},
        windows::{
            Incarnation, Rect, Surface, SurfaceFrame, SurfaceKey, SurfaceKind, SurfaceSnapshot,
            WindowController, WindowId,
        },
    },
};
use std::sync::mpsc;

fn controller() -> (Arc<Mutex<WindowController>>, FrameStamp, HostCapabilities) {
    let mut controller = WindowController::new();
    controller.negotiate(WorkOffer::Compatible);
    let scope = Scope {
        presentation: PresentationId::new(1),
        role: Role::Control,
    };
    let begin = controller.begin_attach(scope).unwrap().request;
    controller
        .receive_attachment(AttachmentResponse {
            request: begin.request,
            selection_revision: begin.selection_revision,
            result: AttachmentResult::Affirmative {
                generation: 2,
                isolation_verified: true,
                scope,
            },
        })
        .unwrap();
    let stamp = FrameStamp {
        generation: 2,
        selection_revision: begin.selection_revision,
        presentation: scope.presentation,
    };
    let key = SurfaceKey::new(WindowId::new(1), Incarnation::new(1));
    let surface = Surface {
        key,
        kind: SurfaceKind::Monitor,
        parent: None,
        modal: false,
        bounds: Rect {
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
        },
        scale_pct: 100,
    };
    controller
        .apply_snapshot(SurfaceSnapshot {
            stamp,
            revision: 1,
            surfaces: vec![surface],
            focused: Some(key),
        })
        .unwrap();
    controller
        .accept_surface_frame(SurfaceFrame {
            stamp,
            snapshot_revision: 1,
            surface: key,
            revision: 1,
        })
        .unwrap();
    let caps = HostCapabilities::from_evidence(Evidence {
        paired: true,
        native_api_version: 1,
        native_capabilities: true,
        view_permission: true,
        workstation_workspaces_offered: true,
        ..Default::default()
    });
    (Arc::new(Mutex::new(controller)), stamp, caps)
}

fn offered() -> String {
    let mut caps: serde_json::Value = serde_json::from_str(&fixture("capabilities")).unwrap();
    caps["features"]
        .as_array_mut()
        .unwrap()
        .push("workstation.workspaces.v1".into());
    caps.to_string()
}

#[test]
fn a_delayed_preflight_does_not_hold_the_controller_or_send_after_disconnect() {
    let (here, reached) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let host = serve(move |method, path, _| {
        assert_eq!((method, path), ("GET", "/api/native/v1/capabilities"));
        here.send(()).unwrap();
        wait.recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        (200, offered())
    });
    let (controller, stamp, caps) = controller();
    let (tx, rx) = mpsc::channel();
    let connection = WorkspaceConnection::bind(
        &controller,
        stamp,
        &caps,
        "private",
        paired_client(&host),
        move || {
            let _ = tx.send(());
        },
    )
    .unwrap();
    connection.open().unwrap();
    let timeout = std::time::Duration::from_secs(5);
    reached.recv_timeout(timeout).unwrap();
    assert_eq!(connection.view().unwrap().state, State::Loading);
    controller
        .try_lock()
        .expect("preflight must not block input")
        .disconnect();
    release.send(()).unwrap();
    for _ in 0..2 {
        rx.recv_timeout(timeout).unwrap();
    }
    assert!(connection.view().is_none() && connection.open().is_err());
    assert_eq!(host.seen.lock().unwrap().len(), 1);
}

#[test]
fn manager_rechecks_the_paired_listing_before_each_call_and_removes_private_rows_on_loss() {
    let sent = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let posted = sent.clone();
    let host = serve(move |method, path, body| match (method, path) {
        ("GET", "/api/native/v1/capabilities") => {
            if posted.load(std::sync::atomic::Ordering::SeqCst) {
                (200, fixture("capabilities"))
            } else {
                (200, offered())
            }
        }
        ("POST", "/api/native/v1/workstation/workspaces") => {
            assert!(!posted.swap(true, std::sync::atomic::Ordering::SeqCst));
            assert_eq!(
                serde_json::from_slice::<Request>(body).unwrap(),
                list_request(1)
            );
            let mut reply: serde_json::Value =
                serde_json::from_str(&fixture("workstation_workspaces")).unwrap();
            reply["request_id"] = 1.into();
            reply["revision"] = 1.into();
            reply["entries"] = serde_json::json!([{"id":1,"workspace":{"name":"Desk","template":"office","applications":[]},"layout":null}]);
            (200, reply.to_string())
        }
        _ => panic!("unexpected request"),
    });
    let (controller, stamp, caps) = controller();
    let (tx, rx) = mpsc::channel();
    let connection = WorkspaceConnection::bind(
        &controller,
        stamp,
        &caps,
        "opaque-private-attachment",
        paired_client(&host),
        move || {
            let _ = tx.send(());
        },
    )
    .unwrap();
    let done = || {
        for _ in 0..2 {
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        }
    };
    connection.open().unwrap();
    done();
    let view = connection.view().unwrap();
    assert_eq!(view.state, State::Ready);
    assert!(!view.entries.is_empty());
    let action = Action {
        version: view.version,
        action: Intent::Refresh {},
    };
    connection.submit(action.clone()).unwrap();
    done();
    assert!(connection.view().is_none());
    assert!(connection.submit(action).is_err());
    let seen = host.seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert!(
        seen.iter()
            .all(|request| request.client_certificate.as_deref()
                == Some(client_identity().certificate_der()))
    );
}

#[test]
fn replacing_a_controller_with_matching_frame_ids_retires_its_workspace_transport() {
    let host = serve(|_, _, _| panic!("stale connection sent a request"));
    let (shared, stamp, caps) = controller();
    let bind = |token| {
        WorkspaceConnection::bind(&shared, stamp, &caps, token, paired_client(&host), || {})
    };
    let old = bind("first").unwrap();
    let view = old.view().unwrap();
    assert!(bind("first").is_err());
    let (replacement, matching_stamp, _) = controller();
    assert_eq!(stamp, matching_stamp);
    *shared.lock().unwrap() = Arc::into_inner(replacement).unwrap().into_inner().unwrap();
    let current = bind("second").unwrap();
    assert!(old.view().is_none());
    assert!(old.open().is_err());
    assert!(old.update_scene(1, None).is_err());
    assert!(
        old.submit(Action {
            version: view.version,
            action: Intent::Refresh {}
        })
        .is_err()
    );
    assert_eq!(current.view().unwrap().state, State::Loading);
    assert!(current.update_scene(2, None).is_err());
    current.update_scene(1, None).unwrap();
    assert!(current.update_scene(1, None).is_err());
    assert!(host.seen.lock().unwrap().is_empty());
}

#[test]
fn explicit_restore_rechecks_the_host_list_without_transmitting_a_launch_request() {
    use nightjar_policy::{http::native_api::workspace::Layout, workstation::panel::Scene};
    let host = serve(|method, path, body| match (method, path) {
        ("GET", "/api/native/v1/capabilities") => (200, offered()),
        ("POST", "/api/native/v1/workstation/workspaces") => {
            let request: Request = serde_json::from_slice(body).unwrap();
            assert_eq!(request, list_request(request.request_id));
            let mut reply = serde_json::json!({
                "generation": 2, "request_id": request.request_id,
                "revision": 5, "entries": []
            });
            if request.request_id <= 2 {
                reply["entries"] = serde_json::json!([{
                    "id": 5,
                    "workspace": {
                        "name": "Office", "template": "office",
                        "applications": [{"id": 2, "reopen": 9}]
                    },
                    "layout": null
                }]);
            }
            (200, reply.to_string())
        }
        _ => panic!("unexpected operation"),
    });
    let (controller, stamp, caps) = controller();
    let (tx, rx) = mpsc::channel();
    let connection = WorkspaceConnection::bind(
        &controller,
        stamp,
        &caps,
        "opaque-private-attachment",
        paired_client(&host),
        move || {
            let _ = tx.send(());
        },
    )
    .unwrap();
    connection
        .update_scene(
            1,
            Some(Scene {
                applications: vec![],
                layout: Layout::single_display(1280, 720),
            }),
        )
        .unwrap();
    let wait = || rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    wait();
    connection.open().unwrap();
    wait();
    wait();
    for authorized in [true, false] {
        let view = connection.view().unwrap();
        assert!(view.can_restore);
        connection
            .submit(Action {
                version: view.version,
                action: Intent::Restore {
                    key: view.entries[0].key.clone(),
                },
            })
            .unwrap();
        wait();
        wait();
        let plan = connection.take_restore().unwrap();
        assert_eq!(plan.is_some(), authorized);
        if let Some(plan) = plan {
            assert_eq!((plan.id, plan.revision), (5, 5));
            assert_eq!(plan.reopen[0].reopen, Some(9));
        } else {
            assert_eq!(connection.view().unwrap().state, State::Conflict);
        }
        assert!(connection.take_restore().unwrap().is_none());
    }
    assert_eq!(host.seen.lock().unwrap().len(), 6);
}

fn publish_layout(
    connection: &WorkspaceConnection,
    controller: &Mutex<WindowController>,
    stamp: FrameStamp,
    revision: u64,
    width: u32,
) {
    let scene = present_layout(&mut controller.lock().unwrap(), stamp, revision, width);
    connection.update_scene(revision, Some(scene)).unwrap();
}

fn present_layout(w: &mut WindowController, stamp: FrameStamp, revision: u64, width: u32) -> Scene {
    use nightjar_policy::http::native_api::workspace::Layout;
    if revision > 1 {
        let mut next = w.snapshot().unwrap().clone();
        next.revision = revision;
        next.surfaces[0].bounds.width = width;
        let key = next.surfaces[0].key;
        w.apply_snapshot(next).unwrap();
        w.accept_surface_frame(SurfaceFrame {
            stamp,
            snapshot_revision: revision,
            surface: key,
            revision,
        })
        .unwrap();
    }
    Scene {
        applications: vec![],
        layout: Layout::single_display(width, 720),
    }
}

fn enable_layout_saving(
    host: &MockHost,
    controller: &Arc<Mutex<WindowController>>,
    stamp: FrameStamp,
    caps: &HostCapabilities,
    on_wake: impl Fn() + Send + Sync + 'static,
) -> (WorkspaceConnection, mpsc::Receiver<()>) {
    let (wake, ready) = mpsc::channel();
    let connection = WorkspaceConnection::bind(
        controller,
        stamp,
        caps,
        "opaque-private-attachment",
        paired_client(host),
        move || {
            on_wake();
            let _ = wake.send(());
        },
    )
    .unwrap();
    publish_layout(&connection, controller, stamp, 1, 1280);
    connection.open().unwrap();
    for _ in 0..3 {
        ready
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
    }
    let view = connection.view().unwrap();
    let selected = &view.entries[0];
    assert!(!selected.autosave);
    connection
        .submit(Action {
            version: view.version,
            action: Intent::Autosave {
                key: selected.key.clone(),
                enabled: true,
            },
        })
        .unwrap();
    assert!(connection.view().unwrap().entries[0].autosave);
    assert_eq!(host.seen.lock().unwrap().len(), 2);
    (connection, ready)
}

fn layout_response(request: &Request, revision: u64, layout: serde_json::Value) -> (u16, String) {
    (200,serde_json::json!({
        "generation":2,"request_id":request.request_id,"revision":revision,
        "entries":[{"id":1,"workspace":{"name":"Office","template":"office","applications":[]},"layout":layout}]
    }).to_string())
}

#[test]
fn autosave_posts_only_settled_layout_and_follows_up_on_newer_scene_during_write() {
    use std::time::Duration;
    let (sent, writes) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let timeout = Duration::from_secs(6);
    let host = serve(move |method, path, body| match (method, path) {
        ("GET", "/api/native/v1/capabilities") => (200, offered()),
        ("POST", "/api/native/v1/workstation/workspaces") => {
            let request: Request = serde_json::from_slice(body).unwrap();
            if request == list_request(1) {
                return layout_response(&request, 1, serde_json::Value::Null);
            }
            assert_eq!(request.attachment, "opaque-private-attachment");
            assert_eq!(request.generation, 2);
            let Operation::Save {
                expected_revision,
                id: Some(1),
                workspace,
                layout: Some(layout),
            } = &request.operation
            else {
                panic!("unexpected mutation")
            };
            assert_eq!(workspace.name, "Office");
            assert_eq!(request.request_id, expected_revision + 1);
            sent.send((*expected_revision, layout.displays[0].width))
                .unwrap();
            if *expected_revision == 1 {
                wait.recv_timeout(timeout).unwrap();
            }
            layout_response(
                &request,
                expected_revision + 1,
                serde_json::to_value(layout).unwrap(),
            )
        }
        _ => panic!("unexpected request"),
    });
    let (controller, stamp, caps) = controller();
    let (connection, ready) = enable_layout_saving(&host, &controller, stamp, &caps, || {});
    for (revision, width) in [(2, 1290), (3, 1340), (4, 1600)] {
        publish_layout(&connection, &controller, stamp, revision, width);
    }
    assert_eq!(writes.recv_timeout(timeout).unwrap(), (1, 1600));
    // The host is still processing the first save. Changing geometry must
    // neither block the caller nor queue a second edit with the old revision.
    publish_layout(&connection, &controller, stamp, 5, 1700);
    publish_layout(&connection, &controller, stamp, 6, 1800);
    release.send(()).unwrap();
    assert_eq!(writes.recv_timeout(timeout).unwrap(), (2, 1800));
    while connection.view().unwrap().state != State::Ready {
        ready.recv_timeout(timeout).unwrap();
    }
    let view = connection.view().unwrap();
    assert!(view.entries[0].autosave);
    connection
        .submit(Action {
            version: view.version,
            action: Intent::Autosave {
                key: "1".into(),
                enabled: false,
            },
        })
        .unwrap();
    publish_layout(&connection, &controller, stamp, 7, 1900);
    assert!(
        controller
            .lock()
            .unwrap()
            .session()
            .workspace_autosave_ticket()
            .is_none()
    );
    let seen = host.seen.lock().unwrap();
    assert_eq!(seen.len(), 6);
    assert!(
        seen.iter()
            .all(|r| r.client_certificate.as_deref() == Some(client_identity().certificate_der()))
    );
}

#[test]
fn a_synchronous_resize_before_post_discards_the_unsent_request_and_rechecks_the_new_layout() {
    let (send, posted) = mpsc::channel();
    let host = serve(move |method, path, body| match (method, path) {
        ("GET", "/api/native/v1/capabilities") => (200, offered()),
        ("POST", "/api/native/v1/workstation/workspaces") => {
            let request: Request = serde_json::from_slice(body).unwrap();
            if request == list_request(1) {
                return layout_response(&request, 1, serde_json::Value::Null);
            }
            let Operation::Save {
                layout: Some(layout),
                expected_revision,
                ..
            } = &request.operation
            else {
                panic!("unexpected mutation")
            };
            send.send((
                request.request_id,
                *expected_revision,
                layout.displays[0].width,
            ))
            .unwrap();
            layout_response(&request, 2, serde_json::to_value(layout).unwrap())
        }
        _ => panic!("unexpected request"),
    });
    let (controller, stamp, caps) = controller();
    let ui = controller.clone();
    let (connection, ready) = enable_layout_saving(&host, &controller, stamp, &caps, move || {
        let mut w = ui.lock().unwrap();
        if w.session()
            .workspace_view()
            .is_some_and(|view| view.state == State::Saving)
            && w.snapshot().unwrap().revision == 2
        {
            let scene = present_layout(&mut w, stamp, 3, 1920);
            w.workspace_controls()
                .update_scene(stamp, 3, Some(scene))
                .unwrap();
        }
    });
    publish_layout(&connection, &controller, stamp, 2, 1600);
    let timeout = std::time::Duration::from_secs(6);
    assert_eq!(posted.recv_timeout(timeout).unwrap(), (3, 1, 1920));
    while connection.view().unwrap().state != State::Ready {
        ready.recv_timeout(timeout).unwrap();
    }
    assert!(connection.view().unwrap().entries[0].autosave);
    // One listing, two preflights, and only the newer POST.
    assert_eq!(host.seen.lock().unwrap().len(), 5);
}

#[test]
fn stopping_autosave_while_the_paired_preflight_is_in_flight_skips_the_post() {
    let (seen, reached) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let timeout = std::time::Duration::from_secs(6);
    let listed = std::cell::Cell::new(false);
    let host = serve(move |method, path, body| match (method, path) {
        ("GET", "/api/native/v1/capabilities") => {
            if listed.get() {
                seen.send(()).unwrap();
                wait.recv_timeout(timeout).unwrap();
            }
            (200, offered())
        }
        ("POST", "/api/native/v1/workstation/workspaces") => {
            let request: Request = serde_json::from_slice(body).unwrap();
            assert_eq!(request, list_request(1));
            listed.set(true);
            layout_response(&request, 1, serde_json::Value::Null)
        }
        _ => panic!("unexpected request"),
    });
    let (controller, stamp, caps) = controller();
    let (connection, ready) = enable_layout_saving(&host, &controller, stamp, &caps, || {});
    publish_layout(&connection, &controller, stamp, 2, 1600);
    reached.recv_timeout(timeout).unwrap();
    let view = connection.view().unwrap();
    connection
        .submit(Action {
            version: view.version,
            action: Intent::Autosave {
                key: "1".into(),
                enabled: false,
            },
        })
        .unwrap();
    // Drain UI changes made synchronously above. The next wake comes from
    // the completed preflight, so this also checks for a late automatic POST.
    while ready.try_recv().is_ok() {}
    resume.send(()).unwrap();
    ready.recv_timeout(timeout).unwrap();
    assert!(
        controller
            .lock()
            .unwrap()
            .session()
            .workspace_autosave_ticket()
            .is_none()
    );
    assert!(!connection.view().unwrap().entries[0].autosave);
    assert_eq!(host.seen.lock().unwrap().len(), 3);
}
