//! Worker-local catalog. A saved ID can select only an already approved,
//! still running instance under this worker. No path, PID or window handle
//! from a requester can create a registration.

use super::{ApprovalScope, Offers, ProviderError, Result, Selection, require};
use rubylight_native_api::workspace::{Application, MAX_APPLICATIONS};
use std::{
    collections::BTreeMap,
    sync::{Arc, Weak},
};

struct Running<T> {
    application: Application,
    generation: u64,
    process: u32,
    target: T,
    lifetime: Option<Arc<()>>,
    capture: Weak<()>,
}

/// The registry alone holds the strong reference. A removed application
/// immediately loses pending offers and the right to produce more pictures,
/// even if a replacement has the same saved ID and PID.
pub struct ApplicationLease {
    lifetime: Weak<()>,
    _capture: Arc<()>,
}

impl ApplicationLease {
    pub fn recheck(&self) -> Result<()> {
        require(self.lifetime.strong_count() != 0)
    }
}

pub struct Applications<T, Window> {
    running: BTreeMap<u64, Running<T>>,
    offers: Offers<(u64, Window)>,
}

impl<T, Window> Default for Applications<T, Window> {
    fn default() -> Self {
        Self {
            running: BTreeMap::new(),
            offers: Offers::default(),
        }
    }
}

impl<T, Window> Applications<T, Window> {
    pub fn target(&self, application_id: u64) -> Option<&T> {
        self.running.get(&application_id).map(|app| &app.target)
    }

    /// A reused PID is safe to register only after the pinned handle has
    /// signalled exit. Uncertain queries must retain the original binding.
    pub fn prune_exited(&mut self, mut exited: impl FnMut(&T) -> bool) {
        let ids: Vec<_> = self
            .running
            .iter()
            .filter_map(|(&id, app)| exited(&app.target).then_some(id))
            .collect();
        for id in ids {
            self.remove(id);
        }
    }

    /// Called only from the local trusted launcher after binding the process.
    /// The process number is used solely to reject duplicate assignments.
    pub fn register(
        &mut self,
        generation: u64,
        application: Application,
        process: u32,
        target: T,
    ) -> Result<()> {
        require(
            generation != 0
                && application.id != 0
                && application.reopen != Some(0)
                && !matches!(process, 0 | u32::MAX)
                && self.running.len() < MAX_APPLICATIONS
                && !self.running.contains_key(&application.id)
                && self
                    .running
                    .values()
                    .all(|other| other.process != process && other.generation == generation),
        )?;
        self.running.insert(
            application.id,
            Running {
                application,
                process,
                generation,
                target,
                lifetime: Some(Arc::new(())),
                capture: Weak::new(),
            },
        );
        Ok(())
    }

    pub fn select(
        &mut self,
        generation: u64,
        scope: ApprovalScope,
        application: Application,
        pin: impl FnOnce(&T) -> Result<Window>,
    ) -> Result<Selection> {
        let running = self
            .running
            .get(&application.id)
            .filter(|r| r.application == application && r.generation == generation)
            .ok_or(ProviderError::Unavailable)?;
        require(running.lifetime.is_some() && running.capture.strong_count() == 0)?;
        let window = pin(&running.target)?;
        self.offers.offer_for(
            generation,
            scope,
            std::num::NonZeroU64::new(application.id),
            (application.id, window),
        )
    }

    pub fn claim(&mut self, selection: Selection) -> Result<(ApplicationLease, Window)> {
        let (id, window) = self.offers.claim(selection)?;
        let running = self
            .running
            .get_mut(&id)
            .ok_or(ProviderError::Unavailable)?;
        require(running.capture.strong_count() == 0)?;
        let lifetime = running
            .lifetime
            .as_ref()
            .ok_or(ProviderError::Unavailable)?;
        let capture = Arc::new(());
        running.capture = Arc::downgrade(&capture);
        let lease = ApplicationLease {
            lifetime: Arc::downgrade(lifetime),
            _capture: capture,
        };
        // All viewers must use the same checked feed. An earlier unclaimed
        // selection cannot create a second encoder once this one retires.
        self.offers
            .pending
            .retain(|_, (_, (other, _))| *other != id);
        Ok((lease, window))
    }

    /// Withdraw capture authority immediately but keep the ID and pinned
    /// process occupied until the OS confirms exit. Even an uncertain start
    /// can leave a running process.
    pub fn withdraw(&mut self, id: u64) {
        if let Some(app) = self.running.get_mut(&id) {
            app.lifetime = None;
        }
        self.offers
            .pending
            .retain(|_, (_, (other, _))| *other != id);
    }

    pub fn remove(&mut self, id: u64) {
        self.withdraw(id);
        self.running.remove(&id);
    }

    pub fn clear(&mut self) {
        self.running.clear();
        self.offers.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const APP: Application = Application {
        id: 1,
        reopen: Some(5),
    };

    #[test]
    fn one_capture_per_process_and_removal_cancels_unclaimed_windows() {
        let mut apps = Applications::default();
        let scope = ApprovalScope([1; 16]);
        apps.register(7, APP, 92, 11).unwrap();
        let offer = |apps: &mut Applications<u8, u8>| apps.select(7, scope, APP, |v| Ok(*v));
        let first = offer(&mut apps).unwrap();
        let raced = offer(&mut apps).unwrap();
        let (lease, _) = apps.claim(first).unwrap();
        assert!(offer(&mut apps).is_err());
        drop(lease);
        assert!(apps.claim(raced).is_err());
        let pending = offer(&mut apps).unwrap();
        apps.remove(1);
        apps.register(7, APP, 92, 12).unwrap();
        assert!(apps.claim(pending).is_err());
        let fresh = offer(&mut apps).unwrap();
        assert_eq!(apps.claim(fresh).unwrap().1, 12);
    }

    #[test]
    fn exact_ref_and_generation_required_before_looking_up_any_window() {
        let mut apps = Applications::<u8, u8>::default();
        let scope = ApprovalScope([1; 16]);
        apps.register(7, APP, 92, 1).unwrap();
        for (generation, app) in [
            (8, APP),
            (7, Application { id: 2, ..APP }),
            (
                7,
                Application {
                    reopen: None,
                    ..APP
                },
            ),
            (
                7,
                Application {
                    reopen: Some(6),
                    ..APP
                },
            ),
        ] {
            assert!(apps.select(generation, scope, app, |_| panic!()).is_err());
        }
        let other = Application { id: 2, ..APP };
        assert!(apps.register(7, APP, 93, 1).is_err());
        assert!(apps.register(7, other, 92, 1).is_err());
        assert!(apps.register(8, other, 93, 1).is_err());
        assert!(
            apps.select(7, scope, APP, |_| Err(ProviderError::Unavailable))
                .is_err()
        );
        assert!(apps.offers.pending.is_empty());
    }

    #[test]
    fn uncertain_start_or_withdrawal_cannot_enable_capture_or_free_a_live_pid() {
        let mut apps = Applications::<u8, u8>::default();
        let scope = ApprovalScope([1; 16]);
        apps.register(7, APP, 92, 1).unwrap();
        let offer = apps.select(7, scope, APP, |v| Ok(*v)).unwrap();
        apps.withdraw(APP.id);
        assert!(apps.claim(offer).is_err());
        assert!(apps.select(7, scope, APP, |_| panic!()).is_err());
        apps.prune_exited(|_| false);
        assert!(apps.register(7, APP, 93, 2).is_err());
        let other = Application { id: 2, ..APP };
        assert!(apps.register(7, other, 92, 2).is_err());
        apps.prune_exited(|id| *id == 1);
        apps.register(7, other, 92, 2).unwrap();
        let offer = apps.select(7, scope, other, |v| Ok(*v)).unwrap();
        let (lease, _) = apps.claim(offer).unwrap();
        apps.withdraw(other.id);
        assert!(lease.recheck().is_err());
    }

    #[test]
    fn revocation_retires_offers_and_claimed_windows_without_retargeting_reused_ids() {
        let mut apps = Applications::default();
        let scope = ApprovalScope([1; 16]);
        apps.register(7, APP, 92, 11).unwrap();
        let second = Application {
            id: 2,
            reopen: None,
        };
        apps.register(7, second, 93, 12).unwrap();
        let pin = |v: &u8| Ok(*v);
        let first = apps.select(7, scope, APP, pin).unwrap();
        let pending = apps.select(7, scope, APP, pin).unwrap();
        let other = apps.select(7, scope, second, pin).unwrap();
        let (lease, target) = apps.claim(first).unwrap();
        assert_eq!(target, 11);
        assert!(apps.claim(first).is_err());
        lease.recheck().unwrap();
        apps.remove(1);
        apps.register(7, APP, 92, 30).unwrap();
        assert!(apps.claim(pending).is_err());
        assert!(lease.recheck().is_err());
        let (other, target) = apps.claim(other).unwrap();
        assert_eq!(target, 12);
        other.recheck().unwrap();
        apps.clear();
        assert!(other.recheck().is_err());
    }
}
