//! Steam Streaming Microphone routing, driver installation, format matching, and gain capping.
use super::{
    ACTIVE, ReleaseOutcome, clear_pending_capture_before,
    format::{describe_format, sample_layout},
    hooks, notify_watch_with,
    policy::{Endpoint, Policy, ROLES, defaults_for, endpoints_for, enumerator},
    watch,
};
use anyhow::{Context, Result, bail};
use butterpollo_config::config::Config;
use std::path::{Path, PathBuf};
use windows::{
    Win32::{Media::Audio::*, System::Com::CLSCTX_ALL},
    core::PCWSTR,
};

/// The playback side of Steam Streaming Microphone: what is played there,
/// apps record from "Microphone (Steam Streaming Microphone)".
pub fn steam_microphone(endpoints: &[Endpoint]) -> Option<&Endpoint> {
    endpoints.iter().find(|endpoint| {
        [&endpoint.name, &endpoint.adapter].iter().any(|n| {
            n.to_ascii_lowercase()
                .contains("steam streaming microphone")
        })
    })
}

// Serialize microphone changes with playback routing and driver installation.
// Updated with `Release` while `ACTIVE` is locked; read with `Acquire` (including by
// unlocked `save()` / `seed_capture_before()` under `JOURNAL_FILE`). The separate journal
// outlives the playback route and is restored even if playback ends first.
pub(super) static MICROPHONE_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(super) fn microphone_path(directory: &Path) -> PathBuf {
    directory.join("microphone-recovery.json")
}

pub(super) fn microphone_pending(
    directory: &Path,
) -> Result<Option<butterpollo_media_policy::audio_defaults::MicrophoneDefaults>> {
    match std::fs::read(microphone_path(directory)) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn microphone_owns_recording(directory: &Path) -> bool {
    microphone_owns_recording_with(&MICROPHONE_ACTIVE, directory)
}

pub(super) fn microphone_owns_recording_with(
    mic_active: &std::sync::atomic::AtomicBool,
    directory: &Path,
) -> bool {
    if mic_active.load(std::sync::atomic::Ordering::Acquire) {
        return true;
    }
    match microphone_pending(directory) {
        Ok(pending) => pending.is_some(),
        Err(error) if error.is::<serde_json::Error>() => {
            let path = microphone_path(directory);
            let corrupt = path.with_extension("json.corrupt");
            tracing::warn!(
                path = %path.display(),
                quarantine = %corrupt.display(),
                error = %error,
                "corrupt microphone recovery journal; quarantining and releasing capture recovery"
            );
            if let Err(rename_error) = std::fs::rename(&path, &corrupt) {
                tracing::warn!(
                    path = %path.display(),
                    quarantine = %corrupt.display(),
                    error = %rename_error,
                    "failed to quarantine corrupt microphone recovery journal"
                );
            }
            false
        }
        Err(error) => {
            tracing::warn!(
                error = %error,
                "failed to read microphone recovery journal; assuming microphone still owns recording"
            );
            true
        }
    }
}

fn restore_microphone(directory: &Path) -> Result<()> {
    restore_microphone_inner_report(directory, false).0
}

fn restore_microphone_inner_report(directory: &Path, quiet_retry: bool) -> (Result<()>, bool) {
    let policy = match Policy::new() {
        Ok(policy) => policy,
        Err(error) => return (Err(error), false),
    };
    let active = endpoints_for(eCapture).unwrap_or_default();
    restore_microphone_with_logging(
        directory,
        &active,
        || defaults_for(eCapture),
        |id, role| policy.set_default(id, role),
        quiet_retry,
    )
}

#[cfg(test)]
pub(super) fn restore_microphone_with(
    directory: &Path,
    read_defaults: impl Fn() -> Result<[Option<String>; 3]>,
    set_default: impl Fn(&str, ERole) -> Result<()>,
) -> Result<()> {
    restore_microphone_with_logging(directory, &[], read_defaults, set_default, false).0
}

#[cfg(test)]
pub(super) fn restore_microphone_with_endpoints(
    directory: &Path,
    active: &[Endpoint],
    read_defaults: impl Fn() -> Result<[Option<String>; 3]>,
    set_default: impl Fn(&str, ERole) -> Result<()>,
) -> (Result<()>, bool) {
    restore_microphone_with_logging(directory, active, read_defaults, set_default, false)
}

fn restore_microphone_with_logging(
    directory: &Path,
    active: &[Endpoint],
    read_defaults: impl Fn() -> Result<[Option<String>; 3]>,
    set_default: impl Fn(&str, ERole) -> Result<()>,
    quiet_retry: bool,
) -> (Result<()>, bool) {
    use butterpollo_media_policy::audio_defaults::MicrophoneDefaults;
    let journal = match microphone_pending(directory) {
        Ok(Some(journal)) => journal,
        Ok(None) => return (Ok(()), false),
        Err(error) => return (Err(error), false),
    };
    let current = match read_defaults() {
        Ok(current) => current,
        Err(error) => return (Err(error), false),
    };
    let mut failed = None;
    let mut attempted = Vec::new();
    let mut called_set_default = false;
    for (index, target) in journal.restore(&current) {
        let role = butterpollo_media_policy::audio_defaults::ROLE_NAMES[index];
        // An empty enumeration is a failed one, not proof every device is
        // absent: only skip when active capture endpoints were listed.
        if !active.is_empty()
            && !active
                .iter()
                .any(|endpoint| endpoint.id.eq_ignore_ascii_case(&target))
        {
            // The saved microphone is not present (unplugged or disabled):
            // don't call SetDefaultEndpoint for it, or Windows fires
            // default-change notifications even though nothing changes (#259).
            failed.get_or_insert_with(|| {
                anyhow::anyhow!(
                    "microphone default ({role}) still waiting for its device to return"
                )
            });
            continue;
        }
        called_set_default = true;
        match set_default(&target, ROLES[index]) {
            Ok(()) => attempted.push((index, target)),
            Err(error) => {
                failed.get_or_insert(error);
            }
        }
    }
    if !attempted.is_empty() {
        match read_defaults() {
            Ok(after) => {
                for (index, target) in attempted {
                    let role = butterpollo_media_policy::audio_defaults::ROLE_NAMES[index];
                    let actual = after[index].as_deref();
                    if actual.is_none()
                        || actual.is_some_and(|id| id.eq_ignore_ascii_case(&journal.applied))
                    {
                        if quiet_retry {
                            tracing::debug!(
                                role,
                                target = %target,
                                actual = ?actual,
                                "Windows kept the host microphone endpoint after restore; still waiting for the previous device"
                            );
                        } else {
                            tracing::warn!(
                                role,
                                target = %target,
                                actual = ?actual,
                                "Windows kept the host microphone endpoint after restore; will retry when the previous device becomes active"
                            );
                        }
                        failed.get_or_insert_with(|| {
                            anyhow::anyhow!(
                                "Windows kept the host microphone endpoint ({role}) after restore"
                            )
                        });
                    } else {
                        tracing::info!(role, device = ?actual, "microphone default restored");
                    }
                }
            }
            Err(error) => {
                failed.get_or_insert(error);
            }
        }
    }
    // Keep the original journal on any failure. Successful roles no longer
    // point to our endpoint and are therefore left alone on the next retry.
    if let Some(error) = failed {
        return (
            Err(error.context("restoring the previous microphone")),
            called_set_default,
        );
    }
    (
        butterpollo_session::state::write_json(
            &microphone_path(directory),
            &Option::<MicrophoneDefaults>::None,
        ),
        called_set_default,
    )
}

/// Temporary defaults for a successfully opened client microphone renderer.
/// Dropped on mute/idle, disconnect, handover, output failure or host shutdown.
pub struct MicrophoneRoute {
    directory: PathBuf,
}
impl MicrophoneRoute {
    pub fn acquire(directory: &Path) -> Result<Self> {
        use butterpollo_media_policy::audio_defaults::MicrophoneDefaults;
        let _com = crate::os_helpers::ComGuard::new()?;
        let active = ACTIVE.lock().unwrap();
        if MICROPHONE_ACTIVE.load(std::sync::atomic::Ordering::Acquire) {
            bail!("a client microphone already owns the recording defaults");
        }
        if active
            .as_ref()
            .is_some_and(|route| route.directory != directory)
        {
            bail!("audio is owned by another host configuration");
        }
        let available = endpoints_for(eCapture)?;
        let selected = steam_microphone(&available)
            .context("Steam Streaming Microphone recording endpoint is unavailable")?;
        let policy = Policy::new()?;
        let current = defaults_for(eCapture)?;
        let pending_mic = microphone_pending(directory)?;
        let journal =
            MicrophoneDefaults::new(current.clone(), selected.id.clone(), pending_mic.as_ref());
        // Persist and arm crash recovery before the first Windows mutation.
        butterpollo_session::state::write_json(&microphone_path(directory), &Some(&journal))?;
        hooks::mark_microphone(true)?;
        let result = (|| -> Result<()> {
            // Once forwarding owns recording restoration, the older playback
            // snapshot must not undo the choices saved at microphone start.
            clear_pending_capture_before(directory)?;
            for index in journal.apply(&current) {
                policy.set_default(&selected.id, ROLES[index])?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            return cleanup_failed_microphone_acquire_with(
                active,
                || restore_microphone(directory),
                || hooks::mark_microphone(false),
                watch::arm_pending_restore,
                watch::notify_restore_resolved,
                error,
            );
        }
        MICROPHONE_ACTIVE.store(true, std::sync::atomic::Ordering::Release);
        tracing::info!(device = %selected.name, "client microphone selected as the Windows recording default");
        Ok(Self {
            directory: directory.into(),
        })
    }
}
impl Drop for MicrophoneRoute {
    fn drop(&mut self) {
        finish_microphone_drop_with(
            &ACTIVE,
            &MICROPHONE_ACTIVE,
            || crate::os_helpers::ComGuard::new().and_then(|_| restore_microphone(&self.directory)),
            || hooks::mark_microphone(false),
            watch::arm_pending_restore,
            watch::notify_restore_resolved,
        );
    }
}

pub(super) fn cleanup_failed_microphone_acquire_with<T>(
    active_guard: std::sync::MutexGuard<'_, Option<super::Active>>,
    restore_fn: impl FnOnce() -> Result<()>,
    mark_mic_off: impl FnOnce() -> Result<()>,
    arm_watch: impl FnOnce(),
    notify_resolved: impl FnOnce(),
    error: anyhow::Error,
) -> Result<T> {
    let restored = restore_fn().is_ok();
    if restored {
        let _ = mark_mic_off();
    }
    // Drop `ACTIVE` before waking the watcher so its immediate pass never bounces off `try_lock()`.
    drop(active_guard);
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

pub(super) fn finish_microphone_drop_with(
    active: &std::sync::Mutex<Option<super::Active>>,
    mic_active: &std::sync::atomic::AtomicBool,
    restore_fn: impl FnOnce() -> Result<()>,
    mark_mic_off: impl FnOnce() -> Result<()>,
    arm_watch: impl FnOnce(),
    notify_resolved: impl FnOnce(),
) {
    let outcome = {
        let _active = active.lock().unwrap();
        mic_active.store(false, std::sync::atomic::Ordering::Release);
        match restore_fn() {
            Ok(()) => {
                let _ = mark_mic_off();
                ReleaseOutcome::Resolved
            }
            Err(error) => {
                tracing::warn!(%error, "microphone defaults could not be restored yet; watching for the previous device to return");
                ReleaseOutcome::ArmWatch
            }
        }
    };
    // Notify the watcher after `ACTIVE` is unlocked so an immediate recovery pass never
    // bounces off `ACTIVE.try_lock()`.
    notify_watch_with(outcome, arm_watch, notify_resolved);
}

pub fn recover_microphone(directory: &Path) -> Result<()> {
    recover_microphone_inner_report(directory, false).0
}

pub(super) fn recover_microphone_quiet_report(directory: &Path) -> (Result<()>, bool) {
    recover_microphone_inner_report(directory, true)
}

fn recover_microphone_inner_report(directory: &Path, quiet_retry: bool) -> (Result<()>, bool) {
    let Ok(_active) = ACTIVE.try_lock() else {
        return (Err(anyhow::anyhow!("audio routing is busy")), false);
    };
    if MICROPHONE_ACTIVE.load(std::sync::atomic::Ordering::Acquire) {
        return (Err(anyhow::anyhow!("microphone routing is in use")), false);
    }
    let _com = match crate::os_helpers::ComGuard::new() {
        Ok(com) => com,
        Err(error) => return (Err(error), false),
    };
    restore_microphone_inner_report(directory, quiet_retry)
}

// Serializes Steam Streaming Microphone driver installations without holding
// `ACTIVE` across `DiInstallDriverW` and the multi-second endpoint wait.
static MICROPHONE_INSTALL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The default playback and recording devices before a driver install.
pub struct SavedDefaults {
    defaults: [[Option<String>; 3]; 2],
    _install: std::sync::MutexGuard<'static, ()>,
}
impl SavedDefaults {
    /// Puts back defaults Windows moved to a device that arrived since.
    /// Attempts every playback and recording role so one unavailable endpoint
    /// never skips restoring the remaining roles; returns the first error.
    pub fn restore(&self) -> Result<()> {
        let active = ACTIVE.lock().unwrap();
        let policy = Policy::new()?;
        let render_endpoints = endpoints_for(eRender).unwrap_or_default();
        let capture_endpoints = endpoints_for(eCapture).unwrap_or_default();
        let mut targets = self.defaults.clone();
        if let Some(route) = active.as_ref() {
            if route.owns_journal {
                targets[0] = std::array::from_fn(|_| Some(route.sink.clone()));
            }
        } else {
            // If a stream ended during the install wait, never restore its virtual sink.
            for slot in &mut targets[0] {
                if slot
                    .as_deref()
                    .is_some_and(|id| super::host_owned(&render_endpoints, id))
                {
                    *slot = None;
                }
            }
        }
        if MICROPHONE_ACTIVE.load(std::sync::atomic::Ordering::Acquire) {
            targets[1] = Default::default();
        } else {
            for slot in &mut targets[1] {
                if slot
                    .as_deref()
                    .is_some_and(|id| super::host_owned(&capture_endpoints, id))
                {
                    *slot = None;
                }
            }
        }
        restore_saved_defaults(&targets, defaults_for, |device, role| {
            policy.set_default(device, role)
        })
    }
}

pub(super) fn restore_saved_defaults(
    defaults: &[[Option<String>; 3]; 2],
    mut current_for: impl FnMut(EDataFlow) -> Result<[Option<String>; 3]>,
    mut set_default: impl FnMut(&str, ERole) -> Result<()>,
) -> Result<()> {
    let mut first_error = None;
    for (flow, saved) in [eRender, eCapture].into_iter().zip(defaults) {
        let current = match current_for(flow) {
            Ok(current) => current,
            Err(error) => {
                tracing::warn!(
                    flow = flow.0,
                    error = %format!("{error:#}"),
                    "saved audio defaults could not be read for restore"
                );
                first_error.get_or_insert(error);
                continue;
            }
        };
        for ((role, now), before) in ROLES.into_iter().zip(current).zip(saved) {
            if let Some(before) = before
                && now.as_ref() != Some(before)
                && let Err(error) = set_default(before, role)
            {
                tracing::warn!(
                    flow = flow.0,
                    role = role.0,
                    device = %before,
                    error = %format!("{error:#}"),
                    "saved audio default could not be restored"
                );
                first_error.get_or_insert(error);
            }
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Install Steam Streaming Microphone when Steam provides it, as with the
/// speakers. Returns the defaults from before, to put back once its
/// endpoints arrive: Windows can make a new device the default, and the
/// install must not choose the PC's microphone or speakers. None when the
/// driver was not installed.
pub fn install_steam_microphone(config: &Config) -> Result<Option<SavedDefaults>> {
    if !config.boolean("install_steam_audio_drivers", true) {
        return Ok(None);
    }
    let Some(directory) = std::env::var_os("CommonProgramFiles(x86)") else {
        return Ok(None);
    };
    let inf =
        PathBuf::from(directory).join("Steam/drivers/Windows10/x64/SteamStreamingMicrophone.inf");
    if !inf.is_file() {
        return Ok(None);
    }
    let install = MICROPHONE_INSTALL.lock().unwrap();
    let defaults = {
        let _active = ACTIVE.lock().unwrap();
        [defaults_for(eRender)?, defaults_for(eCapture)?]
    };
    let saved = SavedDefaults {
        defaults,
        _install: install,
    };
    let file = crate::text::to_wide(&inf.to_string_lossy());
    // SAFETY: `file` is NUL-terminated and outlives the call.
    unsafe {
        use windows::Win32::Devices::DeviceAndDriverInstallation::{
            DIIRFLAG_FORCE_INF, DiInstallDriverW,
        };
        DiInstallDriverW(None, PCWSTR(file.as_ptr()), DIIRFLAG_FORCE_INF, None)?;
    }
    Ok(Some(saved))
}

/// Steam Streaming Microphone hands what plays on "Speakers (Steam Streaming
/// Microphone)" to "Microphone (Steam Streaming Microphone)" sample for
/// sample, without converting. With its own defaults (stereo 48 kHz playback,
/// mono 44.1 kHz recording) a voice reached apps at 0.46 times its pitch and
/// in pieces (issue 56). The playback format to set, the
/// recording side's, or None when the two already agree.
pub(super) fn matching_playback_format(playback: &[u8], recording: &[u8]) -> Option<Vec<u8>> {
    (sample_layout(playback) != sample_layout(recording)).then(|| recording.to_vec())
}

/// Steam Streaming Microphone's endpoint formats around
/// `match_steam_microphone_format`, for the log: the playback side before and
/// after, and the recording side it has to match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MicrophoneFormats {
    pub before: String,
    pub after: String,
    pub recording: String,
}
impl MicrophoneFormats {
    pub(super) fn new(before: &[u8], after: &[u8], recording: &[u8]) -> Self {
        Self {
            before: describe_format(before),
            after: describe_format(after),
            recording: describe_format(recording),
        }
    }
    /// Whether the playback format had to change.
    pub fn changed(&self) -> bool {
        self.before != self.after
    }
}

/// The playback format read back after setting it: an error unless it now
/// matches the recording side, since Windows can accept a format and keep
/// the old one.
pub(super) fn check_matched(after: &[u8], recording: &[u8]) -> Result<()> {
    if matching_playback_format(after, recording).is_some() {
        bail!(
            "its playback format is still {} after setting it to the recording format {}",
            describe_format(after),
            describe_format(recording)
        );
    }
    Ok(())
}

/// Gives Steam Streaming Microphone's playback endpoint `playback` the format
/// of its recording endpoint (`matching_playback_format`); Windows converts the
/// host's stream to it. Returns the formats before and after, read back from
/// Windows, whether or not one changed.
pub fn match_steam_microphone_format(playback: &str) -> Result<MicrophoneFormats> {
    let recording = steam_microphone(&endpoints_for(eCapture)?)
        .context("Microphone (Steam Streaming Microphone) is not present")?
        .id
        .clone();
    let policy = Policy::new()?;
    let before = policy.format(playback)?;
    let recording = policy.format(&recording)?;
    let Some(desired) = matching_playback_format(&before, &recording) else {
        return Ok(MicrophoneFormats::new(&before, &before, &recording));
    };
    policy.set_format(playback, &desired).with_context(|| {
        format!(
            "setting its playback format to {}",
            describe_format(&desired)
        )
    })?;
    let after = policy.format(playback)?;
    check_matched(&after, &recording)?;
    Ok(MicrophoneFormats::new(&before, &after, &recording))
}

/// The recording level, in dB, to put "Microphone (Steam Streaming
/// Microphone)" back to, or None to leave it. Its slider runs from -96 to
/// +30 dB with 0 dB at about 54%: at 100%, or where an app's automatic gain
/// pushed it, a client's voice came out 30 dB too loud and clipped into
/// noise (issue 56). The client sets the voice's level; the host never adds
/// gain on top, while a lower level stays the user's choice.
pub(super) fn unity_cap(level_db: f32) -> Option<f32> {
    // Above half a slider step: the endpoint rounds levels to 1.5 dB steps.
    (level_db > 0.75).then_some(0.0)
}

/// The recording level of "Microphone (Steam Streaming Microphone)", opened
/// once so that checking it again costs the render thread one call.
pub struct SteamMicrophoneGain {
    volume: windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume,
}
impl SteamMicrophoneGain {
    /// COM must be initialised on the calling thread, as for `limit`.
    pub fn open() -> Result<Self> {
        let recording = steam_microphone(&endpoints_for(eCapture)?)
            .context("Microphone (Steam Streaming Microphone) is not present")?
            .id
            .clone();
        let wide = crate::text::to_wide(&recording);
        // SAFETY: the caller initialised COM, and `wide` is NUL-terminated and outlives the call.
        unsafe {
            let device = enumerator()?.GetDevice(PCWSTR(wide.as_ptr()))?;
            Ok(Self {
                volume: device.Activate(CLSCTX_ALL, None)?,
            })
        }
    }
    /// Takes the gain off when the recording level is above 0 dB
    /// (`unity_cap`). The level it had, in dB, when it changed it.
    pub fn limit(&self) -> Result<Option<f32>> {
        // SAFETY: `self.volume` is a live endpoint volume on a thread with COM initialised.
        unsafe {
            let level = self.volume.GetMasterVolumeLevel()?;
            let Some(target) = unity_cap(level) else {
                return Ok(None);
            };
            self.volume
                .SetMasterVolumeLevel(target, std::ptr::null())
                .with_context(|| {
                    format!("lowering its recording level from {level:.1} dB to {target} dB")
                })?;
            Ok(Some(level))
        }
    }
}
