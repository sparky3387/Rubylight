//! HUD mask rate-limiting, letterboxed placement onto the picture, and morphological shaping.

use std::borrow::Cow;

use rubylight_protocol::frame_warp::Mask;

/// How often a changed HUD mask may be sent.
const MASK_EVERY_US: u64 = 1_000_000;
/// A mask that differs from the last sent in fewer cells than this is not sent.
const MASK_CHANGE: usize = 16;

/// Decides which HUD masks go out.
#[derive(Debug, Default)]
pub(super) struct MaskTracker {
    generation: u16,
    pub(super) sent: Option<Mask>,
    sent_at_us: Option<u64>,
    pub(super) pending: Option<Vec<u8>>,
}

impl MaskTracker {
    /// Sends the last mask again, scaled down to `max_width` if needed (a client
    /// that asked for width 0 receives no mask).
    pub(super) fn resend(&mut self, max_width: u16) {
        if max_width == 0 {
            self.pending = None;
            return;
        }
        let Some(mask) = self.sent.as_ref() else {
            return;
        };
        if mask.width <= max_width {
            self.pending = mask.encode();
            return;
        }
        let mut mask = mask.clone();
        while mask.width > max_width {
            mask = mask.halved();
        }
        self.queue(mask, None);
    }

    pub(super) fn clear_pending(&mut self) {
        self.pending = None;
    }

    fn queue(&mut self, mut mask: Mask, now_us: Option<u64>) {
        self.generation = self.generation.wrapping_add(1);
        mask.generation = self.generation;
        let mut wire = mask.encode();
        while wire.is_none() && mask.width > 1 {
            mask = mask.halved();
            wire = mask.encode();
        }
        let Some(wire) = wire else { return };
        self.pending = Some(wire);
        self.sent = Some(mask);
        if let Some(now_us) = now_us {
            self.sent_at_us = Some(now_us);
        }
    }

    /// A HUD mask, already shaped ([`shape`]).
    pub(super) fn offer(&mut self, shaped: &Mask, max_width: u16, now_us: u64) {
        let mut mask = Cow::Borrowed(shaped);
        while mask.width > max_width.max(1) {
            mask = Cow::Owned(mask.halved());
        }
        if let Some(sent) = &self.sent {
            if self
                .sent_at_us
                .is_some_and(|at| now_us.saturating_sub(at) < MASK_EVERY_US)
            {
                return;
            }
            if sent.width == mask.width
                && sent.height == mask.height
                && sent.is_clear() == mask.is_clear()
            {
                let changed: usize = sent
                    .words
                    .iter()
                    .zip(&mask.words)
                    .map(|(a, b)| (a ^ b).count_ones() as usize)
                    .sum();
                if changed < MASK_CHANGE {
                    return;
                }
            }
        } else if mask.is_clear() {
            return;
        }
        self.queue(mask.into_owned(), Some(now_us));
    }
}

/// Where the GPU's HUD grid, laid over the capture, lies on the stream's picture, which the
/// client masks: a capture of another shape is letterboxed into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub picture: (u16, u16),
    /// Where the capture sits in the picture, `(x, y, width, height)`
    /// ([`crate::display_policy::letterbox`]); the rest is black bars.
    pub content: (u16, u16, u16, u16),
    /// The size of the mask the client gets, or 0 wide for none: its cells cover the picture.
    pub mask: (u16, u16),
}

impl Placement {
    /// `grid`, over the capture, as the client's mask over the picture: a cell is HUD where a
    /// grid cell whose centre falls in it is (as [`Mask::halved`] would make it), or, when none
    /// does, the grid cell under its centre. The bars count as HUD, so they hold still and the
    /// picture is not shifted in from them. A grid over the whole picture at the mask's size
    /// is already that mask.
    pub fn place<'a>(&self, grid: &'a Mask) -> Cow<'a, Mask> {
        let (x0, y0, cw, ch) = self.content;
        let (mw, mh) = self.mask;
        if (x0, y0, cw, ch) == (0, 0, self.picture.0, self.picture.1)
            && (grid.width, grid.height) == (mw, mh)
        {
            return Cow::Borrowed(grid);
        }
        let mut out = Mask::new(grid.generation, mw, mh);
        if grid.width == 0 || grid.height == 0 || cw == 0 || ch == 0 {
            return Cow::Owned(out);
        }
        let across: Vec<_> = (0..mw)
            .map(|x| grid_cells(x, mw, self.picture.0, x0, cw, grid.width))
            .collect();
        let mut row = vec![false; usize::from(grid.width)];
        for y in 0..mh {
            let Some(rows) = grid_cells(y, mh, self.picture.1, y0, ch, grid.height) else {
                (0..mw).for_each(|x| out.set(x, y, true));
                continue;
            };
            for (gx, hud) in (0..grid.width).zip(row.iter_mut()) {
                *hud = rows.clone().any(|gy| grid.get(gx, gy));
            }
            for (x, columns) in (0..mw).zip(&across) {
                let hud = columns.as_ref().is_none_or(|columns| {
                    row[usize::from(columns.start)..usize::from(columns.end)].contains(&true)
                });
                if hud {
                    out.set(x, y, true);
                }
            }
        }
        Cow::Owned(out)
    }
}

/// Along one axis, the grid cells a mask cell takes ([`Placement::place`]): mask cell `cell` of
/// `cells` over `picture` pixels, and `grid` cells over the `length` pixels from `start`. `None`
/// when the cell reaches past them, into a bar.
fn grid_cells(
    cell: u16,
    cells: u16,
    picture: u16,
    start: u16,
    length: u16,
    grid: u16,
) -> Option<std::ops::Range<u16>> {
    let (cell, cells, picture) = (u64::from(cell), u64::from(cells), u64::from(picture));
    let (start, length, grid) = (u64::from(start), u64::from(length), u64::from(grid));
    let (a, b) = (cell * picture / cells, (cell + 1) * picture / cells);
    if a < start || b > start + length {
        return None;
    }
    // Grid cell k's centre is (2k + 1) * length / (2 * grid) pixels from the start: the first
    // whose centre is at `p` or past it.
    let first = |p: u64| {
        (2 * grid * (p - start))
            .saturating_sub(length)
            .div_ceil(2 * length)
            .min(grid)
    };
    let (low, high) = (first(a), first(b));
    let (low, high) = if low < high {
        (low, high)
    } else {
        let at = ((a + b - 2 * start) * grid / (2 * length)).min(grid - 1);
        (at, at + 1)
    };
    Some(low as u16..high as u16)
}

/// The thumbnail pixels whose centre falls in a HUD cell of `mask`, row by row.
pub fn hud_pixels(mask: &Mask, (width, height): (usize, usize)) -> Vec<bool> {
    let (mw, mh) = (usize::from(mask.width), usize::from(mask.height));
    let mut out = vec![false; width * height];
    if mw == 0 || mh == 0 {
        return out;
    }
    for y in 0..height {
        let cy = ((2 * y + 1) * mh / (2 * height)).min(mh - 1);
        for x in 0..width {
            let cx = ((2 * x + 1) * mw / (2 * width)).min(mw - 1);
            out[y * width + x] = mask.get(cx as u16, cy as u16);
        }
    }
    out
}

/// Merges CPU-tracked persistent still pixels inside the central reticle zone (`44%..56%` on
/// both axes) into `mask` so crisp 1-2 px crosshairs that fall below the GPU cell texture floor
/// still stay anchored while the camera turns.
pub fn merge_center_reticle(mask: &mut Mask, still_size: (usize, usize), still: &[bool]) {
    let (tw, th) = still_size;
    let (mw, mh) = (usize::from(mask.width), usize::from(mask.height));
    if tw == 0 || th == 0 || mw == 0 || mh == 0 || still.len() != tw * th {
        return;
    }
    let x0 = (tw * 44) / 100;
    let x1 = ((tw * 56) / 100).max(x0 + 1).min(tw);
    let y0 = (th * 44) / 100;
    let y1 = ((th * 56) / 100).max(y0 + 1).min(th);
    for y in y0..y1 {
        let my0 = ((y * mh) / th).min(mh - 1);
        let my1 = ((y + 1) * mh).div_ceil(th).max(my0 + 1).min(mh);
        let row = y * tw;
        for x in x0..x1 {
            if still[row + x] {
                let mx0 = ((x * mw) / tw).min(mw - 1);
                let mx1 = ((x + 1) * mw).div_ceil(tw).max(mx0 + 1).min(mw);
                for my in my0..my1 {
                    for mx in mx0..mx1 {
                        mask.set(mx as u16, my as u16, true);
                    }
                }
            }
        }
    }
}

/// HUD pieces up to twice this share of the picture's height apart are joined into one region
/// (16 pixels each way at 1080p). A translucent HUD, grey text on a panel or a ring of icons,
/// changes with the scene behind it, so the GPU finds it only where it is nearly opaque, in
/// pieces; left in pieces, it would break up as the scene shifts between them.
const JOIN_HEIGHT: f32 = 0.015;

/// The mask the client gets from the GPU's HUD cells: pieces close together joined
/// ([`JOIN_HEIGHT`]), then grown by one cell all round, since the HUD's anti-aliased edges change
/// a little with what is behind them and left out they would shift with the scene.
pub fn shape(mask: &Mask) -> Mask {
    let width = usize::from(mask.width);
    let height = usize::from(mask.height);
    if width == 0 || height == 0 {
        return Mask::new(mask.generation, mask.width, mask.height);
    }
    let stride32 = Mask::stride(mask.width);
    let stride64 = width.div_ceil(64);
    let tail_bits = width & 63;
    let tail_mask = if tail_bits == 0 {
        u64::MAX
    } else {
        (1u64 << tail_bits) - 1
    };

    // Pack `Mask::words` (`u32`) into `u64` bit-rows, masking any stray bits >= `width`.
    let mut buf = vec![0u64; stride64 * height];
    let mut any_set = false;
    for y in 0..height {
        let src_base = y * stride32;
        let dst_row = &mut buf[y * stride64..(y + 1) * stride64];
        for (w64, dst) in dst_row.iter_mut().enumerate() {
            let idx = src_base + w64 * 2;
            let lo = u64::from(mask.words.get(idx).copied().unwrap_or(0));
            let hi = if w64 * 2 + 1 < stride32 {
                u64::from(mask.words.get(idx + 1).copied().unwrap_or(0))
            } else {
                0
            };
            let word = lo | (hi << 32);
            *dst = word;
            any_set |= word != 0;
        }
        let last = &mut dst_row[stride64 - 1];
        *last &= tail_mask;
        // Recompute `any_set` cleanly if the only set bits were out-of-range tail bits.
    }
    if any_set {
        any_set = buf.iter().any(|&w| w != 0);
    }
    if !any_set {
        return Mask::new(mask.generation, mask.width, mask.height);
    }

    let join = (f32::from(mask.height) * JOIN_HEIGHT).round() as usize;
    if join > 0 {
        // Morphological closing: dilate, then erode (dual: invert -> dilate -> invert).
        // Nothing spreads from past the edges, so a HUD at an edge keeps its size.
        dilate_bits(&mut buf, stride64, height, join, tail_mask);
        invert_bits(&mut buf, stride64, tail_mask);
        dilate_bits(&mut buf, stride64, height, join, tail_mask);
        invert_bits(&mut buf, stride64, tail_mask);
    }
    dilate_bits(&mut buf, stride64, height, 1, tail_mask);

    let mut words = vec![0u32; stride32 * height];
    for y in 0..height {
        let src_row = &buf[y * stride64..(y + 1) * stride64];
        let dst_row = &mut words[y * stride32..(y + 1) * stride32];
        for (w64, &word) in src_row.iter().enumerate() {
            dst_row[w64 * 2] = word as u32;
            if w64 * 2 + 1 < stride32 {
                dst_row[w64 * 2 + 1] = (word >> 32) as u32;
            }
        }
    }
    Mask {
        generation: mask.generation,
        width: mask.width,
        height: mask.height,
        words,
    }
}

/// Bitwise inversion over valid columns `[0..width)`, keeping out-of-range tail bits `0`.
fn invert_bits(buf: &mut [u64], stride64: usize, tail_mask: u64) {
    for row in buf.chunks_exact_mut(stride64) {
        for word in &mut row[..stride64 - 1] {
            *word = !*word;
        }
        row[stride64 - 1] = !row[stride64 - 1] & tail_mask;
    }
}

/// Separable square dilation of radius `reach` on packed `u64` bit-rows, in place.
fn dilate_bits(buf: &mut [u64], stride64: usize, height: usize, reach: usize, tail_mask: u64) {
    if reach == 0 || stride64 == 0 || height == 0 {
        return;
    }
    dilate_horiz_inplace(buf, stride64, reach, tail_mask);
    dilate_vert_inplace(buf, stride64, height, reach);
}

/// Binary-doubling left shift-OR over `0..=r` (`1 <= r <= 63`), returning the upper 64 bits.
#[inline(always)]
fn smear_shl(v: u128, r: u32) -> u64 {
    let mut acc = v;
    let mut span = 1u32;
    let target = r + 1;
    while span * 2 <= target {
        acc |= acc << span;
        span *= 2;
    }
    let rem = target - span;
    if rem > 0 {
        acc |= acc << rem;
    }
    (acc >> 64) as u64
}

/// Binary-doubling right shift-OR over `0..=r` (`1 <= r <= 63`), returning the lower 64 bits.
#[inline(always)]
fn smear_shr(v: u128, r: u32) -> u64 {
    let mut acc = v;
    let mut span = 1u32;
    let target = r + 1;
    while span * 2 <= target {
        acc |= acc >> span;
        span *= 2;
    }
    let rem = target - span;
    if rem > 0 {
        acc |= acc >> rem;
    }
    acc as u64
}

fn dilate_horiz_inplace(buf: &mut [u64], stride64: usize, reach: usize, tail_mask: u64) {
    let mut stack_row = [0u64; 32];
    let mut heap_row = Vec::new();
    let tmp = if stride64 <= stack_row.len() {
        &mut stack_row[..stride64]
    } else {
        heap_row.resize(stride64, 0);
        heap_row.as_mut_slice()
    };

    let mut remaining = reach;
    while remaining > 0 {
        let r = remaining.min(63) as u32;
        remaining -= r as usize;
        match r {
            1 => {
                for row in buf.chunks_exact_mut(stride64) {
                    if row.iter().all(|&w| w == 0) {
                        continue;
                    }
                    tmp.copy_from_slice(row);
                    for w in 0..stride64 {
                        let prev = if w > 0 { tmp[w - 1] } else { 0 };
                        let cur = tmp[w];
                        let next = if w + 1 < stride64 { tmp[w + 1] } else { 0 };
                        row[w] = cur | (cur << 1) | (prev >> 63) | (cur >> 1) | (next << 63);
                    }
                    row[stride64 - 1] &= tail_mask;
                }
            }
            4 => {
                for row in buf.chunks_exact_mut(stride64) {
                    if row.iter().all(|&w| w == 0) {
                        continue;
                    }
                    tmp.copy_from_slice(row);
                    for w in 0..stride64 {
                        let prev = if w > 0 { tmp[w - 1] } else { 0 };
                        let cur = tmp[w];
                        let next = if w + 1 < stride64 { tmp[w + 1] } else { 0 };
                        let mut l = (u128::from(cur) << 64) | u128::from(prev);
                        l |= l << 1;
                        l |= l << 2;
                        l |= l << 1;
                        let mut ri = (u128::from(next) << 64) | u128::from(cur);
                        ri |= ri >> 1;
                        ri |= ri >> 2;
                        ri |= ri >> 1;
                        row[w] = (l >> 64) as u64 | ri as u64;
                    }
                    row[stride64 - 1] &= tail_mask;
                }
            }
            8 => {
                for row in buf.chunks_exact_mut(stride64) {
                    if row.iter().all(|&w| w == 0) {
                        continue;
                    }
                    tmp.copy_from_slice(row);
                    for w in 0..stride64 {
                        let prev = if w > 0 { tmp[w - 1] } else { 0 };
                        let cur = tmp[w];
                        let next = if w + 1 < stride64 { tmp[w + 1] } else { 0 };
                        let mut l = (u128::from(cur) << 64) | u128::from(prev);
                        l |= l << 1;
                        l |= l << 2;
                        l |= l << 4;
                        l |= l << 1;
                        let mut ri = (u128::from(next) << 64) | u128::from(cur);
                        ri |= ri >> 1;
                        ri |= ri >> 2;
                        ri |= ri >> 4;
                        ri |= ri >> 1;
                        row[w] = (l >> 64) as u64 | ri as u64;
                    }
                    row[stride64 - 1] &= tail_mask;
                }
            }
            _ => {
                for row in buf.chunks_exact_mut(stride64) {
                    if row.iter().all(|&w| w == 0) {
                        continue;
                    }
                    tmp.copy_from_slice(row);
                    for w in 0..stride64 {
                        let prev = if w > 0 { tmp[w - 1] } else { 0 };
                        let cur = tmp[w];
                        let next = if w + 1 < stride64 { tmp[w + 1] } else { 0 };
                        let left = smear_shl((u128::from(cur) << 64) | u128::from(prev), r);
                        let right = smear_shr((u128::from(next) << 64) | u128::from(cur), r);
                        row[w] = left | right;
                    }
                    row[stride64 - 1] &= tail_mask;
                }
            }
        }
    }
}

/// In-place vertical dilation of radius `reach` on packed `u64` rows using a 1-row pass for
/// `reach == 1` and a rolling 4-block van Herk / Gil-Werman pass (3 ORs per row, O(1) in `reach`)
/// for `reach > 1`.
fn dilate_vert_inplace(buf: &mut [u64], stride64: usize, height: usize, reach: usize) {
    if height <= 1 || reach == 0 {
        return;
    }
    if reach == 1 {
        let mut stack = [0u64; 64];
        let mut heap = Vec::new();
        let scratch = if stride64 * 2 <= stack.len() {
            &mut stack[..stride64 * 2]
        } else {
            heap.resize(stride64 * 2, 0);
            heap.as_mut_slice()
        };
        let (prev_row, cur_row) = scratch.split_at_mut(stride64);
        prev_row.fill(0);
        cur_row.copy_from_slice(&buf[..stride64]);
        for y in 0..height - 1 {
            let dst_base = y * stride64;
            let nxt_base = (y + 1) * stride64;
            for w in 0..stride64 {
                let c = cur_row[w];
                let n = buf[nxt_base + w];
                buf[dst_base + w] = prev_row[w] | c | n;
                prev_row[w] = c;
                cur_row[w] = n;
            }
        }
        let last_base = (height - 1) * stride64;
        for w in 0..stride64 {
            buf[last_base + w] = prev_row[w] | cur_row[w];
        }
        return;
    }
    if reach >= height - 1 {
        let mut stack = [0u64; 32];
        let mut heap = Vec::new();
        let all = if stride64 <= stack.len() {
            &mut stack[..stride64]
        } else {
            heap.resize(stride64, 0);
            heap.as_mut_slice()
        };
        all.fill(0);
        for row in buf.chunks_exact(stride64) {
            for (dst, &src) in all.iter_mut().zip(row) {
                *dst |= src;
            }
        }
        for row in buf.chunks_exact_mut(stride64) {
            row.copy_from_slice(all);
        }
        return;
    }

    let win = 2 * reach + 1;
    let block_words = win * stride64;
    let total_scratch = block_words * 4;
    let mut stack = [0u64; 1024];
    let mut heap = Vec::new();
    let scratch = if total_scratch <= stack.len() {
        &mut stack[..total_scratch]
    } else {
        heap.resize(total_scratch, 0);
        heap.as_mut_slice()
    };
    let (s0, rest) = scratch.split_at_mut(block_words);
    let (s1, rest) = rest.split_at_mut(block_words);
    let (s2, s3) = rest.split_at_mut(block_words);
    let mut prev_bwd = s0;
    let mut cur_bwd = s1;
    let mut cur_fwd = s2;
    let mut next_fwd = s3;

    let build_fwd = |src: &[u64], start: usize, end: usize, dst: &mut [u64]| {
        let len = end - start;
        if len == 0 {
            return;
        }
        dst[..stride64].copy_from_slice(&src[start * stride64..(start + 1) * stride64]);
        for i in 1..len {
            let src_row = &src[(start + i) * stride64..(start + i + 1) * stride64];
            let (prev_slice, cur_slice) =
                dst[(i - 1) * stride64..(i + 1) * stride64].split_at_mut(stride64);
            for ((d, &p), &s) in cur_slice.iter_mut().zip(prev_slice.iter()).zip(src_row) {
                *d = p | s;
            }
        }
    };

    let build_bwd = |src: &[u64], start: usize, end: usize, dst: &mut [u64]| {
        let len = end - start;
        if len == 0 {
            return;
        }
        let last = len - 1;
        dst[last * stride64..(last + 1) * stride64]
            .copy_from_slice(&src[(end - 1) * stride64..end * stride64]);
        for i in (0..last).rev() {
            let src_row = &src[(start + i) * stride64..(start + i + 1) * stride64];
            let (cur_slice, next_slice) =
                dst[i * stride64..(i + 2) * stride64].split_at_mut(stride64);
            for ((d, &n), &s) in cur_slice.iter_mut().zip(next_slice.iter()).zip(src_row) {
                *d = n | s;
            }
        }
    };

    let num_blocks = height.div_ceil(win);
    build_fwd(buf, 0, win.min(height), cur_fwd);

    for k in 0..num_blocks {
        let block_start = k * win;
        let block_end = (block_start + win).min(height);
        build_bwd(buf, block_start, block_end, cur_bwd);
        if block_end < height {
            build_fwd(buf, block_end, (block_end + win).min(height), next_fwd);
        }

        for y in block_start..block_end {
            let lo = y.saturating_sub(reach);
            let hi = (y + reach).min(height - 1);
            let dst_row = &mut buf[y * stride64..(y + 1) * stride64];
            if lo < block_start {
                let prev_idx = lo - (block_start - win);
                let cur_idx = hi - block_start;
                let a = &prev_bwd[prev_idx * stride64..(prev_idx + 1) * stride64];
                let b = &cur_fwd[cur_idx * stride64..(cur_idx + 1) * stride64];
                for ((d, &x), &z) in dst_row.iter_mut().zip(a).zip(b) {
                    *d = x | z;
                }
            } else if hi < block_end {
                if lo == block_start {
                    let cur_idx = hi - block_start;
                    dst_row.copy_from_slice(&cur_fwd[cur_idx * stride64..(cur_idx + 1) * stride64]);
                } else {
                    let cur_idx = lo - block_start;
                    dst_row.copy_from_slice(&cur_bwd[cur_idx * stride64..(cur_idx + 1) * stride64]);
                }
            } else {
                let cur_idx = lo - block_start;
                let next_idx = hi - block_end;
                let a = &cur_bwd[cur_idx * stride64..(cur_idx + 1) * stride64];
                let b = &next_fwd[next_idx * stride64..(next_idx + 1) * stride64];
                for ((d, &x), &z) in dst_row.iter_mut().zip(a).zip(b) {
                    *d = x | z;
                }
            }
        }

        std::mem::swap(&mut prev_bwd, &mut cur_bwd);
        std::mem::swap(&mut cur_fwd, &mut next_fwd);
    }
}

#[cfg(test)]
mod reticle_tests {
    use super::*;

    #[test]
    fn center_reticle_merges_only_central_still_pixels() {
        let (tw, th) = (100, 100);
        let mut still = vec![false; tw * th];
        // A 1-pixel crosshair dot at centre (50, 50) and an outer stray pixel at (10, 10).
        still[50 * tw + 50] = true;
        still[10 * tw + 10] = true;
        let mut mask = Mask::new(0, 50, 50);
        merge_center_reticle(&mut mask, (tw, th), &still);
        assert!(mask.get(25, 25), "central reticle pixel must be masked");
        assert!(
            !mask.get(5, 5),
            "outer still pixel must not grow the HUD mask"
        );
    }

    #[test]
    fn center_reticle_fills_full_cell_footprint_at_higher_mask_resolution() {
        let (tw, th) = (256, 144);
        let mut still = vec![false; tw * th];
        // A 2x2 crosshair at thumbnail center (128..130, 72..74).
        for y in 72..74 {
            for x in 128..130 {
                still[y * tw + x] = true;
            }
        }
        // 4x finer mask (1024x576): every mapped cell across the 8x8 footprint must be solid.
        let mut mask = Mask::new(0, 1024, 576);
        merge_center_reticle(&mut mask, (tw, th), &still);
        for my in 288..296 {
            for mx in 512..520 {
                assert!(
                    mask.get(mx, my),
                    "gap in upscaled reticle mask at ({mx}, {my})"
                );
            }
        }
        assert!(!mask.get(511, 288) && !mask.get(520, 288));
    }

    #[test]
    fn center_reticle_covers_fractional_upper_cells_at_non_integer_ratio() {
        // Non-integer scaling: 256x144 thumbnail -> 960x540 mask (3.75x on both axes).
        // Single still thumbnail pixel at (128, 72) spans [480.0, 483.75) x [270.0, 273.75),
        // which must cover cells 480..484 and 270..274 (not truncate 483 / 273 via floor div).
        let (tw, th) = (256, 144);
        let mut still = vec![false; tw * th];
        still[72 * tw + 128] = true;
        let mut mask = Mask::new(0, 960, 540);
        merge_center_reticle(&mut mask, (tw, th), &still);
        for my in 270..274 {
            for mx in 480..484 {
                assert!(
                    mask.get(mx, my),
                    "fractional upper reticle cell omitted at ({mx}, {my})"
                );
            }
        }
        assert!(!mask.get(479, 270));
        assert!(!mask.get(484, 270));
        assert!(!mask.get(480, 269));
        assert!(!mask.get(480, 274));
    }

    #[test]
    fn small_mask_clearing_to_empty_is_not_suppressed_by_change_threshold() {
        let mut tracker = MaskTracker::default();
        let mut small = Mask::new(0, 64, 36);
        // Only 4 cells set (< MASK_CHANGE = 16).
        for x in 30..34 {
            small.set(x, 18, true);
        }
        tracker.offer(&small, 64, 0);
        assert!(tracker.pending.take().is_some(), "initial small mask sends");
        // Clearing those 4 cells after the rate limit must still send the cleared mask.
        let empty = Mask::new(0, 64, 36);
        tracker.offer(&empty, 64, MASK_EVERY_US + 1);
        assert!(
            tracker.pending.take().is_some(),
            "clearing a small HUD mask must not be suppressed"
        );
    }

    /// Reference `Vec<bool>` morphological implementation used to verify bit-exact parity.
    fn shape_reference(mask: &Mask) -> Mask {
        fn spread_ref(line: &[bool], reach: usize, value: bool, mut put: impl FnMut(usize)) {
            let n = line.len();
            let mut count = line[..reach.min(n)].iter().filter(|&&v| v == value).count();
            for i in 0..n {
                if i + reach < n && line[i + reach] == value {
                    count += 1;
                }
                if i > reach && line[i - reach - 1] == value {
                    count -= 1;
                }
                if count > 0 && line[i] != value {
                    put(i);
                }
            }
        }
        fn grow_ref(cells: &mut [bool], width: usize, reach: usize, value: bool) {
            if width == 0 {
                return;
            }
            let mut line = Vec::with_capacity(width);
            for row in cells.chunks_exact_mut(width) {
                line.clear();
                line.extend_from_slice(row);
                spread_ref(&line, reach, value, |x| row[x] = value);
            }
            let before = cells.to_vec();
            let height = cells.len() / width;
            let mut counts = vec![0usize; width];
            let count = |counts: &mut [usize], y: usize, add: bool| {
                for (count, &cell) in counts.iter_mut().zip(&before[y * width..(y + 1) * width]) {
                    if cell == value {
                        if add {
                            *count += 1;
                        } else {
                            *count -= 1;
                        }
                    }
                }
            };
            for y in 0..reach.min(height) {
                count(&mut counts, y, true);
            }
            for y in 0..height {
                if y + reach < height {
                    count(&mut counts, y + reach, true);
                }
                if y > reach {
                    count(&mut counts, y - reach - 1, false);
                }
                for (cell, &count) in cells[y * width..(y + 1) * width].iter_mut().zip(&counts) {
                    if count > 0 {
                        *cell = value;
                    }
                }
            }
        }
        let width = usize::from(mask.width);
        let mut cells: Vec<bool> = (0..mask.height)
            .flat_map(|y| (0..mask.width).map(move |x| mask.get(x, y)))
            .collect();
        let join = (f32::from(mask.height) * JOIN_HEIGHT).round() as usize;
        if join > 0 && cells.contains(&true) {
            grow_ref(&mut cells, width, join, true);
            grow_ref(&mut cells, width, join, false);
        }
        grow_ref(&mut cells, width, 1, true);
        let mut out = Mask::new(mask.generation, mask.width, mask.height);
        for (i, _) in cells.iter().enumerate().filter(|(_, set)| **set) {
            out.set((i % width) as u16, (i / width) as u16, true);
        }
        out
    }

    #[test]
    fn packed_bitwise_shape_matches_reference_across_sizes_edges_and_random_masks() {
        let mut seed = 0x51a7_cafeu64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        // Cover empty, tiny, word-boundary (31/32/33/63/64/65/127/128/129), and production sizes.
        let dims: &[(u16, u16)] = &[
            (0, 0),
            (1, 1),
            (7, 5),
            (31, 33),
            (32, 64),
            (33, 65),
            (63, 70),
            (64, 100),
            (65, 130),
            (127, 135),
            (128, 140),
            (129, 200),
            (256, 144),
            (480, 270),
        ];

        for &(w, h) in dims {
            // 1. Empty mask (plus stray out-of-range tail bits when w % 32 != 0).
            let mut empty = Mask::new(3, w, h);
            if w > 0 && h > 0 && w % 32 != 0 {
                let stride = Mask::stride(w);
                for y in 0..usize::from(h) {
                    empty.words[y * stride + stride - 1] |= !0u32 << (w % 32);
                }
            }
            assert_eq!(shape(&empty), shape_reference(&empty), "empty {w}x{h}");

            if w == 0 || h == 0 {
                continue;
            }

            // 2. Corners and edges (ensures erosion never shrinks away from mask borders).
            let mut edge = Mask::new(4, w, h);
            edge.set(0, 0, true);
            edge.set(w - 1, 0, true);
            edge.set(0, h - 1, true);
            edge.set(w - 1, h - 1, true);
            for x in 0..w.min(12) {
                edge.set(x, 0, true);
                edge.set(w - 1 - x, h - 1, true);
            }
            for y in 0..h.min(12) {
                edge.set(0, y, true);
                edge.set(w - 1, h - 1 - y, true);
            }
            assert_eq!(shape(&edge), shape_reference(&edge), "edge {w}x{h}");

            // 3. Random sparse + dense clusters.
            for density in [15u64, 4u64] {
                let mut rand_mask = Mask::new(5, w, h);
                for y in 0..h {
                    for x in 0..w {
                        if next() % density == 0 {
                            rand_mask.set(x, y, true);
                        }
                    }
                }
                assert_eq!(
                    shape(&rand_mask),
                    shape_reference(&rand_mask),
                    "random {w}x{h} density={density}"
                );
            }
        }
    }
}
