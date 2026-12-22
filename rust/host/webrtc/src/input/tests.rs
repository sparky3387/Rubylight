//! Tests for WebRTC input translation, permissions, mouse mode and worker behaviour.

use super::*;
use butterpollo_media_policy::rtsp::Negotiated;
use butterpollo_session::session::Role;
use butterpollo_stream::state::test_support::Fixture;
use serde_json::Value;
use std::sync::Mutex;

mod guests;
mod worker;

const PAD: u32 = 1 << 8;
const MOUSE: u32 = 1 << 11;
const KEYBOARD: u32 = 1 << 12;
const START: u32 = 1 << 7;
const A: u32 = 1;
const X: u32 = 1 << 2;

struct Rig {
    _f: Fixture,
    rec: Recorder,
    core: Core,
    sent: Arc<Mutex<Vec<Value>>>,
    t0: Instant,
}

fn session(f: &Fixture, perm: u32) -> Arc<Session> {
    Session::new(
        f.launch(f.client(perm), Role::Stream),
        Negotiated {
            width: 1920,
            height: 1080,
            ..Negotiated::default()
        },
    )
}

fn rig(perm: u32) -> Rig {
    let f = Fixture::new();
    let session = session(&f, perm);
    let rec = Recorder::default();
    let t0 = Instant::now();
    let make = rec.clone();
    let mut core = Core::new(session, Box::new(move |_| make.make()), t0);
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = sent.clone();
    core.control = Some(Box::new(move |data| {
        log.lock()
            .unwrap()
            .push(serde_json::from_slice(&data).unwrap());
        true
    }));
    Rig {
        _f: f,
        rec,
        core,
        sent,
        t0,
    }
}

impl Rig {
    fn at(&self, ms: u64) -> Instant {
        self.t0 + Duration::from_millis(ms)
    }

    fn pad(&mut self, id: u32, ms: u64) {
        let text = format!(
            r#"{{"v":2,"type":"gamepad-connected","controllerId":{id},"id":"Pad","mapping":"standard","buttons":17,"axes":4,"dualRumble":true,"triggerRumble":true}}"#
        );
        self.core.gamepad(&text, self.at(ms));
    }

    fn state(&mut self, id: u32, seq: u64, buttons: u32, stick_x: f64, ms: u64) {
        let text = format!(
            r#"{{"v":2,"type":"gamepad-state","controllerId":{id},"seq":{seq},"buttons":{buttons},"leftTrigger":0,"rightTrigger":0,"leftStickX":{stick_x},"leftStickY":0,"rightStickX":0,"rightStickY":0}}"#
        );
        self.core.gamepad(&text, self.at(ms));
    }

    fn input(&mut self, text: &str) {
        self.core.input(text, self.at(0));
    }

    /// An `input` message as the worker handles it: received, taken off the queue at once, then
    /// handled, so the wait and queue delays are measured. Returns how long that took from
    /// receipt, which bounds every delay it recorded however long the machine held this thread.
    fn deliver(&mut self, text: &str) -> Duration {
        let received = Instant::now();
        self.core.dequeued = Some(received);
        self.core.input(text, received);
        received.elapsed()
    }

    fn events(&self) -> Vec<Input> {
        self.rec.events()
    }

    fn sent(&self, kind: &str) -> Vec<Value> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m["type"] == kind)
            .cloned()
            .collect()
    }

    fn warned(&self, code: &str) -> bool {
        self.core
            .session
            .launch
            .warnings
            .snapshot()
            .iter()
            .any(|w| w.code == code)
    }

    /// Hold Start for 800 ms on pad `id`, then let go: mouse mode toggles.
    fn toggle_mouse_mode(&mut self, id: u32, seq: u64, ms: u64) {
        self.state(id, seq, START, 0., ms);
        self.state(id, seq + 1, 0, 0., ms + 800);
    }
}

fn key_down(key: u16) -> Input {
    Input::Keyboard {
        key,
        modifiers: 0,
        flags: 0,
        down: true,
    }
}

fn key_up(key: u16) -> Input {
    Input::Keyboard {
        key,
        modifiers: 0,
        flags: 0,
        down: false,
    }
}

fn button(button: u8, down: bool) -> Input {
    Input::MouseButton { button, down }
}

#[test]
fn a_pad_announced_on_both_channels_is_plugged_in_once() {
    let mut r = rig(u32::MAX);
    // The control channel and the gamepad channel each carry the same announcement.
    r.pad(3, 0);
    r.state(3, 1, A, 1., 5);
    r.pad(3, 10);
    r.state(3, 2, A, 1., 15);
    let events = r.events();
    let arrivals = events
        .iter()
        .filter(|e| matches!(e, Input::Arrival { .. }))
        .count();
    assert_eq!(arrivals, 1, "{events:?}");
    // No neutral state in between either: the pad was never unplugged.
    assert!(
        events
            .iter()
            .all(|e| !matches!(e, Input::Controller { active: 0, .. })),
        "{events:?}"
    );
    assert_eq!(r.core.pads.active_mask(), 1);
}

#[test]
fn a_gamepad_arrives_reports_and_leaves_through_the_injector() {
    let mut r = rig(u32::MAX);
    r.pad(3, 0);
    r.state(3, 1, A, 1., 10);
    r.core.gamepad(
        r#"{"v":2,"type":"gamepad-disconnected","controllerId":3}"#,
        r.at(20),
    );
    let events = r.events();
    assert!(matches!(events[0], Input::Arrival { id: 0, kind: 1, .. }));
    assert!(matches!(
        events[1],
        Input::Controller {
            id: 0,
            active: 1,
            buttons: 0x1000,
            sticks: [32767, ..],
            ..
        }
    ));
    // Neutral with the bit still set, then the bit leaves the mask.
    assert!(matches!(
        events[2],
        Input::Controller {
            active: 1,
            buttons: 0,
            ..
        }
    ));
    assert!(matches!(
        events[3],
        Input::Controller {
            active: 0,
            buttons: 0,
            ..
        }
    ));
    assert_eq!(events.len(), 4);
    assert_eq!(r.core.pads.active_mask(), 0);
}

#[test]
fn a_stale_snapshot_is_dropped_and_a_keepalive_changes_nothing() {
    let mut r = rig(u32::MAX);
    r.pad(0, 0);
    r.state(0, 5, A, 0., 1);
    assert_eq!(r.events().len(), 2);
    // An older sequence number must not undo the newer state.
    r.state(0, 4, 0, 0., 2);
    r.state(0, 5, 0, 0., 3);
    assert_eq!(r.events().len(), 2);
    assert_eq!(r.core.summary().gamepad_ignored, 2);
    assert_eq!(r.core.pads.stale_states(0), 2);
    // The 250 ms keepalive repeats the state: nothing new for the injector.
    r.state(0, 6, A, 0., 250);
    r.state(0, 7, A, 0., 500);
    assert_eq!(r.events().len(), 2);
    // A change goes straight through.
    r.state(0, 8, 0, 0., 510);
    assert_eq!(r.events().len(), 3);
}

#[test]
fn rumble_reaches_the_client_scaled_to_zero_to_one() {
    let mut r = rig(u32::MAX);
    r.pad(7, 0);
    // The driver's low motor at full, the high motor at half.
    r.rec
        .post_feedback(0, RUMBLE_DATA, &[0xff, 0xff, 0x00, 0x80]);
    assert!(r.core.poll(r.at(8)));
    let rumble = r.sent("rumble");
    assert_eq!(rumble.len(), 1);
    assert_eq!(rumble[0]["v"], 2);
    assert_eq!(rumble[0]["controllerId"], 7);
    assert_eq!(rumble[0]["controllerSlot"], 0);
    assert_eq!(rumble[0]["strongMagnitude"], 1.0);
    let weak = rumble[0]["weakMagnitude"].as_f64().unwrap();
    assert!((weak - 32768. / 65535.).abs() < 1e-9, "{weak}");
    // An Xbox report carries the trigger motors as well, as on the GameStream path.
    r.rec
        .post_feedback(0, 4, &[0, 0, 0, 0, 0xff, 0xff, 0x00, 0x00]);
    assert!(r.core.poll(r.at(20)));
    let rumble = r.sent("rumble");
    assert_eq!(rumble.len(), 3);
    assert_eq!(rumble[2]["leftTrigger"], 1.0);
    assert_eq!(rumble[2]["rightTrigger"], 0.0);
    // An idle pad sends nothing.
    assert!(r.core.poll(r.at(40)));
    assert_eq!(r.sent("rumble").len(), 3);
    assert_eq!(r.core.summary().rumble_sent, 3);
}

#[test]
fn rumble_the_host_forbids_or_a_pad_without_motors_is_not_sent() {
    let mut r = rig(u32::MAX);
    r.pad(0, 0);
    r.rec.forbid_feedback(RUMBLE_DATA);
    r.rec.post_feedback(0, RUMBLE_DATA, &[1, 0, 1, 0]);
    r.core.poll(r.at(8));
    assert!(r.sent("rumble").is_empty());
    // A pad that announced no rumble gets none; slot 5 has no pad at all.
    let mut r = rig(u32::MAX);
    r.core.gamepad(
        r#"{"v":2,"type":"gamepad-connected","controllerId":1,"id":"Pad","mapping":"","buttons":17}"#,
        r.at(0),
    );
    r.rec.post_feedback(0, RUMBLE_DATA, &[1, 0, 1, 0]);
    r.rec.post_feedback(5, RUMBLE_DATA, &[1, 0, 1, 0]);
    r.core.poll(r.at(8));
    assert!(r.sent("rumble").is_empty());
}

#[test]
fn mouse_mode_toggles_ticks_and_tells_the_client() {
    let mut r = rig(u32::MAX);
    r.pad(2, 0);
    // A plugged pad needs no pointer tick.
    assert_eq!(r.core.pads.next_tick(), None);
    r.toggle_mouse_mode(2, 1, 100);
    let modes = r.sent("mouse-mode");
    assert_eq!(modes.len(), 1);
    assert_eq!(modes[0]["v"], 2);
    assert_eq!(modes[0]["controllerId"], 2);
    assert_eq!(modes[0]["controllerSlot"], 0);
    assert_eq!(modes[0]["active"], true);
    assert!(r.core.pads.mouse_mode(2));
    // The stick drives the pointer, once per 50 ms and not before.
    r.state(2, 3, 0, 1., 910);
    let started = r.core.session.started;
    assert_eq!(
        r.core
            .session
            .stats
            .last_input
            .ms_ago(started, r.at(910))
            .mouse,
        Some(0),
        "deflecting the stick in mouse mode records client mouse activity"
    );
    let before = r.events().len();
    assert!(r.core.pads.next_tick().is_some());
    assert!(r.core.poll(r.at(920)));
    assert_eq!(r.events().len(), before, "the tick is not due yet");
    assert!(r.core.poll(r.at(960)));
    assert_eq!(
        r.core
            .session
            .stats
            .last_input
            .ms_ago(started, r.at(960))
            .mouse,
        Some(50),
        "synthetic 50 ms pointer ticks must not advance last_input_ms_ago"
    );
    let moved: Vec<_> = r
        .events()
        .into_iter()
        .filter_map(|e| match e {
            Input::Relative { x, y } => Some((x, y)),
            _ => None,
        })
        .collect();
    assert_eq!(moved.len(), 1);
    assert!(moved[0].0 > 0 && moved[0].1 == 0);
    // Leaving the mode says so and stops the tick.
    r.toggle_mouse_mode(2, 4, 1000);
    let modes = r.sent("mouse-mode");
    assert_eq!(modes.len(), 2);
    assert_eq!(modes[1]["active"], false);
    assert_eq!(r.core.pads.next_tick(), None);

    // Disconnecting a pad while holding a button and reconnecting an idle pad in the same slot
    // must not advance `last_input_ms_ago.controller` on disconnect or the new pad's neutral report.
    // (`toggle_mouse_mode(2, 4, 1000)` finishes its release at t = 1800 ms.)
    r.state(2, 6, A, 0., 2000);
    assert_eq!(
        r.core
            .session
            .stats
            .last_input
            .ms_ago(started, r.at(2000))
            .controller,
        Some(0)
    );
    r.core.gamepad(
        r#"{"v":2,"type":"gamepad-disconnected","controllerId":2}"#,
        r.at(2200),
    );
    r.pad(3, 2300);
    r.state(3, 1, 0, 0., 2400);
    assert_eq!(
        r.core
            .session
            .stats
            .last_input
            .ms_ago(started, r.at(2500))
            .controller,
        Some(500),
        "disconnect and idle reconnect into reused slot must not advance controller timestamp"
    );
}

#[test]
fn an_idle_session_wakes_only_to_see_whether_it_is_stopping() {
    let mut r = rig(u32::MAX);
    let now = r.at(0);
    // The injector exists, so the session stopping must be noticed; no pointer, repeat or
    // rumble timer runs.
    assert_eq!(r.core.wait(now), Some(STOP_POLL));
    r.input(r#"{"v":1,"type":"key","code":"KeyA","down":true}"#);
    assert_eq!(r.core.wait(now), Some(STOP_POLL));
    r.input(r#"{"v":1,"type":"key","code":"KeyA","down":false}"#);
    assert_eq!(r.core.wait(now), Some(STOP_POLL));
    // With no injector and nothing held there is nothing to give up and nothing to wake for.
    let f = Fixture::new();
    let rec = Recorder::default();
    rec.fail_makes(1);
    let make = rec.clone();
    let core = Core::new(session(&f, u32::MAX), Box::new(move |_| make.make()), now);
    assert_eq!(core.wait(now), None);
    // A plugged pad is polled for rumble, but never ticked for the pointer.
    r.pad(0, 0);
    assert_eq!(r.core.wait(now), Some(Duration::ZERO));
    assert_eq!(r.core.pads.next_tick(), None);
}

#[test]
fn simulated_buttons_are_released_on_leaving_mouse_mode_and_on_disconnect() {
    let mut r = rig(u32::MAX);
    r.pad(1, 0);
    r.toggle_mouse_mode(1, 1, 0);
    // A is the left button; X the middle one.
    r.state(1, 3, A | X, 0., 900);
    let down = r
        .events()
        .into_iter()
        .filter(|e| matches!(e, Input::MouseButton { down: true, .. }))
        .count();
    assert_eq!(down, 2);
    assert!(!r.core.channel.held().is_empty());
    // Leaving the mode with them held lets them go.
    r.state(1, 4, A | X | START, 0., 1000);
    r.state(1, 5, A | X, 0., 1800);
    let up = r
        .events()
        .into_iter()
        .filter(|e| matches!(e, Input::MouseButton { down: false, .. }))
        .count();
    assert_eq!(up, 2);
    assert!(r.core.channel.held().is_empty());
    // The same when the pad goes away in mouse mode.
    r.state(1, 6, 0, 0., 1810);
    r.rec.clear();
    r.toggle_mouse_mode(1, 7, 2000);
    r.state(1, 9, A, 0., 2900);
    assert!(!r.core.channel.held().is_empty());
    r.core.gamepad(
        r#"{"v":2,"type":"gamepad-disconnected","controllerId":1}"#,
        r.at(3000),
    );
    assert!(r.events().contains(&button(1, false)));
    assert!(r.core.channel.held().is_empty());
    assert_eq!(r.sent("mouse-mode").last().unwrap()["active"], false);
}

#[test]
fn each_keyboard_and_mouse_message_reaches_the_injector() {
    let mut r = rig(u32::MAX);
    for text in [
        r#"{"v":1,"type":"key","code":"KeyA","down":true}"#,
        r#"{"v":1,"type":"key","code":"NumpadEnter","down":true}"#,
        r#"{"v":1,"type":"text","text":"héllo"}"#,
        r#"{"v":1,"type":"mouse-move","dx":3,"dy":-4}"#,
        r#"{"v":1,"type":"mouse-position","x":0.5,"y":0.25}"#,
        r#"{"v":1,"type":"mouse-button","button":2,"down":true}"#,
        r#"{"v":1,"type":"wheel","dx":0,"dy":120}"#,
        r#"{"v":1,"type":"wheel","dx":-120,"dy":0}"#,
    ] {
        r.input(text);
    }
    assert_eq!(
        r.events(),
        vec![
            key_down(0x41),
            Input::Keyboard {
                key: 0x0d,
                modifiers: 0x10,
                flags: 0,
                down: true
            },
            Input::Text("héllo".into()),
            Input::Relative { x: 3, y: -4 },
            Input::Absolute {
                x: 960,
                y: 270,
                width: 1920,
                height: 1080
            },
            // DOM button 2 is the right one, Moonlight's 3.
            button(3, true),
            // DOM down is positive, Moonlight's up is.
            Input::Scroll {
                amount: -120,
                horizontal: false
            },
            Input::Scroll {
                amount: -120,
                horizontal: true
            },
        ]
    );
}

#[test]
fn unknown_codes_and_bad_messages_are_dropped_and_counted() {
    let mut r = rig(u32::MAX);
    r.input(r#"{"v":1,"type":"key","code":"Fn","down":true}"#);
    r.input(r#"{"v":1,"type":"key","code":"Hyper","down":true}"#);
    r.input(r#"{"v":1,"type":"text","text":"123456789012345678901234567890123"}"#);
    r.input(r#"{"v":1,"type":"mouse-button","button":5,"down":true}"#);
    r.input("not json");
    assert!(r.events().is_empty());
    let summary = r.core.summary();
    assert_eq!(summary.unknown_codes, 2);
    assert_eq!(summary.invalid, 3);
    assert_eq!(summary.input_messages, 5);
    // 32 characters are fine.
    r.input(&format!(
        r#"{{"v":1,"type":"text","text":"{}"}}"#,
        "x".repeat(32)
    ));
    assert_eq!(r.events().len(), 1);
}

#[test]
fn the_devices_permission_bits_gate_keyboard_mouse_and_gamepad() {
    // Only the keyboard.
    let mut r = rig(KEYBOARD);
    r.input(r#"{"v":1,"type":"key","code":"KeyA","down":true}"#);
    r.input(r#"{"v":1,"type":"mouse-move","dx":1,"dy":1}"#);
    r.input(r#"{"v":1,"type":"mouse-button","button":0,"down":true}"#);
    r.input(r#"{"v":1,"type":"wheel","dx":0,"dy":1}"#);
    r.pad(0, 0);
    assert_eq!(r.events(), vec![key_down(0x41)]);
    assert_eq!(r.core.summary().dropped, 4);
    // Say so on the stream card, naming the permission to turn on.
    assert!(r.warned("input_permission_mouse"));
    assert!(r.warned("input_permission_controller"));
    assert!(!r.warned("input_permission_keyboard"));
    // A blocked button is never held, so it is never released either.
    r.core.release_held(r.at(1));
    assert_eq!(r.events(), vec![key_down(0x41), key_up(0x41)]);
    // Only the mouse and the gamepad.
    let mut r = rig(MOUSE | PAD);
    r.input(r#"{"v":1,"type":"key","code":"KeyA","down":true}"#);
    r.input(r#"{"v":1,"type":"text","text":"a"}"#);
    r.input(r#"{"v":1,"type":"mouse-move","dx":2,"dy":0}"#);
    r.pad(0, 0);
    assert_eq!(r.events().len(), 2);
    assert!(matches!(r.events()[0], Input::Relative { x: 2, y: 0 }));
    assert!(matches!(r.events()[1], Input::Arrival { .. }));
    assert!(r.warned("input_permission_keyboard"));
    // A device with nothing allowed sends nothing through.
    let mut r = rig(0);
    r.input(r#"{"v":1,"type":"mouse-move","dx":2,"dy":0}"#);
    r.pad(0, 0);
    assert!(r.events().is_empty());
    // A pad without the mouse bit may toggle mouse mode, but the pointer events and buttons it
    // would simulate are refused like any other mouse input.
    let mut r = rig(PAD);
    r.pad(0, 0);
    r.toggle_mouse_mode(0, 1, 0);
    r.state(0, 3, A, 0., 900);
    assert!(
        !r.events()
            .iter()
            .any(|e| matches!(e, Input::MouseButton { .. }))
    );
    assert!(r.core.channel.held().is_empty());
}

#[test]
fn a_closed_input_channel_releases_every_held_key_and_button() {
    let mut r = rig(u32::MAX);
    r.input(r#"{"v":1,"type":"key","code":"ShiftLeft","down":true}"#);
    r.input(r#"{"v":1,"type":"key","code":"KeyW","down":true}"#);
    r.input(r#"{"v":1,"type":"key","code":"KeyA","down":true}"#);
    r.input(r#"{"v":1,"type":"key","code":"KeyA","down":false}"#);
    r.input(r#"{"v":1,"type":"mouse-button","button":0,"down":true}"#);
    r.rec.clear();
    r.core.release_held(r.at(1));
    // Buttons first, then keys; the key that was let go is not released twice.
    assert_eq!(
        r.events(),
        vec![button(1, false), key_up(0x57), key_up(0xa0)]
    );
    // Nothing is left to release.
    r.rec.clear();
    r.core.release_held(r.at(2));
    assert!(r.events().is_empty());
}

#[test]
fn the_end_of_the_stream_releases_keys_buttons_and_pads_and_drops_the_injector() {
    let mut r = rig(u32::MAX);
    r.pad(0, 0);
    r.toggle_mouse_mode(0, 1, 0);
    r.state(0, 3, A, 0., 900);
    r.input(r#"{"v":1,"type":"key","code":"KeyW","down":true}"#);
    assert_eq!(r.rec.sinks(), (1, 1));
    r.rec.clear();
    r.core.finish(r.at(1000));
    let events = r.events();
    assert!(events.contains(&button(1, false)));
    assert!(events.contains(&key_up(0x57)));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Input::Controller { active: 0, .. }))
    );
    assert_eq!(r.rec.sinks(), (1, 0), "the injector is dropped");
    assert_eq!(r.core.pads.active_mask(), 0);
    assert!(r.core.channel.held().is_empty());
}

#[test]
fn a_stopping_session_ends_the_worker_without_waiting_for_the_transport() {
    let mut r = rig(u32::MAX);
    assert!(r.core.poll(r.at(1)));
    r.core.session.stop();
    assert!(!r.core.poll(r.at(2)));

    // In the real loop: nothing is held and the transport never says it closed, yet the
    // injector goes and the worker ends.
    let f = Fixture::new();
    let rec = Recorder::default();
    let make = rec.clone();
    let (handle, rx) = channel();
    let s = session(&f, u32::MAX);
    let worker = std::thread::spawn(move || run(rx, Box::new(move |_| make.make())));
    handle.bind(s.clone());
    wait_for("the injector made", || rec.sinks() == (1, 1));
    s.stop();
    wait_for("the injector dropped", || rec.sinks() == (1, 0));
    worker.join().unwrap();
    // The handle outlived the worker: only the stopping session ended it.
    drop(handle);
}

/// Poll `condition` for up to thirty seconds: long enough for a machine under a parallel build,
/// and it returns as soon as the condition holds.
fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_device_without_the_controller_bit_gets_no_slot_no_mouse_mode_and_no_timers() {
    let mut r = rig(MOUSE | KEYBOARD);
    let idle = r.core.wait(r.at(0));
    r.pad(0, 0);
    r.toggle_mouse_mode(0, 1, 100);
    r.state(0, 3, A, 1., 1000);
    assert!(r.events().is_empty());
    assert!(r.sent("mouse-mode").is_empty());
    assert_eq!(r.core.pads.active_mask(), 0);
    assert!(!r.core.pads.mouse_mode(0));
    assert_eq!(r.core.pads.next_tick(), None);
    assert_eq!(r.core.wait(r.at(1000)), idle);
    assert!(r.warned("input_permission_controller"));
    let summary = r.core.summary();
    assert_eq!(summary.gamepad_messages, 4);
    assert_eq!(summary.dropped, 4);
    // The keyboard and mouse it may use still work.
    r.input(r#"{"v":1,"type":"mouse-move","dx":2,"dy":0}"#);
    assert_eq!(r.events().len(), 1);
}

#[test]
fn quick_suspend_releases_held_keys_and_stops_rumble() {
    let mut r = rig(u32::MAX);
    r.pad(0, 0);
    r.state(0, 1, A, 0., 5);
    r.input(r#"{"v":1,"type":"key","code":"KeyW","down":true}"#);
    assert!(!r.core.channel.held().is_empty());

    r.rec
        .post_feedback(0, RUMBLE_DATA, &[0xff, 0xff, 0x80, 0x80]);
    assert!(r.core.poll(r.at(10)));
    assert_eq!(r.sent("rumble").len(), 1);
    assert_eq!(r.sent("rumble")[0]["strongMagnitude"], 1.0);

    r.rec.clear();
    r.rec.set_suspended(true);
    r.rec
        .post_feedback(0, RUMBLE_DATA, &[0x40, 0x40, 0x40, 0x40]);
    assert!(r.core.poll(r.at(20)));
    assert!(r.core.channel.held().is_empty());
    assert_eq!(
        r.events(),
        [
            Input::Controller {
                id: 0,
                active: 1,
                buttons: 0,
                left_trigger: 0,
                right_trigger: 0,
                sticks: [0; 4],
            },
            key_up(0x57),
        ]
    );
    let rumbles = r.sent("rumble");
    assert_eq!(
        rumbles.len(),
        3,
        "only the main and trigger stop rumbles go out while suspended"
    );
    assert_eq!(rumbles[1]["strongMagnitude"], 0.0);
    assert_eq!(rumbles[1]["weakMagnitude"], 0.0);
    assert_eq!(rumbles[2]["leftTrigger"], 0.0);
    assert_eq!(rumbles[2]["rightTrigger"], 0.0);

    // Pre-suspend rumble was drained while suspended, so resuming does not vibrate stale motors.
    r.rec.set_suspended(false);
    assert!(r.core.poll(r.at(30)));
    assert_eq!(r.sent("rumble").len(), 3);
}

#[test]
fn cursor_channel_streams_binary_shapes_positions_and_fans_out_to_guests() {
    use butterpollo_input_policy::client_cursor::{CursorPosition, CursorShape, Pointer};

    let mut r = rig(u32::MAX);
    let owner_bin = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let owner_log = owner_bin.clone();
    r.core.control_binary = Some(Box::new(move |data| {
        owner_log.lock().unwrap().push(data);
        true
    }));

    // Request is ignored if the host did not offer client cursor.
    r.core.cursor_request(true, true, false);
    assert!(!r.core.session.client_cursor.active());

    // Offered request activates ClientCursor and arms the cursor poll deadline.
    r.core.cursor_request(true, true, true);
    assert!(r.core.session.client_cursor.active());
    assert!(r.core.wait(r.at(0)).unwrap() <= CURSOR_POLL);

    let pixels_a: Arc<[u8]> = Arc::from(vec![255u8; 4 * 4 * 4]);
    let ptr_a = Pointer {
        width: 4,
        height: 4,
        hotspot: [1, 2],
        logic: false,
        pixels: &pixels_a,
    };
    r.core.session.client_cursor.note_with_position(
        Some(ptr_a),
        "",
        Some([480, 540]),
        (1920, 1080),
    );
    assert!(r.core.poll(r.at(10)));

    let owner_frames = owner_bin.lock().unwrap().clone();
    assert_eq!(owner_frames.len(), 2, "shape + position");
    assert_eq!(
        u16::from_le_bytes([owner_frames[0][0], owner_frames[0][1]]),
        CURSOR_SHAPE_MESSAGE_TYPE
    );
    let shape_a = CursorShape::decode(&owner_frames[0][2..]).unwrap();
    let id_a = match shape_a {
        CursorShape::Image { id, image } => {
            assert_eq!((image.width, image.height), (4, 4));
            assert_eq!((image.hotspot_x, image.hotspot_y), (1, 2));
            id
        }
        other => panic!("expected Image, got {other:?}"),
    };
    assert_eq!(
        u16::from_le_bytes([owner_frames[1][0], owner_frames[1][1]]),
        CURSOR_POSITION_MESSAGE_TYPE
    );
    let pos_1 = CursorPosition::decode(&owner_frames[1][2..]).unwrap();
    assert!(pos_1.visible);
    assert!((i32::from(pos_1.x_norm) - 16_384).abs() <= 40, "{pos_1:?}");
    assert!((i32::from(pos_1.y_norm) - 32_768).abs() <= 40, "{pos_1:?}");

    // A late-joining view-only guest immediately receives the cached shape image + last position.
    let guest_bin = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let guest_log = guest_bin.clone();
    r.core.cursor_watch_with(
        42,
        Box::new(move |data| {
            guest_log.lock().unwrap().push(data);
            true
        }),
    );
    {
        let frames = guest_bin.lock().unwrap();
        assert_eq!(frames.len(), 2);
        assert!(matches!(
            CursorShape::decode(&frames[0][2..]).unwrap(),
            CursorShape::Image { id, .. } if id == id_a
        ));
        assert_eq!(
            CursorPosition::decode(&frames[1][2..]).unwrap().x_norm,
            pos_1.x_norm
        );
    }

    // Switch to a second cursor image, then back to the first: owner gets SHOW(id_a),
    // and a guest that joined while shape B was active gets IMAGE(id_a) instead of an unknown SHOW.
    let pixels_b: Arc<[u8]> = Arc::from(vec![128u8; 4 * 4 * 4]);
    let ptr_b = Pointer {
        width: 4,
        height: 4,
        hotspot: [0, 0],
        logic: false,
        pixels: &pixels_b,
    };
    r.core.session.client_cursor.note(Some(ptr_b), "");
    assert!(r.core.poll(r.at(40)));

    let guest2_bin = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let guest2_log = guest2_bin.clone();
    r.core.cursor_watch_with(
        43,
        Box::new(move |data| {
            guest2_log.lock().unwrap().push(data);
            true
        }),
    );
    guest2_bin.lock().unwrap().clear();
    owner_bin.lock().unwrap().clear();

    r.core.session.client_cursor.note(Some(ptr_a), "");
    assert!(r.core.poll(r.at(70)));

    assert!(matches!(
        CursorShape::decode(&owner_bin.lock().unwrap()[0][2..]).unwrap(),
        CursorShape::Show { id } if id == id_a
    ));
    assert!(matches!(
        CursorShape::decode(&guest2_bin.lock().unwrap()[0][2..]).unwrap(),
        CursorShape::Image { id, .. } if id == id_a
    ));

    // Disabling client cursor sends Default reset to watching guests and clears active state.
    guest2_bin.lock().unwrap().clear();
    r.core.cursor_request(false, false, true);
    assert!(!r.core.session.client_cursor.active());
    assert!(matches!(
        CursorShape::decode(&guest2_bin.lock().unwrap()[0][2..]).unwrap(),
        CursorShape::Default
    ));

    // Re-enable and verify finish() ends client_cursor cleanly.
    r.core.cursor_request(true, true, true);
    assert!(r.core.session.client_cursor.active());
    r.core.finish(r.at(100));
    assert!(!r.core.session.client_cursor.active());
}

#[test]
fn coalesced_cursor_shape_waits_for_next_due_instead_of_busy_spinning() {
    use butterpollo_input_policy::client_cursor::{INTERVAL, Pointer};

    let mut r = rig(u32::MAX);
    let owner_bin = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let owner_log = owner_bin.clone();
    r.core.control_binary = Some(Box::new(move |data| {
        owner_log.lock().unwrap().push(data);
        true
    }));
    r.core.cursor_request(true, true, true);

    let pixels_a: Arc<[u8]> = Arc::from(vec![255u8; 4 * 4 * 4]);
    let ptr_a = Pointer {
        width: 4,
        height: 4,
        hotspot: [0, 0],
        logic: false,
        pixels: &pixels_a,
    };
    r.core.session.client_cursor.note(Some(ptr_a), "");
    // First shape has never sent yet: wake immediately (emits IMAGE + initial CursorPosition).
    assert_eq!(r.core.wait(r.at(0)), Some(Duration::ZERO));
    assert!(r.core.poll(r.at(0)));
    assert_eq!(owner_bin.lock().unwrap().len(), 2);

    // A second shape within the 16 ms coalescing window stays queued, so wait() must sleep
    // until next_due (capped at CURSOR_POLL) rather than returning ZERO and busy-spinning.
    let pixels_b: Arc<[u8]> = Arc::from(vec![128u8; 4 * 4 * 4]);
    let ptr_b = Pointer {
        width: 4,
        height: 4,
        hotspot: [0, 0],
        logic: false,
        pixels: &pixels_b,
    };
    r.core.session.client_cursor.note(Some(ptr_b), "");
    assert!(r.core.poll(r.at(2)));
    assert_eq!(owner_bin.lock().unwrap().len(), 2, "still coalesced");
    assert!(r.core.session.client_cursor.queued());
    assert!(!r.core.session.client_cursor.pos_queued());
    assert_eq!(r.core.wait(r.at(2)), Some(CURSOR_POLL));
    assert_eq!(
        r.core.wait(r.at(12)),
        Some(INTERVAL - Duration::from_millis(12))
    );
    assert_eq!(r.core.wait(r.at(16)), Some(Duration::ZERO));

    // A queued position still wakes immediately even while a shape is coalesced.
    r.core.session.client_cursor.note_with_position(
        Some(ptr_b),
        "",
        Some([640, 360]),
        (1920, 1080),
    );
    assert_eq!(r.core.wait(r.at(2)), Some(Duration::ZERO));
    assert!(r.core.poll(r.at(16)));
    assert_eq!(owner_bin.lock().unwrap().len(), 4, "shape B + position");
}

#[test]
fn cursor_lru_keeps_active_shapes_bounded_and_recovers_late_guests() {
    use butterpollo_input_policy::client_cursor::{CursorShape, Pointer};
    use std::sync::atomic::AtomicBool;

    fn make_pixels(tag: u8) -> Arc<[u8]> {
        let mut buf = vec![255u8; 4 * 4 * 4];
        buf[0] = tag;
        buf[1] = tag.wrapping_mul(3);
        Arc::from(buf)
    }
    fn pointer_of(pixels: &Arc<[u8]>) -> Pointer<'_> {
        Pointer {
            width: 4,
            height: 4,
            hotspot: [0, 0],
            logic: false,
            pixels,
        }
    }

    let mut r = rig(u32::MAX);
    let owner_bin = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let owner_log = owner_bin.clone();
    r.core.control_binary = Some(Box::new(move |data| {
        owner_log.lock().unwrap().push(data);
        true
    }));
    r.core.cursor_request(true, true, true);

    let pixels_1 = make_pixels(1);
    r.core
        .session
        .client_cursor
        .note(Some(pointer_of(&pixels_1)), "");
    assert!(r.core.poll(r.at(0)));
    let id_1 = match CursorShape::decode(&owner_bin.lock().unwrap()[0][2..]).unwrap() {
        CursorShape::Image { id, .. } => id,
        other => panic!("expected Image, got {other:?}"),
    };

    // Unwatching a guest that never opened `control` is a clean no-op.
    r.core.cursor_unwatch(999);

    // If a watcher's initial send fails, `seen_ids` is not poisoned.
    let g1_open = Arc::new(AtomicBool::new(false));
    let g1_bin = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    {
        let open = g1_open.clone();
        let log = g1_bin.clone();
        r.core.cursor_watch_with(
            10,
            Box::new(move |data| {
                if !open.load(Ordering::Acquire) {
                    return false;
                }
                log.lock().unwrap().push(data);
                true
            }),
        );
    }
    assert_eq!(r.core.cursor_watchers[&10].seen_ids.len(), 0);

    // Once the channel accepts sends, returning to `id_1` delivers `IMAGE(id_1)` instead of `SHOW`.
    g1_open.store(true, Ordering::Release);
    let mut ms = 20u64;
    let pixels_2 = make_pixels(2);
    r.core
        .session
        .client_cursor
        .note(Some(pointer_of(&pixels_2)), "");
    assert!(r.core.poll(r.at(ms)));
    ms += 20;
    g1_bin.lock().unwrap().clear();
    r.core
        .session
        .client_cursor
        .note(Some(pointer_of(&pixels_1)), "");
    assert!(r.core.poll(r.at(ms)));
    assert!(matches!(
        CursorShape::decode(&g1_bin.lock().unwrap()[0][2..]).unwrap(),
        CursorShape::Image { id, .. } if id == id_1
    ));

    // Push past 64 unique shapes while periodically touching `id_1` via SHOW so it stays in the
    // 32-entry LRU without being wiped by a bulk clear.
    for tag in 3u8..=67 {
        ms += 20;
        let pixels = make_pixels(tag);
        r.core
            .session
            .client_cursor
            .note(Some(pointer_of(&pixels)), "");
        assert!(r.core.poll(r.at(ms)));
        if tag.is_multiple_of(15) {
            ms += 20;
            r.core
                .session
                .client_cursor
                .note(Some(pointer_of(&pixels_1)), "");
            assert!(r.core.poll(r.at(ms)));
        }
    }
    assert_eq!(r.core.cursor_images.len(), CURSOR_CACHE_ENTRIES);
    assert_eq!(
        r.core.cursor_watchers[&10].seen_ids.len(),
        CURSOR_CACHE_ENTRIES
    );

    // A late guest joining after >64 shapes still gets `IMAGE(id_1)` when the host switches back
    // to `id_1`, and a guest joining right after that `SHOW` gets `IMAGE(id_1)` as initial replay.
    let g2_bin = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let g2_log = g2_bin.clone();
    r.core.cursor_watch_with(
        11,
        Box::new(move |data| {
            g2_log.lock().unwrap().push(data);
            true
        }),
    );
    g2_bin.lock().unwrap().clear();
    owner_bin.lock().unwrap().clear();

    ms += 20;
    r.core
        .session
        .client_cursor
        .note(Some(pointer_of(&pixels_1)), "");
    assert!(r.core.poll(r.at(ms)));
    assert!(matches!(
        CursorShape::decode(&owner_bin.lock().unwrap()[0][2..]).unwrap(),
        CursorShape::Show { id } if id == id_1
    ));
    assert!(matches!(
        CursorShape::decode(&g2_bin.lock().unwrap()[0][2..]).unwrap(),
        CursorShape::Image { id, .. } if id == id_1
    ));

    let g3_bin = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let g3_log = g3_bin.clone();
    r.core.cursor_watch_with(
        12,
        Box::new(move |data| {
            g3_log.lock().unwrap().push(data);
            true
        }),
    );
    assert!(matches!(
        CursorShape::decode(&g3_bin.lock().unwrap()[0][2..]).unwrap(),
        CursorShape::Image { id, .. } if id == id_1
    ));
}
