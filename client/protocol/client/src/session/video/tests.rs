//! Unit tests for the video decode-unit queue, early-chunk staging, backlog skipping,
//! direct submission and key-frame request pacing.

mod backlog;
mod direct_and_refresh;
mod staging;

use super::queue::{CHUNK_QUEUE_BOUND, MAX_SPARE_BATCHES, SKIP_BACKLOG, SKIP_HOLD_US};
use super::*;
use crate::video::tests::early_chunks::{records, Blocks};
use std::sync::mpsc;

#[test]
fn an_unrecoverable_status_wakes_control_even_without_a_keyframe_request() {
    let signal = |parity| {
        VideoSignal::FecStatus(crate::video::FecStatus {
            total_data_packets: 10,
            total_parity_packets: 2,
            received_data_packets: 8,
            received_parity_packets: parity,
            ..Default::default()
        })
    };
    assert!(wakes_control(&signal(1)));
    assert!(!wakes_control(&signal(2)));
}

/// How long a test waits for something it caused before calling it a hang. Only a hang
/// runs into it: no test passes or fails on how fast a thread gets scheduled.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// Waits for `done`, polling: for state another thread changes without signalling the test.
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + HANG_GUARD;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The next item on its own, exactly as the queue hands one over without batching, and the run
/// of one chunk batch it filled.
fn next_item(queue: &FrameQueue, run: &mut Vec<ChunkBatch>) -> Waited {
    queue.wait_one(&mut Vec::new(), run)
}

/// Takes the next item on its own, handing `returned` back under the queue's lock as the
/// decoder thread does.
fn next_item_wait(queue: &FrameQueue, returned: &mut Vec<ChunkBatch>) -> Waited {
    queue.wait_one(returned, &mut Vec::new())
}

#[test]
fn the_queue_is_bounded_and_shuts_down() {
    let queue = FrameQueue::default();
    for _ in 0..DECODE_UNIT_QUEUE_BOUND {
        assert!(queue.offer(Frame::default()).is_ok());
    }
    assert!(queue.offer(Frame::default()).is_err());
    assert_eq!(queue.flush().len(), DECODE_UNIT_QUEUE_BOUND);
    queue.offer(Frame::default()).unwrap();
    assert!(matches!(
        queue.wait_one(&mut Vec::new(), &mut Vec::new()),
        Waited::Frame(..)
    ));
    queue.shutdown();
    assert!(matches!(
        queue.wait_one(&mut Vec::new(), &mut Vec::new()),
        Waited::Shutdown
    ));
    assert!(queue.offer(Frame::default()).is_err());
}

#[test]
fn a_set_queue_bound_refuses_the_frame_over_it_and_unset_or_larger_keeps_fifteen() {
    assert_eq!(decode_queue_bound(0), DECODE_UNIT_QUEUE_BOUND);
    assert_eq!(decode_queue_bound(40), DECODE_UNIT_QUEUE_BOUND);
    assert_eq!(decode_queue_bound(3), 3);
    assert_eq!(FrameQueue::default().bound(), DECODE_UNIT_QUEUE_BOUND);
    let queue = FrameQueue::with_bound(3);
    for _ in 0..3 {
        assert!(queue.offer(Frame::default()).is_ok());
    }
    assert!(queue.offer(Frame::default()).is_err());
    let mut staged = StagedChunks::default();
    assert!(queue.offer_behind(&mut staged, Frame::default()).1.is_err());
    assert_eq!(queue.flush().len(), 3);
    assert!(queue.offer(Frame::default()).is_ok());
    let shared = VideoShared::with_queue_bound(records(true), 5);
    assert_eq!(shared.queue.bound(), 5);
}

#[test]
fn chunks_have_their_own_bound_and_a_drop_is_reported() {
    let queue = FrameQueue::default();
    for i in 0..CHUNK_QUEUE_BOUND {
        assert!(queue.offer_chunk(i == 0, 2, &[1, 2, 3]));
    }
    assert!(!queue.offer_chunk(false, 2, &[9]), "over the bound is a drop");
    assert!(queue.offer(Frame::default()).is_ok(), "frames are bounded apart from chunks");
    assert_eq!(queue.len(), 1, "len counts frames");
    let mut run = Vec::new();
    assert!(matches!(next_item(&queue, &mut run), Waited::Chunks { .. }));
    let chunk = run[0].get(0).expect("the chunk");
    assert!(chunk.first && chunk.data == [1, 2, 3]);
    assert!(queue.offer_chunk(false, 0, &[4]), "room again once one is taken");
    assert!(!queue.offer_chunk(false, 0, &[5]));
    queue.shutdown();
    assert!(queue.offer_chunk(false, 0, &[6]), "after shutdown nothing counts as dropped");
}

#[test]
fn returned_buffers_come_back_in_batches_and_are_reused() {
    let queue = FrameQueue::default();
    for _ in 0..4 {
        assert!(queue.offer_chunk(false, 0, &[1]));
    }
    let spares = || lock(&queue.state).spare.len();
    let mut back: Vec<ChunkBatch> = (0..RETURN_BATCH - 1)
        .map(|_| ChunkBatch::with_buffer(2048))
        .collect();
    next_item_wait(&queue, &mut back);
    assert_eq!((back.len(), spares()), (RETURN_BATCH - 1, 0), "fewer than a batch stay");
    back.push(ChunkBatch::with_buffer(2048));
    next_item_wait(&queue, &mut back);
    assert_eq!((back.len(), spares()), (0, RETURN_BATCH), "a batch goes back in one lock");
    // Two of the four are left; the next chunk takes a returned buffer.
    queue.offer_chunk(false, 0, &[7]);
    assert_eq!(spares(), RETURN_BATCH - 1);
    let mut last = None;
    for _ in 0..3 {
        let mut run = Vec::new();
        if let Waited::Chunks { .. } = next_item(&queue, &mut run) {
            last = run.pop();
        }
    }
    let batch = last.expect("a chunk");
    assert_eq!(batch.get(0).expect("a chunk").data, [7]);
    assert!(
        batch.buffer_capacity() >= 2048,
        "an offered chunk reuses a returned buffer"
    );
    // The spares are bounded.
    let mut many: Vec<ChunkBatch> = (0..MAX_SPARE_BATCHES + 10)
        .map(|_| ChunkBatch::default())
        .collect();
    queue.offer_chunk(false, 0, &[8]);
    queue.wait_one(&mut many, &mut Vec::new());
    assert!(many.is_empty());
    assert_eq!(spares(), MAX_SPARE_BATCHES);
}

#[test]
fn consecutive_partial_and_full_drains_never_grow_the_returned_capacity() {
    let queue = FrameQueue::default();
    for i in 0..RETURN_BATCH - 1 {
        assert!(queue.offer_chunk(i == 0, 0, &[i as u8]));
    }
    let mut returned = Vec::with_capacity(RETURNED_CAPACITY);
    let mut drained = Vec::with_capacity(POP_BATCH);
    assert!(matches!(
        queue.wait_batch(&mut returned, &mut drained, POP_BATCH, None),
        Waited::Chunks { .. }
    ));
    assert_eq!(drained.len(), RETURN_BATCH - 1);
    returned.append(&mut drained);
    assert_eq!(returned.len(), RETURN_BATCH - 1);
    assert_eq!(
        returned.capacity(),
        RETURNED_CAPACITY,
        "a partial run fits without growing the returned capacity"
    );

    // A full POP_BATCH run arrives while RETURN_BATCH - 1 batches are still held.
    for i in 0..POP_BATCH {
        assert!(queue.offer_chunk(i == 0, 0, &[0x80 | i as u8]));
    }
    assert!(matches!(
        queue.wait_batch(&mut returned, &mut drained, POP_BATCH, None),
        Waited::Chunks { .. }
    ));
    assert_eq!(returned.len(), RETURN_BATCH - 1, "the partial run is still held");
    assert_eq!(drained.len(), POP_BATCH);
    returned.append(&mut drained);
    assert_eq!(returned.len(), RETURN_BATCH + POP_BATCH - 1);
    assert_eq!(
        returned.capacity(),
        RETURNED_CAPACITY,
        "returning a full drained run never reallocates"
    );
}

#[test]
fn a_frame_takes_its_chunk_buffers_back_before_the_decoder_holds_it() {
    // The decoder may sit in submit for a while; the buffers of the chunks it already
    // decoded must be there for the next frame's chunks, or the receiver allocates new
    // ones whenever the decoder happens to hold more than before.
    let queue = FrameQueue::default();
    for i in 0..3 {
        assert!(queue.offer_chunk(i == 0, 0, &[i]));
    }
    queue.offer(Frame::default()).unwrap();
    let mut back = Vec::new();
    for _ in 0..3 {
        let mut run = Vec::new();
        assert!(matches!(next_item(&queue, &mut run), Waited::Chunks { .. }));
        back.push(run.pop().expect("a chunk"));
    }
    let spares = || lock(&queue.state).spare.len();
    assert_eq!((back.len(), spares()), (3, 0), "chunks alone wait for a batch");
    assert!(matches!(
        queue.wait_one(&mut back, &mut Vec::new()),
        Waited::Frame(..)
    ));
    assert_eq!((back.len(), spares()), (0, 3), "the frame hands them back");
}

/// The queue's items flattened to what a decoder sees, with the frames queued behind each.
#[derive(Debug, PartialEq)]
enum Taken {
    Chunk {
        first: bool,
        data: Vec<u8>,
        behind: usize,
    },
    Frame {
        number: u32,
        behind: usize,
    },
}

/// Takes everything queued, at most `max` chunk batches per wait, and how many waits it took.
fn take_all(queue: &FrameQueue, max: usize) -> (Vec<Taken>, usize) {
    let mut out = Vec::new();
    let mut returned = Vec::new();
    let mut run = Vec::new();
    let mut waits = 0;
    while !lock(&queue.state).items.is_empty() {
        waits += 1;
        match queue.wait_batch(&mut returned, &mut run, max, None) {
            Waited::Chunks { behind, .. } => {
                for batch in run.drain(..) {
                    out.extend(batch.chunks().map(|chunk| Taken::Chunk {
                        first: chunk.first,
                        data: chunk.data.to_vec(),
                        behind,
                    }));
                }
            }
            Waited::Frame(frame, behind) => out.push(Taken::Frame {
                number: frame.number,
                behind,
            }),
            Waited::TimedOut | Waited::Shutdown => break,
        }
    }
    (out, waits)
}

#[test]
fn a_batched_pop_takes_the_same_items_and_behind_counts_as_one_at_a_time() {
    // A stream's shape: each frame behind its three chunks, then the chunks of the frame in
    // progress when the last receive call ended.
    let fill = || {
        let queue = FrameQueue::default();
        for number in 1..=4u32 {
            for i in 0..3 {
                assert!(queue.offer_chunk(i == 0, 0, &[number as u8, i]));
            }
            queue.offer(numbered(number, FrameType::P)).unwrap();
        }
        for i in 0..7 {
            assert!(queue.offer_chunk(i == 0, 0, &[9]));
        }
        queue
    };
    let (one, one_waits) = take_all(&fill(), 1);
    let (many, many_waits) = take_all(&fill(), POP_BATCH);
    assert_eq!(one, many, "same chunks, frames and behind counts");
    assert_eq!(
        one.iter()
            .filter(|t| matches!(t, Taken::Frame { .. }))
            .count(),
        4
    );
    assert_eq!(one_waits, 4 * 4 + 7, "one wait an item, frames included");
    assert_eq!(many_waits, 4 + 4 + 1, "one wait a run, one a frame");
}

#[test]
fn pop_batch_takes_the_queued_chunk_runs_and_stops_at_a_frame() {
    let queue = FrameQueue::default();
    for _ in 0..3 {
        assert!(queue.offer_chunk(false, 0, &[1]));
    }
    queue.offer(Frame::default()).unwrap();
    for _ in 0..2 {
        assert!(queue.offer_chunk(false, 0, &[2]));
    }
    let mut returned = Vec::new();
    let mut out = Vec::new();
    assert_eq!(queue.pop_batch(&mut returned, &mut out), Some(1));
    assert_eq!(out.len(), 3, "the run before the frame, never past it");
    out.clear();
    assert_eq!(
        queue.pop_batch(&mut returned, &mut out),
        None,
        "a frame stays queued"
    );
    assert!(matches!(
        queue.wait_one(&mut returned, &mut Vec::new()),
        Waited::Frame(..)
    ));
    assert_eq!(queue.pop_batch(&mut returned, &mut out), Some(0));
    assert_eq!(out.len(), 2, "the run behind the frame");
}

#[test]
fn a_sleeping_waiter_hands_back_what_it_holds_and_wakes_for_a_chunk() {
    let queue = Arc::new(FrameQueue::default());
    let (tx, rx) = mpsc::channel();
    let waiter = {
        let queue = queue.clone();
        std::thread::spawn(move || {
            let mut back: Vec<ChunkBatch> = (0..3).map(|_| ChunkBatch::default()).collect();
            let item = queue.wait_one(&mut back, &mut Vec::new());
            tx.send((matches!(item, Waited::Chunks { .. }), back.len()))
                .unwrap();
        })
    };
    // It sleeps on the empty queue after giving its three buffers back.
    wait_until("the waiter never handed its buffers back", || {
        lock(&queue.state).spare.len() == 3
    });
    assert!(queue.offer_chunk(true, 0, &[1]));
    assert_eq!(rx.recv_timeout(HANG_GUARD).unwrap(), (true, 0));
    waiter.join().unwrap();
}

#[test]
fn a_flush_drops_queued_chunks_with_the_frames_and_keeps_the_capacity() {
    let queue = FrameQueue::default();
    for round in 0..3 {
        queue.offer_chunk(round == 0, 0, &[1, 2]);
    }
    queue.offer(Frame::default()).unwrap();
    queue.offer_chunk(true, 0, &[3]);
    queue.offer_chunk(false, 0, &[4]);
    let capacity = lock(&queue.state).items.capacity();
    let frames = queue.flush();
    assert_eq!(frames.len(), 1, "only the frame comes back");
    {
        let state = lock(&queue.state);
        assert_eq!((state.frames, state.chunks, state.items.len()), (0, 0, 0));
        assert_eq!(state.items.capacity(), capacity, "the off path keeps its allocation");
        assert_eq!(state.spare.len(), 5, "the chunk buffers are kept");
    }
    assert_eq!(queue.len(), 0);
    // The chunk count was reset with it.
    for i in 0..CHUNK_QUEUE_BOUND {
        assert!(queue.offer_chunk(i == 0, 0, &[1]), "chunk {i}");
    }
    assert!(!queue.offer_chunk(false, 0, &[1]));
    assert!(queue.flush().is_empty());
    assert!(queue.offer_chunk(true, 0, &[1]));
}

#[test]
fn a_flush_on_the_off_path_allocates_no_frame_list() {
    let queue = FrameQueue::default();
    assert_eq!(queue.flush().capacity(), 0);
    queue.offer(Frame::default()).unwrap();
    assert_eq!(queue.flush().len(), 1);
}

/// What the mock decoder saw, in order.
#[derive(Debug, PartialEq)]
enum Seen {
    Chunk { first: bool },
    /// A frame, and whether the chunks since the last first add up to its envelope.
    Frame { number: u32, whole: bool },
    /// A frame passed over for a newer one.
    Skipped { number: u32 },
}

/// Accumulates the chunks the way the desktop decoder checks them against the frame.
struct Recorder {
    seen: mpsc::Sender<Seen>,
    envelope: Vec<u8>,
    status: DecodeStatus,
    rfi: bool,
    intra_only: bool,
}

impl Recorder {
    fn new(seen: mpsc::Sender<Seen>) -> Self {
        Self {
            seen,
            envelope: Vec::new(),
            status: DecodeStatus::Ok,
            rfi: true,
            intra_only: false,
        }
    }

    fn intra_only(mut self) -> Self {
        self.intra_only = true;
        self
    }
}

impl VideoDecoder for Recorder {
    fn setup(&mut self, _: &crate::session::VideoSetup) -> Result<(), i32> {
        Ok(())
    }

    fn wants_early_chunks(&self) -> bool {
        true
    }

    fn chunk(&mut self, first: bool, flags: u32, payload: &[u8]) {
        if first {
            self.envelope = vec![0; 4];
        }
        self.envelope
            .extend_from_slice(&(payload.len() as u32).to_le_bytes());
        self.envelope.extend_from_slice(&flags.to_le_bytes());
        self.envelope.extend_from_slice(payload);
        self.seen.send(Seen::Chunk { first }).unwrap();
    }

    fn intra_only(&self) -> bool {
        self.intra_only
    }

    fn skip(&mut self, frame: &Frame) {
        self.envelope.clear();
        self.seen
            .send(Seen::Skipped {
                number: frame.number,
            })
            .unwrap();
    }

    fn submit(&mut self, frame: &Frame) -> DecodeStatus {
        let whole = self.envelope == frame.data();
        self.envelope.clear();
        self.seen
            .send(Seen::Frame {
                number: frame.number,
                whole,
            })
            .unwrap();
        std::mem::replace(&mut self.status, DecodeStatus::Ok)
    }

    fn recovers_with_rfi(&self) -> bool {
        self.rfi
    }
}

/// The decoder thread's loop on a thread of its own.
struct Running {
    shared: Arc<VideoShared>,
    seen: mpsc::Receiver<Seen>,
    thread: JoinHandle<Box<dyn VideoDecoder>>,
}

impl Running {
    fn start(shared: &Arc<VideoShared>, recorder: Recorder, seen: mpsc::Receiver<Seen>) -> Self {
        let for_thread = shared.clone();
        Self {
            shared: shared.clone(),
            seen,
            thread: std::thread::spawn(move || {
                decode_loop(Box::new(recorder), &for_thread, KeyFrameRequests::new(60), |_| {})
            }),
        }
    }

    /// Stops the decoder once it has taken everything queued, and returns all it saw. The
    /// tests queue everything before this, and the one item the decoder may still be
    /// handling when the queue runs empty is finished before it sees the shutdown.
    fn finish(self) -> Vec<Seen> {
        wait_until("the decoder never took everything queued", || {
            lock(&self.shared.queue.state).items.is_empty()
        });
        self.shared.queue.shutdown();
        self.thread.join().unwrap();
        self.seen.try_iter().collect()
    }
}

/// The datagrams one at a time, each chunk queued as the receiver gives it.
fn feed(shared: &VideoShared, packets: &[Vec<u8>]) {
    let mut signals = Vec::new();
    for packet in packets {
        let mut receiver = lock(&shared.receiver);
        let mut sink = Sink {
            shared,
            direct: None,
            staged: None,
            signals: &mut signals,
            recovery_anchor: None,
            frame_completed: false,
        };
        receiver.receive(packet, 7, &mut sink);
    }
}

/// The datagrams as the receive thread takes them, in receive calls of `call` datagrams.
fn feed_calls(
    shared: &VideoShared,
    staged: &mut StagedChunks,
    packets: &[Vec<u8>],
    call: usize,
) {
    let mut signals = Vec::new();
    for batch in packets.chunks(call) {
        receive_batch(
            shared,
            None,
            &mut signals,
            batch.len(),
            |i| batch[i].as_slice(),
            &mut None,
            staged,
            |signals| signals.clear(),
        );
    }
}

fn refresh(shared: &VideoShared) {
    let mut signals = Vec::new();
    let mut sink = Sink {
        shared,
        direct: None,
        staged: None,
        signals: &mut signals,
        recovery_anchor: None,
        frame_completed: false,
    };
    lock(&shared.receiver).request_decoder_refresh(&mut sink);
}

fn flat(blocks: Vec<Vec<Vec<u8>>>) -> Vec<Vec<u8>> {
    blocks.into_iter().flatten().collect()
}

fn frames_seen(seen: &[Seen]) -> Vec<(u32, bool)> {
    seen.iter()
        .filter_map(|s| match s {
            Seen::Frame { number, whole } => Some((*number, *whole)),
            Seen::Chunk { .. } | Seen::Skipped { .. } => None,
        })
        .collect()
}

fn decoded_numbers(seen: &[Seen]) -> Vec<u32> {
    frames_seen(seen).iter().map(|frame| frame.0).collect()
}

fn skipped_numbers(seen: &[Seen]) -> Vec<u32> {
    seen.iter()
        .filter_map(|s| match s {
            Seen::Skipped { number } => Some(*number),
            _ => None,
        })
        .collect()
}

fn chunks_seen(seen: &[Seen]) -> usize {
    seen.iter()
        .filter(|s| matches!(s, Seen::Chunk { .. }))
        .count()
}

// The data and buffers are private to the video module, so no struct update.
#[allow(clippy::field_reassign_with_default)]
fn numbered(number: u32, frame_type: FrameType) -> Frame {
    let mut frame = Frame::default();
    frame.number = number;
    frame.frame_type = frame_type;
    frame
}

/// `frames` frames queued as the receiver would, each behind its three chunks, with
/// nothing taking them yet: the decoder finds them as a backlog when it starts.
fn backlog(shared: &VideoShared, frames: u32, first_type: FrameType) {
    for number in 1..=frames {
        for i in 0..3 {
            assert!(shared.queue.offer_chunk(i == 0, 0, &[number as u8, i]));
        }
        let frame_type = if number == 1 {
            first_type
        } else {
            FrameType::P
        };
        assert!(shared.queue.offer(numbered(number, frame_type)).is_ok());
    }
}

#[test]
fn partial_video_stream_abandonment_latches_on_shared_for_parts_teardown() {
    struct NoopListener;
    impl crate::session::Listener for NoopListener {}

    let mut parts = crate::session::shared::Parts::new(Arc::new(NoopListener), false, false);
    let (release, released) = mpsc::channel::<()>();
    let (started_tx, started_rx) = mpsc::channel::<()>();
    let mut partial = VideoStream {
        shared: Arc::new(VideoShared::new(records(false))),
        session: parts.shared.clone(),
        stop: Arc::new(AtomicBool::new(false)),
        pinger: None,
        receive: None,
        decode: Some(std::thread::spawn(move || {
            let _ = started_tx.send(());
            let _ = released.recv();
            None
        })),
    };
    started_rx.recv().expect("wedged video decode thread started");

    // Simulate a partial-startup rollback hitting the deadline (same helper `Drop` calls).
    let shutdown = partial.shutdown_inner(Instant::now() + Duration::from_millis(20));
    assert!(shutdown.abandoned);
    assert!(
        parts.shared.video_abandoned.load(Ordering::Acquire),
        "VideoStream abandonment must publish onto Shared even before parts.video is assigned"
    );
    assert!(
        !parts.teardown(),
        "Parts::teardown must still report abandoned rollback when parts.video was never set"
    );
    let _ = release.send(());
}
