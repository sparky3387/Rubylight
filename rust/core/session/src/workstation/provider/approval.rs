//! Single-use local consent for a paired start, resume, controller change or invitation.
//! The coordinator, the request handler and the local window have separate lifetimes.
//! No one needs to hold a session lock while the PC owner reads the question.

use super::{
    Admission, Coordinator, CoordinatorError, LocalApproval, Outcome, StartAttempt,
    WorkstationProvider,
};
use std::{
    sync::{
        Arc, Weak,
        atomic::{AtomicU8, Ordering},
    },
    task::Poll,
    time::Instant,
};

mod text;

const WAITING: u8 = 0;
const DENIED: u8 = 1;
const ALLOWED: u8 = 2;

pub(super) type Ticket = Arc<Answer>;

pub(super) struct Answer {
    state: AtomicU8,
    until: Instant,
    available: Box<dyn Fn() -> bool + Send + Sync>,
}

impl Answer {
    fn current(&self) -> bool {
        if self.state.load(Ordering::Acquire) == DENIED {
            return false;
        }
        if Instant::now() >= self.until || !(self.available)() {
            self.state.store(DENIED, Ordering::Release);
            return false;
        }
        true
    }
}

/// Owned exclusively by the original reservation. Closing the window,
/// losing the handler or dropping an unused answer releases the reservation
/// on the next expiry pass, even if its deadline hasn't arrived.
pub(super) struct Issued {
    ticket: Weak<Answer>,
    open: Arc<()>,
}

impl Issued {
    pub(super) fn current(&self) -> bool {
        self.ticket.upgrade().is_some_and(|ticket| ticket.current())
    }

    /// Cleanup may run before the owner of the ticket polls the dialog.
    /// Inspect an existing decision without sampling the desktop again.
    pub(super) fn declined(&self) -> bool {
        self.ticket
            .upgrade()
            .is_some_and(|ticket| ticket.state.load(Ordering::Acquire) == DENIED)
    }
}

pub(super) fn matches(issued: Option<&Issued>, answer: Option<&LocalApproval>) -> bool {
    match (issued, answer.map(|a| &a.0)) {
        (None, None) => true,
        (Some(issued), Some(ticket)) => {
            issued.ticket.ptr_eq(&Arc::downgrade(ticket))
                && ticket.state.load(Ordering::Acquire) == ALLOWED
                && ticket.current()
        }
        _ => false,
    }
}

/// The local UI receives display text and the right to answer only this
/// question. Neither the device credential nor the admission proof leaves
/// the host's request handler.
pub struct ApprovalRequest {
    question: String,
    body: String,
    ticket: Weak<Answer>,
    reservation: Weak<()>,
}

/// A distinct, single-use physical-console decision. It cannot satisfy a
/// paired-device admission or be converted to a coordinator approval.
pub fn confirm_browser(
    available: impl Fn() -> bool + Send + Sync + 'static,
    show: impl FnOnce(ApprovalRequest) -> bool,
) -> bool {
    let open = Arc::new(());
    let ticket = Arc::new(Answer {
        state: AtomicU8::new(WAITING),
        until: Instant::now() + std::time::Duration::from_secs(20),
        available: Box::new(available),
    });
    let request=ApprovalRequest{
        question:"Allow this browser to control Work once?".into(),
        body:"A browser with the current Work invitation is asking to take control of your private applications. Allow only if you just requested this.".into(),
        ticket:Arc::downgrade(&ticket),reservation:Arc::downgrade(&open),
    };
    if !ticket.current() || !show(request) {
        return false;
    }
    while ticket.current() && ticket.state.load(Ordering::Acquire) == WAITING {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    ticket.current() && ticket.state.load(Ordering::Acquire) == ALLOWED
}

impl ApprovalRequest {
    pub fn question(&self) -> &str {
        &self.question
    }

    pub fn body(&self) -> &str {
        &self.body
    }

    /// Check on each UI timer tick and immediately before accepting a click.
    pub fn current(&self) -> bool {
        self.reservation.strong_count() != 0
            && self.ticket.upgrade().is_some_and(|ticket| {
                ticket.state.load(Ordering::Acquire) == WAITING && ticket.current()
            })
    }

    /// Call only after explicit local confirmation. Dropping, closing or
    /// unwinding the dialog without confirmation always declines the request.
    pub fn allow_once(self) {
        if let Some(ticket) = self.ticket.upgrade()
            && self.current()
        {
            let _ = ticket.state.compare_exchange(
                WAITING,
                ALLOWED,
                Ordering::Release,
                Ordering::Relaxed,
            );
        }
    }
}

impl Drop for ApprovalRequest {
    fn drop(&mut self) {
        if let Some(ticket) = self.ticket.upgrade() {
            let _ = ticket.state.compare_exchange(
                WAITING,
                DENIED,
                Ordering::Release,
                Ordering::Relaxed,
            );
        }
    }
}

/// Kept by the host while the window runs on another thread. Dropping
/// this handle cancels the window, including during disconnect or shutdown.
#[must_use]
pub struct PendingApproval {
    attempt: StartAttempt,
    ticket: Option<Ticket>,
}

impl PendingApproval {
    /// Poll under the coordinator lock. A late reply cannot cancel a different
    /// reservation, even when both refer to the same device and generation.
    pub fn poll<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
    ) -> Poll<Result<LocalApproval, CoordinatorError>> {
        let Some(ticket) = &self.ticket else {
            return Poll::Ready(Err(CoordinatorError::StaleAttempt));
        };
        let Some(pending) = host.starting.as_ref().filter(|pending| {
            pending.attempt == self.attempt
                && pending
                    .dialog
                    .as_ref()
                    .is_some_and(|issued| issued.ticket.ptr_eq(&Arc::downgrade(ticket)))
        }) else {
            return Poll::Ready(Err(CoordinatorError::StaleAttempt));
        };
        if !host.reservation_current(pending) {
            host.discard_reservation(Outcome::Declined);
            self.ticket = None;
            return Poll::Ready(Err(CoordinatorError::ConfirmationRequired));
        }
        match ticket.state.load(Ordering::Acquire) {
            WAITING => Poll::Pending,
            ALLOWED => Poll::Ready(Ok(LocalApproval(
                self.ticket.take().expect("checked ticket"),
            ))),
            _ => {
                host.discard_reservation(Outcome::Declined);
                self.ticket = None;
                Poll::Ready(Err(CoordinatorError::ConfirmationRequired))
            }
        }
    }
}

impl<P: WorkstationProvider> Coordinator<P> {
    /// Obtain the single local question for a reserved admission. Only a
    /// grant explicitly configured for unattended access can return Ok(None).
    /// The nonblocking availability check must stay false after interruption.
    pub fn prepare_local_approval(
        &mut self,
        attempt: StartAttempt,
        available: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Option<(ApprovalRequest, PendingApproval)>, CoordinatorError> {
        let pending = self
            .starting
            .as_ref()
            .filter(|s| s.attempt == attempt)
            .ok_or(CoordinatorError::StaleAttempt)?;
        let (access, until) = pending
            .paired
            .as_ref()
            .ok_or(CoordinatorError::StaleAttempt)?;
        if !self.reservation_current(pending) {
            self.discard_reservation(Outcome::Failed);
            return Err(CoordinatorError::StaleAttempt);
        }
        if !access.grant.require_approval {
            return Ok(None);
        }
        if pending.dialog.is_some() {
            return Err(CoordinatorError::Busy);
        }
        let Some((question, body)) = self
            .local_prompt(attempt)
            .filter(|_| !self.local_locked && available())
            .as_ref()
            .and_then(text::describe)
        else {
            self.discard_reservation(Outcome::Declined);
            return Err(CoordinatorError::ConfirmationRequired);
        };

        let recipient = access.watch_grant();
        let presenter = matches!(
            pending.admission,
            Admission::Viewer { .. } | Admission::Handoff { .. }
        );
        let owner = self
            .start_access
            .as_ref()
            .filter(|_| presenter)
            .map(|(_, grant)| grant.watch_grant());
        let connection = self
            .controller
            .as_ref()
            .filter(|_| presenter)
            .map(|(_, id)| id.clone());
        let ticket = Arc::new(Answer {
            state: AtomicU8::new(WAITING),
            until: *until,
            available: Box::new(move || {
                recipient()
                    && owner.as_ref().is_none_or(|current| current())
                    && connection.as_ref().is_none_or(|id| id.strong_count() != 0)
                    && available()
            }),
        });
        let issued = Issued {
            ticket: Arc::downgrade(&ticket),
            open: Arc::new(()),
        };
        let request = ApprovalRequest {
            question,
            body,
            ticket: issued.ticket.clone(),
            reservation: Arc::downgrade(&issued.open),
        };
        self.starting.as_mut().expect("checked reservation").dialog = Some(issued);
        Ok(Some((
            request,
            PendingApproval {
                attempt,
                ticket: Some(ticket),
            },
        )))
    }
}
