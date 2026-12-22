//! Registry identity, pairing and rediscovery with two loopback services on one PC.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;

use nightjar_policy::hosts::{CandidateSlot, HostReachState, ProbeCandidate};

use super::manager::{HostManager, LinkAddOutcome};
use super::tests::{reply_http_xml, temp_dir};
use super::{EndpointSlot, HostEntry};
use crate::http::identity::tests::{fixture, fixture_other};

fn service() -> (TcpListener, HostEntry) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut entry = HostEntry {
        local_endpoint: EndpointSlot::new("127.0.0.1", listener.local_addr().unwrap().port()),
        ..Default::default()
    };
    entry.sync_shared_from_slots();
    (listener, entry)
}

fn answer(listener: &TcpListener, id: &str, name: &str) -> std::thread::JoinHandle<()> {
    serve(
        listener,
        xml(id, name, listener.local_addr().unwrap().port()),
    )
}

fn xml(id: &str, name: &str, https: u16) -> String {
    // A plaintext pairing claim must never give the new record a pairing.
    format!(
        r#"<root status_code="200"><uniqueid>{id}</uniqueid><hostname>{name}</hostname><state>MJ_SERVER_FREE</state><PairStatus>1</PairStatus><HttpsPort>{https}</HttpsPort></root>"#
    )
}

fn serve(listener: &TcpListener, xml: String) -> std::thread::JoinHandle<()> {
    let listener = listener.try_clone().unwrap();
    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        reply_http_xml(&mut socket, &xml);
    })
}

fn tls_service<const N: usize>(
    other: crate::http::ClientIdentity,
    replies: [Option<&'static str>; N],
) -> (u16, std::thread::JoinHandle<()>) {
    tls_replies(other, replies, "200 OK")
}

fn tls_replies<const N: usize>(
    other: crate::http::ClientIdentity,
    replies: [Option<&'static str>; N],
    status: &'static str,
) -> (u16, std::thread::JoinHandle<()>) {
    tls_pair_status(other, replies, status, true)
}

fn tls_pair_status<const N: usize>(
    other: crate::http::ClientIdentity,
    replies: [Option<&'static str>; N],
    status: &'static str,
    paired: bool,
) -> (u16, std::thread::JoinHandle<()>) {
    let (tls, endpoint) = service();
    let port = endpoint.shared.http_port;
    let config = Arc::new(
        rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![other.certificate_der().to_vec().into()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(other.private_key_pkcs8().to_vec())
                    .into(),
            )
            .unwrap(),
    );
    let verifier = std::thread::spawn(move || {
        for id in replies {
            let (socket, _) = tls.accept().unwrap();
            let conn = rustls::ServerConnection::new(config.clone()).unwrap();
            let mut stream = rustls::StreamOwned::new(conn, socket);
            let request = stream.read_exact(&mut [0; 4]);
            let Some(id) = id else {
                assert!(
                    request.is_err(),
                    "expected the client to reject this certificate"
                );
                continue;
            };
            request.unwrap();
            let mut body = xml(id, "Verified", port);
            if !paired {
                body = body.replace("<PairStatus>1", "<PairStatus>0");
            }
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            stream.flush().unwrap();
        }
    });
    (port, verifier)
}

#[test]
fn siblings_poll_by_exact_id_and_keep_their_keys_across_reopen_and_removal() {
    let dir = temp_dir("siblings");
    let open = || HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let mgr = open();
    let (a, first) = service();
    let (b, second) = service();
    let key = format!("pc#{}", second.shared.http_port);
    for (listener, entry, name, expected) in [
        (&a, &first, "A", "pc"),
        (&b, &second, "B", &key),
        (&a, &first, "A", "pc"),
    ] {
        let concurrent = (name == "B").then(|| answer(&a, "pc", "A"));
        let server = answer(listener, "pc", name);
        let snap = mgr.add_computer_blocking(entry.clone()).unwrap();
        server.join().unwrap();
        if let Some(old) = concurrent {
            old.join().unwrap();
        }
        assert_eq!(snap.entry.shared.unique_id, expected);
        assert!(!snap.paired);
    }
    mgr.rename_computer(&key, Some("Second")).unwrap();
    drop(mgr);

    let mgr = open();
    assert_eq!(mgr.snapshots().len(), 2);
    // Stale alternative slots must not let one sibling steal the other's poll.
    for (id, listener, other, name) in [
        ("pc", &a, &second, "First refreshed"),
        (key.as_str(), &b, &first, "Second refreshed"),
    ] {
        let mut entry = mgr.get_snapshot(id).unwrap().entry;
        let mut alternate = ProbeCandidate {
            slot: CandidateSlot::Remote,
            address: other.shared.address.clone(),
            port: other.shared.http_port,
            https_port: 0,
        };
        assert!(!mgr.owns_endpoint(&entry, &alternate));
        alternate.address = "127.78.1.1".into();
        assert!(mgr.owns_endpoint(&entry, &alternate));
        entry.manual_endpoint = other.local_endpoint.clone();
        mgr.upsert_tuple(entry);
        let server = answer(listener, "pc", name);
        mgr.poll_host(id, true);
        server.join().unwrap();
        let snap = mgr.get_snapshot(id).unwrap();
        assert_eq!(snap.state, HostReachState::Online);
        assert_eq!(snap.entry.shared.name, name);
        assert!(!snap.paired);
    }

    // Android's ad-hoc check supplies only the registry key and address slots.
    let mut ephemeral = second.clone();
    ephemeral.shared.unique_id = key.clone();
    let server = answer(&b, "pc", "Transient");
    let result = mgr.poll_details(ephemeral, HostReachState::Unknown, None);
    server.join().unwrap();
    assert!(result.ok);
    assert_eq!(result.snapshot.entry.shared.unique_id, key);
    assert!(!result.snapshot.paired);

    mgr.remove_computer("pc").unwrap();
    let server = answer(&b, "pc", "Rediscovered");
    let snap = mgr.add_computer_blocking(second.clone()).unwrap();
    server.join().unwrap();
    assert_eq!(snap.entry.shared.unique_id, key);
    assert_eq!(snap.alias.as_deref(), Some("Second"));
    assert_eq!(mgr.store().all().len(), 1);
    assert!(mgr.get_snapshot("pc").is_none());

    for wrong in ["another", &key] {
        let server = answer(&b, wrong, "Wrong");
        mgr.poll_host(&key, true);
        server.join().unwrap();
        let after = mgr.get_snapshot(&key).unwrap();
        assert!(after.server_info.is_none());
        assert_eq!(after.entry, snap.entry);
        assert_eq!(
            mgr.store().all().as_slice(),
            std::slice::from_ref(&snap.entry)
        );
    }
    let server = answer(&b, "another", "Impersonator");
    let mut known = second.clone();
    known.shared.unique_id = key.clone();
    assert!(mgr.add_computer_blocking(known).is_none());
    server.join().unwrap();
    let server = answer(&b, &key, "Impersonator");
    assert!(mgr.add_computer_blocking(second).is_none());
    server.join().unwrap();
    mgr.remove_computer(&key).unwrap();
    assert!(mgr.store().all().is_empty());
    assert!(mgr.meta().get_alias(&key).is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn saved_pin_and_sibling_link_claims_stay_independent() {
    let dir = temp_dir("sibling-cert");
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let (a, mut first) = service();
    let (b, mut second) = service();
    first.shared.unique_id = "pc".into();
    first.shared.address = "LOCALHOST".into();
    first.local_endpoint = None;
    first.shared.server_certificate = Some(fixture().certificate_pem().into());
    mgr.store().upsert(first.clone()).unwrap();
    let key = format!("pc#{}", second.shared.http_port);
    second.shared.server_certificate = first.shared.server_certificate.clone();
    second.shared.internet_play = Some("unrelated".into());
    let other = fixture_other();
    let sha = crate::http::certificate_sha256_der(other.certificate_der());
    let (old_port, old_tls) = tls_service(fixture(), [Some("pc")]);
    let (new_port, new_tls) = tls_service(fixture_other(), [None]);
    let old = serve(&a, xml("pc", "A", old_port));
    let server = serve(&b, xml("pc", "B", new_port));
    let (result, added) = mgr.add_computer_for_link(second.clone(), sha);
    server.join().unwrap();
    assert_eq!(result, LinkAddOutcome::Added);
    old.join().unwrap();
    old_tls.join().unwrap();
    new_tls.join().unwrap();
    let snap = added.unwrap();
    assert_eq!(snap.entry.shared.unique_id, key);
    assert!(!snap.paired);
    assert!(snap.entry.shared.server_certificate.is_none());
    assert!(snap.entry.shared.internet_play.is_none());
    // Neither a replaced service at this key nor a stale PIN exchange can overwrite a pin.
    let mut stale = snap.clone();
    stale.entry.extra.clear();
    assert!(mgr.save_pairing(&stale, other.certificate_der()).is_err());
    stale = snap.clone();
    let mut moved = stale.request_endpoint();
    moved.port = first.shared.http_port;
    stale.active_endpoint = Some(moved);
    assert!(mgr.save_pairing(&stale, other.certificate_der()).is_err());
    assert_eq!(mgr.get_snapshot(&key).unwrap().entry, snap.entry);
    mgr.save_pairing(&snap, other.certificate_der()).unwrap();
    assert!(
        mgr.save_pairing(&snap, fixture().certificate_der())
            .is_err()
    );
    assert_eq!(
        mgr.store()
            .get_by_uuid(&key)
            .unwrap()
            .server_certificate_der()
            .as_deref(),
        Some(other.certificate_der())
    );
    drop(mgr);

    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    // Re-adding must verify the sibling's own pin and the raw ID over HTTPS.
    let (port, verifier) = tls_service(fixture_other(), [Some("pc"), Some("different")]);
    let server = serve(&b, xml("pc", "Discovery", port));
    let verified = mgr.add_computer_blocking(second.clone()).unwrap();
    server.join().unwrap();
    assert!(verified.paired);
    assert_eq!(verified.entry.shared.name, "Verified");
    assert_eq!(verified.entry.shared.unique_id, key);
    mgr.poll_host(&key, true);
    verifier.join().unwrap();
    let rejected = mgr.get_snapshot(&key).unwrap();
    assert!(rejected.server_info.is_none());
    assert_eq!(rejected.entry, verified.entry);

    let server = answer(&b, "pc", "Wrong");
    let wrong = crate::http::certificate_sha256_der(fixture().certificate_der());
    assert_eq!(
        mgr.add_computer_for_link(second, wrong),
        (LinkAddOutcome::CertificateMismatch, None)
    );
    server.join().unwrap();
    assert_eq!(mgr.store().get_by_uuid("pc"), Some(first));
    assert_eq!(
        mgr.store()
            .get_by_uuid(&key)
            .unwrap()
            .server_certificate_der()
            .unwrap(),
        other.certificate_der()
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ordinary_multi_address_hosts_keep_alternative_ports_and_literal_hash_ids() {
    let dir = temp_dir("alternate-port");
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let (a, mut first) = service();
    let (b, second) = service();
    let (c, third) = service();
    first.shared.other_http_ports.push(second.shared.http_port);
    let id = "pc#123";
    let server = answer(&a, id, "Original");
    mgr.add_computer_blocking(first.clone()).unwrap();
    server.join().unwrap();
    let server = answer(&b, id, "Alternate");
    let updated = mgr.add_computer_blocking(second).unwrap();
    server.join().unwrap();
    assert_eq!(updated.entry.shared.unique_id, id);
    let server = answer(&a, id, "Original again");
    let updated = mgr.add_computer_blocking(first).unwrap();
    server.join().unwrap();
    assert_eq!(updated.entry.shared.unique_id, id);
    let server = answer(&a, "pc", "Wrong");
    mgr.poll_host(id, true);
    server.join().unwrap();
    assert!(mgr.get_snapshot(id).unwrap().server_info.is_none());
    // Same ID at a different address and port is a rediscovery.
    let mut moved = updated.entry;
    moved.local_endpoint = EndpointSlot::new("192.0.2.1", moved.shared.http_port);
    drop(mgr);
    let store = super::HostStore::open(&dir);
    moved.sync_shared_from_slots();
    store.replace_entry(moved).unwrap();
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let server = answer(&c, id, "Moved");
    let found = mgr.add_computer_blocking(third).unwrap();
    server.join().unwrap();
    assert_eq!(found.entry.shared.unique_id, id);
    assert_eq!(mgr.snapshots().len(), 1);
    assert!(
        found
            .entry
            .shared
            .other_addresses
            .contains(&"192.0.2.1".to_owned())
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn removal_during_rediscovery_does_not_recreate_the_record() {
    let dir = temp_dir("remove-during-add");
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let (listener, entry) = service();
    let server = answer(&listener, "pc", "Original");
    mgr.add_computer_blocking(entry.clone()).unwrap();
    server.join().unwrap();

    let other = mgr.clone();
    let discovery = std::thread::spawn(move || other.add_computer_blocking(entry));
    let (mut socket, _) = listener.accept().unwrap();
    mgr.remove_computer("pc").unwrap();
    reply_http_xml(&mut socket, &xml("pc", "Late", 47984));
    assert!(discovery.join().unwrap().is_none());
    assert!(mgr.snapshots().is_empty());
    assert!(mgr.store().all().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn saved_pairing_follows_a_new_port_without_creating_a_clone() {
    let dir = temp_dir("sibling-move");
    let (old, mut saved) = service();
    let (new, moved) = service();
    drop(old);
    saved.shared.unique_id = "pc".into();
    saved.shared.server_certificate = Some(fixture_other().certificate_pem().into());
    saved.shared.internet_play = Some("preserved".into());
    saved.local_endpoint = None; // Legacy flat hosts.json.
    super::HostStore::open(&dir).upsert(saved.clone()).unwrap();
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();

    let (port, wrong) = tls_service(fixture(), [None]);
    let server = serve(&new, xml("pc", "Different pin", port));
    assert!(mgr.add_computer_blocking(moved.clone()).is_none());
    server.join().unwrap();
    wrong.join().unwrap();
    assert_eq!(mgr.store().all(), vec![saved.clone()]);

    let (port, verified) = tls_service(fixture_other(), [Some("pc")]);
    let server = serve(&new, xml("pc", "Moved", port));
    let found = mgr.add_computer_blocking(moved.clone()).unwrap();
    server.join().unwrap();
    verified.join().unwrap();
    assert_eq!(found.entry.shared.unique_id, "pc");
    assert!(found.paired);
    assert_eq!(
        found.entry.shared.server_certificate,
        saved.shared.server_certificate
    );
    assert_eq!(found.entry.shared.internet_play, saved.shared.internet_play);
    assert_eq!(found.entry.local_endpoint, moved.local_endpoint);
    assert_eq!(mgr.snapshots().len(), 1);
    assert_eq!(mgr.store().all(), vec![found.entry]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn removing_another_pc_during_discovery_does_not_cancel_the_add() {
    let dir = temp_dir("sibling-unrelated");
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let (a, first) = service();
    let server = answer(&a, "A", "A");
    mgr.add_computer_blocking(first).unwrap();
    server.join().unwrap();
    let (b, second) = service();
    let other = mgr.clone();
    let discovery = std::thread::spawn(move || other.add_computer_blocking(second));
    let (mut socket, _) = b.accept().unwrap();
    mgr.remove_computer("A").unwrap();
    reply_http_xml(&mut socket, &xml("B", "B", 47984));
    let found = discovery.join().unwrap().unwrap();
    assert_eq!(found.entry.shared.unique_id, "B");
    assert_eq!(mgr.store().all(), vec![found.entry]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn paired_sibling_polls_a_mapped_port_used_by_another_address() {
    let _internet = crate::internet::test_lock_enabled(true);
    let dir = temp_dir("sibling-mapped");
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let (tls_port, tls) = tls_service(fixture_other(), [Some("pc"), Some("pc")]);
    let (listener, route) = service();
    let mapped = route.shared.http_port;
    let mut first = HostEntry::default();
    first.shared.unique_id = "pc".into();
    first.local_endpoint = EndpointSlot::new("127.0.0.2", mapped);
    mgr.upsert_tuple(first);

    let (old, mut second) = service();
    // Both LAN services use .2. The mapped address must differ from the LAN IP.
    second.local_endpoint = EndpointSlot::new("127.0.0.2", second.shared.http_port);
    let key = format!("pc#{}", second.shared.http_port);
    second.set_host_key(key.clone(), "pc");
    second.shared.server_certificate = Some(fixture_other().certificate_pem().into());
    second.shared.internet_play = Some(format!(
        r#"{{"version":1,"enabled":false,"externalIpv4":"127.0.0.1","mappedPorts":true,"ports":{{"http":{mapped},"https":{tls_port},"rtsp":48010,"video":47998,"audio":48000,"control":47999,"mic":48002}}}}"#
    ));
    mgr.upsert_tuple(second.clone());
    drop(old);
    // The fallback goes directly to HTTPS. The ephemeral check uses the remote slot.
    assert!(mgr.poll_host(&key, true));
    let found = mgr.get_snapshot(&key).unwrap();
    assert!(found.paired);
    assert_eq!(found.active_endpoint, route.local_endpoint);
    assert_eq!(found.entry.local_endpoint, second.local_endpoint);
    assert_eq!(found.entry.server_id(), "pc");
    assert_eq!(found.entry.shared.unique_id, key);
    assert_eq!(found.internet_path.as_deref(), Some("mapped"));

    let server = serve(&listener, xml("pc", "WAN", tls_port));
    let ephemeral = mgr.poll_details(
        HostEntry {
            shared: super::SharedHostFields {
                unique_id: key.clone(),
                ..Default::default()
            },
            remote_endpoint: route.local_endpoint,
            ..Default::default()
        },
        HostReachState::Unknown,
        None,
    );
    assert!(ephemeral.ok && ephemeral.snapshot.paired);
    assert_eq!(ephemeral.snapshot.entry.shared.unique_id, key);
    server.join().unwrap();
    tls.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn two_http_listeners_for_one_https_service_do_not_create_siblings() {
    let dir = temp_dir("sibling-shared-https");
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let (a, first) = service();
    let (b, second) = service();
    let server = serve(&a, xml("pc", "Original", 47984));
    mgr.add_computer_blocking(first).unwrap();
    server.join().unwrap();
    let old = serve(&a, xml("pc", "Original", 47984));
    let new = serve(&b, xml("pc", "Forwarded", 47984));
    let found = mgr.add_computer_blocking(second).unwrap();
    assert_eq!(found.entry.shared.unique_id, "pc");
    assert_eq!(mgr.store().all(), vec![found.entry]);
    old.join().unwrap();
    new.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn malformed_saved_pin_blocks_plaintext_polls() {
    let dir = temp_dir("sibling-invalid-pin");
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let (listener, mut entry) = service();
    entry.shared.unique_id = "pc".into();
    entry.shared.server_certificate = Some("broken".into());
    mgr.upsert_tuple(entry.clone());
    mgr.poll_host("pc", true);
    let known = mgr.get_snapshot("pc").unwrap();
    assert!(known.another_certificate);
    entry.shared.server_certificate = None;
    let ephemeral = mgr.poll_details(entry, HostReachState::Unknown, None);
    assert!(!ephemeral.ok && ephemeral.snapshot.another_certificate);
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn copied_pin_splits_only_when_both_https_services_are_live_and_distinct() {
    for (separate, refused) in [(false, false), (true, false), (true, true)] {
        let dir = temp_dir(if separate { "copied-pin" } else { "shared-pin" });
        let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
        let (a, mut first) = service();
        let (b, second) = service();
        first.shared.unique_id = "pc".into();
        first.shared.server_certificate = Some(fixture_other().certificate_pem().into());
        mgr.upsert_tuple(first.clone());

        let (new_port, new_tls) = if refused {
            tls_replies(fixture_other(), [Some("pc")], "401 Unauthorized")
        } else if separate {
            tls_service(fixture_other(), [Some("pc")])
        } else {
            tls_service(fixture_other(), [Some("pc"); 2])
        };
        let old_tls = separate.then(|| tls_service(fixture_other(), [Some("pc")]));
        let old_port = old_tls.as_ref().map_or(new_port, |(port, _)| *port);
        let old = serve(&a, xml("pc", "Original", old_port));
        let new = serve(&b, xml("pc", "Discovery", new_port));
        let fallback = refused.then(|| serve(&b, xml("pc", "Discovery", new_port)));
        let found = mgr.add_computer_blocking(second.clone()).unwrap();
        if separate {
            assert_eq!(
                found.entry.shared.unique_id,
                format!("pc#{}", second.shared.http_port)
            );
            assert_eq!(mgr.get_snapshot("pc").unwrap().entry, first);
            assert!(!found.paired && found.entry.shared.server_certificate.is_none());
        } else {
            assert_eq!(found.entry.shared.unique_id, "pc");
            assert!(found.paired);
            assert_eq!(mgr.snapshots().len(), 1);
        }
        old.join().unwrap();
        new.join().unwrap();
        new_tls.join().unwrap();
        if let Some(thread) = fallback {
            thread.join().unwrap();
        }
        if let Some((_, tls)) = old_tls {
            tls.join().unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn stale_manual_alternate_does_not_hide_a_moving_paired_sibling() {
    let dir = temp_dir("sibling-stale-alternate");
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let (_a, mut first) = service();
    let (b, mut second) = service();
    let (new, moved) = service();
    first.shared.unique_id = "pc".into();
    first.shared.server_certificate = Some(fixture().certificate_pem().into());
    first.manual_endpoint = moved.local_endpoint.clone();
    let original = mgr.upsert_tuple(first);
    let key = format!("pc#{}", second.shared.http_port);
    second.set_host_key(key.clone(), "pc");
    second.shared.server_certificate = Some(fixture_other().certificate_pem().into());
    mgr.upsert_tuple(second);
    drop(b);

    let (port, tls) = tls_service(fixture_other(), [None, Some("pc")]);
    let server = serve(&new, xml("pc", "Moved", port));
    let found = mgr.add_computer_blocking(moved.clone()).unwrap();
    assert_eq!(found.entry.shared.unique_id, key);
    assert_eq!(found.entry.local_endpoint, moved.local_endpoint);
    assert!(found.paired);
    assert_eq!(mgr.get_snapshot("pc").unwrap(), original);
    assert_eq!(mgr.snapshots().len(), 2);
    server.join().unwrap();
    tls.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn copied_pin_after_dhcp_change_keeps_aliases_on_their_established_ports() {
    let dir = temp_dir("sibling-dhcp");
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let (_a, mut first) = service();
    let (b, moved) = service();
    let (unknown, ambiguous) = service();
    let mut second = moved.clone();
    let key = format!("pc#{}", second.shared.http_port);
    first.shared.unique_id = "pc".into();
    second.set_host_key(key.clone(), "pc");
    for (mut entry, alias) in [(first, "A"), (second, "B")] {
        entry.local_endpoint = EndpointSlot::new("192.0.2.1", entry.shared.http_port);
        entry.shared.server_certificate = Some(fixture_other().certificate_pem().into());
        let id = entry.shared.unique_id.clone();
        mgr.upsert_tuple(entry);
        mgr.rename_computer(&id, Some(alias)).unwrap();
    }
    let before = mgr.snapshots();
    let (port, tls) = tls_service(fixture_other(), [Some("pc"); 2]);
    let server = serve(&unknown, xml("pc", "Ambiguous", port));
    assert!(mgr.add_computer_blocking(ambiguous).is_none());
    server.join().unwrap();
    assert_eq!(mgr.snapshots(), before);

    let server = serve(&b, xml("pc", "Moved", port));
    let found = mgr.add_computer_blocking(moved).unwrap();
    assert_eq!(found.entry.shared.unique_id, key);
    assert_eq!(found.alias.as_deref(), Some("B"));
    let original = mgr.get_snapshot("pc").unwrap();
    assert_eq!(original.entry.shared.address, "192.0.2.1");
    assert_eq!(original.alias.as_deref(), Some("A"));
    server.join().unwrap();
    tls.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_new_service_can_claim_a_migrated_hosts_stale_manual_route() {
    let dir = temp_dir("sibling-reused-manual");
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let (a, mut first) = service();
    let (b, second) = service();
    first.shared.unique_id = "pc".into();
    first.shared.server_certificate = Some(fixture().certificate_pem().into());
    first.manual_endpoint = second.local_endpoint.clone();
    let saved = mgr.upsert_tuple(first);

    let (new_port, new_tls) = tls_service(fixture_other(), [None]);
    let (old_port, old_tls) = tls_service(fixture(), [Some("pc")]);
    let old = serve(&a, xml("pc", "Original", old_port));
    let new = serve(&b, xml("pc", "New", new_port));
    let found = mgr.add_computer_blocking(second.clone()).unwrap();
    assert_eq!(
        found.entry.shared.unique_id,
        format!("pc#{}", second.shared.http_port)
    );
    assert!(!found.paired);
    assert_eq!(mgr.get_snapshot("pc").unwrap(), saved);
    // The old manual choice remains in A's address list. It must not be
    // allowed to steal B's new service endpoint or invalidate either poll.
    assert!(
        !mgr.pin_address("pc", second.local_endpoint.clone())
            .unwrap()
    );
    assert_eq!(mgr.get_snapshot("pc").unwrap(), saved);
    assert_eq!(mgr.meta().get_pinned("pc"), None);
    assert_eq!(
        mgr.get_snapshot(&found.entry.shared.unique_id).unwrap(),
        found
    );
    for thread in [old, new, old_tls, new_tls] {
        thread.join().unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pinning_a_different_route_discards_the_previous_https_port() {
    let dir = temp_dir("sibling-pin-route");
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let (a, first) = service();
    let server = serve(&a, xml("pc", "PC", 47984));
    let saved = mgr.add_computer_blocking(first).unwrap();
    server.join().unwrap();
    assert_eq!(saved.request_https_port(), 47984);
    let target = EndpointSlot::new("192.0.2.1", 49989);
    assert!(mgr.pin_address("pc", target.clone()).unwrap());
    let changed = mgr.get_snapshot("pc").unwrap();
    assert_eq!(changed.active_endpoint, target);
    assert!(changed.server_info.is_none());
    assert_eq!(changed.request_https_port(), 0);
    assert_eq!(changed.state, HostReachState::Unknown);
    assert_eq!(mgr.store().get_by_uuid("pc").unwrap().shared.https_port, 0);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn matching_link_after_pinned_401_can_pair_again_without_trusting_http() {
    re_pair_after_refusal(false);
}

#[test]
fn matching_link_after_dhcp_and_revocation_identifies_a_distinct_pin() {
    re_pair_after_refusal(true);
}

fn re_pair_after_refusal(moved: bool) {
    let dir = temp_dir(if moved {
        "sibling-moved-revoked"
    } else {
        "sibling-revoked"
    });
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let (a, candidate) = service();
    let mut saved = candidate.clone();
    saved.shared.unique_id = "pc".into();
    saved.shared.server_certificate = Some(fixture_other().certificate_pem().into());
    let (_b, mut other) = service();
    let other_key = format!("pc#{}", other.shared.http_port);
    if moved {
        saved.local_endpoint = EndpointSlot::new("192.0.2.1", candidate.shared.http_port);
        saved.sync_shared_from_slots();
        other.set_host_key(other_key.clone(), "pc");
        other.shared.server_certificate = Some(fixture().certificate_pem().into());
        mgr.upsert_tuple(other);
    }
    mgr.upsert_tuple(saved);
    let pin = crate::http::certificate_sha256_der(fixture_other().certificate_der());
    let (port, tls) = tls_replies(fixture_other(), [Some("pc")], "401 Unauthorized");
    let discovery = serve(&a, xml("pc", "Discovery", port));
    let fallback = serve(&a, xml("pc", "Discovery", port));
    let (outcome, snap) = mgr.add_computer_for_link(candidate, pin);
    assert_eq!(outcome, LinkAddOutcome::Added);
    let found = snap.unwrap();
    assert_eq!(found.entry.shared.unique_id, "pc");
    assert!(!found.paired && found.entry.shared.server_certificate.is_none());
    if moved {
        let all = mgr.snapshots();
        assert_eq!(all.len(), 2);
        let sibling = all
            .iter()
            .find(|s| s.entry.shared.unique_id == other_key)
            .unwrap();
        assert_eq!(
            sibling.entry.server_certificate_der().as_deref(),
            Some(fixture().certificate_der())
        );
    }
    for thread in [discovery, fallback, tls] {
        thread.join().unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn copied_pin_after_dhcp_change_does_not_pair_the_unpaired_sibling() {
    rediscover_unpaired_sibling("copied", fixture_other(), Some("pc"), "200 OK");
}

#[test]
fn copied_pin_refusing_the_client_after_dhcp_still_identifies_the_unpaired_sibling() {
    rediscover_unpaired_sibling("refused", fixture_other(), Some("pc"), "401 Unauthorized");
}

#[test]
fn separate_pin_after_dhcp_does_not_duplicate_the_unpaired_sibling_when_a_moved_first() {
    rediscover_unpaired_sibling("separate", fixture(), None, "200 OK");
}

fn rediscover_unpaired_sibling(
    case: &str,
    identity: crate::http::ClientIdentity,
    reply: Option<&'static str>,
    status: &'static str,
) {
    let dir = temp_dir(&format!("sibling-unpaired-dhcp-{case}"));
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let (a, mut first) = service();
    let reused_port = first.clone();
    let (b, moved) = service();
    first.shared.unique_id = "pc".into();
    if reply.is_some() {
        first.local_endpoint = EndpointSlot::new("192.0.2.1", first.shared.http_port);
    }
    first.shared.server_certificate = Some(fixture_other().certificate_pem().into());
    let original = mgr.upsert_tuple(first);
    let key = format!("pc#{}", moved.shared.http_port);
    let mut second = moved.clone();
    second.set_host_key(key.clone(), "pc");
    second.local_endpoint = EndpointSlot::new("192.0.2.1", moved.shared.http_port);
    mgr.upsert_tuple(second);
    mgr.rename_computer(&key, Some("Unpaired")).unwrap();

    let assert_ambiguous_move_refused = |listener: &TcpListener, ambiguous: HostEntry| {
        // Address and port both changed. An unpaired response under a copied
        // certificate cannot revoke the saved PC or replace its routes.
        let (port, tls) = tls_pair_status(fixture_other(), [Some("pc")], "200 OK", false);
        let server = serve(listener, xml("pc", "Ambiguous", port));
        let before = mgr.snapshots();
        assert!(mgr.add_computer_blocking(ambiguous).is_none());
        assert_eq!(mgr.snapshots(), before);
        server.join().unwrap();
        tls.join().unwrap();
    };
    if status == "200 OK" && reply.is_some() {
        let (unknown, ambiguous) = service();
        assert_ambiguous_move_refused(&unknown, ambiguous);
    }

    let (port, tls) = tls_replies(identity, [reply], status);
    let server = serve(&b, xml("pc", "Moved", port));
    let fallback = (status == "401 Unauthorized").then(|| serve(&b, xml("pc", "Moved", port)));
    let found = mgr.add_computer_blocking(moved).unwrap();
    assert_eq!(found.entry.shared.unique_id, key);
    assert_eq!(found.alias.as_deref(), Some("Unpaired"));
    assert!(!found.paired && found.entry.shared.server_certificate.is_none());
    assert_eq!(mgr.get_snapshot("pc").unwrap(), original);
    assert_eq!(mgr.snapshots().len(), 2);
    if status == "200 OK" && reply.is_some() {
        // B is now at its new address. A has yet to move. Neither an unused
        // port nor A's old port proves which installation just answered.
        let (unknown, ambiguous) = service();
        assert_ambiguous_move_refused(&unknown, ambiguous);
        assert_ambiguous_move_refused(&a, reused_port);
    }
    if let Some(thread) = fallback {
        thread.join().unwrap();
    }
    server.join().unwrap();
    tls.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_moved_siblings_old_port_can_be_reused_without_rekeying_or_stealing_literal_ids() {
    let dir = temp_dir("sibling-reused-key");
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let (a, mut first) = service();
    first.shared.unique_id = "pc".into();
    let original = mgr.upsert_tuple(first);
    let (b, old) = service();
    let key = format!("pc#{}", old.shared.http_port);
    let mut second = old.clone();
    second.set_host_key(key.clone(), "pc");
    second.shared.server_certificate = Some(fixture_other().certificate_pem().into());
    mgr.upsert_tuple(second);
    mgr.rename_computer(&key, Some("Moved")).unwrap();

    let (new, moved) = service();
    let (port, tls) = tls_service(fixture_other(), [Some("pc")]);
    let server = serve(&new, xml("pc", "Moved", port));
    // Keep the old port reserved while simulating an unavailable service.
    let old_socket = b.try_clone().unwrap();
    let unavailable = std::thread::spawn(move || drop(old_socket.accept().unwrap()));
    let migrated = mgr.add_computer_blocking(moved).unwrap();
    assert_eq!(migrated.entry.shared.unique_id, key);
    assert!(migrated.paired);
    for thread in [server, tls, unavailable] {
        thread.join().unwrap();
    }

    let mut literal = HostEntry::default();
    literal.shared.unique_id = "pc#1".into();
    mgr.store().upsert(literal.clone()).unwrap();
    let (port, tls) = tls_service(fixture(), [None]);
    let server = serve(&b, xml("pc", "New", port));
    let proof = answer(&a, "pc", "Original");
    let added = mgr.add_computer_blocking(old.clone()).unwrap();
    assert_eq!(added.entry.server_id(), "pc");
    assert_ne!(added.entry.shared.unique_id, key);
    assert_ne!(added.entry.shared.unique_id, "pc#1");
    assert!(!added.paired);
    assert_eq!(mgr.get_snapshot("pc").unwrap(), original);
    assert_eq!(mgr.get_snapshot(&key).unwrap(), migrated);
    assert_eq!(mgr.store().get_by_uuid("pc#1"), Some(literal));
    for thread in [server, tls, proof] {
        thread.join().unwrap();
    }

    drop(mgr);
    let mgr = HostManager::open(&dir, Some(Arc::new(fixture()))).unwrap();
    let server = answer(&b, "pc", "New");
    let found = mgr.add_computer_blocking(old).unwrap();
    assert_eq!(found.entry.shared.unique_id, added.entry.shared.unique_id);
    assert_eq!(
        mgr.get_snapshot(&key).unwrap().alias.as_deref(),
        Some("Moved")
    );
    server.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}
