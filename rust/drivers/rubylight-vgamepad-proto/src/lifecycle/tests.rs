// Copyright (c) 2026 Chase Payne
// SPDX-License-Identifier: MIT
//
// Ported from Nonary/libvirtualgamepad driver/src/driver.cpp.
// Adapted for Rubylight by RamazanKara (https://github.com/RamazanKara/Rubylight).

//! Unit tests for the virtual gamepad lifecycle state machine and VHF router.

use super::*;
use crate::profiles::pid_ff;
use crate::protocol::{FeedbackType, SteamHapticFeedback, sc_attr_flags};

#[test]
fn lifecycle_create_power_loss_recreate_and_counters() {
    let mut dev = DeviceState::new();
    dev.powered = true;
    let owner: OwnerToken = 101;
    let stranger: OwnerToken = 202;

    // Reserved profiles fail closed.
    for bad_prof in [Profile::GenericHid, Profile::GenericPid, Profile::Xbox360] {
        let req = CreateControllerRequest::new(0, bad_prof as u16);
        assert_eq!(
            dev.check_create_preflight(owner, &req),
            Err(DriverStatus::NotSupported)
        );
    }

    // Create DualSense on slot 0.
    let req = CreateControllerRequest::new(0, Profile::DualSense as u16);
    let (_, generation) = dev.check_create_preflight(owner, &req).unwrap();
    let plan = dev.begin_create(owner, &req, generation, false).unwrap();
    assert!(plan.register_feature_callbacks);
    dev.publish_vhf(0, 0xABCD);
    assert!(dev.commit_start(0, owner, true));
    assert_eq!(dev.slots[0].state, SlotState::Active);

    // Stranger cannot touch slot 0; query_controller_info rejects stranger.
    let id_req = ControllerIdRequest::new(0);
    assert_eq!(
        dev.query_controller_info(stranger, &id_req),
        Err(DriverStatus::AccessDenied)
    );
    assert_eq!(
        dev.poll_feedback(stranger, &id_req),
        Err(DriverStatus::AccessDenied)
    );
    assert_eq!(
        dev.poll_feedback(owner, &id_req),
        Err(DriverStatus::NoMoreEntries)
    );

    // D0 exit retires handle and marks slot Lost while preserving owner.
    let retired = dev.begin_power_down();
    assert_eq!(retired[0], Some(0xABCD));
    dev.finish_power_down(&retired);
    assert_eq!(dev.slots[0].state, SlotState::Lost);
    assert!(!dev.powered);
    assert_eq!(
        dev.poll_feedback(owner, &id_req),
        Err(DriverStatus::DeviceRemoved)
    );
    assert_eq!(
        dev.check_create_preflight(owner, &req),
        Err(DriverStatus::DevicePoweredOff)
    );

    // D0 entry restores power; stranger still blocked, owner recreates.
    dev.powered = true;
    assert_eq!(
        dev.check_create_preflight(stranger, &req),
        Err(DriverStatus::DeviceBusy)
    );
    let (_, gen2) = dev.check_create_preflight(owner, &req).unwrap();
    assert!(dev.begin_create(owner, &req, gen2, false).is_ok());
    dev.publish_vhf(0, 0xBEEF);
    assert!(dev.commit_start(0, owner, true));

    // Cleanup via owner destroy.
    let vhf = dev.begin_destroy_checked(owner, 0).unwrap();
    assert_eq!(vhf, Some(0xBEEF));
    dev.finish_destroy_owned(0, owner);
    assert_eq!(dev.slots[0].state, SlotState::Empty);
    assert_eq!(
        dev.begin_destroy_checked(owner, 0),
        Err(DriverStatus::NotFound)
    );
}

#[test]
fn steam_controller_settings_haptics_and_attributes_priority() {
    let mut dev = DeviceState::new();
    dev.powered = true;
    let owner = 55;
    let req = CreateControllerRequest::new(2, Profile::SteamController as u16);
    let (_, generation) = dev.check_create_preflight(owner, &req).unwrap();
    let _ = dev.begin_create(owner, &req, generation, false).unwrap();
    dev.publish_vhf(2, 0x2222);
    assert!(dev.commit_start(2, owner, true));

    // Forwarded real hardware attributes update feature replies, fail on non-SC26.
    let mut attr = SteamControllerAttributesRequest {
        controller_id: 2,
        flags: sc_attr_flags::FIRMWARE_BUILD_TIME | sc_attr_flags::SERIALS,
        firmware_build_time: 0x1122_3344,
        ..Default::default()
    };
    attr.unit_serial[..13].copy_from_slice(b"FXA9999999999");
    assert_eq!(dev.set_sc_attributes(owner, &attr), DriverStatus::Success);

    let mut get_buf = [0u8; 64];
    let mut get_unit = [0u8; 64];
    get_unit[0] = steam_controller::FEATURES_REPORT_ID;
    get_unit[1] = steam_controller::CMD_GET_STRING_ATTRIBUTE;
    get_unit[2] = 0x15;
    get_unit[3] = steam_controller::STRING_ATTR_UNIT_SERIAL;
    assert_eq!(
        dev.on_set_feature(2, steam_controller::FEATURES_REPORT_ID, &get_unit),
        DriverStatus::Success
    );
    assert_eq!(
        dev.on_get_feature(2, steam_controller::FEATURES_REPORT_ID, &mut get_buf)
            .unwrap(),
        64
    );
    assert_eq!(&get_buf[4..17], b"FXA9999999999");

    get_unit[3] = steam_controller::STRING_ATTR_BOARD_SERIAL;
    assert_eq!(
        dev.on_set_feature(2, steam_controller::FEATURES_REPORT_ID, &get_unit),
        DriverStatus::Success
    );
    assert_eq!(
        dev.on_get_feature(2, steam_controller::FEATURES_REPORT_ID, &mut get_buf)
            .unwrap(),
        64
    );
    assert_eq!(&get_buf[4..17], b"LVGSC26BOARD0");

    // Enqueue haptic + settings; settings must drain ahead of haptic.
    let haptic = [steam_controller::HAPTIC_PULSE_ID, 1, 0, 0, 0, 0, 0, 0];
    let (st, ack_sub, _) = dev.on_write_report(2, steam_controller::HAPTIC_PULSE_ID, &haptic, 100);
    assert_eq!(st, DriverStatus::Success);
    assert!(ack_sub.is_none()); // Not ready yet -> queued as Aside in pump

    let settings = [
        steam_controller::FEATURES_REPORT_ID,
        steam_controller::CMD_SET_SETTINGS_VALUES,
        3,
        9,
        0,
        0,
    ];
    assert_eq!(
        dev.on_set_feature(2, steam_controller::FEATURES_REPORT_ID, &settings),
        DriverStatus::Success
    );

    let id_req = ControllerIdRequest::new(2);
    let ev1 = dev.poll_feedback(owner, &id_req).unwrap();
    assert_eq!(ev1.feedback_type, FeedbackType::SteamSettings as u16);
    let ev2 = dev.poll_feedback(owner, &id_req).unwrap();
    assert_eq!(ev2.feedback_type, FeedbackType::SteamHaptic as u16);
    let parsed = SteamHapticFeedback::from_bytes(&ev2.payload).unwrap();
    assert_eq!(parsed.length, 8);
}

#[test]
fn cm_instance_list_fails_closed_on_malformed_and_matches_case_insensitively() {
    assert!(matches_cm_child_instance_list(&[], "RubylightGamepad0"));
    assert!(matches_cm_child_instance_list(
        &[b'a' as u16],
        "RubylightGamepad0"
    ));
    let mut list = [0u16; 48];
    for (dst, src) in list
        .iter_mut()
        .zip("HID\\VID_054C&PID_0CE6\\0&0000&RUBYLIGHTGAMEPAD3\0\0".encode_utf16())
    {
        *dst = src;
    }
    assert!(matches_cm_child_instance_list(&list, "RubylightGamepad3"));
    assert!(!matches_cm_child_instance_list(&list, "RubylightGamepad0"));
    assert!(!matches_cm_child_instance_list(&list, "RubylightGamepad30"));
}

#[test]
fn ntstatus_codes_and_keepalive_parking_and_pid_playing_match_contract() {
    assert_eq!(DriverStatus::Success.ntstatus(), 0x0000_0000u32 as i32);
    assert!(DriverStatus::Success.is_success());
    assert_eq!(
        DriverStatus::InvalidBufferSize.ntstatus(),
        0xC000_0206u32 as i32
    );
    assert_eq!(
        DriverStatus::DevicePoweredOff.ntstatus(),
        0x8000_000Fu32 as i32
    );
    assert_eq!(DriverStatus::DeviceBusy.ntstatus(), 0x8000_0011u32 as i32);
    assert_eq!(
        DriverStatus::NoMoreEntries.ntstatus(),
        0x8000_001Au32 as i32
    );
    for non_success in [
        DriverStatus::NotSupported,
        DriverStatus::InvalidParameter,
        DriverStatus::InvalidDeviceRequest,
        DriverStatus::AccessDenied,
        DriverStatus::BufferTooSmall,
        DriverStatus::InvalidBufferSize,
        DriverStatus::DeviceNotReady,
        DriverStatus::DevicePoweredOff,
        DriverStatus::DeviceBusy,
        DriverStatus::Cancelled,
        DriverStatus::NoMoreEntries,
        DriverStatus::NotFound,
        DriverStatus::DeviceRemoved,
    ] {
        assert!(!non_success.is_success(), "{non_success:?}");
    }

    // Steam Controller parks when nobody reads, unparks once on ready, and clears on destroy.
    let mut dev = DeviceState::new();
    dev.powered = true;
    let owner = 99;
    let create = CreateControllerRequest::new(0, Profile::SteamController as u16);
    let (_, gen_num) = dev.check_create_preflight(owner, &create).unwrap();
    let _ = dev.begin_create(owner, &create, gen_num, false).unwrap();
    dev.publish_vhf(0, 0xCAFE);
    assert!(dev.commit_start(0, owner, true));

    let input = InputStateRequest {
        controller_id: 0,
        ..Default::default()
    };
    let (pending, start) = dev.submit_input_state(owner, &input, 10_000, true).unwrap();
    assert!(pending.is_none());
    assert!(start);
    assert!(dev.sc26_timer_running);

    let (_, count, any_active, any_ready) = dev.sc26_keepalive_collect(20_000);
    assert_eq!(count, 0);
    assert!(any_active);
    assert!(!any_ready);
    assert!(dev.sc26_timer_parked);

    let (ready_pending, unpark) = dev.on_vhf_ready_for_next_report(0, 21_000);
    assert!(ready_pending.is_some());
    assert!(unpark);
    assert!(!dev.sc26_timer_parked);

    let (_, unpark_again) = dev.on_vhf_ready_for_next_report(0, 22_000);
    assert!(!unpark_again);

    assert!(!dev.any_pid_playing());
    dev.slots[0].force_feedback = true;
    assert!(dev.slots[0].pid.create_new_effect(&[
        pid_ff::PID_CREATE_NEW_EFFECT_REPORT_ID,
        1,
        0,
        0
    ]));
    assert!(
        dev.slots[0]
            .pid
            .effect_operation(&[pid_ff::PID_EFFECT_OPERATION_REPORT_ID, 1, 1, 1])
    );
    assert!(dev.any_pid_playing());
    dev.stopping = true;
    assert!(!dev.any_pid_playing());

    // Global `fill_query_info` aggregates per-slot feedback counters cleanly with saturation.
    let mut counter_dev = DeviceState::new();
    for _ in 0..(crate::steam_haptic_queue::HAPTIC_QUEUE_CAPACITY + 2) {
        counter_dev.slots[0]
            .haptic_queue
            .enqueue(crate::protocol::FeedbackEvent::default());
    }
    counter_dev.slots[1].sc26.features.unknown_commands = 3;
    let info = counter_dev.fill_query_info();
    assert_eq!(info.counters.haptic_evicted, 2);
    assert_eq!(info.counters.unknown_commands, 3);

    // Failed VHF submit restores pump readiness; SC26 battery while busy is queued as Aside.
    let mut pump_dev = DeviceState::new();
    pump_dev.powered = true;
    let (_, sc_gen) = pump_dev.check_create_preflight(owner, &create).unwrap();
    let _ = pump_dev
        .begin_create(owner, &create, sc_gen, false)
        .unwrap();
    pump_dev.publish_vhf(0, 0xCAFE);
    assert!(pump_dev.commit_start(0, owner, true));
    let (_, _) = pump_dev.on_vhf_ready_for_next_report(0, 1_000);
    let (submitted, _) = pump_dev
        .submit_input_state(owner, &input, 2_000, true)
        .unwrap();
    assert!(submitted.is_some());
    assert!(!pump_dev.slots[0].pump.ready());
    pump_dev.submit_finish(0, false);
    assert!(pump_dev.slots[0].pump.ready());

    // Mark pump not ready with an in-flight input, then submit battery state: delivers on ready.
    let (next_in, _) = pump_dev
        .submit_input_state(owner, &input, 3_000, true)
        .unwrap();
    assert!(next_in.is_some());
    pump_dev.submit_finish(0, true);
    assert!(!pump_dev.slots[0].pump.ready());
    let bat = crate::protocol::BatteryStateRequest {
        controller_id: 0,
        percent: 75,
        flags: crate::protocol::BatteryState::Discharging as u8,
        ..Default::default()
    };
    let immediate = pump_dev.submit_battery_state(owner, &bat, 4_000).unwrap();
    assert!(immediate.is_none());
    let (bat_pending, _) = pump_dev.on_vhf_ready_for_next_report(0, 5_000);
    assert_eq!(
        bat_pending.unwrap().report_id,
        crate::profiles::steam_controller::BATTERY_REPORT_ID
    );
}

#[test]
fn lifecycle_guards_reject_unpowered_out_of_range_and_unowned_commit_and_clamped_feedback() {
    let mut dev = DeviceState::new();
    dev.powered = true;
    let owner = 11;
    let other = 22;
    let create = CreateControllerRequest::new(0, Profile::DualSense as u16);
    let (_, g) = dev.check_create_preflight(owner, &create).unwrap();
    let _ = dev.begin_create(owner, &create, g, false).unwrap();
    dev.publish_vhf(0, 0xA11CE);
    assert!(dev.commit_start(0, owner, true));

    // Unowned or already-active commit_start must not clobber the active slot.
    assert!(!dev.commit_start(0, other, false));
    assert!(!dev.commit_start(0, owner, false));
    assert_eq!(dev.slots[0].state, SlotState::Active);
    assert_eq!(dev.slots[0].vhf, Some(0xA11CE));

    // Out-of-range controller_id never panics across DeviceState VHF/pump APIs.
    let bad = MAX_CONTROLLERS + 5;
    assert!(!dev.commit_start(bad, owner, true));
    assert_eq!(
        dev.pump_enqueue_and_take(bad, None, 0, false),
        Err(DriverStatus::InvalidParameter)
    );
    assert_eq!(dev.on_vhf_ready_for_next_report(bad, 0), (None, false));
    let mut buf = [0u8; 64];
    assert_eq!(
        dev.on_get_input_report(bad, 0, &mut buf, 0),
        Err(DriverStatus::InvalidParameter)
    );
    assert_eq!(
        dev.on_get_feature(bad, 0x05, &mut buf),
        Err(DriverStatus::InvalidParameter)
    );
    assert_eq!(
        dev.on_set_feature(bad, 0x08, &buf),
        DriverStatus::InvalidParameter
    );
    assert_eq!(
        dev.on_write_report(bad, 0x02, &buf, 0),
        (DriverStatus::InvalidParameter, None, false)
    );

    // PlayStation on_get_feature distinguishes short buffers from unknown IDs.
    let mut short = [0u8; 4];
    assert_eq!(
        dev.on_get_feature(0, dualsense::FEATURE_CALIBRATION_ID, &mut short),
        Err(DriverStatus::BufferTooSmall)
    );
    assert_eq!(
        dev.on_get_feature(0, 0xFE, &mut short),
        Err(DriverStatus::InvalidDeviceRequest)
    );

    // Unpowered submit_input_state rejects without mutating slot state.
    dev.powered = false;
    let input = InputStateRequest {
        controller_id: 0,
        buttons: 0x1234,
        ..Default::default()
    };
    assert_eq!(
        dev.submit_input_state(owner, &input, 100, true),
        Err(DriverStatus::DeviceNotReady)
    );
    assert!(!dev.slots[0].have_last_input);

    // FeedbackEvent::new clamps payload_size to the 32-byte wire payload capacity.
    let oversized = [0xABu8; 64];
    let ev = FeedbackEvent::new(
        0,
        crate::protocol::FeedbackType::RawOutputReport,
        &oversized,
    );
    assert_eq!(ev.payload_size, 32);
    assert_eq!(ev.payload, [0xABu8; 32]);

    // PID envelope fade with huge elapsed_ms after shortening duration_ms does not overflow or invert.
    let mut pid = pid_ff::PidEngine::new();
    assert!(pid.create_new_effect(&[pid_ff::PID_CREATE_NEW_EFFECT_REPORT_ID, 1, 0, 0]));
    let mut se = [0u8; 16];
    se[0] = pid_ff::PID_SET_EFFECT_REPORT_ID;
    se[1] = 1;
    se[2] = pid_ff::PidEffectType::ConstantForce as u8;
    se[9] = 255;
    assert!(pid.set_effect(&se));
    let mut env = [0u8; 10];
    env[0] = pid_ff::PID_SET_ENVELOPE_REPORT_ID;
    env[1] = 1;
    env[8..10].copy_from_slice(&1u16.to_le_bytes()); // fade_ms = 1, fade_level = 0
    assert!(pid.set_envelope(&env));
    let mut cf = [0u8; 4];
    cf[0] = pid_ff::PID_SET_CONSTANT_FORCE_REPORT_ID;
    cf[1] = 1;
    cf[2..4].copy_from_slice(&(pid_ff::PID_NOMINAL_MAX as i16).to_le_bytes());
    assert!(pid.set_constant_force(&cf));
    assert!(pid.effect_operation(&[pid_ff::PID_EFFECT_OPERATION_REPORT_ID, 1, 1, 1]));
    pid.advance(240_000);
    se[3..5].copy_from_slice(&100u16.to_le_bytes());
    assert!(pid.set_effect(&se));
    assert_eq!(pid.rumble().low_frequency, 0);
}

#[test]
fn joycon_left_and_right_lifecycle_identity_input_motion_and_battery() {
    use crate::profiles::switch_pro;
    use crate::protocol::{
        BatteryState, BatteryStateRequest, MotionKind, MotionStateRequest, button_mask,
    };

    let mut dev = DeviceState::new();
    dev.powered = true;
    let owner: OwnerToken = 77;

    // Create Joy-Con (R) on slot 0 and Joy-Con (L) on slot 1.
    for (slot, profile, expected_pid, expected_type) in [
        (
            0u32,
            Profile::SwitchJoyConRight,
            switch_pro::JOYCON_RIGHT_PRODUCT_ID,
            0x02u8,
        ),
        (
            1u32,
            Profile::SwitchJoyConLeft,
            switch_pro::JOYCON_LEFT_PRODUCT_ID,
            0x01u8,
        ),
    ] {
        let req = CreateControllerRequest::new(slot, profile as u16);
        let (_, generation) = dev.check_create_preflight(owner, &req).unwrap();
        let plan = dev.begin_create(owner, &req, generation, false).unwrap();
        assert_eq!(plan.profile.product_id, expected_pid);
        assert_eq!(plan.profile.vendor_id, switch_pro::VENDOR_ID);
        dev.publish_vhf(slot, 0x1000 + slot as usize);
        assert!(dev.commit_start(slot, owner, true));
        let (_, _) = dev.on_vhf_ready_for_next_report(slot, 1_000);

        // USB status handshake (0x80 0x01) reports Joy-Con L/R device type.
        let (st, usb_reply, _) = dev.on_write_report(
            slot,
            switch_pro::USB_COMMAND_ID,
            &[switch_pro::USB_COMMAND_ID, switch_pro::USB_REQUEST_STATUS],
            2_000,
        );
        assert_eq!(st, DriverStatus::Success);
        let usb_pkt = usb_reply.expect("USB status reply");
        assert_eq!(usb_pkt.report_id, switch_pro::USB_REPLY_ID);
        let usb_status = dev.slots[slot as usize].pump.in_flight.data;
        assert_eq!(usb_status[3], expected_type);
        let (_, _) = dev.on_vhf_ready_for_next_report(slot, 2_250);

        // Device info subcommand (0x02) reports big-endian MAC matching the reversed USB MAC.
        let mut info_cmd = [0u8; 64];
        info_cmd[0] = switch_pro::RUMBLE_SUBCOMMAND_ID;
        info_cmd[10] = switch_pro::SUB_REQUEST_DEVICE_INFO;
        let (st, info_reply, _) =
            dev.on_write_report(slot, switch_pro::RUMBLE_SUBCOMMAND_ID, &info_cmd, 2_400);
        assert_eq!(st, DriverStatus::Success);
        assert_eq!(
            info_reply.unwrap().report_id,
            switch_pro::SUBCOMMAND_REPLY_ID
        );
        let info_data = dev.slots[slot as usize].pump.in_flight.data;
        assert_eq!(info_data[17], expected_type);
        let mut reversed_bt_mac = [0u8; 6];
        reversed_bt_mac.copy_from_slice(&info_data[19..25]);
        reversed_bt_mac.reverse();
        assert_eq!(&usb_status[4..10], &reversed_bt_mac);
        let (_, _) = dev.on_vhf_ready_for_next_report(slot, 2_500);

        // Enable IMU via subcommand 0x40.
        let mut enable_imu = [0u8; 64];
        enable_imu[0] = switch_pro::RUMBLE_SUBCOMMAND_ID;
        enable_imu[10] = switch_pro::SUB_ENABLE_IMU;
        enable_imu[11] = 1;
        let (st, ack, _) =
            dev.on_write_report(slot, switch_pro::RUMBLE_SUBCOMMAND_ID, &enable_imu, 3_000);
        assert_eq!(st, DriverStatus::Success);
        assert_eq!(ack.unwrap().report_id, switch_pro::SUBCOMMAND_REPLY_ID);
        let (_, _) = dev.on_vhf_ready_for_next_report(slot, 3_500);
    }

    // Battery + motion + R/ZR/SL/SR input on Joy-Con (R).
    let bat_r = BatteryStateRequest {
        controller_id: 0,
        percent: 75,
        flags: BatteryState::Discharging as u8,
        ..Default::default()
    };
    let _ = dev.submit_battery_state(owner, &bat_r, 4_000).unwrap();
    let (_, _) = dev.on_vhf_ready_for_next_report(0, 4_100);

    let accel_r = MotionStateRequest {
        controller_id: 0,
        motion_type: MotionKind::Accelerometer as u8,
        x_milli: 0,
        y_milli: 9807,
        z_milli: 0,
        ..Default::default()
    };
    let _ = dev
        .submit_motion_state(owner, &accel_r, 4_200, false)
        .unwrap();
    let (_, _) = dev.on_vhf_ready_for_next_report(0, 4_300);

    let input_r = InputStateRequest {
        controller_id: 0,
        buttons: button_mask::RIGHT_SHOULDER | button_mask::PADDLE_1 | button_mask::PADDLE_3,
        right_trigger: 255,
        ..Default::default()
    };
    let (pending_r, _) = dev
        .submit_input_state(owner, &input_r, 4_400, true)
        .unwrap();
    let pkt_r = pending_r.expect("Joy-Con R input report");
    assert_eq!(pkt_r.report_id, switch_pro::INPUT_REPORT_ID);
    let data_r = dev.slots[0].pump.in_flight.data;
    assert_eq!(data_r[3] & 0xF0, 0xF0); // SR | SL | R | ZR
    // Right Joy-Con upright +1g accel encodes as raw Z = -4096 in IMU sample 0.
    assert_eq!(i16::from_le_bytes([data_r[17], data_r[18]]), -4096);

    // Motion + L/ZL/SL/SR input on Joy-Con (L).
    let accel_l = MotionStateRequest {
        controller_id: 1,
        motion_type: MotionKind::Accelerometer as u8,
        x_milli: 0,
        y_milli: 9807,
        z_milli: 0,
        ..Default::default()
    };
    let _ = dev
        .submit_motion_state(owner, &accel_l, 4_500, false)
        .unwrap();
    let (_, _) = dev.on_vhf_ready_for_next_report(1, 4_600);

    let input_l = InputStateRequest {
        controller_id: 1,
        buttons: button_mask::LEFT_SHOULDER | button_mask::PADDLE_2 | button_mask::PADDLE_4,
        left_trigger: 255,
        ..Default::default()
    };
    let (pending_l, _) = dev
        .submit_input_state(owner, &input_l, 4_700, true)
        .unwrap();
    let pkt_l = pending_l.expect("Joy-Con L input report");
    assert_eq!(pkt_l.report_id, switch_pro::INPUT_REPORT_ID);
    let data_l = dev.slots[1].pump.in_flight.data;
    assert_eq!(data_l[5] & 0xF0, 0xF0); // SR | SL | L | ZL
    // Left Joy-Con upright +1g accel encodes as raw Z = +4096 in IMU sample 0.
    assert_eq!(i16::from_le_bytes([data_l[17], data_l[18]]), 4096);
}
