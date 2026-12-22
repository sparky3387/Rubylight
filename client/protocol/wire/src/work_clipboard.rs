//! Private, ordered Work clipboard stream. A local handoff of the invitation
//! exercises the transport contract before there is an authenticated Work
//! control service. Gaming clipboard messages cannot enter this stream.

mod item;
pub use item::{FileEntry, Item, MAX_ITEM_BYTES};

use chacha20poly1305::{ChaCha20Poly1305, KeyInit, aead::AeadInPlace};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const _: fn() = || {
    fn assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}
    assert_zeroize_on_drop::<ChaCha20Poly1305>();
};

const MAGIC: &[u8; 4] = b"RWCB";
const VERSION: u8 = 1;
const HEADER: usize = 44;
const TAG: usize = 16;
pub const MAX_RECORD_BYTES: usize = HEADER + MAX_ITEM_BYTES + TAG;

/// Errors contain neither clipboard contents nor attachment material.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Invalid,
    Denied,
    Stale,
    Unavailable,
    /// The receiving clipboard changed while an item was in flight.
    Conflict,
}

/// Read is workstation to Nightjar. A file offer requires both grants in
/// the same direction. Grants are ceilings for the lifetime of this stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Access {
    pub read: bool,
    pub write: bool,
    pub files_read: bool,
    pub files_write: bool,
}

/// Requested sharing directions on the receiving device. These can only
/// narrow the host's grants. The challenge is fresh for each local binding.
#[derive(Clone, Copy)]
pub struct Request {
    pub challenge: [u8; 16],
    pub directions: Access,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Direction {
    Read = 1,
    Write = 2,
}

impl Direction {
    fn reverse(self) -> Self {
        match self {
            Self::Read => Self::Write,
            Self::Write => Self::Read,
        }
    }

    fn nonce(self, sequence: u64) -> [u8; 12] {
        let mut nonce = [0; 12];
        nonce[..4].copy_from_slice(&[b'R', b'W', b'C', self as u8]);
        nonce[4..].copy_from_slice(&sequence.to_le_bytes());
        nonce
    }
}

impl Access {
    pub fn intersect(self, other: Self) -> Self {
        let read = self.read && other.read;
        let write = self.write && other.write;
        Self {
            read,
            write,
            files_read: read && self.files_read && other.files_read,
            files_write: write && self.files_write && other.files_write,
        }
    }

    fn allows(self, direction: Direction, files: bool) -> bool {
        match direction {
            Direction::Read => self.read && (!files || self.files_read),
            Direction::Write => self.write && (!files || self.files_write),
        }
    }
}

/// One-shot handoff via the authenticated owner attachment only. Neither
/// endpoint can clone, serialize or log the keys through this API.
pub struct Invitation {
    receiver: Channel,
    attachment: [u8; 32],
    request: [u8; 16],
}

impl Invitation {
    pub fn accept(
        self,
        attachment: &str,
        generation: u64,
        request: Request,
    ) -> Result<Channel, Error> {
        if self.receiver.generation != generation
            || self.request != request.challenge
            || self.receiver.access.intersect(request.directions) != self.receiver.access
            || !bool::from(self.attachment.ct_eq(&attachment_digest(attachment)?))
        {
            return Err(Error::Stale);
        }
        Ok(self.receiver)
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

/// Correlate a selected file with the same authenticated record on both
/// endpoints. Clipboard revisions are local counters and never travel.
/// This identifier conveys no authority and carries no file metadata.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct OfferId {
    binding: [u8; 16],
    direction: Direction,
    sequence: u64,
}

/// Retain only the last sequence numbers. Each endpoint owns its counters
/// for the full lifetime of one key. There is deliberately no resume or reset.
pub struct Channel {
    cipher: ChaCha20Poly1305,
    id: [u8; 16],
    generation: u64,
    access: Access,
    outbound: Direction,
    sent: u64,
    received: u64,
    offer: Option<OfferId>,
}

impl Channel {
    /// Called once by the host with fresh random key material per binding.
    /// The key is independent of every gaming, input, video and audio key.
    pub fn pair(
        key: &mut [u8; 32],
        id: [u8; 16],
        attachment: &str,
        generation: u64,
        request: [u8; 16],
        access: Access,
    ) -> Result<(Self, Invitation), Error> {
        let secret = Zeroizing::new(std::mem::take(key));
        if id == [0; 16] || request == [0; 16] || generation == 0 || *secret == [0; 32] {
            return Err(Error::Invalid);
        }
        if !access.read && !access.write {
            return Err(Error::Denied);
        }
        let attachment = attachment_digest(attachment)?;
        let create = |outbound| Self {
            cipher: ChaCha20Poly1305::new((&*secret).into()),
            id,
            generation,
            access,
            outbound,
            sent: 0,
            received: 0,
            offer: None,
        };
        Ok((
            create(Direction::Read),
            Invitation {
                receiver: create(Direction::Write),
                attachment,
                request,
            },
        ))
    }

    /// After sealing or authenticating an item, capture this only if the
    /// local endpoint also accepts the corresponding change.
    pub fn file_offer(&self) -> Option<OfferId> {
        self.offer
    }

    fn remember(&mut self, item: &Item, direction: Direction, sequence: u64) {
        self.offer = matches!(item, Item::Files(_)).then_some(OfferId {
            binding: self.id,
            direction,
            sequence,
        });
    }

    pub fn can_send(&self, files: bool) -> bool {
        self.access.allows(self.outbound, files)
    }

    pub fn can_receive(&self, files: bool) -> bool {
        self.access.allows(self.outbound.reverse(), files)
    }

    /// The clear header is authenticated as associated data. It contains
    /// no item kind, application identifier, member token or filename.
    pub fn seal(&mut self, item: &Item) -> Result<Vec<u8>, Error> {
        if !self.can_send(matches!(item, Item::Files(_))) {
            return Err(Error::Denied);
        }
        let body_len = item.encoded_len()?;
        let seq = self.sent.checked_add(1).ok_or(Error::Stale)?;
        self.sent = seq;
        let mut record = Vec::with_capacity(HEADER + body_len + TAG);
        record.extend_from_slice(MAGIC);
        record.extend_from_slice(&[VERSION, self.outbound as u8, 0, 0]);
        record.extend_from_slice(&self.generation.to_le_bytes());
        record.extend_from_slice(&self.id);
        record.extend_from_slice(&seq.to_le_bytes());
        record.extend_from_slice(&(body_len as u32).to_le_bytes());
        item.encode_into(&mut record);
        let (header, body) = record.split_at_mut(HEADER);
        let nonce = self.outbound.nonce(seq);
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
        self.remember(item, self.outbound, seq);
        Ok(record)
    }

    /// Accept gaps, never replays. Only an authenticated record advances
    /// the receive floor. A denied or failed publication is still consumed.
    pub fn open(&mut self, record: &[u8]) -> Result<Item, Error> {
        let direction = self.outbound.reverse();
        if !self.can_receive(false) {
            return Err(Error::Denied);
        }
        if !(HEADER + TAG + 1..=MAX_RECORD_BYTES).contains(&record.len()) {
            return Err(Error::Invalid);
        }
        let (header, payload) = record.split_at(HEADER);
        if &header[..4] != MAGIC
            || header[4..8] != [VERSION, direction as u8, 0, 0]
            || header[8..16] != self.generation.to_le_bytes()
            || header[16..32] != self.id
        {
            return Err(Error::Stale);
        }
        let seq = u64::from_le_bytes(header[32..40].try_into().unwrap());
        if seq <= self.received {
            return Err(Error::Stale);
        }
        let (body, tag) = payload.split_at(payload.len() - TAG);
        if header[40..44] != (body.len() as u32).to_le_bytes() {
            return Err(Error::Invalid);
        }
        let mut bytes = Zeroizing::new(body.to_vec());
        let nonce = direction.nonce(seq);
        self.cipher
            .decrypt_in_place_detached((&nonce).into(), header, &mut bytes[..], tag.into())
            .map_err(|_| Error::Invalid)?;
        self.received = seq;
        let item = Item::decode_owned(bytes)?;
        if !self.can_receive(matches!(item, Item::Files(_))) {
            return Err(Error::Denied);
        }
        self.remember(&item, direction, seq);
        Ok(item)
    }
}

/// Determine the grants *before* asking the operating system for any data.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Text,
    Image,
    Files,
}

impl Item {
    pub fn format(&self) -> Format {
        match self {
            Self::Text(_) => Format::Text,
            Self::Image { .. } => Format::Image,
            Self::Files(_) => Format::Files,
        }
    }
}

/// A change counter scoped to one pinned clipboard. The adapter must retire
/// the binding on a reset or wrap, even if the contents look the same.
pub type Revision = std::num::NonZeroU64;

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Access = Access {
        read: true,
        write: true,
        files_read: true,
        files_write: true,
    };
    const CONSENT: Request = Request {
        challenge: [4; 16],
        directions: ALL,
    };
    const OWNER: &str = "local-test-attachment";

    fn invite(access: Access, secret: u8) -> (Channel, Invitation) {
        let mut key = [secret; 32];
        let pair = Channel::pair(&mut key, [1; 16], OWNER, 3, CONSENT.challenge, access).unwrap();
        assert_eq!(key, [0; 32]);
        pair
    }

    fn pair(access: Access, secret: u8) -> (Channel, Channel) {
        let (host, invitation) = invite(access, secret);
        (host, invitation.accept(OWNER, 3, CONSENT).unwrap())
    }

    fn text() -> Item {
        Item::Text("clipboard test marker".into())
    }

    #[test]
    fn invitation_is_scoped_to_attachment_generation_and_requested_directions() {
        for (token, generation, request) in [
            ("different", 3, CONSENT),
            (OWNER, 4, CONSENT),
            (
                OWNER,
                3,
                Request {
                    challenge: [2; 16],
                    ..CONSENT
                },
            ),
            (
                OWNER,
                3,
                Request {
                    directions: Access {
                        write: false,
                        ..ALL
                    },
                    ..CONSENT
                },
            ),
        ] {
            assert!(matches!(
                invite(ALL, 8).1.accept(token, generation, request),
                Err(Error::Stale)
            ));
        }
        for (secret, id, token, generation, challenge, access) in [
            (0, 1, OWNER, 3, 4, ALL),
            (1, 0, OWNER, 3, 4, ALL),
            (1, 1, "", 3, 4, ALL),
            (1, 1, OWNER, 0, 4, ALL),
            (1, 1, OWNER, 3, 0, ALL),
            (1, 1, OWNER, 3, 4, Access::default()),
        ] {
            let mut key = [secret; 32];
            assert!(
                Channel::pair(
                    &mut key,
                    [id; 16],
                    token,
                    generation,
                    [challenge; 16],
                    access
                )
                .is_err()
            );
            assert_eq!(key, [0; 32]);
        }
    }

    #[test]
    fn every_record_byte_is_authenticated_before_advancing_receive_counter() {
        let (mut host, mut client) = pair(ALL, 9);
        let record = host.seal(&text()).unwrap();
        assert_eq!(&record[..8], b"RWCB\x01\x01\x00\x00");
        assert_eq!(&record[32..40], &1u64.to_le_bytes());
        assert!(!record.windows(9).any(|w| w == b"clipboard"));
        for i in 0..record.len() {
            let mut bad = record.clone();
            bad[i] ^= 0x80;
            assert!(client.open(&bad).is_err());
            assert!(client.open(&bad[..i]).is_err());
        }
        let mut bad = record.clone();
        bad.push(0);
        assert!(client.open(&bad).is_err());
        assert!(client.open(&vec![0; MAX_RECORD_BYTES + 1]).is_err());
        assert_eq!(client.received, 0);
        assert_eq!(client.open(&record), Ok(text()));
        assert_eq!(client.open(&record), Err(Error::Stale));
    }

    #[test]
    fn gaps_allowed_but_old_key_reflection_reordering_and_sequence_exhaustion_refused() {
        let (mut host, mut client) = pair(ALL, 9);
        let first = host.seal(&text()).unwrap();
        let reply = client.seal(&text()).unwrap();
        assert_ne!(
            &first[HEADER..first.len() - TAG],
            &reply[HEADER..reply.len() - TAG]
        );
        assert_eq!(client.open(&reply), Err(Error::Stale));
        assert_eq!(host.open(&first), Err(Error::Stale));
        assert_eq!(host.open(&reply), Ok(text()));
        let mut fresh = pair(ALL, 10).1;
        assert_eq!(fresh.open(&first), Err(Error::Invalid));
        assert_eq!(client.open(&host.seal(&text()).unwrap()), Ok(text()));
        assert_eq!(client.open(&first), Err(Error::Stale));
        host.sent = u64::MAX - 1;
        assert_eq!(client.open(&host.seal(&text()).unwrap()), Ok(text()));
        assert_eq!(host.seal(&text()), Err(Error::Stale));
    }

    #[test]
    fn authenticated_peer_cannot_use_ungranted_files_or_direction() {
        let access = Access {
            read: true,
            ..Default::default()
        };
        let (mut host, mut client) = pair(access, 5);
        let item = Item::Files(vec![FileEntry {
            share: 1,
            source: 2,
            version: 3,
            size: 0,
            sha256: [1; 32],
            name: "report.txt".into(),
        }]);
        assert_eq!(host.seal(&item), Err(Error::Denied));
        assert_eq!(client.seal(&text()), Err(Error::Denied));
        // Exercise the receiving gate independently of a cooperative sender.
        host.access = ALL;
        let record = host.seal(&item).unwrap();
        assert_eq!(client.open(&record), Err(Error::Denied));
        assert_eq!(client.open(&record), Err(Error::Stale));
        assert_eq!(client.open(&host.seal(&text()).unwrap()), Ok(text()));
    }
}
