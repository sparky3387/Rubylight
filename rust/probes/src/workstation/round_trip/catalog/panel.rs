//! Exercise the Nightjar workspace panel against the real host journal. The
//! wire round trip is in memory, and the isolated worker's scene is simulated.
use super::{
    Error, Loopback, Operation, Template, WorkspaceStore, bind, client, definition, exchange,
    placement,
};
use client::panel::{Action, Attempt, Effect, Intent, Scene, State};
use nightjar_policy::http::{
    self,
    native_api::error::{ApiError, ErrorCode},
};

fn send(effect: Effect) -> Attempt {
    let Effect::Send(attempt) = effect else {
        panic!("expected a workspace operation")
    };
    attempt
}

fn scene() -> Scene {
    Scene {
        applications: definition().applications,
        layout: placement(),
    }
}

fn click(ws: &mut Loopback, intent: Intent) -> Effect {
    let view = ws.client.workspace_view().unwrap();
    let action = Action {
        version: view.version,
        action: intent,
    };
    // Android consumes this same projection and sends a strict action.
    let action = serde_json::from_slice(&serde_json::to_vec(&action).unwrap()).unwrap();
    ws.client.workspace_action(action).unwrap()
}

fn run(store: &WorkspaceStore, ws: &mut Loopback, attempt: Attempt) {
    let request = ws.client.workspace_request(&attempt).unwrap();
    let response = exchange(store, &ws.host, "device", request).unwrap();
    ws.client
        .finish_workspace_request(attempt, Ok(response))
        .unwrap();
}

fn open(store: &WorkspaceStore) -> Loopback {
    let mut ws = Loopback::new();
    bind(&mut ws);
    assert!(ws.client.workspace_view().is_none());
    assert!(ws.client.open_workspace_panel().is_err());
    ws.client.accept_frame(ws.stamp).unwrap();
    let list = send(ws.client.open_workspace_panel().unwrap());
    assert!(matches!(
        ws.client.open_workspace_panel(),
        Ok(Effect::Unchanged)
    ));
    assert_eq!(ws.client.workspace_view().unwrap().state, State::Loading);
    run(store, &mut ws, list);
    let view = ws.client.workspace_view().unwrap();
    assert_eq!(view.state, State::Ready);
    assert!(!view.can_save && !view.can_update && !view.can_restore);
    ws.client
        .update_workspace_scene(ws.stamp, 1, Some(scene()))
        .unwrap();
    ws
}

fn save() -> Intent {
    Intent::Save {
        name: "Desk".into(),
        template: Template::Office,
    }
}

#[test]
fn save_rename_replace_restore_and_delete_are_scoped_to_the_current_view() {
    let temp = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(temp.path());
    let mut ws = open(&store);
    let create = send(click(&mut ws, save()));
    assert_eq!(ws.client.workspace_view().unwrap().state, State::Saving);
    run(&store, &mut ws, create);
    let view = ws.client.workspace_view().unwrap();
    let json = serde_json::to_string(&view).unwrap();
    for secret in [
        "attachment",
        "generation",
        "reopen",
        "app_id",
        "display_id",
        &ws.attachment.workspace_token(),
    ] {
        assert!(!json.contains(secret));
    }
    assert!(view.can_update && view.can_restore && view.entries.len() == 1);
    let item = &view.entries[0];
    assert_eq!(
        (item.name.as_str(), item.apps, item.displays, item.template),
        ("Desk", 2, 1, Template::Office)
    );
    let key = item.key.clone();
    let rename = send(click(
        &mut ws,
        Intent::Rename {
            key: key.clone(),
            name: "Writing".into(),
        },
    ));
    assert!(matches!(
        rename.request().operation,
        Operation::Save { layout: None, .. }
    ));
    run(&store, &mut ws, rename);
    let delete = Intent::Delete { key: key.clone() };
    assert!(matches!(
        ws.client.workspace_action(Action {
            version: view.version,
            action: delete.clone()
        }),
        Err(Error::Stale)
    ));
    assert!(matches!(
        click(&mut ws, Intent::Update { key: key.clone() }),
        Effect::Unchanged
    ));
    let mut changed = scene();
    changed.layout.windows[0].x = 0;
    changed.applications.pop();
    ws.client
        .update_workspace_scene(ws.stamp, 2, Some(changed.clone()))
        .unwrap();
    let update = send(click(&mut ws, Intent::Update { key: key.clone() }));
    run(&store, &mut ws, update);
    let check = send(click(&mut ws, Intent::Restore { key: key.clone() }));
    assert!(matches!(check.request().operation, Operation::List {}));
    assert!(ws.client.take_workspace_restore().unwrap().is_none());
    run(&store, &mut ws, check);
    let restore = ws.client.take_workspace_restore().unwrap().unwrap();
    assert_eq!((restore.id, restore.revision), (1, 3));
    assert!(ws.client.take_workspace_restore().unwrap().is_none());
    assert_eq!(restore.reopen, definition().applications[1..]);
    assert_eq!(restore.screens.layout.windows[0].x, 0);
    let check = send(click(&mut ws, Intent::Restore { key }));
    ws.client
        .update_workspace_scene(ws.stamp, 3, Some(scene()))
        .unwrap();
    run(&store, &mut ws, check);
    assert!(ws.client.take_workspace_restore().unwrap().is_none());
    let delete = send(click(&mut ws, delete));
    run(&store, &mut ws, delete);
    assert!(ws.client.workspace_view().unwrap().entries.is_empty());
    assert!(
        open(&WorkspaceStore::new(temp.path()))
            .client
            .workspace_view()
            .unwrap()
            .entries
            .is_empty()
    );
}

#[test]
fn lost_save_reply_retries_the_exact_request_and_never_automatically_replays_a_conflict() {
    let temp = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(temp.path());
    let mut ws = open(&store);
    let create = send(click(&mut ws, save()));
    let body = create.request().clone();
    let _committed = exchange(&store, &ws.host, "device", &body).unwrap();
    ws.client
        .finish_workspace_request(
            create,
            Err(http::Error::Io(std::io::ErrorKind::TimedOut.into())),
        )
        .unwrap();
    assert_eq!(ws.client.workspace_view().unwrap().state, State::Retry);
    let retry = send(click(&mut ws, Intent::Retry {}));
    assert_eq!(retry.request(), &body);
    run(&store, &mut ws, retry);
    assert_eq!(ws.client.workspace_view().unwrap().entries.len(), 1);
    let edit = send(click(&mut ws, save()));
    ws.client
        .finish_workspace_request(
            edit,
            Err(http::Error::Api {
                status: 409,
                error: Box::new(ApiError::new(ErrorCode::RevisionConflict, "changed")),
            }),
        )
        .unwrap();
    let view = ws.client.workspace_view().unwrap();
    assert_eq!(view.state, State::Conflict);
    assert!(view.entries.is_empty() && !view.can_save);
    assert!(
        ws.client
            .workspace_action(Action {
                version: view.version,
                action: Intent::Retry {}
            })
            .is_err()
    );
    let refresh = send(click(&mut ws, Intent::Refresh {}));
    assert!(matches!(refresh.request().operation, Operation::List {}));
    run(&store, &mut ws, refresh);
    assert_eq!(ws.client.workspace_view().unwrap().entries.len(), 1);
}

#[test]
fn invalid_scene_retires_confirmations_and_no_request_can_outlive_its_owner() {
    let temp = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(temp.path());
    let mut ws = open(&store);
    let version = ws.client.workspace_view().unwrap().version;
    let mut bad = scene();
    bad.layout.displays.clear();
    assert_eq!(
        ws.client.update_workspace_scene(ws.stamp, 2, Some(bad)),
        Err(Error::Invalid)
    );
    assert!(!ws.client.workspace_view().unwrap().can_save);
    assert!(matches!(
        ws.client.workspace_action(Action {
            version,
            action: save()
        }),
        Err(Error::Stale)
    ));
    assert_eq!(
        ws.client.update_workspace_scene(ws.stamp, 1, Some(scene())),
        Err(Error::Stale)
    );
    ws.client
        .update_workspace_scene(ws.stamp, 3, Some(scene()))
        .unwrap();
    let pending = send(click(&mut ws, save()));
    ws.client.disconnect();
    assert!(ws.client.workspace_view().is_none());
    assert!(ws.client.workspace_request(&pending).is_err());
    let mut next = open(&store);
    assert!(next.client.workspace_request(&pending).is_err());
    let pending = send(click(&mut next, save()));
    next.client
        .finish_workspace_request(pending, Err(http::Error::workspace_access_lost()))
        .unwrap();
    assert!(next.client.workspace_view().is_none());
    assert!(next.client.open_workspace_panel().is_err());
}

#[test]
fn explicit_restore_rechecks_approval_even_without_a_revision_change() {
    let temp = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(temp.path());
    let mut ws = open(&store);
    let create = send(click(&mut ws, save()));
    run(&store, &mut ws, create);
    let key = ws.client.workspace_view().unwrap().entries[0].key.clone();
    let check = send(click(&mut ws, Intent::Restore { key }));
    let mut allowed = super::approved();
    allowed.get_mut(&1).unwrap().remove(&9);
    let reply = store
        .execute(check.request(), || {
            ws.host.workspace_permit("device", super::Lan, &allowed)
        })
        .unwrap();
    assert_eq!(reply.revision, 1);
    assert!(reply.entries.is_empty());
    assert_eq!(
        ws.client.finish_workspace_request(check, Ok(reply)),
        Err(Error::Stale)
    );
    assert_eq!(ws.client.workspace_view().unwrap().state, State::Conflict);
    assert!(ws.client.take_workspace_restore().unwrap().is_none());
}

#[test]
fn retrying_a_lost_list_cannot_replay_an_earlier_restore_confirmation() {
    let temp = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(temp.path());
    let mut ws = open(&store);
    let create = send(click(&mut ws, save()));
    run(&store, &mut ws, create);
    let key = ws.client.workspace_view().unwrap().entries[0].key.clone();
    let check = send(click(&mut ws, Intent::Restore { key: key.clone() }));
    ws.client
        .finish_workspace_request(
            check,
            Err(http::Error::Io(std::io::ErrorKind::TimedOut.into())),
        )
        .unwrap();
    let retry = send(click(&mut ws, Intent::Retry {}));
    run(&store, &mut ws, retry);
    assert!(ws.client.take_workspace_restore().unwrap().is_none());
    let check = send(click(&mut ws, Intent::Restore { key }));
    run(&store, &mut ws, check);
    ws.client.disconnect();
    assert!(ws.client.take_workspace_restore().is_err());
}

#[test]
fn the_host_recomputes_the_plan_from_its_own_worker_and_device_journal() {
    use super::{Lan, RestoreMode, approved, host::catalog::RestoreScene};
    let temp = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(temp.path());
    let mut ws = open(&store);
    let create = send(click(&mut ws, save()));
    run(&store, &mut ws, create);
    let displays = placement().displays;
    let worker = ws.host.isolation().unwrap().identity();
    let scene = RestoreScene {
        attachment: &ws.attachment,
        worker,
        displays: &displays,
        running: &[2],
        mode: RestoreMode::Explicit,
    };
    let permit = || ws.host.workspace_permit("device", Lan, &approved());
    let catalog = ws.client.workspaces().unwrap();
    let mut plan = catalog
        .restore(1, &displays, scene.running, scene.mode)
        .unwrap();
    store.verify_restore(&plan, scene, permit).unwrap();

    let mut other = worker.clone();
    other.logon_id += 1;
    assert_eq!(
        store.verify_restore(
            &plan,
            RestoreScene {
                worker: &other,
                ..scene
            },
            permit
        ),
        Err(ErrorCode::NotSessionOwner)
    );
    let resume = RestoreScene {
        mode: RestoreMode::Resume,
        ..scene
    };
    assert_eq!(
        store.verify_restore(&plan, resume, permit),
        Err(ErrorCode::RevisionConflict)
    );
    let placement_only = catalog
        .restore(1, &displays, resume.running, resume.mode)
        .unwrap();
    assert!(placement_only.reopen.is_empty() && placement_only.screens.layout.windows.is_empty());
    store
        .verify_restore(&placement_only, resume, permit)
        .unwrap();

    let mut revoked = approved();
    revoked.remove(&1);
    assert_eq!(
        store.verify_restore(&plan, scene, || ws
            .host
            .workspace_permit("device", Lan, &revoked)),
        Err(ErrorCode::NotFound)
    );
    let mut before = true;
    assert_eq!(
        store.verify_restore(&plan, scene, || {
            if std::mem::take(&mut before) {
                permit()
            } else {
                None
            }
        }),
        Err(ErrorCode::PermissionRequired)
    );
    assert_eq!(
        store.verify_restore(
            &plan,
            RestoreScene {
                running: &[1, 2],
                ..scene
            },
            permit
        ),
        Err(ErrorCode::RevisionConflict)
    );

    plan.reopen[0].reopen = Some(900);
    assert_eq!(
        store.verify_restore(&plan, scene, permit),
        Err(ErrorCode::RevisionConflict)
    );
    plan.reopen[0].reopen = Some(9);
    plan.screens.layout.windows[0].x -= 1;
    assert_eq!(
        store.verify_restore(&plan, scene, permit),
        Err(ErrorCode::RevisionConflict)
    );
    plan.screens.layout.windows[0].x += 1;
    plan.revision += 1;
    assert_eq!(
        store.verify_restore(&plan, scene, permit),
        Err(ErrorCode::RevisionConflict)
    );
}

fn autosave(key: &str, enabled: bool) -> Intent {
    Intent::Autosave {
        key: key.to_owned(),
        enabled,
    }
}

fn moved(x: i32) -> Scene {
    let mut scene = scene();
    scene.layout.windows[0].x = x;
    scene
}

fn prepare_autosave(store: &WorkspaceStore) -> Loopback {
    let mut ws = open(store);
    let save = send(click(&mut ws, save()));
    run(store, &mut ws, save);
    ws.client
        .update_workspace_scene(ws.stamp, 2, Some(moved(900)))
        .unwrap();
    // Confirmation means future changes. It never writes the current layout.
    assert!(matches!(
        click(&mut ws, autosave("1", true)),
        Effect::Unchanged
    ));
    assert!(ws.client.workspace_view().unwrap().entries[0].autosave);
    assert!(ws.client.workspace_autosave_ticket().is_none());
    ws
}

#[test]
fn manual_edits_cannot_mix_document_references_or_erase_missing_placements() {
    let mut other_document = moved(500);
    other_document.applications[0].reopen = Some(77);
    let mut missing = moved(500);
    missing.layout.windows.clear();
    for (scene, intent) in [
        (other_document.clone(), Intent::Update { key: "1".into() }),
        (other_document, Intent::Restore { key: "1".into() }),
        (missing, Intent::Update { key: "1".into() }),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let store = WorkspaceStore::new(temp.path());
        let mut ws = prepare_autosave(&store);
        ws.client
            .update_workspace_scene(ws.stamp, 3, Some(scene))
            .unwrap();
        let version = ws.client.workspace_view().unwrap().version;
        assert!(matches!(
            ws.client.workspace_action(Action {
                version,
                action: intent
            }),
            Err(Error::Invalid)
        ));
        assert_eq!(ws.client.workspace_view().unwrap().state, State::Failed);
        assert!(ws.client.workspace_autosave_ticket().is_none());
        assert!(ws.client.take_workspace_restore().unwrap().is_none());
        let refresh = send(click(&mut ws, Intent::Refresh {}));
        let reply = exchange(&store, &ws.host, "device", refresh.request()).unwrap();
        assert_eq!(reply.revision, 1);
        assert_eq!(reply.entries[0].layout, Some(placement()));
    }
}

#[test]
fn autosave_waits_for_a_complete_baseline_and_follows_a_return_to_the_saved_layout() {
    let temp = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(temp.path());
    let mut ws = prepare_autosave(&store);
    click(&mut ws, autosave("1", false));
    let mut other_document = moved(700);
    other_document.applications[0].reopen = Some(77);
    ws.client
        .update_workspace_scene(ws.stamp, 3, Some(other_document))
        .unwrap();
    click(&mut ws, autosave("1", true));
    for (revision, current) in [(4, moved(900)), (5, scene())] {
        ws.client
            .update_workspace_scene(ws.stamp, revision, Some(current))
            .unwrap();
        assert!(ws.client.workspace_autosave_ticket().is_none());
    }
    ws.client
        .update_workspace_scene(ws.stamp, 6, Some(moved(900)))
        .unwrap();
    let ticket = ws.client.workspace_autosave_ticket().unwrap();
    let update = send(ws.client.begin_workspace_autosave(ticket).unwrap());
    run(&store, &mut ws, update);
    assert!(ws.client.workspace_autosave_ticket().is_none());
}

#[test]
fn autosave_coalesces_scene_revisions_and_rebases_after_a_concurrent_change() {
    let temp = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(temp.path());
    let mut ws = prepare_autosave(&store);
    let mut unrelated = moved(900);
    unrelated.applications.reverse();
    ws.client
        .update_workspace_scene(ws.stamp, 3, Some(unrelated))
        .unwrap();
    assert!(ws.client.workspace_autosave_ticket().is_none());
    ws.client
        .update_workspace_scene(ws.stamp, 4, Some(moved(500)))
        .unwrap();
    let obsolete = ws.client.workspace_autosave_ticket().unwrap();
    ws.client
        .update_workspace_scene(ws.stamp, 5, Some(moved(400)))
        .unwrap();
    assert!(matches!(
        ws.client.begin_workspace_autosave(obsolete),
        Err(Error::Stale)
    ));
    let ticket = ws.client.workspace_autosave_ticket().unwrap();
    let first = send(ws.client.begin_workspace_autosave(ticket).unwrap());
    assert!(ws.client.workspace_autosave_ticket().is_none());
    let request = ws.client.workspace_request(&first).unwrap();
    assert!(
        matches!(&request.operation, Operation::Save{ id:Some(1),expected_revision:1,layout:Some(layout),..} if layout==&moved(400).layout)
    );
    let ack = exchange(&store, &ws.host, "device", request).unwrap();
    ws.client
        .update_workspace_scene(ws.stamp, 6, Some(moved(240)))
        .unwrap();
    assert!(ws.client.workspace_request(&first).is_err());
    ws.client.finish_workspace_request(first, Ok(ack)).unwrap();
    let newer = ws.client.workspace_autosave_ticket().unwrap();
    let next = send(ws.client.begin_workspace_autosave(newer).unwrap());
    assert!(
        matches!(&next.request().operation, Operation::Save{ id:Some(1),expected_revision:2,layout:Some(layout),..} if layout==&moved(240).layout)
    );
    run(&store, &mut ws, next);
    assert!(ws.client.workspace_autosave_ticket().is_none());
    let list = send(click(&mut ws, Intent::Refresh {}));
    let disk = WorkspaceStore::new(temp.path());
    run(&disk, &mut ws, list);
    let entries = ws.client.workspaces().unwrap().entries().unwrap();
    assert_eq!(entries[0].layout.as_ref(), Some(&moved(240).layout));
    assert_eq!(entries[0].workspace.applications, scene().applications);
    assert!(ws.client.workspace_view().unwrap().entries[0].autosave);
}

#[test]
fn layout_consent_cannot_follow_a_different_document_incomplete_scene_or_new_selection() {
    let temp = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(temp.path());
    let mut ws = prepare_autosave(&store);
    let mut changed = moved(500);
    changed.applications[0].reopen = Some(77);
    let mut missing = moved(500);
    missing.applications.pop();
    let mut partial = moved(500);
    partial.layout.windows.clear();
    for (i, update) in [changed, missing, partial].into_iter().enumerate() {
        ws.client
            .update_workspace_scene(ws.stamp, i as u64 + 3, Some(update))
            .unwrap();
        assert!(ws.client.workspace_autosave_ticket().is_none());
    }
    let create = send(click(
        &mut ws,
        Intent::Save {
            name: "Two".into(),
            template: Template::General,
        },
    ));
    run(&store, &mut ws, create);
    ws.client
        .update_workspace_scene(ws.stamp, 6, Some(moved(500)))
        .unwrap();
    let first = ws.client.workspace_autosave_ticket().unwrap();
    click(&mut ws, autosave("2", true));
    let view = ws.client.workspace_view().unwrap();
    assert_eq!(view.entries.iter().filter(|e| e.autosave).count(), 1);
    assert_eq!(view.entries.iter().find(|e| e.autosave).unwrap().key, "2");
    assert!(matches!(
        ws.client.begin_workspace_autosave(first),
        Err(Error::Stale)
    ));
    ws.client
        .update_workspace_scene(ws.stamp, 7, Some(moved(200)))
        .unwrap();
    let second = ws.client.workspace_autosave_ticket().unwrap();
    ws.client.update_workspace_scene(ws.stamp, 8, None).unwrap();
    assert!(!ws.client.workspace_view().unwrap().can_update);
    click(&mut ws, autosave("2", false));
    ws.client
        .update_workspace_scene(ws.stamp, 9, Some(moved(100)))
        .unwrap();
    assert!(ws.client.workspace_autosave_ticket().is_none());
    assert!(matches!(
        ws.client.begin_workspace_autosave(second),
        Err(Error::Stale)
    ));
    click(&mut ws, autosave("1", true));
    ws.client
        .update_workspace_scene(ws.stamp, 10, Some(moved(140)))
        .unwrap();
    let stale = ws.client.workspace_autosave_ticket().unwrap();
    ws.client.disconnect();
    assert!(ws.client.begin_workspace_autosave(stale).is_err());
    assert!(ws.client.workspace_view().is_none());
}

#[test]
fn autosave_never_replays_an_uncertain_write_or_conflict_after_refresh() {
    for conflict in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let store = WorkspaceStore::new(temp.path());
        let mut ws = prepare_autosave(&store);
        ws.client
            .update_workspace_scene(ws.stamp, 3, Some(moved(100)))
            .unwrap();
        let ticket = ws.client.workspace_autosave_ticket().unwrap();
        let write = send(ws.client.begin_workspace_autosave(ticket).unwrap());
        let error = if conflict {
            http::Error::Api {
                status: 409,
                error: Box::new(ApiError::new(ErrorCode::RevisionConflict, "changed")),
            }
        } else {
            // The host committed the write but its acknowledgement was lost.
            let _ = exchange(&store, &ws.host, "device", write.request()).unwrap();
            http::Error::Io(std::io::ErrorKind::TimedOut.into())
        };
        ws.client
            .finish_workspace_request(write, Err(error))
            .unwrap();
        let view = ws.client.workspace_view().unwrap();
        assert_eq!(
            view.state,
            if conflict {
                State::Conflict
            } else {
                State::Failed
            }
        );
        assert!(ws.client.workspaces().unwrap().retry().is_none());
        let refresh = send(click(&mut ws, Intent::Refresh {}));
        run(&store, &mut ws, refresh);
        assert!(!ws.client.workspace_view().unwrap().entries[0].autosave);
        assert!(ws.client.begin_workspace_autosave(ticket).is_err());
        assert!(ws.client.workspace_autosave_ticket().is_none());
    }
}
