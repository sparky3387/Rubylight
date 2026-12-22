//! Virtual displays from Rubylight's display driver (`rubylight_vdd`): creation, modes and
//! heartbeats.

use super::modes::{
    ModeOutcome, Timing, current_timing, format_timing, lists_rate, mode_outcome,
    mode_outcome_exact, offered_rates, refresh_retry, supported_modes, timing_drifted,
    timing_matches, timing_matches_exact,
};
use super::rubylight_vdd::{self, Control};
use super::topology::{Route, activate_target, is_rubylight_monitor, is_virtual_monitor};
use super::*;
use butterpollo_media_policy::virtual_output::{DisplayProvider, Mode};
#[cfg(test)]
use driver::problem_text_for;
pub use driver::{
    RenderAdapter, RenderResolver, VirtualOptions, configured_render_adapter_with,
    ensure_virtual_display_available, virtual_display_available, virtual_display_installed,
    virtual_display_os, virtual_display_status, windows_build,
};
use driver::{apply_render_adapter, reresolve_render_adapter};
pub use lease::joinable_mode;
use lease::reshape;
pub(super) use lease::{
    DisplayLease, SharedDisplay, display_lease, joined_monitor, raise_lease, retime_lease_exclusive,
};
#[cfg(test)]
use lease::{Leases, join, joined_lease, lease, lease_or_join, retime, take_name};
use presence::{
    Heartbeat, cloned_with_physical, connected, heartbeat, lease_exists, listed, listed_by_path,
    not_active, retry_busy, still_duplicated, wait_for_monitor, wait_listed,
};

mod driver;
mod lease;
mod presence;

/// How long a create retries while a previous host's display with the same identity departs.
const CREATE_RETRY: Duration = Duration::from_secs(10);
/// How long Windows has to list a mode the driver was asked to offer on a live display.
const MODE_LIST_WAIT: Duration = Duration::from_secs(2);
pub struct VirtualDisplay {
    driver: Control,
    pub name: String,
    id: u64,
    registration: u64,
    /// Recovery checks and renewal have separate clocks: a paused owner of a
    /// shared display must not postpone another owner's active recovery.
    pub(super) last_feed: Instant,
    last_renew: Instant,
    mode: (u32, u32, u32),
    /// The mode the display was created with. `mode` follows the rate,
    /// rotation and size changes made in place, so a second stream that asks
    /// for the first one's launch size still joins ([`join`]).
    created: (u32, u32, u32),
    /// The modes the driver lists for the live display ([`SharedDisplay::offered`]).
    offered: Vec<Timing>,
    /// Windows showed `mode`'s resolution after it was last set, at that or a
    /// slower refresh it accepted.
    size_applied: std::sync::atomic::AtomicBool,
    options: VirtualOptions,
    pub(super) generation: u64,
    startup_protection: Option<hotplug::Protection>,
    pub(super) resolved_target: Option<Monitor>,
    /// The adapter and target the driver reported. Windows lists the display
    /// there while it is off, and may list it elsewhere while it is on.
    driver_route: Option<Route>,
    /// Windows left this display off and the host switched it on.
    pub switched_on: bool,
    /// Dropped after [`Drop`] removed the display: the last virtual display
    /// gone puts the physical displays' scales back (issue #129).
    dpi_baseline: crate::display_recovery::DpiBaseline,
}
impl VirtualDisplay {
    pub fn create(stable_id: &str, width: u32, height: u32, fps: u32) -> Result<Self> {
        Self::create_rate(
            stable_id,
            width,
            height,
            fps.checked_mul(1000).context("refresh overflow")?,
        )
    }
    pub fn create_rate(stable_id: &str, width: u32, height: u32, fps: u32) -> Result<Self> {
        Self::create_options(stable_id, width, height, fps, VirtualOptions::default())
    }
    pub fn create_options(
        stable_id: &str,
        width: u32,
        height: u32,
        fps: u32,
        options: VirtualOptions,
    ) -> Result<Self> {
        if !(320..=7680).contains(&width)
            || !(200..=4320).contains(&height)
            || !(1000..=1_000_000).contains(&fps)
        {
            bail!("virtual display mode is outside the driver limits");
        }
        // Windows lists a monitor's modes from the list it arrived with, so the
        // client's own resolution must be offered at the stream's rate too: a
        // fixed refresh below the stream would otherwise hide 2400x1080@120 on
        // a 20:9 client. The mode the host applies stays `fps`.
        let listed = butterpollo_media_policy::display_policy::advertised_virtual_rate(
            fps,
            options.mode_list_mhz,
        )
        .min(1_000_000);
        let driver = Control::open_recovering()?;
        // Before the display joins the desktop and Windows rescales the others.
        let mut dpi_baseline = crate::display_recovery::DpiBaseline::acquire();
        let id = butterpollo_media_policy::display_policy::virtual_display_id(stable_id);
        apply_render_adapter(&driver, &options);
        let request_d3d12 = options.d3d12_swap_chain && driver.supports_d3d12_swap_chain();
        if options.d3d12_swap_chain && !request_d3d12 {
            tracing::info!(
                "virtual_display_d3d12 is on, but this PC cannot honour it: it needs Windows 11 24H2 or later and a display driver (7.8.3 or newer) that can choose the swap chain per display; update the display driver if this is Windows 11 24H2"
            );
        }
        // A previous host's display can survive a session handover until its
        // removal completes or its heartbeat expires. Keep the same identity.
        let (result, startup_protection) = retry_busy(
            || {
                let protection = match hotplug::Protection::capture() {
                    Ok(protection) => protection,
                    Err(error) => {
                        tracing::warn!(
                            error = %format!("{error:#}"),
                            "could not snapshot monitor names for virtual hotplug protection; continuing with empty baseline"
                        );
                        hotplug::Protection::empty()
                    }
                };
                let result = driver.add_bytes(&rubylight_vdd::add_request_with_options(
                    id,
                    (width, height, listed),
                    options.peak_nits,
                    options.hdr_volume,
                    request_d3d12,
                ))?;
                Ok((result, protection))
            },
            CREATE_RETRY,
        )?;
        dpi_baseline.added();
        let mut display = Self {
            driver,
            name: String::new(),
            id,
            registration: 0,
            last_feed: Instant::now(),
            last_renew: Instant::now(),
            mode: (width, height, fps),
            created: (width, height, listed),
            offered: vec![(width, height, listed)],
            size_applied: std::sync::atomic::AtomicBool::new(false),
            options,
            generation: 0,
            startup_protection: Some(startup_protection),
            resolved_target: None,
            driver_route: None,
            switched_on: false,
            dpi_baseline,
        };
        display.resolve(&result)?;
        ensure_applied_mode_offered(&mut display);
        display.check_hotplug("created")?;
        if let Err(error) =
            crate::display_arrangement::display_arrived(&display.hotplug_monitor()?.device_id)
        {
            tracing::warn!(error = %format!("{error:#}"), "settling the saved layout for a second stream's display failed");
        }
        display.dpi_baseline.created();
        Ok(display)
    }
    /// The display path the driver's create reply names.
    fn identity(&mut self, result: &[u8]) -> Result<(LUID, u32)> {
        identity_for(self.id, &mut self.registration, result)
    }
    fn resolve(&mut self, result: &[u8]) -> Result<()> {
        let (luid, target) = self.identity(result)?;
        self.driver_route = Some((luid, target));
        let deadline = Instant::now() + Duration::from_secs(10);
        // Windows decides whether a display it has just connected joins the
        // desktop. A layout it saved for the same displays (duplicate, or one
        // screen only) can leave the new virtual display connected but off.
        // Vibepollo's display helper switches it on after a short grace; so
        // do we, without changing the other displays.
        let mut connected_since = None;
        let mut next_check = Instant::now();
        // What the last attempt to switch it on came to.
        let mut activation = String::from("not tried");
        // The display while Windows has it duplicated on a physical display.
        let mut duplicated: Option<Monitor> = None;
        let others = rubylight_vdd::others(self.id);
        while Instant::now() < deadline {
            if let Ok(monitors) = basic_monitors()
                && let Some(m) = listed(&monitors, luid, target, &others)
            {
                if !cloned_with_physical(&monitors, m) {
                    return self.adopt(m.clone());
                }
                // Not ready: the stream's mode would change the physical
                // display. Give it a desktop of its own.
                duplicated = Some(m.clone());
            }
            if Instant::now() >= next_check {
                next_check = Instant::now() + Duration::from_millis(250);
                let mut routes = vec![(luid, target)];
                routes.extend(duplicated.iter().map(|m| (m.adapter, m.target)));
                if duplicated.is_some() || connected(&routes) {
                    let since = *connected_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= Duration::from_millis(250) {
                        next_check = Instant::now() + Duration::from_secs(1);
                        match activate_target(&routes) {
                            Ok(Some(kept_timings)) => {
                                activation = "Windows accepted the layout".into();
                                self.switched_on = true;
                                tracing::info!(
                                    kept_timings,
                                    duplicated = duplicated.is_some(),
                                    "switched the new virtual display on beside the current displays"
                                )
                            }
                            Ok(None) => activation = "no route to switch on".into(),
                            Err(error) => {
                                activation = format!("{error:#}");
                                tracing::warn!(
                                    error = activation,
                                    "could not switch on the new virtual display"
                                )
                            }
                        }
                    }
                }
            }
            if self.last_feed.elapsed() >= Duration::from_secs(1) {
                self.renew()?;
                self.last_feed = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if duplicated.is_some() {
            // Streaming it would set the stream's mode on the panel's source.
            bail!(still_duplicated(&activation));
        }
        bail!(not_active(connected_since.is_some(), &activation))
    }
    /// Take `m`, the monitor Windows lists for the new display, as the
    /// display's own.
    fn adopt(&mut self, m: Monitor) -> Result<()> {
        if let Some((luid, target)) = self.driver_route
            && (m.adapter, m.target) != (luid, target)
        {
            tracing::info!(
                driver_adapter = luid.LowPart,
                driver_target = target,
                listed_adapter = m.adapter.LowPart,
                listed_target = m.target,
                "Windows lists the new virtual display under another adapter and target than the driver reported"
            );
            rubylight_vdd::rehome(self.id, (m.adapter.LowPart, m.adapter.HighPart), m.target);
        }
        self.name = m.display_name.clone();
        self.resolved_target = Some(m);
        self.last_feed = Instant::now();
        Ok(())
    }
    pub(super) fn owns_monitor(&self, monitor: &Monitor) -> bool {
        self.resolved_target.as_ref().is_some_and(|owned| {
            self.routes()
                .is_ok_and(|routes| routes.contains(&(monitor.adapter, monitor.target)))
                && owned
                    .monitor_device_path
                    .eq_ignore_ascii_case(&monitor.monitor_device_path)
        })
    }
    /// Every adapter and target the display can be listed under.
    pub(super) fn routes(&self) -> Result<Vec<Route>> {
        let owned = self.hotplug_monitor()?;
        let mut routes = vec![(owned.adapter, owned.target)];
        routes.extend(self.driver_route.filter(|route| *route != routes[0]));
        Ok(routes)
    }
    fn hotplug_monitor(&self) -> Result<&Monitor> {
        // Resolve stores the target returned by our driver request. Never infer
        // ownership from a GDI display name that Windows could later reuse.
        self.resolved_target
            .as_ref()
            .context("owned virtual display unavailable during startup protection")
    }
    fn refresh_name(&mut self) -> Result<()> {
        self.name = self.current_monitor()?.display_name;
        Ok(())
    }
    pub(super) fn current_monitor(&mut self) -> Result<Monitor> {
        let owned = self.hotplug_monitor()?.clone();
        let routes = self.routes()?;
        // Windows can list the display under another pair after switching it
        // off and on: its device path stays, so that finds it. Poll with
        // `basic_monitors` (avoiding per-monitor HDR CCD queries every 10 ms)
        // and query colour state once on the matched monitor.
        let mut monitor = wait_for_monitor(
            || {
                Ok(listed_by_path(
                    basic_monitors()?,
                    &owned.monitor_device_path,
                ))
            },
            || {
                // Windows can switch the owned target off during startup,
                // before the stream starts feeding its lease.
                self.renew()?;
                self.last_feed = Instant::now();
                // SAFETY: Topology::shows supplies initialized device-name
                // structures with matching header types and sizes.
                if Topology::query_all()?.shows(&routes, &owned, |header| unsafe {
                    DisplayConfigGetDeviceInfo(header)
                })? && let Some(kept_timings) = activate_target(&routes)?
                {
                    self.switched_on = true;
                    tracing::info!(
                        kept_timings,
                        "owned virtual display reactivated during startup"
                    );
                }
                Ok(())
            },
            Duration::from_secs(10),
        )?;
        let color = color_state::query(monitor.adapter, monitor.target).unwrap_or_default();
        monitor.hdr_supported = color.supported;
        monitor.hdr_enabled = color.enabled;
        monitor.hdr_requested = color.requested;
        if (monitor.adapter, monitor.target) != (owned.adapter, owned.target) {
            tracing::info!(
                from_adapter = owned.adapter.LowPart,
                from_target = owned.target,
                listed_adapter = monitor.adapter.LowPart,
                listed_target = monitor.target,
                "Windows lists the virtual display under another adapter and target than before"
            );
            rubylight_vdd::rehome(
                self.id,
                (monitor.adapter.LowPart, monitor.adapter.HighPart),
                monitor.target,
            );
            self.resolved_target = Some(monitor.clone());
        }
        Ok(monitor)
    }
    fn check_hotplug(&mut self, stage: &str) -> Result<()> {
        if let Some(protection) = &self.startup_protection {
            if let Err(error) = protection.check(self.hotplug_monitor()?, stage) {
                if stage == "created"
                    && error
                        .to_string()
                        .contains("display layout changed during virtual hotplug protection")
                {
                    tracing::debug!(
                        error = %format!("{error:#}"),
                        stage,
                        "virtual hotplug protection deferred through concurrent startup transition"
                    );
                } else {
                    // Keeping another display off is a courtesy; a stream that
                    // cannot start is worse than one that leaves it on.
                    tracing::warn!(
                        error = format!("{error:#}"),
                        stage,
                        "could not keep inactive displays off; streaming without startup protection"
                    );
                    self.startup_protection = None;
                }
            }
            self.refresh_name()?;
        }
        Ok(())
    }
    /// Finish only after virtual HDR settings have settled. Afterwards the
    /// user is free to change displays without a stream overriding them.
    pub(super) fn finish_hotplug(&mut self, stage: &str) -> Result<()> {
        if self.startup_protection.is_some() {
            // Refresh the owned display's name first: on a recovery retry it
            // may be stale, and applying the mode under it could retime
            // whatever display now bears that name. The stream's mode then
            // goes on before the settle, so protection applies retain the
            // owned path already at that mode instead of the timing Windows
            // chose on arrival; what the settle still retimes is put back
            // below.
            self.refresh_name()?;
            self.apply_mode(stage);
            let before_settle = current_timing(&self.name).ok();
            let owned = self.hotplug_monitor()?.clone();
            let skip_settle = self.options.skip_hotplug_settle;
            let protection = self.startup_protection.as_mut().unwrap();
            if let Err(error) = protection.settle(&owned, stage, skip_settle) {
                // The guard covers startup only and is a courtesy to the other
                // displays: end it and keep streaming rather than fail.
                tracing::warn!(
                    error = format!("{error:#}"),
                    stage,
                    "virtual display startup protection ended before the layout settled"
                );
            }
            self.refresh_name()?;
            self.startup_protection = None;
            // Re-apply only on a positive post-settle read that drifted: a
            // failed read leaves the pre-settle apply standing instead of
            // clobbering its outcome with an unknown-mode retry.
            let after_settle = current_timing(&self.name).ok();
            if after_settle.is_some() && timing_drifted(before_settle, after_settle) {
                self.apply_mode(stage);
            }
        } else {
            self.apply_mode(stage);
        }
        Ok(())
    }
    /// Set the stream's mode on the display. The driver offers it, but
    /// Windows picks the mode it saved for this display identity, or the
    /// EDID's preferred timing, which the driver caps at 60 Hz for 4K. It
    /// does so on arrival, when it switches the display back on and when a
    /// layout is applied. A refused mode is logged, not retried: the stream
    /// continues at the display's mode and its card reports the difference.
    /// Returns whether Windows shows the mode.
    pub(super) fn apply_mode(&self, stage: &str) -> bool {
        self.apply_mode_with(stage, false)
    }
    /// Like [`Self::apply_mode`], but requires exact refresh matching (e.g. for
    /// switching between fractional and integer rates or rolling back a retime).
    pub(super) fn apply_mode_exact(&self, stage: &str) -> bool {
        self.apply_mode_with(stage, true)
    }
    fn apply_mode_with(&self, stage: &str, exact: bool) -> bool {
        let (width, height, rate) = self.mode;
        let result = if exact {
            Topology::set_mode_rate_exact(
                &self.name,
                width,
                height,
                butterpollo_media_policy::framegen::Rate(rate),
            )
        } else {
            Topology::set_mode_rate(
                &self.name,
                width,
                height,
                butterpollo_media_policy::framegen::Rate(rate),
            )
        };
        let actual = current_timing(&self.name);
        let requested = format_timing(self.mode);
        let mut size_applied = true;
        let outcome = if exact {
            mode_outcome_exact(self.mode, actual.as_ref().ok().copied())
        } else {
            mode_outcome(self.mode, actual.as_ref().ok().copied())
        };
        let applied = match outcome {
            // Applied tolerates rational rates: log what Windows shows.
            ModeOutcome::Applied => {
                tracing::info!(
                    output = %self.name,
                    stage,
                    requested = %requested,
                    actual = %actual.as_ref().map_or(requested.clone(), |t| format_timing(*t)),
                    "virtual display mode applied"
                );
                true
            }
            outcome => {
                let actual_text = match outcome {
                    ModeOutcome::Kept(actual) => format_timing(actual),
                    _ => "unknown".into(),
                };
                let offered = offered_rates(&supported_modes(&self.name), width, height);
                let error = result.err().or(actual.err()).map(|e| format!("{e:#}"));
                // A refused refresh must not cost the resolution too (issue #40: 4K at
                // 1000 Hz for VRR refused, and Windows fell back to 1440p), nor leave the
                // display slower than a refresh it offers (a 1000 Hz refresh refused,
                // Windows keeping 60 Hz). A refresh that falls back that way is the
                // setting working, not a refused mode: logged as information.
                let wrong_size =
                    !matches!(outcome, ModeOutcome::Kept((w, h, _)) if (w, h) == (width, height));
                size_applied = !wrong_size;
                let mut fell_back = false;
                if !exact && let Some(fallback) = refresh_retry(self.mode, &outcome, &offered) {
                    let retried = Topology::set_mode_rate(
                        &self.name,
                        width,
                        height,
                        butterpollo_media_policy::framegen::Rate(fallback),
                    );
                    let now = current_timing(&self.name).ok();
                    size_applied = now.is_some_and(|(w, h, _)| (w, h) == (width, height));
                    fell_back =
                        now.is_some_and(|now| timing_matches((width, height, fallback), now));
                    if fell_back {
                        tracing::info!(
                            output = %self.name,
                            stage,
                            requested = %requested,
                            refused_at = %actual_text,
                            offered_hz = ?offered,
                            actual = %now.map_or_else(String::new, format_timing),
                            "virtual display refused its refresh; running at the fastest one it offers below it"
                        );
                    } else {
                        tracing::warn!(
                            output = %self.name,
                            stage,
                            fallback_millihz = fallback,
                            error = ?retried.err().map(|e| format!("{e:#}")),
                            "virtual display refused the fallback refresh too"
                        );
                    }
                }
                if !fell_back {
                    tracing::warn!(
                        output = %self.name,
                        stage,
                        requested = %requested,
                        actual = %actual_text,
                        offered_hz = ?offered,
                        error = ?error,
                        "virtual display mode not applied; streaming at the mode Windows chose"
                    );
                }
                false
            }
        };
        self.size_applied
            .store(size_applied, std::sync::atomic::Ordering::Relaxed);
        applied
    }
    /// Give the display another size at its refresh in place, for a stream
    /// that turned between portrait and landscape ([`reshape`]). False when
    /// Windows did not show that size; the display goes back to its previous
    /// mode then.
    pub(super) fn reshape(&mut self, width: u32, height: u32) -> bool {
        reshape(self, width, height)
    }
    /// Make a resolution the user chose in Windows the one later layouts,
    /// resumes and recoveries put back. Windows shows it, so the driver offers
    /// it. The refresh stays the stream's (VRR's 1000 Hz, say); one Windows
    /// refuses falls back at this resolution as for any other.
    pub(super) fn adopt_size(&mut self, width: u32, height: u32) {
        self.mode.0 = width;
        self.mode.1 = height;
        self.size_applied
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    /// The stream's resolution, when Windows showed it after it was last set:
    /// a display at another one then is the user's choice, not a refusal.
    pub(super) fn applied_size(&self) -> Option<(u32, u32)> {
        self.size_applied
            .load(std::sync::atomic::Ordering::Relaxed)
            .then_some((self.mode.0, self.mode.1))
    }
    pub(super) fn expected_mode(&self) -> (u32, u32, u32) {
        self.mode
    }
    fn renew(&mut self) -> Result<()> {
        self.last_renew = Instant::now();
        self.driver.renew(self.id)
    }
    /// Renew a warm virtual display lease whose active Windows state was already
    /// verified, advancing `last_feed` so the heartbeat does not re-probe right away.
    pub(super) fn renew_warm(&mut self) -> Result<()> {
        self.renew()?;
        self.last_feed = Instant::now();
        Ok(())
    }
    /// Keep a paused game's driver lease alive without changing the desktop.
    pub(super) fn keep_alive(&mut self) -> Result<()> {
        if self.last_renew.elapsed() >= Duration::from_secs(1) {
            self.maintain(false)?;
        }
        Ok(())
    }
    pub fn feed(&mut self) -> Result<()> {
        if self.last_feed.elapsed() >= Duration::from_secs(1) {
            self.recover_now()?;
        }
        Ok(())
    }
    /// The driver's status for this display: whether Windows assigned a swap
    /// chain, how many frames it composed, and its flag bits.
    pub fn status(&self) -> Result<rubylight_vdisplay_proto::control::MonitorStatus> {
        self.driver.query(self.id)
    }
    /// Whether Windows still shows the display on an active path. This is the
    /// CCD view the heartbeat checks, not the driver's swap-chain flag.
    pub fn active(&self) -> Result<bool> {
        let routes = self.routes()?;
        // SAFETY: Topology::shows supplies live source- and target-name
        // structures with matching header types and sizes.
        let device_info = |header: &mut DISPLAYCONFIG_DEVICE_INFO_HEADER| unsafe {
            DisplayConfigGetDeviceInfo(header)
        };
        Topology::query()?.shows(&routes, self.hotplug_monitor()?, device_info)
    }
    /// Forward the driver's queued log lines now, for a first-frame failure.
    pub fn drain_log(&self) {
        self.driver.drain_log();
    }
    /// Resume must activate a paused display before looking up its GDI name,
    /// even if its last renewal or active heartbeat was less than a second ago.
    pub(super) fn recover_now(&mut self) -> Result<()> {
        self.maintain(true)
    }
    fn maintain(&mut self, recover: bool) -> Result<()> {
        if recover {
            self.last_feed = Instant::now();
        }
        let renewed = lease_exists(self.renew());
        if renewed.is_err() {
            // Reopen a stale transport for the next heartbeat, without
            // mistaking its error for permission to create another monitor.
            if let Ok(driver) = Control::open_recovering() {
                self.driver = driver;
            }
        }
        // SAFETY: Topology::shows supplies a live source- or target-name structure with a matching header type and size.
        let device_info = |header: &mut DISPLAYCONFIG_DEVICE_INFO_HEADER| unsafe {
            DisplayConfigGetDeviceInfo(header)
        };
        // Without a resolved display the lookups below report that.
        let routes = self.routes().unwrap_or_default();
        match heartbeat(
            renewed,
            recover,
            || Topology::query()?.shows(&routes, self.hotplug_monitor()?, device_info),
            || {
                let path = &self.hotplug_monitor()?.monitor_device_path;
                Ok(listed_by_path(basic_monitors()?, path).is_some())
            },
            || Topology::query_all()?.shows(&routes, self.hotplug_monitor()?, device_info),
        )? {
            Heartbeat::Keep | Heartbeat::Present => return Ok(()),
            Heartbeat::Relisted => {
                // Windows moved the active display to another adapter and
                // target, so its desktop name changed too. The name lookup
                // follows the device path and takes the new pair as the
                // display's routes; the guard then reapplies the stream's
                // layout and HDR on the new name. A GPU reset can move the
                // render GPU to a new LUID: ask for it again under that one.
                if self.refresh_render_adapter() {
                    apply_render_adapter(&self.driver, &self.options);
                }
                self.generation = self.generation.wrapping_add(1);
                self.refresh_name()?;
                tracing::info!(output=%self.name, "owned virtual display moved to another adapter or target");
                return Ok(());
            }
            Heartbeat::SwitchOn => {
                // A live lease can be switched off by a Windows layout
                // recall. Activate that same target; creating its ID again
                // returns BUSY.
                activate_target(&self.routes()?)?
                    .context("owned virtual display has no connected route yet")?;
                // Publish the change before the name lookup, which can lag
                // the switch. Once the display is on, later heartbeats find
                // it present, so a failed lookup must not leave the guard
                // unaware: it reapplies the stream's layout and HDR and
                // takes the display's new desktop name itself.
                self.generation = self.generation.wrapping_add(1);
                self.refresh_name()?;
                tracing::info!(output=%self.name, "owned virtual display reactivated");
                return Ok(());
            }
            Heartbeat::Recreate => {}
        }
        // Only a confirmed missing lease permits creation. Retain the
        // stream's descriptor and identity, never a recalled desktop mode.
        self.driver = Control::open_recovering()?;
        // A restarted driver has forgotten the render adapter, and the GPU
        // may be back under another LUID.
        self.refresh_render_adapter();
        apply_render_adapter(&self.driver, &self.options);
        let protection = match hotplug::Protection::capture() {
            Ok(protection) => protection,
            Err(error) => {
                tracing::warn!(
                    error = %format!("{error:#}"),
                    "could not snapshot monitor names during virtual display recovery; continuing with empty baseline"
                );
                hotplug::Protection::empty()
            }
        };
        // A new display list starts at the mode it is created with: keep the
        // stream's rate in it (`created`) as well as the mode the host applies
        // now, which a game or the user may have raised.
        let listed = butterpollo_media_policy::display_policy::advertised_virtual_rate(
            self.mode.2,
            self.options.mode_list_mhz,
        )
        .min(1_000_000);
        let recreated = (self.mode.0, self.mode.1, listed);
        let request_d3d12 =
            self.options.d3d12_swap_chain && self.driver.supports_d3d12_swap_chain();
        let response = self
            .driver
            .add_bytes(&rubylight_vdd::add_request_with_options(
                self.id,
                recreated,
                self.options.peak_nits,
                self.options.hdr_volume,
                request_d3d12,
            ))?;
        // A new display: its driver list starts again from the mode it is created with.
        let previous_offered = std::mem::replace(&mut self.offered, vec![recreated]);
        let previous_protection = self.startup_protection.replace(protection);
        let previous_route = self.driver_route;
        let previous_owned = rubylight_vdd::registered(self.registration);
        let previous_switched_on = self.switched_on;
        if let Err(error) = self.resolve(&response) {
            DisplayProvider::remove(&self.driver, self.id);
            self.offered = previous_offered;
            self.startup_protection = previous_protection;
            self.driver_route = previous_route;
            self.registration =
                rubylight_vdd::rollback_registration(self.registration, previous_owned);
            self.switched_on = previous_switched_on;
            return Err(error);
        }
        // Retain a resolved recovery even if protection needs a retry, so
        // Guard::feed still completes HDR/startup validation next time.
        ensure_applied_mode_offered(self);
        self.generation = self.generation.wrapping_add(1);
        self.check_hotplug("recreated")?;
        tracing::info!(output=%self.name, "owned virtual display recovered");
        Ok(())
    }
}
impl VirtualDisplay {
    /// Resolves the render GPU again under its live LUID; whether it changed.
    fn refresh_render_adapter(&mut self) -> bool {
        let adapter = reresolve_render_adapter(
            self.options.render_adapter.clone(),
            self.options.render_resolver.as_ref(),
        );
        let changed = adapter != self.options.render_adapter;
        self.options.render_adapter = adapter;
        changed
    }
}
impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        DisplayProvider::remove(&self.driver, self.id);
        rubylight_vdd::unregister_registration(self.registration);
    }
}

/// Decodes an `AddReply` from `result` and registers `session_id` in `rubylight_vdd`.
fn identity_for(session_id: u64, registration: &mut u64, result: &[u8]) -> Result<(LUID, u32)> {
    let reply = rubylight_vdisplay_proto::control::AddReply::decode(result)
        .map_err(|e| anyhow::anyhow!("invalid display driver reply: {e}"))?;
    let previous = *registration;
    *registration = rubylight_vdd::register(rubylight_vdd::Owned {
        session_id,
        adapter: (reply.adapter_luid_low, reply.adapter_luid_high),
        target: reply.target_id,
        wudf_pid: reply.wudf_pid,
        listed: None,
        registration: 0, // Assigned by register after this successful ADD.
    });
    rubylight_vdd::unregister_registration(previous);
    Ok((
        LUID {
            LowPart: reply.adapter_luid_low,
            HighPart: reply.adapter_luid_high,
        },
        reply.target_id,
    ))
}

/// Ensure a display created at a higher advertised refresh (`created.2`) also
/// offers its applied mode (`mode`, e.g. a non-standard configured rate like
/// 90 Hz / 75 Hz / 72 Hz / 144 Hz below `mode_list_mhz`) so Windows lists it
/// before `apply_mode`.
fn ensure_applied_mode_offered(display: &mut impl lease::SharedDisplay) -> bool {
    let (_, mode) = display.modes();
    if display.offered().contains(&mode) {
        return true;
    }
    // Only skip offering via whole-Hz GDI listing for integer rates: an integer
    // 60/120 Hz mode must not satisfy 59.94/119.88 Hz, and a GDI floor (59 Hz)
    // cannot distinguish exact fractional rates.
    if mode.2.is_multiple_of(1000) && lists_rate(&display.listed_rates(), mode.2) {
        display.offered().push(mode);
        return true;
    }
    if !display.offer_mode() {
        return false;
    }
    lease::record_offered(display, mode);
    wait_listed(
        || lists_rate(&display.listed_rates(), mode.2),
        MODE_LIST_WAIT,
    )
    .is_some()
}

#[cfg(test)]
mod tests;
