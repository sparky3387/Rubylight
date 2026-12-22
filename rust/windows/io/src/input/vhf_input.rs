//! First-party UMDF2 VHF virtual keyboard, relative/absolute mouse, and Windows
//! Precision Touchpad host client (`rubylight-vgamepad-proto` IOCTLs `0x820..=0x829`).
//!
//! When the Rubylight VHF driver is installed and advertises `VIRTUAL_KEYBOARD`,
//! `VIRTUAL_MOUSE`, and `VIRTUAL_TOUCHPAD` in `IOCTL_QUERY_INFO`, input flows
//! directly through hardware-origin VHF HID children without requiring `usbip-win2`.
//! When the driver is absent, disabled, or an older build without these bits, every
//! caller falls back cleanly to `usbip-win2` / `SendInput`.

use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::time::{Duration, Instant};

use butterpollo_input_policy::{
    hid_keymap::HidKey,
    virtual_hid::{Contact, MAX_CONTACTS},
};
use rubylight_vgamepad_proto::profiles::vhid_input::{
    KEYBOARD_PRODUCT_ID, MOUSE_PRODUCT_ID, VENDOR_ID,
};
use rubylight_vgamepad_proto::protocol::{
    IOCTL_QUERY_INFO, IOCTL_VHID_CLOSE_KEYBOARD, IOCTL_VHID_CLOSE_MOUSE, IOCTL_VHID_CLOSE_TOUCHPAD,
    IOCTL_VHID_OPEN_KEYBOARD, IOCTL_VHID_OPEN_MOUSE, IOCTL_VHID_OPEN_TOUCHPAD,
    IOCTL_VHID_QUERY_TOUCHPAD, IOCTL_VHID_SUBMIT_KEYBOARD, IOCTL_VHID_SUBMIT_MOUSE,
    IOCTL_VHID_SUBMIT_TOUCHPAD, PROTOCOL_VERSION, QueryInfoRequest, QueryInfoResponse,
    RequestHeader, VhidKeyboardSubmitRequest, VhidMouseSubmitRequest, VhidOpenTouchpadRequest,
    VhidSimpleRequest, VhidTouchpadContact, VhidTouchpadStatusResponse, VhidTouchpadSubmitRequest,
    feature_mask, vhid_mouse_flags,
};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_PROB_DISABLED, CM_PROB_DISABLED_SERVICE, CM_PROB_NEED_RESTART, DI_NEEDREBOOT,
    DI_NEEDRESTART, DIGCF_ALLCLASSES, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, DN_HAS_PROBLEM,
    DN_STARTED, HDEVINFO, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    SP_DEVINFO_DATA, SPDRP_HARDWAREID, SPINT_ACTIVE, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInfo, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Foundation::{
    CloseHandle, E_HANDLE, ERROR_DEVICE_NOT_CONNECTED, ERROR_DEVICE_REMOVED,
    ERROR_DRIVER_PROCESS_TERMINATED, ERROR_NO_MORE_ITEMS, ERROR_NOT_READY, HANDLE,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::Input::{
    GetRawInputDeviceInfoW, GetRawInputDeviceList, RAWINPUTDEVICELIST, RID_DEVICE_INFO_TYPE,
    RIDI_DEVICENAME, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
};
use windows::core::{GUID, PCWSTR, w};

use super::{
    gamepad_backend::{
        VHF_INTERFACE,
        recovery::{self, DevnodeState},
    },
    open_interface,
    virtual_hid::{Availability, Op},
};

/// How long a negative probe or failed open is cached before retrying the driver.
const RETRY: Duration = Duration::from_secs(5);
/// Maximum time to wait for Windows PnP (`kbdhid.sys` / `mouhid.sys`) and `win32k` Raw Input
/// to start a newly opened VHF keyboard or mouse child before retiring the unstarted child
/// and staying on `SendInput` (#269).
const CHILD_READY_TIMEOUT: Duration = Duration::from_secs(3);
/// Poll interval while waiting off-thread for a VHF keyboard or mouse child to attach.
const CHILD_READY_POLL: Duration = Duration::from_millis(50);
/// Standard Windows device interface GUID for started keyboard class devices (`GUID_DEVINTERFACE_KEYBOARD`).
const GUID_DEVINTERFACE_KEYBOARD: GUID = GUID::from_u128(0x884b_96c3_56ef_11d1_bc8c_00a0_c914_05dd);
/// Standard Windows device interface GUID for started mouse class devices (`GUID_DEVINTERFACE_MOUSE`).
const GUID_DEVINTERFACE_MOUSE: GUID = GUID::from_u128(0x378d_e44c_56ef_11d1_bc8c_00a0_c914_05dd);
/// Grace window for mid-stream VHF touchpad PnP restarts (e.g. sleep/resume).
const TOUCHPAD_RECOVERY_GRACE: Duration = Duration::from_secs(3);
/// Retry interval during mid-stream VHF touchpad recovery so SetupAPI is not hammered per frame.
const TOUCHPAD_RECOVERY_RETRY: Duration = Duration::from_millis(250);
/// Matches `rubylight-vgamepad` `MAX_TOTAL_DELTA` (`32_767 * 4`) so coalesced relative deltas
/// never alter driver clamping behavior.
const MAX_COALESCED_MOUSE_DELTA: i32 = 32_767 * 4;

struct ProbeCache {
    checked_at: Option<Instant>,
    features: u32,
}

static PROBE_CACHE: Mutex<ProbeCache> = Mutex::new(ProbeCache {
    checked_at: None,
    features: 0,
});
static CACHED_FEATURES: AtomicU32 = AtomicU32::new(0);

/// Sends one `METHOD_BUFFERED` IOCTL to a `rubylight-vgamepad` device handle.
fn ioctl(
    handle: HANDLE,
    code: u32,
    input: &[u8],
    out_len: usize,
) -> windows::core::Result<Vec<u8>> {
    let mut out = vec![0u8; out_len];
    let mut returned = 0u32;
    // SAFETY: `handle` is an open VHF control handle; `input` and `out` are valid buffers
    // for their lengths and `returned` is a valid stack out-parameter.
    unsafe {
        DeviceIoControl(
            handle,
            code,
            (!input.is_empty()).then_some(input.as_ptr().cast()),
            input.len() as u32,
            (!out.is_empty()).then_some(out.as_mut_ptr().cast()),
            out.len() as u32,
            Some(&mut returned),
            None,
        )?;
    }
    out.truncate(returned as usize);
    Ok(out)
}

/// Queries `available_features` from the installed VHF driver, returning `0` when
/// the driver is absent, incompatible, or predates the VHF HID input endpoints.
pub fn available_features_cached() -> u32 {
    if cfg!(test) {
        return 0;
    }
    let fast = CACHED_FEATURES.load(Ordering::Acquire);
    if fast != 0 {
        return fast;
    }
    let mut cache = PROBE_CACHE.lock().unwrap();
    if let Some(at) = cache.checked_at
        && at.elapsed() < RETRY
    {
        return cache.features;
    }
    let features = probe_driver_features();
    cache.checked_at = Some(Instant::now());
    cache.features = features;
    CACHED_FEATURES.store(features, Ordering::Release);
    features
}

fn invalidate_probe_cache() {
    CACHED_FEATURES.store(0, Ordering::Release);
    if let Ok(mut cache) = PROBE_CACHE.lock() {
        cache.checked_at = None;
        cache.features = 0;
    }
}

fn probe_driver_features() -> u32 {
    let Ok(handle) = open_interface(VHF_INTERFACE) else {
        return 0;
    };
    let req = QueryInfoRequest::new().to_bytes();
    let res = ioctl(handle, IOCTL_QUERY_INFO, &req, QueryInfoResponse::WIRE_SIZE);
    // SAFETY: `handle` was opened above and is no longer used after close.
    let _ = unsafe { CloseHandle(handle) };
    let Ok(bytes) = res else {
        return 0;
    };
    let Some(info) = QueryInfoResponse::from_bytes(&bytes) else {
        return 0;
    };
    if info.header.version != PROTOCOL_VERSION {
        return 0;
    }
    info.available_features
}

pub fn touchpad_available() -> bool {
    available_features_cached() & feature_mask::VIRTUAL_TOUCHPAD != 0
}

struct OwnedHandle(HANDLE);
// SAFETY: Win32 file handles are process-wide kernel handles safe to send/use under a Mutex.
unsafe impl Send for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is exclusively owned by `OwnedHandle` and closed once on drop.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn open_verified_handle(required_feature: u32) -> Result<OwnedHandle, Availability> {
    let handle = match open_interface(VHF_INTERFACE) {
        Ok(h) => OwnedHandle(h),
        Err(_) => return Err(Availability::NoDriver),
    };
    let req = QueryInfoRequest::new().to_bytes();
    let Ok(bytes) = ioctl(
        handle.0,
        IOCTL_QUERY_INFO,
        &req,
        QueryInfoResponse::WIRE_SIZE,
    ) else {
        return Err(Availability::Failed("VHF driver query failed".into()));
    };
    let Some(info) = QueryInfoResponse::from_bytes(&bytes) else {
        return Err(Availability::Failed(
            "VHF driver returned malformed query info".into(),
        ));
    };
    if info.header.version != PROTOCOL_VERSION {
        return Err(Availability::NoDriver);
    }
    if info.available_features & required_feature == 0 {
        return Err(Availability::NoDriver);
    }
    Ok(handle)
}

fn is_handle_lost(err: &windows::core::Error) -> bool {
    err.code() == E_HANDLE
        || err.code() == ERROR_DEVICE_REMOVED.to_hresult()
        || err.code() == ERROR_DRIVER_PROCESS_TERMINATED.to_hresult()
        || err.code() == ERROR_DEVICE_NOT_CONNECTED.to_hresult()
        || err.code() == ERROR_NOT_READY.to_hresult()
}

/// Parent `Root\RubylightVirtualGamepad` pre-flight verdict before opening a VHF HID child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParentCheck {
    Proceed,
    RestartRequired,
    RecoverableFailure(u32),
    Unavailable,
}

fn classify_parent_devnode(state: DevnodeState) -> ParentCheck {
    match state {
        DevnodeState::Started | DevnodeState::Unknown => ParentCheck::Proceed,
        DevnodeState::RestartRequired => ParentCheck::RestartRequired,
        DevnodeState::Failed(code) => ParentCheck::RecoverableFailure(code),
        DevnodeState::Missing | DevnodeState::Disabled(_) | DevnodeState::OtherProblem(_) => {
            ParentCheck::Unavailable
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VhidChildKind {
    Keyboard,
    Mouse,
}

impl VhidChildKind {
    const fn interface_guid(self) -> GUID {
        match self {
            Self::Keyboard => GUID_DEVINTERFACE_KEYBOARD,
            Self::Mouse => GUID_DEVINTERFACE_MOUSE,
        }
    }

    const fn product_id(self) -> u16 {
        match self {
            Self::Keyboard => KEYBOARD_PRODUCT_ID,
            Self::Mouse => MOUSE_PRODUCT_ID,
        }
    }

    const fn raw_input_type(self) -> RID_DEVICE_INFO_TYPE {
        match self {
            Self::Keyboard => RIM_TYPEKEYBOARD,
            Self::Mouse => RIM_TYPEMOUSE,
        }
    }

    const fn close_ioctl(self) -> u32 {
        match self {
            Self::Keyboard => IOCTL_VHID_CLOSE_KEYBOARD,
            Self::Mouse => IOCTL_VHID_CLOSE_MOUSE,
        }
    }

    const fn thread_name(self) -> &'static str {
        match self {
            Self::Keyboard => "vhf-kbd-ready",
            Self::Mouse => "vhf-mouse-ready",
        }
    }
}

/// Instantaneous probe of whether Windows PnP and `win32k` Raw Input started a VHF HID child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChildProbe {
    Ready,
    Pending,
    Failed {
        restart_required: bool,
        problem: u32,
    },
}

/// Final result of bounded off-thread child readiness verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadinessOutcome {
    Ready,
    Cancelled,
    Failed {
        restart_required: bool,
        problem: u32,
    },
    TimedOut,
}

fn path_matches_vid_pid(path: &str, vendor_id: u16, product_id: u16) -> bool {
    let needle = format!("VID_{vendor_id:04X}&PID_{product_id:04X}");
    path.to_ascii_uppercase().contains(&needle)
}

fn evaluate_child_probe(
    parent: DevnodeState,
    interface_started: bool,
    raw_input: Option<bool>,
    child_problem: Option<(bool, u32)>,
) -> ChildProbe {
    match classify_parent_devnode(parent) {
        ParentCheck::RestartRequired => {
            return ChildProbe::Failed {
                restart_required: true,
                problem: CM_PROB_NEED_RESTART.0,
            };
        }
        ParentCheck::RecoverableFailure(code) => {
            return ChildProbe::Failed {
                restart_required: false,
                problem: code,
            };
        }
        ParentCheck::Unavailable => {
            return ChildProbe::Failed {
                restart_required: false,
                problem: 0,
            };
        }
        ParentCheck::Proceed => {}
    }
    if let Some((restart_required, problem)) = child_problem {
        return ChildProbe::Failed {
            restart_required,
            problem,
        };
    }
    if interface_started && raw_input.unwrap_or(true) {
        ChildProbe::Ready
    } else {
        ChildProbe::Pending
    }
}

fn wait_for_child_readiness(
    timeout: Duration,
    poll_interval: Duration,
    mut still_live: impl FnMut() -> bool,
    mut probe: impl FnMut() -> ChildProbe,
    mut sleep: impl FnMut(Duration),
) -> ReadinessOutcome {
    let mut elapsed = Duration::ZERO;
    loop {
        if !still_live() {
            return ReadinessOutcome::Cancelled;
        }
        match probe() {
            ChildProbe::Ready => return ReadinessOutcome::Ready,
            ChildProbe::Failed {
                restart_required,
                problem,
            } => {
                return ReadinessOutcome::Failed {
                    restart_required,
                    problem,
                };
            }
            ChildProbe::Pending => {}
        }
        if elapsed >= timeout {
            return ReadinessOutcome::TimedOut;
        }
        let step = poll_interval.min(timeout.saturating_sub(elapsed));
        if step.is_zero() {
            return ReadinessOutcome::TimedOut;
        }
        sleep(step);
        elapsed = elapsed.saturating_add(step);
    }
}

struct SetupDevInfoSet(HDEVINFO);

impl Drop for SetupDevInfoSet {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by `SetupDiGetClassDevsW` and is destroyed once here.
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

fn inspect_interface_devnode(
    guid: GUID,
    vendor_id: u16,
    product_id: u16,
) -> (bool, Option<(bool, u32)>) {
    // SAFETY: valid device interface GUID; read-only enumeration of present interfaces.
    let Ok(raw_set) = (unsafe {
        SetupDiGetClassDevsW(
            Some(&guid),
            PCWSTR::null(),
            None,
            DIGCF_DEVICEINTERFACE | DIGCF_PRESENT,
        )
    }) else {
        return (false, None);
    };
    let set = SetupDevInfoSet(raw_set);
    let mut problem_seen = None;
    for index in 0..512u32 {
        let mut interface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: correctly sized output struct and live device info set.
        match unsafe { SetupDiEnumDeviceInterfaces(set.0, None, &guid, index, &mut interface) } {
            Ok(()) => {}
            Err(err) if err.code() == ERROR_NO_MORE_ITEMS.to_hresult() => break,
            Err(_) => break,
        }
        let mut size = 0u32;
        // SAFETY: size query on a valid interface entry in `set`.
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(set.0, &interface, None, 0, Some(&mut size), None)
        };
        let path_offset = std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
        if (size as usize) <= path_offset || size > 65_536 {
            continue;
        }
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let detail = buf.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        let mut devinfo = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: `buf` is 8-byte aligned and at least `size` bytes; `detail` and `devinfo` are initialized with their required `cbSize`.
        let ok = unsafe {
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            SetupDiGetDeviceInterfaceDetailW(
                set.0,
                &interface,
                Some(detail),
                size,
                None,
                Some(&mut devinfo),
            )
            .is_ok()
        };
        if !ok {
            continue;
        }
        let max_units = (size as usize - path_offset) / 2;
        // SAFETY: `buf` is 8-byte aligned and `DevicePath` extends from `path_offset` to `size`.
        let units = unsafe {
            let path_ptr = buf.as_ptr().cast::<u8>().add(path_offset).cast::<u16>();
            std::slice::from_raw_parts(path_ptr, max_units)
        };
        let len = units.iter().position(|&c| c == 0).unwrap_or(units.len());
        let path = String::from_utf16_lossy(&units[..len]);
        if !path_matches_vid_pid(&path, vendor_id, product_id) {
            continue;
        }
        let flags = butterpollo_win_pnp::install_flags(set.0, &devinfo).unwrap_or(0);
        if flags & (DI_NEEDREBOOT | DI_NEEDRESTART).0 != 0 {
            problem_seen = Some((true, CM_PROB_NEED_RESTART.0));
            continue;
        }
        if let Ok((status, problem)) = butterpollo_win_pnp::devnode_status(devinfo.DevInst) {
            if status.contains(DN_HAS_PROBLEM) {
                let restart = problem == CM_PROB_NEED_RESTART;
                if restart || matches!(problem, CM_PROB_DISABLED | CM_PROB_DISABLED_SERVICE) {
                    problem_seen = Some((restart, problem.0));
                }
                continue;
            }
            if (interface.Flags & SPINT_ACTIVE) != 0 && status.contains(DN_STARTED) {
                return (true, None);
            }
        }
    }
    (false, problem_seen)
}

/// Checks present `HID` child devnodes for our VID/PID for immediate permanent problems
/// (reboot required or disabled) before `kbdhid.sys` / `mouhid.sys` publishes an interface.
fn inspect_hid_child_problem(vendor_id: u16, product_id: u16) -> Option<(bool, u32)> {
    // SAFETY: static `"HID"` enumerator literal; read-only enumeration of present HID devnodes.
    let Ok(raw_set) =
        (unsafe { SetupDiGetClassDevsW(None, w!("HID"), None, DIGCF_ALLCLASSES | DIGCF_PRESENT) })
    else {
        return None;
    };
    let set = SetupDevInfoSet(raw_set);
    for index in 0..512u32 {
        let mut devinfo = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: correctly sized output struct and live device info set.
        match unsafe { SetupDiEnumDeviceInfo(set.0, index, &mut devinfo) } {
            Ok(()) => {}
            Err(err) if err.code() == ERROR_NO_MORE_ITEMS.to_hresult() => break,
            Err(_) => break,
        }
        let Ok(ids) = butterpollo_win_pnp::registry_strings(set.0, &devinfo, SPDRP_HARDWAREID)
        else {
            continue;
        };
        if !ids
            .iter()
            .any(|id| path_matches_vid_pid(id, vendor_id, product_id))
        {
            continue;
        }
        let flags = butterpollo_win_pnp::install_flags(set.0, &devinfo).unwrap_or(0);
        if flags & (DI_NEEDREBOOT | DI_NEEDRESTART).0 != 0 {
            return Some((true, CM_PROB_NEED_RESTART.0));
        }
        if let Ok((status, problem)) = butterpollo_win_pnp::devnode_status(devinfo.DevInst)
            && status.contains(DN_HAS_PROBLEM)
            && matches!(
                problem,
                CM_PROB_NEED_RESTART | CM_PROB_DISABLED | CM_PROB_DISABLED_SERVICE
            )
        {
            return Some((problem == CM_PROB_NEED_RESTART, problem.0));
        }
    }
    None
}

/// Checks whether `win32k` Raw Input lists a live keyboard/mouse device matching `VID/PID`.
/// Returns `None` if `GetRawInputDeviceList` itself failed so callers fail open to PnP state.
fn raw_input_device_present(
    expected_type: RID_DEVICE_INFO_TYPE,
    vendor_id: u16,
    product_id: u16,
) -> Option<bool> {
    let entry_size = size_of::<RAWINPUTDEVICELIST>() as u32;
    let mut count = 0u32;
    // SAFETY: null pointer queries the live raw input device count into `count`.
    if unsafe { GetRawInputDeviceList(None, &mut count, entry_size) } == u32::MAX {
        return None;
    }
    if count == 0 {
        return Some(false);
    }
    let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize + 8];
    let mut capacity = list.len() as u32;
    // SAFETY: `list` holds `capacity` elements of size `entry_size`.
    let written =
        unsafe { GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut capacity, entry_size) };
    if written == u32::MAX {
        return None;
    }
    for device in &list[..(written as usize).min(list.len())] {
        if device.dwType != expected_type {
            continue;
        }
        let mut chars = 0u32;
        // SAFETY: null buffer queries the UTF-16 device name length in code units.
        let query = unsafe {
            GetRawInputDeviceInfoW(Some(device.hDevice), RIDI_DEVICENAME, None, &mut chars)
        };
        if query == u32::MAX || chars == 0 || chars > 4096 {
            continue;
        }
        let mut name_buf = vec![0u16; chars as usize + 1];
        // SAFETY: `name_buf` holds at least `chars` UTF-16 code units.
        let read = unsafe {
            GetRawInputDeviceInfoW(
                Some(device.hDevice),
                RIDI_DEVICENAME,
                Some(name_buf.as_mut_ptr().cast()),
                &mut chars,
            )
        };
        if read == u32::MAX {
            continue;
        }
        let name = String::from_utf16_lossy(&name_buf[..(read as usize).min(name_buf.len())]);
        if path_matches_vid_pid(name.trim_end_matches('\0'), vendor_id, product_id) {
            return Some(true);
        }
    }
    Some(false)
}

fn probe_vhid_child(kind: VhidChildKind) -> ChildProbe {
    let parent = recovery::inspect();
    if classify_parent_devnode(parent) != ParentCheck::Proceed {
        return evaluate_child_probe(parent, false, None, None);
    }
    let (interface_started, mut child_problem) =
        inspect_interface_devnode(kind.interface_guid(), VENDOR_ID, kind.product_id());
    if !interface_started && child_problem.is_none() {
        child_problem = inspect_hid_child_problem(VENDOR_ID, kind.product_id());
    }
    let raw_input = interface_started
        .then(|| raw_input_device_present(kind.raw_input_type(), VENDOR_ID, kind.product_id()))
        .flatten();
    evaluate_child_probe(parent, interface_started, raw_input, child_problem)
}

fn close_vhid_handle(handle: OwnedHandle, close_ioctl: u32) {
    let close = VhidSimpleRequest::new().to_bytes();
    let _ = ioctl(handle.0, close_ioctl, &close, 0);
    drop(handle);
}

fn maybe_recover_failed_parent(restart_required: bool) {
    if !restart_required && matches!(recovery::inspect(), DevnodeState::Failed(_)) {
        let _ = recovery::request();
    }
}

/// Closes any open keyboard, mouse, and Precision Touchpad handles to
/// `Rubylight Virtual Gamepad` without issuing IOCTLs (#310). Called when the
/// gamepad driver's UMDF host crashes or refuses its handle so no stale
/// sibling handles hold `Root\RubylightVirtualGamepad` open while Windows PnP
/// restarts the devnode.
pub(crate) fn drop_dead_handles() {
    let mut dropped = 0u8;
    if VHF_KEYBOARD.drop_dead_handle() {
        dropped += 1;
    }
    if VHF_MOUSE.drop_dead_handle() {
        dropped += 1;
    }
    if VHF_TOUCHPAD.drop_dead_handle() {
        dropped += 1;
    }
    invalidate_probe_cache();
    if dropped > 0 {
        tracing::info!(
            handles = dropped,
            "dropped stale VHF input handles before virtual gamepad driver recovery"
        );
    }
}

// ── Shared VHF Keyboard Slot ─────────────────────────────────────────────────

struct KeyboardInner {
    users: usize,
    handle: Option<OwnedHandle>,
    failed_at: Option<Instant>,
    verified: bool,
    generation: u64,
}

pub struct VhfKeyboardSlot {
    inner: Mutex<KeyboardInner>,
    ready: AtomicBool,
}

pub static VHF_KEYBOARD: VhfKeyboardSlot = VhfKeyboardSlot {
    inner: Mutex::new(KeyboardInner {
        users: 0,
        handle: None,
        failed_at: None,
        verified: false,
        generation: 0,
    }),
    ready: AtomicBool::new(false),
};

impl VhfKeyboardSlot {
    pub fn ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    fn is_generation_live(&self, generation: u64) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.generation == generation && inner.handle.is_some() && inner.users > 0
    }

    fn finish_readiness(&self, generation: u64, outcome: ReadinessOutcome, started: Instant) {
        match outcome {
            ReadinessOutcome::Ready => {
                let mut inner = self.inner.lock().unwrap();
                if inner.generation == generation && inner.handle.is_some() && inner.users > 0 {
                    inner.verified = true;
                    self.ready.store(true, Ordering::Release);
                    tracing::info!(
                        ms = started.elapsed().as_millis() as u64,
                        "first-party VHF virtual keyboard ready"
                    );
                }
            }
            ReadinessOutcome::Cancelled => {}
            ReadinessOutcome::Failed {
                restart_required,
                problem,
            } => {
                let handle = {
                    let mut inner = self.inner.lock().unwrap();
                    if inner.generation != generation {
                        return;
                    }
                    self.ready.store(false, Ordering::Release);
                    inner.verified = false;
                    inner.failed_at = Some(Instant::now());
                    inner.generation = inner.generation.wrapping_add(1);
                    inner.handle.take()
                };
                if let Some(handle) = handle {
                    close_vhid_handle(handle, VhidChildKind::Keyboard.close_ioctl());
                }
                invalidate_probe_cache();
                tracing::warn!(
                    restart_required,
                    problem,
                    ms = started.elapsed().as_millis() as u64,
                    "VHF virtual keyboard child did not start in Windows; falling back to SendInput"
                );
                maybe_recover_failed_parent(restart_required);
            }
            ReadinessOutcome::TimedOut => {
                let handle = {
                    let mut inner = self.inner.lock().unwrap();
                    if inner.generation != generation {
                        return;
                    }
                    self.ready.store(false, Ordering::Release);
                    inner.verified = false;
                    inner.failed_at = Some(Instant::now());
                    inner.generation = inner.generation.wrapping_add(1);
                    inner.handle.take()
                };
                if let Some(handle) = handle {
                    close_vhid_handle(handle, VhidChildKind::Keyboard.close_ioctl());
                }
                invalidate_probe_cache();
                tracing::warn!(
                    timeout_ms = CHILD_READY_TIMEOUT.as_millis() as u64,
                    "VHF virtual keyboard child did not attach to Windows input in time; falling back to SendInput"
                );
                maybe_recover_failed_parent(false);
            }
        }
    }

    pub fn acquire(&'static self) -> bool {
        if cfg!(test) {
            return false;
        }
        let mut inner = self.inner.lock().unwrap();
        if inner.handle.is_some() {
            inner.users += 1;
            self.ready.store(inner.verified, Ordering::Release);
            return true;
        }
        if inner.failed_at.is_some_and(|at| at.elapsed() < RETRY) {
            return false;
        }
        match classify_parent_devnode(recovery::inspect()) {
            ParentCheck::Proceed => {}
            ParentCheck::RestartRequired => {
                tracing::warn!(
                    "VHF virtual keyboard skipped because Root\\RubylightVirtualGamepad requires a Windows restart; using SendInput"
                );
                inner.failed_at = Some(Instant::now());
                self.ready.store(false, Ordering::Release);
                return false;
            }
            ParentCheck::RecoverableFailure(code) => {
                tracing::warn!(
                    code,
                    "VHF virtual keyboard skipped while Root\\RubylightVirtualGamepad recovers; using SendInput"
                );
                inner.failed_at = Some(Instant::now());
                self.ready.store(false, Ordering::Release);
                drop(inner);
                let _ = recovery::request();
                return false;
            }
            ParentCheck::Unavailable => {
                inner.failed_at = Some(Instant::now());
                self.ready.store(false, Ordering::Release);
                return false;
            }
        }
        match open_verified_handle(feature_mask::VIRTUAL_KEYBOARD) {
            Ok(handle) => {
                let open_req = VhidSimpleRequest::new().to_bytes();
                if let Err(err) = ioctl(handle.0, IOCTL_VHID_OPEN_KEYBOARD, &open_req, 0) {
                    if is_handle_lost(&err) {
                        invalidate_probe_cache();
                    }
                    tracing::warn!(%err, "VHF virtual keyboard open failed; falling back to SendInput");
                    inner.failed_at = Some(Instant::now());
                    self.ready.store(false, Ordering::Release);
                    return false;
                }
                inner.generation = inner.generation.wrapping_add(1);
                let generation = inner.generation;
                inner.users += 1;
                inner.handle = Some(handle);
                inner.failed_at = None;
                inner.verified = false;
                self.ready.store(false, Ordering::Release);
                drop(inner);
                let started = Instant::now();
                if let Err(error) = std::thread::Builder::new()
                    .name(VhidChildKind::Keyboard.thread_name().into())
                    .spawn(move || {
                        let outcome = wait_for_child_readiness(
                            CHILD_READY_TIMEOUT,
                            CHILD_READY_POLL,
                            || self.is_generation_live(generation),
                            || probe_vhid_child(VhidChildKind::Keyboard),
                            std::thread::sleep,
                        );
                        self.finish_readiness(generation, outcome, started);
                    })
                {
                    tracing::warn!(%error, "VHF virtual keyboard readiness verifier did not start; falling back to SendInput");
                    let handle = {
                        let mut inner = self.inner.lock().unwrap();
                        inner.users = inner.users.saturating_sub(1);
                        self.ready.store(false, Ordering::Release);
                        inner.verified = false;
                        inner.failed_at = Some(Instant::now());
                        inner.generation = inner.generation.wrapping_add(1);
                        inner.handle.take()
                    };
                    if let Some(handle) = handle {
                        close_vhid_handle(handle, VhidChildKind::Keyboard.close_ioctl());
                    }
                    return false;
                }
                true
            }
            Err(_) => {
                inner.failed_at = Some(Instant::now());
                self.ready.store(false, Ordering::Release);
                false
            }
        }
    }

    pub fn release(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.users = inner.users.saturating_sub(1);
        if inner.users > 0 {
            return;
        }
        self.ready.store(false, Ordering::Release);
        inner.verified = false;
        inner.generation = inner.generation.wrapping_add(1);
        if let Some(handle) = inner.handle.take() {
            let rel = VhidKeyboardSubmitRequest::release_all().to_bytes();
            let _ = ioctl(handle.0, IOCTL_VHID_SUBMIT_KEYBOARD, &rel, 0);
            close_vhid_handle(handle, VhidChildKind::Keyboard.close_ioctl());
            tracing::info!("first-party VHF virtual keyboard closed");
        }
    }

    pub fn submit_key(&self, key: HidKey, pressed: bool) -> bool {
        if !self.ready() {
            return false;
        }
        let req = match key {
            HidKey::Keyboard(usage) => VhidKeyboardSubmitRequest::key(usage, pressed),
            HidKey::Consumer(usage) => VhidKeyboardSubmitRequest::consumer(usage, pressed),
        };
        self.send_request(&req)
    }

    pub fn release_all(&self) -> bool {
        if !self.ready() {
            return false;
        }
        self.send_request(&VhidKeyboardSubmitRequest::release_all())
    }

    fn drop_dead_handle(&self) -> bool {
        let mut inner = self.inner.lock().unwrap();
        self.ready.store(false, Ordering::Release);
        inner.verified = false;
        inner.generation = inner.generation.wrapping_add(1);
        inner.failed_at = None;
        inner.handle.take().is_some()
    }

    fn send_request(&self, req: &VhidKeyboardSubmitRequest) -> bool {
        let lost = {
            let mut inner = self.inner.lock().unwrap();
            let Some(handle) = inner.handle.as_ref().filter(|_| inner.verified) else {
                self.ready.store(false, Ordering::Release);
                return false;
            };
            let bytes = req.to_bytes();
            match ioctl(handle.0, IOCTL_VHID_SUBMIT_KEYBOARD, &bytes, 0) {
                Ok(_) => return true,
                Err(err) => {
                    tracing::warn!(%err, "VHF virtual keyboard submit failed; falling back to SendInput");
                    inner.handle = None;
                    inner.verified = false;
                    inner.generation = inner.generation.wrapping_add(1);
                    inner.failed_at = Some(Instant::now());
                    self.ready.store(false, Ordering::Release);
                    is_handle_lost(&err)
                }
            }
        };
        if lost {
            invalidate_probe_cache();
            maybe_recover_failed_parent(false);
        }
        false
    }
}

// ── Shared VHF Mouse Slot ────────────────────────────────────────────────────

struct MouseInner {
    users: usize,
    handle: Option<OwnedHandle>,
    failed_at: Option<Instant>,
    verified: bool,
    generation: u64,
}

pub struct VhfMouseSlot {
    inner: Mutex<MouseInner>,
    ready: AtomicBool,
}

pub static VHF_MOUSE: VhfMouseSlot = VhfMouseSlot {
    inner: Mutex::new(MouseInner {
        users: 0,
        handle: None,
        failed_at: None,
        verified: false,
        generation: 0,
    }),
    ready: AtomicBool::new(false),
};

impl VhfMouseSlot {
    pub fn ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    fn is_generation_live(&self, generation: u64) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.generation == generation && inner.handle.is_some() && inner.users > 0
    }

    fn finish_readiness(&self, generation: u64, outcome: ReadinessOutcome, started: Instant) {
        match outcome {
            ReadinessOutcome::Ready => {
                let mut inner = self.inner.lock().unwrap();
                if inner.generation == generation && inner.handle.is_some() && inner.users > 0 {
                    inner.verified = true;
                    self.ready.store(true, Ordering::Release);
                    tracing::info!(
                        ms = started.elapsed().as_millis() as u64,
                        "first-party VHF virtual mouse ready"
                    );
                }
            }
            ReadinessOutcome::Cancelled => {}
            ReadinessOutcome::Failed {
                restart_required,
                problem,
            } => {
                let handle = {
                    let mut inner = self.inner.lock().unwrap();
                    if inner.generation != generation {
                        return;
                    }
                    self.ready.store(false, Ordering::Release);
                    inner.verified = false;
                    inner.failed_at = Some(Instant::now());
                    inner.generation = inner.generation.wrapping_add(1);
                    inner.handle.take()
                };
                if let Some(handle) = handle {
                    close_vhid_handle(handle, VhidChildKind::Mouse.close_ioctl());
                }
                invalidate_probe_cache();
                tracing::warn!(
                    restart_required,
                    problem,
                    ms = started.elapsed().as_millis() as u64,
                    "VHF virtual mouse child did not start in Windows; falling back to SendInput"
                );
                maybe_recover_failed_parent(restart_required);
            }
            ReadinessOutcome::TimedOut => {
                let handle = {
                    let mut inner = self.inner.lock().unwrap();
                    if inner.generation != generation {
                        return;
                    }
                    self.ready.store(false, Ordering::Release);
                    inner.verified = false;
                    inner.failed_at = Some(Instant::now());
                    inner.generation = inner.generation.wrapping_add(1);
                    inner.handle.take()
                };
                if let Some(handle) = handle {
                    close_vhid_handle(handle, VhidChildKind::Mouse.close_ioctl());
                }
                invalidate_probe_cache();
                tracing::warn!(
                    timeout_ms = CHILD_READY_TIMEOUT.as_millis() as u64,
                    "VHF virtual mouse child did not attach to Windows input in time; falling back to SendInput"
                );
                maybe_recover_failed_parent(false);
            }
        }
    }

    pub fn acquire(&'static self) -> Availability {
        if cfg!(test) {
            return Availability::NoDriver;
        }
        let mut inner = self.inner.lock().unwrap();
        if inner.handle.is_some() {
            inner.users += 1;
            self.ready.store(inner.verified, Ordering::Release);
            return if inner.verified {
                Availability::Ready
            } else {
                Availability::Plugging
            };
        }
        if inner.failed_at.is_some_and(|at| at.elapsed() < RETRY) {
            return Availability::NoDriver;
        }
        match classify_parent_devnode(recovery::inspect()) {
            ParentCheck::Proceed => {}
            ParentCheck::RestartRequired => {
                let msg = "VHF virtual mouse skipped because Root\\RubylightVirtualGamepad requires a Windows restart";
                tracing::warn!("{msg}");
                inner.failed_at = Some(Instant::now());
                self.ready.store(false, Ordering::Release);
                return Availability::Failed(msg.into());
            }
            ParentCheck::RecoverableFailure(code) => {
                let msg = format!(
                    "VHF virtual mouse skipped while Root\\RubylightVirtualGamepad recovers (Code {code})"
                );
                tracing::warn!("{msg}");
                inner.failed_at = Some(Instant::now());
                self.ready.store(false, Ordering::Release);
                drop(inner);
                let _ = recovery::request();
                return Availability::Failed(msg);
            }
            ParentCheck::Unavailable => {
                inner.failed_at = Some(Instant::now());
                self.ready.store(false, Ordering::Release);
                return Availability::NoDriver;
            }
        }
        match open_verified_handle(feature_mask::VIRTUAL_MOUSE) {
            Ok(handle) => {
                let open_req = VhidSimpleRequest::new().to_bytes();
                if let Err(err) = ioctl(handle.0, IOCTL_VHID_OPEN_MOUSE, &open_req, 0) {
                    if is_handle_lost(&err) {
                        invalidate_probe_cache();
                    }
                    let msg = format!("VHF virtual mouse open failed: {err}");
                    tracing::warn!("{msg}");
                    inner.failed_at = Some(Instant::now());
                    self.ready.store(false, Ordering::Release);
                    return Availability::Failed(msg);
                }
                inner.generation = inner.generation.wrapping_add(1);
                let generation = inner.generation;
                inner.users += 1;
                inner.handle = Some(handle);
                inner.failed_at = None;
                inner.verified = false;
                self.ready.store(false, Ordering::Release);
                drop(inner);
                let started = Instant::now();
                if let Err(error) = std::thread::Builder::new()
                    .name(VhidChildKind::Mouse.thread_name().into())
                    .spawn(move || {
                        let outcome = wait_for_child_readiness(
                            CHILD_READY_TIMEOUT,
                            CHILD_READY_POLL,
                            || self.is_generation_live(generation),
                            || probe_vhid_child(VhidChildKind::Mouse),
                            std::thread::sleep,
                        );
                        self.finish_readiness(generation, outcome, started);
                    })
                {
                    let msg =
                        format!("VHF virtual mouse readiness verifier did not start: {error}");
                    tracing::warn!("{msg}");
                    let handle = {
                        let mut inner = self.inner.lock().unwrap();
                        inner.users = inner.users.saturating_sub(1);
                        self.ready.store(false, Ordering::Release);
                        inner.verified = false;
                        inner.failed_at = Some(Instant::now());
                        inner.generation = inner.generation.wrapping_add(1);
                        inner.handle.take()
                    };
                    if let Some(handle) = handle {
                        close_vhid_handle(handle, VhidChildKind::Mouse.close_ioctl());
                    }
                    return Availability::Failed(msg);
                }
                Availability::Plugging
            }
            Err(avail) => {
                inner.failed_at = Some(Instant::now());
                self.ready.store(false, Ordering::Release);
                avail
            }
        }
    }

    pub fn release(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.users = inner.users.saturating_sub(1);
        if inner.users > 0 {
            return;
        }
        self.ready.store(false, Ordering::Release);
        inner.verified = false;
        inner.generation = inner.generation.wrapping_add(1);
        if let Some(handle) = inner.handle.take() {
            let rel = VhidMouseSubmitRequest::release_all().to_bytes();
            let _ = ioctl(handle.0, IOCTL_VHID_SUBMIT_MOUSE, &rel, 0);
            close_vhid_handle(handle, VhidChildKind::Mouse.close_ioctl());
            tracing::info!("first-party VHF virtual mouse closed");
        }
    }

    /// Coalesces compatible consecutive mouse operations into as few
    /// `IOCTL_VHID_SUBMIT_MOUSE` requests as possible and returns how many leading `Op`s
    /// succeeded before any failure.
    pub fn apply(&self, ops: &[Op]) -> usize {
        if ops.is_empty() {
            return 0;
        }
        if !self.ready() {
            return 0;
        }
        let (applied, lost) = {
            let mut inner = self.inner.lock().unwrap();
            let Some(handle) = inner.handle.as_ref().filter(|_| inner.verified) else {
                self.ready.store(false, Ordering::Release);
                return 0;
            };
            let mut applied = 0usize;
            let mut lost = false;
            while let Some((req, count)) = next_mouse_request(&ops[applied..]) {
                let bytes = req.to_bytes();
                if let Err(err) = ioctl(handle.0, IOCTL_VHID_SUBMIT_MOUSE, &bytes, 0) {
                    lost = is_handle_lost(&err);
                    tracing::warn!(%err, applied, "VHF virtual mouse submit failed; falling back");
                    inner.handle = None;
                    inner.verified = false;
                    inner.generation = inner.generation.wrapping_add(1);
                    inner.failed_at = Some(Instant::now());
                    self.ready.store(false, Ordering::Release);
                    break;
                }
                applied += count;
            }
            (applied, lost)
        };
        if lost {
            invalidate_probe_cache();
            maybe_recover_failed_parent(false);
        }
        applied
    }

    pub fn wake_cursor(&self) -> bool {
        if !self.ready() {
            return false;
        }
        let lost = {
            let mut inner = self.inner.lock().unwrap();
            let Some(handle) = inner.handle.as_ref().filter(|_| inner.verified) else {
                self.ready.store(false, Ordering::Release);
                return false;
            };
            let bytes = VhidMouseSubmitRequest::wake_cursor().to_bytes();
            match ioctl(handle.0, IOCTL_VHID_SUBMIT_MOUSE, &bytes, 0) {
                Ok(_) => return true,
                Err(err) => {
                    inner.handle = None;
                    inner.verified = false;
                    inner.generation = inner.generation.wrapping_add(1);
                    inner.failed_at = Some(Instant::now());
                    self.ready.store(false, Ordering::Release);
                    is_handle_lost(&err)
                }
            }
        };
        if lost {
            invalidate_probe_cache();
            maybe_recover_failed_parent(false);
        }
        false
    }

    fn drop_dead_handle(&self) -> bool {
        let mut inner = self.inner.lock().unwrap();
        self.ready.store(false, Ordering::Release);
        inner.verified = false;
        inner.generation = inner.generation.wrapping_add(1);
        inner.failed_at = None;
        inner.handle.take().is_some()
    }
}

// ── Shared VHF Precision Touchpad Slot ───────────────────────────────────────

struct TouchpadInner {
    users: usize,
    handle: Option<OwnedHandle>,
    epoch: Option<Instant>,
    failed_at: Option<Instant>,
    lost_at: Option<Instant>,
    confirmed_active: bool,
}

pub struct VhfTouchpadSlot {
    inner: Mutex<TouchpadInner>,
    ready: AtomicBool,
}

pub static VHF_TOUCHPAD: VhfTouchpadSlot = VhfTouchpadSlot {
    inner: Mutex::new(TouchpadInner {
        users: 0,
        handle: None,
        epoch: None,
        failed_at: None,
        lost_at: None,
        confirmed_active: false,
    }),
    ready: AtomicBool::new(false),
};

fn within_coalesce_limit(delta: i32) -> bool {
    delta.unsigned_abs() <= MAX_COALESCED_MOUSE_DELTA as u32
}

/// Packs a leading prefix of `ops` into one `VhidMouseSubmitRequest` while respecting the
/// driver's fixed flag evaluation order (`BUTTON` -> `ABSOLUTE`/`RELATIVE` -> `WHEEL` -> `PAN`)
/// and shared `(x, y)` field constraint between `ABSOLUTE` and `RELATIVE`.
fn next_mouse_request(ops: &[Op]) -> Option<(VhidMouseSubmitRequest, usize)> {
    if ops.is_empty() {
        return None;
    }
    let mut req = VhidMouseSubmitRequest {
        header: RequestHeader::new(VhidMouseSubmitRequest::WIRE_SIZE as u32),
        ..Default::default()
    };
    let mut stage = 0u8;
    let mut used = 0usize;
    for op in ops {
        match *op {
            Op::Button(bit, down) => {
                if req.flags != 0 {
                    break;
                }
                req.flags |= vhid_mouse_flags::BUTTON;
                req.button_bit = bit;
                req.button_down = u8::from(down);
                stage = 1;
            }
            Op::Absolute(x, y) => {
                if stage > 1 || (req.flags & vhid_mouse_flags::ABSOLUTE) != 0 {
                    break;
                }
                req.flags |= vhid_mouse_flags::ABSOLUTE;
                req.x = i32::from(x);
                req.y = i32::from(y);
                stage = 2;
            }
            Op::Motion(dx, dy) => {
                if stage > 2 || (req.flags & vhid_mouse_flags::ABSOLUTE) != 0 {
                    break;
                }
                if (req.flags & vhid_mouse_flags::RELATIVE) == 0 {
                    req.flags |= vhid_mouse_flags::RELATIVE;
                    req.x = dx;
                    req.y = dy;
                } else {
                    if !within_coalesce_limit(req.x)
                        || !within_coalesce_limit(req.y)
                        || !within_coalesce_limit(dx)
                        || !within_coalesce_limit(dy)
                    {
                        break;
                    }
                    let (Some(nx), Some(ny)) = (req.x.checked_add(dx), req.y.checked_add(dy))
                    else {
                        break;
                    };
                    if !within_coalesce_limit(nx) || !within_coalesce_limit(ny) {
                        break;
                    }
                    req.x = nx;
                    req.y = ny;
                }
                stage = 2;
            }
            Op::Scroll(amount, false) => {
                if stage > 3 {
                    break;
                }
                if (req.flags & vhid_mouse_flags::WHEEL) == 0 {
                    req.flags |= vhid_mouse_flags::WHEEL;
                    req.wheel = amount;
                } else {
                    let Some(nw) = req.wheel.checked_add(amount) else {
                        break;
                    };
                    req.wheel = nw;
                }
                stage = 3;
            }
            Op::Scroll(amount, true) => {
                if (req.flags & vhid_mouse_flags::PAN) == 0 {
                    req.flags |= vhid_mouse_flags::PAN;
                    req.pan = amount;
                } else {
                    let Some(np) = req.pan.checked_add(amount) else {
                        break;
                    };
                    req.pan = np;
                }
                stage = 4;
            }
        }
        used += 1;
    }
    Some((req, used))
}

fn should_skip_touchpad_open_retry(
    failed_at: Option<Instant>,
    lost_at: &mut Option<Instant>,
    now: Instant,
) -> bool {
    let cooldown = match *lost_at {
        Some(lost) if now.saturating_duration_since(lost) < TOUCHPAD_RECOVERY_GRACE => {
            TOUCHPAD_RECOVERY_RETRY
        }
        _ => {
            *lost_at = None;
            RETRY
        }
    };
    failed_at.is_some_and(|at| now.saturating_duration_since(at) < cooldown)
}

fn norm_f32_to_u16(v: f32) -> u16 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 65535.0).round() as u16
}

impl VhfTouchpadSlot {
    pub fn acquire(&self) {
        self.inner.lock().unwrap().users += 1;
    }

    pub fn release(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.users = inner.users.saturating_sub(1);
        if inner.users > 0 {
            return;
        }
        self.ready.store(false, Ordering::Release);
        if let Some(handle) = inner.handle.take() {
            let rel = VhidTouchpadSubmitRequest::release_all(0).to_bytes();
            let _ = ioctl(handle.0, IOCTL_VHID_SUBMIT_TOUCHPAD, &rel, 0);
            let close = VhidSimpleRequest::new().to_bytes();
            let _ = ioctl(handle.0, IOCTL_VHID_CLOSE_TOUCHPAD, &close, 0);
            drop(handle);
            tracing::info!("first-party VHF Precision Touchpad closed");
        }
        inner.epoch = None;
        inner.failed_at = None;
        inner.lost_at = None;
        inner.confirmed_active = false;
    }

    /// Opens the VHF Precision Touchpad lazily on first packet with the device's physical dimensions.
    pub fn open(&self, width_mm: u16, height_mm: u16) -> Availability {
        if cfg!(test) {
            return Availability::NoDriver;
        }
        let mut inner = self.inner.lock().unwrap();
        if inner.handle.is_some() {
            return Availability::Ready;
        }
        let now = Instant::now();
        if should_skip_touchpad_open_retry(inner.failed_at, &mut inner.lost_at, now) {
            return Availability::NoDriver;
        }
        match classify_parent_devnode(recovery::inspect()) {
            ParentCheck::Proceed => {}
            ParentCheck::RestartRequired => {
                tracing::warn!(
                    "VHF Precision Touchpad skipped because Root\\RubylightVirtualGamepad requires a Windows restart"
                );
                inner.failed_at = Some(now);
                self.ready.store(false, Ordering::Release);
                return Availability::NoDriver;
            }
            ParentCheck::RecoverableFailure(code) => {
                tracing::warn!(
                    code,
                    "VHF Precision Touchpad skipped while Root\\RubylightVirtualGamepad recovers"
                );
                inner.failed_at = Some(now);
                self.ready.store(false, Ordering::Release);
                drop(inner);
                let _ = recovery::request();
                return Availability::NoDriver;
            }
            ParentCheck::Unavailable => {
                inner.failed_at = Some(now);
                self.ready.store(false, Ordering::Release);
                return Availability::NoDriver;
            }
        }
        match open_verified_handle(feature_mask::VIRTUAL_TOUCHPAD) {
            Ok(handle) => {
                let req = VhidOpenTouchpadRequest::new(width_mm, height_mm).to_bytes();
                if let Err(err) = ioctl(handle.0, IOCTL_VHID_OPEN_TOUCHPAD, &req, 0) {
                    if is_handle_lost(&err) {
                        invalidate_probe_cache();
                    }
                    let msg = format!("VHF Precision Touchpad open failed: {err}");
                    tracing::warn!("{msg}");
                    inner.failed_at = Some(now);
                    self.ready.store(false, Ordering::Release);
                    return Availability::Failed(msg);
                }
                tracing::info!(
                    width_mm,
                    height_mm,
                    "first-party VHF Precision Touchpad ready"
                );
                inner.handle = Some(handle);
                inner.epoch = Some(now);
                inner.failed_at = None;
                inner.lost_at = None;
                inner.confirmed_active = false;
                self.ready.store(true, Ordering::Release);
                Availability::Ready
            }
            Err(avail) => {
                inner.failed_at = Some(now);
                self.ready.store(false, Ordering::Release);
                avail
            }
        }
    }

    /// Submits touchpad contacts and returns `Some((active, early_contacts))`, or `None` if not open.
    pub fn apply(&self, contacts: &[Contact], buttons: u8, now: Instant) -> Option<(bool, u64)> {
        if !self.ready.load(Ordering::Acquire) {
            return None;
        }
        let mut inner = self.inner.lock().unwrap();
        let raw_handle = inner.handle.as_ref()?.0;
        let epoch = *inner.epoch.get_or_insert(now);
        let scan_time = ((now.saturating_duration_since(epoch).as_micros() / 100) % 65536) as u16;
        let mut req = VhidTouchpadSubmitRequest {
            header: rubylight_vgamepad_proto::protocol::RequestHeader::new(
                VhidTouchpadSubmitRequest::WIRE_SIZE as u32,
            ),
            buttons,
            contact_count: contacts.len().min(MAX_CONTACTS) as u8,
            flags: 0,
            scan_time,
            reserved: 0,
            contacts: [VhidTouchpadContact::default(); MAX_CONTACTS],
        };
        for (dst, src) in req
            .contacts
            .iter_mut()
            .zip(contacts.iter().take(MAX_CONTACTS))
        {
            *dst = VhidTouchpadContact {
                id: src.id,
                event: src.event,
                reserved: [0; 3],
                x: norm_f32_to_u16(src.x),
                y: norm_f32_to_u16(src.y),
            };
        }
        let submit_bytes = req.to_bytes();
        if let Err(err) = ioctl(raw_handle, IOCTL_VHID_SUBMIT_TOUCHPAD, &submit_bytes, 0) {
            let lost = is_handle_lost(&err);
            tracing::warn!(%err, lost, "VHF Precision Touchpad submit failed");
            inner.handle = None;
            inner.confirmed_active = false;
            // On sleep/resume (`ERROR_DEVICE_REMOVED` / lost handle), allow bounded short-interval
            // retries so `touchpad_packet()` recreates VHF instead of permanently falling back to usbip-win2.
            if lost {
                inner.failed_at = None;
                inner.lost_at.get_or_insert(now);
            } else {
                inner.failed_at = Some(now);
                inner.lost_at = None;
            }
            self.ready.store(false, Ordering::Release);
            drop(inner);
            if lost {
                invalidate_probe_cache();
                maybe_recover_failed_parent(false);
            }
            return None;
        }
        if inner.confirmed_active {
            return Some((true, 0));
        }
        let q = VhidSimpleRequest::new().to_bytes();
        let status = ioctl(
            raw_handle,
            IOCTL_VHID_QUERY_TOUCHPAD,
            &q,
            VhidTouchpadStatusResponse::WIRE_SIZE,
        )
        .ok()
        .and_then(|bytes| VhidTouchpadStatusResponse::from_bytes(&bytes));
        match status {
            Some(s) => {
                if s.active != 0 {
                    inner.confirmed_active = true;
                }
                Some((s.active != 0, u64::from(s.early_contacts)))
            }
            None => Some((true, 0)),
        }
    }

    pub fn release_all(&self, now: Instant) {
        if !self.ready.load(Ordering::Acquire) {
            return;
        }
        let inner = self.inner.lock().unwrap();
        let Some(handle) = inner.handle.as_ref() else {
            return;
        };
        let scan_time = inner.epoch.map_or(0, |e| {
            ((now.saturating_duration_since(e).as_micros() / 100) % 65536) as u16
        });
        let bytes = VhidTouchpadSubmitRequest::release_all(scan_time).to_bytes();
        let _ = ioctl(handle.0, IOCTL_VHID_SUBMIT_TOUCHPAD, &bytes, 0);
    }

    fn drop_dead_handle(&self) -> bool {
        let mut inner = self.inner.lock().unwrap();
        self.ready.store(false, Ordering::Release);
        inner.confirmed_active = false;
        inner.failed_at = None;
        inner.lost_at = Some(Instant::now());
        inner.handle.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vhf_mouse_and_touchpad_descriptors_match_usbip_byte_for_byte() {
        assert_eq!(
            rubylight_vgamepad_proto::profiles::vhid_input::MOUSE_REPORT_DESCRIPTOR,
            butterpollo_input_policy::virtual_hid::MOUSE_REPORT_DESCRIPTOR,
            "VHF mouse descriptor must match USB/IP mouse descriptor byte-for-byte"
        );
        for (w, h) in [(0, 0), (105, 70), (130, 85), (4000, 4000)] {
            assert_eq!(
                rubylight_vgamepad_proto::profiles::vhid_input::ptp_report_descriptor(w, h)
                    .as_slice(),
                butterpollo_input_policy::virtual_hid::touchpad_report_descriptor(w, h).as_slice(),
                "VHF Precision Touchpad descriptor ({w}x{h}) must match USB/IP descriptor byte-for-byte"
            );
        }
        assert_eq!(
            rubylight_vgamepad_proto::profiles::vhid_input::PTP_CERTIFICATION_BLOB,
            butterpollo_input_policy::virtual_hid::PTP_CERTIFICATION_BLOB
        );
    }

    #[test]
    fn norm_f32_scaling_clamps_non_finite_and_bounds() {
        assert_eq!(norm_f32_to_u16(0.0), 0);
        assert_eq!(norm_f32_to_u16(1.0), 65535);
        assert_eq!(norm_f32_to_u16(-5.0), 0);
        assert_eq!(norm_f32_to_u16(2.5), 65535);
        assert_eq!(norm_f32_to_u16(f32::NAN), 0);
        assert_eq!(norm_f32_to_u16(f32::INFINITY), 0);
    }

    #[test]
    fn handle_lost_detects_e_handle_and_error_device_removed() {
        let e_handle = windows::core::Error::from_hresult(E_HANDLE);
        let removed = windows::core::Error::from_hresult(ERROR_DEVICE_REMOVED.to_hresult());
        let terminated =
            windows::core::Error::from_hresult(ERROR_DRIVER_PROCESS_TERMINATED.to_hresult());
        let not_connected =
            windows::core::Error::from_hresult(ERROR_DEVICE_NOT_CONNECTED.to_hresult());
        let not_ready = windows::core::Error::from_hresult(ERROR_NOT_READY.to_hresult());
        let other = windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL);
        assert!(is_handle_lost(&e_handle));
        assert!(is_handle_lost(&removed));
        assert!(is_handle_lost(&terminated));
        assert!(is_handle_lost(&not_connected));
        assert!(is_handle_lost(&not_ready));
        assert!(!is_handle_lost(&other));
    }

    #[test]
    fn parent_devnode_classification_blocks_restart_required_and_failed_parents() {
        assert_eq!(
            classify_parent_devnode(DevnodeState::Started),
            ParentCheck::Proceed
        );
        assert_eq!(
            classify_parent_devnode(DevnodeState::Unknown),
            ParentCheck::Proceed
        );
        assert_eq!(
            classify_parent_devnode(DevnodeState::RestartRequired),
            ParentCheck::RestartRequired
        );
        assert_eq!(
            classify_parent_devnode(DevnodeState::Failed(43)),
            ParentCheck::RecoverableFailure(43)
        );
        assert_eq!(
            classify_parent_devnode(DevnodeState::Disabled(22)),
            ParentCheck::Unavailable
        );
        assert_eq!(
            classify_parent_devnode(DevnodeState::Missing),
            ParentCheck::Unavailable
        );
        assert_eq!(
            classify_parent_devnode(DevnodeState::OtherProblem(31)),
            ParentCheck::Unavailable
        );
    }

    #[test]
    fn path_matches_vid_pid_handles_keyboard_and_mouse_interface_paths() {
        assert!(path_matches_vid_pid(
            r"\\?\HID#VID_1209&PID_52B3&Col01#1&2d595ca7&0&0000#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}",
            VENDOR_ID,
            KEYBOARD_PRODUCT_ID,
        ));
        assert!(path_matches_vid_pid(
            r"\??\hid#vid_1209&pid_52b1&col01#1&1#{378de44c-56ef-11d1-bc8c-00a0c91405dd}",
            VENDOR_ID,
            MOUSE_PRODUCT_ID,
        ));
        assert!(!path_matches_vid_pid(
            r"\\?\HID#VID_1209&PID_52B1&Col01#1&1#{378de44c-56ef-11d1-bc8c-00a0c91405dd}",
            VENDOR_ID,
            KEYBOARD_PRODUCT_ID,
        ));
        assert!(!path_matches_vid_pid(
            r"\\?\HID#VID_046D&PID_C52B&MI_00#7&1#{884b96c3-56ef-11d1-bc8c-00a0c91405dd}",
            VENDOR_ID,
            KEYBOARD_PRODUCT_ID,
        ));
    }

    #[test]
    fn child_probe_requires_started_interface_and_raw_input_attachment() {
        // Ready only once both the PnP keyboard interface is started AND win32k Raw Input sees it.
        assert_eq!(
            evaluate_child_probe(DevnodeState::Started, true, Some(true), None),
            ChildProbe::Ready
        );
        // Interface published, but win32k Raw Input has not opened it yet -> stay Pending.
        assert_eq!(
            evaluate_child_probe(DevnodeState::Started, true, Some(false), None),
            ChildProbe::Pending
        );
        // If GetRawInputDeviceList itself is unavailable (`None`), fail open to started PnP interface.
        assert_eq!(
            evaluate_child_probe(DevnodeState::Started, true, None, None),
            ChildProbe::Ready
        );
        // Interface not started yet -> Pending (early keys continue on SendInput).
        assert_eq!(
            evaluate_child_probe(DevnodeState::Started, false, None, None),
            ChildProbe::Pending
        );
        // Post-update pending reboot on parent or child -> immediate Failed(restart_required=true).
        assert_eq!(
            evaluate_child_probe(DevnodeState::RestartRequired, true, Some(true), None),
            ChildProbe::Failed {
                restart_required: true,
                problem: CM_PROB_NEED_RESTART.0,
            }
        );
        assert_eq!(
            evaluate_child_probe(
                DevnodeState::Started,
                false,
                None,
                Some((true, CM_PROB_NEED_RESTART.0))
            ),
            ChildProbe::Failed {
                restart_required: true,
                problem: CM_PROB_NEED_RESTART.0,
            }
        );
        assert_eq!(
            evaluate_child_probe(DevnodeState::Failed(43), false, None, None),
            ChildProbe::Failed {
                restart_required: false,
                problem: 43,
            }
        );
    }

    #[test]
    fn child_readiness_wait_retires_unstarted_child_and_falls_back_after_update() {
        // Post-update silent-swallow scenario: IOCTL_VHID_OPEN_KEYBOARD succeeded, but kbdhid.sys
        // never attaches in Windows -> times out cleanly instead of latching `ready = true`.
        let mut sleeps = Vec::new();
        let outcome = wait_for_child_readiness(
            Duration::from_millis(150),
            Duration::from_millis(50),
            || true,
            || ChildProbe::Pending,
            |d| sleeps.push(d),
        );
        assert_eq!(outcome, ReadinessOutcome::TimedOut);
        assert_eq!(sleeps.len(), 3);

        // Pending reboot on child devnode fails on first poll without waiting for timeout.
        let mut restart_sleeps = 0usize;
        let outcome = wait_for_child_readiness(
            Duration::from_secs(3),
            Duration::from_millis(50),
            || true,
            || ChildProbe::Failed {
                restart_required: true,
                problem: CM_PROB_NEED_RESTART.0,
            },
            |_| restart_sleeps += 1,
        );
        assert_eq!(
            outcome,
            ReadinessOutcome::Failed {
                restart_required: true,
                problem: CM_PROB_NEED_RESTART.0,
            }
        );
        assert_eq!(restart_sleeps, 0);

        // Healthy bring-up: child becomes Ready on poll 3 (~100 ms).
        let mut polls = 0usize;
        let outcome = wait_for_child_readiness(
            Duration::from_secs(3),
            Duration::from_millis(50),
            || true,
            || {
                polls += 1;
                if polls < 3 {
                    ChildProbe::Pending
                } else {
                    ChildProbe::Ready
                }
            },
            |_| {},
        );
        assert_eq!(outcome, ReadinessOutcome::Ready);
        assert_eq!(polls, 3);

        // Stream ends during bring-up -> Cancelled immediately.
        let mut live_checks = 0usize;
        let outcome = wait_for_child_readiness(
            Duration::from_secs(3),
            Duration::from_millis(50),
            || {
                live_checks += 1;
                live_checks < 2
            },
            || ChildProbe::Pending,
            |_| {},
        );
        assert_eq!(outcome, ReadinessOutcome::Cancelled);
    }

    #[test]
    fn keyboard_slot_readiness_transitions_and_stale_generation_guards() {
        let slot = VhfKeyboardSlot {
            inner: Mutex::new(KeyboardInner {
                users: 1,
                handle: None,
                failed_at: None,
                verified: false,
                generation: 1,
            }),
            ready: AtomicBool::new(false),
        };
        let started = Instant::now();

        // Timeout on active generation keeps `ready == false`, sets `failed_at`, and bumps generation.
        slot.finish_readiness(1, ReadinessOutcome::TimedOut, started);
        assert!(!slot.ready());
        {
            let inner = slot.inner.lock().unwrap();
            assert!(!inner.verified);
            assert!(inner.failed_at.is_some());
            assert_eq!(inner.generation, 2);
        }

        // A stale readiness callback from generation 1 cannot flip `ready` or overwrite state.
        slot.finish_readiness(1, ReadinessOutcome::Ready, started);
        assert!(!slot.ready());
        assert!(!slot.inner.lock().unwrap().verified);

        // Failed readiness from active generation 2 keeps `ready == false` and advances generation.
        slot.finish_readiness(
            2,
            ReadinessOutcome::Failed {
                restart_required: true,
                problem: CM_PROB_NEED_RESTART.0,
            },
            started,
        );
        assert!(!slot.ready());
        assert_eq!(slot.inner.lock().unwrap().generation, 3);
    }

    #[test]
    fn drop_dead_handles_resets_ready_flags_and_probe_cache() {
        let now = Instant::now();
        {
            let mut kb = VHF_KEYBOARD.inner.lock().unwrap();
            kb.failed_at = Some(now);
            VHF_KEYBOARD.ready.store(true, Ordering::Release);
        }
        {
            let mut mouse = VHF_MOUSE.inner.lock().unwrap();
            mouse.failed_at = Some(now);
            VHF_MOUSE.ready.store(true, Ordering::Release);
        }
        {
            let mut tp = VHF_TOUCHPAD.inner.lock().unwrap();
            tp.failed_at = Some(now);
            tp.confirmed_active = true;
            tp.lost_at = None;
            VHF_TOUCHPAD.ready.store(true, Ordering::Release);
        }

        {
            let mut cache = PROBE_CACHE.lock().unwrap();
            cache.checked_at = Some(now);
            cache.features = feature_mask::VIRTUAL_KEYBOARD | feature_mask::VIRTUAL_MOUSE;
            CACHED_FEATURES.store(cache.features, Ordering::Release);
        }

        drop_dead_handles();

        assert!(!VHF_KEYBOARD.ready.load(Ordering::Acquire));
        assert!(VHF_KEYBOARD.inner.lock().unwrap().failed_at.is_none());
        assert!(!VHF_MOUSE.ready.load(Ordering::Acquire));
        assert!(VHF_MOUSE.inner.lock().unwrap().failed_at.is_none());
        assert!(!VHF_TOUCHPAD.ready.load(Ordering::Acquire));
        {
            let tp = VHF_TOUCHPAD.inner.lock().unwrap();
            assert!(tp.failed_at.is_none());
            assert!(!tp.confirmed_active);
            assert!(tp.lost_at.is_some());
        }
        assert_eq!(CACHED_FEATURES.load(Ordering::Acquire), 0);
        {
            let cache = PROBE_CACHE.lock().unwrap();
            assert!(cache.checked_at.is_none());
            assert_eq!(cache.features, 0);
        }
    }

    #[test]
    fn next_mouse_request_coalesces_compatible_ops_without_reordering() {
        use butterpollo_input_policy::virtual_hid::button;

        // Button followed by multiple relative moves and vertical/horizontal scrolls
        // packs into a single IOCTL in driver evaluation order.
        let ops = [
            Op::Button(button::LEFT, true),
            Op::Motion(3, -2),
            Op::Motion(4, 5),
            Op::Scroll(-120, false),
            Op::Scroll(60, false),
            Op::Scroll(30, true),
        ];
        let (req, used) = next_mouse_request(&ops).unwrap();
        assert_eq!(used, ops.len());
        assert_eq!(
            req.flags,
            vhid_mouse_flags::BUTTON
                | vhid_mouse_flags::RELATIVE
                | vhid_mouse_flags::WHEEL
                | vhid_mouse_flags::PAN
        );
        assert_eq!(req.button_bit, button::LEFT);
        assert_eq!(req.button_down, 1);
        assert_eq!((req.x, req.y), (7, 3));
        assert_eq!((req.wheel, req.pan), (-60, 30));

        // Motion before Button MUST split so Button is not evaluated ahead of Motion.
        let split_ops = [Op::Motion(5, 1), Op::Button(button::RIGHT, true)];
        let (first, used1) = next_mouse_request(&split_ops).unwrap();
        assert_eq!(used1, 1);
        assert_eq!(first.flags, vhid_mouse_flags::RELATIVE);
        assert_eq!((first.x, first.y), (5, 1));
        let (second, used2) = next_mouse_request(&split_ops[used1..]).unwrap();
        assert_eq!(used2, 1);
        assert_eq!(second.flags, vhid_mouse_flags::BUTTON);
        assert_eq!((second.button_bit, second.button_down), (button::RIGHT, 1));

        // Absolute and Relative share (x, y), so they must split.
        let abs_rel = [Op::Absolute(100, 200), Op::Motion(2, -1)];
        let (abs_req, used_abs) = next_mouse_request(&abs_rel).unwrap();
        assert_eq!(used_abs, 1);
        assert_eq!(abs_req.flags, vhid_mouse_flags::ABSOLUTE);
        assert_eq!((abs_req.x, abs_req.y), (100, 200));

        // Pan before Wheel must split so horizontal pan isn't emitted after vertical wheel.
        let pan_wheel = [Op::Scroll(30, true), Op::Scroll(120, false)];
        let (pan_req, used_pan) = next_mouse_request(&pan_wheel).unwrap();
        assert_eq!(used_pan, 1);
        assert_eq!(pan_req.flags, vhid_mouse_flags::PAN);
        assert_eq!(pan_req.pan, 30);

        // Two buttons split, and delta limits / i16 scroll overflow split cleanly.
        let two_buttons = [
            Op::Button(button::LEFT, true),
            Op::Button(button::RIGHT, false),
        ];
        assert_eq!(next_mouse_request(&two_buttons).unwrap().1, 1);

        let big_motion = [Op::Motion(MAX_COALESCED_MOUSE_DELTA, 0), Op::Motion(1, 0)];
        assert_eq!(next_mouse_request(&big_motion).unwrap().1, 1);

        let min_first = [Op::Motion(i32::MIN, 0), Op::Motion(-1, 0)];
        let (min_req, used_min_first) = next_mouse_request(&min_first).unwrap();
        assert_eq!(used_min_first, 1);
        assert_eq!(min_req.x, i32::MIN);

        let min_second = [Op::Motion(-1, 0), Op::Motion(i32::MIN, 0)];
        assert_eq!(next_mouse_request(&min_second).unwrap().1, 1);

        let big_scroll = [Op::Scroll(i16::MAX, false), Op::Scroll(1, false)];
        assert_eq!(next_mouse_request(&big_scroll).unwrap().1, 1);
    }

    #[test]
    fn touchpad_open_cooldown_uses_short_retries_within_recovery_grace() {
        let base = Instant::now();
        let mut lost_at = Some(base);
        let failed_at = Some(base);

        // Immediately after a lost-handle reopen attempt, skip within 250 ms.
        assert!(should_skip_touchpad_open_retry(
            failed_at,
            &mut lost_at,
            base + Duration::from_millis(50)
        ));
        assert!(lost_at.is_some());

        // At 250 ms inside the 3 s grace window, allow another reopen attempt.
        assert!(!should_skip_touchpad_open_retry(
            failed_at,
            &mut lost_at,
            base + TOUCHPAD_RECOVERY_RETRY
        ));
        assert!(lost_at.is_some());

        // Once the 3 s grace window expires, clear `lost_at` and enforce full 5 s RETRY.
        assert!(should_skip_touchpad_open_retry(
            Some(base + Duration::from_millis(2900)),
            &mut lost_at,
            base + TOUCHPAD_RECOVERY_GRACE
        ));
        assert!(lost_at.is_none());
    }
}
