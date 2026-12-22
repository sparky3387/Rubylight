//! C ABI over `rubylight-protocol` for the Android PyroWave Vulkan renderer (see
//! `include/rubylight_protocol.h`).
//!
//! Built as a static library linked into the client's native code. Outside tests it is
//! `no_std`: memory comes from the C allocator and a panic aborts, so the library needs
//! nothing beyond libc.
#![cfg_attr(not(any(test, windows)), no_std)]

extern crate alloc;

use alloc::boxed::Box;
use core::ffi::c_void;
use core::slice;
use rubylight_protocol::present_clock::{PresentClock, Settings};
use rubylight_protocol::pyrowave::early::{EarlyPush, Finish};
use rubylight_protocol::pyrowave::{self, Records};

/// Receives one decoder packet; returns false to stop and fail the frame.
pub type PushPacket =
    unsafe extern "C" fn(user: *mut c_void, data: *const u8, length: usize) -> bool;

unsafe fn bytes<'a>(data: *const u8, length: usize) -> Option<&'a [u8]> {
    if length == 0 {
        Some(&[])
    } else if data.is_null() || length > isize::MAX as usize {
        None
    } else {
        // SAFETY: `data` is non-null, `length <= isize::MAX`, and the caller guarantees
        // `data` points to `length` readable bytes.
        Some(unsafe { slice::from_raw_parts(data, length) })
    }
}

fn forward(push: PushPacket, user: *mut c_void) -> impl FnMut(&[u8]) -> bool {
    move |packet| unsafe { push(user, packet.as_ptr(), packet.len()) }
}

/// Creates record reassembly state for a stream of the negotiated geometry; a zero width or
/// height means none was negotiated.
#[unsafe(no_mangle)]
pub extern "C" fn rp_pyrowave_records_new(
    width: u32,
    height: u32,
    chroma444: bool,
) -> *mut Records {
    let records = if width == 0 || height == 0 {
        Records::default()
    } else {
        Records::with_geometry(width, height, chroma444)
    };
    Box::into_raw(Box::new(records))
}

/// # Safety
/// `records` comes from `rp_pyrowave_records_new` and is not used afterwards; null is ignored.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp_pyrowave_records_free(records: *mut Records) {
    if !records.is_null() {
        // SAFETY: caller guarantees `records` was allocated by `rp_pyrowave_records_new`.
        unsafe { drop(Box::from_raw(records)) };
    }
}

/// Feeds one record-framed frame to `push`, sequence header first.
///
/// # Safety
/// `records` is live, `data` points to `length` readable bytes, and `push` is safe to call
/// with `user`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp_pyrowave_records_push_frame(
    records: *mut Records,
    data: *const u8,
    length: usize,
    push: PushPacket,
    user: *mut c_void,
) -> bool {
    if records.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `data` has `length` readable bytes when non-null.
    let Some(frame) = (unsafe { bytes(data, length) }) else {
        return false;
    };
    // SAFETY: caller guarantees `records` is live and uniquely accessible for this call.
    unsafe { (*records).push_frame(frame, forward(push, user)) }
}

/// Share of the last frame's records that were lost, 0-100.
///
/// # Safety
/// `records` is live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp_pyrowave_records_loss_percent(records: *const Records) -> f32 {
    if records.is_null() {
        return 100.0;
    }
    // SAFETY: caller guarantees `records` is live.
    unsafe { (*records).loss_percent }
}

/// Validates an ordinary (pre-record) container and feeds its packets to `push`.
///
/// # Safety
/// `data` points to `length` readable bytes, and `push` is safe to call with `user`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp_pyrowave_push_container(
    data: *const u8,
    length: usize,
    push: PushPacket,
    user: *mut c_void,
) -> bool {
    // SAFETY: caller guarantees `data` points to `length` readable bytes when non-null.
    let Some(frame) = (unsafe { bytes(data, length) }) else {
        return false;
    };
    pyrowave::push_container(frame, forward(push, user))
}

/// Creates early record push state (`pyrowave::early::EarlyPush`).
#[unsafe(no_mangle)]
pub extern "C" fn rp_pyrowave_early_new() -> *mut EarlyPush {
    Box::into_raw(Box::new(EarlyPush::default()))
}

/// # Safety
/// `early` comes from `rp_pyrowave_early_new` and is not used afterwards; null is ignored.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp_pyrowave_early_free(early: *mut EarlyPush) {
    if !early.is_null() {
        // SAFETY: caller guarantees `early` was allocated by `rp_pyrowave_early_new`.
        unsafe { drop(Box::from_raw(early)) };
    }
}

/// Packets of the frame in progress in the envelope layout (per packet its byte length, its flags
/// and its payload); `first` starts a frame, after the caller cleared its decoder. The records
/// they complete go to `push`.
///
/// # Safety
/// `early` and `records` are live, `data` points to `length` readable bytes, and `push` is safe
/// to call with `user`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp_pyrowave_early_chunks(
    early: *mut EarlyPush,
    records: *mut Records,
    data: *const u8,
    length: usize,
    first: bool,
    push: PushPacket,
    user: *mut c_void,
) {
    if early.is_null() || records.is_null() {
        return;
    }
    // SAFETY: caller guarantees `data[..length]` is valid when non-null.
    let Some(chunks) = (unsafe { bytes(data, length) }) else {
        return;
    };
    // SAFETY: caller guarantees `early` and `records` are live and uniquely accessible.
    unsafe {
        (*early).chunks(&mut *records, chunks, first, forward(push, user));
    }
}

/// `rp_pyrowave_early_finish`: no packet came early, push the frame whole.
pub const RP_PYROWAVE_EARLY_WHOLE: i32 = 0;
/// `rp_pyrowave_early_finish`: the early packets were not the frame; clear and push it whole.
pub const RP_PYROWAVE_EARLY_FALLBACK: i32 = 1;
/// `rp_pyrowave_early_finish`: the frame is complete in the decoder.
pub const RP_PYROWAVE_EARLY_DONE: i32 = 2;

/// Ends the frame whose container is `data` (`length` bytes); one of `RP_PYROWAVE_EARLY_*`. With
/// DONE the header and the records not pushed yet went to `push`.
///
/// # Safety
/// `early` and `records` are live, `data` points to `length` readable bytes, and `push` is safe
/// to call with `user`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp_pyrowave_early_finish(
    early: *mut EarlyPush,
    records: *mut Records,
    data: *const u8,
    length: usize,
    push: PushPacket,
    user: *mut c_void,
) -> i32 {
    if early.is_null() || records.is_null() {
        return RP_PYROWAVE_EARLY_WHOLE;
    }
    // SAFETY: caller guarantees `data[..length]` is valid when non-null.
    let Some(frame) = (unsafe { bytes(data, length) }) else {
        return RP_PYROWAVE_EARLY_FALLBACK;
    };
    // SAFETY: caller guarantees `early` and `records` are live and uniquely accessible.
    match unsafe { (*early).finish(&mut *records, frame, forward(push, user)) } {
        Finish::Whole => RP_PYROWAVE_EARLY_WHOLE,
        Finish::Fallback => RP_PYROWAVE_EARLY_FALLBACK,
        Finish::Done => RP_PYROWAVE_EARLY_DONE,
    }
}

/// Frames finished early and frames that fell back to the whole push, since creation.
///
/// # Safety
/// `early` is live; `done` and `fallback` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp_pyrowave_early_stats(
    early: *const EarlyPush,
    done: *mut u64,
    fallback: *mut u64,
) {
    let (done_val, fallback_val) = if early.is_null() {
        (0, 0)
    } else {
        // SAFETY: caller guarantees `early` is live.
        unsafe { ((*early).stats.done, (*early).stats.fallback) }
    };
    if !done.is_null() {
        // SAFETY: caller guarantees `done` is writable when non-null.
        unsafe { *done = done_val };
    }
    if !fallback.is_null() {
        // SAFETY: caller guarantees `fallback` is writable when non-null.
        unsafe { *fallback = fallback_val };
    }
}

/// Values of [`PresentClock`]'s settings; see `present_clock::Settings`.
#[repr(C)]
pub struct RpPresentSettings {
    pub window: u32,
    pub percentile: u8,
    pub margin_us: i64,
    pub decay_us: i64,
    pub max_hold_us: i64,
    pub min_interval_us: i64,
    /// `Settings::max_spread_us`; zero or less is `None`.
    pub max_spread_us: i64,
}

impl From<&RpPresentSettings> for Settings {
    fn from(s: &RpPresentSettings) -> Self {
        Settings {
            window: s.window as usize,
            percentile: s.percentile,
            margin_us: s.margin_us,
            decay_us: s.decay_us,
            max_hold_us: s.max_hold_us,
            max_spread_us: (s.max_spread_us > 0).then_some(s.max_spread_us),
            min_interval_us: s.min_interval_us,
        }
    }
}

impl From<&Settings> for RpPresentSettings {
    fn from(s: &Settings) -> Self {
        RpPresentSettings {
            window: u32::try_from(s.window).unwrap_or(u32::MAX),
            percentile: s.percentile,
            margin_us: s.margin_us,
            decay_us: s.decay_us,
            max_hold_us: s.max_hold_us,
            min_interval_us: s.min_interval_us,
            max_spread_us: s.max_spread_us.unwrap_or(0),
        }
    }
}

/// # Safety
/// `out` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp_present_settings_adaptive(out: *mut RpPresentSettings) {
    if out.is_null() {
        return;
    }
    // SAFETY: caller guarantees `out` is writable.
    unsafe { out.write((&Settings::adaptive(0)).into()) };
}

/// # Safety
/// `settings` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp_present_clock_new(
    settings: *const RpPresentSettings,
) -> *mut PresentClock {
    if settings.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: caller guarantees `settings` is readable.
    let settings = unsafe { &*settings };
    Box::into_raw(Box::new(PresentClock::new(settings.into())))
}

/// # Safety
/// `clock` comes from `rp_present_clock_new` and is not used afterwards; null is ignored.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp_present_clock_free(clock: *mut PresentClock) {
    if !clock.is_null() {
        // SAFETY: caller guarantees `clock` was allocated by `rp_present_clock_new`.
        unsafe { drop(Box::from_raw(clock)) };
    }
}

/// One frame's schedule; see `present_clock::Schedule`. `latency_us` is -1 without clock sync.
#[repr(C)]
pub struct RpPresentSchedule {
    pub present_us: u64,
    pub hold_us: i64,
    pub latency_us: i64,
    pub late: bool,
}

/// When to present the frame with RTP timestamp `rtp` that was ready at `ready_us` (client
/// microseconds, the clock the clock sync requests use).
///
/// # Safety
/// `clock` is live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp_present_clock_schedule(
    clock: *mut PresentClock,
    rtp: u32,
    ready_us: u64,
) -> RpPresentSchedule {
    if clock.is_null() {
        return RpPresentSchedule {
            present_us: ready_us,
            hold_us: 0,
            latency_us: -1,
            late: false,
        };
    }
    // SAFETY: caller guarantees `clock` is live.
    let s = unsafe { (*clock).schedule(rtp, ready_us) };
    RpPresentSchedule {
        present_us: s.present_us,
        hold_us: s.hold_us,
        latency_us: s.latency_us.unwrap_or(-1),
        late: s.late,
    }
}

/// Forgets the frames seen, for a new stream size or a decoder reset; clock sync stays.
///
/// # Safety
/// `clock` is live.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp_present_clock_reset(clock: *mut PresentClock) {
    if clock.is_null() {
        return;
    }
    // SAFETY: caller guarantees `clock` is live.
    unsafe { (*clock).reset() };
}

// Windows clients link the standard library (the MSVC CRT has no posix_memalign).
// The panic stash and its `FixedBuffer` are compiled under test too (the allocator
// and panic handler are not) so their contracts have regression tests.
#[cfg(any(test, not(windows)))]
mod runtime {
    #[cfg(not(windows))]
    use core::alloc::{GlobalAlloc, Layout};
    #[cfg(not(windows))]
    use core::ffi::c_void;

    #[cfg(not(windows))]
    unsafe extern "C" {
        fn malloc(size: usize) -> *mut c_void;
        fn free(pointer: *mut c_void);
        fn realloc(pointer: *mut c_void, size: usize) -> *mut c_void;
        fn posix_memalign(pointer: *mut *mut c_void, alignment: usize, size: usize) -> i32;
        #[cfg(not(test))]
        fn abort() -> !;
    }

    /// Bionic `malloc` only guarantees `alignof(max_align_t)` (`2 * size_of::<usize>()`:
    /// 8 bytes on 32-bit Android ABIs such as `armeabi-v7a` and `x86`, 16 bytes on 64-bit).
    const MALLOC_ALIGN: usize = 2 * core::mem::size_of::<usize>();

    #[cfg(not(windows))]
    struct CAllocator;

    #[cfg(not(windows))]
    unsafe impl GlobalAlloc for CAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            if layout.align() <= MALLOC_ALIGN {
                // SAFETY: `malloc` guarantees alignment up to `MALLOC_ALIGN` (`2 * usize`).
                return unsafe { malloc(layout.size()) } as *mut u8;
            }
            let mut pointer = core::ptr::null_mut();
            let alignment = layout.align().max(core::mem::size_of::<usize>());
            // SAFETY: `pointer` is a valid out-pointer and `alignment` is a power of two >= pointer size.
            if unsafe { posix_memalign(&mut pointer, alignment, layout.size()) } == 0 {
                pointer as *mut u8
            } else {
                core::ptr::null_mut()
            }
        }

        unsafe fn dealloc(&self, pointer: *mut u8, _: Layout) {
            // SAFETY: `pointer` was allocated by `CAllocator::alloc`.
            unsafe { free(pointer as *mut c_void) };
        }

        unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            if layout.align() <= MALLOC_ALIGN {
                // SAFETY: `pointer` was allocated with `malloc` and `size` is the new size.
                return unsafe { realloc(pointer as *mut c_void, size) } as *mut u8;
            }
            // SAFETY: `size` and `layout.align()` satisfy GlobalAlloc::realloc preconditions.
            unsafe {
                let moved = self.alloc(Layout::from_size_align_unchecked(size, layout.align()));
                if !moved.is_null() {
                    core::ptr::copy_nonoverlapping(pointer, moved, layout.size().min(size));
                    self.dealloc(pointer, layout);
                }
                moved
            }
        }
    }

    #[cfg(not(any(test, windows)))]
    #[global_allocator]
    static ALLOCATOR: CAllocator = CAllocator;

    use core::cell::UnsafeCell;
    #[cfg(not(any(test, windows)))]
    use core::fmt::Write as _;
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[cfg(not(any(test, windows)))]
    unsafe extern "C" {
        fn __android_log_write(priority: i32, tag: *const u8, text: *const u8) -> i32;
    }

    /// `ANDROID_LOG_FATAL`.
    #[cfg(all(target_os = "android", not(any(test, windows))))]
    const LOG_FATAL: i32 = 6;
    #[cfg(all(target_os = "android", not(any(test, windows))))]
    const PANIC_TAG: &[u8] = b"nightjar-protocol-ffi\0";
    const PANIC_CAPACITY: usize = 512;

    /// The last panic's message, stashed for [`super::rp_last_panic_message`]; every access
    /// is under `LAST_PANIC_LOCK` (best effort: a contended stash is skipped, never waited
    /// on, so a panic inside the stash cannot deadlock the handler).
    struct PanicBuffer(UnsafeCell<[u8; PANIC_CAPACITY]>);

    // SAFETY: the lock above serializes all access to the cell.
    unsafe impl Sync for PanicBuffer {}

    static LAST_PANIC: PanicBuffer = PanicBuffer(UnsafeCell::new([0; PANIC_CAPACITY]));
    static LAST_PANIC_LEN: AtomicUsize = AtomicUsize::new(0);
    static LAST_PANIC_LOCK: AtomicBool = AtomicBool::new(false);

    fn try_lock_last_panic() -> bool {
        LAST_PANIC_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    fn unlock_last_panic() {
        LAST_PANIC_LOCK.store(false, Ordering::Release);
    }

    /// Copy the stashed panic message into `out` (at most `capacity` bytes); returns the
    /// number of bytes actually copied. On lock contention (after a few bounded retries:
    /// a weak CAS can also fail spuriously, and the writer holds the lock only for one
    /// short copy) `out` is zero-filled and 0 is returned, so a caller never reads stale
    /// bytes as if they were the copied message.
    pub(crate) fn copy_last_panic(out: *mut u8, capacity: usize) -> usize {
        if out.is_null() || capacity == 0 || capacity > isize::MAX as usize {
            return 0;
        }
        let mut locked = false;
        for _ in 0..8 {
            if try_lock_last_panic() {
                locked = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !locked {
            // SAFETY: `out` is writable for `capacity` bytes (caller contract) and
            // `capacity <= isize::MAX`.
            unsafe { core::ptr::write_bytes(out, 0, capacity) };
            return 0;
        }
        // Read under the lock (the writer stores the length before releasing it), so
        // the length and the bytes copied always describe the same stash; clamp to
        // `PANIC_CAPACITY` as defense in depth.
        let copied = LAST_PANIC_LEN
            .load(Ordering::Acquire)
            .min(PANIC_CAPACITY)
            .min(capacity);
        // SAFETY: `out` is writable for `capacity` bytes (caller contract) and the
        // stash is locked, so its first `copied` bytes are stable.
        unsafe {
            let stash = &*LAST_PANIC.0.get();
            core::ptr::copy_nonoverlapping(stash.as_ptr(), out, copied);
        }
        unlock_last_panic();
        copied
    }

    /// A fixed-buffer `fmt::Write` target: truncates instead of allocating or failing, so
    /// formatting a panic message needs no heap.
    struct FixedBuffer<'a> {
        bytes: &'a mut [u8],
        len: usize,
    }

    impl core::fmt::Write for FixedBuffer<'_> {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            let room = self.bytes.len().saturating_sub(self.len);
            // Copy only whole scalars: a take that lands inside a multi-byte char is
            // backed off to its start, so the buffer always holds valid UTF-8 (it is
            // later handed to the Android log as a C string).
            let mut take = room.min(text.len());
            while take > 0 && !text.is_char_boundary(take) {
                take -= 1;
            }
            self.bytes[self.len..self.len + take].copy_from_slice(&text.as_bytes()[..take]);
            self.len += take;
            Ok(())
        }
    }

    #[cfg(not(any(test, windows)))]
    #[panic_handler]
    fn panic(info: &core::panic::PanicInfo) -> ! {
        let mut bytes = [0u8; PANIC_CAPACITY];
        let len = {
            let mut out = FixedBuffer {
                bytes: &mut bytes,
                len: 0,
            };
            let _ = write!(out, "{}", info.message());
            if let Some(location) = info.location() {
                let _ = write!(
                    out,
                    " at {}:{}:{}",
                    location.file(),
                    location.line(),
                    location.column()
                );
            }
            out.len
        };
        let mut len = len.min(PANIC_CAPACITY - 1);
        // The -1 truncation above can still land inside a scalar `FixedBuffer` kept
        // whole; back off to the last valid boundary so the logged C string is UTF-8.
        if let Err(e) = core::str::from_utf8(&bytes[..len]) {
            len = e.valid_up_to();
        }
        bytes[len] = 0;
        if try_lock_last_panic() {
            // SAFETY: the stash is locked and `bytes` outlives the copy.
            unsafe {
                let stash = &mut *LAST_PANIC.0.get();
                stash[..len].copy_from_slice(&bytes[..len]);
            }
            LAST_PANIC_LEN.store(len, Ordering::Release);
            unlock_last_panic();
        }
        #[cfg(target_os = "android")]
        {
            // SAFETY: both pointers are NUL-terminated literals/stack buffers above.
            unsafe {
                __android_log_write(LOG_FATAL, PANIC_TAG.as_ptr(), bytes.as_ptr());
            }
        }
        unsafe { abort() }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use core::fmt::Write as _;
        use std::sync::Mutex;

        static PANIC_TEST_LOCK: Mutex<()> = Mutex::new(());

        #[test]
        fn fixed_buffer_never_splits_a_utf8_scalar_at_capacity() {
            let mut storage = [0u8; 5];
            let mut buf = FixedBuffer {
                bytes: &mut storage,
                len: 0,
            };
            // "abé" is 4 bytes; the next scalar (€, 3 bytes) does not fit in the 5th
            // byte and must be dropped whole, not split.
            buf.write_str("abé€x").unwrap();
            assert_eq!(buf.len, 4);
            assert_eq!(core::str::from_utf8(&buf.bytes[..buf.len]).unwrap(), "abé");
            buf.write_str("€").unwrap();
            assert_eq!(buf.len, 4, "a scalar that does not fit is skipped whole");
            buf.write_str("z").unwrap();
            assert_eq!(buf.len, 5);
            assert_eq!(core::str::from_utf8(&buf.bytes[..buf.len]).unwrap(), "abéz");
        }

        #[test]
        fn copy_last_panic_returns_bytes_copied_and_zero_fills_on_contention() {
            let _guard = PANIC_TEST_LOCK.lock().unwrap();
            assert!(try_lock_last_panic());
            let msg = b"boom at x.rs:1:1";
            // SAFETY: the stash lock is held (asserted above) and the test owns it.
            unsafe {
                let stash = &mut *LAST_PANIC.0.get();
                stash[..msg.len()].copy_from_slice(msg);
            }
            LAST_PANIC_LEN.store(msg.len(), Ordering::Release);
            unlock_last_panic();

            let mut out = [0xFFu8; 64];
            assert_eq!(copy_last_panic(out.as_mut_ptr(), out.len()), msg.len());
            assert_eq!(&out[..msg.len()], msg);

            // Truncated by capacity: the return is what was copied, not the full length.
            let mut small = [0u8; 3];
            assert_eq!(copy_last_panic(small.as_mut_ptr(), small.len()), 3);
            assert_eq!(&small, b"boo");

            // Contended stash: 0 copied and `out` zero-filled, never stale bytes.
            assert!(try_lock_last_panic());
            let mut blocked = [0xFFu8; 8];
            assert_eq!(copy_last_panic(blocked.as_mut_ptr(), blocked.len()), 0);
            assert_eq!(blocked, [0u8; 8]);
            unlock_last_panic();

            LAST_PANIC_LEN.store(0, Ordering::Release);
            let untouched = [0xFFu8; 4];
            assert_eq!(copy_last_panic(core::ptr::null_mut(), 4), 0);
            assert_eq!(untouched, [0xFFu8; 4]);
        }

        #[test]
        fn copy_last_panic_clamps_oversized_length_and_capacity() {
            let _guard = PANIC_TEST_LOCK.lock().unwrap();
            assert!(try_lock_last_panic());
            LAST_PANIC_LEN.store(PANIC_CAPACITY + 100, Ordering::Release);
            unlock_last_panic();
            let mut out = [0u8; PANIC_CAPACITY + 16];
            assert_eq!(copy_last_panic(out.as_mut_ptr(), out.len()), PANIC_CAPACITY);
            assert_eq!(
                copy_last_panic(out.as_mut_ptr(), isize::MAX as usize + 1),
                0
            );
            LAST_PANIC_LEN.store(0, Ordering::Release);
        }

        #[test]
        fn malloc_align_matches_two_pointer_words() {
            assert_eq!(MALLOC_ALIGN, 2 * core::mem::size_of::<usize>());
            #[cfg(target_pointer_width = "32")]
            assert_eq!(MALLOC_ALIGN, 8);
            #[cfg(target_pointer_width = "64")]
            assert_eq!(MALLOC_ALIGN, 16);
        }

        #[cfg(not(windows))]
        #[test]
        fn c_allocator_honors_alignments_above_and_at_malloc_align() {
            let alloc = CAllocator;
            for align in [8usize, 16, 32] {
                let layout = Layout::from_size_align(24, align).unwrap();
                // SAFETY: `layout` has non-zero size and power-of-two alignment.
                let ptr = unsafe { alloc.alloc(layout) };
                assert!(!ptr.is_null());
                assert_eq!(ptr as usize % align, 0, "align={align}");
                // SAFETY: `ptr` was allocated by `alloc` with `layout`.
                let grown = unsafe { alloc.realloc(ptr, layout, 40) };
                assert!(!grown.is_null());
                assert_eq!(grown as usize % align, 0, "realloc align={align}");
                // SAFETY: `grown` was allocated by `alloc` with matching alignment.
                unsafe { alloc.dealloc(grown, Layout::from_size_align(40, align).unwrap()) };
            }
        }
    }
}

/// Copies the last panic's message (the text the panic handler wrote to the log) into
/// `out`, at most `capacity` bytes, and returns the number of bytes actually copied
/// (0, with `out` zero-filled, if the stash was contended). The panic still aborts;
/// this only lets a crash path that survives read what died. Android builds only, like
/// the handler it reads.
///
/// # Safety
/// `out` points to `capacity` writable bytes when not null.
#[cfg(not(any(test, windows)))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rp_last_panic_message(out: *mut u8, capacity: usize) -> usize {
    // SAFETY: the caller guarantees `out` is writable for `capacity` bytes.
    runtime::copy_last_panic(out, capacity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rubylight_protocol::present_clock::ADAPTIVE_SPREAD_US;

    #[test]
    fn present_settings_carry_the_spread_bound_across_the_c_struct() {
        let mut out = core::mem::MaybeUninit::<RpPresentSettings>::uninit();
        // SAFETY: `out` is writable and written before it is read.
        let adaptive = unsafe {
            rp_present_settings_adaptive(out.as_mut_ptr());
            out.assume_init()
        };
        assert_eq!(adaptive.max_spread_us, ADAPTIVE_SPREAD_US);
        assert_eq!(Settings::from(&adaptive), Settings::adaptive(0));
    }

    #[test]
    fn ffi_entrypoints_reject_null_pointers_and_overflowing_lengths() {
        unsafe extern "C" fn never_called(_: *mut c_void, _: *const u8, _: usize) -> bool {
            panic!("push callback must not run for invalid inputs");
        }

        let too_large = (isize::MAX as usize) + 1;
        // SAFETY: null pointers and invalid lengths are explicitly guarded at every entrypoint.
        unsafe {
            assert!(!rp_pyrowave_records_push_frame(
                core::ptr::null_mut(),
                core::ptr::null(),
                0,
                never_called,
                core::ptr::null_mut(),
            ));
            let records = rp_pyrowave_records_new(1920, 1080, false);
            assert!(!records.is_null());
            assert!(!rp_pyrowave_records_push_frame(
                records,
                core::ptr::null(),
                16,
                never_called,
                core::ptr::null_mut(),
            ));
            assert!(!rp_pyrowave_records_push_frame(
                records,
                [0u8; 4].as_ptr(),
                too_large,
                never_called,
                core::ptr::null_mut(),
            ));
            assert_eq!(rp_pyrowave_records_loss_percent(core::ptr::null()), 100.0);
            assert!(!rp_pyrowave_push_container(
                core::ptr::null(),
                8,
                never_called,
                core::ptr::null_mut(),
            ));
            assert!(!rp_pyrowave_push_container(
                [0u8; 4].as_ptr(),
                too_large,
                never_called,
                core::ptr::null_mut(),
            ));

            let early = rp_pyrowave_early_new();
            assert!(!early.is_null());
            rp_pyrowave_early_chunks(
                core::ptr::null_mut(),
                records,
                core::ptr::null(),
                4,
                true,
                never_called,
                core::ptr::null_mut(),
            );
            rp_pyrowave_early_chunks(
                early,
                records,
                core::ptr::null(),
                4,
                true,
                never_called,
                core::ptr::null_mut(),
            );
            assert_eq!(
                rp_pyrowave_early_finish(
                    core::ptr::null_mut(),
                    records,
                    core::ptr::null(),
                    0,
                    never_called,
                    core::ptr::null_mut(),
                ),
                RP_PYROWAVE_EARLY_WHOLE
            );
            assert_eq!(
                rp_pyrowave_early_finish(
                    early,
                    records,
                    core::ptr::null(),
                    4,
                    never_called,
                    core::ptr::null_mut(),
                ),
                RP_PYROWAVE_EARLY_FALLBACK
            );
            assert_eq!(
                rp_pyrowave_early_finish(
                    early,
                    records,
                    [0u8; 4].as_ptr(),
                    too_large,
                    never_called,
                    core::ptr::null_mut(),
                ),
                RP_PYROWAVE_EARLY_FALLBACK
            );
            let mut done = 99u64;
            let mut fallback = 99u64;
            rp_pyrowave_early_stats(core::ptr::null(), &mut done, &mut fallback);
            assert_eq!((done, fallback), (0, 0));
            done = 7;
            rp_pyrowave_early_stats(early, &mut done, core::ptr::null_mut());
            assert_eq!(done, 0);

            rp_pyrowave_early_free(early);
            rp_pyrowave_records_free(records);

            rp_present_settings_adaptive(core::ptr::null_mut());
            assert!(rp_present_clock_new(core::ptr::null()).is_null());
            let sched = rp_present_clock_schedule(core::ptr::null_mut(), 90_000, 12_345);
            assert_eq!(sched.present_us, 12_345);
            assert_eq!(sched.hold_us, 0);
            assert_eq!(sched.latency_us, -1);
            assert!(!sched.late);
            rp_present_clock_reset(core::ptr::null_mut());
        }
    }
}
