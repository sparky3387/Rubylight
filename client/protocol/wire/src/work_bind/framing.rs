//! Pure bounded framing for sealed Work records. Each frame is one
//! canonical four-byte little-endian length followed by the exact existing
//! sealed record. Validate the fixed header before allocating the payload,
//! map truncated reads to closed streams, and leave flushing to the adapter.

use super::{MAX_RESPONSE_LEN, REFUSED, REQUEST_LEN, RESPONSE_LEN, clipboard_parts, tracks};
use crate::{
    work_audio as audio, work_clipboard as clipboard, work_files as files,
    work_webauthn as webauthn,
};
use std::io::ErrorKind;

const PREFIX: usize = 16;
const RWVD_HEADER: usize = 32;
pub(super) const MAX_DATAGRAM: usize = 65535;
const TAG: usize = 16;
const RWIP_HEADER: usize = 48;
const RWIP_PLAINTEXT: usize = 16;
const RWIP_RECORD: usize = RWIP_HEADER + RWIP_PLAINTEXT + TAG;
const RWAU_HEADER: usize = 40;
const RWFT_HEADER: usize = 40;
const RWFT_DATA_HEADER: usize = 9;
const RWFT_RECORD_MIN: usize = RWFT_HEADER + TAG + RWFT_DATA_HEADER;
const RWFT_RECORD_MAX: usize = RWFT_HEADER + RWFT_DATA_HEADER + files::MAX_CHUNK + TAG;
const RWCB_HEADER: usize = 44;
const RWCB_RECORD_MIN: usize = RWCB_HEADER + TAG + 1;
// Initial allocation ceiling before payload bytes arrive, and max zero-fill
// window per poll step so a huge advertised RWCB length cannot force a
// multi-megabyte allocation or zero-fill ahead of received data.
const READ_STEP: usize = 32 * 1024;
const MAX_ZERO_STEP: usize = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Peer {
    Host,
    Nightjar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrameError {
    Invalid,
    Closed,
    Io,
}

/// Retain the four length bytes and fixed header until the advertised
/// record length and (for clipboard) inner body length agree.
pub(super) struct Decoder {
    length_bytes: [u8; 4],
    length_filled: usize,
    header: [u8; RWCB_HEADER],
    header_filled: usize,
    record: Vec<u8>,
    record_filled: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Self {
            length_bytes: [0; 4],
            length_filled: 0,
            header: [0; RWCB_HEADER],
            header_filled: 0,
            record: Vec::new(),
            record_filled: 0,
        }
    }
}

fn read_some(reader: &mut impl std::io::Read, buf: &mut [u8]) -> Result<Option<usize>, FrameError> {
    loop {
        match reader.read(buf) {
            Ok(0) => return Err(FrameError::Closed),
            Ok(count) => return Ok(Some(count)),
            Err(error) => match error.kind() {
                ErrorKind::Interrupted => continue,
                ErrorKind::WouldBlock => return Ok(None),
                ErrorKind::UnexpectedEof => return Err(FrameError::Closed),
                _ => return Err(FrameError::Io),
            },
        }
    }
}

fn fill(
    reader: &mut impl std::io::Read,
    buf: &mut [u8],
    filled: &mut usize,
) -> Result<bool, FrameError> {
    while *filled < buf.len() {
        let Some(n) = read_some(reader, &mut buf[*filled..])? else {
            return Ok(false);
        };
        *filled += n;
    }
    Ok(true)
}

fn validate_prefix(
    prefix: &[u8; PREFIX],
    sender: Peer,
    generation: u64,
    length: usize,
) -> Result<usize, FrameError> {
    let recorded = u64::from_le_bytes(prefix[8..16].try_into().expect("fixed frame prefix"));
    if prefix[4] != 1 || generation == 0 || recorded != generation {
        return Err(FrameError::Invalid);
    }
    match &prefix[..4] {
        b"RWFC" => {
            let origin = if sender == Peer::Host { 1 } else { 2 };
            if length != 64 || prefix[5..8] != [origin, 0, 0] {
                return Err(FrameError::Invalid);
            }
            Ok(PREFIX)
        }
        b"RWST" => {
            let origin = if sender == Peer::Host { 1 } else { 2 };
            if length != 72
                || super::Service::from_kind(prefix[5]).is_none()
                || prefix[6..8] != [origin, 0]
            {
                return Err(FrameError::Invalid);
            }
            Ok(PREFIX)
        }
        b"RWBN" => {
            if !(1..=super::DIRECT_FILE_KIND).contains(&prefix[5]) {
                return Err(FrameError::Invalid);
            }
            let valid = match (prefix[7], sender, prefix[5]) {
                (0, Peer::Nightjar, _) => length == REQUEST_LEN,
                (1, Peer::Host, 5) => tracks::ordinary_size(length.saturating_sub(RESPONSE_LEN)),
                (1, Peer::Host, 6) => (RESPONSE_LEN + tracks::MIN_WORKSPACE_BYTES
                    ..=MAX_RESPONSE_LEN)
                    .contains(&length),
                (1 | REFUSED, Peer::Host, _) => length == RESPONSE_LEN,
                _ => false,
            };
            if !valid {
                return Err(FrameError::Invalid);
            }
            Ok(PREFIX)
        }
        b"RWVD" => {
            if sender != Peer::Host
                || prefix[5..8] != [0; 3]
                || !(RWVD_HEADER + 1..=RWVD_HEADER + MAX_DATAGRAM).contains(&length)
            {
                return Err(FrameError::Invalid);
            }
            Ok(RWVD_HEADER)
        }
        b"RWIP" => {
            if sender != Peer::Nightjar || prefix[5..8] != [0, 0, 0] || length != RWIP_RECORD {
                return Err(FrameError::Invalid);
            }
            Ok(PREFIX)
        }
        b"RWAU" => {
            if prefix[6] != 0 || prefix[7] != 0 {
                return Err(FrameError::Invalid);
            }
            let direction = match (prefix[5], sender) {
                (1, Peer::Host) => audio::Direction::Playback,
                (2, Peer::Nightjar) => audio::Direction::Microphone,
                _ => return Err(FrameError::Invalid),
            };
            if length != RWAU_HEADER + TAG + direction.samples() * 2 {
                return Err(FrameError::Invalid);
            }
            Ok(PREFIX)
        }
        b"RWFT" => {
            if !matches!(prefix[5], 1 | 2) || prefix[7] != 0 {
                return Err(FrameError::Invalid);
            }
            let role = match sender {
                Peer::Host => 1,
                Peer::Nightjar => 2,
            };
            if prefix[6] != role || !(RWFT_RECORD_MIN..=RWFT_RECORD_MAX).contains(&length) {
                return Err(FrameError::Invalid);
            }
            Ok(PREFIX)
        }
        b"RWCF" => {
            let direction = if sender == Peer::Host { 1 } else { 2 };
            let max = clipboard_parts::HEADER + clipboard_parts::PAYLOAD;
            if prefix[5..8] != [direction, 0, 0]
                || !(clipboard_parts::HEADER + 1..=max).contains(&length)
            {
                return Err(FrameError::Invalid);
            }
            Ok(PREFIX)
        }
        b"RWCB" => {
            if prefix[6] != 0 || prefix[7] != 0 {
                return Err(FrameError::Invalid);
            }
            let direction = match sender {
                Peer::Host => 1,
                Peer::Nightjar => 2,
            };
            if prefix[5] != direction
                || !(RWCB_RECORD_MIN..=clipboard::MAX_RECORD_BYTES).contains(&length)
            {
                return Err(FrameError::Invalid);
            }
            Ok(RWCB_HEADER)
        }
        b"RWWA" => {
            let expected_dir = match sender {
                Peer::Host => webauthn::Direction::Host,
                Peer::Nightjar => webauthn::Direction::Client,
            };
            let Some(dir) = webauthn::Direction::from_byte(prefix[5]) else {
                return Err(FrameError::Invalid);
            };
            let Some(kind) = webauthn::Kind::from_byte(prefix[6]) else {
                return Err(FrameError::Invalid);
            };
            if dir != expected_dir
                || !kind.allowed_from(dir)
                || prefix[7] != 0
                || !(webauthn::MIN_RECORD_BYTES..=webauthn::MAX_RECORD_BYTES).contains(&length)
            {
                return Err(FrameError::Invalid);
            }
            Ok(PREFIX)
        }
        _ => Err(FrameError::Invalid),
    }
}

fn validate_video_header(header: &[u8]) -> Result<(), FrameError> {
    if header[16..24] == [0; 8] || header[24..32] == [0; 8] {
        return Err(FrameError::Invalid);
    }
    Ok(())
}

fn validate_rwcb_header(header: &[u8; RWCB_HEADER], length: usize) -> Result<(), FrameError> {
    let expected_body = length
        .checked_sub(RWCB_HEADER + TAG)
        .ok_or(FrameError::Invalid)?;
    let recorded_body = u64::from(u32::from_le_bytes(
        header[40..44].try_into().expect("fixed RWCB header"),
    ));
    if recorded_body != expected_body as u64 {
        return Err(FrameError::Invalid);
    }
    Ok(())
}

fn validate_record(bytes: &[u8], sender: Peer, generation: u64) -> Result<(), FrameError> {
    if bytes.len() < PREFIX {
        return Err(FrameError::Invalid);
    }
    let prefix: &[u8; PREFIX] = bytes[..PREFIX]
        .try_into()
        .map_err(|_| FrameError::Invalid)?;
    let header_len = validate_prefix(prefix, sender, generation, bytes.len())?;
    if header_len == RWVD_HEADER {
        validate_video_header(bytes)?;
    }
    if &bytes[..4] == b"RWCF" {
        clipboard_parts::validate(bytes, sender, generation).map_err(|_| FrameError::Invalid)?;
    }
    if header_len == RWCB_HEADER {
        if bytes.len() < RWCB_HEADER {
            return Err(FrameError::Invalid);
        }
        let header: &[u8; RWCB_HEADER] = bytes[..RWCB_HEADER]
            .try_into()
            .map_err(|_| FrameError::Invalid)?;
        validate_rwcb_header(header, bytes.len())?;
    }
    Ok(())
}

pub(super) fn frame_length(
    sender: Peer,
    generation: u64,
    bytes: &[u8],
) -> Result<[u8; 4], FrameError> {
    validate_record(bytes, sender, generation)?;
    let length = u32::try_from(bytes.len()).map_err(|_| FrameError::Invalid)?;
    Ok(length.to_le_bytes())
}

pub(super) fn write(
    writer: &mut impl std::io::Write,
    sender: Peer,
    generation: u64,
    bytes: &[u8],
) -> Result<(), FrameError> {
    let length = frame_length(sender, generation, bytes)?;
    writer.write_all(&length).map_err(|_| FrameError::Io)?;
    writer.write_all(bytes).map_err(|_| FrameError::Io)?;
    Ok(())
}

impl Decoder {
    #[cfg(test)]
    fn poll(
        &mut self,
        reader: &mut impl std::io::Read,
        sender: Peer,
        generation: u64,
    ) -> Result<Option<Vec<u8>>, FrameError> {
        self.poll_for(reader, sender, generation, None)
    }

    pub(super) fn poll_for(
        &mut self,
        reader: &mut impl std::io::Read,
        sender: Peer,
        generation: u64,
        clipboard: Option<&super::Route>,
    ) -> Result<Option<Vec<u8>>, FrameError> {
        if !fill(reader, &mut self.length_bytes, &mut self.length_filled)? {
            return Ok(None);
        }
        let length = usize::try_from(u32::from_le_bytes(self.length_bytes))
            .map_err(|_| FrameError::Invalid)?;
        if !(PREFIX..=clipboard::MAX_RECORD_BYTES).contains(&length) {
            return Err(FrameError::Invalid);
        }
        if self.record_filled == 0 {
            if !fill(reader, &mut self.header[..PREFIX], &mut self.header_filled)? {
                return Ok(None);
            }
            let prefix = self.header[..PREFIX]
                .try_into()
                .expect("fixed frame prefix");
            let header_len = validate_prefix(prefix, sender, generation, length)?;
            if header_len == RWVD_HEADER {
                if !fill(
                    reader,
                    &mut self.header[..RWVD_HEADER],
                    &mut self.header_filled,
                )? {
                    return Ok(None);
                }
                validate_video_header(&self.header)?;
            }
            if header_len == RWCB_HEADER {
                if !fill(reader, &mut self.header, &mut self.header_filled)? {
                    return Ok(None);
                }
                validate_rwcb_header(&self.header, length)?;
                // Reject a whole-item frame on this fragmented stream before
                // reserving its payload. A different, retired stream can
                // still have a legacy record in flight after a crossed stop.
                if clipboard.is_some_and(|route| {
                    route.interleaved() && route.matches_stream(&self.header[16..32])
                }) {
                    return Err(FrameError::Invalid);
                }
            }
            let initial = length.min(READ_STEP);
            self.record
                .try_reserve_exact(initial)
                .map_err(|_| FrameError::Invalid)?;
            self.record.extend_from_slice(&self.header[..header_len]);
            self.record.resize(initial, 0);
            self.record_filled = header_len;
        }
        // Read directly into `self.record` without a per-poll stack buffer or
        // double-copy. Grow capacity geometrically (at most 2x received bytes,
        // capped at `length`) and initialize at most `MAX_ZERO_STEP` bytes
        // ahead so a large advertised RWCB length cannot OOM or stall a poll.
        while self.record_filled < length {
            if self.record_filled == self.record.len() {
                let next_len = self
                    .record
                    .len()
                    .saturating_add(self.record.len().clamp(READ_STEP, MAX_ZERO_STEP))
                    .min(length);
                if next_len > self.record.capacity() {
                    let target_cap = self
                        .record
                        .capacity()
                        .saturating_mul(2)
                        .max(next_len)
                        .min(length);
                    self.record
                        .try_reserve_exact(target_cap - self.record.len())
                        .map_err(|_| FrameError::Invalid)?;
                }
                self.record.resize(next_len, 0);
            }
            let Some(n) = read_some(reader, &mut self.record[self.record_filled..])? else {
                return Ok(None);
            };
            self.record_filled += n;
        }
        if self.record.starts_with(b"RWCF") {
            clipboard_parts::validate(&self.record, sender, generation)
                .map_err(|_| FrameError::Invalid)?;
        }
        Ok(Some(std::mem::take(self).record))
    }
}

#[cfg(test)]
fn read(
    reader: &mut impl std::io::Read,
    sender: Peer,
    generation: u64,
) -> Result<Vec<u8>, FrameError> {
    let mut decoder = Decoder::default();
    loop {
        match decoder.poll(reader, sender, generation) {
            Ok(Some(record)) => return Ok(record),
            Ok(None) => continue,
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor, Read, Write};

    const GENERATION: u64 = 9;

    fn header(
        magic: &[u8; 4],
        kind: u8,
        role: u8,
        flag: u8,
        generation: u64,
        length: usize,
    ) -> Vec<u8> {
        assert!(length >= PREFIX);
        let mut bytes = vec![0u8; length];
        bytes[..4].copy_from_slice(magic);
        bytes[4] = 1;
        bytes[5] = kind;
        bytes[6] = role;
        bytes[7] = flag;
        bytes[8..16].copy_from_slice(&generation.to_le_bytes());
        bytes
    }

    fn rwbn_request(kind: u8, generation: u64) -> Vec<u8> {
        header(b"RWBN", kind, 0, 0, generation, REQUEST_LEN)
    }

    fn rwbn_reply(kind: u8, generation: u64) -> Vec<u8> {
        header(b"RWBN", kind, 0, 1, generation, RESPONSE_LEN)
    }

    fn rwbn_video_reply(kind: u8, generation: u64, length: usize) -> Vec<u8> {
        header(b"RWBN", kind, 0, 1, generation, length)
    }

    fn rwip(generation: u64) -> Vec<u8> {
        header(b"RWIP", 0, 0, 0, generation, RWIP_RECORD)
    }

    fn rwau(sender: Peer, generation: u64) -> Vec<u8> {
        let direction = match sender {
            Peer::Host => audio::Direction::Playback,
            Peer::Nightjar => audio::Direction::Microphone,
        };
        let length = RWAU_HEADER + TAG + direction.samples() * 2;
        header(b"RWAU", direction as u8, 0, 0, generation, length)
    }

    fn rwft(sender: Peer, direction: u8, generation: u64, length: usize) -> Vec<u8> {
        let role = match sender {
            Peer::Host => 1,
            Peer::Nightjar => 2,
        };
        header(b"RWFT", direction, role, 0, generation, length)
    }

    fn rwcb(sender: Peer, generation: u64, body: usize) -> Vec<u8> {
        let direction = match sender {
            Peer::Host => 1,
            Peer::Nightjar => 2,
        };
        let mut bytes = header(
            b"RWCB",
            direction,
            0,
            0,
            generation,
            RWCB_HEADER + TAG + body,
        );
        bytes[40..44].copy_from_slice(&(body as u32).to_le_bytes());
        bytes
    }

    fn wire(record: &[u8]) -> Vec<u8> {
        let mut bytes = (record.len() as u32).to_le_bytes().to_vec();
        bytes.extend_from_slice(record);
        bytes
    }

    fn resized(record: &[u8], length: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; length];
        let copied = record.len().min(length);
        bytes[..copied].copy_from_slice(&record[..copied]);
        bytes
    }

    fn assert_invalid_record(record: &[u8], sender: Peer, generation: u64) {
        let mut output = Vec::new();
        assert_eq!(
            write(&mut output, sender, generation, record),
            Err(FrameError::Invalid)
        );
        assert!(output.is_empty());
        let mut reader = Cursor::new(wire(record));
        assert_eq!(
            read(&mut reader, sender, generation),
            Err(FrameError::Invalid)
        );
    }

    struct Fragmented<'a> {
        bytes: &'a [u8],
        position: usize,
        step: usize,
    }

    impl Read for Fragmented<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let count = buf
                .len()
                .min(self.step)
                .min(self.bytes.len() - self.position);
            buf[..count].copy_from_slice(&self.bytes[self.position..self.position + count]);
            self.position += count;
            Ok(count)
        }
    }

    #[derive(Default)]
    struct SpyWriter {
        bytes: Vec<u8>,
        flushed: bool,
    }

    impl Write for SpyWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.bytes.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushed = true;
            Ok(())
        }
    }

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("write failed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("read failed"))
        }
    }

    #[test]
    fn fragmented_and_coalesced_frames_preserve_boundaries_and_lengths() {
        let first = rwbn_request(4, GENERATION);
        let second = rwau(Peer::Host, GENERATION);
        let mut bytes = Vec::new();
        write(&mut bytes, Peer::Nightjar, GENERATION, &first).unwrap();
        write(&mut bytes, Peer::Host, GENERATION, &second).unwrap();
        assert_eq!(&bytes[..4], &(first.len() as u32).to_le_bytes());
        assert_eq!(
            &bytes[4 + first.len()..4 + first.len() + 4],
            &(second.len() as u32).to_le_bytes()
        );

        let mut fragmented = Fragmented {
            bytes: &bytes,
            position: 0,
            step: 1,
        };
        assert_eq!(
            read(&mut fragmented, Peer::Nightjar, GENERATION).unwrap(),
            first
        );
        assert_eq!(
            read(&mut fragmented, Peer::Host, GENERATION).unwrap(),
            second
        );
        assert_eq!(
            read(&mut fragmented, Peer::Host, GENERATION),
            Err(FrameError::Closed)
        );

        let mut coalesced = Cursor::new(bytes.as_slice());
        assert_eq!(
            read(&mut coalesced, Peer::Nightjar, GENERATION).unwrap(),
            first
        );
        assert_eq!(coalesced.position() as usize, first.len() + 4);
        assert_eq!(
            read(&mut coalesced, Peer::Host, GENERATION).unwrap(),
            second
        );
        assert_eq!(coalesced.position() as usize, bytes.len());
    }

    #[test]
    fn video_is_host_only_bounded_and_scoped_to_generation_and_track() {
        let record = super::super::video_record(GENERATION, (2, 3), &[7; 1400]).unwrap();
        assert_eq!(&record[..8], b"RWVD\x01\0\0\0");
        assert_eq!(&record[32..], &[7; 1400]);
        assert_eq!(
            read(&mut Cursor::new(wire(&record)), Peer::Host, GENERATION).unwrap(),
            record
        );
        assert!(validate_record(&record, Peer::Nightjar, GENERATION).is_err());
        assert!(validate_record(&record, Peer::Host, GENERATION + 1).is_err());
        assert!(validate_record(&record[..32], Peer::Host, GENERATION).is_err());
        for pos in [5, 6, 7, 16, 24] {
            let mut invalid = record.clone();
            invalid[pos] = if pos < 8 { 1 } else { 0 };
            assert!(validate_record(&invalid, Peer::Host, GENERATION).is_err());
            assert!(read(&mut Cursor::new(wire(&invalid)), Peer::Host, GENERATION).is_err());
        }
        assert!(
            super::super::video_record(GENERATION, (2, 3), &vec![7; MAX_DATAGRAM + 1]).is_err()
        );
    }

    #[test]
    fn valid_frames_round_trip_for_every_format_and_write_does_not_flush() {
        let cases = vec![
            (Peer::Nightjar, rwbn_request(4, GENERATION)),
            (Peer::Host, rwbn_reply(4, GENERATION)),
            (
                Peer::Host,
                rwbn_video_reply(5, GENERATION, RESPONSE_LEN + tracks::MIN_ORDINARY_BYTES),
            ),
            (
                Peer::Host,
                rwbn_video_reply(6, GENERATION, MAX_RESPONSE_LEN),
            ),
            (Peer::Nightjar, rwip(GENERATION)),
            (Peer::Host, rwau(Peer::Host, GENERATION)),
            (Peer::Nightjar, rwau(Peer::Nightjar, GENERATION)),
            (Peer::Host, rwft(Peer::Host, 1, GENERATION, RWFT_RECORD_MIN)),
            (Peer::Host, rwft(Peer::Host, 2, GENERATION, RWFT_RECORD_MAX)),
            (Peer::Host, rwcb(Peer::Host, GENERATION, 1)),
            (Peer::Nightjar, rwcb(Peer::Nightjar, GENERATION, 17)),
        ];
        for (sender, record) in cases {
            let mut spy = SpyWriter::default();
            write(&mut spy, sender, GENERATION, &record).unwrap();
            assert!(!spy.flushed);
            assert_eq!(spy.bytes, wire(&record));
            let mut cursor = Cursor::new(spy.bytes);
            assert_eq!(read(&mut cursor, sender, GENERATION).unwrap(), record);
            assert_eq!(cursor.position() as usize, 4 + record.len());
        }
    }

    #[test]
    fn invalid_headers_magic_version_reserved_and_kind_are_rejected() {
        let records = vec![
            (Peer::Nightjar, rwbn_request(4, GENERATION)),
            (Peer::Host, rwbn_reply(4, GENERATION)),
            (Peer::Nightjar, rwip(GENERATION)),
            (Peer::Host, rwau(Peer::Host, GENERATION)),
            (Peer::Host, rwft(Peer::Host, 1, GENERATION, RWFT_RECORD_MIN)),
            (Peer::Host, rwcb(Peer::Host, GENERATION, 1)),
        ];
        for (sender, record) in records {
            for index in 0..5 {
                let mut bad = record.clone();
                bad[index] ^= 1;
                assert_invalid_record(&bad, sender, GENERATION);
            }
        }
        for kind in [0u8, 12, 255] {
            assert_invalid_record(&rwbn_request(kind, GENERATION), Peer::Nightjar, GENERATION);
            assert_invalid_record(&rwbn_reply(kind, GENERATION), Peer::Host, GENERATION);
        }
        for index in 0..3 {
            let mut bad = rwip(GENERATION);
            bad[5 + index] = 1;
            assert_invalid_record(&bad, Peer::Nightjar, GENERATION);
        }
        for index in [6, 7] {
            let mut bad = rwau(Peer::Host, GENERATION);
            bad[index] = 1;
            assert_invalid_record(&bad, Peer::Host, GENERATION);
        }
        let mut bad_role = rwft(Peer::Host, 1, GENERATION, RWFT_RECORD_MIN);
        bad_role[6] = 0;
        assert_invalid_record(&bad_role, Peer::Host, GENERATION);
        let mut bad_reserved = rwft(Peer::Host, 1, GENERATION, RWFT_RECORD_MIN);
        bad_reserved[7] = 1;
        assert_invalid_record(&bad_reserved, Peer::Host, GENERATION);
        for index in [6, 7] {
            let mut bad = rwcb(Peer::Host, GENERATION, 1);
            bad[index] = 1;
            assert_invalid_record(&bad, Peer::Host, GENERATION);
        }
    }

    #[test]
    fn sender_role_and_direction_are_enforced() {
        let request = rwbn_request(4, GENERATION);
        assert_invalid_record(&request, Peer::Host, GENERATION);
        let reply = rwbn_reply(4, GENERATION);
        assert_invalid_record(&reply, Peer::Nightjar, GENERATION);
        assert_invalid_record(&rwip(GENERATION), Peer::Host, GENERATION);

        let playback = rwau(Peer::Host, GENERATION);
        let microphone = rwau(Peer::Nightjar, GENERATION);
        assert_invalid_record(&playback, Peer::Nightjar, GENERATION);
        assert_invalid_record(&microphone, Peer::Host, GENERATION);
        for direction in [0u8, 3, 255] {
            let mut bad = playback.clone();
            bad[5] = direction;
            assert_invalid_record(&bad, Peer::Host, GENERATION);
        }

        for sender in [Peer::Host, Peer::Nightjar] {
            let good = rwft(sender, 1, GENERATION, RWFT_RECORD_MIN);
            let mut output = Vec::new();
            write(&mut output, sender, GENERATION, &good).unwrap();
            assert_eq!(
                read(&mut Cursor::new(output), sender, GENERATION).unwrap(),
                good
            );
            let other = match sender {
                Peer::Host => Peer::Nightjar,
                Peer::Nightjar => Peer::Host,
            };
            assert_invalid_record(&good, other, GENERATION);
            for direction in [0u8, 3, 255] {
                let mut bad = good.clone();
                bad[5] = direction;
                assert_invalid_record(&bad, sender, GENERATION);
            }
        }
        assert_invalid_record(
            &rwft(Peer::Host, 1, GENERATION, RWFT_RECORD_MIN),
            Peer::Nightjar,
            GENERATION,
        );
        assert_invalid_record(
            &rwft(Peer::Nightjar, 2, GENERATION, RWFT_RECORD_MIN),
            Peer::Host,
            GENERATION,
        );

        let host_clipboard = rwcb(Peer::Host, GENERATION, 1);
        let client_clipboard = rwcb(Peer::Nightjar, GENERATION, 1);
        assert_invalid_record(&host_clipboard, Peer::Nightjar, GENERATION);
        assert_invalid_record(&client_clipboard, Peer::Host, GENERATION);
        for direction in [0u8, 3, 255] {
            let mut bad = host_clipboard.clone();
            bad[5] = direction;
            assert_invalid_record(&bad, Peer::Host, GENERATION);
        }

        let mut wrong_flag = request;
        wrong_flag[7] = 2;
        assert_invalid_record(&wrong_flag, Peer::Nightjar, GENERATION);
        let mut missing_reply = rwbn_reply(4, GENERATION);
        missing_reply[7] = 0;
        assert_invalid_record(&missing_reply, Peer::Host, GENERATION);
    }

    #[test]
    fn lengths_are_bounded_before_payload_is_read() {
        for length in [
            0u32,
            1,
            (PREFIX - 1) as u32,
            (clipboard::MAX_RECORD_BYTES + 1) as u32,
            u32::MAX,
        ] {
            let bytes = length.to_le_bytes();
            assert_eq!(
                read(&mut Cursor::new(bytes), Peer::Nightjar, GENERATION),
                Err(FrameError::Invalid)
            );
        }

        let exact = vec![
            (Peer::Nightjar, rwbn_request(4, GENERATION)),
            (Peer::Host, rwbn_reply(4, GENERATION)),
            (Peer::Nightjar, rwip(GENERATION)),
            (Peer::Host, rwau(Peer::Host, GENERATION)),
            (Peer::Nightjar, rwau(Peer::Nightjar, GENERATION)),
        ];
        for (sender, record) in exact {
            let length = record.len();
            assert_invalid_record(&resized(&record, length - 1), sender, GENERATION);
            assert_invalid_record(&resized(&record, length + 1), sender, GENERATION);
        }

        assert_invalid_record(
            &rwbn_video_reply(5, GENERATION, RESPONSE_LEN),
            Peer::Host,
            GENERATION,
        );
        assert_invalid_record(
            &rwbn_video_reply(5, GENERATION, MAX_RESPONSE_LEN + 1),
            Peer::Host,
            GENERATION,
        );
        for (kind, min, max) in [
            (5, tracks::MIN_ORDINARY_BYTES, tracks::MAX_ORDINARY_BYTES),
            (6, tracks::MIN_WORKSPACE_BYTES, tracks::MAX_BYTES),
        ] {
            let minimum = rwbn_video_reply(kind, GENERATION, RESPONSE_LEN + min);
            assert_invalid_record(
                &rwbn_video_reply(kind, GENERATION, RESPONSE_LEN + min - 1),
                Peer::Host,
                GENERATION,
            );
            assert_invalid_record(
                &rwbn_video_reply(kind, GENERATION, RESPONSE_LEN + max + 1),
                Peer::Host,
                GENERATION,
            );
            let mut output = Vec::new();
            write(&mut output, Peer::Host, GENERATION, &minimum).unwrap();
            assert_eq!(
                read(&mut Cursor::new(output), Peer::Host, GENERATION).unwrap(),
                minimum
            );
            let maximum = rwbn_video_reply(kind, GENERATION, RESPONSE_LEN + max);
            let mut output = Vec::new();
            write(&mut output, Peer::Host, GENERATION, &maximum).unwrap();
            assert_eq!(
                read(&mut Cursor::new(output), Peer::Host, GENERATION).unwrap(),
                maximum
            );
        }

        let minimum = rwft(Peer::Host, 1, GENERATION, RWFT_RECORD_MIN);
        assert_invalid_record(
            &resized(&minimum, RWFT_RECORD_MIN - 1),
            Peer::Host,
            GENERATION,
        );
        let maximum = rwft(Peer::Nightjar, 2, GENERATION, RWFT_RECORD_MAX);
        assert_invalid_record(
            &resized(&maximum, RWFT_RECORD_MAX + 1),
            Peer::Nightjar,
            GENERATION,
        );

        let clipboard = rwcb(Peer::Host, GENERATION, 5);
        assert_invalid_record(
            &resized(&clipboard, RWCB_RECORD_MIN - 1),
            Peer::Host,
            GENERATION,
        );
        let mut bad_body = clipboard.clone();
        bad_body[40..44].copy_from_slice(&6u32.to_le_bytes());
        assert_invalid_record(&bad_body, Peer::Host, GENERATION);

        // A bad type-bound is refused from the fixed prefix alone even when
        // no payload follows; a valid header is still waiting for its payload.
        let short_ft = rwft(Peer::Host, 1, GENERATION, RWFT_RECORD_MIN);
        let mut missing_payload = ((RWFT_RECORD_MIN - 1) as u32).to_le_bytes().to_vec();
        missing_payload.extend_from_slice(&short_ft[..PREFIX]);
        assert_eq!(
            read(&mut Cursor::new(missing_payload), Peer::Host, GENERATION),
            Err(FrameError::Invalid)
        );
        let mut clipboard_header = (clipboard.len() as u32).to_le_bytes().to_vec();
        clipboard_header.extend_from_slice(&clipboard[..RWCB_HEADER]);
        assert_eq!(
            read(&mut Cursor::new(&clipboard_header), Peer::Host, GENERATION),
            Err(FrameError::Closed)
        );
        let mut bad_clipboard_header = clipboard_header;
        bad_clipboard_header[4 + 40..4 + 44].copy_from_slice(&6u32.to_le_bytes());
        assert_eq!(
            read(
                &mut Cursor::new(bad_clipboard_header),
                Peer::Host,
                GENERATION
            ),
            Err(FrameError::Invalid)
        );
    }

    #[test]
    fn generation_must_match_and_be_nonzero() {
        let records = vec![
            (Peer::Nightjar, rwbn_request(4, GENERATION)),
            (Peer::Host, rwbn_reply(4, GENERATION)),
            (Peer::Nightjar, rwip(GENERATION)),
            (Peer::Host, rwau(Peer::Host, GENERATION)),
            (Peer::Host, rwft(Peer::Host, 1, GENERATION, RWFT_RECORD_MIN)),
            (Peer::Host, rwcb(Peer::Host, GENERATION, 1)),
        ];
        for (sender, record) in records {
            let mut changed = record.clone();
            changed[8..16].copy_from_slice(&(GENERATION + 1).to_le_bytes());
            assert_invalid_record(&changed, sender, GENERATION);
            assert_invalid_record(&record, sender, GENERATION + 1);
            let mut output = Vec::new();
            write(&mut output, sender, GENERATION + 1, &changed).unwrap();
            assert_eq!(
                read(&mut Cursor::new(output), sender, GENERATION + 1).unwrap(),
                changed
            );
        }
        let mut zero = rwip(GENERATION);
        zero[8..16].fill(0);
        assert_invalid_record(&zero, Peer::Nightjar, 0);
        let mut output = Vec::new();
        assert_eq!(
            write(&mut output, Peer::Nightjar, 0, &zero),
            Err(FrameError::Invalid)
        );
        assert!(output.is_empty());
    }

    #[test]
    fn truncated_frames_are_closed_and_io_errors_are_io() {
        assert_eq!(
            read(&mut Cursor::new(&[][..]), Peer::Nightjar, GENERATION),
            Err(FrameError::Closed)
        );
        let record = rwip(GENERATION);
        let full = wire(&record);
        for cut in [1, 3, 4, 4 + PREFIX - 1, 4 + PREFIX, full.len() - 1] {
            assert_eq!(
                read(&mut Cursor::new(&full[..cut]), Peer::Nightjar, GENERATION),
                Err(FrameError::Closed),
                "cut {cut}"
            );
        }
        assert_eq!(
            write(&mut FailingWriter, Peer::Nightjar, GENERATION, &record),
            Err(FrameError::Io)
        );
        assert_eq!(
            read(&mut FailingReader, Peer::Nightjar, GENERATION),
            Err(FrameError::Io)
        );
    }

    struct Trickle<'a> {
        bytes: &'a [u8],
        position: usize,
        step: usize,
        block: bool,
    }

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.block {
                self.block = false;
                return Err(io::ErrorKind::WouldBlock.into());
            }
            self.block = true;
            let count = buf
                .len()
                .min(self.step)
                .min(self.bytes.len() - self.position);
            buf[..count].copy_from_slice(&self.bytes[self.position..self.position + count]);
            self.position += count;
            Ok(count)
        }
    }

    struct Interrupting<'a> {
        bytes: &'a [u8],
        position: usize,
        step: usize,
        interrupt: bool,
    }

    impl Read for Interrupting<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.interrupt {
                self.interrupt = false;
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.interrupt = true;
            let count = buf
                .len()
                .min(self.step)
                .min(self.bytes.len() - self.position);
            buf[..count].copy_from_slice(&self.bytes[self.position..self.position + count]);
            self.position += count;
            Ok(count)
        }
    }

    fn poll_to_end(
        decoder: &mut Decoder,
        reader: &mut impl Read,
        sender: Peer,
        generation: u64,
    ) -> (Vec<u8>, usize) {
        let mut pending = 0usize;
        loop {
            match decoder.poll(reader, sender, generation).unwrap() {
                Some(record) => return (record, pending),
                None => pending += 1,
            }
        }
    }

    #[test]
    fn decoder_poll_preserves_split_progress_across_would_block_and_resets_between_frames() {
        let first = rwcb(Peer::Host, GENERATION, 17);
        let second = rwip(GENERATION);
        let mut bytes = Vec::new();
        write(&mut bytes, Peer::Host, GENERATION, &first).unwrap();
        write(&mut bytes, Peer::Nightjar, GENERATION, &second).unwrap();

        let mut reader = Trickle {
            bytes: &bytes,
            position: 0,
            step: 1,
            block: true,
        };
        let mut decoder = Decoder::default();

        let (decoded, pending) = poll_to_end(&mut decoder, &mut reader, Peer::Host, GENERATION);
        assert_eq!(decoded, first);
        assert!(pending > 0);
        assert_eq!(reader.position, 4 + first.len());

        let (decoded, pending) = poll_to_end(&mut decoder, &mut reader, Peer::Nightjar, GENERATION);
        assert_eq!(decoded, second);
        assert!(pending > 0);
        assert_eq!(reader.position, bytes.len());
    }

    #[test]
    fn decoder_poll_retries_interrupted_reads_without_losing_progress() {
        let record = rwcb(Peer::Host, GENERATION, 17);
        let bytes = wire(&record);
        let mut reader = Interrupting {
            bytes: &bytes,
            position: 0,
            step: 2,
            interrupt: true,
        };
        let mut decoder = Decoder::default();
        let (decoded, pending) = poll_to_end(&mut decoder, &mut reader, Peer::Host, GENERATION);
        assert_eq!(decoded, record);
        assert_eq!(pending, 0);
        assert_eq!(reader.position, bytes.len());
    }

    #[test]
    fn decoder_poll_reports_closed_on_eof_at_every_stage() {
        let record = rwcb(Peer::Host, GENERATION, 1);
        let full = wire(&record);
        for cut in [
            0,
            1,
            3,
            4,
            4 + PREFIX - 1,
            4 + PREFIX,
            4 + PREFIX + 1,
            4 + RWCB_HEADER - 1,
            4 + RWCB_HEADER,
            full.len() - 1,
        ] {
            let mut decoder = Decoder::default();
            assert_eq!(
                decoder.poll(&mut Cursor::new(&full[..cut]), Peer::Host, GENERATION),
                Err(FrameError::Closed),
                "cut {cut}"
            );
        }
    }

    #[test]
    fn decoder_poll_rejects_invalid_headers_before_payload() {
        for length in [
            0u32,
            1,
            (PREFIX - 1) as u32,
            (clipboard::MAX_RECORD_BYTES + 1) as u32,
            u32::MAX,
        ] {
            let mut decoder = Decoder::default();
            assert_eq!(
                decoder.poll(
                    &mut Cursor::new(length.to_le_bytes()),
                    Peer::Nightjar,
                    GENERATION
                ),
                Err(FrameError::Invalid)
            );
        }

        let mut invalid_prefix = rwip(GENERATION);
        invalid_prefix[0] ^= 1;
        let mut prefix_only = (RWIP_RECORD as u32).to_le_bytes().to_vec();
        prefix_only.extend_from_slice(&invalid_prefix[..PREFIX]);
        let mut decoder = Decoder::default();
        assert_eq!(
            decoder.poll(&mut Cursor::new(prefix_only), Peer::Nightjar, GENERATION),
            Err(FrameError::Invalid)
        );

        let clipboard = rwcb(Peer::Host, GENERATION, 5);
        let mut header = clipboard[..RWCB_HEADER].to_vec();
        header[40..44].copy_from_slice(&6u32.to_le_bytes());
        let mut header_only = (clipboard.len() as u32).to_le_bytes().to_vec();
        header_only.extend_from_slice(&header);
        let mut decoder = Decoder::default();
        assert_eq!(
            decoder.poll(&mut Cursor::new(header_only), Peer::Host, GENERATION),
            Err(FrameError::Invalid)
        );
    }

    #[test]
    fn rwwa_and_rwbn_kind_10_framing_enforces_direction_kind_and_bounds() {
        let req = rwbn_request(super::super::WEBAUTHN_KIND, GENERATION);
        let rep = rwbn_reply(super::super::WEBAUTHN_KIND, GENERATION);
        for (sender, rec) in [(Peer::Nightjar, req), (Peer::Host, rep)] {
            let mut out = Vec::new();
            write(&mut out, sender, GENERATION, &rec).unwrap();
            assert_eq!(
                read(&mut Cursor::new(out), sender, GENERATION).unwrap(),
                rec
            );
        }

        let host_req = header(
            b"RWWA",
            1,
            1,
            0,
            GENERATION,
            webauthn::MIN_RECORD_BYTES + 16,
        );
        let client_resp = header(
            b"RWWA",
            2,
            2,
            0,
            GENERATION,
            webauthn::MIN_RECORD_BYTES + 16,
        );
        let host_cancel = header(b"RWWA", 1, 3, 0, GENERATION, webauthn::MIN_RECORD_BYTES);
        let client_ver = header(b"RWWA", 2, 4, 0, GENERATION, webauthn::MIN_RECORD_BYTES);

        for (sender, rec) in [
            (Peer::Host, host_req.clone()),
            (Peer::Nightjar, client_resp.clone()),
            (Peer::Host, host_cancel),
            (Peer::Nightjar, client_ver),
        ] {
            let mut out = Vec::new();
            write(&mut out, sender, GENERATION, &rec).unwrap();
            assert_eq!(
                read(&mut Cursor::new(out), sender, GENERATION).unwrap(),
                rec
            );
        }

        // Wrong peer or disallowed kind for peer.
        assert_invalid_record(&host_req, Peer::Nightjar, GENERATION);
        assert_invalid_record(&client_resp, Peer::Host, GENERATION);
        let client_req = header(b"RWWA", 2, 1, 0, GENERATION, webauthn::MIN_RECORD_BYTES);
        assert_invalid_record(&client_req, Peer::Nightjar, GENERATION);
        let host_resp = header(b"RWWA", 1, 2, 0, GENERATION, webauthn::MIN_RECORD_BYTES);
        assert_invalid_record(&host_resp, Peer::Host, GENERATION);

        // Bounds and reserved byte.
        assert_invalid_record(
            &resized(&host_req, webauthn::MIN_RECORD_BYTES - 1),
            Peer::Host,
            GENERATION,
        );
        assert_invalid_record(
            &resized(&host_req, webauthn::MAX_RECORD_BYTES + 1),
            Peer::Host,
            GENERATION,
        );
        let mut bad_reserved = host_req;
        bad_reserved[7] = 1;
        assert_invalid_record(&bad_reserved, Peer::Host, GENERATION);
    }

    #[test]
    fn rwbn_kind_11_direct_file_framing_enforces_direction_and_fixed_lengths() {
        let req = rwbn_request(super::super::DIRECT_FILE_KIND, GENERATION);
        let rep = rwbn_reply(super::super::DIRECT_FILE_KIND, GENERATION);
        let refusal = header(
            b"RWBN",
            super::super::DIRECT_FILE_KIND,
            0,
            REFUSED,
            GENERATION,
            RESPONSE_LEN,
        );
        for (sender, rec) in [
            (Peer::Nightjar, req.clone()),
            (Peer::Host, rep.clone()),
            (Peer::Host, refusal),
        ] {
            let mut out = Vec::new();
            write(&mut out, sender, GENERATION, &rec).unwrap();
            assert_eq!(
                read(&mut Cursor::new(out), sender, GENERATION).unwrap(),
                rec
            );
        }
        assert_invalid_record(&req, Peer::Host, GENERATION);
        assert_invalid_record(&rep, Peer::Nightjar, GENERATION);
        assert_invalid_record(&resized(&req, REQUEST_LEN - 1), Peer::Nightjar, GENERATION);
        assert_invalid_record(&resized(&rep, RESPONSE_LEN + 1), Peer::Host, GENERATION);
    }

    #[test]
    fn decoder_bounds_allocation_for_huge_advertised_rwcb_and_grows_across_large_reads() {
        // 1. Advertising MAX_RECORD_BYTES with no payload bytes yet must not
        // reserve or zero-fill multi-megabytes up front.
        let max_len = clipboard::MAX_RECORD_BYTES;
        let max_body = max_len - RWCB_HEADER - TAG;
        let mut header_only = (max_len as u32).to_le_bytes().to_vec();
        header_only.extend_from_slice(b"RWCB\x01\x01\x00\x00");
        header_only.extend_from_slice(&GENERATION.to_le_bytes());
        header_only.extend_from_slice(&[0x11; 16]);
        header_only.extend_from_slice(&1u64.to_le_bytes());
        header_only.extend_from_slice(&(max_body as u32).to_le_bytes());

        struct HeaderThenBlock {
            bytes: Vec<u8>,
            pos: usize,
        }
        impl Read for HeaderThenBlock {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.pos >= self.bytes.len() {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                let n = buf.len().min(self.bytes.len() - self.pos);
                buf[..n].copy_from_slice(&self.bytes[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            }
        }

        let mut reader = HeaderThenBlock {
            bytes: header_only,
            pos: 0,
        };
        let mut decoder = Decoder::default();
        assert_eq!(decoder.poll(&mut reader, Peer::Host, GENERATION), Ok(None));
        assert!(decoder.record.capacity() <= READ_STEP);
        assert!(decoder.record.len() <= READ_STEP);
        assert_eq!(decoder.record_filled, RWCB_HEADER);
        // Subsequent polls while stalled neither grow nor reallocate.
        let ptr_before = decoder.record.as_ptr();
        assert_eq!(decoder.poll(&mut reader, Peer::Host, GENERATION), Ok(None));
        assert_eq!(decoder.record.as_ptr(), ptr_before);
        assert!(decoder.record.capacity() <= READ_STEP);

        // 2. Streaming a multi-step RWCB (> MAX_ZERO_STEP) across WouldBlock
        // boundaries grows cleanly, preserves every byte, and resets for the next frame.
        let body_len = MAX_ZERO_STEP * 3 + 1234;
        let mut large = rwcb(Peer::Host, GENERATION, body_len);
        for (i, byte) in large[RWCB_HEADER..RWCB_HEADER + body_len]
            .iter_mut()
            .enumerate()
        {
            *byte = (i.wrapping_mul(31) ^ 0x5a) as u8;
        }
        let follow = rwip(GENERATION);
        let mut combined = wire(&large);
        combined.extend_from_slice(&wire(&follow));

        let mut trickle = Trickle {
            bytes: &combined,
            position: 0,
            step: 4093,
            block: true,
        };
        let mut decoder = Decoder::default();
        let (decoded_large, pending) =
            poll_to_end(&mut decoder, &mut trickle, Peer::Host, GENERATION);
        assert!(pending > 0);
        assert_eq!(decoded_large, large);
        let (decoded_follow, _) =
            poll_to_end(&mut decoder, &mut trickle, Peer::Nightjar, GENERATION);
        assert_eq!(decoded_follow, follow);
        assert_eq!(trickle.position, combined.len());
    }
}
