//! Windows HDR calibration profile discovery and MHC2 peak luminance parsing.

use super::{Api, Associations, filename, installed};
use crate::{display::Monitor, lock_unpoisoned};
use anyhow::{Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_PRIORITY_BELOW_NORMAL,
};

const PEAK_REFRESH_INTERVAL: Duration = Duration::from_secs(30);
pub(super) const MAX_PEAK_ENTRIES: usize = 128;
pub(super) const MAX_PENDING_REFRESHES: usize = 64;
const WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
pub(super) struct CachedPeak {
    at: Instant,
    peak: Option<u32>,
}

#[derive(Default)]
pub(super) struct PeakCacheState {
    pub(super) entries: BTreeMap<String, CachedPeak>,
    pub(super) pending: VecDeque<String>,
    pub(super) in_flight: BTreeSet<String>,
    worker_running: bool,
    closed: bool,
}

pub(super) struct PeakStore<F> {
    pub(super) state: Mutex<PeakCacheState>,
    wake: Condvar,
    ttl: Duration,
    load: F,
}

pub(super) struct PeakCache<F> {
    pub(super) store: Arc<PeakStore<F>>,
}

impl<F> Drop for PeakCache<F> {
    fn drop(&mut self) {
        let mut state = lock_unpoisoned(&self.store.state);
        state.closed = true;
        self.store.wake.notify_all();
    }
}

impl<F> PeakCache<F>
where
    F: Fn(&str) -> Result<Option<u32>> + Send + Sync + 'static,
{
    pub(super) fn new(ttl: Duration, load: F) -> Self {
        Self {
            store: Arc::new(PeakStore {
                state: Mutex::default(),
                wake: Condvar::new(),
                ttl,
                load,
            }),
        }
    }

    /// Returns any cached peak immediately without performing disk I/O on the calling thread,
    /// scheduling a deduplicated background refresh when the entry is missing or expired.
    pub(super) fn cached_at(&self, selection: &str, now: Instant) -> Result<Option<u32>> {
        filename(selection)?;
        let mut state = lock_unpoisoned(&self.store.state);
        if let Some(entry) = state.entries.get(selection).copied() {
            if now.saturating_duration_since(entry.at) >= self.store.ttl {
                schedule_locked(&self.store, &mut state, selection);
            }
            return Ok(entry.peak);
        }
        schedule_locked(&self.store, &mut state, selection);
        Ok(None)
    }

    /// Returns a fresh or stale cached peak immediately (refreshing stale entries asynchronously),
    /// and reads synchronously only on a cold cache miss for launch/display-setup callers.
    pub(super) fn get_or_load_at(&self, selection: &str, now: Instant) -> Result<Option<u32>> {
        filename(selection)?;
        {
            let mut state = lock_unpoisoned(&self.store.state);
            if let Some(entry) = state.entries.get(selection).copied() {
                if now.saturating_duration_since(entry.at) >= self.store.ttl {
                    schedule_locked(&self.store, &mut state, selection);
                }
                return Ok(entry.peak);
            }
        }
        let peak = (self.store.load)(selection)?;
        let mut state = lock_unpoisoned(&self.store.state);
        insert_peak(
            &mut state.entries,
            selection.to_owned(),
            CachedPeak {
                at: Instant::now(),
                peak,
            },
        );
        Ok(peak)
    }

    #[cfg(test)]
    pub(super) fn is_in_flight(&self, selection: &str) -> bool {
        lock_unpoisoned(&self.store.state)
            .in_flight
            .contains(selection)
    }
}

fn schedule_locked<F>(store: &Arc<PeakStore<F>>, state: &mut PeakCacheState, selection: &str)
where
    F: Fn(&str) -> Result<Option<u32>> + Send + Sync + 'static,
{
    if state.closed
        || state.in_flight.contains(selection)
        || state.pending.len() >= MAX_PENDING_REFRESHES
    {
        return;
    }
    state.in_flight.insert(selection.to_owned());
    state.pending.push_back(selection.to_owned());
    if !state.worker_running {
        let worker_store = Arc::clone(store);
        match thread::Builder::new()
            .name("hdr-profile-peak".into())
            .spawn(move || run_worker(worker_store))
        {
            Ok(_) => state.worker_running = true,
            Err(error) => {
                tracing::warn!(%error, "HDR calibration refresh worker did not start");
                state.pending.pop_back();
                state.in_flight.remove(selection);
                return;
            }
        }
    }
    store.wake.notify_one();
}

fn lower_worker_priority() {
    // SAFETY: acts on the current thread's pseudo-handle and takes no pointers.
    unsafe {
        if SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN).is_err() {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }
}

fn run_worker<F>(store: Arc<PeakStore<F>>)
where
    F: Fn(&str) -> Result<Option<u32>> + Send + Sync + 'static,
{
    lower_worker_priority();
    loop {
        let selection = {
            let mut state = lock_unpoisoned(&store.state);
            while state.pending.is_empty() && !state.closed {
                let (guard, timeout) = store
                    .wake
                    .wait_timeout(state, WORKER_IDLE_TIMEOUT)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state = guard;
                if state.pending.is_empty() && (state.closed || timeout.timed_out()) {
                    state.worker_running = false;
                    return;
                }
            }
            if state.closed && state.pending.is_empty() {
                state.worker_running = false;
                return;
            }
            state.pending.pop_front().unwrap()
        };
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (store.load)(&selection)));
        let mut state = lock_unpoisoned(&store.state);
        state.in_flight.remove(&selection);
        let now = Instant::now();
        match result {
            Ok(Ok(peak)) => {
                insert_peak(&mut state.entries, selection, CachedPeak { at: now, peak });
            }
            Ok(Err(error)) => {
                tracing::debug!(%error, profile = %selection, "background HDR calibration refresh failed");
                record_refresh_backoff(&mut state.entries, selection, now);
            }
            Err(_) => {
                tracing::warn!(profile = %selection, "background HDR calibration refresh panicked");
                record_refresh_backoff(&mut state.entries, selection, now);
            }
        }
    }
}

fn insert_peak(entries: &mut BTreeMap<String, CachedPeak>, key: String, value: CachedPeak) {
    if !entries.contains_key(&key)
        && entries.len() >= MAX_PEAK_ENTRIES
        && let Some(oldest_key) = entries
            .iter()
            .min_by_key(|(_, entry)| entry.at)
            .map(|(k, _)| k.clone())
    {
        entries.remove(&oldest_key);
    }
    entries.insert(key, value);
}

fn record_refresh_backoff(
    entries: &mut BTreeMap<String, CachedPeak>,
    selection: String,
    now: Instant,
) {
    if let Some(existing) = entries.get_mut(&selection) {
        // Keep the last known peak on transient refresh errors while backing off for TTL.
        existing.at = now;
    } else {
        insert_peak(
            entries,
            selection,
            CachedPeak {
                at: now,
                peak: None,
            },
        );
    }
}

fn read_peak_uncached(selection: &str) -> Result<Option<u32>> {
    let name = installed(selection)?;
    let path =
        PathBuf::from(std::env::var_os("SystemRoot").context("Windows directory unavailable")?)
            .join("System32/spool/drivers/color")
            .join(name);
    let mut file = std::fs::File::open(path)?;
    if !(132..=32 * 1024 * 1024).contains(&file.metadata()?.len()) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(&mut file, 32 * 1024 * 1024 + 1),
        &mut bytes,
    )?;
    Ok(mhc2_peak(&bytes))
}

type PeakLoader = fn(&str) -> Result<Option<u32>>;

fn peaks() -> &'static PeakCache<PeakLoader> {
    static PEAKS: OnceLock<PeakCache<PeakLoader>> = OnceLock::new();
    PEAKS.get_or_init(|| PeakCache::new(PEAK_REFRESH_INTERVAL, read_peak_uncached))
}

/// Non-blocking MHC2 peak luminance lookup for real-time threads (`effective_config`).
/// Returns the cached peak immediately when present (even if expired) and schedules a
/// deduplicated low-priority background refresh when missing or older than 30 s.
pub fn cached_peak_luminance(selection: &str) -> Result<Option<u32>> {
    peaks().cached_at(selection, Instant::now())
}

/// MHC2 stores the calibration peak as signed 16.16 nits, in big endian.
/// Warm or stale cache hits return immediately (with async refresh when stale);
/// cold misses read synchronously for setup/discovery callers.
pub fn peak_luminance(selection: &str) -> Result<Option<u32>> {
    peaks().get_or_load_at(selection, Instant::now())
}

pub(super) fn mhc2_peak(bytes: &[u8]) -> Option<u32> {
    if !(132..=32 * 1024 * 1024).contains(&bytes.len()) {
        return None;
    }
    let word = |offset: usize| -> Option<u32> {
        Some(u32::from_be_bytes(
            bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?,
        ))
    };
    let count = word(128)? as usize;
    if count > (bytes.len() - 132) / 12 {
        return None;
    }
    for index in 0..count {
        let entry = 132 + index * 12;
        if bytes.get(entry..entry + 4)? != b"MHC2" {
            continue;
        }
        let offset = word(entry + 4)? as usize;
        let size = word(entry + 8)? as usize;
        if size < 20
            || offset.checked_add(size)? > bytes.len()
            || bytes.get(offset..offset.checked_add(4)?)? != b"MHC2"
        {
            return None;
        }
        let peak = word(offset + 16)? as i32 as f64 / 65536.;
        return (peak > 0. && peak <= 100000.).then(|| peak.round() as u32);
    }
    None
}

/// A Windows HDR Calibration profile: a display's advanced-colour profile
/// with the MHC2 tag the calibration app writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Calibration {
    /// The physical display it calibrates.
    pub display: String,
    pub profile: String,
    pub peak: u32,
}

/// The calibration of the physical HDR display a virtual display stands in
/// for, the primary display first. Read before the virtual display exists,
/// while the physical displays are on. A SYSTEM host reads the signed-in
/// user's associations as that user.
type SessionUser = fn(
    Box<dyn FnOnce() -> Result<Option<Calibration>>>,
) -> std::io::Result<Result<Option<Calibration>>>;

pub fn calibration_with(as_session_user: SessionUser) -> Result<Option<Calibration>> {
    let api = Api::load()?;
    let displays: Vec<_> = crate::display::monitors()?
        .into_iter()
        .filter(|monitor| monitor.hdr_enabled && !monitor.is_rubylight())
        .collect();
    as_session_user(Box::new(move || {
        find_calibration(&api, &displays, |name| {
            peak_luminance(name)
                .inspect_err(|error| tracing::warn!(%error, profile = name, "HDR calibration profile unreadable"))
                .ok()
                .flatten()
        })
    }))
    .context("the signed-in user's display profiles are unreadable")?
}

/// The first display with a calibration, primary first: the user's
/// association before the system's, as Windows shows a user's own choice.
pub(super) fn find_calibration(
    api: &impl Associations,
    displays: &[Monitor],
    peak: impl Fn(&str) -> Option<u32>,
) -> Result<Option<Calibration>> {
    let mut ordered: Vec<_> = displays.iter().collect();
    ordered.sort_by_key(|monitor| !monitor.primary);
    for monitor in ordered {
        for system in [false, true] {
            let Some(profile) = api.get(monitor, system)? else {
                continue;
            };
            if let Some(peak) = peak(&profile) {
                return Ok(Some(Calibration {
                    display: if monitor.friendly_name.is_empty() {
                        monitor.display_name.clone()
                    } else {
                        monitor.friendly_name.clone()
                    },
                    profile,
                    peak,
                }));
            }
        }
    }
    Ok(None)
}
