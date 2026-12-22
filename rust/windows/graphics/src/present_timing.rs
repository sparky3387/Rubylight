//! Owned DXGI ETW tracking. Failure keeps the original WGC composition time.

use crate::capture::qpc_frequency;
use butterpollo_media_policy::present_timing::Refiner;
use std::{
    collections::VecDeque,
    os::windows::io::{FromRawHandle, OwnedHandle},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicI64, AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{ERROR_INVALID_PARAMETER, ERROR_SUCCESS, WAIT_OBJECT_0, WIN32_ERROR},
        System::{
            Diagnostics::Etw::*,
            Performance::QueryPerformanceCounter,
            Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
        },
    },
    core::{GUID, PCWSTR, PWSTR},
};
const DXGI: GUID = GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9);
const SESSION_PREFIX: &str = "ButterpolloPresent-";
static START_FAILURES: AtomicU32 = AtomicU32::new(0);
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// Number of ETW present-timing startup failures recorded in this process.
pub fn start_failures() -> u32 {
    START_FAILURES.load(Ordering::Relaxed)
}
/// Last ETW present-timing startup diagnostic error, if initialization failed.
pub fn last_error() -> Option<String> {
    LAST_ERROR.lock().ok().and_then(|g| g.clone())
}
fn record_failure(message: String) {
    START_FAILURES.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut last) = LAST_ERROR.lock() {
        *last = Some(message);
    }
}
#[repr(C)]
#[derive(Clone)]
struct Properties {
    header: EVENT_TRACE_PROPERTIES,
    name: [u16; 128],
}
impl Properties {
    fn new(fast: bool) -> Self {
        let mut s = Self {
            header: EVENT_TRACE_PROPERTIES::default(),
            name: [0; 128],
        };
        s.header.Wnode.BufferSize = size_of::<Self>() as u32;
        s.header.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        s.header.Wnode.ClientContext = 1;
        s.header.Wnode.Guid = GUID::from_u128(0x83be129b_0c78_445d_ba92_d60d0c2acae8);
        s.header.LogFileMode = EVENT_TRACE_REAL_TIME_MODE | if fast { 0x10 } else { 0 };
        s.header.FlushTimer = if fast { 2 } else { 1 };
        s.header.BufferSize = 16;
        s.header.MinimumBuffers = 4;
        s.header.MaximumBuffers = 32;
        s.header.LoggerNameOffset = std::mem::offset_of!(Self, name) as u32;
        s
    }
}
#[derive(Clone, Copy)]
struct Event {
    qpc: i64,
    pid: u32,
    chain: u64,
}
/// A process some stream's `presents` asked about, and the QPC of its last query.
#[derive(Default)]
struct Watch {
    pid: AtomicU32,
    query: AtomicI64,
}
struct Events {
    values: Mutex<VecDeque<Event>>,
    retention: i64,
    /// Watched processes; while any is fresh, the callback records only theirs.
    watches: [Watch; 4],
    /// How long after its last query a watch stays fresh (QPC ticks).
    watch_for: i64,
    /// Last query that found every slot taken; recording stays unfiltered while fresh.
    unwatched: AtomicI64,
}
impl Events {
    fn new(retention: i64, watch_for: i64) -> Self {
        Self {
            values: Mutex::new(VecDeque::new()),
            retention,
            watches: Default::default(),
            watch_for,
            unwatched: AtomicI64::new(i64::MIN),
        }
    }
    fn fresh(&self, watch: &Watch, pid: u32, qpc: i64) -> bool {
        pid != 0 && qpc.saturating_sub(watch.query.load(Ordering::Acquire)) <= self.watch_for
    }
    /// Keeps `pid` watched as of `qpc`, taking a free or expired slot if it has none.
    fn watch(&self, pid: u32, qpc: i64) {
        if pid == 0 {
            return;
        }
        if let Some(watch) = self
            .watches
            .iter()
            .find(|w| w.pid.load(Ordering::Acquire) == pid)
        {
            watch.query.fetch_max(qpc, Ordering::AcqRel);
            return;
        }
        for watch in &self.watches {
            let current = watch.pid.load(Ordering::Acquire);
            if self.fresh(watch, current, qpc) {
                continue;
            }
            // Fresh before the pid, so the callback never sees the new pid with an
            // expired query; a stale pid briefly looking fresh only records extra events.
            watch.query.store(qpc, Ordering::Release);
            if watch
                .pid
                .compare_exchange(current, pid, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return;
            }
        }
        // Every slot is fresh for other streams: record unfiltered rather than
        // drop this stream's presents.
        self.unwatched.fetch_max(qpc, Ordering::AcqRel);
    }
    /// Whether the callback records an event of `pid` at `qpc`: everything while no
    /// watch is fresh, otherwise only watched processes.
    fn records(&self, pid: u32, qpc: i64) -> bool {
        if qpc.saturating_sub(self.unwatched.load(Ordering::Acquire)) <= self.watch_for {
            return true;
        }
        let mut watching = false;
        for watch in &self.watches {
            let watched = watch.pid.load(Ordering::Acquire);
            if self.fresh(watch, watched, qpc) {
                if watched == pid {
                    return true;
                }
                watching = true;
            }
        }
        !watching
    }
}
struct Tracker {
    session: CONTROLTRACE_HANDLE,
    consumer: PROCESSTRACE_HANDLE,
    worker: Option<thread::JoinHandle<()>>,
    // The callback points into this stable allocation, released after joining.
    events: Box<Events>,
}
fn stale_session_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix(SESSION_PREFIX)?;
    let (pid, nonce) = rest.split_once('-')?;
    let pid: u32 = pid.parse().ok()?;
    (pid > 0 && !nonce.is_empty()).then_some(pid)
}

fn process_exited(pid: u32) -> bool {
    if pid == std::process::id() {
        return false;
    }
    // SAFETY: Plain Win32 PID query; handle is wrapped in `OwnedHandle` if valid.
    match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        Ok(raw) => {
            // SAFETY: `raw` is an owned handle just returned by `OpenProcess`.
            let _owned = unsafe { OwnedHandle::from_raw_handle(raw.0) };
            // SAFETY: `raw` is live with `PROCESS_SYNCHRONIZE`.
            unsafe { WaitForSingleObject(raw, 0) == WAIT_OBJECT_0 }
        }
        Err(error) => WIN32_ERROR::from_error(&error) == Some(ERROR_INVALID_PARAMETER),
    }
}

/// Stop orphaned `ButterpolloPresent-<pid>-*` ETW sessions whose owning host
/// process has exited abnormally so Windows' global ETW session cap is not exhausted.
fn stop_stale_sessions() {
    let mut storage = vec![Properties::new(false); 64];
    let mut pointers: Vec<*mut EVENT_TRACE_PROPERTIES> = storage
        .iter_mut()
        .map(|p| &mut p.header as *mut _)
        .collect();
    let mut count = 0u32;
    // SAFETY: Every pointer points to a live `Properties` buffer whose `BufferSize` and
    // `LoggerNameOffset` cover its name slice; `storage` outlives the call.
    if unsafe { QueryAllTracesW(&mut pointers, &mut count) } != ERROR_SUCCESS {
        return;
    }
    for props in &storage[..(count as usize).min(storage.len())] {
        let name = crate::text::from_wide(&props.name);
        let Some(pid) = stale_session_pid(&name) else {
            continue;
        };
        if !process_exited(pid) {
            continue;
        }
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let mut stop = Properties::new(false);
        // SAFETY: `wide` is NUL-terminated UTF-16 and `stop` is sized for the stop query.
        if unsafe {
            ControlTraceW(
                CONTROLTRACE_HANDLE::default(),
                PCWSTR(wide.as_ptr()),
                &mut stop.header,
                EVENT_TRACE_CONTROL_STOP,
            )
        } == ERROR_SUCCESS
        {
            tracing::info!(session = %name, pid, "stopped stale DXGI present ETW session");
        }
    }
}

impl Tracker {
    fn start() -> Option<Arc<Self>> {
        stop_stale_sessions();
        let mut s = Self {
            session: CONTROLTRACE_HANDLE::default(),
            consumer: PROCESSTRACE_HANDLE { Value: u64::MAX },
            worker: None,
            events: Box::new(Events::new(qpc_frequency() * 2, qpc_frequency() * 5)),
        };
        // Never stop or take over a trace belonging to another live host instance.
        let name: Vec<u16> = format!("{SESSION_PREFIX}{}-{}", std::process::id(), hex_nonce())
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let mut properties = Properties::new(true);
        // SAFETY: `properties` is a repr(C) buffer whose BufferSize and LoggerNameOffset describe
        // it, and `name` is NUL-terminated; both outlive the call.
        let mut result = unsafe {
            StartTraceW(
                &mut s.session,
                PCWSTR(name.as_ptr()),
                &mut properties.header,
            )
        };
        if result == ERROR_INVALID_PARAMETER {
            properties = Properties::new(false);
            // SAFETY: As above, with freshly built `properties` and the same NUL-terminated `name`.
            result = unsafe {
                StartTraceW(
                    &mut s.session,
                    PCWSTR(name.as_ptr()),
                    &mut properties.header,
                )
            };
        }
        if result != ERROR_SUCCESS {
            s.session = CONTROLTRACE_HANDLE::default();
            let message = format!("StartTraceW failed ({})", result.0);
            record_failure(message);
            tracing::warn!(
                error = result.0,
                failures = start_failures(),
                "DXGI present tracking unavailable; keeping capture timestamps"
            );
            return None;
        }
        // SAFETY: `s.session` was just started by StartTraceW, DXGI is a static GUID, and no filter
        // parameters are passed.
        let result = unsafe {
            EnableTraceEx2(
                s.session,
                &DXGI,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                4,
                u64::MAX,
                0,
                0,
                None,
            )
        };
        if result != ERROR_SUCCESS {
            let message = format!("EnableTraceEx2 failed ({})", result.0);
            record_failure(message);
            tracing::warn!(
                error = result.0,
                failures = start_failures(),
                "DXGI present provider unavailable; keeping capture timestamps"
            );
            return None;
        }
        let mut logfile = EVENT_TRACE_LOGFILEW {
            LoggerName: PWSTR(name.as_ptr().cast_mut()),
            Anonymous1: EVENT_TRACE_LOGFILEW_0 {
                ProcessTraceMode: PROCESS_TRACE_MODE_REAL_TIME
                    | PROCESS_TRACE_MODE_EVENT_RECORD
                    | PROCESS_TRACE_MODE_RAW_TIMESTAMP,
            },
            Anonymous2: EVENT_TRACE_LOGFILEW_1 {
                EventRecordCallback: Some(on_event),
            },
            Context: (&*s.events as *const Events).cast_mut().cast(),
            ..Default::default()
        };
        // SAFETY: `logfile` and the NUL-terminated `name` outlive the call; Context points into the
        // boxed Events, which Drop frees only after joining the trace worker.
        s.consumer = unsafe { OpenTraceW(&mut logfile) };
        if s.consumer.Value == u64::MAX {
            record_failure("OpenTraceW returned invalid trace handle".into());
            tracing::warn!(
                failures = start_failures(),
                "DXGI present trace consumer unavailable; keeping capture timestamps"
            );
            return None;
        }
        let handle = s.consumer.Value;
        match thread::Builder::new()
            .name("dxgi-presents".into())
            // SAFETY: `handle` was opened by OpenTraceW above and is closed only in Drop, which
            // then joins this worker before freeing the Events the callback reads.
            .spawn(move || unsafe {
                let _ = ProcessTrace(&[PROCESSTRACE_HANDLE { Value: handle }], None, None);
            }) {
            Ok(worker) => s.worker = Some(worker),
            Err(error) => {
                record_failure(format!("present worker spawn failed: {error}"));
                tracing::warn!(
                    %error,
                    failures = start_failures(),
                    "present tracking worker unavailable"
                );
                return None;
            }
        }
        if let Ok(mut last) = LAST_ERROR.lock() {
            *last = None;
        }
        Some(Arc::new(s))
    }
    fn presents(
        &self,
        pid: u32,
        composition: i64,
        preferred: u64,
        output: &mut Vec<i64>,
        counts: &mut Vec<(u64, usize)>,
    ) -> u64 {
        output.clear();
        self.events.watch(pid, composition);
        let window = qpc_frequency();
        let values = self.events.values.lock().unwrap();
        // `values` is kept sorted by `qpc`, so the window is one contiguous range.
        let lo = values.partition_point(|e| e.qpc <= composition - window);
        let hi = values.partition_point(|e| e.qpc <= composition);
        let matching = values.range(lo..hi).filter(|e| e.pid == pid);
        let selected = if preferred != 0
            && matching
                .clone()
                .any(|e| e.chain == preferred && e.qpc > composition - window / 4)
        {
            preferred
        } else {
            counts.clear();
            for event in matching.clone() {
                match counts.iter_mut().find(|(chain, _)| *chain == event.chain) {
                    Some((_, count)) => *count += 1,
                    None => counts.push((event.chain, 1)),
                }
            }
            let mut best = (0, 0);
            for &(chain, count) in counts.iter() {
                if (count, chain) > best {
                    best = (count, chain);
                }
            }
            best.1
        };
        // Sorted `values` keeps `output` in ascending `qpc` order.
        output.extend(
            matching
                .filter(|e| e.chain == selected && e.qpc > composition - window / 10)
                .map(|e| e.qpc),
        );
        selected
    }
}
fn hex_nonce() -> u64 {
    u64::from_le_bytes(butterpollo_crypto::crypto::random::<8>())
}
unsafe extern "system" fn on_event(record: *mut EVENT_RECORD) {
    // SAFETY: ETW passes either null or a record that is valid for the whole callback.
    let Some(record) = (unsafe { record.as_ref() }) else {
        return;
    };
    let header = &record.EventHeader;
    if record.UserContext.is_null()
        || header.ProviderId != DXGI
        || !matches!(header.EventDescriptor.Id, 42 | 55)
    {
        return;
    }
    let pointer_bytes = if header.Flags & 0x20 != 0 { 4 } else { 8 };
    if record.UserData.is_null() || usize::from(record.UserDataLength) < pointer_bytes + 4 {
        return;
    }
    // SAFETY: UserData is non-null, and ETW guarantees UserDataLength bytes there for the callback.
    let data = unsafe {
        std::slice::from_raw_parts(
            record.UserData.cast::<u8>(),
            usize::from(record.UserDataLength),
        )
    };
    let mut chain = [0; 8];
    chain[..pointer_bytes].copy_from_slice(&data[..pointer_bytes]);
    let flags = u32::from_le_bytes(data[pointer_bytes..pointer_bytes + 4].try_into().unwrap());
    if flags & 1 != 0 {
        return;
    } // DXGI_PRESENT_TEST
    // SAFETY: UserContext is the non-null Context given to OpenTraceW, the boxed Events, which
    // outlives the consumer; the tests pass a live Events too.
    let events = unsafe { &*record.UserContext.cast::<Events>() };
    let qpc = header.TimeStamp;
    // Every process's presents arrive here; skip those no stream asks about before locking.
    if !events.records(header.ProcessId, qpc) {
        return;
    }
    let Ok(mut values) = events.values.lock() else {
        return;
    };
    let event = Event {
        qpc,
        pid: header.ProcessId,
        chain: u64::from_le_bytes(chain),
    };
    // Present callbacks can arrive out of order; `presents` reads one sorted range.
    if values.back().is_none_or(|last| last.qpc <= qpc) {
        values.push_back(event);
    } else {
        let at = values.partition_point(|e| e.qpc <= qpc);
        values.insert(at, event);
    }
    while values.len() > 16384
        || values
            .front()
            .is_some_and(|e| e.qpc < qpc - events.retention)
    {
        values.pop_front();
    }
}
impl Drop for Tracker {
    fn drop(&mut self) {
        if self.session.Value != 0 {
            let mut properties = Properties::new(false);
            // SAFETY: `self.session` was started by this Tracker and is stopped once, here;
            // `properties` is sized for the logger name the call writes back.
            unsafe {
                let _ = ControlTraceW(
                    self.session,
                    PCWSTR::null(),
                    &mut properties.header,
                    EVENT_TRACE_CONTROL_STOP,
                );
            }
        }
        if self.consumer.Value != u64::MAX {
            // SAFETY: `self.consumer` came from OpenTraceW and is closed only here.
            unsafe {
                let _ = CloseTrace(self.consumer);
            }
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
fn tracker() -> Option<Arc<Tracker>> {
    static SHARED: OnceLock<Mutex<Weak<Tracker>>> = OnceLock::new();
    let mut shared = SHARED
        .get_or_init(|| Mutex::new(Weak::new()))
        .lock()
        .unwrap();
    if let Some(active) = shared.upgrade() {
        return Some(active);
    }
    let active = Tracker::start()?;
    *shared = Arc::downgrade(&active);
    Some(active)
}
/// One refresh interval of `output`'s current mode in QPC ticks, 0 when unknown.
/// The display watcher's published rate while a capture device watches the
/// output, so the frame path makes no display call; read directly otherwise.
fn refresh_grid(output: &str, frequency: i64) -> i64 {
    grid(
        crate::capture::published_refresh_hz(output)
            .unwrap_or_else(|| crate::capture::current_refresh_hz(output)),
        frequency,
    )
}
fn grid(refresh_hz: u32, frequency: i64) -> i64 {
    if refresh_hz > 1 {
        frequency / i64::from(refresh_hz)
    } else {
        0
    }
}
pub struct Stamper {
    tracker: Option<Arc<Tracker>>,
    output: String,
    grid: i64,
    /// When `stamp` reads the output's refresh again (QPC ticks).
    next_mode: i64,
    next_poll: i64,
    pid: u32,
    chain: u64,
    presents: Vec<i64>,
    /// Chain counts for the current window, reused by every [`Tracker::presents`].
    counts: Vec<(u64, usize)>,
    refiner: Refiner,
}
impl Default for Stamper {
    fn default() -> Self {
        Self {
            tracker: tracker(),
            output: String::new(),
            grid: 0,
            next_mode: 0,
            next_poll: 0,
            pid: 0,
            chain: 0,
            presents: Vec::new(),
            counts: Vec::new(),
            refiner: Refiner::default(),
        }
    }
}
impl Stamper {
    /// Refresh the foreground process id at ~4 Hz using `read_pid` (which
    /// attaches to the input desktop and clears stale `pid` to `0` when no
    /// foreground window exists).
    fn poll_foreground_pid(
        &mut self,
        composition: i64,
        frequency: i64,
        read_pid: impl FnOnce() -> Option<u32>,
    ) {
        if composition >= self.next_poll {
            self.next_poll = composition + frequency / 4;
            self.pid = read_pid().unwrap_or(0);
        }
    }
    /// Whether present times come from the ETW session; without one `stamp` returns the
    /// capture time unchanged.
    pub fn tracks_presents(&self) -> bool {
        self.tracker.is_some()
    }
    pub fn stamp(&mut self, captured: Instant, output: &str) -> Instant {
        if self.tracker.is_none() {
            return captured;
        }
        let frequency = qpc_frequency();
        let mut counter = 0;
        // SAFETY: `counter` is a local i64 that outlives the call.
        if unsafe { QueryPerformanceCounter(&mut counter) }.is_err() {
            return captured;
        }
        if output != self.output {
            self.output = output.into();
            self.grid = refresh_grid(output, frequency);
            self.next_mode = counter + frequency;
            self.refiner = Refiner::default();
        } else if counter >= self.next_mode {
            // The output's refresh can change mid-stream (a game's mode switch, VRR off):
            // a stale grid would build violations that turn refinement off for good.
            self.next_mode = counter + frequency;
            let grid = refresh_grid(output, frequency);
            if grid != self.grid {
                self.grid = grid;
                self.refiner.reset_grid();
            }
        }
        let now = Instant::now();
        let age = now.saturating_duration_since(captured);
        if age > Duration::from_secs(2) {
            return captured;
        }
        let composition = counter - (age.as_secs_f64() * frequency as f64) as i64;
        self.poll_foreground_pid(composition, frequency, crate::foreground::process);
        let source = self.tracker.as_ref().unwrap().presents(
            self.pid,
            composition,
            self.chain,
            &mut self.presents,
            &mut self.counts,
        );
        if source != self.chain {
            self.chain = source;
            self.refiner.reset_source();
        }
        let refined = self.refiner.refine(
            composition,
            self.grid,
            &self.presents,
            frequency / 90000 + 1,
            frequency / 10,
        );
        let delta = Duration::from_secs_f64(
            (refined - composition).unsigned_abs() as f64 / frequency as f64,
        );
        if refined >= composition {
            captured.checked_add(delta).unwrap_or(captured)
        } else {
            captured.checked_sub(delta).unwrap_or(captured)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_grid_is_one_refresh_interval_or_unknown() {
        assert_eq!(grid(120, 10_000_000), 83_333);
        assert_eq!(grid(60, 10_000_000), 166_666);
        // EnumDisplaySettings reports 0 or 1 for the hardware default.
        assert_eq!(grid(1, 10_000_000), 0);
        assert_eq!(grid(0, 10_000_000), 0);
    }
    #[test]
    fn dxgi_event_abi_rejects_test_truncated_and_unrelated_presents() {
        let events = Events::new(1000, 1000);
        for pointer in [4, 8] {
            let mut data = vec![0; pointer + 8];
            data[..4].copy_from_slice(&0x1234u32.to_le_bytes());
            let mut record = EVENT_RECORD {
                UserContext: (&events as *const Events).cast_mut().cast(),
                UserData: data.as_mut_ptr().cast(),
                UserDataLength: data.len() as u16,
                ..Default::default()
            };
            record.EventHeader.ProviderId = DXGI;
            record.EventHeader.EventDescriptor.Id = 42;
            record.EventHeader.ProcessId = 17;
            record.EventHeader.TimeStamp = 2000;
            record.EventHeader.Flags = if pointer == 4 { 0x20 } else { 0 };
            // SAFETY: `record` points at live `events` and `data` with valid lengths.
            let send = |record: &mut EVENT_RECORD| unsafe { on_event(record) };
            send(&mut record);
            let saved = events.values.lock().unwrap().back().copied().unwrap();
            assert_eq!((saved.qpc, saved.pid, saved.chain), (2000, 17, 0x1234));
            let length = events.values.lock().unwrap().len();
            data[pointer] = 1; // DXGI_PRESENT_TEST
            send(&mut record);
            data[pointer] = 0;
            record.UserDataLength = pointer as u16;
            send(&mut record);
            record.UserDataLength = data.len() as u16;
            record.EventHeader.EventDescriptor.Id = 99;
            send(&mut record);
            assert_eq!(events.values.lock().unwrap().len(), length);
        }
    }
    #[test]
    fn out_of_order_presents_stay_sorted_and_the_window_keeps_ties_on_the_highest_chain() {
        let tracker = Tracker {
            session: CONTROLTRACE_HANDLE::default(),
            consumer: PROCESSTRACE_HANDLE { Value: u64::MAX },
            worker: None,
            events: Box::new(Events::new(i64::MAX / 2, i64::MAX / 2)),
        };
        let window = qpc_frequency();
        let composition = window;
        // Deliberately out of order, including both edges: a present at
        // `composition - window` and one after `composition` are outside it.
        for &(qpc, chain) in &[
            (composition - window / 40, 9u64),
            (composition - window, 7),
            (composition - window / 2, 7),
            (composition + 1, 7),
            (composition - window / 20, 9),
            (composition - window / 5, 7),
        ] {
            present_chain(&tracker.events, 17, qpc, chain);
        }
        let sorted = tracker
            .events
            .values
            .lock()
            .unwrap()
            .iter()
            .is_sorted_by_key(|e| e.qpc);
        assert!(sorted);
        let mut output = Vec::new();
        let mut counts = Vec::new();
        let expected = vec![composition - window / 20, composition - window / 40];
        let mut query = |pid| {
            output.clear();
            let chain = tracker.presents(pid, composition, 0, &mut output, &mut counts);
            (chain, output.clone())
        };
        // Chains 7 and 9 tie at two presents in the window: the higher chain wins.
        assert_eq!(query(17), (9, expected.clone()));
        // A reused count buffer must not keep the previous window's counts.
        assert_eq!(query(17), (9, expected));
        // Another process's presents are ignored.
        assert_eq!(query(18), (0, Vec::new()));
    }
    fn present(events: &Events, pid: u32, qpc: i64) {
        present_chain(events, pid, qpc, 7);
    }
    fn present_chain(events: &Events, pid: u32, qpc: i64, chain: u64) {
        let mut data = [0u8; 12];
        data[..8].copy_from_slice(&chain.to_le_bytes());
        let mut record = EVENT_RECORD {
            UserContext: (events as *const Events).cast_mut().cast(),
            UserData: data.as_mut_ptr().cast(),
            UserDataLength: data.len() as u16,
            ..Default::default()
        };
        record.EventHeader.ProviderId = DXGI;
        record.EventHeader.EventDescriptor.Id = 42;
        record.EventHeader.ProcessId = pid;
        record.EventHeader.TimeStamp = qpc;
        // SAFETY: `record` points at `events` and `data` within `UserDataLength`.
        unsafe { on_event(&mut record) };
    }
    fn recorded(events: &Events) -> Vec<(u32, i64)> {
        events
            .values
            .lock()
            .unwrap()
            .iter()
            .map(|e| (e.pid, e.qpc))
            .collect()
    }
    #[test]
    fn presents_of_unwatched_processes_are_skipped_only_while_a_watch_is_fresh() {
        let events = Events::new(i64::MAX / 2, 100);
        // Nothing watched yet: every process is recorded, so a first query finds history.
        let mut expected = vec![(17, 10), (18, 20)];
        for &(pid, qpc) in &expected {
            present(&events, pid, qpc);
        }
        assert_eq!(recorded(&events), expected);
        events.watch(17, 50);
        present(&events, 17, 60);
        present(&events, 18, 70);
        expected.push((17, 60));
        assert_eq!(recorded(&events), expected);
        // A second stream's process is recorded next to the first.
        events.watch(19, 80);
        present(&events, 19, 90);
        present(&events, 18, 100);
        expected.push((19, 90));
        assert_eq!(recorded(&events), expected);
        // Once every watch has expired, everything is recorded again.
        present(&events, 18, 181);
        expected.push((18, 181));
        assert_eq!(recorded(&events), expected);
        // An expired slot is reused, and the pid of no window is never watched.
        events.watch(0, 300);
        present(&events, 18, 310);
        events.watch(20, 400);
        present(&events, 18, 410);
        present(&events, 20, 420);
        assert_eq!(&recorded(&events)[5..], [(18, 310), (20, 420)]);
    }
    #[test]
    fn stale_session_name_parser_extracts_valid_pid_only() {
        let f = stale_session_pid;
        assert_eq!(f("ButterpolloPresent-1234-deadbeef"), Some(1234));
        let bad = [
            "ButterpolloPresent-0-deadbeef",
            "ButterpolloPresent-abc-deadbeef",
            "ButterpolloPresent-1234-",
            "ButterpolloPresent-1234",
            "OtherSession-1234-deadbeef",
        ];
        assert!(bad.into_iter().all(|s| f(s).is_none()));
    }
    #[test]
    fn a_query_finding_every_slot_taken_records_unfiltered() {
        let events = Events::new(i64::MAX / 2, 100);
        for pid in 1..=4 {
            events.watch(pid, 10);
        }
        present(&events, 9, 20);
        assert!(recorded(&events).is_empty());
        events.watch(5, 30);
        present(&events, 9, 40);
        assert_eq!(recorded(&events), [(9, 40)]);
    }
    #[test]
    fn poll_foreground_pid_resets_stale_pid_when_foreground_is_absent() {
        let mut stamper = Stamper {
            tracker: None,
            output: String::new(),
            grid: 0,
            next_mode: 0,
            next_poll: 0,
            pid: 0,
            chain: 0,
            presents: Vec::new(),
            counts: Vec::new(),
            refiner: Refiner::default(),
        };
        let frequency = 10_000_000;
        stamper.poll_foreground_pid(100, frequency, || Some(4242));
        assert_eq!(stamper.pid, 4242);
        // Within the 250 ms poll interval, `read_pid` is not invoked.
        stamper.poll_foreground_pid(100 + frequency / 8, frequency, || {
            panic!("polled before interval elapsed")
        });
        assert_eq!(stamper.pid, 4242);
        // Once due, a null foreground window (`None`) clears stale `pid` to `0`.
        stamper.poll_foreground_pid(100 + frequency / 4, frequency, || None);
        assert_eq!(stamper.pid, 0);
    }
}
