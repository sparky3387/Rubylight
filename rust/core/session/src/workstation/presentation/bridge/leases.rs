//! Either endpoint of a host-side feed can end its lifetime. Dropping
//! the feed releases the pipe. A policy fence closes it even when the
//! caller is stalled with a queued frame and never polls the feed again.

use super::{Port, ProviderError, Result, Surface, require};
use crate::workstation::{AttachmentId, PresentationId, Workstation};
use std::sync::{Arc, Mutex, Weak};

type Slot = Mutex<Option<Box<dyn Port + Send>>>;

struct Entry {
    application: Option<u64>,
    publisher: AttachmentId,
    presentation: PresentationId,
    slot: Weak<Slot>,
}

#[derive(Default)]
pub(in crate::workstation) struct Leases(Vec<Entry>);

impl Leases {
    pub(super) fn insert(
        &mut self,
        surface: &Surface,
        application: Option<u64>,
        port: impl Port + Send + 'static,
    ) -> Result<Lease> {
        self.0.retain(|entry| entry.slot.strong_count() > 0);
        require(self.0.len() < 16)?;
        let slot: Arc<Slot> = Arc::new(Mutex::new(Some(Box::new(port))));
        self.0.push(Entry {
            application,
            publisher: surface.publisher.id,
            presentation: surface.presentation,
            slot: Arc::downgrade(&slot),
        });
        Ok(Lease(slot))
    }

    pub(in crate::workstation) fn reconcile(&mut self, policy: Option<&Workstation>) {
        self.keep(|entry| {
            policy.is_some_and(|ws| ws.accepts_publisher(entry.publisher, entry.presentation))
        });
    }

    pub(in crate::workstation) fn withdraw_application(&mut self, id: u64) {
        self.keep(|entry| entry.application != Some(id));
    }

    fn keep(&mut self, valid: impl Fn(&Entry) -> bool) {
        self.0.retain(|entry| {
            let Some(slot) = entry.slot.upgrade() else {
                return false;
            };
            if valid(entry) {
                return true;
            }
            let old = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            drop(old);
            false
        });
    }
}

impl Drop for Leases {
    fn drop(&mut self) {
        self.reconcile(None);
    }
}

pub(super) struct Lease(Arc<Slot>);
impl Port for Lease {
    fn try_send(&mut self, data: &[u8]) -> Result<bool> {
        self.0
            .lock()
            .map_err(|_| ProviderError::Unavailable)?
            .as_mut()
            .ok_or(ProviderError::Unavailable)?
            .try_send(data)
    }
    fn try_receive(&mut self) -> Result<Option<Vec<u8>>> {
        self.0
            .lock()
            .map_err(|_| ProviderError::Unavailable)?
            .as_mut()
            .ok_or(ProviderError::Unavailable)?
            .try_receive()
    }
}
