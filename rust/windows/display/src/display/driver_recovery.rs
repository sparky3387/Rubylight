//! Bounded recovery of this driver's failed devnode. A transport error alone never
//! authorizes restarting a device: PnP must identify our exact stopped, failed driver.

use super::*;
use butterpollo_win_pnp::{self as pnp, EnumScope, RestartOutcome};
use std::sync::{Mutex, mpsc};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;

const DISPLAY_CLASS: GUID = GUID::from_u128(0x4d36e968_e325_11ce_bfc1_08002be10318);

const COOLDOWN: Duration = Duration::from_secs(60);
const PROBE_INTERVAL: Duration = Duration::from_secs(5);
const MAX_ATTEMPTS: u8 = 3;

#[derive(Default)]
struct Budget {
    attempts: u8,
    last_attempt: Option<Instant>,
}
impl Budget {
    fn available(&self, now: Instant) -> bool {
        self.attempts < MAX_ATTEMPTS
            && self
                .last_attempt
                .is_none_or(|last| now.duration_since(last) >= COOLDOWN)
    }
    fn attempted(&mut self, now: Instant) {
        self.attempts += 1;
        self.last_attempt = Some(now);
    }
    fn healthy(&mut self, now: Instant) {
        // A brief reopening followed by failure must not grant an endless restart loop.
        if self
            .last_attempt
            .is_some_and(|last| now.duration_since(last) >= COOLDOWN)
        {
            *self = Self::default();
        }
    }
}

#[derive(Default)]
struct Recovery {
    budget: Budget,
    probe_after: Option<Instant>,
    worker: Option<mpsc::Receiver<Outcome>>,
}
struct Outcome {
    attempted: bool,
    result: Result<()>,
}
static RECOVERY: Mutex<Recovery> = Mutex::new(Recovery {
    budget: Budget {
        attempts: 0,
        last_attempt: None,
    },
    probe_after: None,
    worker: None,
});

pub fn healthy() {
    let mut recovery = crate::lock_unpoisoned(&RECOVERY);
    recovery.budget.healthy(Instant::now());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecoveryState {
    /// A recovery worker is running in the background.
    InFlight,
    /// The recovery worker confirmed a failed driver restart; PnP arrival may follow.
    Restarted,
    /// No driver restart occurred (missing/disabled driver, failed restart, or cooldown).
    NotRestarted,
}

/// Never waits for native SetupAPI. One worker may remain in flight if Windows is
/// stuck; subsequent heartbeats cannot spawn another or block behind it.
pub(super) fn request() -> RecoveryState {
    let mut recovery = crate::lock_unpoisoned(&RECOVERY);
    let now = Instant::now();
    if let Some(worker) = &recovery.worker {
        match worker.try_recv() {
            Ok(outcome) => {
                recovery.worker = None;
                if outcome.attempted {
                    recovery.budget.attempted(now);
                }
                let restarted = outcome.attempted && outcome.result.is_ok();
                match outcome.result {
                    Ok(()) if outcome.attempted => {
                        tracing::info!("requested recovery of failed Rubylight display driver")
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Rubylight display driver recovery did not complete")
                    }
                    _ => {}
                }
                recovery.probe_after = Some(now + PROBE_INTERVAL);
                return if restarted {
                    RecoveryState::Restarted
                } else {
                    RecoveryState::NotRestarted
                };
            }
            Err(mpsc::TryRecvError::Empty) => return RecoveryState::InFlight,
            Err(mpsc::TryRecvError::Disconnected) => {
                recovery.worker = None;
                recovery.budget.attempted(now);
                tracing::warn!("Rubylight display driver recovery worker stopped unexpectedly");
                return RecoveryState::NotRestarted;
            }
        }
    }
    if !recovery.budget.available(now) || recovery.probe_after.is_some_and(|next| now < next) {
        return RecoveryState::NotRestarted;
    }
    let (sender, receiver) = mpsc::channel();
    match std::thread::Builder::new()
        .name("vdisplay-recovery".into())
        .spawn(move || {
            let mut attempted = false;
            let result = restart_failed_driver(&mut attempted);
            let _ = sender.send(Outcome { attempted, result });
        }) {
        Ok(_) => {
            recovery.worker = Some(receiver);
            RecoveryState::InFlight
        }
        Err(error) => {
            recovery.probe_after = Some(now + PROBE_INTERVAL);
            tracing::warn!(%error, "could not start display driver recovery worker");
            RecoveryState::NotRestarted
        }
    }
}

fn eligible(
    hardware_ids: &[String],
    service: &str,
    status: CM_DEVNODE_STATUS_FLAGS,
    problem: CM_PROB,
) -> bool {
    hardware_ids
        .iter()
        .any(|id| id.eq_ignore_ascii_case(rubylight_vdisplay_proto::HARDWARE_ID))
        && service.eq_ignore_ascii_case("WUDFRd")
        && status.contains(DN_HAS_PROBLEM)
        && !status.contains(DN_STARTED)
        && matches!(
            problem,
            CM_PROB_FAILED_START | CM_PROB_FAILED_ADD | CM_PROB_FAILED_POST_START
        )
}

/// Our device is installed but switched off (Device Manager, or a policy):
/// that is a choice, not a missing driver. `eligible` refuses the same
/// problems, so no restart or reinstall overrides it either.
fn switched_off(
    hardware_ids: &[String],
    status: CM_DEVNODE_STATUS_FLAGS,
    problem: CM_PROB,
) -> bool {
    hardware_ids
        .iter()
        .any(|id| id.eq_ignore_ascii_case(rubylight_vdisplay_proto::HARDWARE_ID))
        && status.contains(DN_HAS_PROBLEM)
        && matches!(problem, CM_PROB_DISABLED | CM_PROB_DISABLED_SERVICE)
}

/// Whether a devnode of our driver exists and is switched off. Its interface
/// is not there to open, so `virtual_display_available` calls it missing.
/// Anything this cannot read counts as not switched off.
pub fn disabled() -> bool {
    let Ok((set, candidates, _)) = pnp::enumerate_present_candidates(
        EnumScope::ClassGuid(DISPLAY_CLASS),
        256,
        rubylight_vdisplay_proto::HARDWARE_ID,
    ) else {
        return false;
    };
    candidates.iter().any(|device| {
        let Ok(ids) = pnp::registry_strings(set.raw(), device, SPDRP_HARDWAREID) else {
            return false;
        };
        pnp::devnode_status(device.DevInst)
            .is_ok_and(|(status, problem)| switched_off(&ids, status, problem))
    })
}

fn failed(set: HDEVINFO, device: &SP_DEVINFO_DATA) -> Result<bool> {
    let ids = pnp::registry_strings(set, device, SPDRP_HARDWAREID)?;
    // Most display adapters are physical GPUs; do not inspect or act on them further.
    if !pnp::has_hardware_id(&ids, rubylight_vdisplay_proto::HARDWARE_ID) {
        return Ok(false);
    }
    let service = pnp::registry_strings(set, device, SPDRP_SERVICE)?
        .into_iter()
        .next()
        .unwrap_or_default();
    let (status, problem) = pnp::devnode_status(device.DevInst).map_err(|code| {
        anyhow::anyhow!("cannot inspect Rubylight display driver state ({})", code.0)
    })?;
    Ok(eligible(&ids, &service, status, problem))
}

fn restart_failed_driver(attempted: &mut bool) -> Result<()> {
    // The display setup class contains adapter devices, not the physical monitor class.
    let (set, candidates, complete) = pnp::enumerate_present_candidates(
        EnumScope::ClassGuid(DISPLAY_CLASS),
        256,
        rubylight_vdisplay_proto::HARDWARE_ID,
    )?;
    // Never choose arbitrarily between multiple installations.
    if !complete || candidates.len() != 1 {
        return Ok(());
    }
    match pnp::restart_verified_devnode(set.raw(), &candidates[0], failed, attempted)? {
        RestartOutcome::NotEligible | RestartOutcome::Restarted => Ok(()),
        RestartOutcome::RequiresSetupOrReboot => {
            anyhow::bail!("Rubylight display driver requires setup or a Windows restart")
        }
        RestartOutcome::DeferredUntilReboot => {
            anyhow::bail!("Windows deferred display driver recovery until restart")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovery_requires_our_stopped_failed_driver() {
        let own = vec![rubylight_vdisplay_proto::HARDWARE_ID.to_owned()];
        for problem in [
            CM_PROB_FAILED_START,
            CM_PROB_FAILED_ADD,
            CM_PROB_FAILED_POST_START,
        ] {
            assert!(eligible(&own, "WUDFRd", DN_HAS_PROBLEM, problem));
            assert!(!eligible(
                &own,
                "WUDFRd",
                DN_HAS_PROBLEM | DN_STARTED,
                problem
            ));
            assert!(!eligible(
                &own,
                "WUDFRd",
                CM_DEVNODE_STATUS_FLAGS::default(),
                problem
            ));
            assert!(!eligible(
                &[r"PCI\VEN_1002".into()],
                "WUDFRd",
                DN_HAS_PROBLEM,
                problem
            ));
            assert!(!eligible(&own, "other", DN_HAS_PROBLEM, problem));
            // UmdfService is the user-mode driver name; SPDRP_SERVICE names its reflector.
            assert!(!eligible(
                &own,
                "RubylightVDisplay",
                DN_HAS_PROBLEM,
                problem
            ));
        }
        for problem in [
            CM_PROB::default(),
            CM_PROB_DISABLED,
            CM_PROB_DISABLED_SERVICE,
            CM_PROB_NEED_RESTART,
            CM_PROB_FAILED_INSTALL,
        ] {
            assert!(!eligible(&own, "WUDFRd", DN_HAS_PROBLEM, problem));
        }
    }
    #[test]
    fn a_device_the_user_switched_off_is_not_a_missing_driver() {
        let own = vec![rubylight_vdisplay_proto::HARDWARE_ID.to_owned()];
        for problem in [CM_PROB_DISABLED, CM_PROB_DISABLED_SERVICE] {
            assert!(switched_off(&own, DN_HAS_PROBLEM, problem));
            // Neither switched off nor ours.
            assert!(!switched_off(
                &own,
                CM_DEVNODE_STATUS_FLAGS::default(),
                problem
            ));
            assert!(!switched_off(
                &[r"PCI\VEN_1002".into()],
                DN_HAS_PROBLEM,
                problem
            ));
            // The restart path stays out of it too.
            assert!(!eligible(&own, "WUDFRd", DN_HAS_PROBLEM, problem));
        }
        // A failed or healthy device is a different case.
        for problem in [
            CM_PROB::default(),
            CM_PROB_FAILED_START,
            CM_PROB_NEED_RESTART,
        ] {
            assert!(!switched_off(&own, DN_HAS_PROBLEM, problem));
        }
    }
    #[test]
    fn restarts_have_a_cooldown_and_stop_after_three_failures() {
        let mut budget = Budget::default();
        let start = Instant::now();
        for attempt in 0..MAX_ATTEMPTS {
            let now = start + COOLDOWN * u32::from(attempt);
            assert!(budget.available(now));
            budget.attempted(now);
            budget.healthy(now + Duration::from_secs(1));
            assert!(!budget.available(now + Duration::from_secs(1)));
        }
        assert!(!budget.available(start + COOLDOWN * 10));
        budget.healthy(start + COOLDOWN * 10);
        assert!(budget.available(start + COOLDOWN * 10));
    }
}
