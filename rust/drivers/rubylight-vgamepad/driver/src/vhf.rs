// Copyright (c) 2026 Chase Payne
// SPDX-License-Identifier: MIT
//
// Ported from Nonary/libvirtualgamepad driver/src/driver.cpp.
// Adapted for Rubylight by RamazanKara (https://github.com/RamazanKara/Rubylight).

//! Safe-boundary VHF (Virtual HID Framework) bindings and pinned per-slot report buffers.

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use rubylight_vgamepad_proto::guid_fields;
use rubylight_vgamepad_proto::lifecycle::{CreatePlan, VhidCreatePlan, VhidKind};
use rubylight_vgamepad_proto::profiles::max_report_buffer_len;
use rubylight_vgamepad_proto::report_pump::MAX_REPORT_BYTES;
use wdk_sys::{
    GUID, HANDLE, HID_XFER_PACKET, NTSTATUS, ULONG, USHORT, VHF_CONFIG, VHFHANDLE,
    VHFOPERATIONHANDLE, hid,
};

use crate::device::DeviceContext;
use crate::{
    STATUS_INVALID_BUFFER_SIZE, STATUS_INVALID_DEVICE_REQUEST, STATUS_INVALID_PARAMETER,
    STATUS_SUCCESS, STATUS_UNSUCCESSFUL, nt_success,
};

/// Heap-pinned transfer scratch buffer for a single controller slot's in-flight `VhfReadReportSubmit`.
pub struct SlotTransfer {
    packet: HID_XFER_PACKET,
    buffer: [u8; MAX_REPORT_BYTES],
}

// SAFETY: Accessed strictly one submit at a time (gated by `ReportPump.ready == false` and per-slot mutex during preparation).
unsafe impl Send for SlotTransfer {}

impl SlotTransfer {
    pub fn new() -> Box<Self> {
        Box::new(Self {
            packet: HID_XFER_PACKET::default(),
            buffer: [0; MAX_REPORT_BYTES],
        })
    }

    /// Populate the pinned packet and report buffer and return its stable packet pointer.
    pub fn prepare(&mut self, bytes: &[u8], len: usize, report_id: u8) -> *mut HID_XFER_PACKET {
        let copy_len = len.min(MAX_REPORT_BYTES).min(bytes.len());
        self.buffer[..copy_len].copy_from_slice(&bytes[..copy_len]);
        self.packet.reportBuffer = self.buffer.as_mut_ptr();
        self.packet.reportBufferLen = copy_len as ULONG;
        self.packet.reportId = report_id;
        &raw mut self.packet
    }
}

#[derive(Clone, Copy, Debug)]
pub enum VhfTarget {
    Gamepad(u32),
    Vhid(VhidKind),
}

pub struct VhfSlotContext {
    pub target: VhfTarget,
    pub device: Weak<DeviceContext>,
    /// Exact HID report buffer capacity allocated by `VhfUm.dll` (`vhf!PDO_GetMaxReportBufferLength`).
    ///
    /// On Windows 10 and Windows 11 <= 23H2 (`vhf.sys` <= `10.0.22621`), `vhf.sys` forwards caller
    /// `reportBufferLen` values unclamped into UMDF async callbacks even when they exceed `VhfUm`'s
    /// heap allocation. All callbacks bound slice accesses to this length.
    pub max_report_len: usize,
    /// Tracks whether the single raw `Arc` reference handed to VHF has already been released.
    released: AtomicBool,
}

impl VhfSlotContext {
    fn new(target: VhfTarget, device: Weak<DeviceContext>, max_report_len: usize) -> Arc<Self> {
        Arc::new(Self {
            target,
            device,
            max_report_len,
            released: AtomicBool::new(false),
        })
    }

    /// Reclaims VHF's raw `Arc` reference at most once.
    ///
    /// # Safety
    /// `raw` must originate from `Arc::into_raw` and remain readable until the winning caller
    /// executes `Arc::from_raw`.
    unsafe fn release_raw(raw: *const Self) {
        // SAFETY: Caller guarantees `raw` is live until the single winning `Arc::from_raw` drops it.
        let already_released = unsafe { (*raw).released.swap(true, Ordering::AcqRel) };
        if !already_released {
            // SAFETY: Winning the `released` swap transfers exclusive ownership of the raw `Arc`.
            unsafe { drop(Arc::from_raw(raw)) };
        }
    }
}

fn to_wdk_guid(raw: u128) -> GUID {
    let (data1, data2, data3, data4) = guid_fields(raw);
    GUID {
        Data1: data1,
        Data2: data2,
        Data3: data3,
        Data4: data4,
    }
}

/// Create and start a VHF virtual HID child device for `plan`.
///
/// Always called inside `lifetime_gate` and **outside** `state_lock`. Returns
/// `(vhf, VhfStart status)` once `VhfCreate` succeeds so the caller can commit or
/// drain-and-delete under `state_lock`.
pub fn create_and_start(
    file_handle: HANDLE,
    dev_ctx: &Arc<DeviceContext>,
    plan: &CreatePlan,
) -> Result<(VHFHANDLE, NTSTATUS), NTSTATUS> {
    let max_report_len = max_report_buffer_len(plan.profile.report_descriptor);
    if max_report_len == 0 {
        return Err(STATUS_INVALID_PARAMETER);
    }
    let slot_ctx = VhfSlotContext::new(
        VhfTarget::Gamepad(plan.controller_id),
        Arc::downgrade(dev_ctx),
        max_report_len,
    );
    let slot_ctx_raw = Arc::into_raw(Arc::clone(&slot_ctx));

    let mut cfg = VHF_CONFIG {
        Size: core::mem::size_of::<VHF_CONFIG>() as ULONG,
        VhfClientContext: slot_ctx_raw.cast_mut().cast(),
        OperationContextSize: 0,
        FileHandle: file_handle,
        VendorID: plan.profile.vendor_id,
        ProductID: plan.profile.product_id,
        VersionNumber: plan.profile.version_number,
        ContainerID: to_wdk_guid(plan.container_id),
        InstanceIDLength: (plan.instance_id_utf16_len * 2) as USHORT,
        InstanceID: plan.instance_id_utf16.as_ptr().cast_mut(),
        ReportDescriptorLength: plan.profile.report_descriptor.len() as USHORT,
        ReportDescriptor: plan.profile.report_descriptor.as_ptr().cast_mut(),
        EvtVhfReadyForNextReadReport: Some(evt_vhf_ready_for_next_read_report),
        EvtVhfAsyncOperationGetFeature: plan
            .register_feature_callbacks
            .then_some(evt_vhf_get_feature),
        EvtVhfAsyncOperationSetFeature: plan
            .register_feature_callbacks
            .then_some(evt_vhf_set_feature),
        EvtVhfAsyncOperationWriteReport: Some(evt_vhf_write_report),
        EvtVhfAsyncOperationGetInputReport: Some(evt_vhf_get_input_report),
        EvtVhfCleanup: Some(evt_vhf_cleanup),
        HardwareIDsLength: (plan.profile.hardware_ids_utf16.len() * 2) as USHORT,
        HardwareIDs: plan.profile.hardware_ids_utf16.as_ptr().cast_mut(),
    };

    let mut vhf: VHFHANDLE = core::ptr::null_mut();
    // SAFETY: `cfg` points to static profile descriptors/IDs and `slot_ctx`; `vhf` receives the created handle.
    let create_st = unsafe { hid::VhfCreate(&mut cfg, &mut vhf) };
    if !nt_success(create_st) || vhf.is_null() {
        // `VhfCreate` may already have invoked `EvtVhfCleanup` if it failed after creating the
        // kernel VHF handle, so reclaim VHF's raw `Arc` at most once while `slot_ctx` stays live.
        // SAFETY: `slot_ctx` holds a strong `Arc` reference keeping `slot_ctx_raw` valid to read.
        unsafe { VhfSlotContext::release_raw(slot_ctx_raw) };
        return Err(if nt_success(create_st) {
            STATUS_UNSUCCESSFUL
        } else {
            create_st
        });
    }

    // Publish handle BEFORE `VhfStart` so synchronous callbacks arriving during start are admitted.
    dev_ctx.publish_vhf(plan.controller_id, vhf);

    // SAFETY: `vhf` was successfully created by `VhfCreate` above.
    let start_st = unsafe { hid::VhfStart(vhf) };
    Ok((vhf, start_st))
}

/// Create and start a VHF virtual HID child device for a keyboard, mouse, or Precision Touchpad.
pub fn create_and_start_vhid(
    file_handle: HANDLE,
    dev_ctx: &Arc<DeviceContext>,
    plan: &VhidCreatePlan,
    descriptor: &[u8],
) -> Result<(VHFHANDLE, NTSTATUS), NTSTATUS> {
    let max_report_len = max_report_buffer_len(descriptor);
    if max_report_len == 0 {
        return Err(STATUS_INVALID_PARAMETER);
    }
    let slot_ctx = VhfSlotContext::new(
        VhfTarget::Vhid(plan.kind),
        Arc::downgrade(dev_ctx),
        max_report_len,
    );
    let slot_ctx_raw = Arc::into_raw(Arc::clone(&slot_ctx));

    let mut cfg = VHF_CONFIG {
        Size: core::mem::size_of::<VHF_CONFIG>() as ULONG,
        VhfClientContext: slot_ctx_raw.cast_mut().cast(),
        OperationContextSize: 0,
        FileHandle: file_handle,
        VendorID: plan.vendor_id,
        ProductID: plan.product_id,
        VersionNumber: plan.version_number,
        ContainerID: to_wdk_guid(plan.container_id),
        InstanceIDLength: (plan.instance_id_utf16.len() * 2) as USHORT,
        InstanceID: plan.instance_id_utf16.as_ptr().cast_mut(),
        ReportDescriptorLength: descriptor.len() as USHORT,
        ReportDescriptor: descriptor.as_ptr().cast_mut(),
        EvtVhfReadyForNextReadReport: Some(evt_vhf_ready_for_next_read_report),
        EvtVhfAsyncOperationGetFeature: plan
            .register_feature_callbacks
            .then_some(evt_vhf_get_feature),
        EvtVhfAsyncOperationSetFeature: plan
            .register_feature_callbacks
            .then_some(evt_vhf_set_feature),
        EvtVhfAsyncOperationWriteReport: plan
            .register_write_callback
            .then_some(evt_vhf_write_report),
        EvtVhfAsyncOperationGetInputReport: Some(evt_vhf_get_input_report),
        EvtVhfCleanup: Some(evt_vhf_cleanup),
        HardwareIDsLength: (plan.hardware_ids_utf16.len() * 2) as USHORT,
        HardwareIDs: plan.hardware_ids_utf16.as_ptr().cast_mut(),
    };

    let mut vhf: VHFHANDLE = core::ptr::null_mut();
    // SAFETY: `cfg` points to live descriptor bytes copied by `VhfCreate`, static IDs, and `slot_ctx`.
    let create_st = unsafe { hid::VhfCreate(&mut cfg, &mut vhf) };
    if !nt_success(create_st) || vhf.is_null() {
        // `VhfCreate` may already have invoked `EvtVhfCleanup` if it failed after creating the
        // kernel VHF handle, so reclaim VHF's raw `Arc` at most once while `slot_ctx` stays live.
        // SAFETY: `slot_ctx` holds a strong `Arc` reference keeping `slot_ctx_raw` valid to read.
        unsafe { VhfSlotContext::release_raw(slot_ctx_raw) };
        return Err(if nt_success(create_st) {
            STATUS_UNSUCCESSFUL
        } else {
            create_st
        });
    }

    dev_ctx.publish_vhid(plan.kind, vhf);

    // SAFETY: `vhf` was successfully created by `VhfCreate` above.
    let start_st = unsafe { hid::VhfStart(vhf) };
    Ok((vhf, start_st))
}

/// Synchronously delete a VHF handle. Must be called outside `state_lock` after `submits_in_flight == 0`.
pub fn delete_sync(vhf: VHFHANDLE) {
    // SAFETY: Caller detached `vhf` from active use, drained in-flight submits, and holds no lock that `EvtVhfCleanup` takes.
    unsafe { hid::VhfDelete(vhf, wdk_sys::TRUE as u8) };
}

/// Submit a prepared report packet to VHF. Must be called outside `state_lock`.
///
/// # Safety
/// `packet` must point to the slot's pinned `SlotTransfer.packet` with valid buffer bytes for the
/// duration of this call until VHF fires `EvtVhfReadyForNextReadReport`.
pub unsafe fn submit_read_report(vhf: VHFHANDLE, packet: *mut HID_XFER_PACKET) -> NTSTATUS {
    // SAFETY: Caller guarantees `vhf` is live (`submits_in_flight > 0`) and `packet` is valid.
    unsafe { hid::VhfReadReportSubmit(vhf, packet) }
}

fn complete_async_op(op: VHFOPERATIONHANDLE, status: NTSTATUS) {
    if !op.is_null() {
        // SAFETY: `op` is the live non-null async operation handle from the current VHF callback.
        let _ = unsafe { hid::VhfAsyncOperationComplete(op, status) };
    }
}

fn borrow_slot_ctx<'a>(ctx: *mut c_void) -> Option<&'a VhfSlotContext> {
    if ctx.is_null() {
        return None;
    }
    // SAFETY: `ctx` is a live `Arc<VhfSlotContext>` owned by VHF until `evt_vhf_cleanup`.
    Some(unsafe { &*ctx.cast_const().cast::<VhfSlotContext>() })
}

unsafe extern "C" fn evt_vhf_ready_for_next_read_report(vhf_client_context: *mut c_void) {
    let Some(slot_ctx) = borrow_slot_ctx(vhf_client_context) else {
        return;
    };
    if let Some(dev) = slot_ctx.device.upgrade() {
        match slot_ctx.target {
            VhfTarget::Gamepad(id) => dev.handle_vhf_ready(id),
            VhfTarget::Vhid(kind) => dev.handle_vhid_ready(kind),
        }
    }
}

/// Clamps a VHF read-back buffer length (`GetFeature` / `GetInputReport`) to `VhfUm`'s heap
/// allocation (`max_report_len`) so oversized caller buffers on Windows 10 / 11 <= 23H2
/// (`vhf.sys` <= `10.0.22621`) never produce out-of-bounds mutable slices or heap overwrites.
#[inline]
fn clamp_read_report_len(reported_len: usize, max_report_len: usize) -> usize {
    reported_len.min(max_report_len)
}

/// Validates a VHF write/set-feature length against `VhfUm`'s heap allocation.
///
/// When a caller passes a buffer larger than `max_report_len`, `vhf.sys` skips copying the
/// caller's payload into `VhfUm`'s buffer while still forwarding the unclamped length; reject it
/// so we neither over-read `VhfUm`'s heap allocation nor parse stale buffer bytes.
#[inline]
fn validate_write_report_len(
    reported_len: usize,
    max_report_len: usize,
) -> Result<usize, NTSTATUS> {
    if reported_len > max_report_len {
        Err(STATUS_INVALID_BUFFER_SIZE)
    } else {
        Ok(reported_len)
    }
}

/// Zeroes any trailing bytes inside the clamped VHF reply buffer after a shorter report so stale
/// bytes from earlier VHF transfers are never echoed back to the caller.
#[inline]
fn zero_pad_remainder(buf: &mut [u8], written: usize) {
    if let Some(tail) = buf.get_mut(written..) {
        tail.fill(0);
    }
}

unsafe extern "C" fn evt_vhf_get_input_report(
    vhf_client_context: *mut c_void,
    vhf_operation_handle: VHFOPERATIONHANDLE,
    _vhf_operation_context: *mut c_void,
    hid_transfer_packet: *mut HID_XFER_PACKET,
) {
    let Some(slot_ctx) = borrow_slot_ctx(vhf_client_context) else {
        complete_async_op(vhf_operation_handle, STATUS_INVALID_DEVICE_REQUEST);
        return;
    };
    let Some(dev) = slot_ctx.device.upgrade() else {
        complete_async_op(vhf_operation_handle, STATUS_INVALID_DEVICE_REQUEST);
        return;
    };
    if hid_transfer_packet.is_null() {
        complete_async_op(vhf_operation_handle, STATUS_INVALID_PARAMETER);
        return;
    }
    // SAFETY: VHF provides a valid `HID_XFER_PACKET` for the duration of the sync completion.
    let pkt = unsafe { &*hid_transfer_packet };
    let buf_len = clamp_read_report_len(pkt.reportBufferLen as usize, slot_ctx.max_report_len);
    if pkt.reportBuffer.is_null() || buf_len == 0 {
        complete_async_op(vhf_operation_handle, STATUS_INVALID_DEVICE_REQUEST);
        return;
    }
    // SAFETY: `pkt.reportBuffer` is backed by `VhfUm`'s `max_report_len`-byte allocation and
    // `buf_len <= slot_ctx.max_report_len`, so `buf_len` bytes are writable for this callback.
    let out = unsafe { core::slice::from_raw_parts_mut(pkt.reportBuffer, buf_len) };
    let st = match match slot_ctx.target {
        VhfTarget::Gamepad(id) => dev.handle_vhf_get_input_report(id, pkt.reportId, out),
        VhfTarget::Vhid(kind) => dev.handle_vhid_get_input_report(kind, pkt.reportId, out),
    } {
        Ok(written) => {
            zero_pad_remainder(out, written);
            STATUS_SUCCESS
        }
        Err(status) => status,
    };
    complete_async_op(vhf_operation_handle, st);
}

unsafe extern "C" fn evt_vhf_get_feature(
    vhf_client_context: *mut c_void,
    vhf_operation_handle: VHFOPERATIONHANDLE,
    _vhf_operation_context: *mut c_void,
    hid_transfer_packet: *mut HID_XFER_PACKET,
) {
    let Some(slot_ctx) = borrow_slot_ctx(vhf_client_context) else {
        complete_async_op(vhf_operation_handle, STATUS_INVALID_DEVICE_REQUEST);
        return;
    };
    let Some(dev) = slot_ctx.device.upgrade() else {
        complete_async_op(vhf_operation_handle, STATUS_INVALID_DEVICE_REQUEST);
        return;
    };
    if hid_transfer_packet.is_null() {
        complete_async_op(vhf_operation_handle, STATUS_INVALID_PARAMETER);
        return;
    }
    // SAFETY: VHF provides a valid `HID_XFER_PACKET` for this operation.
    let pkt = unsafe { &*hid_transfer_packet };
    let buf_len = clamp_read_report_len(pkt.reportBufferLen as usize, slot_ctx.max_report_len);
    if pkt.reportBuffer.is_null() || buf_len == 0 {
        complete_async_op(vhf_operation_handle, STATUS_INVALID_DEVICE_REQUEST);
        return;
    }
    // SAFETY: `pkt.reportBuffer` is backed by `VhfUm`'s `max_report_len`-byte allocation and
    // `buf_len <= slot_ctx.max_report_len`, so `buf_len` bytes are writable for this callback.
    let out = unsafe { core::slice::from_raw_parts_mut(pkt.reportBuffer, buf_len) };
    let st = match match slot_ctx.target {
        VhfTarget::Gamepad(id) => dev.handle_vhf_get_feature(id, pkt.reportId, out),
        VhfTarget::Vhid(kind) => dev.handle_vhid_get_feature(kind, pkt.reportId, out),
    } {
        Ok(written) => {
            zero_pad_remainder(out, written);
            STATUS_SUCCESS
        }
        Err(status) => status,
    };
    complete_async_op(vhf_operation_handle, st);
}

unsafe extern "C" fn evt_vhf_set_feature(
    vhf_client_context: *mut c_void,
    vhf_operation_handle: VHFOPERATIONHANDLE,
    _vhf_operation_context: *mut c_void,
    hid_transfer_packet: *mut HID_XFER_PACKET,
) {
    let Some(slot_ctx) = borrow_slot_ctx(vhf_client_context) else {
        complete_async_op(vhf_operation_handle, STATUS_INVALID_DEVICE_REQUEST);
        return;
    };
    let Some(dev) = slot_ctx.device.upgrade() else {
        complete_async_op(vhf_operation_handle, STATUS_INVALID_DEVICE_REQUEST);
        return;
    };
    if hid_transfer_packet.is_null() {
        complete_async_op(vhf_operation_handle, STATUS_INVALID_PARAMETER);
        return;
    }
    // SAFETY: VHF provides a valid `HID_XFER_PACKET` for this operation.
    let pkt = unsafe { &*hid_transfer_packet };
    let data = if pkt.reportBuffer.is_null() || pkt.reportBufferLen == 0 {
        &[][..]
    } else {
        let buf_len = match validate_write_report_len(
            pkt.reportBufferLen as usize,
            slot_ctx.max_report_len,
        ) {
            Ok(len) => len,
            Err(status) => {
                complete_async_op(vhf_operation_handle, status);
                return;
            }
        };
        // SAFETY: `pkt.reportBuffer` is backed by `VhfUm`'s `max_report_len`-byte allocation and
        // `buf_len <= slot_ctx.max_report_len`, so `buf_len` bytes are readable for this callback.
        unsafe { core::slice::from_raw_parts(pkt.reportBuffer, buf_len) }
    };
    let st = match slot_ctx.target {
        VhfTarget::Gamepad(id) => dev.handle_vhf_set_feature(id, pkt.reportId, data),
        VhfTarget::Vhid(kind) => dev.handle_vhid_set_feature(kind, pkt.reportId, data),
    };
    complete_async_op(vhf_operation_handle, st);
}

unsafe extern "C" fn evt_vhf_write_report(
    vhf_client_context: *mut c_void,
    vhf_operation_handle: VHFOPERATIONHANDLE,
    _vhf_operation_context: *mut c_void,
    hid_transfer_packet: *mut HID_XFER_PACKET,
) {
    let Some(slot_ctx) = borrow_slot_ctx(vhf_client_context) else {
        complete_async_op(vhf_operation_handle, STATUS_INVALID_DEVICE_REQUEST);
        return;
    };
    let Some(dev) = slot_ctx.device.upgrade() else {
        complete_async_op(vhf_operation_handle, STATUS_INVALID_DEVICE_REQUEST);
        return;
    };
    if hid_transfer_packet.is_null() {
        complete_async_op(vhf_operation_handle, STATUS_INVALID_PARAMETER);
        return;
    }
    // SAFETY: VHF provides a valid `HID_XFER_PACKET` for this operation.
    let pkt = unsafe { &*hid_transfer_packet };
    let data = if pkt.reportBuffer.is_null() || pkt.reportBufferLen == 0 {
        &[][..]
    } else {
        let buf_len = match validate_write_report_len(
            pkt.reportBufferLen as usize,
            slot_ctx.max_report_len,
        ) {
            Ok(len) => len,
            Err(status) => {
                complete_async_op(vhf_operation_handle, status);
                return;
            }
        };
        // SAFETY: `pkt.reportBuffer` is backed by `VhfUm`'s `max_report_len`-byte allocation and
        // `buf_len <= slot_ctx.max_report_len`, so `buf_len` bytes are readable for this callback.
        unsafe { core::slice::from_raw_parts(pkt.reportBuffer, buf_len) }
    };
    match slot_ctx.target {
        VhfTarget::Gamepad(id) => {
            let (st, follow_up) = dev.handle_vhf_write_report(id, pkt.reportId, data);
            complete_async_op(vhf_operation_handle, st);
            if let Some((pending, pkt_ptr)) = follow_up {
                dev.finish_submit(pending, pkt_ptr);
            }
        }
        VhfTarget::Vhid(kind) => {
            let st = dev.handle_vhid_write_report(kind, pkt.reportId, data);
            complete_async_op(vhf_operation_handle, st);
        }
    }
}

unsafe extern "C" fn evt_vhf_cleanup(vhf_client_context: *mut c_void) {
    if vhf_client_context.is_null() {
        return;
    }
    // SAFETY: `vhf_client_context` was created with `Arc::into_raw` in `create_and_start*` and
    // VHF invokes `EvtVhfCleanup` once while its raw `Arc` reference is live.
    unsafe {
        VhfSlotContext::release_raw(vhf_client_context.cast_const().cast::<VhfSlotContext>())
    };
}

#[cfg(test)]
mod tests {
    use super::{
        STATUS_INVALID_BUFFER_SIZE, clamp_read_report_len, validate_write_report_len,
        zero_pad_remainder,
    };

    #[test]
    fn read_report_len_clamps_to_vhfum_allocation_and_zero_pads_inside_bounds() {
        assert_eq!(clamp_read_report_len(0, 64), 0);
        assert_eq!(clamp_read_report_len(20, 64), 20);
        assert_eq!(clamp_read_report_len(64, 64), 64);
        assert_eq!(clamp_read_report_len(128, 64), 64);

        let mut backing = [0xEEu8; 128];
        let clamped = clamp_read_report_len(128, 64);
        let out = &mut backing[..clamped];
        out[..20].fill(0x11);
        zero_pad_remainder(out, 20);
        assert!(backing[..20].iter().all(|&b| b == 0x11));
        assert!(backing[20..64].iter().all(|&b| b == 0));
        assert!(backing[64..].iter().all(|&b| b == 0xEE));
    }

    #[test]
    fn write_report_len_rejects_oversized_transfers() {
        assert_eq!(validate_write_report_len(0, 64), Ok(0));
        assert_eq!(validate_write_report_len(48, 64), Ok(48));
        assert_eq!(validate_write_report_len(64, 64), Ok(64));
        assert_eq!(
            validate_write_report_len(65, 64),
            Err(STATUS_INVALID_BUFFER_SIZE)
        );
        assert_eq!(
            validate_write_report_len(128, 64),
            Err(STATUS_INVALID_BUFFER_SIZE)
        );
    }
}
