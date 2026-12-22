// Copyright (c) 2026 Chase Payne
// SPDX-License-Identifier: MIT
//
// Ported from Nonary/libvirtualgamepad driver/src/driver.cpp.
// Adapted for Rubylight by RamazanKara (https://github.com/RamazanKara/Rubylight).

//! Device state coordinator, Configuration Manager child collision check, and IOCTL router.

use std::sync::{Arc, Condvar, Mutex, RwLock};

use rubylight_vgamepad_proto::lifecycle::{
    DeviceState, DriverStatus, OwnerToken, PendingSubmit, VhidKind, VhidPendingSubmit,
    matches_cm_child_instance_list,
};
use rubylight_vgamepad_proto::protocol::{
    self, BatteryStateRequest, ControllerIdRequest, CreateControllerRequest, FeedbackEvent,
    InputStateRequest, MAX_CONTROLLERS, MotionStateRequest, QueryInfoRequest, QueryInfoResponse,
    SteamControllerAttributesRequest, TouchStateRequest, VhidKeyboardSubmitRequest,
    VhidMouseSubmitRequest, VhidOpenTouchpadRequest, VhidSimpleRequest, VhidTouchpadStatusResponse,
    VhidTouchpadSubmitRequest,
};
use wdk_sys::{
    HANDLE, HID_XFER_PACKET, NTSTATUS, ULONG, VHFHANDLE, WDF_IO_TARGET_OPEN_PARAMS, WDFDEVICE,
    WDFIOTARGET, call_unsafe_wdf_function_binding,
};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GETIDLIST_FILTER_ENUMERATOR, CM_GETIDLIST_FILTER_PRESENT, CM_Get_Device_ID_List_SizeW,
    CM_Get_Device_ID_ListW, CR_BUFFER_SMALL, CR_SUCCESS,
};
use windows::core::{PCWSTR, w};

use crate::keepalive::{PidTimer, Sc26Keepalive, now_us};
use crate::vhf::{self, SlotTransfer};
use crate::wdf::Request;
use crate::{
    STATUS_DEVICE_NOT_READY, STATUS_INVALID_DEVICE_REQUEST, STATUS_INVALID_HANDLE, STATUS_SUCCESS,
    nt_success,
};

static DEVICES: Mutex<Vec<(usize, Arc<DeviceContext>)>> = Mutex::new(Vec::new());

pub fn register_device(device: WDFDEVICE, ctx: Arc<DeviceContext>) {
    let mut list = DEVICES.lock().unwrap();
    list.retain(|(d, _)| *d != device as usize);
    list.push((device as usize, ctx));
}

pub fn lookup_device(device: WDFDEVICE) -> Option<Arc<DeviceContext>> {
    if device.is_null() {
        return None;
    }
    let list = DEVICES.lock().unwrap();
    list.iter()
        .find(|(d, _)| *d == device as usize)
        .map(|(_, ctx)| Arc::clone(ctx))
}

pub fn unregister_device(device: WDFDEVICE) -> Option<Arc<DeviceContext>> {
    let mut list = DEVICES.lock().unwrap();
    let pos = list.iter().position(|(d, _)| *d == device as usize)?;
    Some(list.swap_remove(pos).1)
}

#[derive(Default)]
struct VhfTargetState {
    target: usize,
    file_handle: usize,
    open: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct SubmitTracker {
    active: bool,
    deferred_ready: bool,
}

impl SubmitTracker {
    fn begin(&mut self) {
        self.active = true;
    }

    /// Returns `true` when no submit is active and the ready callback may dequeue immediately,
    /// or `false` when it was deferred until the active submit completes.
    fn on_ready(&mut self) -> bool {
        if self.active {
            self.deferred_ready = true;
            false
        } else {
            true
        }
    }

    /// Clears `active` and returns whether a ready callback arrived while the submit was active.
    fn finish(&mut self) -> bool {
        self.active = false;
        core::mem::take(&mut self.deferred_ready)
    }
}

#[derive(Debug, Default)]
struct SubmitTrackers {
    slots: [SubmitTracker; MAX_CONTROLLERS as usize],
    vhid: [SubmitTracker; 3],
}

pub struct DeviceContext {
    /// Outer lifecycle lock: read by IOCTLs and file cleanup, write by PnP/power stop/cleanup.
    /// Never acquired from `EvtVhf*` callbacks (which `VhfDelete` waits on).
    lifetime_gate: RwLock<()>,
    /// Serializes controller create/destroy/file-cleanup and VHF target open without blocking submits.
    control_lock: Mutex<()>,
    state_lock: Mutex<DeviceState>,
    /// Leaf lock tracking in-flight `VhfReadReportSubmit` calls and deferred ready callbacks
    /// (always acquired after `state_lock`, never held across VHF calls).
    active_submits: Mutex<SubmitTrackers>,
    vhf_target: Mutex<VhfTargetState>,
    submits_cv: Condvar,
    transfer_slots: [Mutex<Box<SlotTransfer>>; MAX_CONTROLLERS as usize],
    vhid_transfers: [Mutex<Box<SlotTransfer>>; 3],
    pub pid_timer: PidTimer,
    pub sc26_keepalive: Sc26Keepalive,
}

impl DeviceContext {
    pub fn new(local_vhf_target: WDFIOTARGET) -> Arc<Self> {
        Arc::new(Self {
            lifetime_gate: RwLock::new(()),
            control_lock: Mutex::new(()),
            state_lock: Mutex::new(DeviceState::new()),
            active_submits: Mutex::new(SubmitTrackers::default()),
            vhf_target: Mutex::new(VhfTargetState {
                target: local_vhf_target as usize,
                file_handle: 0,
                open: false,
            }),
            submits_cv: Condvar::new(),
            transfer_slots: core::array::from_fn(|_| Mutex::new(SlotTransfer::new())),
            vhid_transfers: core::array::from_fn(|_| Mutex::new(SlotTransfer::new())),
            pid_timer: PidTimer::new(),
            sc26_keepalive: Sc26Keepalive::new(),
        })
    }

    /// Open the dedicated local WDF I/O target by file handle if not already open.
    /// Callers must hold `lifetime_gate.write()` or `control_lock`.
    pub fn ensure_vhf_target_open(&self) -> Result<HANDLE, NTSTATUS> {
        let (target, existing) = {
            let guard = self.vhf_target.lock().unwrap();
            if guard.file_handle != 0 {
                return Ok(guard.file_handle as HANDLE);
            }
            (guard.target as WDFIOTARGET, guard.open)
        };
        if existing || target.is_null() || self.state_lock.lock().unwrap().stopping {
            return Err(STATUS_DEVICE_NOT_READY);
        }

        let mut open_params = WDF_IO_TARGET_OPEN_PARAMS {
            Size: core::mem::size_of::<WDF_IO_TARGET_OPEN_PARAMS>() as ULONG,
            Type: wdk_sys::_WDF_IO_TARGET_OPEN_TYPE::WdfIoTargetOpenLocalTargetByFile,
            ..Default::default()
        };
        // SAFETY: `target` is this device's dedicated local I/O target; `open_params` is initialized on stack.
        let status =
            unsafe { call_unsafe_wdf_function_binding!(WdfIoTargetOpen, target, &mut open_params) };
        if !nt_success(status) {
            return Err(status);
        }

        // SAFETY: `target` was just opened synchronously via `WdfIoTargetOpen`.
        let file_handle: HANDLE =
            unsafe { call_unsafe_wdf_function_binding!(WdfIoTargetWdmGetTargetFileHandle, target) };
        if file_handle.is_null() {
            // SAFETY: Closing target because WDM file handle could not be retrieved.
            unsafe { call_unsafe_wdf_function_binding!(WdfIoTargetClose, target) };
            return Err(STATUS_DEVICE_NOT_READY);
        }

        let mut guard = self.vhf_target.lock().unwrap();
        guard.file_handle = file_handle as usize;
        guard.open = true;
        Ok(file_handle)
    }

    pub fn on_prepare_hardware(&self) {
        let _gate = self.lifetime_gate.write().unwrap();
        // A reused context may still hold children retired on the EvtVhfReady
        // path; delete them before reopening the target, as on VHID open.
        self.drain_retired_vhid();
        self.state_lock.lock().unwrap().stopping = false;
        // Best effort on start; IOCTL_CREATE_CONTROLLER retries opening if VHF wasn't ready yet.
        let _ = self.ensure_vhf_target_open();
    }

    /// Copy the just-taken `pump.in_flight` bytes into the slot's pinned `SlotTransfer` while still holding `state_lock`.
    fn prepare_transfer_locked(
        &self,
        state: &DeviceState,
        pending: &PendingSubmit,
    ) -> *mut HID_XFER_PACKET {
        self.active_submits.lock().unwrap().slots[pending.controller_id as usize].begin();
        let slot = &state.slots[pending.controller_id as usize];
        let mut xfer = self.transfer_slots[pending.controller_id as usize]
            .lock()
            .unwrap();
        xfer.prepare(
            &slot.pump.in_flight.data,
            pending.length as usize,
            pending.report_id,
        )
    }

    /// Prepare transfer bytes and an optional SC26 keepalive re-arm deadline while holding `state_lock`.
    fn prepare_submit_locked(
        &self,
        state: &DeviceState,
        pending: Option<PendingSubmit>,
        now: u64,
        force_rearm: bool,
    ) -> (Option<(PendingSubmit, *mut HID_XFER_PACKET)>, Option<u64>) {
        let prepared = pending.map(|p| {
            let pkt = self.prepare_transfer_locked(state, &p);
            (p, pkt)
        });
        let should_rearm = state.sc26_timer_running
            && (force_rearm || prepared.as_ref().is_some_and(|(p, _)| p.rearm_keepalive));
        let arm_delay = should_rearm.then(|| state.sc26_next_deadline_us(now));
        (prepared, arm_delay)
    }

    pub fn any_pid_playing(&self) -> bool {
        self.state_lock.lock().unwrap().any_pid_playing()
    }

    pub fn clear_sc26_timer_running(&self) {
        let mut state = self.state_lock.lock().unwrap();
        state.sc26_timer_running = false;
        state.sc26_timer_parked = false;
    }

    /// Submit `pkt_ptr` to VHF outside `state_lock`, then release `submits_in_flight`, notify
    /// waiters, and drain any ready callback deferred while the submit was active.
    pub fn finish_submit(&self, pending: PendingSubmit, pkt_ptr: *mut HID_XFER_PACKET) {
        let mut cur_opt = Some((pending, pkt_ptr));
        while let Some((cur, cur_pkt)) = cur_opt.take() {
            // SAFETY: `cur.vhf` stays live until `submits_in_flight` drops to zero; `cur_pkt`
            // stays valid while `active_submits.slots[id].active == true`.
            let st = unsafe { vhf::submit_read_report(cur.vhf as VHFHANDLE, cur_pkt) };
            let ok = nt_success(st);
            let arm_delay = {
                let mut state = self.state_lock.lock().unwrap();
                state.submit_finish(cur.controller_id, ok);
                if state.slots[cur.controller_id as usize].submits_in_flight == 0 {
                    self.submits_cv.notify_all();
                }
                let deferred =
                    self.active_submits.lock().unwrap().slots[cur.controller_id as usize].finish();
                if ok && deferred {
                    let now = now_us();
                    let (next, unpark) = state.on_vhf_ready_for_next_report(cur.controller_id, now);
                    let (prepared, delay) = self.prepare_submit_locked(&state, next, now, unpark);
                    cur_opt = prepared;
                    delay
                } else {
                    None
                }
            };
            if let Some(delay_us) = arm_delay {
                self.sc26_keepalive.arm(delay_us);
            }
        }
    }

    fn finish_and_arm(
        &self,
        prepared: Option<(PendingSubmit, *mut HID_XFER_PACKET)>,
        arm_delay: Option<u64>,
    ) {
        if let Some((pending, pkt)) = prepared {
            self.finish_submit(pending, pkt);
        }
        if let Some(delay_us) = arm_delay {
            self.sc26_keepalive.arm(delay_us);
        }
    }

    pub fn publish_vhf(&self, controller_id: u32, vhf: VHFHANDLE) {
        self.state_lock
            .lock()
            .unwrap()
            .publish_vhf(controller_id, vhf as usize);
    }

    pub fn publish_vhid(&self, kind: VhidKind, vhf: VHFHANDLE) {
        self.state_lock
            .lock()
            .unwrap()
            .vhid_publish(kind, vhf as usize);
    }

    fn vhid_prepare_transfer_locked(
        &self,
        state: &DeviceState,
        pending: &VhidPendingSubmit,
    ) -> *mut HID_XFER_PACKET {
        self.active_submits.lock().unwrap().vhid[pending.kind.index()].begin();
        let hdr = state.vhid.header(pending.kind);
        let mut xfer = self.vhid_transfers[pending.kind.index()].lock().unwrap();
        xfer.prepare(
            &hdr.queue.in_flight.data,
            pending.length as usize,
            pending.report_id,
        )
    }

    fn vhid_finish_submit(
        &self,
        pending: VhidPendingSubmit,
        pkt_ptr: *mut HID_XFER_PACKET,
        from_ready: bool,
    ) -> NTSTATUS {
        let mut first_status: Option<NTSTATUS> = None;
        let mut cur_opt = Some((pending, pkt_ptr, from_ready));
        while let Some((cur, cur_pkt, cur_from_ready)) = cur_opt.take() {
            // SAFETY: `cur.vhf` stays live until `submits_in_flight` drops to zero; `cur_pkt`
            // stays valid while `active_submits.vhid[kind].active == true`.
            let st = unsafe { vhf::submit_read_report(cur.vhf as VHFHANDLE, cur_pkt) };
            let ok = nt_success(st);
            let retired = {
                let mut state = self.state_lock.lock().unwrap();
                let retired = state.vhid_submit_finish(cur.kind, cur.vhf, ok, cur_from_ready);
                if state.vhid.header(cur.kind).submits_in_flight == 0 {
                    self.submits_cv.notify_all();
                }
                let deferred = self.active_submits.lock().unwrap().vhid[cur.kind.index()].finish();
                if ok && deferred && retired.is_none() {
                    cur_opt = state.vhid_on_ready(cur.kind).map(|p| {
                        let pkt = self.vhid_prepare_transfer_locked(&state, &p);
                        (p, pkt, true)
                    });
                }
                retired
            };
            // A write that retires the child is the first failure the host learns
            // of: fail its IOCTL with the write status so the host falls back to
            // SendInput for this very key at once, instead of completing SUCCESS
            // and losing it. The EvtVhfReady caller has no IOCTL to fail and
            // ignores the status (its delete stays deferred under `state_lock`).
            let status = if retired.is_some() {
                st
            } else {
                STATUS_SUCCESS
            };
            if first_status.is_none() {
                first_status = Some(status);
            }
            if let Some(token) = retired
                && !cur_from_ready
            {
                dbglog!(
                    "VHF write failed for {:?}; child retired for recreation",
                    cur.kind
                );
                self.drain_and_delete_vhid(cur.kind, token as VHFHANDLE);
                self.state_lock.lock().unwrap().vhid_finish_retire(cur.kind);
            }
        }
        first_status.unwrap_or(STATUS_SUCCESS)
    }

    /// Deletes children retired by failed writes on the EvtVhfReady path. Call only at
    /// PASSIVE_LEVEL with `lifetime_gate` held (IOCTL open/close, file cleanup,
    /// PnP/power stop, and hardware prepare on a reused context).
    fn drain_retired_vhid(&self) {
        let retired = self.state_lock.lock().unwrap().vhid_take_retired();
        for (kind, token) in VhidKind::ALL.into_iter().zip(retired) {
            if let Some(token) = token {
                self.drain_and_delete_vhid(kind, token as VHFHANDLE);
                self.state_lock.lock().unwrap().vhid_finish_retire(kind);
            }
        }
    }

    fn drain_and_delete_vhid(&self, kind: VhidKind, vhf: VHFHANDLE) {
        {
            let mut state = self.state_lock.lock().unwrap();
            while state.vhid.header(kind).submits_in_flight > 0 {
                state = self.submits_cv.wait(state).unwrap();
            }
        }
        vhf::delete_sync(vhf);
    }

    fn drain_and_delete_vhf(&self, controller_id: u32, vhf: VHFHANDLE) {
        {
            let mut state = self.state_lock.lock().unwrap();
            while state.slots[controller_id as usize].submits_in_flight > 0 {
                state = self.submits_cv.wait(state).unwrap();
            }
        }
        vhf::delete_sync(vhf);
    }

    pub fn on_d0_entry(&self) {
        let _gate = self.lifetime_gate.write().unwrap();
        let mut state = self.state_lock.lock().unwrap();
        state.stopping = false;
        state.powered = true;
        dbglog!("device entered D0");
    }

    pub fn on_d0_exit(&self) {
        dbglog!("device exiting D0");
        self.state_lock.lock().unwrap().powered = false;
        let _gate = self.lifetime_gate.write().unwrap();
        self.pid_timer.stop(true);
        self.sc26_keepalive.stop_and_join();

        let (retired, vhid_retired) = {
            let mut state = self.state_lock.lock().unwrap();
            (state.begin_power_down(), state.vhid_begin_power_down())
        };
        for (i, token) in retired.iter().enumerate() {
            if let Some(vhf) = *token {
                self.drain_and_delete_vhf(i as u32, vhf as VHFHANDLE);
            }
        }
        for kind in VhidKind::ALL {
            if let Some(vhf) = vhid_retired[kind.index()] {
                self.drain_and_delete_vhid(kind, vhf as VHFHANDLE);
            }
        }
        // Deferred EvtVhfReady retirees hold tokens disjoint from the snapshot
        // above (their state tokens were already taken), so no double delete.
        self.drain_retired_vhid();
        let mut state = self.state_lock.lock().unwrap();
        state.finish_power_down(&retired);
        state.vhid_finish_power_down(&vhid_retired);
    }

    pub fn on_release_or_cleanup(&self, label: &str, forget_target: bool) {
        dbglog!("device {label}");
        {
            let mut state = self.state_lock.lock().unwrap();
            state.stopping = true;
            state.powered = false;
        }
        let _gate = self.lifetime_gate.write().unwrap();
        self.pid_timer.stop(true);
        self.sc26_keepalive.stop_and_join();

        let (handles, vhid_handles) = {
            let mut state = self.state_lock.lock().unwrap();
            (state.begin_stop_all(), state.vhid_begin_stop_all())
        };
        for (i, token) in handles.iter().enumerate() {
            if let Some(vhf) = *token {
                self.drain_and_delete_vhf(i as u32, vhf as VHFHANDLE);
                let mut state = self.state_lock.lock().unwrap();
                state.finish_stop_slot(i as u32);
            }
        }
        for kind in VhidKind::ALL {
            if let Some(vhf) = vhid_handles[kind.index()] {
                self.drain_and_delete_vhid(kind, vhf as VHFHANDLE);
                let mut state = self.state_lock.lock().unwrap();
                state.vhid_finish_stop(kind);
            }
        }
        // Deferred EvtVhfReady retirees hold tokens disjoint from the snapshot
        // above (their state tokens were already taken), so no double delete.
        // They must go before the target closes, or their handles leak.
        self.drain_retired_vhid();
        let close_target = {
            let mut guard = self.vhf_target.lock().unwrap();
            guard.file_handle = 0;
            let to_close = if !forget_target && guard.open {
                guard.target as WDFIOTARGET
            } else {
                core::ptr::null_mut()
            };
            guard.open = false;
            if forget_target {
                guard.target = 0;
            }
            to_close
        };
        if !close_target.is_null() {
            // SAFETY: All VHF child handles were synchronously deleted before closing the target.
            unsafe { call_unsafe_wdf_function_binding!(WdfIoTargetClose, close_target) };
        }
    }

    pub fn on_file_cleanup(&self, owner: OwnerToken) {
        if owner == 0 {
            return;
        }
        let _gate = self.lifetime_gate.read().unwrap();
        let _control = self.control_lock.lock().unwrap();
        let mut tokens = [None; MAX_CONTROLLERS as usize];
        let mut vhid_tokens = [None; 3];
        {
            let mut state = self.state_lock.lock().unwrap();
            for (i, slot) in tokens.iter_mut().enumerate() {
                *slot = state.begin_destroy_owned(owner, i as u32);
            }
            for kind in VhidKind::ALL {
                vhid_tokens[kind.index()] = state.vhid_begin_close_owned(owner, kind);
            }
        }
        for (i, token) in tokens.iter().enumerate() {
            if let Some(vhf) = *token {
                self.drain_and_delete_vhf(i as u32, vhf as VHFHANDLE);
                let mut state = self.state_lock.lock().unwrap();
                state.finish_destroy_owned(i as u32, owner);
            }
        }
        for kind in VhidKind::ALL {
            if let Some(vhf) = vhid_tokens[kind.index()] {
                self.drain_and_delete_vhid(kind, vhf as VHFHANDLE);
                let mut state = self.state_lock.lock().unwrap();
                state.vhid_finish_close_owned(kind, owner);
            }
        }
        self.drain_retired_vhid();
    }

    pub fn handle_vhf_ready(&self, controller_id: u32) {
        let now = now_us();
        let (prepared, arm_delay) = {
            let mut state = self.state_lock.lock().unwrap();
            let proceed = self
                .active_submits
                .lock()
                .unwrap()
                .slots
                .get_mut(controller_id as usize)
                .is_some_and(SubmitTracker::on_ready);
            if !proceed {
                return;
            }
            let (pending, unpark) = state.on_vhf_ready_for_next_report(controller_id, now);
            self.prepare_submit_locked(&state, pending, now, unpark)
        };
        self.finish_and_arm(prepared, arm_delay);
    }

    pub fn handle_vhid_ready(&self, kind: VhidKind) {
        let prepared = {
            let mut state = self.state_lock.lock().unwrap();
            let proceed = self.active_submits.lock().unwrap().vhid[kind.index()].on_ready();
            if !proceed {
                return;
            }
            state.vhid_on_ready(kind).map(|p| {
                let pkt = self.vhid_prepare_transfer_locked(&state, &p);
                (p, pkt)
            })
        };
        if let Some((p, pkt)) = prepared {
            let _ = self.vhid_finish_submit(p, pkt, true);
        }
    }

    pub fn handle_vhid_get_input_report(
        &self,
        kind: VhidKind,
        report_id: u8,
        out: &mut [u8],
    ) -> Result<usize, NTSTATUS> {
        let state = self.state_lock.lock().unwrap();
        state
            .vhid_on_get_input_report(kind, report_id, out)
            .map_err(DriverStatus::ntstatus)
    }

    pub fn handle_vhid_get_feature(
        &self,
        kind: VhidKind,
        report_id: u8,
        out: &mut [u8],
    ) -> Result<usize, NTSTATUS> {
        let state = self.state_lock.lock().unwrap();
        state
            .vhid_on_get_feature(kind, report_id, out)
            .map_err(DriverStatus::ntstatus)
    }

    pub fn handle_vhid_set_feature(&self, kind: VhidKind, report_id: u8, data: &[u8]) -> NTSTATUS {
        let mut state = self.state_lock.lock().unwrap();
        state.vhid_on_set_feature(kind, report_id, data).ntstatus()
    }

    pub fn handle_vhid_write_report(&self, kind: VhidKind, report_id: u8, data: &[u8]) -> NTSTATUS {
        let mut state = self.state_lock.lock().unwrap();
        state.vhid_on_write_report(kind, report_id, data).ntstatus()
    }

    pub fn handle_vhf_get_input_report(
        &self,
        controller_id: u32,
        report_id: u8,
        out: &mut [u8],
    ) -> Result<usize, NTSTATUS> {
        let now = now_us();
        let mut state = self.state_lock.lock().unwrap();
        state
            .on_get_input_report(controller_id, report_id, out, now)
            .map_err(DriverStatus::ntstatus)
    }

    pub fn handle_vhf_get_feature(
        &self,
        controller_id: u32,
        report_id: u8,
        out: &mut [u8],
    ) -> Result<usize, NTSTATUS> {
        let state = self.state_lock.lock().unwrap();
        state
            .on_get_feature(controller_id, report_id, out)
            .map_err(DriverStatus::ntstatus)
    }

    pub fn handle_vhf_set_feature(
        &self,
        controller_id: u32,
        report_id: u8,
        data: &[u8],
    ) -> NTSTATUS {
        let mut state = self.state_lock.lock().unwrap();
        state
            .on_set_feature(controller_id, report_id, data)
            .ntstatus()
    }

    pub fn handle_vhf_write_report(
        &self,
        controller_id: u32,
        report_id: u8,
        data: &[u8],
    ) -> (NTSTATUS, Option<(PendingSubmit, *mut HID_XFER_PACKET)>) {
        let now = now_us();
        let (status, prepared, arm_delay, arm_pid) = {
            let mut state = self.state_lock.lock().unwrap();
            let (ds, pending, arm_pid) = state.on_write_report(controller_id, report_id, data, now);
            let (prepared, arm_delay) = self.prepare_submit_locked(&state, pending, now, false);
            (ds.ntstatus(), prepared, arm_delay, arm_pid)
        };
        if arm_pid {
            self.pid_timer.start();
        }
        if let Some(delay_us) = arm_delay {
            self.sc26_keepalive.arm(delay_us);
        }
        (status, prepared)
    }

    pub fn on_pid_tick(&self) -> bool {
        let mut state = self.state_lock.lock().unwrap();
        state.pid_tick()
    }

    pub fn on_sc26_keepalive_tick(&self) -> bool {
        let now = now_us();
        let (items, count, any_active, arm_delay) = {
            let mut state = self.state_lock.lock().unwrap();
            let (pending, count, any_active, any_ready) = state.sc26_keepalive_collect(now);
            let mut prepared: [Option<(PendingSubmit, *mut HID_XFER_PACKET)>;
                MAX_CONTROLLERS as usize] = [None; MAX_CONTROLLERS as usize];
            for (dst, src) in prepared[..count].iter_mut().zip(&pending[..count]) {
                if let Some(p) = src {
                    let pkt = self.prepare_transfer_locked(&state, p);
                    *dst = Some((*p, pkt));
                }
            }
            let arm_delay = (any_active && any_ready).then(|| state.sc26_next_deadline_us(now));
            (prepared, count, any_active, arm_delay)
        };
        for item in &items[..count] {
            if let Some((p, pkt)) = *item {
                self.finish_submit(p, pkt);
            }
        }
        if let Some(delay_us) = arm_delay {
            self.sc26_keepalive.arm(delay_us);
        }
        any_active
    }

    pub fn dispatch_ioctl(self: &Arc<Self>, request: Request, ioctl_code: u32) {
        let owner = request.file_object_key();
        if owner == 0 {
            request.complete(STATUS_INVALID_HANDLE);
            return;
        }
        match ioctl_code {
            protocol::IOCTL_QUERY_INFO => self.ioctl_query_info(request, owner),
            protocol::IOCTL_CREATE_CONTROLLER => self.ioctl_create_controller(request, owner),
            protocol::IOCTL_DESTROY_CONTROLLER => self.ioctl_destroy_controller(request, owner),
            protocol::IOCTL_SUBMIT_INPUT_STATE => self.ioctl_submit_input(request, owner),
            protocol::IOCTL_POLL_FEEDBACK => self.ioctl_poll_feedback(request, owner),
            protocol::IOCTL_SUBMIT_TOUCH_STATE => self.ioctl_submit_touch(request, owner),
            protocol::IOCTL_SUBMIT_MOTION_STATE => self.ioctl_submit_motion(request, owner),
            protocol::IOCTL_SUBMIT_BATTERY_STATE => self.ioctl_submit_battery(request, owner),
            protocol::IOCTL_SET_STEAM_CONTROLLER_ATTRIBUTES => {
                self.ioctl_set_sc_attributes(request, owner)
            }
            protocol::IOCTL_VHID_OPEN_KEYBOARD => {
                self.ioctl_vhid_open(request, owner, VhidKind::Keyboard)
            }
            protocol::IOCTL_VHID_CLOSE_KEYBOARD => {
                self.ioctl_vhid_close(request, owner, VhidKind::Keyboard)
            }
            protocol::IOCTL_VHID_SUBMIT_KEYBOARD => self.ioctl_vhid_submit_keyboard(request, owner),
            protocol::IOCTL_VHID_OPEN_MOUSE => {
                self.ioctl_vhid_open(request, owner, VhidKind::Mouse)
            }
            protocol::IOCTL_VHID_CLOSE_MOUSE => {
                self.ioctl_vhid_close(request, owner, VhidKind::Mouse)
            }
            protocol::IOCTL_VHID_SUBMIT_MOUSE => self.ioctl_vhid_submit_mouse(request, owner),
            protocol::IOCTL_VHID_OPEN_TOUCHPAD => {
                self.ioctl_vhid_open(request, owner, VhidKind::Touchpad)
            }
            protocol::IOCTL_VHID_CLOSE_TOUCHPAD => {
                self.ioctl_vhid_close(request, owner, VhidKind::Touchpad)
            }
            protocol::IOCTL_VHID_SUBMIT_TOUCHPAD => self.ioctl_vhid_submit_touchpad(request, owner),
            protocol::IOCTL_VHID_QUERY_TOUCHPAD => self.ioctl_vhid_query_touchpad(request, owner),
            _ => request.complete(STATUS_INVALID_DEVICE_REQUEST),
        }
    }

    fn ioctl_query_info(&self, request: Request, owner: OwnerToken) {
        if let Err(st) = request.check_output_len(QueryInfoResponse::WIRE_SIZE) {
            request.complete(st);
            return;
        }
        let resp = match request.with_input_bytes(|bytes| {
            if bytes.len() == QueryInfoRequest::WIRE_SIZE {
                let Some(_req) = QueryInfoRequest::from_bytes(bytes) else {
                    return Err(DriverStatus::InvalidBufferSize.ntstatus());
                };
                let state = self.state_lock.lock().unwrap();
                Ok(state.fill_query_info())
            } else if bytes.len() == ControllerIdRequest::WIRE_SIZE {
                let Some(req) = ControllerIdRequest::from_bytes(bytes) else {
                    return Err(DriverStatus::InvalidBufferSize.ntstatus());
                };
                let state = self.state_lock.lock().unwrap();
                state
                    .query_controller_info(owner, &req)
                    .map_err(DriverStatus::ntstatus)
            } else {
                Err(DriverStatus::InvalidBufferSize.ntstatus())
            }
        }) {
            Ok(inner) => inner,
            Err(st) => Err(st),
        };

        match resp {
            Ok(info) => match request.copy_to_output(&info.to_bytes()) {
                Ok(written) => request.complete_with_info(STATUS_SUCCESS, written),
                Err(st) => request.complete(st),
            },
            Err(st) => request.complete(st),
        }
    }

    fn ioctl_create_controller(self: &Arc<Self>, request: Request, owner: OwnerToken) {
        let req = match read_exact(
            &request,
            CreateControllerRequest::WIRE_SIZE,
            CreateControllerRequest::from_bytes,
        ) {
            Ok(r) => r,
            Err(st) => {
                request.complete(st);
                return;
            }
        };

        let expected_generation = {
            let state = self.state_lock.lock().unwrap();
            match state.check_create_preflight(owner, &req) {
                Ok((_, gen_num)) => gen_num,
                Err(ds) => {
                    request.complete(ds.ntstatus());
                    return;
                }
            }
        };

        // Run Configuration Manager device enumeration outside `lifetime_gate` and `state_lock`.
        let child_present = cm_child_exists_for_slot(req.controller_id);

        let _gate = self.lifetime_gate.read().unwrap();
        let _control = self.control_lock.lock().unwrap();
        let file_handle = match self.ensure_vhf_target_open() {
            Ok(h) => h,
            Err(st) => {
                request.complete(st);
                return;
            }
        };
        let plan = {
            let mut state = self.state_lock.lock().unwrap();
            match state.begin_create(owner, &req, expected_generation, child_present) {
                Ok(p) => p,
                Err(ds) => {
                    request.complete(ds.ntstatus());
                    return;
                }
            }
        };

        match vhf::create_and_start(file_handle, self, &plan) {
            Ok((vhf, start_st)) => {
                let committed = {
                    let mut state = self.state_lock.lock().unwrap();
                    state.commit_start(req.controller_id, owner, nt_success(start_st))
                };
                if committed {
                    dbglog!(
                        "created controller slot {} profile {:?}",
                        req.controller_id,
                        plan.profile.id
                    );
                    request.complete(STATUS_SUCCESS);
                } else {
                    self.drain_and_delete_vhf(req.controller_id, vhf);
                    let mut state = self.state_lock.lock().unwrap();
                    state.release_starting_slot(req.controller_id, owner);
                    request.complete(if nt_success(start_st) {
                        DriverStatus::Cancelled.ntstatus()
                    } else {
                        start_st
                    });
                }
            }
            Err(st) => {
                let mut state = self.state_lock.lock().unwrap();
                state.release_starting_slot(req.controller_id, owner);
                dbglog!(
                    "create_and_start failed for slot {}: {st:#x}",
                    req.controller_id
                );
                request.complete(st);
            }
        }
    }

    fn ioctl_destroy_controller(&self, request: Request, owner: OwnerToken) {
        let req = match read_exact(
            &request,
            ControllerIdRequest::WIRE_SIZE,
            ControllerIdRequest::from_bytes,
        ) {
            Ok(r) => r,
            Err(st) => {
                request.complete(st);
                return;
            }
        };

        let _gate = self.lifetime_gate.read().unwrap();
        let _control = self.control_lock.lock().unwrap();
        let vhf = {
            let mut state = self.state_lock.lock().unwrap();
            match state.begin_destroy_checked(owner, req.controller_id) {
                Ok(token) => token,
                Err(ds) => {
                    request.complete(ds.ntstatus());
                    return;
                }
            }
        };
        if let Some(vhf) = vhf {
            self.drain_and_delete_vhf(req.controller_id, vhf as VHFHANDLE);
            let mut state = self.state_lock.lock().unwrap();
            state.finish_destroy_owned(req.controller_id, owner);
        }
        request.complete(STATUS_SUCCESS);
    }

    fn ioctl_submit_input(self: &Arc<Self>, request: Request, owner: OwnerToken) {
        let req = match read_exact(
            &request,
            InputStateRequest::WIRE_SIZE,
            InputStateRequest::from_bytes,
        ) {
            Ok(r) => r,
            Err(st) => {
                request.complete(st);
                return;
            }
        };
        let _gate = self.lifetime_gate.read().unwrap();
        let now = now_us();
        let has_sc26_timer = self.sc26_keepalive.has_timer();
        let prepared = {
            let mut state = self.state_lock.lock().unwrap();
            match state.submit_input_state(owner, &req, now, has_sc26_timer) {
                Ok((pending, start_keepalive)) => {
                    let (pkt, arm_delay) = self.prepare_submit_locked(&state, pending, now, false);
                    Ok((pkt, start_keepalive, arm_delay))
                }
                Err(ds) => Err(ds.ntstatus()),
            }
        };
        match prepared {
            Ok((pkt, start_keepalive, arm_delay)) => {
                if let Some((p, pkt_ptr)) = pkt {
                    self.finish_submit(p, pkt_ptr);
                }
                if start_keepalive {
                    self.sc26_keepalive.ensure_started(self);
                } else if let Some(delay_us) = arm_delay {
                    self.sc26_keepalive.arm(delay_us);
                }
                request.complete(STATUS_SUCCESS);
            }
            Err(st) => request.complete(st),
        }
    }

    fn ioctl_poll_feedback(&self, request: Request, owner: OwnerToken) {
        if let Err(st) = request.check_output_len(FeedbackEvent::WIRE_SIZE) {
            request.complete(st);
            return;
        }
        let res = read_exact(
            &request,
            ControllerIdRequest::WIRE_SIZE,
            ControllerIdRequest::from_bytes,
        )
        .and_then(|req| {
            self.state_lock
                .lock()
                .unwrap()
                .poll_feedback(owner, &req)
                .map_err(|ds| ds.ntstatus())
        });
        match res {
            Ok(ev) => match request.copy_to_output(&ev.to_bytes()) {
                Ok(written) => request.complete_with_info(STATUS_SUCCESS, written),
                Err(st) => request.complete(st),
            },
            Err(st) => request.complete(st),
        }
    }

    fn ioctl_state_update<T>(
        &self,
        request: Request,
        owner: OwnerToken,
        wire_size: usize,
        decode: fn(&[u8]) -> Option<T>,
        apply: impl FnOnce(
            &mut DeviceState,
            OwnerToken,
            &T,
            u64,
            bool,
        ) -> Result<Option<PendingSubmit>, DriverStatus>,
    ) {
        let req = match read_exact(&request, wire_size, decode) {
            Ok(r) => r,
            Err(st) => {
                request.complete(st);
                return;
            }
        };
        let _gate = self.lifetime_gate.read().unwrap();
        let now = now_us();
        let has_sc26_timer = self.sc26_keepalive.has_timer();
        let prepared = {
            let mut state = self.state_lock.lock().unwrap();
            match apply(&mut state, owner, &req, now, has_sc26_timer) {
                Ok(pending) => Ok(self.prepare_submit_locked(&state, pending, now, false)),
                Err(ds) => Err(ds.ntstatus()),
            }
        };
        match prepared {
            Ok((pkt, arm_delay)) => {
                self.finish_and_arm(pkt, arm_delay);
                request.complete(STATUS_SUCCESS);
            }
            Err(st) => request.complete(st),
        }
    }

    fn ioctl_submit_touch(&self, request: Request, owner: OwnerToken) {
        self.ioctl_state_update(
            request,
            owner,
            TouchStateRequest::WIRE_SIZE,
            TouchStateRequest::from_bytes,
            |state, owner, req, now, _| state.submit_touch_state(owner, req, now),
        );
    }

    fn ioctl_submit_motion(&self, request: Request, owner: OwnerToken) {
        self.ioctl_state_update(
            request,
            owner,
            MotionStateRequest::WIRE_SIZE,
            MotionStateRequest::from_bytes,
            |state, owner, req, now, has_sc26_timer| {
                state.submit_motion_state(owner, req, now, has_sc26_timer)
            },
        );
    }

    fn ioctl_submit_battery(&self, request: Request, owner: OwnerToken) {
        self.ioctl_state_update(
            request,
            owner,
            BatteryStateRequest::WIRE_SIZE,
            BatteryStateRequest::from_bytes,
            |state, owner, req, now, _| state.submit_battery_state(owner, req, now),
        );
    }

    fn ioctl_set_sc_attributes(&self, request: Request, owner: OwnerToken) {
        let status = match read_exact(
            &request,
            SteamControllerAttributesRequest::WIRE_SIZE,
            SteamControllerAttributesRequest::from_bytes,
        ) {
            Ok(req) => self
                .state_lock
                .lock()
                .unwrap()
                .set_sc_attributes(owner, &req)
                .ntstatus(),
            Err(st) => st,
        };
        request.complete(status);
    }

    fn ioctl_vhid_open(self: &Arc<Self>, request: Request, owner: OwnerToken, kind: VhidKind) {
        let touchpad_dims = if kind == VhidKind::Touchpad {
            match read_exact(
                &request,
                VhidOpenTouchpadRequest::WIRE_SIZE,
                VhidOpenTouchpadRequest::from_bytes,
            ) {
                Ok(req) => Some(req),
                Err(st) => {
                    request.complete(st);
                    return;
                }
            }
        } else {
            if let Err(st) = read_exact(
                &request,
                VhidSimpleRequest::WIRE_SIZE,
                VhidSimpleRequest::from_bytes,
            ) {
                request.complete(st);
                return;
            }
            None
        };

        let _gate = self.lifetime_gate.read().unwrap();
        let _control = self.control_lock.lock().unwrap();
        self.drain_retired_vhid();
        let file_handle = match self.ensure_vhf_target_open() {
            Ok(h) => h,
            Err(st) => {
                request.complete(st);
                return;
            }
        };
        let mut drained_retry = false;
        let (plan, descriptor) = loop {
            {
                let mut state = self.state_lock.lock().unwrap();
                match state.vhid_begin_open(owner, kind, touchpad_dims) {
                    Ok(plan) => {
                        let desc = state.vhid.descriptor_bytes(kind).to_vec();
                        break (plan, desc);
                    }
                    Err(DriverStatus::DeviceBusy)
                        if !drained_retry && state.vhid.header(kind).retired_vhf.is_some() => {}
                    Err(ds) => {
                        request.complete(ds.ntstatus());
                        return;
                    }
                }
            }
            drained_retry = true;
            self.drain_retired_vhid();
        };

        match vhf::create_and_start_vhid(file_handle, self, &plan, &descriptor) {
            Ok((vhf, start_st)) => {
                let committed = {
                    let mut state = self.state_lock.lock().unwrap();
                    state.vhid_commit_start(kind, owner, nt_success(start_st))
                };
                if committed {
                    dbglog!("created VHF input child {:?}", kind);
                    request.complete(STATUS_SUCCESS);
                } else {
                    self.drain_and_delete_vhid(kind, vhf);
                    let mut state = self.state_lock.lock().unwrap();
                    state.vhid_release_starting(kind, owner);
                    request.complete(if nt_success(start_st) {
                        DriverStatus::Cancelled.ntstatus()
                    } else {
                        start_st
                    });
                }
            }
            Err(st) => {
                let mut state = self.state_lock.lock().unwrap();
                state.vhid_release_starting(kind, owner);
                dbglog!("create_and_start_vhid failed for {:?}: {st:#x}", kind);
                request.complete(st);
            }
        }
    }

    fn ioctl_vhid_close(&self, request: Request, owner: OwnerToken, kind: VhidKind) {
        if let Err(st) = read_exact(
            &request,
            VhidSimpleRequest::WIRE_SIZE,
            VhidSimpleRequest::from_bytes,
        ) {
            request.complete(st);
            return;
        }
        let _gate = self.lifetime_gate.read().unwrap();
        let _control = self.control_lock.lock().unwrap();
        self.drain_retired_vhid();
        let vhf = {
            let mut state = self.state_lock.lock().unwrap();
            match state.vhid_begin_close_checked(owner, kind) {
                Ok(token) => token,
                Err(ds) => {
                    request.complete(ds.ntstatus());
                    return;
                }
            }
        };
        if let Some(vhf) = vhf {
            self.drain_and_delete_vhid(kind, vhf as VHFHANDLE);
            let mut state = self.state_lock.lock().unwrap();
            state.vhid_finish_close_owned(kind, owner);
        } else {
            self.drain_retired_vhid();
        }
        request.complete(STATUS_SUCCESS);
    }

    fn ioctl_vhid_submit_keyboard(&self, request: Request, owner: OwnerToken) {
        let req = match read_exact(
            &request,
            VhidKeyboardSubmitRequest::WIRE_SIZE,
            VhidKeyboardSubmitRequest::from_bytes,
        ) {
            Ok(r) => r,
            Err(st) => {
                request.complete(st);
                return;
            }
        };
        let _gate = self.lifetime_gate.read().unwrap();
        let prepared = {
            let mut state = self.state_lock.lock().unwrap();
            match state.vhid_submit_keyboard(owner, &req) {
                Ok(pending) => Ok(pending.map(|p| {
                    let pkt = self.vhid_prepare_transfer_locked(&state, &p);
                    (p, pkt)
                })),
                Err(ds) => Err(ds.ntstatus()),
            }
        };
        match prepared {
            Ok(pkt) => {
                let status = match pkt {
                    Some((p, pkt_ptr)) => self.vhid_finish_submit(p, pkt_ptr, false),
                    None => STATUS_SUCCESS,
                };
                request.complete(status);
            }
            Err(st) => request.complete(st),
        }
    }

    fn ioctl_vhid_submit_mouse(&self, request: Request, owner: OwnerToken) {
        let req = match read_exact(
            &request,
            VhidMouseSubmitRequest::WIRE_SIZE,
            VhidMouseSubmitRequest::from_bytes,
        ) {
            Ok(r) => r,
            Err(st) => {
                request.complete(st);
                return;
            }
        };
        let _gate = self.lifetime_gate.read().unwrap();
        let prepared = {
            let mut state = self.state_lock.lock().unwrap();
            match state.vhid_submit_mouse(owner, &req) {
                Ok(pending) => Ok(pending.map(|p| {
                    let pkt = self.vhid_prepare_transfer_locked(&state, &p);
                    (p, pkt)
                })),
                Err(ds) => Err(ds.ntstatus()),
            }
        };
        match prepared {
            Ok(pkt) => {
                let status = match pkt {
                    Some((p, pkt_ptr)) => self.vhid_finish_submit(p, pkt_ptr, false),
                    None => STATUS_SUCCESS,
                };
                request.complete(status);
            }
            Err(st) => request.complete(st),
        }
    }

    fn ioctl_vhid_submit_touchpad(&self, request: Request, owner: OwnerToken) {
        let req = match read_exact(
            &request,
            VhidTouchpadSubmitRequest::WIRE_SIZE,
            VhidTouchpadSubmitRequest::from_bytes,
        ) {
            Ok(r) => r,
            Err(st) => {
                request.complete(st);
                return;
            }
        };
        let _gate = self.lifetime_gate.read().unwrap();
        let prepared = {
            let mut state = self.state_lock.lock().unwrap();
            match state.vhid_submit_touchpad(owner, &req) {
                Ok(pending) => Ok(pending.map(|p| {
                    let pkt = self.vhid_prepare_transfer_locked(&state, &p);
                    (p, pkt)
                })),
                Err(ds) => Err(ds.ntstatus()),
            }
        };
        match prepared {
            Ok(pkt) => {
                let status = match pkt {
                    Some((p, pkt_ptr)) => self.vhid_finish_submit(p, pkt_ptr, false),
                    None => STATUS_SUCCESS,
                };
                request.complete(status);
            }
            Err(st) => request.complete(st),
        }
    }

    fn ioctl_vhid_query_touchpad(&self, request: Request, owner: OwnerToken) {
        if let Err(st) = request.check_output_len(VhidTouchpadStatusResponse::WIRE_SIZE) {
            request.complete(st);
            return;
        }
        if let Err(st) = read_exact(
            &request,
            VhidSimpleRequest::WIRE_SIZE,
            VhidSimpleRequest::from_bytes,
        ) {
            request.complete(st);
            return;
        }
        let res = self
            .state_lock
            .lock()
            .unwrap()
            .vhid_query_touchpad(owner)
            .map_err(DriverStatus::ntstatus);
        match res {
            Ok(status) => match request.copy_to_output(&status.to_bytes()) {
                Ok(written) => request.complete_with_info(STATUS_SUCCESS, written),
                Err(st) => request.complete(st),
            },
            Err(st) => request.complete(st),
        }
    }
}

fn read_exact<T>(
    request: &Request,
    size: usize,
    decode: impl FnOnce(&[u8]) -> Option<T>,
) -> Result<T, NTSTATUS> {
    request.with_input_bytes(|bytes| {
        if bytes.len() != size {
            return Err(DriverStatus::InvalidBufferSize.ntstatus());
        }
        decode(bytes).ok_or_else(|| DriverStatus::InvalidBufferSize.ntstatus())
    })?
}

fn cm_child_exists_for_slot(controller_id: u32) -> bool {
    let target = format!("{}{controller_id}", protocol::INSTANCE_ID_PREFIX);
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    let filter = PCWSTR(w!("HID").as_ptr());

    for _ in 0..4 {
        let mut needed: u32 = 0;
        // SAFETY: `needed` is a valid stack out parameter; `filter` points to static `"HID\0"`.
        let st = unsafe { CM_Get_Device_ID_List_SizeW(&mut needed, filter, flags) };
        if st != CR_SUCCESS || needed == 0 || needed > 1024 * 1024 {
            return true;
        }
        let mut buf = vec![0u16; needed as usize];
        // SAFETY: `buf` has capacity `needed` UTF-16 code units; `filter` is `"HID\0"`.
        let list_st = unsafe { CM_Get_Device_ID_ListW(filter, &mut buf, flags) };
        if list_st == CR_SUCCESS {
            return matches_cm_child_instance_list(&buf, &target);
        }
        if list_st != CR_BUFFER_SMALL {
            return true;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::SubmitTracker;

    #[test]
    fn ready_during_active_submit_is_deferred_until_finish() {
        let mut tracker = SubmitTracker::default();
        assert!(tracker.on_ready());

        tracker.begin();
        assert!(!tracker.on_ready());
        assert!(!tracker.on_ready());

        assert!(tracker.finish());
        assert!(!tracker.finish());
        assert!(tracker.on_ready());
    }
}
