use super::*;

#[test]
fn controller_audio_separates_speaker_and_haptics_and_gates_microphone() {
    let mut pad = DualSense::new(0, 2);
    pad.capabilities(haptics::CAPABILITY);
    pad.audio(controller_audio::CONTROL, &[1, 1, 2, 0, 7, 0, 0, 0]);
    assert_eq!(pad.input_report()[54], 9);
    let data = [1, 2, 3, 4, 5, 6, 7, 8].repeat(48);
    // Drain as of before the frames were made: a loaded test machine must
    // not age them past the queues' 20 ms limit.
    let start = Instant::now();
    for _ in 0..5 {
        pad.iso(1, false, &data, data.len()).unwrap();
    }
    let speaker: Vec<_> = pad.speaker.drain(start).collect();
    let pcm: Vec<_> = pad.pcm.drain(start).collect();
    assert_eq!(speaker[0].samples, [1, 2, 3, 4].repeat(240));
    assert_eq!(pcm[0].samples, [5, 6, 7, 8].repeat(240));
    let mic = haptics::Frame {
        id: 2,
        sequence: 1,
        created: Instant::now(),
        samples: vec![9; 192],
    }
    .payload()
    .unwrap();
    pad.audio(controller_audio::MICROPHONE, &mic);
    assert_eq!(pad.iso(2, true, &[], 196), Some(vec![9; 192]));
    pad.audio(controller_audio::CONTROL, &[1, 1, 2, 0, 15, 0, 0, 0]);
    pad.audio(controller_audio::MICROPHONE, &mic);
    assert_eq!(pad.iso(2, true, &[], 196), Some(vec![0; 192]));
    pad.suspend_audio();
    pad.audio(controller_audio::MICROPHONE, &mic);
    assert_eq!(pad.iso(2, true, &[], 196), Some(vec![0; 192]));
}

#[test]
fn reconnect_replays_persistent_effects_and_audio_controls() {
    let mut pad = DualSense::new(0, 0);
    let mut report = [0; 48];
    report[0] = 2;
    report[1] = 0x28;
    report[6] = 61;
    report[22] = 1;
    pad.output(3, &report);
    pad.take_feedback();
    pad.suspend_audio();
    pad.capabilities(haptics::CAPABILITY);
    pad.audio(controller_audio::CONTROL, &[1, 1, 0, 0, 1, 0, 0, 0]);
    let feedback = pad.take_feedback();
    assert!(
        feedback
            .iter()
            .any(|(kind, p)| *kind == 0x5503 && p[..2] == [8, 1])
    );
    assert!(
        feedback
            .iter()
            .any(|(kind, p)| *kind == controller_audio::CONTROL && p[7] == 61)
    );
}

fn request(ty: u8, request: u8, value: u16, index: u16, length: u16) -> Setup {
    Setup {
        request_type: ty,
        request,
        value,
        index,
        length,
    }
}
#[test]
fn composite_enumeration_exposes_native_usb_features_and_fixed_audio() {
    let mut pad = DualSense::new(3, 1);
    assert_eq!(pad.describe().speed, 3);
    let config = pad.control(&request(0x80, 6, 0x0200, 0, 255), &[]).unwrap();
    assert_eq!(
        config.len(),
        u16::from_le_bytes([config[2], config[3]]) as usize
    );
    assert_eq!(config[4], 4);
    let mut at = 0;
    let mut endpoints = vec![];
    while at < config.len() {
        if config[at + 1] == 5 {
            endpoints.push((config[at + 2], config[at + 6]));
        }
        at += usize::from(config[at]);
    }
    assert_eq!(endpoints, [(1, 4), (0x82, 4), (0x84, 6), (3, 6)]);
    assert_eq!(
        pad.control(&request(0xa1, 1, 0x0385, 3, 3), &[]),
        Some(vec![0x85, 0, 0])
    );
    let firmware = pad.control(&request(0xa1, 1, 0x0320, 3, 64), &[]).unwrap();
    assert_eq!(&firmware[28..32], &[0x3e, 0, 0, 1]);
    assert!(u16::from_le_bytes([firmware[44], firmware[45]]) >= 0x390);
    let pairing = pad.control(&request(0xa1, 1, 0x0309, 3, 20), &[]).unwrap();
    assert_eq!(&pairing[7..10], &[8, 0x25, 0]);
    assert_ne!(pairing, DualSense::new(4, 1).feature(9).unwrap());
    assert_eq!(
        pad.control(&request(0xa2, 0x81, 0x100, 1, 3), &[]),
        Some(vec![0x80, 0xbb, 0])
    );
    assert!(
        pad.control(&request(0x22, 1, 0x100, 1, 3), &[0x44, 0xac, 0])
            .is_none()
    );
    assert!(
        pad.control(&request(0x21, 1, 0x200, 0x200, 2), &[0, 0])
            .is_some()
    );
    assert_eq!(
        pad.control(&request(0xa1, 0x81, 0x200, 0x200, 2), &[]),
        Some(vec![0, 0])
    );
}

#[test]
fn full_scale_actuator_samples_and_ordinary_feedback_pass_through_unchanged() {
    let mut pad = DualSense::new(0, 2);
    pad.capabilities(haptics::CAPABILITY);
    let data = [0, 0, 0, 0, 0xff, 0x7f, 0x00, 0x80].repeat(48);
    let start = Instant::now();
    for _ in 0..5 {
        pad.iso(1, false, &data, data.len()).unwrap();
    }
    let frame = pad.pcm.drain(start).next().unwrap();
    assert_eq!(frame.samples, [0xff, 0x7f, 0x00, 0x80].repeat(240));

    let mut report = [0; 48];
    report[0] = 2;
    report[1] = 0x09;
    report[3] = 120;
    report[4] = 240;
    report[22] = 1;
    pad.output(3, &report);
    let feedback = pad.take_feedback();
    assert!(
        feedback
            .iter()
            .any(|(kind, p)| *kind == 0x010b && p == &[0, 240, 0, 120])
    );
    assert!(
        feedback
            .iter()
            .any(|(kind, p)| *kind == 0x5503 && p[1] == 1)
    );
}

#[test]
fn usb_audio_preserves_actuator_samples_only_and_obeys_capability_and_altsetting() {
    let mut pad = DualSense::new(0, 2);
    let data: Vec<_> = (0..48)
        .flat_map(|n| [0x11, 0x22, 0x33, 0x44, n, 0x80, 255 - n, 0x7f])
        .collect();
    for _ in 0..5 {
        assert!(pad.iso(1, false, &data, data.len()).is_some());
    }
    assert!(pad.take_pcm().is_empty());
    pad.capabilities(haptics::CAPABILITY);
    for _ in 0..5 {
        pad.iso(1, false, &data, data.len()).unwrap();
    }
    let frames = pad.take_pcm();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].id, 2);
    let expected: Vec<_> = (0..5)
        .flat_map(|_| (0..48).flat_map(|n| [n, 0x80, 255 - n, 0x7f]))
        .collect();
    assert_eq!(frames[0].samples, expected);
    assert_eq!(pad.iso(2, true, &[], 196), Some(vec![0; 192]));
    assert!(pad.iso(1, false, &[0; 385], 385).is_none());
    pad.control(&request(1, 11, 0, 1, 0), &[]).unwrap();
    assert!(pad.iso(1, false, &data, data.len()).is_none());
    pad.control(&request(1, 11, 1, 1, 0), &[]).unwrap();
    assert!(pad.iso(1, false, &data, data.len()).is_some());
    pad.control(&request(0x23, 3, 4, 1, 0), &[]).unwrap();
    assert!(pad.take_pcm().is_empty());
}

#[test]
fn hid_input_presses_guide_touchpad_click_and_mute_from_the_extended_flags() {
    let mut pad = DualSense::new(0, 0);
    for (buttons, byte) in [
        (0x400, 1),
        (0x10_0000, 2),
        (0x20_0000, 4),
        (0x30_0400, 7),
        (0, 0),
    ] {
        pad.apply(&Input::Controller {
            id: 0,
            active: 1,
            buttons,
            left_trigger: 0,
            right_trigger: 0,
            sticks: [0; 4],
        });
        assert_eq!(pad.input_report()[10], byte, "buttons {buttons:#x}");
    }
}

#[test]
fn hid_input_keeps_center_motion_and_both_touch_contacts() {
    let mut pad = DualSense::new(0, 0);
    pad.apply(&Input::Controller {
        id: 0,
        active: 1,
        buttons: 0x1009,
        left_trigger: 1,
        right_trigger: 0,
        sticks: [0, 0, i16::MIN, i16::MAX],
    });
    let report = pad.input_report();
    assert_eq!(&report[1..7], &[128, 128, 0, 0, 1, 0]);
    assert_eq!(report[8], 0x21);
    assert_eq!(report[9], 4);
    pad.apply(&Input::Motion {
        id: 0,
        kind: 2,
        xyz: [1., -2., 3.],
    });
    assert_eq!(&pad.input_report()[16..22], &[16, 0, 224, 255, 48, 0]);
    for pointer in [9, 10] {
        pad.apply(&Input::ControllerTouch {
            id: 0,
            touchpad: 0,
            event: 1,
            pointer,
            x: 1.,
            y: 1.,
            pressure: 1.,
        });
    }
    assert_eq!(&pad.input_report()[34..37], &[0x7f, 0x77, 0x43]);
    assert_eq!(pad.input_report()[37] & 0x80, 0);
    pad.apply(&Input::ControllerTouch {
        id: 0,
        touchpad: 1,
        event: 7,
        pointer: 9,
        x: 0.,
        y: 0.,
        pressure: 0.,
    });
    assert_eq!(
        pad.input_report()[33] & 0x80,
        0,
        "unannounced second touchpad must not cancel the first"
    );
    pad.apply(&Input::Battery {
        id: 0,
        state: 5,
        percent: 100,
    });
    assert_eq!(pad.input_report()[53], 0x2a);
}

#[test]
fn partial_hid_output_retains_other_effects_and_explicit_off_is_forwarded() {
    let mut pad = DualSense::new(0, 0);
    let mut report = [0; 48];
    report[0] = 2;
    report[1] = 12;
    report[11] = 2;
    report[12] = 17;
    report[22] = 1;
    report[23] = 42;
    assert!(pad.output(3, &report));
    let first = pad.take_feedback();
    assert_eq!(first.len(), 1);
    assert_eq!(&first[0].1[..4], &[12, 1, 2, 42]);
    report.fill(0);
    report[0] = 2;
    report[1] = 4;
    pad.output(3, &report);
    let off = pad.take_feedback();
    assert_eq!(&off[0].1[..4], &[4, 1, 0, 42]);
    report[1] = 0;
    report[2] = 4;
    report[45..].copy_from_slice(&[10, 20, 30]);
    pad.output(3, &report);
    assert_eq!(pad.take_feedback(), [(0x5502, vec![10, 20, 30])]);
    report[2] = 0;
    report[39] = 4;
    report[3] = 7;
    report[4] = 9;
    pad.output(3, &report);
    assert_eq!(pad.take_feedback(), [(0x010b, vec![0, 9, 0, 7])]);
    pad.output(3, &report);
    assert!(pad.take_feedback().is_empty());
}

#[test]
fn steam_identify_rumble_stops_with_an_unflagged_zero_motor_report() {
    // Steam Input's Identify Controller, as SDL writes it: rumble with the
    // compatible-vibration flag (flag2 0x04 on newer firmware, flag0 0x01
    // otherwise) plus "disable audio haptics", then a report with no flags.
    for (flag_at, flag) in [(39, 4), (1, 1)] {
        let mut pad = DualSense::new(0, 0);
        let mut report = [0; 48];
        report[0] = 2;
        report[1] = 2;
        report[flag_at] |= flag;
        report[3] = 0x40;
        report[4] = 0x80;
        assert!(pad.output(3, &report));
        assert_eq!(pad.take_feedback(), [(0x010b, vec![0, 0x80, 0, 0x40])]);
        // A lightbar update without rumble flags leaves the motors running.
        let mut lights = [0; 48];
        lights[0] = 2;
        lights[2] = 4;
        lights[45..].copy_from_slice(&[1, 2, 3]);
        assert!(pad.output(3, &lights));
        assert_eq!(pad.take_feedback(), [(0x5502, vec![1, 2, 3])]);
        let mut stop = [0; 48];
        stop[0] = 2;
        assert!(pad.output(3, &stop));
        assert_eq!(pad.take_feedback(), [(0x010b, vec![0; 4])]);
        // Repeats, and unflagged reports before any rumble, send nothing.
        assert!(pad.output(3, &stop));
        assert!(pad.take_feedback().is_empty());
        let mut idle = DualSense::new(1, 1);
        assert!(idle.output(3, &stop));
        assert!(idle.take_feedback().is_empty());
    }
}

#[test]
fn set_interface_alt_zero_flushes_tail_and_preserves_queued_speaker_frames() {
    let mut pad = DualSense::new(0, 2);
    pad.audio(controller_audio::CONTROL, &[1, 1, 2, 0, 7, 0, 0, 0]);
    let speaker_sample = [12000i16.to_le_bytes(), (-12000i16).to_le_bytes()].concat();
    let frame_8b = [speaker_sample.as_slice(), &[0, 0, 0, 0]].concat();
    let packet = frame_8b.repeat(48);
    let start = Instant::now();
    // 7 ms = 336 frames: 1 full 240-frame packet + 96-frame partial tail.
    for _ in 0..7 {
        pad.iso(1, false, &packet, packet.len()).unwrap();
    }
    // Closing alt-setting 1 -> 0 must flush the 96-frame tail AND keep the full packet.
    pad.control(&request(1, 11, 0, 1, 0), &[]).unwrap();
    let frames = pad.take_speaker_at(start);
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].samples, speaker_sample.repeat(240));
    assert_eq!(frames[1].samples.len(), haptics::FRAMES * 4);
    assert_eq!(&frames[1].samples[..48 * 4], speaker_sample.repeat(48));
    assert_eq!(&frames[1].samples[95 * 4..96 * 4], &[0; 4]);
    assert!(frames[1].samples[96 * 4..].iter().all(|&b| b == 0));
}

#[test]
fn idle_speaker_tail_flushes_after_idle_threshold() {
    let mut pad = DualSense::new(0, 2);
    pad.audio(controller_audio::CONTROL, &[1, 1, 2, 0, 7, 0, 0, 0]);
    let packet = [0x00, 0x20, 0x00, 0xe0, 0, 0, 0, 0].repeat(48);
    // 2 ms = 96 frames (< 240): remains partial until idle threshold passes.
    for _ in 0..2 {
        pad.iso(1, false, &packet, packet.len()).unwrap();
    }
    let after = Instant::now();
    assert!(pad.take_speaker_at(after).is_empty());
    let flushed = pad.take_speaker_at(after + TAIL_IDLE);
    assert_eq!(flushed.len(), 1);
    assert_eq!(flushed[0].samples.len(), haptics::FRAMES * 4);
    assert_eq!(&flushed[0].samples[..4], &[0x00, 0x20, 0x00, 0xe0]);
    assert!(flushed[0].samples[96 * 4..].iter().all(|&b| b == 0));
    assert!(pad.take_speaker_at(after + TAIL_IDLE).is_empty());
}

#[test]
fn audio_wake_fires_when_speaker_or_haptics_frames_are_produced() {
    let mut pad = DualSense::new(0, 2);
    pad.capabilities(haptics::CAPABILITY);
    pad.audio(controller_audio::CONTROL, &[1, 1, 2, 0, 7, 0, 0, 0]);
    let wakes = Arc::new(AtomicU32::new(0));
    let wakes_cb = Arc::clone(&wakes);
    pad.set_audio_wake(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::AcqRel);
    }));
    let ready = pad.audio_ready_flag();
    assert!(!ready.load(Ordering::Acquire));

    let packet = [1, 2, 3, 4, 5, 6, 7, 8].repeat(48);
    let start = Instant::now();
    for _ in 0..5 {
        pad.iso(1, false, &packet, packet.len()).unwrap();
    }
    assert!(ready.load(Ordering::Acquire));
    assert!(wakes.load(Ordering::Acquire) >= 2);
    assert_eq!(pad.take_speaker_at(start).len(), 1);
    assert!(ready.load(Ordering::Acquire), "pcm still queued");
    assert_eq!(pad.take_pcm_at(start).len(), 1);
    assert!(!ready.load(Ordering::Acquire));
}

#[test]
fn repeated_identical_audio_output_reports_are_deduplicated() {
    let mut pad = DualSense::new(0, 2);
    pad.capabilities(haptics::CAPABILITY);
    pad.audio(controller_audio::CONTROL, &[1, 1, 2, 0, 7, 0, 0, 0]);
    // Drain initial capability replay.
    let _ = pad.take_feedback();

    // DualSense SDK / SDL3 style full 0x02 report with all audio validity bits set.
    let mut report = [0u8; 48];
    report[0] = 2;
    report[1] = 0xF0;
    report[2] = 0x03;
    report[5] = 10;
    report[6] = 20;
    report[7] = 30;
    report[8] = 40;
    report[9] = 50;
    report[10] = 60;

    // First report emits one 0x5533 control message.
    assert!(pad.output(3, &report));
    let first = pad.take_feedback();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].0, controller_audio::CONTROL);
    assert_eq!(&first[0].1[4..], &[0xF0, 0x03, 10, 20, 30, 40, 50, 60]);

    // 250 identical reports emit zero messages.
    for _ in 0..250 {
        assert!(pad.output(3, &report));
        assert!(pad.take_feedback().is_empty());
    }

    // Coalesce multiple audio changes before one take_feedback, then deduplicate again.
    report[7] = 31;
    assert!(pad.output(3, &report));
    report[10] = 61;
    assert!(pad.output(3, &report));
    let changed = pad.take_feedback();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].0, controller_audio::CONTROL);
    assert_eq!(&changed[0].1[4..], &[0xF0, 0x03, 10, 20, 31, 40, 50, 61]);
    assert!(pad.output(3, &report));
    assert!(pad.take_feedback().is_empty());
}

#[test]
fn uac_volume_cache_and_chunked_iso_zero_alloc_paths_preserve_samples() {
    let mut pad = DualSense::new(0, 3);
    pad.capabilities(crate::haptics::CAPABILITY);

    // Build 384 frames (8 * 48-frame 1 ms ISO packets) so Packetizer emits at least one full packet.
    let mut iso_buf = Vec::with_capacity(384 * 8);
    for i in 0..384i16 {
        let spk = (i + 1) * 50;
        let hap = (i + 1) * 25;
        iso_buf.extend_from_slice(&spk.to_le_bytes());
        iso_buf.extend_from_slice(&(-spk).to_le_bytes());
        iso_buf.extend_from_slice(&hap.to_le_bytes());
        iso_buf.extend_from_slice(&(-hap).to_le_bytes());
    }
    // Enable speaker playback and waveform haptics, and set left speaker gain to -6 dB.
    pad.audio_flags = controller_audio::PLAYBACK;
    pad.waveform = true;
    let minus_6db = (-6i16 * 256).to_le_bytes();
    assert_eq!(
        pad.control(
            &crate::usbip::Setup {
                request_type: 0x21,
                request: 0x01,
                value: 0x0201,
                index: 0x0200,
                length: 2,
            },
            &minus_6db,
        ),
        Some(vec![])
    );

    // Send 48-frame (384-byte) ISO packets (within DualSense's <=392-byte HS ISO packet limit).
    for chunk in iso_buf.chunks(384) {
        assert_eq!(pad.iso(1, false, chunk, chunk.len()), Some(vec![]));
    }
    let spk = pad.take_speaker();
    assert!(
        !spk.is_empty(),
        "384 speaker frames must emit at least one speaker packet"
    );
    let spk_pkt = &spk[0].samples;
    let first_left = i16::from_le_bytes([spk_pkt[0], spk_pkt[1]]);
    let first_right = i16::from_le_bytes([spk_pkt[2], spk_pkt[3]]);
    assert!(
        (first_left - 25).abs() <= 1,
        "left speaker expected ~25 after -6 dB attenuation, got {first_left}"
    );
    assert_eq!(first_right, -50, "right speaker untouched at 0 dB");

    let pcm = pad.take_pcm();
    assert!(
        !pcm.is_empty(),
        "waveform haptics must emit at least one packet"
    );
    assert_eq!(
        i16::from_le_bytes([pcm[0].samples[0], pcm[0].samples[1]]),
        25
    );
    assert_eq!(
        i16::from_le_bytes([pcm[0].samples[2], pcm[0].samples[3]]),
        -25
    );

    // Master mute control zeros speaker output cleanly.
    let mute = [1u8];
    assert_eq!(
        pad.control(
            &crate::usbip::Setup {
                request_type: 0x21,
                request: 0x01,
                value: 0x0100,
                index: 0x0200,
                length: 1,
            },
            &mute,
        ),
        Some(vec![])
    );
    // Push 2 full packets (480 frames) after mute so the second packet comes solely from post-mute samples
    // even with 144 unmuted frames carried over in `speaker_packetizer.pending`.
    for chunk in iso_buf.chunks(384) {
        assert_eq!(pad.iso(1, false, chunk, chunk.len()), Some(vec![]));
    }
    for chunk in iso_buf[..240 * 8].chunks(384) {
        assert_eq!(pad.iso(1, false, chunk, chunk.len()), Some(vec![]));
    }
    let muted_spk = pad.take_speaker();
    assert!(muted_spk.len() >= 2);
    assert!(muted_spk.last().unwrap().samples.iter().all(|&b| b == 0));
}

#[test]
fn sensor_timestamp_advances_at_3_mhz() {
    let mut pad = DualSense::new(0, 0);
    let r1 = pad.input_report();
    let t1 = u32::from_le_bytes(r1[28..32].try_into().unwrap());
    let before = Instant::now();
    std::thread::sleep(Duration::from_millis(10));
    let elapsed_us = before.elapsed().as_micros();
    let r2 = pad.input_report();
    let t2 = u32::from_le_bytes(r2[28..32].try_into().unwrap());
    let delta_ticks = t2.wrapping_sub(t1);
    // At 3 MHz (3 ticks/us), >= 10 ms produces >= 30_000 ticks (previously /3 gave ~3_333).
    assert!(
        u128::from(delta_ticks) >= elapsed_us * 2,
        "expected ~3 ticks/us ({} us elapsed), got {delta_ticks} ticks",
        elapsed_us
    );
}
