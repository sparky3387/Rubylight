//! Tests for input worker timing, panic recovery, retry, histogram and co-op sink.

use super::*;

#[test]
fn the_queue_delay_is_measured_from_receipt_to_the_injector() {
    let mut r = rig(u32::MAX);
    let received = Instant::now() - Duration::from_millis(40);
    r.core.input(
        r#"{"v":1,"type":"key","code":"KeyA","down":true}"#,
        received,
    );
    // However long the machine held this thread, no delay exceeds this.
    let bound_us = received.elapsed().as_micros() as u64;
    r.core.input(
        r#"{"v":1,"type":"key","code":"KeyA","down":false}"#,
        Instant::now(),
    );
    let summary = r.core.summary();
    assert_eq!(summary.queued, 2);
    assert!(
        (40_000..=bound_us).contains(&summary.queue_max_us),
        "{summary:?}"
    );
    // Two samples: the 99th percentile is the slower one, to within a bucket and never above it.
    assert!(
        (40_000..=summary.queue_max_us).contains(&summary.queue_p99_us),
        "{summary:?}"
    );
    // A message that injected nothing is not a sample.
    r.core
        .input(r#"{"v":1,"type":"key","code":"Fn","down":true}"#, received);
    assert_eq!(r.core.summary().queued, 2);
}

#[test]
fn silence_on_every_channel_releases_held_keys_and_neutralizes_pads_without_unplugging() {
    let mut r = rig(u32::MAX);
    r.pad(0, 0);
    r.state(0, 1, A, 0., 10);
    r.input(r#"{"v":1,"type":"key","code":"KeyW","down":true}"#);
    assert!(!r.core.channel.held().is_empty());
    r.rec.clear();

    // Inside the second: nothing is let go.
    assert!(r.core.poll(r.at(500)));
    assert!(r.events().is_empty(), "still fresh: {:?}", r.events());

    // Past the one-second channel silence but inside the overall window (the newest
    // message on either channel is 1.49 s old): still nothing is let go.
    assert!(r.core.poll(r.at(1500)));
    assert!(
        r.events().is_empty(),
        "overall liveness still fresh: {:?}",
        r.events()
    );
    assert!(!r.core.channel.held().is_empty());

    // Past two seconds with no message on any channel: the key is released and the pad
    // neutralized, but the pad stays plugged in, so the client's next keepalive resumes
    // it instead of needing a re-announcement.
    r.rec.clear();
    assert!(r.core.poll(r.at(2500)));
    let events = r.events();
    assert!(events.contains(&key_up(0x57)), "key released: {events:?}");
    assert!(
        events.iter().any(|e| matches!(
            e,
            Input::Controller {
                active: 1,
                buttons: 0,
                ..
            }
        )),
        "pad neutralized with its bit still set: {events:?}"
    );
    assert!(r.core.channel.held().is_empty());
    assert_eq!(r.core.pads.active_mask(), 1, "neutralized, not unplugged");

    // The watchdog fires once: polling again releases nothing more.
    r.rec.clear();
    assert!(r.core.poll(r.at(3000)));
    assert!(r.events().is_empty(), "no second release: {:?}", r.events());
}

#[test]
fn input_silence_with_gamepad_keepalives_retains_held_keys_and_pads() {
    let mut r = rig(u32::MAX);
    r.pad(0, 0);
    r.state(0, 1, A, 0., 10);
    // A held key with no further input events, as a stationary mouse hold or aim while
    // the page stays alive on its gamepad keepalives (250 ms).
    r.input(r#"{"v":1,"type":"key","code":"KeyW","down":true}"#);
    assert!(!r.core.channel.held().is_empty());
    r.rec.clear();

    // Gamepad keepalives keep flowing while the input channel stays silent past a
    // second: the hold and the pad's buttons are retained, not released.
    r.state(0, 2, A, 0., 1000);
    r.state(0, 3, A, 0., 1500);
    r.rec.clear();
    assert!(r.core.poll(r.at(1500)));
    let events = r.events();
    assert!(
        !events.contains(&key_up(0x57)),
        "held key retained while keepalives flow: {events:?}"
    );
    assert!(!r.core.channel.held().is_empty());
    assert_eq!(r.core.pads.active_mask(), 1, "pad untouched");

    r.state(0, 4, A, 0., 2000);
    r.rec.clear();
    assert!(r.core.poll(r.at(2500)));
    assert!(
        !r.events().contains(&key_up(0x57)),
        "still retained: {:?}",
        r.events()
    );
    assert!(!r.core.channel.held().is_empty());

    // The keepalives stop too: past two seconds on every channel, the hold is released.
    r.rec.clear();
    assert!(r.core.poll(r.at(4500)));
    let events = r.events();
    assert!(events.contains(&key_up(0x57)), "key released: {events:?}");
    assert!(r.core.channel.held().is_empty());
}

#[test]
fn released_input_idle_past_stale_window_does_not_arm_watchdog_or_spin() {
    use butterpollo_session::webrtc::guests::Permission;

    // Without an injector and with nothing held, wait() must return None even well past
    // STALE_AFTER and OVERALL_STALE_AFTER (no 0 ms busy-spin).
    let f = Fixture::new();
    let rec = Recorder::default();
    rec.fail_makes(usize::MAX);
    let make = rec.clone();
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    let mut core = Core::new(session(&f, u32::MAX), Box::new(move |_| make.make()), t0);

    core.input(r#"{"v":1,"type":"key","code":"KeyA","down":true}"#, ms(0));
    core.input(r#"{"v":1,"type":"key","code":"KeyA","down":false}"#, ms(10));
    core.input(
        r#"{"v":1,"type":"mouse-button","button":0,"down":true}"#,
        ms(20),
    );
    core.input(
        r#"{"v":1,"type":"mouse-button","button":0,"down":false}"#,
        ms(30),
    );
    assert!(core.sink.is_none());
    assert!(core.channel.held().is_empty());
    assert_eq!(core.stale_due(), None);
    assert_eq!(core.wait(ms(1500)), None);
    assert_eq!(core.wait(ms(3000)), None);

    // Same for a guest that pressed and released a key.
    core.guest_joined(1, Permission::ControllerKeyboardMouse);
    core.guest_input(
        1,
        r#"{"v":1,"type":"key","code":"KeyD","down":true}"#,
        ms(3000),
    );
    core.guest_input(
        1,
        r#"{"v":1,"type":"key","code":"KeyD","down":false}"#,
        ms(3010),
    );
    assert_eq!(core.stale_due(), None);
    assert_eq!(core.wait(ms(4500)), None);
    assert_eq!(core.wait(ms(6000)), None);

    // With an active injector, wait() sleeps for STOP_POLL instead of 0 ms.
    let mut r = rig(u32::MAX);
    r.core
        .input(r#"{"v":1,"type":"key","code":"KeyA","down":true}"#, r.at(0));
    r.core.input(
        r#"{"v":1,"type":"key","code":"KeyA","down":false}"#,
        r.at(10),
    );
    assert_eq!(r.core.stale_due(), None);
    assert_eq!(r.core.wait(r.at(1500)), Some(STOP_POLL));
    assert_eq!(r.core.wait(r.at(3000)), Some(STOP_POLL));
}

#[test]
fn held_key_between_one_and_two_seconds_waits_for_overall_stale_deadline() {
    let mut r = rig(u32::MAX);
    r.core
        .input(r#"{"v":1,"type":"key","code":"KeyW","down":true}"#, r.at(0));
    assert_eq!(r.core.stale_due(), Some(r.at(0) + OVERALL_STALE_AFTER));

    // Between STALE_AFTER (1 s) and OVERALL_STALE_AFTER (2 s), wait() never returns 0 ms.
    assert_eq!(r.core.wait(r.at(1200)), Some(STOP_POLL));
    assert_eq!(r.core.wait(r.at(1500)), Some(STOP_POLL));

    // Within STOP_POLL of the 2 s overall deadline, wait() returns the exact remaining duration.
    assert_eq!(r.core.wait(r.at(1950)), Some(Duration::from_millis(50)));

    // At the 2 s deadline, poll() releases the held key and clears the deadline so wait() does not spin.
    assert_eq!(r.core.wait(r.at(2000)), Some(Duration::ZERO));
    r.rec.clear();
    assert!(r.core.poll(r.at(2000)));
    assert!(r.events().contains(&key_up(0x57)));
    assert!(r.core.channel.held().is_empty());
    assert_eq!(r.core.stale_due(), None);
    assert_eq!(r.core.wait(r.at(2000)), Some(STOP_POLL));
}

#[test]
fn active_gamepad_with_idle_mouse_past_one_second_does_not_spin() {
    let mut r = rig(u32::MAX);
    // Case 1: mouse moved once (nothing held on input channel) while gamepad stays active >1 s.
    r.core
        .input(r#"{"v":1,"type":"mouse-move","dx":5,"dy":0}"#, r.at(0));
    r.pad(0, 0);
    r.state(0, 1, A, 0., 10);
    r.state(0, 2, A, 0., 500);
    r.state(0, 3, A, 0., 1000);
    r.state(0, 4, A, 0., 1500);
    assert!(r.core.poll(r.at(1500)));
    assert_eq!(r.core.stale_due(), Some(r.at(1500) + OVERALL_STALE_AFTER));
    assert_eq!(r.core.wait(r.at(1500)), Some(FEEDBACK_POLL));
    assert_eq!(r.core.wait(r.at(1505)), Some(Duration::from_millis(3)));

    // Case 2: mouse button held at t=1500 while gamepad keepalives continue past 2 s of input silence.
    r.core.input(
        r#"{"v":1,"type":"mouse-button","button":0,"down":true}"#,
        r.at(1500),
    );
    r.state(0, 5, A, 0., 2500);
    r.state(0, 6, A, 0., 3000);
    r.state(0, 7, A, 0., 3500);
    r.state(0, 8, A, 0., 4000);
    assert!(r.core.poll(r.at(4000)));
    assert!(!r.core.channel.held().is_empty());
    assert_eq!(r.core.stale_due(), Some(r.at(4000) + OVERALL_STALE_AFTER));
    assert_eq!(r.core.wait(r.at(4000)), Some(FEEDBACK_POLL));
}

#[test]
fn active_guest_pad_does_not_trigger_owner_pad_neutralization() {
    use butterpollo_session::webrtc::guests::Permission;

    let mut r = rig(u32::MAX);
    // Owner briefly had a pad and disconnected it, leaving an old last_owner_gamepad timestamp
    // while owning no active pads.
    r.pad(0, 0);
    r.state(0, 1, A, 0., 10);
    r.core.gamepad(
        r#"{"v":2,"type":"gamepad-disconnected","controllerId":0}"#,
        r.at(20),
    );
    assert_eq!(r.core.pads.active_mask(), 0);

    // Guest joins and actively holds button A with keepalives well past the owner's 2 s window.
    r.core.guest_joined(1, Permission::Controller);
    r.core.guest_gamepad(
        1,
        r#"{"v":2,"type":"gamepad-connected","controllerId":0,"id":"Pad","mapping":"standard","buttons":17,"axes":4,"dualRumble":true,"triggerRumble":true}"#,
        r.at(500),
    );
    for (seq, ms) in [(1, 510), (2, 1000), (3, 1500), (4, 2000), (5, 2250)] {
        let state = format!(
            r#"{{"v":2,"type":"gamepad-state","controllerId":0,"seq":{seq},"buttons":{A},"leftTrigger":0,"rightTrigger":0,"leftStickX":0,"leftStickY":0,"rightStickX":0,"rightStickY":0}}"#
        );
        r.core.guest_gamepad(1, &state, r.at(ms));
    }
    r.rec.clear();

    // Owner's stale timestamp must not neutralize the guest's active pad or arm a stale deadline.
    assert!(r.core.poll(r.at(2250)));
    assert!(
        r.events().is_empty(),
        "owner watchdog must not neutralize guest pad: {:?}",
        r.events()
    );
    assert_eq!(r.core.stale_due(), Some(r.at(2250) + OVERALL_STALE_AFTER));
    assert_eq!(r.core.wait(r.at(2250)), Some(FEEDBACK_POLL));

    // Once the guest itself goes silent past 2 s, the guest's watchdog neutralizes it cleanly once.
    assert!(r.core.poll(r.at(4300)));
    assert!(
        r.events().iter().any(|e| matches!(
            e,
            Input::Controller {
                active: 1,
                buttons: 0,
                ..
            }
        )),
        "guest pad neutralized once guest goes silent: {:?}",
        r.events()
    );
    assert_eq!(r.core.stale_due(), None);
    assert_eq!(r.core.wait(r.at(4300)), Some(FEEDBACK_POLL));
}

#[test]
fn a_slow_injector_call_is_not_the_hosts_queue_delay() {
    // SendInput can take milliseconds for a click (Windows' own handling, not the host's). That is
    // reported as the injector's time, not as the queue's.
    let mut r = rig(u32::MAX);
    r.rec.slow_apply(Duration::from_millis(15));
    let mut took = Duration::ZERO;
    for i in 0..4 {
        took = took.max(r.deliver(&format!(
            r#"{{"v":1,"type":"mouse-button","button":0,"down":{}}}"#,
            i % 2 == 0
        )));
    }
    let summary = r.core.summary();
    assert_eq!(summary.queued, 4);
    assert!(summary.apply_max_us >= 15_000, "{summary:?}");
    // Each delivery took its queue delay plus a call of at least 15 ms: a queue delay that
    // counted the call would leave no room for it, however long the machine held this thread.
    let took_us = took.as_micros() as u64;
    assert!(
        summary.queue_max_us + 15_000 <= took_us,
        "{summary:?} {took_us}"
    );
    // The message was taken off the queue as it arrived.
    assert_eq!(summary.wait_max_us, 0, "{summary:?}");
    assert_eq!(summary.slow_calls, 4);
}

#[test]
fn slow_calls_are_all_counted_but_only_the_first_few_logged() {
    let mut r = rig(u32::MAX);
    r.rec.slow_apply(Duration::from_millis(3));
    for i in 0..20 {
        r.deliver(&format!(
            r#"{{"v":1,"type":"mouse-button","button":0,"down":{}}}"#,
            i % 2 == 0
        ));
    }
    assert_eq!(r.core.summary().slow_calls, 20);
    assert_eq!(r.core.slow_logged, SLOW_LOGGED);
}

#[test]
fn the_kinds_in_a_slow_call_are_listed_once_each() {
    let events = [key_down(1), key_up(1), key_down(2)];
    assert_eq!(event_kinds(&events), ["Keyboard"]);
    assert!(event_kinds(&[]).is_empty());
}

#[test]
fn a_burst_through_the_worker_reaches_the_injector_without_a_timer_in_the_way() {
    let f = Fixture::new();
    let rec = Recorder::default();
    let make = rec.clone();
    let (handle, rx) = channel();
    let worker = std::thread::spawn(move || run(rx, Box::new(move |_| make.make())));
    handle.bind(session(&f, u32::MAX));
    // The worker is up and has its injector before the messages, and idle.
    handle.input(
        br#"{"v":1,"type":"mouse-move","dx":1,"dy":0}"#.to_vec(),
        false,
    );
    wait_for("the first move", || rec.events().len() == 1);
    // A thread that only waits on a channel, woken beside the worker each time: how long this
    // machine takes to wake a thread right now, which a parallel build stretches to milliseconds.
    let (ping, pings) = mpsc::channel::<Instant>();
    let (woke, wakes) = mpsc::channel::<Duration>();
    let control = std::thread::spawn(move || {
        for sent in pings {
            let _ = woke.send(sent.elapsed());
        }
    });
    let mut baseline = Delays::default();
    std::thread::sleep(Duration::from_millis(50));
    // Single messages to an idle worker, spread so they meet every phase of a timer tick.
    for i in 0..20 {
        ping.send(Instant::now()).unwrap();
        baseline.record(wakes.recv().unwrap());
        handle.input(
            format!(r#"{{"v":1,"type":"mouse-move","dx":{},"dy":1}}"#, i % 5 + 1).into_bytes(),
            false,
        );
        wait_for("the message", || rec.events().len() == 2 + i);
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(ping);
    control.join().unwrap();
    handle.closed();
    let summary = worker.join().unwrap().expect("the worker ran");
    assert_eq!(summary.queued, 21);
    // The median, not a tail, and over the machine's own wake-up time: a loaded machine can hold
    // a thread for milliseconds now and then, but a worker that wakes on a timer tick instead of
    // on the channel holds most messages for 8 to 25 ms more than a thread blocked on a channel.
    let limit = baseline.median_us() + 2_000;
    assert!(
        summary.queue_p50_us < limit && summary.wait_p50_us < limit,
        "{summary:?} baseline_p50_us={}",
        baseline.median_us()
    );
}

#[test]
fn the_delay_percentile_follows_the_bulk_not_the_outlier() {
    let mut d = Delays::default();
    assert_eq!(d.p99_us(), 0);
    for _ in 0..990 {
        d.record(Duration::from_micros(100));
    }
    for _ in 0..10 {
        d.record(Duration::from_millis(20));
    }
    assert_eq!(d.max_us, 20_000);
    // 99 % of 1000 samples are the fast ones.
    assert!((100..=128).contains(&d.p99_us()), "{}", d.p99_us());
    d.record(Duration::from_millis(20));
    assert!(d.p99_us() > 1000, "{}", d.p99_us());
    // A delay beyond the last bucket lands in it rather than overflowing.
    d.record(Duration::MAX);
    assert_eq!(d.max_us, u64::MAX);
}

#[test]
fn a_worker_that_panics_still_releases_held_keys_and_buttons() {
    let f = Fixture::new();
    let rec = Recorder::default();
    let make = rec.clone();
    let (handle, rx) = channel();
    let s = session(&f, u32::MAX);
    let worker = std::thread::spawn(move || run(rx, Box::new(move |_| make.make())));
    handle.bind(s.clone());
    handle.input(
        br#"{"v":1,"type":"key","code":"KeyA","down":true}"#.to_vec(),
        false,
    );
    handle.input(
        br#"{"v":1,"type":"mouse-button","button":0,"down":true}"#.to_vec(),
        false,
    );
    wait_for("both held", || rec.events().len() == 2);
    // The injector fails on the next event, with the key and the button still down.
    rec.panic_once();
    handle.input(
        br#"{"v":1,"type":"key","code":"KeyB","down":true}"#.to_vec(),
        false,
    );
    // The thread survives its panic, releases, and ends; the handle is still open.
    worker.join().unwrap();
    let events = rec.events();
    assert!(events.contains(&button(1, false)), "{events:?}");
    assert!(events.contains(&key_up(0x41)), "{events:?}");
    assert!(events.contains(&key_up(0x42)), "{events:?}");
    assert_eq!(rec.sinks(), (1, 0));
    assert!(
        s.launch
            .warnings
            .snapshot()
            .iter()
            .any(|w| w.code == "input_worker")
    );
    drop(handle);
}

#[test]
fn an_injector_that_cannot_be_made_is_loud_and_tried_again_later() {
    let f = Fixture::new();
    let rec = Recorder::default();
    rec.fail_makes(2);
    let make = rec.clone();
    let t0 = Instant::now();
    let mut core = Core::new(session(&f, u32::MAX), Box::new(move |_| make.make()), t0);
    let ms = |n: u64| t0 + Duration::from_millis(n);
    // Made at the start and failed, so the first key finds no injector.
    core.input(r#"{"v":1,"type":"key","code":"KeyA","down":true}"#, ms(100));
    assert!(rec.events().is_empty());
    assert_eq!(core.summary().dropped, 1);
    // Not again before the retry delay; then one more failure, then it works.
    core.input(r#"{"v":1,"type":"key","code":"KeyB","down":true}"#, ms(600));
    assert!(rec.events().is_empty());
    core.input(
        r#"{"v":1,"type":"key","code":"KeyC","down":true}"#,
        ms(1200),
    );
    assert_eq!(rec.events(), vec![key_down(0x43)]);
    assert_eq!(rec.sinks(), (1, 1));
}

#[test]
fn the_worker_thread_buffers_early_frames_and_releases_when_the_transport_closes() {
    let f = Fixture::new();
    let rec = Recorder::default();
    let make = rec.clone();
    let (handle, rx) = channel();
    let worker = std::thread::spawn(move || run(rx, Box::new(move |_| make.make())));
    // A frame that arrives before the session is bound waits for it.
    handle.input(
        br#"{"v":1,"type":"key","code":"KeyA","down":true}"#.to_vec(),
        false,
    );
    handle.bind(session(&f, u32::MAX));
    handle.input(
        br#"{"v":1,"type":"key","code":"KeyB","down":true}"#.to_vec(),
        false,
    );
    // A binary frame is not part of the protocol.
    handle.input(vec![1, 2, 3], true);
    handle.closed();
    worker.join().unwrap();
    assert_eq!(
        rec.events(),
        vec![key_down(0x41), key_down(0x42), key_up(0x41), key_up(0x42)]
    );
    assert_eq!(rec.sinks(), (1, 0));
}

#[test]
fn the_input_channel_closing_releases_and_dropping_every_handle_ends_the_worker() {
    let f = Fixture::new();
    let rec = Recorder::default();
    let make = rec.clone();
    let (handle, rx) = channel();
    let worker = std::thread::spawn(move || run(rx, Box::new(move |_| make.make())));
    handle.bind(session(&f, u32::MAX));
    handle.input(
        br#"{"v":1,"type":"mouse-button","button":0,"down":true}"#.to_vec(),
        false,
    );
    handle.channel_closed("input");
    drop(handle);
    worker.join().unwrap();
    assert_eq!(rec.events(), vec![button(1, true), button(1, false)]);
}

#[test]
fn the_histogram_buckets_are_exact_below_eight_and_a_quarter_octave_above() {
    for (us, bucket) in [(0, 0), (7, 7), (8, 8), (9, 8), (10, 9), (15, 11), (16, 12)] {
        assert_eq!(Delays::bucket(us), bucket, "{us} us");
    }
    assert_eq!(Delays::bucket(u64::MAX), BUCKETS - 1);
    assert_eq!(BUCKETS - 1, 155);
    // Every value is within its bucket's upper edge, which is under 25 % above it.
    let mut x = 0u64;
    while x < 5_000_000 {
        let upper = Delays::upper(Delays::bucket(x));
        assert!(x <= upper, "{x} us above its bucket's edge {upper}");
        assert!(
            (upper as f64) < 1.25 * x as f64 + 1.0,
            "{x} us, edge {upper}"
        );
        x += 1 + x / 97;
    }
}

/// A co-op player's WebRTC input drives its slot's pad and nothing else: its
/// first pad becomes the slot's, a keyboard is dropped and said once, and the
/// slot's rumble reaches the device's pad. A launch whose session the host
/// no longer has gets no sink, never one that reaches the desktop.
#[test]
fn a_co_op_players_input_drives_only_its_slots_pad() {
    use butterpollo_config::config::Config;
    use butterpollo_session::state::App;
    use butterpollo_stream::nucleus::{Admission, Game, fake};
    use butterpollo_win_io::input::PadReport;
    let f = Fixture::new();
    let h = f.host.clone();
    let pc = Arc::new(fake::Pc::installed());
    h.nucleus.use_pc(pc.clone());
    let apps = [App {
        name: "Portal 2".into(),
        cmd: format!("\"{}\"", fake::EXE),
        working_dir: String::new(),
        prep: Vec::new(),
        computed_id: None,
        aliases: Vec::new(),
        extra: Default::default(),
    }];
    let entry = h.nucleus.entries(&apps, "").remove(0);
    let mut launch = f.launch(f.client(u32::MAX), Role::Stream);
    let seat = h
        .nucleus
        .admit(Admission {
            launch: &launch.id,
            client: &launch.client,
            game: Game::Coop(&entry),
            size: (1920, 1080),
            config: &Config::default(),
            warnings: Default::default(),
            release_parked: &|| Ok(()),
            instances: None,
        })
        .unwrap();
    launch.nucleus = Some(seat);
    let session = Session::new(launch, Negotiated::default());
    let t0 = Instant::now();
    let make = h.clone();
    let mut core = Core::new(
        session.clone(),
        Box::new(move |s| CoopSink::create(&make, s)),
        t0,
    );
    let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
    let log = sent.clone();
    core.control = Some(Box::new(move |data| {
        log.lock()
            .unwrap()
            .push(serde_json::from_slice(&data).unwrap());
        true
    }));
    let at = |ms| t0 + Duration::from_millis(ms);
    core.gamepad(
        r#"{"v":2,"type":"gamepad-connected","controllerId":7,"id":"Pad","mapping":"standard","buttons":17,"axes":4,"dualRumble":true,"triggerRumble":true}"#,
        at(0),
    );
    core.gamepad(
        &format!(
            r#"{{"v":2,"type":"gamepad-state","controllerId":7,"seq":1,"buttons":{A},"leftTrigger":0,"rightTrigger":0,"leftStickX":0,"leftStickY":0,"rightStickX":0,"rightStickY":0}}"#
        ),
        at(5),
    );
    for _ in 0..2 {
        core.input(r#"{"v":1,"type":"key","code":"KeyA","down":true}"#, at(6));
    }
    let instance = pc.last();
    let inputs = instance.inputs.lock().unwrap().clone();
    assert_eq!(inputs.len(), 1, "{inputs:?}");
    assert!(
        matches!(inputs[0], (0, Input::Controller { id: 0, active: 0b11, buttons, .. }) if buttons != 0),
        "{inputs:?}"
    );
    let dropped: Vec<_> = session
        .launch
        .warnings
        .snapshot()
        .into_iter()
        .filter(|w| w.code.starts_with("coop_"))
        .map(|w| w.code)
        .collect();
    assert_eq!(dropped, ["coop_keyboard_mouse"]);
    // Slot 0's rumble, and slot 1's, which is not this player's.
    let rumble = |id| PadReport::Feedback {
        id,
        kind: RUMBLE_DATA,
        data: vec![0xff, 0xff, 0x00, 0x80],
    };
    instance
        .reports
        .lock()
        .unwrap()
        .extend([(1, rumble(0)), (0, rumble(0))]);
    assert!(core.poll(at(20)));
    let rumble: Vec<_> = sent
        .lock()
        .unwrap()
        .iter()
        .filter(|m| m["type"] == "rumble")
        .cloned()
        .collect();
    assert_eq!(rumble.len(), 1, "{rumble:?}");
    assert_eq!(rumble[0]["controllerId"], 7);
    assert_eq!(rumble[0]["strongMagnitude"], 1.0);
    // A session the registry no longer has: no sink at all.
    let mut gone = f.launch(f.client(u32::MAX), Role::Stream);
    gone.nucleus = Some(butterpollo_session::session::Seat {
        session: seat.session + 1,
        slot: 0,
    });
    let error = CoopSink::create(&h, &Session::new(gone, Negotiated::default()))
        .err()
        .unwrap();
    assert!(
        format!("{error:#}").contains("the co-op session ended"),
        "{error:#}"
    );
}
