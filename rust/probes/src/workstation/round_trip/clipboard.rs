//! Exercise the private Work clipboard on both sides of the real owner
//! lifecycle. All local clipboard values and change counters are synthetic.

#[path = "files.rs"]
pub(super) mod files_transport;

use super::binding::Paired;
use super::{
    AttachRequest, Calls, CoordinatorPhase, DeviceSession, ProviderError, ProviderSession, SCOPE,
    STAMP, TestHost, Worker, accept, client, connected, host,
};
use host::provider::clipboard::{ClipboardWorker, Destination, Link};
use host::transfer::{DestinationId, FileVersion, ShareId, TransferDirection};
use nightjar_core::work_clipboard::{
    Access, Clipboard, Error, FileEntry, Format, Item, Pending, Revision,
};
use std::sync::Arc;

pub(super) fn rev(value: u64) -> Revision {
    Revision::new(value).unwrap()
}

type AtAccess = Box<dyn FnOnce(&mut Board) + Send>;

#[derive(Default)]
pub(super) struct Board {
    counter: u64,
    item: Option<Item>,
    pub(super) reads: usize,
    writes: usize,
    pub(super) at_access: Option<AtAccess>,
    change_on_copy: bool,
    pub(super) lost: bool,
}

impl Board {
    fn before_access(&mut self, authorized: &dyn Fn() -> bool) -> Result<bool, ProviderError> {
        if let Some(change) = self.at_access.take() {
            change(self);
        }
        if self.lost {
            return Err(ProviderError::Unavailable);
        }
        Ok(authorized())
    }

    pub(super) fn current(&self) -> Revision {
        rev(self.counter + 1)
    }
    pub(super) fn put(&mut self, item: Item) -> Revision {
        self.counter += 1;
        self.item = Some(item);
        self.current()
    }
}

impl ClipboardWorker for Worker {
    fn revision(&mut self, session: &ProviderSession) -> Result<Revision, ProviderError> {
        assert_eq!(session.identity.worker_pid, STAMP.pid);
        Ok(self.calls.board.lock().unwrap().current())
    }
    fn copy(
        &mut self,
        session: &ProviderSession,
        revision: Revision,
        format: Format,
        authorized: &dyn Fn() -> bool,
    ) -> Result<Result<Item, Error>, ProviderError> {
        assert_eq!(session.identity.worker_pid, STAMP.pid);
        let mut b = self.calls.board.lock().unwrap();
        if b.current() != revision {
            return Ok(Err(Error::Conflict));
        }
        if !b.before_access(authorized)? {
            return Ok(Err(Error::Stale));
        }
        b.reads += 1;
        if b.change_on_copy {
            b.lost = true;
        }
        Ok(b.item
            .take()
            .filter(|item| item.format() == format)
            .ok_or(Error::Invalid))
    }
    fn paste(
        &mut self,
        session: &ProviderSession,
        expected: Revision,
        item: Item,
        authorized: &dyn Fn() -> bool,
    ) -> Result<Result<Revision, Error>, ProviderError> {
        assert_eq!(session.identity.worker_pid, STAMP.pid);
        let mut b = self.calls.board.lock().unwrap();
        if b.current() != expected {
            return Ok(Err(Error::Conflict));
        }
        if !b.before_access(authorized)? {
            return Ok(Err(Error::Stale));
        }
        b.writes += 1;
        Ok(Ok(b.put(item)))
    }
}

const ALL: Access = Access {
    read: true,
    write: true,
    files_read: true,
    files_write: true,
};
fn grant(host: &mut TestHost, access: Access) {
    let mut permission = host
        .workstation()
        .unwrap()
        .permissions("device")
        .unwrap()
        .clone();
    permission.clipboard_read = access.read;
    permission.clipboard_write = access.write;
    permission.files_read = access.files_read;
    permission.files_write = access.files_write;
    host.grant("device", permission).unwrap();
}

pub(super) fn client_for(
    host: &TestHost,
    owner: &host::Attachment,
) -> (client::WorkSession, client::FrameStamp) {
    let mut session = client::WorkSession::new();
    session.negotiate(client::WorkOffer::Compatible);
    let scope = client::Scope {
        role: if owner.role == host::Role::Control {
            client::Role::Control
        } else {
            client::Role::Viewer
        },
        ..SCOPE
    };
    let request = session.begin_attach(scope).unwrap().request;
    let stamp = accept(host.workstation().unwrap(), &mut session, request, owner);
    assert!(session.begin_clipboard(stamp).is_err());
    session.accept_frame(stamp).unwrap();
    (session, stamp)
}

struct Pair {
    calls: Arc<Calls>,
    host: TestHost,
    owner: host::Attachment,
    client: client::WorkSession,
    stamp: client::FrameStamp,
    link: Link,
    clipboard: Clipboard,
}

fn pair(grants: Access, consent: Access) -> Pair {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    grant(&mut host, grants);
    bind(calls, host, owner, consent)
}

fn bind(calls: Arc<Calls>, mut host: TestHost, owner: host::Attachment, consent: Access) -> Pair {
    let (mut client, stamp) = client_for(&host, &owner);
    let binding = client.begin_clipboard(stamp).unwrap();
    let pending = Pending::new(&client, binding, consent).unwrap();
    let (link, invite) = host.bind_clipboard(&owner, pending.request()).unwrap();
    let clipboard = pending
        .accept(&client, &owner.workspace_token(), invite, rev(1))
        .unwrap();
    Pair {
        calls,
        host,
        owner,
        client,
        stamp,
        link,
        clipboard,
    }
}

fn tls_pair_on<T: Paired>(
    grants: Access,
    consent: Access,
    connect: impl FnOnce(&host::Attachment) -> T,
) -> (Pair, T) {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    grant(&mut host, grants);
    let (mut client, stamp) = client_for(&host, &owner);
    let mut tls = connect(&owner);
    let binding = client.begin_clipboard(stamp).unwrap();
    let (pending, req) = Pending::new(&client, binding, consent)
        .unwrap()
        .negotiate(&client, tls.client())
        .unwrap();
    let (link, reply) = tls
        .request(&req, |s, r, send| {
            host.bind_clipboard_tls(&owner, s, r, send)
        })
        .unwrap();
    let clipboard = pending
        .accept(&client, tls.client(), &reply, rev(1))
        .unwrap();
    (
        Pair {
            calls,
            host,
            owner,
            client,
            stamp,
            link,
            clipboard,
        },
        tls,
    )
}

fn text() -> Item {
    Item::Text("Synthetic copy 🦉\r\nline two".into())
}
pub(super) fn image() -> Item {
    Item::Image {
        width: 512,
        height: 192,
        rgba: vec![0xaa; 512 * 192 * 4],
    }
}
fn files() -> Item {
    Item::Files(vec![FileEntry {
        share: 99,
        source: 82,
        version: 72,
        size: 123,
        sha256: [5; 32],
        name: "report.pdf".into(),
    }])
}

#[test]
fn text_and_picture_round_trip_without_initial_copy_echo_or_repeat_publication() {
    let (mut p, mut tls) = tls_pair_on(ALL, ALL, super::binding::TcpPair::new);
    assert_eq!(
        p.host
            .copy_clipboard(&p.owner, p.link, rev(1), Format::Text),
        Err(Error::Stale)
    );
    assert_eq!(
        p.clipboard
            .copy(&p.client, rev(1), Format::Text, |_, _| panic!()),
        Err(Error::Stale)
    );
    assert_eq!(p.calls.board.lock().unwrap().reads, 0);
    for (i, make) in [text as fn() -> Item, image].into_iter().enumerate() {
        let start = rev(1 + 2 * i as u64);
        let next = rev(start.get() + 1);
        let format = make().format();
        assert_eq!(p.calls.board.lock().unwrap().put(make()), next);
        let sealed = p
            .host
            .copy_clipboard(&p.owner, p.link, next, format)
            .unwrap();
        let sealed = tls.send_to_client(&sealed);
        let applied = p
            .clipboard
            .paste(&p.client, start, &sealed, |expected, item| {
                assert_eq!(expected, start);
                assert_eq!(item, make());
                Ok(next)
            })
            .unwrap();
        assert_eq!(
            p.clipboard
                .paste(&p.client, applied, &sealed, |_, _| panic!()),
            Err(Error::Stale)
        );
        assert_eq!(
            p.clipboard
                .copy(&p.client, applied, format, |_, _| panic!()),
            Err(Error::Stale)
        );
        let sent = rev(next.get() + 1);
        let reply = p
            .clipboard
            .copy(&p.client, sent, format, |version, kind| {
                assert_eq!((version, kind), (sent, format));
                Ok(make())
            })
            .unwrap();
        let reply = tls.send_to_server(&reply);
        assert_eq!(
            p.host.paste_clipboard(&p.owner, p.link, next, &reply),
            Ok(sent)
        );
        assert_eq!(
            p.host.paste_clipboard(&p.owner, p.link, sent, &reply),
            Err(Error::Stale)
        );
        assert_eq!(
            p.host.copy_clipboard(&p.owner, p.link, sent, format),
            Err(Error::Stale)
        );
        assert_eq!(p.calls.board.lock().unwrap().item.as_ref(), Some(&make()));
    }
    let b = p.calls.board.lock().unwrap();
    assert_eq!((b.reads, b.writes), (2, 2));
}

#[test]
fn local_changes_are_filtered_before_reading_or_staging_unrequested_contents() {
    let write_only = Access {
        write: true,
        files_write: true,
        ..Default::default()
    };
    let plain = Access {
        files_read: false,
        ..ALL
    };
    for (grants, consent, text, files) in [
        (ALL, write_only, false, false),
        (write_only, ALL, false, false),
        (plain, ALL, true, false),
        (ALL, plain, true, false),
        (ALL, ALL, true, true),
    ] {
        let mut p = pair(grants, consent);
        for (format, allowed) in [
            (Format::Text, text),
            (Format::Image, text),
            (Format::Files, files),
        ] {
            assert_eq!(
                p.host.can_offer_clipboard(&p.owner, p.link, format),
                allowed
            );
        }
        assert_eq!(p.calls.board.lock().unwrap().reads, 0);
        p.host.close_clipboard(&p.owner, p.link).unwrap();
        assert!(!p.host.can_offer_clipboard(&p.owner, p.link, Format::Text));
    }
}

#[test]
fn separate_directions_and_file_grants_are_checked_before_accessing_contents() {
    for (grants, consent) in [
        (
            Access {
                read: true,
                ..Default::default()
            },
            ALL,
        ),
        (
            ALL,
            Access {
                read: true,
                ..Default::default()
            },
        ),
    ] {
        let mut p = pair(grants, consent);
        grant(&mut p.host, ALL); // never widens the current stream
        assert_eq!(
            p.clipboard
                .copy(&p.client, rev(2), Format::Text, |_, _| panic!()),
            Err(Error::Denied)
        );
        assert_eq!(
            p.host
                .copy_clipboard(&p.owner, p.link, rev(2), Format::Files),
            Err(Error::Denied)
        );
        assert_eq!(p.calls.board.lock().unwrap().reads, 0);
        let revision = p.calls.board.lock().unwrap().put(text());
        assert!(
            p.host
                .copy_clipboard(&p.owner, p.link, revision, Format::Text)
                .is_ok()
        );
    }
    let mut p = pair(
        Access {
            write: true,
            ..Default::default()
        },
        ALL,
    );
    assert_eq!(
        p.host
            .copy_clipboard(&p.owner, p.link, rev(2), Format::Text),
        Err(Error::Denied)
    );
    assert_eq!(
        p.clipboard
            .copy(&p.client, rev(2), Format::Files, |_, _| panic!()),
        Err(Error::Denied)
    );
    assert_eq!(
        p.clipboard
            .copy(&p.client, rev(2), Format::Text, |_, _| Ok(files())),
        Err(Error::Invalid)
    );
}

#[test]
fn offers_require_explicit_destination_and_current_revision_and_are_single_use() {
    let mut p = pair(ALL, ALL);
    let outgoing = p.calls.board.lock().unwrap().put(files());
    let record = p
        .host
        .copy_clipboard(&p.owner, p.link, outgoing, Format::Files)
        .unwrap();
    let device = || Destination::Device(DestinationId::new(25).unwrap());
    let workspace = || Destination::Workspace {
        share: ShareId::new(33).unwrap(),
        destination: DestinationId::new(34).unwrap(),
        version: FileVersion::new(35).unwrap(),
    };
    p.clipboard
        .paste(&p.client, rev(1), &record, |_, item| {
            assert_eq!(item, files());
            Ok(rev(200))
        })
        .unwrap();
    assert!(p.clipboard.file_offer(&p.client, rev(2)).is_err());
    let download_offer = p.clipboard.file_offer(&p.client, rev(200)).unwrap();
    assert_eq!(
        p.host
            .take_clipboard_file(&p.owner, p.link, download_offer, 0, workspace()),
        Err(Error::Stale)
    );
    let download = p
        .host
        .take_clipboard_file(&p.owner, p.link, download_offer, 0, device())
        .unwrap();
    assert_eq!(download.direction, TransferDirection::ReadFromWorkspace);
    assert_eq!(
        (
            download.share.get(),
            download.destination.get(),
            download.file_version.get()
        ),
        (99, 25, 72)
    );
    assert_eq!(
        p.host
            .take_clipboard_file(&p.owner, p.link, download_offer, 0, device()),
        Err(Error::Stale)
    );
    let mut previous = download_offer;
    for n in 3..=4 {
        let incoming = p
            .clipboard
            .copy(&p.client, rev(198 + n), Format::Files, |_, _| Ok(files()))
            .unwrap();
        let upload_offer = p.clipboard.file_offer(&p.client, rev(198 + n)).unwrap();
        let published = p
            .host
            .paste_clipboard(&p.owner, p.link, rev(n - 1), &incoming)
            .unwrap();
        assert_eq!(published, rev(n));
        assert_eq!(
            p.host
                .take_clipboard_file(&p.owner, p.link, previous, 0, workspace()),
            Err(Error::Stale)
        );
        previous = upload_offer;
        assert_eq!(
            p.host
                .take_clipboard_file(&p.owner, p.link, upload_offer, 0, device()),
            Err(Error::Stale)
        );
        if n == 4 {
            p.calls.board.lock().unwrap().put(text());
            assert_eq!(
                p.host
                    .take_clipboard_file(&p.owner, p.link, upload_offer, 0, workspace()),
                Err(Error::Conflict)
            );
            break;
        }
        let upload = p
            .host
            .take_clipboard_file(&p.owner, p.link, upload_offer, 0, workspace())
            .unwrap();
        assert_eq!(upload.direction, TransferDirection::WriteToWorkspace);
        assert_eq!(
            (
                upload.share.get(),
                upload.destination.get(),
                upload.file_version.get()
            ),
            (33, 34, 35)
        );
        assert_eq!((upload.source.get(), upload.total_size), (82, 123));
        assert_eq!(upload.expected_sha256.as_bytes(), &[5; 32]);
    }
}

#[test]
fn destination_change_consumes_record_and_route_loss_discards_in_flight_copy() {
    let mut p = pair(ALL, ALL);
    let record = p
        .clipboard
        .copy(&p.client, rev(2), Format::Text, |_, _| Ok(text()))
        .unwrap();
    let current = p.calls.board.lock().unwrap().put(image());
    assert_eq!(
        p.host.paste_clipboard(&p.owner, p.link, rev(1), &record),
        Err(Error::Conflict)
    );
    assert_eq!(
        p.host.paste_clipboard(&p.owner, p.link, current, &record),
        Err(Error::Stale)
    );
    assert_eq!(p.calls.board.lock().unwrap().writes, 0);
    p.calls.board.lock().unwrap().change_on_copy = true;
    assert_eq!(
        p.host
            .copy_clipboard(&p.owner, p.link, current, Format::Image),
        Err(Error::Unavailable)
    );
    assert_eq!(p.host.phase(), CoordinatorPhase::Blocked);
    assert_eq!(p.calls.board.lock().unwrap().reads, 1);
}

// Make the change after acquiring the synthetic board, between the
// destination revision check and the actual read or write.
fn interrupt_access(p: &mut Pair, paste: bool, change: AtAccess) {
    let revision = {
        let mut board = p.calls.board.lock().unwrap();
        board.at_access = Some(change);
        board.put(text())
    };
    if paste {
        let record = p
            .clipboard
            .copy(&p.client, rev(2), Format::Image, |_, _| Ok(image()))
            .unwrap();
        assert!(
            p.host
                .paste_clipboard(&p.owner, p.link, revision, &record)
                .is_err()
        );
        assert!(
            p.host
                .paste_clipboard(&p.owner, p.link, revision, &record)
                .is_err()
        );
    } else {
        assert!(
            p.host
                .copy_clipboard(&p.owner, p.link, revision, Format::Text)
                .is_err()
        );
    }
    let board = p.calls.board.lock().unwrap();
    assert!(board.at_access.is_none());
    assert_eq!((board.reads, board.writes), (0, 0));
    assert_eq!(board.current(), revision);
    assert!(board.item.as_ref() == Some(&text()));
    assert!(p.host.published_frame().is_none());
    assert!(p.host.owned_session().is_some());
}

#[test]
fn clipboard_revocation_under_lock_survives_immediate_regrant() {
    use host::access::Grant;
    for paste in [false, true] {
        let grant = Grant {
            control: true,
            clipboard_read: true,
            clipboard_write: true,
            ..Grant::view_only()
        };
        super::with_grant_change(grant, |calls, host, owner, change| {
            let mut p = bind(calls, host, owner, ALL);
            interrupt_access(&mut p, paste, Box::new(move |_| change()));
            assert!(
                p.host
                    .workstation()
                    .unwrap()
                    .permissions("device")
                    .is_none()
            );
        });
    }
}

#[test]
fn clipboard_connection_loss_under_lock_prevents_access_and_detaches() {
    for paste in [false, true] {
        let (mut p, tls) = tls_pair_on(ALL, ALL, super::binding::TcpPair::new);
        interrupt_access(&mut p, paste, Box::new(move |_| drop(tls.server)));
        assert_eq!(p.host.phase(), CoordinatorPhase::Detached);
    }
}

#[test]
fn clipboard_privacy_change_under_lock_prevents_access_and_blocks() {
    for paste in [false, true] {
        let mut p = pair(ALL, ALL);
        interrupt_access(&mut p, paste, Box::new(|board| board.lost = true));
        assert_eq!(p.host.phase(), CoordinatorPhase::Blocked);
    }
}

#[test]
fn access_loss_and_regrant_require_new_consent_and_invalidate_old_callbacks() {
    let mut p = pair(ALL, ALL);
    let old = p
        .clipboard
        .copy(&p.client, rev(2), Format::Text, |_, _| Ok(text()))
        .unwrap();
    grant(
        &mut p.host,
        Access {
            write: false,
            files_write: false,
            ..ALL
        },
    );
    grant(&mut p.host, ALL);
    assert_eq!(
        p.host.paste_clipboard(&p.owner, p.link, rev(1), &old),
        Err(Error::Stale)
    );
    let binding = p.client.begin_clipboard(p.stamp).unwrap();
    let pending = Pending::new(&p.client, binding, ALL).unwrap();
    let (fresh, invite) = p.host.bind_clipboard(&p.owner, pending.request()).unwrap();
    assert_eq!(p.host.close_clipboard(&p.owner, p.link), Err(Error::Stale));
    assert_eq!(
        p.host.paste_clipboard(&p.owner, fresh, rev(1), &old),
        Err(Error::Stale)
    );
    assert_eq!(
        p.clipboard
            .copy(&p.client, rev(3), Format::Text, |_, _| panic!()),
        Err(Error::Stale)
    );
    p.client.disconnect();
    assert!(matches!(
        pending.accept(&p.client, &p.owner.workspace_token(), invite, rev(2)),
        Err(Error::Stale)
    ));
    p.host.disconnect("device").unwrap();
    assert!(
        p.host
            .copy_clipboard(&p.owner, fresh, rev(2), Format::Text)
            .is_err()
    );
    assert_eq!(p.calls.board.lock().unwrap().writes, 0);
}

#[test]
fn viewer_and_handoff_cannot_inherit_the_previous_controllers_clipboard() {
    let mut p = pair(ALL, ALL);
    let target = AttachRequest {
        device: DeviceSession::new("other", true, true),
        role: host::Role::Viewer,
        path: host::AccessPath::Lan,
        presentation: p.owner.presentation,
    };
    let mut permissions = p
        .host
        .workstation()
        .unwrap()
        .permissions("device")
        .unwrap()
        .clone();
    permissions.control = false;
    p.host.grant("other", permissions.clone()).unwrap();
    let viewer = p.host.admit(target.clone()).unwrap();
    let (mut session, stamp) = client_for(&p.host, &viewer);
    assert!(session.begin_clipboard(stamp).is_err());
    let request = nightjar_core::work_clipboard::Request {
        challenge: [2; 16],
        directions: ALL,
    };
    assert!(matches!(
        p.host.bind_clipboard(&viewer, request),
        Err(Error::Denied)
    ));
    permissions.control = true;
    p.host.grant("other", permissions).unwrap();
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
    for attachment in [&p.owner, &next.attachment] {
        assert!(
            p.host
                .copy_clipboard(attachment, p.link, rev(2), Format::Text)
                .is_err()
        );
    }
    assert_eq!(p.calls.board.lock().unwrap().reads, 0);
}

#[test]
fn old_records_cannot_publish_after_local_stop_or_in_another_nightjar_session() {
    let mut p = pair(ALL, ALL);
    let version = p.calls.board.lock().unwrap().put(text());
    let record = p
        .host
        .copy_clipboard(&p.owner, p.link, version, Format::Text)
        .unwrap();
    // Two hosts can use exactly the same presentation and generation numbers.
    let other = pair(ALL, ALL);
    assert_eq!(other.stamp, p.stamp);
    assert_eq!(
        p.clipboard
            .paste(&other.client, rev(1), &record, |_, _| panic!()),
        Err(Error::Stale)
    );
    p.client.stop_clipboard();
    assert_eq!(
        p.clipboard
            .paste(&p.client, rev(1), &record, |_, _| panic!()),
        Err(Error::Stale)
    );
    assert_eq!(p.host.close_clipboard(&p.owner, p.link), Ok(()));
}

#[test]
fn nightjar_consumes_conflicting_writes_and_stops_on_a_non_advancing_counter() {
    let mut p = pair(ALL, ALL);
    let mut send = || {
        let version = p.calls.board.lock().unwrap().put(text());
        p.host
            .copy_clipboard(&p.owner, p.link, version, Format::Text)
            .unwrap()
    };
    let conflict = send();
    assert_eq!(
        p.clipboard
            .paste(&p.client, rev(1), &conflict, |_, _| Err(Error::Conflict)),
        Err(Error::Conflict)
    );
    assert_eq!(
        p.clipboard
            .paste(&p.client, rev(2), &conflict, |_, _| panic!()),
        Err(Error::Stale)
    );
    assert_eq!(
        p.clipboard
            .paste(&p.client, rev(2), &send(), |expected, _| Ok(expected)),
        Err(Error::Conflict)
    );
    assert_eq!(
        p.clipboard
            .paste(&p.client, rev(2), &send(), |_, _| panic!()),
        Err(Error::Stale)
    );
}

// One synthetic destination. Publication goes through the same transfer
// engine used for ordinary Work files, never through an OS clipboard path.
mod upload {
    use super::*;
    use host::transfer::{
        ChunkRequest, CommitRequest, Sha256Digest, StagingSink, StorageError, TransferEngine,
        TransferError, TransferId, TransferSpec,
    };

    #[derive(Default)]
    struct Sink {
        staged: Option<Vec<u8>>,
        published: Option<Vec<u8>>,
    }

    impl StagingSink for Sink {
        type Writer<'a> = &'a mut Vec<u8>;
        fn verify_destination(
            &self,
            share: ShareId,
            destination: DestinationId,
            version: FileVersion,
        ) -> Result<(), StorageError> {
            assert_eq!(
                (share.get(), destination.get(), version.get()),
                (11, 12, 13)
            );
            Ok(())
        }
        fn open_staging(&mut self, _: TransferId, _: &TransferSpec) -> Result<(), StorageError> {
            assert!(self.staged.replace(Vec::new()).is_none());
            Ok(())
        }
        fn staged_len(&self, _: TransferId) -> Result<u64, StorageError> {
            Ok(self.staged.as_ref().unwrap().len() as u64)
        }
        fn open_staging_writer(
            &mut self,
            _: TransferId,
            offset: u64,
        ) -> Result<Self::Writer<'_>, StorageError> {
            let bytes = self.staged.as_mut().unwrap();
            assert_eq!(bytes.len() as u64, offset);
            Ok(bytes)
        }
        fn seal_and_hash(&mut self, _: TransferId) -> Result<Sha256Digest, StorageError> {
            Ok(Sha256Digest::of_slice(self.staged.as_ref().unwrap()))
        }
        fn commit_staging(
            &mut self,
            id: TransferId,
            spec: &TransferSpec,
            digest: Sha256Digest,
        ) -> Result<FileVersion, StorageError> {
            self.verify_destination(spec.share, spec.destination, spec.file_version)?;
            assert_eq!(self.seal_and_hash(id)?, digest);
            self.published = self.staged.take();
            Ok(FileVersion::new(14).unwrap())
        }
        fn abort_staging(&mut self, _: TransferId) {
            self.staged = None;
        }
    }

    #[test]
    fn encrypted_offer_needs_a_verified_transfer_and_live_access_before_publication() {
        let bytes = b"synthetic contents kept out of the clipboard record";
        for (tamper, revoke) in [(false, false), (true, false), (false, true)] {
            let mut p = pair(ALL, ALL);
            let record = p
                .clipboard
                .copy(&p.client, rev(29), Format::Files, |_, _| {
                    let mut item = files();
                    let Item::Files(entries) = &mut item else {
                        unreachable!()
                    };
                    entries[0].size = bytes.len() as u64;
                    entries[0].sha256 = *Sha256Digest::of_slice(bytes).as_bytes();
                    Ok(item)
                })
                .unwrap();
            p.host
                .paste_clipboard(&p.owner, p.link, rev(1), &record)
                .unwrap();
            let offer = p.clipboard.file_offer(&p.client, rev(29)).unwrap();
            let spec = p
                .host
                .take_clipboard_file(
                    &p.owner,
                    p.link,
                    offer,
                    0,
                    Destination::Workspace {
                        share: ShareId::new(11).unwrap(),
                        destination: DestinationId::new(12).unwrap(),
                        version: FileVersion::new(13).unwrap(),
                    },
                )
                .unwrap();
            let mut engine = TransferEngine::with_default_limits();
            let mut sink = Sink::default();
            let handle = engine
                .begin_write(&mut p.host, &p.owner, spec, &mut sink)
                .unwrap();
            let chunk = ChunkRequest {
                id: handle.id,
                token: handle.token,
                offset: 0,
                size: bytes.len(),
            };
            let receipt = engine
                .write_chunk(&mut p.host, &p.owner, chunk, &mut &bytes[..], &mut sink)
                .unwrap();
            assert!(sink.published.is_none());
            if tamper {
                sink.staged.as_mut().unwrap()[0] ^= 1;
            }
            if revoke {
                grant(
                    &mut p.host,
                    Access {
                        files_write: false,
                        ..ALL
                    },
                );
                grant(&mut p.host, ALL);
            }
            let commit = CommitRequest {
                id: handle.id,
                token: receipt.next_token,
                spec,
            };
            let result = engine.commit_write(&mut p.host, &p.owner, commit, &mut sink);
            if revoke {
                assert_eq!(result, Err(TransferError::ContinuityLost));
            } else if tamper {
                assert_eq!(result, Err(TransferError::IntegrityMismatch));
            } else {
                assert_eq!(result.unwrap().bytes_transferred, bytes.len() as u64);
            }
            assert_eq!(
                sink.published.as_deref(),
                (!tamper && !revoke).then_some(bytes.as_slice())
            );
            assert!(sink.staged.is_none());
            assert_eq!(engine.active_count(), 0);
        }
    }
}

#[test]
fn tls_clipboard_narrows_consent_and_refuses_a_late_accept_after_stop() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    let (mut client, stamp) = client_for(&host, &owner);
    let mut tls = super::binding::Connection::new(&owner);
    grant(
        &mut host,
        Access {
            read: true,
            ..Default::default()
        },
    );
    let begin = |session: &mut client::WorkSession, tls: &mut super::binding::Connection| {
        let binding = session.begin_clipboard(stamp).unwrap();
        Pending::new(session, binding, ALL)
            .unwrap()
            .negotiate(session, &mut tls.client)
            .unwrap()
    };

    let (_, req) = begin(&mut client, &mut tls);
    let record = tls.send_to_server(&req);
    assert!(matches!(
        host.bind_clipboard_tls(&owner, &mut tls.server, &record, |_| false),
        Err(Error::Unavailable)
    ));

    let (pending, req) = begin(&mut client, &mut tls);
    let (link, reply) = tls
        .request(&req, |s, r, send| {
            host.bind_clipboard_tls(&owner, s, r, send)
        })
        .unwrap();
    let mut clip = pending
        .accept(&client, &mut tls.client, &reply, rev(1))
        .unwrap();
    assert_eq!(calls.board.lock().unwrap().reads, 0);
    assert!(matches!(
        clip.copy(&client, rev(2), Format::Text, |_, _| panic!(
            "read-only consent"
        )),
        Err(Error::Denied)
    ));
    let next = calls.board.lock().unwrap().put(text());
    let packet = host
        .copy_clipboard(&owner, link, next, Format::Text)
        .unwrap();
    clip.paste(
        &client,
        rev(1),
        &tls.send_to_client(&packet),
        |expected, item| {
            assert_eq!(expected, rev(1));
            assert_eq!(item, text());
            Ok(next)
        },
    )
    .unwrap();
    host.close_clipboard(&owner, link).unwrap();

    let (pending, req) = begin(&mut client, &mut tls);
    let (link, reply) = tls
        .request(&req, |s, r, send| {
            host.bind_clipboard_tls(&owner, s, r, send)
        })
        .unwrap();
    client.stop_clipboard();
    assert!(
        pending
            .accept(&client, &mut tls.client, &reply, next)
            .is_err()
    );
    host.close_clipboard(&owner, link).unwrap();
    let board = calls.board.lock().unwrap();
    assert_eq!((board.reads, board.writes), (1, 0));
}

#[test]
fn tls_loss_fences_clipboard_callbacks_before_the_close_is_processed() {
    let (calls, mut host, _, live) = connected();
    let owner = live.attachment;
    grant(&mut host, ALL);
    let (mut client, stamp) = client_for(&host, &owner);
    let mut tls = super::binding::Connection::new(&owner);
    let binding = client.begin_clipboard(stamp).unwrap();
    let (pending, req) = Pending::new(&client, binding, ALL)
        .unwrap()
        .negotiate(&client, &mut tls.client)
        .unwrap();
    let (link, reply) = tls
        .request(&req, |s, r, send| {
            host.bind_clipboard_tls(&owner, s, r, send)
        })
        .unwrap();
    let mut clip = pending
        .accept(&client, &mut tls.client, &reply, rev(1))
        .unwrap();
    let first = calls.board.lock().unwrap().put(text());
    let record = host
        .copy_clipboard(&owner, link, first, Format::Text)
        .unwrap();
    let next = calls.board.lock().unwrap().put(image());
    let client_id = tls.client.connection_id();
    drop(tls);

    assert_eq!(
        clip.paste(&client, rev(1), &record, |_, _| panic!("late publish")),
        Err(Error::Stale)
    );
    assert_eq!(
        clip.copy(&client, rev(2), Format::Text, |_, _| panic!("late read")),
        Err(Error::Stale)
    );
    assert!(
        host.copy_clipboard(&owner, link, next, Format::Image)
            .is_err()
    );
    assert_eq!(host.phase(), CoordinatorPhase::Detached);
    assert!(!client.controller_lost(&client_id).is_empty());
    let board = calls.board.lock().unwrap();
    assert_eq!((board.reads, board.writes), (1, 0));
}
