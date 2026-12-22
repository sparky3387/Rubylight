//! PyroWave FEC block planning, parity calculation, and static-detail FEC control.

use super::{Record, records};
use anyhow::{Result, bail};
use std::{collections::HashMap, hash::BuildHasherDefault, time::Instant};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FecBlock {
    pub data: usize,
    pub percentage: usize,
}
pub fn parity(data: usize, percentage: usize, minimum: usize) -> usize {
    fec_parameters(data, percentage, minimum).0
}
/// The parity count must be exactly derivable from the percentage on the wire:
/// it also selects the receiver's Reed-Solomon matrix, not just its packet count.
pub(crate) fn fec_parameters(data: usize, percentage: usize, minimum: usize) -> (usize, usize) {
    if data == 0 || percentage == 0 {
        return (0, percentage);
    }
    let fec = (data * percentage).div_ceil(100);
    let minimum = minimum_parity(data, minimum);
    if fec >= minimum {
        return (fec, percentage);
    }
    let mut effective = 100 * minimum / data;
    if (data * effective).div_ceil(100) < minimum {
        effective += 1;
    }
    ((data * effective).div_ceil(100), effective)
}
/// A client's minimum parity, capped where the 8-bit FEC percentage that
/// carries it can still describe it: 3 parity shards for 1 data shard would
/// need 300% and spill into the shard index bits.
pub fn minimum_parity(data: usize, minimum: usize) -> usize {
    minimum.min(data * 255 / 100)
}
fn split_into(push: &mut impl FnMut(FecBlock), data: usize, slots: usize) {
    if data == 0 {
        return;
    }
    let count = data.div_ceil(255).clamp(1, slots);
    let size = data.div_ceil(count);
    for i in 0..count {
        push(FecBlock {
            data: if i + 1 == count {
                data - size * i
            } else {
                size
            },
            percentage: 0,
        });
    }
}
#[cfg(test)]
pub(super) fn split(blocks: &mut Vec<FecBlock>, data: usize, slots: usize) {
    split_into(&mut |block| blocks.push(block), data, slots);
}
pub fn plan(
    total: usize,
    critical: usize,
    rate: usize,
    minimum: usize,
    detail: usize,
    extra: usize,
) -> Result<Vec<FecBlock>> {
    plan_inline(total, critical, rate, minimum, detail, extra).map(|blocks| blocks.to_vec())
}
/// [`plan`] into a stack-allocated [`crate::packet::InlineBlocks`], avoiding
/// heap allocations in the inner candidate loop and return value.
pub(crate) fn plan_inline(
    total: usize,
    critical: usize,
    rate: usize,
    minimum: usize,
    detail: usize,
    extra: usize,
) -> Result<crate::packet::InlineBlocks<FecBlock>> {
    if total == 0 || total > 4000 || rate > 255 || minimum > 255 {
        bail!("invalid PyroWave FEC plan");
    }
    let critical = critical.min(total);
    let mut out = crate::packet::InlineBlocks::new();
    if critical == 0 || rate == 0 || critical + parity(critical, rate, minimum) > 255 {
        split_into(&mut |b| out.push(b), total, 4);
    } else {
        out.push(FecBlock {
            data: critical,
            percentage: rate,
        });
        let fine = total - critical;
        let detail = detail.min(50);
        let mut extra = extra.min(parity(fine, detail, 0));
        let capacity = |rate| {
            (1..=255)
                .rev()
                .find(|&data| data + parity(data, rate, minimum) <= 255)
                .unwrap_or(0)
        };
        for percentage in (1..=detail).rev() {
            let cap = capacity(percentage);
            if cap == 0 || fine == 0 {
                continue;
            }
            let count = fine.div_ceil(cap);
            if count > 3 {
                continue;
            }
            let mut candidate = [FecBlock::default(); 3];
            for (i, slot) in candidate.iter_mut().take(count).enumerate() {
                *slot = FecBlock {
                    data: fine / count + usize::from(i < fine % count),
                    percentage,
                };
            }
            // Each candidate block's parity is computed once, for both its fit
            // and its sum.
            let mut parities = [0usize; 3];
            for (slot, block) in parities.iter_mut().zip(&candidate[..count]) {
                *slot = parity(block.data, block.percentage, minimum);
            }
            if candidate[..count]
                .iter()
                .zip(parities)
                .all(|(block, parity)| block.data + parity <= 255)
                && parities[..count].iter().sum::<usize>() <= extra
            {
                for &block in &candidate[..count] {
                    out.push(block);
                }
                return Ok(out);
            }
        }
        let base = parity(critical, rate, minimum);
        if detail > 0 && extra > 0 {
            // The critical block grows into the wire room `extra` leaves, one
            // shard at a time: each candidate shard's parity is computed once,
            // for both conditions and the room it takes.
            let limit = total.min(capacity(rate));
            let mut leading = critical;
            let mut at_leading = base;
            let mut next = parity(critical + 1, rate, minimum);
            while leading < limit && leading + 1 + next <= 255 && next.saturating_sub(base) <= extra
            {
                leading += 1;
                at_leading = next;
                next = parity(leading + 1, rate, minimum);
            }
            out[0].data = leading;
            extra -= at_leading.saturating_sub(base);
            let cap = capacity(detail);
            let mut remaining = total - leading;
            while remaining > 0 && out.len() < 4 {
                // The first block that fits the room its parity leaves closes
                // the block; its parity is computed once for the walk, the
                // limit and the room it takes.
                let mut data = remaining.min(cap);
                let mut at_data = if data > 0 {
                    parity(data, detail, minimum)
                } else {
                    0
                };
                while data > 0 && (at_data > extra || data + at_data > 255) {
                    data -= 1;
                    at_data = if data > 0 {
                        parity(data, detail, minimum)
                    } else {
                        0
                    };
                }
                if data == 0 || remaining - data > (3 - out.len()) * 1023 {
                    break;
                }
                out.push(FecBlock {
                    data,
                    percentage: detail,
                });
                extra -= at_data;
                remaining -= data;
            }
            if remaining > 0 {
                let slots = 4 - out.len();
                split_into(&mut |b| out.push(b), remaining, slots);
            }
        } else {
            split_into(&mut |b| out.push(b), fine, 3);
        }
    }
    if out.len() > 4
        || out.iter().any(|b| {
            b.data > 1023
                || (b.percentage > 0 && b.data + parity(b.data, b.percentage, minimum) > 255)
        })
    {
        bail!("PyroWave frame exceeds FEC capacity");
    }
    Ok(out)
}
/// A record's contents without the sequence bits of its fourth byte, which
/// change every frame. Four independent 8-byte lanes mix consecutive words so
/// a core can issue their multiplies in parallel, then combine with a final
/// mix; a byte at a time took 0.9 ms of a 0.83 MB frame (800 Mbps at 120 fps)
/// before its first packet could leave.
pub(super) fn record_hash(bytes: &[u8]) -> u64 {
    const K: u64 = 0x9e37_79b9_7f4a_7c15;
    #[inline(always)]
    fn mix(h: u64, word: u64) -> u64 {
        (h ^ word).wrapping_mul(K).rotate_left(29)
    }
    let len = bytes.len();
    let mut lanes = [
        0xcbf2_9ce4_8422_2325u64 ^ len as u64,
        0x9e37_79b9_7f4a_7c15u64,
        0xbf58_476d_1ce4_e5b9u64,
        0x94d0_49bb_1331_11ebu64,
    ];
    if len < 8 {
        let mut tail = 0u64;
        for (i, &byte) in bytes.iter().enumerate() {
            let b = if i == 3 { byte & 0x8f } else { byte };
            tail |= u64::from(b) << (i * 8);
        }
        return mix(mix(lanes[0], tail), len as u64);
    }
    let w0 = u64::from_le_bytes(bytes[..8].try_into().unwrap()) & !(0x70u64 << 24);
    lanes[0] = mix(lanes[0], w0);
    let (chunks, rem_bytes) = bytes[8..].as_chunks::<32>();
    for chunk in chunks {
        lanes[0] = mix(
            lanes[0],
            u64::from_le_bytes(chunk[0..8].try_into().unwrap()),
        );
        lanes[1] = mix(
            lanes[1],
            u64::from_le_bytes(chunk[8..16].try_into().unwrap()),
        );
        lanes[2] = mix(
            lanes[2],
            u64::from_le_bytes(chunk[16..24].try_into().unwrap()),
        );
        lanes[3] = mix(
            lanes[3],
            u64::from_le_bytes(chunk[24..32].try_into().unwrap()),
        );
    }
    let (words, rest) = rem_bytes.as_chunks::<8>();
    for (lane, word) in words.iter().enumerate() {
        lanes[lane + 1] = mix(lanes[lane + 1], u64::from_le_bytes(*word));
    }
    if !rest.is_empty() {
        let mut tail = 0u64;
        if rest.len() >= 4 {
            tail = u64::from(u32::from_le_bytes(rest[..4].try_into().unwrap()));
            for (i, &byte) in rest[4..].iter().enumerate() {
                tail |= u64::from(byte) << ((i + 4) * 8);
            }
        } else {
            for (i, &byte) in rest.iter().enumerate() {
                tail |= u64::from(byte) << (i * 8);
            }
        }
        lanes[0] = mix(lanes[0], tail);
    }
    let a = mix(lanes[0], lanes[1]);
    let b = mix(lanes[2], lanes[3]);
    mix(mix(a, b), len as u64)
}

/// Dense index ceiling for direct O(1) array lookup in [`DetailFec`] (covers up to
/// 8K 4:4:4 PyroWave block indices without hashing; larger indices fall back cleanly).
const DENSE_RECORD_LIMIT: usize = 65_536;

#[derive(Clone, Copy, Default)]
struct DenseSlot {
    hash: u64,
    size: u32,
    generation: u32,
}

/// Generation-stamped flat lookup table for dense PyroWave record indices (`0..65536`)
/// with a sparse [`RecordMap`] overflow fallback. Avoids 32k random hash-table probes
/// per 4K static frame and clears in O(1) without zeroing the backing buffer.
struct RecordTable {
    dense: Vec<DenseSlot>,
    generation: u32,
    sparse: RecordMap,
    count: usize,
}

impl Default for RecordTable {
    fn default() -> Self {
        Self {
            dense: Vec::new(),
            generation: 1,
            sparse: RecordMap::default(),
            count: 0,
        }
    }
}

impl RecordTable {
    #[inline]
    fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.dense.fill(DenseSlot::default());
            self.generation = 1;
        }
        if !self.sparse.is_empty() {
            self.sparse.clear();
        }
        self.count = 0;
    }

    fn reserve_dense(&mut self, max_dense_idx: usize) {
        let needed = (max_dense_idx + 1).min(DENSE_RECORD_LIMIT);
        if self.dense.len() < needed {
            self.dense.resize(needed, DenseSlot::default());
        }
    }

    #[inline]
    fn get(&self, index: u32) -> Option<(u64, usize)> {
        let idx = index as usize;
        if idx < DENSE_RECORD_LIMIT {
            let slot = self.dense.get(idx)?;
            (slot.generation == self.generation).then_some((slot.hash, slot.size as usize))
        } else {
            self.sparse.get(&index).copied()
        }
    }

    #[inline]
    fn insert(&mut self, index: u32, hash: u64, size: usize) {
        let idx = index as usize;
        if idx < DENSE_RECORD_LIMIT
            && let Ok(size32) = u32::try_from(size)
        {
            if idx >= self.dense.len() {
                self.dense.resize(idx + 1, DenseSlot::default());
            }
            self.dense[idx] = DenseSlot {
                hash,
                size: size32,
                generation: self.generation,
            };
        } else {
            self.sparse.insert(index, (hash, size));
        }
        self.count += 1;
    }
}

/// No idle credit: detail protection is bounded by this frame's allowance.
pub struct DetailFec {
    nominal: f64,
    previous: Option<Instant>,
    interval: f64,
    stable: f64,
    /// The last late frame's record hashes by index, and the one being built:
    /// kept and swapped instead of allocating per late frame.
    seen: RecordTable,
    building: RecordTable,
    /// Uniformly sampled record hashes used to reject moving VRR frames before
    /// hashing all 10k-20k wavelet records.
    sample_seen: RecordMap,
    sample_building: RecordMap,
    sample_mask: u32,
}
/// Record hashes by index, hashed as [`IndexHasher`] hashes them.
type RecordMap = HashMap<u32, (u64, usize), BuildHasherDefault<IndexHasher>>;
/// Minimum record count above which [`DetailFec::observe`] runs a uniform
/// coarse+fine sample pass before hashing the entire frame.
const SAMPLE_THRESHOLD: usize = 128;
/// Target number of records checked in the fast sample pass on large frames.
const SAMPLE_TARGET: usize = 128;

/// Whether a record with `index` is part of the uniform sample selected by `mask`.
fn is_sampled(index: u32, mask: u32) -> bool {
    ((index.wrapping_mul(0x9e37_79b9)) >> 20) & mask == 0
}

/// A record index hashed as itself spread by a Fibonacci multiplier: two
/// lookups a record, where SipHash spends its full word round on each.
#[derive(Default)]
struct IndexHasher(u64);
impl std::hash::Hasher for IndexHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for (at, &byte) in bytes.iter().enumerate() {
            self.0 = self
                .0
                .wrapping_mul(31)
                .wrapping_add(u64::from(byte) + at as u64);
        }
    }
    fn write_u32(&mut self, index: u32) {
        self.0 = u64::from(index).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}
impl DetailFec {
    pub fn new(fps_millihz: u32) -> Self {
        Self {
            nominal: 1000. / f64::from(fps_millihz.max(1)),
            previous: None,
            interval: 0.,
            stable: 0.,
            seen: RecordTable::default(),
            building: RecordTable::default(),
            sample_seen: RecordMap::default(),
            sample_building: RecordMap::default(),
            sample_mask: 0,
        }
    }
    pub fn observe(
        &mut self,
        frame: &[u8],
        records: Option<&[Record]>,
        now: Instant,
        kbps: u32,
    ) -> Result<(usize, usize)> {
        let elapsed = self
            .previous
            .replace(now)
            .map(|p| now.saturating_duration_since(p).as_secs_f64())
            .unwrap_or(0.);
        // Require >15% slowdown past nominal cadence so normal ~1-5% frame-time
        // jitter at high refresh rates (e.g. 83 us at 120 Hz) never triggers a
        // full-frame hash pass on moving gameplay.
        if elapsed <= self.nominal * 1.15 {
            self.seen.clear();
            self.sample_seen.clear();
            self.stable = 0.;
            self.interval = elapsed;
            return Ok((0, 0));
        }
        // The codec's own records when the packetizer has them from the
        // framing pass; a picture that arrives without its framing is parsed.
        let parsed;
        let records: &[Record] = match records {
            Some(records) => records,
            None => {
                parsed = self::records(frame)?;
                &parsed
            }
        };
        let update_interval = |interval: &mut f64| {
            *interval = if *interval > 0. {
                *interval * 0.8 + elapsed * 0.2
            } else {
                elapsed
            };
        };
        let mut sampled = false;
        if records.len() > SAMPLE_THRESHOLD {
            sampled = true;
            let desired_mask = ((records.len() / SAMPLE_TARGET)
                .max(1)
                .next_power_of_two()
                .min(256)
                - 1) as u32;
            if desired_mask != self.sample_mask {
                self.sample_mask = desired_mask;
                self.sample_seen.clear();
            }
            let mask = self.sample_mask;
            self.sample_building.clear();
            let (mut sample_total, mut sample_unchanged) = (0usize, 0usize);
            for r in records {
                if !is_sampled(r.index, mask) {
                    continue;
                }
                let hash = record_hash(&frame[r.offset..r.offset + r.size]);
                if self.sample_seen.get(&r.index) == Some(&(hash, r.size)) {
                    sample_unchanged += r.size;
                }
                sample_total += r.size;
                self.sample_building.insert(r.index, (hash, r.size));
            }
            std::mem::swap(&mut self.sample_seen, &mut self.sample_building);
            if sample_total > 0 && sample_unchanged * 4 < sample_total * 3 {
                self.seen.clear();
                update_interval(&mut self.interval);
                self.stable = 0.;
                return Ok((0, 0));
            }
        } else {
            self.sample_seen.clear();
        }
        let mut total = 0usize;
        let mut max_dense_idx = 0usize;
        for r in records {
            total += r.size;
            let idx = r.index as usize;
            if idx < DENSE_RECORD_LIMIT && idx > max_dense_idx {
                max_dense_idx = idx;
            }
        }
        if total == 0 {
            self.seen.clear();
            update_interval(&mut self.interval);
            self.stable = 0.;
            return Ok((0, 0));
        }
        let had_seen = !self.seen.is_empty();
        self.building.clear();
        self.building.reserve_dense(max_dense_idx);
        let (mut unchanged, mut changed) = (0usize, 0usize);
        for r in records.iter() {
            // Reuse the hash already computed for this record in the sample
            // pass when there is one, so sampled records are not hashed twice.
            // Check the sampling predicate before the map lookup so records
            // outside the sample skip the lookup entirely.
            let hash = if sampled
                && is_sampled(r.index, self.sample_mask)
                && let Some(&(hash, size)) = self.sample_seen.get(&r.index)
                && size == r.size
            {
                hash
            } else {
                record_hash(&frame[r.offset..r.offset + r.size])
            };
            if self.seen.get(r.index) == Some((hash, r.size)) {
                unchanged += r.size;
            } else {
                changed += r.size;
                // Bail early on large frames once >25% of bytes differ, avoiding
                // hashing and map-building the remaining megabytes. Small frames
                // populate the full map so single-frame transitions stay exact.
                if had_seen && records.len() > SAMPLE_THRESHOLD && changed * 4 > total {
                    self.seen.clear();
                    self.building.clear();
                    update_interval(&mut self.interval);
                    self.stable = 0.;
                    return Ok((0, 0));
                }
            }
            self.building.insert(r.index, hash, r.size);
        }
        std::mem::swap(&mut self.seen, &mut self.building);
        update_interval(&mut self.interval);
        if unchanged * 4 < total * 3 {
            self.stable = 0.;
            return Ok((0, 0));
        }
        self.stable += elapsed;
        if self.stable < 0.25 {
            return Ok((0, 0));
        }
        Ok((
            (100. * (self.interval / self.nominal - 1.)).clamp(0., 50.) as usize,
            (f64::from(kbps) * 125. * elapsed.min(self.interval).min(0.05)) as usize,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn record_hash_masks_only_byte_three_sequence_bits_and_is_length_sensitive() {
        let record: Vec<u8> = (0..96u8).collect();
        let base = record_hash(&record);
        let mut sequence = record.clone();
        sequence[3] ^= 0x70;
        assert_eq!(record_hash(&sequence), base);
        for bit in [0x01u8, 0x02, 0x04, 0x08, 0x80] {
            let mut changed = record.clone();
            changed[3] ^= bit;
            assert_ne!(record_hash(&changed), base, "byte 3 bit {bit:#x}");
        }
        for at in [0, 1, 2, 4, 7, 8, 31, 32, 33, 63, 64, 95] {
            let mut changed = record.clone();
            changed[at] ^= 0x01;
            assert_ne!(record_hash(&changed), base, "byte {at}");
        }
        // Length sensitivity and byte-3 masking across sizes, including short
        // records below 32 bytes and the 8/32-byte lane boundaries.
        for len in 0..=40 {
            let empty = vec![0u8; len];
            let longer = vec![0u8; len + 1];
            assert_ne!(record_hash(&empty), record_hash(&longer), "length {len}");
            if len > 3 {
                let mut masked = empty.clone();
                masked[3] = 0x70;
                assert_eq!(record_hash(&empty), record_hash(&masked), "len {len}");
            }
        }
        for len in [1usize, 4, 5, 7, 8, 15, 16, 31, 32, 33] {
            let short = vec![7u8; len];
            let mut sequence = short.clone();
            if len > 3 {
                sequence[3] ^= 0x70;
            }
            assert_eq!(record_hash(&short), record_hash(&sequence), "short {len}");
            let mut changed = short.clone();
            changed[0] ^= 1;
            assert_ne!(record_hash(&short), record_hash(&changed), "short {len}");
        }
    }

    #[test]
    fn sample_mask_adapts_after_small_late_frame_on_moving_vrr_gameplay() {
        let mut fec = DetailFec::new(120_000);
        let mut t = Instant::now();
        let make_records = |count: usize| -> Vec<Record> {
            (0..count)
                .map(|i| Record {
                    index: i as u32,
                    offset: i * 16,
                    size: 16,
                })
                .collect()
        };

        // Seed initial frame timestamp (first observe establishes `previous`), then deliver a
        // late frame (e.g. 60 fps on 120 Hz VRR) with 129..=255 records that yields mask = 0.
        let small_count = 160usize;
        let small_recs = make_records(small_count);
        let small_frame = vec![1u8; small_count * 16];
        assert_eq!(
            fec.observe(&small_frame, Some(&small_recs), t, 20_000)
                .unwrap(),
            (0, 0)
        );
        t += Duration::from_millis(16);
        assert_eq!(
            fec.observe(&small_frame, Some(&small_recs), t, 20_000)
                .unwrap(),
            (0, 0)
        );
        assert_eq!(fec.sample_mask, 0);
        assert_eq!(fec.sample_seen.len(), small_count);

        // Subsequent moving VRR late frames at ~16k records must recompute sample_mask instead of
        // remaining stuck at 0 (100% full-frame hashing).
        let large_count = 16_384usize;
        let large_recs = make_records(large_count);
        let mut large_frame = vec![0u8; large_count * 16];
        for step in 1..=4u8 {
            t += Duration::from_millis(16);
            for i in 0..large_count {
                large_frame[i * 16] = (i as u8).wrapping_add(step);
            }
            assert_eq!(
                fec.observe(&large_frame, Some(&large_recs), t, 20_000)
                    .unwrap(),
                (0, 0)
            );
            assert_eq!(fec.sample_mask, 127);
            assert!(
                fec.sample_seen.len() < 512,
                "expected sampled records, got {}",
                fec.sample_seen.len()
            );
            assert!(fec.seen.is_empty());
        }

        // Once the large scene stops changing, DetailFec still engages static detail protection.
        assert_eq!(
            fec.observe(
                &large_frame,
                Some(&large_recs),
                t + Duration::from_millis(16),
                20_000
            )
            .unwrap()
            .0,
            0
        );
        let settled = (0..12).any(|k| {
            fec.observe(
                &large_frame,
                Some(&large_recs),
                t + Duration::from_millis(32 + k * 50),
                20_000,
            )
            .unwrap()
            .0 > 0
        });
        assert!(settled, "static 16k-record scene must recover DetailFec");
    }
}
