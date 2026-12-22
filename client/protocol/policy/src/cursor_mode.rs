//! Automatic mouse mode: absolute input with the PC's cursor drawn locally while the PC shows its
//! cursor free, relative input while a game hides, locks or keeps re-centring it. It follows the
//! host as a local mouse would, with no delays: no hysteresis, dwell or debounce.
//!
//! Both clients use this module: the desktop directly, Android through JNI
//! (`android/src/policy_input/cursor_mode.rs`). The host's state comes from `0x5542` version 2
//! (`rubylight_protocol::cursor_shape::CursorState`, docs/designs/30-automatic-mouse-mode.md).
//!
//! [`Policy`] is a port of jtsorlinis's `cursormodepolicy.h` from Nonary/moonlight-qt#30 at
//! commit 2a88ba569 (GPL-3.0, see NOTICE), whose thresholds came from hardware testing;
//! [`Echoes`] and [`AutomaticMouse`] are Nightjar's own. Everything is pure: callers pass
//! `now_ms` from a monotonic clock.

use std::collections::VecDeque;

/// A clip smaller than this in both dimensions is a lock (FPS games), not a confinement (RTS
/// games keep a visible cursor inside their window).
pub const TIGHT_CLIP_FRACTION: f64 = 0.10;
pub const TIGHT_CLIP_MIN_PIXELS: i64 = 32;
/// A visible cursor the host keeps putting back on the same spot is being re-centred.
pub const RECENTRE_WINDOW_MS: u64 = 300;
pub const RECENTRE_REPORTS: usize = 3;
pub const RECENTRE_TOLERANCE_FRACTION: f64 = 0.002;
pub const RECENTRE_TOLERANCE_MIN_PIXELS: i64 = 2;
/// Host moves remembered for recentring.
const RECENT_REPORTS: usize = 16;

/// Positions the client sent that may still come back from the host.
pub const ECHO_HISTORY: usize = 256;
/// Echo tolerance: the largest of these, in stream pixels (see [`echo_tolerance`]).
pub const ECHO_TOLERANCE_MIN_PIXELS: f64 = 3.0;
pub const ECHO_TOLERANCE_FRACTION: f64 = 0.0025;
pub const ECHO_TOLERANCE_WINDOW_UNITS: f64 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    /// The player's own mouse mode (Captured); the cursor is in the video.
    Fallback,
    /// Absolute input with the PC's cursor drawn locally.
    Absolute,
    /// Relative input; the local cursor is hidden.
    Relative,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    /// Automatic mode unavailable: unsupported host, no state yet, the session ended.
    Fallback,
    Automatic,
    /// The player locked a mode for the rest of the stream.
    Locked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub mode: Mode,
    pub source: Source,
    /// When [`Policy::update`] must run again without new input (recentring ends), if ever.
    pub next_update_ms: Option<u64>,
}

impl Decision {
    pub const FALLBACK: Self = Self {
        mode: Mode::Fallback,
        source: Source::Fallback,
        next_update_ms: None,
    };
}

#[derive(Clone, Copy, Debug)]
struct Move {
    at_ms: u64,
    x: i64,
    y: i64,
}

/// Switching rules:
/// - Relative input starts with the first mouse motion after the host hides or locks its
///   cursor, and that motion is already sent as relative. Until the mouse moves both modes send
///   the same thing, so waiting costs nothing, and an app that only hides the cursor (Windows
///   while typing, a video player) doesn't grab the pointer until the mouse moves over the
///   stream. Such an app shows its cursor again on that motion, and absolute input returns a
///   round trip later.
/// - Absolute input returns as soon as the host cursor is visible and free, except while a mouse
///   button is held: a game may show its cursor before a camera drag ends, and switching mid-drag
///   turns the rest of the drag into a jump.
#[derive(Clone, Debug)]
pub struct Policy {
    available: bool,
    visible: bool,
    /// The clip's size in stream pixels, while the host confines its cursor.
    clip: Option<(i64, i64)>,
    picture: (i64, i64),
    reports: VecDeque<Move>,
    buttons_held: bool,
    /// The mouse moved while the host wanted relative input.
    moved: bool,
    locked: Option<Mode>,
    mode: Mode,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            available: false,
            visible: false,
            clip: None,
            picture: (0, 0),
            reports: VecDeque::with_capacity(RECENT_REPORTS),
            buttons_held: false,
            moved: false,
            locked: None,
            mode: Mode::Fallback,
        }
    }
}

impl Policy {
    /// The latest host state. `available` is false until the host's first state and while
    /// automatic mode cannot be used. The clip and picture are in stream pixels.
    pub fn set_host_state(
        &mut self,
        available: bool,
        visible: bool,
        clip: Option<(i64, i64)>,
        picture: (i64, i64),
    ) {
        self.available = available;
        self.visible = visible;
        self.clip = clip;
        self.picture = picture;
    }

    /// A move of the visible host cursor that the client did not cause, in stream pixels.
    pub fn note_host_position(&mut self, now_ms: u64, x: i64, y: i64) {
        if self.reports.len() == RECENT_REPORTS {
            self.reports.pop_front();
        }
        self.reports.push_back(Move {
            at_ms: now_ms,
            x,
            y,
        });
    }

    /// Local mouse motion. True when [`Self::update`] must run before the motion is sent: the
    /// host wants relative input and this is the first motion since.
    pub fn note_local_mouse_motion(&mut self, now_ms: u64) -> bool {
        if self.moved || !self.awaiting_relative(now_ms) {
            return false;
        }
        self.moved = true;
        true
    }

    /// Whether the host cursor is hidden, locked or being re-centred.
    pub fn host_wants_relative(&self, now_ms: u64) -> bool {
        self.wants_relative(now_ms).0
    }

    /// Still in absolute mode while automatic mode wants relative: the next mouse motion
    /// switches. Input meanwhile is meant for a game holding its cursor.
    pub fn awaiting_relative(&self, now_ms: u64) -> bool {
        self.available
            && self.locked.is_none()
            && self.mode == Mode::Absolute
            && self.host_wants_relative(now_ms)
    }

    /// Whether the local cursor should be confined to the host's clip: a visible cursor kept
    /// inside a large rect (an RTS window). A lock or a hidden cursor is not confined, since
    /// pinning the local cursor would stop the very motion that switches to relative input.
    pub fn clip_confines_cursor(&self, now_ms: u64) -> bool {
        self.available && self.clip.is_some() && !self.host_wants_relative(now_ms)
    }

    /// Call [`Self::update`] again when the buttons come up.
    pub fn set_mouse_buttons_held(&mut self, held: bool) {
        self.buttons_held = held;
    }

    pub fn lock(&mut self, mode: Mode) {
        self.locked = Some(mode);
    }

    pub fn unlock(&mut self) {
        self.locked = None;
    }

    pub fn locked(&self) -> Option<Mode> {
        self.locked
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn update(&mut self, now_ms: u64) -> Decision {
        if !self.available {
            self.mode = Mode::Fallback;
            self.moved = false;
            return Decision::FALLBACK;
        }
        if let Some(mode) = self.locked {
            self.mode = mode;
            self.moved = false;
            return Decision {
                mode,
                source: Source::Locked,
                next_update_ms: None,
            };
        }
        let (relative, recentre_expiry) = self.wants_relative(now_ms);
        match self.mode {
            // Leaving fallback (the first host state, availability returning) there is no
            // absolute input in progress to keep, so take the host's state as it is.
            Mode::Fallback => {
                self.mode = if relative {
                    Mode::Relative
                } else {
                    Mode::Absolute
                };
            }
            Mode::Absolute if relative && self.moved => self.mode = Mode::Relative,
            Mode::Relative if !relative && !self.buttons_held => self.mode = Mode::Absolute,
            _ => {}
        }
        if !relative || self.mode != Mode::Absolute {
            self.moved = false;
        }
        Decision {
            mode: self.mode,
            source: Source::Automatic,
            next_update_ms: recentre_expiry,
        }
    }

    fn tightly_clipped(&self) -> bool {
        let Some((width, height)) = self.clip else {
            return false;
        };
        let limit =
            |extent: i64| TIGHT_CLIP_MIN_PIXELS.max((extent as f64 * TIGHT_CLIP_FRACTION) as i64);
        width < limit(self.picture.0) && height < limit(self.picture.1)
    }

    /// Whether at least [`RECENTRE_REPORTS`] recent reports land on one spot, and when that
    /// stops being true without new reports.
    fn recentring(&self, now_ms: u64) -> Option<u64> {
        let tolerance = RECENTRE_TOLERANCE_MIN_PIXELS
            .max((self.picture.0.max(self.picture.1) as f64 * RECENTRE_TOLERANCE_FRACTION) as i64);
        let recent = |r: &&Move| now_ms.saturating_sub(r.at_ms) <= RECENTRE_WINDOW_MS;
        let mut expiry: Option<u64> = None;
        let mut ages = [0u64; RECENT_REPORTS];
        for anchor in self.reports.iter().filter(recent) {
            let mut len = 0usize;
            for r in self.reports.iter().filter(recent) {
                if (r.x - anchor.x).abs() <= tolerance
                    && (r.y - anchor.y).abs() <= tolerance
                    && len < ages.len()
                {
                    ages[len] = now_ms.saturating_sub(r.at_ms);
                    len += 1;
                }
            }
            if len >= RECENTRE_REPORTS {
                // True until the RECENTRE_REPORTS-th newest of these reports ages out.
                let slice = &mut ages[..len];
                slice.sort_unstable();
                let candidate = now_ms + (RECENTRE_WINDOW_MS - slice[RECENTRE_REPORTS - 1]) + 1;
                expiry = Some(expiry.map_or(candidate, |e| e.max(candidate)));
            }
        }
        expiry
    }

    fn wants_relative(&self, now_ms: u64) -> (bool, Option<u64>) {
        if !self.visible || self.tightly_clipped() {
            return (true, None);
        }
        let expiry = self.recentring(now_ms);
        (expiry.is_some(), expiry)
    }
}

/// What a host position report is, next to what the client did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Classified {
    /// Where the local cursor is: nothing to do.
    InSync,
    /// A position the client sent earlier, still on its way back.
    Echo,
    /// The host cursor moved without the client: a game, Windows, someone at the PC, another
    /// client, or the controller mouse.
    HostMove,
}

/// The absolute positions the client sent, normalized like the wire (`0..=65535`), so a report
/// of one of them coming back is not taken for a move of the host's own. No time window: once
/// a report matches an entry, that entry and every older one are dropped, since input is applied
/// in order and the capture reports the newest position. That position coming back later is
/// the host's own move, as when a game keeps putting its cursor back on a spot the client passed
/// through (re-centring). Cleared when relative input starts or ends, when a
/// session ends, and on a followed host move: positions sent in absolute input before the host's
/// first state (taking the mouse back) are still on their way.
#[derive(Clone, Debug, Default)]
pub struct Echoes {
    sent: VecDeque<(u16, u16)>,
}

impl Echoes {
    pub fn note_sent(&mut self, x_norm: u16, y_norm: u16) {
        if self.sent.back() == Some(&(x_norm, y_norm)) {
            return;
        }
        if self.sent.len() == ECHO_HISTORY {
            self.sent.pop_front();
        }
        self.sent.push_back((x_norm, y_norm));
    }

    pub fn clear(&mut self) {
        self.sent.clear();
    }

    pub fn len(&self) -> usize {
        self.sent.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sent.is_empty()
    }

    /// Classifies a report of the visible host cursor against where the local cursor is now
    /// (`None` when there is none over the picture) and the positions still in flight.
    pub fn classify(
        &mut self,
        report: (u16, u16),
        local: Option<(u16, u16)>,
        tolerance: (u16, u16),
    ) -> Classified {
        let near = |a: (u16, u16), b: (u16, u16)| {
            a.0.abs_diff(b.0) <= tolerance.0 && a.1.abs_diff(b.1) <= tolerance.1
        };
        // The oldest match is acknowledged: neither it nor the entries before it come back as
        // echoes.
        let matched = self.sent.iter().position(|&sent| near(sent, report));
        if let Some(at) = matched {
            self.sent.drain(..=at);
        }
        if local.is_some_and(|local| near(local, report)) {
            Classified::InSync
        } else if matched.is_some() {
            Classified::Echo
        } else {
            Classified::HostMove
        }
    }

    /// Evaluates whether `report` is a delayed physical-mouse echo that should suppress controller
    /// cursor following:
    /// - Finds the closest sent physical position within `echo_tol`.
    /// - Drains acknowledged entries through that match so stale echoes do not linger.
    /// - If the closest match is the *latest* sent physical position AND `local` is already within
    ///   `follow_tol` of it, the physical pointer already reached its destination, so returns
    ///   `false` to allow any coalesced 1 px controller nudge away from `local` to be followed
    ///   rather than swallowed.
    /// - Otherwise returns `true` to suppress a lagging physical-mouse ACK that would warp the
    ///   pointer backward.
    pub fn suppresses_controller_follow(
        &mut self,
        report: (u16, u16),
        local: Option<(u16, u16)>,
        echo_tol: (u16, u16),
        follow_tol: (u16, u16),
    ) -> bool {
        let best = self
            .sent
            .iter()
            .enumerate()
            .filter(|&(_, &sent)| {
                sent.0.abs_diff(report.0) <= echo_tol.0 && sent.1.abs_diff(report.1) <= echo_tol.1
            })
            .min_by_key(|&(_, &sent)| {
                u32::from(sent.0.abs_diff(report.0)) + u32::from(sent.1.abs_diff(report.1))
            })
            .map(|(idx, &sent)| (idx, sent));
        let Some((at, sent)) = best else {
            return false;
        };
        let is_latest = at + 1 == self.sent.len();
        self.sent.drain(..=at);
        if is_latest
            && local.is_some_and(|l| {
                l.0.abs_diff(sent.0) <= follow_tol.0 && l.1.abs_diff(sent.1) <= follow_tol.1
            })
        {
            return false;
        }
        true
    }
}

/// The echo tolerance per axis in normalized units: the largest of 3 stream pixels, 0.25 % of
/// the picture's longer side and 1.5 window units, so the rounding between the client's
/// reference size, the host's desktop, `SendInput`, the capture and the wire never makes an echo
/// look like a move. Too large costs nothing: the local cursor is already within it.
pub fn echo_tolerance(picture: (u32, u32), stream_pixels_per_window_unit: f64) -> (u16, u16) {
    let longer = picture.0.max(picture.1) as f64;
    let pixels = ECHO_TOLERANCE_MIN_PIXELS
        .max(longer * ECHO_TOLERANCE_FRACTION)
        .max(ECHO_TOLERANCE_WINDOW_UNITS * stream_pixels_per_window_unit.max(0.0));
    let axis = |extent: u32| {
        let span = extent.saturating_sub(1).max(1) as f64;
        (pixels * 65535.0 / span).ceil().min(65535.0) as u16
    };
    (axis(picture.0), axis(picture.1))
}

/// Follow tolerance for host cursor moves driven by controller mouse emulation: less than one
/// stream pixel per axis so slow 1 px controller nudges advance the local cursor smoothly instead
/// of waiting for [`echo_tolerance`] (~10 px at 4K) to accumulate.
pub fn controller_follow_tolerance(picture: (u32, u32)) -> (u16, u16) {
    let axis = |extent: u32| {
        let span = extent.saturating_sub(1).max(1) as f64;
        (0.5 * 65535.0 / span).floor().min(65535.0) as u16
    };
    (axis(picture.0), axis(picture.1))
}

/// A normalized coordinate in stream pixels.
pub fn to_pixels(norm: u16, extent: u32) -> i64 {
    let span = i64::from(extent.saturating_sub(1));
    (i64::from(norm) * span + 32767) / 65535
}

/// The host cursor's state from `0x5542` version 2, normalized like the wire.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostState {
    pub visible: bool,
    pub composited: bool,
    pub x_norm: u16,
    pub y_norm: u16,
    /// `[left, top, right, bottom]`, inclusive, while the host confines its cursor.
    pub clip: Option<[u16; 4]>,
}

/// Automatic mouse mode for one stream: the [`Policy`], the [`Echoes`] and the newest host
/// state, with what each client needs to act on them. The client decides where its cursor is
/// and what is "over the picture"; this decides when to switch, follow, confine and draw.
#[derive(Clone, Debug)]
pub struct AutomaticMouse {
    policy: Policy,
    echoes: Echoes,
    picture: (u32, u32),
    state: Option<HostState>,
    decision: Decision,
}

impl AutomaticMouse {
    /// `picture` is the stream's size, which `0x5542` normalizes across.
    pub fn new(picture: (u32, u32)) -> Self {
        Self {
            policy: Policy::default(),
            echoes: Echoes::default(),
            picture,
            state: None,
            decision: Decision::FALLBACK,
        }
    }

    pub fn set_picture(&mut self, picture: (u32, u32)) {
        self.picture = picture;
        self.echoes.clear();
        self.apply_state();
    }

    /// The host's cursor session ended (capture released, focus lost, stream stopping): the
    /// player's own mode until the next state. A lock is kept.
    pub fn set_unavailable(&mut self, now_ms: u64) -> Decision {
        self.state = None;
        self.echoes.clear();
        self.apply_state();
        self.update(now_ms)
    }

    /// Applies the newest host state (already ordered by `seq`). `local` is where the local
    /// cursor is, normalized, or `None` when it is not over the picture. Returns the position to
    /// move the local cursor to when the host moved its cursor itself and the local cursor
    /// should follow; the caller still checks it is focused and over the picture.
    pub fn on_state(
        &mut self,
        now_ms: u64,
        state: HostState,
        local: Option<(u16, u16)>,
        tolerance: (u16, u16),
    ) -> Option<(u16, u16)> {
        self.state = Some(state);
        self.apply_state();
        let mut follow = None;
        if state.visible && !state.composited {
            let position = (state.x_norm, state.y_norm);
            if self.echoes.classify(position, local, tolerance) == Classified::HostMove {
                self.policy.note_host_position(
                    now_ms,
                    to_pixels(state.x_norm, self.picture.0),
                    to_pixels(state.y_norm, self.picture.1),
                );
                // Not while a switch to relative is pending: the warp's own motion would be
                // the first motion, sending the warp distance to the game. Nor on the first
                // state (still Fallback here): there is no absolute input to follow yet.
                follow = (self.decision.mode == Mode::Absolute
                    && !self.policy.awaiting_relative(now_ms))
                .then_some(position);
            }
        }
        self.update(now_ms);
        let follow = follow.filter(|_| self.decision.mode == Mode::Absolute);
        if follow.is_some() {
            // The local cursor goes where the host put its own: what it sent before is behind.
            self.echoes.clear();
        }
        follow
    }

    /// Variant of [`Self::on_state`] while controller mouse emulation is driving the host cursor:
    /// drains any pending physical-mouse echoes with `echo_tol`, skips host-recentring detection
    /// (slow controller movement is user input, not a game locking the pointer), and follows host
    /// cursor steps as fine as `follow_tol` (1 stream pixel) so slow controller movement stays smooth.
    pub fn on_controller_mouse_state(
        &mut self,
        now_ms: u64,
        state: HostState,
        local: Option<(u16, u16)>,
        echo_tol: (u16, u16),
        follow_tol: (u16, u16),
    ) -> Option<(u16, u16)> {
        self.state = Some(state);
        self.apply_state();
        let mut follow = None;
        if state.visible && !state.composited {
            let position = (state.x_norm, state.y_norm);
            // Suppress delayed physical-mouse echoes before checking the fine 1 px controller
            // follow tolerance so a lagging physical-mouse ACK never warps the pointer backward,
            // while allowing coalesced 1 px controller nudges once local already reached the
            // latest sent physical position.
            if !self
                .echoes
                .suppresses_controller_follow(position, local, echo_tol, follow_tol)
            {
                let moved = local.is_none_or(|local| {
                    local.0.abs_diff(position.0) > follow_tol.0
                        || local.1.abs_diff(position.1) > follow_tol.1
                });
                if moved {
                    follow = (self.decision.mode == Mode::Absolute
                        && !self.policy.awaiting_relative(now_ms))
                    .then_some(position);
                }
            }
        }
        self.update(now_ms);
        let follow = follow.filter(|_| self.decision.mode == Mode::Absolute);
        if follow.is_some() {
            self.echoes.clear();
        }
        follow
    }

    /// Local mouse motion (not the controller mouse). True when the mode switches before this
    /// motion is sent: it goes out as relative motion.
    pub fn on_local_motion(&mut self, now_ms: u64) -> bool {
        if !self.policy.note_local_mouse_motion(now_ms) {
            return false;
        }
        let before = self.decision.mode;
        self.update(now_ms).mode != before
    }

    /// An absolute position the client queued, normalized like the wire: in absolute input, and
    /// before the host's first state when the client is in absolute input already (a lock, or
    /// taking the mouse back in the mode it had).
    pub fn note_sent(&mut self, x_norm: u16, y_norm: u16) {
        if self.decision.mode != Mode::Relative {
            self.echoes.note_sent(x_norm, y_norm);
        }
    }

    /// After each button event is sent: a return to absolute waits until every button is up.
    pub fn set_buttons_held(&mut self, now_ms: u64, held: bool) -> Decision {
        self.policy.set_mouse_buttons_held(held);
        self.update(now_ms)
    }

    /// The mouse mode hotkey: switch to the other mode and lock it. `None` while automatic mode
    /// is unavailable, when the hotkey keeps its old meaning.
    pub fn flip_and_lock(&mut self, now_ms: u64) -> Option<Mode> {
        let other = match self.decision.mode {
            Mode::Fallback => return None,
            Mode::Absolute => Mode::Relative,
            Mode::Relative => Mode::Absolute,
        };
        self.policy.lock(other);
        Some(self.update(now_ms).mode)
    }

    /// The lock hotkey: lock the current mode, or return to automatic. `None` while automatic
    /// mode is unavailable, when the chord goes to the PC.
    pub fn toggle_lock(&mut self, now_ms: u64) -> Option<Decision> {
        if self.decision.mode == Mode::Fallback {
            return None;
        }
        if self.policy.locked().is_some() {
            self.policy.unlock();
        } else {
            self.policy.lock(self.decision.mode);
        }
        Some(self.update(now_ms))
    }

    /// The lock to carry into a reconnect of the same stream.
    pub fn locked(&self) -> Option<Mode> {
        self.policy.locked()
    }

    pub fn restore_lock(&mut self, locked: Option<Mode>) {
        match locked {
            Some(mode) => self.policy.lock(mode),
            None => self.policy.unlock(),
        }
    }

    pub fn update(&mut self, now_ms: u64) -> Decision {
        let before = self.decision.mode;
        self.decision = self.policy.update(now_ms);
        // Relative input sends no positions, so its start and end leave none in flight; leaving
        // Fallback for absolute input keeps those sent while waiting for the first state.
        if (self.decision.mode == Mode::Relative) != (before == Mode::Relative) {
            self.echoes.clear();
        }
        self.decision
    }

    pub fn decision(&self) -> Decision {
        self.decision
    }

    pub fn state(&self) -> Option<HostState> {
        self.state
    }

    pub fn awaiting_relative(&self, now_ms: u64) -> bool {
        self.policy.awaiting_relative(now_ms)
    }

    pub fn host_wants_relative(&self, now_ms: u64) -> bool {
        self.policy.host_wants_relative(now_ms)
    }

    /// Where the local cursor goes on a return to absolute input: the newest state's position.
    pub fn warp_target(&self) -> Option<(u16, u16)> {
        self.state
            .filter(|s| s.visible)
            .map(|s| (s.x_norm, s.y_norm))
    }

    /// The rect to confine the local cursor to, normalized and inclusive, if any.
    pub fn confinement(&self, now_ms: u64) -> Option<[u16; 4]> {
        if self.decision.mode != Mode::Absolute || !self.policy.clip_confines_cursor(now_ms) {
            return None;
        }
        self.state.and_then(|s| s.clip)
    }

    /// The client shows the host's cursor as its own pointer: absolute input, a visible cursor
    /// the host left out of the video.
    pub fn draws_local_cursor(&self) -> bool {
        self.decision.mode == Mode::Absolute && self.shows_separated()
    }

    /// The client draws the host's cursor over the picture at the reported position: relative
    /// input (automatic or locked) with a visible cursor the host left out of the video, which
    /// stands in for the video's cursor.
    pub fn draws_sprite(&self) -> bool {
        self.decision.mode == Mode::Relative && self.shows_separated()
    }

    fn shows_separated(&self) -> bool {
        self.state.is_some_and(|s| s.visible && !s.composited)
    }

    fn apply_state(&mut self) {
        let picture = (i64::from(self.picture.0), i64::from(self.picture.1));
        match self.state {
            Some(state) => {
                let clip = state.clip.map(|[left, top, right, bottom]| {
                    (
                        to_pixels(right, self.picture.0) - to_pixels(left, self.picture.0) + 1,
                        to_pixels(bottom, self.picture.1) - to_pixels(top, self.picture.1) + 1,
                    )
                });
                self.policy
                    .set_host_state(true, state.visible, clip, picture);
            }
            None => self.policy.set_host_state(false, false, None, picture),
        }
    }
}

#[cfg(test)]
mod tests;
