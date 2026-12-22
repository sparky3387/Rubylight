//! A swap-chain worker's D3D12 copy queue: the one queue that reads the swap chain's surfaces,
//! which IddCx 1.11 must be told about on every acquire (`IDARG_IN_RELEASEANDACQUIREBUFFER2::
//! pD3D12CommandQueue`) so it orders the OS's writes before these reads. Nothing else is
//! submitted to it, because the OS holds back whatever follows on that queue.
//!
//! A copy queue (`D3D12_COMMAND_LIST_TYPE_COPY`) rather than a direct/3D queue: the only work
//! is `CopyResource` between identical-format textures, so a GPU-saturating game's 3D graphics
//! queue is never in its way. Every resource a copy queue touches decays to `COMMON` when its
//! command list finishes, so no barriers are recorded, and the host's compute queue promotes
//! the textures it reads on its own.
//!
//! Command lists come from a small ring of allocators. One still on the GPU is never waited
//! for on the hot path: the copy is refused and the frame dropped, because the worker runs
//! inside the swap chain's window, which DWM waits on.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_FAIL, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_COPY, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAG_NONE,
    D3D12_COMMAND_QUEUE_PRIORITY_GLOBAL_REALTIME, D3D12_COMMAND_QUEUE_PRIORITY_HIGH,
    D3D12_FENCE_FLAG_NONE, ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue,
    ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::System::Threading::{ResetEvent, WaitForSingleObject};
use windows::core::{Error, HRESULT, Interface};

use crate::direct_3d_device::Direct3DDevice;
use crate::worker::OwnedHandle;

/// `DXGI_ERROR_DEVICE_REMOVED` (`0x887A0005`).
const DXGI_ERROR_DEVICE_REMOVED: HRESULT = HRESULT(0x887A_0005_u32 as i32);

/// Copies in flight before one is refused: at 240 Hz this is 33 ms of GPU time.
const LISTS: usize = 8;

/// Bounded GPU drain budget before releasing shared ring handles on ring close/teardown.
const GPU_DRAIN_MS: u32 = 1500;

/// Threshold of in-flight deferred copiers at or above which [`Copier::new`] refuses new
/// copy worker allocations while tracked ownership retains all outstanding copiers.
const DEFERRED_COPIER_CAP: usize = 8;

/// Poll interval for the background deferred-copier reaper thread.
const REAPER_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Bounded final wait in [`shutdown_deferred_reaper`] for in-flight deferred copiers to
/// finish or confirm hardware removal before stopping the reaper on power exit / unload.
const SHUTDOWN_REAP_BUDGET: Duration = Duration::from_millis(500);

/// Poll step during [`shutdown_deferred_reaper`]'s final bounded wait.
const SHUTDOWN_REAP_POLL: Duration = Duration::from_millis(25);

struct List {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    /// Pre-cast command list for `ExecuteCommandLists`, avoiding per-frame COM `QueryInterface`
    /// and reference-count churn on every frame copy.
    exec: [Option<ID3D12CommandList>; 1],
    /// The copy queue's own fence value this list's last submission signals.
    done: u64,
    /// Source and destination resources kept alive until `done` completes on the GPU.
    retained: Vec<ID3D12Resource>,
    /// External ring fence signaled after this list, kept alive until `done` completes.
    retained_fence: Option<ID3D12Fence>,
}

pub struct Copier {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    drain_event: OwnedHandle,
    value: u64,
    /// `true` whenever `ExecuteCommandLists` succeeded but our own `queue.Signal(&self.fence, ..)`
    /// subsequently failed, leaving GPU work in flight that is NOT covered by `self.value`.
    unsignaled_work: bool,
    lists: Vec<List>,
    next: usize,
}

/// Why [`Copier::copy`] submitted nothing.
#[derive(Debug)]
pub enum CopyError {
    /// The next command list is still on the GPU.
    Busy,
    /// Recording or submitting failed; the device may be lost.
    Failed(Error),
}

impl From<Error> for CopyError {
    fn from(e: Error) -> Self {
        Self::Failed(e)
    }
}

impl Copier {
    /// A copy queue on `device` at global realtime priority when `realtime` (falling back to
    /// high priority where the process may not raise it), so a GPU-saturating game does not
    /// starve the copy every frame depends on.
    pub fn new(device: &ID3D12Device, realtime: bool) -> Result<Self, Error> {
        let pending = reap_deferred_copiers();
        if pending >= DEFERRED_COPIER_CAP {
            dbglog!(
                "[rlvd] D3D12 deferred copier queue full ({pending}/{DEFERRED_COPIER_CAP}); refusing new copy worker allocation until in-flight GPU work completes"
            );
            return Err(Error::new(
                E_FAIL,
                "D3D12 deferred copier queue full; waiting for in-flight GPU work",
            ));
        }
        let queue = |priority| {
            let desc = D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                Priority: priority,
                Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
                NodeMask: 0,
            };
            // SAFETY: `desc` is a valid copy-queue description on the live device.
            unsafe { device.CreateCommandQueue::<ID3D12CommandQueue>(&desc) }
        };
        let high = D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0;
        let queue = if realtime {
            match queue(D3D12_COMMAND_QUEUE_PRIORITY_GLOBAL_REALTIME.0) {
                Ok(q) => {
                    dbglog!("[rlvd] copy queue: global realtime priority");
                    q
                }
                Err(e) => {
                    dbglog!(
                        "[rlvd] copy queue: global realtime priority refused ({e:?}); high priority instead"
                    );
                    queue(high)?
                }
            }
        } else {
            dbglog!("[rlvd] copy queue: high priority");
            queue(high)?
        };
        // SAFETY: a plain fence creation on the live device.
        let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE)? };
        let drain_event = OwnedHandle::event(false)
            .ok_or_else(|| Error::new(E_FAIL, "D3D12 drain event creation failed"))?;
        let mut lists = Vec::with_capacity(LISTS);
        for _ in 0..LISTS {
            // SAFETY: plain object creation on the live device; the list is created on its
            // allocator and closed at once, so the first `copy` can reset both.
            let list = unsafe {
                let allocator: ID3D12CommandAllocator =
                    device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
                list.Close()?;
                let cmd_list: ID3D12CommandList = list.cast()?;
                List {
                    allocator,
                    list,
                    exec: [Some(cmd_list)],
                    done: 0,
                    retained: Vec::with_capacity(2),
                    retained_fence: None,
                }
            };
            lists.push(list);
        }
        Ok(Self {
            queue,
            fence,
            drain_event,
            value: 0,
            unsignaled_work: false,
            lists,
            next: 0,
        })
    }

    pub fn queue(&self) -> &ID3D12CommandQueue {
        &self.queue
    }

    /// Copy each `(destination, source)` pair (same size and format) on the queue, then
    /// signal `signal` on it. Nothing is submitted on [`CopyError::Busy`] or command-list
    /// recording failure; if fence signaling fails after submission, the list and its
    /// retained resources stay pinned until completion or teardown.
    pub fn copy(
        &mut self,
        pairs: &[(&ID3D12Resource, &ID3D12Resource)],
        signal: Option<(&ID3D12Fence, u64)>,
    ) -> Result<(), CopyError> {
        // SAFETY: a plain read of this queue's own fence.
        let completed = unsafe { self.fence.GetCompletedValue() };
        if completed == u64::MAX {
            return Err(CopyError::Failed(Error::new(
                DXGI_ERROR_DEVICE_REMOVED,
                "D3D12 copy fence reported device removed",
            )));
        }
        for slot in &mut self.lists {
            if completed >= slot.done {
                slot.retained.clear();
                slot.retained_fence = None;
            }
        }
        let entry = &mut self.lists[self.next];
        if completed < entry.done {
            return Err(CopyError::Busy);
        }
        // SAFETY: the allocator's last submission finished (checked above), and only this
        // worker records on it. Every resource is live for the call, and copy queues need no
        // barriers (module docs).
        unsafe {
            entry.allocator.Reset()?;
            entry.list.Reset(&entry.allocator, None)?;
            for &(destination, source) in pairs {
                entry.list.CopyResource(destination, source);
            }
            entry.list.Close()?;
            self.queue.ExecuteCommandLists(&entry.exec);
        }
        // Keep every source, destination resource, and signaled external fence alive until this
        // list's fence completes.
        for &(destination, source) in pairs {
            entry.retained.push(ID3D12Resource::clone(destination));
            entry.retained.push(ID3D12Resource::clone(source));
        }
        entry.retained_fence = signal.map(|(fence, _)| ID3D12Fence::clone(fence));
        // Always signal our own fence even if the external ring fence fails, so `entry.done`
        // and `drain_gpu()` never stall waiting on an unsignaled fence value.
        let target = self.value + 1;
        // SAFETY: plain signals on this queue, of a fence the caller opened on the same device
        // and of its own fence.
        let external = unsafe {
            match signal {
                Some((fence, value)) => self.queue.Signal(fence, value),
                None => Ok(()),
            }
        };
        // SAFETY: plain signal of this queue's own fence.
        let internal = unsafe { self.queue.Signal(&self.fence, target) };
        if internal.is_ok() {
            self.value = target;
            entry.done = target;
            if self.unsignaled_work {
                // D3D12 copy-queue signals are strictly FIFO-ordered after all preceding
                // `ExecuteCommandLists` on the same queue: once `target` completes, any earlier
                // submission whose signal failed has also completed.
                for slot in &mut self.lists {
                    if slot.done == u64::MAX {
                        slot.done = target;
                    }
                }
                self.unsignaled_work = false;
            }
        } else {
            // Our own fence was not signaled after `ExecuteCommandLists`: record unsignaled
            // GPU work and pin this list so its allocator and retained resources are never
            // reset in flight; teardown will attempt a fresh `queue.Signal` before dropping.
            entry.done = u64::MAX;
            self.unsignaled_work = true;
        }
        self.next = (self.next + 1) % LISTS;
        external?;
        internal?;
        Ok(())
    }

    fn clear_retained(&mut self) {
        for entry in &mut self.lists {
            entry.retained.clear();
            entry.retained_fence = None;
        }
    }

    fn release_completed_at(&mut self, completed: u64) {
        for entry in &mut self.lists {
            if completed >= entry.done {
                entry.retained.clear();
                entry.retained_fence = None;
            }
        }
    }

    pub(crate) fn release_completed(&mut self) {
        // SAFETY: a plain read of this queue's own fence.
        let completed = unsafe { self.fence.GetCompletedValue() };
        if completed == u64::MAX {
            self.clear_retained();
            return;
        }
        self.release_completed_at(completed);
    }

    /// Non-blocking check whether every submitted copy on this queue has completed or the
    /// hardware device is confirmed removed (`GetDeviceRemovedReason() != S_OK`). If an earlier
    /// submission failed to signal our internal fence (`unsignaled_work`), attempts a fresh
    /// `queue.Signal` to bracket that work before checking completion.
    pub fn try_complete_or_removed(&mut self, device: &ID3D12Device) -> bool {
        // SAFETY: plain status query on the live D3D12 device.
        if unsafe { device.GetDeviceRemovedReason() }.is_err() {
            self.clear_retained();
            self.unsignaled_work = false;
            return true;
        }
        if self.unsignaled_work {
            let target = self.value + 1;
            // SAFETY: plain fence signal on this queue to bracket earlier unsignaled work.
            match unsafe { self.queue.Signal(&self.fence, target) } {
                Ok(()) => {
                    self.value = target;
                    for slot in &mut self.lists {
                        if slot.done == u64::MAX {
                            slot.done = target;
                        }
                    }
                    self.unsignaled_work = false;
                }
                Err(e) => {
                    dbglog!("[rlvd] D3D12 fresh queue.Signal over unsignaled work failed: {e:?}");
                    // SAFETY: plain status query on the live D3D12 device.
                    if unsafe { device.GetDeviceRemovedReason() }.is_err() {
                        self.clear_retained();
                        self.unsignaled_work = false;
                        return true;
                    }
                    self.release_completed();
                    return false;
                }
            }
        }
        if self.value == 0 {
            self.release_completed();
            return true;
        }
        // SAFETY: a plain read of this queue's own fence.
        let completed = unsafe { self.fence.GetCompletedValue() };
        if completed == u64::MAX {
            // `GetCompletedValue` returns `UINT64_MAX` on device removal; confirm on the device.
            // SAFETY: plain status query on the live D3D12 device.
            if unsafe { device.GetDeviceRemovedReason() }.is_err() {
                self.clear_retained();
                return true;
            }
            return false;
        }
        self.release_completed_at(completed);
        completed >= self.value
    }

    /// Wait (bounded by `GPU_DRAIN_MS`) until every submitted copy on this queue has completed,
    /// releasing retained resource references so shared ring textures, retained snapshots,
    /// and fences can be safely dropped on ring close, resize, or teardown. Returns `true`
    /// only when all GPU work finished or hardware device removal is confirmed
    /// (`GetDeviceRemovedReason() != S_OK`), and `false` on drain timeout or signaling error.
    pub fn drain_gpu(&mut self, device: &ID3D12Device) -> bool {
        if self.try_complete_or_removed(device) {
            return true;
        }
        if self.unsignaled_work {
            return false;
        }
        // Clear any stale signal left by an earlier timed-out wait before arming this target.
        // SAFETY: `self.drain_event` is our owned auto-reset event.
        let _ = unsafe { ResetEvent(self.drain_event.as_raw()) };
        // SAFETY: `self.drain_event` is our owned auto-reset event alive for the duration of the wait.
        if let Err(e) = unsafe {
            self.fence
                .SetEventOnCompletion(self.value, self.drain_event.as_raw())
        } {
            dbglog!("[rlvd] D3D12 drain SetEventOnCompletion failed: {e:?}");
            return self.try_complete_or_removed(device);
        }
        let deadline = Instant::now() + Duration::from_millis(u64::from(GPU_DRAIN_MS));
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let wait_ms = u32::try_from(remaining.as_millis()).unwrap_or(u32::MAX);
            // SAFETY: `self.drain_event` is live and waited synchronously.
            let waited = unsafe { WaitForSingleObject(self.drain_event.as_raw(), wait_ms) };
            if self.try_complete_or_removed(device) {
                return true;
            }
            if waited != WAIT_OBJECT_0 || Instant::now() >= deadline {
                dbglog!(
                    "[rlvd] D3D12 copy queue drain timed out ({:#x}, target={})",
                    waited.0,
                    self.value
                );
                return false;
            }
        }
    }
}

struct DeferredCopier {
    copier: Copier,
    device: Arc<Direct3DDevice>,
    d3d12: ID3D12Device,
}

impl DeferredCopier {
    fn try_reap(&mut self) -> bool {
        if self.copier.try_complete_or_removed(&self.d3d12) {
            // SAFETY: plain status query on the live D3D12 device.
            if unsafe { self.d3d12.GetDeviceRemovedReason() }.is_err() {
                self.device.mark_removed();
            }
            return true;
        }
        false
    }
}

struct DeferredReaperState {
    entries: Vec<DeferredCopier>,
    reaper_active: bool,
    stopping: bool,
    thread: Option<JoinHandle<()>>,
}

impl DeferredReaperState {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
            reaper_active: false,
            stopping: false,
            thread: None,
        }
    }
}

static DEFERRED_REAPER: Mutex<DeferredReaperState> = Mutex::new(DeferredReaperState::new());
static DEFERRED_REAPER_WAKE: Condvar = Condvar::new();

fn poll_deferred_locked(state: &mut DeferredReaperState) -> Vec<DeferredCopier> {
    let mut done = Vec::new();
    let mut index = 0;
    while index < state.entries.len() {
        if state.entries[index].try_reap() {
            done.push(state.entries.remove(index));
        } else {
            index += 1;
        }
    }
    done
}

fn reaper_loop() {
    loop {
        let (done, exit) = {
            let mut state = crate::registry::lock(&DEFERRED_REAPER);
            let done = poll_deferred_locked(&mut state);
            let exit = state.entries.is_empty() || state.stopping;
            if exit {
                state.reaper_active = false;
            }
            (done, exit)
        };
        drop(done);
        if exit {
            return;
        }
        let mut state = crate::registry::lock(&DEFERRED_REAPER);
        if state.entries.is_empty() || state.stopping {
            state.reaper_active = false;
            return;
        }
        let (mut state, _) = DEFERRED_REAPER_WAKE
            .wait_timeout(state, REAPER_POLL_INTERVAL)
            .unwrap_or_else(PoisonError::into_inner);
        if state.entries.is_empty() || state.stopping {
            state.reaper_active = false;
            return;
        }
    }
}

fn ensure_reaper_running_locked(state: &mut DeferredReaperState) -> Option<JoinHandle<()>> {
    if state.reaper_active || state.stopping || state.entries.is_empty() {
        return None;
    }
    let old_thread = state.thread.take();
    match thread::Builder::new()
        .name("rlvd-d3d12-reaper".into())
        .spawn(reaper_loop)
    {
        Ok(handle) => {
            state.reaper_active = true;
            state.thread = Some(handle);
        }
        Err(e) => dbglog!(
            "[rlvd] D3D12 deferred copier reaper spawn failed ({e}); will reap on next init/shutdown"
        ),
    }
    old_thread
}

/// Non-blocking poll of deferred D3D12 copiers, dropping those whose GPU work has now
/// completed or whose hardware device was confirmed removed. Returns the number of
/// still-pending deferred copiers remaining in the queue.
pub fn reap_deferred_copiers() -> usize {
    let mut old_thread = None;
    let (done, pending) = {
        let mut state = crate::registry::lock(&DEFERRED_REAPER);
        let done = poll_deferred_locked(&mut state);
        let pending = state.entries.len();
        if pending > 0 {
            old_thread = ensure_reaper_running_locked(&mut state);
        }
        (done, pending)
    };
    drop(done);
    if let Some(handle) = old_thread {
        let _ = handle.join();
    }
    pending
}

/// Defer dropping `copier` until its GPU commands finish or the hardware device is
/// confirmed removed (`GetDeviceRemovedReason() != S_OK`). Always retains tracked ownership
/// of live D3D12 textures, command allocators, and fences rather than dropping or leaking
/// them while commands may still be in flight.
pub fn defer_drop(mut copier: Copier, device: Arc<Direct3DDevice>, d3d12: ID3D12Device) {
    if copier.try_complete_or_removed(&d3d12) {
        // SAFETY: plain status query on the live D3D12 device.
        if unsafe { d3d12.GetDeviceRemovedReason() }.is_err() {
            device.mark_removed();
        }
        return;
    }
    let done;
    let old_thread;
    {
        let mut state = crate::registry::lock(&DEFERRED_REAPER);
        done = poll_deferred_locked(&mut state);
        state.entries.push(DeferredCopier {
            copier,
            device,
            d3d12,
        });
        let pending = state.entries.len();
        if pending >= DEFERRED_COPIER_CAP {
            dbglog!(
                "[rlvd] D3D12 copier drain incomplete on live device; deferred cleanup retained (queued={pending}/{DEFERRED_COPIER_CAP}; new copy workers blocked until drained)"
            );
        } else {
            dbglog!(
                "[rlvd] D3D12 copier drain incomplete on live device; deferred cleanup (queued={pending})"
            );
        }
        old_thread = ensure_reaper_running_locked(&mut state);
        DEFERRED_REAPER_WAKE.notify_one();
    }
    drop(done);
    if let Some(handle) = old_thread {
        let _ = handle.join();
    }
}

/// Stop and join the background deferred-copier reaper thread on power exit / device cleanup,
/// then perform a final bounded poll to drop entries whose GPU work finishes or whose device
/// is confirmed removed. Any still-live copiers remain safely owned in the static deferred
/// queue rather than being dropped in flight or forgotten.
pub fn shutdown_deferred_reaper() {
    let (handle, done) = {
        let mut state = crate::registry::lock(&DEFERRED_REAPER);
        state.stopping = true;
        DEFERRED_REAPER_WAKE.notify_all();
        let done = poll_deferred_locked(&mut state);
        (state.thread.take(), done)
    };
    drop(done);
    if let Some(handle) = handle {
        let _ = handle.join();
    }
    let deadline = Instant::now() + SHUTDOWN_REAP_BUDGET;
    loop {
        let (done_poll, empty) = {
            let mut state = crate::registry::lock(&DEFERRED_REAPER);
            let done_poll = poll_deferred_locked(&mut state);
            (done_poll, state.entries.is_empty())
        };
        drop(done_poll);
        if empty {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        thread::sleep(remaining.min(SHUTDOWN_REAP_POLL));
    }
    let (done_after, remaining) = {
        let mut state = crate::registry::lock(&DEFERRED_REAPER);
        state.stopping = false;
        let done_after = poll_deferred_locked(&mut state);
        (done_after, state.entries.len())
    };
    drop(done_after);
    if remaining > 0 {
        dbglog!(
            "[rlvd] D3D12 deferred copier reaper stopped with {remaining} still-live copier(s) retained safely"
        );
    }
}
