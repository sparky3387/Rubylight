//! Wi-Fi adapter media streaming mode to reduce periodic background scans during a stream.
use std::sync::OnceLock;
use windows::Win32::{
    Foundation::{FreeLibrary, HANDLE},
    NetworkManagement::WiFi::*,
    System::LibraryLoader::*,
};

type WlanOpen =
    unsafe extern "system" fn(u32, *const core::ffi::c_void, *mut u32, *mut HANDLE) -> u32;
type WlanEnumerate = unsafe extern "system" fn(
    HANDLE,
    *const core::ffi::c_void,
    *mut *mut WLAN_INTERFACE_INFO_LIST,
) -> u32;
type WlanSet = unsafe extern "system" fn(
    HANDLE,
    *const windows::core::GUID,
    WLAN_INTF_OPCODE,
    u32,
    *const core::ffi::c_void,
    *const core::ffi::c_void,
) -> u32;
type WlanFree = unsafe extern "system" fn(*const core::ffi::c_void);
type WlanClose = unsafe extern "system" fn(HANDLE, *const core::ffi::c_void) -> u32;

struct WlanApi {
    open: WlanOpen,
    enumerate: WlanEnumerate,
    set: WlanSet,
    free: WlanFree,
    close: WlanClose,
}

static WLAN_API: OnceLock<Option<WlanApi>> = OnceLock::new();

fn wlan_api() -> Option<&'static WlanApi> {
    WLAN_API
        .get_or_init(|| {
            // SAFETY: `wlanapi.dll` is loaded at most once from System32 and kept loaded for the
            // process lifetime when all five documented entry points resolve; on partial lookup
            // failure the single module reference is released via `FreeLibrary`.
            unsafe {
                let module = LoadLibraryExW(
                    windows::core::w!("wlanapi.dll"),
                    None,
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
                .ok()?;
                let resolved = (|| {
                    let open: WlanOpen = std::mem::transmute(GetProcAddress(
                        module,
                        windows::core::s!("WlanOpenHandle"),
                    )?);
                    let enumerate: WlanEnumerate = std::mem::transmute(GetProcAddress(
                        module,
                        windows::core::s!("WlanEnumInterfaces"),
                    )?);
                    let set: WlanSet = std::mem::transmute(GetProcAddress(
                        module,
                        windows::core::s!("WlanSetInterface"),
                    )?);
                    let free: WlanFree = std::mem::transmute(GetProcAddress(
                        module,
                        windows::core::s!("WlanFreeMemory"),
                    )?);
                    let close: WlanClose = std::mem::transmute(GetProcAddress(
                        module,
                        windows::core::s!("WlanCloseHandle"),
                    )?);
                    Some(WlanApi {
                        open,
                        enumerate,
                        set,
                        free,
                        close,
                    })
                })();
                if resolved.is_none() {
                    let _ = FreeLibrary(module);
                }
                resolved
            }
        })
        .as_ref()
}

/// Guard holding a WLAN client handle that keeps connected Wi-Fi adapters in media streaming mode.
pub struct WifiStreamingGuard(usize);

impl Drop for WifiStreamingGuard {
    fn drop(&mut self) {
        close_wlan(self.0);
    }
}

/// Enable media streaming mode on every connected Wi-Fi adapter; returns `None` if unavailable.
pub fn enter_streaming_mode() -> Option<WifiStreamingGuard> {
    wifi_streaming_mode().map(WifiStreamingGuard)
}

fn wifi_streaming_mode() -> Option<usize> {
    let api = wlan_api()?;
    // SAFETY: Each function pointer came from `wlanapi.dll` (pinned in `WLAN_API`) with its
    // documented signature; `list` is non-null and freed only after its dwNumberOfItems entries are read.
    unsafe {
        let (mut version, mut handle) = (0, HANDLE::default());
        if (api.open)(2, std::ptr::null(), &mut version, &mut handle) != 0 {
            return None;
        }
        let mut list = std::ptr::null_mut();
        if (api.enumerate)(handle, std::ptr::null(), &mut list) != 0 || list.is_null() {
            (api.close)(handle, std::ptr::null());
            return None;
        }
        let interfaces = std::slice::from_raw_parts(
            (&raw const (*list).InterfaceInfo).cast::<WLAN_INTERFACE_INFO>(),
            (*list).dwNumberOfItems as usize,
        );
        let enabled = windows::core::BOOL::from(true);
        let mut any = false;
        for interface in interfaces
            .iter()
            .filter(|i| i.isState == wlan_interface_state_connected)
        {
            if (api.set)(
                handle,
                &interface.InterfaceGuid,
                wlan_intf_opcode_media_streaming_mode,
                size_of::<windows::core::BOOL>() as u32,
                (&enabled as *const windows::core::BOOL).cast(),
                std::ptr::null(),
            ) == 0
            {
                any = true;
            }
        }
        (api.free)(list.cast());
        if !any {
            (api.close)(handle, std::ptr::null());
            return None;
        }
        tracing::info!("Wi-Fi adapter in media streaming mode while streaming");
        Some(handle.0 as usize)
    }
}

fn close_wlan(handle: usize) {
    if let Some(api) = WLAN_API.get().and_then(|api| api.as_ref()) {
        // SAFETY: `WLAN_API` pins `wlanapi.dll` for the process lifetime and `handle` came from
        // `WlanOpenHandle`; `WifiStreamingGuard` hands it here only once.
        unsafe {
            (api.close)(HANDLE(handle as *mut _), std::ptr::null());
        }
    }
}
