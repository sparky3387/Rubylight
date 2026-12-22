//! Captured textures on the compute queue: shared fences, the Desktop Duplication copy (`Handoff`), the textures lent and handed back (`Returns`) and when a copy is ready (`Ready`).

use super::*;
use crate::capture::Crop;
use std::sync::atomic::AtomicBool;

/// Reusable auto-reset Win32 event closed on thread exit so [`wait_fence`]
/// avoids `CreateEventW`/`CloseHandle` kernel round trips on every wait.
struct FenceEvent(HANDLE);
impl Drop for FenceEvent {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: `self.0` was created by `CreateEventW` in `wait_fence` and is closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}
thread_local! {
    static FENCE_EVENT: std::cell::RefCell<Option<FenceEvent>> = const {
        std::cell::RefCell::new(None)
    };
}
/// Wait on the CPU until `fence` reaches `value`, for at most two seconds.
/// The copies wait for fences another device signals; after that device is
/// lost they may never complete, and an unbounded wait froze the stream for
/// good with no error to recover from.
pub(crate) fn wait_fence(fence: &ID3D12Fence, value: u64) -> Result<()> {
    wait_fence_until(
        fence,
        value,
        std::time::Instant::now() + std::time::Duration::from_secs(2),
    )
}

/// Wait on the CPU until `fence` reaches `value` or `deadline` passes.
pub(crate) fn wait_fence_until(
    fence: &ID3D12Fence,
    value: u64,
    deadline: std::time::Instant,
) -> Result<()> {
    use windows::Win32::Foundation::{WAIT_FAILED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::*;
    // SAFETY: `fence` is a live D3D12 fence. The auto-reset event is owned exclusively by this
    // call while taken from TLS, returned only after a clean `WAIT_OBJECT_0` completion so a
    // timed-out or failed registration can never spuriously wake a later wait.
    let result = (|| unsafe {
        if completed_value(fence.GetCompletedValue())? >= value {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            bail!("GPU work did not finish before wait deadline");
        }
        let timeout_ms = remaining.as_millis().clamp(1, u32::MAX as u128) as u32;
        let event = match FENCE_EVENT
            .try_with(|cell| cell.borrow_mut().take())
            .ok()
            .flatten()
        {
            Some(event) => event,
            None => FenceEvent(CreateEventW(None, false, false, PCWSTR::null())?),
        };
        let waited = fence.SetEventOnCompletion(value, event.0).and_then(|()| {
            let waited = WaitForSingleObject(event.0, timeout_ms);
            if waited == WAIT_FAILED {
                Err(windows::core::Error::from_thread())
            } else {
                Ok(waited)
            }
        })?;
        // Device removal wakes the event too; check the fence after any wake.
        if completed_value(fence.GetCompletedValue())? < value {
            bail!(
                "GPU work did not finish within {} ms",
                remaining.as_millis().max(1)
            );
        }
        if waited == WAIT_OBJECT_0 {
            let _ = FENCE_EVENT.try_with(|cell| {
                *cell.borrow_mut() = Some(event);
            });
        }
        Ok(())
    })();
    result.map_err(|error| {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: The fence owns its device and the out-parameter is a live local.
        let _ = unsafe { fence.GetDevice(&mut device) };
        match device
            .as_ref()
            .and_then(crate::device_loss::DeviceLost::d3d12)
        {
            Some(loss) => error.context(loss),
            None => error,
        }
    })
}

/// A D3D12 fence the capture's D3D11 device can signal and wait for.
fn shared_fence(compute: &Compute, device: &ID3D11Device5) -> Result<(ID3D12Fence, ID3D11Fence)> {
    // SAFETY: The fence is created on the live `compute.device`, the NT handle is closed once after
    // `device` opened it, and `opened` is a live local.
    unsafe {
        let fence: ID3D12Fence = compute.device.CreateFence(0, D3D12_FENCE_FLAG_SHARED)?;
        let handle = compute
            .device
            .CreateSharedHandle(&fence, None, GENERIC_ALL.0, None)?;
        let mut opened: Option<ID3D11Fence> = None;
        let result = device.OpenSharedFence(handle, &mut opened);
        let _ = CloseHandle(handle);
        result.context("sharing a fence with the capture device")?;
        Ok((fence, opened.context("no shared fence")?))
    }
}
impl Compute {
    /// A fence on this device that other processes can open: the fence, an NT handle to it
    /// for them, and the fence opened on the capture's D3D11 `device`.
    pub(crate) fn share_fence(
        &self,
        device: &ID3D11Device5,
    ) -> Result<(ID3D12Fence, ID3D11Fence, std::os::windows::io::OwnedHandle)> {
        use std::os::windows::io::FromRawHandle;
        // SAFETY: The fence is created on the live `self.device`; the NT handle is owned at once,
        // `device` only borrows it, and `opened` is a live local.
        unsafe {
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_SHARED)?;
            let handle = self
                .device
                .CreateSharedHandle(&fence, None, GENERIC_ALL.0, None)?;
            let handle = std::os::windows::io::OwnedHandle::from_raw_handle(handle.0);
            let mut opened: Option<ID3D11Fence> = None;
            device
                .OpenSharedFence(
                    HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(&handle)),
                    &mut opened,
                )
                .context("sharing a fence with the capture device")?;
            Ok((fence, opened.context("no shared fence")?, handle))
        }
    }

    /// A `width` x `height` texture in `format` that other processes can open, created on
    /// this device with no keyed mutex: an NT handle to it for them, and the texture opened
    /// on the capture's D3D11 `device`. [`Compute::open`] finds this device's resource for it
    /// until [`Compute::forget`].
    pub(crate) fn share_texture(
        &self,
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device1,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Result<(ID3D11Texture2D, std::os::windows::io::OwnedHandle)> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle};
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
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
            // D3D11 opens a D3D12 texture only if it may be a render target: without the flag
            // OpenSharedResource1 fails with E_INVALIDARG (RX 7900 XT, October 16).
            // The host's compute and graphics readers, and a driver seed copy, may read
            // simultaneously on different devices. CAS ownership excludes writers but
            // does not itself permit concurrent D3D12 resource access.
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
                | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
            Alignment: 0,
        };
        // SAFETY: `desc` describes a plain single-sample 2D texture on the live `self.device`; the
        // NT handle is owned at once and `device` only borrows it.
        unsafe {
            let mut resource: Option<ID3D12Resource> = None;
            self.device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_SHARED,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut resource,
            )?;
            let resource = resource.context("no shared texture")?;
            let handle = self
                .device
                .CreateSharedHandle(&resource, None, GENERIC_ALL.0, None)?;
            let handle = std::os::windows::io::OwnedHandle::from_raw_handle(handle.0);
            let texture: ID3D11Texture2D = device
                .OpenSharedResource1(HANDLE(handle.as_raw_handle()))
                .context("opening a D3D12 texture on the capture device")?;
            self.insert_foreign(texture.as_raw() as usize, (texture.clone(), resource));
            Ok((texture, handle))
        }
    }
    /// Order this queue after `ready` and record that compute work is reading its
    /// capture texture.
    pub(crate) fn wait_ready(&self, ready: &Ready) -> Result<()> {
        ready.mark_compute_read();
        if ready.device == self.device.as_raw() as usize {
            // SAFETY: The guard checked that `ready.fence` belongs to this queue's device, and
            // `ready` holds it for the call.
            unsafe {
                self.queue
                    .Wait(&ready.fence, ready.value)
                    .inspect_err(|_| self.retire())?;
            }
        } else {
            ready.wait()?;
        }
        Ok(())
    }
}

/// When a copied frame is complete: the copy queue's fence reaching `value`.
#[derive(Clone)]
pub struct Ready {
    pub(crate) fence: ID3D12Fence,
    pub(crate) value: u64,
    /// The D3D12 device whose queues can wait for the fence.
    pub(super) device: usize,
    pub(super) readers: Option<Arc<AtomicU64>>,
    /// The exact conversion timeline the capture copy queue waits for. A
    /// replacement queue can share the same D3D12 device, but never its values.
    pub(super) reader_fence: Option<ID3D12Fence>,
    /// Marked before any D3D12 compute read of a lent capture texture is
    /// queued, so dropping an unread frame skips the compute release Signal.
    pub(crate) compute_read: Option<Arc<AtomicBool>>,
}
// Fences are free-threaded.
// SAFETY: `fence` is a free-threaded ID3D12Fence, and `device` is an address compared, never
// dereferenced.
unsafe impl Send for Ready {}
// SAFETY: Shared use only reads `value` and calls free-threaded methods on the fence.
unsafe impl Sync for Ready {}
impl Ready {
    /// Work on `compute`'s queues waits for `fence`, one of its device's, to reach `value`.
    pub(crate) fn on(compute: &Compute, fence: ID3D12Fence, value: u64) -> Self {
        Self {
            fence,
            value,
            device: compute.device.as_raw() as usize,
            readers: None,
            reader_fence: None,
            compute_read: None,
        }
    }
    /// Attach a flag shared with a capture lease to record whether the compute
    /// queue ever read this texture.
    pub(crate) fn with_compute_read(mut self, read: Arc<AtomicBool>) -> Self {
        self.compute_read = Some(read);
        self
    }
    /// Record that a D3D12 compute reader is about to read this texture.
    pub(crate) fn mark_compute_read(&self) {
        if let Some(read) = &self.compute_read {
            read.store(true, Ordering::Release);
        }
    }
    /// Block until the copy is done.
    pub fn wait(&self) -> Result<()> {
        wait_fence(&self.fence, self.value)
    }
    pub(super) fn read_by(&self, compute: &Compute, value: u64) -> Result<()> {
        self.mark_compute_read();
        if let Some(readers) = &self.readers {
            if self.reader_fence.as_ref() == Some(&compute.fence) {
                readers.fetch_max(value, Ordering::Release);
            } else {
                // A different queue's value means nothing on the capture's
                // reader fence. Finish the exceptional cross-queue read before
                // handing ownership back instead of publishing a false value.
                compute.wait(value)?;
            }
        }
        Ok(())
    }
}

/// Signals a shared D3D11->D3D12 fence after a D3D11 copy or render into a
/// shared texture so downstream D3D12 compute work waits for it on the GPU.
pub(crate) struct D3d11Signal {
    compute: Arc<Compute>,
    fence: (ID3D12Fence, ID3D11Fence),
    context: ID3D11DeviceContext4,
    value: u64,
}
// SAFETY: The D3D11 context's device is multithread-protected (`capture::Device::create`),
// the D3D12 fence is free-threaded, and `value` is only mutated through `&mut self`.
unsafe impl Send for D3d11Signal {}
impl D3d11Signal {
    pub(crate) fn new(compute: Arc<Compute>, gpu: &crate::capture::Device) -> Result<Self> {
        compute.ensure_active()?;
        let device: ID3D11Device5 = gpu.device.cast()?;
        Ok(Self {
            fence: shared_fence(&compute, &device)?,
            compute,
            context: gpu.context.cast()?,
            value: 0,
        })
    }
    pub(crate) fn signal(&mut self) -> Result<Ready> {
        self.compute.ensure_active()?;
        let next = self.value + 1;
        // SAFETY: The shared fence belongs to this multithread-protected context's device.
        unsafe {
            self.context.Signal(&self.fence.1, next)?;
            self.context.Flush();
        }
        self.value = next;
        Ok(Ready::on(&self.compute, self.fence.0.clone(), next))
    }
    pub(crate) fn forget(&self, texture: &ID3D11Texture2D) {
        self.compute.forget(texture);
    }
    pub(crate) fn forget_key(&self, key: usize) {
        self.compute.forget_key(key);
    }
}

/// Lends compute work textures another process writes, in place, and hands
/// them back. The D3D11 device takes such a texture's keyed mutex, which
/// D3D12 cannot take, then signals `acquired`; compute work reading the
/// texture waits for that. Before the D3D11 device releases the mutex it
/// waits for all compute work submitted so far, so the writer never
/// overwrites a texture a conversion still reads.
///
/// The WGC helper's zero-copy path uses it, and so does the display driver's
/// default keyed-mutex frame ring. A fence ring needs no D3D11 step: the compute queue waits for
/// the driver's fence and signals its own (`capture::idd_push`).
pub(crate) struct Returns {
    compute: Arc<Compute>,
    acquired: (ID3D12Fence, ID3D11Fence),
    drained: (ID3D12Fence, ID3D11Fence),
    context: ID3D11DeviceContext4,
    pub(super) value: u64,
    imported: Vec<ID3D11Texture2D>,
}
/// A failed ordering operation does not establish that a texture is no longer
/// read by the GPU. Keep it owned and reject further work on this queue.
pub(super) fn return_after_reads(
    retired: &std::sync::atomic::AtomicBool,
    order: impl FnOnce() -> Result<()>,
    release: impl FnOnce() -> Result<()>,
) -> Result<()> {
    ensure_queue_active(retired)?;
    let result = order().and_then(|()| release());
    if result.is_err() {
        retired.store(true, Ordering::Release);
    }
    result
}
// SAFETY: The D3D11 context's device is multithread-protected (`capture::Device::create`), D3D12
// fences are free-threaded, and all else is used only through `&mut self`.
unsafe impl Send for Returns {}
impl Returns {
    pub(crate) fn new(compute: Arc<Compute>, gpu: &crate::capture::Device) -> Result<Self> {
        compute.ensure_active()?;
        let device: ID3D11Device5 = gpu.device.cast()?;
        Ok(Self {
            acquired: shared_fence(&compute, &device)?,
            drained: shared_fence(&compute, &device)?,
            compute,
            context: gpu.context.cast()?,
            value: 0,
            imported: Vec::new(),
        })
    }
    /// Make the shared texture behind `handle` readable by compute work.
    pub(crate) fn import(&mut self, texture: &ID3D11Texture2D, handle: HANDLE) -> Result<()> {
        self.compute.import(texture, handle)?;
        self.imported.push(texture.clone());
        Ok(())
    }
    /// The D3D11 device has just taken a texture's keyed mutex: when compute
    /// work may read it, and a shared flag marked if any compute read runs.
    pub(crate) fn acquired(&mut self) -> Result<(Ready, Arc<AtomicBool>)> {
        self.compute.ensure_active()?;
        self.value += 1;
        // SAFETY: The fence was opened on this context's device, which is multithread-protected.
        unsafe {
            self.context
                .Signal(&self.acquired.1, self.value)
                .inspect_err(|_| self.compute.retire())?;
            self.context.Flush();
        }
        let compute_read = Arc::new(AtomicBool::new(false));
        Ok((
            Ready {
                fence: self.acquired.0.clone(),
                value: self.value,
                device: self.compute.device.as_raw() as usize,
                readers: None,
                reader_fence: None,
                compute_read: Some(compute_read.clone()),
            },
            compute_read,
        ))
    }
    pub(crate) fn is_stuck(&self) -> bool {
        self.compute.is_stuck()
    }
    /// Release `mutex` with `key`. When `compute_read` is true, waits for all
    /// compute work submitted so far before releasing; otherwise no compute
    /// work read the texture, so D3D11 releases the mutex without queueing a
    /// compute-queue `Signal` and D3D11 `Wait`.
    pub(crate) fn hand_back(
        &mut self,
        mutex: &IDXGIKeyedMutex,
        key: u64,
        compute_read: bool,
    ) -> Result<()> {
        if !compute_read {
            // SAFETY: The caller holds `mutex` and releases it only here; no
            // compute work read this texture, and `context` is live and
            // multithread-protected.
            let released = unsafe {
                mutex
                    .ReleaseSync(key)
                    .context("return shared texture mutex")
            };
            // SAFETY: The context is live and multithread-protected.
            unsafe { self.context.Flush() };
            return released;
        }
        // SAFETY: Both fences are on the compute device and this context's device; the caller holds
        // `mutex` and releases it only here.
        let returned = return_after_reads(
            &self.compute.stuck,
            || unsafe {
                // Advance first only to allocate a unique signal value on the fence, then signal
                // before ordering the context wait; a failed Signal retires the compute queue.
                self.value += 1;
                let value = self.value;
                self.compute
                    .queue
                    .Signal(&self.drained.0, value)
                    .and_then(|()| self.context.Wait(&self.drained.1, value))
                    .context("order shared texture return after GPU readers")
            },
            || {
                // SAFETY: Caller holds `mutex` and releases it exactly once here.
                unsafe {
                    mutex
                        .ReleaseSync(key)
                        .context("return shared texture mutex")
                }
            },
        );
        // SAFETY: The context is live and multithread-protected. Flush an enqueued
        // wait/release even when a later operation failed; no failed slot is reused.
        unsafe { self.context.Flush() };
        returned
    }
}

/// A keyed-mutex shared texture lent via [`Returns`]. Hands the mutex back on
/// drop, skipping the compute-queue drain `Signal` when no compute work read it.
pub(crate) struct KeyedLease {
    mutex: IDXGIKeyedMutex,
    returns: Arc<Mutex<Returns>>,
    compute_read: Arc<AtomicBool>,
    key: u64,
}
impl KeyedLease {
    pub(crate) fn new(
        mutex: IDXGIKeyedMutex,
        returns: Arc<Mutex<Returns>>,
        compute_read: Arc<AtomicBool>,
        key: u64,
    ) -> Self {
        Self {
            mutex,
            returns,
            compute_read,
            key,
        }
    }
    pub(crate) fn hand_back(&self) -> Result<()> {
        let read = self.compute_read.load(Ordering::Acquire);
        self.returns
            .lock()
            .unwrap()
            .hand_back(&self.mutex, self.key, read)
    }
}
impl Drop for Returns {
    fn drop(&mut self) {
        // `hand_back` queues `compute.queue.Signal(&self.drained.0, value)` right
        // before the last lease can drop `Returns`. Keep the shared fences,
        // context and imported resources alive until the compute queue drains.
        let mut work = RetainedWork::new(&self.compute, &self.compute.queue);
        work.keep(&self.acquired.0);
        work.keep(&self.acquired.1);
        work.keep(&self.drained.0);
        work.keep(&self.drained.1);
        work.keep(&self.context);
        for texture in self.imported.drain(..) {
            work.keep(&texture);
            for (d3d11, d3d12) in self.compute.take_forgotten(&texture) {
                work.keep(&d3d11);
                work.keep(&d3d12);
            }
        }
        work.finish(&self.compute);
    }
}

/// Copies Desktop Duplication frames on a compute queue of their own, in
/// order with the capture's D3D11 device but without the graphics engine.
///
/// Duplication hands a frame over while DWM's copy into it may still be
/// running; the D3D11 device waits for that copy through the frame's keyed
/// mutex, which D3D12 cannot take. Copying without that wait read stale or
/// torn frames (a fifth of them idle, over half beside a game;
/// `examples/ddx_sync_probe.rs`). So the D3D11 context signals a fence after
/// its keyed-mutex wait, the copy waits for that fence on the GPU, and the
/// D3D11 context waits for the copy before it hands the frame back to DWM.
/// Fence waits and signals take no time on the graphics engine, and nothing
/// blocks the capture thread: blocking it until DWM finished held the frame
/// from DWM meanwhile and halved the frame rate beside a game.
/// Above this many remembered source keys, [`Handoff::open`] prunes keys
/// the adapter-wide `Compute::opened` cache (capacity 16) no longer holds:
/// at `Handoff` drop those keys need no cleanup because the cache already
/// released them, so remembering them only grew the set for the session.
const OPENED_KEYS_PRUNE_BOUND: usize = 32;

/// Drop `remembered` keys absent from `live`; returns how many were dropped.
fn prune_opened_keys(remembered: &mut HashSet<usize>, live: &HashSet<usize>) -> usize {
    let before = remembered.len();
    remembered.retain(|key| live.contains(key));
    before - remembered.len()
}

/// Remove `key` from `Handoff`'s per-capture maps (`imported`, `readers`, `opened`).
fn forget_local_key<I, R>(
    imported: &mut HashMap<usize, I>,
    readers: &mut HashMap<usize, R>,
    opened: &mut HashSet<usize>,
    key: usize,
) -> Option<I> {
    readers.remove(&key);
    opened.remove(&key);
    imported.remove(&key)
}

/// Remove `keys` from `opened`, advance `epoch` when any entry was evicted, and
/// return the evicted values so COM references drop strictly outside the
/// `opened` lock and after `epoch` advances.
fn take_opened_keys<V>(
    opened: &Mutex<OpenedCache<V>>,
    epoch: &AtomicU64,
    keys: &HashSet<usize>,
) -> Vec<V> {
    if keys.is_empty() {
        return Vec::new();
    }
    let mut guard = opened.lock().unwrap();
    let mut evicted = Vec::with_capacity(keys.len().min(guard.len()));
    for key in keys {
        if let Some(pair) = guard.remove(key) {
            evicted.push(pair);
        }
    }
    if !evicted.is_empty() {
        epoch.fetch_add(1, Ordering::Release);
    }
    evicted
}

pub struct Handoff {
    compute: Arc<Compute>,
    pub(super) queue: ID3D12CommandQueue,
    /// Signalled by the D3D11 context once it holds the frame.
    acquired: (ID3D12Fence, ID3D11Fence),
    /// Signalled by the copy queue once the frame is copied.
    copied: (ID3D12Fence, ID3D11Fence),
    context: ID3D11DeviceContext4,
    value: u64,
    /// Command lists, each with the value of the copy that last used it and
    /// the resources that copy reads and writes, kept until it has run.
    #[allow(clippy::type_complexity)]
    lists: Vec<(
        ID3D12CommandAllocator,
        ID3D12GraphicsCommandList,
        u64,
        [Option<ID3D12Resource>; 2],
    )>,
    /// Foreign textures belong to this capture, not the adapter-wide cache.
    /// Releasing a helper must release its imported resources immediately.
    imported: HashMap<usize, (ID3D11Texture2D, ID3D12Resource)>,
    opened: HashSet<usize>,
    pub(super) readers: HashMap<usize, (ID3D11Texture2D, Arc<AtomicU64>)>,
}
// The context is only used by the capture that owns this, under the D3D11
// device's multithread protection; D3D12 objects are free-threaded.
// SAFETY: The D3D11 context's device is multithread-protected (`capture::Device::create`), and the
// command allocators and lists are used only through `&mut self` on one thread at a time.
unsafe impl Send for Handoff {}
impl Handoff {
    pub(crate) fn forget(&mut self, texture: &ID3D11Texture2D) {
        self.forget_key(texture.as_raw() as usize);
    }
    pub(crate) fn forget_key(&mut self, key: usize) {
        let _ = forget_local_key(&mut self.imported, &mut self.readers, &mut self.opened, key);
        self.compute.forget_key(key);
    }
    pub(crate) fn is_stuck(&self) -> bool {
        self.compute.is_stuck()
    }
    pub(crate) fn device_removed(&self) -> Option<crate::device_loss::DeviceLost> {
        crate::device_loss::DeviceLost::d3d12(&self.compute.device)
    }
    /// A helper already created this texture's NT handle. Import that handle
    /// instead of calling CreateSharedHandle a second time on the resource.
    pub(crate) fn import_shared(
        &mut self,
        texture: &ID3D11Texture2D,
        handle: HANDLE,
    ) -> Result<()> {
        self.compute.ensure_active()?;
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: `handle` is a live NT handle to `texture` that the caller owns, and `resource` is
        // a live local.
        unsafe {
            self.compute
                .device
                .OpenSharedHandle(handle, &mut resource)?;
        }
        self.imported.insert(
            texture.as_raw() as usize,
            (
                texture.clone(),
                resource.context("no imported shared resource")?,
            ),
        );
        Ok(())
    }
    fn open(&mut self, texture: &ID3D11Texture2D) -> Result<ID3D12Resource> {
        if let Some((_, resource)) = self.imported.get(&(texture.as_raw() as usize)) {
            Ok(resource.clone())
        } else {
            // Prune before inserting this key, so the key about to be
            // opened is remembered while it lives in `Compute::opened`;
            // keys the bounded cache already evicted need no drop-time
            // cleanup (see `OPENED_KEYS_PRUNE_BOUND`).
            if self.opened.len() > OPENED_KEYS_PRUNE_BOUND {
                prune_opened_keys(&mut self.opened, &self.compute.opened_keys());
            }
            self.opened.insert(texture.as_raw() as usize);
            self.compute.open(texture)
        }
    }
    pub fn new(compute: Arc<Compute>, gpu: &crate::capture::Device) -> Result<Self> {
        compute.ensure_active()?;
        let device: ID3D11Device5 = gpu.device.cast()?;
        let (queue, _) = compute_queue(&compute.device, compute.vendor_id, compute.amd_realtime)?;
        Ok(Self {
            acquired: shared_fence(&compute, &device)?,
            copied: shared_fence(&compute, &device)?,
            queue,
            compute,
            context: gpu.context.cast()?,
            value: 0,
            lists: Vec::new(),
            imported: HashMap::new(),
            opened: HashSet::new(),
            readers: HashMap::new(),
        })
    }
    /// Copy the frame the capture's D3D11 device holds into `destination`,
    /// a shared texture, cropped to `crop` when given. The copy completes
    /// when the result is ready; D3D11 work submitted after this call is
    /// ordered after it.
    pub fn copy(
        &mut self,
        destination: &ID3D11Texture2D,
        source: &ID3D11Texture2D,
        crop: Option<Crop>,
    ) -> Result<Ready> {
        self.compute.ensure_active()?;
        let readers = self
            .readers
            .entry(destination.as_raw() as usize)
            .or_insert_with(|| (destination.clone(), Arc::new(AtomicU64::new(0))))
            .1
            .clone();
        let destination = self.open(destination)?;
        let source = self.open(source)?;
        let list = self.list()?;
        self.value += 1;
        let value = self.value;
        // SAFETY: The list's last copy has finished, `resources` keeps both textures alive until it
        // runs again, and the D3D11 context is multithread-protected.
        unsafe {
            let (allocator, commands, last, resources) = &mut self.lists[list];
            allocator.Reset()?;
            commands.Reset(&*allocator, None)?;
            if let Some(crop) = crop {
                let destination_copy = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(destination.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                let source_copy = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(source.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                let box_ = crop.d3d12();
                commands.CopyTextureRegion(
                    &destination_copy,
                    0,
                    0,
                    0,
                    &source_copy,
                    Some(std::ptr::from_ref(&box_)),
                );
                drop(std::mem::ManuallyDrop::into_inner(
                    destination_copy.pResource,
                ));
                drop(std::mem::ManuallyDrop::into_inner(source_copy.pResource));
            } else {
                commands.CopyResource(&destination, &source);
            }
            // The adapter-wide cache may release its references while the copy
            // runs; freeing memory the GPU still reads can hang its engine.
            *resources = [Some(destination.clone()), Some(source.clone())];
            // Back to COMMON for the conversion queue and the D3D11 device.
            let mut barriers = [transition(
                &destination,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COMMON,
            )];
            commands.ResourceBarrier(&barriers);
            drop_barriers(&mut barriers);
            commands.Close()?;
            let submitted = (|| -> Result<()> {
                self.compute.ensure_active()?;
                self.context.Signal(&self.acquired.1, value)?;
                self.context.Flush();
                self.queue.Wait(&self.acquired.0, value)?;
                // A conversion may still read the pool texture being reused.
                self.queue
                    .Wait(&self.compute.fence, readers.load(Ordering::Acquire))?;
                let commands = ID3D12CommandList::clone(commands);
                // Once submitted, a failed signal must not leave the list
                // looking idle (or waiting for an ordinary, never-sent value).
                *last = u64::MAX;
                self.queue.ExecuteCommandLists(&[Some(commands)]);
                self.queue.Signal(&self.copied.0, value)?;
                *last = value;
                // Releasing the frame to DWM, and D3D11 readers of the copy,
                // come after it. Submitted now, so release cannot overtake it.
                self.context.Wait(&self.copied.1, value)?;
                self.context.Flush();
                Ok(())
            })();
            submitted.inspect_err(|_| self.compute.retire())?;
        }
        Ok(Ready {
            fence: self.copied.0.clone(),
            value,
            device: self.compute.device.as_raw() as usize,
            readers: Some(readers),
            reader_fence: Some(self.compute.fence.clone()),
            compute_read: None,
        })
    }
    /// A command list the copy queue has finished with.
    fn list(&mut self) -> Result<usize> {
        // SAFETY: `copied.0` is a live D3D12 fence owned by this handoff; GetCompletedValue only
        // reads it.
        let done = completed_value(unsafe { self.copied.0.GetCompletedValue() })?;
        if let Some(index) = self.lists.iter().position(|(_, _, last, _)| *last <= done) {
            return Ok(index);
        }
        if self.lists.len() < 8 {
            // SAFETY: `compute.device` is a live D3D12 device, and the new list records into the
            // allocator created with it just before.
            unsafe {
                let allocator: ID3D12CommandAllocator = self
                    .compute
                    .device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)?;
                let list: ID3D12GraphicsCommandList = self.compute.device.CreateCommandList(
                    0,
                    D3D12_COMMAND_LIST_TYPE_COMPUTE,
                    &allocator,
                    None,
                )?;
                list.Close()?;
                self.lists.push((allocator, list, 0, [None, None]));
            }
            return Ok(self.lists.len() - 1);
        }
        // Eight frames behind: DWM's copies are not finishing.
        bail!("capture copies stopped completing")
    }
}
impl Drop for Handoff {
    fn drop(&mut self) {
        // A final marker covers a copy whose normal Signal failed as well.
        // Keep all command storage and both sides of shared fences until it
        // completes; an expired CPU wait is never permission to free them.
        let mut work = RetainedWork::new(&self.compute, &self.queue);
        work.keep(&self.acquired.0);
        work.keep(&self.acquired.1);
        work.keep(&self.copied.0);
        work.keep(&self.copied.1);
        work.keep(&self.context);
        for (allocator, list, _, resources) in &self.lists {
            work.keep(allocator);
            work.keep(list);
            for resource in resources.iter().flatten() {
                work.keep(resource);
            }
        }
        for (texture, resource) in self.imported.values() {
            work.keep(texture);
            work.keep(resource);
        }
        for (texture, _) in self.readers.values() {
            work.keep(texture);
            for (d3d11, d3d12) in self.compute.take_forgotten(texture) {
                work.keep(&d3d11);
                work.keep(&d3d12);
            }
        }
        for (d3d11, d3d12) in take_opened_keys(
            &self.compute.opened,
            &self.compute.cache_epoch,
            &self.opened,
        ) {
            work.keep(&d3d11);
            work.keep(&d3d12);
        }
        work.finish(&self.compute);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        OPENED_KEYS_PRUNE_BOUND, OpenedCache, forget_local_key, prune_opened_keys, take_opened_keys,
    };
    use std::collections::{HashMap, HashSet};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    };

    #[test]
    fn pruning_remembers_only_keys_still_in_compute_opened_cache() {
        assert_eq!(OPENED_KEYS_PRUNE_BOUND, 32);
        let mut remembered: HashSet<usize> = (0..100).collect();
        let live: HashSet<usize> = [3, 41, 99].into_iter().collect();
        assert_eq!(prune_opened_keys(&mut remembered, &live), 97);
        assert_eq!(remembered, live);
        // Pruning again against the same live set drops nothing.
        assert_eq!(prune_opened_keys(&mut remembered, &live), 0);
        assert_eq!(remembered, live);
    }

    #[test]
    fn forget_local_key_evicts_imported_readers_and_opened() {
        let mut imported = HashMap::from([(10usize, "tex10"), (20, "tex20")]);
        let mut readers = HashMap::from([(10usize, "r10"), (20, "r20")]);
        let mut opened = HashSet::from([10usize, 20]);
        assert_eq!(
            forget_local_key(&mut imported, &mut readers, &mut opened, 10),
            Some("tex10")
        );
        assert!(!imported.contains_key(&10));
        assert!(!readers.contains_key(&10));
        assert!(!opened.contains(&10));
        assert!(imported.contains_key(&20));
    }

    #[test]
    fn take_opened_keys_advances_epoch_and_unlocks_before_dropping_entries() {
        struct DropCheck {
            opened: Arc<Mutex<OpenedCache<DropCheck>>>,
            epoch: Arc<AtomicU64>,
            expected_epoch: Arc<AtomicU64>,
            drops: Arc<AtomicUsize>,
        }
        impl Drop for DropCheck {
            fn drop(&mut self) {
                assert!(
                    self.opened.try_lock().is_ok(),
                    "COM references must drop outside Compute::opened lock"
                );
                assert_eq!(
                    self.epoch.load(Ordering::Acquire),
                    self.expected_epoch.load(Ordering::Acquire),
                    "cache_epoch must advance before COM references drop"
                );
                self.drops.fetch_add(1, Ordering::Relaxed);
            }
        }

        let opened = Arc::new(Mutex::new(OpenedCache::new(16)));
        let epoch = Arc::new(AtomicU64::new(0));
        let expected_epoch = Arc::new(AtomicU64::new(1));
        let drops = Arc::new(AtomicUsize::new(0));
        {
            let mut guard = opened.lock().unwrap();
            let _ = guard.insert_and_evict(
                1,
                DropCheck {
                    opened: opened.clone(),
                    epoch: epoch.clone(),
                    expected_epoch: expected_epoch.clone(),
                    drops: drops.clone(),
                },
            );
            let _ = guard.insert_and_evict(
                2,
                DropCheck {
                    opened: opened.clone(),
                    epoch: epoch.clone(),
                    expected_epoch: expected_epoch.clone(),
                    drops: drops.clone(),
                },
            );
        }
        let keys = HashSet::from([1usize, 999]);
        let evicted = take_opened_keys(&opened, &epoch, &keys);
        assert_eq!(evicted.len(), 1);
        assert_eq!(epoch.load(Ordering::Acquire), 1);
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        drop(evicted);
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert_eq!(opened.lock().unwrap().len(), 1);
        // Removing missing keys does not bump `cache_epoch`.
        let missing = HashSet::from([555usize]);
        assert!(take_opened_keys(&opened, &epoch, &missing).is_empty());
        assert_eq!(epoch.load(Ordering::Acquire), 1);
        // Evict remaining entry outside the lock before `opened` drops.
        expected_epoch.store(2, Ordering::Release);
        let rest = take_opened_keys(&opened, &epoch, &HashSet::from([2usize]));
        assert_eq!(rest.len(), 1);
        drop(rest);
        assert_eq!(drops.load(Ordering::Relaxed), 2);
    }
}
