//! Recent Work access decisions for the signed-in host console. The buffer
//! lives only in this process and cannot grant access or change a revision.
//! Resolve names at display time. Removing a pairing removes its label from
//! every entry and a new pairing cannot inherit the earlier events.

use super::{ControllerAccess, Resolved};
use crate::workstation::AccessPath;
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const LIMIT: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::workstation) enum Outcome {
    Started,
    Resumed,
    Handoff,
    ViewerJoined,
    Declined,
    Cancelled,
    Expired,
    Failed,
    AccessSaved,
    Revoked,
    RevokedAll,
    EmergencyDisconnect,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Path {
    Lan,
    Wan,
}

/// A presentation-only row. No tokens, Windows identities, connection
/// addresses, work data, application details or provider errors.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    at_ms: u64,
    kind: Outcome,
    path: Option<Path>,
    device: Option<String>,
}

impl std::fmt::Debug for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Event")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

struct Row {
    at_ms: u64,
    kind: Outcome,
    path: Option<Path>,
    // Binding digest only, never the paired UUID or a historical name.
    binding: Option<String>,
}

/// The journal and coordinator share this small buffer. Its lock is never
/// held over pairing, policy or file operations.
#[derive(Default, Clone)]
pub(super) struct History(Arc<Mutex<VecDeque<Row>>>);

impl PartialEq for History {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for History {}

impl std::fmt::Debug for History {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("History")
    }
}

impl History {
    pub(super) fn record(&self, kind: Outcome, binding: Option<String>, path: Option<AccessPath>) {
        let mut rows = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if rows.len() == LIMIT {
            rows.pop_back();
        }
        let at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        rows.push_front(Row {
            at_ms,
            kind,
            binding,
            path: path.map(|path| match path {
                AccessPath::Lan => Path::Lan,
                AccessPath::Wan => Path::Wan,
            }),
        });
    }

    pub(super) fn recent(&self, clients: &[Resolved<'_>]) -> Vec<Event> {
        let rows = self.0.lock().unwrap_or_else(|e| e.into_inner());
        rows.iter()
            .map(|row| Event {
                at_ms: row.at_ms,
                kind: row.kind,
                path: row.path,
                device: row.binding.as_deref().and_then(|id| {
                    let current = clients.iter().find(|c| c.client.enabled && c.id == id)?;
                    let name = &current.client.name;
                    butterpollo_crypto::pairing::validate_device_name(name).ok()?;
                    Some(name.clone())
                }),
            })
            .collect()
    }
}

impl ControllerAccess {
    pub(in crate::workstation) fn record(&self, outcome: Outcome) {
        self.history
            .record(outcome, Some(self.device_key.clone()), Some(self.path));
    }

    /// Keep a receipt without extending the grant lifetime or retaining the
    /// pairing roster. Report success only after the provider has published.
    pub(in crate::workstation) fn on_completion(
        &self,
        success: Outcome,
        until: Instant,
    ) -> impl FnOnce(bool) + use<> {
        let history = self.history.clone();
        let binding = self.device_key.clone();
        let path = self.path;
        move |accepted| {
            let outcome = if accepted {
                success
            } else if Instant::now() >= until {
                Outcome::Expired
            } else {
                Outcome::Failed
            };
            history.record(outcome, Some(binding), Some(path));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::access::{
        AccessError, AccessStore, FILE, Grant, Profile, Update, renew_binding,
    };
    use crate::{native::VIEW, state::Client};

    fn paired() -> Client {
        Client {
            uuid: "test-binding-marker".into(),
            cert: crate::test_cert(0),
            name: "Original paired label".into(),
            perm: VIEW,
            enabled: true,
            extra: Default::default(),
        }
    }

    fn set(store: &AccessStore, device: &Client, grant: Grant) -> super::super::Snapshot {
        let clients = std::slice::from_ref(device);
        let before = store.snapshot(clients).unwrap();
        store
            .update(
                clients,
                Update::Grant {
                    expected_revision: before.revision,
                    id: before.devices[0].id.clone(),
                    grant,
                },
            )
            .unwrap()
    }

    #[test]
    fn history_uses_current_labels_only_and_cannot_follow_a_replacement() {
        let profile = tempfile::tempdir().unwrap();
        let store = AccessStore::new(profile.path());
        let mut device = paired();
        let saved = set(&store, &device, Grant::view_only());
        let first = &saved.activity[0];
        assert_eq!(first.kind, Outcome::AccessSaved);
        assert_eq!(first.device.as_deref(), Some("Original paired label"));
        assert!(!format!("{first:?}").contains("Original"));
        assert!(first.path.is_none());
        let journal = std::fs::read_to_string(profile.path().join(FILE)).unwrap();
        assert!(!journal.contains("activity") && !journal.contains("Original"));

        let original_id = &saved.devices[0].id;
        device.name = "Current paired label".into();
        let new = store.snapshot(std::slice::from_ref(&device)).unwrap();
        assert_eq!(
            new.activity[0].device.as_deref(),
            Some(device.name.as_str())
        );
        let json = serde_json::to_string(&new.activity).unwrap();
        for secret in [original_id.as_str(), &device.uuid, &device.cert, "Original"] {
            assert!(!json.contains(secret));
        }
        let other = tempfile::tempdir().unwrap();
        assert!(
            AccessStore::new(other.path())
                .snapshot(&[])
                .unwrap()
                .activity
                .is_empty()
        );
        store.reconcile(&[]).unwrap();
        renew_binding(&mut device);
        let new = set(&store, &device, Grant::view_only());
        assert_ne!(&new.devices[0].id, original_id);
        assert_eq!(new.activity.len(), 3);
        assert_eq!(new.activity[1].kind, Outcome::Revoked);
        assert_eq!(
            new.activity[0].device.as_deref(),
            Some(device.name.as_str())
        );
        assert!(new.activity[1..].iter().all(|e| e.device.is_none()));
    }

    #[test]
    fn entries_are_bounded_and_only_successful_permission_writes_are_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let store = AccessStore::new(dir.path());
        let device = paired();
        let clients = std::slice::from_ref(&device);
        let first = set(&store, &device, Grant::view_only());
        assert_eq!(
            store.update(
                clients,
                Update::RevokeAll {
                    expected_revision: 0
                }
            ),
            Err(AccessError::Conflict)
        );
        let profile = store
            .update(
                clients,
                Update::Profile {
                    expected_revision: first.revision,
                    profile: Profile::ProtectLocalGaming,
                },
            )
            .unwrap();
        assert_eq!(first.activity, profile.activity);
        let access = store
            .viewer_evidence(clients, &device, AccessPath::Lan)
            .unwrap();
        for _ in 0..LIMIT {
            access.0.record(Outcome::ViewerJoined);
        }
        let removed = set(&store, &device, Grant::default());
        assert_eq!(removed.activity.len(), LIMIT);
        assert_eq!(removed.revision, profile.revision + 1);
        assert_eq!(removed.activity[0].kind, Outcome::Revoked);
        assert!(
            removed.activity[1..]
                .iter()
                .all(|e| e.kind == Outcome::ViewerJoined)
        );
        let revoked = store
            .update(
                clients,
                Update::RevokeAll {
                    expected_revision: removed.revision,
                },
            )
            .unwrap();
        assert_eq!(revoked.activity.len(), LIMIT);
        assert_eq!(revoked.activity[0].kind, Outcome::RevokedAll);
        assert!(revoked.activity[0].device.is_none());
        assert_eq!(revoked.activity[1].kind, Outcome::Revoked);
    }
}
