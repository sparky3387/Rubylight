//! The reliable stream layer that carries the host's TCP channels (HTTP, HTTPS, RTSP) over a
//! punched UDP path, without IO. Small on purpose: these channels carry requests, replies and
//! the app list, not media.
//!
//! One sequence space carries every stream in order; each segment names its stream. A stream
//! opens with [`FLAG_OPEN`] and its target (which of the host's ports), ends with [`FLAG_FIN`]
//! or [`FLAG_RESET`]. The receiver acknowledges every segment with its next expected sequence
//! number, a bitmap of the 64 after it that it holds, and its free window. The sender
//! retransmits on a timeout from the measured round trip (RFC 6298), or after three
//! acknowledgements that skip a segment, and gives the path up after [`MAX_RETRIES`].
//!
//! | Segment | Layout |
//! |---|---|
//! | data | `01`, seq u32, stream u32, flags u8, target u8, payload |
//! | ack | `02`, next expected u32, received bitmap u64, window u16 |

use crate::Millis;
use std::collections::VecDeque;

pub type StreamId = u32;

/// The most payload a segment carries: it stays under 1200 bytes on the wire, which every
/// internet path passes unfragmented.
pub const MAX_PAYLOAD: usize = 1100;
/// The most segments in flight, and the most the receiver holds out of order.
pub const WINDOW: u32 = 256;
/// The most payload bytes a sender buffers before `write` takes less.
pub const SEND_BUFFER: usize = 512 * 1024;
pub const MAX_RETRIES: u32 = 10;
const INITIAL_RTO: Millis = 1_000;
const MIN_RTO: Millis = 200;
const MAX_RTO: Millis = 4_000;

const DATA: u8 = 1;
const ACK: u8 = 2;
const DATA_HEADER: usize = 11;
pub const FLAG_OPEN: u8 = 1;
pub const FLAG_FIN: u8 = 2;
pub const FLAG_RESET: u8 = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The peer opened a stream to `target`.
    Opened {
        stream: StreamId,
        target: u8,
    },
    Data {
        stream: StreamId,
        data: Vec<u8>,
    },
    /// The peer sends no more on this stream.
    Finished {
        stream: StreamId,
    },
    /// The peer abandoned the stream.
    Reset {
        stream: StreamId,
    },
    /// The peer stopped acknowledging: the path is gone.
    Dead,
}

struct Sent {
    bytes: Vec<u8>,
    payload: usize,
    first_sent: Millis,
    sent_at: Millis,
    retries: u32,
    sacked: bool,
    force: bool,
}

struct Segment {
    stream: StreamId,
    flags: u8,
    target: u8,
    payload: Vec<u8>,
}

const WINDOW_USIZE: usize = WINDOW as usize;
const WINDOW_MASK: u32 = WINDOW - 1;
const RECV_WORDS: usize = WINDOW_USIZE / 64;

pub struct Reliable {
    next_stream: StreamId,
    next_seq: u32,
    unsent: VecDeque<(u32, Vec<u8>, usize)>,
    /// Contiguous in-flight segments covering `[in_flight_base .. in_flight_base + in_flight.len())`.
    in_flight: VecDeque<Sent>,
    in_flight_base: u32,
    /// Lower bound on the earliest retransmission deadline across unsacked `in_flight` segments
    /// (`0` forces a scan on the next `poll_transmit`, `Millis::MAX` means none due).
    earliest_due: Millis,
    buffered: usize,
    peer_window: u32,
    recv_next: u32,
    /// Lazily allocated 256-slot out-of-order receive ring indexed by `seq & WINDOW_MASK`.
    recv_slots: Option<Box<[Option<Segment>; WINDOW_USIZE]>>,
    recv_mask: [u64; RECV_WORDS],
    recv_len: usize,
    events: VecDeque<Event>,
    ack_due: bool,
    window_closed: bool,
    srtt: Option<Millis>,
    rttvar: Millis,
    rto: Millis,
    last_cum: u32,
    repeats: u32,
    /// Zero-window persist probe timer: next due time, backoff count, and unacked probes.
    probe_at: Option<Millis>,
    probe_retries: u32,
    probe_unacked: u32,
    dead: bool,
}

impl Reliable {
    /// `initiator`: the side that opens streams (the device) numbers them odd, the other even.
    pub fn new(initiator: bool) -> Self {
        Self {
            next_stream: if initiator { 1 } else { 2 },
            next_seq: 0,
            unsent: VecDeque::new(),
            in_flight: VecDeque::new(),
            in_flight_base: 0,
            earliest_due: Millis::MAX,
            buffered: 0,
            peer_window: WINDOW,
            recv_next: 0,
            recv_slots: None,
            recv_mask: [0; RECV_WORDS],
            recv_len: 0,
            events: VecDeque::new(),
            ack_due: false,
            window_closed: false,
            srtt: None,
            rttvar: 0,
            rto: INITIAL_RTO,
            last_cum: 0,
            repeats: 0,
            probe_at: None,
            probe_retries: 0,
            probe_unacked: 0,
            dead: false,
        }
    }

    #[inline]
    fn in_flight_get_mut(&mut self, seq: u32) -> Option<&mut Sent> {
        let idx = seq.wrapping_sub(self.in_flight_base) as usize;
        self.in_flight.get_mut(idx)
    }

    #[inline]
    fn push_in_flight(&mut self, seq: u32, sent: Sent) {
        if self.in_flight.is_empty() {
            self.in_flight_base = seq;
        } else {
            debug_assert_eq!(
                seq,
                self.in_flight_base
                    .wrapping_add(self.in_flight.len() as u32)
            );
        }
        let due = sent.sent_at.saturating_add(self.backoff(sent.retries));
        self.earliest_due = self.earliest_due.min(due);
        self.in_flight.push_back(sent);
    }

    #[inline]
    fn recv_has(&self, slot: usize) -> bool {
        (self.recv_mask[slot >> 6] & (1u64 << (slot & 63))) != 0
    }

    #[inline]
    fn recv_take(&mut self, seq: u32) -> Option<Segment> {
        if self.recv_len == 0 {
            return None;
        }
        let slot = (seq & WINDOW_MASK) as usize;
        if !self.recv_has(slot) {
            return None;
        }
        self.recv_mask[slot >> 6] &= !(1u64 << (slot & 63));
        self.recv_len -= 1;
        self.recv_slots
            .as_mut()
            .and_then(|slots| slots[slot].take())
    }

    fn queue(&mut self, stream: StreamId, flags: u8, target: u8, payload: &[u8]) {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        let mut bytes = Vec::with_capacity(DATA_HEADER + payload.len());
        bytes.push(DATA);
        bytes.extend_from_slice(&seq.to_be_bytes());
        bytes.extend_from_slice(&stream.to_be_bytes());
        bytes.push(flags);
        bytes.push(target);
        bytes.extend_from_slice(payload);
        self.buffered += payload.len();
        self.unsent.push_back((seq, bytes, payload.len()));
    }

    /// Opens a stream to the peer's `target`.
    pub fn open(&mut self, target: u8) -> StreamId {
        let stream = self.next_stream;
        self.next_stream = self.next_stream.wrapping_add(2);
        self.queue(stream, FLAG_OPEN, target, &[]);
        stream
    }

    /// Queues as much of `data` as the send buffer takes, and returns how much that was.
    pub fn write(&mut self, stream: StreamId, data: &[u8]) -> usize {
        if self.dead {
            return 0;
        }
        let taken = data.len().min(self.capacity());
        if taken == 0 {
            return 0;
        }
        self.unsent.reserve(taken.div_ceil(MAX_PAYLOAD));
        for chunk in data[..taken].chunks(MAX_PAYLOAD) {
            self.queue(stream, 0, 0, chunk);
        }
        taken
    }

    pub fn finish(&mut self, stream: StreamId) {
        if !self.dead {
            self.queue(stream, FLAG_FIN, 0, &[]);
        }
    }

    pub fn reset(&mut self, stream: StreamId) {
        if !self.dead {
            self.queue(stream, FLAG_RESET, 0, &[]);
        }
    }

    /// How many more bytes `write` takes now.
    pub fn capacity(&self) -> usize {
        SEND_BUFFER.saturating_sub(self.buffered)
    }

    pub fn is_dead(&self) -> bool {
        self.dead
    }

    /// Nothing waits to be sent or acknowledged.
    pub fn is_idle(&self) -> bool {
        self.unsent.is_empty() && self.in_flight.is_empty()
    }

    #[inline]
    fn backoff(&self, retries: u32) -> Millis {
        (self.rto << retries.min(5)).min(MAX_RTO)
    }

    /// When `poll_transmit` next has something without new input.
    pub fn next_timeout(&self) -> Option<Millis> {
        if self.dead {
            return None;
        }
        if self.peer_window == 0 {
            return self.probe_at;
        }
        self.in_flight
            .iter()
            .filter(|sent| !sent.sacked)
            .map(|sent| {
                if sent.force {
                    0
                } else {
                    sent.sent_at + self.backoff(sent.retries)
                }
            })
            .min()
    }

    /// The next segment to send, if any: an acknowledgement, a retransmission, then new data.
    pub fn poll_transmit(&mut self, now: Millis) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        self.poll_transmit_into(now, &mut out).then_some(out)
    }

    /// Writes the next segment to send into `out`, reusing its allocation across calls.
    pub(crate) fn poll_transmit_into(&mut self, now: Millis, out: &mut Vec<u8>) -> bool {
        if self.dead {
            return false;
        }
        if self.ack_due {
            self.ack_due = false;
            self.write_ack(out);
            return true;
        }
        if self.peer_window == 0 {
            if self.in_flight.is_empty() && self.unsent.is_empty() {
                self.probe_at = None;
                return false;
            }
            let delay = self.backoff(self.probe_retries);
            let due = *self.probe_at.get_or_insert(now + delay);
            if now < due {
                return false;
            }
            if self.probe_unacked >= MAX_RETRIES {
                self.dead = true;
                self.events.push_back(Event::Dead);
                return false;
            }
            self.probe_unacked += 1;
            self.probe_retries = self.probe_retries.saturating_add(1);
            self.probe_at = Some(now + self.backoff(self.probe_retries));
            if let Some(sent) = self.in_flight.iter_mut().find(|sent| !sent.sacked) {
                sent.sent_at = now;
                sent.force = false;
                out.clear();
                out.extend_from_slice(&sent.bytes);
                return true;
            }
            if let Some(sent) = self.in_flight.front_mut() {
                sent.sacked = false;
                sent.sent_at = now;
                sent.force = false;
                self.earliest_due = 0;
                out.clear();
                out.extend_from_slice(&sent.bytes);
                return true;
            }
            if let Some((seq, bytes, payload)) = self.unsent.pop_front() {
                out.clear();
                out.extend_from_slice(&bytes);
                self.push_in_flight(
                    seq,
                    Sent {
                        bytes,
                        payload,
                        first_sent: now,
                        sent_at: now,
                        retries: 0,
                        sacked: false,
                        force: false,
                    },
                );
                return true;
            }
            return false;
        }
        if !self.in_flight.is_empty() && now >= self.earliest_due {
            let rto = self.rto;
            let mut died = false;
            let mut resend_idx = None;
            let mut min_due = Millis::MAX;
            for (idx, sent) in self.in_flight.iter_mut().enumerate() {
                if sent.sacked {
                    continue;
                }
                let due = sent
                    .sent_at
                    .saturating_add((rto << sent.retries.min(5)).min(MAX_RTO));
                if sent.force || now >= due {
                    if sent.retries >= MAX_RETRIES {
                        died = true;
                        break;
                    }
                    sent.retries += 1;
                    sent.sent_at = now;
                    sent.force = false;
                    resend_idx = Some(idx);
                    break;
                }
                min_due = min_due.min(due);
            }
            if died {
                self.dead = true;
                self.events.push_back(Event::Dead);
                return false;
            }
            if let Some(idx) = resend_idx {
                self.earliest_due = 0;
                out.clear();
                out.extend_from_slice(&self.in_flight[idx].bytes);
                return true;
            }
            self.earliest_due = min_due;
        }
        if (self.in_flight.len() as u32) < self.peer_window.min(WINDOW)
            && let Some((seq, bytes, payload)) = self.unsent.pop_front()
        {
            out.clear();
            out.extend_from_slice(&bytes);
            self.push_in_flight(
                seq,
                Sent {
                    bytes,
                    payload,
                    first_sent: now,
                    sent_at: now,
                    retries: 0,
                    sacked: false,
                    force: false,
                },
            );
            return true;
        }
        false
    }

    #[inline]
    fn window(&self) -> u32 {
        WINDOW.saturating_sub(self.recv_len as u32 + (self.events.len() as u32).min(WINDOW))
    }

    fn write_ack(&mut self, out: &mut Vec<u8>) {
        let sack = if self.recv_len == 0 {
            0u64
        } else {
            let start = (self.recv_next.wrapping_add(1) & WINDOW_MASK) as usize;
            let word = start >> 6;
            let bit = start & 63;
            if bit == 0 {
                self.recv_mask[word]
            } else {
                (self.recv_mask[word] >> bit)
                    | (self.recv_mask[(word + 1) & (RECV_WORDS - 1)] << (64 - bit))
            }
        };
        let window = self.window();
        self.window_closed = window == 0;
        out.clear();
        out.reserve(15);
        out.push(ACK);
        out.extend_from_slice(&self.recv_next.to_be_bytes());
        out.extend_from_slice(&sack.to_be_bytes());
        out.extend_from_slice(&(window.min(u16::MAX as u32) as u16).to_be_bytes());
    }

    /// Takes a segment from the peer.
    pub fn handle(&mut self, segment: &[u8], now: Millis) {
        if self.dead || segment.is_empty() {
            return;
        }
        match segment[0] {
            DATA if segment.len() >= DATA_HEADER => {
                let seq = u32::from_be_bytes(segment[1..5].try_into().unwrap());
                self.ack_due = true;
                let ahead = seq.wrapping_sub(self.recv_next);
                if ahead >= WINDOW || self.window() == 0 {
                    // Already delivered (a retransmission whose ack was lost), too far ahead,
                    // or the receive window is closed: acknowledge with the current `recv_next`
                    // and `window = 0` without advancing or buffering.
                    return;
                }
                if ahead == 0 {
                    // In-order fast path: deliver directly without touching the reorder ring.
                    let stream = u32::from_be_bytes(segment[5..9].try_into().unwrap());
                    let flags = segment[9];
                    let target = segment[10];
                    self.recv_next = self.recv_next.wrapping_add(1);
                    self.deliver_slice(stream, flags, target, &segment[DATA_HEADER..]);
                    while self.window() > 0
                        && let Some(buffered) = self.recv_take(self.recv_next)
                    {
                        self.recv_next = self.recv_next.wrapping_add(1);
                        self.deliver(buffered);
                    }
                    return;
                }
                let slot = (seq & WINDOW_MASK) as usize;
                if !self.recv_has(slot) {
                    let slots = self
                        .recv_slots
                        .get_or_insert_with(|| Box::new(std::array::from_fn(|_| None)));
                    slots[slot] = Some(Segment {
                        stream: u32::from_be_bytes(segment[5..9].try_into().unwrap()),
                        flags: segment[9],
                        target: segment[10],
                        payload: segment[DATA_HEADER..].to_vec(),
                    });
                    self.recv_mask[slot >> 6] |= 1u64 << (slot & 63);
                    self.recv_len += 1;
                }
            }
            ACK if segment.len() >= 15 => {
                let cum = u32::from_be_bytes(segment[1..5].try_into().unwrap());
                // Drop reordered stale ACKs or impossible future ACKs past the transmitted
                // frontier (excluding queued-but-unsent segments) before mutating `peer_window`
                // or `last_cum`.
                let sent_frontier = self
                    .unsent
                    .front()
                    .map(|&(seq, ..)| seq)
                    .unwrap_or(self.next_seq);
                if seq_before(cum, self.last_cum) || seq_before(sent_frontier, cum) {
                    return;
                }
                let sack = u64::from_be_bytes(segment[5..13].try_into().unwrap());
                let was_closed = self.peer_window == 0;
                self.peer_window = u16::from_be_bytes([segment[13], segment[14]]) as u32;
                self.probe_unacked = 0;
                self.on_ack(cum, sack, now);
                if self.peer_window == 0 {
                    if self.probe_at.is_none()
                        && (!self.in_flight.is_empty() || !self.unsent.is_empty())
                    {
                        self.probe_at = Some(now + self.backoff(self.probe_retries));
                    }
                } else {
                    self.probe_at = None;
                    self.probe_retries = 0;
                    if was_closed {
                        // Resume promptly once the peer reopens its window.
                        for sent in &mut self.in_flight {
                            if !sent.sacked {
                                sent.force = true;
                            }
                        }
                        self.earliest_due = 0;
                    }
                }
            }
            _ => {}
        }
    }

    fn on_ack(&mut self, cum: u32, sack: u64, now: Millis) {
        let mut progressed = false;
        while !self.in_flight.is_empty() && seq_before(self.in_flight_base, cum) {
            let sent = self.in_flight.pop_front().unwrap();
            self.in_flight_base = self.in_flight_base.wrapping_add(1);
            self.buffered -= sent.payload;
            // Karn: only a segment sent once times the round trip.
            if sent.retries == 0 {
                self.sample(now.saturating_sub(sent.first_sent));
            }
            progressed = true;
        }
        if self.in_flight.is_empty() {
            self.earliest_due = Millis::MAX;
        }
        // The cumulative ACK edge itself is unacknowledged by definition: clear any
        // stale `sacked` mark left over if the receiver previously SACKed it while
        // its receive window closed so it stays eligible for probes and retransmission.
        if let Some(edge) = self.in_flight_get_mut(cum)
            && edge.sacked
        {
            edge.sacked = false;
            self.earliest_due = 0;
        }
        let mut bits = sack;
        while bits != 0 {
            let offset = bits.trailing_zeros();
            bits &= bits - 1;
            if let Some(sent) = self.in_flight_get_mut(cum.wrapping_add(1 + offset)) {
                sent.sacked = true;
            }
        }
        if progressed || cum != self.last_cum {
            self.last_cum = cum;
            self.repeats = 0;
        } else if sack != 0 {
            self.repeats += 1;
            if self.repeats == 3
                && let Some(sent) = self.in_flight_get_mut(cum)
            {
                sent.force = true;
                self.earliest_due = 0;
            }
        }
    }

    fn sample(&mut self, rtt: Millis) {
        let old_rto = self.rto;
        match self.srtt {
            None => {
                self.srtt = Some(rtt);
                self.rttvar = rtt / 2;
            }
            Some(srtt) => {
                self.rttvar = (3 * self.rttvar + srtt.abs_diff(rtt)) / 4;
                self.srtt = Some((7 * srtt + rtt) / 8);
            }
        }
        self.rto = (self.srtt.unwrap() + (4 * self.rttvar).max(10)).clamp(MIN_RTO, MAX_RTO);
        if self.rto < old_rto {
            self.earliest_due = 0;
        }
    }

    fn deliver(&mut self, segment: Segment) {
        let stream = segment.stream;
        if segment.flags & FLAG_OPEN != 0 {
            self.events.push_back(Event::Opened {
                stream,
                target: segment.target,
            });
        }
        if !segment.payload.is_empty() {
            self.events.push_back(Event::Data {
                stream,
                data: segment.payload,
            });
        }
        if segment.flags & FLAG_FIN != 0 {
            self.events.push_back(Event::Finished { stream });
        }
        if segment.flags & FLAG_RESET != 0 {
            self.events.push_back(Event::Reset { stream });
        }
    }

    fn deliver_slice(&mut self, stream: StreamId, flags: u8, target: u8, payload: &[u8]) {
        if flags & FLAG_OPEN != 0 {
            self.events.push_back(Event::Opened { stream, target });
        }
        if !payload.is_empty() {
            self.events.push_back(Event::Data {
                stream,
                data: payload.to_vec(),
            });
        }
        if flags & FLAG_FIN != 0 {
            self.events.push_back(Event::Finished { stream });
        }
        if flags & FLAG_RESET != 0 {
            self.events.push_back(Event::Reset { stream });
        }
    }

    pub fn poll_event(&mut self) -> Option<Event> {
        let event = self.events.pop_front();
        if event.is_some() {
            let mut advanced = false;
            while self.window() > 0
                && let Some(segment) = self.recv_take(self.recv_next)
            {
                self.recv_next = self.recv_next.wrapping_add(1);
                self.deliver(segment);
                advanced = true;
            }
            // The window reopens (or buffered segments advanced `recv_next`): tell the sender.
            if (self.window_closed && self.window() > 0) || advanced {
                self.ack_due = true;
            }
        }
        event
    }
}

/// `a` comes before `b` in sequence order across the u32 wrap: the two are never more than
/// WINDOW apart.
fn seq_before(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs two ends over a link that drops what `lose` says, delivering after `delay` ms.
    fn run(
        a: &mut Reliable,
        b: &mut Reliable,
        mut lose: impl FnMut(usize) -> bool,
        delay: Millis,
        until: Millis,
    ) -> (Vec<Event>, Vec<Event>) {
        let mut in_air: Vec<(Millis, bool, Vec<u8>)> = Vec::new();
        let (mut events_a, mut events_b) = (Vec::new(), Vec::new());
        let mut sent = 0;
        for now in 0..until {
            for (from_a, end) in [(true, &mut *a), (false, &mut *b)] {
                while let Some(segment) = end.poll_transmit(now) {
                    sent += 1;
                    if !lose(sent) {
                        in_air.push((now + delay, from_a, segment));
                    }
                }
            }
            let (due, later): (Vec<_>, Vec<_>) =
                in_air.into_iter().partition(|(at, _, _)| *at <= now);
            in_air = later;
            for (_, from_a, segment) in due {
                if from_a {
                    b.handle(&segment, now);
                } else {
                    a.handle(&segment, now);
                }
            }
            while let Some(event) = a.poll_event() {
                events_a.push(event);
            }
            while let Some(event) = b.poll_event() {
                events_b.push(event);
            }
        }
        (events_a, events_b)
    }

    fn received(events: &[Event], stream: StreamId) -> Vec<u8> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Data { stream: s, data } if *s == stream => Some(data.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn streams_open_carry_data_and_finish_in_order() {
        let (mut client, mut host) = (Reliable::new(true), Reliable::new(false));
        let stream = client.open(1);
        assert_eq!(stream, 1);
        assert_eq!(client.write(stream, b"GET /serverinfo"), 15);
        client.finish(stream);
        let (_, at_host) = run(&mut client, &mut host, |_| false, 5, 100);
        assert_eq!(
            at_host[0],
            Event::Opened {
                stream: 1,
                target: 1
            }
        );
        assert_eq!(received(&at_host, 1), b"GET /serverinfo");
        assert_eq!(at_host.last(), Some(&Event::Finished { stream: 1 }));
        assert!(client.is_idle());
    }

    #[test]
    fn a_lossy_link_delivers_everything_once_and_in_order() {
        let (mut client, mut host) = (Reliable::new(true), Reliable::new(false));
        let stream = client.open(2);
        let data: Vec<u8> = (0..200_000u32).map(|n| (n % 251) as u8).collect();
        let mut written = 0;
        let mut seed = 12345u32;
        // About one datagram in five lost, both ways.
        let lose = move |_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16).is_multiple_of(5)
        };
        written += client.write(stream, &data[written..]);
        assert_eq!(written, data.len());
        client.finish(stream);
        let (_, at_host) = run(&mut client, &mut host, lose, 20, 60_000);
        assert_eq!(received(&at_host, stream), data);
        assert_eq!(
            at_host
                .iter()
                .filter(|event| matches!(event, Event::Finished { .. }))
                .count(),
            1
        );
        assert!(!client.is_dead());
        assert!(client.is_idle());
    }

    #[test]
    fn the_send_buffer_bounds_what_write_takes() {
        let mut client = Reliable::new(true);
        let stream = client.open(1);
        let big = vec![0u8; SEND_BUFFER + 10];
        assert_eq!(client.write(stream, &big), SEND_BUFFER);
        assert_eq!(client.capacity(), 0);
        assert_eq!(client.write(stream, b"x"), 0);
    }

    #[test]
    fn a_silent_peer_kills_the_path() {
        let mut client = Reliable::new(true);
        client.open(1);
        let mut events = Vec::new();
        for now in 0..120_000 {
            while client.poll_transmit(now).is_some() {}
            while let Some(event) = client.poll_event() {
                events.push(event);
            }
        }
        assert_eq!(events, vec![Event::Dead]);
        assert!(client.is_dead());
        assert_eq!(client.write(1, b"x"), 0);
    }

    #[test]
    fn several_streams_interleave() {
        let (mut client, mut host) = (Reliable::new(true), Reliable::new(false));
        let a = client.open(0);
        let b = client.open(2);
        client.write(a, b"one");
        client.write(b, b"two");
        client.reset(a);
        host.open(0);
        let (at_client, at_host) = run(&mut client, &mut host, |n| n % 3 == 0, 10, 10_000);
        assert_eq!(received(&at_host, a), b"one");
        assert_eq!(received(&at_host, b), b"two");
        assert!(at_host.contains(&Event::Reset { stream: a }));
        assert_eq!(
            at_client,
            vec![Event::Opened {
                stream: 2,
                target: 0
            }]
        );
    }

    #[test]
    fn data_and_acks_cross_the_sequence_wrap() {
        assert!(seq_before(u32::MAX, 0));
        assert!(!seq_before(0, u32::MAX));
        assert!(!seq_before(5, 5));
        let (mut client, mut host) = (Reliable::new(true), Reliable::new(false));
        // Both ends start 100 segments short of the wrap.
        let start = u32::MAX - 100;
        client.next_seq = start;
        client.last_cum = start;
        host.recv_next = start;
        let stream = client.open(2);
        let data: Vec<u8> = (0..300_000u32).map(|n| (n % 253) as u8).collect();
        assert_eq!(client.write(stream, &data), data.len());
        let mut seed = 777u32;
        let lose = move |_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16).is_multiple_of(7)
        };
        let (_, at_host) = run(&mut client, &mut host, lose, 15, 30_000);
        assert_eq!(received(&at_host, stream), data);
        assert!(!client.is_dead());
        assert!(client.is_idle());
        assert!(client.next_seq < start, "the sequence wrapped");
        assert_eq!(host.recv_next, client.next_seq);
    }

    #[test]
    fn closed_receive_window_bounds_events_backs_off_probes_and_recovers() {
        let (mut sender, mut receiver) = (Reliable::new(true), Reliable::new(false));
        let stream = sender.open(1);
        let payload = vec![0x42u8; (WINDOW as usize + 64) * MAX_PAYLOAD];
        assert_eq!(sender.write(stream, &payload), payload.len());
        sender.finish(stream);

        let mut probes_while_closed = Vec::new();
        let mut window_closed_at = None;
        // Run for 12 s without draining `receiver.poll_event()`.
        for now in 0..12_000u64 {
            while let Some(seg) = sender.poll_transmit(now) {
                if window_closed_at.is_some() && seg[0] == DATA {
                    probes_while_closed.push(now);
                }
                receiver.handle(&seg, now);
            }
            while let Some(seg) = receiver.poll_transmit(now) {
                if seg[0] == ACK && u16::from_be_bytes([seg[13], seg[14]]) == 0 {
                    window_closed_at.get_or_insert(now);
                }
                sender.handle(&seg, now);
            }
            assert!(
                receiver.events.len() <= WINDOW as usize + 2,
                "stalled receiver events grew unbounded: {}",
                receiver.events.len()
            );
        }

        let closed_at = window_closed_at.expect("receiver advertised zero window");
        assert_eq!(sender.peer_window, 0);
        assert!(
            !sender.is_dead(),
            "zero-window stall with live peer must not kill path"
        );
        assert!(
            sender.next_timeout().is_some(),
            "zero-window probe timer must be scheduled in next_timeout"
        );
        // Zero-window probes must be RTO-backed off (a handful over 12 s, never every tick).
        assert!(
            (2..=12).contains(&probes_while_closed.len()),
            "expected RTO-backed-off probes after t={closed_at}, got {}: {probes_while_closed:?}",
            probes_while_closed.len()
        );
        if probes_while_closed.len() >= 3 {
            let first_gap = probes_while_closed[1] - probes_while_closed[0];
            let second_gap = probes_while_closed[2] - probes_while_closed[1];
            assert!(
                second_gap >= first_gap,
                "probe gaps did not back off: {probes_while_closed:?}"
            );
        }

        // Drain the receiver and drop its initial window-reopen ACK to prove a backed-off
        // zero-window probe recovers full transfer with zero corruption or duplicates.
        let mut delivered = Vec::new();
        while let Some(ev) = receiver.poll_event() {
            delivered.push(ev);
        }
        let dropped_reopen = receiver.poll_transmit(12_000);
        assert!(
            dropped_reopen.as_ref().is_some_and(|s| s[0] == ACK),
            "draining reopened window schedules an ACK"
        );

        for now in 12_001..25_000u64 {
            while let Some(seg) = sender.poll_transmit(now) {
                receiver.handle(&seg, now);
            }
            while let Some(seg) = receiver.poll_transmit(now) {
                sender.handle(&seg, now);
            }
            while let Some(ev) = receiver.poll_event() {
                delivered.push(ev);
            }
        }

        assert_eq!(received(&delivered, stream), payload);
        assert_eq!(
            delivered
                .iter()
                .filter(|ev| matches!(ev, Event::Finished { stream: s } if *s == stream))
                .count(),
            1
        );
        assert!(!sender.is_dead());
        assert!(sender.is_idle());
    }

    fn make_ack(cum: u32, sack: u64, window: u16) -> Vec<u8> {
        let mut out = Vec::with_capacity(15);
        out.push(ACK);
        out.extend_from_slice(&cum.to_be_bytes());
        out.extend_from_slice(&sack.to_be_bytes());
        out.extend_from_slice(&window.to_be_bytes());
        out
    }

    #[test]
    fn zero_window_persist_recovers_when_cumulative_edge_was_previously_sacked() {
        let mut sender = Reliable::new(true);
        let stream = sender.open(1);
        sender.write(stream, &[0xAB; MAX_PAYLOAD * 2]);
        let mut seqs = Vec::new();
        while let Some(seg) = sender.poll_transmit(0) {
            seqs.push(u32::from_be_bytes(seg[1..5].try_into().unwrap()));
        }
        assert!(seqs.len() >= 3);
        let (s0, s1) = (seqs[0], seqs[1]);

        // Receiver SACKs s1 (offset 0 from s0) while s0 is still missing.
        sender.handle(&make_ack(s0, 1, 16), 10);
        assert!(sender.in_flight_get_mut(s1).unwrap().sacked);

        // Next ACK advances cumulative to s1 AND closes the receive window to 0 (e.g. receiver
        // reneged/dropped s1 after filling its queue, or stale SACK bit remained on s1).
        sender.handle(&make_ack(s1, 0, 0), 20);
        assert!(
            !sender.in_flight_get_mut(s1).unwrap().sacked,
            "cumulative ACK edge must clear stale sacked flag"
        );

        // Even if every remaining in-flight segment were marked sacked while peer_window == 0,
        // the persist probe must still transmit the oldest segment instead of incrementing
        // probe_unacked without sending a probe.
        for sent in &mut sender.in_flight {
            sent.sacked = true;
        }
        let due = sender.next_timeout().expect("probe deadline scheduled");
        let probe = sender
            .poll_transmit(due)
            .expect("zero-window persist must fall back to oldest in-flight segment");
        assert_eq!(probe[0], DATA);
        assert_eq!(u32::from_be_bytes(probe[1..5].try_into().unwrap()), s1);
        assert!(!sender.is_dead());
    }

    #[test]
    fn future_ack_beyond_next_seq_is_ignored() {
        let mut sender = Reliable::new(true);
        let stream = sender.open(1);
        sender.write(stream, b"hello");
        while sender.poll_transmit(0).is_some() {}
        let before_cum = sender.last_cum;
        let before_inflight = sender.in_flight.len();
        let future_cum = sender.next_seq.wrapping_add(10);

        sender.handle(&make_ack(future_cum, 0, 16), 10);
        assert_eq!(sender.last_cum, before_cum);
        assert_eq!(sender.in_flight.len(), before_inflight);
    }

    #[test]
    fn ack_for_queued_but_unsent_segment_is_rejected() {
        let mut sender = Reliable::new(true);
        let stream = sender.open(1);
        sender.write(stream, &[0x55; MAX_PAYLOAD * 3]);
        // 4 segments queued (`seq 0..4`), none transmitted yet (`sent_frontier == 0`).
        assert_eq!(sender.next_seq, 4);
        assert_eq!(sender.unsent.len(), 4);
        assert!(sender.in_flight.is_empty());

        // Bogus ACK for queued-but-unsent seq 1 (<= next_seq) must be ignored completely.
        sender.handle(&make_ack(1, 0, 0), 10);
        assert_eq!(sender.last_cum, 0);
        assert_eq!(sender.peer_window, WINDOW);
        assert!(sender.probe_at.is_none());

        // Transmit exactly one segment (`seq 0`), leaving `seq 1..4` unsent (`sent_frontier == 1`).
        let seg0 = sender.poll_transmit(10).expect("seq 0 transmitted");
        assert_eq!(u32::from_be_bytes(seg0[1..5].try_into().unwrap()), 0);
        assert_eq!(sender.in_flight.len(), 1);
        assert_eq!(sender.unsent.len(), 3);

        // ACK claiming receipt of unsent `seq 1` (`cum == 2`) must be rejected.
        sender.handle(&make_ack(2, 0, 8), 20);
        assert_eq!(sender.last_cum, 0);
        assert_eq!(sender.in_flight.len(), 1);
        assert_eq!(sender.peer_window, WINDOW);

        // Valid ACK at the transmitted frontier (`cum == 1`) is accepted cleanly.
        sender.handle(&make_ack(1, 0, 8), 30);
        assert_eq!(sender.last_cum, 1);
        assert!(sender.in_flight.is_empty());
        assert_eq!(sender.peer_window, 8);

        // Still-unsent `seq 1` (`cum == 2`) remains rejected until transmitted.
        sender.handle(&make_ack(2, 0, 4), 40);
        assert_eq!(sender.last_cum, 1);
        assert_eq!(sender.peer_window, 8);
    }
}
