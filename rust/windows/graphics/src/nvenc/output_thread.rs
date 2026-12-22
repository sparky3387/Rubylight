//! Dedicated `nvenc-output` worker thread for asynchronous NVENC sessions
//! (`enableEncodeAsync == 1`, `nvEncodeAPI.h:3623-3716`).
//!
//! Offloads `WaitForSingleObject(completionEvent)`, `nvEncLockBitstream`,
//! write-combined bitstream copy into `frame_pool`, and `nvEncUnlockBitstream`
//! off the video stream thread so high-bitrate 4K/240+ Hz frames never stall
//! submission or packetization behind GPU-to-host readback copies.
//!
//! Threading invariants verified against `rust/windows/abi/include/nvEncodeAPI.h`:
//! - Only active when `enableEncodeAsync == 1`, `cuda.is_none()`, `d3d12.is_none()`,
//!   `!subframe`, and `!block_stats`.
//! - The worker processes `(outputBitstream, completionEvent)` strictly in FIFO
//!   submission order (`nvEncodeAPI.h:3627-3629,3702-3708`).
//! - `nvEncUnmapInputResource`, DPB tracking, and `nvEncReconfigureEncoder` /
//!   `nvEncDestroyEncoder` remain exclusively on the session thread.
//! - On teardown, [`OutputThread::stop`] signals `stop_event` and joins the
//!   worker before the session thread sends EOS or destroys the encoder.

use super::{COMPLETION_TIMEOUT, MAX_FRAME_BYTES, SUCCESS, check_raw};
use anyhow::{Result, bail};
use butterpollo_media_policy::nvenc::ApiVersion;
use butterpollo_win_abi::nvenc::*;
use std::{
    collections::VecDeque,
    ffi::c_void,
    ptr,
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::WaitForMultipleObjects,
};

/// Pause between non-blocking `nvEncLockBitstream` retries if the driver reports
/// `LOCK_BUSY` or `NEED_MORE_INPUT` right after signaling the completion event.
const LOCK_BUSY_PAUSE: Duration = Duration::from_micros(200);

// Written under the done lock. The session is the only consumer and can skip
// the lock while waiting for the worker. An exited worker can still have
// queued frames followed by the error that stopped it.
const WAITING: u8 = 0;
const AVAILABLE: u8 = 1;
const EXITED: u8 = 2;

/// One submitted async picture handed to the `nvenc-output` worker thread.
pub(super) struct OutputJob {
    pub(super) slot: usize,
    pub(super) frame: u64,
    pub(super) output: usize,
    pub(super) event: isize,
    pub(super) submitted: Instant,
    pub(super) headroom: usize,
}

/// Completed bitstream bytes extracted on the `nvenc-output` thread after
/// `nvEncUnlockBitstream` has already released the driver's output buffer.
pub(super) struct ExtractedBitstream {
    pub(super) slot: usize,
    pub(super) frame: u64,
    pub(super) idr: bool,
    pub(super) size: usize,
    pub(super) bytes: Vec<u8>,
    /// When the completion event signaled: the hardware was done.
    pub(super) ready_at: Instant,
}

struct Shared {
    jobs: Mutex<VecDeque<OutputJob>>,
    job_available: Condvar,
    done: Mutex<VecDeque<Result<ExtractedBitstream>>>,
    /// Manual-reset event set while `done` is non-empty or after the worker exits.
    ready: crate::timing::Signal,
    /// Manual-reset event set by [`OutputThread::stop`] so in-flight waits abort promptly.
    stop_event: crate::timing::Signal,
    stop: AtomicBool,
    output_state: AtomicU8,
}

/// Raw NVENC session pointer and function pointers passed to the output worker.
struct WorkerSession {
    raw: usize,
    functions: NV_ENCODE_API_FUNCTION_LIST,
    api: ApiVersion,
}

// SAFETY: `OutputThread::stop` joins the worker before `Session` destroys `raw`
// or unloads `Runtime`. Per `nvEncodeAPI.h:3623-3716`, in asynchronous mode
// (`enableEncodeAsync == 1`) a secondary worker thread may wait on each
// picture's `completionEvent` and call `nvEncLockBitstream` /
// `nvEncUnlockBitstream` in submission order while the main thread submits.
unsafe impl Send for WorkerSession {}

pub(super) struct OutputThread {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl OutputThread {
    /// Spawn a dedicated `nvenc-output` thread for an initialized async session.
    ///
    /// # Safety
    /// `raw` is an initialized async (`enableEncodeAsync == 1`) NVENC session on
    /// D3D11 (not CUDA/D3D12) that stays alive until [`Self::stop`] returns.
    pub(super) unsafe fn start(
        raw: *mut c_void,
        functions: NV_ENCODE_API_FUNCTION_LIST,
        api: ApiVersion,
    ) -> Result<Self> {
        let shared = Arc::new(Shared {
            jobs: Mutex::new(VecDeque::new()),
            job_available: Condvar::new(),
            done: Mutex::new(VecDeque::new()),
            ready: crate::timing::Signal::new()?,
            stop_event: crate::timing::Signal::new()?,
            stop: AtomicBool::new(false),
            output_state: AtomicU8::new(WAITING),
        });
        let worker_shared = shared.clone();
        let session = WorkerSession {
            raw: raw as usize,
            functions,
            api,
        };
        let thread = std::thread::Builder::new()
            .name("nvenc-output".into())
            .spawn(move || {
                let _priority = crate::capture::Priority::input();
                worker_loop(&worker_shared, &session);
            })?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// Queue a freshly submitted async picture for off-thread event wait and
    /// write-combined bitstream copy.
    pub(super) fn push_job(&self, job: OutputJob) {
        let mut jobs = self
            .shared
            .jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        jobs.push_back(job);
        self.shared.job_available.notify_one();
    }

    /// Manual-reset event signaled whenever extracted output is waiting.
    pub(super) fn ready_signal(&self) -> &crate::timing::Signal {
        &self.shared.ready
    }

    /// Whether the worker loop has exited (fatal error, stop, or unwind).
    pub(super) fn has_exited(&self) -> bool {
        self.shared.output_state.load(Ordering::Acquire) == EXITED
    }

    /// Pop the next extracted bitstream without blocking, clearing `ready`
    /// atomically when the queue empties unless the worker has already exited.
    pub(super) fn try_pop(&self) -> Result<Option<ExtractedBitstream>> {
        if self.shared.output_state.load(Ordering::Acquire) == WAITING {
            return Ok(None);
        }
        let mut done = self
            .shared
            .done
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Check for exit only after consuming all queued results. An
        // unlocked exit check after an empty poll can hide a driver error
        // published between the poll and the check.
        if done.is_empty() {
            bail!("NVENC output thread exited with pending frames");
        }
        if done.len() == 1 && !self.has_exited() {
            self.shared.ready.reset()?;
            self.shared.output_state.store(WAITING, Ordering::Release);
        }
        done.pop_front().transpose()
    }

    /// Signal the worker to stop and join it so no driver call can run after
    /// this returns.
    pub(super) fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        let _ = self.shared.stop_event.set();
        {
            let mut jobs = self
                .shared
                .jobs
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            jobs.clear();
            self.shared.job_available.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for OutputThread {
    fn drop(&mut self) {
        self.stop();
    }
}

struct ExitGuard<'a>(&'a Shared);

impl Drop for ExitGuard<'_> {
    fn drop(&mut self) {
        let _done = self.0.done.lock().unwrap_or_else(PoisonError::into_inner);
        self.0.output_state.store(EXITED, Ordering::Release);
        let _ = self.0.ready.set();
    }
}

fn worker_loop(shared: &Shared, session: &WorkerSession) {
    let _exit = ExitGuard(shared);
    loop {
        let job = {
            let mut jobs = shared.jobs.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if shared.stop.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(job) = jobs.pop_front() {
                    break job;
                }
                jobs = shared
                    .job_available
                    .wait(jobs)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let result = process_job(shared, session, &job);
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        let fatal = result.is_err();
        {
            let mut done = shared.done.lock().unwrap_or_else(PoisonError::into_inner);
            let was_empty = done.is_empty();
            done.push_back(result);
            if was_empty || fatal {
                shared
                    .output_state
                    .store(if fatal { EXITED } else { AVAILABLE }, Ordering::Release);
                let _ = shared.ready.set();
            }
        }
        if fatal {
            // Stop after a fatal lock/timeout error; the stream thread will
            // inspect the error and recreate the encoder.
            return;
        }
    }
}

fn process_job(
    shared: &Shared,
    session: &WorkerSession,
    job: &OutputJob,
) -> Result<ExtractedBitstream> {
    let event = HANDLE(job.event as *mut c_void);
    let stop_event = shared.stop_event.raw();
    let handles = [stop_event, event];
    let remaining = COMPLETION_TIMEOUT.saturating_sub(job.submitted.elapsed());
    let millis = remaining.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    // SAFETY: `stop_event` is owned by `shared` and `event` is owned by the
    // pending slot, which stays alive until the stream thread harvests this job
    // or stops and joins this worker.
    let wait = unsafe { WaitForMultipleObjects(&handles, false, millis) };
    if wait == WAIT_OBJECT_0 || shared.stop.load(Ordering::SeqCst) {
        bail!("NVENC output thread stopped");
    }
    if wait == WAIT_TIMEOUT {
        bail!("NVENC completion timed out");
    }
    if wait.0 != WAIT_OBJECT_0.0 + 1 {
        bail!("NVENC completion event failed");
    }
    let ready_at = Instant::now();

    let raw = session.raw as *mut c_void;
    let output = job.output as NV_ENC_OUTPUT_PTR;
    let lock_fn = session.functions.nvEncLockBitstream.unwrap();
    let unlock_fn = session.functions.nvEncUnlockBitstream.unwrap();

    loop {
        if shared.stop.load(Ordering::SeqCst) {
            bail!("NVENC output thread stopped");
        }
        let mut lock = NV_ENC_LOCK_BITSTREAM {
            version: session.api.lock(),
            outputBitstream: output,
            sliceOffsets: ptr::null_mut(),
            ..Default::default()
        };
        lock.set_doNotWait(1);
        // SAFETY: `raw` is the live session, `output` is this job's bitstream
        // buffer, and `lock` is versioned for `session.api`.
        let status = unsafe { lock_fn(raw, &mut lock) };
        if status == _NVENCSTATUS_NV_ENC_ERR_LOCK_BUSY
            || status == _NVENCSTATUS_NV_ENC_ERR_NEED_MORE_INPUT
        {
            if job.submitted.elapsed() > COMPLETION_TIMEOUT {
                bail!("NVENC output lock timed out");
            }
            std::thread::sleep(LOCK_BUSY_PAUSE);
            continue;
        }
        // Never call `nvEncGetLastErrorString(raw)` off the session thread:
        // vendor header contract has no cross-thread lifetime guarantee.
        check_raw(
            status,
            "lock completed output",
            &session.functions,
            ptr::null_mut(),
        )?;
        let size = lock.bitstreamSizeInBytes as usize;
        let extracted = (|| -> Result<ExtractedBitstream> {
            if lock.outputTimeStamp != job.frame
                || lock.bitstreamBufferPtr.is_null()
                || size == 0
                || size > MAX_FRAME_BYTES
            {
                bail!("invalid NVENC output timestamp or size");
            }
            let idr = lock.pictureType == _NV_ENC_PIC_TYPE_NV_ENC_PIC_TYPE_IDR;
            // SAFETY: `nvEncLockBitstream` succeeded with a non-null pointer and
            // bounded `size`; the slice stays valid until `nvEncUnlockBitstream`.
            let written =
                unsafe { std::slice::from_raw_parts(lock.bitstreamBufferPtr.cast::<u8>(), size) };
            let bytes = crate::frame_pool::copy_with_headroom(written, job.headroom);
            Ok(ExtractedBitstream {
                slot: job.slot,
                frame: job.frame,
                idr,
                size,
                bytes,
                ready_at,
            })
        })();
        // SAFETY: `output` was locked by the successful `nvEncLockBitstream` above.
        let unlock_status = unsafe { unlock_fn(raw, output) };
        check_raw(
            unlock_status,
            "unlock output",
            &session.functions,
            ptr::null_mut(),
        )?;
        if unlock_status != SUCCESS {
            bail!("NVENC unlock failed ({unlock_status})");
        }
        return extracted;
    }
}
