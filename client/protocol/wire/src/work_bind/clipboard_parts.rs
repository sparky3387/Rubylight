//! Canonical fragmentation and reassembly for one sealed clipboard record
//! (`RWCF` version 1 over `RWCB` version 1). Fragments carry only the encrypted
//! item and its existing metadata; authentication stays at the
//! record layer. Reassembly accepts one complete record at a time in exact
//! order and discards partial state on every error.

use super::{Error, Result, framing::Peer};
use crate::work_clipboard::MAX_RECORD_BYTES;

const MAGIC: &[u8; 4] = b"RWCF";
const RECORD_MAGIC: &[u8; 4] = b"RWCB";
const VERSION: u8 = 1;
const RWCB_HEADER: usize = 44;
const TAG: usize = 16;
const MIN_RECORD_BYTES: usize = RWCB_HEADER + TAG + 1;

pub(super) const PAYLOAD: usize = 16 * 1024;
pub(super) const HEADER: usize = 48;

fn direction(sender: Peer) -> u8 {
    match sender {
        Peer::Host => 1,
        Peer::Nightjar => 2,
    }
}

// Bytes 4..40 are identical in the sealed item and every fragment. Keep a
// single source of truth instead of reconstructing those fields per piece.
const IDENTITY: std::ops::Range<usize> = 4..40;

fn length(bytes: &[u8]) -> Result<usize> {
    let n = u32::from_le_bytes(bytes.try_into().map_err(|_| Error::Invalid)?);
    usize::try_from(n).map_err(|_| Error::Invalid)
}

fn check_header(header: &[u8], magic: &[u8; 4], sender: Peer, generation: u64) -> Result<()> {
    if header.len() < RWCB_HEADER
        || &header[..4] != magic
        || header[4..8] != [VERSION, direction(sender), 0, 0]
        || generation == 0
        || header[8..16] != generation.to_le_bytes()
        || header[16..32] == [0; 16]
        || header[32..40] == [0; 8]
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn check_record(first: &[u8], sender: Peer, generation: u64, total: usize) -> Result<()> {
    check_header(first, RECORD_MAGIC, sender, generation)?;
    if !(MIN_RECORD_BYTES..=MAX_RECORD_BYTES).contains(&total)
        || length(&first[40..44])? != total - RWCB_HEADER - TAG
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn parse_fragment(bytes: &[u8], sender: Peer, generation: u64) -> Result<(usize, usize)> {
    let header = bytes.get(..HEADER).ok_or(Error::Invalid)?;
    check_header(header, MAGIC, sender, generation)?;
    let total = length(&header[40..44])?;
    let offset = length(&header[44..48])?;
    if !(MIN_RECORD_BYTES..=MAX_RECORD_BYTES).contains(&total)
        || !offset.is_multiple_of(PAYLOAD)
        || offset >= total
        || bytes.len() != HEADER + PAYLOAD.min(total - offset)
    {
        return Err(Error::Invalid);
    }
    if offset == 0 {
        let first = &bytes[HEADER..];
        check_record(first, sender, generation, total)?;
        if header[IDENTITY] != first[IDENTITY] {
            return Err(Error::Invalid);
        }
    }
    Ok((total, offset))
}

pub(super) fn validate(bytes: &[u8], sender: Peer, generation: u64) -> Result<()> {
    parse_fragment(bytes, sender, generation).map(|_| ())
}

pub(super) struct Outgoing {
    record: Vec<u8>,
    offset: usize,
}

impl Outgoing {
    pub(super) fn new(record: Vec<u8>, sender: Peer, generation: u64) -> Result<Self> {
        check_record(&record, sender, generation, record.len())?;
        Ok(Self { record, offset: 0 })
    }

    pub(super) fn next_part(&mut self) -> Result<Vec<u8>> {
        if self.finished() {
            return Err(Error::Invalid);
        }
        let total = self.record.len();
        let end = total.min(self.offset + PAYLOAD);
        let mut part = Vec::new();
        part.try_reserve_exact(HEADER + end - self.offset)
            .map_err(|_| Error::Unavailable)?;
        part.extend_from_slice(MAGIC);
        part.extend_from_slice(&self.record[IDENTITY]);
        part.extend_from_slice(&(total as u32).to_le_bytes());
        part.extend_from_slice(&(self.offset as u32).to_le_bytes());
        part.extend_from_slice(&self.record[self.offset..end]);
        self.offset = end;
        Ok(part)
    }

    pub(super) fn finished(&self) -> bool {
        self.offset == self.record.len()
    }
}

#[derive(Default)]
pub(super) struct Incoming {
    record: Vec<u8>,
    total: usize,
}

impl Incoming {
    pub(super) fn push(
        &mut self,
        bytes: &[u8],
        sender: Peer,
        generation: u64,
    ) -> Result<Option<Vec<u8>>> {
        // Drop partial data on every early return. Put it back only when
        // another fragment of the same authenticated channel is required.
        let mut item = std::mem::take(self);
        let (total, offset) = parse_fragment(bytes, sender, generation)?;
        if offset != item.record.len() {
            return Err(Error::Invalid);
        }
        let chunk = &bytes[HEADER..];
        if offset == 0 {
            let initial = total.min(PAYLOAD.saturating_mul(2)).max(chunk.len());
            item.record
                .try_reserve_exact(initial)
                .map_err(|_| Error::Unavailable)?;
            item.total = total;
        } else if item.total != total || item.record[IDENTITY] != bytes[IDENTITY] {
            return Err(Error::Invalid);
        }
        let needed = item
            .record
            .len()
            .checked_add(chunk.len())
            .ok_or(Error::Invalid)?;
        if needed > item.record.capacity() {
            let target = item
                .record
                .capacity()
                .saturating_mul(2)
                .max(needed)
                .min(total);
            item.record
                .try_reserve_exact(target - item.record.len())
                .map_err(|_| Error::Unavailable)?;
        }
        item.record.extend_from_slice(chunk);
        if item.record.len() == total {
            return Ok(Some(item.record));
        }
        *self = item;
        Ok(None)
    }

    pub(super) fn pending(&self) -> bool {
        self.total != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GENERATION: u64 = 9;
    const STREAM: [u8; 16] = [0x11; 16];

    fn record(
        sender: Peer,
        generation: u64,
        stream: [u8; 16],
        sequence: u64,
        body: usize,
    ) -> Vec<u8> {
        let mut record = Vec::with_capacity(RWCB_HEADER + body + TAG);
        record.extend_from_slice(RECORD_MAGIC);
        record.extend_from_slice(&[VERSION, direction(sender), 0, 0]);
        record.extend_from_slice(&generation.to_le_bytes());
        record.extend_from_slice(&stream);
        record.extend_from_slice(&sequence.to_le_bytes());
        record.extend_from_slice(&(body as u32).to_le_bytes());
        let body_start = record.len();
        record.resize(RWCB_HEADER + body, 0);
        for (index, byte) in record[body_start..].iter_mut().enumerate() {
            *byte = ((index >> 8) as u8)
                .wrapping_mul(29)
                .wrapping_add(index as u8);
        }
        record.extend_from_slice(&[0xA5; TAG]);
        record
    }

    fn fragment_header(
        sender: Peer,
        generation: u64,
        stream: [u8; 16],
        sequence: u64,
        total: u32,
        offset: u32,
    ) -> Vec<u8> {
        let mut header = Vec::with_capacity(HEADER);
        header.extend_from_slice(MAGIC);
        header.extend_from_slice(&[VERSION, direction(sender), 0, 0]);
        header.extend_from_slice(&generation.to_le_bytes());
        header.extend_from_slice(&stream);
        header.extend_from_slice(&sequence.to_le_bytes());
        header.extend_from_slice(&total.to_le_bytes());
        header.extend_from_slice(&offset.to_le_bytes());
        header
    }

    fn package(
        sender: Peer,
        generation: u64,
        stream: [u8; 16],
        sequence: u64,
        total: u32,
        offset: u32,
        payload: &[u8],
    ) -> Vec<u8> {
        let mut bytes = fragment_header(sender, generation, stream, sequence, total, offset);
        bytes.extend_from_slice(payload);
        bytes
    }

    fn outgoing_parts(record: &[u8], sender: Peer, generation: u64) -> Vec<Vec<u8>> {
        let mut outgoing = Outgoing::new(record.to_vec(), sender, generation).unwrap();
        assert!(!outgoing.finished());
        let mut parts = Vec::new();
        while !outgoing.finished() {
            parts.push(outgoing.next_part().unwrap());
        }
        assert_eq!(outgoing.next_part(), Err(Error::Invalid));
        parts
    }

    fn complete(incoming: &mut Incoming, record: &[u8], sender: Peer, generation: u64) -> Vec<u8> {
        let parts = outgoing_parts(record, sender, generation);
        let mut decoded = None;
        for (index, part) in parts.iter().enumerate() {
            let result = incoming.push(part, sender, generation).unwrap();
            if index + 1 == parts.len() {
                decoded = result;
            } else {
                assert!(result.is_none());
                assert!(incoming.pending());
            }
        }
        assert!(!incoming.pending());
        decoded.expect("final fragment completes record")
    }

    #[test]
    fn outgoing_round_trips_single_and_multiple_fragments_with_canonical_offsets() {
        let cases = [
            (Peer::Host, 1, MIN_RECORD_BYTES),
            (Peer::Nightjar, 2, 100),
            (Peer::Host, 3, PAYLOAD),
            (Peer::Nightjar, 4, PAYLOAD + 1),
            (Peer::Host, 5, 2 * PAYLOAD + 7),
        ];
        for (sender, sequence, total) in cases {
            let body = total - RWCB_HEADER - TAG;
            let record = record(sender, GENERATION, STREAM, sequence, body);
            assert_eq!(record.len(), total);
            let parts = outgoing_parts(&record, sender, GENERATION);
            let expected_payloads: Vec<usize> = (0..total)
                .step_by(PAYLOAD)
                .map(|offset| PAYLOAD.min(total - offset))
                .collect();
            assert_eq!(parts.len(), expected_payloads.len());
            if total <= PAYLOAD {
                assert_eq!(parts.len(), 1, "even a small record is one fragment");
            }

            let mut incoming = Incoming::default();
            assert!(!incoming.pending());
            let mut offset = 0;
            for (index, part) in parts.iter().enumerate() {
                assert_eq!(part.len(), HEADER + expected_payloads[index]);
                assert_eq!(validate(part, sender, GENERATION), Ok(()));
                let other = match sender {
                    Peer::Host => Peer::Nightjar,
                    Peer::Nightjar => Peer::Host,
                };
                assert_eq!(validate(part, other, GENERATION), Err(Error::Invalid));
                assert_eq!(validate(part, sender, GENERATION + 1), Err(Error::Invalid));

                assert_eq!(&part[..4], MAGIC);
                assert_eq!(part[4], VERSION);
                assert_eq!(part[5], direction(sender));
                assert_eq!(&part[6..8], &[0u8, 0]);
                assert_eq!(&part[8..16], &GENERATION.to_le_bytes());
                assert_eq!(&part[16..32], &record[16..32]);
                assert_eq!(&part[32..40], &record[32..40]);
                assert_eq!(&part[40..44], &(total as u32).to_le_bytes());
                assert_eq!(&part[44..48], &(offset as u32).to_le_bytes());
                assert_eq!(
                    &part[HEADER..],
                    &record[offset..offset + expected_payloads[index]]
                );

                let pushed = incoming.push(part, sender, GENERATION).unwrap();
                if index + 1 == parts.len() {
                    assert_eq!(pushed.as_deref(), Some(record.as_slice()));
                    assert!(!incoming.pending());
                } else {
                    assert!(pushed.is_none());
                    assert!(incoming.pending());
                }
                offset += expected_payloads[index];
            }
        }
    }

    #[test]
    fn total_bounds_and_embedded_header_are_checked_before_allocation() {
        let header_only = |body: usize| {
            let mut payload = Vec::with_capacity(PAYLOAD);
            payload.extend_from_slice(RECORD_MAGIC);
            payload.extend_from_slice(&[VERSION, 1, 0, 0]);
            payload.extend_from_slice(&GENERATION.to_le_bytes());
            payload.extend_from_slice(&STREAM);
            payload.extend_from_slice(&7u64.to_le_bytes());
            payload.extend_from_slice(&(body as u32).to_le_bytes());
            payload.resize(PAYLOAD, 0x33);
            payload
        };

        assert_eq!(
            validate(
                &package(
                    Peer::Host,
                    GENERATION,
                    STREAM,
                    7,
                    MAX_RECORD_BYTES as u32,
                    0,
                    &header_only(MAX_RECORD_BYTES - RWCB_HEADER - TAG),
                ),
                Peer::Host,
                GENERATION,
            ),
            Ok(())
        );

        for total in [0u32, 60, (MAX_RECORD_BYTES + 1) as u32, u32::MAX] {
            let fragment = package(
                Peer::Host,
                GENERATION,
                STREAM,
                7,
                total,
                0,
                &header_only(MAX_RECORD_BYTES - RWCB_HEADER - TAG),
            );
            assert_eq!(
                validate(&fragment, Peer::Host, GENERATION),
                Err(Error::Invalid),
                "total {total}"
            );
            let mut incoming = Incoming::default();
            assert_eq!(
                incoming.push(&fragment, Peer::Host, GENERATION),
                Err(Error::Invalid)
            );
            assert!(!incoming.pending());
        }

        let total = 2 * PAYLOAD + 7;
        let valid = record(Peer::Host, GENERATION, STREAM, 7, total - 60);
        let mut first_parts = outgoing_parts(&valid, Peer::Host, GENERATION);
        let first = first_parts.remove(0);
        let mut bad_body = first.clone();
        bad_body[HEADER + 40..HEADER + 44]
            .copy_from_slice(&((total - 60) as u32 + 1).to_le_bytes());
        assert_eq!(
            validate(&bad_body, Peer::Host, GENERATION),
            Err(Error::Invalid)
        );
        let mut incoming = Incoming::default();
        assert_eq!(
            incoming.push(&bad_body, Peer::Host, GENERATION),
            Err(Error::Invalid)
        );
        assert!(!incoming.pending());
    }

    #[test]
    fn outgoing_rejects_invalid_sealed_rwcb_headers_before_fragmenting() {
        let base = record(Peer::Host, GENERATION, STREAM, 3, 40);
        assert!(Outgoing::new(base.clone(), Peer::Host, GENERATION).is_ok());
        assert!(Outgoing::new(base.clone(), Peer::Nightjar, GENERATION).is_err());
        assert!(Outgoing::new(base.clone(), Peer::Host, GENERATION + 1).is_err());

        for record in [Vec::new(), base[..MIN_RECORD_BYTES - 1].to_vec()] {
            assert_eq!(
                Outgoing::new(record, Peer::Host, GENERATION).err(),
                Some(Error::Invalid)
            );
        }
        assert_eq!(
            Outgoing::new(vec![0u8; MAX_RECORD_BYTES + 1], Peer::Host, GENERATION).err(),
            Some(Error::Invalid)
        );

        let mut bad = base.clone();
        bad[0] ^= 1;
        for index in [4, 5, 6, 7] {
            let mut changed = base.clone();
            changed[index] ^= 1;
            bad.extend_from_slice(&changed);
        }
        let mut changed = base.clone();
        changed[8..16].copy_from_slice(&(GENERATION + 1).to_le_bytes());
        bad.extend_from_slice(&changed);
        let mut changed = base.clone();
        changed[16..32].fill(0);
        bad.extend_from_slice(&changed);
        let mut changed = base.clone();
        changed[32..40].fill(0);
        bad.extend_from_slice(&changed);
        let mut changed = base.clone();
        changed[40..44].copy_from_slice(&41u32.to_le_bytes());
        bad.extend_from_slice(&changed);
        for chunk in bad.chunks(base.len()) {
            assert_eq!(
                Outgoing::new(chunk.to_vec(), Peer::Host, GENERATION).err(),
                Some(Error::Invalid)
            );
        }

        let zero_generation = record(Peer::Host, 0, STREAM, 3, 40);
        assert_eq!(
            Outgoing::new(zero_generation, Peer::Host, 0).err(),
            Some(Error::Invalid)
        );
    }

    #[test]
    fn malformed_fragments_and_embedded_headers_are_rejected() {
        let total = 2 * PAYLOAD + 7;
        let valid = record(Peer::Host, GENERATION, STREAM, 7, total - 60);
        let parts = outgoing_parts(&valid, Peer::Host, GENERATION);
        let first = &parts[0];
        let second = &parts[1];

        assert_eq!(
            validate(&first[..HEADER - 1], Peer::Host, GENERATION),
            Err(Error::Invalid)
        );
        assert_eq!(validate(&[], Peer::Host, GENERATION), Err(Error::Invalid));

        for index in 0..HEADER {
            if matches!(index, 6 | 7 | 40..=47) {
                continue;
            }
            let mut bad = first.clone();
            bad[index] ^= 0x80;
            assert_eq!(
                validate(&bad, Peer::Host, GENERATION),
                Err(Error::Invalid),
                "header byte {index}"
            );
        }
        for index in [6, 7] {
            let mut bad = first.clone();
            bad[index] = 1;
            assert_eq!(validate(&bad, Peer::Host, GENERATION), Err(Error::Invalid));
        }

        let mut bad_length = first.clone();
        bad_length.truncate(first.len() - 1);
        assert_eq!(
            validate(&bad_length, Peer::Host, GENERATION),
            Err(Error::Invalid)
        );
        let mut bad_length = first.clone();
        bad_length.push(0);
        assert_eq!(
            validate(&bad_length, Peer::Host, GENERATION),
            Err(Error::Invalid)
        );
        assert_eq!(
            validate(&second[..second.len() - 1], Peer::Host, GENERATION),
            Err(Error::Invalid)
        );

        let misaligned = package(
            Peer::Host,
            GENERATION,
            STREAM,
            7,
            PAYLOAD as u32 + 1,
            1,
            &vec![0; PAYLOAD - 1],
        );
        assert_eq!(
            validate(&misaligned, Peer::Host, GENERATION),
            Err(Error::Invalid)
        );
        let at_end = package(
            Peer::Host,
            GENERATION,
            STREAM,
            7,
            PAYLOAD as u32,
            PAYLOAD as u32,
            &[],
        );
        assert_eq!(
            validate(&at_end, Peer::Host, GENERATION),
            Err(Error::Invalid)
        );

        for embedded_offset in [0usize, 1, 2, 3, 4, 5, 6, 7, 8, 16, 32, 40, 41, 42, 43] {
            let mut bad = first.clone();
            let index = HEADER + embedded_offset;
            bad[index] ^= 0x80;
            assert_eq!(
                validate(&bad, Peer::Host, GENERATION),
                Err(Error::Invalid),
                "embedded byte {embedded_offset}"
            );
        }

        // A changed identity in a later fragment is still internally valid as
        // a standalone fragment; only reassembly can detect the mismatch.
        let mut changed = second.clone();
        changed[16..32].copy_from_slice(&[0x22; 16]);
        assert_eq!(validate(&changed, Peer::Host, GENERATION), Ok(()));
    }

    #[test]
    fn incoming_rejects_gaps_duplicates_and_changed_metadata_then_reuses() {
        let total = 2 * PAYLOAD + 7;
        let record = record(Peer::Host, GENERATION, STREAM, 7, total - 60);
        let parts = outgoing_parts(&record, Peer::Host, GENERATION);
        assert_eq!(parts.len(), 3);

        // A later fragment cannot start reassembly.
        let mut incoming = Incoming::default();
        assert_eq!(
            incoming.push(&parts[1], Peer::Host, GENERATION),
            Err(Error::Invalid)
        );
        assert!(!incoming.pending());

        // Skipping a fragment discards the partial record.
        assert_eq!(incoming.push(&parts[0], Peer::Host, GENERATION), Ok(None));
        assert!(incoming.pending());
        assert_eq!(
            incoming.push(&parts[2], Peer::Host, GENERATION),
            Err(Error::Invalid)
        );
        assert!(!incoming.pending());
        assert_eq!(
            incoming.push(&parts[1], Peer::Host, GENERATION),
            Err(Error::Invalid)
        );
        assert!(!incoming.pending());

        // Duplicating the first fragment discards the partial record.
        assert_eq!(incoming.push(&parts[0], Peer::Host, GENERATION), Ok(None));
        assert_eq!(
            incoming.push(&parts[0], Peer::Host, GENERATION),
            Err(Error::Invalid)
        );
        assert!(!incoming.pending());

        // Every identity, metadata or role change is refused and resets.
        let mut mutations: Vec<(Vec<u8>, Peer, u64)> = Vec::new();
        let mut changed = parts[1].clone();
        changed[16..32].copy_from_slice(&[0x22; 16]);
        mutations.push((changed, Peer::Host, GENERATION));
        let mut changed = parts[1].clone();
        changed[32..40].copy_from_slice(&8u64.to_le_bytes());
        mutations.push((changed, Peer::Host, GENERATION));
        let mut changed = parts[1].clone();
        changed[40..44].copy_from_slice(&((total + 1) as u32).to_le_bytes());
        mutations.push((changed, Peer::Host, GENERATION));
        let mut changed = parts[1].clone();
        changed[8..16].copy_from_slice(&(GENERATION + 1).to_le_bytes());
        mutations.push((changed, Peer::Host, GENERATION + 1));
        let mut changed = parts[1].clone();
        changed[5] = direction(Peer::Nightjar);
        mutations.push((changed, Peer::Nightjar, GENERATION));
        let mut changed = parts[1].clone();
        changed[5] = direction(Peer::Nightjar);
        mutations.push((changed, Peer::Host, GENERATION));
        let mut changed = parts[1].clone();
        changed[4] = 2;
        mutations.push((changed, Peer::Host, GENERATION));
        let mut changed = parts[1].clone();
        changed[6] = 1;
        mutations.push((changed, Peer::Host, GENERATION));

        for (bad, sender, generation) in mutations {
            assert_eq!(incoming.push(&parts[0], Peer::Host, GENERATION), Ok(None));
            assert_eq!(incoming.push(&bad, sender, generation), Err(Error::Invalid));
            assert!(!incoming.pending());
            let next = self::record(Peer::Host, GENERATION, STREAM, 8, 10);
            assert_eq!(complete(&mut incoming, &next, Peer::Host, GENERATION), next);
            assert!(!incoming.pending());
        }

        // Parse errors also discard partial state.
        assert_eq!(incoming.push(&parts[0], Peer::Host, GENERATION), Ok(None));
        assert_eq!(
            incoming.push(&parts[1][..HEADER - 1], Peer::Host, GENERATION),
            Err(Error::Invalid)
        );
        assert!(!incoming.pending());
        assert_eq!(
            complete(&mut incoming, &record, Peer::Host, GENERATION),
            record
        );

        // A completed decoder is reusable for another sender and generation.
        let next = self::record(Peer::Nightjar, 12, [0x33; 16], 2, 30);
        let next_parts = outgoing_parts(&next, Peer::Nightjar, 12);
        assert_eq!(next_parts.len(), 1);
        assert_eq!(
            incoming.push(&next_parts[0], Peer::Nightjar, 12),
            Ok(Some(next))
        );
        assert!(!incoming.pending());
    }

    #[test]
    fn first_fragment_of_max_record_does_not_preallocate_entire_32_mib() {
        let mut incoming = Incoming::default();
        // Build a valid fragment 0 claiming MAX_RECORD_BYTES (~32 MiB) total.
        let mut frag0 = Vec::with_capacity(HEADER + PAYLOAD);
        frag0.extend_from_slice(MAGIC);
        frag0.extend_from_slice(&[VERSION, direction(Peer::Host), 0, 0]);
        frag0.extend_from_slice(&GENERATION.to_le_bytes());
        frag0.extend_from_slice(&STREAM);
        frag0.extend_from_slice(&1u64.to_le_bytes());
        frag0.extend_from_slice(&(MAX_RECORD_BYTES as u32).to_le_bytes());
        frag0.extend_from_slice(&0u32.to_le_bytes());
        // Embedded RWCB header at start of payload.
        let body_len = (MAX_RECORD_BYTES - RWCB_HEADER - TAG) as u32;
        frag0.extend_from_slice(RECORD_MAGIC);
        frag0.extend_from_slice(&[VERSION, direction(Peer::Host), 0, 0]);
        frag0.extend_from_slice(&GENERATION.to_le_bytes());
        frag0.extend_from_slice(&STREAM);
        frag0.extend_from_slice(&1u64.to_le_bytes());
        frag0.extend_from_slice(&body_len.to_le_bytes());
        frag0.resize(HEADER + PAYLOAD, 0x55);

        assert_eq!(incoming.push(&frag0, Peer::Host, GENERATION), Ok(None));
        assert!(incoming.pending());
        assert!(
            incoming.record.capacity() <= PAYLOAD * 4,
            "fragment 0 preallocated too much: {} bytes",
            incoming.record.capacity()
        );
    }
}
