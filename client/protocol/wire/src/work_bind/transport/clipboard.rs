//! Schedule one encrypted clipboard item per direction on the existing Work
//! connection. Other services can run between pieces without acquiring any
//! authority over the unfinished copy.

use super::{Error, Live, Peer, Received, Records, Result, Route, Service, Transport, framing};
use crate::work_bind::clipboard_parts::{Incoming, Outgoing};
use crate::work_clipboard::Revision;
use std::{io, sync::Arc, time::Instant};

struct Assembly {
    parts: Incoming,
    started: Instant,
    until: Instant,
    destination: Option<Revision>,
}

struct Upload {
    parts: Outgoing,
    until: Instant,
    owner: Arc<()>,
    draining: bool,
}

/// Local ticket held by the adapter that sealed the item. A delayed flush
/// from a previous copy can't advance a replacement on the same connection.
pub struct ClipboardSend(Arc<()>);

#[derive(Default)]
pub(super) struct Copies {
    upload: Option<Upload>,
    download: Option<Assembly>,
}

impl Copies {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.download
            .as_ref()
            .map(|d| d.until)
            .into_iter()
            .chain(
                self.upload
                    .as_ref()
                    .filter(|u| u.draining || !u.parts.finished())
                    .map(|u| u.until),
            )
            .min()
    }

    pub(super) fn observe(&mut self, revision: Option<Revision>) {
        if let Some(download) = self.download.as_mut()
            && download.destination != revision
        {
            download.destination = None;
        }
    }

    pub(super) fn draining(&self) -> bool {
        self.upload.as_ref().is_some_and(|u| u.draining)
    }

    pub(super) fn retire(&mut self, service: Service) -> Result<()> {
        if service == Service::Clipboard {
            // TLS may already have emitted a prefix. Never complete the
            // remaining bytes after local withdrawal or splice in a stop.
            if self.draining() {
                return Err(Error::Unavailable);
            }
            *self = Self::default();
        }
        Ok(())
    }
}

impl<B> Live<B> {
    pub(super) fn assemble(
        &mut self,
        record: Received<Vec<u8>>,
    ) -> Result<Option<Received<Vec<u8>>>> {
        let part = record.data.starts_with(b"RWCF");
        if !part && !record.data.starts_with(b"RWCB") {
            return Ok(Some(record));
        }
        let Some(route) = self
            .routes
            .get(&Service::Clipboard)
            .filter(|r| r.matches_stream(&record.data[16..32]))
        else {
            // A crossed stop can leave old fragments in flight. Classify
            // them as superseded without allocating an assembly.
            return Ok(Some(record));
        };
        if route.interleaved() != part {
            return Err(Error::Invalid);
        }
        if !part {
            return Ok(Some(record));
        }
        let r = &mut self.records;
        r.copies.observe(record.clipboard);
        let download = r.copies.download.get_or_insert_with(|| Assembly {
            parts: Incoming::default(),
            started: record.started,
            until: record.started + r.timeout,
            destination: record.clipboard,
        });
        let peer = if r.sender == Peer::Host {
            Peer::Nightjar
        } else {
            Peer::Host
        };
        let Some(data) = download.parts.push(&record.data, peer, r.generation)? else {
            return Ok(None);
        };
        if Instant::now() >= download.until {
            return Err(Error::Unavailable);
        }
        let complete = Received {
            data,
            started: download.started,
            clipboard: download.destination,
        };
        r.copies.download = None;
        Ok(Some(complete))
    }
}

impl Records {
    #[cfg(test)]
    pub(super) fn set_upload_until(&mut self, until: Instant) {
        if let Some(upload) = self.copies.upload.as_mut() {
            upload.until = until;
        }
    }

    /// Finish TLS ciphertext that was already queued for a partly written
    /// clipboard fragment under the caller's bounded socket deadline. Never
    /// starts another fragment or completes the local ticket; a later
    /// authorized flush acknowledges completion.
    pub(super) fn finish_drain(&mut self) -> Result<()> {
        if !self.copies.draining() {
            return Ok(());
        }
        self.stream
            .write_part(&[])
            .map_err(|_| Error::Unavailable)?;
        self.copies.upload.as_mut().ok_or(Error::Stale)?.draining = false;
        Ok(())
    }

    fn flush_part(&mut self) -> Result<bool> {
        let finished = self
            .copies
            .upload
            .as_ref()
            .is_some_and(|upload| !upload.draining && upload.parts.finished());
        if finished {
            // Normal traffic finished the already-started final fragment.
            // Acknowledge the local ticket without taking another part.
            self.copies.upload = None;
            return Ok(true);
        }
        let until = self.deadline().ok_or(Error::Stale)?;
        let upload = self.copies.upload.as_mut().ok_or(Error::Stale)?;
        let mut frame = Vec::new();
        if !upload.draining {
            let bytes = upload.parts.next_part()?;
            framing::write(&mut frame, self.sender, self.generation, &bytes)
                .map_err(super::frame_error)?;
        }
        let socket = self.stream.socket();
        socket.until = until;
        socket.start_poll()?;
        // Never resubmit a partially written TLS record. A later write
        // drains the same ciphertext before taking another piece.
        let result = self.stream.write_part(&frame);
        self.stream.socket().end_poll()?;
        self.stream
            .socket()
            .remaining()
            .map_err(|_| Error::Unavailable)?;
        match result {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => upload.draining = true,
            Err(_) => return Err(Error::Unavailable),
            Ok(()) => {
                upload.draining = false;
                if upload.parts.finished() {
                    self.copies.upload = None;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

impl<B> Transport<B> {
    /// A piece is only partly written. Continue polling incoming records
    /// and retry flush after local authorization. Avoid sampling audio for
    /// a block that cannot be sent, even if the device callback is ready.
    pub fn clipboard_write_pending(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|l| l.records.copies.draining())
    }

    /// True between receipt of the first and final piece for this route.
    pub fn clipboard_pending(&self) -> bool {
        self.live
            .as_ref()
            .and_then(|l| l.records.copies.download.as_ref())
            .is_some_and(|d| d.parts.pending())
    }

    /// Check before calling into a local clipboard reader. A second copy
    /// must never consume a revision or a sequence number while busy.
    pub fn can_queue_clipboard(&mut self, route: &Route) -> Result<()> {
        self.check_deadline()?;
        if self.route(Service::Clipboard) != Some(route) {
            return Err(Error::Stale);
        }
        if !route.interleaved() {
            return Err(Error::Denied);
        }
        if self
            .live
            .as_ref()
            .is_some_and(|l| l.records.copies.upload.is_some())
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub fn queue_clipboard(&mut self, route: &Route, record: Vec<u8>) -> Result<ClipboardSend> {
        self.can_queue_clipboard(route)?;
        let r = &mut self.live.as_mut().ok_or(Error::Stale)?.records;
        if !record
            .get(16..32)
            .is_some_and(|id| route.matches_stream(id))
        {
            return Err(Error::Stale);
        }
        let parts = Outgoing::new(record, r.sender, r.generation)?;
        let owner = Arc::new(());
        r.copies.upload = Some(Upload {
            parts,
            until: Instant::now() + r.timeout,
            owner: owner.clone(),
            draining: false,
        });
        Ok(ClipboardSend(owner))
    }

    /// After rechecking the local grant, write at most one fragment. True
    /// means local completion, never evidence of remote publication.
    pub fn flush_clipboard(&mut self, route: &Route, ticket: &ClipboardSend) -> Result<bool> {
        self.check_deadline()?;
        let upload = self
            .live
            .as_ref()
            .and_then(|l| l.records.copies.upload.as_ref())
            .ok_or(Error::Stale)?;
        if self.route(Service::Clipboard) != Some(route) || !Arc::ptr_eq(&upload.owner, &ticket.0) {
            return Err(Error::Stale);
        }
        self.run(|live| live.records.flush_part())
    }
}
