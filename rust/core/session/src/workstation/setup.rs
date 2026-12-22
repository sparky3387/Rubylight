//! Local Workstation Mode provisioning schema, shared-folder policy, and guided
//! setup/repair actions (`docs/designs/32-workstation-mode.md`).
//!
//! This module defines the pure, strictly validated configuration stored in the
//! host profile (`workstation-windows.json`) and shared between host startup,
//! local Console routes, and the Workstation Console UI. It performs no OS
//! privilege changes, no process launches, and no network I/O; atomic JSON
//! persistence goes through [`crate::state::atomic_write`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::transfer::ShareId;

/// Profile-relative filename for local Workstation Mode provisioning.
pub const POLICY_FILE: &str = "workstation-windows.json";
/// Default mTLS listener port for `rubylight-work/1` (outside the default host
/// port span `47984..=48010`).
pub const DEFAULT_WORK_PORT: u16 = 55421;
/// Default Rubylight host base port (`Ports::from_base` reserves
/// `[base_port - 5, base_port + 21]`, i.e. `47984..=48010`).
pub const DEFAULT_HOST_BASE_PORT: u16 = 47989;
/// Hard upper bound on serialized `workstation-windows.json` size.
pub const MAX_POLICY_BYTES: usize = 64 * 1024;
/// Maximum number of administrator-approved applications.
pub const MAX_APPLICATIONS: usize = rubylight_native_api::workspace::MAX_APPLICATIONS;
/// Maximum number of administrator-approved shared folders.
pub const MAX_SHARED_FOLDERS: usize = 32;
/// Maximum UTF-8 byte length of an application or shared-folder display name.
pub const MAX_NAME_BYTES: usize = rubylight_native_api::workspace::MAX_NAME_BYTES;
/// Maximum UTF-8 byte length of a single Windows path segment.
pub const MAX_SEGMENT_BYTES: usize = 255;
/// Maximum UTF-8 byte / UTF-16 code-unit length of a configured local path or
/// relative share path.
pub const MAX_PATH_BYTES: usize = 1024;
/// Maximum directory depth allowed inside a shared folder relative path.
pub const MAX_RELATIVE_DEPTH: usize = 16;

/// Default presentation style when starting a Workstation session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresentationMode {
    /// Stream individual approved application windows (the default).
    #[default]
    Apps,
    /// Stream the full isolated workstation desktop.
    Desktop,
}

/// One administrator-approved application executable for Workstation Mode.
///
/// Backward-compatible with legacy `workstation-windows.json` entries that
/// omit `name` (`{"id": 1, "path": "C:\\...\\app.exe"}`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovedAppConfig {
    pub id: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub path: PathBuf,
}

impl ApprovedAppConfig {
    /// Validate identifier, optional display name, and local absolute executable path.
    pub fn validate(&self) -> Result<(), SetupError> {
        if self.id == 0 {
            return Err(SetupError::InvalidApplicationId);
        }
        if self.name.len() > MAX_NAME_BYTES
            || self.name.chars().any(char::is_control)
            || (!self.name.is_empty() && self.name.trim().is_empty())
        {
            return Err(SetupError::InvalidApplicationName(self.id));
        }
        validate_windows_drive_path(&self.path, true)
            .map_err(|_| SetupError::InvalidApplicationPath(self.id))
    }

    /// Human-friendly display label, falling back to the executable basename.
    pub fn display_name(&self) -> String {
        let trimmed = self.name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
        if let Some(raw) = self.path.to_str()
            && let Some(base) = raw.rsplit(['/', '\\']).next()
            && !base.is_empty()
        {
            return base.to_owned();
        }
        format!("Application {}", self.id)
    }
}

/// One administrator-approved shared folder accessible to authorized
/// Workstation file transfers (`files_read` / `files_write`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedFolderConfig {
    pub id: u64,
    pub name: String,
    pub path: PathBuf,
    #[serde(default)]
    pub read_only: bool,
}

impl SharedFolderConfig {
    /// Validate identifier, display name, and local absolute directory path.
    pub fn validate(&self) -> Result<(), SetupError> {
        if self.id == 0 {
            return Err(SetupError::InvalidSharedFolderId);
        }
        let trimmed = self.name.trim();
        if trimmed.is_empty()
            || self.name.len() > MAX_NAME_BYTES
            || self.name.chars().any(char::is_control)
            || trimmed.contains(['/', '\\', ':'])
            || matches!(trimmed, "." | "..")
        {
            return Err(SetupError::InvalidSharedFolderName(self.id));
        }
        validate_windows_drive_path(&self.path, false)
            .map_err(|_| SetupError::InvalidSharedFolderPath(self.id))
    }

    /// Typed non-zero [`ShareId`] matching this folder's `id`.
    pub fn share_id(&self) -> Result<ShareId, SetupError> {
        ShareId::new(self.id).map_err(|_| SetupError::InvalidSharedFolderId)
    }

    /// Whether uploads (`files_write`) may write into this shared folder.
    pub const fn allows_write(&self) -> bool {
        !self.read_only
    }

    /// Validate and join a client-supplied POSIX-style relative path beneath
    /// `self.path` without OS I/O. Rejects traversal (`..`, `.`), drive/UNC
    /// prefixes, backslashes, control characters, empty segments, Windows
    /// reserved device names, and excessive depth.
    ///
    /// Host adapters must still enforce OS-level canonicalization and
    /// reparse-point/symlink containment when opening handles.
    pub fn resolve_relative(&self, relative: &str) -> Result<PathBuf, SetupError> {
        self.validate()?;
        if relative.is_empty() {
            return Ok(self.path.clone());
        }
        if relative.len() > MAX_PATH_BYTES
            || relative.starts_with('/')
            || relative.ends_with('/')
            || relative.contains(['\\', '\0'])
            || relative.chars().any(char::is_control)
        {
            return Err(SetupError::InvalidRelativePath);
        }
        let mut resolved = self.path.clone();
        let mut depth = 0usize;
        for segment in relative.split('/') {
            depth += 1;
            if depth > MAX_RELATIVE_DEPTH || !is_safe_path_segment(segment) {
                return Err(SetupError::InvalidRelativePath);
            }
            resolved.push(segment);
        }
        Ok(resolved)
    }
}

/// Administrator-configured Workstation Mode provisioning saved in the host
/// profile (`workstation-windows.json`).
///
/// All additive fields use `#[serde(default)]` so existing legacy policy files
/// (`{ enabled, port, playback, applications: [{ id, path }] }`) load cleanly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkstationProvisioning {
    pub enabled: bool,
    pub port: u16,
    #[serde(default)]
    pub playback: bool,
    #[serde(default)]
    pub microphone: bool,
    #[serde(default)]
    pub presentation_default: PresentationMode,
    #[serde(default)]
    pub applications: Vec<ApprovedAppConfig>,
    #[serde(default)]
    pub shared_folders: Vec<SharedFolderConfig>,
}

impl Default for WorkstationProvisioning {
    fn default() -> Self {
        Self {
            enabled: false,
            port: DEFAULT_WORK_PORT,
            playback: false,
            microphone: false,
            presentation_default: PresentationMode::Apps,
            applications: Vec::new(),
            shared_folders: Vec::new(),
        }
    }
}

impl WorkstationProvisioning {
    /// Validate every field, size bound, uniqueness constraint, and local path.
    pub fn validate(&self) -> Result<(), SetupError> {
        if self.enabled && self.port == 0 {
            return Err(SetupError::InvalidPort);
        }
        if self.applications.len() > MAX_APPLICATIONS {
            return Err(SetupError::TooManyApplications);
        }
        if self.shared_folders.len() > MAX_SHARED_FOLDERS {
            return Err(SetupError::TooManySharedFolders);
        }
        let mut app_ids = BTreeSet::new();
        for app in &self.applications {
            app.validate()?;
            if !app_ids.insert(app.id) {
                return Err(SetupError::DuplicateApplicationId(app.id));
            }
        }
        let mut folder_ids = BTreeSet::new();
        let mut folder_names = BTreeSet::new();
        for folder in &self.shared_folders {
            folder.validate()?;
            if !folder_ids.insert(folder.id) {
                return Err(SetupError::DuplicateSharedFolderId(folder.id));
            }
            let normalized = folder.name.trim().to_ascii_lowercase();
            if !folder_names.insert(normalized) {
                return Err(SetupError::DuplicateSharedFolderName(folder.id));
            }
        }
        Ok(())
    }

    /// Reject any configured Workstation port that collides with the host's
    /// reserved port span `[base_port.saturating_sub(5), base_port.saturating_add(21)]`
    /// (`47984..=48010` for the default `base_port == 47989`, where `47991` is
    /// guest HTTPS `base + 2`) or any additional in-use port in `extra_used_ports`.
    pub fn validate_against_host_ports(
        &self,
        base_port: u16,
        extra_used_ports: &[u16],
    ) -> Result<(), SetupError> {
        if self.enabled && self.port == 0 {
            return Err(SetupError::InvalidPort);
        }
        if self.port != 0 {
            let span_start = base_port.saturating_sub(5);
            let span_end = base_port.saturating_add(21);
            if (span_start..=span_end).contains(&self.port) || extra_used_ports.contains(&self.port)
            {
                return Err(SetupError::PortConflict(self.port));
            }
        }
        Ok(())
    }

    /// Verify that this provisioning can start the Workstation runtime given
    /// whether isolated full-desktop capture has been verified on this host.
    ///
    /// Desktop-only (`PresentationMode::Desktop`, including with zero approved
    /// applications) is explicitly refused until `desktop_capture_verified` is
    /// `true`.
    pub fn check_runnable(&self, desktop_capture_verified: bool) -> Result<(), SetupError> {
        self.validate()?;
        if !self.enabled {
            return Err(SetupError::Disabled);
        }
        if self.port == 0 {
            return Err(SetupError::InvalidPort);
        }
        match self.presentation_default {
            PresentationMode::Apps => {
                if self.applications.is_empty() {
                    return Err(SetupError::MissingApplications);
                }
                Ok(())
            }
            PresentationMode::Desktop => {
                if !desktop_capture_verified {
                    return Err(SetupError::DesktopCaptureUnverified);
                }
                Ok(())
            }
        }
    }

    /// True when provisioning can start right now without verified full-desktop
    /// capture (`enabled`, nonzero `port`, valid schema, `PresentationMode::Apps`,
    /// and at least one approved application). Use [`Self::check_runnable`] when
    /// checking against a live `desktop_capture_verified` capability.
    pub fn is_runnable(&self) -> bool {
        self.check_runnable(false).is_ok()
    }

    /// Parse and strictly validate a bounded `workstation-windows.json` payload.
    pub fn parse_json(bytes: &[u8]) -> Result<Self, SetupError> {
        if bytes.len() > MAX_POLICY_BYTES {
            return Err(SetupError::PolicyTooLarge);
        }
        let config: Self = serde_json::from_slice(bytes)
            .map_err(|err| SetupError::InvalidJson(err.to_string()))?;
        config.validate()?;
        Ok(config)
    }

    /// Validate and serialize to bounded pretty JSON suitable for atomic persistence.
    pub fn to_json_pretty(&self) -> Result<Vec<u8>, SetupError> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|err| SetupError::InvalidJson(err.to_string()))?;
        if bytes.len() > MAX_POLICY_BYTES {
            return Err(SetupError::PolicyTooLarge);
        }
        Ok(bytes)
    }

    /// Map approved application IDs to their validated local executable paths.
    pub fn approved_application_paths(&self) -> BTreeMap<u64, PathBuf> {
        self.applications
            .iter()
            .map(|app| (app.id, app.path.clone()))
            .collect()
    }

    /// Look up one configured shared folder by its opaque [`ShareId`].
    pub fn shared_folder(&self, share: ShareId) -> Option<&SharedFolderConfig> {
        self.shared_folders
            .iter()
            .find(|folder| folder.id == share.get())
    }

    /// Whether `share` exists in this provisioning and permits uploads.
    pub fn can_write_share(&self, share: ShareId) -> bool {
        self.shared_folder(share)
            .is_some_and(SharedFolderConfig::allows_write)
    }
}

/// Typed guided repair action the Workstation Console can present or execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupRepairKind {
    /// Retry cleanup after a blocked or uncertain worker release.
    RetryCleanup,
    /// Enable Windows child sessions / RDP loopback prerequisites.
    EnableChildSessions,
    /// Verify or start the Windows Remote Desktop Services listener.
    VerifyRdpListener,
    /// Configure the isolated virtual playback/microphone audio endpoint.
    ConfigureVirtualAudio,
    /// Disable Windows clipboard history or cloud sync for strict isolation.
    DisableClipboardSync,
    /// Add at least one approved application or switch presentation default to desktop.
    ConfigureApplications,
    /// Re-run host isolation probes and refresh provisioning status.
    RevalidatePolicy,
}

/// Structured guided setup/repair step for the Workstation Console.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupRepairAction {
    pub kind: SetupRepairKind,
    pub title: String,
    pub detail: String,
    #[serde(default)]
    pub requires_elevation: bool,
    #[serde(default)]
    pub requires_sign_out: bool,
    #[serde(default)]
    pub automated: bool,
}

impl SetupRepairAction {
    /// Build canonical plain-English guidance for one [`SetupRepairKind`].
    pub fn for_kind(kind: SetupRepairKind) -> Self {
        match kind {
            SetupRepairKind::RetryCleanup => Self {
                kind,
                title: "Retry workstation cleanup".into(),
                detail: "Close any remaining isolated helper session and verify cleanup before admitting new attachments.".into(),
                requires_elevation: false,
                requires_sign_out: false,
                automated: true,
            },
            SetupRepairKind::EnableChildSessions => Self {
                kind,
                title: "Enable Windows child sessions".into(),
                detail: "Enable native Windows child-session support so Work runs in an isolated session beside the local desktop.".into(),
                requires_elevation: true,
                requires_sign_out: false,
                automated: true,
            },
            SetupRepairKind::VerifyRdpListener => Self {
                kind,
                title: "Verify Remote Desktop Services".into(),
                detail: "Ensure the local Remote Desktop Services (TermService) dependency required by child sessions is running.".into(),
                requires_elevation: true,
                requires_sign_out: false,
                automated: true,
            },
            SetupRepairKind::ConfigureVirtualAudio => Self {
                kind,
                title: "Configure isolated virtual audio".into(),
                detail: "Bind dedicated virtual playback and microphone endpoints so workstation audio never leaks to PC speakers.".into(),
                requires_elevation: true,
                requires_sign_out: false,
                automated: true,
            },
            SetupRepairKind::DisableClipboardSync => Self {
                kind,
                title: "Disable Windows clipboard sync".into(),
                detail: "Turn off Windows clipboard history and cloud sync so clipboard data stays inside the workstation boundary.".into(),
                requires_elevation: false,
                requires_sign_out: false,
                automated: false,
            },
            SetupRepairKind::ConfigureApplications => Self {
                kind,
                title: "Approve applications or enable desktop mode".into(),
                detail: "Add at least one approved application executable or set the default presentation mode to desktop.".into(),
                requires_elevation: false,
                requires_sign_out: false,
                automated: false,
            },
            SetupRepairKind::RevalidatePolicy => Self {
                kind,
                title: "Re-run isolation verification".into(),
                detail: "Re-check session, display, input, audio, and clipboard boundaries against the saved provisioning policy.".into(),
                requires_elevation: false,
                requires_sign_out: false,
                automated: true,
            },
        }
    }
}

/// Errors produced when validating, reading, or atomically saving Workstation provisioning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupError {
    PolicyTooLarge,
    InvalidJson(String),
    Disabled,
    InvalidPort,
    PortConflict(u16),
    MissingApplications,
    DesktopCaptureUnverified,
    InvalidPolicyRevision,
    InvalidProfileDirectory,
    TooManyApplications,
    TooManySharedFolders,
    InvalidApplicationId,
    DuplicateApplicationId(u64),
    InvalidApplicationName(u64),
    InvalidApplicationPath(u64),
    InvalidSharedFolderId,
    DuplicateSharedFolderId(u64),
    InvalidSharedFolderName(u64),
    DuplicateSharedFolderName(u64),
    InvalidSharedFolderPath(u64),
    InvalidRelativePath,
    Io(String),
}

impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PolicyTooLarge => {
                write!(f, "workstation policy exceeds {MAX_POLICY_BYTES} bytes")
            }
            Self::InvalidJson(err) => write!(f, "invalid workstation policy JSON: {err}"),
            Self::Disabled => write!(f, "workstation provisioning is disabled"),
            Self::InvalidPort => write!(f, "workstation port must be nonzero when enabled"),
            Self::PortConflict(port) => {
                write!(f, "workstation port {port} conflicts with a host port")
            }
            Self::MissingApplications => {
                write!(
                    f,
                    "workstation apps presentation mode requires at least one approved application"
                )
            }
            Self::DesktopCaptureUnverified => {
                write!(
                    f,
                    "workstation desktop presentation mode requires verified desktop capture"
                )
            }
            Self::InvalidPolicyRevision => {
                write!(
                    f,
                    "workstation share policy revision must be nonzero and strictly increasing"
                )
            }
            Self::InvalidProfileDirectory => {
                write!(
                    f,
                    "workstation profile directory must exist and must not be a symlink"
                )
            }
            Self::TooManyApplications => {
                write!(
                    f,
                    "at most {MAX_APPLICATIONS} approved applications allowed"
                )
            }
            Self::TooManySharedFolders => {
                write!(f, "at most {MAX_SHARED_FOLDERS} shared folders allowed")
            }
            Self::InvalidApplicationId => write!(f, "application id must be nonzero"),
            Self::DuplicateApplicationId(id) => write!(f, "duplicate application id {id}"),
            Self::InvalidApplicationName(id) => write!(f, "invalid application name for id {id}"),
            Self::InvalidApplicationPath(id) => {
                write!(
                    f,
                    "application path for id {id} must be an absolute local Windows .exe path"
                )
            }
            Self::InvalidSharedFolderId => write!(f, "shared folder id must be nonzero"),
            Self::DuplicateSharedFolderId(id) => write!(f, "duplicate shared folder id {id}"),
            Self::InvalidSharedFolderName(id) => {
                write!(f, "invalid shared folder name for id {id}")
            }
            Self::DuplicateSharedFolderName(id) => {
                write!(f, "duplicate shared folder name for id {id}")
            }
            Self::InvalidSharedFolderPath(id) => {
                write!(
                    f,
                    "shared folder path for id {id} must be an absolute local Windows subdirectory path"
                )
            }
            Self::InvalidRelativePath => {
                write!(
                    f,
                    "shared folder relative path is invalid or traverses outside the share"
                )
            }
            Self::Io(err) => write!(f, "workstation policy I/O failed: {err}"),
        }
    }
}

impl std::error::Error for SetupError {}

/// Profile path of `workstation-windows.json`.
pub fn policy_path(profile: &Path) -> PathBuf {
    profile.join(POLICY_FILE)
}

fn verify_profile_directory(profile: &Path) -> Result<(), SetupError> {
    let meta =
        std::fs::symlink_metadata(profile).map_err(|_| SetupError::InvalidProfileDirectory)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(SetupError::InvalidProfileDirectory);
    }
    let target = policy_path(profile);
    match std::fs::symlink_metadata(&target) {
        Ok(target_meta) if target_meta.file_type().is_symlink() => {
            return Err(SetupError::InvalidProfileDirectory);
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(SetupError::Io(err.to_string())),
    }
    Ok(())
}

/// Load and strictly validate `workstation-windows.json` from `profile`.
/// Returns `Ok(None)` when no provisioning file exists yet. Refuses symlinked
/// profile directories or symlinked policy files.
pub fn load_provisioning(profile: &Path) -> Result<Option<WorkstationProvisioning>, SetupError> {
    verify_profile_directory(profile)?;
    let path = policy_path(profile);
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(SetupError::Io(err.to_string())),
    };
    let mut bytes = Vec::new();
    file.take((MAX_POLICY_BYTES as u64) + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| SetupError::Io(err.to_string()))?;
    WorkstationProvisioning::parse_json(&bytes).map(Some)
}

/// Validate and atomically persist `workstation-windows.json` inside `profile`.
///
/// Verifies that `profile` exists, is a real directory (never a symlink), and
/// that no symlink occupies the target `workstation-windows.json` slot.
/// Host integration on Windows (Wave 19A) must additionally verify that
/// `profile` is restricted to `SYSTEM` / `Administrators` ACL ownership before
/// trusting or writing local provisioning policy.
pub fn save_provisioning(
    profile: &Path,
    config: &WorkstationProvisioning,
) -> Result<(), SetupError> {
    verify_profile_directory(profile)?;
    let bytes = config.to_json_pretty()?;
    crate::state::atomic_write(&policy_path(profile), &bytes)
        .map_err(|err| SetupError::Io(err.to_string()))
}

fn validate_windows_drive_path(path: &Path, require_exe: bool) -> Result<(), ()> {
    let raw = path.to_str().ok_or(())?;
    let bytes = raw.as_bytes();
    // Match `rust/windows/io/src/workstation/identity/launch.rs:708-785`:
    // require a canonical local Windows drive path (`X:\<subdir>...`) with at
    // least one non-empty path component, rejecting whole-drive root paths
    // (`C:\`), leading `/`, mixed slashes, UNC (`\\server\share`), extended
    // device prefixes (`\\?\`, `\\.\`), and drive-relative paths (`C:foo`).
    if raw.is_empty()
        || raw.len() > MAX_PATH_BYTES
        || raw.encode_utf16().count() > MAX_PATH_BYTES
        || bytes.len() < 4
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || bytes[2] != b'\\'
        || raw.contains('\0')
        || raw.contains('/')
    {
        return Err(());
    }
    let components: Vec<&str> = raw[3..].split('\\').collect();
    if components.is_empty() {
        return Err(());
    }
    for component in &components {
        if !is_safe_path_segment(component) {
            return Err(());
        }
    }
    if require_exe {
        let filename = components.last().ok_or(())?;
        let (stem, extension) = filename.rsplit_once('.').ok_or(())?;
        if stem.is_empty() || stem.trim().is_empty() || !extension.eq_ignore_ascii_case("exe") {
            return Err(());
        }
    }
    Ok(())
}

fn invalid_component_char(ch: char) -> bool {
    ch == ':'
        || matches!(ch, '"' | '<' | '>' | '|' | '?' | '*')
        || (ch as u32) < 0x20
        || ch.is_control()
}

fn is_safe_path_segment(segment: &str) -> bool {
    if segment.is_empty()
        || segment.len() > MAX_SEGMENT_BYTES
        || matches!(segment, "." | "..")
        || segment.ends_with(['.', ' '])
        || segment.contains(['/', '\\'])
        || segment.chars().any(invalid_component_char)
    {
        return false;
    }
    !is_windows_reserved_name(segment)
}

fn is_windows_reserved_name(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or(component)
        .trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
    ) || upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_port_avoids_host_span_and_port_validator_catches_collisions() {
        assert_eq!(DEFAULT_WORK_PORT, 55421);
        let default_cfg = WorkstationProvisioning::default();
        assert_eq!(default_cfg.port, 55421);
        assert_eq!(
            default_cfg.validate_against_host_ports(DEFAULT_HOST_BASE_PORT, &[]),
            Ok(())
        );

        // Entire default host span `47984..=48010` (including guest HTTPS `47991`) is refused.
        for colliding in [47984, 47989, 47990, 47991, 47998, 47999, 48000, 48010] {
            let cfg = WorkstationProvisioning {
                enabled: true,
                port: colliding,
                ..Default::default()
            };
            assert_eq!(
                cfg.validate_against_host_ports(DEFAULT_HOST_BASE_PORT, &[]),
                Err(SetupError::PortConflict(colliding)),
                "expected port conflict for {colliding}"
            );
        }

        // Ports immediately outside the span pass unless listed in extra_used_ports.
        for free in [47983, 48011, 55421] {
            let cfg = WorkstationProvisioning {
                enabled: true,
                port: free,
                ..Default::default()
            };
            assert_eq!(
                cfg.validate_against_host_ports(DEFAULT_HOST_BASE_PORT, &[]),
                Ok(())
            );
            assert_eq!(
                cfg.validate_against_host_ports(DEFAULT_HOST_BASE_PORT, &[free]),
                Err(SetupError::PortConflict(free))
            );
        }

        // Custom base ports and saturating edges work without overflow.
        let low = WorkstationProvisioning {
            enabled: true,
            port: 22,
            ..Default::default()
        };
        assert_eq!(
            low.validate_against_host_ports(2, &[]),
            Err(SetupError::PortConflict(22))
        );
        let high = WorkstationProvisioning {
            enabled: true,
            port: 65535,
            ..Default::default()
        };
        assert_eq!(
            high.validate_against_host_ports(65530, &[]),
            Err(SetupError::PortConflict(65535))
        );
    }

    #[test]
    fn legacy_workstation_windows_json_remains_backward_compatible() {
        let legacy = br#"{
            "enabled": true,
            "port": 55421,
            "playback": true,
            "applications": [
                { "id": 1, "path": "C:\\Program Files\\Editor\\editor.exe" }
            ]
        }"#;
        let parsed = WorkstationProvisioning::parse_json(legacy).unwrap();
        assert!(parsed.enabled);
        assert_eq!(parsed.port, 55421);
        assert!(parsed.playback);
        assert!(!parsed.microphone);
        assert_eq!(parsed.presentation_default, PresentationMode::Apps);
        assert!(parsed.shared_folders.is_empty());
        assert_eq!(parsed.applications.len(), 1);
        assert_eq!(parsed.applications[0].name, "");
        assert_eq!(parsed.applications[0].display_name(), "editor.exe");
        assert!(parsed.is_runnable());
        assert_eq!(parsed.check_runnable(false), Ok(()));
    }

    #[test]
    fn check_runnable_refuses_unverified_desktop_mode_and_empty_apps_mode() {
        let desktop_only = WorkstationProvisioning {
            enabled: true,
            port: DEFAULT_WORK_PORT,
            presentation_default: PresentationMode::Desktop,
            ..Default::default()
        };
        assert!(!desktop_only.is_runnable());
        assert_eq!(
            desktop_only.check_runnable(false),
            Err(SetupError::DesktopCaptureUnverified)
        );
        assert_eq!(desktop_only.check_runnable(true), Ok(()));

        let apps_empty = WorkstationProvisioning {
            enabled: true,
            port: DEFAULT_WORK_PORT,
            presentation_default: PresentationMode::Apps,
            ..Default::default()
        };
        assert!(!apps_empty.is_runnable());
        assert_eq!(
            apps_empty.check_runnable(true),
            Err(SetupError::MissingApplications)
        );

        let disabled = WorkstationProvisioning {
            enabled: false,
            port: DEFAULT_WORK_PORT,
            presentation_default: PresentationMode::Desktop,
            ..Default::default()
        };
        assert_eq!(disabled.check_runnable(true), Err(SetupError::Disabled));
    }

    #[test]
    fn full_provisioning_round_trip_atomic_persistence_and_unknown_field_rejection() {
        let dir = std::env::temp_dir().join(format!(
            "rubylight-workstation-setup-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(load_provisioning(&dir).unwrap(), None);

        let config = WorkstationProvisioning {
            enabled: true,
            port: DEFAULT_WORK_PORT,
            playback: true,
            microphone: true,
            presentation_default: PresentationMode::Desktop,
            applications: vec![
                ApprovedAppConfig {
                    id: 1,
                    name: "Code Editor".into(),
                    path: PathBuf::from(r"C:\Program Files\Code\Code.exe"),
                },
                ApprovedAppConfig {
                    id: 2,
                    name: "Terminal".into(),
                    path: PathBuf::from(r"D:\Tools\Terminal\wt.EXE"),
                },
            ],
            shared_folders: vec![
                SharedFolderConfig {
                    id: 10,
                    name: "Documents".into(),
                    path: PathBuf::from(r"C:\Users\Work\Documents"),
                    read_only: false,
                },
                SharedFolderConfig {
                    id: 11,
                    name: "Assets".into(),
                    path: PathBuf::from(r"D:\Work\Assets"),
                    read_only: true,
                },
            ],
        };

        save_provisioning(&dir, &config).unwrap();
        let loaded = load_provisioning(&dir).unwrap().unwrap();
        assert_eq!(loaded, config);
        assert!(!loaded.is_runnable());
        assert_eq!(
            loaded.check_runnable(false),
            Err(SetupError::DesktopCaptureUnverified)
        );
        assert_eq!(loaded.check_runnable(true), Ok(()));
        assert_eq!(loaded.approved_application_paths().len(), 2);
        assert!(loaded.can_write_share(ShareId::new(10).unwrap()));
        assert!(!loaded.can_write_share(ShareId::new(11).unwrap()));
        assert!(!loaded.can_write_share(ShareId::new(99).unwrap()));

        // Unknown fields are strictly refused (`deny_unknown_fields`).
        let bad = br#"{"enabled":false,"port":55421,"extra":true}"#;
        assert!(matches!(
            WorkstationProvisioning::parse_json(bad),
            Err(SetupError::InvalidJson(_))
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_and_load_reject_missing_or_symlinked_profile_directories() {
        let root = std::env::temp_dir().join(format!(
            "rubylight-workstation-symlink-test-{}",
            uuid::Uuid::new_v4()
        ));
        let missing = root.join("does-not-exist");
        let cfg = WorkstationProvisioning::default();
        assert_eq!(
            save_provisioning(&missing, &cfg),
            Err(SetupError::InvalidProfileDirectory)
        );
        assert_eq!(
            load_provisioning(&missing),
            Err(SetupError::InvalidProfileDirectory)
        );

        #[cfg(unix)]
        {
            let real = root.join("real");
            let link = root.join("link");
            std::fs::create_dir_all(&real).unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert_eq!(
                save_provisioning(&link, &cfg),
                Err(SetupError::InvalidProfileDirectory)
            );
            assert_eq!(
                load_provisioning(&link),
                Err(SetupError::InvalidProfileDirectory)
            );

            // Symlinked workstation-windows.json inside a real directory is also refused.
            let decoy = root.join("decoy.json");
            std::fs::write(&decoy, b"{}").unwrap();
            std::os::unix::fs::symlink(&decoy, policy_path(&real)).unwrap();
            assert_eq!(
                save_provisioning(&real, &cfg),
                Err(SetupError::InvalidProfileDirectory)
            );
            assert_eq!(
                load_provisioning(&real),
                Err(SetupError::InvalidProfileDirectory)
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn validation_rejects_non_windows_unc_reserved_device_root_share_and_duplicate_entries() {
        // Port 0 rejected when enabled.
        let zero_port = WorkstationProvisioning {
            enabled: true,
            port: 0,
            ..Default::default()
        };
        assert_eq!(zero_port.validate(), Err(SetupError::InvalidPort));

        // Bad app paths rejected (parity with `launch.rs:708-785`).
        for bad_path in [
            "app.exe",
            "/usr/bin/app.exe",
            "/foo",
            r".\app.exe",
            r"C:app.exe",
            r"C:\",
            r"C:\Apps\..\app.exe",
            r"C:\Apps\.\app.exe",
            r"C:\Apps\\app.exe",
            "C:/Apps/app.exe",
            r"\\server\share\app.exe",
            r"\\?\C:\app.exe",
            r"\\.\pipe\work.exe",
            "//server/share/app.exe",
            r"C:\Apps\app.exe:ads",
            "C:\\Apps\\app.exe\0",
            r"C:\Apps\dir\",
            r"C:\Apps\script.bat",
            r"C:\Apps\noext",
            r"C:\Apps\.exe",
            r"C:\Apps\   .exe",
            r"C:\Apps\dir.\app.exe",
            r"C:\Apps\dir \app.exe",
            r"C:\Apps\bad<name>.exe",
            r"C:\Apps\bad|name.exe",
            "C:\\Apps\\bad\x07.exe",
            r"C:\Apps\CON.exe",
            r"C:\Apps\PRN.exe",
            r"C:\Apps\AUX.exe",
            r"C:\Apps\NUL.exe",
            r"C:\Apps\NUL .exe",
            r"C:\Apps\CLOCK$.exe",
            r"C:\Apps\CONIN$.exe",
            r"C:\Apps\CONOUT$.exe",
            r"C:\Apps\COM0.exe",
            r"C:\Apps\LPT0.exe",
            r"C:\Apps\COM¹\app.exe",
            r"C:\Apps\COM²\app.exe",
            r"C:\Apps\COM³\app.exe",
            r"C:\Apps\LPT¹.exe",
            r"C:\Apps\LPT².exe",
            r"C:\Apps\LPT³.exe",
        ] {
            let cfg = WorkstationProvisioning {
                enabled: true,
                port: DEFAULT_WORK_PORT,
                applications: vec![ApprovedAppConfig {
                    id: 1,
                    name: "Bad".into(),
                    path: PathBuf::from(bad_path),
                }],
                ..Default::default()
            };
            assert_eq!(
                cfg.validate(),
                Err(SetupError::InvalidApplicationPath(1)),
                "expected rejection for app path {bad_path:?}"
            );
        }

        // Bad shared folder paths rejected (including whole-drive root `C:\` and POSIX `/srv/work`).
        for bad_share in [
            r"C:\",
            r"D:\",
            r"C:\\",
            r"C:Work",
            "/srv/work",
            "C:/Work/Docs",
            r"\\server\share",
            r"\\?\C:\Work",
            r"\\.\C:\Work",
            r"C:\Work\..\Other",
            r"C:\Work\Docs\",
            r"C:\Work\Docs.",
            r"C:\Work\Docs ",
            r"C:\Work\NUL",
            r"C:\Work\NUL .txt",
            r"C:\Work\CONIN$",
            r"C:\Work\COM0",
            r"C:\Work\LPT³",
            r"C:\Work\bad?dir",
        ] {
            let cfg = WorkstationProvisioning {
                enabled: false,
                port: DEFAULT_WORK_PORT,
                shared_folders: vec![SharedFolderConfig {
                    id: 10,
                    name: "BadShare".into(),
                    path: PathBuf::from(bad_share),
                    read_only: false,
                }],
                ..Default::default()
            };
            assert_eq!(
                cfg.validate(),
                Err(SetupError::InvalidSharedFolderPath(10)),
                "expected rejection for share path {bad_share:?}"
            );
        }

        // Duplicate application IDs rejected.
        let dup_app = WorkstationProvisioning {
            enabled: false,
            port: DEFAULT_WORK_PORT,
            applications: vec![
                ApprovedAppConfig {
                    id: 7,
                    name: "One".into(),
                    path: PathBuf::from(r"C:\Apps\one.exe"),
                },
                ApprovedAppConfig {
                    id: 7,
                    name: "Two".into(),
                    path: PathBuf::from(r"C:\Apps\two.exe"),
                },
            ],
            ..Default::default()
        };
        assert_eq!(
            dup_app.validate(),
            Err(SetupError::DuplicateApplicationId(7))
        );

        // Duplicate case-insensitive shared folder names rejected.
        let dup_folder = WorkstationProvisioning {
            enabled: false,
            port: DEFAULT_WORK_PORT,
            shared_folders: vec![
                SharedFolderConfig {
                    id: 1,
                    name: "Projects".into(),
                    path: PathBuf::from(r"C:\Work\Projects"),
                    read_only: false,
                },
                SharedFolderConfig {
                    id: 2,
                    name: "projects".into(),
                    path: PathBuf::from(r"C:\Work\Other"),
                    read_only: true,
                },
            ],
            ..Default::default()
        };
        assert_eq!(
            dup_folder.validate(),
            Err(SetupError::DuplicateSharedFolderName(2))
        );
    }

    #[test]
    fn shared_folder_relative_resolution_blocks_traversal_and_reserved_names() {
        let folder = SharedFolderConfig {
            id: 5,
            name: "Work".into(),
            path: PathBuf::from(r"C:\Work\Projects"),
            read_only: false,
        };
        assert_eq!(
            folder.resolve_relative("").unwrap(),
            PathBuf::from(r"C:\Work\Projects")
        );
        assert_eq!(
            folder.resolve_relative("docs/report.pdf").unwrap(),
            PathBuf::from(r"C:\Work\Projects")
                .join("docs")
                .join("report.pdf")
        );
        for bad in [
            "/",
            "/etc/passwd",
            "../secret",
            "docs/../secret",
            "docs/./file",
            r"docs\file",
            "docs//file",
            "docs/",
            "CON.txt",
            "CON.exe",
            "docs/NUL",
            "docs/NUL .txt",
            "docs/CONIN$",
            "docs/CONOUT$",
            "docs/CLOCK$",
            "docs/COM0",
            "docs/LPT0",
            "docs/COM¹",
            "docs/LPT².txt",
            "docs/file.",
            "docs/file ",
            "docs/a:b",
            "docs/a<b",
            "docs/bad\nname",
        ] {
            assert_eq!(
                folder.resolve_relative(bad),
                Err(SetupError::InvalidRelativePath),
                "expected rejection for relative path {bad:?}"
            );
        }
    }

    #[test]
    fn repair_actions_provide_canonical_guidance() {
        for kind in [
            SetupRepairKind::RetryCleanup,
            SetupRepairKind::EnableChildSessions,
            SetupRepairKind::VerifyRdpListener,
            SetupRepairKind::ConfigureVirtualAudio,
            SetupRepairKind::DisableClipboardSync,
            SetupRepairKind::ConfigureApplications,
            SetupRepairKind::RevalidatePolicy,
        ] {
            let action = SetupRepairAction::for_kind(kind);
            assert_eq!(action.kind, kind);
            assert!(!action.title.is_empty());
            assert!(!action.detail.is_empty());
        }
    }
}
