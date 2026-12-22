//! Reassembles frames that host encoders deliver as slices (`video_slice_delivery`) into
//! whole access units, dropping a partial frame and reporting a discontinuity whenever a
//! slice arrives out of order.

use super::VideoFrame;

/// How an encoder output unit relates to its frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnitKind {
    Whole,
    Slice { index: u32 },
    Last { index: u32 },
}

struct Partial {
    next: u32,
    idr: bool,
    pts_us: u64,
    data: Vec<u8>,
}

#[derive(Default)]
pub struct Reassembler {
    partial: Option<Partial>,
    discontinuity: bool,
}

impl Reassembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one unit; returns the frame once its last slice arrived.
    pub fn push(
        &mut self,
        kind: UnitKind,
        idr: bool,
        pts_us: u64,
        bytes: Vec<u8>,
    ) -> Option<VideoFrame> {
        self.push_internal(kind, idr, pts_us, bytes, None)
    }

    /// Adds one unit and returns discarded or consumed slice buffers in `recycled`.
    pub fn push_recycling(
        &mut self,
        kind: UnitKind,
        idr: bool,
        pts_us: u64,
        bytes: Vec<u8>,
        recycled: &mut Vec<Vec<u8>>,
    ) -> Option<VideoFrame> {
        self.push_internal(kind, idr, pts_us, bytes, Some(recycled))
    }

    fn push_internal(
        &mut self,
        kind: UnitKind,
        idr: bool,
        pts_us: u64,
        bytes: Vec<u8>,
        mut recycled: Option<&mut Vec<Vec<u8>>>,
    ) -> Option<VideoFrame> {
        let (index, last) = match kind {
            UnitKind::Whole => {
                self.drop_partial_internal(recycled);
                return Some(VideoFrame::new(pts_us, idr, bytes));
            }
            UnitKind::Slice { index } => (index, false),
            UnitKind::Last { index } => (index, true),
        };
        if index == 0 {
            self.drop_partial_internal(recycled.as_deref_mut());
            if last {
                return Some(VideoFrame::new(pts_us, idr, bytes));
            }
            self.partial = Some(Partial {
                next: 1,
                idr,
                pts_us,
                data: bytes,
            });
            return None;
        }
        let Some(partial) = self.partial.as_mut() else {
            // A slice from the middle of a frame whose start was lost.
            if let Some(out) = recycled {
                out.push(bytes);
            }
            self.discontinuity = true;
            return None;
        };
        if partial.next != index || partial.pts_us != pts_us {
            self.drop_partial_internal(recycled.as_deref_mut());
            if let Some(out) = recycled {
                out.push(bytes);
            }
            return None;
        }
        partial.data.extend_from_slice(&bytes);
        if let Some(out) = recycled {
            out.push(bytes);
        }
        partial.idr |= idr;
        partial.next = index.saturating_add(1);
        if !last {
            return None;
        }
        self.partial
            .take()
            .map(|done| VideoFrame::new(done.pts_us, done.idr, done.data))
    }

    /// Whether a frame was lost since the last call; clears the flag.
    pub fn take_discontinuity(&mut self) -> bool {
        std::mem::take(&mut self.discontinuity)
    }

    /// Forgets a partial frame without reporting it (the stream restarted).
    pub fn reset(&mut self) {
        self.partial = None;
        self.discontinuity = false;
    }

    /// Forgets a partial frame and appends its buffer to `recycled`.
    pub fn reset_recycling(&mut self, recycled: &mut Vec<Vec<u8>>) {
        if let Some(stale) = self.partial.take() {
            recycled.push(stale.data);
        }
        self.discontinuity = false;
    }

    fn drop_partial_internal(&mut self, recycled: Option<&mut Vec<Vec<u8>>>) {
        if let Some(stale) = self.partial.take() {
            if let Some(out) = recycled {
                out.push(stale.data);
            }
            self.discontinuity = true;
        }
    }
}
