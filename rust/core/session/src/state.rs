//! The host's durable state: paired clients, credentials, apps and their
//! preparation commands, written atomically as JSON in the profile.
use anyhow::{Context, Result, bail};
use butterpollo_crypto::crypto;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    sync::{Arc, RwLock},
};

mod client;
mod profile;

pub use client::Client;
pub use profile::{App, Credentials, PrepCommand, ProfileFiles};

// Shared with the Windows service, which compiles the file itself.
#[path = "../../src/state/file.rs"]
mod file;
pub use file::{json_bytes, load_json};

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("state path has no parent")?;
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap().to_string_lossy(),
        uuid::Uuid::new_v4()
    ));
    file::write_through(&tmp, path, bytes)
}
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    atomic_write(path, &serde_json::to_vec_pretty(value)?)
}
fn default_permission() -> u32 {
    FIRST_DEVICE_PERMISSION
}
/// What the first device paired to a host may do: everything but file
/// transfer, which the administrator grants a device on its own.
pub const FIRST_DEVICE_PERMISSION: u32 = 0x07131f00;
/// The paired state's migrations, counted in `root.rubylight_state_version`.
/// 1: Upload files and Download files, which test builds gave the first
/// device with everything else, are taken back once.
/// 2: an "extended" layout learned from an "extended_primary" stream, which was
/// Windows or a game moving the primary, is dropped so the device follows the
/// host setting again.
const STATE_VERSION: u64 = 2;
/// What every later device may do until the administrator grants more: view only.
pub const LATER_DEVICE_PERMISSION: u32 = 0x03000000;
/// Permission bits, as in the console's permission table.
pub const LIST_APPS: u32 = 0x0100_0000;
pub const VIEW_STREAMS: u32 = 0x0200_0000;
pub const LAUNCH_APPS: u32 = 0x0400_0000;
/// Controllers, touch, pen, mouse and keyboard.
pub const ALL_INPUT: u32 = 0x0000_1f00;
/// "Play games": list, watch and launch apps, with every kind of input.
pub const PLAY_DEVICE_PERMISSION: u32 = LIST_APPS | VIEW_STREAMS | LAUNCH_APPS | ALL_INPUT;
/// The `extra` key of "Approve new devices" ([`Client::allows_pairing_approve`]).
pub const PAIRING_APPROVE_KEY: &str = "pairing_approve";
/// What follows a paired device's UUID in the UUID of its second screen (Nightjar's Dual screen
/// mode): the streams and requests of that screen are kept as those of a device of its own.
pub const SECOND_SCREEN_SUFFIX: &str = "#screen2";
/// The character a paired device's UUID never has: it starts [`SECOND_SCREEN_SUFFIX`], so no
/// pairing can name another device's second screen, or pass for a device by ending in it.
const RESERVED_UUID_CHARACTER: char = '#';
/// The paired device a stream's or request's UUID belongs to: the UUID without
/// [`SECOND_SCREEN_SUFFIX`]. A device's permissions, settings and pairing are looked up by this;
/// what belongs to one stream (its session, bitrate, clipboard) stays on the UUID itself.
pub fn device_uuid(uuid: &str) -> &str {
    uuid.strip_suffix(SECOND_SCREEN_SUFFIX).unwrap_or(uuid)
}
/// The UUID of `device`'s second screen.
pub fn second_screen_uuid(device: &str) -> String {
    format!("{}{SECOND_SCREEN_SUFFIX}", device_uuid(device))
}
/// The resolution a device with `remember_display_mode` keeps for its virtual display,
/// `WIDTHxHEIGHT`, from the last stream it was changed in Windows.
pub const REMEMBERED_RESOLUTION: &str = "remembered_resolution";
/// The Windows scale, in percent, a device with `remember_display_mode` keeps for its virtual
/// display, from the last stream it was changed in Windows.
pub const REMEMBERED_SCALE: &str = "remembered_scale";
/// The device settings each of its screens keeps for itself: its second screen's are stored
/// under [`screen_setting`] and are the only ones it reads ([`Client::second_screen`]).
pub const PER_SCREEN_SETTINGS: [&str; 2] = [REMEMBERED_RESOLUTION, REMEMBERED_SCALE];
/// The device setting naming the app or host layout (`virtual_display_layout`) a layout
/// learned from a stream replaced, so the learned one yields when that layout changes.
pub const LEARNED_OVER: &str = "virtual_display_layout_learned_over";
/// Set in the device settings when the user picked the device's layout in the console. Only
/// it protects a layout from being learned over: a layout saved before it existed, or one a
/// stream learned, stays learnable.
pub const SET_BY_USER: &str = "virtual_display_layout_set_by_user";
/// The key in the device record that holds `setting` of the screen `uuid` streams to.
pub fn screen_setting(uuid: &str, setting: &str) -> String {
    if uuid.ends_with(SECOND_SCREEN_SUFFIX) {
        format!("{setting}{SECOND_SCREEN_SUFFIX}")
    } else {
        setting.to_owned()
    }
}
/// The permissions the console's pairing access choice (`access`) grants a
/// later device: `play`, `view` or `all`. Empty means no choice, so the device
/// gets [`PairedState::new_device_permission`].
pub fn pairing_access(access: &str) -> Result<Option<u32>> {
    Ok(match access {
        "" => None,
        "play" => Some(PLAY_DEVICE_PERMISSION),
        "view" => Some(LATER_DEVICE_PERMISSION),
        "all" => Some(FIRST_DEVICE_PERMISSION),
        _ => bail!("access must be play, view or all"),
    })
}

/// Sunshine's and Apollo's property-tree writer stored an empty list or
/// object as "". Only the known containers are read back as empty, as in
/// Vibepollo; every other value is kept as it is.
fn empty_containers(root: &mut Value) {
    let list = |value: &mut Value| {
        if *value == "" {
            *value = json!([]);
        }
    };
    if let Some(devices) = root.get_mut("named_devices") {
        list(devices);
        for device in devices.as_array_mut().into_iter().flatten() {
            for key in ["do", "undo"] {
                if let Some(commands) = device.get_mut(key) {
                    list(commands);
                }
            }
            if let Some(overrides) = device.get_mut("config_overrides")
                && *overrides == ""
            {
                *overrides = json!({});
            }
        }
    }
    if let Some(devices) = root.get_mut("devices") {
        list(devices);
        for device in devices.as_array_mut().into_iter().flatten() {
            if let Some(certs) = device.get_mut("certs") {
                list(certs);
            }
        }
    }
}
type CertCache = RwLock<Vec<(String, Option<Vec<u8>>)>>;

pub struct PairedState {
    pub document: Value,
    pub clients: Vec<Client>,
    pub unique_id: String,
    skipped_clients: Vec<Value>,
    /// Orders the writes of this state and its clones (`snapshot`).
    saves: Arc<SaveOrder>,
    /// Cached decoded DER certificates matching `clients` to avoid per-request PEM parsing.
    certs: CertCache,
}

impl Clone for PairedState {
    fn clone(&self) -> Self {
        let cached = self.certs.read().unwrap().clone();
        Self {
            document: self.document.clone(),
            clients: self.clients.clone(),
            unique_id: self.unique_id.clone(),
            skipped_clients: self.skipped_clients.clone(),
            saves: Arc::clone(&self.saves),
            certs: RwLock::new(cached),
        }
    }
}
/// The revisions of a paired state handed out for saving, and the newest one written.
#[derive(Default)]
struct SaveOrder {
    taken: std::sync::atomic::AtomicU64,
    written: std::sync::Mutex<u64>,
}
/// A paired state as it was when taken, to write once the lock it was changed under is
/// released (`PairedState::snapshot`).
pub struct PairedSnapshot {
    state: PairedState,
    revision: u64,
}
impl PairedSnapshot {
    /// Writes the state unless one taken later is already on disk, which holds this one's
    /// changes too.
    pub fn save(&self, path: &Path) -> Result<()> {
        self.state.write_in_order(path, self.revision)
    }
}
fn quarantine_corrupt_file(
    path: &Path,
    backup: &Path,
    default: &Value,
    mut move_file: impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    if move_file(path, backup).is_err() {
        std::fs::copy(path, backup).with_context(|| {
            format!(
                "paired state {} is corrupt and could not be kept as {}",
                path.display(),
                backup.display()
            )
        })?;
        // Overwrite `path` so future PairedState::write calls never read back corrupt JSON.
        let bytes = serde_json::to_vec_pretty(default)?;
        if write_json(path, default).is_err() {
            std::fs::write(path, &bytes).with_context(|| {
                format!(
                    "paired state {} is corrupt and could not be replaced after backing up to {}",
                    path.display(),
                    backup.display()
                )
            })?;
        }
    }
    Ok(())
}

fn cache_entry(client: &Client) -> (String, Option<Vec<u8>>) {
    let der = if client.cert.trim().is_empty() {
        None
    } else {
        client.der().ok()
    };
    (client.cert.clone(), der)
}

fn build_cert_cache(clients: &[Client]) -> CertCache {
    RwLock::new(clients.iter().map(cache_entry).collect())
}
/// The paired-state document at `path`, recovering from a corrupt one the
/// way the desktop store recovers (`config/store.rs`): a file that is not
/// JSON at all (a hand edit or a truncation; atomic writes cannot tear one)
/// is renamed to `<path>.bad.<unix-seconds>`, a loud startup error names the
/// file and its backup, and the host starts with no paired devices instead
/// of not starting. The backup keeps every pairing for manual recovery.
/// Unreadable files and parseable-but-wrong documents stay errors, as do
/// credentials (`Credentials::load` keeps `load_json` strict: silently
/// resetting the console sign-in would lock its owner out).
fn load_paired_document(path: &Path, default: Value) -> Result<Value> {
    match load_json(path, default.clone()) {
        Ok(document) => Ok(document),
        Err(error) => {
            let bytes = std::fs::read(path)
                .with_context(|| format!("reading paired state {}", path.display()))?;
            let Some(json) = json_bytes(&bytes) else {
                return Ok(default);
            };
            if serde_json::from_slice::<Value>(json).is_ok() {
                return Err(error);
            }
            let millis = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            // Millisecond stamp plus a counter suffix: two corruptions inside one second
            // must never overwrite the earlier backup.
            let mut backup = path.with_file_name(format!("{name}.bad.{millis}"));
            let mut suffix = 0;
            while backup.exists() {
                suffix += 1;
                backup = path.with_file_name(format!("{name}.bad.{millis}.{suffix}"));
            }
            quarantine_corrupt_file(path, &backup, &default, |from, to| {
                std::fs::rename(from, to)
            })?;
            tracing::error!(
                path = %path.display(),
                backup = %backup.display(),
                error = %format!("{error:#}"),
                "paired state is corrupt: moved aside, starting with no paired devices; restore the backup file or re-pair devices"
            );
            Ok(default)
        }
    }
}

impl PairedState {
    fn default_document() -> Value {
        json!({"root":{"uniqueid":uuid::Uuid::new_v4().to_string(),"named_devices":[]}})
    }

    pub fn load(path: &Path) -> Result<Self> {
        Self::from_document(load_paired_document(path, Self::default_document())?)
    }

    /// Read-only load that never renames or modifies a corrupt file in place.
    /// Used when inspecting another host's profile during migration.
    pub fn load_strict(path: &Path) -> Result<Self> {
        Self::from_document(load_json(path, Self::default_document())?)
    }

    fn from_document(mut document: Value) -> Result<Self> {
        if !document.is_object() {
            bail!("paired state must be an object");
        }
        if document.get("root").is_none() {
            document["root"] = json!({});
        }
        let root = &mut document["root"];
        if !root.is_object() {
            bail!("paired state root must be an object");
        }
        empty_containers(root);
        let unique_id = match root.get("uniqueid") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            Some(_) => bail!("invalid persisted host identity"),
            None => {
                let s = uuid::Uuid::new_v4().to_string();
                root["uniqueid"] = Value::String(s.clone());
                s
            }
        };
        let mut skipped = Vec::new();
        let mut clients: Vec<Client> = match root.get("named_devices") {
            None => vec![],
            Some(v) => {
                let records = v.as_array().context("invalid paired client records")?;
                records.iter().filter_map(|record| {
                    match serde_json::from_value(record.clone()) {
                        Ok(client) => Some(client),
                        Err(error) => {
                            tracing::warn!(%error, "invalid paired device record; preserved but skipped");
                            skipped.push(record.clone());
                            None
                        }
                    }
                }).collect()
            }
        };
        // Old Sunshine stored a list of certificates per anonymous device.
        // Consume it once; otherwise a subsequent unpair would resurrect it.
        if let Some(devices) = root.get("devices").and_then(Value::as_array) {
            for device in devices {
                if let Some(certs) = device.get("certs").and_then(Value::as_array) {
                    for cert in certs {
                        let cert = cert.as_str().context("invalid legacy certificate")?;
                        if !clients.iter().any(|c| c.cert == cert) {
                            clients.push(Client {
                                name: "Imported client".into(),
                                cert: cert.into(),
                                uuid: uuid::Uuid::new_v4().to_string(),
                                perm: default_permission(),
                                enabled: true,
                                extra: BTreeMap::new(),
                            });
                        }
                    }
                }
            }
            root.as_object_mut().unwrap().remove("devices");
        }
        // Vibepollo appended a device again when it paired again, so an
        // imported profile can list one certificate twice. Keep the first
        // entry rather than refusing to start.
        let mut certs = HashSet::new();
        let mut ids = HashSet::new();
        let mut unique = Vec::with_capacity(clients.len());
        let mut webrtc_ids = HashSet::new();
        for mut c in clients {
            // An imported or edited record whose UUID could name another device's second
            // screen gets one of its own: it must never act as that device.
            if c.uuid.contains(RESERVED_UUID_CHARACTER) {
                tracing::warn!(
                    device = %c.name,
                    "paired device's UUID has a '#'; it gets a new one"
                );
                c.uuid = uuid::Uuid::new_v4().to_string();
            }
            // A WebRTC device has no certificate; it is known by its client ID.
            if c.is_webrtc() {
                let id = c.webrtc().map(|(id, _)| id.to_string()).unwrap_or_default();
                if !webrtc_ids.insert(id) {
                    // Two records with one client ID would be two owners of
                    // one secret; keep the first, and the second in the file.
                    tracing::warn!(
                        device = %c.name,
                        "WebRTC device repeats an earlier device's client ID; skipped"
                    );
                    skipped.push(serde_json::to_value(&c)?);
                    continue;
                }
                if !ids.insert(c.uuid.clone()) {
                    c.uuid = uuid::Uuid::new_v4().to_string();
                    ids.insert(c.uuid.clone());
                }
                if let Some(overrides) = c
                    .extra
                    .get_mut("config_overrides")
                    .and_then(Value::as_object_mut)
                {
                    butterpollo_config::config::migrate_overrides(overrides);
                }
                unique.push(c);
                continue;
            }
            // Such a device could never connect; it must not keep every
            // other device from loading.
            let der = match c.der() {
                Ok(der) => der,
                Err(error) => {
                    tracing::warn!(
                        device = %c.name,
                        error = %format!("{error:#}"),
                        "paired device has an unreadable certificate; skipped"
                    );
                    skipped.push(serde_json::to_value(&c)?);
                    continue;
                }
            };
            if !certs.insert(der) {
                continue;
            }
            if !ids.insert(c.uuid.clone()) {
                c.uuid = uuid::Uuid::new_v4().to_string();
                ids.insert(c.uuid.clone());
            }
            // A device's own settings, such as a ViGEmBus controller type,
            // take their current values; the host saves the state it loads.
            if let Some(overrides) = c
                .extra
                .get_mut("config_overrides")
                .and_then(Value::as_object_mut)
            {
                butterpollo_config::config::migrate_overrides(overrides);
            }
            unique.push(c);
        }
        let mut clients = unique;
        if clients.len() > 256 {
            bail!("too many paired clients");
        }
        let version = root
            .get("rubylight_state_version")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if version < 1 {
            for c in &mut clients {
                c.perm &= !(crate::native::FILE_UPLOAD | crate::native::FILE_DOWNLOAD);
            }
        }
        if version < 2 {
            // The virtual display's layout learned at the end of an "extended_primary"
            // stream was Windows or a game moving the primary back, not the user's choice
            // (issue #33): drop it so the device follows the host setting again instead of
            // keeping the demotion for every later stream.
            for c in &mut clients {
                let learned = c.extra.get(LEARNED_OVER).and_then(Value::as_str);
                let layout = c
                    .extra
                    .get("virtual_display_layout")
                    .and_then(Value::as_str);
                let chosen = c.extra.get(SET_BY_USER).and_then(Value::as_bool) == Some(true);
                if learned == Some("extended_primary") && layout == Some("extended") && !chosen {
                    tracing::info!(
                        device = %c.name,
                        "the \"extended\" layout a stream learned from \"extended_primary\" was Windows moving the primary; the device follows the host layout again"
                    );
                    c.extra.remove("virtual_display_layout");
                    c.extra.remove(LEARNED_OVER);
                }
            }
        }
        if version < STATE_VERSION {
            root["rubylight_state_version"] = json!(STATE_VERSION);
        }
        let certs = build_cert_cache(&clients);
        Ok(Self {
            document,
            clients,
            unique_id,
            skipped_clients: skipped,
            saves: Default::default(),
            certs,
        })
    }
    pub fn client_by_certificate(&self, der: &[u8]) -> Option<&Client> {
        let mut cache = self.certs.read().unwrap();
        let valid = cache.len() == self.clients.len()
            && cache
                .iter()
                .zip(&self.clients)
                .all(|((pem, _), c)| pem == &c.cert);
        if !valid {
            drop(cache);
            let mut write = self.certs.write().unwrap();
            let still_invalid = write.len() != self.clients.len()
                || write
                    .iter()
                    .zip(&self.clients)
                    .any(|((pem, _), c)| pem != &c.cert);
            if still_invalid {
                *write = self.clients.iter().map(cache_entry).collect();
            }
            drop(write);
            cache = self.certs.read().unwrap();
        }
        let mut found = None;
        for (c, (_, cached_der)) in self.clients.iter().zip(cache.iter()) {
            // An empty certificate (a WebRTC device) never matches a peer.
            if c.enabled
                && c.perm != 0
                && cached_der.as_deref().is_some_and(|b| crypto::equal(b, der))
            {
                if found.is_some() {
                    return None;
                }
                found = Some(c);
            }
        }
        found
    }
    /// A copy of the state to save after the lock it is guarded by is released, so readers do
    /// not wait for the disk. Take it under the lock the change was made under: snapshots and
    /// `save`s are written in the order they were taken, and an older one never replaces a
    /// newer one on disk.
    pub fn snapshot(&self) -> PairedSnapshot {
        PairedSnapshot {
            state: self.clone(),
            revision: self.next_revision(),
        }
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        self.write_in_order(path, self.next_revision())
    }
    fn next_revision(&self) -> u64 {
        self.saves
            .taken
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1
    }
    fn write_in_order(&self, path: &Path, revision: u64) -> Result<()> {
        let mut written = self
            .saves
            .written
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if revision <= *written {
            return Ok(());
        }
        self.write(path)?;
        *written = revision;
        Ok(())
    }
    fn write(&self, path: &Path) -> Result<()> {
        let mut d = self.document.clone();
        // The credentials CLI can replace these while the host is running.
        let latest = load_json(path, json!({}))?;
        for key in ["username", "password", "salt"] {
            if let Some(value) = latest.get(key) {
                d[key] = value.clone();
            } else {
                d.as_object_mut().unwrap().remove(key);
            }
        }
        d["root"]["uniqueid"] = json!(self.unique_id);
        let mut devices = self.skipped_clients.clone();
        devices.extend(
            self.clients
                .iter()
                .map(serde_json::to_value)
                .collect::<Result<Vec<_>, _>>()?,
        );
        d["root"]["named_devices"] = Value::Array(devices);
        write_json(path, &d)
    }
    /// Pair a device. A certificate that is already paired, as when Moonlight
    /// forgot this host and pairs again, keeps its entry, identity and
    /// permissions; only the name is updated. Refusing it left the device
    /// unable to pair until someone deleted it in the console.
    pub fn add(&mut self, path: &Path, client: Client) -> Result<()> {
        if client.uuid.contains(RESERVED_UUID_CHARACTER) {
            bail!("a paired device's UUID can't contain '#'");
        }
        let der = client.der()?;
        let mut next = self.clone();
        if let Some(existing) = next
            .clients
            .iter_mut()
            .find(|c| c.der().is_ok_and(|b| crypto::equal(&b, &der)))
        {
            existing.name = client.name;
        } else {
            if next.clients.len() >= 256 || next.clients.iter().any(|c| c.uuid == client.uuid) {
                bail!("duplicate client or paired client limit reached");
            }
            next.clients.push(client);
        }
        next.certs = build_cert_cache(&next.clients);
        next.save(path)?;
        *self = next;
        Ok(())
    }
    /// The WebRTC device with this client ID.
    pub fn webrtc_client(&self, client_id: &str) -> Option<&Client> {
        self.clients
            .iter()
            .find(|c| c.is_webrtc() && c.webrtc().is_some_and(|(id, _)| id == client_id))
    }
    /// The permissions of a device paired now, for both protocols: everything
    /// when no device of any kind is paired, view only after that. The console's
    /// own devices don't count: the first phone or TV after them is still the first.
    pub fn new_device_permission(&self) -> u32 {
        if self.clients.iter().all(|c| c.console().is_some()) {
            FIRST_DEVICE_PERMISSION
        } else {
            LATER_DEVICE_PERMISSION
        }
    }
    /// The permissions of a device paired now with the access the owner chose
    /// ([`pairing_access`]): the first device still gets everything, a later one
    /// the choice, or view only without one.
    pub fn paired_device_permission(&self, chosen: Option<u32>) -> u32 {
        match self.new_device_permission() {
            FIRST_DEVICE_PERMISSION => FIRST_DEVICE_PERMISSION,
            later => chosen.unwrap_or(later),
        }
    }
    /// The grants a device paired now with `perm` gets besides its permission
    /// bits: one that may launch apps may also join co-op sessions
    /// (`coop_join`), which the owner can take away on the device's page. The
    /// first device with a certificate may also approve new devices, decided by
    /// being first and not by `perm`: a later device the console gives everything
    /// does not get it. A browser has no certificate and can't approve, so one
    /// paired earlier leaves the grant for the first device that can use it,
    /// unless `chosen` ([`pairing_access`]) says view only. Devices already paired
    /// are never touched, so one from before this grant existed reads as off.
    pub fn paired_device_extra(&self, perm: u32, chosen: Option<u32>) -> BTreeMap<String, Value> {
        let mut extra = BTreeMap::new();
        if perm & LAUNCH_APPS != 0 {
            extra.insert(crate::nucleus::coop::DEVICE_KEY.into(), Value::Bool(true));
        }
        if self.clients.iter().all(|c| c.cert.trim().is_empty())
            && chosen != Some(LATER_DEVICE_PERMISSION)
        {
            extra.insert(PAIRING_APPROVE_KEY.into(), Value::Bool(true));
        }
        extra
    }
    /// Pair a WebRTC device. `client` must be a WebRTC device ([`Client::is_webrtc`]);
    /// its `perm` is replaced by [`Self::new_device_permission`], or everything for
    /// a console's own device ([`Client::console_over_webrtc`]).
    /// The oldest WebRTC devices beyond `keep` are unpaired in the same save;
    /// their UUIDs are returned. The console's own devices neither count towards
    /// `keep` nor go: opening the console's stream page never unpairs a TV.
    pub fn add_webrtc(&mut self, path: &Path, client: Client, keep: usize) -> Result<Vec<String>> {
        let Some((client_id, _)) = client.webrtc() else {
            bail!("not a WebRTC device");
        };
        if !client.cert.trim().is_empty() {
            bail!("a WebRTC device has no certificate");
        }
        if client.uuid.contains(RESERVED_UUID_CHARACTER) {
            bail!("a paired device's UUID can't contain '#'");
        }
        let mut next = self.clone();
        if next
            .clients
            .iter()
            .any(|c| c.uuid == client.uuid || c.webrtc().is_some_and(|(id, _)| id == client_id))
        {
            bail!("duplicate client");
        }
        let mut client = client;
        client.perm = match client.console() {
            Some(_) => FIRST_DEVICE_PERMISSION,
            None => next.new_device_permission(),
        };
        next.clients.push(client);
        // Clients are stored oldest first, so the surplus is at the front.
        let webrtc: Vec<String> = next
            .clients
            .iter()
            .filter(|c| c.is_webrtc() && c.console().is_none())
            .map(|c| c.uuid.clone())
            .collect();
        let surplus: Vec<String> = webrtc[..webrtc.len().saturating_sub(keep)].to_vec();
        next.clients.retain(|c| !surplus.contains(&c.uuid));
        if next.clients.len() > 256 {
            bail!("paired client limit reached");
        }
        next.certs = build_cert_cache(&next.clients);
        next.save(path)?;
        *self = next;
        Ok(surplus)
    }
    pub fn remove(&mut self, path: &Path, id: &str) -> Result<()> {
        let mut next = self.clone();
        next.clients.retain(|c| c.uuid != id);
        next.skipped_clients
            .retain(|record| record["uuid"].as_str() != Some(id));
        next.certs = build_cert_cache(&next.clients);
        next.save(path)?;
        *self = next;
        Ok(())
    }
    pub fn clear(&mut self) {
        self.clients.clear();
        self.skipped_clients.clear();
        self.certs = RwLock::default();
    }
}

#[cfg(test)]
mod tests;
