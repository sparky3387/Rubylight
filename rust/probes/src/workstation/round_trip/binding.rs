//! Test the dedicated, paired Work connection in memory and over loopback TCP. Only TLS records
//! cross between the two peers. Session policy and grants stay on the host.

#[path = "binding/duplex.rs"]
mod duplex;
#[path = "binding/socket.rs"]
mod socket;
pub(super) use socket::TcpPair;

#[path = "binding/tls.rs"]
mod tls;

use super::host::Attachment;
use rubylight_wire::{
    work_audio::{self, Direction},
    work_bind::{Client, Error, Request, Response, Server},
};

pub(super) struct Connection {
    wire: tls::Pair,
    pub(super) client: Client,
    pub(super) server: Server,
}

impl Connection {
    pub(super) fn new(owner: &Attachment) -> Self {
        Self::bind(tls::Pair::new(), &owner.workspace_token(), owner.generation)
    }

    fn bind(wire: tls::Pair, token: &str, generation: u64) -> Self {
        let client = Client::from_tls(&wire.client, &wire.server_der, token, generation).unwrap();
        let server = Server::from_tls(&wire.server, &wire.client_der, token, generation).unwrap();
        Self {
            wire,
            client,
            server,
        }
    }
}

/// Run the same channel adapters against a deterministic TLS stream or
/// kernel sockets. In-memory tests can also inject failed sends and replays.
pub(super) trait Paired {
    fn client(&mut self) -> &mut Client;
    fn send_to_server(&mut self, data: &[u8]) -> Vec<u8>;
    fn send_to_client(&mut self, data: &[u8]) -> Vec<u8>;

    fn exchange<T, E: From<Error>>(
        &mut self,
        request: &[u8],
        bind: impl FnOnce(&mut Server, &[u8], &mut dyn FnMut(&[u8]) -> bool) -> Result<T, E>,
    ) -> Result<(T, Vec<u8>), E>
    where
        Self: Sized;

    fn request<T, E: From<Error>>(
        &mut self,
        request: &[u8],
        bind: impl FnOnce(&mut Server, &[u8], &mut dyn FnMut(&Response) -> bool) -> Result<T, E>,
    ) -> Result<(T, Vec<u8>), E>
    where
        Self: Sized,
    {
        self.exchange(request, |s, r, send| bind(s, r, &mut |reply| send(reply)))
    }
}

impl Paired for Connection {
    fn client(&mut self) -> &mut Client {
        &mut self.client
    }

    fn send_to_server(&mut self, data: &[u8]) -> Vec<u8> {
        self.wire.send_to_server(data)
    }

    fn send_to_client(&mut self, data: &[u8]) -> Vec<u8> {
        self.wire.send_to_client(data)
    }

    fn exchange<T, E: From<Error>>(
        &mut self,
        request: &[u8],
        bind: impl FnOnce(&mut Server, &[u8], &mut dyn FnMut(&[u8]) -> bool) -> Result<T, E>,
    ) -> Result<(T, Vec<u8>), E> {
        let record = self.send_to_server(request);
        let mut reply = None;
        let result = bind(&mut self.server, &record, &mut |response| {
            assert!(reply.is_none());
            reply = Some(self.wire.send_to_client(response));
            true
        });
        assert_eq!(reply.is_some(), result.is_ok());
        result.map(|link| (link, reply.unwrap()))
    }
}

fn playback() -> Request {
    Request::Audio(work_audio::Request {
        challenge: [7; 16],
        direction: Direction::Playback,
    })
}

#[test]
fn tls_binding_requires_the_live_pairing_and_exact_attachment_on_both_sides() {
    let wire = tls::Pair::new();
    assert_eq!(
        Client::from_tls(&wire.client, &wire.client_der, "device", 1).err(),
        Some(Error::Denied)
    );
    assert_eq!(
        Server::from_tls(&wire.server, &wire.server_der, "device", 1).err(),
        Some(Error::Denied)
    );
    for (token, generation) in [("", 1), ("bad!", 1), ("device", 0)] {
        assert_eq!(
            Client::from_tls(&wire.client, &wire.server_der, token, generation).err(),
            Some(Error::Invalid)
        );
    }
    for (token, generation) in [("other", 1), ("device", 2)] {
        let mut pair = Connection::bind(wire.reconnect(), "device", 1);
        let mut wrong =
            Server::from_tls(&pair.wire.server, &pair.wire.client_der, token, generation).unwrap();
        let (_, request) = pair.client.begin(playback()).unwrap();
        let record = pair.send_to_server(&request);
        assert!(matches!(
            wrong.receive(token, generation, &record),
            Err(Error::Stale)
        ));
        assert!(matches!(
            pair.server.receive(token, generation, &record),
            Err(Error::Denied)
        ));
        assert!(pair.server.receive("device", 1, &record).is_ok());
    }
}

#[test]
fn tls_reconnect_with_identical_certificates_cannot_reuse_a_request_or_reply() {
    let mut first = Connection::bind(tls::Pair::new(), "token", 9);
    let mut second = Connection::bind(first.wire.reconnect(), "token", 9);
    assert_eq!(first.wire.server_der, second.wire.server_der);
    assert_eq!(first.wire.client_der, second.wire.client_der);
    let (a, raw) = first.client.begin(playback()).unwrap();
    let (b, newer) = second.client.begin(playback()).unwrap();
    assert_ne!(raw, newer);
    let replay = second.send_to_server(&raw);
    assert!(matches!(
        second.server.receive("token", 9, &replay),
        Err(Error::Stale)
    ));
    let (_, reply) = first
        .request(&raw, |server, request, send| {
            let (_, response) = server.receive("token", 9, request)?.audio([3; 16])?;
            assert!(send(&response));
            Ok::<_, Error>(())
        })
        .unwrap();
    assert_eq!(second.client.finish(a, &reply).err(), Some(Error::Stale));
    assert_eq!(second.client.finish(b, &reply).err(), Some(Error::Stale));
    assert!(second.server.receive("token", 9, &newer).is_ok());
}
