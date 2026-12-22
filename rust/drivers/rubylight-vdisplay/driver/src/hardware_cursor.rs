//! Hardware cursor separation for `rubylight-vdisplay`.
//!
//! Only armed when the host opts in via `IOCTL_SET_HARDWARE_CURSOR`; monitors without an
//! attached [`HardwareCursor`] leave DWM's software cursor composited into the swap chain.
//!
//! A dedicated `rlvd-cursor` worker thread owns all `IddCxMonitorSetupHardwareCursor` and
//! `IddCxMonitorQueryHardwareCursor3` (fallback `*2`) calls so cursor shape copies never
//! stall the swap-chain frame push hot path (`rlvd-swapchain`).
//!
//! **No-invisible-cursor invariant:** `cursor::State::Active` is published only after
//! `IddCxMonitorSetupHardwareCursor` succeeds, an initial query succeeds with a valid shape
//! when visible, AND the atomic [`ArmControl`] epoch is unchanged and still wants armed.
//! Mode commits, swap-chain unassignment, setup failure, query/shape failure, or teardown
//! immediately publish `State::Inactive` or `State::Failed` and restore software cursor
//! composition when still attached to a live monitor.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use rubylight_vdisplay_proto::control::SetHardwareCursorRequest;
use rubylight_vdisplay_proto::cursor::{self, Header, ShapeMeta, ShapeType};
use wdk_sys::{NTSTATUS, iddcx};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Memory::{FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile};
use windows::Win32::System::Threading::{
    GetCurrentThread, INFINITE, SetEvent, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    WaitForMultipleObjects,
};

use crate::cursor_arm::{
    ArmControl, ArmSnapshot, CommitDecision, DISARM_CURSOR_MAX_DIM, is_path_inactive_status,
    is_v3_unsupported, needs_initial_shape_refresh,
};
use crate::monitor::Monitor;
use crate::worker::{OwnedHandle, OwnedView};

fn raw_handle(value: u64) -> HANDLE {
    HANDLE(value as usize as *mut core::ffi::c_void)
}

/// Host-delivered handles for one hardware-cursor attachment: shared section view and
/// notification event. Adopted atomically on `IOCTL_SET_HARDWARE_CURSOR` (all or none).
pub struct CursorHandles {
    pub generation: u32,
    pub max_width: u32,
    pub max_height: u32,
    view: OwnedView,
    event: OwnedHandle,
}

impl CursorHandles {
    /// Adopt a validated [`SetHardwareCursorRequest`]'s handles. Maps the full
    /// [`cursor::SECTION_BYTES`] section first; on `Err` no handle is owned or closed here,
    /// so the host closes them remotely.
    pub fn adopt(req: &SetHardwareCursorRequest) -> Result<Self, NTSTATUS> {
        let section = raw_handle(req.section);
        // SAFETY: `section` is a handle value the host duplicated into WUDFHost. A handle
        // that is not a section of at least `SECTION_BYTES` fails and maps nothing.
        let base = unsafe {
            MapViewOfFile(
                section,
                FILE_MAP_READ | FILE_MAP_WRITE,
                0,
                0,
                cursor::SECTION_BYTES,
            )
        };
        if base.Value.is_null() {
            dbglog!("[rlvd] SET_HARDWARE_CURSOR: section did not map; nothing adopted");
            return Err(crate::STATUS_INVALID_PARAMETER);
        }
        // SAFETY: `base` is the single mapping of `section` created above, and the host
        // transferred `section` and `event` with this IOCTL.
        let view = unsafe { OwnedView::from_raw(base.Value, OwnedHandle::from_raw(section)) };
        // SAFETY: transferred with the IOCTL as above.
        let event = unsafe { OwnedHandle::from_raw(raw_handle(req.event)) };
        let handles = Self {
            generation: req.generation,
            max_width: req.max_width,
            max_height: req.max_height,
            view,
            event,
        };
        handles.header().set_state(cursor::State::Inactive);
        Ok(handles)
    }

    /// Release ownership of the duplicated host handles without closing them (used if the
    /// monitor tore down concurrently before install); unmaps our view.
    pub fn into_unowned(self) {
        self.view.into_unowned();
        self.event.into_unowned();
    }

    pub fn header(&self) -> Header<'_> {
        // The view is page-aligned and `SECTION_BYTES` long, holding `HEADER_WORDS` aligned
        // `AtomicU64` words at offset 0.
        #[allow(clippy::cast_ptr_alignment)]
        let words = self.view.base().cast::<AtomicU64>().cast_const();
        // SAFETY: page-aligned mapped view of at least `HEADER_BYTES` living as long as `self`.
        let words = unsafe { core::slice::from_raw_parts(words, cursor::HEADER_WORDS) };
        Header::new(words).expect("mapped cursor header holds HEADER_WORDS words")
    }

    /// Write `bytes` into ping-pong pixel slot `slot` (`0` or `1`). Caller must be the sole
    /// cursor worker and hold the slot in its writing state (`Header::begin_shape_write`).
    fn write_slot_pixels(&self, slot: usize, bytes: &[u8]) {
        assert!(slot < cursor::SHAPE_SLOTS);
        assert!(bytes.len() <= cursor::SLOT_BYTES);
        let offset = cursor::slot_pixel_offset(slot);
        // SAFETY: `self.view` maps page-aligned `cursor::SECTION_BYTES` read-write, `offset`
        // is a multiple of 4096 (8-byte aligned), `offset + cursor::SLOT_BYTES <= SECTION_BYTES`,
        // and atomic stores avoid non-atomic data races with concurrent seqlock readers.
        let words = unsafe {
            #[allow(clippy::cast_ptr_alignment)]
            let ptr = self
                .view
                .base()
                .cast::<u8>()
                .add(offset)
                .cast::<AtomicU64>()
                .cast_const();
            core::slice::from_raw_parts(ptr, cursor::SLOT_DATA_WORDS)
        };
        cursor::write_slot_atomic(words, bytes);
    }

    pub fn signal(&self) {
        // SAFETY: `self.event` is a live owned handle for the lifetime of `self`.
        let _ = unsafe { SetEvent(self.event.as_raw()) };
    }
}

/// Live hardware-cursor worker attached to one [`Monitor`].
pub struct HardwareCursor {
    generation: u32,
    handles: Arc<CursorHandles>,
    arm_ctrl: Arc<ArmControl>,
    rearm_event: Arc<OwnedHandle>,
    stop_event: Arc<OwnedHandle>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl HardwareCursor {
    /// Spawn the monitor's dedicated `rlvd-cursor` worker. Returns `Err(handles)` if internal
    /// events or the thread could not be created (the caller fails the IOCTL without leaking
    /// handles).
    pub fn start(
        monitor: Weak<Monitor>,
        iddcx_event: Arc<OwnedHandle>,
        handles: CursorHandles,
    ) -> Result<Self, CursorHandles> {
        let Some(rearm_event) = OwnedHandle::event(false).map(Arc::new) else {
            return Err(handles);
        };
        let Some(stop_event) = OwnedHandle::event(true).map(Arc::new) else {
            return Err(handles);
        };
        let generation = handles.generation;
        let handles = Arc::new(handles);
        let arm_ctrl = Arc::new(ArmControl::new_armed());

        let worker_handles = Arc::clone(&handles);
        let worker_arm_ctrl = Arc::clone(&arm_ctrl);
        let worker_rearm_ev = Arc::clone(&rearm_event);
        let worker_stop_ev = Arc::clone(&stop_event);
        let thread = std::thread::Builder::new()
            .name("rlvd-cursor".into())
            .spawn(move || {
                run_worker(
                    monitor,
                    iddcx_event,
                    worker_handles,
                    worker_arm_ctrl,
                    worker_rearm_ev,
                    worker_stop_ev,
                );
            });
        match thread {
            Ok(thread) => Ok(Self {
                generation,
                handles,
                arm_ctrl,
                rearm_event,
                stop_event,
                thread: Some(thread),
            }),
            Err(_) => {
                // `handles` has no other strong refs since the thread did not spawn.
                let handles = Arc::try_unwrap(handles)
                    .ok()
                    .expect("unspawned cursor worker holds no handles");
                Err(handles)
            }
        }
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// Immediately cancel arming, publish `State::Inactive`, and wake `rlvd-cursor` so any
    /// in-flight arm attempt cannot overwrite `Inactive` and stray `iddcx_event` signals stop
    /// querying an inactive path.
    pub fn mark_inactive(&self) {
        self.arm_ctrl.mark_inactive();
        self.handles.header().set_state(cursor::State::Inactive);
        // SAFETY: `rearm_event` is an owned event alive for the lifetime of `self`.
        let _ = unsafe { SetEvent(self.rearm_event.as_raw()) };
        self.handles.signal();
    }

    /// Bump epoch, publish `State::Inactive`, and wake `rlvd-cursor` to re-run
    /// `IddCxMonitorSetupHardwareCursor`.
    pub fn request_rearm(&self) {
        self.arm_ctrl.request_rearm();
        self.handles.header().set_state(cursor::State::Inactive);
        // SAFETY: `rearm_event` is an owned event alive for the lifetime of `self`.
        let _ = unsafe { SetEvent(self.rearm_event.as_raw()) };
        self.handles.signal();
    }

    /// Stop the worker thread and recover the adopted handles unclosed (used when a monitor
    /// tore down between worker spawn and installation so the IOCTL can fail cleanly).
    pub fn into_handles(mut self) -> CursorHandles {
        self.arm_ctrl.mark_inactive();
        // SAFETY: `stop_event` is an owned manual-reset event alive for the lifetime of `self`.
        let _ = unsafe { SetEvent(self.stop_event.as_raw()) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.handles.header().set_state(cursor::State::Inactive);
        let handles = Arc::clone(&self.handles);
        drop(self);
        Arc::try_unwrap(handles)
            .ok()
            .expect("joined cursor worker holds no remaining handle references")
    }
}

impl Drop for HardwareCursor {
    fn drop(&mut self) {
        self.arm_ctrl.mark_inactive();
        // SAFETY: `stop_event` is an owned manual-reset event alive for the lifetime of `self`.
        let _ = unsafe { SetEvent(self.stop_event.as_raw()) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.handles.header().set_state(cursor::State::Inactive);
        self.handles.signal();
    }
}

/// Tell IddCx to revert `monitor` to software cursor composition (no alpha, no XOR support)
/// so DWM draws the OS cursor directly into the swap chain again. Never call with any monitor
/// mutex held or during `EvtDeviceD0Exit`.
///
/// Returns `true` only when the monitor is already torn down/unavailable or
/// `IddCxMonitorSetupHardwareCursor` returned a success `NTSTATUS`. When the DDI rejects
/// disarm (e.g. `STATUS_INVALID_PARAMETER = 0xc000000d`), keeps `cursor_ddi_armed = true`
/// and returns `false`.
pub fn disarm_ddi(monitor: &Monitor, iddcx_event: &OwnedHandle) -> bool {
    let Some(_ddi) = monitor.ddi() else {
        monitor.note_cursor_ddi_disarmed();
        return true;
    };
    let Some(object) = monitor.object() else {
        monitor.note_cursor_ddi_disarmed();
        return true;
    };
    // SAFETY: called after IddCx loaded the driver.
    if !unsafe { wdk_iddcx::setup_hardware_cursor_available() } {
        monitor.note_cursor_ddi_disarmed();
        return true;
    }
    let in_args = iddcx::IDARG_IN_SETUP_HWCURSOR {
        CursorInfo: iddcx::IDDCX_CURSOR_CAPS {
            Size: core::mem::size_of::<iddcx::IDDCX_CURSOR_CAPS>() as u32,
            ColorXorCursorSupport: iddcx::IDDCX_XOR_CURSOR_SUPPORT::IDDCX_XOR_CURSOR_SUPPORT_NONE,
            AlphaCursorSupport: 0,
            // Non-zero bounds satisfy IddCx validation (`0` returns `STATUS_INVALID_PARAMETER`
            // and leaves the previous `256x256` caps armed!), while `1x1` + zero alpha/XOR
            // forces all OS cursors (`>= 32x32`) onto DWM software composition (`nightjar#262`).
            MaxX: DISARM_CURSOR_MAX_DIM,
            MaxY: DISARM_CURSOR_MAX_DIM,
        },
        hNewCursorDataAvailable: iddcx_event.as_raw().0,
    };
    // SAFETY: `object` arrived and `_ddi` prevents departure until this call returns;
    // `iddcx_event` lives on `Monitor` past departure.
    let st = unsafe { wdk_iddcx::IddCxMonitorSetupHardwareCursor(object, &in_args) };
    let disarmed = monitor.note_cursor_ddi_disarm_result(st);
    if disarmed {
        dbglog!(
            "[rlvd] hardware cursor disarmed on target {} -> {st:#x}",
            monitor.target_id()
        );
    } else {
        dbglog!(
            "[rlvd] hardware cursor disarm failed on target {} -> {st:#x}; keeping cursor_ddi_armed=true",
            monitor.target_id()
        );
    }
    disarmed
}

struct WorkerState {
    armed_at: Option<ArmSnapshot>,
    use_v3: bool,
    last_shape_id: u32,
    last_x: i32,
    last_y: i32,
    last_pos_valid: bool,
    last_visible: bool,
}

impl WorkerState {
    fn new() -> Self {
        // SAFETY: called after IddCx loaded the driver.
        let use_v3 = unsafe { wdk_iddcx::query_hardware_cursor3_available() };
        Self {
            armed_at: None,
            use_v3,
            last_shape_id: u32::MAX,
            last_x: 0,
            last_y: 0,
            last_pos_valid: false,
            last_visible: true,
        }
    }
}

struct QueryResult {
    is_visible: bool,
    x: i32,
    y: i32,
    shape_updated: bool,
    shape_info: iddcx::IDDCX_CURSOR_SHAPE_INFO,
    position_valid: bool,
    position_id: u32,
    query_version: u32,
    sdr_white_level: u32,
}

fn query_ddi(
    object: iddcx::IDDCX_MONITOR,
    last_shape_id: u32,
    scratch: &mut [u8],
    use_v3: &mut bool,
) -> Result<QueryResult, NTSTATUS> {
    let in_args = iddcx::IDARG_IN_QUERY_HWCURSOR {
        LastShapeId: last_shape_id,
        ShapeBufferSizeInBytes: scratch.len() as u32,
        pShapeBuffer: scratch.as_mut_ptr(),
    };
    if *use_v3 {
        let mut out = iddcx::IDARG_OUT_QUERY_HWCURSOR3::default();
        // SAFETY: caller holds `Monitor::ddi()`, `in_args`/`out` are live locals, and
        // `query_hardware_cursor3_available()` confirmed the slot before `*use_v3` was set.
        let st = unsafe { wdk_iddcx::IddCxMonitorQueryHardwareCursor3(object, &in_args, &mut out) };
        if wdk_iddcx::nt_success(st) {
            return Ok(QueryResult {
                is_visible: out.IsCursorVisible != 0,
                x: out.X,
                y: out.Y,
                shape_updated: out.IsCursorShapeUpdated != 0,
                shape_info: out.CursorShapeInfo,
                position_valid: out.PositionValid != 0,
                position_id: out.PositionId,
                query_version: 3,
                sdr_white_level: out.SdrWhiteLevel,
            });
        }
        if is_v3_unsupported(st) {
            dbglog!("[rlvd] IddCxMonitorQueryHardwareCursor3 returned {st:#x}; falling back to *2");
            *use_v3 = false;
        } else {
            return Err(st);
        }
    }
    // SAFETY: called after IddCx loaded the driver.
    if !unsafe { wdk_iddcx::query_hardware_cursor2_available() } {
        return Err(crate::STATUS_NOT_SUPPORTED);
    }
    let mut out = iddcx::IDARG_OUT_QUERY_HWCURSOR2::default();
    // SAFETY: caller holds `Monitor::ddi()`, `in_args`/`out` are live locals, and
    // `query_hardware_cursor2_available()` confirmed the slot.
    let st = unsafe { wdk_iddcx::IddCxMonitorQueryHardwareCursor2(object, &in_args, &mut out) };
    if !wdk_iddcx::nt_success(st) {
        return Err(st);
    }
    Ok(QueryResult {
        is_visible: out.IsCursorVisible != 0,
        x: out.X,
        y: out.Y,
        shape_updated: out.IsCursorShapeUpdated != 0,
        shape_info: out.CursorShapeInfo,
        position_valid: out.PositionValid != 0,
        position_id: out.PositionId,
        query_version: 2,
        sdr_white_level: 0,
    })
}

fn shape_type_from_iddcx(raw: u32) -> Option<ShapeType> {
    if raw == iddcx::IDDCX_CURSOR_SHAPE_TYPE::IDDCX_CURSOR_SHAPE_TYPE_ALPHA {
        Some(ShapeType::Alpha)
    } else if raw == iddcx::IDDCX_CURSOR_SHAPE_TYPE::IDDCX_CURSOR_SHAPE_TYPE_MASKED_COLOR {
        Some(ShapeType::MaskedColor)
    } else {
        None
    }
}

fn query_and_publish(
    monitor: &Monitor,
    handles: &CursorHandles,
    state: &mut WorkerState,
    scratch: &mut [u8],
) -> Result<bool, NTSTATUS> {
    let Some(_ddi) = monitor.ddi() else {
        return Err(crate::STATUS_NOT_FOUND);
    };
    let Some(object) = monitor.object() else {
        return Err(crate::STATUS_NOT_FOUND);
    };
    let mut res = query_ddi(object, state.last_shape_id, scratch, &mut state.use_v3)?;
    let header = handles.header();
    // If the cursor is visible on our first query and IddCx returned no shape payload yet,
    // force one refresh with a distinct `LastShapeId` (`ShapeId + 1`) regardless of whether
    // `ShapeId` (e.g. `0`) matched `u32::MAX` (`#262`).
    if needs_initial_shape_refresh(res.is_visible, res.shape_updated, header.shape_seq()) {
        let forced_id = res.shape_info.ShapeId.wrapping_add(1);
        res = query_ddi(object, forced_id, scratch, &mut state.use_v3)?;
    }

    if res.is_visible && res.shape_updated {
        let info = res.shape_info;
        let Some(shape_type) = shape_type_from_iddcx(info.CursorType) else {
            dbglog!(
                "[rlvd] hardware cursor shape unsupported type={} ({}x{}); reverting to software cursor",
                info.CursorType,
                info.Width,
                info.Height
            );
            return Err(crate::STATUS_NOT_SUPPORTED);
        };
        let data_bytes = info.Pitch.saturating_mul(info.Height);
        let meta = ShapeMeta {
            seq: header.next_shape_seq(),
            shape_id: info.ShapeId,
            shape_type,
            width: info.Width,
            height: info.Height,
            pitch: info.Pitch,
            data_bytes,
            hotspot_x: info.XHot as i32,
            hotspot_y: info.YHot as i32,
        };
        if !meta.valid(cursor::SLOT_BYTES) || (data_bytes as usize) > scratch.len() {
            dbglog!(
                "[rlvd] hardware cursor shape rejected: type={} {}x{} pitch={} bytes={}; reverting to software cursor",
                info.CursorType,
                info.Width,
                info.Height,
                info.Pitch,
                data_bytes
            );
            return Err(crate::STATUS_INVALID_PARAMETER);
        }
        let slot = header.begin_shape_write(meta.seq);
        handles.write_slot_pixels(slot, &scratch[..data_bytes as usize]);
        header.commit_shape_write(slot, meta);
        state.last_shape_id = info.ShapeId;
    } else if res.is_visible && header.shape_seq() == 0 {
        dbglog!(
            "[rlvd] hardware cursor reported visible with no shape payload; reverting to software cursor"
        );
        return Err(crate::STATUS_INVALID_PARAMETER);
    }

    if res.position_valid {
        state.last_x = res.x;
        state.last_y = res.y;
        state.last_pos_valid = true;
    }
    header.publish_position(
        res.is_visible,
        state.last_pos_valid,
        state.last_x,
        state.last_y,
        res.position_id,
        res.query_version,
        res.sdr_white_level,
    );
    let was_visible = state.last_visible;
    state.last_visible = res.is_visible;
    // Skip waking the host's frame event on hidden-to-hidden mouse-look queries (1000-4000 Hz
    // gaming mice) when nothing visible changed.
    let should_signal = res.is_visible || was_visible || res.shape_updated;
    Ok(should_signal)
}

fn sync_arm(
    monitor: &Monitor,
    iddcx_event: &OwnedHandle,
    handles: &CursorHandles,
    arm_ctrl: &ArmControl,
    state: &mut WorkerState,
    scratch: &mut [u8],
) {
    let header = handles.header();
    loop {
        state.armed_at = None;
        monitor
            .stats
            .hardware_cursor_active
            .store(false, Ordering::Release);
        header.set_state(cursor::State::Inactive);

        let snap = arm_ctrl.snapshot();
        if !snap.want_armed() || monitor.is_gone() {
            handles.signal();
            return;
        }

        // SAFETY: called after IddCx loaded the driver.
        let setup_ok = unsafe { wdk_iddcx::setup_hardware_cursor_available() };
        // SAFETY: called after IddCx loaded the driver.
        let query_ok = state.use_v3 || unsafe { wdk_iddcx::query_hardware_cursor2_available() };
        if !setup_ok || !query_ok {
            dbglog!(
                "[rlvd] hardware cursor DDI unavailable (setup={setup_ok} query={query_ok}); leaving software cursor"
            );
            header.set_state(cursor::State::Failed(crate::STATUS_NOT_SUPPORTED as u32));
            handles.signal();
            return;
        }

        let setup_status = {
            let Some(_ddi) = monitor.ddi() else {
                header.set_state(cursor::State::Inactive);
                handles.signal();
                return;
            };
            let Some(object) = monitor.object() else {
                header.set_state(cursor::State::Inactive);
                handles.signal();
                return;
            };
            let in_args = iddcx::IDARG_IN_SETUP_HWCURSOR {
                CursorInfo: iddcx::IDDCX_CURSOR_CAPS {
                    Size: core::mem::size_of::<iddcx::IDDCX_CURSOR_CAPS>() as u32,
                    ColorXorCursorSupport:
                        iddcx::IDDCX_XOR_CURSOR_SUPPORT::IDDCX_XOR_CURSOR_SUPPORT_FULL,
                    AlphaCursorSupport: 1,
                    MaxX: handles.max_width,
                    MaxY: handles.max_height,
                },
                hNewCursorDataAvailable: iddcx_event.as_raw().0,
            };
            // SAFETY: `object` arrived, `_ddi` prevents departure until return, and
            // `iddcx_event` outlives the monitor.
            unsafe { wdk_iddcx::IddCxMonitorSetupHardwareCursor(object, &in_args) }
        };

        if !wdk_iddcx::nt_success(setup_status) {
            dbglog!(
                "[rlvd] IddCxMonitorSetupHardwareCursor(target={}) failed: {setup_status:#x}",
                monitor.target_id()
            );
            if is_path_inactive_status(setup_status) || !monitor.has_swap_chain() {
                header.set_state(cursor::State::Inactive);
            } else {
                header.set_state(cursor::State::Failed(setup_status as u32));
            }
            handles.signal();
            return;
        }
        monitor.note_cursor_ddi_armed(handles.generation);

        // Force an immediate read of the current cursor state before publishing Active.
        state.last_shape_id = u32::MAX;
        if let Err(st) = query_and_publish(monitor, handles, state, scratch) {
            if is_path_inactive_status(st) || !arm_ctrl.matches_active(snap) {
                dbglog!(
                    "[rlvd] initial hardware cursor query interrupted on inactive path ({st:#x})"
                );
                if !is_path_inactive_status(st) && !monitor.is_gone() {
                    let _ = disarm_ddi(monitor, iddcx_event);
                }
                header.set_state(cursor::State::Inactive);
            } else {
                dbglog!(
                    "[rlvd] initial hardware cursor query failed ({st:#x}); reverting to software cursor"
                );
                let _ = disarm_ddi(monitor, iddcx_event);
                header.set_state(cursor::State::Failed(st as u32));
            }
            handles.signal();
            return;
        }

        match arm_ctrl.commit_decision(snap, monitor.is_gone()) {
            CommitDecision::Activate => {
                state.armed_at = Some(snap);
                monitor
                    .stats
                    .hardware_cursor_active
                    .store(true, Ordering::Release);
                header.set_state(cursor::State::Active);
                handles.signal();
                dbglog!(
                    "[rlvd] hardware cursor armed on target {} ({}x{}, query v{})",
                    monitor.target_id(),
                    handles.max_width,
                    handles.max_height,
                    if state.use_v3 { 3 } else { 2 }
                );
                return;
            }
            CommitDecision::Retry => {
                // Another active mode commit or swap-chain assign landed while we were
                // arming; loop immediately to re-arm against the newest epoch.
                continue;
            }
            CommitDecision::StayInactive => {
                // `mark_inactive` or teardown ran while arming was in flight: keep Inactive
                // and disarm software cursor if the monitor is still alive.
                if !monitor.is_gone() {
                    let _ = disarm_ddi(monitor, iddcx_event);
                }
                header.set_state(cursor::State::Inactive);
                handles.signal();
                return;
            }
        }
    }
}

fn run_worker(
    monitor: Weak<Monitor>,
    iddcx_event: Arc<OwnedHandle>,
    handles: Arc<CursorHandles>,
    arm_ctrl: Arc<ArmControl>,
    rearm_event: Arc<OwnedHandle>,
    stop_event: Arc<OwnedHandle>,
) {
    // SAFETY: `GetCurrentThread()` is the live cursor worker thread.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    let mut state = WorkerState::new();
    let mut scratch = vec![0u8; cursor::SLOT_BYTES];
    let wait_handles: [HANDLE; 3] = [
        stop_event.as_raw(),
        rearm_event.as_raw(),
        iddcx_event.as_raw(),
    ];

    // Arm immediately if a swap chain/path is already active when the host attaches.
    if let Some(m) = monitor.upgrade() {
        sync_arm(
            &m,
            &iddcx_event,
            &handles,
            &arm_ctrl,
            &mut state,
            &mut scratch,
        );
    }

    loop {
        // SAFETY: all three handles are owned by `Arc<OwnedHandle>` values held by this frame
        // for the entire duration of the wait.
        let waited = unsafe { WaitForMultipleObjects(&wait_handles, false, INFINITE) };
        if waited == WAIT_OBJECT_0 {
            break;
        }
        let Some(m) = monitor.upgrade() else {
            break;
        };
        if waited.0 == WAIT_OBJECT_0.0 + 1 {
            sync_arm(
                &m,
                &iddcx_event,
                &handles,
                &arm_ctrl,
                &mut state,
                &mut scratch,
            );
        } else if waited.0 == WAIT_OBJECT_0.0 + 2 {
            let Some(armed_at) = state.armed_at else {
                continue;
            };
            if !arm_ctrl.matches_active(armed_at) {
                state.armed_at = None;
                m.stats
                    .hardware_cursor_active
                    .store(false, Ordering::Release);
                handles.header().set_state(cursor::State::Inactive);
                continue;
            }
            match query_and_publish(&m, &handles, &mut state, &mut scratch) {
                Ok(should_signal) => {
                    if arm_ctrl.matches_active(armed_at) {
                        if should_signal {
                            handles.signal();
                        }
                    } else {
                        state.armed_at = None;
                        m.stats
                            .hardware_cursor_active
                            .store(false, Ordering::Release);
                        handles.header().set_state(cursor::State::Inactive);
                    }
                }
                Err(st) => {
                    state.armed_at = None;
                    m.stats
                        .hardware_cursor_active
                        .store(false, Ordering::Release);
                    if is_path_inactive_status(st) || !arm_ctrl.matches_active(armed_at) {
                        dbglog!("[rlvd] hardware cursor query stopped on inactive path ({st:#x})");
                        handles.header().set_state(cursor::State::Inactive);
                    } else {
                        dbglog!(
                            "[rlvd] hardware cursor query failed ({st:#x}); reverting to software cursor"
                        );
                        let _ = disarm_ddi(&m, &iddcx_event);
                        handles.header().set_state(cursor::State::Failed(st as u32));
                    }
                    handles.signal();
                }
            }
        } else {
            dbglog!(
                "[rlvd] hardware cursor wait failed ({:#x}); reverting to software cursor",
                waited.0
            );
            let _ = disarm_ddi(&m, &iddcx_event);
            handles.header().set_state(cursor::State::Failed(
                crate::STATUS_INVALID_PARAMETER as u32,
            ));
            handles.signal();
            break;
        }
    }
}
