//! Setup's 8.0 look: whether Windows is in dark app mode, best-effort dark
//! mode opt-in and title bar, Per-Monitor-V2 DPI awareness, DPI-matched brand
//! icons (32/48/64 px at 100%/150%/200%), and the brand icon resource task
//! dialogs show. Everything here is best effort: a failure leaves Windows'
//! default look and never stops setup.
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HMODULE, HWND},
        Graphics::Dwm::DWMWINDOWATTRIBUTE,
        System::{
            LibraryLoader::{
                GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
            },
            Registry::{
                HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
                RegGetValueW,
            },
        },
        UI::WindowsAndMessaging::{
            DestroyIcon, GetForegroundWindow, HICON, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW,
            SM_CXICON, SYSTEM_METRICS_INDEX,
        },
    },
    core::{BOOL, PCSTR, PCWSTR, s, w},
};

fn windows_build() -> Option<u32> {
    let mut text = [0u16; 32];
    let mut size = (text.len() * 2) as u32;
    // SAFETY: the registry key and value names are static NUL-terminated strings, and
    // `text` and `size` match the writable UTF-16 buffer.
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    read.ok().ok()?;
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end]).trim().parse().ok()
}

/// Opts setup's common controls and menus into dark mode when Windows apps use
/// dark mode (Windows 10 1809+, `uxtheme.dll` ordinals 135 & 136).
pub fn allow_dark_mode() {
    let Some(build) = windows_build() else {
        return;
    };
    if build < 17763 {
        return;
    }
    type PreferredAppMode = unsafe extern "system" fn(i32) -> i32;
    type FlushThemes = unsafe extern "system" fn();
    // SAFETY: `uxtheme.dll` is loaded from System32 for the lifetime of setup; ordinal 135
    // on build >= 17763 accepts `1` (AllowDark / TRUE) and ordinal 136 on build >= 18362
    // takes no arguments and refreshes cached theme state.
    unsafe {
        let Ok(uxtheme) = GetModuleHandleW(w!("uxtheme.dll"))
            .or_else(|_| LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32))
        else {
            return;
        };
        if let Some(proc) = GetProcAddress(uxtheme, PCSTR(std::ptr::without_provenance(135))) {
            let set_mode =
                std::mem::transmute::<unsafe extern "system" fn() -> isize, PreferredAppMode>(proc);
            let _ = set_mode(1);
        }
        if build >= 18362
            && let Some(proc) = GetProcAddress(uxtheme, PCSTR(std::ptr::without_provenance(136)))
        {
            let flush =
                std::mem::transmute::<unsafe extern "system" fn() -> isize, FlushThemes>(proc);
            flush();
        }
    }
}

/// Whether apps are dark: `AppsUseLightTheme` is 0. Light when the value is
/// missing, as on Windows 10 before 1809.
pub fn dark_mode() -> bool {
    let mut value = 1u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the key and value names are static NUL-terminated strings, and `value`
    // and `size` are valid for the DWORD the call writes.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    read.is_ok() && value == 0
}

/// `DWMWA_USE_IMMERSIVE_DARK_MODE` since Windows 10 20H1, and its number on
/// 1809 to 1909.
const DARK_TITLE_BAR: [DWMWINDOWATTRIBUTE; 2] = [DWMWINDOWATTRIBUTE(20), DWMWINDOWATTRIBUTE(19)];

/// Give `window` a dark or light title bar matching `dark`; ignored where Windows can't.
pub fn title_bar(window: HWND, dark: bool) {
    if window.is_invalid() {
        return;
    }
    type SetWindowAttribute = unsafe extern "system" fn(
        HWND,
        u32,
        *const std::ffi::c_void,
        u32,
    ) -> windows::core::HRESULT;
    // Load `dwmapi.dll` strictly from System32 so a planted DLL beside setup.exe in
    // Downloads is never loaded elevated (dwmapi.dll is not a KnownDLL).
    // SAFETY: `dwmapi.dll` is loaded from System32 and `DwmSetWindowAttribute` matches its Win32 ABI.
    let set_attr: SetWindowAttribute = unsafe {
        let Ok(dwmapi) = GetModuleHandleW(w!("dwmapi.dll"))
            .or_else(|_| LoadLibraryExW(w!("dwmapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32))
        else {
            return;
        };
        let Some(proc) = GetProcAddress(dwmapi, s!("DwmSetWindowAttribute")) else {
            return;
        };
        std::mem::transmute::<unsafe extern "system" fn() -> isize, SetWindowAttribute>(proc)
    };
    let on = BOOL::from(dark);
    for attribute in DARK_TITLE_BAR {
        // SAFETY: `on` is a BOOL that outlives the synchronous call; a window that is
        // gone or an attribute Windows does not know only fails.
        let set = unsafe {
            set_attr(
                window,
                attribute.0 as u32,
                (&on as *const BOOL).cast(),
                size_of::<BOOL>() as u32,
            )
        };
        if set.is_ok() {
            return;
        }
    }
}

/// DPI of `window` (Windows 10 1607+ `GetDpiForWindow`), or 96 when unavailable.
pub fn dpi_for_window(window: HWND) -> u32 {
    if window.is_invalid() {
        return 96;
    }
    type GetDpiForWindow = unsafe extern "system" fn(HWND) -> u32;
    // SAFETY: `user32.dll` stays loaded; `GetDpiForWindow` validates `window` and returns 0 on error.
    unsafe {
        if let Ok(user32) = GetModuleHandleW(w!("user32.dll"))
            && let Some(proc) = GetProcAddress(user32, s!("GetDpiForWindow"))
        {
            let get_dpi =
                std::mem::transmute::<unsafe extern "system" fn() -> isize, GetDpiForWindow>(proc);
            let dpi = get_dpi(window);
            if dpi > 0 {
                return dpi;
            }
        }
    }
    96
}

/// Best-effort DPI of the monitor where a new setup dialog will appear.
pub fn active_dpi() -> u32 {
    // SAFETY: `GetForegroundWindow` takes no pointers and may return an invalid HWND.
    let fg = unsafe { GetForegroundWindow() };
    dpi_for_window(fg)
}

/// Standard main icon pixel size at `dpi` (32 px at 100%, 48 px at 150%, 64 px at 200%).
pub fn main_icon_size_for_dpi(dpi: u32) -> i32 {
    let dpi = dpi.max(96);
    type GetMetricsForDpi = unsafe extern "system" fn(SYSTEM_METRICS_INDEX, u32) -> i32;
    // SAFETY: `user32.dll` stays loaded; `GetSystemMetricsForDpi` takes plain integers.
    unsafe {
        if let Ok(user32) = GetModuleHandleW(w!("user32.dll"))
            && let Some(proc) = GetProcAddress(user32, s!("GetSystemMetricsForDpi"))
        {
            let get_metric =
                std::mem::transmute::<unsafe extern "system" fn() -> isize, GetMetricsForDpi>(proc);
            let size = get_metric(SM_CXICON, dpi);
            if size > 0 {
                return size;
            }
        }
    }
    ((32 * dpi + 48) / 96).max(32) as i32
}

/// Loads the executable's Rubylight brand icon at the native pixel size for `dpi`
/// (32/48/64 px) so high-DPI task dialogs never upscale a 32 px icon.
pub fn load_brand_icon(dpi: u32) -> Option<HICON> {
    let module = module()?;
    let size = main_icon_size_for_dpi(dpi);
    // SAFETY: resource 1 of the running executable is read synchronously at `size`×`size`;
    // the returned HICON is owned by the caller and freed via `destroy_icon`.
    let handle = unsafe {
        LoadImageW(
            Some(HINSTANCE(module.0)),
            BRAND_ICON,
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR,
        )
    }
    .ok()?;
    let icon = HICON(handle.0);
    (!icon.is_invalid()).then_some(icon)
}

/// Destroys an icon returned by [`load_brand_icon`].
pub fn destroy_icon(icon: HICON) {
    if !icon.is_invalid() {
        // SAFETY: caller passes an owned HICON from `load_brand_icon` exactly once.
        unsafe {
            let _ = DestroyIcon(icon);
        }
    }
}

/// Per-Monitor-V2 DPI awareness for this process, before any window: dialogs then
/// render sharp on every monitor. Windows 10 before 1703 lacks it and stays as it was.
pub fn per_monitor_dpi() -> bool {
    // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2.
    const PER_MONITOR_AWARE_V2: isize = -4;
    type SetContext = unsafe extern "system" fn(isize) -> BOOL;
    // SAFETY: user32 is loaded in every GUI process; the address, when present, is
    // SetProcessDpiAwarenessContext, whose signature `SetContext` matches.
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else {
            return false;
        };
        let Some(function) = GetProcAddress(user32, s!("SetProcessDpiAwarenessContext")) else {
            return false;
        };
        let set = std::mem::transmute::<unsafe extern "system" fn() -> isize, SetContext>(function);
        set(PER_MONITOR_AWARE_V2).as_bool()
    }
}

/// This executable, whose icon resource 1 is the Rubylight mark (see build.rs).
pub fn module() -> Option<HMODULE> {
    // SAFETY: the handle of the running executable needs no release.
    unsafe { GetModuleHandleW(PCWSTR::null()) }.ok()
}

/// The resource id of the brand icon, as a task dialog's main icon.
pub const BRAND_ICON: PCWSTR = PCWSTR(std::ptr::without_provenance(1));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_queries_never_fail_setup() {
        // Whatever this PC says, reading it neither panics nor blocks.
        let _ = dark_mode();
        allow_dark_mode();
        title_bar(HWND::default(), true);
        title_bar(HWND::default(), false);
        assert!(module().is_some());
        assert!(active_dpi() >= 96);
    }

    #[test]
    fn main_icon_size_scales_cleanly_across_100_150_and_200_percent_dpi() {
        assert_eq!(main_icon_size_for_dpi(96), 32);
        assert_eq!(main_icon_size_for_dpi(144), 48);
        assert_eq!(main_icon_size_for_dpi(192), 64);
        for dpi in [96, 144, 192] {
            if let Some(icon) = load_brand_icon(dpi) {
                destroy_icon(icon);
            }
        }
    }
}
