// Copyright (c) 2026 RamazanKara (https://github.com/RamazanKara/Rubylight)
// SPDX-License-Identifier: MIT

//! Unit tests for VHF virtual keyboard, relative/absolute mouse, and Precision
//! Touchpad descriptors, wire codecs, report pacing, and disconnect release invariants.

use crate::lifecycle::{DeviceState, DriverStatus, SlotState, VhidKind};
use crate::profiles::vhid_input::{
    self, CONSUMER_REPORT_ID, KEYBOARD_REPORT_DESCRIPTOR, KEYBOARD_REPORT_ID,
    MOUSE_ABSOLUTE_REPORT_ID, MOUSE_MULTIPLIER_FEATURE_ID, MOUSE_RELATIVE_REPORT_ID,
    MOUSE_REPORT_DESCRIPTOR, PTP_CAPABILITIES_ID, PTP_CERTIFICATION_BLOB, PTP_CERTIFICATION_ID,
    PTP_DESCRIPTOR_LEN, PTP_FUNCTION_SWITCH_ID, PTP_INPUT_MODE_ID, PTP_INPUT_MODE_TOUCHPAD,
    PTP_TOUCH_ID, PTP_TOUCH_REPORT_BYTES, ptp_report_descriptor,
};
use crate::protocol::{
    IOCTL_VHID_CLOSE_KEYBOARD, IOCTL_VHID_CLOSE_MOUSE, IOCTL_VHID_CLOSE_TOUCHPAD,
    IOCTL_VHID_OPEN_KEYBOARD, IOCTL_VHID_OPEN_MOUSE, IOCTL_VHID_OPEN_TOUCHPAD,
    IOCTL_VHID_QUERY_TOUCHPAD, IOCTL_VHID_SUBMIT_KEYBOARD, IOCTL_VHID_SUBMIT_MOUSE,
    IOCTL_VHID_SUBMIT_TOUCHPAD, VhidKeyboardSubmitRequest, VhidMouseSubmitRequest,
    VhidOpenTouchpadRequest, VhidSimpleRequest, VhidTouchpadContact, VhidTouchpadStatusResponse,
    VhidTouchpadSubmitRequest, feature_mask,
};

struct ParsedReport {
    id: u8,
    input_bits: usize,
    output_bits: usize,
    feature_bits: usize,
}

fn walk_hid_descriptor(data: &[u8]) -> ([ParsedReport; 16], usize, usize) {
    let mut reports = [const {
        ParsedReport {
            id: 0,
            input_bits: 0,
            output_bits: 0,
            feature_bits: 0,
        }
    }; 16];
    let mut report_count = 0usize;
    let mut top_level = 0usize;
    let mut id = 0u8;
    let mut size = 0usize;
    let mut count = 0usize;
    let mut depth = 0i32;
    let mut off = 0usize;

    while off < data.len() {
        let prefix = data[off];
        off += 1;
        assert_ne!(prefix, 0xFE, "unexpected long HID item");
        let len = if (prefix & 3) == 3 {
            4usize
        } else {
            usize::from(prefix & 3)
        };
        assert!(off + len <= data.len(), "truncated HID item at {off}");
        let mut value = 0u32;
        for j in 0..len {
            value |= u32::from(data[off + j]) << (8 * j);
        }
        off += len;

        let ty = (prefix >> 2) & 0x03;
        let tag = (prefix >> 4) & 0x0F;
        match (ty, tag) {
            (1, 0x7) => size = value as usize,
            (1, 0x8) => id = value as u8,
            (1, 0x9) => count = value as usize,
            (0, 0xA) => {
                if depth == 0 {
                    top_level += 1;
                }
                depth += 1;
            }
            (0, 0xC) => {
                depth -= 1;
                assert!(depth >= 0, "unbalanced End Collection");
            }
            (0, 0x8 | 0x9 | 0xB) => {
                assert!(depth > 0, "main item outside collection");
                let bits = size * count;
                let idx = reports[..report_count]
                    .iter()
                    .position(|r| r.id == id)
                    .unwrap_or_else(|| {
                        let i = report_count;
                        reports[i].id = id;
                        report_count += 1;
                        i
                    });
                match tag {
                    0x8 => reports[idx].input_bits += bits,
                    0x9 => reports[idx].output_bits += bits,
                    _ => reports[idx].feature_bits += bits,
                }
            }
            _ => {}
        }
    }
    assert_eq!(depth, 0, "unclosed collection");
    (reports, report_count, top_level)
}

fn find_report(reports: &[ParsedReport], id: u8) -> ParsedReport {
    let r = reports.iter().find(|r| r.id == id).expect("report missing");
    ParsedReport {
        id: r.id,
        input_bits: r.input_bits,
        output_bits: r.output_bits,
        feature_bits: r.feature_bits,
    }
}

#[test]
fn vhid_ioctl_codes_and_feature_bits_match_contract() {
    assert_eq!(IOCTL_VHID_OPEN_KEYBOARD, 0x0022_E080);
    assert_eq!(IOCTL_VHID_CLOSE_KEYBOARD, 0x0022_E084);
    assert_eq!(IOCTL_VHID_SUBMIT_KEYBOARD, 0x0022_E088);
    assert_eq!(IOCTL_VHID_OPEN_MOUSE, 0x0022_E08C);
    assert_eq!(IOCTL_VHID_CLOSE_MOUSE, 0x0022_E090);
    assert_eq!(IOCTL_VHID_SUBMIT_MOUSE, 0x0022_E094);
    assert_eq!(IOCTL_VHID_OPEN_TOUCHPAD, 0x0022_E098);
    assert_eq!(IOCTL_VHID_CLOSE_TOUCHPAD, 0x0022_E09C);
    assert_eq!(IOCTL_VHID_SUBMIT_TOUCHPAD, 0x0022_E0A0);
    assert_eq!(IOCTL_VHID_QUERY_TOUCHPAD, 0x0022_E0A4);

    let info = DeviceState::new().fill_query_info();
    assert_ne!(info.available_features & feature_mask::VIRTUAL_KEYBOARD, 0);
    assert_ne!(info.available_features & feature_mask::VIRTUAL_MOUSE, 0);
    assert_ne!(info.available_features & feature_mask::VIRTUAL_TOUCHPAD, 0);
}

#[test]
fn vhid_wire_requests_round_trip() {
    let simple = VhidSimpleRequest::new();
    assert_eq!(
        VhidSimpleRequest::from_bytes(&simple.to_bytes()),
        Some(simple)
    );
    let key = VhidKeyboardSubmitRequest::key(0x04, true);
    assert_eq!(
        VhidKeyboardSubmitRequest::from_bytes(&key.to_bytes()),
        Some(key)
    );
    let mouse = VhidMouseSubmitRequest::relative(-15, 42);
    assert_eq!(
        VhidMouseSubmitRequest::from_bytes(&mouse.to_bytes()),
        Some(mouse)
    );
    let open_tp = VhidOpenTouchpadRequest::new(120, 80);
    assert_eq!(
        VhidOpenTouchpadRequest::from_bytes(&open_tp.to_bytes()),
        Some(open_tp)
    );
    let tp_req = VhidTouchpadSubmitRequest::release_all(1234);
    assert_eq!(
        VhidTouchpadSubmitRequest::from_bytes(&tp_req.to_bytes()),
        Some(tp_req)
    );
    let status = VhidTouchpadStatusResponse {
        header: crate::protocol::RequestHeader::new(VhidTouchpadStatusResponse::WIRE_SIZE as u32),
        input_mode: 3,
        surface: 1,
        buttons: 1,
        active: 1,
        early_contacts: 7,
    };
    assert_eq!(
        VhidTouchpadStatusResponse::from_bytes(&status.to_bytes()),
        Some(status)
    );
}

#[test]
fn keyboard_mouse_and_touchpad_descriptors_parse_cleanly() {
    // Keyboard: 2 TLCs (Keyboard + Consumer), 232-bit input + 8-bit LED output + 8-bit consumer input.
    let (kb_reports, kb_n, kb_tlc) = walk_hid_descriptor(KEYBOARD_REPORT_DESCRIPTOR);
    assert_eq!(kb_tlc, 2);
    let r1 = find_report(&kb_reports[..kb_n], KEYBOARD_REPORT_ID);
    assert_eq!(r1.input_bits, 232);
    assert_eq!(r1.output_bits, 8);
    let r2 = find_report(&kb_reports[..kb_n], CONSUMER_REPORT_ID);
    assert_eq!(r2.input_bits, 8);

    // Mouse: 2 TLCs (Relative + Absolute), 56-bit relative + 40-bit absolute + 8-bit multiplier feature.
    let (m_reports, m_n, m_tlc) = walk_hid_descriptor(MOUSE_REPORT_DESCRIPTOR);
    assert_eq!(m_tlc, 2);
    let m1 = find_report(&m_reports[..m_n], MOUSE_RELATIVE_REPORT_ID);
    assert_eq!(m1.input_bits, 56);
    let m2 = find_report(&m_reports[..m_n], MOUSE_ABSOLUTE_REPORT_ID);
    assert_eq!(m2.input_bits, 40);
    let m3 = find_report(&m_reports[..m_n], MOUSE_MULTIPLIER_FEATURE_ID);
    assert_eq!(m3.feature_bits, 8);

    // Precision Touchpad: 2 TLCs (Touch Pad + Device Configuration), fixed 426-byte descriptor.
    let ptp = ptp_report_descriptor(120, 80);
    assert_eq!(ptp.len(), PTP_DESCRIPTOR_LEN);
    let (p_reports, p_n, p_tlc) = walk_hid_descriptor(&ptp);
    assert_eq!(p_tlc, 2);
    let p4 = find_report(&p_reports[..p_n], PTP_TOUCH_ID);
    assert_eq!(p4.input_bits, (PTP_TOUCH_REPORT_BYTES - 1) * 8);
    assert_eq!(
        find_report(&p_reports[..p_n], PTP_INPUT_MODE_ID).feature_bits,
        8
    );
    assert_eq!(
        find_report(&p_reports[..p_n], PTP_CAPABILITIES_ID).feature_bits,
        8
    );
    assert_eq!(
        find_report(&p_reports[..p_n], PTP_CERTIFICATION_ID).feature_bits,
        256 * 8
    );
    assert_eq!(
        find_report(&p_reports[..p_n], PTP_FUNCTION_SWITCH_ID).feature_bits,
        8
    );
}

fn activate(state: &mut DeviceState, owner: usize, kind: VhidKind, handle: usize) {
    state.powered = true;
    let dims = (kind == VhidKind::Touchpad).then(|| VhidOpenTouchpadRequest::new(105, 70));
    state.vhid_begin_open(owner, kind, dims).unwrap();
    state.vhid_publish(kind, handle);
    assert!(state.vhid_commit_start(kind, owner, true));
    assert!(state.vhid_on_ready(kind).is_none());
}

#[test]
fn keyboard_nkro_modifiers_consumer_leds_and_disconnect_release() {
    let mut state = DeviceState::new();
    activate(&mut state, 10, VhidKind::Keyboard, 0x1001);

    // Press Left Ctrl (0xE0) + A (0x04) simultaneously.
    let sub1 = state
        .vhid_submit_keyboard(10, &VhidKeyboardSubmitRequest::key(0xE0, true))
        .unwrap()
        .unwrap();
    assert_eq!(sub1.report_id, KEYBOARD_REPORT_ID);
    assert_eq!(sub1.length as usize, vhid_input::KEYBOARD_REPORT_BYTES);
    assert_eq!(
        state.vhid.keyboard.hdr.queue.in_flight.data[1 + (0xE0 / 8)],
        1
    );
    state.vhid_submit_finish(VhidKind::Keyboard, 0x1001, true, false);

    // While VHF isn't ready yet, press A -> queued, released on next ready.
    assert!(
        state
            .vhid_submit_keyboard(10, &VhidKeyboardSubmitRequest::key(0x04, true))
            .unwrap()
            .is_none()
    );
    let sub2 = state.vhid_on_ready(VhidKind::Keyboard).unwrap();
    assert_eq!(sub2.report_id, KEYBOARD_REPORT_ID);
    assert_eq!(state.vhid.keyboard.hdr.queue.in_flight.data[1], 1 << 4);
    assert_eq!(
        state.vhid.keyboard.hdr.queue.in_flight.data[1 + (0xE0 / 8)],
        1
    );
    state.vhid_submit_finish(VhidKind::Keyboard, 0x1001, true, false);
    assert!(state.vhid_on_ready(VhidKind::Keyboard).is_none());

    // Consumer Mute press.
    let sub3 = state
        .vhid_submit_keyboard(10, &VhidKeyboardSubmitRequest::consumer(0x00E2, true))
        .unwrap()
        .unwrap();
    assert_eq!(sub3.report_id, CONSUMER_REPORT_ID);
    assert_eq!(
        state.vhid.keyboard.hdr.queue.in_flight.data[..2],
        [CONSUMER_REPORT_ID, 0x01]
    );
    state.vhid_submit_finish(VhidKind::Keyboard, 0x1001, true, false);
    assert!(state.vhid_on_ready(VhidKind::Keyboard).is_none());

    // LED output report accepted.
    assert_eq!(
        state.vhid_on_write_report(
            VhidKind::Keyboard,
            KEYBOARD_REPORT_ID,
            &[KEYBOARD_REPORT_ID, 0x03]
        ),
        DriverStatus::Success
    );
    assert_eq!(state.vhid.keyboard.leds, 0x03);

    // Explicit RELEASE_ALL emits neutral reports for both keyboard and consumer collections.
    let rel1 = state
        .vhid_submit_keyboard(10, &VhidKeyboardSubmitRequest::release_all())
        .unwrap()
        .unwrap();
    assert_eq!(rel1.report_id, KEYBOARD_REPORT_ID);
    assert!(
        state.vhid.keyboard.hdr.queue.in_flight.data[1..30]
            .iter()
            .all(|&b| b == 0)
    );
    state.vhid_submit_finish(VhidKind::Keyboard, 0x1001, true, false);
    let rel2 = state.vhid_on_ready(VhidKind::Keyboard).unwrap();
    assert_eq!(rel2.report_id, CONSUMER_REPORT_ID);
    assert_eq!(
        state.vhid.keyboard.hdr.queue.in_flight.data[..2],
        [CONSUMER_REPORT_ID, 0]
    );
    state.vhid_submit_finish(VhidKind::Keyboard, 0x1001, true, false);
    assert!(!state.vhid.keyboard.any_held());

    // Press another key then simulate abrupt handle close (file cleanup): keys must clear and handle returned for VhfDelete.
    assert!(state.vhid_on_ready(VhidKind::Keyboard).is_none());
    let _ = state
        .vhid_submit_keyboard(10, &VhidKeyboardSubmitRequest::key(0x05, true))
        .unwrap();
    state.vhid_submit_finish(VhidKind::Keyboard, 0x1001, true, false);
    assert!(state.vhid.keyboard.any_held());
    let handle = state.vhid_begin_close_owned(10, VhidKind::Keyboard);
    assert_eq!(handle, Some(0x1001));
    assert!(!state.vhid.keyboard.any_held());
    state.vhid_finish_close_owned(VhidKind::Keyboard, 10);
    assert_eq!(state.vhid.keyboard.hdr.state, SlotState::Empty);
}

#[test]
fn failed_write_retires_the_child_so_the_next_open_recreates_it() {
    let mut state = DeviceState::new();
    activate(&mut state, 10, VhidKind::Keyboard, 0x1001);
    let _sub = state
        .vhid_submit_keyboard(10, &VhidKeyboardSubmitRequest::key(0x04, true))
        .unwrap()
        .unwrap();
    // Immediate IOCTL write failure transitions the slot to Stopping without deferring to
    // `retired_vhf` and without prematurely resetting to Empty before `VhfDelete` completes.
    assert_eq!(
        state.vhid_submit_finish(VhidKind::Keyboard, 0x1001, false, false),
        Some(0x1001)
    );
    assert_eq!(state.vhid.keyboard.hdr.state, SlotState::Stopping);
    assert_eq!(state.vhid.keyboard.hdr.vhf, None);
    assert_eq!(state.vhid.keyboard.hdr.retired_vhf, None);
    assert_eq!(state.vhid.keyboard.hdr.submits_in_flight, 0);
    assert_eq!(state.vhid_take_retired(), [None, None, None]);
    // The next submit errors (the host falls back to SendInput) ...
    assert_eq!(
        state.vhid_submit_keyboard(10, &VhidKeyboardSubmitRequest::key(0x04, true)),
        Err(DriverStatus::DeviceNotReady)
    );
    // ... concurrent open/close must NOT reuse the static InstanceID or reset Stopping early ...
    assert_eq!(
        state
            .vhid_begin_open(11, VhidKind::Keyboard, None)
            .unwrap_err(),
        DriverStatus::DeviceBusy
    );
    assert_eq!(state.vhid_begin_close_owned(10, VhidKind::Keyboard), None);
    assert_eq!(state.vhid.keyboard.hdr.state, SlotState::Stopping);
    // ... and only after `VhfDelete` returns does `vhid_finish_retire` allow recreating it.
    state.vhid_finish_retire(VhidKind::Keyboard);
    assert_eq!(state.vhid.keyboard.hdr.state, SlotState::Empty);
    assert!(state.vhid_begin_open(11, VhidKind::Keyboard, None).is_ok());
}

#[test]
fn deferred_failed_write_keeps_slot_stopping_until_drain_finishes() {
    let mut state = DeviceState::new();
    activate(&mut state, 10, VhidKind::Mouse, 0x2002);
    let _sub = state
        .vhid_submit_mouse(10, &VhidMouseSubmitRequest::relative(4, -2))
        .unwrap()
        .unwrap();
    // Simulate a second in-flight submit counter to verify Stopping never zeroes `submits_in_flight`.
    state.vhid.mouse.hdr.submits_in_flight = 2;

    // Failed write on EvtVhfReady path records deferred deletion under `state_lock`.
    assert_eq!(
        state.vhid_submit_finish(VhidKind::Mouse, 0x2002, false, true),
        Some(0x2002)
    );
    assert_eq!(state.vhid.mouse.hdr.state, SlotState::Stopping);
    assert_eq!(state.vhid.mouse.hdr.vhf, None);
    assert_eq!(state.vhid.mouse.hdr.retired_vhf, Some(0x2002));
    assert_eq!(state.vhid.mouse.hdr.submits_in_flight, 1);
    assert_eq!(
        state
            .vhid_begin_open(11, VhidKind::Mouse, None)
            .unwrap_err(),
        DriverStatus::DeviceBusy
    );

    // Taking the deferred handle for PASSIVE-level VhfDelete leaves the slot in Stopping until delete finishes.
    assert_eq!(state.vhid_take_retired(), [None, Some(0x2002), None]);
    assert_eq!(state.vhid.mouse.hdr.state, SlotState::Stopping);
    assert_eq!(
        state
            .vhid_begin_open(11, VhidKind::Mouse, None)
            .unwrap_err(),
        DriverStatus::DeviceBusy
    );

    // Concurrent power-down skips Stopping slots and finish_power_down preserves Empty after retire completes.
    let pwr = state.vhid_begin_power_down();
    assert_eq!(pwr, [None, None, None]);
    state.vhid_finish_retire(VhidKind::Mouse);
    assert_eq!(state.vhid.mouse.hdr.state, SlotState::Empty);
    state.vhid_finish_power_down(&pwr);
    assert_eq!(state.vhid.mouse.hdr.state, SlotState::Empty);
    assert!(state.vhid_begin_open(11, VhidKind::Mouse, None).is_ok());
}

#[test]
fn mouse_coalescing_multiplier_absolute_and_cursor_wake() {
    let mut state = DeviceState::new();
    activate(&mut state, 20, VhidKind::Mouse, 0x2002);

    // First motion submits immediately; next two coalesce into one queued report while in-flight.
    let s1 = state
        .vhid_submit_mouse(20, &VhidMouseSubmitRequest::relative(5, -3))
        .unwrap()
        .unwrap();
    assert_eq!(s1.report_id, MOUSE_RELATIVE_REPORT_ID);
    assert_eq!(
        &state.vhid.mouse.hdr.queue.in_flight.data[..8],
        &[1, 0, 5, 0, 0xFD, 0xFF, 0, 0]
    );
    state.vhid_submit_finish(VhidKind::Mouse, 0x2002, true, false);

    assert!(
        state
            .vhid_submit_mouse(20, &VhidMouseSubmitRequest::relative(10, 4))
            .unwrap()
            .is_none()
    );
    assert!(
        state
            .vhid_submit_mouse(20, &VhidMouseSubmitRequest::relative(2, -1))
            .unwrap()
            .is_none()
    );
    let s2 = state.vhid_on_ready(VhidKind::Mouse).unwrap();
    assert_eq!(s2.report_id, MOUSE_RELATIVE_REPORT_ID);
    assert_eq!(
        &state.vhid.mouse.hdr.queue.in_flight.data[..8],
        &[1, 0, 12, 0, 3, 0, 0, 0]
    );
    state.vhid_submit_finish(VhidKind::Mouse, 0x2002, true, false);
    assert!(state.vhid_on_ready(VhidKind::Mouse).is_none());

    // Resolution multiplier feature report enables 8x smooth scrolling (15 delta = 1 step).
    assert_eq!(
        state.vhid_on_set_feature(VhidKind::Mouse, MOUSE_MULTIPLIER_FEATURE_ID, &[3, 0b0101]),
        DriverStatus::Success
    );
    let mut feat = [0u8; 4];
    assert_eq!(
        state
            .vhid_on_get_feature(VhidKind::Mouse, MOUSE_MULTIPLIER_FEATURE_ID, &mut feat)
            .unwrap(),
        2
    );
    assert_eq!(&feat[..2], &[3, 0b0101]);

    let sw = state
        .vhid_submit_mouse(20, &VhidMouseSubmitRequest::scroll(15, false))
        .unwrap()
        .unwrap();
    assert_eq!(sw.report_id, MOUSE_RELATIVE_REPORT_ID);
    assert_eq!(state.vhid.mouse.hdr.queue.in_flight.data[6], 1);
    state.vhid_submit_finish(VhidKind::Mouse, 0x2002, true, false);
    assert!(state.vhid_on_ready(VhidKind::Mouse).is_none());

    // Absolute report.
    let sa = state
        .vhid_submit_mouse(20, &VhidMouseSubmitRequest::absolute(16384, 8192))
        .unwrap()
        .unwrap();
    assert_eq!(sa.report_id, MOUSE_ABSOLUTE_REPORT_ID);
    assert_eq!(
        &state.vhid.mouse.hdr.queue.in_flight.data[..6],
        &[2, 0, 0x00, 0x40, 0x00, 0x20]
    );
    state.vhid_submit_finish(VhidKind::Mouse, 0x2002, true, false);
    assert!(state.vhid_on_ready(VhidKind::Mouse).is_none());

    // Cursor wake MUST queue two distinct, non-coalesced (+1, 0) and (-1, 0) reports.
    let w1 = state
        .vhid_submit_mouse(20, &VhidMouseSubmitRequest::wake_cursor())
        .unwrap()
        .unwrap();
    assert_eq!(w1.report_id, MOUSE_RELATIVE_REPORT_ID);
    assert_eq!(
        i16::from_le_bytes([
            state.vhid.mouse.hdr.queue.in_flight.data[2],
            state.vhid.mouse.hdr.queue.in_flight.data[3]
        ]),
        1
    );
    state.vhid_submit_finish(VhidKind::Mouse, 0x2002, true, false);
    let w2 = state.vhid_on_ready(VhidKind::Mouse).unwrap();
    assert_eq!(w2.report_id, MOUSE_RELATIVE_REPORT_ID);
    assert_eq!(
        i16::from_le_bytes([
            state.vhid.mouse.hdr.queue.in_flight.data[2],
            state.vhid.mouse.hdr.queue.in_flight.data[3]
        ]),
        -1
    );
    state.vhid_submit_finish(VhidKind::Mouse, 0x2002, true, false);
}

#[test]
fn precision_touchpad_feature_handshake_and_contact_lifecycle() {
    let mut state = DeviceState::new();
    activate(&mut state, 30, VhidKind::Touchpad, 0x3003);

    // Capabilities feature report (5 max contacts, clickpad type 0).
    let mut cap = [0u8; 4];
    assert_eq!(
        state
            .vhid_on_get_feature(VhidKind::Touchpad, PTP_CAPABILITIES_ID, &mut cap)
            .unwrap(),
        2
    );
    assert_eq!(&cap[..2], &[PTP_CAPABILITIES_ID, 5]);

    // Certification blob feature report (257 bytes).
    let mut cert = [0u8; 257];
    assert_eq!(
        state
            .vhid_on_get_feature(VhidKind::Touchpad, PTP_CERTIFICATION_ID, &mut cert)
            .unwrap(),
        257
    );
    assert_eq!(cert[0], PTP_CERTIFICATION_ID);
    assert_eq!(&cert[1..], &PTP_CERTIFICATION_BLOB);

    // Before Windows sets input_mode=3, contacts count as early_contacts and don't submit.
    let mut down = VhidTouchpadSubmitRequest {
        header: crate::protocol::RequestHeader::new(VhidTouchpadSubmitRequest::WIRE_SIZE as u32),
        buttons: 0,
        contact_count: 1,
        flags: 0,
        scan_time: 100,
        reserved: 0,
        contacts: [VhidTouchpadContact::default(); 5],
    };
    down.contacts[0] = VhidTouchpadContact {
        id: 42,
        event: 1,
        reserved: [0; 3],
        x: 32768,
        y: 32768,
    };
    assert!(state.vhid_submit_touchpad(30, &down).unwrap().is_none());
    assert_eq!(state.vhid_query_touchpad(30).unwrap().early_contacts, 1);

    // Windows switches to PTP input mode 3.
    assert_eq!(
        state.vhid_on_set_feature(
            VhidKind::Touchpad,
            PTP_INPUT_MODE_ID,
            &[PTP_INPUT_MODE_ID, PTP_INPUT_MODE_TOUCHPAD]
        ),
        DriverStatus::Success
    );
    assert_eq!(state.vhid_query_touchpad(30).unwrap().active, 1);

    // Submit finger move -> produces 30-byte Report ID 4 with 1 active contact (tip=1, confidence=1).
    down.contacts[0].event = 3;
    down.scan_time = 200;
    let t1 = state.vhid_submit_touchpad(30, &down).unwrap().unwrap();
    assert_eq!(t1.report_id, PTP_TOUCH_ID);
    assert_eq!(t1.length as usize, PTP_TOUCH_REPORT_BYTES);
    assert_eq!(state.vhid.touchpad.hdr.queue.in_flight.data[1], 0b11); // confident + tip + slot 0
    assert_eq!(state.vhid.touchpad.hdr.queue.in_flight.data[28], 1); // contact count
    state.vhid_submit_finish(VhidKind::Touchpad, 0x3003, true, false);
    assert!(state.vhid_on_ready(VhidKind::Touchpad).is_none());

    // Release all lifts the finger with tip=0, confidence=0.
    let rel = state
        .vhid_submit_touchpad(30, &VhidTouchpadSubmitRequest::release_all(200))
        .unwrap()
        .unwrap();
    assert_eq!(rel.report_id, PTP_TOUCH_ID);
    assert_eq!(state.vhid.touchpad.hdr.queue.in_flight.data[1], 0); // tip=0, confident=0, slot 0
    assert_eq!(state.vhid.touchpad.hdr.queue.in_flight.data[28], 1); // 1 lifted contact
    // Same scan_time bumped by 1 so Windows never drops duplicate timestamps.
    assert_eq!(
        u16::from_le_bytes([
            state.vhid.touchpad.hdr.queue.in_flight.data[26],
            state.vhid.touchpad.hdr.queue.in_flight.data[27]
        ]),
        201
    );
    state.vhid_submit_finish(VhidKind::Touchpad, 0x3003, true, false);

    // Function switch disables surface -> contacts suppressed.
    assert_eq!(
        state.vhid_on_set_feature(
            VhidKind::Touchpad,
            PTP_FUNCTION_SWITCH_ID,
            &[PTP_FUNCTION_SWITCH_ID, 0]
        ),
        DriverStatus::Success
    );
    assert!(state.vhid_on_ready(VhidKind::Touchpad).is_none());
    assert!(state.vhid_submit_touchpad(30, &down).unwrap().is_none());
}
