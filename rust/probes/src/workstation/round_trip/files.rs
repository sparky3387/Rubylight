//! Exercise the real private clipboard and file records over synthetic
//! attachments and mTLS in memory and on loopback TCP. Both endpoints own anonymous temporary files.

use super::super::binding::{Connection, TcpPair};
use super::*;
use host::transfer::{
    Sha256Digest, SourceId,
    service::{self, Offer, Reply, Target},
    storage::{PinnedSource, PrivateSlot},
};
use nightjar_core::work_files::{self, Direction, MAX_CHUNK, Transfer};
use std::fs::File;
use std::io::{Read, Seek, Write};
use tempfile::tempfile;

pub(in super::super) fn payload(size: usize) -> Vec<u8> {
    (0..size).map(|i| (i % 251) as u8).collect()
}

fn deliver(tls: &mut Option<&mut dyn Paired>, to_server: bool, bytes: Vec<u8>) -> Vec<u8> {
    match tls.as_deref_mut() {
        Some(tls) if to_server => tls.send_to_server(&bytes),
        Some(tls) => tls.send_to_client(&bytes),
        None => bytes,
    }
}

pub(in super::super) fn target_for(
    direction: Direction,
    source: File,
    stage: File,
) -> (Target, File) {
    target_for_destination(direction, source, stage, DestinationId::new(25).unwrap())
}

fn target_for_destination(
    direction: Direction,
    source: File,
    stage: File,
    destination: DestinationId,
) -> (Target, File) {
    match direction {
        Direction::Download => {
            let source = PinnedSource::new(
                source,
                ShareId::new(99).unwrap(),
                SourceId::new(82).unwrap(),
                FileVersion::new(72).unwrap(),
            )
            .unwrap();
            (
                Target::Download {
                    source,
                    destination,
                },
                stage,
            )
        }
        Direction::Upload => {
            let share = ShareId::new(33).unwrap();
            let version = FileVersion::new(35).unwrap();
            let staging = PrivateSlot::new(stage, share, destination, version).unwrap();
            (
                Target::Upload {
                    staging,
                    share,
                    destination,
                    version,
                },
                source,
            )
        }
    }
}

pub(in super::super) fn file_entry(data: &[u8]) -> FileEntry {
    FileEntry {
        share: 99,
        source: 82,
        version: 72,
        size: data.len() as u64,
        sha256: *Sha256Digest::of_slice(data).as_bytes(),
        name: "ignored.txt".into(),
    }
}

fn prepare_on(
    p: &mut Pair,
    mut tls: Option<&mut dyn Paired>,
    direction: Direction,
    data: &[u8],
    source: File,
    stage: File,
) -> (Offer, Target, work_files::Pending) {
    let entry = file_entry(data);
    let destination = DestinationId::new(25).unwrap();
    // Both synthetic boards advance once per explicit file offer. A second
    // attempt on the same connection needs a new revision even for the same file.
    let before = p.calls.board.lock().unwrap().current();
    let after = rev(before.get() + 1);
    let reference = match direction {
        Direction::Download => {
            let revision = p.calls.board.lock().unwrap().put(Item::Files(vec![entry]));
            let record = p
                .host
                .copy_clipboard(&p.owner, p.link, revision, Format::Files)
                .unwrap();
            let record = deliver(&mut tls, false, record);
            let mut reference = None;
            p.clipboard
                .paste(&p.client, before, &record, |_, item| {
                    let Item::Files(files) = &item else { panic!() };
                    reference = Some(
                        work_files::reference(direction, &files[0], destination.get()).unwrap(),
                    );
                    Ok(after)
                })
                .unwrap();
            reference.unwrap()
        }
        Direction::Upload => {
            let reference = work_files::reference(direction, &entry, destination.get()).unwrap();
            let record = p
                .clipboard
                .copy(&p.client, after, Format::Files, |_, _| {
                    Ok(Item::Files(vec![entry]))
                })
                .unwrap();
            let record = deliver(&mut tls, true, record);
            p.host
                .paste_clipboard(&p.owner, p.link, before, &record)
                .unwrap();
            reference
        }
    };
    let (target, handle) = target_for(direction, source, stage);
    let offer = Offer {
        link: p.link,
        offer: p.clipboard.file_offer(&p.client, after).unwrap(),
        index: 0,
    };
    let pending = work_files::Pending::new(&p.client, p.stamp, reference, handle).unwrap();
    (offer, target, pending)
}

fn prepare(
    p: &mut Pair,
    direction: Direction,
    data: &[u8],
    source: File,
    stage: File,
) -> (Offer, Target, work_files::Pending) {
    prepare_on(p, None, direction, data, source, stage)
}

pub(in super::super) fn populated(data: &[u8]) -> File {
    let mut file = tempfile().unwrap();
    file.write_all(data).unwrap();
    file.flush().unwrap();
    file.rewind().unwrap();
    file
}

fn start(
    p: &mut Pair,
    direction: Direction,
    data: &[u8],
    stage: File,
) -> (service::Link, Transfer) {
    let (offer, target, pending) = prepare(p, direction, data, populated(data), stage);
    let (link, invite) = p
        .host
        .begin_file(&p.owner, offer, target, pending.request())
        .unwrap();
    let transfer = pending
        .accept(&p.client, &p.owner.workspace_token(), invite)
        .unwrap();
    assert_eq!(p.host.file_transfer_count(), 1);
    (link, transfer)
}

fn tls_pair(grants: Access, consent: Access) -> (Pair, Connection) {
    tls_pair_on(grants, consent, Connection::new)
}

fn start_tls(
    p: &mut Pair,
    tls: &mut impl Paired,
    direction: Direction,
    data: &[u8],
    stage: File,
) -> (service::Link, Transfer) {
    let (offer, target, pending) =
        prepare_on(p, Some(tls), direction, data, populated(data), stage);
    let (negotiation, req) = pending.negotiate(&p.client, tls.client()).unwrap();
    let (link, reply) = tls
        .request(&req, |s, r, send| {
            p.host.begin_file_tls(&p.owner, offer, target, s, r, send)
        })
        .unwrap();
    let transfer = negotiation.accept(&p.client, tls.client(), &reply).unwrap();
    assert_eq!(p.host.file_transfer_count(), 1);
    (link, transfer)
}

fn send(p: &mut Pair, link: service::Link, t: &mut Transfer, direction: Direction) -> Vec<u8> {
    let bytes = match direction {
        Direction::Download => {
            let record = p.host.download_file_chunk(&p.owner, link).unwrap();
            assert!(p.host.download_file_chunk(&p.owner, link).is_err());
            record
        }
        Direction::Upload => {
            let record = t.upload(&p.client).unwrap();
            assert!(t.upload(&p.client).is_err());
            record
        }
    };
    assert_eq!(&bytes[..4], b"RWFT");
    assert!(!bytes.windows(11).any(|w| w == b"ignored.txt"));
    bytes
}

fn receive(
    p: &mut Pair,
    link: service::Link,
    t: &mut Transfer,
    direction: Direction,
    record: &[u8],
) -> Vec<u8> {
    match direction {
        Direction::Download => t.download(&p.client, record).unwrap(),
        Direction::Upload => {
            let Reply::Ack(ack) = p.host.receive_file(&p.owner, link, record).unwrap() else {
                panic!()
            };
            ack
        }
    }
}

fn step_on(
    p: &mut Pair,
    tls: &mut Option<&mut dyn Paired>,
    link: service::Link,
    t: &mut Transfer,
    direction: Direction,
) {
    let to_server = direction == Direction::Upload;
    let record = deliver(tls, to_server, send(p, link, t, direction));
    let ack = deliver(tls, !to_server, receive(p, link, t, direction, &record));
    match direction {
        Direction::Upload => t.acknowledge(&p.client, &ack).unwrap(),
        Direction::Download => assert!(matches!(
            p.host.receive_file(&p.owner, link, &ack),
            Ok(Reply::Acknowledged)
        )),
    }
}

fn complete_on(
    p: &mut Pair,
    mut tls: Option<&mut dyn Paired>,
    link: service::Link,
    mut t: Transfer,
    direction: Direction,
    data: &[u8],
) {
    while t.offset() < data.len() as u64 {
        step_on(p, &mut tls, link, &mut t, direction);
    }
    let before = p.host.file_transfer_count();
    let finish = t.finish(&p.client).unwrap();
    assert!(t.finish(&p.client).is_err());
    let finish = deliver(&mut tls, true, finish);
    let Reply::Committed { confirmation, file } =
        p.host.receive_file(&p.owner, link, &finish).unwrap()
    else {
        panic!()
    };
    assert_eq!(p.host.file_transfer_count(), before - 1);
    assert!(p.host.receive_file(&p.owner, link, &finish).is_err());
    let confirmation = deliver(&mut tls, false, confirmation.committed().unwrap());
    let client = t.commit(&p.client, &confirmation).unwrap();
    assert_eq!(client.is_some(), direction == Direction::Download);
    assert_eq!(file.is_some(), direction == Direction::Upload);
    let mut got = Vec::new();
    client.or(file).unwrap().read_to_end(&mut got).unwrap();
    assert_eq!(got.len(), data.len());
    assert!(got == data);
}

fn complete(p: &mut Pair, link: service::Link, t: Transfer, direction: Direction, data: &[u8]) {
    complete_on(p, None, link, t, direction, data);
}

fn reattach(p: &mut Pair) {
    let request = p.client.begin_attach(SCOPE).unwrap().request;
    p.owner = p
        .host
        .resume(AttachRequest {
            device: DeviceSession::new("device", true, true),
            role: host::Role::Control,
            path: host::AccessPath::Lan,
            presentation: p.owner.presentation,
        })
        .unwrap()
        .attachment;
    p.stamp = accept(
        p.host.workstation().unwrap(),
        &mut p.client,
        request,
        &p.owner,
    );
}

fn reconnect(p: &mut Pair) {
    p.client.connection_lost();
    p.host.disconnect("device").unwrap();
    assert_eq!(p.host.file_transfer_count(), 1);
    reattach(p);
}

fn disconnect_tls(p: &mut Pair, tls: Connection) -> (std::sync::Weak<()>, std::sync::Weak<()>) {
    let client_id = tls.client.connection_id();
    let server_id = tls.server.connection_id();
    drop(tls);
    assert!(!p.client.controller_lost(&client_id).is_empty());
    assert!(!p.host.member_lost(&server_id).unwrap().is_empty());
    assert_eq!(p.host.phase(), CoordinatorPhase::Detached);
    (client_id, server_id)
}

const BOTH: [Direction; 2] = [Direction::Download, Direction::Upload];

#[test]
fn tls_upload_publication_failure_never_commits_or_breaks_the_next_transfer() {
    let data = payload(MAX_CHUNK + 1);
    let (mut p, mut tls) = tls_pair_on(ALL, ALL, TcpPair::new);
    let direction = Direction::Upload;
    let (link, mut transfer) = start_tls(&mut p, &mut tls, direction, &data, tempfile().unwrap());
    let pin = p.host.file_lifetime(link).unwrap();
    let mut transport: Option<&mut dyn Paired> = Some(&mut tls);
    while transfer.offset() < data.len() as u64 {
        step_on(&mut p, &mut transport, link, &mut transfer, direction);
    }
    let finish = deliver(&mut transport, true, transfer.finish(&p.client).unwrap());
    let Reply::Committed {
        confirmation,
        file: Some(file),
    } = p.host.receive_file(&p.owner, link, &finish).unwrap()
    else {
        panic!("expected verified private upload")
    };
    // The destination was replaced after the final byte was staged.
    drop(file);
    let failed = deliver(
        &mut transport,
        false,
        confirmation.publication_failed().unwrap(),
    );
    assert!(matches!(
        transfer.commit(&p.client, &failed),
        Err(work_files::Error::Publication)
    ));
    assert!(!pin.retained());
    let (next, transfer) = start_tls(&mut p, &mut tls, direction, &data, tempfile().unwrap());
    complete_on(&mut p, Some(&mut tls), next, transfer, direction, &data);
}

#[test]
fn empty_and_chunked_files_only_publish_matching_private_handles() {
    for direction in BOTH {
        for size in [0, 1, MAX_CHUNK, MAX_CHUNK * 2 + 37] {
            let data = payload(size);
            let mut p = pair(ALL, ALL);
            let (link, t) = start(&mut p, direction, &data, tempfile().unwrap());
            complete(&mut p, link, t, direction, &data);
        }
    }
}

#[test]
fn lost_data_and_lost_ack_resume_with_fresh_consent_without_double_append() {
    for direction in BOTH {
        for lost_ack in [false, true] {
            let data = payload(MAX_CHUNK + 37);
            let mut p = pair(ALL, ALL);
            let (prior, mut t) = start(&mut p, direction, &data, tempfile().unwrap());
            let record = send(&mut p, prior, &mut t, direction);
            if lost_ack {
                receive(&mut p, prior, &mut t, direction, &record);
            }
            let old = p.owner.clone();
            reconnect(&mut p);
            assert!(p.client.begin_file(p.stamp, ()).is_err());
            p.client.accept_frame(p.stamp).unwrap();
            let pending = t.resume(&p.client, p.stamp).unwrap();
            let request = pending.request();
            let mut wrong = request;
            wrong.offset = 1;
            assert!(p.host.resume_file(&p.owner, prior, wrong).is_err());
            let (link, invite) = p.host.resume_file(&p.owner, prior, request).unwrap();
            assert!(link != prior);
            assert!(p.host.cancel_file(&old, prior).is_err());
            assert!(p.host.receive_file(&p.owner, prior, &record).is_err());
            let t = pending
                .accept(&p.client, &p.owner.workspace_token(), invite)
                .unwrap();
            complete(&mut p, link, t, direction, &data);
        }
    }
}

#[test]
fn forged_metadata_cannot_substitute_a_local_object() {
    for direction in BOTH {
        let mut p = pair(ALL, ALL);
        let (offer, target, pending) = prepare(
            &mut p,
            direction,
            b"hello",
            populated(b"hello"),
            tempfile().unwrap(),
        );
        let mut request = pending.request();
        request.file.version += 1;
        assert!(p.host.begin_file(&p.owner, offer, target, request).is_err());
        assert_eq!(p.host.file_transfer_count(), 0);
    }
}

#[test]
fn revocation_and_provider_loss_immediately_release_active_or_paused_objects() {
    for direction in BOTH {
        for paused in [false, true] {
            let mut p = pair(ALL, ALL);
            let (link, mut t) = start(&mut p, direction, b"content", tempfile().unwrap());
            let record = send(&mut p, link, &mut t, direction);
            if paused {
                p.host.disconnect("device").unwrap();
            }
            let mut mask = ALL;
            if direction == Direction::Upload {
                mask.files_write = false;
            } else {
                mask.files_read = false;
            }
            grant(&mut p.host, mask);
            grant(&mut p.host, ALL);
            assert_eq!(p.host.file_transfer_count(), 0);
            assert!(p.host.receive_file(&p.owner, link, &record).is_err());
            p.client.stop_files();
            assert!(t.download(&p.client, &record).is_err());
            assert!(t.upload(&p.client).is_err());
        }
        let mut p = pair(ALL, ALL);
        let _transfer = start(&mut p, direction, b"content", tempfile().unwrap());
        p.host.provider_lost().unwrap();
        assert_eq!(p.host.file_transfer_count(), 0);
    }
}

#[test]
fn clipboard_revocation_retires_only_the_matching_direction_even_when_paused() {
    for direction in BOTH {
        for paused in [false, true] {
            let mut p = pair(ALL, ALL);
            let (link, mut transfer) = start(&mut p, direction, b"private", tempfile().unwrap());
            let lifetime = p.host.file_lifetime(link).unwrap();
            let record = send(&mut p, link, &mut transfer, direction);
            if paused {
                p.client.connection_lost();
                p.host.disconnect("device").unwrap();
            }
            let mut access = ALL;
            match direction {
                Direction::Download => access.write = false,
                Direction::Upload => access.read = false,
            }
            grant(&mut p.host, access);
            assert!(lifetime.retained());
            access.read = false;
            access.write = false;
            grant(&mut p.host, access);
            assert!(!lifetime.retained());
            grant(&mut p.host, ALL);
            assert_eq!(p.host.file_transfer_count(), 0);
            if paused {
                reattach(&mut p);
                p.client.accept_frame(p.stamp).unwrap();
                let pending = transfer.resume(&p.client, p.stamp).unwrap();
                assert!(p.host.paused_file_links(&p.owner).is_empty());
                assert!(
                    p.host
                        .resume_file(&p.owner, link, pending.request())
                        .is_err()
                );
            }
            assert!(p.host.file_transfer_direction(&p.owner, link).is_none());
            assert!(p.host.receive_file(&p.owner, link, &record).is_err());
            assert!(p.host.download_file_chunk(&p.owner, link).is_err());
        }
    }
}

#[test]
fn corrupt_records_and_staging_do_not_publish() {
    for direction in BOTH {
        let mut p = pair(ALL, ALL);
        let (link, mut t) = start(&mut p, direction, b"content", tempfile().unwrap());
        let mut record = send(&mut p, link, &mut t, direction);
        *record.last_mut().unwrap() ^= 1;
        match direction {
            Direction::Download => {
                assert!(t.download(&p.client, &record).is_err());
                assert_eq!(t.offset(), 0);
                p.host.cancel_file(&p.owner, link).unwrap();
            }
            Direction::Upload => assert!(p.host.receive_file(&p.owner, link, &record).is_err()),
        }
        assert_eq!(p.host.file_transfer_count(), 0);
        let mut p = pair(ALL, ALL);
        let stage = tempfile().unwrap();
        let mut tamper = stage.try_clone().unwrap();
        let (link, mut t) = start(&mut p, direction, b"content", stage);
        let record = send(&mut p, link, &mut t, direction);
        let ack = receive(&mut p, link, &mut t, direction, &record);
        tamper.rewind().unwrap();
        tamper.write_all(b"changed").unwrap();
        match direction {
            Direction::Download => {
                assert!(matches!(
                    p.host.receive_file(&p.owner, link, &ack),
                    Ok(Reply::Acknowledged)
                ));
                assert!(t.finish(&p.client).is_err());
                p.host.cancel_file(&p.owner, link).unwrap();
            }
            Direction::Upload => {
                t.acknowledge(&p.client, &ack).unwrap();
                let finish = t.finish(&p.client).unwrap();
                assert!(p.host.receive_file(&p.owner, link, &finish).is_err());
            }
        }
        assert_eq!(p.host.file_transfer_count(), 0);
    }
}

#[test]
fn same_length_source_substitution_fails_before_first_send() {
    let mut p = pair(ALL, ALL);
    let (offer, target, pending) = prepare(
        &mut p,
        Direction::Download,
        b"first",
        populated(b"other"),
        tempfile().unwrap(),
    );
    assert!(matches!(
        p.host
            .begin_file(&p.owner, offer, target, pending.request()),
        Err(work_files::Error::Integrity)
    ));
    assert_eq!(p.host.file_transfer_count(), 0);

    let sha256 = *Sha256Digest::of_slice(b"first").as_bytes();
    let file = work_files::File {
        direction: Direction::Upload,
        share: 1,
        source: 2,
        version: 3,
        destination: 4,
        size: 5,
        sha256,
    };
    assert!(matches!(
        work_files::Pending::new(&p.client, p.stamp, file, populated(b"other")),
        Err(work_files::Error::Integrity)
    ));
    let existing = populated(b"keep");
    let mut check = existing.try_clone().unwrap();
    let download = work_files::File {
        direction: Direction::Download,
        ..file
    };
    assert!(work_files::Pending::new(&p.client, p.stamp, download, existing).is_err());
    let mut content = Vec::new();
    check.read_to_end(&mut content).unwrap();
    assert_eq!(content, b"keep");
}

#[test]
fn owner_handoff_drops_uncommitted_upload_and_viewers_never_inherit_files() {
    let mut p = pair(ALL, ALL);
    let stage = tempfile().unwrap();
    let check = stage.try_clone().unwrap();
    let (link, mut t) = start(&mut p, Direction::Upload, b"content", stage);
    let record = t.upload(&p.client).unwrap();
    let Reply::Ack(ack) = p.host.receive_file(&p.owner, link, &record).unwrap() else {
        panic!()
    };
    t.acknowledge(&p.client, &ack).unwrap();
    let finish = t.finish(&p.client).unwrap();
    let permissions = p
        .host
        .workstation()
        .unwrap()
        .permissions("device")
        .unwrap()
        .clone();
    p.host.grant("other", permissions).unwrap();
    let target = AttachRequest {
        device: DeviceSession::new("other", true, true),
        role: host::Role::Viewer,
        path: host::AccessPath::Lan,
        presentation: p.owner.presentation,
    };
    let viewer = p.host.admit(target.clone()).unwrap();
    let (session, stamp) = client_for(&p.host, &viewer);
    assert!(session.begin_file(stamp, ()).is_err());
    assert!(p.host.receive_file(&viewer, link, &finish).is_err());
    assert!(p.host.cancel_file(&viewer, link).is_err());
    assert_eq!(p.host.file_transfer_count(), 1);
    assert_eq!(check.metadata().unwrap().len(), 7);
    let next = p
        .host
        .handoff_control(
            &p.owner,
            AttachRequest {
                role: host::Role::Control,
                ..target
            },
        )
        .unwrap();
    assert_eq!(check.metadata().unwrap().len(), 0);
    assert_eq!(p.host.file_transfer_count(), 0);
    for a in [&p.owner, &next.attachment] {
        assert!(p.host.receive_file(a, link, &finish).is_err());
    }
}

#[test]
fn tls_unrelated_permission_loss_preserves_the_active_file_and_controller() {
    let data = payload(MAX_CHUNK + 25);
    for direction in BOTH {
        let (mut p, mut tls) = tls_pair_on(ALL, ALL, TcpPair::new);
        let mut grant = p
            .host
            .workstation()
            .unwrap()
            .permissions("device")
            .unwrap()
            .clone();
        grant.terminal = true;
        p.host.grant("device", grant.clone()).unwrap();
        let (link, mut transfer) =
            start_tls(&mut p, &mut tls, direction, &data, tempfile().unwrap());
        let pin = p.host.file_lifetime(link).unwrap();
        step_on(&mut p, &mut Some(&mut tls), link, &mut transfer, direction);
        grant.terminal = false;
        let effects = p.host.grant("device", grant).unwrap();
        assert!(effects.close_channels);
        assert!(!effects.retires_controller());
        assert!(pin.retained());
        assert!(p.host.paused_file_links(&p.owner).is_empty());
        complete_on(&mut p, Some(&mut tls), link, transfer, direction, &data);
        assert!(!pin.retained());
        let effects = p.host.disconnect("device").unwrap();
        assert!(effects.retires_controller());
    }
}

#[test]
fn unrelated_grant_changes_preserve_transfers_but_local_loss_discards_staging() {
    for destination in [None, Some(client::PresentationId::new(8))] {
        let mut p = pair(ALL, ALL);
        let stage = tempfile().unwrap();
        let check = stage.try_clone().unwrap();
        let (link, mut t) = start(&mut p, Direction::Download, b"content", stage);
        grant(
            &mut p.host,
            Access {
                files_write: false,
                ..ALL
            },
        );
        let record = p.host.download_file_chunk(&p.owner, link).unwrap();
        t.download(&p.client, &record).unwrap();
        assert_eq!(check.metadata().unwrap().len(), 7);
        p.client.disconnect();
        assert_eq!(check.metadata().unwrap().len(), 7);
        if let Some(presentation) = destination {
            p.client
                .begin_attach(client::Scope {
                    presentation,
                    ..SCOPE
                })
                .unwrap();
        } else {
            p.client.lose(client::LossReason::Revoked);
        }
        assert_eq!(check.metadata().unwrap().len(), 0);
        assert!(t.finish(&p.client).is_err());
        p.host.cancel_file(&p.owner, link).unwrap();
        assert_eq!(p.host.file_transfer_count(), 0);
    }
}

#[test]
fn binding_capacity_is_reusable_and_private_to_each_client_session() {
    let mut p = pair(ALL, ALL);
    let mut leases: Vec<_> = (0..32)
        .map(|_| p.client.begin_file(p.stamp, ()).unwrap())
        .collect();
    assert!(matches!(
        p.client.begin_file(p.stamp, ()),
        Err(client::Refusal::QueueFull)
    ));
    let (other, _) = client_for(&p.host, &p.owner);
    let (handle, object) = leases.pop().unwrap();
    assert!(handle.check(&other).is_err());
    let key = handle.retain_channel(&p.client, ()).unwrap();
    drop(handle);
    assert!(key.upgrade().is_none() && object.upgrade().is_none());
    let (handle, object) = p.client.begin_file(p.stamp, ()).unwrap();
    let key = handle.retain_channel(&p.client, ()).unwrap();
    p.client.connection_lost();
    assert!(key.upgrade().is_none());
    assert!(object.upgrade().is_some());
    p.client.stop_files();
    assert!(object.upgrade().is_none());
    assert!(leases.iter().all(|(_, object)| object.upgrade().is_none()));
}

#[test]
fn damaged_records_are_terminal_even_after_a_clean_reconnect() {
    for direction in BOTH {
        let mut p = pair(ALL, ALL);
        let stage = tempfile().unwrap();
        let check = stage.try_clone().unwrap();
        let (link, mut t) = start(&mut p, direction, &payload(MAX_CHUNK + 1), stage);
        let record = send(&mut p, link, &mut t, direction);
        let mut ack = receive(&mut p, link, &mut t, direction, &record);
        match direction {
            Direction::Download => {
                assert!(matches!(
                    p.host.receive_file(&p.owner, link, &ack),
                    Ok(Reply::Acknowledged)
                ));
                let mut next = p.host.download_file_chunk(&p.owner, link).unwrap();
                *next.last_mut().unwrap() ^= 1;
                assert!(t.download(&p.client, &next).is_err());
                assert_eq!(check.metadata().unwrap().len(), 0);
            }
            Direction::Upload => {
                *ack.last_mut().unwrap() ^= 1;
                assert!(t.acknowledge(&p.client, &ack).is_err());
            }
        }
        reconnect(&mut p);
        p.client.accept_frame(p.stamp).unwrap();
        assert!(t.resume(&p.client, p.stamp).is_err());
        p.host.cancel_file(&p.owner, link).unwrap();
        assert_eq!(check.metadata().unwrap().len(), 0);
    }
}

#[test]
fn tls_empty_and_chunked_files_round_trip_both_directions() {
    for direction in BOTH {
        for size in [0, 1, MAX_CHUNK, MAX_CHUNK * 2 + 37] {
            let data = payload(size);
            let (mut p, mut tls) = tls_pair_on(ALL, ALL, TcpPair::new);
            let (link, t) = start_tls(&mut p, &mut tls, direction, &data, tempfile().unwrap());
            complete_on(&mut p, Some(&mut tls), link, t, direction, &data);
        }
    }
}

fn start_direct_tls(
    p: &mut Pair,
    tls: &mut impl Paired,
    direction: Direction,
    data: &[u8],
    destination: u64,
) -> (service::Link, Transfer) {
    use host::setup::{DEFAULT_WORK_PORT, SharedFolderConfig, WorkstationProvisioning};
    let destination = DestinationId::new(destination).unwrap();
    let (target, handle) =
        target_for_destination(direction, populated(data), tempfile().unwrap(), destination);
    let file = match &target {
        Target::Download { source, .. } => service::DirectFile::from_pinned(source),
        Target::Upload { share, version, .. } => service::DirectFile {
            share: *share,
            source: SourceId::new(82).unwrap(),
            version: *version,
            size: data.len() as u64,
            sha256: Sha256Digest::of_slice(data),
        },
    };
    p.host
        .set_share_policy(
            1,
            WorkstationProvisioning {
                enabled: true,
                port: DEFAULT_WORK_PORT,
                shared_folders: vec![SharedFolderConfig {
                    id: file.share.get(),
                    name: "Files".into(),
                    path: std::path::PathBuf::from(r"C:\Work\Files"),
                    read_only: false,
                }],
                ..Default::default()
            },
        )
        .unwrap();
    let approval = p
        .host
        .approve_share_transfer(file.share, destination, direction)
        .unwrap();
    let request = work_files::File {
        direction,
        share: file.share.get(),
        source: file.source.get(),
        version: file.version.get(),
        destination: destination.get(),
        size: file.size,
        sha256: *file.sha256.as_bytes(),
    };
    let pending = work_files::Pending::new(&p.client, p.stamp, request, handle).unwrap();
    let (negotiation, req) = pending
        .negotiate_direct(&p.client, tls.client(), 1)
        .unwrap();
    let (next, reply) = tls
        .request(&req, |s, r, send| {
            p.host
                .begin_direct_file_tls(&p.owner, file, approval, target, s, r, send)
        })
        .unwrap();
    let transfer = negotiation.accept(&p.client, tls.client(), &reply).unwrap();
    (next, transfer)
}

#[test]
fn tls_resume_matches_each_paused_destination_even_with_identical_data_and_direction() {
    fn detach(p: &mut Pair, mut tls: TcpPair) -> TcpPair {
        let client = tls.client.connection_id();
        let server = tls.server.connection_id();
        tls.disconnect();
        p.client.controller_lost(&client);
        p.host.member_lost(&server).unwrap();
        reattach(p);
        p.client.accept_frame(p.stamp).unwrap();
        TcpPair::new(&p.owner)
    }
    for direction in BOTH {
        let data = payload(MAX_CHUNK + 27);
        let (mut p, mut tls) = tls_pair_on(ALL, ALL, TcpPair::new);
        let (one, a) = start_tls(&mut p, &mut tls, direction, &data, tempfile().unwrap());
        let pin_a = p.host.file_lifetime(one).unwrap();
        let mut tls = detach(&mut p, tls);
        let (two, b) = start_direct_tls(&mut p, &mut tls, direction, &data, 26);
        let pin_b = p.host.file_lifetime(two).unwrap();
        let mut tls = detach(&mut p, tls);
        assert!(pin_a.retained() && pin_b.retained());
        assert_eq!(p.host.paused_file_links(&p.owner).len(), 2);

        // Deliberately offer the wrong same-direction pin first. Neither the
        // new bind nor completion may invalidate the other paused object.
        for (prior, transfer, pin) in [(one, a, &pin_a), (two, b, &pin_b)] {
            let pending = transfer.resume(&p.client, p.stamp).unwrap();
            let (negotiation, req) = pending.negotiate(&p.client, tls.client()).unwrap();
            let ((matched, link), reply) = tls
                .request(&req, |s, r, send| {
                    p.host
                        .resume_selected_file_tls(&p.owner, &[two, one], s, r, send)
                })
                .unwrap();
            assert!(matched == prior && link != prior);
            assert!(!pin.retained());
            let transfer = negotiation.accept(&p.client, tls.client(), &reply).unwrap();
            complete_on(&mut p, Some(&mut tls), link, transfer, direction, &data);
            if prior == one {
                assert!(pin_b.retained());
            }
        }
        assert_eq!(p.host.file_transfer_count(), 0);
    }
}

#[test]
fn tls_cancel_releases_active_and_paused_pins_before_retrying_the_same_destination() {
    use rubylight_wire::work_bind::transport::Delivery;

    for direction in BOTH {
        for paused in [false, true] {
            let data = b"cancel and retry";
            let (mut p, mut tls) = tls_pair_on(ALL, ALL, TcpPair::new);
            let (first, original) =
                start_tls(&mut p, &mut tls, direction, data, tempfile().unwrap());
            let old = original.paired_stream().unwrap();
            let pin = p.host.file_lifetime(first).unwrap();
            if paused {
                let client = tls.client.connection_id();
                let server = tls.server.connection_id();
                tls.disconnect();
                p.client.controller_lost(&client);
                p.host.member_lost(&server).unwrap();
                reattach(&mut p);
                p.client.accept_frame(p.stamp).unwrap();
                tls = TcpPair::new(&p.owner);
            } else if direction == Direction::Download {
                let sent = p.host.download_file_chunk(&p.owner, first).unwrap();
                tls.server.send(&sent).unwrap();
            }
            assert!(pin.retained());
            tls.client.cancel_file(old).unwrap();
            tls.client.cancel_file(old).unwrap();
            drop(original);
            let command = tls.server.receive().unwrap();
            let connection = tls.server.connection_id();
            tls.server
                .handle_file_cancel(&command, |id| {
                    assert_eq!(id, old);
                    assert!(
                        p.host.cancel_file_tls(&p.owner, connection, id).unwrap() == Some(first)
                    );
                    assert!(!pin.retained());
                    Ok(())
                })
                .unwrap();
            if !paused && direction == Direction::Download {
                // Discard the late data without giving it to the next job.
                assert!(matches!(
                    tls.client.delivery(true).unwrap(),
                    Some(Delivery::Superseded)
                ));
                assert!(tls.client.receive_deadline().is_some());
            }
            assert!(matches!(
                tls.client.delivery(true).unwrap(),
                Some(Delivery::Superseded)
            ));
            assert!(tls.client.receive_deadline().is_none());
            assert_eq!(p.host.file_transfer_count(), 0);

            // A fresh direct transfer uses the same destination as the cancelled
            // clipboard transfer, without resetting this transport.
            let (next, transfer) = start_direct_tls(&mut p, &mut tls, direction, data, 25);
            assert_ne!(transfer.paired_stream(), Some(old));
            let connection = tls.server.connection_id();
            tls.client.cancel_file(old).unwrap();
            let replay = tls.server.receive().unwrap();
            tls.server
                .handle_file_cancel(&replay, |id| {
                    assert!(
                        p.host
                            .cancel_file_tls(&p.owner, connection, id)
                            .unwrap()
                            .is_none()
                    );
                    Ok(())
                })
                .unwrap();
            assert!(matches!(
                tls.client.delivery(true).unwrap(),
                Some(Delivery::Superseded)
            ));
            assert_eq!(p.host.file_transfer_count(), 1);
            complete_on(&mut p, Some(&mut tls), next, transfer, direction, data);
        }
    }
}

#[test]
fn tls_lost_file_acceptance_can_release_the_unread_host_job_on_reattach() {
    use rubylight_wire::work_bind::transport::Delivery;

    fn reconnect_with_unconfirmed(p: &mut Pair, mut tls: TcpPair) -> (TcpPair, Vec<[u8; 16]>) {
        let client = tls.client.connection_id();
        let server = tls.server.connection_id();
        tls.server.close();
        let ids = tls.client.into_unconfirmed_file_cancels();
        p.client.controller_lost(&client);
        p.host.member_lost(&server).unwrap();
        reattach(p);
        p.client.accept_frame(p.stamp).unwrap();
        (TcpPair::new(&p.owner), ids)
    }

    for direction in BOTH {
        for resume in [false, true] {
            let data = b"unread bind acceptance";
            let (mut p, mut tls) = tls_pair_on(ALL, ALL, TcpPair::new);
            let mut previous = None;
            let link = if resume {
                let (prior, transfer) =
                    start_tls(&mut p, &mut tls, direction, data, tempfile().unwrap());
                previous = transfer.paired_stream();
                let (next, unconfirmed) = reconnect_with_unconfirmed(&mut p, tls);
                assert!(unconfirmed.is_empty(), "the original acceptance was read");
                tls = next;
                let pending = transfer.resume(&p.client, p.stamp).unwrap();
                let (_consent, req) = pending.negotiate(&p.client, tls.client()).unwrap();
                tls.client.send(&req).unwrap();
                tls.server.receive().unwrap();
                tls.server
                    .respond(|s, r, send| {
                        p.host
                            .resume_file_tls(&p.owner, prior, s, r, |reply| send(reply))
                    })
                    .unwrap()
            } else {
                let (offer, target, pending) = prepare_on(
                    &mut p,
                    Some(&mut tls),
                    direction,
                    data,
                    populated(data),
                    tempfile().unwrap(),
                );
                let (_consent, req) = pending.negotiate(&p.client, tls.client()).unwrap();
                tls.client.send(&req).unwrap();
                tls.server.receive().unwrap();
                tls.server
                    .respond(|s, r, send| {
                        p.host
                            .begin_file_tls(&p.owner, offer, target, s, r, |reply| send(reply))
                    })
                    .unwrap()
            };
            // The host completed its write. The client never consumed the
            // acceptance or obtained a usable channel before transport loss.
            let pin = p.host.file_lifetime(link).unwrap();
            let (mut tls, unconfirmed) = reconnect_with_unconfirmed(&mut p, tls);
            assert!(pin.retained());
            assert_eq!(unconfirmed.len(), 1);
            assert_ne!(previous, Some(unconfirmed[0]));
            for stream in previous.into_iter().chain(unconfirmed) {
                tls.client.cancel_file(stream).unwrap();
                let command = tls.server.receive().unwrap();
                let connection = tls.server.connection_id();
                tls.server
                    .handle_file_cancel(&command, |id| {
                        let retired = p.host.cancel_file_tls(&p.owner, connection, id).unwrap();
                        assert!(if Some(id) == previous {
                            retired.is_none()
                        } else {
                            retired == Some(link)
                        });
                        Ok(())
                    })
                    .unwrap();
                assert!(matches!(
                    tls.client.delivery(true).unwrap(),
                    Some(Delivery::Superseded)
                ));
            }
            assert!(!pin.retained());
            assert_eq!(p.host.file_transfer_count(), 0);
            let (retry, transfer) = start_direct_tls(&mut p, &mut tls, direction, data, 25);
            complete_on(&mut p, Some(&mut tls), retry, transfer, direction, data);
        }
    }
}

#[test]
fn tls_lost_record_and_lost_ack_resume_at_zero_and_nonzero_offset() {
    let data = payload(MAX_CHUNK * 2 + 37);
    for direction in BOTH {
        for completed in [0usize, 1usize] {
            for lost_ack in [false, true] {
                let (mut p, mut tls) = tls_pair_on(ALL, ALL, TcpPair::new);
                let (prior, mut t) =
                    start_tls(&mut p, &mut tls, direction, &data, tempfile().unwrap());
                if completed == 1 {
                    step_on(&mut p, &mut Some(&mut tls), prior, &mut t, direction);
                    assert_eq!(t.offset(), MAX_CHUNK as u64);
                }
                let raw = send(&mut p, prior, &mut t, direction);
                let wire = if direction == Direction::Upload {
                    tls.send_to_server(&raw)
                } else {
                    tls.send_to_client(&raw)
                };
                let delayed_host = if lost_ack {
                    let ack = receive(&mut p, prior, &mut t, direction, &wire);
                    if direction == Direction::Upload {
                        let _lost_ack = tls.send_to_client(&ack);
                        wire
                    } else {
                        tls.send_to_server(&ack)
                    }
                } else {
                    wire
                };
                let expected_offset = (completed as u64
                    + u64::from(direction == Direction::Download && lost_ack))
                    * MAX_CHUNK as u64;
                assert_eq!(t.offset(), expected_offset);
                let old = p.owner.clone();
                let client_id = tls.client.connection_id();
                let server_id = tls.server.connection_id();
                tls.disconnect();
                assert!(!p.client.controller_lost(&client_id).is_empty());
                assert!(!p.host.member_lost(&server_id).unwrap().is_empty());
                assert_eq!(p.host.phase(), CoordinatorPhase::Detached);
                assert_eq!(p.host.file_transfer_count(), 1);
                assert!(p.host.receive_file(&old, prior, &delayed_host).is_err());
                match direction {
                    Direction::Download => {
                        assert!(p.host.download_file_chunk(&old, prior).is_err());
                        assert!(t.download(&p.client, &delayed_host).is_err());
                    }
                    Direction::Upload => {
                        assert!(t.acknowledge(&p.client, &delayed_host).is_err());
                    }
                }
                assert_eq!(p.host.file_transfer_count(), 1);

                reattach(&mut p);
                let mut next = TcpPair::new(&p.owner);
                assert!(p.client.begin_file(p.stamp, ()).is_err());
                p.client.accept_frame(p.stamp).unwrap();
                let pending = t.resume(&p.client, p.stamp).unwrap();
                assert_eq!(pending.request().offset, expected_offset);
                let (negotiation, req) = pending.negotiate(&p.client, next.client()).unwrap();
                let (link, reply) = next
                    .request(&req, |s, r, send| {
                        p.host.resume_file_tls(&p.owner, prior, s, r, send)
                    })
                    .unwrap();
                assert!(link != prior);
                assert!(p.host.member_lost(&server_id).unwrap().is_empty());
                assert!(p.client.controller_lost(&client_id).is_empty());
                assert!(p.host.cancel_file(&old, prior).is_err());
                assert!(p.host.cancel_file(&p.owner, prior).is_err());
                assert!(p.host.receive_file(&p.owner, prior, &delayed_host).is_err());
                assert!(p.host.receive_file(&old, link, &delayed_host).is_err());
                let t = negotiation
                    .accept(&p.client, next.client(), &reply)
                    .unwrap();
                complete_on(&mut p, Some(&mut next), link, t, direction, &data);
            }
        }
    }
}

#[test]
fn tls_loss_fences_file_callbacks_before_close_and_keeps_staging_unpublished() {
    let data = payload(MAX_CHUNK + 37);
    for direction in BOTH {
        let (mut p, mut tls) = tls_pair(ALL, ALL);
        let stage = tempfile().unwrap();
        let check = stage.try_clone().unwrap();
        let (link, mut t) = start_tls(&mut p, &mut tls, direction, &data, stage);
        let raw = send(&mut p, link, &mut t, direction);
        let (delayed_client, delayed_host) = match direction {
            Direction::Download => {
                let wire = tls.send_to_client(&raw);
                let ack = receive(&mut p, link, &mut t, direction, &wire);
                let wire_ack = tls.send_to_server(&ack);
                (wire, wire_ack)
            }
            Direction::Upload => {
                let wire = tls.send_to_server(&raw);
                (wire.clone(), wire)
            }
        };
        let client_id = tls.client.connection_id();
        let server_id = tls.server.connection_id();
        drop(tls);

        // Loss must fence delayed callbacks before the close handler runs.
        match direction {
            Direction::Download => {
                assert!(t.download(&p.client, &delayed_client).is_err());
            }
            Direction::Upload => {
                assert!(t.acknowledge(&p.client, &delayed_client).is_err());
            }
        }
        assert!(p.host.receive_file(&p.owner, link, &delayed_host).is_err());
        assert_eq!(p.host.phase(), CoordinatorPhase::Detached);
        assert!(p.host.member_lost(&server_id).unwrap().is_empty());
        assert!(!p.client.controller_lost(&client_id).is_empty());
        p.client.stop_files();
        assert_eq!(check.metadata().unwrap().len(), 0);
    }
}

#[test]
fn tls_failed_reply_retires_begin_and_resume_jobs_and_staging() {
    for direction in BOTH {
        let (mut p, mut tls) = tls_pair(ALL, ALL);
        let stage = tempfile().unwrap();
        let check = stage.try_clone().unwrap();
        let (offer, target, pending) = prepare_on(
            &mut p,
            Some(&mut tls),
            direction,
            b"content",
            populated(b"content"),
            stage,
        );
        let (negotiation, req) = pending.negotiate(&p.client, &mut tls.client).unwrap();
        let wire = tls.send_to_server(&req);
        assert!(matches!(
            p.host
                .begin_file_tls(&p.owner, offer, target, &mut tls.server, &wire, |_| false),
            Err(work_files::Error::Unavailable)
        ));
        assert_eq!(p.host.file_transfer_count(), 0);
        assert_eq!(check.metadata().unwrap().len(), 0);
        drop(negotiation);

        let data = payload(MAX_CHUNK + 37);
        let (mut p, mut tls) = tls_pair(ALL, ALL);
        let stage = tempfile().unwrap();
        let check = stage.try_clone().unwrap();
        let (prior, mut t) = start_tls(&mut p, &mut tls, direction, &data, stage);
        step_on(&mut p, &mut Some(&mut tls), prior, &mut t, direction);
        assert_eq!(check.metadata().unwrap().len(), MAX_CHUNK as u64);
        disconnect_tls(&mut p, tls);
        assert_eq!(p.host.file_transfer_count(), 1);
        assert_eq!(check.metadata().unwrap().len(), MAX_CHUNK as u64);

        reattach(&mut p);
        let mut next = Connection::new(&p.owner);
        p.client.accept_frame(p.stamp).unwrap();
        let pending = t.resume(&p.client, p.stamp).unwrap();
        let (negotiation, req) = pending.negotiate(&p.client, &mut next.client).unwrap();
        let wire = next.send_to_server(&req);
        assert!(matches!(
            p.host
                .resume_file_tls(&p.owner, prior, &mut next.server, &wire, |_| false),
            Err(work_files::Error::Unavailable)
        ));
        assert_eq!(p.host.file_transfer_count(), 0);
        if direction == Direction::Upload {
            assert_eq!(check.metadata().unwrap().len(), 0);
        }
        drop(negotiation);
        assert_eq!(check.metadata().unwrap().len(), 0);
        assert!(p.host.cancel_file(&p.owner, prior).is_err());
    }
}

#[test]
fn tls_different_selection_never_consumes_the_approved_offer() {
    for direction in BOTH {
        // Wrong metadata cannot substitute an object over TLS.
        let (mut p, mut tls) = tls_pair(ALL, ALL);
        let data = b"hello";
        let stage = tempfile().unwrap();
        let check = stage.try_clone().unwrap();
        let (offer, target, pending) = prepare_on(
            &mut p,
            Some(&mut tls),
            direction,
            data,
            populated(data),
            stage,
        );
        let mut wrong = pending.request().file;
        wrong.version += 1;
        let offer_id = offer.offer;
        let handle = if direction == Direction::Upload {
            populated(data)
        } else {
            tempfile().unwrap()
        };
        let (_, req) = work_files::Pending::new(&p.client, p.stamp, wrong, handle)
            .unwrap()
            .negotiate(&p.client, &mut tls.client)
            .unwrap();
        assert!(
            tls.request(&req, |s, r, send| {
                p.host.begin_file_tls(&p.owner, offer, target, s, r, send)
            })
            .is_err()
        );
        assert_eq!(p.host.file_transfer_count(), 0);
        assert_eq!(check.metadata().unwrap().len(), 0);

        // The rejected selection did not redeem the original entry.
        let (target, _) = target_for(direction, populated(data), tempfile().unwrap());
        let approved = Offer {
            link: p.link,
            offer: offer_id,
            index: 0,
        };
        let (pending, req) = pending.negotiate(&p.client, &mut tls.client).unwrap();
        let (link, reply) = tls
            .request(&req, |s, r, send| {
                p.host
                    .begin_file_tls(&p.owner, approved, target, s, r, send)
            })
            .unwrap();
        let transfer = pending.accept(&p.client, &mut tls.client, &reply).unwrap();
        complete_on(&mut p, Some(&mut tls), link, transfer, direction, data);
    }
}

#[test]
fn tls_grant_loss_blocks_starts_and_resumes_after_regrant() {
    for direction in BOTH {
        let data = b"hello";
        // An authenticated refusal consumes the request, even after regrant.
        let (mut p, mut tls) = tls_pair(ALL, ALL);
        let (offer, target, pending) = prepare_on(
            &mut p,
            Some(&mut tls),
            direction,
            data,
            populated(data),
            tempfile().unwrap(),
        );
        let offer_id = offer.offer;
        let (_, denied_req) = pending.negotiate(&p.client, &mut tls.client).unwrap();
        let mut mask = ALL;
        if direction == Direction::Upload {
            mask.files_write = false;
        } else {
            mask.files_read = false;
        }
        grant(&mut p.host, mask);
        assert!(matches!(
            tls.request(&denied_req, |s, r, send| {
                p.host.begin_file_tls(&p.owner, offer, target, s, r, send)
            }),
            Err(work_files::Error::Denied)
        ));
        grant(&mut p.host, ALL);
        let (fresh_target, _) = target_for(direction, populated(data), tempfile().unwrap());
        assert!(matches!(
            tls.request(&denied_req, |s, r, send| {
                p.host.begin_file_tls(
                    &p.owner,
                    Offer {
                        link: p.link,
                        offer: offer_id,
                        index: 0,
                    },
                    fresh_target,
                    s,
                    r,
                    send,
                )
            }),
            Err(work_files::Error::Stale)
        ));
        assert_eq!(p.host.file_transfer_count(), 0);

        // Revoking a file grant while paused retires host staging and rejects resume_file_tls.
        let (mut p, mut tls) = tls_pair(ALL, ALL);
        let chunked = payload(MAX_CHUNK + 37);
        let stage = tempfile().unwrap();
        let check = stage.try_clone().unwrap();
        let (prior, mut t) = start_tls(&mut p, &mut tls, direction, &chunked, stage);
        step_on(&mut p, &mut Some(&mut tls), prior, &mut t, direction);
        disconnect_tls(&mut p, tls);
        grant(&mut p.host, mask);
        grant(&mut p.host, ALL);
        assert_eq!(p.host.file_transfer_count(), 0);
        if direction == Direction::Upload {
            assert_eq!(check.metadata().unwrap().len(), 0);
        }
        reattach(&mut p);
        let mut next = Connection::new(&p.owner);
        p.client.accept_frame(p.stamp).unwrap();
        let pending = t.resume(&p.client, p.stamp).unwrap();
        let (_, req) = pending.negotiate(&p.client, &mut next.client).unwrap();
        assert!(
            next.request(&req, |s, r, send| {
                p.host.resume_file_tls(&p.owner, prior, s, r, send)
            })
            .is_err()
        );
        assert_eq!(p.host.file_transfer_count(), 0);
    }
}

#[test]
fn tls_file_consent_is_local_to_this_controller_and_expires_before_acceptance() {
    // A second TLS connection cannot share the pinned controller attachment, and
    // stopping files locally refuses a late TLS accept.
    let (mut p, mut tls) = tls_pair(ALL, ALL);
    let mut other = Connection::new(&p.owner);
    let (offer, target, pending) = prepare_on(
        &mut p,
        Some(&mut tls),
        Direction::Download,
        b"hello",
        populated(b"hello"),
        tempfile().unwrap(),
    );
    let file_ref = pending.request().file;
    assert!(pending.negotiate(&p.client, &mut other.client).is_err());
    assert!(
        p.host
            .member_lost(&other.server.connection_id())
            .unwrap()
            .is_empty()
    );
    assert!(
        p.client
            .controller_lost(&other.client.connection_id())
            .is_empty()
    );
    let (negotiation, req) =
        work_files::Pending::new(&p.client, p.stamp, file_ref, tempfile().unwrap())
            .unwrap()
            .negotiate(&p.client, &mut tls.client)
            .unwrap();
    let (link, reply) = tls
        .request(&req, |s, r, send| {
            p.host.begin_file_tls(&p.owner, offer, target, s, r, send)
        })
        .unwrap();
    p.client.stop_files();
    assert!(
        negotiation
            .accept(&p.client, &mut tls.client, &reply)
            .is_err()
    );
    p.host.cancel_file(&p.owner, link).unwrap();
    assert_eq!(p.host.file_transfer_count(), 0);
}

#[test]
fn tls_resume_at_zero_cannot_be_substituted_by_a_start_or_plain_invitation() {
    // Begin and resume select distinct wire operations even at offset 0.
    let (mut p, mut tls) = tls_pair(ALL, ALL);
    let (offer, target, pending) = prepare_on(
        &mut p,
        Some(&mut tls),
        Direction::Download,
        b"hello",
        populated(b"hello"),
        tempfile().unwrap(),
    );
    let file_ref = pending.request().file;
    let (negotiation, req) = pending.negotiate(&p.client, &mut tls.client).unwrap();
    let (prior, reply) = tls
        .request(&req, |s, r, send| {
            p.host.begin_file_tls(&p.owner, offer, target, s, r, send)
        })
        .unwrap();
    let t = negotiation
        .accept(&p.client, &mut tls.client, &reply)
        .unwrap();
    disconnect_tls(&mut p, tls);
    reattach(&mut p);
    let mut next = Connection::new(&p.owner);
    p.client.accept_frame(p.stamp).unwrap();
    let (_, begin_req) =
        work_files::Pending::new(&p.client, p.stamp, file_ref, tempfile().unwrap())
            .unwrap()
            .negotiate(&p.client, &mut next.client)
            .unwrap();
    assert!(
        next.request(&begin_req, |s, r, send| {
            p.host.resume_file_tls(&p.owner, prior, s, r, send)
        })
        .is_err()
    );
    let resume = t.resume(&p.client, p.stamp).unwrap();
    assert!(matches!(
        p.host.resume_file(&p.owner, prior, resume.request()),
        Err(service::Error::Stale)
    ));
    let (negotiation, resume_req) = resume.negotiate(&p.client, &mut next.client).unwrap();
    let (link, reply) = next
        .request(&resume_req, |s, r, send| {
            p.host.resume_file_tls(&p.owner, prior, s, r, send)
        })
        .unwrap();
    let t = negotiation
        .accept(&p.client, &mut next.client, &reply)
        .unwrap();
    complete_on(
        &mut p,
        Some(&mut next),
        link,
        t,
        Direction::Download,
        b"hello",
    );
}

#[test]
fn tls_download_refuses_a_replaced_connection_or_occupied_destination() {
    for occupied in [false, true] {
        let (mut p, mut tls) = tls_pair(ALL, ALL);
        let stage = tempfile().unwrap();
        let check = stage.try_clone().unwrap();
        let (offer, target, pending) = prepare_on(
            &mut p,
            Some(&mut tls),
            Direction::Download,
            b"hello",
            populated(b"hello"),
            stage,
        );
        let (pending, req) = pending.negotiate(&p.client, &mut tls.client).unwrap();
        let (link, reply) = tls
            .request(&req, |s, r, send| {
                p.host.begin_file_tls(&p.owner, offer, target, s, r, send)
            })
            .unwrap();
        if occupied {
            check.set_len(3).unwrap();
            assert!(matches!(
                pending.accept(&p.client, &mut tls.client, &reply),
                Err(work_files::Error::Conflict)
            ));
            // A rejected destination belongs to the other writer.
            assert_eq!(check.metadata().unwrap().len(), 3);
        } else {
            let mut other = Connection::new(&p.owner);
            assert!(
                pending
                    .accept(&p.client, &mut other.client, &reply)
                    .is_err()
            );
            assert_eq!(check.metadata().unwrap().len(), 0);
        }
        p.host.cancel_file(&p.owner, link).unwrap();
    }
}

#[test]
fn tls_download_cannot_touch_staging_if_the_first_chunk_arrives_after_loss() {
    let (mut p, mut tls) = tls_pair(ALL, ALL);
    let stage = tempfile().unwrap();
    let check = stage.try_clone().unwrap();
    let (link, mut transfer) =
        start_tls(&mut p, &mut tls, Direction::Download, b"synthetic", stage);
    let packet = p.host.download_file_chunk(&p.owner, link).unwrap();
    let delayed = tls.send_to_client(&packet);
    let id = tls.client.connection_id();
    drop(tls);
    assert_eq!(
        transfer.download(&p.client, &delayed).err(),
        Some(work_files::Error::Stale)
    );
    assert_eq!(check.metadata().unwrap().len(), 0);
    assert!(!p.client.controller_lost(&id).is_empty());
    assert!(p.host.download_file_chunk(&p.owner, link).is_err());
    assert_eq!(p.host.phase(), CoordinatorPhase::Detached);
    assert_eq!(p.host.file_transfer_count(), 1);
}
