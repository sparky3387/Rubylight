//! Workstation-only RecoveryJournalV2. A resource is released only by its
//! original owner and generation, with an atomic compare against desired.
//! No path, command, credential or serialized device handle is replayed.
use anyhow::{Result, ensure};
use butterpollo_session::state::write_json;
use serde::{Deserialize, Serialize};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Desktop,
    Display,
    Audio,
    Limiter,
    Peripheral,
    Media,
    Input,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mutation {
    pub owner: String,
    pub generation: u64,
    pub step: Step,
    pub resource: String,
    pub previous: serde_json::Value,
    pub desired: serde_json::Value,
}

/// A trusted local implementation must check ownership, generation and
/// current value together. Never turn ambiguous state into AlreadyReleased.
pub trait Recovery {
    fn restore_if_owned(&self, mutation: &Mutation) -> Result<Outcome>;
}
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Restored,
    AlreadyReleased,
    ChangedByUser,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Records {
    version: u8,
    pending: Vec<Mutation>,
}

pub struct RecoveryJournalV2 {
    path: PathBuf,
    records: Records,
}

impl RecoveryJournalV2 {
    pub fn open(profile: &Path) -> Result<Self> {
        let path = profile.join("workstation-recovery-v2.json");
        let records: Records = match std::fs::read(&path) {
            Ok(bytes) => {
                ensure!(
                    bytes.len() <= 1024 * 1024,
                    "Work recovery journal too large"
                );
                serde_json::from_slice(&bytes)?
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Records {
                version: 2,
                pending: vec![],
            },
            Err(e) => return Err(e.into()),
        };
        ensure!(
            records.version == 2
                && records.pending.len() <= 256
                && records.pending.iter().all(valid),
            "ambiguous Work recovery journal"
        );
        Ok(Self { path, records })
    }

    pub fn checkpoint(&self) -> usize {
        self.records.pending.len()
    }

    /// The provider lists changes in actual dependency order. A failure at
    /// any point, including before the first write, can use the same unwind.
    pub fn prepare(&mut self, generation: u64, changes: Vec<Mutation>) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        ensure!(
            changes
                .iter()
                .all(|m| valid(m) && m.generation == generation)
                && self.checkpoint() + changes.len() <= 256,
            "invalid Work mutation"
        );
        let old = self.checkpoint();
        self.records.pending.extend(changes);
        let saved = (|| -> Result<()> {
            ensure!(
                serde_json::to_vec_pretty(&self.records)?.len() < 1024 * 1024,
                "Work journal full"
            );
            write_json(&self.path, &self.records)
        })();
        if saved.is_err() {
            self.records.pending.truncate(old)
        }
        saved
    }

    pub fn unwind(
        &mut self,
        checkpoint: usize,
        resources: &(impl Recovery + ?Sized),
    ) -> Result<()> {
        ensure!(
            checkpoint <= self.checkpoint(),
            "invalid recovery checkpoint"
        );
        self.restore(checkpoint, resources, |_| true)
    }

    /// Remote attachments are shorter lived than their desktop. Keep the
    /// private desktop, display and isolated OS audio endpoint on detach.
    pub(super) fn release(
        &mut self,
        generation: u64,
        effects: butterpollo_session::workstation::Effects,
        resources: &(impl Recovery + ?Sized),
    ) -> Result<()> {
        self.restore(0, resources, |m| {
            m.generation == generation
                && match m.step {
                    Step::Input => effects.release_input,
                    Step::Media => effects.stop_media,
                    Step::Peripheral => effects.detach_peripherals,
                    _ => false,
                }
        })
    }

    fn restore(
        &mut self,
        checkpoint: usize,
        resources: &(impl Recovery + ?Sized),
        selected: impl Fn(&Mutation) -> bool,
    ) -> Result<()> {
        for index in (checkpoint..self.checkpoint()).rev() {
            let item = &self.records.pending[index];
            if !selected(item) {
                continue;
            }
            resources.restore_if_owned(item)?;
            let done = self.records.pending.remove(index);
            if let Err(e) = write_json(&self.path, &self.records) {
                self.records.pending.insert(index, done);
                return Err(e);
            }
        }
        Ok(())
    }
}
fn valid(m: &Mutation) -> bool {
    m.generation != 0
        && [&m.owner, &m.resource]
            .into_iter()
            .all(|v| !v.trim().is_empty() && v.len() <= 256 && !v.chars().any(char::is_control))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    struct Device(RefCell<Vec<Step>>, RefCell<u32>);
    impl Recovery for Device {
        fn restore_if_owned(&self, m: &Mutation) -> Result<Outcome> {
            self.0.borrow_mut().push(m.step);
            if m.desired != *self.1.borrow() {
                return Ok(Outcome::ChangedByUser);
            }
            *self.1.borrow_mut() = m.previous.as_u64().unwrap() as u32;
            Ok(Outcome::Restored)
        }
    }
    #[test]
    fn partial_release_survives_failure_and_keeps_desktop_until_end() {
        use butterpollo_session::workstation::Effects;
        struct Busy;
        impl Recovery for Busy {
            fn restore_if_owned(&self, _: &Mutation) -> Result<Outcome> {
                anyhow::bail!("busy")
            }
        }
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let mut j = RecoveryJournalV2::open(&dir).unwrap();
        let change = |step, previous: u32| Mutation {
            step,
            owner: "owned".into(),
            generation: 1,
            resource: "private".into(),
            previous: previous.into(),
            desired: (previous + 1).into(),
        };
        j.prepare(
            1,
            vec![
                change(Step::Desktop, 1),
                change(Step::Peripheral, 2),
                change(Step::Input, 3),
            ],
        )
        .unwrap();
        let effects = Effects {
            release_input: true,
            detach_peripherals: true,
            ..Default::default()
        };
        assert!(j.release(1, effects, &Busy).is_err());
        let mut j = RecoveryJournalV2::open(&dir).unwrap();
        let dev = Device(RefCell::default(), RefCell::new(4));
        j.release(2, effects, &dev).unwrap();
        assert_eq!(j.checkpoint(), 3);
        j.release(1, effects, &dev).unwrap();
        assert_eq!(*dev.0.borrow(), [Step::Input, Step::Peripheral]);
        let mut j = RecoveryJournalV2::open(&dir).unwrap();
        assert_eq!(j.checkpoint(), 1);
        j.unwind(0, &dev).unwrap();
        assert_eq!(*dev.1.borrow(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn crash_reverses_dependencies_and_preserves_a_later_user_change() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let change = |step, previous: u32| Mutation {
            step,
            owner: "owned".into(),
            generation: 2,
            resource: "private".into(),
            previous: previous.into(),
            desired: (previous + 1).into(),
        };
        let mut j = RecoveryJournalV2::open(&dir).unwrap();
        j.prepare(2, vec![change(Step::Display, 1), change(Step::Media, 2)])
            .unwrap();
        drop(j);
        let dev = Device(RefCell::default(), RefCell::new(3));
        let mut j = RecoveryJournalV2::open(&dir).unwrap();
        j.unwind(0, &dev).unwrap();
        assert_eq!(*dev.0.borrow(), [Step::Media, Step::Display]);
        assert_eq!(*dev.1.borrow(), 1);
        j.prepare(2, vec![change(Step::Display, 1)]).unwrap();
        *dev.1.borrow_mut() = 99;
        j.unwind(0, &dev).unwrap();
        RecoveryJournalV2::open(&dir)
            .unwrap()
            .unwind(0, &dev)
            .unwrap();
        assert_eq!(*dev.1.borrow(), 99);
        assert_eq!(dev.0.borrow().len(), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
