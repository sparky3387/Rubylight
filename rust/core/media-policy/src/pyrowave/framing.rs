//! A framed PyroWave picture kept as pieces of the encoder's own output: the
//! codec's records, the padding records between them and the length words of
//! the legacy container, in wire order. The packetizer copies each byte once,
//! from the codec bitstream straight into its packet, where record framing
//! used to copy the whole picture into a framed buffer first.
//!
//! [`Framing::records`] and [`Framing::container`] run the same framing as
//! [`super::record_frame_with`] and [`super::container`]; their bytes on the
//! wire are the same (`framing_tests`).
use super::{Layout, PADDING, Record, Records, Sink};
use anyhow::{Result, bail, ensure};
use std::sync::{Mutex, PoisonError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// Bytes of the codec bitstream from this offset.
    Raw(usize),
    /// A padding record: its two header words, then zeros.
    Padding,
    /// A little-endian word of the legacy container.
    Word(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Piece {
    /// Where the piece starts on the wire, after the frame header.
    at: usize,
    len: usize,
    source: Source,
}

impl Piece {
    /// `out.len()` bytes of the piece from `within`, which the caller keeps
    /// inside it.
    fn fill(&self, raw: &[u8], within: usize, out: &mut [u8]) {
        match self.source {
            Source::Raw(offset) => {
                let from = offset + within;
                out.copy_from_slice(&raw[from..from + out.len()]);
            }
            Source::Word(word) => {
                out.copy_from_slice(&word.to_le_bytes()[within..within + out.len()]);
            }
            Source::Padding => {
                let mut head = [0; 8];
                head[..4].copy_from_slice(&PADDING.to_le_bytes());
                head[4..].copy_from_slice(&((self.len - 8) as u32 / 4).to_le_bytes());
                let header = 8usize.saturating_sub(within).min(out.len());
                if header > 0 {
                    out[..header].copy_from_slice(&head[within..within + header]);
                }
                out[header..].fill(0);
            }
        }
    }
}

/// Piece lists kept for the next frames: a 4K picture in row order has tens of
/// thousands of records, a list of a megabyte that would otherwise be mapped
/// and faulted in anew every frame.
static SPARE: Mutex<Vec<Vec<Piece>>> = Mutex::new(Vec::new());
/// Packet-start flag vectors reused across frames so `Framing::records` does not
/// allocate and grow `starts` on every frame.
static SPARE_STARTS: Mutex<Vec<Vec<bool>>> = Mutex::new(Vec::new());
/// One framing being built, one waiting and one being sent, and one more.
const KEPT: usize = 4;

/// A framed picture as pieces of the bitstream it was framed from; see the
/// module. It reads only that bitstream: [`Framing::view`] pairs them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Framing {
    pieces: Vec<Piece>,
    len: usize,
    /// The end of the furthest bitstream bytes a piece takes.
    extent: usize,
    /// The records of the bitstream, kept from the framing pass: the
    /// detail-FEC observer reads them instead of parsing the frame again.
    records: Option<Vec<Record>>,
    /// The packet payload the framing was built for.
    packet: usize,
    /// The video frame header size the framing was built for (`8` or `16` bytes).
    header_bytes: usize,
    /// Next wire offset (`self.len`) that starts a packet, avoiding per-record
    /// modulo/division inside [`Self::mark`].
    next_boundary: usize,
    /// Packet index corresponding to `next_boundary`.
    next_index: usize,
    /// Where the coarse records end on the wire, marked by the framing pass.
    coarse: Option<usize>,
    /// Where the framed writes start packets, marked as they are written.
    starts: Vec<bool>,
    /// The layout the framing pass left: where records start packets and how
    /// far the coarse records reach.
    layout: Option<Layout>,
}

impl Drop for Framing {
    fn drop(&mut self) {
        if let Some(records) = self.records.take() {
            drop(Records(records));
        }
        let mut starts = std::mem::take(&mut self.starts);
        if starts.capacity() == 0
            && let Some(layout) = self.layout.take()
        {
            starts = layout.starts;
        }
        if starts.capacity() > 0 {
            starts.clear();
            let mut spare_starts = SPARE_STARTS.lock().unwrap_or_else(PoisonError::into_inner);
            if spare_starts.len() < KEPT {
                spare_starts.push(starts);
            }
        }
        let mut pieces = std::mem::take(&mut self.pieces);
        if pieces.capacity() == 0 {
            return;
        }
        pieces.clear();
        let mut spare = SPARE.lock().unwrap_or_else(PoisonError::into_inner);
        if spare.len() < KEPT {
            spare.push(pieces);
        }
    }
}

impl Framing {
    fn new() -> Self {
        let pieces = SPARE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .unwrap_or_default();
        let starts = SPARE_STARTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .unwrap_or_default();
        Self {
            pieces,
            len: 0,
            extent: 0,
            records: None,
            packet: 0,
            header_bytes: super::BASE_FRAME_HEADER_BYTES,
            next_boundary: 0,
            next_index: 0,
            coarse: None,
            starts,
            layout: None,
        }
    }

    /// [`super::record_frame_with`] as pieces of `bitstream`.
    pub fn records(bitstream: &[u8], payload: usize, limit: usize, rows: bool) -> Result<Self> {
        Self::records_with_header(
            bitstream,
            payload,
            limit,
            rows,
            super::BASE_FRAME_HEADER_BYTES,
        )
    }

    /// [`super::record_frame_with_header`] as pieces of `bitstream`.
    pub fn records_with_header(
        bitstream: &[u8],
        payload: usize,
        limit: usize,
        rows: bool,
        header_bytes: usize,
    ) -> Result<Self> {
        let mut out = Self::new();
        out.packet = payload;
        out.header_bytes = header_bytes;
        let all = super::frame_into(&mut out, bitstream, payload, limit, rows, header_bytes)?;
        out.records = Some(all.into_inner());
        out.finish(bitstream);
        Ok(out)
    }

    /// The layout the framing pass wrote: the packet starts it marked and the
    /// end it reported for the coarse records. A picture that goes out whole
    /// keeps none; its bytes are parsed where a layout is needed.
    fn finish(&mut self, bitstream: &[u8]) {
        let (coarse, packet, header_bytes) = (self.coarse, self.packet, self.header_bytes);
        self.layout = match coarse {
            Some(coarse) if packet > 0 && !self.is_whole(bitstream) => {
                let mut starts = std::mem::take(&mut self.starts);
                starts.resize((self.len + header_bytes).div_ceil(packet), false);
                Some(Layout {
                    critical_shards: (coarse + header_bytes).div_ceil(packet),
                    starts,
                })
            }
            _ => {
                self.starts.clear();
                None
            }
        };
    }

    /// A record or a padding record starts at `self.len`, where the next write
    /// lands: note when it starts a packet, as the layout's walk over the
    /// framed bytes would.
    #[inline(always)]
    fn mark(&mut self) {
        let packet = self.packet;
        if packet == 0 {
            return;
        }
        let at = self.len;
        if packet <= self.header_bytes {
            let header_bytes = self.header_bytes;
            if !(at == 0 || (at + header_bytes).is_multiple_of(packet)) {
                return;
            }
            let index = (at + header_bytes) / packet;
            if self.starts.len() <= index {
                self.starts.resize(index + 1, false);
            }
            self.starts[index] = true;
            return;
        }
        if at < self.next_boundary {
            return;
        }
        if at > self.next_boundary {
            let step = (at - self.next_boundary).div_ceil(packet);
            self.next_boundary += step * packet;
            self.next_index += step;
            if at != self.next_boundary {
                return;
            }
        }
        let index = self.next_index;
        if self.starts.len() <= index {
            self.starts.resize(index + 1, false);
        }
        self.starts[index] = true;
        self.next_boundary = if index == 0 {
            packet - self.header_bytes
        } else {
            self.next_boundary + packet
        };
        self.next_index = index + 1;
    }

    /// The records of the bitstream the pieces were framed from, kept from the
    /// framing pass.
    pub fn codec_records(&self) -> Option<&[Record]> {
        self.records.as_deref()
    }

    /// The layout the framing pass left, when `payload` and `header_bytes` are
    /// what the picture was framed for.
    pub fn layout(&self, payload: usize) -> Option<&Layout> {
        self.layout_for_header(payload, super::BASE_FRAME_HEADER_BYTES)
    }

    pub fn layout_for_header(&self, payload: usize, header_bytes: usize) -> Option<&Layout> {
        if payload == self.packet && header_bytes == self.header_bytes {
            self.layout.as_ref()
        } else {
            None
        }
    }

    /// [`super::container`] as pieces of `bitstream`: the packet count, then
    /// each packet's length and its bytes.
    pub fn container(
        bitstream: &[u8],
        packets: impl ExactSizeIterator<Item = (usize, usize)>,
    ) -> Result<Self> {
        let count = packets.len();
        if count == 0 || count > u32::MAX as usize {
            bail!("invalid PyroWave packet count");
        }
        let mut out = Self::new();
        out.push(4, Source::Word(count as u32));
        for (offset, size) in packets {
            let Some(end) = offset.checked_add(size) else {
                bail!("PyroWave packet overflow");
            };
            if size == 0 || size > u32::MAX as usize || end > bitstream.len() {
                bail!("invalid PyroWave packet slice");
            }
            out.push(4, Source::Word(size as u32));
            out.copy(bitstream, offset, size);
        }
        Ok(out)
    }

    /// Bytes on the wire.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether the framed picture is `raw` itself, unchanged.
    pub fn is_whole(&self, raw: &[u8]) -> bool {
        match self.pieces.as_slice() {
            [piece] => piece.at == 0 && piece.source == Source::Raw(0) && piece.len == raw.len(),
            _ => false,
        }
    }

    /// The framed picture over `raw`, the bitstream it was framed from.
    pub fn view<'a>(&'a self, raw: &'a [u8]) -> Result<Framed<'a>> {
        ensure!(
            self.extent <= raw.len(),
            "PyroWave framing reaches past its bitstream"
        );
        Ok(Framed { raw, framing: self })
    }

    #[inline(always)]
    fn push(&mut self, len: usize, source: Source) {
        if len == 0 {
            return;
        }
        if let Source::Raw(offset) = source
            && let Some(last) = self.pieces.last_mut()
            && let Source::Raw(previous) = last.source
            && previous + last.len == offset
        {
            last.len += len;
        } else {
            self.pieces.push(Piece {
                at: self.len,
                len,
                source,
            });
        }
        self.len += len;
    }
}

impl Sink for Framing {
    fn written(&self) -> usize {
        self.len
    }
    fn clear(&mut self) {
        self.pieces.clear();
        self.len = 0;
        self.extent = 0;
        self.starts.clear();
        self.next_boundary = 0;
        self.next_index = 0;
        self.coarse = None;
    }
    fn reserve(&mut self, _bytes: usize) {}
    #[inline(always)]
    fn copy(&mut self, bitstream: &[u8], offset: usize, len: usize) {
        debug_assert!(offset + len <= bitstream.len());
        self.extent = self.extent.max(offset + len);
        self.mark();
        self.push(len, Source::Raw(offset));
    }
    #[inline]
    fn pad(&mut self, bytes: usize) {
        debug_assert!(bytes >= 8 && bytes.is_multiple_of(4));
        self.mark();
        self.push(bytes, Source::Padding);
    }
    fn coarse_done(&mut self, end: usize) {
        self.coarse = Some(end);
    }
}

/// A [`Framing`] over the bitstream it was framed from.
#[derive(Clone, Copy, Debug)]
pub struct Framed<'a> {
    raw: &'a [u8],
    framing: &'a Framing,
}

impl Framed<'_> {
    pub fn len(&self) -> usize {
        self.framing.len
    }

    pub fn is_empty(&self) -> bool {
        self.framing.len == 0
    }

    /// The framed bytes from `at` into `out`; panics past the end, as a slice
    /// does.
    pub fn copy_to(&self, at: usize, out: &mut [u8]) {
        assert!(
            at + out.len() <= self.len(),
            "framed PyroWave read past its end"
        );
        let pieces = &self.framing.pieces;
        let mut index = pieces.partition_point(|p| p.at + p.len <= at);
        let (mut at, mut out) = (at, out);
        while !out.is_empty() {
            let piece = pieces[index];
            let within = at - piece.at;
            let n = (piece.len - within).min(out.len());
            let (head, rest) = std::mem::take(&mut out).split_at_mut(n);
            piece.fill(self.raw, within, head);
            out = rest;
            at += n;
            index += 1;
        }
    }
}

/// A picture as the packetizer reads it: contiguous bytes, framed pieces, or
/// several owned pieces (a streamed frame's encoder units) read in order.
#[derive(Clone, Copy, Debug)]
pub enum Payload<'a> {
    Bytes(&'a [u8]),
    Framed(Framed<'a>),
    Pieces(&'a [Vec<u8>]),
}

impl<'a> From<&'a [u8]> for Payload<'a> {
    fn from(bytes: &'a [u8]) -> Self {
        Self::Bytes(bytes)
    }
}

impl<'a> From<&'a Vec<u8>> for Payload<'a> {
    fn from(bytes: &'a Vec<u8>) -> Self {
        Self::Bytes(bytes)
    }
}

impl<'a, const N: usize> From<&'a [u8; N]> for Payload<'a> {
    fn from(bytes: &'a [u8; N]) -> Self {
        Self::Bytes(bytes)
    }
}

impl<'a> From<Framed<'a>> for Payload<'a> {
    fn from(framed: Framed<'a>) -> Self {
        Self::Framed(framed)
    }
}

impl<'a> Payload<'a> {
    pub fn len(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Framed(framed) => framed.len(),
            Self::Pieces(pieces) => pieces.iter().map(Vec::len).sum(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The bytes from `at` into `out`; panics past the end, as a slice does.
    pub fn copy_to(&self, at: usize, out: &mut [u8]) {
        match self {
            Self::Bytes(bytes) => out.copy_from_slice(&bytes[at..at + out.len()]),
            Self::Framed(framed) => framed.copy_to(at, out),
            Self::Pieces(pieces) => {
                let mut at = at;
                let mut written = 0;
                for piece in *pieces {
                    if written == out.len() {
                        break;
                    }
                    if at >= piece.len() {
                        at -= piece.len();
                        continue;
                    }
                    let n = (piece.len() - at).min(out.len() - written);
                    out[written..written + n].copy_from_slice(&piece[at..at + n]);
                    written += n;
                    at = 0;
                }
            }
        }
    }

    /// The whole picture in one buffer, for tests and diagnostics.
    pub fn to_vec(&self) -> Vec<u8> {
        let mut out = vec![0; self.len()];
        self.copy_to(0, &mut out);
        out
    }

    /// The layout the framing was built with, when `payload` is the one it was
    /// framed for; a picture as plain bytes keeps none.
    pub fn stored_layout(&self, payload: usize) -> Option<&'a Layout> {
        self.stored_layout_for_header(payload, super::BASE_FRAME_HEADER_BYTES)
    }

    pub fn stored_layout_for_header(
        &self,
        payload: usize,
        header_bytes: usize,
    ) -> Option<&'a Layout> {
        match self {
            Self::Bytes(_) | Self::Pieces(_) => None,
            Self::Framed(framed) => framed.framing.layout_for_header(payload, header_bytes),
        }
    }

    pub(super) fn reader(self) -> Reader<'a> {
        Reader {
            payload: self,
            index: 0,
        }
    }

    /// Monotonic cursor for linear shard-by-shard copies across a whole frame.
    pub fn cursor(self) -> PayloadCursor<'a> {
        PayloadCursor::new(self)
    }
}

/// Monotonic reader over a [`Payload`]: advances linearly across `Framed`
/// pieces or `Pieces` units in O(P + M) instead of searching per shard,
/// falling back cleanly if an offset ever moves backward.
pub struct PayloadCursor<'a> {
    payload: Payload<'a>,
    len: usize,
    index: usize,
    piece_at: usize,
}

impl<'a> PayloadCursor<'a> {
    pub fn new(payload: Payload<'a>) -> Self {
        Self {
            payload,
            len: payload.len(),
            index: 0,
            piece_at: 0,
        }
    }

    /// Cursor for `Payload::Pieces` with precomputed `len` and saved position
    /// `(index, piece_at)` from an earlier block of the same streamed frame.
    pub fn from_pieces_position(
        pieces: &'a [Vec<u8>],
        len: usize,
        index: usize,
        piece_at: usize,
    ) -> Self {
        Self {
            payload: Payload::Pieces(pieces),
            len,
            index,
            piece_at,
        }
    }

    /// Current piece index and byte start offset, for resuming across blocks.
    pub fn position(&self) -> (usize, usize) {
        (self.index, self.piece_at)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Copy `out.len()` bytes starting at `at` into `out`; panics past the end.
    pub fn copy_to(&mut self, at: usize, out: &mut [u8]) {
        assert!(at + out.len() <= self.len, "payload read past its end");
        if out.is_empty() {
            return;
        }
        match self.payload {
            Payload::Bytes(bytes) => out.copy_from_slice(&bytes[at..at + out.len()]),
            Payload::Framed(framed) => {
                let pieces = &framed.framing.pieces;
                if pieces.get(self.index).is_none_or(|p| p.at > at) {
                    self.index = pieces.partition_point(|p| p.at + p.len <= at);
                } else {
                    while pieces.get(self.index).is_some_and(|p| p.at + p.len <= at) {
                        self.index += 1;
                    }
                }
                let (mut pos, mut dst) = (at, out);
                while !dst.is_empty() {
                    let piece = pieces[self.index];
                    let within = pos - piece.at;
                    let n = (piece.len - within).min(dst.len());
                    let (head, rest) = std::mem::take(&mut dst).split_at_mut(n);
                    piece.fill(framed.raw, within, head);
                    dst = rest;
                    pos += n;
                    if within + n == piece.len {
                        self.index += 1;
                    }
                }
            }
            Payload::Pieces(pieces) => {
                if at < self.piece_at {
                    self.index = 0;
                    self.piece_at = 0;
                }
                while self.index < pieces.len() && self.piece_at + pieces[self.index].len() <= at {
                    self.piece_at += pieces[self.index].len();
                    self.index += 1;
                }
                let (mut pos, mut dst) = (at, out);
                while !dst.is_empty() {
                    let piece = &pieces[self.index];
                    let within = pos - self.piece_at;
                    let n = (piece.len() - within).min(dst.len());
                    dst[..n].copy_from_slice(&piece[within..within + n]);
                    dst = &mut dst[n..];
                    pos += n;
                    if within + n == piece.len() {
                        self.piece_at += piece.len();
                        self.index += 1;
                    }
                }
            }
        }
    }
}

/// Words of a payload, read mostly in increasing order (the record walks): a
/// framed one keeps its place among the pieces instead of searching for every
/// word.
pub(super) struct Reader<'a> {
    payload: Payload<'a>,
    index: usize,
}

impl Reader<'_> {
    pub(super) fn len(&self) -> usize {
        self.payload.len()
    }

    /// The little-endian word at `at`; panics past the end, as a slice does.
    #[inline]
    pub(super) fn word(&mut self, at: usize) -> u32 {
        let payload = self.payload;
        let framed = match payload {
            Payload::Bytes(bytes) => return super::word(bytes, at),
            Payload::Framed(framed) => framed,
            // Streamed frames are never read as words; copy through.
            Payload::Pieces(_) => {
                let mut bytes = [0; 4];
                payload.copy_to(at, &mut bytes);
                return u32::from_le_bytes(bytes);
            }
        };
        let pieces = &framed.framing.pieces;
        if pieces.get(self.index).is_none_or(|piece| piece.at > at) {
            self.index = pieces.partition_point(|p| p.at + p.len <= at);
        }
        while pieces
            .get(self.index)
            .is_some_and(|piece| piece.at + piece.len <= at)
        {
            self.index += 1;
        }
        let mut bytes = [0; 4];
        match pieces.get(self.index) {
            Some(piece) if at + 4 <= piece.at + piece.len => {
                piece.fill(framed.raw, at - piece.at, &mut bytes);
            }
            // Across pieces, or past the end (which panics there).
            _ => framed.copy_to(at, &mut bytes),
        }
        u32::from_le_bytes(bytes)
    }
}
