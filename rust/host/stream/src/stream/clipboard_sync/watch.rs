//! Clipboard watcher worker, echo-suppression hash cache, and chunked file offer materializer.

use std::collections::VecDeque;
use std::io::Write;
use std::net::UdpSocket;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use butterpollo_session::clipboard_image::{self, ImageError};
use butterpollo_session::session::Warnings;
use rubylight_protocol::clipboard_sync::{
    DEFAULT_FILE_CHUNK_BYTES, FileChunkRequest, FileOffer, Frame, INLINE_THRESHOLD_BYTES,
    KIND_FILE_CHUNK_REQ, KIND_FILES, KIND_PNG, KIND_REF, KIND_TEXT, MAX_BLOB_BYTES,
    MAX_PAYLOAD_BYTES, MIME_FILE_OFFER, MIME_PNG, content_hash_bytes, content_hash_file_offer,
    content_hash_rgba, content_hash_text,
};

use super::super::clipboard_blobs::{CLIPBOARD_BLOBS, StagingGuard};
use super::{Allowed, Clipboard, Closed, ECHO, ECHO_TOKENS, Inbox, Item, Outbox, POLL, WARNING};

/// Computes canonical pixel hash for PNG bytes (falling back to byte hash if decode fails).
fn png_content_hash(png: &[u8]) -> u64 {
    match clipboard_image::decode_png(png) {
        Ok(img) => content_hash_rgba(img.width, img.height, &img.rgba),
        Err(_) => content_hash_bytes(KIND_PNG, png),
    }
}

/// Bounded echo-suppression cache keyed by canonical content/pixel hashes.
#[derive(Default)]
struct HashEchoCache {
    entries: VecDeque<(u64, Instant)>,
}

impl HashEchoCache {
    fn record(&mut self, hash: u64, now: Instant) {
        self.prune(now);
        if self.entries.iter().any(|(h, _)| *h == hash) {
            return;
        }
        if self.entries.len() >= ECHO_TOKENS {
            self.entries.pop_front();
        }
        self.entries.push_back((hash, now));
    }

    fn contains(&mut self, hash: u64, now: Instant) -> bool {
        self.prune(now);
        self.entries.iter().any(|(h, _)| *h == hash)
    }

    fn prune(&mut self, now: Instant) {
        self.entries
            .retain(|(_, at)| now.saturating_duration_since(*at) < ECHO);
    }
}

/// A file offer downloading on its own thread (see [`Watch::write`]), with the
/// item it was queued for, so the poll worker can tell a superseded offer apart.
pub(super) struct PendingFiles {
    pub(super) rx: std::sync::mpsc::Receiver<Result<(StagingGuard, Vec<PathBuf>)>>,
    pub(super) resolved: Item,
}

/// The worker's view of the clipboard.
pub(super) struct Watch<C> {
    clipboard: C,
    allowed: Allowed,
    device_uuid: String,
    session_id: String,
    /// The change count last seen; the clipboard's content then is not sent.
    pub(super) seen: u32,
    /// Per-session random mask XORed into sequence tokens on outgoing frames.
    token_salt: u32,
    /// The item last synced either way, which is not synced again.
    pub(super) last: Option<Item>,
    /// Canonical content/pixel hashes written recently (survives DIBV5 re-encoding).
    recent_hashes: HashEchoCache,
    /// Active temp-staging directory for client-copied files materialized on this PC.
    staging: Option<StagingGuard>,
    /// A file offer still downloading on its own thread; at most one at a time.
    pub(super) pending_files: Option<PendingFiles>,
    /// Per-offer cancel flag paired with [`Self::pending_files`], set immediately when a newer
    /// text, image, or file offer supersedes the in-flight download. Kept on `Watch` so
    /// [`PendingFiles`] keeps its existing struct literal shape.
    pending_files_cancel: Option<Arc<AtomicBool>>,
    /// Set by `Mailbox::drop` so background chunk downloads abort immediately.
    pub(super) closed: Arc<AtomicBool>,
    /// Whether an item too large to send was warned about.
    warned_large: bool,
    /// Whether a copy kept back for want of the read permission was warned about.
    warned_unread: bool,
}

impl<C: Clipboard> Watch<C> {
    #[cfg(test)]
    pub(super) fn new(clipboard: C, allowed: Allowed) -> Self {
        Self::for_device(
            clipboard,
            allowed,
            "test-device".into(),
            "test-session".into(),
        )
    }

    /// From the clipboard as it is now, which stays on this PC.
    pub(super) fn for_device(
        clipboard: C,
        allowed: Allowed,
        device_uuid: String,
        session_id: String,
    ) -> Self {
        let seen = clipboard.sequence();
        let token_salt = loop {
            let candidate = rand::random::<u32>();
            if candidate != 0 {
                break candidate;
            }
        };
        Self {
            clipboard,
            allowed,
            device_uuid,
            session_id,
            seen,
            token_salt,
            last: None,
            recent_hashes: HashEchoCache::default(),
            staging: None,
            pending_files: None,
            pending_files_cancel: None,
            closed: Arc::new(AtomicBool::new(false)),
            warned_large: false,
            warned_unread: false,
        }
    }

    fn next_token(&self, sequence: u32) -> u32 {
        let t = sequence ^ self.token_salt;
        if t == 0 { 1 } else { t }
    }

    /// Cancels and clears any in-flight file offer download immediately so a newer copy
    /// (text, image, or replacement file offer) never blocks behind it.
    fn cancel_pending_files(&mut self) {
        if let Some(cancel) = self.pending_files_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        if self.pending_files.take().is_some() {
            CLIPBOARD_BLOBS.cancel_device_tickets(&self.device_uuid);
        }
    }

    /// Puts the device's copy on the clipboard, unless it is what was last synced.
    pub(super) fn write(
        &mut self,
        item: Item,
        outbox: Option<Arc<Outbox>>,
        wake: Option<Arc<UdpSocket>>,
    ) -> Result<()> {
        let now = Instant::now();
        let resolved = match item {
            Item::BlobRef {
                reference,
                compound_text,
            } => {
                let Some((mime, data)) = CLIPBOARD_BLOBS.get_blob(&self.device_uuid, &reference.id)
                else {
                    bail!("clipboard blob {} not found for device", reference.id);
                };
                if mime != reference.mime {
                    bail!(
                        "clipboard blob {} mime mismatch: stored {mime:?}, reference {:?}",
                        reference.id,
                        reference.mime
                    );
                }
                if mime == MIME_PNG {
                    if let Some(text) = compound_text {
                        Item::TextAndPng { text, png: data }
                    } else {
                        Item::Png(data)
                    }
                } else if mime == MIME_FILE_OFFER {
                    let Some(offer) = FileOffer::decode_json(&data) else {
                        bail!(
                            "clipboard blob {} contained invalid file offer",
                            reference.id
                        );
                    };
                    Item::Files(offer)
                } else {
                    bail!("unsupported clipboard blob mime {mime:?}");
                }
            }
            other => other,
        };

        if self.last.as_ref() == Some(&resolved) {
            return Ok(());
        }
        match &resolved {
            Item::Text(text) => {
                self.recent_hashes.record(content_hash_text(text), now);
                self.clipboard.write(text)?;
                self.cancel_pending_files();
                self.staging = None;
            }
            Item::Png(png) => {
                self.recent_hashes.record(png_content_hash(png), now);
                self.clipboard.write_png(png)?;
                self.cancel_pending_files();
                self.staging = None;
            }
            Item::TextAndPng { text, png } => {
                self.recent_hashes.record(content_hash_text(text), now);
                self.recent_hashes.record(png_content_hash(png), now);
                self.clipboard.write_text_and_png(text, png)?;
                self.cancel_pending_files();
                self.staging = None;
            }
            Item::Files(offer) => {
                let (Some(outbox), Some(wake)) = (outbox, wake) else {
                    bail!("cannot materialize file offer without control channel");
                };
                if !offer.validate() {
                    bail!("invalid clipboard file offer");
                }
                self.cancel_pending_files();
                self.recent_hashes
                    .record(content_hash_file_offer(offer), now);
                // Materializing pulls chunk after chunk from the device, however
                // slowly it answers: on its own thread, so text and image copies
                // keep flowing behind it instead of queueing for hours. The poll
                // worker applies the finished download (apply_materialized), unless
                // a newer copy has since replaced this one.
                let (tx, rx) = std::sync::mpsc::channel();
                let device_uuid = self.device_uuid.clone();
                let session_id = self.session_id.clone();
                let offer = offer.clone();
                let closed = self.closed.clone();
                let cancel = Arc::new(AtomicBool::new(false));
                let thread_cancel = cancel.clone();
                let spawned = std::thread::Builder::new()
                    .name("clipboard files".into())
                    .spawn(move || {
                        let result = materialize_client_offer_cancellable(
                            &device_uuid,
                            &session_id,
                            &offer,
                            &outbox,
                            &wake,
                            &closed,
                            &thread_cancel,
                        );
                        let _ = tx.send(result);
                    });
                spawned.map_err(|e| {
                    anyhow::anyhow!("could not start the clipboard file download: {e}")
                })?;
                self.pending_files_cancel = Some(cancel);
                self.pending_files = Some(PendingFiles {
                    rx,
                    resolved: resolved.clone(),
                });
            }
            Item::BlobRef { .. } => unreachable!(),
        }
        self.seen = self.clipboard.sequence();
        self.last = Some(resolved);
        Ok(())
    }

    /// Applies a finished file download from its thread: the guard becomes the
    /// staging one and the files go on the clipboard, unless a newer copy has
    /// superseded this offer meanwhile (then the staged files are dropped).
    pub(super) fn apply_materialized(&mut self) {
        let result = {
            let Some(pending) = &self.pending_files else {
                return;
            };
            pending.rx.try_recv()
        };
        match result {
            Ok(Ok((guard, top_paths))) => {
                let pending = self.pending_files.take().expect("checked above");
                self.pending_files_cancel = None;
                if self.last.as_ref() == Some(&pending.resolved) {
                    match self.clipboard.write_files(&top_paths) {
                        Ok(()) => {
                            self.staging = Some(guard);
                            self.seen = self.clipboard.sequence();
                            if let Item::Files(offer) = &pending.resolved {
                                self.recent_hashes
                                    .record(content_hash_file_offer(offer), Instant::now());
                            }
                        }
                        Err(e) => tracing::warn!(
                            client = %self.device_uuid,
                            error = %format!("{e:#}"),
                            "clipboard sync: the device's files could not be put on the clipboard"
                        ),
                    }
                }
            }
            Ok(Err(e)) => {
                self.pending_files = None;
                self.pending_files_cancel = None;
                tracing::warn!(
                    client = %self.device_uuid,
                    error = %format!("{e:#}"),
                    "clipboard sync: the device's files could not be downloaded"
                );
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.pending_files = None;
                self.pending_files_cancel = None;
            }
        }
    }

    /// Polls the PC's clipboard for a new copy and returns 0, 1, or 2 frames (a compound
    /// text+image copy emits `[KIND_TEXT, KIND_PNG|KIND_REF]` sharing one non-zero token).
    pub(super) fn poll_frames(&mut self) -> Result<Vec<Frame>> {
        let sequence = self.clipboard.sequence();
        if sequence == self.seen {
            return Ok(Vec::new());
        }
        if !self.allowed.read {
            self.seen = sequence;
            self.last = None;
            bail!(Unread);
        }
        let now = Instant::now();
        let token = self.next_token(sequence);

        // 1. OS clipboard files (`CF_HDROP`), when permitted.
        if self.allowed.files_read {
            let files = self.clipboard.read_files()?;
            if !files.is_empty() {
                self.seen = sequence;
                let (offer, offer_paths) = CLIPBOARD_BLOBS.collect_host_offer(&files)?;
                let hash = content_hash_file_offer(&offer);
                let same_last = matches!(
                    self.last.as_ref(),
                    Some(Item::Files(prev)) if content_hash_file_offer(prev) == hash
                );
                if self.recent_hashes.contains(hash, now) || same_last {
                    return Ok(Vec::new());
                }
                CLIPBOARD_BLOBS.store_host_offer(&self.device_uuid, &offer, offer_paths);
                self.last = Some(Item::Files(offer.clone()));
                let json = offer.encode_json().unwrap_or_default().into_bytes();
                let frame = if json.len() <= INLINE_THRESHOLD_BYTES {
                    Frame {
                        kind: KIND_FILES,
                        token,
                        payload: json,
                    }
                } else {
                    let blob = CLIPBOARD_BLOBS.insert_blob(
                        &self.device_uuid,
                        MIME_FILE_OFFER,
                        json,
                        1024 * 1024,
                    )?;
                    Frame {
                        kind: KIND_REF,
                        token,
                        payload: blob.encode_json().unwrap_or_default().into_bytes(),
                    }
                };
                return Ok(vec![frame]);
            }
        }

        // 2. Read text and (if enabled) image.
        let text = self.clipboard.read()?;
        let png = if let Some(max) = self.allowed.png {
            match self.clipboard.read_png(max) {
                Ok(png) => png,
                Err(e) if e.downcast_ref().is_some_and(ImageError::too_large) => {
                    if text.is_empty() {
                        self.seen = sequence;
                        self.last = None;
                        bail!(Large(max));
                    }
                    None
                }
                Err(e) if e.downcast_ref::<ImageError>().is_some() => {
                    // Deterministic unsupported/malformed clipboard bitmap: advance `seen`
                    // so the 250 ms poll loop does not spin re-decoding the same broken image.
                    if text.is_empty() {
                        self.seen = sequence;
                        self.last = None;
                        return Err(e);
                    }
                    None
                }
                Err(e) if text.is_empty() => return Err(e),
                Err(_) => None,
            }
        } else {
            None
        };

        let mut frames = Vec::new();
        match (!text.is_empty(), png) {
            (true, Some(png)) if text.len() <= MAX_PAYLOAD_BYTES => {
                let th = content_hash_text(&text);
                let ph = png_content_hash(&png);
                self.seen = sequence;
                let item = Item::TextAndPng {
                    text: text.clone(),
                    png: png.clone(),
                };
                if (self.recent_hashes.contains(th, now) && self.recent_hashes.contains(ph, now))
                    || self.last.as_ref() == Some(&item)
                {
                    return Ok(Vec::new());
                }
                self.last = Some(item);
                // Token-grouped compound burst: inline text first, image second.
                frames.push(Frame {
                    kind: KIND_TEXT,
                    token,
                    payload: text.into_bytes(),
                });
                frames.push(self.encode_png_frame(token, png)?);
            }
            (true, _) => {
                if text.len() > MAX_PAYLOAD_BYTES {
                    self.seen = sequence;
                    self.last = None;
                    bail!(Large(text.len()));
                }
                let th = content_hash_text(&text);
                self.seen = sequence;
                let item = Item::Text(text.clone());
                if self.recent_hashes.contains(th, now) || self.last.as_ref() == Some(&item) {
                    return Ok(Vec::new());
                }
                self.last = Some(item);
                frames.push(Frame {
                    kind: KIND_TEXT,
                    token,
                    payload: text.into_bytes(),
                });
            }
            (false, Some(png)) => {
                let ph = png_content_hash(&png);
                self.seen = sequence;
                let item = Item::Png(png.clone());
                if self.recent_hashes.contains(ph, now) || self.last.as_ref() == Some(&item) {
                    return Ok(Vec::new());
                }
                self.last = Some(item);
                frames.push(self.encode_png_frame(token, png)?);
            }
            (false, None) => {
                self.seen = sequence;
                self.last = None;
            }
        }
        Ok(frames)
    }

    #[cfg(test)]
    pub(super) fn poll(&mut self) -> Result<Option<Frame>> {
        Ok(self.poll_frames()?.into_iter().next())
    }

    fn encode_png_frame(&self, token: u32, png: Vec<u8>) -> Result<Frame> {
        if png.len() <= INLINE_THRESHOLD_BYTES {
            return Ok(Frame {
                kind: KIND_PNG,
                token,
                payload: png,
            });
        }
        let max = self.allowed.png.unwrap_or(MAX_BLOB_BYTES);
        let blob = CLIPBOARD_BLOBS.insert_blob(&self.device_uuid, MIME_PNG, png, max)?;
        Ok(Frame {
            kind: KIND_REF,
            token,
            payload: blob.encode_json().unwrap_or_default().into_bytes(),
        })
    }
}

/// How long one file offer may take to arrive before it is dropped: at a drip
/// rate a large offer would otherwise tie its thread up for hours.
const MAX_MATERIALIZE_AGE: Duration = Duration::from_secs(300);

/// Pulls all files in an inbound client [`FileOffer`] over `KIND_FILE_CHUNK_REQ` +
/// `POST /api/v1/file-transfer/chunk/{ticket}` into a private [`StagingGuard`] directory.
#[cfg(test)]
pub(super) fn materialize_client_offer(
    device_uuid: &str,
    session_id: &str,
    offer: &FileOffer,
    outbox: &Outbox,
    wake: &UdpSocket,
    closed: &AtomicBool,
) -> Result<(StagingGuard, Vec<PathBuf>)> {
    let cancel = AtomicBool::new(false);
    materialize_client_offer_cancellable(
        device_uuid,
        session_id,
        offer,
        outbox,
        wake,
        closed,
        &cancel,
    )
}

/// Variant of [`materialize_client_offer`] accepting a per-offer `cancel` flag set when a newer
/// clipboard offer supersedes this download.
pub(super) fn materialize_client_offer_cancellable(
    device_uuid: &str,
    session_id: &str,
    offer: &FileOffer,
    outbox: &Outbox,
    wake: &UdpSocket,
    closed: &AtomicBool,
    cancel: &AtomicBool,
) -> Result<(StagingGuard, Vec<PathBuf>)> {
    if !offer.validate() {
        bail!("invalid clipboard file offer");
    }
    let cancelled = || closed.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst);
    let guard = StagingGuard::create(session_id, &offer.id)?;
    let started = Instant::now();
    for (idx, entry) in offer.files.iter().enumerate() {
        if cancelled() {
            bail!("clipboard sync session closed or offer superseded");
        }
        if entry.dir {
            let dest = guard.safe_join(&entry.path)?;
            let rel = dest
                .strip_prefix(guard.root())
                .map_err(|_| anyhow::anyhow!("clipboard staging path escaped root"))?;
            guard.ensure_subdir(rel)?;
            continue;
        }
        let mut file = guard.create_staged_file(&entry.path)?;
        let mut offset: u64 = 0;
        while offset < entry.size {
            if cancelled() {
                bail!("clipboard sync session closed or offer superseded");
            }
            if started.elapsed() > MAX_MATERIALIZE_AGE {
                bail!("clipboard file download is taking too long; dropped");
            }
            let remaining = entry.size - offset;
            let req_len = remaining.min(DEFAULT_FILE_CHUNK_BYTES as u64) as usize;
            let (ticket, rx) = CLIPBOARD_BLOBS.register_chunk_ticket(device_uuid, req_len);
            if cancelled() {
                let _ = CLIPBOARD_BLOBS.complete_chunk_ticket(
                    device_uuid,
                    &ticket,
                    Err("session closed or offer superseded".into()),
                );
                bail!("clipboard sync session closed or offer superseded");
            }
            let req = FileChunkRequest {
                ticket,
                id: offer.id.clone(),
                index: idx as u32,
                offset,
                length: req_len as u32,
            };
            let payload = req
                .encode_json()
                .ok_or_else(|| anyhow::anyhow!("failed to encode file chunk request"))?
                .into_bytes();
            outbox.put(Frame {
                kind: KIND_FILE_CHUNK_REQ,
                token: 0,
                payload,
            });
            let _ = wake.send(&[1]);
            // 30 s base + time at 64 KiB/s for this chunk, matching Foundation Sunshine #1385.
            let timeout = Duration::from_secs(30 + (req_len as u64).div_ceil(65_536));
            let chunk = rx
                .recv_timeout(timeout)
                .map_err(|_| anyhow::anyhow!("timed out waiting for clipboard file chunk"))?
                .map_err(|err| anyhow::anyhow!("client file chunk error: {err}"))?;
            if chunk.len() != req_len {
                bail!(
                    "clipboard file chunk length mismatch: expected {req_len}, got {}",
                    chunk.len()
                );
            }
            file.write_all(&chunk)?;
            offset += chunk.len() as u64;
        }
    }
    let top_paths = guard.top_level_paths(offer)?;
    Ok((guard, top_paths))
}

/// A copy too large for one frame: over this many bytes.
#[derive(Debug)]
pub(super) struct Large(usize);
impl std::fmt::Display for Large {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the copy is over {} bytes", self.0)
    }
}
impl std::error::Error for Large {}

/// A copy on the PC kept back: the device lacks "Read the clipboard" here.
#[derive(Debug)]
pub(super) struct Unread;
impl std::fmt::Display for Unread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the device may not read the clipboard here")
    }
}
impl std::error::Error for Unread {}

/// The worker: until the peer goes, puts the device's copies on the clipboard and notes the
/// PC's in `outbox`, waking the control loop.
pub(super) fn run<C: Clipboard>(
    mut watch: Watch<C>,
    items: Arc<Inbox>,
    outbox: Arc<Outbox>,
    wake: Arc<UdpSocket>,
    client: &str,
    warnings: &Warnings,
) {
    // Failures are warned about once until the clipboard works again.
    let (mut write_failed, mut read_failed) = (false, false);
    loop {
        match items.take(POLL) {
            Ok(Some(item)) => match watch.write(item, Some(outbox.clone()), Some(wake.clone())) {
                Ok(()) => write_failed = false,
                Err(e) if !write_failed => {
                    write_failed = true;
                    tracing::warn!(client, error = %format!("{e:#}"), "clipboard sync: the device's copy was not put on the clipboard");
                }
                Err(_) => {}
            },
            Ok(None) => {}
            Err(Closed) => return,
        }
        watch.apply_materialized();
        match watch.poll_frames() {
            Ok(frames) => {
                if !frames.is_empty() {
                    read_failed = false;
                    for frame in frames {
                        outbox.put(frame);
                    }
                    let _ = wake.send(&[1]);
                }
                // A copy read cleanly again: the too-large and unreadable
                // warnings no longer hold, so they go and may be raised again.
                if watch.warned_large || watch.warned_unread {
                    watch.warned_large = false;
                    watch.warned_unread = false;
                    warnings.clear(WARNING);
                }
            }
            Err(e) if e.downcast_ref::<Large>().is_some() => {
                if !watch.warned_large {
                    watch.warned_large = true;
                    tracing::warn!(client, error = %e, "clipboard sync: the PC's copy is too large to send; use the device's clipboard button");
                    warnings.set(
                        WARNING,
                        format!("A copy on this PC did not reach the device: {e}. Larger ones go by the device's clipboard button."),
                    );
                }
            }
            Err(e) if e.downcast_ref::<Unread>().is_some() => {
                if !watch.warned_unread {
                    watch.warned_unread = true;
                    tracing::warn!(
                        client,
                        "clipboard sync refused: a copy on this PC was not sent: {e}"
                    );
                    warnings.set(
                        WARNING,
                        "This PC's copies do not reach the device: it lacks the permission to read the clipboard here.",
                    );
                }
            }
            Err(e) if !read_failed => {
                read_failed = true;
                tracing::warn!(client, error = %format!("{e:#}"), "clipboard sync: the PC's clipboard could not be read");
            }
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod supersede_tests {
    use super::*;
    use crate::stream::clipboard_sync::tests::Fake;
    use rubylight_protocol::clipboard_sync::FileOfferEntry;

    fn offer(id_byte: u8, size: u64) -> FileOffer {
        FileOffer {
            version: FileOffer::VERSION,
            id: format!("{id_byte:02x}").repeat(32),
            source: "clipboard".into(),
            total_size: size,
            expires_in: 3600,
            files: vec![FileOfferEntry {
                path: "file.bin".into(),
                size,
                dir: false,
                mtime: 0,
            }],
        }
    }

    #[test]
    fn newer_copy_or_file_offer_cancels_previous_pending_offer_immediately() {
        let fake = Fake::default();
        let allowed = Allowed {
            write: true,
            read: true,
            png: None,
            files_read: true,
            files_write: true,
        };
        let mut watch =
            Watch::for_device(fake.clone(), allowed, "dev-sup".into(), "sess-sup".into());
        let outbox = Arc::new(Outbox::default());
        let wake_rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let wake = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
        wake.connect(wake_rx.local_addr().unwrap()).unwrap();

        // Start first offer.
        watch
            .write(
                Item::Files(offer(0x11, 1024)),
                Some(outbox.clone()),
                Some(wake.clone()),
            )
            .unwrap();
        let cancel_1 = watch
            .pending_files_cancel
            .clone()
            .expect("first offer has cancel flag");
        assert!(!cancel_1.load(Ordering::SeqCst));

        // Newer file offer immediately cancels the first and replaces pending_files without blocking.
        watch
            .write(
                Item::Files(offer(0x22, 2048)),
                Some(outbox.clone()),
                Some(wake.clone()),
            )
            .unwrap();
        assert!(cancel_1.load(Ordering::SeqCst));
        let cancel_2 = watch
            .pending_files_cancel
            .clone()
            .expect("second offer has cancel flag");
        assert!(!cancel_2.load(Ordering::SeqCst));

        // Newer text copy immediately cancels the second offer and clears pending_files.
        watch.write(Item::Text("newer".into()), None, None).unwrap();
        assert!(cancel_2.load(Ordering::SeqCst));
        assert!(watch.pending_files.is_none());
        assert!(watch.pending_files_cancel.is_none());
        assert_eq!(fake.read().unwrap(), "newer");
    }
}
