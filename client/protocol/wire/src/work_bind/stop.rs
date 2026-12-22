//! Pure bounded codec for paired Work channel stop records (`RWST`).
//! A stop retires one established binding on one connection without carrying
//! content, authority or a public route.

use super::{Context, Error, RESPONSE_LEN, Result, framing::Peer};
use hmac::Mac;
use std::sync::Weak;
use subtle::ConstantTimeEq;

const LEN: usize = 72;
const HEADER: usize = 40;
const MAGIC: &[u8; 4] = b"RWST";
const VERSION: u8 = 1;

/// Single-slot paired Work channels tracked in `Transport::routes` and stopped
/// via `RWST` (`RWBN` kinds `1..=4`, `9`, and `10`). Multi-instance video and
/// `RWFT` file bindings (`RWBN` kinds `5..=8` and `11` [`super::DIRECT_FILE_KIND`])
/// route via `Delivery::Other` instead so concurrent transfers do not collide.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Service {
    Playback = 1,
    Microphone = 2,
    Clipboard = 3,
    Input = 4,
    WebAuthn = 5,
}

impl Service {
    pub(super) fn from_kind(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Playback),
            2 => Some(Self::Microphone),
            3 | super::INTERLEAVED_CLIPBOARD => Some(Self::Clipboard),
            4 => Some(Self::Input),
            super::WEBAUTHN_KIND => Some(Self::WebAuthn),
            _ => None,
        }
    }

    pub(super) const fn rwbn_kind(self, interleaved: bool) -> u8 {
        if interleaved {
            super::INTERLEAVED_CLIPBOARD
        } else {
            match self {
                Self::Playback => 1,
                Self::Microphone => 2,
                Self::Clipboard => 3,
                Self::Input => 4,
                Self::WebAuthn => super::WEBAUTHN_KIND,
            }
        }
    }
}

#[derive(Clone)]
pub struct Route {
    service: Service,
    interleaved: bool,
    generation: u64,
    sequence: u64,
    stream: [u8; 16],
    connection: Weak<()>,
}

impl PartialEq for Route {
    fn eq(&self, other: &Self) -> bool {
        self.service == other.service
            && self.interleaved == other.interleaved
            && self.generation == other.generation
            && self.sequence == other.sequence
            && self.stream == other.stream
            && Weak::ptr_eq(&self.connection, &other.connection)
    }
}

impl Eq for Route {}

fn number(bytes: &[u8], start: usize) -> u64 {
    u64::from_le_bytes(
        bytes[start..start + 8]
            .try_into()
            .expect("fixed stop field"),
    )
}

fn role(sender: Peer) -> u8 {
    match sender {
        Peer::Host => 1,
        Peer::Nightjar => 2,
    }
}

fn live(id: &Weak<()>) -> Result<()> {
    if id.strong_count() == 0 {
        return Err(Error::Stale);
    }
    Ok(())
}

impl Route {
    pub fn service(&self) -> Service {
        self.service
    }

    /// True only for a clipboard route negotiated with RWBN kind 9.
    pub fn interleaved(&self) -> bool {
        self.interleaved
    }

    pub(super) fn sequence(&self) -> u64 {
        self.sequence
    }

    pub(super) fn matches_stream(&self, id: &[u8]) -> bool {
        id.len() == self.stream.len() && bool::from(id.ct_eq(&self.stream[..]))
    }

    pub(super) fn from_reply(id: Weak<()>, reply: &[u8]) -> Result<Self> {
        let reply: &[u8; RESPONSE_LEN] = reply.try_into().map_err(|_| Error::Invalid)?;
        if &reply[..4] != b"RWBN" || reply[4] != VERSION || reply[7] != 1 {
            return Err(Error::Invalid);
        }
        let service = Service::from_kind(reply[5]).ok_or(Error::Invalid)?;
        let generation = number(reply, 8);
        let sequence = number(reply, 16);
        let stream: [u8; 16] = reply[super::BODY..super::BODY + 16]
            .try_into()
            .expect("fixed reply stream id");
        if generation == 0 || sequence == 0 || stream == [0; 16] {
            return Err(Error::Invalid);
        }
        live(&id)?;
        Ok(Self {
            service,
            interleaved: reply[5] == super::INTERLEAVED_CLIPBOARD,
            generation,
            sequence,
            stream,
            connection: id,
        })
    }

    pub(super) fn encode(&self, context: &Context, sender: Peer) -> Result<[u8; LEN]> {
        if self.generation == 0 || self.sequence == 0 || self.stream == [0; 16] {
            return Err(Error::Invalid);
        }
        if self.generation != context.generation {
            return Err(Error::Stale);
        }
        live(&self.connection)?;
        let mut bytes = [0u8; LEN];
        bytes[..4].copy_from_slice(MAGIC);
        bytes[4] = VERSION;
        bytes[5] = self.service.rwbn_kind(self.interleaved);
        bytes[6] = role(sender);
        bytes[8..16].copy_from_slice(&self.generation.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.sequence.to_le_bytes());
        bytes[24..40].copy_from_slice(&self.stream);
        let tag = context
            .mac(5, &bytes[..HEADER], &[])
            .finalize()
            .into_bytes();
        bytes[HEADER..].copy_from_slice(&tag);
        Ok(bytes)
    }

    pub(super) fn decode(
        context: &Context,
        id: Weak<()>,
        sender: Peer,
        bytes: &[u8],
    ) -> Result<Self> {
        let bytes: &[u8; LEN] = bytes.try_into().map_err(|_| Error::Invalid)?;
        if &bytes[..4] != MAGIC || bytes[4] != VERSION || bytes[6] != role(sender) || bytes[7] != 0
        {
            return Err(Error::Invalid);
        }
        let service = Service::from_kind(bytes[5]).ok_or(Error::Invalid)?;
        let generation = number(bytes, 8);
        let sequence = number(bytes, 16);
        let stream: [u8; 16] = bytes[24..40].try_into().expect("fixed stop stream id");
        if generation == 0 || sequence == 0 || stream == [0; 16] {
            return Err(Error::Invalid);
        }
        if generation != context.generation {
            return Err(Error::Stale);
        }
        live(&id)?;
        context
            .mac(5, &bytes[..HEADER], &[])
            .verify_slice(&bytes[HEADER..])
            .map_err(|_| Error::Stale)?;
        Ok(Self {
            service,
            interleaved: bytes[5] == super::INTERLEAVED_CLIPBOARD,
            generation,
            sequence,
            stream,
            connection: id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use zeroize::Zeroizing;

    const GENERATION: u64 = 42;

    fn test_context() -> Context {
        Context {
            token: Zeroizing::new("test_attachment".to_owned()),
            generation: GENERATION,
            sequence: 0,
            exporter: Zeroizing::new([0x42; 32]),
        }
    }

    fn reply(
        service: Service,
        generation: u64,
        sequence: u64,
        stream: [u8; 16],
    ) -> [u8; RESPONSE_LEN] {
        let mut reply = [0u8; RESPONSE_LEN];
        reply[..4].copy_from_slice(b"RWBN");
        reply[4] = VERSION;
        reply[5] = service.rwbn_kind(false);
        reply[7] = 1;
        reply[8..16].copy_from_slice(&generation.to_le_bytes());
        reply[16..24].copy_from_slice(&sequence.to_le_bytes());
        reply[super::super::BODY..super::super::BODY + 16].copy_from_slice(&stream);
        reply
    }

    fn resign(context: &Context, bytes: &mut [u8; LEN]) {
        let tag = context
            .mac(5, &bytes[..HEADER], &[])
            .finalize()
            .into_bytes();
        bytes[HEADER..].copy_from_slice(&tag);
    }

    fn hex(bytes: &[u8]) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for byte in bytes {
            write!(out, "{byte:02x}").unwrap();
        }
        out
    }

    #[test]
    fn fixed_vector_round_trips_and_binds_service_sequence_and_stream() {
        let context = test_context();
        let live = Arc::new(());
        let weak = Arc::downgrade(&live);
        let stream = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ];
        let route = Route::from_reply(
            weak.clone(),
            &reply(Service::Clipboard, GENERATION, 7, stream),
        )
        .unwrap();
        assert_eq!(route.service(), Service::Clipboard);
        assert_eq!(route.sequence(), 7);
        assert!(route.matches_stream(&stream));
        assert!(!route.matches_stream(&stream[..15]));
        let mut changed = stream;
        changed[15] ^= 1;
        assert!(!route.matches_stream(&changed));

        let encoded = route.encode(&context, Peer::Nightjar).unwrap();
        assert_eq!(&encoded[..4], b"RWST");
        assert_eq!(encoded[4], 1);
        assert_eq!(encoded[5], Service::Clipboard as u8);
        assert_eq!(encoded[6], 2);
        assert_eq!(encoded[7], 0);
        assert_eq!(
            hex(&encoded),
            "52575354010302002a00000000000000070000000000000000112233445566778899aabbccddeeff0dc9a1b2df687ae85f246d47f733b8efc8aae69f01137d9c71dedd02d7772246"
        );
        let decoded = Route::decode(&context, weak.clone(), Peer::Nightjar, &encoded).unwrap();
        assert!(decoded == route);
        assert!(decoded.clone() == route);

        let host = route.encode(&context, Peer::Host).unwrap();
        assert_eq!(host[6], 1);
        let decoded = Route::decode(&context, weak, Peer::Host, &host).unwrap();
        assert!(decoded == route);
    }

    #[test]
    fn service_kinds_are_ordered_and_unknown_values_are_rejected() {
        assert!(Service::Playback < Service::Microphone);
        assert!(Service::Microphone < Service::Clipboard);
        assert!(Service::Clipboard < Service::Input);
        assert!(Service::Input < Service::WebAuthn);
        assert_eq!(Service::WebAuthn as u8, 5);
        assert_eq!(Service::from_kind(10), Some(Service::WebAuthn));
        for value in [0, 5, 6, 7, 8, 11, 255] {
            assert_eq!(Service::from_kind(value), None);
        }
    }

    #[test]
    fn from_reply_accepts_only_live_canonical_service_acceptances() {
        let live = Arc::new(());
        let weak = Arc::downgrade(&live);
        let valid = reply(Service::Clipboard, GENERATION, 7, [0x2a; 16]);
        for (kind, service) in [
            (1, Service::Playback),
            (2, Service::Microphone),
            (3, Service::Clipboard),
            (9, Service::Clipboard),
            (4, Service::Input),
            (10, Service::WebAuthn),
        ] {
            let mut acceptance = valid;
            acceptance[5] = kind;
            let route = Route::from_reply(weak.clone(), &acceptance).unwrap();
            assert_eq!(route.service(), service);
            assert_eq!(route.interleaved(), kind == 9);
            assert_eq!(route.sequence(), 7);
            assert!(route.matches_stream(&[0x2a; 16]));
        }
        for len in [0, 1, RESPONSE_LEN - 1, RESPONSE_LEN + 1, 200] {
            assert!(matches!(
                Route::from_reply(weak.clone(), &vec![0u8; len]),
                Err(Error::Invalid)
            ));
        }
        for offset in 0..4 {
            let mut bad = valid;
            bad[offset] ^= 1;
            assert!(matches!(
                Route::from_reply(weak.clone(), &bad),
                Err(Error::Invalid)
            ));
        }
        let mut bad = valid;
        bad[4] = 2;
        assert!(matches!(
            Route::from_reply(weak.clone(), &bad),
            Err(Error::Invalid)
        ));
        for kind in [0, 5, 6, 7, 8, 255] {
            let mut bad = valid;
            bad[5] = kind;
            assert!(matches!(
                Route::from_reply(weak.clone(), &bad),
                Err(Error::Invalid)
            ));
        }
        for status in [0, 2, 3, 255] {
            let mut bad = valid;
            bad[7] = status;
            assert!(matches!(
                Route::from_reply(weak.clone(), &bad),
                Err(Error::Invalid)
            ));
        }
        for range in [8..16, 16..24, super::super::BODY..super::super::BODY + 16] {
            let mut bad = valid;
            bad[range].fill(0);
            assert!(matches!(
                Route::from_reply(weak.clone(), &bad),
                Err(Error::Invalid)
            ));
        }
        let dead = {
            let arc = Arc::new(());
            Arc::downgrade(&arc)
        };
        assert!(matches!(Route::from_reply(dead, &valid), Err(Error::Stale)));
    }

    #[test]
    fn decode_rejects_invalid_lengths_and_canonical_fields() {
        let context = test_context();
        let live = Arc::new(());
        let weak = Arc::downgrade(&live);
        let route = Route::from_reply(weak.clone(), &reply(Service::Input, GENERATION, 5, [9; 16]))
            .unwrap();
        let valid = route.encode(&context, Peer::Nightjar).unwrap();
        for len in [0, 1, 39, 40, 71, 73, 104] {
            let mut bytes = valid.to_vec();
            bytes.resize(len, 0);
            assert!(matches!(
                Route::decode(&context, weak.clone(), Peer::Nightjar, &bytes),
                Err(Error::Invalid)
            ));
        }
        for offset in 0..4 {
            let mut bad = valid;
            bad[offset] ^= 1;
            resign(&context, &mut bad);
            assert!(matches!(
                Route::decode(&context, weak.clone(), Peer::Nightjar, &bad),
                Err(Error::Invalid)
            ));
        }
        let mut bad = valid;
        bad[4] = 2;
        resign(&context, &mut bad);
        assert!(matches!(
            Route::decode(&context, weak.clone(), Peer::Nightjar, &bad),
            Err(Error::Invalid)
        ));
        for kind in [0, 5, 6, 255] {
            let mut bad = valid;
            bad[5] = kind;
            resign(&context, &mut bad);
            assert!(matches!(
                Route::decode(&context, weak.clone(), Peer::Nightjar, &bad),
                Err(Error::Invalid)
            ));
        }
        for sender in [0, 1, 3, 255] {
            let mut bad = valid;
            bad[6] = sender;
            resign(&context, &mut bad);
            assert!(matches!(
                Route::decode(&context, weak.clone(), Peer::Nightjar, &bad),
                Err(Error::Invalid)
            ));
        }
        let mut bad = valid;
        bad[7] = 1;
        resign(&context, &mut bad);
        assert!(matches!(
            Route::decode(&context, weak.clone(), Peer::Nightjar, &bad),
            Err(Error::Invalid)
        ));
        for range in [8..16, 16..24, 24..40] {
            let mut bad = valid;
            bad[range].fill(0);
            resign(&context, &mut bad);
            assert!(matches!(
                Route::decode(&context, weak.clone(), Peer::Nightjar, &bad),
                Err(Error::Invalid)
            ));
        }
        let mut bad = valid;
        bad[8..16].copy_from_slice(&(GENERATION + 1).to_le_bytes());
        resign(&context, &mut bad);
        assert!(matches!(
            Route::decode(&context, weak.clone(), Peer::Nightjar, &bad),
            Err(Error::Stale)
        ));
    }

    #[test]
    fn rejects_wrong_context_direction_tampering_and_retired_connections() {
        let context = test_context();
        let live = Arc::new(());
        let weak = Arc::downgrade(&live);
        let route = Route::from_reply(
            weak.clone(),
            &reply(Service::Playback, GENERATION, 1, [1; 16]),
        )
        .unwrap();
        let record = route.encode(&context, Peer::Host).unwrap();
        assert!(matches!(
            Route::decode(&context, weak.clone(), Peer::Nightjar, &record),
            Err(Error::Invalid)
        ));

        let mut other = test_context();
        other.generation = GENERATION + 1;
        assert!(matches!(
            Route::decode(&other, weak.clone(), Peer::Host, &record),
            Err(Error::Stale)
        ));
        assert!(matches!(
            route.encode(&other, Peer::Host),
            Err(Error::Stale)
        ));

        let mut other = test_context();
        other.exporter[0] ^= 1;
        assert!(matches!(
            Route::decode(&other, weak.clone(), Peer::Host, &record),
            Err(Error::Stale)
        ));

        let mut tampered = record;
        tampered[HEADER] ^= 1;
        assert!(matches!(
            Route::decode(&context, weak.clone(), Peer::Host, &tampered),
            Err(Error::Stale)
        ));

        drop(live);
        assert!(matches!(
            route.encode(&context, Peer::Host),
            Err(Error::Stale)
        ));
        assert!(matches!(
            Route::decode(&context, weak, Peer::Host, &record),
            Err(Error::Stale)
        ));
    }

    #[test]
    fn equality_and_stream_matching_cover_every_field_and_connection_identity() {
        let context = test_context();
        let live = Arc::new(());
        let other_live = Arc::new(());
        let weak = Arc::downgrade(&live);
        let other_weak = Arc::downgrade(&other_live);
        let stream = [7; 16];
        let route = Route::from_reply(
            weak.clone(),
            &reply(Service::Clipboard, GENERATION, 3, stream),
        )
        .unwrap();
        let same = Route::from_reply(
            weak.clone(),
            &reply(Service::Clipboard, GENERATION, 3, stream),
        )
        .unwrap();
        assert!(route == same);
        assert!(route == route.clone());

        let mut changed = stream;
        changed[0] ^= 1;
        assert!(
            route
                != Route::from_reply(weak.clone(), &reply(Service::Input, GENERATION, 3, stream))
                    .unwrap()
        );
        assert!(
            route
                != Route::from_reply(
                    weak.clone(),
                    &reply(Service::Clipboard, GENERATION, 4, stream)
                )
                .unwrap()
        );
        assert!(
            route
                != Route::from_reply(
                    weak.clone(),
                    &reply(Service::Clipboard, GENERATION + 1, 3, stream)
                )
                .unwrap()
        );
        assert!(
            route
                != Route::from_reply(
                    weak.clone(),
                    &reply(Service::Clipboard, GENERATION, 3, changed)
                )
                .unwrap()
        );
        assert!(
            route
                != Route::from_reply(
                    other_weak,
                    &reply(Service::Clipboard, GENERATION, 3, stream)
                )
                .unwrap()
        );

        for len in [0, 1, 15, 17] {
            assert!(!route.matches_stream(&vec![7u8; len]));
        }

        let record = route.encode(&context, Peer::Host).unwrap();
        let decoded = Route::decode(&context, weak.clone(), Peer::Host, &record).unwrap();
        assert!(decoded == route);
        for offset in [5, 16, 24] {
            let mut changed = record;
            changed[offset] ^= 1;
            resign(&context, &mut changed);
            let decoded = Route::decode(&context, weak.clone(), Peer::Host, &changed).unwrap();
            assert!(decoded != route);
        }
    }
}
