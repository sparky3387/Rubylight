//! PC-owner controls for a verified provider. These never enter the
//! workspace API, and do not expose any Windows or device identifiers.

use super::{Arc, Endpoint, Mutex, Path};
use crate::workstation::{
    access::{AccessStore, Interruption},
    provider::{Coordinator, CoordinatorError, WorkstationProvider},
};

#[derive(Default)]
pub struct LocalState {
    pub controller: bool,
    pub viewers: usize,
    pub pending: bool,
    pub(in crate::workstation) members: Vec<crate::workstation::AttachmentId>,
}

impl LocalState {
    /// Detect a new arrival including a controller handoff at the same headcount.
    pub fn joined_since(&self, before: &Self) -> bool {
        self.members.iter().any(|id| !before.members.contains(id))
    }
}

trait LocalProvider: Send + Sync {
    fn observe(&self) -> Option<LocalState>;
    fn disconnect(&self, stop: &Interruption) -> Result<(), CoordinatorError>;
}

impl<P: WorkstationProvider + Send> LocalProvider for Mutex<Coordinator<P>> {
    fn observe(&self) -> Option<LocalState> {
        self.try_lock().ok().map(|host| host.local_state())
    }

    fn disconnect(&self, stop: &Interruption) -> Result<(), CoordinatorError> {
        self.lock()
            .map_err(|_| CoordinatorError::CleanupPending)?
            .disconnect_profile(stop)
    }
}

/// Installed together with the verified catalog endpoint. The fast signal
/// never waits for a drain, a journal write, or the coordinator's mutex.
pub struct LocalControl {
    access: AccessStore,
    provider: Arc<dyn LocalProvider>,
}

impl LocalControl {
    pub(super) fn new<P: WorkstationProvider + Send + 'static>(
        profile: &Path,
        provider: Arc<Mutex<Coordinator<P>>>,
    ) -> Self {
        Self {
            access: AccessStore::new(profile),
            provider,
        }
    }

    /// None means busy or unavailable. Never report that as an empty audience.
    pub fn try_state(&self) -> Option<LocalState> {
        self.provider.observe()
    }

    pub fn interrupt(&self) -> Option<Interruption> {
        self.access.interrupt()
    }

    pub fn disconnect_pending(&self) -> bool {
        self.access.disconnect_pending()
    }

    pub fn requires_local_approval(&self) -> bool {
        self.access.requires_local_approval()
    }

    /// Call on a blocking worker, never on a tray or hotkey thread.
    pub fn disconnect(&self, stop: &Interruption) -> Result<(), CoordinatorError> {
        if !self.access.owns(stop) {
            return Err(CoordinatorError::NotAuthenticated);
        }
        self.provider.disconnect(stop)
    }
}

impl Endpoint {
    pub fn local_control(&self) -> Option<&LocalControl> {
        self.local.as_ref()
    }
}
