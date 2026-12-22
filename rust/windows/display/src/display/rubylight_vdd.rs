//! The host side of Rubylight's own virtual display driver (rust/drivers/rubylight-vdisplay):
//! its control IOCTLs, the WUDFHost the frame ring's handles are duplicated into, and the
//! monitors this process created on it.
//!
//! It is the only virtual display driver: every display the host creates comes from it.

use super::*;
use rubylight_vdisplay_proto::control::{
    self as proto, ADD_FLAG_D3D12, ADD_FLAG_EXACT_ID, AddReply, AddRequest, ClearFrameRingRequest,
    InfoReply, RenderAdapterRequest, SessionRequest, UpdateModesRequest,
};
pub use rubylight_vdisplay_proto::control::{
    CAP_HARDWARE_CURSOR, ClearHardwareCursorRequest, MonitorStatus, SetFenceRingRequest,
    SetFrameRingRequest, SetHardwareCursorRequest,
};
use rubylight_vdisplay_proto::modes;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE, WaitForSingleObject,
};

const IOCTL_TIMEOUT_MS: u32 = 10_000;

/// An IOCTL given up on after its timeout, moved whole to the rundown thread that waits
/// for the driver to finish with it and then frees it (see [`Control::ioctl`]).
struct RundownIoctl {
    handle: HANDLE,
    overlapped: Box<OVERLAPPED>,
    input: Vec<u8>,
    output: Vec<u8>,
    event: EventHandle,
}
// SAFETY: moved once into the rundown thread, which is then the only toucher of every
// field until it drops them after the waited-for completion.
unsafe impl Send for RundownIoctl {}

/// Rundown threads currently waiting on abandoned IOCTLs. Capped so a permanently wedged
/// driver cannot accumulate threads (and their buffers) without bound in the host process.
static RUNDOWN_RUNNING: AtomicUsize = AtomicUsize::new(0);
const RUNDOWN_MAX: usize = 8;

fn try_claim_rundown_slot(running: &AtomicUsize) -> Option<usize> {
    running
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            (current < RUNDOWN_MAX).then_some(current + 1)
        })
        .ok()
        .map(|prev| prev + 1)
}

/// A [`RundownIoctl`] handed to its rundown thread by raw pointer. The allocation is
/// reclaimed with `Box::from_raw` by the thread that runs; if spawning that thread fails,
/// the closure (and the pointer copy in it) is dropped unrun and the allocation simply
/// stays leaked, buffers valid for the still-pending IOCTL. Freeing it on either path
/// would pull the overlapped struct and buffers out from under the driver.
struct RundownPtr(*mut RundownIoctl);
// SAFETY: ownership of the pointed-to state moves exactly once, to the rundown thread on
// spawn success; on spawn failure the pointer is dropped without ever being dereferenced.
unsafe impl Send for RundownPtr {}

/// The rundown thread's whole job: cancel the abandoned IOCTL, wait for the driver to
/// finish with its buffers, then free them by dropping the state.
fn rundown_ioctl(rundown: RundownIoctl) {
    let RundownIoctl {
        handle,
        overlapped,
        input: _input,
        output: _output,
        event: _event,
    } = rundown;
    // SAFETY: the overlapped, buffers and event stay live in this thread until the
    // waited-for completion above; the handle is the duplicate owned since the move.
    unsafe {
        let _ = CancelIoEx(handle, Some(&*overlapped));
        let mut rundown_bytes = 0u32;
        let _ = GetOverlappedResult(handle, &*overlapped, &mut rundown_bytes, true);
        let _ = CloseHandle(handle);
    }
    RUNDOWN_RUNNING.fetch_sub(1, Ordering::AcqRel);
}

/// The spawned rundown thread's entry: reclaim the handed-over state and run it.
fn rundown_thread(ptr: RundownPtr) {
    // SAFETY: the allocation came from Box::into_raw exactly once and (spawn having
    // succeeded) this thread is its only owner now.
    let state = unsafe { Box::from_raw(ptr.0) };
    rundown_ioctl(*state);
}

struct EventHandle(HANDLE);
impl Drop for EventHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `CreateEventW` and is closed once here.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// An open handle to the driver's control interface, checked for a matching protocol.
pub struct Control {
    handle: HANDLE,
    pub info: InfoReply,
}
// SAFETY: a device handle is a process-wide token, and DeviceIoControl on it is thread-safe;
// the value is closed once, in Drop.
unsafe impl Send for Control {}
// SAFETY: as above; shared use only issues independent synchronous IOCTLs.
unsafe impl Sync for Control {}

impl Control {
    /// Session operations may repair a confirmed failed driver. Status/availability
    /// queries keep using `open`, and never change device state.
    pub fn open_recovering() -> Result<Self> {
        let mut error = match Self::open() {
            Ok(control) => {
                super::driver_recovery::healthy();
                return Ok(control);
            }
            Err(error) => error,
        };
        let mut restarted = match super::driver_recovery::request() {
            super::driver_recovery::RecoveryState::NotRestarted => return Err(error),
            super::driver_recovery::RecoveryState::InFlight => false,
            super::driver_recovery::RecoveryState::Restarted => true,
        };
        // SetupAPI runs independently: its native call cannot hold a stream's
        // recovery loop forever. Stop polling immediately if recovery confirmed
        // no restart occurred (e.g. driver absent or user-disabled).
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
            if !restarted {
                match super::driver_recovery::request() {
                    super::driver_recovery::RecoveryState::InFlight => {}
                    super::driver_recovery::RecoveryState::Restarted => restarted = true,
                    super::driver_recovery::RecoveryState::NotRestarted => {
                        match Self::open() {
                            Ok(control) => {
                                super::driver_recovery::healthy();
                                return Ok(control);
                            }
                            Err(failed) => error = failed,
                        }
                        break;
                    }
                }
            }
            match Self::open() {
                Ok(control) => {
                    super::driver_recovery::healthy();
                    return Ok(control);
                }
                Err(failed) => error = failed,
            }
        }
        Err(error)
    }

    pub fn open() -> Result<Self> {
        let handle = crate::desktop::open_interface(GUID::from_u128(
            rubylight_vdisplay_proto::INTERFACE_GUID_U128,
        ))
        .context("the Rubylight virtual display driver is not installed")?;
        let mut control = Self {
            handle,
            info: InfoReply {
                magic: 0,
                protocol_version: 0,
                watchdog_timeout_ms: 0,
                max_monitors: 0,
                max_ring_slots: 0,
                caps: 0,
                driver_version: 0,
            },
        };
        let info =
            InfoReply::decode(&control.ioctl(proto::IOCTL_GET_INFO, &[], InfoReply::SIZE)?)
                .map_err(|e| anyhow::anyhow!("Rubylight display driver info: {e}"))?;
        anyhow::ensure!(
            info.compatible(),
            "the Rubylight display driver speaks protocol {}, this host {}; reinstall Rubylight",
            info.protocol_version,
            rubylight_vdisplay_proto::PROTOCOL_VERSION
        );
        control.info = info;
        Ok(control)
    }

    fn ioctl(&self, code: u32, input: &[u8], size: usize) -> Result<Vec<u8>> {
        let mut output = vec![0; size];
        // Owned copy: on a timeout the buffers are handed to a rundown thread (below) that
        // outlives this call, and the driver may still read the input until the I/O ends.
        let input_owned: Vec<u8> = input.to_vec();
        let mut bytes = 0;
        // SAFETY: manual-reset unnamed event owned by `event` for this overlapped I/O.
        let event = unsafe { CreateEventW(None, true, false, None)? };
        let event_guard = EventHandle(event);
        let mut overlapped = Box::new(OVERLAPPED {
            hEvent: event,
            ..Default::default()
        });
        // SAFETY: `self.handle` was opened with `FILE_FLAG_OVERLAPPED`; `input_owned`, `output`,
        // and `overlapped` remain live until either synchronous completion or `GetOverlappedResult`.
        let status = unsafe {
            DeviceIoControl(
                self.handle,
                code,
                (!input_owned.is_empty()).then(|| input_owned.as_ptr().cast()),
                input_owned.len() as u32,
                (size != 0).then(|| output.as_mut_ptr().cast()),
                size as u32,
                Some(&mut bytes),
                Some(&mut *overlapped),
            )
        };
        if let Err(error) = status {
            if error.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(error.into());
            }
            // SAFETY: `event` is a valid event handle and `overlapped` stays live until awaited.
            let wait = unsafe { WaitForSingleObject(event, IOCTL_TIMEOUT_MS) };
            if wait != WAIT_OBJECT_0 {
                // Claim a rundown slot before duplicating `self.handle` so exceeding
                // `RUNDOWN_MAX` never leaks an unused duplicated device handle.
                let claimed = try_claim_rundown_slot(&RUNDOWN_RUNNING);
                let mut duplicate = HANDLE::default();
                let duplicated = claimed.is_some()
                    // SAFETY: `self.handle` is live; the duplicate gives the rundown thread its
                    // own reference, closed there when the I/O ends.
                    && unsafe {
                        DuplicateHandle(
                            GetCurrentProcess(),
                            self.handle,
                            GetCurrentProcess(),
                            &mut duplicate,
                            0,
                            false,
                            DUPLICATE_SAME_ACCESS,
                        )
                    }
                    .is_ok();
                if duplicated {
                    let ptr = RundownPtr(Box::into_raw(Box::new(RundownIoctl {
                        handle: duplicate,
                        overlapped,
                        input: input_owned,
                        output,
                        event: event_guard,
                    })));
                    // SAFETY: on spawn success the thread reclaims the allocation exactly
                    // once (Box::from_raw) after the waited-for completion; on failure std
                    // drops the closure unrun and the allocation stays leaked as below.
                    let spawned = std::thread::Builder::new()
                        .name("vdisplay-ioctl-rundown".into())
                        .spawn(move || rundown_thread(ptr));
                    if let Err(error) = spawned {
                        RUNDOWN_RUNNING.fetch_sub(1, Ordering::AcqRel);
                        tracing::warn!(
                            target: "rubylight_vdisplay",
                            %error,
                            "rundown thread spawn failed; abandoned IOCTL buffers stay allocated for the pending I/O"
                        );
                    }
                } else {
                    if claimed.is_some() {
                        RUNDOWN_RUNNING.fetch_sub(1, Ordering::AcqRel);
                    }
                    // No rundown thread will wait for this I/O (cap reached or handle
                    // duplication failed): leak only the overlapped state, buffers, and
                    // event referenced by the pending I/O rather than pulling them out
                    // from under the driver.
                    std::mem::forget((overlapped, input_owned, output, event_guard));
                    tracing::warn!(
                        target: "rubylight_vdisplay",
                        claimed = claimed.is_some(),
                        running = RUNDOWN_RUNNING.load(Ordering::Acquire),
                        "virtual display IOCTL abandoned without a rundown thread; its buffers stay allocated for the pending I/O"
                    );
                }
                if wait == WAIT_TIMEOUT {
                    return Err(windows::core::Error::from(ERROR_SEM_TIMEOUT).into());
                }
                return Err(windows::core::Error::from_thread().into());
            }
            // SAFETY: Event signaled completion; retrieve the finalized transfer length.
            unsafe { GetOverlappedResult(self.handle, &*overlapped, &mut bytes, false)? };
        }
        if bytes as usize > size {
            bail!("invalid Rubylight display driver response length");
        }
        output.truncate(bytes as usize);
        Ok(output)
    }

    /// Create and plug in a monitor; the reply's raw bytes, for [`decode_add`].
    pub fn add_bytes(&self, request: &AddRequest) -> Result<Vec<u8>> {
        self.ioctl(proto::IOCTL_ADD, &request.encode(), AddReply::SIZE)
    }

    pub fn remove(&self, session_id: u64) -> Result<()> {
        self.ioctl(
            proto::IOCTL_REMOVE,
            &SessionRequest { session_id }.encode(),
            0,
        )
        .map(drop)
    }

    /// The lease check: fails with `ERROR_NOT_FOUND` once the monitor is gone.
    pub fn heartbeat(&self, session_id: u64) -> Result<()> {
        self.ioctl(
            proto::IOCTL_HEARTBEAT,
            &SessionRequest { session_id }.encode(),
            0,
        )
        .map(drop)
    }

    pub fn update_modes(&self, session_id: u64, mode: (u32, u32, u32)) -> Result<()> {
        let request = UpdateModesRequest {
            session_id,
            width: mode.0,
            height: mode.1,
            refresh_mhz: mode.2,
        };
        self.ioctl(proto::IOCTL_UPDATE_MODES, &request.encode(), 0)
            .map(drop)
    }

    pub fn set_render_adapter(&self, luid: (u32, i32)) -> Result<()> {
        let request = RenderAdapterRequest {
            luid_low: luid.0,
            luid_high: luid.1,
        };
        self.ioctl(proto::IOCTL_SET_RENDER_ADAPTER, &request.encode(), 0)
            .map(drop)
    }

    /// Hand a fence ring over. On error the driver owns none of the request's handles.
    pub fn set_fence_ring(&self, request: &SetFenceRingRequest) -> Result<()> {
        self.ioctl(proto::IOCTL_SET_FENCE_RING, &request.encode(), 0)
            .map(drop)
    }

    /// Whether the installed driver supports opt-in hardware cursor separation
    /// (`CAP_HARDWARE_CURSOR`).
    pub fn supports_hardware_cursor(&self) -> bool {
        self.info.caps & proto::CAP_HARDWARE_CURSOR != 0
    }

    /// Whether the installed driver and OS support opt-in IddCx 1.11 D3D12
    /// Copy Engine swap chains (`CAP_D3D12_SWAP_CHAIN`).
    pub fn supports_d3d12_swap_chain(&self) -> bool {
        self.info.caps & proto::CAP_D3D12_SWAP_CHAIN != 0
    }

    /// Opt a monitor into hardware cursor separation (`CAP_HARDWARE_CURSOR`). On error the
    /// driver owns none of the request's handles.
    pub fn set_hardware_cursor(&self, request: &SetHardwareCursorRequest) -> Result<()> {
        self.ioctl(proto::IOCTL_SET_HARDWARE_CURSOR, &request.encode(), 0)
            .map(drop)
    }

    /// Disarm hardware cursor separation on a monitor (optionally scoped by `generation`,
    /// where `0` clears any generation).
    pub fn clear_hardware_cursor(&self, session_id: u64, generation: u32) -> Result<()> {
        let request = ClearHardwareCursorRequest {
            session_id,
            generation,
        };
        self.ioctl(proto::IOCTL_CLEAR_HARDWARE_CURSOR, &request.encode(), 0)
            .map(drop)
    }

    pub fn clear_frame_ring(&self, session_id: u64) -> Result<()> {
        self.ioctl(
            proto::IOCTL_CLEAR_FRAME_RING,
            &SessionRequest { session_id }.encode(),
            0,
        )
        .map(drop)
        .map_err(|error| {
            if error
                .downcast_ref::<windows::core::Error>()
                .is_some_and(|e| e.code() == ERROR_SEM_TIMEOUT.to_hresult())
            {
                error.context("display driver timed out clearing the frame ring")
            } else {
                error
            }
        })
    }

    /// Clear the monitor's ring only while it is the ring of `generation`
    /// (`CAP_SCOPED_CLEAR`).
    pub fn clear_frame_ring_generation(&self, session_id: u64, generation: u32) -> Result<()> {
        let request = ClearFrameRingRequest {
            session_id,
            generation,
        };
        self.ioctl(
            proto::IOCTL_CLEAR_FRAME_RING_GENERATION,
            &request.encode(),
            0,
        )
        .map(drop)
        .map_err(|error| {
            if error
                .downcast_ref::<windows::core::Error>()
                .is_some_and(|e| e.code() == ERROR_SEM_TIMEOUT.to_hresult())
            {
                error.context("display driver timed out clearing the frame ring generation")
            } else {
                error
            }
        })
    }

    pub fn query(&self, session_id: u64) -> Result<MonitorStatus> {
        let reply = self.ioctl(
            proto::IOCTL_QUERY_MONITOR,
            &SessionRequest { session_id }.encode(),
            MonitorStatus::SIZE,
        )?;
        MonitorStatus::decode(&reply)
            .map_err(|e| anyhow::anyhow!("Rubylight display status reply: {e}"))
    }

    /// Forward the driver's queued log lines to the host log.
    pub fn drain_log(&self) {
        let Ok(buf) = self.ioctl(proto::IOCTL_DRAIN_LOG, &[], 16 * 1024) else {
            return;
        };
        for (level, line) in proto::log_lines(&buf) {
            match level {
                proto::LOG_ERROR => tracing::error!(target: "rubylight_vdisplay", "{line}"),
                proto::LOG_WARN => tracing::warn!(target: "rubylight_vdisplay", "{line}"),
                _ => tracing::info!(target: "rubylight_vdisplay", "{line}"),
            }
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        // SAFETY: this value owns the device handle and closes it exactly once.
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Whether the installed Rubylight virtual display driver advertises `CAP_HARDWARE_CURSOR`.
pub fn hardware_cursor_supported() -> bool {
    Control::open().is_ok_and(|control| control.supports_hardware_cursor())
}

/// The ADD request for the display `id` (the host's per-client 64-bit display id) at `mode`
/// (millihertz refresh). The monitor id follows `id`, and must be that one, so Windows sees
/// the same monitor across a host restart: the driver answers busy until a predecessor's
/// monitor with it has departed. The luminance volume follows `peak_nits`
/// (`hdr_peak_brightness`): full-frame light at two fifths of the peak and a
/// 0.05-nit black, the proportions of the EDID's built-in ~1000 / 400 / 0.05
/// nits, so DXGI never reports zero for either.
#[cfg(test)]
pub(super) fn add_request(id: u64, mode: (u32, u32, u32), peak_nits: u32) -> AddRequest {
    add_request_with_volume(id, mode, peak_nits, None)
}

/// [`add_request`] using an explicit client-calibrated HDR luminance volume when supplied.
///
/// Calibrated peak (`200..=4000` nits), full-frame sustained luminance (`100..=2000` nits,
/// `<= peak`), and black floor (`0..=500` millinits; clamped to at least 1 millinit for the
/// CTA-861.3 EDID block because code 0 means "unknown") populate the virtual display's HDR
/// Static Metadata block directly.
#[cfg(test)]
pub(super) fn add_request_with_volume(
    id: u64,
    mode: (u32, u32, u32),
    peak_nits: u32,
    hdr_volume: Option<butterpollo_media_policy::hdr_calibration::HdrCalibrationVolume>,
) -> AddRequest {
    add_request_with_options(id, mode, peak_nits, hdr_volume, false)
}

/// [`add_request_with_volume`] with optional IddCx 1.11 D3D12 Copy Engine swap-chain opt-in.
pub(super) fn add_request_with_options(
    id: u64,
    mode: (u32, u32, u32),
    peak_nits: u32,
    hdr_volume: Option<butterpollo_media_policy::hdr_calibration::HdrCalibrationVolume>,
    d3d12_swap_chain: bool,
) -> AddRequest {
    let (max_luminance_nits, max_frame_avg_nits, min_luminance_millinits) =
        if let Some(volume) = hdr_volume {
            let v = volume.normalized();
            (
                u32::from(v.peak_nits),
                u32::from(v.max_fall_nits),
                // CTA-861.3 encodes 0 as "unknown"; clamp OLED 0.000-nit calibration to
                // 1 millinit (~0.001 nits) so DXGI sees a non-zero near-black floor instead
                // of falling back to Windows' 0.05-nit default.
                u32::from(v.min_millinits).max(1),
            )
        } else {
            let peak = peak_nits.clamp(400, 2000);
            (peak, peak * 2 / 5, 50)
        };
    let mut flags = ADD_FLAG_EXACT_ID;
    if d3d12_swap_chain {
        flags |= ADD_FLAG_D3D12;
    }
    AddRequest {
        session_id: id,
        width: mode.0,
        height: mode.1,
        refresh_mhz: mode.2,
        preferred_monitor_id: modes::preferred_id(id),
        flags,
        max_luminance_nits,
        max_frame_avg_nits,
        min_luminance_millinits,
    }
}

/// The driver's WUDFHost, opened to duplicate handles into it.
pub struct Remote {
    process: HANDLE,
}
// SAFETY: a process handle is a process-wide token, closed once in Drop.
unsafe impl Send for Remote {}

impl Remote {
    pub fn open(pid: u32) -> Result<Self> {
        // SAFETY: plain FFI; the returned handle is owned and closed in Drop.
        let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, false, pid) }
            .with_context(|| format!("open the display driver's host process {pid}"))?;
        Ok(Self { process })
    }

    /// Duplicate `handle` into the driver's process and return its value there.
    pub fn duplicate(&self, handle: HANDLE) -> Result<u64> {
        let mut remote = HANDLE::default();
        // SAFETY: `handle` is live in this process; `self.process` grants PROCESS_DUP_HANDLE.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                handle,
                self.process,
                &mut remote,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )?;
        }
        Ok(remote.0 as usize as u64)
    }

    /// Close a handle value this process duplicated into the driver's, after the driver
    /// refused it.
    pub fn close(&self, value: u64) {
        // SAFETY: `value` was duplicated into that process by `duplicate` and the driver did
        // not adopt it, so this is its only close; DUPLICATE_CLOSE_SOURCE closes it there.
        unsafe {
            let _ = DuplicateHandle(
                self.process,
                HANDLE(value as usize as *mut _),
                HANDLE::default(),
                std::ptr::null_mut(),
                0,
                false,
                DUPLICATE_CLOSE_SOURCE,
            );
        }
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        // SAFETY: this value owns the process handle and closes it once.
        unsafe {
            let _ = CloseHandle(self.process);
        }
    }
}

/// A monitor this process created on the Rubylight driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Owned {
    pub session_id: u64,
    /// The adapter and target the driver reported.
    pub adapter: (u32, i32),
    pub target: u32,
    /// Where Windows lists the display while it is on, when that is another
    /// adapter and target than the driver's.
    pub listed: Option<((u32, i32), u32)>,
    pub wudf_pid: u32,
    /// One actual monitor registration, unchanged by capture reopen or cloning `Owned`.
    pub registration: u64,
}

static OWNED: Mutex<Vec<Owned>> = Mutex::new(Vec::new());

pub(super) fn register(mut owned: Owned) -> u64 {
    // Called only after a successful ADD, including recreation after a missing lease.
    // The stable client/session id and OS target can both repeat across registrations.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let token = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    owned.registration = token;
    let mut all = crate::lock_unpoisoned(&OWNED);
    all.retain(|o| o.session_id != owned.session_id);
    all.push(owned);
    token
}

/// Windows can list a display under another adapter and target than the
/// driver reported, and under the driver's again after a layout change; a
/// capture finds the display by either.
pub(super) fn rehome(session_id: u64, adapter: (u32, i32), target: u32) {
    if let Some(owned) = crate::lock_unpoisoned(&OWNED)
        .iter_mut()
        .find(|o| o.session_id == session_id)
    {
        owned.listed =
            ((adapter, target) != (owned.adapter, owned.target)).then_some((adapter, target));
    }
}

/// The adapters and targets other sessions' displays go by.
pub(super) fn others(session_id: u64) -> Vec<((u32, i32), u32)> {
    crate::lock_unpoisoned(&OWNED)
        .iter()
        .filter(|o| o.session_id != session_id)
        .flat_map(|o| [(o.adapter, o.target)].into_iter().chain(o.listed))
        .collect()
}

pub(super) fn unregister_registration(registration: u64) {
    if registration != 0 {
        crate::lock_unpoisoned(&OWNED).retain(|o| o.registration != registration);
    }
}

/// Snapshot the live [`Owned`] entry for `registration`, if still registered.
pub(super) fn registered(registration: u64) -> Option<Owned> {
    if registration == 0 {
        return None;
    }
    crate::lock_unpoisoned(&OWNED)
        .iter()
        .find(|o| o.registration == registration)
        .copied()
}

/// Roll back a failed recreation attempt: drop `failed_registration` (if distinct from
/// `previous`) and re-insert `previous` into `OWNED` unless another registration has
/// already claimed its session.
pub(super) fn rollback_registration(failed_registration: u64, previous: Option<Owned>) -> u64 {
    let mut all = crate::lock_unpoisoned(&OWNED);
    let previous_reg = previous.map_or(0, |o| o.registration);
    if failed_registration != 0 && failed_registration != previous_reg {
        all.retain(|o| o.registration != failed_registration);
    }
    if let Some(prev) = previous {
        if !all.iter().any(|o| o.session_id == prev.session_id) {
            all.push(prev);
        }
        return prev.registration;
    }
    0
}

fn find(all: &[Owned], adapter: (u32, i32), target: u32) -> Option<Owned> {
    all.iter()
        .find(|o| {
            (o.adapter == adapter && o.target == target) || o.listed == Some((adapter, target))
        })
        .copied()
}

/// The registered monitor among those shown as `name`. Displays duplicated
/// on one desktop share the name, so the physical one can come first.
fn owned_among(all: &[Owned], monitors: &[Monitor], name: &str) -> Option<Owned> {
    monitors
        .iter()
        .filter(|m| m.display_name.eq_ignore_ascii_case(name))
        .find_map(|m| find(all, (m.adapter.LowPart, m.adapter.HighPart), m.target))
}

/// The Rubylight monitor behind the GDI display `name`, if this process created it.
pub fn owned_display(name: &str) -> Result<Option<Owned>> {
    let listed = basic_monitors()?;
    let all = crate::lock_unpoisoned(&OWNED);
    Ok(owned_among(&all, &listed, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_requests_keep_the_display_identity_and_the_stream_mode() {
        let request = add_request(0x6000_0000_0000_002A, (3840, 2160, 479_960), 4000);
        assert_eq!(request.session_id, 0x6000_0000_0000_002A);
        assert_eq!(
            (request.width, request.height, request.refresh_mhz),
            (3840, 2160, 479_960)
        );
        assert_eq!(request.flags, ADD_FLAG_EXACT_ID);
        assert_eq!(request.max_luminance_nits, 2000);
        assert_eq!(request.max_frame_avg_nits, 800);
        assert_eq!(request.min_luminance_millinits, 50);
        // Same display, same monitor id: Windows keeps its settings across reconnects.
        assert_eq!(
            request.preferred_monitor_id,
            add_request(0x6000_0000_0000_002A, (1280, 720, 60_000), 1000).preferred_monitor_id
        );
        assert!((1..=modes::MAX_MONITOR_ID).contains(&request.preferred_monitor_id));
        assert!(request.validate().is_ok());
        // The encoded request is the driver's IOCTL input byte for byte.
        assert_eq!(AddRequest::decode(&request.encode()), Ok(request));
        assert_eq!(proto::function_of(proto::IOCTL_ADD), 0xB01);
        // D3D12 copy-queue opt-in adds only ADD_FLAG_D3D12 alongside ADD_FLAG_EXACT_ID.
        let d3d12 = add_request_with_options(11, (3840, 2160, 120_000), 1000, None, true);
        assert_eq!(d3d12.flags, ADD_FLAG_EXACT_ID | ADD_FLAG_D3D12);
        assert_eq!(AddRequest::decode(&d3d12.encode()), Ok(d3d12));
    }

    #[test]
    fn the_peak_sets_a_whole_luminance_volume() {
        use rubylight_vdisplay_proto::edid;
        let luminance = |peak| {
            let request = add_request(7, (1920, 1080, 60_000), peak);
            let volume = edid::ClientLuminance {
                max_nits: request.max_luminance_nits,
                max_frame_avg_nits: request.max_frame_avg_nits,
                min_millinits: request.min_luminance_millinits,
            };
            // The HDR Static Metadata block's max, max frame-average and min codes.
            edid::generate(1, volume, None)[140..143].to_vec()
        };
        // The default 1000 nits is the EDID's built-in ~993 / 400 / 0.05 nits.
        assert_eq!(luminance(1000), [0x8A, 0x60, 0x12]);
        for peak in [100, 400, 1500, 4000] {
            let codes = luminance(peak);
            assert!(codes.iter().all(|code| *code != 0), "{peak}: {codes:?}");
            assert!(codes[1] < codes[0], "{peak}: {codes:?}");
        }
    }

    #[test]
    fn calibrated_hdr_volume_populates_edid_peak_fall_and_black_floor() {
        use butterpollo_media_policy::hdr_calibration::HdrCalibrationVolume;
        use rubylight_vdisplay_proto::edid;
        // OLED TV calibrated to 0.000 / 1600 / 300 nits.
        let oled = HdrCalibrationVolume {
            min_millinits: 0,
            peak_nits: 1600,
            max_fall_nits: 300,
        };
        let req = add_request_with_volume(9, (3840, 2160, 120_000), 1000, Some(oled));
        assert_eq!(req.max_luminance_nits, 1600);
        assert_eq!(req.max_frame_avg_nits, 300);
        assert_eq!(req.min_luminance_millinits, 1);
        assert!(req.validate().is_ok());
        let edid_bytes = edid::generate(
            1,
            edid::ClientLuminance {
                max_nits: req.max_luminance_nits,
                max_frame_avg_nits: req.max_frame_avg_nits,
                min_millinits: req.min_luminance_millinits,
            },
            None,
        );
        // Max, MaxFALL, and Min CTA-861.3 codes are all non-zero and ordered.
        assert!(edid_bytes[140] > edid_bytes[141]);
        assert!(edid_bytes[141] > 0);
        assert!(edid_bytes[142] > 0);

        // High-nit mini-LED TV calibrated above 2000 nits preserves full calibrated peak (3500 nits).
        let miniled = HdrCalibrationVolume {
            min_millinits: 25,
            peak_nits: 3500,
            max_fall_nits: 1200,
        };
        let req_hi = add_request_with_volume(10, (3840, 2160, 120_000), 1000, Some(miniled));
        assert_eq!(req_hi.max_luminance_nits, 3500);
        assert_eq!(req_hi.max_frame_avg_nits, 1200);
        assert_eq!(req_hi.min_luminance_millinits, 25);
        assert!(req_hi.validate().is_ok());
    }

    #[test]
    fn capture_finds_only_this_processs_monitor_on_the_exact_path() {
        let a = Owned {
            session_id: 1,
            adapter: (0x1234, 0),
            target: 260,
            wudf_pid: 99,
            listed: None,
            registration: 1,
        };
        let b = Owned {
            session_id: 2,
            adapter: (0x1234, 0),
            target: 261,
            wudf_pid: 99,
            listed: None,
            registration: 2,
        };
        let all = [a, b];
        assert_eq!(find(&all, (0x1234, 0), 261), Some(b));
        assert_eq!(find(&all, (0x1235, 0), 260), None, "another adapter");
        assert_eq!(find(&all, (0x1234, 1), 260), None, "another LUID high part");
        assert_eq!(find(&all, (0x1234, 0), 262), None);
    }

    #[test]
    fn monitor_registration_survives_capture_clones_but_not_recreation() {
        let monitor = Owned {
            session_id: u64::MAX - 17,
            adapter: (0x1234, 0),
            target: u32::MAX - 17,
            wudf_pid: 99,
            listed: None,
            registration: 0,
        };
        let current = || {
            *OWNED
                .lock()
                .unwrap()
                .iter()
                .find(|o| o.session_id == monitor.session_id)
                .unwrap()
        };
        let first_reg = register(monitor);
        let first = current();
        let reopened = current();
        assert_ne!(first.registration, 0);
        assert_eq!(first.registration, first_reg);
        assert_eq!(
            first, reopened,
            "capture reopen reads the same registration"
        );
        // ADD can recreate the same persistent client id, target and driver process.
        // Removing the stale first registration must leave the reconnect's new registration alive.
        let second_reg = register(monitor);
        unregister_registration(first_reg);
        let recreated = current();
        assert_ne!(first.registration, recreated.registration);
        assert_eq!(recreated.registration, second_reg);
        unregister_registration(second_reg);
    }

    #[test]
    fn capture_finds_a_display_windows_listed_under_another_adapter_and_target() {
        let monitor = Owned {
            session_id: u64::MAX - 19,
            adapter: (0x3822_0001, 0),
            target: 258,
            wudf_pid: 99,
            listed: None,
            registration: 0,
        };
        let registration = register(monitor);
        rehome(monitor.session_id, (0x10687, 0), 117_440_770);
        // Another session's registration is left alone.
        rehome(u64::MAX - 20, (1, 0), 1);
        let all = OWNED.lock().unwrap().clone();
        unregister_registration(registration);
        let found = find(&all, (0x10687, 0), 117_440_770).unwrap();
        assert_eq!(found.session_id, monitor.session_id);
        assert_ne!(found.registration, 0);
        assert_eq!(found.wudf_pid, 99);
        // Windows lists it at the driver's pair again while it is off, or after
        // a layout step: the capture still finds it.
        assert_eq!(
            find(&all, (0x3822_0001, 0), 258).map(|o| o.session_id),
            Some(monitor.session_id)
        );
        assert_eq!(find(&all, (1, 0), 1), None);
    }

    #[test]
    fn rehoming_to_the_drivers_own_pair_keeps_one_identity() {
        let monitor = Owned {
            session_id: u64::MAX - 21,
            adapter: (0x3822_0001, 0),
            target: 258,
            wudf_pid: 99,
            listed: None,
            registration: 0,
        };
        let registration = register(monitor);
        rehome(monitor.session_id, (0x10687, 0), 117_440_770);
        let elsewhere = others(u64::MAX - 22);
        rehome(monitor.session_id, (0x3822_0001, 0), 258);
        let back = OWNED
            .lock()
            .unwrap()
            .iter()
            .find(|o| o.session_id == monitor.session_id)
            .copied()
            .unwrap();
        unregister_registration(registration);
        assert!(elsewhere.contains(&((0x3822_0001, 0), 258)));
        assert!(elsewhere.contains(&((0x10687, 0), 117_440_770)));
        assert_eq!(back.listed, None);
    }

    #[test]
    fn a_duplicated_display_is_found_even_when_the_physical_one_is_listed_first() {
        let ours = Owned {
            session_id: 5,
            adapter: (0x3822_0001, 0),
            target: 258,
            wudf_pid: 99,
            listed: Some(((0x10687, 0), 117_440_770)),
            registration: 1,
        };
        let listing = |adapter: u32, target: u32| Monitor {
            target,
            ..crate::display::monitor("m", adapter, false)
        };
        // Both are on desktop source 0 and share its GDI name.
        let monitors = [listing(0x10687, 256), listing(0x10687, 117_440_770)];
        assert_eq!(owned_among(&[ours], &monitors, r"\\.\display1"), Some(ours));
        assert_eq!(owned_among(&[ours], &monitors[..1], r"\\.\DISPLAY1"), None);
        assert_eq!(owned_among(&[ours], &monitors, r"\\.\DISPLAY2"), None);
    }

    #[test]
    fn rollback_registration_restores_displaced_owner_and_preserves_newer_sessions() {
        let original = Owned {
            session_id: u64::MAX - 23,
            adapter: (0x3822_0001, 0),
            target: 258,
            wudf_pid: 99,
            listed: Some(((0x10687, 0), 117_440_770)),
            registration: 0,
        };
        let first_reg = register(original);
        let snapshot = registered(first_reg).expect("original registration present");
        assert_eq!(snapshot.registration, first_reg);

        // Pre-register failure (failed_registration == first_reg): original stays in OWNED.
        assert_eq!(rollback_registration(first_reg, Some(snapshot)), first_reg);
        assert_eq!(registered(first_reg), Some(snapshot));

        // Failed recreation after register() displaced first_reg with second_reg:
        // second_reg must be removed and original (including `listed`) must return to OWNED.
        let second_reg = register(Owned {
            target: 259,
            wudf_pid: 100,
            listed: None,
            ..original
        });
        assert_eq!(registered(first_reg), None);
        assert_eq!(rollback_registration(second_reg, Some(snapshot)), first_reg);
        assert_eq!(registered(second_reg), None);
        assert_eq!(registered(first_reg), Some(snapshot));

        // If a concurrent reconnect already replaced `second_reg` with `third_reg`,
        // rolling back `second_reg` must leave `third_reg` untouched.
        let third_reg = register(Owned {
            target: 260,
            wudf_pid: 101,
            listed: None,
            ..original
        });
        assert_eq!(rollback_registration(second_reg, Some(snapshot)), first_reg);
        assert_eq!(registered(third_reg).map(|o| o.target), Some(260));
        unregister_registration(third_reg);
        assert_eq!(registered(third_reg), None);
    }

    #[test]
    fn rundown_slot_claim_stops_at_max_without_overshoot() {
        let running = AtomicUsize::new(0);
        for expected in 1..=RUNDOWN_MAX {
            assert_eq!(try_claim_rundown_slot(&running), Some(expected));
        }
        assert_eq!(try_claim_rundown_slot(&running), None);
        assert_eq!(running.load(Ordering::Acquire), RUNDOWN_MAX);
    }
}
