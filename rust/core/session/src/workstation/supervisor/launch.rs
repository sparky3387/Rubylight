//! Two-phase startup of an approved desktop application. The host sends
//! only a catalog ID. The worker owns its executable and the suspended
//! instance, and issues one short-lived ticket for that exact instance.

use super::{Application, ApprovalScope, ProviderError, Result, require};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use uuid::Uuid;

const TTL: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchTicket {
    generation: u64,
    scope: ApprovalScope,
    application_id: u64,
    nonce: [u8; 16],
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
pub enum LaunchRequest {
    Prepare {
        application_id: u64,
        scope: ApprovalScope,
    },
    Start {
        ticket: LaunchTicket,
    },
    Cancel {
        ticket: LaunchTicket,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum LaunchReply {
    Prepared { ticket: LaunchTicket },
    Started { ticket: LaunchTicket },
    Cancelled { ticket: LaunchTicket },
    Unavailable {},
}

impl LaunchTicket {
    pub(super) fn application_id(self) -> u64 {
        self.application_id
    }
}

impl LaunchRequest {
    pub(super) fn application_id(self) -> u64 {
        match self {
            Self::Prepare { application_id, .. } => application_id,
            Self::Start { ticket } | Self::Cancel { ticket } => ticket.application_id,
        }
    }

    pub(in crate::workstation) fn scope(self) -> ApprovalScope {
        match self {
            Self::Prepare { scope, .. } => scope,
            Self::Start { ticket } | Self::Cancel { ticket } => ticket.scope,
        }
    }

    pub(in crate::workstation) fn validate(self, generation: u64) -> Result<()> {
        require(generation != 0 && self.scope().valid())?;
        match self {
            Self::Prepare { application_id, .. } => require(application_id != 0),
            Self::Start { ticket } | Self::Cancel { ticket } => require(
                ticket.generation == generation
                    && ticket.application_id != 0
                    && ticket.nonce != [0; 16],
            ),
        }
    }

    pub(super) fn accepts(self, generation: u64, reply: LaunchReply) -> bool {
        if self.validate(generation).is_err() {
            return false;
        }
        match (self, reply) {
            (
                Self::Prepare {
                    application_id,
                    scope,
                },
                LaunchReply::Prepared { ticket },
            ) => {
                ticket.application_id == application_id
                    && ticket.scope == scope
                    && Self::Start { ticket }.validate(generation).is_ok()
            }
            (Self::Start { ticket }, LaunchReply::Started { ticket: echo })
            | (Self::Cancel { ticket }, LaunchReply::Cancelled { ticket: echo }) => ticket == echo,
            (_, LaunchReply::Unavailable {}) => true,
            _ => false,
        }
    }
}

/// A prepared instance has not run any application code. Dropping it must
/// cancel just that instance. Start consumes it and registers its pinned
/// process before the application can create a window.
pub trait LaunchBackend<W> {
    type Prepared;
    fn prepare(&mut self, worker: &W, generation: u64, app: Application) -> Result<Self::Prepared>;
    /// Recheck the deadline at the point of resumption. OS identity checks
    /// inside the backend can themselves stall past a ticket's lifetime.
    fn start(&mut self, worker: &W, prepared: Self::Prepared, until: Instant) -> Result<()>;
}

struct Pending<T> {
    ticket: LaunchTicket,
    until: Instant,
    process: T,
}

/// One outstanding reservation per worker. No retry path can resume the
/// same process twice. The caller expires it even on an idle control pipe.
pub struct LaunchQueue<T>(Option<Pending<T>>);

impl<T> Default for LaunchQueue<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T> LaunchQueue<T> {
    pub fn expire(&mut self) {
        if self.0.as_ref().is_some_and(|p| Instant::now() >= p.until) {
            self.clear();
        }
    }

    pub fn withdraw(&mut self, id: u64) {
        if self
            .0
            .as_ref()
            .is_some_and(|p| p.ticket.application_id == id)
        {
            self.clear();
        }
    }

    pub fn clear(&mut self) {
        self.0 = None;
    }

    pub fn dispatch<W>(
        &mut self,
        backend: &mut impl LaunchBackend<W, Prepared = T>,
        worker: &W,
        generation: u64,
        request: LaunchRequest,
    ) -> Result<LaunchReply> {
        self.expire();
        request.validate(generation)?;
        match request {
            LaunchRequest::Prepare {
                application_id,
                scope,
            } => {
                require(self.0.is_none())?;
                let until = Instant::now() + TTL;
                let process = backend.prepare(
                    worker,
                    generation,
                    Application {
                        id: application_id,
                        reopen: None,
                    },
                )?;
                require(Instant::now() < until)?;
                let ticket = LaunchTicket {
                    generation,
                    scope,
                    application_id,
                    nonce: Uuid::new_v4().into_bytes(),
                };
                self.0 = Some(Pending {
                    ticket,
                    until,
                    process,
                });
                Ok(LaunchReply::Prepared { ticket })
            }
            LaunchRequest::Start { ticket } | LaunchRequest::Cancel { ticket } => {
                let pending = self
                    .0
                    .take_if(|pending| pending.ticket == ticket)
                    .ok_or(ProviderError::Unavailable)?;
                if matches!(request, LaunchRequest::Cancel { .. }) {
                    drop(pending);
                    return Ok(LaunchReply::Cancelled { ticket });
                }
                require(Instant::now() < pending.until)?;
                backend.start(worker, pending.process, pending.until)?;
                Ok(LaunchReply::Started { ticket })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{AttachmentId, PresentationId};
    use std::{cell::Cell, rc::Rc};

    #[derive(Default)]
    struct Backend {
        created: u32,
        started: u32,
        dropped: Rc<Cell<u32>>,
        reject: bool,
    }

    struct PendingApp(Rc<Cell<u32>>);

    impl Drop for PendingApp {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    impl LaunchBackend<()> for Backend {
        type Prepared = PendingApp;

        fn prepare(&mut self, _: &(), generation: u64, app: Application) -> Result<Self::Prepared> {
            assert_eq!(generation, 4);
            assert_eq!(
                app,
                Application {
                    id: 8,
                    reopen: None
                }
            );
            self.created += 1;
            Ok(PendingApp(self.dropped.clone()))
        }

        fn start(&mut self, _: &(), _: Self::Prepared, until: Instant) -> Result<()> {
            require(!self.reject && Instant::now() < until)?;
            self.started += 1;
            Ok(())
        }
    }

    fn scope() -> ApprovalScope {
        ApprovalScope::new(AttachmentId(Uuid::new_v4()), PresentationId::new())
    }

    fn prepare(queue: &mut LaunchQueue<PendingApp>, backend: &mut Backend) -> LaunchTicket {
        let request = LaunchRequest::Prepare {
            application_id: 8,
            scope: scope(),
        };
        let reply = queue.dispatch(backend, &(), 4, request).unwrap();
        assert!(request.accepts(4, reply));
        let LaunchReply::Prepared { ticket } = reply else {
            panic!()
        };
        ticket
    }

    #[test]
    fn withdrawal_cancels_only_its_own_suspended_process() {
        let mut queue = LaunchQueue::default();
        let mut backend = Backend::default();
        let ticket = prepare(&mut queue, &mut backend);
        queue.withdraw(9);
        assert_eq!(backend.dropped.get(), 0);
        queue.withdraw(8);
        assert_eq!(backend.dropped.get(), 1);
        assert!(
            queue
                .dispatch(&mut backend, &(), 4, LaunchRequest::Start { ticket })
                .is_err()
        );
        assert_eq!(backend.started, 0);
    }

    #[test]
    fn one_pending_instance_is_bound_to_owner_generation_and_app() {
        let mut queue = LaunchQueue::default();
        let mut backend = Backend::default();
        let ticket = prepare(&mut queue, &mut backend);
        assert!(
            queue
                .dispatch(
                    &mut backend,
                    &(),
                    4,
                    LaunchRequest::Prepare {
                        application_id: 8,
                        scope: scope()
                    }
                )
                .is_err()
        );
        assert_eq!(backend.created, 1);
        let start = LaunchRequest::Start { ticket };
        assert!(queue.dispatch(&mut backend, &(), 5, start).is_err());
        for other in [
            LaunchTicket {
                nonce: [0; 16],
                ..ticket
            },
            LaunchTicket {
                nonce: Uuid::new_v4().into_bytes(),
                ..ticket
            },
            LaunchTicket {
                application_id: 9,
                ..ticket
            },
            LaunchTicket {
                scope: scope(),
                ..ticket
            },
            LaunchTicket {
                generation: 3,
                ..ticket
            },
        ] {
            assert!(!start.accepts(4, LaunchReply::Started { ticket: other }));
            for req in [
                LaunchRequest::Start { ticket: other },
                LaunchRequest::Cancel { ticket: other },
            ] {
                assert!(queue.dispatch(&mut backend, &(), 4, req).is_err());
            }
        }
        assert_eq!(backend.started, 0);
        let reply = queue.dispatch(&mut backend, &(), 4, start).unwrap();
        assert!(matches!(reply, LaunchReply::Started { .. }) && start.accepts(4, reply));
        assert!(queue.dispatch(&mut backend, &(), 4, start).is_err());
        assert_eq!(backend.started, 1);
    }

    #[test]
    fn cancel_expiry_shutdown_and_failed_start_each_retire_the_instance() {
        let mut queue = LaunchQueue::default();
        let mut backend = Backend::default();
        for action in 0..5 {
            let ticket = prepare(&mut queue, &mut backend);
            let start = LaunchRequest::Start { ticket };
            match action {
                0 => assert!(matches!(
                    queue.dispatch(&mut backend, &(), 4, LaunchRequest::Cancel { ticket }),
                    Ok(LaunchReply::Cancelled { .. })
                )),
                1 => {
                    queue.0.as_mut().unwrap().until = Instant::now();
                    queue.expire();
                }
                2 => queue.clear(),
                3 => {
                    backend.reject = true;
                    assert!(queue.dispatch(&mut backend, &(), 4, start).is_err());
                    backend.reject = false;
                }
                _ => drop(std::mem::take(&mut queue)),
            }
            assert!(queue.dispatch(&mut backend, &(), 4, start).is_err());
            assert_eq!(backend.dropped.get(), action + 1);
            assert_eq!(backend.started, 0);
        }
    }

    #[test]
    fn request_cannot_provide_arguments_paths_or_reopen_references() {
        let request = LaunchRequest::Prepare {
            application_id: 8,
            scope: scope(),
        };
        for key in [
            "executable",
            "path",
            "arguments",
            "command",
            "reopen",
            "pid",
            "session",
        ] {
            let mut value = serde_json::to_value(request).unwrap();
            value[key] = 1.into();
            assert!(serde_json::from_value::<LaunchRequest>(value).is_err());
        }
        assert!(
            LaunchRequest::Prepare {
                application_id: 0,
                scope: scope()
            }
            .validate(4)
            .is_err()
        );
        assert!(request.validate(0).is_err());
    }
}
