//! The host's session state (plan item A4).
//!
//! `butterpollo_session::session_state::Machine` holds the state:
//! idle, preparing, launching, streaming, suspended, stopping. This module
//! feeds it what the host observes (stream sessions, the running app, the
//! displays kept between streams), moves it at the points where the host
//! launches and tears down, and runs the four actions of the native API.
//!
//! The state only gates the native actions and is read back as a
//! `SessionSnapshot`. Stock Moonlight flows (`/launch`, `/resume`, `/cancel`,
//! RTSP and ENet disconnects, "Quit app") run exactly as before; they pass the
//! same choke points, `session_begin` and `session_teardown`, which only
//! record what they do.
//!
//! Lock order: the session mutex is outermost. Nothing calls into it while
//! holding `sessions`, `current_app` or `app_display`.
use crate::state::{Host, app_identity};
use butterpollo_session::{
    native::{self, SessionSnapshot},
    session::Role,
    session_state::{Facts, Journal, Machine, Outcome, Plan, Refusal},
    state::App,
};
use rubylight_native_api::session::{SessionApp, State};
#[cfg(test)]
use std::sync::mpsc;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError},
    time::Duration,
};

/// The session journal in the profile directory. It exists only while a
/// session does, so one found at startup means the host stopped mid-session.
pub const JOURNAL: &str = "session.json";
/// How long End session and Close game wait for streams to release their
/// resources before they report the session idle.
const TEARDOWN_WAIT: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(5)
};
#[cfg(test)]
thread_local! {
    /// A longer wait for a test that must see the stream end it, not the
    /// deadline: a busy PC can take 300 ms to run the stand-in worker.
    static TEARDOWN_WAIT_OVERRIDE: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}
/// How long `Host::stop_launch` looks for a launch that holds the launch lock to name itself.
const LAUNCH_NAME_WAIT: Duration = Duration::from_millis(250);
/// How long `Host::stop_launch` waits for a stopped launch to let go of the lock: the undo
/// commands of its finished preparation commands run first.
const LAUNCH_STOP_WAIT: Duration = Duration::from_secs(30);
/// How long a stream teardown may run before [`Host::session_tick`] reaps
/// it: far longer than any healthy teardown (the launch waits are
/// seconds), short enough that a wedged one does not block launches with
/// 503 STILL_CLOSING for the host's whole uptime. Reaping forgets the
/// registry entry and stops the app it streamed; the supervisor's
/// journal-heartbeat watchdog (service crate) remains the backstop for a
/// teardown wedged so hard the tick itself stops running.
const TEARDOWN_MAX_AGE: Duration = Duration::from_secs(60);
fn teardown_wait() -> Duration {
    #[cfg(test)]
    if let Some(wait) = TEARDOWN_WAIT_OVERRIDE.get() {
        return wait;
    }
    TEARDOWN_WAIT
}

/// A lock that a panic elsewhere poisoned still guards the same data, and the
/// teardown and launch guards run while a panic may unwind: they must not
/// panic again, which would abort the host.
pub(crate) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How soon the journal writer retries a write or delete that failed.
const RETRY: Duration = if cfg!(test) {
    Duration::from_millis(30)
} else {
    Duration::from_secs(2)
};

/// Bounded O(1)-memory slot coalescing pending journal writes.
struct JournalSlot {
    /// Newest journal state requested by `Control::persist`; `Some(None)` deletes the file.
    pending: Option<Option<Journal>>,
    /// Monotonic sequence number assigned to each `write`.
    requested: u64,
    /// Highest `requested` sequence number whose write attempt has completed.
    attempted: u64,
    closed: bool,
}

struct JournalQueue {
    slot: Mutex<JournalSlot>,
    wake: Condvar,
}

fn target_reached(attempted: u64, target: u64) -> bool {
    attempted.wrapping_sub(target) < (1u64 << 63)
}

impl JournalQueue {
    fn new() -> Self {
        Self {
            slot: Mutex::new(JournalSlot {
                pending: None,
                requested: 0,
                attempted: 0,
                closed: false,
            }),
            wake: Condvar::new(),
        }
    }

    fn write(&self, journal: Option<Journal>) {
        let mut slot = locked(&self.slot);
        slot.pending = Some(journal);
        slot.requested = slot.requested.wrapping_add(1);
        self.wake.notify_one();
    }

    fn flush(&self, timeout: Duration) {
        let mut slot = locked(&self.slot);
        let target = slot.requested;
        if target_reached(slot.attempted, target) || slot.closed {
            return;
        }
        let deadline = std::time::Instant::now() + timeout;
        while !target_reached(slot.attempted, target) && !slot.closed {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (guard, timeout_result) = self
                .wake
                .wait_timeout(slot, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            slot = guard;
            if timeout_result.timed_out() {
                break;
            }
        }
    }

    fn close(&self) {
        let mut slot = locked(&self.slot);
        slot.closed = true;
        self.wake.notify_all();
    }
}

#[cfg(test)]
enum Message {
    /// The journal the file should hold now, `None` for no file.
    Write(Option<Journal>),
    /// Answer once every message before this one was applied.
    Flush(mpsc::Sender<()>),
}

pub struct Control {
    machine: Machine,
    journal: PathBuf,
    /// What the writer was last told; `None` when it must be told again.
    sent: Option<Option<Journal>>,
    queue: Option<Arc<JournalQueue>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Control {
    pub fn new(directory: &Path) -> Self {
        let journal = directory.join(JOURNAL);
        let queue = Arc::new(JournalQueue::new());
        let worker_queue = Arc::clone(&queue);
        let path = journal.clone();
        let writer = std::thread::Builder::new()
            .name("session-journal".into())
            .spawn(move || write_journal_queue(&path, &worker_queue));
        let (queue, thread) = match writer {
            Ok(handle) => (Some(queue), Some(handle)),
            Err(error) => {
                tracing::error!(%error, "the session journal writer could not start; a crash during a session will not be reported");
                (None, None)
            }
        };
        Self {
            machine: Machine::default(),
            journal,
            sent: Some(None),
            queue,
            thread,
        }
    }
    /// Keep the journal equal to the machine: written while a session
    /// exists, deleted when it ends. A thread of its own writes the file, so
    /// launches and requests never wait for the disk.
    fn persist(&mut self) {
        let journal = self.machine.journal();
        if self.sent.as_ref() == Some(&journal) {
            return;
        }
        if self
            .thread
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
        {
            tracing::error!(
                "the session journal writer stopped; a crash during a session will not be reported"
            );
            self.thread = None;
            self.queue = None;
            return;
        }
        let Some(queue) = &self.queue else {
            return;
        };
        queue.write(journal.clone());
        self.sent = Some(journal);
    }
}
impl Drop for Control {
    fn drop(&mut self) {
        if let Some(queue) = self.queue.take() {
            queue.close();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The journal writer: applies the newest state it was told, and retries
/// until the file matches. The journal only names a session for the warning
/// after a crash, so it is written without waiting for the disk to confirm.
fn write_journal_queue(path: &Path, queue: &JournalQueue) {
    // `None`: unknown, what is on disk may differ.
    let mut written: Option<Option<Journal>> = None;
    let mut wanted: Option<Option<Journal>> = None;
    loop {
        let (target, apply_now) = {
            let mut slot = locked(&queue.slot);
            loop {
                if let Some(journal) = slot.pending.take() {
                    wanted = Some(journal);
                }
                if slot.closed && wanted == written {
                    queue.wake.notify_all();
                    return;
                }
                let needs_write = wanted.is_some() && wanted != written;
                if slot.requested != slot.attempted {
                    break (slot.requested, needs_write);
                }
                if slot.closed {
                    if needs_write {
                        break (slot.requested, true);
                    }
                    queue.wake.notify_all();
                    return;
                }
                if needs_write {
                    let (guard, timed_out) = queue
                        .wake
                        .wait_timeout(slot, RETRY)
                        .unwrap_or_else(PoisonError::into_inner);
                    slot = guard;
                    if let Some(journal) = slot.pending.take() {
                        wanted = Some(journal);
                    }
                    if timed_out.timed_out() || slot.requested != slot.attempted {
                        break (slot.requested, wanted.is_some() && wanted != written);
                    }
                } else {
                    slot = queue
                        .wake
                        .wait(slot)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
        };
        if apply_now && let Some(journal) = &wanted {
            match apply(path, journal.as_ref()) {
                Ok(()) => written = wanted.clone(),
                Err(error) => {
                    tracing::warn!(%error, "the session journal could not be updated; trying again");
                }
            }
        }
        let mut slot = locked(&queue.slot);
        slot.attempted = target;
        if slot.closed && slot.pending.is_none() {
            // Do not retry forever against a stuck disk on shutdown; exit after one final try.
            queue.wake.notify_all();
            return;
        }
        queue.wake.notify_all();
    }
}

#[cfg(test)]
fn write_journals(path: &Path, messages: &mpsc::Receiver<Message>) {
    let queue = Arc::new(JournalQueue::new());
    let worker_queue = Arc::clone(&queue);
    let worker_path = path.to_path_buf();
    let worker = std::thread::Builder::new()
        .name("session-journal".into())
        .spawn(move || write_journal_queue(&worker_path, &worker_queue))
        .expect("spawn session journal worker");
    while let Ok(message) = messages.recv() {
        match message {
            Message::Write(journal) => queue.write(journal),
            Message::Flush(ack) => {
                queue.flush(Duration::from_secs(5));
                let _ = ack.send(());
            }
        }
    }
    queue.close();
    let _ = worker.join();
}
/// No `sync_all`: a write torn by a crash loses at most the crash warning.
fn apply(path: &Path, journal: Option<&Journal>) -> std::io::Result<()> {
    match journal {
        Some(journal) => {
            let temporary = path.with_extension("json.tmp");
            std::fs::write(&temporary, journal.to_bytes())?;
            std::fs::rename(&temporary, path).inspect_err(|_| {
                let _ = std::fs::remove_file(&temporary);
            })
        }
        None => match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        },
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}
fn session_app(apps: &[App], id: u32, name: &str) -> SessionApp {
    SessionApp {
        install_id: apps.iter().find(|app| app.id() == id).map_or_else(
            || {
                uuid::Uuid::new_v5(
                    &uuid::Uuid::NAMESPACE_URL,
                    format!("rubylight:app:{name}").as_bytes(),
                )
                .to_string()
            },
            native::install_id,
        ),
        app_id: id,
        title: name.to_owned(),
    }
}

/// An action by a device other than the session's owner is refused. Checked
/// under the launch lock, after the machine caught up with the host, so a
/// launch that finished a moment ago is judged by its real owner. `None` is a
/// host-side caller, which may act on any session.
fn owned_by(machine: &Machine, caller: Option<&str>) -> Result<(), Refusal> {
    match (machine.owner(), caller) {
        (Some(owner), Some(caller)) if owner != caller => Err(Refusal::NotOwner),
        _ => Ok(()),
    }
}

/// What a teardown ends, so a stock path that releases only some resources
/// does not report the whole session as stopping.
pub enum Scope<'a> {
    /// Streams and displays: the session, not the game.
    Session,
    /// The game too.
    Game,
    /// Only these devices' retained displays (the grace period running out).
    Displays(&'a [String]),
}

impl Host {
    /// What the host observes now.
    pub fn session_facts(&self) -> Facts {
        let (launch_pending, streaming) = {
            let sessions = locked(&self.sessions);
            (sessions.stream_pending(), sessions.streaming_devices())
        };
        let running = locked(&self.current_app)
            .as_ref()
            .map(|app| (app.id, app.name.clone(), app.owner.clone()));
        let game = running.as_ref().map(|(id, name, owner)| {
            let apps = self.apps.read().unwrap_or_else(PoisonError::into_inner);
            (session_app(&apps, *id, name), owner.clone())
        });
        let retained = locked(&self.app_display).keys().cloned().collect();
        Facts {
            launch_pending,
            streaming,
            game_running: running.is_some(),
            game,
            retained,
        }
    }
    /// Run `f` on the machine after bringing it up to date with the facts,
    /// and keep the journal current.
    pub(crate) fn with_session<R>(&self, f: impl FnOnce(&mut Machine, &Facts, u64) -> R) -> R {
        let mut control = locked(&self.session);
        let facts = self.session_facts();
        let now = now_ms();
        control.machine.observe(&facts, now);
        // Once a minute, the journal says the host is alive: a crash's duration
        // then ends at that beat, not at the next start.
        control.machine.heartbeat(now);
        let result = f(&mut control.machine, &facts, now);
        control.persist();
        // Whatever moved the machine (End session, Close game, the grace period running out,
        // /cancel, a reset), a device that is gone from the session gets its Radeon settings
        // and its games' settings file keys back, and its profile note goes. Disconnect keeps
        // the owner, so it restores nothing, and nothing is restored while a launch or teardown
        // runs: a launch that fails gives the session back.
        let settled = matches!(
            control.machine.state(),
            State::Idle | State::Streaming | State::Suspended
        );
        let settled_present = settled.then(|| Self::devices_present(&facts, &control.machine));
        // Keep `control` held across `radeon.sync`, `game_files.sync`, and `notes.settle`:
        // all three only lock in-memory state and enqueue async restore work (never blocking
        // on disk/driver I/O), and holding `control` prevents a stale Idle/settled snapshot
        // from racing a concurrent `session_begin` and reverting the new launch's settings.
        self.radeon.sync(
            || locked(&self.sessions).launching_devices(),
            || settled_present.clone(),
        );
        self.game_files
            .sync(&self.directory, || settled_present.clone());
        if let Some(present) = &settled_present
            && self.notes.has_profile()
        {
            self.notes.settle(present);
        }
        drop(control);
        result
    }
    /// The devices that are part of the session now: those streaming, the owner and, while the
    /// game runs, those with a retained display.
    fn devices_present(facts: &Facts, machine: &Machine) -> BTreeSet<String> {
        let mut present = facts.streaming.clone();
        present.extend(machine.owner().map(str::to_owned));
        if facts.game_running {
            present.extend(facts.retained.iter().cloned());
        }
        present
    }
    /// The devices that stay when `device`'s launch has just been accepted: those streaming, the
    /// launching device and the owner of the game now running. A device that is none of these
    /// has lost its session to the launch (the machine may still name it as owner until the
    /// stream connects), so its Radeon settings must be back before the new game's are written.
    pub fn devices_after_launch(&self, device: &str) -> BTreeSet<String> {
        let now = self.session_facts();
        let mut present = now.streaming;
        present.insert(device.to_owned());
        present.extend(now.game.map(|(_, owner)| owner).filter(|o| !o.is_empty()));
        present
    }
    /// Before `device`'s launch writes its game's driver settings: put back what devices
    /// that lost the session to it changed, and wait at most `wait`.
    pub fn release_replaced_settings(&self, device: &str, wait: std::time::Duration) {
        self.radeon.release_missing(
            || locked(&self.sessions).launching_devices(),
            || self.devices_after_launch(device),
            wait,
        );
    }
    /// How long the owner's retained display survives without a stream.
    fn grace_ms(&self, owner: Option<&str>) -> Option<u64> {
        let lease = locked(&self.app_display).get(owner?)?.0.clone();
        let config = self.config.read().unwrap_or_else(PoisonError::into_inner);
        let delay = if self.quick_suspend.suspended() {
            crate::quick_suspend::paused_display_timeout(&config)
        } else {
            config.display_disconnect_delay(lease.exclusive_layout())
        };
        // Clamp before the cast: a hand-edited profile can carry a delay
        // whose milliseconds overflow u64 (`as_millis` cast wraps).
        delay.map(|delay| {
            delay
                .as_millis()
                .min(u128::from(butterpollo_session::session_state::MAX_GRACE_MS))
                as u64
        })
    }

    /// The session as the native API shows it.
    pub fn session_snapshot(&self) -> SessionSnapshot {
        let mut snapshot = self.with_session(|machine, facts, _| {
            machine.snapshot(facts, self.grace_ms(machine.owner()))
        });
        self.notes
            .fill(&mut snapshot, |device| self.radeon.holds(device));
        snapshot.holder = self.session_holder(&snapshot);
        if snapshot.app.is_none()
            && snapshot.holder.is_some()
            && let Some((id, name)) = locked(&self.current_app)
                .as_ref()
                .filter(|app| !app.background)
                .map(|app| (app.id, app.name.clone()))
        {
            let apps = self.apps.read().unwrap_or_else(PoisonError::into_inner);
            snapshot.app = Some(session_app(&apps, id, &name));
        }
        snapshot
    }
    /// The session state without waiting for an action that holds the
    /// session (`None` then), and without bringing it up to date first.
    pub fn try_session_state(&self) -> Option<State> {
        match self.session.try_lock() {
            Ok(control) => Some(control.machine.state()),
            Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner().machine.state()),
            Err(TryLockError::WouldBlock) => None,
        }
    }
    /// Follow the host between launches and teardowns: a stream starts or
    /// ends, a launch is never joined, the game exits. Every housekeeping
    /// tick.
    pub fn session_tick(self: &std::sync::Arc<Self>) {
        self.with_session(|_, _, _| ());
        // A teardown that outlives TEARDOWN_MAX_AGE is wedged: forget its
        // registry entry (its stream thread's own removal then no-ops)
        // and stop the app it streamed, so later launches are not blocked
        // forever. The session machine settles when the wedged teardown's
        // guard eventually drops; a launch can take over meanwhile.
        // `RunningApp` carries no launch id (its generation is a fresh uuid
        // per app launch), so a reaped session cannot be matched to the
        // app by id. What can be checked, immediately before stopping, is
        // that the app is still the one that was running when the reap
        // happened and that no live session (a launch that took over while
        // the teardown was wedged) claims it: stopping either would kill a
        // new launch's game. The reaped ids are logged either way.
        let before = locked(&self.current_app).as_ref().map(app_identity);
        let stuck =
            locked(&self.sessions).reap_stuck_teardown(TEARDOWN_MAX_AGE, std::time::Instant::now());
        if !stuck.is_empty() {
            // Stop the wedged app on a dedicated worker locking `launch_transition`
            // so housekeeping ticks (`spawn_session_tick`) never stall up to 20+ s
            // waiting on `stop_app_if` or contend unsynchronized against `/launch`.
            let h = self.clone();
            let sessions = stuck.join(",");
            if let Err(error) = std::thread::Builder::new()
                .name("wedged-teardown-reap".into())
                .spawn(move || h.stop_reaped_teardown(stuck, before))
            {
                tracing::error!(
                    %error,
                    sessions = %sessions,
                    "wedged teardown reaper thread could not start"
                );
            }
        }
        crate::quick_suspend::tick(self);
        // Each running stream's frame rate, for the Sessions page's p95 figure.
        let now = std::time::Instant::now();
        let sessions = locked(&self.sessions);
        for session in sessions.active.values() {
            if session.launch.role == Role::Stream {
                self.session_history.sample(
                    &session.launch.id,
                    session
                        .stats
                        .frames
                        .load(std::sync::atomic::Ordering::Relaxed),
                    now,
                );
            }
        }
    }

    /// Finish reaping a wedged stream teardown under `launch_transition` so a
    /// concurrent `/launch` or `/resume` that replaced or claimed the running
    /// app is never torn down beneath it.
    fn stop_reaped_teardown(&self, stuck: Vec<String>, before: Option<crate::state::AppIdentity>) {
        let _transition = locked(&self.launch_transition);
        if self.stop.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let now_app = locked(&self.current_app).as_ref().map(app_identity);
        let claimed_by_live = match &before {
            Some((app_id, owner, _)) => {
                let sessions = locked(&self.sessions);
                sessions.active.values().any(|s| {
                    !s.stopping() && s.launch.app_id == *app_id && &s.launch.client.uuid == owner
                }) || sessions
                    .pending
                    .values()
                    .any(|p| p.live() && p.app_id == *app_id && &p.client.uuid == owner)
            }
            None => {
                let sessions = locked(&self.sessions);
                sessions.active.values().any(|s| !s.stopping())
                    || sessions.pending.values().any(|p| p.live())
            }
        };
        if before != now_app {
            tracing::warn!(
                sessions = %stuck.join(","),
                "wedged stream teardown reaped, but the running app changed before it could be stopped; leaving the new app alone"
            );
        } else if claimed_by_live {
            tracing::warn!(
                sessions = %stuck.join(","),
                "wedged stream teardown reaped, but the running app belongs to a live session; leaving it alone"
            );
        } else {
            // Guarded: stop_app rechecks this identity where it takes
            // the app, after its settle, so a launch that replaced the
            // app meanwhile is not stopped either.
            self.stop_app_if(crate::state::AppStop::TeardownWedged, before);
        }
    }

    /// Disconnect: drop the owner's stream now instead of waiting for a
    /// timeout. The game and the display stay for the grace period, so the
    /// session becomes suspended. A repeat, or any state without a stream,
    /// does nothing.
    pub fn disconnect_session(&self, caller: Option<&str>) -> Result<Outcome, Refusal> {
        let _transition = self.transition()?;
        let owner = self.with_session(|machine, _, _| {
            owned_by(machine, caller)?;
            Ok::<_, Refusal>(match machine.plan_disconnect()? {
                Plan::Run => machine.owner().map(str::to_owned),
                Plan::Skip => None,
            })
        })?;
        let Some(owner) = owner else {
            return Ok(Outcome::Unchanged);
        };
        let canceled = locked(&self.sessions).stop_role(Role::Stream, Some(&owner));
        drop(canceled);
        self.with_session(|machine, facts, now| machine.disconnected(facts, now));
        Ok(Outcome::Done)
    }
    /// End session: stop the owner's streams and release the owner's kept
    /// display and, when no other stream uses it, the audio route. The game
    /// keeps running, and so do the streams of other devices (`/cancel`
    /// stops them all, as stock Moonlight always has). Busy while a launch
    /// runs.
    pub fn end_session(&self, caller: Option<&str>) -> Result<Outcome, Refusal> {
        let _transition = self.transition()?;
        let Some((teardown, owner)) = self.begin_teardown(None, |machine, _| {
            owned_by(machine, caller)?;
            machine.plan_end()
        })?
        else {
            return Ok(Outcome::Unchanged);
        };
        self.moves.end_back_window();
        let canceled = locked(&self.sessions).stop_role(Role::Stream, Some(&owner));
        drop(canceled);
        // Releasing a display restores Windows: never under a lock.
        let display = locked(&self.app_display).remove(&owner);
        drop(display);
        self.wait_for_streams(Some(&owner));
        // The route is shared by the streams of the game: a device that
        // still streams keeps it.
        let audio = {
            let mut audio = locked(&self.app_audio);
            if audio
                .as_ref()
                .is_some_and(|route| std::sync::Arc::strong_count(route) == 1)
            {
                audio.take()
            } else {
                None
            }
        };
        drop(audio);
        drop(teardown);
        Ok(Outcome::Done)
    }
    /// Close game: End session, and the game too, as `/cancel` does. With no
    /// session it closes a game End session left running. `caller` owns the
    /// teardown of a game nobody owns.
    pub fn close_game(&self, caller: &str) -> Result<Outcome, Refusal> {
        let _transition = self.transition()?;
        // The game is on its way to the device that pressed Continue here.
        self.settle_move();
        if self.claimed_by_other(caller) {
            return Err(Refusal::Busy);
        }
        let Some((teardown, _)) = self.begin_teardown(Some(caller), |machine, facts| {
            owned_by(machine, Some(caller))?;
            machine.plan_close(facts.game_running)
        })?
        else {
            return Ok(Outcome::Unchanged);
        };
        let canceled = locked(&self.sessions).stop_host_streams();
        drop(canceled);
        // Waits for the app to exit; the nested teardown joins this one.
        self.stop_app(crate::state::AppStop::CloseGame(caller));
        self.wait_for_streams(None);
        drop(teardown);
        Ok(Outcome::Done)
    }

    /// The launch lock, or `Busy` while a launch holds it: an action must not
    /// race a launch of the same device, which a Disconnect or Resume would
    /// otherwise cancel.
    pub(crate) fn transition(&self) -> Result<MutexGuard<'_, ()>, Refusal> {
        match self.launch_transition.try_lock() {
            Ok(guard) => Ok(guard),
            Err(TryLockError::Poisoned(poisoned)) => Ok(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => Err(Refusal::Busy),
        }
    }
    /// Names the launch that holds `launch_transition` (`device` asked for it) until the
    /// returned guard drops, so Quit, End session, Close game and the device's next launch can
    /// stop it (`stop_launch`). The caller holds `launch_transition`.
    pub fn launch_started(&self, device: &str) -> LaunchStarted<'_> {
        let cancel = butterpollo_win_io::process::CommandCancellation::new()
            .map(std::sync::Arc::new)
            .map_err(|error| tracing::warn!(%error, "this launch cannot be stopped early"))
            .ok();
        *locked(&self.launch_cancel) = cancel.clone().map(|cancel| (device.to_owned(), cancel));
        // A launch that waited for the lock, or arrived, while the host was stopping: it is
        // named first, so the stop's own pass or this one stops it, and it starts no game.
        if self.stop.load(std::sync::atomic::Ordering::Acquire) {
            self.stop_launch_for_shutdown();
        }
        LaunchStarted { host: self, cancel }
    }
    /// What ends the running launch's preparation commands; none outside a launch.
    pub fn launch_cancellation(
        &self,
    ) -> Option<std::sync::Arc<butterpollo_win_io::process::CommandCancellation>> {
        locked(&self.launch_cancel)
            .as_ref()
            .map(|(_, cancel)| cancel.clone())
    }
    /// Whether the running launch was stopped: it must not go on to start or keep the game.
    pub fn launch_stopped(&self) -> bool {
        self.launch_cancellation()
            .is_some_and(|cancel| cancel.requested())
    }
    /// The host stops: the launch in progress, whoever's, is told to stop as `stop_launch` does,
    /// without waiting for it, so it never starts its game after the host closed the running app.
    /// A launch that takes the lock later is stopped as it starts (`launch_started`).
    pub fn stop_launch_for_shutdown(&self) {
        if let Some(cancel) = self.launch_cancellation()
            && let Err(error) = cancel.cancel()
        {
            tracing::warn!(%error, "the launch in progress could not be stopped at shutdown");
        }
    }
    /// Stops the launch in progress when `device_may(its device)` allows it: its running
    /// preparation command is ended at once, the undo commands of those that finished still
    /// run, and the launch fails before it starts the game. Then waits, holding no lock, until
    /// the launch has let go of `launch_transition`. False, after at most a short look, when
    /// no such launch runs: the caller goes on as it always did.
    pub(crate) fn stop_launch(&self, device_may: impl Fn(&str) -> bool) -> bool {
        let started = std::time::Instant::now();
        let mut stopped = false;
        loop {
            if !matches!(
                self.launch_transition.try_lock(),
                Err(TryLockError::WouldBlock)
            ) {
                return stopped;
            }
            if !stopped
                && let Some((device, cancel)) = locked(&self.launch_cancel).as_ref()
                && device_may(device.as_str())
            {
                if let Err(error) = cancel.cancel() {
                    tracing::warn!(%error, "the launch's preparation could not be stopped");
                }
                tracing::info!(device, "a launch in progress is stopped");
                stopped = true;
            }
            // A launch names itself right after it takes the lock: holding it without a name
            // for longer is something else, which the caller waits for as before.
            let waited = started.elapsed();
            if (!stopped && waited > LAUNCH_NAME_WAIT) || waited > LAUNCH_STOP_WAIT {
                return stopped;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    /// Wait for the streams being stopped (the owner's, or all) to release
    /// their resources.
    fn wait_for_streams(&self, owner: Option<&str>) {
        let ids: Vec<_> = {
            let sessions = locked(&self.sessions);
            sessions
                .active
                .values()
                .filter(|s| s.launch.role == Role::Stream)
                .filter(|s| owner.is_none_or(|owner| s.launch.client.uuid == owner))
                .map(|s| s.launch.id.clone())
                .chain(sessions.teardown.keys().cloned())
                .collect()
        };
        if !crate::nvhttp::wait_for_teardown(&self.sessions, &ids, teardown_wait()) {
            tracing::warn!("streams are still stopping; the session is reported idle anyway");
        }
    }
    /// Plan an action and, when it runs, enter `stopping` in one step.
    /// `None` means there was nothing to do. Returns the session's owner too.
    fn begin_teardown(
        &self,
        caller: Option<&str>,
        plan: impl FnOnce(&Machine, &Facts) -> Result<Plan, Refusal>,
    ) -> Result<Option<(Teardown<'_>, String)>, Refusal> {
        let begun = self.with_session(|machine, facts, now| {
            if plan(machine, facts)? == Plan::Skip {
                return Ok(None);
            }
            let before = machine.owner().map(str::to_owned);
            if !enter_stopping(machine, facts, caller, now) {
                return Ok(None);
            }
            let owner = before
                .or_else(|| machine.owner().map(str::to_owned))
                .unwrap_or_default();
            Ok(Some((
                Teardown {
                    host: self,
                    entered: true,
                },
                owner,
            )))
        });
        if let Ok(Some(_)) = &begun {
            crate::quick_suspend::resume_for(self, "the session ends");
        }
        begun
    }

    /// Mark a teardown the host starts on its own: stock `/cancel`, the
    /// tray, the grace period running out. The state is `stopping` until the
    /// guard drops.
    pub fn session_teardown(&self, scope: Scope<'_>) -> Teardown<'_> {
        let entered = self.with_session(|machine, facts, now| {
            let wanted = match scope {
                Scope::Session => machine.state() != State::Idle,
                Scope::Game => machine.state() != State::Idle || facts.game_running,
                Scope::Displays(owners) => {
                    machine.state() == State::Suspended
                        && machine
                            .owner()
                            .is_some_and(|owner| owners.iter().any(|expired| expired == owner))
                }
            };
            wanted && enter_stopping(machine, facts, None, now)
        });
        if entered {
            crate::quick_suspend::resume_for(self, "the session ends");
        }
        Teardown {
            host: self,
            entered,
        }
    }

    /// A launch or resume of a stream starts. The guard moves the session
    /// back to where it was if the launch fails.
    pub fn session_begin(&self, owner: &str, app: Option<&App>) -> LaunchSession<'_> {
        // Never leave a host pairing PIN prompt up over a starting stream.
        crate::state::dismiss_pairing_popup(None);
        self.with_session(|machine, facts, now| {
            let app = app
                .map(|app| session_app(std::slice::from_ref(app), app.id(), &app.name))
                .or_else(|| facts.game.as_ref().map(|(app, _)| app.clone()));
            machine.begin(owner, app, now);
        });
        LaunchSession {
            host: self,
            ok: false,
        }
    }

    /// At startup, after the previous host's displays and audio were
    /// restored: a journal that survived means that host stopped mid-session.
    /// The machine starts idle, so nothing else has to be undone; the journal
    /// is deleted and reported. Safe to repeat.
    pub fn recover_session(&self) -> Option<Journal> {
        let mut control = locked(&self.session);
        let bytes = match std::fs::read(&control.journal) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                tracing::warn!(%error, "the session journal could not be read");
                return None;
            }
        };
        if let Err(error) = std::fs::remove_file(&control.journal) {
            // The writer deletes it with its next update, retrying until it works.
            tracing::warn!(%error, "the session journal could not be deleted; it will be tried again");
            control.sent = None;
        }
        let Some(journal) = Journal::parse(&bytes) else {
            tracing::warn!("a damaged session journal was deleted");
            return None;
        };
        let game = journal
            .app
            .as_ref()
            .map_or_else(String::new, |app| format!(" of {}", app.title));
        // The Sessions page shows the stream the crash cut short; it has no
        // statistics, only what the journal kept.
        self.record_interrupted_session(&journal);
        self.warnings.event(
            "session_interrupted",
            format!(
                "The host stopped during a session{game} ({:?}). The session was cleared; a game it started may still be running.",
                journal.state
            ),
            Duration::from_secs(3600),
        );
        Some(journal)
    }
    /// A clean shutdown: no session survives, and no journal.
    pub fn session_shutdown(&self) {
        crate::quick_suspend::resume_for(self, "the host shuts down");
        self.with_session(|machine, _, now| machine.reset(now));
        self.session_flush();
        // The last stream's entry, written on the saver thread.
        self.session_history.flush();
    }
    /// Wait until the journal writer has applied everything it was told, up
    /// to five seconds. For a clean shutdown and for tests.
    pub fn session_flush(&self) {
        let queue = locked(&self.session).queue.clone();
        if let Some(queue) = queue {
            queue.flush(Duration::from_secs(5));
        }
    }
}

fn enter_stopping(machine: &mut Machine, facts: &Facts, caller: Option<&str>, now: u64) -> bool {
    // A stopping session always has an owner, also a game nobody owns.
    let owner = facts
        .game
        .as_ref()
        .map(|(_, owner)| owner.as_str())
        .filter(|owner| !owner.is_empty())
        .or(caller)
        .unwrap_or("host");
    machine.stopping(
        Some(owner),
        facts.game.as_ref().map(|(app, _)| app.clone()),
        now,
    )
}

/// A teardown in progress. Dropping it finishes: the session settles to idle,
/// or to what still runs.
pub struct Teardown<'a> {
    host: &'a Host,
    entered: bool,
}
impl Drop for Teardown<'_> {
    fn drop(&mut self) {
        if self.entered {
            self.host
                .with_session(|machine, facts, now| machine.stopped(facts, now));
        }
    }
}

/// A launch in progress. `succeed` before it drops, or the launch counts as
/// failed.
pub struct LaunchSession<'a> {
    host: &'a Host,
    ok: bool,
}
impl LaunchSession<'_> {
    /// The app's own commands start.
    pub fn app_starting(&self) {
        self.host
            .with_session(|machine, _, now| machine.app_starting(now));
    }
    pub fn succeed(&mut self) {
        self.ok = true;
    }
}
/// The running launch named by `Host::launch_started`, until it drops.
pub struct LaunchStarted<'a> {
    host: &'a Host,
    cancel: Option<std::sync::Arc<butterpollo_win_io::process::CommandCancellation>>,
}
impl Drop for LaunchStarted<'_> {
    fn drop(&mut self) {
        let mut slot = locked(&self.host.launch_cancel);
        let ours = match (slot.as_ref(), self.cancel.as_ref()) {
            (Some((_, named)), Some(cancel)) => std::sync::Arc::ptr_eq(named, cancel),
            _ => false,
        };
        if ours {
            *slot = None;
        }
    }
}
impl Drop for LaunchSession<'_> {
    fn drop(&mut self) {
        let ok = self.ok;
        self.host
            .with_session(|machine, facts, now| machine.launched(ok, facts, now));
    }
}

#[cfg(test)]
mod tests;
