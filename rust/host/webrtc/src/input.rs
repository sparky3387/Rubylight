//! Input from a WebRTC client (`docs/webrtc-design.md`): the `gamepad` and `input` DataChannels
//! reach the same injector the GameStream control path drives, and rumble and gamepad mouse mode
//! go back to the client on the `control` channel.
//!
//! One worker thread per session owns everything stateful: the core's gamepad state machine and
//! `input` channel parser, the injector, and the permission check. The transport's hooks run on
//! the media thread and must return quickly, so they only queue a [`Message`]. Nothing is
//! batched or coalesced: a message is injected as soon as the worker wakes for it.
//!
//! The worker sleeps on its queue while the session is idle and wakes on a deadline only for
//! work that has one: the 50 ms pointer tick while a controller is in mouse mode, the
//! injector's own key repeat and delayed release, and the 8 ms feedback poll while a controller
//! is plugged in. Whatever the client still holds when the `input` channel closes, the stream
//! stops or the session is replaced is released first, through core's `HeldInput` tracker.
//!
//! The injector sits behind [`Sink`] so the tests never reach `SendInput` or a virtual pad on
//! the desktop they run on.
//!
//! Guests of a console stream (docs/browser-guests.md) send through the owner's worker: their
//! pads take slots in the owner's table, under ids of their own, so the injector's one active
//! mask covers everyone's and the slot limit holds for all of them. Each guest's input is checked
//! against its own permission here, on top of the owner device's: a view-only guest's input never
//! reaches the injector, whatever its page sends.

use anyhow::{Context, Result};
use butterpollo_input_policy::client_cursor::{
    CURSOR_POSITION_MESSAGE_TYPE, CURSOR_SHAPE_MESSAGE_TYPE, CursorShape, CursorShapeRequest,
};
use butterpollo_input_policy::input::{Input, required_permission};
use butterpollo_session::{
    session::EVENT_PERIOD,
    webrtc::{
        gamepad::{self, Action, Control, GamepadMessage, Gamepads},
        input::InputChannel,
    },
};
use butterpollo_stream::{
    state::{Session, Shared},
    stream::{RUMBLE_DATA, RUMBLE_TRIGGER_DATA, feedback_packets},
};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

mod guests;
mod queue;
mod sink;

use guests::Guest;
#[cfg(test)]
use queue::{
    GUEST_BACKLOG, GUEST_ID_BITS, GUEST_IDS, GUEST_QUEUE, GuestMessage, MAX_GUEST_TAG,
    guest_controller,
};
pub use queue::{GuestHandle, InputHandle};
use queue::{Message, guest_of};
pub(crate) use queue::{Queues, channel};
#[cfg(test)]
use sink::BUCKETS;
use sink::{CoopSink, Delays, Make, NativeSink, Reply, controller_event, event_kinds};
pub use sink::{Sink, Summary};

/// How often the injector's display lookup and pointer refresh run while input flows (the
/// GameStream control loop runs them every pass of its 8 ms poll).
const REFRESH: Duration = Duration::from_millis(8);
/// An injector call slower than this is counted, and logged with the kinds of event in it.
const SLOW_APPLY: Duration = Duration::from_millis(2);
/// How many slow calls a session logs; the summary's `slow_calls` counts them all.
const SLOW_LOGGED: u32 = 16;
/// How often the injector is polled for rumble while a controller is plugged in, as the
/// GameStream control loop does.
const FEEDBACK_POLL: Duration = Duration::from_millis(8);
/// How often `client_cursor` is polled for shape/position updates while WebRTC local cursor is on.
const CURSOR_POLL: Duration = Duration::from_millis(8);
/// Distinct `ClientCursor` owner id for the WebRTC browser session.
const WEBRTC_CURSOR_OWNER: usize = 0x5745_4252;
/// Largest cursor edge requested by WebRTC browsers. The protocol allows 127; the browser
/// decoder still keeps the older 96 cap, so the host requests that.
const WEBRTC_CURSOR_MAX_EDGE: u16 = 96;
/// Matches `rubylight_protocol::cursor_shape::CACHE_ENTRIES` and browser `CURSOR_CACHE_ENTRIES`.
const CURSOR_CACHE_ENTRIES: usize = 32;
/// How often a worker that holds something looks at whether the session is stopping, in case the
/// transport takes a moment to report it closed.
const STOP_POLL: Duration = Duration::from_millis(100);
/// A failed injector is made again no sooner than this.
const RETRY: Duration = Duration::from_millis(500);
/// Silence on one channel after which what it holds may be let go: the browser pages send
/// gamepad state every 250 ms (`KEEPALIVE_MS` in `gamepad.ts`) and input on every event, so
/// a second without a channel's own messages means that channel stalled. It is necessary but
/// not sufficient on its own (see [`OVERALL_STALE_AFTER`]): a stationary mouse hold or aim
/// generates no `input` events while the gamepad keepalives on the other channel prove the
/// page alive.
const STALE_AFTER: Duration = Duration::from_millis(1000);
/// Silence on every channel of one page after which what it holds is let go: the watchdog
/// releases held keys and neutralizes pads only when the page's newest message on either
/// channel is this old, so a page with live gamepad keepalives (250 ms) never has a
/// stationary mouse hold released under it, while a page wedged on every channel still has
/// its holds released (freeze protection) through the same paths a channel close uses; the
/// next real message resumes control.
const OVERALL_STALE_AFTER: Duration = Duration::from_millis(2000);

/// Wraps a `rubylight_protocol::cursor_shape` payload with its 2-byte little-endian message type
/// (`0x5541` shape or `0x5542` position) for binary transmission on the WebRTC `control` channel.
pub(crate) fn frame_cursor_message(kind: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + payload.len());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Bounded LRU of framed `0x5541` `IMAGE` packets, least recently used first.
#[derive(Default)]
struct CursorImageCache {
    entries: VecDeque<(u32, Vec<u8>)>,
}

impl CursorImageCache {
    fn insert(&mut self, id: u32, frame: Vec<u8>) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == id) {
            self.entries.remove(pos);
        }
        self.entries.push_back((id, frame));
        if self.entries.len() > CURSOR_CACHE_ENTRIES {
            self.entries.pop_front();
        }
    }

    /// Looks up `id` and marks it most recently used.
    fn touch(&mut self, id: u32) -> Option<&[u8]> {
        let pos = self.entries.iter().position(|(k, _)| *k == id)?;
        let entry = self.entries.remove(pos)?;
        self.entries.push_back(entry);
        self.entries.back().map(|(_, frame)| frame.as_slice())
    }

    fn get(&self, id: u32) -> Option<&[u8]> {
        self.entries
            .iter()
            .find(|(k, _)| *k == id)
            .map(|(_, frame)| frame.as_slice())
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Bounded LRU of cursor shape ids a guest has received, least recently used first.
#[derive(Default)]
struct CursorIdLru {
    ids: VecDeque<u32>,
}

impl CursorIdLru {
    /// Marks `id` as most recently used and returns `true` if it was already cached.
    fn touch(&mut self, id: u32) -> bool {
        if let Some(pos) = self.ids.iter().position(|&k| k == id) {
            self.ids.remove(pos);
            self.ids.push_back(id);
            true
        } else {
            false
        }
    }

    fn insert(&mut self, id: u32) {
        if let Some(pos) = self.ids.iter().position(|&k| k == id) {
            self.ids.remove(pos);
        }
        self.ids.push_back(id);
        if self.ids.len() > CURSOR_CACHE_ENTRIES {
            self.ids.pop_front();
        }
    }

    fn clear(&mut self) {
        self.ids.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.ids.len()
    }
}

/// A guest's `control` channel watching binary cursor frames while the owner hides the OS cursor.
struct CursorWatcher {
    send: Reply,
    seen_ids: CursorIdLru,
}

/// The state of one session's input, driven by [`run`] and by the tests with a clock of their own.
struct Core {
    session: Arc<Session>,
    pads: Gamepads,
    channel: InputChannel,
    sink: Option<Box<dyn Sink>>,
    make: Make,
    control: Option<Reply>,
    /// Binary `control` channel sender for host cursor shapes (`0x5541`) and positions (`0x5542`).
    control_binary: Option<Reply>,
    /// Guests receiving binary cursor frames so view-only/co-op guests still see the pointer.
    cursor_watchers: BTreeMap<u64, CursorWatcher>,
    /// Cached `0x5541` `IMAGE` frames by id so newly joining guests never miss a `SHOW` reference.
    cursor_images: CursorImageCache,
    /// Most recent `0x5541` frame (full image/hide/default) and `0x5542` position frame.
    last_cursor_shape: Option<Vec<u8>>,
    last_cursor_pos: Option<Vec<u8>>,
    /// Permissions the device lacked and was warned about.
    denied: u32,
    retry_at: Option<Instant>,
    refresh_at: Instant,
    feedback_at: Instant,
    summary: Summary,
    delays: Delays,
    waits: Delays,
    refreshes: Delays,
    applies: Delays,
    /// When the worker took the frame being handled off its queue.
    dequeued: Option<Instant>,
    slow_logged: u32,
    /// When the frame being handled reached the transport, for the delay it waited in the queue.
    received: Option<Instant>,
    warned_invalid: bool,
    was_suspended: bool,
    /// When the owner's gamepad and input channels last carried a message, for the staleness
    /// watchdog ([`STALE_AFTER`]).
    last_owner_gamepad: Option<Instant>,
    last_owner_input: Option<Instant>,
    /// The stream's guests by id, whose pads share `pads`.
    guests: BTreeMap<u64, Guest>,
}

impl Core {
    fn new(session: Arc<Session>, make: Make, now: Instant) -> Self {
        let mode = session.stream_mode();
        let mut core = Self {
            channel: InputChannel::new(mode.width, mode.height),
            session,
            pads: Gamepads::new(),
            sink: None,
            make,
            control: None,
            control_binary: None,
            cursor_watchers: BTreeMap::new(),
            cursor_images: CursorImageCache::default(),
            last_cursor_shape: None,
            last_cursor_pos: None,
            denied: 0,
            retry_at: None,
            refresh_at: now,
            feedback_at: now,
            summary: Summary::default(),
            delays: Delays::default(),
            waits: Delays::default(),
            refreshes: Delays::default(),
            applies: Delays::default(),
            dequeued: None,
            slow_logged: 0,
            received: None,
            warned_invalid: false,
            was_suspended: false,
            last_owner_gamepad: None,
            last_owner_input: None,
            guests: BTreeMap::new(),
        };
        // Made before input comes, as the GameStream control loop does: making it with the
        // first input held that input up.
        core.ensure_sink(now);
        core
    }

    fn summary(&self) -> Summary {
        Summary {
            unknown_codes: self.channel.unknown_codes(),
            queued: self.delays.count,
            queue_p50_us: self.delays.median_us(),
            queue_max_us: self.delays.max_us,
            queue_p99_us: self.delays.p99_us(),
            wait_p50_us: self.waits.median_us(),
            wait_max_us: self.waits.max_us,
            wait_p99_us: self.waits.p99_us(),
            refresh_max_us: self.refreshes.max_us,
            refresh_p99_us: self.refreshes.p99_us(),
            apply_max_us: self.applies.max_us,
            apply_p99_us: self.applies.p99_us(),
            ..self.summary
        }
    }

    fn ensure_sink(&mut self, now: Instant) -> bool {
        if self.sink.is_some() {
            return true;
        }
        if self.retry_at.is_some_and(|at| now < at) {
            return false;
        }
        match (self.make)(&self.session) {
            Ok(sink) => {
                self.retry_at = None;
                self.sink = Some(sink);
                true
            }
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "WebRTC input: the injector could not be made");
                self.retry_at = Some(now + RETRY);
                false
            }
        }
    }

    /// One `gamepad` channel message received at `now`. A device without the controller
    /// permission gets no slot, no mouse mode and no timers: the state machine never sees it.
    fn gamepad(&mut self, text: &str, now: Instant) {
        self.summary.gamepad_messages += 1;
        if !self.allowed(&controller_event()) {
            self.summary.dropped += 1;
            return;
        }
        self.received = Some(now);
        match gamepad::parse(text) {
            Ok(message) => {
                let state_controller = match &message {
                    GamepadMessage::State(state) => Some(state.controller_id),
                    _ => None,
                };
                let record_activity = state_controller.is_some();
                let outcome = match message {
                    GamepadMessage::Connected(connected) => self.pads.connect(&connected),
                    GamepadMessage::Disconnected { controller_id } => {
                        self.pads.disconnect(controller_id)
                    }
                    GamepadMessage::State(state) => self.pads.state(&state, now),
                };
                self.last_owner_gamepad = Some(now);
                if !outcome.accepted && outcome.actions.is_empty() {
                    self.summary.gamepad_ignored += 1;
                }
                self.actions(outcome.actions, now, record_activity);
                if outcome.accepted
                    && let Some(cid) = state_controller
                    && self.pads.mouse_moving(cid)
                    && self
                        .session
                        .launch
                        .client
                        .allows(required_permission(&Input::Relative { x: 0, y: 0 }))
                {
                    self.session
                        .note_input(&Input::Relative { x: 0, y: 0 }, now);
                }
            }
            Err(error) => self.invalid("gamepad", &error),
        }
        self.received = None;
    }

    /// One `input` channel message received at `now`.
    fn input(&mut self, text: &str, now: Instant) {
        self.summary.input_messages += 1;
        self.received = Some(now);
        match butterpollo_session::webrtc::input::parse(text) {
            Ok(message) => {
                self.last_owner_input = Some(now);
                let events = self.channel.translate(message);
                self.dispatch(events, now, true);
            }
            Err(error) => self.invalid("input", &error),
        }
        self.received = None;
    }

    /// Whether the device may send `event`; says once per kind in the stream's warnings when not.
    fn allowed(&mut self, event: &Input) -> bool {
        let client = &self.session.launch.client;
        let permission = required_permission(event);
        if client.allows(permission) {
            return true;
        }
        if self.denied & permission == 0 {
            self.denied |= permission;
            let (code, message) =
                butterpollo_input_policy::input::denied_warning(event, &client.name);
            self.session.launch.warnings.set(&code, message);
        }
        false
    }

    fn invalid(&mut self, channel: &str, error: &dyn std::fmt::Display) {
        self.summary.invalid += 1;
        // The first is loud; a client that keeps sending them would flood the log.
        if !std::mem::replace(&mut self.warned_invalid, true) {
            tracing::warn!(channel, %error, "WebRTC input: invalid message dropped");
        } else {
            tracing::debug!(channel, %error, "WebRTC input: invalid message dropped");
        }
    }

    /// What the gamepad state machine decided: events for the injector and messages for the client.
    fn actions(&mut self, actions: Vec<Action>, now: Instant, record_activity: bool) {
        let mut events = Vec::new();
        for action in actions {
            match action {
                Action::Input(input) => events.push(input),
                Action::Control(control) => self.send(&control),
            }
        }
        self.dispatch(events, now, record_activity);
    }

    fn send(&mut self, control: &Control) {
        let (Control::MouseMode { controller_id, .. } | Control::Rumble { controller_id, .. }) =
            control;
        if let Some((tag, own)) = guest_of(*controller_id) {
            // A guest's pad answers on the guest's channel, under the id its browser knows; a
            // guest that left gets nothing, and nothing goes to the owner instead.
            let Some(send) = self
                .guests
                .values_mut()
                .find(|g| g.tag == tag)
                .and_then(|g| g.control.as_mut())
            else {
                return;
            };
            let mut control = control.clone();
            let (Control::MouseMode { controller_id, .. } | Control::Rumble { controller_id, .. }) =
                &mut control;
            *controller_id = own;
            if matches!(control, Control::Rumble { .. }) {
                self.summary.rumble_sent += 1;
            }
            send(control.to_json().into_bytes());
            return;
        }
        let Some(send) = &mut self.control else {
            tracing::debug!("WebRTC input: no control channel to answer on");
            return;
        };
        if matches!(control, Control::Rumble { .. }) {
            self.summary.rumble_sent += 1;
        }
        send(control.to_json().into_bytes());
    }

    /// Check each event against the device's permissions, as the GameStream control loop does,
    /// remember what it holds, and hand the rest to the injector.
    fn dispatch(&mut self, events: Vec<Input>, now: Instant, record_activity: bool) {
        let mut allowed = Vec::with_capacity(events.len());
        for event in events {
            if !self.allowed(&event) {
                self.summary.dropped += 1;
                continue;
            }
            if record_activity {
                self.session.note_input(&event, now);
            } else if let Input::Controller { id, .. } = &event {
                // Host-synthesized disconnect/release/watchdog neutralizes the slot without
                // advancing `last_input_ms_ago`, so a newly connected idle pad reusing this slot
                // will not falsely report controller activity.
                self.session.clear_controller_active(*id);
            }
            self.channel.observe(&event);
            allowed.push(event);
        }
        self.inject(allowed, now);
    }

    fn inject(&mut self, events: Vec<Input>, now: Instant) {
        if events.is_empty() {
            return;
        }
        if !self.ensure_sink(now) {
            self.summary.dropped += events.len() as u64;
            return;
        }
        let session = &self.session;
        let sink = self.sink.as_mut().expect("the injector was just made");
        // The stream's display can be created or renamed after input began.
        let mode = session.stream_mode();
        sink.geometry(&session.output.read().unwrap(), mode.width, mode.height);
        let mut refreshed = Duration::ZERO;
        if now >= self.refresh_at {
            self.refresh_at = now + REFRESH;
            let started = Instant::now();
            if let Err(error) = sink.refresh() {
                tracing::warn!(error = %format!("{error:#}"), "pointer refresh failed");
                session.launch.warnings.event("input_pointer", "Pointer refresh failed; pointer updates may be missing. Unlock the desktop or reconnect.", EVENT_PERIOD);
            }
            refreshed = started.elapsed();
        }
        self.summary.injected += events.len() as u64;
        let started = Instant::now();
        for error in sink.apply(&events) {
            tracing::warn!(error = %format!("{error:#}"), "input injection failed");
            session.launch.warnings.event("input_injection", "Input injection failed; keyboard, mouse or controller actions may be missing. Unlock the desktop and check Windows input permissions.", EVENT_PERIOD);
        }
        let done = Instant::now();
        if done.saturating_duration_since(started) >= SLOW_APPLY {
            self.summary.slow_calls += 1;
            if self.slow_logged < SLOW_LOGGED {
                self.slow_logged += 1;
                tracing::info!(
                    took_us = done.saturating_duration_since(started).as_micros() as u64,
                    kinds = ?event_kinds(&events),
                    "WebRTC input: a slow injection"
                );
            }
        }
        if let Some(received) = self.received {
            self.delays
                .record(started.saturating_duration_since(received));
            self.refreshes.record(refreshed);
            self.applies.record(done.saturating_duration_since(started));
            if let Some(dequeued) = self.dequeued {
                self.waits
                    .record(dequeued.saturating_duration_since(received));
            }
        }
    }

    /// Time-driven work that is due: the pointer tick of mouse mode, the injector's key repeat
    /// and delayed release, and rumble. False when the session is stopping.
    fn poll(&mut self, now: Instant) -> bool {
        if self.session.stopping() {
            return false;
        }
        // Synthetic 50 ms mouse-mode ticks replay cached stick state without new client messages,
        // so they must not refresh `last_input_ms_ago`.
        let actions = self.pads.tick(now);
        self.actions(actions, now, false);
        self.stale_watchdog(now);
        if let Some(sink) = &mut self.sink {
            for error in sink.follow_controllers(&self.session, now) {
                tracing::warn!(error = %format!("{error:#}"), "input injection failed");
                self.session.launch.warnings.event("input_injection", "Input injection failed; keyboard, mouse or controller actions may be missing. Unlock the desktop and check Windows input permissions.", EVENT_PERIOD);
            }
        }
        let suspended = self.sink.as_ref().is_some_and(|sink| sink.game_suspended());
        if suspended && !self.was_suspended {
            let pad_actions = self.pads.release_all();
            self.actions(pad_actions, now, false);
            self.release_held(now);
            let guests: Vec<u64> = self.guests.keys().copied().collect();
            for id in guests {
                self.guest_release(id, now);
            }
            if let Some(sink) = &mut self.sink {
                sink.release_all();
            }
            let active = self.pads.active_mask();
            let mut stops = Vec::new();
            for slot in 0..16u16 {
                if active & (1 << slot) != 0 {
                    stops.extend(self.pads.rumble(slot, 0, 0));
                    stops.extend(self.pads.trigger_rumble(slot, 0, 0));
                }
            }
            for stop in stops {
                self.send(&stop);
            }
        }
        self.was_suspended = suspended;
        if let Some(sink) = &mut self.sink {
            if suspended {
                if let Err(error) = sink.flush_suspended() {
                    tracing::warn!(error = %format!("{error:#}"), "input release or repeat failed");
                    self.session.launch.warnings.event("input_repeat", "Input release failed; held controls may not update. Unlock the desktop or reconnect.", EVENT_PERIOD);
                }
            } else if sink.next_due().is_some_and(|due| now >= due)
                && let Err(error) = sink.due()
            {
                tracing::warn!(error = %format!("{error:#}"), "input release or repeat failed");
                self.session.launch.warnings.event("input_repeat", "Input release or repeat failed; held controls may not update. Unlock the desktop or reconnect.", EVENT_PERIOD);
            }
        }
        if self.pads.active_mask() != 0 && now >= self.feedback_at {
            self.feedback_at = now + FEEDBACK_POLL;
            if suspended {
                if let Some(sink) = &mut self.sink {
                    let _ = sink.feedback();
                }
            } else {
                self.feedback();
            }
        }
        self.poll_cursor(now);
        true
    }

    fn cursor_request(&mut self, enabled: bool, want_position: bool, offered: bool) {
        let req = CursorShapeRequest {
            enabled,
            max_edge: WEBRTC_CURSOR_MAX_EDGE,
            want_position,
            // The browser client switches no mouse mode; it draws positions only.
            want_state: false,
        };
        if let Some(active) =
            self.session
                .client_cursor
                .on_request(&req.encode_bytes(), offered, WEBRTC_CURSOR_OWNER)
        {
            tracing::info!(
                client = %self.session.launch.client.name,
                enabled = active,
                want_position,
                "WebRTC client-drawn cursor"
            );
            self.session.wake_recovery();
            if !active {
                self.cursor_images.clear();
                self.last_cursor_shape = None;
                self.last_cursor_pos = None;
                let reset = CursorShape::Default
                    .encode()
                    .map(|payload| frame_cursor_message(CURSOR_SHAPE_MESSAGE_TYPE, &payload));
                for watcher in self.cursor_watchers.values_mut() {
                    watcher.seen_ids.clear();
                    if let Some(frame) = &reset {
                        let _ = (watcher.send)(frame.clone());
                    }
                }
            }
        }
    }

    fn cursor_watch(&mut self, id: u64, sender: crate::media::ControlSender) {
        self.cursor_watch_with(id, Box::new(move |data| sender.send(data, true)));
    }

    fn cursor_watch_with(&mut self, id: u64, mut send: Reply) {
        let mut seen_ids = CursorIdLru::default();
        if self.session.client_cursor.active() {
            if let Some(frame) = &self.last_cursor_shape {
                let sent = send(frame.clone());
                if sent && frame.len() >= 10 && frame[3] == 3 {
                    let shape_id = u32::from_le_bytes([frame[6], frame[7], frame[8], frame[9]]);
                    if shape_id != 0 {
                        seen_ids.insert(shape_id);
                    }
                }
            }
            if let Some(pos) = &self.last_cursor_pos {
                let _ = send(pos.clone());
            }
        }
        self.cursor_watchers
            .insert(id, CursorWatcher { send, seen_ids });
    }

    fn cursor_unwatch(&mut self, id: u64) {
        self.cursor_watchers.remove(&id);
    }

    /// Emits queued host cursor shapes (`0x5541`) and positions (`0x5542`) as binary frames on
    /// the owner's `control` DataChannel and fans them out to connected guest watchers.
    fn poll_cursor(&mut self, now: Instant) {
        if !self.session.client_cursor.active() {
            return;
        }
        if self.session.client_cursor.queued()
            && let Some(payload) =
                self.session
                    .client_cursor
                    .take(WEBRTC_CURSOR_OWNER, now, |output| {
                        Some(butterpollo_stream::display_scale(output))
                    })
        {
            let frame = frame_cursor_message(CURSOR_SHAPE_MESSAGE_TYPE, &payload);
            let kind = payload.get(1).copied().unwrap_or(0);
            let shape_id = if payload.len() >= 8 {
                u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]])
            } else {
                0
            };
            if kind == 3 && shape_id != 0 {
                self.cursor_images.insert(shape_id, frame.clone());
                self.last_cursor_shape = Some(frame.clone());
            } else if kind == 2 && shape_id != 0 {
                if let Some(img) = self.cursor_images.touch(shape_id) {
                    self.last_cursor_shape = Some(img.to_vec());
                }
            } else {
                self.last_cursor_shape = Some(frame.clone());
            }
            if let Some(send) = &mut self.control_binary {
                send(frame.clone());
            }
            for watcher in self.cursor_watchers.values_mut() {
                if kind == 2 && shape_id != 0 {
                    if watcher.seen_ids.touch(shape_id) {
                        let _ = (watcher.send)(frame.clone());
                    } else if let Some(img) = self.cursor_images.get(shape_id) {
                        if (watcher.send)(img.to_vec()) {
                            watcher.seen_ids.insert(shape_id);
                        }
                    } else {
                        let _ = (watcher.send)(frame.clone());
                    }
                } else if kind == 3 && shape_id != 0 {
                    if (watcher.send)(frame.clone()) {
                        watcher.seen_ids.insert(shape_id);
                    }
                } else {
                    let _ = (watcher.send)(frame.clone());
                }
            }
        }
        if self.session.client_cursor.pos_queued()
            && let Some(pos) = self
                .session
                .client_cursor
                .take_position(WEBRTC_CURSOR_OWNER)
        {
            let frame = frame_cursor_message(CURSOR_POSITION_MESSAGE_TYPE, &pos);
            self.last_cursor_pos = Some(frame.clone());
            if let Some(send) = &mut self.control_binary {
                send(frame.clone());
            }
            for watcher in self.cursor_watchers.values_mut() {
                let _ = (watcher.send)(frame.clone());
            }
        }
    }

    /// Rumble the controllers' drivers posted, as `rumble` messages.
    fn feedback(&mut self) {
        let Some(sink) = &mut self.sink else {
            return;
        };
        let mut controls = Vec::new();
        for (slot, kind, data) in sink.feedback() {
            for (kind, payload) in feedback_packets(slot, kind, &data) {
                if !sink.feedback_allowed(kind) {
                    continue;
                }
                let word = |at: usize| u16::from_le_bytes([payload[at], payload[at + 1]]);
                // The payloads are the GameStream ones: marker, slot, low, high; and slot, left,
                // right.
                let control = match (kind, payload.len()) {
                    (RUMBLE_DATA, 10) => self.pads.rumble(slot, word(6), word(8)),
                    (RUMBLE_TRIGGER_DATA, 6) => self.pads.trigger_rumble(slot, word(2), word(4)),
                    _ => None,
                };
                controls.extend(control);
            }
        }
        for control in controls {
            self.send(&control);
        }
    }

    fn owner_has_pads(&self) -> bool {
        self.pads.active_mask() != 0
            && self
                .pads
                .controller_ids()
                .into_iter()
                .any(|c| guest_of(c).is_none())
    }

    fn guest_has_pads(&self, tag: u16) -> bool {
        self.pads.active_mask() != 0
            && self
                .pads
                .controller_ids()
                .into_iter()
                .any(|c| guest_of(c).is_some_and(|(t, _)| t == tag))
    }

    /// Earliest instant at which the staleness watchdog can fire for one actor's channel, or
    /// `None` when that channel currently holds nothing or has no timestamp to expire.
    fn watchdog_due(
        has_state: bool,
        channel_at: Option<Instant>,
        other_at: Option<Instant>,
    ) -> Option<Instant> {
        if !has_state {
            return None;
        }
        let at = channel_at?;
        let latest = other_at.map_or(at, |other| at.max(other));
        Some((at + STALE_AFTER).max(latest + OVERALL_STALE_AFTER))
    }

    /// Earliest instant at which [`Self::stale_watchdog`] can fire for the owner or any guest.
    fn stale_due(&self) -> Option<Instant> {
        let owner_input = Self::watchdog_due(
            !self.channel.held().is_empty(),
            self.last_owner_input,
            self.last_owner_gamepad,
        );
        let owner_gamepad = Self::watchdog_due(
            self.owner_has_pads(),
            self.last_owner_gamepad,
            self.last_owner_input,
        );
        [owner_input, owner_gamepad]
            .into_iter()
            .chain(self.guests.values().flat_map(|g| {
                [
                    Self::watchdog_due(
                        !g.channel.held().is_empty(),
                        g.last_input_at,
                        g.last_gamepad_at,
                    ),
                    Self::watchdog_due(
                        self.guest_has_pads(g.tag),
                        g.last_gamepad_at,
                        g.last_input_at,
                    ),
                ]
            }))
            .flatten()
            .min()
    }

    /// How long the worker may sleep: None to wait for the next message.
    fn wait(&self, now: Instant) -> Option<Duration> {
        // An injector, a plugged pad or a held key is something to give up when the session
        // stops, even if the transport is slow to say so.
        let busy = self.sink.is_some()
            || self.pads.active_mask() != 0
            || !self.channel.held().is_empty()
            || self.guests.values().any(|g| !g.channel.held().is_empty());
        let cursor_due = if self.session.client_cursor.active() {
            if self.session.client_cursor.pos_queued() {
                Some(now)
            } else if self.session.client_cursor.queued() {
                Some(
                    self.session
                        .client_cursor
                        .next_due()
                        .unwrap_or(now)
                        .min(now + CURSOR_POLL),
                )
            } else {
                Some(now + CURSOR_POLL)
            }
        } else {
            None
        };
        // The staleness watchdog's deadlines: armed only for channels that currently hold state
        // (held keys/buttons or active pads owned by that actor), at the exact instant both the
        // channel window ([`STALE_AFTER`]) and the page's overall window ([`OVERALL_STALE_AFTER`])
        // expire so `wait` never wakes before `stale_watchdog` can fire and clear the timestamp.
        let deadlines = [
            self.pads.next_tick(),
            self.sink.as_ref().and_then(|sink| sink.next_due()),
            (self.pads.active_mask() != 0).then_some(self.feedback_at),
            cursor_due,
            busy.then_some(now + STOP_POLL),
            self.stale_due(),
        ];
        deadlines
            .into_iter()
            .flatten()
            .min()
            .map(|at| at.saturating_duration_since(now))
    }

    /// Let go of what a silent page still holds ([`STALE_AFTER`] on its own channel and
    /// [`OVERALL_STALE_AFTER`] on every channel): held keys and buttons are released as on an
    /// `input` channel close, and pads are neutralized (not unplugged, so the next state
    /// message resumes them) through the gamepad machine's own release. A stationary mouse
    /// hold generates no `input` events, so one channel's silence alone never releases while
    /// the page's gamepad keepalives (250 ms) prove it alive; a page wedged on every channel
    /// still has its holds released, slightly later. The shared pad release momentarily
    /// neutralizes the other side's pads too; their next keepalive (250 ms) restores them,
    /// while a key left held forever is the worse failure.
    fn stale_watchdog(&mut self, now: Instant) {
        fn stale(at: Option<Instant>, now: Instant) -> bool {
            at.is_some_and(|at| now.saturating_duration_since(at) >= STALE_AFTER)
        }
        fn overall_stale(a: Option<Instant>, b: Option<Instant>, now: Instant) -> bool {
            a.max(b)
                .is_some_and(|at| now.saturating_duration_since(at) >= OVERALL_STALE_AFTER)
        }
        if !self.channel.held().is_empty()
            && stale(self.last_owner_input, now)
            && overall_stale(self.last_owner_input, self.last_owner_gamepad, now)
        {
            tracing::warn!(
                "WebRTC input: no input or gamepad message for over two seconds; releasing held keys and buttons"
            );
            self.last_owner_input = None;
            self.release_held(now);
        }
        let mut neutralize_pads = false;
        if self.owner_has_pads()
            && stale(self.last_owner_gamepad, now)
            && overall_stale(self.last_owner_gamepad, self.last_owner_input, now)
        {
            tracing::warn!(
                "WebRTC input: no gamepad or input message for over two seconds; neutralizing held pads"
            );
            self.last_owner_gamepad = None;
            neutralize_pads = true;
        }
        let guest_ids: Vec<u64> = self.guests.keys().copied().collect();
        for id in guest_ids {
            let (tag, input_stale, gamepad_stale) = match self.guests.get(&id) {
                Some(guest) => (
                    guest.tag,
                    !guest.channel.held().is_empty()
                        && stale(guest.last_input_at, now)
                        && overall_stale(guest.last_input_at, guest.last_gamepad_at, now),
                    stale(guest.last_gamepad_at, now)
                        && overall_stale(guest.last_gamepad_at, guest.last_input_at, now),
                ),
                None => continue,
            };
            if input_stale {
                tracing::warn!(
                    guest = id,
                    "WebRTC input: a guest sent no input or gamepad message for over two seconds; releasing what it holds"
                );
                if let Some(guest) = self.guests.get_mut(&id) {
                    guest.last_input_at = None;
                }
                self.guest_release(id, now);
            }
            let has_pads = self.guest_has_pads(tag);
            if gamepad_stale && has_pads {
                tracing::warn!(
                    guest = id,
                    "WebRTC input: a guest sent no gamepad or input message for over two seconds; neutralizing its pads"
                );
                if let Some(guest) = self.guests.get_mut(&id) {
                    guest.last_gamepad_at = None;
                }
                neutralize_pads = true;
            }
        }
        if neutralize_pads {
            let actions = self.pads.release_all();
            self.actions(actions, now, false);
        }
    }

    /// The `input` channel closed: let go of every key and button the client holds.
    fn release_held(&mut self, now: Instant) {
        let events = self.channel.release_all();
        if !events.is_empty() {
            tracing::info!(
                count = events.len(),
                "WebRTC input: releasing what the client held"
            );
            self.inject(events, now);
        }
    }

    /// The `gamepad` channel closed: unplug every controller, which also releases its mouse mode.
    /// The guests' stay.
    fn unplug(&mut self, now: Instant) {
        let ids = self.pads.controller_ids();
        if !ids.iter().any(|&id| guest_of(id).is_some()) {
            let actions = self.pads.close();
            self.actions(actions, now, false);
            return;
        }
        self.disconnect(ids.into_iter().filter(|&id| guest_of(id).is_none()), now);
    }

    fn disconnect(&mut self, ids: impl IntoIterator<Item = u32>, now: Instant) {
        let mut actions = Vec::new();
        for id in ids {
            actions.extend(self.pads.disconnect(id).actions);
        }
        self.actions(actions, now, false);
    }

    /// Release everything and report. Safe to call twice.
    fn finish(&mut self, now: Instant) {
        if self.session.client_cursor.end(WEBRTC_CURSOR_OWNER) {
            self.session.wake_recovery();
        }
        let actions = self.pads.close();
        self.actions(actions, now, false);
        let guests: Vec<u64> = self.guests.keys().copied().collect();
        for id in guests {
            self.guest_release(id, now);
        }
        self.release_held(now);
        // Drops the injector, which unplugs the virtual pads.
        self.sink = None;
        let summary = self.summary();
        tracing::info!(
            client = %self.session.launch.client.name,
            gamepad_messages = summary.gamepad_messages,
            gamepad_ignored = summary.gamepad_ignored,
            input_messages = summary.input_messages,
            invalid = summary.invalid,
            unknown_codes = summary.unknown_codes,
            injected = summary.injected,
            dropped = summary.dropped,
            rumble_sent = summary.rumble_sent,
            queued = summary.queued,
            queue_p50_us = summary.queue_p50_us,
            queue_max_us = summary.queue_max_us,
            queue_p99_us = summary.queue_p99_us,
            wait_p50_us = summary.wait_p50_us,
            wait_max_us = summary.wait_max_us,
            wait_p99_us = summary.wait_p99_us,
            refresh_max_us = summary.refresh_max_us,
            refresh_p99_us = summary.refresh_p99_us,
            apply_max_us = summary.apply_max_us,
            apply_p99_us = summary.apply_p99_us,
            slow_calls = summary.slow_calls,
            "WebRTC input summary"
        );
    }
}

/// Start the input worker of a session. It idles until [`InputHandle::bind`] gives it the
/// session; anything the client sends before that waits in its queue.
pub fn spawn(h: Shared) -> Result<InputHandle> {
    let (handle, queues) = channel();
    let make: Make = Box::new(move |session| {
        if session.launch.nucleus.is_some() {
            return CoopSink::create(&h, session);
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fixture) = h.reconnect_fixture() {
            let recorder = Recorder::for_fixture(fixture);
            return recorder.make();
        }
        NativeSink::create(&h, session)
    });
    std::thread::Builder::new()
        .name("webrtc-input".into())
        .spawn(move || {
            // The control thread's priority: it injects every input. Test
            // workers must not boost their priority or register a Windows task.
            #[cfg(not(any(test, feature = "test-support")))]
            let _priority = butterpollo_win_graphics::capture::Priority::input();
            run(queues, make)
        })
        .context("starting the WebRTC input worker")?;
    Ok(handle)
}

/// The summary is for the tests; the spawned worker logs it and drops it.
fn run(queues: Queues, make: Make) -> Option<Summary> {
    let mut early = VecDeque::new();
    let mut control = None;
    let session = loop {
        match queues.rx.recv() {
            Ok(Message::Bind(session)) => break session,
            Ok(Message::Control(sender)) => control = Some(sender),
            Ok(Message::Closed) | Err(_) => return None,
            Ok(message) => early.push_back(message),
        }
    };
    let mut core = Core::new(session, make, Instant::now());
    if let Some(sender) = control {
        let binary_sender = sender.clone();
        core.control = Some(Box::new(move |data| sender.send(data, false)));
        core.control_binary = Some(Box::new(move |data| binary_sender.send(data, true)));
    }
    // A panic must not leave a key or a button down on the desktop: whatever happened, release
    // what the client held and unplug its pads, and say so loudly.
    let served = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        serve(&mut core, &queues, early)
    }));
    if let Err(panic) = served {
        let what = panic_text(panic.as_ref());
        tracing::error!(panic = %what, "WebRTC input worker panicked; releasing held keys, buttons and controllers");
        core.session.launch.warnings.set(
            "input_worker",
            format!("The input worker failed ({what}); keyboard, mouse and controller input stopped. Reconnect to restore it."),
        );
    }
    let finished =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| core.finish(Instant::now())));
    if finished.is_err() {
        tracing::error!("WebRTC input worker failed again while releasing; dropping the injector");
        core.sink = None;
    }
    Some(core.summary())
}

pub(crate) fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

/// The worker's loop, until the transport closes, every handle is gone or the session stops.
fn serve(core: &mut Core, queues: &Queues, mut early: VecDeque<Message>) {
    let rx = &queues.rx;
    loop {
        // The owner's messages first; a guest's is taken only while the owner's queue is empty.
        let mut guest = None;
        let message = if let Some(message) = early.pop_front() {
            Some(message)
        } else {
            match rx.try_recv() {
                Ok(message) => Some(message),
                Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {
                    guest = queues.guests.pop();
                    if guest.is_some() {
                        None
                    } else {
                        match core.wait(Instant::now()) {
                            None => match rx.recv() {
                                Ok(message) => Some(message),
                                Err(_) => break,
                            },
                            Some(timeout) => match rx.recv_timeout(timeout) {
                                Ok(message) => Some(message),
                                Err(mpsc::RecvTimeoutError::Timeout) => None,
                                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            },
                        }
                    }
                }
            }
        };
        let now = Instant::now();
        core.dequeued = Some(now);
        if let Some(guest) = guest {
            core.guest(guest, now);
        }
        match message {
            Some(Message::Gamepad(text, received)) => core.gamepad(&text, received),
            Some(Message::Input(text, received)) => core.input(&text, received),
            Some(Message::GamepadClosed) => core.unplug(now),
            Some(Message::InputClosed) => core.release_held(now),
            Some(Message::Control(sender)) => {
                let binary_sender = sender.clone();
                core.control = Some(Box::new(move |data| sender.send(data, false)));
                core.control_binary = Some(Box::new(move |data| binary_sender.send(data, true)));
            }
            Some(Message::CursorRequest {
                enabled,
                want_position,
                offered,
            }) => core.cursor_request(enabled, want_position, offered),
            Some(Message::CursorWatch(id, sender)) => core.cursor_watch(id, sender),
            Some(Message::CursorUnwatch(id)) => core.cursor_unwatch(id),
            Some(Message::Closed) => break,
            // Cleared before the queue is read: a guest's message queued after this wakes the
            // worker again.
            Some(Message::Guests) => queues.guests.woken.store(false, Ordering::Release),
            Some(Message::Bind(_)) | None => {}
        }
        if !core.poll(now) {
            break;
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
mod recording;
#[cfg(any(test, feature = "test-support"))]
pub use recording::Recorder;

#[cfg(test)]
mod tests;
