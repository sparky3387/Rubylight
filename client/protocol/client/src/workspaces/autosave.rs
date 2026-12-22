//! Coalesce layout changes without holding the controller during a timer,
//! capability discovery, or the paired HTTPS write. Only the newest opaque
//! ticket survives. A delayed worker cannot keep a Work attachment alive.

use super::{Binding, Effect, Error, WindowController};
use nightjar_policy::workstation::panel::AutosaveTicket;
use std::{
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

const SETTLE: Duration = Duration::from_millis(750);

#[derive(Default)]
pub(super) struct Timer {
    pending: Option<(Instant, AutosaveTicket)>,
    running: bool,
}

impl Binding {
    // Call while holding the controller. The timer never takes these two
    // locks in the opposite order, even while a request is pending.
    pub(super) fn schedule(self: &Arc<Self>, w: &mut WindowController) -> Result<(), Error> {
        let mut timer = self.timer.lock().map_err(|_| Error::Unavailable)?;
        timer.pending = w
            .session()
            .workspace_autosave_ticket()
            .map(|t| (Instant::now() + SETTLE, t));
        if timer.running || timer.pending.is_none() {
            return Ok(());
        }
        let weak = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("workspace-layout".into())
            .spawn(move || run(weak))
            .map_err(|_| {
                timer.pending = None;
                w.workspace_controls().autosave_unavailable();
                Error::Unavailable
            })?;
        timer.running = true;
        Ok(())
    }

    fn flush(self: &Arc<Self>, ticket: AutosaveTicket) {
        let current = self.access(|w| Ok(w.session().workspace_autosave_ticket() == Some(ticket)));
        if current != Ok(true) {
            return;
        }
        // Discovery can take longer than a drag gesture. Do not reserve a
        // mutation or disrupt the panel until the exact scene is still current.
        let preflight = match self.host.offered() {
            Ok(false) => {
                let _ = self.access(|w| w.workspace_controls().retire_binding(self.id));
                (self.wake)();
                return;
            }
            Ok(true) => Ok(()),
            Err(error) => Err(error),
        };
        let result = self.access(|w| {
            let effect = w.workspace_controls().begin_autosave(ticket)?;
            if let Effect::Send(attempt) = &effect {
                w.session().workspace_request(attempt)?;
            }
            Ok(effect)
        });
        let Ok(Effect::Send(attempt)) = result else {
            (self.wake)();
            return;
        };
        (self.wake)();
        // Recheck after the UI callback as it can synchronously tear down
        // the connection. Never hold the controller during the network call.
        let valid = self.access(|w| {
            if w.session().workspace_request(&attempt).is_ok() {
                return Ok(true);
            }
            w.workspace_controls().discard_unsent_autosave(&attempt)?;
            self.schedule(w)?;
            Ok(false)
        });
        if valid != Ok(true) {
            (self.wake)();
            return;
        }
        let reply = preflight.and_then(|()| self.host.sync(attempt.request()));
        self.complete(attempt, reply);
    }
}

fn run(binding: Weak<Binding>) {
    while let Some(live) = binding.upgrade() {
        let Ok(mut timer) = live.timer.lock() else {
            return;
        };
        let Some((deadline, ticket)) = timer.pending else {
            timer.running = false;
            return;
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !remaining.is_zero() {
            drop(timer);
            drop(live);
            std::thread::sleep(remaining);
            continue;
        }
        timer.pending = None;
        drop(timer);
        live.flush(ticket);
    }
}
