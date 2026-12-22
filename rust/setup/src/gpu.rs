//! Rubylight streams with an AMD GPU and its AMF encoder, an NVIDIA GPU and
//! its NVENC encoder or an Intel GPU and its Quick Sync encoder, so setup checks
//! for one of them before it installs or updates anything. The decision and its
//! wording are `butterpollo-core`'s `encoder_gpu`; this reads the PC. Intel's
//! Quick Sync dispatcher can live in the driver store, so setup requires no
//! System32 DLL for Intel and leaves it to the host's live encode probe.
//!
//! Adapter discovery tries DXGI first (`CreateDXGIFactory1` -> `EnumAdapters1`,
//! skipping software and Microsoft Basic Render adapters), falls back to
//! SetupAPI (`SetupDiGetClassDevsW(GUID_DEVCLASS_DISPLAY)` + `SPDRP_HARDWAREID`),
//! and finally falls back to the Display adapters registry class keys.
use crate::encoder_gpu::{self, Adapter, Refusal, Runtimes};
use crate::log::line;
use crate::system::{registry_string, subkeys, system32};
use anyhow::{Context, Result};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY};

/// The Display adapters class, whose subkeys 0000, 0001, ... are the display
/// devices that have a driver, including ones Windows has hidden.
const DISPLAY_CLASS: &str =
    "SYSTEM\\CurrentControlSet\\Control\\Class\\{4d36e968-e325-11ce-bfc1-08002be10318}";

/// Microsoft's PCI/DXGI vendor ID (Microsoft Basic Render Driver / WARP).
const MICROSOFT_VENDOR: u32 = 0x1414;
/// Microsoft Basic Render Driver's DXGI device ID.
const BASIC_RENDER_DEVICE: u32 = 0x008c;
/// `DXGI_ADAPTER_FLAG_SOFTWARE` bit.
const DXGI_SOFTWARE_FLAG: u32 = 2;

/// One adapter record returned by DXGI before filtering.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DxgiAdapter {
    name: String,
    vendor_id: u32,
    device_id: u32,
    flags: u32,
}

/// One display device record returned by SetupAPI before filtering.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SetupApiDevice {
    name: String,
    service: String,
    hardware_ids: Vec<String>,
}

/// The PCI vendor in a device ID such as `PCI\VEN_1002&DEV_744C&SUBSYS_...`.
fn pci_vendor(id: &str) -> Option<u32> {
    let id = id.to_ascii_lowercase();
    let digits = id.split("ven_").nth(1)?.get(..4)?;
    u32::from_str_radix(digits, 16).ok()
}

/// First PCI vendor ID found across a device's hardware ID list.
fn pci_vendor_from_ids(ids: &[String]) -> Option<u32> {
    ids.iter().find_map(|id| pci_vendor(id))
}

/// Whether an adapter description names Microsoft's software/basic fallback driver.
fn is_basic_or_software_name(description: &str) -> bool {
    let lower = description.to_ascii_lowercase();
    lower.contains("microsoft basic render") || lower.contains("microsoft basic display")
}

/// Whether a SetupAPI driver service is Windows' software/basic display driver.
fn is_basic_display_service(service: &str) -> bool {
    service.eq_ignore_ascii_case("basicdisplay") || service.eq_ignore_ascii_case("basicrender")
}

/// Reason a DXGI adapter is excluded from hardware adapter detection, or `None` if kept.
fn dxgi_skip_reason(adapter: &DxgiAdapter) -> Option<&'static str> {
    if adapter.flags & DXGI_SOFTWARE_FLAG != 0 {
        return Some("DXGI_ADAPTER_FLAG_SOFTWARE");
    }
    if (adapter.vendor_id, adapter.device_id) == (MICROSOFT_VENDOR, BASIC_RENDER_DEVICE) {
        return Some("Microsoft Basic Render (0x1414:0x008c)");
    }
    if adapter.vendor_id == MICROSOFT_VENDOR {
        return Some("Microsoft software vendor (0x1414)");
    }
    if adapter.vendor_id == 0 {
        return Some("zero vendor ID");
    }
    if is_basic_or_software_name(&adapter.name) {
        return Some("Microsoft Basic Render/Display name");
    }
    None
}

/// Filter raw DXGI adapters down to unique hardware adapters, logging each entry.
fn filter_dxgi_adapters(raw: &[DxgiAdapter]) -> Vec<Adapter> {
    let mut found = Vec::new();
    for (index, item) in raw.iter().enumerate() {
        let name = item.name.trim().to_string();
        if let Some(reason) = dxgi_skip_reason(item) {
            line(format!(
                "gpu(dxgi): [{index}] \"{name}\" (ven=0x{:04x}, dev=0x{:04x}, flags=0x{:x}) -> skipped ({reason})",
                item.vendor_id, item.device_id, item.flags
            ));
            continue;
        }
        line(format!(
            "gpu(dxgi): [{index}] \"{name}\" (ven=0x{:04x}, dev=0x{:04x}, flags=0x{:x}) -> kept",
            item.vendor_id, item.device_id, item.flags
        ));
        let candidate = Adapter {
            name,
            vendor: item.vendor_id,
        };
        if !found.contains(&candidate) {
            found.push(candidate);
        }
    }
    found
}

/// Filter raw SetupAPI display devices down to unique hardware adapters, logging each entry.
fn filter_setupapi_devices(raw: &[SetupApiDevice]) -> Vec<Adapter> {
    let mut found = Vec::new();
    for (index, item) in raw.iter().enumerate() {
        let name = item.name.trim().to_string();
        let ids_summary = if item.hardware_ids.is_empty() {
            "<none>".to_string()
        } else {
            item.hardware_ids.join(", ")
        };
        if is_basic_display_service(&item.service) || is_basic_or_software_name(&name) {
            line(format!(
                "gpu(setupapi): [{index}] \"{name}\" (service=\"{}\", hwids=[{ids_summary}]) -> skipped (Microsoft Basic Display/Render)",
                item.service
            ));
            continue;
        }
        let Some(vendor) = pci_vendor_from_ids(&item.hardware_ids) else {
            line(format!(
                "gpu(setupapi): [{index}] \"{name}\" (service=\"{}\", hwids=[{ids_summary}]) -> skipped (no PCI vendor ID)",
                item.service
            ));
            continue;
        };
        if vendor == MICROSOFT_VENDOR {
            line(format!(
                "gpu(setupapi): [{index}] \"{name}\" (service=\"{}\", ven=0x{vendor:04x}) -> skipped (Microsoft software vendor)",
                item.service
            ));
            continue;
        }
        line(format!(
            "gpu(setupapi): [{index}] \"{name}\" (service=\"{}\", ven=0x{vendor:04x}, hwids=[{ids_summary}]) -> kept",
            item.service
        ));
        let candidate = Adapter { name, vendor };
        if !found.contains(&candidate) {
            found.push(candidate);
        }
    }
    found
}

/// A display device the registry fallback counts: a PCI one, which has a vendor.
/// Virtual displays, Remote Desktop's adapter and Microsoft's Basic Display Adapter
/// match no PCI vendor (or are basic/software drivers) and are not counted.
fn adapter(description: &str, matching_id: &str) -> Option<Adapter> {
    let name = description.trim();
    if is_basic_or_software_name(name) {
        return None;
    }
    let vendor = pci_vendor(matching_id)?;
    if vendor == MICROSOFT_VENDOR {
        return None;
    }
    Some(Adapter {
        name: name.to_string(),
        vendor,
    })
}

/// Enumerate display adapters via DXGI (`CreateDXGIFactory1` -> `EnumAdapters1`).
/// Loads `dxgi.dll` strictly from System32 so a planted DLL beside setup.exe in
/// Downloads is never loaded elevated (`dxgi.dll` is not a KnownDLL).
fn enumerate_dxgi() -> Result<Vec<Adapter>> {
    use windows::{
        Win32::{
            Foundation::{FreeLibrary, HMODULE},
            Graphics::Dxgi::{DXGI_ERROR_NOT_FOUND, IDXGIFactory1},
            System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        },
        core::{GUID, HRESULT, Interface, s, w},
    };
    type CreateFactory1 =
        unsafe extern "system" fn(*const GUID, *mut *mut std::ffi::c_void) -> HRESULT;
    struct Library(HMODULE);
    impl Drop for Library {
        fn drop(&mut self) {
            // SAFETY: `self.0` was loaded by `LoadLibraryExW` and is freed once after COM objects drop.
            let _ = unsafe { FreeLibrary(self.0) };
        }
    }
    // SAFETY: `dxgi.dll` is loaded from System32 and stays loaded until after `factory` drops.
    let _dxgi = Library(
        unsafe { LoadLibraryExW(w!("dxgi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
            .context("loading dxgi.dll from System32 failed")?,
    );
    // SAFETY: `_dxgi.0` is live and `CreateDXGIFactory1` matches the DXGI C ABI.
    let create: CreateFactory1 = unsafe {
        let proc = GetProcAddress(_dxgi.0, s!("CreateDXGIFactory1"))
            .context("CreateDXGIFactory1 export missing from dxgi.dll")?;
        std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateFactory1>(proc)
    };
    let mut raw_factory: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `IDXGIFactory1::IID` is static and `raw_factory` receives a COM reference on `Ok`.
    unsafe { create(&IDXGIFactory1::IID, &mut raw_factory) }
        .ok()
        .context("CreateDXGIFactory1 failed")?;
    if raw_factory.is_null() {
        anyhow::bail!("CreateDXGIFactory1 returned a null factory");
    }
    // SAFETY: `CreateDXGIFactory1` succeeded and transferred one `IDXGIFactory1` reference.
    let factory = unsafe { IDXGIFactory1::from_raw(raw_factory) };
    let mut raw = Vec::new();
    for index in 0.. {
        // SAFETY: `factory` is a valid live COM interface.
        let adapter = match unsafe { factory.EnumAdapters1(index) } {
            Ok(adapter) => adapter,
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(error) => {
                return Err(error).with_context(|| format!("EnumAdapters1({index}) failed"));
            }
        };
        // SAFETY: `adapter` is a valid live `IDXGIAdapter1`.
        let desc = match unsafe { adapter.GetDesc1() } {
            Ok(desc) => desc,
            Err(error) => {
                line(format!(
                    "gpu(dxgi): [{index}] GetDesc1 failed ({error:#}); skipping"
                ));
                continue;
            }
        };
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]);
        raw.push(DxgiAdapter {
            name,
            vendor_id: desc.VendorId,
            device_id: desc.DeviceId,
            flags: desc.Flags,
        });
    }
    drop(factory);
    Ok(filter_dxgi_adapters(&raw))
}

/// Decode a UTF-16 little-endian multi-SZ buffer (`REG_MULTI_SZ`) into non-empty strings.
fn parse_utf16_multi_sz(bytes: &[u8]) -> Vec<String> {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    String::from_utf16_lossy(&units)
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Decode a UTF-16 little-endian NUL-terminated string (`REG_SZ`) buffer.
fn parse_utf16_sz(bytes: &[u8]) -> String {
    parse_utf16_multi_sz(bytes)
        .into_iter()
        .next()
        .unwrap_or_default()
}

/// Read a raw device registry property byte buffer from SetupAPI, returning `Ok(None)`
/// if the property is absent on that device.
fn setupapi_property(
    set: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    device: &windows::Win32::Devices::DeviceAndDriverInstallation::SP_DEVINFO_DATA,
    property: windows::Win32::Devices::DeviceAndDriverInstallation::SETUP_DI_REGISTRY_PROPERTY,
) -> Result<Option<Vec<u8>>> {
    use windows::Win32::{
        Devices::DeviceAndDriverInstallation::SetupDiGetDeviceRegistryPropertyW,
        Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_DATA},
    };
    let mut size = 0u32;
    // SAFETY: `set` is a live `HDEVINFO` and `device` belongs to it; passing `None` queries the size.
    match unsafe {
        SetupDiGetDeviceRegistryPropertyW(set, device, property, None, None, Some(&mut size))
    } {
        Err(error) if error.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {}
        Err(error) if error.code() == ERROR_INVALID_DATA.to_hresult() => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(()) => {}
    }
    if size == 0 {
        return Ok(None);
    }
    let mut bytes = vec![0u8; size as usize];
    // SAFETY: `bytes` has length `size`, as requested by the size query above.
    unsafe {
        SetupDiGetDeviceRegistryPropertyW(set, device, property, None, Some(&mut bytes), None)
    }?;
    Ok(Some(bytes))
}

/// Enumerate present display devices via SetupAPI (`GUID_DEVCLASS_DISPLAY` + `SPDRP_HARDWAREID`).
fn enumerate_setupapi() -> Result<Vec<Adapter>> {
    use windows::Win32::{
        Devices::DeviceAndDriverInstallation::{
            DIGCF_PRESENT, GUID_DEVCLASS_DISPLAY, HDEVINFO, SP_DEVINFO_DATA, SPDRP_DEVICEDESC,
            SPDRP_FRIENDLYNAME, SPDRP_HARDWAREID, SPDRP_SERVICE, SetupDiDestroyDeviceInfoList,
            SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
        },
        Foundation::ERROR_NO_MORE_ITEMS,
    };
    struct DeviceSet(HDEVINFO);
    impl Drop for DeviceSet {
        fn drop(&mut self) {
            // SAFETY: `self.0` was returned by `SetupDiGetClassDevsW` and is destroyed once here.
            let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
        }
    }
    // SAFETY: `GUID_DEVCLASS_DISPLAY` is a valid static GUID; returned set is owned by `DeviceSet`.
    let set = DeviceSet(
        unsafe {
            SetupDiGetClassDevsW(
                Some(&GUID_DEVCLASS_DISPLAY),
                windows::core::PCWSTR::null(),
                None,
                DIGCF_PRESENT,
            )
        }
        .context("SetupDiGetClassDevsW(GUID_DEVCLASS_DISPLAY) failed")?,
    );
    let mut raw = Vec::new();
    for index in 0.. {
        let mut device = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: `set.0` is live and `device.cbSize` matches `SP_DEVINFO_DATA`.
        match unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut device) } {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_NO_MORE_ITEMS.to_hresult() => break,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("SetupDiEnumDeviceInfo({index}) failed"));
            }
        }
        let hardware_ids = match setupapi_property(set.0, &device, SPDRP_HARDWAREID) {
            Ok(Some(bytes)) => parse_utf16_multi_sz(&bytes),
            Ok(None) => Vec::new(),
            Err(error) => {
                line(format!(
                    "gpu(setupapi): [{index}] reading SPDRP_HARDWAREID failed ({error:#}); skipping"
                ));
                continue;
            }
        };
        let name = setupapi_property(set.0, &device, SPDRP_FRIENDLYNAME)
            .ok()
            .flatten()
            .map(|bytes| parse_utf16_sz(&bytes))
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                setupapi_property(set.0, &device, SPDRP_DEVICEDESC)
                    .ok()
                    .flatten()
                    .map(|bytes| parse_utf16_sz(&bytes))
            })
            .unwrap_or_default();
        let service = setupapi_property(set.0, &device, SPDRP_SERVICE)
            .ok()
            .flatten()
            .map(|bytes| parse_utf16_sz(&bytes))
            .unwrap_or_default();
        raw.push(SetupApiDevice {
            name,
            service,
            hardware_ids,
        });
    }
    Ok(filter_setupapi_devices(&raw))
}

/// Legacy fallback: read the Display adapters class registry subkeys (`0000`, `0001`, ...).
fn enumerate_registry() -> Vec<Adapter> {
    let mut found: Vec<Adapter> = Vec::new();
    let keys = subkeys(HKEY_LOCAL_MACHINE, DISPLAY_CLASS, KEY_WOW64_64KEY);
    if keys.is_empty() {
        line(format!(
            "gpu(registry): no subkeys found under HKLM\\{DISPLAY_CLASS}"
        ));
    }
    for key in keys {
        if key.len() != 4 || !key.bytes().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let path = format!("{DISPLAY_CLASS}\\{key}");
        let description = registry_string(HKEY_LOCAL_MACHINE, &path, "DriverDesc");
        let desc_str = description.as_deref().unwrap_or_default();
        let Some(id) = registry_string(HKEY_LOCAL_MACHINE, &path, "MatchingDeviceId") else {
            line(format!(
                "gpu(registry): [{key}] \"{desc_str}\" -> skipped (no MatchingDeviceId)"
            ));
            continue;
        };
        match adapter(desc_str, &id) {
            Some(candidate) => {
                line(format!(
                    "gpu(registry): [{key}] \"{}\" (ven=0x{:04x}, id=\"{id}\") -> kept",
                    candidate.name, candidate.vendor
                ));
                if !found.contains(&candidate) {
                    found.push(candidate);
                }
            }
            None => {
                line(format!(
                    "gpu(registry): [{key}] \"{desc_str}\" (id=\"{id}\") -> skipped"
                ));
            }
        }
    }
    found
}

/// Run the 3-stage adapter discovery chain: DXGI -> SetupAPI -> Registry.
fn discover_adapters_with(
    dxgi: impl FnOnce() -> Result<Vec<Adapter>>,
    setupapi: impl FnOnce() -> Result<Vec<Adapter>>,
    registry: impl FnOnce() -> Vec<Adapter>,
) -> Vec<Adapter> {
    match dxgi() {
        Ok(adapters) if !adapters.is_empty() => {
            line(format!(
                "gpu: discovered {} hardware adapter(s) via DXGI",
                adapters.len()
            ));
            return adapters;
        }
        Ok(_) => {
            line("gpu: DXGI found no hardware adapters; falling back to SetupAPI");
        }
        Err(error) => {
            line(format!(
                "gpu: DXGI enumeration failed ({error:#}); falling back to SetupAPI"
            ));
        }
    }
    match setupapi() {
        Ok(adapters) if !adapters.is_empty() => {
            line(format!(
                "gpu: discovered {} hardware adapter(s) via SetupAPI",
                adapters.len()
            ));
            return adapters;
        }
        Ok(_) => {
            line("gpu: SetupAPI found no hardware adapters; falling back to registry");
        }
        Err(error) => {
            line(format!(
                "gpu: SetupAPI enumeration failed ({error:#}); falling back to registry"
            ));
        }
    }
    let adapters = registry();
    line(format!(
        "gpu: discovered {} hardware adapter(s) via registry fallback",
        adapters.len()
    ));
    adapters
}

fn installed_adapters() -> Vec<Adapter> {
    discover_adapters_with(enumerate_dxgi, enumerate_setupapi, enumerate_registry)
}

/// AMD's driver installs the AMF runtime and NVIDIA's the NVENC runtime in
/// System32, where the host loads them. Intel needs no System32 runtime: its
/// Quick Sync dispatcher can live in the driver store and the host probes it live.
fn runtimes() -> Runtimes {
    let present = |name| std::path::Path::new(&system32(name)).is_file();
    Runtimes {
        amf: present("amfrt64.dll"),
        nvenc: present("nvEncodeAPI64.dll"),
    }
}

/// Why this PC cannot run Rubylight, in words for the person at it.
pub fn refusal() -> Option<Refusal> {
    let adapters = installed_adapters();
    let rt = runtimes();
    line(format!(
        "gpu: runtimes present: amfrt64.dll={}, nvEncodeAPI64.dll={} (Intel Quick Sync needs no System32 runtime)",
        rt.amf, rt.nvenc
    ));
    match encoder_gpu::check(&adapters, rt) {
        Ok(()) => {
            line("gpu: hardware encoder check passed");
            None
        }
        Err(refusal) => {
            line(format!("gpu: hardware encoder check refused: {refusal}"));
            Some(refusal)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    #[test]
    fn the_vendor_is_read_from_the_pci_device_id_in_any_case() {
        assert_eq!(
            pci_vendor("PCI\\VEN_1002&DEV_744C&SUBSYS_0E391002"),
            Some(0x1002)
        );
        assert_eq!(pci_vendor("pci\\ven_10de&dev_2684"), Some(0x10de));
        assert_eq!(pci_vendor("PCI\\VEN_8086&DEV_A780&REV_04"), Some(0x8086));
        for other in ["", "root\\rdpidd", "PCI\\CC_0300", "PCI\\VEN_10"] {
            assert_eq!(pci_vendor(other), None, "{other}");
        }
    }

    #[test]
    fn pci_vendor_from_ids_finds_first_valid_vendor_in_multi_hwid_list() {
        let ids = vec![
            "PCI\\CC_030000".to_string(),
            "PCI\\VEN_10DE&DEV_2182&SUBSYS_12341462&REV_A1".to_string(),
            "PCI\\VEN_10DE&DEV_2182".to_string(),
        ];
        assert_eq!(pci_vendor_from_ids(&ids), Some(0x10de));
        assert_eq!(
            pci_vendor_from_ids(&["ROOT\\BasicDisplay".to_string(), "PCI\\CC_0300".to_string()]),
            None
        );
        assert_eq!(pci_vendor_from_ids(&[]), None);
    }

    #[test]
    fn utf16_multi_sz_parsing_handles_multiple_ids_and_trailing_nuls() {
        let text = "PCI\\VEN_10DE&DEV_2182\0PCI\\VEN_10DE&DEV_2182&REV_A1\0\0";
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(
            parse_utf16_multi_sz(&bytes),
            vec![
                "PCI\\VEN_10DE&DEV_2182".to_string(),
                "PCI\\VEN_10DE&DEV_2182&REV_A1".to_string(),
            ]
        );
        assert_eq!(parse_utf16_sz(&bytes), "PCI\\VEN_10DE&DEV_2182");
    }

    #[test]
    fn dxgi_filtering_skips_software_basic_render_and_zero_vendor_adapters() {
        let raw = vec![
            DxgiAdapter {
                name: "Microsoft Basic Render Driver".into(),
                vendor_id: 0x1414,
                device_id: 0x008c,
                flags: DXGI_SOFTWARE_FLAG,
            },
            // Basic Render exposed without DXGI_ADAPTER_FLAG_SOFTWARE when display driver is absent.
            DxgiAdapter {
                name: "Microsoft Basic Render Driver".into(),
                vendor_id: 0x1414,
                device_id: 0x008c,
                flags: 0,
            },
            // Software flag set on a virtual/WARP adapter with arbitrary vendor.
            DxgiAdapter {
                name: "Software Rasterizer".into(),
                vendor_id: 0x10de,
                device_id: 0x2182,
                flags: DXGI_SOFTWARE_FLAG,
            },
            // Zero vendor ID.
            DxgiAdapter {
                name: "Virtual Display".into(),
                vendor_id: 0,
                device_id: 0,
                flags: 0,
            },
            // Real GTX 1660 Ti (with surrounding whitespace) plus a duplicate entry.
            DxgiAdapter {
                name: " NVIDIA GeForce GTX 1660 Ti ".into(),
                vendor_id: 0x10de,
                device_id: 0x2182,
                flags: 0,
            },
            DxgiAdapter {
                name: "NVIDIA GeForce GTX 1660 Ti".into(),
                vendor_id: 0x10de,
                device_id: 0x2182,
                flags: 0,
            },
        ];
        assert_eq!(
            filter_dxgi_adapters(&raw),
            vec![Adapter {
                name: "NVIDIA GeForce GTX 1660 Ti".into(),
                vendor: 0x10de,
            }]
        );
    }

    #[test]
    fn setupapi_filtering_extracts_hardware_adapters_and_skips_basic_display() {
        let raw = vec![
            SetupApiDevice {
                name: "Microsoft Basic Display Adapter".into(),
                service: "BasicDisplay".into(),
                hardware_ids: vec!["PCI\\VEN_10DE&DEV_2182".into()],
            },
            SetupApiDevice {
                name: "Virtual Indirect Display".into(),
                service: "WUDFRd".into(),
                hardware_ids: vec!["ROOT\\RubylightVirtualDisplay".into()],
            },
            SetupApiDevice {
                name: "NVIDIA GeForce GTX 1660 Ti".into(),
                service: "nvlddmkm".into(),
                hardware_ids: vec![
                    "PCI\\VEN_10DE&DEV_2182&SUBSYS_375A1462&REV_A1".into(),
                    "PCI\\VEN_10DE&DEV_2182".into(),
                ],
            },
        ];
        assert_eq!(
            filter_setupapi_devices(&raw),
            vec![Adapter {
                name: "NVIDIA GeForce GTX 1660 Ti".into(),
                vendor: 0x10de,
            }]
        );
    }

    #[test]
    fn fallback_order_prefers_dxgi_then_setupapi_then_registry() {
        let gtx = Adapter {
            name: "NVIDIA GeForce GTX 1660 Ti".into(),
            vendor: 0x10de,
        };
        let radeon = Adapter {
            name: "AMD Radeon RX 7900 XT".into(),
            vendor: 0x1002,
        };
        let intel = Adapter {
            name: "Intel(R) UHD Graphics 630".into(),
            vendor: 0x8086,
        };

        use std::cell::RefCell;

        // 1. DXGI returns adapters -> SetupAPI and Registry are not called.
        let called = RefCell::new(Vec::new());
        let found = discover_adapters_with(
            || {
                called.borrow_mut().push("dxgi");
                Ok(vec![gtx.clone()])
            },
            || {
                called.borrow_mut().push("setupapi");
                Ok(vec![radeon.clone()])
            },
            || {
                called.borrow_mut().push("registry");
                vec![intel.clone()]
            },
        );
        assert_eq!(found, vec![gtx.clone()]);
        assert_eq!(*called.borrow(), vec!["dxgi"]);

        // 2. DXGI fails -> falls back to SetupAPI; Registry is not called.
        let called = RefCell::new(Vec::new());
        let found = discover_adapters_with(
            || {
                called.borrow_mut().push("dxgi");
                Err(anyhow!("dxgi unavailable"))
            },
            || {
                called.borrow_mut().push("setupapi");
                Ok(vec![gtx.clone()])
            },
            || {
                called.borrow_mut().push("registry");
                vec![intel.clone()]
            },
        );
        assert_eq!(found, vec![gtx.clone()]);
        assert_eq!(*called.borrow(), vec!["dxgi", "setupapi"]);

        // 3. DXGI returns empty -> falls back to SetupAPI.
        let called = RefCell::new(Vec::new());
        let found = discover_adapters_with(
            || {
                called.borrow_mut().push("dxgi");
                Ok(Vec::new())
            },
            || {
                called.borrow_mut().push("setupapi");
                Ok(vec![radeon.clone()])
            },
            || {
                called.borrow_mut().push("registry");
                vec![intel.clone()]
            },
        );
        assert_eq!(found, vec![radeon.clone()]);
        assert_eq!(*called.borrow(), vec!["dxgi", "setupapi"]);

        // 4. Both DXGI and SetupAPI fail or return empty -> falls back to Registry.
        let called = RefCell::new(Vec::new());
        let found = discover_adapters_with(
            || {
                called.borrow_mut().push("dxgi");
                Ok(Vec::new())
            },
            || {
                called.borrow_mut().push("setupapi");
                Err(anyhow!("setupapi failed"))
            },
            || {
                called.borrow_mut().push("registry");
                vec![gtx.clone()]
            },
        );
        assert_eq!(found, vec![gtx]);
        assert_eq!(*called.borrow(), vec!["dxgi", "setupapi", "registry"]);
    }

    #[test]
    fn virtual_and_basic_adapters_are_not_counted() {
        assert_eq!(
            adapter("Microsoft Remote Display Adapter", "root\\rdpidd"),
            None
        );
        assert_eq!(
            adapter("Microsoft Basic Display Adapter", "PCI\\CC_0300"),
            None
        );
        assert_eq!(
            adapter("Microsoft Basic Display Adapter", "PCI\\VEN_10DE&DEV_2182"),
            None
        );
        assert_eq!(
            adapter(" AMD Radeon RX 6800 ", "pci\\ven_1002&dev_73bf"),
            Some(Adapter {
                name: "AMD Radeon RX 6800".into(),
                vendor: 0x1002
            })
        );
    }

    fn pc(devices: &[(&str, &str)], runtimes: Runtimes) -> Option<String> {
        let adapters: Vec<Adapter> = devices
            .iter()
            .filter_map(|(name, id)| adapter(name, id))
            .collect();
        encoder_gpu::check(&adapters, runtimes)
            .err()
            .map(|r| r.to_string())
    }

    const NO_RUNTIME: Runtimes = Runtimes {
        amf: false,
        nvenc: false,
    };

    #[test]
    fn setup_accepts_intel_and_explains_missing_gpu_or_unsupported_gpu() {
        // Intel-only qualifies, even without any System32 runtime DLL.
        let intel_gpu = [("Intel(R) Arc(TM) A770", "PCI\\VEN_8086&DEV_56A0")];
        assert_eq!(pc(&intel_gpu, Runtimes::ALL), None);
        assert_eq!(pc(&intel_gpu, NO_RUNTIME), None);
        let none = pc(
            &[("Microsoft Basic Display Adapter", "PCI\\CC_0300")],
            Runtimes::ALL,
        )
        .unwrap();
        assert!(
            none.contains("no graphics card with a working driver"),
            "{none}"
        );
        assert!(
            none.contains(
                "install its graphics driver from amd.com/support, nvidia.com/drivers or intel.com/content/www/us/en/download-center/home.html"
            ),
            "{none}"
        );
        assert!(!none.contains("2.6"), "{none}");
        let unsupported = pc(
            &[("VMware SVGA 3D", "PCI\\VEN_15AD&DEV_0405")],
            Runtimes::ALL,
        )
        .unwrap();
        assert!(
            unsupported.contains("only VMware SVGA 3D."),
            "{unsupported}"
        );
        assert!(!unsupported.contains("2.6"), "{unsupported}");
    }

    #[test]
    fn setup_accepts_any_supported_gpu_with_its_runtime_and_explains_one_without() {
        let hybrid = [
            (
                "NVIDIA GeForce RTX 4060 Laptop GPU",
                "PCI\\VEN_10DE&DEV_28E0",
            ),
            ("AMD Radeon(TM) 780M", "PCI\\VEN_1002&DEV_15BF"),
        ];
        assert_eq!(pc(&hybrid, Runtimes::ALL), None);
        let nvidia = [("NVIDIA GeForce RTX 3060", "PCI\\VEN_10DE&DEV_2503")];
        assert_eq!(pc(&nvidia, Runtimes::ALL), None);
        let no_nvenc = pc(&nvidia, NO_RUNTIME).unwrap();
        assert!(
            no_nvenc.contains("nvEncodeAPI64.dll is missing"),
            "{no_nvenc}"
        );
        assert!(
            no_nvenc.contains("Install the latest NVIDIA graphics driver"),
            "{no_nvenc}"
        );
        let old = [("AMD Radeon HD 7870", "PCI\\VEN_1002&DEV_6818")];
        assert_eq!(pc(&old, Runtimes::ALL), None);
        let no_amf = pc(&old, NO_RUNTIME).unwrap();
        assert!(no_amf.contains("AMD Radeon HD 7870"), "{no_amf}");
        assert!(
            no_amf.contains("Install the latest AMD Radeon graphics driver"),
            "{no_amf}"
        );
        let intel = [("Intel(R) UHD Graphics 770", "PCI\\VEN_8086&DEV_4680")];
        assert_eq!(pc(&intel, Runtimes::ALL), None);
        assert_eq!(pc(&intel, NO_RUNTIME), None);
        let hybrid = [
            ("Intel(R) Iris(R) Xe Graphics", "PCI\\VEN_8086&DEV_9A49"),
            (
                "NVIDIA GeForce RTX 3050 Laptop GPU",
                "PCI\\VEN_10DE&DEV_25AC",
            ),
        ];
        assert_eq!(pc(&hybrid, Runtimes::ALL), None);
        assert_eq!(pc(&hybrid, NO_RUNTIME), None);
    }

    #[test]
    fn this_pc_is_judged_without_panicking() {
        // Exercises DXGI -> SetupAPI -> Registry and System32; the answer depends on the PC.
        let _ = refusal();
    }
}
