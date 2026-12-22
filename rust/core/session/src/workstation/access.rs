//! Durable Workstation Mode profile grants and device access policy
//! (`docs/designs/32-workstation-mode.md`).
//!
//! This module persists the host owner's explicit choices: the workstation workload profile and
//! per-device capability grants. It is deliberately separate from paired-device game permissions,
//! streaming sessions and isolation proofs:
//!
//! * Every device starts denied. Reading or granting a profile never authorizes a live session;
//!   the coordinator must still check a live attachment, isolation evidence and the current grant
//!   at admission and at execution.
//! * Grants are keyed by a one-way digest of both the paired UUID and its verified certificate.
//!   Certificates, secrets and raw UUIDs are never stored or returned. Unpairing, changing a
//!   certificate, disabling a device or an identity collision cannot inherit an earlier grant.
//! * Only enabled, uniquely paired certificate devices are eligible. Browser/WebRTC records,
//!   second-screen/intermediary identities, system records and malformed or duplicate identities
//!   are excluded.
//! * Capability dependencies are strict: control requires view; terminal, clipboard, files and
//!   peripheral classes and notifications require control; WAN and local approval require view.
//! * Storage is a bounded, versioned, strict JSON journal written atomically. A corrupt or newer
//!   journal is reported as unavailable and is never overwritten by an invalid update. Mutations
//!   use compare-and-swap on the journal revision.

mod activity;
mod interrupt;
use crate::state::Client;
pub use activity::Event;
use activity::History;
pub(super) use activity::Outcome;
use butterpollo_crypto::crypto;
pub use interrupt::Interruption;
use interrupt::{Epoch, Switch};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
};

/// The journal's file name in the profile.
pub const FILE: &str = "workstation-access.json";

/// Host-owned part of the pairing record. Never accept this from a device editor.
pub const BINDING_KEY: &str = "workstation_binding";

/// Rotate in the same paired-state transaction that re-enables a device.
/// A crash between disabling a client and pruning its Work journal, or a
/// damaged journal, must neither restore privileges nor block game access.
pub fn renew_binding(client: &mut Client) {
    client.extra.insert(
        BINDING_KEY.to_owned(),
        serde_json::Value::String(uuid::Uuid::new_v4().to_string()),
    );
}

/// The journal format version. A newer or unknown version is never overwritten.
const VERSION: u32 = 1;

/// Maximum number of stored device grants (the paired-device limit).
pub const MAX_DEVICES: usize = 256;

/// Maximum journal size on disk and in memory.
pub const MAX_BYTES: usize = 512 * 1024;

/// The journal's path in `profile`.
pub fn path(profile: &Path) -> PathBuf {
    profile.join(FILE)
}

/// Workstation resource-sharing profile chosen by the PC owner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    #[default]
    Balanced,
    ProtectLocalGaming,
    WorkstationPriority,
}

impl From<Profile> for butterpollo_media_policy::workstation::Profile {
    fn from(profile: Profile) -> Self {
        match profile {
            Profile::Balanced => Self::Balanced,
            Profile::ProtectLocalGaming => Self::ProtectLocalGaming,
            Profile::WorkstationPriority => Self::WorkstationPriority,
        }
    }
}

/// Explicit device capabilities. Everything starts denied and no gaming permission implies any
/// workstation right. Dependencies are enforced on every stored or requested grant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub view: bool,
    pub control: bool,
    pub wan: bool,
    pub terminal: bool,
    pub clipboard_read: bool,
    pub clipboard_write: bool,
    pub files_read: bool,
    pub files_write: bool,
    pub playback: bool,
    pub microphone: bool,
    pub webcam: bool,
    pub printer: bool,
    pub usb: bool,
    pub tablet: bool,
    #[serde(default)]
    pub security_key: bool,
    pub notifications: bool,
    pub require_approval: bool,
}

impl Grant {
    /// A safe view-only grant: no input, data, peripheral or terminal access.
    pub const fn view_only() -> Self {
        Self {
            view: true,
            control: false,
            wan: false,
            terminal: false,
            clipboard_read: false,
            clipboard_write: false,
            files_read: false,
            files_write: false,
            playback: false,
            microphone: false,
            webcam: false,
            printer: false,
            usb: false,
            tablet: false,
            security_key: false,
            notifications: false,
            require_approval: false,
        }
    }

    fn has_dependencies_met(&self) -> bool {
        let requires_control = self.terminal
            || self.clipboard_read
            || self.clipboard_write
            || self.files_read
            || self.files_write
            || self.playback
            || self.microphone
            || self.webcam
            || self.printer
            || self.usb
            || self.tablet
            || self.security_key
            || self.notifications;
        if requires_control && !self.control {
            return false;
        }
        if self.control && !self.view {
            return false;
        }
        if (self.wan || self.require_approval) && !self.view {
            return false;
        }
        true
    }

    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// One paired certificate device with its current effective grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub grant: Grant,
}

/// Ephemeral grant evidence. This includes requests needing local approval
/// and cannot authorize publication without a matching live attachment. The
/// grant ID participates in equality so a revoke/regrant during a staged
/// write cannot revive a stale operation. Other devices can change freely.
#[derive(Clone, PartialEq, Eq)]
pub struct ControllerAccess {
    history: History,
    pub(super) uuid: String,
    pub(super) path: super::AccessPath,
    pub(super) device_key: String,
    pub(super) name: String,
    pub(super) grant: Grant,
    // Apply this preference at paired start or resume. It is not a right,
    // and changing it must not invalidate an active controller's grant.
    pub(super) profile: Profile,
    grant_id: uuid::Uuid,
    lifetime: GrantLifetime,
    // This is the complete current pairing roster, never a list supplied
    // by Nightjar. An inconclusive roster suppresses layout pruning.
    pub(super) layout_owners: Option<BTreeSet<String>>,
}

impl ControllerAccess {
    pub fn device_key(&self) -> &str {
        &self.device_key
    }

    pub(super) fn current(&self) -> bool {
        self.lifetime.current()
    }

    /// Recheck a specific grant after a blocking worker call without retaining
    /// any pairing details or keeping the grant alive across revocation.
    pub fn watch_grant(&self) -> impl Fn() -> bool + use<> {
        let lifetime = self.lifetime.clone();
        move || lifetime.current()
    }

    /// The upload publisher must still match this grant at final rename.
    pub fn allows_upload(&self) -> bool {
        self.current() && self.grant.files_write
    }

    pub(super) fn same_profile(&self, other: &Self) -> bool {
        self.lifetime.epoch.same_profile(&other.lifetime.epoch)
    }

    /// Compare only the live grant, path and paired identity. Changes to
    /// unrelated devices or the default layout are not a new authorization.
    pub fn same_grant(&self, current: &Self) -> bool {
        self.current()
            && self.lifetime == current.lifetime
            && self.grant_id == current.grant_id
            && self.grant == current.grant
            && self.device_key == current.device_key
            && self.uuid == current.uuid
            && self.path == current.path
    }
}

/// Evidence for one paired invitation. A viewer cannot use it to start or
/// control a workstation, attach peripherals or prune another device's layout.
#[derive(Clone, PartialEq, Eq)]
pub struct ViewerAccess(pub(super) ControllerAccess);

/// An invitation can outlive a roster refresh but cannot survive revocation,
/// a same-value grant replacement or an emergency disconnect. Only a fresh
/// `viewer_evidence` check on the joining peer's actual path admits a viewer.
#[derive(Clone, PartialEq, Eq)]
pub struct ViewerCandidate {
    key: String,
    name: String,
    grant: uuid::Uuid,
    lifetime: GrantLifetime,
}

impl ViewerCandidate {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn device_key(&self) -> &str {
        &self.key
    }

    pub fn current(&self) -> bool {
        self.lifetime.current()
    }

    pub fn matches(&self, viewer: &ViewerAccess) -> bool {
        self.current()
            && self.lifetime == viewer.0.lifetime
            && self.key == viewer.device_key()
            && self.grant == viewer.0.grant_id
    }

    /// Opaque selection for the current attachment. Neither the persistent
    /// Work key nor a pairing identifier needs to leave the host.
    pub fn handle(&self, attachment: &str) -> String {
        let mut hash = Sha256::new();
        hash.update(b"rubylight-workstation-invitee-v1\0");
        hash.update((attachment.len() as u64).to_be_bytes());
        hash.update(attachment.as_bytes());
        hash.update(self.grant.as_bytes());
        hash.update(self.key.as_bytes());
        format!("invitee-{}", hex::encode(hash.finalize()))
    }
}

/// Live senders only retain the paired label and a weak grant reference.
/// Exclude the device, profile and saved permissions from the media queue.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ViewerPermit {
    name: Arc<str>,
    lifetime: GrantLifetime,
}

impl ViewerAccess {
    pub fn device_key(&self) -> &str {
        self.0.device_key()
    }

    pub(super) fn into_permit(self) -> ViewerPermit {
        ViewerPermit {
            name: self.0.name.into(),
            lifetime: self.0.lifetime,
        }
    }
}

impl ViewerPermit {
    pub(super) fn current(&self) -> bool {
        self.lifetime.current()
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }
}

impl std::fmt::Debug for ViewerPermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ViewerPermit")
    }
}

/// Only the journal owns a strong reference. A queued command cannot keep a
/// removed grant alive or acquire a replacement, even on a same-value edit.
#[derive(Clone)]
struct GrantLifetime {
    saved: Weak<()>,
    epoch: Epoch,
}

impl GrantLifetime {
    fn current(&self) -> bool {
        self.saved.strong_count() != 0 && self.epoch.current()
    }
}

impl PartialEq for GrantLifetime {
    fn eq(&self, other: &Self) -> bool {
        self.saved.ptr_eq(&other.saved) && self.epoch == other.epoch
    }
}
impl Eq for GrantLifetime {}

/// Temporary override for this process. It never changes saved grants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmergencyState {
    Disconnecting,
    ApprovalRequired,
}

/// The host profile and per-device grants, projected against the current paired clients.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub revision: u64,
    pub profile: Profile,
    pub devices: Vec<Device>,
    #[serde(default)]
    pub activity: Vec<Event>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emergency: Option<EmergencyState>,
}

/// The live target of a committed mutation. The UUID comes only from the
/// locked pairing list. It never crosses the console API.
#[derive(Debug, PartialEq, Eq)]
pub enum AccessChange {
    Device(String),
    All,
    Profile,
}

/// A compare-and-swap mutation of the profile grants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Update {
    Grant {
        expected_revision: u64,
        id: String,
        grant: Grant,
    },
    Profile {
        expected_revision: u64,
        profile: Profile,
    },
    RevokeAll {
        expected_revision: u64,
    },
}

/// Why a profile access operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessError {
    /// The expected revision no longer matches the journal.
    Conflict,
    /// The request is malformed, unsafe or names an ineligible device.
    Invalid,
    /// The journal is corrupt, unsupported, unreadable or could not be written.
    Unavailable,
}

impl std::fmt::Display for AccessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict => f.write_str("workstation access revision conflict"),
            Self::Invalid => f.write_str("invalid workstation access request"),
            Self::Unavailable => f.write_str("workstation access storage is unavailable"),
        }
    }
}

impl std::error::Error for AccessError {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredDevice {
    id: String,
    grant: Grant,
    grant_id: uuid::Uuid,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u32,
    revision: u64,
    profile: Profile,
    devices: Vec<StoredDevice>,
}

impl Journal {
    fn empty() -> Self {
        Self {
            version: VERSION,
            revision: 0,
            profile: Profile::Balanced,
            devices: Vec::new(),
        }
    }

    fn validate(&self) -> Result<(), AccessError> {
        if self.version != VERSION || self.revision >= (1 << 53) || self.devices.len() > MAX_DEVICES
        {
            return Err(AccessError::Unavailable);
        }
        let mut seen = BTreeSet::new();
        for device in &self.devices {
            if !valid_device_id(&device.id)
                || !seen.insert(device.id.as_str())
                || device.grant_id.is_nil()
                || !device.grant.has_dependencies_met()
            {
                return Err(AccessError::Unavailable);
            }
        }
        Ok(())
    }

    fn load(path: &Path) -> Result<Self, AccessError> {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::empty());
            }
            Err(_) => return Err(AccessError::Unavailable),
        };
        let mut bytes = Vec::new();
        file.by_ref()
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| AccessError::Unavailable)?;
        if bytes.len() > MAX_BYTES {
            return Err(AccessError::Unavailable);
        }
        let journal: Self = serde_json::from_slice(&bytes).map_err(|_| AccessError::Unavailable)?;
        journal.validate()?;
        Ok(journal)
    }

    fn advance(&mut self) -> Result<(), AccessError> {
        // Console JSON numbers must compare exactly in JavaScript.
        if self.revision >= (1 << 53) - 1 {
            return Err(AccessError::Unavailable);
        }
        self.revision += 1;
        Ok(())
    }

    fn save(&self, path: &Path) -> Result<(), AccessError> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self).map_err(|_| AccessError::Unavailable)?;
        if bytes.len() > MAX_BYTES {
            return Err(AccessError::Unavailable);
        }
        crate::state::atomic_write(path, &bytes).map_err(|_| AccessError::Unavailable)
    }

    fn retain_active(&mut self, resolved: &[Resolved<'_>]) -> Vec<String> {
        let active: BTreeSet<&str> = resolved
            .iter()
            .filter(|device| device.client.enabled)
            .map(|device| device.id.as_str())
            .collect();
        self.devices
            .extract_if(.., |device| !active.contains(device.id.as_str()))
            .map(|device| device.id)
            .collect()
    }

    fn grant(&self, id: &str) -> Grant {
        self.devices
            .iter()
            .find(|device| device.id == id)
            .map_or_else(Grant::default, |device| device.grant)
    }
}

/// The writer drops the previous lifetime before committing an access
/// change. No worker needs disk I/O or the profile mutex on a packet path.
#[derive(Debug, Default)]
struct LiveGrants {
    grants: BTreeMap<String, (uuid::Uuid, Grant, Arc<()>)>,
}

impl LiveGrants {
    fn load(&mut self, path: &Path) -> Result<Journal, AccessError> {
        let journal = Journal::load(path).inspect_err(|_| self.grants.clear())?;
        self.retain(&journal);
        Ok(journal)
    }

    fn retain(&mut self, journal: &Journal) {
        self.grants.retain(|id, (grant_id, grant, _)| {
            journal
                .devices
                .iter()
                .any(|d| d.id == *id && d.grant_id == *grant_id && d.grant == *grant)
        });
    }

    fn bind(&mut self, record: &StoredDevice, epoch: Epoch) -> GrantLifetime {
        let (_, _, lifetime) = self
            .grants
            .entry(record.id.clone())
            .or_insert_with(|| (record.grant_id, record.grant, Arc::new(())));
        GrantLifetime {
            saved: Arc::downgrade(lifetime),
            epoch,
        }
    }
}

#[derive(Default)]
struct ProfileState {
    live: Mutex<LiveGrants>,
    history: History,
    switch: Switch,
}

/// The journal is read and written under a per-path lock so concurrent
/// callers observe a single compare-and-swap order.
#[derive(Clone)]
pub struct AccessStore {
    path: PathBuf,
    state: Arc<ProfileState>,
}

impl std::fmt::Debug for AccessStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccessStore")
    }
}

impl AccessStore {
    pub fn new(profile: &Path) -> Self {
        let path = path(profile);
        let state = profile_state(&path);
        Self { path, state }
    }

    /// The current profile and grants projected against `clients` (the complete paired list).
    pub fn snapshot(&self, clients: &[Client]) -> Result<Snapshot, AccessError> {
        let mut live = self.lock();
        let journal = live.load(&self.path)?;
        Ok(build_snapshot(
            &journal,
            &resolve_clients(clients)?,
            &self.state,
        ))
    }

    /// The caller holds the pairing write lock while removing or disabling a
    /// device, so even a rapid re-pair cannot resurrect a previous grant.
    pub fn reconcile(&self, clients: &[Client]) -> Result<(), AccessError> {
        let mut live = self.lock();
        let mut journal = live.load(&self.path)?;
        if journal.devices.is_empty() {
            return Ok(());
        }
        let removed = journal.retain_active(&resolve_clients(clients)?);
        if !removed.is_empty() {
            journal.advance()?;
            live.retain(&journal);
            journal.save(&self.path)?;
            for binding in removed {
                self.state
                    .history
                    .record(Outcome::Revoked, Some(binding), None);
            }
        }
        Ok(())
    }

    /// Recheck TLS identity, pairing and Work grants on every boundary.
    /// This does not confer membership or replace a provider observation.
    pub fn control_evidence(
        &self,
        clients: &[Client],
        client: &Client,
        path: super::AccessPath,
    ) -> Option<ControllerAccess> {
        self.resolve_evidence(clients, client, path, super::Role::Control)
    }

    /// Recheck TLS identity, pairing and Work view grants on every boundary.
    /// This reduces rights to viewing on `path`, drops layout-pruning scope and
    /// does not confer membership or replace a provider observation.
    pub fn viewer_evidence(
        &self,
        clients: &[Client],
        client: &Client,
        path: super::AccessPath,
    ) -> Option<ViewerAccess> {
        self.resolve_evidence(clients, client, path, super::Role::Viewer)
            .map(ViewerAccess)
    }

    /// Resolve the complete paired roster with a single journal read. Do
    /// not expose a label for an ambiguous certificate, including aliases
    /// that cannot themselves be selected as a Work device.
    pub fn viewer_candidates(&self, clients: &[Client]) -> Option<Vec<ViewerCandidate>> {
        let epoch = self.epoch()?;
        let resolved = resolve_clients(clients).ok()?;
        let mut certificates = BTreeMap::<_, usize>::new();
        for der in clients.iter().filter_map(|client| client.der().ok()) {
            *certificates.entry(der).or_default() += 1;
        }
        let mut live = self.lock();
        let journal = live.load(&self.path).ok()?;
        let mut candidates = Vec::new();
        for Resolved { client, id } in resolved {
            if !client.allows(crate::native::VIEW)
                || certificates.get(&client.der().ok()?) != Some(&1)
            {
                continue;
            }
            if let Some(record) = journal.devices.iter().find(|r| r.id == id && r.grant.view) {
                candidates.push(ViewerCandidate {
                    key: id,
                    name: client.name.clone(),
                    grant: record.grant_id,
                    lifetime: live.bind(record, epoch.clone()),
                });
            }
        }
        epoch.current().then_some(candidates)
    }

    fn resolve_evidence(
        &self,
        clients: &[Client],
        client: &Client,
        path: super::AccessPath,
        kind: super::Role,
    ) -> Option<ControllerAccess> {
        use crate::native::VIEW;
        let epoch = self.epoch()?;
        if !client.allows(VIEW) || clients.len() > MAX_DEVICES * 4 {
            return None;
        }
        let (certificate, device_key) = device_identity(client)?;
        let mut current = clients.iter().filter(|c| c.uuid == client.uuid);
        let paired = current.next()?;
        if current.next().is_some()
            || !paired.allows(VIEW)
            || paired.cert != client.cert
            || paired.extra.get(BINDING_KEY) != client.extra.get(BINDING_KEY)
            || paired.extra.contains_key("webrtc")
        {
            return None;
        }
        let mut layout_owners =
            (kind == super::Role::Control).then(|| BTreeSet::from([device_key.clone()]));
        for other in clients.iter().filter(|c| c.uuid != client.uuid) {
            let der = other.der().ok();
            if der.as_ref() == Some(&certificate) {
                return None;
            }
            if layout_owners.is_some()
                && other.enabled
                && !other.is_webrtc()
                && other.console().is_none()
            {
                if let Some(key) = der.and_then(|der| binding_key(other, &der)) {
                    if let Some(owners) = &mut layout_owners {
                        owners.insert(key);
                    }
                } else {
                    layout_owners = None;
                }
            }
        }
        let mut live = self.lock();
        let journal = live.load(&self.path).ok()?;
        let record = journal.devices.iter().find(|row| row.id == device_key)?;
        let grant = record.grant;
        if !grant.view || (path == super::AccessPath::Wan && !grant.wan) {
            return None;
        }
        let mut grant = match kind {
            super::Role::Control => {
                if !grant.control {
                    return None;
                }
                grant
            }
            super::Role::Viewer => Grant {
                wan: path == super::AccessPath::Wan,
                require_approval: grant.require_approval,
                ..Grant::view_only()
            },
        };
        if !epoch.current() {
            return None;
        }
        grant.require_approval |= epoch.needs_approval();
        Some(ControllerAccess {
            history: self.state.history.clone(),
            uuid: client.uuid.clone(),
            path,
            device_key,
            name: paired.name.clone(),
            grant,
            grant_id: record.grant_id,
            profile: journal.profile,
            lifetime: live.bind(record, epoch),
            layout_owners,
        })
    }

    /// Apply a compare-and-swap update and return the resulting snapshot.
    pub fn update(&self, clients: &[Client], request: Update) -> Result<Snapshot, AccessError> {
        self.update_with_target(clients, request)
            .map(|(snapshot, _)| snapshot)
    }

    /// Resolve the revocation target in the same transaction, after checking
    /// the expected revision. Stale editors must refresh even on unpair.
    pub fn update_with_target(
        &self,
        clients: &[Client],
        request: Update,
    ) -> Result<(Snapshot, AccessChange), AccessError> {
        let mut live = self.lock();
        let mut journal = live.load(&self.path)?;
        let expected = match &request {
            Update::Grant {
                expected_revision, ..
            }
            | Update::Profile {
                expected_revision, ..
            }
            | Update::RevokeAll { expected_revision } => *expected_revision,
        };
        if expected != journal.revision {
            return Err(AccessError::Conflict);
        }
        let resolved = resolve_clients(clients)?;
        if let Update::Grant { id, grant, .. } = &request
            && (!valid_device_id(id) || !grant.has_dependencies_met())
        {
            return Err(AccessError::Invalid);
        }
        let removed = journal.retain_active(&resolved);
        let mut event = None;
        let change = match request {
            Update::Grant { id, grant, .. } => {
                // Removing or disabling a paired device with no saved Work
                // grant leaves the journal revision unchanged. Its old row
                // still requires a refresh, even on the first attempt to save.
                let device = resolved
                    .iter()
                    .find(|device| device.client.enabled && device.id == id)
                    .ok_or(AccessError::Conflict)?;
                let previous = journal.grant(&id);
                if !grant.is_default() {
                    event = Some((Outcome::AccessSaved, Some(id.clone())));
                } else if !previous.is_default() {
                    event = Some((Outcome::Revoked, Some(id.clone())));
                }
                journal.devices.retain(|device| device.id != id);
                if !grant.is_default() {
                    journal.devices.push(StoredDevice {
                        id,
                        grant,
                        grant_id: uuid::Uuid::new_v4(),
                    });
                    journal.devices.sort_by(|a, b| a.id.cmp(&b.id));
                }
                AccessChange::Device(device.client.uuid.clone())
            }
            Update::Profile { profile, .. } => {
                journal.profile = profile;
                AccessChange::Profile
            }
            Update::RevokeAll { .. } => {
                journal.devices.clear();
                event = Some((Outcome::RevokedAll, None));
                AccessChange::All
            }
        };
        journal.advance()?;
        live.retain(&journal);
        journal.save(&self.path)?;
        // A failed save or revision conflict must never look like a committed change.
        for binding in removed {
            self.state
                .history
                .record(Outcome::Revoked, Some(binding), None);
        }
        if let Some((kind, binding)) = event {
            self.state.history.record(kind, binding, None);
        }
        Ok((build_snapshot(&journal, &resolved, &self.state), change))
    }

    #[cfg(test)]
    /// The effective grant for one current client. Ineligible or disabled devices always get the
    /// denied default; this never creates, modifies or authorizes live access.
    pub fn grant(&self, client: &Client) -> Result<Grant, AccessError> {
        let _guard = self.lock();
        let journal = Journal::load(&self.path)?;
        if !client.enabled {
            return Ok(Grant::default());
        }
        let Some((_, id)) = device_identity(client) else {
            return Ok(Grant::default());
        };
        Ok(journal.grant(&id))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LiveGrants> {
        self.state
            .live
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

fn profile_state(path: &Path) -> Arc<ProfileState> {
    type ProfileLocks = Mutex<HashMap<PathBuf, Arc<ProfileState>>>;
    static LOCKS: OnceLock<ProfileLocks> = OnceLock::new();
    let key = std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .unwrap_or_else(|_| path.to_path_buf());
    let table = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut table = table.lock().unwrap_or_else(|error| error.into_inner());
    Arc::clone(table.entry(key).or_default())
}

struct Resolved<'a> {
    id: String,
    client: &'a Client,
}

fn resolve_clients(clients: &[Client]) -> Result<Vec<Resolved<'_>>, AccessError> {
    if clients.len() > MAX_DEVICES * 4 {
        return Err(AccessError::Invalid);
    }
    let mut uuid_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for client in clients {
        *uuid_counts.entry(client.uuid.as_str()).or_default() += 1;
    }
    let parsed: Vec<Option<(Vec<u8>, String)>> = clients.iter().map(device_identity).collect();
    let mut cert_counts: BTreeMap<Vec<u8>, usize> = BTreeMap::new();
    let mut id_counts: BTreeMap<String, usize> = BTreeMap::new();
    for parsed in parsed.iter().flatten() {
        *cert_counts.entry(parsed.0.clone()).or_default() += 1;
        *id_counts.entry(parsed.1.clone()).or_default() += 1;
    }
    let resolved: Vec<Resolved<'_>> = clients
        .iter()
        .zip(parsed)
        .filter_map(|(client, parsed)| {
            let (cert, id) = parsed?;
            if uuid_counts.get(client.uuid.as_str()) == Some(&1)
                && cert_counts.get(&cert) == Some(&1)
                && id_counts.get(&id) == Some(&1)
            {
                Some(Resolved { id, client })
            } else {
                None
            }
        })
        .collect();
    if resolved.len() > MAX_DEVICES {
        return Err(AccessError::Invalid);
    }
    Ok(resolved)
}

fn valid_uuid(uuid: &str) -> bool {
    !uuid.is_empty()
        && uuid.len() <= 256
        && uuid.trim() == uuid
        && !uuid.contains('#')
        && !uuid.chars().any(char::is_control)
}

fn valid_device_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn device_identity(client: &Client) -> Option<(Vec<u8>, String)> {
    if !valid_uuid(&client.uuid)
        || client.is_webrtc()
        || client.webrtc().is_some()
        || client.extra.contains_key("webrtc")
        || client.console().is_some()
    {
        return None;
    }
    let cert = client.cert.as_str();
    if cert.trim().is_empty() || cert.matches("BEGIN CERTIFICATE").count() != 1 {
        return None;
    }
    let der = crypto::certificate_der(cert).ok()?;
    crypto::verify_pairing_certificate(cert).ok()?;
    let id = binding_key(client, &der)?;
    Some((der, id))
}

fn binding_key(client: &Client, der: &[u8]) -> Option<String> {
    let binding = match client.extra.get(BINDING_KEY) {
        None => None,
        Some(value) => Some(uuid::Uuid::parse_str(value.as_str()?).ok()?),
    };
    Some(device_id(&client.uuid, der, binding))
}

fn device_id(uuid: &str, cert_der: &[u8], binding: Option<uuid::Uuid>) -> String {
    let mut hash = Sha256::new();
    hash.update(b"rubylight-workstation-device-v1\0");
    hash.update((uuid.len() as u64).to_be_bytes());
    hash.update(uuid.as_bytes());
    hash.update((cert_der.len() as u64).to_be_bytes());
    hash.update(cert_der);
    if let Some(binding) = binding {
        hash.update(binding.as_bytes());
    }
    hex::encode(hash.finalize())
}

fn build_snapshot(journal: &Journal, resolved: &[Resolved<'_>], state: &ProfileState) -> Snapshot {
    let devices = resolved
        .iter()
        .map(|device| Device {
            id: device.id.clone(),
            name: device.client.name.clone(),
            enabled: device.client.enabled,
            grant: if device.client.enabled {
                journal.grant(&device.id)
            } else {
                Grant::default()
            },
        })
        .collect();
    Snapshot {
        activity: state.history.recent(resolved),
        emergency: state.switch.status(),
        revision: journal.revision,
        profile: journal.profile,
        devices,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    fn client(uuid: &str, name: &str) -> Client {
        let cert = match uuid {
            "peer-uuid" => crate::test_cert(1),
            _ => crate::test_cert(0),
        };
        Client {
            name: name.to_owned(),
            cert,
            uuid: uuid.to_owned(),
            perm: 0,
            enabled: true,
            extra: BTreeMap::new(),
        }
    }

    fn device_id_of(store: &AccessStore, client: &Client) -> String {
        let snapshot = store.snapshot(std::slice::from_ref(client)).unwrap();
        snapshot.devices[0].id.clone()
    }

    fn grant_update(revision: u64, id: &str, grant: Grant) -> Update {
        Update::Grant {
            expected_revision: revision,
            id: id.to_owned(),
            grant,
        }
    }

    #[test]
    fn defaults_are_lazy_and_strict_serde_is_tagged_snake_case() {
        let dir = tempfile::tempdir().unwrap();
        let store = AccessStore::new(dir.path());
        assert!(!path(dir.path()).exists());
        let snapshot = store.snapshot(&[]).unwrap();
        assert_eq!(snapshot.revision, 0);
        assert_eq!(snapshot.profile, Profile::Balanced);
        assert!(snapshot.devices.is_empty());
        assert!(!path(dir.path()).exists());
        assert_eq!(
            Grant::default(),
            Grant {
                view: false,
                ..Grant::default()
            }
        );
        assert!(Grant::view_only().view);
        assert!(!Grant::view_only().control);

        assert_eq!(
            serde_json::to_string(&Profile::ProtectLocalGaming).unwrap(),
            "\"protect_local_gaming\""
        );
        assert_eq!(
            serde_json::to_string(&Profile::WorkstationPriority).unwrap(),
            "\"workstation_priority\""
        );
        assert_eq!(
            serde_json::from_str::<Profile>("\"balanced\"").unwrap(),
            Profile::Balanced
        );
        assert!(serde_json::from_str::<Profile>("\"custom\"").is_err());

        let update = Update::Grant {
            expected_revision: 4,
            id: "a".repeat(64),
            grant: Grant::view_only(),
        };
        let value = serde_json::to_value(&update).unwrap();
        assert_eq!(value["op"], "grant");
        assert_eq!(value["expected_revision"], 4);
        assert_eq!(serde_json::from_value::<Update>(value).unwrap(), update);
        assert!(
            serde_json::from_value::<Update>(
                json!({"op":"revoke_all","expected_revision":1,"extra":true})
            )
            .is_err()
        );
        assert!(serde_json::from_value::<Update>(json!({"op":"unknown"})).is_err());
        assert!(serde_json::from_value::<Grant>(json!({"view":true,"unknown":false})).is_err());
        let mut missing = serde_json::to_value(Grant::default()).unwrap();
        missing.as_object_mut().unwrap().remove("view");
        assert!(serde_json::from_value::<Grant>(missing).is_err());
    }

    #[test]
    fn grant_profile_cas_persist_and_revoke_all() {
        let dir = tempfile::tempdir().unwrap();
        let store = AccessStore::new(dir.path());
        let device = client("laptop-uuid", "Laptop");
        let id = device_id_of(&store, &device);

        let snapshot = store
            .update(
                std::slice::from_ref(&device),
                grant_update(0, &id, Grant::view_only()),
            )
            .unwrap();
        assert_eq!(snapshot.revision, 1);
        assert_eq!(snapshot.devices.len(), 1);
        assert_eq!(snapshot.devices[0].grant, Grant::view_only());
        assert_eq!(store.grant(&device).unwrap(), Grant::view_only());

        // Persisted separately from game permissions and reloaded by a fresh store.
        let reloaded = AccessStore::new(dir.path());
        assert_eq!(
            reloaded
                .snapshot(std::slice::from_ref(&device))
                .unwrap()
                .devices[0]
                .grant,
            Grant::view_only()
        );
        assert_eq!(reloaded.grant(&device).unwrap(), Grant::view_only());

        // Stale revision conflicts without changing the journal.
        let before = std::fs::read(path(dir.path())).unwrap();
        assert_eq!(
            reloaded.update(
                std::slice::from_ref(&device),
                Update::RevokeAll {
                    expected_revision: 0
                }
            ),
            Err(AccessError::Conflict)
        );
        assert_eq!(std::fs::read(path(dir.path())).unwrap(), before);

        // Profile changes are CAS versioned and survive RevokeAll.
        let snapshot = reloaded
            .update(
                std::slice::from_ref(&device),
                Update::Profile {
                    expected_revision: 1,
                    profile: Profile::WorkstationPriority,
                },
            )
            .unwrap();
        assert_eq!(snapshot.revision, 2);
        assert_eq!(snapshot.profile, Profile::WorkstationPriority);
        let snapshot = reloaded
            .update(
                std::slice::from_ref(&device),
                Update::RevokeAll {
                    expected_revision: 2,
                },
            )
            .unwrap();
        assert_eq!(snapshot.revision, 3);
        assert_eq!(snapshot.profile, Profile::WorkstationPriority);
        assert_eq!(snapshot.devices[0].grant, Grant::default());
        assert_eq!(reloaded.grant(&device).unwrap(), Grant::default());
    }

    #[test]
    fn dependency_rules_reject_broadening_and_accept_safe_combinations() {
        let dir = tempfile::tempdir().unwrap();
        let store = AccessStore::new(dir.path());
        let device = client("device-uuid", "Device");
        let id = device_id_of(&store, &device);

        let invalid = [
            Grant {
                control: true,
                ..Grant::default()
            },
            Grant {
                view: true,
                terminal: true,
                ..Grant::default()
            },
            Grant {
                view: true,
                clipboard_read: true,
                ..Grant::default()
            },
            Grant {
                view: true,
                clipboard_write: true,
                ..Grant::default()
            },
            Grant {
                view: true,
                files_read: true,
                ..Grant::default()
            },
            Grant {
                view: true,
                files_write: true,
                ..Grant::default()
            },
            Grant {
                view: true,
                playback: true,
                ..Grant::default()
            },
            Grant {
                view: true,
                microphone: true,
                ..Grant::default()
            },
            Grant {
                view: true,
                webcam: true,
                ..Grant::default()
            },
            Grant {
                view: true,
                printer: true,
                ..Grant::default()
            },
            Grant {
                view: true,
                usb: true,
                ..Grant::default()
            },
            Grant {
                view: true,
                tablet: true,
                ..Grant::default()
            },
            Grant {
                wan: true,
                ..Grant::default()
            },
            Grant {
                view: true,
                notifications: true,
                ..Grant::default()
            },
            Grant {
                require_approval: true,
                ..Grant::default()
            },
        ];
        for grant in invalid {
            assert_eq!(
                store.update(std::slice::from_ref(&device), grant_update(0, &id, grant)),
                Err(AccessError::Invalid)
            );
            assert_eq!(
                store
                    .snapshot(std::slice::from_ref(&device))
                    .unwrap()
                    .revision,
                0
            );
            assert!(!path(dir.path()).exists());
        }

        let full = Grant {
            view: true,
            control: true,
            wan: true,
            terminal: true,
            clipboard_read: true,
            clipboard_write: true,
            files_read: true,
            files_write: true,
            playback: true,
            microphone: true,
            webcam: true,
            printer: true,
            usb: true,
            tablet: true,
            security_key: true,
            notifications: true,
            require_approval: true,
        };
        let snapshot = store
            .update(std::slice::from_ref(&device), grant_update(0, &id, full))
            .unwrap();
        assert_eq!(snapshot.revision, 1);
        assert_eq!(snapshot.devices[0].grant, full);
        let updated = store
            .update(
                std::slice::from_ref(&device),
                grant_update(
                    1,
                    &id,
                    Grant {
                        view: true,
                        wan: true,
                        require_approval: true,
                        ..Grant::default()
                    },
                ),
            )
            .unwrap();
        assert_eq!(updated.revision, 2);
        assert!(updated.devices[0].grant.wan);
        assert!(!updated.devices[0].grant.control);
    }

    #[test]
    fn only_unique_enabled_certificate_devices_are_exposed_or_granted() {
        let dir = tempfile::tempdir().unwrap();
        let store = AccessStore::new(dir.path());
        let device = client("valid-uuid", "Valid");
        let id = device_id_of(&store, &device);

        let mut browser =
            Client::paired_over_webrtc("Browser".to_owned(), &"01".repeat(16), &"02".repeat(32));
        browser.uuid = "browser-uuid".to_owned();
        let mut broken = device.clone();
        broken.uuid = "broken-uuid".to_owned();
        broken.cert = "not a certificate".to_owned();
        let second_screen = device.clone().second_screen();
        assert!(second_screen.uuid.contains('#'));
        let mut disabled = device.clone();
        disabled.enabled = false;

        let snapshot = store
            .snapshot(&[
                device.clone(),
                browser.clone(),
                broken.clone(),
                second_screen.clone(),
            ])
            .unwrap();
        assert_eq!(
            snapshot
                .devices
                .iter()
                .map(|d| (d.id.as_str(), d.enabled))
                .collect::<Vec<_>>(),
            vec![(id.as_str(), true)]
        );
        assert!(snapshot.devices.iter().all(|d| d.grant == Grant::default()));
        store.reconcile(std::slice::from_ref(&disabled)).unwrap();
        let disabled_snapshot = store.snapshot(&[disabled.clone()]).unwrap();
        assert_eq!(disabled_snapshot.devices.len(), 1);
        assert_eq!(disabled_snapshot.devices[0].id, id);
        assert!(!disabled_snapshot.devices[0].enabled);
        assert_eq!(disabled_snapshot.devices[0].grant, Grant::default());

        // Disabled, browser, broken and second-screen identities cannot acquire rights.
        for (eligible_id, target) in [
            (&id, &disabled),
            (&id, &browser),
            (&id, &broken),
            (&id, &second_screen),
        ] {
            assert_eq!(
                store.update(
                    std::slice::from_ref(target),
                    grant_update(0, eligible_id, Grant::view_only())
                ),
                Err(AccessError::Conflict)
            );
        }
        assert_eq!(store.grant(&disabled).unwrap(), Grant::default());
        assert_eq!(store.grant(&browser).unwrap(), Grant::default());
        assert_eq!(store.grant(&broken).unwrap(), Grant::default());
        assert_eq!(store.grant(&second_screen).unwrap(), Grant::default());

        // Duplicate UUID and duplicate certificate identities collide and both are excluded.
        let duplicate_same = vec![device.clone(), device.clone()];
        assert!(store.snapshot(&duplicate_same).unwrap().devices.is_empty());
        let mut same_uuid = device.clone();
        same_uuid.cert = crate::test_cert(1);
        assert!(
            store
                .snapshot(&[device.clone(), same_uuid])
                .unwrap()
                .devices
                .is_empty()
        );
        let mut same_cert = device.clone();
        same_cert.uuid = "other-uuid".to_owned();
        assert!(
            store
                .snapshot(&[device.clone(), same_cert])
                .unwrap()
                .devices
                .is_empty()
        );
        assert_eq!(
            store.update(
                &[device.clone(), device.clone()],
                grant_update(0, &id, Grant::view_only())
            ),
            Err(AccessError::Conflict)
        );

        // The id is independent of name and game permissions, and no secret or cert is stored.
        let mut renamed = device.clone();
        renamed.name = "Renamed".to_owned();
        renamed.perm = u32::MAX;
        let snapshot = store
            .update(
                std::slice::from_ref(&renamed),
                grant_update(0, &id, Grant::view_only()),
            )
            .unwrap();
        assert_eq!(snapshot.devices[0].id, id);
        assert_eq!(snapshot.devices[0].name, "Renamed");
        assert_eq!(snapshot.devices[0].grant, Grant::view_only());
        let raw = std::fs::read_to_string(path(dir.path())).unwrap();
        assert!(raw.contains(&id));
        assert!(!raw.contains("valid-uuid"));
        assert!(!raw.contains("BEGIN CERTIFICATE"));
        assert!(!raw.contains("PRIVATE KEY"));
        let exposed = serde_json::to_string(&snapshot).unwrap();
        assert!(!exposed.contains("valid-uuid"));
        assert!(!exposed.contains("BEGIN CERTIFICATE"));
    }

    #[test]
    fn reenable_never_recovers_an_unpruned_grant_or_cached_client() {
        use super::super::AccessPath;
        let dir = tempfile::tempdir().unwrap();
        let store = AccessStore::new(dir.path());
        let mut old = client("device", "Device");
        old.perm = crate::native::VIEW;
        let old_id = device_id_of(&store, &old);
        let grant = Grant {
            control: true,
            ..Grant::view_only()
        };
        store
            .update(std::slice::from_ref(&old), grant_update(0, &old_id, grant))
            .unwrap();
        let controller = |paired: &Client, caller: &Client| {
            store
                .control_evidence(std::slice::from_ref(paired), caller, AccessPath::Lan)
                .is_some()
        };
        assert!(controller(&old, &old));
        // Simulate an interrupted disable. There is deliberately no reconcile.
        let mut current = old.clone();
        current.enabled = false;
        assert!(!controller(&current, &old));
        current.enabled = true;
        renew_binding(&mut current);
        let new_id = device_id_of(&store, &current);
        assert_ne!(old_id, new_id);
        assert!(!controller(&current, &old));
        assert!(!controller(&current, &current));
        assert_eq!(
            store.update(
                std::slice::from_ref(&current),
                grant_update(1, &old_id, grant)
            ),
            Err(AccessError::Conflict)
        );
        store
            .update(
                std::slice::from_ref(&current),
                grant_update(1, &new_id, grant),
            )
            .unwrap();
        assert!(controller(&current, &current));
        assert!(!controller(&current, &old));
        current
            .extra
            .insert(BINDING_KEY.into(), serde_json::Value::Null);
        assert!(!controller(&current, &current));
    }

    #[test]
    fn stale_first_grant_needs_a_refresh_even_when_the_journal_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let store = AccessStore::new(dir.path());
        let mut device = client("new", "New");
        let id = device_id_of(&store, &device);
        let submit = |clients: &[Client], key: &str| {
            store.update_with_target(clients, grant_update(0, key, Grant::view_only()))
        };
        assert_eq!(submit(&[], "malformed"), Err(AccessError::Invalid));
        let check_stale = |clients: &[Client]| {
            store.reconcile(clients).unwrap();
            let before = store.snapshot(clients).unwrap();
            assert_eq!(before.revision, 0);
            assert_eq!(submit(clients, &id), Err(AccessError::Conflict));
            assert_eq!(store.snapshot(clients).unwrap(), before);
        };
        check_stale(&[]);
        device.enabled = false;
        check_stale(std::slice::from_ref(&device));
        device.enabled = true;
        renew_binding(&mut device);
        let clients = std::slice::from_ref(&device);
        check_stale(clients);
        let (saved, _) = submit(clients, &device_id_of(&store, &device)).unwrap();
        assert_eq!(saved.revision, 1);
        assert_eq!(saved.devices[0].grant, Grant::view_only());
        assert_eq!(saved.activity.len(), 1);
    }

    #[test]
    fn unpair_disable_and_certificate_changes_never_inherit_a_grant() {
        let dir = tempfile::tempdir().unwrap();
        let store = AccessStore::new(dir.path());
        let device = client("device-uuid", "Device");
        let id = device_id_of(&store, &device);
        store
            .update(
                std::slice::from_ref(&device),
                grant_update(0, &id, Grant::view_only()),
            )
            .unwrap();

        // Unpairing prunes the stored grant; re-pairing the same identity starts denied.
        assert!(store.snapshot(&[]).unwrap().devices.is_empty());
        assert_eq!(
            store.grant(&device).unwrap(),
            Grant::view_only(),
            "GET never mutates access"
        );
        let same_cert = Client {
            uuid: "another".into(),
            ..device.clone()
        };
        let mut active = device.clone();
        active.perm = crate::native::VIEW;
        assert!(
            store
                .control_evidence(
                    &[active.clone(), same_cert],
                    &active,
                    super::super::AccessPath::Lan
                )
                .is_none()
        );
        assert!(
            store
                .control_evidence(
                    std::slice::from_ref(&active),
                    &active,
                    super::super::AccessPath::Lan
                )
                .is_none(),
            "view-only is never control"
        );
        store.reconcile(&[]).unwrap();
        assert_eq!(
            store.update_with_target(&[], grant_update(1, &id, Grant::view_only())),
            Err(AccessError::Conflict),
            "a stale revision takes priority over a vanished device"
        );
        assert_eq!(
            store.update(
                std::slice::from_ref(&device),
                grant_update(1, &id, Grant::view_only())
            ),
            Err(AccessError::Conflict)
        );
        let re_paired = store.snapshot(std::slice::from_ref(&device)).unwrap();
        assert_eq!(re_paired.devices[0].id, id);
        assert_eq!(re_paired.devices[0].grant, Grant::default());
        assert_eq!(store.grant(&device).unwrap(), Grant::default());

        store
            .update(
                std::slice::from_ref(&device),
                grant_update(re_paired.revision, &id, Grant::view_only()),
            )
            .unwrap();

        // Changing the certificate keeps the UUID but changes the digest and prunes the old id.
        let mut re_certified = device.clone();
        re_certified.cert = crate::test_cert(1);
        store
            .reconcile(std::slice::from_ref(&re_certified))
            .unwrap();
        let changed = store.snapshot(std::slice::from_ref(&re_certified)).unwrap();
        assert_eq!(changed.devices.len(), 1);
        assert_ne!(changed.devices[0].id, id);
        assert_eq!(changed.devices[0].grant, Grant::default());
        assert_eq!(store.grant(&re_certified).unwrap(), Grant::default());
        assert_eq!(store.grant(&device).unwrap(), Grant::default());

        // Disabling removes stored rights and re-enabling requires an explicit new grant.
        let current_id = changed.devices[0].id.clone();
        let revision = changed.revision;
        let granted = store
            .update(
                std::slice::from_ref(&re_certified),
                grant_update(revision, &current_id, Grant::view_only()),
            )
            .unwrap();
        assert_eq!(granted.devices[0].grant, Grant::view_only());
        let mut disabled = re_certified.clone();
        disabled.enabled = false;
        store.reconcile(std::slice::from_ref(&disabled)).unwrap();
        let disabled_snapshot = store.snapshot(std::slice::from_ref(&disabled)).unwrap();
        assert!(!disabled_snapshot.devices[0].enabled);
        assert_eq!(disabled_snapshot.devices[0].grant, Grant::default());
        let re_enabled = store.snapshot(std::slice::from_ref(&re_certified)).unwrap();
        assert_eq!(re_enabled.devices[0].grant, Grant::default());
    }

    #[test]
    fn corrupt_or_unsupported_storage_is_unavailable_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let store = AccessStore::new(dir.path());
        let device = client("device-uuid", "Device");
        let id = device_id_of(&store, &device);

        let mut bad_grant = serde_json::to_value(Grant::view_only()).unwrap();
        bad_grant["control"] = json!(true);
        bad_grant["view"] = json!(false);
        let invalid_grant = serde_json::to_vec(&json!({
            "version": 1,
            "revision": 0,
            "profile": "balanced",
            "devices": [{"id": "a".repeat(64), "grant": bad_grant}],
        }))
        .unwrap();
        let future = serde_json::to_vec(&json!({
            "version": 2,
            "revision": 0,
            "profile": "balanced",
            "devices": [],
        }))
        .unwrap();
        let unknown_field = serde_json::to_vec(&json!({
            "version": 1,
            "revision": 0,
            "profile": "balanced",
            "devices": [],
            "extra": true,
        }))
        .unwrap();
        let duplicate_ids = serde_json::to_vec(&json!({
            "version": 1,
            "revision": 0,
            "profile": "balanced",
            "devices": [
                {"id": "a".repeat(64), "grant": Grant::default()},
                {"id": "a".repeat(64), "grant": Grant::default()},
            ],
        }))
        .unwrap();
        let corrupt = [
            b"not json".to_vec(),
            b"{".to_vec(),
            invalid_grant,
            future,
            unknown_field,
            duplicate_ids,
            vec![b' '; MAX_BYTES + 1],
        ];
        for bytes in corrupt {
            std::fs::create_dir_all(dir.path()).unwrap();
            std::fs::write(path(dir.path()), &bytes).unwrap();
            assert_eq!(
                store.snapshot(std::slice::from_ref(&device)),
                Err(AccessError::Unavailable)
            );
            assert_eq!(store.grant(&device), Err(AccessError::Unavailable));
            assert_eq!(
                store.update(
                    std::slice::from_ref(&device),
                    Update::RevokeAll {
                        expected_revision: 0
                    }
                ),
                Err(AccessError::Unavailable)
            );
            assert_eq!(
                store.update(
                    std::slice::from_ref(&device),
                    grant_update(0, &id, Grant::view_only())
                ),
                Err(AccessError::Unavailable)
            );
            assert_eq!(std::fs::read(path(dir.path())).unwrap(), bytes);
        }
    }

    #[test]
    fn concurrent_updates_serialize_and_only_one_wins_each_revision() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(AccessStore::new(dir.path()));
        let device = client("device-uuid", "Device");
        let id = device_id_of(&store, &device);

        let handles: Vec<_> = (0..8)
            .map(|_| {
                let store = Arc::clone(&store);
                let device = device.clone();
                let id = id.clone();
                std::thread::spawn(move || {
                    store.update(
                        std::slice::from_ref(&device),
                        grant_update(0, &id, Grant::view_only()),
                    )
                })
            })
            .collect();
        let results: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| **result == Err(AccessError::Conflict))
                .count(),
            7
        );
        let snapshot = store.snapshot(std::slice::from_ref(&device)).unwrap();
        assert_eq!(snapshot.revision, 1);
        assert_eq!(snapshot.devices[0].grant, Grant::view_only());

        // Separate store instances for the same profile share the same ordering.
        let other = AccessStore::new(dir.path());
        let snapshot = other.snapshot(std::slice::from_ref(&device)).unwrap();
        assert_eq!(snapshot.revision, 1);
        assert_eq!(snapshot.devices[0].grant, Grant::view_only());
    }

    #[test]
    fn viewer_evidence_accepts_view_only_and_strips_broad_rights() {
        use super::super::AccessPath::Lan;
        let dir = tempfile::tempdir().unwrap();
        let store = AccessStore::new(dir.path());
        let mut device = client("viewer-uuid", "Viewer");
        device.perm = crate::native::VIEW;
        let mut peer = client("peer-uuid", "Peer");
        peer.perm = crate::native::VIEW;
        let roster = [device.clone(), peer.clone()];
        let id = device_id_of(&store, &device);
        let view = || store.viewer_evidence(&roster, &device, Lan);

        assert!(view().is_none());

        store
            .update(&roster, grant_update(0, &id, Grant::view_only()))
            .unwrap();
        assert!(store.control_evidence(&roster, &device, Lan).is_none());
        let viewer = view().unwrap();
        assert_eq!(viewer.0.uuid, device.uuid);
        assert_eq!(viewer.0.device_key, id);
        assert_eq!(viewer.0.name, "Viewer");
        assert_eq!(viewer.0.profile, Profile::Balanced);
        assert_eq!(viewer.0.path, Lan);
        assert_eq!(viewer.0.grant, Grant::view_only());
        assert!(viewer.0.layout_owners.is_none());
        assert!(viewer.0.current());
        let again = view().unwrap();
        assert!(viewer == again);
        assert!(viewer.0.same_grant(&again.0));
        assert!(viewer.0.same_profile(&again.0));

        let mut renamed = device.clone();
        renamed.name = "Desk Viewer".to_owned();
        let labeled = store
            .viewer_evidence(std::slice::from_ref(&renamed), &device, Lan)
            .unwrap();
        assert_eq!(labeled.0.name, "Desk Viewer");
        assert!(viewer.0.same_grant(&labeled.0));

        let full = Grant {
            view: true,
            control: true,
            wan: true,
            terminal: true,
            clipboard_read: true,
            clipboard_write: true,
            files_read: true,
            files_write: true,
            playback: true,
            microphone: true,
            webcam: true,
            printer: true,
            usb: true,
            tablet: true,
            security_key: true,
            notifications: true,
            require_approval: true,
        };
        store.update(&roster, grant_update(1, &id, full)).unwrap();
        let controller = store.control_evidence(&roster, &device, Lan).unwrap();
        assert_eq!(controller.grant, full);
        assert_eq!(
            controller.layout_owners.as_ref().map(BTreeSet::len),
            Some(2)
        );
        let reduced = view().unwrap();
        assert_eq!(
            reduced.0.grant,
            Grant {
                require_approval: true,
                ..Grant::view_only()
            }
        );
        assert!(reduced.0.layout_owners.is_none());
        assert!(reduced.0.current());
        assert!(reduced.0.same_profile(&controller));
        assert!(!reduced.0.same_grant(&controller));
        assert_eq!(reduced.0.grant_id, controller.grant_id);
        assert_eq!(reduced.0.device_key, controller.device_key);
        assert_eq!(reduced.0.uuid, controller.uuid);
        assert_eq!(reduced.0.name, controller.name);
        assert_eq!(reduced.0.profile, controller.profile);

        store
            .update(
                &roster,
                grant_update(
                    2,
                    &id,
                    Grant {
                        require_approval: false,
                        ..full
                    },
                ),
            )
            .unwrap();
        let unattended = view().unwrap();
        assert_eq!(unattended.0.grant, Grant::view_only());
        assert!(unattended.0.layout_owners.is_none());
    }

    #[test]
    fn viewer_choices_hide_ineligible_pairs_and_expire_with_the_exact_grant() {
        use super::super::AccessPath::{Lan, Wan};
        let dir = tempfile::tempdir().unwrap();
        let store = AccessStore::new(dir.path());
        let mut device = client("viewer-uuid", "Viewer");
        device.perm = crate::native::VIEW;
        let mut peer = client("peer-uuid", "Peer");
        peer.perm = crate::native::VIEW;
        let roster = [device.clone(), peer];
        let key = device_id_of(&store, &device);
        let saved = Grant {
            wan: true,
            ..Grant::view_only()
        };
        assert!(store.viewer_candidates(&roster).unwrap().is_empty());
        store.update(&roster, grant_update(0, &key, saved)).unwrap();
        let choices = store.viewer_candidates(&roster).unwrap();
        assert_eq!(choices.len(), 1);
        let selected = &choices[0];
        assert_eq!(selected.name(), "Viewer");
        assert_eq!(selected.device_key(), key);
        assert_ne!(selected.handle("a"), key);
        assert_ne!(selected.handle("a"), selected.handle("b"));
        let lan = store.viewer_evidence(&roster, &device, Lan).unwrap();
        assert!(selected.matches(&lan));
        assert!(selected.matches(&store.viewer_evidence(&roster, &device, Wan).unwrap()));
        for disabled in [true, false] {
            let mut denied = device.clone();
            if disabled {
                denied.enabled = false;
            } else {
                denied.perm = 0;
            }
            assert!(store.viewer_candidates(&[denied]).unwrap().is_empty());
        }
        let mut alias = device.clone();
        alias.uuid = "alias".into();
        alias.extra.insert("webrtc".into(), json!(true));
        assert!(
            store
                .viewer_candidates(&[device.clone(), alias])
                .unwrap()
                .is_empty()
        );
        store.update(&roster, grant_update(1, &key, saved)).unwrap();
        let renewed = store.viewer_evidence(&roster, &device, Lan).unwrap();
        assert!(!selected.current());
        assert!(!selected.matches(&lan));
        assert!(!selected.matches(&renewed));
        let next = store.viewer_candidates(&roster).unwrap().remove(0);
        assert_ne!(selected.handle("a"), next.handle("a"));
        assert!(next.matches(&renewed));
    }

    #[test]
    fn viewer_evidence_enforces_wan_disabled_malformed_and_duplicate_rules() {
        use super::super::AccessPath;
        let dir = tempfile::tempdir().unwrap();
        let store = AccessStore::new(dir.path());
        let mut device = client("viewer-uuid", "Viewer");
        device.perm = crate::native::VIEW;
        let id = device_id_of(&store, &device);
        let roster = std::slice::from_ref(&device);
        let view = |path| store.viewer_evidence(roster, &device, path);

        store
            .update(roster, grant_update(0, &id, Grant::view_only()))
            .unwrap();
        assert!(view(AccessPath::Lan).is_some());
        assert!(view(AccessPath::Wan).is_none());

        let wan_view = Grant {
            wan: true,
            require_approval: true,
            ..Grant::view_only()
        };
        store
            .update(roster, grant_update(1, &id, wan_view))
            .unwrap();
        let lan = view(AccessPath::Lan).unwrap();
        let wan = view(AccessPath::Wan).unwrap();
        assert_eq!(lan.0.path, AccessPath::Lan);
        assert_eq!(
            lan.0.grant,
            Grant {
                require_approval: true,
                ..Grant::view_only()
            }
        );
        assert_eq!(wan.0.path, AccessPath::Wan);
        assert_eq!(wan.0.grant, wan_view);
        assert!(lan.0.same_profile(&wan.0));
        assert!(!lan.0.same_grant(&wan.0));
        assert!(lan != wan);
        assert!(
            store
                .control_evidence(roster, &device, AccessPath::Wan)
                .is_none()
        );

        let disabled = Client {
            enabled: false,
            ..device.clone()
        };
        let no_view = Client {
            perm: 0,
            ..device.clone()
        };
        let mut browser =
            Client::paired_over_webrtc("Browser".to_owned(), &"01".repeat(16), &"02".repeat(32));
        browser.perm = crate::native::VIEW;
        let mut with_webrtc = device.clone();
        with_webrtc.extra.insert("webrtc".into(), json!({}));
        let second_screen = device.clone().second_screen();
        let broken_cert = Client {
            cert: "not a certificate".to_owned(),
            ..device.clone()
        };
        let mut bad_binding = device.clone();
        bad_binding
            .extra
            .insert(BINDING_KEY.into(), serde_json::Value::Null);
        let same_cert = Client {
            uuid: "other-uuid".to_owned(),
            ..device.clone()
        };

        for (paired, caller) in [
            (vec![disabled.clone()], &device),
            (vec![disabled.clone()], &disabled),
            (vec![device.clone()], &disabled),
            (vec![no_view.clone()], &device),
            (vec![device.clone()], &no_view),
            (vec![browser.clone()], &browser),
            (vec![with_webrtc.clone()], &device),
            (vec![with_webrtc.clone()], &with_webrtc),
            (vec![second_screen.clone()], &second_screen),
            (vec![broken_cert.clone()], &broken_cert),
            (vec![broken_cert.clone()], &device),
            (vec![bad_binding.clone()], &bad_binding),
            (vec![bad_binding.clone()], &device),
            (vec![device.clone(), device.clone()], &device),
            (vec![device.clone(), same_cert], &device),
        ] {
            assert!(
                store
                    .viewer_evidence(&paired, caller, AccessPath::Lan)
                    .is_none()
            );
        }

        std::fs::write(path(dir.path()), b"{").unwrap();
        assert!(view(AccessPath::Lan).is_none());
        assert!(!lan.0.current());
        assert!(!wan.0.current());
    }

    #[test]
    fn viewer_evidence_tracks_replacement_profiles_and_unrecoverable_old_evidence() {
        use super::super::AccessPath;
        let dir = tempfile::tempdir().unwrap();
        let store = AccessStore::new(dir.path());
        let mut device = client("viewer-uuid", "Viewer");
        device.perm = crate::native::VIEW;
        let id = device_id_of(&store, &device);
        let roster = std::slice::from_ref(&device);
        let view = || store.viewer_evidence(roster, &device, AccessPath::Lan);

        store
            .update(roster, grant_update(0, &id, Grant::view_only()))
            .unwrap();
        let v1 = view().unwrap();
        assert!(v1.0.current());

        // Profile preference changes keep the live grant valid.
        store
            .update(
                roster,
                Update::Profile {
                    expected_revision: 1,
                    profile: Profile::WorkstationPriority,
                },
            )
            .unwrap();
        assert!(v1.0.current());
        let after_profile = view().unwrap();
        assert_eq!(after_profile.0.profile, Profile::WorkstationPriority);
        assert!(v1.0.same_grant(&after_profile.0));
        assert!(v1.0.same_profile(&after_profile.0));

        // Even a same-value grant replacement invalidates earlier evidence.
        store
            .update(roster, grant_update(2, &id, Grant::view_only()))
            .unwrap();
        assert!(!v1.0.current());
        let v2 = view().unwrap();
        assert!(v2.0.current());
        assert!(!v1.0.same_grant(&v2.0));
        assert!(v1 != v2);
        assert!(v1.0.same_profile(&v2.0));

        // Replacing with broader rights also replaces the live nonce/lifetime while staying view-only.
        store
            .update(
                roster,
                grant_update(
                    3,
                    &id,
                    Grant {
                        control: true,
                        terminal: true,
                        ..Grant::view_only()
                    },
                ),
            )
            .unwrap();
        assert!(!v2.0.current());
        let v3 = view().unwrap();
        assert!(v3.0.current());
        assert_eq!(v3.0.grant, Grant::view_only());
        assert!(!v2.0.same_grant(&v3.0));

        // Same profile via another handle shares authority; a separate profile never does.
        let same_profile_store = AccessStore::new(dir.path());
        let same_profile_viewer = same_profile_store
            .viewer_evidence(roster, &device, AccessPath::Lan)
            .unwrap();
        assert!(v3.0.same_profile(&same_profile_viewer.0));
        assert!(v3.0.same_grant(&same_profile_viewer.0));

        let other_dir = tempfile::tempdir().unwrap();
        let other_store = AccessStore::new(other_dir.path());
        let other_id = device_id_of(&other_store, &device);
        other_store
            .update(roster, grant_update(0, &other_id, Grant::view_only()))
            .unwrap();
        let other_viewer = other_store
            .viewer_evidence(roster, &device, AccessPath::Lan)
            .unwrap();
        assert!(other_viewer.0.current());
        assert!(!v3.0.same_profile(&other_viewer.0));
        assert!(!v3.0.same_grant(&other_viewer.0));
        assert!(v3 != other_viewer);

        // Revocation and re-granting never revive old evidence.
        store
            .update(
                roster,
                Update::RevokeAll {
                    expected_revision: 4,
                },
            )
            .unwrap();
        assert!(!v3.0.current());
        assert!(view().is_none());
        store
            .update(roster, grant_update(5, &id, Grant::view_only()))
            .unwrap();
        assert!(!v3.0.current());
        let v4 = view().unwrap();
        assert!(v4.0.current());
        assert!(!v3.0.same_grant(&v4.0));
        assert!(v3 != v4);

        // Interrupted disable + renew_binding without reconcile never recovers old grant or cached client.
        let mut renewed = device.clone();
        renewed.enabled = false;
        assert!(
            store
                .viewer_evidence(std::slice::from_ref(&renewed), &device, AccessPath::Lan)
                .is_none()
        );
        renewed.enabled = true;
        renew_binding(&mut renewed);
        assert!(
            store
                .viewer_evidence(std::slice::from_ref(&renewed), &device, AccessPath::Lan)
                .is_none()
        );
        assert!(
            store
                .viewer_evidence(std::slice::from_ref(&renewed), &renewed, AccessPath::Lan)
                .is_none()
        );
        let renewed_id = device_id_of(&store, &renewed);
        store
            .update(
                std::slice::from_ref(&renewed),
                grant_update(6, &renewed_id, Grant::view_only()),
            )
            .unwrap();
        assert!(!v4.0.current());
        assert!(
            store
                .viewer_evidence(std::slice::from_ref(&renewed), &renewed, AccessPath::Lan)
                .is_some()
        );
        assert!(
            store
                .viewer_evidence(std::slice::from_ref(&renewed), &device, AccessPath::Lan)
                .is_none()
        );
    }
}
