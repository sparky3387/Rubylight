//! Controller audio routing, park/stop lifecycle, back grips, stall handling, and queue merging tests.

use super::*;

#[test]
fn controller_audio_readiness_excludes_pending_and_fallback_pads() {
    struct AudioPad {
        gate: Arc<Gate>,
        usb_audio: bool,
        active: u16,
    }
    impl Pads for AudioPad {
        fn apply(&mut self, event: &Event) -> Result<()> {
            self.gate.pass();
            match event {
                Event::Arrival { id, .. } => self.active |= 1 << *id,
                Event::Controller { active, .. } => self.active &= *active,
                _ => {}
            }
            Ok(())
        }
        fn audio_ready(&self) -> u16 {
            if self.usb_audio { self.active } else { 0 }
        }
        fn refresh(&mut self) -> Result<()> {
            Ok(())
        }
        fn feedback(&mut self) -> Vec<(u16, u16, Vec<u8>)> {
            vec![]
        }
        fn motion_supported(&self, _: u16) -> bool {
            false
        }
        fn plugged(&self) -> bool {
            self.active != 0
        }
        fn release_all(&mut self) -> Result<()> {
            Ok(())
        }
    }
    for usb_audio in [false, true] {
        let gate = Arc::new(Gate::default());
        let pads = GamepadThread::spawn_reported(
            {
                let gate = gate.clone();
                move || {
                    Ok(AudioPad {
                        gate: gate.clone(),
                        usb_audio,
                        active: 0,
                    })
                }
            },
            Default::default(),
        )
        .unwrap();
        pads.send(Event::Arrival {
            id: 0,
            kind: 2,
            capabilities: haptics::CAPABILITY,
            buttons: 0,
        });
        gate.wait_entered(1);
        assert!(!pads.controller_audio_ready(0));
        gate.open();
        assert!(pads.wait_ready(1, Duration::from_secs(1)));
        // Both USB and VHF arrivals are ready for input; only actual USB
        // audio may make the client abandon its ordinary microphone route.
        assert_eq!(pads.controller_audio_ready(0), usb_audio);
        assert!(!pads.controller_audio_ready(1));
        assert!(!pads.controller_audio_ready(16));
        pads.park();
        assert!(!pads.controller_audio_ready(0));
        pads.activate();
        assert_eq!(pads.controller_audio_ready(0), usb_audio);
        pads.send(state(0, 0, 0, 0));
        gate.wait_until(|| pads.shared.ready.load(Ordering::Acquire) == 0);
        assert!(!pads.controller_audio_ready(0));
    }
}

#[test]
fn controller_audio_status_outlives_pcm_and_stalled_arrival() {
    let (pads, gate, log) = fake();
    pads.send(Event::Arrival {
        id: 0,
        kind: 2,
        capabilities: 0,
        buttons: 0,
    });
    // The USB driver is still attaching when reliable status and PCM arrive.
    gate.wait_entered(1);
    let status = [1, 1, 0, 0, 7, 0, 0, 0];
    pads.audio(0, controller_audio::CONTROL, &status);
    pads.audio(0, controller_audio::MICROPHONE, &[1; 16]);
    for input in &mut pads.shared.audio_input.lock().unwrap().pcm {
        input.at = Instant::now() - haptics::MAX_AGE * 2;
    }
    gate.open();
    gate.wait_until(|| audio_count(&log) == 1);
    assert!(log.lock().unwrap().last().unwrap().contains("0x5535"));

    // The client's periodic identical status must not reset device buffers.
    pads.audio(0, controller_audio::CONTROL, &status);
    gate.wait_entered(gate.entered.load(Ordering::SeqCst) + 2);
    assert_eq!(audio_count(&log), 1);

    // A transient control gap releases held buttons, but the same transport
    // must resume its accepted audio policy after that release completes.
    // Hold the preceding poll in the driver so it cannot consume a replay
    // before the queued release gets its own iteration.
    gate.close();
    gate.wait_until(|| gate.blocked.load(Ordering::SeqCst));
    pads.release_all();
    gate.open();
    gate.wait_until(|| log.lock().unwrap().iter().any(|entry| entry == "released"));
    gate.wait_until(|| audio_count(&log) == 2);
    let entries = log.lock().unwrap();
    let release = entries
        .iter()
        .position(|entry| entry == "released")
        .unwrap();
    assert!(
        entries[release + 1..]
            .iter()
            .any(|entry| entry.starts_with("audio "))
    );
    drop(entries);

    // Disabling audio is durable too, including before another arrival.
    let disabled = [1, 1, 0, 0, 0, 0, 0, 0];
    pads.audio(0, controller_audio::CONTROL, &disabled);
    gate.wait_until(|| audio_count(&log) == 3);
    assert_eq!(
        pads.shared.audio_input.lock().unwrap().status[0],
        Some(disabled)
    );
}

/// #56: a thread stuck in the driver must not hold up whoever stops it
/// (the next Nucleus Co-op launch) beyond the bound.
#[test]
fn stopping_within_a_bound_unplugs_or_gives_up_on_a_stuck_driver() {
    let arrival = Event::Arrival {
        id: 0,
        kind: 2,
        capabilities: 0,
        buttons: 0,
    };
    let (pads, gate, log) = fake();
    gate.open();
    pads.send(arrival.clone());
    assert!(pads.wait_ready(1, Duration::from_secs(1)));
    pads.stop_within(Duration::from_secs(5)).unwrap();
    assert_eq!(log.lock().unwrap().last().unwrap(), "unplugged");

    let (pads, gate, log) = fake();
    pads.send(arrival.clone());
    gate.wait_entered(1);
    let started = Instant::now();
    let error = pads
        .stop_within(Duration::from_millis(50))
        .unwrap_err()
        .to_string();
    assert!(error.contains("did not unplug"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
    // Never waited for again: a later call fails at once.
    let started = Instant::now();
    assert!(pads.stop_within(Duration::from_secs(60)).is_err());
    assert!(started.elapsed() < Duration::from_secs(5));
    // Once it ended, it is done.
    gate.open();
    gate.wait_until(|| pads.stop_within(Duration::ZERO).is_ok());
    assert!(log.lock().unwrap().iter().any(|e| e == "unplugged"));

    // Dropping one still stuck returns at once.
    let (pads, gate, log) = fake();
    pads.send(arrival);
    gate.wait_entered(1);
    assert!(pads.stop_within(Duration::from_millis(50)).is_err());
    drop(pads);
    assert!(!log.lock().unwrap().iter().any(|e| e == "unplugged"));
    gate.open();
    gate.wait_until(|| log.lock().unwrap().iter().any(|e| e == "unplugged"));
}

/// What a Nucleus Co-op launch counts as plugged among the parked pads
/// it releases (#56).
#[test]
fn plugged_pads_count_parked_ones_until_the_client_releases_them() {
    let (pads, gate, _) = fake();
    gate.open();
    assert_eq!(pads.plugged_pads(), 0);
    pads.send(Event::Arrival {
        id: 1,
        kind: 2,
        capabilities: 0,
        buttons: 0,
    });
    assert!(pads.wait_ready(2, Duration::from_secs(1)));
    assert_eq!(pads.plugged_pads(), 1);
    pads.park();
    assert_eq!(pads.plugged_pads(), 1);
    pads.send(state(1, 0, 0, 0));
    gate.wait_until(|| pads.plugged_pads() == 0);
}

#[test]
fn controller_audio_status_does_not_cross_removal_or_park() {
    let (pads, gate, log) = fake();
    gate.open();
    let arrival = Event::Arrival {
        id: 0,
        kind: 2,
        capabilities: 0,
        buttons: 0,
    };
    pads.send(arrival.clone());
    assert!(pads.wait_ready(1, Duration::from_secs(1)));
    let status = [1, 1, 0, 0, 7, 0, 0, 0];
    pads.audio(0, controller_audio::CONTROL, &status);
    gate.wait_until(|| audio_count(&log) == 1);

    let removed = state(0, 0, 0, 0);
    pads.send(removed.clone());
    gate.wait_until(|| log.lock().unwrap().contains(&format!("{removed:?}")));
    pads.send(arrival.clone());
    assert!(pads.wait_ready(1, Duration::from_secs(1)));
    gate.wait_entered(gate.entered.load(Ordering::SeqCst) + 2);
    assert_eq!(audio_count(&log), 1);

    pads.audio(0, controller_audio::CONTROL, &status);
    gate.wait_until(|| audio_count(&log) == 2);
    pads.park();
    gate.wait_until(|| log.lock().unwrap().iter().any(|entry| entry == "released"));
    // A late status from the departed transport is ignored while parked.
    pads.audio(0, controller_audio::CONTROL, &status);
    pads.activate();
    pads.send(arrival);
    assert!(pads.wait_ready(1, Duration::from_secs(1)));
    gate.wait_entered(gate.entered.load(Ordering::SeqCst) + 2);
    assert_eq!(audio_count(&log), 2);
    assert!(
        pads.shared
            .audio_input
            .lock()
            .unwrap()
            .status
            .iter()
            .all(Option::is_none)
    );
}

#[test]
fn controller_audio_status_rejects_mismatched_ids_and_reserved_flags() {
    let mut queue = AudioQueue::default();
    let now = Instant::now();
    for (id, status) in [
        (16, [1, 1, 16, 0, 7, 0, 0, 0]),
        (0, [1, 1, 1, 0, 7, 0, 0, 0]),
        (0, [1, 1, 0, 0, 16, 0, 0, 0]),
        (0, [1, 1, 0, 0, 7, 1, 0, 0]),
    ] {
        queue.push(id, controller_audio::CONTROL, &status, now);
    }
    assert!(queue.take(now).is_empty());
    queue.arrived(16);
    assert!(queue.status.iter().all(Option::is_none));
}

#[test]
fn controller_audio_status_replays_when_its_controller_arrives_later() {
    let mut queue = AudioQueue::default();
    let now = Instant::now();
    let status = [1, 1, 1, 0, 7, 0, 0, 0];
    queue.push(1, controller_audio::CONTROL, &status, now);
    // Another controller is already polling, but controller 1 does not
    // exist yet, so this initial device delivery cannot apply its policy.
    assert_eq!(queue.take(now)[0].payload, status);
    assert!(queue.take(now).is_empty());
    queue.arrived(1);
    let replay = queue.take(now + Duration::from_secs(6));
    assert_eq!(replay.len(), 1);
    assert_eq!(replay[0].payload, status);
    assert!(queue.take(now + Duration::from_secs(7)).is_empty());
}

#[test]
fn parking_releases_controls_without_unplugging_and_arrival_becomes_ready() {
    let (pads, gate, log) = fake();
    gate.open();
    let arrival = Event::Arrival {
        id: 0,
        kind: 2,
        capabilities: 0,
        buttons: 0,
    };
    pads.send(arrival.clone());
    assert!(pads.wait_ready(1, Duration::from_secs(1)));
    pads.park();
    gate.wait_until(|| log.lock().unwrap().iter().any(|s| s == "released"));
    assert!(!log.lock().unwrap().iter().any(|s| s == "unplugged"));
    pads.activate();
    pads.send(arrival);
    assert!(pads.wait_ready(1, Duration::from_secs(1)));
    drop(pads);
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .filter(|s| *s == "unplugged")
            .count(),
        1
    );
}

#[test]
fn missing_driver_is_visible_without_blocking_other_input() {
    let warnings = Arc::new(butterpollo_session::session::Warnings::default());
    let pads = GamepadThread::spawn_reported::<Fake>(
        || anyhow::bail!("test driver missing"),
        warnings.clone(),
    )
    .unwrap();
    pads.send(state(0, 1, 0, 0));
    let deadline = Instant::now() + Duration::from_secs(2);
    while warnings.snapshot().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    let entries = warnings.snapshot();
    assert_eq!(entries[0].code, "input_gamepad");
    assert!(entries[0].message.contains("test driver missing"));
    assert!(
        entries[0]
            .message
            .contains("keyboard and mouse remain available")
    );
}

#[test]
fn an_unmapped_back_grip_press_shows_a_hint_and_still_reaches_the_pads() {
    let warnings = Arc::new(butterpollo_session::session::Warnings::default());
    let gate = Arc::new(Gate::default());
    gate.open();
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut pads = GamepadThread::spawn_reported(
        {
            let (gate, log) = (gate.clone(), log.clone());
            move || {
                Ok(Fake {
                    gate: gate.clone(),
                    log: log.clone(),
                    plugged: false,
                    feedback: vec![],
                })
            }
        },
        warnings.clone(),
    )
    .unwrap();
    // L4 mapped, R4 not: pressing L4 says nothing.
    pads.unmapped_grips = 0x01_0000.into();
    pads.send(state(0, 1, 0x02_0000, 0));
    assert!(warnings.snapshot().is_empty());
    // A Switch 2 Pro pad has R4 (GR): no hint for it.
    pads.profile = butterpollo_input_policy::input_policy::USBIP_SWITCH2;
    pads.send(state(0, 1, 0x01_0000, 0));
    assert!(warnings.snapshot().is_empty());
    pads.profile = 0;
    pads.send(state(0, 1, 0x01_0000, 0));
    let entries = warnings.snapshot();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].code, "input_back_grips");
    let l4 = format!("{:?}", state(0, 1, 0x02_0000, 0));
    let r4 = format!("{:?}", state(0, 1, 0x01_0000, 0));
    gate.wait_until(|| log.lock().unwrap().iter().any(|entry| entry == &r4));
    let reached = log.lock().unwrap().clone();
    assert!(reached.iter().any(|entry| entry == &l4));
    assert!(matches!(reached.len(), 2 | 3));
}

/// A Steam Controller that Automatic chose (on-screen Steam Controller controls while Steam
/// runs) has every back grip: an unmapped press says nothing, unlike on another controller's pad.
#[test]
fn an_automatic_steam_controller_keeps_its_back_grips_without_a_hint() {
    let warnings = Arc::new(butterpollo_session::session::Warnings::default());
    let mut pads = GamepadThread::spawn_reported(
        || {
            Ok(SteamFake {
                reports: Arc::default(),
                plugged: false,
            })
        },
        warnings.clone(),
    )
    .unwrap();
    pads.unmapped_grips = 0x0f_0000.into();
    pads.send(Event::Arrival {
        id: 0,
        kind: 1,
        capabilities: 0x600,
        buttons: 0x0f_0000,
    });
    assert!(pads.wait_ready(1, Duration::from_secs(10)));
    pads.send(state(0, 1, 0x01_0000, 0));
    assert!(warnings.snapshot().is_empty());
    pads.send(state(1, 0b11, 0x01_0000, 0));
    let entries = warnings.snapshot();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].code, "input_back_grips");
}

#[test]
fn queueing_never_waits_for_a_stalled_driver() {
    let (pads, gate, log) = fake();
    // The first state plugs the pad, and the driver does not return.
    pads.send(state(0, 1, 0, 0));
    gate.wait_entered(1);
    // A press, its release and stick motion meanwhile.
    for i in 1..200 {
        pads.send(state(0, 1, u32::from(i == 50), i));
    }
    // Ending the session waits for the call in progress, not for the
    // queue, and the pad is unplugged before the drop returns.
    pads.shared.stop.store(true, Ordering::Release);
    gate.open();
    drop(pads);
    let mut expected = logged(&[state(0, 1, 0, 0)]);
    expected.push("unplugged".into());
    assert_eq!(*log.lock().unwrap(), expected);
}

#[test]
fn keyboard_and_mouse_do_not_wait_for_a_stalled_driver() {
    static INJECTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let (pads, gate, _) = fake();
    let mut injector = super::super::super::Injector::new(r"\\.\DISPLAY99", "vhf").unwrap();
    injector.gamepads = Some(Arc::new(pads));
    injector.inject = |inputs| {
        INJECTED.fetch_add(inputs.len(), Ordering::Relaxed);
        inputs.len()
    };
    let controller = |buttons| Event::Controller {
        id: 0,
        active: 1,
        buttons,
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    };
    injector.apply(&controller(0)).unwrap();
    gate.wait_entered(1);
    // Nothing reaches the desktop, but keyboard and mouse take the
    // production batching path while the driver call cannot return.
    for buttons in 1..20 {
        assert!(
            injector
                .apply_all(&[
                    controller(buttons),
                    Event::Keyboard {
                        key: 0x46,
                        down: true,
                        flags: 0,
                        modifiers: 0,
                    },
                    Event::Keyboard {
                        key: 0x46,
                        down: false,
                        flags: 0,
                        modifiers: 0,
                    },
                    Event::Relative { x: 0, y: 0 },
                ])
                .is_empty()
        );
    }
    let entered = gate.entered.load(Ordering::SeqCst);
    gate.open();
    assert_eq!(entered, 1);
    assert_eq!(INJECTED.load(Ordering::Relaxed), 19 * 3);
}

#[test]
fn disconnect_does_not_wait_for_the_gamepad_driver() {
    let (pads, gate, log) = fake();
    let mut injector = super::super::super::Injector::new(r"\\.\DISPLAY99", "vhf").unwrap();
    injector.gamepads = Some(Arc::new(pads));
    injector.gamepads.as_ref().unwrap().send(state(0, 1, 1, 42));
    gate.wait_entered(1);
    injector.detach_gamepads();
    drop(injector);
    assert!(log.lock().unwrap().is_empty());
    gate.open();
    gate.wait_until(|| {
        log.lock()
            .unwrap()
            .last()
            .is_some_and(|entry| entry == "unplugged")
    });
}

#[test]
fn silence_releases_the_pads_before_input_resumes() {
    let (pads, gate, log) = fake();
    pads.send(state(0, 1, 1, 42));
    gate.wait_entered(1);
    pads.send(state(0, 1, 2, 43));
    pads.release_all();
    pads.send(state(0, 1, 4, 44));
    gate.open();
    gate.wait_until(|| log.lock().unwrap().len() == 3);
    drop(pads);
    assert_eq!(
        *log.lock().unwrap(),
        [
            format!("{:?}", state(0, 1, 1, 42)),
            "released".into(),
            format!("{:?}", state(0, 1, 4, 44)),
            "unplugged".into(),
        ]
    );
}

#[test]
fn a_stalled_driver_gets_the_latest_state_and_every_press() {
    let (pads, gate, log) = fake();
    // The first state starts a call that waits; the rest queue behind it.
    pads.send(state(0, 1, 0, 0));
    gate.wait_entered(1);
    for stick in 1..=40 {
        pads.send(state(0, 1, 0, stick));
        pads.send(motion(0, 1, f32::from(stick)));
        pads.send(motion(0, 2, f32::from(stick)));
    }
    pads.send(state(0, 1, 1, 41));
    pads.send(state(0, 1, 0, 42));
    for stick in 43..=60 {
        pads.send(state(0, 1, 0, stick));
    }
    gate.open();
    gate.wait_until(|| log.lock().unwrap().len() == 6);
    drop(pads);
    let mut expected = logged(&[
        state(0, 1, 0, 0),
        state(0, 1, 0, 40),
        motion(0, 1, 40.),
        motion(0, 2, 40.),
        state(0, 1, 1, 41),
        state(0, 1, 0, 60),
    ]);
    expected.push("unplugged".into());
    assert_eq!(*log.lock().unwrap(), expected);
}

#[test]
fn feedback_and_motion_are_reported_back() {
    let (pads, gate, _) = fake();
    let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    receiver
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    sender.connect(receiver.local_addr().unwrap()).unwrap();
    sender.set_nonblocking(true).unwrap();
    pads.set_feedback_waker(Arc::new(sender));
    gate.open();
    pads.send(Event::Arrival {
        id: 2,
        kind: 3,
        capabilities: 0x30,
        buttons: 0,
    });
    let mut wake = [0];
    receiver.recv(&mut wake).unwrap();
    receiver.recv(&mut wake).unwrap();
    let reports: Vec<_> = pads.reports().collect();
    assert_eq!(
        reports,
        [
            PadReport::Motion {
                id: 2,
                capabilities: 0x30,
                rate_hz: 200,
            },
            PadReport::Feedback {
                id: 0,
                kind: 1,
                data: vec![1, 2, 3, 4, 0, 0, 0, 0]
            },
        ]
    );
}

#[test]
fn merging_keeps_transitions_arrivals_and_other_pads_in_place() {
    let mut events = VecDeque::new();
    for event in [
        state(0, 3, 0, 1),
        state(1, 3, 0, 1),
        motion(0, 1, 1.),
        state(0, 3, 0, 2), // merges past pad 1 and the motion
        state(1, 3, 2, 2), // pad 1's press keeps its place
        motion(0, 1, 2.),  // merges past both states
        state(0, 1, 0, 3), // pad 1 leaves: a new active mask
        state(0, 1, 0, 4), // merges with the state above only
        Event::Arrival {
            id: 1,
            kind: 1,
            capabilities: 0,
            buttons: 0,
        },
        motion(0, 1, 3.), // never passes the arrival
    ] {
        assert!(enqueue(&mut events, event));
    }
    assert_eq!(
        events,
        [
            state(0, 3, 0, 2),
            state(1, 3, 0, 1),
            motion(0, 1, 2.),
            state(1, 3, 2, 2),
            state(0, 1, 0, 4),
            Event::Arrival {
                id: 1,
                kind: 1,
                capabilities: 0,
                buttons: 0,
            },
            motion(0, 1, 3.),
        ]
    );
}

#[test]
fn a_full_queue_drops_new_transitions_but_still_merges() {
    let mut events = VecDeque::new();
    for i in 0..QUEUE_LIMIT {
        assert!(enqueue(&mut events, state(0, 1, i as u32, 0)));
    }
    assert!(!enqueue(&mut events, state(0, 1, 1 << 20, 0)));
    assert!(enqueue(&mut events, state(0, 1, QUEUE_LIMIT as u32 - 1, 5)));
    assert_eq!(events.len(), QUEUE_LIMIT);
    assert_eq!(events.back(), Some(&state(0, 1, QUEUE_LIMIT as u32 - 1, 5)));
}

#[test]
fn enqueue_preserves_same_controller_order_across_trackpad_touch() {
    let mut events = VecDeque::new();
    let touch_up = |id| Event::ControllerTouch {
        id,
        event: 2,
        touchpad: 1,
        pointer: 1,
        x: 0.6,
        y: 0.5,
        pressure: 0.0,
    };
    assert!(enqueue(&mut events, state(0, 0b11, 0, 4000)));
    assert!(enqueue(&mut events, touch_up(0)));
    assert!(enqueue(&mut events, state(0, 0b11, 0, 6000)));
    assert_eq!(
        events,
        VecDeque::from([
            state(0, 0b11, 0, 4000),
            touch_up(0),
            state(0, 0b11, 0, 6000)
        ])
    );

    // Another controller's touch does not block controller 0 coalescing.
    let mut other = VecDeque::new();
    assert!(enqueue(&mut other, state(0, 0b11, 0, 4000)));
    assert!(enqueue(&mut other, touch_up(1)));
    assert!(enqueue(&mut other, state(0, 0b11, 0, 6000)));
    assert_eq!(
        other,
        VecDeque::from([state(0, 0b11, 0, 6000), touch_up(1)])
    );
}

#[test]
fn idle_reports_fast_path_skips_mutexes_and_audio_input_wakes_outside_poll_interval() {
    let gate = Arc::new(Gate::default());
    gate.open();
    let log = Arc::new(Mutex::new(Vec::new()));
    // Stretch the feedback poll interval to 5 seconds so audio input can only be
    // delivered promptly if `GamepadThread::audio` wakes the worker and drains
    // `audio_input` outside the feedback poll gate.
    let pads = GamepadThread::spawn_polled(
        {
            let (gate, log) = (gate.clone(), log.clone());
            move || {
                Ok(Fake {
                    gate: gate.clone(),
                    log: log.clone(),
                    plugged: false,
                    feedback: vec![],
                })
            }
        },
        Default::default(),
        Polling {
            every: Duration::from_secs(5),
            backoff: BACKOFF,
            reopen: REOPEN,
        },
    )
    .unwrap();

    // When idle (`feedback_pending == false`), `reports()` must return empty without
    // acquiring the haptics, reports, or speaker mutexes.
    assert!(!pads.shared.feedback_pending.load(Ordering::Acquire));
    {
        let _h = pads.shared.haptics.lock().unwrap();
        let _r = pads.reports.lock().unwrap();
        let _s = pads.shared.speaker.lock().unwrap();
        assert_eq!(pads.reports().count(), 0);
    }

    // Plug controller 0 so the worker enters its 5 s feedback sleep.
    pads.send(Event::Arrival {
        id: 0,
        kind: 2,
        capabilities: 0x30,
        buttons: 0,
    });
    assert!(pads.wait_ready(1, Duration::from_secs(1)));
    // Arrival emits a Motion report which must set `feedback_pending` and drain cleanly.
    gate.wait_until(|| pads.shared.feedback_pending.load(Ordering::Acquire));
    let reports: Vec<_> = pads.reports().collect();
    assert!(
        reports
            .iter()
            .any(|r| matches!(r, PadReport::Motion { id: 0, .. }))
    );
    assert!(!pads.shared.feedback_pending.load(Ordering::Acquire));

    // Now push controller microphone PCM while the worker is sleeping for 5 seconds:
    // it must wake and deliver to `pads.audio(...)` well under 500 ms.
    let started = Instant::now();
    pads.audio(0, controller_audio::MICROPHONE, &[9; 16]);
    gate.wait_until(|| audio_count(&log) == 1);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "audio input waited for the 5 s feedback poll instead of waking immediately"
    );
}

#[test]
fn dualsense_audio_out_wakes_worker_outside_poll_interval() {
    type WakeSlot = Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>;
    struct AudioOutPad {
        wake: WakeSlot,
        ready: Arc<AtomicBool>,
        speaker: Arc<Mutex<Vec<haptics::Frame>>>,
        plugged: bool,
    }
    impl Pads for AudioOutPad {
        fn apply(&mut self, _: &Event) -> Result<()> {
            self.plugged = true;
            Ok(())
        }
        fn refresh(&mut self) -> Result<()> {
            Ok(())
        }
        fn feedback(&mut self) -> Vec<(u16, u16, Vec<u8>)> {
            vec![]
        }
        fn speaker(&mut self) -> Vec<haptics::Frame> {
            let frames = std::mem::take(&mut *self.speaker.lock().unwrap());
            self.ready.store(false, Ordering::Release);
            frames
        }
        fn audio_out_ready(&self) -> bool {
            self.ready.load(Ordering::Acquire)
        }
        fn set_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
            *self.wake.lock().unwrap() = Some(wake);
        }
        fn motion_supported(&self, _: u16) -> bool {
            false
        }
        fn plugged(&self) -> bool {
            self.plugged
        }
        fn release_all(&mut self) -> Result<()> {
            Ok(())
        }
    }

    let wake = Arc::new(Mutex::new(None));
    let ready = Arc::new(AtomicBool::new(false));
    let speaker = Arc::new(Mutex::new(Vec::new()));
    let pads = GamepadThread::spawn_polled(
        {
            let (wake, ready, speaker) =
                (Arc::clone(&wake), Arc::clone(&ready), Arc::clone(&speaker));
            move || {
                Ok(AudioOutPad {
                    wake: Arc::clone(&wake),
                    ready: Arc::clone(&ready),
                    speaker: Arc::clone(&speaker),
                    plugged: false,
                })
            }
        },
        Default::default(),
        Polling {
            every: Duration::from_secs(5),
            backoff: BACKOFF,
            reopen: REOPEN,
        },
    )
    .unwrap();

    pads.send(Event::Arrival {
        id: 0,
        kind: 2,
        capabilities: haptics::CAPABILITY,
        buttons: 0,
    });
    assert!(pads.wait_ready(1, Duration::from_secs(1)));
    // Wait briefly so the worker enters its 5 s feedback sleep.
    let deadline = Instant::now() + Duration::from_secs(1);
    while wake.lock().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "wake callback was not registered"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let _ = pads.reports().count();

    let started = Instant::now();
    speaker.lock().unwrap().push(haptics::Frame {
        id: 0,
        sequence: 42,
        created: started,
        samples: vec![7; 960],
    });
    ready.store(true, Ordering::Release);
    wake.lock().unwrap().as_ref().unwrap()();

    let report = loop {
        if let Some(report) = pads
            .reports()
            .find(|r| matches!(r, PadReport::Speaker(f) if f.sequence == 42))
        {
            break report;
        }
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "speaker audio waited for the 5 s feedback poll instead of waking immediately"
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(matches!(report, PadReport::Speaker(f) if f.sequence == 42));
}
