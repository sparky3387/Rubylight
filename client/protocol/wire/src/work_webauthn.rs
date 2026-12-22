//! Bounded, authenticated Work WebAuthn stream (`RWWA` v1).
//!
//! Carries sanitized FIDO2 / WebAuthn CBOR requests, responses, cancellations,
//! and version exchanges between the isolated host child session and the active
//! remote controller over `rubylight-work/1`. Separate host and client keys are
//! derived via HMAC-SHA-256 over the attachment token digest, binding challenge,
//! generation, stream ID, and sender direction. No Windows `HWND`, PID,
//! username, or host path is ever serialized on this wire format.

use chacha20poly1305::{ChaCha20Poly1305, KeyInit, aead::AeadInPlace};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::fmt;
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const _: fn() = || {
    fn assert_zeroize_on_drop<T: ZeroizeOnDrop>() {}
    assert_zeroize_on_drop::<ChaCha20Poly1305>();
};

pub const MAGIC: &[u8; 4] = b"RWWA";
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 40;
pub const TAG_LEN: usize = 16;

/// Strict CBOR payload ceiling per WebAuthn request or response (64 KiB).
pub const MAX_WEBAUTHN_PAYLOAD: usize = 65_536;
/// Maximum UTF-8 byte length of a relying party ID (`rp_id`).
pub const MAX_RP_ID_LEN: usize = 255;
/// Maximum WebAuthn ceremony timeout in milliseconds (120 seconds).
pub const MAX_TIMEOUT_MS: u32 = 120_000;
/// Windows HRESULT `NTE_USER_CANCELLED`, returned on cancellation.
pub const NTE_USER_CANCELLED: u32 = 0x8009_0036;

/// Shortest valid sealed `RWWA` record (`Version` = 40 header + 8 body + 16 tag).
pub const MIN_RECORD_BYTES: usize = HEADER_LEN + 8 + TAG_LEN;
/// Longest valid sealed `RWWA` record (`Request` with max RP ID and 64 KiB CBOR).
pub const MAX_RECORD_BYTES: usize =
    HEADER_LEN + 16 + 4 + 2 + MAX_RP_ID_LEN + 4 + MAX_WEBAUTHN_PAYLOAD + TAG_LEN;

/// Wire sender direction byte in `RWWA` header byte 5.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Direction {
    Host = 1,
    Client = 2,
}

impl Direction {
    pub const fn from_byte(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Host),
            2 => Some(Self::Client),
            _ => None,
        }
    }

    pub const fn peer(self) -> Self {
        match self {
            Self::Host => Self::Client,
            Self::Client => Self::Host,
        }
    }
}

/// Wire record kind byte in `RWWA` header byte 6.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Request = 1,
    Response = 2,
    Cancel = 3,
    Version = 4,
}

impl Kind {
    pub const fn from_byte(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Request),
            2 => Some(Self::Response),
            3 => Some(Self::Cancel),
            4 => Some(Self::Version),
            _ => None,
        }
    }

    pub const fn allowed_from(self, sender: Direction) -> bool {
        match self {
            Self::Request => matches!(sender, Direction::Host),
            Self::Response => matches!(sender, Direction::Client),
            Self::Cancel | Self::Version => true,
        }
    }
}

/// Reason attached to a `Cancel` record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CancelReason {
    UserCancelled = 1,
    GrantRevoked = 2,
    Disconnected = 3,
    Timeout = 4,
    Busy = 5,
    IsolationLost = 6,
}

impl CancelReason {
    pub const fn from_byte(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::UserCancelled),
            2 => Some(Self::GrantRevoked),
            3 => Some(Self::Disconnected),
            4 => Some(Self::Timeout),
            5 => Some(Self::Busy),
            6 => Some(Self::IsolationLost),
            _ => None,
        }
    }
}

/// Errors carry neither CBOR bytes, keys, nor attachment tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Denied,
    Stale,
    Unavailable,
    Conflict,
}

/// Fresh per-binding controller challenge for `RWBN` kind 10 (`Service::WebAuthn`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub challenge: [u8; 16],
}

impl Request {
    pub fn validate(&self) -> Result<(), Error> {
        if self.challenge == [0; 16] {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

/// Validate a relying party identifier (`rp_id`) for wire and UI safety.
///
/// Must be a non-empty RFC 1035 / IDNA ToASCII domain string of at most
/// [`MAX_RP_ID_LEN`] bytes: dot-separated ASCII alphanumeric/hyphen labels of
/// 1..=63 bytes without leading or trailing hyphens (rejecting BiDi/Cf
/// spoofing, homoglyphs, whitespace, controls, and URL/path delimiters).
pub fn validate_rp_id(rp_id: &str) -> Result<(), Error> {
    if rp_id.is_empty()
        || rp_id.len() > MAX_RP_ID_LEN
        || !rp_id.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// One authenticated `RWWA` v1 record. CBOR buffers are zeroized on drop and
/// redacted from `Debug` output.
#[derive(PartialEq, Eq)]
pub enum Record {
    /// Host -> Client: sanitized WebAuthn ceremony request (zero HWND/PID/path).
    Request {
        ceremony_id: [u8; 16],
        rp_id: String,
        timeout_ms: u32,
        cbor: Zeroizing<Vec<u8>>,
    },
    /// Client -> Host: signed WebAuthn CBOR response or Windows HRESULT error.
    Response {
        ceremony_id: [u8; 16],
        status: u32,
        cbor: Zeroizing<Vec<u8>>,
    },
    /// Either peer: cancel an in-flight ceremony immediately.
    Cancel {
        ceremony_id: [u8; 16],
        reason: CancelReason,
    },
    /// Either peer: WebAuthn protocol/API version negotiation.
    Version { api_version: u32, flags: u32 },
}

impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request {
                ceremony_id,
                rp_id,
                timeout_ms,
                cbor,
            } => f
                .debug_struct("Request")
                .field("ceremony_id", ceremony_id)
                .field("rp_id", rp_id)
                .field("timeout_ms", timeout_ms)
                .field("cbor_len", &cbor.len())
                .finish(),
            Self::Response {
                ceremony_id,
                status,
                cbor,
            } => f
                .debug_struct("Response")
                .field("ceremony_id", ceremony_id)
                .field("status", status)
                .field("cbor_len", &cbor.len())
                .finish(),
            Self::Cancel {
                ceremony_id,
                reason,
            } => f
                .debug_struct("Cancel")
                .field("ceremony_id", ceremony_id)
                .field("reason", reason)
                .finish(),
            Self::Version { api_version, flags } => f
                .debug_struct("Version")
                .field("api_version", api_version)
                .field("flags", flags)
                .finish(),
        }
    }
}

impl Record {
    pub fn request(
        ceremony_id: [u8; 16],
        rp_id: impl Into<String>,
        timeout_ms: u32,
        cbor: &[u8],
    ) -> Result<Self, Error> {
        let record = Self::Request {
            ceremony_id,
            rp_id: rp_id.into(),
            timeout_ms,
            cbor: Zeroizing::new(cbor.to_vec()),
        };
        record.validate()?;
        Ok(record)
    }

    pub fn response(ceremony_id: [u8; 16], status: u32, cbor: &[u8]) -> Result<Self, Error> {
        let record = Self::Response {
            ceremony_id,
            status,
            cbor: Zeroizing::new(cbor.to_vec()),
        };
        record.validate()?;
        Ok(record)
    }

    pub fn cancel(ceremony_id: [u8; 16], reason: CancelReason) -> Result<Self, Error> {
        let record = Self::Cancel {
            ceremony_id,
            reason,
        };
        record.validate()?;
        Ok(record)
    }

    pub fn version(api_version: u32) -> Result<Self, Error> {
        let record = Self::Version {
            api_version,
            flags: 0,
        };
        record.validate()?;
        Ok(record)
    }

    pub fn kind(&self) -> Kind {
        match self {
            Self::Request { .. } => Kind::Request,
            Self::Response { .. } => Kind::Response,
            Self::Cancel { .. } => Kind::Cancel,
            Self::Version { .. } => Kind::Version,
        }
    }

    pub fn validate(&self) -> Result<(), Error> {
        match self {
            Self::Request {
                ceremony_id,
                rp_id,
                timeout_ms,
                cbor,
            } => {
                if *ceremony_id == [0; 16]
                    || *timeout_ms == 0
                    || *timeout_ms > MAX_TIMEOUT_MS
                    || cbor.is_empty()
                    || cbor.len() > MAX_WEBAUTHN_PAYLOAD
                {
                    return Err(Error::Invalid);
                }
                validate_rp_id(rp_id)
            }
            Self::Response {
                ceremony_id,
                status,
                cbor,
            } => {
                if *ceremony_id == [0; 16] || cbor.len() > MAX_WEBAUTHN_PAYLOAD {
                    return Err(Error::Invalid);
                }
                if *status == 0 && cbor.is_empty() {
                    return Err(Error::Invalid);
                }
                if *status != 0 && !cbor.is_empty() {
                    return Err(Error::Invalid);
                }
                Ok(())
            }
            Self::Cancel { ceremony_id, .. } => {
                if *ceremony_id == [0; 16] {
                    return Err(Error::Invalid);
                }
                Ok(())
            }
            Self::Version { api_version, flags } => {
                if *api_version == 0 || *flags != 0 {
                    return Err(Error::Invalid);
                }
                Ok(())
            }
        }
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
    challenge: [u8; 16],
    sender: Direction,
) -> Zeroizing<[u8; 32]> {
    let mut mac =
        <Hmac<Sha256> as Mac>::new_from_slice(secret).expect("HMAC accepts a 32-byte key");
    mac.update(MAGIC);
    mac.update(&[VERSION, sender as u8, 0, 0]);
    mac.update(&generation.to_le_bytes());
    mac.update(&id);
    mac.update(&attachment);
    mac.update(&challenge);
    Zeroizing::new(mac.finalize().into_bytes().into())
}

fn nonce(direction: Direction, sequence: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[3] = direction as u8;
    nonce[4..].copy_from_slice(&sequence.to_le_bytes());
    nonce
}

fn payload_len(record: &Record) -> Result<usize, Error> {
    record.validate()?;
    match record {
        Record::Request { rp_id, cbor, .. } => {
            let _ = u16::try_from(rp_id.len()).map_err(|_| Error::Invalid)?;
            let _ = u32::try_from(cbor.len()).map_err(|_| Error::Invalid)?;
            Ok(16 + 4 + 2 + rp_id.len() + 4 + cbor.len())
        }
        Record::Response { cbor, .. } => {
            let _ = u32::try_from(cbor.len()).map_err(|_| Error::Invalid)?;
            Ok(16 + 4 + 4 + cbor.len())
        }
        Record::Cancel { .. } => Ok(17),
        Record::Version { .. } => Ok(8),
    }
}

fn encode_payload_into(record: &Record, out: &mut Vec<u8>) {
    match record {
        Record::Request {
            ceremony_id,
            rp_id,
            timeout_ms,
            cbor,
        } => {
            let rp_bytes = rp_id.as_bytes();
            let rp_len = rp_bytes.len() as u16;
            let cbor_len = cbor.len() as u32;
            out.extend_from_slice(ceremony_id);
            out.extend_from_slice(&timeout_ms.to_le_bytes());
            out.extend_from_slice(&rp_len.to_le_bytes());
            out.extend_from_slice(rp_bytes);
            out.extend_from_slice(&cbor_len.to_le_bytes());
            out.extend_from_slice(cbor);
        }
        Record::Response {
            ceremony_id,
            status,
            cbor,
        } => {
            let cbor_len = cbor.len() as u32;
            out.extend_from_slice(ceremony_id);
            out.extend_from_slice(&status.to_le_bytes());
            out.extend_from_slice(&cbor_len.to_le_bytes());
            out.extend_from_slice(cbor);
        }
        Record::Cancel {
            ceremony_id,
            reason,
        } => {
            out.extend_from_slice(ceremony_id);
            out.push(*reason as u8);
        }
        Record::Version { api_version, flags } => {
            out.extend_from_slice(&api_version.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
        }
    }
}

fn decode_payload_owned(kind: Kind, mut payload: Zeroizing<Vec<u8>>) -> Result<Record, Error> {
    let record = match kind {
        Kind::Request => {
            if payload.len() < 16 + 4 + 2 + 4 {
                return Err(Error::Invalid);
            }
            let ceremony_id: [u8; 16] = payload[0..16].try_into().expect("fixed ceremony id");
            let timeout_ms = u32::from_le_bytes(payload[16..20].try_into().expect("u32"));
            let rp_len = usize::from(u16::from_le_bytes(payload[20..22].try_into().expect("u16")));
            if rp_len == 0 || rp_len > MAX_RP_ID_LEN {
                return Err(Error::Invalid);
            }
            let rp_end = 22usize.checked_add(rp_len).ok_or(Error::Invalid)?;
            let cbor_len_end = rp_end.checked_add(4).ok_or(Error::Invalid)?;
            if payload.len() < cbor_len_end {
                return Err(Error::Invalid);
            }
            let rp_id = std::str::from_utf8(&payload[22..rp_end])
                .map_err(|_| Error::Invalid)?
                .to_owned();
            let cbor_len =
                u32::from_le_bytes(payload[rp_end..cbor_len_end].try_into().expect("u32")) as usize;
            if cbor_len == 0 || cbor_len > MAX_WEBAUTHN_PAYLOAD {
                return Err(Error::Invalid);
            }
            let expected_len = cbor_len_end.checked_add(cbor_len).ok_or(Error::Invalid)?;
            if payload.len() != expected_len {
                return Err(Error::Invalid);
            }
            payload.copy_within(cbor_len_end.., 0);
            payload[cbor_len..].zeroize();
            payload.truncate(cbor_len);
            Record::Request {
                ceremony_id,
                rp_id,
                timeout_ms,
                cbor: payload,
            }
        }
        Kind::Response => {
            if payload.len() < 16 + 4 + 4 {
                return Err(Error::Invalid);
            }
            let ceremony_id: [u8; 16] = payload[0..16].try_into().expect("fixed ceremony id");
            let status = u32::from_le_bytes(payload[16..20].try_into().expect("u32"));
            let cbor_len = u32::from_le_bytes(payload[20..24].try_into().expect("u32")) as usize;
            if cbor_len > MAX_WEBAUTHN_PAYLOAD {
                return Err(Error::Invalid);
            }
            let expected_len = 24usize.checked_add(cbor_len).ok_or(Error::Invalid)?;
            if payload.len() != expected_len {
                return Err(Error::Invalid);
            }
            payload.copy_within(24.., 0);
            payload[cbor_len..].zeroize();
            payload.truncate(cbor_len);
            Record::Response {
                ceremony_id,
                status,
                cbor: payload,
            }
        }
        Kind::Cancel => {
            if payload.len() != 17 {
                return Err(Error::Invalid);
            }
            let ceremony_id: [u8; 16] = payload[0..16].try_into().expect("fixed ceremony id");
            let reason = CancelReason::from_byte(payload[16]).ok_or(Error::Invalid)?;
            Record::Cancel {
                ceremony_id,
                reason,
            }
        }
        Kind::Version => {
            if payload.len() != 8 {
                return Err(Error::Invalid);
            }
            let api_version = u32::from_le_bytes(payload[0..4].try_into().expect("u32"));
            let flags = u32::from_le_bytes(payload[4..8].try_into().expect("u32"));
            Record::Version { api_version, flags }
        }
    };
    record.validate()?;
    Ok(record)
}

/// One-shot handoff through the authenticated owner attachment only. Neither
/// endpoint can clone, serialize, or log key material through this API.
pub struct Invitation {
    receiver: Channel,
    attachment: Zeroizing<[u8; 32]>,
    request: Request,
}

impl Invitation {
    pub fn accept(
        self,
        attachment: &str,
        generation: u64,
        request: Request,
    ) -> Result<Channel, Error> {
        request.validate()?;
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

/// Authenticated, ordered `RWWA` v1 channel endpoint with separate host and
/// client keys and strictly monotonic per-direction sequence counters.
pub struct Channel {
    send_cipher: ChaCha20Poly1305,
    recv_cipher: ChaCha20Poly1305,
    id: [u8; 16],
    generation: u64,
    role: Direction,
    sent: u64,
    received: u64,
}

impl Channel {
    /// Derives independent host and client keys from fresh `RWBN` material.
    /// The caller's secret is zeroized unconditionally, even on validation error.
    pub fn pair(
        secret: &mut [u8; 32],
        id: [u8; 16],
        attachment: &str,
        generation: u64,
        request: Request,
    ) -> Result<(Self, Invitation), Error> {
        let secret = Zeroizing::new(std::mem::take(secret));
        if id == [0; 16] || generation == 0 || *secret == [0; 32] {
            return Err(Error::Invalid);
        }
        request.validate()?;
        let attachment = attachment_digest(attachment)?;
        let host_key = derive_key(
            &secret,
            id,
            attachment,
            generation,
            request.challenge,
            Direction::Host,
        );
        let client_key = derive_key(
            &secret,
            id,
            attachment,
            generation,
            request.challenge,
            Direction::Client,
        );
        let host = Self {
            send_cipher: ChaCha20Poly1305::new((&*host_key).into()),
            recv_cipher: ChaCha20Poly1305::new((&*client_key).into()),
            id,
            generation,
            role: Direction::Host,
            sent: 0,
            received: 0,
        };
        let client = Self {
            send_cipher: ChaCha20Poly1305::new((&*client_key).into()),
            recv_cipher: ChaCha20Poly1305::new((&*host_key).into()),
            id,
            generation,
            role: Direction::Client,
            sent: 0,
            received: 0,
        };
        Ok((
            host,
            Invitation {
                receiver: client,
                attachment: Zeroizing::new(attachment),
                request,
            },
        ))
    }

    pub const fn role(&self) -> Direction {
        self.role
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub const fn stream_id(&self) -> [u8; 16] {
        self.id
    }

    /// Authenticate and encrypt one `RWWA` v1 record. Enforces direction rules,
    /// field bounds, and strictly increasing sequence numbers starting at 1.
    pub fn seal(&mut self, record: &Record) -> Result<Vec<u8>, Error> {
        let kind = record.kind();
        if !kind.allowed_from(self.role) {
            return Err(Error::Denied);
        }
        let seq = self.sent.checked_add(1).ok_or(Error::Stale)?;
        let body_len = payload_len(record)?;
        let mut wire = Vec::with_capacity(HEADER_LEN + body_len + TAG_LEN);
        wire.extend_from_slice(MAGIC);
        wire.extend_from_slice(&[VERSION, self.role as u8, kind as u8, 0]);
        wire.extend_from_slice(&self.generation.to_le_bytes());
        wire.extend_from_slice(&self.id);
        wire.extend_from_slice(&seq.to_le_bytes());
        encode_payload_into(record, &mut wire);
        let (header, body) = wire.split_at_mut(HEADER_LEN);
        let nonce = nonce(self.role, seq);
        let tag = match self
            .send_cipher
            .encrypt_in_place_detached((&nonce).into(), header, body)
        {
            Ok(tag) => tag,
            Err(_) => {
                body.zeroize();
                return Err(Error::Unavailable);
            }
        };
        self.sent = seq;
        wire.extend_from_slice(&tag);
        Ok(wire)
    }

    /// Authenticate and decrypt one `RWWA` v1 record from the peer. Rejects any
    /// tampered header/tag, wrong direction/generation/stream ID, gap/repeat/wrap,
    /// or malformed payload without advancing the receive counter.
    pub fn open(&mut self, bytes: &[u8]) -> Result<Record, Error> {
        if !(MIN_RECORD_BYTES..=MAX_RECORD_BYTES).contains(&bytes.len()) {
            return Err(Error::Invalid);
        }
        let header = &bytes[..HEADER_LEN];
        if &header[0..4] != MAGIC || header[4] != VERSION || header[7] != 0 {
            return Err(Error::Invalid);
        }
        let peer = self.role.peer();
        let direction = Direction::from_byte(header[5]).ok_or(Error::Invalid)?;
        if direction != peer {
            return Err(Error::Denied);
        }
        let kind = Kind::from_byte(header[6]).ok_or(Error::Invalid)?;
        if !kind.allowed_from(peer) {
            return Err(Error::Denied);
        }
        let generation = u64::from_le_bytes(header[8..16].try_into().expect("u64"));
        if generation != self.generation {
            return Err(Error::Stale);
        }
        if !bool::from(header[16..32].ct_eq(&self.id)) {
            return Err(Error::Stale);
        }
        let seq = u64::from_le_bytes(header[32..40].try_into().expect("u64"));
        let expected_seq = self.received.checked_add(1).ok_or(Error::Stale)?;
        if seq != expected_seq {
            return Err(Error::Stale);
        }
        let body_end = bytes.len() - TAG_LEN;
        let tag = &bytes[body_end..];
        let mut plaintext = Zeroizing::new(bytes[HEADER_LEN..body_end].to_vec());
        let nonce = nonce(peer, seq);
        self.recv_cipher
            .decrypt_in_place_detached((&nonce).into(), header, &mut plaintext, tag.into())
            .map_err(|_| Error::Stale)?;
        let record = decode_payload_owned(kind, plaintext)?;
        self.received = seq;
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "work_attachment_webauthn_1";
    const GENERATION: u64 = 77;
    const STREAM_ID: [u8; 16] = [0x22; 16];
    const CHALLENGE: [u8; 16] = [0x33; 16];
    const CEREMONY: [u8; 16] = [0x44; 16];

    fn make_pair() -> (Channel, Channel) {
        let mut secret = [0x55; 32];
        let req = Request {
            challenge: CHALLENGE,
        };
        let (host, invite) = Channel::pair(&mut secret, STREAM_ID, TOKEN, GENERATION, req).unwrap();
        assert_eq!(secret, [0; 32], "secret must be zeroized on pair");
        let client = invite.accept(TOKEN, GENERATION, req).unwrap();
        (host, client)
    }

    #[test]
    fn round_trip_all_record_kinds_with_separate_direction_keys() {
        let (mut host, mut client) = make_pair();

        let ver = Record::version(7).unwrap();
        let ver_wire = host.seal(&ver).unwrap();
        assert_eq!(ver_wire.len(), MIN_RECORD_BYTES);
        assert_eq!(&ver_wire[..8], b"RWWA\x01\x01\x04\x00");
        assert_eq!(client.open(&ver_wire).unwrap(), ver);

        let req = Record::request(CEREMONY, "github.com", 30_000, &[0xa1, 0x01, 0x02]).unwrap();
        let req_wire = host.seal(&req).unwrap();
        assert_eq!(&req_wire[..8], b"RWWA\x01\x01\x01\x00");
        assert_eq!(client.open(&req_wire).unwrap(), req);

        let resp = Record::response(CEREMONY, 0, &[0xa2, 0x03, 0x04, 0x05]).unwrap();
        let resp_wire = client.seal(&resp).unwrap();
        assert_eq!(&resp_wire[..8], b"RWWA\x01\x02\x02\x00");
        assert_eq!(host.open(&resp_wire).unwrap(), resp);

        let cancel_host = Record::cancel(CEREMONY, CancelReason::GrantRevoked).unwrap();
        let cancel_wire = host.seal(&cancel_host).unwrap();
        assert_eq!(client.open(&cancel_wire).unwrap(), cancel_host);

        let cancel_client = Record::cancel(CEREMONY, CancelReason::UserCancelled).unwrap();
        let cancel_c_wire = client.seal(&cancel_client).unwrap();
        assert_eq!(host.open(&cancel_c_wire).unwrap(), cancel_client);

        let err_resp = Record::response(CEREMONY, NTE_USER_CANCELLED, &[]).unwrap();
        let err_wire = client.seal(&err_resp).unwrap();
        assert_eq!(host.open(&err_wire).unwrap(), err_resp);
    }

    #[test]
    fn max_64kib_payload_and_255_byte_rp_id_round_trip() {
        let (mut host, mut client) = make_pair();
        // 4 RFC 1035 labels of 63 bytes separated by 3 dots = 255 bytes exact.
        let label = "a".repeat(63);
        let max_rp = format!("{label}.{label}.{label}.{label}");
        assert_eq!(max_rp.len(), MAX_RP_ID_LEN);
        let max_cbor = vec![0xab; MAX_WEBAUTHN_PAYLOAD];
        let req = Record::request(CEREMONY, max_rp, MAX_TIMEOUT_MS, &max_cbor).unwrap();
        let wire = host.seal(&req).unwrap();
        assert_eq!(wire.len(), MAX_RECORD_BYTES);
        assert_eq!(client.open(&wire).unwrap(), req);

        let resp = Record::response(CEREMONY, 0, &max_cbor).unwrap();
        let resp_wire = client.seal(&resp).unwrap();
        assert_eq!(host.open(&resp_wire).unwrap(), resp);
    }

    #[test]
    fn enforces_direction_bounds_zero_ids_and_rp_id_sanitization() {
        let (mut host, mut client) = make_pair();

        // Client cannot seal Request; Host cannot seal Response.
        let req = Record::request(CEREMONY, "example.com", 10_000, &[1]).unwrap();
        assert_eq!(client.seal(&req), Err(Error::Denied));
        let resp = Record::response(CEREMONY, 0, &[2]).unwrap();
        assert_eq!(host.seal(&resp), Err(Error::Denied));

        // Zero ceremony ID, bad timeout, bad RP ID, oversized payload.
        assert_eq!(
            Record::request([0; 16], "example.com", 1000, &[1]),
            Err(Error::Invalid)
        );
        assert_eq!(
            Record::request(CEREMONY, "example.com", 0, &[1]),
            Err(Error::Invalid)
        );
        assert_eq!(
            Record::request(CEREMONY, "example.com", MAX_TIMEOUT_MS + 1, &[1]),
            Err(Error::Invalid)
        );
        assert_eq!(
            Record::request(CEREMONY, "", 1000, &[1]),
            Err(Error::Invalid)
        );
        assert_eq!(
            Record::request(CEREMONY, "a".repeat(MAX_RP_ID_LEN + 1), 1000, &[1]),
            Err(Error::Invalid)
        );
        for bad_rp in [
            "bad\nrp",
            "bad\0rp",
            "bad rp",
            "C:\\Windows",
            "a/b",
            "evil.com\u{202E}moc.buhtig",
            "github.com\u{200B}",
            "github.com@evil.com",
            "g\u{0456}thub.com",
            "-leading.example",
            "trailing-.example",
            "empty..label",
            ".leadingdot.com",
            &"a".repeat(64),
        ] {
            assert_eq!(
                Record::request(CEREMONY, bad_rp, 1000, &[1]),
                Err(Error::Invalid),
                "bad rp_id should fail: {bad_rp:?}"
            );
        }
        assert_eq!(
            Record::request(CEREMONY, "example.com", 1000, &[]),
            Err(Error::Invalid)
        );
        assert_eq!(
            Record::request(
                CEREMONY,
                "example.com",
                1000,
                &vec![0x11; MAX_WEBAUTHN_PAYLOAD + 1],
            ),
            Err(Error::Invalid)
        );

        // Response status/payload consistency.
        assert_eq!(Record::response([0; 16], 0, &[1]), Err(Error::Invalid));
        assert_eq!(Record::response(CEREMONY, 0, &[]), Err(Error::Invalid));
        assert_eq!(
            Record::response(CEREMONY, NTE_USER_CANCELLED, &[1]),
            Err(Error::Invalid)
        );
        assert_eq!(
            Record::response(CEREMONY, 0, &vec![0x22; MAX_WEBAUTHN_PAYLOAD + 1]),
            Err(Error::Invalid)
        );

        // Cancel / Version zero/reserved checks.
        assert_eq!(
            Record::cancel([0; 16], CancelReason::UserCancelled),
            Err(Error::Invalid)
        );
        assert_eq!(Record::version(0), Err(Error::Invalid));
        assert_eq!(
            (Record::Version {
                api_version: 1,
                flags: 1,
            })
            .validate(),
            Err(Error::Invalid)
        );
    }

    #[test]
    fn rejects_tampering_truncation_replays_gaps_and_wrap() {
        let (mut host, mut client) = make_pair();
        let r1 = Record::version(1).unwrap();
        let w1 = host.seal(&r1).unwrap();
        let r2 = Record::version(2).unwrap();
        let w2 = host.seal(&r2).unwrap();

        // Tampering any header, ciphertext, or tag byte fails without advancing seq.
        for idx in [0, 4, 5, 6, 7, 8, 16, 32, HEADER_LEN, w1.len() - 1] {
            let mut bad = w1.clone();
            bad[idx] ^= 0x01;
            assert!(client.open(&bad).is_err(), "tamper at {idx} must fail");
        }
        // Truncated or oversized records fail.
        assert_eq!(client.open(&w1[..w1.len() - 1]), Err(Error::Invalid));
        let mut too_big = w1.clone();
        too_big.resize(MAX_RECORD_BYTES + 1, 0);
        assert_eq!(client.open(&too_big), Err(Error::Invalid));

        // Gap (seq 2 before seq 1) fails without advancing seq.
        assert_eq!(client.open(&w2), Err(Error::Stale));

        // Valid seq 1 succeeds, replay fails, then seq 2 succeeds.
        assert_eq!(client.open(&w1).unwrap(), r1);
        assert_eq!(client.open(&w1), Err(Error::Stale));
        assert_eq!(client.open(&w2).unwrap(), r2);

        // Reflection back to sender fails (wrong direction + separate key).
        assert_eq!(host.open(&w1), Err(Error::Denied));

        // Wrap protection.
        host.sent = u64::MAX;
        assert_eq!(host.seal(&r1), Err(Error::Stale));
        client.received = u64::MAX;
        assert_eq!(client.open(&w1), Err(Error::Stale));
    }

    #[test]
    fn pair_and_invitation_reject_zero_material_and_mismatches() {
        let req = Request {
            challenge: CHALLENGE,
        };
        let mut zero_secret = [0; 32];
        assert!(Channel::pair(&mut zero_secret, STREAM_ID, TOKEN, GENERATION, req).is_err());

        let mut secret = [0x77; 32];
        assert!(Channel::pair(&mut secret, [0; 16], TOKEN, GENERATION, req).is_err());
        assert_eq!(secret, [0; 32], "secret zeroized even on error");

        let mut secret = [0x77; 32];
        assert!(Channel::pair(&mut secret, STREAM_ID, TOKEN, 0, req).is_err());

        let mut secret = [0x77; 32];
        let (_, invite) = Channel::pair(&mut secret, STREAM_ID, TOKEN, GENERATION, req).unwrap();
        assert!(invite.accept("wrong_token", GENERATION, req).is_err());

        let mut secret = [0x77; 32];
        let (_, invite) = Channel::pair(&mut secret, STREAM_ID, TOKEN, GENERATION, req).unwrap();
        assert!(invite.accept(TOKEN, GENERATION + 1, req).is_err());

        let mut secret = [0x77; 32];
        let (_, invite) = Channel::pair(&mut secret, STREAM_ID, TOKEN, GENERATION, req).unwrap();
        assert!(
            invite
                .accept(
                    TOKEN,
                    GENERATION,
                    Request {
                        challenge: [0x99; 16],
                    },
                )
                .is_err()
        );
    }

    #[test]
    fn debug_redacts_raw_cbor_bytes() {
        let req = Record::request(CEREMONY, "github.com", 5000, b"SECRET_CBOR_BYTES").unwrap();
        let text = format!("{req:?}");
        assert!(text.contains("github.com"));
        assert!(!text.contains("SECRET_CBOR_BYTES"));
    }
}
