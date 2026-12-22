//! What a device keeps from a stream: its chosen layout, resolution and scale. A device's second
//! screen keeps its own resolution and scale and learns no layout: the layout is the device's.
use super::apply::applied_mode;
use super::policy::has_user_layout;
#[cfg(not(test))]
use super::scale::scale_display;
use super::*;
use anyhow::Result;
use butterpollo_session::state::{device_uuid, screen_setting};

struct ChosenLayout {
    uuid: String,
    planned: String,
    chosen: String,
    inherited: Option<String>,
}

struct ChosenResolution {
    uuid: String,
    width: u32,
    height: u32,
}

struct ChosenScale {
    uuid: String,
    scale: u32,
}

#[cfg(test)]
thread_local! {
    static PREFERENCE_SAVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Prepared {
    pub(super) fn active_layout(&self) -> Result<Vec<(String, bool)>> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(snapshot) = &self.layout_snapshot {
            return Ok(snapshot.clone());
        }
        Ok(butterpollo_win_display::display::monitors()?
            .into_iter()
            .map(|m| (m.display_name, m.primary))
            .collect())
    }
    /// Prepares the layout the user chose for the stream's display (Windows' "Show
    /// only on 2", say) without taking the paired-state write lock yet.
    fn prepare_chosen_layout(&self) -> Option<ChosenLayout> {
        let (Some(uuid), Some(planned)) = (&self.layout_owner, &self.virtual_layout) else {
            return None;
        };
        // Another stream's display has just left and Windows' recall is not put back
        // yet: what is on now is an entry from the database, nobody's choice.
        if self
            .machine
            .departure_unsettled(display_arrangement::departures())
        {
            tracing::debug!(output = %self.output, "a display has just left; not learning the layout the stream ended with");
            return None;
        }
        // The stream's display alone with the monitor still away is no one's choice either.
        if self.began_as_a_monitor_woke() {
            tracing::debug!(output = %self.output, "this stream began as a monitor woke; not learning the layout it ended with");
            return None;
        }
        // A transient display recovery, lock/UAC screen, or exclusive layout must
        // never pollute `paired.json` with an unintended "extended" override (#216).
        if self.machine.recovery.pending
            || matches!(
                self.machine.phase,
                butterpollo_media_policy::display_session_machine::SessionPhase::Recovering { .. }
            )
            || self.machine.secure_desktop
        {
            tracing::debug!(output = %self.output, "display recovery or secure desktop was active; not learning the layout the stream ended with");
            return None;
        }
        let active = match self.active_layout() {
            Ok(monitors) => monitors,
            Err(error) => {
                tracing::debug!(%error, "the layout at the end of the stream could not be read");
                return None;
            }
        };
        let chosen = butterpollo_media_policy::display_policy::chosen_layout(
            planned,
            &self.output,
            &active,
        )?;
        if chosen == "extended" {
            tracing::debug!(output = %self.output, planned = %planned, "refusing to learn transient extended layout over configured policy");
            return None;
        }
        Some(ChosenLayout {
            uuid: uuid.clone(),
            planned: planned.clone(),
            chosen: chosen.to_owned(),
            inherited: self.inherited_layout.clone(),
        })
    }
    fn began_as_a_monitor_woke(&self) -> bool {
        #[cfg(test)]
        if super::tests::BEGAN_AS_A_MONITOR_WOKE.with(std::cell::Cell::get) {
            return true;
        }
        self._arrangement
            .as_ref()
            .is_some_and(display_arrangement::Lease::after_cut_watch)
    }
    /// The resolution the stream sets on its own virtual display and the one
    /// Windows shows.
    pub(super) fn size_change(&self) -> Option<SizeChange> {
        #[cfg(test)]
        if let Some(snapshot) = self.size_snapshot {
            return Some(snapshot);
        }
        let set = self.display.as_ref()?.virtual_size()?;
        match applied_mode(&self.output) {
            Ok((width, height, _, _)) => Some((set, (width, height))),
            Err(error) => {
                tracing::debug!(%error, "the display resolution at the end of the stream could not be read");
                None
            }
        }
    }
    /// Prepares the resolution the user chose for the stream's display in Windows
    /// (1440p under a 4K stream, say) and adopts it on the virtual display lease.
    fn prepare_chosen_resolution(&mut self) -> Option<ChosenResolution> {
        let uuid = self.resolution_owner.clone()?;
        let (set, (width, height)) = self.size_change()?;
        if (width, height) == set || width == 0 || height == 0 {
            return None;
        }
        if let Some(display) = &self.display {
            display.adopt_virtual_size(width, height);
        }
        self.recovery_dimensions = (width, height);
        self.mode_report.adopt((width, height));
        Some(ChosenResolution {
            uuid,
            width,
            height,
        })
    }
    /// Puts the display's scale back as the stream left it, as resume does for the layout and
    /// the mode: the baseline a scale picked during the stream is compared with, else the
    /// configured scale. A paused display's scale changed at the PC is not the device's choice.
    pub(super) fn put_scale_back(&self) -> Result<()> {
        let scale = self.scale_baseline.map_or(self.recovery_scale, i64::from);
        if scale == 0 {
            return Ok(());
        }
        #[cfg(test)]
        self.scales_set.lock().unwrap().push(scale);
        #[cfg(not(test))]
        let applied = scale_display(
            &self.output,
            scale,
            self.recovery_dimensions,
            butterpollo_win_display::display::virtual_scale,
        );
        #[cfg(test)]
        let applied: Result<()> = Ok(());
        match (applied, self.scale_baseline) {
            // The scale a device keeps is not worth failing the resume for.
            (Err(error), Some(_)) => {
                tracing::warn!(error = %format!("{error:#}"), scale, "Windows did not take the display scale back after the pause");
                Ok(())
            }
            (applied, _) => applied,
        }
    }
    /// The scale the stream's display shows.
    pub(super) fn scale_now(&self) -> Result<u32> {
        #[cfg(test)]
        if let Some(snapshot) = self.scale_snapshot {
            return Ok(snapshot);
        }
        butterpollo_win_display::display::output_scale(&self.output)
    }
    /// Prepares the scale the user chose for the stream's display in Windows.
    fn prepare_chosen_scale(&mut self) -> Option<ChosenScale> {
        let (Some(uuid), Some(baseline)) = (self.resolution_owner.clone(), self.scale_baseline)
        else {
            return None;
        };
        let chosen = match self.scale_now() {
            Ok(chosen) => chosen,
            Err(error) => {
                tracing::debug!(%error, "the display scale at the end of the stream could not be read");
                return None;
            }
        };
        if chosen == baseline || chosen == 0 {
            return None;
        }
        self.scale_baseline = Some(chosen);
        self.recovery_scale = i64::from(chosen);
        Some(ChosenScale {
            uuid,
            scale: chosen,
        })
    }
    /// Keeps the device's chosen display layout, resolution, and scale in a
    /// single paired-state update and one atomic write of `paired.json`.
    pub(super) fn keep_chosen_preferences(&mut self) {
        let layout = self.prepare_chosen_layout();
        let resolution = self.prepare_chosen_resolution();
        let scale = self.prepare_chosen_scale();
        if layout.is_none() && resolution.is_none() && scale.is_none() {
            return;
        }
        let Some(h) = self.host.upgrade() else {
            return;
        };
        let mut paired = h.paired.write().unwrap();
        let mut changed = false;
        if let Some(layout) = layout
            && let Some(client) = paired.clients.iter_mut().find(|c| c.uuid == layout.uuid)
        {
            // The layout the user set for the device, before or during the stream, is
            // theirs to change in the console; what the stream ended with (a game's
            // mode switch, Windows moving the primary) never replaces it (issue #40).
            if has_user_layout(client) {
                tracing::debug!(
                    client = %client.name,
                    planned = %layout.planned,
                    chosen = %layout.chosen,
                    "the device has a display layout of its own; not learning the one the stream ended with"
                );
            } else {
                tracing::info!(
                    client = %client.name,
                    planned = %layout.planned,
                    chosen = %layout.chosen,
                    "keeping the display layout chosen during the stream for this device"
                );
                client.extra.insert(
                    "virtual_display_layout".into(),
                    serde_json::json!(layout.chosen),
                );
                client.extra.remove(SET_BY_USER);
                if let Some(inherited) = layout.inherited {
                    client
                        .extra
                        .insert(LEARNED_OVER.into(), serde_json::json!(inherited));
                }
                changed = true;
            }
        }
        if let Some(res) = resolution
            && let Some(client) = paired
                .clients
                .iter_mut()
                .find(|c| c.uuid == device_uuid(&res.uuid))
        {
            let chosen = format!("{}x{}", res.width, res.height);
            tracing::info!(
                client = %client.name,
                resolution = %chosen,
                "keeping the display resolution chosen during the stream for this device"
            );
            client.extra.insert(
                screen_setting(&res.uuid, REMEMBERED_RESOLUTION),
                serde_json::json!(chosen),
            );
            changed = true;
        }
        if let Some(scale) = scale
            && let Some(client) = paired
                .clients
                .iter_mut()
                .find(|c| c.uuid == device_uuid(&scale.uuid))
        {
            tracing::info!(
                client = %client.name,
                scale = scale.scale,
                "keeping the display scale chosen during the stream for this device"
            );
            client.extra.insert(
                screen_setting(&scale.uuid, REMEMBERED_SCALE),
                serde_json::json!(scale.scale),
            );
            changed = true;
        }
        if !changed {
            return;
        }
        // Written after the lock: every authenticated request reads the paired state.
        let snapshot = paired.snapshot();
        drop(paired);
        #[cfg(test)]
        PREFERENCE_SAVES.with(|saves| saves.set(saves.get() + 1));
        if let Err(error) = snapshot.save(&h.paired_path) {
            tracing::warn!(%error, "the device's display preferences could not be saved");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_config::config::Config;
    use butterpollo_win_io::limiter;
    use std::time::Instant;

    #[test]
    fn keep_chosen_layout_skips_recovery_pending_recovering_and_secure_desktop() {
        let fixture = crate::state::test_support::Fixture::new();
        let client = fixture.client(u32::MAX);
        let config = Config::parse("dd_config_revert_delay=0").unwrap();
        *fixture.host.config.write().unwrap() = config.clone();

        for case in ["recovery_pending", "recovering_phase", "secure_desktop"] {
            let mut prepared = super::super::tests::test_prepared(&fixture.host);
            prepared.output = r"\\.\DISPLAY9".into();
            prepared.virtual_layout = Some("extended".into());
            prepared.inherited_layout = Some("exclusive".into());
            prepared.layout_owner = Some(client.uuid.clone());
            prepared.layout_snapshot = Some(vec![(prepared.output.clone(), true)]);
            match case {
                "recovery_pending" => prepared.machine.recovery.start(Instant::now()),
                "recovering_phase" => prepared.machine.begin_recovery(Instant::now()),
                "secure_desktop" => prepared.machine.secure_desktop = true,
                _ => unreachable!(),
            }
            let limiter =
                limiter::Lease::acquire(&fixture.host.directory, &config, &prepared.framegen)
                    .unwrap();
            drop(Ready::prepare((prepared, limiter)).unwrap());
            let paired = fixture.host.paired.read().unwrap();
            assert_eq!(
                paired.clients[0].extra.get("virtual_display_layout"),
                None,
                "must not learn layout during {case}"
            );
        }
    }

    #[test]
    fn keep_chosen_preferences_batches_layout_resolution_and_scale_into_one_save() {
        let fixture = crate::state::test_support::Fixture::new();
        let client = fixture.client(u32::MAX);
        let config = Config::parse("dd_config_revert_delay=0").unwrap();
        *fixture.host.config.write().unwrap() = config.clone();

        let mut prepared = super::super::tests::test_prepared(&fixture.host);
        prepared.output = r"\\.\DISPLAY9".into();
        prepared.virtual_layout = Some("extended".into());
        prepared.inherited_layout = Some("extended".into());
        prepared.layout_owner = Some(client.uuid.clone());
        prepared.layout_snapshot = Some(vec![(prepared.output.clone(), true)]);
        prepared.recovery_dimensions = (3840, 2160);
        prepared.resolution_owner = Some(client.uuid.clone());
        prepared.size_snapshot = Some(((3840, 2160), (2560, 1440)));
        prepared.scale_baseline = Some(100);
        prepared.scale_snapshot = Some(150);

        let limiter =
            limiter::Lease::acquire(&fixture.host.directory, &config, &prepared.framegen).unwrap();
        let stream = Ready::prepare((prepared, limiter)).unwrap();
        PREFERENCE_SAVES.with(|saves| saves.set(0));
        drop(stream);

        assert_eq!(PREFERENCE_SAVES.with(std::cell::Cell::get), 1);
        let paired = fixture.host.paired.read().unwrap();
        let extra = &paired.clients[0].extra;
        assert_eq!(
            extra.get("virtual_display_layout"),
            Some(&serde_json::json!("exclusive"))
        );
        assert_eq!(
            extra.get(REMEMBERED_RESOLUTION),
            Some(&serde_json::json!("2560x1440"))
        );
        assert_eq!(extra.get(REMEMBERED_SCALE), Some(&serde_json::json!(150)));
    }
}
