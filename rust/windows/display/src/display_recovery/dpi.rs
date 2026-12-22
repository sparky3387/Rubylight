//! The Windows scale of every physical display from before a virtual display
//! joined the desktop, kept in the recovery journal and put back once the last
//! virtual display is gone, or by recovery after a crash (issue #129). Windows
//! can give a physical display another scale while a virtual one comes or
//! goes; [`super::dpi_settle`] checks that the restored scale stays.

use super::{Journal, PATH, dpi_settle, lock, read_journal};
use anyhow::{Context, Result};
use std::{
    collections::BTreeMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// The journal entry that holds the baseline.
pub(super) const ID: &str = "physical-dpi-baseline";
/// How long a restore waits for the virtual displays to leave Windows after
/// they were removed (a clean end) or their host died (the driver drops them
/// when the host's handles close, or after ten silent seconds).
pub(super) const LEAVE_AFTER_REMOVAL: Duration = Duration::from_secs(5);
pub(super) const LEAVE_AFTER_CRASH: Duration = Duration::from_secs(12);

/// How many virtual displays hold the baseline now. Never held while the
/// journal lock is taken, so a restore may read it under that lock.
static USERS: Mutex<usize> = Mutex::new(0);
/// Serializes concurrent `DpiBaseline::acquire()` calls so a second virtual
/// display cannot hotplug before the first finishes recording pre-hotplug DPI
/// scales. Never acquired by `Drop`, `restore()`, or under the journal lock
/// (lock order: `RECORD_GATE` -> `USERS`, `RECORD_GATE` -> journal lock -> `USERS`).
static RECORD_GATE: Mutex<()> = Mutex::new(());
/// One restore at a time; a new virtual display never waits for one.
static RESTORE: Mutex<()> = Mutex::new(());
/// Active background `dpi-restore` thread handle so clean shutdown, recovery
/// reset, or a replacement spawn joins it instead of exiting mid-restore.
static RESTORE_THREAD: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
/// Counts virtual displays acquired, so a restore can tell that one came and
/// went while it ran.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// Set when a drop deferred spawning a restore because an incoming launch was
/// taking over from `wake-watch`; cleared on `acquire` or when the launch hold
/// ends without acquiring a virtual display (`DpiBaseline::restore_if_owed`).
static DEFERRED: AtomicBool = AtomicBool::new(false);

/// Held by every virtual display for its lifetime. The first one records each
/// physical display's scale before the virtual display is added; when the last
/// one is dropped, after its display was removed, every scale Windows left
/// elsewhere is put back and checked. Nothing changes for a display whose
/// scale stayed.
pub struct DpiBaseline {
    /// The displays this token's record put in the baseline.
    recorded: Vec<String>,
    /// [`GENERATION`] once this token was counted.
    generation: u64,
    stage: Stage,
}

/// How far creating a token's virtual display got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Windows does not have the display: no scale moved for it.
    Recorded,
    /// The driver added the display, and creating it failed after that.
    Added,
    /// The display was created.
    Created,
}

/// Where the last token's drop puts the scales back.
#[derive(Debug, PartialEq, Eq)]
enum Restore {
    /// On a thread of its own, serialized by [`RESTORE`], so dropping a virtual
    /// display never blocks session teardown, the virtual display leases' lock,
    /// or `hold_off_wake_watch`.
    Aside,
    /// Deferred while an incoming launch stops `wake-watch` and takes over the
    /// baseline; [`DpiBaseline::restore_if_owed`] runs it if the launch ends
    /// without acquiring a virtual display.
    Deferred,
    No,
}

thread_local! {
    /// Whether this thread holds the virtual display leases' lock.
    static LEASING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Suppresses spawning a background restore while dropping a display for an
    /// incoming launch ([`DpiBaseline::while_deferring_restore`]).
    static DEFER_RESTORE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f`, which holds the virtual display leases' lock: a token dropped
/// meanwhile puts the scales back on a thread of its own.
pub fn while_leasing<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            LEASING.set(self.0);
        }
    }
    let _reset = Reset(LEASING.replace(true));
    f()
}

impl DpiBaseline {
    /// Run `f` while deferring any `dpi-restore` spawn from dropping the last
    /// [`DpiBaseline`]. Used when `hold_off_wake_watch` stops `wake-watch` for
    /// an incoming launch so the old display's drop does not race the new
    /// launch; [`Self::restore_if_owed`] runs the restore if no virtual display
    /// is acquired before the launch hold ends.
    pub(crate) fn while_deferring_restore<R>(f: impl FnOnce() -> R) -> R {
        struct Reset(bool);
        impl Drop for Reset {
            fn drop(&mut self) {
                DEFER_RESTORE.set(self.0);
            }
        }
        let _reset = Reset(DEFER_RESTORE.replace(true));
        f()
    }

    /// Run a previously deferred background DPI restore if no virtual display
    /// took ownership of the baseline.
    pub(crate) fn restore_if_owed() {
        let generation = {
            let users = crate::lock_unpoisoned(&USERS);
            if *users > 0 || !DEFERRED.swap(false, Ordering::AcqRel) {
                return;
            }
            GENERATION.load(Ordering::Acquire)
        };
        spawn_restore(generation);
    }

    pub fn acquire() -> Self {
        let _gate = crate::lock_unpoisoned(&RECORD_GATE);
        let (first, generation) = {
            let mut users = crate::lock_unpoisoned(&USERS);
            *users += 1;
            DEFERRED.store(false, Ordering::Release);
            (*users == 1, GENERATION.fetch_add(1, Ordering::AcqRel) + 1)
        };
        let recorded = if first {
            record().unwrap_or_else(|error| {
                tracing::warn!(error = %format!("{error:#}"), "could not record the physical displays' Windows scale before adding a virtual display");
                Vec::new()
            })
        } else {
            Vec::new()
        };
        Self {
            recorded,
            generation,
            stage: Stage::Recorded,
        }
    }

    /// The driver added the display: Windows may move the scales from now on.
    pub fn added(&mut self) {
        self.stage = Stage::Added;
    }

    /// The display was created; the end of its last stream drops the token.
    pub fn created(&mut self) {
        self.stage = Stage::Created;
    }
}

impl Drop for DpiBaseline {
    fn drop(&mut self) {
        let defer = DEFER_RESTORE.get();
        let (last, drop_generation, already_deferred) = {
            let mut users = crate::lock_unpoisoned(&USERS);
            *users = users.saturating_sub(1);
            let last = *users == 0;
            let drop_generation = GENERATION.load(Ordering::Acquire);
            let deferred = last && defer && matches!(self.stage, Stage::Created | Stage::Added);
            if deferred {
                DEFERRED.store(true, Ordering::Release);
            }
            (last, drop_generation, deferred)
        };
        if !last || already_deferred {
            return;
        }
        let owed = || {
            abandon(&self.recorded, self.generation).unwrap_or_else(|error| {
                tracing::warn!(error = %format!("{error:#}"), "could not take a failed virtual display's scales out of the baseline");
                false
            })
        };
        match last_drop(self.stage, defer, owed) {
            Restore::Aside => spawn_restore(drop_generation),
            Restore::Deferred => {
                mark_deferred(drop_generation);
            }
            Restore::No => {}
        }
    }
}

/// Records a deferred restore for `drop_generation` only while holding [`USERS`]
/// and confirming no newer [`DpiBaseline`] has been acquired since the drop.
fn mark_deferred(drop_generation: u64) -> bool {
    let users = crate::lock_unpoisoned(&USERS);
    if *users == 0 && GENERATION.load(Ordering::Acquire) == drop_generation {
        DEFERRED.store(true, Ordering::Release);
        true
    } else {
        false
    }
}

/// What the last token's drop does. A creation that failed before Windows had
/// the display moved no scale: only a restore an earlier virtual display left
/// owed (`owed`, which takes this one's record out) still runs. Drops always
/// restore off-thread (`Restore::Aside`) so teardown, the leases lock, and
/// `hold_off_wake_watch` never stall for up to 6.5 s waiting for Windows DPI
/// settle; `defer` holds the spawn while an incoming launch takes over.
fn last_drop(stage: Stage, defer: bool, owed: impl FnOnce() -> bool) -> Restore {
    let needs_restore = match stage {
        Stage::Created | Stage::Added => true,
        Stage::Recorded => owed(),
    };
    if !needs_restore {
        Restore::No
    } else if defer {
        Restore::Deferred
    } else {
        Restore::Aside
    }
}

/// Wait for any active background `dpi-restore` thread to finish so clean
/// shutdown, recovery reset, or a replacement restore never leaves Windows DPI
/// restoration interrupted mid-flight.
pub fn join_pending_restore() {
    let handle = crate::lock_unpoisoned(&RESTORE_THREAD).take();
    if let Some(handle) = handle
        && let Err(panic) = handle.join()
    {
        tracing::warn!(?panic, "dpi-restore thread panicked during join");
    }
}

fn spawn_restore(generation: u64) {
    let mut slot = crate::lock_unpoisoned(&RESTORE_THREAD);
    let previous = std::sync::Arc::new(std::sync::Mutex::new(slot.take()));
    let worker_previous = std::sync::Arc::clone(&previous);
    // Move any in-flight `dpi-restore` handle into the replacement worker so
    // callers dropping `DpiBaseline` / `WakeWatchOff` never block synchronously
    // on Win32 CCD queries or the journal lock, while `join_pending_restore()`
    // still transitively waits for the entire chain at shutdown/reset.
    match std::thread::Builder::new()
        .name("dpi-restore".into())
        .spawn(move || {
            let prev = crate::lock_unpoisoned(&worker_previous).take();
            if let Some(prev) = prev
                && let Err(panic) = prev.join()
            {
                tracing::warn!(?panic, "superseded dpi-restore thread panicked during join");
            }
            restore_logged(generation);
        }) {
        Ok(handle) => {
            *slot = Some(handle);
        }
        Err(error) => {
            *slot = crate::lock_unpoisoned(&previous).take();
            tracing::warn!(error = %error, "could not start putting the physical displays' Windows scale back");
        }
    }
}

fn restore_logged(generation: u64) {
    if let Err(error) = restore(generation) {
        tracing::warn!(error = %format!("{error:#}"), "could not put the physical displays' Windows scale back");
    }
}

/// Take out what a failed creation's token recorded, unless a virtual display
/// counted since holds the baseline. True when it still holds scales to put
/// back.
fn abandon(recorded: &[String], generation: u64) -> Result<bool> {
    if PATH.get().is_none() {
        return Ok(false);
    }
    let mut owed = false;
    super::change_journal(|journal| {
        if !in_use() {
            let alone = GENERATION.load(Ordering::Acquire) == generation;
            owed = abandoned(journal, recorded, alone);
        }
    })?;
    Ok(owed)
}

/// [`abandon`] on the journal: `alone` when no virtual display was counted
/// after the failed one, which could rely on its record.
pub(super) fn abandoned(journal: &mut Journal, recorded: &[String], alone: bool) -> bool {
    if alone {
        for id in recorded {
            forget(journal, id);
        }
    }
    journal
        .entries
        .get(ID)
        .and_then(|entry| entry.dpi_baseline.as_ref())
        .is_some_and(|baseline| !baseline.is_empty())
}

fn in_use() -> bool {
    *crate::lock_unpoisoned(&USERS) > 0
}

/// Record the scales unless display recovery is not set up, as in a probe;
/// the displays this put in the baseline.
fn record() -> Result<Vec<String>> {
    if PATH.get().is_none() {
        return Ok(Vec::new());
    }
    let scales = physical_scales()?;
    let mut recorded = Vec::new();
    super::change_journal(|journal| recorded = merge(journal, scales))?;
    Ok(recorded)
}

/// Add the scales read now to the baseline. A display already in it keeps its
/// recorded scale: that one is from before an earlier virtual display, which
/// has not been put back yet. A display whose scale a stream leases is that
/// stream's to restore and stays out. Returns the displays it put in.
pub(super) fn merge(journal: &mut Journal, scales: BTreeMap<String, u32>) -> Vec<String> {
    let leased: Vec<String> = journal
        .entries
        .iter()
        .filter(|(_, entry)| entry.scale.is_some())
        .map(|(id, _)| id.clone())
        .collect();
    let entry = journal.entries.entry(ID.into()).or_default();
    entry.stale = false;
    let baseline = entry.dpi_baseline.get_or_insert_with(BTreeMap::new);
    let mut added = Vec::new();
    for (id, percent) in scales {
        if !leased.contains(&id) && !baseline.contains_key(&id) {
            baseline.insert(id.clone(), percent);
            added.push(id);
        }
    }
    if baseline.is_empty() {
        entry.dpi_baseline = None;
    }
    added
}

/// Take a display out of the baseline.
pub(super) fn forget(journal: &mut Journal, id: &str) {
    if let Some(entry) = journal.entries.get_mut(ID)
        && let Some(baseline) = &mut entry.dpi_baseline
    {
        baseline.remove(id);
        if baseline.is_empty() {
            entry.dpi_baseline = None;
        }
    }
}

/// Sleep for `duration`, waking early in short slices once `abort` becomes true.
fn sleep_until_abort(duration: Duration, abort: &impl Fn() -> bool) {
    const SLICE: Duration = Duration::from_millis(25);
    let started = Instant::now();
    while !abort() {
        let remaining = duration.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return;
        }
        std::thread::sleep(remaining.min(SLICE));
    }
}

/// The last virtual display is gone: put the recorded scales back. A new
/// virtual display that arrives meanwhile takes the baseline over, and a
/// display a stream leases meanwhile is that stream's. A scale changed by hand
/// during the stream is put back too: the host cannot tell it from one
/// Windows moved, which is what this restore is for.
fn restore(expected_generation: u64) -> Result<()> {
    let aborted = || in_use() || GENERATION.load(Ordering::Acquire) != expected_generation;
    if aborted() {
        return Ok(());
    }
    let _serial = crate::lock_unpoisoned(&RESTORE);
    if aborted() {
        return Ok(());
    }
    let Some(path) = PATH.get().filter(|p| p.exists()) else {
        return Ok(());
    };
    let baseline = {
        let _guard = lock(path)?;
        read_journal(path)?
            .entries
            .get(ID)
            .and_then(|entry| entry.dpi_baseline.clone())
            .unwrap_or_default()
    };
    if baseline.is_empty() || aborted() {
        return Ok(());
    }
    let outcome = crate::desktop::on_input_desktop(|| {
        wait_for_virtual_displays(LEAVE_AFTER_REMOVAL, aborted);
        if aborted() {
            return dpi_settle::Settled::default();
        }
        settle_abortable(
            &baseline,
            |id, set| while_journal(|journal| !aborted() && in_baseline(journal, id), set),
            aborted,
        )
    });
    if aborted() {
        return Ok(());
    }
    let mut drifted = Vec::new();
    super::change_journal(|journal| {
        // A virtual display that came (and maybe went) meanwhile holds the
        // baseline now; its own end restores and checks again.
        if aborted() {
            return;
        }
        // A display a stream leased meanwhile left the baseline: not a drift.
        drifted = outcome
            .drifted
            .iter()
            .filter(|id| in_baseline(journal, id))
            .cloned()
            .collect();
        if let Some(entry) = journal.entries.get_mut(ID) {
            entry.stale = false;
            // Settled scales clear the baseline; a drifted scale keeps its
            // entry so the next restore retries it, like other entries.
            super::restore::retain_drifted_baseline(&mut entry.dpi_baseline, &drifted);
        }
    })?;
    if drifted.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("the Windows scale did not stay on {}", drifted.join(", "))
    }
}

fn in_baseline(journal: &Journal, id: &str) -> bool {
    journal
        .entries
        .get(ID)
        .and_then(|entry| entry.dpi_baseline.as_ref())
        .is_some_and(|baseline| baseline.contains_key(id))
}

/// Run `set` under the journal lock when `wanted` still holds for the journal
/// then: a stream that leases the display's scale, or a new virtual display,
/// cannot slip in between the check and the set.
fn while_journal(
    wanted: impl FnOnce(&Journal) -> bool,
    set: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let Some(path) = PATH.get() else {
        return set();
    };
    let _guard = lock(path)?;
    let journal = if path.exists() {
        read_journal(path)?
    } else {
        Journal::default()
    };
    if wanted(&journal) { set() } else { Ok(()) }
}

/// Wait, up to `bound`, until Windows lists no Rubylight virtual display, or
/// `abort` says to stop. Windows can move a scale again as one leaves.
pub(super) fn wait_for_virtual_displays(bound: Duration, abort: impl Fn() -> bool) {
    let started = Instant::now();
    while started.elapsed() < bound && !abort() {
        let listed = crate::display::basic_monitors()
            .map(|all| all.iter().any(|m| m.is_rubylight()))
            .unwrap_or(false);
        if !listed {
            return;
        }
        sleep_until_abort(Duration::from_millis(100), &abort);
    }
    if !abort() {
        tracing::info!(
            waited_ms = started.elapsed().as_millis() as u64,
            "a virtual display is still listed; checking the scales anyway"
        );
    }
}

/// [`dpi_settle::settle`] on the connected physical displays, logged. `check`
/// runs each set it lets through.
pub(super) fn settle(
    expected: &BTreeMap<String, u32>,
    check: impl Fn(&str, &mut dyn FnMut() -> Result<()>) -> Result<()>,
) -> dpi_settle::Settled {
    settle_abortable(expected, check, || false)
}

/// [`settle`] that stops early when `abort` becomes `true`.
fn settle_abortable(
    expected: &BTreeMap<String, u32>,
    check: impl Fn(&str, &mut dyn FnMut() -> Result<()>) -> Result<()>,
    abort: impl Fn() -> bool,
) -> dpi_settle::Settled {
    let outcome = dpi_settle::settle_until(
        expected,
        physical_scales,
        |id, percent| {
            check(id, &mut || {
                let monitors = crate::display::basic_monitors()?;
                let monitor = monitors
                    .iter()
                    .find(|m| m.device_id == id)
                    .context("the display is gone")?;
                tracing::info!(output = %monitor.display_name, scale = percent, "putting a display's Windows scale back");
                crate::display::set_dpi_scale(monitor, percent)
            })
        },
        |duration| sleep_until_abort(duration, &abort),
        &abort,
    );
    if abort() {
        tracing::debug!(
            dpi_settled_after_ms = outcome.after_ms,
            "aborted background physical display scale check because a new virtual display was acquired"
        );
    } else if outcome.reapplied > 0 || !outcome.settled {
        tracing::info!(
            dpi_settled_after_ms = outcome.after_ms,
            settled = outcome.settled,
            reapplied = outcome.reapplied,
            drifted = ?outcome.drifted,
            absent = ?outcome.absent,
            "physical displays' Windows scale checked after a restore"
        );
    } else {
        tracing::debug!(
            dpi_settled_after_ms = outcome.after_ms,
            "physical displays kept their Windows scale"
        );
    }
    outcome
}

/// Check that a display a stream scaled keeps the scale put back at its end,
/// and put it back again within the bound when Windows moved it; a stream
/// that leases the display's scale meanwhile has it.
pub fn settle_scale(id: &str, percent: u32) -> Result<()> {
    let expected = BTreeMap::from([(id.to_owned(), percent)]);
    let outcome = crate::desktop::on_input_desktop(|| {
        settle(&expected, |id, set| {
            while_journal(
                |journal| journal.entries.get(id).is_none_or(|e| e.scale.is_none()),
                set,
            )
        })
    });
    if outcome.drifted.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("the Windows scale did not stay at {percent}%")
    }
}

/// The scale of each connected physical display, by device id.
fn physical_scales() -> Result<BTreeMap<String, u32>> {
    Ok(crate::display::basic_monitors()?
        .iter()
        .filter(|m| m.is_known_physical())
        .filter_map(|m| {
            crate::display::dpi_scale(m)
                .ok()
                .map(|percent| (m.device_id.clone(), percent))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::super::Entry;
    use super::*;

    fn scales(list: &[(&str, u32)]) -> BTreeMap<String, u32> {
        list.iter().map(|(id, p)| ((*id).into(), *p)).collect()
    }

    #[test]
    fn the_baseline_records_each_physical_display_once_and_keeps_the_oldest() {
        let mut journal = Journal::default();
        merge(&mut journal, scales(&[("primary", 150), ("side", 100)]));
        // A second virtual display before the first was put back: Windows has
        // moved the primary meanwhile, and the scale from before stays.
        merge(&mut journal, scales(&[("primary", 100), ("tv", 200)]));
        assert_eq!(
            journal.entries[ID].dpi_baseline,
            Some(scales(&[("primary", 150), ("side", 100), ("tv", 200)]))
        );
        assert!(journal.entries[ID].pending());
    }

    #[test]
    fn a_display_whose_scale_a_stream_leases_stays_out_of_the_baseline() {
        let mut journal = Journal::default();
        journal.entries.insert(
            "side".into(),
            Entry {
                scale: Some((100, 125)),
                ..Default::default()
            },
        );
        merge(&mut journal, scales(&[("primary", 150), ("side", 125)]));
        assert_eq!(
            journal.entries[ID].dpi_baseline,
            Some(scales(&[("primary", 150)]))
        );
        // A lease taken later takes the display out as well.
        forget(&mut journal, "primary");
        assert_eq!(journal.entries[ID].dpi_baseline, None);
        assert!(!journal.entries[ID].pending());
    }

    #[test]
    fn a_failed_creation_never_restores_under_the_display_leases_lock() {
        // Every drop restores off-thread so neither teardown nor the leases lock blocks.
        let last = |stage, defer| last_drop(stage, defer, || unreachable!());
        assert_eq!(last(Stage::Created, false), Restore::Aside);
        assert_eq!(last(Stage::Created, true), Restore::Deferred);
        // Windows had the display, which may have moved a scale.
        assert_eq!(last(Stage::Added, false), Restore::Aside);
        assert_eq!(last(Stage::Added, true), Restore::Deferred);
        // Windows never had it: nothing to put back unless an earlier
        // virtual display left a restore owed.
        assert_eq!(last_drop(Stage::Recorded, false, || false), Restore::No);
        assert_eq!(last_drop(Stage::Recorded, false, || true), Restore::Aside);
        assert_eq!(last_drop(Stage::Recorded, true, || true), Restore::Deferred);
    }

    #[test]
    fn defer_restore_resets_even_on_panic() {
        assert!(!DEFER_RESTORE.get());
        let inside = DpiBaseline::while_deferring_restore(|| {
            DpiBaseline::while_deferring_restore(|| DEFER_RESTORE.get()) && DEFER_RESTORE.get()
        });
        assert!(inside);
        assert!(!DEFER_RESTORE.get());
        let unwound = std::panic::catch_unwind(|| {
            DpiBaseline::while_deferring_restore::<()>(|| panic!("defer"))
        });
        assert!(unwound.is_err());
        assert!(!DEFER_RESTORE.get());
    }

    /// Serializes unit tests that mutate the process-global `USERS`/`GENERATION`/`DEFERRED` statics.
    static GLOBAL_STATE_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn background_restore_aborts_immediately_when_in_use_or_generation_changes() {
        let _guard = crate::lock_unpoisoned(&GLOBAL_STATE_LOCK);
        let started = Instant::now();
        wait_for_virtual_displays(Duration::from_secs(5), || true);
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "abortable wait_for_virtual_displays should return immediately when aborted"
        );

        let started = Instant::now();
        sleep_until_abort(Duration::from_secs(5), &|| true);
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "sleep_until_abort should return immediately when already aborted"
        );

        // Acquiring a newer generation makes `restore(stale_gen)` return immediately.
        let stale_gen = GENERATION.load(Ordering::Acquire);
        let token = DpiBaseline::acquire();
        assert!(in_use());
        let started = Instant::now();
        restore(stale_gen).unwrap();
        assert!(started.elapsed() < Duration::from_millis(100));
        drop(token);
    }

    #[test]
    fn deferred_drop_does_not_clobber_concurrent_acquire() {
        let _guard = crate::lock_unpoisoned(&GLOBAL_STATE_LOCK);
        DEFERRED.store(false, Ordering::Release);

        // Dropping a Created token while deferring marks DEFERRED under USERS.
        let mut first = DpiBaseline::acquire();
        first.created();
        let gen1 = first.generation;
        DpiBaseline::while_deferring_restore(|| drop(first));
        assert!(DEFERRED.load(Ordering::Acquire));

        // A concurrent acquire() clears DEFERRED and advances GENERATION.
        let second = DpiBaseline::acquire();
        let gen2 = second.generation;
        assert!(gen2 > gen1);
        assert!(!DEFERRED.load(Ordering::Acquire));

        // A delayed mark_deferred(gen1) from an earlier drop must NOT clobber
        // DEFERRED while the newer token is active.
        assert!(!mark_deferred(gen1));
        assert!(!DEFERRED.load(Ordering::Acquire));

        // Even after the newer token drops (users == 0), a stale drop_generation
        // must still NOT set DEFERRED.
        drop(second);
        assert!(!in_use());
        assert!(!mark_deferred(gen1));
        assert!(!DEFERRED.load(Ordering::Acquire));

        // Only the matching generation with users == 0 may set DEFERRED.
        assert!(mark_deferred(gen2));
        assert!(DEFERRED.load(Ordering::Acquire));
        DEFERRED.store(false, Ordering::Release);
    }

    #[test]
    fn leasing_holds_only_while_the_leases_lock_is_held() {
        assert!(!LEASING.get());
        let inside = while_leasing(|| while_leasing(|| LEASING.get()) && LEASING.get());
        assert!(inside);
        assert!(!LEASING.get());
        let unwound = std::panic::catch_unwind(|| while_leasing::<()>(|| panic!("lease")));
        assert!(unwound.is_err());
        assert!(!LEASING.get());
    }

    #[test]
    fn a_failed_creation_takes_out_only_what_it_recorded() {
        let mut journal = Journal::default();
        assert_eq!(
            merge(&mut journal, scales(&[("primary", 150)])),
            vec!["primary".to_owned()]
        );
        assert!(!abandoned(&mut journal, &["primary".into()], true));
        assert_eq!(journal.entries[ID].dpi_baseline, None);

        // An earlier virtual display's scale is still owed: it stays, and a
        // restore runs for it.
        let mut journal = Journal::default();
        merge(&mut journal, scales(&[("primary", 150)]));
        let recorded = merge(&mut journal, scales(&[("primary", 100), ("tv", 200)]));
        assert_eq!(recorded, vec!["tv".to_owned()]);
        assert!(abandoned(&mut journal, &recorded, true));
        assert_eq!(
            journal.entries[ID].dpi_baseline,
            Some(scales(&[("primary", 150)]))
        );

        // A virtual display counted after the failed one may rely on its
        // record: everything stays.
        let mut journal = Journal::default();
        let recorded = merge(&mut journal, scales(&[("primary", 150)]));
        assert!(abandoned(&mut journal, &recorded, false));
        assert_eq!(
            journal.entries[ID].dpi_baseline,
            Some(scales(&[("primary", 150)]))
        );
    }

    #[test]
    fn a_journal_from_an_older_host_reads_without_the_new_fields() {
        let old = r#"{"pid":4,"started":9,"entries":{"primary":{"output":"DISPLAY1","mode":null,"hdr":null,"scale":[150,100]}}}"#;
        let journal: Journal = serde_json::from_str(old).unwrap();
        let entry = journal.entries.values().next().unwrap();
        assert_eq!(entry.scale, Some((150, 100)));
        assert!(!entry.scale_requested);
        assert_eq!(entry.dpi_baseline, None);
        // And the new fields survive a round trip; the display a stream
        // leases stays out of the baseline.
        let mut journal = journal;
        merge(&mut journal, scales(&[("primary", 100), ("side", 125)]));
        let text = serde_json::to_string(&journal).unwrap();
        let back: Journal = serde_json::from_str(&text).unwrap();
        assert_eq!(
            back.entries[ID].dpi_baseline,
            Some(scales(&[("side", 125)]))
        );
    }

    #[test]
    fn settle_scale_runs_on_the_input_desktop() {
        let source = include_str!("dpi.rs");
        let settle_fn = source.split("pub fn settle_scale(").nth(1).unwrap();
        let settle_fn = settle_fn.split("/// The scale of each").next().unwrap();
        let desktop_call = settle_fn.find("crate::desktop::on_input_desktop(").unwrap();
        let inner_settle = settle_fn.find("settle(").unwrap();
        assert!(desktop_call < inner_settle);
    }

    #[test]
    fn join_pending_restore_waits_for_and_clears_active_thread() {
        let _guard = crate::lock_unpoisoned(&GLOBAL_STATE_LOCK);
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let done_thread = done.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            done_thread.store(true, Ordering::Release);
        });
        *crate::lock_unpoisoned(&RESTORE_THREAD) = Some(handle);
        join_pending_restore();
        assert!(done.load(Ordering::Acquire));
        assert!(crate::lock_unpoisoned(&RESTORE_THREAD).is_none());
        // Calling again when idle is a clean no-op.
        join_pending_restore();
    }

    #[test]
    fn dpi_helpers_use_basic_monitors_without_hdr_queries() {
        let source = include_str!("dpi.rs");
        let prod = source.split("#[cfg(test)]").next().unwrap();
        assert_eq!(prod.matches("crate::display::basic_monitors()").count(), 3);
        assert!(!prod.contains("crate::display::monitors()"));
    }
}
