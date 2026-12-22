//! Automatic mouse mode's SDL side (docs/designs/30-automatic-mouse-mode.md §5.1). Once a pass it
//! applies the PC's cursor states with the window at hand and follows the PC's own moves of its
//! cursor with a warp; it switches between absolute and relative input
//! ([`Streaming::enter_relative`], [`Streaming::return_to_absolute`]), confines the local pointer
//! to the PC's clip and shows the OS cursor or the sprite as the state says. What needs no SDL is
//! `mouse_mode.rs`; the state machine is `nightjar_policy::cursor_mode`, shared with Android.
//!
//! The switch to relative input happens on the main loop, at the motion that makes it
//! (`input.rs`), never in `direct_motion`'s filter: that runs on SDL's raw input thread under its
//! filter lock, and `SDL_SetWindowRelativeMouseMode` starts and joins that thread.

use super::mouse_mode::{self, AutoMouse, Blocked, MouseLine, PointerMap, Queued, QueuedMotion};
use super::*;
use nightjar_policy::cursor_mode::{Decision, Mode, echo_tolerance};

impl Streaming {
    /// Automatic mouse mode for this stream, with its setting on and a PC that reports its
    /// cursor's state on a stream that carries it; None keeps Captured (and today's toggle).
    pub(super) fn automatic_mouse_for(
        settings: &Settings,
        facts: &Facts,
        plan: &LaunchPlan,
        host_id: u64,
    ) -> Option<AutoMouse> {
        let lock = mouse_mode::take_carried_lock(host_id, plan.app.id, plan.recovery.is_some());
        let offered = settings.mouse_mode == MouseMode::Automatic
            && plan.info.capabilities.has(Feature::AutomaticMouse)
            && facts.cursor_shapes
            && facts.cursor_position
            && facts.role != AppRole::RemoteMonitor
            && !plan.mic_only;
        offered.then(|| {
            let size = |v: i32| u32::try_from(v).unwrap_or(0);
            if let Some(lock) = lock {
                eprintln!("nightjar: automatic mouse: the reconnect keeps the {lock:?} lock");
            }
            AutoMouse::new((size(facts.width), size(facts.height)), lock)
        })
    }

    /// Whether automatic mode runs now: its request is on with the PC and the PC's first state
    /// came (the hotkeys lock its modes then; before, they keep their old meaning).
    pub(super) fn automatic_mouse_engaged(&self) -> bool {
        self.cursor.automatic
            && self
                .mouse_auto
                .as_ref()
                .is_some_and(|auto| auto.policy.decision().mode != Mode::Fallback)
    }

    /// Where the picture is in the window, for the pointer.
    pub(super) fn pointer_map(
        &self,
        window: *mut SDL_Window,
        renderer: *mut SDL_Renderer,
    ) -> PointerMap {
        // SAFETY: a live window and its renderer, on the main thread.
        let (density, area, size) = unsafe {
            let mut area = (0, 0);
            SDL_GetCurrentRenderOutputSize(renderer, &mut area.0, &mut area.1);
            let mut size = (0, 0);
            SDL_GetWindowSize(window, &mut size.0, &mut size.1);
            (SDL_GetWindowPixelDensity(window), area, size)
        };
        let picture = self.picture_size(area);
        #[cfg(target_os = "ios")]
        let rect = self
            .mobile
            .last_video_rect
            .map(|(rect, _)| rect)
            .unwrap_or_else(|| {
                // SAFETY: the live stream window, on the main thread.
                let safe = unsafe { self.mobile.safe_insets_for(window) };
                self.mobile
                    .video_rect(picture, area, density.clamp(1.0, 4.0), safe, &self.settings)
            });
        #[cfg(not(target_os = "ios"))]
        let rect = viewport(
            picture,
            area,
            self.settings.video_scaling,
            self.settings.align_video_top,
        );
        PointerMap {
            rect: (rect.x, rect.y, rect.w, rect.h),
            #[cfg(any(target_os = "ios", test))]
            flipped: cfg!(target_os = "ios") && self.settings.flip_screen,
            density: density.max(0.01),
            window: (size.0 as f32, size.1 as f32),
            picture: (
                u32::try_from(picture.0).unwrap_or(0),
                u32::try_from(picture.1).unwrap_or(0),
            ),
        }
    }

    /// The local pointer normalized like the PC's, in absolute input while it is over the picture.
    fn local_pointer(&self, window: *mut SDL_Window, map: &PointerMap) -> Option<(u16, u16)> {
        if !self.absolute || !self.focused {
            return None;
        }
        // SAFETY: SDL's mouse state, on the main thread.
        let (x, y, over) = unsafe {
            let (mut x, mut y) = (0.0, 0.0);
            SDL_GetMouseState(&mut x, &mut y);
            (x, y, SDL_GetMouseFocus() == window)
        };
        over.then(|| map.local(x, y)).flatten()
    }

    /// Once a pass, right after the notices: asks again when the picture's path changed what can
    /// run (video planes engaging), applies the PC's states in order, follows a move the PC made
    /// itself, and lets the recentring window run out.
    pub fn follow_mouse(&mut self, window: *mut SDL_Window) {
        if self.mouse_auto.is_none() {
            if self.settings.pointer_region_lock || self.confined_rect.is_some() {
                self.sync_confinement(window);
            }
            return;
        }
        if self.captured && self.focused && self.cursor_request_changed(window) {
            self.set_capture(window, true);
        }
        if !self.cursor.automatic {
            // States of a request that is off are stale.
            if let Some(auto) = self.mouse_auto.as_mut() {
                auto.pending.clear();
            }
            if self.settings.pointer_region_lock || self.confined_rect.is_some() {
                self.sync_confinement(window);
            }
            return;
        }
        // SAFETY: a live window.
        let renderer = unsafe { SDL_GetRenderer(window) };
        if renderer.is_null() {
            return;
        }
        let map = self.pointer_map(window, renderer);
        let mut local = self.local_pointer(window, &map);
        let over_picture = local.is_some();
        let now = recovery::now_ms();
        // A press the input filter sent during the present is held already, though its event
        // waits for this pass's events, after the states: a camera drag never ends in a jump.
        let held = mouse_mode::buttons_held(
            !self.mouse_down.is_empty(),
            self.direct_motion.any_sent_button_down(),
        );
        let Some(auto) = self.mouse_auto.as_mut() else {
            return;
        };
        auto.policy.set_buttons_held(now, held);
        if map.picture.0 > 0 && map.picture.1 > 0 && map.picture != auto.picture {
            auto.picture = map.picture;
            auto.policy.set_picture(map.picture);
        }
        let tolerance = echo_tolerance(map.picture, map.stream_pixels_per_unit());
        let follow_tolerance =
            nightjar_policy::cursor_mode::controller_follow_tolerance(map.picture);
        let controller_mouse = self.controller_mouse_active;
        let mut follow = None;
        let mut redraw = false;
        for state in std::mem::take(&mut auto.pending) {
            let target = if controller_mouse {
                auto.policy.on_controller_mouse_state(
                    now,
                    mouse_mode::host_state(&state),
                    local,
                    tolerance,
                    follow_tolerance,
                )
            } else {
                auto.policy
                    .on_state(now, mouse_mode::host_state(&state), local, tolerance)
            };
            if let Some(target) = target {
                // The pointer goes there: a later state of this pass is read against it.
                follow = Some(target);
                local = Some(target);
            }
            redraw |= self.cursor.apply_state(&state);
        }
        if auto
            .policy
            .decision()
            .next_update_ms
            .is_some_and(|due| due <= now)
        {
            auto.policy.update(now);
        }
        if redraw {
            self.needs_redraw = true;
        }
        // Followed only with the pointer over the picture, in a focused window.
        self.apply_mouse_decision(window, follow.filter(|_| over_picture));
    }

    /// Brings input, the pointer and what is drawn in line with automatic mode's decision, and
    /// moves the pointer to `follow` (normalized) when the PC moved its cursor itself.
    pub(super) fn apply_mouse_decision(
        &mut self,
        window: *mut SDL_Window,
        follow: Option<(u16, u16)>,
    ) {
        let now = recovery::now_ms();
        let Some((decision, awaiting)) = self.mouse_auto.as_ref().map(|auto| {
            (
                mouse_mode::effective(auto.policy.decision(), auto.policy.locked(), auto.resume),
                auto.policy.awaiting_relative(now),
            )
        }) else {
            return;
        };
        if !self.cursor.automatic || !self.captured || !self.focused {
            return;
        }
        let absolute = decision.mode == Mode::Absolute;
        if absolute != self.absolute {
            if absolute {
                self.return_to_absolute(window);
            } else {
                self.enter_relative(window, None);
            }
        } else if let Some(target) = follow.filter(|_| absolute && !awaiting) {
            self.follow_host(window, target);
        }
        self.sync_confinement(window);
        self.sync_automatic_cursor();
    }

    /// The PC moved its cursor itself (a game placed it, someone at the PC, the controller
    /// mouse): the local pointer goes there, and nothing is sent.
    fn follow_host(&mut self, window: *mut SDL_Window, target: (u16, u16)) {
        // SAFETY: a live window.
        let renderer = unsafe { SDL_GetRenderer(window) };
        if renderer.is_null() {
            return;
        }
        let (x, y) = self.pointer_map(window, renderer).window_point(target);
        // SAFETY: a live window, in absolute input, on the main thread.
        unsafe {
            // Motion queued from before the PC moved would send its cursor back.
            SDL_FlushEvent(SDL_EVENT_MOUSE_MOTION.0);
            // On Windows SDL moves the OS pointer and queues one motion event at the target.
            SDL_WarpMouseInWindow(window, x, y);
        }
        if let Some(auto) = self.mouse_auto.as_mut() {
            auto.warp_echo = Some((x, y));
        }
    }

    /// Relative input to absolute: the PC shows its cursor again. The pointer appears where the
    /// PC's cursor is (the newest state's position) and nothing is sent, since the PC's cursor is
    /// already there.
    fn return_to_absolute(&mut self, window: *mut SDL_Window) {
        // SAFETY: a live window.
        let renderer = unsafe { SDL_GetRenderer(window) };
        let target = self
            .mouse_auto
            .as_ref()
            .and_then(|auto| auto.policy.warp_target())
            .and_then(|norm| {
                (!renderer.is_null()).then(|| self.pointer_map(window, renderer).window_point(norm))
            });
        // No relative motion goes from here on: the raw input thread's would move the PC's cursor
        // away from where the pointer is about to appear.
        self.direct_motion
            .set_active(false, self.settings.mouse_speed);
        self.absolute = true;
        // Shown or hidden before relative mode ends, so it never flashes the wrong one.
        self.sync_automatic_cursor();
        // SAFETY: a live window on the main thread.
        unsafe {
            if let Some((x, y)) = target {
                // Still relative: this only moves SDL's own position, with no event.
                SDL_WarpMouseInWindow(window, x, y);
            }
            // SDL puts the OS pointer at its position, then flushes the motion queued meanwhile.
            if !SDL_SetWindowRelativeMouseMode(window, false) {
                eprintln!(
                    "nightjar: automatic mouse: could not leave relative mode: {}",
                    crate::sdl::error()
                );
            }
        }
        if let Some(auto) = self.mouse_auto.as_mut() {
            // Windows may still report that move once: it is the warp's, not the player's.
            auto.warp_echo = target;
            auto.after_clicks.clear();
        }
    }

    /// Absolute input to relative: the PC hides, locks or keeps re-centring its cursor and the
    /// mouse moved (`delta`, in window units, already summed with the motion SDL had queued), or
    /// the player locked Captured. The motion that switched goes out as relative motion.
    pub(super) fn enter_relative(&mut self, window: *mut SDL_Window, delta: Option<(f32, f32)>) {
        self.absolute = false;
        if let Some(auto) = self.mouse_auto.as_mut() {
            auto.warp_echo = None;
        }
        self.sync_confinement(window);
        self.sync_automatic_cursor();
        // SAFETY: a live window on the main thread.
        if !unsafe { SDL_SetWindowRelativeMouseMode(window, true) } {
            eprintln!(
                "nightjar: automatic mouse: could not enter relative mode: {}",
                crate::sdl::error()
            );
        }
        // That motion first, then the raw input thread's.
        if let Some((dx, dy)) = delta {
            self.direct_motion.send(dx, dy, self.settings.mouse_speed);
        }
        self.direct_motion
            .set_active(self.captured && self.focused, self.settings.mouse_speed);
    }

    /// The first motion after the PC hid, locked or kept re-centring its cursor: relative input
    /// starts before it goes, and it goes as relative motion (`delta`) with the motion SDL had
    /// queued ahead of any click; motion queued behind a click waits for it.
    pub(super) fn switch_on_motion(&mut self, window: *mut SDL_Window, delta: (f32, f32)) {
        // SAFETY: on the main thread, in the event loop.
        let queued = unsafe { take_queued_motion(self.facts.touch) };
        self.enter_relative(
            window,
            Some((delta.0 + queued.first.0, delta.1 + queued.first.1)),
        );
        if let Some(auto) = self.mouse_auto.as_mut() {
            auto.after_clicks = queued.after_clicks.into();
        }
    }

    /// After the main loop handled `event`: when it is a click or wheel turn, the motion that was
    /// queued behind it as relative input started goes now, in relative input only.
    pub(super) fn motion_after_click(&mut self, event: &SDL_Event) {
        // SAFETY: every event starts with the common header.
        let (kind, at) = unsafe { (SDL_EventType(event.r#type), event.common.timestamp) };
        if !matches!(
            kind,
            SDL_EVENT_MOUSE_BUTTON_DOWN | SDL_EVENT_MOUSE_BUTTON_UP | SDL_EVENT_MOUSE_WHEEL
        ) {
            return;
        }
        let Some((dx, dy)) = self
            .mouse_auto
            .as_mut()
            .and_then(|auto| auto.motion_after_click(at))
        else {
            return;
        };
        if !self.absolute && self.captured && self.focused {
            self.direct_motion.send(dx, dy, self.settings.mouse_speed);
        }
    }

    /// Confines the local pointer in absolute input when either automatic mouse mode's host
    /// policy requests a clip or explicit `pointer_region_lock` is enabled; releases confinement
    /// cleanly on unfocus, Control Center, input release, relative mode, or stream exit.
    pub(super) fn sync_confinement(&mut self, window: *mut SDL_Window) {
        let active_absolute = self.captured
            && self.focused
            && !self.menu_visible
            && !self.curtain_down()
            && !self.plan.mic_only
            && self.absolute;
        let auto_clip = (active_absolute && self.cursor.automatic)
            .then(|| {
                self.mouse_auto
                    .as_ref()
                    .and_then(|auto| auto.policy.confinement(recovery::now_ms()))
            })
            .flatten();
        let rect = if active_absolute && (auto_clip.is_some() || self.settings.pointer_region_lock)
        {
            // SAFETY: a live window.
            let renderer = unsafe { SDL_GetRenderer(window) };
            (!renderer.is_null())
                .then(|| {
                    self.pointer_map(window, renderer).effective_confinement(
                        active_absolute,
                        auto_clip,
                        self.settings.pointer_region_lock,
                    )
                })
                .flatten()
        } else {
            None
        };
        if let Some(auto) = self.mouse_auto.as_mut() {
            auto.confined = rect;
        }
        if rect == self.confined_rect {
            return;
        }
        self.confined_rect = rect;
        // SAFETY: a live window; SDL copies the rectangle.
        let set = unsafe {
            match rect {
                Some((x, y, w, h)) => SDL_SetWindowMouseRect(window, &SDL_Rect { x, y, w, h }),
                None => SDL_SetWindowMouseRect(window, std::ptr::null()),
            }
        };
        if !set {
            eprintln!(
                "nightjar: pointer confinement: could not confine the pointer: {}",
                crate::sdl::error()
            );
        }
    }

    /// The OS cursor shows the PC's shape in absolute input while the PC shows its cursor apart
    /// from the video, and the sprite draws in relative input; neither otherwise.
    pub(super) fn sync_automatic_cursor(&mut self) {
        let Some(auto) = self.mouse_auto.as_ref() else {
            return;
        };
        if !self.cursor.automatic {
            return;
        }
        let on = self.captured && self.focused;
        // Before the PC's first state, a locked desktop pointer shows the PC's shape (or SDL's
        // arrow) as Desktop pointer does: nothing says yet that the PC hides its cursor.
        let waiting = auto.policy.decision().mode == Mode::Fallback;
        let os = on && self.absolute && (auto.policy.draws_local_cursor() || waiting);
        let sprite = on && !self.absolute && auto.policy.draws_sprite();
        if self.cursor.show_automatic(os, sprite) {
            self.needs_redraw = true;
        }
    }

    /// Local mouse motion in absolute input (`which`: not touch or a pen): true when automatic
    /// mode switches to relative input before this motion is sent.
    pub(super) fn motion_switches_to_relative(&mut self, which: SDL_MouseID) -> bool {
        if !self.cursor.automatic
            || !self.captured
            || !self.focused
            || matches!(which, SDL_TOUCH_MOUSEID | SDL_PEN_MOUSEID)
        {
            return false;
        }
        self.mouse_auto
            .as_mut()
            .is_some_and(|auto| auto.policy.on_local_motion(recovery::now_ms()))
    }

    /// The next motion event in absolute input: true when it is a warp's own, never sent.
    pub(super) fn drop_warp_echo(&mut self, x: f32, y: f32) -> bool {
        self.mouse_auto
            .as_mut()
            .is_some_and(|auto| auto.take_warp_echo((x, y)))
    }

    /// After a button went to the PC: a return to absolute input waits until every button is up,
    /// so a camera drag never ends in a jump. Includes buttons the direct-input filter has already
    /// pressed during present even if dispatching an older queued release emptied `mouse_down`.
    pub(super) fn mouse_buttons_changed(&mut self, window: *mut SDL_Window) {
        if !self.cursor.automatic {
            return;
        }
        let held = mouse_mode::buttons_held(
            !self.mouse_down.is_empty(),
            self.direct_motion.any_sent_button_down(),
        );
        let Some(auto) = self.mouse_auto.as_mut() else {
            return;
        };
        let before = auto.policy.decision().mode;
        if auto.policy.set_buttons_held(recovery::now_ms(), held).mode != before {
            self.apply_mouse_decision(window, None);
        }
    }

    /// The mouse mode hotkey wherever automatic mode can run on this stream: the other mode,
    /// locked. While automatic mode runs, the other of its decision; before the PC's first state
    /// (or with input released), the other of the input now, which takes effect at once and
    /// holds when the state comes, so automatic mode engages locked and the lock hotkey unlocks
    /// it as usual. None where automatic mode cannot run (another setting, a PC that cannot
    /// report its cursor, Local cursor off, video planes): the hotkey toggles as it always has.
    pub(super) fn switch_mouse_lock(&mut self, window: *mut SDL_Window) -> Option<Mode> {
        let now = recovery::now_ms();
        if self.automatic_mouse_engaged() {
            let mode = self.mouse_auto.as_mut()?.policy.flip_and_lock(now)?;
            self.apply_mouse_decision(window, None);
            return Some(mode);
        }
        if mouse_mode::automatic_blocked(self.cursor_ask(window)).is_some() {
            return None;
        }
        let mode = if self.absolute {
            Mode::Relative
        } else {
            Mode::Absolute
        };
        self.mouse_auto.as_mut()?.policy.restore_lock(Some(mode));
        if self.cursor.automatic {
            // Captured, with no state yet: the input switches now.
            self.apply_mouse_decision(window, None);
        } else {
            // Released: the capture starts in that mode.
            self.absolute = mode == Mode::Absolute;
            self.set_capture(window, self.captured);
        }
        Some(mode)
    }

    /// The lock hotkey while automatic mode runs: the mode it is in, locked, or automatic again.
    pub(super) fn toggle_mouse_lock(&mut self, window: *mut SDL_Window) -> Option<Decision> {
        if !self.automatic_mouse_engaged() {
            return None;
        }
        let decision = self
            .mouse_auto
            .as_mut()?
            .policy
            .toggle_lock(recovery::now_ms())?;
        self.apply_mouse_decision(window, None);
        Some(decision)
    }

    /// The automatic request went off (capture released, focus lost, the picture's path): the
    /// locked mode, else the mode it had when the player released the mouse, else Captured,
    /// until it is on again and a state comes.
    pub(super) fn automatic_mouse_ended(&mut self) {
        let released = !self.captured;
        let Some(auto) = self.mouse_auto.as_mut() else {
            return;
        };
        let last = auto.policy.decision().mode;
        auto.policy.set_unavailable(recovery::now_ms());
        auto.pending.clear();
        auto.warp_echo = None;
        auto.resume = mouse_mode::resume_mode(released, last);
        self.absolute =
            mouse_mode::effective(auto.policy.decision(), auto.policy.locked(), auto.resume).mode
                == Mode::Absolute;
    }

    /// Taking the mouse back in desktop pointer (automatic mode's request on, before the PC's
    /// first state): the PC's cursor goes to where the pointer is, so the first click lands
    /// there and the pointer never jumps to where the PC's cursor was left.
    pub(super) fn pointer_to_pc(&mut self, window: *mut SDL_Window) {
        if !self.cursor.automatic || !self.captured || !self.focused || !self.absolute {
            return;
        }
        // SAFETY: a live window.
        let renderer = unsafe { SDL_GetRenderer(window) };
        if renderer.is_null() {
            return;
        }
        // SAFETY: SDL's mouse state, on the main thread.
        let (x, y, over) = unsafe {
            let (mut x, mut y) = (0.0, 0.0);
            SDL_GetMouseState(&mut x, &mut y);
            (x, y, SDL_GetMouseFocus() == window)
        };
        if over && self.pointer_map(window, renderer).local(x, y).is_some() {
            self.absolute_position(x, y, window, renderer);
        }
    }

    /// What the automatic request saw blocking it, for the overlay.
    pub(super) fn note_automatic_blocked(&mut self, why: Option<Blocked>) {
        if let Some(auto) = self.mouse_auto.as_mut() {
            auto.blocked = why;
        }
    }

    /// When the recentring window runs out, for the loop's wait.
    pub(super) fn mouse_update_in(&self) -> Option<Duration> {
        let due = self.mouse_auto.as_ref()?.policy.decision().next_update_ms?;
        Some(Duration::from_millis(
            due.saturating_sub(recovery::now_ms()),
        ))
    }

    /// The overlay's Mouse line, with the Automatic setting on.
    pub(super) fn mouse_overlay_line(&self) -> Option<&'static str> {
        if self.settings.mouse_mode != MouseMode::Automatic || !self.takes_input() {
            return None;
        }
        let line = match &self.mouse_auto {
            None => MouseLine::Plain {
                absolute: self.absolute,
                why: Blocked::Pc,
            },
            Some(auto) if self.cursor.automatic => MouseLine::Automatic(mouse_mode::effective(
                auto.policy.decision(),
                auto.policy.locked(),
                auto.resume,
            )),
            Some(AutoMouse {
                blocked: Some(why), ..
            }) => MouseLine::Plain {
                absolute: self.absolute,
                why: *why,
            },
            // Released: it starts again with the capture, in the locked mode if any, else the
            // mode it had.
            Some(auto) => MouseLine::Automatic(mouse_mode::effective(
                Decision::FALLBACK,
                auto.policy.locked(),
                auto.resume,
            )),
        };
        Some(mouse_mode::mouse_line(line))
    }
}

/// Classifies one queued SDL event for [`take_queued_motion`]. Returns the [`Queued`] item and
/// whether it is an `SDL_EVENT_MOUSE_MOTION` that must be removed from SDL's queue ahead of the
/// switch to relative mode. Focus-loss, minimize, hide and close events become [`Queued::Barrier`]
/// so motion generated after focus left the stream never leaks to the host.
pub(super) fn classify_queued_event(event: &SDL_Event, touch: bool) -> (Queued, bool) {
    // SAFETY: union members read by event type.
    unsafe {
        match SDL_EventType(event.r#type) {
            SDL_EVENT_MOUSE_MOTION => {
                let motion = event.motion;
                let kind = if touch && matches!(motion.which, SDL_TOUCH_MOUSEID | SDL_PEN_MOUSEID) {
                    Queued::Other
                } else {
                    Queued::Motion(motion.xrel, motion.yrel)
                };
                (kind, true)
            }
            SDL_EVENT_MOUSE_BUTTON_DOWN | SDL_EVENT_MOUSE_BUTTON_UP | SDL_EVENT_MOUSE_WHEEL => {
                (Queued::Click(event.common.timestamp), false)
            }
            kind if direct_motion::is_barrier(kind)
                || matches!(kind, SDL_EVENT_WINDOW_CLOSE_REQUESTED | SDL_EVENT_QUIT) =>
            {
                (Queued::Barrier, false)
            }
            _ => (Queued::Other, false),
        }
    }
}

/// Takes the motion events SDL has queued, which relative mode flushes as it starts, and adds up
/// their movement (touch and pens left out with `touch`), split at the clicks and wheel turns
/// queued between them and stopped at focus-loss/minimize/hide barriers: the motion ahead of the
/// first click goes with the switch, and the rest after the click it followed
/// ([`Streaming::motion_after_click`]), so no motion overtakes a click or crosses focus loss.
///
/// # Safety
/// On the main thread, which owns SDL's event queue.
unsafe fn take_queued_motion(touch: bool) -> QueuedMotion {
    let (first, last) = (SDL_EVENT_FIRST.0, SDL_EVENT_LAST.0);
    // SAFETY: the caller's; with no buffer SDL only counts the queued events.
    let count = unsafe { SDL_PeepEvents(std::ptr::null_mut(), 0, SDL_PEEKEVENT, first, last) };
    let mut queued = vec![SDL_Event::default(); usize::try_from(count).unwrap_or(0)];
    // SAFETY: the caller's; `queued` holds as many as asked for.
    let peeked = unsafe {
        SDL_PeepEvents(
            queued.as_mut_ptr(),
            queued.len() as std::ffi::c_int,
            SDL_PEEKEVENT,
            first,
            last,
        )
    };
    queued.truncate(usize::try_from(peeked).unwrap_or(0));
    let mut motions = 0;
    let split = mouse_mode::split_queued_motion(queued.iter().map(|event| {
        let (kind, is_motion) = classify_queued_event(event, touch);
        if is_motion {
            motions += 1;
        }
        kind
    }));
    // The motion counted above (up to any focus-loss barrier) leaves the queue now, the first
    // `motions` of their type: whatever arrived since stays behind them, for relative mode to
    // flush.
    let mut taken = vec![SDL_Event::default(); motions];
    // SAFETY: the caller's; `taken` holds as many as asked for.
    unsafe {
        SDL_PeepEvents(
            taken.as_mut_ptr(),
            taken.len() as std::ffi::c_int,
            SDL_GETEVENT,
            SDL_EVENT_MOUSE_MOTION.0,
            SDL_EVENT_MOUSE_MOTION.0,
        );
    }
    split
}
