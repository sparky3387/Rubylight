//! Intensity profile extraction, detrending, normalised correlation, and sub-pixel refinement.

use super::{GRID, Place, Thumbnail};

/// Correlation a cell needs to count.
const MIN_CORRELATION: f32 = 0.6;
/// How much a cell's best shift must beat any other more than 2 pixels away.
const MIN_UNIQUENESS: f32 = 0.04;
/// Profile variance below this is a flat cell (sky, a wall in shadow).
const MIN_VARIANCE: f32 = 0.5;
/// Moving-average half-window used by [`detrend`].
const DETREND_RADIUS: usize = 6;
/// Precomputed reciprocals `1.0 / k` for moving-average window lengths `1..=13`.
const INV: [f32; 14] = [
    0.0,
    1.0,
    1.0 / 2.0,
    1.0 / 3.0,
    1.0 / 4.0,
    1.0 / 5.0,
    1.0 / 6.0,
    1.0 / 7.0,
    1.0 / 8.0,
    1.0 / 9.0,
    1.0 / 10.0,
    1.0 / 11.0,
    1.0 / 12.0,
    1.0 / 13.0,
];

/// What a profile is built in ([`profile_rows_hud`], [`profile_columns_hud`]).
#[derive(Debug, Default)]
pub(super) struct Lines {
    /// Per sample of the profile: its pixels' sum, their count and the sum of their places
    /// across the profile.
    sums: Vec<(f32, u32, f32)>,
    /// Fast path when every sample in the profile had the same mean across-coordinate
    /// (HUD-free band): `(across_value, sample_count)`.
    uniform_across: Option<(f32, usize)>,
    prefix_u32: Vec<u32>,
    count: Vec<u32>,
    clean_u32: Vec<u32>,
    row_has_hud: Vec<bool>,
    win_sum: Vec<u32>,
    win_cnt: Vec<u32>,
    col_weight: Vec<u32>,
    col_at: Vec<f32>,
}

/// Into `out`: each row's profile over columns `x0..x1`, the columns taken `shift` to the right
/// (clamped at the edges): the mean of its pixels where `scene` (not the HUD), each less its
/// own column's moving average ([`detrend`]); NaN for a row of HUD only. Taking the average out
/// column by column leaves the profile of a whole picture as taking it out of the rows' means
/// would, and keeps a HUD from marking it: rows that a HUD covers half of are the mean of other
/// columns than their neighbours, at another level, and that step, standing where the HUD
/// stands in every capture, would hold the measured shift back.
#[cfg(test)]
pub(super) fn profile_rows<S: Fn(usize, usize) -> bool>(
    t: &Thumbnail,
    x0: usize,
    x1: usize,
    shift: isize,
    scene: S,
    lines: &mut Lines,
    out: &mut Vec<f32>,
) {
    let mut hud = Vec::with_capacity(t.width * t.height);
    let mut any_hud = false;
    for y in 0..t.height {
        for x in 0..t.width {
            let is_hud = !scene(x, y);
            any_hud |= is_hud;
            hud.push(is_hud);
        }
    }
    profile_rows_hud(
        t,
        x0,
        x1,
        shift,
        any_hud.then_some(hud.as_slice()),
        lines,
        out,
    );
}

/// [`profile_rows`] taking an optional row-major HUD mask slice (`true` = HUD pixel).
///
/// For HUD-free bands (or HUD-free columns inside a partially-masked band), detrending is linear,
/// so raw `u8` pixels are summed row-major into `u32` accumulators and detrended once per band
/// instead of once per column.
pub(super) fn profile_rows_hud(
    t: &Thumbnail,
    x0: usize,
    x1: usize,
    shift: isize,
    hud: Option<&[bool]>,
    lines: &mut Lines,
    out: &mut Vec<f32>,
) {
    let (w, h) = (t.width, t.height);
    if w == 0 || h == 0 || x0 >= x1 {
        out.clear();
        out.resize(h, f32::NAN);
        lines.uniform_across = Some((f32::NAN, h));
        return;
    }
    let last_u = w - 1;
    let last = last_u as isize;
    let n_cols = x1 - x0;
    let a = x0 as isize + shift;
    let b = x1 as isize + shift;
    let left_count = (0isize.min(b) - a).max(0) as usize;
    let mid_start = a.clamp(0, w as isize) as usize;
    let mid_end = b.clamp(0, w as isize) as usize;
    let right_count = (b - (w as isize).max(a)).max(0) as usize;
    debug_assert_eq!(left_count + (mid_end - mid_start) + right_count, n_cols);

    let sx_min = a.clamp(0, last) as usize;
    let sx_max = (b - 1).clamp(0, last) as usize;
    let span_w = sx_max - sx_min + 1;

    let Lines {
        sums,
        uniform_across,
        prefix_u32,
        clean_u32,
        row_has_hud,
        win_sum,
        win_cnt,
        col_weight,
        col_at,
        ..
    } = lines;

    // Identify rows in this band that contain any HUD pixel (row-major contiguous scan).
    let mut has_any_hud = false;
    if let Some(hud) = hud {
        row_has_hud.clear();
        row_has_hud.reserve(h);
        for y in 0..h {
            let dirty = hud[y * w + sx_min..=y * w + sx_max].contains(&true);
            has_any_hud |= dirty;
            row_has_hud.push(dirty);
        }
    }

    let half_w = w as f32 * 0.5;
    if !has_any_hud {
        clean_u32.clear();
        clean_u32.reserve(h);
        for y in 0..h {
            let row = &t.luma[y * w..(y + 1) * w];
            let mut s = 0u32;
            if left_count > 0 {
                s += u32::from(row[0]) * left_count as u32;
            }
            for &v in &row[mid_start..mid_end] {
                s += u32::from(v);
            }
            if right_count > 0 {
                s += u32::from(row[last_u]) * right_count as u32;
            }
            clean_u32.push(s);
        }
        detrend_u32_to_out(clean_u32, 1.0 / n_cols as f32, out, prefix_u32);
        let mut across_sum = 0.0f32;
        for x in x0..x1 {
            let sx = (x as isize + shift).clamp(0, last) as usize;
            across_sum += sx as f32 + 0.5 - half_w;
        }
        *uniform_across = Some((across_sum / n_cols as f32, h));
        return;
    }

    // HUD present in this band: maintain a rolling 13-row vertical window across all columns
    // in strictly contiguous row-major order (zero column-major strided accesses).
    let hud = hud.expect("has_any_hud implies hud is Some");
    *uniform_across = None;
    sums.clear();
    sums.reserve(h);

    col_weight.clear();
    col_at.clear();
    col_weight.reserve(span_w);
    col_at.reserve(span_w);
    let mut total_across = 0.0f32;
    for j in 0..span_w {
        let sx = sx_min + j;
        let wt = (usize::from(sx >= mid_start && sx < mid_end)
            + if sx == 0 { left_count } else { 0 }
            + if sx == last_u { right_count } else { 0 }) as u32;
        let at_w = (sx as f32 + 0.5 - half_w) * wt as f32;
        col_weight.push(wt);
        col_at.push(at_w);
        total_across += at_w;
    }

    win_sum.clear();
    win_cnt.clear();
    win_sum.resize(span_w, 0);
    win_cnt.resize(span_w, 0);
    let mut dirty_in_win = 0usize;

    let add_row =
        |ry: usize, win_sum: &mut [u32], win_cnt: &mut [u32], dirty_in_win: &mut usize| {
            let base = ry * w + sx_min;
            let lrow = &t.luma[base..base + span_w];
            if row_has_hud[ry] {
                *dirty_in_win += 1;
                let hrow = &hud[base..base + span_w];
                for ((s, c), (&lv, &is_hud)) in win_sum
                    .iter_mut()
                    .zip(win_cnt.iter_mut())
                    .zip(lrow.iter().zip(hrow))
                {
                    let ok = u32::from(!is_hud);
                    *s += u32::from(lv) * ok;
                    *c += ok;
                }
            } else {
                for ((s, c), &lv) in win_sum.iter_mut().zip(win_cnt.iter_mut()).zip(lrow) {
                    *s += u32::from(lv);
                    *c += 1;
                }
            }
        };
    let sub_row =
        |ry: usize, win_sum: &mut [u32], win_cnt: &mut [u32], dirty_in_win: &mut usize| {
            let base = ry * w + sx_min;
            let lrow = &t.luma[base..base + span_w];
            if row_has_hud[ry] {
                *dirty_in_win -= 1;
                let hrow = &hud[base..base + span_w];
                for ((s, c), (&lv, &is_hud)) in win_sum
                    .iter_mut()
                    .zip(win_cnt.iter_mut())
                    .zip(lrow.iter().zip(hrow))
                {
                    let ok = u32::from(!is_hud);
                    *s -= u32::from(lv) * ok;
                    *c -= ok;
                }
            } else {
                for ((s, c), &lv) in win_sum.iter_mut().zip(win_cnt.iter_mut()).zip(lrow) {
                    *s -= u32::from(lv);
                    *c -= 1;
                }
            }
        };

    for ry in 0..DETREND_RADIUS.min(h) {
        add_row(ry, win_sum, win_cnt, &mut dirty_in_win);
    }

    for y in 0..h {
        if y + DETREND_RADIUS < h {
            add_row(y + DETREND_RADIUS, win_sum, win_cnt, &mut dirty_in_win);
        }
        if y > DETREND_RADIUS {
            sub_row(y - DETREND_RADIUS - 1, win_sum, win_cnt, &mut dirty_in_win);
        }
        let a = y.saturating_sub(DETREND_RADIUS);
        let b = (y + DETREND_RADIUS + 1).min(h);
        let win_len = (b - a) as u32;
        let inv = INV[win_len as usize];
        let lrow = &t.luma[y * w + sx_min..y * w + sx_min + span_w];
        if dirty_in_win == 0 {
            let mut s_cur = 0u32;
            let mut s_win = 0u32;
            for ((&lv, &ws), &wt) in lrow.iter().zip(win_sum.iter()).zip(col_weight.iter()) {
                s_cur += u32::from(lv) * wt;
                s_win += ws * wt;
            }
            sums.push((
                s_cur as f32 - s_win as f32 * inv,
                n_cols as u32,
                total_across,
            ));
        } else {
            let mut row_sum = 0.0f32;
            let mut row_n = 0u32;
            let mut row_across = 0.0f32;
            for j in 0..span_w {
                if win_cnt[j] == win_len {
                    let wt = col_weight[j];
                    let val = f32::from(lrow[j]) - win_sum[j] as f32 * inv;
                    row_sum += val * wt as f32;
                    row_n += wt;
                    row_across += col_at[j];
                }
            }
            sums.push((row_sum, row_n, row_across));
        }
    }
    means(sums, out);
}

/// Into `out`: each column's profile over rows `y0..y1`, the rows taken `shift` lower (clamped
/// at the edges), as [`profile_rows_hud`] with each pixel less its own row's moving average; NaN
/// for a column of HUD only.
pub(super) fn profile_columns_hud(
    t: &Thumbnail,
    y0: usize,
    y1: usize,
    shift: isize,
    hud: Option<&[bool]>,
    lines: &mut Lines,
    out: &mut Vec<f32>,
) {
    let (w, h) = (t.width, t.height);
    if w == 0 || h == 0 || y0 >= y1 {
        out.clear();
        out.resize(w, f32::NAN);
        lines.uniform_across = Some((f32::NAN, w));
        return;
    }
    let last = h as isize - 1;
    let half_h = h as f32 * 0.5;

    let Lines {
        sums,
        uniform_across,
        prefix_u32,
        count,
        clean_u32,
        ..
    } = lines;

    clean_u32.clear();
    clean_u32.resize(w, 0);
    let mut clean_n = 0u32;
    let mut clean_across = 0.0f32;
    let mut dirty_rows = false;

    for y in y0..y1 {
        let sy = (y as isize + shift).clamp(0, last) as usize;
        let at = sy as f32 + 0.5 - half_h;
        let row_start = sy * w;
        let lrow = &t.luma[row_start..row_start + w];
        let row_has_hud = hud.is_some_and(|hud| hud[row_start..row_start + w].contains(&true));
        if !row_has_hud {
            for (dst, &v) in clean_u32.iter_mut().zip(lrow) {
                *dst += u32::from(v);
            }
            clean_n += 1;
            clean_across += at;
        } else {
            if !dirty_rows {
                dirty_rows = true;
                sums.clear();
                sums.resize(w, (0.0, 0, 0.0));
            }
            let hrow = &hud.expect("row_has_hud implies hud is Some")[row_start..row_start + w];
            detrend_u8_masked_gather(lrow, hrow, 1, at, sums, prefix_u32, count);
        }
    }

    if !dirty_rows {
        detrend_u32_to_out(clean_u32, 1.0 / clean_n as f32, out, prefix_u32);
        *uniform_across = Some((clean_across / clean_n as f32, w));
    } else {
        *uniform_across = None;
        if clean_n > 0 {
            detrend_u32_into_sums(clean_u32, clean_n, clean_across, sums, prefix_u32);
        }
        means(sums, out);
    }
}

/// Detrends an integer pixel-sum profile with no NaNs into `out`, multiplying by `scale`.
fn detrend_u32_to_out(sums_u32: &[u32], scale: f32, out: &mut Vec<f32>, prefix_u32: &mut Vec<u32>) {
    let n = sums_u32.len();
    prefix_u32.clear();
    prefix_u32.reserve(n + 1);
    let mut acc = 0u32;
    prefix_u32.push(0);
    for &v in sums_u32 {
        acc += v;
        prefix_u32.push(acc);
    }
    out.clear();
    out.reserve(n);
    let mid_start = DETREND_RADIUS.min(n);
    let mid_end = n.saturating_sub(DETREND_RADIUS).max(mid_start);
    for (i, &v) in sums_u32[..mid_start].iter().enumerate() {
        let b = (i + DETREND_RADIUS + 1).min(n);
        let avg = (prefix_u32[b] - prefix_u32[0]) as f32 * INV[b];
        out.push((v as f32 - avg) * scale);
    }
    const INV13: f32 = INV[2 * DETREND_RADIUS + 1];
    for i in mid_start..mid_end {
        let avg =
            (prefix_u32[i + DETREND_RADIUS + 1] - prefix_u32[i - DETREND_RADIUS]) as f32 * INV13;
        out.push((sums_u32[i] as f32 - avg) * scale);
    }
    for (i, &v) in sums_u32.iter().enumerate().skip(mid_end) {
        let a = i.saturating_sub(DETREND_RADIUS);
        let avg = (prefix_u32[n] - prefix_u32[a]) as f32 * INV[n - a];
        out.push((v as f32 - avg) * scale);
    }
}

/// Detrends an integer sum of `clean_n` HUD-free lines and adds the result into `sums`.
fn detrend_u32_into_sums(
    sums_u32: &[u32],
    clean_n: u32,
    clean_across: f32,
    sums: &mut [(f32, u32, f32)],
    prefix_u32: &mut Vec<u32>,
) {
    let n = sums_u32.len();
    prefix_u32.clear();
    prefix_u32.reserve(n + 1);
    let mut acc = 0u32;
    prefix_u32.push(0);
    for &v in sums_u32 {
        acc += v;
        prefix_u32.push(acc);
    }
    let mid_start = DETREND_RADIUS.min(n);
    let mid_end = n.saturating_sub(DETREND_RADIUS).max(mid_start);
    for i in 0..mid_start {
        let b = (i + DETREND_RADIUS + 1).min(n);
        let val = sums_u32[i] as f32 - (prefix_u32[b] - prefix_u32[0]) as f32 * INV[b];
        sums[i].0 += val;
        sums[i].1 += clean_n;
        sums[i].2 += clean_across;
    }
    const INV13: f32 = INV[2 * DETREND_RADIUS + 1];
    for i in mid_start..mid_end {
        let val = sums_u32[i] as f32
            - (prefix_u32[i + DETREND_RADIUS + 1] - prefix_u32[i - DETREND_RADIUS]) as f32 * INV13;
        sums[i].0 += val;
        sums[i].1 += clean_n;
        sums[i].2 += clean_across;
    }
    for i in mid_end..n {
        let a = i.saturating_sub(DETREND_RADIUS);
        let val = sums_u32[i] as f32 - (prefix_u32[n] - prefix_u32[a]) as f32 * INV[n - a];
        sums[i].0 += val;
        sums[i].1 += clean_n;
        sums[i].2 += clean_across;
    }
}

/// Fused integer-prefix detrend + gather for a single HUD-masked line of `u8` samples.
fn detrend_u8_masked_gather(
    raw: &[u8],
    hud: &[bool],
    weight: u32,
    at: f32,
    sums: &mut [(f32, u32, f32)],
    prefix_u32: &mut Vec<u32>,
    count: &mut Vec<u32>,
) {
    let n = raw.len();
    prefix_u32.clear();
    count.clear();
    prefix_u32.reserve(n + 1);
    count.reserve(n + 1);
    let mut p_acc = 0u32;
    let mut c_acc = 0u32;
    prefix_u32.push(0);
    count.push(0);
    for (&v, &is_hud) in raw.iter().zip(hud) {
        if !is_hud {
            p_acc += u32::from(v);
            c_acc += 1;
        }
        prefix_u32.push(p_acc);
        count.push(c_acc);
    }
    let w_f32 = weight as f32;
    let w_at = at * w_f32;
    for (i, (&v, dst)) in raw.iter().zip(sums.iter_mut()).enumerate() {
        let a = i.saturating_sub(DETREND_RADIUS);
        let b = (i + DETREND_RADIUS + 1).min(n);
        let len = b - a;
        if count[b] - count[a] == len as u32 {
            let val = f32::from(v) - (prefix_u32[b] - prefix_u32[a]) as f32 * INV[len];
            dst.0 += val * w_f32;
            dst.1 += weight;
            dst.2 += w_at;
        }
    }
}

fn means(sums: &[(f32, u32, f32)], out: &mut Vec<f32>) {
    out.clear();
    out.extend(
        sums.iter()
            .map(|&(sum, n, _)| if n == 0 { f32::NAN } else { sum / n as f32 }),
    );
}

impl Lines {
    /// Into `out`: where across the profile built last each sample's pixels lie on average,
    /// from the thumbnail's centre; NaN for a sample of HUD only.
    pub(super) fn across(&self, out: &mut Vec<f32>) {
        out.clear();
        if let Some((across, len)) = self.uniform_across {
            out.resize(len, across);
            return;
        }
        out.extend(self.sums.iter().map(
            |&(_, n, across)| {
                if n == 0 { f32::NAN } else { across / n as f32 }
            },
        ));
    }
}

/// A line of the picture, in place, less its moving average over 13 samples: lighting and slow
/// gradients out, edges and texture kept. NaN samples (HUD) stay NaN, and so does a sample with
/// one among those 13: its average would lean to the side away from the HUD, and what a slow
/// gradient leaves of itself there stands where the HUD stands in every capture, holding the
/// measured shift back as the HUD itself would. (At the picture's own edge the average leans
/// too; the cells keep a margin from it.) `prefix` and `count` are scratch.
#[cfg(test)]
pub(super) fn detrend(profile: &mut [f32], prefix: &mut Vec<f32>, count: &mut Vec<u32>) {
    let n = profile.len();
    prefix.clear();
    count.clear();
    prefix.reserve(n + 1);
    count.reserve(n + 1);
    let mut p_acc = 0.0f32;
    let mut c_acc = 0u32;
    prefix.push(0.0f32);
    count.push(0u32);
    for &v in profile.iter() {
        let known = !v.is_nan();
        if known {
            p_acc += v;
            c_acc += 1;
        }
        prefix.push(p_acc);
        count.push(c_acc);
    }
    // Each sample's average comes from the running sums, not its neighbours, so the profile
    // can take the result as it goes.
    for (i, value) in profile.iter_mut().enumerate() {
        let a = i.saturating_sub(DETREND_RADIUS);
        let b = (i + DETREND_RADIUS + 1).min(n);
        let len = b - a;
        let known = count[b] - count[a];
        *value = if known as usize == len {
            *value - (prefix[b] - prefix[a]) * INV[len]
        } else {
            f32::NAN
        };
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Shift {
    /// Sub-pixel shift: `after[i + at] ~ before[i]`.
    pub(super) at: f32,
    pub(super) correlation: f32,
    /// Where the shift was measured.
    pub(super) place: Option<Place>,
}

/// The shift of `before[from..to]` within `after`, searched over `-search..=search`, by
/// normalised correlation and refined to sub-pixel by a parabola through the peak. `None` for
/// a flat cell, a weak or an ambiguous peak. `before` comes with where across it its samples'
/// pixels lie ([`Lines::across`]); `scores` is scratch.
pub(super) fn best_shift(
    (before, across): (&[f32], &[f32]),
    after: &[f32],
    from: usize,
    to: usize,
    search: usize,
    scores: &mut Vec<Option<f32>>,
) -> Option<Shift> {
    let len = to.checked_sub(from)?;
    if len < 8 {
        return None;
    }
    let before_cell = &before[from..to];
    let before_has_nan = before_cell.iter().any(|v| v.is_nan());
    let variance = if !before_has_nan {
        let sum: f32 = before_cell.iter().copied().sum();
        let mean = sum / len as f32;
        before_cell
            .iter()
            .map(|&v| {
                let d = v - mean;
                d * d
            })
            .sum::<f32>()
            / len as f32
    } else {
        let mut count = 0usize;
        let mut sum = 0.0f32;
        for &v in before_cell {
            if !v.is_nan() {
                count += 1;
                sum += v;
            }
        }
        if count < 8 {
            return None;
        }
        let mean = sum / count as f32;
        let mut var = 0.0f32;
        for &v in before_cell {
            if !v.is_nan() {
                let d = v - mean;
                var += d * d;
            }
        }
        var / count as f32
    };
    if variance < MIN_VARIANCE {
        return None;
    }
    let search = search as isize;
    scores.clear();
    let after_lo = (from as isize - search).max(0) as usize;
    let after_hi = (to as isize + search).min(after.len() as isize) as usize;
    let no_nan = !before_has_nan && !after[after_lo..after_hi].iter().any(|v| v.is_nan());
    if no_nan {
        for s in -search..=search {
            scores.push(correlation_no_nan(before, after, from, to, s));
        }
    } else {
        for s in -search..=search {
            scores.push(correlation(before, after, from, to, s));
        }
    }
    let (best, peak) = scores
        .iter()
        .enumerate()
        .filter_map(|(i, s)| s.map(|s| (i, s)))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    if peak < MIN_CORRELATION {
        return None;
    }
    let runner_up = scores
        .iter()
        .enumerate()
        .filter(|(i, _)| i.abs_diff(best) > 2)
        .filter_map(|(_, s)| *s)
        .fold(f32::NEG_INFINITY, f32::max);
    if peak - runner_up < MIN_UNIQUENESS {
        return None;
    }
    // A peak at the edge of the search is not a peak.
    if best == 0 || best + 1 == scores.len() {
        return None;
    }
    let (l, r) = (scores[best - 1]?, scores[best + 1]?);
    let curvature = l - 2.0 * peak + r;
    let offset = if curvature < 0.0 {
        (0.5 * (l - r) / curvature).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    let whole = best as f32 - search as f32;
    Some(Shift {
        at: refine(before, after, from, to, whole + offset, whole),
        correlation: peak,
        place: place(before, across, from, to),
    })
}

/// Where `refine` measures the shift of `before[from..to]`: its steps weigh each sample with its
/// squared slope, so the place is those weights' mean, along the profile from its middle and
/// across it as `across` has each sample. `None` for a profile without slopes.
pub(super) fn place(before: &[f32], across: &[f32], from: usize, to: usize) -> Option<Place> {
    let middle = before.len() as f32 * 0.5;
    let mut sums = [0.0f64; 5];
    for i in from.max(1)..to.min(before.len().saturating_sub(1)) {
        let slope = before[i + 1] - before[i - 1];
        let beside = across.get(i).copied().unwrap_or(f32::NAN);
        if slope.is_nan() || beside.is_nan() {
            continue;
        }
        let (weight, at, beside) = (
            f64::from(slope * slope),
            f64::from(i as f32 + 0.5 - middle),
            f64::from(beside),
        );
        for (sum, term) in sums.iter_mut().zip([1.0, at, at * at, beside, at * beside]) {
            *sum += weight * term;
        }
    }
    let [weight, along, squared, beside, cross] = sums;
    (weight > f64::from(f32::EPSILON)).then(|| Place {
        along: (along / weight) as f32,
        squared: (squared / weight) as f32,
        across: (beside / weight) as f32,
        cross: (cross / weight) as f32,
    })
}

/// The sub-pixel shift, from `start` by gradient steps (Lucas-Kanade on the profiles): a
/// parabola through three correlation samples pulls shifts under half a pixel toward the
/// nearest whole one, which would teach the model too small a gain for slow turns. Stays
/// within a pixel of `whole`, the best whole shift, and keeps `start` when the profile has no
/// slope to follow.
fn refine(before: &[f32], after: &[f32], from: usize, to: usize, start: f32, whole: f32) -> f32 {
    // `after` at fractional index `x`, linearly interpolated; NaN outside or where unknown.
    let sample = |x: f32| -> f32 {
        if x < 0.0 || x > (after.len() - 1) as f32 {
            return f32::NAN;
        }
        let i = (x as usize).min(after.len() - 1);
        let j = (i + 1).min(after.len() - 1);
        let t = x - i as f32;
        after[i] * (1.0 - t) + after[j] * t
    };
    let mut at = start;
    for _ in 0..4 {
        let (mut num, mut den) = (0.0f32, 0.0f32);
        for (i, &a) in before.iter().enumerate().take(to).skip(from) {
            let x = i as f32 + at;
            let (b, slope) = (sample(x), 0.5 * (sample(x + 1.0) - sample(x - 1.0)));
            if a.is_nan() || b.is_nan() || slope.is_nan() {
                continue;
            }
            num += slope * (a - b);
            den += slope * slope;
        }
        if den <= f32::EPSILON {
            return start;
        }
        let step = (num / den).clamp(-0.5, 0.5);
        at = (at + step).clamp(whole - 1.0, whole + 1.0);
        if step.abs() < 0.005 {
            break;
        }
    }
    at
}

/// Branchless single-pass normalised correlation when neither slice contains NaNs.
fn correlation_no_nan(
    before: &[f32],
    after: &[f32],
    from: usize,
    to: usize,
    s: isize,
) -> Option<f32> {
    let lo = (from as isize).max(-s).max(0) as usize;
    let hi = ((to as isize).min(after.len() as isize - s)).max(0) as usize;
    let count = hi.saturating_sub(lo);
    if count * 10 < (to - from) * 6 {
        return None;
    }
    let a = &before[lo..hi];
    let b = &after[(lo as isize + s) as usize..(hi as isize + s) as usize];
    let (mut sa, mut sb, mut saa, mut sbb, mut sab) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for (&x, &y) in a.iter().zip(b) {
        let (x, y) = (f64::from(x), f64::from(y));
        sa += x;
        sb += y;
        saa += x * x;
        sbb += y * y;
        sab += x * y;
    }
    let inv_n = 1.0 / count as f64;
    let aa = saa - sa * sa * inv_n;
    let bb = sbb - sb * sb * inv_n;
    if aa <= f64::from(f32::EPSILON) || bb <= f64::from(f32::EPSILON) {
        return None;
    }
    let ab = sab - sa * sb * inv_n;
    Some((ab / (aa * bb).sqrt()) as f32)
}

/// Normalised correlation of `before[from..to]` with `after[from + s..to + s]`, over the part
/// that stays inside `after` and saw some of the scene in both; `None` when that is less than
/// 60% of the cell.
fn correlation(before: &[f32], after: &[f32], from: usize, to: usize, s: isize) -> Option<f32> {
    let lo = (from as isize).max(-s).max(0) as usize;
    let hi = ((to as isize).min(after.len() as isize - s)).max(0) as usize;
    if hi <= lo {
        return None;
    }
    // The pairs where both profiles saw some of the scene.
    let (a, b) = (
        &before[lo..hi],
        &after[(lo as isize + s) as usize..(hi as isize + s) as usize],
    );
    let (mut count, mut sa, mut sb) = (0usize, 0.0f32, 0.0f32);
    for (&x, &y) in a.iter().zip(b) {
        if !x.is_nan() && !y.is_nan() {
            count += 1;
            sa += x;
            sb += y;
        }
    }
    if count * 10 < (to - from) * 6 {
        return None;
    }
    let n = count as f32;
    let (ma, mb) = (sa / n, sb / n);
    let (mut ab, mut aa, mut bb) = (0.0f32, 0.0f32, 0.0f32);
    for (&x, &y) in a.iter().zip(b) {
        if !x.is_nan() && !y.is_nan() {
            let (x, y) = (x - ma, y - mb);
            ab += x * y;
            aa += x * x;
            bb += y * y;
        }
    }
    if aa <= f32::EPSILON || bb <= f32::EPSILON {
        return None;
    }
    Some(ab / (aa * bb).sqrt())
}

pub(super) fn median(values: &[f32]) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    // At most a value per cell here: sorted on the stack.
    let mut buffer = [0.0f32; GRID * GRID];
    let mut owned = Vec::new();
    let sorted = if values.len() <= buffer.len() {
        let sorted = &mut buffer[..values.len()];
        sorted.copy_from_slice(values);
        sorted
    } else {
        owned.extend_from_slice(values);
        owned.as_mut_slice()
    };
    sorted.sort_by(f32::total_cmp);
    let mid = sorted.len() / 2;
    Some(if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        0.5 * (sorted[mid - 1] + sorted[mid])
    })
}
