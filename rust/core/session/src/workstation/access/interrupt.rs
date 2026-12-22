//! An emergency cut-off belongs to one host profile. Stop existing sends
//! immediately, even while the coordinator waits on a worker or the journal
//! lock is busy. The worker's cleanup acknowledgement gates all new requests.

use super::{AccessStore, ControllerAccess, History, Outcome};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

/// Even values admit new requests. An odd value is a pending disconnect.
/// After the first stop every subsequent admission requires local consent.
/// The profile's saved permissions are left untouched.
#[derive(Clone, Default)]
pub(super) struct Switch(Arc<AtomicU64>);

impl Switch {
    pub(super) fn status(&self) -> Option<super::EmergencyState> {
        match self.0.load(Ordering::Acquire) {
            0 => None,
            n if n & 1 == 1 => Some(super::EmergencyState::Disconnecting),
            _ => Some(super::EmergencyState::ApprovalRequired),
        }
    }
}

impl PartialEq for Switch {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Switch {}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Epoch {
    switch: Switch,
    value: u64,
}

impl Epoch {
    pub(super) fn current(&self) -> bool {
        self.switch.0.load(Ordering::Acquire) == self.value
    }

    pub(super) fn needs_approval(&self) -> bool {
        self.value != 0
    }

    pub(super) fn same_profile(&self, other: &Self) -> bool {
        self.switch == other.switch
    }
}

/// A host-local stop ticket. No wire representation. Losing the ticket
/// cannot restore access. A stale completion cannot release a later stop.
pub struct Interruption {
    switch: Switch,
    value: u64,
    history: History,
}

impl Interruption {
    pub(in crate::workstation) fn belongs_to(&self, access: &ControllerAccess) -> bool {
        self.switch == access.lifetime.epoch.switch
    }

    pub(in crate::workstation) fn pending(&self) -> bool {
        self.switch.0.load(Ordering::Acquire) == self.value
    }

    pub(in crate::workstation) fn finish(&self) -> bool {
        let Some(next) = self.value.checked_add(1) else {
            // Exhaustion leaves the profile closed until the host restarts.
            return false;
        };
        if self
            .switch
            .0
            .compare_exchange(self.value, next, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        self.history
            .record(Outcome::EmergencyDisconnect, None, None);
        true
    }
}

impl AccessStore {
    pub(in crate::workstation) fn owns(&self, stop: &Interruption) -> bool {
        self.state.switch == stop.switch
    }

    pub(super) fn epoch(&self) -> Option<Epoch> {
        let switch = &self.state.switch;
        let value = switch.0.load(Ordering::Acquire);
        (value & 1 == 0).then(|| Epoch {
            switch: switch.clone(),
            value,
        })
    }

    /// The shortcut can call this without waiting for any lock. Finish
    /// through Coordinator::emergency_disconnect, including on retry.
    pub fn interrupt(&self) -> Option<Interruption> {
        let switch = &self.state.switch;
        let old = switch
            .0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                (value & 1 == 0).then(|| value + 1)
            })
            .ok()?;
        Some(Interruption {
            switch: switch.clone(),
            value: old + 1,
            history: self.state.history.clone(),
        })
    }

    pub fn disconnect_pending(&self) -> bool {
        self.state.switch.0.load(Ordering::Acquire) & 1 != 0
    }

    pub fn requires_local_approval(&self) -> bool {
        self.state.switch.0.load(Ordering::Acquire) != 0
    }
}
