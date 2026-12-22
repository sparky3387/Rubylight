//! Bounded private fragmentation codec for raw encoded Workstation pictures.
//!
//! Used only after a correlated control reply over a dedicated, already
//! authenticated local pipe. Every fragment carries a fixed-width little-endian
//! header binding it to the current opaque binding UUID, monotonic control
//! request sequence, total picture length, byte offset and CRC-32 checksum.

use crate::workstation::provider::ProviderError;

pub(super) const MAX_FRAME: usize = 16 * 1024 * 1024;

const MAGIC: [u8; 4] = *b"RLPF";
const VERSION: u32 = 1;
const HEADER_LEN: usize = 44;
const CRC_OFFSET: usize = 40;
const MAX_MESSAGE: usize = 65_536;
const MAX_PAYLOAD: usize = MAX_MESSAGE - HEADER_LEN;

const _: () = assert!(CRC_OFFSET + 4 == HEADER_LEN);
const _: () = assert!(HEADER_LEN + MAX_PAYLOAD == MAX_MESSAGE);
const _: () = assert!(MAX_FRAME <= u32::MAX as usize);

fn validate_meta(key: [u8; 16], sequence: u64, length: usize) -> Result<u32, ProviderError> {
    if key == [0u8; 16] || sequence == 0 || length == 0 || length > MAX_FRAME {
        return Err(ProviderError::Unavailable);
    }
    u32::try_from(length).map_err(|_| ProviderError::Unavailable)
}

fn encode_prefix(key: [u8; 16], sequence: u64, total: u32, offset: u32) -> [u8; CRC_OFFSET] {
    let mut prefix = [0u8; CRC_OFFSET];
    prefix[0..4].copy_from_slice(&MAGIC);
    prefix[4..8].copy_from_slice(&VERSION.to_le_bytes());
    prefix[8..24].copy_from_slice(&key);
    prefix[24..32].copy_from_slice(&sequence.to_le_bytes());
    prefix[32..36].copy_from_slice(&total.to_le_bytes());
    prefix[36..40].copy_from_slice(&offset.to_le_bytes());
    prefix
}

fn crc32(prefix: &[u8], payload: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(prefix);
    hasher.update(payload);
    hasher.finalize()
}

pub(super) fn send(
    key: [u8; 16],
    sequence: u64,
    bytes: &[u8],
    mut emit: impl FnMut(&[u8]) -> Result<(), ProviderError>,
) -> Result<(), ProviderError> {
    let total = validate_meta(key, sequence, bytes.len())?;
    let buf_len = HEADER_LEN + bytes.len().min(MAX_PAYLOAD);
    let mut buf = Vec::new();
    buf.try_reserve_exact(buf_len)
        .map_err(|_| ProviderError::Unavailable)?;
    buf.resize(buf_len, 0);

    let mut offset: usize = 0;
    for chunk in bytes.chunks(MAX_PAYLOAD) {
        let offset_u32 = u32::try_from(offset).map_err(|_| ProviderError::Unavailable)?;
        let prefix = encode_prefix(key, sequence, total, offset_u32);
        let checksum = crc32(&prefix, chunk);
        let frame_len = HEADER_LEN + chunk.len();

        buf[..CRC_OFFSET].copy_from_slice(&prefix);
        buf[CRC_OFFSET..HEADER_LEN].copy_from_slice(&checksum.to_le_bytes());
        buf[HEADER_LEN..frame_len].copy_from_slice(chunk);

        emit(&buf[..frame_len])?;
        offset = offset
            .checked_add(chunk.len())
            .ok_or(ProviderError::Unavailable)?;
    }

    if offset != bytes.len() {
        return Err(ProviderError::Unavailable);
    }
    Ok(())
}

pub(super) fn receive(
    key: [u8; 16],
    sequence: u64,
    length: usize,
    mut next: impl FnMut() -> Result<Vec<u8>, ProviderError>,
) -> Result<Vec<u8>, ProviderError> {
    let total = validate_meta(key, sequence, length)?;
    let mut out = Vec::new();
    let mut offset: usize = 0;

    while offset < length {
        let expected_payload = (length - offset).min(MAX_PAYLOAD);
        let expected_len = HEADER_LEN + expected_payload;
        let message = next()?;
        if message.len() != expected_len || message.len() > MAX_MESSAGE {
            return Err(ProviderError::Unavailable);
        }

        let expected_offset = u32::try_from(offset).map_err(|_| ProviderError::Unavailable)?;
        let expected_prefix = encode_prefix(key, sequence, total, expected_offset);
        let (header, payload) = message.split_at(HEADER_LEN);
        if header[..CRC_OFFSET] != expected_prefix
            || header[CRC_OFFSET..] != crc32(&expected_prefix, payload).to_le_bytes()
        {
            return Err(ProviderError::Unavailable);
        }

        if offset == 0 {
            out.try_reserve_exact(length)
                .map_err(|_| ProviderError::Unavailable)?;
        }
        out.extend_from_slice(payload);
        offset = offset
            .checked_add(payload.len())
            .ok_or(ProviderError::Unavailable)?;
    }

    if out.len() != length {
        return Err(ProviderError::Unavailable);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const KEY_A: [u8; 16] = [
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
        0x01,
    ];
    const KEY_B: [u8; 16] = [
        0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32, 0x10, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd,
        0xef,
    ];

    fn pattern(len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| ((i.wrapping_mul(31) ^ (i >> 8)) & 0xff) as u8)
            .collect()
    }

    fn collect_fragments(key: [u8; 16], sequence: u64, bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        send(key, sequence, bytes, |chunk| {
            out.push(chunk.to_vec());
            Ok(())
        })
        .expect("send valid frame");
        out
    }

    fn receive_from(
        key: [u8; 16],
        sequence: u64,
        length: usize,
        frames: Vec<Vec<u8>>,
    ) -> Result<Vec<u8>, ProviderError> {
        let mut queue = VecDeque::from(frames);
        receive(key, sequence, length, || {
            queue.pop_front().ok_or(ProviderError::Unavailable)
        })
    }

    fn build_raw(
        magic: [u8; 4],
        version: u32,
        key: [u8; 16],
        sequence: u64,
        total: u32,
        offset: u32,
        payload: &[u8],
    ) -> Vec<u8> {
        let mut frame = Vec::with_capacity(HEADER_LEN + payload.len());
        frame.extend_from_slice(&magic);
        frame.extend_from_slice(&version.to_le_bytes());
        frame.extend_from_slice(&key);
        frame.extend_from_slice(&sequence.to_le_bytes());
        frame.extend_from_slice(&total.to_le_bytes());
        frame.extend_from_slice(&offset.to_le_bytes());
        let checksum = crc32(&frame[..CRC_OFFSET], payload);
        frame.extend_from_slice(&checksum.to_le_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    #[test]
    fn round_trip_canonical_sizes_and_header_layout() {
        for len in [1, 17, MAX_PAYLOAD, MAX_PAYLOAD + 1, MAX_PAYLOAD * 2 + 19] {
            let input = pattern(len);
            let frames = collect_fragments(KEY_A, 7, &input);
            let expected_count = len.div_ceil(MAX_PAYLOAD);
            assert_eq!(frames.len(), expected_count);

            for (idx, frame) in frames.iter().enumerate() {
                assert!(frame.len() <= MAX_MESSAGE);
                let expected_offset = idx * MAX_PAYLOAD;
                let expected_payload = (len - expected_offset).min(MAX_PAYLOAD);
                assert_eq!(frame.len(), HEADER_LEN + expected_payload);
                assert_eq!(&frame[0..4], &MAGIC);
                assert_eq!(&frame[4..8], &VERSION.to_le_bytes());
                assert_eq!(&frame[8..24], &KEY_A);
                assert_eq!(&frame[24..32], &7u64.to_le_bytes());
                assert_eq!(&frame[32..36], &(len as u32).to_le_bytes());
                assert_eq!(&frame[36..40], &(expected_offset as u32).to_le_bytes());
            }

            let mut queue = VecDeque::from(frames);
            let mut reads = 0usize;
            let got = receive(KEY_A, 7, len, || {
                reads += 1;
                queue.pop_front().ok_or(ProviderError::Unavailable)
            })
            .expect("receive valid frame");
            assert_eq!(reads, expected_count);
            assert!(queue.is_empty());
            assert_eq!(got, input);
        }
    }

    #[test]
    fn max_frame_bound_sends_canonically_and_rejects_oversize() {
        let max_bytes = vec![0x5au8; MAX_FRAME];
        let mut count = 0usize;
        let mut total_payload = 0usize;
        send(KEY_A, 1, &max_bytes, |msg| {
            assert!(msg.len() > HEADER_LEN && msg.len() <= MAX_MESSAGE);
            count += 1;
            total_payload += msg.len() - HEADER_LEN;
            Ok(())
        })
        .expect("MAX_FRAME accepted");
        assert_eq!(count, MAX_FRAME.div_ceil(MAX_PAYLOAD));
        assert_eq!(total_payload, MAX_FRAME);

        let too_big = vec![0u8; MAX_FRAME + 1];
        let mut called = false;
        assert_eq!(
            send(KEY_A, 1, &too_big, |_| {
                called = true;
                Ok(())
            }),
            Err(ProviderError::Unavailable)
        );
        assert!(!called);
    }

    #[test]
    fn rejects_invalid_inputs_without_touching_transport() {
        for (key, seq, data) in [
            ([0u8; 16], 1u64, &[1u8][..]),
            (KEY_A, 0, &[1u8][..]),
            (KEY_A, 1, &[][..]),
        ] {
            let mut called = false;
            assert_eq!(
                send(key, seq, data, |_| {
                    called = true;
                    Ok(())
                }),
                Err(ProviderError::Unavailable)
            );
            assert!(!called);
        }

        for (key, seq, len) in [
            ([0u8; 16], 1u64, 16usize),
            (KEY_A, 0, 16),
            (KEY_A, 1, 0),
            (KEY_A, 1, MAX_FRAME + 1),
        ] {
            let mut called = false;
            assert_eq!(
                receive(key, seq, len, || {
                    called = true;
                    Ok(Vec::new())
                }),
                Err(ProviderError::Unavailable)
            );
            assert!(!called);
        }
    }

    #[test]
    fn rejects_reordered_replayed_and_partial_fragments() {
        let input = pattern(MAX_PAYLOAD * 2 + 11);
        let frames = collect_fragments(KEY_A, 9, &input);
        assert_eq!(frames.len(), 3);

        let reordered = vec![frames[1].clone(), frames[0].clone(), frames[2].clone()];
        assert_eq!(
            receive_from(KEY_A, 9, input.len(), reordered),
            Err(ProviderError::Unavailable)
        );

        let replayed = vec![frames[0].clone(), frames[0].clone(), frames[2].clone()];
        assert_eq!(
            receive_from(KEY_A, 9, input.len(), replayed),
            Err(ProviderError::Unavailable)
        );

        let partial = vec![frames[0].clone(), frames[1].clone()];
        assert_eq!(
            receive_from(KEY_A, 9, input.len(), partial),
            Err(ProviderError::Unavailable)
        );
    }

    #[test]
    fn rejects_wrong_key_sequence_magic_version_and_total() {
        let input = pattern(256);
        let frames = collect_fragments(KEY_A, 5, &input);

        assert_eq!(
            receive_from(KEY_B, 5, input.len(), frames.clone()),
            Err(ProviderError::Unavailable)
        );
        assert_eq!(
            receive_from(KEY_A, 6, input.len(), frames.clone()),
            Err(ProviderError::Unavailable)
        );
        assert_eq!(
            receive_from(KEY_A, 5, input.len() + 1, frames),
            Err(ProviderError::Unavailable)
        );

        let bad_magic = build_raw(*b"NOPE", VERSION, KEY_A, 5, 256, 0, &input);
        assert_eq!(
            receive_from(KEY_A, 5, input.len(), vec![bad_magic]),
            Err(ProviderError::Unavailable)
        );

        let bad_version = build_raw(MAGIC, VERSION + 1, KEY_A, 5, 256, 0, &input);
        assert_eq!(
            receive_from(KEY_A, 5, input.len(), vec![bad_version]),
            Err(ProviderError::Unavailable)
        );

        let bad_total = build_raw(MAGIC, VERSION, KEY_A, 5, 255, 0, &input);
        assert_eq!(
            receive_from(KEY_A, 5, input.len(), vec![bad_total]),
            Err(ProviderError::Unavailable)
        );
    }

    #[test]
    fn rejects_corrupt_header_payload_and_crc() {
        let input = pattern(128);
        let base = collect_fragments(KEY_A, 3, &input);

        for flip_at in [
            0,
            4,
            8,
            24,
            32,
            36,
            CRC_OFFSET,
            HEADER_LEN,
            HEADER_LEN + 127,
        ] {
            let mut corrupted = base.clone();
            corrupted[0][flip_at] ^= 0x01;
            assert_eq!(
                receive_from(KEY_A, 3, input.len(), corrupted),
                Err(ProviderError::Unavailable)
            );
        }
    }

    #[test]
    fn rejects_noncanonical_short_truncated_and_oversize_messages() {
        for bad in [Vec::new(), vec![0u8; HEADER_LEN - 1], vec![0u8; HEADER_LEN]] {
            assert_eq!(
                receive_from(KEY_A, 2, 16, vec![bad]),
                Err(ProviderError::Unavailable)
            );
        }

        let half = vec![0xabu8; 50];
        let short_first = build_raw(MAGIC, VERSION, KEY_A, 2, 100, 0, &half);
        let short_second = build_raw(MAGIC, VERSION, KEY_A, 2, 100, 50, &half);
        assert_eq!(
            receive_from(KEY_A, 2, 100, vec![short_first, short_second]),
            Err(ProviderError::Unavailable)
        );

        let total = MAX_PAYLOAD + 100;
        let short_chunk = vec![0xcdu8; MAX_PAYLOAD - 1];
        let short_multi = build_raw(MAGIC, VERSION, KEY_A, 2, total as u32, 0, &short_chunk);
        assert_eq!(
            receive_from(KEY_A, 2, total, vec![short_multi]),
            Err(ProviderError::Unavailable)
        );

        let mut trailing = collect_fragments(KEY_A, 2, &pattern(64));
        trailing[0].push(0);
        assert_eq!(
            receive_from(KEY_A, 2, 64, trailing),
            Err(ProviderError::Unavailable)
        );

        let oversized = vec![0u8; MAX_MESSAGE + 1];
        assert_eq!(
            receive_from(KEY_A, 2, MAX_PAYLOAD, vec![oversized]),
            Err(ProviderError::Unavailable)
        );
    }

    #[test]
    fn send_stops_immediately_on_emit_error() {
        let input = pattern(MAX_PAYLOAD * 2 + 5);
        let mut calls = 0usize;
        let result = send(KEY_A, 4, &input, |_| {
            calls += 1;
            if calls == 2 {
                Err(ProviderError::Unavailable)
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err(ProviderError::Unavailable));
        assert_eq!(calls, 2);
    }
}
