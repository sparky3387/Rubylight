//! Private, one-way Work audio stream. Playback and microphone are separate
//! five-millisecond PCM streams with independent keys and no shared counters.

use chacha20poly1305::{ChaCha20Poly1305, KeyInit, aead::AeadInPlace};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const _: fn() = || {
    fn assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}
    assert_zeroize_on_drop::<ChaCha20Poly1305>();
};

const MAGIC: &[u8; 4] = b"RWAU";
const VERSION: u8 = 1;
const HEADER: usize = 40;
const TAG: usize = 16;
const MAX_SAMPLES: usize = 480;

/// Local lifetime of a received block in either direction. Start at the
/// first local observation of the record, never at a peer-supplied time.
pub const BLOCK_EXPIRY: std::time::Duration = std::time::Duration::from_millis(50);

/// One verified pull holds at most 30 ms of process loopback. Each 5 ms
/// block retains its own sequence number, tag and capture time.
pub const MAX_PLAYBACK_BLOCKS: usize = 6;

/// Stream direction on the wire. Playback travels to Nightjar; microphone
/// travels to the worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Direction {
    Playback = 1,
    Microphone = 2,
}

impl Direction {
    /// Sample count in one 5 ms block at 48 kHz. Playback is interleaved
    /// stereo and microphone is mono.
    pub const fn samples(self) -> usize {
        match self {
            Self::Playback => 480,
            Self::Microphone => 240,
        }
    }
}

/// Errors contain neither audio samples nor key or attachment material.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Invalid,
    Denied,
    Stale,
    Unavailable,
    Conflict,
}

/// The receiving endpoint's fresh per-binding challenge and requested stream.
#[derive(Clone, Copy)]
pub struct Request {
    pub challenge: [u8; 16],
    pub direction: Direction,
}

/// One authenticated PCM block. The fixed backing is wiped on drop and the
/// block cannot be cloned, logged or serialized through this API.
pub struct Block {
    backing: [i16; MAX_SAMPLES],
    direction: Direction,
}

impl Block {
    pub fn new(direction: Direction, samples: &[i16]) -> Result<Self, Error> {
        if samples.len() != direction.samples() {
            return Err(Error::Invalid);
        }
        let mut backing = [0; MAX_SAMPLES];
        backing[..samples.len()].copy_from_slice(samples);
        Ok(Self { backing, direction })
    }

    fn from_le(direction: Direction, bytes: &[u8]) -> Option<Self> {
        if bytes.len() != direction.samples() * 2 {
            return None;
        }
        let mut backing = [0; MAX_SAMPLES];
        for (slot, pair) in backing.iter_mut().zip(bytes.as_chunks::<2>().0) {
            *slot = i16::from_le_bytes(*pair);
        }
        Some(Self { backing, direction })
    }

    pub fn samples(&self) -> &[i16] {
        &self.backing[..self.direction.samples()]
    }

    pub fn direction(&self) -> Direction {
        self.direction
    }

    fn wipe(&mut self) {
        self.backing.zeroize();
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        self.wipe();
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

fn derive_key(
    secret: &[u8; 32],
    id: [u8; 16],
    attachment: [u8; 32],
    generation: u64,
    direction: Direction,
    challenge: [u8; 16],
) -> Zeroizing<[u8; 32]> {
    let mut mac =
        <Hmac<Sha256> as Mac>::new_from_slice(secret).expect("HMAC accepts a 32-byte key");
    mac.update(MAGIC);
    mac.update(&[VERSION, direction as u8, 0, 0]);
    mac.update(&generation.to_le_bytes());
    mac.update(&id);
    mac.update(&attachment);
    mac.update(&challenge);
    Zeroizing::new(mac.finalize().into_bytes().into())
}

fn nonce(sequence: u64) -> [u8; 12] {
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(&sequence.to_le_bytes());
    nonce
}

/// One-shot handoff through the authenticated owner attachment only. Neither
/// endpoint can clone, serialize or log the key through this API.
pub struct Invitation {
    receiver: Channel,
    attachment: [u8; 32],
    challenge: [u8; 16],
}

impl Invitation {
    pub fn accept(
        self,
        attachment: &str,
        generation: u64,
        request: Request,
    ) -> Result<Channel, Error> {
        let digest = attachment_digest(attachment)?;
        if self.receiver.generation != generation
            || self.receiver.direction != request.direction
            || self.challenge != request.challenge
            || !bool::from(self.attachment.ct_eq(&digest))
        {
            return Err(Error::Stale);
        }
        Ok(self.receiver)
    }
}

#[derive(Clone, Copy)]
enum Role {
    Host,
    Client,
}

/// Retain only the last sequence number. Each stream owns its key and
/// counters for its full lifetime. There is deliberately no resume or reset.
pub struct Channel {
    cipher: ChaCha20Poly1305,
    id: [u8; 16],
    generation: u64,
    direction: Direction,
    role: Role,
    sent: u64,
    received: u64,
}

impl Channel {
    /// Called once by the host with fresh random key material per binding.
    /// The secret is cleared even when validation fails.
    pub fn pair(
        secret: &mut [u8; 32],
        id: [u8; 16],
        attachment: &str,
        generation: u64,
        request: Request,
    ) -> Result<(Self, Invitation), Error> {
        let secret = Zeroizing::new(std::mem::take(secret));
        if id == [0; 16] || request.challenge == [0; 16] || generation == 0 || *secret == [0; 32] {
            return Err(Error::Invalid);
        }
        let attachment = attachment_digest(attachment)?;
        let key = derive_key(
            &secret,
            id,
            attachment,
            generation,
            request.direction,
            request.challenge,
        );
        let create = |role| Self {
            cipher: ChaCha20Poly1305::new((&*key).into()),
            id,
            generation,
            direction: request.direction,
            role,
            sent: 0,
            received: 0,
        };
        Ok((
            create(Role::Host),
            Invitation {
                receiver: create(Role::Client),
                attachment,
                challenge: request.challenge,
            },
        ))
    }

    pub fn direction(&self) -> Direction {
        self.direction
    }

    fn can_seal(&self) -> bool {
        matches!(
            (self.role, self.direction),
            (Role::Host, Direction::Playback) | (Role::Client, Direction::Microphone)
        )
    }

    fn can_open(&self) -> bool {
        matches!(
            (self.role, self.direction),
            (Role::Host, Direction::Microphone) | (Role::Client, Direction::Playback)
        )
    }

    /// The clear header is authenticated as associated data. The nonce is
    /// four zero bytes followed by the little-endian sequence.
    pub fn seal(&mut self, block: &Block) -> Result<Vec<u8>, Error> {
        if !self.can_seal() || block.direction != self.direction {
            return Err(Error::Denied);
        }
        let seq = self.sent.checked_add(1).ok_or(Error::Stale)?;
        let samples = block.samples();
        let payload_len = samples.len() * 2;
        let mut record = Vec::with_capacity(HEADER + payload_len + TAG);
        record.extend_from_slice(MAGIC);
        record.extend_from_slice(&[VERSION, self.direction as u8, 0, 0]);
        record.extend_from_slice(&self.generation.to_le_bytes());
        record.extend_from_slice(&self.id);
        record.extend_from_slice(&seq.to_le_bytes());
        record.resize(HEADER + payload_len, 0);
        for (&sample, dst) in samples
            .iter()
            .zip(record[HEADER..].as_chunks_mut::<2>().0.iter_mut())
        {
            *dst = sample.to_le_bytes();
        }
        let (header, body) = record.split_at_mut(HEADER);
        let nonce = nonce(seq);
        let tag = match self
            .cipher
            .encrypt_in_place_detached((&nonce).into(), header, body)
        {
            Ok(tag) => tag,
            Err(_) => {
                body.zeroize();
                return Err(Error::Invalid);
            }
        };
        record.extend_from_slice(&tag);
        self.sent = seq;
        Ok(record)
    }

    /// Accept gaps, never replays. Only an authenticated record advances the
    /// receive floor; invalid tags and denied directions leave it unchanged.
    pub fn open(&mut self, record: &[u8]) -> Result<Block, Error> {
        if !self.can_open() {
            return Err(Error::Denied);
        }
        let payload_len = self.direction.samples() * 2;
        let expected = HEADER + payload_len + TAG;
        if record.len() != expected {
            return Err(Error::Invalid);
        }
        let (header, payload) = record.split_at(HEADER);
        if &header[..4] != MAGIC
            || header[4..8] != [VERSION, self.direction as u8, 0, 0]
            || header[8..16] != self.generation.to_le_bytes()
            || header[16..32] != self.id
        {
            return Err(Error::Stale);
        }
        let seq = u64::from_le_bytes(header[32..40].try_into().unwrap());
        if seq <= self.received {
            return Err(Error::Stale);
        }
        let (body, tag) = payload.split_at(payload_len);
        let mut bytes = Zeroizing::new([0u8; MAX_SAMPLES * 2]);
        let plain = &mut bytes[..payload_len];
        plain.copy_from_slice(body);
        let nonce = nonce(seq);
        self.cipher
            .decrypt_in_place_detached((&nonce).into(), header, plain, tag.into())
            .map_err(|_| Error::Invalid)?;
        let block = Block::from_le(self.direction, plain).ok_or(Error::Invalid)?;
        self.received = seq;
        Ok(block)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: &str = "local-test-attachment";
    const ID: [u8; 16] = [1; 16];
    const GENERATION: u64 = 3;
    const CHALLENGE: [u8; 16] = [4; 16];

    fn request(direction: Direction) -> Request {
        Request {
            challenge: CHALLENGE,
            direction,
        }
    }

    fn invite(direction: Direction, secret: u8) -> (Channel, Invitation) {
        let mut key = [secret; 32];
        let pair = Channel::pair(&mut key, ID, OWNER, GENERATION, request(direction)).unwrap();
        assert_eq!(key, [0; 32]);
        pair
    }

    fn pair(direction: Direction, secret: u8) -> (Channel, Channel) {
        let (host, invitation) = invite(direction, secret);
        let client = invitation
            .accept(OWNER, GENERATION, request(direction))
            .unwrap();
        assert_eq!(host.direction(), direction);
        assert_eq!(client.direction(), direction);
        (host, client)
    }

    fn peers(direction: Direction, secret: u8) -> (Channel, Channel) {
        let (host, client) = pair(direction, secret);
        match direction {
            Direction::Playback => (host, client),
            Direction::Microphone => (client, host),
        }
    }

    fn samples(direction: Direction) -> Vec<i16> {
        (0..direction.samples())
            .map(|i| {
                let value = (i as i16).wrapping_mul(137).wrapping_add(i16::MIN / 3);
                if i & 1 == 0 {
                    value
                } else {
                    value.wrapping_neg()
                }
            })
            .collect()
    }

    fn block(direction: Direction) -> Block {
        Block::new(direction, &samples(direction)).unwrap()
    }

    fn error<T>(result: Result<T, Error>) -> Error {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(error) => error,
        }
    }

    #[test]
    fn dimensions_and_block_bounds() {
        assert_eq!(Direction::Playback.samples(), 480);
        assert_eq!(Direction::Microphone.samples(), 240);
        assert_eq!(Direction::Playback, Direction::Playback);
        assert_eq!(Direction::Microphone, Direction::Microphone);
        assert_ne!(Direction::Playback, Direction::Microphone);

        for direction in [Direction::Playback, Direction::Microphone] {
            let values = samples(direction);
            let mut block = Block::new(direction, &values).unwrap();
            assert_eq!(block.direction(), direction);
            assert_eq!(block.samples(), &values[..]);
            let wrong = direction.samples() - 1;
            assert_eq!(
                error(Block::new(direction, &values[..wrong])),
                Error::Invalid
            );
            let mut longer = values.clone();
            longer.push(0);
            assert_eq!(error(Block::new(direction, &longer)), Error::Invalid);
            assert_eq!(error(Block::new(direction, &[])), Error::Invalid);
            block.wipe();
            assert!(block.samples().iter().all(|&sample| sample == 0));
        }
        assert_eq!(
            error(Block::new(Direction::Playback, &[0; 240])),
            Error::Invalid
        );
        assert_eq!(
            error(Block::new(Direction::Microphone, &[0; 480])),
            Error::Invalid
        );
    }

    #[test]
    fn invitation_scope_challenge_and_key_clearing() {
        for direction in [Direction::Playback, Direction::Microphone] {
            let (host, invitation) = invite(direction, 8);
            let client = invitation
                .accept(OWNER, GENERATION, request(direction))
                .unwrap();
            assert_eq!(host.direction(), direction);
            assert_eq!(client.direction(), direction);
            let sender = match direction {
                Direction::Playback => host,
                Direction::Microphone => client,
            };
            let mut sender = sender;
            assert_eq!(
                sender.seal(&block(direction)).unwrap().len(),
                HEADER + direction.samples() * 2 + TAG
            );
        }

        for (token, generation, request) in [
            ("different", GENERATION, request(Direction::Playback)),
            (OWNER, GENERATION + 1, request(Direction::Playback)),
            (
                OWNER,
                GENERATION,
                Request {
                    challenge: [2; 16],
                    direction: Direction::Playback,
                },
            ),
            (OWNER, GENERATION, request(Direction::Microphone)),
        ] {
            assert_eq!(
                error(
                    invite(Direction::Playback, 8)
                        .1
                        .accept(token, generation, request)
                ),
                Error::Stale
            );
        }
        assert_eq!(
            error(invite(Direction::Playback, 8).1.accept(
                "",
                GENERATION,
                request(Direction::Playback)
            )),
            Error::Invalid
        );

        let long = "a".repeat(129);
        let max = "a".repeat(128);
        for (secret, id, token, generation, challenge) in [
            (0, ID, OWNER, GENERATION, CHALLENGE),
            (1, [0; 16], OWNER, GENERATION, CHALLENGE),
            (1, ID, "", GENERATION, CHALLENGE),
            (1, ID, long.as_str(), GENERATION, CHALLENGE),
            (1, ID, "not a token", GENERATION, CHALLENGE),
            (1, ID, OWNER, 0, CHALLENGE),
            (1, ID, OWNER, GENERATION, [0; 16]),
        ] {
            let mut key = [secret; 32];
            let request = Request {
                challenge,
                direction: Direction::Playback,
            };
            assert_eq!(
                error(Channel::pair(&mut key, id, token, generation, request)),
                Error::Invalid
            );
            assert_eq!(key, [0; 32]);
        }
        let mut key = [9; 32];
        assert!(
            Channel::pair(&mut key, ID, &max, GENERATION, request(Direction::Playback)).is_ok()
        );
        assert_eq!(key, [0; 32]);
    }

    #[test]
    fn independent_decoder_recovers_signed_little_endian_pcm() {
        use ring::{aead, digest, hmac};

        for direction in [Direction::Playback, Direction::Microphone] {
            let (mut sender, _) = peers(direction, 9);
            let record = sender.seal(&block(direction)).unwrap();
            let (header, encrypted) = record.split_at(40);
            let mut context = header[..32].to_vec();
            context.extend_from_slice(digest::digest(&digest::SHA256, OWNER.as_bytes()).as_ref());
            context.extend_from_slice(&CHALLENGE);
            let material = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &[9; 32]), &context);
            let key = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, material.as_ref()).unwrap();
            let mut bytes = encrypted.to_vec();
            let plain = aead::LessSafeKey::new(key)
                .open_in_place(
                    aead::Nonce::assume_unique_for_key([0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]),
                    aead::Aad::from(header),
                    &mut bytes,
                )
                .unwrap();
            let expected: Vec<_> = samples(direction)
                .into_iter()
                .flat_map(i16::to_le_bytes)
                .collect();
            assert_eq!(plain, expected);
        }
    }

    #[test]
    fn record_layout_bounds_and_corruption_never_advance() {
        for direction in [Direction::Playback, Direction::Microphone] {
            let (mut sender, mut receiver) = peers(direction, 9);
            let block = block(direction);
            let record = sender.seal(&block).unwrap();
            assert_eq!(&record[..4], b"RWAU");
            assert_eq!(&record[4..8], &[1, direction as u8, 0, 0]);
            assert_eq!(&record[8..16], &GENERATION.to_le_bytes());
            assert_eq!(&record[16..32], &ID);
            assert_eq!(&record[32..40], &1u64.to_le_bytes());
            assert_eq!(record.len(), HEADER + direction.samples() * 2 + TAG);
            assert_eq!(sender.sent, 1);
            assert_eq!(receiver.received, 0);

            for i in 0..record.len() {
                let mut bad = record.clone();
                bad[i] ^= 0x80;
                assert!(matches!(
                    error(receiver.open(&bad)),
                    Error::Invalid | Error::Stale
                ));
                assert_eq!(receiver.received, 0);
                assert_eq!(error(receiver.open(&bad[..i])), Error::Invalid);
                assert_eq!(receiver.received, 0);
            }
            let mut longer = record.clone();
            longer.push(0);
            assert_eq!(error(receiver.open(&longer)), Error::Invalid);
            assert_eq!(error(receiver.open(&[])), Error::Invalid);
            assert_eq!(
                error(receiver.open(&vec![0; HEADER + direction.samples() * 2 + TAG + 1])),
                Error::Invalid
            );
            assert_eq!(receiver.received, 0);

            let opened = receiver.open(&record).unwrap();
            assert_eq!(opened.direction(), direction);
            assert_eq!(opened.samples(), block.samples());
            assert_eq!(receiver.received, 1);
            assert_eq!(error(receiver.open(&record)), Error::Stale);
            assert_eq!(receiver.received, 1);
        }
    }

    #[test]
    fn loss_replay_stale_binding_and_sequence_exhaustion() {
        for direction in [Direction::Playback, Direction::Microphone] {
            let (mut sender, mut receiver) = peers(direction, 11);
            let first = sender.seal(&block(direction)).unwrap();
            let second = sender.seal(&block(direction)).unwrap();
            let third = sender.seal(&block(direction)).unwrap();
            assert_eq!(&second[32..40], &2u64.to_le_bytes());
            assert_eq!(&third[32..40], &3u64.to_le_bytes());
            assert_eq!(
                receiver.open(&second).unwrap().samples(),
                block(direction).samples()
            );
            assert_eq!(receiver.received, 2);
            assert_eq!(error(receiver.open(&first)), Error::Stale);
            assert_eq!(error(receiver.open(&second)), Error::Stale);
            assert_eq!(receiver.received, 2);
            receiver.open(&third).unwrap();
            assert_eq!(receiver.received, 3);

            let (mut other_sender, mut other_receiver) = peers(direction, 12);
            let old = other_sender.seal(&block(direction)).unwrap();
            // The old sequence is rejected before authentication. An unseen
            // sequence must still fail authentication under the other key.
            assert_eq!(error(receiver.open(&old)), Error::Stale);
            let fresh = sender.seal(&block(direction)).unwrap();
            assert_eq!(error(other_receiver.open(&fresh)), Error::Invalid);
            assert_eq!(receiver.received, 3);
            assert_eq!(other_receiver.received, 0);
            let old_opened = other_receiver.open(&old).unwrap();
            assert_eq!(old_opened.samples(), block(direction).samples());
            assert_eq!(other_receiver.received, 1);
            let next = other_sender.seal(&block(direction)).unwrap();
            let mut stale = next.clone();
            stale[8..16].copy_from_slice(&(GENERATION + 1).to_le_bytes());
            assert_eq!(error(other_receiver.open(&stale)), Error::Stale);
            assert_eq!(other_receiver.received, 1);
            let mut wrong_direction = next.clone();
            wrong_direction[5] = match direction {
                Direction::Playback => Direction::Microphone as u8,
                Direction::Microphone => Direction::Playback as u8,
            };
            assert_eq!(error(other_receiver.open(&wrong_direction)), Error::Stale);
            assert_eq!(other_receiver.received, 1);
            let next_opened = other_receiver.open(&next).unwrap();
            assert_eq!(next_opened.samples(), block(direction).samples());
            assert_eq!(other_receiver.received, 2);

            sender.sent = u64::MAX - 1;
            let last = sender.seal(&block(direction)).unwrap();
            assert_eq!(&last[32..40], &u64::MAX.to_le_bytes());
            assert_eq!(error(sender.seal(&block(direction))), Error::Stale);
            assert_eq!(sender.sent, u64::MAX);
            receiver.open(&last).unwrap();
            assert_eq!(receiver.received, u64::MAX);
            assert_eq!(error(receiver.open(&last)), Error::Stale);
            assert_eq!(receiver.received, u64::MAX);
        }
    }

    #[test]
    fn roles_reflection_direction_and_key_separation() {
        for direction in [Direction::Playback, Direction::Microphone] {
            let (mut host, mut client) = pair(direction, 13);
            let block = block(direction);
            let other = match direction {
                Direction::Playback => Block::new(Direction::Microphone, &[1; 240]).unwrap(),
                Direction::Microphone => Block::new(Direction::Playback, &[1; 480]).unwrap(),
            };
            match direction {
                Direction::Playback => {
                    assert_eq!(error(host.open(&[])), Error::Denied);
                    assert_eq!(error(client.seal(&block)), Error::Denied);
                    assert_eq!(client.sent, 0);
                    assert_eq!(error(host.seal(&other)), Error::Denied);
                    assert_eq!(host.sent, 0);
                    let record = host.seal(&block).unwrap();
                    assert_eq!(error(host.open(&record)), Error::Denied);
                    assert_eq!(host.received, 0);
                    client.open(&record).unwrap();
                }
                Direction::Microphone => {
                    assert_eq!(error(host.seal(&block)), Error::Denied);
                    assert_eq!(host.sent, 0);
                    assert_eq!(error(client.open(&[])), Error::Denied);
                    assert_eq!(
                        error(client.seal(&Block::new(Direction::Playback, &[1; 480]).unwrap())),
                        Error::Denied
                    );
                    assert_eq!(client.sent, 0);
                    let record = client.seal(&block).unwrap();
                    assert_eq!(error(client.open(&record)), Error::Denied);
                    assert_eq!(client.received, 0);
                    host.open(&record).unwrap();
                }
            }
        }
        let secret = [17; 32];
        let attachment = attachment_digest(OWNER).unwrap();
        let playback = derive_key(
            &secret,
            ID,
            attachment,
            GENERATION,
            Direction::Playback,
            CHALLENGE,
        );
        let microphone = derive_key(
            &secret,
            ID,
            attachment,
            GENERATION,
            Direction::Microphone,
            CHALLENGE,
        );
        assert_ne!(*playback, *microphone);
        assert_ne!(
            *playback,
            *derive_key(
                &secret,
                [2; 16],
                attachment,
                GENERATION,
                Direction::Playback,
                CHALLENGE
            )
        );
        assert_ne!(
            *playback,
            *derive_key(
                &secret,
                ID,
                attachment_digest("different").unwrap(),
                GENERATION,
                Direction::Playback,
                CHALLENGE
            )
        );
        assert_ne!(
            *playback,
            *derive_key(
                &secret,
                ID,
                attachment,
                GENERATION + 1,
                Direction::Playback,
                CHALLENGE
            )
        );
        assert_ne!(
            *playback,
            *derive_key(
                &secret,
                ID,
                attachment,
                GENERATION,
                Direction::Playback,
                [2; 16]
            )
        );
        let (mut playback_sender, mut playback_receiver) = peers(Direction::Playback, 17);
        let (mut microphone_sender, mut microphone_receiver) = peers(Direction::Microphone, 17);
        let playback_record = playback_sender.seal(&block(Direction::Playback)).unwrap();
        let microphone_record = microphone_sender
            .seal(&block(Direction::Microphone))
            .unwrap();
        assert_eq!(&playback_record[..8], b"RWAU\x01\x01\x00\x00");
        assert_eq!(&microphone_record[..8], b"RWAU\x01\x02\x00\x00");
        assert_eq!(
            error(microphone_receiver.open(&playback_record)),
            Error::Invalid
        );
        assert_eq!(
            error(playback_receiver.open(&microphone_record)),
            Error::Invalid
        );
        assert_eq!(microphone_receiver.received, 0);
        assert_eq!(playback_receiver.received, 0);
        playback_receiver.open(&playback_record).unwrap();
        microphone_receiver.open(&microphone_record).unwrap();
    }
}
