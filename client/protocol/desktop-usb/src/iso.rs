//! Asynchronous libusb isochronous transfers and shared USB/IP iso reply packing.
//!
//! Serves isochronous USB/IP transfers through libusb's asynchronous transfer API on macOS,
//! Linux (when `usbip-host` is unavailable), and Windows devices already bound to `libusbK`.
//! Windows devices on Microsoft's inbox `WinUSB` driver use `nightjar-desktop-media`'s
//! `usb::winusb` instead.

use std::ffi::{c_int, c_uint, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
// Windows (non-unix): POLL_SLICE uses Duration.
#[cfg(not(unix))]
use std::time::Duration;

use nightjar_core::usb::{wire, Direction, IsoPacket, Reply, Transfer};
use rusb::constants::{
    LIBUSB_ERROR_NOT_SUPPORTED, LIBUSB_TRANSFER_CANCELLED, LIBUSB_TRANSFER_COMPLETED,
    LIBUSB_TRANSFER_NO_DEVICE, LIBUSB_TRANSFER_OVERFLOW, LIBUSB_TRANSFER_STALL,
    LIBUSB_TRANSFER_TIMED_OUT, LIBUSB_TRANSFER_TYPE_ISOCHRONOUS,
};
use rusb::UsbContext;

/// Upper bound on packets per isochronous URB (matches USB/IP and Linux usbfs caps).
pub const MAX_ISO_PACKETS: usize = 1024;
/// Timeout for a single isochronous transfer in milliseconds.
const ISO_TIMEOUT_MS: c_uint = 5_000;
/// Event-loop poll interval so cancellation and close wake promptly.
// Linux and macOS (unix): libusb_handle_events_timeout_completed takes a libc::timeval slice.
#[cfg(unix)]
const POLL_SLICE_US: i64 = 2_000;
// Windows (non-unix): rusb::Context::handle_events takes a Duration.
#[cfg(not(unix))]
const POLL_SLICE: Duration = Duration::from_millis(2);

const _: () = assert!(std::mem::size_of::<AtomicI32>() == std::mem::size_of::<c_int>());

const MAX_POOLED_ISO_RAW: usize = 32;
const MAX_POOLED_ISO_BUFFERS: usize = 32;
const MAX_POOLED_ISO_COMPLETED: usize = 32;
const MAX_POOLED_SCRATCH: usize = 8;
const MAX_POOLED_BUF_BYTES: usize = 512 * 1024;

struct PooledRawTransfer {
    raw: *mut rusb::ffi::libusb_transfer,
    cap_packets: usize,
}

// SAFETY: `PooledRawTransfer` holds an idle, unsubmitted `libusb_transfer` exclusively owned by the
// pool; nothing aliases or accesses it concurrently while parked in `IsoTransferPool`.
unsafe impl Send for PooledRawTransfer {}

impl Drop for PooledRawTransfer {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: idle pooled transfer with no in-flight kernel/libusb reference.
            unsafe { rusb::ffi::libusb_free_transfer(self.raw) };
            self.raw = std::ptr::null_mut();
        }
    }
}

/// Bounded per-device pool of reusable isochronous libusb transfers, payload buffers, and
/// per-packet completion scratch vectors.
#[derive(Default)]
pub(crate) struct IsoTransferPool {
    raw: Vec<PooledRawTransfer>,
    buffers: Vec<Vec<u8>>,
    completed: Vec<Vec<CompletedPacket>>,
}

impl IsoTransferPool {
    pub(crate) fn take_raw(
        &mut self,
        min_packets: usize,
    ) -> Option<(*mut rusb::ffi::libusb_transfer, usize)> {
        if let Some(idx) = self.raw.iter().rposition(|slot| slot.cap_packets >= min_packets) {
            let mut slot = self.raw.swap_remove(idx);
            let raw = slot.raw;
            let cap = slot.cap_packets;
            slot.raw = std::ptr::null_mut();
            return Some((raw, cap));
        }
        // SAFETY: caller guarantees `1..=MAX_ISO_PACKETS` fits `c_int`.
        let raw = unsafe { rusb::ffi::libusb_alloc_transfer(min_packets as c_int) };
        if raw.is_null() {
            None
        } else {
            Some((raw, min_packets))
        }
    }

    pub(crate) fn put_raw(&mut self, raw: *mut rusb::ffi::libusb_transfer, cap_packets: usize) {
        if raw.is_null() {
            return;
        }
        if cap_packets > 0 && self.raw.len() < MAX_POOLED_ISO_RAW {
            self.raw.push(PooledRawTransfer { raw, cap_packets });
        } else {
            // SAFETY: unpooled surplus or non-iso transfer is freed immediately.
            unsafe { rusb::ffi::libusb_free_transfer(raw) };
        }
    }

    pub(crate) fn take_buffer(
        &mut self,
        direction: Direction,
        total: usize,
        out_data: &[u8],
    ) -> Vec<u8> {
        let mut buf = self
            .buffers
            .iter()
            .rposition(|b| b.capacity() >= total)
            .map(|idx| self.buffers.swap_remove(idx))
            .or_else(|| self.buffers.pop())
            .unwrap_or_default();
        buf.clear();
        match direction {
            Direction::In => buf.resize(total, 0),
            Direction::Out => buf.extend_from_slice(&out_data[..total]),
        }
        buf
    }

    pub(crate) fn put_buffer(&mut self, mut buf: Vec<u8>) {
        if self.buffers.len() < MAX_POOLED_ISO_BUFFERS && buf.capacity() <= MAX_POOLED_BUF_BYTES {
            buf.clear();
            self.buffers.push(buf);
        }
    }

    pub(crate) fn take_completed(&mut self, min_packets: usize) -> Vec<CompletedPacket> {
        let mut completed = self
            .completed
            .iter()
            .rposition(|c| c.capacity() >= min_packets)
            .map(|idx| self.completed.swap_remove(idx))
            .unwrap_or_else(|| Vec::with_capacity(min_packets));
        completed.clear();
        completed
    }

    pub(crate) fn put_completed(&mut self, mut completed: Vec<CompletedPacket>) {
        if self.completed.len() < MAX_POOLED_ISO_COMPLETED
            && completed.capacity() <= MAX_ISO_PACKETS
        {
            completed.clear();
            self.completed.push(completed);
        }
    }
}

struct IsoScratch {
    buffer: Vec<u8>,
    done: Box<AtomicI32>,
    completed: Vec<CompletedPacket>,
}

fn scratch_pool() -> MutexGuard<'static, Vec<IsoScratch>> {
    static POOL: OnceLock<Mutex<Vec<IsoScratch>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn take_scratch(total: usize, packets: usize) -> IsoScratch {
    let mut pool = scratch_pool();
    let mut scratch = pool
        .iter()
        .rposition(|s| s.buffer.capacity() >= total && s.completed.capacity() >= packets)
        .map(|idx| pool.swap_remove(idx))
        .or_else(|| pool.pop())
        .unwrap_or_else(|| IsoScratch {
            buffer: Vec::with_capacity(total),
            done: Box::new(AtomicI32::new(0)),
            completed: Vec::with_capacity(packets),
        });
    drop(pool);
    scratch.done.store(0, Ordering::Release);
    scratch.buffer.clear();
    scratch.completed.clear();
    scratch
}

fn put_scratch(mut scratch: IsoScratch) {
    if scratch.buffer.capacity() > MAX_POOLED_BUF_BYTES
        || scratch.completed.capacity() > MAX_ISO_PACKETS
    {
        return;
    }
    scratch.buffer.clear();
    scratch.completed.clear();
    let mut pool = scratch_pool();
    if pool.len() < MAX_POOLED_SCRATCH {
        pool.push(scratch);
    }
}

/// Outcome of one completed isochronous packet inside a contiguous transfer buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompletedPacket {
    /// Byte offset of this packet's payload inside the completed transfer buffer.
    pub offset: usize,
    /// Bytes transferred for this packet before clamping.
    pub actual_length: u32,
    /// USB/IP negated errno (`0` on success).
    pub status: i32,
}

/// Validates an isochronous [`Transfer`]'s packet table and returns its total buffer byte length.
pub fn iso_plan(transfer: &Transfer) -> Result<usize, i32> {
    if transfer.iso.is_empty() || transfer.iso.len() > MAX_ISO_PACKETS {
        return Err(wire::EINVAL);
    }
    let mut total = 0usize;
    for packet in &transfer.iso {
        total = total.checked_add(packet.length as usize).ok_or(wire::EINVAL)?;
    }
    if total == 0 || total > transfer.length as usize || c_int::try_from(total).is_err() {
        return Err(wire::EINVAL);
    }
    if transfer.direction == Direction::Out && transfer.data.len() < total {
        return Err(wire::EINVAL);
    }
    Ok(total)
}

/// Maps a `libusb_transfer_status` code to USB/IP's negated errno.
pub fn libusb_transfer_status(status: c_int) -> i32 {
    match status {
        LIBUSB_TRANSFER_COMPLETED => 0,
        LIBUSB_TRANSFER_STALL => wire::EPIPE,
        LIBUSB_TRANSFER_NO_DEVICE => wire::ENODEV,
        LIBUSB_TRANSFER_OVERFLOW => wire::EOVERFLOW,
        LIBUSB_TRANSFER_TIMED_OUT => wire::ETIMEDOUT,
        LIBUSB_TRANSFER_CANCELLED => wire::ECONNRESET,
        _ => wire::EPROTO,
    }
}

/// Packs per-packet isochronous outcomes into a USB/IP [`Reply`] that satisfies
/// [`wire::iso_reply_fits`].
pub fn pack_iso_reply(
    direction: Direction,
    max_total: u32,
    asked: &[IsoPacket],
    completed: &[CompletedPacket],
    buffer: &[u8],
) -> Reply {
    let mut reply = Reply {
        iso: Vec::with_capacity(asked.len()),
        ..Reply::default()
    };
    let mut remaining = max_total;
    let mut total_actual = 0u32;
    let mut errors = 0u32;

    for (idx, packet) in asked.iter().enumerate() {
        let done = completed.get(idx).copied().unwrap_or(CompletedPacket {
            offset: 0,
            actual_length: 0,
            status: wire::EPROTO,
        });
        let mut actual = done.actual_length.min(packet.length).min(remaining);
        if direction == Direction::In {
            let start = done.offset.min(buffer.len());
            let avail = buffer.len() - start;
            actual = actual.min(u32::try_from(avail).unwrap_or(u32::MAX));
            if actual > 0 {
                reply.data.extend_from_slice(&buffer[start..start + actual as usize]);
            }
        }
        remaining -= actual;
        total_actual += actual;
        if done.status != 0 {
            errors += 1;
        }
        reply.iso.push(IsoPacket {
            actual_length: actual,
            status: done.status,
            ..*packet
        });
    }

    if direction == Direction::Out {
        reply.sent = total_actual;
    }
    reply.error_count = errors;
    reply
}

extern "system" fn on_iso_complete(transfer: *mut rusb::ffi::libusb_transfer) {
    if transfer.is_null() {
        return;
    }
    // SAFETY: `user_data` points to the stack-pinned `AtomicI32` inside `libusb_iso_transfer`,
    // which waits until this flag becomes non-zero before freeing `transfer` or returning.
    unsafe {
        let done = (*transfer).user_data as *const AtomicI32;
        if !done.is_null() {
            (*done).store(1, Ordering::Release);
        }
    }
}

/// Pumps libusb's event loop once for up to one poll slice.
fn pump_events(handle: &rusb::DeviceHandle<rusb::Context>, done: &AtomicI32) {
    // Linux and macOS (unix): pass the completion pointer so libusb returns immediately if
    // another thread already invoked our callback.
    #[cfg(unix)]
    unsafe {
        let tv = libc::timeval {
            tv_sec: 0,
            tv_usec: POLL_SLICE_US as _,
        };
        let completed = (done as *const AtomicI32).cast_mut().cast::<c_int>();
        let _ = rusb::ffi::libusb_handle_events_timeout_completed(
            handle.context().as_raw(),
            &tv,
            completed,
        );
    }
    // Windows (non-unix): rusb's handle_events wraps libusb_handle_events_timeout_completed
    // without a direct libc dependency; POLL_SLICE bounds wake latency across lanes.
    #[cfg(not(unix))]
    {
        let _ = done;
        let _ = handle.context().handle_events(Some(POLL_SLICE));
    }
}

/// Executes one isochronous USB/IP transfer through libusb's asynchronous API.
pub fn libusb_iso_transfer(
    handle: &rusb::DeviceHandle<rusb::Context>,
    busid: &str,
    address: u8,
    transfer: &Transfer,
    cancelled: &AtomicBool,
    closed: &AtomicBool,
    warned_unsupported: &AtomicBool,
) -> Reply {
    let total = match iso_plan(transfer) {
        Ok(total) => total,
        Err(status) => return Reply::failed(status),
    };
    let count = transfer.iso.len();
    let mut scratch = take_scratch(total, count);
    match transfer.direction {
        Direction::In => scratch.buffer.resize(total, 0),
        Direction::Out => scratch.buffer.extend_from_slice(&transfer.data[..total]),
    }
    // SAFETY: `count` is in 1..=MAX_ISO_PACKETS; `raw` is freed before `scratch` drops or returns.
    let raw = unsafe { rusb::ffi::libusb_alloc_transfer(count as c_int) };
    if raw.is_null() {
        put_scratch(scratch);
        return Reply::failed(wire::EPROTO);
    }
    let done_ptr = (&*scratch.done as *const AtomicI32)
        .cast_mut()
        .cast::<c_void>();

    // SAFETY: `raw` was freshly allocated with `count` iso packet descriptors, `scratch.buffer`
    // stays alive and unmoved until after `libusb_free_transfer(raw)`, and `scratch.done` is
    // heap-pinned inside `Box<AtomicI32>`.
    unsafe {
        (*raw).dev_handle = handle.as_raw();
        (*raw).flags = 0;
        (*raw).endpoint = address;
        (*raw).transfer_type = LIBUSB_TRANSFER_TYPE_ISOCHRONOUS;
        (*raw).timeout = ISO_TIMEOUT_MS;
        (*raw).length = total as c_int;
        (*raw).buffer = scratch.buffer.as_mut_ptr();
        (*raw).num_iso_packets = count as c_int;
        (*raw).callback = on_iso_complete;
        (*raw).user_data = done_ptr;
        let descs = (*raw).iso_packet_desc.as_mut_ptr();
        for (i, packet) in transfer.iso.iter().enumerate() {
            let desc = descs.add(i);
            (*desc).length = packet.length;
            (*desc).actual_length = 0;
            (*desc).status = 0;
        }
    }

    // SAFETY: `raw` is fully initialized and owned exclusively by libusb until callback fires.
    let submit = unsafe { rusb::ffi::libusb_submit_transfer(raw) };
    if submit < 0 {
        // SAFETY: submission failed synchronously; libusb does not hold `raw`.
        unsafe { rusb::ffi::libusb_free_transfer(raw) };
        put_scratch(scratch);
        if submit == LIBUSB_ERROR_NOT_SUPPORTED && !warned_unsupported.swap(true, Ordering::SeqCst) {
            eprintln!("nightjar: USB {busid}: libusb reported isochronous transfers unsupported on this driver");
        }
        return Reply::failed(super::libusb::errno(submit));
    }

    let mut cancel_sent = false;
    while scratch.done.load(Ordering::Acquire) == 0 {
        if !cancel_sent && (cancelled.load(Ordering::SeqCst) || closed.load(Ordering::SeqCst)) {
            cancel_sent = true;
            // SAFETY: `raw` is in flight; libusb ignores cancel if completion raced ahead.
            let _ = unsafe { rusb::ffi::libusb_cancel_transfer(raw) };
        }
        pump_events(handle, &scratch.done);
    }

    // SAFETY: `on_iso_complete` has executed (Acquire pairs with callback's Release), so libusb
    // will not touch `raw`, `scratch.buffer`, or `scratch.done` again.
    let overall = unsafe {
        let overall = (*raw).status;
        let descs = (*raw).iso_packet_desc.as_ptr();
        let mut offset = 0usize;
        for (i, packet) in transfer.iso.iter().enumerate() {
            let desc = &*descs.add(i);
            scratch.completed.push(CompletedPacket {
                offset,
                actual_length: desc.actual_length,
                status: libusb_transfer_status(desc.status),
            });
            offset += packet.length as usize;
        }
        rusb::ffi::libusb_free_transfer(raw);
        overall
    };

    let reply = if cancel_sent || overall == LIBUSB_TRANSFER_CANCELLED {
        Reply::failed(wire::ECONNRESET)
    } else if overall != LIBUSB_TRANSFER_COMPLETED {
        Reply::failed(libusb_transfer_status(overall))
    } else {
        pack_iso_reply(
            transfer.direction,
            transfer.length,
            &transfer.iso,
            &scratch.completed,
            &scratch.buffer,
        )
    };
    put_scratch(scratch);
    reply
}

#[cfg(test)]
mod pool_tests {
    use nightjar_core::usb::Direction;

    use super::{put_scratch, take_scratch, CompletedPacket, IsoTransferPool};

    #[test]
    fn iso_transfer_pool_reuses_raw_buffers_and_completed_scratch() {
        let mut pool = IsoTransferPool::default();

        let (raw1, cap1) = pool.take_raw(8).expect("allocates 8 iso descriptors");
        assert!(!raw1.is_null());
        assert_eq!(cap1, 8);
        pool.put_raw(raw1, cap1);

        let (raw2, cap2) = pool.take_raw(4).expect("reuses >=4 packet slot");
        assert_eq!(raw2, raw1);
        assert_eq!(cap2, 8);

        let (raw3, cap3) = pool.take_raw(16).expect("allocates larger 16 packet slot when empty");
        assert_eq!(cap3, 16);
        pool.put_raw(raw2, cap2);
        pool.put_raw(raw3, cap3);

        let (raw4, cap4) = pool.take_raw(12).expect("selects slot with >=12 capacity");
        assert_eq!(raw4, raw3);
        assert_eq!(cap4, 16);
        pool.put_raw(raw4, cap4);

        let buf1 = pool.take_buffer(Direction::In, 4096, &[]);
        assert_eq!(buf1.len(), 4096);
        let ptr1 = buf1.as_ptr();
        let cap_b1 = buf1.capacity();
        pool.put_buffer(buf1);

        let out_payload = vec![0xA5u8; 2048];
        let buf2 = pool.take_buffer(Direction::Out, 2048, &out_payload);
        assert_eq!(buf2.len(), 2048);
        assert_eq!(buf2.as_ptr(), ptr1);
        assert_eq!(buf2.capacity(), cap_b1);
        assert_eq!(&buf2[..], &out_payload[..]);
        pool.put_buffer(buf2);

        let mut comp1 = pool.take_completed(8);
        let comp_ptr1 = comp1.as_ptr();
        let comp_cap1 = comp1.capacity();
        comp1.push(CompletedPacket {
            offset: 0,
            actual_length: 64,
            status: 0,
        });
        pool.put_completed(comp1);

        let comp2 = pool.take_completed(4);
        assert!(comp2.is_empty());
        assert_eq!(comp2.as_ptr(), comp_ptr1);
        assert_eq!(comp2.capacity(), comp_cap1);
        pool.put_completed(comp2);

        let s1 = take_scratch(1024, 4);
        let s_done_ptr = &*s1.done as *const _;
        put_scratch(s1);
        let s2 = take_scratch(512, 4);
        assert_eq!(&*s2.done as *const _, s_done_ptr);
        put_scratch(s2);
    }
}
