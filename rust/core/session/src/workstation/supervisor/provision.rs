//! One-way transfer of a local approval to the pinned helper. The handle
//! value belongs only to that worker. It is never a host or network handle.

use super::{
    AccountKey, ChildSessions, Command, Launcher, MAX_APPLICATIONS, ProviderError, Result, Status,
    SupervisedDesktop, WorkerStamp, require,
};
use butterpollo_media_policy::workstation::app_video::AppVideo;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalKey {
    id: u64,
    nonce: [u8; 16],
}

impl ApprovalKey {
    pub(super) fn validate(self) -> Result<()> {
        require(self.id != 0 && self.nonce != [0; 16])
    }

    pub fn id(self) -> u64 {
        self.id
    }
}

// A copy of the message does not own the handle. Only the authenticated,
// ordered worker endpoint can consume it, once, in its destination process.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provision {
    pub(super) key: ApprovalKey,
    handle: u64,
    fingerprint: [u8; 32],
    video: AppVideo,
}

impl Provision {
    pub fn new(id: u64, handle: u64, fingerprint: [u8; 32], video: AppVideo) -> Result<Self> {
        let value = Self {
            key: ApprovalKey {
                id,
                nonce: uuid::Uuid::new_v4().into_bytes(),
            },
            handle,
            fingerprint,
            video,
        };
        value.validate()?;
        Ok(value)
    }

    pub(super) fn validate(&self) -> Result<()> {
        self.key.validate()?;
        require(
            self.handle != 0
                && self.handle <= i32::MAX as u64
                && self.handle.is_multiple_of(4)
                && self.fingerprint != [0; 32],
        )?;
        self.video
            .validate()
            .map_err(|_| ProviderError::Unavailable)
    }

    pub fn into_parts(self) -> (u64, u64, [u8; 32], AppVideo) {
        (self.key.id, self.handle, self.fingerprint, self.video)
    }
}

/// Keep tombstones until this pipe ends. A new request sequence cannot
/// resurrect an old ID, reuse a nonce or alias an executable under a new ID.
#[derive(Default)]
pub(super) struct Approvals(BTreeMap<u64, (ApprovalKey, [u8; 32], bool)>);

impl Approvals {
    pub(super) fn insert(&mut self, value: &Provision) -> Result<()> {
        let key = value.key;
        require(
            self.0.len() < MAX_APPLICATIONS
                && !self.0.contains_key(&key.id)
                && self
                    .0
                    .values()
                    .all(|(other, fp, _)| other.nonce != key.nonce && *fp != value.fingerprint),
        )?;
        self.0.insert(key.id, (key, value.fingerprint, true));
        Ok(())
    }

    pub(super) fn current(&self, id: u64) -> Option<ApprovalKey> {
        self.0
            .get(&id)
            .and_then(|(key, _, live)| live.then_some(*key))
    }

    pub(super) fn withdraw(&mut self, key: ApprovalKey) -> Result<()> {
        let (stored, _, live) = self.0.get_mut(&key.id).ok_or(ProviderError::Unavailable)?;
        require(*stored == key && *live)?;
        *live = false;
        Ok(())
    }
}

impl<L: Launcher> SupervisedDesktop<L> {
    pub(super) fn provision_applications(
        &mut self,
        pair: ChildSessions,
        stamp: WorkerStamp,
        account: &AccountKey,
    ) -> Result<()> {
        let ids = self.launcher.application_ids();
        require(ids.len() <= MAX_APPLICATIONS)?;
        for (index, &id) in ids.iter().enumerate() {
            require(id != 0 && !ids[..index].contains(&id))?;
            let worker = self.worker.as_mut().ok_or(ProviderError::Unavailable)?;
            let approval = self.launcher.provision(&worker.handle, id)?;
            require(approval.key.id == id)?;
            self.approvals.insert(&approval)?;
            // An unacknowledged transfer aborts startup. Reap the job during
            // rollback rather than closing a possibly recycled remote handle.
            let key = approval.key;
            require(
                worker.call(Command::ProvisionApplication {
                    approval: Box::new(approval),
                })? == Status::Provisioned { key },
            )?;
            require(&self.check_pair(pair, stamp)? == account)?;
        }
        Ok(())
    }

    pub(in crate::workstation) fn approval(&self, generation: u64, id: u64) -> Option<ApprovalKey> {
        (generation == self.generation)
            .then(|| self.approvals.current(id))
            .flatten()
    }

    pub(in crate::workstation) fn withdraw_application(
        &mut self,
        generation: u64,
        key: ApprovalKey,
    ) -> Result<()> {
        require(self.approval(generation, key.id) == Some(key))?;
        self.approvals.withdraw(key)?;
        // Retire locally before touching the channel, including when a
        // reply goes missing. A lost withdrawal cannot be retried as Start.
        self.launcher.forget_application(key.id);
        if self
            .pending_launch
            .is_some_and(|ticket| ticket.application_id() == key.id)
        {
            self.pending_launch = None;
        }
        let identity = self.session_evidence(generation)?.target;
        let worker = self.worker.as_mut().ok_or(ProviderError::Unavailable)?;
        let result = worker.call(Command::WithdrawApplication { key });
        if !matches!(result, Ok(Status::Withdrawn { key: echo }) if echo == key) {
            self.evidence = None;
            return Err(ProviderError::Unavailable);
        }
        require(self.session_evidence(generation)?.target == identity)
    }
}
