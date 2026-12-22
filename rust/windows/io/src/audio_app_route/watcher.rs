//! Background watcher restoring per-app audio routes when games restart.
use super::{
    STATE, State, idle, no_sound_yet,
    policy::{Apps, Starts, Windows, WindowsStarts, journal_generation, load, same_program},
    restore_now, restore_running, restore_unlocked_cached,
};
use anyhow::{Context, Result};
use std::{
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

/// How often a pending restore looks for the program it waits for when
/// process starts can't be watched.
pub(super) const WATCH: Duration = Duration::from_secs(2);
/// How often a watcher that sees process starts still looks for every
/// program: for a restore that failed, or one a stream did meanwhile.
pub(super) const SWEEP: Duration = Duration::from_secs(30);
/// How long a running game may go without opening its sound before the
/// watcher says its device waits for it.
pub(super) const SILENT_FOR: Duration = Duration::from_secs(30);

/// One watcher per host: it ends once nothing waits. It puts a program back
/// as it starts ([`watch_starts`]); when Windows can't tell it starts, it
/// looks every [`WATCH`], which can be after the game opened its sound.
pub(super) fn watch(directory: &Path) {
    {
        let mut state = STATE.lock().unwrap();
        if state.watching {
            return;
        }
        state.watching = true;
    }
    let directory = directory.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("game audio restore".into())
        .spawn(move || {
            let watched = crate::os_helpers::ComGuard::new().and_then(|com| {
                let apps = Windows::new()?;
                let mut starts = WindowsStarts::subscribe()
                    .context("watching programs start (WMI's Win32_ProcessStartTrace)")?;
                let watched = watch_starts(&apps, &STATE, &directory, &mut starts);
                drop((starts, apps, com));
                watched
            });
            if let Err(error) = watched {
                tracing::error!(
                    error = %format!("{error:#}"),
                    "game audio restore can't see games start: a game that quit by itself goes back to its own device up to 2 s after it next starts, and may play that run on the virtual playback device"
                );
                poll(&directory);
            }
        });
    if let Err(error) = spawned {
        STATE.lock().unwrap().watching = false;
        tracing::warn!(error = %error, "game audio devices are restored at the next host start");
    }
}

fn cached_exes<'c>(
    directory: &Path,
    cached: &'c mut Option<(u64, Vec<String>)>,
) -> Result<&'c [String]> {
    let current_gen = journal_generation();
    if cached
        .as_ref()
        .is_none_or(|(cached_gen, _)| *cached_gen != current_gen)
    {
        let journal = load(directory)?;
        let exes = journal.apps.into_iter().map(|app| app.exe).collect();
        *cached = Some((current_gen, exes));
    }
    Ok(&cached.as_ref().expect("populated above").1)
}

/// Watches `starts` until nothing waits: a waiting program is put back as
/// it starts, and every program every [`SWEEP`]. Returns the error that
/// ended the watch of starts, with the watcher still on; a failed restore is
/// told and tried again.
pub(super) fn watch_starts(
    apps: &dyn Apps,
    state: &Mutex<State>,
    directory: &Path,
    starts: &mut dyn Starts,
) -> Result<()> {
    let mut reported = Reported::default();
    // Starts are watched already: this first look finds a program that
    // started since the restore that left it waiting, the watch any later.
    let mut sweep = true;
    // A program that started but hasn't opened its sound is looked at
    // again [`WATCH`] after, whatever else starts meanwhile.
    let mut soon: Option<Instant> = None;
    // Keep one periodic sweep deadline across unrelated starts so continuous
    // process launches never starve [`SWEEP`].
    let mut next_sweep: Option<Instant> = None;
    let mut cached: Option<(u64, Vec<String>)> = None;
    loop {
        let (mut guard, result, did_sweep) =
            if std::mem::take(&mut sweep) {
                next_sweep = None;
                let (guard, result) = restore_unlocked_cached(apps, state, directory, &mut cached);
                (guard, result, true)
            } else {
                let now = Instant::now();
                let sweep_at = *next_sweep.get_or_insert(now + SWEEP);
                let deadline = soon.map_or(sweep_at, |at| at.min(sweep_at));
                let timeout = deadline.saturating_duration_since(now);
                match starts.next(timeout)? {
                    None => {
                        next_sweep = None;
                        let (guard, result) =
                            restore_unlocked_cached(apps, state, directory, &mut cached);
                        (guard, result, true)
                    }
                    Some((pid, exe)) => match cached_exes(directory, &mut cached) {
                        Err(error) => (state.lock().unwrap(), Err(error), false),
                        Ok(exes) => {
                            // Unrelated programs cost neither a journal read nor a routes lock.
                            if !exes
                                .iter()
                                .any(|waiting_exe| same_program(waiting_exe, &exe))
                            {
                                continue;
                            }
                            match load(directory) {
                                Err(error) => (state.lock().unwrap(), Err(error), false),
                                Ok(journal) => {
                                    let guard = state.lock().unwrap();
                                    // Any still-active program costs no device call.
                                    if !journal.apps.iter().any(|app| {
                                        idle(&guard, app) && same_program(&app.exe, &exe)
                                    }) {
                                        continue;
                                    }
                                    let result =
                                        restore_running(apps, &guard, directory, &[(pid, exe)]);
                                    (guard, result, false)
                                }
                            }
                        }
                    },
                }
            };
        if matches!(&result, Err(error) if no_sound_yet(error)) {
            soon = Some(Instant::now() + WATCH);
        } else if did_sweep || matches!(&result, Ok(false)) {
            soon = None;
        }
        // One lock from the restore's device changes to the decision to
        // stop: a stream ending meanwhile finds the watcher either running
        // or gone.
        if !waits_still(&mut guard, result, &mut reported) {
            return Ok(());
        }
    }
}

/// [`watch`] without process starts: a look every [`WATCH`].
fn poll(directory: &Path) {
    let mut reported = Reported::default();
    loop {
        std::thread::sleep(WATCH);
        let (mut state, result) = restore_now(directory);
        if !waits_still(&mut state, result, &mut reported) {
            return;
        }
    }
}

/// What a watcher told: an error once until it changes, and a game that
/// runs without opening its sound once it did so for [`SILENT_FOR`].
#[derive(Default)]
pub(super) struct Reported {
    error: Option<String>,
    pub(super) silent_since: Option<Instant>,
    pub(super) said_silent: bool,
}

/// After a watcher's restore: whether it watches on. It ends when nothing
/// waits; an error is told once until it changes.
pub(super) fn waits_still(
    state: &mut State,
    result: Result<bool>,
    reported: &mut Reported,
) -> bool {
    let silent = matches!(&result, Err(error) if no_sound_yet(error));
    if !silent {
        reported.silent_since = None;
        reported.said_silent = false;
    }
    match result {
        Ok(true) => true,
        Ok(false) => {
            state.watching = false;
            false
        }
        // Not a failure: it waits for the game's sound.
        Err(_) if silent => {
            let since = *reported.silent_since.get_or_insert_with(Instant::now);
            if !reported.said_silent && since.elapsed() >= SILENT_FOR {
                reported.said_silent = true;
                tracing::warn!(
                    "a game runs without opening its sound for {} s: its own audio device is put back once it does",
                    SILENT_FOR.as_secs()
                );
            }
            true
        }
        Err(error) => {
            let detail = format!("{error:#}");
            let reported = &mut reported.error;
            if reported.as_ref() != Some(&detail) {
                tracing::warn!(
                    error = detail,
                    "game audio devices could not be restored; retrying"
                );
                *reported = Some(detail);
            }
            true
        }
    }
}
