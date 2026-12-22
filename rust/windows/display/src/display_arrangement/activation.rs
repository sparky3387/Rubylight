//! Physical display activation lease before capture or mode configuration.

use super::{State, unchanged};
use crate::display::{Snapshot, Topology};
use anyhow::{Result, bail};
use butterpollo_media_policy::topology::Node;
use std::sync::{Mutex, OnceLock};

/// Activate a selected, connected physical target before capture or mode changes.
/// This lease is independent of the later primary/exclusive arrangement.
pub struct Activation;
pub(super) fn activation_state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(Mutex::default)
}
impl Activation {
    pub fn acquire(output: &str) -> Result<Option<Self>> {
        if output.is_empty() {
            return Ok(None);
        }
        let mut state = crate::lock_unpoisoned(activation_state());
        let available = Topology::query_all()?.available_basic_monitors();
        let target = available
            .iter()
            .find(|monitor| monitor.matches(output))
            .ok_or_else(|| anyhow::anyhow!("selected display is not connected"))?;
        if state.users != 0 && state.key == target.device_id {
            state.users += 1;
            return Ok(Some(Self));
        }
        let current = Snapshot::capture()?;
        let pending = if state.users == 0 {
            crate::display_recovery::pending_activation()?
        } else {
            None
        };
        let target_active = current
            .nodes
            .iter()
            .any(|node| node.device_id == target.device_id && node.active);
        if target_active {
            // Adopt a pending crashed/deferred activation of this display instead of
            // returning `None` and letting background recovery switch it off mid-stream.
            if let Some((pending_before, _)) = pending
                && !pending_before
                    .nodes
                    .iter()
                    .any(|node| node.device_id == target.device_id && node.active)
            {
                let applied = current.nodes;
                crate::display_recovery::activation(Some((
                    pending_before.clone(),
                    applied.clone(),
                )))?;
                state.before = Some(pending_before);
                state.applied = applied;
                state.key = target.device_id.clone();
                state.users = 1;
                return Ok(Some(Self));
            }
            return Ok(None);
        }
        if state.users != 0 {
            bail!("another stream owns a different display activation");
        }
        let was_pending = pending.is_some();
        let before = pending
            .map(|(pending_before, _)| pending_before)
            .unwrap_or_else(|| current.clone());
        let mut ids: Vec<_> = current
            .nodes
            .iter()
            .filter(|node| node.active)
            .map(|node| node.device_id.clone())
            .collect();
        ids.push(target.device_id.clone());
        // Record the original layout before allowing Windows to activate a target.
        crate::display_recovery::activation(Some((before.clone(), vec![])))?;
        let applied = (|| -> Result<Vec<Node>> {
            Topology::set_active(&ids)?;
            Topology::query()?.nodes()
        })();
        let applied = match applied {
            Ok(applied) => applied,
            Err(error) => {
                before.restore()?;
                if !was_pending || before.displays_connected() {
                    crate::display_recovery::activation(None)?;
                }
                return Err(error);
            }
        };
        if let Err(error) =
            crate::display_recovery::activation(Some((before.clone(), applied.clone())))
        {
            before.restore()?;
            if !was_pending || before.displays_connected() {
                crate::display_recovery::activation(None)?;
            }
            return Err(error);
        }
        state.before = Some(before);
        state.applied = applied;
        state.key = target.device_id.clone();
        state.users = 1;
        Ok(Some(Self))
    }
}
impl Drop for Activation {
    fn drop(&mut self) {
        let mut state = crate::lock_unpoisoned(activation_state());
        state.users -= 1;
        if state.users != 0 {
            return;
        }
        let mut restored = Ok(());
        for attempt in 0..3 {
            restored = (|| -> Result<()> {
                if unchanged(&state.applied)?
                    && let Some(before) = &state.before
                {
                    before.restore()?;
                }
                crate::display_recovery::activation(None)
            })();
            if restored.is_ok() || attempt == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if let Err(error) = restored {
            tracing::warn!(%error, "display activation restoration remains pending");
        }
        state.before = None;
        state.applied.clear();
        state.key.clear();
    }
}
