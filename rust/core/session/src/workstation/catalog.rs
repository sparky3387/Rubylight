//! Account-scoped workspace storage. Only the current Work controller sees
//! the shared catalog, and only its own device layout is ever returned.
//! No route can create an attachment or launch an application through sync.

mod local;
pub use local::{LocalControl, LocalState};
mod restore;
pub use restore::LaunchOutcome;

use super::{
    AccessPath, Attachment, Role, SessionIdentity, Workstation,
    access::ControllerAccess,
    child::ChildProvider,
    provider::Coordinator,
    supervisor::{Application, SupervisedDesktop},
};
use rubylight_native_api::{
    error::ErrorCode,
    workspace::{Display, Layout, Workspace},
    workstation_workspaces::{
        Entry, MAX_REQUEST_BYTES, MAX_WORKSPACES, Operation, Request, Response, Restore,
        RestoreMode,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const MAX_DISK_BYTES: usize = 4 * 1024 * 1024;
const MAX_LAYOUTS: usize = 32;
const MAX_ENTRY_BYTES: usize = 16 * 1024;

fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes.as_ref()))
}

/// Approved application IDs and the exact references the provider may
/// reopen for each. An approved application may also start without a reference.
pub type Approved = BTreeMap<u64, BTreeSet<u64>>;

fn allows(approved: &Approved, application: &Application) -> bool {
    approved.get(&application.id).is_some_and(|references| {
        application
            .reopen
            .is_none_or(|reference| references.contains(&reference))
    })
}

/// No public constructor. A paired TLS certificate, game grant or UUID alone
/// cannot stand in for the live Work controller.
#[derive(PartialEq, Eq)]
pub struct Permit {
    access: Option<ControllerAccess>,
    attachment: Attachment,
    worker: SessionIdentity,
    account: String,
    approved: Approved,
}

impl Workstation {
    /// Called by the coordinator after revalidating its provider. Returns no
    /// permit during detach, isolation loss, lock refusal or handoff teardown.
    pub fn workspace_permit(
        &self,
        device: &str,
        path: AccessPath,
        approved: &Approved,
    ) -> Option<Permit> {
        let owner = self.owner.as_ref()?;
        let attachment = self.attachments.get(&owner.attachment)?;
        if attachment.device != device
            || attachment.path != path
            || attachment.role != Role::Control
        {
            return None;
        }
        self.validate_attachment(attachment).ok()?;
        let worker = self.isolation()?.identity();
        Some(Permit {
            access: None,
            attachment: attachment.clone(),
            worker: worker.clone(),
            account: digest(&worker.account),
            approved: approved.clone(),
        })
    }
}

impl Attachment {
    /// Hand this opaque binding only to the authenticated attachment.
    pub fn workspace_token(&self) -> String {
        self.id.0.to_string()
    }
}

impl Permit {
    fn device_key(&self) -> String {
        self.access.as_ref().map_or_else(
            || digest(&self.attachment.device),
            |access| access.device_key.clone(),
        )
    }

    pub(super) fn bind_start(&mut self, id: super::AttachmentId, access: &ControllerAccess) {
        if self.attachment.id == id {
            self.access = Some(access.clone());
        }
    }

    fn allows(&self, workspace: &Workspace) -> bool {
        workspace
            .applications
            .iter()
            .all(|app| allows(&self.approved, app))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    workspace: Workspace,
    layouts: BTreeMap<String, Layout>,
}

/// Only a one-way digest of the most recent mutation and its attachment is
/// durable. Older mutations carry a stale expected_revision and cannot replay.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    binding: String,
    request_id: u64,
    request_hash: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    version: u8,
    revision: u64,
    entries: BTreeMap<u64, Saved>,
    last: Option<Receipt>,
}

fn valid_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Saved {
    fn fits(&self, id: u64) -> bool {
        // Editing shared app membership can change the serialized size for
        // every device, even though only one layout was included in the edit.
        let fits = |layout: Option<&Layout>| {
            let item = Entry {
                id,
                workspace: self.workspace.clone(),
                layout: layout.cloned(),
            };
            serde_json::to_vec(&item).is_ok_and(|bytes| bytes.len() <= MAX_ENTRY_BYTES)
        };
        fits(None) && self.layouts.values().all(|layout| fits(Some(layout)))
    }
}

impl Catalog {
    fn open(path: &Path) -> Result<Self, ErrorCode> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(Self {
                    version: 1,
                    revision: 0,
                    entries: BTreeMap::new(),
                    last: None,
                });
            }
            Err(_) => return Err(ErrorCode::Internal),
        };
        let mut bytes = Vec::new();
        file.take(MAX_DISK_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ErrorCode::Internal)?;
        if bytes.len() > MAX_DISK_BYTES {
            return Err(ErrorCode::Internal);
        }
        let catalog: Self = serde_json::from_slice(&bytes).map_err(|_| ErrorCode::Internal)?;
        if catalog.version != 1
            || catalog.entries.len() > MAX_WORKSPACES
            || catalog.revision == 0
            || catalog.last.as_ref().is_none_or(|last| {
                last.request_id == 0
                    || !valid_digest(&last.binding)
                    || !valid_digest(&last.request_hash)
            })
            || catalog.entries.iter().any(|(id, item)| {
                *id == 0
                    || *id > catalog.revision
                    || item.workspace.validate().is_err()
                    || item.layouts.len() > MAX_LAYOUTS
                    || !item.fits(*id)
                    || item.layouts.iter().any(|(device, layout)| {
                        !valid_digest(device) || layout.validate(&item.workspace).is_err()
                    })
            })
        {
            return Err(ErrorCode::Internal);
        }
        Ok(catalog)
    }

    fn change(
        &mut self,
        permit: &Permit,
        request: &Request,
        device: &str,
    ) -> Result<bool, ErrorCode> {
        let (expected, target) = match &request.operation {
            Operation::List {} => return Ok(false),
            Operation::Save {
                expected_revision,
                id,
                ..
            } => (*expected_revision, *id),
            Operation::Delete {
                expected_revision,
                id,
            } => (*expected_revision, Some(*id)),
        };
        let binding = digest(request.attachment.as_bytes());
        let hash = digest(serde_json::to_vec(request).map_err(|_| ErrorCode::InvalidRequest)?);
        if let Some(last) = &self.last
            && last.binding == binding
            && request.request_id <= last.request_id
        {
            if request.request_id == last.request_id && last.request_hash == hash {
                // A lost save response can be retried after application approval
                // is withdrawn. Do not acknowledge an entry we can no longer show.
                if let Operation::Save { workspace, .. } = &request.operation
                    && !permit.allows(workspace)
                {
                    return Err(ErrorCode::NotFound);
                }
                return Ok(false);
            }
            return Err(ErrorCode::RevisionConflict);
        }
        if expected != self.revision {
            return Err(ErrorCode::RevisionConflict);
        }
        if let Some(id) = target
            && !self
                .entries
                .get(&id)
                .is_some_and(|e| permit.allows(&e.workspace))
        {
            return Err(ErrorCode::NotFound);
        }
        let next = self.revision.checked_add(1).ok_or(ErrorCode::Internal)?;
        match &request.operation {
            Operation::Save {
                workspace, layout, ..
            } => {
                workspace.validate().map_err(|_| ErrorCode::InvalidValue)?;
                if !permit.allows(workspace) {
                    return Err(ErrorCode::PermissionRequired);
                }
                if target.is_none() && self.entries.len() >= MAX_WORKSPACES {
                    return Err(ErrorCode::TooLarge);
                }
                let id = target.unwrap_or(next);
                let mut layouts = self
                    .entries
                    .remove(&id)
                    .map(|item| item.layouts)
                    .unwrap_or_default();
                // A re-enabled or re-paired device gets a new identity. Old
                // layouts cannot be inherited or exhaust the 32-device cap.
                // A temporary loss of a Work grant alone preserves placement.
                if let Some(owners) = permit
                    .access
                    .as_ref()
                    .and_then(|a| a.layout_owners.as_ref())
                {
                    layouts.retain(|key, _| owners.contains(key));
                }
                // Never reuse a placement for an app removed from the workspace.
                for old in layouts.values_mut() {
                    old.windows.retain(|window| {
                        workspace
                            .applications
                            .iter()
                            .any(|app| app.id == window.app_id)
                    });
                }
                if let Some(layout) = layout {
                    layout
                        .validate(workspace)
                        .map_err(|_| ErrorCode::InvalidValue)?;
                    layouts.insert(device.to_owned(), layout.clone());
                }
                if layouts.len() > MAX_LAYOUTS {
                    return Err(ErrorCode::TooLarge);
                }
                self.entries.insert(
                    id,
                    Saved {
                        workspace: workspace.clone(),
                        layouts,
                    },
                );
            }
            Operation::Delete { id, .. } => {
                self.entries.remove(id);
            }
            Operation::List {} => unreachable!(),
        }
        self.revision = next;
        self.last = Some(Receipt {
            request_id: request.request_id,
            binding,
            request_hash: hash,
        });
        Ok(true)
    }

    fn project(&self, permit: &Permit, request: &Request, device: &str) -> Response {
        Response {
            request_id: request.request_id,
            generation: request.generation,
            revision: self.revision,
            entries: self
                .entries
                .iter()
                .filter(|(_, item)| permit.allows(&item.workspace))
                .map(|(&id, item)| Entry {
                    id,
                    workspace: item.workspace.clone(),
                    layout: item.layouts.get(device).cloned(),
                })
                .collect(),
        }
    }
}

/// A host installs one store in its profile. Storage I/O is serialized on
/// its own lock. The coordinator lock is held only inside the permit callback.
pub struct WorkspaceStore {
    directory: PathBuf,
    writer: Mutex<()>,
}

/// Observed by the isolated provider at the point of use. No wire or UI
/// input may supply the running set, worker identity, displays or resume mode.
#[derive(Clone, Copy)]
pub struct RestoreScene<'a> {
    pub attachment: &'a Attachment,
    pub worker: &'a SessionIdentity,
    pub displays: &'a [Display],
    pub running: &'a [u64],
    pub mode: RestoreMode,
}

impl WorkspaceStore {
    pub fn new(profile: &Path) -> Self {
        Self {
            directory: profile.join("workspaces"),
            writer: Mutex::new(()),
        }
    }

    /// Recompute a proposal from the journal, using only the verified device's
    /// placements. This is a preflight. It cannot grant a launch or modify
    /// a window. An executor must recheck the target before each operation.
    pub fn verify_restore(
        &self,
        proposal: &Restore,
        scene: RestoreScene<'_>,
        authorize: impl FnMut() -> Option<Permit>,
    ) -> Result<(), ErrorCode> {
        self.checked_entry(proposal, scene, authorize).map(|_| ())
    }

    fn checked_entry(
        &self,
        proposal: &Restore,
        scene: RestoreScene<'_>,
        authorize: impl FnMut() -> Option<Permit>,
    ) -> Result<(Permit, Entry), ErrorCode> {
        self.with_checked_entry(proposal, scene, authorize, |permit, entry| {
            Ok((permit, entry))
        })
    }

    fn with_checked_entry<T>(
        &self,
        proposal: &Restore,
        scene: RestoreScene<'_>,
        mut authorize: impl FnMut() -> Option<Permit>,
        run: impl FnOnce(Permit, Entry) -> Result<T, ErrorCode>,
    ) -> Result<T, ErrorCode> {
        let _writer = self.writer.lock().map_err(|_| ErrorCode::Internal)?;
        let permit = authorize().ok_or(ErrorCode::PermissionRequired)?;
        if &permit.attachment != scene.attachment || &permit.worker != scene.worker {
            return Err(ErrorCode::NotSessionOwner);
        }
        let file = self.directory.join(format!("{}.json", permit.account));
        let catalog = Catalog::open(&file)?;
        if catalog.revision != proposal.revision {
            return Err(ErrorCode::RevisionConflict);
        }
        let saved = catalog
            .entries
            .get(&proposal.id)
            .filter(|item| permit.allows(&item.workspace))
            .ok_or(ErrorCode::NotFound)?;
        let entry = Entry {
            id: proposal.id,
            workspace: saved.workspace.clone(),
            layout: saved.layouts.get(&permit.device_key()).cloned(),
        };
        let expected = entry
            .plan_restore(catalog.revision, scene.displays, scene.running, scene.mode)
            .map_err(|_| ErrorCode::InvalidValue)?;
        if &expected != proposal {
            return Err(ErrorCode::RevisionConflict);
        }
        if authorize().as_ref() != Some(&permit) {
            return Err(ErrorCode::PermissionRequired);
        }
        run(permit, entry)
    }

    /// The callback obtains a new permit from the authenticated device's live
    /// coordinator each time. It must not capture a cached grant or attachment.
    pub fn execute(
        &self,
        request: &Request,
        mut authorize: impl FnMut() -> Option<Permit>,
    ) -> Result<Response, ErrorCode> {
        let _writer = self.writer.lock().map_err(|_| ErrorCode::Internal)?;
        let permit = authorize().ok_or(ErrorCode::PermissionRequired)?;
        if permit.attachment.workspace_token() != request.attachment
            || permit.attachment.generation != request.generation
        {
            return Err(ErrorCode::NotSessionOwner);
        }
        if serde_json::to_vec(request)
            .map_err(|_| ErrorCode::InvalidRequest)?
            .len()
            > MAX_REQUEST_BYTES
        {
            return Err(ErrorCode::TooLarge);
        }
        if request.request_id == 0 {
            return Err(ErrorCode::InvalidRequest);
        }
        let file = self.directory.join(format!("{}.json", permit.account));
        let device = permit.device_key();
        let mut catalog = Catalog::open(&file)?;
        let changed = catalog.change(&permit, request, &device)?;
        let response = catalog.project(&permit, request, &device);
        if changed {
            let bytes = serde_json::to_vec(&catalog).map_err(|_| ErrorCode::Internal)?;
            if bytes.len() > MAX_DISK_BYTES
                || catalog.entries.iter().any(|(id, item)| !item.fits(*id))
            {
                return Err(ErrorCode::TooLarge);
            }
            if authorize().as_ref() != Some(&permit) {
                return Err(ErrorCode::PermissionRequired);
            }
            // The profile may sit on a slow disk. Revalidate *after* flushing
            // the staged bytes, immediately before the atomic replacement.
            std::fs::create_dir_all(&self.directory).map_err(|_| ErrorCode::Internal)?;
            let staged = self
                .directory
                .join(format!(".{}.tmp", uuid::Uuid::new_v4()));
            let mut writer = File::create_new(&staged).map_err(|_| ErrorCode::Internal)?;
            let written = writer.write_all(&bytes).and_then(|_| writer.sync_all());
            drop(writer);
            let result = written.map_err(|_| ErrorCode::Internal).and_then(|()| {
                if authorize().as_ref() != Some(&permit) {
                    return Err(ErrorCode::PermissionRequired);
                }
                crate::update_files::publish(&staged, &file).map_err(|_| ErrorCode::Internal)
            });
            if result.is_err() {
                let _ = std::fs::remove_file(&staged);
                result?;
            }
            #[cfg(not(windows))]
            File::open(&self.directory)
                .and_then(|dir| dir.sync_all())
                .map_err(|_| ErrorCode::Internal)?;
        }
        if authorize().as_ref() != Some(&permit) {
            return Err(ErrorCode::PermissionRequired);
        }
        Ok(response)
    }
}

/// Installation point for a verified provider. The callback must recheck the
/// worker and return the live owner's permit only while the routes are intact.
/// The HTTP server never installs a default or a simulated provider.
pub struct Endpoint {
    local: Option<LocalControl>,
    store: WorkspaceStore,
    controller: Box<Controller>,
    invalidate: Box<Invalidator>,
    approvals: Option<Arc<dyn Fn() -> Option<Approved> + Send + Sync>>,
}

type Invalidator = dyn Fn(Option<&str>) -> bool + Send + Sync;
type Controller = dyn Fn(&str, AccessPath) -> Option<Permit> + Send + Sync;
type WindowHost<L, W> = Mutex<Coordinator<ChildProvider<SupervisedDesktop<L>, W>>>;

impl Endpoint {
    pub fn new(
        profile: &Path,
        controller: impl Fn(&str, AccessPath) -> Option<Permit> + Send + Sync + 'static,
        invalidate: impl Fn(Option<&str>) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            local: None,
            store: WorkspaceStore::new(profile),
            controller: Box::new(controller),
            invalidate: Box::new(invalidate),
            approvals: None,
        }
    }

    /// Immediately fence the named device, or all devices for emergency
    /// revocation. A failed drain must leave the provider blocked.
    pub fn invalidate(&self, device: Option<&str>) -> bool {
        (self.invalidate)(device)
    }

    /// Keep sync and revocation on the same coordinator. An app list is
    /// resolved again at each authorization boundary, including before commit.
    /// The approval reader must be a local snapshot independent of the
    /// coordinator and catalog locks. Active feeds read it before delivery.
    pub fn for_provider<P: super::provider::WorkstationProvider + Send + 'static>(
        profile: &Path,
        coordinator: std::sync::Arc<Mutex<super::provider::Coordinator<P>>>,
        approved: impl Fn() -> Option<Approved> + Send + Sync + 'static,
    ) -> Self {
        let live = coordinator.clone();
        let local = LocalControl::new(profile, coordinator.clone());
        let approvals = Arc::new(approved);
        let approved = approvals.clone();
        let mut endpoint = Self::new(
            profile,
            move |device, path| {
                let apps = approved()?;
                live.lock()
                    .ok()?
                    .workspace_permit(device, path, &apps)
                    // A raw provider grant cannot pick up a newly saved
                    // pairing just because the two UUIDs happen to match.
                    .filter(|permit| permit.access.is_some())
            },
            move |device| {
                coordinator
                    .lock()
                    .is_ok_and(|mut c| c.invalidate_access(device).is_ok())
            },
        );
        endpoint.local = Some(local);
        endpoint.approvals = Some(approvals);
        endpoint
    }

    fn permit(&self, device: &str, path: AccessPath) -> Option<Permit> {
        (self.controller)(device, path)
            .filter(|p| p.attachment.device == device && p.attachment.path == path)
    }

    fn authorized(&self, access: ControllerAccess) -> Option<Permit> {
        let mut permit = self.permit(&access.uuid, access.path)?;
        if !access.current() {
            return None;
        }
        // A local confirmation belongs to the exact start attachment. A
        // later handoff, re-grant or fresh attachment needs its own decision.
        match &permit.access {
            Some(start) if !start.same_grant(&access) => return None,
            None if access.grant.require_approval => return None,
            _ => {}
        }
        permit.access = Some(access);
        Some(permit)
    }

    pub fn offered(&self, access: ControllerAccess) -> bool {
        self.authorized(access).is_some()
    }

    pub fn sync(
        &self,
        request: &Request,
        authorize: impl Fn() -> Option<ControllerAccess>,
    ) -> Result<Response, ErrorCode> {
        self.store
            .execute(request, || self.authorized(authorize()?))
    }

    /// Provider-only preflight, deliberately absent from the sync protocol.
    pub fn verify_restore(
        &self,
        proposal: &Restore,
        scene: RestoreScene<'_>,
        authorize: impl Fn() -> Option<ControllerAccess>,
    ) -> Result<(), ErrorCode> {
        self.store
            .verify_restore(proposal, scene, || self.authorized(authorize()?))
    }
}
