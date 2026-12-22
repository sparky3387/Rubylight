//! Strict low-latency decoded picture buffer for the native decoders: a fixed slot pool sized
//! from the SPS `max_num_ref_frames`, zero picture reordering (a picture's slot is usable the
//! moment `apply_picture` returns), and explicit invalidation so the pipeline can drop a
//! `frame_num` range on packet loss with Moonlight RFI semantics. Long-term references pin
//! their slot until MMCO marking, `invalidate_range`, replacement marking, or an IDR clears
//! them. Pure data structure — slot indices are what Phase 2 maps onto Vulkan DPB images or
//! DXVA/VA-API surface indices. Default reference lists are built by
//! `default_ref_lists_for` (the spec P/B lists for the picture's slice type,
//! truncated to its signalled active counts), and `ref_lists_for` applies
//! `ref_pic_list_modification` (§8.2.4.3) on top of those spec initial lists.
//!
//! Frame numbers are the coded `frame_num` values (modulo `MaxFrameNum`): `slot_of` resolves
//! a wrapped value to the most recent occupant, and `invalidate_range` compares linearly
//! without wrap, matching how the Rubylight host signals reference-frame invalidation for its
//! short, low-latency streams. Field pictures are treated by their frame `frame_num` (the
//! streaming configurations and bundled clips are frame pictures).

use std::fmt;

use super::types::{MmcoOp, PictureInfo, RefPicListModification, SliceKind};

/// H.264 allows at most 16 reference pictures. A separate decode target can sit
/// alongside those references while the current picture is being decoded.
pub const MAX_DPB_SLOTS: usize = 16;

/// Why a DPB operation failed. The buffer is left untouched by `Exhausted` inserts only in
/// the sense that no slot was allocated; MMCO validation runs before any marking mutates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DpbError {
    /// Every slot is protected by the current picture or pinned long-term.
    Exhausted,
    /// A marking operation outside 1..=6 was signalled.
    UnknownMmco(u8),
}

impl fmt::Display for DpbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exhausted => write!(
                f,
                "decoded picture buffer exhausted: all slots are protected or pinned"
            ),
            Self::UnknownMmco(op) => write!(f, "unknown memory management control operation {op}"),
        }
    }
}

impl std::error::Error for DpbError {}

/// What a slot currently holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotState {
    /// Free for allocation.
    Empty,
    /// A non-reference picture: occupies a slot only until the presenter is done with it.
    Transient,
    /// Used for short-term reference.
    ShortTerm,
    /// Used for long-term reference at the slot's `long_term_frame_idx`; pinned.
    LongTerm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slot {
    state: SlotState,
    frame_num: u32,
    poc: i32,
    long_term_frame_idx: u32,
}

impl Slot {
    const EMPTY: Self = Self {
        state: SlotState::Empty,
        frame_num: 0,
        poc: 0,
        long_term_frame_idx: 0,
    };
}

/// One entry of a default reference picture list: the `slot` Phase 2 puts in the hardware
/// session's picture parameters, plus the identity hardware/driver code cross-checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefFrame {
    pub slot: usize,
    pub frame_num: u32,
    pub poc: i32,
    /// `Some(idx)` when the picture is a long-term reference.
    pub long_term_frame_idx: Option<u32>,
}

/// Default-constructed reference lists (H.264 §8.2.4.1), truncated to the active counts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RefLists {
    pub l0: Vec<RefFrame>,
    pub l1: Vec<RefFrame>,
}

/// The fixed-size decoded picture buffer. Create it from the SPS (`max_num_ref_frames` and
/// `MaxFrameNum` from `log2_max_frame_num_minus4`) when the stream's parameters change.
#[derive(Clone, Debug)]
pub struct Dpb {
    slots: Vec<Slot>,
    max_frame_num: u32,
    max_num_ref_frames: usize,
    max_long_term_frame_idx_plus1: u32,
}

impl Dpb {
    /// A pool of `min(max(1, max_num_ref_frames), MAX_DPB_SLOTS)` slots.
    pub fn new(max_num_ref_frames: u32, max_frame_num: u32) -> Self {
        Self::with_capacity(max_num_ref_frames, max_frame_num, 0)
    }

    /// Keep a distinct target while this picture reads the entire reference set.
    /// The extra slot does not increase the SPS reference budget after marking.
    pub fn with_decode_slot(max_num_ref_frames: u32, max_frame_num: u32) -> Self {
        Self::with_capacity(max_num_ref_frames, max_frame_num, 1)
    }

    fn with_capacity(max_num_ref_frames: u32, max_frame_num: u32, extra: usize) -> Self {
        let max_num_ref_frames = (max_num_ref_frames as usize).clamp(1, MAX_DPB_SLOTS);
        Self {
            slots: vec![Slot::EMPTY; max_num_ref_frames + extra],
            max_frame_num: max_frame_num.max(1),
            max_num_ref_frames,
            max_long_term_frame_idx_plus1: 0,
        }
    }

    /// Total slots in the pool.
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Occupied slots (transient pictures included).
    pub fn len(&self) -> usize {
        self.slots
            .iter()
            .filter(|s| s.state != SlotState::Empty)
            .count()
    }

    /// Whether the pool holds nothing.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The slot holding `frame_num` (the most recent occupant when values repeat after a
    /// `MaxFrameNum` wrap), or `None`.
    pub fn slot_of(&self, frame_num: u32) -> Option<usize> {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.state != SlotState::Empty && s.frame_num == frame_num)
            .max_by_key(|(_, s)| s.poc)
            .map(|(index, _)| index)
    }

    /// Whether `frame_num` currently sits in a pinned long-term slot.
    pub fn is_long_term_pinned(&self, frame_num: u32) -> bool {
        self.slot_of(frame_num)
            .is_some_and(|i| self.slots[i].state == SlotState::LongTerm)
    }

    /// Long-term frame index of `slot` if it currently holds a pinned long-term
    /// reference, or `None` for empty/transient/short-term/out-of-range slots.
    pub fn slot_long_term_frame_idx(&self, slot: usize) -> Option<u32> {
        self.slots
            .get(slot)
            .filter(|s| s.state == SlotState::LongTerm)
            .map(|s| s.long_term_frame_idx)
    }

    /// Frees the slot holding `frame_num` (presenter finished with the picture).
    pub fn free(&mut self, frame_num: u32) -> bool {
        match self.slot_of(frame_num) {
            Some(index) => {
                self.slots[index] = Slot::EMPTY;
                true
            }
            None => false,
        }
    }

    /// Pins the slot holding `frame_num` as long-term reference `long_term_frame_idx`
    /// (the encoder-driven form is MMCO ops 3/6 during `apply_picture`; this is the API a
    /// control path uses to (re)pin after an RFI recovery resend).
    pub fn mark_long_term(&mut self, frame_num: u32, long_term_frame_idx: u32) -> bool {
        match self.slot_of(frame_num) {
            Some(index) if self.slots[index].state != SlotState::Empty => {
                self.slots[index].state = SlotState::LongTerm;
                self.slots[index].long_term_frame_idx = long_term_frame_idx;
                true
            }
            _ => false,
        }
    }

    /// Moonlight RFI invalidation: frees every occupied slot whose coded `frame_num` lies in
    /// the inclusive range, long-term slots included (a lost range invalidates pinned
    /// references too; the host resends replacements). Returns the freed slot indices in
    /// ascending order for Phase 2 session bookkeeping. An inverted range frees nothing.
    pub fn invalidate_range(&mut self, first_frame_num: u32, last_frame_num: u32) -> Vec<usize> {
        if first_frame_num > last_frame_num {
            return Vec::new();
        }
        let mut freed = Vec::new();
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if slot.state != SlotState::Empty
                && (first_frame_num..=last_frame_num).contains(&slot.frame_num)
            {
                *slot = Slot::EMPTY;
                freed.push(index);
            }
        }
        freed
    }

    /// Inserts one decoded picture, applies its reference marking, and returns its slot.
    /// The picture is output-ready immediately (0-reorder): `slot_of(info.frame_num)` resolves
    /// as soon as this returns. IDR pictures clear every prior slot first (Annex C).
    pub fn apply_picture(&mut self, info: &PictureInfo) -> Result<usize, DpbError> {
        for op in &info.ref_marking.ops {
            if !(1..=6).contains(&op.operation) {
                return Err(DpbError::UnknownMmco(op.operation));
            }
        }
        if info.is_idr {
            self.slots.fill(Slot::EMPTY);
            // §8.2.5.1: an IDR resets max_long_term_frame_idx_plus1 to 1 when
            // long_term_reference_flag is set, else 0.
            self.max_long_term_frame_idx_plus1 =
                u32::from(info.ref_marking.long_term_reference_flag);
        } else if info.is_reference
            && !info.ref_marking.adaptive
            && self
                .slots
                .iter()
                .filter(|s| s.state == SlotState::LongTerm)
                .count()
                >= self.max_num_ref_frames
        {
            // Sliding-window marking cannot evict a long-term picture. Do not let
            // the extra decode slot turn into an extra reference on a bad stream.
            return Err(DpbError::Exhausted);
        }
        let protected = self.protected_slots(info);
        let index = self.allocate(info, &protected)?;
        let slot = &mut self.slots[index];
        slot.frame_num = info.frame_num;
        slot.poc = info.poc;
        slot.state = if !info.is_reference {
            SlotState::Transient
        } else if info.is_idr && info.ref_marking.long_term_reference_flag {
            SlotState::LongTerm
        } else {
            SlotState::ShortTerm
        };
        slot.long_term_frame_idx = 0;
        if info.ref_marking.adaptive && info.ref_marking.ops.iter().any(|op| op.operation == 5) {
            // MMCO op 5 rebases picture order counts by the current picture's
            // PicOrderCnt (§8.2.5.3): subtract it from every occupied slot so the
            // stored POCs share the new base (the current slot becomes 0) before
            // marking runs; op 5 then clears every other slot.
            for stored in &mut self.slots {
                if stored.state != SlotState::Empty {
                    stored.poc = stored.poc.saturating_sub(info.poc);
                }
            }
        }
        if info.ref_marking.adaptive {
            let ops: Vec<MmcoOp> = info.ref_marking.ops.clone();
            for op in &ops {
                self.apply_mmco(index, info, op);
            }
        } else if !info.is_idr {
            self.sliding_window(index, info.frame_num);
        }
        Ok(index)
    }

    /// All active reference pictures before slice-list truncation, in slot order.
    /// Hardware may need a retained reference again even if this slice skips it.
    pub(super) fn references(&self) -> impl Iterator<Item = RefFrame> + '_ {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| matches!(s.state, SlotState::ShortTerm | SlotState::LongTerm))
            .map(|(slot, s)| RefFrame {
                slot,
                frame_num: s.frame_num,
                poc: s.poc,
                long_term_frame_idx: (s.state == SlotState::LongTerm)
                    .then_some(s.long_term_frame_idx),
            })
    }

    /// Short-term reference slots as list entries, in slot order.
    fn short_term_refs(&self) -> Vec<RefFrame> {
        self.references()
            .filter(|r| r.long_term_frame_idx.is_none())
            .collect()
    }

    /// Long-term reference slots as list entries, by ascending LongTermPicNum (the
    /// long-term frame index for frame pictures, §8.2.4.2.1/.3).
    fn long_term_refs(&self) -> Vec<RefFrame> {
        let mut refs: Vec<RefFrame> = self
            .references()
            .filter(|r| r.long_term_frame_idx.is_some())
            .collect();
        refs.sort_by_key(|r| r.long_term_frame_idx);
        refs
    }

    /// The P/SP initial list (§8.2.4.2.1): short-term pictures by descending PicNum
    /// (wrap-adjusted against `current_frame_num`) then long-term pictures by ascending
    /// LongTermPicNum, untruncated so §8.2.4.3 list modification sees the full pool.
    fn p_list0(&self, current_frame_num: u32) -> Vec<RefFrame> {
        let mut short_term = self.short_term_refs();
        let long_term = self.long_term_refs();
        short_term
            .sort_by_key(|r| std::cmp::Reverse(self.pic_num_f(r.frame_num, current_frame_num)));
        short_term.into_iter().chain(long_term).collect()
    }

    /// Untruncated initial reference lists (§8.2.4.2.1 / §8.2.4.2.3) before active-count
    /// truncation or `ref_pic_list_modification`.
    fn initial_ref_lists_for(&self, info: &PictureInfo) -> RefLists {
        match info.slice_type {
            SliceKind::P | SliceKind::Sp => RefLists {
                l0: self.p_list0(info.frame_num),
                l1: Vec::new(),
            },
            SliceKind::B => {
                let short_term = self.short_term_refs();
                let long_term = self.long_term_refs();
                let mut l0: Vec<RefFrame> = short_term
                    .iter()
                    .filter(|r| r.poc < info.poc)
                    .copied()
                    .collect();
                l0.sort_by_key(|r| std::cmp::Reverse(r.poc));
                let mut future: Vec<RefFrame> = short_term
                    .iter()
                    .filter(|r| r.poc >= info.poc)
                    .copied()
                    .collect();
                future.sort_by_key(|r| r.poc);
                l0.extend(future);
                l0.extend(long_term.iter().copied());

                let mut l1: Vec<RefFrame> = short_term
                    .iter()
                    .filter(|r| r.poc > info.poc)
                    .copied()
                    .collect();
                l1.sort_by_key(|r| r.poc);
                let mut past: Vec<RefFrame> = short_term
                    .iter()
                    .filter(|r| r.poc <= info.poc)
                    .copied()
                    .collect();
                past.sort_by_key(|r| std::cmp::Reverse(r.poc));
                l1.extend(past);
                l1.extend(long_term);

                if l1.len() > 1 && l0 == l1 {
                    l1.swap(0, 1);
                }
                RefLists { l0, l1 }
            }
            SliceKind::I | SliceKind::Si => RefLists::default(),
        }
    }

    /// Default reference lists for `info` (frame pictures): P/SP per §8.2.4.2.1 (list 0
    /// only, short-term by descending PicNum, then long-term by ascending
    /// LongTermPicNum) and B per §8.2.4.2.3 — list 0 is short-term past pictures by
    /// descending POC, then short-term future pictures (POC >= current) by ascending
    /// POC, then long-term ascending; list 1 mirrors it (future ascending, then past
    /// descending POC <= current, then long-term ascending), with the first two list-1
    /// entries swapped when both lists are identical. I/SI pictures have no inter
    /// lists. Invalidated and transient slots never appear. Each list is truncated to
    /// the slice header's active count carried by `info`.
    pub fn default_ref_lists_for(&self, info: &PictureInfo) -> RefLists {
        let mut lists = self.initial_ref_lists_for(info);
        lists.l0.truncate(usize::from(info.num_ref_idx_l0_active));
        lists.l1.truncate(usize::from(info.num_ref_idx_l1_active));
        lists
    }

    /// Reference lists for `info` with H.264 §8.2.4.3 `ref_pic_list_modification` applied
    /// on top of the untruncated §8.2.4.2 initial lists, then truncated to active counts.
    /// IDR pictures always receive empty lists.
    pub fn ref_lists_for(&self, info: &PictureInfo) -> RefLists {
        if info.is_idr {
            return RefLists::default();
        }
        let mut lists = self.initial_ref_lists_for(info);
        match info.slice_type {
            SliceKind::P | SliceKind::Sp => {
                self.apply_list_modifications(
                    &mut lists.l0,
                    &info.ref_list_modification_l0,
                    usize::from(info.num_ref_idx_l0_active),
                    info.frame_num,
                );
            }
            SliceKind::B => {
                self.apply_list_modifications(
                    &mut lists.l0,
                    &info.ref_list_modification_l0,
                    usize::from(info.num_ref_idx_l0_active),
                    info.frame_num,
                );
                self.apply_list_modifications(
                    &mut lists.l1,
                    &info.ref_list_modification_l1,
                    usize::from(info.num_ref_idx_l1_active),
                    info.frame_num,
                );
            }
            SliceKind::I | SliceKind::Si => {}
        }
        lists
    }

    /// Reorders `list` per H.264 §8.2.4.3 (`ref_pic_list_modification`) and truncates to `active`.
    fn apply_list_modifications(
        &self,
        list: &mut Vec<RefFrame>,
        mods: &[RefPicListModification],
        active: usize,
        current_frame_num: u32,
    ) {
        if active == 0 || mods.is_empty() {
            list.truncate(active);
            return;
        }
        let max_pic_num = i64::from(self.max_frame_num);
        let curr_pic_num = i64::from(current_frame_num);
        let mut pic_num_pred = curr_pic_num;
        let mut ref_idx = 0usize;
        for m in mods {
            let target = match m.modification_of_pic_nums_idc {
                0 | 1 => {
                    let diff = i64::from(m.abs_diff_pic_num_minus1) + 1;
                    let no_wrap = if m.modification_of_pic_nums_idc == 0 {
                        (pic_num_pred - diff).rem_euclid(max_pic_num)
                    } else {
                        (pic_num_pred + diff).rem_euclid(max_pic_num)
                    };
                    pic_num_pred = no_wrap;
                    let pic_num = if no_wrap > curr_pic_num {
                        no_wrap - max_pic_num
                    } else {
                        no_wrap
                    };
                    self.references().find(|r| {
                        r.long_term_frame_idx.is_none()
                            && self.pic_num_f(r.frame_num, current_frame_num) == pic_num
                    })
                }
                2 => self
                    .references()
                    .find(|r| r.long_term_frame_idx == Some(m.long_term_pic_num)),
                _ => break,
            };
            if ref_idx >= active {
                break;
            }
            if let Some(entry) = target {
                let pos = ref_idx.min(list.len());
                list.insert(pos, entry);
                ref_idx = pos + 1;
                // Deduplicate later occurrences of the moved picture (§8.2.4.3.1/.2).
                let mut write = ref_idx;
                for read in ref_idx..list.len() {
                    if list[read].slot != entry.slot {
                        list[write] = list[read];
                        write += 1;
                    }
                }
                list.truncate(write);
            }
        }
        list.truncate(active);
    }

    /// `max_long_term_frame_idx_plus1` as last signalled by MMCO ops 4/5 (0 = none allowed).
    pub fn max_long_term_frame_idx_plus1(&self) -> u32 {
        self.max_long_term_frame_idx_plus1
    }

    /// PicNum of a frame picture relative to the current picture (H.264 §8.2.4.1):
    /// `FrameNumWrap = if FrameNum > frame_num { FrameNum - MaxFrameNum } else { FrameNum }`.
    fn pic_num_f(&self, frame_num: u32, current_frame_num: u32) -> i64 {
        let frame_num = i64::from(frame_num);
        let current = i64::from(current_frame_num);
        let max = i64::from(self.max_frame_num);
        if frame_num > current {
            frame_num - max
        } else {
            frame_num
        }
    }

    /// Slots allocation must not reuse for `info` (pre-insertion): every slot in this
    /// picture's reference lists (§8.2.4.2 + §8.2.4.3 via `ref_lists_for`), every
    /// long-term slot, and every slot named by an adaptive MMCO op that will run after
    /// insertion — picture-number targets for ops 1/3 and long-term-index holders for
    /// ops 2/6. Ops 3/6 also act on the current picture, which is not in the pool yet,
    /// so it names no pre-insertion slot. An IDR clears the pool before this runs in
    /// `apply_picture`, so nothing is protected then.
    fn protected_slots(&self, info: &PictureInfo) -> Vec<bool> {
        let mut protected = vec![false; self.slots.len()];
        if info.is_idr {
            return protected;
        }
        let lists = self.ref_lists_for(info);
        for reference in lists.l0.iter().chain(lists.l1.iter()) {
            protected[reference.slot] = true;
        }
        for (index, slot) in self.slots.iter().enumerate() {
            if slot.state == SlotState::LongTerm {
                protected[index] = true;
            }
        }
        if info.ref_marking.adaptive {
            let current_pic_num = i64::from(info.frame_num);
            for op in &info.ref_marking.ops {
                let target = match op.operation {
                    1 | 3 => {
                        let pic_num =
                            current_pic_num - i64::from(op.difference_of_pic_nums_minus1) - 1;
                        self.slots.iter().enumerate().find(|(_, s)| {
                            s.state == SlotState::ShortTerm
                                && self.pic_num_f(s.frame_num, info.frame_num) == pic_num
                        })
                    }
                    2 => self.slots.iter().enumerate().find(|(_, s)| {
                        s.state == SlotState::LongTerm
                            && s.long_term_frame_idx == op.long_term_pic_num
                    }),
                    6 => self.slots.iter().enumerate().find(|(_, s)| {
                        s.state == SlotState::LongTerm
                            && s.long_term_frame_idx == op.long_term_frame_idx
                    }),
                    _ => None,
                };
                if let Some((index, _)) = target {
                    protected[index] = true;
                }
            }
        }
        protected
    }

    /// Finds a free slot: an already-free slot first (callers that pre-free a victim
    /// keep landing here), then evicts the lowest-POC transient picture, then the
    /// lowest-POC short-term picture not in `protected`. Long-term slots are never
    /// evicted. When no safe victim exists the DPB is left untouched.
    fn allocate(&mut self, info: &PictureInfo, protected: &[bool]) -> Result<usize, DpbError> {
        if let Some(index) = self.slots.iter().position(|s| s.state == SlotState::Empty) {
            return Ok(index);
        }
        let transient = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.state == SlotState::Transient)
            .min_by_key(|(_, s)| s.poc)
            .map(|(index, _)| index);
        let short_term = self
            .slots
            .iter()
            .enumerate()
            .filter(|(index, s)| s.state == SlotState::ShortTerm && !protected[*index])
            .min_by_key(|(_, s)| s.poc)
            .map(|(index, _)| index);
        // The picture being inserted is not in the pool yet, so nothing evicted is current.
        let _ = info;
        match transient.or(short_term) {
            Some(index) => {
                self.slots[index] = Slot::EMPTY;
                Ok(index)
            }
            None => Err(DpbError::Exhausted),
        }
    }

    /// Annex C sliding-window marking (mode 0): while total references exceed the SPS
    /// bound, unmark the one with the smallest PicNum (never the picture just inserted).
    fn sliding_window(&mut self, current_slot: usize, current_frame_num: u32) {
        loop {
            let reference_count = self
                .slots
                .iter()
                .filter(|s| matches!(s.state, SlotState::ShortTerm | SlotState::LongTerm))
                .count();
            if reference_count <= self.max_num_ref_frames {
                return;
            }
            let victim = self
                .slots
                .iter()
                .enumerate()
                .filter(|(i, s)| *i != current_slot && s.state == SlotState::ShortTerm)
                .min_by_key(|(_, s)| self.pic_num_f(s.frame_num, current_frame_num))
                .map(|(i, _)| i);
            match victim {
                Some(i) => self.slots[i] = Slot::EMPTY,
                None => return,
            }
        }
    }

    /// One mode-1 memory management control operation (§8.2.5.3), frame pictures only.
    fn apply_mmco(&mut self, current_slot: usize, info: &PictureInfo, op: &MmcoOp) {
        let current_pic_num = i64::from(info.frame_num);
        let by_pic_num = |dpb: &Self, target: i64| {
            dpb.slots
                .iter()
                .enumerate()
                .filter(|(_, s)| s.state == SlotState::ShortTerm)
                .find(|(_, s)| dpb.pic_num_f(s.frame_num, info.frame_num) == target)
                .map(|(i, _)| i)
        };
        match op.operation {
            1 => {
                let target = current_pic_num - i64::from(op.difference_of_pic_nums_minus1) - 1;
                if let Some(i) = by_pic_num(self, target) {
                    self.slots[i] = Slot::EMPTY;
                }
            }
            2 => {
                // LongTermPicNum of a frame picture is its LongTermFrameIdx.
                if let Some(i) = self
                    .slots
                    .iter()
                    .enumerate()
                    .find(|(_, s)| {
                        s.state == SlotState::LongTerm
                            && s.long_term_frame_idx == op.long_term_pic_num
                    })
                    .map(|(i, _)| i)
                {
                    self.slots[i] = Slot::EMPTY;
                }
            }
            3 => {
                let target = current_pic_num - i64::from(op.difference_of_pic_nums_minus1) - 1;
                if let Some(i) = by_pic_num(self, target) {
                    // §8.2.5.3: a previous holder of the same LongTermFrameIdx is
                    // marked unused for reference first, so an index stays unique.
                    for (j, slot) in self.slots.iter_mut().enumerate() {
                        if j != i
                            && slot.state == SlotState::LongTerm
                            && slot.long_term_frame_idx == op.long_term_frame_idx
                        {
                            *slot = Slot::EMPTY;
                        }
                    }
                    self.slots[i].state = SlotState::LongTerm;
                    self.slots[i].long_term_frame_idx = op.long_term_frame_idx;
                }
            }
            4 => {
                // §8.2.5.3: only long-term pictures whose LongTermFrameIdx is at or
                // beyond the new bound are marked unused for reference; lower
                // indices stay pinned.
                for slot in &mut self.slots {
                    if slot.state == SlotState::LongTerm
                        && slot.long_term_frame_idx >= op.max_long_term_frame_idx_plus1
                    {
                        *slot = Slot::EMPTY;
                    }
                }
                self.max_long_term_frame_idx_plus1 = op.max_long_term_frame_idx_plus1;
            }
            5 => {
                // §8.2.5.4.5: mark all prior references unused, clear MaxLongTermFrameIdx
                // to "no long-term frame indices", infer current picture frame_num = 0,
                // and keep the current picture as short-term (if a reference).
                for (i, slot) in self.slots.iter_mut().enumerate() {
                    if i != current_slot {
                        *slot = Slot::EMPTY;
                    }
                }
                self.slots[current_slot].frame_num = 0;
                self.slots[current_slot].state = if info.is_reference {
                    SlotState::ShortTerm
                } else {
                    SlotState::Transient
                };
                self.slots[current_slot].long_term_frame_idx = 0;
                self.max_long_term_frame_idx_plus1 = 0;
            }
            6 => {
                if let Some(i) = self
                    .slots
                    .iter()
                    .enumerate()
                    .find(|(i, s)| {
                        *i != current_slot
                            && s.state == SlotState::LongTerm
                            && s.long_term_frame_idx == op.long_term_frame_idx
                    })
                    .map(|(i, _)| i)
                {
                    self.slots[i] = Slot::EMPTY;
                }
                self.slots[current_slot].state = SlotState::LongTerm;
                self.slots[current_slot].long_term_frame_idx = op.long_term_frame_idx;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_decode::SliceKind;
    use crate::native_decode::types::{Codec, CodecParams, RefMarking};

    fn info(frame_num: u32, poc: i32) -> PictureInfo {
        info_marked(
            frame_num,
            poc,
            RefMarking {
                adaptive: false,
                no_output_of_prior_pics_flag: false,
                long_term_reference_flag: false,
                ops: Vec::new(),
            },
        )
    }

    fn info_marked(frame_num: u32, poc: i32, ref_marking: RefMarking) -> PictureInfo {
        PictureInfo {
            codec: Codec::H264,
            params: CodecParams {
                codec: Codec::H264,
                profile_idc: 100,
                level_idc: 42,
                chroma_format_idc: 1,
                bit_depth_luma: 8,
                bit_depth_chroma: 8,
                coded_width: 1920,
                coded_height: 1088,
                display_width: 1920,
                display_height: 1080,
                max_num_ref_frames: 1,
                h264: None,
            },
            frame_num,
            poc,
            poc_lsb: poc as u32,
            poc_msb: 0,
            delta_poc_bottom: 0,
            slice_type: crate::native_decode::SliceKind::P,
            is_idr: false,
            idr_pic_id: 0,
            nal_ref_idc: 1,
            is_reference: true,
            ref_marking,
            num_ref_idx_l0_active: 1,
            num_ref_idx_l1_active: 0,
            ref_list_modification_l0: Vec::new(),
            ref_list_modification_l1: Vec::new(),
            slices: Vec::new(),
            sei: Default::default(),
        }
    }

    fn mmco(
        operation: u8,
        difference_of_pic_nums_minus1: u32,
        long_term_pic_num: u32,
        long_term_frame_idx: u32,
    ) -> MmcoOp {
        MmcoOp {
            operation,
            difference_of_pic_nums_minus1,
            long_term_pic_num,
            long_term_frame_idx,
            max_long_term_frame_idx_plus1: 0,
        }
    }

    #[test]
    fn inserts_are_output_ready_immediately_and_freeable() {
        let mut dpb = Dpb::new(4, 16);
        let slot = dpb.apply_picture(&info(7, 14)).unwrap();
        assert_eq!(
            dpb.slot_of(7),
            Some(slot),
            "0-reorder: resolvable as soon as apply returns"
        );
        assert_eq!(dpb.len(), 1);
        assert!(dpb.free(7));
        assert_eq!(dpb.slot_of(7), None);
        assert!(!dpb.free(7), "double free reports false");
    }

    #[test]
    fn pool_is_sized_from_the_sps_and_capped() {
        assert_eq!(Dpb::new(0, 16).capacity(), 1, "at least one slot");
        assert_eq!(Dpb::new(3, 16).capacity(), 3);
        assert_eq!(Dpb::new(99, 16).capacity(), MAX_DPB_SLOTS, "sane bound");
        assert_eq!(Dpb::with_decode_slot(99, 16).capacity(), MAX_DPB_SLOTS + 1);
    }

    #[test]
    fn decode_slot_keeps_the_only_reference_until_the_current_picture_replaces_it() {
        let mut dpb = Dpb::with_decode_slot(1, 16);
        let mut first = info(0, 0);
        first.is_idr = true;
        let mut previous = dpb.apply_picture(&first).unwrap();
        for number in 1..24 {
            let next = info(number % 16, number as i32 * 2);
            let refs = dpb.default_ref_lists_for(&next);
            assert_eq!(refs.l0[0].slot, previous);
            let target = dpb.apply_picture(&next).unwrap();
            assert_ne!(target, previous, "must not overwrite the source");
            assert_eq!(dpb.len(), 1, "SPS permits only one reference");
            assert_eq!(dpb.slot_of(next.frame_num), Some(target));
            previous = target;
        }
    }

    #[test]
    fn decode_slot_preserves_long_term_pictures_within_the_sps_limit() {
        let mut dpb = Dpb::with_decode_slot(2, 16);
        dpb.apply_picture(&info(0, 0)).unwrap();
        assert!(dpb.mark_long_term(0, 0));
        dpb.apply_picture(&info(1, 2)).unwrap();
        let mut next = info(2, 4);
        next.num_ref_idx_l0_active = 2;
        dpb.apply_picture(&next).unwrap();
        assert!(dpb.is_long_term_pinned(0));
        assert_eq!(dpb.slot_of(1), None, "expired short-term reference");
        assert!(dpb.mark_long_term(2, 1));
        assert_eq!(dpb.apply_picture(&info(3, 6)), Err(DpbError::Exhausted));
        assert_eq!(dpb.len(), 2);
    }

    #[test]
    fn sliding_window_keeps_only_the_sps_bound_of_short_term_refs() {
        // max_num_ref_frames = 2 (capacity 2): after 4 inserts only the newest 2 remain.
        let mut dpb = Dpb::new(2, 16);
        for frame_num in 0..4 {
            dpb.apply_picture(&info(frame_num, frame_num as i32 * 2))
                .unwrap();
        }
        assert_eq!(dpb.slot_of(0), None);
        assert_eq!(dpb.slot_of(1), None);
        assert!(dpb.slot_of(2).is_some() && dpb.slot_of(3).is_some());
    }

    #[test]
    fn invalidate_range_frees_short_term_and_long_term_alike() {
        let mut dpb = Dpb::new(8, 16);
        for frame_num in 0..5 {
            dpb.apply_picture(&info(frame_num, frame_num as i32))
                .unwrap();
        }
        assert!(dpb.mark_long_term(2, 0), "pin frame 2 long-term");
        assert!(dpb.is_long_term_pinned(2));
        let freed = dpb.invalidate_range(1, 3);
        assert_eq!(freed.len(), 3, "frames 1, 2 (LTR), 3 freed");
        assert_eq!(dpb.slot_of(2), None, "RFI kills the pinned LTR too");
        assert!(dpb.slot_of(0).is_some() && dpb.slot_of(4).is_some());
        assert!(
            dpb.invalidate_range(9, 4).is_empty(),
            "inverted range frees nothing"
        );
        // Invalidated slots drop out of reference lists.
        let mut current = info(5, 5);
        current.num_ref_idx_l0_active = 8;
        current.num_ref_idx_l1_active = 8;
        let lists = dpb.default_ref_lists_for(&current);
        assert!(
            lists
                .l0
                .iter()
                .all(|r| r.frame_num == 0 || r.frame_num == 4)
        );
    }

    #[test]
    fn long_term_pins_survive_eviction_pressure_until_exhaustion() {
        let mut dpb = Dpb::new(2, 16);
        dpb.apply_picture(&info(0, 0)).unwrap();
        assert!(dpb.mark_long_term(0, 0));
        // Pool pressure evicts short-term pictures, never the pin. The inserts list
        // no references (active count 0), so the sole short-term slot stays evictable
        // under protected allocation — the shape of a caller that pre-frees its victim.
        for frame_num in 1..6 {
            let mut next = info(frame_num, frame_num as i32);
            next.num_ref_idx_l0_active = 0;
            dpb.apply_picture(&next).unwrap();
            assert!(
                dpb.is_long_term_pinned(0),
                "pin survives insert of frame {frame_num}"
            );
        }
        // Pin the remaining slot too: the next insert has nowhere to go.
        let survivor = dpb.slot_of(5).expect("newest short-term survivor");
        assert!(dpb.mark_long_term(5, 1));
        let _ = survivor;
        assert_eq!(dpb.apply_picture(&info(6, 6)), Err(DpbError::Exhausted));
    }

    #[test]
    fn mmco_promotes_unmarks_and_clears() {
        let mut dpb = Dpb::new(8, 16);
        for frame_num in 0..4 {
            dpb.apply_picture(&info(frame_num, frame_num as i32))
                .unwrap();
        }
        // Op 3 on frame 4: picture with PicNum 4-(1+1)=2 becomes long-term index 0.
        let mut marking = RefMarking {
            adaptive: true,
            no_output_of_prior_pics_flag: false,
            long_term_reference_flag: false,
            ops: vec![mmco(3, 1, 0, 0)],
        };
        dpb.apply_picture(&info_marked(4, 4, marking.clone()))
            .unwrap();
        assert!(dpb.is_long_term_pinned(2), "op3 pinned frame 2");
        // Op 1 on frame 5: unmark PicNum 5-(0+1)=4 (short-term frame 4).
        marking.ops = vec![mmco(1, 0, 0, 0)];
        dpb.apply_picture(&info_marked(5, 5, marking.clone()))
            .unwrap();
        assert_eq!(dpb.slot_of(4), None, "op1 unmarked frame 4");
        assert!(dpb.is_long_term_pinned(2), "frame 2 still pinned");
        // Op 2 on frame 6: unmark long-term index 0 (frame 2).
        marking.ops = vec![mmco(2, 0, 0, 0)];
        dpb.apply_picture(&info_marked(6, 6, marking)).unwrap();
        assert_eq!(dpb.slot_of(2), None, "op2 unmarked the long-term picture");
        assert!(!dpb.is_long_term_pinned(2));
    }

    #[test]
    fn mmco_op5_clears_prior_refs_resets_frame_num_and_keeps_current_short_term() {
        let mut dpb = Dpb::new(8, 16);
        for frame_num in 0..3 {
            dpb.apply_picture(&info(frame_num, frame_num as i32))
                .unwrap();
        }
        assert!(dpb.mark_long_term(0, 0));
        // Raise bound before op 5 to verify op 5 clears MaxLongTermFrameIdx to 0.
        let op4 = RefMarking {
            adaptive: true,
            no_output_of_prior_pics_flag: false,
            long_term_reference_flag: false,
            ops: vec![MmcoOp {
                operation: 4,
                difference_of_pic_nums_minus1: 0,
                long_term_pic_num: 0,
                long_term_frame_idx: 0,
                max_long_term_frame_idx_plus1: 2,
            }],
        };
        dpb.apply_picture(&info_marked(3, 3, op4)).unwrap();
        assert_eq!(dpb.max_long_term_frame_idx_plus1(), 2);

        let marking = RefMarking {
            adaptive: true,
            no_output_of_prior_pics_flag: false,
            long_term_reference_flag: false,
            ops: vec![MmcoOp {
                operation: 5,
                difference_of_pic_nums_minus1: 0,
                long_term_pic_num: 0,
                long_term_frame_idx: 0,
                max_long_term_frame_idx_plus1: 99,
            }],
        };
        let slot = dpb.apply_picture(&info_marked(4, 10, marking)).unwrap();
        // Current picture's frame_num is inferred as 0 and stays short-term (§8.2.5.4.5).
        assert_eq!(dpb.slot_of(0), Some(slot));
        assert_eq!(dpb.slot_of(4), None);
        assert!(!dpb.is_long_term_pinned(0));
        assert_eq!(dpb.slot_long_term_frame_idx(slot), None);
        assert_eq!(dpb.len(), 1);
        assert_eq!(dpb.slot_of(1), None);
        assert_eq!(dpb.slot_of(2), None);
        assert_eq!(dpb.slot_of(3), None);
        assert_eq!(dpb.max_long_term_frame_idx_plus1(), 0);
    }

    #[test]
    fn mmco_op3_clears_the_previous_holder_of_its_long_term_index() {
        let mut dpb = Dpb::new(8, 16);
        for frame_num in 0..2 {
            dpb.apply_picture(&info(frame_num, frame_num as i32))
                .unwrap();
        }
        assert!(dpb.mark_long_term(0, 0));
        // Op 3 on frame 2: PicNum 2-(0+1)=1 (frame 1) takes LT index 0 from frame 0.
        let marking = RefMarking {
            adaptive: true,
            no_output_of_prior_pics_flag: false,
            long_term_reference_flag: false,
            ops: vec![mmco(3, 0, 0, 0)],
        };
        dpb.apply_picture(&info_marked(2, 2, marking)).unwrap();
        assert_eq!(
            dpb.slot_of(0),
            None,
            "previous LT0 holder is cleared so the index stays unique"
        );
        assert!(dpb.is_long_term_pinned(1), "frame 1 now holds LT0");
        let holders = dpb
            .slots
            .iter()
            .filter(|s| s.state == SlotState::LongTerm && s.long_term_frame_idx == 0)
            .count();
        assert_eq!(holders, 1, "exactly one holder of LT0 remains");
    }

    #[test]
    fn mmco5_rebases_stored_dpb_pocs_onto_the_current_pictures_base() {
        let mut dpb = Dpb::new(8, 16);
        // Two stored references on the pre-MMCO-5 POC base.
        dpb.apply_picture(&info(0, 10)).unwrap();
        dpb.apply_picture(&info(1, 12)).unwrap();
        let marking = RefMarking {
            adaptive: true,
            no_output_of_prior_pics_flag: false,
            long_term_reference_flag: false,
            ops: vec![MmcoOp {
                operation: 5,
                difference_of_pic_nums_minus1: 0,
                long_term_pic_num: 0,
                long_term_frame_idx: 0,
                max_long_term_frame_idx_plus1: 0,
            }],
        };
        let slot = dpb.apply_picture(&info_marked(2, 20, marking)).unwrap();
        assert_eq!(
            dpb.slots[slot].poc, 0,
            "current slot POC rebased by its own PicOrderCnt"
        );
        assert_eq!(dpb.slots[slot].frame_num, 0, "op 5 resets frame_num to 0");
        assert_eq!(
            dpb.slot_of(1),
            None,
            "op 5 clears the pre-existing references"
        );
        assert!(!dpb.is_long_term_pinned(0));

        // A later reference on the new base (frame_num 1, POC 4), then the next B lists:
        // the rebased MMCO-5 picture (short-term, frame_num 0, POC 0) precedes the future
        // short-term picture (POC 4) in L0 and trails it in L1.
        dpb.apply_picture(&info(1, 4)).unwrap();
        let lists = dpb.default_ref_lists_for(&b_info(2, 2, 8, 8));
        assert_eq!(frames(&lists.l0), [0, 1]);
        assert_eq!(frames(&lists.l1), [1, 0]);
        assert_eq!(lists.l0[0].poc, 0, "stored survivor POC stayed rebased");
        assert_eq!(lists.l0[0].long_term_frame_idx, None);
    }

    #[test]
    fn mmco_op4_unmarks_only_long_term_indices_at_or_beyond_the_new_bound() {
        let mut dpb = Dpb::new(8, 16);
        for frame_num in 0..3 {
            dpb.apply_picture(&info(frame_num, frame_num as i32))
                .unwrap();
        }
        assert!(dpb.mark_long_term(0, 0));
        assert!(dpb.mark_long_term(1, 1));
        assert!(dpb.mark_long_term(2, 3));
        // Op 4 with max_long_term_frame_idx_plus1 = 1: index 0 stays pinned, indices
        // 1 and 3 are unmarked (§8.2.5.3).
        let marking = RefMarking {
            adaptive: true,
            no_output_of_prior_pics_flag: false,
            long_term_reference_flag: false,
            ops: vec![MmcoOp {
                operation: 4,
                difference_of_pic_nums_minus1: 0,
                long_term_pic_num: 0,
                long_term_frame_idx: 0,
                max_long_term_frame_idx_plus1: 1,
            }],
        };
        dpb.apply_picture(&info_marked(3, 3, marking)).unwrap();
        assert!(dpb.is_long_term_pinned(0), "LT0 survives op 4 with bound 1");
        assert_eq!(dpb.slot_of(1), None, "LT1 is at the bound and is unmarked");
        assert_eq!(
            dpb.slot_of(2),
            None,
            "LT3 is beyond the bound and is unmarked"
        );
        assert_eq!(dpb.max_long_term_frame_idx_plus1(), 1);
    }

    #[test]
    fn unknown_mmco_is_rejected_before_any_marking() {
        let mut dpb = Dpb::new(8, 16);
        dpb.apply_picture(&info(0, 0)).unwrap();
        let marking = RefMarking {
            adaptive: true,
            no_output_of_prior_pics_flag: false,
            long_term_reference_flag: false,
            ops: vec![mmco(9, 0, 0, 0)],
        };
        assert_eq!(
            dpb.apply_picture(&info_marked(1, 1, marking)),
            Err(DpbError::UnknownMmco(9))
        );
        assert_eq!(dpb.slot_of(1), None, "validation runs before allocation");
        assert!(dpb.slot_of(0).is_some());
    }

    #[test]
    fn idr_clears_prior_pictures_and_honours_the_long_term_flag() {
        let mut dpb = Dpb::new(8, 16);
        for frame_num in 0..3 {
            dpb.apply_picture(&info(frame_num, frame_num as i32))
                .unwrap();
        }
        let mut idr = info(9, 18);
        idr.is_idr = true;
        idr.ref_marking.long_term_reference_flag = true;
        dpb.apply_picture(&idr).unwrap();
        assert_eq!(dpb.slot_of(1), None, "prior pictures cleared by the IDR");
        assert!(
            dpb.is_long_term_pinned(9),
            "IDR long_term_reference_flag pins index 0"
        );
    }

    #[test]
    fn idr_resets_max_long_term_frame_idx_plus1_from_the_flag() {
        let mut dpb = Dpb::new(8, 16);
        dpb.apply_picture(&info(0, 0)).unwrap();
        // Raise the bound away from both IDR reset values via op 4.
        let marking = RefMarking {
            adaptive: true,
            no_output_of_prior_pics_flag: false,
            long_term_reference_flag: false,
            ops: vec![MmcoOp {
                operation: 4,
                difference_of_pic_nums_minus1: 0,
                long_term_pic_num: 0,
                long_term_frame_idx: 0,
                max_long_term_frame_idx_plus1: 3,
            }],
        };
        dpb.apply_picture(&info_marked(1, 1, marking)).unwrap();
        assert_eq!(dpb.max_long_term_frame_idx_plus1(), 3);

        let mut idr = info(2, 2);
        idr.is_idr = true;
        dpb.apply_picture(&idr).unwrap();
        assert_eq!(
            dpb.max_long_term_frame_idx_plus1(),
            0,
            "IDR without the flag resets the bound to 0 (§8.2.5.1)"
        );

        let mut idr_lt = info(3, 3);
        idr_lt.is_idr = true;
        idr_lt.ref_marking.long_term_reference_flag = true;
        dpb.apply_picture(&idr_lt).unwrap();
        assert_eq!(
            dpb.max_long_term_frame_idx_plus1(),
            1,
            "IDR with the flag resets the bound to 1 (§8.2.5.1)"
        );
        assert!(dpb.is_long_term_pinned(3));
    }

    #[test]
    fn default_lists_order_short_term_by_distance_then_long_term() {
        let mut dpb = Dpb::new(8, 16);
        for frame_num in 0..4 {
            dpb.apply_picture(&info(frame_num, frame_num as i32 * 2))
                .unwrap();
        }
        assert!(dpb.mark_long_term(1, 0));
        // Current picture is frame 4: L0 = short-term descending PicNum (3, 2, 0), then LTR.
        let mut current = info(4, 8);
        current.num_ref_idx_l0_active = 4;
        current.num_ref_idx_l1_active = 4;
        let lists = dpb.default_ref_lists_for(&current);
        let l0: Vec<u32> = lists.l0.iter().map(|r| r.frame_num).collect();
        assert_eq!(l0, [3, 2, 0, 1]);
        assert_eq!(lists.l0[3].long_term_frame_idx, Some(0));
        // Truncation to the slice header's active count.
        current.num_ref_idx_l0_active = 2;
        current.num_ref_idx_l1_active = 0;
        assert_eq!(dpb.default_ref_lists_for(&current).l0.len(), 2);
        // Non-reference (transient) pictures never enter the lists.
        let mut transient = info(9, 99);
        transient.is_reference = false;
        transient.nal_ref_idc = 0;
        dpb.apply_picture(&transient).unwrap();
        let mut later = info(10, 20);
        later.num_ref_idx_l0_active = 8;
        later.num_ref_idx_l1_active = 8;
        assert!(
            dpb.default_ref_lists_for(&later)
                .l0
                .iter()
                .all(|r| r.frame_num != 9)
        );
    }

    fn b_info(frame_num: u32, poc: i32, l0_active: u8, l1_active: u8) -> PictureInfo {
        let mut current = info(frame_num, poc);
        current.slice_type = SliceKind::B;
        current.num_ref_idx_l0_active = l0_active;
        current.num_ref_idx_l1_active = l1_active;
        current
    }

    fn frames(list: &[RefFrame]) -> Vec<u32> {
        list.iter().map(|r| r.frame_num).collect()
    }

    #[test]
    fn p_lists_order_by_picnum_then_long_term_index() {
        let mut dpb = Dpb::new(8, 16);
        // POC order is scrambled against frame_num so PicNum order is observable.
        for (frame_num, poc) in [(0, 100), (1, 0), (2, 50), (3, 10), (4, 20)] {
            dpb.apply_picture(&info(frame_num, poc)).unwrap();
        }
        assert!(dpb.mark_long_term(1, 2));
        assert!(dpb.mark_long_term(3, 0));
        let mut current = info(5, 30);
        current.num_ref_idx_l0_active = 8;
        current.num_ref_idx_l1_active = 8;
        let lists = dpb.default_ref_lists_for(&current);
        // Short-term by descending PicNum (4, 2, 0), then long-term by ascending index.
        assert_eq!(frames(&lists.l0), [4, 2, 0, 3, 1]);
        assert_eq!(lists.l0[3].long_term_frame_idx, Some(0));
        assert_eq!(lists.l0[4].long_term_frame_idx, Some(2));
        assert!(lists.l1.is_empty(), "P slices have no list 1 (§8.2.4.2.1)");
        // Truncation to the active count.
        current.num_ref_idx_l0_active = 1;
        assert_eq!(frames(&dpb.default_ref_lists_for(&current).l0), [4]);
    }

    #[test]
    fn b_lists_with_all_past_references_descend_by_poc() {
        let mut dpb = Dpb::new(8, 16);
        for (frame_num, poc) in [(0, 0), (1, 4), (2, 8)] {
            dpb.apply_picture(&info(frame_num, poc)).unwrap();
        }
        let lists = dpb.default_ref_lists_for(&b_info(3, 20, 8, 8));
        assert_eq!(frames(&lists.l0), [2, 1, 0], "past segment: descending POC");
        // List 1 derives identically for all-past references, then swaps (§8.2.4.2.3).
        assert_eq!(frames(&lists.l1), [1, 2, 0]);
    }

    #[test]
    fn b_lists_segment_past_then_future_and_mirror_l1() {
        let mut dpb = Dpb::new(8, 16);
        for (frame_num, poc) in [(0, 0), (1, 12), (2, 16), (3, 4)] {
            dpb.apply_picture(&info(frame_num, poc)).unwrap();
        }
        let lists = dpb.default_ref_lists_for(&b_info(4, 10, 8, 8));
        // L0: past descending POC (4, 0), then future ascending POC (12, 16).
        assert_eq!(frames(&lists.l0), [3, 0, 1, 2]);
        // L1: future ascending POC (12, 16), then past descending POC (4, 0).
        assert_eq!(frames(&lists.l1), [1, 2, 3, 0]);
    }

    #[test]
    fn b_identical_lists_swap_the_first_two_l1_entries() {
        let mut dpb = Dpb::new(8, 16);
        dpb.apply_picture(&info(0, 0)).unwrap();
        dpb.apply_picture(&info(1, 4)).unwrap();
        let lists = dpb.default_ref_lists_for(&b_info(2, 10, 8, 8));
        assert_eq!(frames(&lists.l0), [1, 0]);
        assert_eq!(
            frames(&lists.l1),
            [0, 1],
            "identical lists: L1[0] and L1[1] are switched"
        );
        // A single identical entry cannot swap and must not panic.
        let mut single = Dpb::new(8, 16);
        single.apply_picture(&info(0, 0)).unwrap();
        let lists = single.default_ref_lists_for(&b_info(1, 10, 8, 8));
        assert_eq!(frames(&lists.l0), [0]);
        assert_eq!(frames(&lists.l1), [0]);
    }

    #[test]
    fn b_lists_append_long_term_references_ascending_after_short_term() {
        let mut dpb = Dpb::new(8, 16);
        for (frame_num, poc) in [(0, 0), (1, 4), (2, 2), (3, 6)] {
            dpb.apply_picture(&info(frame_num, poc)).unwrap();
        }
        assert!(dpb.mark_long_term(2, 1));
        assert!(dpb.mark_long_term(3, 0));
        let lists = dpb.default_ref_lists_for(&b_info(4, 10, 8, 8));
        // Short-term past descending, then long-term ascending index (trailing segment),
        // even though frame 3's POC (6) sits between the short-term POCs.
        assert_eq!(frames(&lists.l0), [1, 0, 3, 2]);
        assert_eq!(lists.l0[2].long_term_frame_idx, Some(0));
        assert_eq!(lists.l0[3].long_term_frame_idx, Some(1));
        // L1 derives identically here, so its first two entries swap.
        assert_eq!(frames(&lists.l1), [0, 1, 3, 2]);
    }

    #[test]
    fn b_lists_exclude_transient_and_invalidated_and_truncate() {
        let mut dpb = Dpb::new(8, 16);
        for (frame_num, poc) in [(0, 0), (1, 4), (2, 8)] {
            dpb.apply_picture(&info(frame_num, poc)).unwrap();
        }
        let mut transient = info(3, 100);
        transient.is_reference = false;
        transient.nal_ref_idc = 0;
        dpb.apply_picture(&transient).unwrap();
        let invalidated_slot = dpb.slot_of(2).unwrap();
        assert_eq!(dpb.invalidate_range(2, 2), vec![invalidated_slot]);
        let lists = dpb.default_ref_lists_for(&b_info(4, 10, 1, 8));
        assert_eq!(frames(&lists.l0), [1], "truncated to the active count");
        assert_eq!(frames(&lists.l1), [0, 1]);
        assert!(
            lists
                .l0
                .iter()
                .chain(lists.l1.iter())
                .all(|r| r.frame_num != 2 && r.frame_num != 3),
            "invalidated and transient slots never appear"
        );
    }

    #[test]
    fn allocation_protects_a_listed_reference_from_eviction() {
        let mut dpb = Dpb::new(3, 16);
        // Frame 2 has the lowest POC but is the only listed reference (active 1 lists
        // the highest PicNum); unprotected allocation would evict it first.
        for (frame_num, poc) in [(0, 8), (1, 10), (2, 0)] {
            dpb.apply_picture(&info(frame_num, poc)).unwrap();
        }
        let listed_slot = dpb.slot_of(2).unwrap();
        let victim_slot = dpb.slot_of(0).unwrap();
        let slot = dpb.apply_picture(&info(3, 4)).unwrap();
        assert_eq!(slot, victim_slot, "lowest-POC unlisted short-term evicted");
        assert_eq!(
            dpb.slot_of(2),
            Some(listed_slot),
            "listed reference survives"
        );
        assert_eq!(dpb.slot_of(0), None);
        assert_eq!(dpb.slot_of(3), Some(slot));
    }

    #[test]
    fn allocation_protects_an_mmco_target_from_eviction() {
        let mut dpb = Dpb::new(3, 16);
        for (frame_num, poc) in [(0, 8), (1, 10), (2, 0)] {
            dpb.apply_picture(&info(frame_num, poc)).unwrap();
        }
        let listed_slot = dpb.slot_of(2).unwrap();
        let victim_slot = dpb.slot_of(1).unwrap();
        // Op 3 on frame 3 targets PicNum 3-(2+1)=0 (frame 0), which the active-1 list
        // does not name; frame 1 is the only slot neither listed nor MMCO-named.
        let marking = RefMarking {
            adaptive: true,
            no_output_of_prior_pics_flag: false,
            long_term_reference_flag: false,
            ops: vec![mmco(3, 2, 0, 0)],
        };
        let slot = dpb.apply_picture(&info_marked(3, 4, marking)).unwrap();
        assert_eq!(slot, victim_slot, "the only unprotected slot is reused");
        assert_eq!(
            dpb.slot_of(2),
            Some(listed_slot),
            "listed reference survives"
        );
        assert!(
            dpb.is_long_term_pinned(0),
            "MMCO target survived allocation and took LT0"
        );
        assert_eq!(dpb.slot_of(1), None, "unprotected frame 1 was evicted");
    }

    #[test]
    fn allocation_evicts_a_transient_before_any_short_term_reference() {
        let mut dpb = Dpb::new(2, 16);
        dpb.apply_picture(&info(0, 0)).unwrap();
        let mut transient = info(1, 50);
        transient.is_reference = false;
        transient.nal_ref_idc = 0;
        dpb.apply_picture(&transient).unwrap();
        let transient_slot = dpb.slot_of(1).unwrap();
        let slot = dpb.apply_picture(&info(2, 4)).unwrap();
        assert_eq!(slot, transient_slot, "transient evicted first");
        assert!(
            dpb.slot_of(0).is_some(),
            "listed short-term reference survives"
        );
        assert_eq!(dpb.slot_of(2), Some(slot));
    }

    #[test]
    fn allocation_without_a_safe_victim_fails_without_mutating() {
        let mut dpb = Dpb::new(2, 16);
        dpb.apply_picture(&info(0, 0)).unwrap();
        dpb.apply_picture(&info(1, 2)).unwrap();
        assert!(dpb.mark_long_term(1, 0));
        let before = dpb.slots.clone();
        let bound_before = dpb.max_long_term_frame_idx_plus1();
        let mut current = info(2, 4);
        current.num_ref_idx_l0_active = 2;
        assert_eq!(dpb.apply_picture(&current), Err(DpbError::Exhausted));
        assert_eq!(
            dpb.slots, before,
            "exhausted insert leaves the DPB unchanged"
        );
        assert_eq!(dpb.max_long_term_frame_idx_plus1(), bound_before);
        assert_eq!(dpb.slot_of(2), None);
        assert_eq!(dpb.len(), 2);
    }

    #[test]
    fn pic_num_f_uses_spec_wrap_past_half_max_frame_num() {
        // MaxFrameNum = 16, max_num_ref_frames = 12 (> MaxFrameNum / 2 = 8):
        // frames 0..=11 are all in the DPB when frame 12 arrives.
        let mut dpb = Dpb::with_decode_slot(12, 16);
        for frame_num in 0..12 {
            dpb.apply_picture(&info(frame_num, frame_num as i32 * 2))
                .unwrap();
        }
        let mut current = info(12, 24);
        current.num_ref_idx_l0_active = 12;
        let lists = dpb.default_ref_lists_for(&current);
        assert_eq!(
            frames(&lists.l0),
            [11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0],
            "descending PicNum must not wrap frames 0..=3 above 11"
        );
        // Sliding window evicts frame 0 (smallest PicNum = 0), not frame 4.
        dpb.apply_picture(&current).unwrap();
        assert_eq!(dpb.slot_of(0), None, "oldest frame 0 evicted");
        for survived in 1..=12 {
            assert!(
                dpb.slot_of(survived).is_some(),
                "frame {survived} must survive"
            );
        }

        // MMCO op 1 targeting a reference older than MaxFrameNum / 2 (frame 1 when current = 13).
        let unmark_older = RefMarking {
            adaptive: true,
            no_output_of_prior_pics_flag: false,
            long_term_reference_flag: false,
            ops: vec![mmco(1, 11, 0, 0)], // 13 - (11 + 1) = 1
        };
        dpb.apply_picture(&info_marked(13, 26, unmark_older))
            .unwrap();
        assert_eq!(
            dpb.slot_of(1),
            None,
            "MMCO op 1 matches frame 1 past MaxFrameNum/2"
        );
    }

    #[test]
    fn mmco_op5_followed_by_op4_and_op6_pins_current_with_reset_frame_num() {
        let mut dpb = Dpb::new(4, 16);
        dpb.apply_picture(&info(0, 0)).unwrap();
        dpb.apply_picture(&info(1, 2)).unwrap();
        let marking = RefMarking {
            adaptive: true,
            no_output_of_prior_pics_flag: false,
            long_term_reference_flag: false,
            ops: vec![
                MmcoOp {
                    operation: 5,
                    difference_of_pic_nums_minus1: 0,
                    long_term_pic_num: 0,
                    long_term_frame_idx: 0,
                    max_long_term_frame_idx_plus1: 0,
                },
                MmcoOp {
                    operation: 4,
                    difference_of_pic_nums_minus1: 0,
                    long_term_pic_num: 0,
                    long_term_frame_idx: 0,
                    max_long_term_frame_idx_plus1: 1,
                },
                mmco(6, 0, 0, 0),
            ],
        };
        let slot = dpb.apply_picture(&info_marked(5, 10, marking)).unwrap();
        assert_eq!(dpb.slot_long_term_frame_idx(slot), Some(0));
        assert_eq!(dpb.slots[slot].frame_num, 0);
        assert_eq!(dpb.slots[slot].poc, 0);
        assert_eq!(dpb.max_long_term_frame_idx_plus1(), 1);
    }

    #[test]
    fn ref_lists_for_applies_short_term_and_long_term_rplm_with_wrap_and_active_1() {
        let mut dpb = Dpb::with_decode_slot(4, 16);
        // Populate frames across MaxFrameNum wrap: 14, 15, 0, 1 (where 14 is pinned LT 2).
        for (frame_num, poc) in [(14, 0), (15, 2), (0, 4), (1, 6)] {
            dpb.apply_picture(&info(frame_num, poc)).unwrap();
        }
        assert!(dpb.mark_long_term(14, 2));

        // P-slice at frame_num = 2 with num_ref_idx_l0_active = 1:
        // default_ref_lists_for returns [1], but RPLM picks LT2 (frame 14) via idc=2.
        let mut rfi_ltr = info(2, 8);
        rfi_ltr.num_ref_idx_l0_active = 1;
        rfi_ltr.ref_list_modification_l0 = vec![
            RefPicListModification {
                modification_of_pic_nums_idc: 2,
                abs_diff_pic_num_minus1: 0,
                long_term_pic_num: 2,
            },
            RefPicListModification {
                modification_of_pic_nums_idc: 3,
                abs_diff_pic_num_minus1: 0,
                long_term_pic_num: 0,
            },
        ];
        let lists = dpb.ref_lists_for(&rfi_ltr);
        assert_eq!(frames(&lists.l0), [14]);
        assert_eq!(lists.l0[0].long_term_frame_idx, Some(2));

        // Short-term wrap modification: at frame_num = 2, idc=0 diff=3 wraps picNumPred
        // from 2 -> 15 (PicNum = -1), then idc=1 diff=1 steps 15 -> 0 (PicNum = 0).
        let mut rfi_st = info(2, 8);
        rfi_st.num_ref_idx_l0_active = 2;
        rfi_st.ref_list_modification_l0 = vec![
            RefPicListModification {
                modification_of_pic_nums_idc: 0,
                abs_diff_pic_num_minus1: 2, // diff = 3 -> 15
                long_term_pic_num: 0,
            },
            RefPicListModification {
                modification_of_pic_nums_idc: 1,
                abs_diff_pic_num_minus1: 0, // diff = 1 -> 0
                long_term_pic_num: 0,
            },
            RefPicListModification {
                modification_of_pic_nums_idc: 3,
                abs_diff_pic_num_minus1: 0,
                long_term_pic_num: 0,
            },
        ];
        let st_lists = dpb.ref_lists_for(&rfi_st);
        assert_eq!(frames(&st_lists.l0), [15, 0]);

        // protected_slots must protect a short-term slot named only via RPLM (active = 1).
        let mut tight = Dpb::new(3, 16);
        for frame_num in 0..3 {
            tight
                .apply_picture(&info(frame_num, frame_num as i32 * 2))
                .unwrap();
        }
        // Frame 2 has newest PicNum (default L0 when active = 1), frame 1 has POC 2,
        // frame 0 has POC 0. RPLM selects frame 0: frame 0 must survive, frame 1 evicted.
        let mut select_oldest = info(3, 6);
        select_oldest.num_ref_idx_l0_active = 1;
        select_oldest.ref_list_modification_l0 = vec![
            RefPicListModification {
                modification_of_pic_nums_idc: 0,
                abs_diff_pic_num_minus1: 2, // 3 - 3 = 0
                long_term_pic_num: 0,
            },
            RefPicListModification {
                modification_of_pic_nums_idc: 3,
                abs_diff_pic_num_minus1: 0,
                long_term_pic_num: 0,
            },
        ];
        tight.apply_picture(&select_oldest).unwrap();
        assert!(
            tight.slot_of(0).is_some(),
            "RPLM-selected frame 0 must be protected from eviction"
        );
        assert_eq!(
            tight.slot_of(1),
            None,
            "unlisted/unmodified frame 1 evicted"
        );
    }

    #[test]
    fn ref_lists_for_modifies_b_slice_l0_and_l1_independently() {
        let mut dpb = Dpb::new(4, 16);
        for (frame_num, poc) in [(0, 0), (1, 4), (2, 12)] {
            dpb.apply_picture(&info(frame_num, poc)).unwrap();
        }
        let mut cur = b_info(3, 8, 2, 2);
        // Default L0 = [1 (POC 4), 0 (POC 0), 2 (POC 12)] -> [1, 0];
        // Default L1 = [2 (POC 12), 1 (POC 4), 0 (POC 0)] -> [2, 1].
        // Modify L0[0] = frame 0 (diff=3) and L1[0] = frame 1 (diff=2).
        cur.ref_list_modification_l0 = vec![
            RefPicListModification {
                modification_of_pic_nums_idc: 0,
                abs_diff_pic_num_minus1: 2,
                long_term_pic_num: 0,
            },
            RefPicListModification {
                modification_of_pic_nums_idc: 3,
                abs_diff_pic_num_minus1: 0,
                long_term_pic_num: 0,
            },
        ];
        cur.ref_list_modification_l1 = vec![
            RefPicListModification {
                modification_of_pic_nums_idc: 0,
                abs_diff_pic_num_minus1: 1,
                long_term_pic_num: 0,
            },
            RefPicListModification {
                modification_of_pic_nums_idc: 3,
                abs_diff_pic_num_minus1: 0,
                long_term_pic_num: 0,
            },
        ];
        let lists = dpb.ref_lists_for(&cur);
        assert_eq!(frames(&lists.l0), [0, 1]);
        assert_eq!(frames(&lists.l1), [1, 2]);
    }
}
