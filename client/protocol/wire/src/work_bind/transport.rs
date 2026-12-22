//! Framed Work records on one already authenticated TLS connection.
//! The caller owns admission and the connection-loss callback. There is no
//! listener, dialer, automatic reconnect or fallback to a gaming connection.

mod cancel;
mod clipboard;
pub use clipboard::ClipboardSend;

use super::{
    Client, Context, Error, REQUEST_LEN, Result, Route, Server, Service,
    framing::{self, FrameError, Peer},
};
use crate::work_clipboard::Revision;
use hmac::Mac;
use rustls::{ClientConnection, ServerConnection, StreamOwned};
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    net::{Shutdown, TcpStream},
    sync::Weak,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

/// Bound the entire record, including the length and any TLS control traffic.
/// A peer sending a byte at a time cannot restart the timeout on each read.
pub const MAX_RECORD_TIME: Duration = Duration::from_secs(30);
// Bound socket work even when a large clipboard image is already queued.
// Include TLS control writes, which rustls can perform inside a read.
const POLL_OPERATIONS: usize = 16;
const POLL_BYTES: usize = 64 * 1024;

struct Budget {
    operations: usize,
    bytes: usize,
}

fn quantize_timeout_ms(remaining: Duration) -> u64 {
    let ms = u64::try_from(remaining.as_nanos().div_ceil(1_000_000))
        .unwrap_or(u64::MAX)
        .max(1);
    let max_ms = MAX_RECORD_TIME.as_millis() as u64;
    let quantized = if ms <= 100 {
        ms
    } else if ms <= 1_000 {
        ms.div_ceil(10) * 10
    } else {
        ms.div_ceil(100) * 100
    };
    quantized.min(max_ms)
}

struct Socket {
    tcp: TcpStream,
    until: Instant,
    budget: Option<Budget>,
    first_byte: Option<Instant>,
    last_read: Option<Instant>,
    nonblocking: bool,
    last_read_timeout_ms: Option<u64>,
    last_write_timeout_ms: Option<u64>,
}

impl Socket {
    fn new(tcp: TcpStream, timeout: Duration) -> Result<Self> {
        if timeout.is_zero() || timeout > MAX_RECORD_TIME {
            return Err(Error::Invalid);
        }
        tcp.set_nonblocking(false).map_err(|_| Error::Unavailable)?;
        tcp.set_nodelay(true).map_err(|_| Error::Unavailable)?;
        Ok(Self {
            tcp,
            until: Instant::now(),
            budget: None,
            first_byte: None,
            last_read: None,
            nonblocking: false,
            last_read_timeout_ms: None,
            last_write_timeout_ms: None,
        })
    }

    fn set_nonblocking(&mut self, nonblocking: bool) -> io::Result<()> {
        if self.nonblocking != nonblocking {
            self.tcp.set_nonblocking(nonblocking)?;
            self.nonblocking = nonblocking;
        }
        Ok(())
    }

    fn set_read_timeout(&mut self, remaining: Duration) -> io::Result<()> {
        let ms = quantize_timeout_ms(remaining);
        if self.last_read_timeout_ms != Some(ms) {
            self.tcp.set_read_timeout(Some(Duration::from_millis(ms)))?;
            self.last_read_timeout_ms = Some(ms);
        }
        Ok(())
    }

    fn set_write_timeout(&mut self, remaining: Duration) -> io::Result<()> {
        let ms = quantize_timeout_ms(remaining);
        if self.last_write_timeout_ms != Some(ms) {
            self.tcp
                .set_write_timeout(Some(Duration::from_millis(ms)))?;
            self.last_write_timeout_ms = Some(ms);
        }
        Ok(())
    }

    fn start_poll(&mut self) -> Result<()> {
        self.remaining().map_err(|_| Error::Unavailable)?;
        self.set_nonblocking(true).map_err(|_| Error::Unavailable)?;
        self.budget = Some(Budget {
            operations: POLL_OPERATIONS,
            bytes: POLL_BYTES,
        });
        Ok(())
    }

    fn end_poll(&mut self) -> Result<()> {
        // Leave the OS socket nonblocking until an actual blocking read or
        // write enters `start_operation`, avoiding two ioctlsocket/fcntl
        // syscalls on every idle receive_if_ready() poll.
        self.budget = None;
        Ok(())
    }

    fn start_operation(&mut self) -> io::Result<Option<Duration>> {
        let remaining = self.remaining()?;
        if let Some(budget) = &mut self.budget {
            budget.operations = budget
                .operations
                .checked_sub(1)
                .ok_or(io::ErrorKind::WouldBlock)?;
            Ok(None)
        } else {
            self.set_nonblocking(false)?;
            Ok(Some(remaining))
        }
    }

    fn remaining(&self) -> io::Result<Duration> {
        self.until
            .checked_duration_since(Instant::now())
            .filter(|t| !t.is_zero())
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }
}

impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(remaining) = self.start_operation()? {
            self.set_read_timeout(remaining)?;
        }
        let n = if let Some(budget) = &mut self.budget {
            if budget.bytes == 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let take = budget.bytes.min(buf.len());
            let n = self.tcp.read(&mut buf[..take])?;
            budget.bytes -= n;
            n
        } else {
            self.tcp.read(buf)?
        };
        if n != 0 {
            let now = Instant::now();
            self.first_byte.get_or_insert(now);
            self.last_read = Some(now);
        }
        Ok(n)
    }
}

impl Write for Socket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(remaining) = self.start_operation()? {
            self.set_write_timeout(remaining)?;
        }
        self.tcp.write(buf)
    }
    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        if let Some(remaining) = self.start_operation()? {
            self.set_write_timeout(remaining)?;
        }
        self.tcp.write_vectored(bufs)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        // Never block teardown on pending application data or a TLS alert.
        let _ = self.tcp.shutdown(Shutdown::Both);
    }
}

trait Wire: Read + Write + Send {
    fn socket(&mut self) -> &mut Socket;
    fn buffered(&mut self) -> io::Result<bool>;
    fn write_framed(&mut self, len: [u8; 4], bytes: &[u8]) -> io::Result<()>;
    fn write_part(&mut self, frame: &[u8]) -> io::Result<()>;
    fn read_input(&mut self, buf: &mut [u8]) -> io::Result<usize>;
}

fn flush_tls<S>(conn: &mut rustls::ConnectionCommon<S>, sock: &mut Socket) -> io::Result<()> {
    while conn.wants_write() {
        match conn.write_tls(sock) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                sock.remaining()?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl<C, S> Wire for StreamOwned<C, Socket>
where
    C: Send + std::ops::DerefMut<Target = rustls::ConnectionCommon<S>>,
    Self: Read + Write,
{
    fn socket(&mut self) -> &mut Socket {
        &mut self.sock
    }

    fn write_framed(&mut self, len: [u8; 4], bytes: &[u8]) -> io::Result<()> {
        // Coalesce the 4-byte length prefix and record body into a single
        // rustls plaintext submission via write_vectored so normal packets
        // produce one TLS record, one AEAD tag, one send(), and one TCP
        // segment. If rustls's internal buffer fills on a very large record,
        // flush TLS ciphertext and continue until the full frame is sent.
        let mut head: &[u8] = &len;
        let mut body: &[u8] = bytes;
        while !head.is_empty() || !body.is_empty() {
            let n = if head.is_empty() {
                self.conn.writer().write(body)?
            } else {
                let slices = [io::IoSlice::new(head), io::IoSlice::new(body)];
                self.conn.writer().write_vectored(&slices)?
            };
            if n == 0 {
                if !self.conn.wants_write() {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                flush_tls(&mut self.conn, &mut self.sock)?;
                continue;
            }
            if n <= head.len() {
                head = &head[n..];
            } else {
                body = &body[n - head.len()..];
                head = &[];
            }
        }
        flush_tls(&mut self.conn, &mut self.sock)
    }

    fn write_part(&mut self, frame: &[u8]) -> io::Result<()> {
        // Queue one whole framed piece in rustls before attempting socket
        // I/O. Only backpressure from the socket itself is retryable.
        if !frame.is_empty() {
            self.conn
                .writer()
                .write_all(frame)
                .map_err(|_| io::ErrorKind::WriteZero)?;
        }
        flush_tls(&mut self.conn, &mut self.sock)
    }

    fn read_input(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // StreamOwned normally flushes pending output before a read. If both
        // senders are blocked on full buffers that would strand both readers.
        // Leave the pending write to the next authorized clipboard tick.
        loop {
            match self.conn.reader().read(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                result => return result,
            }
            if self.conn.read_tls(&mut self.sock)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.conn
                .process_new_packets()
                .map_err(|_| io::ErrorKind::InvalidData)?;
        }
    }

    fn buffered(&mut self) -> io::Result<bool> {
        // A previous read may have decrypted multiple frames at once.
        match self.conn.reader().into_first_chunk() {
            Ok(bytes) => Ok(!bytes.is_empty()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(false),
            Err(e) => Err(e),
        }
    }
}

struct InputOnly<'a>(&'a mut dyn Wire);

impl Read for InputOnly<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read_input(buf)
    }
}

struct Incoming {
    until: Instant,
    clipboard: Option<Revision>,
}

struct Records {
    stream: Box<dyn Wire>,
    sender: Peer,
    generation: u64,
    timeout: Duration,
    pending: Option<[u8; REQUEST_LEN]>,
    decoder: framing::Decoder,
    incoming: Option<Incoming>,
    copies: clipboard::Copies,
    cancellations: cancel::Pending,
    playback_buf: Vec<u8>,
}

fn frame_error(error: FrameError) -> Error {
    match error {
        FrameError::Invalid => Error::Invalid,
        FrameError::Closed | FrameError::Io => Error::Unavailable,
    }
}

impl Records {
    fn deadline(&self) -> Option<Instant> {
        self.incoming
            .as_ref()
            .map(|r| r.until)
            .into_iter()
            .chain(self.copies.deadline())
            .chain(self.cancellations.deadline())
            .min()
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.write_until(bytes, None)
    }

    fn write_until(&mut self, bytes: &[u8], limit: Option<Instant>) -> Result<()> {
        self.begin_write(limit)?;
        let len =
            framing::frame_length(self.sender, self.generation, bytes).map_err(frame_error)?;
        // rustls can accept plaintext before the socket reports a failed write;
        // write_framed coalesces length + body and flushes all TLS output.
        self.stream
            .write_framed(len, bytes)
            .map_err(|_| Error::Unavailable)?;
        self.stream
            .socket()
            .remaining()
            .map_err(|_| Error::Unavailable)?;
        Ok(())
    }

    fn begin_write(&mut self, limit: Option<Instant>) -> Result<()> {
        let default = self
            .deadline()
            .unwrap_or_else(|| Instant::now() + self.timeout);
        self.stream.socket().until = limit.map_or(default, |until| default.min(until));
        self.stream
            .socket()
            .remaining()
            .map_err(|_| Error::Unavailable)?;
        // A partly written clipboard fragment already owns the head of the
        // TLS output buffer. Finish only that queued ciphertext under the
        // same bounded deadline before this record; never start another
        // fragment here. Revocation still refuses in `retire` while draining.
        if self.copies.draining() {
            self.finish_drain()?;
            self.stream
                .socket()
                .remaining()
                .map_err(|_| Error::Unavailable)?;
        }
        Ok(())
    }

    fn write_playback(&mut self, records: &[Vec<u8>]) -> Result<()> {
        if self.sender != Peer::Host
            || !(1..=crate::work_audio::MAX_PLAYBACK_BLOCKS).contains(&records.len())
            || self.copies.draining()
        {
            return Err(Error::Denied);
        }
        // Stage the entire observed burst before the first possible socket
        // wait. A blocked write cannot lead to another authorization or seal
        // under the previous observation. The peer still reads ordinary RWAU.
        self.playback_buf.clear();
        let needed: usize = records.iter().map(|bytes| 4 + bytes.len()).sum();
        if self.playback_buf.capacity() < needed {
            self.playback_buf.reserve(needed);
        }
        for bytes in records {
            if !bytes.starts_with(b"RWAU") {
                self.playback_buf.clear();
                return Err(Error::Invalid);
            }
            if let Err(err) =
                framing::write(&mut self.playback_buf, self.sender, self.generation, bytes)
            {
                self.playback_buf.clear();
                return Err(frame_error(err));
            }
        }
        self.begin_write(None)?;
        let result = self
            .stream
            .write_part(&self.playback_buf)
            .map_err(|_| Error::Unavailable);
        self.playback_buf.clear();
        result?;
        self.stream
            .socket()
            .remaining()
            .map_err(|_| Error::Unavailable)?;
        Ok(())
    }

    fn read(
        &mut self,
        wait: bool,
        clipboard: Option<Revision>,
        route: Option<&Route>,
    ) -> Result<Option<Received<Vec<u8>>>> {
        let peer = match self.sender {
            Peer::Nightjar => Peer::Host,
            Peer::Host => Peer::Nightjar,
        };
        self.copies.observe(clipboard);
        let mut read = self.incoming.take().unwrap_or_else(|| Incoming {
            until: Instant::now() + self.timeout,
            clipboard,
        });
        if read.clipboard != clipboard {
            read.clipboard = None;
        }
        if self.stream.buffered().map_err(|_| Error::Unavailable)? {
            self.stream
                .socket()
                .first_byte
                .get_or_insert_with(Instant::now);
        }
        // Taking the in-progress record above leaves the other absolute
        // deadlines in force, even for an unrelated or buffered frame.
        let until = self.deadline().map_or(read.until, |d| d.min(read.until));
        let socket = self.stream.socket();
        socket.until = until;
        socket.last_read = None;
        socket.remaining().map_err(|_| Error::Unavailable)?;
        if !wait {
            socket.start_poll()?;
        }
        let result = if self.copies.draining() {
            self.decoder.poll_for(
                &mut InputOnly(self.stream.as_mut()),
                peer,
                self.generation,
                route,
            )
        } else {
            self.decoder
                .poll_for(&mut self.stream, peer, self.generation, route)
        };
        let socket = self.stream.socket();
        if !wait {
            socket.end_poll()?;
        }
        let record = result.map_err(frame_error)?;
        socket.remaining().map_err(|_| Error::Unavailable)?;
        if !wait && record.is_none() && socket.first_byte.is_none() {
            return Ok(None); // A quiet socket has no running record deadline.
        }
        let Some(data) = record else {
            if wait {
                return Err(Error::Unavailable);
            }
            self.incoming = Some(read);
            return Ok(None);
        };
        let started = socket.first_byte.take().ok_or(Error::Unavailable)?;
        let last_read = socket.last_read;
        if self.stream.buffered().map_err(|_| Error::Unavailable)? {
            // The next frame is already in rustls. If we only drained
            // buffered bytes this turn, carry forward their original
            // timestamp and any loss of the local clipboard destination.
            let (next, destination) = match last_read {
                Some(at) => (at, clipboard),
                None => (started, read.clipboard),
            };
            self.stream.socket().first_byte = Some(next);
            self.incoming = Some(Incoming {
                until: next + self.timeout,
                clipboard: destination,
            });
        }
        Ok(Some(Received {
            data,
            started,
            clipboard: read.clipboard,
        }))
    }

    // Only one outstanding bind per connection. Already bound channels may
    // continue in either direction while an answer is pending.
    fn request(&mut self, bytes: &[u8]) -> Result<()> {
        if self.pending.is_some() {
            return Err(Error::Conflict);
        }
        self.pending = Some(bytes.try_into().map_err(|_| Error::Invalid)?);
        Ok(())
    }

    fn answer(&mut self, bytes: &[u8]) -> Result<()> {
        let request = self.pending.as_ref().ok_or(Error::Stale)?;
        // Kind, generation, sequence and consent challenge must correlate.
        // The channel adapters also verify the full negotiated grant.
        if bytes.get(..6) != Some(&request[..6])
            || !matches!(bytes.get(7).copied(), Some(1 | super::REFUSED))
            || bytes.get(8..40) != Some(&request[8..40])
        {
            return Err(Error::Stale);
        }
        self.pending = None;
        Ok(())
    }
}

struct Live<B> {
    binding: B,
    context: fn(&B) -> &Context,
    records: Records,
    routes: BTreeMap<Service, Route>,
}

impl<B> Live<B> {
    fn unconfirmed_file_cancels(self) -> Vec<[u8; 16]> {
        let mut targets = self.records.cancellations.into_streams();
        // The server might already have accepted a bind whose reply this
        // socket never read. No file or consent is carried across this gap.
        if self.records.sender == Peer::Nightjar
            && let Some(request) = self.records.pending
            && let Some(stream) =
                super::file::paired_stream_id((self.context)(&self.binding), &request)
            && !targets.contains(&stream)
        {
            targets.push(stream);
        }
        targets
    }
}

/// A framed message on the current socket. The typed adapter still checks
/// the grant, local consent, nonce and inner authentication before any I/O.
pub enum Delivery {
    Binding(Service, Vec<u8>),
    Data(Route, Vec<u8>),
    Stopped(Route),
    Superseded,
    /// File and video records retain their own selection and lifetime.
    Other(Vec<u8>),
}

/// Local observations for one received record. The destination revision
/// survives only if supplied and unchanged across every poll.
pub struct Received<T> {
    pub data: T,
    pub started: Instant,
    pub clipboard: Option<Revision>,
}

/// A completed step of the private controller loop. The other protocols
/// (file transfers and video subscriptions) use their own typed adapters.
pub enum Event {
    Bound(Route),
    Refused(Service),
    Received(Route),
    Stopped(Route),
    Superseded,
    Other(Vec<u8>),
}

fn accepted(id: Weak<()>, reply: &[u8]) -> Result<Option<Route>> {
    if reply[7] == 1 && Service::from_kind(reply[5]).is_some() {
        return Route::from_reply(id, reply).map(Some);
    }
    Ok(None)
}

/// Retain the weak connection ID for the local disconnect callback. Any I/O
/// failure drops the binding before returning, fencing dependent deliveries
/// even if the callback has not yet run.
pub struct Transport<B> {
    live: Option<Live<B>>,
    id: Weak<()>,
    // Keep only opaque cancellation targets after a disconnect. Exporter
    // keys, routes and the old socket must still retire on every I/O error.
    unconfirmed: Vec<[u8; 16]>,
}
pub type ClientTransport = Transport<Client>;
pub type ServerTransport = Transport<Server>;

impl<B> Transport<B> {
    fn attach(
        binding: B,
        id: Weak<()>,
        stream: impl Wire + 'static,
        sender: Peer,
        context: fn(&B) -> &Context,
        timeout: Duration,
    ) -> Self {
        let generation = context(&binding).generation;
        Self {
            live: Some(Live {
                binding,
                context,
                routes: BTreeMap::new(),
                records: Records {
                    stream: Box::new(stream),
                    sender,
                    generation,
                    timeout,
                    pending: None,
                    decoder: framing::Decoder::default(),
                    incoming: None,
                    copies: clipboard::Copies::default(),
                    cancellations: cancel::Pending::default(),
                    playback_buf: Vec::new(),
                },
            }),
            id,
            unconfirmed: Vec::new(),
        }
    }

    pub fn awaiting_reply(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|live| live.records.pending.is_some())
    }

    /// Poll by this deadline even when the socket has gone quiet. It covers
    /// incoming records and unfinished clipboard copies in either direction.
    pub fn receive_deadline(&self) -> Option<Instant> {
        self.live.as_ref()?.records.deadline()
    }

    /// Check before reading a local device or invoking a handler, even if
    /// there is no socket activity. Retire the binding on a missed deadline.
    pub fn check_deadline(&mut self) -> Result<()> {
        if self.live.is_none() {
            return Err(Error::Stale);
        }
        if self
            .receive_deadline()
            .is_some_and(|until| Instant::now() >= until)
        {
            self.close();
            return Err(Error::Unavailable);
        }
        Ok(())
    }

    pub fn connection_id(&self) -> Weak<()> {
        self.id.clone()
    }

    pub fn close(&mut self) {
        if let Some(live) = self.live.take() {
            self.unconfirmed = live.unconfirmed_file_cancels();
        }
    }

    /// Snapshot this handle when registering a callback. Never look up a
    /// replacement by service on behalf of an old callback.
    pub fn route(&self, service: Service) -> Option<&Route> {
        self.live.as_ref()?.routes.get(&service)
    }

    /// Call after retiring local delivery. A delayed local stop must leave a
    /// replacement binding, and the rest of the connection, intact.
    pub fn stop(&mut self, route: &Route) -> Result<()> {
        self.check_deadline()?;
        if self.route(route.service()) != Some(route) {
            return Err(Error::Stale);
        }
        self.run(|live| {
            live.records.copies.retire(route.service())?;
            live.routes.remove(&route.service());
            let record = route.encode((live.context)(&live.binding), live.records.sender)?;
            live.records.write(&record)
        })
    }

    // Taking ownership here also retires the lease if a handler unwinds.
    fn run<T>(&mut self, f: impl FnOnce(&mut Live<B>) -> Result<T>) -> Result<T> {
        let mut live = self.live.take().ok_or(Error::Stale)?;
        match f(&mut live) {
            Ok(value) => {
                self.live = Some(live);
                Ok(value)
            }
            Err(error) => {
                self.unconfirmed = live.unconfirmed_file_cancels();
                Err(error)
            }
        }
    }

    /// Write one sealed channel record or a Nightjar bind request. Only
    /// ServerTransport::respond can send an affirmative bind response.
    pub fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.send_with(bytes, None)
    }

    /// Write one sealed record bounded by a caller-supplied cumulative
    /// deadline so fragmented multi-record deliveries (such as one video
    /// picture) cannot renew a fresh socket timeout per record.
    pub fn send_until(&mut self, bytes: &[u8], until: Instant) -> Result<()> {
        self.send_with(bytes, Some(until))
    }

    fn send_with(&mut self, bytes: &[u8], until: Option<Instant>) -> Result<()> {
        if bytes.starts_with(b"RWST")
            || bytes.starts_with(b"RWFC")
            || bytes.starts_with(b"RWCF")
            || (bytes.starts_with(b"RWCB")
                && self
                    .route(Service::Clipboard)
                    .is_some_and(Route::interleaved))
        {
            return Err(Error::Denied);
        }
        self.run(|live| {
            let r = &mut live.records;
            if bytes.starts_with(b"RWBN") {
                if r.sender != Peer::Nightjar {
                    return Err(Error::Denied);
                }
                r.request(bytes)?;
            }
            r.write_until(bytes, until)
        })
    }

    /// Read one record. Dispatch it through the corresponding typed channel
    /// before delivery. A frame header alone cannot authorize an operation.
    pub fn receive(&mut self) -> Result<Vec<u8>> {
        self.read_record(true, None)?
            .map(|record| record.data)
            .ok_or(Error::Unavailable)
    }

    fn read_record(
        &mut self,
        wait: bool,
        clipboard: Option<Revision>,
    ) -> Result<Option<Received<Vec<u8>>>> {
        let id = self.id.clone();
        self.run(|live| {
            let record = loop {
                let Some(record) =
                    live.records
                        .read(wait, clipboard, live.routes.get(&Service::Clipboard))?
                else {
                    return Ok(None);
                };
                if let Some(record) = live.assemble(record)? {
                    break record;
                }
                if !wait {
                    return Ok(None);
                }
            };
            let r = &mut live.records;
            let bytes = record.data.as_slice();
            if bytes.starts_with(b"RWBN") {
                match r.sender {
                    Peer::Nightjar => {
                        // Correlate and authenticate the reply even when the
                        // user cancelled during the round trip. We may have
                        // to stop the newly opened remote route immediately.
                        let request = r.pending.as_ref().ok_or(Error::Stale)?;
                        let context = (live.context)(&live.binding);
                        if bytes[7] == super::REFUSED {
                            if !bool::from(context.refusal(request).as_slice().ct_eq(bytes)) {
                                return Err(Error::Stale);
                            }
                        } else {
                            let (body, tag) = bytes.split_at(bytes.len() - 32);
                            context
                                .mac(2, request, body)
                                .verify_slice(tag)
                                .map_err(|_| Error::Stale)?;
                        }
                        r.answer(bytes)?;
                        if let Some(route) = accepted(id, bytes)? {
                            live.records.copies.retire(route.service())?;
                            live.routes.insert(route.service(), route);
                        }
                    }
                    Peer::Host => r.request(bytes)?,
                }
            }
            Ok(Some(record))
        })
    }

    /// Return control on a partial record so the caller can service local
    /// releases and privacy changes. A later blocking receive can finish it.
    pub fn receive_if_ready(&mut self) -> Result<Option<Vec<u8>>> {
        Ok(self.read_record(false, None)?.map(|record| record.data))
    }

    pub fn delivery(&mut self, wait: bool) -> Result<Option<Delivery>> {
        Ok(self.delivery_at(wait, None)?.map(|record| record.data))
    }

    /// Keep a local clipboard destination stable through a fragmented read.
    /// No clipboard bytes or device state are read by this transport.
    pub fn delivery_at(
        &mut self,
        wait: bool,
        clipboard: Option<Revision>,
    ) -> Result<Option<Received<Delivery>>> {
        let Some(Received {
            data,
            started,
            clipboard,
        }) = self.read_record(wait, clipboard)?
        else {
            return Ok(None);
        };
        Ok(Some(Received {
            data: self.classify(data)?,
            started,
            clipboard,
        }))
    }

    // Match the exact stream ID before a delayed event can reach a replacement.
    fn classify(&mut self, bytes: Vec<u8>) -> Result<Delivery> {
        let id = self.id.clone();
        self.run(|live| {
            let service = match &bytes[..4] {
                b"RWFC" => {
                    if live.records.sender == Peer::Host {
                        // Only handle_file_cancel can consume and acknowledge a command.
                        return Ok(Delivery::Other(bytes));
                    }
                    live.records
                        .cancellations
                        .acknowledge((live.context)(&live.binding), &bytes)?;
                    return Ok(Delivery::Superseded);
                }
                b"RWFT" if live.records.cancellations.discard(&bytes) => {
                    return Ok(Delivery::Superseded);
                }
                b"RWST" => {
                    let sender = match live.records.sender {
                        Peer::Nightjar => Peer::Host,
                        Peer::Host => Peer::Nightjar,
                    };
                    let ctx = (live.context)(&live.binding);
                    let route = Route::decode(ctx, id, sender, &bytes)?;
                    if route.sequence() > ctx.sequence {
                        return Err(Error::Stale);
                    }
                    if live.routes.get(&route.service()) != Some(&route) {
                        return Ok(Delivery::Superseded);
                    }
                    live.records.copies.retire(route.service())?;
                    live.routes.remove(&route.service());
                    return Ok(Delivery::Stopped(route));
                }
                b"RWBN" => {
                    return Ok(match Service::from_kind(bytes[5]) {
                        Some(kind) => Delivery::Binding(kind, bytes),
                        None => Delivery::Other(bytes),
                    });
                }
                b"RWIP" => Service::Input,
                b"RWCB" => Service::Clipboard,
                b"RWWA" => Service::WebAuthn,
                b"RWCF" => return Ok(Delivery::Superseded),
                b"RWAU" => Service::from_kind(bytes[5]).ok_or(Error::Invalid)?,
                b"RWFT" | b"RWVD" => return Ok(Delivery::Other(bytes)),
                _ => return Err(Error::Invalid),
            };
            Ok(match live.routes.get(&service) {
                Some(route) if route.matches_stream(&bytes[16..32]) => {
                    Delivery::Data(route.clone(), bytes)
                }
                _ => Delivery::Superseded,
            })
        })
    }
}

impl ClientTransport {
    /// Consume the completed, dedicated mTLS stream and the live host pin.
    pub fn new(
        stream: StreamOwned<ClientConnection, TcpStream>,
        paired_host: &[u8],
        token: &str,
        generation: u64,
        timeout: Duration,
    ) -> Result<Self> {
        let binding = Client::from_tls(&stream.conn, paired_host, token, generation)?;
        let id = binding.connection_id();
        let stream = StreamOwned::new(stream.conn, Socket::new(stream.sock, timeout)?);
        Ok(Self::attach(
            binding,
            id,
            stream,
            Peer::Nightjar,
            |client| &client.context,
            timeout,
        ))
    }

    /// Borrow the binding for the matching Nightjar negotiation or acceptance.
    pub fn binding(&mut self) -> Result<&mut Client> {
        self.check_deadline()?;
        self.live
            .as_mut()
            .map(|l| &mut l.binding)
            .ok_or(Error::Stale)
    }
}

impl ServerTransport {
    /// Submit one complete, freshly authorized pull to TLS in a single
    /// write. An invalid or ambiguous write retires the connection.
    pub fn send_playback_batch(&mut self, route: &Route, records: &[Vec<u8>]) -> Result<()> {
        if route.service() != Service::Playback || self.route(Service::Playback) != Some(route) {
            return Err(Error::Stale);
        }
        self.run(|live| live.records.write_playback(records))
    }

    /// Check the attachment before pinning this connection to a controller.
    pub fn matches(&self, token: &str, generation: u64) -> bool {
        self.live.as_ref().is_some_and(|live| {
            let ctx = &live.binding.0;
            ctx.generation == generation && bool::from(ctx.token.as_bytes().ct_eq(token.as_bytes()))
        })
    }

    /// Consume the completed, dedicated mTLS stream and the live client pin.
    pub fn new(
        stream: StreamOwned<ServerConnection, TcpStream>,
        paired_client: &[u8],
        token: &str,
        generation: u64,
        timeout: Duration,
    ) -> Result<Self> {
        let binding = Server::from_tls(&stream.conn, paired_client, token, generation)?;
        let id = binding.connection_id();
        let stream = StreamOwned::new(stream.conn, Socket::new(stream.sock, timeout)?);
        Ok(Self::attach(
            binding,
            id,
            stream,
            Peer::Host,
            |server| &server.0,
            timeout,
        ))
    }

    /// Apply the host's live policy to the exact received request. An
    /// undeliverable answer returns false inside the handler so it can unwind
    /// the new route immediately. Only a verified, consumed request is
    /// eligible for a refusal that keeps the other channels open.
    pub fn respond<T, E: From<Error>>(
        &mut self,
        bind: impl FnOnce(
            &mut Server,
            &[u8],
            &mut dyn FnMut(&[u8]) -> bool,
        ) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        self.check_deadline()?;
        let id = self.id.clone();
        self.run(|live| {
            let r = &mut live.records;
            let request = r.pending.ok_or(Error::Stale)?;
            let expected = live.binding.0.next()?;
            if expected != super::number(&request, 16) {
                return Err(Error::Stale);
            }
            let mut delivered = None;
            let mut active = None;
            let result = bind(&mut live.binding, &request, &mut |reply| {
                let sent = delivered.is_none()
                    && reply.get(7) == Some(&1)
                    && r.answer(reply)
                        .and_then(|_| {
                            active = accepted(id.clone(), reply)?;
                            r.write(reply)
                        })
                        .is_ok();
                delivered = Some(sent);
                sent
            });
            if live.binding.0.sequence != expected {
                return Err(Error::Stale);
            }
            match (delivered, &result) {
                (Some(true), Ok(_)) => {
                    if let Some(route) = active {
                        live.records.copies.retire(route.service())?;
                        live.routes.insert(route.service(), route);
                    }
                }
                (None, Err(_)) => {
                    let refusal = live.binding.0.refusal(&request);
                    r.answer(&refusal)?;
                    r.write(&refusal)?;
                }
                _ => return Err(Error::Unavailable),
            }
            Ok(result)
        })?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        net::TcpListener,
        sync::{Arc, Mutex},
    };
    use zeroize::Zeroizing;

    struct FakeWire {
        sock: Socket,
        observed_deadlines: Arc<Mutex<Vec<Instant>>>,
        written: Arc<Mutex<Vec<u8>>>,
        write_delay: Duration,
    }

    impl Read for FakeWire {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::WouldBlock.into())
        }
    }

    impl Write for FakeWire {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.sock.remaining()?;
            self.observed_deadlines
                .lock()
                .unwrap()
                .push(self.sock.until);
            if !self.write_delay.is_zero() {
                std::thread::sleep(self.write_delay);
                self.sock.remaining()?;
            }
            self.written.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.sock.remaining()?;
            Ok(())
        }
    }

    impl Wire for FakeWire {
        fn socket(&mut self) -> &mut Socket {
            &mut self.sock
        }
        fn buffered(&mut self) -> io::Result<bool> {
            Ok(false)
        }
        fn write_framed(&mut self, len: [u8; 4], bytes: &[u8]) -> io::Result<()> {
            self.sock.remaining()?;
            self.observed_deadlines
                .lock()
                .unwrap()
                .push(self.sock.until);
            if !self.write_delay.is_zero() {
                std::thread::sleep(self.write_delay);
                self.sock.remaining()?;
            }
            let mut written = self.written.lock().unwrap();
            written.extend_from_slice(&len);
            written.extend_from_slice(bytes);
            Ok(())
        }
        fn write_part(&mut self, frame: &[u8]) -> io::Result<()> {
            self.write_all(frame)
        }
        fn read_input(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::WouldBlock.into())
        }
    }

    fn loopback_socket(timeout: Duration) -> (Socket, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        (Socket::new(server, timeout).unwrap(), client)
    }

    pub(super) struct TestTransport {
        pub(super) transport: Transport<Context>,
        deadlines: Arc<Mutex<Vec<Instant>>>,
        written: Arc<Mutex<Vec<u8>>>,
        _peer: TcpStream,
    }

    pub(super) fn test_transport(timeout: Duration, write_delay: Duration) -> TestTransport {
        let (sock, peer) = loopback_socket(timeout);
        let deadlines = Arc::new(Mutex::new(Vec::new()));
        let written = Arc::new(Mutex::new(Vec::new()));
        let wire = FakeWire {
            sock,
            observed_deadlines: deadlines.clone(),
            written: written.clone(),
            write_delay,
        };
        let owner = Arc::new(());
        let ctx = Context {
            token: Zeroizing::new("work-tok".into()),
            generation: 7,
            sequence: 0,
            exporter: Zeroizing::new([0x55; 32]),
        };
        let transport = Transport::attach(
            ctx,
            Arc::downgrade(&owner),
            wire,
            Peer::Host,
            |c| c,
            timeout,
        );
        TestTransport {
            transport,
            deadlines,
            written,
            _peer: peer,
        }
    }

    #[test]
    fn send_until_enforces_cumulative_budget_without_renewing_per_record_timeout() {
        let mut harness = test_transport(Duration::from_secs(15), Duration::from_millis(15));
        let record = super::super::video_record(7, (1, 1), &[0xab; 64]).unwrap();

        // Two writes within the same cumulative deadline share the exact deadline
        // instead of renewing a fresh 15 s socket timeout per record.
        let budget = Instant::now() + Duration::from_millis(500);
        harness.transport.send_until(&record, budget).unwrap();
        harness.transport.send_until(&record, budget).unwrap();
        let seen = harness.deadlines.lock().unwrap().clone();
        assert!(!seen.is_empty());
        assert!(
            seen.iter().all(|&until| until == budget),
            "every record must stay clamped to the shared cumulative deadline"
        );
        assert!(!harness.written.lock().unwrap().is_empty());

        // Once the cumulative deadline elapses across records, the next write fails
        // immediately with Unavailable and closes the transport.
        let tight_budget = Instant::now() + Duration::from_millis(20);
        let mut writes = 0usize;
        let mut failed = None;
        for _ in 0..8 {
            match harness.transport.send_until(&record, tight_budget) {
                Ok(()) => writes += 1,
                Err(err) => {
                    failed = Some(err);
                    break;
                }
            }
        }
        assert_eq!(failed, Some(Error::Unavailable));
        assert!(
            writes < 8,
            "cumulative deadline must abort mid-batch instead of renewing per record"
        );
        // Subsequent writes see the transport closed (Stale).
        assert_eq!(
            harness
                .transport
                .send_until(&record, Instant::now() + Duration::from_secs(1)),
            Err(Error::Stale)
        );
    }

    #[test]
    fn send_until_refuses_already_expired_deadline_before_writing_bytes() {
        let mut harness = test_transport(Duration::from_secs(15), Duration::ZERO);
        let record = super::super::video_record(7, (1, 1), &[0xcd; 32]).unwrap();
        let expired = Instant::now()
            .checked_sub(Duration::from_millis(1))
            .unwrap_or_else(Instant::now);
        assert_eq!(
            harness.transport.send_until(&record, expired),
            Err(Error::Unavailable)
        );
        assert!(harness.written.lock().unwrap().is_empty());
    }

    const PARTIAL_GENERATION: u64 = 7;

    #[derive(Default)]
    struct WireControl {
        pending: Vec<u8>,
        partial: Option<usize>,
        block_pending: bool,
        part_writes: usize,
    }

    // Models rustls' ordered output buffer: one clipboard fragment can be
    // partly written to the socket, leaving the rest queued ahead of any
    // later plaintext.
    struct PartialWire {
        sock: Socket,
        deadlines: Arc<Mutex<Vec<Instant>>>,
        written: Arc<Mutex<Vec<u8>>>,
        control: Arc<Mutex<WireControl>>,
    }

    impl PartialWire {
        fn drain(&mut self, frame: &[u8]) -> io::Result<()> {
            let mut control = self.control.lock().unwrap();
            if !frame.is_empty() {
                control.part_writes += 1;
                control.pending.extend_from_slice(frame);
            }
            if control.pending.is_empty() {
                return Ok(());
            }
            self.sock.remaining()?;
            self.deadlines.lock().unwrap().push(self.sock.until);
            if let Some(limit) = control.partial.take() {
                let count = limit.min(control.pending.len());
                let chunk: Vec<u8> = control.pending.drain(..count).collect();
                self.written.lock().unwrap().extend_from_slice(&chunk);
                if !control.pending.is_empty() {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                return Ok(());
            }
            if control.block_pending {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let pending = std::mem::take(&mut control.pending);
            self.written.lock().unwrap().extend_from_slice(&pending);
            Ok(())
        }
    }

    impl Read for PartialWire {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::WouldBlock.into())
        }
    }

    impl Write for PartialWire {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            // StreamOwned flushes pending TLS output before new plaintext.
            self.drain(&[])?;
            self.sock.remaining()?;
            self.deadlines.lock().unwrap().push(self.sock.until);
            self.written.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.drain(&[])?;
            self.sock.remaining()?;
            Ok(())
        }
    }

    impl Wire for PartialWire {
        fn socket(&mut self) -> &mut Socket {
            &mut self.sock
        }
        fn buffered(&mut self) -> io::Result<bool> {
            Ok(false)
        }
        fn write_framed(&mut self, len: [u8; 4], bytes: &[u8]) -> io::Result<()> {
            self.drain(&[])?;
            self.sock.remaining()?;
            self.deadlines.lock().unwrap().push(self.sock.until);
            let mut written = self.written.lock().unwrap();
            written.extend_from_slice(&len);
            written.extend_from_slice(bytes);
            Ok(())
        }
        fn write_part(&mut self, frame: &[u8]) -> io::Result<()> {
            self.drain(frame)
        }
        fn read_input(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::WouldBlock.into())
        }
    }

    struct PartialHarness {
        transport: Transport<Context>,
        deadlines: Arc<Mutex<Vec<Instant>>>,
        written: Arc<Mutex<Vec<u8>>>,
        control: Arc<Mutex<WireControl>>,
        _peer: TcpStream,
        _owner: Arc<()>,
    }

    fn partial_transport(sender: Peer, timeout: Duration) -> PartialHarness {
        let (sock, peer) = loopback_socket(timeout);
        let deadlines = Arc::new(Mutex::new(Vec::new()));
        let written = Arc::new(Mutex::new(Vec::new()));
        let control = Arc::new(Mutex::new(WireControl::default()));
        let wire = PartialWire {
            sock,
            deadlines: deadlines.clone(),
            written: written.clone(),
            control: control.clone(),
        };
        let owner = Arc::new(());
        let ctx = Context {
            token: Zeroizing::new("work-tok".into()),
            generation: PARTIAL_GENERATION,
            sequence: 0,
            exporter: Zeroizing::new([0x55; 32]),
        };
        let transport =
            Transport::attach(ctx, Arc::downgrade(&owner), wire, sender, |c| c, timeout);
        PartialHarness {
            transport,
            deadlines,
            written,
            control,
            _peer: peer,
            _owner: owner,
        }
    }

    fn clipboard_fixture(sender: Peer, id: Weak<()>, body_len: usize) -> (Route, Vec<u8>) {
        let stream = [0x3c; 16];
        let sequence = 5u64;
        let mut reply = vec![0u8; super::super::RESPONSE_LEN];
        reply[..4].copy_from_slice(b"RWBN");
        reply[4] = 1;
        reply[5] = super::super::INTERLEAVED_CLIPBOARD;
        reply[7] = 1;
        reply[8..16].copy_from_slice(&PARTIAL_GENERATION.to_le_bytes());
        reply[16..24].copy_from_slice(&sequence.to_le_bytes());
        reply[super::super::BODY..super::super::BODY + 16].copy_from_slice(&stream);
        let route = Route::from_reply(id, &reply).unwrap();

        let direction = if sender == Peer::Host { 1 } else { 2 };
        let total = 44 + body_len + 16;
        let mut record = Vec::with_capacity(total);
        record.extend_from_slice(b"RWCB");
        record.extend_from_slice(&[1, direction, 0, 0]);
        record.extend_from_slice(&PARTIAL_GENERATION.to_le_bytes());
        record.extend_from_slice(&stream);
        record.extend_from_slice(&sequence.to_le_bytes());
        record.extend_from_slice(&(body_len as u32).to_le_bytes());
        record.extend(std::iter::repeat_n(0x5a, body_len));
        record.extend_from_slice(&[0xa5; 16]);
        (route, record)
    }

    fn framed(sender: Peer, record: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        framing::write(&mut out, sender, PARTIAL_GENERATION, record).unwrap();
        out
    }

    #[test]
    fn playback_submits_one_bounded_write_only_after_validating_every_block() {
        use crate::work_audio::MAX_PLAYBACK_BLOCKS;
        let mut block = vec![0u8; 40 + 480 * 2 + 16];
        block[..8].copy_from_slice(b"RWAU\x01\x01\0\0");
        block[8..16].copy_from_slice(&PARTIAL_GENERATION.to_le_bytes());
        let mut h = partial_transport(Peer::Host, Duration::from_secs(2));
        let records = &mut h.transport.live.as_mut().unwrap().records;
        let mut batch = vec![block.clone(); MAX_PLAYBACK_BLOCKS + 1];
        assert_eq!(records.write_playback(&batch), Err(Error::Denied));
        batch.pop();
        batch.last_mut().unwrap()[5] = 2;
        assert_eq!(records.write_playback(&batch), Err(Error::Invalid));
        assert!(h.written.lock().unwrap().is_empty());
        batch.last_mut().unwrap()[5] = 1;
        records.write_playback(&batch).unwrap();
        assert_eq!(h.control.lock().unwrap().part_writes, 1);
        assert_eq!(
            *h.written.lock().unwrap(),
            framed(Peer::Host, &block).repeat(MAX_PLAYBACK_BLOCKS)
        );
    }

    fn expected_clipboard_part(sender: Peer, record: &[u8], index: usize) -> Vec<u8> {
        let mut outgoing = super::super::clipboard_parts::Outgoing::new(
            record.to_vec(),
            sender,
            PARTIAL_GENERATION,
        )
        .unwrap();
        let mut part = None;
        for current in 0..=index {
            let next = outgoing.next_part().unwrap();
            if current == index {
                part = Some(next);
            }
        }
        framed(sender, &part.unwrap())
    }

    fn start_partial_upload(
        harness: &mut PartialHarness,
        sender: Peer,
        body_len: usize,
        partial: usize,
    ) -> (Route, ClipboardSend, Vec<u8>) {
        let id = harness.transport.connection_id();
        let (route, record) = clipboard_fixture(sender, id, body_len);
        harness
            .transport
            .live
            .as_mut()
            .unwrap()
            .routes
            .insert(Service::Clipboard, route.clone());
        let ticket = harness.transport.queue_clipboard(&route, record).unwrap();
        harness.control.lock().unwrap().partial = Some(partial);
        assert_eq!(
            harness.transport.flush_clipboard(&route, &ticket),
            Ok(false)
        );
        assert!(harness.transport.clipboard_write_pending());
        let partial_bytes = harness.written.lock().unwrap().clone();
        assert_eq!(partial_bytes.len(), partial);
        (route, ticket, partial_bytes)
    }

    fn exercise_partial_interleaving(sender: Peer, normal: Vec<u8>) {
        let mut harness = partial_transport(sender, Duration::from_secs(5));
        let (route, record) = clipboard_fixture(
            sender,
            harness.transport.connection_id(),
            super::super::clipboard_parts::PAYLOAD,
        );
        let part0 = expected_clipboard_part(sender, &record, 0);
        let part1 = expected_clipboard_part(sender, &record, 1);
        let normal_wire = framed(sender, &normal);
        harness
            .transport
            .live
            .as_mut()
            .unwrap()
            .routes
            .insert(Service::Clipboard, route.clone());
        let ticket = harness.transport.queue_clipboard(&route, record).unwrap();
        let cut = part0.len() / 2;
        harness.control.lock().unwrap().partial = Some(cut);
        assert_eq!(
            harness.transport.flush_clipboard(&route, &ticket),
            Ok(false)
        );
        assert_eq!(harness.written.lock().unwrap().as_slice(), &part0[..cut]);
        assert_eq!(harness.control.lock().unwrap().part_writes, 1);

        harness.transport.send(&normal).unwrap();
        assert!(!harness.transport.clipboard_write_pending());
        let mut expected = part0.clone();
        expected.extend_from_slice(&normal_wire);
        assert_eq!(harness.written.lock().unwrap().as_slice(), expected);
        assert_eq!(harness.control.lock().unwrap().part_writes, 1);
        assert!(!harness.deadlines.lock().unwrap().is_empty());

        // Only a later authorized clipboard tick may start the next fragment.
        assert_eq!(harness.transport.flush_clipboard(&route, &ticket), Ok(true));
        expected.extend_from_slice(&part1);
        assert_eq!(harness.written.lock().unwrap().as_slice(), expected);
        assert_eq!(harness.control.lock().unwrap().part_writes, 2);
        assert!(!harness.transport.clipboard_write_pending());
    }

    #[test]
    fn partial_clipboard_write_finishes_before_host_video_once_in_order() {
        let normal = super::super::video_record(PARTIAL_GENERATION, (2, 3), &[0xab; 64]).unwrap();
        exercise_partial_interleaving(Peer::Host, normal);
    }

    #[test]
    fn partial_clipboard_write_finishes_before_input_record_once_in_order() {
        let mut normal = vec![0u8; 80];
        normal[..4].copy_from_slice(b"RWIP");
        normal[4] = 1;
        normal[8..16].copy_from_slice(&PARTIAL_GENERATION.to_le_bytes());
        exercise_partial_interleaving(Peer::Nightjar, normal);
    }

    #[test]
    fn partial_final_clipboard_fragment_acknowledges_on_authorized_flush() {
        let mut harness = partial_transport(Peer::Host, Duration::from_secs(5));
        let id = harness.transport.connection_id();
        let (route, record) = clipboard_fixture(Peer::Host, id, 128);
        let part0 = expected_clipboard_part(Peer::Host, &record, 0);
        let normal = super::super::video_record(PARTIAL_GENERATION, (4, 5), &[0xcd; 32]).unwrap();
        let normal_wire = framed(Peer::Host, &normal);
        harness
            .transport
            .live
            .as_mut()
            .unwrap()
            .routes
            .insert(Service::Clipboard, route.clone());
        let ticket = harness.transport.queue_clipboard(&route, record).unwrap();
        harness.control.lock().unwrap().partial = Some(part0.len() - 7);
        assert_eq!(
            harness.transport.flush_clipboard(&route, &ticket),
            Ok(false)
        );
        assert!(harness.transport.clipboard_write_pending());

        harness.transport.send(&normal).unwrap();
        assert!(!harness.transport.clipboard_write_pending());
        let mut expected = part0;
        expected.extend_from_slice(&normal_wire);
        assert_eq!(harness.written.lock().unwrap().as_slice(), expected);

        assert_eq!(harness.transport.flush_clipboard(&route, &ticket), Ok(true));
        assert_eq!(harness.written.lock().unwrap().as_slice(), expected);
        assert_eq!(harness.control.lock().unwrap().part_writes, 1);
    }

    #[test]
    fn partial_clipboard_write_never_waives_deadline_or_emits_normal_early() {
        let normal = super::super::video_record(PARTIAL_GENERATION, (6, 7), &[0xef; 32]).unwrap();

        // An expired original clipboard deadline aborts before draining or
        // writing the normal record, and retires the live transport.
        let mut harness = partial_transport(Peer::Host, Duration::from_secs(5));
        let (route, ticket, partial) = start_partial_upload(&mut harness, Peer::Host, 128, 20);
        harness
            .transport
            .live
            .as_mut()
            .unwrap()
            .records
            .set_upload_until(Instant::now() - Duration::from_millis(1));
        assert_eq!(harness.transport.send(&normal), Err(Error::Unavailable));
        assert_eq!(harness.written.lock().unwrap().as_slice(), partial);
        assert_eq!(harness.transport.send(&normal), Err(Error::Stale));
        assert_eq!(
            harness.transport.flush_clipboard(&route, &ticket),
            Err(Error::Stale)
        );
        assert_eq!(harness.control.lock().unwrap().part_writes, 1);

        // A blocked drain fails closed under the bounded write deadline with
        // no normal bytes and no partially completed clipboard frame resumed.
        let mut harness = partial_transport(Peer::Host, Duration::from_secs(5));
        let (route, ticket, partial) = start_partial_upload(&mut harness, Peer::Host, 128, 20);
        harness.control.lock().unwrap().block_pending = true;
        assert_eq!(harness.transport.send(&normal), Err(Error::Unavailable));
        assert_eq!(harness.written.lock().unwrap().as_slice(), partial);
        assert_eq!(harness.transport.send(&normal), Err(Error::Stale));
        assert_eq!(
            harness.transport.flush_clipboard(&route, &ticket),
            Err(Error::Stale)
        );
        assert_eq!(harness.control.lock().unwrap().part_writes, 1);
    }

    #[test]
    fn write_until_coalesces_length_and_body_into_single_framed_submission() {
        let mut harness = test_transport(Duration::from_secs(15), Duration::ZERO);
        let record = super::super::video_record(7, (1, 1), &[0xab; 128]).unwrap();
        harness.transport.send(&record).unwrap();
        assert_eq!(
            harness.deadlines.lock().unwrap().len(),
            1,
            "length prefix and record body must be submitted in one coalesced write_framed call"
        );
        let mut expected = (record.len() as u32).to_le_bytes().to_vec();
        expected.extend_from_slice(&record);
        assert_eq!(*harness.written.lock().unwrap(), expected);
    }

    #[test]
    fn write_playback_reuses_buffer_allocation_across_batches() {
        let mut block = vec![0u8; 40 + 480 * 2 + 16];
        block[..8].copy_from_slice(b"RWAU\x01\x01\0\0");
        block[8..16].copy_from_slice(&PARTIAL_GENERATION.to_le_bytes());
        let mut h = partial_transport(Peer::Host, Duration::from_secs(2));
        let records = &mut h.transport.live.as_mut().unwrap().records;
        let batch = vec![block.clone(), block.clone()];
        records.write_playback(&batch).unwrap();
        assert!(records.playback_buf.is_empty());
        let cap = records.playback_buf.capacity();
        let ptr = records.playback_buf.as_ptr();
        assert!(cap >= 2 * (4 + block.len()));
        records.write_playback(&batch).unwrap();
        assert!(records.playback_buf.is_empty());
        assert_eq!(records.playback_buf.capacity(), cap);
        assert_eq!(records.playback_buf.as_ptr(), ptr);
    }

    #[test]
    fn socket_tracks_nonblocking_and_quantizes_timeouts_conservatively() {
        assert_eq!(quantize_timeout_ms(Duration::from_nanos(1)), 1);
        assert_eq!(quantize_timeout_ms(Duration::from_millis(1)), 1);
        assert_eq!(quantize_timeout_ms(Duration::from_millis(20)), 20);
        assert_eq!(quantize_timeout_ms(Duration::from_millis(100)), 100);
        assert_eq!(quantize_timeout_ms(Duration::from_millis(101)), 110);
        assert_eq!(quantize_timeout_ms(Duration::from_millis(500)), 500);
        assert_eq!(quantize_timeout_ms(Duration::from_millis(1000)), 1000);
        assert_eq!(quantize_timeout_ms(Duration::from_millis(1901)), 2000);
        assert_eq!(quantize_timeout_ms(Duration::from_millis(1999)), 2000);
        assert_eq!(quantize_timeout_ms(Duration::from_millis(14_901)), 15_000);
        assert_eq!(
            quantize_timeout_ms(MAX_RECORD_TIME),
            MAX_RECORD_TIME.as_millis() as u64
        );

        let (mut sock, mut peer) = loopback_socket(Duration::from_secs(5));
        assert!(!sock.nonblocking);
        assert_eq!(sock.last_read_timeout_ms, None);
        assert_eq!(sock.last_write_timeout_ms, None);

        // Poll enters nonblocking once and end_poll leaves it nonblocking.
        sock.until = Instant::now() + Duration::from_secs(2);
        sock.start_poll().unwrap();
        assert!(sock.nonblocking);
        let mut buf = [0u8; 8];
        assert_eq!(
            sock.read(&mut buf).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        sock.end_poll().unwrap();
        assert!(sock.nonblocking);

        // Blocking write transitions back to blocking and caches quantized write timeout.
        sock.until = Instant::now() + Duration::from_secs(2);
        assert_eq!(sock.write(b"ping").unwrap(), 4);
        assert!(!sock.nonblocking);
        assert_eq!(sock.last_write_timeout_ms, Some(2000));

        // Blocking read caches quantized read timeout and reads peer data.
        peer.write_all(b"pong").unwrap();
        sock.until = Instant::now() + Duration::from_secs(2);
        let mut out = [0u8; 4];
        sock.read_exact(&mut out).unwrap();
        assert_eq!(&out, b"pong");
        assert!(!sock.nonblocking);
        assert_eq!(sock.last_read_timeout_ms, Some(2000));
    }
}
