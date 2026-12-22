//! Durable display restoration after an abort, crash or service termination.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

#[cfg(test)]
use std::{os::windows::io::AsRawHandle, process::Command};
#[cfg(test)]
use windows::Win32::{Foundation::*, System::Threading::*};

mod dpi;
mod dpi_settle;
mod hooks;
mod restore;
mod watcher;

pub use dpi::{DpiBaseline, join_pending_restore, settle_scale, while_leasing};
pub use hooks::{RecoveryHooks, initialize_with, set_hooks, wait_and_recover_with};
pub(crate) use restore::restore_mode_needed;
#[cfg(test)]
use restore::{
    ABSENT_EXPIRY_GRACE, expired_absent, restore_scale_needed, restored, restored_all,
    retain_drifted_baseline,
};
use restore::{RecoverScope, recover, recover_with_scope};
pub use watcher::wait_and_recover;
#[cfg(test)]
use watcher::{KILLED_WATCH_EXIT_MS, stop_watch, wait_for_watch, watch_done};
use watcher::{finish_watch, identity, lock, watch};

type Mode = (u32, u32, u32);
#[derive(Clone, Default, Serialize, Deserialize)]
struct Entry {
    output: String,
    mode: Option<(Mode, Mode)>,
    #[serde(default)]
    mode_rate: Option<(Mode, Mode)>,
    /// The recorded `mode_rate` applied value is the mode requested before the
    /// apply, not the one the display actually took. Recovery restores the
    /// original regardless for such an entry: after a crash it cannot tell
    /// which mode actually landed.
    #[serde(default)]
    mode_rate_requested: bool,
    hdr: Option<(bool, bool)>,
    #[serde(default)]
    position: Option<(
        butterpollo_media_policy::topology::Position,
        butterpollo_media_policy::topology::Position,
    )>,
    #[serde(default)]
    profile: Option<(Option<String>, String, bool)>,
    #[serde(default)]
    external: bool,
    #[serde(default)]
    audio: bool,
    #[serde(default)]
    microphone: bool,
    #[serde(default)]
    arrangement: Option<(
        crate::display::Snapshot,
        Vec<butterpollo_media_policy::topology::Node>,
    )>,
    #[serde(default)]
    baseline: Option<(crate::display::Snapshot, Vec<String>)>,
    #[serde(default)]
    activation: Option<(
        crate::display::Snapshot,
        Vec<butterpollo_media_policy::topology::Node>,
    )>,
    /// A `DISPLAYCONFIG_ROTATION`, (original, applied).
    #[serde(default)]
    rotation: Option<(u32, u32)>,
    /// The Windows scale in percent, (original, applied).
    #[serde(default)]
    scale: Option<(u32, u32)>,
    /// The recorded `scale` applied value is the one requested before the
    /// apply: after a crash, recovery puts the original back whenever the
    /// display shows anything else, as it cannot tell what landed.
    #[serde(default)]
    scale_requested: bool,
    /// Every physical display's Windows scale (device id to percent) from
    /// before a virtual display joined the desktop ([`DpiBaseline`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dpi_baseline: Option<BTreeMap<String, u32>>,
    /// Inherited from a prior crashed host while this process already started streaming.
    #[serde(default, skip_serializing_if = "is_false")]
    stale: bool,
    /// Independent crash-staleness flag for `profile` so adopting or mutating
    /// `Guard` settings on the same display never orphans a crashed ICC profile,
    /// and a live `profile()` call on a display with stale `Guard` fields is never
    /// mistakenly reverted by `StaleOnly` recovery. `None` falls back to `stale`
    /// for journals serialized by older hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile_stale: Option<bool>,
    /// Independent crash-staleness flag for `position`, with the same semantics
    /// as `profile_stale`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    position_stale: Option<bool>,
    /// Recorded for a Rubylight virtual display: the driver removes it with
    /// its host, so an absent virtual entry expires on its second
    /// consecutive absence instead of being kept for a display that will
    /// never return as-is.
    #[serde(default, skip_serializing_if = "is_false")]
    virtual_display: bool,
    /// Unix-epoch millis when recovery first found this display absent from
    /// every available target. A physical entry absent this long
    /// ([`restore::ABSENT_EXPIRY_GRACE`]) is quarantined aside and dropped,
    /// so a display unplugged for good cannot pend recovery forever; a
    /// virtual entry expires at the next recovery that still finds it
    /// absent (see [`restore::expired_absent`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    absent_since_unix_ms: Option<u64>,
}
fn is_false(value: &bool) -> bool {
    !*value
}
impl Entry {
    /// What recovery keeps until each restore succeeds. The arrangement is
    /// restored before this copy is taken and re-added only if it failed.
    fn display_settings(&self) -> Self {
        Self {
            output: self.output.clone(),
            profile: self.profile.clone(),
            hdr: self.hdr,
            mode: self.mode,
            mode_rate: self.mode_rate,
            mode_rate_requested: self.mode_rate_requested,
            position: self.position,
            external: self.external,
            audio: self.audio,
            microphone: self.microphone,
            baseline: self.baseline.clone(),
            activation: self.activation.clone(),
            rotation: self.rotation,
            scale: self.scale,
            scale_requested: self.scale_requested,
            dpi_baseline: self.dpi_baseline.clone(),
            virtual_display: self.virtual_display,
            absent_since_unix_ms: self.absent_since_unix_ms,
            profile_stale: self.profile_stale,
            position_stale: self.position_stale,
            ..Default::default()
        }
    }
    fn mark_all_stale(&mut self) {
        self.stale = true;
        self.profile_stale = Some(self.profile.is_some());
        self.position_stale = Some(self.position.is_some());
    }
    fn is_profile_stale(&self) -> bool {
        self.profile.is_some() && self.profile_stale.unwrap_or(self.stale)
    }
    fn is_position_stale(&self) -> bool {
        self.position.is_some() && self.position_stale.unwrap_or(self.stale)
    }
    fn has_live_subsystem(&self) -> bool {
        (self.guard_pending() && !self.stale)
            || (self.profile.is_some() && !self.is_profile_stale())
            || (self.position.is_some() && !self.is_position_stale())
    }
    fn guard_pending(&self) -> bool {
        self.mode.is_some()
            || self.hdr.is_some()
            || self.mode_rate.is_some()
            || self.external
            || self.audio
            || self.microphone
            || self.arrangement.is_some()
            || self.baseline.is_some()
            || self.activation.is_some()
            || self.rotation.is_some()
            || self.scale.is_some()
            || self.dpi_baseline.as_ref().is_some_and(|b| !b.is_empty())
    }
    fn has_stale_pending(&self) -> bool {
        (self.stale && self.guard_pending()) || self.is_profile_stale() || self.is_position_stale()
    }
    fn pending(&self) -> bool {
        self.mode.is_some()
            || self.hdr.is_some()
            || self.mode_rate.is_some()
            || self.position.is_some()
            || self.profile.is_some()
            || self.external
            || self.audio
            || self.microphone
            || self.arrangement.is_some()
            || self.baseline.is_some()
            || self.activation.is_some()
            || self.rotation.is_some()
            || self.scale.is_some()
            || self.dpi_baseline.as_ref().is_some_and(|b| !b.is_empty())
    }
}

/// Set `previous` back when a display still has the value a stream applied:
/// one the user has changed since stays theirs.
pub(crate) fn put_back<T: PartialEq>(
    current: Result<T>,
    previous: T,
    applied: T,
    set: impl FnOnce(T) -> Result<()>,
) -> Result<()> {
    if current? == applied {
        set(previous)
    } else {
        Ok(())
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Journal {
    pid: u32,
    started: u64,
    entries: BTreeMap<String, Entry>,
}

static PATH: OnceLock<PathBuf> = OnceLock::new();
static PENDING_STARTUP: AtomicBool = AtomicBool::new(false);

fn quarantine_corrupt(path: &Path) -> PathBuf {
    let quarantine = path.with_extension("corrupt.json");
    let _ = std::fs::remove_file(&quarantine);
    if std::fs::rename(path, &quarantine).is_err() {
        let _ = std::fs::remove_file(path);
    }
    quarantine
}

fn read_journal(path: &Path) -> Result<Journal> {
    let bytes = std::fs::read(path)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn has_pending_recovery_entries(journal: &Journal, current_pid: u32) -> bool {
    if journal.pid != current_pid {
        journal.entries.values().any(Entry::pending)
    } else {
        journal.entries.values().any(Entry::has_stale_pending)
    }
}

fn path_has_pending_recovery(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    match read_journal(path) {
        Ok(journal) => has_pending_recovery_entries(&journal, std::process::id()),
        Err(_) => true,
    }
}

/// Take the journal and undo what an interrupted host left behind. An
/// incomplete recovery or an unreadable journal (quarantined to
/// `display-recovery.corrupt.json`) is returned for logging rather than stopping
/// host startup.
pub fn initialize(directory: &Path) -> Result<Option<anyhow::Error>> {
    let path = directory.join("display-recovery.json");
    let incomplete = initialize_in(&path, recover)?;
    PATH.set(path)
        .map_err(|_| anyhow::anyhow!("display recovery already initialized"))?;
    Ok(incomplete)
}

fn initialize_in(
    path: &Path,
    recover_fn: impl FnOnce(&Path) -> Result<()>,
) -> Result<Option<anyhow::Error>> {
    initialize_in_with(path, &PENDING_STARTUP, recover_fn)
}

fn initialize_in_with(
    path: &Path,
    pending_flag: &AtomicBool,
    recover_fn: impl FnOnce(&Path) -> Result<()>,
) -> Result<Option<anyhow::Error>> {
    let _guard = lock(path)?;
    let mut incomplete = None;
    if path.exists() {
        match read_journal(path) {
            Ok(journal) => {
                if identity(journal.pid)? == Some(journal.started)
                    && journal.pid != std::process::id()
                {
                    bail!("another host owns this display recovery journal");
                }
                incomplete = recover_fn(path).err();
            }
            Err(error) => {
                let quarantine = quarantine_corrupt(path);
                tracing::warn!(
                    path = %path.display(),
                    quarantined = %quarantine.display(),
                    error = %format!("{error:#}"),
                    "display recovery journal was unreadable; quarantined so the host can start"
                );
                incomplete = Some(anyhow::anyhow!(
                    "quarantined unreadable display recovery journal ({}): {error:#}",
                    quarantine.display()
                ));
            }
        }
    }
    pending_flag.store(path_has_pending_recovery(path), Ordering::Release);
    Ok(incomplete)
}

/// Whether startup recovery left unfinished display restoration from an earlier
/// interrupted session.
pub fn has_pending() -> bool {
    PENDING_STARTUP.load(Ordering::Acquire)
}

/// Retry unfinished startup display recovery, if any entries remain from a
/// previous host. Returns `Ok(true)` when leftover entries were restored,
/// `Ok(false)` when nothing remains or only live entries of this host exist.
pub fn recover_pending() -> Result<bool> {
    if !has_pending() {
        return Ok(false);
    }
    let Some(path) = PATH.get() else {
        PENDING_STARTUP.store(false, Ordering::Release);
        return Ok(false);
    };
    recover_pending_at_with(path, &PENDING_STARTUP, recover)
}

#[cfg(test)]
fn recover_pending_at(path: &Path, recover_fn: impl FnOnce(&Path) -> Result<()>) -> Result<bool> {
    let flag = AtomicBool::new(true);
    recover_pending_at_with(path, &flag, recover_fn)
}

fn recover_pending_at_with(
    path: &Path,
    pending_flag: &AtomicBool,
    recover_fn: impl FnOnce(&Path) -> Result<()>,
) -> Result<bool> {
    let _guard = lock(path)?;
    if !path.exists() {
        pending_flag.store(false, Ordering::Release);
        return Ok(false);
    }
    let journal = match read_journal(path) {
        Ok(journal) => journal,
        Err(error) => {
            let quarantine = quarantine_corrupt(path);
            tracing::warn!(
                quarantined = %quarantine.display(),
                error = %format!("{error:#}"),
                "quarantined unreadable display recovery journal during pending retry"
            );
            pending_flag.store(false, Ordering::Release);
            return Ok(false);
        }
    };
    let current = std::process::id();
    if !has_pending_recovery_entries(&journal, current) {
        // Every entry belongs to a live stream or monitor lease in this host.
        pending_flag.store(false, Ordering::Release);
        return Ok(false);
    }
    if journal.pid != 0 && journal.pid != current && identity(journal.pid)? == Some(journal.started)
    {
        anyhow::bail!("another host owns this display recovery journal");
    }
    let result = recover_fn(path);
    let still_pending = path_has_pending_recovery(path);
    pending_flag.store(still_pending, Ordering::Release);
    result?;
    if still_pending {
        anyhow::bail!("display recovery still has disconnected displays pending restoration");
    }
    Ok(true)
}

fn change(id: &str, output: &str, update: impl FnOnce(&mut Entry)) -> Result<()> {
    change_journal(|journal| {
        let entry = journal.entries.entry(id.into()).or_default();
        entry.output = output.into();
        entry.stale = false;
        // Recording a change for a display that is here now ends any
        // absent-everywhere window recovery had counted against it.
        entry.absent_since_unix_ms = None;
        update(entry);
    })
}

/// Claim an existing pending recovery entry for `id` in the live host so
/// deferred `recover_pending()` passes do not revert settings a new stream
/// adopted without issuing a new mutation.
pub fn adopt(id: &str, output: &str) -> Result<()> {
    if PATH.get().is_none() {
        return Ok(());
    }
    change(id, output, |_| {})
}

/// Mark `id` as a Rubylight virtual display, so recovery expires its entry
/// at once when the device is absent instead of keeping a driver-owned
/// display that departed with its host. Call alongside the change that
/// makes the entry pending (the retain in `change_journal` keeps it then).
pub fn mark_virtual(id: &str) -> Result<()> {
    change_journal(|journal| {
        if let Some(entry) = journal.entries.get_mut(id) {
            entry.virtual_display = true;
        }
    })
}

fn update_journal_at(
    path: &Path,
    current_pid: u32,
    current_started: u64,
    update: impl FnOnce(&mut Journal),
) -> Result<(Journal, Journal)> {
    let mut journal: Journal = if path.exists() {
        match read_journal(path) {
            Ok(mut existing) => {
                // Keep un-recovered entries from a prior host marked stale so `recover_pending`
                // still restores them after this host writes its own PID.
                if existing.pid != current_pid && !existing.entries.is_empty() {
                    for leftover in existing.entries.values_mut() {
                        leftover.mark_all_stale();
                    }
                }
                existing
            }
            Err(error) => {
                let quarantine = quarantine_corrupt(path);
                tracing::warn!(
                    quarantined = %quarantine.display(),
                    error = %format!("{error:#}"),
                    "quarantined unreadable display recovery journal before recording change"
                );
                Journal::default()
            }
        }
    } else {
        Journal::default()
    };
    let prior = journal.clone();
    journal.pid = current_pid;
    journal.started = current_started;
    update(&mut journal);
    journal.entries.retain(|_, entry| entry.pending());
    butterpollo_session::state::write_json(path, &journal)?;
    Ok((prior, journal))
}

/// [`change`] for an update that spans entries.
fn change_journal(update: impl FnOnce(&mut Journal)) -> Result<()> {
    let path = PATH.get().context("display recovery is not initialized")?;
    let guard = lock(path)?;
    let current_pid = std::process::id();
    let current_started = identity(current_pid)?.context("host identity unavailable")?;
    let (prior, journal) = update_journal_at(path, current_pid, current_started, update)?;
    PENDING_STARTUP.store(
        has_pending_recovery_entries(&journal, current_pid),
        Ordering::Release,
    );
    if journal.entries.is_empty() {
        drop(guard);
        return finish_watch(path);
    }
    if let Err(e) = watch(path) {
        butterpollo_session::state::write_json(path, &prior)?;
        PENDING_STARTUP.store(
            has_pending_recovery_entries(&prior, current_pid),
            Ordering::Release,
        );
        return Err(e);
    }
    Ok(())
}

// A pending entry's original value wins over a newer "before": an entry kept
// for a display that was away holds the value to restore, and a later stream
// would otherwise record the changed value as the original.
pub fn mode(id: &str, output: &str, before: Mode, applied: Mode) -> Result<()> {
    change(id, output, |e| {
        e.mode = Some((e.mode.map_or(before, |(original, _)| original), applied))
    })
}

pub fn mode_rate(id: &str, output: &str, before: Mode, applied: Mode) -> Result<()> {
    change(id, output, |e| {
        e.mode_rate = Some((
            e.mode_rate.map_or(before, |(original, _)| original),
            applied,
        ));
        e.mode_rate_requested = false;
    })
}

/// Journal the mode a stream is about to apply, before the apply. A crash
/// after this but before the mode the display actually took is recorded
/// leaves this requested value behind; recovery restores the original then
/// rather than requiring an exact match, which it cannot.
pub fn mode_rate_requested(id: &str, output: &str, before: Mode, requested: Mode) -> Result<()> {
    change(id, output, |e| {
        e.mode_rate = Some((
            e.mode_rate.map_or(before, |(original, _)| original),
            requested,
        ));
        e.mode_rate_requested = true;
    })
}

pub fn hdr(id: &str, output: &str, before: bool, applied: bool) -> Result<()> {
    change(id, output, |e| {
        e.hdr = Some((e.hdr.map_or(before, |(original, _)| original), applied))
    })
}

/// A display's rotation, as `DISPLAYCONFIG_ROTATION`.
pub fn rotation(id: &str, output: &str, before: u32, applied: u32) -> Result<()> {
    change(id, output, |e| {
        e.rotation = Some((e.rotation.map_or(before, |(original, _)| original), applied))
    })
}

/// A display's Windows scale, in percent, as it landed.
pub fn scale(id: &str, output: &str, before: u32, applied: u32) -> Result<()> {
    scale_entry(id, output, before, applied, false)
}

/// Journal the scale a stream is about to apply, before the apply; [`scale`]
/// records what landed afterwards.
pub fn scale_requested(id: &str, output: &str, before: u32, requested: u32) -> Result<()> {
    scale_entry(id, output, before, requested, true)
}

/// A stream that leases a display's scale restores it itself, so the display
/// leaves the physical baseline and is not set twice.
fn scale_entry(id: &str, output: &str, before: u32, applied: u32, requested: bool) -> Result<()> {
    change_journal(|journal| {
        dpi::forget(journal, id);
        let e = journal.entries.entry(id.into()).or_default();
        e.output = output.into();
        e.stale = false;
        // Recording a scale change for a display that is here now ends any
        // absent-everywhere window recovery had counted against it.
        e.absent_since_unix_ms = None;
        e.scale = Some((e.scale.map_or(before, |(original, _)| original), applied));
        e.scale_requested = requested;
    })
}

pub fn external(pending: bool) -> Result<()> {
    change("external-limiter", "", |e| e.external = pending)
}

pub fn audio(pending: bool) -> Result<()> {
    change("audio-routing", "", |e| e.audio = pending)
}

pub fn microphone(pending: bool) -> Result<()> {
    change("microphone-routing", "", |e| e.microphone = pending)
}

pub fn arrangement(
    value: Option<(
        crate::display::Snapshot,
        Vec<butterpollo_media_policy::topology::Node>,
    )>,
) -> Result<()> {
    change("display-arrangement", "", |e| e.arrangement = value)
}

/// Adopt an unfinished arrangement before another stream journals its layout.
/// Otherwise a failed restore becomes the next stream's apparent baseline.
pub fn pending_arrangement() -> Result<Option<crate::display::Snapshot>> {
    let Some(path) = PATH.get() else {
        return Ok(None);
    };
    let _guard = lock(path)?;
    read_pending_arrangement(path)
}

fn read_pending_arrangement(path: &Path) -> Result<Option<crate::display::Snapshot>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut journal: Journal = serde_json::from_slice(&bytes)?;
    Ok(journal
        .entries
        .remove("display-arrangement")
        .and_then(|entry| entry.arrangement.map(|(before, _)| before)))
}

pub fn baseline(value: Option<(crate::display::Snapshot, Vec<String>)>) -> Result<()> {
    change("saved-display-baseline", "", |entry| entry.baseline = value)
}

pub fn activation(
    value: Option<(
        crate::display::Snapshot,
        Vec<butterpollo_media_policy::topology::Node>,
    )>,
) -> Result<()> {
    change("display-activation", "", |entry| entry.activation = value)
}

/// Adopt an unfinished display activation before another stream activates a
/// display or overwrites its baseline.
pub fn pending_activation() -> Result<
    Option<(
        crate::display::Snapshot,
        Vec<butterpollo_media_policy::topology::Node>,
    )>,
> {
    let Some(path) = PATH.get() else {
        return Ok(None);
    };
    let _guard = lock(path)?;
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut journal: Journal = serde_json::from_slice(&bytes)?;
    Ok(journal
        .entries
        .remove("display-activation")
        .and_then(|entry| entry.activation))
}

pub fn reset() -> Result<()> {
    dpi::join_pending_restore();
    let path = PATH.get().context("display recovery is not initialized")?;
    let guard = lock(path)?;
    let result = recover_with_scope(path, RecoverScope::All);
    PENDING_STARTUP.store(path_has_pending_recovery(path), Ordering::Release);
    drop(guard);
    if path.exists() {
        finish_watch(path)?;
    }
    result
}

/// What a kept entry holds for a display, which was away when a stream
/// ended and still has what that stream applied: the original values, and
/// for the mode also the one applied.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pending {
    pub hdr: Option<bool>,
    /// (original, applied) width, height and refresh in millihertz.
    pub mode: Option<(Mode, Mode)>,
    /// Whether `mode`'s applied value was recorded before `set_mode_rate` finished.
    pub mode_requested: bool,
    pub profile: Option<Option<String>>,
    /// The original `DISPLAYCONFIG_ROTATION`.
    pub rotation: Option<u32>,
    /// The original Windows scale, in percent.
    pub scale: Option<u32>,
}

/// What an earlier stream left to restore on a display. A stream that takes
/// the display over restores these rather than the values it finds, or its
/// release would clear the entry and leave them changed for good. A journal
/// that cannot be read counts as nothing pending; releasing it fails alike.
pub fn pending(id: &str) -> Pending {
    let Some(path) = PATH.get().filter(|p| p.exists()) else {
        return Pending::default();
    };
    lock(path)
        .and_then(|_guard| pending_in(path, id))
        .unwrap_or_else(|error| {
            tracing::warn!(error = %format!("{error:#}"), "display recovery journal is unreadable");
            Pending::default()
        })
}

pub(crate) fn pending_in(path: &Path, id: &str) -> Result<Pending> {
    let journal: Journal = serde_json::from_slice(&std::fs::read(path)?)?;
    Ok(journal
        .entries
        .get(id)
        .map(|entry| Pending {
            hdr: entry.hdr.map(|(original, _)| original),
            mode: entry.mode_rate,
            mode_requested: entry.mode_rate_requested,
            profile: entry
                .profile
                .as_ref()
                .map(|(original, ..)| original.clone()),
            rotation: entry.rotation.map(|(original, _)| original),
            scale: entry.scale.map(|(original, _)| original),
        })
        .unwrap_or_default())
}

pub fn release(id: &str) -> Result<()> {
    let Some(path) = PATH.get().filter(|p| p.exists()) else {
        return Ok(());
    };
    let guard = lock(path)?;
    let journal = release_in_journal(path, id)?;
    PENDING_STARTUP.store(
        has_pending_recovery_entries(&journal, std::process::id()),
        Ordering::Release,
    );
    let empty = journal.entries.is_empty();
    drop(guard);
    if empty {
        finish_watch(path)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn release_in(path: &Path, id: &str) -> Result<()> {
    release_in_journal(path, id).map(|_| ())
}

fn release_in_journal(path: &Path, id: &str) -> Result<Journal> {
    let mut journal: Journal = serde_json::from_slice(&std::fs::read(path)?)?;
    if let Some(entry) = journal.entries.get_mut(id) {
        entry.mode = None;
        entry.mode_rate = None;
        entry.mode_rate_requested = false;
        entry.hdr = None;
        entry.rotation = None;
        entry.scale = None;
        entry.scale_requested = false;
        entry.stale = false;
    }
    journal.entries.retain(|_, e| e.pending());
    butterpollo_session::state::write_json(path, &journal)?;
    Ok(journal)
}

pub fn position(
    id: &str,
    output: &str,
    before: butterpollo_media_policy::topology::Position,
    applied: butterpollo_media_policy::topology::Position,
) -> Result<()> {
    change_journal(|journal| {
        let entry = journal.entries.entry(id.into()).or_default();
        entry.output = output.into();
        entry.position_stale = Some(false);
        entry.absent_since_unix_ms = None;
        let original = entry.position.map_or(before, |(orig, _)| orig);
        entry.position = Some((original, applied));
    })
}

pub fn release_position(id: &str) -> Result<()> {
    let Some(path) = PATH.get().filter(|p| p.exists()) else {
        return Ok(());
    };
    let guard = lock(path)?;
    let mut journal: Journal = serde_json::from_slice(&std::fs::read(path)?)?;
    if let Some(entry) = journal.entries.get_mut(id) {
        entry.position = None;
        entry.position_stale = None;
    }
    journal.entries.retain(|_, e| e.pending());
    butterpollo_session::state::write_json(path, &journal)?;
    PENDING_STARTUP.store(
        has_pending_recovery_entries(&journal, std::process::id()),
        Ordering::Release,
    );
    let empty = journal.entries.is_empty();
    drop(guard);
    if empty {
        finish_watch(path)?;
    }
    Ok(())
}

pub fn profile(
    id: &str,
    output: &str,
    before: Option<String>,
    applied: &str,
    system: bool,
) -> Result<()> {
    change_journal(|journal| {
        let entry = journal.entries.entry(id.into()).or_default();
        entry.output = output.into();
        entry.profile_stale = Some(false);
        entry.absent_since_unix_ms = None;
        let original = entry
            .profile
            .take()
            .map_or(before, |(original, ..)| original);
        entry.profile = Some((original, applied.into(), system));
    })
}

/// Record an unowned/deferred ICC profile recovery entry (`profile_stale = Some(true)`)
/// so startup `recover_pending()` restores it even after a failed `Lease::acquire`
/// wrote this host's PID into the journal.
pub fn defer_profile(
    id: &str,
    output: &str,
    before: Option<String>,
    applied: &str,
    system: bool,
) -> Result<()> {
    change_journal(|journal| {
        let entry = journal.entries.entry(id.into()).or_default();
        entry.output = output.into();
        entry.profile_stale = Some(true);
        entry.absent_since_unix_ms = None;
        let original = entry
            .profile
            .take()
            .map_or(before, |(original, ..)| original);
        entry.profile = Some((original, applied.into(), system));
    })
}

pub fn release_profile(id: &str) -> Result<()> {
    let Some(path) = PATH.get().filter(|p| p.exists()) else {
        return Ok(());
    };
    let guard = lock(path)?;
    let mut journal: Journal = serde_json::from_slice(&std::fs::read(path)?)?;
    if let Some(entry) = journal.entries.get_mut(id) {
        entry.profile = None;
        entry.profile_stale = None;
    }
    journal.entries.retain(|_, e| e.pending());
    butterpollo_session::state::write_json(path, &journal)?;
    PENDING_STARTUP.store(
        has_pending_recovery_entries(&journal, std::process::id()),
        Ordering::Release,
    );
    let empty = journal.entries.is_empty();
    drop(guard);
    if empty {
        finish_watch(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
