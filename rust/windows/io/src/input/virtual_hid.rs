//! The virtual USB mouse and Precision Touchpad (`butterpollo_input_policy::virtual_hid`), plugged in
//! through usbip-win2 while a stream wants them and unplugged when the last one ends.
//!
//! Mouse input keeps its whole injection logic (button ownership across clients, the
//! absolute-mode left release, scroll steps): only the last step changes. Where SendInput
//! would take a mouse `INPUT`, [`hid_ops`] turns it into the virtual mouse's reports, so a
//! game reads it as a USB mouse's raw input instead of injected input.

use butterpollo_input_policy::virtual_hid;
use windows::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};

mod mouse_keys;
mod slot;
#[cfg(test)]
mod tests;

pub(crate) use mouse_keys::recover_mouse_keys;
pub(super) use mouse_keys::{
    VanishWake, acquire_cursor_wake, has_relative_mouse_move, release_cursor_wake,
    scan_delivered_cursor_wake, wake_suppressed_cursor_for_absolute,
    wake_suppressed_cursor_if_needed,
};
#[cfg(test)]
pub(super) use mouse_keys::{has_absolute_mouse_move, has_mouse_move, update_vanish_wake_pending};
#[cfg(test)]
use slot::Slot;
pub use slot::{Availability, MOUSE, TOUCHPAD};

/// One step of a mouse `INPUT` on the virtual mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Motion(i32, i32),
    /// On the absolute collection, 0-[`virtual_hid::ABSOLUTE_MAX`].
    Absolute(u16, u16),
    Button(u8, bool),
    Scroll(i16, bool),
}

/// The most steps one mouse `INPUT` can become: a move, each of the three buttons
/// pressed and released, both extended buttons pressed and released, a wheel turn and
/// a horizontal pan.
pub const MAX_OPS: usize = 13;

/// The virtual mouse's steps for a SendInput mouse input, written into `ops` and
/// returned as their count, or None for one it cannot carry: an absolute move while
/// the desktop spans more than one display (Windows maps an absolute USB mouse onto
/// the primary display only).
pub fn hid_ops(mi: &MOUSEINPUT, single_display: bool, ops: &mut [Op; MAX_OPS]) -> Option<usize> {
    let flags = mi.dwFlags;
    let mut at = 0;
    let mut push = |op: Op| {
        ops[at] = op;
        at += 1;
    };
    if flags.contains(MOUSEEVENTF_MOVE) {
        if flags.contains(MOUSEEVENTF_ABSOLUTE) {
            if !single_display {
                return None;
            }
            // SendInput's 0-65535 over the desktop, which is the primary display here, rounded
            // to the nearest point of the virtual mouse's 0-ABSOLUTE_MAX. Never 0: Windows
            // ignores an absolute (0, 0) from a HID mouse (the pointer stayed put), and 1 still
            // lands on the first pixel; the far edge, ABSOLUTE_MAX, lands on the last.
            let scale = |v: i32| {
                (((i64::from(v.clamp(0, 65535)) * i64::from(virtual_hid::ABSOLUTE_MAX) + 65535 / 2)
                    / 65535) as u16)
                    .max(1)
            };
            push(Op::Absolute(scale(mi.dx), scale(mi.dy)));
        } else {
            push(Op::Motion(mi.dx, mi.dy));
        }
    }
    for (down, up, bit) in [
        (
            MOUSEEVENTF_LEFTDOWN,
            MOUSEEVENTF_LEFTUP,
            virtual_hid::button::LEFT,
        ),
        (
            MOUSEEVENTF_RIGHTDOWN,
            MOUSEEVENTF_RIGHTUP,
            virtual_hid::button::RIGHT,
        ),
        (
            MOUSEEVENTF_MIDDLEDOWN,
            MOUSEEVENTF_MIDDLEUP,
            virtual_hid::button::MIDDLE,
        ),
    ] {
        if flags.contains(down) {
            push(Op::Button(bit, true));
        }
        if flags.contains(up) {
            push(Op::Button(bit, false));
        }
    }
    let x = |data: u32| {
        [
            (XBUTTON1 as u32, virtual_hid::button::BACK),
            (XBUTTON2 as u32, virtual_hid::button::FORWARD),
        ]
        .into_iter()
        .filter(move |(mask, _)| data & mask != 0)
        .map(|(_, bit)| bit)
    };
    if flags.contains(MOUSEEVENTF_XDOWN) {
        for bit in x(mi.mouseData) {
            push(Op::Button(bit, true));
        }
    }
    if flags.contains(MOUSEEVENTF_XUP) {
        for bit in x(mi.mouseData) {
            push(Op::Button(bit, false));
        }
    }
    let amount = (mi.mouseData as i32).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    if flags.contains(MOUSEEVENTF_WHEEL) {
        push(Op::Scroll(amount, false));
    }
    if flags.contains(MOUSEEVENTF_HWHEEL) {
        push(Op::Scroll(amount, true));
    }
    Some(at)
}

/// Applies `ops` to the virtual mouse; false when it is not plugged in.
pub fn apply(ops: &[Op]) -> bool {
    MOUSE
        .with(|mouse| {
            for op in ops {
                match *op {
                    Op::Motion(dx, dy) => {
                        mouse.motion(dx, dy);
                    }
                    Op::Absolute(x, y) => mouse.absolute(x, y),
                    Op::Button(bit, down) => {
                        mouse.button(bit, down);
                    }
                    Op::Scroll(amount, horizontal) => {
                        mouse.scroll(amount, horizontal);
                    }
                }
            }
        })
        .is_some()
}

/// Whether the desktop is one display, so an absolute USB mouse covers all of it.
pub fn single_display() -> bool {
    // SAFETY: GetSystemMetrics takes a metric constant and borrows nothing.
    unsafe { GetSystemMetrics(SM_CMONITORS) == 1 }
}

/// The device serial, fixed so Windows keeps one device instance for the mouse and one for the
/// touchpad across streams and host restarts. A serial per host process made every restart a
/// new device and left the old one behind as a ghost (793 mice on the RX 7900 XT PC by
/// 2026-11-23). Bump the number when a device's descriptors change, so Windows enumerates it
/// as a new device.
pub const SERIAL: &str = "RUBYLIGHT1";

/// QueryPerformanceCounter now, for the input timing log (`input_timing` at trace level)
/// that `input_latency_probe` pairs with the WM_INPUT it sees.
pub fn qpc() -> i64 {
    let mut now = 0;
    // SAFETY: QueryPerformanceCounter writes only to the live local.
    let _ = unsafe { windows::Win32::System::Performance::QueryPerformanceCounter(&mut now) };
    now
}
