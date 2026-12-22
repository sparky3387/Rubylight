//! `amd_output_thread`: a thread of its own waits in AMF's QueryOutput,
//! extracts bitstream bytes and metadata off the stream thread (releasing the
//! `AMFBuffer` back to VCN immediately), and queues the finished output so the
//! stream thread never blocks on driver queries or write-combined buffer copies.
use super::*;
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};

/// A query that comes back this fast with nothing did not wait in the
/// driver (some ignore QueryTimeout); the thread then pauses as the stream
/// thread's own output poll does, instead of spinning.
const UNWAITED: Duration = Duration::from_micros(200);
const PAUSE: Duration = Duration::from_micros(100);

/// Bitstream bytes and metadata extracted on the `amf-output` thread after
/// `AMFBuffer::Release` has already returned the driver's buffer to VCN.
pub(super) struct ExtractedOutput {
    pub(super) pts: i64,
    pub(super) kind: Option<i64>,
    pub(super) picture_type: Option<i64>,
    pub(super) bytes: Vec<u8>,
    /// When QueryOutput returned the finished picture: the hardware was done.
    pub(super) ready_at: Instant,
}

/// One queued item produced by [`OutputThread`].
pub(super) enum QueuedOutput {
    /// Raw `AMFData*` handle (used when focus feedback or unit logging needs
    /// direct buffer properties, and in unit tests).
    Raw(AMF_RESULT, usize),
    /// Fully extracted bitstream bytes with `AMFBuffer` already released.
    Extracted(ExtractedOutput),
}

struct Shared {
    /// Queued outputs from `amf-output`.
    queue: Mutex<VecDeque<QueuedOutput>>,
    /// Set while the queue holds output.
    ready: crate::timing::Signal,
    /// Frames are in flight: query them.
    wanted: AtomicBool,
    /// Whether `amf-output` may extract bitstream bytes and immediately release `AMFBuffer`.
    /// Turned off when unit logging or Encoder Focus QP-map feedback needs raw buffer properties.
    extract: AtomicBool,
    stop: AtomicBool,
}

/// The component, handed to the thread.
struct Component(*mut AMFComponent);
// SAFETY: AMF lets one thread query a component while another submits to it;
// the encoder joins this thread before it terminates and releases the
// component, and nothing else crosses threads.
unsafe impl Send for Component {}

pub(super) struct OutputThread {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The stream thread's high-resolution wait for queued output.
    waiter: crate::timing::Timer,
}

/// Read `OutputBufferType` (0 frame, 1 slice/tile, 2 last slice/tile) from a live `AMFBuffer`.
///
/// # Safety
/// `buffer` is a live `AMFBuffer`.
pub(super) unsafe fn read_buffer_kind(codec: u8, buffer: *mut AMFBuffer) -> Option<i64> {
    // SAFETY: caller guarantees `buffer` is live; property storage is zeroed and
    // only an INT64 variant tag is read.
    unsafe {
        let v = &*(*buffer).pVtbl;
        let name = match codec {
            0 => "OutputBufferType",
            1 => "HevcOutputBufferType",
            _ => "AV1OutputBufferType",
        };
        let mut value: AMFVariantStruct = std::mem::zeroed();
        ((v.GetProperty.unwrap())(buffer, static_wide(name).as_ptr(), &mut value)
            == AMF_RESULT_AMF_OK
            && value.type_ == AMF_VARIANT_TYPE_AMF_VARIANT_INT64)
            .then_some(value.__bindgen_anon_1.int64Value)
    }
}

/// Extract bitstream bytes and metadata from `data` into a pooled buffer and release `data`.
///
/// # Safety
/// `data` is a non-null owned `AMFData` returned by `QueryOutput`.
unsafe fn extract_and_release(
    codec: u8,
    read_kind: bool,
    data: *mut AMFData,
) -> Result<ExtractedOutput, AMF_RESULT> {
    let ready_at = Instant::now();
    // SAFETY: `data` is an owned `AMFBuffer` (inherits `AMFData`) returned by `QueryOutput`.
    // We validate size and native pointer before copying, and always Release before returning.
    unsafe {
        let buffer = data as *mut AMFBuffer;
        // Checked acquisition: a driver without these slots fails the
        // extraction instead of panicking the output thread; still release
        // `data` when the base `Release` slot is present.
        if super::validate_data(data, "AMF encoder output").is_err()
            || super::validate_buffer(buffer, "AMF encoder output").is_err()
        {
            if !data.is_null()
                && !(*data).pVtbl.is_null()
                && let Some(release) = (*(*data).pVtbl).Release
            {
                release(data);
            }
            return Err(AMF_RESULT_AMF_FAIL);
        }
        let pts = ((*(*data).pVtbl).GetPts.unwrap())(data);
        let kind = if read_kind {
            read_buffer_kind(codec, buffer)
        } else {
            None
        };
        let v = &*(*buffer).pVtbl;
        let size = (v.GetSize.unwrap())(buffer);
        let raw = (v.GetNative.unwrap())(buffer) as *const u8;
        let mut picture: AMFVariantStruct = std::mem::zeroed();
        let prop = match codec {
            0 => "OutputDataType",
            1 => "HevcOutputDataType",
            _ => "Av1OutputFrameType",
        };
        let _ = (v.GetProperty.unwrap())(buffer, static_wide(prop).as_ptr(), &mut picture);
        let picture_type = if picture.type_ == AMF_VARIANT_TYPE_AMF_VARIANT_INT64 {
            Some(picture.__bindgen_anon_1.int64Value)
        } else {
            None
        };
        if size > 64 * 1024 * 1024 || raw.is_null() {
            (v.Release.unwrap())(buffer);
            return Err(AMF_RESULT_AMF_INVALID_POINTER);
        }
        // Reserve 768 bytes of headroom so dynamic HDR metadata splicing (T.35 +
        // Dolby Vision Profile 8.4 RPU up to ~512 B) or HEVC header rewriting
        // never reallocates on the session thread.
        let mut bytes = crate::frame_pool::take(size.saturating_add(768));
        bytes.extend_from_slice(std::slice::from_raw_parts(raw, size));
        (v.Release.unwrap())(buffer);
        Ok(ExtractedOutput {
            pts,
            kind,
            picture_type,
            bytes,
            ready_at,
        })
    }
}

impl OutputThread {
    /// # Safety
    /// `component` is initialized and stays live until this is dropped.
    pub(super) unsafe fn for_component(
        component: *mut AMFComponent,
        codec: u8,
        read_kind: bool,
        extract_on_thread: bool,
    ) -> Result<Self> {
        let component = Component(component);
        Self::start_with_mode(
            move |data| {
                let component = &component;
                // SAFETY: Per this function's contract the component is live;
                // QueryOutput hands over one reference to the buffer, which the
                // queue (or `extract_and_release`) consumes.
                // `QueryTimeout` on the dedicated thread is `OUTPUT_THREAD_QUERY_TIMEOUT` (50 ms),
                // so warn only when the driver exceeds `OUTPUT_THREAD_QUERY_TIMEOUT + SLOW_CALL`.
                timed_with(
                    "AMF QueryOutput",
                    OUTPUT_THREAD_QUERY_TIMEOUT + SLOW_CALL,
                    || unsafe { ((*(*component.0).pVtbl).QueryOutput.unwrap())(component.0, data) },
                )
            },
            Some((codec, read_kind)),
            extract_on_thread,
        )
    }

    /// The thread, querying with `query` (raw `AMFData*` mode, used by tests).
    #[cfg(test)]
    fn start(query: impl FnMut(*mut *mut AMFData) -> AMF_RESULT + Send + 'static) -> Result<Self> {
        Self::start_with_mode(query, None, false)
    }

    fn start_with_mode(
        mut query: impl FnMut(*mut *mut AMFData) -> AMF_RESULT + Send + 'static,
        extract_cfg: Option<(u8, bool)>,
        extract_initial: bool,
    ) -> Result<Self> {
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            ready: crate::timing::Signal::new()?,
            wanted: AtomicBool::new(false),
            extract: AtomicBool::new(extract_initial),
            stop: AtomicBool::new(false),
        });
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("amf-output".into())
            .spawn(move || {
                // `amf-output` blocks in AMF's QueryOutput / parks when idle and
                // never spin-waits, so MMCSS Games+HIGH (priority 18) keeps output
                // harvesting responsive under 99% CPU game load without starving DWM.
                let _priority = crate::capture::Priority::input();
                let timer = crate::timing::Timer::new().ok();
                while !worker.stop.load(Ordering::SeqCst) {
                    if !worker.wanted.load(Ordering::SeqCst) {
                        std::thread::park();
                        continue;
                    }
                    let started = Instant::now();
                    let mut data = ptr::null_mut();
                    let code = query(&mut data);
                    let empty_code = matches!(
                        code,
                        AMF_RESULT_AMF_REPEAT | AMF_RESULT_AMF_EOF | AMF_RESULT_AMF_NEED_MORE_INPUT
                    );
                    if empty_code && !data.is_null() {
                        // SAFETY: `data` is an unexpected non-null interface returned alongside
                        // an empty-output status; release it so no driver buffer leaks.
                        unsafe {
                            if !(*data).pVtbl.is_null()
                                && let Some(release) = (*(*data).pVtbl).Release
                            {
                                release(data);
                            }
                        }
                        data = ptr::null_mut();
                    }
                    let nothing = data.is_null() && (code == AMF_RESULT_AMF_OK || empty_code);
                    if nothing {
                        if started.elapsed() < UNWAITED {
                            match &timer {
                                Some(timer) => timer.until(Instant::now() + PAUSE),
                                None => std::thread::sleep(PAUSE),
                            }
                        }
                        continue;
                    }
                    let (item, fatal) = if code == AMF_RESULT_AMF_OK && !data.is_null() {
                        if let Some((codec, read_kind)) =
                            extract_cfg.filter(|_| worker.extract.load(Ordering::Acquire))
                        {
                            // SAFETY: `data` is a non-null owned `AMFData` from `QueryOutput`.
                            match unsafe { extract_and_release(codec, read_kind, data) } {
                                Ok(extracted) => (QueuedOutput::Extracted(extracted), false),
                                Err(err_code) => (QueuedOutput::Raw(err_code, 0), true),
                            }
                        } else {
                            (QueuedOutput::Raw(code, data as usize), false)
                        }
                    } else {
                        (
                            QueuedOutput::Raw(code, data as usize),
                            code != AMF_RESULT_AMF_OK,
                        )
                    };
                    {
                        let mut queue = worker.queue.lock().unwrap_or_else(PoisonError::into_inner);
                        let was_empty = queue.is_empty();
                        queue.push_back(item);
                        if was_empty {
                            let _ = worker.ready.set();
                        }
                    }
                    if fatal {
                        // The stream thread reports the failure and recreates
                        // the encoder; querying further gains nothing.
                        break;
                    }
                }
            })
            .context("starting the AMF output thread")?;
        Ok(Self {
            shared,
            thread: Some(thread),
            waiter: crate::timing::Timer::new()?,
        })
    }

    /// Frames are (or are no longer) in flight. A submission wakes an idle
    /// thread at once.
    pub(super) fn want(&self, wanted: bool) {
        let was = self.shared.wanted.swap(wanted, Ordering::SeqCst);
        if wanted
            && !was
            && let Some(thread) = &self.thread
        {
            thread.thread().unpark();
        }
    }

    /// Enable or disable off-thread bitstream extraction.
    pub(super) fn set_extract(&self, extract: bool) {
        self.shared.extract.store(extract, Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn wanted(&self) -> bool {
        self.shared.wanted.load(Ordering::Acquire)
    }

    /// The oldest queued output and whether more items remain behind it.
    /// Resets `ready` when the queue drains to empty.
    pub(super) fn take_output_with_more(&self) -> Option<(QueuedOutput, bool)> {
        let mut queue = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let item = queue.pop_front()?;
        let more = !queue.is_empty();
        if !more {
            let _ = self.shared.ready.reset();
        }
        Some((item, more))
    }

    #[cfg(test)]
    pub(super) fn take_with_more(&self) -> Option<(AMF_RESULT, *mut AMFData, bool)> {
        let (item, more) = self.take_output_with_more()?;
        match item {
            QueuedOutput::Raw(code, data) => Some((code, data as *mut AMFData, more)),
            QueuedOutput::Extracted(mut ex) => {
                crate::frame_pool::give(std::mem::take(&mut ex.bytes));
                Some((AMF_RESULT_AMF_OK, ptr::null_mut(), more))
            }
        }
    }

    #[cfg(test)]
    pub(super) fn take(&self) -> Option<(AMF_RESULT, *mut AMFData)> {
        self.take_with_more().map(|(code, data, _)| (code, data))
    }

    /// The event a wait for output adds: maintained on empty <-> non-empty
    /// transitions under the queue's lock, so returning it needs neither a
    /// mutex lock nor an event syscall.
    pub(super) fn event(&self) -> &crate::timing::Signal {
        &self.shared.ready
    }

    /// Wait up to `timeout` for output.
    pub(super) fn wait(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        if self
            .waiter
            .until_or_event(deadline, Some(self.event()))
            .is_err()
        {
            // A failed kernel wait must not turn the caller's loop into a spin.
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        }
    }

    #[cfg(test)]
    pub(super) fn next(&self) -> (AMF_RESULT, *mut AMFData) {
        self.take()
            .unwrap_or((AMF_RESULT_AMF_REPEAT, ptr::null_mut()))
    }

    #[cfg(test)]
    pub(super) fn next_with_more(&self) -> (AMF_RESULT, *mut AMFData, bool) {
        self.take_with_more()
            .unwrap_or((AMF_RESULT_AMF_REPEAT, ptr::null_mut(), false))
    }

    /// The next queued item (or `Raw(AMF_REPEAT, 0)` when empty), together with
    /// whether another item is already queued behind it.
    pub(super) fn next_output_with_more(&self) -> (QueuedOutput, bool) {
        self.take_output_with_more()
            .unwrap_or((QueuedOutput::Raw(AMF_RESULT_AMF_REPEAT, 0), false))
    }

    /// With nothing in flight: release what the thread queued for frames
    /// already given up, and report a failed query, which would otherwise
    /// wait unseen until the next frame's stall.
    pub(super) fn check_idle(&self) -> Result<()> {
        let mut failure = Ok(());
        while let Some((item, _)) = self.take_output_with_more() {
            match item {
                QueuedOutput::Raw(code, data) => {
                    let data = data as *mut AMFData;
                    if !data.is_null() {
                        // SAFETY: The queue held the one reference QueryOutput handed over.
                        unsafe { ((*(*data).pVtbl).Release.unwrap())(data) };
                    }
                    if failure.is_ok() && code != AMF_RESULT_AMF_OK {
                        failure = check(code).context("AMF output thread QueryOutput");
                    }
                }
                QueuedOutput::Extracted(ex) => {
                    crate::frame_pool::give(ex.bytes);
                }
            }
        }
        failure
    }
}

impl Drop for OutputThread {
    /// Before the encoder terminates the component: stop and join the
    /// thread (its query returns within the query timeout), then release
    /// any buffers nobody took.
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            if thread.join().is_err() {
                tracing::error!("the AMF output thread panicked");
            }
        }
        let mut queue = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for item in queue.drain(..) {
            match item {
                QueuedOutput::Raw(_, data) => {
                    let data = data as *mut AMFData;
                    if !data.is_null() {
                        // SAFETY: The queue held the one reference QueryOutput handed over.
                        unsafe { ((*(*data).pVtbl).Release.unwrap())(data) };
                    }
                }
                QueuedOutput::Extracted(ex) => {
                    crate::frame_pool::give(ex.bytes);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// A frame's buffer; never dereferenced, as the test takes it first.
    const FRAME: usize = 0x10;

    #[test]
    fn the_thread_queries_only_while_wanted_and_queues_frames_and_failures() -> Result<()> {
        let (answers, script) = mpsc::channel::<(AMF_RESULT, usize)>();
        let queried = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = queried.clone();
        let thread = OutputThread::start(move |data| {
            count.fetch_add(1, Ordering::SeqCst);
            match script.recv_timeout(Duration::from_millis(1)) {
                Ok((code, buffer)) => {
                    // SAFETY: `data` is the thread's own out pointer.
                    unsafe { *data = buffer as *mut AMFData };
                    code
                }
                Err(_) => AMF_RESULT_AMF_REPEAT,
            }
        })?;
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(queried.load(Ordering::SeqCst), 0, "idle until wanted");
        assert!(thread.take().is_none());
        thread.want(true);
        answers.send((AMF_RESULT_AMF_OK, FRAME)).unwrap();
        thread.wait(Duration::from_secs(2));
        assert_eq!(
            thread.take(),
            Some((AMF_RESULT_AMF_OK, FRAME as *mut AMFData))
        );
        thread.want(false);
        let mut stopped = queried.load(Ordering::SeqCst);
        for _ in 0..400 {
            std::thread::sleep(Duration::from_millis(5));
            let now = queried.load(Ordering::SeqCst);
            if now == stopped {
                break;
            }
            stopped = now;
        }
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(
            queried.load(Ordering::SeqCst),
            stopped,
            "idle once unwanted"
        );
        thread.want(true);
        let resumed = Instant::now();
        while queried.load(Ordering::SeqCst) == stopped {
            assert!(
                resumed.elapsed() < Duration::from_secs(2),
                "queries again once wanted"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let started = Instant::now();
        thread.wait(Duration::from_millis(5));
        assert!(started.elapsed() >= Duration::from_millis(4));
        assert_eq!(thread.next(), (AMF_RESULT_AMF_REPEAT, ptr::null_mut()));
        assert!(thread.check_idle().is_ok());
        answers.send((AMF_RESULT_AMF_FAIL, 0)).unwrap();
        thread.wait(Duration::from_secs(2));
        let error = thread.check_idle().unwrap_err();
        assert!(format!("{error:#}").contains("output thread"), "{error:#}");
        assert!(thread.take().is_none());
        let after = queried.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(10));
        assert_eq!(
            queried.load(Ordering::SeqCst),
            after,
            "stopped after a failure"
        );
        drop(thread);
        Ok(())
    }

    #[test]
    fn ready_signal_tracks_empty_and_non_empty_transitions_without_locking_event() -> Result<()> {
        let (answers, script) = mpsc::channel::<(AMF_RESULT, usize)>();
        let thread = OutputThread::start(move |data| {
            match script.recv_timeout(Duration::from_millis(1)) {
                Ok((code, buffer)) => {
                    // SAFETY: `data` is the thread's own out pointer.
                    unsafe { *data = buffer as *mut AMFData };
                    code
                }
                Err(_) => AMF_RESULT_AMF_REPEAT,
            }
        })?;
        assert!(
            !thread.event().is_set(),
            "starts reset while queue is empty"
        );
        thread.want(true);
        answers.send((AMF_RESULT_AMF_OK, FRAME)).unwrap();
        answers.send((AMF_RESULT_AMF_OK, FRAME + 0x10)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while thread.shared.queue.lock().unwrap().len() < 2 {
            assert!(Instant::now() < deadline, "worker did not queue two items");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(thread.event().is_set(), "set while items are queued");
        assert_eq!(
            thread.next_with_more(),
            (AMF_RESULT_AMF_OK, FRAME as *mut AMFData, true)
        );
        assert!(
            thread.event().is_set(),
            "stays set while a second item remains queued"
        );
        assert_eq!(
            thread.next_with_more(),
            (AMF_RESULT_AMF_OK, (FRAME + 0x10) as *mut AMFData, false)
        );
        assert!(
            !thread.event().is_set(),
            "resets once queue drains to empty"
        );
        assert_eq!(
            thread.next_with_more(),
            (AMF_RESULT_AMF_REPEAT, ptr::null_mut(), false)
        );
        assert!(!thread.event().is_set());
        drop(thread);
        Ok(())
    }

    #[test]
    fn parked_idle_output_thread_wakes_immediately_on_want_and_drop() -> Result<()> {
        let queried = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = queried.clone();
        let (answers, script) = mpsc::channel::<(AMF_RESULT, usize)>();
        let thread = OutputThread::start(move |data| {
            count.fetch_add(1, Ordering::SeqCst);
            match script.recv_timeout(Duration::from_millis(2)) {
                Ok((code, buffer)) => {
                    // SAFETY: `data` is the thread's own out pointer.
                    unsafe { *data = buffer as *mut AMFData };
                    code
                }
                Err(_) => AMF_RESULT_AMF_REPEAT,
            }
        })?;
        // Thread parks indefinitely while idle without polling the driver.
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(queried.load(Ordering::SeqCst), 0);

        // Rapid idle -> active -> idle toggles must never lose an unpark wakeup.
        for _ in 0..5 {
            answers.send((AMF_RESULT_AMF_OK, FRAME)).unwrap();
            thread.want(true);
            thread.wait(Duration::from_secs(1));
            let (code, ptr) = thread.take().expect("woken worker must produce output");
            assert_eq!(code, AMF_RESULT_AMF_OK);
            assert_eq!(ptr as usize, FRAME);
            thread.want(false);
        }
        // Let the worker finish its current poll and re-enter `std::thread::park()`.
        std::thread::sleep(Duration::from_millis(10));
        let idle_queries = queried.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(
            queried.load(Ordering::SeqCst),
            idle_queries,
            "re-parked output thread must not poll while idle"
        );
        // Dropping while parked must unpark and join promptly.
        let before_drop = Instant::now();
        drop(thread);
        assert!(before_drop.elapsed() < Duration::from_secs(1));
        Ok(())
    }
}
