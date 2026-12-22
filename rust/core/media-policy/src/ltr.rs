//! Long-term reference recovery, using Moonlight's one-based wire frame indexes.
//!
//! [`AckedRefs`] and the acknowledged-slot preference in [`References::invalidate`] adapt
//! Punktfunk's loss-triggered acked-reference model (`PUNKTFUNK_ACKED_REFS`,
//! <https://github.com/punktfunk/punktfunk>, Copyright (c) 2026 unom - Enrico Bühler, used under
//! the MIT license); modified for Rubylight in 2026.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// `SS_LTR_FRAME_ACK`: a client confirms it decoded a long-term reference frame, the
/// frame's wire index as a little-endian `u32` (Sunshine's control message, which Nightjar
/// sends for every frame whose video header carries [`EXTRA_FLAG_LTR_FRAME`]).
pub const LTR_FRAME_ACK_MESSAGE_TYPE: u16 = 0x0350;
/// `NV_VIDEO_PACKET_EXTRA_FLAG_LTR_FRAME`, the video packet header's `extra_flags` bit that
/// asks the client to acknowledge this frame ([`LTR_FRAME_ACK_MESSAGE_TYPE`]).
pub const EXTRA_FLAG_LTR_FRAME: u8 = 0x1;
/// How long acknowledged references stay preferred after the last loss: a link that has been
/// clean this long repairs from the newest reference again, as Punktfunk's `LOSS_MODE_HOLD`.
pub const ACKED_HOLD: Duration = Duration::from_secs(10);
/// Acknowledged frames kept for the encoder between two repairs, newest last.
const CONFIRMED_CAP: usize = 16;

/// The client's confirmations of long-term reference frames, and whether the link has lost
/// recently enough for a repair to prefer them.
///
/// The host only knows a client *received* the packets of a frame it marked; a reference
/// that arrived during a burst can still have been concealed. While engaged (loss within
/// [`ACKED_HOLD`]) a repair anchors on a frame the client confirmed it decoded, when one is
/// old enough, and otherwise falls back to the newest reference as before. On a clean link
/// nothing is asked of the client and the repair path is unchanged.
///
/// Wiring: the control thread calls [`Self::on_ack`] for each 0x0350 and [`Self::on_loss`]
/// for each reference invalidation; the encode thread takes [`Self::for_repair`] when it
/// plans a repair and hands it to [`References::acknowledge_all`]. The packetizer sets
/// [`Self::extra_flags`] on a frame the encoder marked as a long-term reference, so a client
/// that opted into `rlLtrAck=1` acknowledges it with `0x0350`.
#[derive(Clone, Debug, Default)]
pub struct AckedRefs {
    loss_at: Option<Instant>,
    confirmed: VecDeque<u64>,
    newest: u64,
    acks: u64,
    refused: u64,
}

/// What [`AckedRefs::for_repair`] hands the encoder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Repair {
    /// Loss within [`ACKED_HOLD`]: prefer a confirmed anchor.
    pub engaged: bool,
    /// Frames the client confirmed since the last repair, oldest first.
    pub confirmed: Vec<u64>,
}

impl AckedRefs {
    /// The link lost a frame (a reference invalidation or keyframe request for loss).
    pub fn on_loss(&mut self, now: Instant) {
        self.loss_at = Some(now);
    }

    /// Whether a repair now should prefer a confirmed anchor.
    pub fn engaged(&self, now: Instant) -> bool {
        self.loss_at
            .is_some_and(|at| now.saturating_duration_since(at) < ACKED_HOLD)
    }

    /// One 0x0350 payload. Returns whether it was a new confirmation: a short payload, frame
    /// 0 and a repeat of the newest one confirmed are refused.
    pub fn on_ack_payload(&mut self, payload: &[u8]) -> bool {
        let Some(bytes) = payload.get(..4) else {
            self.refused += 1;
            return false;
        };
        self.on_ack(u32::from_le_bytes(bytes.try_into().unwrap()))
    }

    /// The client confirmed it decoded wire frame `frame`. The control stream is reliable and
    /// ordered, so a frame below the newest one means the wire counter restarted (a rebuilt
    /// stream): what was confirmed before names other pictures and is forgotten.
    pub fn on_ack(&mut self, frame: u32) -> bool {
        let frame = u64::from(frame);
        if frame == 0 || frame == self.newest {
            self.refused += 1;
            return false;
        }
        if frame < self.newest {
            self.confirmed.clear();
        }
        self.newest = frame;
        self.acks += 1;
        if self.confirmed.len() >= CONFIRMED_CAP {
            self.confirmed.pop_front();
        }
        self.confirmed.push_back(frame);
        true
    }

    /// The video header's `extra_flags` for a frame: [`EXTRA_FLAG_LTR_FRAME`] on a frame the
    /// encoder marked as a long-term reference while engaged, so the client confirms it.
    pub fn extra_flags(&self, long_term_mark: bool, now: Instant) -> u8 {
        if long_term_mark && self.engaged(now) {
            EXTRA_FLAG_LTR_FRAME
        } else {
            0
        }
    }

    /// Whether repairs prefer confirmed anchors now, and the confirmations since the last call.
    pub fn for_repair(&mut self, now: Instant) -> Repair {
        Repair {
            engaged: self.engaged(now),
            confirmed: self.confirmed.drain(..).collect(),
        }
    }

    /// Newest wire frame index confirmed by the client (`0` if none yet).
    pub fn newest(&self) -> u64 {
        self.newest
    }

    /// Confirmations accepted and refused over the stream, for the log.
    pub fn counts(&self) -> (u64, u64) {
        (self.acks, self.refused)
    }
}

/// The picture counter a decoder that never saw the lost frames has to infer
/// from the low bits the recovery frame carries, which bounds how long after
/// the last frame the client showed a long-term reference can still repair it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Counter {
    /// Every frame header carries its order hint and names its references
    /// by slot (AV1), or the host renumbers H.264's frame_num past the frames
    /// the client skipped (`bitstream::FrameNumbers`): no bound.
    #[default]
    Explicit,
    /// HEVC slices carry the POC's low bits, [`ORDER_WINDOW`] doubled once
    /// the host widens AMF's four (`bitstream::PictureOrder`). A decoder takes
    /// the value nearest its previous picture, so beyond half of them it
    /// derives a POC too low and the long-term reference names a picture it
    /// never had ("Could not find ref with POC -16").
    ///
    /// [`ORDER_WINDOW`]: crate::bitstream::ORDER_WINDOW
    PictureOrder,
}
impl Counter {
    pub fn for_codec(codec: u8) -> Self {
        match codec {
            1 => Self::PictureOrder,
            _ => Self::Explicit,
        }
    }
    /// Whether a decoder whose last picture is wire frame `shown` still
    /// derives the order of wire frame `recovery`.
    pub fn follows(self, shown: u64, recovery: u64) -> bool {
        match self {
            Self::Explicit => true,
            Self::PictureOrder => recovery.saturating_sub(shown) <= crate::bitstream::ORDER_WINDOW,
        }
    }
}
/// Repairs since the IDR whose skipped frames are remembered: a loss whose
/// last shown frame is older gets a keyframe.
const REPAIRS: usize = 64;
/// Normal spacing (in frames) between long-term reference slot marks.
const DEFAULT_MARK_EVERY: u64 = 4;
/// Upper bound on adaptive LTR mark spacing when ACKs lag at high frame rates.
const MAX_MARK_EVERY: u64 = 32;
/// Maximum frames after an IDR before forcing a fresh HEVC keyframe.
///
/// Some hardware decoders (e.g., LG webOS NDL DirectMedia) wrap or store
/// `PicOrderCntVal` in signed 16 bits (`32,767`), freezing playback at `2^15`
/// frames after the last IDR (`Rubylight#213`). Rolling over at `30,000` frames
/// (~8.3 min at 60 fps, ~4.2 min at 120 fps) resets POC to 0 with ample margin
/// and negligible bitrate overhead, whether or not long-term references are
/// active.
pub const HEVC_POC_ROLLOVER_FRAMES: u64 = 30_000;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub mark: Option<usize>,
    pub reference: Option<usize>,
    pub after_invalidation: bool,
    /// Frames since the IDR the client never decoded, as of this one: what
    /// `bitstream::RepairHeaders` renumbers H.264 by.
    pub skipped: u64,
    reset: bool,
    next: usize,
}
#[derive(Default)]
pub struct References {
    slots: Vec<Option<u64>>,
    next: usize,
    /// The repair's slot, the first frame the client hasn't decoded since,
    /// and the frames it had skipped before that one.
    pending: Option<(usize, u64, u64)>,
    submitted: u64,
    last_idr: u64,
    recovered: u64,
    recovered_from: u64,
    counter: Counter,
    /// Frames skipped from each repair on, oldest first, after `skipped_base`:
    /// the frame the history starts at and the count until the first entry.
    skipped: VecDeque<(u64, u64)>,
    skipped_base: (u64, u64),
    /// The last keyframe's bytes and a running mean of the other frames',
    /// which weigh a repair against a keyframe.
    keyframe_bytes: u64,
    inter_bytes: u64,
    whatever_it_costs: bool,
    /// Per slot: the client confirmed decoding the frame it holds ([`AckedRefs`]).
    acked: Vec<bool>,
    /// Repairs anchor on a confirmed slot when one is old enough ([`Self::acknowledge_all`]).
    prefer_acked: bool,
    /// Adaptive mark interval while `prefer_acked` is active so rotating slots outlive RTT ACKs.
    mark_every: u64,
}
impl References {
    pub fn new(count: usize, counter: Counter) -> Self {
        let count = count.min(4);
        Self {
            slots: vec![None; count],
            acked: vec![false; count],
            counter,
            ..Default::default()
        }
    }
    pub fn enabled(&self) -> bool {
        !self.slots.is_empty()
    }
    pub fn invalidation_pending(&self) -> bool {
        self.pending.is_some()
    }
    pub fn set_counter(&mut self, counter: Counter) {
        self.counter = counter;
    }
    /// Whether `frame` should force a fresh keyframe to reset HEVC
    /// `PicOrderCntVal` before signed 16-bit rollover (`2^15`).
    ///
    /// Returns `false` for codecs whose counter does not depend on HEVC POC
    /// ([`Counter::Explicit`]), or before the first IDR has been accepted.
    pub fn needs_idr_rollover(&self, frame: u64) -> bool {
        self.counter == Counter::PictureOrder
            && self.last_idr > 0
            && frame.saturating_sub(self.last_idr) >= HEVC_POC_ROLLOVER_FRAMES
    }
    pub fn disable(&mut self) {
        let counter = self.counter;
        *self = Self {
            counter,
            ..Self::default()
        };
    }
    /// What [`Self::plan`] makes of a keyframe once [`Self::disable`]d, known
    /// before: a re-encode submits it and disables the references only once
    /// the encoder has accepted it.
    pub fn disabled_keyframe_plan() -> Plan {
        Self::default().plan(0, true)
    }
    /// Repairs whatever a decoder can still order, even where a keyframe
    /// would be smaller: for measuring what [`Self::invalidate`] weighs.
    pub fn repair_whatever_it_costs(&mut self) {
        self.whatever_it_costs = true;
    }
    /// The client confirmed decoding wire frame `frame` (0x0350). True when a slot still holds
    /// it; a confirmation of a frame since replaced is dropped.
    pub fn acknowledge(&mut self, frame: u64) -> bool {
        let Some(slot) = self.slots.iter().position(|held| *held == Some(frame)) else {
            if self.prefer_acked
                && self.slots.len() > 2
                && frame > self.last_idr
                && frame > self.recovered
                && self.submitted > frame
            {
                let age = self.submitted - frame;
                let rotating = (self.slots.len() - 1) as u64;
                let needed = age
                    .saturating_add(1)
                    .div_ceil(rotating)
                    .next_multiple_of(DEFAULT_MARK_EVERY)
                    .clamp(DEFAULT_MARK_EVERY, MAX_MARK_EVERY);
                self.mark_every = self.mark_every.max(needed);
            }
            return false;
        };
        self.acked[slot] = true;
        if slot > 0 && self.mark_every > DEFAULT_MARK_EVERY {
            let age = self.submitted.saturating_sub(frame);
            if age < self.mark_every / 2 {
                self.mark_every = (self.mark_every / 2).max(DEFAULT_MARK_EVERY);
            }
        }
        true
    }
    /// Hands over [`AckedRefs::for_repair`]: the confirmations since the last repair, and
    /// whether repairs prefer a confirmed anchor (loss within [`ACKED_HOLD`]).
    pub fn acknowledge_all(&mut self, repair: &Repair) {
        self.prefer_acked = repair.engaged;
        if !self.prefer_acked {
            self.mark_every = DEFAULT_MARK_EVERY;
        }
        for frame in &repair.confirmed {
            self.acknowledge(*frame);
        }
    }
    /// Whether the slot holding `frame` is confirmed; for tests and logs.
    pub fn acknowledged(&self, frame: u64) -> bool {
        self.slots
            .iter()
            .zip(&self.acked)
            .any(|(held, acked)| *held == Some(frame) && *acked)
    }
    fn set_slot(&mut self, slot: usize, frame: Option<u64>) {
        self.slots[slot] = frame;
        self.acked[slot] = false;
    }
    /// The size of each encoded frame, in order.
    pub fn encoded(&mut self, idr: bool, bytes: usize) {
        let bytes = bytes as u64;
        if idr {
            self.keyframe_bytes = bytes;
        } else if self.inter_bytes == 0 {
            self.inter_bytes = bytes;
        } else {
            self.inter_bytes = self.inter_bytes - self.inter_bytes / 8 + bytes / 8;
        }
    }
    fn skipped_now(&self) -> u64 {
        self.skipped
            .back()
            .map_or(self.skipped_base.1, |&(_, skipped)| skipped)
    }
    /// The frames skipped before the client decoded wire frame `frame`,
    /// unless that is older than the history kept.
    fn skipped_at(&self, frame: u64) -> Option<u64> {
        if frame < self.skipped_base.0 {
            return None;
        }
        Some(
            self.skipped
                .iter()
                .rev()
                .find(|(from, _)| *from <= frame)
                .map_or(self.skipped_base.1, |&(_, skipped)| skipped),
        )
    }
    fn mark_every(&self) -> u64 {
        self.mark_every.max(DEFAULT_MARK_EVERY)
    }
    fn worth_repair(&self, anchor: u64, recovery: u64) -> bool {
        self.whatever_it_costs
            || self.keyframe_bytes == 0
            || self
                .inter_bytes
                .saturating_mul(recovery.saturating_sub(anchor))
                < self.keyframe_bytes
    }
    /// While `prefer_acked` is active and multiple rotating slots exist, preserve the newest
    /// confirmed rotating slot as long as it remains cheaper to repair from than a keyframe.
    fn protected_slot(&self, recovery: u64) -> Option<usize> {
        if !self.prefer_acked || self.slots.len() <= 2 {
            return None;
        }
        self.slots
            .iter()
            .zip(&self.acked)
            .enumerate()
            .skip(1)
            .filter_map(|(slot, (frame, acked))| {
                (*acked)
                    .then_some(*frame)
                    .flatten()
                    .filter(|&f| self.worth_repair(f, recovery))
                    .map(|f| (slot, f))
            })
            .max_by_key(|(_, f)| *f)
            .map(|(slot, _)| slot)
    }
    fn next_slot(&self, slot: usize) -> usize {
        if self.slots.len() <= 1 {
            0
        } else if slot + 1 >= self.slots.len() {
            1
        } else {
            slot + 1
        }
    }
    pub fn plan(&self, frame: u64, idr: bool) -> Plan {
        let mut plan = Plan {
            mark: None,
            reference: None,
            after_invalidation: false,
            skipped: if idr { 0 } else { self.skipped_now() },
            reset: idr,
            next: self.next,
        };
        if !self.enabled() {
            return plan;
        }
        if idr {
            plan.mark = Some(0);
            plan.next = usize::from(self.slots.len() > 1);
        } else if let Some((reference, first, skipped)) = self.pending {
            plan.reference = Some(reference);
            plan.after_invalidation = true;
            plan.skipped = skipped + frame.saturating_sub(first);
            plan.reset = true;
            if self.slots.len() > 1 && plan.next == reference {
                plan.next = self.next_slot(reference);
            }
        } else if frame.is_multiple_of(self.mark_every()) {
            let mut mark = self.next;
            if self.protected_slot(frame.saturating_add(1)) == Some(mark) {
                mark = self.next_slot(mark);
            }
            plan.mark = Some(mark);
            plan.next = self.next_slot(mark);
        }
        plan
    }
    /// Commit only once the codec has accepted the input, including when it
    /// applied back pressure before accepting the same frame.
    pub fn accepted(&mut self, frame: u64, plan: &Plan) {
        // Disabled since this was planned (output polled while the input waited showed
        // headers the repair cannot rewrite): no slot or repair the plan names is left.
        let disabled;
        let plan = if self.enabled() {
            plan
        } else {
            disabled = Plan {
                mark: None,
                reference: None,
                after_invalidation: false,
                reset: plan.reset && !plan.after_invalidation,
                next: 0,
                ..*plan
            };
            &disabled
        };
        if plan.reset {
            self.recovered = frame;
            self.recovered_from = if plan.after_invalidation {
                self.skipped.push_back((frame, plan.skipped));
                if self.skipped.len() > REPAIRS {
                    self.skipped_base = self.skipped.pop_front().unwrap();
                }
                self.pending.unwrap().1
            } else {
                self.last_idr = frame;
                self.skipped.clear();
                self.skipped_base = (frame, 0);
                1
            };
            for slot in 0..self.slots.len() {
                if Some(slot) != plan.reference {
                    self.set_slot(slot, None);
                }
            }
            self.pending = None;
        }
        if let Some(slot) = plan.mark {
            self.set_slot(slot, Some(frame));
        }
        self.next = plan.next;
        self.submitted = frame;
    }
    /// Plans the next submission, `submitted + 1`, as a repair of the lost
    /// frames `first..=last`. False asks for a keyframe instead.
    pub fn invalidate(&mut self, first: u64, last: u64) -> bool {
        if first == 0 || first > last || first > self.submitted {
            self.pending = None;
            return false;
        }
        // Feedback can still be in flight when an IDR or LTR repair is sent.
        // A range that includes that repair must recover again.
        if last < self.last_idr || (first >= self.recovered_from && last < self.recovered) {
            return true;
        }
        // A client drops every frame from a loss to its repair: if it lost
        // the repair too, or one is already planned, it still has nothing
        // newer than the frame before the first loss.
        let mut first = first;
        if first >= self.recovered_from && first <= self.recovered {
            first = self.recovered_from;
        }
        if let Some((_, pending, _)) = self.pending {
            first = first.min(pending);
        }
        let recovery = self.submitted.saturating_add(1);
        if !self.counter.follows(first - 1, recovery) {
            if self.enabled() {
                tracing::info!(
                    first,
                    last,
                    recovery,
                    counter = ?self.counter,
                    "reference invalidation answered with a keyframe: the client's decoder cannot order a recovery frame this long after the last frame it showed"
                );
            }
            self.pending = None;
            return false;
        }
        let newest_before = |acked_only: bool| {
            self.slots
                .iter()
                .zip(&self.acked)
                .enumerate()
                .filter_map(|(slot, (frame, acked))| {
                    frame
                        .filter(|&frame| {
                            frame < first
                                && (!acked_only || (*acked && self.worth_repair(frame, recovery)))
                        })
                        .map(|frame| (slot, frame))
                })
                .max_by_key(|(_, frame)| *frame)
        };
        // After recent loss a reference the client only received may have been concealed:
        // anchor on an affordable one it confirmed decoding, when one is old enough, else
        // fall back to the newest slot before the loss (never trapping on an ancient Slot 0).
        let reference = if self.prefer_acked {
            newest_before(true).or_else(|| newest_before(false))
        } else {
            newest_before(false)
        };
        let Some((reference, anchor)) = reference else {
            if self.enabled() {
                tracing::info!(
                    first,
                    last,
                    "reference invalidation answered with a keyframe: no long-term reference is older than the lost frames"
                );
            }
            self.pending = None;
            return false;
        };
        let Some(skipped) = self.skipped_at(first - 1) else {
            tracing::info!(
                first,
                last,
                "reference invalidation answered with a keyframe: the client's last frame is older than the repairs the host remembers"
            );
            self.pending = None;
            return false;
        };
        // Each frame since the anchor has changed the picture about as much
        // as an inter frame codes: a repair from further back than a
        // keyframe's worth of them is the larger frame.
        if !self.worth_repair(anchor, recovery) {
            let age = recovery - anchor;
            let estimate = self.inter_bytes.saturating_mul(age);
            tracing::info!(
                first,
                last,
                age,
                estimate,
                keyframe_bytes = self.keyframe_bytes,
                "reference invalidation answered with a keyframe: a repair from a long-term reference this old would be the larger frame"
            );
            self.pending = None;
            return false;
        }
        let newest = last.max(self.submitted);
        for slot in 0..self.slots.len() {
            if self.slots[slot].is_some_and(|frame| frame >= first && frame <= newest) {
                self.set_slot(slot, None);
            }
        }
        self.pending = Some((reference, first, skipped));
        true
    }
}
#[cfg(test)]
mod tests;

#[cfg(test)]
mod mark_every_decay_tests {
    use super::*;

    #[test]
    fn mark_every_rises_on_high_jitter_and_decays_on_fresh_acks() {
        let mut refs = References::new(4, Counter::Explicit);
        let idr = refs.plan(1, true);
        refs.accepted(1, &idr);
        refs.acknowledge_all(&Repair {
            engaged: true,
            confirmed: Vec::new(),
        });
        assert_eq!(refs.mark_every(), DEFAULT_MARK_EVERY);

        // Populate rotating slots and advance submission counter so an evicted
        // ACK arrives with high jitter age.
        for frame in 2..=100 {
            let plan = refs.plan(frame, false);
            refs.accepted(frame, &plan);
        }
        assert!(!refs.acknowledge(10));
        assert_eq!(refs.mark_every(), MAX_MARK_EVERY);

        // Live ACK on slot 0 (IDR) must not decay mark_every.
        assert!(refs.acknowledge(1));
        assert_eq!(refs.mark_every(), MAX_MARK_EVERY);

        // Advance to the next mark at spacing 32 (frame 128), then acknowledge
        // it with small ages (< mark_every / 2) to step 32 -> 16 -> 8 -> 4.
        for frame in 101..=128 {
            let plan = refs.plan(frame, false);
            refs.accepted(frame, &plan);
        }
        let slot_128 = refs
            .slots
            .iter()
            .position(|held| *held == Some(128))
            .expect("frame 128 should occupy a rotating slot");
        assert!(slot_128 > 0);
        assert!(refs.acknowledge(128)); // age 0 < 16 -> 16
        assert_eq!(refs.mark_every(), 16);
        assert!(refs.acknowledge(128)); // age 0 < 8 -> 8
        assert_eq!(refs.mark_every(), 8);
        assert!(refs.acknowledge(128)); // age 0 < 4 -> 4
        assert_eq!(refs.mark_every(), DEFAULT_MARK_EVERY);
        // Never decays below DEFAULT_MARK_EVERY.
        assert!(refs.acknowledge(128));
        assert_eq!(refs.mark_every(), DEFAULT_MARK_EVERY);
    }
}
