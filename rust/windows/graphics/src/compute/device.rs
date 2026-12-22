//! D3D12 compute device, command queue, fence synchronization and shared texture cache.

use super::*;

/// Whether the compute queue can open `texture` (an NT-handle shared one).
pub fn shareable(texture: &ID3D11Texture2D) -> bool {
    let mut desc = windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `texture` is a live texture and `desc` is a live local that GetDesc fills.
    unsafe { texture.GetDesc(&mut desc) };
    desc.MiscFlags
        & windows::Win32::Graphics::Direct3D11::D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0 as u32
        != 0
}

/// Maximum number of shared D3D11/D3D12 texture pairs retained in [`Compute::opened`].
/// Sized above active multi-stream capture pools + enhancers so steady working sets
/// never thrash, while LRU + idle eviction keeps stale 4K HDR textures from pinning VRAM.
pub(super) const OPENED_CACHE_CAPACITY: usize = 16;

/// Number of cache opens after which an untouched [`Compute::opened`] entry is
/// proactively evicted so stale textures from resized or closed pools are freed
/// promptly even when steady-state capture hits the cache every frame.
pub(super) const OPENED_CACHE_IDLE: u64 = 120;

/// Maximum number of foreign (another process's shared) texture pairs
/// retained in [`Compute::foreign`]. Sized above realistic multi-monitor
/// `idd-push` (8 slots × 2 during reshape) + WGC helper (4 slots) topologies
/// with no idle eviction so live caller-owned imports are never evicted while
/// another monitor churns, yet still bounded against forgotten entries.
pub(super) const FOREIGN_CACHE_CAPACITY: usize = 64;

/// Bounded single-eviction LRU map keyed by raw COM pointer (`usize`), with
/// idle-age eviction matching `gpu_color::view_cache`.
pub(super) struct OpenedCache<V> {
    entries: HashMap<usize, (V, u64)>,
    tick: u64,
    capacity: usize,
    idle_limit: u64,
}

impl<V> OpenedCache<V> {
    pub(super) fn new(capacity: usize) -> Self {
        Self::with_idle_limit(capacity, OPENED_CACHE_IDLE)
    }

    pub(super) fn with_idle_limit(capacity: usize, idle_limit: u64) -> Self {
        Self {
            entries: HashMap::with_capacity(capacity),
            tick: 0,
            capacity: capacity.max(1),
            idle_limit: idle_limit.max(1),
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn contains_key(&self, key: &usize) -> bool {
        self.entries.contains_key(key)
    }

    pub(super) fn keys(&self) -> HashSet<usize> {
        self.entries.keys().copied().collect()
    }

    pub(super) fn get(&mut self, key: &usize) -> Option<&V> {
        if !self.entries.contains_key(key) {
            return None;
        }
        let used = self.next_tick();
        let entry = self.entries.get_mut(key).expect("checked above");
        entry.1 = used;
        Some(&entry.0)
    }

    /// Evict entries untouched for at least `idle_limit` opens, excluding `keep`.
    pub(super) fn evict_idle(&mut self, keep: Option<usize>) -> Vec<(usize, V)> {
        let now = self.tick;
        let stale: Vec<usize> = self
            .entries
            .iter()
            .filter_map(|(&k, (_, used))| {
                (Some(k) != keep && now.wrapping_sub(*used) >= self.idle_limit).then_some(k)
            })
            .collect();
        let mut evicted = Vec::with_capacity(stale.len());
        for k in stale {
            if let Some((val, _)) = self.entries.remove(&k) {
                evicted.push((k, val));
            }
        }
        evicted
    }

    /// Insert `(key, value)`, evicting only the single least-recently-used entry
    /// if the cache is already at capacity. Returns the evicted `(key, value)`
    /// when an eviction occurred (or `None` when no existing entry was evicted).
    #[cfg(test)]
    pub(super) fn insert(&mut self, key: usize, value: V) -> Option<(usize, V)> {
        let mut evicted = None;
        if !self.entries.contains_key(&key)
            && self.entries.len() >= self.capacity
            && let Some((&oldest_key, _)) = self.entries.iter().min_by_key(|(_, (_, used))| *used)
            && let Some((old_val, _)) = self.entries.remove(&oldest_key)
        {
            evicted = Some((oldest_key, old_val));
        }
        let used = self.next_tick();
        self.entries.insert(key, (value, used));
        evicted
    }

    /// Insert `(key, value)`, proactively evicting entries idle for at least
    /// `idle_limit` opens and then the single least-recently-used entry if still
    /// at capacity. Returns every evicted `(key, value)` so the caller can drop
    /// them outside the cache lock and after advancing `cache_epoch`.
    pub(super) fn insert_and_evict(&mut self, key: usize, value: V) -> Vec<(usize, V)> {
        let used = self.next_tick();
        let mut evicted = self.evict_idle(Some(key));
        if !self.entries.contains_key(&key)
            && self.entries.len() >= self.capacity
            && let Some((&oldest_key, _)) = self.entries.iter().min_by_key(|(_, (_, u))| *u)
            && let Some((old_val, _)) = self.entries.remove(&oldest_key)
        {
            evicted.push((oldest_key, old_val));
        }
        self.entries.insert(key, (value, used));
        evicted
    }

    pub(super) fn remove(&mut self, key: &usize) -> Option<V> {
        self.entries.remove(key).map(|(v, _)| v)
    }

    pub(super) fn drain(&mut self) -> impl Iterator<Item = (usize, V)> + '_ {
        self.entries.drain().map(|(k, (v, _))| (k, v))
    }
}

/// A D3D12 device on the capture GPU with one compute queue and its fence.
pub struct Compute {
    pub device: ID3D12Device,
    pub queue: ID3D12CommandQueue,
    pub fence: ID3D12Fence,
    pub(super) next: Mutex<u64>,
    /// D3D11 textures already opened here, by their COM pointer (bounded LRU).
    pub(super) opened: Mutex<OpenedCache<(ID3D11Texture2D, ID3D12Resource)>>,
    /// Textures another process created and shared, opened from its handle
    /// (CreateSharedHandle cannot share them again); kept until forgotten
    /// or evicted from the bounded LRU cache.
    pub(super) foreign: Mutex<OpenedCache<(ID3D11Texture2D, ID3D12Resource)>>,
    /// Fast path for [`Self::open`]: skip locking `foreign` while empty.
    pub(super) has_foreign: std::sync::atomic::AtomicBool,
    /// Incremented whenever an entry is removed from `opened` or `foreign`,
    /// invalidating cached per-slot source SRV keys against COM address reuse.
    pub(super) cache_epoch: AtomicU64,
    pub priority: i32,
    /// PCI vendor ID of the adapter this D3D12 compute device runs on.
    pub(super) vendor_id: u32,
    /// Whether `amd_realtime_gpu_priority` was requested for this compute context.
    pub(super) amd_realtime: bool,
    /// Set when the queue cannot safely be reused after an ordering error or timeout.
    pub(super) stuck: std::sync::atomic::AtomicBool,
}

/// How long a compute queue made after a GPU reset waits for a fresh D3D12 device. D3D12 hands
/// out one device per adapter while anything holds it, so until the reset device's last
/// references are gone (an encoder or capture being released, retained work) it returns the
/// removed one. On the RX 7900 XT a fresh one came about 400 ms after the reset.
pub(super) const FRESH_DEVICE_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);
pub(super) const FRESH_DEVICE_RETRY: std::time::Duration = std::time::Duration::from_millis(50);

/// Runs `create` again while it fails with a lost device, until `deadline`: what
/// [`Compute::new`] does after a reset. The result, and how many times it was asked again.
pub(super) fn retry_lost_device<T>(
    deadline: std::time::Instant,
    retry: std::time::Duration,
    mut create: impl FnMut() -> Result<T>,
) -> (Result<T>, u32) {
    let mut again = 0;
    loop {
        match create() {
            Err(error)
                if crate::device_loss::DeviceLost::from_error(&error).is_some()
                    && std::time::Instant::now() + retry < deadline =>
            {
                again += 1;
                std::thread::sleep(retry);
            }
            result => return (result, again),
        }
    }
}
// D3D12 devices, queues and fences are free-threaded; the rest is locked.
// SAFETY: The D3D12 device, queue and fence are free-threaded, the cached D3D11 textures and D3D12
// resources are only touched under `opened`'s and `foreign`'s locks, and `next` is a mutex.
unsafe impl Send for Compute {}
// SAFETY: `&self` methods call only free-threaded D3D12 methods and change state only through the
// mutexes and the atomic.
unsafe impl Sync for Compute {}
/// Submit a slot's recorded list with `execute` once `ordered` says the queue
/// waits for its inputs, and keep the slot's `fence` for its list. When the
/// ordering failed nothing reaches the queue, and the slot keeps the finished
/// fence of its last conversion: `u64::MAX` there would make its next use
/// wait two seconds for a value nothing signals and mark the queue stuck. A
/// failed submission may have reached the queue, so the slot stays in flight.
/// `mark` counts what else the list reads as in flight (the couch menu's
/// texture and upload), by the same rule.
pub(super) fn submit_slot(
    fence: &mut u64,
    ordered: Result<()>,
    mark: impl FnOnce(),
    execute: impl FnOnce() -> Result<u64>,
) -> Result<u64> {
    ordered?;
    mark();
    *fence = u64::MAX;
    *fence = execute()?;
    Ok(*fence)
}
pub(super) fn completed_value(value: u64) -> Result<u64> {
    // D3D12 signals UINT64_MAX on device removal, including shared fences.
    if value == u64::MAX {
        return Err(crate::device_loss::DeviceLost(DXGI_ERROR_DEVICE_REMOVED.0).into());
    }
    Ok(value)
}
/// AMF owns these states while encoding, but the next transition runs on a
/// compute command list. Never pass a video/graphics-only state to that queue.
/// See DirectX-Specs/CPUEfficiency, "State support by command-list type".
pub(super) fn ensure_compute_texture_state(state: D3D12_RESOURCE_STATES) -> Result<()> {
    let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_COPY_SOURCE;
    let valid = state.0 & !read.0 == 0
        || state == D3D12_RESOURCE_STATE_UNORDERED_ACCESS
        || state == D3D12_RESOURCE_STATE_COPY_DEST;
    anyhow::ensure!(
        valid,
        "AMF input resource state {:#x} cannot transition on the compute queue",
        state.0 as u32
    );
    Ok(())
}
pub(super) fn ensure_queue_active(retired: &std::sync::atomic::AtomicBool) -> Result<()> {
    anyhow::ensure!(
        !retired.load(Ordering::Acquire),
        "shared compute queue is retired; reopen capture"
    );
    Ok(())
}
/// D3D12 compute queue priorities to try in order for `vendor`.
/// All adapters start at `HIGH` by default so compute conversion stays ahead of normal game work
/// without triggering realtime preemption contention on RDNA 4 / Adrenalin 26.11.2 (#256) or
/// starving 3D/Vulkan game contexts under Windows HAGS on NVIDIA (#249). AMD adapters request
/// `GLOBAL_REALTIME` first only when `amd_realtime` (`amd_realtime_gpu_priority = true`) is
/// explicitly enabled.
pub(super) fn queue_priorities(vendor: u32, amd_realtime: bool) -> &'static [i32] {
    const AMD_REALTIME_PRIORITIES: [i32; 3] = [
        D3D12_COMMAND_QUEUE_PRIORITY_GLOBAL_REALTIME.0,
        D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
        D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
    ];
    const DEFAULT_PRIORITIES: [i32; 2] = [
        D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
        D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
    ];
    if butterpollo_media_policy::encoder_gpu::is_amd(vendor) && amd_realtime {
        &AMD_REALTIME_PRIORITIES
    } else {
        &DEFAULT_PRIORITIES
    }
}

/// A compute queue at the highest priority appropriate for `vendor`, falling back cleanly
/// to lower priorities if Windows declines the request.
pub(super) fn compute_queue(
    device: &ID3D12Device,
    vendor: u32,
    amd_realtime: bool,
) -> Result<(ID3D12CommandQueue, i32)> {
    for &priority in queue_priorities(vendor, amd_realtime) {
        // SAFETY: `device` is a live D3D12 device and the queue description outlives the call.
        if let Ok(queue) = unsafe {
            device.CreateCommandQueue::<ID3D12CommandQueue>(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                Priority: priority,
                Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
                NodeMask: 0,
            })
        } {
            return Ok((queue, priority));
        }
    }
    bail!("no D3D12 compute queue")
}
impl Compute {
    /// A compute queue on the adapter with `luid`, on a D3D12 device that works: after a GPU
    /// reset it waits up to [`FRESH_DEVICE_WAIT`] for D3D12 to stop handing out the removed
    /// device, so compute conversion returns with the first encoder made after the reset
    /// instead of that encoder (and the capture) converting on the graphics queue.
    pub fn new(luid: LUID) -> Result<Arc<Self>> {
        Self::new_with_realtime(luid, false)
    }
    pub fn new_with_realtime(luid: LUID, amd_realtime: bool) -> Result<Arc<Self>> {
        let started = std::time::Instant::now();
        let (result, again) =
            retry_lost_device(started + FRESH_DEVICE_WAIT, FRESH_DEVICE_RETRY, || {
                Self::create(luid, amd_realtime)
            });
        if again > 0 {
            match &result {
                Ok(_) => tracing::info!(
                    waited_ms = started.elapsed().as_millis() as u64,
                    "compute queue on a fresh D3D12 device after the GPU reset"
                ),
                Err(error) => tracing::warn!(
                    error = %format!("{error:#}"),
                    waited_ms = started.elapsed().as_millis() as u64,
                    "D3D12 still hands out the reset device; no compute queue"
                ),
            }
        }
        result
    }
    pub(super) fn create(luid: LUID, amd_realtime: bool) -> Result<Arc<Self>> {
        allow_compute_generation(luid)?;
        // SAFETY: `adapter` comes from a live DXGI factory, the device out-parameter is a live
        // local checked for None, and the queue and fence are created on that device.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1()?;
            let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(luid)?;
            let vendor = adapter.GetDesc1().map(|desc| desc.VendorId).unwrap_or(0);
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)
                .context("D3D12 device for compute conversion")?;
            let device = device.context("no D3D12 device")?;
            // The reset device, still held elsewhere: asked again until it is let go.
            if let Some(loss) = crate::device_loss::DeviceLost::d3d12(&device) {
                return Err(anyhow::Error::new(loss)
                    .context("D3D12 returned the GPU's removed device for compute conversion"));
            }
            let (queue, priority) = compute_queue(&device, vendor, amd_realtime)?;
            let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            tracing::info!(
                vendor = format!("{vendor:#x}"),
                priority,
                "compute queue ready for colour conversion"
            );
            Ok(Arc::new(Self {
                device,
                queue,
                fence,
                next: Mutex::new(0),
                opened: Mutex::new(OpenedCache::new(OPENED_CACHE_CAPACITY)),
                foreign: Mutex::new(OpenedCache::with_idle_limit(
                    FOREIGN_CACHE_CAPACITY,
                    u64::MAX,
                )),
                has_foreign: std::sync::atomic::AtomicBool::new(false),
                cache_epoch: AtomicU64::new(0),
                priority,
                vendor_id: vendor,
                amd_realtime,
                stuck: std::sync::atomic::AtomicBool::new(false),
            }))
        }
    }
    /// The compute queue for the GPU a D3D11 device runs on, shared by the
    /// capture and the encoders on that GPU (default `HIGH` priority).
    pub fn for_device(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
    ) -> Result<Arc<Self>> {
        Self::for_device_with_realtime(device, false)
    }
    /// The compute queue for the GPU a D3D11 device runs on, honoring
    /// `amd_realtime_gpu_priority` from `config`.
    pub fn for_device_for_config(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        config: &butterpollo_config::config::Config,
    ) -> Result<Arc<Self>> {
        Self::for_device_with_realtime(device, crate::gpu_priority::amd_realtime(config))
    }
    /// The compute queue for the GPU a D3D11 device runs on, requesting
    /// `GLOBAL_REALTIME` on AMD only when `amd_realtime` is true.
    pub fn for_device_with_realtime(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        amd_realtime: bool,
    ) -> Result<Arc<Self>> {
        type Shared = Vec<((u32, i32, bool), std::sync::Weak<Compute>)>;
        static SHARED: Mutex<Shared> = Mutex::new(Vec::new());
        // SAFETY: `device` is a live D3D11 device, and GetAdapter and GetDesc only return owned
        // values.
        let (luid, vendor) = unsafe {
            let dxgi: IDXGIDevice = device.cast()?;
            let desc = dxgi.GetAdapter()?.GetDesc()?;
            (desc.AdapterLuid, desc.VendorId)
        };
        let wants_realtime = amd_realtime && butterpollo_media_policy::encoder_gpu::is_amd(vendor);
        let key = (luid.LowPart, luid.HighPart, wants_realtime);
        get_or_create_shared(
            &SHARED,
            key,
            |compute| {
                !compute.stuck.load(std::sync::atomic::Ordering::Acquire) && compute.completed(0)
            },
            || Self::new_with_realtime(luid, wants_realtime),
        )
    }
    /// Signal the fence after the work submitted so far; returns its value.
    #[cfg(test)]
    pub(super) fn signal(&self) -> Result<u64> {
        let mut next = self.next.lock().unwrap();
        // Advance only once the signal is queued: a value nothing will ever
        // signal would hold every later wait on it.
        // SAFETY: `queue` and `fence` were created on the same D3D12 device and live as long as
        // `self`.
        unsafe { self.queue.Signal(&self.fence, *next + 1) }.inspect_err(|_| self.retire())?;
        *next += 1;
        Ok(*next)
    }
    /// Run a closed command list; returns the fence value that follows it.
    pub(crate) fn execute(&self, list: &ID3D12GraphicsCommandList) -> Result<u64> {
        let mut next = self.next.lock().unwrap();
        self.ensure_active()?;
        // SAFETY: Callers pass a closed compute command list recorded on `self.device`, the queue's
        // device, and keep what it references alive until the returned fence value.
        unsafe {
            // The base interface by COM inheritance: no QueryInterface per frame.
            self.queue
                .ExecuteCommandLists(&[Some(ID3D12CommandList::clone(list))]);
        }
        // Keep execution and its monotonically increasing completion signal
        // together even when several encoders share this queue.
        // SAFETY: The queue and fence belong to this live device.
        unsafe { self.queue.Signal(&self.fence, *next + 1) }.inspect_err(|_| self.retire())?;
        *next += 1;
        Ok(*next)
    }
    pub fn completed(&self, value: u64) -> bool {
        // SAFETY: `fence` is a live D3D12 fence owned by `self`; GetCompletedValue only reads it.
        match completed_value(unsafe { self.fence.GetCompletedValue() }) {
            Ok(done) => done >= value,
            Err(_) => {
                self.stuck.store(true, std::sync::atomic::Ordering::Release);
                false
            }
        }
    }
    /// A wait or enqueue failed even if the device still reports itself healthy. Captures
    /// must reopen before submitting more work behind a queue with uncertain ordering.
    pub(crate) fn is_stuck(&self) -> bool {
        self.stuck.load(Ordering::Acquire)
    }
    /// Reject new work after an ordering failure, even when old fence values
    /// have completed. Completion alone does not make a retired queue reusable.
    /// This does not cancel calls already in progress; their resource ownership
    /// and completion fences still apply, and retirement must never wait on them.
    pub(super) fn ensure_active(&self) -> Result<()> {
        ensure_queue_active(&self.stuck)
    }
    /// Do not give this queue to a new capture or encoder. Work already submitted may
    /// still wait on an external fence after an enqueue error prevented its completion.
    pub(crate) fn retire(&self) {
        self.stuck.store(true, Ordering::Release);
    }
    /// Wait on the CPU until the queue has passed `value`. A queue that does
    /// not get there is not used again: [`Compute::for_device`] makes a new one.
    pub fn wait(&self, value: u64) -> Result<()> {
        let result = wait_fence(&self.fence, value);
        if result.is_err() {
            self.stuck.store(true, std::sync::atomic::Ordering::Release);
        }
        result
    }
    /// A shared D3D11 texture as a D3D12 resource on this device.
    pub fn open(&self, texture: &ID3D11Texture2D) -> Result<ID3D12Resource> {
        self.ensure_active()?;
        let key = texture.as_raw() as usize;
        if self.has_foreign.load(Ordering::Acquire) {
            let mut foreign = self.foreign.lock().unwrap();
            if let Some((_, resource)) = foreign.get(&key) {
                return Ok(resource.clone());
            }
        }
        {
            let mut opened = self.opened.lock().unwrap();
            if let Some((_, resource)) = opened.get(&key) {
                let resource = resource.clone();
                let evicted = opened.evict_idle(Some(key));
                if !evicted.is_empty() {
                    self.cache_epoch.fetch_add(1, Ordering::Release);
                }
                drop(opened);
                drop(evicted);
                return Ok(resource);
            }
        }
        // Create and open the shared handle without holding `opened`: the
        // driver calls can block, and every other converter would wait
        // behind them. A concurrent opener for the same texture then wins
        // the double-checked insert below and this copy is dropped outside
        // the lock.
        // SAFETY: `texture` is a live D3D11 texture on this GPU, the NT handle is closed exactly
        // once after OpenSharedHandle has used it, and `resource` is a live local.
        let resource = unsafe {
            let shared: IDXGIResource1 = texture.cast()?;
            let handle = shared
                .CreateSharedHandle(
                    None,
                    DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0,
                    None,
                )
                .context("sharing a captured texture with the compute queue")?;
            let mut resource: Option<ID3D12Resource> = None;
            let result = self.device.OpenSharedHandle(handle, &mut resource);
            let _ = CloseHandle(handle);
            result?;
            resource.context("no shared resource")?
        };
        let mut opened = self.opened.lock().unwrap();
        if let Some((_, existing)) = opened.get(&key) {
            let existing = existing.clone();
            drop(opened);
            drop(resource);
            return Ok(existing);
        }
        // Captures recycle a pool of textures; evict only the single
        // least-recently-used entry when full so active converters never
        // thrash SRVs, while keeping stale 4K HDR textures from pinning
        // gigabytes of video memory. Increment `cache_epoch` only when an
        // entry is actually evicted so COM pointer reuse cannot alias an
        // older cached SRV, and release the evicted COM references strictly
        // after advancing `cache_epoch` and unlocking `opened`.
        insert_opened_and_release(
            opened,
            &self.cache_epoch,
            key,
            (texture.clone(), resource.clone()),
        );
        Ok(resource)
    }
}

impl Compute {
    /// Open a texture another process shared through `handle`, so that
    /// `open` finds it until `forget`.
    pub(crate) fn import(&self, texture: &ID3D11Texture2D, handle: HANDLE) -> Result<()> {
        self.ensure_active()?;
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: `handle` is a live NT handle to `texture` that the caller owns, and `resource` is
        // a live local.
        unsafe {
            self.device.OpenSharedHandle(handle, &mut resource)?;
        }
        self.insert_foreign(
            texture.as_raw() as usize,
            (
                texture.clone(),
                resource.context("no imported shared resource")?,
            ),
        );
        Ok(())
    }
    /// Remember a foreign texture pair in the bounded cache, evicting the
    /// least-recently-used entry when full exactly as `opened` does: the
    /// evicted pair is dropped outside the lock, after `cache_epoch`
    /// advances. `has_foreign` is set while the lock is held, so a
    /// concurrent `open` fast-path check that sees it waits for the entry.
    pub(super) fn insert_foreign(&self, key: usize, pair: (ID3D11Texture2D, ID3D12Resource)) {
        let foreign = self.foreign.lock().unwrap();
        self.has_foreign.store(true, Ordering::Release);
        insert_opened_and_release(foreign, &self.cache_epoch, key, pair);
    }
    /// Keys of textures currently in the bounded `opened` cache, for
    /// callers remembering opened textures (`Handoff`) to drop keys the
    /// cache has already evicted instead of remembering them all session.
    pub(super) fn opened_keys(&self) -> HashSet<usize> {
        self.opened.lock().unwrap().keys()
    }
    pub(crate) fn forget(&self, texture: &ID3D11Texture2D) {
        let _ = self.take_forgotten(texture);
    }
    /// Forget a cached entry by its raw COM pointer key without requiring a
    /// live `ID3D11Texture2D` reference. Never dereferences `key`.
    pub(crate) fn forget_key(&self, key: usize) {
        let _ = self.take_forgotten_key(key);
    }
    /// Remove `texture` from this device's caches and return any cached D3D11/D3D12
    /// pairs so teardown can retain them until queued GPU work completes.
    pub(crate) fn take_forgotten(
        &self,
        texture: &ID3D11Texture2D,
    ) -> Vec<(ID3D11Texture2D, ID3D12Resource)> {
        self.take_forgotten_key(texture.as_raw() as usize)
    }
    fn take_forgotten_key(&self, key: usize) -> Vec<(ID3D11Texture2D, ID3D12Resource)> {
        let mut removed = Vec::new();
        if let Some(pair) = self.opened.lock().unwrap().remove(&key) {
            removed.push(pair);
        }
        if self.has_foreign.load(Ordering::Acquire) {
            let mut foreign = self.foreign.lock().unwrap();
            if let Some(pair) = foreign.remove(&key) {
                removed.push(pair);
            }
            self.has_foreign.store(foreign.len() > 0, Ordering::Release);
        }
        if !removed.is_empty() {
            self.cache_epoch.fetch_add(1, Ordering::Release);
        }
        removed
    }
    /// Drain every command, Wait and Signal queued on `self.queue` so no GPU work
    /// remains in flight before tearing down dependent objects on this device.
    pub(crate) fn wait_idle(&self) {
        if crate::device_loss::DeviceLost::d3d12(&self.device).is_some() {
            return;
        }
        RetainedWork::new(self, &self.queue).finish(self);
    }
}

impl Drop for Compute {
    fn drop(&mut self) {
        if crate::device_loss::DeviceLost::d3d12(&self.device).is_some() {
            return;
        }
        // Drain every queued Wait/Signal and keep cached shared resources alive
        // until the queue finishes, so destroying the last `Compute` never frees
        // the queue, device or imported textures behind in-flight GPU work.
        let mut work = RetainedWork::new(self, &self.queue);
        for (_, (d3d11, d3d12)) in self.opened.get_mut().unwrap().drain() {
            work.keep(&d3d11);
            work.keep(&d3d12);
        }
        for (_, (d3d11, d3d12)) in self.foreign.get_mut().unwrap().drain() {
            work.keep(&d3d11);
            work.keep(&d3d12);
        }
        work.finish(self);
    }
}

/// Inserts `(key, value)` into a locked [`OpenedCache`], advances `cache_epoch`
/// when an entry is evicted, drops the cache lock, and only then drops the
/// evicted value so COM `Release` runs outside the lock and strictly after
/// `cache_epoch` advances.
fn insert_opened_and_release<V>(
    mut opened: std::sync::MutexGuard<'_, OpenedCache<V>>,
    cache_epoch: &AtomicU64,
    key: usize,
    value: V,
) {
    let evicted = opened.insert_and_evict(key, value);
    if !evicted.is_empty() {
        cache_epoch.fetch_add(1, Ordering::Release);
    }
    drop(opened);
    drop(evicted);
}

/// Look up a healthy cached adapter entry under `cache`, releasing both the
/// mutex and any rejected entries BEFORE running `create` so D3D12 can drop a
/// removed device before `FRESH_DEVICE_WAIT` retries and concurrent adapters
/// are never blocked across sleeps.
fn get_or_create_shared<K: Copy + Eq, T>(
    cache: &Mutex<Vec<(K, std::sync::Weak<T>)>>,
    key: K,
    is_healthy: impl Fn(&T) -> bool,
    create: impl FnOnce() -> Result<Arc<T>>,
) -> Result<Arc<T>> {
    let mut rejected = Vec::new();
    {
        let mut shared = cache.lock().unwrap();
        shared.retain(|(_, entry)| entry.strong_count() > 0);
        for (owner, weak) in shared.iter() {
            if *owner != key {
                continue;
            }
            let Some(entry) = weak.upgrade() else {
                continue;
            };
            if is_healthy(&entry) {
                return Ok(entry);
            }
            rejected.push(entry);
        }
        if !rejected.is_empty() {
            shared.retain(|(owner, weak)| {
                *owner != key
                    || weak
                        .upgrade()
                        .is_none_or(|entry| !rejected.iter().any(|r| Arc::ptr_eq(r, &entry)))
            });
        }
    }
    drop(rejected);
    let created = create()?;
    let mut shared = cache.lock().unwrap();
    shared.retain(|(_, entry)| entry.strong_count() > 0);
    for (owner, weak) in shared.iter() {
        if *owner != key {
            continue;
        }
        if let Some(existing) = weak.upgrade()
            && is_healthy(&existing)
        {
            drop(shared);
            return Ok(existing);
        }
    }
    shared.push((key, Arc::downgrade(&created)));
    Ok(created)
}

#[cfg(test)]
mod shared_cache_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FakeDevice {
        healthy: AtomicBool,
        dropped: Arc<AtomicBool>,
    }
    impl Drop for FakeDevice {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::Release);
        }
    }

    #[test]
    fn rejected_removed_device_and_cache_lock_are_released_before_recreate() {
        let cache: Mutex<Vec<(u32, std::sync::Weak<FakeDevice>)>> = Mutex::new(Vec::new());
        let old_dropped = Arc::new(AtomicBool::new(false));
        let old = Arc::new(FakeDevice {
            healthy: AtomicBool::new(false),
            dropped: old_dropped.clone(),
        });
        cache.lock().unwrap().push((1, Arc::downgrade(&old)));
        // Drop our own handle inside `create`'s view by upgrading/unlinking: first test
        // when the cache's temporary upgrade is the last strong reference (concurrent drop).
        let weak_old = Arc::downgrade(&old);
        drop(old);
        // Re-populate with an entry whose only strong ref is owned by the test until upgraded.
        let old2_dropped = Arc::new(AtomicBool::new(false));
        let old2 = Arc::new(FakeDevice {
            healthy: AtomicBool::new(false),
            dropped: old2_dropped.clone(),
        });
        let weak_old2 = Arc::downgrade(&old2);
        cache.lock().unwrap().push((1, weak_old2.clone()));
        assert!(old_dropped.load(Ordering::Acquire));
        assert_eq!(weak_old.strong_count(), 0);
        // Simulate a removed device whose only surviving reference is dropped right after
        // lookup upgrades it (or held in `rejected`): `create` must see `strong_count == 1`
        // (only our outer handle, never an extra ref from `rejected`) and an unlocked cache.
        let new_dropped = Arc::new(AtomicBool::new(false));
        let fresh = get_or_create_shared(
            &cache,
            1,
            |d| d.healthy.load(Ordering::Acquire),
            || {
                assert!(
                    cache.try_lock().is_ok(),
                    "SHARED mutex must not be held during create()"
                );
                assert_eq!(
                    weak_old2.strong_count(),
                    1,
                    "rejected Arc must be dropped before create() retries D3D12CreateDevice"
                );
                Ok(Arc::new(FakeDevice {
                    healthy: AtomicBool::new(true),
                    dropped: new_dropped.clone(),
                }))
            },
        )
        .unwrap();
        assert!(fresh.healthy.load(Ordering::Acquire));
        drop(old2);
        assert!(old2_dropped.load(Ordering::Acquire));
        // Concurrent creator racing on the same adapter reuses the healthy winner.
        let winner = Arc::new(FakeDevice {
            healthy: AtomicBool::new(true),
            dropped: Arc::new(AtomicBool::new(false)),
        });
        let loser_dropped = Arc::new(AtomicBool::new(false));
        let got = get_or_create_shared(
            &cache,
            2,
            |d| d.healthy.load(Ordering::Acquire),
            || {
                cache.lock().unwrap().push((2, Arc::downgrade(&winner)));
                Ok(Arc::new(FakeDevice {
                    healthy: AtomicBool::new(true),
                    dropped: loser_dropped.clone(),
                }))
            },
        )
        .unwrap();
        assert!(Arc::ptr_eq(&got, &winner));
        assert!(loser_dropped.load(Ordering::Acquire));
    }

    #[test]
    fn opened_lru_evicts_only_least_recently_used_entry_and_bumps_epoch_only_on_eviction() {
        let mut cache = OpenedCache::new(3);
        let mut epoch = 0u64;
        for (key, val) in [(1, "a"), (2, "b"), (3, "c")] {
            if cache.insert(key, val).is_some() {
                epoch += 1;
            }
        }
        assert_eq!(cache.len(), 3);
        assert_eq!(epoch, 0, "filling up to capacity must not evict");

        // Touch key 1 so key 2 becomes the single least-recently-used entry.
        assert_eq!(cache.get(&1), Some(&"a"));

        // Inserting key 4 must evict ONLY key 2, keeping keys 1 and 3 intact.
        let evicted = cache.insert(4, "d");
        assert_eq!(evicted, Some((2, "b")));
        epoch += 1;
        assert_eq!(epoch, 1);
        assert_eq!(cache.len(), 3);
        assert!(cache.contains_key(&1));
        assert!(!cache.contains_key(&2));
        assert!(cache.contains_key(&3));
        assert!(cache.contains_key(&4));

        // Touching key 3 then inserting key 5 evicts key 1 (next oldest), keeping 3 and 4.
        assert_eq!(cache.get(&3), Some(&"c"));
        let evicted = cache.insert(5, "e");
        assert_eq!(evicted, Some((1, "a")));
        assert!(cache.contains_key(&3));
        assert!(cache.contains_key(&4));
        assert!(cache.contains_key(&5));

        // Removing an entry frees a slot so the next insert causes no eviction.
        assert_eq!(cache.remove(&4), Some("d"));
        assert_eq!(cache.insert(6, "f"), None);
        assert_eq!(cache.len(), 3);
    }

    #[test]
    fn evicted_opened_entry_drops_outside_lock_and_after_cache_epoch_advances() {
        struct DropOrderProbe {
            cache: Arc<Mutex<OpenedCache<DropOrderProbe>>>,
            cache_epoch: Arc<AtomicU64>,
            expected_epoch: u64,
            checked: Arc<AtomicBool>,
        }
        impl Drop for DropOrderProbe {
            fn drop(&mut self) {
                if self.expected_epoch > 0 {
                    assert!(
                        self.cache.try_lock().is_ok(),
                        "evicted entry must be dropped after releasing opened mutex"
                    );
                    assert_eq!(
                        self.cache_epoch.load(Ordering::Acquire),
                        self.expected_epoch,
                        "cache_epoch must advance before evicted COM resources are dropped"
                    );
                    self.checked.store(true, Ordering::Release);
                }
            }
        }

        let cache = Arc::new(Mutex::new(OpenedCache::new(1)));
        let cache_epoch = Arc::new(AtomicU64::new(0));
        let checked = Arc::new(AtomicBool::new(false));

        insert_opened_and_release(
            cache.lock().unwrap(),
            &cache_epoch,
            1,
            DropOrderProbe {
                cache: cache.clone(),
                cache_epoch: cache_epoch.clone(),
                expected_epoch: 1,
                checked: checked.clone(),
            },
        );
        assert_eq!(cache_epoch.load(Ordering::Acquire), 0);
        assert!(!checked.load(Ordering::Acquire));

        insert_opened_and_release(
            cache.lock().unwrap(),
            &cache_epoch,
            2,
            DropOrderProbe {
                cache: cache.clone(),
                cache_epoch: cache_epoch.clone(),
                expected_epoch: 0,
                checked: checked.clone(),
            },
        );
        assert_eq!(cache_epoch.load(Ordering::Acquire), 1);
        assert!(checked.load(Ordering::Acquire));
    }

    #[test]
    fn foreign_cache_holds_multi_monitor_working_sets_without_evicting_active_entries() {
        const { assert!(FOREIGN_CACHE_CAPACITY >= 48) };
        let mut cache = OpenedCache::with_idle_limit(FOREIGN_CACHE_CAPACITY, u64::MAX);
        for key in 1..=FOREIGN_CACHE_CAPACITY {
            assert!(cache.insert_and_evict(key, key).is_empty());
        }
        assert_eq!(cache.len(), FOREIGN_CACHE_CAPACITY);
        assert_eq!(
            cache.insert_and_evict(FOREIGN_CACHE_CAPACITY + 1, FOREIGN_CACHE_CAPACITY + 1),
            vec![(1, 1)],
            "only the least-recently-used foreign entry is evicted past capacity"
        );
        assert_eq!(cache.len(), FOREIGN_CACHE_CAPACITY);
        assert!(!cache.contains_key(&1));
        assert!(cache.contains_key(&(FOREIGN_CACHE_CAPACITY + 1)));
    }

    #[test]
    fn opened_cache_capacity_is_bounded_and_idle_entries_evict_on_hit_and_miss() {
        assert_eq!(OPENED_CACHE_CAPACITY, 16);
        assert_eq!(OPENED_CACHE_IDLE, 120);

        let mut cache = OpenedCache::with_idle_limit(8, 4);
        assert!(cache.insert_and_evict(1, "stale-a").is_empty());
        assert!(cache.insert_and_evict(2, "active").is_empty());
        assert!(cache.insert_and_evict(3, "stale-b").is_empty());

        // Repeated hits on key 2 age out keys 1 and 3 once tick - used >= 4.
        assert_eq!(cache.get(&2), Some(&"active"));
        assert!(cache.evict_idle(Some(2)).is_empty());
        assert_eq!(cache.get(&2), Some(&"active"));
        let evicted = cache.evict_idle(Some(2));
        assert_eq!(evicted, vec![(1, "stale-a")]);
        assert!(!cache.contains_key(&1));
        assert!(cache.contains_key(&2));
        assert!(cache.contains_key(&3));

        // Another hit + insert_and_evict evicts key 3 even though capacity (8) is not full.
        assert_eq!(cache.get(&2), Some(&"active"));
        let evicted = cache.insert_and_evict(4, "fresh");
        assert_eq!(evicted, vec![(3, "stale-b")]);
        assert!(!cache.contains_key(&3));
        assert!(cache.contains_key(&2));
        assert!(cache.contains_key(&4));
    }

    #[test]
    fn compute_queue_global_realtime_is_amd_opt_in_only() {
        assert_eq!(
            queue_priorities(0x1002, false),
            &[
                D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
            ]
        );
        assert_eq!(
            queue_priorities(0x1002, true),
            &[
                D3D12_COMMAND_QUEUE_PRIORITY_GLOBAL_REALTIME.0,
                D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
            ]
        );
        for vendor in [0x10de, 0x8086, 0] {
            for amd_rt in [false, true] {
                assert_eq!(
                    queue_priorities(vendor, amd_rt),
                    &[
                        D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                        D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
                    ],
                    "vendor {vendor:#x} must not request GLOBAL_REALTIME compute priority"
                );
            }
        }
    }

    #[test]
    #[ignore = "requires native D3D12"]
    fn live_compute_queue_defaults_to_high_and_caches_realtime_separately() -> Result<()> {
        let _com = crate::capture::ComGuard::new()?;
        let gpu = crate::capture::Device::new("")?;
        let default_cfg = butterpollo_config::config::Config::default();
        let default_compute = Compute::for_device_for_config(&gpu.device, &default_cfg)?;
        assert_eq!(
            default_compute.priority,
            D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0
        );
        assert!(!default_compute.amd_realtime);

        let opted_in =
            butterpollo_config::config::Config::parse("amd_realtime_gpu_priority = true\n")?;
        let realtime_compute = Compute::for_device_for_config(&gpu.device, &opted_in)?;
        if butterpollo_media_policy::encoder_gpu::is_amd(gpu.vendor) {
            assert!(!Arc::ptr_eq(&default_compute, &realtime_compute));
            assert!(realtime_compute.amd_realtime);
            assert!(
                realtime_compute.priority == D3D12_COMMAND_QUEUE_PRIORITY_GLOBAL_REALTIME.0
                    || realtime_compute.priority == D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                "unexpected AMD opt-in compute queue priority: {}",
                realtime_compute.priority
            );
        } else {
            assert!(Arc::ptr_eq(&default_compute, &realtime_compute));
            assert_eq!(
                realtime_compute.priority,
                D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0
            );
        }
        Ok(())
    }
}
