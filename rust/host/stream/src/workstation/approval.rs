//! Local host admission only. The paired caller cannot supply a display
//! label, reply to a question or elect to skip a required prompt.

use crate::state::Shared;
use butterpollo_session::workstation::provider::{
    Coordinator, CoordinatorError, StartAttempt, WorkstationProvider, approval::PendingApproval,
};
use std::sync::{Arc, atomic::Ordering};

/// Call after reserving a paired start, resume, handoff or viewer. Return
/// immediately so no locks are held while the user reads the question.
/// Poll the handle before completing the same admission. Drop it on loss
/// of the requesting connection. Only Ok(None) needs no local answer.
pub fn prompt<P: WorkstationProvider>(
    host: &Shared,
    coordinator: &mut Coordinator<P>,
    attempt: StartAttempt,
) -> Result<Option<PendingApproval>, CoordinatorError> {
    // Neither a presentation in the isolated child nor the request itself
    // is a console stream. A regular host stream can capture or control the
    // console, so an intervening launch permanently invalidates the question.
    let idle = host
        .sessions
        .try_lock()
        .ok()
        .and_then(|mut s| s.watch_idle());
    let host = Arc::downgrade(host);
    let available = move || {
        idle.as_ref().is_some_and(|watch| watch.current())
            && host.upgrade().is_some_and(|host| {
                !host.stop.load(Ordering::Acquire)
                    && !host.restart.load(Ordering::Acquire)
                    && !host.sessions.is_poisoned()
            })
    };
    let Some((request, pending)) = coordinator.prepare_local_approval(attempt, available)? else {
        return Ok(None);
    };
    if butterpollo_win_io::workstation::approval::show(request).is_err() {
        coordinator.cancel_start(attempt)?;
        return Err(CoordinatorError::ConfirmationRequired);
    }
    Ok(Some(pending))
}
