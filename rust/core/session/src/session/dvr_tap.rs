//! Stream DVR's tap on a session's encoded stream: the session thread and the audio thread copy
//! each encoded picture and Opus packet to the host's DVR worker while instant replay runs.
//!
//! Off (the default, and always for a session the host never armed) a tap costs one relaxed
//! atomic load. Armed, a copy goes over a bounded channel with `try_send` and never waits: when
//! the worker is behind, the copy is dropped and counted, and the worker resumes at the next
//! keyframe. The worker asks for a keyframe every few seconds with
//! [`Session::request_dvr_keyframe`] so a clip can start on one.
//!
//! The tap also queues the session's outgoing 0x554A frames (DVR state, clip results), which
//! the control loop sends to the session's device when it wakes.
use super::Session;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

/// Copies the channel holds before the tap drops them: about a second at 120 fps with the
/// Opus packets beside, less with slice delivery (each slice is a copy). A drop costs the
/// clip and recording up to one GOP, never the stream.
pub const CAPACITY: usize = 256;
/// Outgoing frames kept for the control loop; the oldest goes first when it falls behind.
pub const OUTGOING: usize = 32;

type Wake = Arc<dyn Fn() + Send + Sync>;

/// How a tapped picture relates to a frame: whole, or a slice of one (slice delivery).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TapUnit {
    Whole,
    Slice(u32),
    Last(u32),
}

/// One copy for the DVR worker.
#[derive(Debug)]
pub enum TapItem {
    /// An encoded picture (or slice) as the encoder returned it.
    Video {
        /// Monotonic per-video-unit sequence number assigned by [`DvrTap`] before `try_send`.
        /// Any gap seen by the worker marks the exact boundary where a video unit was dropped.
        seq: u64,
        bytes: Vec<u8>,
        unit: TapUnit,
        idr: bool,
        /// When the picture was captured, or encoded when the capture time is unknown.
        at: Instant,
        /// The stream was in HDR when the picture was encoded.
        hdr: bool,
    },
    /// One Opus packet.
    Audio {
        bytes: Vec<u8>,
        /// When its samples were captured.
        at: Instant,
        /// The stream's 48 kHz sample position of the packet.
        position: u64,
        /// Interleaved samples the packet encodes (frames times channels).
        interleaved: u32,
    },
    /// The Opus layout the audio thread opened its encoder with.
    OpusLayout {
        channels: u8,
        streams: u8,
        coupled: u8,
        mapping: Vec<u8>,
    },
}

/// The session's tap; see the module documentation.
#[derive(Default)]
pub struct DvrTap {
    armed: AtomicBool,
    sender: OnceLock<SyncSender<TapItem>>,
    drops: AtomicU64,
    video_drops: AtomicU64,
    next_video_seq: AtomicU64,
    outgoing: Mutex<VecDeque<Vec<u8>>>,
    outgoing_pending: AtomicBool,
    wake: Mutex<Option<Wake>>,
    layout: Mutex<Option<OpusLayout>>,
    keyframe: AtomicBool,
    speaks: AtomicBool,
}

/// An Opus layout: channels, streams, coupled streams and the channel mapping.
pub type OpusLayout = (u8, u8, u8, Vec<u8>);

impl DvrTap {
    /// Arms the tap and returns the worker's end of its channel; `None` when it was armed
    /// before (a session arms at most once).
    pub fn arm(&self) -> Option<Receiver<TapItem>> {
        let (sender, receiver) = sync_channel(CAPACITY);
        self.sender.set(sender).ok()?;
        self.armed.store(true, Ordering::Release);
        Some(receiver)
    }

    /// Stops copying; nothing more is sent.
    pub fn disarm(&self) {
        self.armed.store(false, Ordering::Release);
    }

    /// Whether copies go to the worker. The only cost of a tap that is off.
    #[inline]
    pub fn is_armed(&self) -> bool {
        self.armed.load(Ordering::Relaxed)
    }

    /// Copies dropped because the worker was behind.
    pub fn drops(&self) -> u64 {
        self.drops.load(Ordering::Relaxed)
    }

    /// Video units dropped because the worker was behind.
    pub fn video_drops(&self) -> u64 {
        self.video_drops.load(Ordering::Acquire)
    }

    /// Sends `item` without waiting; a full channel drops it and counts the drop, a closed one
    /// (the worker ended) disarms the tap. Any dropped video payload buffer is returned so
    /// callers can hand it back to an encoder buffer pool instead of freeing it on the hot path.
    ///
    /// Video items receive a monotonic `seq` before `try_send` so the worker observes channel
    /// overflows in-band at the exact dropped-unit boundary.
    pub fn send(&self, mut item: TapItem) -> Option<Vec<u8>> {
        let Some(sender) = self.sender.get() else {
            return match item {
                TapItem::Video { bytes, .. } => Some(bytes),
                _ => None,
            };
        };
        let is_video = if let TapItem::Video { seq, .. } = &mut item {
            *seq = self.next_video_seq.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        };
        match sender.try_send(item) {
            Ok(()) => None,
            Err(TrySendError::Full(unsent)) => {
                if is_video {
                    self.video_drops.fetch_add(1, Ordering::Release);
                }
                self.drops.fetch_add(1, Ordering::Relaxed);
                match unsent {
                    TapItem::Video { bytes, .. } => Some(bytes),
                    _ => None,
                }
            }
            Err(TrySendError::Disconnected(unsent)) => {
                self.disarm();
                match unsent {
                    TapItem::Video { bytes, .. } => Some(bytes),
                    _ => None,
                }
            }
        }
    }

    /// Sends one encoded picture (or slice) while armed, returning `Some(bytes)` if disarmed or dropped.
    #[inline]
    pub fn video(
        &self,
        bytes: Vec<u8>,
        unit: TapUnit,
        idr: bool,
        at: Instant,
        hdr: bool,
    ) -> Option<Vec<u8>> {
        if !self.is_armed() {
            return Some(bytes);
        }
        self.send(TapItem::Video {
            seq: 0,
            bytes,
            unit,
            idr,
            at,
            hdr,
        })
    }

    /// Copies one Opus packet while armed.
    #[inline]
    pub fn audio(&self, packet: &[u8], at: Instant, position: u64, interleaved: usize) {
        if self.is_armed() {
            let _ = self.send(TapItem::Audio {
                bytes: packet.to_vec(),
                at,
                position,
                interleaved: interleaved as u32,
            });
        }
    }

    /// Keeps the Opus layout the audio thread opened its encoder with, and tells the worker
    /// while armed. Called when the encoder opens, never per packet.
    pub fn opus_layout(&self, channels: usize, streams: i32, coupled: i32, mapping: &[u8]) {
        let layout = (
            channels as u8,
            streams as u8,
            coupled as u8,
            mapping.to_vec(),
        );
        *self.layout.lock().unwrap() = Some(layout.clone());
        if self.is_armed() {
            let (channels, streams, coupled, mapping) = layout;
            self.send(TapItem::OpusLayout {
                channels,
                streams,
                coupled,
                mapping,
            });
        }
    }

    /// The Opus layout last opened, for a worker that armed after the audio thread started.
    pub fn last_opus_layout(&self) -> Option<OpusLayout> {
        self.layout.lock().unwrap().clone()
    }
}

impl DvrTap {
    /// Queues a 0x554A frame for the session's device and wakes the control loop.
    pub fn post(&self, frame: Vec<u8>) {
        {
            let mut outgoing = self.outgoing.lock().unwrap();
            if outgoing.len() >= OUTGOING {
                outgoing.pop_front();
            }
            outgoing.push_back(frame);
            self.outgoing_pending.store(true, Ordering::Release);
        }
        let wake = self.wake.lock().unwrap().clone();
        if let Some(wake) = wake {
            wake();
        }
    }

    /// The device sent a Stream DVR request, so it reads the state frames pushed to it, also
    /// from a replay buffer armed later in the stream.
    pub fn mark_speaks(&self) {
        self.speaks.store(true, Ordering::Release);
    }

    /// Whether the device sent a Stream DVR request.
    pub fn speaks(&self) -> bool {
        self.speaks.load(Ordering::Acquire)
    }

    /// How the control loop is woken when a frame is queued.
    pub fn set_wake(&self, wake: impl Fn() + Send + Sync + 'static) {
        *self.wake.lock().unwrap() = Some(Arc::new(wake));
    }

    /// Whether Stream DVR has a keyframe request pending, without clearing it.
    #[inline]
    pub fn keyframe_pending(&self) -> bool {
        self.keyframe.load(Ordering::Acquire)
    }

    /// Whether the encoder owes Stream DVR a keyframe, clearing the request: one relaxed load
    /// while none is asked for. Kept apart from the session's `idr`, which means the client lost
    /// something: a DVR keyframe skips no frame and starts no recovery.
    #[inline]
    pub fn take_keyframe(&self) -> bool {
        self.keyframe.load(Ordering::Relaxed) && self.keyframe.swap(false, Ordering::AcqRel)
    }

    /// Whether frames wait; one relaxed load.
    #[inline]
    pub fn has_outgoing(&self) -> bool {
        self.outgoing_pending.load(Ordering::Relaxed)
    }

    /// The queued frames, oldest first.
    pub fn take_outgoing(&self) -> Vec<Vec<u8>> {
        let mut outgoing = self.outgoing.lock().unwrap();
        self.outgoing_pending.store(false, Ordering::Release);
        outgoing.drain(..).collect()
    }
}

impl<P, A> Session<P, A> {
    /// A keyframe Stream DVR asks for while armed, so a clip can start on one. It is the host's
    /// own keyframe: never counted as a client request or as loss. Intra-only streams need none.
    pub fn request_dvr_keyframe(&self) {
        if self.config.codec != 3 {
            self.keyframe_loss.lock().unwrap().host_keyframe();
            self.dvr.keyframe.store(true, Ordering::Release);
            if let Some(wake) = self.recovery_wake.lock().unwrap().as_ref() {
                wake();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unarmed_tap_sends_nothing() {
        let tap = DvrTap::default();
        assert!(!tap.is_armed());
        tap.audio(&[1, 2, 3], Instant::now(), 0, 960);
        assert_eq!(tap.drops(), 0);
    }

    #[test]
    fn a_full_channel_drops_and_counts_without_waiting() {
        let tap = DvrTap::default();
        let receiver = tap.arm().unwrap();
        assert!(tap.arm().is_none(), "a session arms once");
        for position in 0..(CAPACITY as u64 + 5) {
            tap.audio(&[0xFC], Instant::now(), position * 960, 1920);
        }
        assert_eq!(tap.drops(), 5);
        assert_eq!(receiver.try_iter().count(), CAPACITY);
    }

    #[test]
    fn a_closed_worker_disarms_the_tap() {
        let tap = DvrTap::default();
        drop(tap.arm().unwrap());
        tap.audio(&[0xFC], Instant::now(), 0, 1920);
        assert!(!tap.is_armed());
        tap.disarm();
        tap.opus_layout(2, 1, 1, &[0, 1]);
        assert_eq!(tap.drops(), 0);
    }

    #[test]
    fn outgoing_frames_wake_the_loop_and_keep_the_newest() {
        let tap = DvrTap::default();
        let woken = Arc::new(AtomicU64::new(0));
        let count = woken.clone();
        tap.set_wake(move || {
            count.fetch_add(1, Ordering::Relaxed);
        });
        assert!(!tap.has_outgoing());
        for n in 0..(OUTGOING as u8 + 2) {
            tap.post(vec![n]);
        }
        assert!(tap.has_outgoing());
        let frames = tap.take_outgoing();
        assert_eq!(frames.len(), OUTGOING);
        assert_eq!(frames[0], vec![2]);
        assert!(!tap.has_outgoing());
        assert_eq!(woken.load(Ordering::Relaxed), OUTGOING as u64 + 2);
    }

    #[test]
    fn video_sequence_numbers_expose_exact_drop_boundaries_in_band() {
        let tap = DvrTap::default();
        let receiver = tap.arm().unwrap();
        let now = Instant::now();
        // Fill the channel with CAPACITY video units (seq 0..CAPACITY).
        for idx in 0..CAPACITY {
            tap.video(vec![idx as u8], TapUnit::Whole, idx == 0, now, false);
        }
        // Two video drops (seq CAPACITY, CAPACITY + 1) and one audio drop while full.
        tap.video(vec![0xAA], TapUnit::Whole, false, now, false);
        tap.video(vec![0xBB], TapUnit::Whole, false, now, false);
        tap.audio(&[0xFC], now, 960, 1920);
        assert_eq!(tap.video_drops(), 2);
        assert_eq!(tap.drops(), 3);

        // Drain one item to make room, then send another video unit: its seq jumps by 2.
        let first = receiver.recv().unwrap();
        assert!(matches!(first, TapItem::Video { seq: 0, .. }));
        tap.video(vec![0xCC], TapUnit::Whole, false, now, false);

        let seqs: Vec<u64> = receiver
            .try_iter()
            .filter_map(|item| match item {
                TapItem::Video { seq, .. } => Some(seq),
                _ => None,
            })
            .collect();
        assert_eq!(seqs.len(), CAPACITY);
        assert_eq!(seqs[0], 1);
        assert_eq!(seqs[CAPACITY - 2], (CAPACITY - 1) as u64);
        assert_eq!(seqs[CAPACITY - 1], (CAPACITY + 2) as u64);
    }

    #[test]
    fn dvr_keyframe_request_sets_pending_and_wakes_capture() {
        let tap = DvrTap::default();
        assert!(!tap.keyframe_pending());
        tap.keyframe.store(true, Ordering::Release);
        assert!(tap.keyframe_pending());
        assert!(tap.take_keyframe());
        assert!(!tap.keyframe_pending());
        assert!(!tap.take_keyframe());
    }

    #[test]
    fn video_returns_unsent_buffer_when_disarmed_full_or_disconnected() {
        let tap = DvrTap::default();
        let now = Instant::now();

        let disarmed = vec![1u8; 64];
        let ptr_disarmed = disarmed.as_ptr();
        let returned = tap
            .video(disarmed, TapUnit::Whole, true, now, false)
            .unwrap();
        assert_eq!(returned.as_ptr(), ptr_disarmed);

        let receiver = tap.arm().unwrap();
        for i in 0..CAPACITY {
            assert!(
                tap.video(vec![i as u8; 16], TapUnit::Whole, i == 0, now, false)
                    .is_none()
            );
        }
        let full_buf = vec![0xEE; 128];
        let ptr_full = full_buf.as_ptr();
        let returned_full = tap
            .video(full_buf, TapUnit::Whole, false, now, false)
            .unwrap();
        assert_eq!(returned_full.as_ptr(), ptr_full);

        drop(receiver);
        let closed_buf = vec![0xFF; 128];
        let ptr_closed = closed_buf.as_ptr();
        let returned_closed = tap
            .video(closed_buf, TapUnit::Whole, false, now, false)
            .unwrap();
        assert_eq!(returned_closed.as_ptr(), ptr_closed);
        assert!(!tap.is_armed());
    }
}
