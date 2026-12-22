//! Nightjar 8.0 Workstation Mode media adapters: per-surface video presentation,
//! bounded 5 ms PCM audio playback & microphone capture, revision-checked
//! clipboard bridging, and HID/pointer input translation.
//!
//! Every adapter keeps strict local bounds (8-block / 50 ms playback expiry,
//! immediate frame & audio/clipboard wipe on detach, focus loss, release-input,
//! handoff, or revocation) and never falls back to GameStream media pipelines.

#![deny(clippy::undocumented_unsafe_blocks)]

pub mod audio;
pub mod clipboard;
pub mod input;
pub mod video;

/// Always-usable local keyboard shortcut that releases workstation input capture
/// before any key reaches the remote host.
pub const WORK_RELEASE_INPUT_SHORTCUT: &str = "Ctrl+Alt+Shift+R";

/// Overwrites `len` bytes starting at `ptr` with zero using word-aligned `u64` volatile stores
/// (with byte head/tail for unaligned boundaries) followed by a `SeqCst` compiler fence so the
/// compiler cannot elide wiping sensitive media, PCM, or clipboard buffers.
///
/// # Safety
/// `ptr` must be valid for exclusive writes across `0..len` bytes.
unsafe fn volatile_zero_raw(mut ptr: *mut u8, mut len: usize) {
    if len == 0 {
        return;
    }
    let align_offset = ptr.align_offset(std::mem::align_of::<u64>());
    let head = align_offset.min(len);
    for idx in 0..head {
        // SAFETY: `idx < head <= len`, so `ptr.add(idx)` lies within the caller's writable range.
        unsafe { std::ptr::write_volatile(ptr.add(idx), 0u8) };
    }
    // SAFETY: `head <= len`, staying within or at the end of the caller's allocation.
    ptr = unsafe { ptr.add(head) };
    len -= head;

    let words = len / std::mem::size_of::<u64>();
    let word_ptr = ptr.cast::<u64>();
    for idx in 0..words {
        // SAFETY: `words > 0` implies `head == align_offset`, so `word_ptr` is `u64`-aligned,
        // and `(idx + 1) * 8 <= len` stays strictly inside the caller's writable byte range.
        unsafe { std::ptr::write_volatile(word_ptr.add(idx), 0u64) };
    }
    let done = words * std::mem::size_of::<u64>();
    // SAFETY: `done <= len`, staying within or at the end of the caller's allocation.
    ptr = unsafe { ptr.add(done) };
    len -= done;

    for idx in 0..len {
        // SAFETY: `idx < len`, staying inside the remaining tail of the caller's writable range.
        unsafe { std::ptr::write_volatile(ptr.add(idx), 0u8) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Overwrites every byte in `buf` with zero using volatile stores and a compiler fence
/// so the compiler cannot elide wiping sensitive media, PCM, or clipboard buffers.
pub fn volatile_zero_bytes(buf: &mut [u8]) {
    if !buf.is_empty() {
        // SAFETY: `buf` is uniquely borrowed and valid for `buf.len()` writable bytes.
        unsafe { volatile_zero_raw(buf.as_mut_ptr(), buf.len()) };
    } else {
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// Overwrites the entire allocated capacity (`0..capacity`) of `vec` with zero bytes using
/// volatile stores and clears `vec`, ensuring zero residual sensitive bytes remain in spare capacity.
pub fn volatile_zero_bytes_vec_full(vec: &mut Vec<u8>) {
    let cap = vec.capacity();
    if cap > 0 {
        // SAFETY: `vec.as_mut_ptr()` points to `vec`'s exclusively owned allocation of `cap` bytes.
        unsafe { volatile_zero_raw(vec.as_mut_ptr(), cap) };
    }
    vec.clear();
}

/// Overwrites every `i16` PCM sample in `buf` with zero using volatile stores and a compiler fence.
pub fn volatile_zero_i16(buf: &mut [i16]) {
    if !buf.is_empty() {
        // SAFETY: `buf` is uniquely borrowed and valid for `std::mem::size_of_val(buf)` writable
        // bytes; all-zero bytes are a valid `0i16` representation.
        unsafe { volatile_zero_raw(buf.as_mut_ptr().cast::<u8>(), std::mem::size_of_val(buf)) };
    } else {
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// Overwrites the spare capacity (`len..capacity`) of `vec` with zero using volatile stores
/// so `Vec::drain` / `Vec::truncate` never leaves residual PCM samples past `len()`.
pub fn volatile_zero_i16_spare_capacity(vec: &mut Vec<i16>) {
    let len = vec.len();
    let cap = vec.capacity();
    if cap > len {
        let spare_bytes = (cap - len) * std::mem::size_of::<i16>();
        // SAFETY: `vec.as_mut_ptr().add(len)` begins `vec`'s exclusively owned spare allocation of
        // `cap - len` `i16` slots (`spare_bytes` bytes); writing zero bytes is sound for `i16`.
        unsafe { volatile_zero_raw(vec.as_mut_ptr().add(len).cast::<u8>(), spare_bytes) };
    }
}

/// Overwrites the entire allocated capacity (`0..capacity`) of `vec` with zero `i16` samples
/// using volatile stores and clears `vec`, leaving zero residual PCM anywhere in the allocation.
pub fn volatile_zero_i16_vec_full(vec: &mut Vec<i16>) {
    let cap = vec.capacity();
    if cap > 0 {
        let total_bytes = cap * std::mem::size_of::<i16>();
        // SAFETY: `vec.as_mut_ptr()` points to `vec`'s exclusively owned allocation of `cap`
        // `i16` slots (`total_bytes` bytes); writing zero bytes before `clear()` is sound for `i16`.
        unsafe { volatile_zero_raw(vec.as_mut_ptr().cast::<u8>(), total_bytes) };
    }
    vec.clear();
}

/// Overwrites a UTF-8 `String`'s entire backing allocation with volatile zero bytes and clears it.
pub fn volatile_zero_string(s: &mut String) {
    // SAFETY: `s` is cleared to length 0 by `volatile_zero_bytes_vec_full`, which is valid UTF-8.
    let vec = unsafe { s.as_mut_vec() };
    volatile_zero_bytes_vec_full(vec);
}
