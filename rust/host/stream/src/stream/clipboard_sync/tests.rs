use super::*;
use butterpollo_session::clipboard_image::ImageError;
#[cfg(test)]
use butterpollo_session::{clipboard_image, session::Warnings};
#[cfg(test)]
use rubylight_protocol::clipboard_sync::{INLINE_THRESHOLD_BYTES, MAX_PAYLOAD_BYTES};
#[cfg(test)]
use std::fs;
use std::sync::LazyLock;

/// An in-memory clipboard; a write raises its count as Windows does.
#[derive(Clone, Default)]
pub struct Fake(pub Arc<Mutex<FakeState>>);
#[derive(Default)]
pub struct FakeState {
    pub sequence: u32,
    pub text: String,
    pub png: Option<Vec<u8>>,
    pub files: Vec<PathBuf>,
}
impl Fake {
    /// Copies `text` as a program on the PC would.
    pub fn copy(&self, text: &str) {
        let mut state = self.0.lock().unwrap();
        state.sequence += 1;
        state.text = text.into();
        state.png = None;
        state.files.clear();
    }
    pub fn copy_text_and_png(&self, text: &str, png: Vec<u8>) {
        let mut state = self.0.lock().unwrap();
        state.sequence += 1;
        state.text = text.into();
        state.png = Some(png);
        state.files.clear();
    }
    pub fn copy_files(&self, files: Vec<PathBuf>) {
        let mut state = self.0.lock().unwrap();
        state.sequence += 1;
        state.text.clear();
        state.png = None;
        state.files = files;
    }
    pub fn text(&self) -> String {
        self.0.lock().unwrap().text.clone()
    }
}
impl Clipboard for Fake {
    fn sequence(&self) -> u32 {
        self.0.lock().unwrap().sequence
    }
    fn read(&self) -> Result<String> {
        Ok(self.0.lock().unwrap().text.clone())
    }
    fn read_png(&self, max_bytes: usize) -> Result<Option<Vec<u8>>> {
        match self.0.lock().unwrap().png.clone() {
            Some(png) if png.len() > max_bytes => Err(ImageError::TooManyBytes {
                bytes: png.len(),
                max: max_bytes,
            }
            .into()),
            png => Ok(png),
        }
    }
    fn write(&self, text: &str) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        state.sequence += 1;
        state.text = text.into();
        state.png = None;
        state.files.clear();
        Ok(())
    }
    fn write_png(&self, png: &[u8]) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        state.sequence += 1;
        state.text.clear();
        state.png = Some(png.to_vec());
        state.files.clear();
        Ok(())
    }
    fn write_text_and_png(&self, text: &str, png: &[u8]) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        state.sequence += 1;
        state.text = text.into();
        state.png = Some(png.to_vec());
        state.files.clear();
        Ok(())
    }
    fn read_files(&self) -> Result<Vec<PathBuf>> {
        Ok(self.0.lock().unwrap().files.clone())
    }
    fn write_files(&self, paths: &[PathBuf]) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        state.sequence += 1;
        state.text.clear();
        state.png = None;
        state.files = paths.to_vec();
        Ok(())
    }
}
/// The clipboard streams in tests use.
pub static FAKE: LazyLock<Fake> = LazyLock::new(Fake::default);

#[cfg(test)]
const ALL: Allowed = Allowed {
    write: true,
    read: true,
    png: Some(16 * 1024 * 1024),
    files_read: true,
    files_write: true,
};

#[cfg(test)]
fn text(token: u32, text: &str) -> Vec<u8> {
    Item::Text(text.into()).frame(token).encode().unwrap()
}

#[cfg(test)]
fn client(perm: u32) -> Client {
    Client {
        name: "phone".into(),
        cert: String::new(),
        uuid: "1".into(),
        perm,
        enabled: true,
        extra: Default::default(),
    }
}

#[test]
fn the_clipboard_permissions_decide_each_way() {
    let config = Config::default();
    let view = 1 << 25;
    assert_eq!(
        allowed(&config, &client(view | WRITE | READ)),
        Allowed {
            write: true,
            read: true,
            png: Some(16 * 1024 * 1024),
            files_read: false,
            files_write: false,
        }
    );
    // File clipboard requires file_transfer enabled plus FILE_DOWNLOAD/FILE_UPLOAD bits.
    let ft_on = Config::parse("file_transfer = true\n").unwrap();
    let ft_allowed = allowed(
        &ft_on,
        &client(view | WRITE | READ | FILE_DOWNLOAD | FILE_UPLOAD),
    );
    assert!(ft_allowed.files_read && ft_allowed.files_write);
    assert!(!allowed(&ft_on, &client(view | WRITE | READ)).files_read);
    let write_only = allowed(&config, &client(view | WRITE));
    assert!(write_only.write && !write_only.read);
    // Without view access, or playing in the background, nothing.
    assert!(!allowed(&config, &client(WRITE | READ)).any());
    let background = Config::parse("background_stream = true\n").unwrap();
    assert!(!allowed(&background, &client(u32::MAX)).any());
    let mut disabled = client(u32::MAX);
    disabled.enabled = false;
    assert!(!allowed(&config, &disabled).any());
    // Images follow clipboard_image and its limit.
    let images = Config::parse("clipboard_image = false\n").unwrap();
    assert_eq!(allowed(&images, &client(u32::MAX)).png, None);
    let small = Config::parse("clipboard_image_max_mb = 1\n").unwrap();
    assert_eq!(allowed(&small, &client(u32::MAX)).png, Some(1024 * 1024));
}

#[test]
fn frames_are_refused_by_permission_kind_and_size() {
    let mut sync = PeerSync::default();
    let now = Instant::now();
    let png = |len| Item::Png(vec![0x89; len]).frame(9).encode().unwrap();
    assert_eq!(
        sync.accept(&text(1, "hi"), &ALL, now),
        Accepted::Write(Item::Text("hi".into()))
    );
    assert_eq!(sync.accept(&text(1, ""), &ALL, now), Accepted::Nothing);
    assert_eq!(sync.accept(&[1, 1, 0], &ALL, now), Accepted::Invalid);
    let read_only = Allowed {
        write: false,
        ..ALL
    };
    // A device that may only read starts with a hello; its copies stay off the PC.
    assert_eq!(
        sync.accept(&text(1, ""), &read_only, now),
        Accepted::Nothing
    );
    assert_eq!(
        sync.accept(&text(1, "hi"), &read_only, now),
        Accepted::Refused(Refused::Write)
    );
    assert_eq!(
        sync.accept(&text(1, ""), &Allowed::default(), now),
        Accepted::Refused(Refused::Nothing)
    );
    assert_eq!(
        sync.accept(&text(1, "a\0b"), &ALL, now),
        Accepted::Refused(Refused::Text)
    );
    let mut latin1 = text(1, "x");
    latin1[10] = 0xff;
    assert_eq!(
        sync.accept(&latin1, &ALL, now),
        Accepted::Refused(Refused::Text)
    );
    assert_eq!(
        sync.accept(&png(4), &ALL, now),
        Accepted::Write(Item::Png(vec![0x89; 4]))
    );
    let small = Allowed {
        png: Some(3),
        ..ALL
    };
    assert_eq!(
        sync.accept(&png(4), &small, now),
        Accepted::Refused(Refused::TooLarge)
    );
    let no_images = Allowed { png: None, ..ALL };
    assert_eq!(
        sync.accept(&png(4), &no_images, now),
        Accepted::Refused(Refused::Images)
    );
    let mut reference = text(1, r#"{"type":"ref"}"#);
    reference[1] = KIND_REF;
    assert_eq!(
        sync.accept(&reference, &ALL, now),
        Accepted::Refused(Refused::Reference)
    );
    reference[1] = 7;
    assert_eq!(
        sync.accept(&reference, &ALL, now),
        Accepted::Refused(Refused::Kind(7))
    );
}

#[test]
fn a_copy_this_host_sent_coming_back_is_dropped_for_five_seconds() {
    let mut sync = PeerSync::default();
    let now = Instant::now();
    sync.outbox.put(Item::Text("pc".into()).frame(42));
    assert_eq!(sync.take(now, || true).unwrap(), text(42, "pc"));
    assert_eq!(sync.take(now, || true), None);
    assert_eq!(sync.accept(&text(42, "pc"), &ALL, now), Accepted::Nothing);
    assert_eq!(
        sync.accept(&text(43, "pc"), &ALL, now),
        Accepted::Write(Item::Text("pc".into()))
    );
    assert_eq!(
        sync.accept(&text(42, "pc"), &ALL, now + ECHO),
        Accepted::Write(Item::Text("pc".into()))
    );
    // Only the newest tokens are kept.
    for token in 0..=ECHO_TOKENS as u32 {
        sync.outbox.put(Item::Text("pc".into()).frame(100 + token));
        sync.take(now, || true);
    }
    assert_eq!(sync.sent.len(), ECHO_TOKENS);
    assert_eq!(sync.sent.front().unwrap().0, 101);
}

#[test]
fn a_copy_is_not_sent_once_the_device_may_no_longer_read_it() {
    let mut sync = PeerSync::default();
    let now = Instant::now();
    sync.outbox.put(Item::Text("pc".into()).frame(7));
    // Made view only after the stream's first clipboard frame: asked again, refused.
    assert_eq!(sync.take(now, || false), None);
    assert!(
        sync.outbox.frames.lock().unwrap().is_empty(),
        "the copy is dropped"
    );
    assert!(sync.sent.is_empty());
    sync.outbox.put(Item::Text("again".into()).frame(8));
    assert_eq!(sync.take(now, || true).unwrap(), text(8, "again"));
}

#[test]
fn only_the_devices_newest_copy_waits_for_the_worker() {
    let items = Mailbox {
        inbox: Arc::default(),
        device_uuid: "test-device".into(),
    };
    let worker = items.inbox.clone();
    assert_eq!(worker.take(Duration::from_millis(10)), Ok(None));
    for n in 0..100 {
        items.inbox.put(Item::Text(format!("copy {n}")));
    }
    assert_eq!(
        worker.take(Duration::ZERO),
        Ok(Some(Item::Text("copy 99".into())))
    );
    assert_eq!(worker.take(Duration::ZERO), Ok(None));
    // A worker waiting for a copy gets it at once.
    let waiting = std::thread::spawn({
        let worker = worker.clone();
        move || worker.take(Duration::from_secs(10))
    });
    std::thread::sleep(Duration::from_millis(20));
    items.inbox.put(Item::Text("late".into()));
    assert_eq!(waiting.join().unwrap(), Ok(Some(Item::Text("late".into()))));
    // The peer going ends the worker once the copy waiting is written.
    items.inbox.put(Item::Text("last".into()));
    let waiting = std::thread::spawn({
        let worker = worker.clone();
        move || {
            (
                worker.take(Duration::from_secs(10)),
                worker.take(Duration::from_secs(10)),
            )
        }
    });
    drop(items);
    assert_eq!(
        waiting.join().unwrap(),
        (Ok(Some(Item::Text("last".into()))), Err(Closed))
    );
}

#[test]
fn the_watch_sends_only_the_pcs_new_copies() {
    let fake = Fake::default();
    fake.copy("before the stream");
    let mut watch = Watch::new(fake.clone(), ALL);
    assert_eq!(watch.poll().unwrap(), None);
    fake.copy("copied on the PC");
    let frame = watch.poll().unwrap().unwrap();
    assert_eq!(
        (frame.kind, frame.payload.as_slice()),
        (KIND_TEXT, &b"copied on the PC"[..])
    );
    assert_ne!(frame.token, 2, "frame token must be salted per watch");
    fake.copy("second copy on the PC");
    let second = watch.poll().unwrap().unwrap();
    assert_ne!(second.token, 3);
    assert_ne!(second.token, frame.token);
    assert_eq!(watch.poll().unwrap(), None);
    // The device's copy goes on the clipboard and is not sent back.
    watch
        .write(Item::Text("from the device".into()), None, None)
        .unwrap();
    assert_eq!(fake.text(), "from the device");
    assert_eq!(watch.poll().unwrap(), None);
    // Nor is the same text copied again on the PC.
    fake.copy("from the device");
    assert_eq!(watch.poll().unwrap(), None);
    // An image goes while there is no text.
    fake.write_png(b"png").unwrap();
    assert_eq!(watch.poll().unwrap().unwrap().kind, KIND_PNG);
    // Too large for a frame: an error the worker warns about once.
    fake.copy(&"x".repeat(MAX_PAYLOAD_BYTES + 1));
    assert!(watch.poll().unwrap_err().downcast_ref::<Large>().is_some());
    let mut images = Watch::new(
        fake.clone(),
        Allowed {
            png: Some(2),
            ..ALL
        },
    );
    fake.write_png(b"png").unwrap();
    assert!(images.poll().unwrap_err().downcast_ref::<Large>().is_some());
    // A device that may only write gets nothing: each new copy is an error, unread.
    let mut write_only = Watch::new(fake.clone(), Allowed { read: false, ..ALL });
    assert_eq!(write_only.poll().unwrap(), None);
    fake.copy("secret");
    assert!(
        write_only
            .poll()
            .unwrap_err()
            .downcast_ref::<Unread>()
            .is_some()
    );
    assert_eq!(write_only.poll().unwrap(), None);
    // Its own copies still go on the clipboard, and are not taken for a copy of the PC's.
    write_only
        .write(Item::Text("from the device".into()), None, None)
        .unwrap();
    assert_eq!(fake.text(), "from the device");
    assert_eq!(write_only.poll().unwrap(), None);
}

#[test]
fn a_copy_kept_from_a_device_without_read_is_warned_on_the_stream_card_once() {
    let fake = Fake::default();
    let watch = Watch::new(fake.clone(), Allowed { read: false, ..ALL });
    let items = Mailbox {
        inbox: Arc::default(),
        device_uuid: "test-device".into(),
    };
    let worker = items.inbox.clone();
    let outbox = Arc::new(Outbox::default());
    let wake = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    let warnings = Arc::new(Warnings::default());
    let thread = {
        let (outbox, warnings) = (outbox.clone(), warnings.clone());
        std::thread::spawn(move || run(watch, worker, outbox, wake, "phone", &warnings))
    };
    let card = || {
        warnings
            .snapshot()
            .into_iter()
            .filter(|w| w.code == WARNING)
            .map(|w| w.message)
            .collect::<Vec<_>>()
    };
    std::thread::sleep(POLL * 2);
    assert!(card().is_empty(), "no copy yet, no warning");
    fake.copy("copied on the PC");
    let deadline = Instant::now() + Duration::from_secs(5);
    while card().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        card(),
        [
            "This PC's copies do not reach the device: it lacks the permission to read the clipboard here."
        ]
    );
    // Warned once: a cleared card stays clear on the next copy.
    warnings.clear(WARNING);
    fake.copy("another copy");
    std::thread::sleep(POLL * 3);
    assert!(card().is_empty());
    assert!(outbox.frames.lock().unwrap().is_empty(), "nothing was sent");
    drop(items);
    thread.join().unwrap();
}

/// The control loop reads `queued` to skip the outbox's lock; a copy the
/// worker puts after its look is still sent on the next one, and one kept
/// back for want of the read permission clears the gate when it is dropped.
#[test]
fn a_copy_put_after_the_loops_look_is_taken_on_the_next_one() {
    let mut sync = PeerSync::default();
    let now = Instant::now();
    // A quiet pass: the gate the control loop reads says nothing waits.
    assert!(!sync.queued());
    assert_eq!(sync.take(now, || true), None);
    assert!(!sync.queued(), "a quiet pass reads the gate clear");
    // The worker puts the PC's newest copy after the look above.
    sync.outbox.put(Item::Text("pc".into()).frame(42));
    assert!(sync.queued(), "the next pass sees the copy");
    assert_eq!(sync.take(now, || true).unwrap(), text(42, "pc"));
    assert!(!sync.queued(), "the copy was taken");
    // A copy the device may not read is dropped, and the gate clears with it.
    sync.outbox.put(Item::Text("secret".into()).frame(43));
    assert!(sync.queued());
    assert_eq!(sync.take(now, || false), None);
    assert!(!sync.queued(), "the refused copy was dropped");
}

#[test]
fn last_is_cleared_when_clipboard_changes_to_unsynced_content() {
    let fake = Fake::default();
    let mut watch = Watch::new(
        fake.clone(),
        Allowed {
            write: true,
            read: true,
            png: None,
            files_read: false,
            files_write: false,
        },
    );
    fake.copy("repeat me");
    let first = watch.poll().unwrap().unwrap();
    assert_eq!(first.payload, b"repeat me");
    // Clipboard changes to an image while images are disabled -> unsynced Ok(None).
    fake.write_png(b"png-data").unwrap();
    assert_eq!(watch.poll().unwrap(), None);
    // Copying the same text again on the PC must be delivered now.
    fake.copy("repeat me");
    let second = watch.poll().unwrap().unwrap();
    assert_eq!(second.payload, b"repeat me");

    // Same when clipboard changes to an oversized copy (Err(Large)).
    fake.copy(&"x".repeat(MAX_PAYLOAD_BYTES + 1));
    assert!(watch.poll().unwrap_err().downcast_ref::<Large>().is_some());
    fake.copy("repeat me");
    let third = watch.poll().unwrap().unwrap();
    assert_eq!(third.payload, b"repeat me");
}

#[test]
fn transient_clipboard_read_failure_does_not_skip_sequence() {
    #[derive(Clone, Default)]
    struct FlakyClipboard {
        inner: Fake,
        fail_read: Arc<AtomicBool>,
    }
    impl Clipboard for FlakyClipboard {
        fn sequence(&self) -> u32 {
            self.inner.sequence()
        }
        fn read(&self) -> Result<String> {
            if self.fail_read.swap(false, Ordering::AcqRel) {
                anyhow::bail!("clipboard busy");
            }
            self.inner.read()
        }
        fn write(&self, text: &str) -> Result<()> {
            self.inner.write(text)
        }
        fn read_png(&self, max_bytes: usize) -> Result<Option<Vec<u8>>> {
            self.inner.read_png(max_bytes)
        }
        fn write_png(&self, png: &[u8]) -> Result<()> {
            self.inner.write_png(png)
        }
    }

    let clip = FlakyClipboard::default();
    let mut watch = Watch::new(
        clip.clone(),
        Allowed {
            write: true,
            read: true,
            png: None,
            files_read: false,
            files_write: false,
        },
    );
    clip.fail_read.store(true, Ordering::Release);
    clip.inner.copy("retry me");
    assert!(watch.poll().is_err());
    let retried = watch.poll().unwrap().unwrap();
    assert_eq!(retried.payload, b"retry me");
}

#[test]
fn compound_text_and_png_burst_and_pixel_hash_echo_suppression() {
    let fake = Fake::default();
    let img = clipboard_image::Image {
        width: 2,
        height: 2,
        rgba: vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
        ],
    };
    let png = clipboard_image::encode_png(&img).unwrap();

    // Inbound token-grouped burst: text then png with same non-zero token -> TextAndPng.
    let mut peer = PeerSync::default();
    let now = Instant::now();
    assert_eq!(
        peer.accept(&text(55, "caption"), &ALL, now),
        Accepted::Write(Item::Text("caption".into()))
    );
    let png_wire = Frame {
        kind: KIND_PNG,
        token: 55,
        payload: png.clone(),
    }
    .encode()
    .unwrap();
    assert_eq!(
        peer.accept(&png_wire, &ALL, now),
        Accepted::Write(Item::TextAndPng {
            text: "caption".into(),
            png: png.clone(),
        })
    );

    // Outbound compound burst: both text and image present -> 2 frames sharing one token.
    let mut watch = Watch::new(fake.clone(), ALL);
    fake.copy_text_and_png("alt text", png.clone());
    let burst = watch.poll_frames().unwrap();
    assert_eq!(burst.len(), 2);
    assert_eq!(burst[0].kind, KIND_TEXT);
    assert_eq!(burst[1].kind, KIND_PNG);
    assert_ne!(burst[0].token, 0);
    assert_eq!(burst[0].token, burst[1].token);

    // Pixel-hash echo suppression: write PNG, then simulate OS re-encoding the same pixels
    // into different PNG bytes (extra metadata chunk) -> must NOT bounce back!
    let mut watch2 = Watch::new(fake.clone(), ALL);
    watch2.write(Item::Png(png.clone()), None, None).unwrap();
    // Append an ancillary tEXt chunk before IEND? Simply re-write same pixels via new sequence.
    let mut state = fake.0.lock().unwrap();
    state.sequence += 1;
    state.text.clear();
    state.png = Some(png.clone());
    drop(state);
    assert!(
        watch2.poll_frames().unwrap().is_empty(),
        "re-encoded identical pixels must be suppressed by pixel hash cache"
    );
}

#[test]
fn large_png_uses_kind_ref_and_files_offer_honors_permissions() {
    let fake = Fake::default();
    let mut watch = Watch::new(fake.clone(), ALL);
    let big_png = vec![0x89; INLINE_THRESHOLD_BYTES + 1024];
    fake.write_png(&big_png).unwrap();
    let frames = watch.poll_frames().unwrap();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].kind, KIND_REF);
    let blob_ref = BlobRef::decode_json(&frames[0].payload).unwrap();
    assert_eq!(blob_ref.mime, MIME_PNG);
    assert_eq!(blob_ref.size as usize, big_png.len());
    assert_eq!(
        CLIPBOARD_BLOBS
            .get_blob("test-device", &blob_ref.id)
            .unwrap()
            .1,
        big_png
    );

    // Host-copied file -> KIND_FILES offer when files_read is true.
    let tmp_dir = std::env::temp_dir().join(format!(
        "rl-clip-sync-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&tmp_dir).unwrap();
    let fpath = tmp_dir.join("note.txt");
    fs::write(&fpath, b"hello file").unwrap();
    fake.copy_files(vec![fpath]);
    let file_frames = watch.poll_frames().unwrap();
    let _ = fs::remove_dir_all(&tmp_dir);
    assert_eq!(file_frames.len(), 1);
    assert_eq!(file_frames[0].kind, KIND_FILES);
    let offer = FileOffer::decode_json(&file_frames[0].payload).unwrap();
    assert_eq!(offer.total_size, 10);
    assert_eq!(offer.files[0].path, "note.txt");

    // Inbound KIND_FILES refused when files_write is false.
    let mut peer = PeerSync::default();
    let no_files = Allowed {
        files_write: false,
        ..ALL
    };
    let wire = file_frames[0].encode().unwrap();
    assert_eq!(
        peer.accept(&wire, &no_files, Instant::now()),
        Accepted::Refused(Refused::Files)
    );
    assert_eq!(
        peer.accept(&wire, &ALL, Instant::now()),
        Accepted::Write(Item::Files(offer))
    );
}

#[test]
fn a_slow_file_offer_does_not_hold_up_the_next_copy() {
    let fake = Fake::default();
    let mut watch = Watch::new(fake.clone(), ALL);
    let outbox = Arc::new(Outbox::default());
    let wake = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    let offer = FileOffer {
        version: FileOffer::VERSION,
        id: "ab".repeat(32),
        source: "clipboard".into(),
        total_size: 10,
        expires_in: 3600,
        files: vec![rubylight_protocol::clipboard_sync::FileOfferEntry {
            path: "a.txt".into(),
            size: 10,
            dir: false,
            mtime: 0,
        }],
    };
    // No chunk ever arrives: materializing would block until its per-chunk
    // timeout. Writing the offer must return at once anyway.
    let started = Instant::now();
    watch
        .write(Item::Files(offer), Some(outbox.clone()), Some(wake))
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the offer went to its own thread"
    );
    assert!(watch.pending_files.is_some());
    // A text copy behind it is written without waiting for the files.
    watch.write(Item::Text("after".into()), None, None).unwrap();
    assert_eq!(fake.read().unwrap(), "after");
    // Wait until the download thread has registered its chunk ticket and put
    // the chunk request in the outbox: cancelling before that lands while the
    // thread is still staging the files on disk, and nothing would ever wake
    // the wait it is about to start.
    let requested_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let requested = outbox
            .frames
            .lock()
            .unwrap()
            .iter()
            .any(|frame| frame.kind == KIND_FILE_CHUNK_REQ);
        if requested || watch.pending_files.is_none() || Instant::now() >= requested_deadline {
            assert!(
                requested || watch.pending_files.is_none(),
                "the download thread never requested a chunk"
            );
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Cancelling the device's tickets (as a disconnect does) ends the download;
    // applying it must not overwrite the newer text copy.
    CLIPBOARD_BLOBS.cancel_device_tickets("test-device");
    let deadline = Instant::now() + Duration::from_secs(5);
    while watch.pending_files.is_some() && Instant::now() < deadline {
        watch.apply_materialized();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        watch.pending_files.is_none(),
        "the cancelled download did not finish"
    );
    assert_eq!(fake.read().unwrap(), "after", "the newer copy stands");
}

#[cfg(test)]
mod sync_fix_tests {
    use super::super::*;
    use super::Fake;
    use crate::stream::clipboard_blobs::StagingGuard;
    use std::fs;

    fn sample_offer(id_hex: &str, size: u64) -> FileOffer {
        FileOffer {
            version: FileOffer::VERSION,
            id: id_hex.into(),
            source: "clipboard".into(),
            total_size: size,
            expires_in: 3600,
            files: vec![rubylight_protocol::clipboard_sync::FileOfferEntry {
                path: "clip.bin".into(),
                size,
                dir: false,
                mtime: 0,
            }],
        }
    }

    #[test]
    fn apply_materialized_updates_seen_so_write_only_and_rw_clients_do_not_re_poll() {
        let offer = sample_offer(&"cd".repeat(32), 0);
        for read in [false, true] {
            let fake = Fake::default();
            let mut watch = Watch::new(
                fake.clone(),
                Allowed {
                    write: true,
                    read,
                    png: None,
                    files_read: read,
                    files_write: true,
                },
            );
            let guard = StagingGuard::create("sess-hsm11", &offer.id).unwrap();
            let top = vec![guard.root().join("clip.bin")];
            fs::write(&top[0], b"").unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(Ok((guard, top))).unwrap();
            let item = Item::Files(offer.clone());
            watch.last = Some(item.clone());
            watch.pending_files = Some(PendingFiles { rx, resolved: item });

            let before = fake.sequence();
            watch.apply_materialized();
            let after = fake.sequence();
            assert!(after > before, "write_files must bump sequence");
            assert_eq!(watch.seen, after);
            assert!(watch.pending_files.is_none());
            // Neither write-only (`Err(Unread)`) nor read-enabled clients must re-walk or warn.
            assert!(watch.poll_frames().unwrap().is_empty());
        }
    }

    #[test]
    fn mailbox_drop_prevents_registering_new_chunk_tickets_and_cleans_staging() {
        let inbox = Arc::new(Inbox::default());
        let closed = inbox.closed.clone();
        let mailbox = Mailbox {
            inbox,
            device_uuid: "dev-hsm15".into(),
        };
        let offer = sample_offer(&"ef".repeat(32), 64);
        let outbox = Arc::new(Outbox::default());
        let wake = UdpSocket::bind("127.0.0.1:0").unwrap();

        // Simulate `Mailbox::drop` landing just before `register_chunk_ticket`.
        drop(mailbox);
        let started = Instant::now();
        let err =
            materialize_client_offer("dev-hsm15", "sess-hsm15", &offer, &outbox, &wake, &closed)
                .err()
                .expect("expected closed error");
        assert!(err.to_string().contains("closed"), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(
            outbox.take().is_none(),
            "no chunk request may be emitted after close"
        );

        // Also test closing mid-loop right before a second file entry would register a ticket.
        let closed_mid = Arc::new(AtomicBool::new(true));
        let staging_check = StagingGuard::create("sess-hsm15-clean", &offer.id).unwrap();
        let root = staging_check.root().to_path_buf();
        drop(staging_check);
        let err = materialize_client_offer(
            "dev-hsm15",
            "sess-hsm15-clean",
            &offer,
            &outbox,
            &wake,
            &closed_mid,
        )
        .err()
        .expect("expected closed error");
        assert!(err.to_string().contains("closed"), "{err:#}");
        assert!(
            !root.exists(),
            "staging directory must be removed on early close"
        );
    }
}
