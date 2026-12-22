//! Loopback Windows child desktop owned by a dedicated ActiveX apartment.
//!
//! The paired client and its media streams do not own this connection. The
//! worker must separately prove isolation. We neither enable Windows features
//! nor accept credentials, and cannot adopt an existing child.
//!
//! The RDP ActiveX hosting and late-bound `IDispatch` usage are adapted from the
//! removed child-session viewer at Git revision `45cb9c26b3^`
//! (`rust/windows/src/child_session/viewer.rs`), which was ported from Annex
//! (mattxslv/annex, MIT, Copyright (c) 2026 mattxslv; `src/LauncherApplication.cs`).
//! The Annex license text is in `third-party/licenses/annex-LICENSE.txt`. Changes
//! for the 8.0 workstation provider on 2026-12-15: no password or saved credentials,
//! no `AuthenticationLevel` override, no stored Windows secret, no ordinary RDP
//! fallback, explicit prompt policy, timeout and bounded cleanup, and a dedicated
//! desktop owner shared with the diagnostic. The 2026-12-16 update checks the
//! redirection settings throughout the session, rejects missing values and
//! keeps the diagnostic audio choice independent of the sign-in prompt.
//! The private speaker test checks a live local device binding on this STA.
//! The 2026-12-17 update scopes display requests to this retained RDP control.
//! The 2026-12-18 update checks both WTS sign-ins during supervised bursts.
//! The 2026-12-21 update reports fixed refusal codes for supervised startup.
//! The child-session API is documented by Microsoft at
//! <https://learn.microsoft.com/windows/win32/termserv/child-sessions>.

pub(super) mod resize;
use crate::{
    audio_route::workstation::{PlaybackCandidate, SpeakerBinding},
    process,
    workstation::{ConnectionStatus, Inventory, ProbeLogon, SessionProtocol, inventory},
};
use anyhow::{Context, Result, bail, ensure};
use butterpollo_session::workstation::{
    child::ChildSessions,
    provider::ProviderError,
    retained::{DesktopOwner, RetainedDesktop},
    supervisor::RefusalReason,
};
use resize::DisplayPipe;
use std::{
    cell::Cell,
    mem::{ManuallyDrop, size_of},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{
            ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT,
            VARIANT_BOOL, VARIANT_FALSE, VARIANT_TRUE, WPARAM,
        },
        System::{
            Com::{
                DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT,
                DISPPARAMS, IDispatch,
            },
            LibraryLoader::{
                GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
            },
            Ole::{DISPID_PROPERTYPUT, OleInitialize, OleUninitialize},
            RemoteDesktop::WTSLogoffSession,
            StationsAndDesktops::{
                GetProcessWindowStation, GetThreadDesktop, GetUserObjectInformationW, UOI_NAME,
            },
            Threading::GetCurrentThreadId,
            Variant::{
                VARENUM, VARIANT, VARIANT_0_0_0, VT_BOOL, VT_BSTR, VT_DISPATCH, VT_I2, VT_I4,
                VT_INT, VT_UI2, VT_UI4, VT_UINT, VariantClear,
            },
        },
        UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled},
        UI::WindowsAndMessaging::{
            CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
            GetForegroundWindow, IDC_ARROW, IsWindow, IsWindowVisible, KillTimer, LoadCursorW, MSG,
            PM_REMOVE, PeekMessageW, PostQuitMessage, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE,
            SetTimer, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE, WM_DESTROY, WM_QUIT,
            WM_TIMER, WNDCLASSW, WS_CHILD, WS_DISABLED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
            WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
        },
    },
    core::{
        BOOL, BSTR, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PCWSTR, interface, s, w,
    },
};

/// Microsoft RDP Client Control (MsRdpClient9NotSafeForScripting), the CLSID the
/// previous viewer hosted through ATL. Windows 10/11 also ships later versions with
/// the same interfaces.
const RDP_CONTROL: &str = "{8B918B82-7985-4C24-89DF-C33AD2BBFBCD}";
/// The standard loopback RDP port. `rdp::check` verifies that Windows
/// Remote Desktop owns it before this module is called, and the control never changes
/// the port.
const RDP_PORT: u16 = 3389;
const DESKTOP_WIDTH: i32 = 1280;
const DESKTOP_HEIGHT: i32 = 720;
const AUTO_CONNECT_TIMEOUT: Duration = Duration::from_secs(25);
const PROMPT_CONNECT_TIMEOUT: Duration = Duration::from_secs(120);
// Keep the control alive while the audio channel drains. Windows can
// still report a connected control five seconds after Disconnect returns.
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const WTS_DISCONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CHILD_TRANSITION_TIMEOUT: Duration = Duration::from_secs(8);
const CHILD_ENUMERATION_TIMEOUT: Duration = Duration::from_secs(2);
const CHILD_LOGOFF_TIMEOUT: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const TIMER_ID: usize = 1;

thread_local! {
    static TIMED_OUT: Cell<bool> = const { Cell::new(false) };
}

// Reserve before preflight to prevent two concurrent local starts from both
// discovering the same new child and claiming sign-out authority.
static OPEN: AtomicBool = AtomicBool::new(false);

struct Reservation;

impl Reservation {
    fn acquire() -> Result<Self> {
        ensure!(
            !OPEN.swap(true, Ordering::AcqRel),
            "another desktop is starting or connected"
        );
        Ok(Self)
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        OPEN.store(false, Ordering::Release);
    }
}

/// `IMsRdpExtendedSettings` (`mstsax.idl`). The offline diagnostic also
/// checks which properties the control can read back before connection.
#[interface("302D8188-0052-4807-806A-362B628F9AC5")]
unsafe trait IMsRdpExtendedSettings: IUnknown {
    fn put_property(&self, name: *const u16, value: *const VARIANT) -> HRESULT;
    fn get_property(&self, name: *const u16, value: *mut VARIANT) -> HRESULT;
}

// The slots are from mstscax.dll's IMsRdpClientNonScriptable5 type library.
// They include IUnknown and the ten inherited IMsTscNonScriptable methods.
// Opaque padding avoids declaring callable signatures for unused slots.
windows_core::imp::define_interface!(
    ClientOptions,
    ClientOptionsVtable,
    0x4f6996d5_d7b1_412c_b0ff_063718566907
);
type SetFlag = unsafe extern "system" fn(*mut std::ffi::c_void, VARIANT_BOOL) -> HRESULT;
type GetFlag = unsafe extern "system" fn(*mut std::ffi::c_void, *mut VARIANT_BOOL) -> HRESULT;
#[repr(C)]
pub struct ClientOptionsVtable {
    base: IUnknown_Vtbl,
    inherited: [usize; 16],
    prompt: SetFlag,
    prompt_enabled: GetFlag,
    settings3: [usize; 24],
    save: SetFlag,
    saving_enabled: GetFlag,
    settings4: [usize; 16],
    allow: SetFlag,
    allowed: GetFlag,
}

impl ClientOptions {
    fn configure(&self, prompt: bool) -> Result<()> {
        let v = self.vtable();
        for (name, put, get, enabled) in [
            ("AllowCredentialSaving", v.save, v.saving_enabled, false),
            ("PromptForCredentials", v.prompt, v.prompt_enabled, prompt),
            ("AllowPromptingForCredentials", v.allow, v.allowed, prompt),
        ] {
            let flag = if enabled { VARIANT_TRUE } else { VARIANT_FALSE };
            let mut actual = VARIANT_BOOL(1);
            // SAFETY: the interface is live. Each setter and getter pair uses a
            // VARIANT_BOOL by value and by out pointer respectively.
            unsafe {
                put(self.as_raw(), flag)
                    .ok()
                    .with_context(|| format!("setting {name}"))?;
                get(self.as_raw(), &mut actual)
                    .ok()
                    .with_context(|| format!("verifying {name}"))?;
            }
            ensure!(actual == flag, "Windows did not apply {name}");
        }
        Ok(())
    }
}

/// A COM `VARIANT` cleared on drop.
struct Variant(VARIANT);
impl Drop for Variant {
    fn drop(&mut self) {
        // SAFETY: the VARIANT was built by `Variant::new` or filled by a COM call, so it owns what
        // its type names.
        let _ = unsafe { VariantClear(&mut self.0) };
    }
}
impl Variant {
    fn new(vt: VARENUM, fill: impl FnOnce(&mut VARIANT_0_0_0)) -> Self {
        let mut value = VARIANT::default();
        // SAFETY: a zeroed VARIANT is VT_EMPTY; the type tag and matching member are set together.
        unsafe {
            let inner = &mut *value.Anonymous.Anonymous;
            inner.vt = vt;
            fill(&mut inner.Anonymous);
        }
        Self(value)
    }
    fn int(value: i32) -> Self {
        Self::new(VT_I4, |v| v.lVal = value)
    }
    fn yes() -> Self {
        Self::new(VT_BOOL, |v| v.boolVal = VARIANT_TRUE)
    }
    fn no() -> Self {
        Self::new(VT_BOOL, |v| v.boolVal = VARIANT_FALSE)
    }
    fn text(value: &str) -> Self {
        Self::new(VT_BSTR, |v| {
            v.bstrVal = ManuallyDrop::new(BSTR::from(value))
        })
    }
    fn as_i32(&self) -> Result<i32> {
        // A missing VT_EMPTY property coerces to 0 under VariantChangeType.
        // Never mistake missing evidence, text or a rounded float for "off".
        // SAFETY: the live VARIANT's tag selects the exact numeric member.
        unsafe {
            let value = &*self.0.Anonymous.Anonymous;
            match value.vt {
                VT_I2 => Ok(i32::from(value.Anonymous.iVal)),
                VT_UI2 => Ok(i32::from(value.Anonymous.uiVal)),
                VT_I4 => Ok(value.Anonymous.lVal),
                VT_INT => Ok(value.Anonymous.intVal),
                VT_UI4 => Ok(i32::try_from(value.Anonymous.ulVal)?),
                VT_UINT => Ok(i32::try_from(value.Anonymous.uintVal)?),
                _ => bail!("expected an integer from the RDP control"),
            }
        }
    }

    fn disabled(&self) -> Result<bool> {
        // SAFETY: read the boolean field only if its tag is VT_BOOL.
        unsafe {
            let value = &*self.0.Anonymous.Anonymous;
            if value.vt == VT_BOOL {
                return Ok(value.Anonymous.boolVal == VARIANT_FALSE);
            }
        }
        Ok(self.as_i32()? == 0)
    }

    fn into_dispatch(self) -> Result<IDispatch> {
        // SAFETY: the type tag is read before the member it names.
        unsafe {
            let inner = &self.0.Anonymous.Anonymous;
            if inner.vt != VT_DISPATCH {
                bail!("the RDP client returned no object");
            }
            (*inner.Anonymous.pdispVal)
                .clone()
                .context("the RDP client returned no object")
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// IDispatch late binding, as the previous viewer did.
fn invoke(
    object: &IDispatch,
    name: &str,
    flags: DISPATCH_FLAGS,
    argument: Option<&Variant>,
) -> Result<Variant> {
    let wide_name = wide(name);
    let mut id = 0;
    // SAFETY: `wide_name` is NUL-terminated and outlives the call; one name, one ID.
    unsafe {
        object.GetIDsOfNames(
            &GUID::zeroed(),
            &PCWSTR(wide_name.as_ptr()),
            1,
            0x0400,
            &mut id,
        )
    }
    .with_context(|| format!("the RDP client has no {name}"))?;
    let mut put = DISPID_PROPERTYPUT;
    let parameters = match argument {
        // The control only reads its arguments.
        Some(value) => DISPPARAMS {
            rgvarg: (&value.0 as *const VARIANT).cast_mut(),
            rgdispidNamedArgs: &mut put,
            cArgs: 1,
            cNamedArgs: u32::from(flags == DISPATCH_PROPERTYPUT),
        },
        None => DISPPARAMS::default(),
    };
    let mut result = Variant(VARIANT::default());
    // SAFETY: the parameters point at live locals for the whole call and `result` is a VARIANT the
    // call fills.
    unsafe {
        object.Invoke(
            id,
            &GUID::zeroed(),
            0x0400,
            flags,
            &parameters,
            Some(&mut result.0),
            None,
            None,
        )
    }
    .with_context(|| format!("the RDP client refused {name}"))?;
    Ok(result)
}
fn get(object: &IDispatch, name: &str) -> Result<Variant> {
    invoke(object, name, DISPATCH_PROPERTYGET, None)
}
fn put(object: &IDispatch, name: &str, value: &Variant) -> Result<()> {
    invoke(object, name, DISPATCH_PROPERTYPUT, Some(value)).map(drop)
}
fn call(object: &IDispatch, name: &str) -> Result<()> {
    invoke(object, name, DISPATCH_METHOD, None).map(drop)
}

const NO_AUDIO_DEVICE: &str = "none";
const DISABLED_FEATURES: [&str; 8] = [
    "EnableAutoReconnect",
    "RedirectClipboard",
    "RedirectDrives",
    "RedirectPrinters",
    "RedirectPorts",
    "RedirectSmartCards",
    "RedirectDevices",
    "RedirectPOSDevices",
];

/// Verify every property after setup and during the lifetime of the control.
/// A successful setter says nothing about a later reconnect or policy change.
fn verify_routes(
    microphone: bool,
    silent_probe: bool,
    mut disabled: impl FnMut(&str) -> Result<bool>,
    playback: i32,
    keyboard: i32,
) -> Result<()> {
    for flag in DISABLED_FEATURES {
        ensure!(disabled(flag)?, "RDP did not disable {flag}");
    }
    ensure!(
        disabled("AudioCaptureRedirectionMode")? == !microphone,
        "unexpected RDP microphone mode"
    );
    ensure!(
        playback == if silent_probe { 0 } else { 2 },
        "unexpected RDP playback mode"
    );
    ensure!(keyboard == 0, "RDP did not keep console shortcuts local");
    Ok(())
}

/// Set each endpoint and its mode under the same refusal code. A disabled
/// endpoint or failed verification implicates the redirection policy as a whole.
fn set_audio_routes(
    playback: Option<&str>,
    microphone: bool,
    mut device: impl FnMut(&str, &str) -> Result<()>,
    mut mode: impl FnMut(&str, &Variant) -> Result<()>,
    verify: impl FnOnce() -> Result<()>,
) -> Result<()> {
    use RefusalReason::*;
    let (capture, reason) = if microphone {
        (super::microphone::DEVICE_ID, OwnerMicrophone)
    } else {
        (NO_AUDIO_DEVICE, OwnerRedirection)
    };
    device("AudioCaptureDevice", capture).context(reason)?;
    if let Some(output) = playback {
        let reason = if output == NO_AUDIO_DEVICE {
            OwnerRedirection
        } else {
            OwnerPlayback
        };
        device("AudioPlaybackDevice", output).context(reason)?;
        mode("AudioRedirectionMode", &Variant::int(0)).context(reason)?;
    }
    let enabled = if microphone {
        Variant::yes()
    } else {
        Variant::no()
    };
    mode("AudioCaptureRedirectionMode", &enabled).context(reason)?;
    verify().context(OwnerRedirection)
}

/// The RDP client control and its settings interfaces.
struct Rdp {
    control: IDispatch,
    extended: IMsRdpExtendedSettings,
    options: ClientOptions,
}
impl Rdp {
    /// Host the control in an `AtlAxWin` window under `parent`. ATL 3.0 (`atl.dll`) ships with every
    /// Windows version; it is loaded from System32 only.
    fn create(parent: HWND) -> Result<Self> {
        type Init = unsafe extern "system" fn() -> BOOL;
        type GetControl = unsafe extern "system" fn(HWND, *mut *mut std::ffi::c_void) -> HRESULT;
        // ATL retains the window class for the process. Retain one module
        // reference for that lifetime, including across workstation restarts.
        static ATL: OnceLock<Option<(Init, GetControl)>> = OnceLock::new();
        // SAFETY: the module comes from System32 and remains loaded, and
        // these signatures match atlbase.h. No COM pointer crosses apartments.
        let (init, get_control) = ATL
            .get_or_init(|| unsafe {
                let atl = LoadLibraryExW(w!("atl.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
                let init: Init = std::mem::transmute(GetProcAddress(atl, s!("AtlAxWinInit"))?);
                let get_control: GetControl =
                    std::mem::transmute(GetProcAddress(atl, s!("AtlAxGetControl"))?);
                Some((init, get_control))
            })
            .context("ATL ActiveX hosting is unavailable")?;
        // SAFETY: the window is a child of the live parent on this STA,
        // and AtlAxGetControl returns an owned reference.
        unsafe {
            if !init().as_bool() {
                bail!("ATL could not register its ActiveX window");
            }
            let clsid = wide(RDP_CONTROL);
            let module = GetModuleHandleW(None)?;
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("AtlAxWin"),
                PCWSTR(clsid.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                DESKTOP_WIDTH,
                DESKTOP_HEIGHT,
                Some(parent),
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
            .context("creating the RDP client window")?;
            let mut raw = std::ptr::null_mut();
            get_control(window, &mut raw)
                .ok()
                .context("the RDP client control did not start (mstscax.dll)")?;
            ensure!(!raw.is_null(), "ATL returned no control");
            let unknown = IUnknown::from_raw(raw);
            let control: IDispatch = unknown.cast().context("the RDP client has no IDispatch")?;
            let extended: IMsRdpExtendedSettings = unknown
                .cast()
                .context("the RDP client has no extended settings")?;
            let options = unknown
                .cast()
                .context("the RDP control cannot enforce prompt policy")?;
            Ok(Self {
                control,
                extended,
                options,
            })
        }
    }
    fn extended(&self, name: &str, value: &Variant) -> Result<()> {
        let wide_name = BSTR::from(name);
        // SAFETY: the BSTR and the VARIANT outlive the call, which only reads them.
        unsafe { self.extended.put_property(wide_name.as_ptr(), &value.0) }
            .ok()
            .with_context(|| format!("setting {name}"))
    }
    fn check_routes(&self, silent_probe: bool, microphone: bool) -> Result<()> {
        self.check_audio(silent_probe.then_some(NO_AUDIO_DEVICE), microphone)
    }

    fn check_audio(&self, playback: Option<&str>, microphone: bool) -> Result<()> {
        let advanced = get(&self.control, "AdvancedSettings9")?.into_dispatch()?;
        let secured = get(&self.control, "SecuredSettings2")?.into_dispatch()?;
        verify_routes(
            microphone,
            playback.is_some(),
            |name| get(&advanced, name)?.disabled(),
            get(&advanced, "AudioRedirectionMode")?.as_i32()?,
            get(&secured, "KeyboardHookMode")?.as_i32()?,
        )?;
        let mut expected = Vec::new();
        if playback.is_some() || microphone {
            expected.push((
                "AudioCaptureDevice",
                if microphone {
                    super::microphone::DEVICE_ID
                } else {
                    NO_AUDIO_DEVICE
                },
            ));
        }
        if let Some(playback) = playback {
            expected.push(("AudioPlaybackDevice", playback));
        }
        for (property, expected) in expected {
            let name = BSTR::from(property);
            let mut returned = Variant(VARIANT::default());
            // SAFETY: name is live and returned owns the initialized output.
            // Only access the string when COM has supplied a VT_BSTR.
            unsafe {
                self.extended
                    .get_property(name.as_ptr(), &mut returned.0)
                    .ok()?;
                let value = &*returned.0.Anonymous.Anonymous;
                ensure!(
                    value.vt == VT_BSTR && *value.Anonymous.bstrVal == expected,
                    "the RDP control did not retain the requested audio route"
                );
            }
        }
        Ok(())
    }

    /// The silent diagnostic sets both local audio devices to "none", a
    /// documented pre-connect value:
    /// https://learn.microsoft.com/windows/win32/termserv/imsrdpextendedsettings-property
    /// Never fall back to a default device or a test tone.
    fn configure_audio(&self, playback: Option<&str>, microphone: bool) -> Result<()> {
        ensure!(self.state()? == 0, "cannot change audio while connected");
        let advanced = get(&self.control, "AdvancedSettings9")?.into_dispatch()?;
        set_audio_routes(
            playback,
            microphone,
            |name, value| self.extended(name, &Variant::text(value)),
            |name, value| put(&advanced, name, value),
            || self.check_audio(playback, microphone),
        )
    }

    /// The `Connected` property: 0 disconnected, 1 connected, else connecting.
    fn state(&self) -> Result<i32> {
        get(&self.control, "Connected")?.as_i32()
    }
    fn disconnect_reason(&self) -> Option<i32> {
        get(&self.control, "ExtendedDisconnectReason")
            .and_then(|value| value.as_i32())
            .ok()
    }
    /// Configure the connection without credentials or weakened authentication.
    fn configure(&self, allow_prompt: bool) -> Result<()> {
        let control = &self.control;
        put(control, "Server", &Variant::text("127.0.0.1"))?;
        put(control, "DesktopWidth", &Variant::int(DESKTOP_WIDTH))?;
        put(control, "DesktopHeight", &Variant::int(DESKTOP_HEIGHT))?;
        let advanced = get(control, "AdvancedSettings9")?.into_dispatch()?;
        put(&advanced, "RDPPort", &Variant::int(i32::from(RDP_PORT)))?;
        put(&advanced, "EnableCredSspSupport", &Variant::yes())?;
        for flag in DISABLED_FEATURES {
            put(&advanced, flag, &Variant::no())?;
        }
        put(&advanced, "AudioCaptureRedirectionMode", &Variant::no())?;
        self.extended("AudioCaptureDevice", &Variant::text(NO_AUDIO_DEVICE))?;
        // Do not play remote audio on either desktop or route console shortcuts.
        put(&advanced, "AudioRedirectionMode", &Variant::int(2))?;
        let secured = get(control, "SecuredSettings2")?.into_dispatch()?;
        put(&secured, "KeyboardHookMode", &Variant::int(0))?;
        self.options.configure(allow_prompt)?;
        // This is the only permitted connection mode. Keep the system's
        // certificate and authentication policy intact.
        self.extended("ConnectToChildSession", &Variant::yes())?;
        self.check_routes(false, false)
            .context(RefusalReason::OwnerRedirection)
    }
    fn connect(&self) -> Result<()> {
        call(&self.control, "Connect").context("calling the RDP client's Connect")
    }
    fn disconnect(&self) -> Result<()> {
        call(&self.control, "Disconnect").context("calling the RDP client's Disconnect")
    }
}

struct OleGuard;
impl OleGuard {
    fn init() -> Result<Self> {
        // SAFETY: initializes OLE on this thread; the guard uninitializes it once on drop.
        unsafe { OleInitialize(None) }.context("OLE did not start for the RDP control")?;
        Ok(Self)
    }
}
impl Drop for OleGuard {
    fn drop(&mut self) {
        // SAFETY: this thread initialized OLE in `Self::init`.
        unsafe { OleUninitialize() };
    }
}

/// A top-level window alone on this thread with the ATL-hosted control as its child.
struct ControlWindow {
    hwnd: HWND,
    timer: usize,
}
impl ControlWindow {
    fn create(allow_prompt: bool, timeout: Duration) -> Result<Self> {
        // SAFETY: the class and window belong to this thread, which runs their message loop.
        unsafe {
            let module = GetModuleHandleW(None)?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: HINSTANCE(module.0),
                lpszClassName: w!("RubylightWorkstationOwner"),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                bail!("cannot register the workstation sign-in window");
            }
            // ATL can request focus while constructing the control, before
            // Connect or the first message pump. Disable automatic owners at
            // creation and never show them, even with a startup show flag.
            let (extended, style, position) = if allow_prompt {
                (WINDOW_EX_STYLE(0), WS_OVERLAPPEDWINDOW, CW_USEDEFAULT)
            } else {
                (
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    WS_POPUP | WS_DISABLED,
                    -32000,
                )
            };
            let hwnd = CreateWindowExW(
                extended,
                w!("RubylightWorkstationOwner"),
                w!("Rubylight workstation sign-in"),
                style,
                position,
                position,
                DESKTOP_WIDTH + 32,
                DESKTOP_HEIGHT + 80,
                None,
                None,
                Some(HINSTANCE(module.0)),
                None,
            )
            .context("creating the workstation sign-in window")?;
            if allow_prompt {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            let millis = u32::try_from(timeout.as_millis())
                .unwrap_or(u32::MAX - 1)
                .max(1);
            let timer = SetTimer(Some(hwnd), TIMER_ID, millis, None);
            let window = Self { hwnd, timer };
            ensure!(timer != 0, "could not bound the sign-in window lifetime");
            Ok(window)
        }
    }
    // Sign-in is complete. Keep the provider session alive, without
    // presenting a duplicate of the work desktop on the physical display.
    fn background(&self) -> Result<()> {
        // SAFETY: this is the control's own top-level window on its STA thread.
        unsafe {
            if IsWindowEnabled(self.hwnd).as_bool() {
                let _ = EnableWindow(self.hwnd, false);
            }
            if IsWindowVisible(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
        self.check_background()
    }

    fn check_background(&self) -> Result<()> {
        ensure!(
            // SAFETY: the control owns the window throughout this check.
            unsafe {
                IsWindow(Some(self.hwnd)).as_bool()
                    && !IsWindowVisible(self.hwnd).as_bool()
                    && !IsWindowEnabled(self.hwnd).as_bool()
                    && GetForegroundWindow() != self.hwnd
            },
            "workstation provider window is missing, visible or enabled"
        );
        Ok(())
    }

    fn stop_timer(&mut self) {
        if self.timer != 0 {
            // SAFETY: the timer belongs to this thread's window and is killed once.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), self.timer);
            }
            self.timer = 0;
        }
    }
}
impl Drop for ControlWindow {
    fn drop(&mut self) {
        self.stop_timer();
        // SAFETY: the window belongs to this thread and is destroyed once.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        // The owner controls its own lifetime; a user close must not abandon cleanup.
        WM_CLOSE => LRESULT(0),
        WM_TIMER if wparam.0 == TIMER_ID => {
            TIMED_OUT.set(true);
            // SAFETY: PostQuitMessage posts WM_QUIT to this thread's queue, ending a modal
            // credential dialog's loop if one is active.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: PostQuitMessage only posts to the calling thread's queue.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => {
            // SAFETY: DefWindowProcW is called with the system-supplied message arguments.
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
    }
}

/// Pump this thread's queued messages for the ActiveX control. Returns false on WM_QUIT.
fn pump_messages() -> bool {
    let mut message = MSG::default();
    // Hand control back to verification and cancellation even under load.
    for _ in 0..128 {
        // SAFETY: `message` is a live local; only this thread's queue is drained.
        let available = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() };
        if !available {
            return true;
        }
        if message.message == WM_QUIT {
            return false;
        }
        // SAFETY: the message came from this thread's queue.
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    true
}

fn user_object_name(handle: windows::Win32::Foundation::HANDLE) -> Option<String> {
    let mut name = [0u16; 256];
    // SAFETY: the handle is live for this call and `name` is writable for its byte size.
    unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            size_of::<[u16; 256]>() as u32,
            None,
        )
    }
    .ok()?;
    let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
    Some(String::from_utf16_lossy(&name[..end]))
}

fn interactive_window_station_and_desktop() -> Result<(String, String)> {
    // SAFETY: handles are borrowed from this thread/process and are not closed here.
    let station =
        unsafe { GetProcessWindowStation() }.context("reading this process's window station")?;
    // SAFETY: GetCurrentThreadId has no preconditions; the returned desktop handle is borrowed.
    let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) }
        .context("reading this thread's desktop")?;
    let station_name = user_object_name(windows::Win32::Foundation::HANDLE(station.0))
        .context("reading this process's window station name")?;
    let desktop_name = user_object_name(windows::Win32::Foundation::HANDLE(desktop.0))
        .context("reading this thread's desktop name")?;
    Ok((station_name, desktop_name))
}

fn preflight() -> Result<ProbeLogon> {
    let parent = interactive_console()?;
    let snapshot = inventory()?;
    snapshot.check_child_parent()?;
    super::rdp::check()?;
    ensure!(
        console_active(&snapshot, parent),
        "console changed during preflight"
    );
    Ok(parent)
}

pub(super) fn interactive_console() -> Result<ProbeLogon> {
    ensure!(
        !process::is_system() && !process::elevated()?,
        "the workstation owner requires a limited interactive user"
    );
    let (station, desktop) = interactive_window_station_and_desktop()?;
    ensure!(
        station.eq_ignore_ascii_case("WinSta0")
            && desktop.eq_ignore_ascii_case("Default")
            && crate::input::input_desktop_name()
                .is_some_and(|active| active.eq_ignore_ascii_case(&desktop)),
        "start Work on the local interactive desktop"
    );
    let snapshot = inventory()?;
    let parent = ProbeLogon::observe(snapshot.current_session_id)
        .context("could not identify the active console logon")?;
    ensure!(console_active(&snapshot, parent), "active console required");
    Ok(parent)
}

/// Verify that the installed ActiveX control retains an exact virtual output
/// and no microphone. No connection is attempted. The control never escapes
/// its STA and is destroyed before the watcher's last topology recheck.
pub fn check_disconnected_playback(
    pin: &crate::audio_route::workstation::PlaybackCandidate,
) -> Result<()> {
    let result = check_disconnected_audio(pin.waveform_id().context(RefusalReason::OwnerPlayback)?);
    pin.recheck().context(RefusalReason::OwnerPlayback)?;
    result
}

/// Check the exact settings used by the silent diagnostic, even on a PC
/// with no suitable virtual output. This never connects or tests audibility.
pub fn check_disconnected_silence() -> Result<()> {
    check_disconnected_audio(NO_AUDIO_DEVICE.into())
}

fn check_disconnected_audio(id: String) -> Result<()> {
    let parent = interactive_console().context(RefusalReason::OwnerConsole)?;
    std::thread::Builder::new()
        .name("workstation-audio-preflight".into())
        .spawn(move || -> Result<()> {
            require_console(parent)?;
            let _ole = OleGuard::init()?;
            let window = ControlWindow::create(false, Duration::from_secs(10))?;
            let rdp = Rdp::create(window.hwnd)?;
            rdp.configure(false)?;
            rdp.configure_audio(Some(&id), false)?;
            ensure!(rdp.state()? == 0, "expected a disconnected control");
            rdp.check_audio(Some(&id), false)
                .context(RefusalReason::OwnerRedirection)?;
            ensure!(rdp.state()? == 0, "expected a disconnected control");
            require_console(parent)
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("playback binding unavailable"))?
        .map_err(|error| {
            anyhow::anyhow!("playback binding unavailable").context(owner_reason(&error))
        })?;
    require_console(parent)
}

fn require_console(parent: ProbeLogon) -> Result<()> {
    if interactive_console().context(RefusalReason::OwnerConsole)? != parent {
        return Err(anyhow::anyhow!("console changed").context(RefusalReason::OwnerConsole));
    }
    Ok(())
}

fn console_active(s: &Inventory, logon: ProbeLogon) -> bool {
    let parent = logon.session();
    logon.unchanged()
        && s.console_session_id == Some(parent)
        && s.current_session_id == parent
        && s.sessions.iter().any(|entry| {
            entry.session_id == parent
                && entry.is_console_session
                && entry.connection_status == ConnectionStatus::Active
                && entry.protocol == SessionProtocol::Console
                && entry.protocol_type == Some(0)
                && entry.belongs_to_console_account == Some(true)
        })
}

/// Call only alongside the parent logon check. A disconnected child can
/// lose its protocol, but a live connection must be positively identified
/// as RDP. No other session can supply the child's state.
fn bound_child(s: &Inventory, child: u32) -> Option<&super::SessionInfo> {
    if child == 0
        || child == u32::MAX
        || child == s.current_session_id
        || s.child_sessions_enabled != Some(true)
        || !s.child_session_id_known
        || s.child_session_id != Some(child)
        || s.sessions.len() != 2
    {
        return None;
    }
    let entry = s.sessions.iter().find(|entry| entry.session_id == child)?;
    if entry.is_console_session || entry.belongs_to_console_account == Some(false) {
        return None;
    }
    Some(entry)
}

fn child_state(s: &Inventory, child: u32) -> Option<ConnectionStatus> {
    let entry = bound_child(s, child)?;
    match entry.connection_status {
        ConnectionStatus::Active
            if entry.protocol == SessionProtocol::RemoteDesktop
                && entry.protocol_type == Some(2) =>
        {
            Some(ConnectionStatus::Active)
        }
        ConnectionStatus::Disconnected => Some(ConnectionStatus::Disconnected),
        _ => None,
    }
}

fn wait_for_connected(rdp: &Rdp, timeout: Duration, allow_prompt: bool) -> Result<()> {
    let started = Instant::now();
    let deadline = started + timeout;
    let mut saw_connecting = false;
    let mut last_state = 0;

    loop {
        if TIMED_OUT.get() || Instant::now() >= deadline {
            bail!(
                "timed out after {}s waiting for the child session (last RDP state {last_state}, extended reason {})",
                timeout.as_secs(),
                rdp.disconnect_reason().unwrap_or(0)
            );
        }
        if !pump_messages() || TIMED_OUT.get() {
            bail!("the desktop message loop ended before the child session connected");
        }
        let state = rdp.state()?;
        last_state = state;
        if state == 1 {
            return Ok(());
        }
        if state == 2 {
            saw_connecting = true;
        } else if state == 0 {
            let settled =
                saw_connecting || (!allow_prompt && started.elapsed() >= Duration::from_secs(3));
            if settled {
                let reason = rdp.disconnect_reason().unwrap_or(0);
                bail!(
                    "the RDP client disconnected before the child session connected (extended reason {reason})"
                );
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Observe a child only after our control connects. Never take ownership
/// of a session discovered during configuration, failure or disconnect.
fn connected_child(rdp: &Rdp, parent: ProbeLogon, before_connect: u64) -> Result<ProbeLogon> {
    let deadline = Instant::now() + CHILD_ENUMERATION_TIMEOUT;
    let mut candidate = None;
    loop {
        let snapshot = inventory()?;
        ensure!(
            console_active(&snapshot, parent),
            "physical console changed"
        );
        ensure!(rdp.state()? == 1, "child connection was lost");
        if let Some(id) = snapshot.child_session_id {
            ensure!(
                *candidate.get_or_insert(id) == id,
                "child session changed during sign-in"
            );
            if child_state(&snapshot, id) == Some(ConnectionStatus::Active)
                && let Some(logon) = ProbeLogon::observe(id)
            {
                ensure!(
                    logon.started_during(before_connect, process::now()),
                    "the child logon was not created by this connection attempt"
                );
                return Ok(logon);
            }
        } else {
            ensure!(
                candidate.is_none(),
                "child session disappeared during sign-in"
            );
        }
        ensure!(
            Instant::now() < deadline,
            "no distinct active Windows child session with a verified console account and logon time appeared"
        );
        pump_messages();
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn check_live_child(parent: ProbeLogon, child: ProbeLogon) -> Result<()> {
    let snapshot = inventory()?;
    ensure!(
        console_active(&snapshot, parent)
            && child.unchanged()
            && child_state(&snapshot, child.session()) == Some(ConnectionStatus::Active),
        "session identity changed during observation"
    );
    Ok(())
}

// The ActiveX control can report disconnected while WTS still lists the
// original child as Active without its RDP protocol. This state only permits
// waiting. A returning connection or any drift after Disconnected is terminal.
fn disconnect_sample(
    snapshot: &Inventory,
    child: u32,
    waiting: bool,
    detached: bool,
) -> std::result::Result<ConnectionStatus, &'static str> {
    let entry = bound_child(snapshot, child).ok_or("child_binding")?;
    match child_state(snapshot, child) {
        Some(ConnectionStatus::Disconnected) => Ok(ConnectionStatus::Disconnected),
        _ if detached => Err("child_reattached"),
        Some(ConnectionStatus::Active) if waiting => Err("child_reconnected"),
        Some(ConnectionStatus::Active) => Ok(ConnectionStatus::Active),
        None if matches!(
            entry.connection_status,
            ConnectionStatus::Active | ConnectionStatus::Connected
        ) && matches!(
            entry.protocol,
            SessionProtocol::Unknown | SessionProtocol::Console
        ) =>
        {
            Ok(ConnectionStatus::Unknown)
        }
        _ => Err("child_state"),
    }
}

fn cleanup(
    rdp: &Rdp,
    parent: ProbeLogon,
    owned: Option<ProbeLogon>,
    observe: bool,
) -> std::result::Result<bool, &'static str> {
    // Disconnect our control on every path. A lost connection or ambiguous
    // logon cannot be reacquired as ours from the post-disconnect inventory.
    let state = rdp.state().map_err(|_| "control_state")?;
    let verified = state == 1 && owned.is_some_and(|child| check_live_child(parent, child).is_ok());
    if state != 0 {
        rdp.disconnect().map_err(|_| "control_disconnect")?;
    }
    let deadline = Instant::now() + DISCONNECT_TIMEOUT;
    while rdp.state().map_err(|_| "control_state")? != 0 {
        if Instant::now() >= deadline {
            return Err("control_disconnect_timeout");
        }
        pump_messages();
        std::thread::sleep(POLL_INTERVAL);
    }
    let mut now = inventory().map_err(|_| "inventory")?;
    if !console_active(&now, parent) {
        return Err("parent_after_disconnect");
    }
    let Some(logon) = owned else {
        now.check_child_parent().map_err(|_| "unverified_child")?;
        return Ok(false);
    };
    if !verified {
        return Err("before_disconnect");
    }
    let child = logon.session();
    let mut detached = None;
    let mut transition = None;
    let wts_deadline = Instant::now() + WTS_DISCONNECT_TIMEOUT;
    // The local control can finish disconnecting before WTS publishes
    // the transition. A still-connected desktop must never be signed out.
    loop {
        if !console_active(&now, parent) {
            return Err("parent_logon");
        }
        if now.check_child_parent().is_ok() {
            return Ok(false);
        }
        let state = disconnect_sample(&now, child, transition.is_some(), detached.is_some())?;
        if state == ConnectionStatus::Unknown
            && transition.get_or_insert_with(Instant::now).elapsed() >= CHILD_TRANSITION_TIMEOUT
        {
            return Err("child_transition_timeout");
        }
        if !logon.unchanged() {
            return Err("child_logon");
        }
        if state == ConnectionStatus::Disconnected {
            let since = detached.get_or_insert_with(Instant::now);
            if !observe || since.elapsed() >= Duration::from_secs(8) {
                break;
            }
        } else if Instant::now() >= wts_deadline {
            return Err("disconnect_timeout");
        }
        pump_messages();
        std::thread::sleep(Duration::from_millis(200));
        now = inventory().map_err(|_| "inventory")?;
    }
    // The WTS logon checks above can take time. Get a fresh disconnected
    // state immediately before the only call that can sign out a session.
    let final_snapshot = inventory().map_err(|_| "inventory")?;
    if !(console_active(&final_snapshot, parent)
        && child_state(&final_snapshot, child) == Some(ConnectionStatus::Disconnected)
        && logon.still_disconnected())
    {
        return Err("before_logoff");
    }
    // SAFETY: the only target is the new active child observed during the
    // successful connection and checked again after disconnect.
    unsafe { WTSLogoffSession(None, child, false) }.map_err(|_| "logoff_request")?;
    let deadline = Instant::now() + CHILD_LOGOFF_TIMEOUT;
    loop {
        let after = inventory().map_err(|_| "inventory")?;
        if !console_active(&after, parent) {
            return Err("parent_after_logoff");
        }
        if after.check_child_parent().is_ok() {
            return Ok(observe);
        }
        if Instant::now() >= deadline {
            return Err("logoff_timeout");
        }
        pump_messages();
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// There is deliberately no password-bearing variant.
#[derive(Clone, Copy)]
pub enum SignIn {
    Automatic,
    LocalWindowsPrompt,
}

impl SignIn {
    /// Also used by the local diagnostic's independent sign-in deadline.
    pub fn timeout(self) -> Duration {
        match self {
            Self::Automatic => AUTO_CONNECT_TIMEOUT,
            Self::LocalWindowsPrompt => PROMPT_CONNECT_TIMEOUT,
        }
    }
}

/// A generation-scoped owner for the active physical user's interactive
/// process. No network or Windows changes occur until the coordinator starts
/// it. RDP audio and all peripheral redirection remain disabled.
pub fn child_desktop(sign_in: SignIn) -> RetainedDesktop {
    desktop(sign_in, None)
}

/// Metadata for the local diagnostic. Only the diagnostic asks Windows to
/// stay disconnected for eight seconds before checking sign-out authority.
#[derive(Clone)]
pub struct Observation {
    silent_audio: bool,
    speakers: Option<SpeakerBinding>,
    microphone: bool,
    remained: Arc<OnceLock<bool>>,
    cleanup_failure: Arc<OnceLock<&'static str>>,
}

impl Observation {
    pub fn desktop(sign_in: SignIn, silent_audio: bool) -> (RetainedDesktop, Self) {
        let observation = Self {
            silent_audio,
            speakers: None,
            microphone: false,
            remained: Arc::default(),
            cleanup_failure: Arc::default(),
        };
        (desktop(sign_in, Some(observation.clone())), observation)
    }

    /// Local, automatic diagnostic only. The caller must keep the speaker
    /// watch on its MTA and recheck it throughout observation and teardown.
    /// No arbitrary device, prompt, microphone, or default fallback.
    pub fn with_speakers(pin: &PlaybackCandidate) -> Result<(RetainedDesktop, Self)> {
        let speakers = pin.speaker_binding()?;
        check_disconnected_playback(pin)?;
        speakers.checked_id()?;
        let observation = Self {
            silent_audio: false,
            speakers: Some(speakers),
            microphone: false,
            remained: Arc::default(),
            cleanup_failure: Arc::default(),
        };
        Ok((
            desktop(SignIn::Automatic, Some(observation.clone())),
            observation,
        ))
    }

    /// Fixed local step only. Never return OS messages or session identifiers.
    pub fn cleanup_failure(&self) -> Option<&'static str> {
        self.cleanup_failure.get().copied()
    }

    pub fn remained_disconnected(&self) -> Option<bool> {
        self.remained.get().copied()
    }
}

fn desktop(sign_in: SignIn, observation: Option<Observation>) -> RetainedDesktop {
    retained(sign_in, observation, None)
}
/// The installed session retains the speaker pin on its owning helper.
/// Only an explicit local diagnostic delays sign-out to observe disconnect.
pub(super) fn provisioned(
    sign_in: SignIn,
    pin: Option<&PlaybackCandidate>,
    microphone: bool,
    display: DisplayPipe,
) -> Result<RetainedDesktop> {
    let speakers = if let Some(pin) = pin {
        if !matches!(sign_in, SignIn::Automatic) {
            return Err(
                anyhow::anyhow!("automatic sign-in required").context(RefusalReason::OwnerSignIn)
            );
        }
        let speakers = pin
            .speaker_binding()
            .context(RefusalReason::OwnerPlayback)?;
        check_disconnected_playback(pin)?;
        speakers
            .checked_id()
            .context(RefusalReason::OwnerPlayback)?;
        Some(speakers)
    } else {
        None
    };
    let observation = (speakers.is_some() || microphone).then(|| Observation {
        silent_audio: false,
        speakers,
        microphone,
        remained: Arc::default(),
        cleanup_failure: Arc::default(),
    });
    Ok(retained(sign_in, observation, Some(display)))
}
fn retained(
    sign_in: SignIn,
    observation: Option<Observation>,
    display: Option<DisplayPipe>,
) -> RetainedDesktop {
    RetainedDesktop::new(
        move || {
            Box::new(Owner {
                sign_in,
                observation: observation.clone(),
                last_inventory: None,
                connection: None,
                display: display.clone(),
                child_identity_uncertain: false,
            })
        },
        sign_in.timeout() + Duration::from_secs(8),
        DISCONNECT_TIMEOUT + CHILD_LOGOFF_TIMEOUT + Duration::from_secs(15),
    )
}

struct Owner {
    display: Option<DisplayPipe>,
    sign_in: SignIn,
    observation: Option<Observation>,
    last_inventory: Option<Instant>,
    connection: Option<Connection>,
    /// True only when child identity verification itself failed during `open`/`check`.
    child_identity_uncertain: bool,
}

// Field order ensures all control references and the window are destroyed
// before uninitializing OLE, even when the channel goes away without Finish.
struct Connection {
    rdp: Rdp,
    window: ControlWindow,
    parent: ProbeLogon,
    child: Option<ProbeLogon>,
    _ole: OleGuard,
    keys: Option<super::webauthn::Companion>,
    _reservation: Reservation,
}

impl Owner {
    fn speakers(&self) -> Option<&SpeakerBinding> {
        self.observation.as_ref()?.speakers.as_ref()
    }

    fn silent(&self) -> bool {
        self.observation.as_ref().is_some_and(|o| o.silent_audio)
    }

    fn microphone(&self) -> bool {
        self.observation.as_ref().is_some_and(|o| o.microphone)
    }

    fn start(&mut self, deadline: Instant) -> Result<ChildSessions> {
        use RefusalReason::*;
        self.child_identity_uncertain = false;
        let reservation = Reservation::acquire().context(OwnerConsole)?;
        TIMED_OUT.set(false);
        let parent = preflight().context(OwnerConsole)?;
        let timeout = self.sign_in.timeout();
        let prompt = matches!(self.sign_in, SignIn::LocalWindowsPrompt);
        let ole = OleGuard::init()?;
        let window = ControlWindow::create(prompt, timeout)?;
        let rdp = Rdp::create(window.hwnd)?;
        if !prompt {
            window.check_background()?;
        }
        if self.microphone() {
            super::microphone::install().context(OwnerMicrophone)?;
            super::microphone::reset();
        }
        rdp.configure(prompt)?;
        let keys = self
            .display
            .as_ref()
            .map(|_| super::webauthn::Companion::load())
            .transpose()
            .context(OwnerSecurityKey)?;
        if let Some(keys) = &keys {
            let advanced = get(&rdp.control, "AdvancedSettings9")?.into_dispatch()?;
            put(&advanced, "PluginDlls", &Variant::text(keys.path())).context(OwnerSecurityKey)?;
        }
        if let Some(binding) = self.speakers() {
            rdp.configure_audio(
                Some(binding.checked_id().context(OwnerPlayback)?),
                self.microphone(),
            )?;
        } else if self.silent() {
            // Only a diagnostic Observation can request this route. Whether
            // Windows can sign in automatically is independent of audio.
            rdp.configure_audio(Some(NO_AUDIO_DEVICE), false)?;
        } else if self.microphone() {
            rdp.configure_audio(None, true)?;
        }
        if preflight().context(OwnerConsole)? != parent {
            return Err(
                anyhow::anyhow!("console changed while configuring the control")
                    .context(OwnerConsole),
            );
        }
        // Even a failed Connect may have changed Windows state. Keep the
        // control for rollback, never infer ownership from a later inventory.
        if let Some(binding) = self.speakers() {
            rdp.check_audio(
                Some(binding.checked_id().context(OwnerPlayback)?),
                self.microphone(),
            )
            .context(OwnerRedirection)?;
        } else if self.microphone() {
            rdp.check_audio(None, true).context(OwnerRedirection)?;
        }
        let connection = self.connection.insert(Connection {
            rdp,
            window,
            parent,
            child: None,
            _ole: ole,
            keys,
            _reservation: reservation,
        });
        let before = process::now();
        ensure!(before != 0, "missing connection timestamp");
        let timeout = timeout.min(deadline.saturating_duration_since(Instant::now()));
        ensure!(!timeout.is_zero(), "workstation startup expired");
        let attempt = connection
            .rdp
            .connect()
            .and_then(|_| wait_for_connected(&connection.rdp, timeout, prompt))
            .context(OwnerSignIn);
        connection.window.stop_timer();
        connection.window.background()?;
        if prompt {
            attempt?;
        } else {
            attempt.context(
                "Automatic child connection failed. Check that Windows child sessions were enabled before the current PC sign-in. Smart card sign-ins require a local Windows prompt.",
            )?;
        }
        let child = connected_child(&connection.rdp, parent, before).context(OwnerIdentity)?;
        connection.child = Some(child);
        self.check()
    }

    fn check(&mut self) -> Result<ChildSessions> {
        let connection = self
            .connection
            .as_ref()
            .context("missing workstation control")?;
        let child = connection.child.context("child identity missing")?;
        ensure!(
            pump_messages() && !TIMED_OUT.get() && connection.rdp.state()? == 1,
            "workstation connection was lost"
        );
        connection.window.check_background()?;
        // Only a supervised desktop has a display pipe. Its SYSTEM launcher
        // independently verifies the complete inventory and both tokens
        // before and after each exchange. Retain the STA's own full check on
        // a fixed cadence, while confirming both sign-ins, the live RDP
        // connection, visibility and all redirections on every request.
        let started = Instant::now();
        if self.display.is_none() || super::readback_due(self.last_inventory, started) {
            if let Err(error) = check_live_child(connection.parent, child) {
                self.child_identity_uncertain = true;
                return Err(error.context(RefusalReason::OwnerIdentity));
            }
            self.last_inventory = Some(started);
        } else {
            let still_live = process::current_session().context(RefusalReason::OwnerIdentity)?
                == connection.parent.session()
                && process::console_session() == connection.parent.session()
                && connection.parent.active()
                && child.active();
            if !still_live {
                self.child_identity_uncertain = true;
                return Err(anyhow::anyhow!("workstation sign-in changed")
                    .context(RefusalReason::OwnerIdentity));
            }
        }
        if let Some(binding) = self.speakers() {
            let checked_id = || binding.checked_id().context(RefusalReason::OwnerPlayback);
            let checked = checked_id()
                .and_then(|id| {
                    connection
                        .rdp
                        .check_audio(Some(id), self.microphone())
                        .context(RefusalReason::OwnerRedirection)
                })
                .and_then(|_| checked_id());
            if let Err(error) = checked {
                self.abort_speaker_test();
                return Err(error);
            }
        } else {
            connection
                .rdp
                .check_routes(self.silent(), self.microphone())
                .context(RefusalReason::OwnerRedirection)?;
        }
        Ok(ChildSessions {
            parent: connection.parent.session(),
            child: child.session(),
        })
    }

    /// The route and the logon are independent. If the route is withdrawn,
    /// stop the local test immediately while we still own its control. The
    /// normal cleanup routine independently verifies the current pair before
    /// disconnect and before logoff. Never reacquire a disconnected child.
    fn abort_speaker_test(&mut self) {
        let Some(observation) = self.observation.as_ref().filter(|o| o.speakers.is_some()) else {
            return;
        };
        let Some(connection) = self.connection.take() else {
            return;
        };
        match cleanup(&connection.rdp, connection.parent, connection.child, false) {
            Ok(_) => {
                let _ = observation.remained.set(false);
            }
            Err(stage) => {
                let _ = observation.cleanup_failure.set(stage);
            }
        }
        if self.microphone() {
            super::microphone::reset();
        }
    }
}

// Only typed context crosses the supervised boundary. Never derive a code
// from Windows messages, identities, file names or COM diagnostics.
fn owner_reason(error: &anyhow::Error) -> RefusalReason {
    error
        .downcast_ref::<RefusalReason>()
        .copied()
        .unwrap_or(RefusalReason::OwnerControl)
}

pub(super) fn owner_refusal(error: &anyhow::Error) -> ProviderError {
    owner_reason(error).into_error()
}

impl DesktopOwner for Owner {
    fn open(&mut self, deadline: Instant) -> Result<ChildSessions, ProviderError> {
        let pair = self.start(deadline).map_err(|error| {
            // Only clear child identity when identity verification itself failed.
            // On non-identity route/redirection or background errors, preserve the
            // verified child so Owner::finish can disconnect and log off instead of
            // leaking an orphaned child session.
            if self.child_identity_uncertain
                && let Some(connection) = &mut self.connection
            {
                connection.child = None;
            }
            if self.display.is_some() {
                owner_refusal(&error)
            } else {
                // Preserve local diagnostic detail for the standalone probe.
                ProviderError::failed(format!("{error:#}"))
            }
        })?;
        // A missing DVC listener invalidates the opening, but does not erase
        // the independently verified child required for rollback.
        if let Some(keys) = self.connection.as_ref().and_then(|c| c.keys.as_ref()) {
            keys.ready()
                .map_err(|_| RefusalReason::OwnerSecurityKey.into_error())?;
        }
        Ok(pair)
    }

    fn pump(&mut self) -> Result<(), ProviderError> {
        let connection = self.connection.as_ref().ok_or(ProviderError::Unavailable)?;
        if !pump_messages() || TIMED_OUT.get() || connection.window.check_background().is_err() {
            return Err(ProviderError::Unavailable);
        }
        if self
            .speakers()
            .is_some_and(|binding| binding.checked_id().is_err())
        {
            self.abort_speaker_test();
            return Err(ProviderError::Unavailable);
        }
        if let Some(keys) = &connection.keys {
            keys.pump(|| {
                check_live_child(
                    connection.parent,
                    connection.child.context("missing child")?,
                )
            })
            .map_err(|_| ProviderError::Unavailable)?;
        }
        self.service_display()
            .map_err(|_| ProviderError::Unavailable)
    }

    fn verify(&mut self) -> Result<ChildSessions, ProviderError> {
        self.check().map_err(|error| owner_refusal(&error))
    }

    fn finish(&mut self) -> Result<(), ProviderError> {
        let Some(connection) = &self.connection else {
            // Preflight failed before the first Connect attempt, or an earlier
            // `abort_speaker_test()` already consumed `self.connection`.
            if self.microphone() {
                super::microphone::reset();
            }
            if self
                .observation
                .as_ref()
                .and_then(|o| o.cleanup_failure.get())
                .is_some()
            {
                return Err(ProviderError::failed(
                    "child cleanup unverified, check local sessions",
                ));
            }
            return Ok(());
        };
        if let Some(keys) = &connection.keys {
            keys.stop()
        }
        let result = cleanup(
            &connection.rdp,
            connection.parent,
            connection.child,
            self.display.is_none() && self.observation.is_some() && connection.child.is_some(),
        );
        if self.microphone() {
            super::microphone::reset();
        }
        let remained = result.map_err(|stage| {
            if let Some(observation) = &self.observation {
                let _ = observation.cleanup_failure.set(stage);
            }
            ProviderError::failed("child cleanup unverified, check local sessions")
        })?;
        if let Some(observation) = &self.observation {
            let _ = observation.remained.set(remained);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_refusal_uses_typed_context_only() {
        let detail = anyhow::anyhow!("owner_playback");
        assert_eq!(
            owner_refusal(&detail),
            RefusalReason::OwnerControl.into_error()
        );
        let nested = detail
            .context(RefusalReason::OwnerSignIn)
            .context("private Windows diagnostic");
        assert_eq!(
            owner_refusal(&nested),
            RefusalReason::OwnerSignIn.into_error()
        );
    }

    #[test]
    fn combined_audio_refusals_identify_the_failing_route() {
        use RefusalReason::*;
        for (failing, expected) in [
            ("AudioCaptureDevice", OwnerMicrophone),
            ("AudioCaptureRedirectionMode", OwnerMicrophone),
            ("AudioPlaybackDevice", OwnerPlayback),
            ("AudioRedirectionMode", OwnerPlayback),
            ("verify", OwnerRedirection),
        ] {
            let check = |name: &str| -> Result<()> {
                ensure!(name != failing, "private diagnostic");
                Ok(())
            };
            let error = set_audio_routes(
                Some("output"),
                true,
                |name, _| check(name),
                |name, _| check(name),
                || check("verify"),
            )
            .unwrap_err();
            assert_eq!(owner_refusal(&error), expected.into_error(), "{failing}");
        }
    }

    #[test]
    fn disabled_means_explicit_false_or_integer_zero() {
        assert!(Variant(VARIANT::default()).disabled().is_err());
        assert!(Variant::text("0").disabled().is_err());
        assert!(
            Variant::new(VT_UI4, |v| v.ulVal = u32::MAX)
                .as_i32()
                .is_err()
        );
        assert!(Variant::no().as_i32().is_err());
        assert!(Variant::no().disabled().unwrap());
        assert!(Variant::int(0).disabled().unwrap());
        assert!(!Variant::yes().disabled().unwrap());
        assert!(!Variant::int(1).disabled().unwrap());
        assert_eq!(Variant::new(VT_I2, |v| v.iVal = 1).as_i32().unwrap(), 1);
    }

    #[test]
    fn redirection_drift_or_unknown_state_rejects_the_control() {
        for microphone in [false, true] {
            for (silent, expected) in [(true, 0), (false, 2)] {
                let mut observed = Vec::new();
                let expected_capture = !microphone;
                verify_routes(
                    microphone,
                    silent,
                    |name| {
                        observed.push(name.to_string());
                        if name == "AudioCaptureRedirectionMode" {
                            Ok(expected_capture)
                        } else {
                            Ok(true)
                        }
                    },
                    expected,
                    0,
                )
                .unwrap();
                assert!(observed.iter().any(|name| name == "RedirectClipboard"));
                assert!(
                    observed
                        .iter()
                        .any(|name| name == "AudioCaptureRedirectionMode")
                );
                assert_eq!(observed.len(), DISABLED_FEATURES.len() + 1);
                for flag in DISABLED_FEATURES {
                    assert!(
                        verify_routes(
                            microphone,
                            silent,
                            |name| Ok(name != flag && name != "AudioCaptureRedirectionMode"
                                || name == "AudioCaptureRedirectionMode" && expected_capture),
                            expected,
                            0
                        )
                        .is_err()
                    );
                    assert!(
                        verify_routes(
                            microphone,
                            silent,
                            |name| {
                                ensure!(name != flag, "unknown");
                                if name == "AudioCaptureRedirectionMode" {
                                    Ok(expected_capture)
                                } else {
                                    Ok(true)
                                }
                            },
                            expected,
                            0
                        )
                        .is_err()
                    );
                }
                assert!(
                    verify_routes(
                        microphone,
                        silent,
                        |name| Ok(if name == "AudioCaptureRedirectionMode" {
                            microphone
                        } else {
                            true
                        }),
                        expected,
                        0
                    )
                    .is_err()
                );
                for playback in [-1, 0, 1, 2, 3] {
                    assert_eq!(
                        verify_routes(
                            microphone,
                            silent,
                            |name| Ok(if name == "AudioCaptureRedirectionMode" {
                                expected_capture
                            } else {
                                true
                            }),
                            playback,
                            0
                        )
                        .is_ok(),
                        playback == expected
                    );
                }
                assert!(
                    verify_routes(
                        microphone,
                        silent,
                        |name| Ok(if name == "AudioCaptureRedirectionMode" {
                            expected_capture
                        } else {
                            true
                        }),
                        expected,
                        1
                    )
                    .is_err()
                );
            }
        }
    }

    #[test]
    fn only_a_verified_active_rdp_child_can_be_followed_through_disconnect() {
        use crate::workstation::SessionInfo;
        let console = SessionInfo {
            session_id: 1,
            connection_status: ConnectionStatus::Active,
            connection_status_code: 0,
            protocol: SessionProtocol::Console,
            protocol_type: Some(0),
            is_console_session: true,
            belongs_to_console_account: Some(true),
        };
        let child = SessionInfo {
            session_id: 2,
            protocol: SessionProtocol::RemoteDesktop,
            protocol_type: Some(2),
            is_console_session: false,
            belongs_to_console_account: None, // A limited caller verifies the WTS logon separately.
            ..console.clone()
        };
        let mut snapshot = Inventory {
            current_session_id: 1,
            console_session_id: Some(1),
            child_session_id: Some(2),
            child_session_id_known: true,
            child_sessions_enabled: Some(true),
            sessions: vec![console, child],
        };
        assert_eq!(child_state(&snapshot, 2), Some(ConnectionStatus::Active));
        assert_eq!(child_state(&snapshot, 1), None);
        assert_eq!(child_state(&snapshot, 3), None);
        assert_eq!(
            disconnect_sample(&snapshot, 2, true, false),
            Err("child_reconnected")
        );
        snapshot.sessions[1].protocol_type = None;
        assert_eq!(child_state(&snapshot, 2), None);
        snapshot.sessions[1].protocol = SessionProtocol::Console;
        snapshot.sessions[1].protocol_type = Some(0);
        assert_eq!(child_state(&snapshot, 2), None);
        snapshot.sessions[1].protocol = SessionProtocol::Unknown;
        snapshot.sessions[1].protocol_type = None;
        assert_eq!(
            disconnect_sample(&snapshot, 2, false, false),
            Ok(ConnectionStatus::Unknown)
        );
        assert!(disconnect_sample(&snapshot, 2, false, true).is_err());
        snapshot.sessions[1].connection_status = ConnectionStatus::Disconnected;
        assert_eq!(
            disconnect_sample(&snapshot, 2, true, false),
            Ok(ConnectionStatus::Disconnected)
        );
        assert_eq!(
            child_state(&snapshot, 2),
            Some(ConnectionStatus::Disconnected)
        );
        snapshot.child_session_id_known = false;
        assert_eq!(child_state(&snapshot, 2), None);
        assert!(disconnect_sample(&snapshot, 2, true, false).is_err());
        snapshot.child_session_id_known = true;
        snapshot.sessions[1].is_console_session = true;
        assert_eq!(child_state(&snapshot, 2), None);
        snapshot.sessions[1].is_console_session = false;
        snapshot.sessions[1].belongs_to_console_account = Some(false);
        assert_eq!(child_state(&snapshot, 2), None);
        snapshot.sessions[1].belongs_to_console_account = None;
        snapshot.sessions.push(snapshot.sessions[1].clone());
        assert_eq!(child_state(&snapshot, 2), None);
    }

    #[test]
    #[ignore = "requires an interactive Windows test desktop with the RDP control"]
    fn silent_audio_preflight_without_connection() -> Result<()> {
        check_disconnected_silence()
    }

    /// Exercise the installed control with synthetic, deliberately unassigned
    /// device IDs. Successful round-tripping alone cannot establish routing.
    #[test]
    #[ignore = "requires an interactive Windows test desktop with the RDP control"]
    #[allow(clippy::print_stdout)]
    fn disconnected_audio_properties() -> Result<()> {
        let _ole = OleGuard::init()?;
        let window = ControlWindow::create(false, Duration::from_secs(10))?;
        let rdp = Rdp::create(window.hwnd)?;
        rdp.configure(false)?;
        assert_eq!(rdp.state()?, 0);
        for (property, id) in [
            (
                "AudioPlaybackDevice",
                "{0.0.0.00000000}.{00000000-0000-0000-0000-000000000001}",
            ),
            (
                "AudioCaptureDevice",
                "{0.0.1.00000000}.{00000000-0000-0000-0000-000000000002}",
            ),
        ] {
            let name = BSTR::from(property);
            let requested = Variant::text(id);
            let mut returned = Variant(VARIANT::default());
            // SAFETY: name and requested outlive both calls. returned owns the
            // initialized VARIANT and releases any string allocated by COM.
            let result = unsafe {
                let put = rdp.extended.put_property(name.as_ptr(), &requested.0);
                if put.is_err() {
                    "rejected"
                } else if rdp
                    .extended
                    .get_property(name.as_ptr(), &mut returned.0)
                    .is_err()
                {
                    "unreadable"
                } else {
                    let value = &*returned.0.Anonymous.Anonymous;
                    if value.vt == VT_BSTR && *value.Anonymous.bstrVal == id {
                        "accepted_unassigned_id"
                    } else {
                        "value_changed"
                    }
                }
            };
            println!("{property} {result}");
        }
        assert_eq!(rdp.state()?, 0);
        Ok(())
    }

    #[test]
    fn client_options_match_the_windows_mstscax_type_library() {
        use std::mem::offset_of;
        let slot = size_of::<usize>();
        assert_eq!(offset_of!(ClientOptionsVtable, prompt), 19 * slot);
        assert_eq!(offset_of!(ClientOptionsVtable, save), 45 * slot);
        assert_eq!(offset_of!(ClientOptionsVtable, allow), 63 * slot);
        assert_eq!(size_of::<ClientOptionsVtable>(), 65 * slot);
    }
}
