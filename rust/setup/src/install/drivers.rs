//! Virtual display, gamepad and USBip driver setup; their repair is in
//! `driver_repair`.
use super::profile;
use crate::{detect, log::line, system, ui::Progress};
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// Set up the drivers with the scripts in `install`. Setup, an in-app update
/// and the service's repair take turns: two driver scripts at once would
/// stop and restart the service and the device under each other.
pub(crate) fn install_drivers(
    install: &Path,
    display: bool,
    gamepad: bool,
    usbip: bool,
    progress: &Progress,
    notes: &mut Vec<String>,
) -> bool {
    let Some(_turn) = driver_lock(Duration::from_secs(900)) else {
        // The lock is released by the OS when its holder dies, so not getting it means a
        // live setup is installing drivers now (a full install legitimately takes longer
        // than the wait). Running the scripts anyway would recreate the concurrency the
        // lock exists to prevent; skip and let the service's repair try again later.
        notes.push(
            "Driver setup skipped: another Rubylight setup is installing drivers right now, \
             or the driver setup lock could not be taken (see the setup log). \
             The Rubylight service tries again within a day, or run \
             \"butterpollo-setup.exe --repair-drivers --now\" in an administrator shell."
                .into(),
        );
        return false;
    };
    run_drivers(install, display, gamepad, usbip, progress, notes)
}
pub(super) fn run_drivers(
    install: &Path,
    display: bool,
    gamepad: bool,
    usbip: bool,
    progress: &Progress,
    notes: &mut Vec<String>,
) -> bool {
    let mut restart_needed = false;
    if display {
        restart_needed |= display_step(install, progress, notes).0;
    }
    if gamepad {
        restart_needed |= gamepad_step(install, progress, notes).0;
    }

    if usbip {
        let script = install.join("drivers\\usbip\\install.ps1");
        if script.is_file() {
            progress.set("Installing Steam Deck and DualSense USB audio and haptics…");
            restart_needed |=
                run_driver_script(install, &script, &[], notes, "USB audio and haptics");
        } else {
            notes.push("The USB audio and haptics package is missing. Run the complete Rubylight installer to add it.".into());
        }
    }
    restart_needed
}

/// Outcome of a single driver installation/repair step.
pub(super) struct DriverStepOutcome {
    pub(super) restart: bool,
    pub(super) own_notes: usize,
    /// True once `system::run_as_system` actually launched and completed execution (even if
    /// the script itself returned warnings/errors); false when task creation/launch failed.
    pub(super) executed: bool,
    /// True when Windows is too old for the virtual display driver and setup
    /// skipped it without running its script: a reported skip, not a repair.
    pub(super) unsupported: bool,
}

/// Rubylight's virtual gamepad driver, then the removal of the earlier virtual
/// gamepad driver it replaces. Returns whether Windows must restart and how
/// many notes the driver's own step added.
pub(super) fn gamepad_step(
    install: &Path,
    progress: &Progress,
    notes: &mut Vec<String>,
) -> (bool, usize) {
    let outcome = gamepad_step_outcome(install, progress, notes);
    (outcome.restart, outcome.own_notes)
}

pub(super) fn gamepad_step_outcome(
    install: &Path,
    progress: &Progress,
    notes: &mut Vec<String>,
) -> DriverStepOutcome {
    let before = notes.len();
    let before_device = inspect_gamepad_device();
    let (mut restart_needed, executed) = rubylight_gamepad_driver(install, progress, notes);
    let gamepad_notes = notes.len() - before;
    let settle_outcome = if executed && gamepad_notes == 0 && !restart_needed {
        let outcome = settle_gamepad_device_after_install(before_device.as_ref());
        restart_needed |= outcome == SettleOutcome::RestartRequired;
        outcome
    } else if restart_needed {
        SettleOutcome::RestartRequired
    } else {
        SettleOutcome::Unconfirmed
    };
    // Rubylight's own driver uses Root\RubylightVirtualGamepad cleanly alongside
    // another host. Remove the legacy virtual gamepad driver only when not
    // installing side by side and the new driver settled as Ready without reboot.
    if should_remove_legacy_gamepad(detect::side_by_side(), gamepad_notes > 0, settle_outcome) {
        restart_needed |= remove_libvirtualgamepad(progress, notes);
    }
    DriverStepOutcome {
        restart: restart_needed,
        own_notes: gamepad_notes,
        executed,
        unsupported: false,
    }
}

/// Tri-state outcome of settling `Root\RubylightVirtualGamepad` after running its
/// install script (#269).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SettleOutcome {
    /// The devnode is started with an active device interface and no pending reboot.
    Ready,
    /// The devnode was missing, disabled, or did not finish settling before timeout.
    Unconfirmed,
    /// Windows or `pnputil /restart-device` reported a pending restart.
    RestartRequired,
}

/// Whether Rubylight's virtual gamepad driver is confirmed ready to replace the
/// legacy virtual gamepad driver: not side by side, no error notes, and the
/// post-install settle check returned [`SettleOutcome::Ready`].
pub(super) fn should_remove_legacy_gamepad(
    side_by_side: bool,
    noted: bool,
    settle_outcome: SettleOutcome,
) -> bool {
    !side_by_side && !noted && settle_outcome == SettleOutcome::Ready
}

/// Hardware ID of Rubylight's first-party virtual gamepad/VHF input driver.
const RUBYLIGHT_GAMEPAD_HWID: &str = r"Root\RubylightVirtualGamepad";
/// Device interface GUID registered by `rubylight-vgamepad` once started.
const RUBYLIGHT_GAMEPAD_INTERFACE: windows::core::GUID =
    windows::core::GUID::from_u128(0xb8a3e710_4f2d_4c91_9a18_6e2f5b841a01);
const GAMEPAD_SETTLE_TIMEOUT: Duration = Duration::from_secs(30);
const GAMEPAD_SETTLE_POLL: Duration = Duration::from_millis(500);

/// PnP snapshot of `Root\RubylightVirtualGamepad` before/after running its install script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GamepadDeviceSnapshot {
    pub(super) instance_id: String,
    /// `SPDRP_DRIVER` registry key; changes whenever Windows switches the device to a new driver package.
    pub(super) driver_key: Option<String>,
    pub(super) started: bool,
    pub(super) disabled: bool,
    pub(super) restart_required: bool,
    pub(super) interface_present: bool,
}

/// Post-install action needed to ensure `Root\RubylightVirtualGamepad` is settled before
/// setup starts the Rubylight service (#269).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum GamepadPostInstallAction {
    Ready,
    RestartRequired,
    RestartAndSettle(String),
    WaitToSettle,
    None,
}

pub(super) fn gamepad_post_install_action(
    before: Option<&GamepadDeviceSnapshot>,
    after: Option<&GamepadDeviceSnapshot>,
) -> GamepadPostInstallAction {
    let Some(after) = after else {
        return GamepadPostInstallAction::None;
    };
    if after.disabled {
        return GamepadPostInstallAction::None;
    }
    if after.restart_required {
        return GamepadPostInstallAction::RestartRequired;
    }
    // `pnputil /add-driver /install` upgrades an existing devnode directly when the new INF
    // ranks higher, leaving the install script's own `$packageChanged` flag false. Restart
    // and wait for `DN_STARTED` + active device interface whenever the driver binding changed
    // or the device has not finished starting, so the new host never opens a half-restarted stack.
    let driver_changed = before.is_some_and(|prev| prev.driver_key != after.driver_key);
    if driver_changed || !after.started {
        return GamepadPostInstallAction::RestartAndSettle(after.instance_id.clone());
    }
    if !after.interface_present {
        return GamepadPostInstallAction::WaitToSettle;
    }
    GamepadPostInstallAction::Ready
}

pub(super) fn settle_gamepad_device_with(
    before: Option<&GamepadDeviceSnapshot>,
    mut inspect: impl FnMut() -> Option<GamepadDeviceSnapshot>,
    mut restart_device: impl FnMut(&str) -> anyhow::Result<i32>,
    mut sleep: impl FnMut(Duration),
    timeout: Duration,
    poll: Duration,
) -> SettleOutcome {
    let after = inspect();
    match gamepad_post_install_action(before, after.as_ref()) {
        GamepadPostInstallAction::Ready => SettleOutcome::Ready,
        GamepadPostInstallAction::None => SettleOutcome::Unconfirmed,
        GamepadPostInstallAction::RestartRequired => {
            line("virtual gamepad device reports a pending Windows restart after driver update");
            SettleOutcome::RestartRequired
        }
        GamepadPostInstallAction::RestartAndSettle(instance_id) => {
            line(format!(
                "restarting virtual gamepad device {instance_id} so the updated driver settles"
            ));
            match restart_device(&instance_id) {
                Ok(3010) => {
                    line(format!(
                        "pnputil /restart-device {instance_id} requested a Windows restart (3010)"
                    ));
                    return SettleOutcome::RestartRequired;
                }
                Ok(0) => {}
                Ok(code) => {
                    line(format!(
                        "warning: pnputil /restart-device {instance_id} exited with code {code}"
                    ));
                }
                Err(error) => {
                    line(format!(
                        "warning: could not restart virtual gamepad device {instance_id}: {error:#}"
                    ));
                }
            }
            wait_for_gamepad_settled(&mut inspect, &mut sleep, timeout, poll)
        }
        GamepadPostInstallAction::WaitToSettle => {
            wait_for_gamepad_settled(&mut inspect, &mut sleep, timeout, poll)
        }
    }
}

fn wait_for_gamepad_settled(
    inspect: &mut impl FnMut() -> Option<GamepadDeviceSnapshot>,
    sleep: &mut impl FnMut(Duration),
    timeout: Duration,
    poll: Duration,
) -> SettleOutcome {
    let mut elapsed = Duration::ZERO;
    loop {
        if let Some(state) = inspect() {
            if state.restart_required {
                line("virtual gamepad device requires a Windows restart after settling");
                return SettleOutcome::RestartRequired;
            }
            if state.disabled {
                return SettleOutcome::Unconfirmed;
            }
            if state.started && state.interface_present {
                return SettleOutcome::Ready;
            }
        }
        if elapsed >= timeout {
            line(
                "warning: virtual gamepad device did not finish settling before starting the host",
            );
            return SettleOutcome::Unconfirmed;
        }
        let step = poll.min(timeout.saturating_sub(elapsed));
        if step.is_zero() {
            return SettleOutcome::Unconfirmed;
        }
        sleep(step);
        elapsed = elapsed.saturating_add(step);
    }
}

fn settle_gamepad_device_after_install(before: Option<&GamepadDeviceSnapshot>) -> SettleOutcome {
    settle_gamepad_device_with(
        before,
        inspect_gamepad_device,
        |instance_id| {
            Ok(system::run(
                &system::system32("pnputil.exe"),
                &["/restart-device", instance_id],
                Duration::from_secs(60),
            )?
            .0)
        },
        std::thread::sleep,
        GAMEPAD_SETTLE_TIMEOUT,
        GAMEPAD_SETTLE_POLL,
    )
}

fn gamepad_interface_present() -> bool {
    use windows::{
        Win32::Devices::DeviceAndDriverInstallation::{
            DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
            SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        },
        core::PCWSTR,
    };
    // SAFETY: valid device interface GUID and sized output struct; set destroyed once.
    unsafe {
        let Ok(set) = SetupDiGetClassDevsW(
            Some(&RUBYLIGHT_GAMEPAD_INTERFACE),
            PCWSTR::null(),
            None,
            DIGCF_DEVICEINTERFACE | DIGCF_PRESENT,
        ) else {
            return false;
        };
        let mut iface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        let present =
            SetupDiEnumDeviceInterfaces(set, None, &RUBYLIGHT_GAMEPAD_INTERFACE, 0, &mut iface)
                .is_ok();
        let _ = SetupDiDestroyDeviceInfoList(set);
        present
    }
}

fn setup_reg_strings(
    set: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    device: &windows::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA,
    property: windows::Win32::Devices::DeviceAndDriverInstallation::SETUP_DI_REGISTRY_PROPERTY,
) -> Option<Vec<String>> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::SetupDiGetDeviceRegistryPropertyW;
    let mut bytes = vec![0u8; 8192];
    let mut size = 0u32;
    // SAFETY: `device` belongs to `set` and `bytes` is writable for its length.
    unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            set,
            device,
            property,
            None,
            Some(&mut bytes),
            Some(&mut size),
        )
        .ok()?;
    }
    if size as usize > bytes.len() || !size.is_multiple_of(2) {
        return None;
    }
    let words: Vec<u16> = bytes[..size as usize]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_le_bytes(*b))
        .collect();
    Some(
        words
            .split(|c| *c == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect(),
    )
}

fn inspect_gamepad_device() -> Option<GamepadDeviceSnapshot> {
    use windows::{
        Win32::{
            Devices::DeviceAndDriverInstallation::{
                CM_DEVNODE_STATUS_FLAGS, CM_PROB, CM_PROB_DISABLED, CM_PROB_DISABLED_SERVICE,
                CM_PROB_NEED_RESTART, CONFIGRET, CR_FAILURE, CR_SUCCESS, DI_NEEDREBOOT,
                DI_NEEDRESTART, DIGCF_ALLCLASSES, DIGCF_PRESENT, DN_HAS_PROBLEM, DN_STARTED,
                HDEVINFO, SP_DEVINFO_DATA, SP_DEVINSTALL_PARAMS_W, SPDRP_DRIVER, SPDRP_HARDWAREID,
                SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
                SetupDiGetDeviceInstallParamsW, SetupDiGetDeviceInstanceIdW,
            },
            Foundation::FreeLibrary,
            System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        },
        core::{s, w},
    };
    type GetDevNodeStatus = unsafe extern "system" fn(
        *mut CM_DEVNODE_STATUS_FLAGS,
        *mut CM_PROB,
        u32,
        u32,
    ) -> CONFIGRET;
    struct DevSet(HDEVINFO);
    impl Drop for DevSet {
        fn drop(&mut self) {
            // SAFETY: `self.0` was returned by `SetupDiGetClassDevsW` and is destroyed once here.
            let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
        }
    }
    // SAFETY: static `"ROOT"` enumerator literal; read-only enumeration of present ROOT devnodes.
    let set = DevSet(
        unsafe { SetupDiGetClassDevsW(None, w!("ROOT"), None, DIGCF_ALLCLASSES | DIGCF_PRESENT) }
            .ok()?,
    );
    for index in 0..4096u32 {
        let mut device = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: correctly sized output struct and live device info set.
        if unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut device) }.is_err() {
            break;
        }
        let Some(ids) = setup_reg_strings(set.0, &device, SPDRP_HARDWAREID) else {
            continue;
        };
        if !ids
            .iter()
            .any(|id| id.eq_ignore_ascii_case(RUBYLIGHT_GAMEPAD_HWID))
        {
            continue;
        }
        let mut id_len = 0u32;
        // SAFETY: length query for device instance ID in live set.
        let _ = unsafe { SetupDiGetDeviceInstanceIdW(set.0, &device, None, Some(&mut id_len)) };
        if id_len == 0 || id_len > 1024 {
            return None;
        }
        let mut id_buf = vec![0u16; id_len as usize];
        // SAFETY: `id_buf` holds `id_len` UTF-16 code units.
        unsafe { SetupDiGetDeviceInstanceIdW(set.0, &device, Some(&mut id_buf), None) }.ok()?;
        let len = id_buf.iter().position(|&c| c == 0).unwrap_or(id_buf.len());
        let instance_id = String::from_utf16_lossy(&id_buf[..len]);
        let driver_key = setup_reg_strings(set.0, &device, SPDRP_DRIVER)
            .and_then(|mut values| values.drain(..).next());
        let mut status = CM_DEVNODE_STATUS_FLAGS::default();
        let mut problem = CM_PROB::default();
        // Load `cfgmgr32.dll` strictly from System32 so a planted DLL beside setup.exe in
        // Downloads is never loaded elevated (`cfgmgr32.dll` is not a KnownDLL).
        // SAFETY: `cfgmgr32.dll` is loaded from System32, `device.DevInst` belongs to `set`,
        // and the module handle is freed before returning.
        let cr = unsafe {
            if let Ok(cfgmgr) =
                LoadLibraryExW(w!("cfgmgr32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            {
                let res = match GetProcAddress(cfgmgr, s!("CM_Get_DevNode_Status")) {
                    Some(proc) => {
                        let get_status = std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            GetDevNodeStatus,
                        >(proc);
                        get_status(&mut status, &mut problem, device.DevInst, 0)
                    }
                    None => CR_FAILURE,
                };
                let _ = FreeLibrary(cfgmgr);
                res
            } else {
                CR_FAILURE
            }
        };
        let mut install = SP_DEVINSTALL_PARAMS_W {
            cbSize: size_of::<SP_DEVINSTALL_PARAMS_W>() as u32,
            ..Default::default()
        };
        // SAFETY: `device` and sized `install` belong to `set`.
        let flags = unsafe {
            SetupDiGetDeviceInstallParamsW(set.0, Some(&device), &mut install)
                .ok()
                .map_or(0, |()| install.Flags.0)
        };
        let has_problem = cr == CR_SUCCESS && status.contains(DN_HAS_PROBLEM);
        let disabled =
            has_problem && matches!(problem, CM_PROB_DISABLED | CM_PROB_DISABLED_SERVICE);
        let restart_required = flags & (DI_NEEDREBOOT | DI_NEEDRESTART).0 != 0
            || (has_problem && problem == CM_PROB_NEED_RESTART);
        let started = cr == CR_SUCCESS && status.contains(DN_STARTED) && !has_problem;
        return Some(GamepadDeviceSnapshot {
            instance_id,
            driver_key,
            started,
            disabled,
            restart_required,
            interface_present: gamepad_interface_present(),
        });
    }
    None
}

/// The installer of Rubylight's own virtual gamepad driver in a package.
pub(crate) const RUBYLIGHT_GAMEPAD_SCRIPT: &str = "drivers\\rubylight-gamepad\\install-local.ps1";
/// The earlier gamepad driver's name in notes about removal.
pub(crate) const LIBVIRTUALGAMEPAD: &str = "earlier virtual gamepad";

pub(super) fn rubylight_gamepad_driver(
    install: &Path,
    progress: &Progress,
    notes: &mut Vec<String>,
) -> (bool, bool) {
    let script = install.join(RUBYLIGHT_GAMEPAD_SCRIPT);
    if !script.is_file() {
        notes.push("The virtual gamepad driver is missing from this package. Run the complete Rubylight installer to add it.".into());
        return (false, false);
    }
    progress.set("Installing the virtual gamepad driver…");
    run_driver_script_outcome(
        install,
        &script,
        &["-InstallerBestEffort"],
        notes,
        "virtual gamepad",
    )
}

pub(super) fn remove_libvirtualgamepad(progress: &Progress, notes: &mut Vec<String>) -> bool {
    progress.set("Removing the earlier virtual gamepad driver…");
    let removal = crate::libvirtualgamepad::remove(&mut crate::libvirtualdisplay::Native);
    notes.extend(driver_removal_note(&removal, LIBVIRTUALGAMEPAD));
    removal.restart
}

/// Rubylight's display driver, then the removal of libvirtualdisplay it
/// replaces. Returns whether Windows must restart and how many notes the
/// driver's own step added (the removal's come after them).
pub(super) fn display_step(
    install: &Path,
    progress: &Progress,
    notes: &mut Vec<String>,
) -> (bool, usize) {
    let outcome = display_step_outcome(install, progress, notes);
    (outcome.restart, outcome.own_notes)
}

pub(super) fn display_step_outcome(
    install: &Path,
    progress: &Progress,
    notes: &mut Vec<String>,
) -> DriverStepOutcome {
    display_step_for_build_outcome(install, progress, notes, system::windows_build())
}

#[cfg(test)]
pub(super) fn display_step_for_build(
    install: &Path,
    progress: &Progress,
    notes: &mut Vec<String>,
    build: Option<u32>,
) -> (bool, usize) {
    let outcome = display_step_for_build_outcome(install, progress, notes, build);
    (outcome.restart, outcome.own_notes)
}

pub(super) fn display_step_for_build_outcome(
    install: &Path,
    progress: &Progress,
    notes: &mut Vec<String>,
    build: Option<u32>,
) -> DriverStepOutcome {
    if !system::virtual_display_supported(build) {
        return unsupported_display_step(notes, build);
    }
    let before = notes.len();
    let (mut restart_needed, executed) =
        rubylight_display_driver_for_build_outcome(install, progress, notes, build);
    let display_notes = notes.len() - before;
    // Rubylight's own driver replaced libvirtualdisplay. The old one goes
    // once the new device runs; where Windows refused the new driver or
    // its install failed, nothing uses the old one and it stays. A host kept
    // side by side may still use it, in any run: install, update or repair.
    if libvirtualdisplay_replaced(detect::side_by_side(), display_notes > 0, restart_needed) {
        restart_needed |= remove_libvirtualdisplay(progress, notes);
    }
    DriverStepOutcome {
        restart: restart_needed,
        own_notes: display_notes,
        executed,
        unsupported: false,
    }
}
/// The registry key whose `Problem` value the host shows in the console when
/// the virtual display driver cannot open (`driver.rs` in the display crate).
pub(super) const VIRTUAL_DISPLAY_STATE: &str = "SOFTWARE\\Rubylight\\VirtualDisplay";
/// Why there is no virtual display driver on this Windows, in the words the
/// driver's install script uses for its `DRIVER_UNSUPPORTED` line.
pub(super) fn unsupported_display_text(build: Option<u32>) -> String {
    format!(
        "Rubylight's virtual display driver requires Windows 11 23H2 or later (IddCx 1.10, build {}; this PC is on build {}), so streams use a physical display.",
        system::IDDCX_1_10_BUILD,
        build.unwrap_or_default()
    )
}
/// Record why the driver is unavailable where the host reads it, so the
/// console explains instead of a bare "not installed". Best effort: a
/// failure here must not fail the install that already succeeded.
pub(super) fn record_display_problem(text: &str) {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    if let Err(error) = system::write_key(
        HKEY_LOCAL_MACHINE,
        VIRTUAL_DISPLAY_STATE,
        &[("Problem", system::Value::Text(text))],
    ) {
        line(format!(
            "warning: could not record why the virtual display driver is unavailable: {error:#}"
        ));
    }
}
/// The skipped virtual display driver on a Windows below IddCx 1.10: a
/// user-facing note (not only a log line) and the recorded `Problem`. The
/// legacy driver is not removed: the new one never ran, so nothing has
/// replaced it.
pub(super) fn unsupported_display_step(
    notes: &mut Vec<String>,
    build: Option<u32>,
) -> DriverStepOutcome {
    let text = unsupported_display_text(build);
    line(format!("skipping virtual display driver: {text}"));
    // Only this PC's real build: a forced build (a unit probe) must not
    // write a Problem for a Windows that is not the one running.
    if build == system::windows_build() {
        record_display_problem(&text);
    }
    notes.push(format!(
        "The virtual display driver was not installed: {text}"
    ));
    DriverStepOutcome {
        restart: false,
        own_notes: 1,
        executed: false,
        unsupported: true,
    }
}
/// The installer of Rubylight's own display driver in a package.
pub(crate) const RUBYLIGHT_DISPLAY_SCRIPT: &str = "drivers\\rubylight-display\\install-local.ps1";
/// The driver's name in notes about that removal.
pub(crate) const LIBVIRTUALDISPLAY: &str = "old libvirtualdisplay";
/// Set up Rubylight's display driver (again, which also updates it) when `build`
/// supports IddCx 1.10. Returns whether Windows needs a restart.
#[cfg(test)]
pub(super) fn rubylight_display_driver_for_build(
    install: &Path,
    progress: &Progress,
    notes: &mut Vec<String>,
    build: Option<u32>,
) -> bool {
    rubylight_display_driver_for_build_outcome(install, progress, notes, build).0
}

fn rubylight_display_driver_for_build_outcome(
    install: &Path,
    progress: &Progress,
    notes: &mut Vec<String>,
    build: Option<u32>,
) -> (bool, bool) {
    if !system::virtual_display_supported(build) {
        let _ = unsupported_display_step(notes, build);
        return (false, false);
    }
    let script = install.join(RUBYLIGHT_DISPLAY_SCRIPT);
    if !script.is_file() {
        notes.push("The virtual display driver is missing from this package. Run the complete Rubylight installer to add it.".into());
        return (false, false);
    }
    progress.set("Installing the virtual display driver…");
    run_driver_script_outcome(
        install,
        &script,
        &["-InstallerBestEffort"],
        notes,
        "virtual display",
    )
}
/// Whether Rubylight's display driver step left a running device: no note
/// (a refusing policy, a failed install, a missing package) and no restart
/// still pending before the device starts. Side by side it replaces nothing.
pub(super) fn libvirtualdisplay_replaced(
    side_by_side: bool,
    noted: bool,
    restart_pending: bool,
) -> bool {
    !side_by_side && !noted && !restart_pending
}
/// Remove libvirtualdisplay's device, driver packages and HDR layer, best
/// effort. Returns whether Windows needs a restart.
pub(super) fn remove_libvirtualdisplay(progress: &Progress, notes: &mut Vec<String>) -> bool {
    progress.set("Removing the old virtual display driver…");
    let removal = crate::libvirtualdisplay::remove(&mut crate::libvirtualdisplay::Native);
    notes.extend(libvirtualdisplay_note(&removal));
    removal.restart
}
/// The note for a removal that failed: setup tries again on its next run.
pub(super) fn libvirtualdisplay_note(
    removal: &crate::libvirtualdisplay::Removal,
) -> Option<String> {
    driver_removal_note(removal, LIBVIRTUALDISPLAY)
}
pub(super) fn driver_removal_note(
    removal: &crate::libvirtualdisplay::Removal,
    name: &str,
) -> Option<String> {
    let error = removal.error.as_ref()?;
    line(format!("warning: removing the {name} driver: {error:#}"));
    Some(format!(
        "The {name} driver could not be removed: {error:#} Setup tries again when it next runs; the setup log has the details."
    ))
}
/// Run a Vibepollo driver script as SYSTEM. A failure is reported, not
/// fatal: the host still starts without the driver. Returns whether Windows
/// needs a restart.
pub(super) fn run_driver_script(
    install: &Path,
    script: &Path,
    args: &[&str],
    notes: &mut Vec<String>,
    name: &str,
) -> bool {
    run_driver_script_outcome(install, script, args, notes, name).0
}

pub(super) fn run_driver_script_outcome(
    install: &Path,
    script: &Path,
    args: &[&str],
    notes: &mut Vec<String>,
    name: &str,
) -> (bool, bool) {
    let script = script.display().to_string();
    let mut arguments = vec![
        "-NoLogo",
        "-NonInteractive",
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        script.as_str(),
    ];
    arguments.extend_from_slice(args);
    let result = system::run_as_system(
        install,
        &format!(
            "{}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
            std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())
        ),
        &arguments,
        Duration::from_secs(600),
    );
    let (code, output) = match result {
        Ok(result) => result,
        Err(error) => {
            line(format!("warning: {error:#}"));
            notes.push(driver_error_note(&error, name));
            return (false, false);
        }
    };
    (driver_result(code, &output, notes, name), true)
}
/// The note for a driver script that gave no result. One still running at
/// the deadline goes on in the background and may yet succeed, so it is not
/// reported as failed.
pub(super) fn driver_error_note(error: &anyhow::Error, name: &str) -> String {
    match error.downcast_ref::<system::StillRunning>() {
        Some(running) => format!(
            "The {name} driver was still being set up after {} s and goes on in the background. If it does not work once that finishes, run setup again.",
            running.seconds
        ),
        None => format!("The {name} driver could not be set up: {error:#}"),
    }
}
pub(super) fn driver_result(code: i32, output: &str, notes: &mut Vec<String>, name: &str) -> bool {
    // This PC refuses the driver as packaged (Smart App Control, S mode, an
    // App Control policy): the script says why and what fixes it, and
    // retrying cannot.
    if let Some(reason) = output
        .lines()
        .find_map(|line| line.split_once("DRIVER_UNSUPPORTED: "))
        .map(|(_, reason)| reason.trim())
        .filter(|reason| !reason.is_empty())
    {
        notes.push(format!("The {name} driver was not installed: {reason}"));
    } else if output.contains("DRIVER_WARNING") || !matches!(code, 0 | 3010) {
        // The scripts name what failed: a blocked certificate or catalog, a
        // tool an antivirus stopped, a DriverStore that kept an old copy.
        let after = |marker: &str| {
            output
                .lines()
                .find_map(|line| line.split_once(marker))
                .map(|(_, reason)| reason.trim())
                .filter(|reason| !reason.is_empty())
        };
        let reason = after("driver action failed: ").or_else(|| after("DRIVER_WARNING: "));
        let retry = if name == "USB audio and haptics" {
            "Run setup again with USB audio and haptics selected; the setup log has the details."
        } else {
            // The service looks for the display and gamepad drivers every
            // minute.
            "The Rubylight service tries again within a day, or run \"butterpollo-setup.exe --repair-drivers --now\" in an administrator shell; the setup log has the details."
        };
        notes.push(match reason {
            Some(reason) => format!("The {name} driver could not be set up: {reason} {retry}"),
            None => format!("The {name} driver reported a problem; see the setup log."),
        });
    }
    code == 3010 || output.contains("RESTART_REQUIRED") || output.contains("A reboot is required")
}
/// Whether `error` means another setup holds the driver lock: `ERROR_SHARING_VIOLATION`
/// (32) from the share-mode-0 lock file, or `ERROR_LOCK_VIOLATION` (33). Any other open
/// failure (a missing profile folder, permissions) is not contention and must not spin.
pub(super) fn lock_contended(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}

/// The one driver setup at a time, waited for up to `wait`. `None` means a live holder
/// (the OS releases the lock when its holder dies) or a lock file that cannot be opened;
/// callers skip driver work then instead of running it unlocked.
pub(super) fn driver_lock(wait: Duration) -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    let profile = profile();
    let _ = std::fs::create_dir_all(&profile);
    let deadline = Instant::now() + wait;
    loop {
        match std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .share_mode(0)
            .open(profile.join("driver-setup.lock"))
        {
            Ok(file) => return Some(file),
            Err(error) if lock_contended(&error) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_secs(1));
            }
            Err(error) => {
                line(format!(
                    "the driver setup lock could not be taken ({error}); skipping driver setup this time"
                ));
                return None;
            }
        }
    }
}
