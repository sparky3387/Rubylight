//! GF(2^16) Leopard-RS video FEC framing for clients that ask for it: the capability names, the
//! 8-byte block header after Moonlight's 16-byte video header, and the limits both ends check
//! before they allocate anything.
//!
//! A host that offers it lists [`SERVERINFO_FIELD`] and, per stream, [`DESCRIBE_ATTRIBUTE`]; a
//! client opts in with [`ANNOUNCE_ATTRIBUTE`]`:1`. Without the opt-in every video packet keeps
//! Moonlight's GF(2^8) Cauchy framing (at most four blocks of 255 shards), byte for byte.
//!
//! With it, every packet of a frame sets [`MULTI_FEC_FLAG_GF16`] in the multi-FEC flags byte
//! ([`MULTI_FEC_FLAGS_OFFSET`]) and carries a [`BlockHeader`] at [`HEADER_OFFSET`]. A block holds
//! up to [`MAX_BLOCK_DATA_SHARDS`] data shards and a frame up to [`MAX_BLOCKS`] blocks. Parity
//! covers only the payload from [`PAYLOAD_OFFSET`]: every header is written on every packet, so a
//! client rebuilds a lost data shard's headers from its block. Leopard-RS works on 16-bit symbols,
//! so a shard's payload is an even number of bytes ([`shard_bytes_ok`]).
//!
//! The erasure code is the one Punktfunk's GF(2^16) coder drives
//! (`punktfunk-core/src/fec/gf16.rs`, Copyright (c) 2026 unom - Enrico Bühler, used under MIT;
//! <https://github.com/punktfunk/punktfunk>); this framing is Rubylight's own.

/// Serverinfo element: the host can frame video with GF(2^16) FEC.
pub const SERVERINFO_FIELD: &str = "FecGf16Version";
/// The version [`SERVERINFO_FIELD`] carries.
pub const SERVERINFO_VERSION: u8 = 1;
/// DESCRIBE attribute: this stream can be framed with GF(2^16) FEC (`a=x-rl-video.fecGf16:1`).
pub const DESCRIBE_ATTRIBUTE: &str = "x-rl-video.fecGf16";
/// ANNOUNCE attribute: the client wants GF(2^16) framing (`1`); absent or `0` keeps Moonlight's.
pub const ANNOUNCE_ATTRIBUTE: &str = "x-rl-video[0].fecGf16";

/// Bytes of the RTP header with its extension, which every video packet starts with.
pub const RTP_HEADER_BYTES: usize = 16;
/// Bytes of Moonlight's video header (`NV_VIDEO_PACKET`) after the RTP header.
pub const NV_HEADER_BYTES: usize = 16;
/// Offset of the multi-FEC flags byte in a plaintext video packet.
pub const MULTI_FEC_FLAGS_OFFSET: usize = RTP_HEADER_BYTES + 10;
/// The multi-FEC flags bit that marks a GF(2^16) packet. Moonlight sets 0x10 and PyroWave record
/// framing 0x80; stock clients never see this bit, as only an opted-in stream sets it.
pub const MULTI_FEC_FLAG_GF16: u8 = 0x20;
/// Offset of the [`BlockHeader`] in a plaintext video packet.
pub const HEADER_OFFSET: usize = RTP_HEADER_BYTES + NV_HEADER_BYTES;
/// Encoded size of a [`BlockHeader`].
pub const HEADER_BYTES: usize = 8;
/// Offset of the shard payload, the bytes parity covers.
pub const PAYLOAD_OFFSET: usize = HEADER_OFFSET + HEADER_BYTES;

/// The most data shards one block carries. Leopard-RS takes up to 32768 original and 32768
/// recovery shards; this bound keeps a receiver's per-block memory and decode time small.
pub const MAX_BLOCK_DATA_SHARDS: usize = 8192;
/// The most parity shards one block carries: a parity percentage of at most 100.
pub const MAX_BLOCK_PARITY_SHARDS: usize = MAX_BLOCK_DATA_SHARDS;
/// The most blocks one frame takes. Moonlight's 2-bit block fields allow four.
pub const MAX_BLOCKS: usize = 16;
/// The most data shards one frame takes.
pub const MAX_FRAME_SHARDS: usize = MAX_BLOCKS * MAX_BLOCK_DATA_SHARDS;

/// Bytes of frame data one shard carries for a stream whose `x-nv-video[0].packetSize` is
/// `packet_size`: the packet less Moonlight's headers (as GF(2^8) framing has it) and the
/// [`BlockHeader`]. `None` below the room the headers take.
pub const fn slice_bytes(packet_size: usize) -> Option<usize> {
    // GF(2^8) framing carries `packet_size + RTP_HEADER_BYTES - 32` bytes per shard.
    match (packet_size + RTP_HEADER_BYTES).checked_sub(PAYLOAD_OFFSET) {
        Some(0) | None => None,
        Some(slice) => Some(slice),
    }
}

/// Whether a shard payload of `bytes` can be coded: Leopard-RS needs a non-zero, even length.
pub const fn shard_bytes_ok(bytes: usize) -> bool {
    bytes != 0 && bytes.is_multiple_of(2)
}

/// Whether a stream uses GF(2^16) framing: the host offered it and the client's ANNOUNCE asked
/// for it. Anything else keeps Moonlight's GF(2^8) framing.
pub fn negotiated(offered: bool, announced: Option<&str>) -> bool {
    offered && matches!(announced.map(str::trim), Some("1"))
}

/// Where one packet sits in its frame's GF(2^16) blocks, little-endian on the wire.
///
/// | Offset | Size | Field |
/// | --- | --- | --- |
/// | 0 | 2 | `shard_index`: data shards first, then parity |
/// | 2 | 2 | `data_shards` of this block |
/// | 4 | 2 | `parity_shards` of this block |
/// | 6 | 1 | `block_index` |
/// | 7 | 1 | `block_count` of the frame |
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlockHeader {
    pub shard_index: u16,
    pub data_shards: u16,
    pub parity_shards: u16,
    pub block_index: u8,
    pub block_count: u8,
}

impl BlockHeader {
    pub fn encode(&self) -> [u8; HEADER_BYTES] {
        let mut out = [0; HEADER_BYTES];
        out[0..2].copy_from_slice(&self.shard_index.to_le_bytes());
        out[2..4].copy_from_slice(&self.data_shards.to_le_bytes());
        out[4..6].copy_from_slice(&self.parity_shards.to_le_bytes());
        out[6] = self.block_index;
        out[7] = self.block_count;
        out
    }

    /// Parses a header and checks it against the limits; `None` refuses the packet.
    pub fn decode(data: &[u8]) -> Option<Self> {
        let bytes = data.get(..HEADER_BYTES)?;
        let header = Self {
            shard_index: u16::from_le_bytes([bytes[0], bytes[1]]),
            data_shards: u16::from_le_bytes([bytes[2], bytes[3]]),
            parity_shards: u16::from_le_bytes([bytes[4], bytes[5]]),
            block_index: bytes[6],
            block_count: bytes[7],
        };
        header.valid().then_some(header)
    }

    /// Data and parity shards of the block.
    pub fn total_shards(&self) -> usize {
        usize::from(self.data_shards) + usize::from(self.parity_shards)
    }

    /// The packet carries parity rather than frame data.
    pub fn is_parity(&self) -> bool {
        self.shard_index >= self.data_shards
    }

    fn valid(&self) -> bool {
        let data = usize::from(self.data_shards);
        let parity = usize::from(self.parity_shards);
        (1..=MAX_BLOCK_DATA_SHARDS).contains(&data)
            && parity <= data
            && parity <= MAX_BLOCK_PARITY_SHARDS
            && usize::from(self.shard_index) < data + parity
            && (1..=MAX_BLOCKS).contains(&usize::from(self.block_count))
            && self.block_index < self.block_count
    }
}

/// The [`BlockHeader`] of a plaintext video packet that is GF(2^16) framed, and its payload;
/// `None` for a packet without [`MULTI_FEC_FLAG_GF16`], a malformed header or an odd payload.
pub fn parse_packet(packet: &[u8]) -> Option<(BlockHeader, &[u8])> {
    if packet.get(MULTI_FEC_FLAGS_OFFSET)? & MULTI_FEC_FLAG_GF16 == 0 {
        return None;
    }
    let header = BlockHeader::decode(packet.get(HEADER_OFFSET..)?)?;
    let payload = packet.get(PAYLOAD_OFFSET..)?;
    shard_bytes_ok(payload.len()).then_some((header, payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> BlockHeader {
        BlockHeader {
            shard_index: 700,
            data_shards: 600,
            parity_shards: 120,
            block_index: 4,
            block_count: 6,
        }
    }

    #[test]
    fn the_header_round_trips_little_endian() {
        let h = header();
        let bytes = h.encode();
        assert_eq!(bytes, [0xBC, 0x02, 0x58, 0x02, 0x78, 0x00, 4, 6]);
        assert_eq!(BlockHeader::decode(&bytes), Some(h));
        assert!(h.is_parity());
        assert_eq!(h.total_shards(), 720);
        assert!(
            !BlockHeader {
                shard_index: 599,
                ..h
            }
            .is_parity()
        );
    }

    #[test]
    fn a_header_past_the_limits_is_refused() {
        let h = header();
        for bad in [
            BlockHeader {
                data_shards: 0,
                ..h
            },
            BlockHeader {
                data_shards: MAX_BLOCK_DATA_SHARDS as u16 + 1,
                ..h
            },
            BlockHeader {
                parity_shards: MAX_BLOCK_PARITY_SHARDS as u16 + 1,
                ..h
            },
            BlockHeader {
                data_shards: 10,
                parity_shards: 11,
                shard_index: 0,
                ..h
            },
            BlockHeader {
                shard_index: 720,
                ..h
            },
            BlockHeader {
                block_count: 0,
                block_index: 0,
                ..h
            },
            BlockHeader {
                block_count: MAX_BLOCKS as u8 + 1,
                ..h
            },
            BlockHeader {
                block_index: 6,
                ..h
            },
        ] {
            assert_eq!(BlockHeader::decode(&bad.encode()), None, "{bad:?}");
        }
        assert_eq!(BlockHeader::decode(&h.encode()[..7]), None);
    }

    #[test]
    fn more_than_255_shards_and_four_blocks_fit() {
        const { assert!(MAX_BLOCK_DATA_SHARDS > 255) };
        const { assert!(MAX_BLOCKS > 4) };
        assert_eq!(MAX_FRAME_SHARDS, 131_072);
        assert_eq!(PAYLOAD_OFFSET, 40);
        assert_eq!(MULTI_FEC_FLAGS_OFFSET, 26);
    }

    #[test]
    fn slices_lose_the_block_header_and_stay_even_for_even_packets() {
        // GF(2^8) framing carries 1376 bytes at Moonlight's 1392.
        assert_eq!(slice_bytes(1392), Some(1368));
        assert_eq!(slice_bytes(8192), Some(8168));
        assert_eq!(slice_bytes(24), None);
        assert_eq!(slice_bytes(0), None);
        for size in (256..=8192).step_by(16) {
            assert!(shard_bytes_ok(slice_bytes(size).unwrap()), "{size}");
        }
        assert!(!shard_bytes_ok(1367));
        assert!(!shard_bytes_ok(0));
    }

    #[test]
    fn only_an_offered_and_announced_stream_negotiates() {
        assert!(negotiated(true, Some("1")));
        assert!(negotiated(true, Some(" 1 ")));
        for (offered, announced) in [
            (false, Some("1")),
            (true, None),
            (true, Some("0")),
            (true, Some("2")),
            (true, Some("")),
        ] {
            assert!(!negotiated(offered, announced), "{offered} {announced:?}");
        }
    }

    #[test]
    fn packets_parse_only_with_the_flag_and_an_even_payload() {
        let mut packet = [0u8; PAYLOAD_OFFSET + 6];
        packet[HEADER_OFFSET..PAYLOAD_OFFSET].copy_from_slice(&header().encode());
        assert_eq!(parse_packet(&packet), None, "no GF(2^16) flag");
        packet[MULTI_FEC_FLAGS_OFFSET] = 0x10 | MULTI_FEC_FLAG_GF16;
        let (h, payload) = parse_packet(&packet).unwrap();
        assert_eq!((h, payload.len()), (header(), 6));
        assert_eq!(parse_packet(&packet[..PAYLOAD_OFFSET + 5]), None, "odd");
        assert_eq!(parse_packet(&packet[..PAYLOAD_OFFSET]), None, "empty");
        assert_eq!(parse_packet(&packet[..20]), None);
    }
}
