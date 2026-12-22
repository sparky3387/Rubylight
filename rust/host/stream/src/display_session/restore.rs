//! Heartbeat maintenance, display recovery, layout/primary restoration, departure
//! repair, and final [`Prepared`] teardown on Windows.
use super::Prepared;
use super::apply::{applied_mode, failed_wake_layout};
use super::mode_report::{ModeReport, PrimaryStop};
use super::policy::{brings_back_game, take_profile};
use super::scale::scale_display;
use super::turn::follow_turn;
use anyhow::Result;
#[cfg(test)]
use butterpollo_media_policy::display_session_machine::{
    primary_change_arms, primary_watch_applies, resumed_primary_change,
};
use butterpollo_media_policy::{
    display_policy::{LayoutAction, LayoutWatch, PrimaryAction, PrimaryChange, primary_moved},
    display_session_machine::{PausedTickAction, primary_taken_back},
};
use butterpollo_win_display::{
    display::{self, Guard},
    display_arrangement, hdr_profile,
};

#[cfg(test)]
pub(super) use butterpollo_media_policy::display_session_machine::{
    RecoveryState as Recovery, departure_unsettled, notice_departure, wake_layout_passed,
};

/// Lay the displays out for a resume or a recovery. A plain layout records what is on as the
/// stream's, so with a departure `unsettled` (a paused stream misses its repair) what Windows
/// recalled would become what the repair compares with, and the monitor would stay dark or at
/// 60 Hz for the rest of the stream. The repair comes first then.
pub(super) fn reapply_settling(
    unsettled: bool,
    report: &ModeReport,
    reapply: impl FnOnce() -> Result<()>,
    after_departure: impl FnOnce() -> Result<Option<String>>,
) -> Result<()> {
    if unsettled {
        report.repaired(after_departure()?);
        Ok(())
    } else {
        reapply()
    }
}

/// Lay the displays out again after a display left, with what stays on: the remote
/// monitors, and what the watch leaves on for the rest of the stream. A failed layout stays
/// due for the next try; a repair that failed goes on the stream's card.
pub(super) fn lay_out_after_departure(
    watch: &mut LayoutWatch,
    mut retained: Vec<String>,
    now: std::time::Instant,
    report: &ModeReport,
    reapply: impl FnOnce(&[String]) -> Result<Option<String>>,
) -> Result<()> {
    retained.extend(watch.kept().iter().cloned());
    match reapply(&retained) {
        Ok(failure) => report.repaired(failure),
        Err(error) => {
            watch.failed(now);
            return Err(error);
        }
    }
    watch.departure_handled();
    Ok(())
}

impl Prepared {
    /// Log what the display layer and Windows report, with the console state
    /// and idle time that explain a display Windows switched off.
    pub(super) fn log_display_diagnostics(&mut self, stage: &str) {
        let secure = butterpollo_win_io::input::secure_desktop_shown();
        let idle = butterpollo_win_io::wake::idle_seconds().ok();
        match self
            .display
            .as_mut()
            .map(|display| display.diagnostics(stage))
        {
            Some(Ok(Some(diagnostics))) => tracing::info!(
                stage,
                swap_chain = diagnostics.status.swap_chain,
                ring = diagnostics.status.ring,
                frames_acquired = diagnostics.status.frames_acquired,
                frames_pushed = diagnostics.status.frames_pushed,
                ccd_active = ?diagnostics.ccd_active,
                secure_desktop = secure,
                idle_seconds = ?idle,
                "stream display status while waiting for the first frame"
            ),
            Some(Ok(None)) | None => tracing::info!(
                stage,
                secure_desktop = secure,
                idle_seconds = ?idle,
                "stream display status while waiting for the first frame (physical display)"
            ),
            Some(Err(error)) => tracing::warn!(
                stage,
                error = %format!("{error:#}"),
                secure_desktop = secure,
                idle_seconds = ?idle,
                "could not read the virtual display status while waiting for the first frame"
            ),
        }
    }

    /// Follows a stream that turned to `to` mid-stream when the device's
    /// display follows it.
    pub(super) fn follow_shape(&mut self, to: (u32, u32)) -> Result<()> {
        let Some(follow) = self.follow else {
            return Ok(());
        };
        let output = self.output.clone();
        let Some(display) = self.display.as_mut() else {
            return Ok(());
        };
        let Some(size) = follow_turn(display, follow, to, || {
            display::stream_display_rotation(&output)
        })?
        else {
            return Ok(());
        };
        tracing::info!(output = %self.output, width = size.0, height = size.1, "the stream's display turned with the stream");
        self.recovery_dimensions = size;
        self.mode_report.adopt(size);
        self.mode_report.publish(applied_mode(&self.output));
        Ok(())
    }

    /// Whether the heartbeat worker has a virtual display, retained display, layout watch, or
    /// pending recovery that requires desktop switching and periodic polling.
    pub(super) fn needs_heartbeat(&self, active: bool) -> bool {
        self.display.is_some()
            || self._retained.is_some()
            || self.machine.recovery.pending
            || (self._arrangement.is_some() && (active || self.machine.hold_layout_while_paused))
    }

    pub(super) fn feed(&mut self, active: bool) -> Result<()> {
        if !active {
            self.display.as_mut().map_or(Ok(()), Guard::keep_alive)?;
            return match self.machine.paused_tick() {
                PausedTickAction::KeepAliveAndHoldLayout => self.keep_layout(false),
                PausedTickAction::KeepAliveOnly => Ok(()),
            };
        }
        let fed = self.display.as_mut().map_or(Ok(false), Guard::feed);
        self.finish_feed(fed)
    }

    pub(super) fn finish_feed(&mut self, fed: Result<bool>) -> Result<()> {
        self.finish_feed_with(fed, true)
    }

    pub(super) fn finish_feed_with(&mut self, fed: Result<bool>, keep_layout: bool) -> Result<()> {
        let recreated = fed?;
        if recreated && let Some(display) = &self.display {
            self.output = display.output.clone();
            self.revision = self.revision.wrapping_add(1);
            self.machine.begin_recovery(std::time::Instant::now());
            self.machine.recovery.live_layout = keep_layout;
        }
        if let Some(retained) = &self._retained {
            let (output, generation) = retained.capture_target();
            if generation != self.revision {
                self.output = output;
                self.revision = generation;
                self.machine.begin_recovery(std::time::Instant::now());
            }
        }
        if keep_layout {
            self.keep_layout(true)?;
        }
        if self.machine.recovery.due(std::time::Instant::now()) {
            if self.machine.recovery.layout_pending() {
                self.restore_recovery_layout(keep_layout)?;
            }
            if let Some(profile) = &self.recovery_profile {
                let output = &self.output;
                take_profile(
                    &mut self._profile,
                    Some(profile),
                    |held, profile| match held {
                        Some(lease) => lease.switch(output, profile).map(|()| None),
                        None => hdr_profile::Lease::acquire(output, profile).map(Some),
                    },
                )?;
            }
            self.machine.finish_recovery();
        }
        Ok(())
    }

    // Once layout succeeds, a missing HDR profile must not keep cycling
    // displays on every retry. A new display generation starts all steps again.
    fn restore_recovery_layout(&mut self, keep_layout: bool) -> Result<()> {
        // Record lock and session changes even if scaling fails before
        // the normal layout watch can see them.
        let watch = keep_layout
            && self._arrangement.as_ref().is_some_and(|a| a.exclusive())
            && self.watch_recovery_desktop();
        scale_display(
            &self.output,
            self.recovery_scale,
            self.recovery_dimensions,
            display::virtual_scale,
        )?;
        if self._arrangement.is_some() {
            // Recovery can switch physical monitors back off before keep_layout
            // sees them (#334). A failed layout will be retried, but an
            // HDR-only retry or a resume must never count another return.
            let now = std::time::Instant::now();
            let returns = if watch && self.machine.recovery.live_layout {
                self.recovery_returns(now)
            } else {
                Vec::new()
            };
            self.lay_out_again()?;
            self.machine.layout_watch.reapplied(&returns, now);
        }
        if self.machine.recovery.take_mode() {
            if let Some(display) = &self.display {
                display.apply_virtual_mode("after recovery layout");
            }
            self.mode_report.publish(applied_mode(&self.output));
        }
        Ok(())
    }

    fn bring_back_game(&self) {
        let Some(host) = self.host.upgrade() else {
            return;
        };
        let Some(before) = display_arrangement::minimized_before_departure() else {
            return;
        };
        std::thread::spawn(move || {
            let needs_scan = host
                .current_app
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|app| !app.background && app.has_game_process());
            if !needs_scan {
                return;
            }
            // Enumerate OS processes outside `current_app` so hot readers are never stalled.
            let processes = crate::process::session_processes().and_then(|snapshot| {
                match host.current_app.lock().unwrap().as_ref() {
                    Some(app) if !app.background && app.has_game_process() => {
                        app.window_processes_in(&snapshot)
                    }
                    _ => Ok(Default::default()),
                }
            });
            match processes {
                Ok(processes) => {
                    for pid in processes {
                        if butterpollo_win_io::lossless::restore_minimized(pid, &before) {
                            tracing::info!(
                                pid,
                                "brought back the game's window Windows minimised when a display left"
                            );
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(error = %format!("{error:#}"), "could not find the game's windows after a display left");
                }
            }
        });
    }

    fn watch_recovery_desktop(&mut self) -> bool {
        let secure = butterpollo_win_io::input::secure_desktop_shown();
        let session = butterpollo_win_io::process::console_session();
        let change = self.machine.observe_desktop_change(
            secure,
            session,
            false,
            false,
            std::time::Instant::now(),
        );
        !secure && change.is_none()
    }

    fn recovery_returns(&mut self, now: std::time::Instant) -> Vec<String> {
        let Some(arrangement) = &self._arrangement else {
            return Vec::new();
        };
        if self
            .machine
            .departure_unsettled(display_arrangement::departures())
        {
            return Vec::new();
        }
        // A transient CCD read failure must not block restoring the stream.
        let Ok((switched_on, save_device_failed)) = arrangement.switched_back_on() else {
            return Vec::new();
        };
        match self
            .machine
            .layout_watch
            .observe_recovery(&switched_on, now, save_device_failed)
        {
            LayoutAction::Wait => Vec::new(),
            LayoutAction::Reapply { displays, kept_now } => {
                self.report_kept(&kept_now);
                // #263 counts the attempt up front, even on failure.
                if save_device_failed {
                    Vec::new()
                } else {
                    displays
                }
            }
        }
    }

    fn report_kept(&self, kept_now: &[String]) {
        if !kept_now.is_empty() {
            tracing::warn!(
                displays = ?kept_now,
                "a display the stream layout switched off keeps coming back on; leaving it on for the rest of the stream"
            );
            self.mode_report.keep_on();
        }
    }

    pub(super) fn lay_out_again(&mut self) -> Result<()> {
        let Some(arrangement) = self._arrangement.as_ref() else {
            return Ok(());
        };
        let mut retained = self.remote_monitors();
        retained.extend(self.machine.layout_watch.kept().iter().cloned());
        let departures = display_arrangement::departures();
        let unsettled = self.machine.departure_unsettled(departures);
        reapply_settling(
            unsettled,
            &self.mode_report,
            || arrangement.reapply(&self.output, &retained),
            || arrangement.reapply_after_departure(&self.output, &retained),
        )?;
        if unsettled {
            self.machine.departures = departures;
            self.machine.layout_watch.departure_handled();
        }
        Ok(())
    }

    pub(super) fn remote_monitors(&self) -> Vec<String> {
        self.host
            .upgrade()
            .map(|h| crate::remote_display::outputs(&h))
            .unwrap_or_default()
    }

    fn keep_layout(&mut self, active: bool) -> Result<()> {
        let now = std::time::Instant::now();
        if !self.machine.layout_check_due(now) {
            return Ok(());
        }
        let departed = self
            .machine
            .notice_departure(display_arrangement::departures(), now);
        if self.machine.layout_watch.departure_due(now) {
            let Some(arrangement) = &self._arrangement else {
                return Ok(());
            };
            tracing::info!(output = %self.output, "another stream's display left; laying this stream's displays out again");
            let monitors = self.remote_monitors();
            lay_out_after_departure(
                &mut self.machine.layout_watch,
                monitors,
                now,
                &self.mode_report,
                |retained| arrangement.reapply_after_departure(&self.output, retained),
            )?;
            if let Some(display) = &self.display {
                display.apply_virtual_mode("after a display left");
            }
            if brings_back_game(self._retained.is_some(), active) {
                self.bring_back_game();
            }
            return Ok(());
        }
        {
            let Some(arrangement) = &self._arrangement else {
                return Ok(());
            };
            match arrangement.follow_wake() {
                Ok(false) => {}
                Ok(true) => self.mode_report.repaired(None),
                Err(error) => self.mode_report.repaired(Some(failed_wake_layout(error))),
            }
        }
        let woke = self
            .machine
            .notice_wake_layout(display_arrangement::wake_layouts());
        if woke && let Some(display) = &self.display {
            display.apply_virtual_mode("after a monitor returned");
        }
        let secure = butterpollo_win_io::input::secure_desktop_shown();
        let session = butterpollo_win_io::process::console_session();
        let change = self
            .machine
            .observe_desktop_change(secure, session, departed, woke, now);
        self.keep_primary(now, change, active, secure);
        let Some(arrangement) = &self._arrangement else {
            return Ok(());
        };
        let (switched_on, save_device_failed) = match arrangement.switched_back_on() {
            Ok(switched_on) => switched_on,
            Err(error) => {
                self.machine.layout_watch.failed(now);
                return Err(error);
            }
        };
        let watch = &mut self.machine.layout_watch;
        let action = if save_device_failed {
            watch.observe_after_device_failure(&switched_on, now, secure)
        } else {
            watch.observe(&switched_on, now)
        };
        let (displays, kept_now) = match action {
            LayoutAction::Wait => return Ok(()),
            LayoutAction::Reapply { displays, kept_now } => (displays, kept_now),
        };
        self.report_kept(&kept_now);
        if displays.is_empty() {
            return Ok(());
        }
        let mut retained = self.remote_monitors();
        retained.extend(self.machine.layout_watch.kept().iter().cloned());
        tracing::info!(displays = ?displays, kept_on = ?self.machine.layout_watch.kept(), "displays the stream layout switched off came back on; reapplying it");
        let result = arrangement.reapply(&self.output, &retained);
        match &result {
            Ok(()) if !save_device_failed => self.machine.layout_watch.reapplied(&displays, now),
            Ok(()) => {}
            Err(_) => self.machine.layout_watch.failed(now),
        }
        result
    }

    #[cfg(test)]
    pub(super) fn primary_watch_applies(
        planned: butterpollo_media_policy::display_policy::Arrangement,
        lease_primary: bool,
        active: bool,
        secure: bool,
        due: bool,
    ) -> bool {
        primary_watch_applies(planned, lease_primary, active, secure, due)
    }

    pub(super) fn primary_taken_back(shown: &Result<Option<bool>>) -> bool {
        primary_taken_back(shown)
    }

    #[cfg(test)]
    pub(super) fn primary_change_arms(
        last_shown: Option<bool>,
        change: Option<PrimaryChange>,
    ) -> bool {
        primary_change_arms(last_shown, change)
    }

    #[cfg(test)]
    pub(super) fn resumed_primary_change(
        paused: Option<PrimaryChange>,
        change: Option<PrimaryChange>,
    ) -> Option<PrimaryChange> {
        resumed_primary_change(paused, change)
    }

    fn keep_primary(
        &mut self,
        now: std::time::Instant,
        change: Option<PrimaryChange>,
        active: bool,
        secure: bool,
    ) {
        let Some(arrangement) = &self._arrangement else {
            return;
        };
        let planned = arrangement.arrangement();
        let lease_primary = arrangement.makes_primary();
        if !self
            .machine
            .prepare_primary_check(now, change, active, secure, planned, lease_primary)
        {
            return;
        }
        match display::active_displays() {
            Ok(count) => {
                self.machine.observe_display_count(count, now);
            }
            Err(error) => {
                tracing::debug!(error = %format!("{error:#}"), "the displays could not be counted");
            }
        }
        let shown = match display::shown_primary(&self.output) {
            Ok(shown) => shown,
            Err(error) => {
                tracing::debug!(error = %format!("{error:#}"), "the primary display could not be read");
                return;
            }
        };
        if shown.is_some() {
            self.machine.shown_primary = shown;
        }
        if !primary_moved(planned, shown) {
            self.machine.primary_watch.settled(now);
            if shown == Some(true) {
                self.mode_report.primary_restored();
                self.clear_start_primary_warning();
            }
            return;
        }
        if let Some(delay) = self.machine.primary_watch.change_delay(now) {
            tracing::info!(output = %self.output, delay_ms = %delay.as_millis(), "the stream's display lost the primary one after a Windows change");
        }
        if self.machine.primary_watch.observe(true, now) == PrimaryAction::Wait {
            return;
        }
        tracing::info!(output = %self.output, "the stream's display lost the primary one; laying the display out as primary again");
        let mut retained = self.remote_monitors();
        retained.extend(self.machine.layout_watch.kept().iter().cloned());
        match arrangement.reapply(&self.output, &retained) {
            Ok(()) => {
                let after = display::shown_primary(&self.output);
                if Self::primary_taken_back(&after) {
                    self.machine.shown_primary = Some(true);
                    let stopped = self.machine.primary_watch.restored(now);
                    self.mode_report.primary_restored();
                    self.clear_start_primary_warning();
                    if stopped {
                        tracing::warn!(output = %self.output, "Windows keeps taking the main screen back; leaving the primary where Windows moves it for the rest of the stream");
                        self.mode_report.primary_gave_up(PrimaryStop::KeptTaking);
                    }
                } else {
                    let problem = match after {
                        Ok(_) => {
                            "the layout went through but the primary stayed where it was".to_owned()
                        }
                        Err(error) => format!("{error:#}"),
                    };
                    self.primary_failed(now, problem);
                }
            }
            Err(error) => {
                self.primary_failed(now, format!("{error:#}"));
            }
        }
    }

    fn clear_start_primary_warning(&mut self) {
        if self.machine.take_start_primary_mismatch() {
            self.mode_report.start_layout_restored();
        }
    }

    fn primary_failed(&mut self, now: std::time::Instant, problem: String) {
        tracing::warn!(%problem, "the layout did not make the stream's display the primary one");
        let stopped = self.machine.primary_watch.failed(now);
        self.mode_report.primary_refused(&problem);
        if stopped {
            tracing::warn!(output = %self.output, "Windows keeps refusing the main screen; leaving the primary where Windows puts it for the rest of the stream");
            self.mode_report.primary_gave_up(PrimaryStop::Refused);
        }
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        self.machine.mark_restored();
        butterpollo_win_io::input::on_input_desktop(|| {
            self._profile.take();
            let remains = (self.display.take(), self._activation.take());
            match self._arrangement.take() {
                Some(lease) => lease.end(remains),
                None => drop(remains),
            }
            self._retained.take();
            self._vulkan.take();
        });
    }
}
