//! Lifecycle slot for shared virtual USB/IP HID devices (mouse and Precision Touchpad).

use super::super::usbip_pad::{UsbPad, usbip_exe};
use butterpollo_input_policy::{
    usbip::Device,
    virtual_hid::{HidMouse, POLL, PrecisionTouchpad},
};
use std::{
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// How long a device that failed to plug waits before a stream may try again.
const RETRY: Duration = Duration::from_secs(30);

/// How long after Windows first asks for a report the device starts taking input. Raw input
/// saw the virtual mouse's first report 98-112 ms after that request on the RX 7900 XT PC
/// (2026-11-13), and moves sent to it in between arrived late and merged.
pub(super) const SETTLE: Duration = Duration::from_millis(150);

/// Whether a device Windows first asked for a report `polled_for` ago takes input.
pub(super) fn settled(polled_for: Duration) -> bool {
    polled_for >= SETTLE
}

/// Where a device stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Availability {
    Ready,
    Plugging,
    /// usbip-win2 is not installed.
    NoDriver,
    /// Plugging it failed; the reason.
    Failed(String),
}

pub(super) enum State<D: Device> {
    Unplugged,
    Plugging,
    Plugged {
        pad: UsbPad<D>,
        attached_at: Instant,
        seen_imported: bool,
    },
    NoDriver {
        at: Instant,
    },
    Failed {
        at: Instant,
        error: String,
    },
}

pub(super) struct Inner<D: Device> {
    pub(super) state: State<D>,
    /// Streams that want the device.
    users: usize,
}

/// One virtual device of the host, shared by every stream.
pub struct Slot<D: Device> {
    name: &'static str,
    pub(super) inner: Mutex<Inner<D>>,
    /// Serializes USB/IP detach and a subsequent replug of the same device serial.
    unplug_lock: Mutex<()>,
    /// Count of off-thread unplugs scheduled under `inner` that have not finished
    /// dropping their `UsbPad` yet; waited on by `"virtual HID plug"` before attaching
    /// so a quick reconnect never attaches a duplicate `RUBYLIGHT1` serial.
    unplug_pending: Mutex<usize>,
    unplug_done: Condvar,
    /// True once `State::Plugged` is active so [`Self::ready`] can skip locking `inner`
    /// whenever the device is unplugged, plugging, or failed.
    pub(super) plugged: AtomicBool,
    /// Latched true once the plugged device's export has settled (`polled_for() >= SETTLE`),
    /// so steady-state 1000 Hz `MOUSE.ready()` calls cost one atomic load and zero mutex locks.
    pub(super) ready_flag: AtomicBool,
}

pub static MOUSE: Slot<HidMouse> = Slot::new("virtual mouse");
pub static TOUCHPAD: Slot<PrecisionTouchpad> = Slot::new("virtual touchpad");

impl<D: Device> Slot<D> {
    pub(super) const fn new(name: &'static str) -> Self {
        Self {
            name,
            inner: Mutex::new(Inner {
                state: State::Unplugged,
                users: 0,
            }),
            unplug_lock: Mutex::new(()),
            unplug_pending: Mutex::new(0),
            unplug_done: Condvar::new(),
            plugged: AtomicBool::new(false),
            ready_flag: AtomicBool::new(false),
        }
    }
    /// Must be called with `unplug_pending` already incremented by 1 under `inner`.
    fn drop_off_thread(&'static self, pad: UsbPad<D>, reason: &'static str) {
        let name = self.name;
        let unplug = move || {
            let _unplug = self.unplug_lock.lock().unwrap();
            drop(pad);
            tracing::info!(device = name, "{reason}");
            drop(_unplug);
            let mut pending = self.unplug_pending.lock().unwrap();
            *pending = pending.saturating_sub(1);
            if *pending == 0 {
                self.unplug_done.notify_all();
            }
        };
        if let Err(error) = std::thread::Builder::new()
            .name("virtual HID unplug".into())
            .spawn(unplug)
        {
            tracing::warn!(device = name, %error, "the unplug thread did not start");
            // `pad` was already dropped when `spawn` dropped the closure; release the pending slot.
            let mut pending = self.unplug_pending.lock().unwrap();
            *pending = pending.saturating_sub(1);
            if *pending == 0 {
                self.unplug_done.notify_all();
            }
        }
    }
    /// A stream wants the device; [`Self::release`] when it ends.
    pub fn acquire(&self) {
        self.inner.lock().unwrap().users += 1;
    }
    /// A stream no longer wants it: the last one unplugs it, off the caller's thread.
    pub fn release(&'static self) {
        let mut inner = self.inner.lock().unwrap();
        inner.users = inner.users.saturating_sub(1);
        if inner.users > 0 {
            return;
        }
        match &inner.state {
            State::Plugged { .. } => {
                self.ready_flag.store(false, Ordering::Release);
                self.plugged.store(false, Ordering::Release);
                let State::Plugged { pad, .. } =
                    std::mem::replace(&mut inner.state, State::Unplugged)
                else {
                    unreachable!();
                };
                *self.unplug_pending.lock().unwrap() += 1;
                drop(inner);
                self.drop_off_thread(pad, "unplugged");
            }
            // Keep Plugging intact: when the plug thread finishes and sees users == 0,
            // it cleans up the pad itself outside the mutex.
            State::Plugging => {}
            _ => {
                self.ready_flag.store(false, Ordering::Release);
                self.plugged.store(false, Ordering::Release);
                inner.state = State::Unplugged;
            }
        }
    }
    /// Whether the device is plugged in and Windows reads it: its driver asked for a report
    /// at least [`SETTLE`] ago. Imported is not enough: Windows reads a new mouse about
    /// 250 ms later and delivers its reports about 100 ms after that, and input routed to it
    /// before then waited and arrived merged, so until then it is injected.
    pub fn ready(&self) -> bool {
        if self.ready_flag.load(Ordering::Acquire) {
            return true;
        }
        if !self.plugged.load(Ordering::Acquire) {
            return false;
        }
        let inner = self.inner.lock().unwrap();
        let settled_now = matches!(
            &inner.state,
            State::Plugged { pad, .. }
                if pad.export.as_ref().and_then(|export| export.polled_for()).is_some_and(settled)
        );
        if settled_now {
            self.ready_flag.store(true, Ordering::Release);
        }
        settled_now
    }
    fn fail_disconnected(&'static self, mut inner: std::sync::MutexGuard<'_, Inner<D>>) -> String {
        self.ready_flag.store(false, Ordering::Release);
        self.plugged.store(false, Ordering::Release);
        let error = "the device disconnected from Windows".to_owned();
        let State::Plugged { pad, .. } = std::mem::replace(
            &mut inner.state,
            State::Failed {
                at: Instant::now(),
                error: error.clone(),
            },
        ) else {
            unreachable!();
        };
        *self.unplug_pending.lock().unwrap() += 1;
        drop(inner);
        self.drop_off_thread(pad, "detached mid-stream; cleaned up");
        error
    }
    /// Plugs in the device `make` builds, on a thread of its own, unless it is plugged in,
    /// on its way, or failed less than [`RETRY`] ago. Returns where it stands.
    pub fn plug(&'static self, make: impl FnOnce() -> D + Send + 'static) -> Availability {
        self.plug_with_exe(make, usbip_exe)
    }
    pub(super) fn plug_with_exe(
        &'static self,
        make: impl FnOnce() -> D + Send + 'static,
        find_exe: impl FnOnce() -> Option<std::path::PathBuf>,
    ) -> Availability {
        let mut inner = self.inner.lock().unwrap();
        match &mut inner.state {
            State::Plugged {
                pad,
                attached_at,
                seen_imported,
            } => {
                let imported = pad.export.as_ref().is_some_and(|export| export.imported());
                if imported {
                    *seen_imported = true;
                    return Availability::Ready;
                }
                if !*seen_imported && attached_at.elapsed() < Duration::from_secs(3) {
                    return Availability::Plugging;
                }
                let error = self.fail_disconnected(inner);
                return Availability::Failed(error);
            }
            State::Plugging => return Availability::Plugging,
            State::NoDriver { at } if at.elapsed() < RETRY => return Availability::NoDriver,
            State::Failed { at, error } if at.elapsed() < RETRY => {
                return Availability::Failed(error.clone());
            }
            _ => {}
        }
        self.ready_flag.store(false, Ordering::Release);
        self.plugged.store(false, Ordering::Release);
        inner.state = State::Plugging;
        drop(inner);
        let Some(exe) = find_exe() else {
            let mut inner = self.inner.lock().unwrap();
            if matches!(inner.state, State::Plugging) {
                inner.state = State::NoDriver { at: Instant::now() };
            }
            return Availability::NoDriver;
        };
        let name = self.name;
        let plug = move || {
            {
                let mut pending = self.unplug_pending.lock().unwrap();
                while *pending > 0 {
                    pending = self.unplug_done.wait(pending).unwrap();
                }
            }
            let _unplug = self.unplug_lock.lock().unwrap();
            let started = Instant::now();
            let result = UsbPad::plug(&exe, make(), POLL);
            let mut inner = self.inner.lock().unwrap();
            let prev = match result {
                Ok(pad) if inner.users > 0 => {
                    let imported = pad.export.as_ref().is_some_and(|export| export.imported());
                    let is_settled = pad
                        .export
                        .as_ref()
                        .and_then(|export| export.polled_for())
                        .is_some_and(settled);
                    tracing::info!(
                        device = name,
                        port = pad.port(),
                        ms = started.elapsed().as_millis() as u64,
                        "plugged in"
                    );
                    let prev = std::mem::replace(
                        &mut inner.state,
                        State::Plugged {
                            pad,
                            attached_at: Instant::now(),
                            seen_imported: imported,
                        },
                    );
                    self.ready_flag.store(is_settled, Ordering::Release);
                    self.plugged.store(true, Ordering::Release);
                    prev
                }
                Ok(pad) => {
                    // The streams that wanted it ended meanwhile; detach while still
                    // holding `_unplug` so no next plug can race the same USB serial.
                    self.ready_flag.store(false, Ordering::Release);
                    self.plugged.store(false, Ordering::Release);
                    let prev = std::mem::replace(&mut inner.state, State::Unplugged);
                    drop(inner);
                    drop(prev);
                    drop(pad);
                    return;
                }
                Err(error) => {
                    self.ready_flag.store(false, Ordering::Release);
                    self.plugged.store(false, Ordering::Release);
                    let error = format!("{error:#}");
                    tracing::warn!(device = name, error, "could not be plugged in");
                    std::mem::replace(
                        &mut inner.state,
                        State::Failed {
                            at: Instant::now(),
                            error,
                        },
                    )
                }
            };
            drop(inner);
            drop(prev);
        };
        if let Err(error) = std::thread::Builder::new()
            .name("virtual HID plug".into())
            .spawn(plug)
        {
            let error = format!("the plug thread did not start: {error}");
            let prev = {
                let mut inner = self.inner.lock().unwrap();
                self.ready_flag.store(false, Ordering::Release);
                self.plugged.store(false, Ordering::Release);
                std::mem::replace(
                    &mut inner.state,
                    State::Failed {
                        at: Instant::now(),
                        error: error.clone(),
                    },
                )
            };
            drop(prev);
            return Availability::Failed(error);
        }
        Availability::Plugging
    }
    /// Runs `f` on the plugged-in device and tells the USB/IP server it changed; None when it
    /// is not plugged in. The device lock is taken once for the change and the update.
    pub fn with<R>(&'static self, f: impl FnOnce(&mut D) -> R) -> Option<R> {
        let mut inner = self.inner.lock().unwrap();
        let State::Plugged {
            pad,
            attached_at,
            seen_imported,
        } = &mut inner.state
        else {
            self.ready_flag.store(false, Ordering::Release);
            self.plugged.store(false, Ordering::Release);
            return None;
        };
        if let Some(export) = pad.export.as_ref()
            && export.imported()
        {
            *seen_imported = true;
            return Some(export.with_changed(f));
        }
        if !*seen_imported && attached_at.elapsed() < Duration::from_secs(3) {
            self.ready_flag.store(false, Ordering::Release);
            return None;
        }
        let _ = self.fail_disconnected(inner);
        None
    }
}
