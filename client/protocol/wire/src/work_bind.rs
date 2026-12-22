//! Attachment-scoped Work binding over a dedicated mutually authenticated TLS
//! connection. Keep exactly one state per connection and drop it on loss.
//! Only the typed channel endpoints leave this module, never key material.

mod clipboard_parts;
mod file;
mod framing;
mod stop;
mod tracks;
pub mod transport;

pub use file::{DirectFileClaim, FileClaim};
pub use stop::{Route, Service};

use crate::{
    work_audio as audio, work_clipboard as clipboard, work_files as files, work_input as input,
    work_video as video, work_webauthn as webauthn,
};
use hmac::{Hmac, Mac};
use rubylight_native_api::workspace::Topology;
use rustls::{ClientConnection, CommonState, HandshakeKind, ProtocolVersion, ServerConnection};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Weak};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

pub const ALPN: &[u8] = b"rubylight-work/1";
/// Routing hint for exactly one sealed RWVS packet. TLS authenticates the
/// outer record. The selected receiver must authenticate the inner packet.
pub fn video_record(
    generation: u64,
    (window, incarnation): (u64, u64),
    packet: &[u8],
) -> Result<Vec<u8>> {
    if generation == 0
        || window == 0
        || incarnation == 0
        || packet.is_empty()
        || packet.len() > framing::MAX_DATAGRAM
    {
        return Err(Error::Invalid);
    }
    let mut record = Vec::with_capacity(32 + packet.len());
    record.extend_from_slice(b"RWVD\x01\0\0\0");
    for id in [generation, window, incarnation] {
        record.extend_from_slice(&id.to_le_bytes());
    }
    record.extend_from_slice(packet);
    Ok(record)
}
const LABEL: &[u8] = b"EXPORTER-Rubylight-Work-Binding-v1";
const BODY: usize = 64;
const ANSWER: usize = BODY + 16;
const REFUSED: u8 = 2;
const INTERLEAVED_CLIPBOARD: u8 = 9;
const WEBAUTHN_KIND: u8 = 10;
/// `RWBN` v1 wire kind for starting a direct shared-folder `RWFT` transfer
/// without a clipboard offer (distinct from clipboard-offer start kind `7`
/// and resume kind `8`). Like kinds `5..=8`, direct-file bindings route via
/// `Delivery::Other` so up to 32 concurrent transfers can share one connection.
pub const DIRECT_FILE_KIND: u8 = 11;
pub const REQUEST_LEN: usize = BODY + 32;
pub const RESPONSE_LEN: usize = ANSWER + 32;
pub type Response = [u8; RESPONSE_LEN];
/// Includes the authentication tag. Check this bound before buffering a reply.
pub const MAX_RESPONSE_LEN: usize = RESPONSE_LEN + tracks::MAX_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Stale,
    Unavailable,
    Denied,
    Conflict,
}
type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy)]
pub enum Request {
    Audio(audio::Request),
    Clipboard(clipboard::Request),
    InterleavedClipboard(clipboard::Request),
    Input(input::Request),
    File(FileClaim),
    DirectFile(DirectFileClaim),
    Video {
        request: video::Request,
        workspace: bool,
    },
    WebAuthn(webauthn::Request),
}

pub enum Invitation {
    Audio(audio::Invitation),
    Clipboard(clipboard::Invitation),
    Input(input::Invitation),
    File(files::Invitation),
    Video(video::Invitation),
    WebAuthn(webauthn::Invitation),
}

fn mask(a: clipboard::Access) -> Result<u8> {
    if (!a.read && !a.write) || a.intersect(a) != a {
        return Err(Error::Denied);
    }
    Ok(u8::from(a.read)
        | u8::from(a.write) << 1
        | u8::from(a.files_read) << 2
        | u8::from(a.files_write) << 3)
}

fn access(bits: u8) -> Result<clipboard::Access> {
    let a = clipboard::Access {
        read: bits & 1 != 0,
        write: bits & 2 != 0,
        files_read: bits & 4 != 0,
        files_write: bits & 8 != 0,
    };
    if mask(a)? != bits {
        return Err(Error::Invalid);
    }
    Ok(a)
}

fn number(bytes: &[u8], start: usize) -> u64 {
    u64::from_le_bytes(
        bytes[start..start + 8]
            .try_into()
            .expect("fixed binding field"),
    )
}

impl Request {
    fn body(self, generation: u64, sequence: u64) -> Result<[u8; BODY]> {
        let mut bytes = [0; BODY];
        bytes[..5].copy_from_slice(b"RWBN\x01");
        let (kind, challenge) = match self {
            Self::Audio(r) => (r.direction as u8, r.challenge),
            Self::File(claim) => claim.write(&mut bytes),
            Self::DirectFile(claim) => claim.write(&mut bytes),
            Self::Clipboard(r) | Self::InterleavedClipboard(r) => {
                bytes[6] = mask(r.directions)?;
                (
                    if matches!(self, Self::Clipboard(_)) {
                        3
                    } else {
                        INTERLEAVED_CLIPBOARD
                    },
                    r.challenge,
                )
            }
            Self::Video { request, workspace } => {
                request.validate().map_err(|_| Error::Invalid)?;
                if workspace && request.viewer {
                    return Err(Error::Denied);
                }
                bytes[6] = u8::from(request.viewer);
                bytes[40..48].copy_from_slice(&request.selection.to_le_bytes());
                bytes[48..56].copy_from_slice(&request.presentation.to_le_bytes());
                bytes[56..64].copy_from_slice(&request.revision.to_le_bytes());
                (if workspace { 6 } else { 5 }, request.challenge)
            }
            Self::Input(r) => {
                if r.window == 0 || r.incarnation == 0 || r.first_picture == 0 {
                    return Err(Error::Invalid);
                }
                bytes[40..48].copy_from_slice(&r.window.to_le_bytes());
                bytes[48..56].copy_from_slice(&r.incarnation.to_le_bytes());
                bytes[56..64].copy_from_slice(&r.first_picture.to_le_bytes());
                (4, r.challenge)
            }
            Self::WebAuthn(r) => {
                r.validate().map_err(|_| Error::Invalid)?;
                (WEBAUTHN_KIND, r.challenge)
            }
        };
        if generation == 0 || sequence == 0 || challenge == [0; 16] {
            return Err(Error::Invalid);
        }
        bytes[5] = kind;
        bytes[8..16].copy_from_slice(&generation.to_le_bytes());
        bytes[16..24].copy_from_slice(&sequence.to_le_bytes());
        bytes[24..40].copy_from_slice(&challenge);
        Ok(bytes)
    }

    fn decode(raw: &[u8; REQUEST_LEN], generation: u64, sequence: u64) -> Result<Self> {
        let challenge = raw[24..40].try_into().expect("fixed challenge");
        let request = match raw[5] {
            1 | 2 => Self::Audio(audio::Request {
                challenge,
                direction: if raw[5] == 1 {
                    audio::Direction::Playback
                } else {
                    audio::Direction::Microphone
                },
            }),
            3 => Self::Clipboard(clipboard::Request {
                challenge,
                directions: access(raw[6])?,
            }),
            INTERLEAVED_CLIPBOARD => Self::InterleavedClipboard(clipboard::Request {
                challenge,
                directions: access(raw[6])?,
            }),
            4 => Self::Input(input::Request {
                challenge,
                window: number(raw, 40),
                incarnation: number(raw, 48),
                first_picture: number(raw, 56),
            }),
            5 | 6 => Self::Video {
                request: video::Request {
                    challenge,
                    viewer: raw[6] == 1,
                    selection: number(raw, 40),
                    presentation: number(raw, 48),
                    revision: number(raw, 56),
                },
                workspace: raw[5] == 6,
            },
            7 | 8 => Self::File(FileClaim::read(raw)?),
            WEBAUTHN_KIND => Self::WebAuthn(webauthn::Request { challenge }),
            DIRECT_FILE_KIND => Self::DirectFile(DirectFileClaim::read(raw)?),
            _ => return Err(Error::Invalid),
        };
        if request.body(generation, sequence)? != raw[..BODY] {
            return Err(Error::Stale);
        }
        Ok(request)
    }
}

struct Context {
    token: Zeroizing<String>,
    generation: u64,
    sequence: u64,
    exporter: Zeroizing<[u8; 32]>,
}

impl Context {
    fn new(
        state: &CommonState,
        paired_leaf: &[u8],
        token: &str,
        generation: u64,
        export: impl FnOnce(&mut [u8], &[u8]) -> Result<()>,
    ) -> Result<Self> {
        if state.is_handshaking()
            || state.alpn_protocol() != Some(ALPN)
            || state.protocol_version() != Some(ProtocolVersion::TLSv1_3)
            || !matches!(
                state.handshake_kind(),
                Some(HandshakeKind::Full | HandshakeKind::FullWithHelloRetryRequest)
            )
            || paired_leaf.is_empty()
            || !state
                .peer_certificates()
                .and_then(|chain| chain.first())
                .is_some_and(|cert| bool::from(cert.as_ref().ct_eq(paired_leaf)))
        {
            return Err(Error::Denied);
        }
        if token.is_empty()
            || token.len() > 128
            || generation == 0
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::Invalid);
        }
        let context = Sha256::new()
            .chain_update(token.as_bytes())
            .chain_update(generation.to_le_bytes())
            .finalize();
        let mut exporter = Zeroizing::new([0u8; 32]);
        export(&mut exporter[..], &context)?;
        Ok(Self {
            token: Zeroizing::new(token.to_owned()),
            generation,
            sequence: 0,
            exporter,
        })
    }

    fn next(&self) -> Result<u64> {
        self.sequence.checked_add(1).ok_or(Error::Stale)
    }

    fn mac(&self, domain: u8, request: &[u8], reply: &[u8]) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.exporter[..]).expect("fixed key");
        mac.update(&[domain]);
        mac.update(request);
        mac.update(reply);
        mac
    }

    // A verified request can be refused without tearing down unrelated
    // channels. The fixed reply contains no stream identity or reason.
    fn refusal(&self, request: &[u8; REQUEST_LEN]) -> Response {
        let mut reply = [0; RESPONSE_LEN];
        reply[..BODY].copy_from_slice(&request[..BODY]);
        reply[7] = REFUSED;
        let (body, tag) = reply.split_at_mut(ANSWER);
        tag.copy_from_slice(&self.mac(2, request, body).finalize().into_bytes());
        reply
    }

    fn key(&self, request: &[u8; REQUEST_LEN], body: &[u8]) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.mac(3, request, body).finalize().into_bytes().into())
    }

    fn video(
        &self,
        secret: &mut [u8; 32],
        id: [u8; 16],
        request: video::Request,
        tracks: &[video::Track],
        apps: &[video::Application],
        topology: Option<&Topology>,
    ) -> Result<(Vec<video::Stream>, video::Invitation)> {
        let token = self.token.as_str();
        match topology {
            Some(displays) => video::Invitation::issue_with_topology(
                secret,
                id,
                token,
                self.generation,
                request,
                tracks,
                apps,
                displays,
            ),
            None => video::Invitation::issue(secret, id, token, self.generation, request, tracks),
        }
        .map_err(|_| Error::Invalid)
    }
}

/// One authenticated control stream for an already admitted attachment.
/// The pinned peer certificate must come from the live pairing record.
pub struct Server(Context, Arc<()>);

/// One connection's ordered challenge counter. A disconnected client cannot
/// complete an outstanding challenge with a subsequent connection.
pub struct Client {
    context: Context,
    instance: Arc<()>,
    owner: std::sync::OnceLock<Weak<()>>,
}

pub struct Pending {
    kind: Request,
    // Files must be resolved from a local selection at both endpoints.
    selected: Option<files::Request>,
    raw: [u8; REQUEST_LEN],
    instance: Weak<()>,
}

impl Client {
    pub fn from_tls(
        tls: &ClientConnection,
        paired_host: &[u8],
        token: &str,
        generation: u64,
    ) -> Result<Self> {
        let context = Context::new(tls, paired_host, token, generation, |output, context| {
            tls.export_keying_material(output, LABEL, Some(context))
                .map(|_| ())
                .map_err(|_| Error::Unavailable)
        })?;
        Ok(Self {
            context,
            instance: Arc::new(()),
            owner: Default::default(),
        })
    }

    /// Local lifetime only. This does not confer authority or leave the process.
    pub fn connection_id(&self) -> Weak<()> {
        Arc::downgrade(&self.instance)
    }

    /// The local policy also pins this connection. The reverse pin prevents
    /// accidentally reusing an old socket on a different client attachment,
    /// even when the host reuses the same generation after detach.
    pub fn pin_owner(&self, owner: Weak<()>) -> Result<()> {
        if owner.strong_count() == 0 || !self.owner.get_or_init(|| owner.clone()).ptr_eq(&owner) {
            return Err(Error::Stale);
        }
        Ok(())
    }
    /// True only after a previously pinned local attachment has ended. A
    /// callback with a different controller cannot force this transition.
    pub fn owner_lost(&self) -> bool {
        self.owner
            .get()
            .is_some_and(|owner| owner.strong_count() == 0)
    }

    pub fn generation(&self) -> u64 {
        self.context.generation
    }
    pub fn attachment(&self) -> &str {
        self.context.token.as_str()
    }

    pub fn begin(&mut self, kind: Request) -> Result<(Pending, [u8; REQUEST_LEN])> {
        if matches!(kind, Request::File(_) | Request::DirectFile(_)) {
            return Err(Error::Denied);
        }
        self.begin_selected(kind, None)
    }

    fn begin_selected(
        &mut self,
        kind: Request,
        selected: Option<files::Request>,
    ) -> Result<(Pending, [u8; REQUEST_LEN])> {
        let sequence = self.context.next()?;
        let body = kind.body(self.generation(), sequence)?;
        let mut raw = [0; REQUEST_LEN];
        raw[..BODY].copy_from_slice(&body);
        raw[BODY..].copy_from_slice(&self.context.mac(1, &body, &[]).finalize().into_bytes());
        self.context.sequence = sequence;
        Ok((
            Pending {
                kind,
                selected,
                raw,
                instance: Arc::downgrade(&self.instance),
            },
            raw,
        ))
    }

    pub fn finish(&mut self, pending: Pending, response: &[u8]) -> Result<Invitation> {
        if !Weak::ptr_eq(&pending.instance, &Arc::downgrade(&self.instance)) {
            return Err(Error::Stale);
        }
        if response.len() == RESPONSE_LEN && response[7] == REFUSED {
            return if bool::from(
                self.context
                    .refusal(&pending.raw)
                    .as_slice()
                    .ct_eq(response),
            ) {
                Err(Error::Denied)
            } else {
                Err(Error::Stale)
            };
        }
        let valid_length = match pending.kind {
            Request::Video { .. } => {
                (RESPONSE_LEN + 1..=MAX_RESPONSE_LEN).contains(&response.len())
            }
            _ => response.len() == RESPONSE_LEN,
        };
        if !valid_length {
            return Err(Error::Invalid);
        }
        let (reply, tag) = response.split_at(response.len() - 32);
        self.context
            .mac(2, &pending.raw, reply)
            .verify_slice(tag)
            .map_err(|_| Error::Stale)?;
        let mut expected = pending.raw;
        expected[7] = 1;
        if let Request::Clipboard(request) | Request::InterleavedClipboard(request) = pending.kind {
            let granted = access(reply[6])?;
            if granted.intersect(request.directions) != granted {
                return Err(Error::Denied);
            }
            expected[6] = reply[6];
        }
        if reply[..BODY] != expected[..BODY] {
            return Err(Error::Invalid);
        }
        let id = reply[BODY..ANSWER].try_into().expect("fixed id");
        let mut key = self.context.key(&pending.raw, reply);
        let token = self.attachment();
        let generation = self.generation();
        // Recreate only the matching receiver locally. Never deserialize a
        // channel's traffic counters, keys or host authority from the peer.
        match pending.kind {
            Request::File(_) | Request::DirectFile(_) => {
                let request = pending.selected.ok_or(Error::Invalid)?;
                files::Channel::pair(&mut key, id, token, generation, request)
                    .map(|(_, i)| Invitation::File(i))
                    .map_err(|_| Error::Invalid)
            }
            Request::Video { request, workspace } => {
                let list = tracks::decode(&reply[ANSWER..], workspace)?;
                let (_, invitation) = self.context.video(
                    &mut key,
                    id,
                    request,
                    &list.tracks,
                    &list.apps,
                    list.topology.as_ref(),
                )?;
                Ok(Invitation::Video(invitation))
            }
            Request::Audio(request) => {
                audio::Channel::pair(&mut key, id, token, generation, request)
                    .map(|(_, i)| Invitation::Audio(i))
                    .map_err(|_| Error::Invalid)
            }
            Request::Input(request) => {
                input::Channel::pair(&mut key, id, token, generation, request)
                    .map(|(_, i)| Invitation::Input(i))
                    .map_err(|_| Error::Invalid)
            }
            Request::Clipboard(request) | Request::InterleavedClipboard(request) => {
                clipboard::Channel::pair(
                    &mut key,
                    id,
                    token,
                    generation,
                    request.challenge,
                    access(reply[6])?,
                )
                .map(|(_, i)| Invitation::Clipboard(i))
                .map_err(|_| Error::Invalid)
            }
            Request::WebAuthn(request) => {
                webauthn::Channel::pair(&mut key, id, token, generation, request)
                    .map(|(_, i)| Invitation::WebAuthn(i))
                    .map_err(|_| Error::Invalid)
            }
        }
    }
}

/// Single-use request. The caller must enforce live grants, verify the worker
/// and finish opening the route before sending the positive reply.
pub struct Verified<'a> {
    context: &'a Context,
    kind: Request,
    raw: [u8; REQUEST_LEN],
}

impl Server {
    pub fn from_tls(
        tls: &ServerConnection,
        paired_client: &[u8],
        token: &str,
        generation: u64,
    ) -> Result<Self> {
        Context::new(tls, paired_client, token, generation, |output, context| {
            tls.export_keying_material(output, LABEL, Some(context))
                .map(|_| ())
                .map_err(|_| Error::Unavailable)
        })
        .map(|context| Self(context, Arc::new(())))
    }

    /// Capture this non-owning identity for the connection-loss callback.
    pub fn connection_id(&self) -> Weak<()> {
        Arc::downgrade(&self.1)
    }

    pub fn receive(&mut self, token: &str, generation: u64, record: &[u8]) -> Result<Verified<'_>> {
        if self.0.generation != generation
            || !bool::from(self.0.token.as_bytes().ct_eq(token.as_bytes()))
        {
            return Err(Error::Denied);
        }
        let raw: &[u8; REQUEST_LEN] = record.try_into().map_err(|_| Error::Invalid)?;
        self.0
            .mac(1, &raw[..BODY], &[])
            .verify_slice(&raw[BODY..])
            .map_err(|_| Error::Stale)?;
        let sequence = self.0.next()?;
        let kind = Request::decode(raw, generation, sequence)?;
        // A later refusal at the device/worker boundary also consumes this
        // sequence. Regranting access can never revive the same request.
        self.0.sequence = sequence;
        Ok(Verified {
            context: &self.0,
            kind,
            raw: *raw,
        })
    }
}

impl Verified<'_> {
    pub fn request(&self) -> Request {
        self.kind
    }

    fn authenticate(
        &self,
        id: [u8; 16],
        granted: u8,
        reply: &mut [u8],
    ) -> Result<Zeroizing<[u8; 32]>> {
        if id == [0; 16] || !(RESPONSE_LEN..=MAX_RESPONSE_LEN).contains(&reply.len()) {
            return Err(Error::Invalid);
        }
        let (body, tag) = reply.split_at_mut(reply.len() - 32);
        body[..BODY].copy_from_slice(&self.raw[..BODY]);
        body[6] = granted;
        body[7] = 1;
        body[BODY..ANSWER].copy_from_slice(&id);
        tag.copy_from_slice(&self.context.mac(2, &self.raw, body).finalize().into_bytes());
        Ok(self.context.key(&self.raw, body))
    }

    fn prepare(&self, id: [u8; 16], granted: u8) -> Result<(Zeroizing<[u8; 32]>, Response)> {
        let mut reply = [0; RESPONSE_LEN];
        let key = self.authenticate(id, granted, &mut reply)?;
        Ok((key, reply))
    }

    /// The host supplies only its approved, observed tracks. Authenticate the
    /// entire layout before deriving any of the independent track keys.
    pub fn video(
        self,
        id: [u8; 16],
        tracks: &[video::Track],
        apps: &[video::Application],
        topology: Option<&Topology>,
    ) -> Result<(Vec<video::Stream>, Vec<u8>)> {
        let Request::Video { request, workspace } = self.kind else {
            return Err(Error::Invalid);
        };
        if workspace != topology.is_some() || (!workspace && !apps.is_empty()) {
            return Err(Error::Denied);
        }
        let list = tracks::encode(tracks, apps, topology)?;
        let mut reply = vec![0; RESPONSE_LEN + list.len()];
        reply[ANSWER..ANSWER + list.len()].copy_from_slice(&list);
        let mut secret = self.authenticate(id, u8::from(request.viewer), &mut reply)?;
        let (streams, _) = self
            .context
            .video(&mut secret, id, request, tracks, apps, topology)?;
        Ok((streams, reply))
    }

    pub fn audio(self, id: [u8; 16]) -> Result<(audio::Channel, Response)> {
        let Request::Audio(request) = self.kind else {
            return Err(Error::Invalid);
        };
        let (mut secret, reply) = self.prepare(id, 0)?;
        let (channel, _) = audio::Channel::pair(
            &mut secret,
            id,
            self.context.token.as_str(),
            self.context.generation,
            request,
        )
        .map_err(|_| Error::Invalid)?;
        Ok((channel, reply))
    }

    pub fn input(self, id: [u8; 16]) -> Result<(input::Channel, Response)> {
        let Request::Input(request) = self.kind else {
            return Err(Error::Invalid);
        };
        let (mut secret, reply) = self.prepare(id, 0)?;
        let (channel, _) = input::Channel::pair(
            &mut secret,
            id,
            self.context.token.as_str(),
            self.context.generation,
            request,
        )
        .map_err(|_| Error::Invalid)?;
        Ok((channel, reply))
    }

    pub fn clipboard(
        self,
        id: [u8; 16],
        granted: clipboard::Access,
    ) -> Result<(clipboard::Channel, Response)> {
        let (Request::Clipboard(request) | Request::InterleavedClipboard(request)) = self.kind
        else {
            return Err(Error::Invalid);
        };
        if granted.intersect(request.directions) != granted {
            return Err(Error::Denied);
        }
        let (mut secret, reply) = self.prepare(id, mask(granted)?)?;
        let (channel, _) = clipboard::Channel::pair(
            &mut secret,
            id,
            self.context.token.as_str(),
            self.context.generation,
            request.challenge,
            granted,
        )
        .map_err(|_| Error::Invalid)?;
        Ok((channel, reply))
    }

    /// Controller-only `RWBN` kind 10 binding for session-isolated WebAuthn.
    /// The caller MUST verify `Role::Control` and live `grant.security_key`
    /// before invoking this; viewers are always refused.
    pub fn webauthn(self, id: [u8; 16]) -> Result<(webauthn::Channel, Response)> {
        let Request::WebAuthn(request) = self.kind else {
            return Err(Error::Invalid);
        };
        let (mut secret, reply) = self.prepare(id, 0)?;
        let (channel, _) = webauthn::Channel::pair(
            &mut secret,
            id,
            self.context.token.as_str(),
            self.context.generation,
            request,
        )
        .map_err(|_| Error::Invalid)?;
        Ok((channel, reply))
    }
}

// Keep refusal semantics identical on both sides of each adapter.
macro_rules! binding_errors {
    ($module:ident) => {
        impl From<Error> for $module::Error {
            fn from(error: Error) -> Self {
                match error {
                    Error::Invalid => Self::Invalid,
                    Error::Stale => Self::Stale,
                    Error::Unavailable => Self::Unavailable,
                    Error::Denied => Self::Denied,
                    Error::Conflict => Self::Conflict,
                }
            }
        }
    };
}
binding_errors!(audio);
binding_errors!(clipboard);
binding_errors!(files);
binding_errors!(input);
binding_errors!(video);
binding_errors!(webauthn);

#[cfg(test)]
mod tests;
