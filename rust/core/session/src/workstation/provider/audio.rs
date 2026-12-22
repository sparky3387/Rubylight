//! Two independent, owner-only Work audio routes. A route is an exclusive
//! lease on a pinned child endpoint. There is no system-default audio path.

use super::{Coordinator, CoordinatorError, ProviderError, ProviderSession};
use crate::workstation::{
    ActionKind, Attachment, PeripheralClass, Phase, Role, Workstation,
    child::{ChildDesktop, ChildProvider, ChildWorker},
};
use butterpollo_media_policy::workstation::playback::PLAYBACK_VERIFY_INTERVAL;
use rand::{RngCore as _, rngs::OsRng};
use rubylight_wire::work_audio::{BLOCK_EXPIRY, Channel};
pub use rubylight_wire::work_audio::{
    Block, Direction, Error, Invitation, MAX_PLAYBACK_BLOCKS, Request,
};
use rubylight_wire::work_bind;
use std::time::Instant;
use zeroize::Zeroizing;

fn class(direction: Direction) -> PeripheralClass {
    match direction {
        Direction::Playback => PeripheralClass::Playback,
        Direction::Microphone => PeripheralClass::Microphone,
    }
}

/// Captured by callbacks at subscription time. Never look up a replacement
/// stream by device or direction when processing an old callback.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Link {
    direction: Direction,
    id: [u8; 16],
}

/// The worker must compare these leases to the live endpoint identity and
/// cancel on any change, including transient removal and reappearance.
#[derive(Clone, PartialEq, Eq)]
pub struct Route {
    session: ProviderSession,
    audio: u64,
    devices: u64,
    link: Link,
}

impl Route {
    pub fn session(&self) -> &ProviderSession {
        &self.session
    }

    pub fn leases(&self) -> (u64, u64) {
        (self.audio, self.devices)
    }

    pub fn direction(&self) -> Direction {
        self.link.direction
    }
}

/// Keep the original capture time across worker waits and transport writes.
/// Dropping a late block wipes its samples without consuming a wire sequence.
pub struct PlaybackBlock {
    pub captured: Instant,
    pub block: Block,
}

/// A dedicated child-side lease. Dropping it must stop the corresponding
/// operation, flush queued samples and release the endpoint. A worker with
/// thread-affine resources must keep them in the child and return a proxy.
/// Never re-resolve by name or fall back to another device on loss.
pub trait AudioPort: Send {
    /// Returns the original binding only while the endpoint is still pinned.
    fn recheck(&self) -> Result<&Route, ProviderError>;

    /// Take up to `limit` blocks already available, oldest first. Never wait
    /// for the batch to fill. Check the original controller immediately before
    /// reading. Return an empty batch if access ended or no block is ready.
    fn playback(
        &mut self,
        limit: usize,
        authorized: &dyn Fn() -> bool,
    ) -> Result<Vec<PlaybackBlock>, ProviderError>;

    /// Deliver only to the isolated virtual microphone. Check the live grant
    /// and sample age via the callback immediately before delivery, after
    /// any wait. On expiry or grant loss discard the block synchronously.
    /// The coordinator checks the same sticky grant after this operation.
    /// No deferred writes or retries are permitted.
    fn microphone(
        &mut self,
        block: &Block,
        started: Instant,
        authorized: &dyn Fn() -> bool,
    ) -> Result<(), ProviderError>;
}

pub trait AudioWorker: ChildWorker {
    /// None means this route is unsupported. An error means a worker or
    /// isolation failure. Opening must not deliver any samples on its own.
    fn open_audio(&mut self, route: &Route) -> Result<Option<Box<dyn AudioPort>>, ProviderError>;
}

struct Bound {
    owner: Attachment,
    route: Route,
    port: Box<dyn AudioPort>,
    channel: Channel,
}

impl Bound {
    fn verify(&self) -> Result<(), ProviderError> {
        if self.port.recheck()? != &self.route {
            return Err(ProviderError::Unavailable);
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Routes {
    playback: Option<Bound>,
    microphone: Option<Bound>,
}

impl Routes {
    fn slot(&mut self, direction: Direction) -> &mut Option<Bound> {
        match direction {
            Direction::Playback => &mut self.playback,
            Direction::Microphone => &mut self.microphone,
        }
    }

    fn get(&mut self, owner: &Attachment, link: Link) -> Result<&mut Bound, Error> {
        self.slot(link.direction)
            .as_mut()
            .filter(|b| b.owner == *owner && b.route.link == link)
            .ok_or(Error::Stale)
    }

    pub(super) fn reconcile(&mut self, live: Option<&Workstation>) {
        for slot in [&mut self.playback, &mut self.microphone] {
            if let Some(b) = slot
                && !live.is_some_and(|ws| {
                    ws.validate_attachment(&b.owner).is_ok()
                        && ws
                            .permissions(&b.owner.device)
                            .is_some_and(|p| p.allows_peripheral(class(b.route.direction())))
                })
            {
                *slot = None;
            }
        }
    }
}

impl<D: ChildDesktop, W: AudioWorker> Coordinator<ChildProvider<D, W>> {
    fn authorize_audio(&mut self, owner: &Attachment, direction: Direction) -> Result<(), Error> {
        if owner.role != Role::Control {
            return Err(Error::Denied);
        }
        let kind = ActionKind::Peripheral(class(direction));
        let queued = self.queue(owner, kind).map_err(|_| Error::Denied)?;
        if self.dispatch(queued).map_err(|_| Error::Unavailable)? != kind {
            return Err(Error::Denied);
        }
        Ok(())
    }

    /// Cheap per-batch route, attachment, grant and phase check. Full route
    /// and worker pin verification is supplied by the bounded verifier and
    /// fenced by `playback_gate`; this never runs the blocking desktop/helper
    /// observation on the 5 ms playback or microphone path.
    fn audio_allowed(&self, owner: &Attachment, link: Link) -> bool {
        if owner.role != Role::Control {
            return false;
        }
        let Some(ws) = self.policy.as_ref() else {
            return false;
        };
        if ws.phase() != Phase::Active || ws.validate_attachment(owner).is_err() {
            return false;
        }
        let bound = match link.direction {
            Direction::Playback => self.audio.playback.as_ref(),
            Direction::Microphone => self.audio.microphone.as_ref(),
        };
        bound.is_some_and(|b| {
            b.owner == *owner
                && b.route.link == link
                && ws
                    .permissions(&owner.device)
                    .is_some_and(|p| p.allows_peripheral(class(link.direction)))
        })
    }

    fn playback_allowed(&self, owner: &Attachment, link: Link) -> bool {
        link.direction == Direction::Playback && self.audio_allowed(owner, link)
    }

    fn microphone_allowed(&self, owner: &Attachment, link: Link) -> bool {
        link.direction == Direction::Microphone && self.audio_allowed(owner, link)
    }

    fn audio_still_authorized(&self, owner: &Attachment) -> bool {
        super::io_authority(
            owner.id,
            self.start_access.as_ref(),
            self.controller.as_ref(),
            self.window_input.as_ref(),
        )()
    }

    /// Bounded full-isolation verifier for an audio route. Runs only when
    /// the cheap gate expires or is invalidated, never once per block or
    /// pull. A failed verification fences first and blocks the workstation.
    fn verify_audio(&mut self, owner: &Attachment, link: Link) -> Result<(), Error> {
        if !self.audio_allowed(owner, link) {
            self.playback_gate.invalidate();
            return Err(Error::Stale);
        }
        let epoch = self.playback_gate.begin_verify();
        if let Err(error) = self.recheck_isolation() {
            self.playback_gate.invalidate();
            return Err(match error {
                CoordinatorError::Policy(_) => Error::Denied,
                _ => Error::Unavailable,
            });
        }
        if let Err(error) = self.check_live_grant() {
            self.playback_gate.invalidate();
            return Err(match error {
                CoordinatorError::Policy(_) => Error::Denied,
                _ => Error::Unavailable,
            });
        }
        if !self.audio_allowed(owner, link) {
            self.playback_gate.invalidate();
            self.audio.reconcile(self.policy.as_ref());
            return Err(Error::Stale);
        }
        if !self.playback_gate.publish(epoch, (), Instant::now()) {
            self.playback_gate.invalidate();
            return Err(Error::Unavailable);
        }
        Ok(())
    }

    /// Check the worker and the policy on both sides of each operation.
    /// No captured samples can escape on an uncertain or changed route.
    fn audio_io<T>(
        &mut self,
        owner: &Attachment,
        operation: impl FnOnce(&mut W, &mut Routes, &dyn Fn() -> bool) -> Result<T, ProviderError>,
    ) -> Result<T, Error> {
        let session = self.provider_session.as_ref().ok_or(Error::Unavailable)?;
        let authorized = super::io_authority(
            owner.id,
            self.start_access.as_ref(),
            self.controller.as_ref(),
            self.window_input.as_ref(),
        );
        let result = self.provider.checked_observed(session, |worker, pinned| {
            if pinned.is_none() || !authorized() {
                return Err(ProviderError::Unavailable);
            }
            operation(worker, &mut self.audio, &authorized)
        });
        self.finish_observed_io(result)
            .map_err(|_| Error::Unavailable)
    }

    /// The attachment comes from the authenticated stream. A local opt-in
    /// challenge is required independently for each direction.
    pub fn bind_audio(
        &mut self,
        owner: &Attachment,
        request: Request,
    ) -> Result<(Link, Invitation), Error> {
        self.bind_audio_with(owner, request, |id| {
            let mut secret = Zeroizing::new([0u8; 32]);
            OsRng
                .try_fill_bytes(&mut secret[..])
                .map_err(|_| Error::Unavailable)?;
            Channel::pair(
                &mut secret,
                id,
                &owner.workspace_token(),
                owner.generation,
                request,
            )
        })
    }

    /// Called only on the controller's authenticated Work connection. The
    /// caller resolves the attachment and sends the reply on that connection.
    /// A failed write withdraws this exact route before returning.
    pub fn bind_audio_tls(
        &mut self,
        owner: &Attachment,
        tls: &mut work_bind::Server,
        record: &[u8],
        send: impl FnOnce(&work_bind::Response) -> bool,
    ) -> Result<Link, Error> {
        let id = tls.connection_id();
        let binding = tls.receive(&owner.workspace_token(), owner.generation, record)?;
        let work_bind::Request::Audio(request) = binding.request() else {
            return Err(Error::Invalid);
        };
        self.pin_controller(owner, id)?;
        let (link, response) =
            self.bind_audio_with(owner, request, |id| binding.audio(id).map_err(Into::into))?;
        if !send(&response) {
            self.close_audio(owner, link)?;
            return Err(Error::Unavailable);
        }
        Ok(link)
    }

    fn bind_audio_with<T>(
        &mut self,
        owner: &Attachment,
        request: Request,
        issue: impl FnOnce([u8; 16]) -> Result<(Channel, T), Error>,
    ) -> Result<(Link, T), Error> {
        let direction = request.direction;
        if request.challenge == [0; 16] {
            return Err(Error::Invalid);
        }
        self.authorize_audio(owner, direction)?;
        if self.audio.slot(direction).is_some() {
            return Err(Error::Conflict);
        }
        let mut id = [0; 16];
        OsRng
            .try_fill_bytes(&mut id)
            .map_err(|_| Error::Unavailable)?;
        let (channel, invite) = issue(id)?;
        let isolation = self
            .workstation()
            .and_then(Workstation::isolation)
            .ok_or(Error::Unavailable)?;
        let link = Link { direction, id };
        let route = Route {
            session: self.owned_session().cloned().ok_or(Error::Unavailable)?,
            audio: isolation.media.audio_lease,
            devices: isolation.device.device_lease,
            link,
        };
        let port = self
            .audio_io(owner, |worker, _, _| {
                let port = worker.open_audio(&route)?;
                if let Some(port) = &port
                    && port.recheck()? != &route
                {
                    return Err(ProviderError::Unavailable);
                }
                Ok(port)
            })?
            .ok_or(Error::Unavailable)?;
        *self.audio.slot(direction) = Some(Bound {
            owner: owner.clone(),
            route,
            port,
            channel,
        });
        // The bind above already completed a full bracketed observation and
        // opened the port; publish its epoch so the first pull or microphone
        // block does not repeat the full pin checks.
        let epoch = self.playback_gate.begin_verify();
        let _ = self.playback_gate.publish(epoch, (), Instant::now());
        Ok((link, invite))
    }

    pub(in crate::workstation) fn has_audio(&mut self, owner: &Attachment, link: Link) -> bool {
        self.audio.get(owner, link).is_ok()
    }

    /// Validate both pinned ports even during silence. A fresh worker
    /// observation alone cannot detect a lost endpoint handle.
    pub(in crate::workstation) fn check_channel_isolation(
        &mut self,
    ) -> Result<(), CoordinatorError> {
        self.recheck_isolation()?;
        let mut ports = self.audio.playback.iter().chain(&self.audio.microphone);
        if let Err(error) = ports.try_for_each(Bound::verify) {
            self.block_current()?;
            return Err(CoordinatorError::Provider(error));
        }
        Ok(())
    }

    pub fn close_audio(&mut self, owner: &Attachment, link: Link) -> Result<(), Error> {
        self.audio.get(owner, link)?;
        self.playback_gate.invalidate();
        *self.audio.slot(link.direction) = None;
        Ok(())
    }

    pub fn playback(&mut self, owner: &Attachment, link: Link) -> Result<Option<Vec<u8>>, Error> {
        let Some(block) = self.read_playback(owner, link, 1)?.pop() else {
            return Ok(None);
        };
        self.seal_playback(owner, link, block)
    }

    pub(in crate::workstation) fn read_playback(
        &mut self,
        owner: &Attachment,
        link: Link,
        limit: usize,
    ) -> Result<Vec<PlaybackBlock>, Error> {
        if link.direction != Direction::Playback || !(1..=MAX_PLAYBACK_BLOCKS).contains(&limit) {
            return Err(Error::Denied);
        }
        self.audio.get(owner, link)?;
        if self.check_live_grant().is_err() {
            self.playback_gate.invalidate();
            return Err(Error::Denied);
        }
        if let Err(error) = self.reap_connections() {
            self.playback_gate.invalidate();
            return Err(match error {
                CoordinatorError::Policy(_) => Error::Denied,
                _ => Error::Unavailable,
            });
        }
        if !self.playback_allowed(owner, link) {
            self.playback_gate.invalidate();
            return Err(Error::Stale);
        }
        let now = Instant::now();
        if self.playback_gate.verify_due(now, PLAYBACK_VERIFY_INTERVAL)
            || !self.playback_gate.is_valid(now)
        {
            self.verify_audio(owner, link)?;
        }
        let session = self
            .provider_session
            .as_ref()
            .ok_or(Error::Unavailable)?
            .clone();
        if self.provider.check_playback(&session).is_err() {
            self.playback_gate.invalidate();
            return Err(Error::Unavailable);
        }
        let outcome: Result<Vec<PlaybackBlock>, ProviderError> = {
            let authorized = super::io_authority(
                owner.id,
                self.start_access.as_ref(),
                self.controller.as_ref(),
                self.window_input.as_ref(),
            );
            let gate = self.playback_gate.clone();
            let allowed = || authorized() && gate.is_valid(Instant::now());
            let stream = self.audio.get(owner, link)?;
            (|| -> Result<Vec<PlaybackBlock>, ProviderError> {
                stream.verify()?;
                let batch = stream.port.playback(limit, &allowed)?;
                let now = Instant::now();
                if batch.len() > limit
                    || batch
                        .iter()
                        .any(|b| b.block.direction() != Direction::Playback || b.captured > now)
                    || !batch.is_sorted_by_key(|b| b.captured)
                {
                    return Err(ProviderError::Unavailable);
                }
                stream.verify()?;
                Ok(batch)
            })()
        };
        let batch = match outcome {
            Ok(batch) => batch,
            Err(_) => {
                self.playback_gate.invalidate();
                let _ = self.provider_lost();
                return Err(Error::Unavailable);
            }
        };
        if let Err(error) = self.reap_connections() {
            self.playback_gate.invalidate();
            return Err(match error {
                CoordinatorError::Policy(_) => Error::Denied,
                _ => Error::Unavailable,
            });
        }
        if self.check_live_grant().is_err() {
            self.playback_gate.invalidate();
            return Err(Error::Denied);
        }
        if !self.playback_allowed(owner, link)
            || !self.audio_still_authorized(owner)
            || !self.playback_gate.is_valid(Instant::now())
        {
            self.playback_gate.invalidate();
            if self.reap_connections().is_err() {
                return Err(Error::Denied);
            }
            if self.check_live_grant().is_err() {
                return Err(Error::Denied);
            }
            let _ = self.provider_lost();
            return Err(Error::Unavailable);
        }
        Ok(batch)
    }

    pub(in crate::workstation) fn seal_playback(
        &mut self,
        owner: &Attachment,
        link: Link,
        sample: PlaybackBlock,
    ) -> Result<Option<Vec<u8>>, Error> {
        if self.check_live_grant().is_err() {
            self.playback_gate.invalidate();
            return Err(Error::Denied);
        }
        if !self.playback_allowed(owner, link) || !self.audio_still_authorized(owner) {
            self.playback_gate.invalidate();
            return Err(Error::Denied);
        }
        if !self.playback_gate.is_valid(Instant::now()) {
            // If explicitly invalidated (epoch == 0), fail closed immediately.
            // If the gate merely aged out mid-batch, re-verify before failing.
            if self.playback_gate.valid_epoch() == 0 {
                return Err(Error::Denied);
            }
            self.verify_audio(owner, link)?;
        }
        let stream = self.audio.get(owner, link)?;
        if stream.verify().is_err() {
            self.playback_gate.invalidate();
            self.provider_lost().map_err(|_| Error::Unavailable)?;
            return Err(Error::Unavailable);
        }
        if sample.captured.elapsed() >= BLOCK_EXPIRY {
            return Ok(None);
        }
        stream.channel.seal(&sample.block).map(Some)
    }

    pub fn microphone(
        &mut self,
        owner: &Attachment,
        link: Link,
        record: &[u8],
    ) -> Result<(), Error> {
        self.microphone_since(owner, link, record, Instant::now())
    }

    /// The socket adapter carries the earliest local arrival through partial
    /// reads and coalesced records. Receipt does not imply a device write.
    pub(in crate::workstation) fn microphone_since(
        &mut self,
        owner: &Attachment,
        link: Link,
        record: &[u8],
        started: Instant,
    ) -> Result<(), Error> {
        if link.direction != Direction::Microphone {
            return Err(Error::Denied);
        }
        // Authenticate before touching any worker or endpoint. Even a failed
        // delivery consumes its sequence, so there is no replay after loss.
        let block = self.audio.get(owner, link)?.channel.open(record)?;
        if self.check_live_grant().is_err() {
            self.playback_gate.invalidate();
            return Err(Error::Denied);
        }
        if let Err(error) = self.reap_connections() {
            self.playback_gate.invalidate();
            return Err(match error {
                CoordinatorError::Policy(_) => Error::Denied,
                _ => Error::Unavailable,
            });
        }
        if !self.microphone_allowed(owner, link) {
            self.playback_gate.invalidate();
            return Err(Error::Stale);
        }
        let now = Instant::now();
        if self.playback_gate.verify_due(now, PLAYBACK_VERIFY_INTERVAL)
            || !self.playback_gate.is_valid(now)
        {
            self.verify_audio(owner, link)?;
        }
        let session = self
            .provider_session
            .as_ref()
            .ok_or(Error::Unavailable)?
            .clone();
        if self.provider.check_playback(&session).is_err() {
            self.playback_gate.invalidate();
            return Err(Error::Unavailable);
        }
        let outcome: Result<(), ProviderError> = {
            let authorized = super::io_authority(
                owner.id,
                self.start_access.as_ref(),
                self.controller.as_ref(),
                self.window_input.as_ref(),
            );
            let gate = self.playback_gate.clone();
            let allowed = || authorized() && gate.is_valid(Instant::now());
            let stream = self.audio.get(owner, link)?;
            (|| -> Result<(), ProviderError> {
                stream.verify()?;
                // Consume authenticated late blocks without publishing them or
                // closing a healthy route. Waiting inside the port can also
                // exhaust the remaining budget.
                let fresh = || {
                    Instant::now()
                        .checked_duration_since(started)
                        .is_some_and(|age| age < BLOCK_EXPIRY)
                };
                if fresh() {
                    stream
                        .port
                        .microphone(&block, started, &|| allowed() && fresh())?;
                }
                stream.verify()?;
                Ok(())
            })()
        };
        if outcome.is_err() {
            self.playback_gate.invalidate();
            let _ = self.provider_lost();
            return Err(Error::Unavailable);
        }
        if let Err(error) = self.reap_connections() {
            self.playback_gate.invalidate();
            return Err(match error {
                CoordinatorError::Policy(_) => Error::Denied,
                _ => Error::Unavailable,
            });
        }
        if self.check_live_grant().is_err() {
            self.playback_gate.invalidate();
            return Err(Error::Denied);
        }
        if !self.microphone_allowed(owner, link)
            || !self.audio_still_authorized(owner)
            || !self.playback_gate.is_valid(Instant::now())
        {
            self.playback_gate.invalidate();
            if self.reap_connections().is_err() {
                return Err(Error::Denied);
            }
            if self.check_live_grant().is_err() {
                return Err(Error::Denied);
            }
            let _ = self.provider_lost();
            return Err(Error::Unavailable);
        }
        Ok(())
    }
}
