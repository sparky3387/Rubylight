//! Integrate the bounded Work access activity buffer with real paired starts,
//! handoffs, resumes, viewers, approval outcomes, grant edits and privacy.

use super::{Fixture, confirm, set_grant};
use butterpollo_session::workstation as host;
use host::{
    AccessPath::{self, Lan, Wan},
    PresentationId,
    access::{Grant, Snapshot, ViewerAccess},
    provider::{CoordinatorError, DeviceSession, StartAttempt},
};
use serde_json::Value;
use std::collections::BTreeSet;

const KINDS: [&str; 12] = [
    "started",
    "resumed",
    "handoff",
    "viewer_joined",
    "declined",
    "cancelled",
    "expired",
    "failed",
    "access_saved",
    "revoked",
    "revoked_all",
    "emergency_disconnect",
];

fn checked(snapshot: &Snapshot) -> Value {
    let value = serde_json::to_value(snapshot).unwrap();
    let keys: BTreeSet<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(|k| k.as_str())
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from(["activity", "devices", "profile", "revision"])
    );
    let rows = value["activity"].as_array().unwrap();
    assert!(rows.len() <= 32);
    for row in rows {
        let obj = row.as_object().unwrap();
        let keys: BTreeSet<&str> = obj.keys().map(|k| k.as_str()).collect();
        assert_eq!(keys, BTreeSet::from(["at_ms", "device", "kind", "path"]));
        let at = obj["at_ms"].as_u64().expect("unix millis number");
        assert!(at > 0);
        let kind = obj["kind"].as_str().expect("kind string");
        assert!(KINDS.contains(&kind), "{kind}");
        assert!(obj["path"].is_null() || matches!(obj["path"].as_str(), Some("lan") | Some("wan")));
        assert!(obj["device"].is_null() || obj["device"].as_str().is_some_and(|n| !n.is_empty()));
    }
    value
}

fn view(fx: &Fixture) -> Value {
    checked(&fx.access.snapshot(&fx.roster).unwrap())
}

fn count(activity: &Value, kind: &str, device: Option<&str>, path: Option<&str>) -> usize {
    activity
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| {
            row["kind"] == kind && row["device"].as_str() == device && row["path"].as_str() == path
        })
        .count()
}

fn assert_one(before: &Value, after: &Value, kind: &str, device: Option<&str>, path: Option<&str>) {
    let old = before["activity"].as_array().unwrap();
    let new = after["activity"].as_array().unwrap();
    assert_eq!(new.len(), (old.len() + 1).min(32));
    // Compare insertion order directly, even if the host clock moved backwards.
    assert_eq!(&new[1..], &old[..old.len().min(31)]);
    let row = &new[0];
    assert_eq!(
        (
            row["kind"].as_str(),
            row["device"].as_str(),
            row["path"].as_str()
        ),
        (Some(kind), device, path)
    );
}

fn handoff(fx: &mut Fixture) -> StartAttempt {
    fx.host
        .begin_paired_handoff(
            &fx.owner,
            fx.target(),
            fx.target_access(),
            PresentationId::new(),
        )
        .unwrap()
}

fn viewer(
    fx: &Fixture,
    id: &'static str,
    path: AccessPath,
) -> impl Fn() -> Option<(DeviceSession, ViewerAccess)> + use<> {
    let store = fx.access.clone();
    let roster = fx.roster.clone();
    move || {
        let client = roster.iter().find(|c| c.uuid == id)?;
        Some((
            DeviceSession::new(id, true, true),
            store.viewer_evidence(&roster, client, path)?,
        ))
    }
}

#[test]
fn paired_lifecycle_activity_is_exact_bounded_and_private() {
    let mut fx = Fixture::new();
    let initial = view(&fx);
    assert_eq!(
        count(&initial["activity"], "started", Some("Laptop"), Some("lan")),
        1
    );
    assert!(count(&initial["activity"], "access_saved", Some("Laptop"), None) >= 1);
    assert!(count(&initial["activity"], "access_saved", Some("Tablet"), None) >= 1);

    // Confirmed viewer invitation with local approval; its removal adds no row.
    let before = view(&fx);
    let cur = viewer(&fx, "tablet", Lan);
    let (guest, access) = cur().unwrap();
    let pending = fx
        .host
        .begin_paired_viewer(&fx.owner, guest, access)
        .unwrap();
    assert!(fx.host.local_prompt(pending).unwrap().viewer);
    let approval = confirm(&mut fx.host, pending);
    let guest = fx
        .host
        .complete_paired_viewer(pending, Some(approval), cur)
        .unwrap();
    let after = view(&fx);
    assert_one(
        &before,
        &after,
        "viewer_joined",
        Some("Tablet"),
        Some("lan"),
    );
    fx.host.stop_sharing_with(&fx.owner, guest.id).unwrap();

    assert_eq!(view(&fx), after);

    // Declining the reservation records one result, even after a replay.
    let before = view(&fx);
    let declined = handoff(&mut fx);
    let cur = fx.current_tablet();
    assert_eq!(
        fx.host.complete_paired_start(declined, None, cur),
        Err(CoordinatorError::ConfirmationRequired)
    );
    let after = view(&fx);
    assert_one(&before, &after, "declined", Some("Tablet"), Some("lan"));
    assert_eq!(
        fx.host
            .complete_paired_start(declined, None, || panic!("replay")),
        Err(CoordinatorError::StaleAttempt)
    );
    assert_eq!(view(&fx), after);

    // Cancelled reservation records one result; a stale old attempt records none.
    let before = view(&fx);
    let cancelled = handoff(&mut fx);
    let stale = confirm(&mut fx.host, cancelled);
    fx.host.cancel_start(cancelled).unwrap();
    let after = view(&fx);
    assert_one(&before, &after, "cancelled", Some("Tablet"), Some("lan"));

    // A confirmed handoff whose live recheck fails records exactly one failure.
    let failed = handoff(&mut fx);
    let approval = confirm(&mut fx.host, failed);
    let before = view(&fx);
    assert_eq!(
        fx.host
            .complete_paired_start(failed, Some(approval), || None),
        Err(CoordinatorError::NotAuthenticated)
    );
    let after = view(&fx);
    assert_one(&before, &after, "failed", Some("Tablet"), Some("lan"));
    assert_eq!(
        fx.host.complete_paired_start(failed, None, || None),
        Err(CoordinatorError::StaleAttempt)
    );
    assert_eq!(view(&fx), after);

    // Confirmed handoff while refusing a stale old attempt.
    let before = view(&fx);
    let handoff = handoff(&mut fx);
    assert_eq!(
        fx.host
            .complete_paired_start(cancelled, Some(stale), || panic!("old")),
        Err(CoordinatorError::StaleAttempt)
    );
    assert_eq!(view(&fx), before);
    let approval = confirm(&mut fx.host, handoff);
    let cur = fx.current_tablet();
    fx.host
        .complete_paired_start(handoff, Some(approval), cur)
        .unwrap();
    let after = view(&fx);
    assert_one(&before, &after, "handoff", Some("Tablet"), Some("lan"));
    assert_eq!(
        fx.host
            .complete_paired_start(handoff, None, || panic!("replay")),
        Err(CoordinatorError::StaleAttempt)
    );
    assert_eq!(view(&fx), after);

    // Grant edits return the new event in the update snapshot.
    let before = view(&fx);
    let revoked = checked(&set_grant(
        &fx.access,
        &fx.roster,
        "Laptop",
        Grant::default(),
    ));
    assert_one(&before, &revoked, "revoked", Some("Laptop"), None);
    let saved = checked(&set_grant(
        &fx.access,
        &fx.roster,
        "Laptop",
        Grant {
            wan: true,
            ..Grant::view_only()
        },
    ));
    assert_one(&revoked, &saved, "access_saved", Some("Laptop"), None);

    // Detach, then resume only after fresh confirmed approval.
    fx.host.detach().unwrap();
    let before = view(&fx);
    let access = fx.target_access();
    let resume = fx
        .host
        .begin_paired_resume(fx.target(), access, PresentationId::new())
        .unwrap();
    assert!(fx.host.local_prompt(resume).unwrap().resuming);
    let approval = confirm(&mut fx.host, resume);
    let cur = fx.current_tablet();
    let owner = fx
        .host
        .complete_paired_start(resume, Some(approval), cur)
        .unwrap()
        .attachment;
    let after = view(&fx);
    assert_one(&before, &after, "resumed", Some("Tablet"), Some("lan"));
    assert_eq!(
        fx.host
            .complete_paired_start(resume, None, || panic!("replay")),
        Err(CoordinatorError::StaleAttempt)
    );
    assert_eq!(view(&fx), after);

    // Unattended viewer invitation after the owner's handoff and resume.
    let before = view(&fx);
    let cur = viewer(&fx, "laptop", Wan);
    let (guest, access) = cur().unwrap();
    let pending = fx.host.begin_paired_viewer(&owner, guest, access).unwrap();
    assert!(fx.host.local_prompt(pending).is_none());
    fx.host.complete_paired_viewer(pending, None, cur).unwrap();
    let after = view(&fx);
    assert_one(
        &before,
        &after,
        "viewer_joined",
        Some("Laptop"),
        Some("wan"),
    );
    assert!(matches!(
        fx.host
            .complete_paired_viewer(pending, None, || panic!("replay")),
        Err(CoordinatorError::StaleAttempt)
    ));
    assert_eq!(view(&fx), after);

    let before = view(&fx);
    let revoked_all = checked(&fx.revoke_all());
    assert_one(&before, &revoked_all, "revoked_all", None, None);

    // Only the expected fields are present and names resolve from
    // the current pairing roster (renames, removal and re-pairing included).
    let text = revoked_all["activity"].to_string();
    for device in revoked_all["devices"].as_array().unwrap() {
        assert!(!text.contains(device["id"].as_str().unwrap()));
    }
    let names: BTreeSet<String> = fx.roster.iter().map(|client| client.name.clone()).collect();
    for row in revoked_all["activity"].as_array().unwrap() {
        if let Some(name) = row["device"].as_str() {
            assert!(names.contains(name));
        }
    }
    for client in &fx.roster {
        assert!(!text.contains(&client.uuid));
    }
    assert!(!text.contains("CERTIFICATE") && !text.contains("PRIVATE KEY"));
    let raw = std::fs::read_to_string(host::access::path(fx._root.path())).unwrap();
    let leaked = [
        "activity",
        "at_ms",
        "started",
        "handoff",
        "resumed",
        "viewer_joined",
        "declined",
        "cancelled",
        "failed",
        "Laptop",
        "Tablet",
    ];
    for word in leaked {
        assert!(!raw.contains(word), "journal leaked {word}");
    }

    let mut renamed = fx.roster.clone();
    for client in &mut renamed {
        client.name = match client.uuid.as_str() {
            "laptop" => "Workstation".into(),
            "tablet" => "Studio".into(),
            other => other.into(),
        };
    }
    let snapshot = checked(&fx.access.snapshot(&renamed).unwrap());
    let text = snapshot["activity"].to_string();
    assert!(!text.contains("Laptop") && !text.contains("Tablet"));
    assert_eq!(
        count(
            &snapshot["activity"],
            "started",
            Some("Workstation"),
            Some("lan")
        ),
        1
    );

    let mut removed = fx.roster.clone();
    removed.retain(|client| client.uuid != "laptop");
    let snapshot = checked(&fx.access.snapshot(&removed).unwrap());
    let text = snapshot["activity"].to_string();
    assert!(!text.contains("Laptop") && !text.contains("laptop"));
    assert_eq!(
        count(&snapshot["activity"], "started", None, Some("lan")),
        1
    );
    let mut replaced = removed;
    replaced.push(super::paired("laptop", "Replacement"));
    let snapshot = checked(&fx.access.snapshot(&replaced).unwrap());
    let text = snapshot["activity"].to_string();
    assert!(!text.contains("Replacement"));
    assert_eq!(
        count(&snapshot["activity"], "started", None, Some("lan")),
        1
    );

    // Fill the buffer with committed edits, then verify the exact eviction.
    let mut previous = revoked_all;
    for _ in 0..32 {
        let saved = checked(&set_grant(
            &fx.access,
            &fx.roster,
            "Laptop",
            Grant::view_only(),
        ));
        assert_one(&previous, &saved, "access_saved", Some("Laptop"), None);
        previous = saved;
    }
    assert_eq!(
        count(&previous["activity"], "access_saved", Some("Laptop"), None),
        32
    );
}
