//! In-process Windows Multimedia capture endpoint for Workstation Mode.
//!
//! `mstscax.dll` feeds the child session's remote microphone through its
//! built-in `AUDIO_INPUT` channel. Its capture plugin opens a legacy `waveIn`
//! device by interface path. Because the ActiveX control runs inside our own
//! limited helper process, this module redirects that control's delayed winmm
//! imports to one private, write-only PCM capture endpoint. The endpoint has
//! no system device, no kernel driver and no path to the host's physical
//! microphone: only authenticated Work microphone blocks written through
//! [`feed`] can ever reach it.
//!
//! The hook is installed only after `mstscax` is loaded and before the control
//! connects. All state is process-local. Audio blocks are converted and copied
//! into the control's queued `WAVEHDR` buffers immediately while the caller's
//! live-authorization predicate still holds; a small bounded carry covers
//! buffer refill gaps.

use crate::os_helpers::Timer;
use anyhow::{Context, Result, bail, ensure};
use butterpollo_media_policy::workstation::playback::BLOCK_EXPIRY;
use std::{
    collections::VecDeque,
    ffi::c_void,
    mem::size_of,
    ptr,
    sync::{Condvar, Mutex, OnceLock},
    thread::ThreadId,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, WPARAM},
        Media::{
            Audio::{
                CALLBACK_EVENT, CALLBACK_FUNCTION, CALLBACK_THREAD, CALLBACK_TYPEMASK,
                CALLBACK_WINDOW, HWAVEIN, MIDI_WAVE_OPEN_TYPE, WAVE_FORMAT_PCM, WAVE_FORMAT_QUERY,
                WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, WAVERR_BADFORMAT, WAVERR_STILLPLAYING,
                WAVERR_UNPREPARED, WHDR_DONE, WHDR_INQUEUE, WHDR_PREPARED,
            },
            MMSYSERR_ALLOCATED, MMSYSERR_INVALHANDLE, MMSYSERR_INVALPARAM, MMSYSERR_NOTSUPPORTED,
            Multimedia::{
                DRV_QUERYDEVICEINTERFACE, DRV_QUERYDEVICEINTERFACESIZE,
                DRV_QUERYFUNCTIONINSTANCEID, DRV_QUERYFUNCTIONINSTANCEIDSIZE,
            },
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect},
            Threading::SetEvent,
            WindowsProgramming::IMAGE_DELAYLOAD_DESCRIPTOR,
        },
        UI::WindowsAndMessaging::{PostMessageW, PostThreadMessageW},
    },
    core::w,
};
use zeroize::Zeroize;

/// Stable endpoint identifier offered to the ActiveX control and stored in its
/// `AudioCaptureDevice` property. It exists nowhere else on the system.
pub const DEVICE_ID: &str = "{0.0.1.00000000}.{6f1c4a6e-8b3d-4f9a-9d1e-7c2b5a4e8f10}";

const MM_WIM_OPEN: u32 = 0x3BE;
const MM_WIM_CLOSE: u32 = 0x3BF;
const MM_WIM_DATA: u32 = 0x3C0;
const CALLBACK_NULL_FLAG: u32 = 0;
const FAKE_HANDLE: usize = 0x5257_4D49;
const INPUT_RATE: u32 = 48_000;
const INPUT_SAMPLES: usize = 240;
const MAX_PENDING: usize = 4800;
const MAX_IMPORT_NAME: usize = 256;
const TIMER_TICK: Duration = Duration::from_millis(1);

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static POST_QUEUE: OnceLock<PostQueue> = OnceLock::new();
static TIMER: OnceLock<()> = OnceLock::new();
static TIMER_WAKE: OnceLock<TimerWake> = OnceLock::new();
static PATCHED: OnceLock<Mutex<Option<usize>>> = OnceLock::new();

struct TimerWake {
    active: Mutex<bool>,
    wake: Condvar,
}

fn timer_wake() -> &'static TimerWake {
    TIMER_WAKE.get_or_init(|| TimerWake {
        active: Mutex::new(false),
        wake: Condvar::new(),
    })
}

fn wake_timer() {
    let wake = timer_wake();
    let mut awake = wake.active.lock().unwrap_or_else(|e| e.into_inner());
    *awake = true;
    wake.wake.notify_one();
}

#[derive(Default)]
struct NotifierState {
    items: VecDeque<Post>,
    next_seq: u64,
    running: bool,
    thread_id: Option<ThreadId>,
    in_flight: Option<(u64, u64)>,
}

struct PostQueue {
    state: Mutex<NotifierState>,
    wake: Condvar,
}

fn post_queue() -> &'static PostQueue {
    POST_QUEUE.get_or_init(|| PostQueue {
        state: Mutex::new(NotifierState::default()),
        wake: Condvar::new(),
    })
}

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(State::default()))
}

/// The `mstscax` capture plugin may register a null callback, callback
/// function, window, thread or event. Window, thread and event notifications
/// are non-blocking and delivered synchronously after releasing the state lock;
/// callback functions are serialized on one retryable notifier thread so they
/// may re-enter the waveIn hooks without deadlocking.
#[derive(Clone, Copy, Debug)]
enum Notify {
    Null,
    Window(usize),
    Function { proc: usize, instance: usize },
    Thread(u32),
    Event(usize),
}

type WaveInProc = unsafe extern "system" fn(*mut c_void, u32, usize, usize, usize);

impl Notify {
    fn new(kind: u32, callback: usize, instance: usize) -> Option<Self> {
        if kind == CALLBACK_NULL_FLAG {
            return Some(Self::Null);
        }
        if callback == 0 {
            return None;
        }
        if kind == CALLBACK_WINDOW.0 {
            Some(Self::Window(callback))
        } else if kind == CALLBACK_FUNCTION.0 {
            Some(Self::Function {
                proc: callback,
                instance,
            })
        } else if kind == CALLBACK_THREAD.0 {
            Some(Self::Thread(callback as u32))
        } else if kind == CALLBACK_EVENT.0 {
            Some(Self::Event(callback))
        } else {
            None
        }
    }

    fn send(self, message: u32, handle: usize, header: usize) {
        match self {
            Self::Null => {}
            Self::Window(hwnd) => {
                // SAFETY: `hwnd` is the live callback window supplied to
                // waveInOpen; posting a standard MME notification never blocks.
                let _ = unsafe {
                    PostMessageW(
                        Some(HWND(hwnd as *mut c_void)),
                        message,
                        WPARAM(handle),
                        LPARAM(header as isize),
                    )
                };
            }
            Self::Function { proc, instance } => {
                // SAFETY: `proc` is the dwCallback function pointer supplied
                // with CALLBACK_FUNCTION; `instance` is its matching
                // dwInstance. The caller holds no state lock.
                let callback: WaveInProc =
                    unsafe { std::mem::transmute::<usize, WaveInProc>(proc) };
                // SAFETY: the callback uses the exact MME waveInProc
                // signature and instance from waveInOpen; the state lock is
                // not held.
                unsafe { callback(FAKE_HANDLE as *mut c_void, message, instance, header, 0) };
            }
            Self::Thread(thread) => {
                // SAFETY: `thread` is the callback thread identifier supplied
                // to waveInOpen with CALLBACK_THREAD.
                let _ = unsafe {
                    PostThreadMessageW(thread, message, WPARAM(handle), LPARAM(header as isize))
                };
            }
            Self::Event(event) => {
                // SAFETY: `event` is the live event handle supplied with
                // CALLBACK_EVENT.
                let _ = unsafe { SetEvent(HANDLE(event as *mut c_void)) };
            }
        }
    }
}

type MessagePost = (u32, usize, usize);

struct Post {
    stream_id: u64,
    seq: u64,
    notify: Notify,
    message: u32,
    handle: usize,
    header: usize,
}

fn spawn_notifier() -> std::io::Result<ThreadId> {
    let handle = std::thread::Builder::new()
        .name("work-mic-notify".into())
        .spawn(|| {
            let queue = post_queue();
            let id = std::thread::current().id();
            struct NotifierGuard {
                queue: &'static PostQueue,
                id: ThreadId,
            }
            impl Drop for NotifierGuard {
                fn drop(&mut self) {
                    let mut state = self.queue.state.lock().unwrap_or_else(|p| p.into_inner());
                    if state.thread_id == Some(self.id) {
                        state.running = false;
                        state.thread_id = None;
                        state.in_flight = None;
                    }
                    self.queue.wake.notify_all();
                }
            }
            let _guard = NotifierGuard { queue, id };
            loop {
                let post = {
                    let mut state = queue.state.lock().unwrap_or_else(|p| p.into_inner());
                    if state.thread_id == Some(id) {
                        state.in_flight = None;
                    }
                    queue.wake.notify_all();
                    loop {
                        if let Some(post) = state.items.pop_front() {
                            state.in_flight = Some((post.seq, post.stream_id));
                            break post;
                        }
                        state = match queue.wake.wait(state) {
                            Ok(state) => state,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                    }
                };
                post.notify.send(post.message, post.handle, post.header);
            }
        })?;
    Ok(handle.thread().id())
}

struct DispatchTicket {
    stream_id: u64,
    notify: Notify,
    direct_posts: Vec<MessagePost>,
    target_seq: Option<u64>,
    fence: bool,
}

/// Enqueue function-callback notifications WHILE `STATE` is held (fixed lock
/// order: `STATE -> post_queue().state`, non-blocking push only). Callers must
/// drop `STATE` before calling [`finish_dispatch`].
fn enqueue_locked(
    stream_id: u64,
    notify: Notify,
    posts: Vec<MessagePost>,
    fence: bool,
) -> DispatchTicket {
    match notify {
        Notify::Null => DispatchTicket {
            stream_id,
            notify,
            direct_posts: Vec::new(),
            target_seq: None,
            fence: false,
        },
        Notify::Window(_) | Notify::Thread(_) | Notify::Event(_) => DispatchTicket {
            stream_id,
            notify,
            direct_posts: posts,
            target_seq: None,
            fence: false,
        },
        Notify::Function { .. } => {
            if posts.is_empty() && !fence {
                return DispatchTicket {
                    stream_id,
                    notify,
                    direct_posts: Vec::new(),
                    target_seq: None,
                    fence: false,
                };
            }
            let queue = post_queue();
            let mut state = queue
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (message, handle, header) in posts {
                state.next_seq = state.next_seq.wrapping_add(1).max(1);
                let seq = state.next_seq;
                state.items.push_back(Post {
                    stream_id,
                    seq,
                    notify,
                    message,
                    handle,
                    header,
                });
            }
            let target_seq = state.next_seq;
            DispatchTicket {
                stream_id,
                notify,
                direct_posts: Vec::new(),
                target_seq: Some(target_seq),
                fence,
            }
        }
    }
}

/// Complete notification dispatch after releasing `STATE`. Window, thread and
/// event callbacks run synchronously; function callbacks are driven on the
/// serialized notifier thread or drained inline on spawn failure.
fn finish_dispatch(ticket: DispatchTicket) {
    match ticket.notify {
        Notify::Null => {}
        Notify::Window(_) | Notify::Thread(_) | Notify::Event(_) => {
            for (message, handle, header) in ticket.direct_posts {
                ticket.notify.send(message, handle, header);
            }
        }
        Notify::Function { .. } => {
            if let Some(target_seq) = ticket.target_seq {
                drive_function_queue(ticket.stream_id, target_seq, ticket.fence);
            }
        }
    }
}

fn take_fallback_posts(state: &mut NotifierState, stream_id: u64, max_seq: u64) -> Vec<Post> {
    let mut batch = Vec::new();
    let mut remaining = VecDeque::with_capacity(state.items.len());
    for post in state.items.drain(..) {
        if post.stream_id == stream_id && post.seq <= max_seq {
            batch.push(post);
        } else {
            remaining.push_back(post);
        }
    }
    state.items = remaining;
    batch
}

fn drive_function_queue(stream_id: u64, target_seq: u64, fence: bool) {
    let current_id = std::thread::current().id();
    let queue = post_queue();
    let initial = {
        let mut state = queue
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if !state.items.is_empty()
                && !state.running
                && state.in_flight.is_none()
                && state.thread_id.is_none()
            {
                match spawn_notifier() {
                    Ok(thread_id) => {
                        state.running = true;
                        state.thread_id = Some(thread_id);
                    }
                    Err(error) => {
                        tracing::error!(%error, "Workstation microphone notifier spawn failed");
                    }
                }
            }
            if state.running {
                queue.wake.notify_all();
                if !fence || state.thread_id == Some(current_id) {
                    return;
                }
                while state.running && has_pending_for_stream(&state, stream_id, target_seq) {
                    state = match queue.wake.wait(state) {
                        Ok(state) => state,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                }
                if state.running || !has_pending_for_stream(&state, stream_id, target_seq) {
                    return;
                }
                continue;
            }
            // Spawn failed or the notifier exited while draining: wait for any
            // other thread's in-flight callback before taking the inline slot.
            if state.in_flight.is_some() && state.thread_id != Some(current_id) {
                state = match queue.wake.wait(state) {
                    Ok(state) => state,
                    Err(poisoned) => poisoned.into_inner(),
                };
                continue;
            }
            if state.thread_id == Some(current_id) {
                // Reentrant call while this thread owns InlineGuard; its drain
                // loop will pick up every newly queued post before releasing.
                return;
            }
            let batch = take_fallback_posts(&mut state, stream_id, target_seq);
            if batch.is_empty() {
                return;
            }
            let last_seq = batch.last().map_or(target_seq, |post| post.seq);
            state.in_flight = Some((last_seq, stream_id));
            state.thread_id = Some(current_id);
            break batch;
        }
    };
    struct InlineGuard {
        queue: &'static PostQueue,
        id: ThreadId,
    }
    impl Drop for InlineGuard {
        fn drop(&mut self) {
            let mut state = self.queue.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.thread_id == Some(self.id) {
                state.in_flight = None;
                state.thread_id = None;
            }
            self.queue.wake.notify_all();
        }
    }
    let _guard = InlineGuard {
        queue,
        id: current_id,
    };
    let mut batch = initial;
    loop {
        for post in batch {
            post.notify.send(post.message, post.handle, post.header);
        }
        let mut state = queue
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next = take_fallback_posts(&mut state, stream_id, u64::MAX);
        if next.is_empty()
            && !state.running
            && let Some(front_stream) = state.items.front().map(|post| post.stream_id)
        {
            next = take_fallback_posts(&mut state, front_stream, u64::MAX);
        }
        if next.is_empty() {
            if state.thread_id == Some(current_id) {
                state.in_flight = None;
                state.thread_id = None;
            }
            queue.wake.notify_all();
            return;
        }
        if let Some(last) = next.last() {
            state.in_flight = Some((last.seq, last.stream_id));
        }
        batch = next;
    }
}

/// Fence until no function callback is in flight (including when a concurrent
/// `hook_close` already removed `state.stream` from `STATE`).
fn fence_in_flight() {
    let Some(queue) = POST_QUEUE.get() else {
        return;
    };
    let current_id = std::thread::current().id();
    let pending = {
        let mut state = queue
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.thread_id == Some(current_id) {
            return;
        }
        while state.in_flight.is_some() && !state.running {
            state = match queue.wake.wait(state) {
                Ok(state) => state,
                Err(poisoned) => poisoned.into_inner(),
            };
        }
        if state.thread_id == Some(current_id) {
            return;
        }
        state
            .items
            .front()
            .map(|post| (post.stream_id, state.next_seq))
            .or_else(|| state.in_flight.map(|(seq, id)| (id, seq)))
    };
    if let Some((stream_id, target_seq)) = pending {
        drive_function_queue(stream_id, target_seq, true);
    }
}

fn has_pending_for_stream(state: &NotifierState, stream_id: u64, target_seq: u64) -> bool {
    state
        .in_flight
        .is_some_and(|(seq, id)| id == stream_id && seq <= target_seq)
        || state
            .items
            .iter()
            .any(|post| post.stream_id == stream_id && post.seq <= target_seq)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Format {
    channels: u16,
    rate: u32,
    block_align: u16,
}

struct Stream {
    id: u64,
    notify: Notify,
    format: Format,
    running: bool,
    queued: VecDeque<usize>,
    filled: u32,
    started: Option<Instant>,
    pending: VecDeque<i16>,
    pending_at: VecDeque<(Instant, usize)>,
    input: VecDeque<i16>,
    input_at: Option<Instant>,
    input_base: u64,
    input_total: u64,
    input_pos: f64,
}

fn wipe_deque(buf: &mut VecDeque<i16>) {
    let (a, b) = buf.as_mut_slices();
    a.zeroize();
    b.zeroize();
    buf.clear();
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.clear_buffers();
    }
}

impl Stream {
    #[cfg(test)]
    fn new(notify: Notify, format: Format) -> Self {
        Self::new_with_id(0, notify, format)
    }

    fn new_with_id(id: u64, notify: Notify, format: Format) -> Self {
        Self {
            id,
            notify,
            format,
            running: false,
            queued: VecDeque::new(),
            filled: 0,
            started: None,
            pending: VecDeque::new(),
            pending_at: VecDeque::new(),
            input: VecDeque::new(),
            input_at: None,
            input_base: 0,
            input_total: 0,
            input_pos: 0.0,
        }
    }

    fn max_pending(&self) -> usize {
        let frames = (u64::from(self.format.rate) * BLOCK_EXPIRY.as_millis() as u64) / 1000;
        (frames as usize)
            .saturating_mul(usize::from(self.format.channels))
            .clamp(1, MAX_PENDING)
    }

    fn clear_buffers(&mut self) {
        wipe_deque(&mut self.pending);
        self.pending_at.clear();
        wipe_deque(&mut self.input);
        self.input_at = None;
        self.input_base = 0;
        self.input_total = 0;
        self.input_pos = 0.0;
    }

    fn wipe_front_header(&mut self) {
        if let Some(header) = self.queued.front().copied() {
            let filled = self.filled.min(header_length(header)) as usize;
            let data = header_data(header);
            if filled != 0 && !data.is_null() {
                // SAFETY: `filled` is within the queued WAVEHDR's buffer.
                unsafe { ptr::write_bytes(data, 0, filled) };
            }
            self.filled = 0;
            set_recorded(header, 0);
        }
    }

    fn pop_pending(&mut self) -> Option<i16> {
        let sample = self.pending.pop_front()?;
        if let Some((_, count)) = self.pending_at.front_mut() {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.pending_at.pop_front();
            }
        }
        Some(sample)
    }

    fn push_pending(&mut self, at: Instant, value: i16) {
        let channels = usize::from(self.format.channels.max(1));
        let cap = (self.max_pending() / channels).max(1) * channels;
        if self.pending.len() >= cap {
            let drop_frames = (self.pending.len() - cap + 1).div_ceil(channels);
            let drop_samples = drop_frames * channels;
            for _ in 0..drop_samples {
                if self.pop_pending().is_none() {
                    break;
                }
            }
        }
        self.pending.push_back(value);
        if let Some((last_at, count)) = self.pending_at.back_mut()
            && *last_at == at
        {
            *count += 1;
        } else {
            self.pending_at.push_back((at, 1));
        }
    }

    fn expire_pending(&mut self, now: Instant) {
        while let Some(&(at, count)) = self.pending_at.front() {
            if now.saturating_duration_since(at) < BLOCK_EXPIRY {
                break;
            }
            self.pending_at.pop_front();
            for _ in 0..count {
                if self.pending.pop_front().is_none() {
                    break;
                }
            }
        }
        if self
            .input_at
            .is_some_and(|at| now.saturating_duration_since(at) >= BLOCK_EXPIRY)
        {
            wipe_deque(&mut self.input);
            self.input_at = None;
            self.input_base = 0;
            self.input_total = 0;
            self.input_pos = 0.0;
        }
    }

    fn buffer_frames(&self, bytes: u32) -> u32 {
        bytes / u32::from(self.format.block_align.max(1))
    }

    fn duration(&self, bytes: u32) -> Duration {
        let frames = self.buffer_frames(bytes);
        Duration::from_secs_f64(f64::from(frames) / f64::from(self.format.rate.max(1)))
    }
}

#[derive(Default)]
struct State {
    next_stream_id: u64,
    stream: Option<Stream>,
}

impl State {
    fn alloc_stream_id(&mut self) -> u64 {
        self.next_stream_id = self.next_stream_id.wrapping_add(1).max(1);
        self.next_stream_id
    }
}

/// Process-global hook target. Called only from our own patched import slots,
/// which live in the helper process that hosts `mstscax`.
pub fn install() -> Result<()> {
    // SAFETY: the module name is a static NUL-terminated wide string and the
    // returned handle is only read as the mapped image base.
    let module = unsafe { GetModuleHandleW(w!("mstscax.dll")) }
        .context("the RDP client control module is not loaded")?;
    let base = module.0 as usize;
    let mut patched = PATCHED
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if *patched == Some(base) {
        return Ok(());
    }
    let patched_count = patch_delay_imports(base)?;
    ensure!(
        patched_count == 9,
        "mstscax did not expose the expected WINMM capture imports"
    );
    *patched = Some(base);
    TIMER.get_or_init(|| {
        if let Err(error) = std::thread::Builder::new()
            .name("work-mic-capture".into())
            .spawn(|| {
                let timer = match Timer::new() {
                    Ok(timer) => Some(timer),
                    Err(error) => {
                        tracing::warn!(%error, "Workstation microphone high-resolution timer unavailable");
                        None
                    }
                };
                loop {
                    if tick() {
                        match &timer {
                            Some(timer) => timer.until(Instant::now() + TIMER_TICK),
                            None => std::thread::sleep(TIMER_TICK),
                        }
                    } else {
                        let wake = timer_wake();
                        let mut awake = wake.active.lock().unwrap_or_else(|e| e.into_inner());
                        while !*awake {
                            awake = wake.wake.wait(awake).unwrap_or_else(|e| e.into_inner());
                        }
                        *awake = false;
                    }
                }
            })
        {
            tracing::error!(%error, "Workstation microphone timer stopped");
        }
    });
    Ok(())
}

/// Clear all capture state before a new control connects and fence any queued
/// function callbacks before the control window is destroyed. The import patch
/// remains valid for the process-lifetime module image.
pub fn reset() {
    let ticket = STATE.get().and_then(|s| {
        let mut state = s.lock().ok()?;
        wake_timer();
        state
            .stream
            .take()
            .map(|stream| enqueue_locked(stream.id, stream.notify, Vec::new(), true))
    });
    if let Some(ticket) = ticket {
        finish_dispatch(ticket);
    } else {
        fence_in_flight();
    }
}

/// Deliver one authenticated 5 ms mono 48 kHz Work microphone block. The
/// caller's live grant and age predicate is checked after taking the state
/// lock and immediately before any sample conversion or copy. A denied or
/// stale block is discarded synchronously and leaves queued buffers intact.
/// Returns whether an open, running capture stream consumed the block.
pub fn feed(samples: &[i16], authorized: &dyn Fn() -> bool) -> Result<bool> {
    ensure!(
        samples.len() == INPUT_SAMPLES,
        "unexpected Workstation microphone block length"
    );
    let ticket = {
        let mut state = state()
            .lock()
            .map_err(|_| anyhow::anyhow!("microphone busy"))?;
        if !authorized() {
            if let Some(stream) = state.stream.as_mut() {
                stream.clear_buffers();
            }
            return Ok(false);
        }
        let Some(stream) = state.stream.as_mut() else {
            return Ok(false);
        };
        if !stream.running {
            stream.clear_buffers();
            return Ok(false);
        }
        let now = Instant::now();
        stream.push_input_at(samples, now);
        let posts = stream.pump(now);
        if !stream.queued.is_empty() {
            wake_timer();
        }
        enqueue_locked(stream.id, stream.notify, posts, false)
    };
    // Notify after releasing the state lock: a window callback re-enters the
    // waveIn hooks (add buffer / unprepare), and a function callback runs on
    // its serialized notifier thread.
    finish_dispatch(ticket);
    Ok(true)
}

/// Discard buffered input and carry samples when a Work microphone route is
/// stopped without closing the control's capture stream.
pub fn clear_pending() {
    if let Some(state) = STATE.get()
        && let Ok(mut state) = state.lock()
        && let Some(stream) = state.stream.as_mut()
    {
        stream.clear_buffers();
        stream.wipe_front_header();
    }
}

fn tick() -> bool {
    let (ticket, active) = {
        let Ok(mut state) = state().lock() else {
            return false;
        };
        let Some(stream) = state.stream.as_mut() else {
            return false;
        };
        if !stream.running {
            return false;
        }
        let posts = stream.pump(Instant::now());
        let active = !stream.queued.is_empty();
        (
            enqueue_locked(stream.id, stream.notify, posts, false),
            active,
        )
    };
    finish_dispatch(ticket);
    active
}

impl Stream {
    #[cfg(test)]
    fn push_input(&mut self, samples: &[i16]) {
        self.push_input_at(samples, Instant::now());
    }

    fn push_input_at(&mut self, samples: &[i16], now: Instant) {
        self.expire_pending(now);
        if self.format.rate == INPUT_RATE {
            for &value in samples {
                for _ in 0..self.format.channels {
                    self.push_pending(now, value);
                }
            }
            return;
        }
        self.input_at = Some(now);
        self.input.extend(samples.iter().copied());
        self.input_total = self.input_total.saturating_add(samples.len() as u64);
        let step = f64::from(INPUT_RATE) / f64::from(self.format.rate.max(1));
        while self.input_pos.is_finite() && self.input_pos >= 0.0 {
            let index = self.input_pos.floor() as u64;
            let fraction = self.input_pos - index as f64;
            if index.saturating_add(1) >= self.input_total {
                break;
            }
            let base = self.input_base;
            let Some(&a) = self.input.get((index - base) as usize) else {
                break;
            };
            let Some(&b) = self.input.get((index + 1 - base) as usize) else {
                break;
            };
            let value = (f64::from(a) + (f64::from(b) - f64::from(a)) * fraction)
                .round()
                .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
            for _ in 0..self.format.channels {
                self.push_pending(now, value);
            }
            self.input_pos += step;
        }
        let keep_from = (self.input_pos.floor() as u64).saturating_sub(2);
        while self.input_base < keep_from {
            if self.input.pop_front().is_none() {
                break;
            }
            self.input_base += 1;
        }
    }

    /// Fill the front queued buffer from pending samples after expiring stale
    /// blocks. Completion and notification happen in `pump`, once the buffer
    /// is full or its duration has elapsed.
    fn drain_at(&mut self, now: Instant) {
        self.expire_pending(now);
        let Some(header) = self.queued.front().copied() else {
            return;
        };
        let length = header_length(header) as usize;
        let filled = self.filled as usize;
        if filled >= length {
            return;
        }
        let room = (length - filled) / 2;
        if room == 0 {
            return;
        }
        let take = room.min(self.pending.len());
        if take == 0 {
            return;
        }
        let data = header_data(header);
        // SAFETY: the caller queued this WAVEHDR and Windows allows the
        // audio driver to write up to dwBufferLength bytes at lpData.
        unsafe {
            for slot in 0..take {
                let sample = self.pop_pending().unwrap_or(0);
                ptr::write_unaligned(data.add(filled + slot * 2).cast::<i16>(), sample);
            }
        }
        self.filled += (take * 2) as u32;
        set_recorded(header, self.filled);
    }

    /// Move pending samples into queued buffers and complete every buffer
    /// that is full or has served its nominal duration. Completed buffers
    /// are returned for notification after the state lock is released.
    fn pump(&mut self, now: Instant) -> Vec<MessagePost> {
        let mut posts = Vec::new();
        if !self.running {
            self.drain_at(now);
            return posts;
        }
        while let Some(header) = self.queued.front().copied() {
            let length = header_length(header);
            self.drain_at(now);
            let started = *self.started.get_or_insert(now);
            let full = self.filled >= length;
            let elapsed =
                length != 0 && now.saturating_duration_since(started) >= self.duration(length);
            if !full && !elapsed {
                break;
            }
            complete_buffer(self, header, length, now);
            posts.push((MM_WIM_DATA, FAKE_HANDLE, header));
        }
        posts
    }
}

fn complete_buffer(stream: &mut Stream, header: usize, length: u32, now: Instant) {
    if stream.filled < length {
        let data = header_data(header);
        let remaining = (length - stream.filled) as usize;
        // SAFETY: remaining bytes lie within the prepared WAVEHDR buffer.
        unsafe { ptr::write_bytes(data.add(stream.filled as usize), 0, remaining) };
    }
    set_recorded(header, length);
    let flags = header_flags(header);
    write_flags(header, (flags & !WHDR_INQUEUE) | WHDR_DONE);
    let prev_started = stream.started;
    stream.queued.pop_front();
    stream.filled = 0;
    let has_next = !stream.queued.is_empty();
    stream.started = if stream.running && has_next {
        let dur = stream.duration(length);
        let advanced = prev_started.map_or(now, |start| start + dur);
        // Preserve nominal buffer cadence across normal timer overshoot; re-anchor
        // to `now` only after a stall longer than one full buffer period.
        if now.saturating_duration_since(advanced) > dur {
            Some(now)
        } else {
            Some(advanced)
        }
    } else {
        None
    };
}

fn header_data(header: usize) -> *mut u8 {
    // SAFETY: a queued WAVEHDR is owned by the application for the duration
    // of the queue; read its packed fields without forming references.
    let data = unsafe { ptr::read_unaligned(ptr::addr_of!((*(header as *const WAVEHDR)).lpData)) };
    data.0.cast::<u8>()
}

fn header_length(header: usize) -> u32 {
    // SAFETY: see `header_data`.
    unsafe { ptr::read_unaligned(ptr::addr_of!((*(header as *const WAVEHDR)).dwBufferLength)) }
}

fn header_flags(header: usize) -> u32 {
    // SAFETY: see `header_data`.
    unsafe { ptr::read_unaligned(ptr::addr_of!((*(header as *const WAVEHDR)).dwFlags)) }
}

fn write_flags(header: usize, flags: u32) {
    // SAFETY: see `header_data`; the application owns the header outside the queue.
    unsafe {
        ptr::write_unaligned(
            ptr::addr_of_mut!((*(header as *mut WAVEHDR)).dwFlags),
            flags,
        );
    }
}

fn set_recorded(header: usize, bytes: u32) {
    // SAFETY: see `header_data`.
    unsafe {
        ptr::write_unaligned(
            ptr::addr_of_mut!((*(header as *mut WAVEHDR)).dwBytesRecorded),
            bytes,
        );
    }
}

fn device_interface() -> &'static [u16] {
    static UTF16: OnceLock<Box<[u16]>> = OnceLock::new();
    UTF16.get_or_init(|| {
        DEVICE_ID
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
            .into_boxed_slice()
    })
}

unsafe extern "system" fn hook_get_num_devs() -> u32 {
    1
}

unsafe extern "system" fn hook_message(hwi: HWAVEIN, message: u32, dw1: usize, dw2: usize) -> u32 {
    let handle = hwi.0 as usize;
    if handle != 0 && handle != FAKE_HANDLE && handle != WAVE_MAPPER as usize {
        return MMSYSERR_INVALHANDLE;
    }
    match message {
        DRV_QUERYDEVICEINTERFACESIZE | DRV_QUERYFUNCTIONINSTANCEIDSIZE => {
            if dw1 == 0 {
                return MMSYSERR_INVALPARAM;
            }
            let bytes = (device_interface().len() * 2) as u32;
            // SAFETY: the control passed a live DWORD output pointer for the
            // documented DRV_QUERY*SIZE message.
            unsafe { ptr::write_unaligned(dw1 as *mut u32, bytes) };
            0
        }
        DRV_QUERYDEVICEINTERFACE | DRV_QUERYFUNCTIONINSTANCEID => {
            if dw1 == 0 {
                return MMSYSERR_INVALPARAM;
            }
            let name = device_interface();
            let bytes = name.len() * 2;
            if dw2 < bytes {
                return MMSYSERR_INVALPARAM;
            }
            // SAFETY: the control supplied a buffer of dw2 bytes for this
            // documented query.
            unsafe { ptr::copy_nonoverlapping(name.as_ptr().cast::<u8>(), dw1 as *mut u8, bytes) };
            0
        }
        _ => MMSYSERR_NOTSUPPORTED,
    }
}

const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
/// `KSDATAFORMAT_SUBTYPE_PCM` (`{00000001-0000-0010-8000-00AA00389B71}`) in
/// little-endian Windows `GUID` byte layout.
const KSDATAFORMAT_SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, // Data1 = 0x00000001
    0x00, 0x00, // Data2 = 0x0000
    0x10, 0x00, // Data3 = 0x0010
    0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71, // Data4
];
const MIN_SAMPLE_RATE: u32 = 8_000;
const MAX_SAMPLE_RATE: u32 = INPUT_RATE;

/// Validate a caller-supplied `WAVEFORMATEX` or `WAVEFORMATEXTENSIBLE`.
///
/// # Safety
/// When non-null, `format` must point to a readable `WAVEFORMATEX`, and when
/// `wFormatTag == WAVE_FORMAT_EXTENSIBLE` with `cbSize >= 22`, to at least
/// `size_of::<WAVEFORMATEX>() + 22` readable bytes.
unsafe fn parse_wave_format(format: *const WAVEFORMATEX) -> Option<Format> {
    if format.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `format` points to a readable WAVEFORMATEX.
    let base = unsafe { ptr::read_unaligned(format) };
    let format_tag = base.wFormatTag;
    let channels = base.nChannels;
    let rate = base.nSamplesPerSec;
    let bits = base.wBitsPerSample;
    let align = base.nBlockAlign;
    let cb_size = base.cbSize;
    if bits != 16
        || !(channels == 1 || channels == 2)
        || !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&rate)
        || align != channels.saturating_mul(2)
    {
        return None;
    }
    if format_tag == WAVE_FORMAT_PCM as u16 {
        return Some(Format {
            channels,
            rate,
            block_align: align,
        });
    }
    if format_tag == WAVE_FORMAT_EXTENSIBLE_TAG && cb_size >= 22 {
        let ext = (format as *const u8).wrapping_add(size_of::<WAVEFORMATEX>());
        // SAFETY: caller guarantees `size_of::<WAVEFORMATEX>() + 22` readable
        // bytes when `wFormatTag == WAVE_FORMAT_EXTENSIBLE` and `cbSize >= 22`.
        let valid_bits = unsafe { ptr::read_unaligned(ext.cast::<u16>()) };
        let mut subformat = [0u8; 16];
        // SAFETY: offset 6..22 lies within the 22-byte WAVEFORMATEXTENSIBLE
        // extension (wValidBitsPerSample: 2, dwChannelMask: 4, SubFormat: 16).
        unsafe { ptr::copy_nonoverlapping(ext.add(6), subformat.as_mut_ptr(), 16) };
        if valid_bits == 16 && subformat == KSDATAFORMAT_SUBTYPE_PCM {
            return Some(Format {
                channels,
                rate,
                block_align: align,
            });
        }
    }
    None
}

unsafe extern "system" fn hook_open(
    phwi: *mut HWAVEIN,
    device: u32,
    format: *const WAVEFORMATEX,
    callback: usize,
    instance: usize,
    flags: MIDI_WAVE_OPEN_TYPE,
) -> u32 {
    if format.is_null() {
        return MMSYSERR_INVALPARAM;
    }
    if device != 0 && device != WAVE_MAPPER {
        return MMSYSERR_INVALHANDLE;
    }
    // SAFETY: the caller supplied a live WAVEFORMATEX (or WAVEFORMATEXTENSIBLE
    // when wFormatTag == 0xFFFE and cbSize >= 22) for the duration of open.
    let Some(parsed) = (unsafe { parse_wave_format(format) }) else {
        return WAVERR_BADFORMAT;
    };
    if flags.0 & WAVE_FORMAT_QUERY.0 != 0 {
        return 0;
    }
    if phwi.is_null() {
        return MMSYSERR_INVALPARAM;
    }
    let Some(notify) = Notify::new(flags.0 & CALLBACK_TYPEMASK.0, callback, instance) else {
        return WAVERR_BADFORMAT;
    };
    let ticket = {
        let Ok(mut state) = state().lock() else {
            return MMSYSERR_ALLOCATED;
        };
        if state.stream.is_some() {
            return MMSYSERR_ALLOCATED;
        }
        let stream_id = state.alloc_stream_id();
        state.stream = Some(Stream::new_with_id(stream_id, notify, parsed));
        // SAFETY: phwi is a live output pointer checked above.
        unsafe { ptr::write_unaligned(phwi, HWAVEIN(FAKE_HANDLE as *mut c_void)) };
        enqueue_locked(
            stream_id,
            notify,
            vec![(MM_WIM_OPEN, FAKE_HANDLE, 0)],
            false,
        )
    };
    finish_dispatch(ticket);
    0
}

unsafe extern "system" fn hook_prepare(hwi: HWAVEIN, header: *mut WAVEHDR, _bytes: u32) -> u32 {
    if hwi.0 as usize != FAKE_HANDLE || header.is_null() {
        return MMSYSERR_INVALHANDLE;
    }
    let Ok(state) = state().lock() else {
        return MMSYSERR_INVALHANDLE;
    };
    let Some(stream) = state.stream.as_ref() else {
        return MMSYSERR_INVALHANDLE;
    };
    let address = header as usize;
    let flags = header_flags(address);
    if flags & WHDR_PREPARED != 0 {
        return 0;
    }
    let length = header_length(address);
    let align = u32::from(stream.format.block_align.max(1));
    if length == 0 || !length.is_multiple_of(align) || header_data(address).is_null() {
        return MMSYSERR_INVALPARAM;
    }
    write_flags(address, flags | WHDR_PREPARED);
    0
}

unsafe extern "system" fn hook_unprepare(hwi: HWAVEIN, header: *mut WAVEHDR, _bytes: u32) -> u32 {
    if hwi.0 as usize != FAKE_HANDLE || header.is_null() {
        return MMSYSERR_INVALHANDLE;
    }
    let Ok(state) = state().lock() else {
        return MMSYSERR_INVALHANDLE;
    };
    let Some(stream) = state.stream.as_ref() else {
        return MMSYSERR_INVALHANDLE;
    };
    let address = header as usize;
    if stream.queued.contains(&address) {
        return WAVERR_STILLPLAYING;
    }
    let flags = header_flags(address);
    if flags & WHDR_PREPARED == 0 {
        return WAVERR_UNPREPARED;
    }
    write_flags(address, flags & !WHDR_PREPARED);
    0
}

unsafe extern "system" fn hook_add_buffer(hwi: HWAVEIN, header: *mut WAVEHDR, _bytes: u32) -> u32 {
    if hwi.0 as usize != FAKE_HANDLE || header.is_null() {
        return MMSYSERR_INVALHANDLE;
    }
    let ticket = {
        let Ok(mut state) = state().lock() else {
            return MMSYSERR_INVALHANDLE;
        };
        let Some(stream) = state.stream.as_mut() else {
            return MMSYSERR_INVALHANDLE;
        };
        let address = header as usize;
        let flags = header_flags(address);
        if flags & WHDR_PREPARED == 0 {
            return WAVERR_UNPREPARED;
        }
        if flags & WHDR_INQUEUE != 0 || stream.queued.contains(&address) {
            return MMSYSERR_INVALPARAM;
        }
        write_flags(address, (flags | WHDR_INQUEUE) & !WHDR_DONE);
        set_recorded(address, 0);
        stream.queued.push_back(address);
        let now = Instant::now();
        if stream.running && stream.started.is_none() {
            stream.started = Some(now);
        }
        let posts = if stream.running {
            stream.pump(now)
        } else {
            stream.drain_at(now);
            Vec::new()
        };
        wake_timer();
        enqueue_locked(stream.id, stream.notify, posts, false)
    };
    finish_dispatch(ticket);
    0
}

unsafe extern "system" fn hook_start(hwi: HWAVEIN) -> u32 {
    if hwi.0 as usize != FAKE_HANDLE {
        return MMSYSERR_INVALHANDLE;
    }
    let ticket = {
        let Ok(mut state) = state().lock() else {
            return MMSYSERR_INVALHANDLE;
        };
        let Some(stream) = state.stream.as_mut() else {
            return MMSYSERR_INVALHANDLE;
        };
        let now = Instant::now();
        if !stream.running {
            stream.running = true;
            if !stream.queued.is_empty() {
                stream.started = Some(now);
            }
        }
        let posts = stream.pump(now);
        wake_timer();
        enqueue_locked(stream.id, stream.notify, posts, false)
    };
    finish_dispatch(ticket);
    0
}

unsafe extern "system" fn hook_reset(hwi: HWAVEIN) -> u32 {
    if hwi.0 as usize != FAKE_HANDLE {
        return MMSYSERR_INVALHANDLE;
    }
    let ticket = {
        let Ok(mut state) = state().lock() else {
            return MMSYSERR_INVALHANDLE;
        };
        let Some(stream) = state.stream.as_mut() else {
            return MMSYSERR_INVALHANDLE;
        };
        stream.running = false;
        stream.started = None;
        stream.clear_buffers();
        let mut posts = Vec::new();
        while let Some(header) = stream.queued.front().copied() {
            stream.wipe_front_header();
            stream.queued.pop_front();
            let flags = header_flags(header);
            write_flags(header, (flags & !WHDR_INQUEUE) | WHDR_DONE);
            posts.push((MM_WIM_DATA, FAKE_HANDLE, header));
        }
        stream.filled = 0;
        wake_timer();
        enqueue_locked(stream.id, stream.notify, posts, true)
    };
    finish_dispatch(ticket);
    0
}

unsafe extern "system" fn hook_close(hwi: HWAVEIN) -> u32 {
    if hwi.0 as usize != FAKE_HANDLE {
        return MMSYSERR_INVALHANDLE;
    }
    let ticket = {
        let Ok(mut state) = state().lock() else {
            return MMSYSERR_INVALHANDLE;
        };
        let Some(mut stream) = state.stream.take() else {
            return MMSYSERR_INVALHANDLE;
        };
        stream.clear_buffers();
        let mut posts = Vec::new();
        while let Some(header) = stream.queued.front().copied() {
            stream.wipe_front_header();
            stream.queued.pop_front();
            let flags = header_flags(header);
            write_flags(header, (flags & !WHDR_INQUEUE) | WHDR_DONE);
            posts.push((MM_WIM_DATA, FAKE_HANDLE, header));
        }
        posts.push((MM_WIM_CLOSE, FAKE_HANDLE, 0));
        wake_timer();
        enqueue_locked(stream.id, stream.notify, posts, true)
    };
    finish_dispatch(ticket);
    0
}

fn hook_table(name: &str) -> Option<usize> {
    Some(match name {
        "waveInGetNumDevs" => hook_get_num_devs as *const () as usize,
        "waveInMessage" => hook_message as *const () as usize,
        "waveInOpen" => hook_open as *const () as usize,
        "waveInPrepareHeader" => hook_prepare as *const () as usize,
        "waveInUnprepareHeader" => hook_unprepare as *const () as usize,
        "waveInAddBuffer" => hook_add_buffer as *const () as usize,
        "waveInStart" => hook_start as *const () as usize,
        "waveInReset" => hook_reset as *const () as usize,
        "waveInClose" => hook_close as *const () as usize,
        _ => return None,
    })
}

fn patch_delay_imports(base: usize) -> Result<usize> {
    let patches = collect_delay_import_patches(base)?;
    ensure!(
        patches.len() == 9,
        "mstscax did not expose the expected WINMM capture imports"
    );
    for &(slot, hook) in &patches {
        patch_slot(slot, hook)?;
    }
    Ok(patches.len())
}

fn read_u32_bounded(base: usize, size: usize, rva: usize) -> Result<u32> {
    let end = rva.checked_add(size_of::<u32>()).context("PE overflow")?;
    ensure!(end <= size, "PE read out of bounds");
    let addr = base.checked_add(rva).context("PE address overflow")?;
    // SAFETY: caller validated `rva..rva+4` lies within the mapped image.
    Ok(unsafe { ptr::read_unaligned(addr as *const u32) })
}

fn read_u64_bounded(base: usize, size: usize, rva: usize) -> Result<u64> {
    let end = rva.checked_add(size_of::<u64>()).context("PE overflow")?;
    ensure!(end <= size, "PE read out of bounds");
    let addr = base.checked_add(rva).context("PE address overflow")?;
    // SAFETY: caller validated `rva..rva+8` lies within the mapped image.
    Ok(unsafe { ptr::read_unaligned(addr as *const u64) })
}

fn collect_delay_import_patches(base: usize) -> Result<Vec<(usize, usize)>> {
    ensure!(base != 0, "missing mstscax module base");
    // SAFETY: the loaded PE image starts with a DOS header of at least 0x40
    // bytes. Validate DOS magic, PE signature, PE32+ optional header magic,
    // SizeOfImage and NumberOfRvaAndSizes before walking any table.
    let (nt_rva, dos_magic) = unsafe {
        (
            ptr::read_unaligned((base + 0x3C) as *const u32) as usize,
            ptr::read_unaligned(base as *const u16),
        )
    };
    ensure!(dos_magic == 0x5A4D, "mstscax is missing DOS MZ header");
    ensure!(nt_rva >= 0x40, "invalid mstscax PE header offset");
    let nt = base.checked_add(nt_rva).context("invalid image")?;
    let optional_rva = nt_rva.checked_add(24).context("invalid optional header")?;
    // SAFETY: validated DOS header offset; read the PE signature and PE32+
    // optional header magic before consulting SizeOfImage.
    let (image_size, num_dirs) = unsafe {
        ensure!(
            ptr::read_unaligned(nt as *const u32) == 0x0000_4550,
            "mstscax is missing PE signature"
        );
        let optional = base
            .checked_add(optional_rva)
            .context("invalid optional header")?;
        ensure!(
            ptr::read_unaligned(optional as *const u16) == 0x20B,
            "mstscax is not a PE32+ image"
        );
        let size_of_optional_addr = nt
            .checked_add(20)
            .context("invalid SizeOfOptionalHeader offset")?;
        ensure!(
            ptr::read_unaligned(size_of_optional_addr as *const u16) >= 224,
            "mstscax optional header is too small for delay import directory"
        );
        let size_of_image_addr = optional
            .checked_add(56)
            .context("invalid SizeOfImage offset")?;
        let num_dirs_addr = optional
            .checked_add(108)
            .context("invalid NumberOfRvaAndSizes offset")?;
        (
            ptr::read_unaligned(size_of_image_addr as *const u32) as usize,
            ptr::read_unaligned(num_dirs_addr as *const u32),
        )
    };
    ensure!(num_dirs > 13, "mstscax has no delay import directory entry");
    // DataDirectory starts at optional header offset 112 for PE32+; entry 13 is delay imports.
    let dir_rva = optional_rva
        .checked_add(112 + 13 * 8)
        .context("delay import directory offset overflow")?;
    let rva = read_u32_bounded(base, image_size, dir_rva)? as usize;
    let size = read_u32_bounded(
        base,
        image_size,
        dir_rva
            .checked_add(4)
            .context("delay import directory size offset overflow")?,
    )? as usize;
    ensure!(rva != 0 && size != 0, "mstscax has no delay imports");
    let dir_end = rva
        .checked_add(size)
        .context("delay import directory overflow")?;
    ensure!(
        dir_end <= image_size,
        "delay import directory out of bounds"
    );

    let descriptor_size = size_of::<IMAGE_DELAYLOAD_DESCRIPTOR>();
    let mut patches: Vec<(usize, usize)> = Vec::new();
    let mut offset = 0usize;
    while let Some(next_offset) = offset.checked_add(descriptor_size)
        && next_offset <= size
    {
        let desc_rva = rva
            .checked_add(offset)
            .context("delay import descriptor overflow")?;
        let desc_end = desc_rva
            .checked_add(descriptor_size)
            .context("delay import descriptor end overflow")?;
        ensure!(
            desc_end <= image_size,
            "delay import descriptor out of bounds"
        );
        // SAFETY: `desc_rva..desc_rva+descriptor_size` is validated within `image_size`.
        let descriptor = unsafe {
            let address = base
                .checked_add(desc_rva)
                .context("delay import address overflow")?;
            ptr::read_unaligned(address as *const IMAGE_DELAYLOAD_DESCRIPTOR)
        };
        // SAFETY: the descriptor's Attributes field is a union; reading the
        // complete u32 is always valid and bit zero selects the RVA format
        // used by Windows 10/11.
        let attributes = unsafe { descriptor.Attributes.AllAttributes };
        let dll_rva = descriptor.DllNameRVA as usize;
        if dll_rva == 0 {
            break;
        }
        ensure!(
            attributes & 1 != 0,
            "unsupported legacy delay import format"
        );
        let dll = read_cstr(base, image_size, dll_rva)?;
        if dll.eq_ignore_ascii_case("WINMM.dll") {
            let iat = descriptor.ImportAddressTableRVA as usize;
            let int = descriptor.ImportNameTableRVA as usize;
            ensure!(int != 0 && iat != 0, "missing WINMM delay import tables");
            let mut terminated = false;
            for index in 0..4096usize {
                let entry_offset = index
                    .checked_mul(size_of::<u64>())
                    .context("delay import table overflow")?;
                let int_rva = int
                    .checked_add(entry_offset)
                    .context("delay INT overflow")?;
                let iat_rva = iat
                    .checked_add(entry_offset)
                    .context("delay IAT overflow")?;
                let int_end = int_rva
                    .checked_add(size_of::<u64>())
                    .context("delay INT end overflow")?;
                let iat_end = iat_rva
                    .checked_add(size_of::<u64>())
                    .context("delay IAT end overflow")?;
                ensure!(
                    int_end <= image_size && iat_end <= image_size,
                    "delay import table out of bounds"
                );
                // PE32+ delay INT/IAT entries are explicit 64-bit slots.
                let entry = read_u64_bounded(base, image_size, int_rva)?;
                if entry == 0 {
                    terminated = true;
                    break;
                }
                ensure!(
                    entry & (1u64 << 63) == 0,
                    "unsupported ordinal WINMM capture import"
                );
                ensure!(entry <= u32::MAX as u64, "invalid WINMM delay import RVA");
                let name_rva = (entry as usize)
                    .checked_add(2)
                    .context("invalid import name RVA")?;
                let name = read_cstr(base, image_size, name_rva)?;
                if name.len() >= 6 && name[..6].eq_ignore_ascii_case("wavein") {
                    let Some(hook) = hook_table(&name) else {
                        // Never leave a capture entry on the real WINMM driver:
                        // it could open a physical microphone on the host.
                        anyhow::bail!("unsupported WINMM capture import {name}");
                    };
                    let slot = base
                        .checked_add(iat_rva)
                        .context("delay IAT address overflow")?;
                    ensure!(
                        patches.iter().all(|&(existing, _)| existing != slot),
                        "duplicate WINMM delay import slot"
                    );
                    patches.push((slot, hook));
                }
            }
            ensure!(terminated, "delay import table is unbounded");
        }
        offset = next_offset;
    }
    Ok(patches)
}

fn read_cstr(base: usize, image_size: usize, rva: usize) -> Result<String> {
    ensure!(rva < image_size, "invalid import name");
    let max_bytes = (image_size - rva).min(MAX_IMPORT_NAME + 1);
    let mut bytes = Vec::new();
    for i in 0..max_bytes {
        let addr = base
            .checked_add(rva)
            .and_then(|start| start.checked_add(i))
            .context("invalid import name")?;
        // SAFETY: `rva + i < image_size` was checked above.
        let byte = unsafe { ptr::read_unaligned(addr as *const u8) };
        if byte == 0 {
            return Ok(String::from_utf8_lossy(&bytes).into_owned());
        }
        if bytes.len() >= MAX_IMPORT_NAME {
            bail!("unexpected import name");
        }
        bytes.push(byte);
    }
    bail!("unterminated import name")
}

struct ProtectGuard {
    slot: usize,
    old: PAGE_PROTECTION_FLAGS,
    active: bool,
}

impl ProtectGuard {
    fn restore(mut self) -> Result<()> {
        self.active = false;
        let mut ignored = PAGE_PROTECTION_FLAGS(0);
        // SAFETY: restore the original page protection for this slot.
        unsafe {
            VirtualProtect(
                self.slot as *const core::ffi::c_void,
                size_of::<usize>(),
                self.old,
                &mut ignored,
            )
        }
        .context("restoring delay import protection")
    }
}

impl Drop for ProtectGuard {
    fn drop(&mut self) {
        if self.active {
            let mut ignored = PAGE_PROTECTION_FLAGS(0);
            // SAFETY: best-effort restore on unwind after VirtualProtect succeeded.
            let _ = unsafe {
                VirtualProtect(
                    self.slot as *const core::ffi::c_void,
                    size_of::<usize>(),
                    self.old,
                    &mut ignored,
                )
            };
        }
    }
}

fn patch_slot(slot: usize, hook: usize) -> Result<()> {
    let mut old = PAGE_PROTECTION_FLAGS(0);
    // SAFETY: slot is an 8-byte pointer inside the process's own mapped image.
    unsafe {
        VirtualProtect(
            slot as *const core::ffi::c_void,
            size_of::<usize>(),
            PAGE_READWRITE,
            &mut old,
        )
    }
    .context("making delay import writable")?;
    let guard = ProtectGuard {
        slot,
        old,
        active: true,
    };
    // SAFETY: we hold the global patch lock and the slot is writable.
    unsafe { ptr::write_unaligned(slot as *mut usize, hook) };
    guard.restore()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_message_serves_cached_function_instance_and_device_interface_ids() {
        let expected: Vec<u16> = DEVICE_ID.encode_utf16().chain(std::iter::once(0)).collect();
        let expected_bytes = expected.len() * 2;
        let cached = device_interface();
        assert_eq!(cached, expected.as_slice());
        assert_eq!(cached.as_ptr(), device_interface().as_ptr());

        for (handle, (size_msg, id_msg)) in [
            (
                HWAVEIN(ptr::null_mut()),
                (DRV_QUERYFUNCTIONINSTANCEIDSIZE, DRV_QUERYFUNCTIONINSTANCEID),
            ),
            (
                HWAVEIN(FAKE_HANDLE as *mut c_void),
                (DRV_QUERYFUNCTIONINSTANCEIDSIZE, DRV_QUERYFUNCTIONINSTANCEID),
            ),
            (
                HWAVEIN(WAVE_MAPPER as usize as *mut c_void),
                (DRV_QUERYDEVICEINTERFACESIZE, DRV_QUERYDEVICEINTERFACE),
            ),
        ] {
            let mut size = 0u32;
            // SAFETY: `size` is a live writable DWORD for the size query.
            let rc = unsafe { hook_message(handle, size_msg, ptr::addr_of_mut!(size) as usize, 0) };
            assert_eq!(rc, 0);
            assert_eq!(size as usize, expected_bytes);
            assert!(size.is_multiple_of(2) && (4..=65536).contains(&size));

            let mut buf = vec![0xFFFFu16; expected.len()];
            // Short buffer and null pointer must fail closed.
            // SAFETY: `buf` is live with length `expected_bytes - 1` passed.
            let short_rc = unsafe {
                hook_message(
                    handle,
                    id_msg,
                    buf.as_mut_ptr() as usize,
                    expected_bytes - 1,
                )
            };
            assert_eq!(short_rc, MMSYSERR_INVALPARAM);
            // SAFETY: null output pointers are rejected before dereference.
            let null_size_rc = unsafe { hook_message(handle, size_msg, 0, 0) };
            assert_eq!(null_size_rc, MMSYSERR_INVALPARAM);
            // SAFETY: null output pointers are rejected before dereference.
            let null_id_rc = unsafe { hook_message(handle, id_msg, 0, expected_bytes) };
            assert_eq!(null_id_rc, MMSYSERR_INVALPARAM);

            // SAFETY: `buf` provides `size` writable bytes for the ID query.
            let rc =
                unsafe { hook_message(handle, id_msg, buf.as_mut_ptr() as usize, size as usize) };
            assert_eq!(rc, 0);
            assert_eq!(buf.pop(), Some(0));
            assert!(!buf.contains(&0));
            assert_eq!(String::from_utf16(&buf).unwrap(), DEVICE_ID);
        }

        // Unknown handle and unsupported message fail cleanly.
        let mut size = 0u32;
        // SAFETY: `size` is live; handle validation rejects before writing.
        let bad_handle_rc = unsafe {
            hook_message(
                HWAVEIN(0x1234 as *mut c_void),
                DRV_QUERYFUNCTIONINSTANCEIDSIZE,
                ptr::addr_of_mut!(size) as usize,
                0,
            )
        };
        assert_eq!(bad_handle_rc, MMSYSERR_INVALHANDLE);
        // SAFETY: unsupported message does not dereference pointers.
        let bad_msg_rc = unsafe { hook_message(HWAVEIN(FAKE_HANDLE as *mut c_void), 0xDEAD, 0, 0) };
        assert_eq!(bad_msg_rc, MMSYSERR_NOTSUPPORTED);
    }

    #[test]
    fn format_accepts_only_supported_pcm() {
        assert_eq!(
            Format {
                channels: 2,
                rate: 44_100,
                block_align: 4
            }
            .rate,
            44_100
        );

        #[repr(C, packed)]
        struct Extensible {
            base: WAVEFORMATEX,
            valid_bits: u16,
            channel_mask: u32,
            subformat: [u8; 16],
        }
        let make_pcm = |rate: u32, channels: u16| WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * u32::from(channels) * 2,
            nBlockAlign: channels * 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let make_ext =
            |rate: u32, channels: u16, cb_size: u16, valid_bits: u16, subformat: [u8; 16]| {
                Extensible {
                    base: WAVEFORMATEX {
                        wFormatTag: WAVE_FORMAT_EXTENSIBLE_TAG,
                        nChannels: channels,
                        nSamplesPerSec: rate,
                        nAvgBytesPerSec: rate * u32::from(channels) * 2,
                        nBlockAlign: channels * 2,
                        wBitsPerSample: 16,
                        cbSize: cb_size,
                    },
                    valid_bits,
                    channel_mask: if channels == 1 { 0x4 } else { 0x3 },
                    subformat,
                }
            };

        for rate in [8_000, 16_000, 24_000, 44_100, 48_000] {
            let pcm = make_pcm(rate, 1);
            // SAFETY: `pcm` is a live stack-allocated `WAVEFORMATEX`.
            let parsed = unsafe { parse_wave_format(&pcm) }.unwrap();
            assert_eq!(parsed.rate, rate);
            assert_eq!(parsed.channels, 1);

            let ext = make_ext(rate, 2, 22, 16, KSDATAFORMAT_SUBTYPE_PCM);
            // SAFETY: `ext` contains a complete `WAVEFORMATEX` plus 22-byte extension;
            // cast from the full struct so provenance covers the trailing extension bytes.
            let parsed =
                unsafe { parse_wave_format((&raw const ext).cast::<WAVEFORMATEX>()) }.unwrap();
            assert_eq!(parsed.rate, rate);
            assert_eq!(parsed.channels, 2);
            assert_eq!(parsed.block_align, 4);
        }

        for bad_rate in [7_999, 48_001, 96_000] {
            let pcm = make_pcm(bad_rate, 1);
            // SAFETY: `pcm` is a live stack-allocated `WAVEFORMATEX`.
            assert!(unsafe { parse_wave_format(&pcm) }.is_none());
        }

        let short_cb = make_ext(48_000, 1, 21, 16, KSDATAFORMAT_SUBTYPE_PCM);
        // SAFETY: `short_cb` is a live `Extensible` struct.
        let parsed_short_cb =
            unsafe { parse_wave_format((&raw const short_cb).cast::<WAVEFORMATEX>()) };
        assert!(parsed_short_cb.is_none());

        let bad_bits = make_ext(48_000, 1, 22, 24, KSDATAFORMAT_SUBTYPE_PCM);
        // SAFETY: `bad_bits` is a live `Extensible` struct.
        let parsed_bad_bits =
            unsafe { parse_wave_format((&raw const bad_bits).cast::<WAVEFORMATEX>()) };
        assert!(parsed_bad_bits.is_none());

        let mut ieee_float = KSDATAFORMAT_SUBTYPE_PCM;
        ieee_float[0] = 0x03;
        let bad_sub = make_ext(48_000, 1, 22, 16, ieee_float);
        // SAFETY: `bad_sub` is a live `Extensible` struct.
        let parsed_bad_sub =
            unsafe { parse_wave_format((&raw const bad_sub).cast::<WAVEFORMATEX>()) };
        assert!(parsed_bad_sub.is_none());
    }

    #[test]
    fn clear_buffers_and_wipe_front_header_zero_pcm() {
        let mut buffer = vec![123i16; 8];
        let mut header = WAVEHDR {
            lpData: windows::core::PSTR(buffer.as_mut_ptr().cast()),
            dwBufferLength: 16,
            dwBytesRecorded: 10,
            dwFlags: WHDR_PREPARED | WHDR_INQUEUE,
            ..Default::default()
        };
        let address = &mut header as *mut WAVEHDR as usize;
        let mut stream = Stream::new(
            Notify::Null,
            Format {
                channels: 1,
                rate: INPUT_RATE,
                block_align: 2,
            },
        );
        stream.pending.extend([1i16, 2, 3, 4]);
        stream.input.extend([5i16, 6, 7, 8]);
        stream.queued.push_back(address);
        stream.filled = 10;

        stream.clear_buffers();
        assert!(stream.pending.is_empty());
        assert!(stream.input.is_empty());

        stream.wipe_front_header();
        assert_eq!(stream.filled, 0);
        // SAFETY: `header` is live and packed fields are read unaligned.
        let recorded = unsafe { ptr::read_unaligned(ptr::addr_of!(header.dwBytesRecorded)) };
        assert_eq!(recorded, 0);
        assert_eq!(&buffer[..5], &[0; 5]);
        assert_eq!(&buffer[5..], &[123; 3]);
    }

    #[test]
    fn resampler_keeps_a_steady_frame_count_and_duplicates_stereo() {
        let mut stream = Stream::new(
            Notify::Window(0),
            Format {
                channels: 2,
                rate: 44_100,
                block_align: 4,
            },
        );
        for block in 0..10 {
            let input: Vec<i16> = (0..INPUT_SAMPLES)
                .map(|i| ((block * INPUT_SAMPLES + i) % 1000) as i16)
                .collect();
            stream.push_input(&input);
        }
        // Ten 5 ms blocks are 50 ms: 2205 stereo frames at 44.1 kHz (one
        // interpolation sample remains pending for the next block).
        assert!(stream.pending.len() >= 2204 * 2 - 2);
        assert!(stream.pending.len() <= 2206 * 2);
        assert_eq!(stream.pending[0], stream.pending[1]);
    }

    #[test]
    fn pending_is_bounded_when_buffers_are_absent() {
        let mut stream = Stream::new(
            Notify::Window(0),
            Format {
                channels: 1,
                rate: 48_000,
                block_align: 2,
            },
        );
        for _ in 0..200 {
            stream.push_input(&[1; INPUT_SAMPLES]);
        }
        assert!(stream.pending.len() <= MAX_PENDING);
    }

    #[test]
    fn a_filled_header_completes_in_the_same_feed_without_waiting_for_a_tick() {
        let mut buffer = vec![0i16; INPUT_SAMPLES];
        let mut header = WAVEHDR {
            lpData: windows::core::PSTR(buffer.as_mut_ptr().cast()),
            dwBufferLength: (INPUT_SAMPLES as u32) * 2,
            dwFlags: WHDR_PREPARED | WHDR_INQUEUE,
            ..Default::default()
        };
        let address = &mut header as *mut WAVEHDR as usize;
        let mut stream = Stream::new(
            Notify::Window(0),
            Format {
                channels: 1,
                rate: 48_000,
                block_align: 2,
            },
        );
        stream.running = true;
        stream.queued.push_back(address);
        stream.started = Some(Instant::now());
        stream.push_input(&[7; INPUT_SAMPLES]);
        let now = Instant::now();
        let posts = stream.pump(now);
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].2, address);
        // SAFETY: the header is live and its packed fields are read with
        // unaligned loads, as the hook helpers do.
        let recorded = unsafe { ptr::read_unaligned(ptr::addr_of!(header.dwBytesRecorded)) };
        assert_eq!(recorded, INPUT_SAMPLES as u32 * 2);
        assert!(buffer.iter().all(|&sample| sample == 7));
        let flags = header_flags(address);
        assert_ne!(flags & WHDR_DONE, 0);
        assert_eq!(flags & WHDR_INQUEUE, 0);
        assert!(stream.queued.is_empty());
    }

    #[test]
    fn notify_handles_callback_null_and_rejects_missing_or_unknown_callbacks() {
        assert!(matches!(
            Notify::new(CALLBACK_NULL_FLAG, 0, 0),
            Some(Notify::Null)
        ));
        assert!(Notify::new(CALLBACK_WINDOW.0, 0, 0).is_none());
        assert!(Notify::new(0xFFFF_0000, 123, 0).is_none());
    }

    #[test]
    fn pending_samples_expire_after_block_expiry() {
        let mut stream = Stream::new(
            Notify::Null,
            Format {
                channels: 1,
                rate: INPUT_RATE,
                block_align: 2,
            },
        );
        let t0 = Instant::now();
        stream.push_input_at(&[3; INPUT_SAMPLES], t0);
        assert_eq!(stream.pending.len(), INPUT_SAMPLES);
        assert_eq!(stream.max_pending(), 2400);
        stream.expire_pending(t0 + BLOCK_EXPIRY);
        assert!(stream.pending.is_empty());
        assert!(stream.pending_at.is_empty());
    }

    #[test]
    fn pe32_plus_delay_import_validation_rejects_malformed_headers_and_entries() {
        let mut image = vec![0u8; 0x400];
        let write_u16 = |buf: &mut [u8], off: usize, val: u16| {
            buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
        };
        let write_u32 = |buf: &mut [u8], off: usize, val: u32| {
            buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
        };
        let write_u64 = |buf: &mut [u8], off: usize, val: u64| {
            buf[off..off + 8].copy_from_slice(&val.to_le_bytes());
        };

        // Missing MZ magic.
        write_u32(&mut image, 0x3C, 0x80);
        assert!(collect_delay_import_patches(image.as_ptr() as usize).is_err());

        // Bad PE signature.
        write_u16(&mut image, 0, 0x5A4D);
        assert!(collect_delay_import_patches(image.as_ptr() as usize).is_err());

        // PE32 (0x10B) instead of PE32+ (0x20B).
        write_u32(&mut image, 0x80, 0x0000_4550);
        write_u16(&mut image, 0x80 + 24, 0x10B);
        assert!(collect_delay_import_patches(image.as_ptr() as usize).is_err());

        // Valid PE32+ header but insufficient SizeOfOptionalHeader (< 224).
        let opt = 0x80 + 24;
        write_u16(&mut image, opt, 0x20B);
        write_u16(&mut image, 0x80 + 20, 223);
        let image_len = image.len() as u32;
        write_u32(&mut image, opt + 56, image_len);
        write_u32(&mut image, opt + 108, 16);
        assert!(collect_delay_import_patches(image.as_ptr() as usize).is_err());

        // Valid PE32+ header and SizeOfOptionalHeader, but insufficient NumberOfRvaAndSizes.
        write_u16(&mut image, 0x80 + 20, 240);
        write_u32(&mut image, opt + 108, 13);
        assert!(collect_delay_import_patches(image.as_ptr() as usize).is_err());

        // Valid directory pointing at an out-of-bounds range.
        write_u32(&mut image, opt + 108, 16);
        let dir = opt + 112 + 13 * 8;
        write_u32(&mut image, dir, 0x300);
        write_u32(&mut image, dir + 4, 0x200);
        assert!(collect_delay_import_patches(image.as_ptr() as usize).is_err());

        // Descriptor with ordinal bit 63 and entry > u32::MAX must both fail closed.
        let desc = 0x200usize;
        write_u32(&mut image, dir, desc as u32);
        write_u32(
            &mut image,
            dir + 4,
            size_of::<IMAGE_DELAYLOAD_DESCRIPTOR>() as u32,
        );
        let dll_rva = 0x280usize;
        image[dll_rva..dll_rva + 10].copy_from_slice(b"WINMM.dll\0");
        let int_rva = 0x2A0usize;
        let iat_rva = 0x2C0usize;
        write_u32(&mut image, desc, 1); // Attributes: RVA format
        write_u32(&mut image, desc + 4, dll_rva as u32);
        write_u32(&mut image, desc + 12, iat_rva as u32);
        write_u32(&mut image, desc + 16, int_rva as u32);

        write_u64(&mut image, int_rva, (1u64 << 63) | 1);
        assert!(collect_delay_import_patches(image.as_ptr() as usize).is_err());

        write_u64(&mut image, int_rva, (u32::MAX as u64) + 1);
        assert!(collect_delay_import_patches(image.as_ptr() as usize).is_err());

        // Unterminated and >256-byte read_cstr both fail closed within image bounds.
        let unterminated = [b'A'; 32];
        assert!(read_cstr(unterminated.as_ptr() as usize, unterminated.len(), 0).is_err());
        let mut too_long = vec![b'A'; MAX_IMPORT_NAME + 2];
        too_long[MAX_IMPORT_NAME + 1] = 0;
        assert!(read_cstr(too_long.as_ptr() as usize, too_long.len(), 0).is_err());
    }
}
