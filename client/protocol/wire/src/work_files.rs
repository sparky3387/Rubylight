//! Private, ordered Work file transfer stream. One authenticated channel binds
//! a single file request and carries encrypted data chunks, acknowledgements,
//! finish and commit records between the host and Nightjar with independent
//! per-direction keys and strict sequences.

use chacha20poly1305::{ChaCha20Poly1305, KeyInit, aead::AeadInPlace};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const _: fn() = || {
    fn assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}
    assert_zeroize_on_drop::<ChaCha20Poly1305>();
    assert_zeroize_on_drop::<Zeroizing<[u8; 32]>>();
};

const MAGIC: &[u8; 4] = b"RWFT";
const VERSION: u8 = 1;
const HEADER: usize = 40;
const TAG: usize = 16;
const DATA_HEADER: usize = 1 + 8;
const MAX_PAYLOAD: usize = DATA_HEADER + MAX_CHUNK;
const KIND_DATA: u8 = 1;
const KIND_ACK: u8 = 2;
const KIND_FINISH: u8 = 3;
const KIND_COMMIT: u8 = 4;
const KIND_PUBLICATION_FAILED: u8 = 5;

pub const MAX_CHUNK: usize = 65536;
pub const MAX_SIZE: u64 = 16 * 1024 * 1024 * 1024;

/// Transfer direction. Download carries file data from the host to Nightjar;
/// upload carries it from Nightjar to the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Direction {
    Download = 1,
    Upload = 2,
}

/// Errors contain neither file contents, digests, keys nor attachment material.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Denied,
    Stale,
    Unavailable,
    Conflict,
    Integrity,
    Publication,
}

/// One bounded file request. Identifiers are opaque references only and grant
/// no filesystem access.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct File {
    pub direction: Direction,
    pub share: u64,
    pub source: u64,
    pub version: u64,
    pub destination: u64,
    pub size: u64,
    pub sha256: [u8; 32],
}

impl File {
    pub fn validate(&self) -> Result<(), Error> {
        if self.share == 0
            || self.source == 0
            || self.version == 0
            || self.destination == 0
            || self.size > MAX_SIZE
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

/// The receiving endpoint's fresh per-binding challenge, requested file and
/// resume offset.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub challenge: [u8; 16],
    pub file: File,
    pub offset: u64,
}

impl Request {
    pub fn validate(&self) -> Result<(), Error> {
        if self.challenge == [0; 16] || self.offset > self.file.size {
            return Err(Error::Invalid);
        }
        self.file.validate()
    }
}

/// One encrypted transfer record. Data backing is wiped on drop; records cannot
/// be cloned, formatted or serialized through this API.
pub enum Record {
    Data {
        offset: u64,
        bytes: zeroize::Zeroizing<Vec<u8>>,
    },
    Ack {
        offset: u64,
    },
    Finish {
        sha256: [u8; 32],
    },
    Commit {
        sha256: [u8; 32],
    },
    /// Upload bytes verified, but the destination could not be published.
    PublicationFailed {
        sha256: [u8; 32],
    },
}

impl Record {
    pub fn data(offset: u64, bytes: &[u8]) -> Result<Self, Error> {
        if bytes.is_empty() || bytes.len() > MAX_CHUNK {
            return Err(Error::Invalid);
        }
        Ok(Self::Data {
            offset,
            bytes: Zeroizing::new(bytes.to_vec()),
        })
    }
}

fn attachment_digest(token: &str) -> Result<[u8; 32], Error> {
    if token.is_empty()
        || token.len() > 128
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Error::Invalid);
    }
    Ok(Sha256::digest(token.as_bytes()).into())
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Role {
    Host = 1,
    Client = 2,
}

impl Role {
    fn peer(self) -> Self {
        match self {
            Self::Host => Self::Client,
            Self::Client => Self::Host,
        }
    }
}

fn data_role(direction: Direction) -> Role {
    match direction {
        Direction::Download => Role::Host,
        Direction::Upload => Role::Client,
    }
}

fn allowed(role: Role, direction: Direction, record: &Record) -> bool {
    match record {
        Record::Data { .. } => role == data_role(direction),
        Record::Ack { .. } => role == data_role(direction).peer(),
        Record::Finish { .. } => role == Role::Client,
        Record::Commit { .. } => role == Role::Host,
        Record::PublicationFailed { .. } => role == Role::Host && direction == Direction::Upload,
    }
}

fn derive_key(
    secret: &[u8; 32],
    id: [u8; 16],
    attachment: [u8; 32],
    generation: u64,
    request: Request,
    sender: Role,
) -> Zeroizing<[u8; 32]> {
    let mut mac =
        <Hmac<Sha256> as Mac>::new_from_slice(secret).expect("HMAC accepts a 32-byte key");
    mac.update(MAGIC);
    mac.update(&[VERSION, request.file.direction as u8, sender as u8, 0]);
    mac.update(&generation.to_le_bytes());
    mac.update(&id);
    mac.update(&attachment);
    mac.update(&request.challenge);
    mac.update(&request.file.share.to_le_bytes());
    mac.update(&request.file.source.to_le_bytes());
    mac.update(&request.file.version.to_le_bytes());
    mac.update(&request.file.destination.to_le_bytes());
    mac.update(&request.file.size.to_le_bytes());
    mac.update(&request.file.sha256);
    mac.update(&request.offset.to_le_bytes());
    let mut out = Zeroizing::new([0u8; 32]);
    let mut tag = mac.finalize().into_bytes();
    out.copy_from_slice(&tag);
    tag.as_mut_slice().zeroize();
    out
}

fn nonce(sequence: u64) -> [u8; 12] {
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(&sequence.to_le_bytes());
    nonce
}

fn check_data(offset: u64, len: u64, request: &Request) -> Result<(), Error> {
    if offset < request.offset {
        return Err(Error::Invalid);
    }
    let end = offset.checked_add(len).ok_or(Error::Invalid)?;
    if end > request.file.size {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn check_ack(offset: u64, request: &Request) -> Result<(), Error> {
    if offset < request.offset || offset > request.file.size {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn payload_len(record: &Record, request: &Request) -> Result<usize, Error> {
    match record {
        Record::Data { offset, bytes } => {
            let len = bytes.len();
            if len == 0 || len > MAX_CHUNK {
                return Err(Error::Invalid);
            }
            check_data(*offset, len as u64, request)?;
            Ok(DATA_HEADER + len)
        }
        Record::Ack { offset } => {
            check_ack(*offset, request)?;
            Ok(1 + 8)
        }
        Record::Finish { .. } | Record::Commit { .. } | Record::PublicationFailed { .. } => {
            Ok(1 + 32)
        }
    }
}

fn encode_payload_into(record: &Record, out: &mut Vec<u8>) {
    match record {
        Record::Data { offset, bytes } => {
            out.push(KIND_DATA);
            out.extend_from_slice(&offset.to_le_bytes());
            out.extend_from_slice(&bytes[..]);
        }
        Record::Ack { offset } => {
            out.push(KIND_ACK);
            out.extend_from_slice(&offset.to_le_bytes());
        }
        Record::Finish { sha256 } => {
            out.push(KIND_FINISH);
            out.extend_from_slice(sha256);
        }
        Record::Commit { sha256 } | Record::PublicationFailed { sha256 } => {
            out.push(if matches!(record, Record::Commit { .. }) {
                KIND_COMMIT
            } else {
                KIND_PUBLICATION_FAILED
            });
            out.extend_from_slice(sha256);
        }
    }
}

fn decode_payload_owned(
    mut payload: Zeroizing<Vec<u8>>,
    request: &Request,
) -> Result<Record, Error> {
    let kind = *payload.first().ok_or(Error::Invalid)?;
    match kind {
        KIND_DATA => {
            if payload.len() < DATA_HEADER + 1 || payload.len() > DATA_HEADER + MAX_CHUNK {
                return Err(Error::Invalid);
            }
            let offset = u64::from_le_bytes(payload[1..9].try_into().unwrap());
            let data_len = payload.len() - DATA_HEADER;
            check_data(offset, data_len as u64, request)?;
            payload.copy_within(DATA_HEADER.., 0);
            payload[data_len..].zeroize();
            payload.truncate(data_len);
            Ok(Record::Data {
                offset,
                bytes: payload,
            })
        }
        KIND_ACK => {
            if payload.len() != 1 + 8 {
                return Err(Error::Invalid);
            }
            let offset = u64::from_le_bytes(payload[1..9].try_into().unwrap());
            check_ack(offset, request)?;
            Ok(Record::Ack { offset })
        }
        KIND_FINISH => {
            if payload.len() != 1 + 32 {
                return Err(Error::Invalid);
            }
            let mut sha256 = [0; 32];
            sha256.copy_from_slice(&payload[1..33]);
            Ok(Record::Finish { sha256 })
        }
        KIND_COMMIT | KIND_PUBLICATION_FAILED => {
            if payload.len() != 1 + 32 {
                return Err(Error::Invalid);
            }
            let mut sha256 = [0; 32];
            sha256.copy_from_slice(&payload[1..33]);
            if kind == KIND_COMMIT {
                Ok(Record::Commit { sha256 })
            } else {
                Ok(Record::PublicationFailed { sha256 })
            }
        }
        _ => Err(Error::Invalid),
    }
}

/// One-shot handoff through the authenticated owner attachment only. Neither
/// endpoint can clone, serialize or log the key through this API.
pub struct Invitation {
    receiver: Channel,
    attachment: Zeroizing<[u8; 32]>,
    request: Request,
}

impl Invitation {
    /// Identify an accepted negotiation when local cancellation won the
    /// race. No staging handle or permission to read the file is needed.
    pub fn stream_id(&self) -> [u8; 16] {
        self.receiver.id
    }

    pub fn accept(
        self,
        attachment: &str,
        generation: u64,
        request: Request,
    ) -> Result<Channel, Error> {
        let digest = attachment_digest(attachment)?;
        let bound: &[u8] = &self.attachment[..];
        if self.receiver.generation != generation
            || self.request != request
            || !bool::from(bound.ct_eq(&digest[..]))
        {
            return Err(Error::Stale);
        }
        Ok(self.receiver)
    }
}

/// One live route with its own derived keys and counters. The keys are wiped on
/// poisoning and drop; neither endpoint can clone or format the channel.
pub struct Channel {
    send_key: Zeroizing<[u8; 32]>,
    recv_key: Zeroizing<[u8; 32]>,
    id: [u8; 16],
    generation: u64,
    role: Role,
    request: Request,
    sent: u64,
    received: u64,
    retired: bool,
}

impl Channel {
    /// Opaque per-negotiation id. A resume replaces it, so a delayed
    /// cancellation cannot retire a later binding of the same file.
    pub fn stream_id(&self) -> [u8; 16] {
        self.id
    }

    /// Called once by the host with fresh random key material per binding.
    /// The secret is cleared even when validation fails.
    pub fn pair(
        secret: &mut [u8; 32],
        id: [u8; 16],
        attachment: &str,
        generation: u64,
        request: Request,
    ) -> Result<(Self, Invitation), Error> {
        let mut secret_buf = Zeroizing::new([0u8; 32]);
        secret_buf.copy_from_slice(secret);
        secret.zeroize();
        if id == [0; 16] || generation == 0 || *secret_buf == [0; 32] {
            return Err(Error::Invalid);
        }
        request.validate()?;
        let attachment = attachment_digest(attachment)?;
        let host_key = derive_key(&secret_buf, id, attachment, generation, request, Role::Host);
        let client_key = derive_key(
            &secret_buf,
            id,
            attachment,
            generation,
            request,
            Role::Client,
        );
        let mut host_recv = Zeroizing::new([0u8; 32]);
        host_recv.copy_from_slice(&*client_key);
        let mut client_recv = Zeroizing::new([0u8; 32]);
        client_recv.copy_from_slice(&*host_key);
        let create = |role, send_key, recv_key| Self {
            send_key,
            recv_key,
            id,
            generation,
            role,
            request,
            sent: 0,
            received: 0,
            retired: false,
        };
        Ok((
            create(Role::Host, host_key, host_recv),
            Invitation {
                receiver: create(Role::Client, client_key, client_recv),
                attachment: Zeroizing::new(attachment),
                request,
            },
        ))
    }

    fn retire(&mut self) {
        self.send_key.zeroize();
        self.recv_key.zeroize();
        self.retired = true;
    }

    /// Seal one record in strict local sequence order. The clear header is
    /// authenticated as associated data. The nonce is four zero bytes followed
    /// by the little-endian sequence.
    pub fn seal(&mut self, record: &Record) -> Result<Vec<u8>, Error> {
        if self.retired {
            return Err(Error::Unavailable);
        }
        if !allowed(self.role, self.request.file.direction, record) {
            return Err(Error::Denied);
        }
        let body_len = payload_len(record, &self.request)?;
        let seq = match self.sent.checked_add(1) {
            Some(seq) => seq,
            None => {
                self.retire();
                return Err(Error::Stale);
            }
        };
        let mut record_bytes = Vec::with_capacity(HEADER + body_len + TAG);
        record_bytes.extend_from_slice(MAGIC);
        record_bytes.extend_from_slice(&[
            VERSION,
            self.request.file.direction as u8,
            self.role as u8,
            0,
        ]);
        record_bytes.extend_from_slice(&self.generation.to_le_bytes());
        record_bytes.extend_from_slice(&self.id);
        record_bytes.extend_from_slice(&seq.to_le_bytes());
        encode_payload_into(record, &mut record_bytes);
        let (header, body) = record_bytes.split_at_mut(HEADER);
        let cipher = ChaCha20Poly1305::new((&*self.send_key).into());
        let nonce = nonce(seq);
        let tag = match cipher.encrypt_in_place_detached((&nonce).into(), header, body) {
            Ok(tag) => tag,
            Err(_) => {
                body.zeroize();
                self.retire();
                return Err(Error::Invalid);
            }
        };
        record_bytes.extend_from_slice(&tag);
        self.sent = seq;
        Ok(record_bytes)
    }

    /// Authenticate one exact next record. Any failed record permanently
    /// poisons the route so tampering, gaps and replays cannot be retried.
    pub fn open(&mut self, bytes: &[u8]) -> Result<Record, Error> {
        if self.retired {
            return Err(Error::Unavailable);
        }
        match self.open_inner(bytes) {
            Ok(record) => Ok(record),
            Err(error) => {
                self.retire();
                Err(error)
            }
        }
    }

    fn open_inner(&mut self, bytes: &[u8]) -> Result<Record, Error> {
        if bytes.len() < HEADER + TAG + 1 || bytes.len() > HEADER + MAX_PAYLOAD + TAG {
            return Err(Error::Invalid);
        }
        let (header, body) = bytes.split_at(HEADER);
        let sender = self.role.peer();
        if &header[..4] != MAGIC
            || header[4..8] != [VERSION, self.request.file.direction as u8, sender as u8, 0]
            || header[8..16] != self.generation.to_le_bytes()
            || header[16..32] != self.id
        {
            return Err(Error::Stale);
        }
        let seq = u64::from_le_bytes(header[32..40].try_into().unwrap());
        let expected = self.received.checked_add(1).ok_or(Error::Stale)?;
        if seq != expected {
            return Err(Error::Stale);
        }
        let (ciphertext, tag) = body.split_at(body.len() - TAG);
        let mut plaintext = Zeroizing::new(ciphertext.to_vec());
        let cipher = ChaCha20Poly1305::new((&*self.recv_key).into());
        let nonce = nonce(seq);
        cipher
            .decrypt_in_place_detached((&nonce).into(), header, &mut plaintext[..], tag.into())
            .map_err(|_| Error::Invalid)?;
        let record = decode_payload_owned(plaintext, &self.request)?;
        if !allowed(sender, self.request.file.direction, &record) {
            return Err(Error::Denied);
        }
        self.received = seq;
        Ok(record)
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.send_key.zeroize();
        self.recv_key.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: &str = "local-test-attachment";
    const ID: [u8; 16] = [1; 16];
    const GENERATION: u64 = 3;
    const CHALLENGE: [u8; 16] = [4; 16];
    const SECRET: u8 = 9;
    const DIGEST: [u8; 32] = [0x5a; 32];

    fn file(direction: Direction) -> File {
        File {
            direction,
            share: 11,
            source: 12,
            version: 13,
            destination: 14,
            size: 100,
            sha256: DIGEST,
        }
    }

    fn request(direction: Direction) -> Request {
        Request {
            challenge: CHALLENGE,
            file: file(direction),
            offset: 0,
        }
    }

    fn invite_with(
        secret: u8,
        id: [u8; 16],
        attachment: &str,
        generation: u64,
        request: Request,
    ) -> (Channel, Invitation) {
        let mut key = [secret; 32];
        let pair = Channel::pair(&mut key, id, attachment, generation, request).unwrap();
        assert_eq!(key, [0; 32]);
        pair
    }

    fn invite(direction: Direction) -> (Channel, Invitation) {
        invite_with(SECRET, ID, OWNER, GENERATION, request(direction))
    }

    fn peers_with(
        secret: u8,
        id: [u8; 16],
        attachment: &str,
        generation: u64,
        request: Request,
    ) -> (Channel, Channel) {
        let (host, invitation) = invite_with(secret, id, attachment, generation, request);
        let client = invitation.accept(attachment, generation, request).unwrap();
        (host, client)
    }

    fn peers(direction: Direction) -> (Channel, Channel) {
        peers_with(SECRET, ID, OWNER, GENERATION, request(direction))
    }

    fn error<T>(result: Result<T, Error>) -> Error {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(error) => error,
        }
    }

    fn assert_data(record: Record, expected_offset: u64, expected: &[u8]) {
        match record {
            Record::Data { offset, bytes } => {
                assert_eq!(offset, expected_offset);
                assert_eq!(&bytes[..], expected);
            }
            _ => panic!("expected data record"),
        }
    }

    #[test]
    fn file_request_bounds_and_record_constructor() {
        for direction in [Direction::Download, Direction::Upload] {
            let file = file(direction);
            file.validate().unwrap();
            request(direction).validate().unwrap();

            for invalid in [
                File { share: 0, ..file },
                File { source: 0, ..file },
                File { version: 0, ..file },
                File {
                    destination: 0,
                    ..file
                },
            ] {
                assert_eq!(error(invalid.validate()), Error::Invalid);
            }
            File {
                size: MAX_SIZE,
                ..file
            }
            .validate()
            .unwrap();
            assert_eq!(
                error(
                    File {
                        size: MAX_SIZE + 1,
                        ..file
                    }
                    .validate()
                ),
                Error::Invalid
            );

            let req = request(direction);
            assert_eq!(
                error(
                    Request {
                        challenge: [0; 16],
                        ..req
                    }
                    .validate()
                ),
                Error::Invalid
            );
            assert_eq!(
                error(
                    Request {
                        offset: req.file.size + 1,
                        ..req
                    }
                    .validate()
                ),
                Error::Invalid
            );
            Request {
                offset: req.file.size,
                ..req
            }
            .validate()
            .unwrap();
            assert_eq!(
                error(
                    Request {
                        file: File {
                            share: 0,
                            ..req.file
                        },
                        ..req
                    }
                    .validate()
                ),
                Error::Invalid
            );
        }

        for length in [0usize, MAX_CHUNK + 1] {
            assert_eq!(error(Record::data(0, &vec![1; length])), Error::Invalid);
        }
        let max = vec![7u8; MAX_CHUNK];
        let record = Record::data(5, &max).unwrap();
        assert_data(record, 5, &max);
    }

    #[test]
    fn invitation_binds_attachment_generation_and_all_request_fields() {
        for direction in [Direction::Download, Direction::Upload] {
            let (host, invitation) = invite(direction);
            let client = invitation
                .accept(OWNER, GENERATION, request(direction))
                .unwrap();
            assert_eq!(host.id, ID);
            assert_eq!(client.id, ID);
            assert_eq!(host.generation, GENERATION);
            assert_eq!(client.generation, GENERATION);

            let base = request(direction);
            for (token, generation, changed) in [
                ("different", GENERATION, base),
                (OWNER, GENERATION + 1, base),
                (
                    OWNER,
                    GENERATION,
                    Request {
                        challenge: [2; 16],
                        ..base
                    },
                ),
                (
                    OWNER,
                    GENERATION,
                    Request {
                        file: File {
                            direction: match direction {
                                Direction::Download => Direction::Upload,
                                Direction::Upload => Direction::Download,
                            },
                            ..base.file
                        },
                        ..base
                    },
                ),
                (
                    OWNER,
                    GENERATION,
                    Request {
                        file: File {
                            share: base.file.share + 1,
                            ..base.file
                        },
                        ..base
                    },
                ),
                (
                    OWNER,
                    GENERATION,
                    Request {
                        file: File {
                            source: base.file.source + 1,
                            ..base.file
                        },
                        ..base
                    },
                ),
                (
                    OWNER,
                    GENERATION,
                    Request {
                        file: File {
                            version: base.file.version + 1,
                            ..base.file
                        },
                        ..base
                    },
                ),
                (
                    OWNER,
                    GENERATION,
                    Request {
                        file: File {
                            destination: base.file.destination + 1,
                            ..base.file
                        },
                        ..base
                    },
                ),
                (
                    OWNER,
                    GENERATION,
                    Request {
                        file: File {
                            size: base.file.size + 1,
                            ..base.file
                        },
                        ..base
                    },
                ),
                (
                    OWNER,
                    GENERATION,
                    Request {
                        file: File {
                            sha256: [0x5b; 32],
                            ..base.file
                        },
                        ..base
                    },
                ),
                (
                    OWNER,
                    GENERATION,
                    Request {
                        offset: base.offset + 1,
                        ..base
                    },
                ),
            ] {
                assert_eq!(
                    error(invite(direction).1.accept(token, generation, changed)),
                    Error::Stale
                );
            }

            assert_eq!(
                error(invite(direction).1.accept("", GENERATION, base)),
                Error::Invalid
            );
            let long = "a".repeat(129);
            let max = "a".repeat(128);
            assert_eq!(
                error(invite(direction).1.accept(&long, GENERATION, base)),
                Error::Invalid
            );
            assert_eq!(
                error(invite(direction).1.accept("not a token", GENERATION, base)),
                Error::Invalid
            );
            let (host, invitation) = invite_with(SECRET, ID, &max, GENERATION, base);
            assert!(invitation.accept(&max, GENERATION, base).is_ok());
            assert_eq!(host.sent, 0);
        }

        let long = "a".repeat(129);
        for (secret, id, token, generation, mutated) in [
            (0u8, ID, OWNER, GENERATION, request(Direction::Download)),
            (1, [0; 16], OWNER, GENERATION, request(Direction::Download)),
            (1, ID, "", GENERATION, request(Direction::Download)),
            (
                1,
                ID,
                long.as_str(),
                GENERATION,
                request(Direction::Download),
            ),
            (
                1,
                ID,
                "not a token",
                GENERATION,
                request(Direction::Download),
            ),
            (1, ID, OWNER, 0, request(Direction::Download)),
            (
                1,
                ID,
                OWNER,
                GENERATION,
                Request {
                    challenge: [0; 16],
                    ..request(Direction::Download)
                },
            ),
            (
                1,
                ID,
                OWNER,
                GENERATION,
                Request {
                    offset: 101,
                    ..request(Direction::Download)
                },
            ),
            (
                1,
                ID,
                OWNER,
                GENERATION,
                Request {
                    file: File {
                        share: 0,
                        ..file(Direction::Download)
                    },
                    ..request(Direction::Download)
                },
            ),
        ] {
            let mut key = [secret; 32];
            assert_eq!(
                error(Channel::pair(&mut key, id, token, generation, mutated)),
                Error::Invalid
            );
            assert_eq!(key, [0; 32]);
        }
    }

    #[test]
    fn keys_bind_every_request_field_and_peer_direction() {
        let secret = [17; 32];
        let attachment = attachment_digest(OWNER).unwrap();
        let base_request = request(Direction::Download);
        let base = derive_key(
            &secret,
            ID,
            attachment,
            GENERATION,
            base_request,
            Role::Host,
        );
        assert_ne!(
            *base,
            *derive_key(
                &secret,
                ID,
                attachment,
                GENERATION,
                base_request,
                Role::Client
            )
        );
        for other in [
            derive_key(
                &[18; 32],
                ID,
                attachment,
                GENERATION,
                base_request,
                Role::Host,
            ),
            derive_key(
                &secret,
                [2; 16],
                attachment,
                GENERATION,
                base_request,
                Role::Host,
            ),
            derive_key(
                &secret,
                ID,
                attachment_digest("different").unwrap(),
                GENERATION,
                base_request,
                Role::Host,
            ),
            derive_key(
                &secret,
                ID,
                attachment,
                GENERATION + 1,
                base_request,
                Role::Host,
            ),
            derive_key(
                &secret,
                ID,
                attachment,
                GENERATION,
                Request {
                    challenge: [2; 16],
                    ..base_request
                },
                Role::Host,
            ),
            derive_key(
                &secret,
                ID,
                attachment,
                GENERATION,
                Request {
                    file: File {
                        direction: Direction::Upload,
                        ..base_request.file
                    },
                    ..base_request
                },
                Role::Host,
            ),
            derive_key(
                &secret,
                ID,
                attachment,
                GENERATION,
                Request {
                    file: File {
                        share: 12,
                        ..base_request.file
                    },
                    ..base_request
                },
                Role::Host,
            ),
            derive_key(
                &secret,
                ID,
                attachment,
                GENERATION,
                Request {
                    file: File {
                        source: 13,
                        ..base_request.file
                    },
                    ..base_request
                },
                Role::Host,
            ),
            derive_key(
                &secret,
                ID,
                attachment,
                GENERATION,
                Request {
                    file: File {
                        version: 14,
                        ..base_request.file
                    },
                    ..base_request
                },
                Role::Host,
            ),
            derive_key(
                &secret,
                ID,
                attachment,
                GENERATION,
                Request {
                    file: File {
                        destination: 15,
                        ..base_request.file
                    },
                    ..base_request
                },
                Role::Host,
            ),
            derive_key(
                &secret,
                ID,
                attachment,
                GENERATION,
                Request {
                    file: File {
                        size: 101,
                        ..base_request.file
                    },
                    ..base_request
                },
                Role::Host,
            ),
            derive_key(
                &secret,
                ID,
                attachment,
                GENERATION,
                Request {
                    file: File {
                        sha256: [0x5b; 32],
                        ..base_request.file
                    },
                    ..base_request
                },
                Role::Host,
            ),
            derive_key(
                &secret,
                ID,
                attachment,
                GENERATION,
                Request {
                    offset: 1,
                    ..base_request
                },
                Role::Host,
            ),
        ] {
            assert_ne!(*base, *other);
        }
    }

    #[test]
    fn round_trip_both_directions_and_strict_sequences() {
        let bytes = b"file chunk marker";
        let digest = [0x77; 32];

        let (mut host, mut client) = peers(Direction::Download);
        let data = host.seal(&Record::data(0, bytes).unwrap()).unwrap();
        assert_eq!(data.len(), HEADER + DATA_HEADER + bytes.len() + TAG);
        assert_eq!(&data[..4], b"RWFT");
        assert_eq!(&data[4..8], &[1, 1, 1, 0]);
        assert_eq!(&data[8..16], &GENERATION.to_le_bytes());
        assert_eq!(&data[16..32], &ID);
        assert_eq!(&data[32..40], &1u64.to_le_bytes());
        assert_eq!(host.sent, 1);
        assert_eq!(host.received, 0);
        assert_data(client.open(&data).unwrap(), 0, bytes);
        assert_eq!(client.received, 1);
        assert_eq!(client.sent, 0);

        let ack = client.seal(&Record::Ack { offset: 16 }).unwrap();
        assert_eq!(&ack[4..8], &[1, 1, 2, 0]);
        assert_eq!(&ack[32..40], &1u64.to_le_bytes());
        match host.open(&ack).unwrap() {
            Record::Ack { offset } => assert_eq!(offset, 16),
            _ => panic!("expected ack"),
        }
        assert_eq!(host.received, 1);

        let finish = client.seal(&Record::Finish { sha256: digest }).unwrap();
        assert_eq!(&finish[4..8], &[1, 1, 2, 0]);
        assert_eq!(&finish[32..40], &2u64.to_le_bytes());
        match host.open(&finish).unwrap() {
            Record::Finish { sha256 } => assert_eq!(sha256, digest),
            _ => panic!("expected finish"),
        }
        assert_eq!(client.sent, 2);
        assert_eq!(host.received, 2);

        let commit = host.seal(&Record::Commit { sha256: digest }).unwrap();
        assert_eq!(&commit[4..8], &[1, 1, 1, 0]);
        assert_eq!(&commit[32..40], &2u64.to_le_bytes());
        match client.open(&commit).unwrap() {
            Record::Commit { sha256 } => assert_eq!(sha256, digest),
            _ => panic!("expected commit"),
        }
        assert_eq!(host.sent, 2);
        assert_eq!(client.received, 2);

        // The codec keeps no offset progression state: repeated offsets are
        // accepted as long as the bounded request and sequence stay valid.
        let repeat = host.seal(&Record::data(0, bytes).unwrap()).unwrap();
        assert_eq!(&repeat[32..40], &3u64.to_le_bytes());
        assert_data(client.open(&repeat).unwrap(), 0, bytes);

        let upload_bytes = b"upload chunk marker";
        let upload_digest = [0x88; 32];
        let (mut host, mut client) = peers(Direction::Upload);
        let data = client
            .seal(&Record::data(0, upload_bytes).unwrap())
            .unwrap();
        assert_eq!(&data[4..8], &[1, 2, 2, 0]);
        assert_eq!(&data[32..40], &1u64.to_le_bytes());
        assert_data(host.open(&data).unwrap(), 0, upload_bytes);
        assert_eq!(host.received, 1);
        assert_eq!(client.sent, 1);

        let ack = host.seal(&Record::Ack { offset: 19 }).unwrap();
        assert_eq!(&ack[4..8], &[1, 2, 1, 0]);
        assert_eq!(&ack[32..40], &1u64.to_le_bytes());
        match client.open(&ack).unwrap() {
            Record::Ack { offset } => assert_eq!(offset, 19),
            _ => panic!("expected ack"),
        }
        let finish = client
            .seal(&Record::Finish {
                sha256: upload_digest,
            })
            .unwrap();
        assert_eq!(&finish[32..40], &2u64.to_le_bytes());
        match host.open(&finish).unwrap() {
            Record::Finish { sha256 } => assert_eq!(sha256, upload_digest),
            _ => panic!("expected finish"),
        }
        let commit = host
            .seal(&Record::Commit {
                sha256: upload_digest,
            })
            .unwrap();
        assert_eq!(&commit[32..40], &2u64.to_le_bytes());
        match client.open(&commit).unwrap() {
            Record::Commit { sha256 } => assert_eq!(sha256, upload_digest),
            _ => panic!("expected commit"),
        }
    }

    #[test]
    fn roles_deny_wrong_sender_and_record_kind() {
        let records = [
            (Record::data(0, &[1, 2, 3]).unwrap(), "data"),
            (Record::Ack { offset: 0 }, "ack"),
            (Record::Finish { sha256: DIGEST }, "finish"),
            (Record::Commit { sha256: DIGEST }, "commit"),
            (
                Record::PublicationFailed { sha256: DIGEST },
                "publication failed",
            ),
        ];
        for direction in [Direction::Download, Direction::Upload] {
            for (kind_index, (record, _)) in records.iter().enumerate() {
                let (host_ok, client_ok) = match direction {
                    Direction::Download => {
                        (matches!(kind_index, 0 | 3), matches!(kind_index, 1 | 2))
                    }
                    Direction::Upload => {
                        (matches!(kind_index, 1 | 3 | 4), matches!(kind_index, 0 | 2))
                    }
                };
                let (mut host, _) = peers(direction);
                let result = host.seal(record);
                if host_ok {
                    assert!(result.is_ok());
                    assert_eq!(host.sent, 1);
                } else {
                    assert_eq!(error(result), Error::Denied);
                    assert_eq!(host.sent, 0);
                    assert!(!host.retired);
                }
                let (_, mut client) = peers(direction);
                let result = client.seal(record);
                if client_ok {
                    assert!(result.is_ok());
                    assert_eq!(client.sent, 1);
                } else {
                    assert_eq!(error(result), Error::Denied);
                    assert_eq!(client.sent, 0);
                    assert!(!client.retired);
                }
            }
        }
    }

    #[test]
    fn bounds_exact_lengths_and_no_cleartext() {
        let base = Request {
            offset: 4,
            file: File {
                size: 10,
                sha256: [0xab; 32],
                ..file(Direction::Download)
            },
            ..request(Direction::Download)
        };
        let (mut host, mut client) = peers_with(SECRET, ID, OWNER, GENERATION, base);
        for invalid in [
            Record::Data {
                offset: 4,
                bytes: Zeroizing::new(Vec::new()),
            },
            Record::Data {
                offset: 4,
                bytes: Zeroizing::new(vec![1; MAX_CHUNK + 1]),
            },
            Record::data(3, &[1]).unwrap(),
            Record::data(9, &[1, 2]).unwrap(),
            Record::data(u64::MAX, &[1]).unwrap(),
        ] {
            assert_eq!(error(host.seal(&invalid)), Error::Invalid);
            assert_eq!(host.sent, 0);
            assert!(!host.retired);
        }
        let valid = host.seal(&Record::data(9, &[1]).unwrap()).unwrap();
        assert_eq!(&valid[32..40], &1u64.to_le_bytes());
        assert_data(client.open(&valid).unwrap(), 9, &[1]);

        for invalid in [Record::Ack { offset: 3 }, Record::Ack { offset: 11 }] {
            let (_, mut client) = peers_with(SECRET, ID, OWNER, GENERATION, base);
            assert_eq!(error(client.seal(&invalid)), Error::Invalid);
            assert_eq!(client.sent, 0);
        }
        for offset in [4, 10] {
            let (_, mut client) = peers_with(SECRET, ID, OWNER, GENERATION, base);
            assert!(client.seal(&Record::Ack { offset }).is_ok());
        }

        let (mut host, mut client) = peers(Direction::Download);
        let marker = b"super-secret-file-content-marker";
        let data = host.seal(&Record::data(0, marker).unwrap()).unwrap();
        assert!(!data.windows(marker.len()).any(|w| w == marker));
        assert!(!data[..HEADER].windows(32).any(|w| w == DIGEST));
        assert_data(client.open(&data).unwrap(), 0, marker);

        // Digests may differ from the request digest; the application layer
        // performs the comparison.
        let other_digest = [0xcd; 32];
        assert_ne!(other_digest, DIGEST);
        let finish = client
            .seal(&Record::Finish {
                sha256: other_digest,
            })
            .unwrap();
        assert!(
            !finish
                .windows(other_digest.len())
                .any(|w| w == other_digest)
        );
        match host.open(&finish).unwrap() {
            Record::Finish { sha256 } => assert_eq!(sha256, other_digest),
            _ => panic!("expected finish"),
        }
        let commit = host
            .seal(&Record::Commit {
                sha256: other_digest,
            })
            .unwrap();
        assert!(
            !commit
                .windows(other_digest.len())
                .any(|w| w == other_digest)
        );
        match client.open(&commit).unwrap() {
            Record::Commit { sha256 } => assert_eq!(sha256, other_digest),
            _ => panic!("expected commit"),
        }

        let (mut host, mut client) = peers_with(
            SECRET,
            ID,
            OWNER,
            GENERATION,
            Request {
                file: File {
                    size: MAX_SIZE,
                    ..file(Direction::Download)
                },
                ..request(Direction::Download)
            },
        );
        let max = vec![0x33; MAX_CHUNK];
        let record = host.seal(&Record::data(0, &max).unwrap()).unwrap();
        assert_eq!(record.len(), HEADER + DATA_HEADER + MAX_CHUNK + TAG);
        assert_data(client.open(&record).unwrap(), 0, &max);
    }

    #[test]
    fn independent_crypto_and_header_layout() {
        use ring::{aead, digest, hmac};

        let (mut host, _) = peers(Direction::Download);
        let record = host.seal(&Record::data(0, b"file-data").unwrap()).unwrap();
        assert_eq!(record.len(), HEADER + DATA_HEADER + 9 + TAG);
        assert_eq!(&record[..4], b"RWFT");
        assert_eq!(&record[4..8], &[1, 1, 1, 0]);
        assert_eq!(&record[8..16], &GENERATION.to_le_bytes());
        assert_eq!(&record[16..32], &ID);
        assert_eq!(&record[32..40], &1u64.to_le_bytes());

        let req = request(Direction::Download);
        let mut context = record[..32].to_vec();
        context.extend_from_slice(digest::digest(&digest::SHA256, OWNER.as_bytes()).as_ref());
        context.extend_from_slice(&req.challenge);
        context.extend_from_slice(&req.file.share.to_le_bytes());
        context.extend_from_slice(&req.file.source.to_le_bytes());
        context.extend_from_slice(&req.file.version.to_le_bytes());
        context.extend_from_slice(&req.file.destination.to_le_bytes());
        context.extend_from_slice(&req.file.size.to_le_bytes());
        context.extend_from_slice(&req.file.sha256);
        context.extend_from_slice(&req.offset.to_le_bytes());
        let material = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &[SECRET; 32]), &context);
        let key = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, material.as_ref()).unwrap();
        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[4..].copy_from_slice(&1u64.to_le_bytes());
        let mut encrypted = record[HEADER..].to_vec();
        let plain = aead::LessSafeKey::new(key)
            .open_in_place(
                aead::Nonce::assume_unique_for_key(nonce_bytes),
                aead::Aad::from(&record[..HEADER]),
                &mut encrypted,
            )
            .unwrap();
        let mut expected = vec![KIND_DATA];
        expected.extend_from_slice(&0u64.to_le_bytes());
        expected.extend_from_slice(b"file-data");
        assert_eq!(plain, &expected[..]);
    }

    #[test]
    fn corruption_length_gap_replay_and_reflection_poison_channel() {
        for direction in [Direction::Download, Direction::Upload] {
            let sender_is_host = direction == Direction::Download;
            for index in 0..(HEADER + DATA_HEADER + 4 + TAG) {
                let (mut host, mut client) = peers(direction);
                let record = if sender_is_host {
                    host.seal(&Record::data(0, b"abcd").unwrap()).unwrap()
                } else {
                    client.seal(&Record::data(0, b"abcd").unwrap()).unwrap()
                };
                assert_eq!(record.len(), HEADER + DATA_HEADER + 4 + TAG);
                let mut bad = record.clone();
                bad[index] ^= 0x80;
                let receiver = if sender_is_host {
                    &mut client
                } else {
                    &mut host
                };
                assert!(matches!(
                    error(receiver.open(&bad)),
                    Error::Invalid | Error::Stale
                ));
                assert!(receiver.retired);
                assert_eq!(*receiver.send_key, [0; 32]);
                assert_eq!(*receiver.recv_key, [0; 32]);
                assert_eq!(error(receiver.open(&record)), Error::Unavailable);
                assert_eq!(
                    error(receiver.seal(&Record::Ack { offset: 4 })),
                    Error::Unavailable
                );
            }
        }

        for truncate in [0usize, 1, HEADER - 1, HEADER, HEADER + TAG] {
            let (mut host, mut client) = peers(Direction::Download);
            let record = host.seal(&Record::data(0, b"abcd").unwrap()).unwrap();
            assert_eq!(error(client.open(&record[..truncate])), Error::Invalid);
            assert!(client.retired);
            assert_eq!(error(client.open(&record)), Error::Unavailable);
        }

        // Overlong records and appended bytes fail closed and poison.
        let (mut host, mut client) = peers(Direction::Download);
        let record = host.seal(&Record::data(0, b"abcd").unwrap()).unwrap();
        let mut longer = record.clone();
        longer.push(0);
        assert_eq!(error(client.open(&longer)), Error::Invalid);
        assert!(client.retired);
        let (mut host, mut client) = peers(Direction::Download);
        let record = host.seal(&Record::data(0, b"abcd").unwrap()).unwrap();
        assert_eq!(
            error(client.open(&vec![0; HEADER + MAX_PAYLOAD + TAG + 1])),
            Error::Invalid
        );
        assert_eq!(error(client.open(&record)), Error::Unavailable);

        // A gap (second record before first) is rejected and poisons.
        let (mut host, mut client) = peers(Direction::Download);
        let first = host.seal(&Record::data(0, b"aa").unwrap()).unwrap();
        let second = host.seal(&Record::data(2, b"bb").unwrap()).unwrap();
        assert_eq!(error(client.open(&second)), Error::Stale);
        assert!(client.retired);
        assert_eq!(error(client.open(&first)), Error::Unavailable);

        // Replay after an authenticated record is rejected and poisons.
        let (mut host, mut client) = peers(Direction::Download);
        let first = host.seal(&Record::data(0, b"aa").unwrap()).unwrap();
        let second = host.seal(&Record::data(2, b"bb").unwrap()).unwrap();
        client.open(&first).unwrap();
        assert_eq!(error(client.open(&first)), Error::Stale);
        assert!(client.retired);
        assert_eq!(error(client.open(&second)), Error::Unavailable);

        // Reflection, cross-direction replay and old keys fail closed.
        let (mut host, _) = peers(Direction::Download);
        let data = host.seal(&Record::data(0, b"aa").unwrap()).unwrap();
        assert_eq!(error(host.open(&data)), Error::Stale);
        assert!(host.retired);
        let (mut host, mut client) = peers(Direction::Download);
        let ack = client.seal(&Record::Ack { offset: 0 }).unwrap();
        assert_eq!(error(client.open(&ack)), Error::Stale);
        assert!(client.retired);
        let (_, mut upload_client) = peers(Direction::Upload);
        assert_eq!(error(upload_client.open(&data)), Error::Stale);
        assert!(upload_client.retired);
        let (_, mut fresh_client) = peers_with(
            SECRET + 1,
            ID,
            OWNER,
            GENERATION,
            request(Direction::Download),
        );
        assert_eq!(error(fresh_client.open(&data)), Error::Invalid);
        assert!(fresh_client.retired);
        match host.open(&ack).unwrap() {
            Record::Ack { offset } => assert_eq!(offset, 0),
            _ => panic!("expected ack"),
        }
    }

    #[test]
    fn malformed_authenticated_payloads_and_unauthorized_kinds_fail_closed() {
        fn raw_seal(channel: &mut Channel, payload: &[u8]) -> Vec<u8> {
            let seq = channel.sent + 1;
            let mut header = [0u8; HEADER];
            header[..4].copy_from_slice(MAGIC);
            header[4..8].copy_from_slice(&[
                VERSION,
                channel.request.file.direction as u8,
                channel.role as u8,
                0,
            ]);
            header[8..16].copy_from_slice(&channel.generation.to_le_bytes());
            header[16..32].copy_from_slice(&channel.id);
            header[32..40].copy_from_slice(&seq.to_le_bytes());
            let mut data = Zeroizing::new(payload.to_vec());
            let nonce = nonce(seq);
            let cipher = ChaCha20Poly1305::new((&*channel.send_key).into());
            let tag = cipher
                .encrypt_in_place_detached((&nonce).into(), &header, &mut data[..])
                .unwrap();
            channel.sent = seq;
            let mut record = Vec::new();
            record.extend_from_slice(&header);
            record.extend_from_slice(&data[..]);
            record.extend_from_slice(&tag);
            record
        }

        let base = Request {
            offset: 4,
            file: File {
                size: 10,
                ..file(Direction::Download)
            },
            ..request(Direction::Download)
        };
        let cases: Vec<(Vec<u8>, Error)> = vec![
            (Vec::new(), Error::Invalid),
            (vec![0], Error::Invalid),
            (vec![5], Error::Invalid),
            (vec![255; 9], Error::Invalid),
            ({ [vec![KIND_ACK], vec![0; 7]].concat() }, Error::Invalid),
            ({ [vec![KIND_ACK], vec![0; 9]].concat() }, Error::Invalid),
            (
                { [vec![KIND_ACK], 3u64.to_le_bytes().to_vec()].concat() },
                Error::Invalid,
            ),
            (
                { [vec![KIND_ACK], 11u64.to_le_bytes().to_vec()].concat() },
                Error::Invalid,
            ),
            (
                { [vec![KIND_DATA], 4u64.to_le_bytes().to_vec()].concat() },
                Error::Invalid,
            ),
            (
                { [vec![KIND_DATA], 3u64.to_le_bytes().to_vec(), vec![1]].concat() },
                Error::Invalid,
            ),
            (
                { [vec![KIND_DATA], 10u64.to_le_bytes().to_vec(), vec![1]].concat() },
                Error::Invalid,
            ),
            (vec![KIND_FINISH; 32], Error::Invalid),
            (vec![KIND_FINISH; 34], Error::Invalid),
            (vec![KIND_COMMIT; 32], Error::Invalid),
            (vec![KIND_COMMIT; 34], Error::Invalid),
            (vec![KIND_PUBLICATION_FAILED; 32], Error::Invalid),
            (vec![KIND_PUBLICATION_FAILED; 34], Error::Invalid),
            (
                { [vec![KIND_ACK], 4u64.to_le_bytes().to_vec()].concat() },
                Error::Denied,
            ),
        ];
        for (payload, expected) in cases {
            let (mut host, mut client) = peers_with(SECRET, ID, OWNER, GENERATION, base);
            let record = raw_seal(&mut host, &payload);
            assert_eq!(error(client.open(&record)), expected);
            assert!(client.retired);
            assert_eq!(
                error(client.open(&raw_seal(&mut host, &payload))),
                Error::Unavailable
            );
        }
    }

    #[test]
    fn sequence_exhaustion_never_wraps() {
        let (mut host, mut client) = peers(Direction::Download);
        host.sent = u64::MAX - 1;
        client.received = u64::MAX - 1;
        let last = host.seal(&Record::data(0, b"aa").unwrap()).unwrap();
        assert_eq!(&last[32..40], &u64::MAX.to_le_bytes());
        assert_eq!(
            error(host.seal(&Record::data(2, b"bb").unwrap())),
            Error::Stale
        );
        assert!(host.retired);
        assert_eq!(*host.send_key, [0; 32]);
        assert_data(client.open(&last).unwrap(), 0, b"aa");
        assert_eq!(client.received, u64::MAX);
        assert_eq!(error(client.open(&last)), Error::Stale);
        assert!(client.retired);
    }
}
