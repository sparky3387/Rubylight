//! macOS `CADisplayLink` latch timing for phase lock (#116).

use crate::mac_display::DisplayLatch;

/// Helpers converting `CADisplayLink` latch samples into session phase timings.
pub struct PromotionPacer;

impl PromotionPacer {
    /// Converts a `CADisplayLink` latch sample into `(latch_us, period_ns)` on the session clock
    /// (`now_us`) for `stream::phase::Phase` (#116).
    pub fn phase_timing(
        latch: DisplayLatch,
        now_media_secs: f64,
        now_session_us: u64,
    ) -> Option<(i64, i64)> {
        latch.to_phase_timing(now_media_secs, now_session_us)
    }
}

/// Native Apple FFI wrappers backed by `src/stream/macos_metal_present.m`.
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "tvos"))]
pub mod native {
    use std::ffi::c_void;

    use crate::mac_display::DisplayLatch;

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    struct NjDisplayLatch {
        timestamp_secs: f64,
        target_timestamp_secs: f64,
        duration_secs: f64,
        valid: bool,
    }

    unsafe extern "C" {
        fn nj_display_link_new(cocoa_window: *mut c_void) -> *mut c_void;
        fn nj_display_link_latest(link: *mut c_void, out: *mut NjDisplayLatch) -> bool;
        fn nj_display_link_media_time() -> f64;
        fn nj_display_link_free(link: *mut c_void);
    }

    /// `CADisplayLink` latch reader for macOS 14+ phase lock (#116).
    pub struct DisplayLinkLatch {
        raw: *mut c_void,
    }

    impl DisplayLinkLatch {
        /// Starts a `CADisplayLink` attached to `cocoa_window` (returns `None` on macOS 13).
        ///
        /// # Safety
        /// `cocoa_window` must be a live `NSWindow` on the main thread.
        pub unsafe fn new(cocoa_window: *mut c_void) -> Option<Self> {
            if cocoa_window.is_null() {
                return None;
            }
            // SAFETY: caller guarantees `cocoa_window` is a live `NSWindow` on the main thread.
            let raw = unsafe { nj_display_link_new(cocoa_window) };
            (!raw.is_null()).then_some(Self { raw })
        }

        /// Returns the latest display latch timing and current `CACurrentMediaTime()` in seconds.
        pub fn latest(&self) -> Option<(DisplayLatch, f64)> {
            let mut out = NjDisplayLatch::default();
            // SAFETY: `self.raw` is a live `NJDisplayLink` and `out` is a valid out-pointer.
            let ok = unsafe { nj_display_link_latest(self.raw, &mut out) };
            if !ok || !out.valid {
                return None;
            }
            let latch = DisplayLatch {
                timestamp_secs: out.timestamp_secs,
                target_timestamp_secs: out.target_timestamp_secs,
                duration_secs: out.duration_secs,
            };
            // SAFETY: plain `CACurrentMediaTime()` query.
            let now_media = unsafe { nj_display_link_media_time() };
            latch.valid().then_some((latch, now_media))
        }
    }

    impl Drop for DisplayLinkLatch {
        fn drop(&mut self) {
            if !self.raw.is_null() {
                // SAFETY: `self.raw` was created by `nj_display_link_new`.
                unsafe { nj_display_link_free(self.raw) };
                self.raw = std::ptr::null_mut();
            }
        }
    }
}
