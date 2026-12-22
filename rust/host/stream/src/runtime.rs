//! Host housekeeping and user actions, independent of listener setup.
use crate::{
    maintenance,
    state::{AppStop, Shared},
};
use butterpollo_session::session::Role;
use butterpollo_win_io::{process::StopSignal, tray::Action};
use rubylight_native_api::session::State;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::Receiver,
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;

/// Whether a client streams the running app.
fn streaming(h: &Shared) -> bool {
    h.sessions
        .lock()
        .unwrap()
        .active
        .values()
        .any(|session| session.launch.role == Role::Stream && !session.stopping())
}
/// Whether a monitor or input-only session is live: it holds no app, so
/// the tray icon stays Ready, but the tooltip says a session is there.
fn monitor_or_input(h: &Shared) -> bool {
    h.sessions
        .lock()
        .unwrap()
        .active
        .values()
        .any(|session| session.launch.role != Role::Stream && !session.stopping())
}
fn application_finished(h: &Shared) -> Option<AppStop<'static>> {
    application_finished_with(
        h,
        butterpollo_win_io::process::processes,
        butterpollo_win_io::process::image_path,
    )
}
/// The process list a Steam game is looked for in, and the program paths of
/// its new processes, are read with `current_app` released (the stream and
/// input threads look at the app every second) and applied only to the app
/// they were read for.
fn application_finished_with(
    h: &Shared,
    processes: impl FnOnce() -> anyhow::Result<Vec<butterpollo_session::steam::Process>>,
    image_path: impl Fn(u32) -> Option<String>,
) -> Option<AppStop<'static>> {
    // Between a press of Continue here and its stream a device is on its way to the game, and
    // after a failed press the device it was taken from may still come back. A Quick-Suspended
    // game also stays alive across disconnects until resumed, closed, or its grace runs out.
    let streaming = streaming(h);
    // Asked even with a stream: that one closes the window of the device that came back.
    let awaited = h.game_awaited(streaming);
    let connected = streaming || awaited || h.quick_suspend.suspended();
    let (scan_for, watch_target, adopted_target) = {
        let mut current = h.current_app.lock().unwrap();
        let app = current.as_mut()?;
        if app.connection_state(connected) {
            return Some(AppStop::Paused);
        }
        (
            app.wants_processes().then(|| app.generation.clone()),
            app.precheck_watch_game(),
            app.precheck_adopted(),
        )
    };
    let scan = match scan_for
        .as_deref()
        .map(|generation| (generation, processes()))
    {
        Some((generation, Err(error))) => {
            tracing::warn!(%error, "application exit check failed");
            // A failed read waits its second like a look, not retried every tick.
            if let Some(app) = h
                .current_app
                .lock()
                .unwrap()
                .as_mut()
                .filter(|app| app.generation == generation)
            {
                app.scan_failed();
            }
            return None;
        }
        Some((generation, Ok(processes))) => {
            let unlooked = h
                .current_app
                .lock()
                .unwrap()
                .as_ref()
                .filter(|app| app.generation == generation)
                .map(|app| app.unlooked(&processes))
                .unwrap_or_default();
            let paths = unlooked
                .into_iter()
                .map(|pid| (pid, image_path(pid)))
                .collect();
            Some(crate::process::ProcessScan { processes, paths })
        }
        None => None,
    };
    let mut prechecked_watch = watch_target.map(|(generation, pids, mut processes)| {
        processes.extend(crate::process::RunningApp::collect_watched_pids(
            &pids,
            &image_path,
        ));
        (generation, processes)
    });
    let prechecked_adopted = adopted_target.map(|(generation, processes)| {
        (
            generation,
            crate::game_settings::verified_running(&processes),
        )
    });
    h.current_app
        .lock()
        .unwrap()
        .as_mut()
        .is_some_and(|app| {
            // An app that replaced the one scanned for is looked at with its own list next time.
            let scan = scan
                .as_ref()
                .filter(|_| scan_for.as_deref() == Some(app.generation.as_str()));
            let watched = prechecked_watch.take().and_then(|(generation, processes)| {
                (generation == app.generation).then_some(processes)
            });
            let adopted_running = prechecked_adopted
                .as_ref()
                .filter(|(generation, _)| generation == &app.generation)
                .map(|(_, running)| *running);
            match app.exited_prechecked(scan, watched, adopted_running) {
                Ok(finished) => finished,
                Err(error) => {
                    tracing::warn!(%error, "application exit check failed");
                    false
                }
            }
        })
        .then_some(AppStop::Exited)
}
/// Start an app that was launched before anyone signed in, keeping its
/// session identity. It replaces the placeholder only if that still runs.
fn start_deferred(h: &Shared) {
    let pending = h.current_app.lock().unwrap().as_mut().and_then(|app| {
        app.take_ready_deferred()
            .map(|(app_config, args)| (app_config, args, app.generation.clone(), app.owner.clone()))
    });
    let Some((app, args, generation, owner)) = pending else {
        return;
    };
    let h = h.clone();
    tokio::task::spawn_blocking(move || {
        let _transition = h.launch_transition.lock().unwrap();
        if !h
            .current_app
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|app| app.generation == generation)
        {
            return;
        }
        tracing::info!(app = %app.name, "user signed in; starting the deferred application");
        // As for the console and a device, a launch that a host stop reaches
        // while it prepares is cancelled and its undo commands run.
        let _started = h.launch_started(&owner);
        match crate::process::launch(&h, &app, &args) {
            Ok(started)
                if h.launch_stopped() || h.stop.load(std::sync::atomic::Ordering::Acquire) =>
            {
                // The game this launch started is closed again, and nothing of
                // it is kept; the placeholder the deferred app left goes too.
                drop(started);
                let canceled = h.sessions.lock().unwrap().stop_host_streams();
                drop(canceled);
                h.stop_app(AppStop::LaunchFailed);
            }
            Ok(mut started) => {
                let mut current = h.current_app.lock().unwrap();
                if let Some(placeholder) = current
                    .as_mut()
                    .filter(|placeholder| placeholder.generation == generation)
                {
                    started.take_place_of(placeholder, owner);
                    let event = started.started_event();
                    *current = Some(started);
                    drop(current);
                    h.app_started_webhook(event);
                }
            }
            Err(error) => {
                tracing::warn!(%error, app = %app.name, "deferred application failed to start");
                let canceled = h.sessions.lock().unwrap().stop_host_streams();
                drop(canceled);
                h.stop_app(AppStop::LaunchFailed);
            }
        }
    });
}
fn user_action(h: &Shared, action: Action, web_port: u16) {
    match action {
        Action::Open => {
            if let Err(error) = butterpollo_win_io::tray::open_web(web_port) {
                tracing::warn!(%error, "could not open the administration console");
            }
        }
        Action::EnterPin | Action::PairDevice | Action::RestoreSettings => {
            let page = match action {
                Action::EnterPin => butterpollo_win_io::tray::PAGE_ENTER_PIN,
                Action::RestoreSettings => butterpollo_win_io::tray::PAGE_BACKUP,
                _ => butterpollo_win_io::tray::PAGE_PAIR_QR,
            };
            if let Err(error) = butterpollo_win_io::tray::open_web_page(web_port, page) {
                tracing::warn!(%error, page, "could not open the administration console");
            }
        }
        Action::DisconnectWork => crate::workstation::local::disconnect(h),
        Action::StopSessions => {
            let h = h.clone();
            tokio::task::spawn_blocking(move || {
                h.stop_launch(|_| true);
                let _transition = h.launch_transition.lock().unwrap();
                release_displays(&h);
            });
        }
        Action::QuitApp => {
            tracing::info!("quitting the running app from the tray");
            let h = h.clone();
            // Stopping the app waits for it to exit.
            tokio::task::spawn_blocking(move || {
                h.stop_launch(|_| true);
                let _transition = h.launch_transition.lock().unwrap();
                // While the stream a move waited for still runs: see `Host::stop_app`.
                h.settle_move();
                let canceled = h.sessions.lock().unwrap().stop_host_streams();
                drop(canceled);
                h.stop_app(AppStop::Tray);
            });
        }
        Action::SetBitrateKbps(kbps) => {
            if let Some(live) = apply_tray_bitrate(h, TrayBitrateChange::Set(kbps)) {
                butterpollo_win_io::tray::set_live_bitrate(Some(live));
            }
        }
        Action::AdjustBitrateKbps(delta) => {
            if let Some(live) = apply_tray_bitrate(h, TrayBitrateChange::Delta(delta)) {
                butterpollo_win_io::tray::set_live_bitrate(Some(live));
            }
        }
        Action::CheckUpdates => maintenance::trigger_update(h, true),
        Action::BackupSettings => {
            let h = h.clone();
            tokio::task::spawn_blocking(move || {
                match crate::settings_backup::export_from_tray(&h) {
                    Ok(path) => {
                        tracing::info!(path = %path.display(), "settings backed up from the tray");
                    }
                    Err(error) => {
                        tracing::warn!(error = %format!("{error:#}"), "the tray settings backup failed");
                        butterpollo_win_io::tray::notify(
                            "Settings not backed up",
                            &format!("{error:#}"),
                        );
                    }
                }
            });
        }
        Action::Restart => {
            tracing::info!("host restart requested from the tray");
            h.request_stop("tray_restart", true);
        }
        Action::Quit => {
            tracing::info!("host shutdown requested from the tray");
            h.request_stop("tray_quit", false);
        }
    }
}
/// Change requested from the system tray's live bitrate submenu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayBitrateChange {
    Set(u32),
    Delta(i32),
}

/// Read the active stream's live bitrate and codec cap for the tray menu (`None` when idle).
fn active_tray_bitrate(h: &Shared) -> Option<butterpollo_win_io::tray::status::LiveBitrate> {
    let sessions = h.sessions.lock().unwrap();
    let session = sessions
        .active
        .values()
        .find(|s| s.launch.role == Role::Stream && !s.stopping())?;
    let current_kbps = session.bitrate.load(Ordering::Acquire);
    let codec = session.config.codec;
    drop(sessions);
    let cfg = h.config.read().unwrap();
    let ceiling_kbps =
        butterpollo_media_policy::stream_policy::runtime_bitrate_kbps_for(&cfg, codec, u32::MAX);
    Some(butterpollo_win_io::tray::status::LiveBitrate {
        current_kbps,
        ceiling_kbps,
    })
}

/// Apply a tray live bitrate change to every active primary stream session via the
/// existing live bitrate control path, returning the updated tray snapshot.
fn apply_tray_bitrate(
    h: &Shared,
    change: TrayBitrateChange,
) -> Option<butterpollo_win_io::tray::status::LiveBitrate> {
    let cfg = h.config.read().unwrap().clone();
    let sessions = h.sessions.lock().unwrap();
    let mut updated = None;
    for s in sessions
        .active
        .values()
        .filter(|s| s.launch.role == Role::Stream && !s.stopping())
    {
        let ceiling_kbps = butterpollo_media_policy::stream_policy::runtime_bitrate_kbps_for(
            &cfg,
            s.config.codec,
            u32::MAX,
        );
        let current_kbps = s.bitrate.load(Ordering::Acquire);
        let requested = match change {
            TrayBitrateChange::Set(kbps) => {
                butterpollo_win_io::tray::status::clamp_bitrate_kbps(kbps, ceiling_kbps)
            }
            TrayBitrateChange::Delta(delta) => {
                butterpollo_win_io::tray::status::adjust_bitrate_kbps(
                    current_kbps,
                    delta,
                    ceiling_kbps,
                )
            }
        };
        let applied = butterpollo_media_policy::stream_policy::runtime_bitrate_kbps_for(
            &cfg,
            s.config.codec,
            requested,
        );
        crate::nvhttp::set_client_bitrate(s, requested, applied);
        tracing::info!(
            client = %s.launch.client.name,
            from_kbps = current_kbps,
            to_kbps = applied,
            "live stream bitrate adjusted from system tray"
        );
        updated.get_or_insert(butterpollo_win_io::tray::status::LiveBitrate {
            current_kbps: applied,
            ceiling_kbps,
        });
    }
    updated
}

/// Keep routine app status in the tray instead of covering the captured
/// desktop with launch, pause and resume notifications.
fn show_app(h: &Shared, tray: &mut butterpollo_session::tray::Tracker) {
    let app = h
        .current_app
        .lock()
        .unwrap()
        .as_ref()
        .map(|app| app.name.clone());
    let is_streaming = streaming(h);
    // Keep the tray's live bitrate snapshot current while streaming; clear when idle.
    let live_bitrate = if is_streaming {
        active_tray_bitrate(h)
    } else {
        None
    };
    butterpollo_win_io::tray::set_live_bitrate(live_bitrate);
    let extra = monitor_or_input(h);
    let current = butterpollo_session::tray::Status {
        app,
        streaming: is_streaming,
        active: is_streaming || extra,
    };
    let Some(_) = tray.update(current) else {
        return;
    };
    // A monitor/input session surfaces in the tooltip only: the tracker's
    // streaming flag (and its pause notices) still means a Stream role.
    let summary = match (tray.summary(), extra) {
        (Some(summary), true) => Some(format!("{summary} (+ monitor/input)")),
        (Some(summary), false) => Some(summary),
        (None, true) => Some("Monitor or input session".to_owned()),
        (None, false) => None,
    };
    butterpollo_win_io::tray::show_app(tray.icon(), tray.app(), summary.as_deref());
}
/// End every stream and remote monitor and release the displays they held,
/// which removes the virtual displays and restores the layout.
pub fn release_displays(h: &Shared) {
    h.privacy_curtain.emergency_dismiss(&h.directory);
    let teardown = h.session_teardown(crate::session_control::Scope::Session);
    let canceled = h.sessions.lock().unwrap().request_stop(None);
    drop(canceled);
    crate::remote_display::disconnect(h, None);
    crate::state::drop_displays_then_audio(
        || std::mem::take(&mut *h.app_display.lock().unwrap()),
        || h.app_audio.lock().unwrap().take(),
    );
    drop(teardown);
}
/// The registered restore hotkey, following the setting.
#[derive(Default)]
struct RestoreHotkey {
    wanted: Option<(u32, u32)>,
    registered: Option<butterpollo_win_io::hotkey::Hotkey>,
    presses: Option<std::sync::mpsc::Receiver<()>>,
    /// The settings revision the hotkey was last read at: `None` before the
    /// first read. A save wakes the loop, so the revision says whether to
    /// read again, rather than a poll every couple of seconds.
    checked: Option<u64>,
}
impl RestoreHotkey {
    fn poll(&mut self, h: &Shared) {
        if self
            .presses
            .as_ref()
            .is_some_and(|presses| presses.try_iter().count() > 0)
        {
            tracing::info!("restore hotkey pressed; ending streams and restoring the displays");
            let h = h.clone();
            // Restoring the layout waits on Windows; cancel and wait for any
            // in-flight launch first so it cannot re-apply the virtual display.
            tokio::task::spawn_blocking(move || {
                h.stop_launch(|_| true);
                let _guard = h.launch_transition.lock().unwrap();
                release_displays(&h);
            });
        }
        let revision = h.config_version.load(Ordering::Acquire);
        if self.checked == Some(revision) {
            return;
        }
        self.checked = Some(revision);
        let wanted = butterpollo_input_policy::hotkey::restore_hotkey(&h.config.read().unwrap());
        if wanted == self.wanted {
            return;
        }
        self.wanted = wanted;
        self.registered = None;
        self.presses = None;
        let Some((key, modifiers)) = wanted else {
            return;
        };
        let (pressed, presses) = std::sync::mpsc::channel();
        // A press wakes an idle loop.
        let wake = h.maintain_wake().clone();
        match butterpollo_win_io::hotkey::Hotkey::register(key, modifiers, move || {
            let _ = pressed.send(());
            wake.notify_one();
        }) {
            Ok(hotkey) => {
                tracing::debug!(key, modifiers, "registered the display restore hotkey");
                self.registered = Some(hotkey);
                self.presses = Some(presses);
            }
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), key, modifiers, "the display restore hotkey could not be registered");
            }
        }
    }
}
/// Follow the session between launches and teardowns, off the async thread:
/// it takes the session lock, which an action holds while it waits for the
/// host's other locks. A tick still in flight is not joined by another, so a
/// slow disk or lock cannot pile up blocking tasks.
fn spawn_session_tick(h: &Shared, ticking: &Arc<AtomicBool>) -> bool {
    let h = h.clone();
    spawn_exclusive(ticking, move || h.session_tick())
}
/// The Steam, Playnite and launcher sync checks, one at a time: an older discovery reconciling last
/// would remove an app a newer one just added, and a hung drive must not park a thread per tick.
fn spawn_library_tick(h: &Shared, running: &Arc<AtomicBool>) -> bool {
    let h = h.clone();
    spawn_exclusive(running, move || {
        // Where Steam is takes registry reads and the signed-in user's environment: both checks
        // ask, so the answer is looked up once per tick, and only when one of them needs it.
        let steam = crate::steam::Roots::new(butterpollo_win_io::steam::roots);
        crate::steam::watch(&h, &steam);
        crate::playnite::watch(&h);
        crate::library::watch(&h, &steam);
    })
}
/// How long a library tick may run before it is told: while one hangs the Steam, Playnite and
/// launcher checks all wait for it.
const LIBRARY_TICK_TOO_LONG: Duration = Duration::from_secs(5 * 60);
/// The loop's tick while the host has work: it follows sessions, the running app, kept displays
/// and a queued update this often.
const BUSY_TICK: Duration = Duration::from_millis(100);
/// How long an idle loop sleeps when no timer names a moment: any real rest
/// runs to the earliest of its jobs' deadlines, however far that is.
const IDLE_TICK: Duration = Duration::from_secs(1);
/// Whether nothing the loop follows every [`BUSY_TICK`] goes on: no launch, stream, teardown or
/// remote monitor, no app, app audio or kept display, a session machine that rests idle, and no
/// update queued. Then only the loop's timers and `Host::wake_maintenance` have work for it. A
/// session machine still settling, or locked by an action, is followed every tick as before.
fn idle(h: &Shared) -> bool {
    !h.sessions.lock().unwrap().owns_capture()
        && h.current_app.lock().unwrap().is_none()
        && h.app_audio.lock().unwrap().is_none()
        && h.app_display.lock().unwrap().is_empty()
        && h.monitors.lock().unwrap().is_empty()
        && !h.curtain.up()
        && !matches!(
            h.updates.lock().unwrap()["phase"].as_str(),
            Some("waiting" | "downloading" | "ready" | "installing")
        )
        && h.try_session_state() == Some(State::Idle)
}
/// When an idle loop runs next, unless woken: at its earliest timer, however
/// far, and no sooner than [`BUSY_TICK`] from `now`; [`IDLE_TICK`] only when
/// no timer names a moment.
fn idle_until(now: Instant, timers: impl IntoIterator<Item = Instant>) -> Instant {
    timers
        .into_iter()
        .min()
        .unwrap_or(now + IDLE_TICK)
        .max(now + BUSY_TICK)
}
/// Hands each tray action on, and wakes the idle loop for it, from a thread that ends with the
/// tray.
fn forward_actions(
    actions: Receiver<Action>,
    wake: Arc<Notify>,
    host: &Shared,
) -> Receiver<Action> {
    let weak = Arc::downgrade(host);
    let (forward, forwarded) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for action in actions {
            if matches!(action, Action::DisconnectWork) {
                let Some(host) = weak.upgrade() else { return };
                crate::workstation::local::disconnect(&host);
                continue;
            }
            if forward.send(action).is_err() {
                return;
            }
            wake.notify_one();
        }
    });
    forwarded
}
/// Wakes the idle loop when the service asks the host to stop. The thread waits as long as the
/// host runs.
fn wake_on_stop(stop_signal: &Arc<StopSignal>, wake: Arc<Notify>) {
    if !stop_signal.supervised() {
        return;
    }
    let stop_signal = stop_signal.clone();
    std::thread::spawn(move || {
        stop_signal.wait();
        wake.notify_one();
    });
}
/// Wakes the idle loop when the PC resumes from sleep, so a release check that fell due by the
/// wall clock meanwhile runs within about a second, as the one-second poll did. The loop's
/// sleeps run on the monotonic clock, which may not count the time the PC slept; Windows's
/// resume notification does not depend on it. The registration ends when the returned guard
/// drops.
fn wake_on_resume(wake: Arc<Notify>) -> Option<butterpollo_win_io::power::ResumeWatch> {
    match butterpollo_win_io::power::on_resume(move || wake.notify_one()) {
        Ok(watch) => Some(watch),
        Err(error) => {
            tracing::warn!("resume from sleep is not watched: {error:#}");
            None
        }
    }
}
/// Since when a library tick has been in flight, for one warning about a hung one.
#[derive(Default)]
struct LibraryTickWatch {
    since: Option<Instant>,
    told: bool,
}
impl LibraryTickWatch {
    /// Notes whether a tick just started; how long it has run, once, when that is too long.
    fn note(&mut self, started: bool, now: Instant) -> Option<Duration> {
        if started {
            self.since = Some(now);
            self.told = false;
            return None;
        }
        let running = now.duration_since(self.since?);
        if running < LIBRARY_TICK_TOO_LONG || self.told {
            return None;
        }
        self.told = true;
        Some(running)
    }
}
/// Run `work` on the blocking pool unless the previous run behind `running`
/// has not finished. Returns whether it started.
fn spawn_exclusive(running: &Arc<AtomicBool>, work: impl FnOnce() + Send + 'static) -> bool {
    if running.swap(true, Ordering::AcqRel) {
        return false;
    }
    /// Clears the flag also when `work` panics.
    struct Done(Arc<AtomicBool>);
    impl Drop for Done {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let done = Done(running.clone());
    tokio::task::spawn_blocking(move || {
        let _done = done;
        work();
    });
    true
}
pub async fn maintain(
    h: Shared,
    stop_signal: StopSignal,
    actions: Option<Receiver<Action>>,
    web_port: u16,
) {
    {
        // Installing Steam Streaming Speakers and waiting for their endpoint took seconds in the
        // first launch's audio route. This runs off the launch path: it holds no route lock, a
        // launch that starts meanwhile never waits for it, and a route's snapshot keeps the user's
        // defaults while the install runs.
        let config = h.config.read().unwrap().clone();
        let directory = h.directory.clone();
        tokio::task::spawn_blocking(move || {
            butterpollo_win_io::audio_route::warm_steam_speakers(&config, &directory);
        });
    }
    {
        let h = h.clone();
        tokio::spawn(async move {
            crate::lossless::recover_on_startup_task(h).await;
        });
    }
    let mut update_at = Some(Instant::now());
    // The settings revision the release check last read: a save can change
    // the interval, and it wakes the loop, so the check follows the revision
    // instead of looking every second.
    let mut settings_version = h.config_version.load(Ordering::Acquire);
    let mut steam_at = Instant::now() + Duration::from_secs(5);
    // A launched game's window brought back after a mode switch left it minimised or behind its
    // store client (issue #131), plus launcher prompts and curtain state: run in one exclusive
    // pass sharing a single OS process/window snapshot per tick.
    let mut look_at = Instant::now();
    let looking = Arc::new(AtomicBool::new(false));
    let mut wake_at = Instant::now();
    let waking = Arc::new(AtomicBool::new(false));
    let library_ticking = Arc::new(AtomicBool::new(false));
    let covers_fetching = Arc::new(AtomicBool::new(false));
    let updating = Arc::new(AtomicBool::new(false));
    let mut display_recovery = DisplayRecoveryRetry::default();
    let mut deferred_limiter = DeferredLimiter::default();
    let mut library_tick_watch = LibraryTickWatch::default();
    let mut hotkey = RestoreHotkey::default();
    let mut work_owner = crate::workstation::local::Owner::default();
    let mut tray = butterpollo_session::tray::Tracker::default();
    let mut auto_lock = crate::auto_lock::Watch::default();
    let mut housekeeping: Option<tokio::task::JoinHandle<()>> = None;
    let ticking = Arc::new(AtomicBool::new(false));
    // An idle loop sleeps until its next timer. A launch or stream (`Sessions::with_waker`), an
    // app started from the console, a queued update, a settings save, a quit or restart, a tray
    // action, the restore hotkey and the service's stop wake it sooner.
    let wake = h.maintain_wake().clone();
    let stop_signal = Arc::new(stop_signal);
    wake_on_stop(&stop_signal, wake.clone());
    // Held until this function returns, which removes the registration
    let _resume_watch = wake_on_resume(wake.clone());
    // Event-driven retry for audio defaults whose previous endpoint (e.g. an HDMI TV)
    // was powered off at stream end (issue #200). Idle when nothing is pending.
    let _audio_restore_watch =
        butterpollo_win_io::audio_route::PendingRestoreWatch::start(h.directory.clone());
    let actions = actions.map(|actions| forward_actions(actions, wake.clone(), &h));
    while !h.stop.load(Ordering::Acquire) {
        if stop_signal.requested() {
            tracing::info!("service requested host shutdown");
            // The service stops the host when Windows moves the console to another session.
            // Noted before `stop`: the control worker tells the clients as soon as it sees it.
            if let Ok(own) = butterpollo_win_io::process::current_session()
                && own != butterpollo_win_io::process::console_session()
            {
                butterpollo_session::session::note_session_switch();
            }
            h.note_stop_reason("service_stop");
            h.stop.store(true, Ordering::Release);
            break;
        }
        // Whether the host rests: every job below that has nothing to do
        // while it rests is skipped, and the loop then sleeps to the earliest
        // of its deadlines instead of ticking. Each state change (a launch, a
        // stream, an app, a queued update, a save) wakes the loop, so reading
        // this first cannot miss one.
        let resting = idle(&h);
        if !resting {
            let expired = h.sessions.lock().unwrap().expire();
            if !expired.is_empty() {
                tokio::task::spawn_blocking(move || drop(expired));
            }
            if housekeeping.as_ref().is_none_or(|task| task.is_finished())
                && (h.current_app.lock().unwrap().is_some()
                    || h.app_audio.lock().unwrap().is_some()
                    || !h.app_display.lock().unwrap().is_empty())
            {
                let h = h.clone();
                housekeeping = Some(tokio::task::spawn_blocking(move || {
                    let Ok(_transition) = h.launch_transition.try_lock() else {
                        return;
                    };
                    h.reap_paused_display();
                    if let Some(reason) = application_finished(&h) {
                        let canceled = h.sessions.lock().unwrap().stop_host_streams();
                        drop(canceled);
                        h.stop_app(reason);
                    }
                }));
            }
            // The session machine rests when the host does: while the host
            // works, this follows its timed transitions and samples each
            // stream's frame rate. On a resting host it would only rewrite
            // an unchanged journal.
            spawn_session_tick(&h, &ticking);
            start_deferred(&h);
            deferred_limiter.poll(&h, Instant::now());
        }
        hotkey.poll(&h);
        work_owner.poll(&h);
        if Instant::now() >= look_at && !resting {
            look_at = crate::launch_curtain::next_look(&h, crate::launch_focus::EVERY);
            let h = h.clone();
            spawn_exclusive(&looking, move || {
                let mut desktop: crate::launch_focus::DesktopSnapshot = Default::default();
                crate::launcher_watch::watch_with(&h, &mut desktop);
                crate::launch_focus::watch_with(&h, &mut desktop);
                crate::launch_curtain::tick_with(&h, &mut desktop);
            });
        }
        if Instant::now() >= wake_at {
            wake_at = Instant::now() + butterpollo_session::wake::idle::TICK;
            let h = h.clone();
            spawn_exclusive(&waking, move || crate::wake::tick(&h));
        }
        if Instant::now() >= steam_at && !crate::updater::streaming(&h) {
            steam_at = Instant::now() + Duration::from_secs(30);
            // SteamGridDB covers on a thread of their own: a slow answer never holds the library
            // checks. Skip spawning blocking I/O when no SteamGridDB API key is configured.
            if crate::steamgriddb::should_poll(&h) {
                let covers = h.clone();
                spawn_exclusive(&covers_fetching, move || crate::steamgriddb::watch(&covers));
            }
            let started = spawn_library_tick(&h, &library_ticking);
            if let Some(running) = library_tick_watch.note(started, Instant::now()) {
                tracing::warn!(
                    seconds = running.as_secs(),
                    "a library check is still running: Steam, Playnite and launcher changes wait for it"
                );
            }
        }
        // The release check is due by the wall clock, so its own deadline
        // says when the loop looks, not a poll every second; the loop also
        // asks whenever it wakes, so a PC that slept or a shorter interval
        // (a save bumps the revision and wakes) is caught by the next wake.
        // A stream or a check still running defers a due check, and the
        // deadline then says a second, as the poll did.
        if resting
            || update_at.is_some_and(|at| Instant::now() >= at)
            || h.config_version.load(Ordering::Acquire) != settings_version
        {
            settings_version = h.config_version.load(Ordering::Acquire);
            if crate::updater::check_due(&h) {
                maintenance::trigger_update(&h, false);
            }
            update_at = crate::updater::next_deadline(&h);
        }
        // Poll the updater only when an update is in flight or its periodic
        // tidy/report housekeeping is due, never on every 100 ms streaming tick.
        if crate::updater::active(&h) || crate::updater::housekeeping_due() {
            // It hashes the downloaded installer, up to hundreds of megabytes.
            let h = h.clone();
            spawn_exclusive(&updating, move || crate::updater::poll(&h));
        }
        auto_lock.poll(&h);
        let now = Instant::now();
        let recovery_pending = butterpollo_win_display::display_recovery::has_pending();
        display_recovery.drain_result(now);
        if !recovery_pending {
            display_recovery.reset();
        }
        if display_recovery.needs_session_check(now, recovery_pending, resting) {
            let session_ready = tokio::task::spawn_blocking(recovery_session_ready)
                .await
                .unwrap_or(false);
            // Re-check `idle(&h)` after awaiting `recovery_session_ready` and serialize
            // `recover_pending()` behind `launch_transition` so a concurrent launch cannot
            // race with startup display restoration.
            let still_resting = idle(&h);
            display_recovery.poll(
                now,
                recovery_pending,
                still_resting,
                || session_ready,
                |active, result| {
                    let wake = wake.clone();
                    let host = h.clone();
                    spawn_exclusive(&active, move || {
                        let Ok(_transition) = host.launch_transition.try_lock() else {
                            wake.notify_one();
                            return;
                        };
                        if !idle(&host) {
                            wake.notify_one();
                            return;
                        }
                        let outcome = butterpollo_win_display::display_recovery::recover_pending()
                            .map_err(|error| format!("{error:#}"));
                        *result.lock().unwrap() = Some(outcome);
                        wake.notify_one();
                    });
                },
            );
        }
        if actions.is_some() {
            show_app(&h, &mut tray);
            butterpollo_win_io::tray::release_overdue_notices();
        }
        if let Some(actions) = &actions {
            while let Ok(action) = actions.try_recv() {
                user_action(&h, action, web_port);
            }
        }
        if h.stop.load(Ordering::Acquire) {
            break;
        }
        if housekeeping
            .as_ref()
            .is_some_and(|task| !task.is_finished())
            || !resting
        {
            tokio::time::sleep(BUSY_TICK).await;
            continue;
        }
        let notices = actions
            .is_some()
            .then(butterpollo_win_io::tray::notices_due)
            .flatten();
        // Each job's own deadline: the release check, the updater's tidy and
        // report, the library and cover checks, the sleep-after-idle look,
        // and the tray's notices. The loop rests until the earliest of them,
        // or until an event wakes it.
        let timers = [
            update_at,
            Some(crate::updater::housekeeping_at()),
            Some(wake_at),
            Some(steam_at),
            notices,
            auto_lock.due(),
            work_owner.due(),
            display_recovery.due(butterpollo_win_display::display_recovery::has_pending()),
        ];
        let at = idle_until(Instant::now(), timers.into_iter().flatten());
        tokio::select! {
            () = tokio::time::sleep_until(at.into()) => {}
            () = wake.notified() => {}
        }
    }
    h.device_guests.wake_sweeper();
}

fn recovery_session_ready() -> bool {
    !butterpollo_win_io::input::secure_desktop_shown()
        && !(butterpollo_win_io::process::is_system()
            && !butterpollo_win_io::process::user_signed_in())
}

/// Retries incomplete startup display recovery once the host is idle, a user
/// session exists, and Windows is not holding the secure desktop.
#[derive(Default)]
struct DisplayRecoveryRetry {
    waiting_for_session: bool,
    throttle: butterpollo_media_policy::display_policy::HeartbeatThrottle,
    next_at: Option<Instant>,
    active: Arc<AtomicBool>,
    result: Arc<std::sync::Mutex<Option<std::result::Result<bool, String>>>>,
}

impl DisplayRecoveryRetry {
    const MIN_BACKOFF: Duration = Duration::from_secs(2);
    const MAX_BACKOFF: Duration = Duration::from_secs(30);

    fn drain_result(&mut self, now: Instant) {
        let Some(outcome) = self.result.lock().unwrap().take() else {
            return;
        };
        match outcome {
            Ok(true) => {
                let _ = self.throttle.note_ok();
                self.next_at = None;
                tracing::info!(
                    "display settings from the previous interrupted stream were restored"
                );
            }
            Ok(false) => {
                let _ = self.throttle.note_ok();
                self.next_at = None;
            }
            Err(error) => {
                if self.throttle.note_error(&error) {
                    tracing::warn!(
                        error = %error,
                        "display settings from an interrupted stream could not be restored yet; retrying"
                    );
                }
                self.next_at = Some(
                    now + self
                        .throttle
                        .next_tick(Self::MIN_BACKOFF, Self::MAX_BACKOFF),
                );
            }
        }
    }

    fn reset(&mut self) {
        self.waiting_for_session = false;
        self.next_at = None;
    }

    fn needs_session_check(&self, now: Instant, pending: bool, resting: bool) -> bool {
        pending
            && resting
            && !self.active.load(Ordering::Acquire)
            && self.next_at.is_none_or(|at| now >= at)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn poll(
        &mut self,
        now: Instant,
        pending: bool,
        resting: bool,
        session_ready: impl FnOnce() -> bool,
        mut spawn: impl FnMut(
            Arc<AtomicBool>,
            Arc<std::sync::Mutex<Option<std::result::Result<bool, String>>>>,
        ),
    ) {
        self.drain_result(now);
        if !pending {
            self.reset();
            return;
        }
        if !resting || self.active.load(Ordering::Acquire) {
            return;
        }
        if !session_ready() {
            self.waiting_for_session = true;
            // Wake on a bounded backoff instead of leaving next_at None (delays
            // unlock recovery) or expired in the past (busy-spins maintain()).
            self.next_at = Some(now + Self::MIN_BACKOFF);
            return;
        }
        if self.waiting_for_session {
            // Try right away once a user signs in or unlocks the desktop.
            self.waiting_for_session = false;
            self.next_at = Some(now);
        }
        let due = self.next_at.unwrap_or(now);
        if now >= due {
            // Back off immediately until the background attempt reports back.
            self.next_at = Some(now + Self::MIN_BACKOFF);
            spawn(self.active.clone(), self.result.clone());
        }
    }

    fn due(&self, pending: bool) -> Option<Instant> {
        pending.then_some(self.next_at).flatten()
    }
}

/// Polls a deferred pre-sign-in RTSS frame limiter once per second off the async
/// thread and refreshes active stream warnings once it finishes.
#[derive(Default)]
struct DeferredLimiter {
    next_check: Option<Instant>,
    active: Arc<AtomicBool>,
}

impl DeferredLimiter {
    const CHECK_INTERVAL: Duration = Duration::from_secs(1);

    fn poll(&mut self, h: &Shared, now: Instant) {
        self.poll_with(
            now,
            butterpollo_win_io::limiter::pending_sign_in(),
            |active| {
                let h = h.clone();
                spawn_exclusive(active, move || {
                    if butterpollo_win_io::limiter::try_apply_pending_sign_in()
                        == butterpollo_win_io::limiter::SignInApply::Finished
                    {
                        refresh_limiter_warnings(&h);
                    }
                });
            },
        );
    }

    fn poll_with(&mut self, now: Instant, pending: bool, spawn: impl FnOnce(&Arc<AtomicBool>)) {
        if !pending {
            self.next_check = None;
            return;
        }
        if self.active.load(Ordering::Acquire) {
            return;
        }
        if self.next_check.is_some_and(|at| now < at) {
            return;
        }
        self.next_check = Some(now + Self::CHECK_INTERVAL);
        spawn(&self.active);
    }
}

/// Serializes all `"display_limiter"` warning updates across stream setup, deferred
/// sign-in completion, and live retarget completion so an older read of limiter state
/// cannot overwrite a newer refresh. Lock order is strictly this lock -> session,
/// display, or limiter read locks.
pub(crate) fn with_limiter_warning_lock<R>(f: impl FnOnce() -> R) -> R {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap();
    f()
}

pub(crate) fn refresh_limiter_warnings(h: &Shared) {
    refresh_limiter_warnings_with(h, butterpollo_win_io::limiter::current_warning);
}

fn refresh_limiter_warnings_with(
    h: &Shared,
    warning_for: impl Fn(&butterpollo_media_policy::framegen::Policy, bool) -> Option<String>,
) {
    with_limiter_warning_lock(|| {
        let launches: Vec<crate::state::Launch> = {
            let sessions = h.sessions.lock().unwrap();
            sessions
                .active
                .values()
                .filter(|session| {
                    session.launch.role != Role::InputOnly
                        && session.launch.nucleus.is_none()
                        && !session.stopping()
                })
                .map(|session| session.launch.clone())
                .chain(
                    sessions
                        .pending
                        .values()
                        .filter(|launch| launch.role != Role::InputOnly && launch.nucleus.is_none())
                        .cloned(),
                )
                .collect()
        };
        for launch in launches {
            let framegen = launch
                .preparation
                .lock()
                .unwrap()
                .as_ref()
                .map(|prep| prep.prepared().display.framegen())
                .or_else(|| launch.limiter_policy.lock().unwrap().clone())
                .or_else(|| {
                    (launch.role == Role::Stream)
                        .then(|| {
                            h.app_display
                                .lock()
                                .unwrap()
                                .get(&launch.client.uuid)
                                .map(|(lease, _)| lease.framegen())
                        })
                        .flatten()
                });
            let Some(policy) = framegen else {
                continue;
            };
            let explicit = crate::stream::effective_config(h, &launch).is_ok_and(|c| {
                butterpollo_media_policy::framegen::limiter_mode(&c)
                    == butterpollo_media_policy::framegen::LimiterMode::Always
            });
            match warning_for(&policy, explicit) {
                Some(message) => launch.warnings.set("display_limiter", message),
                None => launch.warnings.clear("display_limiter"),
            }
        }
    });
}

#[cfg(test)]
mod tests;
