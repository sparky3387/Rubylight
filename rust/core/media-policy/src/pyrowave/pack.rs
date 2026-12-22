//! Reusable scratch buffers, flat intrusive-list first-fit packing, and
//! linear-time band counting sort for PyroWave record framing.
use super::{Record, Sink};
use anyhow::{Context, Result};
use std::cell::RefCell;

/// Reusable scratch storage kept per thread across PyroWave frames so record
/// framing allocates no `VecDeque` buckets, segment trees, placement maps, or
/// sort buffers per frame.
#[derive(Default)]
struct FrameScratch {
    /// Bucket heads for the flat intrusive singly-linked list (index into `ordinary`).
    head: Vec<u32>,
    /// Bucket tails used while building the linked list.
    tail: Vec<u32>,
    /// Intrusive next pointers, parallel to `ordinary`.
    next: Vec<u32>,
    /// Iterative min-segment tree over `head[..size]`.
    tree: Vec<u32>,
    /// Compact 1-bit-per-record placement bitset (`2 KiB` for 16k records, L1d-resident).
    placed: Vec<u64>,
    /// Oversized records deferred behind the ordinary records ranked before them.
    bigs: Vec<(usize, Record)>,
    /// Step histogram / write offsets for counting sort.
    counts: Vec<usize>,
    /// Bucket boundaries `(start, end)` per step when input was not in index order.
    bounds: Vec<(usize, usize)>,
    /// Temporary buffer for counting-sorted fine records when oversized records are present.
    sorted: Vec<Record>,
}

thread_local! {
    static SCRATCH: RefCell<FrameScratch> = RefCell::new(FrameScratch::default());
}

impl FrameScratch {
    #[inline]
    fn reset_placed(&mut self, len: usize) {
        let words = len.div_ceil(64);
        self.placed.clear();
        self.placed.resize(words, 0);
    }

    #[inline(always)]
    fn is_placed(&self, idx: usize) -> bool {
        (self.placed[idx >> 6] >> (idx & 63)) & 1 != 0
    }

    #[inline(always)]
    fn mark_placed(&mut self, idx: usize) {
        self.placed[idx >> 6] |= 1u64 << (idx & 63);
    }

    #[inline(always)]
    fn advance_front(&self, mut front: usize, len: usize) -> usize {
        while front < len {
            let w = self.placed[front >> 6] >> (front & 63);
            let ones = w.trailing_ones() as usize;
            front += ones;
            if ones == 0 || (front & 63) != 0 {
                break;
            }
        }
        front.min(len)
    }

    /// Populate the flat intrusive linked list and segment tree for `records[start..]`.
    /// Preserves strict FIFO encoder order within every size bucket.
    fn build_fits_from(&mut self, records: &[Record], start: usize) -> usize {
        debug_assert!(records.len() < u32::MAX as usize);
        let max_words = records[start..]
            .iter()
            .map(|r| r.size >> 2)
            .max()
            .unwrap_or(0);
        let size = (max_words + 1).next_power_of_two();
        self.head.clear();
        self.head.resize(size, u32::MAX);
        self.tail.clear();
        self.tail.resize(size, u32::MAX);
        if self.next.len() < records.len() {
            self.next.resize(records.len(), u32::MAX);
        }
        for (offset, r) in records[start..].iter().enumerate() {
            let i = start + offset;
            let idx = i as u32;
            let bucket = r.size >> 2;
            self.next[i] = u32::MAX;
            let prev = self.tail[bucket];
            if prev == u32::MAX {
                self.head[bucket] = idx;
            } else {
                self.next[prev as usize] = idx;
            }
            self.tail[bucket] = idx;
        }
        self.tree.clear();
        self.tree.resize(size * 2, u32::MAX);
        self.tree[size..size * 2].copy_from_slice(&self.head[..size]);
        for i in (1..size).rev() {
            self.tree[i] = self.tree[2 * i].min(self.tree[2 * i + 1]);
        }
        size
    }

    #[inline]
    fn fitting(&self, size: usize, words: usize) -> u32 {
        if words >= size - 1 {
            return self.tree[1];
        }
        // Prefix minimum over `0..=words`: `lo` starts at power-of-two `size`, so only `hi`
        // ever peels off odd subtrees; stripping trailing zeros jumps straight to each one.
        let mut hi = size + words + 1;
        let mut result = u32::MAX;
        loop {
            hi >>= hi.trailing_zeros();
            if hi <= 1 {
                break;
            }
            hi -= 1;
            result = result.min(self.tree[hi]);
        }
        result
    }

    #[inline]
    fn update_bucket(&mut self, size: usize, bucket: usize, new_head: u32) {
        self.head[bucket] = new_head;
        let mut at = size + bucket;
        self.tree[at] = new_head;
        while at > 1 {
            at >>= 1;
            let next = self.tree[at << 1].min(self.tree[(at << 1) | 1]);
            if self.tree[at] == next {
                break;
            }
            self.tree[at] = next;
        }
    }

    /// Returns the lowest unplaced record index in buckets `0..=words`, lazily batch-draining
    /// any stale bucket heads that were already consumed by the sequential `front` fast path.
    #[inline]
    fn fitting_live(&mut self, ordinary: &[Record], size: usize, words: usize, front: u32) -> u32 {
        loop {
            let cand = self.fitting(size, words);
            if cand == u32::MAX {
                return u32::MAX;
            }
            if cand >= front && !self.is_placed(cand as usize) {
                return cand;
            }
            let b = ordinary[cand as usize].size >> 2;
            let mut h = self.next[cand as usize];
            while h != u32::MAX && (h < front || self.is_placed(h as usize)) {
                h = self.next[h as usize];
            }
            self.update_bucket(size, b, h);
        }
    }

    /// Returns the lowest unplaced record index in exact bucket `words`, lazily draining stale
    /// heads in that bucket if needed.
    #[inline]
    fn exact_live(&mut self, size: usize, words: usize, front: u32) -> u32 {
        if words >= size {
            return u32::MAX;
        }
        let cand = self.head[words];
        if cand == u32::MAX || (cand >= front && !self.is_placed(cand as usize)) {
            return cand;
        }
        let mut h = self.next[cand as usize];
        while h != u32::MAX && (h < front || self.is_placed(h as usize)) {
            h = self.next[h as usize];
        }
        self.update_bucket(size, words, h);
        h
    }

    fn first_fit_inner(
        &mut self,
        out: &mut impl Sink,
        bitstream: &[u8],
        ordinary: &[Record],
        use_bigs: bool,
        payload: usize,
        header_bytes: usize,
    ) {
        let has_bigs = use_bigs && !self.bigs.is_empty();
        let n = ordinary.len();
        if n == 0 {
            if has_bigs {
                for i in 0..self.bigs.len() {
                    let r = self.bigs[i].1;
                    big(out, bitstream, &r, payload, header_bytes);
                }
            }
            return;
        }
        self.reset_placed(n);
        let mut tree_size = 0usize;
        let mut room = payload - (out.written() + header_bytes) % payload;
        let (mut front, mut next_big) = (0usize, 0usize);
        for _ in 0..n {
            front = self.advance_front(front, n);
            if has_bigs {
                while next_big < self.bigs.len() && self.bigs[next_big].0 <= front {
                    let r = self.bigs[next_big].1;
                    big(out, bitstream, &r, payload, header_bytes);
                    room = payload - (out.written() + header_bytes) % payload;
                    next_big += 1;
                }
            }
            let r_front = ordinary[front];
            // Fast path (~95% of records): the lowest-index unplaced record fits directly
            // without leaving a 4-byte dead tail, skipping segment-tree query and update.
            if r_front.size <= room && room - r_front.size != 4 {
                self.mark_placed(front);
                front += 1;
                out.copy(bitstream, r_front.offset, r_front.size);
                room -= r_front.size;
                if room == 0 {
                    room = payload;
                }
                continue;
            }
            if tree_size == 0 {
                tree_size = self.build_fits_from(ordinary, front);
            }
            loop {
                if r_front.size <= room && room - r_front.size != 4 {
                    self.mark_placed(front);
                    front += 1;
                    out.copy(bitstream, r_front.offset, r_front.size);
                    room -= r_front.size;
                    if room == 0 {
                        room = payload;
                    }
                    break;
                }
                let words = room >> 2;
                let front_u32 = front as u32;
                let mut chosen = self.fitting_live(ordinary, tree_size, words, front_u32);
                if chosen != u32::MAX && room - ordinary[chosen as usize].size == 4 {
                    let exact = self.exact_live(tree_size, words, front_u32);
                    let smaller = if room >= 16 {
                        self.fitting_live(ordinary, tree_size, (room - 8) >> 2, front_u32)
                    } else {
                        u32::MAX
                    };
                    chosen = exact.min(smaller);
                }
                if chosen == u32::MAX {
                    out.pad(room);
                    room = payload;
                    continue;
                }
                let idx = chosen as usize;
                let r = ordinary[idx];
                self.mark_placed(idx);
                let b = r.size >> 2;
                debug_assert_eq!(self.head[b], chosen);
                let mut h = self.next[idx];
                while h != u32::MAX && (h < front_u32 || self.is_placed(h as usize)) {
                    h = self.next[h as usize];
                }
                self.update_bucket(tree_size, b, h);
                if idx == front {
                    front += 1;
                }
                out.copy(bitstream, r.offset, r.size);
                room -= r.size;
                if room == 0 {
                    room = payload;
                }
                break;
            }
        }
        if has_bigs {
            for i in next_big..self.bigs.len() {
                let r = self.bigs[i].1;
                big(out, bitstream, &r, payload, header_bytes);
            }
        }
    }
}

pub(super) fn big(
    out: &mut impl Sink,
    bitstream: &[u8],
    r: &Record,
    payload: usize,
    header_bytes: usize,
) {
    let room = payload - (out.written() + header_bytes) % payload;
    if r.size % payload == room - 4 {
        out.pad(8);
    }
    out.copy(bitstream, r.offset, r.size);
}

/// Packs `ordinary` first-fit using the thread's reusable scratch buffers.
pub(super) fn first_fit(
    out: &mut impl Sink,
    bitstream: &[u8],
    ordinary: &[Record],
    payload: usize,
    header_bytes: usize,
) {
    SCRATCH.with(|cell| {
        cell.borrow_mut()
            .first_fit_inner(out, bitstream, ordinary, false, payload, header_bytes);
    });
}

/// Sorts the fine records (`r.index >= coarse`) by `(steps[r.index], r.index)`
/// in O(N + bands) via counting sort (preserving exact stable order even for
/// unsorted inputs) and packs them with first-fit.
#[allow(clippy::too_many_arguments)]
pub(super) fn pack_row_order(
    out: &mut impl Sink,
    bitstream: &[u8],
    all: &[Record],
    coarse: u32,
    steps: &[u16],
    ordinary: &mut Vec<Record>,
    payload: usize,
    header_bytes: usize,
) -> Result<()> {
    SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let FrameScratch {
            counts,
            bounds,
            sorted,
            bigs,
            ..
        } = &mut *scratch;
        counts.clear();
        let mut max_step = 0usize;
        let mut fine_count = 0usize;
        let mut prev_index = 0u32;
        let mut by_index = true;
        let mut any_big = false;
        let max_ordinary = payload.saturating_sub(8);
        for r in all.iter().filter(|r| r.index >= coarse) {
            let step = *steps
                .get(r.index as usize)
                .context("PyroWave block index exceeds the picture")?
                as usize;
            if fine_count > 0 && r.index < prev_index {
                by_index = false;
            }
            prev_index = r.index;
            fine_count += 1;
            if r.size > max_ordinary {
                any_big = true;
            }
            if step >= counts.len() {
                counts.resize(step + 1, 0);
            }
            counts[step] += 1;
            max_step = max_step.max(step);
        }
        if fine_count == 0 {
            return Ok(());
        }
        let bands = max_step + 1;
        bounds.clear();
        if !by_index {
            bounds.reserve(bands);
        }
        let mut running = 0usize;
        for count in counts.iter_mut().take(bands) {
            let c = *count;
            *count = running;
            if !by_index {
                bounds.push((running, running + c));
            }
            running += c;
        }
        let empty = Record {
            offset: 0,
            size: 0,
            index: 0,
        };
        bigs.clear();
        if !any_big {
            // Common path: scatter directly into `ordinary`, skipping the `sorted` copy pass.
            ordinary.clear();
            ordinary.resize(fine_count, empty);
            for &r in all.iter().filter(|r| r.index >= coarse) {
                let step = steps[r.index as usize] as usize;
                let dst = counts[step];
                counts[step] = dst + 1;
                ordinary[dst] = r;
            }
            if !by_index {
                for &(start, end) in bounds.iter() {
                    if end - start > 1 && !ordinary[start..end].is_sorted_by_key(|r| r.index) {
                        ordinary[start..end].sort_by_key(|r| r.index);
                    }
                }
            }
        } else {
            sorted.clear();
            sorted.resize(fine_count, empty);
            for &r in all.iter().filter(|r| r.index >= coarse) {
                let step = steps[r.index as usize] as usize;
                let dst = counts[step];
                counts[step] = dst + 1;
                sorted[dst] = r;
            }
            if !by_index {
                for &(start, end) in bounds.iter() {
                    if end - start > 1 && !sorted[start..end].is_sorted_by_key(|r| r.index) {
                        sorted[start..end].sort_by_key(|r| r.index);
                    }
                }
            }
            ordinary.clear();
            for &r in sorted.iter() {
                if r.size > max_ordinary {
                    bigs.push((ordinary.len(), r));
                } else {
                    ordinary.push(r);
                }
            }
        }
        scratch.first_fit_inner(out, bitstream, ordinary, any_big, payload, header_bytes);
        Ok(())
    })
}
