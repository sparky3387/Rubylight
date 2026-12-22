//! Endpoint routing is shared by stream owners and restored after the last
//! owner, including host crashes. Capture-only sinks never alter defaults.

use anyhow::{Context, Result, bail};
use butterpollo_config::config::Config;
use butterpollo_session::session::AudioPreparation;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use windows::Win32::Media::Audio::{ERole, eCapture};

mod format;
pub mod hooks;
mod journal;
mod microphone;
pub mod notify;
mod policy;
mod snapshot;
mod steam_driver;
#[cfg(test)]
mod tests;
mod watch;
pub mod workstation;

#[cfg(test)]
use format::align_speakers_and_reload;
use format::{
    FormatPolicy, apply_virtual_format, apply_virtual_format_with, channel_mask, sample_layout,
    set_speakers_logged, valid_bits,
};
pub use format::{restore_sink_format, set_sink_channels};
#[cfg(test)]
use journal::inherit_pending_format;
use journal::{
    FormatChange, Journal, clear_pending_capture_before, has_pending_playback,
    partition_pending_formats, pending, preserve_pending_formats, read_journal, restore,
    restore_inner_report, save,
};
use microphone::microphone_owns_recording;
pub use microphone::{
    MicrophoneFormats, MicrophoneRoute, SavedDefaults, SteamMicrophoneGain,
    install_steam_microphone, match_steam_microphone_format, recover_microphone, steam_microphone,
};
pub use policy::{Endpoint, endpoints};
use policy::{
    Policy, ROLES, all_endpoints, all_endpoints_with_render, defaults_for, device_names,
    disabled_endpoints, endpoints_for, host_owned,
};
pub(crate) use policy::{defaults, device_id, find};
pub(crate) use snapshot::verify_active_sink;
pub use snapshot::{PreDisplayDefaults, pre_stream_physical_endpoint, snapshot_before_display};
use snapshot::{
    desired_capture_only, desired_sink_name, disabled_virtual_sink_candidate,
    has_active_virtual_sink, merge_capture_before, prefer_pre_display, seed_capture_before,
    select_acquire_sink, snapshot_defaults, virtual_sink_warning,
};
#[cfg(test)]
use snapshot::{select_fallback_default, select_physical_speaker};
pub use steam_driver::warm_steam_speakers;
use steam_driver::{
    STEAM_INSTALL, clear_futile_install, needs_steam_speakers_install,
    steam_speakers_without_active,
};
pub use watch::PendingRestoreWatch;

struct Active {
    directory: PathBuf,
    sink: String,
    virtual_sink: bool,
    host_audio: bool,
    requested_sink: String,
    /// Whether this active route owns `audio-recovery.json` (false for `capture_only` routes,
    /// which never mutate defaults or overwrite a pending crash-recovery journal).
    owns_journal: bool,
    users: usize,
    /// The channels each stream asked for; the sink gets the most.
    channels: BTreeMap<u64, usize>,
}

/// The speaker layout for streams sharing the sink: the most channels any of
/// them asked for. Capture mixes down for the others; following the last
/// stream instead made two clients reformat the sink in turn, and each
/// reformat interrupted the other's audio.
fn shared_channels(requests: &BTreeMap<u64, usize>) -> Option<usize> {
    requests.values().copied().max()
}

static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);
/// Serializes playback route setup, recovery, and teardown across unlocked driver/format waits.
/// Always acquired before [`ACTIVE`] when both are held.
static PLAYBACK_SETUP: Mutex<()> = Mutex::new(());

pub struct Route {
    pub sink: String,
    directory: PathBuf,
    keep_default: bool,
    capture_only: bool,
    virtual_sink: bool,
    host_audio: bool,
    requested_sink: String,
    /// This stream's place among the users of the shared sink.
    id: u64,
}

static NEXT_ROUTE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// The id of a route that owns no device ([`Route::detached`]); real routes
/// start at 1.
const DETACHED: u64 = 0;

pub fn recover(directory: &Path) -> Result<()> {
    recover_inner_report(directory, false).0
}

pub(super) fn recover_quiet_report(directory: &Path) -> (Result<()>, bool) {
    recover_inner_report(directory, true)
}

fn recover_inner_with(
    setup: &Mutex<()>,
    active: &Mutex<Option<Active>>,
    directory: &Path,
    run: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let _setup = setup
        .try_lock()
        .map_err(|_| anyhow::anyhow!("audio routing is busy"))?;
    let active = active
        .try_lock()
        .map_err(|_| anyhow::anyhow!("audio routing is busy"))?;
    if active.is_some() {
        bail!("audio routing is in use");
    }
    run(directory)
}

fn recover_inner_report(directory: &Path, quiet_retry: bool) -> (Result<()>, bool) {
    let mut called_set_default = false;
    let res = recover_inner_with(&PLAYBACK_SETUP, &ACTIVE, directory, |directory| {
        let (route_res, switched) = restore_inner_report(directory, quiet_retry);
        called_set_default = switched;
        let party_res = crate::audio_party_route::recover(directory);
        // Mouse Keys a crashed host left on for the user go back too, and the
        // directory is remembered for later journal writes.
        let mouse_res = crate::input::recover_mouse_keys(directory).map(|_| ());
        route_res.and(party_res).and(mouse_res)
    });
    (res, called_set_default)
}

/// Returns whether `ACTIVE` currently holds a live redirected virtual sink for `directory` that
/// is distinct from `physical_endpoint_id` (not capture-only and not targeting the physical
/// speakers themselves).
///
/// Couch mirroring must only run when this returns `true`; otherwise Windows is already playing
/// audio directly on the PC speakers (`hostAudio=1`, no virtual sink, capture-only sink, or
/// `audio_capture_mode = "game"`), and rendering into `physical_endpoint_id` would cause WASAPI
/// loopback feedback or delayed double audio.
pub fn redirects_to_virtual_sink(directory: &Path, physical_endpoint_id: &str) -> bool {
    let active = ACTIVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    is_redirected_virtual_sink(active.as_ref(), directory, physical_endpoint_id)
}

fn is_redirected_virtual_sink(
    active: Option<&Active>,
    directory: &Path,
    physical_endpoint_id: &str,
) -> bool {
    let Some(shared) = active else {
        return false;
    };
    shared.directory == directory
        && shared.virtual_sink
        && shared.owns_journal
        && !shared.sink.is_empty()
        && !shared.sink.eq_ignore_ascii_case(physical_endpoint_id)
}

impl AudioPreparation<Route> for Arc<Route> {
    fn route(&self) -> Arc<Route> {
        self.clone()
    }
}

/// Seeds `journal.format` and `journal.retired_formats` from `pending_before` before route
/// acquisition overwrites `audio-recovery.json`, even when `managed_virtual == false` (e.g.
/// reconnecting with `host_audio = true`), so pending speaker or format recovery on the target
/// endpoint or any previously targeted endpoint is never lost (#299).
fn seed_acquire_formats(
    pending_before: Option<&Journal>,
    selected_id: &str,
    current_format: impl FnOnce() -> Option<Vec<u8>>,
) -> (Option<FormatChange>, Vec<FormatChange>) {
    let Some(journal) = pending_before else {
        return (None, Vec::new());
    };
    let targets_selected = journal
        .format
        .iter()
        .chain(journal.retired_formats.iter())
        .any(|fmt| fmt.id.eq_ignore_ascii_case(selected_id));
    if targets_selected {
        let current = current_format();
        preserve_pending_formats(pending_before, selected_id, current.as_deref())
    } else {
        let (_, mut others) = preserve_pending_formats(pending_before, selected_id, None);
        let format = others.pop();
        (format, others)
    }
}

#[cfg(test)]
fn seed_acquire_format(
    pending_before: Option<&Journal>,
    selected_id: &str,
    current_format: impl FnOnce() -> Option<Vec<u8>>,
) -> Option<FormatChange> {
    seed_acquire_formats(pending_before, selected_id, current_format).0
}

/// Persist the recovery journal, arm the audio crash-recovery hook, and switch
/// only those playback roles that are not already pointing at `selected_id` (#226).
fn apply_acquire_defaults(
    directory: &Path,
    selected_id: &str,
    current_defaults: &[Option<String>; 3],
    journal: &Journal,
    mut set_default: impl FnMut(&str, ERole) -> Result<()>,
    mark_audio: impl FnOnce(bool) -> Result<()>,
) -> Result<()> {
    let already_on = |id: &Option<String>| {
        id.as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(selected_id))
    };
    let needs_switch = current_defaults.iter().any(|id| !already_on(id));
    let differs_from_before = journal.before.iter().any(|id| !already_on(id));
    if needs_switch || differs_from_before {
        save(directory, journal)?;
        mark_audio(true)?;
        for (index, role) in ROLES.into_iter().enumerate() {
            if !already_on(&current_defaults[index]) {
                set_default(selected_id, role)?;
            }
        }
    }
    Ok(())
}

fn acquire_capture_only(
    active: &mut Option<Active>,
    config: &Config,
    directory: &Path,
    host_audio: bool,
    channels: usize,
    available: &[Endpoint],
) -> Result<Route> {
    let configured = config.get("audio_sink", "");
    let selected =
        find(available, configured).context("configured capture-only audio sink is unavailable")?;
    let id = NEXT_ROUTE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut channel_requests = BTreeMap::new();
    channel_requests.insert(id, channels);
    *active = Some(Active {
        directory: directory.into(),
        sink: selected.id.clone(),
        virtual_sink: selected.virtual_sink,
        host_audio,
        requested_sink: configured.to_owned(),
        owns_journal: false,
        users: 1,
        channels: channel_requests,
    });
    Ok(Route {
        sink: selected.id.clone(),
        directory: directory.into(),
        keep_default: config.boolean("keep_sink_default", true),
        capture_only: true,
        virtual_sink: selected.virtual_sink,
        host_audio,
        requested_sink: configured.to_owned(),
        id,
    })
}

impl Route {
    /// A route that owns no device and restores nothing when dropped. Only
    /// for tests of how long the host keeps a route (the `test-route`
    /// feature).
    #[cfg(feature = "test-route")]
    pub fn detached(directory: &Path) -> Self {
        Self {
            sink: String::new(),
            directory: directory.into(),
            keep_default: false,
            capture_only: true,
            virtual_sink: false,
            host_audio: false,
            requested_sink: String::new(),
            id: DETACHED,
        }
    }
    /// Whether this route matches the routing mode and configured sink requested
    /// by `(config, host_audio)`.
    pub fn matches_request(&self, config: &Config, host_audio: bool) -> bool {
        let want_capture_only = desired_capture_only(config, host_audio);
        let want_sink = desired_sink_name(config, host_audio);
        self.host_audio == host_audio
            && self.capture_only == want_capture_only
            && self.requested_sink.eq_ignore_ascii_case(want_sink)
    }
    /// Whether this route is the sole active user of the Windows audio route
    /// (no other live stream shares it).
    pub fn is_sole_active(&self) -> bool {
        if self.id == DETACHED {
            return true;
        }
        ACTIVE
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|active| active.directory == self.directory && active.users <= 1)
    }
    pub fn warning(&self, host_audio: bool) -> Option<&'static str> {
        virtual_sink_warning(host_audio, self.capture_only, self.virtual_sink)
    }
    pub fn acquire(
        config: &Config,
        directory: &Path,
        host_audio: bool,
        channels: usize,
    ) -> Result<Self> {
        Self::acquire_with_snapshot(config, directory, host_audio, channels, None)
    }
    pub fn acquire_with_snapshot(
        config: &Config,
        directory: &Path,
        host_audio: bool,
        channels: usize,
        pre_display: Option<&PreDisplayDefaults>,
    ) -> Result<Self> {
        let _com = crate::os_helpers::ComGuard::new()?;
        let capture_only = desired_capture_only(config, host_audio);
        {
            let mut active = ACTIVE.lock().unwrap();
            if let Some(route) =
                acquire_shared_active(&mut active, config, directory, capture_only)?
            {
                return Ok(route);
            }
        }
        if !host_audio && !capture_only {
            let available = endpoints()?;
            let has_disabled_candidate = !has_active_virtual_sink(&available, config)
                && disabled_virtual_sink_candidate(
                    &available,
                    &disabled_endpoints().unwrap_or_default(),
                    config,
                )
                .is_some();
            if !has_disabled_candidate
                && needs_steam_speakers_install(directory, config, &available)
            {
                let pending = pending(directory);
                let before = {
                    let install = STEAM_INSTALL.lock().unwrap();
                    let all = all_endpoints_with_render(&available);
                    let current_defaults = defaults()?;
                    prefer_pre_display(
                        snapshot_defaults(
                            current_defaults,
                            pending.as_ref(),
                            &all,
                            install.as_ref(),
                        ),
                        pre_display.map(|s| &s.playback),
                    )
                };
                // Run Steam Streaming Speakers install + PnP endpoint wait outside `ACTIVE`
                // (and outside `PLAYBACK_SETUP`) so mic toggles and snapshots never stall.
                steam_speakers_without_active(directory, config, &before, available)?;
            } else if available.iter().any(|endpoint| endpoint.virtual_sink) {
                clear_futile_install(directory);
            }
        }
        let setup = PLAYBACK_SETUP.lock().unwrap();
        {
            let mut active = ACTIVE.lock().unwrap();
            if let Some(route) =
                acquire_shared_active(&mut active, config, directory, capture_only)?
            {
                return Ok(route);
            }
            if capture_only {
                let available = endpoints()?;
                return acquire_capture_only(
                    &mut active,
                    config,
                    directory,
                    host_audio,
                    channels,
                    &available,
                );
            }
        }
        // Snapshot playback state while `ACTIVE` is unlocked; `PLAYBACK_SETUP` serializes route
        // setup/recovery while keeping `ACTIVE` free across slow `SetDeviceFormat` calls.
        let pending_before = pending(directory);
        let policy = Policy::new()?;
        let (
            before,
            selected,
            default,
            managed_virtual,
            reenabled_endpoint,
            had_no_playback_endpoints,
        ) = {
            let install = STEAM_INSTALL.lock().unwrap();
            let mut available = endpoints()?;
            let all = all_endpoints_with_render(&available);
            let current_defaults = defaults()?;
            let before = prefer_pre_display(
                snapshot_defaults(
                    current_defaults,
                    pending_before.as_ref(),
                    &all,
                    install.as_ref(),
                ),
                pre_display.map(|s| &s.playback),
            );
            drop(install);
            let mut reenabled_endpoint = pending_before
                .as_ref()
                .and_then(|j| j.reenabled_endpoint.clone());
            let mut had_no_playback_endpoints = pending_before
                .as_ref()
                .is_some_and(|j| j.had_no_playback_endpoints);
            let mut journal_armed_by_reenable = false;
            if !host_audio && !capture_only && !has_active_virtual_sink(&available, config) {
                let disabled = disabled_endpoints().unwrap_or_default();
                if let Some(candidate) =
                    disabled_virtual_sink_candidate(&available, &disabled, config).cloned()
                {
                    let capture_before = seed_capture_before(
                        pending_before.as_ref(),
                        microphone_owns_recording(directory),
                    );
                    // Only record a verified headless baseline when pre-enable `endpoints()?`
                    // confirmed zero active playback endpoints AND no saved physical playback
                    // defaults exist in `before` (e.g. from `pre_display` or a pending journal).
                    let headless_baseline = had_no_playback_endpoints
                        || (available.is_empty() && before.iter().all(Option::is_none));
                    match try_reenable_disabled_virtual_sink_with(
                        directory,
                        &candidate,
                        pending_before.as_ref(),
                        &before,
                        capture_before,
                        headless_baseline,
                        hooks::mark_audio,
                        |id, visible| policy.set_visibility(id, visible),
                        endpoints,
                        std::time::Duration::from_secs(2),
                    ) {
                        Ok(updated) => {
                            tracing::info!(
                                device = %candidate.name,
                                "temporarily re-enabled disabled virtual audio sink for the stream"
                            );
                            available = updated;
                            reenabled_endpoint = Some(candidate.id);
                            had_no_playback_endpoints = headless_baseline;
                            journal_armed_by_reenable = true;
                            clear_futile_install(directory);
                        }
                        Err(err) => {
                            if err.journal_must_remain_armed {
                                tracing::warn!(
                                    device = %candidate.name,
                                    error = %format!("{:#}", err.error),
                                    "disabled virtual audio sink could not be re-enabled; keeping armed recovery journal"
                                );
                                journal_armed_by_reenable = true;
                                if reenabled_endpoint.is_none() {
                                    reenabled_endpoint = Some(candidate.id);
                                    had_no_playback_endpoints = headless_baseline;
                                }
                            } else {
                                tracing::warn!(
                                    device = %candidate.name,
                                    error = %format!("{:#}", err.error),
                                    "disabled virtual audio sink could not be re-enabled; falling back to active endpoints"
                                );
                            }
                        }
                    }
                }
            }
            let (selected, default, managed_virtual) =
                match select_acquire_sink(&available, config, host_audio, capture_only, &before) {
                    Ok(picked) => picked,
                    Err(error) => {
                        if journal_armed_by_reenable || reenabled_endpoint.is_some() {
                            return cleanup_failed_format_acquire_with(
                                &ACTIVE,
                                setup,
                                || restore(directory),
                                || hooks::mark_audio(false),
                                watch::arm_pending_restore,
                                watch::notify_restore_resolved,
                                error,
                            );
                        }
                        return Err(error);
                    }
                };
            (
                before,
                selected.clone(),
                default.clone(),
                managed_virtual,
                reenabled_endpoint,
                had_no_playback_endpoints,
            )
        };
        let requested_sink = desired_sink_name(config, host_audio).to_owned();
        let (seeded_format, seeded_retired) = if managed_virtual {
            (None, Vec::new())
        } else {
            seed_acquire_formats(pending_before.as_ref(), &selected.id, || {
                policy.format(&selected.id).ok()
            })
        };
        let mut journal = Journal {
            before,
            applied: selected.id.clone(),
            format: seeded_format,
            retired_formats: seeded_retired,
            capture_before: seed_capture_before(
                pending_before.as_ref(),
                microphone_owns_recording(directory),
            ),
            reenabled_endpoint,
            had_no_playback_endpoints,
        };
        if let Some(message) = virtual_sink_warning(host_audio, capture_only, managed_virtual) {
            tracing::warn!("{message}");
        }
        let mut applied_channels = if managed_virtual {
            None
        } else {
            Some(channels)
        };
        if managed_virtual {
            let format_result = (|| -> Result<()> {
                let current = policy.format(&selected.id)?;
                // A pending restore's original format wins over the one this
                // host left, as for the default devices. Also preserve a pending
                // speaker-layout rollback when format already returned to `before`,
                // and move any unfinished format/speaker recoveries on other
                // endpoints into `retired_formats` so negotiating this sink never
                // overwrites them (#299).
                (journal.format, journal.retired_formats) =
                    preserve_pending_formats(pending_before.as_ref(), &selected.id, Some(&current));
                let default_format = policy.format(&default.id)?;
                let bits = valid_bits(&default_format);
                match apply_virtual_format(
                    &policy,
                    &selected.id,
                    channels,
                    bits,
                    directory,
                    &mut journal,
                ) {
                    Ok(applied) => {
                        if applied != channels {
                            tracing::warn!(
                                requested = channels,
                                applied,
                                sink = %selected.name,
                                "virtual audio sink rejected the requested surround layout; fell back to a lower surround layout"
                            );
                        }
                        applied_channels = Some(applied);
                    }
                    Err(error) if channels > 2 => {
                        // Do not fail Route::acquire or undo default switching
                        // when a virtual sink refuses surround (e.g. a stereo-only
                        // sink): keep journal.format unchanged and let capture open
                        // on the sink's native format with the audio_surround warning.
                        tracing::warn!(
                            requested = channels,
                            sink = %selected.name,
                            error = %format!("{error:#}"),
                            "virtual surround format could not be applied; continuing with the sink's current format"
                        );
                        applied_channels = None;
                    }
                    Err(error) => return Err(error),
                }
                Ok(())
            })();
            if let Err(error) = format_result {
                return cleanup_failed_format_acquire_with(
                    &ACTIVE,
                    setup,
                    || restore(directory),
                    || hooks::mark_audio(false),
                    watch::arm_pending_restore,
                    watch::notify_restore_resolved,
                    error,
                );
            }
        }
        let mut active = ACTIVE.lock().unwrap();
        if let Some(route) = acquire_shared_active(&mut active, config, directory, capture_only)? {
            return Ok(route);
        }
        let result = (|| -> Result<()> {
            let current_defaults = defaults()?;
            let pending_now = pending(directory);
            journal.capture_before = if microphone_owns_recording(directory) {
                Default::default()
            } else {
                let capture = endpoints_for(eCapture).unwrap_or_default();
                merge_capture_before(
                    &capture,
                    defaults_for(eCapture)?,
                    pending_now.as_ref(),
                    pending_before.as_ref(),
                    pre_display.map(|s| &s.capture),
                )
            };
            apply_acquire_defaults(
                directory,
                &selected.id,
                &current_defaults,
                &journal,
                |id, role| policy.set_default(id, role),
                hooks::mark_audio,
            )?;
            save(directory, &journal)?;
            if journal.pending() {
                hooks::mark_audio(true)?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            return cleanup_failed_route_acquire_with(
                Some(active),
                setup,
                || restore(directory),
                || hooks::mark_audio(false),
                watch::arm_pending_restore,
                watch::notify_restore_resolved,
                error,
            );
        }
        let id = NEXT_ROUTE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut channel_requests = BTreeMap::new();
        if let Some(applied) = applied_channels {
            channel_requests.insert(id, applied);
        }
        *active = Some(Active {
            directory: directory.into(),
            sink: selected.id.clone(),
            virtual_sink: managed_virtual,
            host_audio,
            requested_sink: requested_sink.clone(),
            owns_journal: true,
            users: 1,
            channels: channel_requests,
        });
        Ok(Self {
            sink: selected.id,
            directory: directory.into(),
            keep_default: config.boolean("keep_sink_default", true),
            capture_only,
            virtual_sink: managed_virtual,
            host_audio,
            requested_sink,
            id,
        })
    }
    /// Re-pin managed virtual speakers when keep_sink_default is enabled. Save
    /// the user's newly selected endpoint so teardown restores that choice.
    pub fn maintain_default(&self) -> Result<()> {
        let _active = ACTIVE.lock().unwrap();
        if !self.keep_default || self.capture_only || !self.virtual_sink {
            return Ok(());
        }
        let current = defaults()?;
        if current.iter().all(|id| {
            id.as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(&self.sink))
        }) {
            return Ok(());
        }
        let mut journal = read_journal(&self.directory)?;
        // A device the user picked is restored after the stream. One Windows
        // made default on its own, such as Steam Streaming Microphone when its
        // driver arrives, is the host's and is not.
        let all = all_endpoints();
        let owned = |id: &str| id.eq_ignore_ascii_case(&self.sink) || host_owned(&all, id);
        if butterpollo_media_policy::audio_defaults::adopt(&mut journal.before, &current, owned) {
            tracing::info!(
                devices = %device_names(&all, &journal.before),
                "audio defaults to restore after the stream (console | multimedia | communications)"
            );
        }
        save(&self.directory, &journal)?;
        let policy = Policy::new()?;
        for (index, role) in ROLES.into_iter().enumerate() {
            if !current[index]
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(&self.sink))
            {
                policy.set_default(&self.sink, role)?;
            }
        }
        Ok(())
    }
    pub fn capture_sink(&self, config: &Config) -> Result<String> {
        let available = endpoints()?;
        verify_active_sink(
            &available,
            &self.sink,
            self.virtual_sink,
            config.boolean("auto_capture_sink", true),
            self.capture_only,
        )
    }
    /// Format the managed sink for `channels` and return the channels it now
    /// has: fewer when the device refused them, more when another stream on it
    /// asked for more. A sink the host does not format returns `channels`.
    pub fn set_channels(&self, channels: usize) -> Result<usize> {
        let mut active = ACTIVE.lock().unwrap();
        if !self.virtual_sink || self.capture_only {
            return Ok(channels);
        }
        let policy = Policy::new()?;
        set_channels_with(
            &mut active,
            self.id,
            &self.sink,
            &self.directory,
            channels,
            &policy,
            hooks::mark_audio,
        )
    }
}

/// Error from [`reenable_disabled_virtual_sink_with`], tracking whether rollback
/// failed after `SetEndpointVisibility(..., true)` succeeded so callers preserve
/// the armed recovery journal instead of overwriting it (#322).
#[derive(Debug)]
struct ReenableError {
    error: anyhow::Error,
    journal_must_remain_armed: bool,
}

impl std::fmt::Display for ReenableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.error)
    }
}

/// Temporarily re-enables a disabled virtual playback endpoint (`candidate`), persisting the
/// recovery journal first via `arm_journal` and polling `refresh` until it appears active.
/// If enumeration fails or polling times out after `set_visibility(..., true)` succeeded,
/// attempts rollback via `set_visibility(..., false)` and sets `journal_must_remain_armed`
/// whenever rollback fails so the caller never clears or overwrites the armed journal (#322).
fn reenable_disabled_virtual_sink_with(
    candidate: &Endpoint,
    arm_journal: impl FnOnce() -> Result<()>,
    mut set_visibility: impl FnMut(&str, bool) -> Result<()>,
    mut refresh: impl FnMut() -> Result<Vec<Endpoint>>,
    wait: std::time::Duration,
) -> std::result::Result<Vec<Endpoint>, ReenableError> {
    arm_journal().map_err(|error| ReenableError {
        error,
        journal_must_remain_armed: false,
    })?;
    set_visibility(&candidate.id, true).map_err(|error| ReenableError {
        error,
        journal_must_remain_armed: false,
    })?;
    let deadline = std::time::Instant::now() + wait;
    loop {
        let active = match refresh() {
            Ok(active) => active,
            Err(error) => {
                let rollback_ok = set_visibility(&candidate.id, false).is_ok();
                return Err(ReenableError {
                    error,
                    journal_must_remain_armed: !rollback_ok,
                });
            }
        };
        if active
            .iter()
            .any(|endpoint| endpoint.id.eq_ignore_ascii_case(&candidate.id))
        {
            return Ok(active);
        }
        if std::time::Instant::now() >= deadline {
            let rollback_ok = set_visibility(&candidate.id, false).is_ok();
            return Err(ReenableError {
                error: anyhow::anyhow!(
                    "re-enabled virtual audio sink {} did not become active",
                    candidate.name
                ),
                journal_must_remain_armed: !rollback_ok,
            });
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[allow(clippy::too_many_arguments)]
fn try_reenable_disabled_virtual_sink_with(
    directory: &Path,
    candidate: &Endpoint,
    pending_before: Option<&Journal>,
    before: &[Option<String>; 3],
    capture_before: [Option<String>; 3],
    had_no_playback_endpoints: bool,
    mark_audio: impl FnOnce(bool) -> Result<()>,
    set_visibility: impl FnMut(&str, bool) -> Result<()>,
    refresh: impl FnMut() -> Result<Vec<Endpoint>>,
    wait: std::time::Duration,
) -> std::result::Result<Vec<Endpoint>, ReenableError> {
    if let Some(prev_id) = pending_before.and_then(|j| j.reenabled_endpoint.as_deref())
        && !prev_id.eq_ignore_ascii_case(&candidate.id)
    {
        return Err(ReenableError {
            error: anyhow::anyhow!(
                "refusing to re-enable disabled virtual audio sink {} while recovery journal still tracks unresolved endpoint {}",
                candidate.name,
                prev_id
            ),
            journal_must_remain_armed: true,
        });
    }
    let mut pre_journal = match pending_before {
        Some(prev) => {
            let mut next = prev.clone();
            next.before =
                std::array::from_fn(|i| before[i].clone().or_else(|| next.before[i].clone()));
            if next.capture_before.iter().all(Option::is_none) {
                next.capture_before = capture_before;
            }
            next
        }
        None => Journal {
            before: before.clone(),
            capture_before,
            ..Journal::default()
        },
    };
    pre_journal.reenabled_endpoint = Some(candidate.id.clone());
    pre_journal.had_no_playback_endpoints =
        pre_journal.had_no_playback_endpoints || had_no_playback_endpoints;
    match reenable_disabled_virtual_sink_with(
        candidate,
        || {
            save(directory, &pre_journal)?;
            mark_audio(true)
        },
        set_visibility,
        refresh,
        wait,
    ) {
        Ok(updated) => Ok(updated),
        Err(err) => {
            if !err.journal_must_remain_armed
                && !pending_before
                    .and_then(|j| j.reenabled_endpoint.as_deref())
                    .is_some_and(|prev| prev.eq_ignore_ascii_case(&candidate.id))
            {
                let _ = save(directory, &pending_before.cloned().unwrap_or_default());
            }
            Err(err)
        }
    }
}

fn acquire_shared_active(
    active: &mut Option<Active>,
    config: &Config,
    directory: &Path,
    capture_only: bool,
) -> Result<Option<Route>> {
    let Some(shared) = active.as_mut() else {
        return Ok(None);
    };
    if shared.directory != directory {
        bail!("audio is owned by another host configuration");
    }
    shared.users += 1;
    Ok(Some(Route {
        sink: shared.sink.clone(),
        directory: directory.into(),
        keep_default: config.boolean("keep_sink_default", true),
        capture_only: capture_only || !shared.owns_journal,
        virtual_sink: shared.virtual_sink,
        host_audio: shared.host_audio,
        requested_sink: shared.requested_sink.clone(),
        id: NEXT_ROUTE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    }))
}

fn set_channels_with(
    active: &mut Option<Active>,
    route_id: u64,
    sink: &str,
    directory: &Path,
    channels: usize,
    policy: &dyn FormatPolicy,
    mark_audio: impl Fn(bool) -> Result<()>,
) -> Result<usize> {
    let target = match active.as_ref() {
        Some(shared) => {
            let mut next = shared.channels.clone();
            next.insert(route_id, channels);
            shared_channels(&next).unwrap_or(channels)
        }
        None => channels,
    };
    let current = policy.format(sink)?;
    let current_channels = usize::from(sample_layout(&current).0);
    if current_channels == target {
        if let Some(shared) = active.as_mut() {
            shared.channels.insert(route_id, channels);
        }
        align_matching_channel_speakers_with(sink, &current, directory, policy, mark_audio);
        return Ok(current_channels);
    }
    let mut journal = read_journal(directory)?;
    if journal.format.is_none() {
        anyhow::bail!("virtual audio format is not claimed by this stream");
    }
    let applied = apply_virtual_format_with(
        policy,
        sink,
        target,
        valid_bits(&current),
        directory,
        &mut journal,
        mark_audio,
    )?;
    if let Some(shared) = active.as_mut() {
        shared.channels.insert(route_id, applied.min(channels));
    }
    Ok(applied)
}

/// Journals `speakers_before` and arms `mark_audio(true)` BEFORE mutating speakers on the
/// matching-channel `set_channels_with` fast path, then reloads `set_format` so Windows' audio
/// engine applies the new speaker layout (#299). Skips speaker mutation cleanly if reading the
/// layout, reading/writing the journal, or arming recovery fails, and keeps the pending rollback
/// journal intact if `set_speakers` or the `set_format` reload fails after journaling.
fn align_matching_channel_speakers_with(
    sink: &str,
    current: &[u8],
    directory: &Path,
    policy: &dyn FormatPolicy,
    mark_audio: impl Fn(bool) -> Result<()>,
) {
    let Some(mask) = channel_mask(current) else {
        return;
    };
    let layout = match policy.speaker_layout(sink) {
        Ok(layout) if layout.matches(mask) => return,
        Ok(layout) => layout,
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                "could not read audio sink speaker layout; skipping speaker layout mutation"
            );
            return;
        }
    };
    let prev_journal = match read_journal(directory) {
        Ok(journal) => journal,
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                "could not read audio recovery journal before speaker layout alignment; skipping speaker layout mutation"
            );
            return;
        }
    };
    let mut journal = prev_journal.clone();
    if let Some(fmt) = &journal.format
        && !fmt.id.eq_ignore_ascii_case(sink)
    {
        tracing::warn!(
            tracked = %fmt.id,
            sink,
            "audio recovery journal tracks another endpoint's format; skipping speaker layout mutation"
        );
        return;
    }
    let (promoted, remaining) =
        partition_pending_formats(&journal.retired_formats, journal.format.as_ref(), sink);
    journal.retired_formats = remaining;
    journal.format = Some(match promoted {
        Some(mut fmt) => {
            if fmt.speakers_before.is_none() {
                fmt.speakers_before = Some(layout);
            }
            fmt
        }
        None => FormatChange {
            id: sink.to_owned(),
            before: current.to_vec(),
            applied: current.to_vec(),
            speakers_before: Some(layout),
            speaker_rollback_pending: false,
        },
    });
    if let Err(error) = save(directory, &journal) {
        tracing::warn!(
            error = %format!("{error:#}"),
            "could not persist audio recovery journal before speaker layout alignment; skipping speaker layout mutation"
        );
        return;
    }
    if let Err(error) = mark_audio(true) {
        tracing::warn!(
            error = %format!("{error:#}"),
            "could not arm audio recovery hook before speaker layout alignment; skipping speaker layout mutation"
        );
        let _ = save(directory, &prev_journal);
        return;
    }
    if set_speakers_logged(policy, sink, layout, mask)
        && let Err(error) = policy.set_format(sink, current)
    {
        tracing::warn!(
            error = %format!("{error:#}"),
            "could not reload virtual audio sink format after updating its speaker layout"
        );
    }
}

pub(super) enum ReleaseOutcome {
    None,
    ArmWatch,
    Resolved,
}

pub(super) fn notify_watch_with(
    outcome: ReleaseOutcome,
    arm: impl FnOnce(),
    resolved: impl FnOnce(),
) {
    match outcome {
        ReleaseOutcome::ArmWatch => arm(),
        ReleaseOutcome::Resolved => resolved(),
        ReleaseOutcome::None => {}
    }
}

fn notify_watch(outcome: ReleaseOutcome) {
    notify_watch_with(
        outcome,
        watch::arm_pending_restore,
        watch::notify_restore_resolved,
    );
}

fn cleanup_failed_format_acquire_with<T>(
    active: &Mutex<Option<Active>>,
    setup_guard: std::sync::MutexGuard<'_, ()>,
    restore_fn: impl FnOnce() -> Result<()>,
    mark_audio_off: impl FnOnce() -> Result<()>,
    arm_watch: impl FnOnce(),
    notify_resolved: impl FnOnce(),
    error: anyhow::Error,
) -> Result<T> {
    let active_guard = active.lock().unwrap();
    cleanup_failed_route_acquire_with(
        Some(active_guard),
        setup_guard,
        restore_fn,
        mark_audio_off,
        arm_watch,
        notify_resolved,
        error,
    )
}

fn cleanup_failed_route_acquire_with<T>(
    active_guard: Option<std::sync::MutexGuard<'_, Option<Active>>>,
    setup_guard: std::sync::MutexGuard<'_, ()>,
    restore_fn: impl FnOnce() -> Result<()>,
    mark_audio_off: impl FnOnce() -> Result<()>,
    arm_watch: impl FnOnce(),
    notify_resolved: impl FnOnce(),
    error: anyhow::Error,
) -> Result<T> {
    let restored = restore_fn().is_ok();
    if restored {
        let _ = mark_audio_off();
    }
    // Release `ACTIVE` and `PLAYBACK_SETUP` before notifying the watcher so its immediate
    // recovery pass never bounces off `try_lock()`.
    drop(active_guard);
    drop(setup_guard);
    notify_watch_with(
        if restored {
            ReleaseOutcome::Resolved
        } else {
            ReleaseOutcome::ArmWatch
        },
        arm_watch,
        notify_resolved,
    );
    Err(error)
}

fn release_active_outcome(
    active: &mut Option<Active>,
    id: u64,
    restore_fn: impl FnOnce(&Path) -> Result<()>,
    mark_audio: impl FnOnce(bool) -> Result<()>,
) -> ReleaseOutcome {
    let Some(shared) = active.as_mut() else {
        return ReleaseOutcome::None;
    };
    shared.users -= 1;
    // The sink keeps its layout for the streams still on it.
    shared.channels.remove(&id);
    if shared.users != 0 {
        return ReleaseOutcome::None;
    }
    let outcome = if shared.owns_journal {
        if let Err(error) = restore_fn(&shared.directory) {
            tracing::warn!(%error, "audio defaults could not be restored yet; watching for the previous device to return");
            ReleaseOutcome::ArmWatch
        } else {
            let _ = mark_audio(false);
            ReleaseOutcome::Resolved
        }
    } else {
        ReleaseOutcome::None
    };
    active.take();
    outcome
}

#[cfg(test)]
fn release_active(
    active: &mut Option<Active>,
    id: u64,
    restore_fn: impl FnOnce(&Path) -> Result<()>,
    mark_audio: impl FnOnce(bool) -> Result<()>,
) {
    notify_watch(release_active_outcome(active, id, restore_fn, mark_audio));
}

impl Drop for Route {
    fn drop(&mut self) {
        if self.id == DETACHED {
            return;
        }
        let outcome = {
            let _setup = PLAYBACK_SETUP.lock().unwrap();
            let mut active = ACTIVE.lock().unwrap();
            release_active_outcome(&mut active, self.id, restore, hooks::mark_audio)
        };
        // Notify the watcher after `PLAYBACK_SETUP` and `ACTIVE` are cleared and unlocked so an
        // immediate recovery pass never bounces off `try_lock()` / `active.is_some()`.
        notify_watch(outcome);
    }
}
