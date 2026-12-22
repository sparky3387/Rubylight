//! Post-loss recovery: [`ReanchorGate`] holds concealed output until a proven re-anchor, and
//! [`AuAdmission`] keeps access units that name a lost picture off the decoder.
//!
//! Adapted from Punktfunk's `reanchor.rs` (<https://github.com/punktfunk/punktfunk>, Copyright
//! (c) 2026 unom - Enrico Bühler, used under the MIT license); modified for Nightjar in 2026:
//! time is a monotonic `now_ms` as everywhere in this crate, and the recovery marks are this
//! module's own [`FrameMarks`] bits, which the caller derives from what the stream tells it.
//!
//! Hardware decoders return success on a missing reference and conceal; presenting that is the
//! grey-plate artifact. The gate holds the last good picture instead and lifts only on a real
//! IDR ([`FrameMarks::IDR`]), an honoured long-term reference anchor
//! ([`FrameMarks::RECOVERY_ANCHOR`]), an intra-refresh wave's close after a start seen since the
//! loss ([`FrameMarks::RECOVERY_CLOSE`]; the second [`FrameMarks::RECOVERY_POINT`] from a host
//! without the close bit), or a local recovery-point SEI ([`ReanchorGate::on_local_recovery`]).
//!
//! An anchor is a host claim about the client's decoder. A parser that can prove the named
//! references were concealed passes [`AnchorEvidence::ReferencesDamaged`] through
//! [`ReanchorGate::on_decoded_corroborated`]: the freeze stays up, the backstop fires on its
//! original deadline ([`REANCHOR_FREEZE_MAX_MS`]) and the client escalates to an IDR. Silence is
//! [`AnchorEvidence::Unavailable`] and changes nothing. A client jumps to live at most once per
//! [`FLUSH_COOLDOWN_MS`].
//!
//! The gate only emits intents (`true`: ask for a keyframe through the caller's own throttle);
//! it never touches the wire. A client that never sets a mark bit sees the gate lift on IDRs
//! alone, which is the stock Moonlight behaviour.

/// Recovery facts about one access unit, as `u32` bits the caller sets from the stream.
pub struct FrameMarks;

impl FrameMarks {
    /// A keyframe: decodable from nothing.
    pub const IDR: u32 = 1 << 0;
    /// An intra-refresh wave boundary (its start; on a host without [`Self::RECOVERY_CLOSE`]
    /// both ends look alike).
    pub const RECOVERY_POINT: u32 = 1 << 1;
    /// The close of an intra-refresh wave: every region has been refreshed since its start.
    pub const RECOVERY_CLOSE: u32 = 1 << 2;
    /// A repair that predicts only from a reference the client holds (a long-term reference
    /// recovery frame after an invalidation).
    pub const RECOVERY_ANCHOR: u32 = 1 << 3;
}

/// Consecutive no-output access units that force a keyframe request. 3 is about 50 ms at 60 Hz:
/// it skips a one-frame decoder hiccup and still recovers a lost first IDR before the picture
/// stays dark.
pub const NO_OUTPUT_KEYFRAME_STREAK: u32 = 3;

/// Longest the freeze waits for a re-anchor before [`ReanchorGate::poll`] asks again. The
/// deadline never presents the concealed picture: it asks again and keeps holding.
pub const REANCHOR_FREEZE_MAX_MS: u64 = 500;

/// Minimum spacing between a client's jump-to-live events: a bottleneck that rebuilds the
/// queue at once then degrades to a periodic skip instead of a keyframe storm.
pub const FLUSH_COOLDOWN_MS: u64 = 2_000;

/// Keyframe re-ask spacing while no video has arrived at all. 2600 ms, not 2000, so a host can
/// tell this from [`FLUSH_COOLDOWN_MS`]'s cadence.
pub const NO_VIDEO_RETRY_MS: u64 = 2_600;

/// Intra-refresh [`FrameMarks::RECOVERY_POINT`]s since the latest loss before the freeze lifts
/// without an IDR, on a host that marks both ends of a wave alike. Two, not one: the first
/// boundary after a loss may be the close of a wave that began before it.
pub const REANCHOR_MARKS_TO_LIFT: u32 = 2;

/// Extra freeze time each live recovery mark buys. Longer than one intra-refresh wave (about
/// half a second) so a healing stream is not pre-empted by the backstop.
pub const RECOVERY_MARK_PATIENCE_MS: u64 = 1_500;

/// How long a gap arm's expected `frames_dropped` climb stays pre-credited in
/// [`ReanchorGate::poll`]: the reassembler books the same loss later, and without the credit a
/// fast anchor lift between the two signals re-freezes a healed stream.
pub const DROP_CREDIT_WINDOW_MS: u64 = 1_000;

/// Fold one decoded frame: an IDR or honoured anchor lifts at once. With a host that marks the
/// close, `marks` counts wave starts since the arm and the first close after one lifts;
/// otherwise [`REANCHOR_MARKS_TO_LIFT`] marks must accumulate. Returns `(lift, marks)`.
fn reanchor_after_frame(
    is_keyframe: bool,
    has_anchor: bool,
    has_mark: bool,
    has_close: bool,
    close_aware: bool,
    marks: u32,
) -> (bool, u32) {
    let (marks, swept) = if close_aware {
        if has_close {
            (marks, marks >= 1)
        } else if has_mark {
            (marks.saturating_add(1), false)
        } else {
            (marks, false)
        }
    } else {
        let marks = if has_mark {
            marks.saturating_add(1)
        } else {
            marks
        };
        (marks, marks >= REANCHOR_MARKS_TO_LIFT)
    };
    if is_keyframe || has_anchor || swept {
        (true, 0)
    } else {
        (false, marks)
    }
}

/// A local bitstream parser's view of intra-refresh recovery on one frame. Two facts, not one
/// verdict: a recovery-point SEI promises a correct picture later for a decoder that lost
/// references *before* it, and nothing for a loss *after* it. Lanes without a parser pass
/// [`LocalRecovery::NONE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LocalRecovery {
    /// This access unit carried a recovery-point SEI: a heal starts here.
    pub sei_here: bool,
    /// This frame is the picture a previously seen SEI named: the heal completed.
    pub is_recovery_point: bool,
}

impl LocalRecovery {
    pub const NONE: LocalRecovery = LocalRecovery {
        sei_here: false,
        is_recovery_point: false,
    };
}

/// What a local parser can say about an anchor on this frame. The host tracks whether the
/// client *received* a reference, not whether it *decoded* it from a complete chain. Only
/// [`Self::ReferencesDamaged`] changes behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnchorEvidence {
    /// No local parser: the host's claim stands.
    #[default]
    Unavailable,
    /// Predicts only from pictures decoded from a complete reference chain.
    ReferencesClean,
    /// Predicts from a concealed picture, so the anchor must not lift.
    ReferencesDamaged,
}

impl AnchorEvidence {
    fn honours_anchor(self) -> bool {
        !matches!(self, AnchorEvidence::ReferencesDamaged)
    }
}

/// Whether this decoded frame may reach the presenter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateVerdict {
    /// Show it: not frozen, or this frame is the re-anchor that lifts.
    Present,
    /// Withhold: post-loss concealment; keep the last good picture.
    Hold,
}

/// The shared post-loss freeze. A client feeds an arm (loss), each decoded frame
/// ([`Self::on_decoded`]), each access unit without output ([`Self::on_no_output`]) and a
/// periodic [`Self::poll`].
#[derive(Debug, Clone)]
pub struct ReanchorGate {
    awaiting: bool,
    /// Recovery marks since the latest arm: wave starts once the host marks closes, else
    /// every mark. Zeroed on every arm.
    marks: u32,
    /// The host sets [`FrameMarks::RECOVERY_CLOSE`]; latched by the first one seen.
    close_marks: bool,
    /// When [`Self::poll`] asks again while still holding; `None` when not frozen.
    deadline_ms: Option<u64>,
    no_output_streak: u32,
    last_dropped: u64,
    /// A recovery-point SEI observed since the latest arm.
    local_sei_since_arm: bool,
    /// Times the freeze has armed, never reset.
    arms: u64,
    /// The latest lift came from an intra-refresh heal: damaged evidence is not held against
    /// that frame or the one after it.
    mark_lift: bool,
    mark_lift_grace: u8,
    /// `frames_dropped` climb still expected from gap arms.
    drop_credit: u64,
    drop_credit_expiry_ms: Option<u64>,
}

impl ReanchorGate {
    /// Seed `frames_dropped` so the first [`Self::poll`] does not read the baseline as a loss.
    pub fn new(frames_dropped: u64) -> Self {
        ReanchorGate {
            awaiting: false,
            marks: 0,
            close_marks: false,
            deadline_ms: None,
            no_output_streak: 0,
            last_dropped: frames_dropped,
            local_sei_since_arm: false,
            arms: 0,
            mark_lift: false,
            mark_lift_grace: 0,
            drop_credit: 0,
            drop_credit_expiry_ms: None,
        }
    }

    /// The client held a keyframe ask back: ask again by `at_ms` instead, unless a wave mark
    /// since the arm says the picture is healing.
    pub fn hasten(&mut self, at_ms: u64) {
        if self.awaiting && self.marks == 0 {
            self.deadline_ms = Some(self.deadline_ms.map_or(at_ms, |d| d.min(at_ms)));
        }
    }

    /// A keyframe request already went out. Allow time for its response without
    /// counting another loss or shortening a recovery wave's longer deadline.
    pub fn keyframe_requested(&mut self, now_ms: u64) {
        if let Some(deadline) = &mut self.deadline_ms {
            *deadline = (*deadline).max(now_ms.saturating_add(REANCHOR_FREEZE_MAX_MS));
        }
    }

    /// Monotonic arm count. The overdue backstop asks again without arming and does not move it.
    pub fn arms(&self) -> u64 {
        self.arms
    }

    /// Arm the freeze: zero the marks and (re)set the backstop. A second loss mid-freeze zeroes
    /// the marks again and pushes the deadline.
    pub fn arm(&mut self, now_ms: u64) {
        self.awaiting = true;
        self.marks = 0;
        self.arms = self.arms.saturating_add(1);
        // A wave already in flight still references the picture just lost.
        self.local_sei_since_arm = false;
        self.mark_lift = false;
        self.mark_lift_grace = 0;
        self.deadline_ms = Some(now_ms + REANCHOR_FREEZE_MAX_MS);
    }

    /// [`Self::arm`] for a frame-index gap of known width: pre-credits that many
    /// `frames_dropped` so the reassembler's later climb is not a second loss.
    pub fn arm_expecting_drops(&mut self, now_ms: u64, expected_drops: u64) {
        self.arm(now_ms);
        self.drop_credit = self.drop_credit.saturating_add(expected_drops);
        self.drop_credit_expiry_ms = Some(now_ms + DROP_CREDIT_WINDOW_MS);
    }

    /// Fold a local recovery-point observation before [`Self::on_decoded`]. True when it
    /// lifted: only an SEI seen at or after the arm is trusted, and it is spent by the lift.
    pub fn on_local_recovery(&mut self, obs: LocalRecovery) -> bool {
        if obs.sei_here {
            self.local_sei_since_arm = true;
        }
        if !(obs.is_recovery_point && self.local_sei_since_arm && self.awaiting) {
            return false;
        }
        self.awaiting = false;
        self.deadline_ms = None;
        self.marks = 0;
        self.mark_lift = true;
        self.mark_lift_grace = 1;
        self.local_sei_since_arm = false;
        true
    }

    /// Fold one decoded frame. `decoder_keyframe` is the decoder's own IDR flag, `false` where
    /// it has none. Believes an anchor on sight; parsers call
    /// [`Self::on_decoded_corroborated`] instead.
    pub fn on_decoded(&mut self, marks: u32, decoder_keyframe: bool, now_ms: u64) -> GateVerdict {
        self.on_decoded_corroborated(marks, decoder_keyframe, AnchorEvidence::Unavailable, now_ms)
    }

    /// [`Self::on_decoded`] when the client's own parser knows whether this picture predicts
    /// from a complete reference chain. [`AnchorEvidence::ReferencesDamaged`] withholds an
    /// anchor lift and holds the frame itself, arming the freeze if nothing else had. A real
    /// IDR predicts from nothing and still lifts. A lift by wave marks suspends the rule for
    /// that frame and the next.
    pub fn on_decoded_corroborated(
        &mut self,
        marks: u32,
        decoder_keyframe: bool,
        evidence: AnchorEvidence,
        now_ms: u64,
    ) -> GateVerdict {
        self.no_output_streak = 0;
        let grace = std::mem::take(&mut self.mark_lift_grace) > 0;
        let is_keyframe = decoder_keyframe || marks & FrameMarks::IDR != 0;
        let has_anchor = marks & FrameMarks::RECOVERY_ANCHOR != 0 && evidence.honours_anchor();
        let has_close = marks & FrameMarks::RECOVERY_CLOSE != 0;
        let has_mark = marks & FrameMarks::RECOVERY_POINT != 0 || has_close;
        self.close_marks |= has_close;
        if has_mark && self.awaiting {
            self.deadline_ms = Some(now_ms + RECOVERY_MARK_PATIENCE_MS);
        }
        let (lift, count) = reanchor_after_frame(
            is_keyframe,
            has_anchor,
            has_mark,
            has_close,
            self.close_marks,
            self.marks,
        );
        self.marks = count;
        if lift {
            self.awaiting = false;
            self.deadline_ms = None;
            self.mark_lift = !is_keyframe && !has_anchor;
            self.mark_lift_grace = u8::from(self.mark_lift);
        }
        let suspended = (lift && self.mark_lift) || grace;
        if evidence == AnchorEvidence::ReferencesDamaged && !suspended {
            if !self.awaiting {
                self.arm(now_ms);
            }
            return GateVerdict::Hold;
        }
        if self.awaiting {
            GateVerdict::Hold
        } else {
            GateVerdict::Present
        }
    }

    /// One received access unit produced no decoded frame. True when the streak trips: the
    /// freeze arms and the client should ask for a keyframe.
    pub fn on_no_output(&mut self, now_ms: u64) -> bool {
        self.no_output_streak += 1;
        if self.no_output_streak >= NO_OUTPUT_KEYFRAME_STREAK {
            self.arm(now_ms);
            self.no_output_streak = 0;
            true
        } else {
            false
        }
    }

    /// Fold `frames_dropped` and the overdue backstop. True means ask for a keyframe: a climb
    /// beyond the gap-arm credit when not already holding is a fresh loss (arm), or the freeze has
    /// held [`REANCHOR_FREEZE_MAX_MS`] without a re-anchor (ask again and keep holding).
    pub fn poll(&mut self, frames_dropped: u64, now_ms: u64) -> bool {
        let mut want_keyframe = false;
        if frames_dropped > self.last_dropped {
            let climb = frames_dropped - self.last_dropped;
            self.last_dropped = frames_dropped;
            if self.drop_credit_expiry_ms.is_some_and(|e| now_ms >= e) {
                self.drop_credit = 0;
                self.drop_credit_expiry_ms = None;
            }
            let credited = climb.min(self.drop_credit);
            self.drop_credit -= credited;
            if self.drop_credit == 0 {
                self.drop_credit_expiry_ms = None;
            }
            if climb > credited {
                if !self.awaiting {
                    self.arm(now_ms);
                    want_keyframe = true;
                } else {
                    // A fresh loss mid-freeze invalidates in-flight recovery waves without
                    // pushing out the overdue backstop deadline.
                    self.marks = 0;
                    self.local_sei_since_arm = false;
                }
            }
        }
        if self.awaiting && self.deadline_ms.is_some_and(|d| now_ms >= d) {
            self.keyframe_requested(now_ms);
            want_keyframe = true;
        }
        want_keyframe
    }

    pub fn is_holding(&self) -> bool {
        self.awaiting
    }

    /// The latest lift came from intra-refresh marks, not an IDR or an anchor.
    pub fn lifted_by_marks(&self) -> bool {
        !self.awaiting && self.mark_lift
    }
}

/// How a decoder treats an access unit that references a picture it does not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderClass {
    /// Refuses every later inter frame, a clean anchor included, until a keyframe.
    Strict,
    /// Conceals and carries on; the gate hides the result.
    Lenient,
}

/// A codec concealer's verdict on one access unit, on a lane that has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Concealment {
    /// Every reference names a picture the decoder holds.
    Decodable,
    /// Nothing can stand in: withhold it and ask for a keyframe.
    Unrecoverable,
}

/// What ended an [`AuAdmission`] episode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resume {
    Idr,
    Anchor,
    /// An intra-refresh wave's start, on a lenient decoder.
    WaveStart,
    /// The concealer's `Decodable`.
    Concealed,
}

/// One finished stretch of withheld access units, for the caller's log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Episode {
    /// Index of the first withheld access unit.
    pub first: u32,
    pub withheld: u32,
    pub by: Resume,
}

/// [`AuAdmission::note`]'s verdict on one access unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Admission {
    /// Keep this access unit off the decoder.
    pub withhold: bool,
    /// Ask for a keyframe. The caller throttles.
    pub ask_keyframe: bool,
    /// This access unit ended a stretch that withheld at least one.
    pub ended: Option<Episode>,
}

/// The receiver half of reactive recovery: an access unit reaches the decoder only when every
/// picture it references was decoded. After an index gap each one until the host's IDR or
/// anchor names the lost picture; a wave start also ends the stretch on a lenient decoder,
/// while a strict one keeps withholding and asks for a keyframe. One per elementary stream,
/// fed every access unit in receive order. A withheld one is never folded into
/// [`ReanchorGate`], whose backstop ends a stretch whose anchor was lost.
#[derive(Debug, Clone, Default)]
pub struct AuAdmission {
    withholding: bool,
    /// A wave start arrived while a strict decoder was withheld from.
    mark_seen: bool,
    first: u32,
    withheld: u32,
}

impl AuAdmission {
    /// Fold one access unit: its `index`, the index `gap` ahead of it (0 for none), its
    /// [`FrameMarks`], the decoder's `class`, and the concealer's `verdict` where there is one.
    pub fn note(
        &mut self,
        index: u32,
        gap: u32,
        marks: u32,
        class: DecoderClass,
        verdict: Option<Concealment>,
    ) -> Admission {
        match verdict {
            Some(Concealment::Decodable) => {
                return Admission {
                    ended: self.resume(Resume::Concealed),
                    ..Admission::default()
                };
            }
            Some(Concealment::Unrecoverable) => {
                return Admission {
                    withhold: true,
                    ask_keyframe: true,
                    ended: None,
                };
            }
            None => {}
        }
        if gap > 0 {
            if !self.withholding {
                self.first = index;
                self.withheld = 0;
            }
            self.withholding = true;
            self.mark_seen = false;
        }
        if !self.withholding {
            return Admission::default();
        }
        let wave_start = marks & FrameMarks::RECOVERY_POINT != 0;
        let by = if marks & FrameMarks::IDR != 0 {
            Some(Resume::Idr)
        } else if marks & FrameMarks::RECOVERY_ANCHOR != 0 {
            Some(Resume::Anchor)
        } else if wave_start && class == DecoderClass::Lenient {
            Some(Resume::WaveStart)
        } else {
            None
        };
        if let Some(by) = by {
            return Admission {
                ended: self.resume(by),
                ..Admission::default()
            };
        }
        self.mark_seen |= wave_start;
        self.withheld += 1;
        Admission {
            withhold: true,
            ask_keyframe: self.mark_seen,
            ended: None,
        }
    }

    fn resume(&mut self, by: Resume) -> Option<Episode> {
        let was = std::mem::take(&mut self.withholding);
        self.mark_seen = false;
        (was && self.withheld > 0).then_some(Episode {
            first: self.first,
            withheld: self.withheld,
            by,
        })
    }
}

#[cfg(test)]
mod tests;
