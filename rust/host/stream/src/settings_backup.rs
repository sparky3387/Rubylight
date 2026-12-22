//! Settings backup and restore from the console's Troubleshoot page and the
//! tray (docs/configuration.md, "Settings backup and restore"; the archive
//! and its checks are `butterpollo_session::settings_backup`).
//!
//! A restore runs in three steps: `inspect` checks an uploaded archive, keeps
//! it as `backups/pending-<id>.zip` and answers what it changes; `restore`
//! saves the current state, with its secrets, as `backups/before-restore-*`,
//! stages the pending archive and restarts the host; the next start applies
//! it before anything is loaded (`Host::load`).
use crate::state::Shared;
use anyhow::{Context, Result, bail};
use butterpollo_session::settings_backup as core;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const PENDING_PREFIX: &str = "pending-";
/// Before-restore archives kept; older ones are removed.
const KEEP_BEFORE_RESTORE: usize = 5;
/// Minimum age before an abandoned `.inspect-*.tmp` upload is swept by another request.
const INSPECT_TEMP_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(15 * 60);

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn fresh_secret() -> String {
    hex::encode(butterpollo_crypto::crypto::random::<32>())
}

/// Applies a staged restore at start; the message for the console when one
/// failed. Also sweeps leftover support bundle zips from previous runs.
pub fn apply_staged(directory: &Path) -> std::result::Result<(), String> {
    crate::maintenance::sweep_support_bundles_once(directory);
    match core::apply_staged(directory, fresh_secret) {
        Ok(true) => {
            tracing::info!("settings restored from a backup");
            Ok(())
        }
        Ok(false) => Ok(()),
        Err(error) => {
            tracing::error!(error = %format!("{error:#}"), "the staged settings restore failed");
            Err(format!(
                "The settings restore failed and the previous settings were kept: {error:#}. The archive was kept as backups\\restore-failed.zip."
            ))
        }
    }
}

/// The archive's file name, with the date and time (UTC).
pub fn file_name(secrets: bool) -> String {
    let now = time::OffsetDateTime::now_utc();
    let stamp = format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );
    if secrets {
        format!("rubylight-settings-{stamp}-with-secrets.zip")
    } else {
        format!("rubylight-settings-{stamp}.zip")
    }
}

/// Removes a temporary export file if writing or promoting it fails.
struct TempCleanup(Option<PathBuf>);

impl Drop for TempCleanup {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Streams the current settings directly to `destination` via a sibling temp file, avoiding
/// buffering a second full copy of the archive in RAM.
fn export_to_file(directory: &Path, secrets: bool, destination: &Path) -> Result<()> {
    let parent = destination
        .parent()
        .context("backup destination has no parent folder")?;
    let temp = parent.join(format!(".export-{}.tmp", uuid::Uuid::new_v4()));
    let mut cleanup = TempCleanup(Some(temp.clone()));
    {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        core::export(
            directory,
            secrets,
            env!("CARGO_PKG_VERSION"),
            now_unix(),
            &mut file,
        )?;
        file.sync_all()?;
    }
    std::fs::rename(&temp, destination)?;
    cleanup.0 = None;
    Ok(())
}

/// The current settings as an archive in memory.
pub fn export(directory: &Path, secrets: bool) -> Result<Vec<u8>> {
    let mut out = std::io::Cursor::new(Vec::new());
    core::export(
        directory,
        secrets,
        env!("CARGO_PKG_VERSION"),
        now_unix(),
        &mut out,
    )?;
    Ok(out.into_inner())
}

fn backups(directory: &Path) -> PathBuf {
    directory.join(core::BACKUPS)
}

pub fn ensure_backups_dir(directory: &Path) -> Result<PathBuf> {
    let folder = backups(directory);
    if butterpollo_win_io::process::is_system() {
        match std::fs::symlink_metadata(&folder) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                butterpollo_win_io::process::create_folder_administrators_only(&folder)?;
            }
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        butterpollo_win_io::process::restrict_to_administrators(&folder)
            .with_context(|| format!("securing {}", folder.display()))?;
    } else {
        std::fs::create_dir_all(&folder)?;
    }
    Ok(folder)
}

/// The pending archive an `inspect` answered with `token`.
fn pending(directory: &Path, token: &str) -> Result<PathBuf> {
    if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("the restore token is not valid; upload the backup again");
    }
    let path = backups(directory).join(format!("{PENDING_PREFIX}{token}.zip"));
    if !path.is_file() {
        bail!("the uploaded backup is gone; upload it again");
    }
    Ok(path)
}

fn remove_pending(directory: &Path, except: Option<&Path>) {
    let Ok(entries) = std::fs::read_dir(backups(directory)) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        if Some(path.as_path()) == except {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(PENDING_PREFIX) {
            let _ = std::fs::remove_file(path);
        } else if name.starts_with(".inspect-") && name.ends_with(".tmp") {
            let stale = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age >= INSPECT_TEMP_MAX_AGE);
            if stale {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// Validates a streamed temporary archive on disk without buffering its payload in RAM, promotes
/// it to `backups/pending-<token>.zip`, and returns the restore token and summary.
pub fn inspect_file(directory: &Path, staged_temp: &Path) -> Result<Value> {
    let file = std::fs::File::open(staged_temp).context("the uploaded backup could not be read")?;
    if file.metadata()?.len() > core::MAX_ARCHIVE {
        bail!("the archive is too large");
    }
    let summary = core::inspect_reader(std::io::BufReader::new(file), directory)?;
    let token = hex::encode(butterpollo_crypto::crypto::random::<16>());
    let folder = ensure_backups_dir(directory)?;
    let path = folder.join(format!("{PENDING_PREFIX}{token}.zip"));
    std::fs::rename(staged_temp, &path).context("the uploaded backup could not be kept")?;
    remove_pending(directory, Some(&path));
    Ok(json!({"status": true, "token": token, "summary": summary}))
}

/// Checks an uploaded archive and keeps it for `restore`: the token and what
/// a restore changes.
pub fn inspect(directory: &Path, bytes: &[u8]) -> Result<Value> {
    if bytes.len() as u64 > core::MAX_ARCHIVE {
        bail!("the archive is too large");
    }
    let summary = core::inspect_reader(std::io::Cursor::new(bytes), directory)?;
    let token = hex::encode(butterpollo_crypto::crypto::random::<16>());
    let folder = ensure_backups_dir(directory)?;
    let path = folder.join(format!("{PENDING_PREFIX}{token}.zip"));
    butterpollo_session::state::atomic_write(&path, bytes)?;
    remove_pending(directory, Some(&path));
    Ok(json!({"status": true, "token": token, "summary": summary}))
}

/// Saves the current state, stages the pending archive and asks for a
/// restart. Refused while the host is not idle (stream, launch/stop, app, display, or update).
pub fn restore(h: &Shared, token: &str) -> Result<Value> {
    let _idle = crate::power_action::idle(h).ok_or(Busy)?;
    let directory = &h.directory;
    let path = pending(directory, token)?;
    // The pending file is checked again: it sat on disk since `inspect`.
    core::verify(std::io::BufReader::new(std::fs::File::open(&path)?))
        .context("the uploaded backup can no longer be read")?;
    let folder = ensure_backups_dir(directory)?;
    let before = folder.join(format!("before-restore-{}.zip", now_unix()));
    export_to_file(directory, true, &before)
        .context("the current settings could not be saved first, so nothing was restored")?;
    prune_before_restore(directory);
    std::fs::rename(&path, folder.join(core::STAGED)).context("the backup could not be staged")?;
    remove_pending(directory, None);
    tracing::info!(saved = %before.display(), "settings restore staged; restarting");
    h.request_stop("settings_restore_restart", true);
    Ok(
        json!({"status": true, "saved": before.file_name().map(|n| n.to_string_lossy().into_owned())}),
    )
}

fn prune_before_restore(directory: &Path) {
    let Ok(entries) = std::fs::read_dir(backups(directory)) else {
        return;
    };
    let mut saved: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("before-restore-") && n.ends_with(".zip"))
        })
        .collect();
    saved.sort();
    let excess = saved.len().saturating_sub(KEEP_BEFORE_RESTORE);
    for path in saved.into_iter().take(excess) {
        let _ = std::fs::remove_file(path);
    }
}

/// A restore refused because a device is connected.
#[derive(Debug)]
pub struct Busy;
impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a device is connected; restore the settings when no device streams")
    }
}
impl std::error::Error for Busy {}

/// The tray's "Back up settings": an archive without secrets in the signed-in
/// user's Documents\Rubylight folder.
pub fn export_from_tray(h: &Shared) -> Result<PathBuf> {
    let environment = butterpollo_win_io::process::user_environment()?;
    let profile = environment
        .get("USERPROFILE")
        .context("the signed-in user's profile folder is unknown")?;
    let target_dir = Path::new(profile).join("Documents").join("Rubylight");
    let path = target_dir.join(file_name(false));
    let staged_folder = ensure_backups_dir(&h.directory)?;
    let staged = staged_folder.join(format!(".tray-export-{}.tmp", uuid::Uuid::new_v4()));
    let _staged_cleanup = TempCleanup(Some(staged.clone()));
    {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&staged)?;
        core::export(
            &h.directory,
            false,
            env!("CARGO_PKG_VERSION"),
            now_unix(),
            &mut file,
        )?;
        file.sync_all()?;
    }
    let mut source = std::fs::File::open(&staged)?;
    let user_temp = target_dir.join(format!(".rubylight-export-{}.tmp", uuid::Uuid::new_v4()));
    let mut dest =
        butterpollo_win_io::user_folder::as_user(|| -> std::io::Result<std::fs::File> {
            std::fs::create_dir_all(&target_dir)?;
            std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&user_temp)
        })
        .map_err(anyhow::Error::from)??;
    let copy_result = (|| -> std::io::Result<()> {
        std::io::copy(&mut source, &mut dest)?;
        dest.sync_all()?;
        Ok(())
    })();
    drop(dest);
    if let Err(error) = copy_result {
        let _ = butterpollo_win_io::user_folder::as_user(|| std::fs::remove_file(&user_temp));
        return Err(error.into());
    }
    let rename_result =
        butterpollo_win_io::user_folder::as_user(|| std::fs::rename(&user_temp, &path))
            .map_err(anyhow::Error::from)?;
    if let Err(error) = rename_result {
        let _ = butterpollo_win_io::user_folder::as_user(|| std::fs::remove_file(&user_temp));
        return Err(error.into());
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn tempdir() -> Temp {
        let path = std::env::temp_dir().join(format!("rubylight-backup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Temp(path)
    }

    #[test]
    fn settings_backup_inspect_keeps_one_pending_archive_and_restore_needs_its_token() {
        let source = tempdir();
        std::fs::write(source.path().join("sunshine.conf"), "sunshine_name = Den\n").unwrap();
        let bytes = export(source.path(), false).unwrap();

        let target = tempdir();
        let first = inspect(target.path(), &bytes).unwrap();
        let second = inspect(target.path(), &bytes).unwrap();
        let token = second["token"].as_str().unwrap();
        assert_ne!(first["token"], second["token"]);
        assert!(pending(target.path(), first["token"].as_str().unwrap()).is_err());
        assert!(pending(target.path(), token).is_ok());
        assert!(pending(target.path(), "../../sunshine").is_err());
        let changes = second["summary"]["changes"].as_array().unwrap();
        assert!(
            changes.iter().any(|c| c["item"] == "settings"
                && c["detail"].as_str().unwrap().contains("sunshine_name"))
        );
        assert!(inspect(target.path(), b"not a zip").is_err());
    }

    #[test]
    fn settings_backup_keeps_the_newest_before_restore_archives() {
        let dir = tempdir();
        let folder = backups(dir.path());
        std::fs::create_dir_all(&folder).unwrap();
        for stamp in 1..=7 {
            std::fs::write(folder.join(format!("before-restore-{stamp}.zip")), "x").unwrap();
        }
        std::fs::write(folder.join(core::STAGED), "x").unwrap();
        prune_before_restore(dir.path());
        let mut left: Vec<String> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "before-restore-3.zip",
                "before-restore-4.zip",
                "before-restore-5.zip",
                "before-restore-6.zip",
                "before-restore-7.zip",
                core::STAGED,
            ]
        );
        assert!(file_name(true).ends_with("-with-secrets.zip"));
        assert!(file_name(false).starts_with("rubylight-settings-"));
    }

    #[test]
    fn restore_refuses_when_host_is_busy_with_transition_app_or_update() {
        let f = crate::state::test_support::Fixture::new();

        {
            let _transition = f.host.launch_transition.lock().unwrap();
            let err = restore(&f.host, "missing-token").unwrap_err();
            assert!(
                err.is::<Busy>(),
                "held launch_transition must refuse: {err}"
            );
        }

        *f.host.current_app.lock().unwrap() = Some(
            crate::process::RunningApp::with_environment(
                &butterpollo_session::state::App::desktop(),
                Default::default(),
            )
            .unwrap(),
        );
        let err = restore(&f.host, "missing-token").unwrap_err();
        assert!(err.is::<Busy>(), "running app must refuse: {err}");
        *f.host.current_app.lock().unwrap() = None;

        *f.host.updates.lock().unwrap() = json!({ "phase": "installing" });
        let err = restore(&f.host, "missing-token").unwrap_err();
        assert!(err.is::<Busy>(), "installing update must refuse: {err}");
    }
}
