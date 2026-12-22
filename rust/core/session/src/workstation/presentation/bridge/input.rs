//! Optional input on the private window pipe. The opening request sequence
//! identifies the route. An older close cannot release a replacement route.

use super::{
    Exchange, InputTarget, Port, ProviderError, Reply, Request, Result, TargetObservation, WAIT,
    WindowSource, exchange, require,
};
use crate::workstation::presentation::feed::TargetPin;
use crate::workstation::presentation::feed::input::{Endpoint, Event, PEN_FLAG_IN_RANGE};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

#[cfg(test)]
mod status_tests;

struct Sender<P: Port> {
    worker: Weak<Mutex<Option<Exchange<P>>>>,
    stream: u64,
    live: bool,
}

pub(super) fn open<P: Port + Send + 'static>(
    worker: &Arc<Mutex<Option<Exchange<P>>>>,
) -> Result<Option<Box<dyn Endpoint>>> {
    let stream = exchange(worker, |channel| {
        let image = channel.last_picture.ok_or(ProviderError::Unavailable)?;
        match channel.call(Request::OpenInput { image }, Instant::now() + WAIT)? {
            Reply::InputOpened { stream, supported } if stream == channel.sequence => {
                Ok(supported.then_some(stream))
            }
            _ => Err(ProviderError::Unavailable),
        }
    })?;
    Ok(stream.map(|stream| {
        Box::new(Sender {
            worker: Arc::downgrade(worker),
            stream,
            live: true,
        }) as Box<dyn Endpoint>
    }))
}

impl<P: Port + Send> Endpoint for Sender<P> {
    fn recheck_input(&mut self) -> Result<bool> {
        // A lost acknowledgement must not cause Drop to send another
        // request. The worker may already have released the endpoint.
        require(std::mem::take(&mut self.live))?;
        let worker = self.worker.upgrade().ok_or(ProviderError::Unavailable)?;
        let stream = self.stream;
        self.live = exchange(&worker, |channel| {
            match channel.call(Request::CheckInput { stream }, Instant::now() + WAIT)? {
                Reply::InputStatus {
                    stream: checked,
                    active,
                } if checked == stream => Ok(active),
                _ => Err(ProviderError::Unavailable),
            }
        })?;
        Ok(self.live)
    }

    fn deliver(&mut self, event: Event) -> Result<bool> {
        require(self.live && event != Event::Release)?;
        let worker = self.worker.upgrade().ok_or(ProviderError::Unavailable)?;
        let event = event.encode().map_err(|_| ProviderError::Unavailable)?;
        self.live = false;
        let delivered = exchange(&worker, |channel| {
            let image = channel.last_picture.ok_or(ProviderError::Unavailable)?;
            let request = Request::SendInput {
                stream: self.stream,
                image,
                event,
            };
            match channel.call(request, Instant::now() + WAIT)? {
                Reply::InputResult { stream, delivered } if stream == self.stream => Ok(delivered),
                _ => Err(ProviderError::Unavailable),
            }
        })?;
        // A refusal also dropped the worker endpoint before replying.
        self.live = delivered;
        Ok(delivered)
    }

    fn close(mut self: Box<Self>) -> Result<()> {
        self.release()
    }
}

impl<P: Port> Sender<P> {
    fn release(&mut self) -> Result<()> {
        if !std::mem::take(&mut self.live) {
            return Ok(());
        }
        // On a missing or mismatched reply exchange drops the entire
        // transport. Never retry a possibly applied release.
        let worker = self.worker.upgrade().ok_or(ProviderError::Unavailable)?;
        exchange(&worker, |channel| {
            let request = Request::CloseInput {
                stream: self.stream,
            };
            let reply = channel.call(request, Instant::now() + WAIT)?;
            require(matches!(reply, Reply::InputClosed { stream } if stream == self.stream))
        })
    }
}

impl<P: Port> Drop for Sender<P> {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

/// Held state belongs to this route only. Each endpoint must release its own
/// state on drop, including after a lost response or a withdrawn application.
pub(super) struct Route {
    stream: u64,
    endpoint: Option<Box<dyn Endpoint>>,
    keyboard: Option<TargetPin>,
    pointer: Option<TargetPin>,
    checked: Instant,
    keys: [bool; 256],
    buttons: [bool; 6],
    pen_buttons: u8,
    pen_in_range: bool,
}

impl Route {
    pub(super) fn open(stream: u64, source: &mut impl WindowSource) -> Result<Option<Self>> {
        require(stream != 0)?;
        Ok(source
            .open_input()?
            .map(|endpoint| Self::new(stream, endpoint)))
    }

    fn new(stream: u64, endpoint: Box<dyn Endpoint>) -> Self {
        Self {
            stream,
            endpoint: Some(endpoint),
            keyboard: None,
            pointer: None,
            checked: Instant::now(),
            keys: [false; 256],
            buttons: [false; 6],
            pen_buttons: 0,
            pen_in_range: false,
        }
    }

    fn pen_active(&self) -> bool {
        self.pen_buttons != 0 || self.pen_in_range
    }

    pub(super) fn interrupt(mut self) -> Result<u64> {
        self.release_held()?;
        Ok(self.stream)
    }
    pub(super) fn close(self, stream: u64) -> Result<()> {
        require(stream == self.stream)?;
        self.endpoint.map_or(Ok(()), |endpoint| endpoint.close())
    }

    fn focus_matches(&self, event: Option<InputTarget>) -> bool {
        self.keyboard.as_ref().is_none_or(|pin| pin(None))
            && self.pointer.as_ref().is_none_or(|pin| {
                pin(event.filter(|target| matches!(target, InputTarget::Pointer { .. })))
            })
    }

    fn release_held(&mut self) -> Result<()> {
        self.keyboard = None;
        self.pointer = None;
        self.keys.fill(false);
        self.buttons.fill(false);
        self.pen_buttons = 0;
        self.pen_in_range = false;
        if let Some(endpoint) = self.endpoint.take() {
            endpoint.close()?;
        }
        Ok(())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn release_pen(&mut self) -> Result<bool> {
        if !self.pen_active() {
            return Ok(true);
        }
        let Some(endpoint) = self.endpoint.as_mut() else {
            self.pen_buttons = 0;
            self.pen_in_range = false;
            return Ok(true);
        };
        match endpoint.release_pen() {
            Ok(true) => {
                self.pen_buttons = 0;
                self.pen_in_range = false;
                if !self.buttons.contains(&true) {
                    self.pointer = None;
                }
                Ok(true)
            }
            Ok(false) => {
                self.release_held()?;
                Ok(false)
            }
            Err(err) => {
                let _ = self.release_held();
                Err(err)
            }
        }
    }

    /// A check is never permission to acquire another focus target. Check
    /// the original pins on both sides of the endpoint query, including
    /// when the host happens to ask just before the next local timer tick.
    pub(super) fn status(&mut self, stream: u64) -> Result<bool> {
        require(stream == self.stream)?;
        self.recheck_at(Instant::now())
    }

    fn recheck_at(&mut self, now: Instant) -> Result<bool> {
        if self.endpoint.is_none() {
            return Ok(false);
        }
        if !self.focus_matches(None)
            || !self
                .endpoint
                .as_mut()
                .ok_or(ProviderError::Unavailable)?
                .recheck_input()?
            || !self.focus_matches(None)
        {
            self.release_held()?;
            return Ok(false);
        }
        // A slow Windows check must not make the next idle check due
        // before the helper gets a chance to read its input pipe.
        self.checked = now.max(Instant::now());
        Ok(true)
    }

    /// Release a held route even if no more input packets arrive. Retain the
    /// stream number to acknowledge a racing close without touching video or
    /// a subsequent route. Never poll Windows when nothing is held.
    pub(super) fn check_held(&mut self, now: Instant) -> Result<()> {
        if (self.keyboard.is_some() || self.pointer.is_some())
            && now.saturating_duration_since(self.checked) >= std::time::Duration::from_millis(50)
        {
            // A stable foreground window cannot establish that the original
            // endpoint still accepts this input. Check both without waiting
            // for the host to finish other I/O and request status.
            self.recheck_at(now)?;
        }
        Ok(())
    }

    pub(super) fn deliver(
        &mut self,
        stream: u64,
        source: &mut impl WindowSource,
        bytes: [u8; 16],
    ) -> Result<bool> {
        require(stream == self.stream)?;
        let event = Event::decode(&bytes).map_err(|_| ProviderError::Unavailable)?;
        if self.endpoint.is_none() {
            return Ok(false);
        }
        let target = match event {
            Event::Key { code, down } => {
                // A repeated key down is valid. An unmatched key up must
                // never clear a modifier held outside this route.
                let held = &mut self.keys[usize::from(code)];
                if !down && !*held {
                    return Ok(false);
                }
                *held = down;
                InputTarget::Keyboard {}
            }
            Event::Button { x, y, button, down } => {
                let held = &mut self.buttons[usize::from(button)];
                if *held == down {
                    return Ok(false);
                }
                *held = down;
                InputTarget::Pointer { x, y }
            }
            Event::Move { x, y } | Event::Wheel { x, y, .. } => InputTarget::Pointer { x, y },
            Event::Pen {
                x,
                y,
                buttons,
                flags,
                ..
            } => {
                // Stylus streams emit continuous updates while hovering or in
                // contact. Keep the pointer pin armed strictly during tip
                // contact while tracking hover-in-range so release_pen clears
                // active hover state too.
                self.pen_buttons = buttons;
                self.pen_in_range = (flags & PEN_FLAG_IN_RANGE) != 0 || self.pen_buttons != 0;
                InputTarget::Pointer { x, y }
            }
            Event::Release => return Err(ProviderError::Unavailable),
        };
        // This is the worker that owns the actual image. A prior host-side
        // target observation is never accepted as authorization.
        if source.observe_target(target)? != TargetObservation::Matched {
            return Ok(false);
        }
        let held = match target {
            InputTarget::Keyboard {} => &mut self.keyboard,
            InputTarget::Pointer { .. } => &mut self.pointer,
        };
        if held.is_none() {
            let Some(pin) = source.pin_target(target)? else {
                return Ok(false);
            };
            *held = Some(pin);
        }
        source.recheck()?;
        if !self.focus_matches(Some(target)) {
            return Ok(false);
        }
        let delivered = self
            .endpoint
            .as_mut()
            .ok_or(ProviderError::Unavailable)?
            .deliver(event)?;
        if !delivered {
            return Ok(false);
        }
        // A change during delivery leaves an uncertain outcome. Stop the
        // endpoint and never report that the event can be safely replayed.
        if !self.focus_matches(Some(target)) {
            self.endpoint
                .take()
                .ok_or(ProviderError::Unavailable)?
                .close()?;
            return Err(ProviderError::Unavailable);
        }
        self.checked = Instant::now();
        if !self.keys.contains(&true) {
            self.keyboard = None;
        }
        if !self.buttons.contains(&true) && self.pen_buttons == 0 {
            self.pointer = None;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        rc::Rc,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    struct Local(Arc<AtomicUsize>);

    impl Endpoint for Local {
        fn recheck_input(&mut self) -> Result<bool> {
            Ok(true)
        }

        fn deliver(&mut self, _: Event) -> Result<bool> {
            panic!("idle checks cannot generate input")
        }
    }

    impl Drop for Local {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Observed {
        checks: Arc<AtomicUsize>,
        closes: Arc<AtomicUsize>,
        active: bool,
        fail_close: bool,
    }

    impl Endpoint for Observed {
        fn deliver(&mut self, _: Event) -> Result<bool> {
            panic!("a status query cannot deliver input")
        }

        fn recheck_input(&mut self) -> Result<bool> {
            self.checks.fetch_add(1, Ordering::SeqCst);
            Ok(self.active)
        }

        fn close(self: Box<Self>) -> Result<()> {
            self.closes.fetch_add(1, Ordering::SeqCst);
            require(!self.fail_close)
        }
    }

    #[test]
    fn status_checks_only_the_requested_endpoint_and_brackets_the_observation() {
        for pointer in [true, false] {
            let checks = Arc::new(AtomicUsize::new(0));
            let closes = Arc::new(AtomicUsize::new(0));
            let mut route = Route::new(
                23,
                Box::new(Observed {
                    checks: checks.clone(),
                    closes: closes.clone(),
                    active: true,
                    fail_close: false,
                }),
            );
            let observed = checks.clone();
            let pin: TargetPin = Box::new(move |next| {
                assert!(next.is_none());
                observed.load(Ordering::SeqCst) < 2
            });
            if pointer {
                route.pointer = Some(pin);
                route.buttons[1] = true;
            } else {
                route.keyboard = Some(pin);
                route.keys[4] = true;
            }
            assert!(route.status(22).is_err());
            assert_eq!(checks.load(Ordering::SeqCst), 0);
            assert!(route.status(23).unwrap());
            assert_eq!(closes.load(Ordering::SeqCst), 0);
            // Same target immediately before the query, different afterward.
            assert!(!route.status(23).unwrap());
            assert!(!route.status(23).unwrap());
            assert_eq!(checks.load(Ordering::SeqCst), 2);
            assert!(!route.keys.contains(&true) && !route.buttons.contains(&true));
            assert!(route.keyboard.is_none() && route.pointer.is_none());
            route.close(23).unwrap();
            assert_eq!(closes.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn inactive_endpoint_requires_confirmed_close_before_reporting_release() {
        for fail_close in [true, false] {
            let closes = Arc::new(AtomicUsize::new(0));
            let mut route = Route::new(
                9,
                Box::new(Observed {
                    checks: Arc::default(),
                    closes: closes.clone(),
                    active: false,
                    fail_close,
                }),
            );
            let result = route.status(9);
            if fail_close {
                assert!(result.is_err());
            } else {
                assert!(!result.unwrap());
            }
            drop(route);
            assert_eq!(closes.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn held_check_interval_starts_after_the_observation() {
        let checks = Arc::new(AtomicUsize::new(0));
        let mut route = Route::new(
            9,
            Box::new(Observed {
                checks: checks.clone(),
                closes: Arc::default(),
                active: true,
                fail_close: false,
            }),
        );
        route.pointer = Some(Box::new(|_| true));
        let recent = Instant::now();
        let started = recent - Duration::from_millis(100);
        route.checked = started - Duration::from_millis(50);
        route.check_held(started).unwrap();
        route.check_held(recent).unwrap();
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        // A host request always checks, even inside the idle interval.
        assert!(route.status(9).unwrap());
        assert_eq!(checks.load(Ordering::SeqCst), 2);
        route
            .check_held(route.checked + Duration::from_millis(50))
            .unwrap();
        assert_eq!(checks.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn held_controls_recheck_endpoint_even_without_a_host_status_request() {
        for fail_close in [false, true] {
            let checks = Arc::new(AtomicUsize::new(0));
            let closes = Arc::new(AtomicUsize::new(0));
            let mut route = Route::new(
                9,
                Box::new(Observed {
                    checks: checks.clone(),
                    closes: closes.clone(),
                    active: false,
                    fail_close,
                }),
            );
            let first = route.checked;
            route.check_held(first + Duration::from_millis(50)).unwrap();
            assert_eq!(checks.load(Ordering::SeqCst), 0);
            route.checked = first + Duration::from_millis(51);
            route.keys[4] = true;
            route.buttons[1] = true;
            route.keyboard = Some(Box::new(|_| true));
            route.pointer = Some(Box::new(|_| true));
            route
                .check_held(first + Duration::from_millis(100))
                .unwrap();
            assert_eq!(checks.load(Ordering::SeqCst), 0);
            let result = route.check_held(first + Duration::from_millis(101));
            assert_eq!(result.is_err(), fail_close);
            assert_eq!(checks.load(Ordering::SeqCst), 1);
            assert!(!route.keys.contains(&true) && !route.buttons.contains(&true));
            assert!(route.keyboard.is_none() && route.pointer.is_none());
            if !fail_close {
                assert!(!route.status(9).unwrap());
                route.close(9).unwrap();
            }
            assert_eq!(closes.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn idle_focus_loss_releases_the_entire_route_once_and_accepts_a_racing_close() {
        for keyboard_lost in [true, false] {
            let dropped = Arc::new(AtomicUsize::new(0));
            let mut route = Route::new(7, Box::new(Local(dropped.clone())));
            let first = route.checked;
            let lost = Rc::new(Cell::new(false));
            route.keys[16] = true;
            route.buttons[1] = true;
            let key = lost.clone();
            let button = lost.clone();
            route.keyboard = Some(Box::new(move |next| {
                next.is_none() && !(keyboard_lost && key.get())
            }));
            route.pointer = Some(Box::new(move |next| {
                next.is_none() && (keyboard_lost || !button.get())
            }));
            let check = |ms| first + Duration::from_millis(ms);
            route.check_held(check(50)).unwrap();
            lost.set(true);
            route.check_held(check(99)).unwrap();
            assert_eq!(dropped.load(Ordering::SeqCst), 0);
            route.check_held(check(100)).unwrap();
            assert_eq!(dropped.load(Ordering::SeqCst), 1);
            assert!(route.keyboard.is_none() && route.pointer.is_none());
            assert!(!route.keys.contains(&true) && !route.buttons.contains(&true));
            lost.set(false);
            route.check_held(check(150)).unwrap();
            assert!(route.endpoint.is_none());
            assert!(!route.status(7).unwrap());
            route.close(7).unwrap();
            assert_eq!(dropped.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn wheel_and_pen_track_pointer_pin_and_release_cleanly_on_focus_loss() {
        use crate::workstation::presentation::feed::{
            Output,
            input::{PEN_BUTTON_BARREL, PEN_BUTTON_TIP, PEN_FLAG_IN_RANGE},
        };

        struct RecordingEndpoint {
            delivered: Arc<Mutex<Vec<Event>>>,
            closes: Arc<AtomicUsize>,
        }

        impl Endpoint for RecordingEndpoint {
            fn recheck_input(&mut self) -> Result<bool> {
                Ok(true)
            }
            fn deliver(&mut self, event: Event) -> Result<bool> {
                self.delivered.lock().unwrap().push(event);
                Ok(true)
            }
            fn close(self: Box<Self>) -> Result<()> {
                self.closes.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }

        struct FakeSource {
            focus_ok: Arc<std::sync::atomic::AtomicBool>,
        }

        impl WindowSource for FakeSource {
            type Image = ();
            type Encoded = crate::workstation::presentation::bridge::AccessUnit;

            fn acquire(&mut self) -> Result<Option<(Instant, Self::Image)>> {
                Ok(None)
            }
            fn encode(&mut self, _: Self::Image, _: bool, _: u32) -> Result<Output<Self::Encoded>> {
                unreachable!()
            }
            fn poll(&mut self) -> Result<Output<Self::Encoded>> {
                unreachable!()
            }
            fn recheck(&mut self) -> Result<()> {
                Ok(())
            }
            fn observe_target(&mut self, _: InputTarget) -> Result<TargetObservation> {
                Ok(if self.focus_ok.load(Ordering::SeqCst) {
                    TargetObservation::Matched
                } else {
                    TargetObservation::Unconfirmed
                })
            }
            fn pin_target(&mut self, _: InputTarget) -> Result<Option<TargetPin>> {
                let focus_ok = self.focus_ok.clone();
                Ok(Some(Box::new(move |_| focus_ok.load(Ordering::SeqCst))))
            }
        }

        let delivered = Arc::new(Mutex::new(Vec::new()));
        let closes = Arc::new(AtomicUsize::new(0));
        let focus_ok = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let mut source = FakeSource {
            focus_ok: focus_ok.clone(),
        };
        let mut route = Route::new(
            11,
            Box::new(RecordingEndpoint {
                delivered: delivered.clone(),
                closes: closes.clone(),
            }),
        );

        // Wheel event delivers without leaving a held pointer pin.
        let wheel = Event::Wheel {
            x: 120,
            y: 240,
            dx: 0,
            dy: -120,
        };
        assert!(
            route
                .deliver(11, &mut source, wheel.encode().unwrap())
                .unwrap()
        );
        assert!(route.pointer.is_none());
        assert_eq!(route.pen_buttons, 0);

        // Pen hover delivers without leaving a held pointer pin.
        let hover = Event::Pen {
            x: 130,
            y: 250,
            pressure: 0,
            tilt_x: 5,
            tilt_y: -5,
            buttons: 0,
            flags: PEN_FLAG_IN_RANGE,
        };
        assert!(
            route
                .deliver(11, &mut source, hover.encode().unwrap())
                .unwrap()
        );
        assert!(route.pointer.is_none());
        assert_eq!(route.pen_buttons, 0);

        // Pen tip-down pins the pointer and allows repeated drag updates.
        let down = Event::Pen {
            x: 135,
            y: 255,
            pressure: 400,
            tilt_x: 10,
            tilt_y: -10,
            buttons: PEN_BUTTON_TIP,
            flags: PEN_FLAG_IN_RANGE,
        };
        let drag = Event::Pen {
            x: 145,
            y: 265,
            pressure: 700,
            tilt_x: 12,
            tilt_y: -8,
            buttons: PEN_BUTTON_TIP | PEN_BUTTON_BARREL,
            flags: PEN_FLAG_IN_RANGE,
        };
        assert!(
            route
                .deliver(11, &mut source, down.encode().unwrap())
                .unwrap()
        );
        assert!(route.pointer.is_some());
        assert_eq!(route.pen_buttons, PEN_BUTTON_TIP);
        assert!(
            route
                .deliver(11, &mut source, drag.encode().unwrap())
                .unwrap()
        );
        assert!(route.pointer.is_some());
        assert_eq!(route.pen_buttons, PEN_BUTTON_TIP | PEN_BUTTON_BARREL);

        // Pen lift releases the pointer pin cleanly.
        let lift = Event::Pen {
            x: 145,
            y: 265,
            pressure: 0,
            tilt_x: 12,
            tilt_y: -8,
            buttons: 0,
            flags: PEN_FLAG_IN_RANGE,
        };
        assert!(
            route
                .deliver(11, &mut source, lift.encode().unwrap())
                .unwrap()
        );
        assert!(route.pointer.is_none());
        assert_eq!(route.pen_buttons, 0);

        // Focus loss while pen tip is down releases the entire route on check_held.
        assert!(
            route
                .deliver(11, &mut source, down.encode().unwrap())
                .unwrap()
        );
        assert!(route.pointer.is_some());
        focus_ok.store(false, Ordering::SeqCst);
        let now = route.checked + Duration::from_millis(60);
        route.check_held(now).unwrap();
        assert!(route.pointer.is_none());
        assert_eq!(route.pen_buttons, 0);
        assert!(route.endpoint.is_none());
        assert_eq!(closes.load(Ordering::SeqCst), 1);
        assert_eq!(delivered.lock().unwrap().len(), 6);
    }

    #[test]
    fn route_release_pen_clears_pen_state_or_falls_back_to_full_release() {
        use crate::workstation::presentation::feed::input::PEN_BUTTON_TIP;
        struct PenEndpoint {
            support_pen_only: bool,
            pen_releases: Arc<AtomicUsize>,
            closes: Arc<AtomicUsize>,
        }
        impl Endpoint for PenEndpoint {
            fn recheck_input(&mut self) -> Result<bool> {
                Ok(true)
            }
            fn deliver(&mut self, _: Event) -> Result<bool> {
                Ok(true)
            }
            fn release_pen(&mut self) -> Result<bool> {
                if !self.support_pen_only {
                    return Ok(false);
                }
                self.pen_releases.fetch_add(1, Ordering::SeqCst);
                Ok(true)
            }
            fn close(self: Box<Self>) -> Result<()> {
                self.closes.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }

        // 1. Endpoint supports isolated pen-only release: pen_buttons & pointer clear,
        // while held keyboard state and endpoint remain intact.
        let pen_releases = Arc::new(AtomicUsize::new(0));
        let closes = Arc::new(AtomicUsize::new(0));
        let mut route = Route::new(
            31,
            Box::new(PenEndpoint {
                support_pen_only: true,
                pen_releases: pen_releases.clone(),
                closes: closes.clone(),
            }),
        );
        route.keys[0x04] = true;
        route.pen_buttons = PEN_BUTTON_TIP;
        route.pointer = Some(Box::new(|_| true));
        assert!(route.release_pen().unwrap());
        assert_eq!(route.pen_buttons, 0);
        assert!(route.pointer.is_none());
        assert!(route.keys[0x04]);
        assert!(route.endpoint.is_some());
        assert_eq!(pen_releases.load(Ordering::SeqCst), 1);
        assert_eq!(closes.load(Ordering::SeqCst), 0);

        // 2. Endpoint does NOT support pen-only release: full release_held() closes route.
        let closes2 = Arc::new(AtomicUsize::new(0));
        let mut route2 = Route::new(
            32,
            Box::new(PenEndpoint {
                support_pen_only: false,
                pen_releases: Arc::new(AtomicUsize::new(0)),
                closes: closes2.clone(),
            }),
        );
        route2.keys[0x04] = true;
        route2.pen_buttons = PEN_BUTTON_TIP;
        assert!(!route2.release_pen().unwrap());
        assert_eq!(route2.pen_buttons, 0);
        assert!(!route2.keys[0x04]);
        assert!(route2.endpoint.is_none());
        assert_eq!(closes2.load(Ordering::SeqCst), 1);
    }
}
