//! Resolve the selected D3D11 device to its current DXGI adapter and installed Intel driver.
//! The monitor's adapter can be different on hybrid laptops and virtual displays.

use crate::capture::{Device, adapter_pnp_id};
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};
use windows::{
    Win32::{
        Devices::DeviceAndDriverInstallation::SetupGetInfDriverStoreLocationW,
        Graphics::Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1},
        System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW},
    },
    core::{HSTRING, Interface, PCWSTR},
};

pub(super) struct Adapter {
    pub(super) index: u32,
    pub(super) vpl: Option<PathBuf>,
    pub(super) media_sdk: Option<PathBuf>,
    pub(super) package: Option<PathBuf>,
}

impl Adapter {
    pub(super) fn resolve(device: &Device) -> Result<Self> {
        // SAFETY: DXGI objects remain live during enumeration. A new factory
        // reflects driver resets and reordering since capture started.
        let (index, luid) = unsafe {
            let desc = device
                .device
                .cast::<IDXGIDevice>()?
                .GetAdapter()?
                .GetDesc()?;
            ensure!(
                butterpollo_media_policy::encoder_gpu::is_intel(desc.VendorId),
                "Quick Sync requires the selected Intel D3D11 device"
            );
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let index = (0..32)
                .find(|&index| {
                    factory
                        .EnumAdapters1(index)
                        .and_then(|a| a.GetDesc1())
                        .is_ok_and(|a| a.AdapterLuid == desc.AdapterLuid)
                })
                .context("the Intel capture adapter disappeared")?;
            (index, desc.AdapterLuid)
        };
        let driver = adapter_pnp_id(luid)
            .and_then(|id| value(&format!(r"SYSTEM\CurrentControlSet\Enum\{id}"), "Driver"))
            .map(|key| format!(r"SYSTEM\CurrentControlSet\Control\Class\{key}"));
        // Intel drivers may publish separate locations for each media runtime,
        // including subdirectories outside the display INF's directory.
        let installed = |name| value(driver.as_deref()?, name).map(PathBuf::from);
        Ok(Self {
            index,
            vpl: installed("DriverStorePathForVPL"),
            media_sdk: installed("DriverStorePathForMediaSDK"),
            package: driver.as_deref().and_then(driver_package),
        })
    }
}

/// Read a string from the hardware instance or its driver software key.
fn value(key: &str, name: &str) -> Option<String> {
    let mut buffer = [0u16; 512];
    let mut bytes = size_of_val(&buffer) as u32;
    // SAFETY: both HSTRINGs live for the call. The byte count describes the
    // full writable array and RegGetValueW includes the string terminator.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(key),
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .ok()
        .ok()?;
    }
    let text = buffer.get(..bytes as usize / 2)?.strip_suffix(&[0])?;
    String::from_utf16(text).ok()
}

fn driver_package(key: &str) -> Option<PathBuf> {
    let inf = value(key, "InfPath")?;
    if Path::new(&inf).file_name()?.to_str()? != inf || !inf.to_ascii_lowercase().ends_with(".inf")
    {
        return None;
    }
    let mut path = [0u16; 1024];
    // SAFETY: the published INF name is NUL terminated and the output
    // capacity is passed by windows-rs. The caller verifies the canonical
    // package path is inside the Windows driver store before loading any DLL.
    unsafe {
        SetupGetInfDriverStoreLocationW(&HSTRING::from(inf), None, PCWSTR::null(), &mut path, None)
            .ok()?;
    }
    let end = path.iter().position(|&w| w == 0)?;
    let path = PathBuf::from(String::from_utf16(&path[..end]).ok()?);
    path.parent().map(Path::to_owned)
}
