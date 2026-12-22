//! Steam Streaming Speakers INF driver installation, warm-up, and default-restore state machine.

use super::{
    ACTIVE, Active, PLAYBACK_SETUP,
    journal::pending,
    policy::{
        self, Endpoint, Policy, ROLES, all_endpoints, defaults, disabled_endpoints, endpoints,
        host_owned,
    },
    snapshot::{desired_capture_only, snapshot_defaults},
};
use anyhow::{Result, bail};
use butterpollo_config::config::Config;
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};
use windows::{
    Win32::{
        Devices::DeviceAndDriverInstallation::{
            DICD_GENERATE_ID, DIF_REGISTERDEVICE, DIF_REMOVE, DIIRFLAG_FORCE_INF, DiInstallDriverW,
            GUID_DEVCLASS_MEDIA, HDEVINFO, SP_DEVINFO_DATA, SPDRP_HARDWAREID,
            SetupDiCallClassInstaller, SetupDiCreateDeviceInfoList, SetupDiCreateDeviceInfoW,
            SetupDiDestroyDeviceInfoList, SetupDiSetDeviceRegistryPropertyW,
        },
        Media::Audio::ERole,
    },
    core::PCWSTR,
};

/// How long a Steam Streaming Speakers endpoint may take to appear after its driver is installed.
pub(super) const STEAM_ENDPOINT_WAIT: Duration = Duration::from_secs(5);
/// Hardware ID declared in Valve's `SteamStreamingSpeakers.inf`.
const STEAM_SPEAKERS_HARDWARE_ID: &str = r"ROOT\SteamStreamingSpeakers";
/// Root device name passed to `SetupDiCreateDeviceInfoW` (`DICD_GENERATE_ID`).
const STEAM_SPEAKERS_DEVICE_NAME: &str = "SteamStreamingSpeakers";
/// Cap on present MEDIA devnodes enumerated while checking for an existing Steam speakers node.
const MEDIA_ENUM_CAP: u32 = 256;

/// The Steam Streaming Speakers INF Steam ships, if any.
fn steam_inf() -> Option<PathBuf> {
    let directory = std::env::var_os("CommonProgramFiles(x86)")?;
    let inf =
        PathBuf::from(directory).join("Steam/drivers/Windows10/x64/SteamStreamingSpeakers.inf");
    inf.is_file().then_some(inf)
}

/// The identity of that INF. An install is not repeated for the same driver that
/// produced no endpoint, and a newer one is installed again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SteamInf {
    pub(super) len: u64,
    pub(super) modified: Option<std::time::SystemTime>,
}

fn steam_inf_id() -> Option<SteamInf> {
    let inf = steam_inf()?;
    let metadata = std::fs::metadata(inf).ok()?;
    Some(SteamInf {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

/// A Steam Streaming Speakers install this host is making or made, for a profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SteamInstall {
    /// An install is running. `before` is what a route snapshot taken meanwhile
    /// must keep for the roles the install moves.
    Installing {
        directory: PathBuf,
        before: [Option<String>; 3],
        inf: Option<SteamInf>,
    },
    /// The install found no endpoint and could not put the defaults it moved
    /// back yet. A route snapshot keeps `before`, and the next route tries again.
    Unrestored {
        directory: PathBuf,
        before: [Option<String>; 3],
        inf: Option<SteamInf>,
        appeared: bool,
    },
    /// The install of `inf` found no speaker endpoint.
    Futile {
        directory: PathBuf,
        inf: Option<SteamInf>,
    },
}

pub(super) static STEAM_INSTALL: Mutex<Option<SteamInstall>> = Mutex::new(None);

/// Whether an install is due: none is running, and the same driver that
/// produced no endpoint is not installed again.
pub(super) fn steam_install_due(
    last: Option<&SteamInstall>,
    directory: &Path,
    inf: Option<&SteamInf>,
) -> bool {
    match last {
        None => true,
        // Another install is running (a launch or the host-start warm-up): its
        // result says whether one is needed. Defaults that are not back yet must
        // be put back first.
        Some(SteamInstall::Installing { .. } | SteamInstall::Unrestored { .. }) => false,
        Some(SteamInstall::Futile {
            directory: futile,
            inf: futile_inf,
        }) => !(futile == directory && futile_inf.as_ref() == inf),
    }
}

/// Forget a futile install once a speaker endpoint is listed again: when it goes
/// away later, the driver is installed for again.
pub(super) fn clear_futile_install(directory: &Path) {
    let mut last = STEAM_INSTALL.lock().unwrap();
    if matches!(
        last.as_ref(),
        Some(SteamInstall::Futile { directory: futile, .. }) if futile == directory
    ) {
        *last = None;
    }
}

/// The install a claim holds, released however its code ends: a panic must not
/// leave every later launch thinking an install still runs.
struct InstallGuard {
    directory: PathBuf,
    before: [Option<String>; 3],
    done: bool,
}

impl InstallGuard {
    /// Record the install: a speaker endpoint appeared, or this driver found none.
    fn finish(mut self, inf: Option<SteamInf>, appeared: bool) {
        let mut last = STEAM_INSTALL.lock().unwrap();
        *last = if appeared {
            // The endpoint is here; a later disappearance installs for it again.
            None
        } else {
            Some(SteamInstall::Futile {
                directory: self.directory.clone(),
                inf,
            })
        };
        self.done = true;
    }
    /// The install moved defaults that are not back: keep the snapshot for the
    /// next route to put back.
    fn unrestored(mut self, inf: Option<SteamInf>, appeared: bool) {
        *STEAM_INSTALL.lock().unwrap() = Some(SteamInstall::Unrestored {
            directory: self.directory.clone(),
            before: self.before.clone(),
            inf,
            appeared,
        });
        self.done = true;
    }
    /// No install ran (no INF, the setting is off, or it failed): try next time.
    fn abandon(mut self) {
        abandon_steam_install(&self.directory);
        self.done = true;
    }
}

impl Drop for InstallGuard {
    fn drop(&mut self) {
        if !self.done {
            abandon_steam_install(&self.directory);
        }
    }
}

fn abandon_steam_install(directory: &Path) {
    let mut last = STEAM_INSTALL.lock().unwrap();
    if matches!(
        last.as_ref(),
        Some(SteamInstall::Installing { directory: running, .. }) if running == directory
    ) {
        *last = None;
    }
}

/// Take the install for `directory` when it is due, publishing the defaults it
/// may move. None when another install is running or this driver found no
/// endpoint before.
fn claim_steam_install(
    directory: &Path,
    before: &[Option<String>; 3],
    inf: Option<&SteamInf>,
) -> Option<InstallGuard> {
    let mut last = STEAM_INSTALL.lock().unwrap();
    if !steam_install_due(last.as_ref(), directory, inf) {
        return None;
    }
    *last = Some(SteamInstall::Installing {
        directory: directory.into(),
        before: before.clone(),
        inf: inf.cloned(),
    });
    Some(InstallGuard {
        directory: directory.into(),
        before: before.clone(),
        done: false,
    })
}

/// The snapshot an install that could not put the defaults back left for the
/// next route: its `before`, the driver, and whether an endpoint appeared.
fn unrestored_install(directory: &Path) -> Option<([Option<String>; 3], Option<SteamInf>, bool)> {
    let last = STEAM_INSTALL.lock().unwrap();
    match last.as_ref() {
        Some(SteamInstall::Unrestored {
            directory: left,
            before,
            inf,
            appeared,
        }) if left == directory => Some((before.clone(), inf.clone(), *appeared)),
        _ => None,
    }
}

/// The playback default endpoints and switch the install restore needs (mockable
/// in tests).
pub(super) trait Defaults {
    fn defaults(&self) -> Result<[Option<String>; 3]>;
    fn set_default(&self, id: &str, role: ERole) -> Result<()>;
}

/// [`Defaults`] over Windows' audio policy.
struct HostDefaults(Policy);

impl Defaults for HostDefaults {
    fn defaults(&self) -> Result<[Option<String>; 3]> {
        policy::defaults()
    }
    fn set_default(&self, id: &str, role: ERole) -> Result<()> {
        self.0.set_default(id, role)
    }
}

/// Put back every default the install moved, and say whether it switched one.
/// Only a role on a host endpoint (where an install moves it) is put back: one a
/// stream or the user moved meanwhile is theirs. Fails when Windows did not take
/// a switch, so the snapshot is kept for the next route.
pub(super) fn restore_install_defaults(
    before: &[Option<String>; 3],
    audio: &dyn Defaults,
    owned: impl Fn(&str) -> bool,
) -> Result<bool> {
    let moved = audio.defaults()?;
    let mut attempted = [false; 3];
    for (index, role) in ROLES.into_iter().enumerate() {
        let (Some(wanted), Some(current)) = (&before[index], &moved[index]) else {
            continue;
        };
        if !owned(current) || wanted.eq_ignore_ascii_case(current) {
            continue;
        }
        let _ = audio.set_default(wanted, role);
        attempted[index] = true;
    }
    if !attempted.iter().any(|&tried| tried) {
        return Ok(false);
    }
    let after = audio.defaults()?;
    for index in 0..ROLES.len() {
        if attempted[index]
            && let Some(wanted) = &before[index]
            && !after[index]
                .as_deref()
                .is_some_and(|cur| cur.eq_ignore_ascii_case(wanted))
        {
            bail!("the audio defaults a Steam speakers install moved could not be put back");
        }
    }
    Ok(true)
}

/// Run `restore` only when no live audio route is active (and hold `active`
/// across the restore so a stream cannot acquire and redirect defaults mid-way).
pub(super) fn restore_if_idle(
    active: &Mutex<Option<Active>>,
    restore: impl FnOnce() -> bool,
) -> bool {
    let Ok(guard) = active.try_lock() else {
        return false;
    };
    if guard.is_some() {
        return false;
    }
    restore()
}

/// Put back the defaults a Steam speakers install moved, only when no live
/// audio route is active (for background warm-up, which does not hold `ACTIVE`).
fn restore_install_moved_when_idle(
    before: &[Option<String>; 3],
    available: &mut Vec<Endpoint>,
) -> bool {
    let Ok(_setup) = PLAYBACK_SETUP.try_lock() else {
        return false;
    };
    restore_if_idle(&ACTIVE, || restore_install_moved(before, available))
}

/// Put back the defaults a Steam speakers install moved during an unlocked
/// route-acquire install, skipping only if a concurrent launch already claimed `ACTIVE`.
pub(super) fn restore_when_inactive_with(
    active: &Mutex<Option<Active>>,
    restore: impl FnOnce() -> bool,
) -> bool {
    let guard = active.lock().unwrap();
    if guard.is_some() {
        return false;
    }
    restore()
}

fn restore_install_moved_when_inactive(
    before: &[Option<String>; 3],
    available: &mut Vec<Endpoint>,
) -> bool {
    restore_when_inactive_with(&ACTIVE, || restore_install_moved(before, available))
}

/// Put back the defaults a Steam speakers install moved: a launch must never
/// journal the endpoint an install moved Windows to as the user's choice.
/// Returns whether they are back (or were never moved).
fn restore_install_moved(before: &[Option<String>; 3], available: &mut Vec<Endpoint>) -> bool {
    let Ok(policy) = Policy::new() else {
        tracing::warn!("the defaults a Steam speakers install moved could not be put back");
        return false;
    };
    let Ok(current) = endpoints() else {
        tracing::warn!("audio endpoints after a Steam speakers install could not be listed");
        return false;
    };
    let owned = |id: &str| host_owned(&current, id);
    match restore_install_defaults(before, &HostDefaults(policy), owned) {
        Ok(false) => true,
        Ok(true) => match endpoints() {
            Ok(list) => {
                *available = list;
                true
            }
            Err(error) => {
                // The defaults are back; only the list for the route is stale.
                tracing::warn!(error = %format!("{error:#}"), "audio endpoints after a Steam speakers install could not be listed");
                true
            }
        },
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "the defaults a Steam speakers install moved could not be put back");
            false
        }
    }
}

/// Install Steam Streaming Speakers when Steam provides them and none is active,
/// wait for their endpoint, and put back the defaults the install moved without
/// holding `ACTIVE` across driver installation or endpoint waits.
pub(super) fn steam_speakers_without_active(
    directory: &Path,
    config: &Config,
    before: &[Option<String>; 3],
    available: Vec<Endpoint>,
) -> Result<()> {
    steam_speakers_with(
        directory,
        steam_inf_id().as_ref(),
        before,
        available,
        |available| install_steam(config, available),
        endpoints,
        STEAM_ENDPOINT_WAIT,
        restore_install_moved_when_inactive,
    )
    .map(|_| ())
}

/// Whether `config` would use Steam Streaming Speakers (either default auto
/// virtual sink or an explicit Steam Streaming Speakers `virtual_sink`), rather
/// than an explicit third-party `virtual_sink`.
fn wants_steam_speakers(config: &Config) -> bool {
    let sink = config.get("virtual_sink", "").trim();
    sink.is_empty()
        || sink
            .to_ascii_lowercase()
            .contains("steam streaming speakers")
}

pub(super) fn needs_steam_speakers_install_with(
    last: Option<&SteamInstall>,
    directory: &Path,
    config: &Config,
    available: &[Endpoint],
    has_inf: bool,
) -> bool {
    let unrestored = matches!(
        last,
        Some(SteamInstall::Unrestored { directory: left, .. }) if left == directory
    );
    unrestored
        || (wants_steam_speakers(config)
            && !available.iter().any(|endpoint| endpoint.virtual_sink)
            && config.boolean("install_steam_audio_drivers", true)
            && has_inf)
}

pub(super) fn needs_steam_speakers_install(
    directory: &Path,
    config: &Config,
    available: &[Endpoint],
) -> bool {
    let last = STEAM_INSTALL.lock().unwrap();
    needs_steam_speakers_install_with(
        last.as_ref(),
        directory,
        config,
        available,
        steam_inf().is_some(),
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "the Windows calls a test replaces: endpoints, install, wait and restore"
)]
pub(super) fn steam_speakers_with(
    directory: &Path,
    inf: Option<&SteamInf>,
    before: &[Option<String>; 3],
    mut available: Vec<Endpoint>,
    install: impl FnOnce(&[Endpoint]) -> bool,
    mut refresh: impl FnMut() -> Result<Vec<Endpoint>>,
    wait: Duration,
    mut restore: impl FnMut(&[Option<String>; 3], &mut Vec<Endpoint>) -> bool,
) -> Result<(Vec<Endpoint>, bool)> {
    // An earlier install could not put the defaults it moved back: put them back
    // before anything else, as another install would move them again.
    if let Some((left, left_inf, appeared)) = unrestored_install(directory) {
        if !restore(&left, &mut available) {
            tracing::warn!(
                "an earlier Steam speakers install moved the audio defaults and they are still not back"
            );
            return Ok((available, false));
        }
        let mut last = STEAM_INSTALL.lock().unwrap();
        // Only update the state if it is still the same `Unrestored` entry we
        // retried; a concurrent install may have replaced it with `Installing`.
        if matches!(
            last.as_ref(),
            Some(SteamInstall::Unrestored {
                directory: left_dir,
                before: left_before,
                inf: stored_inf,
                appeared: stored_appeared,
            }) if left_dir == directory
                && left_before == &left
                && stored_inf == &left_inf
                && *stored_appeared == appeared
        ) {
            *last = if appeared {
                None
            } else {
                Some(SteamInstall::Futile {
                    directory: directory.into(),
                    inf: left_inf,
                })
            };
        }
    }
    if available.iter().any(|endpoint| endpoint.virtual_sink) {
        // The endpoint is back: an install that found none is no longer futile.
        clear_futile_install(directory);
        return Ok((available, false));
    }
    // A launch never waits for an install another thread is running: it goes on
    // with the endpoints it has. Sinks that exist are used; a stream starting in
    // the seconds an install takes does not hold every other route up.
    let Some(guard) = claim_steam_install(directory, before, inf) else {
        tracing::debug!(
            "Steam Streaming Speakers: an install runs or this driver found no endpoint; this route does not install them"
        );
        return Ok((available, false));
    };
    let began = std::time::Instant::now();
    if !install(&available) {
        guard.abandon();
        return Ok((available, false));
    }
    let install_ms = began.elapsed().as_millis() as u64;
    // The new endpoint appears shortly after installation.
    let waited = std::time::Instant::now();
    let deadline = waited + wait;
    loop {
        match refresh() {
            Ok(endpoints) => {
                available = endpoints;
                if available.iter().any(|endpoint| endpoint.virtual_sink)
                    || std::time::Instant::now() >= deadline
                {
                    break;
                }
            }
            Err(error) => {
                // `install` already ran and may have moved Windows' defaults:
                // restore them or preserve `before` in `Unrestored` rather than
                // abandoning it.
                if restore(before, &mut available) {
                    guard.abandon();
                } else {
                    guard.unrestored(inf.cloned(), true);
                }
                return Err(error);
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let appeared = available.iter().any(|endpoint| endpoint.virtual_sink);
    if restore(before, &mut available) {
        guard.finish(inf.cloned(), appeared);
    } else {
        guard.unrestored(inf.cloned(), appeared);
    }
    tracing::info!(
        install_ms,
        wait_ms = waited.elapsed().as_millis() as u64,
        appeared,
        "Steam Streaming Speakers install timing"
    );
    Ok((available, true))
}

/// Whether the host's own route would install Steam's speakers at a launch:
/// streaming audio, captured from the system, and not played on the PC instead.
/// A device or app can still choose otherwise for its stream; this only keeps the
/// warm-up off PCs whose every launch would skip the install.
pub(super) fn wants_virtual_speakers(config: &Config) -> bool {
    config.boolean("stream_audio", true)
        && config.get("audio_capture_mode", "system") == "system"
        && !config.boolean("play_audio_on_pc", false)
        && !desired_capture_only(config, false)
        && wants_steam_speakers(config)
}

/// Install Steam Streaming Speakers at host start when Steam provides them and no
/// speaker endpoint is active, so the first launch's audio route does not pay the
/// install and its wait. The install can move Windows' defaults, so the user's are
/// taken first and put back, and a route snapshot taken while it runs keeps them.
/// No route lock is held: a launch that starts meanwhile never waits for it, and
/// a launch that needs the driver found the install running (or done) and does not
/// repeat it.
pub fn warm_steam_speakers(config: &Config, directory: &Path) {
    if !config.boolean("install_steam_audio_drivers", true) || !wants_virtual_speakers(config) {
        return;
    }
    let Ok(_com) = crate::os_helpers::ComGuard::new() else {
        tracing::warn!("Steam Streaming Speakers warm-up could not initialize COM");
        return;
    };
    // Do not start beside a live route: the install moves machine-wide defaults.
    let Ok(_setup) = PLAYBACK_SETUP.try_lock() else {
        return;
    };
    let Ok(active) = ACTIVE.try_lock() else {
        return;
    };
    if active.is_some() {
        return;
    }
    drop(active);
    drop(_setup);
    let Ok(available) = endpoints() else {
        return;
    };
    if available.iter().any(|endpoint| endpoint.virtual_sink) {
        return;
    }
    // If Steam Streaming Speakers is already installed and disabled in Windows Sound settings
    // (e.g. hidden for SoundSwitch), leave it disabled while idle so warm-up neither disturbs
    // the desktop switcher nor poisons `SteamInstall::Futile` (#322). `Route::acquire` will
    // temporarily re-enable it for the stream and restore it to disabled on teardown.
    if has_disabled_virtual_sink(&disabled_endpoints().unwrap_or_default()) {
        tracing::debug!(
            "Steam Streaming Speakers is disabled in Windows Sound settings; deferring re-enable until a stream starts"
        );
        return;
    }
    let pending = pending(directory);
    let before = {
        // Read under the install lock, as a launch does: a finished install has put
        // the defaults back before it clears its state.
        let install = STEAM_INSTALL.lock().unwrap();
        let all = all_endpoints();
        let Ok(current) = defaults() else {
            return;
        };
        snapshot_defaults(current, pending.as_ref(), &all, install.as_ref())
    };
    if let Err(error) = steam_speakers_with(
        directory,
        steam_inf_id().as_ref(),
        &before,
        available,
        |available| install_steam(config, available),
        endpoints,
        STEAM_ENDPOINT_WAIT,
        restore_install_moved_when_idle,
    ) {
        tracing::warn!(error = %format!("{error:#}"), "Steam Streaming Speakers warm-up failed");
    }
}

/// Whether `disabled` already holds a host virtual sink (e.g. Steam Streaming Speakers
/// disabled in Windows Sound settings or for SoundSwitch).
pub(super) fn has_disabled_virtual_sink(disabled: &[Endpoint]) -> bool {
    disabled.iter().any(|endpoint| endpoint.virtual_sink)
}

/// Encodes `value` as a Windows `REG_MULTI_SZ` UTF-16LE byte vector (double-NUL terminated)
/// for `SetupDiSetDeviceRegistryPropertyW(..., SPDRP_HARDWAREID, ...)`.
pub(super) fn multi_sz_utf16_bytes(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .chain([0u16, 0u16])
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// Owns a newly registered root-enumerated `ROOT\SteamStreamingSpeakers` devnode until
/// `DiInstallDriverW` binds Valve's INF to it; removes the node on drop if the INF install
/// fails so no broken yellow-bang device is left behind.
struct CreatedDevnode {
    set: HDEVINFO,
    device: SP_DEVINFO_DATA,
    registered: bool,
    committed: bool,
}

impl CreatedDevnode {
    fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for CreatedDevnode {
    fn drop(&mut self) {
        // SAFETY: `self.set` and `self.device` are owned by this guard and destroyed once.
        unsafe {
            if self.registered && !self.committed {
                let _ = SetupDiCallClassInstaller(DIF_REMOVE, self.set, Some(&self.device));
            }
            let _ = SetupDiDestroyDeviceInfoList(self.set);
        }
    }
}

/// Ensures a root-enumerated `ROOT\SteamStreamingSpeakers` PnP devnode exists before
/// `DiInstallDriverW` runs. `DiInstallDriverW` only binds drivers to existing matching
/// devices and does not instantiate missing root-enumerated virtual devices (#322).
fn ensure_steam_speakers_devnode() -> Result<Option<CreatedDevnode>> {
    let (_, candidates, complete) = butterpollo_win_pnp::enumerate_present_candidates(
        butterpollo_win_pnp::EnumScope::ClassGuid(GUID_DEVCLASS_MEDIA),
        MEDIA_ENUM_CAP,
        STEAM_SPEAKERS_HARDWARE_ID,
    )?;
    if !candidates.is_empty() || !complete {
        return Ok(None);
    }
    let name = crate::text::to_wide(STEAM_SPEAKERS_DEVICE_NAME);
    let hwid = multi_sz_utf16_bytes(STEAM_SPEAKERS_HARDWARE_ID);
    // SAFETY: valid MEDIA setup class GUID, NUL-terminated device name, double-NUL-terminated
    // UTF-16 hardware ID buffer, and RAII cleanup via `CreatedDevnode` on any failure.
    unsafe {
        let set = SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_MEDIA), None)?;
        let mut guard = CreatedDevnode {
            set,
            device: SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            },
            registered: false,
            committed: false,
        };
        SetupDiCreateDeviceInfoW(
            guard.set,
            PCWSTR(name.as_ptr()),
            &GUID_DEVCLASS_MEDIA,
            PCWSTR::null(),
            None,
            DICD_GENERATE_ID,
            Some(&mut guard.device),
        )?;
        SetupDiSetDeviceRegistryPropertyW(
            guard.set,
            &mut guard.device,
            SPDRP_HARDWAREID,
            Some(&hwid),
        )?;
        SetupDiCallClassInstaller(DIF_REGISTERDEVICE, guard.set, Some(&guard.device))?;
        guard.registered = true;
        tracing::info!(
            hardware_id = STEAM_SPEAKERS_HARDWARE_ID,
            "created missing root-enumerated Steam Streaming Speakers devnode"
        );
        Ok(Some(guard))
    }
}

/// Install Steam Streaming Speakers when Steam provides them and none exist.
/// Best effort: streaming continues on another endpoint if this fails.
fn install_steam(config: &Config, endpoints: &[Endpoint]) -> bool {
    match try_install_steam(config, endpoints) {
        Ok(installed) => installed,
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "Steam Streaming Speakers could not be installed");
            false
        }
    }
}

fn try_install_steam(config: &Config, endpoints: &[Endpoint]) -> Result<bool> {
    if endpoints.iter().any(|endpoint| endpoint.virtual_sink)
        || !config.boolean("install_steam_audio_drivers", true)
    {
        return Ok(false);
    }
    if has_disabled_virtual_sink(&disabled_endpoints().unwrap_or_default()) {
        return Ok(false);
    }
    let Some(inf) = steam_inf() else {
        return Ok(false);
    };
    let created = match ensure_steam_speakers_devnode() {
        Ok(node) => node,
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                "could not check or create Steam Streaming Speakers devnode; continuing with INF install"
            );
            None
        }
    };
    let file = crate::text::to_wide(&inf.to_string_lossy());
    // SAFETY: `file` is NUL-terminated and outlives the call.
    unsafe {
        DiInstallDriverW(None, PCWSTR(file.as_ptr()), DIIRFLAG_FORCE_INF, None)?;
    }
    if let Some(node) = created {
        node.commit();
    }
    Ok(true)
}
