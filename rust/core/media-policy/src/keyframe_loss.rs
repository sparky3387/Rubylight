//! Slower packet pacing for a client whose link drops video frames.
//!
//! Wired and unknown routes are paced at up to 800 Mbps
//! ([`crate::network_pacing::rate_bps`]). A keyframe is several ordinary
//! frames long, so behind a slower port with a shallow queue (an Onn 4K Pro's
//! 100 Mbps Ethernet behind a switch) it is the frame that gets lost. The
//! client asks for another keyframe, which is lost the same way, and the
//! picture stays frozen: 0 of 585 frames arrived whole in 20 s through a
//! 100 Mbps, 64 KiB loopback bottleneck. Once a keyframe is lost the stream
//! is paced like a Wi-Fi route for the rest of the session: twice the
//! encoder bitrate, at least 1.25 times the packetized wire demand. Repeated
//! unrecoverable ordinary frames need the same protection: successful
//! recovery keyframes must not leave a lossy route sending at the fast rate.
//! Isolated ordinary-frame losses keep the fast route policy.
//!
//! A lost first keyframe with nothing else wrong is only provisional: the
//! slow pace lifts after 10 s without loss, and is not remembered for later
//! sessions. A second latch, or loss of a different kind while it holds,
//! makes it sustained. Only sustained loss is remembered.
//!
//! A client whose decoder falls behind asks again too: Moonlight drops its
//! decode queue when it overflows and requests a keyframe. That request comes
//! only after the queue filled up behind the keyframe, so it is told apart by
//! the frames sent since the keyframe; slowing the send would not help it.
//! A client that announces FEC status reports every frame it lost, so for it
//! a repeated request with no report is its decoder asking again, at any
//! distance from the keyframe: its requests are not evidence at all.
//!
//! Only losses on the network count. The host also changes the stream itself:
//! a recreated encoder, a bitrate change, an HDR metadata update or a capture
//! change makes it send a keyframe nobody asked for, and the client reacts to
//! the break in the picture with requests of its own. Alt+Tab out of a
//! fullscreen game does this. Such a keyframe opens a short window in which
//! requests and ordinary-frame reports are not evidence, and it is never the
//! keyframe a later request "asks again" for. Keyframes are told apart by why
//! they were made, not by the order of events: the host marks the ones it
//! makes on its own ([`KeyframeLoss::host_keyframe`]), so a client request
//! that happens to come first does not turn them into answers. A keyframe
//! that answers loss (frames lost on send, a reference invalidation the
//! decoder may not have followed) opens no window: the losses around it are
//! what this guard counts. The stream's first keyframe opens a shorter one: a
//! client that has not decoded a picture yet asks again within about 100 ms
//! (seen in the host log at the start of several streams). A keyframe the
//! host sent whole and the client reports incomplete counts in or out of the
//! window.
//!
//! A frame the host could not send whole (a socket refused packets, such as
//! error 10055 at 800 Mbps) is loss on send. It counts like loss the client
//! reports: three within two seconds, or one keyframe, slow the stream, and
//! the client's report of the same frame is not counted a second time. Loss
//! only the host saw is provisional: a transmit stall on the host (a game
//! starting, seen in #59) is not the route. It lifts after 10 s clean and is
//! never remembered; only loss the client reports makes a latch sustained.
use std::time::{Duration, Instant};

use crate::performance::FEC_WINDOW;

/// A second keyframe request this soon after the first, with a keyframe sent
/// in between: that keyframe did not arrive.
pub const REPEAT: Duration = Duration::from_millis(500);
/// Moonlight's decode unit queue (`decodeUnitQueue`) holds 15 frames. A
/// request after this many frames followed the keyframe can be its overflow
/// (a decoder that falls behind); a lost keyframe is asked for again as soon
/// as the next frame arrives.
pub const DECODE_QUEUE: u32 = 15;
/// Require repeated, recent receiver-confirmed losses before slowing ordinary
/// frames. One frame can produce several failed FEC block reports.
pub const LOSS_WINDOW: Duration = Duration::from_secs(2);
const LOSS_FRAMES: usize = 3;
/// After a keyframe the host sent on its own, requests and reports about
/// ordinary frames are the client reacting to the host's change.
pub const HOST_CHANGE_WINDOW: Duration = Duration::from_secs(1);
/// The same for the stream's first keyframe, which the client can only ask
/// for again until it has decoded one. Long enough to cover the pair of
/// requests [`REPEAT`] could match, short enough that a first keyframe lost
/// on a slow port is still caught by the second one.
pub const STARTUP_WINDOW: Duration = REPEAT;
/// The client's answer to a lost first keyframe is a keyframe it asked for,
/// sent this soon after the first: still the start. Any other keyframe is
/// not, whatever its age (an encoder rebuild two seconds in is the host's).
pub const STARTUP_SPAN: Duration = Duration::from_secs(1);
/// A provisional latch returns to the route rate after this long without
/// further evidence, once video has been flowing.
pub const PROVISIONAL_LIFT: Duration = Duration::from_secs(10);
/// "Busy video" for [`PROVISIONAL_LIFT`]: frames sent since the latch.
const LIFT_FRAMES: u32 = 120;

mod throttle;
pub use throttle::{
    IDR_BURST_ALLOWANCE, IDR_STORM_LOG_INTERVAL, IDR_STORM_MIN_INTERVAL, IDR_STORM_WINDOW,
    IdrAdmission, IdrStormGuard, LOG_COALESCE_WINDOW, LogThrottle,
};

/// How much a latch says about the route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LatchKind {
    /// Only the stream's first keyframe was lost, with no other evidence: it
    /// is a burst at the start, not necessarily a slow route. It lifts after
    /// [`PROVISIONAL_LIFT`] clean and is not remembered for the next session.
    Startup,
    /// Only the host's socket refused video, and no client report backs it.
    /// Provisional like [`LatchKind::Startup`]: it lifts after
    /// [`PROVISIONAL_LIFT`] clean and is not remembered.
    Send,
    /// Repeated losses, a later keyframe lost, a second latch in the session,
    /// or a provisional latch confirmed by more evidence.
    Sustained,
}
impl LatchKind {
    /// Lifts after [`PROVISIONAL_LIFT`] clean and is never remembered.
    pub fn provisional(self) -> bool {
        matches!(self, LatchKind::Startup | LatchKind::Send)
    }
}

/// Why a report slowed the stream, and the frame numbers behind it, so the
/// next report from a user can be read without a debug build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Latched {
    pub reason: &'static str,
    pub detail: String,
    pub kind: LatchKind,
    /// More evidence arrived while a provisional latch held: the same latch,
    /// now sustained, not a new one.
    pub confirmed: bool,
    /// With `confirmed`, the kind of the latch the client's report confirmed.
    pub from: Option<LatchKind>,
    /// Only the host's socket refused video; the client reported nothing.
    pub host_only: bool,
}

#[derive(Debug, Default)]
pub struct KeyframeLoss {
    enabled: bool,
    /// Recent keyframes' wire frame numbers, to match the client's reports.
    keyframes: [Option<u32>; 8],
    next: usize,
    last_request: Option<Instant>,
    keyframe_since_request: bool,
    /// Frames sent after the latest keyframe.
    since_keyframe: u32,
    /// Frame, when, and whether the client reported it (not only the host's
    /// socket).
    recent_losses: [Option<(u32, Instant, bool)>; LOSS_FRAMES],
    /// A client request no keyframe has answered yet.
    request_pending: bool,
    /// The next keyframe was made on the host's own initiative, whatever the
    /// client asked meanwhile (see [`KeyframeLoss::host_keyframe`]).
    host_reason: bool,
    /// The next keyframe answers loss the host saw (see
    /// [`KeyframeLoss::loss_keyframe`]).
    loss_reason: bool,
    /// Wire frame, end and length of the window of the latest host change.
    host_change: Option<(u32, Instant, Duration)>,
    /// One slot per frame eligible for delayed FEC feedback. Keep the full
    /// wire ID to distinguish later frames reusing a slot, even across wrap.
    /// Allocated only on the first partial send.
    abandoned: Option<Box<[Option<u32>; FEC_WINDOW as usize]>>,
    /// The latest keyframe the host's socket refused, until a newer keyframe
    /// goes out: a request [`DECODE_QUEUE`] frames later still asks for it,
    /// even if skipped wire numbers have already reused its slot.
    refused_keyframe: Option<u32>,
    /// Unresolved network-route outage (`route_abandoned`), covering both P-frames
    /// and keyframes until a replacement keyframe starts sending.
    route_outage_active: bool,
    /// Whether each slot in `keyframes` was abandoned due to an unavailable
    /// network route, so dropped P-frames or later recovery keyframes do not
    /// erase an older route-abandoned keyframe's status.
    keyframe_abandoned: [bool; 8],
    /// Recent contiguous `[start, end]` frame ranges abandoned due to an
    /// unavailable network route, so 0-packet unsent P-frames never evict
    /// partially-sent frames from `abandoned`.
    route_outages: [Option<(u32, u32)>; 4],
    next_route_outage: usize,
    /// Evidence set aside because of the host's own doing, for the log.
    ignored: Option<String>,
    latched: Option<&'static str>,
    /// What the current latch says about the route; set with `latched`.
    kind: Option<LatchKind>,
    /// An inherited latch is not new evidence and must not renew its lifetime.
    /// Cleared when a provisional latch lifts.
    observed_at: Option<Instant>,
    /// When client-reported evidence last made the latch sustained (a stream
    /// only remembers its route for this).
    sustained_at: Option<Instant>,
    /// Any latch happened in this stream, lifted or not.
    ever_latched: bool,
    /// A provisional latch lifted: the next latch is sustained.
    lifted: bool,
    /// The keyframe the provisional latch was made for, so that more reports
    /// about the same keyframe do not confirm it.
    latch_keyframe: Option<u32>,
    /// Frames sent since a provisional latch.
    frames_since_latch: u32,
    /// Whether each recent keyframe is part of the stream's start (the
    /// first, or the client's quick request for another), and when the first
    /// was sent.
    keyframe_startup: [bool; 8],
    first_keyframe_at: Option<Instant>,
    /// The last wire frame sent, the one before it, and the one sent when
    /// the latch was made: only evidence about later frames can confirm a
    /// provisional latch.
    last_sent: Option<u32>,
    prev_sent: Option<u32>,
    last_sent_at: Option<Instant>,
    latch_frame: Option<u32>,
    /// The last loss counted while a provisional latch held; "clean for
    /// 10 s" is counted from it.
    last_loss_at: Option<Instant>,
    lifted_note: Option<String>,
    /// The client sends FEC status for frames it lost; its keyframe requests
    /// are not loss evidence.
    reports_losses: bool,
    /// Per-session guard against client IDR request storms (`0x0302` / PLI / FIR).
    idr_storm: IdrStormGuard,
    /// Coalescer for `video loss evidence not counted` INFO logs.
    ignored_log: LogThrottle<5, 3>,
    /// Coalescer for `video recovery frame` INFO logs.
    recovery_frame_log: LogThrottle<5, 4>,
}
impl KeyframeLoss {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Default::default()
        }
    }
    pub fn remembered(reason: &'static str) -> Self {
        Self {
            enabled: true,
            latched: Some(reason),
            kind: Some(LatchKind::Sustained),
            ..Default::default()
        }
    }
    /// The client announced FEC status (`ML_FF_FEC_STATUS`): it reports every
    /// frame it could not repair (0x5502), so a lost keyframe shows up as
    /// "arrived incomplete" or three unrecoverable frames. A repeated request
    /// with no such report comes from its decoder (Moonlight's
    /// `requestDecoderRefresh` sends the same 0x0302), not the network.
    pub fn set_reports_losses(&mut self, yes: bool) {
        self.reports_losses = yes;
    }
    pub fn reports_losses(&self) -> bool {
        self.reports_losses
    }
    /// Admit a client keyframe request through the per-session IDR storm guard.
    pub fn admit_client_keyframe(&mut self, now: Instant) -> IdrAdmission {
        self.idr_storm.admit(now)
    }
    /// Rate-limit `video loss evidence not counted` INFO logs; returns `Some(suppressed)`
    /// when an INFO line should be emitted or `None` to demote to DEBUG.
    pub fn log_ignored_evidence(&mut self, now: Instant) -> Option<u64> {
        self.ignored_log.check(now)
    }
    /// Rate-limit `video recovery frame` INFO logs; returns `Some(suppressed)` when an
    /// INFO line should be emitted or `None` to demote to DEBUG.
    pub fn log_recovery_frame(&mut self, now: Instant) -> Option<u64> {
        self.recovery_frame_log.check(now)
    }
    /// A frame about to be sent with this wire number.
    pub fn sending(&mut self, frame: u32, keyframe: bool) {
        self.sending_at(frame, keyframe, Instant::now());
    }
    pub fn sending_at(&mut self, frame: u32, keyframe: bool, now: Instant) {
        if keyframe {
            let first = self.keyframes.iter().all(Option::is_none);
            let host = std::mem::take(&mut self.host_reason);
            let loss = std::mem::take(&mut self.loss_reason);
            let route_recovery = std::mem::take(&mut self.route_outage_active);
            if route_recovery && self.provisional() {
                self.note_outage_clock(now);
            }
            let requested = std::mem::take(&mut self.request_pending);
            // A keyframe the host made on its own breaks the picture whatever
            // the client asked at the same time. The stream's first starts
            // it: the client has decoded nothing yet and asks again until it
            // has. A keyframe nobody asked for and no loss explains is the
            // encoder's own (HDR metadata, a bitrate change). After a route
            // outage resolves, the replacement keyframe also opens
            // HOST_CHANGE_WINDOW even if an earlier 0x0302 requested it.
            let window = if host || route_recovery {
                Some(HOST_CHANGE_WINDOW)
            } else if first {
                Some(STARTUP_WINDOW)
            } else if requested || loss {
                None
            } else {
                Some(HOST_CHANGE_WINDOW)
            };
            match window {
                Some(window) => self.host_change = Some((frame, now + window, window)),
                None if requested => self.keyframe_since_request = true,
                None => {}
            }
            if first {
                self.first_keyframe_at = Some(now);
            }
            self.keyframe_startup[self.next] = first
                || (requested
                    && !host
                    && !loss
                    && !route_recovery
                    && self
                        .first_keyframe_at
                        .is_some_and(|at| now.saturating_duration_since(at) <= STARTUP_SPAN));
            self.keyframes[self.next] = Some(frame);
            self.keyframe_abandoned[self.next] = false;
            self.next = (self.next + 1) % self.keyframes.len();
            // Whole unless the socket refuses it too ([`KeyframeLoss::abandoned`]).
            self.refused_keyframe = None;
            self.since_keyframe = 0;
        } else {
            self.since_keyframe = self.since_keyframe.saturating_add(1);
        }
        if self.last_sent != Some(frame) {
            self.prev_sent = self.last_sent;
            self.last_sent = Some(frame);
        }
        self.last_sent_at = Some(now);
        self.lift_if_clean(now);
    }
    /// A provisional latch that saw no further evidence for
    /// [`PROVISIONAL_LIFT`] of busy video returns to the route rate. Called
    /// with each frame sent, so it needs no timer of its own.
    fn lift_if_clean(&mut self, now: Instant) {
        if !self.provisional() || self.route_outage_active {
            return;
        }
        self.frames_since_latch = self.frames_since_latch.saturating_add(1);
        let quiet = self
            .recent_losses
            .iter()
            .flatten()
            .all(|(_, at, _)| now.saturating_duration_since(*at) >= LOSS_WINDOW);
        // Clean since the latch, or since the last loss counted after it.
        let since = self.observed_at.max(self.last_loss_at);
        let held = since
            .map(|at| now.saturating_duration_since(at))
            .unwrap_or_default();
        if held >= PROVISIONAL_LIFT && self.frames_since_latch >= LIFT_FRAMES && quiet {
            let what = if self.kind == Some(LatchKind::Send) {
                "only the host's socket refused video"
            } else {
                "the first keyframe was lost"
            };
            self.lifted_note = Some(format!("{what}, nothing since for {} s", held.as_secs()));
            self.latched = None;
            self.kind = None;
            self.observed_at = None;
            self.latch_keyframe = None;
            self.latch_frame = None;
            self.last_loss_at = None;
            self.lifted = true;
            self.recent_losses = Default::default();
        }
    }
    /// Set once when a provisional latch lifted, for the log.
    pub fn take_lifted(&mut self) -> Option<String> {
        self.lifted_note.take()
    }
    /// Whether the host sent this wire frame as a keyframe (recent ones only).
    pub fn is_keyframe(&self, frame: u32) -> bool {
        self.keyframes.contains(&Some(frame))
    }
    /// Whether this keyframe is the stream's first or the client's quick
    /// request for another.
    fn startup_keyframe(&self, frame: u32) -> bool {
        self.keyframes
            .iter()
            .position(|k| *k == Some(frame))
            .is_some_and(|i| self.keyframe_startup[i])
    }
    /// Whether this frame was sent after the provisional latch was made.
    fn after_latch(&self, frame: u32) -> bool {
        match self.latch_frame {
            Some(at) => {
                let ahead = frame.wrapping_sub(at);
                ahead != 0 && ahead < 1 << 31
            }
            None => true,
        }
    }
    /// The next keyframe is one the host decided to make by itself: a
    /// recreated encoder, a frame beyond the packet limit. The client's
    /// reaction to the break in the picture is not network loss, even when it
    /// asked for a keyframe just before.
    pub fn host_keyframe(&mut self) {
        self.host_reason = true;
    }
    /// The next keyframe answers loss the host saw itself (frames its socket
    /// refused, a reference invalidation the decoder may not have followed).
    /// It opens no window: the losses around it are what this guard counts.
    pub fn loss_keyframe(&mut self) {
        self.loss_reason = true;
    }
    /// The last request cannot be answered with a keyframe (intra-only
    /// codec), so the next keyframe is not its answer.
    pub fn unanswerable(&mut self) {
        self.request_pending = false;
    }
    fn push_abandoned(&mut self, frame: u32) {
        let slots = self
            .abandoned
            .get_or_insert_with(|| Box::new([None; FEC_WINDOW as usize]));
        slots[(frame % FEC_WINDOW) as usize] = Some(frame);
    }
    fn mark_keyframe_abandoned(&mut self, frame: u32) -> bool {
        if let Some(slot) = self.keyframes.iter().position(|k| *k == Some(frame)) {
            self.keyframe_abandoned[slot] = true;
            true
        } else {
            false
        }
    }
    fn record_route_outage(&mut self, frame: u32) {
        if let Some(Some((start, end))) = self.route_outages.get_mut(self.next_route_outage) {
            let adjacent = frame == *end || frame == end.wrapping_add(1);
            let skipped_in_queue = self.last_sent == Some(frame)
                && self.prev_sent == Some(*end)
                && frame.wrapping_sub(*end) < (1 << 16);
            if (adjacent || skipped_in_queue) && frame.wrapping_sub(*start) < (1 << 30) {
                *end = frame;
                return;
            }
        }
        self.next_route_outage = (self.next_route_outage + 1) % self.route_outages.len();
        self.route_outages[self.next_route_outage] = Some((frame, frame));
    }
    fn in_route_outage(&self, frame: u32) -> bool {
        self.route_outages
            .iter()
            .flatten()
            .any(|(start, end)| frame.wrapping_sub(*start) <= end.wrapping_sub(*start))
    }
    fn note_outage_clock(&mut self, at: Instant) {
        self.last_loss_at = Some(self.last_loss_at.map_or(at, |prev| prev.max(at)));
    }
    /// The host stopped sending this frame because no network route reached the
    /// client (`WSAENETUNREACH`, etc.). Records the frame so client repeats or
    /// FEC loss reports do not mistake it for in-transit network loss, without
    /// counting or latching host send loss. Only frames whose packets actually
    /// reached the socket (`reached_socket`) enter `abandoned`, so 0-packet
    /// route drops cannot evict earlier partially-sent frames.
    pub fn route_abandoned(&mut self, frame: u32, reached_socket: bool) {
        if self.provisional() {
            if !self.route_outage_active {
                self.frames_since_latch = self.frames_since_latch.saturating_sub(1);
            }
            let at = self.last_sent_at.unwrap_or_else(Instant::now);
            self.note_outage_clock(at);
        }
        if reached_socket {
            self.push_abandoned(frame);
        }
        self.record_route_outage(frame);
        self.mark_keyframe_abandoned(frame);
        self.route_outage_active = true;
    }
    /// The host did not send all of this frame (a socket refused packets).
    /// That is loss on send: three such frames within two seconds, or one
    /// keyframe, slow the stream like loss the client reports, and the
    /// client's own report of the frame is not counted a second time.
    pub fn abandoned(&mut self, frame: u32, period: Duration, now: Instant) -> Option<Latched> {
        // Remembered even when the guard is off: [`KeyframeLoss::network_loss`]
        // tells the bitrate controller which frames the host already counted.
        self.push_abandoned(frame);
        if self.keyframes.contains(&Some(frame)) {
            self.refused_keyframe = Some(frame);
        }
        if !self.enabled {
            return None;
        }
        if self.keyframes.contains(&Some(frame)) {
            let detail = format!("the host could not send keyframe {frame} whole");
            return self.latch(
                "a keyframe was lost on send",
                detail,
                now,
                Some(frame),
                false,
            );
        }
        self.count_loss(
            frame,
            frame,
            period,
            now,
            "three recent video frames were lost on send within two seconds",
            "frames lost on send",
            false,
        )
    }
    /// Tests that start a stream and then lose a keyframe skip the wait.
    #[cfg(any(test, feature = "test-internals"))]
    pub fn settle(&mut self) {
        self.host_change = None;
    }
    /// Evidence the last report or request set aside, once.
    pub fn take_ignored(&mut self) -> Option<String> {
        self.ignored.take()
    }
    fn host_changed(&self, now: Instant) -> Option<(u32, Duration)> {
        self.host_change
            .filter(|(_, until, _)| now < *until)
            .map(|(frame, _, window)| (frame, window))
    }
    /// Whether the host dropped this frame because the client's network route
    /// was unavailable (`WSAENETUNREACH`, etc.).
    pub fn is_route_abandoned(&self, frame: u32) -> bool {
        self.in_route_outage(frame)
            || self
                .keyframes
                .iter()
                .position(|k| *k == Some(frame))
                .is_some_and(|i| self.keyframe_abandoned[i])
    }
    /// Whether the host stopped sending this frame part way or dropped it due
    /// to an unavailable route. The packets the client never got are not
    /// in-transit network loss.
    pub fn is_abandoned(&self, frame: u32) -> bool {
        self.abandoned
            .as_ref()
            .is_some_and(|slots| slots[(frame % FEC_WINDOW) as usize] == Some(frame))
            || self.is_route_abandoned(frame)
    }
    /// Whether a frame the client reports incomplete is evidence about the
    /// network, by the same rules [`KeyframeLoss::unrecoverable`] applies:
    /// not a frame the host abandoned on send (counted there), and not an
    /// ordinary frame in the window after the host's own keyframe. A lost
    /// keyframe counts. Pure, and independent of whether the guard is on, so
    /// the bitrate controller shares the classification.
    pub fn network_loss(&self, frame: u32, now: Instant) -> bool {
        if self.is_abandoned(frame) {
            return false;
        }
        if self.keyframes.contains(&Some(frame)) {
            return true;
        }
        !self
            .host_changed(now)
            .is_some_and(|(from, _)| frame.wrapping_sub(from) < 1 << 31)
    }
    /// Whether a keyframe or reference invalidation request is evidence about
    /// the network: not the client reacting to the host's own keyframe, not a
    /// pending host-initiated recovery keyframe or unresolved route outage,
    /// and not its decode queue overflowing behind the keyframe it just got (a
    /// request [`DECODE_QUEUE`] or more frames after a keyframe that answered
    /// the previous one). Call before [`KeyframeLoss::requested`].
    pub fn network_request(&self, now: Instant) -> bool {
        if self.host_changed(now).is_some() || self.host_reason || self.route_outage_active {
            return false;
        }
        let gap = self
            .last_request
            .map(|at| now.saturating_duration_since(at));
        let overflow = self.keyframe_since_request
            && self.since_keyframe >= DECODE_QUEUE
            && gap.is_some_and(|gap| gap < REPEAT);
        !overflow
    }
    /// The client could not repair a block of this frame. Returns the reason
    /// when this report slows the stream.
    pub fn unrecoverable(
        &mut self,
        frame: u32,
        last_sent: u32,
        period: Duration,
        now: Instant,
    ) -> Option<Latched> {
        if !self.enabled {
            return None;
        }
        if self.is_abandoned(frame) {
            self.ignored = Some(format!(
                "frame {frame} was not sent whole by the host (counted as lost on send)"
            ));
            return None;
        }
        if self.keyframes.contains(&Some(frame)) {
            let detail = format!(
                "the client could not rebuild keyframe {frame}; last frame sent {last_sent}; keyframes sent as {:?}",
                self.keyframes.iter().flatten().collect::<Vec<_>>()
            );
            return self.latch(
                "a keyframe arrived incomplete",
                detail,
                now,
                Some(frame),
                true,
            );
        }
        // Ordinary frames sent after the host changed the stream: bigger
        // pictures and a new decoder state, not yet a verdict on the route.
        if let Some((from, window)) = self.host_changed(now)
            && frame.wrapping_sub(from) < 1 << 31
        {
            self.ignored = Some(format!(
                "frame {frame} reported incomplete within {} ms of the host's own keyframe {from}",
                window.as_millis()
            ));
            return None;
        }
        self.count_loss(
            frame,
            last_sent,
            period,
            now,
            "three recent video frames arrived incomplete within two seconds",
            "unrecoverable frames",
            true,
        )
    }

    /// The client asked for a keyframe after losing frames. Returns the reason
    /// when this request slows the stream.
    pub fn requested(&mut self, now: Instant) -> Option<Latched> {
        // Recorded even when the guard is off: the keyframe that answers the
        // request is not the host's own (`sending_at`), and
        // [`KeyframeLoss::network_request`] tells the bitrate controller about
        // the next request from it.
        let gap = self
            .last_request
            .map(|at| now.saturating_duration_since(at));
        let repeated = self.keyframe_since_request
            && self.since_keyframe < DECODE_QUEUE
            && gap.is_some_and(|gap| gap < REPEAT);
        self.keyframe_since_request = false;
        self.request_pending = true;
        if let Some((from, window)) = self.host_changed(now) {
            // The request reacts to the host's change; the next pair of
            // requests, after the window, is the one that can show a loss.
            self.last_request = None;
            if self.enabled {
                self.ignored = Some(format!(
                    "keyframe request within {} ms of the host's own keyframe {from}",
                    window.as_millis()
                ));
            }
            return None;
        }
        if self.host_reason || self.route_outage_active {
            self.last_request = None;
            if self.enabled {
                self.ignored = Some(if self.host_reason {
                    "keyframe request while the host's own keyframe is pending".to_string()
                } else {
                    "keyframe request while the network route to the client is unavailable"
                        .to_string()
                });
            }
            return None;
        }
        self.last_request = Some(now);
        if !self.enabled || !repeated {
            return None;
        }
        if self.reports_losses {
            self.ignored = Some(format!(
                "repeated keyframe request {} ms after the first from a client that reports its own losses: its decoder asked again",
                gap.unwrap_or_default().as_millis()
            ));
            return None;
        }
        let keyframe =
            self.keyframes[(self.next + self.keyframes.len() - 1) % self.keyframes.len()];
        let detail = format!(
            "second request {} ms after the first; keyframe {keyframe:?} was sent in between, {} frames before this request",
            gap.unwrap_or_default().as_millis(),
            self.since_keyframe
        );
        // A keyframe the host's socket refused never reached the client:
        // asking again for it is the host's loss, counted on send.
        let reported = !keyframe
            .is_some_and(|frame| self.refused_keyframe == Some(frame) || self.is_abandoned(frame));
        self.latch(
            "the client asked again for the keyframe it was just sent",
            detail,
            now,
            keyframe,
            reported,
        )
    }
    fn provisional(&self) -> bool {
        self.kind.is_some_and(LatchKind::provisional)
    }
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    pub fn latched(&self) -> bool {
        self.latched.is_some()
    }
    pub fn reason(&self) -> Option<&'static str> {
        self.latched
    }
    pub fn observed_at(&self) -> Option<Instant> {
        self.observed_at
    }
    /// When client-reported evidence last made the latch sustained: the only
    /// latch the next session inherits. A provisional latch, and one only the
    /// host's socket made, has none.
    pub fn sustained_at(&self) -> Option<Instant> {
        self.sustained_at
    }
    /// A latch happened in this stream, even one that lifted since.
    pub fn ever_latched(&self) -> bool {
        self.ever_latched
    }
    pub fn kind(&self) -> Option<LatchKind> {
        self.kind
    }
    /// The pacing rate: `base` from the route policy, or after confirmed video
    /// losses at most `safe`, the Wi-Fi route's rate for this stream.
    pub fn bps(&self, base: u64, safe: u64) -> u64 {
        if self.latched() { base.min(safe) } else { base }
    }
}

mod latch;
#[cfg(test)]
mod tests;
