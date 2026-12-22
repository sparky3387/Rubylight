//! Restore summary, config/device merging, and staged archive application for settings backups.
use super::{
    ALIASES, APPS, Archive, BACKUPS, CERTIFICATE, CONFIG, COVERS, CREDENTIALS_DIR,
    CREDENTIALS_FILE, Change, DEVICES, GAME_SETTINGS, KEY, LEGACY_WAKE_RELAY_FILE, LOCATION_KEYS,
    MAX_ENTRY, Manifest, PAIRED, STAGED, Summary, WAKE_RELAY_FILE, WorkBindings, backup_paths,
    device_identity_key, inspect, keeping_sessions, named_devices, paired_bytes, profile_document,
    read_optional, same_path, secret_key,
};
use crate::state::ProfileFiles;
use anyhow::{Context, Result, bail};
use butterpollo_config::config::Config;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

fn current_config(directory: &Path) -> Config {
    Config::load(&directory.join(CONFIG)).unwrap_or_default()
}

fn app_names(document: Option<&Value>) -> BTreeMap<String, String> {
    document
        .and_then(|d| d.get("apps"))
        .and_then(Value::as_array)
        .map(|apps| {
            apps.iter()
                .filter_map(|app| {
                    let key = app
                        .get("uuid")
                        .or_else(|| app.get("name"))
                        .and_then(Value::as_str)?
                        .to_owned();
                    Some((key, app.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn webhook_urls(config: &Config) -> Vec<String> {
    serde_json::from_str::<Value>(config.get("webhooks", "[]"))
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|hook| hook.get("url")?.as_str().map(str::to_owned))
        .collect()
}

/// All known webhook `url -> secret` pairs from `credentials/webhook_secrets.json` and any legacy
/// inline secrets still inside `config`.
fn existing_webhook_secrets(config: &Config, directory: &Path) -> BTreeMap<String, String> {
    let mut secrets =
        crate::webhook::load_secrets(&crate::webhook::secrets_path(directory)).unwrap_or_default();
    if let Some(raw) = config.values.get("webhooks")
        && let Some((_, inline)) = crate::webhook::split_json_secrets(raw)
    {
        for (url, secret) in inline {
            secrets.entry(url).or_insert(secret);
        }
    }
    secrets
}

fn metadata_config(files: &BTreeMap<String, Vec<u8>>) -> Config {
    files
        .get(CONFIG)
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|text| Config::parse(text).ok())
        .unwrap_or_default()
}

fn metadata_json(files: &BTreeMap<String, Vec<u8>>, name: &str) -> Option<Value> {
    serde_json::from_slice(files.get(name)?).ok()
}

fn archived_webhook_secrets(
    files: &BTreeMap<String, Vec<u8>>,
    archived_cfg: &Config,
) -> BTreeMap<String, String> {
    let mut secrets = metadata_json(files, crate::webhook::SECRETS_FILE)
        .and_then(|v| v.get("secrets")?.as_object().cloned())
        .map(|map| {
            map.into_iter()
                .filter_map(|(k, v)| Some((k, v.as_str()?.to_owned())))
                .filter(|(_, s)| !s.is_empty())
                .collect::<BTreeMap<String, String>>()
        })
        .unwrap_or_default();
    if let Some(raw) = archived_cfg.values.get("webhooks")
        && let Some((_, inline)) = crate::webhook::split_json_secrets(raw)
    {
        for (url, secret) in inline {
            secrets.entry(url).or_insert(secret);
        }
    }
    secrets
}

/// What restoring `archive` changes on the host whose data folder is
/// `directory`.
pub fn summarize(archive: &Archive, directory: &Path) -> Summary {
    summarize_parts(
        &archive.manifest,
        &archive.files,
        archive.under(COVERS).count(),
        archive.under(GAME_SETTINGS).count(),
        directory,
    )
}

pub(super) fn summarize_parts(
    manifest: &Manifest,
    files_map: &BTreeMap<String, Vec<u8>>,
    covers: usize,
    kept: usize,
    directory: &Path,
) -> Summary {
    let secrets = manifest.secrets;
    let current = current_config(directory);
    let archive_config = files_map
        .get(CONFIG)
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|text| Config::parse(text).ok())
        .unwrap_or_default();
    let restored = merged_config_from(archive_config, secrets, &current);
    let json_file =
        |name: &str| -> Option<Value> { serde_json::from_slice(files_map.get(name)?).ok() };
    let mut current_clean = current.clone();
    if let Some(hooks) = current_clean.values.get_mut("webhooks")
        && let Some((stripped, _)) = crate::webhook::split_json_secrets(hooks)
    {
        *hooks = stripped;
    }
    let mut changes = Vec::new();
    let keys: BTreeSet<&String> = restored
        .values
        .keys()
        .chain(current_clean.values.keys())
        .collect();
    let changed: Vec<&str> = keys
        .into_iter()
        .filter(|key| secrets || !secret_key(key))
        .filter(|key| restored.values.get(*key) != current_clean.values.get(*key))
        .map(String::as_str)
        .collect();
    changes.push(Change {
        item: "settings",
        detail: if changed.is_empty() {
            "No setting changes.".into()
        } else {
            let shown: Vec<&str> = changed.iter().copied().take(12).collect();
            let more = changed.len() - shown.len();
            format!(
                "{} setting{} change: {}{}.",
                changed.len(),
                if changed.len() == 1 { "" } else { "s" },
                shown.join(", "),
                if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                }
            )
        },
    });
    let files = ProfileFiles::new(&current, directory);
    if files_map.contains_key(APPS) {
        let before = app_names(
            read_optional(&files.apps)
                .ok()
                .flatten()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .as_ref(),
        );
        let after = app_names(json_file(APPS).as_ref());
        let added = after.keys().filter(|k| !before.contains_key(*k)).count();
        let removed = before.keys().filter(|k| !after.contains_key(*k)).count();
        let edited = after
            .iter()
            .filter(|(k, v)| before.get(*k).is_some_and(|old| old != *v))
            .count();
        changes.push(Change {
            item: "apps",
            detail: format!(
                "{} apps in the backup: {added} added, {removed} removed, {edited} changed.",
                after.len()
            ),
        });
    }
    if covers > 0 {
        changes.push(Change {
            item: "covers",
            detail: format!("{covers} covers written; covers only on this PC stay."),
        });
    }
    if kept > 0 {
        changes.push(Change {
            item: "game_settings",
            detail: format!("{kept} game settings files written; files only on this PC stay."),
        });
    }
    let paired_now = read_optional(&files.paired)
        .ok()
        .flatten()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .unwrap_or(Value::Null);
    let here: BTreeSet<String> = named_devices(&paired_now)
        .into_iter()
        .filter_map(|d| d.get("uuid")?.as_str().map(str::to_owned))
        .collect();
    if secrets {
        let devices = json_file(PAIRED)
            .map(|d| named_devices(&d).len())
            .unwrap_or(0);
        changes.push(Change {
            item: "devices",
            detail: format!(
                "Paired devices replaced: {devices} in the backup, {} paired now.",
                here.len()
            ),
        });
        let mut detail = String::from(
            "This PC's pairing certificate is replaced. Devices paired since the backup must pair again.",
        );
        if devices > 0 && crate::workstation::access::path(directory).exists() {
            detail.push_str(" Restored devices need new approval for Work access.");
        }
        changes.push(Change {
            item: "pairing",
            detail,
        });
        changes.push(Change {
            item: "credentials",
            detail: "The console sign-in and API tokens are replaced by the backup's.".into(),
        });
    } else if let Some(devices) = json_file(DEVICES) {
        let listed: Vec<String> = devices
            .get("devices")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|d| d.get("uuid")?.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let matched = listed.iter().filter(|uuid| here.contains(*uuid)).count();
        changes.push(Change {
            item: "devices",
            detail: format!(
                "Settings of {matched} paired devices restored; {} devices in the backup are not paired with this PC and are skipped. Pairings and permissions stay.",
                listed.len() - matched
            ),
        });
        changes.push(Change {
            item: "pairing",
            detail: "Pairing identity, console sign-in and API tokens stay as they are.".into(),
        });
    }
    let hooks = webhook_urls(&restored);
    if !hooks.is_empty() {
        let existing = existing_webhook_secrets(&current, directory);
        let fresh = if secrets {
            0
        } else {
            hooks
                .iter()
                .filter(|url| existing.get(*url).is_none_or(String::is_empty))
                .count()
        };
        changes.push(Change {
            item: "webhooks",
            detail: if fresh > 0 {
                format!(
                    "{} webhooks; {fresh} get a new secret, to be copied into their receivers.",
                    hooks.len()
                )
            } else {
                format!("{} webhooks.", hooks.len())
            },
        });
    }
    Summary {
        created_unix: manifest.created_unix,
        host_version: manifest.host_version.clone(),
        secrets,
        changes,
    }
}

/// Config with `LOCATION_KEYS` preserved from `current` and secret keys stripped when `!secrets`.
fn merged_config_from(mut config: Config, secrets: bool, current: &Config) -> Config {
    // Where this PC keeps its files stays this PC's: a backup from another
    // PC, or a crafted one, never moves them or makes the restore write
    // elsewhere.
    for key in LOCATION_KEYS {
        match current.values.get(key) {
            Some(value) => config.values.insert(key.into(), value.clone()),
            None => config.values.remove(key),
        };
    }
    if !secrets {
        // Strip every secret key in the archive first so a non-secret restore cannot inject
        // new secret keys absent from `current`.
        config.values.retain(|key, _| !secret_key(key));
        for (key, value) in &current.values {
            if secret_key(key) {
                config.values.insert(key.clone(), value.clone());
            }
        }
    }
    if let Some(hooks) = config.values.get_mut("webhooks")
        && let Some((stripped, _)) = crate::webhook::split_json_secrets(hooks)
    {
        *hooks = stripped;
    }
    config
}

/// The paired-devices file with each listed device's own settings replaced
/// by the backup's; certificates, permissions, secrets and devices the backup
/// does not list stay.
fn merge_devices(paired: &mut Value, backup: &Value) {
    let Some(list) = paired
        .pointer_mut("/root/named_devices")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    let restored: BTreeMap<&str, &Value> = backup
        .get("devices")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|d| Some((d.get("uuid")?.as_str()?, d)))
                .collect()
        })
        .unwrap_or_default();
    for device in list.iter_mut().filter_map(Value::as_object_mut) {
        let Some(saved) = device
            .get("uuid")
            .and_then(Value::as_str)
            .and_then(|uuid| restored.get(uuid))
        else {
            continue;
        };
        device.retain(|key, _| device_identity_key(key));
        if let Some(name) = saved.get("name").and_then(Value::as_str) {
            device.insert("name".into(), Value::String(name.to_owned()));
        }
        if let Some(settings) = saved.get("settings").and_then(Value::as_object) {
            for (key, value) in settings {
                if !device_identity_key(key) {
                    device.insert(key.clone(), value.clone());
                }
            }
        }
    }
}

/// Where an archive path such as `covers/a.png` goes under `directory`.
fn folder_target(directory: &Path, name: &str) -> PathBuf {
    name.split('/')
        .fold(directory.to_path_buf(), |path, part| path.join(part))
}

/// Records the original files on disk before each mutation so a mid-restore error rolls back
/// cleanly without duplicating archive payloads in RAM.
pub(super) struct TxWriter {
    staging_dir: PathBuf,
    next_id: u64,
    originals: BTreeMap<PathBuf, Option<PathBuf>>,
}

impl Drop for TxWriter {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.staging_dir);
    }
}

fn publish_temp(tmp: &Path, dst: &Path) -> Result<()> {
    #[cfg(windows)]
    crate::update_files::publish(tmp, dst)?;
    #[cfg(not(windows))]
    {
        std::fs::rename(tmp, dst)?;
        if let Some(parent) = dst.parent() {
            std::fs::File::open(parent)?.sync_all()?;
        }
    }
    Ok(())
}

fn copy_file_atomic(src: &Path, dst: &Path) -> Result<()> {
    let parent = dst.parent().context("path has no parent")?;
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".{}.{}.tmp",
        dst.file_name().unwrap_or_default().to_string_lossy(),
        uuid::Uuid::new_v4()
    ));
    let res = (|| -> Result<()> {
        let mut input = std::fs::File::open(src)?;
        let mut output = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)?;
        std::io::copy(&mut input, &mut output)?;
        output.sync_all()?;
        drop(output);
        publish_temp(&tmp, dst)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

impl TxWriter {
    #[cfg(test)]
    pub(super) fn new() -> Self {
        Self::with_staging_dir(std::env::temp_dir().join(format!("rl-tx-{}", uuid::Uuid::new_v4())))
    }

    pub(super) fn for_directory(directory: &Path) -> Self {
        Self::with_staging_dir(
            directory
                .join(BACKUPS)
                .join(format!(".tx-{}", uuid::Uuid::new_v4())),
        )
    }

    fn with_staging_dir(staging_dir: PathBuf) -> Self {
        Self {
            staging_dir,
            next_id: 0,
            originals: BTreeMap::new(),
        }
    }

    fn snapshot(&mut self, path: &Path) -> Result<()> {
        if self.originals.contains_key(path) {
            return Ok(());
        }
        match std::fs::symlink_metadata(path) {
            Ok(_) => {
                std::fs::create_dir_all(&self.staging_dir)?;
                let backup = self.staging_dir.join(format!("{}.bak", self.next_id));
                self.next_id += 1;
                std::fs::copy(path, &backup)
                    .with_context(|| format!("staging rollback backup for {}", path.display()))?;
                self.originals.insert(path.to_path_buf(), Some(backup));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.originals.insert(path.to_path_buf(), None);
            }
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        }
        Ok(())
    }

    pub(super) fn write(&mut self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.snapshot(path)?;
        crate::state::atomic_write(path, bytes)?;
        Ok(())
    }

    fn write_streamed(
        &mut self,
        path: &Path,
        reader: &mut impl Read,
        expected_size: u64,
        expected_sha256: &str,
        entry_name: &str,
    ) -> Result<()> {
        use std::io::Write;
        self.snapshot(path)?;
        let parent = path.parent().context("path has no parent")?;
        std::fs::create_dir_all(parent)?;
        let tmp = parent.join(format!(
            ".{}.{}.tmp",
            path.file_name().unwrap_or_default().to_string_lossy(),
            uuid::Uuid::new_v4()
        ));
        let res = (|| -> Result<()> {
            let mut output = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&tmp)?;
            let mut hasher = Sha256::new();
            let mut size = 0u64;
            let mut buf = [0u8; 64 * 1024];
            let mut limited = reader.take(MAX_ENTRY + 1);
            loop {
                let n = limited.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                size = size.saturating_add(n as u64);
                if size > MAX_ENTRY {
                    bail!("{entry_name} in the archive is too large");
                }
                hasher.update(&buf[..n]);
                output.write_all(&buf[..n])?;
            }
            if size != expected_size || hex::encode(hasher.finalize()) != expected_sha256 {
                bail!("{entry_name} in the archive was changed or damaged");
            }
            output.sync_all()?;
            drop(output);
            publish_temp(&tmp, path)?;
            Ok(())
        })();
        if res.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        res
    }

    fn remove(&mut self, path: &Path) -> Result<()> {
        self.snapshot(path)?;
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("removing {}", path.display()));
            }
        }
        Ok(())
    }

    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        read_optional(path)
    }

    pub(super) fn rollback(mut self) -> Result<()> {
        let mut errors = Vec::new();
        for (path, original) in std::mem::take(&mut self.originals).into_iter().rev() {
            match original {
                Some(backup) => {
                    if let Err(error) = copy_file_atomic(&backup, &path) {
                        errors.push(format!("rolling back {}: {error:#}", path.display()));
                    }
                }
                None => match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        errors.push(format!("rolling back {}: {error}", path.display()));
                    }
                },
            }
        }
        if !errors.is_empty() {
            bail!("{}", errors.join("; "));
        }
        Ok(())
    }
}

/// Writes `archive` over the settings of the host whose data folder is
/// `directory`. Files that only this PC has (covers, game settings files)
/// stay. Any write failure rolls back all changes made so far.
pub fn apply(archive: &Archive, directory: &Path, fresh: impl FnMut() -> String) -> Result<()> {
    let mut tx = TxWriter::for_directory(directory);
    let result = apply_inner(
        &mut tx,
        &archive.files,
        archive.manifest.secrets,
        directory,
        fresh,
    )
    .and_then(|files| {
        for (name, bytes) in archive.under(COVERS).chain(archive.under(GAME_SETTINGS)) {
            let target = folder_target(directory, name);
            if !profile_document(&target, &files) {
                tx.write(&target, bytes)?;
            }
        }
        Ok(())
    });
    match result {
        Ok(()) => Ok(()),
        Err(error) => match tx.rollback() {
            Ok(()) => Err(error),
            Err(rollback_error) => Err(error.context(format!(
                "restoring files after error failed: {rollback_error:#}"
            ))),
        },
    }
}

/// Return the active paths so older archives with a second copy of a custom
/// paired file cannot overwrite the refreshed bindings during folder restore.
fn apply_inner(
    tx: &mut TxWriter,
    files_map: &BTreeMap<String, Vec<u8>>,
    secrets: bool,
    directory: &Path,
    mut fresh: impl FnMut() -> String,
) -> Result<ProfileFiles> {
    let current = current_config(directory);
    let archived_cfg = metadata_config(files_map);
    let config = merged_config_from(archived_cfg.clone(), secrets, &current);
    let files = backup_paths(&config, directory)?;
    tx.write(&directory.join(CONFIG), config.text().as_bytes())?;
    if let Some(bytes) = files_map.get(APPS) {
        tx.write(&files.apps, bytes)?;
    }
    if let Some(bytes) = files_map.get(ALIASES) {
        // The target's console sign-in sessions (and API tokens when restoring without secrets)
        // stay as they are.
        let current = tx.read(&files.aliases)?;
        tx.write(
            &files.aliases,
            &keeping_sessions(bytes, current.as_deref(), secrets)?,
        )?;
    }
    let hooks_secrets_file = crate::webhook::secrets_path(directory);
    if secrets {
        if let Some(bytes) = files_map.get(PAIRED) {
            tx.write(&files.paired, &paired_bytes(bytes, WorkBindings::Renew)?)?;
        }
        if let Some(bytes) = files_map.get(CREDENTIALS_FILE) {
            if same_path(&files.credentials, &files.paired) {
                // `credentials_file` matches the paired-state file (or no separate credentials
                // file exists): merge sign-in fields into `files.paired` so they are read.
                let creds: Value = serde_json::from_slice(bytes)
                    .context("the archive's sunshine_credentials.json is not JSON")?;
                let mut doc = match tx.read(&files.paired)? {
                    Some(existing) => serde_json::from_slice::<Value>(&existing)
                        .context("the paired devices file is not JSON")?,
                    None => Value::Object(Default::default()),
                };
                if let (Some(dst), Some(src)) = (doc.as_object_mut(), creds.as_object()) {
                    for key in ["username", "password", "salt"] {
                        if let Some(value) = src.get(key) {
                            dst.insert(key.into(), value.clone());
                        } else {
                            dst.remove(key);
                        }
                    }
                }
                tx.write(&files.paired, &serde_json::to_vec_pretty(&doc)?)?;
            } else {
                tx.write(
                    &files.credentials,
                    &paired_bytes(bytes, WorkBindings::Strip)?,
                )?;
            }
        } else if files_map.contains_key(PAIRED) && !same_path(&files.credentials, &files.paired) {
            // The backup keeps console sign-in credentials inside sunshine_state.json;
            // a stale separate credentials file on this PC would otherwise shadow them
            // when ProfileFiles::new loads after restart.
            if config.values.contains_key("credentials_file") {
                let mut creds = serde_json::Map::new();
                if let Some(paired) = metadata_json(files_map, PAIRED) {
                    for key in ["username", "password", "salt"] {
                        if let Some(value) = paired.get(key) {
                            creds.insert(key.into(), value.clone());
                        }
                    }
                }
                tx.write(&files.credentials, &serde_json::to_vec_pretty(&creds)?)?;
            } else {
                tx.remove(&files.credentials)?;
            }
        }
        for (name, bytes) in files_map.iter().filter(|(name, _)| {
            name.strip_prefix(CREDENTIALS_DIR)
                .is_some_and(|r| r.starts_with('/'))
        }) {
            let target = folder_target(directory, name);
            if !profile_document(&target, &files) {
                tx.write(&target, bytes)?;
            }
        }
        // Restore a legacy root `wake-relay.json` entry into `credentials/wake-relay.json`
        // and clear any stale root file so non-administrators cannot read relay secrets.
        if !files_map.contains_key(WAKE_RELAY_FILE)
            && let Some(bytes) = files_map.get(LEGACY_WAKE_RELAY_FILE)
        {
            tx.write(&folder_target(directory, WAKE_RELAY_FILE), bytes)?;
        }
        if files_map.contains_key(WAKE_RELAY_FILE) || files_map.contains_key(LEGACY_WAKE_RELAY_FILE)
        {
            tx.remove(&directory.join(LEGACY_WAKE_RELAY_FILE))?;
        }
        for (name, path) in [(CERTIFICATE, &files.certificate), (KEY, &files.key)] {
            if let Some(bytes) = files_map.get(name)
                && *path != folder_target(directory, name)
            {
                tx.write(path, bytes)?;
            }
        }
        let archived = archived_webhook_secrets(files_map, &archived_cfg);
        if !archived.is_empty() {
            tx.write(
                &hooks_secrets_file,
                &crate::webhook::encode_secrets(&archived)?,
            )?;
        }
    } else {
        if let Some(backup) = metadata_json(files_map, DEVICES)
            && let Some(bytes) = tx.read(&files.paired)?
        {
            let mut paired: Value =
                serde_json::from_slice(&bytes).context("the paired devices file is not JSON")?;
            merge_devices(&mut paired, &backup);
            tx.write(&files.paired, &serde_json::to_vec_pretty(&paired)?)?;
        }
        let existing = existing_webhook_secrets(&current, directory);
        let urls = webhook_urls(&config);
        if !urls.is_empty() {
            let mut next = BTreeMap::new();
            for url in urls {
                let secret = existing
                    .get(&url)
                    .filter(|s| !s.is_empty())
                    .cloned()
                    .unwrap_or_else(&mut fresh);
                if !secret.is_empty() {
                    next.insert(url, secret);
                }
            }
            if !next.is_empty() {
                tx.write(&hooks_secrets_file, &crate::webhook::encode_secrets(&next)?)?;
            }
        }
    }
    Ok(files)
}

fn apply_staged_zip(path: &Path, directory: &Path, fresh: impl FnMut() -> String) -> Result<()> {
    let file = std::fs::File::open(path).context("the staged restore could not be opened")?;
    let inspected = inspect::scan_archive(std::io::BufReader::new(file))?;
    let file = std::fs::File::open(path).context("the staged restore could not be opened")?;
    let mut zip =
        zip::ZipArchive::new(std::io::BufReader::new(file)).context("this is not a ZIP archive")?;
    let mut tx = TxWriter::for_directory(directory);
    let result = apply_inner(
        &mut tx,
        &inspected.metadata,
        inspected.manifest.secrets,
        directory,
        fresh,
    )
    .and_then(|files| {
        for entry in inspected.manifest.files.iter().filter(|e| {
            e.path
                .strip_prefix(COVERS)
                .is_some_and(|r| r.starts_with('/'))
                || e.path
                    .strip_prefix(GAME_SETTINGS)
                    .is_some_and(|r| r.starts_with('/'))
        }) {
            let target = folder_target(directory, &entry.path);
            if profile_document(&target, &files) {
                continue;
            }
            let mut zip_entry = zip.by_name(&entry.path)?;
            tx.write_streamed(
                &target,
                &mut zip_entry,
                entry.size,
                &entry.sha256,
                &entry.path,
            )?;
        }
        Ok(())
    });
    match result {
        Ok(()) => Ok(()),
        Err(error) => match tx.rollback() {
            Ok(()) => Err(error),
            Err(rollback_error) => Err(error.context(format!(
                "restoring files after error failed: {rollback_error:#}"
            ))),
        },
    }
}

/// Applies a restore the console staged, if there is one, before the host
/// loads anything: true when one was applied. A staged archive that fails is
/// moved aside as `restore-failed.zip`, and the host starts with what it had.
pub fn apply_staged(directory: &Path, fresh: impl FnMut() -> String) -> Result<bool> {
    let backups = directory.join(BACKUPS);
    let staged = backups.join(STAGED);
    let applying = backups.join("restore-applying.zip");
    let _ = std::fs::remove_file(&applying);
    match std::fs::rename(&staged, &applying) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error).context("the staged restore could not be claimed");
        }
    }
    let result = apply_staged_zip(&applying, directory, fresh);
    match result {
        Ok(()) => {
            if let Err(error) = std::fs::remove_file(&applying) {
                tracing::warn!(
                    error = %error,
                    "applied staged restore could not be deleted cleanly; renaming aside"
                );
                let _ = std::fs::rename(&applying, backups.join("restore-done.zip"));
            }
            Ok(true)
        }
        Err(error) => {
            let _ = std::fs::rename(&applying, backups.join("restore-failed.zip"));
            Err(error)
        }
    }
}
