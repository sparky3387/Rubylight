//! One authenticated, controller-only RWWA binding. The owner pipe is
//! nonblocking. Nothing here invokes an authenticator on the host.
use super::*;
use butterpollo_session::workstation::{
    PeripheralClass, Permissions, native::CallerGrant, webauthn::WebAuthnCoordinator,
};
use butterpollo_win_io::workstation::webauthn::{Binding, Event as Child};
use rubylight_wire::work_webauthn::{CancelReason, Channel, NTE_USER_CANCELLED, Record};

struct Active {
    bridge: Binding,
    channel: Channel,
    ceremonies: WebAuthnCoordinator,
}
pub(super) struct Keys {
    active: Option<Active>,
    current: Option<Box<dyn Fn() -> bool>>,
}

pub(super) struct Connection {
    pub member: Option<butterpollo_session::workstation::connection::Member>,
    pub keys: Keys,
}

impl Drop for Connection {
    fn drop(&mut self) {
        // A media failure can leave the TLS writer usable. Cancel before
        // dropping it. Binding::drop independently stops a lost transport.
        if let Some(member) = &mut self.member {
            let _ = self
                .keys
                .stop(member.transport(), CancelReason::Disconnected);
        }
    }
}

fn permissions<D: ChildDesktop>(live: &Live<D>, m: &Attachment) -> Option<Permissions> {
    let ws = live.workstation()?;
    ws.validate_attachment(m).ok()?;
    let p = ws.permissions(&m.device)?;
    (m.role == Role::Control
        && p.can_control(m.presentation)
        && p.allows_peripheral(PeripheralClass::SecurityKey))
    .then(|| p.clone())
}
impl Active {
    fn send(&mut self, socket: &mut ServerTransport, record: Record) -> Result<(), Error> {
        socket.send(&self.channel.seal(&record).map_err(|_| Error::Invalid)?)
    }
    fn cancel(&mut self, socket: &mut ServerTransport, reason: CancelReason) -> Result<(), Error> {
        if let Some(id) = self.ceremonies.active().map(|c| c.ceremony_id)
            && let Some(c) = self.ceremonies.cancel_by_ceremony_id(id, reason)
        {
            let _ = self.bridge.complete(c.ceremony_id, c.hresult, &[]);
            self.send(
                socket,
                Record::Cancel {
                    ceremony_id: c.ceremony_id,
                    reason,
                },
            )?;
        }
        Ok(())
    }
}
impl Keys {
    // Snapshot the controller grant before joining the workstation and
    // channel locks. Its lifetime can expire while either lock is held.
    pub(super) fn new(h: &Shared, m: &Attachment) -> Self {
        let current = super::super::services::credential(h, m)
            .filter(|grant| {
                m.role == Role::Control
                    && CallerGrant::control(grant).has_peripheral(PeripheralClass::SecurityKey)
            })
            .map(|grant| Box::new(grant.watch_grant()) as Box<dyn Fn() -> bool>);
        Self {
            active: None,
            current,
        }
    }
    pub(super) fn bind<D: ChildDesktop>(
        &mut self,
        engine: &Engine<D>,
        live: &mut Live<D>,
        m: &Attachment,
        socket: &mut ServerTransport,
    ) -> Result<(), Error> {
        let current = || self.current.as_ref().is_some_and(|check| check());
        let bridge = if self.active.is_none()
            && current()
            && permissions(live, m).is_some()
            && live.recheck_isolation().is_ok()
        {
            live.owned_session()
                .and_then(|session| engine.resources.services.security_keys(session))
        } else {
            None
        };
        let result = socket.respond(|tls, request, send| -> Result<Active, Error> {
            let binding = tls.receive(&m.workspace_token(), m.generation, request)?;
            let bridge = bridge
                .filter(|_| current() && permissions(live, m).is_some())
                .ok_or(Error::Denied)?;
            let nonce = rand::random();
            let bridge = bridge.bind(nonce).map_err(|_| Error::Denied)?;
            let (channel, reply) = binding.webauthn(nonce)?;
            if !current() || !send(&reply) {
                return Err(Error::Denied);
            }
            Ok(Active {
                bridge,
                channel,
                ceremonies: WebAuthnCoordinator::new(),
            })
        });
        match result {
            Ok(active) => self.active = Some(active),
            Err(Error::Denied) => {}
            Err(e) => return Err(e),
        }
        Ok(())
    }
    /// The peer already retired this route with RWST. There is no longer
    /// a stream for a wire Cancel. Dropping Binding immediately stops DVC.
    pub(super) fn peer_stopped(&mut self) {
        self.active = None;
    }
    pub(super) fn stop(
        &mut self,
        socket: &mut ServerTransport,
        reason: CancelReason,
    ) -> Result<(), Error> {
        if let Some(mut active) = self.active.take() {
            active.cancel(socket, reason)?;
            if let Some(route) = socket.route(Service::WebAuthn).cloned() {
                socket.stop(&route)?
            }
        }
        Ok(())
    }
    pub(super) fn poll<D: ChildDesktop>(
        &mut self,
        live: &mut Live<D>,
        m: &Attachment,
        socket: &mut ServerTransport,
    ) -> Result<(), Error> {
        let Some(active) = &mut self.active else {
            return Ok(());
        };
        if !self.current.as_ref().is_some_and(|check| check()) || permissions(live, m).is_none() {
            return self.stop(socket, CancelReason::GrantRevoked);
        }
        if active
            .ceremonies
            .active()
            .is_some_and(|c| Instant::now() >= c.deadline)
        {
            active.cancel(socket, CancelReason::Timeout)?;
        }
        match active.bridge.poll() {
            Ok(None) => {}
            Err(_) => return self.stop(socket, CancelReason::Disconnected),
            Ok(Some(Child::Cancel {
                ceremony,
                cancellation,
            })) => {
                if active
                    .ceremonies
                    .active()
                    .is_some_and(|c| c.ceremony_id == ceremony)
                    && active
                        .ceremonies
                        .cancel_by_cancellation_id(cancellation, CancelReason::UserCancelled)
                        .is_some()
                {
                    active.send(
                        socket,
                        Record::Cancel {
                            ceremony_id: ceremony,
                            reason: CancelReason::UserCancelled,
                        },
                    )?;
                }
            }
            Ok(Some(Child::Request {
                ceremony,
                cancellation,
                timeout_ms,
                rp_id,
                ctap,
            })) => {
                if live.recheck_isolation().is_err() {
                    return self.stop(socket, CancelReason::IsolationLost);
                }
                let Some(p) = permissions(live, m)
                    .filter(|_| self.current.as_ref().is_some_and(|check| check()))
                else {
                    return self.stop(socket, CancelReason::GrantRevoked);
                };
                if active
                    .ceremonies
                    .begin(
                        m,
                        &p,
                        true,
                        ceremony,
                        cancellation,
                        &rp_id,
                        Duration::from_millis(timeout_ms.into()),
                        Instant::now(),
                    )
                    .is_err()
                {
                    active
                        .bridge
                        .complete(ceremony, NTE_USER_CANCELLED, &[])
                        .map_err(|_| Error::Unavailable)?;
                } else {
                    let request = Record::request(ceremony, rp_id, timeout_ms, &ctap)
                        .map_err(|_| Error::Invalid)?;
                    active.send(socket, request)?;
                }
            }
        }
        Ok(())
    }
    pub(super) fn receive<D: ChildDesktop>(
        &mut self,
        live: &mut Live<D>,
        m: &Attachment,
        socket: &mut ServerTransport,
        bytes: &[u8],
    ) -> Result<(), Error> {
        let active = self.active.as_mut().ok_or(Error::Denied)?;
        match active.channel.open(bytes).map_err(|_| Error::Denied)? {
            Record::Version { api_version, .. } => active.send(
                socket,
                Record::version(api_version.min(3)).map_err(|_| Error::Invalid)?,
            )?,
            Record::Cancel {
                ceremony_id,
                reason,
            } => {
                if let Some(c) = active.ceremonies.cancel_by_ceremony_id(ceremony_id, reason) {
                    active
                        .bridge
                        .complete(c.ceremony_id, c.hresult, &[])
                        .map_err(|_| Error::Unavailable)?;
                }
            }
            Record::Response {
                ceremony_id,
                status,
                cbor,
            } => {
                if !active
                    .ceremonies
                    .active()
                    .is_some_and(|c| c.ceremony_id == ceremony_id)
                {
                    return Ok(());
                }
                if live.recheck_isolation().is_err() {
                    return self.stop(socket, CancelReason::IsolationLost);
                }
                let Some(p) = permissions(live, m)
                    .filter(|_| self.current.as_ref().is_some_and(|check| check()))
                else {
                    return self.stop(socket, CancelReason::GrantRevoked);
                };
                if active
                    .ceremonies
                    .accept_response(m, &p, true, ceremony_id, Instant::now())
                    .is_ok()
                    && self.current.as_ref().is_some_and(|check| check())
                {
                    active
                        .bridge
                        .complete(ceremony_id, status, &cbor)
                        .map_err(|_| Error::Unavailable)?;
                } else {
                    let _ = active.bridge.complete(ceremony_id, NTE_USER_CANCELLED, &[]);
                    active.send(
                        socket,
                        Record::Cancel {
                            ceremony_id,
                            reason: if self.current.as_ref().is_some_and(|check| check()) {
                                CancelReason::Timeout
                            } else {
                                CancelReason::GrantRevoked
                            },
                        },
                    )?;
                }
            }
            Record::Request { .. } => return Err(Error::Denied),
        }
        Ok(())
    }
}
