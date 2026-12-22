//! Shared SetupAPI / CfgMgr32 helpers for bounded inspection and recovery of
//! Rubylight's own Windows PnP devnodes (virtual display and virtual gamepad).
#![cfg(windows)]

use anyhow::Result;
use std::mem::size_of;
use windows::{
    Win32::{
        Devices::DeviceAndDriverInstallation::*,
        Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS},
    },
    core::{GUID, PCWSTR},
};

/// Owns a SetupAPI device information set and destroys it on drop.
pub struct DeviceSet(HDEVINFO);

impl DeviceSet {
    pub fn raw(&self) -> HDEVINFO {
        self.0
    }
}

impl Drop for DeviceSet {
    fn drop(&mut self) {
        // SAFETY: this value owns the SetupAPI set and closes it once.
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

/// Present-device enumeration scope for [`enumerate_present_candidates`].
#[derive(Clone, Copy)]
pub enum EnumScope {
    /// Enumerate present devices belonging to a single Windows setup class GUID.
    ClassGuid(GUID),
    /// Enumerate present devices across all setup classes under one enumerator (e.g. `ROOT`).
    Enumerator(PCWSTR),
}

/// Outcome of [`restart_verified_devnode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartOutcome {
    /// Eligibility check returned `false`; no restart was attempted.
    NotEligible,
    /// `DIF_PROPERTYCHANGE` completed and Windows did not request a reboot.
    Restarted,
    /// Device install params already required setup/reboot before mutation.
    RequiresSetupOrReboot,
    /// `DIF_PROPERTYCHANGE` was invoked, and Windows deferred completion until reboot.
    DeferredUntilReboot,
}

/// Case-insensitive check whether `hardware_ids` contains `expected`.
pub fn has_hardware_id(hardware_ids: &[String], expected: &str) -> bool {
    hardware_ids
        .iter()
        .any(|id| id.eq_ignore_ascii_case(expected))
}

/// Read a UTF-16 `REG_SZ` or `REG_MULTI_SZ` device registry property.
pub fn registry_strings(
    set: HDEVINFO,
    device: &SP_DEVINFO_DATA,
    property: SETUP_DI_REGISTRY_PROPERTY,
) -> Result<Vec<String>> {
    const MAX_PROPERTY_BYTES: usize = 65_536;
    let mut stack_buf = [0u8; 512];
    let mut size = 0u32;
    let mut heap_buf: Vec<u8>;
    // SAFETY: device belongs to the live set; the writable buffer has the passed size.
    let raw: &[u8] = match unsafe {
        SetupDiGetDeviceRegistryPropertyW(
            set,
            device,
            property,
            None,
            Some(&mut stack_buf),
            Some(&mut size),
        )
    } {
        Ok(()) => {
            anyhow::ensure!(
                size as usize <= stack_buf.len() && size.is_multiple_of(2),
                "invalid device identity property"
            );
            &stack_buf[..size as usize]
        }
        Err(error) if error.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {
            let needed = size as usize;
            anyhow::ensure!(
                needed > 0 && needed <= MAX_PROPERTY_BYTES && needed.is_multiple_of(2),
                "invalid device identity property size"
            );
            heap_buf = vec![0u8; needed];
            size = 0;
            // SAFETY: device belongs to the live set; `heap_buf` holds `needed` writable bytes.
            unsafe {
                SetupDiGetDeviceRegistryPropertyW(
                    set,
                    device,
                    property,
                    None,
                    Some(&mut heap_buf),
                    Some(&mut size),
                )?;
            }
            anyhow::ensure!(
                size as usize <= heap_buf.len() && size.is_multiple_of(2),
                "invalid device identity property"
            );
            &heap_buf[..size as usize]
        }
        Err(error) => return Err(error.into()),
    };
    let words: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    words
        .split(|c| *c == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf16(s).map_err(Into::into))
        .collect()
}

/// Enumerate present devnodes within `scope` up to `cap`, returning those whose
/// `SPDRP_HARDWAREID` matches `hardware_id`, plus whether enumeration reached
/// `ERROR_NO_MORE_ITEMS` (`complete`).
pub fn enumerate_present_candidates(
    scope: EnumScope,
    cap: u32,
    hardware_id: &str,
) -> Result<(DeviceSet, Vec<SP_DEVINFO_DATA>, bool)> {
    // SAFETY: valid class GUID or static enumerator literal; read-only enumeration.
    let handle = unsafe {
        match scope {
            EnumScope::ClassGuid(class) => {
                SetupDiGetClassDevsW(Some(&class), PCWSTR::null(), None, DIGCF_PRESENT)?
            }
            EnumScope::Enumerator(enumerator) => {
                SetupDiGetClassDevsW(None, enumerator, None, DIGCF_ALLCLASSES | DIGCF_PRESENT)?
            }
        }
    };
    let set = DeviceSet(handle);
    let mut candidates = Vec::new();
    let mut complete = false;
    for index in 0..cap {
        let mut device = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: correctly sized output structure and a live device set.
        match unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut device) } {
            Ok(()) => {
                if registry_strings(set.0, &device, SPDRP_HARDWAREID)
                    .is_ok_and(|ids| has_hardware_id(&ids, hardware_id))
                {
                    candidates.push(device);
                }
            }
            Err(error) if error.code() == ERROR_NO_MORE_ITEMS.to_hresult() => {
                complete = true;
                break;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok((set, candidates, complete))
}

/// Query `CM_Get_DevNode_Status` for a present `devinst`.
pub fn devnode_status(
    devinst: u32,
) -> std::result::Result<(CM_DEVNODE_STATUS_FLAGS, CM_PROB), CONFIGRET> {
    let mut status = CM_DEVNODE_STATUS_FLAGS::default();
    let mut problem = CM_PROB::default();
    // SAFETY: both outputs are live and caller passes a DevInst from a present device set.
    let result = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, devinst, 0) };
    if result == CR_SUCCESS {
        Ok((status, problem))
    } else {
        Err(result)
    }
}

/// Read `SP_DEVINSTALL_PARAMS_W::Flags` for a device in `set`.
pub fn install_flags(set: HDEVINFO, device: &SP_DEVINFO_DATA) -> Result<u32> {
    let mut install = SP_DEVINSTALL_PARAMS_W {
        cbSize: size_of::<SP_DEVINSTALL_PARAMS_W>() as u32,
        ..Default::default()
    };
    // SAFETY: device and correctly sized output belong to the live set.
    unsafe {
        SetupDiGetDeviceInstallParamsW(set, Some(device), &mut install)?;
    }
    Ok(install.Flags.0)
}

/// Restart one verified failed devnode via `DIF_PROPERTYCHANGE` (`DICS_PROPCHANGE`).
///
/// Calls `check_eligible` before inspecting install params and again immediately
/// before issuing `DIF_PROPERTYCHANGE` so a device that recovered while enumerating
/// is never disturbed. Sets `*attempted = true` only when `DIF_PROPERTYCHANGE` is
/// actually invoked.
pub fn restart_verified_devnode(
    set: HDEVINFO,
    device: &SP_DEVINFO_DATA,
    mut check_eligible: impl FnMut(HDEVINFO, &SP_DEVINFO_DATA) -> Result<bool>,
    attempted: &mut bool,
) -> Result<RestartOutcome> {
    if !check_eligible(set, device)? {
        return Ok(RestartOutcome::NotEligible);
    }
    let pre_flags = install_flags(set, device)?;
    if pre_flags & (DI_DONOTCALLCONFIGMG | DI_NEEDREBOOT | DI_NEEDRESTART).0 != 0 {
        return Ok(RestartOutcome::RequiresSetupOrReboot);
    }
    // Re-read immediately before the mutation: it may have recovered while enumerating.
    if !check_eligible(set, device)? {
        return Ok(RestartOutcome::NotEligible);
    }
    let change = SP_PROPCHANGE_PARAMS {
        ClassInstallHeader: SP_CLASSINSTALL_HEADER {
            cbSize: size_of::<SP_CLASSINSTALL_HEADER>() as u32,
            InstallFunction: DIF_PROPERTYCHANGE,
        },
        StateChange: DICS_PROPCHANGE,
        Scope: DICS_FLAG_CONFIGSPECIFIC,
        HwProfile: 0,
    };
    // SAFETY: parameters describe a restart of this one verified failed devnode. No
    // disable/enable, device installation, physical hardware operation or reboot is requested.
    unsafe {
        SetupDiSetClassInstallParamsW(
            set,
            Some(device),
            Some(&change.ClassInstallHeader),
            size_of::<SP_PROPCHANGE_PARAMS>() as u32,
        )?;
        *attempted = true;
        let call_result = SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, set, Some(device));
        let _ = SetupDiSetClassInstallParamsW(set, Some(device), None, 0);
        call_result?;
    }
    let post_flags = install_flags(set, device)?;
    if post_flags & (DI_NEEDREBOOT | DI_NEEDRESTART).0 != 0 {
        return Ok(RestartOutcome::DeferredUntilReboot);
    }
    Ok(RestartOutcome::Restarted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_hardware_id_matches_case_insensitively() {
        let ids = vec![r"Root\RubylightVirtualGamepad".to_owned()];
        assert!(has_hardware_id(&ids, r"ROOT\RUBYLIGHTVIRTUALGAMEPAD"));
        assert!(!has_hardware_id(&ids, r"PCI\VEN_1002"));
        assert!(!has_hardware_id(&[], r"Root\RubylightVirtualGamepad"));
    }
}
