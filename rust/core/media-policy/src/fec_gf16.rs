//! GF(2^16) Leopard-RS video FEC for clients that negotiate it, and PyroWave's bitrate past
//! Moonlight's framing: the [`FecScheme`] a stream uses, the block plan, the packetizer
//! ([`VideoPacketizer::encode_gf16`]), and the bits-per-pixel rate with its 8 Gbit/s ceiling.
//!
//! Moonlight's GF(2^8) Cauchy code stops at 255 shards a block and four blocks a frame, about
//! 5.6 MB at 1392-byte packets: a 4K PyroWave frame past 2 Gbit/s does not fit. A client that
//! asks for GF(2^16) (`rubylight_protocol::fec_gf16`) gets blocks of up to 8192 data shards and up
//! to 16 blocks a frame; one that asks for nothing keeps [`FecScheme::Gf8`], the unchanged
//! [`VideoPacketizer::encode_recovery`].
//!
//! The erasure code is `reed-solomon-simd`, driven the way Punktfunk's GF(2^16) coder drives it
//! (`punktfunk-core/src/fec/gf16.rs`: a cached encoder reset per block, even shard lengths), and
//! the bits-per-pixel rate follows Punktfunk's `pyrowave::kbps_for`; both Copyright (c) 2026
//! unom - Enrico Bühler, used under MIT (<https://github.com/punktfunk/punktfunk>).
use anyhow::{Context, Result, anyhow, bail, ensure};
use reed_solomon_simd::ReedSolomonEncoder;
use std::cell::RefCell;

use crate::packet::{
    BlockPool, FrameOptions, InlineBlocks, PacketBlock, PacketSlab, PooledBlock, SlabPool,
    VideoPacketizer,
};
use crate::pyrowave::Payload;
pub use rubylight_protocol::fec_gf16::{
    ANNOUNCE_ATTRIBUTE, BlockHeader, DESCRIBE_ATTRIBUTE, HEADER_OFFSET, MAX_BLOCK_DATA_SHARDS,
    MAX_BLOCK_PARITY_SHARDS, MAX_BLOCKS, MAX_FRAME_SHARDS, MULTI_FEC_FLAG_GF16,
    MULTI_FEC_FLAGS_OFFSET, PAYLOAD_OFFSET, SERVERINFO_FIELD, SERVERINFO_VERSION, shard_bytes_ok,
    slice_bytes,
};

/// Moonlight's frame limit: 4092 shards (four blocks of 1023 indexes) of `packet_size - 16`.
const GF8_FRAME_SHARDS: usize = 4092;

/// The erasure code that frames a stream's video.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FecScheme {
    /// Moonlight's GF(2^8) Cauchy Reed-Solomon: four blocks of 255 shards. Every stock client.
    #[default]
    Gf8,
    /// GF(2^16) Leopard-RS: up to [`MAX_BLOCKS`] blocks of [`MAX_BLOCK_DATA_SHARDS`] data shards,
    /// for a client that asked with [`ANNOUNCE_ATTRIBUTE`].
    Gf16,
}

impl FecScheme {
    /// The scheme of a stream whose host `offered` GF(2^16) framing and whose ANNOUNCE carried
    /// `announced` for [`ANNOUNCE_ATTRIBUTE`]. A client that sends nothing keeps
    /// [`FecScheme::Gf8`]; one that asks for what was not offered, or sends a value this version
    /// does not define, is refused, naming the attribute.
    pub fn negotiate(offered: bool, announced: Option<&str>) -> Result<Self> {
        match announced.map(str::trim) {
            None | Some("0") => Ok(Self::Gf8),
            Some("1") if offered => Ok(Self::Gf16),
            Some("1") => bail!("{ANNOUNCE_ATTRIBUTE} 1 was not offered"),
            Some(other) => bail!("invalid {ANNOUNCE_ATTRIBUTE} {other:?}"),
        }
    }

    /// The most data shards one frame takes.
    pub fn max_frame_shards(self) -> usize {
        match self {
            Self::Gf8 => GF8_FRAME_SHARDS,
            Self::Gf16 => MAX_FRAME_SHARDS,
        }
    }

    /// The largest encoded frame this scheme frames at `packet_size`, its 8-byte frame header
    /// excluded; 0 for a packet too small to carry any.
    pub fn max_frame_bytes(self, packet_size: usize) -> usize {
        self.max_frame_bytes_for_header(packet_size, 8)
    }

    /// The largest encoded frame this scheme frames at `packet_size` with a frame header of
    /// `header_bytes` (8, or 16 when capture-timing timestamps are appended).
    pub fn max_frame_bytes_for_header(self, packet_size: usize, header_bytes: usize) -> usize {
        let slice = match self {
            Self::Gf8 => packet_size.saturating_sub(16),
            Self::Gf16 => slice_bytes(packet_size).unwrap_or(0),
        };
        (slice * self.max_frame_shards()).saturating_sub(header_bytes)
    }
}

/// The parity a GF(2^16) frame carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gf16Fec {
    /// Parity shards per 100 data shards of each block, at most 100.
    pub percentage: usize,
    /// The fewest parity shards a block with any parity gets (the client's
    /// `minRequiredFecPackets`), never more than its data shards.
    pub minimum: usize,
}

impl Gf16Fec {
    /// The parity the packetizer's own `fec_percent` and `min_fec` ask for.
    pub fn of(packetizer: &VideoPacketizer) -> Self {
        Self {
            percentage: packetizer.fec_percent,
            minimum: packetizer.min_fec,
        }
    }

    /// Parity shards of a block of `data` shards.
    pub fn parity(&self, data: usize) -> usize {
        if data == 0 || self.percentage == 0 {
            return 0;
        }
        (data * self.percentage)
            .div_ceil(100)
            .max(self.minimum.min(data))
            .min(MAX_BLOCK_PARITY_SHARDS)
    }
}

/// One GF(2^16) block: its data and parity shards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gf16Block {
    pub data: usize,
    pub parity: usize,
}

/// Target data shards per GF(2^16) block for low-latency early-block pipelining and L2 cache
/// locality. Larger frames split across up to [`MAX_BLOCKS`] blocks so block 0 hits the wire
/// in under 200 µs while later blocks encode; frames above `TARGET_BLOCK_DATA_SHARDS * MAX_BLOCKS`
/// still scale cleanly up to [`MAX_FRAME_SHARDS`] (`16 * 8192`).
pub const TARGET_BLOCK_DATA_SHARDS: usize = 512;

/// The blocks of a frame of `total_shards` data shards: pipelined at roughly
/// [`TARGET_BLOCK_DATA_SHARDS`] per block up to [`MAX_BLOCKS`], scaling to
/// [`MAX_BLOCK_DATA_SHARDS`] for huge frames. A frame past [`MAX_FRAME_SHARDS`] is refused.
/// Stored inline in [`InlineBlocks`] (at most [`MAX_BLOCKS`]) for zero per-frame heap allocation.
pub fn plan(total_shards: usize, fec: Gf16Fec) -> Result<InlineBlocks<Gf16Block>> {
    ensure!(total_shards > 0, "empty GF(2^16) frame");
    ensure!(fec.percentage <= 100, "GF(2^16) parity above 100%");
    let min_blocks = total_shards.div_ceil(MAX_BLOCK_DATA_SHARDS);
    ensure!(
        min_blocks <= MAX_BLOCKS,
        "frame of {total_shards} shards exceeds {MAX_BLOCKS} GF(2^16) blocks"
    );
    let blocks = total_shards
        .div_ceil(TARGET_BLOCK_DATA_SHARDS)
        .min(MAX_BLOCKS)
        .max(min_blocks);
    let aligned = total_shards.div_ceil(blocks);
    let mut out = InlineBlocks::new();
    for block in 0..blocks {
        let data = total_shards.saturating_sub(block * aligned).min(aligned);
        if data > 0 {
            out.push(Gf16Block {
                data,
                parity: fec.parity(data),
            });
        }
    }
    Ok(out)
}

thread_local! {
    /// The packetizing thread's encoder, reset for each block's shape so its work space is
    /// reused, as Punktfunk's coder keeps one.
    static ENCODER: RefCell<Option<ReedSolomonEncoder>> = const { RefCell::new(None) };
}

/// Strict-provenance writable pointer wrapper shared across disjoint parallel worker ranges.
struct SendMutPtr<T>(*mut T);

impl<T> SendMutPtr<T> {
    #[inline]
    fn ptr(self) -> *mut T {
        self.0
    }
}

impl<T> Clone for SendMutPtr<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for SendMutPtr<T> {}
// SAFETY: Callers derive each pointer from `as_mut_ptr()` and guarantee every concurrent worker
// accesses strictly disjoint ranges with no aliasing `&` / `&mut` until the parallel barrier joins.
unsafe impl<T> Send for SendMutPtr<T> {}
// SAFETY: As above.
unsafe impl<T> Sync for SendMutPtr<T> {}

/// Single-threaded GF(2^16) parity fill over byte column range `col_start..col_end`
/// (relative to each shard's `offset`) of `shards[data..]` from `shards[..data]`.
fn encode_parity_slice_range(
    originals: &[Vec<u8>],
    recovery: &mut [Vec<u8>],
    offset: usize,
    col_start: usize,
    col_end: usize,
) -> Result<()> {
    let data = originals.len();
    let parity = recovery.len();
    let bytes = col_end - col_start;
    let failed = |e: reed_solomon_simd::Error| anyhow!("GF(2^16) parity: {e}");
    ENCODER.with(|cell| {
        let mut cell = cell.borrow_mut();
        match cell.as_mut() {
            Some(encoder) => encoder.reset(data, parity, bytes).map_err(failed)?,
            None => *cell = Some(ReedSolomonEncoder::new(data, parity, bytes).map_err(failed)?),
        }
        let encoder = cell.as_mut().context("GF(2^16) encoder")?;
        let start = offset + col_start;
        let end = offset + col_end;
        for shard in originals.iter() {
            encoder
                .add_original_shard(&shard[start..end])
                .map_err(failed)?;
        }
        let result = encoder.encode().map_err(failed)?;
        let mut produced = 0;
        for (out, parity_bytes) in recovery.iter_mut().zip(result.recovery_iter()) {
            out[start..end].copy_from_slice(parity_bytes);
            produced += 1;
        }
        ensure!(produced == parity, "GF(2^16) parity count");
        Ok(())
    })
}

/// Fills the parity shards `shards[data..]` from the data shards `shards[..data]`, over each
/// shard's bytes from `offset`. Every shard is the same length, and the coded part is an even
/// number of bytes. Large blocks stripe disjoint 64-byte-aligned symbol columns across the
/// persistent packet worker pool so each core's Leopard-RS work space stays L2-resident.
pub fn encode_parity(shards: &mut [Vec<u8>], data: usize, offset: usize) -> Result<()> {
    ensure!(data > 0 && data <= shards.len(), "invalid GF(2^16) block");
    let parity = shards.len() - data;
    if parity == 0 {
        return Ok(());
    }
    let length = shards[0].len();
    ensure!(
        shards.iter().all(|shard| shard.len() == length) && length > offset,
        "GF(2^16) shards differ in length"
    );
    let bytes = length - offset;
    ensure!(
        shard_bytes_ok(bytes),
        "GF(2^16) shard payload must be an even number of bytes, not {bytes}"
    );
    let (originals, recovery) = shards.split_at_mut(data);
    let max_chunks = if data * parity >= 2048 && bytes >= 256 {
        (bytes / 128).min(crate::packet::parallel_concurrency())
    } else {
        1
    };
    if max_chunks <= 1 {
        return encode_parity_slice_range(originals, recovery, offset, 0, bytes);
    }
    let blocks64 = bytes.div_ceil(64);
    let blocks_per_chunk = blocks64.div_ceil(max_chunks);
    let actual_chunks = blocks64.div_ceil(blocks_per_chunk);
    let failed = std::sync::atomic::AtomicBool::new(false);
    // Derive each recovery shard's writable pointer from `as_mut_ptr()` before the parallel
    // barrier and avoid touching `recovery` until `parallel_for_each` joins (Stacked/Tree Borrows).
    let recovery_ptrs: Vec<SendMutPtr<u8>> = recovery
        .iter_mut()
        .map(|shard| SendMutPtr(shard.as_mut_ptr()))
        .collect();
    let recovery_ptrs = recovery_ptrs.as_slice();
    crate::packet::parallel_for_each(actual_chunks, |c| {
        let col_start = (c * blocks_per_chunk * 64).min(bytes);
        let col_end = ((c + 1) * blocks_per_chunk * 64).min(bytes);
        if col_start >= col_end {
            return;
        }
        let col_len = col_end - col_start;
        let start = offset + col_start;
        let end = offset + col_end;
        let res: Result<()> = ENCODER.with(|cell| {
            let mut cell = cell.borrow_mut();
            let err_fn = |e: reed_solomon_simd::Error| anyhow!("GF(2^16) parity: {e}");
            match cell.as_mut() {
                Some(encoder) => encoder.reset(data, parity, col_len).map_err(err_fn)?,
                None => {
                    *cell = Some(ReedSolomonEncoder::new(data, parity, col_len).map_err(err_fn)?)
                }
            }
            let encoder = cell.as_mut().context("GF(2^16) encoder")?;
            for shard in originals.iter() {
                encoder
                    .add_original_shard(&shard[start..end])
                    .map_err(err_fn)?;
            }
            let result = encoder.encode().map_err(err_fn)?;
            let mut produced = 0;
            for (i, parity_bytes) in result.recovery_iter().enumerate().take(parity) {
                // SAFETY: `recovery_ptrs[i].0` was derived from `recovery[i].as_mut_ptr()` with
                // length `length >= end`, `recovery` is not accessed during `parallel_for_each`,
                // and each chunk `c` writes a strictly disjoint column range `start..end`.
                unsafe {
                    std::slice::from_raw_parts_mut(recovery_ptrs[i].ptr().add(start), col_len)
                        .copy_from_slice(parity_bytes);
                }
                produced += 1;
            }
            ensure!(produced == parity, "GF(2^16) parity count");
            Ok(())
        });
        if res.is_err() {
            failed.store(true, std::sync::atomic::Ordering::Release);
        }
    });
    ensure!(
        !failed.load(std::sync::atomic::Ordering::Acquire),
        "GF(2^16) parallel parity encode failed"
    );
    Ok(())
}

/// Single-threaded GF(2^16) slab parity fill over column range `col_start..col_end`
/// (relative to `offset`).
///
/// # Safety
/// `originals` covers `data * stride` readable bytes; `recovery_ptr` covers `parity * stride`
/// writable bytes whose column range `offset + col_start..offset + col_end` is disjoint from
/// any concurrent writer.
#[allow(clippy::too_many_arguments)]
unsafe fn encode_parity_slab_range(
    originals: &[u8],
    recovery_ptr: *mut u8,
    stride: usize,
    data: usize,
    parity: usize,
    offset: usize,
    col_start: usize,
    col_end: usize,
) -> Result<()> {
    let col_len = col_end - col_start;
    let start = offset + col_start;
    let end = offset + col_end;
    let failed = |e: reed_solomon_simd::Error| anyhow!("GF(2^16) parity: {e}");
    ENCODER.with(|cell| {
        let mut cell = cell.borrow_mut();
        match cell.as_mut() {
            Some(encoder) => encoder.reset(data, parity, col_len).map_err(failed)?,
            None => *cell = Some(ReedSolomonEncoder::new(data, parity, col_len).map_err(failed)?),
        }
        let encoder = cell.as_mut().context("GF(2^16) encoder")?;
        for i in 0..data {
            encoder
                .add_original_shard(&originals[i * stride + start..i * stride + end])
                .map_err(failed)?;
        }
        let result = encoder.encode().map_err(failed)?;
        let mut produced = 0;
        for (i, parity_bytes) in result.recovery_iter().enumerate().take(parity) {
            // SAFETY: Caller guarantees `recovery_ptr` covers `parity * stride` writable bytes
            // and `start..end` is disjoint across concurrent column chunks.
            unsafe {
                std::slice::from_raw_parts_mut(recovery_ptr.add(i * stride + start), col_len)
                    .copy_from_slice(parity_bytes);
            }
            produced += 1;
        }
        ensure!(produced == parity, "GF(2^16) parity count");
        Ok(())
    })
}

/// [`encode_parity`] over a contiguous [`PacketSlab`] backing slice of `(data + parity) * stride`
/// bytes, coding `offset..stride` of every shard. Stripes disjoint 64-byte-aligned symbol columns
/// across the persistent packet worker pool on large blocks for L2 cache locality and parallel FFT.
pub fn encode_parity_slab(
    slab: &mut [u8],
    stride: usize,
    data: usize,
    parity: usize,
    offset: usize,
) -> Result<()> {
    ensure!(
        data > 0 && stride > offset && slab.len() >= (data + parity) * stride,
        "invalid GF(2^16) slab"
    );
    if parity == 0 {
        return Ok(());
    }
    let bytes = stride - offset;
    ensure!(
        shard_bytes_ok(bytes),
        "GF(2^16) shard payload must be an even number of bytes, not {bytes}"
    );
    let (originals, recovery) = slab.split_at_mut(data * stride);
    let max_chunks = if data * parity >= 2048 && bytes >= 256 {
        (bytes / 128).min(crate::packet::parallel_concurrency())
    } else {
        1
    };
    if max_chunks <= 1 {
        // SAFETY: Single-threaded access to full `recovery` backing slice.
        return unsafe {
            encode_parity_slab_range(
                originals,
                recovery.as_mut_ptr(),
                stride,
                data,
                parity,
                offset,
                0,
                bytes,
            )
        };
    }
    let blocks64 = bytes.div_ceil(64);
    let blocks_per_chunk = blocks64.div_ceil(max_chunks);
    let actual_chunks = blocks64.div_ceil(blocks_per_chunk);
    let failed = std::sync::atomic::AtomicBool::new(false);
    let rec_ptr = SendMutPtr(recovery.as_mut_ptr());
    crate::packet::parallel_for_each(actual_chunks, |c| {
        let col_start = (c * blocks_per_chunk * 64).min(bytes);
        let col_end = ((c + 1) * blocks_per_chunk * 64).min(bytes);
        if col_start >= col_end {
            return;
        }
        // SAFETY: `originals` is read-only; each chunk `c` writes disjoint column range
        // `offset + col_start..offset + col_end` across `parity` shards in `recovery`.
        let res = unsafe {
            encode_parity_slab_range(
                originals,
                rec_ptr.ptr(),
                stride,
                data,
                parity,
                offset,
                col_start,
                col_end,
            )
        };
        if res.is_err() {
            failed.store(true, std::sync::atomic::Ordering::Release);
        }
    });
    ensure!(
        !failed.load(std::sync::atomic::Ordering::Acquire),
        "GF(2^16) parallel slab parity encode failed"
    );
    Ok(())
}

impl VideoPacketizer {
    /// One frame framed with GF(2^16) FEC, for a stream that negotiated [`FecScheme::Gf16`]:
    /// the same RTP and Moonlight headers, sequence, frame index and encryption as
    /// [`Self::encode_recovery`], plus the [`MULTI_FEC_FLAG_GF16`] flag and a [`BlockHeader`] on
    /// every packet, and parity over the payload only. `payload` is the encoded picture, or a
    /// PyroWave container. The 8-byte frame header and the last packet's length are as Moonlight
    /// frames them.
    pub fn encode_gf16<'a>(
        &mut self,
        payload: impl Into<Payload<'a>>,
        idr: bool,
        after_invalidation: bool,
        timestamp: u32,
        latency_us: u64,
        fec: Gf16Fec,
    ) -> Result<Vec<Vec<u8>>> {
        self.encode_gf16_with_options(
            payload,
            idr,
            after_invalidation,
            timestamp,
            latency_us,
            fec,
            FrameOptions::default(),
        )
    }

    /// [`Self::encode_gf16`] with [`FrameOptions`] (LTR `extra_flags` and optional ChaCha20 key).
    #[allow(clippy::too_many_arguments)]
    pub fn encode_gf16_with_options<'a>(
        &mut self,
        payload: impl Into<Payload<'a>>,
        idr: bool,
        after_invalidation: bool,
        timestamp: u32,
        latency_us: u64,
        fec: Gf16Fec,
        options: FrameOptions,
    ) -> Result<Vec<Vec<u8>>> {
        let (packet_count, _, mut next) = self.gf16_blocks_inner(
            payload.into(),
            idr,
            after_invalidation,
            timestamp,
            latency_us,
            fec,
            options,
        )?;
        let mut packets = Vec::with_capacity(packet_count);
        loop {
            let mut block = Vec::new();
            let filled = next(&mut block)?;
            if filled == 0 {
                break;
            }
            block.truncate(filled);
            packets.extend(block);
        }
        Ok(packets)
    }

    /// Build each GF(2^16) FEC block into reusable shard buffers (`shards[..filled]`),
    /// returning `(total_packets, block_plan, next_block)`. Returning `0` means the frame
    /// is finished. Existing shard buffers in `shards` are overwritten in place without
    /// per-frame allocation, matching [`Self::conventional_blocks_planned_with_options`].
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub fn gf16_blocks_with_options<'a>(
        &'a mut self,
        payload: impl Into<Payload<'a>>,
        idr: bool,
        after_invalidation: bool,
        timestamp: u32,
        latency_us: u64,
        fec: Gf16Fec,
        options: FrameOptions,
    ) -> Result<(
        usize,
        InlineBlocks<Gf16Block>,
        impl FnMut(&mut PacketBlock) -> Result<usize> + 'a,
    )> {
        self.gf16_blocks_inner(
            payload.into(),
            idr,
            after_invalidation,
            timestamp,
            latency_us,
            fec,
            options,
        )
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn gf16_blocks_inner<'a>(
        &'a mut self,
        payload: Payload<'a>,
        idr: bool,
        after_invalidation: bool,
        timestamp: u32,
        latency_us: u64,
        fec: Gf16Fec,
        options: FrameOptions,
    ) -> Result<(
        usize,
        InlineBlocks<Gf16Block>,
        impl FnMut(&mut PacketBlock) -> Result<usize> + 'a,
    )> {
        if !(256..=usize::from(rubylight_protocol::video_packet::MAX_VIDEO_PACKET))
            .contains(&self.packet_size)
        {
            bail!("invalid packetizer parameters");
        }
        let block_size = self.packet_size + 16;
        let slice = slice_bytes(self.packet_size).context("invalid packetizer parameters")?;
        ensure!(
            shard_bytes_ok(slice),
            "GF(2^16) shard payload must be an even number of bytes, not {slice}"
        );
        let header_len = crate::pyrowave::frame_header_bytes(options.capture_start_us.is_some());
        let payload_len = payload.len();
        ensure!(payload_len > 0, "encoded frame is empty");
        if payload_len > FecScheme::Gf16.max_frame_bytes_for_header(self.packet_size, header_len) {
            // As with Moonlight framing, a dropped frame still takes its index.
            self.frame = self.frame.wrapping_add(1);
            bail!("encoded frame exceeds the GF(2^16) frame limit");
        }
        let total = payload_len + header_len;
        let total_shards = total.div_ceil(slice);
        let blocks = plan(total_shards, fec)?;
        let packet_count: usize = blocks.iter().map(|b| b.data + b.parity).sum();
        let mut header_buf = [0u8; 16];
        header_buf[0] = 1;
        header_buf[1..3].copy_from_slice(&((latency_us / 100).min(65535) as u16).to_le_bytes());
        header_buf[3] = if idr {
            2
        } else if after_invalidation {
            5
        } else {
            1
        };
        let last = total % slice;
        header_buf[4..6]
            .copy_from_slice(&((if last == 0 { slice } else { last }) as u16).to_le_bytes());
        if let Some(ts) = options.capture_start_us {
            header_buf[8..16].copy_from_slice(&ts.to_le_bytes());
        }
        let sealer = self.video_sealer(options.chacha_key.as_ref());
        let envelope = if sealer.is_some() { 32 } else { 0 };
        let frame = self.frame;
        let block_count = blocks.len();
        let blocks_out = blocks;
        let mut plan_iter = blocks.into_iter().enumerate();
        let mut cursor = payload.cursor();
        let mut first_shard = 0;
        let next = move |shards: &mut PacketBlock| -> Result<usize> {
            let Some((index, block)) = plan_iter.next() else {
                return Ok(0);
            };
            let count = block.data;
            let needed = count + block.parity;
            if shards.len() < needed {
                shards.resize_with(needed, Vec::new);
            }
            let active = &mut shards[..needed];
            for shard in active.iter_mut() {
                shard.resize(envelope + block_size, 0);
            }
            let header = &header_buf[..header_len];
            for (i, shard) in active.iter_mut().take(count).enumerate() {
                let s = &mut shard[envelope + PAYLOAD_OFFSET..];
                let offset = (first_shard + i) * slice;
                let h = header.len().saturating_sub(offset).min(slice);
                if h > 0 {
                    s[..h].copy_from_slice(&header[offset..offset + h]);
                }
                let begin = offset.saturating_sub(header.len());
                let n = (slice - h).min(payload_len.saturating_sub(begin));
                if n > 0 {
                    cursor.copy_to(begin, &mut s[h..h + n]);
                }
                // Clear trailing bytes left over when reusing a pooled shard buffer.
                s[h + n..].fill(0);
            }
            encode_parity(active, count, envelope + PAYLOAD_OFFSET)?;
            let base_seq = self.sequence;
            let base_iv = self.iv_counter;
            if sealer.is_some() {
                self.iv_counter = self
                    .iv_counter
                    .checked_add(needed as u64)
                    .context("video nonce exhausted")?;
            }
            let ts_bytes = timestamp.to_be_bytes();
            let frame_bytes = frame.to_le_bytes();
            let fec_field = ((fec.percentage as u32) << 4).to_le_bytes();
            let finalize_one = |i: usize, shard: &mut Vec<u8>| -> Result<()> {
                let s = &mut shard[envelope..];
                let sequence = base_seq.wrapping_add(i as u32);
                s[0] = 0x90;
                s[1] = 0;
                s[2..4].copy_from_slice(&(sequence as u16).to_be_bytes());
                s[4..8].copy_from_slice(&ts_bytes);
                s[8..16].fill(0);
                s[16..20].copy_from_slice(&(sequence << 8).to_le_bytes());
                s[20..24].copy_from_slice(&frame_bytes);
                // Picture data, the block's first and last data shard; parity carries none.
                s[24] = if i < count {
                    1 | if i == 0 { 4 } else { 0 } | if i == count - 1 { 2 } else { 0 }
                } else {
                    0
                };
                s[25] = options.extra_flags;
                s[MULTI_FEC_FLAGS_OFFSET] = 0x10 | MULTI_FEC_FLAG_GF16;
                s[27] = 0;
                s[28..32].copy_from_slice(&fec_field);
                let block_header = BlockHeader {
                    shard_index: i as u16,
                    data_shards: count as u16,
                    parity_shards: block.parity as u16,
                    block_index: index as u8,
                    block_count: block_count as u8,
                };
                s[HEADER_OFFSET..PAYLOAD_OFFSET].copy_from_slice(&block_header.encode());
                if let Some(sealer) = &sealer {
                    let mut iv = [0; 12];
                    iv[..8].copy_from_slice(&(base_iv + i as u64).to_le_bytes());
                    iv[11] = b'V';
                    let tag = sealer.seal(&iv, s)?;
                    shard[..12].copy_from_slice(&iv);
                    shard[12..16].copy_from_slice(&frame_bytes);
                    shard[16..32].copy_from_slice(&tag);
                }
                Ok(())
            };
            if sealer.is_some() && needed >= 96 {
                let chunks = (needed / 64)
                    .clamp(2, crate::packet::parallel_concurrency())
                    .min(needed);
                let per_chunk = needed.div_ceil(chunks);
                let actual = needed.div_ceil(per_chunk);
                let failed = std::sync::atomic::AtomicBool::new(false);
                let ptr = SendMutPtr(active.as_mut_ptr());
                crate::packet::parallel_for_each(actual, |c| {
                    let start_i = c * per_chunk;
                    let end_i = (start_i + per_chunk).min(needed);
                    for i in start_i..end_i {
                        // SAFETY: Disjoint `active[i]` element inside `active[..needed]`.
                        let shard = unsafe { &mut *ptr.ptr().add(i) };
                        if finalize_one(i, shard).is_err() {
                            failed.store(true, std::sync::atomic::Ordering::Release);
                        }
                    }
                });
                ensure!(
                    !failed.load(std::sync::atomic::Ordering::Acquire),
                    "GF(2^16) video packet sealing failed"
                );
            } else {
                for (i, shard) in active.iter_mut().enumerate() {
                    finalize_one(i, shard)?;
                }
            }
            self.sequence = self.sequence.wrapping_add(needed as u32);
            if index == 0 {
                self.frame = self.frame.wrapping_add(1);
            }
            first_shard += count;
            Ok(needed)
        };
        Ok((packet_count, blocks_out, next))
    }

    /// Pooled iterator over GF(2^16) FEC blocks drawing reusable [`PacketBlock`]s from `pool`,
    /// mirroring [`Self::pyrowave_blocks_pooled_with_options`].
    #[allow(clippy::too_many_arguments)]
    pub fn gf16_blocks_pooled_with_options<'a>(
        &'a mut self,
        payload: impl Into<Payload<'a>>,
        idr: bool,
        after_invalidation: bool,
        timestamp: u32,
        latency_us: u64,
        fec: Gf16Fec,
        pool: Option<&'a BlockPool>,
        options: FrameOptions,
    ) -> Result<(usize, impl Iterator<Item = Result<PooledBlock>> + 'a)> {
        let (packet_count, _, mut next) = self.gf16_blocks_inner(
            payload.into(),
            idr,
            after_invalidation,
            timestamp,
            latency_us,
            fec,
            options,
        )?;
        let blocks = std::iter::from_fn(move || {
            let mut packets = pool.map(BlockPool::take).unwrap_or_default();
            match next(&mut packets) {
                Ok(0) => {
                    if let Some(pool) = pool {
                        pool.unused(packets);
                    }
                    None
                }
                Ok(filled) => Some(Ok((packets, filled))),
                Err(error) => {
                    if let Some(pool) = pool {
                        pool.give(packets);
                    }
                    Some(Err(error))
                }
            }
        });
        Ok((packet_count, blocks))
    }

    /// Build each GF(2^16) FEC block into a caller-provided contiguous [`PacketSlab`],
    /// returning `(total_packets, layout, next_block)`. `layout` carries each block's
    /// `(data_shards, parity_shards)` in send order for `Part.first`/`last` and planned
    /// recovery accounting before block 0 is built.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub fn gf16_blocks_slab_with_options<'a>(
        &'a mut self,
        payload: impl Into<Payload<'a>>,
        idr: bool,
        after_invalidation: bool,
        timestamp: u32,
        latency_us: u64,
        fec: Gf16Fec,
        options: FrameOptions,
    ) -> Result<(
        usize,
        InlineBlocks<(usize, usize)>,
        impl FnMut(&mut PacketSlab) -> Result<usize> + 'a,
    )> {
        self.gf16_slab_blocks_inner(
            payload.into(),
            idr,
            after_invalidation,
            timestamp,
            latency_us,
            fec,
            options,
        )
    }

    /// Pooled iterator over GF(2^16) FEC blocks writing directly into contiguous
    /// [`PacketSlab`]s, returning `(packet_count, layout, blocks)` so planned
    /// recovery accounting and `Part.first`/`last` are known before block 0.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    pub fn gf16_blocks_slab_pooled_with_layout_options<'a>(
        &'a mut self,
        payload: impl Into<Payload<'a>>,
        idr: bool,
        after_invalidation: bool,
        timestamp: u32,
        latency_us: u64,
        fec: Gf16Fec,
        pool: Option<&'a SlabPool>,
        options: FrameOptions,
    ) -> Result<(
        usize,
        InlineBlocks<(usize, usize)>,
        impl Iterator<Item = Result<PacketSlab>> + 'a,
    )> {
        let (packet_count, layout, mut next) = self.gf16_slab_blocks_inner(
            payload.into(),
            idr,
            after_invalidation,
            timestamp,
            latency_us,
            fec,
            options,
        )?;
        let blocks = std::iter::from_fn(move || {
            let mut slab = pool.map(SlabPool::take).unwrap_or_default();
            match next(&mut slab) {
                Ok(0) => {
                    if let Some(pool) = pool {
                        pool.unused(slab);
                    }
                    None
                }
                Ok(_) => Some(Ok(slab)),
                Err(error) => {
                    if let Some(pool) = pool {
                        pool.give(slab);
                    }
                    Some(Err(error))
                }
            }
        });
        Ok((packet_count, layout, blocks))
    }

    /// Pooled iterator over GF(2^16) FEC blocks writing directly into contiguous [`PacketSlab`]s
    /// drawn from `pool` for zero per-packet heap allocations and single-`WSABUF` GSO.
    #[allow(clippy::too_many_arguments)]
    pub fn gf16_blocks_slab_pooled_with_options<'a>(
        &'a mut self,
        payload: impl Into<Payload<'a>>,
        idr: bool,
        after_invalidation: bool,
        timestamp: u32,
        latency_us: u64,
        fec: Gf16Fec,
        pool: Option<&'a SlabPool>,
        options: FrameOptions,
    ) -> Result<(usize, impl Iterator<Item = Result<PacketSlab>> + 'a)> {
        let (packet_count, _, iter) = self.gf16_blocks_slab_pooled_with_layout_options(
            payload,
            idr,
            after_invalidation,
            timestamp,
            latency_us,
            fec,
            pool,
            options,
        )?;
        Ok((packet_count, iter))
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn gf16_slab_blocks_inner<'a>(
        &'a mut self,
        payload: Payload<'a>,
        idr: bool,
        after_invalidation: bool,
        timestamp: u32,
        latency_us: u64,
        fec: Gf16Fec,
        options: FrameOptions,
    ) -> Result<(
        usize,
        InlineBlocks<(usize, usize)>,
        impl FnMut(&mut PacketSlab) -> Result<usize> + 'a,
    )> {
        if !(256..=usize::from(rubylight_protocol::video_packet::MAX_VIDEO_PACKET))
            .contains(&self.packet_size)
        {
            bail!("invalid packetizer parameters");
        }
        let block_size = self.packet_size + 16;
        let slice = slice_bytes(self.packet_size).context("invalid packetizer parameters")?;
        ensure!(
            shard_bytes_ok(slice),
            "GF(2^16) shard payload must be an even number of bytes, not {slice}"
        );
        let header_len = crate::pyrowave::frame_header_bytes(options.capture_start_us.is_some());
        let payload_len = payload.len();
        ensure!(payload_len > 0, "encoded frame is empty");
        if payload_len > FecScheme::Gf16.max_frame_bytes_for_header(self.packet_size, header_len) {
            self.frame = self.frame.wrapping_add(1);
            bail!("encoded frame exceeds the GF(2^16) frame limit");
        }
        let total = payload_len + header_len;
        let total_shards = total.div_ceil(slice);
        let blocks = plan(total_shards, fec)?;
        let layout: InlineBlocks<(usize, usize)> = blocks
            .iter()
            .map(|block| (block.data, block.parity))
            .collect();
        let packet_count: usize = blocks.iter().map(|b| b.data + b.parity).sum();
        let mut header_buf = [0u8; 16];
        header_buf[0] = 1;
        header_buf[1..3].copy_from_slice(&((latency_us / 100).min(65535) as u16).to_le_bytes());
        header_buf[3] = if idr {
            2
        } else if after_invalidation {
            5
        } else {
            1
        };
        let last = total % slice;
        header_buf[4..6]
            .copy_from_slice(&((if last == 0 { slice } else { last }) as u16).to_le_bytes());
        if let Some(ts) = options.capture_start_us {
            header_buf[8..16].copy_from_slice(&ts.to_le_bytes());
        }
        let sealer = self.video_sealer(options.chacha_key.as_ref());
        let envelope = if sealer.is_some() { 32 } else { 0 };
        let stride = envelope + block_size;
        let frame = self.frame;
        let block_count = blocks.len();
        let mut plan_iter = blocks.into_iter().enumerate();
        let mut cursor = payload.cursor();
        let mut first_shard = 0;
        let next = move |slab: &mut PacketSlab| -> Result<usize> {
            let Some((index, block)) = plan_iter.next() else {
                return Ok(0);
            };
            let count = block.data;
            let needed = count + block.parity;
            slab.prepare(needed, stride);
            let raw = slab.as_bytes_mut();
            let header = &header_buf[..header_len];
            let base_seq = self.sequence;
            let ts_bytes = timestamp.to_be_bytes();
            let frame_bytes = frame.to_le_bytes();
            let fec_field = ((fec.percentage as u32) << 4).to_le_bytes();
            let write_headers = |i: usize, shard: &mut [u8]| {
                let s = &mut shard[envelope..];
                let sequence = base_seq.wrapping_add(i as u32);
                s[0] = 0x90;
                s[1] = 0;
                s[2..4].copy_from_slice(&(sequence as u16).to_be_bytes());
                s[4..8].copy_from_slice(&ts_bytes);
                s[8..16].fill(0);
                s[16..20].copy_from_slice(&(sequence << 8).to_le_bytes());
                s[20..24].copy_from_slice(&frame_bytes);
                s[24] = if i < count {
                    1 | if i == 0 { 4 } else { 0 } | if i == count - 1 { 2 } else { 0 }
                } else {
                    0
                };
                s[25] = options.extra_flags;
                s[MULTI_FEC_FLAGS_OFFSET] = 0x10 | MULTI_FEC_FLAG_GF16;
                s[27] = 0;
                s[28..32].copy_from_slice(&fec_field);
                let block_header = BlockHeader {
                    shard_index: i as u16,
                    data_shards: count as u16,
                    parity_shards: block.parity as u16,
                    block_index: index as u8,
                    block_count: block_count as u8,
                };
                s[HEADER_OFFSET..PAYLOAD_OFFSET].copy_from_slice(&block_header.encode());
            };
            let coded_offset = envelope + PAYLOAD_OFFSET;
            let max_chunks = if matches!(payload, Payload::Bytes(_))
                && block.parity > 0
                && count * block.parity >= 2048
                && slice >= 256
            {
                (slice / 128).min(crate::packet::parallel_concurrency())
            } else {
                1
            };
            let mut plain_data_headers_written = false;
            if let Payload::Bytes(src) = payload
                && max_chunks > 1
            {
                // Fuse parallel data-shard copy (disjoint shards per worker) with direct-from-`src`
                // column-striped GF(2^16) parity encoding in a single pool barrier, eliminating
                // cross-core RFO stalls and 4K-strided reads of `raw` between copy and FFT.
                let blocks64 = slice.div_ceil(64);
                let blocks_per_chunk = blocks64.div_ceil(max_chunks);
                let actual_chunks = blocks64.div_ceil(blocks_per_chunk);
                let shards_per_chunk = count.div_ceil(actual_chunks);
                let failed = std::sync::atomic::AtomicBool::new(false);
                let raw_ptr = SendMutPtr(raw.as_mut_ptr());
                let write_plain_headers = sealer.is_none();
                crate::packet::parallel_for_each(actual_chunks, |c| {
                    // 1. Copy this worker's disjoint data shards into `raw` (and write plain headers
                    //    while the cache lines are hot in this core's L1d).
                    let s0 = (c * shards_per_chunk).min(count);
                    let s1 = ((c + 1) * shards_per_chunk).min(count);
                    for i in s0..s1 {
                        // SAFETY: Disjoint `i * stride..(i + 1) * stride` range within `raw[..count * stride]`.
                        let shard = unsafe {
                            std::slice::from_raw_parts_mut(raw_ptr.ptr().add(i * stride), stride)
                        };
                        let s = &mut shard[coded_offset..];
                        let offset = (first_shard + i) * slice;
                        let h = header.len().saturating_sub(offset).min(slice);
                        if h > 0 {
                            s[..h].copy_from_slice(&header[offset..offset + h]);
                        }
                        let begin = offset.saturating_sub(header.len());
                        let n = (slice - h).min(payload_len.saturating_sub(begin));
                        if n > 0 {
                            s[h..h + n].copy_from_slice(&src[begin..begin + n]);
                        }
                        s[h + n..].fill(0);
                        if write_plain_headers {
                            write_headers(i, shard);
                        }
                    }
                    // 2. Encode this worker's disjoint 64B-aligned symbol columns directly from
                    //    read-only `header` + `src` into `raw[count * stride..needed * stride]`.
                    let col_start = (c * blocks_per_chunk * 64).min(slice);
                    let col_end = ((c + 1) * blocks_per_chunk * 64).min(slice);
                    if col_start >= col_end {
                        return;
                    }
                    let col_len = col_end - col_start;
                    let start = coded_offset + col_start;
                    let res: Result<()> = ENCODER.with(|cell| {
                        let mut cell = cell.borrow_mut();
                        let err_fn = |e: reed_solomon_simd::Error| anyhow!("GF(2^16) parity: {e}");
                        match cell.as_mut() {
                            Some(encoder) => encoder
                                .reset(count, block.parity, col_len)
                                .map_err(err_fn)?,
                            None => {
                                *cell = Some(
                                    ReedSolomonEncoder::new(count, block.parity, col_len)
                                        .map_err(err_fn)?,
                                )
                            }
                        }
                        let encoder = cell.as_mut().context("GF(2^16) encoder")?;
                        let mut edge_stack = [0u8; 1024];
                        let mut edge_heap = Vec::new();
                        let hlen = header.len();
                        for i in 0..count {
                            let offset = (first_shard + i) * slice;
                            if offset >= hlen {
                                let src_start = offset - hlen + col_start;
                                if src_start + col_len <= src.len() {
                                    encoder
                                        .add_original_shard(&src[src_start..src_start + col_len])
                                        .map_err(err_fn)?;
                                    continue;
                                }
                            }
                            let dst: &mut [u8] = if col_len <= edge_stack.len() {
                                &mut edge_stack[..col_len]
                            } else {
                                if edge_heap.len() != col_len {
                                    edge_heap.resize(col_len, 0);
                                }
                                &mut edge_heap[..col_len]
                            };
                            let stream_start = offset + col_start;
                            let h = hlen.saturating_sub(stream_start).min(col_len);
                            if h > 0 {
                                dst[..h].copy_from_slice(&header[stream_start..stream_start + h]);
                            }
                            let src_begin = stream_start.saturating_sub(hlen);
                            let n = (col_len - h).min(src.len().saturating_sub(src_begin));
                            if n > 0 {
                                dst[h..h + n].copy_from_slice(&src[src_begin..src_begin + n]);
                            }
                            dst[h + n..].fill(0);
                            encoder.add_original_shard(dst).map_err(err_fn)?;
                        }
                        let result = encoder.encode().map_err(err_fn)?;
                        let mut produced = 0;
                        for (p, parity_bytes) in
                            result.recovery_iter().enumerate().take(block.parity)
                        {
                            // SAFETY: Disjoint column range `start..start + col_len` within parity
                            // shard `count + p` (`raw[count * stride..needed * stride]`), disjoint
                            // from both data shards `0..count` and other workers' column ranges.
                            unsafe {
                                std::slice::from_raw_parts_mut(
                                    raw_ptr.ptr().add((count + p) * stride + start),
                                    col_len,
                                )
                                .copy_from_slice(parity_bytes);
                            }
                            produced += 1;
                        }
                        ensure!(produced == block.parity, "GF(2^16) parity count");
                        Ok(())
                    });
                    if res.is_err() {
                        failed.store(true, std::sync::atomic::Ordering::Release);
                    }
                });
                ensure!(
                    !failed.load(std::sync::atomic::Ordering::Acquire),
                    "GF(2^16) parallel parity encode failed"
                );
                plain_data_headers_written = write_plain_headers;
            } else {
                for i in 0..count {
                    let s = &mut raw[i * stride + coded_offset..(i + 1) * stride];
                    let offset = (first_shard + i) * slice;
                    let h = header.len().saturating_sub(offset).min(slice);
                    if h > 0 {
                        s[..h].copy_from_slice(&header[offset..offset + h]);
                    }
                    let begin = offset.saturating_sub(header.len());
                    let n = (slice - h).min(payload_len.saturating_sub(begin));
                    if n > 0 {
                        cursor.copy_to(begin, &mut s[h..h + n]);
                    }
                    s[h + n..].fill(0);
                }
                encode_parity_slab(raw, stride, count, block.parity, coded_offset)?;
            }
            let base_iv = self.iv_counter;
            if sealer.is_some() {
                self.iv_counter = self
                    .iv_counter
                    .checked_add(needed as u64)
                    .context("video nonce exhausted")?;
            }
            let finalize_one = |i: usize, shard: &mut [u8]| -> Result<()> {
                write_headers(i, shard);
                if let Some(sealer) = &sealer {
                    let s = &mut shard[envelope..];
                    let mut iv = [0; 12];
                    iv[..8].copy_from_slice(&(base_iv + i as u64).to_le_bytes());
                    iv[11] = b'V';
                    let tag = sealer.seal(&iv, s)?;
                    shard[..12].copy_from_slice(&iv);
                    shard[12..16].copy_from_slice(&frame_bytes);
                    shard[16..32].copy_from_slice(&tag);
                }
                Ok(())
            };
            if sealer.is_some() && needed >= 96 {
                let chunks = (needed / 64)
                    .clamp(2, crate::packet::parallel_concurrency())
                    .min(needed);
                let per_chunk = needed.div_ceil(chunks);
                let actual = needed.div_ceil(per_chunk);
                let failed = std::sync::atomic::AtomicBool::new(false);
                let ptr = SendMutPtr(raw.as_mut_ptr());
                crate::packet::parallel_for_each(actual, |c| {
                    let start_i = c * per_chunk;
                    let end_i = (start_i + per_chunk).min(needed);
                    for i in start_i..end_i {
                        // SAFETY: Disjoint `i * stride..(i + 1) * stride` range within `raw`.
                        let shard = unsafe {
                            std::slice::from_raw_parts_mut(ptr.ptr().add(i * stride), stride)
                        };
                        if finalize_one(i, shard).is_err() {
                            failed.store(true, std::sync::atomic::Ordering::Release);
                        }
                    }
                });
                ensure!(
                    !failed.load(std::sync::atomic::Ordering::Acquire),
                    "GF(2^16) video packet sealing failed"
                );
            } else {
                let start_i = if plain_data_headers_written { count } else { 0 };
                for i in start_i..needed {
                    finalize_one(i, &mut raw[i * stride..(i + 1) * stride])?;
                }
            }
            self.sequence = self.sequence.wrapping_add(needed as u32);
            if index == 0 {
                self.frame = self.frame.wrapping_add(1);
            }
            first_shard += count;
            Ok(needed)
        };
        Ok((packet_count, layout, next))
    }
}

/// The highest PyroWave bitrate a GF(2^16) stream may run at: 8 Gbit/s. Past Moonlight's
/// four blocks a frame is bounded by [`MAX_FRAME_SHARDS`] instead, which 8 Gbit/s at 30 fps
/// (33 MB a frame) fills to a fifth at 1392-byte packets.
pub const PYROWAVE_GF16_MAX_KBPS: u32 = 8_000_000;

/// The highest PyroWave bitrate for a stream's scheme: [`PYROWAVE_GF16_MAX_KBPS`] with
/// GF(2^16) framing, otherwise the negotiation's ceiling ([`crate::rtsp::MAX_BITRATE_KBPS`]).
pub fn pyrowave_max_kbps(scheme: FecScheme) -> u32 {
    match scheme {
        FecScheme::Gf8 => crate::rtsp::MAX_BITRATE_KBPS,
        FecScheme::Gf16 => PYROWAVE_GF16_MAX_KBPS,
    }
}

/// The fewest bits per pixel, in hundredths, a PyroWave quality may ask for: 0.5, Steam's
/// 500 Mbit/s ceiling at 4K120.
pub const BPP_FLOOR_X100: u16 = 50;
/// The most bits per pixel, in hundredths: 5.0, the project's clean-picture target below 1080p
/// ([`crate::pyrowave::recommended_kbps`]).
pub const BPP_MAX_X100: u16 = 500;

/// A client's asked quality in hundredths of a bit per pixel, held inside
/// [`BPP_FLOOR_X100`]..=[`BPP_MAX_X100`]; 0 asks nothing and leaves the host's own rate.
pub fn bpp_of_x100(x100: u16) -> Option<u16> {
    (x100 != 0).then(|| x100.clamp(BPP_FLOOR_X100, BPP_MAX_X100))
}

/// The PyroWave bitrate in kbit/s, rounded up, for `bpp_x100` hundredths of a bit per pixel of a
/// 4:2:0 8-bit picture of `width` x `height` at `fps_millihz`. 4:4:4 carries twice the samples
/// but costs 1.625 times, as chroma compresses better than luma; 10-bit planes add 15 %.
/// Unclamped and saturating: [`pyrowave_kbps`] bounds it.
pub fn bpp_kbps(
    width: u32,
    height: u32,
    fps_millihz: u32,
    chroma_444: bool,
    ten_bit: bool,
    bpp_x100: u16,
) -> u32 {
    let chroma: u128 = if chroma_444 { 1625 } else { 1000 };
    let depth: u128 = if ten_bit { 115 } else { 100 };
    // millihertz, hundredths of a bit, the two scales and bits per kilobit.
    let scale: u128 = 1000 * 100 * 1000 * 100 * 1000;
    [
        u128::from(height),
        u128::from(fps_millihz),
        u128::from(bpp_x100),
        chroma,
        depth,
    ]
    .into_iter()
    .try_fold(u128::from(width), u128::checked_mul)
    .map_or(u32::MAX, |product| {
        product.div_ceil(scale).min(u128::from(u32::MAX)) as u32
    })
}

/// [`bpp_kbps`] held to the stream's ceiling, [`pyrowave_max_kbps`].
pub fn pyrowave_kbps(
    width: u32,
    height: u32,
    fps_millihz: u32,
    chroma_444: bool,
    ten_bit: bool,
    bpp_x100: u16,
    scheme: FecScheme,
) -> u32 {
    bpp_kbps(width, height, fps_millihz, chroma_444, ten_bit, bpp_x100)
        .min(pyrowave_max_kbps(scheme))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod parallel_column_tests {
    use super::*;

    #[test]
    fn parallel_column_striped_parity_matches_single_encoder_bit_for_bit() {
        for (data, parity, offset, payload_bytes) in [
            (256usize, 52usize, 44usize, 1360usize),
            (300, 60, 76, 1360),
            (180, 36, 44, 1302),
            (128, 24, 0, 514),
        ] {
            let stride = offset + payload_bytes;
            let mut shards: Vec<Vec<u8>> = (0..data + parity)
                .map(|i| {
                    if i < data {
                        (0..stride)
                            .map(|b| ((i * 131 + b * 37) ^ (b >> 3)) as u8)
                            .collect()
                    } else {
                        vec![0xAAu8; stride]
                    }
                })
                .collect();

            // Reference single-threaded ReedSolomonEncoder across the whole shard.
            let mut ref_enc = ReedSolomonEncoder::new(data, parity, payload_bytes).unwrap();
            for s in &shards[..data] {
                ref_enc.add_original_shard(&s[offset..]).unwrap();
            }
            let ref_res = ref_enc.encode().unwrap();
            let expected: Vec<Vec<u8>> = ref_res.recovery_iter().map(|r| r.to_vec()).collect();

            // 1. Slab path
            let mut slab = vec![0xAAu8; (data + parity) * stride];
            for i in 0..data {
                slab[i * stride..(i + 1) * stride].copy_from_slice(&shards[i]);
            }
            encode_parity_slab(&mut slab, stride, data, parity, offset).unwrap();
            for p in 0..parity {
                let got = &slab[(data + p) * stride + offset..(data + p + 1) * stride];
                assert_eq!(got, expected[p].as_slice(), "slab parity shard {p}");
                // Prefix bytes before `offset` must remain untouched.
                let prefix = &slab[(data + p) * stride..(data + p) * stride + offset];
                assert!(prefix.iter().all(|&b| b == 0xAA));
            }

            // 2. Vec<Vec<u8>> path
            encode_parity(&mut shards, data, offset).unwrap();
            for p in 0..parity {
                assert_eq!(
                    &shards[data + p][offset..],
                    expected[p].as_slice(),
                    "vec parity shard {p}"
                );
                // Prefix bytes before `offset` must remain untouched.
                assert!(shards[data + p][..offset].iter().all(|&b| b == 0xAA));
            }
        }
    }

    #[test]
    fn fused_parallel_gf16_slab_matches_scalar_packetizer_bit_for_bit() {
        // Non-multiple-of-slice length spanning 2 blocks (>2048 data*parity per block) exercises
        // header shard 0, interior direct-from-src shards, and trailing zero-padded shard.
        let payload: Vec<u8> = (0..750_123usize)
            .map(|i| ((i * 53) ^ (i >> 7)) as u8)
            .collect();
        for (key, capture_ts) in [
            (None, None),
            (Some([0x42u8; 16]), None),
            (None, Some(987_654_321u64)),
            (Some([0x77u8; 16]), Some(123_456u64)),
        ] {
            let mut scalar = VideoPacketizer {
                sequence: 17,
                iv_counter: 99,
                frame: 5,
                packet_size: 1392,
                fec_percent: 20,
                min_fec: 2,
                key,
            };
            let mut slab_pkt = scalar.clone();
            let fec = Gf16Fec::of(&scalar);
            let opts = FrameOptions::default().with_capture_start(capture_ts);

            let (n_scalar, _, mut next_scalar) = scalar
                .gf16_blocks_with_options(&payload[..], true, false, 9000, 1234, fec, opts)
                .unwrap();
            let (n_slab, _, mut next_slab) = slab_pkt
                .gf16_blocks_slab_with_options(&payload[..], true, false, 9000, 1234, fec, opts)
                .unwrap();
            assert_eq!(n_scalar, n_slab);

            let mut vec_block = Vec::new();
            let mut slab = PacketSlab::default();
            let mut block_idx = 0usize;
            loop {
                let got_scalar = next_scalar(&mut vec_block).unwrap();
                let got_slab = next_slab(&mut slab).unwrap();
                assert_eq!(got_scalar, got_slab, "block {block_idx} count");
                if got_scalar == 0 {
                    break;
                }
                assert_eq!(
                    slab.to_vec_packets(),
                    vec_block[..got_scalar],
                    "block {block_idx} mismatch (key={:?}, ts={:?})",
                    key.is_some(),
                    capture_ts
                );
                block_idx += 1;
            }
            assert!(block_idx >= 2);
            drop(next_scalar);
            drop(next_slab);
            assert_eq!(
                (slab_pkt.sequence, slab_pkt.iv_counter, slab_pkt.frame),
                (scalar.sequence, scalar.iv_counter, scalar.frame)
            );
        }
    }
}
