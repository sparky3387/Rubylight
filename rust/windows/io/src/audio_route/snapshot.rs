//! Pre-display default snapshotting, playback/recording default merging, and sink selection helpers.

use super::{
    ACTIVE,
    journal::{Journal, originals, pending},
    microphone::microphone_owns_recording,
    policy::{Endpoint, all_endpoints, defaults, defaults_for, endpoints, find, host_owned},
    steam_driver::{STEAM_INSTALL, SteamInstall},
};
use anyhow::{Context, Result, bail};
use butterpollo_config::config::Config;
use std::path::Path;
use windows::Win32::Media::Audio::eCapture;

/// Select the user's pre-stream physical speaker endpoint for couch mirroring, excluding any
/// host-owned virtual speakers or microphone endpoints.
pub fn pre_stream_physical_endpoint(directory: &Path) -> Option<Endpoint> {
    let available = endpoints().ok()?;
    let before = pending(directory)
        .map(|journal| journal.before)
        .unwrap_or_default();
    select_physical_speaker(&available, &before).cloned()
}

pub(crate) fn select_physical_speaker<'a>(
    available: &'a [Endpoint],
    before: &[Option<String>; 3],
) -> Option<&'a Endpoint> {
    let is_physical = |ep: &Endpoint| {
        !ep.virtual_sink
            && !butterpollo_media_policy::audio_defaults::host_owned(&ep.name, &ep.adapter)
    };
    for saved in before.iter().flatten() {
        if let Some(ep) = available
            .iter()
            .find(|ep| ep.id.eq_ignore_ascii_case(saved) && is_physical(ep))
        {
            return Some(ep);
        }
    }
    available
        .iter()
        .find(|ep| ep.default && is_physical(ep))
        .or_else(|| available.iter().find(|ep| is_physical(ep)))
}

/// Pick the fallback playback endpoint when Windows reports no console default (for example on a
/// headless host with only a virtual audio sink active).
pub(crate) fn select_fallback_default(available: &[Endpoint]) -> Option<&Endpoint> {
    available
        .iter()
        .find(|endpoint| endpoint.default)
        .or_else(|| available.iter().find(|endpoint| endpoint.virtual_sink))
}

/// Verify that `sink` is still present in the active playback endpoint list, falling back to an
/// active default for non-virtual auto-capture routes and failing visibly for vanished sinks.
pub(crate) fn verify_active_sink(
    available: &[Endpoint],
    sink: &str,
    virtual_sink: bool,
    auto_capture_sink: bool,
    capture_only: bool,
) -> Result<String> {
    if !capture_only
        && !virtual_sink
        && auto_capture_sink
        && let Some(default) = available.iter().find(|ep| ep.default)
    {
        return Ok(default.id.clone());
    }
    if available.iter().any(|ep| ep.id.eq_ignore_ascii_case(sink)) {
        return Ok(sink.to_owned());
    }
    if !virtual_sink
        && !capture_only
        && let Some(default) = available.iter().find(|ep| ep.default)
    {
        return Ok(default.id.clone());
    }
    bail!("active audio capture endpoint is no longer available")
}

/// Pre-display audio defaults captured before display preparation can disable
/// physical HDMI/DisplayPort monitors and cause Windows to fall back to Steam
/// Streaming Speakers or another output before `Route::acquire` runs (#217).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreDisplayDefaults {
    pub playback: [Option<String>; 3],
    pub capture: [Option<String>; 3],
}

/// Snapshot the user's non-host playback and recording defaults before display
/// preparation runs. Returns `None` when an audio route is already active or
/// audio queries are unavailable.
pub fn snapshot_before_display(directory: &Path) -> Option<PreDisplayDefaults> {
    let active = ACTIVE.lock().unwrap();
    if active.is_some() {
        return None;
    }
    drop(active);
    let _com = crate::os_helpers::ComGuard::new().ok()?;
    let pending = pending(directory);
    let install = STEAM_INSTALL.lock().unwrap();
    let all = all_endpoints();
    let owned = |id: &str| host_owned(&all, id);
    let playback = defaults()
        .map(|current| snapshot_defaults(current, pending.as_ref(), &all, install.as_ref()))
        .unwrap_or_default();
    let capture = if microphone_owns_recording(directory) {
        Default::default()
    } else {
        defaults_for(eCapture)
            .map(|current| {
                butterpollo_media_policy::audio_defaults::recording_targets(
                    butterpollo_media_policy::audio_defaults::with_pending(
                        current,
                        pending.as_ref().map(|journal| &journal.capture_before),
                        owned,
                    ),
                    owned,
                )
            })
            .unwrap_or_default()
    };
    Some(PreDisplayDefaults { playback, capture })
}

/// Prefer non-host defaults captured before display preparation over whatever
/// Windows fell back to after an exclusive virtual display disconnected a
/// physical HDMI/DisplayPort monitor.
pub(super) fn prefer_pre_display(
    current: [Option<String>; 3],
    pre_display: Option<&[Option<String>; 3]>,
) -> [Option<String>; 3] {
    let Some(pre) = pre_display else {
        return current;
    };
    std::array::from_fn(|i| pre[i].clone().or_else(|| current[i].clone()))
}

/// Seed `journal.capture_before` from any unfinished recovery journal before
/// `apply_virtual_format` writes `audio-recovery.json`, unless the client
/// microphone route currently owns recording restoration.
pub(super) fn seed_capture_before(
    pending_before: Option<&Journal>,
    mic_owns_recording: bool,
) -> [Option<String>; 3] {
    if mic_owns_recording {
        Default::default()
    } else {
        pending_before
            .map(|j| j.capture_before.clone())
            .unwrap_or_default()
    }
}

/// Merge live Windows recording defaults with any pending recovery snapshot
/// (falling back to `pending_before` if needed) and `pre_display` capture defaults.
pub(super) fn merge_capture_before(
    all: &[Endpoint],
    current_capture: [Option<String>; 3],
    pending_now: Option<&Journal>,
    pending_before: Option<&Journal>,
    pre_display_capture: Option<&[Option<String>; 3]>,
) -> [Option<String>; 3] {
    let owned = |id: &str| host_owned(all, id);
    let pending_capture = pending_now
        .map(|j| &j.capture_before)
        .filter(|c| c.iter().any(Option::is_some))
        .or_else(|| {
            pending_before
                .map(|j| &j.capture_before)
                .filter(|c| c.iter().any(Option::is_some))
        });
    prefer_pre_display(
        butterpollo_media_policy::audio_defaults::recording_targets(
            butterpollo_media_policy::audio_defaults::with_pending(
                current_capture,
                pending_capture,
                owned,
            ),
            owned,
        ),
        pre_display_capture,
    )
}

/// The defaults a stream must put back: what Windows shows, with roles a pending
/// restore or a running install moved read from their snapshots.
pub(super) fn snapshot_defaults(
    current: [Option<String>; 3],
    pending: Option<&Journal>,
    all: &[Endpoint],
    install: Option<&SteamInstall>,
) -> [Option<String>; 3] {
    let owned = |id: &str| host_owned(all, id);
    let current = originals(current, pending, owned);
    // An install that is running can move a role to a host endpoint before it
    // puts the user's back: a stream must journal the user's device, not the
    // moved endpoint.
    let current = match install {
        Some(SteamInstall::Installing { before, .. } | SteamInstall::Unrestored { before, .. }) => {
            butterpollo_media_policy::audio_defaults::with_pending(current, Some(before), owned)
        }
        _ => current,
    };
    butterpollo_media_policy::audio_defaults::restore_targets(&current, owned)
}

pub(super) fn virtual_sink_warning(
    host_audio: bool,
    capture_only: bool,
    virtual_sink: bool,
) -> Option<&'static str> {
    (!host_audio && !capture_only && !virtual_sink).then_some("Virtual audio sink unavailable; capturing a physical playback device. Sound may play on the host and surround channels may be lost. Select an installed virtual sink in Audio settings or enable host audio intentionally.")
}

pub(super) fn desired_capture_only(config: &Config, host_audio: bool) -> bool {
    config.boolean("audio_sink_capture_only", false)
        && !config.get("audio_sink", "").is_empty()
        && (host_audio || config.get("virtual_sink", "").is_empty())
}

pub(super) fn desired_sink_name(config: &Config, host_audio: bool) -> &str {
    if host_audio {
        config.get("audio_sink", "")
    } else {
        let virtual_sink = config.get("virtual_sink", "");
        if virtual_sink.is_empty() {
            config.get("audio_sink", "")
        } else {
            virtual_sink
        }
    }
}

/// Picks a disabled virtual audio sink to temporarily re-enable for a stream when no
/// matching active virtual sink is available (`!host_audio && !capture_only`, #322).
///
/// Whether `active` already contains the virtual sink `config` would use, so
/// callers can skip enumerating disabled endpoints.
pub(super) fn has_active_virtual_sink(active: &[Endpoint], config: &Config) -> bool {
    let configured = config.get("virtual_sink", "").trim();
    if !configured.is_empty() {
        find(active, configured).is_some()
    } else {
        active.iter().any(|endpoint| endpoint.virtual_sink)
    }
}

/// If the user explicitly configured `virtual_sink`, looks up that endpoint in `disabled`
/// only when it is missing from `active`. Otherwise looks for a disabled host virtual sink
/// (`endpoint.virtual_sink`, e.g. Steam Streaming Speakers disabled for SoundSwitch) only
/// when no active virtual sink is present.
pub(super) fn disabled_virtual_sink_candidate<'a>(
    active: &[Endpoint],
    disabled: &'a [Endpoint],
    config: &Config,
) -> Option<&'a Endpoint> {
    let configured = config.get("virtual_sink", "").trim();
    if !configured.is_empty() {
        if find(active, configured).is_some() {
            return None;
        }
        return find(disabled, configured);
    }
    if active.iter().any(|endpoint| endpoint.virtual_sink) {
        return None;
    }
    disabled.iter().find(|endpoint| endpoint.virtual_sink)
}

/// Picks `(selected, default, managed_virtual)` for `Route::acquire`.
/// When `host_audio` is true, `virtual_sink` is ignored so sound stays on the
/// PC's speakers (`audio_sink`, or the Windows default playback endpoint — falling
/// back to a physical speaker if Windows was left on a host-owned virtual sink)
/// with `managed_virtual = false`.
pub(super) fn select_acquire_sink<'a>(
    available: &'a [Endpoint],
    config: &Config,
    host_audio: bool,
    capture_only: bool,
    before: &[Option<String>; 3],
) -> Result<(&'a Endpoint, &'a Endpoint, bool)> {
    let default = select_fallback_default(available).context("no default playback endpoint")?;
    if capture_only {
        let configured = config.get("audio_sink", "");
        let selected = find(available, configured)
            .context("configured capture-only audio sink is unavailable")?;
        return Ok((selected, default, selected.virtual_sink));
    }
    if host_audio {
        let configured = config.get("audio_sink", "");
        let selected = if configured.is_empty() {
            if default.virtual_sink
                || butterpollo_media_policy::audio_defaults::host_owned(
                    &default.name,
                    &default.adapter,
                )
            {
                select_physical_speaker(available, before).unwrap_or(default)
            } else {
                default
            }
        } else {
            find(available, configured).context("configured audio sink is unavailable")?
        };
        return Ok((selected, default, false));
    }
    let virtual_sink = config.get("virtual_sink", "");
    let selected = if !virtual_sink.is_empty() {
        find(available, virtual_sink).context("configured virtual audio sink is unavailable")?
    } else {
        available
            .iter()
            .find(|endpoint| endpoint.virtual_sink)
            .or_else(|| find(available, config.get("audio_sink", "")))
            .unwrap_or(default)
    };
    let managed_virtual = selected.virtual_sink || !virtual_sink.is_empty();
    Ok((selected, default, managed_virtual))
}
