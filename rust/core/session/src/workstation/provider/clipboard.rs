//! Clipboard I/O belongs to the pinned child worker. A successful Work
//! attachment does not opt a device into either sharing direction.

use super::{Coordinator, ProviderError, ProviderSession};
use crate::workstation::{
    ActionKind, Attachment, AttachmentId, Role,
    child::{ChildDesktop, ChildProvider, ChildWorker},
    transfer::{
        DestinationId, FileVersion, Sha256Digest, ShareId, SourceId, TransferDirection,
        TransferSpec,
    },
};
use rand::{RngCore as _, rngs::OsRng};
use rubylight_wire::work_bind;
use rubylight_wire::work_clipboard::{Access, Channel};
pub use rubylight_wire::work_clipboard::{
    Error, FileEntry, Format, Invitation, Item, OfferId, Request, Revision,
};
use zeroize::Zeroizing;

/// Implement only inside a verified child. Reads must match the requested
/// revision and format before and after the operation. Writes must compare
/// the destination revision while the clipboard is exclusively held. File
/// references are pending offers. They may never become OS paths directly.
/// Recheck the privacy watch and call `authorized` after obtaining exclusive
/// access, immediately before reading or publishing. Refuse on loss and
/// never queue a read or a write for later execution.
/// An outer error signals lost isolation or a failed worker. An inner error
/// is an ordinary refusal such as a changed destination or unsupported format.
pub trait ClipboardWorker: ChildWorker {
    /// Sample metadata only. Never copy contents that predate a binding.
    fn revision(&mut self, session: &ProviderSession) -> Result<Revision, ProviderError>;

    fn copy(
        &mut self,
        session: &ProviderSession,
        revision: Revision,
        format: Format,
        authorized: &dyn Fn() -> bool,
    ) -> Result<Result<Item, Error>, ProviderError>;

    fn paste(
        &mut self,
        session: &ProviderSession,
        expected: Revision,
        item: Item,
        authorized: &dyn Fn() -> bool,
    ) -> Result<Result<Revision, Error>, ProviderError>;
}

/// Local handle captured when subscribing to changes. Even on the same
/// attachment, an old callback cannot operate on a replacement subscription.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Link([u8; 16]);

/// Explicitly selected by the receiver. For uploads, the host resolves its
/// own share, destination and current version from its approved storage.
pub enum Destination {
    Device(DestinationId),
    Workspace {
        share: ShareId,
        destination: DestinationId,
        version: FileVersion,
    },
}

struct Offer {
    outbound: bool,
    files: Vec<Option<FileMetadata>>,
}

/// Opaque metadata retained for one unredeemed clipboard file offer entry.
/// Carries only the identifiers, byte size, and SHA-256 digest needed to open
/// or validate approved local storage — never filenames or OS paths.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FileMetadata {
    pub share: ShareId,
    pub source: SourceId,
    pub version: FileVersion,
    pub size: u64,
    pub sha256: Sha256Digest,
}

impl std::fmt::Debug for FileMetadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileMetadata")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl Offer {
    /// Retain the identifiers and digest needed for the transfer, never the
    /// clipboard contents, file names, or a requested local path.
    fn from_item(item: &Item, outbound: bool) -> Result<Option<Self>, Error> {
        let Item::Files(entries) = item else {
            return Ok(None);
        };
        item.validate()?;
        let mut files = Vec::with_capacity(entries.len());
        for entry in entries {
            files.push(Some(FileMetadata {
                share: ShareId::new(entry.share).map_err(|_| Error::Invalid)?,
                source: SourceId::new(entry.source).map_err(|_| Error::Invalid)?,
                version: FileVersion::new(entry.version).map_err(|_| Error::Invalid)?,
                size: entry.size,
                sha256: Sha256Digest::new(entry.sha256),
            }));
        }
        Ok(Some(Self { outbound, files }))
    }
}

pub(super) struct Bound {
    link: Link,
    paired: bool,
    offer: Option<Offer>,
    pub(super) owner: AttachmentId,
    channel: Channel,
    local: Revision,
}

impl<D: ChildDesktop, W: ClipboardWorker> Coordinator<ChildProvider<D, W>> {
    fn check_owner(&self, owner: &Attachment) -> Result<(), Error> {
        if owner.role != Role::Control
            || !self
                .workstation()
                .is_some_and(|p| p.validate_attachment(owner).is_ok())
        {
            return Err(Error::Denied);
        }
        Ok(())
    }

    /// The caller obtains the attachment from the authenticated stream.
    /// No public endpoint accepts a device ID, key or workstation target.
    pub fn bind_clipboard(
        &mut self,
        owner: &Attachment,
        request: Request,
    ) -> Result<(Link, Invitation), Error> {
        self.bind_clipboard_with(owner, request, false, |id, access| {
            let mut secret = Zeroizing::new([0u8; 32]);
            OsRng
                .try_fill_bytes(&mut secret[..])
                .map_err(|_| Error::Unavailable)?;
            Channel::pair(
                &mut secret,
                id,
                &owner.workspace_token(),
                owner.generation,
                request.challenge,
                access,
            )
        })
    }

    /// Called only on the controller's authenticated Work connection. The
    /// caller resolves the attachment and sends the reply on that connection.
    /// A failed write withdraws this exact route before returning.
    pub fn bind_clipboard_tls(
        &mut self,
        owner: &Attachment,
        tls: &mut work_bind::Server,
        record: &[u8],
        send: impl FnOnce(&work_bind::Response) -> bool,
    ) -> Result<Link, Error> {
        let id = tls.connection_id();
        let binding = tls.receive(&owner.workspace_token(), owner.generation, record)?;
        let (work_bind::Request::Clipboard(request)
        | work_bind::Request::InterleavedClipboard(request)) = binding.request()
        else {
            return Err(Error::Invalid);
        };
        self.pin_controller(owner, id)?;
        let (link, response) = self.bind_clipboard_with(owner, request, true, |id, access| {
            binding.clipboard(id, access).map_err(Into::into)
        })?;
        if !send(&response) {
            self.close_clipboard(owner, link)?;
            return Err(Error::Unavailable);
        }
        Ok(link)
    }

    fn bind_clipboard_with<T>(
        &mut self,
        owner: &Attachment,
        request: Request,
        paired: bool,
        issue: impl FnOnce([u8; 16], Access) -> Result<(Channel, T), Error>,
    ) -> Result<(Link, T), Error> {
        self.check_owner(owner)?;
        if self.clipboard.is_some() {
            return Err(Error::Conflict);
        }
        self.recheck_isolation().map_err(|_| Error::Unavailable)?;
        self.check_owner(owner)?;
        let p = self
            .workstation()
            .and_then(|ws| ws.permissions(&owner.device))
            .ok_or(Error::Denied)?;
        let access = Access {
            read: p.clipboard_read,
            write: p.clipboard_write,
            files_read: p.clipboard_read && p.files_read,
            files_write: p.clipboard_write && p.files_write,
        }
        .intersect(request.directions);
        if !access.read && !access.write || request.challenge == [0; 16] {
            return Err(Error::Denied);
        }
        let local =
            self.with_clipboard(owner, |worker, session, _| worker.revision(session).map(Ok))?;
        self.check_owner(owner)?;
        let mut id = [0; 16];
        OsRng
            .try_fill_bytes(&mut id)
            .map_err(|_| Error::Unavailable)?;
        let (channel, invite) = issue(id, access)?;
        let link = Link(id);
        self.clipboard = Some(Bound {
            link,
            paired,
            offer: None,
            owner: owner.id,
            channel,
            local,
        });
        Ok((link, invite))
    }

    pub(in crate::workstation) fn has_clipboard(&mut self, owner: &Attachment, link: Link) -> bool {
        self.bound(owner, link).is_ok()
    }

    /// Filter local changes before staging a file or reading clipboard contents.
    /// A write-only client still needs revision samples for its next paste.
    /// This does not authorize the copy, which checks access again under lock.
    pub fn can_offer_clipboard(&mut self, owner: &Attachment, link: Link, format: Format) -> bool {
        let files = format == Format::Files;
        self.check_live_grant().is_ok()
            && self
                .bound(owner, link)
                .is_ok_and(|b| b.channel.can_send(files))
            && self
                .workstation()
                .and_then(|ws| ws.permissions(&owner.device))
                .is_some_and(|p| p.clipboard_read && (!files || p.files_read))
    }

    /// The worker's verified local revision at bind or the last completed
    /// transfer. Use this as a receive precondition only. The worker must
    /// still compare the live clipboard under the write lock before paste.
    pub fn clipboard_destination(
        &mut self,
        owner: &Attachment,
        link: Link,
    ) -> Result<Revision, Error> {
        Ok(self.bound(owner, link)?.local)
    }

    pub fn close_clipboard(&mut self, owner: &Attachment, link: Link) -> Result<(), Error> {
        self.bound(owner, link)?;
        self.clipboard = None;
        Ok(())
    }

    fn bound(&mut self, owner: &Attachment, link: Link) -> Result<&mut Bound, Error> {
        self.check_owner(owner)?;
        self.clipboard
            .as_mut()
            .filter(|b| b.owner == owner.id && b.link == link)
            .ok_or(Error::Stale)
    }

    pub(in crate::workstation) fn authorize_clipboard(
        &mut self,
        owner: &Attachment,
        link: Link,
        outbound: bool,
        files: bool,
    ) -> Result<(), Error> {
        let c = &self.bound(owner, link)?.channel;
        let (allowed, clipboard, file) = if outbound {
            (
                c.can_send(files),
                ActionKind::ClipboardRead,
                ActionKind::FilesRead,
            )
        } else {
            (
                c.can_receive(files),
                ActionKind::ClipboardWrite,
                ActionKind::FilesWrite,
            )
        };
        if !allowed {
            return Err(Error::Denied);
        }
        for kind in [Some(clipboard), files.then_some(file)]
            .into_iter()
            .flatten()
        {
            let action = self.queue(owner, kind).map_err(|_| Error::Denied)?;
            if self.dispatch(action).map_err(|_| Error::Unavailable)? != kind {
                return Err(Error::Denied);
            }
        }
        self.bound(owner, link)?;
        Ok(())
    }

    fn with_clipboard<T>(
        &mut self,
        owner: &Attachment,
        call: impl FnOnce(
            &mut W,
            &ProviderSession,
            &dyn Fn() -> bool,
        ) -> Result<Result<T, Error>, ProviderError>,
    ) -> Result<T, Error> {
        let session = self.provider_session.as_ref().ok_or(Error::Unavailable)?;
        let authorized = super::io_authority(
            owner.id,
            self.start_access.as_ref(),
            self.controller.as_ref(),
            self.window_input.as_ref(),
        );
        let result = self.provider.checked_observed(session, |worker, pinned| {
            if pinned.is_none() {
                return Err(ProviderError::Unavailable);
            }
            if !authorized() {
                return Ok(Err(Error::Stale));
            }
            call(worker, session, &authorized)
        });
        // A failed copy can coincide with a route change too. Never leak
        // bytes or retry a possibly applied write if the reply is uncertain.
        self.finish_observed_io(result)
            .map_err(|_| Error::Unavailable)?
    }

    pub fn copy_clipboard(
        &mut self,
        owner: &Attachment,
        link: Link,
        revision: Revision,
        format: Format,
    ) -> Result<Vec<u8>, Error> {
        let files = format == Format::Files;
        self.authorize_clipboard(owner, link, true, files)?;
        if revision <= self.bound(owner, link)?.local {
            return Err(Error::Stale);
        }
        let item = self.with_clipboard(owner, |worker, session, authorized| {
            worker.copy(session, revision, format, authorized)
        })?;
        if item.format() != format {
            return Err(Error::Invalid);
        }
        self.authorize_clipboard(owner, link, true, files)?;
        let bound = self.bound(owner, link)?;
        let offer = Offer::from_item(&item, true)?;
        let record = bound.channel.seal(&item)?;
        bound.offer = offer;
        bound.local = revision;
        Ok(record)
    }

    /// The expected revision is sampled by the receiving worker. It is
    /// never read from the record sent by the other device.
    pub fn paste_clipboard(
        &mut self,
        owner: &Attachment,
        link: Link,
        expected: Revision,
        record: &[u8],
    ) -> Result<Revision, Error> {
        let bound = self.bound(owner, link)?;
        let item = bound.channel.open(record)?;
        bound.offer = None;
        if expected < bound.local {
            return Err(Error::Conflict);
        }
        self.authorize_clipboard(owner, link, false, item.format() == Format::Files)?;
        let offer = Offer::from_item(&item, false)?;
        let applied = self.with_clipboard(owner, |worker, session, authorized| {
            worker.paste(session, expected, item, authorized)
        })?;
        if applied <= expected {
            self.clipboard = None;
            return Err(Error::Conflict);
        }
        let bound = self.bound(owner, link)?;
        bound.local = applied;
        bound.offer = offer;
        Ok(applied)
    }

    fn check_pending_offer(
        &mut self,
        owner: &Attachment,
        link: Link,
        outbound: bool,
    ) -> Option<OfferId> {
        // Require the exact same live ownership, directional grants, isolation
        // recheck, and clipboard revision continuity as `redeem_file`.
        self.authorize_clipboard(owner, link, outbound, true).ok()?;
        let offer_id = {
            let bound = self.bound(owner, link).ok()?;
            let offer_id = bound.channel.file_offer()?;
            if !bound.offer.as_ref().is_some_and(|o| o.outbound == outbound) {
                return None;
            }
            offer_id
        };
        let current = self
            .with_clipboard(owner, |worker, session, _| worker.revision(session).map(Ok))
            .ok()?;
        self.authorize_clipboard(owner, link, outbound, true).ok()?;
        let bound = self.bound(owner, link).ok()?;
        if current != bound.local {
            bound.offer = None;
            return None;
        }
        if bound.channel.file_offer() != Some(offer_id)
            || !bound.offer.as_ref().is_some_and(|o| o.outbound == outbound)
        {
            return None;
        }
        Some(offer_id)
    }

    /// The server resolves the authenticated, current upload offer locally
    /// after verifying live ownership, grants, isolation, and revision continuity.
    pub fn pending_upload(&mut self, owner: &Attachment, link: Link) -> Option<(OfferId, usize)> {
        let offer_id = self.check_pending_offer(owner, link, false)?;
        let bound = self.bound(owner, link).ok()?;
        let offer = bound.offer.as_ref()?;
        Some((offer_id, offer.files.iter().position(Option::is_some)?))
    }

    /// The server resolves the authenticated, current outbound download offer locally
    /// after verifying live ownership, grants, isolation, and revision continuity.
    pub fn pending_download(&mut self, owner: &Attachment, link: Link) -> Option<(OfferId, usize)> {
        let offer_id = self.check_pending_offer(owner, link, true)?;
        let bound = self.bound(owner, link).ok()?;
        let offer = bound.offer.as_ref()?;
        Some((offer_id, offer.files.iter().position(Option::is_some)?))
    }

    /// Inspect one unredeemed entry from the current offer (`outbound == true`
    /// for host-to-client downloads, `false` for client-to-host uploads) after
    /// verifying live ownership, directional grants, isolation, and clipboard
    /// revision continuity.
    pub fn pending_file_entry(
        &mut self,
        owner: &Attachment,
        link: Link,
        outbound: bool,
        index: usize,
    ) -> Option<(OfferId, FileMetadata)> {
        let offer_id = self.check_pending_offer(owner, link, outbound)?;
        let bound = self.bound(owner, link).ok()?;
        let offer = bound.offer.as_ref()?;
        let entry = (*offer.files.get(index)?).as_ref().copied()?;
        Some((offer_id, entry))
    }

    /// Redeem one entry at most once while the same offer is still current.
    /// This describes a transfer only. TransferEngine still independently
    /// authorizes the active owner and checks storage, versions and integrity.
    pub fn take_clipboard_file(
        &mut self,
        owner: &Attachment,
        link: Link,
        offer: OfferId,
        index: usize,
        destination: Destination,
    ) -> Result<TransferSpec, Error> {
        self.redeem_file(owner, link, offer, index, destination, |_, paired| {
            if paired {
                Err(work_bind::Error::Denied)
            } else {
                Ok(())
            }
        })
        .map(|(spec, _)| spec)
    }

    pub(in crate::workstation) fn redeem_file<T>(
        &mut self,
        owner: &Attachment,
        link: Link,
        offer: OfferId,
        index: usize,
        destination: Destination,
        approve: impl FnOnce(rubylight_wire::work_files::File, bool) -> Result<T, work_bind::Error>,
    ) -> Result<(TransferSpec, T), Error> {
        use rubylight_wire::work_files::{Direction, File};
        let outbound = matches!(destination, Destination::Device(_));
        self.authorize_clipboard(owner, link, outbound, true)?;
        let bound = self.bound(owner, link)?;
        if bound.channel.file_offer() != Some(offer)
            || !bound.offer.as_ref().is_some_and(|o| o.outbound == outbound)
        {
            return Err(Error::Stale);
        }
        let current =
            self.with_clipboard(owner, |worker, session, _| worker.revision(session).map(Ok))?;
        self.authorize_clipboard(owner, link, outbound, true)?;
        let bound = self.bound(owner, link)?;
        if current != bound.local {
            bound.offer = None;
            return Err(Error::Conflict);
        }
        let entry = bound
            .offer
            .as_mut()
            .and_then(|o| o.files.get_mut(index))
            .ok_or(Error::Stale)?;
        let file = entry.as_ref().ok_or(Error::Stale)?;
        let (direction, share, destination, file_version) = match destination {
            Destination::Device(id) => (
                TransferDirection::ReadFromWorkspace,
                file.share,
                id,
                file.version,
            ),
            Destination::Workspace {
                share,
                destination,
                version,
            } => (
                TransferDirection::WriteToWorkspace,
                share,
                destination,
                version,
            ),
        };
        // Preserve the offering device's source identity on uploads. The
        // engine uses the independently approved local destination version.
        let reference = File {
            direction: if outbound {
                Direction::Download
            } else {
                Direction::Upload
            },
            share: file.share.get(),
            source: file.source.get(),
            version: file.version.get(),
            destination: destination.get(),
            size: file.size,
            sha256: *file.sha256.as_bytes(),
        };
        // Verify the exact selection before consuming this one-use entry.
        // No storage handle, path or clipboard content is exposed to the peer.
        let approved = approve(reference, bound.paired)?;
        let file = entry.take().ok_or(Error::Stale)?;
        Ok((
            TransferSpec {
                direction,
                share,
                source: file.source,
                destination,
                file_version,
                total_size: file.size,
                expected_sha256: file.sha256,
            },
            approved,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        AccessPath, ClipboardBoundary, DeviceBoundary, Effects, InputBoundary, IsolationEvidence,
        LockPolicy, MediaBoundary, Permissions, PresentationId, SessionEvidence, SessionIdentity,
        child::ChildSessions,
        provider::{DeviceSession, ProviderFrame, ProviderStart, StartRequest},
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    struct DummyDesktop;
    impl ChildDesktop for DummyDesktop {
        fn connect(&mut self, _: u64) -> Result<ChildSessions, ProviderError> {
            Ok(ChildSessions {
                parent: 1,
                child: 2,
            })
        }
        fn recheck(&mut self, _: u64) -> Result<ChildSessions, ProviderError> {
            Ok(ChildSessions {
                parent: 1,
                child: 2,
            })
        }
        fn pinned_worker(&self, _: u64) -> Result<Option<SessionEvidence>, ProviderError> {
            Ok(Some(SessionEvidence {
                target: DummyWorker::identity(),
                target_active: true,
                console_session_id: 1,
                console_account: "S-1-5-21-1000".into(),
                console_active: true,
            }))
        }
        fn end(&mut self, _: u64) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    struct WorkerState {
        sample: u64,
        rev: u64,
        next_copy: Option<Item>,
        last_paste: Option<Item>,
    }

    struct DummyWorker(Rc<RefCell<WorkerState>>);

    impl DummyWorker {
        fn identity() -> SessionIdentity {
            SessionIdentity {
                provider: "test-child".into(),
                session_id: 2,
                account: "S-1-5-21-1000".into(),
                logon_id: 77,
                desktop: "WinSta0\\Default".into(),
                worker_pid: 4242,
                worker_created: 99,
            }
        }
    }

    impl ChildWorker for DummyWorker {
        fn bind(
            &mut self,
            _: &ProviderStart,
            _: ChildSessions,
            _: Option<&SessionEvidence>,
        ) -> Result<SessionEvidence, ProviderError> {
            Ok(SessionEvidence {
                target: Self::identity(),
                target_active: true,
                console_session_id: 1,
                console_account: "S-1-5-21-1000".into(),
                console_active: true,
            })
        }
        fn observe(&mut self, _: &ProviderSession) -> Result<IsolationEvidence, ProviderError> {
            let mut st = self.0.borrow_mut();
            st.sample += 1;
            Ok(IsolationEvidence {
                sample: st.sample,
                session: SessionEvidence {
                    target: Self::identity(),
                    target_active: true,
                    console_session_id: 1,
                    console_account: "S-1-5-21-1000".into(),
                    console_active: true,
                },
                media: MediaBoundary {
                    display_lease: 13,
                    audio_lease: 11,
                    display_bound: true,
                    audio_bound: true,
                },
                input: InputBoundary {
                    desktop_lease: 12,
                    targets_worker: true,
                    console_isolated: true,
                    supported: true,
                },
                clipboard: ClipboardBoundary {
                    clipboard_lease: 14,
                    isolated: true,
                },
                device: DeviceBoundary {
                    device_lease: 15,
                    isolated: true,
                },
            })
        }
        fn first_frame(
            &mut self,
            session: &ProviderSession,
            presentation: PresentationId,
        ) -> Result<ProviderFrame, ProviderError> {
            Ok(ProviderFrame {
                identity: session.identity.clone(),
                presentation,
                sequence: 1,
            })
        }
        fn apply_effects(&mut self, _: u64, _: Effects) -> Result<(), ProviderError> {
            Ok(())
        }
        fn shutdown(&mut self, _: u64) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    impl ClipboardWorker for DummyWorker {
        fn revision(&mut self, _: &ProviderSession) -> Result<Revision, ProviderError> {
            Ok(Revision::new(self.0.borrow().rev).unwrap())
        }
        fn copy(
            &mut self,
            _: &ProviderSession,
            _: Revision,
            _: Format,
            authorized: &dyn Fn() -> bool,
        ) -> Result<Result<Item, Error>, ProviderError> {
            if !authorized() {
                return Ok(Err(Error::Denied));
            }
            Ok(self
                .0
                .borrow_mut()
                .next_copy
                .take()
                .ok_or(Error::Unavailable))
        }
        fn paste(
            &mut self,
            _: &ProviderSession,
            expected: Revision,
            item: Item,
            authorized: &dyn Fn() -> bool,
        ) -> Result<Result<Revision, Error>, ProviderError> {
            if !authorized() {
                return Ok(Err(Error::Denied));
            }
            let mut st = self.0.borrow_mut();
            st.last_paste = Some(item);
            st.rev = expected.get() + 1;
            Ok(Ok(Revision::new(st.rev).unwrap()))
        }
    }

    #[test]
    fn clipboard_supports_large_text_rgba_images_and_bidirectional_file_offers() {
        let pres = PresentationId::new();
        let state = Rc::new(RefCell::new(WorkerState {
            sample: 0,
            rev: 1,
            next_copy: None,
            last_paste: None,
        }));
        let mut coord =
            Coordinator::new(ChildProvider::new(DummyDesktop, DummyWorker(state.clone())));
        let perms = Permissions {
            viewer: Some(pres),
            control: true,
            clipboard_read: true,
            clipboard_write: true,
            files_read: true,
            files_write: true,
            ..Permissions::default()
        };
        let att = coord
            .start(StartRequest {
                device: DeviceSession::new("dev-a", true, true),
                role: Role::Control,
                path: AccessPath::Lan,
                presentation: pres,
                grant: perms.clone(),
                lock_policy: LockPolicy::DisconnectOnLock,
            })
            .unwrap()
            .attachment;

        let req = Request {
            challenge: [3u8; 16],
            directions: Access {
                read: true,
                write: true,
                files_read: true,
                files_write: true,
            },
        };
        let (link, invite) = coord.bind_clipboard(&att, req).unwrap();
        let mut client = invite
            .accept(&att.workspace_token(), att.generation, req)
            .unwrap();

        // 1. Large UTF-8 text (64 KiB > old 8 KiB cap) works in both directions.
        let big_text = "A".repeat(64 * 1024);
        {
            let mut st = state.borrow_mut();
            st.next_copy = Some(Item::Text(big_text.clone()));
            st.rev = 2;
        }
        let rec = coord
            .copy_clipboard(&att, link, Revision::new(2).unwrap(), Format::Text)
            .unwrap();
        assert!(client.open(&rec).unwrap() == Item::Text(big_text.clone()));

        let paste_rec = client.seal(&Item::Text(big_text.clone())).unwrap();
        let next_rev = coord
            .paste_clipboard(&att, link, Revision::new(2).unwrap(), &paste_rec)
            .unwrap();
        assert_eq!(next_rev.get(), 3);
        assert!(state.borrow().last_paste.as_ref() == Some(&Item::Text(big_text)));

        // 2. RGBA image works in both directions.
        let make_img = || Item::Image {
            width: 64,
            height: 32,
            rgba: vec![0x7f; 64 * 32 * 4],
        };
        {
            let mut st = state.borrow_mut();
            st.next_copy = Some(make_img());
            st.rev = 4;
        }
        let rec = coord
            .copy_clipboard(&att, link, Revision::new(4).unwrap(), Format::Image)
            .unwrap();
        assert!(client.open(&rec).unwrap() == make_img());

        let paste_img = client.seal(&make_img()).unwrap();
        let next_rev = coord
            .paste_clipboard(&att, link, Revision::new(4).unwrap(), &paste_img)
            .unwrap();
        assert_eq!(next_rev.get(), 5);
        assert!(state.borrow().last_paste.as_ref() == Some(&make_img()));

        // 3. Outbound file offer (download) populates pending_download and pending_file_entry.
        let digest = [0x42u8; 32];
        let make_entry = || FileEntry {
            share: 7,
            source: 8,
            version: 9,
            size: 1234,
            sha256: digest,
            name: "notes.txt".into(),
        };
        {
            let mut st = state.borrow_mut();
            st.next_copy = Some(Item::Files(vec![make_entry()]));
            st.rev = 6;
        }
        let rec = coord
            .copy_clipboard(&att, link, Revision::new(6).unwrap(), Format::Files)
            .unwrap();
        assert!(client.open(&rec).unwrap() == Item::Files(vec![make_entry()]));
        assert!(coord.pending_upload(&att, link).is_none());
        let (dl_offer, dl_idx) = coord.pending_download(&att, link).unwrap();
        assert_eq!(dl_idx, 0);
        let (dl_offer2, meta) = coord.pending_file_entry(&att, link, true, 0).unwrap();
        assert!(dl_offer == dl_offer2);
        assert_eq!(meta.share.get(), 7);
        assert_eq!(meta.source.get(), 8);
        assert_eq!(meta.version.get(), 9);
        assert_eq!(meta.size, 1234);
        assert_eq!(*meta.sha256.as_bytes(), digest);
        // Debug redacts IDs and digests.
        let meta_dbg = format!("{meta:?}");
        assert!(!meta_dbg.contains("42424242"));
        assert!(!meta_dbg.contains("share"));
        assert!(!meta_dbg.contains("source"));

        // 4. Inbound file offer (upload) populates pending_upload and pending_file_entry.
        let ul_rec = client.seal(&Item::Files(vec![make_entry()])).unwrap();
        let next_rev = coord
            .paste_clipboard(&att, link, Revision::new(6).unwrap(), &ul_rec)
            .unwrap();
        assert_eq!(next_rev.get(), 7);
        assert!(coord.pending_download(&att, link).is_none());
        let (ul_offer, ul_idx) = coord.pending_upload(&att, link).unwrap();
        assert_eq!(ul_idx, 0);
        let (ul_offer2, ul_meta) = coord.pending_file_entry(&att, link, false, 0).unwrap();
        assert!(ul_offer == ul_offer2);
        assert_eq!(ul_meta.share.get(), 7);

        // 5. Clipboard revision drift invalidates pending metadata immediately.
        state.borrow_mut().rev = 8;
        assert!(coord.pending_upload(&att, link).is_none());
        assert!(coord.pending_file_entry(&att, link, false, 0).is_none());

        // 6. Revoking directional file grant denies pending download/upload metadata immediately.
        {
            let mut st = state.borrow_mut();
            st.next_copy = Some(Item::Files(vec![make_entry()]));
            st.rev = 9;
        }
        let _ = coord
            .copy_clipboard(&att, link, Revision::new(9).unwrap(), Format::Files)
            .unwrap();
        assert!(coord.pending_download(&att, link).is_some());
        let mut no_files_read = perms.clone();
        no_files_read.files_read = false;
        coord.grant("dev-a", no_files_read).unwrap();
        assert!(coord.pending_download(&att, link).is_none());
        assert!(coord.pending_file_entry(&att, link, true, 0).is_none());
    }
}
