//! Shared-memory hardware cursor protocol between `rubylight-vdisplay` and the host.
//!
//! When the host opts in with [`crate::control::IOCTL_SET_HARDWARE_CURSOR`] (guarded by
//! [`crate::control::CAP_HARDWARE_CURSOR`]), it allocates a [`SECTION_BYTES`] shared section
//! and an event, duplicates both into WUDFHost, and hands them to the driver. The driver's
//! dedicated cursor worker calls `IddCxMonitorSetupHardwareCursor` and queries updates via
//! `IddCxMonitorQueryHardwareCursor3` (with fallback to `*2`) without stalling the swap-chain
//! frame push loop.
//!
//! **No-invisible-cursor invariant:** [`State::Active`] is written only after
//! `IddCxMonitorSetupHardwareCursor` succeeded for the active path/swap-chain. Whenever cursor
//! separation is unarmed, reset by a mode commit or swap-chain unassign, or failed to arm,
//! the driver publishes [`State::Inactive`] or [`State::Failed`] while DWM renders the OS
//! cursor directly into the swap-chain surface. The host only detaches the cursor from video
//! when [`Header::state`] is [`State::Active`].
//!
//! Synchronization is single-writer (driver) / lock-free reader (host):
//! * [`W_STATE`] is an independent atomic word so mode commits or teardown can immediately
//!   flip the cursor inactive without synchronizing against the cursor worker.
//! * Position, visibility, and HDR `SdrWhiteLevel` are guarded by an even/odd seqlock in
//!   [`W_POS_SEQ`] (odd = writing, even = stable).
//! * Cursor pixel shapes live in [`SHAPE_SLOTS`] ping-pong buffers after [`HEADER_BYTES`],
//!   each guarded by its own per-slot sequence word (`S_SEQ`) with a writing bit so the host
//!   never observes a torn shape or mismatched dimensions.

use core::sync::atomic::{AtomicU64, Ordering, fence};

/// [`W_MAGIC`]: `"RLVDCURS"`.
pub const MAGIC: u64 = u64::from_le_bytes(*b"RLVDCURS");
/// [`W_LAYOUT`]'s low half.
pub const CURSOR_VERSION: u32 = 1;

/// Maximum cursor width or height (pixels) carried in one slot. Covers Windows 11's largest
/// standard and high-DPI accessibility pointers (256x256); larger OS cursors fall back to
/// software composition automatically via `IDDCX_CURSOR_CAPS::MaxX`/`MaxY`.
pub const MAX_DIM: u32 = 256;
/// Number of ping-pong pixel slots in the section.
pub const SHAPE_SLOTS: usize = 2;
/// Byte capacity of one cursor pixel slot (`MAX_DIM * MAX_DIM * 4` = 256 KiB).
pub const SLOT_BYTES: usize = (MAX_DIM as usize) * (MAX_DIM as usize) * 4;
/// Byte offset where pixel slot 0 starts (one 4 KiB page for the atomic header).
pub const HEADER_BYTES: usize = 4096;
/// Total shared section size in bytes (`HEADER_BYTES + SHAPE_SLOTS * SLOT_BYTES`).
pub const SECTION_BYTES: usize = HEADER_BYTES + SHAPE_SLOTS * SLOT_BYTES;

/// [`W_STATE`] low 32 bits: cursor separation is inactive (DWM draws the cursor in video).
pub const STATE_INACTIVE: u32 = 0;
/// [`W_STATE`] low 32 bits: `IddCxMonitorSetupHardwareCursor` is active (DWM omits the cursor).
pub const STATE_ACTIVE: u32 = 1;
/// [`W_STATE`] low 32 bits: setup or query failed; high 32 bits carry the raw `NTSTATUS`.
pub const STATE_FAILED: u32 = 2;

/// [`W_FLAGS`] bit 0: OS reports the hardware cursor visible on this monitor.
pub const FLAG_VISIBLE: u32 = 1 << 0;
/// [`W_FLAGS`] bit 1: `X`, `Y`, and `PositionId` from `QueryHardwareCursor2/3` are valid.
pub const FLAG_POSITION_VALID: u32 = 1 << 1;

/// Wire [`ShapeType`] value: no shape published yet.
pub const SHAPE_NONE: u32 = 0;
/// Wire [`ShapeType`] value: 32bpp BGRA alpha cursor (`IDDCX_CURSOR_SHAPE_TYPE_ALPHA`).
pub const SHAPE_ALPHA: u32 = 1;
/// Wire [`ShapeType`] value: 32bpp masked-color XOR cursor (`IDDCX_CURSOR_SHAPE_TYPE_MASKED_COLOR`).
pub const SHAPE_MASKED_COLOR: u32 = 2;
/// Wire [`ShapeType`] value: 1bpp monochrome AND/XOR cursor (height = 2x cursor height).
pub const SHAPE_MONOCHROME: u32 = 3;

/// Per-slot `S_SEQ` high bit set while the driver writes metadata and pixel bytes.
const SLOT_WRITING_BIT: u64 = 1 << 63;
/// Maximum committed sequence before wrap (keeps bit 63 clear).
const SEQ_MASK: u64 = !SLOT_WRITING_BIT;

// Header words (`u64` atomics at the start of the shared section).
pub const W_MAGIC: usize = 0;
/// `version | (slot_bytes as u64) << 32`.
pub const W_LAYOUT: usize = 1;
/// Attachment generation from [`crate::control::SetHardwareCursorRequest::generation`].
pub const W_GENERATION: usize = 2;
/// `state | (detail as u64) << 32` (`STATE_*`). Independent atomic word.
pub const W_STATE: usize = 3;
/// Even/odd seqlock bumped by the driver on every visibility/position/HDR-white/shape publish.
pub const W_POS_SEQ: usize = 4;
/// `flags | (sdr_white_level as u64) << 32` (`FLAG_*`; `sdr_white_level` in nits, 0 if unknown).
pub const W_FLAGS: usize = 5;
/// `(x as u32 as u64) | ((y as u32 as u64) << 32)` (signed top-left cursor position).
pub const W_POSITION: usize = 6;
/// `position_id | (query_version as u64) << 32` (`query_version`: `2` or `3`, `0` before query).
pub const W_POSITION_ID: usize = 7;
/// Latest committed shape sequence (`0` before the first shape). Slot index is `(seq as usize) & 1`.
pub const W_SHAPE_SEQ: usize = 8;

/// First per-slot metadata record; each slot occupies [`SLOT_WORDS`] `u64` words.
pub const W_SLOTS: usize = 16;
pub const SLOT_WORDS: usize = 8;
const S_SEQ: usize = 0;
const S_SHAPE_ID_AND_TYPE: usize = 1;
const S_SIZE: usize = 2;
const S_PITCH_AND_BYTES: usize = 3;
const S_HOTSPOT: usize = 4;

/// Total `u64` words in the atomic header.
pub const HEADER_WORDS: usize = W_SLOTS + SHAPE_SLOTS * SLOT_WORDS;
const _: () = assert!(HEADER_WORDS * 8 <= HEADER_BYTES);
const _: () = assert!(SHAPE_SLOTS == 2);

/// Byte offset of ping-pong pixel buffer `slot` (`0` or `1`) within the shared section.
#[must_use]
pub const fn slot_pixel_offset(slot: usize) -> usize {
    HEADER_BYTES + slot * SLOT_BYTES
}

/// Number of `AtomicU64` words backing one ping-pong pixel slot.
pub const SLOT_DATA_WORDS: usize = SLOT_BYTES / 8;

/// Copy `src` pixel bytes into an 8-byte-aligned ping-pong slot buffer using relaxed atomic
/// stores so concurrent seqlock readers never race on non-atomic memory and the compiler
/// cannot reorder pixel writes across [`Header::begin_shape_write`]'s `Release` fence.
pub fn write_slot_atomic(words: &[AtomicU64], src: &[u8]) {
    let (chunks, rem) = src.as_chunks::<8>();
    for (i, chunk) in chunks.iter().enumerate() {
        words[i].store(u64::from_le_bytes(*chunk), Ordering::Relaxed);
    }
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        words[chunks.len()].store(u64::from_le_bytes(tail), Ordering::Relaxed);
    }
}

/// Copy `dst.len()` pixel bytes out of an 8-byte-aligned ping-pong slot buffer using relaxed
/// atomic loads so concurrent seqlock writers never cause non-atomic data-race UB.
pub fn read_slot_atomic(words: &[AtomicU64], dst: &mut [u8]) {
    let (chunks, rem) = dst.as_chunks_mut::<8>();
    for (i, chunk) in chunks.iter_mut().enumerate() {
        *chunk = words[i].load(Ordering::Relaxed).to_le_bytes();
    }
    if !rem.is_empty() {
        let tail = words[chunks.len()].load(Ordering::Relaxed).to_le_bytes();
        rem.copy_from_slice(&tail[..rem.len()]);
    }
}

/// Slot index (`0` or `1`) for a committed shape sequence `seq`.
#[must_use]
pub const fn slot_for_seq(seq: u64) -> usize {
    (seq as usize) & 1
}

/// Hardware cursor operational state reported by the driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not armed, or OS reverted the path to software cursor (DWM draws cursor in video).
    Inactive,
    /// `IddCxMonitorSetupHardwareCursor` succeeded on the active path (DWM omits cursor).
    Active,
    /// Setup or query failed with the attached raw `NTSTATUS` (DWM draws cursor in video).
    Failed(u32),
}

impl State {
    #[must_use]
    pub const fn encode(self) -> u64 {
        match self {
            Self::Inactive => STATE_INACTIVE as u64,
            Self::Active => STATE_ACTIVE as u64,
            Self::Failed(detail) => (STATE_FAILED as u64) | ((detail as u64) << 32),
        }
    }

    #[must_use]
    pub const fn decode(word: u64) -> Self {
        let code = word as u32;
        let detail = (word >> 32) as u32;
        match code {
            STATE_ACTIVE => Self::Active,
            STATE_FAILED => Self::Failed(detail),
            // Any unknown value is treated conservatively as Inactive so the host never
            // hides the OS cursor without positive confirmation.
            _ => Self::Inactive,
        }
    }
}

/// Format of the raw cursor pixel payload stored in a ping-pong slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapeType {
    Alpha,
    MaskedColor,
    Monochrome,
}

impl ShapeType {
    #[must_use]
    pub const fn wire(self) -> u32 {
        match self {
            Self::Alpha => SHAPE_ALPHA,
            Self::MaskedColor => SHAPE_MASKED_COLOR,
            Self::Monochrome => SHAPE_MONOCHROME,
        }
    }

    #[must_use]
    pub const fn from_wire(raw: u32) -> Option<Self> {
        match raw {
            SHAPE_ALPHA => Some(Self::Alpha),
            SHAPE_MASKED_COLOR => Some(Self::MaskedColor),
            SHAPE_MONOCHROME => Some(Self::Monochrome),
            _ => None,
        }
    }
}

/// Consistent position/visibility/HDR-white snapshot read from the header seqlock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PositionSnapshot {
    /// Committed even seqlock sequence.
    pub pos_seq: u64,
    /// Latest committed shape sequence (`0` if no shape has been published yet).
    pub shape_seq: u64,
    pub visible: bool,
    pub position_valid: bool,
    pub x: i32,
    pub y: i32,
    pub position_id: u32,
    /// `3` when read via `IddCxMonitorQueryHardwareCursor3`, `2` via `*2`, `0` before query.
    pub query_version: u32,
    /// HDR cursor white level in nits from `QueryHardwareCursor3` (`0` when unspecified/SDR).
    pub sdr_white_level: u32,
}

/// Metadata describing one committed cursor shape in a ping-pong pixel slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShapeMeta {
    pub seq: u64,
    pub shape_id: u32,
    pub shape_type: ShapeType,
    pub width: u32,
    /// Buffer height in rows (`2 * visible_height` for [`ShapeType::Monochrome`]).
    pub height: u32,
    pub pitch: u32,
    pub data_bytes: u32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
}

impl ShapeMeta {
    /// Validate that dimensions, row pitch, and byte length fit within `max_slot_bytes`.
    #[must_use]
    pub const fn valid(&self, max_slot_bytes: usize) -> bool {
        if self.seq == 0 || (self.seq & SLOT_WRITING_BIT) != 0 {
            return false;
        }
        if self.width == 0 || self.height == 0 || self.width > MAX_DIM {
            return false;
        }
        let row_bytes = match self.shape_type {
            ShapeType::Monochrome => {
                if self.height > MAX_DIM * 2 || !self.height.is_multiple_of(2) {
                    return false;
                }
                self.width.div_ceil(8)
            }
            ShapeType::Alpha | ShapeType::MaskedColor => {
                if self.height > MAX_DIM {
                    return false;
                }
                self.width.saturating_mul(4)
            }
        };
        if self.pitch < row_bytes {
            return false;
        }
        let needed = (self.pitch as u64).saturating_mul(self.height as u64);
        let data = self.data_bytes as u64;
        needed > 0 && needed <= data && data <= max_slot_bytes as u64
    }
}

/// Safe atomic view over the shared cursor header (`HEADER_WORDS` `AtomicU64` entries).
#[derive(Clone, Copy)]
pub struct Header<'a>(&'a [AtomicU64]);

impl<'a> Header<'a> {
    #[must_use]
    pub fn new(words: &'a [AtomicU64]) -> Option<Self> {
        (words.len() >= HEADER_WORDS).then_some(Self(words))
    }

    fn slot_base(slot: usize) -> usize {
        debug_assert!(slot < SHAPE_SLOTS);
        W_SLOTS + slot * SLOT_WORDS
    }

    /// Initialize a freshly allocated shared section on the host side before handing its
    /// handle to the driver.
    pub fn init_host(&self, generation: u32) {
        for word in &self.0[..HEADER_WORDS] {
            word.store(0, Ordering::Relaxed);
        }
        self.0[W_MAGIC].store(MAGIC, Ordering::Relaxed);
        self.0[W_LAYOUT].store(
            (CURSOR_VERSION as u64) | ((SLOT_BYTES as u64) << 32),
            Ordering::Relaxed,
        );
        self.0[W_GENERATION].store(generation as u64, Ordering::Relaxed);
        self.0[W_STATE].store(State::Inactive.encode(), Ordering::Release);
    }

    /// Verify magic, version, slot capacity, and attachment generation.
    #[must_use]
    pub fn valid(&self, expected_generation: u32) -> bool {
        if self.0[W_MAGIC].load(Ordering::Acquire) != MAGIC {
            return false;
        }
        let layout = self.0[W_LAYOUT].load(Ordering::Acquire);
        let version = layout as u32;
        let slot_bytes = (layout >> 32) as usize;
        if version != CURSOR_VERSION || slot_bytes != SLOT_BYTES {
            return false;
        }
        self.0[W_GENERATION].load(Ordering::Acquire) == expected_generation as u64
    }

    /// Current hardware cursor state reported by the driver.
    #[must_use]
    pub fn state(&self) -> State {
        State::decode(self.0[W_STATE].load(Ordering::Acquire))
    }

    /// Update the independent state word (safe from any driver callback or worker thread).
    pub fn set_state(&self, state: State) {
        self.0[W_STATE].store(state.encode(), Ordering::Release);
    }

    /// Raw seqlock counter for fast change polling.
    #[must_use]
    pub fn pos_seq(&self) -> u64 {
        self.0[W_POS_SEQ].load(Ordering::Acquire)
    }

    /// Latest committed shape sequence (`0` before the first shape).
    #[must_use]
    pub fn shape_seq(&self) -> u64 {
        self.0[W_SHAPE_SEQ].load(Ordering::Acquire)
    }

    /// Next monotonic shape sequence (`>= 1`, never setting the writing bit).
    #[must_use]
    pub fn next_shape_seq(&self) -> u64 {
        let next = self.0[W_SHAPE_SEQ].load(Ordering::Relaxed).wrapping_add(1) & SEQ_MASK;
        if next == 0 { 1 } else { next }
    }

    /// Mark ping-pong slot `slot_for_seq(next_seq)` as currently being written by the driver.
    /// Call before copying pixel bytes into that slot's region.
    #[must_use]
    pub fn begin_shape_write(&self, next_seq: u64) -> usize {
        debug_assert!(next_seq != 0 && (next_seq & SLOT_WRITING_BIT) == 0);
        let slot = slot_for_seq(next_seq);
        let base = Self::slot_base(slot);
        self.0[base + S_SEQ].store(next_seq | SLOT_WRITING_BIT, Ordering::Release);
        fence(Ordering::Release);
        slot
    }

    /// Publish shape metadata and commit `meta.seq` after pixel bytes have been copied into
    /// `slot`.
    pub fn commit_shape_write(&self, slot: usize, meta: ShapeMeta) {
        debug_assert_eq!(slot, slot_for_seq(meta.seq));
        debug_assert!(meta.valid(SLOT_BYTES));
        let base = Self::slot_base(slot);
        self.0[base + S_SHAPE_ID_AND_TYPE].store(
            (meta.shape_id as u64) | ((meta.shape_type.wire() as u64) << 32),
            Ordering::Relaxed,
        );
        self.0[base + S_SIZE].store(
            (meta.width as u64) | ((meta.height as u64) << 32),
            Ordering::Relaxed,
        );
        self.0[base + S_PITCH_AND_BYTES].store(
            (meta.pitch as u64) | ((meta.data_bytes as u64) << 32),
            Ordering::Relaxed,
        );
        self.0[base + S_HOTSPOT].store(
            (meta.hotspot_x as u32 as u64) | ((meta.hotspot_y as u32 as u64) << 32),
            Ordering::Relaxed,
        );
        self.0[base + S_SEQ].store(meta.seq, Ordering::Release);
        self.0[W_SHAPE_SEQ].store(meta.seq, Ordering::Release);
    }

    /// Publish visibility, position, position id, query version, and HDR white level under
    /// the [`W_POS_SEQ`] seqlock (single writer). Returns the new committed even sequence.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_position(
        &self,
        visible: bool,
        position_valid: bool,
        x: i32,
        y: i32,
        position_id: u32,
        query_version: u32,
        sdr_white_level: u32,
    ) -> u64 {
        let prev = self.0[W_POS_SEQ].load(Ordering::Relaxed);
        let base = prev & !1u64;
        let writing = base.wrapping_add(1);
        let committed = base.wrapping_add(2);
        self.0[W_POS_SEQ].store(writing, Ordering::Release);
        fence(Ordering::Release);

        let mut flags = 0u32;
        if visible {
            flags |= FLAG_VISIBLE;
        }
        if position_valid {
            flags |= FLAG_POSITION_VALID;
        }
        self.0[W_FLAGS].store(
            (flags as u64) | ((sdr_white_level as u64) << 32),
            Ordering::Relaxed,
        );
        self.0[W_POSITION].store(
            (x as u32 as u64) | ((y as u32 as u64) << 32),
            Ordering::Relaxed,
        );
        self.0[W_POSITION_ID].store(
            (position_id as u64) | ((query_version as u64) << 32),
            Ordering::Relaxed,
        );
        self.0[W_POS_SEQ].store(committed, Ordering::Release);
        committed
    }

    /// Read a consistent [`PositionSnapshot`] without blocking. Returns `None` only if the
    /// driver stayed mid-publish for every bounded retry.
    #[must_use]
    pub fn read_position(&self) -> Option<PositionSnapshot> {
        for _ in 0..8 {
            let s1 = self.0[W_POS_SEQ].load(Ordering::Acquire);
            if s1 & 1 != 0 {
                core::hint::spin_loop();
                continue;
            }
            let flags_word = self.0[W_FLAGS].load(Ordering::Relaxed);
            let pos_word = self.0[W_POSITION].load(Ordering::Relaxed);
            let pos_id_word = self.0[W_POSITION_ID].load(Ordering::Relaxed);
            let shape_seq = self.0[W_SHAPE_SEQ].load(Ordering::Acquire);
            fence(Ordering::Acquire);
            let s2 = self.0[W_POS_SEQ].load(Ordering::Acquire);
            if s1 == s2 {
                let flags = flags_word as u32;
                return Some(PositionSnapshot {
                    pos_seq: s1,
                    shape_seq,
                    visible: flags & FLAG_VISIBLE != 0,
                    position_valid: flags & FLAG_POSITION_VALID != 0,
                    x: (pos_word as u32) as i32,
                    y: ((pos_word >> 32) as u32) as i32,
                    position_id: pos_id_word as u32,
                    query_version: (pos_id_word >> 32) as u32,
                    sdr_white_level: (flags_word >> 32) as u32,
                });
            }
            core::hint::spin_loop();
        }
        None
    }

    /// Begin a tear-free read of committed shape `seq`. On `Some((slot, meta))`, the caller
    /// copies `meta.data_bytes` starting at `slot_pixel_offset(slot)` and then verifies
    /// [`Self::finish_shape_read`].
    #[must_use]
    pub fn begin_shape_read(&self, seq: u64) -> Option<(usize, ShapeMeta)> {
        if seq == 0 || (seq & SLOT_WRITING_BIT) != 0 {
            return None;
        }
        let slot = slot_for_seq(seq);
        let base = Self::slot_base(slot);
        let observed = self.0[base + S_SEQ].load(Ordering::Acquire);
        if observed != seq {
            return None;
        }
        let id_type = self.0[base + S_SHAPE_ID_AND_TYPE].load(Ordering::Relaxed);
        let size = self.0[base + S_SIZE].load(Ordering::Relaxed);
        let pitch_bytes = self.0[base + S_PITCH_AND_BYTES].load(Ordering::Relaxed);
        let hotspot = self.0[base + S_HOTSPOT].load(Ordering::Relaxed);
        let shape_type = ShapeType::from_wire((id_type >> 32) as u32)?;
        let meta = ShapeMeta {
            seq,
            shape_id: id_type as u32,
            shape_type,
            width: size as u32,
            height: (size >> 32) as u32,
            pitch: pitch_bytes as u32,
            data_bytes: (pitch_bytes >> 32) as u32,
            hotspot_x: (hotspot as u32) as i32,
            hotspot_y: ((hotspot >> 32) as u32) as i32,
        };
        if !meta.valid(SLOT_BYTES) {
            return None;
        }
        // Confirm the metadata words were not torn before copying pixels.
        if !self.finish_shape_read(slot, seq) {
            return None;
        }
        Some((slot, meta))
    }

    /// Confirm that `slot` was not overwritten while the host read its metadata or pixel
    /// payload.
    #[must_use]
    pub fn finish_shape_read(&self, slot: usize, seq: u64) -> bool {
        if slot >= SHAPE_SLOTS || seq == 0 || (seq & SLOT_WRITING_BIT) != 0 {
            return false;
        }
        fence(Ordering::Acquire);
        let base = Self::slot_base(slot);
        self.0[base + S_SEQ].load(Ordering::Acquire) == seq
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn words() -> alloc::vec::Vec<AtomicU64> {
        (0..HEADER_WORDS).map(|_| AtomicU64::new(0)).collect()
    }

    #[test]
    fn host_init_and_state_transitions_round_trip() {
        let storage = words();
        let header = Header::new(&storage).unwrap();
        header.init_host(7);
        assert!(header.valid(7));
        assert!(!header.valid(8));
        assert_eq!(header.state(), State::Inactive);
        assert_eq!(header.pos_seq(), 0);
        assert_eq!(header.shape_seq(), 0);

        header.set_state(State::Active);
        assert_eq!(header.state(), State::Active);

        header.set_state(State::Failed(0xC000_00BB));
        assert_eq!(header.state(), State::Failed(0xC000_00BB));

        // Unknown state values fail closed to Inactive so the host never hides the cursor.
        storage[W_STATE].store(99, Ordering::Release);
        assert_eq!(header.state(), State::Inactive);
    }

    #[test]
    fn position_publish_carries_negative_coords_and_hdr_white_level() {
        let storage = words();
        let header = Header::new(&storage).unwrap();
        header.init_host(1);

        let seq1 = header.publish_position(true, true, -12, -4, 42, 3, 240);
        assert_eq!(seq1, 2);
        let snap = header.read_position().unwrap();
        assert_eq!(
            snap,
            PositionSnapshot {
                pos_seq: 2,
                shape_seq: 0,
                visible: true,
                position_valid: true,
                x: -12,
                y: -4,
                position_id: 42,
                query_version: 3,
                sdr_white_level: 240,
            }
        );

        let seq2 = header.publish_position(false, false, 0, 0, 42, 2, 0);
        assert_eq!(seq2, 4);
        let snap2 = header.read_position().unwrap();
        assert!(!snap2.visible);
        assert!(!snap2.position_valid);
        assert_eq!(snap2.query_version, 2);
        assert_eq!(snap2.sdr_white_level, 0);
    }

    #[test]
    fn shape_ping_pong_detects_in_progress_and_overwritten_slots() {
        let storage = words();
        let header = Header::new(&storage).unwrap();
        header.init_host(3);

        let seq1 = header.next_shape_seq();
        assert_eq!(seq1, 1);
        let slot1 = header.begin_shape_write(seq1);
        assert_eq!(slot1, 1);
        // Host sees None while the driver is mid-write.
        assert!(header.begin_shape_read(seq1).is_none());

        let meta1 = ShapeMeta {
            seq: seq1,
            shape_id: 10,
            shape_type: ShapeType::Alpha,
            width: 32,
            height: 32,
            pitch: 128,
            data_bytes: 32 * 128,
            hotspot_x: 1,
            hotspot_y: 2,
        };
        header.commit_shape_write(slot1, meta1);
        assert_eq!(header.shape_seq(), 1);
        let (read_slot, read_meta) = header.begin_shape_read(seq1).unwrap();
        assert_eq!(read_slot, slot1);
        assert_eq!(read_meta, meta1);
        assert!(header.finish_shape_read(read_slot, seq1));

        // Second shape goes to the other ping-pong slot; slot1 remains intact for a reader.
        let seq2 = header.next_shape_seq();
        assert_eq!(seq2, 2);
        let slot2 = header.begin_shape_write(seq2);
        assert_eq!(slot2, 0);
        assert!(header.finish_shape_read(read_slot, seq1));
        header.commit_shape_write(
            slot2,
            ShapeMeta {
                seq: seq2,
                shape_id: 11,
                shape_type: ShapeType::MaskedColor,
                ..meta1
            },
        );
        assert!(header.finish_shape_read(read_slot, seq1));

        // Third shape reuses slot1, invalidating a stalled reader of seq1.
        let seq3 = header.next_shape_seq();
        assert_eq!(seq3, 3);
        let slot3 = header.begin_shape_write(seq3);
        assert_eq!(slot3, 1);
        assert!(!header.finish_shape_read(read_slot, seq1));
    }

    #[test]
    fn shape_meta_validation_rejects_oversized_or_corrupt_geometry() {
        let good_alpha = ShapeMeta {
            seq: 1,
            shape_id: 1,
            shape_type: ShapeType::Alpha,
            width: 64,
            height: 64,
            pitch: 256,
            data_bytes: 64 * 256,
            hotspot_x: 0,
            hotspot_y: 0,
        };
        assert!(good_alpha.valid(SLOT_BYTES));
        assert!(
            ShapeMeta {
                shape_type: ShapeType::Monochrome,
                width: 32,
                height: 64,
                pitch: 4,
                data_bytes: 256,
                ..good_alpha
            }
            .valid(SLOT_BYTES)
        );
        for bad in [
            ShapeMeta {
                seq: 0,
                ..good_alpha
            },
            ShapeMeta {
                width: 0,
                ..good_alpha
            },
            ShapeMeta {
                width: MAX_DIM + 1,
                ..good_alpha
            },
            ShapeMeta {
                height: MAX_DIM + 1,
                ..good_alpha
            },
            ShapeMeta {
                pitch: 252,
                ..good_alpha
            },
            ShapeMeta {
                data_bytes: 64 * 256 - 1,
                ..good_alpha
            },
            ShapeMeta {
                data_bytes: (SLOT_BYTES + 4) as u32,
                ..good_alpha
            },
            ShapeMeta {
                shape_type: ShapeType::Monochrome,
                width: 32,
                height: 33,
                pitch: 4,
                data_bytes: 132,
                ..good_alpha
            },
        ] {
            assert!(!bad.valid(SLOT_BYTES), "{bad:?}");
        }
        // Section geometry stays page-aligned and bounded.
        assert_eq!(slot_pixel_offset(0), HEADER_BYTES);
        assert_eq!(slot_pixel_offset(1), HEADER_BYTES + SLOT_BYTES);
        assert_eq!(slot_pixel_offset(1) + SLOT_BYTES, SECTION_BYTES);
        let _ = vec![0u8; 1];
    }

    #[test]
    fn atomic_slot_copy_round_trips_aligned_and_unaligned_lengths() {
        let storage: alloc::vec::Vec<AtomicU64> = (0..16).map(|_| AtomicU64::new(0)).collect();
        for len in [0usize, 1, 3, 7, 8, 9, 15, 16, 29, 64] {
            let src: alloc::vec::Vec<u8> = (0..len)
                .map(|i| (i.wrapping_mul(37) ^ 0xA5) as u8)
                .collect();
            write_slot_atomic(&storage, &src);
            let mut dst = alloc::vec![0x5Au8; len];
            read_slot_atomic(&storage, &mut dst);
            assert_eq!(dst, src, "mismatch for len={len}");
        }
    }
}
