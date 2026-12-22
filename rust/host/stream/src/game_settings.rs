//! The host's side of game settings files per device (issues #72 and #69; the rules are in
//! `butterpollo_session::game_settings`): when a swap begins and ends, its retries and the console.
//!
//! A stream's launch swaps the files in just before the app's process starts; a launch the
//! files cannot be swapped for fails with the reason, so the game never starts with the wrong
//! device's settings. The swap ends when the app stops ([`Swap`] goes with the
//! `RunningApp`, after its processes are closed): End session, Close game, the game exiting,
//! another app replacing it. A Disconnect keeps the app, so it keeps the swap. A launch from the
//! console has no device, so it swaps nothing.
//!
//! Only one app runs at a time. A second device joining the running game plays with the
//! launching device's settings; a device starting another app ends the first app, and with it
//! its swap, before its own begins. A game moved with Continue here keeps its files as they
//! are, which become the previous device's copies once the new device's stream runs; what the
//! game holds when the app stops is saved for the device that played it last ([`hand_over`]).
//!
//! While the game runs, its programs are recorded in the journal (the app's processes, the
//! Steam game, a store game the host noticed; not launchers or shells). When the app stops but
//! one of them still runs (a detached launcher's game, a game the host lost track of, a host
//! that crashed), nothing is saved or put back until it closes. A game the host never saw at
//! all is not waited for.
//!
//! A journaled swap whose game verifiably still runs when the host starts (or before a launch)
//! is adopted: the game becomes the running app, so a client lists it and can quit it, and its
//! next launch joins or replaces it instead of every launch failing to put the files back first
//! (issue #187). Only a recorded process whose id still has its recorded creation time counts;
//! a reused id is not taken for the game, and the journal is cleared as for a game that died.
//!
//! What a crash or a failure left is finished by a thread of its own: at host start, then every
//! 30 seconds while something is left, as the Windows user once someone is signed in. While
//! anything is left, the console shows a warning with the reason. An adopted game's files stay
//! until it is quit or closes.
//!
//! The devices' copies stay in the host's config folder when a device is unpaired or the app
//! is removed; pairing the device again, or adding the app back with the same uuid, finds them.
use crate::{
    process::RunningApp,
    state::{Host, Shared},
};
use butterpollo_session::{
    game_files,
    game_settings::{self, Report, Store, Watched},
    state::App,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

/// The console warning while a swap is left unfinished.
const WARNING: &str = "game_settings";
/// The console warning for a launch the files could not be swapped for.
const LAUNCH_WARNING: &str = "game_settings_launch";
/// The console warning for a swapped game the host cannot wait for.
pub const UNWATCHED_WARNING: &str = "game_settings_unwatched";
/// How often what is left is tried again.
const RETRY: Duration = Duration::from_secs(30);

/// How the files are reached: as the signed-in Windows user; the tests reach theirs as the
/// test process.
const ACCESS: game_files::Access = if cfg!(test) {
    game_files::as_host
} else {
    as_user
};

#[cfg_attr(test, allow(dead_code))]
fn as_user(work: &mut dyn FnMut()) -> std::io::Result<()> {
    butterpollo_win_io::user_folder::as_user(work)
        .map_err(|error| std::io::Error::other(error.to_string()))
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The swaps of apps running in this run: the retries leave them alone.
static LIVE: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
/// The swaps adopted from the journal, whose games run since an earlier host run (issue #187):
/// the running app owns their put-back, so the retries leave them alone too.
static ADOPTED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
/// Adopted swaps the console already put back while their app was stopping (taken out of
/// `current_app` before `release` ran, so `released_settings` could not mark the `Swap` in time).
static RELEASED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
/// Serializes adoption with the retry's recovery: a swap must not be adopted as a launch and
/// put back by the retry at the same time.
static ADOPT: Mutex<()> = Mutex::new(());

fn active_swaps() -> BTreeSet<String> {
    let mut active = locked(&LIVE).clone();
    active.extend(locked(&ADOPTED).iter().cloned());
    active
}
/// A test's deterministic pause in [`adopt_locked`], to interleave it with a stop or the
/// console's Put back now.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum AdoptPause {
    /// The journal is read and the app found; nothing is published yet.
    BeforePublishing,
    /// `ADOPTED` is recorded and the app is about to become the running app, under its lock.
    Publishing,
}
#[cfg(test)]
type AdoptionPause = Box<dyn FnOnce() + Send>;
#[cfg(test)]
static ADOPT_PAUSE: Mutex<Option<(String, AdoptPause, AdoptionPause)>> = Mutex::new(None);
/// The interleaving tests use the one pause slot in turn.
#[cfg(test)]
static ADOPT_PAUSE_LOCK: Mutex<()> = Mutex::new(());
#[cfg(test)]
fn pause_adoption(id: &str, at: AdoptPause) {
    let pause = {
        let mut slot = ADOPT_PAUSE.lock().unwrap_or_else(PoisonError::into_inner);
        match slot.as_ref() {
            Some((paused, phase, _)) if paused == id && *phase == at => slot.take(),
            _ => None,
        }
    };
    if let Some((_, _, pause)) = pause {
        pause();
    }
}
/// Wakes the retry thread early, after a swap failed to finish.
static NUDGE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

fn nudge() {
    *locked(&NUDGE.0) = true;
    NUDGE.1.notify_all();
}

fn read_registry(canonical: &str) -> anyhow::Result<game_settings::RegistrySnapshot> {
    if cfg!(test) {
        butterpollo_win_io::registry_settings::export_key_unimpersonated(canonical)
    } else {
        butterpollo_win_io::registry_settings::export_key(canonical)
    }
}

fn write_registry(
    canonical: &str,
    snapshot: &game_settings::RegistrySnapshot,
) -> anyhow::Result<()> {
    if cfg!(test) {
        butterpollo_win_io::registry_settings::import_key_unimpersonated(canonical, snapshot)
    } else {
        butterpollo_win_io::registry_settings::import_key(canonical, snapshot)
    }
}

fn store(directory: &Path) -> Store {
    Store::new(directory, ACCESS)
        .running(Box::new(still_running))
        .with_registry(Box::new(read_registry), Box::new(write_registry))
}

/// The tests' running processes (id, creation time).
#[cfg(test)]
static RUNNING: Mutex<BTreeSet<(u32, u64)>> = Mutex::new(BTreeSet::new());

/// Processes recorded for a swap, not journaled yet: [`Swap::watch`] runs on the stream's
/// thread with the app held, so the journal is written off it ([`flush`]).
static PENDING: Mutex<Vec<(PathBuf, String, Vec<Watched>)>> = Mutex::new(Vec::new());

/// Journal what [`Swap::watch`] recorded, for swap `only` or all.
fn flush(only: Option<&str>) {
    let pending: Vec<_> = {
        let mut pending = locked(&PENDING);
        let (taken, kept) = std::mem::take(&mut *pending)
            .into_iter()
            .partition(|(_, id, _)| only.is_none_or(|only| only == id));
        *pending = kept;
        taken
    };
    for (directory, id, processes) in pending {
        if let Err(error) = store(&directory).watch(&id, &processes) {
            tracing::warn!(
                error = format!("{error:#}"),
                "the game's processes could not be recorded for its settings files; the files may go back before it closes"
            );
        }
    }
}

/// The first of `processes` that still runs: the same id with the same creation time, so a
/// later process of the same program is not taken for the game. When that cannot be told,
/// it is said instead, so nothing goes back under a game that might still run.
pub(crate) fn still_running(processes: &[Watched]) -> Option<String> {
    #[cfg(test)]
    {
        let running = locked(&RUNNING);
        processes
            .iter()
            .find(|process| running.contains(&(process.pid, process.started)))
            .map(|process| process.program.clone())
    }
    #[cfg(not(test))]
    {
        use butterpollo_win_io::process;
        // Read once, only when a process cannot be opened (anti-cheat denies the query).
        let mut listed: Option<Option<BTreeSet<u32>>> = None;
        processes
            .iter()
            .find(|watched| {
                let started = process::creation_time(watched.pid);
                alive(watched, started, || {
                    listed
                        .get_or_insert_with(|| {
                            process::processes()
                                .ok()
                                .map(|list| list.iter().map(|p| p.pid).collect())
                        })
                        .as_ref()
                        .is_none_or(|pids| pids.contains(&watched.pid))
                })
            })
            .map(|watched| format!("{} (process {})", watched.program, watched.pid))
    }
}

/// Whether `watched` still runs, its id's creation time now being `started` (0: the process
/// cannot be opened, or is gone). One that cannot be opened but is still `listed` (by id in
/// the process list, or the list cannot be read) counts as running: a game guarded by
/// anti-cheat denies the query.
fn alive(watched: &Watched, started: u64, listed: impl FnOnce() -> bool) -> bool {
    watched.started != 0 && (started == watched.started || (started == 0 && listed()))
}

/// Whether `process` is verifiably the recorded process itself: its id still has the
/// creation time recorded with it. Unlike [`still_running`], a process that cannot be opened is
/// not taken for it: adoption lets a client quit that process, so only a certain identity counts.
fn process_verified_running(process: &Watched) -> bool {
    #[cfg(test)]
    {
        process.started != 0 && locked(&RUNNING).contains(&(process.pid, process.started))
    }
    #[cfg(not(test))]
    {
        use butterpollo_win_io::process;
        process.started != 0 && process::creation_time(process.pid) == process.started
    }
}

/// Whether one of `processes` is verifiably the recorded process itself.
pub(crate) fn verified_running(processes: &[Watched]) -> bool {
    processes.iter().any(process_verified_running)
}

/// A running app's swap: finished when it drops.
pub struct Swap {
    id: String,
    app: String,
    directory: PathBuf,
    host: Weak<Host>,
    /// The files swapped, expanded.
    files: Vec<PathBuf>,
    /// The game's processes recorded so far.
    watched: BTreeSet<(u32, u64)>,
    /// The launch failed before the game ran: only the originals go back.
    cancelled: bool,
    /// The console put the files back while the game ran: nothing is left to finish.
    finished: bool,
}

impl Swap {
    /// Record the game's processes: the files stay while one runs, also after a crash of the
    /// host. Journaled off the caller's thread, at once.
    pub fn watch(&mut self, processes: impl IntoIterator<Item = Watched>) {
        let new: Vec<Watched> = processes
            .into_iter()
            .filter(|process| process.started != 0)
            .filter(|process| self.watched.insert((process.pid, process.started)))
            .collect();
        if new.is_empty() {
            return;
        }
        locked(&PENDING).push((self.directory.clone(), self.id.clone(), new));
        nudge();
    }
    /// The files swapped, expanded.
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }
    /// The swap's journal id.
    pub fn id(&self) -> &str {
        &self.id
    }
    /// The launch failed after the files went in, before the game ran.
    pub fn cancel(mut self) {
        self.cancelled = true;
    }
    /// The console put the files back while the game ran ([`Store::release`], [`release`]): the
    /// journal no longer has the swap, so dropping it must not try to finish it again.
    /// `&mut self`: the caller drops the swap after releasing the locks it held.
    pub fn released(&mut self) {
        self.finished = true;
    }
    /// What [`hand_over`] needs, taken under the app's lock and used after it.
    pub fn handle(&self) -> Handle {
        Handle {
            id: self.id.clone(),
            app: self.app.clone(),
            directory: self.directory.clone(),
        }
    }
}

/// A running app's swap, for [`hand_over`].
pub struct Handle {
    id: String,
    app: String,
    directory: PathBuf,
}

/// The running game moved to `device` (`name` for messages) with Continue here and its
/// stream runs: the files as they are now are saved for the device that played before, and
/// what the game holds when the app stops is saved for this one
/// ([`game_settings::Store::hand_over`]). When that fails the swap stays the previous
/// device's, which then keeps everything rather than lose its part.
pub fn hand_over(handle: &Handle, device: &str, name: &str) {
    match store(&handle.directory).hand_over(&handle.id, device, name) {
        Ok(report) => {
            for warning in &report.warnings {
                tracing::warn!(app = %handle.app, "{warning}");
            }
            if !report.saved.is_empty() {
                tracing::info!(app = %handle.app, device = %name, saved = ?report.saved, "the game moved to another device: its settings files are saved for the device that played before, and for this one when the game ends");
            }
        }
        Err(error) => {
            tracing::warn!(app = %handle.app, device = %name, error = format!("{error:#}"), "the game moved to another device, but its settings files stay with the device that played before");
        }
    }
}

impl Drop for Swap {
    fn drop(&mut self) {
        // A released swap is finished (the console put its files back): there is
        // nothing left to journal for it, so it must not flush.
        if self.finished {
            locked(&LIVE).remove(&self.id);
            locked(&ADOPTED).remove(&self.id);
            locked(&RELEASED).remove(&self.id);
            return;
        }
        flush(Some(&self.id));
        // Serialize with console `release()` so a concurrent Put back now cannot
        // release the swap between our check and `store.finish()`.
        let _adopting = locked(&ADOPT);
        if locked(&RELEASED).remove(&self.id) {
            locked(&LIVE).remove(&self.id);
            locked(&ADOPTED).remove(&self.id);
            return;
        }
        let store = store(&self.directory);
        let result = if self.cancelled {
            store.cancel(&self.id)
        } else {
            store.finish(&self.id)
        };
        locked(&LIVE).remove(&self.id);
        locked(&ADOPTED).remove(&self.id);
        drop(_adopting);
        match result {
            Ok(report) => {
                log_finished(&self.app, &report);
                if !self.cancelled
                    && let Some(h) = self.host.upgrade()
                {
                    match &report.unwatched {
                        Some(why) => h.warnings.set(
                            UNWATCHED_WARNING,
                            format!("{}: game settings files: {why}.", self.app),
                        ),
                        None => h.warnings.clear(UNWATCHED_WARNING),
                    }
                }
            }
            Err(error) => {
                let waiting = game_settings::still_running(&error);
                let error = format!("{error:#}");
                if waiting {
                    tracing::warn!(app = %self.app, %error, "the game still runs after the app stopped; its settings files stay until it closes");
                } else {
                    tracing::error!(app = %self.app, %error, "the game settings files could not all be saved and put back; they stay as they are and the host tries again");
                }
                if let Some(h) = self.host.upgrade() {
                    raise(&h, &error);
                }
                nudge();
            }
        }
    }
}

fn log_finished(app: &str, report: &Report) {
    for warning in &report.warnings {
        tracing::error!(%app, "{warning}");
    }
    tracing::info!(%app, saved = ?report.saved, restored = ?report.restored, "game settings files saved for the device and the PC's own put back");
}

fn raise(h: &Host, error: &str) {
    h.warnings.set(
        WARNING,
        format!("Game settings files are not back yet: {error}. The host tries again every 30 seconds; until then the files may hold a device's settings."),
    );
}

/// The stream's app (expanded) is about to start for the device in `args` (`clientUuid`,
/// `clientName`): swap its game settings files in. `environment` is the Windows user's, for
/// `%VAR%`. None when the app lists no files or the launch has no device.
pub fn launching(
    h: &Shared,
    app: &App,
    args: &HashMap<String, String>,
    environment: &BTreeMap<String, String>,
) -> anyhow::Result<Option<Swap>> {
    let written = game_settings::paths(&app.extra)?;
    let reg_keys = game_settings::registry_keys(&app.extra)?;
    if written.is_empty() && reg_keys.is_empty() {
        return Ok(None);
    }
    let Some(device) = args.get("clientUuid").filter(|device| !device.is_empty()) else {
        tracing::info!(app = %app.name, "game settings files are swapped per device; this launch has no device, so the files stay as they are");
        return Ok(None);
    };
    let device_name = args
        .get("clientName")
        .filter(|name| !name.is_empty())
        .unwrap_or(device);
    let id = uuid::Uuid::new_v4().to_string();
    let result = (|| {
        let files = written
            .iter()
            .map(|path| {
                let expanded = game_settings::expand(path, |name| {
                    environment
                        .iter()
                        .find(|(key, _)| key.eq_ignore_ascii_case(name))
                        .map(|(_, value)| value.clone())
                })?;
                Ok((path.clone(), expanded))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        // Serialize with `adopt_locked`/`retry_locked`/`release` so stale-swap cleanup and
        // `LIVE` registration cannot race background adoption.
        let _adopting = locked(&ADOPT);
        // Live before it is journaled: the retry thread never takes it for a crash's.
        locked(&LIVE).insert(id.clone());
        let begun = store(&h.directory)
            .begin_with_registry(
                &id,
                &game_settings::app_key(app),
                &app.name,
                device,
                device_name,
                &files,
                &reg_keys,
                &active_swaps,
            )
            .map(|begun| (begun, files.into_iter().map(|(_, path)| path).collect()));
        if begun.is_err() {
            locked(&LIVE).remove(&id);
        }
        begun
    })();
    match result {
        Ok((begun, files)) => {
            h.warnings.clear(LAUNCH_WARNING);
            tracing::info!(app = %app.name, device = %device_name, placed = ?begun.report.placed, first = ?begun.report.first, "game settings files swapped in for the device (first: kept as they are, saved for it when the game ends)");
            Ok(Some(Swap {
                id: begun.id,
                app: app.name.clone(),
                directory: h.directory.clone(),
                host: std::sync::Arc::downgrade(h),
                files,
                watched: BTreeSet::new(),
                cancelled: false,
                finished: false,
            }))
        }
        Err(error) => {
            locked(&LIVE).remove(&id);
            let error = error.context(format!(
                "{} did not start: its game settings files could not be swapped for {device_name}",
                app.name
            ));
            tracing::error!(error = format!("{error:#}"), "game settings files");
            h.warnings.set(LAUNCH_WARNING, format!("{error:#}."));
            Err(error)
        }
    }
}

/// Whether the host runs as the service at the sign-in screen, with no user to act as.
fn nobody_signed_in() -> bool {
    use butterpollo_win_io::process;
    process::is_system() && !process::user_signed_in()
}

/// Adopt a swap an earlier host run left with its game verifiably still running (issue #187):
/// the game becomes the running app, so a client sees it, can quit it, and its next launch
/// joins it instead of every launch failing to put the files back first. Only a recorded
/// process whose id still has its recorded creation time counts: a reused id, or one that
/// cannot be opened, is not adopted, so a client never quits a stranger.
pub fn adopt(h: &Shared) {
    if nobody_signed_in() || h.current_app.lock().unwrap().is_some() {
        return;
    }
    let _adopting = locked(&ADOPT);
    adopt_locked(h);
}

/// [`adopt`] with [`ADOPT`] held, for the retry, which also reads the journal under it.
fn adopt_locked(h: &Shared) -> bool {
    if h.current_app.lock().unwrap().is_some() || !locked(&LIVE).is_empty() {
        return false;
    }
    let journal = match store(&h.directory).journal() {
        Ok(journal) => journal,
        // The retry says why; nothing is adopted from a journal that cannot be read.
        Err(_) => return false,
    };
    let live = locked(&LIVE).clone();
    let adopted = locked(&ADOPTED).clone();
    let Some(swap) = journal.swaps.iter().find(|swap| {
        !live.contains(&swap.id) && !adopted.contains(&swap.id) && verified_running(&swap.processes)
    }) else {
        return false;
    };
    // The app is listed to clients by its uuid: a swap whose app was removed has no client to
    // join or quit it, and its files go back when the game closes as before.
    let Some(app) = h
        .apps
        .read()
        .unwrap()
        .iter()
        .find(|app| game_settings::app_key(app) == swap.app)
        .cloned()
    else {
        return false;
    };
    let processes: BTreeMap<u32, u64> = swap
        .processes
        .iter()
        .filter(|process| process_verified_running(process))
        .map(|process| (process.pid, process.started))
        .collect();
    if processes.is_empty() {
        return false;
    }
    let files = swap.files.iter().map(|file| file.path.clone()).collect();
    let watched = swap
        .processes
        .iter()
        .map(|process| (process.pid, process.started))
        .collect();
    let app_name = if swap.app_name.is_empty() {
        app.name.clone()
    } else {
        swap.app_name.clone()
    };
    #[cfg(test)]
    pause_adoption(&swap.id, AdoptPause::BeforePublishing);
    let mut current = h.current_app.lock().unwrap();
    if current.is_some() {
        return false;
    }
    let orphan = Swap {
        id: swap.id.clone(),
        app: app_name,
        directory: h.directory.clone(),
        host: std::sync::Arc::downgrade(h),
        files,
        watched,
        cancelled: false,
        finished: false,
    };
    // One transition: the id is recorded before the app can be seen, so a stop that takes the
    // app also takes the id away with it, and a stop that sees no app leaves no id behind.
    locked(&ADOPTED).insert(swap.id.clone());
    #[cfg(test)]
    pause_adoption(&swap.id, AdoptPause::Publishing);
    let adopted_pids: Vec<u32> = processes.keys().copied().collect();
    *current = Some(RunningApp::adopted(
        &app,
        swap.device.clone(),
        processes,
        orphan,
    ));
    drop(current);
    tracing::info!(
        app = %app.name,
        device = %swap.device_name,
        processes = ?adopted_pids,
        "a game an earlier host run left running with its settings files swapped in is the running app: a client can quit it, and its next launch joins it"
    );
    true
}

/// Finish what earlier runs or failed finishes left, and show what is still left. True while
/// something is. A swap whose game verifiably still runs is adopted first ([`adopt`]).
fn retry(h: &Shared) -> bool {
    // One adoption or recovery of the journal at a time: a launch or the console may adopt too.
    let _adopting = locked(&ADOPT);
    retry_locked(h)
}

/// [`retry`] with [`ADOPT`] held: one adoption and recovery pass over the journal.
fn retry_locked(h: &Shared) -> bool {
    adopt_locked(h);
    let live = active_swaps();
    let store = store(&h.directory);
    let results = match store.recover(&|| live.clone()) {
        Ok(results) => results,
        Err(error) => {
            let error = format!("{error:#}");
            tracing::error!(%error, "the game settings journal could not be read; nothing is swapped until it can be");
            raise(h, &error);
            return true;
        }
    };
    let mut left = Vec::new();
    for (swap, result) in results {
        match result {
            Ok(report) => log_finished(&swap.app_name, &report),
            Err(error) => {
                let error = format!("{error:#}");
                tracing::error!(%error, "game settings files left by an earlier session could not be put back yet");
                left.push(error);
            }
        }
    }
    if left.is_empty() {
        h.warnings.clear(WARNING);
        false
    } else {
        raise(h, &left.join("; "));
        true
    }
}

/// Start the retry thread; its first pass finishes what a crashed run left, or adopts a game
/// the crash left running ([`adopt`]). At host start, before any stream.
pub fn start(h: &Shared) {
    let host = std::sync::Arc::downgrade(h);
    if let Err(error) = std::thread::Builder::new()
        .name("game-settings".into())
        .spawn(move || retrier(&host))
    {
        tracing::error!(%error, "no thread for game settings files; what a crash left is put back at the next launch of the game");
    }
}

/// Wakes the background game-settings thread on host shutdown so an idle
/// parked retrier exits cleanly.
pub fn wake_shutdown() {
    nudge();
}

fn retrier(host: &Weak<Host>) {
    loop {
        let Some(h) = host.upgrade() else {
            return;
        };
        flush(None);
        let journal = h
            .directory
            .join(game_settings::FOLDER)
            .join(game_settings::JOURNAL_FILE);
        let has_swaps = if journal.exists() {
            if !nobody_signed_in() {
                if let Ok(_transition) = h.launch_transition.try_lock() {
                    let left = retry(&h);
                    drop(_transition);
                    left || store(&h.directory)
                        .journal()
                        .map_or(true, |j| !j.swaps.is_empty())
                } else {
                    // A launch is in progress; retry on the next tick instead of adopting
                    // or racing recovery while `launch_transition` is held.
                    true
                }
            } else {
                store(&h.directory)
                    .journal()
                    .map_or(true, |j| !j.swaps.is_empty())
            }
        } else {
            false
        };
        let needs_retry = has_swaps || !locked(&PENDING).is_empty();
        let stopped = h.stop.load(std::sync::atomic::Ordering::Acquire);
        drop(h);
        if stopped {
            return;
        }
        let nudged = locked(&NUDGE.0);
        let mut nudged = if needs_retry {
            NUDGE
                .1
                .wait_timeout_while(nudged, RETRY, |nudged| !*nudged)
                .unwrap_or_else(PoisonError::into_inner)
                .0
        } else {
            // No unfinished journal or pending watch writes: park indefinitely
            // with zero periodic disk stats until a swap writes or fails.
            NUDGE
                .1
                .wait_while(nudged, |nudged| !*nudged)
                .unwrap_or_else(PoisonError::into_inner)
        };
        *nudged = false;
    }
}

/// The console's Put back now for swap `id`, which waits for a game that may not be its own:
/// the files are saved for the device and the PC's put back without waiting. Refused while
/// the swap's app runs in this host, except an adopted game, whose files the console may force
/// back (the app then only keeps running until it is quit).
pub fn release(h: &Shared, id: &str) -> anyhow::Result<Report> {
    // Serialized with adoption and the retry: a swap cannot be adopted between the journal
    // read and this put-back, and the adopted app's swap is marked released before the lock
    // goes, so its stop cannot finish it a second time.
    let _adopting = locked(&ADOPT);
    if locked(&LIVE).contains(id) {
        anyhow::bail!("the game is still streaming; end its session first");
    }
    flush(Some(id));
    let report = store(&h.directory).release(id)?;
    // Record before calling `released_settings`: if the adopted app is still in
    // `current_app`, `released_settings` drops its `Swap` immediately (which
    // removes `id` from `RELEASED`); if a concurrent stop already took the app
    // out of `current_app`, its `Swap::drop` sees `id` in `RELEASED` and skips
    // finishing it again without raising a spurious warning.
    if locked(&ADOPTED).remove(id) {
        locked(&RELEASED).insert(id.to_owned());
    }
    // Take the swap out under the lock, drop it after the lock goes: its drop
    // touches the journal locks, which no caller should hold across it.
    let swap = match h.current_app.lock().unwrap().as_mut() {
        Some(app) => app.released_settings(id),
        None => None,
    };
    drop(swap);
    log_finished("(put back from the console)", &report);
    retry_locked(h);
    Ok(report)
}

/// The paths of `app`'s game settings files for the signed-in Windows user, as far as they can
/// be told (nobody signed in, a %NAME% not set: left out). For the checks at save.
pub fn expanded(app: &App) -> Vec<PathBuf> {
    let Ok(written) = game_settings::paths(&app.extra) else {
        return Vec::new();
    };
    if written.is_empty() {
        return Vec::new();
    }
    #[cfg(test)]
    let environment: BTreeMap<String, String> = std::env::vars().collect();
    #[cfg(not(test))]
    let environment = butterpollo_win_io::process::user_environment().unwrap_or_default();
    written
        .iter()
        .filter_map(|path| {
            game_settings::expand(path, |name| {
                environment
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.clone())
            })
            .ok()
        })
        .collect()
}

/// Clears all saved per-device game settings copies (files and registry snapshots) for `device`
/// on app `uuid` (`POST /api/game-settings/clear`). Refused while that device has an active or
/// unfinished swap for this app.
pub fn clear(h: &Shared, uuid: &str, device: &str) -> anyhow::Result<usize> {
    if device.trim().is_empty() {
        anyhow::bail!("device is required");
    }
    let app = h
        .apps
        .read()
        .unwrap()
        .iter()
        .find(|app| app.extra.get("uuid").and_then(Value::as_str) == Some(uuid))
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no app {uuid}"))?;
    let key = game_settings::app_key(&app);
    let _adopting = locked(&ADOPT);
    store(&h.directory).clear_device(&key, device, &active_swaps)
}

/// The console's view of an app's game settings files and registry keys
/// (`GET /api/game-settings?uuid=`): each paired device with the files and registry snapshots
/// it has saved, and the swaps still in place.
pub fn status(h: &Host, uuid: &str) -> anyhow::Result<Value> {
    let app = h
        .apps
        .read()
        .unwrap()
        .iter()
        .find(|app| app.extra.get("uuid").and_then(Value::as_str) == Some(uuid))
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no app {uuid}"))?;
    let written = game_settings::paths(&app.extra)?;
    let reg_keys = game_settings::registry_keys(&app.extra)?;
    let key = game_settings::app_key(&app);
    let store = store(&h.directory);
    let devices: Vec<Value> = h
        .paired
        .read()
        .unwrap()
        .clients
        .iter()
        .map(|client| {
            let saved: Vec<&String> = written
                .iter()
                .filter(|path| store.saved(&key, &client.uuid, path))
                .collect();
            let saved_registry: Vec<&String> = reg_keys
                .iter()
                .filter(|reg| store.saved_registry(&key, &client.uuid, reg))
                .collect();
            json!({
                "uuid": client.uuid,
                "name": client.name,
                "saved": saved,
                "savedRegistry": saved_registry,
            })
        })
        .collect();
    let live = locked(&LIVE).clone();
    let adopted = locked(&ADOPTED).clone();
    let pending: Vec<Value> = store
        .journal()?
        .swaps
        .into_iter()
        .filter(|swap| swap.app == key)
        .map(|swap| {
            json!({
                "id": swap.id,
                "device": swap.device,
                "deviceName": swap.device_name,
                "running": live.contains(&swap.id) || adopted.contains(&swap.id),
                "error": swap.error,
            })
        })
        .collect();
    Ok(json!({
        "files": written,
        "registry": reg_keys,
        "devices": devices,
        "pending": pending,
        "folder": h.directory.join(game_settings::FOLDER),
    }))
}

#[cfg(test)]
mod tests;
