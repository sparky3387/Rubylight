//! In-process handoff from an individual Work surface to an authenticated
//! media sender. Only a fresh frame from the same live source may reach the
//! original attachment. Neither a frame number nor a window handle is a grant.

pub mod bridge;
pub mod feed;

use super::{
    Attachment, AttachmentId, PresentationFrame, PresentationId, Refusal, Role,
    provider::{Coordinator, CoordinatorError, CoordinatorPhase, WorkstationProvider},
};
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};

/// One capture lifetime. Construct a new source on resize or replacement.
/// A weak reference lets old frames and subscribers detect teardown without
/// extending the lifetime of the capture or keeping its window open.
pub struct Surface {
    active: Arc<AtomicBool>,
    publisher: Attachment,
    pub(super) provider: super::provider::ProviderSession,
    pub(super) presentation: PresentationId,
    issued: u64,
}

/// Reserved before acquiring pixels, including those encoded asynchronously.
/// A later viewer must not receive a frame captured before that viewer joined.
pub struct Capture {
    source: Weak<AtomicBool>,
    sequence: u64,
    frame: PresentationFrame,
}

/// The payload has no public accessor. Delivery checks run after encoding.
pub struct Picture<T> {
    capture: Capture,
    independent: bool,
    payload: T,
}

/// One cursor per authenticated media sender. It cannot follow a reconnect,
/// a different application, a replacement capture or a controller handoff.
pub struct Receiver {
    window_key: (u64, u64),
    input: Option<feed::input::Lease>,
    // First picture in the contiguous run delivered to this receiver.
    continuous_from: u64,
    source: Weak<AtomicBool>,
    publisher: AttachmentId,
    attachment: Attachment,
    floor: u64,
    needs_keyframe: bool,
}

fn stale() -> CoordinatorError {
    CoordinatorError::Policy(Refusal::StaleAttachment)
}

impl Surface {
    /// Only the current owner can select a source. New subscriptions also
    /// require the publisher that selected it, even if a later session uses
    /// the same presentation ID or the same worker survives a reconnect.
    pub fn open<P: WorkstationProvider>(
        host: &mut Coordinator<P>,
        publisher: &Attachment,
        presentation: PresentationId,
    ) -> Result<Self, CoordinatorError> {
        if publisher.role != Role::Control {
            return Err(CoordinatorError::Policy(Refusal::NotPermitted));
        }
        authorize(
            host,
            publisher,
            &PresentationFrame {
                presentation,
                secure_prompt: false,
            },
        )?;
        Ok(Self {
            active: Arc::new(AtomicBool::new(true)),
            publisher: publisher.clone(),
            provider: host.owned_session().ok_or_else(stale)?.clone(),
            presentation,
            issued: 0,
        })
    }

    /// Retire even queued pictures when a local target or encoder fails.
    pub fn retire(&self) {
        self.active.store(false, Ordering::Release);
    }

    pub fn begin(&mut self, secure_prompt: bool) -> Result<Capture, CoordinatorError> {
        if !self.active.load(Ordering::Acquire) {
            return Err(stale());
        }
        self.issued = self.issued.checked_add(1).ok_or_else(stale)?;
        Ok(Capture {
            source: Arc::downgrade(&self.active),
            sequence: self.issued,
            frame: PresentationFrame {
                presentation: self.presentation,
                secure_prompt,
            },
        })
    }

    pub fn subscribe<P: WorkstationProvider>(
        &self,
        host: &mut Coordinator<P>,
        attachment: &Attachment,
    ) -> Result<Receiver, CoordinatorError> {
        self.subscribe_inner(host, attachment, false)
    }

    fn subscribe_inner<P: WorkstationProvider>(
        &self,
        host: &mut Coordinator<P>,
        attachment: &Attachment,
        renewing_viewer: bool,
    ) -> Result<Receiver, CoordinatorError> {
        if !self.active.load(Ordering::Acquire) {
            return Err(stale());
        }
        authorize(
            host,
            attachment,
            &PresentationFrame {
                presentation: self.presentation,
                secure_prompt: false,
            },
        )?;
        let workstation = host.workstation().ok_or_else(stale)?;
        // A browser member may attach to its shared surface. A native viewer
        // may only renew its own existing mTLS subscription to exactly the
        // same sources, e.g. to recover a keyframe after the publisher left.
        let publisher_valid = workstation.validate_attachment(&self.publisher).is_ok();
        let shared_viewer = attachment.role == Role::Viewer
            && (renewing_viewer || attachment.device.starts_with("browser-viewer:"))
            && workstation.validate_attachment(attachment).is_ok()
            && workstation.accepts_publisher(self.publisher.id, self.presentation);
        if !publisher_valid && !shared_viewer {
            workstation
                .validate_attachment(&self.publisher)
                .map_err(CoordinatorError::Policy)?;
        }
        Ok(Receiver {
            // The version and variant bits make both halves nonzero. A new
            // subscription can never inherit the old input route.
            window_key: uuid::Uuid::new_v4().as_u64_pair(),
            input: None,
            continuous_from: 0,
            source: Arc::downgrade(&self.active),
            publisher: self.publisher.id,
            attachment: attachment.clone(),
            floor: self.issued,
            needs_keyframe: true,
        })
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.retire();
    }
}

impl Capture {
    /// `independent` comes from the actual encoded access unit, never
    /// from a request for a keyframe.
    pub fn finish<T>(self, payload: T, independent: bool) -> Picture<T> {
        Picture {
            capture: self,
            independent,
            payload,
        }
    }
}

fn authorize<P: WorkstationProvider>(
    host: &mut Coordinator<P>,
    attachment: &Attachment,
    frame: &PresentationFrame,
) -> Result<(), CoordinatorError> {
    if host.phase() != CoordinatorPhase::Active {
        return Err(stale());
    }
    host.recheck_isolation()?;
    host.workstation()
        .ok_or_else(stale)?
        .validate_presentation_frame(attachment, frame)
        .map_err(CoordinatorError::Policy)
}

impl Receiver {
    /// Opaque window ID and incarnation for this member's surface metadata.
    /// No operating system handle or transferable authority is exposed.
    pub fn window_key(&self) -> (u64, u64) {
        self.window_key
    }

    pub fn needs_keyframe(&self) -> bool {
        self.needs_keyframe
    }

    /// Perform the last grant, worker and presentation checks at the point
    /// of sending. The callback should enqueue immediately on this specific
    /// attachment's revocable media path, never on a shared desktop sender.
    pub fn deliver<P: WorkstationProvider, T>(
        &mut self,
        host: &mut Coordinator<P>,
        picture: &Picture<T>,
        send: impl FnOnce(&Attachment, u64, &T) -> bool,
    ) -> Result<bool, CoordinatorError> {
        self.deliver_checked(host, picture, || Ok(()), send)
    }

    fn deliver_checked<P: WorkstationProvider, T>(
        &mut self,
        host: &mut Coordinator<P>,
        picture: &Picture<T>,
        check_source: impl FnOnce() -> Result<(), CoordinatorError>,
        send: impl FnOnce(&Attachment, u64, &T) -> bool,
    ) -> Result<bool, CoordinatorError> {
        self.deliver_checked_unlocked(&mut { host }, picture, check_source, |_| Ok(()), send)
    }

    fn deliver_checked_unlocked<P: WorkstationProvider, L: feed::CoordinatorLock<P>, T>(
        &mut self,
        lock: &mut L,
        picture: &Picture<T>,
        check_source: impl FnOnce() -> Result<(), CoordinatorError>,
        check_reacquired: impl FnOnce(&mut Coordinator<P>) -> Result<(), CoordinatorError>,
        send: impl FnOnce(&Attachment, u64, &T) -> bool,
    ) -> Result<bool, CoordinatorError> {
        let captured = &picture.capture;
        if !Weak::ptr_eq(&self.source, &captured.source) || captured.sequence <= self.floor {
            return Err(stale());
        }
        let source = self.source.upgrade().ok_or_else(stale)?;
        if !source.load(Ordering::Acquire) {
            return Err(stale());
        }
        {
            let mut host = lock.lock().map_err(CoordinatorError::Provider)?;
            // Never send a delta referring to images a viewer was denied, or to
            // an earlier screen that the viewer joined too late to receive.
            let resume = self.needs_keyframe || captured.sequence != self.floor + 1;
            if resume {
                self.input = None;
                self.continuous_from = captured.sequence;
            }
            self.needs_keyframe = true;
            self.floor = captured.sequence;
            authorize(&mut host, &self.attachment, &captured.frame)?;
            // A shared presentation may continue while its owner is offline.
            // Even surviving viewers cannot follow the old feed through handoff.
            if !host
                .workstation()
                .is_some_and(|ws| ws.accepts_publisher(self.publisher, captured.frame.presentation))
            {
                return Err(stale());
            }
            if resume && !picture.independent {
                return Ok(false);
            }
        }
        // The window and application checks may wait on the worker. Release the
        // coordinator mutex across that blocking check, then strictly revalidate
        // grants, routes, and attachment authority on lock reentry.
        check_source()?;
        let mut host = lock.lock().map_err(CoordinatorError::Provider)?;
        host.check_live_grant()?;
        host.reap_connections()?;
        check_reacquired(&mut host)?;
        let ws = host.workstation().ok_or_else(stale)?;
        ws.validate_presentation_frame(&self.attachment, &captured.frame)
            .map_err(CoordinatorError::Policy)?;
        if !source.load(Ordering::Acquire)
            || !ws.accepts_publisher(self.publisher, captured.frame.presentation)
        {
            return Err(stale());
        }
        let sent = send(&self.attachment, captured.sequence, &picture.payload);
        if !sent {
            self.input = None;
        }
        self.needs_keyframe = !sent;
        Ok(sent)
    }
}
