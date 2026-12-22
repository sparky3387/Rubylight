//! Running application exit polling, game-settings process watching, menu undo, and teardown.

use super::RunningApp;
use super::commands::{MenuRun, directory, expand};
use super::focus::{ExitAction, ProcessScan, SETTINGS_WATCH, exit_action, watches_program};
use anyhow::Result;
use butterpollo_session::state::App;
use butterpollo_win_io::process::Process;
use std::{collections::HashMap, time::Duration};

pub(crate) type WatchGamePrecheck = (
    String,
    Vec<(u32, Option<u64>)>,
    Vec<butterpollo_session::game_settings::Watched>,
);

impl RunningApp {
    pub(crate) fn collect_watched_pids(
        pids: &[(u32, Option<u64>)],
        image_path: &impl Fn(u32) -> Option<String>,
    ) -> Vec<butterpollo_session::game_settings::Watched> {
        pids.iter()
            .filter_map(|&(pid, expected_started)| {
                let started = butterpollo_win_io::process::creation_time(pid);
                if started == 0 || expected_started.is_some_and(|exp| exp != started) {
                    return None;
                }
                let program = image_path(pid)?;
                // Re-check creation time after reading `image_path` to guard against
                // PID reuse between the two queries.
                if butterpollo_win_io::process::creation_time(pid) != started {
                    return None;
                }
                watches_program(&program).then_some(butterpollo_session::game_settings::Watched {
                    pid,
                    started,
                    program,
                })
            })
            .collect()
    }

    fn collect_watch_inputs(
        &self,
    ) -> (
        Vec<(u32, Option<u64>)>,
        Vec<butterpollo_session::game_settings::Watched>,
    ) {
        let mut pids: std::collections::BTreeMap<u32, Option<u64>> = self
            .child
            .as_ref()
            .and_then(|child| child.process_ids().ok())
            .unwrap_or_default()
            .into_iter()
            .map(|pid| (pid, None))
            .collect();
        if let Some(tracker) = &self.steam {
            for (&pid, &started) in &tracker.tracked {
                pids.insert(pid, Some(started));
            }
        }
        for (&pid, &started) in &self.foreign {
            pids.insert(pid, Some(started));
        }
        pids.remove(&std::process::id());
        // A game started through Playnite is no process of this app's: its launch finds
        // them, in the game's folder (issue #82).
        let extra = self
            .playnite
            .as_ref()
            .map(|launch| {
                launch
                    .take_game_processes()
                    .into_iter()
                    .filter(|process| watches_program(&process.program))
                    .collect()
            })
            .unwrap_or_default();
        (pids.into_iter().collect(), extra)
    }

    /// Record the programs of the game as the host sees it (the app's processes, the Steam
    /// game, the game Playnite started, a store game it noticed) for its settings files: they
    /// stay while one of these still runs, also after a host crash. Launchers and store
    /// clients are left out; they stay open after a game.
    pub(super) fn watch_game(&mut self) {
        if self.settings_swap.is_none() {
            return;
        }
        self.settings_watch = std::time::Instant::now();
        let (pids, mut processes) = self.collect_watch_inputs();
        // By id and creation time: a shared helper or the same game started later at the desk
        // is a process of its own, and never holds the files.
        processes.extend(Self::collect_watched_pids(&pids, &|pid| {
            butterpollo_win_io::process::image_path(pid)
        }));
        if let Some(swap) = &mut self.settings_swap {
            swap.watch(processes);
        }
    }

    pub(crate) fn precheck_watch_game(&mut self) -> Option<WatchGamePrecheck> {
        if self.adopted
            || self.settings_swap.is_none()
            || self.settings_watch.elapsed() < SETTINGS_WATCH
        {
            return None;
        }
        self.settings_watch = std::time::Instant::now();
        let (pids, extra) = self.collect_watch_inputs();
        Some((self.generation.clone(), pids, extra))
    }

    pub(crate) fn precheck_adopted(
        &mut self,
    ) -> Option<(String, Vec<butterpollo_session::game_settings::Watched>)> {
        if !self.adopted || self.steam_check.elapsed() < Duration::from_secs(1) {
            return None;
        }
        self.steam_check = std::time::Instant::now();
        Some((self.generation.clone(), self.adopted_watched()))
    }

    fn adopted_watched(&self) -> Vec<butterpollo_session::game_settings::Watched> {
        self.foreign
            .iter()
            .map(
                |(&pid, &started)| butterpollo_session::game_settings::Watched {
                    pid,
                    started,
                    program: String::new(),
                },
            )
            .collect()
    }

    /// Whether a game adopted from an earlier host run still runs. Its recorded processes are
    /// its identity (id and creation time, as for its settings files), so a later process with a
    /// reused id is not taken for it.
    fn adopted_running(&self) -> bool {
        let processes = self.adopted_watched();
        crate::game_settings::verified_running(&processes)
    }
    /// Tell `stopped` once this app's processes have stopped, before its undo
    /// commands run. Used at shutdown to release the game's audio route right
    /// after it closes without waiting for slow undos.
    pub fn notify_when_processes_stop(&mut self, stopped: std::sync::mpsc::Sender<()>) {
        self.processes_stopped = Some(stopped);
    }
    /// Leave externally launched games in [`Self::foreign`] running when [`Self::stop`] runs.
    pub fn leave_foreign_running(&mut self) {
        self.keep_foreign = true;
    }
    pub fn stop(&mut self) {
        // What runs now is what the files wait for, should it outlive the stop below.
        self.watch_game();
        self.state_events.take();
        if let Some(lossless) = self.lossless.take() {
            lossless.stop();
        }
        if let Some(tracker) = self.steam.take() {
            butterpollo_win_io::process::stop_processes(&tracker.tracked, self.exit_timeout);
        }
        let foreign = std::mem::take(&mut self.foreign);
        if !self.keep_foreign && !foreign.is_empty() {
            butterpollo_win_io::process::stop_processes(&foreign, self.exit_timeout);
        }
        if let Some(launch) = self.playnite.take() {
            launch.stop(self.exit_timeout);
        }
        if std::mem::take(&mut self.playnite_fullscreen) {
            crate::playnite::close_fullscreen(self.exit_timeout);
        }
        if self.steam_big_picture.is_active() {
            let steam_running = butterpollo_win_io::steam::is_running();
            match self.steam_big_picture.on_terminal_teardown(steam_running) {
                butterpollo_session::steam_big_picture::Action::Close => {
                    tracing::info!(app = %self.name, "closing stream-scoped Steam Big Picture");
                    if let Err(error) = Process::shell_detached(
                        butterpollo_session::steam_big_picture::CLOSE_URI,
                        directory(&self.working),
                        false,
                        &self.environment,
                    ) {
                        tracing::warn!(%error, app = %self.name, "failed to close Steam Big Picture");
                    }
                }
                butterpollo_session::steam_big_picture::Action::SkipSteamNotRunning => {
                    tracing::info!(
                        app = %self.name,
                        "Steam is no longer running; skipping Steam Big Picture close"
                    );
                }
                _ => {}
            }
            if let Some(dir) = self.steam_big_picture_dir.take()
                && let Err(error) = butterpollo_session::steam_big_picture::Journal::clear(&dir)
            {
                tracing::warn!(%error, "could not clear Steam Big Picture recovery journal");
            }
        }
        if let Some(child) = self.child.take()
            && let Err(error) = child.stop_graceful(self.exit_timeout)
        {
            tracing::warn!(%error, "application could not exit gracefully");
            let _ = child.stop();
        }
        #[cfg(test)]
        if let Some(delay) = self.stop_delay.take() {
            std::thread::sleep(delay);
        }
        if let Some(stopped) = self.processes_stopped.take() {
            let _ = stopped.send(());
        }
        // Menu commands ran after the preparation, so they are undone before it.
        for index in self.menu_undo.take() {
            let Some(command) = self.menu_commands.get(index) else {
                continue;
            };
            match expand(&command.undo, &self.environment)
                .and_then(|undo| {
                    Process::shell_leaving_children(
                        &undo,
                        directory(&self.working),
                        command.elevated,
                        &self.environment,
                    )
                })
                .and_then(|p| p.wait_leaving_children(Duration::from_secs(20)))
            {
                Ok(0) => {}
                Ok(code) => {
                    tracing::warn!(code, command = %command.name, "menu command undo failed")
                }
                Err(e) => {
                    tracing::warn!(error = %e, command = %command.name, "menu command undo failed")
                }
            }
        }
        for prep in self.undo.drain(..).rev() {
            if !prep.undo.is_empty() {
                match Process::shell_leaving_children(
                    &prep.undo,
                    directory(&self.working),
                    prep.elevated,
                    &self.environment,
                )
                .and_then(|p| p.wait_leaving_children(Duration::from_secs(20)))
                {
                    Ok(0) => {}
                    Ok(code) => tracing::warn!(code, "undo command failed"),
                    Err(e) => tracing::warn!(error=%e,"undo command failed"),
                }
            }
        }
        // The game is closed: its settings files become the device's copies and the PC's own
        // go back.
        drop(self.settings_swap.take());
    }
    /// App menu command `index`, ready to start with the app's environment, and
    /// recorded so its undo runs when the app stops. None for an index the app
    /// does not have, an empty command, or one whose variables cannot be expanded.
    pub fn menu_command(&mut self, index: usize) -> Option<MenuRun> {
        let command = self.menu_commands.get(index)?;
        if command.cmd.trim().is_empty() {
            return None;
        }
        let cmd = match expand(&command.cmd, &self.environment) {
            Ok(cmd) => cmd,
            Err(error) => {
                tracing::warn!(%error, command = %command.name, "menu command not run");
                return None;
            }
        };
        let run = MenuRun {
            cmd,
            elevated: command.elevated,
            environment: self.environment.clone(),
            working: self.working.clone(),
        };
        self.menu_undo.record(index, command);
        Some(run)
    }
    /// The deferred app, once a user has signed in (checked once a second).
    pub fn take_ready_deferred(&mut self) -> Option<(App, HashMap<String, String>)> {
        if self.deferred.is_none() || self.deferred_check.elapsed() < Duration::from_secs(1) {
            return None;
        }
        self.deferred_check = std::time::Instant::now();
        butterpollo_win_io::process::user_signed_in()
            .then(|| self.deferred.take())
            .flatten()
    }
    /// Whether the next [`Self::exited`] wants the PC's process list: a Steam
    /// game is looked for in it once a second. The caller reads the list
    /// without `current_app` held, since reading it takes a creation-time query
    /// per process (8 ms on an idle PC, more on one loading a game) and the
    /// stream and input threads look at the app too.
    pub fn wants_processes(&self) -> bool {
        self.playnite.is_none()
            && self.steam.is_some()
            && self.steam_check.elapsed() >= Duration::from_secs(1)
    }
    /// The processes in `processes` whose program path the Steam game's
    /// tracker has not read yet, for [`ProcessScan::paths`].
    pub fn unlooked(&self, processes: &[butterpollo_session::steam::Process]) -> Vec<u32> {
        self.steam
            .as_ref()
            .map_or_else(Vec::new, |tracker| tracker.unchecked(processes))
    }
    /// A process list asked for by [`Self::wants_processes`] could not be
    /// read: the next try is a second away, as after a look.
    pub fn scan_failed(&mut self) {
        self.steam_check = std::time::Instant::now();
    }
    /// `scan` is read for a [`Self::wants_processes`] that said yes; without
    /// one, a Steam game is looked for next time.
    pub fn exited(&mut self, scan: Option<&ProcessScan>) -> Result<bool> {
        if self.adopted {
            // Not started by this host: it is gone once none of its recorded processes runs,
            // and then its settings files go back.
            return Ok(!self.adopted_running());
        }
        if self.settings_swap.is_some() && self.settings_watch.elapsed() >= SETTINGS_WATCH {
            self.watch_game();
        }
        self.exited_after_watch(scan)
    }

    /// Exit check using `watched` / `adopted_running` pre-collected without holding `current_app`.
    pub(crate) fn exited_prechecked(
        &mut self,
        scan: Option<&ProcessScan>,
        watched: Option<Vec<butterpollo_session::game_settings::Watched>>,
        adopted_running: Option<bool>,
    ) -> Result<bool> {
        if self.adopted {
            return Ok(matches!(adopted_running, Some(false)));
        }
        if let Some(processes) = watched
            && let Some(swap) = &mut self.settings_swap
        {
            swap.watch(processes);
        }
        self.exited_after_watch(scan)
    }

    fn exited_after_watch(&mut self, scan: Option<&ProcessScan>) -> Result<bool> {
        if let Some(launch) = &self.playnite {
            return Ok(launch.finished());
        }
        if let Some(tracker) = &mut self.steam {
            use butterpollo_session::steam::Tracked;
            let Some(scan) = scan.filter(|_| self.steam_check.elapsed() >= Duration::from_secs(1))
            else {
                return Ok(false);
            };
            self.steam_check = std::time::Instant::now();
            // Every path the tracker asks for was read with the scan.
            let path = |pid| scan.paths.get(&pid).cloned().flatten();
            match tracker.update(&scan.processes, path) {
                Tracked::Waiting => return Ok(false),
                Tracked::Running => {
                    self.game_seen = true;
                    return Ok(false);
                }
                Tracked::Exited => {
                    tracing::info!(app = %self.name, "the game exited");
                    return Ok(true);
                }
                Tracked::Unknown => {
                    if !self.detached {
                        tracing::info!(app = %self.name, "waiting for the game to appear; tracking continues while the stream stays open");
                        self.detached = true;
                    }
                    return Ok(false);
                }
            }
        }
        if self.detached {
            return Ok(false);
        }
        let Some(child) = self.child.as_ref() else {
            return Ok(false);
        };
        let code = child.exit_code()?;
        let waiting = self.wait_all && child.active_processes()? != 0;
        match exit_action(self.auto_detach, self.started.elapsed(), code, waiting) {
            ExitAction::Running => Ok(false),
            ExitAction::Detached(error) => {
                self.detached = true;
                tracing::info!(app=%self.name,"application launcher exited; retaining its streaming session");
                if let Some(code) = error {
                    butterpollo_win_io::tray::launch_error(&self.name, code);
                }
                Ok(false)
            }
            ExitAction::Finished => {
                if code == Some(9009) {
                    butterpollo_win_io::tray::launch_error(&self.name, 9009);
                }
                Ok(true)
            }
        }
    }
    /// Return true when the last game transport leaves an app that closes on pause.
    pub fn connection_state(&mut self, connected: bool) -> bool {
        if self.connected == connected {
            return false;
        }
        self.connected = connected;
        if !connected && self.terminate_on_pause {
            return true;
        }
        if let Some(events) = &self.state_events {
            events.send(connected);
        }
        false
    }
}

impl Drop for RunningApp {
    fn drop(&mut self) {
        self.stop();
    }
}
