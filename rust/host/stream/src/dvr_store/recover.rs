//! Stream DVR's recovery when the host starts: what a crash left in the clips folder.
//!
//! A `<id>.mp4.tmp` whose sidecar was already renamed into place was written and synced in
//! full, so it becomes `<id>.mp4`. Any other `.mp4.tmp` is a clip or recording cut short: its
//! complete fragments are kept as `<id>-recovered.mp4` (the fragmented MP4 is flushed every
//! fragment), with the draft sidecar's game and the salvaged length, and a file without one
//! complete fragment is deleted so torn bytes never count against the quota.
use super::{draft_path, sidecar_path, temp_path, video_path, write_sidecar};
use butterpollo_media_policy::dvr::{quota, recover::salvage};
use rubylight_native_api::dvr::{ClipKind, ClipSummary};
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// Serializes concurrent startup recovery and replay-arm sweeps so two threads never
/// race on the same `.mp4.tmp` or `.json.tmp` file.
static RECOVER_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SalvageOutcome {
    /// Complete fragments were recovered and renamed to `<id>-recovered.mp4`.
    Salvaged,
    /// The file had zero complete fragments (or an invalid recovered id) and can be deleted.
    Empty,
    /// A transient I/O, sidecar, or rename failure occurred; keep `.tmp` files for retry.
    Failed,
}

/// What [`recover`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recovered {
    /// Complete clips renamed into place.
    pub completed: u32,
    /// Cut-short files kept as `-recovered` clips.
    pub salvaged: u32,
    /// Torn files deleted.
    pub deleted: u32,
    /// Orphan videos and sidecars deleted (a video with no sidecar, a sidecar whose video and
    /// `.tmp` are gone).
    pub swept: u32,
    /// Bytes the swept orphans took, so the room the sweep freed is visible in the log.
    pub swept_bytes: u64,
}

/// Resolves every `.tmp` file in `dir`; see the module documentation.
pub fn recover(dir: &Path) -> Recovered {
    recover_before(dir, SystemTime::now())
}

/// [`recover`] for the files last written before `cutoff`: a stream that started since writes
/// its own.
pub fn recover_before(dir: &Path, cutoff: SystemTime) -> Recovered {
    if super::refused(dir) {
        return Recovered::default();
    }
    let _recover = RECOVER_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let old = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| modified < cutoff)
    };
    let mut done = Recovered::default();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return done;
    };
    let names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    for name in &names {
        if name.starts_with(".write-check-") {
            let probe = dir.join(name);
            if old(&probe) {
                let _ = std::fs::remove_file(&probe);
            }
            continue;
        }
        let Some(id) = name.strip_suffix(".mp4.tmp") else {
            continue;
        };
        if !quota::valid_clip_id(id) || !old(&temp_path(dir, id)) {
            continue;
        }
        if sidecar_path(dir, id).exists() {
            match std::fs::rename(temp_path(dir, id), video_path(dir, id)) {
                Ok(()) => {
                    done.completed += 1;
                    let _ = std::fs::remove_file(draft_path(dir, id));
                }
                Err(error) => {
                    tracing::warn!(clip = id, %error, "stream dvr: a complete clip could not be renamed")
                }
            }
        } else {
            match salvage_one(dir, id) {
                SalvageOutcome::Salvaged => {
                    done.salvaged += 1;
                    let _ = std::fs::remove_file(draft_path(dir, id));
                }
                SalvageOutcome::Empty => {
                    let _ = std::fs::remove_file(temp_path(dir, id));
                    let _ = std::fs::remove_file(draft_path(dir, id));
                    done.deleted += 1;
                }
                SalvageOutcome::Failed => {
                    // Keep both `<id>.mp4.tmp` and `<id>.json.tmp` so a later pass can
                    // retry once the transient lock or disk error clears.
                }
            }
        }
    }
    // Drafts without a video left (their recording never wrote a byte).
    for name in &names {
        if let Some(id) = name.strip_suffix(".json.tmp")
            && quota::valid_clip_id(id)
            && !temp_path(dir, id).exists()
            && old(&draft_path(dir, id))
        {
            let _ = std::fs::remove_file(draft_path(dir, id));
        }
    }
    // Orphans the write order can still leave behind: a video whose sidecar never landed and
    // a sidecar whose video (and the `.tmp` it was about to be renamed from) is gone — a
    // replay write that failed between writing its sidecar and renaming its video leaves the
    // latter. A sidecar beside a live `.tmp` is a write in progress and stays. Only files
    // older than the cutoff go, so a running writer's files are never swept.
    for name in &names {
        let swept_path = if let Some(id) = name.strip_suffix(".mp4")
            && quota::valid_clip_id(id)
            && !sidecar_path(dir, id).exists()
        {
            Some(video_path(dir, id))
        } else if let Some(id) = name.strip_suffix(".json")
            && quota::valid_clip_id(id)
            && !video_path(dir, id).exists()
            && !temp_path(dir, id).exists()
        {
            Some(sidecar_path(dir, id))
        } else {
            None
        };
        let Some(path) = swept_path.filter(|path| old(path)) else {
            continue;
        };
        let bytes = std::fs::metadata(&path).map_or(0, |meta| meta.len());
        match std::fs::remove_file(&path) {
            Ok(()) => {
                done.swept += 1;
                done.swept_bytes = done.swept_bytes.saturating_add(bytes);
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "stream dvr: an orphaned clip file could not be swept")
            }
        }
    }
    if done != Recovered::default() {
        tracing::info!(
            completed = done.completed,
            salvaged = done.salvaged,
            deleted = done.deleted,
            swept = done.swept,
            swept_bytes = done.swept_bytes,
            "stream dvr: clips left by an unexpected stop resolved"
        );
    }
    done
}

/// Keeps the complete fragments of `<id>.mp4.tmp` as `<id>-recovered.mp4`.
/// Returns [`SalvageOutcome::Failed`] on transient I/O errors so the caller preserves
/// salvageable recordings instead of deleting them.
fn salvage_one(dir: &Path, id: &str) -> SalvageOutcome {
    const SUFFIX: &str = "-recovered";
    let max_stem = quota::MAX_CLIP_ID_LEN.saturating_sub(SUFFIX.len());
    let stem = &id[..id.len().min(max_stem)];
    let recovered = format!("{stem}{SUFFIX}");
    if !quota::valid_clip_id(&recovered) {
        return SalvageOutcome::Empty;
    }
    let path = temp_path(dir, id);
    let result = (|| -> std::io::Result<Option<u64>> {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)?;
        let found = salvage(&mut file)?;
        if found.fragments == 0 {
            return Ok(None);
        }
        file.set_len(found.valid_len)?;
        if let Some((offset, bytes)) = &found.mehd_patch {
            file.seek(SeekFrom::Start(*offset))?;
            file.write_all(bytes)?;
        }
        file.sync_all()?;
        Ok(Some(found.duration_us))
    })();
    let duration_us = match result {
        Ok(Some(duration_us)) => duration_us,
        Ok(None) => return SalvageOutcome::Empty,
        Err(error) => {
            tracing::warn!(clip = id, %error, "stream dvr: a cut-short clip could not be read; keeping for retry");
            return SalvageOutcome::Failed;
        }
    };
    let mut summary = std::fs::read(draft_path(dir, id))
        .ok()
        .and_then(|text| serde_json::from_slice::<ClipSummary>(&text).ok())
        .unwrap_or_else(|| ClipSummary {
            app_title: "Unknown".into(),
            container: "mp4".into(),
            // A recording writes its draft first: without one, it was a replay clip.
            kind: ClipKind::Replay,
            ..Default::default()
        });
    summary.id = recovered.clone();
    summary.recovered = true;
    summary.duration_ms = duration_us / 1000;
    summary.size_bytes = std::fs::metadata(&path).map_or(0, |m| m.len());
    if summary.created_unix_ms == 0 {
        // No draft named when this was written; the `.tmp` file's own time is the best stamp
        // there is (an epoch-0 clip would sort oldest and be evicted first).
        summary.created_unix_ms = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |age| age.as_millis() as u64);
    }
    if summary.app_title.is_empty() {
        summary.app_title = "Unknown".into();
    }
    if summary.container.is_empty() {
        summary.container = "mp4".into();
    }
    // Sidecar first, then the rename — the same order every writer uses, so a stop between
    // the two leaves an orphan sidecar for the sweep above, never a video no clip names.
    if let Err(error) = write_sidecar(dir, &summary) {
        let _ = std::fs::remove_file(draft_path(dir, &recovered));
        tracing::warn!(clip = id, %error, "stream dvr: a cut-short clip could not be kept; keeping for retry");
        return SalvageOutcome::Failed;
    }
    if let Err(error) = std::fs::rename(&path, video_path(dir, &recovered)) {
        tracing::warn!(clip = id, %error, "stream dvr: a cut-short clip could not be kept; keeping for retry");
        let _ = std::fs::remove_file(sidecar_path(dir, &recovered));
        return SalvageOutcome::Failed;
    }
    tracing::info!(clip = %recovered, duration_ms = summary.duration_ms, "stream dvr: kept the complete part of a cut-short clip");
    SalvageOutcome::Salvaged
}
