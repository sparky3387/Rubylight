//! Input packet decoding, queuing, injector/gamepad readiness, and couch-menu batch
//! application for control peers.

use super::super::*;
use super::haptics::haptics_negotiated;
use super::peer::ControlPeer;
use butterpollo_session::direct_input::{ReliableInput, StreamKey};

/// Extracts cross-channel fence metadata from a decoded reliable ENet input event so delayed
/// direct-UDP datagrams cannot overwrite discrete releases, neutral returns, or gyro parks.
fn reliable_direct_input_notice(event: &input::Input) -> Option<ReliableInput> {
    match event {
        input::Input::Controller {
            id,
            active,
            buttons,
            left_trigger,
            right_trigger,
            sticks,
        } if *id < 16 => {
            let zero_axes = u8::from(*left_trigger == 0)
                | (u8::from(*right_trigger == 0) << 1)
                | (u8::from(sticks[0] == 0 && sticks[1] == 0) << 2)
                | (u8::from(sticks[2] == 0 && sticks[3] == 0) << 3);
            Some(ReliableInput::Controller {
                controller: *id as u8,
                active_mask: *active,
                buttons: *buttons,
                zero_axes,
            })
        }
        input::Input::Arrival { id, .. } if *id < 16 => {
            Some(ReliableInput::ControllerArrival { controller: *id })
        }
        input::Input::Motion { id, kind: 2, xyz }
            if *id < 16 && xyz[0] == 0.0 && xyz[1] == 0.0 && xyz[2] == 0.0 =>
        {
            Some(ReliableInput::GyroPark { controller: *id })
        }
        input::Input::ControllerTouch {
            id,
            event,
            touchpad,
            pointer,
            ..
        } if *id < 16 => match *event {
            1 => Some(ReliableInput::ControllerTouchDown {
                controller: *id,
                bucket: StreamKey::touch_bucket(*touchpad, *pointer),
            }),
            2 | 4 | 6 => Some(ReliableInput::ControllerTouchEnd {
                controller: *id,
                bucket: StreamKey::touch_bucket(*touchpad, *pointer),
            }),
            7 => Some(ReliableInput::ControllerTouchCancelAll { controller: *id }),
            _ => None,
        },
        _ => None,
    }
}

/// Decodes and queues an incoming `0x0206` input packet. Returns cross-channel fence metadata
/// for reliable ENet callers to record in [`butterpollo_session::direct_input::DirectInputTable`].
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_input_packet(
    h: &Shared,
    peer_channels: usize,
    p: &mut ControlPeer,
    s: &Arc<Session>,
    payload: &[u8],
    encrypted: bool,
    legacy_buf: &mut Vec<u8>,
) -> Option<ReliableInput> {
    let speaker = super::ps_speaker::negotiated(s, peer_channels);
    // A 20-byte speaker binding shares the touchpad packet's magic; its length alone routes it.
    if encrypted
        && super::ps_speaker::take_binding(
            p,
            s,
            payload,
            speaker && s.launch.client.allows(1 << 8) && h.device_guests.admits(s, 1 << 8),
        )
    {
        return None;
    }
    let event = if encrypted {
        input::decode(payload)
    } else {
        p.legacy
            .open_into(&s.launch.key, payload, legacy_buf)
            .and_then(input::decode)
    };
    match event {
        // Say once per kind that the device may not
        // send it: dropped silently, a phone's
        // controller looked undetected.
        Ok(event) if !s.launch.client.allows(required_permission(&event)) => {
            let permission = required_permission(&event);
            if p.denied & permission == 0 {
                p.denied |= permission;
                let (code, message) = input::denied_warning(&event, &s.launch.client.name);
                s.launch.warnings.set(&code, message);
            }
            None
        }
        // A guest's input needs its guest permission, and keys and
        // the mouse go only to their one holder (`multiclient`).
        Ok(event) if !h.device_guests.admits(s, required_permission(&event)) => None,
        Ok(mut event) => {
            s.note_input(&event, p.seen);
            let notice = reliable_direct_input_notice(&event);
            super::ps_speaker::input(p, &mut event, speaker);
            p.audio_haptics
                .input(&mut event, haptics_negotiated(&s.config, peer_channels));
            if let input::Input::Arrival { capabilities, .. } = &event
                && let Some(hint) = butterpollo_input_policy::input_policy::steam_input_hint(
                    &s.launch.client.name,
                    *capabilities,
                )
            {
                s.launch.warnings.set("input_steam_input", hint);
            } else if matches!(event, input::Input::Motion { .. }) {
                s.launch.warnings.clear("input_steam_input");
            }
            if matches!(
                event,
                input::Input::Relative { .. }
                    | input::Input::Absolute { .. }
                    | input::Input::Touch { .. }
                    | input::Input::Pen { .. }
            ) && let Some(window) = p.pointer_gaps.note(Instant::now())
            {
                tracing::info!(
                    client = %s.launch.client.name,
                    moves = window.arrivals,
                    gaps_25_50 = window.gaps_25_50,
                    gaps_50_plus = window.gaps_50_plus,
                    pauses = window.pauses,
                    max_gap_ms = window.max_gap_ms,
                    inject_max_ms = std::mem::take(&mut p.inject_max).as_secs_f32() * 1000.,
                    "pointer arrivals"
                );
            }
            // Frame Warp's input history, for a client that asked:
            // a short queue push before the event is injected.
            if s.frame_warp.enabled() {
                match &event {
                    input::Input::Relative { x, y } => s.frame_warp.on_mouse(*x, *y, p.seen),
                    input::Input::Controller { id, sticks, .. } => {
                        s.frame_warp
                            .on_controller(*id, (sticks[2], sticks[3]), p.seen)
                    }
                    // Frame Warp 2's gyro: only the requested pad's readings are queued.
                    input::Input::Motion { id, kind, xyz } => {
                        s.frame_warp.on_motion(*id, *kind, *xyz, p.seen)
                    }
                    _ => {}
                }
            }
            // Motion and buttons for emulators (`enable_dsu_server`).
            crate::dsu::observe(&p.id, &event);
            if !queue_input(&mut p.inputs, event) {
                // Warnings::set logs it as well.
                s.launch.warnings.set("input_overflow", INPUT_OVERFLOW);
                s.stop();
            }
            notice
        }
        Err(e) => {
            if let Some(error) = first_steam_attributes_refusal(&mut p.steam_attributes_refused, &e)
            {
                tracing::warn!(client=%s.launch.client.name, %error, "ignoring Steam Controller attributes");
            } else {
                tracing::debug!(error=%e,"invalid input packet");
            }
            None
        }
    }
}

/// Ensures `p`'s co-op slot or desktop injector and controllers are initialized; returns
/// `false` if effective configuration could not be loaded (caller skips the rest of this
/// peer's pass).
pub(super) fn ensure_input_ready(
    h: &Shared,
    control_wake: &Arc<UdpSocket>,
    p: &mut ControlPeer,
    s: &Arc<Session>,
) -> bool {
    // A co-op player's input drives its slot's pad and never
    // the desktop: it gets no injector.
    if s.launch.nucleus.is_some() && !p.coop_tried {
        p.coop_tried = true;
        p.coop = effective_config(h, &s.launch)
            .inspect_err(|e| tracing::warn!(error = %format!("{e:#}"), "co-op input configuration unavailable"))
            .ok()
            .and_then(|c| crate::nucleus::Player::of(h, &s.launch, &c));
        if p.coop.is_none() {
            tracing::warn!(client = %s.launch.client.name, "co-op input has no co-op session: this player's input is dropped");
        }
    }
    // Made before input comes; after a failure, again when it
    // does. Making it with the first input held that input up.
    #[cfg(any(test, feature = "test-support"))]
    if s.launch.nucleus.is_none()
        && h.reconnect_fixture()
            .is_some_and(|f| f.record_inputs.load(Ordering::Acquire))
    {
        p.injector_tried = true;
        return true;
    }
    if s.launch.nucleus.is_none()
        && p.injector.is_none()
        && (!p.inputs.is_empty() || !p.injector_tried)
    {
        p.injector_tried = true;
        let c = match effective_config(h, &s.launch) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "input configuration unavailable");
                p.inputs.clear();
                return false;
            }
        };
        let output_rev = s.output_revision();
        let output = s.output.read().unwrap().clone();
        // Keys, clicks and moves need no controller: create the injector immediately and
        // acquire controllers off the control thread so a blocking unplug/join never stalls
        // other peers' input.
        match Injector::new_options_reported(
            if output.is_empty() {
                config::output_name(&c)
            } else {
                &output
            },
            config::gamepad_setting(&c),
            &c,
            s.launch.warnings.clone(),
        ) {
            Ok(mut i) => {
                i.set_feedback_waker(control_wake.clone());
                i.set_client_controller_allowed(
                    s.launch
                        .client
                        .allows(butterpollo_input_policy::input::CONTROLLER_PERMISSION)
                        && h.device_guests
                            .admits(s, butterpollo_input_policy::input::CONTROLLER_PERMISSION),
                );
                s.launch.warnings.clear("input_initialization");
                i.set_stream_size(s.config.width, s.config.height);
                if s.client_cursor.active() {
                    i.note_client_cursor_enabled();
                }
                p.injector = Some(i);
                p.pads_wait.note_output_revision(output_rev);
                p.keyboard_layout.refresh();
                p.pads_wait.start_async(h, s, control_wake, Some(c));
            }
            Err(e) => s.launch.warnings.set(
                "input_initialization",
                format!(
                    "Input initialization failed ({e:#}); controls are unavailable. Check Input settings and the selected display, then reconnect."
                ),
            ),
        }
    }
    // Poll async controller acquisition and schedule retries without blocking the control thread.
    if let Some(i) = &mut p.injector
        && let Some(held) =
            p.pads_wait
                .poll_async(Instant::now(), h, s, control_wake, i, &p.controller_audio)
    {
        // What they missed that the client sends once, before what came since.
        p.inputs.splice(0..0, held);
    }
    true
}

/// Before `p`'s input is applied: the keyboard layout follows saves of `keyboard_layout`
/// and a coalesced report (read here; the injector only takes it), and the injector
/// follows the stream's display and size. Again in the same pass it changes nothing.
pub(super) fn follow_session(h: &Shared, p: &mut ControlPeer, s: &Session) {
    p.keyboard_layout.follow(
        h.config_version.load(Ordering::Acquire),
        &s.launch.warnings,
        Instant::now(),
        || *s.keyboard_layout.lock().unwrap(),
        || effective_config(h, &s.launch),
    );
    if let Some(i) = &mut p.injector {
        // The stream's display can be created or renamed after
        // input began; absolute input follows it, skipping the RwLock
        // read on steady-state 1000 Hz passes while the revision stands.
        let output_rev = s.output_revision();
        if p.pads_wait.output_revision_changed(output_rev) {
            i.set_output(&s.output.read().unwrap());
        }
        // So does the stream's size, which the client can change (0x5532).
        let mode = s.stream_mode();
        i.set_stream_size(mode.width, mode.height);
        // And keys the device's keyboard layout (0x553E).
        if let Some(layout) = p.keyboard_layout.take() {
            i.set_keyboard_layout(layout);
        }
        i.set_client_controller_allowed(
            s.launch
                .client
                .allows(butterpollo_input_policy::input::CONTROLLER_PERMISSION)
                && h.device_guests
                    .admits(s, butterpollo_input_policy::input::CONTROLLER_PERMISSION),
        );
        i.follow_keyboard_layout();
    }
}

/// Applies `p`'s queued input: a co-op player's goes to its slot, and otherwise the
/// couch menu takes what it needs and the game gets the rest. `received` is when the
/// pass read its first datagram; the wait to injection goes to `stream timings`.
pub(super) fn apply_input(
    h: &Shared,
    p: &mut ControlPeer,
    s: &Arc<Session>,
    menus: &mut crate::couch_menu::Workers,
    monitor_switches: &std::sync::mpsc::SyncSender<(Arc<Session>, u8)>,
    received: Option<Instant>,
) {
    p.pads_wait.hold(&mut p.inputs);
    let measured = !p.inputs.is_empty() && (p.injector.is_some() || p.coop.is_some());
    // Nor the couch menu, which the PC's display would show.
    if s.launch.nucleus.is_some() {
        let events = std::mem::take(&mut p.inputs);
        if let Some(player) = &mut p.coop {
            for event in events {
                player.input(event, &s.launch.warnings);
            }
        }
    } else {
        super::monitor_switch::filter_input(h, p, s, monitor_switches);
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fixture) = h.reconnect_fixture()
            && fixture.record_inputs.load(Ordering::Acquire)
            && !butterpollo_input_policy::couch_menu::Shared::is_open(s.couch_menu.load())
            && !p.inputs.is_empty()
        {
            fixture
                .forwarded_inputs
                .lock()
                .unwrap()
                .extend(p.inputs.iter().cloned());
        }
    }
    let injecting = Instant::now();
    let batch =
        crate::couch_menu::apply_batch(&mut p.couch, p.injector.as_mut(), &mut p.inputs, injecting);
    let injected = Instant::now();
    // Automatic mouse mode: record injected mouse input with the post-injection timestamp so only
    // a genuinely post-injection capture sample can prove the PC held the cursor against it.
    if s.client_cursor.state_session() {
        s.client_cursor.note_mouse_input(&p.inputs, injected);
    }
    p.inject_max = p.inject_max.max(injected - injecting);
    if measured && let Some(received) = received {
        s.stats
            .input_latency
            .lock()
            .unwrap()
            .record(injected.saturating_duration_since(received));
    }
    if let Some(reason) = batch.refused {
        tracing::warn!(client = %s.launch.client.name, "{reason}");
        s.launch.warnings.event(
            "couch_menu",
            reason,
            butterpollo_session::session::EVENT_PERIOD,
        );
    }
    if batch.tick {
        s.couch_menu.request_tick();
    }
    menus.send(h, s, batch.nav);
    for e in batch.errors {
        s.launch.warnings.event("input_injection", format!("Input injection failed ({e:#}); keyboard, mouse, touch or pen actions may be missing. Unlock the desktop and check Windows input permissions or disable native touch/pen if unsupported."), butterpollo_session::session::EVENT_PERIOD);
    }
    p.inputs.clear();
}

/// Releases the input kinds required by `kind` for `p`'s injector: mouse handoffs release only
/// mouse/pointer state so held keyboard keys stay down during shared-keyboard co-op, while
/// permission revocation releases both keyboard and mouse and resets monitor-switch modifiers.
pub(super) fn apply_guest_release(p: &mut ControlPeer, kind: crate::multiclient::ReleaseKind) {
    let Some(i) = &mut p.injector else {
        return;
    };
    match kind {
        crate::multiclient::ReleaseKind::Mouse => i.release_mouse(),
        crate::multiclient::ReleaseKind::KeyboardMouse => {
            i.release_keyboard_mouse();
            p.monitor_switch.reset();
        }
    }
}

/// Injects queued player input for every ready (or newly readiable) peer immediately after
/// `host.service()`, before periodic feedback, QoS, clipboard, extension, or sweep work.
/// Records peers injected in `injected` so `poll_peer` does not repeat `follow_session` and
/// `apply_input` in the same pass.
pub(super) fn inject_pending_inputs(
    h: &Shared,
    control_wake: &Arc<UdpSocket>,
    peers: &mut HashMap<PeerID, ControlPeer>,
    menus: &mut crate::couch_menu::Workers,
    monitor_switches: &std::sync::mpsc::SyncSender<(Arc<Session>, u8)>,
    received: Option<Instant>,
    injected: &mut Vec<PeerID>,
) {
    injected.clear();
    // Any peer that lost pointer ownership or keyboard-and-mouse permission lets go before the
    // new holder's input lands.
    for p in peers.values_mut() {
        if p.injector.is_some()
            && let Some(kind) = p
                .session
                .as_deref()
                .and_then(|s| h.device_guests.take_release(s))
        {
            apply_guest_release(p, kind);
        }
    }
    // Input first, for every peer: none waits for another peer's housekeeping
    // (feedback, notices, cursor shapes, USB answers).
    for (peer_id, p) in peers.iter_mut() {
        let Some(s) = p.session.clone() else { continue };
        if p.inputs.is_empty() || s.stopping() {
            continue;
        }
        let is_ready = |p: &ControlPeer| match s.launch.nucleus {
            Some(_) => p.coop.is_some(),
            None => p.injector.is_some(),
        };
        if !is_ready(p) && !ensure_input_ready(h, control_wake, p, &s) {
            continue;
        }
        if !is_ready(p) {
            #[cfg(any(test, feature = "test-support"))]
            if h.reconnect_fixture()
                .is_some_and(|f| f.record_inputs.load(Ordering::Acquire))
            {
                apply_input(h, p, &s, menus, monitor_switches, received);
                injected.push(*peer_id);
            }
            continue;
        }
        if let Some(i) = &mut p.injector
            && p.pads_wait.is_waiting()
            && let Some(held) =
                p.pads_wait
                    .poll_async(Instant::now(), h, &s, control_wake, i, &p.controller_audio)
        {
            p.inputs.splice(0..0, held);
        }
        super::event_loop::follow_couch_menu(h, control_wake, p, &s);
        follow_session(h, p, &s);
        if p.injector.is_some()
            && let Some(kind) = h.device_guests.take_release(&s)
        {
            apply_guest_release(p, kind);
        }
        apply_input(h, p, &s, menus, monitor_switches, received);
        injected.push(*peer_id);
    }
}

/// The refused Steam Controller attributes to warn about: only the first per
/// device, since a client that sends them malformed does so on every arrival.
/// Other invalid input stays a debug line.
pub(in crate::stream) fn first_steam_attributes_refusal(
    warned: &mut bool,
    error: &anyhow::Error,
) -> Option<input::SteamAttributesError> {
    let refusal = *error.downcast_ref::<input::SteamAttributesError>()?;
    (!std::mem::replace(warned, true)).then_some(refusal)
}

/// Decoded input waiting for the next injection pass.
pub(in crate::stream) const INPUT_QUEUE: usize = 512;

pub(in crate::stream) const INPUT_OVERFLOW: &str = "Input queue overflow: more than 512 input events waited for injection, so the stream was stopped. Reconnect to continue.";

fn is_gamepad_event(event: &input::Input) -> bool {
    matches!(
        event,
        input::Input::Controller { .. }
            | input::Input::Arrival { .. }
            | input::Input::ControllerTouch { .. }
            | input::Input::Motion { .. }
            | input::Input::Battery { .. }
            | input::Input::Haptics(_)
            | input::Input::SteamAttributes(_)
            | input::Input::ControllerIdentity(_)
    )
}

fn is_gamepad_barrier(event: &input::Input) -> bool {
    matches!(
        event,
        input::Input::Arrival { .. }
            | input::Input::Haptics(_)
            | input::Input::SteamAttributes(_)
            | input::Input::ControllerIdentity(_)
    )
}

/// Queues `event` for the next pass, coalescing across non-conflicting
/// interleaved streams (e.g. 1000 Hz mouse + 200 Hz accel + 200 Hz gyro +
/// 1000 Hz gamepad) without reordering within the desktop HID stream or
/// crossing controller arrival/button boundaries.
/// False when the queue is full: the caller stops the stream with `INPUT_OVERFLOW`.
pub(in crate::stream) fn queue_input(inputs: &mut Vec<input::Input>, event: input::Input) -> bool {
    let incoming_gamepad = is_gamepad_event(&event);
    if !is_gamepad_barrier(&event) {
        for prior in inputs.iter_mut().rev() {
            match prior.merge(&event) {
                input::Batch::Merged => return true,
                input::Batch::Skip => continue,
                input::Batch::Stop => {
                    if incoming_gamepad {
                        if is_gamepad_barrier(prior)
                            || input::Input::blocks_controller_reorder(prior, &event)
                            || std::mem::discriminant(&*prior) == std::mem::discriminant(&event)
                        {
                            break;
                        }
                    } else if !is_gamepad_event(prior) {
                        break;
                    }
                }
            }
        }
    }
    if inputs.len() >= INPUT_QUEUE {
        return false;
    }
    inputs.push(event);
    true
}

/// How often an injector made without the controllers tries for them again.
const PADS_RETRY: Duration = Duration::from_millis(25);

/// The controllers could not be had (the previous stream's are still closing): the stream's
/// card says keyboard and mouse work meanwhile.
pub fn controllers_wait(s: &Session, error: &anyhow::Error) {
    tracing::warn!(client = %s.launch.client.name, error = %format!("{error:#}"), "the controllers are not ready yet; keyboard and mouse work meanwhile, and they are tried again");
    s.launch.warnings.set(
        "input_initialization",
        "Controllers reconnect in a moment; keyboard and mouse work now.",
    );
}

/// Background controller-acquisition slot shared between the control thread and a one-shot
/// `"controller-acquire"` worker.
type PendingPads = Arc<Mutex<Option<Result<Arc<butterpollo_win_io::input::GamepadThread>>>>>;

/// An injector made without the controllers, because they could not be had yet: when it
/// tries for them again, and their input meanwhile. GameStream's control loop and the WebRTC
/// input worker alike.
#[derive(Default)]
pub struct PadsWait {
    retry: Option<Instant>,
    held: Vec<input::Input>,
    pending: Option<PendingPads>,
    waiting: bool,
    warned: bool,
    /// Last `Session::output_revision` synced into the peer's injector so
    /// `follow_session` skips `s.output.read()` on steady-state 1000 Hz passes.
    output_seen: u64,
}

impl PadsWait {
    /// Records the `Session::output_revision` already applied to the injector.
    pub(super) fn note_output_revision(&mut self, revision: u64) {
        self.output_seen = revision;
    }
    /// Returns whether `revision` differs from the last synced output revision,
    /// updating the cached revision when it changed.
    pub(super) fn output_revision_changed(&mut self, revision: u64) -> bool {
        if self.output_seen == revision {
            return false;
        }
        self.output_seen = revision;
        true
    }
    /// When it next tries for them, while it waits.
    pub fn retry_at(&self) -> Option<Instant> {
        self.retry
    }
    /// Whether controllers are still being acquired or retried.
    pub(super) fn is_waiting(&self) -> bool {
        self.waiting || self.retry.is_some() || self.pending.is_some()
    }
    /// They could not be had at `now`: tried again [`PADS_RETRY`] later.
    pub fn failed(&mut self, now: Instant) {
        self.retry = Some(now + PADS_RETRY);
        self.waiting = true;
    }
    /// Takes their input out of `inputs` while it waits ([`hold_pad_input`]); nothing once
    /// they are there.
    pub fn hold(&mut self, inputs: &mut Vec<input::Input>) {
        if self.waiting || self.retry.is_some() {
            hold_pad_input(inputs, &mut self.held);
        }
    }
    /// Tries for them when it is time at `now`: `attach` gets and gives them to the
    /// injector. Once they are there, what was held, to go in before anything newer.
    pub fn retry(
        &mut self,
        now: Instant,
        attach: impl FnOnce() -> Result<()>,
    ) -> Option<Vec<input::Input>> {
        if self.retry.is_none_or(|at| now < at) {
            return None;
        }
        match attach() {
            Ok(()) => {
                self.retry = None;
                self.waiting = false;
                self.pending = None;
                self.warned = false;
                Some(std::mem::take(&mut self.held))
            }
            Err(_) => {
                self.failed(now);
                None
            }
        }
    }

    /// Spawns a background worker to run `acquire` without blocking the control thread, waking
    /// `wake` when the result is ready. Returns `false` if the worker thread failed to spawn.
    fn start_with(
        &mut self,
        now: Instant,
        wake: Arc<UdpSocket>,
        acquire: impl FnOnce() -> Result<Arc<butterpollo_win_io::input::GamepadThread>> + Send + 'static,
    ) -> bool {
        if self.pending.is_some() {
            return true;
        }
        self.waiting = true;
        self.retry = None;
        let slot: PendingPads = Arc::new(Mutex::new(None));
        let worker_slot = slot.clone();
        match thread::Builder::new()
            .name("controller-acquire".into())
            .spawn(move || {
                let result = acquire();
                // Avoid storing a strong `Arc<GamepadThread>` after the peer has already dropped.
                if Arc::strong_count(&worker_slot) > 1 {
                    *worker_slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(result);
                    let _ = wake.send(&[1]);
                }
            }) {
            Ok(_) => {
                self.pending = Some(slot);
                true
            }
            Err(error) => {
                tracing::warn!(%error, "controller acquire worker did not start");
                self.failed(now);
                false
            }
        }
    }

    /// Polls any in-flight background controller acquisition without blocking.
    fn poll_pending(
        &mut self,
        now: Instant,
    ) -> Option<Result<Arc<butterpollo_win_io::input::GamepadThread>>> {
        let result = self.pending.as_ref().and_then(|slot| {
            slot.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
        })?;
        self.pending = None;
        match &result {
            Ok(_) => {
                self.retry = None;
                self.waiting = false;
            }
            Err(_) => self.failed(now),
        }
        Some(result)
    }

    /// Starts asynchronous controller acquisition for `s` off the control thread.
    pub(super) fn start_async(
        &mut self,
        h: &Shared,
        s: &Arc<Session>,
        control_wake: &Arc<UdpSocket>,
        initial_config: Option<Config>,
    ) {
        if self.pending.is_some() {
            return;
        }
        let h_bg = h.clone();
        let s_bg = s.clone();
        let started = self.start_with(Instant::now(), control_wake.clone(), move || {
            if s_bg.stopping() || h_bg.stop.load(Ordering::Acquire) {
                anyhow::bail!("session stopping");
            }
            let c = match initial_config {
                Some(c) => c,
                None => effective_config(&h_bg, &s_bg.launch)?,
            };
            let pads = crate::controller_sessions::acquire_for(&h_bg, &s_bg.launch, &c)?;
            if s_bg.stopping() || h_bg.stop.load(Ordering::Acquire) {
                drop(pads);
                anyhow::bail!("session stopping");
            }
            Ok(pads)
        });
        if !started && !self.warned {
            self.warned = true;
            controllers_wait(
                s,
                &anyhow::anyhow!("controller acquire worker did not start"),
            );
        }
    }

    /// Polls completed controller acquisition or kicks off a due retry; returns held pad inputs
    /// once attached.
    pub(super) fn poll_async(
        &mut self,
        now: Instant,
        h: &Shared,
        s: &Arc<Session>,
        control_wake: &Arc<UdpSocket>,
        injector: &mut Injector,
        announced: &[u8; 16],
    ) -> Option<Vec<input::Input>> {
        if let Some(result) = self.poll_pending(now) {
            return match result {
                Ok(pads) => {
                    attach_pads(injector, pads, announced);
                    if std::mem::take(&mut self.warned) {
                        controllers_back(s);
                    } else {
                        s.launch.warnings.clear("input_initialization");
                    }
                    Some(std::mem::take(&mut self.held))
                }
                Err(error) => {
                    if !s.stopping() && !h.stop.load(Ordering::Acquire) && !self.warned {
                        self.warned = true;
                        controllers_wait(s, &error);
                    }
                    None
                }
            };
        }
        if self.pending.is_none() && self.retry.is_some_and(|at| now >= at) {
            self.start_async(h, s, control_wake, None);
        }
        None
    }
}

/// The controllers came after [`controllers_wait`].
pub fn controllers_back(s: &Session) {
    s.launch.warnings.clear("input_initialization");
    tracing::info!(client = %s.launch.client.name, "the controllers are back");
}

/// Gives the injector the controller session's pads, and the USB audio the client announced
/// for them before they came.
pub fn attach_pads(
    i: &mut Injector,
    pads: Arc<butterpollo_win_io::input::GamepadThread>,
    announced: &[u8; 16],
) {
    i.use_gamepads(pads);
    for (id, flags) in announced.iter().copied().enumerate() {
        if flags != 0 {
            i.controller_audio(
                id as u16,
                controller_audio::CONTROL,
                &[1, 1, id as u8, 0, flags, 0, 0, 0],
            );
        }
    }
}

/// While the injector waits for the controllers, their input waits in `held` and the rest
/// goes on: keys, clicks and moves need no controller. What waits is trimmed as
/// [`drop_uninjectable_input`] says.
pub(in crate::stream) fn hold_pad_input(
    inputs: &mut Vec<input::Input>,
    held: &mut Vec<input::Input>,
) {
    if !inputs.iter().any(waits_for_pads) {
        return;
    }
    let (pads, rest): (Vec<_>, Vec<_>) =
        std::mem::take(inputs).into_iter().partition(waits_for_pads);
    *inputs = rest;
    held.extend(pads);
    drop_uninjectable_input(held);
}

/// Input only the controllers take.
fn waits_for_pads(event: &input::Input) -> bool {
    matches!(
        event,
        input::Input::Controller { .. }
            | input::Input::SteamAttributes(_)
            | input::Input::ControllerIdentity(_)
            | input::Input::Arrival { .. }
            | input::Input::ControllerTouch { .. }
            | input::Input::Motion { .. }
            | input::Input::Battery { .. }
            | input::Input::Haptics(_)
    )
}

/// While the controllers can't be acquired there is nothing to inject into:
/// keys, clicks and moves are dropped rather than replayed in one late burst
/// when acquire succeeds. State the client sends once stays: arrivals, so
/// the pads keep the kind the client announced, the haptics switch, Steam
/// attributes, and each pad's latest state, whose active mask removes pads.
const MAX_HELD_PAD_INPUTS: usize = 64;

pub(in crate::stream) fn drop_uninjectable_input(inputs: &mut Vec<input::Input>) {
    let mut seen_pads: Vec<u16> = Vec::new();
    let mut seen_setup: Vec<(std::mem::Discriminant<input::Input>, u8)> = Vec::new();
    let mut seen_haptics = false;
    let mut keep = vec![false; inputs.len()];
    let mut kept_count = 0usize;
    for (at, event) in inputs.iter().enumerate().rev() {
        if kept_count >= MAX_HELD_PAD_INPUTS {
            break;
        }
        let take = match event {
            input::Input::Arrival { id, .. } => {
                let key = (std::mem::discriminant(event), *id);
                !seen_setup.contains(&key) && {
                    seen_setup.push(key);
                    true
                }
            }
            input::Input::SteamAttributes(a) => {
                let key = (std::mem::discriminant(event), a.controller);
                !seen_setup.contains(&key) && {
                    seen_setup.push(key);
                    true
                }
            }
            input::Input::ControllerIdentity(c) => {
                let key = (std::mem::discriminant(event), c.controller);
                !seen_setup.contains(&key) && {
                    seen_setup.push(key);
                    true
                }
            }
            input::Input::Battery { id, .. } => {
                let key = (std::mem::discriminant(event), *id);
                !seen_setup.contains(&key) && {
                    seen_setup.push(key);
                    true
                }
            }
            input::Input::Haptics(_) => !std::mem::replace(&mut seen_haptics, true),
            input::Input::Controller { id, .. } => {
                !seen_pads.contains(id) && {
                    seen_pads.push(*id);
                    true
                }
            }
            _ => false,
        };
        if take {
            keep[at] = true;
            kept_count += 1;
        }
    }
    let mut at = 0;
    inputs.retain(|_| {
        let k = keep[at];
        at += 1;
        k
    });
}

#[cfg(test)]
mod tests;
