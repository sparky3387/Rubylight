//! Whole frames sent block by block (`video_send_early_blocks`).
//!
//! A frame the encoder returned whole goes to the paced sender one FEC
//! block at a time, each as soon as it is built, so its first packets leave
//! while the rest still need parity and encryption. 6772d4019 measured it
//! for PyroWave (first block after 0.2 ms instead of 1.8 at 4K); the sender's
//! own thread (031dc57e5) had lost it. Each block is a [`Prepared`] part, as
//! for a streamed frame, and the first carries the whole frame's wire bytes.
use super::*;

/// Packetize `frame` and enqueue its blocks as they are built. `part` makes
/// a block's [`Prepared`] from its buffers, packet count, layout, place in
/// the frame and, for the first, the frame's planned `(packets, wire_bytes)`.
/// Returns the error that dropped the frame, possibly after its first blocks
/// left; fails when the sender stopped.
#[allow(clippy::too_many_arguments)]
pub(super) fn send(
    shared: &Slot,
    packetizer: &mut VideoPacketizer,
    frame: &Encoded,
    timestamp: u32,
    processing: u64,
    layout: &[(usize, usize)],
    plan: &ConventionalPlan,
    options: butterpollo_media_policy::packet::FrameOptions,
    peer: SocketAddr,
    part: impl Fn(
        InlineBlocks<PacketSlab>,
        InlineBlocks<usize>,
        (usize, usize),
        Part,
        Option<(usize, usize)>,
    ) -> Prepared,
) -> Result<Option<anyhow::Error>> {
    let packets: usize = layout.iter().map(|(data, parity)| data + parity).sum();
    let frame_wire = packets
        * (datagram(packetizer) + super::peer_wire_overhead(super::peer_is_ipv6(peer.ip()), peer));
    let mut next = match packetizer.conventional_blocks_slab_planned_with_options(
        &frame.bytes,
        frame.idr,
        frame.after_invalidation,
        timestamp,
        processing,
        plan,
        options,
    ) {
        Ok((_, next)) => next,
        Err(error) => return Ok(Some(error)),
    };
    for (index, &block) in layout.iter().enumerate() {
        let mut parts = InlineBlocks::one(shared.take_slab());
        let count = match next(&mut parts[0]) {
            Ok(count) if count == block.0 + block.1 => count,
            built => {
                shared.recycle_slabs(parts);
                return Ok(Some(built.err().unwrap_or_else(|| {
                    anyhow::anyhow!("FEC block {index} does not match the frame's block layout")
                })));
            }
        };
        let place = Part {
            first: index == 0,
            last: index + 1 == layout.len(),
        };
        shared.enqueue(part(
            parts,
            InlineBlocks::one(count),
            block,
            place,
            place.first.then_some((packets, frame_wire)),
        ))?;
    }
    Ok(None)
}

/// [`send`] for GF(2^16) framed video: packetizes and enqueues each GF(2^16) block
/// as soon as it is built so block 0 hits the wire while later blocks still encode.
#[allow(clippy::too_many_arguments)]
pub(super) fn send_gf16(
    shared: &Slot,
    packetizer: &mut VideoPacketizer,
    frame: &Encoded,
    timestamp: u32,
    processing: u64,
    fec: butterpollo_media_policy::fec_gf16::Gf16Fec,
    options: butterpollo_media_policy::packet::FrameOptions,
    peer: SocketAddr,
    part: impl Fn(
        InlineBlocks<PacketSlab>,
        InlineBlocks<usize>,
        (usize, usize),
        Part,
        Option<(usize, usize)>,
    ) -> Prepared,
) -> Result<Option<anyhow::Error>> {
    let wire_per_packet =
        datagram(packetizer) + super::peer_wire_overhead(super::peer_is_ipv6(peer.ip()), peer);
    let (packets, gf_blocks, mut next) = match packetizer.gf16_blocks_slab_with_options(
        &frame.bytes,
        frame.idr,
        frame.after_invalidation,
        timestamp,
        processing,
        fec,
        options,
    ) {
        Ok(plan) => plan,
        Err(error) => return Ok(Some(error)),
    };
    let frame_wire = packets * wire_per_packet;
    for (index, &block) in gf_blocks.iter().enumerate() {
        let mut parts = InlineBlocks::one(shared.take_slab());
        let expected = block.0 + block.1;
        let count = match next(&mut parts[0]) {
            Ok(count) if count == expected => count,
            built => {
                shared.recycle_slabs(parts);
                return Ok(Some(built.err().unwrap_or_else(|| {
                    anyhow::anyhow!("GF(2^16) block {index} packet count mismatch")
                })));
            }
        };
        let place = Part {
            first: index == 0,
            last: index + 1 == gf_blocks.len(),
        };
        shared.enqueue(part(
            parts,
            InlineBlocks::one(count),
            block,
            place,
            place.first.then_some((packets, frame_wire)),
        ))?;
    }
    Ok(None)
}

/// The size of every datagram of a conventional frame: its FEC block and
/// any encryption envelope.
pub(super) fn datagram(packetizer: &VideoPacketizer) -> usize {
    packetizer.packet_size + 16 + if packetizer.key.is_some() { 32 } else { 0 }
}
