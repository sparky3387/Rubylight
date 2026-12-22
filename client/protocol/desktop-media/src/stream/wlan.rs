//! Wi-Fi in media streaming mode while a stream runs (`wlan_intf_opcode_media_streaming_mode`):
//! the driver keeps its power saving and background work from bunching the stream's packets.
//! Windows turns the mode off when the interface disconnects, roams/reassociates, or this client's
//! handle closes, and keeps it while any client asks for it. We listen for WLAN ACM/MSM link
//! notifications (falling back to ACM-only + a bounded periodic check if Windows 11 blocks MSM
//! without location authorization) to re-arm the mode, and surface driver refusals to Stream
//! Doctor.

#[cfg(any(windows, test))]
use std::time::Duration;

use crate::strings::{en, trf};

/// Outcome of requesting Windows Wi-Fi media streaming mode for the current stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// Not requested (wired Ethernet, non-Windows, `NIGHTJAR_WLAN_STREAMING=0`, or no WLAN service).
    #[default]
    Inactive,
    /// Enabled on the route's Wi-Fi adapter (or on all connected Wi-Fi adapters when the route
    /// interface is not a WLAN adapter, e.g., a VPN tunnel).
    Active,
    /// A relevant connected Wi-Fi adapter refused media streaming mode (adapter name and Win32
    /// error code).
    Refused { adapter: String, error: u32 },
}

/// English key for the Stream Doctor hint when Windows Wi-Fi media streaming mode is refused.
pub const REFUSED_HINT_EN: &str = en(
    "Wi-Fi streaming mode was refused by {} (error {}). Windows may still run background Wi-Fi scans during the stream, causing periodic frame drops. Update the Wi-Fi driver or lower Roaming Aggressiveness in Device Manager.",
);

/// Stream Doctor note when a Wi-Fi adapter refused media streaming mode.
pub fn refused_hint(status: &Status) -> Option<String> {
    match status {
        Status::Refused { adapter, error } => Some(trf(REFUSED_HINT_EN, &[adapter, error])),
        Status::Inactive | Status::Active => None,
    }
}

/// Whether Windows should put connected Wi-Fi adapters into media streaming mode for a stream:
/// only when the route to the PC is wireless (or the network could not be read), not when
/// streaming over wired Ethernet.
pub fn should_enable(wireless: bool, network_unknown: bool) -> bool {
    wireless || network_unknown
}

/// Pure status aggregation across `(adapter_name, win32_error)` attempts on connected Wi-Fi
/// interfaces. When `preferred` names the adapter carrying the route to the host, its outcome is
/// authoritative so an unrelated virtual adapter cannot mask or spuriously fail it. Otherwise
/// (e.g., over a VPN tunnel), any refusal is surfaced rather than masked by another adapter.
#[cfg(any(windows, test))]
pub fn status_from_attempts(attempts: &[(&str, u32)], preferred: Option<usize>) -> Status {
    if let Some((adapter, error)) = preferred.and_then(|idx| attempts.get(idx)) {
        return if *error == 0 {
            Status::Active
        } else {
            Status::Refused {
                adapter: (*adapter).to_owned(),
                error: *error,
            }
        };
    }
    if let Some((adapter, error)) = attempts.iter().find(|(_, err)| *err != 0) {
        return Status::Refused {
            adapter: (*adapter).to_owned(),
            error: *error,
        };
    }
    if attempts.is_empty() {
        Status::Inactive
    } else {
        Status::Active
    }
}

/// Bounded fallback poll interval when MSM notifications could not be registered (e.g., Windows 11
/// 24H2+ `ERROR_ACCESS_DENIED` when Location Services are off), so same-SSID BSSID roams still
/// re-arm `media_streaming_mode`.
#[cfg(any(windows, test))]
const MSM_FALLBACK_POLL_INTERVAL: Duration = Duration::from_secs(30);

/// Bounded retry interval after a transient `WlanEnumInterfaces` failure.
#[cfg(any(windows, test))]
const RETRY_INTERVAL: Duration = Duration::from_secs(5);

/// Whether `poll_rearm` should run a periodic fallback or retry check without an explicit
/// notification flag.
#[cfg(any(windows, test))]
pub fn should_poll_periodic(msm_registered: bool, retry_pending: bool, elapsed: Duration) -> bool {
    if retry_pending {
        return elapsed >= RETRY_INTERVAL;
    }
    !msm_registered && elapsed >= MSM_FALLBACK_POLL_INTERVAL
}

/// Win32 errors indicating the cached WLAN client handle is stale or the WLAN service restarted.
#[cfg(any(windows, test))]
pub fn should_reopen_handle(err: u32) -> bool {
    // ERROR_INVALID_HANDLE (6), ERROR_SERVICE_NOT_ACTIVE (1062), RPC_S_SERVER_UNAVAILABLE (1722)
    matches!(err, 6 | 1062 | 1722)
}

// Win32 `WLAN_NOTIFICATION_SOURCE_*` and `WLAN_NOTIFICATION_{ACM,MSM}` numeric values,
// kept platform-independent so the notification filter is unit-tested on every OS.
#[cfg(any(windows, test))]
const NOTIF_SOURCE_ACM: u32 = 8;
#[cfg(any(windows, test))]
const NOTIF_SOURCE_MSM: u32 = 16;
#[cfg(any(windows, test))]
const ACM_CONNECTION_COMPLETE: u32 = 10;
#[cfg(any(windows, test))]
const ACM_INTERFACE_ARRIVAL: u32 = 13;
#[cfg(any(windows, test))]
const MSM_ASSOCIATED: u32 = 2;
#[cfg(any(windows, test))]
const MSM_CONNECTED: u32 = 4;
#[cfg(any(windows, test))]
const MSM_ROAMING_END: u32 = 6;

/// Whether a Windows WLAN notification (`NotificationSource`, `NotificationCode`) indicates a
/// completed connection, reassociation, BSSID roam, or adapter arrival where Windows may have
/// cleared `wlan_intf_opcode_media_streaming_mode`.
#[cfg(any(windows, test))]
pub fn should_rearm_for_notification(source: u32, code: u32) -> bool {
    matches!(
        (source, code),
        (
            NOTIF_SOURCE_ACM,
            ACM_CONNECTION_COMPLETE | ACM_INTERFACE_ARRIVAL
        ) | (
            NOTIF_SOURCE_MSM,
            MSM_ASSOCIATED | MSM_CONNECTED | MSM_ROAMING_END
        )
    )
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::NetworkManagement::IpHelper::{
        GetBestInterfaceEx, GetIfEntry2, MIB_IF_ROW2,
    };
    use windows::Win32::NetworkManagement::WiFi::{
        L2_NOTIFICATION_DATA, WLAN_INTERFACE_INFO, WLAN_INTERFACE_INFO_LIST,
        WLAN_NOTIFICATION_SOURCE_ACM, WLAN_NOTIFICATION_SOURCE_MSM, WLAN_NOTIFICATION_SOURCE_NONE,
        WlanCloseHandle, WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle, WlanQueryInterface,
        WlanRegisterNotification, WlanSetInterface, wlan_interface_state_connected,
        wlan_intf_opcode_media_streaming_mode, wlan_notification_acm_connection_complete,
        wlan_notification_acm_interface_arrival, wlan_notification_msm_associated,
        wlan_notification_msm_connected, wlan_notification_msm_roaming_end,
    };
    use windows::Win32::Networking::WinSock::{
        AF_INET, AF_INET6, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6,
    };
    use windows::core::{BOOL, GUID};

    use super::{
        ACM_CONNECTION_COMPLETE, ACM_INTERFACE_ARRIVAL, MSM_ASSOCIATED, MSM_CONNECTED,
        MSM_ROAMING_END, NOTIF_SOURCE_ACM, NOTIF_SOURCE_MSM, Status, should_poll_periodic,
        should_rearm_for_notification, should_reopen_handle, status_from_attempts,
    };

    // Compile-time check that the platform-independent constants match the Win32 SDK definitions.
    const _: () = {
        assert!(WLAN_NOTIFICATION_SOURCE_ACM.0 == NOTIF_SOURCE_ACM);
        assert!(WLAN_NOTIFICATION_SOURCE_MSM.0 == NOTIF_SOURCE_MSM);
        assert!(wlan_notification_acm_connection_complete.0 as u32 == ACM_CONNECTION_COMPLETE);
        assert!(wlan_notification_acm_interface_arrival.0 as u32 == ACM_INTERFACE_ARRIVAL);
        assert!(wlan_notification_msm_associated.0 as u32 == MSM_ASSOCIATED);
        assert!(wlan_notification_msm_connected.0 as u32 == MSM_CONNECTED);
        assert!(wlan_notification_msm_roaming_end.0 as u32 == MSM_ROAMING_END);
    };

    /// WLAN notification callback: runs on a Windows threadpool thread. Never calls Wlan APIs or
    /// takes locks (which can deadlock `WlanRegisterNotification(..., NONE)` in `Drop`); only sets
    /// the atomic re-arm flag for the stream's 1 Hz tick.
    unsafe extern "system" fn notify_callback(
        data: *mut L2_NOTIFICATION_DATA,
        context: *mut c_void,
    ) {
        if data.is_null() || context.is_null() {
            return;
        }
        // SAFETY: `data` is valid for the duration of the callback, and `context` points to
        // `StreamingMode::rearm_ctx` which outlives registration (Drop unregisters/closes before
        // freeing, or retains the allocation if quiescence cannot be proven).
        let (source, code) = unsafe { ((*data).NotificationSource.0, (*data).NotificationCode) };
        if should_rearm_for_notification(source, code) {
            unsafe { &*(context as *const AtomicBool) }.store(true, Ordering::Release);
        }
    }

    /// Resolves the Windows interface GUID currently carrying the route toward `remote`.
    fn route_interface_guid(remote: SocketAddr) -> Option<GUID> {
        let mut index = 0u32;
        // SAFETY: POD sockaddr structs initialized with address family and bytes before query.
        let status = unsafe {
            match remote {
                SocketAddr::V4(v4) => {
                    let mut address: SOCKADDR_IN = std::mem::zeroed();
                    address.sin_family = AF_INET;
                    address.sin_addr.S_un.S_addr = u32::from_ne_bytes(v4.ip().octets());
                    GetBestInterfaceEx(
                        &address as *const SOCKADDR_IN as *const SOCKADDR,
                        &mut index,
                    )
                }
                SocketAddr::V6(v6) => {
                    let mut address: SOCKADDR_IN6 = std::mem::zeroed();
                    address.sin6_family = AF_INET6;
                    address.sin6_addr.u.Byte = v6.ip().octets();
                    address.Anonymous.sin6_scope_id = v6.scope_id();
                    GetBestInterfaceEx(
                        &address as *const SOCKADDR_IN6 as *const SOCKADDR,
                        &mut index,
                    )
                }
            }
        };
        if status != 0 {
            return None;
        }
        // SAFETY: `MIB_IF_ROW2` is POD; zero-initialization with `InterfaceIndex` is valid.
        let mut row: MIB_IF_ROW2 = unsafe { std::mem::zeroed() };
        row.InterfaceIndex = index;
        if unsafe { GetIfEntry2(&mut row) }.0 != 0 {
            return None;
        }
        Some(row.InterfaceGuid)
    }

    /// Reads whether `wlan_intf_opcode_media_streaming_mode` is currently reported enabled on `guid`.
    /// Returns `None` if the query fails.
    unsafe fn query_enabled(handle: HANDLE, guid: &GUID) -> Option<bool> {
        let mut size = 0u32;
        let mut data: *mut c_void = std::ptr::null_mut();
        let err = unsafe {
            WlanQueryInterface(
                handle,
                guid,
                wlan_intf_opcode_media_streaming_mode,
                None,
                &mut size,
                &mut data,
                None,
            )
        };
        if err != 0 || data.is_null() {
            return None;
        }
        let enabled = if (size as usize) >= std::mem::size_of::<BOOL>() {
            Some(unsafe { *(data as *const BOOL) }.as_bool())
        } else {
            None
        };
        unsafe { WlanFreeMemory(data) };
        enabled
    }

    /// Registers ACM+MSM notifications on `handle`; if that fails (e.g., Windows 11 24H2+ returns
    /// `ERROR_ACCESS_DENIED` for MSM without location authorization), falls back to ACM-only and
    /// logs the reason. Returns `(registered_any, msm_registered)`.
    unsafe fn register_notifications(handle: HANDLE, ctx: *mut AtomicBool) -> (bool, bool) {
        let both = unsafe {
            WlanRegisterNotification(
                handle,
                WLAN_NOTIFICATION_SOURCE_ACM | WLAN_NOTIFICATION_SOURCE_MSM,
                true,
                Some(notify_callback),
                Some(ctx as *const c_void),
                None,
                None,
            )
        };
        if both == 0 {
            return (true, true);
        }
        let acm_only = unsafe {
            WlanRegisterNotification(
                handle,
                WLAN_NOTIFICATION_SOURCE_ACM,
                true,
                Some(notify_callback),
                Some(ctx as *const c_void),
                None,
                None,
            )
        };
        if acm_only == 0 {
            eprintln!(
                "nightjar: Wi-Fi MSM notifications unavailable (error {both}); using ACM + periodic re-arm check"
            );
            (true, false)
        } else {
            eprintln!(
                "nightjar: Wi-Fi notifications unavailable (ACM+MSM error {both}, ACM error {acm_only}); using periodic re-arm check"
            );
            (false, false)
        }
    }

    /// Unregisters notifications and closes `handle`. Returns `true` if callback quiescence is
    /// proven (either no callback was registered, or unregistering or closing succeeded).
    unsafe fn close_handle(handle: HANDLE, interfaces: &[GUID], registered: bool) -> bool {
        let unregistered = if registered {
            unsafe {
                WlanRegisterNotification(
                    handle,
                    WLAN_NOTIFICATION_SOURCE_NONE,
                    false,
                    None,
                    None,
                    None,
                    None,
                ) == 0
            }
        } else {
            true
        };
        let off = BOOL::from(false);
        for guid in interfaces {
            let _ = unsafe {
                WlanSetInterface(
                    handle,
                    guid,
                    wlan_intf_opcode_media_streaming_mode,
                    std::mem::size_of::<BOOL>() as u32,
                    &off as *const BOOL as *const c_void,
                    None,
                )
            };
        }
        let closed = unsafe { WlanCloseHandle(handle, None) == 0 };
        !registered || unregistered || closed
    }

    /// Worker wakeup cadence for checking the lock-free WLAN notification flag and bounded fallback
    /// timers, completely off the presentation thread.
    const WORKER_TICK: Duration = Duration::from_secs(1);

    #[derive(Default)]
    struct Shared {
        status: Status,
        rearm: bool,
        stop: bool,
    }

    /// Background-thread owner of the Win32 WLAN handle so `wlansvc` RPCs never run on the
    /// presentation thread.
    struct Worker {
        handle: HANDLE,
        interfaces: Vec<GUID>,
        remote: Option<SocketAddr>,
        status: Status,
        rearm_ctx: *mut AtomicBool,
        registered: bool,
        msm_registered: bool,
        retry_pending: bool,
        last_check: Instant,
    }

    impl Worker {
        fn open(remote: Option<SocketAddr>) -> Option<Self> {
            let mut handle = HANDLE::default();
            let mut version = 0u32;
            // SAFETY: out pointers to locals; the handle is closed in Drop.
            let opened = unsafe { WlanOpenHandle(2, None, &mut version, &mut handle) };
            if opened != 0 {
                // No WLAN service (a desktop without Wi-Fi): nothing to do.
                return None;
            }
            let rearm_ctx = Box::into_raw(Box::new(AtomicBool::new(false)));
            // SAFETY: `rearm_ctx` stays valid until Drop proves callback quiescence before freeing.
            let (registered, msm_registered) = unsafe { register_notifications(handle, rearm_ctx) };
            let mut worker = Self {
                handle,
                interfaces: Vec::new(),
                remote,
                status: Status::Inactive,
                rearm_ctx,
                registered,
                msm_registered,
                retry_pending: false,
                last_check: Instant::now(),
            };
            worker.apply(false, false);
            Some(worker)
        }

        fn poll_rearm(&mut self) -> bool {
            // SAFETY: `rearm_ctx` is owned by `self` and only freed in `Drop` after quiescence.
            let notified = unsafe { &*self.rearm_ctx }.swap(false, Ordering::AcqRel);
            if notified {
                self.apply(true, false);
                return true;
            }
            let elapsed = self.last_check.elapsed();
            if should_poll_periodic(self.msm_registered, self.retry_pending, elapsed) {
                // In periodic MSM-fallback mode without an error retry, only call WlanSetInterface
                // when WlanQueryInterface reports the mode was cleared or a new interface appeared.
                let query_first_only = !self.retry_pending;
                self.apply(true, query_first_only);
                return true;
            }
            false
        }

        fn rearm(&mut self) {
            // SAFETY: `rearm_ctx` is owned by `self` and only freed in `Drop` after quiescence.
            unsafe { &*self.rearm_ctx }.store(false, Ordering::Release);
            self.apply(true, false);
        }

        fn reopen_handle(&mut self) -> bool {
            let mut new_handle = HANDLE::default();
            let mut version = 0u32;
            let opened = unsafe { WlanOpenHandle(2, None, &mut version, &mut new_handle) };
            if opened != 0 {
                return false;
            }
            // Close the old handle before reusing `rearm_ctx` with a new registration; if the old
            // handle could not prove callback quiescence, allocate a fresh `AtomicBool` and leak
            // the old one to avoid any UAF from a stuck callback.
            let old_quiesced = unsafe { close_handle(self.handle, &[], self.registered) };
            if !old_quiesced {
                self.rearm_ctx = Box::into_raw(Box::new(AtomicBool::new(false)));
            }
            self.handle = new_handle;
            self.interfaces.clear();
            let (registered, msm_registered) =
                unsafe { register_notifications(self.handle, self.rearm_ctx) };
            self.registered = registered;
            self.msm_registered = msm_registered;
            true
        }

        fn apply(&mut self, is_rearm: bool, skip_if_enabled: bool) {
            self.last_check = Instant::now();
            match self.apply_once(is_rearm, skip_if_enabled) {
                Ok(()) => self.retry_pending = false,
                Err((_err, true)) if self.reopen_handle() => {
                    match self.apply_once(is_rearm, false) {
                        Ok(()) => self.retry_pending = false,
                        Err((retry_err, _)) => {
                            if !self.retry_pending {
                                eprintln!(
                                    "nightjar: Wi-Fi streaming mode update failed after handle reopen (error {retry_err}); will retry"
                                );
                            }
                            self.retry_pending = true;
                        }
                    }
                }
                Err((err, _)) => {
                    if !self.retry_pending {
                        eprintln!(
                            "nightjar: Wi-Fi streaming mode update failed (error {err}); will retry"
                        );
                    }
                    self.retry_pending = true;
                }
            }
        }

        /// Runs one enumeration/set pass. Returns `Err((win32_err, stale_handle))` without
        /// clobbering `self.interfaces` or `self.status` if enumeration fails or the WLAN service
        /// handle became stale mid-pass.
        fn apply_once(&mut self, is_rearm: bool, skip_if_enabled: bool) -> Result<(), (u32, bool)> {
            let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
            let err = unsafe { WlanEnumInterfaces(self.handle, None, &mut list) };
            if err != 0 || list.is_null() {
                if !list.is_null() {
                    unsafe { WlanFreeMemory(list as *const c_void) };
                }
                return Err((err, should_reopen_handle(err)));
            }
            let route_guid = self.remote.and_then(route_interface_guid);
            let mut next_interfaces = Vec::new();
            let mut attempts: Vec<(String, u32)> = Vec::new();
            let mut preferred_index = None;
            let mut stale_err = None;
            // SAFETY: `list` returned by `WlanEnumInterfaces` is read within `dwNumberOfItems` and
            // freed below.
            unsafe {
                let count = (*list).dwNumberOfItems as usize;
                // The list is a header and `count` items; the field is declared with one.
                let first = std::ptr::addr_of!((*list).InterfaceInfo).cast::<WLAN_INTERFACE_INFO>();
                let items = std::slice::from_raw_parts(first, count);
                for item in items
                    .iter()
                    .filter(|i| i.isState == wlan_interface_state_connected)
                {
                    let name = String::from_utf16_lossy(&item.strInterfaceDescription);
                    let name = name.trim_end_matches('\0').to_owned();
                    let was_tracked = self.interfaces.contains(&item.InterfaceGuid);
                    let queried = if is_rearm && was_tracked {
                        query_enabled(self.handle, &item.InterfaceGuid)
                    } else {
                        None
                    };
                    if skip_if_enabled && was_tracked && queried == Some(true) {
                        if route_guid == Some(item.InterfaceGuid) {
                            preferred_index = Some(attempts.len());
                        }
                        next_interfaces.push(item.InterfaceGuid);
                        attempts.push((name, 0));
                        continue;
                    }
                    let was_off = queried == Some(false);
                    let on = BOOL::from(true);
                    let set = WlanSetInterface(
                        self.handle,
                        &item.InterfaceGuid,
                        wlan_intf_opcode_media_streaming_mode,
                        std::mem::size_of::<BOOL>() as u32,
                        &on as *const BOOL as *const c_void,
                        None,
                    );
                    if set != 0 && should_reopen_handle(set) {
                        stale_err = Some(set);
                        break;
                    }
                    if route_guid == Some(item.InterfaceGuid) {
                        preferred_index = Some(attempts.len());
                    }
                    if set == 0 {
                        if !is_rearm {
                            eprintln!("nightjar: Wi-Fi streaming mode on for {name}");
                        } else if was_off || !was_tracked {
                            eprintln!(
                                "nightjar: Wi-Fi streaming mode re-enabled for {name} after Wi-Fi roam/reconnect"
                            );
                        }
                        next_interfaces.push(item.InterfaceGuid);
                    } else if !is_rearm
                        || !matches!(&self.status, Status::Refused { adapter, error } if adapter == &name && *error == set)
                    {
                        eprintln!(
                            "nightjar: Wi-Fi streaming mode refused for {name} (error {set})"
                        );
                    }
                    attempts.push((name, set));
                }
                WlanFreeMemory(list as *const c_void);
            }
            if let Some(err) = stale_err {
                return Err((err, true));
            }
            self.interfaces = next_interfaces;
            let refs: Vec<(&str, u32)> = attempts.iter().map(|(n, e)| (n.as_str(), *e)).collect();
            self.status = status_from_attempts(&refs, preferred_index);
            Ok(())
        }
    }

    impl Drop for Worker {
        fn drop(&mut self) {
            // SAFETY: only free `rearm_ctx` once unregistering or closing the WLAN handle succeeds,
            // proving any in-flight notification callback has returned. If both fail, retain the
            // 1-byte AtomicBool allocation to avoid a use-after-free.
            unsafe {
                if close_handle(self.handle, &self.interfaces, self.registered) {
                    drop(Box::from_raw(self.rearm_ctx));
                }
            }
        }
    }

    /// Keeps connected Wi-Fi adapters in media streaming mode until dropped, with all `wlansvc`
    /// RPCs isolated on a dedicated background thread (`nightjar-wlan`) so neither streaming nor
    /// stream teardown ever blocks the presentation thread on a slow WLAN service or driver.
    pub struct StreamingMode {
        shared: Arc<(Mutex<Shared>, Condvar)>,
    }

    impl StreamingMode {
        /// Starts the background WLAN worker; returns `None` with `NIGHTJAR_WLAN_STREAMING=0`
        /// (measurement only) or if thread creation fails.
        pub fn begin(remote: Option<SocketAddr>) -> Option<Self> {
            if std::env::var("NIGHTJAR_WLAN_STREAMING").is_ok_and(|v| v.trim() == "0") {
                eprintln!("nightjar: Wi-Fi streaming mode left off (NIGHTJAR_WLAN_STREAMING=0)");
                return None;
            }
            let shared = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
            let worker_shared = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("nightjar-wlan".into())
                .spawn(move || {
                    let (lock, cvar) = &*worker_shared;
                    let mut worker = Worker::open(remote);
                    if let Some(w) = worker.as_ref() {
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        guard.status = w.status.clone();
                    }
                    loop {
                        let explicit_rearm = {
                            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                            if !guard.stop && !guard.rearm {
                                guard = if worker.is_some() {
                                    let (next, _) = cvar
                                        .wait_timeout(guard, WORKER_TICK)
                                        .unwrap_or_else(|e| e.into_inner());
                                    next
                                } else {
                                    // Without an open WLAN service, park with zero wakeups until
                                    // `stop` or an explicit `rearm` after a network change.
                                    cvar.wait(guard).unwrap_or_else(|e| e.into_inner())
                                };
                            }
                            if guard.stop {
                                break;
                            }
                            std::mem::take(&mut guard.rearm)
                        };
                        let updated = match worker.as_mut() {
                            Some(w) if explicit_rearm => {
                                w.rearm();
                                true
                            }
                            Some(w) => w.poll_rearm(),
                            None if explicit_rearm => {
                                worker = Worker::open(remote);
                                worker.is_some()
                            }
                            None => false,
                        };
                        if updated && let Some(w) = worker.as_ref() {
                            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                            guard.status = w.status.clone();
                        }
                    }
                })
                .ok()?;
            Some(Self { shared })
        }

        /// Latest status of Windows Wi-Fi media streaming mode for Stream Doctor (non-blocking).
        pub fn status(&self) -> Status {
            self.shared
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .status
                .clone()
        }

        /// Signals the background worker to re-apply media streaming mode (non-blocking).
        pub fn rearm(&self) {
            let (lock, cvar) = &*self.shared;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.rearm = true;
            cvar.notify_one();
        }
    }

    impl Drop for StreamingMode {
        fn drop(&mut self) {
            // Wake the worker to unregister notifications and close its handle asynchronously
            // without blocking the presentation thread on a potentially stalled `wlansvc` RPC.
            let (lock, cvar) = &*self.shared;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.stop = true;
            cvar.notify_all();
        }
    }
}

#[cfg(windows)]
pub use win::StreamingMode;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wlan_streaming_mode_only_runs_when_route_is_wireless_or_unknown() {
        assert!(
            !should_enable(false, false),
            "wired Ethernet leaves Wi-Fi power saving alone"
        );
        assert!(
            should_enable(true, false),
            "wireless route enables media streaming mode"
        );
        assert!(
            should_enable(false, true),
            "unreadable network falls back to enabling it"
        );
    }

    #[test]
    fn status_from_attempts_respects_route_adapter_and_never_masks_unmatched_refusals() {
        assert_eq!(status_from_attempts(&[], None), Status::Inactive);
        assert_eq!(
            status_from_attempts(&[("MediaTek Wi-Fi 7 MT7925", 50)], None),
            Status::Refused {
                adapter: "MediaTek Wi-Fi 7 MT7925".into(),
                error: 50,
            }
        );
        // Without a matched route adapter (e.g., VPN tunnel), a refusal is not masked by another
        // adapter succeeding.
        assert_eq!(
            status_from_attempts(&[("Intel Wi-Fi 6E", 0), ("MediaTek MT7925", 50)], None),
            Status::Refused {
                adapter: "MediaTek MT7925".into(),
                error: 50,
            }
        );
        assert_eq!(
            status_from_attempts(&[("Intel Wi-Fi 6E", 0), ("USB Wi-Fi", 0)], None),
            Status::Active
        );
        // When the route's exact Wi-Fi adapter is identified, its outcome is authoritative.
        assert_eq!(
            status_from_attempts(&[("Intel Wi-Fi 6E", 0), ("Virtual Adapter", 50)], Some(0)),
            Status::Active
        );
        assert_eq!(
            status_from_attempts(&[("Virtual Adapter", 0), ("MediaTek MT7925", 50)], Some(1)),
            Status::Refused {
                adapter: "MediaTek MT7925".into(),
                error: 50,
            }
        );
    }

    #[test]
    fn periodic_poll_handles_msm_fallback_and_retry_backoff() {
        assert!(!should_poll_periodic(true, false, Duration::from_secs(60)));
        assert!(!should_poll_periodic(false, false, Duration::from_secs(29)));
        assert!(should_poll_periodic(false, false, Duration::from_secs(30)));
        assert!(!should_poll_periodic(true, true, Duration::from_secs(4)));
        assert!(should_poll_periodic(true, true, Duration::from_secs(5)));
    }

    #[test]
    fn reopen_handle_matches_stale_handle_and_service_restart_errors() {
        assert!(should_reopen_handle(6));
        assert!(should_reopen_handle(1062));
        assert!(should_reopen_handle(1722));
        assert!(!should_reopen_handle(5));
        assert!(!should_reopen_handle(50));
    }

    #[test]
    fn notification_filter_matches_roam_and_reconnect_only() {
        assert!(should_rearm_for_notification(
            NOTIF_SOURCE_ACM,
            ACM_CONNECTION_COMPLETE
        ));
        assert!(should_rearm_for_notification(
            NOTIF_SOURCE_ACM,
            ACM_INTERFACE_ARRIVAL
        ));
        assert!(should_rearm_for_notification(
            NOTIF_SOURCE_MSM,
            MSM_ASSOCIATED
        ));
        assert!(should_rearm_for_notification(
            NOTIF_SOURCE_MSM,
            MSM_CONNECTED
        ));
        assert!(should_rearm_for_notification(
            NOTIF_SOURCE_MSM,
            MSM_ROAMING_END
        ));

        // Scans, roaming start, signal quality, and unrelated sources must not trigger re-arming.
        assert!(!should_rearm_for_notification(NOTIF_SOURCE_ACM, 7)); // scan_complete
        assert!(!should_rearm_for_notification(NOTIF_SOURCE_ACM, 26)); // scan_list_refresh
        assert!(!should_rearm_for_notification(NOTIF_SOURCE_MSM, 5)); // roaming_start
        assert!(!should_rearm_for_notification(NOTIF_SOURCE_MSM, 10)); // disconnected
        assert!(!should_rearm_for_notification(4, MSM_CONNECTED)); // ONEX source
    }

    #[test]
    fn refused_hint_only_shows_on_refusal() {
        assert_eq!(refused_hint(&Status::Inactive), None);
        assert_eq!(refused_hint(&Status::Active), None);
        let hint = refused_hint(&Status::Refused {
            adapter: "MediaTek MT7925".into(),
            error: 50,
        })
        .expect("refused hint");
        assert!(
            hint.contains("MediaTek MT7925") && hint.contains("50"),
            "{hint}"
        );
    }
}
