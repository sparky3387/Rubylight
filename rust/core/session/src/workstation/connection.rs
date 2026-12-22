//! Private controller loop on a previously admitted Work socket. A delayed
//! callback must present its exact route, even after a same-device rebind.
//! No component of this loop opens a listener or chooses an application.

use super::{
    Attachment, PeripheralClass,
    child::{ChildDesktop, ChildProvider},
    presentation::{
        bridge::AccessUnit,
        feed::{Feed, WindowSource, input, video::Sender},
    },
    provider::{
        Coordinator,
        audio::{self, AudioWorker},
        clipboard::{self, ClipboardWorker, Format, Revision},
    },
};
use rubylight_wire::work_bind::transport::{ClipboardSend, Delivery, ServerTransport};
pub use rubylight_wire::work_bind::{Error, Route, Service, transport::Event};

/// Outcome of polling an active controller transport when some video feeds may
/// be advancing asynchronously off the control loop.
pub enum ChannelPoll {
    Event(Event),
    DeferredInput { route: Route, record: Vec<u8> },
    DeferredInputBind,
}

enum InnerPoll<R> {
    Event(ChannelEvent<R>),
    DeferredInput { route: R, record: Vec<u8> },
    DeferredInputBind,
}

impl From<InnerPoll<Route>> for ChannelPoll {
    fn from(poll: InnerPoll<Route>) -> Self {
        match poll {
            InnerPoll::Event(event) => Self::Event(event.into()),
            InnerPoll::DeferredInput { route, record } => Self::DeferredInput { route, record },
            InnerPoll::DeferredInputBind => Self::DeferredInputBind,
        }
    }
}
use std::{
    collections::BTreeMap,
    sync::Weak,
    time::{Duration, Instant},
};

const IDLE_CHECK: Duration = Duration::from_millis(500);

// A newer local selection won the race between the metadata poll and the
// worker's locked read. No record was sealed, so the stream remains usable.
fn clipboard_copy_error(error: clipboard::Error) -> Error {
    match error {
        clipboard::Error::Conflict => Error::Conflict,
        _ => Error::Denied,
    }
}

#[derive(Clone, Copy)]
enum Link {
    Audio(audio::Link),
    Clipboard(clipboard::Link),
    Input(input::Link),
}

trait ChannelRoute: Clone + Eq {
    fn service(&self) -> Service;
}

impl ChannelRoute for Route {
    fn service(&self) -> Service {
        Route::service(self)
    }
}

enum ChannelDelivery<R> {
    Binding(Service, Vec<u8>),
    Data(R, Vec<u8>),
    Stopped(R),
    Superseded,
    Other(Vec<u8>),
}

enum ChannelEvent<R> {
    Bound(R),
    Refused(Service),
    Received(R),
    Stopped(R),
    Superseded,
    Other(Vec<u8>),
}

impl From<ChannelEvent<Route>> for Event {
    fn from(event: ChannelEvent<Route>) -> Self {
        match event {
            ChannelEvent::Bound(route) => Self::Bound(route),
            ChannelEvent::Refused(service) => Self::Refused(service),
            ChannelEvent::Received(route) => Self::Received(route),
            ChannelEvent::Stopped(route) => Self::Stopped(route),
            ChannelEvent::Superseded => Self::Superseded,
            ChannelEvent::Other(bytes) => Self::Other(bytes),
        }
    }
}

struct ChannelRecord<R> {
    data: ChannelDelivery<R>,
    started: Instant,
    clipboard: Option<Revision>,
}

trait ChannelTransport<R: ChannelRoute> {
    fn connection_id(&self) -> Weak<()>;
    fn close(&mut self);
    fn stop(&mut self, route: &R) -> Result<(), Error>;
    fn check_deadline(&mut self) -> Result<(), Error>;
    fn delivery_at(
        &mut self,
        wait: bool,
        destination: Option<Revision>,
    ) -> Result<Option<ChannelRecord<R>>, Error>;
    fn route(&self, service: Service) -> Option<&R>;
    fn respond_bind<D, W, S>(
        &mut self,
        host: &mut Coordinator<ChildProvider<D, W>>,
        owner: &Attachment,
        service: Service,
        already_bound: bool,
        targets: &mut [(&mut Sender, &mut Feed<S>)],
    ) -> Result<(Link, Option<(u64, u64)>), Error>
    where
        D: ChildDesktop,
        W: AudioWorker + ClipboardWorker,
        S: WindowSource<Encoded = AccessUnit>;
}

impl ChannelTransport<Route> for ServerTransport {
    fn connection_id(&self) -> Weak<()> {
        ServerTransport::connection_id(self)
    }

    fn close(&mut self) {
        ServerTransport::close(self);
    }

    fn stop(&mut self, route: &Route) -> Result<(), Error> {
        ServerTransport::stop(self, route)
    }

    fn check_deadline(&mut self) -> Result<(), Error> {
        ServerTransport::check_deadline(self)
    }

    fn delivery_at(
        &mut self,
        wait: bool,
        destination: Option<Revision>,
    ) -> Result<Option<ChannelRecord<Route>>, Error> {
        let Some(record) = ServerTransport::delivery_at(self, wait, destination)? else {
            return Ok(None);
        };
        let data = match record.data {
            Delivery::Binding(service, bytes) => ChannelDelivery::Binding(service, bytes),
            Delivery::Data(route, bytes) => ChannelDelivery::Data(route, bytes),
            Delivery::Stopped(route) => ChannelDelivery::Stopped(route),
            Delivery::Superseded => ChannelDelivery::Superseded,
            Delivery::Other(bytes) => ChannelDelivery::Other(bytes),
        };
        Ok(Some(ChannelRecord {
            data,
            started: record.started,
            clipboard: record.clipboard,
        }))
    }

    fn route(&self, service: Service) -> Option<&Route> {
        ServerTransport::route(self, service)
    }

    fn respond_bind<D, W, S>(
        &mut self,
        host: &mut Coordinator<ChildProvider<D, W>>,
        owner: &Attachment,
        service: Service,
        already_bound: bool,
        targets: &mut [(&mut Sender, &mut Feed<S>)],
    ) -> Result<(Link, Option<(u64, u64)>), Error>
    where
        D: ChildDesktop,
        W: AudioWorker + ClipboardWorker,
        S: WindowSource<Encoded = AccessUnit>,
    {
        let mut bound_window = None;
        let link = self.respond(|tls, bytes, send| {
            let mut reject = || -> Result<Link, Error> {
                tls.receive(&owner.workspace_token(), owner.generation, bytes)?;
                Err(Error::Denied)
            };
            if already_bound {
                return reject();
            }
            match service {
                Service::Playback | Service::Microphone => host
                    .bind_audio_tls(owner, tls, bytes, |reply| send(reply))
                    .map(Link::Audio)
                    .map_err(|_| Error::Denied),
                Service::Clipboard => host
                    .bind_clipboard_tls(owner, tls, bytes, |reply| send(reply))
                    .map(Link::Clipboard)
                    .map_err(|_| Error::Denied),
                Service::Input => {
                    let id = tls.connection_id();
                    let binding = tls.receive(&owner.workspace_token(), owner.generation, bytes)?;
                    let rubylight_wire::work_bind::Request::Input(request) = binding.request()
                    else {
                        return Err(Error::Invalid);
                    };
                    let key = (request.window, request.incarnation);
                    let Some((sender, feed)) = targets
                        .iter_mut()
                        .find(|(sender, _)| sender.window_key() == key)
                    else {
                        return Err(Error::Denied);
                    };
                    let link = sender
                        .bind_input_verified(host, feed, id, binding, |reply| send(reply))
                        .map(Link::Input)
                        .map_err(|_| Error::Denied)?;
                    bound_window = Some(key);
                    Ok(link)
                }
                Service::WebAuthn => reject(),
            }
        })?;
        Ok((link, bound_window))
    }
}

struct ChannelMember<R: ChannelRoute, T: ChannelTransport<R>> {
    owner: Attachment,
    socket: T,
    channels: BTreeMap<Service, (R, Link)>,
    checked: Instant,
    copy: Option<(ClipboardSend, Format)>,
    delegate_webauthn: bool,
    input_window: Option<(u64, u64)>,
}

impl<R: ChannelRoute, T: ChannelTransport<R>> ChannelMember<R, T> {
    fn link(&self, route: &R) -> Result<Link, Error> {
        self.channels
            .get(&route.service())
            .filter(|(r, _)| r == route)
            .map(|(_, link)| *link)
            .ok_or(Error::Stale)
    }
}

/// The video and file adapters may borrow the transport for their own
/// requests and records. Channel ownership stays with this member.
pub struct Member {
    inner: ChannelMember<Route, ServerTransport>,
}

impl Member {
    /// Resolve file offers only on this member’s active clipboard binding.
    pub fn clipboard_link(&self) -> Option<clipboard::Link> {
        match self.inner.channels.get(&Service::Clipboard)?.1 {
            Link::Clipboard(link) => Some(link),
            _ => None,
        }
    }

    /// The `(window, incarnation)` currently bound to this member's focused
    /// input channel, if any.
    pub fn input_window(&self) -> Option<(u64, u64)> {
        self.inner.input_window
    }

    pub fn transport(&mut self) -> &mut ServerTransport {
        &mut self.inner.socket
    }

    /// Return authenticated WebAuthn deliveries to the host's DVC adapter.
    /// The adapter owns the route and must consume each pending RWBN request
    /// via respond(), including refusals. Other callers still refuse by default.
    pub fn delegate_webauthn(&mut self) {
        self.inner.delegate_webauthn = self.inner.owner.role == super::Role::Control;
    }
}

impl<D: ChildDesktop, W: AudioWorker + ClipboardWorker> Coordinator<ChildProvider<D, W>> {
    pub fn open_channels(
        &mut self,
        owner: &Attachment,
        socket: ServerTransport,
    ) -> Result<Member, Error> {
        if !socket.matches(&owner.workspace_token(), owner.generation) {
            return Err(Error::Denied);
        }
        self.check_live_grant().map_err(|_| Error::Denied)?;
        self.pin_controller(owner, socket.connection_id())?;
        Ok(Member {
            inner: ChannelMember {
                owner: owner.clone(),
                socket,
                channels: BTreeMap::new(),
                checked: Instant::now(),
                copy: None,
                delegate_webauthn: false,
                input_window: None,
            },
        })
    }

    /// Retire the entire attachment on socket failure, including video and
    /// any deferred input. The provider may stay alive for a later resume.
    pub fn close_channels(&mut self, member: &mut Member) -> Result<(), Error> {
        self.close_channels_inner(&mut member.inner)
    }

    fn close_channels_inner<R: ChannelRoute, T: ChannelTransport<R>>(
        &mut self,
        member: &mut ChannelMember<R, T>,
    ) -> Result<(), Error> {
        let id = member.socket.connection_id();
        member.socket.close();
        member.channels.clear();
        member.copy = None;
        member.input_window = None;
        self.member_lost(&id)
            .map(|_| ())
            .map_err(|_| Error::Unavailable)
    }

    fn checked_io<R: ChannelRoute, T: ChannelTransport<R>, U>(
        &mut self,
        member: &mut ChannelMember<R, T>,
        result: Result<U, Error>,
    ) -> Result<U, Error> {
        if member.socket.connection_id().strong_count() == 0 {
            self.close_channels_inner(member)?;
            return Err(Error::Unavailable);
        }
        result
    }

    fn uncertain_worker_release<R: ChannelRoute, T: ChannelTransport<R>, U>(
        &mut self,
        member: &mut ChannelMember<R, T>,
    ) -> Result<U, Error> {
        // A missing acknowledgement cannot be treated as a normal stop.
        // Fence the member even if the coordinator has to retry cleanup.
        let blocked = self.provider_lost();
        self.close_channels_inner(member)?;
        blocked.map_err(|_| Error::Unavailable)?;
        Err(Error::Unavailable)
    }

    fn retire_channel<R: ChannelRoute, T: ChannelTransport<R>>(
        &mut self,
        member: &mut ChannelMember<R, T>,
        route: &R,
    ) -> Result<(), Error> {
        let link = member.link(route)?;
        member.channels.remove(&route.service());
        // A permission change may already have retired the local endpoint.
        match link {
            Link::Audio(link) => {
                let _ = self.close_audio(&member.owner, link);
            }
            Link::Clipboard(link) => {
                member.copy = None;
                let _ = self.close_clipboard(&member.owner, link);
            }
            Link::Input(link) => {
                member.input_window = None;
                if let Some(lease) = self.window_input.as_ref() {
                    let closed = lease.close(link);
                    if closed == Err(input::Error::Unavailable) || lease.uncertain() {
                        return self.uncertain_worker_release(member);
                    }
                    if !lease.active() {
                        self.window_input = None;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn stop_channel(&mut self, member: &mut Member, route: &Route) -> Result<(), Error> {
        self.stop_channel_inner(&mut member.inner, route)
    }

    fn stop_channel_inner<R: ChannelRoute, T: ChannelTransport<R>>(
        &mut self,
        member: &mut ChannelMember<R, T>,
        route: &R,
    ) -> Result<(), Error> {
        self.retire_channel(member, route)?;
        let result = member.socket.stop(route);
        self.checked_io(member, result)
    }

    fn check_member<R: ChannelRoute, T: ChannelTransport<R>>(
        &mut self,
        member: &mut ChannelMember<R, T>,
    ) -> Result<(), Error> {
        if let Err(error) = member.socket.check_deadline() {
            self.close_channels_inner(member)?;
            return Err(error);
        }
        if self
            .window_input
            .as_ref()
            .is_some_and(super::presentation::feed::input::Lease::uncertain)
        {
            return self.uncertain_worker_release(member);
        }
        if self.check_live_grant().is_err()
            || self
                .pin_controller(&member.owner, member.socket.connection_id())
                .is_err()
        {
            self.close_channels_inner(member)?;
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// Run synchronously on local device, privacy or grant notifications.
    /// A lost isolation boundary fences the whole member. A narrower grant
    /// retires only the subscriptions the coordinator withdrew.
    pub fn sync_channels(&mut self, member: &mut Member) -> Result<(), Error> {
        self.sync_channels_inner(&mut member.inner)
    }

    fn sync_channels_inner<R: ChannelRoute, T: ChannelTransport<R>>(
        &mut self,
        member: &mut ChannelMember<R, T>,
    ) -> Result<(), Error> {
        self.check_member(member)?;
        if self.check_channel_isolation().is_err() {
            self.close_channels_inner(member)?;
            return Err(Error::Unavailable);
        }
        // Focus may have changed in the child while Nightjar was idle.
        // Only a confirmed release can leave sharing and video attached.
        if let Some((route, Link::Input(link))) = member.channels.get(&Service::Input)
            && let Some(lease) = self.window_input.as_ref()
        {
            let link = *link;
            let route = route.clone();
            match lease.recheck(link) {
                Ok(true) => {
                    let tablet_allowed = self
                        .workstation()
                        .and_then(|ws| ws.permissions(&member.owner.device))
                        .is_some_and(|p| p.allows_peripheral(PeripheralClass::Tablet));
                    if lease.pen_active() && !tablet_allowed {
                        match lease.release_pen(Some(link)) {
                            Ok(true) => {}
                            Ok(false) => {
                                self.stop_channel_inner(member, &route)?;
                            }
                            Err(_) => return self.uncertain_worker_release(member),
                        }
                    }
                }
                Ok(false) => {
                    self.stop_channel_inner(member, &route)?;
                }
                Err(_) => return self.uncertain_worker_release(member),
            }
            self.check_member(member)?;
        }
        member.checked = Instant::now();
        self.reconcile_channels(member)
    }

    fn reconcile_channels<R: ChannelRoute, T: ChannelTransport<R>>(
        &mut self,
        member: &mut ChannelMember<R, T>,
    ) -> Result<(), Error> {
        let mut retired = Vec::new();
        for (route, link) in member.channels.values() {
            let present = match *link {
                Link::Audio(link) => self.has_audio(&member.owner, link),
                Link::Clipboard(link) => self.has_clipboard(&member.owner, link),
                Link::Input(link) => self.window_input.as_ref().is_some_and(|l| l.contains(link)),
            };
            if !present {
                retired.push(route.clone());
            }
        }
        for route in retired {
            self.stop_channel_inner(member, &route)?;
        }
        Ok(())
    }

    /// Immediately retire any locally bound input channel whose window has
    /// disappeared from the caller's live subscribed `targets` (or `live_keys`
    /// when a subset of feeds is currently advancing off-thread).
    fn reconcile_input_targets<
        R: ChannelRoute,
        T: ChannelTransport<R>,
        S: WindowSource<Encoded = AccessUnit>,
    >(
        &mut self,
        member: &mut ChannelMember<R, T>,
        targets: &[(&mut Sender, &mut Feed<S>)],
        live_keys: Option<&[(u64, u64)]>,
    ) -> Result<(), Error> {
        let Some(bound_key) = member.input_window else {
            return Ok(());
        };
        let still_live = match live_keys {
            Some(keys) => keys.contains(&bound_key),
            None => targets
                .iter()
                .any(|(sender, _)| sender.window_key() == bound_key),
        };
        if still_live {
            return Ok(());
        }
        if let Some((route, _)) = member.channels.get(&Service::Input) {
            let retired = route.clone();
            self.stop_channel_inner(member, &retired)?;
        } else {
            member.input_window = None;
        }
        Ok(())
    }

    fn bind_channel_inner<
        R: ChannelRoute,
        T: ChannelTransport<R>,
        S: WindowSource<Encoded = AccessUnit>,
    >(
        &mut self,
        member: &mut ChannelMember<R, T>,
        service: Service,
        targets: &mut [(&mut Sender, &mut Feed<S>)],
    ) -> Result<ChannelEvent<R>, Error> {
        let already_bound = member.channels.contains_key(&service)
            || (service == Service::Input
                && (member.input_window.is_some()
                    || self
                        .window_input
                        .as_ref()
                        .is_some_and(super::presentation::feed::input::Lease::active)));
        let bound =
            member
                .socket
                .respond_bind(self, &member.owner, service, already_bound, targets);
        match self.checked_io(member, bound) {
            Ok((link, bound_window)) => {
                self.check_member(member)?;
                let route = member.socket.route(service).ok_or(Error::Invalid)?.clone();
                if service == Service::Input {
                    member.input_window = bound_window;
                }
                member.channels.insert(service, (route.clone(), link));
                Ok(ChannelEvent::Bound(route))
            }
            Err(Error::Denied) => {
                self.check_member(member)?;
                Ok(ChannelEvent::Refused(service))
            }
            Err(error) => Err(error),
        }
    }

    fn deliver_input_inner<
        R: ChannelRoute,
        T: ChannelTransport<R>,
        S: WindowSource<Encoded = AccessUnit>,
    >(
        &mut self,
        member: &mut ChannelMember<R, T>,
        targets: &mut [(&mut Sender, &mut Feed<S>)],
        route: R,
        link: input::Link,
        record: &[u8],
    ) -> Result<Option<ChannelEvent<R>>, Error> {
        let matched = member.input_window.and_then(|key| {
            targets
                .iter_mut()
                .find(|(sender, _)| sender.window_key() == key)
        });
        let delivered =
            match matched.map(|(sender, feed)| sender.dispatch_input(self, feed, link, record)) {
                Some(Ok(input::Outcome::Delivered)) => true,
                Some(Err(input::Error::Unavailable)) => {
                    return self.uncertain_worker_release(member);
                }
                Some(Err(input::Error::Denied))
                    if self.window_input.as_ref().is_some_and(|l| l.contains(link)) =>
                {
                    // Event::Pen refused cleanly for missing/revoked Tablet grant
                    // after synchronous pen-only release; keep keyboard/mouse alive.
                    self.check_member(member)?;
                    return Ok(Some(ChannelEvent::Superseded));
                }
                _ => false,
            };
        if delivered {
            Ok(Some(ChannelEvent::Received(route)))
        } else {
            self.check_member(member)?;
            self.stop_channel_inner(member, &route)?;
            Ok(Some(ChannelEvent::Stopped(route)))
        }
    }

    /// Process one record. Only the local video selection supplies a target.
    /// The expected clipboard revision also comes from the local receiver.
    /// Poll with wait=false on idle ticks so a partial record cannot delay
    /// release. A changed destination invalidates this paste. Keep blocking
    /// I/O off the UI thread and outside shared host locks.
    pub fn serve_channels<S: WindowSource<Encoded = AccessUnit>>(
        &mut self,
        member: &mut Member,
        target: Option<(&mut Sender, &mut Feed<S>)>,
        destination: Option<Revision>,
        wait: bool,
    ) -> Result<Option<Event>, Error> {
        match target {
            Some(pair) => {
                let mut targets = [pair];
                self.serve_channels_windows(member, &mut targets, destination, wait)
            }
            None => self.serve_channels_windows::<S>(member, &mut [], destination, wait),
        }
    }

    /// Multi-window counterpart to [`Self::serve_channels`]. Resolves `RWBN`
    /// input bindings against every subscribed window in `targets` by verified
    /// `(window, incarnation)` and pins subsequent `RWIP` delivery to that
    /// exact window without allowing cross-window redirection.
    ///
    /// Enforces strict stop-before-rebind when switching input from window A to
    /// window B and immediately retires any active input route whose window is
    /// no longer present in `targets`.
    /// Return whether the member's currently pinned input window is present in
    /// `targets` (i.e., not currently advancing on a background video worker).
    pub fn input_target_ready<S: WindowSource<Encoded = AccessUnit>>(
        &self,
        member: &Member,
        targets: &[(&mut Sender, &mut Feed<S>)],
    ) -> bool {
        member
            .inner
            .input_window
            .is_some_and(|key| targets.iter().any(|(sender, _)| sender.window_key() == key))
    }

    pub fn serve_channels_windows<S: WindowSource<Encoded = AccessUnit>>(
        &mut self,
        member: &mut Member,
        targets: &mut [(&mut Sender, &mut Feed<S>)],
        destination: Option<Revision>,
        wait: bool,
    ) -> Result<Option<Event>, Error> {
        self.serve_channels_windows_inner(&mut member.inner, targets, destination, wait)
            .map(|opt| opt.map(Into::into))
    }

    /// Poll controller channels when some subscribed feeds are temporarily
    /// advancing on background worker threads. `live_keys` lists every live
    /// subscribed `(window, incarnation)` so active input routes are never
    /// falsely retired while their feed is busy encoding.
    pub fn serve_channels_windows_with_live<S: WindowSource<Encoded = AccessUnit>>(
        &mut self,
        member: &mut Member,
        targets: &mut [(&mut Sender, &mut Feed<S>)],
        live_keys: &[(u64, u64)],
        destination: Option<Revision>,
        wait: bool,
    ) -> Result<Option<ChannelPoll>, Error> {
        Ok(self
            .serve_channels_windows_poll(
                &mut member.inner,
                targets,
                Some(live_keys),
                destination,
                wait,
            )?
            .map(Into::into))
    }

    /// Complete a deferred `Service::Input` binding once all subscribed feeds
    /// are available in `targets`.
    pub fn complete_deferred_input_bind<S: WindowSource<Encoded = AccessUnit>>(
        &mut self,
        member: &mut Member,
        targets: &mut [(&mut Sender, &mut Feed<S>)],
    ) -> Result<Event, Error> {
        self.check_member(&mut member.inner)?;
        Ok(self
            .bind_channel_inner(&mut member.inner, Service::Input, targets)?
            .into())
    }

    /// Deliver one previously deferred `RWIP` packet once its pinned feed has
    /// returned from background video advance. Stale routes are ignored.
    pub fn deliver_deferred_input<S: WindowSource<Encoded = AccessUnit>>(
        &mut self,
        member: &mut Member,
        targets: &mut [(&mut Sender, &mut Feed<S>)],
        route: &Route,
        record: &[u8],
    ) -> Result<Option<Event>, Error> {
        self.check_member(&mut member.inner)?;
        let Ok(Link::Input(link)) = member.inner.link(route) else {
            return Ok(None);
        };
        Ok(self
            .deliver_input_inner(&mut member.inner, targets, route.clone(), link, record)?
            .map(Into::into))
    }

    fn serve_channels_windows_inner<
        R: ChannelRoute,
        T: ChannelTransport<R>,
        S: WindowSource<Encoded = AccessUnit>,
    >(
        &mut self,
        member: &mut ChannelMember<R, T>,
        targets: &mut [(&mut Sender, &mut Feed<S>)],
        destination: Option<Revision>,
        wait: bool,
    ) -> Result<Option<ChannelEvent<R>>, Error> {
        Ok(
            match self.serve_channels_windows_poll(member, targets, None, destination, wait)? {
                Some(InnerPoll::Event(event)) => Some(event),
                Some(InnerPoll::DeferredInput { .. } | InnerPoll::DeferredInputBind) | None => None,
            },
        )
    }

    fn serve_channels_windows_poll<
        R: ChannelRoute,
        T: ChannelTransport<R>,
        S: WindowSource<Encoded = AccessUnit>,
    >(
        &mut self,
        member: &mut ChannelMember<R, T>,
        targets: &mut [(&mut Sender, &mut Feed<S>)],
        live_keys: Option<&[(u64, u64)]>,
        destination: Option<Revision>,
        wait: bool,
    ) -> Result<Option<InnerPoll<R>>, Error> {
        if member.checked.elapsed() >= IDLE_CHECK {
            self.sync_channels_inner(member)?;
        } else {
            self.check_member(member)?;
            self.reconcile_channels(member)?;
        }
        self.reconcile_input_targets(member, targets, live_keys)?;
        let read = member.socket.delivery_at(wait, destination);
        let Some(ChannelRecord {
            data,
            started: record_started,
            clipboard: destination,
        }) = self.checked_io(member, read)?
        else {
            return Ok(None);
        };
        let event = match data {
            ChannelDelivery::Binding(Service::WebAuthn, bytes) if member.delegate_webauthn => {
                ChannelEvent::Other(bytes)
            }
            ChannelDelivery::Data(route, bytes)
                if member.delegate_webauthn && route.service() == Service::WebAuthn =>
            {
                ChannelEvent::Other(bytes)
            }
            ChannelDelivery::Stopped(route)
                if member.delegate_webauthn && route.service() == Service::WebAuthn =>
            {
                ChannelEvent::Stopped(route)
            }
            ChannelDelivery::Binding(Service::Input, _)
                if live_keys.is_some_and(|keys| targets.len() < keys.len()) =>
            {
                return Ok(Some(InnerPoll::DeferredInputBind));
            }
            ChannelDelivery::Binding(service, _) => {
                self.bind_channel_inner(member, service, targets)?
            }
            ChannelDelivery::Stopped(route) => {
                self.retire_channel(member, &route)?;
                ChannelEvent::Stopped(route)
            }
            ChannelDelivery::Data(route, record) => match member.link(&route)? {
                Link::Audio(link) => {
                    let delivered = self
                        .microphone_since(&member.owner, link, &record, record_started)
                        .is_ok();
                    if delivered {
                        ChannelEvent::Received(route)
                    } else {
                        self.check_member(member)?;
                        self.stop_channel_inner(member, &route)?;
                        ChannelEvent::Stopped(route)
                    }
                }
                Link::Clipboard(link) => {
                    let delivered = destination.is_some_and(|expected| {
                        self.paste_clipboard(&member.owner, link, expected, &record)
                            .is_ok()
                    });
                    if delivered {
                        ChannelEvent::Received(route)
                    } else {
                        self.check_member(member)?;
                        self.stop_channel_inner(member, &route)?;
                        ChannelEvent::Stopped(route)
                    }
                }
                Link::Input(link) => {
                    let target_ready = member.input_window.is_some_and(|key| {
                        targets.iter().any(|(sender, _)| sender.window_key() == key)
                    });
                    if !target_ready
                        && member
                            .input_window
                            .is_some_and(|key| live_keys.is_some_and(|keys| keys.contains(&key)))
                    {
                        return Ok(Some(InnerPoll::DeferredInput { route, record }));
                    }
                    let Some(event) =
                        self.deliver_input_inner(member, targets, route, link, &record)?
                    else {
                        return Ok(None);
                    };
                    event
                }
            },
            ChannelDelivery::Superseded => ChannelEvent::Superseded,
            ChannelDelivery::Other(bytes) => ChannelEvent::Other(bytes),
        };
        Ok(Some(InnerPoll::Event(event)))
    }

    pub fn send_playback(&mut self, member: &mut Member, route: &Route) -> Result<bool, Error> {
        let Link::Audio(link) = member.inner.link(route)? else {
            return Err(Error::Invalid);
        };
        if route.service() != Service::Playback {
            return Err(Error::Invalid);
        }
        self.check_member(&mut member.inner)?;
        // Avoid pulling time-sensitive samples while an earlier fragment
        // is blocked. The next authorized poll can collect a short burst.
        if member.inner.socket.clipboard_write_pending() {
            return Ok(false);
        }
        let batch = match self.read_playback(&member.inner.owner, link, audio::MAX_PLAYBACK_BLOCKS)
        {
            Ok(batch) => batch,
            Err(_) => {
                self.check_member(&mut member.inner)?;
                self.stop_channel(member, route)?;
                return Err(Error::Unavailable);
            }
        };
        // All blocks came from the same observed worker operation. Recheck
        // each exact port and grant, then submit the complete burst once.
        // Never reuse an earlier observation across a potentially slow send.
        let mut records = Vec::with_capacity(batch.len());
        for block in batch {
            self.check_member(&mut member.inner)?;
            let record = match self.seal_playback(&member.inner.owner, link, block) {
                Ok(Some(record)) => record,
                Ok(None) => continue,
                Err(_) => {
                    self.check_member(&mut member.inner)?;
                    self.stop_channel(member, route)?;
                    return Err(Error::Unavailable);
                }
            };
            records.push(record);
        }
        if records.is_empty() {
            return Ok(false);
        }
        self.check_member(&mut member.inner)?;
        let result = member.inner.socket.send_playback_batch(route, &records);
        self.checked_io(&mut member.inner, result)?;
        Ok(true)
    }

    /// Seal a single revision without performing socket I/O. Refuse a busy
    /// queue before entering the worker or advancing its clipboard sequence.
    pub fn queue_clipboard(
        &mut self,
        member: &mut Member,
        route: &Route,
        revision: Revision,
        format: Format,
    ) -> Result<(), Error> {
        let Link::Clipboard(link) = member.inner.link(route)? else {
            return Err(Error::Invalid);
        };
        self.check_member(&mut member.inner)?;
        let ready = member.inner.socket.can_queue_clipboard(route);
        self.checked_io(&mut member.inner, ready)?;
        let record = self.copy_clipboard(&member.inner.owner, link, revision, format);
        self.check_member(&mut member.inner)?;
        let record = record.map_err(clipboard_copy_error)?;
        let ticket = member.inner.socket.queue_clipboard(route, record);
        member.inner.copy = Some((self.checked_io(&mut member.inner, ticket)?, format));
        Ok(())
    }

    /// Drive one outbound piece after checking live isolation and access.
    /// On local withdrawal discard the rest of the copy before the stop.
    pub fn flush_clipboard(&mut self, member: &mut Member, route: &Route) -> Result<bool, Error> {
        let Link::Clipboard(link) = member.inner.link(route)? else {
            return Err(Error::Invalid);
        };
        if !route.interleaved() || member.inner.copy.is_none() {
            return Err(Error::Stale);
        }
        self.sync_channels(member)?;
        let (ticket, format) = member.inner.copy.as_ref().ok_or(Error::Stale)?;
        if self
            .authorize_clipboard(&member.inner.owner, link, true, *format == Format::Files)
            .is_err()
        {
            self.check_member(&mut member.inner)?;
            self.stop_channel(member, route)?;
            return Err(Error::Denied);
        }
        let result = member.inner.socket.flush_clipboard(route, ticket);
        let done = self.checked_io(&mut member.inner, result)?;
        if done {
            member.inner.copy = None;
        }
        Ok(done)
    }

    pub fn send_clipboard(
        &mut self,
        member: &mut Member,
        route: &Route,
        revision: Revision,
        format: Format,
    ) -> Result<(), Error> {
        let Link::Clipboard(link) = member.inner.link(route)? else {
            return Err(Error::Invalid);
        };
        if route.interleaved() {
            return Err(Error::Denied);
        }
        self.check_member(&mut member.inner)?;
        let record = self.copy_clipboard(&member.inner.owner, link, revision, format);
        self.check_member(&mut member.inner)?;
        let record = record.map_err(clipboard_copy_error)?;
        let result = member.inner.socket.send(&record);
        self.checked_io(&mut member.inner, result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        AccessPath, ClipboardBoundary, DeviceBoundary, Effects, InputBoundary, IsolationEvidence,
        LockPolicy, MediaBoundary, Permissions, PresentationId, Role, SessionEvidence,
        SessionIdentity,
        child::{ChildSessions, ChildWorker},
        presentation::{
            Surface,
            feed::{
                InputTarget, Output, StreamFormat, TargetObservation,
                input::{
                    Endpoint, Event as InputEvent, PEN_BUTTON_TIP, PEN_FLAG_IN_RANGE,
                    Request as InputRequest,
                },
                video::{self, WindowFormat},
            },
        },
        provider::{
            CoordinatorPhase, DeviceSession, ProviderError, ProviderFrame, ProviderSession,
            ProviderStart, StartRequest,
            audio::{AudioPort, Route as AudioRoute},
            clipboard::{Error as ClipboardError, Item},
        },
    };
    use rubylight_wire::work_input::{
        Channel as ClientInputChannel, Invitation as InputInvitation,
    };
    use std::{
        collections::{BTreeSet, VecDeque},
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
    };

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct MockRoute {
        service: Service,
        sequence: u64,
        stream: [u8; 16],
    }

    impl ChannelRoute for MockRoute {
        fn service(&self) -> Service {
            self.service
        }
    }

    enum WireRecord {
        BindInput(InputRequest),
        InputPacket(Vec<u8>),
        Stop(MockRoute),
    }

    struct MockTransport {
        conn: Option<Arc<()>>,
        weak: Weak<()>,
        next_seq: u64,
        routes: BTreeMap<Service, MockRoute>,
        pending_bind: Option<InputRequest>,
        last_invite: Option<InputInvitation>,
        inbound: VecDeque<WireRecord>,
        sent_stops: Vec<MockRoute>,
        refusals: usize,
    }

    impl MockTransport {
        fn new() -> Self {
            let conn = Arc::new(());
            let weak = Arc::downgrade(&conn);
            Self {
                conn: Some(conn),
                weak,
                next_seq: 1,
                routes: BTreeMap::new(),
                pending_bind: None,
                last_invite: None,
                inbound: VecDeque::new(),
                sent_stops: Vec::new(),
                refusals: 0,
            }
        }

        fn push_bind_input(&mut self, req: InputRequest) {
            self.inbound.push_back(WireRecord::BindInput(req));
        }

        fn push_input_packet(&mut self, packet: Vec<u8>) {
            self.inbound.push_back(WireRecord::InputPacket(packet));
        }

        fn push_stop(&mut self, route: MockRoute) {
            self.inbound.push_back(WireRecord::Stop(route));
        }

        fn take_invite(&mut self) -> Option<InputInvitation> {
            self.last_invite.take()
        }
    }

    impl ChannelTransport<MockRoute> for MockTransport {
        fn connection_id(&self) -> Weak<()> {
            self.weak.clone()
        }

        fn close(&mut self) {
            self.conn = None;
            self.routes.clear();
        }

        fn stop(&mut self, route: &MockRoute) -> Result<(), Error> {
            if self.conn.is_none() {
                return Err(Error::Stale);
            }
            if self.routes.get(&route.service) != Some(route) {
                return Err(Error::Stale);
            }
            self.routes.remove(&route.service);
            self.sent_stops.push(route.clone());
            Ok(())
        }

        fn check_deadline(&mut self) -> Result<(), Error> {
            if self.conn.is_none() {
                Err(Error::Stale)
            } else {
                Ok(())
            }
        }

        fn delivery_at(
            &mut self,
            _wait: bool,
            destination: Option<Revision>,
        ) -> Result<Option<ChannelRecord<MockRoute>>, Error> {
            if self.conn.is_none() {
                return Err(Error::Stale);
            }
            let Some(item) = self.inbound.pop_front() else {
                return Ok(None);
            };
            let data = match item {
                WireRecord::BindInput(req) => {
                    self.pending_bind = Some(req);
                    ChannelDelivery::Binding(Service::Input, Vec::new())
                }
                WireRecord::InputPacket(packet) => {
                    // Match active stream ID bytes[16..32] exactly like ServerTransport::classify.
                    match self.routes.get(&Service::Input) {
                        Some(route) if packet.get(16..32) == Some(&route.stream[..]) => {
                            ChannelDelivery::Data(route.clone(), packet)
                        }
                        _ => ChannelDelivery::Superseded,
                    }
                }
                WireRecord::Stop(route) => {
                    if self.routes.get(&route.service) != Some(&route) {
                        ChannelDelivery::Superseded
                    } else {
                        self.routes.remove(&route.service);
                        ChannelDelivery::Stopped(route)
                    }
                }
            };
            Ok(Some(ChannelRecord {
                data,
                started: Instant::now(),
                clipboard: destination,
            }))
        }

        fn route(&self, service: Service) -> Option<&MockRoute> {
            self.routes.get(&service)
        }

        fn respond_bind<D, W, S>(
            &mut self,
            host: &mut Coordinator<ChildProvider<D, W>>,
            owner: &Attachment,
            service: Service,
            already_bound: bool,
            targets: &mut [(&mut Sender, &mut Feed<S>)],
        ) -> Result<(Link, Option<(u64, u64)>), Error>
        where
            D: ChildDesktop,
            W: AudioWorker + ClipboardWorker,
            S: WindowSource<Encoded = AccessUnit>,
        {
            let req = self.pending_bind.take().ok_or(Error::Stale)?;
            if already_bound || service != Service::Input {
                self.refusals += 1;
                return Err(Error::Denied);
            }
            let key = (req.window, req.incarnation);
            let Some((sender, feed)) = targets
                .iter_mut()
                .find(|(sender, _)| sender.window_key() == key)
            else {
                self.refusals += 1;
                return Err(Error::Denied);
            };
            let (link, invite) = sender
                .bind_input(host, feed, req)
                .map_err(|_| Error::Denied)?;
            let _ = owner;
            let route = MockRoute {
                service: Service::Input,
                sequence: self.next_seq,
                stream: link.stream_id(),
            };
            self.next_seq += 1;
            self.routes.insert(Service::Input, route);
            self.last_invite = Some(invite);
            Ok((Link::Input(link), Some(key)))
        }
    }

    struct FakeDesktop;

    impl ChildDesktop for FakeDesktop {
        fn connect(&mut self, _generation: u64) -> Result<ChildSessions, ProviderError> {
            Ok(ChildSessions {
                parent: 1,
                child: 2,
            })
        }
        fn recheck(&mut self, _generation: u64) -> Result<ChildSessions, ProviderError> {
            Ok(ChildSessions {
                parent: 1,
                child: 2,
            })
        }
        fn pinned_worker(
            &self,
            _generation: u64,
        ) -> Result<Option<SessionEvidence>, ProviderError> {
            Ok(None)
        }
        fn end(&mut self, _generation: u64) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    struct FakeWorker {
        sample: u64,
        seq: u64,
    }

    impl FakeWorker {
        fn identity() -> SessionIdentity {
            SessionIdentity {
                provider: "test-child".into(),
                session_id: 2,
                account: "S-1-5-21-1000".into(),
                logon_id: 55,
                desktop: r"WinSta0\Default".into(),
                worker_pid: 4242,
                worker_created: 77,
            }
        }
    }

    impl ChildWorker for FakeWorker {
        fn bind(
            &mut self,
            _start: &ProviderStart,
            sessions: ChildSessions,
            _pinned: Option<&SessionEvidence>,
        ) -> Result<SessionEvidence, ProviderError> {
            Ok(SessionEvidence {
                target: Self::identity(),
                target_active: true,
                console_session_id: sessions.parent,
                console_account: "S-1-5-21-1000".into(),
                console_active: true,
            })
        }
        fn observe(&mut self, _: &ProviderSession) -> Result<IsolationEvidence, ProviderError> {
            self.sample += 1;
            Ok(IsolationEvidence {
                sample: self.sample,
                session: SessionEvidence {
                    target: Self::identity(),
                    target_active: true,
                    console_session_id: 1,
                    console_account: "S-1-5-21-1000".into(),
                    console_active: true,
                },
                media: MediaBoundary {
                    display_lease: 1,
                    audio_lease: 2,
                    display_bound: true,
                    audio_bound: true,
                },
                input: InputBoundary {
                    desktop_lease: 3,
                    targets_worker: true,
                    console_isolated: true,
                    supported: true,
                },
                clipboard: ClipboardBoundary {
                    clipboard_lease: 4,
                    isolated: true,
                },
                device: DeviceBoundary {
                    device_lease: 5,
                    isolated: true,
                },
            })
        }
        fn first_frame(
            &mut self,
            session: &ProviderSession,
            presentation: PresentationId,
        ) -> Result<ProviderFrame, ProviderError> {
            self.seq += 1;
            Ok(ProviderFrame {
                identity: session.identity.clone(),
                presentation,
                sequence: self.seq,
            })
        }
        fn apply_effects(&mut self, _: u64, _: Effects) -> Result<(), ProviderError> {
            Ok(())
        }
        fn shutdown(&mut self, _: u64) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    impl AudioWorker for FakeWorker {
        fn open_audio(
            &mut self,
            _: &AudioRoute,
        ) -> Result<Option<Box<dyn AudioPort>>, ProviderError> {
            Ok(None)
        }
    }

    impl ClipboardWorker for FakeWorker {
        fn revision(&mut self, _: &ProviderSession) -> Result<Revision, ProviderError> {
            Ok(Revision::new(1).unwrap())
        }
        fn copy(
            &mut self,
            _: &ProviderSession,
            _: Revision,
            _: Format,
            _: &dyn Fn() -> bool,
        ) -> Result<Result<Item, ClipboardError>, ProviderError> {
            Ok(Err(ClipboardError::Denied))
        }
        fn paste(
            &mut self,
            _: &ProviderSession,
            _: Revision,
            _: Item,
            _: &dyn Fn() -> bool,
        ) -> Result<Result<Revision, ClipboardError>, ProviderError> {
            Ok(Err(ClipboardError::Denied))
        }
    }

    #[derive(Default)]
    struct WindowInputState {
        delivered: Vec<InputEvent>,
        held_keys: BTreeSet<u16>,
        held_buttons: BTreeSet<u16>,
        pen_down: bool,
        pen_releases: usize,
        closes: usize,
        fail_close: bool,
        support_pen_release: bool,
    }

    struct TrackingEndpoint(Arc<Mutex<WindowInputState>>);

    impl Endpoint for TrackingEndpoint {
        fn recheck_input(&mut self) -> Result<bool, ProviderError> {
            Ok(true)
        }
        fn deliver(&mut self, event: InputEvent) -> Result<bool, ProviderError> {
            let mut st = self.0.lock().unwrap();
            match event {
                InputEvent::Key { code, down } => {
                    if down {
                        st.held_keys.insert(code);
                    } else {
                        st.held_keys.remove(&code);
                    }
                }
                InputEvent::Button { button, down, .. } => {
                    if down {
                        st.held_buttons.insert(button);
                    } else {
                        st.held_buttons.remove(&button);
                    }
                }
                InputEvent::Pen { buttons, .. } => {
                    st.pen_down = buttons != 0;
                }
                _ => {}
            }
            st.delivered.push(event);
            Ok(true)
        }
        fn release_pen(&mut self) -> Result<bool, ProviderError> {
            let mut st = self.0.lock().unwrap();
            if !st.support_pen_release {
                return Ok(false);
            }
            st.pen_down = false;
            st.pen_releases += 1;
            Ok(true)
        }
        fn close(self: Box<Self>) -> Result<(), ProviderError> {
            let mut st = self.0.lock().unwrap();
            st.closes += 1;
            if st.fail_close {
                return Err(ProviderError::Unavailable);
            }
            st.held_keys.clear();
            st.held_buttons.clear();
            st.pen_down = false;
            Ok(())
        }
    }

    struct TestVideoSource {
        state: Arc<Mutex<WindowInputState>>,
        frames: AtomicUsize,
    }

    impl WindowSource for TestVideoSource {
        type Image = u64;
        type Encoded = AccessUnit;

        fn recheck(&mut self) -> Result<(), ProviderError> {
            Ok(())
        }
        fn observe_target(&mut self, _: InputTarget) -> Result<TargetObservation, ProviderError> {
            Ok(TargetObservation::Matched)
        }
        fn open_input(&mut self) -> Result<Option<Box<dyn Endpoint>>, ProviderError> {
            Ok(Some(Box::new(TrackingEndpoint(self.state.clone()))))
        }
        fn acquire(&mut self) -> Result<Option<(Instant, Self::Image)>, ProviderError> {
            let n = self.frames.fetch_add(1, Ordering::SeqCst) as u64 + 1;
            Ok(Some((Instant::now(), n)))
        }
        fn encode(
            &mut self,
            img: Self::Image,
            _: bool,
            _: u32,
        ) -> Result<Output<Self::Encoded>, ProviderError> {
            Ok(Output::Whole {
                data: AccessUnit {
                    bytes: vec![0, 0, 0, 1, 0x65, img as u8],
                    idr: true,
                },
                independent: true,
            })
        }
        fn poll(&mut self) -> Result<Output<Self::Encoded>, ProviderError> {
            Ok(Output::Pending)
        }
    }

    struct TwoWindowRig {
        host: Coordinator<ChildProvider<FakeDesktop, FakeWorker>>,
        owner: Attachment,
        pres: PresentationId,
        member: ChannelMember<MockRoute, MockTransport>,
        feed_a: Feed<TestVideoSource>,
        sender_a: Sender,
        state_a: Arc<Mutex<WindowInputState>>,
        feed_b: Feed<TestVideoSource>,
        sender_b: Sender,
        state_b: Arc<Mutex<WindowInputState>>,
    }

    fn setup_two_windows(with_tablet: bool) -> TwoWindowRig {
        let pres = PresentationId::new();
        let mut grant = Permissions {
            viewer: Some(pres),
            control: true,
            ..Default::default()
        };
        if with_tablet {
            grant.allow_peripheral(PeripheralClass::Tablet);
        }
        let provider = ChildProvider::new(FakeDesktop, FakeWorker { sample: 0, seq: 0 });
        let mut host = Coordinator::new(provider);
        let owner = host
            .start(StartRequest {
                device: DeviceSession::new("dev-ctrl", true, true),
                role: Role::Control,
                path: AccessPath::Lan,
                presentation: pres,
                grant,
                lock_policy: LockPolicy::DisconnectOnLock,
            })
            .unwrap()
            .attachment;

        let win_fmt = WindowFormat {
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
            scale_pct: 100,
            video_width: 1280,
            video_height: 720,
            format: 1,
            colorspace: 1,
            hdr: false,
            packing: 0,
            full_range: false,
        };
        let stream_fmt = StreamFormat::new(60_000, 6000, false)
            .unwrap()
            .with_window(win_fmt)
            .unwrap();

        let state_a = Arc::new(Mutex::new(WindowInputState {
            support_pen_release: true,
            ..Default::default()
        }));
        let state_b = Arc::new(Mutex::new(WindowInputState {
            support_pen_release: true,
            ..Default::default()
        }));

        let surface_a = Surface::open(&mut host, &owner, pres).unwrap();
        let mut feed_a = Feed::paced(
            surface_a,
            TestVideoSource {
                state: state_a.clone(),
                frames: AtomicUsize::new(0),
            },
            stream_fmt,
        );
        let surface_b = Surface::open(&mut host, &owner, pres).unwrap();
        let mut feed_b = Feed::paced(
            surface_b,
            TestVideoSource {
                state: state_b.clone(),
                frames: AtomicUsize::new(0),
            },
            stream_fmt,
        );

        let video_req = video::Request {
            challenge: [0x11; 16],
            selection: 1,
            presentation: 2,
            revision: 1,
            viewer: false,
        };
        let (mut senders, _inv) = video::subscribe(
            &mut host,
            &owner,
            video_req,
            &mut [&mut feed_a, &mut feed_b],
        )
        .unwrap();
        let mut sender_b = senders.pop().unwrap();
        let mut sender_a = senders.pop().unwrap();

        // Deliver initial keyframe on both windows so picture 1 is valid for input.
        feed_a.advance(&mut host, 5000).unwrap();
        assert!(
            feed_a
                .deliver_video(&mut host, &mut sender_a, 1, |_, _, _| true)
                .unwrap()
        );
        feed_b.advance(&mut host, 5000).unwrap();
        assert!(
            feed_b
                .deliver_video(&mut host, &mut sender_b, 1, |_, _, _| true)
                .unwrap()
        );

        let socket = MockTransport::new();
        host.pin_controller(&owner, socket.connection_id()).unwrap();
        let member = ChannelMember {
            owner: owner.clone(),
            socket,
            channels: BTreeMap::new(),
            checked: Instant::now(),
            copy: None,
            delegate_webauthn: false,
            input_window: None,
        };

        TwoWindowRig {
            host,
            owner,
            pres,
            member,
            feed_a,
            sender_a,
            state_a,
            feed_b,
            sender_b,
            state_b,
        }
    }

    fn bind_req(sender: &Sender, challenge_byte: u8) -> InputRequest {
        let (window, incarnation) = sender.window_key();
        InputRequest {
            challenge: [challenge_byte; 16],
            window,
            incarnation,
            first_picture: 1,
        }
    }

    fn bind_window(rig: &mut TwoWindowRig, req: InputRequest) -> (MockRoute, ClientInputChannel) {
        rig.member.socket.push_bind_input(req);
        let ev = rig
            .host
            .serve_channels_windows_inner(
                &mut rig.member,
                &mut [
                    (&mut rig.sender_a, &mut rig.feed_a),
                    (&mut rig.sender_b, &mut rig.feed_b),
                ],
                None,
                false,
            )
            .unwrap()
            .expect("bind event");
        let ChannelEvent::Bound(route) = ev else {
            panic!("expected Bound(Input)");
        };
        let invite = rig.member.socket.take_invite().expect("issued invite");
        let client = invite
            .accept(&rig.owner.workspace_token(), rig.owner.generation, req)
            .unwrap();
        (route, client)
    }

    #[test]
    fn multi_window_a_to_b_switch_enforces_stop_before_rebind_releases_held_state_and_fences_delayed_packets()
     {
        let mut rig = setup_two_windows(true);
        let key_a = rig.sender_a.window_key();
        let key_b = rig.sender_b.window_key();
        assert_ne!(key_a, key_b);

        // Bind window A.
        let req_a = bind_req(&rig.sender_a, 0x21);
        let (route_a, mut client_a) = bind_window(&mut rig, req_a);
        assert_eq!(rig.member.input_window, Some(key_a));

        // Hold a key, a mouse button, and stylus tip pressure on window A.
        let held_events = [
            InputEvent::Key {
                code: 0x1E,
                down: true,
            },
            InputEvent::Button {
                x: 120,
                y: 80,
                button: 1,
                down: true,
            },
            InputEvent::Pen {
                x: 200,
                y: 150,
                pressure: 512,
                tilt_x: 10,
                tilt_y: -5,
                buttons: PEN_BUTTON_TIP,
                flags: PEN_FLAG_IN_RANGE,
            },
        ];
        for ev in held_events {
            let pkt = client_a.seal(1, ev).unwrap();
            rig.member.socket.push_input_packet(pkt);
            let out = rig
                .host
                .serve_channels_windows_inner(
                    &mut rig.member,
                    &mut [
                        (&mut rig.sender_a, &mut rig.feed_a),
                        (&mut rig.sender_b, &mut rig.feed_b),
                    ],
                    None,
                    false,
                )
                .unwrap()
                .expect("delivered");
            assert!(matches!(out, ChannelEvent::Received(r) if r == route_a));
        }
        {
            let st_a = rig.state_a.lock().unwrap();
            assert!(st_a.held_keys.contains(&0x1E));
            assert!(st_a.held_buttons.contains(&1));
            assert!(st_a.pen_down);
        }

        // Attempt direct rebind to window B WITHOUT stopping A first: must be refused!
        let req_b = bind_req(&rig.sender_b, 0x22);
        rig.member.socket.push_bind_input(req_b);
        let refused = rig
            .host
            .serve_channels_windows_inner(
                &mut rig.member,
                &mut [
                    (&mut rig.sender_a, &mut rig.feed_a),
                    (&mut rig.sender_b, &mut rig.feed_b),
                ],
                None,
                false,
            )
            .unwrap()
            .expect("refused");
        assert!(matches!(refused, ChannelEvent::Refused(Service::Input)));
        assert_eq!(rig.member.input_window, Some(key_a));
        assert_eq!(rig.member.socket.refusals, 1);

        // Pre-seal a delayed packet for A before stopping A.
        let delayed_for_a = client_a
            .seal(
                1,
                InputEvent::Key {
                    code: 0x20,
                    down: true,
                },
            )
            .unwrap();

        // Stop A first via RWST -> releases held key, mouse button, and pen on A synchronously.
        rig.member.socket.push_stop(route_a.clone());
        let stopped = rig
            .host
            .serve_channels_windows_inner(
                &mut rig.member,
                &mut [
                    (&mut rig.sender_a, &mut rig.feed_a),
                    (&mut rig.sender_b, &mut rig.feed_b),
                ],
                None,
                false,
            )
            .unwrap()
            .expect("stopped");
        assert!(matches!(stopped, ChannelEvent::Stopped(r) if r == route_a));
        assert_eq!(rig.member.input_window, None);
        {
            let st_a = rig.state_a.lock().unwrap();
            assert_eq!(st_a.closes, 1);
            assert!(st_a.held_keys.is_empty());
            assert!(st_a.held_buttons.is_empty());
            assert!(!st_a.pen_down);
        }

        // Now bind window B cleanly.
        let (route_b, mut client_b) = bind_window(&mut rig, req_b);
        assert_eq!(rig.member.input_window, Some(key_b));
        assert_ne!(route_a, route_b);

        // Delayed RWIP packet for A after switching to B is superseded and touches neither A nor B.
        let a_count_before = rig.state_a.lock().unwrap().delivered.len();
        rig.member.socket.push_input_packet(delayed_for_a);
        let sup = rig
            .host
            .serve_channels_windows_inner(
                &mut rig.member,
                &mut [
                    (&mut rig.sender_a, &mut rig.feed_a),
                    (&mut rig.sender_b, &mut rig.feed_b),
                ],
                None,
                false,
            )
            .unwrap()
            .expect("superseded");
        assert!(matches!(sup, ChannelEvent::Superseded));
        assert_eq!(rig.state_a.lock().unwrap().delivered.len(), a_count_before);
        assert!(rig.state_b.lock().unwrap().delivered.is_empty());

        // Delayed RWST stop for A is superseded and keeps B active.
        rig.member.socket.push_stop(route_a);
        let sup_stop = rig
            .host
            .serve_channels_windows_inner(
                &mut rig.member,
                &mut [
                    (&mut rig.sender_a, &mut rig.feed_a),
                    (&mut rig.sender_b, &mut rig.feed_b),
                ],
                None,
                false,
            )
            .unwrap()
            .expect("superseded stop");
        assert!(matches!(sup_stop, ChannelEvent::Superseded));
        assert_eq!(rig.member.input_window, Some(key_b));

        // Deliver a wheel + key event to B cleanly.
        let pkt_b = client_b
            .seal(
                1,
                InputEvent::Wheel {
                    x: 40,
                    y: 50,
                    dx: 0,
                    dy: 120,
                },
            )
            .unwrap();
        rig.member.socket.push_input_packet(pkt_b);
        let recv_b = rig
            .host
            .serve_channels_windows_inner(
                &mut rig.member,
                &mut [
                    (&mut rig.sender_a, &mut rig.feed_a),
                    (&mut rig.sender_b, &mut rig.feed_b),
                ],
                None,
                false,
            )
            .unwrap()
            .expect("recv b");
        assert!(matches!(recv_b, ChannelEvent::Received(r) if r == route_b));
        assert_eq!(rig.state_a.lock().unwrap().delivered.len(), a_count_before);
        assert_eq!(rig.state_b.lock().unwrap().delivered.len(), 1);
    }

    #[test]
    fn disappearing_selected_target_immediately_retires_input_and_allows_rebind_to_b() {
        let mut rig = setup_two_windows(true);
        let req_a = bind_req(&rig.sender_a, 0x31);
        let (route_a, mut client_a) = bind_window(&mut rig, req_a);

        // Hold a key and pen on A.
        for ev in [
            InputEvent::Key {
                code: 0x04,
                down: true,
            },
            InputEvent::Pen {
                x: 100,
                y: 100,
                pressure: 1000,
                tilt_x: 0,
                tilt_y: 0,
                buttons: PEN_BUTTON_TIP,
                flags: PEN_FLAG_IN_RANGE,
            },
        ] {
            let pkt = client_a.seal(1, ev).unwrap();
            rig.member.socket.push_input_packet(pkt);
            let _ = rig
                .host
                .serve_channels_windows_inner(
                    &mut rig.member,
                    &mut [
                        (&mut rig.sender_a, &mut rig.feed_a),
                        (&mut rig.sender_b, &mut rig.feed_b),
                    ],
                    None,
                    false,
                )
                .unwrap();
        }
        assert!(rig.state_a.lock().unwrap().pen_down);

        // Window A disappears from targets on an idle poll -> must immediately retire A and send RWST!
        let idle = rig
            .host
            .serve_channels_windows_inner(
                &mut rig.member,
                &mut [(&mut rig.sender_b, &mut rig.feed_b)],
                None,
                false,
            )
            .unwrap();
        assert!(idle.is_none());
        assert_eq!(rig.member.input_window, None);
        assert_eq!(rig.member.socket.sent_stops, vec![route_a]);
        {
            let st_a = rig.state_a.lock().unwrap();
            assert_eq!(st_a.closes, 1);
            assert!(st_a.held_keys.is_empty());
            assert!(!st_a.pen_down);
        }

        // Window B can now bind cleanly.
        let req_b = bind_req(&rig.sender_b, 0x32);
        rig.member.socket.push_bind_input(req_b);
        let bound_b = rig
            .host
            .serve_channels_windows_inner(
                &mut rig.member,
                &mut [(&mut rig.sender_b, &mut rig.feed_b)],
                None,
                false,
            )
            .unwrap()
            .expect("bound b");
        assert!(matches!(bound_b, ChannelEvent::Bound(_)));
        assert_eq!(rig.member.input_window, Some(rig.sender_b.window_key()));
    }

    #[test]
    fn failed_release_acknowledgement_on_a_blocks_coordinator_and_prevents_b_binding() {
        let mut rig = setup_two_windows(true);
        let req_a = bind_req(&rig.sender_a, 0x41);
        let (route_a, mut client_a) = bind_window(&mut rig, req_a);

        // Hold a key on A, then configure A's endpoint close() to fail its acknowledgement.
        let pkt = client_a
            .seal(
                1,
                InputEvent::Key {
                    code: 0x05,
                    down: true,
                },
            )
            .unwrap();
        rig.member.socket.push_input_packet(pkt);
        let _ = rig
            .host
            .serve_channels_windows_inner(
                &mut rig.member,
                &mut [
                    (&mut rig.sender_a, &mut rig.feed_a),
                    (&mut rig.sender_b, &mut rig.feed_b),
                ],
                None,
                false,
            )
            .unwrap();
        rig.state_a.lock().unwrap().fail_close = true;

        // Client stops A to switch to B -> close fails -> coordinator must block & close member!
        rig.member.socket.push_stop(route_a);
        let err = rig
            .host
            .serve_channels_windows_inner(
                &mut rig.member,
                &mut [
                    (&mut rig.sender_a, &mut rig.feed_a),
                    (&mut rig.sender_b, &mut rig.feed_b),
                ],
                None,
                false,
            )
            .err();
        assert_eq!(err, Some(Error::Unavailable));
        assert_eq!(rig.host.phase(), CoordinatorPhase::Blocked);
        assert_eq!(rig.member.socket.connection_id().strong_count(), 0);
        assert_eq!(rig.member.input_window, None);

        // Subsequent attempt to bind B on the member fails cleanly.
        rig.member
            .socket
            .push_bind_input(bind_req(&rig.sender_b, 0x42));
        assert!(
            rig.host
                .serve_channels_windows_inner(
                    &mut rig.member,
                    &mut [
                        (&mut rig.sender_a, &mut rig.feed_a),
                        (&mut rig.sender_b, &mut rig.feed_b),
                    ],
                    None,
                    false,
                )
                .is_err()
        );
    }

    #[test]
    fn mid_stroke_tablet_revocation_in_connection_releases_pen_without_dropping_keyboard() {
        let mut rig = setup_two_windows(true);
        let req_a = bind_req(&rig.sender_a, 0x51);
        let (route_a, mut client_a) = bind_window(&mut rig, req_a);

        // Start a pen stroke while Tablet grant is active.
        let pen_down = client_a
            .seal(
                1,
                InputEvent::Pen {
                    x: 80,
                    y: 90,
                    pressure: 800,
                    tilt_x: 5,
                    tilt_y: 5,
                    buttons: PEN_BUTTON_TIP,
                    flags: PEN_FLAG_IN_RANGE,
                },
            )
            .unwrap();
        rig.member.socket.push_input_packet(pen_down);
        let ev = rig
            .host
            .serve_channels_windows_inner(
                &mut rig.member,
                &mut [(&mut rig.sender_a, &mut rig.feed_a)],
                None,
                false,
            )
            .unwrap()
            .expect("pen delivered");
        assert!(matches!(ev, ChannelEvent::Received(r) if r == route_a));
        assert!(rig.state_a.lock().unwrap().pen_down);

        // Withdraw Tablet grant mid-stroke -> forward_for_generation releases pen immediately,
        // and sync_channels keeps the input channel open for keyboard/mouse.
        let no_tablet = Permissions {
            viewer: Some(rig.pres),
            control: true,
            ..Default::default()
        };
        rig.host.grant("dev-ctrl", no_tablet).unwrap();
        assert!(!rig.state_a.lock().unwrap().pen_down);
        assert_eq!(rig.state_a.lock().unwrap().pen_releases, 1);
        rig.host.sync_channels_inner(&mut rig.member).unwrap();
        assert_eq!(rig.member.input_window, Some(rig.sender_a.window_key()));

        // A late pen event without Tablet grant is refused cleanly (Superseded), keeping route alive.
        let late_pen = client_a
            .seal(
                1,
                InputEvent::Pen {
                    x: 82,
                    y: 92,
                    pressure: 700,
                    tilt_x: 0,
                    tilt_y: 0,
                    buttons: PEN_BUTTON_TIP,
                    flags: PEN_FLAG_IN_RANGE,
                },
            )
            .unwrap();
        rig.member.socket.push_input_packet(late_pen);
        let refused_pen = rig
            .host
            .serve_channels_windows_inner(
                &mut rig.member,
                &mut [(&mut rig.sender_a, &mut rig.feed_a)],
                None,
                false,
            )
            .unwrap()
            .expect("superseded pen");
        assert!(matches!(refused_pen, ChannelEvent::Superseded));
        assert_eq!(rig.member.input_window, Some(rig.sender_a.window_key()));

        // Keyboard input on the same channel still delivers cleanly.
        let key = client_a
            .seal(
                1,
                InputEvent::Key {
                    code: 0x06,
                    down: true,
                },
            )
            .unwrap();
        rig.member.socket.push_input_packet(key);
        let key_ev = rig
            .host
            .serve_channels_windows_inner(
                &mut rig.member,
                &mut [(&mut rig.sender_a, &mut rig.feed_a)],
                None,
                false,
            )
            .unwrap()
            .expect("key delivered");
        assert!(matches!(key_ev, ChannelEvent::Received(r) if r == route_a));
        assert!(rig.state_a.lock().unwrap().held_keys.contains(&0x06));
    }
}
