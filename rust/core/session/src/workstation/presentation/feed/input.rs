//! Ordered controller input for a single verified application feed. The feed,
//! receiver and coordinator can each close the same endpoint independently.

use super::{
    ActionKind, Coordinator, CoordinatorPhase, Feed, ProviderError, Receiver, Role, WindowSource,
    WorkstationProvider,
};
use rand::{RngCore as _, rngs::OsRng};
use rubylight_wire::work_bind;
use rubylight_wire::work_input::Channel;
pub use rubylight_wire::work_input::{
    Error, Event, Invitation, PEN_BUTTON_BARREL, PEN_BUTTON_ERASER, PEN_BUTTON_MASK,
    PEN_BUTTON_TIP, PEN_FLAG_IN_RANGE, PEN_FLAG_INVERTED, PEN_FLAG_MASK, PEN_MAX_PRESSURE,
    PEN_MAX_TILT, Request,
};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
};
use zeroize::Zeroizing;

/// A worker-owned input route to the one window captured by this source.
/// Recheck identity, bounds and focus at the actual point of delivery. Refuse
/// unknown targets without using a different device, HWND or desktop. Drop
/// must clear held state at this endpoint even after focus or connection loss.
/// Never send release events to whichever window happens to have focus now.
pub trait Endpoint: Send {
    /// Query the existing endpoint without generating input. False retires
    /// the binding. A remote endpoint may return false only after the worker
    /// has confirmed release. Uncertain outcomes are errors.
    fn recheck_input(&mut self) -> Result<bool, ProviderError>;

    /// False means no event was applied. A failure is an uncertain outcome
    /// and permanently retires the route. No operation may be retried.
    fn deliver(&mut self, event: Event) -> Result<bool, ProviderError>;

    /// Synchronously release any held stylus/pen contact without disrupting
    /// unrelated keyboard or mouse state. Returns `Ok(true)` when pen state was
    /// cleared independently so the route may remain open for keyboard/mouse
    /// input, `Ok(false)` when this endpoint cannot release pen independently
    /// (causing the caller to retire the full input lease), or `Err` on an
    /// uncertain worker outcome.
    fn release_pen(&mut self) -> Result<bool, ProviderError> {
        Ok(false)
    }

    /// Confirm an explicit release. A remote endpoint must wait for its
    /// worker's acknowledgement or abandon the connection on error. Local
    /// endpoints clear their held state synchronously when dropped.
    fn close(self: Box<Self>) -> Result<(), ProviderError> {
        drop(self);
        Ok(())
    }
}

/// Opaque handle for one local transport callback. It is not a wire credential.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Link([u8; 16]);

#[cfg(test)]
impl Link {
    pub(in crate::workstation) fn stream_id(self) -> [u8; 16] {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Delivered,
    Released,
}

/// True whenever `Event::Pen` keeps native `PT_PEN` hover, tip, barrel, or
/// eraser state active so Tablet grant withdrawal clears every held pen button.
fn pen_is_active(buttons: u8, flags: u8) -> bool {
    buttons != 0 || (flags & PEN_FLAG_IN_RANGE) != 0
}

struct Binding {
    link: Link,
    channel: Channel,
    endpoint: Box<dyn Endpoint>,
    application: Option<u64>,
    pen_active: bool,
}

// Exactly three handles per binding. None may outlive the authority of the
// other two. Never hold this lock over a coordinator or provider recheck.
pub(in crate::workstation) struct Lease(Arc<Slot>);

struct Slot {
    binding: Mutex<Option<Binding>>,
    // A feed or receiver can disappear before the next coordinator call.
    // Remember failed closes even after the endpoint itself is gone.
    release_failed: AtomicBool,
}

impl Lease {
    pub(in crate::workstation) fn uncertain(&self) -> bool {
        self.0.release_failed.load(Ordering::Acquire) || self.0.binding.is_poisoned()
    }

    /// A delayed check for a retired link must never query its replacement.
    pub(in crate::workstation) fn recheck(&self, link: Link) -> Result<bool, ProviderError> {
        let mut slot = self
            .0
            .binding
            .lock()
            .map_err(|_| ProviderError::Unavailable)?;
        if self.uncertain() {
            return Err(ProviderError::Unavailable);
        }
        let Some(binding) = slot.as_mut().filter(|binding| binding.link == link) else {
            return Ok(false);
        };
        binding.endpoint.recheck_input()
    }

    pub(in crate::workstation) fn contains(&self, link: Link) -> bool {
        self.0
            .binding
            .lock()
            .is_ok_and(|slot| slot.as_ref().is_some_and(|b| b.link == link))
    }

    pub(in crate::workstation) fn pen_active(&self) -> bool {
        self.0
            .binding
            .lock()
            .is_ok_and(|slot| slot.as_ref().is_some_and(|b| b.pen_active))
    }

    /// Synchronously release held stylus/pen state without disturbing unrelated
    /// keyboard or mouse controls when the endpoint supports pen-only release.
    /// Returns `Ok(false)` when the caller must retire the entire lease instead.
    pub(in crate::workstation) fn release_pen(
        &self,
        expected: Option<Link>,
    ) -> Result<bool, ProviderError> {
        Self::release_pen_slot(&self.0, expected)
    }

    fn release_pen_slot(
        slot_arc: &Arc<Slot>,
        expected: Option<Link>,
    ) -> Result<bool, ProviderError> {
        let mut slot = slot_arc
            .binding
            .lock()
            .map_err(|_| ProviderError::Unavailable)?;
        if slot_arc.release_failed.load(Ordering::Acquire) {
            return Err(ProviderError::Unavailable);
        }
        let Some(binding) = slot.as_mut() else {
            return Ok(true);
        };
        if let Some(link) = expected
            && binding.link != link
        {
            return Ok(true);
        }
        if !binding.pen_active {
            return Ok(true);
        }
        match binding.endpoint.release_pen() {
            Ok(true) => {
                binding.pen_active = false;
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(error) => {
                slot_arc.release_failed.store(true, Ordering::Release);
                Err(error)
            }
        }
    }

    // Serialize the one worker close with every other holder. Removing the
    // binding alone is insufficient until the worker replies. No holder
    // retries a failed or possibly applied close.
    fn release(&self, expected: Option<Link>) -> Result<(), Error> {
        let mut slot = self.0.binding.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(link) = expected
            && slot.as_ref().is_none_or(|b| b.link != link)
        {
            return Err(Error::Stale);
        }
        if let Some(binding) = slot.take()
            && binding.endpoint.close().is_err()
        {
            self.0.release_failed.store(true, Ordering::Release);
        }
        if self.uncertain() {
            Err(Error::Unavailable)
        } else {
            Ok(())
        }
    }

    pub(in crate::workstation) fn close(&self, link: Link) -> Result<(), Error> {
        self.release(Some(link))
    }

    /// An owner transition must wait for the worker's release reply. Only
    /// the coordinator holds the current lease, so no stream lookup is needed.
    pub(in crate::workstation) fn retire(active: &mut Option<Self>) -> Result<(), ProviderError> {
        active.take().map_or(Ok(()), |lease| {
            lease.release(None).map_err(|_| ProviderError::Unavailable)
        })
    }

    pub(in crate::workstation) fn active(&self) -> bool {
        self.0
            .binding
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
            || self.uncertain()
    }

    pub(in crate::workstation) fn application(&self) -> Option<u64> {
        self.0
            .binding
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()?
            .application
    }

    fn same(&self, other: Option<&Lease>) -> bool {
        other.is_some_and(|other| Arc::ptr_eq(&self.0, &other.0))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.release(None);
    }
}

impl<S: WindowSource> Feed<S> {
    fn authorize_input<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        receiver: &Receiver,
        picture: u64,
    ) -> Result<(), Error> {
        let owner = &receiver.attachment;
        if owner.role != Role::Control || owner != &self.surface.publisher {
            return Err(Error::Denied);
        }
        // A later picture may already be on the way. Accept only the last
        // 128 continuous deliveries through this exact receiver, and never
        // cross a keyframe reset. A static desktop may stay idle indefinitely.
        if !Weak::ptr_eq(&receiver.source, &Arc::downgrade(&self.surface.active))
            || !self.surface.active.load(Ordering::Acquire)
            || host.owned_session() != Some(&self.surface.provider)
            || host.phase() != CoordinatorPhase::Active
            || receiver.needs_keyframe
            || receiver.continuous_from == 0
            || picture < receiver.continuous_from
            || picture > receiver.floor
            || receiver.floor != self.last_completed
            || receiver.floor - picture >= 128
        {
            return Err(Error::Stale);
        }
        self.check_approval(host).map_err(|_| Error::Denied)?;
        if self.source.as_mut().ok_or(Error::Stale)?.recheck().is_err() {
            self.retire_live(host);
            return Err(Error::Unavailable);
        }
        // The worker round trip may have raced a withdrawal. The final
        // live grant check must follow it and precede delivery.
        let action = host
            .queue(owner, ActionKind::Input)
            .map_err(|_| Error::Denied)?;
        if host.dispatch(action).map_err(|_| Error::Unavailable)? != ActionKind::Input {
            return Err(Error::Denied);
        }
        self.check_approval(host).map_err(|_| Error::Denied)
    }

    fn authorize_pen<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        receiver: &Receiver,
    ) -> Result<(), Error> {
        let action = host
            .queue(
                &receiver.attachment,
                ActionKind::Peripheral(crate::workstation::PeripheralClass::Tablet),
            )
            .map_err(|_| Error::Denied)?;
        if host.dispatch(action).map_err(|_| Error::Unavailable)?
            != ActionKind::Peripheral(crate::workstation::PeripheralClass::Tablet)
        {
            return Err(Error::Denied);
        }
        self.check_approval(host).map_err(|_| Error::Denied)
    }

    fn has_tablet_grant<P: WorkstationProvider>(
        host: &Coordinator<P>,
        receiver: &Receiver,
    ) -> bool {
        host.workstation()
            .and_then(|ws| ws.permissions(&receiver.attachment.device))
            .is_some_and(|p| p.allows_peripheral(crate::workstation::PeripheralClass::Tablet))
    }

    fn after_input<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        receiver: &Receiver,
    ) -> Result<(), Error> {
        host.recheck_isolation().map_err(|_| Error::Unavailable)?;
        self.check_approval(host).map_err(|_| Error::Denied)?;
        host.workstation()
            .ok_or(Error::Stale)?
            .validate_attachment(&receiver.attachment)
            .map_err(|_| Error::Denied)
    }

    /// The caller resolves the receiver from its authenticated media path.
    /// No identifier in the client record can select a target on the host.
    pub fn bind_input<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        receiver: &mut Receiver,
        request: Request,
    ) -> Result<(Link, Invitation), Error> {
        let token = receiver.attachment.workspace_token();
        let generation = receiver.attachment.generation;
        self.bind_input_with(host, receiver, request, |id| {
            let mut secret = Zeroizing::new([0u8; 32]);
            OsRng
                .try_fill_bytes(&mut secret[..])
                .map_err(|_| Error::Unavailable)?;
            Channel::pair(&mut secret, id, &token, generation, request)
        })
    }

    /// Called only on the controller's authenticated Work connection. The
    /// caller resolves the attachment and sends the reply on that connection.
    /// A failed write withdraws this exact route before returning.
    pub fn bind_input_tls<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        receiver: &mut Receiver,
        tls: &mut work_bind::Server,
        record: &[u8],
        send: impl FnOnce(&work_bind::Response) -> bool,
    ) -> Result<Link, Error> {
        let id = tls.connection_id();
        let binding = tls.receive(
            &receiver.attachment.workspace_token(),
            receiver.attachment.generation,
            record,
        )?;
        self.bind_input_verified(host, receiver, id, binding, send)
    }

    pub(in crate::workstation) fn bind_input_verified<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        receiver: &mut Receiver,
        connection_id: Weak<()>,
        binding: work_bind::Verified<'_>,
        send: impl FnOnce(&work_bind::Response) -> bool,
    ) -> Result<Link, Error> {
        let work_bind::Request::Input(request) = binding.request() else {
            return Err(Error::Invalid);
        };
        host.pin_controller(&receiver.attachment, connection_id)?;
        let (link, response) = self.bind_input_with(host, receiver, request, |id| {
            binding.input(id).map_err(Into::into)
        })?;
        if !send(&response) {
            self.disconnect_input(link)?;
            return Err(Error::Unavailable);
        }
        Ok(link)
    }

    fn bind_input_with<T, P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        receiver: &mut Receiver,
        request: Request,
        issue: impl FnOnce([u8; 16]) -> Result<(Channel, T), Error>,
    ) -> Result<(Link, T), Error> {
        if request.challenge == [0; 16] || request.first_picture == 0 {
            return Err(Error::Invalid);
        }
        if receiver.attachment.role != Role::Control {
            return Err(Error::Denied);
        }
        if receiver.window_key() != (request.window, request.incarnation) {
            return Err(Error::Stale);
        }
        self.authorize_input(host, receiver, request.first_picture)?;
        if [&self.input, &receiver.input, &host.window_input]
            .into_iter()
            .any(|slot| slot.as_ref().is_some_and(Lease::active))
        {
            return Err(Error::Conflict);
        }
        let mut id = [0; 16];
        OsRng
            .try_fill_bytes(&mut id)
            .map_err(|_| Error::Unavailable)?;
        let (channel, invite) = issue(id)?;
        let source = self.source.as_mut().ok_or(Error::Stale)?;
        let application = source.application_id();
        let result = source.open_input().and_then(|endpoint| {
            source.recheck()?;
            Ok(endpoint)
        });
        let Ok(endpoint) = result else {
            self.retire_live(host);
            return Err(Error::Unavailable);
        };
        self.after_input(host, receiver)?;
        let link = Link(id);
        let slot = Arc::new(Slot {
            binding: Mutex::new(Some(Binding {
                link,
                channel,
                endpoint: endpoint.ok_or(Error::Unavailable)?,
                application,
                pen_active: false,
            })),
            release_failed: AtomicBool::new(false),
        });
        self.input = Some(Lease(slot.clone()));
        receiver.input = Some(Lease(slot.clone()));
        host.window_input = Some(Lease(slot));
        Ok((link, invite))
    }

    /// Stop a cancelled negotiation or a lost input transport while video
    /// continues. A delayed callback must never close a newer input route.
    pub fn disconnect_input(&mut self, link: Link) -> Result<(), Error> {
        let lease = self.input.as_ref().ok_or(Error::Stale)?;
        if let Err(error) = lease.close(link) {
            if error == Error::Unavailable {
                self.retire();
            }
            return Err(error);
        }
        self.input = None;
        if let Some(pacing) = &mut self.pacing {
            pacing.input();
        }
        Ok(())
    }

    /// A valid binding consumes each record exactly once. A failed submission
    /// closes it synchronously, including any held keys or captured buttons.
    pub fn dispatch_input<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        receiver: &Receiver,
        link: Link,
        packet: &[u8],
    ) -> Result<Outcome, Error> {
        let lease = self.input.as_ref().ok_or(Error::Stale)?;
        if !lease.same(host.window_input.as_ref()) || !lease.same(receiver.input.as_ref()) {
            return Err(Error::Stale);
        }
        let slot = lease.0.clone();
        let decoded = {
            let mut guard = slot.binding.lock().map_err(|_| Error::Unavailable)?;
            let bound = guard
                .as_mut()
                .filter(|b| b.link == link)
                .ok_or(Error::Stale)?;
            bound.channel.open(packet)
        };
        let mut keep_lease_on_error = false;
        let result = decoded.and_then(|(picture, event)| {
            if event == Event::Release {
                self.disconnect_input(link)?;
                return Ok(Outcome::Released);
            }
            self.authorize_input(host, receiver, picture)?;
            let is_pen = matches!(event, Event::Pen { .. });
            if is_pen {
                match self.authorize_pen(host, receiver) {
                    Ok(()) => {}
                    Err(Error::Denied) => match Lease::release_pen_slot(&slot, Some(link)) {
                        Ok(true) => {
                            keep_lease_on_error = true;
                            return Err(Error::Denied);
                        }
                        Ok(false) => return Err(Error::Denied),
                        Err(_) => {
                            self.retire_live(host);
                            return Err(Error::Unavailable);
                        }
                    },
                    Err(error) => return Err(error),
                }
            }
            let source = self.source.as_mut().ok_or(Error::Stale)?;
            let delivered = slot
                .binding
                .lock()
                .map_err(|_| ProviderError::Unavailable)
                .and_then(|mut guard| {
                    let bound = guard.as_mut().ok_or(ProviderError::Unavailable)?;
                    let sent = bound.endpoint.deliver(event)?;
                    if sent && let Event::Pen { buttons, flags, .. } = event {
                        bound.pen_active = pen_is_active(buttons, flags);
                    }
                    Ok(sent)
                })
                .and_then(|sent| {
                    source.recheck()?;
                    Ok(sent)
                });
            let Ok(delivered) = delivered else {
                self.retire_live(host);
                return Err(Error::Unavailable);
            };
            self.after_input(host, receiver)?;
            if is_pen && !Self::has_tablet_grant(host, receiver) {
                match Lease::release_pen_slot(&slot, Some(link)) {
                    Ok(true) => {
                        keep_lease_on_error = true;
                        return Err(Error::Denied);
                    }
                    Ok(false) => return Err(Error::Denied),
                    Err(_) => {
                        self.retire_live(host);
                        return Err(Error::Unavailable);
                    }
                }
            }
            if !delivered {
                return Err(Error::Denied);
            }
            Ok(Outcome::Delivered)
        });
        if result == Ok(Outcome::Delivered)
            && let Some(pacing) = &mut self.pacing
        {
            pacing.input();
        }
        // Even a record rejected locally may follow a held key or button.
        // Drop cannot report a lost release acknowledgement. Close the exact
        // route explicitly and give uncertain cleanup precedence over refusal,
        // except when a Tablet-denied Event::Pen was refused cleanly without
        // leaving held pen state behind.
        if result.is_err()
            && !keep_lease_on_error
            && let Some(lease) = self.input.take()
            && lease.close(link) == Err(Error::Unavailable)
        {
            self.retire_live(host);
            return Err(Error::Unavailable);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        AccessPath, LockPolicy, PeripheralClass, Permissions, PresentationId, SessionIdentity,
        presentation::{
            Surface,
            feed::{InputTarget, Output, TargetObservation},
        },
        provider::{DeviceSession, StartRequest},
        test_provider::FakeProvider,
    };
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    struct PenState {
        delivered: Vec<Event>,
        pen_releases: usize,
        closes: usize,
        pen_down: bool,
        support_pen_release: bool,
    }

    struct TestEndpoint(Arc<Mutex<PenState>>);

    impl Endpoint for TestEndpoint {
        fn recheck_input(&mut self) -> Result<bool, ProviderError> {
            Ok(true)
        }
        fn deliver(&mut self, event: Event) -> Result<bool, ProviderError> {
            let mut st = self.0.lock().unwrap();
            if let Event::Pen { buttons, flags, .. } = event {
                st.pen_down = pen_is_active(buttons, flags);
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
            st.pen_down = false;
            st.closes += 1;
            Ok(())
        }
    }

    struct TestSource {
        state: Arc<Mutex<PenState>>,
        frames: AtomicUsize,
    }

    impl WindowSource for TestSource {
        type Image = u64;
        type Encoded = u64;

        fn recheck(&mut self) -> Result<(), ProviderError> {
            Ok(())
        }
        fn observe_target(&mut self, _: InputTarget) -> Result<TargetObservation, ProviderError> {
            Ok(TargetObservation::Matched)
        }
        fn open_input(&mut self) -> Result<Option<Box<dyn Endpoint>>, ProviderError> {
            Ok(Some(Box::new(TestEndpoint(self.state.clone()))))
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
                data: img,
                independent: true,
            })
        }
        fn poll(&mut self) -> Result<Output<Self::Encoded>, ProviderError> {
            Ok(Output::Pending)
        }
    }

    struct PenRig {
        coord: Coordinator<FakeProvider>,
        pres: PresentationId,
        feed: Feed<TestSource>,
        receiver: Receiver,
        link: Link,
        client: Channel,
        state: Arc<Mutex<PenState>>,
    }

    fn setup_feed(with_tablet: bool, support_pen_release: bool) -> PenRig {
        let pres = PresentationId::new();
        let mut perms = Permissions {
            viewer: Some(pres),
            control: true,
            ..Default::default()
        };
        if with_tablet {
            perms.allow_peripheral(PeripheralClass::Tablet);
        }
        let mut coord = Coordinator::new(
            FakeProvider::new()
                .with_identity(SessionIdentity {
                    provider: "test".into(),
                    session_id: 2,
                    account: "S-1-5-21-1000".into(),
                    logon_id: 55,
                    desktop: r"WinSta0\Default".into(),
                    worker_pid: 9001,
                    worker_created: 77,
                })
                .with_simple_leases(),
        );
        let att = coord
            .start(StartRequest {
                device: DeviceSession::new("dev-a", true, true),
                role: Role::Control,
                path: AccessPath::Lan,
                presentation: pres,
                grant: perms,
                lock_policy: LockPolicy::DisconnectOnLock,
            })
            .unwrap()
            .attachment;
        let state = Arc::new(Mutex::new(PenState {
            delivered: Vec::new(),
            pen_releases: 0,
            closes: 0,
            pen_down: false,
            support_pen_release,
        }));
        let surface = Surface::open(&mut coord, &att, pres).unwrap();
        let mut feed = Feed::new(
            surface,
            TestSource {
                state: state.clone(),
                frames: AtomicUsize::new(0),
            },
        );
        let mut receiver = feed.subscribe(&mut coord, &att).unwrap();
        feed.step(&mut coord, 5000).unwrap();
        assert!(
            feed.deliver(&mut coord, &mut receiver, |_, _, _| true)
                .unwrap()
        );
        let (window, incarnation) = receiver.window_key();
        let req = Request {
            window,
            incarnation,
            challenge: [0x33; 16],
            first_picture: 1,
        };
        let (link, invite) = feed.bind_input(&mut coord, &mut receiver, req).unwrap();
        let client = invite
            .accept(&att.workspace_token(), att.generation, req)
            .unwrap();
        PenRig {
            coord,
            pres,
            feed,
            receiver,
            link,
            client,
            state,
        }
    }

    #[test]
    fn pen_input_requires_tablet_grant_and_mid_stroke_revocation_releases_pen_immediately() {
        let pen_down = Event::Pen {
            x: 100,
            y: 120,
            pressure: 640,
            tilt_x: 15,
            tilt_y: -10,
            buttons: PEN_BUTTON_TIP,
            flags: PEN_FLAG_IN_RANGE,
        };
        let key_down = Event::Key {
            code: 0x04,
            down: true,
        };

        // 1. Controller WITHOUT PeripheralClass::Tablet is refused Event::Pen cleanly,
        // while normal keyboard input on the same route continues working.
        {
            let mut rig = setup_feed(false, true);
            let pen_pkt = rig.client.seal(1, pen_down).unwrap();
            assert_eq!(
                rig.feed
                    .dispatch_input(&mut rig.coord, &rig.receiver, rig.link, &pen_pkt),
                Err(Error::Denied)
            );
            assert!(rig.state.lock().unwrap().delivered.is_empty());
            assert_eq!(rig.state.lock().unwrap().closes, 0);

            let key_pkt = rig.client.seal(1, key_down).unwrap();
            assert_eq!(
                rig.feed
                    .dispatch_input(&mut rig.coord, &rig.receiver, rig.link, &key_pkt),
                Ok(Outcome::Delivered)
            );
            assert_eq!(rig.state.lock().unwrap().delivered.len(), 1);
        }

        // 2. Controller WITH PeripheralClass::Tablet accepts Event::Pen; mid-stroke revocation
        // releases held pen state synchronously without disrupting keyboard input when the
        // endpoint supports pen-only release.
        {
            let mut rig = setup_feed(true, true);
            let key_pkt = rig.client.seal(1, key_down).unwrap();
            assert_eq!(
                rig.feed
                    .dispatch_input(&mut rig.coord, &rig.receiver, rig.link, &key_pkt),
                Ok(Outcome::Delivered)
            );
            let pen_pkt = rig.client.seal(1, pen_down).unwrap();
            assert_eq!(
                rig.feed
                    .dispatch_input(&mut rig.coord, &rig.receiver, rig.link, &pen_pkt),
                Ok(Outcome::Delivered)
            );
            assert!(rig.state.lock().unwrap().pen_down);
            assert!(rig.coord.window_input.as_ref().unwrap().pen_active());

            // Revoke Tablet mid-stroke -> held pen state is released synchronously right now!
            let no_tablet = Permissions {
                viewer: Some(rig.pres),
                control: true,
                ..Default::default()
            };
            rig.coord.grant("dev-a", no_tablet).unwrap();
            assert!(!rig.state.lock().unwrap().pen_down);
            assert_eq!(rig.state.lock().unwrap().pen_releases, 1);
            assert_eq!(rig.state.lock().unwrap().closes, 0);
            assert!(!rig.coord.window_input.as_ref().unwrap().pen_active());

            // Subsequent pen event is refused, while keyboard release still delivers cleanly.
            let pen_drag = rig.client.seal(1, pen_down).unwrap();
            assert_eq!(
                rig.feed
                    .dispatch_input(&mut rig.coord, &rig.receiver, rig.link, &pen_drag),
                Err(Error::Denied)
            );
            let key_up = rig
                .client
                .seal(
                    1,
                    Event::Key {
                        code: 0x04,
                        down: false,
                    },
                )
                .unwrap();
            assert_eq!(
                rig.feed
                    .dispatch_input(&mut rig.coord, &rig.receiver, rig.link, &key_up),
                Ok(Outcome::Delivered)
            );
        }

        // 3. When the endpoint does NOT support isolated pen-only release, mid-stroke Tablet
        // revocation retires the entire input lease synchronously so pen never sticks.
        {
            let mut rig = setup_feed(true, false);
            let pen_pkt = rig.client.seal(1, pen_down).unwrap();
            assert_eq!(
                rig.feed
                    .dispatch_input(&mut rig.coord, &rig.receiver, rig.link, &pen_pkt),
                Ok(Outcome::Delivered)
            );
            assert!(rig.state.lock().unwrap().pen_down);

            let no_tablet = Permissions {
                viewer: Some(rig.pres),
                control: true,
                ..Default::default()
            };
            rig.coord.grant("dev-a", no_tablet).unwrap();
            assert!(!rig.state.lock().unwrap().pen_down);
            assert_eq!(rig.state.lock().unwrap().closes, 1);
            assert!(rig.coord.window_input.is_none());
        }
    }

    #[test]
    fn tablet_grant_withdrawal_releases_pen_during_hover_and_eraser_hover_and_clears_on_exit() {
        let plain_hover = Event::Pen {
            x: 110,
            y: 130,
            pressure: 0,
            tilt_x: 5,
            tilt_y: -5,
            buttons: 0,
            flags: PEN_FLAG_IN_RANGE,
        };
        let eraser_hover = Event::Pen {
            x: 115,
            y: 135,
            pressure: 200,
            tilt_x: 0,
            tilt_y: 0,
            buttons: PEN_BUTTON_ERASER,
            flags: PEN_FLAG_IN_RANGE | PEN_FLAG_INVERTED,
        };
        let pen_exit = Event::Pen {
            x: 115,
            y: 135,
            pressure: 0,
            tilt_x: 0,
            tilt_y: 0,
            buttons: 0,
            flags: 0,
        };

        // 1. Plain hover-in-range marks lease pen_active and triggers release_pen on Tablet withdrawal.
        {
            let mut rig = setup_feed(true, true);
            let pkt = rig.client.seal(1, plain_hover).unwrap();
            assert_eq!(
                rig.feed
                    .dispatch_input(&mut rig.coord, &rig.receiver, rig.link, &pkt),
                Ok(Outcome::Delivered)
            );
            assert!(rig.coord.window_input.as_ref().unwrap().pen_active());
            let no_tablet = Permissions {
                viewer: Some(rig.pres),
                control: true,
                ..Default::default()
            };
            rig.coord.grant("dev-a", no_tablet).unwrap();
            assert_eq!(rig.state.lock().unwrap().pen_releases, 1);
            assert_eq!(rig.state.lock().unwrap().closes, 0);
            assert!(!rig.coord.window_input.as_ref().unwrap().pen_active());
        }

        // 2. Eraser hover (inverted + eraser button, no tip contact) marks lease pen_active and
        // triggers release_pen on Tablet withdrawal.
        {
            let mut rig = setup_feed(true, true);
            let pkt = rig.client.seal(1, eraser_hover).unwrap();
            assert_eq!(
                rig.feed
                    .dispatch_input(&mut rig.coord, &rig.receiver, rig.link, &pkt),
                Ok(Outcome::Delivered)
            );
            assert!(rig.coord.window_input.as_ref().unwrap().pen_active());
            let no_tablet = Permissions {
                viewer: Some(rig.pres),
                control: true,
                ..Default::default()
            };
            rig.coord.grant("dev-a", no_tablet).unwrap();
            assert_eq!(rig.state.lock().unwrap().pen_releases, 1);
            assert_eq!(rig.state.lock().unwrap().closes, 0);
            assert!(!rig.coord.window_input.as_ref().unwrap().pen_active());
        }

        // 3. Exiting hover range (out-of-range + released) clears pen_active so subsequent Tablet
        // withdrawal does not need a redundant release_pen call.
        {
            let mut rig = setup_feed(true, true);
            let enter = rig.client.seal(1, eraser_hover).unwrap();
            assert_eq!(
                rig.feed
                    .dispatch_input(&mut rig.coord, &rig.receiver, rig.link, &enter),
                Ok(Outcome::Delivered)
            );
            assert!(rig.coord.window_input.as_ref().unwrap().pen_active());
            let exit = rig.client.seal(1, pen_exit).unwrap();
            assert_eq!(
                rig.feed
                    .dispatch_input(&mut rig.coord, &rig.receiver, rig.link, &exit),
                Ok(Outcome::Delivered)
            );
            assert!(!rig.coord.window_input.as_ref().unwrap().pen_active());
            let no_tablet = Permissions {
                viewer: Some(rig.pres),
                control: true,
                ..Default::default()
            };
            rig.coord.grant("dev-a", no_tablet).unwrap();
            assert_eq!(rig.state.lock().unwrap().pen_releases, 0);
            assert_eq!(rig.state.lock().unwrap().closes, 0);
        }

        // 4. Barrel and eraser buttons held without tip or in-range flag remain active
        // so Tablet withdrawal still issues release_pen.
        assert!(pen_is_active(PEN_BUTTON_BARREL, 0));
        assert!(pen_is_active(PEN_BUTTON_ERASER, 0));
        assert!(!pen_is_active(0, 0));
    }
}
