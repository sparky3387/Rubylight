//! The H.264 software floor on Apple TV, where it never opens. openh264-sys2 0.9.10's build script
//! knows no `tvos` target, so the crate is not built for it; the decode-only FFmpeg that
//! `ios-deps.sh` builds has its own H.264 decoder, which is the rung below VideoToolbox there.

use std::convert::Infallible;
use std::ffi::c_int;
use std::sync::Arc;

use super::decoder::Received;
use super::frame::FramePool;

pub(crate) struct SwH264(Infallible);

impl SwH264 {
    pub(super) fn with_pool(_threads: c_int, _frames: Arc<FramePool>) -> Result<Self, String> {
        Err("openh264 is not built for tvOS".into())
    }

    pub(crate) fn asynchronous(&self) -> bool {
        match self.0 {}
    }

    pub(crate) fn send(&mut self, _data: &[u8], _pts: i64) -> i32 {
        match self.0 {}
    }

    pub(crate) fn receive(&mut self) -> Received {
        match self.0 {}
    }

    pub(crate) fn finish(&mut self) {
        match self.0 {}
    }

    pub(crate) fn flush(&mut self) {
        match self.0 {}
    }
}
