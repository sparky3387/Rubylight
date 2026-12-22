//! Ownership of private file handles and traffic keys follows the presented
//! controller attachment. Clean disconnection preserves only the file handle.

use super::{FrameStamp, Refusal, WorkSession};
use std::sync::{Arc, Mutex, Weak};

const MAX_TRANSFERS: usize = 32;

#[derive(Default)]
struct Resources {
    object: Option<Arc<dyn Send + Sync>>,
    channel: Option<Arc<dyn Send + Sync>>,
    paused: bool,
    presentation: Option<super::PresentationId>,
}

#[derive(Default)]
pub(super) struct Files(Mutex<Vec<Weak<Mutex<Resources>>>>);

impl std::fmt::Debug for Files {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Files")
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        self.retire(false);
    }
}

impl Files {
    pub(super) const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    pub(super) fn resume_only(&mut self, presentation: super::PresentationId) {
        self.0
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|entry| {
                let Some(slot) = entry.upgrade() else {
                    return false;
                };
                let mut resources = slot.lock().unwrap_or_else(|e| e.into_inner());
                if resources.presentation == Some(presentation)
                    && resources.paused
                    && !slot.is_poisoned()
                {
                    return true;
                }
                *resources = Resources::default();
                false
            });
    }

    pub(super) fn retire(&mut self, pause: bool) {
        let leases = self.0.get_mut().unwrap_or_else(|e| e.into_inner());
        leases.retain(|entry| {
            let Some(slot) = entry.upgrade() else {
                return false;
            };
            let mut resources = slot.lock().unwrap_or_else(|e| e.into_inner());
            resources.channel = None;
            if !pause || slot.is_poisoned() {
                resources.object = None;
                return false;
            }
            resources.paused = true;
            true
        });
    }
}

/// Non-clonable consent for a single file. Dropping this handle cancels the
/// operation even when the session is still active.
pub struct FileBinding {
    slot: Arc<Mutex<Resources>>,
    stamp: FrameStamp,
}

impl WorkSession {
    /// Called only after the user chose an object and accepted the transfer.
    pub fn begin_file<T: Send + Sync + 'static>(
        &self,
        stamp: FrameStamp,
        object: T,
    ) -> Result<(FileBinding, Weak<T>), Refusal> {
        self.check_presented_owner(stamp)?;
        let mut leases = self.files.0.lock().map_err(|_| Refusal::Blocked)?;
        leases.retain(|entry| entry.strong_count() > 0);
        if leases.len() >= MAX_TRANSFERS {
            return Err(Refusal::QueueFull);
        }
        let object = Arc::new(object);
        let reference = Arc::downgrade(&object);
        let slot = Arc::new(Mutex::new(Resources {
            object: Some(object),
            presentation: Some(stamp.presentation),
            ..Default::default()
        }));
        leases.push(Arc::downgrade(&slot));
        Ok((FileBinding { slot, stamp }, reference))
    }

    /// Withdraw local consent for all active and paused file transfers.
    pub fn stop_files(&mut self) {
        self.files.retire(false);
    }
}

impl FileBinding {
    fn belongs_to(&self, session: &WorkSession) -> Result<(), Refusal> {
        let id = Arc::downgrade(&self.slot);
        if session
            .files
            .0
            .lock()
            .map_err(|_| Refusal::Blocked)?
            .iter()
            .any(|entry| entry.ptr_eq(&id))
        {
            Ok(())
        } else {
            Err(Refusal::StaleResponse)
        }
    }

    pub fn check(&self, session: &WorkSession) -> Result<FrameStamp, Refusal> {
        self.belongs_to(session)?;
        session.check_presented_owner(self.stamp)?;
        let slot = self.slot.lock().map_err(|_| Refusal::Blocked)?;
        if slot.paused || slot.object.is_none() {
            return Err(Refusal::StaleResponse);
        }
        Ok(self.stamp)
    }

    /// Explicit new consent on the same local Work session and presentation.
    /// The host independently verifies device and worker continuity.
    pub fn resume(&mut self, session: &WorkSession, stamp: FrameStamp) -> Result<(), Refusal> {
        self.belongs_to(session)?;
        session.check_presented_owner(stamp)?;
        let mut slot = self.slot.lock().map_err(|_| Refusal::Blocked)?;
        if !slot.paused
            || slot.object.is_none()
            || stamp.selection_revision <= self.stamp.selection_revision
            || stamp.presentation != self.stamp.presentation
        {
            return Err(Refusal::StaleResponse);
        }
        slot.paused = false;
        self.stamp = stamp;
        Ok(())
    }

    pub fn retain_channel<T: Send + Sync + 'static>(
        &self,
        session: &WorkSession,
        channel: T,
    ) -> Result<Weak<T>, Refusal> {
        self.check(session)?;
        let mut slot = self.slot.lock().map_err(|_| Refusal::Blocked)?;
        if slot.channel.is_some() {
            return Err(Refusal::StaleResponse);
        }
        let channel = Arc::new(channel);
        let reference = Arc::downgrade(&channel);
        slot.channel = Some(channel);
        Ok(reference)
    }
}
