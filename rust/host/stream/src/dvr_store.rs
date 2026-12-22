//! Stream DVR's clips on disk and the host's one running replay buffer.
//!
//! Clips live in `dvr_directory`, or `clips` beside the configuration file: `<id>.mp4` and a
//! `<id>.json` sidecar holding its [`ClipSummary`]. A clip is written as `<id>.mp4.tmp`, synced,
//! its sidecar renamed into place, and then renamed to `<id>.mp4`, so a crash leaves at most a
//! `.tmp` file, which [`recover`] resolves at start. Room is made before each write: the oldest
//! replay clips go first, recordings are never deleted for room, and the drive keeps
//! [`quota::DISK_FLOOR_BYTES`] free.
//!
//! One stream at a time has a replay buffer: the owner's plain stream that armed first
//! ([`DvrStore::get_or_start`]); the native API and the console reach it through
//! [`DvrStore::active`].
use butterpollo_config::config::Config;
use butterpollo_media_policy::dvr::quota::{self, StoredClip};
use rubylight_native_api::dvr::{ClipKind, ClipList, ClipSummary};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod recover;
pub use recover::{Recovered, recover, recover_before};

/// Clips one page of [`page`] lists unless asked for fewer.
pub const PAGE: usize = 50;
/// The most clips one page lists.
pub const MAX_PAGE: usize = 200;
const GIB: u64 = 1 << 30;

/// The host's one running replay buffer, by session id.
#[derive(Default)]
pub struct DvrStore {
    active: Mutex<Option<(String, Arc<crate::stream::dvr::Shared>)>>,
    /// Held while clips are deleted or made room for, so two writers do not count the same
    /// free space.
    disk: Mutex<()>,
}

impl DvrStore {
    /// `session`'s running replay buffer, or the one `start` makes, registered while the lock is
    /// held, so two threads arming one stream get one worker. `None` when another stream has
    /// the replay buffer or `start` makes none; a running one is never replaced.
    pub fn get_or_start(
        &self,
        session: &str,
        start: impl FnOnce() -> Option<Arc<crate::stream::dvr::Shared>>,
    ) -> Option<Arc<crate::stream::dvr::Shared>> {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        match active.as_ref() {
            Some((id, dvr)) if id == session => return Some(dvr.clone()),
            Some(_) => return None,
            None => {}
        }
        let dvr = start()?;
        *active = Some((session.to_owned(), dvr.clone()));
        Some(dvr)
    }

    /// Forgets `session`'s replay buffer `dvr`, when it is still the running one.
    pub fn unregister(&self, session: &str, dvr: &Arc<crate::stream::dvr::Shared>) {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        if active
            .as_ref()
            .is_some_and(|(id, running)| id == session && Arc::ptr_eq(running, dvr))
        {
            *active = None;
        }
    }

    /// The running replay buffer, if a stream has one.
    pub fn active(&self) -> Option<Arc<crate::stream::dvr::Shared>> {
        let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        active.as_ref().map(|(_, dvr)| dvr.clone())
    }

    /// `session`'s replay buffer, when it has the running one.
    pub fn active_for(&self, session: &str) -> Option<Arc<crate::stream::dvr::Shared>> {
        let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        active
            .as_ref()
            .filter(|(id, _)| id == session)
            .map(|(_, dvr)| dvr.clone())
    }

    /// Deletes what must go so `incoming` more bytes fit `limit` and the drive keeps its floor
    /// after `disk_incoming` more are written (a recording counts all its bytes against the
    /// quota but only its next fragment against the drive, whose free space already shows the
    /// rest); `open` names clips being written, which are never deleted.
    pub fn make_room(
        &self,
        dir: &Path,
        incoming: u64,
        disk_incoming: u64,
        limit: u64,
        open: &[String],
    ) -> Result<Vec<String>, quota::Refusal> {
        self.make_room_with_in_flight(dir, incoming, disk_incoming, limit, open, &[])
    }

    /// [`Self::make_room`] counting `in_flight` too: synthetic open entries for bytes being
    /// written right now (a recording's `.tmp` file and a replay clip on its writer thread),
    /// which [`list`] cannot see because they have no sidecar and no `<id>.mp4` yet. Callers
    /// must not also count those bytes in `incoming` or pass their ids in `open` twice over:
    /// either `incoming` already covers the writer's own file (the recording writer), or the
    /// synthetic entry does (a replay save planned beside a running recording).
    ///
    /// After evicting, the folder is listed again and re-checked against the real free space:
    /// a delete that fails (or a Windows delete whose space is not freed yet) must not be
    /// counted as room made, so the write is refused instead of overrunning the quota.
    pub fn make_room_with_in_flight(
        &self,
        dir: &Path,
        incoming: u64,
        disk_incoming: u64,
        limit: u64,
        open: &[String],
        in_flight: &[StoredClip],
    ) -> Result<Vec<String>, quota::Refusal> {
        let _disk = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
        let in_flight_bytes: u64 = in_flight.iter().map(|clip| clip.bytes).sum();
        let free_raw = free_bytes_for(dir);
        // Fast path: `used_bytes_fast` conservatively upper-bounds `list(dir)` without opening
        // or JSON-parsing every clip sidecar on every recording fragment. When both the quota
        // and disk-floor checks already pass, no eviction is needed.
        let used_fast = used_bytes_fast(dir);
        let within_quota = used_fast
            .checked_add(in_flight_bytes)
            .and_then(|total| total.checked_add(incoming))
            .is_some_and(|total| total <= limit);
        let within_disk = free_raw.is_none_or(|free| {
            disk_incoming
                .checked_add(quota::DISK_FLOOR_BYTES)
                .is_some_and(|needed| free >= needed)
        });
        if within_quota && within_disk {
            return Ok(Vec::new());
        }
        let mut stored: Vec<StoredClip> = list(dir)
            .into_iter()
            .map(|clip| StoredClip {
                open: open.contains(&clip.id),
                id: clip.id,
                bytes: clip.size_bytes,
                created_unix_ms: clip.created_unix_ms,
                kind: match clip.kind {
                    ClipKind::Manual => quota::ClipKind::Manual,
                    _ => quota::ClipKind::Replay,
                },
            })
            .collect();
        stored.extend(in_flight.iter().cloned());
        // `plan` checks the floor against `incoming`; shift the free space so it is checked
        // against `disk_incoming`.
        let free = free_raw.map(|free| free.saturating_add(incoming.saturating_sub(disk_incoming)));
        let evict = quota::plan(&stored, incoming, limit, free, quota::DISK_FLOOR_BYTES)?;
        for id in &evict {
            match delete(dir, id) {
                Ok(_) => {
                    tracing::info!(clip = %id, "stream dvr: oldest replay clip deleted for room")
                }
                Err(error) => {
                    tracing::warn!(clip = %id, %error, "stream dvr: clip could not be deleted for room")
                }
            }
        }
        if !evict.is_empty() {
            // The plan assumed every evicted byte was freed. Trust only what is on disk now:
            // check `used_bytes_fast` first to avoid re-parsing every sidecar when room is
            // clearly sufficient, falling back to exact `list(dir)` only if an unparseable
            // sidecar might have inflated the fast estimate.
            let used_fast_now = used_bytes_fast(dir).saturating_add(in_flight_bytes);
            let fits_quota = if used_fast_now.saturating_add(incoming) <= limit {
                true
            } else {
                let used_now: u64 = list(dir)
                    .iter()
                    .map(|clip| clip.size_bytes)
                    .sum::<u64>()
                    .saturating_add(in_flight_bytes);
                used_now.saturating_add(incoming) <= limit
            };
            if !fits_quota {
                return Err(quota::Refusal::QuotaExceeded);
            }
            if let Some(free_now) = free_bytes_for(dir)
                && free_now < disk_incoming.saturating_add(quota::DISK_FLOOR_BYTES)
            {
                return Err(quota::Refusal::DiskFull);
            }
        }
        Ok(evict)
    }

    /// Deletes clip `id`, holding the disk lock; `Ok(false)` when there is no such clip.
    pub fn delete(&self, dir: &Path, id: &str) -> io::Result<bool> {
        let _disk = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
        delete(dir, id)
    }
}

/// Whether `dir` is a network or device path that Stream DVR must never open
/// ([`butterpollo_session::network_path::refused`]).
pub fn refused(dir: &Path) -> bool {
    butterpollo_session::network_path::refused(&dir.to_string_lossy()).is_some()
}

fn free_bytes_for(dir: &Path) -> Option<u64> {
    if refused(dir) {
        return None;
    }
    butterpollo_win_io::background_write::free_bytes(dir)
        .ok()
        .or_else(|| {
            dir.ancestors()
                .skip(1)
                .find(|parent| parent.exists())
                .and_then(|parent| butterpollo_win_io::background_write::free_bytes(parent).ok())
        })
}

/// NTFS stamps file mtimes from Windows' coarse (~15.6 ms) interrupt clock while
/// `SystemTime::now()` uses `GetSystemTimePreciseAsFileTime`, so a file created right
/// after `now()` can observe `mtime < now()`. Step the sweep cutoff back by 50 ms so
/// newly armed clips are never mistaken for crash leftovers from an earlier session.
const SWEEP_CLOCK_SLACK: Duration = Duration::from_millis(50);

fn sweep_cutoff() -> SystemTime {
    SystemTime::now()
        .checked_sub(SWEEP_CLOCK_SLACK)
        .unwrap_or(UNIX_EPOCH)
}

/// Resolves what a crash left in the clips folder ([`recover`]) on a thread of its own, so the
/// host starts at once. A folder that does not exist yet is left alone.
pub fn recover_at_start(h: &crate::state::Shared) {
    let dir = {
        let config = h.config.read().unwrap_or_else(PoisonError::into_inner);
        clips_dir(&h.config_path, &config)
    };
    if refused(&dir) || !dir.is_dir() {
        return;
    }
    let started = sweep_cutoff();
    let spawned = std::thread::Builder::new()
        .name("dvr-recover".into())
        .spawn(move || {
            butterpollo_win_io::background_write::lower_current_thread();
            recover_before(&dir, started);
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "stream dvr: the clips folder was not checked for unfinished clips");
    }
}

/// Sweeps the clips folder when a stream's replay buffer arms, on a thread of its own:
/// [`recover_before`] with the arm as the cutoff, so files this stream writes from here on
/// (modified after the cutoff) are never touched while the leftovers of an earlier writer —
/// orphan videos, orphan sidecars and a stale `.tmp` its owner never finished — are resolved
/// before the new worker plans quota against them.
pub fn sweep_at_arm(dir: &Path) {
    if refused(dir) || !dir.is_dir() {
        return;
    }
    let started = sweep_cutoff();
    let dir = dir.to_owned();
    let spawned = std::thread::Builder::new()
        .name("dvr-sweep".into())
        .spawn(move || {
            butterpollo_win_io::background_write::lower_current_thread();
            recover_before(&dir, started);
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "stream dvr: the clips folder was not swept when the replay buffer armed");
    }
}

/// The clips folder: `dvr_directory` (relative paths resolved beside the configuration file),
/// or `clips` beside the configuration file.
pub fn clips_dir(config_path: &Path, config: &Config) -> PathBuf {
    let base = || {
        config_path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
    };
    match config.dvr_directory() {
        Some(path) if refused(&path) || path.is_absolute() => path,
        Some(path) => match base() {
            Some(dir) => dir.join(path),
            None => path,
        },
        None => base().map_or_else(|| PathBuf::from("clips"), |dir| dir.join("clips")),
    }
}

/// The clips quota in bytes (`dvr_quota_gb`).
pub fn quota_bytes(config: &Config) -> u64 {
    u64::from(config.dvr_quota_gb()) * GIB
}

/// `dir` exists (it is made if missing) and takes files.
pub fn writable(dir: &Path) -> bool {
    static WRITE_CHECK_SEQ: AtomicU64 = AtomicU64::new(0);
    if refused(dir) || std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let seq = WRITE_CHECK_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe = dir.join(format!(".write-check-{}-{seq}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Whether clips can go to `dir`, found without writing: a folder that is not read-only, or
/// one not made yet under a folder that exists.
pub fn available(dir: &Path) -> bool {
    if refused(dir) {
        return false;
    }
    match std::fs::metadata(dir) {
        Ok(meta) => meta.is_dir() && !meta.permissions().readonly(),
        Err(_) => dir
            .ancestors()
            .skip(1)
            .find(|parent| parent.exists())
            .is_some_and(Path::is_dir),
    }
}

/// The path of clip `id`'s video.
pub fn video_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.mp4"))
}

/// The path clip `id` is written to before it is complete.
pub fn temp_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.mp4.tmp"))
}

fn sidecar_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}

/// The sidecar a recording keeps while it runs, so a recording cut short by a crash keeps its
/// game and size when [`recover`] salvages it.
pub fn draft_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json.tmp"))
}

/// A new clip id, `YYYYMMDD-HHMMSS-<kind>-<4 hex>` in the PC's local time.
pub fn new_id(kind: ClipKind, now: SystemTime) -> String {
    let unix = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let local = butterpollo_win_io::local_time::utc_to_local(unix).unwrap_or(unix as i64);
    let stamp = time::OffsetDateTime::from_unix_timestamp(local).map_or_else(
        |_| local.to_string(),
        |t| {
            format!(
                "{:04}{:02}{:02}-{:02}{:02}{:02}",
                t.year(),
                u8::from(t.month()),
                t.day(),
                t.hour(),
                t.minute(),
                t.second()
            )
        },
    );
    let kind = match kind {
        ClipKind::Manual => "manual",
        _ => "replay",
    };
    format!("{stamp}-{kind}-{:04x}", rand::random::<u16>())
}

/// Writes `summary` as clip `summary.id`'s sidecar: to a `.tmp` name, synced, then renamed.
pub fn write_sidecar(dir: &Path, summary: &ClipSummary) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(summary).map_err(io::Error::other)?;
    let draft = draft_path(dir, &summary.id);
    write_synced(&draft, &json)?;
    std::fs::rename(&draft, sidecar_path(dir, &summary.id))
}

/// Writes a recording's draft sidecar (see [`draft_path`]).
pub fn write_draft(dir: &Path, summary: &ClipSummary) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(summary).map_err(io::Error::other)?;
    write_synced(&draft_path(dir, &summary.id), &json)
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Every saved clip with its sidecar, newest first. Sizes are the files' own.
pub fn list(dir: &Path) -> Vec<ClipSummary> {
    if refused(dir) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut clips: Vec<ClipSummary> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let id = name.strip_suffix(".json")?;
            if !quota::valid_clip_id(id) {
                return None;
            }
            let size = std::fs::metadata(video_path(dir, id)).ok()?.len();
            let text = std::fs::read(entry.path()).ok()?;
            let mut clip: ClipSummary = serde_json::from_slice(&text).ok()?;
            clip.id = id.to_owned();
            clip.size_bytes = size;
            Some(clip)
        })
        .collect();
    clips.sort_by(|a, b| {
        b.created_unix_ms
            .cmp(&a.created_unix_ms)
            .then_with(|| b.id.cmp(&a.id))
    });
    clips
}

/// The bytes the clips take.
pub fn used_bytes(clips: &[ClipSummary]) -> u64 {
    clips.iter().map(|clip| clip.size_bytes).sum()
}

/// Fast quota scan for `dvr::status()` polling: sums valid `<id>.mp4` lengths that have a
/// matching `<id>.json` sidecar in one directory pass without opening or JSON-parsing sidecars.
pub fn used_bytes_fast(dir: &Path) -> u64 {
    if refused(dir) {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut sidecars = std::collections::HashSet::new();
    let mut videos: Vec<(String, u64)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if let Some(id) = name.strip_suffix(".json") {
            if quota::valid_clip_id(id) {
                sidecars.insert(id.to_owned());
            }
        } else if let Some(id) = name.strip_suffix(".mp4")
            && quota::valid_clip_id(id)
            && let Ok(meta) = entry.metadata()
            && meta.is_file()
        {
            videos.push((id.to_owned(), meta.len()));
        }
    }
    videos
        .into_iter()
        .filter(|(id, _)| sidecars.contains(id))
        .map(|(_, len)| len)
        .sum()
}

/// Encodes a `(created_unix_ms, id)` pagination cursor using a URL-safe `.` separator so
/// pagination remains monotonic even if the anchor clip is later deleted or evicted by quota.
fn encode_cursor(clip: &ClipSummary) -> String {
    format!("{}.{}", clip.created_unix_ms, clip.id)
}

/// One page of `clips` (newest first): `limit` (default [`PAGE`], at most [`MAX_PAGE`]) after
/// the clip named by `cursor`.
pub fn page(
    clips: Vec<ClipSummary>,
    limit: Option<usize>,
    cursor: Option<&str>,
    quota_limit_bytes: u64,
) -> ClipList {
    let quota_used_bytes = used_bytes(&clips);
    let start = match cursor {
        None | Some("") => 0,
        Some(cursor) => {
            if let Some((ts_str, id)) = cursor.split_once('.')
                && let Ok(ts) = ts_str.parse::<u64>()
                && !id.is_empty()
            {
                clips
                    .iter()
                    .position(|clip| (clip.created_unix_ms, clip.id.as_str()) < (ts, id))
                    .unwrap_or(clips.len())
            } else {
                // Legacy bare clip-id cursor: if the anchor was deleted, do not wrap back to 0.
                clips
                    .iter()
                    .position(|clip| clip.id == cursor)
                    .map_or(clips.len(), |at| at + 1)
            }
        }
    };
    let limit = limit.unwrap_or(PAGE).clamp(1, MAX_PAGE);
    let page: Vec<ClipSummary> = clips.into_iter().skip(start).take(limit + 1).collect();
    let next_cursor = (page.len() > limit).then(|| encode_cursor(&page[limit - 1]));
    ClipList {
        clips: page.into_iter().take(limit).collect(),
        next_cursor,
        quota_used_bytes,
        quota_limit_bytes,
    }
}

/// Deletes clip `id`'s video and sidecar; `Ok(false)` when it has neither. Refuses an id that
/// is not a clip id, so no path outside the folder can be named.
pub fn delete(dir: &Path, id: &str) -> io::Result<bool> {
    if refused(dir) || !quota::valid_clip_id(id) {
        return Ok(false);
    }
    let mut found = false;
    for path in [video_path(dir, id), sidecar_path(dir, id)] {
        match std::fs::remove_file(&path) {
            Ok(()) => found = true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(found)
}

/// Clip `id`'s summary, when it is saved. Reads its video metadata and sidecar directly without
/// scanning the directory.
pub fn find(dir: &Path, id: &str) -> Option<ClipSummary> {
    if refused(dir) || !quota::valid_clip_id(id) {
        return None;
    }
    let size = std::fs::metadata(video_path(dir, id)).ok()?.len();
    let text = std::fs::read(sidecar_path(dir, id)).ok()?;
    let mut clip: ClipSummary = serde_json::from_slice(&text).ok()?;
    clip.id = id.to_owned();
    clip.size_bytes = size;
    Some(clip)
}

#[cfg(test)]
mod tests;
