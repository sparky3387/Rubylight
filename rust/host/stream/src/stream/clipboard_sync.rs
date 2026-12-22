//! Clipboard sync (0x5508), compatible with Moonlight V+ and Foundation Sunshine
//! (`rubylight_protocol::clipboard_sync`, after https://github.com/qiin2333/moonlight-vplus
//! and https://github.com/AlkaidLab/foundation-sunshine, GPL-3.0):
//! - Automatic live bidirectional text and PNG image sync (inline up to 60 KiB, out-of-band
//!   `KIND_REF` via `/api/v1/clipboard/blob` up to `clipboard_image_max_mb`).
//! - Compound text+image clipboard entries via token-grouped bursts (`KIND_TEXT` then
//!   `KIND_PNG`/`KIND_REF` sharing a non-zero token).
//! - Echo-loop suppression using both sent tokens AND canonical content/pixel RGBA hashes
//!   (surviving Windows `CF_DIBV5` re-encoding).
//! - Bidirectional OS clipboard file copy/paste (`CF_HDROP` <-> `KIND_FILES` + on-demand
//!   `KIND_FILE_CHUNK_REQ`), gated by `file_transfer` + `FILE_DOWNLOAD`/`FILE_UPLOAD` +
//!   clipboard permissions, with automatic temp-staging cleanup.

use std::collections::VecDeque;
use std::net::UdpSocket;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use butterpollo_config::config::Config;
use butterpollo_session::native::{FILE_DOWNLOAD, FILE_UPLOAD};
use butterpollo_session::state::Client;
use rubylight_protocol::clipboard_sync::{
    BlobRef, FileOffer, Frame, KIND_FILE_CHUNK_REQ, KIND_FILES, KIND_PNG, KIND_REF, KIND_TEXT,
    MAX_BLOB_BYTES, MIME_FILE_OFFER, MIME_PNG,
};

use super::clipboard_blobs::CLIPBOARD_BLOBS;
use crate::state::Session;

mod watch;
#[cfg(test)]
use watch::{Large, PendingFiles, Unread, materialize_client_offer};
use watch::{Watch, run};

/// "Write to the clipboard": the device's copies.
const WRITE: u32 = 1 << 16;
/// "Read the clipboard": the PC's copies.
const READ: u32 = 1 << 17;
/// View access, either bit, as `/actions/clipboard` requires.
const VIEW: u32 = (1 << 25) | (1 << 26);
/// How often the worker looks at the clipboard's change count.
const POLL: Duration = Duration::from_millis(250);
/// How long a sent token or content hash suppresses echoes.
const ECHO: Duration = Duration::from_secs(5);
/// The most tokens / hashes kept for [`ECHO`].
const ECHO_TOKENS: usize = 16;
/// Max queued outbound frames in [`Outbox`].
const OUTBOX_LIMIT: usize = 16;
/// Window during which a `KIND_TEXT` frame can pair with a same-token image frame.
const COMPOUND_WINDOW: Duration = Duration::from_secs(10);
/// The stream card's warning code.
const WARNING: &str = "clipboard_sync";

/// What a device may do with the clipboard on this stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Allowed {
    /// Its copies go on the PC's clipboard.
    pub write: bool,
    /// The PC's copies go to it.
    pub read: bool,
    /// The largest image either way while `clipboard_image` is on (up to `clipboard_image_max_mb`).
    pub png: Option<usize>,
    /// Whether host-copied OS files (`CF_HDROP`) may be offered to this device.
    pub files_read: bool,
    /// Whether client-copied OS files (`KIND_FILES`) may be materialized on this PC's clipboard.
    pub files_write: bool,
}

impl Allowed {
    pub fn any(&self) -> bool {
        self.write || self.read
    }
}

/// What `client` may do on a stream with the effective `config`.
pub fn allowed(config: &Config, client: &Client) -> Allowed {
    if client.perm & VIEW == 0
        || butterpollo_session::background::enabled(config)
        || crate::nucleus::player(config)
    {
        return Allowed::default();
    }
    let write = client.allows(WRITE);
    let read = client.allows(READ);
    let png = config.clipboard_image().then(|| {
        usize::try_from(config.clipboard_image_max_bytes())
            .unwrap_or(MAX_BLOB_BYTES)
            .min(MAX_BLOB_BYTES)
    });
    let ft = config.file_transfer();
    Allowed {
        write,
        read,
        png,
        files_read: ft && read && client.allows(FILE_DOWNLOAD),
        files_write: ft && write && client.allows(FILE_UPLOAD),
    }
}

/// One clipboard item queued for the worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Text(String),
    Png(Vec<u8>),
    TextAndPng {
        text: String,
        png: Vec<u8>,
    },
    BlobRef {
        reference: BlobRef,
        compound_text: Option<String>,
    },
    Files(FileOffer),
}

#[cfg(test)]
impl Item {
    fn frame(self, token: u32) -> Frame {
        let (kind, payload) = match self {
            Item::Text(text) => (KIND_TEXT, text.into_bytes()),
            Item::Png(png) => (KIND_PNG, png),
            Item::TextAndPng { png, .. } => (KIND_PNG, png),
            Item::BlobRef { reference, .. } => (
                KIND_REF,
                reference.encode_json().unwrap_or_default().into_bytes(),
            ),
            Item::Files(offer) => (
                KIND_FILES,
                offer.encode_json().unwrap_or_default().into_bytes(),
            ),
        };
        Frame {
            kind,
            token,
            payload,
        }
    }
}

/// Why a frame from the device was not put on the clipboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The device may neither read nor write the clipboard here.
    Nothing,
    /// The device may not write the clipboard.
    Write,
    /// `clipboard_image` is off.
    Images,
    /// An image or file offer over the host's configured limit.
    TooLarge,
    /// A malformed or unauthorized `KIND_REF` blob reference.
    Reference,
    /// Text that is not UTF-8 or holds a NUL.
    Text,
    /// A file offer refused because file transfer / upload permission is off or offer invalid.
    Files,
    /// A kind this host does not define.
    Kind(u8),
}

impl Refused {
    fn bit(self) -> u32 {
        match self {
            Refused::Nothing => 1,
            Refused::Write => 2,
            Refused::Images => 4,
            Refused::TooLarge => 8,
            Refused::Reference => 16,
            Refused::Text => 32,
            Refused::Files => 64,
            Refused::Kind(_) => 128,
        }
    }
    fn reason(self) -> &'static str {
        match self {
            Refused::Nothing => "the device may not read or write the clipboard on this stream",
            Refused::Write => "the device may not write the clipboard",
            Refused::Images => "the image clipboard is off on this host",
            Refused::TooLarge => "the copy is over the host's size limit",
            Refused::Reference => "the clipboard blob reference is invalid or unavailable",
            Refused::Text => "the text is not UTF-8 or holds a NUL",
            Refused::Files => "clipboard file transfer is off, not permitted, or invalid",
            Refused::Kind(_) => "the kind is unknown",
        }
    }
}

/// What a frame from the device asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Accepted {
    /// Nothing: a hello, or a copy this host sent coming back.
    Nothing,
    /// Put this on the clipboard.
    Write(Item),
    /// Not a frame.
    Invalid,
    Refused(Refused),
}

/// A frame's item, `None` for a hello, which only starts the PC's copies.
fn inbound(frame: Frame, allowed: &Allowed) -> Result<Option<(u32, Item)>, Refused> {
    if !allowed.any() {
        return Err(Refused::Nothing);
    }
    if frame.is_hello() {
        return Ok(None);
    }
    if !allowed.write {
        return Err(Refused::Write);
    }
    let token = frame.token;
    match frame.kind {
        KIND_TEXT => match String::from_utf8(frame.payload) {
            Ok(text) if !text.contains('\0') => Ok(Some((token, Item::Text(text)))),
            _ => Err(Refused::Text),
        },
        KIND_PNG => match allowed.png {
            None => Err(Refused::Images),
            Some(max) if frame.payload.len() > max => Err(Refused::TooLarge),
            Some(_) => Ok(Some((token, Item::Png(frame.payload)))),
        },
        KIND_REF => {
            let Some(reference) = BlobRef::decode_json(&frame.payload) else {
                return Err(Refused::Reference);
            };
            if reference.mime == MIME_PNG {
                match allowed.png {
                    None => return Err(Refused::Images),
                    Some(max) if reference.size > max as u64 => return Err(Refused::TooLarge),
                    Some(_) => {}
                }
            } else if reference.mime == MIME_FILE_OFFER {
                if !allowed.files_write {
                    return Err(Refused::Files);
                }
            } else {
                return Err(Refused::Reference);
            }
            Ok(Some((
                token,
                Item::BlobRef {
                    reference,
                    compound_text: None,
                },
            )))
        }
        KIND_FILES => {
            if !allowed.files_write {
                return Err(Refused::Files);
            }
            let Some(offer) = FileOffer::decode_json(&frame.payload) else {
                return Err(Refused::Files);
            };
            Ok(Some((token, Item::Files(offer))))
        }
        kind => Err(Refused::Kind(kind)),
    }
}

/// The clipboard the worker uses: this PC's, or a fake in tests.
pub trait Clipboard: Send + 'static {
    /// The change count, which every new content raises.
    fn sequence(&self) -> u32;
    /// The text, empty while there is none.
    fn read(&self) -> Result<String>;
    /// The image as PNG of at most `max_bytes`, as `clipboard::read_png`.
    fn read_png(&self, max_bytes: usize) -> Result<Option<Vec<u8>>>;
    fn write(&self, text: &str) -> Result<()>;
    fn write_png(&self, png: &[u8]) -> Result<()>;
    /// Atomic compound write of text + PNG. Defaults to writing the PNG alone for legacy fakes.
    fn write_text_and_png(&self, text: &str, png: &[u8]) -> Result<()> {
        let _ = text;
        self.write_png(png)
    }
    /// Local file paths on the clipboard (`CF_HDROP`). Empty when none.
    fn read_files(&self) -> Result<Vec<PathBuf>> {
        Ok(Vec::new())
    }
    /// Places local file paths on the clipboard (`CF_HDROP`).
    fn write_files(&self, _paths: &[PathBuf]) -> Result<()> {
        bail!("file clipboard not supported by this backend")
    }
}

/// This PC's clipboard.
#[cfg(not(any(test, feature = "test-support")))]
struct System;
#[cfg(not(any(test, feature = "test-support")))]
impl Clipboard for System {
    fn sequence(&self) -> u32 {
        butterpollo_win_io::clipboard::sequence()
    }
    fn read(&self) -> Result<String> {
        butterpollo_win_io::clipboard::read()
    }
    fn read_png(&self, max_bytes: usize) -> Result<Option<Vec<u8>>> {
        butterpollo_win_io::clipboard::read_png(max_bytes)
    }
    fn write(&self, text: &str) -> Result<()> {
        butterpollo_win_io::clipboard::write(text)
    }
    fn write_png(&self, png: &[u8]) -> Result<()> {
        butterpollo_win_io::clipboard::write_png(png)
    }
    fn write_text_and_png(&self, text: &str, png: &[u8]) -> Result<()> {
        butterpollo_win_io::clipboard::write_text_and_png(text, png)
    }
    fn read_files(&self) -> Result<Vec<PathBuf>> {
        butterpollo_win_io::clipboard::read_files()
    }
    fn write_files(&self, paths: &[PathBuf]) -> Result<()> {
        butterpollo_win_io::clipboard::write_files(paths)
    }
}
#[cfg(not(any(test, feature = "test-support")))]
fn system() -> impl Clipboard {
    System
}
/// Tests never touch the clipboard of the PC running them.
#[cfg(any(test, feature = "test-support"))]
fn system() -> impl Clipboard {
    tests::FAKE.clone()
}

/// The device's copies for the worker. Only the newest waits: it replaces
/// one the worker has not taken yet, so a device sending faster than the
/// clipboard takes them holds one copy here rather than all of them.
#[derive(Default)]
struct Inbox {
    /// The waiting copy, and whether the peer has gone.
    slot: Mutex<(Option<Item>, bool)>,
    ready: Condvar,
    /// Shared shutdown signal observed by async file materialization threads
    /// before and right after registering each chunk pull ticket.
    closed: Arc<AtomicBool>,
}
/// The peer has gone, and no copy waits.
#[derive(Debug, PartialEq)]
struct Closed;
impl Inbox {
    fn put(&self, item: Item) {
        self.slot.lock().unwrap().0 = Some(item);
        self.ready.notify_one();
    }
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.slot.lock().unwrap().1 = true;
        self.ready.notify_one();
    }
    /// The waiting copy, after up to `timeout` for one.
    fn take(&self, timeout: Duration) -> Result<Option<Item>, Closed> {
        let slot = self.slot.lock().unwrap();
        let (mut slot, _) = self
            .ready
            .wait_timeout_while(slot, timeout, |(item, closed)| item.is_none() && !*closed)
            .unwrap();
        match slot.0.take() {
            Some(item) => Ok(Some(item)),
            None if slot.1 => Err(Closed),
            None => Ok(None),
        }
    }
}
/// The control loop's end of an [`Inbox`]: closes it and cancels pending chunk pull tickets
/// when the peer goes, so the worker exits immediately instead of waiting on a chunk timeout.
struct Mailbox {
    inbox: Arc<Inbox>,
    device_uuid: String,
}
impl Drop for Mailbox {
    fn drop(&mut self) {
        self.inbox.close();
        CLIPBOARD_BLOBS.cancel_device_tickets(&self.device_uuid);
    }
}

/// A peer's clipboard sync, in the control loop.
#[derive(Default)]
pub(crate) struct PeerSync {
    /// The worker's inbox of the device's copies, from the first frame.
    worker: Option<Mailbox>,
    /// Outbound clipboard frames (PC copies, compound bursts, chunk requests), shared with worker.
    outbox: Arc<Outbox>,
    /// Tokens of the PC's copies sent, with when.
    sent: VecDeque<(u32, Instant)>,
    /// Most recent inbound text frame sharing a non-zero token, so a following image
    /// frame with the same token upgrades into one compound `TextAndPng` write.
    pending_compound: Option<(u32, String, Instant)>,
    /// [`Refused::bit`]s warned about once.
    warned: u32,
}

/// Outbound clipboard frames shared between the worker and the control loop.
#[derive(Default)]
struct Outbox {
    frames: Mutex<VecDeque<Frame>>,
    queued: AtomicBool,
}

impl Outbox {
    fn put(&self, frame: Frame) {
        let mut q = self.frames.lock().unwrap();
        if q.len() >= OUTBOX_LIMIT {
            // Never evict pending file chunk requests when text/image bursts overflow the queue;
            // evict the oldest non-chunk-request entry instead.
            if let Some(pos) = q.iter().position(|f| f.kind != KIND_FILE_CHUNK_REQ) {
                q.remove(pos);
            } else if frame.kind != KIND_FILE_CHUNK_REQ {
                return;
            }
        }
        q.push_back(frame);
        self.queued.store(true, Ordering::Release);
    }

    fn take(&self) -> Option<Frame> {
        let mut q = self.frames.lock().unwrap();
        let taken = q.pop_front();
        if q.is_empty() {
            self.queued.store(false, Ordering::Release);
        }
        taken
    }

    fn queued(&self) -> bool {
        self.queued.load(Ordering::Acquire)
    }
}

impl PeerSync {
    /// Takes a frame from the device (0x5508): starts the worker on the first, and puts its
    /// item on the clipboard. A refusal is warned about once per peer and kind.
    pub(crate) fn receive(
        &mut self,
        s: &Session,
        payload: &[u8],
        allowed: Allowed,
        wake: &Arc<UdpSocket>,
    ) {
        let accepted = self.accept(payload, &allowed, Instant::now());
        if !matches!(
            accepted,
            Accepted::Invalid | Accepted::Refused(Refused::Nothing)
        ) && self.worker.is_none()
        {
            tracing::info!(
                client = %s.launch.client.name,
                write = allowed.write,
                read = allowed.read,
                images = allowed.png.is_some(),
                files_read = allowed.files_read,
                files_write = allowed.files_write,
                "clipboard sync"
            );
            let inbox = Arc::new(Inbox::default());
            let items = Mailbox {
                inbox: inbox.clone(),
                device_uuid: s.launch.client.uuid.clone(),
            };
            let worker = inbox;
            let mut watch = Watch::for_device(
                system(),
                allowed,
                s.launch.client.uuid.clone(),
                s.launch.id.clone(),
            );
            watch.closed = worker.closed.clone();
            let outbox = self.outbox.clone();
            let (client, warnings, wake) = (
                s.launch.client.name.clone(),
                s.launch.warnings.clone(),
                wake.clone(),
            );
            match std::thread::Builder::new()
                .name("clipboard sync".into())
                .spawn(move || run(watch, worker, outbox, wake, &client, &warnings))
            {
                Ok(_) => self.worker = Some(items),
                Err(e) => {
                    tracing::warn!(error = %e, "clipboard sync worker not started");
                    s.launch.warnings.set(
                        WARNING,
                        format!(
                            "Clipboard sync is off for this stream: its worker did not start ({e})."
                        ),
                    );
                }
            }
        }
        match accepted {
            Accepted::Nothing => {}
            Accepted::Invalid => {
                tracing::debug!(len = payload.len(), "invalid clipboard sync frame")
            }
            Accepted::Write(item) => {
                if let Some(worker) = &self.worker {
                    worker.inbox.put(item);
                }
            }
            Accepted::Refused(refused) => {
                if self.warned & refused.bit() != 0 {
                    return;
                }
                self.warned |= refused.bit();
                tracing::warn!(
                    client = %s.launch.client.name,
                    ?refused,
                    "clipboard sync refused: {}",
                    refused.reason()
                );
                if matches!(refused, Refused::Nothing | Refused::Write) {
                    s.launch.warnings.set(
                        WARNING,
                        "The device's copies do not reach this PC's clipboard: it lacks the clipboard permission here.",
                    );
                }
            }
        }
    }

    /// What a frame from the device asks for, `now` dropping old tokens.
    fn accept(&mut self, payload: &[u8], allowed: &Allowed, now: Instant) -> Accepted {
        let Some(frame) = Frame::decode(payload) else {
            return Accepted::Invalid;
        };
        self.sent
            .retain(|(_, at)| now.saturating_duration_since(*at) < ECHO);
        if self.sent.iter().any(|(token, _)| *token == frame.token) {
            return Accepted::Nothing;
        }
        if let Some((_, _, at)) = &self.pending_compound
            && now.saturating_duration_since(*at) >= COMPOUND_WINDOW
        {
            self.pending_compound = None;
        }
        match inbound(frame, allowed) {
            Ok(None) => Accepted::Nothing,
            Ok(Some((token, item))) => {
                let item = match item {
                    Item::Text(text) => {
                        if token != 0 {
                            self.pending_compound = Some((token, text.clone(), now));
                        } else {
                            self.pending_compound = None;
                        }
                        Item::Text(text)
                    }
                    Item::Png(png) => {
                        if token != 0
                            && self
                                .pending_compound
                                .as_ref()
                                .is_some_and(|(t, _, _)| *t == token)
                        {
                            let (_, text, _) = self.pending_compound.take().unwrap();
                            Item::TextAndPng { text, png }
                        } else {
                            self.pending_compound = None;
                            Item::Png(png)
                        }
                    }
                    Item::BlobRef { reference, .. } => {
                        let compound_text = if token != 0
                            && reference.mime == MIME_PNG
                            && self
                                .pending_compound
                                .as_ref()
                                .is_some_and(|(t, _, _)| *t == token)
                        {
                            self.pending_compound.take().map(|(_, text, _)| text)
                        } else {
                            self.pending_compound = None;
                            None
                        };
                        Item::BlobRef {
                            reference,
                            compound_text,
                        }
                    }
                    other => {
                        self.pending_compound = None;
                        other
                    }
                };
                Accepted::Write(item)
            }
            Err(refused) => Accepted::Refused(refused),
        }
    }

    /// The PC's newest copy as a frame to send, its token kept for [`ECHO`]. `may_read` is
    /// asked for each copy, not once for the stream: a guest made view only (or that lost its
    /// keyboard-and-mouse permission) gets no more of the PC's copies, and the copy is dropped.
    pub(crate) fn take(
        &mut self,
        now: Instant,
        may_read: impl FnOnce() -> bool,
    ) -> Option<Vec<u8>> {
        let frame = self.outbox.take()?;
        if !may_read() {
            return None;
        }
        if frame.kind != KIND_FILE_CHUNK_REQ {
            if self.sent.len() == ECHO_TOKENS {
                self.sent.pop_front();
            }
            self.sent.push_back((frame.token, now));
        }
        frame.encode()
    }

    /// Whether the control loop should look for a copy.
    pub(crate) fn queued(&self) -> bool {
        self.outbox.queued()
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests;

#[cfg(test)]
mod outbox_tests {
    use super::*;

    #[test]
    fn outbox_never_evicts_file_chunk_requests_under_copy_bursts() {
        let outbox = Outbox::default();
        outbox.put(Frame {
            kind: KIND_FILE_CHUNK_REQ,
            token: 0,
            payload: b"chunk-req-1".to_vec(),
        });
        for i in 1..=(OUTBOX_LIMIT * 2) {
            outbox.put(Frame {
                kind: KIND_TEXT,
                token: i as u32,
                payload: format!("copy-{i}").into_bytes(),
            });
        }
        let mut saw_chunk_req = false;
        let mut count = 0;
        while let Some(frame) = outbox.take() {
            count += 1;
            if frame.kind == KIND_FILE_CHUNK_REQ {
                assert_eq!(frame.payload, b"chunk-req-1");
                saw_chunk_req = true;
            }
        }
        assert!(
            saw_chunk_req,
            "file chunk request must survive text/image bursts"
        );
        assert_eq!(count, OUTBOX_LIMIT);

        // When saturated strictly with chunk requests, a text burst must not evict any of them.
        for i in 0..OUTBOX_LIMIT {
            outbox.put(Frame {
                kind: KIND_FILE_CHUNK_REQ,
                token: 0,
                payload: format!("req-{i}").into_bytes(),
            });
        }
        outbox.put(Frame {
            kind: KIND_TEXT,
            token: 99,
            payload: b"text".to_vec(),
        });
        let q = outbox.frames.lock().unwrap();
        assert_eq!(q.len(), OUTBOX_LIMIT);
        assert!(q.iter().all(|f| f.kind == KIND_FILE_CHUNK_REQ));
    }
}
