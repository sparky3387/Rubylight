//! The swap-chain worker: one thread per assignment that drains the IddCx swap chain (so the
//! virtual monitor stays a live display) and pushes each composed frame into the monitor's
//! frame ring.
//!
//! From punktfunk's pf-vdisplay `swap_chain_processor.rs` by Enrico Bühler (unom), MIT OR
//! Apache-2.0, with the encode pool replaced by [`OpenRing12`] / [`OpenRing11`].
//!
//! Dual-mode:
//! - On IddCx 1.11 (`DeviceBackend::D3d12`), binds the `ID3D12Device` with
//!   `IddCxSwapChainSetDevice2` and copies `pD3D12Surface` on a dedicated
//!   `D3D12_COMMAND_LIST_TYPE_COPY` queue (`Copier`, `GLOBAL_REALTIME` with `HIGH` fallback),
//!   avoiding all 3D graphics queue contention with GPU-saturating games.
//! - On IddCx 1.10 (`DeviceBackend::D3d11`), binds `IDXGIDevice` with `IddCxSwapChainSetDevice`
//!   and passes the exact 1.10 `IDARG_IN_RELEASEANDACQUIREBUFFER2` prefix size.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use rubylight_vdisplay_proto::ring;
use wdk_sys::iddcx::{
    IDARG_IN_RELEASEANDACQUIREBUFFER2, IDARG_IN_SETREALTIMEGPUPRIORITY,
    IDARG_IN_SWAPCHAINSETDEVICE, IDARG_IN_SWAPCHAINSETDEVICE2,
    IDARG_IN_SWAPCHAINSETDEVICE2__bindgen_ty_1, IDARG_OUT_RELEASEANDACQUIREBUFFER2,
    IDDCX_METADATA2_VALID_FLAGS, IDDCX_SWAPCHAIN, IDDCX_SWAPCHAIN_DEVICE_TYPE,
};
use wdk_sys::{HANDLE, NTSTATUS, WDFOBJECT, call_unsafe_wdf_function_binding};
use windows::Win32::Foundation::{HANDLE as WHANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11DeviceContext, ID3D11Query,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON,
    D3D12_TEXTURE_LAYOUT_UNKNOWN, ID3D12Device, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIResource};
use windows::Win32::System::Threading::{SetEvent, WaitForMultipleObjects, WaitForSingleObject};
use windows::core::Interface;

use crate::copier::Copier;
use crate::direct_3d_device::{DeviceBackend, Direct3DDevice};
use crate::frame_retry::{BurstPacer, PendingFrame, RetainedSnapshotPolicy, burst_min_interval};
use crate::frame_ring::{Frame, OpenRing11, OpenRing12, Pushed, RingHandles, qpc_now, shape12};
use crate::monitor::Monitor;
use crate::worker::{Mmcss, OwnedHandle, Sendable, wait_pace};

/// `E_PENDING`: the swap chain is valid but DWM composed nothing new.
const E_PENDING: u32 = 0x8000_000A;
/// Idle wait. Rings and stops arrive on the wake event; the timeout only keeps the ring's
/// heartbeat ticking over a desktop that composes nothing, so the host can tell an idle
/// desktop from a stalled worker.
const IDLE_WAIT_MS: u32 = 125;

fn hr_success(hr: NTSTATUS) -> bool {
    hr >= 0
}

/// Whether the swap-chain worker should request realtime GPU priority.
/// Realtime GPU priority (`IddCxSetRealtimeGPUPriority` / D3D12 `GLOBAL_REALTIME` copy queue)
/// is kept on AMD adapters and avoided on NVIDIA/other adapters where realtime preemption under
/// Windows HAGS can starve 3D game rendering (#249).
fn use_rt_gpu(rt_enabled: bool, is_amd: bool) -> bool {
    rt_enabled && is_amd
}

/// Raise the swap chain's processing queue/device to realtime GPU priority (default on), so a
/// GPU-saturating game does not starve the copy every frame depends on. `RLVD_NO_RT_GPU`
/// (any value, then a device restart) turns it off.
fn rt_gpu_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::log::knob("RLVD_NO_RT_GPU").is_none())
}

/// Pace sustained over-rate swap-chain bursts (quarantined: default off). `RLVD_BURST_PACE=1`
/// opts in; `RLVD_NO_BURST_PACE` overrides and forces it off.
fn burst_pace_from_knobs(opt_in: Option<&str>, opt_out: Option<&str>) -> bool {
    if opt_out.is_some() {
        return false;
    }
    opt_in.is_some_and(|v| {
        !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no" | "off"
        )
    })
}

fn burst_pace_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        burst_pace_from_knobs(
            crate::log::knob("RLVD_BURST_PACE").as_deref(),
            crate::log::knob("RLVD_NO_BURST_PACE").as_deref(),
        )
    })
}

pub struct SwapChainProcessor {
    terminate: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    /// Auto-reset event that ends the worker's idle wait. Closes as a field after `Drop`
    /// joined the worker, so [`Self::wake`] never signals a closed handle.
    wake: Option<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}

struct RunningGuard(Arc<AtomicBool>);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl SwapChainProcessor {
    pub fn new() -> Self {
        let wake = OwnedHandle::event(false);
        if wake.is_none() {
            dbglog!("[rlvd] swap-chain: wake event creation failed; timeout-only idle wait");
        }
        Self {
            terminate: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(false)),
            wake,
            thread: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub fn wake(&self) {
        if let Some(h) = &self.wake {
            // SAFETY: our own event, closed only after `Drop` joined the worker.
            let _ = unsafe { SetEvent(h.as_raw()) };
        }
    }

    /// Start the worker for a fresh assignment. It owns `swap_chain` and deletes it before
    /// returning; `monitor` is a weak link, so the worker never keeps its monitor alive.
    pub fn run(
        &mut self,
        swap_chain: IDDCX_SWAPCHAIN,
        device: Arc<Direct3DDevice>,
        available_buffer_event: HANDLE,
        monitor: Weak<Monitor>,
    ) {
        let wake = self.wake.as_ref().map(|h| Sendable(h.as_raw()));
        let available_buffer_event = Sendable(available_buffer_event);
        let swap_chain = Sendable(swap_chain);
        let terminate = self.terminate.clone();
        let running = self.running.clone();
        running.store(true, Ordering::Release);
        let target_id = monitor.upgrade().map_or(0, |m| m.target_id());
        let sc_raw = swap_chain.0;
        let spawned = thread::Builder::new()
            .name("rlvd-swapchain".into())
            .spawn(move || {
                let _running = RunningGuard(running);
                let swap_chain = swap_chain;
                let wake = wake;
                let available_buffer_event = available_buffer_event;
                let _mmcss = Mmcss::distribution("swap-chain");
                match &device.backend {
                    DeviceBackend::D3d12(d3d12) => Self::run_d3d12(
                        swap_chain.0,
                        &device,
                        d3d12,
                        (wake.map(|w| w.0), available_buffer_event.0),
                        &terminate,
                        &monitor,
                        target_id,
                    ),
                    DeviceBackend::D3d11 {
                        device: d3d11,
                        context,
                    } => Self::run_d3d11(
                        swap_chain.0,
                        &device,
                        d3d11,
                        context,
                        (wake.map(|w| w.0), available_buffer_event.0),
                        &terminate,
                        &monitor,
                        target_id,
                    ),
                }
                dbglog!(
                    "[rlvd] swap-chain worker done (target={target_id}); deleting the swap chain"
                );
                // SAFETY: the live swap chain this worker owns; the drain loop has exited.
                unsafe {
                    call_unsafe_wdf_function_binding!(WdfObjectDelete, swap_chain.0 as WDFOBJECT);
                }
            });
        match spawned {
            Ok(join_handle) => self.thread = Some(join_handle),
            Err(e) => {
                self.running.store(false, Ordering::Release);
                dbglog!("[rlvd] swap-chain worker did not start: {e}; deleting the swap chain");
                // SAFETY: the worker never ran, so this is the only reference to `sc_raw`.
                unsafe {
                    call_unsafe_wdf_function_binding!(WdfObjectDelete, sc_raw as WDFOBJECT);
                }
            }
        }
    }

    /// IddCx 1.11 D3D12 Copy Engine swap-chain drain loop.
    fn run_d3d12(
        swap_chain: IDDCX_SWAPCHAIN,
        device: &Arc<Direct3DDevice>,
        d3d12: &ID3D12Device,
        events: (Option<WHANDLE>, HANDLE),
        terminate: &AtomicBool,
        monitor: &Weak<Monitor>,
        target_id: u32,
    ) {
        let (wake, available_buffer_event) = events;
        let mut copier = match Copier::new(d3d12, use_rt_gpu(rt_gpu_enabled(), device.is_amd())) {
            Ok(c) => c,
            Err(e) => {
                dbglog!(
                    "[rlvd] swap-chain (D3D12): Copier::new failed ({e:?}, target={target_id})"
                );
                return;
            }
        };
        let set_device = IDARG_IN_SWAPCHAINSETDEVICE2 {
            Type: IDDCX_SWAPCHAIN_DEVICE_TYPE::IDDCX_SWAPCHAIN_DEVICE_TYPE_D3D12,
            Device: IDARG_IN_SWAPCHAINSETDEVICE2__bindgen_ty_1 {
                pD3d12Device: d3d12.as_raw().cast(),
            },
        };
        // SAFETY: `swap_chain` is live, `IddCxSwapChainSetDevice2` availability was verified in
        // `DriverEntry`, and `set_device` points at local storage.
        let hr = unsafe { wdk_iddcx::IddCxSwapChainSetDevice2(swap_chain, &set_device) };
        if !hr_success(hr) {
            dbglog!(
                "[rlvd] swap-chain (D3D12): SetDevice2 failed ({hr:#x}, target={target_id}); waiting for a fresh swap chain"
            );
            return;
        }

        let burst_pace = burst_pace_enabled();
        let pace_timer = if burst_pace {
            let timer = OwnedHandle::high_res_timer();
            dbglog!(
                "[rlvd] swap-chain (D3D12): burst pacing enabled via RLVD_BURST_PACE (high_res_timer={}, target={target_id})",
                timer.is_some()
            );
            timer
        } else {
            None
        };

        let Some(worker_guard) = WorkerRingGuard::enter(monitor) else {
            return;
        };
        let worker_id = worker_guard.worker_id;
        let mut rings = RingState12::default();
        let mut pacer = BurstPacer::default();
        let mut logged_frame = false;

        loop {
            if terminate.load(Ordering::Relaxed) {
                break;
            }
            // Live query, not only the cached flag: an idle worker must notice a removed
            // adapter itself instead of freezing on a heartbeat-alive header while the
            // device is gone (#263).
            if !device.is_alive() {
                dbglog!(
                    "[rlvd] swap-chain (D3D12): device epoch {} {} (target={target_id}); exiting for reassignment",
                    device.epoch(),
                    if device.is_hardware_removed() {
                        "removed"
                    } else {
                        "retired"
                    }
                );
                break;
            }
            let Some(owner) = monitor.upgrade() else {
                break;
            };
            if rings.refresh(&owner, device, d3d12, &mut copier, worker_id) {
                pacer.on_idle();
            }
            drop(owner);
            if device.is_retired() {
                break;
            }
            rings.beat();

            let mut in_args = IDARG_IN_RELEASEANDACQUIREBUFFER2::default();
            #[allow(clippy::cast_possible_truncation)]
            {
                in_args.Size = size_of::<IDARG_IN_RELEASEANDACQUIREBUFFER2>() as u32;
            }
            in_args.AcquireSystemMemoryBuffer = 0;
            in_args.pD3D12CommandQueue = copier.queue().as_raw().cast();
            let mut buffer = IDARG_OUT_RELEASEANDACQUIREBUFFER2::default();
            // SAFETY: `swap_chain` is live, in/out point at local storage, and `copier.queue()`
            // outlives every acquire of this worker.
            let hr: NTSTATUS = unsafe {
                wdk_iddcx::IddCxSwapChainReleaseAndAcquireBuffer2(
                    swap_chain,
                    &mut in_args,
                    &mut buffer,
                )
            };

            if (hr as u32) == E_PENDING {
                // Release completed copy-list references (including DWM swap-chain surfaces)
                // before idling so idle desktops do not pin swap-chain buffers indefinitely.
                copier.release_completed();
                let Some(owner) = monitor.upgrade() else {
                    break;
                };
                if rings.retry(&owner, device, d3d12, &mut copier) {
                    break;
                }
                let wait_ms = rings.wait_ms();
                drop(owner);
                let surface = WHANDLE(available_buffer_event.cast());
                // SAFETY: `surface` is live for this assignment; `w` outlives this thread.
                let waited = unsafe {
                    match wake {
                        Some(w) => WaitForMultipleObjects(&[w, surface], false, wait_ms),
                        None => WaitForSingleObject(surface, wait_ms),
                    }
                };
                if waited == WAIT_OBJECT_0
                    || waited == WAIT_TIMEOUT
                    || waited.0 == WAIT_OBJECT_0.0 + 1
                {
                    continue;
                }
                dbglog!(
                    "[rlvd] swap-chain (D3D12): idle wait -> {:#x} (target={target_id}); exiting",
                    waited.0
                );
                break;
            } else if hr_success(hr) {
                let acquire_at = Instant::now();
                let meta = &buffer.MetaData;
                let frame = Frame {
                    present_qpc: meta.PresentDisplayQPCTime,
                    acquire_qpc: qpc_now(),
                    frame_number: u64::from(meta.PresentationFrameNumber),
                };
                let dxgi = meta.pSurface as *mut core::ffi::c_void;
                // SAFETY: non-null `pSurface` carries an acquire reference adopted once.
                let dxgi = (!dxgi.is_null()).then(|| unsafe { IDXGIResource::from_raw(dxgi) });
                let d3d12_flag =
                    IDDCX_METADATA2_VALID_FLAGS::IDDCX_METADATA2_VALID_FLAGS_D3D12_SURFACE;
                let raw = meta.pD3D12Surface as *mut core::ffi::c_void;
                let surface = (meta.ValidFlags & d3d12_flag != 0 && !raw.is_null())
                    // SAFETY: non-null `pD3D12Surface` with D3D12_SURFACE flag carries one reference.
                    .then(|| unsafe { ID3D12Resource::from_raw(raw) });
                if !logged_frame {
                    dbglog!(
                        "[rlvd] swap-chain (D3D12): first frame acquired (target={target_id}, d3d12={}, dxgi={})",
                        surface.is_some(),
                        dxgi.is_some()
                    );
                    logged_frame = true;
                }
                drop(dxgi);
                let mut lost = false;
                if let Some(surface) = &surface
                    && let Some(owner) = monitor.upgrade()
                {
                    lost = rings.push(
                        &owner,
                        device,
                        d3d12,
                        &mut copier,
                        surface,
                        frame,
                        acquire_at,
                    );
                }
                // Release the acquired COM reference before FinishedProcessingFrame.
                drop(surface);
                // SAFETY: `swap_chain` is live.
                let hr = unsafe { wdk_iddcx::IddCxSwapChainFinishedProcessingFrame(swap_chain) };
                if !hr_success(hr) || lost {
                    break;
                }
                if burst_pace && !terminate.load(Ordering::Relaxed) {
                    let (active_consumer, rate_mhz) = if rings.is_open() {
                        (true, rings.stream_rate_mhz())
                    } else {
                        (false, 0)
                    };
                    let min_interval = burst_min_interval(active_consumer, rate_mhz);
                    let wait = pacer.on_frame(acquire_at, Instant::now(), min_interval);
                    if !wait.is_zero() {
                        // SAFETY: `wake` outlives this thread.
                        unsafe { wait_pace(wake, pace_timer.as_ref(), wait) };
                    }
                }
            } else {
                break;
            }
        }
        rings.teardown(device, d3d12, copier);
        drop(worker_guard);
    }

    /// IddCx 1.10 D3D11 fallback swap-chain drain loop.
    #[allow(clippy::too_many_arguments)]
    fn run_d3d11(
        swap_chain: IDDCX_SWAPCHAIN,
        device: &Arc<Direct3DDevice>,
        d3d11: &ID3D11Device,
        context: &ID3D11DeviceContext,
        events: (Option<WHANDLE>, HANDLE),
        terminate: &AtomicBool,
        monitor: &Weak<Monitor>,
        target_id: u32,
    ) {
        let (wake, available_buffer_event) = events;
        let dxgi_device = match d3d11.cast::<IDXGIDevice>() {
            Ok(d) => d,
            Err(e) => {
                dbglog!("[rlvd] swap-chain (D3D11): ID3D11Device is not an IDXGIDevice: {e:?}");
                return;
            }
        };
        let set_device = IDARG_IN_SWAPCHAINSETDEVICE {
            pDevice: dxgi_device.as_raw().cast(),
        };
        // SAFETY: the swap chain is live; `set_device` points at local storage.
        let hr = unsafe { wdk_iddcx::IddCxSwapChainSetDevice(swap_chain, &set_device) };
        if !hr_success(hr) {
            dbglog!(
                "[rlvd] swap-chain (D3D11): SetDevice failed ({hr:#x}, target={target_id}); waiting for a fresh swap chain"
            );
            return;
        }
        if use_rt_gpu(rt_gpu_enabled(), device.is_amd()) {
            let rt = IDARG_IN_SETREALTIMEGPUPRIORITY {
                pDevice: dxgi_device.as_raw().cast(),
            };
            // SAFETY: the bound swap chain and its device, alive across the synchronous call.
            let hr = unsafe { wdk_iddcx::IddCxSetRealtimeGPUPriority(swap_chain, &rt) };
            dbglog!(
                "[rlvd] swap-chain (D3D11): realtime GPU priority -> {hr:#x} (target={target_id}; RLVD_NO_RT_GPU disables)"
            );
        } else if rt_gpu_enabled() {
            dbglog!(
                "[rlvd] swap-chain (D3D11): skipping realtime GPU priority on non-AMD adapter {:#x} (target={target_id})",
                device.vendor_id()
            );
        }
        drop(dxgi_device);

        // On IddCx 1.10 OSes, pass the exact 1.10 prefix size of `IDARG_IN_RELEASEANDACQUIREBUFFER2`
        // (excluding the trailing 1.11 `pD3D12CommandQueue` field).
        // SAFETY: IddCx loaded the driver.
        let acquire_in_size = if unsafe { wdk_iddcx::client_newer_than_framework() } {
            core::mem::offset_of!(IDARG_IN_RELEASEANDACQUIREBUFFER2, pD3D12CommandQueue) as u32
        } else {
            size_of::<IDARG_IN_RELEASEANDACQUIREBUFFER2>() as u32
        };

        let burst_pace = burst_pace_enabled();
        let pace_timer = if burst_pace {
            let timer = OwnedHandle::high_res_timer();
            dbglog!(
                "[rlvd] swap-chain (D3D11): burst pacing enabled via RLVD_BURST_PACE (high_res_timer={}, target={target_id})",
                timer.is_some()
            );
            timer
        } else {
            None
        };

        let Some(worker_guard) = WorkerRingGuard::enter(monitor) else {
            return;
        };
        let worker_id = worker_guard.worker_id;
        let mut rings = RingState11::default();
        let mut pacer = BurstPacer::default();
        let mut logged_frame = false;

        loop {
            if terminate.load(Ordering::Relaxed) {
                break;
            }
            // Live query, not only the cached flag: an idle worker must notice a removed
            // adapter itself instead of freezing on a heartbeat-alive header while the
            // device is gone (#263).
            if !device.is_alive() {
                dbglog!(
                    "[rlvd] swap-chain (D3D11): device epoch {} {} (target={target_id}); exiting for reassignment",
                    device.epoch(),
                    if device.is_hardware_removed() {
                        "removed"
                    } else {
                        "retired"
                    }
                );
                break;
            }
            let Some(owner) = monitor.upgrade() else {
                break;
            };
            if rings.refresh(&owner, device, d3d11, context, worker_id) {
                pacer.on_idle();
            }
            drop(owner);
            if device.is_retired() {
                break;
            }
            rings.beat();

            let mut in_args = IDARG_IN_RELEASEANDACQUIREBUFFER2 {
                Size: acquire_in_size,
                AcquireSystemMemoryBuffer: 0,
                ..Default::default()
            };
            let mut buffer = IDARG_OUT_RELEASEANDACQUIREBUFFER2::default();
            // SAFETY: the swap chain is live; in/out point at local storage.
            let hr: NTSTATUS = unsafe {
                wdk_iddcx::IddCxSwapChainReleaseAndAcquireBuffer2(
                    swap_chain,
                    &mut in_args,
                    &mut buffer,
                )
            };

            if (hr as u32) == E_PENDING {
                let Some(owner) = monitor.upgrade() else {
                    break;
                };
                if rings.retry(&owner, device, d3d11, context) {
                    break;
                }
                let wait_ms = rings.wait_ms();
                drop(owner);
                let surface = WHANDLE(available_buffer_event.cast());
                // SAFETY: `surface` is live for this assignment; `w` outlives this thread.
                let waited = unsafe {
                    match wake {
                        Some(w) => WaitForMultipleObjects(&[w, surface], false, wait_ms),
                        None => WaitForSingleObject(surface, wait_ms),
                    }
                };
                if waited == WAIT_OBJECT_0
                    || waited == WAIT_TIMEOUT
                    || waited.0 == WAIT_OBJECT_0.0 + 1
                {
                    continue;
                }
                dbglog!(
                    "[rlvd] swap-chain (D3D11): idle wait -> {:#x} (target={target_id}); exiting",
                    waited.0
                );
                break;
            } else if hr_success(hr) {
                let acquire_at = Instant::now();
                let frame = Frame {
                    present_qpc: buffer.MetaData.PresentDisplayQPCTime,
                    acquire_qpc: qpc_now(),
                    frame_number: u64::from(buffer.MetaData.PresentationFrameNumber),
                };
                if !logged_frame {
                    dbglog!("[rlvd] swap-chain (D3D11): first frame acquired (target={target_id})");
                    logged_frame = true;
                }
                let mut lost = false;
                let raw = buffer.MetaData.pSurface as *mut core::ffi::c_void;
                if !raw.is_null() {
                    // SAFETY: `raw` is the live surface IddCx handed over with one reference.
                    let res = unsafe { IDXGIResource::from_raw(raw) };
                    if let Ok(tex) = res.cast::<ID3D11Texture2D>()
                        && let Some(owner) = monitor.upgrade()
                    {
                        lost = rings.push(&owner, device, d3d11, context, &tex, frame, acquire_at);
                    }
                }
                // SAFETY: the swap chain is live.
                let hr = unsafe { wdk_iddcx::IddCxSwapChainFinishedProcessingFrame(swap_chain) };
                if !hr_success(hr) || lost {
                    break;
                }
                if burst_pace && !terminate.load(Ordering::Relaxed) {
                    let (active_consumer, rate_mhz) = if rings.is_open() {
                        (true, rings.stream_rate_mhz())
                    } else {
                        (false, 0)
                    };
                    let min_interval = burst_min_interval(active_consumer, rate_mhz);
                    let wait = pacer.on_frame(acquire_at, Instant::now(), min_interval);
                    if !wait.is_zero() {
                        // SAFETY: `wake` outlives this thread.
                        unsafe { wait_pace(wake, pace_timer.as_ref(), wait) };
                    }
                }
            } else {
                break;
            }
        }
        rings.teardown(device);
        drop(worker_guard);
    }
}

impl Drop for SwapChainProcessor {
    fn drop(&mut self) {
        if let Some(handle) = self.thread.take() {
            self.terminate.store(true, Ordering::Relaxed);
            self.wake();
            let _ = handle.join();
        }
    }
}

/// Tracks one swap-chain worker's presence in `Monitor`'s ring-clear handoff.
struct WorkerRingGuard {
    monitor: Weak<Monitor>,
    worker_id: u64,
}

impl WorkerRingGuard {
    fn enter(monitor: &Weak<Monitor>) -> Option<Self> {
        let owner = monitor.upgrade()?;
        let worker_id = owner.enter_ring_worker();
        Some(Self {
            monitor: monitor.clone(),
            worker_id,
        })
    }
}

impl Drop for WorkerRingGuard {
    fn drop(&mut self) {
        if let Some(owner) = self.monitor.upgrade() {
            owner.exit_ring_worker(self.worker_id);
        }
    }
}

// ---------------------------------------------------------------------------
// D3D12 worker ring & retained state
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RingState12 {
    seen: Option<u64>,
    handles: Option<Arc<RingHandles>>,
    open: Option<OpenRing12>,
    retained: Retained12,
    /// Set when `close_open_ring` already spent its bounded drain budget without completing.
    drain_failed: bool,
}

#[derive(Default)]
struct Retained12 {
    texture: Option<(ID3D12Resource, D3D12_RESOURCE_DESC)>,
    pending: PendingFrame,
    last_published: Option<Instant>,
    last_retained: Option<Instant>,
}

impl Retained12 {
    fn matches_shape(&self, desc: &D3D12_RESOURCE_DESC) -> bool {
        self.texture
            .as_ref()
            .is_some_and(|(_, d)| shape12(d) == shape12(desc))
    }

    fn texture(
        &mut self,
        d3d12: &ID3D12Device,
        copier: &mut Copier,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Option<&ID3D12Resource> {
        if !self
            .texture
            .as_ref()
            .is_some_and(|(_, d)| shape12(d) == (width, height, format.0 as u32))
        {
            if self.texture.is_some() {
                let _ = copier.drain_gpu(d3d12);
            }
            self.texture = None;
            self.pending.clear();
            self.last_retained = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Alignment: 0,
                Width: u64::from(width),
                Height: height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_NONE,
            };
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let mut texture: Option<ID3D12Resource> = None;
            // SAFETY: plain default-heap 2D texture on the live D3D12 device.
            let made = unsafe {
                d3d12.CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut texture,
                )
            };
            if let Err(e) = made {
                dbglog!("[rlvd] swap-chain (D3D12): retained texture failed: {e:?}");
                return None;
            }
            self.texture = texture.map(|t| (t, desc));
        }
        self.texture.as_ref().map(|(t, _)| t)
    }

    fn can_retain(desc: &D3D12_RESOURCE_DESC) -> bool {
        desc.SampleDesc.Count == 1 && desc.DepthOrArraySize == 1 && desc.MipLevels <= 1
    }

    fn keep(
        &mut self,
        d3d12: &ID3D12Device,
        copier: &mut Copier,
        surface: &ID3D12Resource,
        desc: &D3D12_RESOURCE_DESC,
        frame: Frame,
        now: Instant,
    ) {
        self.pending.clear();
        self.last_retained = None;
        if !Self::can_retain(desc) {
            return;
        }
        let (width, height, _) = shape12(desc);
        let Some(texture) = self.texture(d3d12, copier, width, height, desc.Format) else {
            return;
        };
        match copier.copy(&[(texture, surface)], None) {
            Ok(()) => {
                self.pending.set(frame);
                self.last_retained = Some(now);
            }
            Err(e) => dbglog!("[rlvd] swap-chain (D3D12): keeping retained frame failed: {e:?}"),
        }
    }

    fn seed(
        &mut self,
        device: &Direct3DDevice,
        d3d12: &ID3D12Device,
        copier: &mut Copier,
        ring: &mut OpenRing12,
    ) {
        let (Some((texture, desc)), Some(current)) = (&self.texture, self.pending.current()) else {
            return;
        };
        if !ring.fits(desc) {
            return;
        }
        let now = qpc_now();
        let frame = Frame {
            present_qpc: now,
            acquire_qpc: now,
            frame_number: current.frame_number,
        };
        self.pending.set(frame);
        let pushed = self
            .pending
            .retry(|frame| ring.seed(device, d3d12, copier, texture, desc, frame));
        dbglog!("[rlvd] frame ring (D3D12) seeded with retained frame: {pushed:?}");
    }

    fn fits(&self, ring: &OpenRing12) -> bool {
        self.pending.is_pending()
            && self
                .texture
                .as_ref()
                .is_some_and(|(_, desc)| ring.fits(desc))
    }

    fn retry(
        &mut self,
        device: &Direct3DDevice,
        d3d12: &ID3D12Device,
        copier: &mut Copier,
        ring: &mut OpenRing12,
    ) -> Option<Pushed> {
        if !self.fits(ring) {
            return None;
        }
        let (texture, desc) = self.texture.as_ref()?;
        self.pending
            .retry(|frame| ring.retry(device, d3d12, copier, texture, desc, frame))
    }
}

impl RingState12 {
    fn close_open_ring(
        &mut self,
        monitor: &Monitor,
        d3d12: &ID3D12Device,
        copier: &mut Copier,
    ) -> bool {
        monitor.stats.ring_open_gen.store(0, Ordering::Release);
        let drained = if self.open.is_some() {
            copier.drain_gpu(d3d12)
        } else {
            true
        };
        self.open = None;
        self.handles = None;
        drained
    }

    fn teardown(&mut self, device: &Arc<Direct3DDevice>, d3d12: &ID3D12Device, mut copier: Copier) {
        // Always drain or verify confirmed hardware removal before dropping D3D12
        // textures, command allocators, and fences — never skip GPU draining merely
        // because `device` was software-retired (`retire_pool` or a drain timeout).
        let drained = if self.drain_failed {
            copier.try_complete_or_removed(d3d12)
        } else {
            copier.drain_gpu(d3d12)
        };
        self.open = None;
        self.handles = None;
        self.retained.texture = None;
        if !drained && !device.is_hardware_removed() {
            crate::copier::defer_drop(copier, Arc::clone(device), d3d12.clone());
        }
    }

    fn is_open(&self) -> bool {
        self.open.is_some()
    }

    fn stream_rate_mhz(&self) -> u32 {
        self.handles
            .as_ref()
            .map_or(0, |h| h.header().stream_rate_mhz())
    }

    fn refresh(
        &mut self,
        monitor: &Monitor,
        device: &Direct3DDevice,
        d3d12: &ID3D12Device,
        copier: &mut Copier,
        worker_id: u64,
    ) -> bool {
        if self.seen == Some(monitor.ring_gen.load(Ordering::Acquire)) {
            return false;
        }
        let (seq, handles) = monitor.ring();
        self.seen = Some(seq);
        if let (Some(open), Some(h)) = (&self.open, &handles)
            && open.is(h)
        {
            monitor.note_ring_settled(worker_id, Some(h.generation), seq);
            return true;
        }
        if !self.close_open_ring(monitor, d3d12, copier) {
            self.drain_failed = true;
            if !device.is_hardware_removed() {
                device.retire();
            }
            return true;
        }
        monitor.note_ring_settled(worker_id, None, seq);
        self.handles = handles;
        let Some(h) = &self.handles else {
            return true;
        };
        match OpenRing12::open(h.clone(), device, d3d12) {
            Ok(mut open) => {
                dbglog!(
                    "[rlvd] frame ring {} open (D3D12): {} x {}x{} format {} (target={})",
                    h.generation,
                    h.slot_count,
                    h.width,
                    h.height,
                    h.format,
                    monitor.target_id()
                );
                if monitor.ring_gen.load(Ordering::Acquire) == seq {
                    monitor
                        .stats
                        .ring_open_gen
                        .store(h.generation, Ordering::Release);
                }
                self.retained.seed(device, d3d12, copier, &mut open);
                let generation = h.generation;
                self.open = Some(open);
                monitor.note_ring_settled(worker_id, Some(generation), seq);
            }
            Err((status, detail)) => {
                dbglog!(
                    "[rlvd] frame ring {} (D3D12) did not open: status {status} detail {detail:#x}",
                    h.generation
                );
                h.header().set_status(status, detail);
            }
        }
        true
    }

    fn beat(&self) {
        if let Some(h) = &self.handles {
            h.header().beat(qpc_now());
        }
    }

    fn retry(
        &mut self,
        monitor: &Monitor,
        device: &Direct3DDevice,
        d3d12: &ID3D12Device,
        copier: &mut Copier,
    ) -> bool {
        let Some(open) = &mut self.open else {
            return false;
        };
        match self.retained.retry(device, d3d12, copier, open) {
            Some(Pushed::Published) => {
                monitor.stats.pushed.fetch_add(1, Ordering::AcqRel);
                false
            }
            Some(Pushed::DeviceLost) => true,
            _ => false,
        }
    }

    fn wait_ms(&self) -> u32 {
        if self
            .open
            .as_ref()
            .is_some_and(|open| self.retained.fits(open))
        {
            self.retained.pending.wait_ms()
        } else {
            IDLE_WAIT_MS
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        monitor: &Monitor,
        device: &Direct3DDevice,
        d3d12: &ID3D12Device,
        copier: &mut Copier,
        surface: &ID3D12Resource,
        frame: Frame,
        now: Instant,
    ) -> bool {
        // SAFETY: plain descriptor query on the live swap-chain surface.
        let desc = unsafe { surface.GetDesc() };
        let (width, height, format) = shape12(&desc);
        let stats = &monitor.stats;
        stats.surface_size.store(
            u64::from(width) | (u64::from(height) << 32),
            Ordering::Release,
        );
        stats.surface_format.store(format, Ordering::Release);
        stats.acquired.fetch_add(1, Ordering::AcqRel);
        let Some(open) = &mut self.open else {
            if let Some(h) = &self.handles {
                h.header().set_surface(width, height, format);
            }
            self.retained
                .keep(d3d12, copier, surface, &desc, frame, now);
            return false;
        };
        let should_retain = RetainedSnapshotPolicy::should_snapshot(
            self.retained.matches_shape(&desc),
            self.retained.pending.is_pending(),
            now,
            self.retained.last_published,
            self.retained.last_retained,
        );
        let snapshot = if should_retain && open.fits(&desc) && Retained12::can_retain(&desc) {
            self.retained
                .texture(d3d12, copier, width, height, desc.Format)
        } else {
            None
        };
        let snapshot_copied = snapshot.is_some();
        match open.push(device, d3d12, copier, surface, &desc, frame, snapshot) {
            Pushed::Published => {
                stats.pushed.fetch_add(1, Ordering::AcqRel);
                self.retained.last_published = Some(now);
                if snapshot_copied {
                    self.retained.pending.mark_published(frame);
                    self.retained.last_retained = Some(now);
                } else if should_retain {
                    self.retained.pending.clear();
                    self.retained.last_retained = None;
                }
                false
            }
            Pushed::Dropped | Pushed::Mismatch => {
                self.retained
                    .keep(d3d12, copier, surface, &desc, frame, now);
                false
            }
            Pushed::DeviceLost => {
                open.header().set_status(ring::STATUS_DEVICE_LOST, 0);
                true
            }
        }
    }
}

// ---------------------------------------------------------------------------
// D3D11 fallback worker ring & retained state
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RingState11 {
    seen: Option<u64>,
    handles: Option<Arc<RingHandles>>,
    open: Option<OpenRing11>,
    drain_query: Option<ID3D11Query>,
    retained: Retained11,
}

#[derive(Default)]
struct Retained11 {
    texture: Option<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC)>,
    pending: PendingFrame,
    last_published: Option<Instant>,
    last_retained: Option<Instant>,
}

impl Retained11 {
    fn matches_shape(&self, desc: &D3D11_TEXTURE2D_DESC) -> bool {
        self.texture.as_ref().is_some_and(|(_, d)| {
            (d.Width, d.Height, d.Format) == (desc.Width, desc.Height, desc.Format)
        })
    }

    fn texture(
        &mut self,
        d3d11: &ID3D11Device,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Option<&ID3D11Texture2D> {
        if !self
            .texture
            .as_ref()
            .is_some_and(|(_, d)| (d.Width, d.Height, d.Format) == (width, height, format))
        {
            self.texture = None;
            self.pending.clear();
            self.last_retained = None;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: 0,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            // SAFETY: `desc` describes a plain single-sample texture; `texture` is a live local.
            let made = unsafe { d3d11.CreateTexture2D(&desc, None, Some(&mut texture)) };
            if let Err(e) = made {
                dbglog!("[rlvd] swap-chain (D3D11): retained texture failed: {e:?}");
                return None;
            }
            self.texture = texture.map(|t| (t, desc));
        }
        self.texture.as_ref().map(|(t, _)| t)
    }

    fn keep(
        &mut self,
        d3d11: &ID3D11Device,
        context: &ID3D11DeviceContext,
        surface: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
        frame: Frame,
        now: Instant,
    ) {
        self.keep_with(d3d11, context, surface, desc, frame, true, now);
    }

    fn keep_published(
        &mut self,
        d3d11: &ID3D11Device,
        context: &ID3D11DeviceContext,
        surface: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
        frame: Frame,
        now: Instant,
    ) {
        self.keep_with(d3d11, context, surface, desc, frame, false, now);
    }

    #[allow(clippy::too_many_arguments)]
    fn keep_with(
        &mut self,
        d3d11: &ID3D11Device,
        context: &ID3D11DeviceContext,
        surface: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
        frame: Frame,
        pending: bool,
        now: Instant,
    ) {
        self.pending.clear();
        self.last_retained = None;
        if desc.SampleDesc.Count != 1 || desc.ArraySize != 1 || desc.MipLevels > 1 {
            return;
        }
        let Some(texture) = self.texture(d3d11, desc.Width, desc.Height, desc.Format) else {
            return;
        };
        // SAFETY: both textures live on this device with matching shape; flushing submits the
        // retained copy before `run_d3d11` hands `surface` back to DWM via
        // `IddCxSwapChainFinishedProcessingFrame`.
        unsafe {
            context.CopyResource(texture, surface);
            context.Flush();
        }
        if pending {
            self.pending.set(frame);
        } else {
            self.pending.mark_published(frame);
        }
        self.last_retained = Some(now);
    }

    fn take_from(
        &mut self,
        d3d11: &ID3D11Device,
        context: &ID3D11DeviceContext,
        ring: &OpenRing11,
        handles: &RingHandles,
    ) {
        self.pending.clear();
        self.last_retained = None;
        let format = DXGI_FORMAT(handles.format as i32);
        let Some(texture) = self.texture(d3d11, handles.width, handles.height, format) else {
            return;
        };
        if let Some(frame) = ring.copy_newest(context, texture) {
            self.pending.set(frame);
            self.last_retained = Some(Instant::now());
        }
    }

    fn seed(
        &mut self,
        device: &Direct3DDevice,
        d3d11: &ID3D11Device,
        context: &ID3D11DeviceContext,
        ring: &mut OpenRing11,
    ) {
        let (Some((texture, desc)), Some(current)) = (&self.texture, self.pending.current()) else {
            return;
        };
        if !ring.fits(desc) {
            return;
        }
        let now = qpc_now();
        let frame = Frame {
            present_qpc: now,
            acquire_qpc: now,
            frame_number: current.frame_number,
        };
        self.pending.set(frame);
        let pushed = self
            .pending
            .retry(|frame| ring.seed(device, d3d11, context, texture, desc, frame));
        dbglog!("[rlvd] frame ring (D3D11) seeded with retained frame: {pushed:?}");
    }

    fn fits(&self, ring: &OpenRing11) -> bool {
        self.pending.is_pending()
            && self
                .texture
                .as_ref()
                .is_some_and(|(_, desc)| ring.fits(desc))
    }

    fn retry(
        &mut self,
        device: &Direct3DDevice,
        d3d11: &ID3D11Device,
        context: &ID3D11DeviceContext,
        ring: &mut OpenRing11,
    ) -> Option<Pushed> {
        if !self.fits(ring) {
            return None;
        }
        let (texture, desc) = self.texture.as_ref()?;
        self.pending
            .retry(|frame| ring.retry(device, d3d11, context, texture, desc, frame))
    }
}

impl RingState11 {
    fn close_open_ring(&mut self, monitor: Option<&Monitor>, device: &Direct3DDevice) -> bool {
        if let Some(m) = monitor {
            m.stats.ring_open_gen.store(0, Ordering::Release);
        }
        let drained = if self.open.is_some() {
            device.drain_d3d11_gpu(&mut self.drain_query)
        } else {
            true
        };
        self.open = None;
        self.handles = None;
        drained
    }

    fn teardown(&mut self, device: &Direct3DDevice) {
        let _ = self.close_open_ring(None, device);
        self.drain_query = None;
    }

    fn is_open(&self) -> bool {
        self.open.is_some()
    }

    fn stream_rate_mhz(&self) -> u32 {
        self.handles
            .as_ref()
            .map_or(0, |h| h.header().stream_rate_mhz())
    }

    fn refresh(
        &mut self,
        monitor: &Monitor,
        device: &Direct3DDevice,
        d3d11: &ID3D11Device,
        context: &ID3D11DeviceContext,
        worker_id: u64,
    ) -> bool {
        if self.seen == Some(monitor.ring_gen.load(Ordering::Acquire)) {
            return false;
        }
        let (seq, handles) = monitor.ring();
        self.seen = Some(seq);
        if let (Some(open), Some(h)) = (&self.open, &handles)
            && open.is(h)
        {
            monitor.note_ring_settled(worker_id, Some(h.generation), seq);
            return true;
        }
        if handles.is_some()
            && let (Some(open), Some(old)) = (&self.open, &self.handles)
            && !open.is_fenced()
            && self.retained.pending.current().is_none()
        {
            self.retained.take_from(d3d11, context, open, old);
        }
        if !self.close_open_ring(Some(monitor), device) {
            if !device.is_hardware_removed() {
                device.retire();
            }
            return true;
        }
        monitor.note_ring_settled(worker_id, None, seq);
        self.handles = handles;
        let Some(h) = &self.handles else {
            return true;
        };
        match OpenRing11::open(h.clone(), device, d3d11, context) {
            Ok(mut open) => {
                dbglog!(
                    "[rlvd] frame ring {} open (D3D11): {} x {}x{} format {} (target={})",
                    h.generation,
                    h.slot_count,
                    h.width,
                    h.height,
                    h.format,
                    monitor.target_id()
                );
                if monitor.ring_gen.load(Ordering::Acquire) == seq {
                    monitor
                        .stats
                        .ring_open_gen
                        .store(h.generation, Ordering::Release);
                }
                self.retained.seed(device, d3d11, context, &mut open);
                let generation = h.generation;
                self.open = Some(open);
                monitor.note_ring_settled(worker_id, Some(generation), seq);
            }
            Err((status, detail)) => {
                dbglog!(
                    "[rlvd] frame ring {} (D3D11) did not open: status {status} detail {detail:#x}",
                    h.generation
                );
                h.header().set_status(status, detail);
            }
        }
        true
    }

    fn beat(&self) {
        if let Some(h) = &self.handles {
            h.header().beat(qpc_now());
        }
    }

    fn retry(
        &mut self,
        monitor: &Monitor,
        device: &Direct3DDevice,
        d3d11: &ID3D11Device,
        context: &ID3D11DeviceContext,
    ) -> bool {
        let Some(open) = &mut self.open else {
            return false;
        };
        match self.retained.retry(device, d3d11, context, open) {
            Some(Pushed::Published) => {
                monitor.stats.pushed.fetch_add(1, Ordering::AcqRel);
                false
            }
            Some(Pushed::DeviceLost) => true,
            _ => false,
        }
    }

    fn wait_ms(&self) -> u32 {
        if self
            .open
            .as_ref()
            .is_some_and(|open| self.retained.fits(open))
        {
            self.retained.pending.wait_ms()
        } else {
            IDLE_WAIT_MS
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        monitor: &Monitor,
        device: &Direct3DDevice,
        d3d11: &ID3D11Device,
        context: &ID3D11DeviceContext,
        surface: &ID3D11Texture2D,
        frame: Frame,
        now: Instant,
    ) -> bool {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `surface` is live; `desc` is a live local.
        unsafe { surface.GetDesc(&mut desc) };
        let stats = &monitor.stats;
        stats.surface_size.store(
            u64::from(desc.Width) | (u64::from(desc.Height) << 32),
            Ordering::Release,
        );
        stats
            .surface_format
            .store(desc.Format.0 as u32, Ordering::Release);
        stats.acquired.fetch_add(1, Ordering::AcqRel);
        let Some(open) = &mut self.open else {
            if let Some(h) = &self.handles {
                h.header()
                    .set_surface(desc.Width, desc.Height, desc.Format.0 as u32);
            }
            self.retained
                .keep(d3d11, context, surface, &desc, frame, now);
            return false;
        };
        match open.push(device, d3d11, context, surface, &desc, frame) {
            Pushed::Published => {
                stats.pushed.fetch_add(1, Ordering::AcqRel);
                let should_retain = RetainedSnapshotPolicy::should_snapshot(
                    self.retained.matches_shape(&desc),
                    self.retained.pending.is_pending(),
                    now,
                    self.retained.last_published,
                    self.retained.last_retained,
                );
                self.retained.last_published = Some(now);
                if should_retain {
                    self.retained
                        .keep_published(d3d11, context, surface, &desc, frame, now);
                }
                false
            }
            Pushed::Dropped | Pushed::Mismatch => {
                self.retained
                    .keep(d3d11, context, surface, &desc, frame, now);
                false
            }
            Pushed::DeviceLost => {
                open.header().set_status(ring::STATUS_DEVICE_LOST, 0);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{burst_pace_from_knobs, use_rt_gpu};

    #[test]
    fn burst_pace_is_quarantined_off_by_default_and_requires_explicit_opt_in() {
        assert!(!burst_pace_from_knobs(None, None));
        assert!(!burst_pace_from_knobs(Some(""), None));
        assert!(!burst_pace_from_knobs(Some("0"), None));
        assert!(!burst_pace_from_knobs(Some("false"), None));
        assert!(!burst_pace_from_knobs(Some("off"), None));
        assert!(burst_pace_from_knobs(Some("1"), None));
        assert!(burst_pace_from_knobs(Some("true"), None));
        assert!(!burst_pace_from_knobs(Some("1"), Some("1")));
    }

    #[test]
    fn realtime_gpu_priority_is_amd_only() {
        assert!(use_rt_gpu(true, true));
        assert!(!use_rt_gpu(false, true));
        assert!(!use_rt_gpu(true, false));
        assert!(!use_rt_gpu(false, false));
    }

    #[test]
    fn retained12_accepts_only_single_sample_single_mip_2d_surfaces() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE,
            D3D12_TEXTURE_LAYOUT_UNKNOWN,
        };
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

        let mut desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: 1920,
            Height: 1080,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT(87),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        assert!(super::Retained12::can_retain(&desc));
        desc.SampleDesc.Count = 4;
        assert!(!super::Retained12::can_retain(&desc));
        desc.SampleDesc.Count = 1;
        desc.DepthOrArraySize = 2;
        assert!(!super::Retained12::can_retain(&desc));
        desc.DepthOrArraySize = 1;
        desc.MipLevels = 2;
        assert!(!super::Retained12::can_retain(&desc));
    }
}
