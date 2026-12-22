//! Host side of `rubylight-vdisplay`'s opt-in hardware cursor separation
//! (`rubylight_vdisplay_proto::cursor`).
//!
//! Creates a pagefile-backed shared section (`cursor::SECTION_BYTES`), duplicates it and the
//! capture session's wake event into WUDFHost, and registers it with
//! `IOCTL_SET_HARDWARE_CURSOR` only when the driver reports `CAP_HARDWARE_CURSOR` and the
//! stream wants separated cursor state (`client_cursor` or `frame_warp`).
//!
//! **No-invisible-cursor invariant:** [`CursorChannel::sync`] reports `active = true` ONLY
//! when the shared header's atomic state is [`cursor::State::Active`] both before and after
//! reading the cursor snapshot. Any `Inactive`, `Failed`, or malformed state fails closed
//! (`active = false`, `cursor = None`) so the host keeps the OS cursor visible in video.

use super::{Delivery, Remote, VddControl};
use crate::capture::{Device, Pixel};
use crate::cursor::{self as host_cursor, RawShapeKind};
use anyhow::{Context, Result};
use rubylight_vdisplay_proto::control::{CAP_HARDWARE_CURSOR, SetHardwareCursorRequest};
use rubylight_vdisplay_proto::cursor::{self, Header, ShapeMeta, ShapeType, State as DriverState};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    PAGE_READWRITE, UnmapViewOfFile,
};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::core::PCWSTR;

/// Monotonic non-zero attachment generations shared across sessions in this process so a
/// closing capture's `IOCTL_CLEAR_HARDWARE_CURSOR` never disarms a newer capture.
static NEXT_GENERATION: AtomicU32 = AtomicU32::new(1);

pub(crate) fn next_generation() -> u32 {
    loop {
        let current = NEXT_GENERATION.load(Ordering::Relaxed);
        let next = if current == u32::MAX { 1 } else { current + 1 };
        if NEXT_GENERATION
            .compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return current;
        }
    }
}

/// Whether the installed `rubylight-vdisplay` driver advertises hardware cursor separation
/// (`CAP_HARDWARE_CURSOR`). When supported, `idd_push::Session::new` arms separation
/// unconditionally (matching Desktop Duplication `ddx`), and streams that show the cursor in
/// video composite `image.cursor` directly on the encoder GPU (`#222`, `nightjar#262`).
pub(super) const fn driver_supports_hardware_cursor(caps: u32) -> bool {
    caps & CAP_HARDWARE_CURSOR != 0
}

/// Drops per-cursor HDR white level (`sdr_white_nits`) when the captured desktop surface
/// is SDR (`Pixel::Bgra8`). An SDR surface has no HDR desktop white level to match, and if
/// RTX HDR later upgrades that surface to FP16 scRGB, a stale 80-nit default from
/// `QueryHardwareCursor3` would otherwise override RTX HDR's `sdrWhiteScale` and render a
/// dim cursor.
pub(super) fn sanitize_cursor_for_surface(
    cursor: Option<host_cursor::Cursor>,
    pixel: crate::capture::Pixel,
) -> Option<host_cursor::Cursor> {
    let mut cursor = cursor?;
    if cursor.all_transparent {
        return None;
    }
    if pixel == crate::capture::Pixel::Bgra8 {
        cursor.sdr_white_nits = None;
    }
    Some(cursor)
}

/// Whether `idd-push` may cache a desktop snapshot for cursor-only static-desktop updates.
/// Non-separated frames already have DWM's software cursor baked into the texture and must
/// never be cached (or re-published after hardware cursor activates).
pub(super) const fn should_cache_last_desktop(
    cursor_attached: bool,
    separated_cursor: bool,
) -> bool {
    cursor_attached && separated_cursor
}

/// Shared memory mapping for the cursor header and two ping-pong shape buffers.
pub(crate) struct CursorSection {
    pub(crate) handle: OwnedHandle,
    base: *mut std::ffi::c_void,
}

// SAFETY: the header is accessed through atomics and the pixel slots are synchronized by the
// per-slot `S_SEQ` sequence lock; the mapping is unmapped once in Drop and the handle is owned.
unsafe impl Send for CursorSection {}
// SAFETY: as above.
unsafe impl Sync for CursorSection {}

impl CursorSection {
    pub(super) fn new() -> Result<Self> {
        Self::create(None)
    }

    pub(crate) fn create(sa: Option<&SECURITY_ATTRIBUTES>) -> Result<Self> {
        // SAFETY: unnamed pagefile-backed mapping of `cursor::SECTION_BYTES`, owned by
        // `OwnedHandle` and unmapped once in Drop.
        unsafe {
            let handle = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                sa.map(|s| s as *const SECURITY_ATTRIBUTES),
                PAGE_READWRITE,
                0,
                cursor::SECTION_BYTES as u32,
                PCWSTR::null(),
            )
            .context("CreateFileMappingW(VDD hardware cursor)")?;
            let handle = OwnedHandle::from_raw_handle(handle.0);
            let view = MapViewOfFile(
                HANDLE(handle.as_raw_handle()),
                FILE_MAP_ALL_ACCESS,
                0,
                0,
                cursor::SECTION_BYTES,
            );
            anyhow::ensure!(!view.Value.is_null(), "map the hardware cursor section");
            Ok(Self {
                handle,
                base: view.Value,
            })
        }
    }

    pub(crate) fn header(&self) -> Header<'_> {
        // SAFETY: page-aligned mapping of `SECTION_BYTES >= HEADER_BYTES` containing
        // `HEADER_WORDS` aligned `AtomicU64` words.
        let words = unsafe {
            std::slice::from_raw_parts(self.base.cast::<AtomicU64>(), cursor::HEADER_WORDS)
        };
        Header::new(words).expect("cursor section holds a full header")
    }

    /// Atomic 64-bit word view over ping-pong pixel slot `slot` (`0` or `1`).
    fn slot_words(&self, slot: usize) -> &[AtomicU64] {
        assert!(slot < cursor::SHAPE_SLOTS);
        let offset = cursor::slot_pixel_offset(slot);
        // SAFETY: `self.base` maps page-aligned `cursor::SECTION_BYTES` read-write, `offset`
        // (`HEADER_BYTES + slot * SLOT_BYTES`) is page-aligned (8-byte aligned), and
        // `offset + cursor::SLOT_BYTES <= cursor::SECTION_BYTES`. Using `AtomicU64` accesses
        // matches the driver's `write_slot_atomic` and prevents non-atomic data-race UB when
        // the driver concurrently overwrites a slot.
        unsafe {
            #[allow(clippy::cast_ptr_alignment)]
            let ptr = self
                .base
                .cast::<u8>()
                .add(offset)
                .cast::<AtomicU64>()
                .cast_const();
            std::slice::from_raw_parts(ptr, cursor::SLOT_DATA_WORDS)
        }
    }

    /// Copy shape `seq`'s pixel payload into `dst`, returning its metadata only if the slot
    /// stayed committed at `seq` across the entire read.
    pub(super) fn read_shape_into(&self, seq: u64, dst: &mut Vec<u8>) -> Option<ShapeMeta> {
        let header = self.header();
        let (slot, meta) = header.begin_shape_read(seq)?;
        let len = meta.data_bytes as usize;
        if len > cursor::SLOT_BYTES {
            return None;
        }
        dst.resize(len, 0);
        cursor::read_slot_atomic(self.slot_words(slot), dst);
        if !header.finish_shape_read(slot, seq) {
            return None;
        }
        Some(meta)
    }

    /// Copy the newest committed shape (`header.shape_seq()`) into `dst`, retrying across
    /// concurrent rapid updates by re-reading `header.shape_seq()` on each attempt. When
    /// `already_seen == 0` (the session's initial shape load), yields briefly after spin
    /// retries so a concurrent driver memcpy into the 256 KiB slot finishes cleanly rather
    /// than publishing an active separated frame with no cursor shape (`#222`).
    pub(crate) fn read_latest_shape_into(
        &self,
        already_seen: u64,
        dst: &mut Vec<u8>,
    ) -> Option<(u64, ShapeMeta)> {
        let header = self.header();
        let attempts = if already_seen == 0 { 16 } else { 4 };
        for attempt in 0..attempts {
            let seq = header.shape_seq();
            if seq == 0 || seq == already_seen {
                return None;
            }
            if let Some(meta) = self.read_shape_into(seq, dst) {
                return Some((seq, meta));
            }
            if attempt < 4 {
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
        None
    }
}

impl Drop for CursorSection {
    fn drop(&mut self) {
        // SAFETY: this value's single view; `self.handle` closes afterward as a struct field.
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.base });
        }
    }
}

/// Snapshot produced by synchronizing with the driver's shared cursor section.
pub(super) struct CursorSync {
    /// True only when the driver confirmed `State::Active` across the read.
    pub(super) active: bool,
    /// True when state, visibility, position, HDR white level, or shape changed since last sync.
    pub(super) changed: bool,
    /// Current GPU cursor texture + metadata when `active` and visible.
    pub(super) cursor: Option<host_cursor::Cursor>,
}

pub(crate) fn map_shape_kind(kind: ShapeType) -> RawShapeKind {
    match kind {
        ShapeType::Alpha => RawShapeKind::Alpha,
        ShapeType::MaskedColor => RawShapeKind::MaskedColor,
        ShapeType::Monochrome => RawShapeKind::Monochrome,
    }
}

fn sdr_white_nits(level: u32) -> Option<f32> {
    (level > 0).then(|| (level as f32).clamp(80.0, 1000.0))
}

/// Active opt-in hardware cursor channel for one `idd_push::Session`.
pub(super) struct CursorChannel {
    section: CursorSection,
    pub(super) generation: u32,
    last_state: DriverState,
    last_pos_seq: u64,
    last_shape_seq: u64,
    warned_failed: bool,
    scratch: Vec<u8>,
    state: host_cursor::State,
}

impl CursorChannel {
    /// Allocate the shared section, duplicate handles into WUDFHost, and register hardware
    /// cursor separation with the driver. On failure, any duplicated remote handles are closed
    /// and the caller continues with DWM's composited cursor.
    pub(super) fn attach(
        control: &dyn VddControl,
        remote: &Remote,
        session_id: u64,
        wake_event: HANDLE,
    ) -> Result<Self> {
        let generation = next_generation();
        let section = CursorSection::new()?;
        section.header().init_host(generation);

        let mut delivery = Delivery {
            remote,
            values: Vec::new(),
            adopted: false,
        };
        let request = SetHardwareCursorRequest {
            session_id,
            generation,
            max_width: cursor::MAX_DIM,
            max_height: cursor::MAX_DIM,
            section_bytes: cursor::SECTION_BYTES as u32,
            section: delivery.send(HANDLE(section.handle.as_raw_handle()))?,
            event: delivery.send(wake_event)?,
        };
        request
            .validate()
            .map_err(|e| anyhow::anyhow!("hardware cursor request: {e}"))?;
        control
            .set_hardware_cursor(&request)
            .context("the Rubylight display driver refused hardware cursor separation")?;
        delivery.adopted = true;

        Ok(Self {
            section,
            generation,
            last_state: DriverState::Inactive,
            last_pos_seq: 0,
            last_shape_seq: 0,
            warned_failed: false,
            scratch: Vec::new(),
            state: host_cursor::State::default(),
        })
    }

    /// Wait briefly (bounded by `timeout`) for the driver's `rlvd-cursor` worker to finish its
    /// initial `sync_arm` pass and signal `signal` before `Session::deliver()` seeds Frame 1.
    pub(super) fn wait_initial_arm(&self, signal: &crate::timing::Signal, timeout: Duration) {
        if self.section.header().state() != DriverState::Inactive {
            return;
        }
        let ms = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        // SAFETY: `signal.raw()` is a live manual-reset event owned by `Session` for this wait.
        let _ = unsafe { WaitForSingleObject(signal.raw(), ms) };
    }

    /// Cheap lock-free check for [`super::Session::pending_frame`].
    pub(super) fn pending(&self) -> bool {
        let header = self.section.header();
        let state = header.state();
        if state != self.last_state {
            return true;
        }
        state == DriverState::Active
            && (header.pos_seq() != self.last_pos_seq || header.shape_seq() != self.last_shape_seq)
    }

    /// Whether a visible cursor is currently tracked in local state.
    pub(super) fn shown(&self) -> bool {
        self.last_state == DriverState::Active && self.state.shown()
    }

    pub(super) fn carry(&self) -> host_cursor::Carried {
        self.state.carry()
    }

    pub(super) fn resume(&mut self, gpu: &Device, carried: host_cursor::Carried) -> Result<()> {
        self.state.resume(gpu, carried)
    }

    /// Synchronize local GPU cursor state with the driver's shared memory.
    pub(super) fn sync(&mut self, gpu: &Device, pixel: Option<Pixel>) -> Result<CursorSync> {
        let header = self.section.header();
        let before = header.state();
        if !header.valid(self.generation) || before != DriverState::Active {
            if let DriverState::Failed(status) = before
                && !std::mem::replace(&mut self.warned_failed, true)
            {
                tracing::warn!(
                    status = format_args!("{status:#010x}"),
                    "Rubylight virtual display hardware cursor failed; keeping the OS cursor in video"
                );
            }
            let changed = self.last_state != before;
            self.last_state = before;
            self.state.set_hidden();
            return Ok(CursorSync {
                active: false,
                changed,
                cursor: None,
            });
        }
        self.warned_failed = false;

        let Some(pos) = header.read_position() else {
            // Writer stayed mid-update across bounded retries; keep previous snapshot safely
            // only if the driver is still Active.
            let still_active = header.state() == DriverState::Active;
            if !still_active {
                self.last_state = header.state();
                self.state.set_hidden();
            }
            return Ok(CursorSync {
                active: still_active,
                changed: !still_active,
                cursor: still_active.then(|| self.state.snapshot()).flatten(),
            });
        };

        let shape = if pos.shape_seq != 0 && pos.shape_seq != self.last_shape_seq {
            self.section
                .read_latest_shape_into(self.last_shape_seq, &mut self.scratch)
        } else {
            None
        };
        // A position publication can repeat the visible pointer unchanged (#291). Always
        // consume its sequence, but do not publish the same desktop again for a new id.
        let pointer_changed = self.state.update_raw(
            gpu,
            pos.visible,
            pos.position_valid.then_some([pos.x, pos.y]),
            shape.map(|(_, meta)| {
                (
                    map_shape_kind(meta.shape_type),
                    meta.width,
                    meta.height,
                    meta.pitch,
                    [meta.hotspot_x, meta.hotspot_y],
                    self.scratch.as_slice(),
                )
            }),
            // The SDR compositor ignores this metadata. Compare the same effective
            // white level we pass on to the renderer, even across a mode change.
            if pixel == Some(Pixel::Bgra8) {
                None
            } else {
                sdr_white_nits(pos.sdr_white_level)
            },
        )?;
        // A concurrent shape write may have prevented a consistent read. Leave its
        // sequence behind in that case, so the next sync retries.
        if let Some((loaded_seq, _)) = shape {
            self.last_shape_seq = loaded_seq;
        }

        // Re-check Active after reading position/shape so a concurrent mode commit or
        // unassign never lets a stale cursor hide DWM's software cursor.
        let after = header.state();
        if after != DriverState::Active {
            self.last_state = after;
            self.state.set_hidden();
            return Ok(CursorSync {
                active: false,
                changed: true,
                cursor: None,
            });
        }

        let changed = self.last_state != DriverState::Active || pointer_changed;
        self.last_state = DriverState::Active;
        self.last_pos_seq = pos.pos_seq;
        Ok(CursorSync {
            active: true,
            changed,
            cursor: self.state.snapshot(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_cursor_opt_in_requires_driver_capability() {
        assert!(driver_supports_hardware_cursor(CAP_HARDWARE_CURSOR));
        assert!(!driver_supports_hardware_cursor(0));
    }

    #[test]
    fn idd_push_session_new_arms_hardware_cursor_before_deliver_and_never_disarms_midstream() {
        // `#222` / `nightjar#262` / `nightjar#278` / `#216`: `Session::new` must always attach
        // `CursorChannel` before `session.deliver()` whenever the driver supports hardware
        // cursor separation (matching Desktop Duplication `ddx`), and `set_hardware_cursor`
        // must never dynamically disarm mid-stream (`clear_cursor()` belongs only in `Drop`).
        let src = include_str!("../idd_push.rs");
        let new_fn = &src[src.find("pub(super) fn new(").expect("Session::new")
            ..src
                .find("pub(super) fn frame_signal(")
                .expect("Session::frame_signal")];
        let attach_pos = new_fn
            .find("CursorChannel::attach")
            .expect("Session::new must attach CursorChannel");
        let deliver_pos = new_fn
            .find("session.deliver()?")
            .expect("Session::new must call session.deliver()");
        assert!(
            attach_pos < deliver_pos,
            "CursorChannel::attach must run before session.deliver()"
        );
        assert!(
            !new_fn.contains("clear_hardware_cursor"),
            "Session::new must not disarm hardware cursor on startup"
        );

        let set_fn = &src[src
            .find("pub(super) fn set_hardware_cursor(")
            .expect("Session::set_hardware_cursor")
            ..src.find("impl Drop for Session").expect("Drop for Session")];
        assert!(
            !set_fn.contains("clear_cursor"),
            "set_hardware_cursor must never disarm mid-stream"
        );
    }

    fn test_channel() -> Result<CursorChannel> {
        let section = CursorSection::new()?;
        let header = section.header();
        header.init_host(23);
        Ok(CursorChannel {
            section,
            generation: 23,
            last_state: DriverState::Inactive,
            last_pos_seq: 0,
            last_shape_seq: 0,
            warned_failed: false,
            scratch: Vec::new(),
            state: host_cursor::State::default(),
        })
    }

    #[test]
    fn wait_initial_arm_returns_immediately_when_active_or_signaled() -> Result<()> {
        let channel = test_channel()?;
        let signal = crate::timing::Signal::new()?;
        signal.set()?;
        let started = std::time::Instant::now();
        channel.wait_initial_arm(&signal, Duration::from_secs(2));
        assert!(started.elapsed() < Duration::from_millis(500));

        signal.reset()?;
        channel.section.header().set_state(DriverState::Active);
        let started = std::time::Instant::now();
        channel.wait_initial_arm(&signal, Duration::from_secs(2));
        assert!(started.elapsed() < Duration::from_millis(500));
        Ok(())
    }

    #[test]
    fn sanitize_cursor_drops_sdr_white_nits_on_sdr_surface_only() -> Result<()> {
        let gpu = Device::warp_for_test()?;
        let make = |nits: Option<f32>| host_cursor::Cursor::test_rgba(&gpu, [0, 0], nits);
        let sdr =
            sanitize_cursor_for_surface(Some(make(Some(80.0))?), crate::capture::Pixel::Bgra8)
                .expect("cursor kept");
        assert_eq!(sdr.sdr_white_nits, None);

        let hdr_fp16 =
            sanitize_cursor_for_surface(Some(make(Some(240.0))?), crate::capture::Pixel::RgbaF16)
                .expect("cursor kept");
        assert_eq!(hdr_fp16.sdr_white_nits, Some(240.0));

        let hdr_pq =
            sanitize_cursor_for_surface(Some(make(Some(200.0))?), crate::capture::Pixel::Rgba10Pq)
                .expect("cursor kept");
        assert_eq!(hdr_pq.sdr_white_nits, Some(200.0));

        assert!(sanitize_cursor_for_surface(None, crate::capture::Pixel::RgbaF16).is_none());
        Ok(())
    }

    #[test]
    fn cursor_section_reads_committed_ping_pong_shapes_and_hdr_white_level() -> Result<()> {
        let section = CursorSection::new()?;
        let header = section.header();
        header.init_host(11);
        assert!(header.valid(11));
        assert_eq!(header.state(), DriverState::Inactive);

        // Simulate driver publishing an alpha 2x1 cursor in slot 1.
        let seq = header.next_shape_seq();
        let slot = header.begin_shape_write(seq);
        let pixels: [u8; 8] = [10, 20, 30, 255, 40, 50, 60, 128];
        cursor::write_slot_atomic(section.slot_words(slot), &pixels);
        let meta = ShapeMeta {
            seq,
            shape_id: 7,
            shape_type: ShapeType::Alpha,
            width: 2,
            height: 1,
            pitch: 8,
            data_bytes: 8,
            hotspot_x: 1,
            hotspot_y: 0,
        };
        header.commit_shape_write(slot, meta);
        header.publish_position(true, true, 120, 240, 5, 3, 240);
        header.set_state(DriverState::Active);

        let mut buf = Vec::new();
        let got_meta = section
            .read_shape_into(seq, &mut buf)
            .expect("committed shape reads cleanly");
        assert_eq!(got_meta, meta);
        assert_eq!(buf, pixels);
        assert_eq!(sdr_white_nits(240), Some(240.0));
        assert_eq!(sdr_white_nits(0), None);
        assert_eq!(sdr_white_nits(50), Some(80.0));
        assert_eq!(sdr_white_nits(2000), Some(1000.0));
        Ok(())
    }

    #[test]
    fn cursor_generations_are_monotonic_and_nonzero() {
        let a = next_generation();
        let b = next_generation();
        assert_ne!(a, 0);
        assert_ne!(b, 0);
        assert_ne!(a, b);
    }

    #[test]
    fn last_desktop_is_only_cached_when_cursor_is_attached_and_separated() {
        assert!(!should_cache_last_desktop(false, false));
        assert!(!should_cache_last_desktop(false, true));
        assert!(!should_cache_last_desktop(true, false));
        assert!(should_cache_last_desktop(true, true));
    }

    fn publish_shape(
        section: &CursorSection,
        pixel: u8,
        shape_id: u32,
    ) -> (u64, ShapeMeta, [u8; 4]) {
        let header = section.header();
        let seq = header.next_shape_seq();
        let slot = header.begin_shape_write(seq);
        let pixels = [pixel, pixel.wrapping_add(1), pixel.wrapping_add(2), 255];
        cursor::write_slot_atomic(section.slot_words(slot), &pixels);
        let meta = ShapeMeta {
            seq,
            shape_id,
            shape_type: ShapeType::Alpha,
            width: 1,
            height: 1,
            pitch: 4,
            data_bytes: 4,
            hotspot_x: 0,
            hotspot_y: 0,
        };
        header.commit_shape_write(slot, meta);
        (seq, meta, pixels)
    }

    #[test]
    fn cursor_publications_only_refresh_the_desktop_when_the_pointer_changes() -> Result<()> {
        let gpu = Device::warp_for_test()?;
        let mut channel = test_channel()?;
        channel.section.header().set_state(DriverState::Active);
        publish_shape(&channel.section, 10, 1);
        let update = |channel: &mut CursorChannel, visible, x, id, nits| -> Result<bool> {
            channel
                .section
                .header()
                .publish_position(visible, true, x, 20, id, 3, nits);
            assert!(channel.pending());
            let sync = channel.sync(&gpu, Some(Pixel::RgbaF16))?;
            assert!(sync.active);
            assert_eq!(sync.cursor.is_some(), visible);
            assert!(!channel.pending());
            Ok(sync.changed)
        };
        assert!(update(&mut channel, true, 10, 1, 200)?);
        // New position ids and seqlock writes can repeat exactly the same cursor.
        assert!(!update(&mut channel, true, 10, 2, 200)?);
        publish_shape(&channel.section, 10, 2);
        assert!(!update(&mut channel, true, 10, 3, 200)?);
        assert!(update(&mut channel, true, 11, 4, 200)?);
        assert!(update(&mut channel, true, 11, 5, 240)?);
        publish_shape(&channel.section, 30, 3);
        assert!(update(&mut channel, true, 11, 6, 240)?);
        assert!(update(&mut channel, false, 11, 7, 240)?);
        assert!(update(&mut channel, true, 11, 8, 240)?);
        channel.section.header().set_state(DriverState::Inactive);
        let inactive = channel.sync(&gpu, Some(Pixel::RgbaF16))?;
        assert!(inactive.changed && !inactive.active && inactive.cursor.is_none());
        Ok(())
    }

    #[test]
    fn cursor_white_level_only_refreshes_hdr_and_reactivation_always_refreshes() -> Result<()> {
        let gpu = Device::warp_for_test()?;
        let mut channel = test_channel()?;
        channel.section.header().set_state(DriverState::Active);
        publish_shape(&channel.section, 10, 1);
        let publish = |channel: &CursorChannel, id, nits| {
            channel
                .section
                .header()
                .publish_position(true, true, 10, 20, id, 3, nits);
        };
        publish(&channel, 1, 200);
        assert!(channel.sync(&gpu, Some(Pixel::Bgra8))?.changed);
        publish(&channel, 2, 240);
        let sdr = channel.sync(&gpu, Some(Pixel::Bgra8))?;
        assert!(!sdr.changed && !channel.pending());
        assert_eq!(sdr.cursor.unwrap().sdr_white_nits, None);
        let hdr = channel.sync(&gpu, Some(Pixel::RgbaF16))?;
        assert!(hdr.changed);
        assert_eq!(hdr.cursor.unwrap().sdr_white_nits, Some(240.0));
        publish(&channel, 3, 300);
        assert!(channel.sync(&gpu, Some(Pixel::Rgba10Pq))?.changed);
        channel.section.header().set_state(DriverState::Inactive);
        assert!(channel.sync(&gpu, Some(Pixel::Rgba10Pq))?.changed);
        channel.section.header().set_state(DriverState::Active);
        let active = channel.sync(&gpu, Some(Pixel::Rgba10Pq))?;
        assert!(active.active && active.changed && active.cursor.is_some());
        Ok(())
    }

    #[test]
    fn read_latest_shape_recovers_after_rapid_slot_overwrite() -> Result<()> {
        let section = CursorSection::new()?;
        let header = section.header();
        header.init_host(19);

        let write_shape = |pixel, shape_id| publish_shape(&section, pixel, shape_id);

        // Write three shapes back-to-back so seq 1's ping-pong slot is overwritten by seq 3.
        let (seq1, _, _) = write_shape(10, 1);
        let (_seq2, _, _) = write_shape(20, 2);
        let (seq3, meta3, pixels3) = write_shape(30, 3);

        let mut buf = Vec::new();
        assert!(section.read_shape_into(seq1, &mut buf).is_none());
        let (got_seq, got_meta) = section
            .read_latest_shape_into(0, &mut buf)
            .expect("latest committed shape is readable after older slot overwrite");
        assert_eq!(got_seq, seq3);
        assert_eq!(got_meta, meta3);
        assert_eq!(buf, pixels3);
        assert!(section.read_latest_shape_into(seq3, &mut buf).is_none());
        Ok(())
    }

    #[test]
    fn atomic_slot_reader_handles_unaligned_lengths_and_concurrent_overwrites() -> Result<()> {
        let section = std::sync::Arc::new(CursorSection::new()?);
        section.header().init_host(29);

        // Non-8-byte-aligned monochrome payload (12 bytes = 6 rows * 2-byte pitch).
        let header = section.header();
        let seq = header.next_shape_seq();
        let slot = header.begin_shape_write(seq);
        let mono: [u8; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        cursor::write_slot_atomic(section.slot_words(slot), &mono);
        let mono_meta = ShapeMeta {
            seq,
            shape_id: 99,
            shape_type: ShapeType::Monochrome,
            width: 10,
            height: 6,
            pitch: 2,
            data_bytes: mono.len() as u32,
            hotspot_x: 1,
            hotspot_y: 2,
        };
        header.commit_shape_write(slot, mono_meta);
        let mut buf = Vec::new();
        assert_eq!(section.read_shape_into(seq, &mut buf), Some(mono_meta));
        assert_eq!(buf, mono);

        // Concurrent atomic writer overwriting both ping-pong slots while reader validates
        // that every accepted snapshot is tear-free.
        let writer_section = std::sync::Arc::clone(&section);
        let writer = std::thread::spawn(move || {
            let header = writer_section.header();
            for round in 1u32..=256 {
                let seq = header.next_shape_seq();
                let slot = header.begin_shape_write(seq);
                let fill = (round & 0xff) as u8;
                let payload = [fill; 64];
                cursor::write_slot_atomic(writer_section.slot_words(slot), &payload);
                header.commit_shape_write(
                    slot,
                    ShapeMeta {
                        seq,
                        shape_id: round,
                        shape_type: ShapeType::Alpha,
                        width: 4,
                        height: 4,
                        pitch: 16,
                        data_bytes: 64,
                        hotspot_x: 0,
                        hotspot_y: 0,
                    },
                );
            }
        });
        let mut seen = seq;
        while !writer.is_finished() {
            if let Some((got_seq, got_meta)) = section.read_latest_shape_into(seen, &mut buf) {
                let expected = (got_meta.shape_id & 0xff) as u8;
                assert_eq!(buf.len(), 64);
                assert!(
                    buf.iter().all(|&b| b == expected),
                    "torn shape read for seq={got_seq} shape_id={}",
                    got_meta.shape_id
                );
                seen = got_seq;
            }
        }
        writer.join().expect("writer thread finished cleanly");
        Ok(())
    }
}
