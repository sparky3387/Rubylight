//! Portable mutual TLS 1.3 test fixtures for Work binding round-trip tests.
//!
//! Generates fresh ephemeral test-only CA and leaf identities in process with explicit,
//! independent trust stores on each side, required verified client authentication, and an
//! explicit `ring` crypto provider (no global rustls install) with no files, secrets logging,
//! or plaintext fallback. Provides both an arbitrarily fragmented in-memory transport (`Pair`)
//! and a real `127.0.0.1:0` loopback TCP socket pair (`Sockets`).

use std::io::{self, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, date_time_ymd,
};
use rustls::client::{ClientConnectionData, Resumption};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::server::{NoServerSessionStorage, ServerConnectionData, WebPkiClientVerifier};
use rustls::{
    ClientConfig, ClientConnection, ConnectionCommon, RootCertStore, ServerConfig,
    ServerConnection, StreamOwned,
};

const ALPN: &[u8] = b"rubylight-work/1";
const SERVER_NAME: &str = "workstation.rubylight.test";
const CLIENT_NAME: &str = "client.rubylight.test";

/// Non-aligned chunk sizes so TLS record headers and ciphertexts split across `read_tls` calls.
const FRAGMENT_SIZES: &[usize] = &[1, 7, 31, 127, 509, 2039];
/// Keep each plaintext write at or below one TLS 1.3 record so rustls's 64 KiB buffers never stall.
const MAX_PLAINTEXT_CHUNK: usize = 16 * 1024;
const MAX_HANDSHAKE_ROUNDS: usize = 32;
const MAX_WIRE_STEPS: usize = 1024;
const MAX_DRAIN_STEPS: usize = 4096;
const LOOPBACK_BIND_ADDR: &str = "127.0.0.1:0";
const SOCKET_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(1);

/// Connected in-memory mutual TLS 1.3 client/server fixture with test-only ephemeral certificates.
pub(super) struct Pair {
    pub client: ClientConnection,
    pub server: ServerConnection,
    pub client_der: Vec<u8>,
    pub server_der: Vec<u8>,
    client_config: Arc<ClientConfig>,
    server_config: Arc<ServerConfig>,
}

/// Connected real TCP loopback mutual TLS 1.3 client/server fixture with test-only ephemeral
/// certificates.
pub(super) struct Sockets {
    pub client: StreamOwned<ClientConnection, TcpStream>,
    pub server: StreamOwned<ServerConnection, TcpStream>,
    pub client_der: Vec<u8>,
    pub server_der: Vec<u8>,
}

struct TestConfigs {
    client_config: Arc<ClientConfig>,
    server_config: Arc<ServerConfig>,
    client_der: Vec<u8>,
    server_der: Vec<u8>,
}

struct TestIdentity {
    ca_der: CertificateDer<'static>,
    leaf_der: CertificateDer<'static>,
    leaf_key: PrivateKeyDer<'static>,
}

impl Pair {
    /// Generate fresh ephemeral test-only identities and complete an in-memory mTLS 1.3 handshake.
    pub(super) fn new() -> Self {
        let configs = build_test_configs();
        Self::handshake(
            configs.client_config,
            configs.server_config,
            configs.client_der,
            configs.server_der,
        )
    }

    /// Encrypt `data` from client to server over fragmented TLS records and return exact plaintext.
    pub(super) fn send_to_server(&mut self, data: &[u8]) -> Vec<u8> {
        let client: &mut ConnectionCommon<ClientConnectionData> = &mut self.client;
        let server: &mut ConnectionCommon<ServerConnectionData> = &mut self.server;
        transfer(client, server, data)
    }

    /// Encrypt `data` from server to client over fragmented TLS records and return exact plaintext.
    pub(super) fn send_to_client(&mut self, data: &[u8]) -> Vec<u8> {
        let server: &mut ConnectionCommon<ServerConnectionData> = &mut self.server;
        let client: &mut ConnectionCommon<ClientConnectionData> = &mut self.client;
        transfer(server, client, data)
    }

    /// Run a fresh, non-resumed mTLS 1.3 handshake reusing the same ephemeral certificates.
    pub(super) fn reconnect(&self) -> Self {
        Self::handshake(
            Arc::clone(&self.client_config),
            Arc::clone(&self.server_config),
            self.client_der.clone(),
            self.server_der.clone(),
        )
    }

    fn handshake(
        client_config: Arc<ClientConfig>,
        server_config: Arc<ServerConfig>,
        client_der: Vec<u8>,
        server_der: Vec<u8>,
    ) -> Self {
        let server_name = ServerName::try_from(SERVER_NAME).expect("valid test server DNS name");
        let mut client =
            ClientConnection::new(Arc::clone(&client_config), server_name).expect("TLS client");
        let mut server = ServerConnection::new(Arc::clone(&server_config)).expect("TLS server");

        let mut frag_idx = 0usize;
        for _ in 0..MAX_HANDSHAKE_ROUNDS {
            let mut progressed = false;
            {
                let client_conn: &mut ConnectionCommon<ClientConnectionData> = &mut client;
                let server_conn: &mut ConnectionCommon<ServerConnectionData> = &mut server;
                if client_conn.wants_write() {
                    pump_one_way(client_conn, server_conn, None, &mut frag_idx);
                    progressed = true;
                }
                if server_conn.wants_write() {
                    pump_one_way(server_conn, client_conn, None, &mut frag_idx);
                    progressed = true;
                }
            }
            if !client.is_handshaking()
                && !server.is_handshaking()
                && !client.wants_write()
                && !server.wants_write()
            {
                return Self {
                    client,
                    server,
                    client_der,
                    server_der,
                    client_config,
                    server_config,
                };
            }
            assert!(progressed, "TLS 1.3 mTLS handshake stalled");
        }

        panic!("TLS 1.3 mTLS handshake exceeded step bound");
    }
}

impl Sockets {
    /// Make backpressure observable without relying on platform defaults.
    pub(super) fn constrained() -> Self {
        let sockets = Self::new();
        for tcp in [&sockets.client.sock, &sockets.server.sock] {
            let socket = socket2::SockRef::from(tcp);
            socket.set_send_buffer_size(32 * 1024).unwrap();
            socket.set_recv_buffer_size(64 * 1024).unwrap();
        }
        sockets
    }

    /// Generate fresh ephemeral test-only identities and complete a real `127.0.0.1:0` loopback
    /// mTLS 1.3 handshake across both sockets.
    pub(super) fn new() -> Self {
        let configs = build_test_configs();
        let (mut client_tcp, mut server_tcp) = loopback_tcp_pair();

        let server_name = ServerName::try_from(SERVER_NAME).expect("valid test server DNS name");
        let mut client =
            ClientConnection::new(configs.client_config, server_name).expect("TLS client");
        let mut server = ServerConnection::new(configs.server_config).expect("TLS server");

        let (client, server) = thread::scope(|scope| {
            let peer = scope.spawn(move || {
                complete_socket_handshake(&mut server, &mut server_tcp);
                StreamOwned::new(server, server_tcp)
            });
            complete_socket_handshake(&mut client, &mut client_tcp);
            (StreamOwned::new(client, client_tcp), peer.join().unwrap())
        });

        Self {
            client,
            server,
            client_der: configs.client_der,
            server_der: configs.server_der,
        }
    }
}

fn build_test_configs() -> TestConfigs {
    let provider = Arc::new(rustls::crypto::ring::default_provider());

    let server_id = issue_test_identity(
        "rubylight-work-test-server-ca",
        SERVER_NAME,
        ExtendedKeyUsagePurpose::ServerAuth,
    );
    let client_id = issue_test_identity(
        "rubylight-work-test-client-ca",
        CLIENT_NAME,
        ExtendedKeyUsagePurpose::ClientAuth,
    );

    let mut server_roots = RootCertStore::empty();
    server_roots
        .add(server_id.ca_der)
        .expect("add ephemeral test server CA");

    let mut client_roots = RootCertStore::empty();
    client_roots
        .add(client_id.ca_der)
        .expect("add ephemeral test client CA");

    let client_verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(client_roots), Arc::clone(&provider))
            .build()
            .expect("build required mTLS client verifier");

    let client_der = client_id.leaf_der.as_ref().to_vec();
    let server_der = server_id.leaf_der.as_ref().to_vec();

    let mut client_config = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("configure TLS 1.3 client")
        .with_root_certificates(server_roots)
        .with_client_auth_cert(vec![client_id.leaf_der], client_id.leaf_key)
        .expect("configure ephemeral test client cert");
    client_config.alpn_protocols = vec![ALPN.to_vec()];
    client_config.resumption = Resumption::disabled();

    let mut server_config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("configure TLS 1.3 server")
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(vec![server_id.leaf_der], server_id.leaf_key)
        .expect("configure ephemeral test server cert");
    server_config.alpn_protocols = vec![ALPN.to_vec()];
    server_config.session_storage = Arc::new(NoServerSessionStorage {});
    server_config.send_tls13_tickets = 0;

    TestConfigs {
        client_config: Arc::new(client_config),
        server_config: Arc::new(server_config),
        client_der,
        server_der,
    }
}

fn loopback_tcp_pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind(LOOPBACK_BIND_ADDR).unwrap();
    let address = listener.local_addr().unwrap();
    assert_eq!(address.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    listener.set_nonblocking(true).unwrap();
    let client = TcpStream::connect_timeout(&address, SOCKET_TIMEOUT).unwrap();
    let local = client.local_addr().unwrap();
    let deadline = Instant::now() + SOCKET_TIMEOUT;
    let server = loop {
        assert!(Instant::now() < deadline, "loopback accept timed out");
        match listener.accept() {
            Ok((socket, peer)) if peer == local => break socket,
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(ACCEPT_POLL_INTERVAL),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => panic!("loopback accept failed"),
        }
    };
    drop(listener);
    assert_eq!(server.peer_addr().unwrap(), local);
    assert_eq!(client.peer_addr().unwrap(), server.local_addr().unwrap());
    for tcp in [&client, &server] {
        tcp.set_nonblocking(false).unwrap();
        tcp.set_read_timeout(Some(SOCKET_TIMEOUT)).unwrap();
        tcp.set_write_timeout(Some(SOCKET_TIMEOUT)).unwrap();
        tcp.set_nodelay(true).unwrap();
    }
    (client, server)
}

fn complete_socket_handshake<S>(conn: &mut ConnectionCommon<S>, sock: &mut TcpStream) {
    for _ in 0..MAX_HANDSHAKE_ROUNDS {
        if !conn.is_handshaking() && !conn.wants_write() {
            return;
        }
        assert_ne!(conn.complete_io(sock).unwrap(), (0, 0));
    }
    panic!("loopback TLS handshake exceeded step bound");
}

fn issue_test_identity(ca_cn: &str, leaf_dns: &str, eku: ExtendedKeyUsagePurpose) -> TestIdentity {
    let not_before = date_time_ymd(2020, 1, 1);
    let not_after = date_time_ymd(2049, 12, 31);

    let mut ca_params = CertificateParams::default();
    ca_params.not_before = not_before;
    ca_params.not_after = not_after;
    ca_params.distinguished_name = DistinguishedName::new();
    ca_params.distinguished_name.push(DnType::CommonName, ca_cn);
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca_key = KeyPair::generate().expect("generate ephemeral test CA key");
    let ca_cert = ca_params
        .self_signed(&ca_key)
        .expect("self-sign ephemeral test CA");
    let ca_der = ca_cert.der().clone();
    let issuer = Issuer::new(ca_params, ca_key);

    let mut leaf_params =
        CertificateParams::new(vec![leaf_dns.to_owned()]).expect("build ephemeral test SAN params");
    leaf_params.not_before = not_before;
    leaf_params.not_after = not_after;
    leaf_params.distinguished_name = DistinguishedName::new();
    leaf_params
        .distinguished_name
        .push(DnType::CommonName, leaf_dns);
    leaf_params.is_ca = IsCa::ExplicitNoCa;
    leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    leaf_params.extended_key_usages = vec![eku];
    leaf_params.use_authority_key_identifier_extension = true;
    let leaf_key = KeyPair::generate().expect("generate ephemeral test leaf key");
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &issuer)
        .expect("sign ephemeral test leaf");

    TestIdentity {
        ca_der,
        leaf_der: leaf_cert.der().clone(),
        leaf_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
    }
}

fn transfer<S, R>(
    sender: &mut ConnectionCommon<S>,
    receiver: &mut ConnectionCommon<R>,
    data: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut sent = 0usize;
    let mut frag_idx = 0usize;
    let max_rounds = (data.len() / 1024).saturating_add(64) * 4;

    for _ in 0..max_rounds {
        let mut progressed = false;

        if sent < data.len() {
            let chunk_end = (sent + MAX_PLAINTEXT_CHUNK).min(data.len());
            let written = sender
                .writer()
                .write(&data[sent..chunk_end])
                .expect("write TLS plaintext");
            if written > 0 {
                sent += written;
                progressed = true;
            }
        }

        if sender.wants_write() {
            pump_one_way(sender, receiver, Some(&mut out), &mut frag_idx);
            progressed = true;
        }

        // Drain any post-handshake TLS control records (such as tickets or key updates).
        if receiver.wants_write() {
            pump_one_way(receiver, sender, None, &mut frag_idx);
            progressed = true;
        }

        if drain_plaintext(receiver, &mut out) > 0 {
            progressed = true;
        }

        if sent == data.len()
            && out.len() >= data.len()
            && !sender.wants_write()
            && !receiver.wants_write()
        {
            assert_eq!(
                out.len(),
                data.len(),
                "unexpected extra TLS plaintext bytes"
            );
            return out;
        }

        assert!(progressed, "TLS transfer stalled before completing");
    }

    panic!(
        "TLS transfer exceeded step bound (sent {}/{}, received {})",
        sent,
        data.len(),
        out.len()
    );
}

fn pump_one_way<S, R>(
    sender: &mut ConnectionCommon<S>,
    receiver: &mut ConnectionCommon<R>,
    mut plaintext_out: Option<&mut Vec<u8>>,
    frag_idx: &mut usize,
) {
    let mut wire = Vec::new();
    let mut write_steps = 0usize;
    while sender.wants_write() {
        write_steps += 1;
        assert!(
            write_steps <= MAX_WIRE_STEPS,
            "TLS write_tls exceeded step bound"
        );
        let written = sender.write_tls(&mut wire).expect("write_tls into buffer");
        if written == 0 {
            break;
        }
    }
    assert!(
        !sender.wants_write(),
        "sender still wants_write after write_tls returned 0"
    );

    let mut offset = 0usize;
    let mut read_steps = 0usize;
    let max_read_steps = wire.len().saturating_add(64);
    while offset < wire.len() {
        let frag = FRAGMENT_SIZES[*frag_idx % FRAGMENT_SIZES.len()];
        *frag_idx = frag_idx.wrapping_add(1);
        let end = (offset + frag).min(wire.len());
        let mut chunk = &wire[offset..end];
        while !chunk.is_empty() {
            read_steps += 1;
            assert!(
                read_steps <= max_read_steps,
                "TLS read_tls exceeded step bound"
            );
            let read = receiver
                .read_tls(&mut chunk)
                .expect("read_tls from fragmented wire buffer");
            assert!(read > 0, "receiver read_tls returned 0 on non-empty chunk");
            let io = receiver.process_new_packets().expect("process_new_packets");
            if io.plaintext_bytes_to_read() > 0 {
                let Some(out) = plaintext_out.as_deref_mut() else {
                    panic!("unexpected plaintext during control-only TLS pump");
                };
                drain_plaintext(receiver, out);
            }
        }
        offset = end;
    }
}

fn drain_plaintext<R>(receiver: &mut ConnectionCommon<R>, out: &mut Vec<u8>) -> usize {
    let mut total = 0usize;
    let mut buf = [0u8; 4096];
    for _ in 0..MAX_DRAIN_STEPS {
        match receiver.reader().read(&mut buf) {
            Ok(0) => return total,
            Ok(n) => {
                out.extend_from_slice(&buf[..n]);
                total += n;
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => return total,
            Err(err) => panic!("TLS plaintext read failed: {err}"),
        }
    }
    panic!("TLS plaintext drain exceeded step bound")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{HandshakeKind, ProtocolVersion};

    const EXPORTER_LABEL: &[u8] = b"EXPORTER-rubylight-work-binding-test";
    const EXPORTER_CONTEXT: &[u8] = b"rubylight-work/1";

    #[test]
    fn tls_binding_rejects_an_incomplete_handshake_or_unrelated_alpn() {
        use rubylight_wire::work_bind::{Client, Error, Server};
        let pair = Pair::new();
        let name = ServerName::try_from(SERVER_NAME).unwrap();
        let client = ClientConnection::new(pair.client_config.clone(), name).unwrap();
        let server = ServerConnection::new(pair.server_config.clone()).unwrap();
        let check = |client, server| {
            assert_eq!(
                Client::from_tls(client, &pair.server_der, "device", 1).err(),
                Some(Error::Denied)
            );
            assert_eq!(
                Server::from_tls(server, &pair.client_der, "device", 1).err(),
                Some(Error::Denied)
            );
        };
        check(&client, &server);
        let mut client_config = (*pair.client_config).clone();
        let mut server_config = (*pair.server_config).clone();
        client_config.alpn_protocols = vec![b"http/1.1".to_vec()];
        server_config
            .alpn_protocols
            .clone_from(&client_config.alpn_protocols);
        let unrelated = Pair::handshake(
            Arc::new(client_config),
            Arc::new(server_config),
            pair.client_der.clone(),
            pair.server_der.clone(),
        );
        check(&unrelated.client, &unrelated.server);
    }

    #[test]
    fn handshake_authenticates_both_peers_and_negotiates_tls13_alpn() {
        let pair = Pair::new();

        assert!(!pair.client.is_handshaking());
        assert!(!pair.server.is_handshaking());
        assert!(!pair.client.wants_write());
        assert!(!pair.server.wants_write());

        assert_eq!(
            pair.client.protocol_version(),
            Some(ProtocolVersion::TLSv1_3)
        );
        assert_eq!(
            pair.server.protocol_version(),
            Some(ProtocolVersion::TLSv1_3)
        );
        assert_eq!(pair.client.alpn_protocol(), Some(ALPN));
        assert_eq!(pair.server.alpn_protocol(), Some(ALPN));
        assert_eq!(pair.client.handshake_kind(), Some(HandshakeKind::Full));
        assert_eq!(pair.server.handshake_kind(), Some(HandshakeKind::Full));

        let client_seen = pair
            .client
            .peer_certificates()
            .expect("client must authenticate server certificate");
        let server_seen = pair
            .server
            .peer_certificates()
            .expect("server must require and authenticate client certificate");
        assert_eq!(client_seen.len(), 1);
        assert_eq!(server_seen.len(), 1);
        assert_eq!(client_seen[0].as_ref(), pair.server_der.as_slice());
        assert_eq!(server_seen[0].as_ref(), pair.client_der.as_slice());
        assert_ne!(pair.client_der, pair.server_der);

        let client_ekm = pair
            .client
            .export_keying_material([0u8; 32], EXPORTER_LABEL, Some(EXPORTER_CONTEXT))
            .expect("client exporter");
        let server_ekm = pair
            .server
            .export_keying_material([0u8; 32], EXPORTER_LABEL, Some(EXPORTER_CONTEXT))
            .expect("server exporter");
        assert_eq!(client_ekm, server_ekm);
    }

    #[test]
    fn round_trip_transfers_fragmented_64kib_without_mutating_source() {
        let mut pair = Pair::new();

        assert!(pair.send_to_server(&[]).is_empty());
        assert!(pair.send_to_client(&[]).is_empty());

        let to_server_payload: Vec<u8> = (0..(64 * 1024))
            .map(|i| ((i * 31 + 7) & 0xff) as u8)
            .collect();
        let to_client_payload: Vec<u8> = (0..(64 * 1024 + 317))
            .map(|i| ((i * 17 + 131) & 0xff) as u8)
            .collect();

        let received_by_server = pair.send_to_server(&to_server_payload);
        assert_eq!(received_by_server, to_server_payload);

        let received_by_client = pair.send_to_client(&to_client_payload);
        assert_eq!(received_by_client, to_client_payload);

        assert!(!pair.client.wants_write());
        assert!(!pair.server.wants_write());
    }

    #[test]
    fn reconnect_reuses_certificates_with_fresh_non_resumed_exporter() {
        let mut first = Pair::new();
        let mut second = first.reconnect();

        assert_eq!(second.client_der, first.client_der);
        assert_eq!(second.server_der, first.server_der);
        assert_eq!(
            second.client.protocol_version(),
            Some(ProtocolVersion::TLSv1_3)
        );
        assert_eq!(
            second.server.protocol_version(),
            Some(ProtocolVersion::TLSv1_3)
        );
        assert_eq!(second.client.alpn_protocol(), Some(ALPN));
        assert_eq!(second.server.alpn_protocol(), Some(ALPN));
        assert_eq!(second.client.handshake_kind(), Some(HandshakeKind::Full));
        assert_eq!(second.server.handshake_kind(), Some(HandshakeKind::Full));

        let client_seen = second
            .client
            .peer_certificates()
            .expect("reconnected client must authenticate server certificate");
        let server_seen = second
            .server
            .peer_certificates()
            .expect("reconnected server must authenticate client certificate");
        assert_eq!(client_seen[0].as_ref(), second.server_der.as_slice());
        assert_eq!(server_seen[0].as_ref(), second.client_der.as_slice());

        let first_ekm = first
            .client
            .export_keying_material([0u8; 32], EXPORTER_LABEL, Some(EXPORTER_CONTEXT))
            .expect("first exporter");
        let second_client_ekm = second
            .client
            .export_keying_material([0u8; 32], EXPORTER_LABEL, Some(EXPORTER_CONTEXT))
            .expect("second client exporter");
        let second_server_ekm = second
            .server
            .export_keying_material([0u8; 32], EXPORTER_LABEL, Some(EXPORTER_CONTEXT))
            .expect("second server exporter");
        assert_eq!(second_client_ekm, second_server_ekm);
        assert_ne!(second_client_ekm, first_ekm);

        assert_eq!(first.send_to_server(b"first-session"), b"first-session");
        assert_eq!(second.send_to_client(b"second-session"), b"second-session");
    }

    #[test]
    fn incomplete_tls_record_yields_before_plaintext_and_keeps_its_original_deadline() {
        use rubylight_wire::work_bind::{Client, Error, transport::ServerTransport};

        for expire in [false, true] {
            let mut sockets = Sockets::new();
            let mut binding =
                Client::from_tls(&sockets.client.conn, &sockets.server_der, "work", 7).unwrap();
            let (_, request) = binding.begin(super::super::playback()).unwrap();
            let mut frame = (request.len() as u32).to_le_bytes().to_vec();
            frame.extend_from_slice(&request);
            sockets.client.conn.writer().write_all(&frame).unwrap();
            let mut encrypted = Vec::new();
            while sockets.client.conn.wants_write() {
                assert!(sockets.client.conn.write_tls(&mut encrypted).unwrap() > 0);
            }
            // Withhold part of the TLS header itself, before rustls can
            // even deliver the first byte of the Work length field.
            sockets.client.sock.write_all(&encrypted[..3]).unwrap();
            assert_ne!(sockets.server.sock.peek(&mut [0]).unwrap(), 0);
            let timeout = if expire {
                Duration::from_millis(200)
            } else {
                SOCKET_TIMEOUT
            };
            let mut server =
                ServerTransport::new(sockets.server, &sockets.client_der, "work", 7, timeout)
                    .unwrap();
            let id = server.connection_id();
            assert!(server.receive_if_ready().unwrap().is_none());
            assert!(!server.awaiting_reply());
            assert!(id.upgrade().is_some());
            if expire {
                thread::sleep(timeout + Duration::from_millis(15));
            }
            sockets.client.sock.write_all(&encrypted[3..]).unwrap();
            if expire {
                assert_eq!(server.receive(), Err(Error::Unavailable));
                assert!(id.upgrade().is_none());
            } else {
                assert_eq!(server.receive().unwrap(), request);
                assert!(server.awaiting_reply());
                assert!(server.receive_if_ready().unwrap().is_none());
            }
        }
    }

    #[test]
    fn loopback_sockets_authenticate_peers_and_transfer_fragmented_over_64kib() {
        let Sockets {
            mut client,
            mut server,
            client_der,
            server_der,
        } = Sockets::new();
        assert!(client.conn.peer_certificates().unwrap()[0].as_ref() == server_der);
        assert!(server.conn.peer_certificates().unwrap()[0].as_ref() == client_der);
        assert!(client_der != server_der);
        assert_eq!(client.conn.handshake_kind(), Some(HandshakeKind::Full));
        assert_eq!(server.conn.handshake_kind(), Some(HandshakeKind::Full));
        fn transfer(writer: &mut impl io::Write, reader: &mut (impl io::Read + Send), size: usize) {
            let data: Vec<_> = (0..size).map(|i| (i % 251) as u8).collect();
            let mut received = vec![0; size];
            thread::scope(|scope| {
                scope.spawn(|| {
                    for chunk in received.chunks_mut(509) {
                        reader.read_exact(chunk).unwrap();
                    }
                });
                for chunk in data.chunks(2039) {
                    writer.write_all(chunk).unwrap();
                }
                writer.flush().unwrap();
            });
            assert!(received == data);
        }
        transfer(&mut client, &mut server, 64 * 1024 + 5113);
        transfer(&mut server, &mut client, 64 * 1024 + 9277);
    }
}
