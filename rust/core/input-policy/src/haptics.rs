//! Nonary's Moonlight PCM haptics extension (ControllerHaptics.h).
//! Only actuator channels are transported: 48 kHz, stereo signed 16-bit LE.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub use rubylight_wire::haptics::{
    CAPABILITY, CHANNEL, FEATURE, FRAMES, Frame, MAX_AGE, PACKET_TYPE,
};

/// Maximum queued 5 ms blocks retained per controller (50 ms) before dropping
/// only the oldest frame for that controller.
pub const MAX_QUEUED_FRAMES: usize = 10;
/// Short linear fade-out length (~1 ms at 48 kHz) applied when flushing a partial tail.
const TAIL_FADE_FRAMES: usize = 48;

/// Separate from reliable controller feedback. A stalled consumer retains
/// at most [`MAX_QUEUED_FRAMES`] frames per controller (evicting oldest on
/// overflow) and never replays stale audio past [`MAX_AGE`].
#[derive(Default)]
pub struct Queue(VecDeque<Frame>);
impl Queue {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn push(&mut self, frame: Frame, now: Instant) {
        self.0
            .retain(|f| now.saturating_duration_since(f.created) <= MAX_AGE);
        if frame.id >= 16 || now.saturating_duration_since(frame.created) > MAX_AGE {
            return;
        }
        while self.0.iter().filter(|f| f.id == frame.id).count() >= MAX_QUEUED_FRAMES {
            if let Some(oldest) = self.0.iter().position(|f| f.id == frame.id) {
                self.0.remove(oldest);
            } else {
                break;
            }
        }
        self.0.push_back(frame);
    }
    pub fn retain_controllers(&mut self, mask: u16) {
        self.0.retain(|f| mask & (1 << f.id) != 0);
    }
    pub fn drain(&mut self, now: Instant) -> impl Iterator<Item = Frame> + '_ {
        self.0
            .drain(..)
            .filter(move |f| now.saturating_duration_since(f.created) <= MAX_AGE)
    }
}

#[derive(Default)]
pub struct Packetizer {
    pending: Vec<u8>,
    last: Option<Instant>,
}
impl Packetizer {
    pub fn clear(&mut self) {
        self.pending.clear();
        self.last = None;
    }
    /// Flushes a partial `< FRAMES` stereo S16LE remainder by applying a short
    /// (~1 ms / 48-sample) linear fade-out to silence and zero-padding to one
    /// full 240-frame packet.
    pub fn flush_tail(&mut self) -> Option<Vec<u8>> {
        if self.pending.is_empty() || !self.pending.len().is_multiple_of(4) {
            self.clear();
            return None;
        }
        let mut tail = std::mem::take(&mut self.pending);
        self.last = None;
        let frames = tail.len() / 4;
        let fade = frames.min(TAIL_FADE_FRAMES);
        let start = frames - fade;
        let fade_denom = fade as i32;
        for (k, frame) in tail.as_chunks_mut::<4>().0[start..].iter_mut().enumerate() {
            let scale = (fade - 1 - k) as i32;
            for channel in 0..2 {
                let at = channel * 2;
                let sample = i16::from_le_bytes([frame[at], frame[at + 1]]);
                let faded = (i32::from(sample) * scale / fade_denom) as i16;
                frame[at..at + 2].copy_from_slice(&faded.to_le_bytes());
            }
        }
        tail.resize(FRAMES * 4, 0);
        Some(tail)
    }
    /// Flushes a partial remainder once at least `idle` has elapsed since the
    /// last pushed samples, or drops it if it aged past `max_age` during a stall.
    pub fn flush_if_idle(
        &mut self,
        now: Instant,
        idle: Duration,
        max_age: Duration,
    ) -> Option<Vec<u8>> {
        if self.pending.is_empty() {
            return None;
        }
        let last = self.last?;
        let elapsed = now.saturating_duration_since(last);
        if elapsed > max_age {
            self.clear();
            None
        } else if elapsed >= idle {
            self.flush_tail()
        } else {
            None
        }
    }
    pub fn push(&mut self, stereo: &[u8], now: Instant) -> Vec<Vec<u8>> {
        let mut result = vec![];
        self.push_with(stereo, now, |packet| result.push(packet));
        result
    }

    pub(crate) fn push_with(&mut self, stereo: &[u8], now: Instant, mut emit: impl FnMut(Vec<u8>)) {
        if !stereo.len().is_multiple_of(4) {
            self.clear();
            return;
        }
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) > MAX_AGE)
        {
            self.pending.clear();
        }
        self.last = Some(now);
        let packet_bytes = FRAMES * 4;
        let mut rest = stereo;
        if !self.pending.is_empty() {
            let need = packet_bytes - self.pending.len();
            let take = rest.len().min(need);
            if self.pending.capacity() < packet_bytes {
                self.pending.reserve_exact(need);
            }
            self.pending.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.pending.len() == packet_bytes {
                emit(std::mem::take(&mut self.pending));
            }
        }
        while rest.len() >= packet_bytes {
            emit(rest[..packet_bytes].to_vec());
            rest = &rest[packet_bytes..];
        }
        if !rest.is_empty() {
            self.pending.reserve_exact(packet_bytes);
            self.pending.extend_from_slice(rest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn packets_match_the_client_contract_and_partial_audio_expires() {
        let now = Instant::now();
        let mut p = Packetizer::default();
        assert!(p.push(&[9; 192], now).is_empty());
        assert!(
            p.push(&[1; 768], now + Duration::from_millis(30))
                .is_empty()
        );
        let samples = p.push(&[2; 192], now + Duration::from_millis(31)).remove(0);
        let wire = Frame {
            id: 2,
            sequence: 0x12345678,
            created: now,
            samples,
        }
        .payload()
        .unwrap();
        assert_eq!(
            &wire[..12],
            &[1, 1, 2, 0, 0x78, 0x56, 0x34, 0x12, 240, 0, 0, 0]
        );
        assert_eq!(&wire[12..780], &[1; 768]);
        assert_eq!(&wire[780..], &[2; 192]);
    }
    #[test]
    fn slow_consumers_evict_oldest_per_controller_and_drop_stale_backlog() {
        let now = Instant::now();
        let frame = |id, sequence| Frame {
            id,
            sequence,
            created: now,
            samples: vec![0; 960],
        };
        let mut q = Queue::default();
        q.push(frame(1, 0), now);
        for seq in 0..(MAX_QUEUED_FRAMES as u32 + 2) {
            q.push(frame(0, seq), now);
        }
        let frames: Vec<_> = q.drain(now).collect();
        let mut expected = vec![(1, 0)];
        expected.extend((2..(MAX_QUEUED_FRAMES as u32 + 2)).map(|seq| (0, seq)));
        assert_eq!(
            frames
                .iter()
                .map(|f| (f.id, f.sequence))
                .collect::<Vec<_>>(),
            expected
        );
        q.push(frame(0, 5), now);
        q.retain_controllers(2);
        assert_eq!(q.drain(now).count(), 0);
        q.push(frame(1, 1), now);
        assert_eq!(q.drain(now + Duration::from_millis(21)).count(), 0);
    }
    #[test]
    fn flush_tail_fades_partial_remainder_and_zero_pads_to_full_packet() {
        let now = Instant::now();
        let mut p = Packetizer::default();
        assert!(p.flush_tail().is_none());

        // 96 stereo frames (2 ms) of constant [+12000, -12000]: first 48 stay intact,
        // last 48 fade linearly down to 0, remaining 144 are zero-padded.
        let sample_frame = [12000i16.to_le_bytes(), (-12000i16).to_le_bytes()].concat();
        let input = sample_frame.repeat(96);
        assert!(p.push(&input, now).is_empty());
        let max_age = Duration::from_millis(56);
        assert!(
            p.flush_if_idle(
                now + Duration::from_millis(10),
                Duration::from_millis(16),
                max_age
            )
            .is_none()
        );

        let tail = p
            .flush_if_idle(
                now + Duration::from_millis(16),
                Duration::from_millis(16),
                max_age,
            )
            .expect("partial remainder must flush once idle");
        assert_eq!(tail.len(), FRAMES * 4);
        assert!(p.flush_tail().is_none(), "second flush must be empty");

        // Post-stall remainder older than `max_age` is dropped instead of re-stamped fresh.
        let mut stale = Packetizer::default();
        assert!(stale.push(&input, now).is_empty());
        assert!(
            stale
                .flush_if_idle(
                    now + Duration::from_millis(100),
                    Duration::from_millis(16),
                    max_age
                )
                .is_none()
        );
        assert!(stale.flush_tail().is_none());

        let frames: Vec<[i16; 2]> = tail
            .as_chunks::<4>()
            .0
            .iter()
            .map(|f| {
                [
                    i16::from_le_bytes([f[0], f[1]]),
                    i16::from_le_bytes([f[2], f[3]]),
                ]
            })
            .collect();
        assert!(frames[..48].iter().all(|&f| f == [12000, -12000]));
        let max_step = 12000 / TAIL_FADE_FRAMES as i32 + 1;
        for w in frames[47..96].windows(2) {
            assert!(w[1][0] <= w[0][0] && w[1][1] >= w[0][1]);
            assert!((i32::from(w[0][0]) - i32::from(w[1][0])).abs() <= max_step);
            assert!((i32::from(w[0][1]) - i32::from(w[1][1])).abs() <= max_step);
        }
        assert_eq!(frames[95], [0, 0]);
        assert!(frames[96..].iter().all(|&f| f == [0, 0]));
    }

    #[test]
    fn bulk_packetizer_matches_multi_packet_framing_and_tail_recombination() {
        let mut p = Packetizer::default();
        let t0 = Instant::now();
        let frame = |i: u16| -> [u8; 4] {
            let [lo, hi] = i.to_le_bytes();
            [lo, hi, lo ^ 0xff, hi]
        };

        // 2.5 packets pushed at once (2 * FRAMES + half buffered frames).
        let n = FRAMES as u16;
        let half = (FRAMES / 2) as u16;
        let first_batch: Vec<u8> = (0..(2 * n + half)).flat_map(frame).collect();
        let out1 = p.push(&first_batch, t0);
        assert_eq!(out1.len(), 2);
        assert_eq!(out1[0].len(), FRAMES * 4);
        assert_eq!(out1[1].len(), FRAMES * 4);
        assert_eq!(&out1[0][..4], &frame(0));
        assert_eq!(&out1[1][..4], &frame(n));

        // Completing the buffered packet plus another full packet + 4 leftover frames.
        let need = n - half;
        let end = 2 * n + half + need + n + 4;
        let second_batch: Vec<u8> = ((2 * n + half)..end).flat_map(frame).collect();
        let mut out2 = Vec::new();
        p.push_with(&second_batch, t0 + Duration::from_millis(5), |pkt| {
            out2.push(pkt)
        });
        assert_eq!(out2.len(), 2);
        assert_eq!(&out2[0][..4], &frame(2 * n));
        assert_eq!(
            &out2[0][(half as usize) * 4..((half as usize) + 1) * 4],
            &frame(2 * n + half)
        );
        assert_eq!(&out2[1][..4], &frame(3 * n));

        // Odd-byte push clears partial state cleanly; stale pending expires on MAX_AGE.
        assert!(p.push(&[1, 2, 3], t0 + Duration::from_millis(6)).is_empty());
        assert!(p.flush_tail().is_none());
        let tail_seed: Vec<u8> = (0..10u16).flat_map(frame).collect();
        assert!(p.push(&tail_seed, t0 + Duration::from_millis(8)).is_empty());
        let stale: Vec<u8> = (10..100u16).flat_map(frame).collect();
        assert!(
            p.push(&stale, t0 + MAX_AGE + Duration::from_millis(10))
                .is_empty(),
            "stale tail must be cleared before buffering the new chunk"
        );
    }
}
