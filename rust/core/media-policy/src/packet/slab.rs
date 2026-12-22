//! Contiguous pooled datagram slabs for zero-allocation packetization and single-`WSABUF` GSO.
//!
//! Every datagram in a Moonlight, PyroWave, or GF(2^16) FEC block has identical length
//! `stride = envelope + packet_size + 16`. Storing a block's datagrams back-to-back in one
//! contiguous `Vec<u8>` eliminates thousands of per-packet heap allocations per frame, keeps
//! FEC and AEAD sweeps sequential in L1/L2 cache, and lets Windows `WSASendMsg` UDP GSO
//! transmit a 64 KiB batch from one contiguous `WSABUF` instead of up to 64 scattered pointers.

use std::{collections::VecDeque, sync::Mutex};

/// Maximum bytes retained per recycled [`PacketSlab`] (4 MiB, covering 2,800+ MTU packets).
pub const RECYCLED_SLAB_MAX_BYTES: usize = 4 << 20;

/// Maximum total slab bytes retained across a sender's [`SlabPool`] (32 MiB).
pub const RECYCLED_SLAB_POOL_MAX_BYTES: usize = 32 << 20;

/// Contiguous storage for one video FEC block of `count` equal-sized datagrams (`stride` bytes each).
#[derive(Clone, Debug, Default)]
pub struct PacketSlab {
    /// Initialized backing storage retained at its high-water length.
    data: Vec<u8>,
    stride: usize,
    count: usize,
}

impl PartialEq for PacketSlab {
    fn eq(&self, other: &Self) -> bool {
        self.stride == other.stride
            && self.count == other.count
            && self.as_bytes() == other.as_bytes()
    }
}

impl Eq for PacketSlab {}

impl PacketSlab {
    /// Creates an empty slab with no allocation.
    pub fn new() -> Self {
        Self::default()
    }

    /// Prepares storage for `count` packets of `stride` bytes each, reusing the
    /// underlying allocation without zero-filling already-initialized bytes when
    /// shrinking or growing within the retained high-water length. Bytes grown
    /// past the high-water mark are zero-initialized, so no uninitialized byte
    /// is ever exposed through [`Self::as_bytes`] or [`Self::packet`].
    pub fn prepare(&mut self, count: usize, stride: usize) {
        let needed = count
            .checked_mul(stride)
            .expect("packet slab size overflow");
        if needed > self.data.len() {
            self.data.resize(needed, 0);
        }
        self.stride = stride;
        self.count = count;
    }

    /// Number of valid packets currently stored in this slab.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Whether the slab holds zero valid packets.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Fixed byte length of each packet in this slab.
    pub fn stride(&self) -> usize {
        self.stride
    }

    /// Contiguous byte backing for packets `0..self.len()`.
    pub fn as_bytes(&self) -> &[u8] {
        &self.data[..self.count * self.stride]
    }

    /// Mutable contiguous byte backing for packets `0..self.len()`.
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        let len = self.count * self.stride;
        &mut self.data[..len]
    }

    /// Packet at `index` (`0..self.len()`).
    pub fn packet(&self, index: usize) -> Option<&[u8]> {
        (index < self.count).then(|| {
            let start = index * self.stride;
            &self.data[start..start + self.stride]
        })
    }

    /// Contiguous slice covering packets `start..start + count`.
    pub fn range_bytes(&self, start: usize, count: usize) -> &[u8] {
        assert!(
            start <= self.count && count <= self.count - start,
            "packet slab range {start}..{} out of active count {}",
            start.saturating_add(count),
            self.count
        );
        let begin = start * self.stride;
        let end = (start + count) * self.stride;
        &self.as_bytes()[begin..end]
    }

    /// Allocated backing capacity in bytes.
    pub fn capacity_bytes(&self) -> usize {
        self.data.capacity()
    }

    /// Converts the slab into individual owned packet `Vec<u8>`s (for tests and legacy callers).
    pub fn to_vec_packets(&self) -> Vec<Vec<u8>> {
        (0..self.count)
            .map(|i| {
                let start = i * self.stride;
                self.data[start..start + self.stride].to_vec()
            })
            .collect()
    }

    /// Shrinks oversized burst slabs before returning them to a reuse pool.
    pub fn trim_for_pool(&mut self) {
        if self.data.capacity() > RECYCLED_SLAB_MAX_BYTES {
            self.count = 0;
            self.stride = 0;
            self.data.truncate(RECYCLED_SLAB_MAX_BYTES);
            self.data.shrink_to(RECYCLED_SLAB_MAX_BYTES);
            if self.data.capacity() > RECYCLED_SLAB_MAX_BYTES {
                // The allocator kept an oversized buffer; drop it rather than
                // pool a slab past the per-slab limit.
                self.data = Vec::new();
            }
        }
    }
}

#[derive(Default)]
struct PoolState {
    slabs: VecDeque<PacketSlab>,
    cached_bytes: usize,
}

/// Reusable FIFO pool of [`PacketSlab`]s shared between packetizer and paced transport threads.
#[derive(Default)]
pub struct SlabPool(Mutex<PoolState>);

impl SlabPool {
    const KEEP: usize = 16;

    pub fn take(&self) -> PacketSlab {
        let mut state = self.0.lock().unwrap();
        match state.slabs.pop_front() {
            Some(slab) => {
                state.cached_bytes = state.cached_bytes.saturating_sub(slab.capacity_bytes());
                slab
            }
            None => PacketSlab::default(),
        }
    }

    pub fn give(&self, mut slab: PacketSlab) {
        if slab.capacity_bytes() == 0 {
            return;
        }
        slab.trim_for_pool();
        let bytes = slab.capacity_bytes();
        if bytes == 0 {
            return;
        }
        let mut state = self.0.lock().unwrap();
        if state.slabs.len() < Self::KEEP
            && state.cached_bytes.saturating_add(bytes) <= RECYCLED_SLAB_POOL_MAX_BYTES
        {
            state.cached_bytes += bytes;
            state.slabs.push_back(slab);
            return;
        }
        drop(state);
        drop(slab);
    }

    pub(crate) fn unused(&self, mut slab: PacketSlab) {
        if slab.capacity_bytes() == 0 {
            return;
        }
        slab.trim_for_pool();
        let bytes = slab.capacity_bytes();
        if bytes == 0 {
            return;
        }
        let mut state = self.0.lock().unwrap();
        if state.slabs.len() < Self::KEEP
            && state.cached_bytes.saturating_add(bytes) <= RECYCLED_SLAB_POOL_MAX_BYTES
        {
            state.cached_bytes += bytes;
            state.slabs.push_front(slab);
            return;
        }
        drop(state);
        drop(slab);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_keeps_initialized_high_water_and_tracks_active_range() {
        let mut slab = PacketSlab::new();
        slab.prepare(4, 100);
        assert_eq!(slab.as_bytes().len(), 400);
        assert!(slab.as_bytes().iter().all(|&byte| byte == 0));
        slab.as_bytes_mut().fill(0xAA);
        // Shrink within the high-water length: active range shrinks, bytes stay.
        slab.prepare(2, 100);
        assert_eq!(slab.as_bytes().len(), 200);
        assert!(slab.as_bytes().iter().all(|&byte| byte == 0xAA));
        // Grow within the high-water length with another stride: no re-zeroing.
        slab.prepare(1, 150);
        assert_eq!(slab.as_bytes().len(), 150);
        assert!(slab.as_bytes().iter().all(|&byte| byte == 0xAA));
        // Grow past the high-water mark: only the new range is zero-initialized.
        slab.prepare(5, 100);
        assert_eq!(slab.as_bytes().len(), 500);
        assert!(slab.as_bytes()[..400].iter().all(|&byte| byte == 0xAA));
        assert!(slab.as_bytes()[400..].iter().all(|&byte| byte == 0));
        assert_eq!(slab.packet(4).unwrap().len(), 100);
        assert_eq!(slab.range_bytes(1, 2).len(), 200);
        let packets = slab.to_vec_packets();
        assert_eq!(packets.len(), 5);
        assert_eq!(packets[0], vec![0xAA; 100]);
        assert_eq!(packets[4], vec![0; 100]);
    }

    #[test]
    fn shrinking_slab_keeps_only_active_packets_in_range() {
        let mut slab = PacketSlab::new();
        slab.prepare(4, 100);
        slab.as_bytes_mut().fill(0xAA);
        slab.prepare(1, 100);
        slab.as_bytes_mut().fill(0x55);
        assert_eq!(slab.range_bytes(0, 1), &[0x55u8; 100][..]);
        assert!(slab.range_bytes(0, 0).is_empty());
    }

    #[test]
    #[should_panic(expected = "out of active count")]
    fn shrinking_slab_rejects_retained_packets_outside_active_count() {
        let mut slab = PacketSlab::new();
        slab.prepare(4, 100);
        slab.as_bytes_mut().fill(0xAA);
        slab.prepare(1, 100);
        let _ = slab.range_bytes(1, 1);
    }

    #[test]
    fn pool_caches_incremental_bytes_and_enforces_slab_and_aggregate_limits() {
        let pool = SlabPool::default();
        // A slab above the 4 MiB per-slab cap is trimmed before pooling.
        let mut huge = PacketSlab::new();
        huge.prepare(1, RECYCLED_SLAB_MAX_BYTES + 12_345);
        assert!(huge.capacity_bytes() > RECYCLED_SLAB_MAX_BYTES);
        pool.give(huge);
        let trimmed = pool.take();
        assert!(trimmed.capacity_bytes() <= RECYCLED_SLAB_MAX_BYTES);
        assert_eq!(trimmed.len(), 0);
        assert_eq!(pool.0.lock().unwrap().cached_bytes, 0);

        // Aggregate cached_bytes stays exact and capped at the 32 MiB pool limit.
        let mut retained = 0usize;
        for _ in 0..24 {
            let mut slab = PacketSlab::new();
            slab.prepare(2048, 1536); // ~3 MiB
            pool.give(slab);
            let state = pool.0.lock().unwrap();
            let sum: usize = state.slabs.iter().map(PacketSlab::capacity_bytes).sum();
            assert_eq!(state.cached_bytes, sum);
            assert!(state.cached_bytes <= RECYCLED_SLAB_POOL_MAX_BYTES);
            assert!(state.slabs.len() <= SlabPool::KEEP);
            retained = state.slabs.len();
        }
        assert!(retained > 1 && retained < 24);
        assert!(pool.0.lock().unwrap().cached_bytes <= RECYCLED_SLAB_POOL_MAX_BYTES);
        while {
            let taken = pool.take();
            if taken.capacity_bytes() == 0 {
                false
            } else {
                assert!(taken.capacity_bytes() <= RECYCLED_SLAB_MAX_BYTES);
                true
            }
        } {}
        assert_eq!(pool.0.lock().unwrap().cached_bytes, 0);

        // `unused` returns a slab to the front and keeps accounting exact.
        let mut slab = PacketSlab::new();
        slab.prepare(8, 512);
        let capacity = slab.capacity_bytes();
        pool.unused(slab);
        assert_eq!(pool.0.lock().unwrap().cached_bytes, capacity);
        let taken = pool.take();
        assert_eq!(taken.capacity_bytes(), capacity);
        assert_eq!(pool.0.lock().unwrap().cached_bytes, 0);
    }
}
