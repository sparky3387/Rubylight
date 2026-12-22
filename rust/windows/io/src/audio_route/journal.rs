//! Crash-safe `audio-recovery.json` persistence and Windows audio defaults/format restoration.

use super::{
    microphone::{MICROPHONE_ACTIVE, microphone_owns_recording, microphone_owns_recording_with},
    policy::{
        Endpoint, Policy, ROLES, SpeakerLayout, all_endpoints, defaults_for, device_name,
        device_names, endpoints_for, host_owned,
    },
};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};
use windows::Win32::Media::Audio::*;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct FormatChange {
    pub(super) id: String,
    pub(super) before: Vec<u8>,
    pub(super) applied: Vec<u8>,
    /// The endpoint's exact `PhysicalSpeakers` and `FullRangeSpeakers` prior to mutation (#299),
    /// restored verbatim on rejection or non-virtual format recovery.
    #[serde(default)]
    pub(super) speakers_before: Option<SpeakerLayout>,
    /// Set when a rejected format attempt mutated speakers and failed to roll them back; cleared
    /// only once `restore_speaker_layout` succeeds so host-owned virtual sinks never discard
    /// failed rejection speaker rollbacks during teardown (#299).
    #[serde(default)]
    pub(super) speaker_rollback_pending: bool,
}

impl FormatChange {
    /// Whether this entry still carries an unfinished speaker or mix-format recovery
    /// (`speakers_before.is_some()`, `speaker_rollback_pending`, or `before != applied`).
    pub(super) fn has_pending_recovery(&self) -> bool {
        self.speakers_before.is_some()
            || self.speaker_rollback_pending
            || self.before != self.applied
    }

    /// Merges a chronologically newer `FormatChange` for the same endpoint into `self`,
    /// preserving the earliest `before` and `speakers_before`, updating `applied` when
    /// non-empty, and ORing `speaker_rollback_pending` (#299).
    pub(super) fn merge_newer(&mut self, newer: &Self) {
        if !newer.applied.is_empty() {
            self.applied = newer.applied.clone();
        }
        if self.speakers_before.is_none() {
            self.speakers_before = newer.speakers_before;
        }
        self.speaker_rollback_pending |= newer.speaker_rollback_pending;
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Journal {
    pub(super) before: [Option<String>; 3],
    pub(super) applied: String,
    pub(super) format: Option<FormatChange>,
    /// Unfinished format/speaker recoveries from previously targeted endpoints that must
    /// stay pending when a managed reacquisition negotiates a different endpoint (#299).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) retired_formats: Vec<FormatChange>,
    /// The recording defaults at stream start, put back for roles that a host
    /// endpoint (Steam Streaming Microphone) took during the stream.
    #[serde(default)]
    pub(super) capture_before: [Option<String>; 3],
    /// A virtual playback endpoint that was disabled (`DEVICE_STATE_DISABLED`,
    /// e.g. via SoundSwitch or Windows Sound settings) before the stream and
    /// temporarily re-enabled so game audio stays off the host PC speakers (#322).
    #[serde(default)]
    pub(super) reenabled_endpoint: Option<String>,
    /// Whether the pre-enable snapshot verified zero active playback endpoints existed before
    /// temporarily re-enabling `reenabled_endpoint` (verified headless PC baseline, #322).
    #[serde(default)]
    pub(super) had_no_playback_endpoints: bool,
}

impl Journal {
    pub(super) fn pending(&self) -> bool {
        !self.applied.is_empty()
            || self.format.is_some()
            || !self.retired_formats.is_empty()
            || self.capture_before.iter().any(Option::is_some)
            || self.reenabled_endpoint.is_some()
    }
}

/// Leaf mutex protecting `audio-recovery.json` read-modify-write against concurrent route setup
/// and microphone acquisition when [`super::ACTIVE`] is temporarily released.
static JOURNAL_FILE: Mutex<()> = Mutex::new(());

pub(super) fn path(directory: &Path) -> PathBuf {
    directory.join("audio-recovery.json")
}

pub(super) fn save(directory: &Path, journal: &Journal) -> Result<()> {
    save_with(&JOURNAL_FILE, &MICROPHONE_ACTIVE, directory, journal)
}

pub(super) fn save_with(
    journal_file: &Mutex<()>,
    mic_active: &std::sync::atomic::AtomicBool,
    directory: &Path,
    journal: &Journal,
) -> Result<()> {
    let _guard = journal_file.lock().unwrap();
    if journal.capture_before.iter().any(Option::is_some)
        && microphone_owns_recording_with(mic_active, directory)
    {
        let mut sanitized = journal.clone();
        sanitized.capture_before = Default::default();
        return butterpollo_session::state::write_json(&path(directory), &sanitized);
    }
    butterpollo_session::state::write_json(&path(directory), journal)
}

pub(super) fn read_journal(directory: &Path) -> Result<Journal> {
    read_journal_with(&JOURNAL_FILE, directory)
}

fn read_journal_with(journal_file: &Mutex<()>, directory: &Path) -> Result<Journal> {
    let bytes = {
        let _guard = journal_file.lock().unwrap();
        std::fs::read(path(directory))?
    };
    Ok(serde_json::from_slice(&bytes)?)
}

pub(super) fn clear_pending_capture_before(directory: &Path) -> Result<()> {
    let _guard = JOURNAL_FILE.lock().unwrap();
    let file = path(directory);
    let Ok(bytes) = std::fs::read(&file) else {
        return Ok(());
    };
    let Ok(mut journal) = serde_json::from_slice::<Journal>(&bytes) else {
        return Ok(());
    };
    if journal.pending() && journal.capture_before.iter().any(Option::is_some) {
        journal.capture_before = Default::default();
        butterpollo_session::state::write_json(&file, &journal)?;
    }
    Ok(())
}

pub(super) trait RestoreBackend {
    fn defaults_for(&self, flow: EDataFlow) -> Result<[Option<String>; 3]>;
    fn set_default(&self, id: &str, role: ERole) -> Result<()>;
    fn format(&self, id: &str) -> Result<Vec<u8>>;
    fn set_format(&self, id: &str, format: &[u8]) -> Result<()>;
    fn speaker_layout(&self, _id: &str) -> Result<SpeakerLayout> {
        Ok(SpeakerLayout::default())
    }
    fn restore_speaker_layout(&self, _id: &str, _layout: SpeakerLayout) -> Result<()> {
        Ok(())
    }
    fn set_visibility(&self, _id: &str, _visible: bool) -> Result<()> {
        Ok(())
    }
    /// Active playback (`eRender`, `DEVICE_STATE_ACTIVE`) endpoints; fails closed on error so
    /// recovery never treats an enumeration failure as a verified headless baseline (#322).
    fn active_playback_endpoints(&self) -> Result<Vec<Endpoint>> {
        bail!("active playback endpoint enumeration unavailable")
    }
}

struct HostRestoreBackend(Policy);

impl RestoreBackend for HostRestoreBackend {
    fn defaults_for(&self, flow: EDataFlow) -> Result<[Option<String>; 3]> {
        defaults_for(flow)
    }
    fn set_default(&self, id: &str, role: ERole) -> Result<()> {
        self.0.set_default(id, role)
    }
    fn format(&self, id: &str) -> Result<Vec<u8>> {
        self.0.format(id)
    }
    fn set_format(&self, id: &str, format: &[u8]) -> Result<()> {
        self.0.set_format(id, format)
    }
    fn speaker_layout(&self, id: &str) -> Result<SpeakerLayout> {
        self.0.speaker_layout(id)
    }
    fn restore_speaker_layout(&self, id: &str, layout: SpeakerLayout) -> Result<()> {
        self.0.restore_speaker_layout(id, layout)
    }
    fn set_visibility(&self, id: &str, visible: bool) -> Result<()> {
        self.0.set_visibility(id, visible)
    }
    fn active_playback_endpoints(&self) -> Result<Vec<Endpoint>> {
        endpoints_for(eRender)
    }
}

pub(super) fn restore(directory: &Path) -> Result<()> {
    restore_inner_report(directory, false).0
}

pub(super) fn restore_inner_report(directory: &Path, quiet_retry: bool) -> (Result<()>, bool) {
    let file = path(directory);
    if !file.exists() {
        return (Ok(()), false);
    }
    // Check the journal before initializing COM and enumerating every playback
    // and recording endpoint: `restore()` clears the file to `Journal::default()`
    // rather than deleting it, so `!file.exists()` is false after the first stream.
    match read_journal_with(&JOURNAL_FILE, directory) {
        Ok(journal) if !journal.pending() => return (Ok(()), false),
        Ok(_) => {}
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return (Ok(()), false);
        }
        Err(error) => return (Err(error), false),
    }
    let _com = match crate::os_helpers::ComGuard::new() {
        Ok(com) => com,
        Err(error) => return (Err(error), false),
    };
    let policy = match Policy::new() {
        Ok(policy) => policy,
        Err(error) => return (Err(error), false),
    };
    let all = all_endpoints();
    restore_with_logging_lock_report(
        &JOURNAL_FILE,
        directory,
        &all,
        microphone_owns_recording(directory),
        &HostRestoreBackend(policy),
        quiet_retry,
    )
}

#[cfg(test)]
pub(super) fn restore_with(
    directory: &Path,
    all: &[Endpoint],
    mic_owns_recording: bool,
    backend: &dyn RestoreBackend,
) -> Result<()> {
    restore_with_logging_lock(
        &JOURNAL_FILE,
        directory,
        all,
        mic_owns_recording,
        backend,
        false,
    )
}

#[cfg(test)]
pub(super) fn restore_with_logging_lock(
    journal_file: &Mutex<()>,
    directory: &Path,
    all: &[Endpoint],
    mic_owns_recording: bool,
    backend: &dyn RestoreBackend,
    quiet_retry: bool,
) -> Result<()> {
    restore_with_logging_lock_report(
        journal_file,
        directory,
        all,
        mic_owns_recording,
        backend,
        quiet_retry,
    )
    .0
}

/// Restores `format.speakers_before` without changing the endpoint's mix format. Returns `true`
/// when no speaker restoration remains (already absent, already matching, or restored cleanly),
/// and `false` when deferred or failed (populating `failed` so the journal stays pending).
fn restore_speakers_only(
    all: &[Endpoint],
    backend: &dyn RestoreBackend,
    format: &FormatChange,
    playback_failed: bool,
    playback_after: Option<&[Option<String>; 3]>,
    quiet_retry: bool,
    failed: &mut Option<anyhow::Error>,
) -> bool {
    let Some(speakers_before) = format.speakers_before else {
        return true;
    };
    match backend.speaker_layout(&format.id) {
        Ok(layout) if layout == speakers_before => true,
        Ok(_) => {
            let still_default = playback_failed
                && playback_after.is_none_or(|defaults| {
                    defaults
                        .iter()
                        .flatten()
                        .any(|id| id.eq_ignore_ascii_case(&format.id))
                });
            if still_default {
                if quiet_retry {
                    tracing::debug!(
                        device = %device_name(all, Some(&format.id)),
                        "deferring audio speaker layout restore while endpoint is still an active default"
                    );
                } else {
                    tracing::info!(
                        device = %device_name(all, Some(&format.id)),
                        "deferring audio speaker layout restore while endpoint is still an active default"
                    );
                }
                failed.get_or_insert_with(|| {
                    anyhow::anyhow!(
                        "deferred audio speaker layout restore while endpoint is still an active default"
                    )
                });
                false
            } else {
                match backend.restore_speaker_layout(&format.id, speakers_before) {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::warn!(
                            device = %device_name(all, Some(&format.id)),
                            error = %format!("{error:#}"),
                            "could not restore audio sink speaker layout during recovery"
                        );
                        failed.get_or_insert(error.context("restoring audio sink speaker layout"));
                        false
                    }
                }
            }
        }
        Err(error) => {
            tracing::warn!(
                device = %device_name(all, Some(&format.id)),
                error = %format!("{error:#}"),
                "could not read audio sink speaker layout during recovery"
            );
            failed.get_or_insert(error.context("reading audio sink speaker layout"));
            false
        }
    }
}

/// Restores one journaled `FormatChange` (format and/or speaker layout). Returns `true`
/// when the entry is completely resolved and may be cleared from the journal, and `false`
/// when it must remain pending for a future retry (recording the reason in `failed`).
#[allow(clippy::too_many_arguments)]
fn restore_format_entry(
    all: &[Endpoint],
    backend: &dyn RestoreBackend,
    format: &FormatChange,
    playback_failed: bool,
    playback_after: Option<&[Option<String>; 3]>,
    quiet_retry: bool,
    failed: &mut Option<anyhow::Error>,
) -> bool {
    let is_virtual = all.iter().any(|endpoint| {
        endpoint.id.eq_ignore_ascii_case(&format.id)
            && (endpoint.virtual_sink
                || butterpollo_media_policy::audio_defaults::host_owned(
                    &endpoint.name,
                    &endpoint.adapter,
                ))
    });
    if is_virtual && !format.speaker_rollback_pending {
        // Host-owned virtual sinks (e.g. Steam Streaming Speakers) stay idle once
        // Windows defaults return to the user's real speakers. Keeping their 48 kHz
        // mix format avoids the ~2 s `IPolicyConfig::SetDeviceFormat` stall on
        // teardown and lets the next launch hit the <1 ms format-match fast path.
        tracing::debug!(
            device = %device_name(all, Some(&format.id)),
            "retaining 48 kHz mix format on host-owned virtual sink across teardown"
        );
        return true;
    }
    if is_virtual {
        // A rejected format attempt left a pending speaker-layout rollback on this
        // host-owned virtual sink: restore `speakers_before` verbatim while retaining
        // the sink's mix format, and clear the entry only once speaker recovery
        // succeeds (#299).
        return restore_speakers_only(
            all,
            backend,
            format,
            playback_failed,
            playback_after,
            quiet_retry,
            failed,
        );
    }
    match backend.format(&format.id) {
        Ok(current) if current == format.before => {
            // Already in the original format (including when before == applied):
            // skip set_format so Windows does not emit property-change notifications,
            // while still restoring any recorded pre-mutation speaker layout
            // independently of format equality (#299).
            restore_speakers_only(
                all,
                backend,
                format,
                playback_failed,
                playback_after,
                quiet_retry,
                failed,
            )
        }
        Ok(current) if current == format.applied => {
            // Never reformat an endpoint that is still an active default playback
            // device because restoring the previous speakers failed (e.g. HDMI TV off
            // while a game is still running on the sink): changing the mix format
            // invalidates running games' WASAPI clients (#226). When no playback
            // default restore failed (e.g. a headless PC, a custom virtual sink that
            // was already default, or a role that had no prior default), restore the
            // saved format immediately so the journal clears cleanly.
            let still_default = playback_failed
                && playback_after.is_none_or(|defaults| {
                    defaults
                        .iter()
                        .flatten()
                        .any(|id| id.eq_ignore_ascii_case(&format.id))
                });
            if still_default {
                if quiet_retry {
                    tracing::debug!(
                        device = %device_name(all, Some(&format.id)),
                        "deferring audio format restore while endpoint is still an active default"
                    );
                } else {
                    tracing::info!(
                        device = %device_name(all, Some(&format.id)),
                        "deferring audio format restore while endpoint is still an active default"
                    );
                }
                failed.get_or_insert_with(|| {
                    anyhow::anyhow!(
                        "deferred audio format restore while endpoint is still an active default"
                    )
                });
                false
            } else {
                let mut speakers_restored = true;
                if let Some(speakers_before) = format.speakers_before
                    && let Err(error) = backend.restore_speaker_layout(&format.id, speakers_before)
                {
                    speakers_restored = false;
                    tracing::warn!(
                        device = %device_name(all, Some(&format.id)),
                        error = %format!("{error:#}"),
                        "could not restore audio sink speaker layout during format recovery"
                    );
                    failed.get_or_insert(error.context("restoring audio sink speaker layout"));
                }
                match backend.set_format(&format.id, &format.before) {
                    Ok(()) if speakers_restored => true,
                    Ok(()) => {
                        // Mix format returned to `before`, but speaker layout rollback
                        // failed: keep the entry pending so retries restore
                        // `speakers_before` once the property store succeeds.
                        false
                    }
                    Err(error) => {
                        failed.get_or_insert(error);
                        false
                    }
                }
            }
        }
        Ok(_) => {
            // Format was changed externally away from what this host applied; leave it
            // untouched and stop tracking format restore on retries.
            true
        }
        Err(error) => {
            failed.get_or_insert(error);
            false
        }
    }
}

fn restore_with_logging_lock_report(
    journal_file: &Mutex<()>,
    directory: &Path,
    all: &[Endpoint],
    mic_owns_recording: bool,
    backend: &dyn RestoreBackend,
    quiet_retry: bool,
) -> (Result<()>, bool) {
    let mut journal = match read_journal_with(journal_file, directory) {
        Ok(journal) => journal,
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return (Ok(()), false);
        }
        Err(error) => return (Err(error), false),
    };
    if !journal.pending() {
        return (Ok(()), false);
    }
    // A role on the endpoint this host set, or on a Steam endpoint, goes back to
    // the user's device. A Steam endpoint is never restored to. (`applied` is
    // the user's own device when the stream plays on the host, so it only
    // marks the roles to switch.)
    let steam = |id: &str| host_owned(all, id);
    let switchable = |id: &str| {
        id.eq_ignore_ascii_case(&journal.applied)
            || journal
                .reenabled_endpoint
                .as_deref()
                .is_some_and(|reenabled| id.eq_ignore_ascii_case(reenabled))
            || host_owned(all, id)
    };
    // Every role and the format are tried: one device that is unavailable
    // (Bluetooth off, a TV's audio not back yet) must not leave the others.
    // Windows' IPolicyConfig::SetDefaultEndpoint can also return S_OK while
    // silently ignoring an unplugged/powered-off HDMI endpoint, leaving the
    // role on Steam Streaming Speakers (issue #200). Reading back the defaults
    // catches that so the journal stays pending until the endpoint returns or
    // the user selects another non-host device.
    let mut failed = None;
    let mut playback_failed = false;
    let mut restored = 0;
    let mut called_set_default = false;
    let mut playback_after: Option<[Option<String>; 3]> = None;
    for (flow, direction, saved) in [
        (eRender, "playback", &journal.before),
        (eCapture, "recording", &journal.capture_before),
    ] {
        if flow == eCapture && mic_owns_recording {
            continue;
        }
        let current = match backend.defaults_for(flow) {
            Ok(current) => current,
            Err(error) => {
                if flow == eRender {
                    playback_failed = true;
                }
                failed.get_or_insert(error);
                continue;
            }
        };
        let targets = butterpollo_media_policy::audio_defaults::restore_targets(saved, steam);
        let mut attempted = Vec::new();
        for (index, target) in
            butterpollo_media_policy::audio_defaults::switches(&current, &targets, switchable)
        {
            let role = butterpollo_media_policy::audio_defaults::ROLE_NAMES[index];
            // An empty enumeration is a failed one, not proof every device
            // is absent: only skip when endpoints were actually listed.
            if !all.is_empty()
                && !all
                    .iter()
                    .any(|endpoint| endpoint.id.eq_ignore_ascii_case(&target))
            {
                // The saved device is not present (powered off or disabled; `all` holds only
                // active endpoints): don't call SetDefaultEndpoint for it. Windows fires
                // default-change notifications for the attempt even though nothing changes,
                // and the restore watcher would retry every debounce (250 ms) forever,
                // spamming default-device changes while the host runs (#259). The journal
                // stays pending; the endpoint's return (or the safety poll) retries it.
                if flow == eRender {
                    playback_failed = true;
                }
                failed.get_or_insert_with(|| {
                    anyhow::anyhow!(
                        "audio default ({direction} {role}) still waiting for its device to return"
                    )
                });
                continue;
            }
            called_set_default = true;
            match backend.set_default(&target, ROLES[index]) {
                Ok(()) => attempted.push((index, target)),
                Err(error) => {
                    if quiet_retry {
                        tracing::debug!(
                            direction,
                            role,
                            device = %device_name(all, Some(&target)),
                            error = %format!("{error:#}"),
                            "audio default could not be restored yet"
                        );
                    } else {
                        tracing::warn!(
                            direction,
                            role,
                            device = %device_name(all, Some(&target)),
                            error = %format!("{error:#}"),
                            "audio default could not be restored"
                        );
                    }
                    if flow == eRender {
                        playback_failed = true;
                    }
                    failed.get_or_insert(error.context("restoring the previous audio endpoint"));
                }
            }
        }
        if !attempted.is_empty() {
            match backend.defaults_for(flow) {
                Ok(after) => {
                    for (index, target) in attempted {
                        let role = butterpollo_media_policy::audio_defaults::ROLE_NAMES[index];
                        let actual = after[index].as_deref();
                        if actual.is_none() || actual.is_some_and(switchable) {
                            if quiet_retry {
                                tracing::debug!(
                                    direction,
                                    role,
                                    target = %device_name(all, Some(&target)),
                                    actual = %device_name(all, actual),
                                    "Windows kept the host audio endpoint after restore; still waiting for the previous device"
                                );
                            } else {
                                tracing::warn!(
                                    direction,
                                    role,
                                    target = %device_name(all, Some(&target)),
                                    actual = %device_name(all, actual),
                                    "Windows kept the host audio endpoint after restore; will retry when the previous device becomes active"
                                );
                            }
                            if flow == eRender {
                                playback_failed = true;
                            }
                            failed.get_or_insert_with(|| {
                                anyhow::anyhow!(
                                    "Windows kept the host audio endpoint ({direction} {role}) after restore"
                                )
                            });
                        } else {
                            restored += 1;
                            tracing::info!(
                                direction,
                                role,
                                device = %device_name(all, actual),
                                from = %device_name(all, current[index].as_deref()),
                                "audio default restored"
                            );
                        }
                    }
                    if flow == eRender {
                        playback_after = Some(after);
                    }
                }
                Err(error) => {
                    if quiet_retry {
                        tracing::debug!(
                            direction,
                            error = %format!("{error:#}"),
                            "could not verify restored audio defaults"
                        );
                    } else {
                        tracing::warn!(
                            direction,
                            error = %format!("{error:#}"),
                            "could not verify restored audio defaults"
                        );
                    }
                    if flow == eRender {
                        playback_failed = true;
                    }
                    failed.get_or_insert(error.context("verifying restored audio defaults"));
                }
            }
        } else if flow == eRender {
            playback_after = Some(current);
        }
    }
    let mut journal_dirty = false;
    if let Some(format) = &journal.format
        && restore_format_entry(
            all,
            backend,
            format,
            playback_failed,
            playback_after.as_ref(),
            quiet_retry,
            &mut failed,
        )
    {
        journal.format = None;
        journal_dirty = true;
    }
    if !journal.retired_formats.is_empty() {
        let mut remaining = Vec::with_capacity(journal.retired_formats.len());
        for format in journal.retired_formats.drain(..) {
            if restore_format_entry(
                all,
                backend,
                &format,
                playback_failed,
                playback_after.as_ref(),
                quiet_retry,
                &mut failed,
            ) {
                journal_dirty = true;
            } else {
                remaining.push(format);
            }
        }
        journal.retired_formats = remaining;
    }
    if let Some(reenabled) = journal.reenabled_endpoint.clone() {
        let still_default = playback_failed
            || playback_after.as_ref().is_none_or(|defaults| {
                defaults
                    .iter()
                    .flatten()
                    .any(|id| id.eq_ignore_ascii_case(&reenabled))
            });
        // On a verified headless PC (`had_no_playback_endpoints` recorded when pre-enable
        // enumeration verified zero active playback endpoints and no saved physical defaults),
        // Windows keeps the temporarily re-enabled sink as default until it is disabled again.
        // Allow disabling it directly when a fresh `eRender` enumeration confirms it is still
        // the sole active playback endpoint and no playback default restore failed (#322).
        let has_saved_playback_targets =
            butterpollo_media_policy::audio_defaults::restore_targets(&journal.before, |id| {
                steam(id) || id.eq_ignore_ascii_case(&reenabled)
            })
            .iter()
            .any(Option::is_some);
        let headless_sole_endpoint = !playback_failed
            && journal.had_no_playback_endpoints
            && !has_saved_playback_targets
            && backend.active_playback_endpoints().is_ok_and(|playback| {
                playback.len() == 1 && playback[0].id.eq_ignore_ascii_case(&reenabled)
            });
        if still_default && !headless_sole_endpoint {
            if quiet_retry {
                tracing::debug!(
                    device = %device_name(all, Some(&reenabled)),
                    "deferring virtual audio sink re-disable while endpoint is still an active default"
                );
            } else {
                tracing::info!(
                    device = %device_name(all, Some(&reenabled)),
                    "deferring virtual audio sink re-disable while endpoint is still an active default"
                );
            }
            failed.get_or_insert_with(|| {
                anyhow::anyhow!(
                    "deferred virtual audio sink re-disable while endpoint is still an active default"
                )
            });
        } else {
            match backend.set_visibility(&reenabled, false) {
                Ok(()) => {
                    tracing::info!(
                        device = %device_name(all, Some(&reenabled)),
                        headless = headless_sole_endpoint,
                        "re-disabled virtual audio sink that was disabled before the stream"
                    );
                    journal.reenabled_endpoint = None;
                    journal.had_no_playback_endpoints = false;
                    journal_dirty = true;
                }
                Err(error) => {
                    if quiet_retry {
                        tracing::debug!(
                            device = %device_name(all, Some(&reenabled)),
                            error = %format!("{error:#}"),
                            "could not re-disable virtual audio sink yet"
                        );
                    } else {
                        tracing::warn!(
                            device = %device_name(all, Some(&reenabled)),
                            error = %format!("{error:#}"),
                            "could not re-disable virtual audio sink"
                        );
                    }
                    failed.get_or_insert(error.context("re-disabling virtual audio sink"));
                }
            }
        }
    }
    if !quiet_retry || restored > 0 || failed.is_none() {
        let playback = backend
            .defaults_for(eRender)
            .map(|d| device_names(all, &d))
            .unwrap_or_default();
        let recording = backend
            .defaults_for(eCapture)
            .map(|d| device_names(all, &d))
            .unwrap_or_default();
        tracing::info!(
            restored,
            playback = %playback,
            recording = %recording,
            "audio defaults after the stream (console | multimedia | communications)"
        );
    }
    if let Some(error) = failed {
        if journal_dirty && let Err(save_error) = save(directory, &journal) {
            tracing::warn!(
                error = %format!("{save_error:#}"),
                "could not persist updated audio recovery journal"
            );
        }
        return (Err(error), called_set_default);
    }
    (save(directory, &Journal::default()), called_set_default)
}

/// Whether a playback audio restore journal is currently pending on disk.
pub(super) fn has_pending_playback(directory: &Path) -> bool {
    pending(directory).is_some()
}

/// The journal of a restore that has not completed yet, if any.
pub(super) fn pending(directory: &Path) -> Option<Journal> {
    let bytes = {
        let _guard = JOURNAL_FILE.lock().unwrap();
        std::fs::read(path(directory)).ok()?
    };
    let journal: Journal = serde_json::from_slice(&bytes).ok()?;
    journal.pending().then_some(journal)
}

/// Records an unfinished `FormatChange` in `retired`, deduplicated case-insensitively by
/// endpoint `id` while preserving the earliest `before` / `speakers_before`, updating
/// `applied` to the latest applied format, and ORing `speaker_rollback_pending` (#299).
/// No-op entries without pending recovery are ignored.
pub(super) fn push_retired_format(retired: &mut Vec<FormatChange>, incoming: FormatChange) {
    if !incoming.has_pending_recovery() {
        return;
    }
    if let Some(index) = retired
        .iter()
        .position(|existing| existing.id.eq_ignore_ascii_case(&incoming.id))
    {
        retired[index].merge_newer(&incoming);
        if !retired[index].has_pending_recovery() {
            retired.remove(index);
        }
    } else {
        retired.push(incoming);
    }
}

/// Partitions `retired` (older) and `active` (newer) into a single merged `FormatChange`
/// matching `selected_id` (if any) and deduplicated pending recoveries for all other endpoints.
pub(super) fn partition_pending_formats(
    retired: &[FormatChange],
    active: Option<&FormatChange>,
    selected_id: &str,
) -> (Option<FormatChange>, Vec<FormatChange>) {
    let mut for_selected: Option<FormatChange> = None;
    let mut others: Vec<FormatChange> = Vec::new();
    for entry in retired.iter().chain(active.iter().copied()) {
        if entry.id.eq_ignore_ascii_case(selected_id) {
            if let Some(existing) = for_selected.as_mut() {
                existing.merge_newer(entry);
            } else {
                for_selected = Some(entry.clone());
            }
        } else {
            push_retired_format(&mut others, entry.clone());
        }
    }
    (for_selected, others)
}

fn inherit_format_change(
    format: &FormatChange,
    selected_id: &str,
    current: &[u8],
) -> Option<FormatChange> {
    if !format.id.eq_ignore_ascii_case(selected_id) {
        return None;
    }
    let matches_applied = format.applied == current;
    let matches_before_with_speakers = format.before == current
        && (format.speakers_before.is_some() || format.speaker_rollback_pending);
    if !matches_applied && !matches_before_with_speakers {
        return None;
    }
    let mut inherited = format.clone();
    if inherited.applied != current {
        inherited.applied = current.to_vec();
    }
    Some(inherited)
}

/// Inherits a pending `FormatChange` on `selected_id` across reconnects (searching both
/// `format` and `retired_formats`) when the sink still holds the format this host applied
/// (`applied == current`), or when the format has already returned to `before` while a
/// `speakers_before` / `speaker_rollback_pending` recovery is still pending (#299).
#[cfg(test)]
pub(super) fn inherit_pending_format(
    pending_before: Option<&Journal>,
    selected_id: &str,
    current: &[u8],
) -> Option<FormatChange> {
    let journal = pending_before?;
    let (for_selected, _) = partition_pending_formats(
        &journal.retired_formats,
        journal.format.as_ref(),
        selected_id,
    );
    for_selected.and_then(|format| inherit_format_change(&format, selected_id, current))
}

/// Preserves unfinished `FormatChange` entries from `pending_before` before route acquisition
/// overwrites `audio-recovery.json`, returning `(for_selected, retired_for_other)` regardless
/// of whether the new route negotiates formats (`managed_virtual == true` or `false`, #299).
///
/// - Any pending entries targeting `selected_id` (from `format` or `retired_formats`) are
///   merged and inherited when `selected_format` is known (still preserving
///   `speaker_rollback_pending`), or kept conservatively when `selected_format` is `None` and
///   recovery is still pending.
/// - Any unfinished recoveries targeting other endpoints (`has_pending_recovery()`) are
///   deduplicated by endpoint ID and returned in `retired_for_other` so negotiating
///   `selected_id` never overwrites them.
pub(super) fn preserve_pending_formats(
    pending_before: Option<&Journal>,
    selected_id: &str,
    selected_format: Option<&[u8]>,
) -> (Option<FormatChange>, Vec<FormatChange>) {
    let Some(journal) = pending_before else {
        return (None, Vec::new());
    };
    let (for_selected, others) = partition_pending_formats(
        &journal.retired_formats,
        journal.format.as_ref(),
        selected_id,
    );
    let selected_fmt = for_selected.and_then(|format| {
        if let Some(current) = selected_format {
            inherit_format_change(&format, selected_id, current)
                .or_else(|| format.speaker_rollback_pending.then_some(format))
        } else {
            format.has_pending_recovery().then_some(format)
        }
    });
    (selected_fmt, others)
}

/// The defaults to restore after this stream. When a restore is still
/// pending (the speakers were off when the last stream ended, or the host
/// crashed after temporarily re-enabling a disabled sink before recording
/// `applied`), a role that is still on the host-owned/applied/re-enabled
/// endpoint or missing (`None`) keeps the original from then — including
/// `None` for a role that had no prior default (e.g. a verified headless
/// baseline with a custom re-enabled sink), so a temporarily enabled sink
/// never becomes its own restoration target (#322).
pub(super) fn originals(
    current: [Option<String>; 3],
    pending: Option<&Journal>,
    owned: impl Fn(&str) -> bool,
) -> [Option<String>; 3] {
    let Some(pending) = pending
        .filter(|journal| !journal.applied.is_empty() || journal.reenabled_endpoint.is_some())
    else {
        return current;
    };
    let pending_owned = |id: &str| {
        (!pending.applied.is_empty() && id.eq_ignore_ascii_case(&pending.applied))
            || pending
                .reenabled_endpoint
                .as_deref()
                .is_some_and(|reenabled| id.eq_ignore_ascii_case(reenabled))
            || owned(id)
    };
    let merged = butterpollo_media_policy::audio_defaults::with_pending(
        current,
        Some(&pending.before),
        pending_owned,
    );
    std::array::from_fn(|index| match (&merged[index], &pending.before[index]) {
        (None, Some(original)) if !pending_owned(original) => Some(original.clone()),
        (Some(id), None) if pending_owned(id) => None,
        _ => merged[index].clone(),
    })
}
