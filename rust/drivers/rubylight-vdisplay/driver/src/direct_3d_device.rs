//! The render-side D3D device bound to IddCx swap chains, and the device the frame ring's
//! textures and fences open on.
//!
//! From punktfunk's pf-vdisplay `direct_3d_device.rs` by Enrico Bühler (unom), MIT OR
//! Apache-2.0.
//!
//! Dual-mode:
//! - Default (Windows 11 23H2 / IddCx 1.10, Windows 11 24H2+ without opt-in, or
//!   `RLVD_FORCE_D3D11=1`): creates a pooled `ID3D11Device` with realtime GPU thread
//!   priority on AMD adapters only (`SetGPUThreadPriority(7)`; on NVIDIA the top priority
//!   immediate context starves the scheduler, #249/#263), `SetMaximumFrameLatency(1)`, and
//!   multithread protection.
//! - Opt-in on Windows 11 24H2/25H2+ with IddCx 1.11 (`ADD_FLAG_D3D12` or `RLVD_FORCE_D3D12=1`,
//!   resolved per monitor by `crate::entry::resolve_d3d12`): creates a pooled free-threaded
//!   `ID3D12Device` so each swap-chain worker runs on its own hardware DMA Copy Engine queue
//!   (`Copier`) with zero 3D graphics queue contention against games.
//!
//! One device per `(render LUID, mode)`, pooled across swap-chain assignments ([`pooled_device`]):
//! creating one per assignment leaked a vendor driver thread set and VRAM on every reconnect.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::{
    Win32::{
        Foundation::{BOOL, E_FAIL, LUID},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0},
            Direct3D11::{
                D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                D3D11_CREATE_DEVICE_FLAG,
                D3D11_CREATE_DEVICE_PREVENT_ALTERING_LAYER_SETTINGS_FROM_REGISTRY,
                D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_SDK_VERSION, D3D11CreateDevice,
                ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Query,
            },
            Direct3D12::{D3D12CreateDevice, ID3D12Device},
            Dxgi::{
                CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIDevice,
                IDXGIDevice1, IDXGIFactory5,
            },
        },
    },
    core::{Error, Interface},
};

/// Bounded wait for GPU completion before releasing shared frame-ring resources. Shorter than
/// `Monitor`'s ring-clear wait so a slow GPU drain finishes and drops resources before the
/// control-plane IOCTL times out.
const GPU_DRAIN_BUDGET: Duration = Duration::from_millis(1500);

/// Underlying D3D backend held by a pooled [`Direct3DDevice`].
pub enum DeviceBackend {
    /// IddCx 1.11 D3D12 device (paired with per-worker `D3D12_COMMAND_LIST_TYPE_COPY` queues).
    D3d12(ID3D12Device),
    /// IddCx 1.10 fallback D3D11 device + multithread-protected immediate context.
    D3d11 {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
    },
}

/// PCI vendor ID for AMD adapters.
const VENDOR_AMD: u32 = 0x1002;

pub struct Direct3DDevice {
    _dxgi_factory: IDXGIFactory5,
    _adapter: IDXGIAdapter1,
    pub backend: DeviceBackend,
    /// The adapter this device was created on.
    pub luid: LUID,
    /// PCI vendor ID of the render adapter (`0x1002` = AMD, `0x10de` = NVIDIA).
    vendor_id: u32,
    /// Minted per successful `init`, so a TDR recreate on the same LUID is a new epoch.
    epoch: u32,
    /// Set only after confirmed hardware removal (`GetDeviceRemovedReason() != S_OK`).
    hw_removed: AtomicBool,
    /// Set on software retirement (`retire_pool` or worker drain failure) as well as hardware
    /// removal; tells workers to exit and the pool to recreate without falsely claiming the
    /// underlying GPU device is gone.
    retired: AtomicBool,
}

impl Direct3DDevice {
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    pub fn is_amd(&self) -> bool {
        self.vendor_id == VENDOR_AMD
    }

    pub fn vendor_id(&self) -> u32 {
        self.vendor_id
    }

    /// Whether this device has been retired (either by software retirement such as
    /// sleep/stop/drain timeout or by confirmed hardware removal).
    pub fn is_retired(&self) -> bool {
        self.retired.load(Ordering::Acquire) || self.hw_removed.load(Ordering::Acquire)
    }

    /// Software retirement: stops workers and forces the pool to recreate without marking
    /// the GPU hardware device as removed.
    pub fn retire(&self) {
        if !self.retired.swap(true, Ordering::AcqRel) && !self.hw_removed.load(Ordering::Acquire) {
            dbglog!(
                "[rlvd] D3D device epoch {} retired; workers stop, the pool recreates",
                self.epoch
            );
        }
    }

    /// Record confirmed hardware device removal (`GetDeviceRemovedReason() != S_OK`).
    pub fn mark_removed(&self) {
        self.retired.store(true, Ordering::Release);
        if !self.hw_removed.swap(true, Ordering::AcqRel) {
            dbglog!(
                "[rlvd] D3D device epoch {} removed; workers stop, the pool recreates",
                self.epoch
            );
        }
    }

    /// Whether the underlying D3D12 or D3D11 device is confirmed hardware-removed
    /// (`GetDeviceRemovedReason() != S_OK`), caching any newly observed removal.
    pub fn is_hardware_removed(&self) -> bool {
        if self.hw_removed.load(Ordering::Acquire) {
            return true;
        }
        let removed = match &self.backend {
            DeviceBackend::D3d12(d) => {
                // SAFETY: plain status query on the live D3D12 device.
                unsafe { d.GetDeviceRemovedReason() }.is_err()
            }
            DeviceBackend::D3d11 { device, .. } => {
                // SAFETY: plain status query on the live D3D11 device.
                unsafe { device.GetDeviceRemovedReason() }.is_err()
            }
        };
        if removed {
            self.mark_removed();
        }
        removed
    }

    /// Whether the device is still active and usable by workers (neither retired nor
    /// hardware-removed).
    pub fn is_alive(&self) -> bool {
        if self.is_retired() {
            return false;
        }
        !self.is_hardware_removed()
    }

    /// Flush the D3D11 immediate context and wait (bounded) for a `D3D11_QUERY_EVENT` query to
    /// complete on the GPU before releasing shared ring textures or fences. Returns `true`
    /// when GPU work finished or the device was removed, and `false` on timeout/query failure.
    /// No-op on D3D12 (where `Copier::drain_gpu` drains the worker's copy queue fence directly).
    pub fn drain_d3d11_gpu(&self, cached_query: &mut Option<ID3D11Query>) -> bool {
        let DeviceBackend::D3d11 {
            device,
            context: device_context,
        } = &self.backend
        else {
            return true;
        };
        if self.is_hardware_removed() {
            *cached_query = None;
            return true;
        }
        if cached_query.is_none() {
            let desc = D3D11_QUERY_DESC {
                Query: D3D11_QUERY_EVENT,
                MiscFlags: 0,
            };
            let mut query = None;
            // SAFETY: `desc` and `query` are live locals; `device` is live.
            match unsafe { device.CreateQuery(&desc, Some(&mut query)) } {
                Ok(()) => *cached_query = query,
                Err(e) => {
                    dbglog!("[rlvd] D3D11 CreateQuery(EVENT) failed: {e:?}");
                    // SAFETY: a plain status query on the live device.
                    if unsafe { device.GetDeviceRemovedReason() }.is_err() {
                        self.mark_removed();
                        return true;
                    }
                    // SAFETY: plain flush of the multithread-protected immediate context.
                    unsafe { device_context.Flush() };
                    return false;
                }
            }
        }
        let Some(query) = cached_query.as_ref() else {
            // SAFETY: plain flush of the multithread-protected immediate context.
            unsafe { device_context.Flush() };
            return false;
        };
        // SAFETY: `query` belongs to `device`, and `device_context` is multithread-protected;
        // `End` + `Flush` submits all prior work and the event query.
        unsafe {
            device_context.End(query);
            device_context.Flush();
        }
        let started = Instant::now();
        let mut spins: u32 = 0;
        loop {
            let mut done = BOOL(0);
            // SAFETY: `query` is a live `D3D11_QUERY_EVENT` on this device; `GetData` writes
            // one `BOOL` into the live local `done` only when it returns `S_OK`.
            let res = unsafe {
                device_context.GetData(
                    query,
                    Some((&raw mut done).cast()),
                    size_of::<BOOL>() as u32,
                    D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
                )
            };
            match res {
                Ok(()) if done.as_bool() => return true,
                Ok(()) => {}
                Err(e) => {
                    dbglog!("[rlvd] D3D11 GetData(EVENT) failed: {e:?}");
                    // SAFETY: a plain status query on the live device.
                    if unsafe { device.GetDeviceRemovedReason() }.is_err() {
                        self.mark_removed();
                        *cached_query = None;
                        return true;
                    }
                    return false;
                }
            }
            if self.hw_removed.load(Ordering::Acquire) {
                *cached_query = None;
                return true;
            }
            if started.elapsed() >= GPU_DRAIN_BUDGET {
                dbglog!(
                    "[rlvd] D3D11 GPU drain timed out after {} ms (epoch {})",
                    started.elapsed().as_millis(),
                    self.epoch
                );
                return false;
            }
            if spins < 8 {
                spins += 1;
                std::thread::yield_now();
            } else {
                // SAFETY: a plain status query on the live device.
                if unsafe { device.GetDeviceRemovedReason() }.is_err() {
                    self.mark_removed();
                    *cached_query = None;
                    return true;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    fn init_d3d12(adapter: &IDXGIAdapter1) -> Result<ID3D12Device, Error> {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: `adapter` is live; `device` is a live out-param checked below.
        unsafe { D3D12CreateDevice(adapter, D3D_FEATURE_LEVEL_11_0, &mut device)? };
        device.ok_or_else(|| Error::new(E_FAIL, "ID3D12Device not found"))
    }

    fn init_d3d11(
        adapter: &IDXGIAdapter1,
        vendor_id: u32,
    ) -> Result<(ID3D11Device, ID3D11DeviceContext), Error> {
        let mut device = None;
        let mut device_context = None;
        // Drop unused VIDEO_SUPPORT (in-driver encode was retired) to avoid extra video-engine
        // context allocations on the render adapter.
        let flags = D3D11_CREATE_DEVICE_FLAG(
            D3D11_CREATE_DEVICE_BGRA_SUPPORT.0
                | D3D11_CREATE_DEVICE_PREVENT_ALTERING_LAYER_SETTINGS_FROM_REGISTRY.0,
        );
        // SAFETY: `adapter` is live; out-params are live locals checked below.
        unsafe {
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                None,
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut device_context),
            )?;
        }
        let device = device.ok_or_else(|| Error::new(E_FAIL, "ID3D11Device not found"))?;
        let device_context =
            device_context.ok_or_else(|| Error::new(E_FAIL, "ID3D11DeviceContext not found"))?;
        // Realtime GPU thread priority stays AMD-only, as `swap_chain_processor::use_rt_gpu`
        // already gates the IddCx realtime priority: at priority 7 the immediate context's
        // per-frame copies starve an NVIDIA scheduler under HAGS (#249), and on the D3D11
        // path that missed this gate the adapter was removed outright (#263).
        if vendor_id == VENDOR_AMD
            && let Ok(dxgi) = device.cast::<IDXGIDevice>()
        {
            // SAFETY: plain priority setter on the live DXGI device.
            let _ = unsafe { dxgi.SetGPUThreadPriority(7) };
        }
        if let Ok(dxgi1) = device.cast::<IDXGIDevice1>() {
            // SAFETY: plain frame-latency setter on the live DXGI device.
            let _ = unsafe { dxgi1.SetMaximumFrameLatency(1) };
        }
        match device_context.cast::<ID3D11Multithread>() {
            Ok(mt) => {
                // SAFETY: a plain setter on the live context's multithread interface.
                unsafe {
                    let _ = mt.SetMultithreadProtected(BOOL::from(true));
                }
            }
            Err(e) => dbglog!(
                "[rlvd] ID3D11Multithread unavailable ({e:?}); immediate context unprotected"
            ),
        }
        Ok((device, device_context))
    }

    fn init(adapter_luid: LUID, use_d3d12: bool) -> Result<Self, Error> {
        // SAFETY: a plain DXGI factory creation.
        let dxgi_factory =
            unsafe { CreateDXGIFactory2::<IDXGIFactory5>(DXGI_CREATE_FACTORY_FLAGS(0))? };
        // SAFETY: `dxgi_factory` is the live factory; the LUID is passed by value.
        let adapter = unsafe { dxgi_factory.EnumAdapterByLuid::<IDXGIAdapter1>(adapter_luid)? };
        // SAFETY: `adapter` is live; `GetDesc1` returns its owned descriptor.
        let vendor_id = unsafe { adapter.GetDesc1() }
            .map(|d| d.VendorId)
            .unwrap_or(0);
        let backend = if use_d3d12 {
            DeviceBackend::D3d12(Self::init_d3d12(&adapter)?)
        } else {
            let (device, context) = Self::init_d3d11(&adapter, vendor_id)?;
            DeviceBackend::D3d11 { device, context }
        };
        let epoch = DEVICE_EPOCH.fetch_add(1, Ordering::AcqRel) + 1;
        let kind = match &backend {
            DeviceBackend::D3d12(_) => "D3D12",
            DeviceBackend::D3d11 { .. } => "D3D11",
        };
        dbglog!("[rlvd] Direct3DDevice::init OK ({kind}, vendor={vendor_id:#x}), epoch {epoch}");
        Ok(Self {
            _dxgi_factory: dxgi_factory,
            _adapter: adapter,
            backend,
            luid: adapter_luid,
            vendor_id,
            epoch,
            hw_removed: AtomicBool::new(false),
            retired: AtomicBool::new(false),
        })
    }
}

type DevicePoolEntry = ((i64, bool), Arc<Direct3DDevice>);

/// One device per `(render LUID, D3D12)` pair, bounded so a hybrid PC's two adapters do not
/// evict each other.
static DEVICE_POOL: Mutex<Vec<DevicePoolEntry>> = Mutex::new(Vec::new());
const DEVICE_POOL_CAP: usize = 4;
static DEVICE_EPOCH: AtomicU32 = AtomicU32::new(0);

/// Sleep/stop ends the render-device epoch even when DXGI has not reported removal.
/// Retire devices before releasing the pool: a racing assignment cannot reuse one, while
/// teardown still drains live GPU work unless hardware removal is actually confirmed.
pub fn retire_pool() {
    let retired = {
        let mut pool = crate::registry::lock(&DEVICE_POOL);
        for (_, device) in pool.iter() {
            device.retire();
        }
        core::mem::take(&mut *pool)
    };
    crate::copier::shutdown_deferred_reaper();
    drop(retired);
}

/// A LUID as one comparable number.
pub fn luid_key(luid: LUID) -> i64 {
    (i64::from(luid.HighPart) << 32) | i64::from(luid.LowPart)
}

/// Get or create the pooled device for `(luid, use_d3d12)`, recreating one that was retired
/// or removed. Switching between D3D11 and D3D12 on the same adapter evicts the opposite-mode
/// entry only while no worker holds it, without retiring it, so any worker still holding its
/// `Arc` finishes cleanly.
pub fn pooled_device(luid: LUID, use_d3d12: bool) -> Option<Arc<Direct3DDevice>> {
    let key = (luid_key(luid), use_d3d12);
    let mut pool = crate::registry::lock(&DEVICE_POOL);
    if !crate::adapter::powered() {
        return None;
    }
    if let Some(pos) = pool.iter().position(|(k, _)| *k == key) {
        let dev = &pool[pos].1;
        if dev.is_alive() {
            return Some(dev.clone());
        }
        dev.retire();
        pool.remove(pos);
    }
    // Release the opposite-mode device on the same adapter when switching modes, but only when
    // no swap-chain worker still holds it (the pool's own Arc is the only reference): a display
    // still running in the other mode keeps its device, so mixed-mode displays on one GPU do
    // not re-create a device on every reassignment.
    pool.retain(|(k, d)| *k != (key.0, !use_d3d12) || Arc::strong_count(d) > 1);
    match Direct3DDevice::init(luid, use_d3d12) {
        Ok(d) => {
            let a = Arc::new(d);
            if pool.len() >= DEVICE_POOL_CAP {
                pool.remove(0);
            }
            pool.push((key, a.clone()));
            Some(a)
        }
        Err(e) => {
            dbglog!("[rlvd] pooled Direct3DDevice::init failed: {e:?}");
            None
        }
    }
}
