//! Loopback transactions through the shared Work socket endpoints.

use super::Attachment;
use super::{Client, Error, Paired, Server, tls::Sockets};
use rubylight_wire::work_bind::transport::{ClientTransport, ServerTransport, Transport};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(5);

pub(in super::super) struct TcpPair {
    pub(in super::super) client: ClientTransport,
    pub(in super::super) server: ServerTransport,
}

impl TcpPair {
    pub(in super::super) fn new(owner: &Attachment) -> Self {
        Self::open(&owner.workspace_token(), owner.generation)
    }

    fn open(token: &str, generation: u64) -> Self {
        Self::with_timeout(token, generation, TIMEOUT)
    }

    pub(in super::super) fn with_timeout(token: &str, generation: u64, timeout: Duration) -> Self {
        Self::from_sockets(Sockets::new(), token, generation, timeout)
    }

    pub(in super::super) fn constrained(owner: &Attachment) -> Self {
        Self::from_sockets(
            Sockets::constrained(),
            &owner.workspace_token(),
            owner.generation,
            TIMEOUT,
        )
    }

    fn from_sockets(sockets: Sockets, token: &str, generation: u64, timeout: Duration) -> Self {
        let client = ClientTransport::new(
            sockets.client,
            &sockets.server_der,
            token,
            generation,
            timeout,
        )
        .unwrap();
        let server = ServerTransport::new(
            sockets.server,
            &sockets.client_der,
            token,
            generation,
            timeout,
        )
        .unwrap();
        Self { client, server }
    }

    // Exercise independent close detection. Retain both endpoint objects to
    // ensure cleanup does not rely on dropping the entire fixture.
    pub(in super::super) fn disconnect(&mut self) {
        self.client.close();
        assert_eq!(self.server.receive(), Err(Error::Unavailable));
        assert_eq!(self.server.receive(), Err(Error::Stale));
        assert!(self.server.connection_id().upgrade().is_none());
        assert!(self.client.connection_id().upgrade().is_none());
    }
}

fn deliver<S: Send, R>(
    sender: &mut Transport<S>,
    receiver: &mut Transport<R>,
    data: &[u8],
) -> Vec<u8> {
    // Sender and receiver must make progress independently even when the
    // record is larger than the kernel's TCP buffer.
    std::thread::scope(|scope| {
        let sending = scope.spawn(|| sender.send(data));
        let received = receiver.receive().unwrap();
        sending.join().unwrap().unwrap();
        received
    })
}

impl Paired for TcpPair {
    fn client(&mut self) -> &mut Client {
        self.client.binding().unwrap()
    }
    fn send_to_server(&mut self, data: &[u8]) -> Vec<u8> {
        deliver(&mut self.client, &mut self.server, data)
    }
    fn send_to_client(&mut self, data: &[u8]) -> Vec<u8> {
        deliver(&mut self.server, &mut self.client, data)
    }
    fn exchange<T, E: From<Error>>(
        &mut self,
        request: &[u8],
        bind: impl FnOnce(&mut Server, &[u8], &mut dyn FnMut(&[u8]) -> bool) -> Result<T, E>,
    ) -> Result<(T, Vec<u8>), E> {
        self.client.send(request)?;
        self.server.receive()?;
        let link = self.server.respond(bind)?;
        Ok((link, self.client.receive()?))
    }
}

#[test]
fn sockets_require_exact_paired_leaves_and_bounded_deadlines() {
    let pair = Sockets::new();
    assert_eq!(
        ClientTransport::new(pair.client, &pair.client_der, "work", 4, TIMEOUT).err(),
        Some(Error::Denied)
    );
    assert_eq!(
        ServerTransport::new(pair.server, &pair.server_der, "work", 4, TIMEOUT).err(),
        Some(Error::Denied)
    );

    let pair = Sockets::new();
    assert_eq!(
        ClientTransport::new(pair.client, &pair.server_der, "work", 4, Duration::ZERO).err(),
        Some(Error::Invalid)
    );
    assert_eq!(
        ServerTransport::new(pair.server, &pair.client_der, "work", 4, Duration::MAX).err(),
        Some(Error::Invalid)
    );
}

#[test]
fn eof_timeout_and_invalid_prefix_retire_the_binding_before_return() {
    use std::io::Write;
    for (prefix, disconnect, expected) in [
        (vec![96, 0], true, Error::Unavailable),
        (vec![96, 0, 0, 0, b'R'], false, Error::Unavailable),
        (u32::MAX.to_le_bytes().to_vec(), false, Error::Invalid),
    ] {
        let mut pair = Sockets::new();
        let mut host = ServerTransport::new(
            pair.server,
            &pair.client_der,
            "work",
            5,
            Duration::from_millis(250),
        )
        .unwrap();
        let identity = host.connection_id();
        pair.client.write_all(&prefix).unwrap();
        pair.client.flush().unwrap();
        if disconnect {
            drop(pair.client);
        }
        assert_eq!(host.receive().err(), Some(expected));
        assert!(identity.upgrade().is_none());
        assert_eq!(host.send(&[]), Err(Error::Stale));
        assert_eq!(host.receive().err(), Some(Error::Stale));
        host.close();
    }
}

#[test]
fn a_second_bind_before_the_reply_or_a_reply_without_a_request_is_terminal() {
    let mut tls = TcpPair::open("work", 6);
    let (_, first) = tls.client().begin(super::playback()).unwrap();
    let (_, second) = tls.client().begin(super::playback()).unwrap();
    tls.client.send(&first).unwrap();
    tls.server.receive().unwrap();
    assert_eq!(tls.client.send(&second), Err(Error::Conflict));
    assert!(tls.client.binding().is_err());
    let mut tls = TcpPair::open("work", 6);
    assert_eq!(
        tls.server.respond::<(), Error>(|_, _, _| panic!()),
        Err(Error::Stale)
    );
    assert_eq!(tls.client.receive().err(), Some(Error::Unavailable));
    assert!(tls.client.binding().is_err());
}

#[test]
fn stale_generation_and_failed_authentication_do_not_issue_a_reply() {
    for generation in [5, 6] {
        let sockets = Sockets::new();
        let mut client =
            ClientTransport::new(sockets.client, &sockets.server_der, "work", 5, TIMEOUT).unwrap();
        let mut server = ServerTransport::new(
            sockets.server,
            &sockets.client_der,
            "work",
            generation,
            TIMEOUT,
        )
        .unwrap();
        let (_, mut record) = client.binding().unwrap().begin(super::playback()).unwrap();
        if generation == 5 {
            *record.last_mut().unwrap() ^= 1;
        }
        client.send(&record).unwrap();
        if generation == 5 {
            server.receive().unwrap();
            assert_eq!(
                server.respond(|tls, raw, _| {
                    tls.receive("work", generation, raw)?;
                    panic!("unexpected verification")
                }),
                Err::<(), _>(Error::Stale)
            );
        } else {
            assert_eq!(server.receive().err(), Some(Error::Invalid));
        }
        assert!(server.connection_id().upgrade().is_none());
        assert_eq!(client.receive().err(), Some(Error::Unavailable));
    }
}

#[test]
fn failed_socket_write_reaches_the_host_rollback_callback() {
    // Shut down only the server write half after a valid request arrives.
    // The test holds a duplicate solely to make the failure deterministic.
    let sockets = Sockets::new();
    let fault = sockets.server.sock.try_clone().unwrap();
    let mut client =
        ClientTransport::new(sockets.client, &sockets.server_der, "work", 4, TIMEOUT).unwrap();
    let mut server =
        ServerTransport::new(sockets.server, &sockets.client_der, "work", 4, TIMEOUT).unwrap();
    let (_, request) = client.binding().unwrap().begin(super::playback()).unwrap();
    client.send(&request).unwrap();
    server.receive().unwrap();
    fault.shutdown(std::net::Shutdown::Write).unwrap();
    let mut rolled_back = false;
    let result = server.respond(|binding, request, send| {
        let (route, response) = binding.receive("work", 4, request)?.audio([9; 16])?;
        if !send(&response) {
            drop(route);
            rolled_back = true;
            return Err(Error::Unavailable);
        }
        Ok(())
    });
    assert_eq!(result, Err(Error::Unavailable));
    assert!(rolled_back);
    assert!(server.connection_id().upgrade().is_none());
    assert_eq!(client.receive().err(), Some(Error::Unavailable));
    assert!(client.connection_id().upgrade().is_none());
}

#[test]
fn idle_checks_keep_a_quiet_member_and_drain_coalesced_audio() {
    use rubylight_wire::work_audio::{Block, Channel, Direction, Request};
    use std::io::Write;
    let mut sockets = Sockets::new();
    let mut client =
        ClientTransport::new(sockets.client, &sockets.server_der, "work", 7, TIMEOUT).unwrap();
    let id = client.connection_id();
    assert!(client.receive_if_ready().unwrap().is_none());
    let request = Request {
        direction: Direction::Playback,
        challenge: [1; 16],
    };
    let (mut encoder, invite) = Channel::pair(&mut [3; 32], [2; 16], "work", 7, request).unwrap();
    let mut decoder = invite.accept("work", 7, request).unwrap();
    let mut coalesced = Vec::new();
    for sample in [-123, 372] {
        let block = Block::new(Direction::Playback, &[sample; 480]).unwrap();
        let data = encoder.seal(&block).unwrap();
        coalesced.extend_from_slice(&(data.len() as u32).to_le_bytes());
        coalesced.extend_from_slice(&data);
    }
    sockets.server.write_all(&coalesced).unwrap();
    sockets.server.flush().unwrap();
    let first = client.receive().unwrap();
    let second = client.receive_if_ready().unwrap().unwrap();
    assert_eq!(decoder.open(&first).unwrap().samples(), &[-123; 480]);
    assert_eq!(decoder.open(&second).unwrap().samples(), &[372; 480]);
    assert!(client.receive_if_ready().unwrap().is_none());
    assert!(id.strong_count() > 0);
    drop(sockets.server);
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        match client.receive_if_ready() {
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(1))
            }
            Err(Error::Unavailable) => break,
            _ => panic!("missing connection loss"),
        }
    }
    assert!(id.upgrade().is_none());
}

#[test]
fn invalid_stop_never_reaches_a_channel_and_retires_the_connection() {
    use std::io::Write;
    for (peer, reserved, length, error) in [
        (1, 0, 72, Error::Invalid), // reflected host direction
        (2, 1, 72, Error::Invalid),
        (2, 0, 71, Error::Invalid),
        (2, 0, 73, Error::Invalid),
        (2, 0, 72, Error::Stale), // canonical header, missing tag
    ] {
        let mut pair = Sockets::new();
        let mut server =
            ServerTransport::new(pair.server, &pair.client_der, "work", 7, TIMEOUT).unwrap();
        let mut record = vec![0; length];
        record[..8].copy_from_slice(&[b'R', b'W', b'S', b'T', 1, 1, peer, reserved]);
        record[8] = 7;
        record[16] = 1;
        record[24] = 1;
        let id = server.connection_id();
        pair.client
            .write_all(&(length as u32).to_le_bytes())
            .unwrap();
        pair.client.write_all(&record).unwrap();
        pair.client.flush().unwrap();
        assert_eq!(server.delivery(true).err(), Some(error));
        assert!(id.upgrade().is_none());
    }
}

#[test]
fn a_reply_must_authenticate_even_after_local_cancellation() {
    use std::io::Write;
    for status in [1, 2] {
        let mut pair = Sockets::new();
        let mut client =
            ClientTransport::new(pair.client, &pair.server_der, "work", 9, TIMEOUT).unwrap();
        let (pending, request) = client.binding().unwrap().begin(super::playback()).unwrap();
        client.send(&request).unwrap();
        drop(pending);
        let mut reply = [0; rubylight_wire::work_bind::RESPONSE_LEN];
        reply[..64].copy_from_slice(&request[..64]);
        reply[7] = status;
        reply[64] = u8::from(status == 1);
        pair.server
            .write_all(&(reply.len() as u32).to_le_bytes())
            .unwrap();
        pair.server.write_all(&reply).unwrap();
        pair.server.flush().unwrap();
        let id = client.connection_id();
        assert_eq!(client.delivery(true).err(), Some(Error::Stale));
        assert!(id.upgrade().is_none());
    }
}

fn wire_frame(record: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(4 + record.len());
    bytes.extend_from_slice(&(record.len() as u32).to_le_bytes());
    bytes.extend_from_slice(record);
    bytes
}

fn write_tls_record(stream: &mut impl std::io::Write, bytes: &[u8]) {
    stream.write_all(bytes).unwrap();
    stream.flush().unwrap();
}

fn read_wire_frame(stream: &mut impl std::io::Read) -> Vec<u8> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).unwrap();
    let len = u32::from_le_bytes(len) as usize;
    assert!(matches!(len, 536 | 1016)); // 5 ms mono or stereo audio
    let mut record = vec![0u8; len];
    stream.read_exact(&mut record).unwrap();
    record
}

fn send_tls_close_notify<C, S>(stream: &mut rustls::StreamOwned<C, std::net::TcpStream>)
where
    C: std::ops::DerefMut<Target = rustls::ConnectionCommon<S>>,
{
    stream.conn.send_close_notify();
    while stream.conn.wants_write() {
        let written = stream.conn.write_tls(&mut stream.sock).unwrap();
        assert!(written > 0, "close_notify write_tls made no progress");
    }
}

fn poll_ready<B>(transport: &mut Transport<B>) -> Result<Vec<u8>, Error> {
    let deadline = std::time::Instant::now() + TIMEOUT;
    loop {
        match transport.receive_if_ready() {
            Ok(Some(bytes)) => return Ok(bytes),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(None) => panic!("timed out waiting for nonblocking frame completion"),
            Err(error) => return Err(error),
        }
    }
}

fn assert_retired<B>(transport: &mut Transport<B>, id: &std::sync::Weak<()>) {
    assert!(id.upgrade().is_none());
    assert_eq!(transport.receive_if_ready(), Err(Error::Stale));
    assert_eq!(transport.receive(), Err(Error::Stale));
    assert_eq!(transport.send(&[]), Err(Error::Stale));
}

fn audio_channels(
    direction: rubylight_wire::work_audio::Direction,
    generation: u64,
    seed: u8,
) -> (
    rubylight_wire::work_audio::Channel,
    rubylight_wire::work_audio::Channel,
) {
    use rubylight_wire::work_audio::{Channel, Request};
    let request = Request {
        direction,
        challenge: [seed; 16],
    };
    let (host, invite) =
        Channel::pair(&mut [seed; 32], [seed; 16], "work", generation, request).unwrap();
    let client = invite.accept("work", generation, request).unwrap();
    (host, client)
}

fn clipboard_channels(
    generation: u64,
    seed: u8,
) -> (
    rubylight_wire::work_clipboard::Channel,
    rubylight_wire::work_clipboard::Channel,
) {
    use rubylight_wire::work_clipboard::{Access, Channel, Request};
    let access = Access {
        read: true,
        write: true,
        files_read: false,
        files_write: false,
    };
    let (host, invite) = Channel::pair(
        &mut [seed; 32],
        [seed; 16],
        "work",
        generation,
        [seed; 16],
        access,
    )
    .unwrap();
    let client = invite
        .accept(
            "work",
            generation,
            Request {
                challenge: [seed; 16],
                directions: access,
            },
        )
        .unwrap();
    (host, client)
}

fn stage_partial_frame<B>(
    peer: &mut impl std::io::Write,
    transport: &mut Transport<B>,
    primer: &[u8],
    partial_wire: &[u8],
) {
    assert!(!partial_wire.is_empty());
    let mut coalesced = wire_frame(primer);
    coalesced.extend_from_slice(partial_wire);
    write_tls_record(peer, &coalesced);
    assert_eq!(transport.receive().unwrap(), primer);
    assert!(transport.receive_deadline().is_some());
    // Partial bytes were decrypted in the same TLS record as `primer`, so
    // polling now deterministically ingests them into partial state.
    assert_eq!(transport.receive_if_ready(), Ok(None));
    assert_eq!(transport.receive_if_ready(), Ok(None));
    assert!(transport.connection_id().upgrade().is_some());
}

fn send_split_and_verify_once<B>(
    peer: &mut impl std::io::Write,
    transport: &mut Transport<B>,
    record: &[u8],
    cuts: &[usize],
) -> Vec<u8> {
    let wire = wire_frame(record);
    let id = transport.connection_id();
    let mut start = 0usize;
    for &end in cuts {
        assert!(end > start && end < wire.len());
        write_tls_record(peer, &wire[start..end]);
        assert_eq!(transport.receive_if_ready(), Ok(None));
        assert!(id.upgrade().is_some());
        start = end;
    }
    write_tls_record(peer, &wire[start..]);
    let received = poll_ready(transport).unwrap();
    assert_eq!(received, record);
    assert_eq!(transport.receive_if_ready(), Ok(None));
    assert!(id.upgrade().is_some());
    received
}

#[test]
fn coalesced_frames_keep_the_first_local_revision_and_arrival_time() {
    use rubylight_wire::work_clipboard::{Item, Revision};
    let mut peers = Sockets::new();
    let mut client =
        ClientTransport::new(peers.client, &peers.server_der, "work", 10, TIMEOUT).unwrap();
    let (mut host, _) = clipboard_channels(10, 4);
    let mut frames = Vec::new();
    for text in ["one", "two", "three"] {
        frames.extend(wire_frame(&host.seal(&Item::Text(text.into())).unwrap()));
    }
    // All three records are in one TLS plaintext buffer. Merely draining
    // a record later must not make it newer than a local clipboard change.
    write_tls_record(&mut peers.server, &frames);
    let first = client.delivery_at(true, Revision::new(1)).unwrap().unwrap();
    assert_eq!(first.clipboard, Revision::new(1));
    for revision in [2, 1] {
        assert!(client.receive_deadline().is_some());
        let next = client
            .delivery_at(false, Revision::new(revision))
            .unwrap()
            .unwrap();
        assert!(next.clipboard.is_none());
        assert_eq!(first.started, next.started);
    }
    assert!(client.receive_deadline().is_none());
    assert!(client.receive_if_ready().unwrap().is_none());
}

#[test]
fn split_application_frames_stay_nonblocking_and_complete_once_in_both_directions() {
    use rubylight_wire::{
        work_audio::{Block, Direction},
        work_clipboard::Item,
    };

    // Host -> Client: split sealed playback audio and >16 KiB clipboard text across TLS records.
    let mut sockets = Sockets::new();
    let mut client =
        ClientTransport::new(sockets.client, &sockets.server_der, "work", 10, TIMEOUT).unwrap();
    assert_eq!(client.receive_if_ready(), Ok(None));

    let (mut host_play, mut client_play) = audio_channels(Direction::Playback, 10, 1);
    let audio = host_play
        .seal(&Block::new(Direction::Playback, &[-211; 480]).unwrap())
        .unwrap();
    let audio_end = 4 + audio.len() - 1;
    let got_audio = send_split_and_verify_once(
        &mut sockets.server,
        &mut client,
        &audio,
        &[2, 4 + 10, 4 + 16, audio_end],
    );
    assert_eq!(
        client_play.open(&got_audio).unwrap().samples(),
        &[-211; 480]
    );

    let (mut host_cb, mut client_cb) = clipboard_channels(10, 2);
    let host_item = Item::Text("host-to-client-split-".repeat(1000));
    let clipboard = host_cb.seal(&host_item).unwrap();
    let got_clipboard = send_split_and_verify_once(
        &mut sockets.server,
        &mut client,
        &clipboard,
        &[1, 4 + 16, 4 + 32, 4 + 44 + 8192, 4 + 44 + 16384],
    );
    assert_eq!(client_cb.open(&got_clipboard).unwrap(), host_item);
    assert!(client.binding().is_ok());

    // Client -> Host: split sealed microphone audio and >16 KiB clipboard text across TLS records.
    let mut sockets = Sockets::new();
    let mut server =
        ServerTransport::new(sockets.server, &sockets.client_der, "work", 11, TIMEOUT).unwrap();
    assert_eq!(server.receive_if_ready(), Ok(None));

    let (mut host_mic, mut client_mic) = audio_channels(Direction::Microphone, 11, 3);
    let mic = client_mic
        .seal(&Block::new(Direction::Microphone, &[519; 240]).unwrap())
        .unwrap();
    let mic_end = 4 + mic.len() - 1;
    let got_mic = send_split_and_verify_once(
        &mut sockets.client,
        &mut server,
        &mic,
        &[2, 4 + 10, 4 + 16, mic_end],
    );
    assert_eq!(host_mic.open(&got_mic).unwrap().samples(), &[519; 240]);

    let (mut host_cb, mut client_cb) = clipboard_channels(11, 4);
    let client_item = Item::Text("client-to-host-split-".repeat(1000));
    let clipboard = client_cb.seal(&client_item).unwrap();
    let got_clipboard = send_split_and_verify_once(
        &mut sockets.client,
        &mut server,
        &clipboard,
        &[1, 4 + 16, 4 + 32, 4 + 44 + 8192, 4 + 44 + 16384],
    );
    assert_eq!(host_cb.open(&got_clipboard).unwrap(), client_item);
    assert!(server.matches("work", 11));
}

#[test]
fn blocking_receive_resumes_partial_nonblocking_polls_in_both_directions() {
    use rubylight_wire::{
        work_audio::{Block, Direction},
        work_clipboard::Item,
    };

    // Host -> Client across partial length, partial RWCB header, and partial payload.
    let mut sockets = Sockets::new();
    let mut client =
        ClientTransport::new(sockets.client, &sockets.server_der, "work", 12, TIMEOUT).unwrap();
    let id = client.connection_id();
    let (mut host_play, mut client_play) = audio_channels(Direction::Playback, 12, 5);
    let (mut host_cb, mut client_cb) = clipboard_channels(12, 6);

    for (index, cut) in [2usize, 4 + 28, 4 + 44 + 29].into_iter().enumerate() {
        let primer = host_cb
            .seal(&Item::Text(format!("host-primer-{index}")))
            .unwrap();
        let item = Item::Text(format!("host-resumed-{index}-{}", "payload".repeat(16)));
        let target = host_cb.seal(&item).unwrap();
        let wire = wire_frame(&target);
        stage_partial_frame(&mut sockets.server, &mut client, &primer, &wire[..cut]);
        let received = if index == 2 {
            std::thread::scope(|scope| {
                let peer = &mut sockets.server;
                let tail = &wire[cut..];
                let sender = scope.spawn(move || {
                    std::thread::sleep(Duration::from_millis(10));
                    write_tls_record(peer, tail);
                });
                let got = client.receive().unwrap();
                sender.join().unwrap();
                got
            })
        } else {
            write_tls_record(&mut sockets.server, &wire[cut..]);
            client.receive().unwrap()
        };
        assert_eq!(
            client_cb.open(&primer).unwrap(),
            Item::Text(format!("host-primer-{index}"))
        );
        assert_eq!(client_cb.open(&received).unwrap(), item);
        assert_eq!(client.receive_if_ready(), Ok(None));
        assert!(id.upgrade().is_some());
    }
    let follow_up = host_play
        .seal(&Block::new(Direction::Playback, &[77; 480]).unwrap())
        .unwrap();
    write_tls_record(&mut sockets.server, &wire_frame(&follow_up));
    assert_eq!(
        client_play
            .open(&poll_ready(&mut client).unwrap())
            .unwrap()
            .samples(),
        &[77; 480]
    );
    assert_eq!(client.receive_if_ready(), Ok(None));

    // Client -> Host across partial length, partial RWCB header, and partial payload.
    let mut sockets = Sockets::new();
    let mut server =
        ServerTransport::new(sockets.server, &sockets.client_der, "work", 13, TIMEOUT).unwrap();
    let id = server.connection_id();
    let (mut host_mic, mut client_mic) = audio_channels(Direction::Microphone, 13, 7);
    let (mut host_cb, mut client_cb) = clipboard_channels(13, 8);

    for (index, cut) in [2usize, 4 + 28, 4 + 44 + 29].into_iter().enumerate() {
        let primer = client_cb
            .seal(&Item::Text(format!("client-primer-{index}")))
            .unwrap();
        let item = Item::Text(format!("client-resumed-{index}-{}", "payload".repeat(16)));
        let target = client_cb.seal(&item).unwrap();
        let wire = wire_frame(&target);
        stage_partial_frame(&mut sockets.client, &mut server, &primer, &wire[..cut]);
        let received = if index == 2 {
            std::thread::scope(|scope| {
                let peer = &mut sockets.client;
                let tail = &wire[cut..];
                let sender = scope.spawn(move || {
                    std::thread::sleep(Duration::from_millis(10));
                    write_tls_record(peer, tail);
                });
                let got = server.receive().unwrap();
                sender.join().unwrap();
                got
            })
        } else {
            write_tls_record(&mut sockets.client, &wire[cut..]);
            server.receive().unwrap()
        };
        assert_eq!(
            host_cb.open(&primer).unwrap(),
            Item::Text(format!("client-primer-{index}"))
        );
        assert_eq!(host_cb.open(&received).unwrap(), item);
        assert_eq!(server.receive_if_ready(), Ok(None));
        assert!(id.upgrade().is_some());
    }
    let follow_up = client_mic
        .seal(&Block::new(Direction::Microphone, &[-88; 240]).unwrap())
        .unwrap();
    write_tls_record(&mut sockets.client, &wire_frame(&follow_up));
    assert_eq!(
        host_mic
            .open(&poll_ready(&mut server).unwrap())
            .unwrap()
            .samples(),
        &[-88; 240]
    );
    assert_eq!(server.receive_if_ready(), Ok(None));
}

#[test]
fn nonblocking_eof_during_partial_or_idle_frame_retires_connection_in_both_directions() {
    use rubylight_wire::work_clipboard::Item;

    // Idle EOF on ServerTransport via both TLS close_notify and abrupt TCP drop.
    for graceful in [true, false] {
        let mut sockets = Sockets::new();
        let mut server =
            ServerTransport::new(sockets.server, &sockets.client_der, "work", 14, TIMEOUT).unwrap();
        let id = server.connection_id();
        assert_eq!(server.receive_if_ready(), Ok(None));
        if graceful {
            send_tls_close_notify(&mut sockets.client);
            assert_eq!(poll_ready(&mut server), Err(Error::Unavailable));
            drop(sockets.client);
        } else {
            drop(sockets.client);
            assert_eq!(poll_ready(&mut server), Err(Error::Unavailable));
        }
        assert_retired(&mut server, &id);
    }

    // Mid-frame EOF in both directions across length, prefix, and payload cuts.
    for (cut, graceful, resume_blocking) in [
        (2usize, true, false),
        (4 + 10, false, false),
        (4 + 44 + 16, true, false),
        (4 + 44 + 16, false, true),
    ] {
        // Host -> Client
        let mut sockets = Sockets::new();
        let mut client =
            ClientTransport::new(sockets.client, &sockets.server_der, "work", 15, TIMEOUT).unwrap();
        let id = client.connection_id();
        let (mut host_cb, _) = clipboard_channels(15, 9);
        let primer = host_cb.seal(&Item::Text("eof-primer".into())).unwrap();
        let partial = host_cb
            .seal(&Item::Text("eof-partial-payload-body".into()))
            .unwrap();
        let wire = wire_frame(&partial);
        stage_partial_frame(&mut sockets.server, &mut client, &primer, &wire[..cut]);
        if graceful {
            send_tls_close_notify(&mut sockets.server);
            let res = if resume_blocking {
                client.receive()
            } else {
                poll_ready(&mut client)
            };
            assert_eq!(res, Err(Error::Unavailable));
            drop(sockets.server);
        } else {
            drop(sockets.server);
            let res = if resume_blocking {
                client.receive()
            } else {
                poll_ready(&mut client)
            };
            assert_eq!(res, Err(Error::Unavailable));
        }
        assert_retired(&mut client, &id);

        // Client -> Host
        let mut sockets = Sockets::new();
        let mut server =
            ServerTransport::new(sockets.server, &sockets.client_der, "work", 16, TIMEOUT).unwrap();
        let id = server.connection_id();
        let (_, mut client_cb) = clipboard_channels(16, 10);
        let primer = client_cb.seal(&Item::Text("eof-primer".into())).unwrap();
        let partial = client_cb
            .seal(&Item::Text("eof-partial-payload-body".into()))
            .unwrap();
        let wire = wire_frame(&partial);
        stage_partial_frame(&mut sockets.client, &mut server, &primer, &wire[..cut]);
        if graceful {
            send_tls_close_notify(&mut sockets.client);
            let res = if resume_blocking {
                server.receive()
            } else {
                poll_ready(&mut server)
            };
            assert_eq!(res, Err(Error::Unavailable));
            drop(sockets.client);
        } else {
            drop(sockets.client);
            let res = if resume_blocking {
                server.receive()
            } else {
                poll_ready(&mut server)
            };
            assert_eq!(res, Err(Error::Unavailable));
        }
        assert_retired(&mut server, &id);
    }
}

#[test]
fn nonblocking_invalid_prefix_and_header_retire_connection_in_both_directions() {
    use rubylight_wire::{
        work_audio::{Block, Direction},
        work_clipboard::Item,
    };

    fn invalid_cases(generation: u64, host_to_client: bool) -> Vec<(Vec<u8>, usize)> {
        let (mut host_cb, mut client_cb) = clipboard_channels(generation, 11);
        let valid_cb = if host_to_client {
            host_cb
                .seal(&Item::Text("valid-clipboard-body".into()))
                .unwrap()
        } else {
            client_cb
                .seal(&Item::Text("valid-clipboard-body".into()))
                .unwrap()
        };

        // Reflected audio prefix (wrong sender direction for the receiving endpoint).
        let wrong_dir = if host_to_client {
            Direction::Microphone
        } else {
            Direction::Playback
        };
        let (mut wrong_host, mut wrong_client) = audio_channels(wrong_dir, generation, 12);
        let wrong_audio = if host_to_client {
            wrong_client
                .seal(&Block::new(Direction::Microphone, &[1; 240]).unwrap())
                .unwrap()
        } else {
            wrong_host
                .seal(&Block::new(Direction::Playback, &[1; 480]).unwrap())
                .unwrap()
        };
        let reflected_prefix = wire_frame(&wrong_audio)[..4 + 16].to_vec();

        // Wrong magic in the 16-byte fixed prefix (no payload bytes follow).
        let mut bad_magic = wire_frame(&valid_cb)[..4 + 16].to_vec();
        bad_magic[4..8].copy_from_slice(b"NOPE");

        // Valid 16-byte RWCB prefix, but mismatched body length in extended header bytes 40..44.
        let mut bad_rwcb_header = wire_frame(&valid_cb)[..4 + 44].to_vec();
        bad_rwcb_header[4 + 40] ^= 1;

        vec![
            (0u32.to_le_bytes().to_vec(), 2),
            (15u32.to_le_bytes().to_vec(), 2),
            (u32::MAX.to_le_bytes().to_vec(), 2),
            (reflected_prefix, 4 + 8),
            (bad_magic, 4 + 8),
            (bad_rwcb_header, 4 + 28),
        ]
    }

    // Host -> Client
    for (bad, cut) in invalid_cases(17, true) {
        let mut sockets = Sockets::new();
        let mut client =
            ClientTransport::new(sockets.client, &sockets.server_der, "work", 17, TIMEOUT).unwrap();
        let id = client.connection_id();
        let (mut host_cb, _) = clipboard_channels(17, 13);
        let primer = host_cb.seal(&Item::Text("valid-primer".into())).unwrap();
        stage_partial_frame(&mut sockets.server, &mut client, &primer, &bad[..cut]);
        write_tls_record(&mut sockets.server, &bad[cut..]);
        assert_eq!(poll_ready(&mut client), Err(Error::Invalid));
        assert_retired(&mut client, &id);
    }

    // Client -> Host
    for (bad, cut) in invalid_cases(18, false) {
        let mut sockets = Sockets::new();
        let mut server =
            ServerTransport::new(sockets.server, &sockets.client_der, "work", 18, TIMEOUT).unwrap();
        let id = server.connection_id();
        let (_, mut client_cb) = clipboard_channels(18, 14);
        let primer = client_cb.seal(&Item::Text("valid-primer".into())).unwrap();
        stage_partial_frame(&mut sockets.client, &mut server, &primer, &bad[..cut]);
        write_tls_record(&mut sockets.client, &bad[cut..]);
        assert_eq!(poll_ready(&mut server), Err(Error::Invalid));
        assert_retired(&mut server, &id);
    }
}

const RECORD_TIMEOUT: Duration = Duration::from_millis(250);

fn deadline_case<B>(
    mut transport: Transport<B>,
    mut peer: impl std::io::Read + std::io::Write,
    incoming: rubylight_wire::work_audio::Direction,
    blocking: bool,
) {
    use rubylight_wire::work_audio::{
        Block,
        Direction::{Microphone, Playback},
    };
    use std::time::Instant;

    let id = transport.connection_id();
    let (mut host_play, client_play) = audio_channels(Playback, 19, 15);
    let (host_mic, mut client_mic) = audio_channels(Microphone, 19, 16);
    let (sender, outgoing, mut reverse, mut receiver) = match incoming {
        Playback => (&mut host_play, Microphone, client_mic, host_mic),
        Microphone => (&mut client_mic, Playback, host_play, client_play),
    };
    let block = Block::new(incoming, &vec![22; incoming.samples()]).unwrap();
    let primer = sender.seal(&block).unwrap();
    let wire = wire_frame(&sender.seal(&block).unwrap());
    assert_eq!(transport.receive_if_ready(), Ok(None));
    assert!(transport.receive_deadline().is_none());
    let start = Instant::now();
    if incoming == Playback || blocking {
        stage_partial_frame(&mut peer, &mut transport, &primer, &wire[..2]);
    } else {
        write_tls_record(&mut peer, &wire[..2]);
        while transport.receive_deadline().is_none() {
            assert!(start.elapsed() < TIMEOUT);
            assert_eq!(transport.receive_if_ready(), Ok(None));
            std::thread::yield_now();
        }
    }
    let deadline = transport.receive_deadline().unwrap();
    assert!(deadline >= start + RECORD_TIMEOUT);
    assert!(deadline <= Instant::now() + RECORD_TIMEOUT);
    // Opposite-direction traffic and continued partial reads must preserve
    // the exact deadline. No write has to race the timeout to prove this.
    for (i, chunk) in wire[2..36].chunks(12).enumerate() {
        let samples = vec![i as i16; outgoing.samples()];
        let sealed = reverse
            .seal(&Block::new(outgoing, &samples).unwrap())
            .unwrap();
        transport.send(&sealed).unwrap();
        let reply = read_wire_frame(&mut peer);
        assert_eq!(receiver.open(&reply).unwrap().samples(), samples);
        write_tls_record(&mut peer, chunk);
        assert_eq!(transport.receive_if_ready(), Ok(None));
        assert_eq!(transport.receive_deadline(), Some(deadline));
    }
    std::thread::sleep(
        deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(10),
    );
    if blocking {
        write_tls_record(&mut peer, &wire[36..]);
        assert_eq!(transport.receive(), Err(Error::Unavailable));
    } else {
        assert_eq!(transport.receive_if_ready(), Err(Error::Unavailable));
    }
    assert_retired(&mut transport, &id);
}

fn deadline_both_ways(blocking: bool) {
    use rubylight_wire::work_audio::Direction::{Microphone, Playback};
    let sockets = Sockets::new();
    let client = ClientTransport::new(
        sockets.client,
        &sockets.server_der,
        "work",
        19,
        RECORD_TIMEOUT,
    )
    .unwrap();
    deadline_case(client, sockets.server, Playback, blocking);

    let sockets = Sockets::new();
    let server = ServerTransport::new(
        sockets.server,
        &sockets.client_der,
        "work",
        19,
        RECORD_TIMEOUT,
    )
    .unwrap();
    deadline_case(server, sockets.client, Microphone, blocking);
}

#[test]
fn partial_record_enforces_bounded_absolute_timeout_while_opposite_writes_continue() {
    deadline_both_ways(false);
}

#[test]
fn blocking_receive_honors_expired_partial_deadline_from_nonblocking_poll() {
    deadline_both_ways(true);
}

#[test]
fn microphone_waiting_in_the_tls_buffer_expires_before_worker_delivery() {
    use super::super::{ProviderError, connected, host};
    use host::{
        connection::Event,
        presentation::{
            bridge::AccessUnit,
            feed::{Output, WindowSource},
        },
    };
    // serve_channels can accept a focused input target. This audio-only
    // test cannot construct one and exercises no OS or media worker.
    enum NoVideo {}
    impl WindowSource for NoVideo {
        type Image = ();
        type Encoded = AccessUnit;

        fn recheck(&mut self) -> Result<(), ProviderError> {
            match *self {}
        }
        fn acquire(&mut self) -> Result<Option<(std::time::Instant, ())>, ProviderError> {
            match *self {}
        }
        fn encode(&mut self, _: (), _: bool, _: u32) -> Result<Output<AccessUnit>, ProviderError> {
            match *self {}
        }
        fn poll(&mut self) -> Result<Output<AccessUnit>, ProviderError> {
            match *self {}
        }
    }
    use rubylight_wire::{
        work_audio::{Block, Direction::Microphone, Request},
        work_bind::{Invitation, RESPONSE_LEN, Request as Binding},
    };
    use std::{io::Read, sync::atomic::Ordering::SeqCst};

    let (calls, mut coordinator, _, live) = connected();
    let owner = live.attachment;
    let token = owner.workspace_token();
    let mut grants = coordinator
        .workstation()
        .unwrap()
        .permissions("device")
        .unwrap()
        .clone();
    grants.peripherals.insert(host::PeripheralClass::Microphone);
    coordinator.grant("device", grants).unwrap();
    let mut peers = Sockets::new();
    let mut client = Client::from_tls(
        &peers.client.conn,
        &peers.server_der,
        &token,
        owner.generation,
    )
    .unwrap();
    let server = ServerTransport::new(
        peers.server,
        &peers.client_der,
        &token,
        owner.generation,
        TIMEOUT,
    )
    .unwrap();
    let mut member = coordinator.open_channels(&owner, server).unwrap();
    let request = Request {
        challenge: [7; 16],
        direction: Microphone,
    };
    let (pending, binding) = client.begin(Binding::Audio(request)).unwrap();
    write_tls_record(&mut peers.client, &wire_frame(&binding));
    let Some(Event::Bound(route)) = coordinator
        .serve_channels::<NoVideo>(&mut member, None, None, true)
        .unwrap()
    else {
        panic!()
    };
    let mut answer = [0; 4 + RESPONSE_LEN];
    peers.client.read_exact(&mut answer).unwrap();
    assert_eq!(answer[..4], (RESPONSE_LEN as u32).to_le_bytes());
    let Invitation::Audio(invite) = client.finish(pending, &answer[4..]).unwrap() else {
        panic!()
    };
    let mut channel = invite.accept(&token, owner.generation, request).unwrap();
    let mut next = || {
        wire_frame(
            &channel
                .seal(&Block::new(Microphone, &[-312; 240]).unwrap())
                .unwrap(),
        )
    };
    // A single TLS record delivers both blocks into the host's read buffer.
    // The second block must retain that timestamp through a local pause.
    write_tls_record(&mut peers.client, &[next(), next()].concat());
    let mut receive = |member: &mut host::connection::Member| {
        assert!(
            matches!(coordinator.serve_channels::<NoVideo>(member, None, None, true).unwrap(), Some(Event::Received(r)) if r == route)
        );
    };
    receive(&mut member);
    assert!(member.transport().receive_deadline().is_some());
    assert_eq!(calls.audio.writes.load(SeqCst), 1);
    std::thread::sleep(nightjar_core::work_audio::PLAYBACK_EXPIRY + Duration::from_millis(10));
    receive(&mut member);
    assert_eq!(calls.audio.writes.load(SeqCst), 1);
    write_tls_record(&mut peers.client, &next());
    receive(&mut member);
    assert_eq!(calls.audio.writes.load(SeqCst), 2);
}
