//! Virtual HID mouse and Precision Touchpad routing and fallback reporting for [`Injector`].

use super::*;

impl Injector {
    /// Whether this stream currently routes mouse events to a ready virtual mouse
    /// (first-party VHF or usbip-win2 fallback).
    pub(super) fn virtual_mouse_ready(&self) -> bool {
        self.virtual_mouse
            && ((self.vhf_mouse && vhf_input::VHF_MOUSE.ready())
                || (!self.vhf_mouse && virtual_hid::MOUSE.ready()))
    }

    /// Whether this stream currently routes physical keyboard events to the first-party
    /// VHF virtual keyboard.
    pub(super) fn virtual_keyboard_ready(&self) -> bool {
        self.vhf_keyboard && vhf_input::VHF_KEYBOARD.ready()
    }

    /// Opens first-party VHF virtual keyboard, mouse, and Precision Touchpad devices when
    /// available, falling back cleanly to `usbip-win2` / `SendInput` otherwise. Tests use none.
    pub(super) fn start_virtual_devices(&mut self) {
        if cfg!(test) {
            return;
        }
        let allow_virtual_hid = crate::process::is_console_session_for_virtual_hid();
        self.start_virtual_devices_for_session(allow_virtual_hid);
    }

    fn start_virtual_devices_for_session(&mut self, allow_virtual_hid: bool) {
        if !allow_virtual_hid {
            tracing::info!(
                mode = ?self.policy.mouse_mode,
                "skipping virtual HID keyboard, mouse, and touchpad in a Remote Desktop or non-console session; input uses SendInput for this session"
            );
            return;
        }
        if self.policy.keyboard && vhf_input::VHF_KEYBOARD.acquire() {
            self.vhf_keyboard = true;
        }
        if !self.policy.mouse {
            return;
        }
        virtual_hid::acquire_cursor_wake();
        self.cursor_wake = true;
        if self.policy.mouse_mode.wants_virtual() {
            match vhf_input::VHF_MOUSE.acquire() {
                virtual_hid::Availability::Ready | virtual_hid::Availability::Plugging => {
                    self.vhf_mouse = true;
                    self.virtual_mouse = true;
                    tracing::info!(
                        mode = ?self.policy.mouse_mode,
                        "mouse input uses the first-party VHF virtual mouse once ready"
                    );
                }
                _ => {
                    virtual_hid::MOUSE.acquire();
                    self.virtual_mouse = true;
                    let availability = virtual_hid::MOUSE.plug(|| {
                        butterpollo_input_policy::virtual_hid::HidMouse::new(virtual_hid::SERIAL)
                    });
                    self.report_virtual_mouse(&availability);
                }
            }
        }
        if self.policy.native_touchpad {
            if vhf_input::touchpad_available() {
                vhf_input::VHF_TOUCHPAD.acquire();
                self.vhf_touchpad = true;
            } else {
                virtual_hid::TOUCHPAD.acquire();
            }
            self.touchpad = true;
        }
    }
    /// Says why mouse input is injected when the virtual mouse cannot take it: a log line
    /// for `auto`, and a stream warning too when the setting asked for the virtual mouse.
    fn report_virtual_mouse(&self, availability: &virtual_hid::Availability) {
        use butterpollo_input_policy::input_policy::MouseMode;
        use virtual_hid::Availability;
        let asked = self.policy.mouse_mode == MouseMode::VirtualMouse;
        let why = match availability {
            Availability::Ready | Availability::Plugging => {
                tracing::info!(
                    mode = ?self.policy.mouse_mode,
                    "mouse input goes to the virtual mouse once it is plugged in"
                );
                return;
            }
            Availability::NoDriver => {
                "neither the Rubylight VHF input driver nor usbip-win2 is available".to_owned()
            }
            Availability::Failed(error) => format!("it could not be plugged in: {error}"),
        };
        if asked {
            tracing::warn!(
                why,
                "mouse input is injected instead of using the virtual mouse"
            );
            self.warnings.set(
                "mouse_virtual_unavailable",
                format!(
                    "Mouse input uses Windows injection instead of the virtual mouse: {why}. Install the USB audio and haptics driver with the setup, or set Mouse input method to Injection."
                ),
            );
        } else {
            tracing::info!(
                why,
                "mouse input is injected: the virtual mouse is unavailable"
            );
        }
    }
    /// Marks the cursor as possibly hidden by Windows' "hide pointer while typing" or
    /// `CURSOR_SUPPRESSED` when a client enables client-drawn cursor mode, and immediately
    /// wakes it if suppressed or vanished so `Local cursor` starts visible without waiting
    /// for relative motion.
    pub fn note_client_cursor_enabled(&self) {
        self.vanish_wake_pending.set(virtual_hid::VanishWake::Armed);
        if self.cursor_wake {
            virtual_hid::wake_suppressed_cursor_for_absolute(&self.vanish_wake_pending);
        }
    }

    /// Sends inputs as SendInput would, putting mouse input on the virtual mouse and physical
    /// keyboard events on the first-party VHF keyboard while ready, while keeping each press
    /// and release on the exact route that pressed it. Returns how many of the first inputs went out.
    pub(super) fn deliver(&self, inputs: &[INPUT]) -> usize {
        let routed = self.virtual_mouse_ready();
        let kb_routed = self.virtual_keyboard_ready();
        if self.virtual_mouse
            && self
                .virtual_mouse_routed
                .load(std::sync::atomic::Ordering::Relaxed)
                != routed
        {
            self.virtual_mouse_routed
                .store(routed, std::sync::atomic::Ordering::Relaxed);
            if routed {
                tracing::info!("mouse input goes to the virtual mouse");
            } else {
                tracing::warn!("mouse input is injected: the virtual mouse is gone");
            }
        }
        let forced = self.forced_route.get();
        let from_pending = forced.is_none()
            && !self.pending.inputs.is_empty()
            && std::ptr::eq(inputs.as_ptr(), self.pending.inputs.as_ptr())
            && self.pending.routes.len() == inputs.len();
        let route_of = |i: usize| -> MouseRoute {
            if let Some(route) = forced {
                route
            } else if from_pending {
                self.pending.routes[i]
            } else {
                MouseRoute::Auto
            }
        };
        let mut key_routes = HELD_KEY_ROUTES.lock().unwrap();
        // A key pressed via VHF by any client must release through `deliver_virtual`
        // (either releasing on VHF or dropping without an unmatched SendInput up),
        // even if this releasing injector does not have `vhf_keyboard` enabled.
        let has_vhf_key_release = !key_routes.is_empty()
            && forced != Some(MouseRoute::Injection)
            && inputs.iter().any(|input| {
                input.r#type == INPUT_KEYBOARD
                    // SAFETY: `input.Anonymous.ki` is valid for `INPUT_KEYBOARD`.
                    && vhf_keyboard_event(unsafe { &input.Anonymous.ki }).is_some_and(
                        |(hid_key, down)| !down && key_routes.get(&hid_key) == Some(&true),
                    )
            });
        let any_virtual = has_vhf_key_release
            || (kb_routed && forced != Some(MouseRoute::Injection))
            || match forced {
                Some(MouseRoute::Virtual) => true,
                Some(MouseRoute::Injection) => false,
                Some(MouseRoute::Auto) | None => {
                    routed || (from_pending && self.pending.routes.contains(&MouseRoute::Virtual))
                }
            };
        if !any_virtual {
            let sent = (self.inject)(inputs);
            if sent > 0 {
                record_sendinput_keys(&inputs[..sent], &mut key_routes);
            }
            drop(key_routes);
            if self.cursor_wake && sent > 0 {
                let (next_vanish, has_abs, has_rel) = virtual_hid::scan_delivered_cursor_wake(
                    self.vanish_wake_pending.get(),
                    &inputs[..sent],
                );
                self.vanish_wake_pending.set(next_vanish);
                if has_abs && !has_rel {
                    virtual_hid::wake_suppressed_cursor_for_absolute(&self.vanish_wake_pending);
                } else if has_abs || has_rel {
                    virtual_hid::wake_suppressed_cursor_if_needed();
                }
            }
            tracing::trace!(
                target: "input_timing",
                qpc = virtual_hid::qpc(),
                route = "injection",
                inputs = sent,
                "delivered"
            );
            return sent;
        }
        let mut inject_with_wake = |slice: &[INPUT]| -> usize {
            let sent = (self.inject)(slice);
            if self.cursor_wake && sent > 0 && virtual_hid::has_relative_mouse_move(slice) {
                virtual_hid::wake_suppressed_cursor_if_needed();
            }
            sent
        };
        let vhf_mouse = self.vhf_mouse;
        let apply_mouse = |ops: &[virtual_hid::Op]| -> usize {
            if vhf_mouse {
                vhf_input::VHF_MOUSE.apply(ops)
            } else if virtual_hid::apply(ops) {
                ops.len()
            } else {
                0
            }
        };
        let apply_key = |key: butterpollo_input_policy::hid_keymap::HidKey, down: bool| -> bool {
            vhf_input::VHF_KEYBOARD.submit_key(key, down)
        };
        let sent = deliver_virtual(
            inputs,
            routed,
            kb_routed,
            &mut key_routes,
            route_of,
            &mut inject_with_wake,
            virtual_hid::single_display,
            apply_mouse,
            apply_key,
        );
        drop(key_routes);
        if self.cursor_wake && sent > 0 {
            let (next_vanish, has_abs, has_rel) = virtual_hid::scan_delivered_cursor_wake(
                self.vanish_wake_pending.get(),
                &inputs[..sent],
            );
            self.vanish_wake_pending.set(next_vanish);
            if has_abs && !has_rel {
                virtual_hid::wake_suppressed_cursor_for_absolute(&self.vanish_wake_pending);
            }
        }
        tracing::trace!(
            target: "input_timing",
            qpc = virtual_hid::qpc(),
            route = if vhf_mouse { "vhf_mouse" } else { "virtual_mouse" },
            inputs = sent,
            "delivered"
        );
        sent
    }
    /// A tablet's physical touchpad: its fingers replay on the virtual Precision Touchpad
    /// (first-party VHF preferred, usbip-win2 fallback), opened at the first packet with the
    /// client's physical dimensions.
    pub(super) fn touchpad_packet(
        &mut self,
        buttons: u8,
        width_mm: u16,
        height_mm: u16,
        contacts: &[butterpollo_input_policy::virtual_hid::Contact],
    ) {
        use virtual_hid::Availability;
        if !self.touchpad {
            return;
        }
        let now = Instant::now();
        if self.vhf_touchpad {
            if let Some((active, early)) = vhf_input::VHF_TOUCHPAD.apply(contacts, buttons, now) {
                self.vhf_touchpad_recovery_since = None;
                if active {
                    return;
                }
                if early >= 500 {
                    self.touchpad_unavailable(
                        "touchpad_not_precision",
                        "Windows did not switch the virtual touchpad to precision touchpad input",
                    );
                }
                return;
            }
            match vhf_input::VHF_TOUCHPAD.open(width_mm, height_mm) {
                Availability::Ready | Availability::Plugging => {
                    self.vhf_touchpad_recovery_since = None;
                    if !self.touchpad_reported {
                        self.touchpad_reported = true;
                        tracing::info!(
                            width_mm,
                            height_mm,
                            "opened first-party VHF Precision Touchpad"
                        );
                    }
                    let _ = vhf_input::VHF_TOUCHPAD.apply(contacts, buttons, now);
                    return;
                }
                Availability::NoDriver | Availability::Failed(_) => {
                    if should_wait_for_vhf_touchpad_recovery(
                        self.touchpad_reported,
                        &mut self.vhf_touchpad_recovery_since,
                        now,
                    ) {
                        return;
                    }
                    // Seamlessly fall back to usbip-win2 Precision Touchpad if VHF failed
                    // initially or stayed unavailable past the PnP recovery grace window.
                    vhf_input::VHF_TOUCHPAD.release();
                    self.vhf_touchpad = false;
                    virtual_hid::TOUCHPAD.acquire();
                }
            }
        }
        let applied = virtual_hid::TOUCHPAD.with(|pad| {
            pad.apply(contacts, buttons, now);
            (pad.active(), pad.early_contacts)
        });
        let (code, why) = match applied {
            Some((true, _)) => return,
            // Windows reads the configuration at once; this many contacts without it means it
            // took the device as something else.
            Some((false, early)) if early >= 500 => (
                "touchpad_not_precision",
                "Windows did not switch the virtual touchpad to precision touchpad input"
                    .to_owned(),
            ),
            Some(_) => return,
            None => match virtual_hid::TOUCHPAD.plug(move || {
                butterpollo_input_policy::virtual_hid::PrecisionTouchpad::new(
                    width_mm,
                    height_mm,
                    virtual_hid::SERIAL,
                    Instant::now(),
                )
            }) {
                Availability::Ready | Availability::Plugging => {
                    if !self.touchpad_reported {
                        self.touchpad_reported = true;
                        tracing::info!(
                            width_mm,
                            height_mm,
                            "plugging in the virtual touchpad for the device's touchpad"
                        );
                    }
                    return;
                }
                Availability::NoDriver => (
                    "touchpad_no_driver",
                    "neither the Rubylight VHF input driver nor usbip-win2 is available".to_owned(),
                ),
                Availability::Failed(error) => (
                    "touchpad_failed",
                    format!("the virtual touchpad could not be plugged in: {error}"),
                ),
            },
        };
        self.touchpad_unavailable(code, &why);
    }
    /// Says on the stream card, once per `code`, why the device's touchpad gestures do not reach
    /// Windows.
    pub(super) fn touchpad_unavailable(&mut self, code: &'static str, why: &str) {
        if self.touchpad_warned == Some(code) {
            return;
        }
        self.touchpad_warned = Some(code);
        tracing::warn!(
            why,
            "touchpad gestures from the device do not reach Windows"
        );
        self.warnings.set(
            code,
            format!(
                "Touchpad gestures from this device do not reach Windows: {why}. Turn off touchpad gestures on the device to use its touchpad as a mouse."
            ),
        );
    }
}

/// Whether `ki` maps onto the first-party VHF virtual keyboard (so `kbdhid.sys` handles
/// typematic repeat natively instead of software `Injector::repeat`).
pub(super) fn is_vhf_keyboard_input(ki: &KEYBDINPUT) -> bool {
    vhf_keyboard_event(ki).is_some()
}

const VHF_TOUCHPAD_RECOVERY_GRACE: Duration = Duration::from_secs(3);

/// Keeps `vhf_touchpad` active while VHF PnP restarts (e.g. sleep/resume) instead of
/// immediately downgrading to `usbip-win2`, falling back only on first-open failure or
/// after [`VHF_TOUCHPAD_RECOVERY_GRACE`] expires.
fn should_wait_for_vhf_touchpad_recovery(
    reported: bool,
    recovery_since: &mut Option<Instant>,
    now: Instant,
) -> bool {
    if !reported {
        *recovery_since = None;
        return false;
    }
    let started = *recovery_since.get_or_insert(now);
    if now.saturating_duration_since(started) < VHF_TOUCHPAD_RECOVERY_GRACE {
        return true;
    }
    *recovery_since = None;
    false
}

/// Converts a non-Unicode `KEYBDINPUT` to `(HidKey, down)` when it maps cleanly onto the
/// first-party VHF virtual keyboard.
pub(super) fn vhf_keyboard_event(
    ki: &KEYBDINPUT,
) -> Option<(butterpollo_input_policy::hid_keymap::HidKey, bool)> {
    if ki.dwFlags.contains(KEYEVENTF_UNICODE) {
        return None;
    }
    let extended = ki.dwFlags.contains(KEYEVENTF_EXTENDEDKEY);
    let scan = if ki.dwFlags.contains(KEYEVENTF_SCANCODE) {
        ki.wScan
    } else {
        0
    };
    let key = butterpollo_input_policy::hid_keymap::resolve(ki.wVk.0, scan, extended)?;
    Some((key, !ki.dwFlags.contains(KEYEVENTF_KEYUP)))
}

fn record_sendinput_keys(
    inputs: &[INPUT],
    key_routes: &mut BTreeMap<butterpollo_input_policy::hid_keymap::HidKey, bool>,
) {
    for input in inputs {
        if input.r#type == INPUT_KEYBOARD {
            // SAFETY: a keyboard INPUT holds its KEYBDINPUT in the union.
            let ki = unsafe { input.Anonymous.ki };
            if let Some((hid_key, down)) = vhf_keyboard_event(&ki) {
                if down {
                    key_routes.insert(hid_key, false);
                } else {
                    key_routes.remove(&hid_key);
                }
            }
        }
    }
}

fn inject_op_suffix(
    ops: &[virtual_hid::Op],
    original: &INPUT,
    inject: &mut dyn FnMut(&[INPUT]) -> usize,
) -> bool {
    let mut fallback = [INPUT::default(); virtual_hid::MAX_OPS];
    let mut count = 0usize;
    for op in ops {
        let input = match *op {
            virtual_hid::Op::Motion(dx, dy) => Injector::mouse(dx, dy, 0, MOUSEEVENTF_MOVE),
            virtual_hid::Op::Absolute(_, _) => {
                // SAFETY: `original` is a mouse INPUT staged for this op slice.
                let mi = unsafe { original.Anonymous.mi };
                let move_flags = mi.dwFlags
                    & (MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
                Injector::mouse(mi.dx, mi.dy, 0, move_flags)
            }
            virtual_hid::Op::Button(bit, down) => {
                let button = match bit {
                    butterpollo_input_policy::virtual_hid::button::LEFT => 1,
                    butterpollo_input_policy::virtual_hid::button::RIGHT => 3,
                    butterpollo_input_policy::virtual_hid::button::MIDDLE => 2,
                    butterpollo_input_policy::virtual_hid::button::BACK => 4,
                    butterpollo_input_policy::virtual_hid::button::FORWARD => 5,
                    _ => continue,
                };
                Injector::button(button, down)
            }
            virtual_hid::Op::Scroll(amount, horizontal) => Injector::mouse(
                0,
                0,
                i32::from(amount) as u32,
                if horizontal {
                    MOUSEEVENTF_HWHEEL
                } else {
                    MOUSEEVENTF_WHEEL
                },
            ),
        };
        fallback[count] = input;
        count += 1;
    }
    count == 0 || inject(&fallback[..count]) == count
}

/// Routes a batch of `INPUT`s across `SendInput` (`inject`), the virtual HID mouse
/// (`apply_ops`), and the first-party VHF virtual keyboard (`apply_key`), preserving exact
/// relative event order, querying `single_display` lazily only when an absolute move is
/// present, and coalescing consecutive virtual-mouse `Op`s into a single `apply_ops` call.
#[allow(clippy::too_many_arguments)]
fn deliver_virtual(
    inputs: &[INPUT],
    routed: bool,
    kb_routed: bool,
    key_routes: &mut BTreeMap<butterpollo_input_policy::hid_keymap::HidKey, bool>,
    route_of: impl Fn(usize) -> MouseRoute,
    mut inject: impl FnMut(&[INPUT]) -> usize,
    mut single_display: impl FnMut() -> bool,
    mut apply_ops: impl FnMut(&[virtual_hid::Op]) -> usize,
    mut apply_key: impl FnMut(butterpollo_input_policy::hid_keymap::HidKey, bool) -> bool,
) -> usize {
    // 1000 Hz gaming fast path: a lone relative mouse move avoids zeroing the
    // 64-entry batch arrays on the stack.
    if inputs.len() == 1 && routed && inputs[0].r#type == INPUT_MOUSE {
        let route = route_of(0);
        if route != MouseRoute::Injection {
            // SAFETY: `inputs[0].Anonymous.mi` is valid for `INPUT_MOUSE`.
            let mi = unsafe { inputs[0].Anonymous.mi };
            if mi.dwFlags == MOUSEEVENTF_MOVE {
                let op = [virtual_hid::Op::Motion(mi.dx, mi.dy)];
                if apply_ops(&op) == 1 {
                    return 1;
                }
                if route != MouseRoute::Virtual {
                    return inject(inputs);
                }
                return 0;
            }
        }
    }
    const BATCH_OPS: usize = 64;
    let mut single: Option<bool> = None;
    // One mouse input's steps, on the stack and reused across the pass.
    let mut ops = [virtual_hid::Op::Motion(0, 0); virtual_hid::MAX_OPS];
    // Contiguous virtual-mouse steps coalesced into one `MOUSE.with(...)` / VHF call.
    let mut batch_ops = [virtual_hid::Op::Motion(0, 0); BATCH_OPS];
    let mut run_items = [(0usize, MouseRoute::Auto, 0usize, 0usize); BATCH_OPS];
    let mut batch_len = 0usize;
    let mut run_len = 0usize;
    let mut sent = 0usize;
    let mut start = 0usize;

    let flush_run = |batch_ops: &[virtual_hid::Op],
                     batch_len: &mut usize,
                     run_items: &[(usize, MouseRoute, usize, usize)],
                     run_len: &mut usize,
                     sent: &mut usize,
                     inject: &mut dyn FnMut(&[INPUT]) -> usize,
                     apply_ops: &mut dyn FnMut(&[virtual_hid::Op]) -> usize|
     -> bool {
        let items = *run_len;
        if items == 0 {
            return true;
        }
        let ops_slice = &batch_ops[..*batch_len];
        let applied = apply_ops(ops_slice).min(ops_slice.len());
        *batch_len = 0;
        *run_len = 0;
        if applied == ops_slice.len() {
            *sent += items;
            return true;
        }
        for &(idx, route, op_start, op_end) in &run_items[..items] {
            if op_end <= applied {
                *sent += 1;
                continue;
            }
            let rem_start = applied.max(op_start);
            let ok = if route == MouseRoute::Virtual {
                ops_slice[rem_start..op_end]
                    .iter()
                    .all(|op| matches!(op, virtual_hid::Op::Button(_, false)))
            } else if rem_start == op_start {
                inject(std::slice::from_ref(&inputs[idx])) == 1
            } else {
                inject_op_suffix(&ops_slice[rem_start..op_end], &inputs[idx], inject)
            };
            if !ok {
                return false;
            }
            *sent += 1;
        }
        true
    };

    for (i, input) in inputs.iter().enumerate() {
        if input.r#type == INPUT_KEYBOARD && route_of(i) != MouseRoute::Injection {
            // SAFETY: a keyboard INPUT holds its KEYBDINPUT in the union.
            let ki = unsafe { input.Anonymous.ki };
            if let Some((hid_key, down)) = vhf_keyboard_event(&ki) {
                let use_vhf = if down {
                    kb_routed && key_routes.get(&hid_key) != Some(&false)
                } else {
                    match key_routes.get(&hid_key).copied() {
                        Some(true) => true,
                        Some(false) => false,
                        None => kb_routed,
                    }
                };
                if use_vhf {
                    if run_len > 0
                        && !flush_run(
                            &batch_ops,
                            &mut batch_len,
                            &run_items,
                            &mut run_len,
                            &mut sent,
                            &mut inject,
                            &mut apply_ops,
                        )
                    {
                        return sent;
                    }
                    if start < i {
                        let n = inject(&inputs[start..i]);
                        record_sendinput_keys(&inputs[start..start + n], key_routes);
                        sent += n;
                        if n < i - start {
                            return sent;
                        }
                    }
                    if apply_key(hid_key, down) {
                        if down {
                            key_routes.insert(hid_key, true);
                        } else {
                            key_routes.remove(&hid_key);
                        }
                        sent += 1;
                    } else if !down && key_routes.remove(&hid_key) == Some(true) {
                        // Key was pressed via VHF (whose driver releases all keys on loss);
                        // do not inject an unmatched SendInput key-up.
                        sent += 1;
                    } else {
                        // Clean fallback to SendInput if VHF keyboard dropped mid-batch.
                        let n = inject(std::slice::from_ref(input));
                        if n == 1 {
                            if down {
                                key_routes.insert(hid_key, false);
                            } else {
                                key_routes.remove(&hid_key);
                            }
                        }
                        sent += n;
                        if n == 0 {
                            return sent;
                        }
                    }
                    start = i + 1;
                    continue;
                }
            }
        }
        let mut virtual_entry = None;
        if input.r#type == INPUT_MOUSE {
            let route = route_of(i);
            if route != MouseRoute::Injection && (route != MouseRoute::Auto || routed) {
                // SAFETY: a mouse INPUT holds its MOUSEINPUT in the union.
                let mi = unsafe { input.Anonymous.mi };
                let is_single = if mi.dwFlags.contains(MOUSEEVENTF_MOVE)
                    && mi.dwFlags.contains(MOUSEEVENTF_ABSOLUTE)
                {
                    *single.get_or_insert_with(&mut single_display)
                } else {
                    false
                };
                if let Some(len) = virtual_hid::hid_ops(&mi, is_single, &mut ops) {
                    virtual_entry = Some((route, len));
                }
            }
        }
        let Some((route, len)) = virtual_entry else {
            if run_len > 0 {
                if !flush_run(
                    &batch_ops,
                    &mut batch_len,
                    &run_items,
                    &mut run_len,
                    &mut sent,
                    &mut inject,
                    &mut apply_ops,
                ) {
                    return sent;
                }
                start = i;
            }
            continue;
        };
        // Keys and SendInput-routed mouse inputs before this virtual run go first, in order.
        if run_len == 0 && start < i {
            let n = inject(&inputs[start..i]);
            record_sendinput_keys(&inputs[start..start + n], key_routes);
            sent += n;
            if n < i - start {
                return sent;
            }
        }
        if (run_len == BATCH_OPS || batch_len + len > BATCH_OPS)
            && !flush_run(
                &batch_ops,
                &mut batch_len,
                &run_items,
                &mut run_len,
                &mut sent,
                &mut inject,
                &mut apply_ops,
            )
        {
            return sent;
        }
        let op_start = batch_len;
        batch_ops[batch_len..batch_len + len].copy_from_slice(&ops[..len]);
        batch_len += len;
        run_items[run_len] = (i, route, op_start, batch_len);
        run_len += 1;
        start = i + 1;
    }
    if run_len > 0
        && !flush_run(
            &batch_ops,
            &mut batch_len,
            &run_items,
            &mut run_len,
            &mut sent,
            &mut inject,
            &mut apply_ops,
        )
    {
        return sent;
    }
    if start < inputs.len() {
        let n = inject(&inputs[start..]);
        record_sendinput_keys(&inputs[start..start + n], key_routes);
        sent += n;
    }
    sent
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse_input(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn key_input(vk: u16) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: 0,
                    dwFlags: KEYBD_EVENT_FLAGS(0),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    #[test]
    fn coalesces_consecutive_virtual_mouse_ops_and_skips_display_query_for_relative() {
        let inputs = [
            mouse_input(MOUSEEVENTF_MOVE, 3, -2),
            mouse_input(MOUSEEVENTF_MOVE, 4, 5),
            mouse_input(MOUSEEVENTF_LEFTDOWN, 0, 0),
            key_input(0x41),
            mouse_input(MOUSEEVENTF_LEFTUP, 0, 0),
        ];
        let mut display_queries = 0usize;
        let mut injected_counts = Vec::new();
        let mut applied_batches = Vec::new();
        let sent = deliver_virtual(
            &inputs,
            true,
            false,
            &mut BTreeMap::new(),
            |_| MouseRoute::Auto,
            |slice| {
                injected_counts.push(slice.len());
                slice.len()
            },
            || {
                display_queries += 1;
                true
            },
            |ops| {
                applied_batches.push(ops.to_vec());
                ops.len()
            },
            |_, _| false,
        );
        assert_eq!(sent, 5);
        assert_eq!(
            display_queries, 0,
            "relative inputs must not query SM_CMONITORS"
        );
        assert_eq!(injected_counts, [1]);
        assert_eq!(
            applied_batches,
            vec![
                vec![
                    virtual_hid::Op::Motion(3, -2),
                    virtual_hid::Op::Motion(4, 5),
                    virtual_hid::Op::Button(
                        butterpollo_input_policy::virtual_hid::button::LEFT,
                        true
                    ),
                ],
                vec![virtual_hid::Op::Button(
                    butterpollo_input_policy::virtual_hid::button::LEFT,
                    false,
                )],
            ]
        );
    }

    #[test]
    fn absolute_mouse_queries_single_display_once_per_batch() {
        let abs = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
        let inputs = [mouse_input(abs, 1000, 2000), mouse_input(abs, 3000, 4000)];
        let mut display_queries = 0usize;
        let mut applied_batches = Vec::new();
        let sent = deliver_virtual(
            &inputs,
            true,
            false,
            &mut BTreeMap::new(),
            |_| MouseRoute::Auto,
            |slice| slice.len(),
            || {
                display_queries += 1;
                true
            },
            |ops| {
                applied_batches.push(ops.to_vec());
                ops.len()
            },
            |_, _| false,
        );
        assert_eq!(sent, 2);
        assert_eq!(display_queries, 1);
        assert_eq!(applied_batches.len(), 1);
        assert_eq!(applied_batches[0].len(), 2);
    }

    #[test]
    fn vhf_keyboard_routes_physical_keys_in_order_and_falls_back_for_unicode() {
        use butterpollo_input_policy::hid_keymap::HidKey;
        let scan_key = |scan: u16| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: scan,
                    dwFlags: KEYEVENTF_SCANCODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let unicode_key = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: 0x00E9, // 'é'
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let inputs = [
            scan_key(0x1E), // physical 'A' scancode -> VHF
            mouse_input(MOUSEEVENTF_MOVE, 5, 5),
            unicode_key,     // Unicode -> SendInput fallback
            key_input(0x5A), // layout-dependent VK 'Z' without scancode -> SendInput fallback
            scan_key(0x30),  // physical 'B' scancode -> VHF
        ];
        let order = std::cell::RefCell::new(Vec::new());
        let sent = deliver_virtual(
            &inputs,
            true,
            true,
            &mut BTreeMap::new(),
            |_| MouseRoute::Auto,
            |slice| {
                order
                    .borrow_mut()
                    .push(format!("sendinput:{}", slice.len()));
                slice.len()
            },
            || true,
            |ops| {
                order.borrow_mut().push(format!("mouse:{}", ops.len()));
                ops.len()
            },
            |key, down| {
                order.borrow_mut().push(format!("vhf:{key:?}:{down}"));
                true
            },
        );
        assert_eq!(sent, 5);
        assert_eq!(
            order.into_inner(),
            vec![
                format!("vhf:{:?}:true", HidKey::Keyboard(0x04)),
                "mouse:1".to_owned(),
                "sendinput:2".to_owned(),
                format!("vhf:{:?}:true", HidKey::Keyboard(0x05)),
            ]
        );
    }

    #[test]
    fn vhf_keyboard_failure_falls_back_cleanly_to_sendinput() {
        let scan_a = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: 0x1E,
                    dwFlags: KEYEVENTF_SCANCODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let inputs = [scan_a];
        let mut injected = 0usize;
        let sent = deliver_virtual(
            &inputs,
            false,
            true,
            &mut BTreeMap::new(),
            |_| MouseRoute::Auto,
            |slice| {
                injected += slice.len();
                slice.len()
            },
            || true,
            |_| 0,
            |_, _| false, // simulated VHF drop mid-stream
        );
        assert_eq!(sent, 1);
        assert_eq!(injected, 1);
    }

    #[test]
    fn vhf_keyboard_routes_all_f1_to_f24_normalized_and_vk_only() {
        use butterpollo_input_policy::hid_keymap::HidKey;
        let scans: [(u16, u16, u8); 24] = [
            (0x70, 0x3B, 0x3A),
            (0x71, 0x3C, 0x3B),
            (0x72, 0x3D, 0x3C),
            (0x73, 0x3E, 0x3D),
            (0x74, 0x3F, 0x3E),
            (0x75, 0x40, 0x3F),
            (0x76, 0x41, 0x40),
            (0x77, 0x42, 0x41),
            (0x78, 0x43, 0x42),
            (0x79, 0x44, 0x43),
            (0x7A, 0x57, 0x44),
            (0x7B, 0x58, 0x45),
            (0x7C, 0x64, 0x68),
            (0x7D, 0x65, 0x69),
            (0x7E, 0x66, 0x6A),
            (0x7F, 0x67, 0x6B),
            (0x80, 0x68, 0x6C),
            (0x81, 0x69, 0x6D),
            (0x82, 0x6A, 0x6E),
            (0x83, 0x6B, 0x6F),
            (0x84, 0x6C, 0x70),
            (0x85, 0x6D, 0x71),
            (0x86, 0x6E, 0x72),
            (0x87, 0x76, 0x73),
        ];
        for (vk, scan, expected_hid) in scans {
            let norm = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: scan,
                        dwFlags: KEYEVENTF_SCANCODE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let vk_only = key_input(vk);
            let mut got = Vec::new();
            let sent = deliver_virtual(
                &[norm, vk_only],
                false,
                true,
                &mut BTreeMap::new(),
                |_| MouseRoute::Auto,
                |_| panic!("F-keys must not fall back to SendInput when VHF keyboard is ready"),
                || true,
                |_| 0,
                |key, down| {
                    got.push((key, down));
                    true
                },
            );
            assert_eq!(sent, 2);
            assert_eq!(
                got,
                vec![
                    (HidKey::Keyboard(expected_hid), true),
                    (HidKey::Keyboard(expected_hid), true),
                ]
            );
        }
    }

    #[test]
    fn sendinput_pressed_key_releases_via_sendinput_after_vhf_recovery() {
        let scan_down = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: 0x1E,
                    dwFlags: KEYEVENTF_SCANCODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let scan_up = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: 0x1E,
                    dwFlags: KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let mut key_routes = BTreeMap::new();
        // 1. Key pressed while VHF is down -> falls back to SendInput and records false.
        let mut injected_down = 0usize;
        let sent = deliver_virtual(
            &[scan_down],
            false,
            false,
            &mut key_routes,
            |_| MouseRoute::Auto,
            |slice| {
                injected_down += slice.len();
                slice.len()
            },
            || true,
            |_| 0,
            |_, _| panic!("VHF must not be called when kb_routed is false"),
        );
        assert_eq!(sent, 1);
        assert_eq!(injected_down, 1);

        // 2. Another stream reopens VHF (`kb_routed = true`); releasing the SendInput-pressed
        //    key must still route to SendInput so it never sticks.
        let mut injected_up = 0usize;
        let sent = deliver_virtual(
            &[scan_up],
            false,
            true,
            &mut key_routes,
            |_| MouseRoute::Auto,
            |slice| {
                injected_up += slice.len();
                slice.len()
            },
            || true,
            |_| 0,
            |_, _| panic!("SendInput-pressed key release must not route to VHF"),
        );
        assert_eq!(sent, 1);
        assert_eq!(injected_up, 1);
        assert!(key_routes.is_empty());
    }

    #[test]
    fn non_console_session_skips_virtual_hid_without_warning() {
        use butterpollo_config::config::Config;
        use butterpollo_session::session::Warnings;
        use std::sync::Arc;

        fn count_inputs(inputs: &[INPUT]) -> usize {
            inputs.len()
        }

        let display = r"\\.\DISPLAY99";
        let config = Config::parse("mouse_mode = virtual_mouse\n").unwrap();
        let warnings = Arc::new(Warnings::default());
        let w = warnings.clone();
        let mut injector = Injector::new_options_reported(display, "vhf", &config, w).unwrap();
        injector.inject = count_inputs;
        injector.start_virtual_devices_for_session(false);

        assert!(!injector.vhf_keyboard);
        assert!(!injector.cursor_wake);
        assert!(!injector.virtual_mouse);
        assert!(!injector.vhf_mouse);
        assert!(!injector.touchpad);
        assert!(!injector.vhf_touchpad);
        assert!(!injector.virtual_mouse_ready());
        assert!(!injector.virtual_keyboard_ready());
        assert!(warnings.snapshot().is_empty());

        let inputs = [mouse_input(MOUSEEVENTF_MOVE, 5, -3), key_input(0x41)];
        assert_eq!(injector.deliver(&inputs), 2);
        injector.note_client_cursor_enabled();
        drop(injector);
    }

    #[test]
    fn partial_virtual_mouse_failure_falls_back_only_for_unapplied_suffix() {
        let wheel = |amount: i32| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: amount as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let inputs = [
            mouse_input(MOUSEEVENTF_MOVE, 3, -2),
            wheel(120),
            mouse_input(MOUSEEVENTF_MOVE, 9, 4),
        ];
        let mut injected = Vec::new();
        let sent = deliver_virtual(
            &inputs,
            true,
            false,
            &mut BTreeMap::new(),
            |_| MouseRoute::Auto,
            |slice| {
                for input in slice {
                    // SAFETY: test inputs here are mouse inputs.
                    let mi = unsafe { input.Anonymous.mi };
                    injected.push((mi.dx, mi.dy, mi.mouseData as i32, mi.dwFlags));
                }
                slice.len()
            },
            || true,
            |ops| {
                assert_eq!(ops.len(), 3);
                // First two ops succeeded before the handle dropped on the third.
                2
            },
            |_, _| false,
        );
        assert_eq!(sent, 3);
        assert_eq!(
            injected,
            vec![(9, 4, 0, MOUSEEVENTF_MOVE)],
            "already-applied move and wheel must not be replayed via SendInput"
        );

        // Partial failure inside a single multi-op INPUT (`MOVE | WHEEL`) replays only the unapplied op.
        let combined = [INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 7,
                    dy: -5,
                    mouseData: 120,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_WHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }];
        let mut suffix_injected = Vec::new();
        let sent = deliver_virtual(
            &combined,
            true,
            false,
            &mut BTreeMap::new(),
            |_| MouseRoute::Auto,
            |slice| {
                for input in slice {
                    // SAFETY: test inputs here are mouse inputs.
                    let mi = unsafe { input.Anonymous.mi };
                    suffix_injected.push((mi.dx, mi.dy, mi.mouseData as i32, mi.dwFlags));
                }
                slice.len()
            },
            || true,
            |ops| {
                assert_eq!(ops.len(), 2);
                1
            },
            |_, _| false,
        );
        assert_eq!(sent, 1);
        assert_eq!(suffix_injected, vec![(0, 0, 120, MOUSEEVENTF_WHEEL)]);
    }

    #[test]
    fn injection_routed_modifier_group_sends_atomically_via_sendinput_with_vhf_ready() {
        use butterpollo_input_policy::hid_keymap::HidKey;
        let unicode_target = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: 0x00E9,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let mut wrapped = Injector::with_modifiers(unicode_target, 0x01, false);
        wrapped.push(key_input(0x70)); // trailing VHF-capable F1 (`Auto`)
        let routes = [
            MouseRoute::Injection,
            MouseRoute::Injection,
            MouseRoute::Injection,
            MouseRoute::Auto,
        ];
        let mut key_routes = BTreeMap::new();
        let order = std::cell::RefCell::new(Vec::new());
        let sent = deliver_virtual(
            &wrapped,
            false,
            true,
            &mut key_routes,
            |i| routes[i],
            |slice| {
                order
                    .borrow_mut()
                    .push(format!("sendinput:{}", slice.len()));
                slice.len()
            },
            || true,
            |_| 0,
            |key, down| {
                order.borrow_mut().push(format!("vhf:{key:?}:{down}"));
                true
            },
        );
        assert_eq!(sent, 4);
        assert_eq!(
            *order.borrow(),
            vec![
                "sendinput:3".to_owned(),
                format!("vhf:{:?}:true", HidKey::Keyboard(0x3A)),
            ]
        );
        assert_eq!(key_routes, BTreeMap::from([(HidKey::Keyboard(0x3A), true)]));
    }

    #[test]
    fn vhf_touchpad_recovery_grace_waits_after_reported_open_and_falls_back_after_timeout() {
        let t0 = Instant::now();
        let mut recovery = None;
        // Initial open failure (never opened yet): falls back immediately.
        assert!(!should_wait_for_vhf_touchpad_recovery(
            false,
            &mut recovery,
            t0
        ));
        assert!(recovery.is_none());

        // Mid-stream loss after VHF was active: waits inside 3 s grace window.
        assert!(should_wait_for_vhf_touchpad_recovery(
            true,
            &mut recovery,
            t0
        ));
        assert_eq!(recovery, Some(t0));
        assert!(should_wait_for_vhf_touchpad_recovery(
            true,
            &mut recovery,
            t0 + Duration::from_secs(2)
        ));
        // Once the 3 s grace window expires, falls back cleanly.
        assert!(!should_wait_for_vhf_touchpad_recovery(
            true,
            &mut recovery,
            t0 + VHF_TOUCHPAD_RECOVERY_GRACE
        ));
        assert!(recovery.is_none());
    }
}
