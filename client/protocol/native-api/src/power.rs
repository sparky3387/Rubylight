//! `GET /power`, `POST /power/restart`, `POST /power/shutdown` and
//! `POST /power/hibernate`: restart, shut down or hibernate the PC, while the
//! host lists [`crate::feature::POWER_RESTART`],
//! [`crate::feature::POWER_SHUTDOWN`] and [`crate::feature::POWER_HIBERNATE`].
//! `GET /update` and `POST /update/install`: install the host's pending update,
//! while it lists [`crate::feature::UPDATE`].
use serde::{Deserialize, Serialize};

/// What the client asks the PC to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PcPower {
    Restart,
    ShutDown,
    Hibernate,
}

impl PcPower {
    /// The route under `power/`.
    pub fn path(self) -> &'static str {
        match self {
            PcPower::Restart => "power/restart",
            PcPower::ShutDown => "power/shutdown",
            PcPower::Hibernate => "power/hibernate",
        }
    }

    pub fn feature(self) -> &'static str {
        match self {
            PcPower::Restart => crate::feature::POWER_RESTART,
            PcPower::ShutDown => crate::feature::POWER_SHUTDOWN,
            PcPower::Hibernate => crate::feature::POWER_HIBERNATE,
        }
    }
}

/// What the PC said about an accepted restart or shutdown after its 202, in its words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LateRefusal {
    /// Windows refused it, or the PC got busy first: it did not happen.
    Refused(String),
    /// Windows did not confirm it in time: the PC may still restart or shut down.
    Unconfirmed(String),
}

/// Whether one action can run now, and why not.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Availability {
    #[serde(default)]
    pub available: bool,
    /// Plain English the client can show as it is; null when available.
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Power {
    #[serde(default)]
    pub restart: Availability,
    #[serde(default)]
    pub shutdown: Availability,
    #[serde(default)]
    pub hibernate: Availability,
    /// A single-use token for an available POST, null when none is available.
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub token_lifetime_s: u32,
    /// A wired wake target is ready, so a magic packet can likely wake the PC
    /// after a shutdown. Firmware settings Windows can't read may still stop it.
    #[serde(default)]
    pub wake_from_off: bool,
    /// Why this device's last accepted restart or shutdown did not happen
    /// (Windows refused, or the PC got busy before it), null when it did or
    /// after 10 minutes. Another device's refusal is never shown.
    #[serde(default)]
    pub last_refusal: Option<String>,
    /// `last_refusal` is no refusal: Windows did not confirm the request in
    /// time, and the PC may still restart or shut down. Older hosts leave it
    /// out.
    #[serde(default)]
    pub last_refusal_unconfirmed: bool,
}

impl Power {
    pub fn availability(&self, action: PcPower) -> &Availability {
        match action {
            PcPower::Restart => &self.restart,
            PcPower::ShutDown => &self.shutdown,
            PcPower::Hibernate => &self.hibernate,
        }
    }

    /// The token to confirm `action` with, or the host's reason it can't run.
    pub fn token_for(&self, action: PcPower) -> Result<&str, String> {
        let availability = self.availability(action);
        match (&self.token, availability.available) {
            (Some(token), true) => Ok(token),
            _ => Err(availability.reason.clone().unwrap_or_default()),
        }
    }

    /// Why the last accepted request did not go ahead, or may not have; `None` when it did.
    pub fn late_refusal(&self) -> Option<LateRefusal> {
        let said = self.last_refusal.clone().filter(|r| !r.is_empty())?;
        Some(match self.last_refusal_unconfirmed {
            true => LateRefusal::Unconfirmed(said),
            false => LateRefusal::Refused(said),
        })
    }
}

/// The body of `POST /power/restart`, `POST /power/shutdown` and `POST /power/hibernate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PowerRequest {
    pub token: String,
}

/// The answer of an accepted (202) restart, shutdown or hibernate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerAccepted {
    /// `restart`, `shutdown` or `hibernate`.
    pub action: String,
}

/// `GET /update`, and the answer of an accepted (202) `POST /update/install`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    /// The running host's version.
    #[serde(default)]
    pub current_version: String,
    /// The newest release the last check found, null before a check or when
    /// this version is the newest.
    #[serde(default)]
    pub latest_version: Option<String>,
    /// `idle`, `waiting`, `downloading`, `ready`, `installing`, or a phase
    /// from a newer host.
    #[serde(default)]
    pub phase: String,
    /// The host can install updates itself (an installed Windows service).
    #[serde(default)]
    pub install_supported: bool,
    /// Why the last check or install failed, null when it did not.
    #[serde(default)]
    pub error: Option<String>,
    /// Why a device's install waits, for example
    /// `"Living room TV is streaming from this PC."`: it never ends another
    /// device's stream. Null when it does not wait for one; older hosts
    /// leave it out.
    #[serde(default)]
    pub waiting_for: Option<String>,
    /// The queued update is an Install now rather than one that waits for
    /// an idle host. Older hosts leave it out.
    #[serde(default)]
    pub install_now: bool,
}

impl Update {
    /// An update is queued, downloading or installing.
    pub fn in_progress(&self) -> bool {
        matches!(
            self.phase.as_str(),
            "waiting" | "downloading" | "ready" | "installing"
        )
    }

    /// Whether Install now would change nothing: the update installs, or is queued as an
    /// Install now already. An automatic update waiting for an idle PC still takes one.
    pub fn installing_now(&self) -> bool {
        self.phase == "installing" || (self.install_now && self.in_progress())
    }

    /// Following an install to `target`, read after the PC went away: back with nothing under
    /// way and not on `target`, so setup gave up.
    pub fn gave_up(&self, target: &str) -> bool {
        !self.in_progress() && !update_arrived(&self.current_version, target)
    }

    /// The PC's updater failed, in its own words when it gave some.
    pub fn failure(&self) -> Option<Option<&str>> {
        (self.phase == "failed").then(|| self.error.as_deref().filter(|e| !e.is_empty()))
    }

    /// The version to offer, without a leading `v`, when there is one to install.
    pub fn offered(&self) -> Option<&str> {
        let latest = self.latest_version.as_deref()?.trim_start_matches('v');
        (self.install_supported
            && !latest.is_empty()
            && latest != self.current_version.trim_start_matches('v'))
        .then_some(latest)
    }

    /// A copy marked as actively installing (used right after an accepted `install` trigger).
    pub fn installing(&self) -> Self {
        let mut next = self.clone();
        next.phase = "installing".to_owned();
        next.install_now = true;
        next
    }
}

/// Whether the version the PC answers with shows the update arrived: it is back on `target`.
/// Both sides are trimmed and lose one leading `v`.
pub fn update_arrived(running: &str, target: &str) -> bool {
    let bare = |version: &str| {
        let version = version.trim();
        version.strip_prefix('v').unwrap_or(version).to_owned()
    };
    let running = bare(running);
    !running.is_empty() && running == bare(target)
}
