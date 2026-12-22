//! Unit tests for virtual HID slots, mouse input translation, cursor wake-up, and Mouse Keys fallback.

use super::super::usbip_pad::UsbPad;
use super::mouse_keys::{
    MKF_AVAILABLE, MKF_MOUSEKEYSON, MouseKeysJournal, VANISH_KEY_GRACE,
    enable_mouse_keys_fallback_in, resolve_vanish_wake, restore_mouse_keys_in, should_wake_cursor,
    should_wake_suppressed_cursor,
};
use super::slot::{SETTLE, State, settled};
use super::*;
use butterpollo_input_policy::virtual_hid::HidMouse;
use std::{
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use windows::Win32::UI::Accessibility::MOUSEKEYS;

fn input(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: u32) -> MOUSEINPUT {
    MOUSEINPUT {
        dx,
        dy,
        mouseData: data,
        dwFlags: flags,
        time: 0,
        dwExtraInfo: 0,
    }
}

/// The steps `hid_ops` writes for `mi`, as a slice.
fn ops(mi: &MOUSEINPUT, single_display: bool) -> Option<Vec<Op>> {
    let mut steps = [Op::Motion(0, 0); MAX_OPS];
    hid_ops(mi, single_display, &mut steps).map(|len| steps[..len].to_vec())
}

#[test]
fn injected_mouse_inputs_become_virtual_mouse_steps() {
    assert_eq!(
        ops(&input(MOUSEEVENTF_MOVE, -3, 4, 0), false),
        Some(vec![Op::Motion(-3, 4)])
    );
    assert_eq!(
        ops(&input(MOUSEEVENTF_LEFTDOWN, 0, 0, 0), false),
        Some(vec![Op::Button(virtual_hid::button::LEFT, true)])
    );
    assert_eq!(
        ops(&input(MOUSEEVENTF_RIGHTUP, 0, 0, 0), false),
        Some(vec![Op::Button(virtual_hid::button::RIGHT, false)])
    );
    assert_eq!(
        ops(&input(MOUSEEVENTF_XDOWN, 0, 0, XBUTTON2 as u32), false),
        Some(vec![Op::Button(virtual_hid::button::FORWARD, true)])
    );
    assert_eq!(
        ops(&input(MOUSEEVENTF_WHEEL, 0, 0, (-120i32) as u32), false),
        Some(vec![Op::Scroll(-120, false)])
    );
    assert_eq!(
        ops(&input(MOUSEEVENTF_HWHEEL, 0, 0, 30), false),
        Some(vec![Op::Scroll(30, true)])
    );
}

#[test]
fn absolute_moves_take_the_virtual_mouse_only_on_a_single_display() {
    let absolute = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    assert_eq!(ops(&input(absolute, 65535, 0, 0), false), None);
    assert_eq!(
        ops(&input(absolute, 65535, 32768, 0), true),
        Some(vec![Op::Absolute(32767, 16384)])
    );
    // The top left corner is 1, not the 0 Windows ignores; the right edge stays the last.
    assert_eq!(
        ops(&input(absolute, 0, 0, 0), true),
        Some(vec![Op::Absolute(1, 1)])
    );
    assert_eq!(
        ops(&input(absolute, -5, 70000, 0), true),
        Some(vec![Op::Absolute(1, 32767)])
    );
}

#[test]
fn every_step_at_once_fits_the_fixed_buffer_in_send_order() {
    // A move and every button down and up, both extended buttons and both wheels in
    // one INPUT: the most steps there are, in the order SendInput would carry them.
    let flags = MOUSEEVENTF_MOVE
        | MOUSEEVENTF_LEFTDOWN
        | MOUSEEVENTF_LEFTUP
        | MOUSEEVENTF_RIGHTDOWN
        | MOUSEEVENTF_RIGHTUP
        | MOUSEEVENTF_MIDDLEDOWN
        | MOUSEEVENTF_MIDDLEUP
        | MOUSEEVENTF_XDOWN
        | MOUSEEVENTF_XUP
        | MOUSEEVENTF_WHEEL
        | MOUSEEVENTF_HWHEEL;
    assert_eq!(
        ops(
            &input(flags, 2, 1, XBUTTON1 as u32 | XBUTTON2 as u32),
            false
        ),
        Some(vec![
            Op::Motion(2, 1),
            Op::Button(virtual_hid::button::LEFT, true),
            Op::Button(virtual_hid::button::LEFT, false),
            Op::Button(virtual_hid::button::RIGHT, true),
            Op::Button(virtual_hid::button::RIGHT, false),
            Op::Button(virtual_hid::button::MIDDLE, true),
            Op::Button(virtual_hid::button::MIDDLE, false),
            Op::Button(virtual_hid::button::BACK, true),
            Op::Button(virtual_hid::button::FORWARD, true),
            Op::Button(virtual_hid::button::BACK, false),
            Op::Button(virtual_hid::button::FORWARD, false),
            Op::Scroll(3, false),
            Op::Scroll(3, true),
        ])
    );
}

#[test]
fn a_device_that_is_not_plugged_in_takes_nothing() {
    static UNUSED: Slot<HidMouse> = Slot::new("test mouse");
    assert!(!UNUSED.ready());
    assert_eq!(UNUSED.with(|mouse| mouse.motion(1, 1)), None);
    UNUSED.acquire();
    UNUSED.release();
    UNUSED.release();
    assert!(!UNUSED.ready());
}

#[test]
fn input_waits_until_windows_delivers_the_first_reports() {
    // Raw input saw the first report 98-112 ms after Windows first asked for one.
    assert!(!settled(Duration::ZERO));
    assert!(!settled(Duration::from_millis(112)));
    assert!(settled(SETTLE));
    assert!(settled(Duration::from_secs(5)));
}

#[test]
fn release_does_not_clobber_plugging_and_no_driver_is_cached() {
    static SLOT: Slot<HidMouse> = Slot::new("test mouse");
    SLOT.acquire();
    SLOT.inner.lock().unwrap().state = State::Plugging;
    SLOT.release();
    assert!(matches!(SLOT.inner.lock().unwrap().state, State::Plugging));

    SLOT.inner.lock().unwrap().state = State::NoDriver { at: Instant::now() };
    assert_eq!(SLOT.plug(|| HidMouse::new("TEST")), Availability::NoDriver);
    SLOT.release();
    assert!(matches!(SLOT.inner.lock().unwrap().state, State::Unplugged));
}

#[test]
fn ready_fast_path_avoids_locking_inner_mutex() {
    static SLOT: Slot<HidMouse> = Slot::new("test mouse");
    // Unplugged (`plugged == false`, `ready_flag == false`): does not lock `inner`.
    {
        let _held = SLOT.inner.lock().unwrap();
        assert!(!SLOT.ready());
    }
    // Steady-state settled (`ready_flag == true`): does not lock `inner`.
    SLOT.ready_flag.store(true, Ordering::Release);
    {
        let _held = SLOT.inner.lock().unwrap();
        assert!(SLOT.ready());
    }
    // Unplugging via `with` when not plugged clears `ready_flag` and `plugged`.
    assert_eq!(SLOT.with(|_| ()), None);
    assert!(!SLOT.ready());
}

#[test]
fn with_clears_plugged_and_retires_pad_after_mid_stream_disconnect() {
    static DISCONNECT_SLOT: Slot<HidMouse> = Slot::new("test disconnect mouse");
    DISCONNECT_SLOT.inner.lock().unwrap().state = State::Plugged {
        pad: UsbPad::stub(),
        attached_at: Instant::now(),
        seen_imported: true,
    };
    DISCONNECT_SLOT.plugged.store(true, Ordering::Release);
    DISCONNECT_SLOT.ready_flag.store(true, Ordering::Release);

    assert_eq!(DISCONNECT_SLOT.with(|_| ()), None);
    assert!(!DISCONNECT_SLOT.ready_flag.load(Ordering::Acquire));
    assert!(!DISCONNECT_SLOT.plugged.load(Ordering::Acquire));
    assert!(matches!(
        DISCONNECT_SLOT.inner.lock().unwrap().state,
        State::Failed { .. }
    ));
    {
        // Subsequent `ready()` fast path must stay lock-free.
        let _held = DISCONNECT_SLOT.inner.lock().unwrap();
        assert!(!DISCONNECT_SLOT.ready());
    }

    // Before first import within the 3 s settle window, `with` returns None without failing.
    static SETTLING_SLOT: Slot<HidMouse> = Slot::new("test settling touchpad");
    SETTLING_SLOT.inner.lock().unwrap().state = State::Plugged {
        pad: UsbPad::stub(),
        attached_at: Instant::now(),
        seen_imported: false,
    };
    SETTLING_SLOT.plugged.store(true, Ordering::Release);
    assert_eq!(SETTLING_SLOT.with(|_| ()), None);
    assert!(SETTLING_SLOT.plugged.load(Ordering::Acquire));
    assert!(matches!(
        SETTLING_SLOT.inner.lock().unwrap().state,
        State::Plugged { .. }
    ));
    // Clean up stub pad without spawning unplug on real usbip.exe.
    SETTLING_SLOT.inner.lock().unwrap().state = State::Unplugged;
    SETTLING_SLOT.plugged.store(false, Ordering::Release);
}

#[test]
fn plug_clears_ready_flag_and_ready_serializes_against_inner_lock() {
    use std::sync::mpsc;

    static PLUG_SLOT: Slot<HidMouse> = Slot::new("test plug mouse");
    PLUG_SLOT.ready_flag.store(true, Ordering::Release);
    PLUG_SLOT.plugged.store(true, Ordering::Release);
    let mut saw_clean_plugging = false;
    let availability = PLUG_SLOT.plug_with_exe(
        || HidMouse::new("TEST"),
        || {
            saw_clean_plugging = !PLUG_SLOT.ready_flag.load(Ordering::Acquire)
                && !PLUG_SLOT.plugged.load(Ordering::Acquire)
                && !PLUG_SLOT.ready()
                && matches!(PLUG_SLOT.inner.lock().unwrap().state, State::Plugging);
            None
        },
    );
    assert_eq!(availability, Availability::NoDriver);
    assert!(
        saw_clean_plugging,
        "entering State::Plugging must clear ready_flag and plugged under inner lock"
    );
    assert!(!PLUG_SLOT.ready());

    // When `plugged` is true and `ready_flag` is false, `ready()` must acquire `inner`
    // (and hold it across any `ready_flag` update) instead of racing an unplug transition.
    static RACE_SLOT: Slot<HidMouse> = Slot::new("test race mouse");
    RACE_SLOT.plugged.store(true, Ordering::Release);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let guard = RACE_SLOT.inner.lock().unwrap();
    let worker = std::thread::spawn(move || {
        entered_tx.send(()).unwrap();
        let result = RACE_SLOT.ready();
        done_tx.send(result).unwrap();
    });
    entered_rx.recv().unwrap();
    assert!(
        done_rx.recv_timeout(Duration::from_millis(30)).is_err(),
        "ready() slow path must wait for inner lock"
    );
    // Simulate an unplug transition while holding `inner`.
    RACE_SLOT.ready_flag.store(false, Ordering::Release);
    RACE_SLOT.plugged.store(false, Ordering::Release);
    drop(guard);
    let result = done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("ready() completes after inner lock releases");
    worker.join().unwrap();
    assert!(!result);
    assert!(!RACE_SLOT.ready_flag.load(Ordering::Acquire));
}

#[test]
fn suppressed_cursor_wake_triggers_on_suppression_or_mouseless_desktop() {
    assert!(!should_wake_suppressed_cursor(0, true));
    assert!(!should_wake_suppressed_cursor(CURSOR_SHOWING.0, true));
    assert!(should_wake_suppressed_cursor(CURSOR_SUPPRESSED.0, true));
    assert!(should_wake_suppressed_cursor(
        CURSOR_SHOWING.0 | CURSOR_SUPPRESSED.0,
        true
    ));
    assert!(should_wake_suppressed_cursor(CURSOR_SHOWING.0, false));
    assert!(should_wake_suppressed_cursor(CURSOR_SUPPRESSED.0, false));

    let move_only = [INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 5,
                dy: 0,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }];
    let click_only = [INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_LEFTDOWN,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }];
    assert!(has_mouse_move(&move_only));
    assert!(!has_mouse_move(&click_only));
    assert!(!has_mouse_move(&[]));
    assert!(has_relative_mouse_move(&move_only));
    assert!(!has_absolute_mouse_move(&move_only));

    let abs_move = [INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 32768,
                dy: 32768,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }];
    let key_down = [INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0x41),
                wScan: 0x1E,
                dwFlags: KEYBD_EVENT_FLAGS(0),
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }];
    let key_up = [INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0x41),
                wScan: 0x1E,
                dwFlags: KEYEVENTF_KEYUP,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }];
    assert!(has_absolute_mouse_move(&abs_move));
    assert!(!has_relative_mouse_move(&abs_move));

    // Vanish wake only fires when `GetCursorInfo` succeeds and reports `CURSOR_SHOWING == 0`,
    // vanish is pending after typing, and Windows' SPI_GETMOUSEVANISH is enabled.
    assert!(!should_wake_cursor(
        Some(CURSOR_SHOWING.0),
        true,
        true,
        true
    ));
    assert!(!should_wake_cursor(Some(0), true, false, true));
    assert!(!should_wake_cursor(Some(0), true, true, false));
    assert!(!should_wake_cursor(None, true, true, true));
    assert!(should_wake_cursor(None, false, false, false));
    assert!(should_wake_cursor(Some(0), true, true, true));
    assert!(should_wake_cursor(
        Some(CURSOR_SUPPRESSED.0),
        true,
        false,
        false
    ));

    // Key-down arms vanish wake with timestamp; key-up and absolute moves preserve it;
    // relative moves clear it.
    let t0 = Instant::now();
    assert_eq!(
        update_vanish_wake_pending(VanishWake::Idle, &key_down, t0),
        VanishWake::AfterKeyDown(t0)
    );
    assert_eq!(
        update_vanish_wake_pending(VanishWake::Idle, &key_up, t0),
        VanishWake::Idle
    );
    assert_eq!(
        update_vanish_wake_pending(VanishWake::AfterKeyDown(t0), &abs_move, t0),
        VanishWake::AfterKeyDown(t0)
    );
    assert_eq!(
        update_vanish_wake_pending(VanishWake::AfterKeyDown(t0), &move_only, t0),
        VanishWake::Idle
    );

    // Immediately after a key-down, if `GetCursorInfo` still sees `CURSOR_SHOWING`, stay
    // armed across the async VHF grace window, then wake once hidden or disarm after grace.
    assert_eq!(
        resolve_vanish_wake(
            VanishWake::AfterKeyDown(t0),
            Some(CURSOR_SHOWING.0),
            t0 + Duration::from_millis(5)
        ),
        (false, VanishWake::AfterKeyDown(t0))
    );
    assert_eq!(
        resolve_vanish_wake(
            VanishWake::AfterKeyDown(t0),
            Some(0),
            t0 + Duration::from_millis(10)
        ),
        (true, VanishWake::Idle)
    );
    assert_eq!(
        resolve_vanish_wake(
            VanishWake::AfterKeyDown(t0),
            Some(CURSOR_SHOWING.0),
            t0 + VANISH_KEY_GRACE
        ),
        (true, VanishWake::Idle)
    );
    assert_eq!(
        resolve_vanish_wake(VanishWake::Armed, Some(CURSOR_SHOWING.0), t0),
        (true, VanishWake::Idle)
    );
}

#[test]
fn mouse_keys_fallback_skips_when_cursor_wake_users_already_released() {
    let saved = Mutex::new(None);
    let users = AtomicUsize::new(0);
    let mut set_called = false;
    enable_mouse_keys_fallback_in(
        &saved,
        &users,
        |_| true,
        |_| {
            set_called = true;
            true
        },
        |_| {},
    );
    assert!(!set_called);
    assert!(saved.lock().unwrap().is_none());
}

#[test]
fn mouse_keys_fallback_serializes_concurrent_enable_and_restore() {
    use std::sync::{Arc, atomic::AtomicBool, mpsc};

    let saved = Arc::new(Mutex::new(None));
    let users = Arc::new(AtomicUsize::new(1));
    let os_mouse_keys = Arc::new(Mutex::new(MOUSEKEYS {
        cbSize: size_of::<MOUSEKEYS>() as u32,
        ..Default::default()
    }));

    let (enable_entered_tx, enable_entered_rx) = mpsc::channel();
    let (allow_enable_finish_tx, allow_enable_finish_rx) = mpsc::channel();
    let (restore_started_tx, restore_started_rx) = mpsc::channel();
    let restore_completed = Arc::new(AtomicBool::new(false));

    let saved_en = saved.clone();
    let users_en = users.clone();
    let os_en = os_mouse_keys.clone();
    let enabler = std::thread::spawn(move || {
        enable_mouse_keys_fallback_in(
            &saved_en,
            &users_en,
            |mk| {
                *mk = *os_en.lock().unwrap();
                true
            },
            |mk| {
                enable_entered_tx.send(()).unwrap();
                allow_enable_finish_rx.recv().unwrap();
                *os_en.lock().unwrap() = *mk;
                true
            },
            |_| {},
        );
    });

    enable_entered_rx.recv().unwrap();

    // Stream exits concurrently while `enable_mouse_keys_fallback_in` is inside SPI_SETMOUSEKEYS.
    users.store(0, Ordering::Release);
    let saved_re = saved.clone();
    let os_re = os_mouse_keys.clone();
    let done_flag = restore_completed.clone();
    let restorer = std::thread::spawn(move || {
        restore_started_tx.send(()).unwrap();
        restore_mouse_keys_in(&saved_re, |mk| {
            *os_re.lock().unwrap() = *mk;
            true
        });
        done_flag.store(true, Ordering::Release);
    });

    restore_started_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(30));
    assert!(
        !restore_completed.load(Ordering::Acquire),
        "restore must serialize behind SAVED_MOUSE_KEYS while enable is in flight"
    );

    allow_enable_finish_tx.send(()).unwrap();
    enabler.join().unwrap();
    restorer.join().unwrap();

    assert!(restore_completed.load(Ordering::Acquire));
    assert_eq!(
        os_mouse_keys.lock().unwrap().dwFlags & MKF_MOUSEKEYSON,
        0,
        "Windows Mouse Keys must be restored OFF after concurrent stream exit"
    );
    assert!(saved.lock().unwrap().is_none());
}

#[test]
fn mouse_keys_fallback_populates_valid_nonzero_speed_fields() {
    let saved = Mutex::new(None);
    let users = AtomicUsize::new(1);
    let mut applied = MOUSEKEYS::default();
    enable_mouse_keys_fallback_in(
        &saved,
        &users,
        |mk| {
            mk.dwFlags = 0;
            mk.iMaxSpeed = 0;
            mk.iTimeToMaxSpeed = 0;
            true
        },
        |mk| {
            applied = *mk;
            true
        },
        |_| {},
    );
    assert_ne!(applied.dwFlags & MKF_MOUSEKEYSON, 0);
    assert_ne!(applied.dwFlags & MKF_AVAILABLE, 0);
    assert!(applied.iMaxSpeed >= 10);
    assert!(applied.iTimeToMaxSpeed >= 1000);
}

#[test]
fn mouse_keys_journal_round_trips_every_field_windows_reports() {
    // `windows` 0.62's MOUSEKEYS has iCtrlSpeed and no iTime2MaxSpeed;
    // the journal must carry the real fields so crash recovery restores
    // exactly what was replaced, Ctrl speed included.
    let saved = MOUSEKEYS {
        cbSize: size_of::<MOUSEKEYS>() as u32,
        dwFlags: 0x01,
        iMaxSpeed: 20,
        iTimeToMaxSpeed: 2000,
        iCtrlSpeed: 30,
        dwReserved1: 0,
        dwReserved2: 0,
    };
    let journal = MouseKeysJournal::from_mouse_keys(&saved);
    assert_eq!(journal.ctrl_speed, 30);
    let json = serde_json::to_string(&journal).unwrap();
    assert!(json.contains("\"ctrl_speed\":30"), "{json}");
    let restored: MouseKeysJournal = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, journal);
    let keys = restored.to_mouse_keys();
    assert_eq!(keys.cbSize, size_of::<MOUSEKEYS>() as u32);
    assert_eq!(keys.dwFlags, saved.dwFlags);
    assert_eq!(keys.iMaxSpeed, saved.iMaxSpeed);
    assert_eq!(keys.iTimeToMaxSpeed, saved.iTimeToMaxSpeed);
    assert_eq!(keys.iCtrlSpeed, saved.iCtrlSpeed);
}
