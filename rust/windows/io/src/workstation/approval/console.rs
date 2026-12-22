//! Read-only physical console, signed-in user, and active input desktop guard
//! for a local owner consent prompt on the installed SYSTEM host.
//!
//! [`Console::capture`] and [`Console::recheck`] run on the prompt's UI thread
//! in the active nonzero physical console session (never session 0). They verify
//! without mutating OS state or running full session inventories that the host
//! remains an unimpersonated SYSTEM process on the active physical console, the
//! same signed-in console user remains active (session ID, WTS logon timestamp,
//! SID, and authentication LUID), and the UI thread remains on the interactive
//! `WinSta0` window station and active `Default` input desktop. Any check
//! failure, drift, lock/secure desktop, or wrong-thread call permanently latches
//! loss on the guard.

use super::super::{
    ConnectionStatus, PROTOCOL_CONSOLE, identity, logon_snapshot, query_session_connection,
};
use crate::process;
use anyhow::{Context, Result, anyhow, bail, ensure};
use identity::{DesktopEvidence, observe_desktop, validate_desktop_evidence as validate_desktop};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread::ThreadId,
};
use windows::Win32::System::RemoteDesktop::WTSActive;

#[derive(Clone, PartialEq, Eq)]
struct IdentityEvidence {
    is_system: bool,
    current_session: u32,
    console_session: u32,
    connection_state: ConnectionStatus,
    wts_state_active: bool,
    protocol: u16,
    logon_time: i64,
    account_sid: String,
    logon_luid: u64,
}

#[derive(Clone, PartialEq, Eq)]
struct ConsoleEvidence {
    identity: IdentityEvidence,
    desktop: DesktopEvidence,
}

/// Opaque, same-thread guard pinning the active physical console session,
/// signed-in console user, and live `WinSta0\Default` input desktop while a
/// local owner consent prompt is open.
///
/// Exposes no raw identity fields and permanently fails every subsequent
/// [`Self::recheck`] once any check fails or another thread calls it.
pub(super) struct Console {
    owner: ThreadId,
    evidence: ConsoleEvidence,
    lost: AtomicBool,
}

impl Console {
    /// Capture stable console, user-identity, and active default input-desktop
    /// evidence on the current UI thread.
    pub(super) fn capture() -> Result<Self> {
        Self::capture_with(std::thread::current().id(), observe)
    }

    /// Re-verify on the capturing UI thread that the exact console session,
    /// signed-in user identity, and active `WinSta0\Default` input desktop
    /// remain unchanged. Any failure permanently invalidates this guard.
    pub(super) fn recheck(&self) -> Result<()> {
        self.recheck_with(std::thread::current().id() == self.owner, observe)
    }

    fn capture_with(
        owner: ThreadId,
        mut observe: impl FnMut() -> Result<ConsoleEvidence>,
    ) -> Result<Self> {
        let first = observe()?;
        let second = observe()?;
        validate_recheck(&first, &second)?;
        Ok(Self {
            owner,
            evidence: first,
            lost: AtomicBool::new(false),
        })
    }

    fn recheck_with(
        &self,
        on_owner_thread: bool,
        observe: impl FnOnce() -> Result<ConsoleEvidence>,
    ) -> Result<()> {
        if !on_owner_thread {
            self.lost.store(true, Ordering::Release);
            bail!("workstation approval console guard must stay on its UI thread");
        }
        if self.lost.load(Ordering::Acquire) {
            bail!("workstation approval console trust was already lost");
        }
        let result = observe().and_then(|fresh| validate_recheck(&self.evidence, &fresh));
        if result.is_err() {
            self.lost.store(true, Ordering::Release);
            return result;
        }
        if self.lost.load(Ordering::Acquire) {
            bail!("workstation approval console trust was already lost");
        }
        Ok(())
    }
}

fn valid_session(session: u32) -> bool {
    session != 0 && session != u32::MAX
}

fn validate_identity(identity_evidence: &IdentityEvidence) -> Result<()> {
    ensure!(
        identity_evidence.is_system,
        "workstation approval requires the installed SYSTEM host"
    );
    ensure!(
        valid_session(identity_evidence.current_session)
            && valid_session(identity_evidence.console_session)
            && identity_evidence.current_session == identity_evidence.console_session,
        "workstation approval requires the active physical console session"
    );
    ensure!(
        identity_evidence.connection_state == ConnectionStatus::Active
            && identity_evidence.wts_state_active
            && identity_evidence.protocol == PROTOCOL_CONSOLE,
        "workstation approval requires an active physical console protocol"
    );
    ensure!(
        identity_evidence.logon_time > 0
            && identity_evidence.logon_luid != 0
            && identity::valid_user_sid(&identity_evidence.account_sid),
        "workstation approval requires a verified signed-in console user"
    );
    Ok(())
}

fn validate_evidence(evidence: &ConsoleEvidence) -> Result<()> {
    validate_identity(&evidence.identity)?;
    validate_desktop(&evidence.desktop)
}

fn validate_recheck(expected: &ConsoleEvidence, fresh: &ConsoleEvidence) -> Result<()> {
    validate_evidence(expected)?;
    validate_evidence(fresh)?;
    ensure!(
        fresh == expected,
        "workstation approval console identity or desktop changed"
    );
    Ok(())
}

fn observe_bracketed(
    mut sample_identity: impl FnMut() -> Result<IdentityEvidence>,
    sample_desktop: impl FnOnce() -> DesktopEvidence,
) -> Result<ConsoleEvidence> {
    let before = sample_identity()?;
    validate_identity(&before)?;
    let desktop = sample_desktop();
    validate_desktop(&desktop)?;
    let after = sample_identity()?;
    validate_identity(&after)?;
    ensure!(
        before == after,
        "workstation approval console identity changed during verification"
    );
    Ok(ConsoleEvidence {
        identity: before,
        desktop,
    })
}

fn observe() -> Result<ConsoleEvidence> {
    observe_bracketed(sample_identity, observe_desktop)
}

fn sample_identity() -> Result<IdentityEvidence> {
    identity::ensure_no_thread_impersonation("approval")
        .map_err(|_| anyhow!("workstation approval thread identity is unavailable"))?;
    let is_system = process::is_system();
    ensure!(
        is_system,
        "workstation approval requires the installed SYSTEM host"
    );
    let current_session =
        process::current_session().map_err(|_| anyhow!("cannot read workstation host session"))?;
    let console_session = process::console_session();
    ensure!(
        valid_session(current_session) && current_session == console_session,
        "workstation approval requires the active physical console session"
    );
    let (logon_time, connection_state) = logon_snapshot(current_session)
        .context("workstation console user sign-in is unavailable")?;
    ensure!(
        connection_state == ConnectionStatus::Active && logon_time > 0,
        "workstation console session is not active"
    );
    let (wts_state, protocol) = query_session_connection(current_session)
        .map_err(|_| anyhow!("cannot query workstation console connection"))?;
    let wts_state_active = wts_state == WTSActive;
    ensure!(
        wts_state_active && protocol == PROTOCOL_CONSOLE,
        "workstation approval requires an active physical console protocol"
    );
    let (account_sid, logon_luid) = identity::session_principal(current_session)
        .map_err(|_| anyhow!("cannot identify signed-in console user"))?;
    // Bracket the user-token query against rapid sign-out/sign-in reuse of the
    // same session ID or a concurrent session/impersonation transition.
    ensure!(
        logon_snapshot(current_session) == Some((logon_time, ConnectionStatus::Active))
            && process::current_session()
                .map_err(|_| anyhow!("cannot read workstation host session"))?
                == current_session
            && process::console_session() == console_session
            && process::is_system(),
        "workstation console sign-in changed during verification"
    );
    identity::ensure_no_thread_impersonation("approval")
        .map_err(|_| anyhow!("workstation approval thread identity is unavailable"))?;
    let evidence = IdentityEvidence {
        is_system,
        current_session,
        console_session,
        connection_state,
        wts_state_active,
        protocol,
        logon_time,
        account_sid,
        logon_luid,
    };
    validate_identity(&evidence)?;
    Ok(evidence)
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER_SID: &str = "S-1-5-21-1000-2000-3000-1001";
    const OTHER_SID: &str = "S-1-5-21-1000-2000-3000-1002";

    fn valid_identity() -> IdentityEvidence {
        IdentityEvidence {
            is_system: true,
            current_session: 1,
            console_session: 1,
            connection_state: ConnectionStatus::Active,
            wts_state_active: true,
            protocol: PROTOCOL_CONSOLE,
            logon_time: 133_900_000_000_000_000,
            account_sid: USER_SID.into(),
            logon_luid: 0x0012_3456,
        }
    }

    fn valid_desktop() -> DesktopEvidence {
        DesktopEvidence {
            window_station: Some("WinSta0".into()),
            window_station_visible: true,
            thread_desktop: Some("Default".into()),
            thread_receives_input: true,
            input_desktop: Some("Default".into()),
        }
    }

    fn valid_evidence() -> ConsoleEvidence {
        ConsoleEvidence {
            identity: valid_identity(),
            desktop: valid_desktop(),
        }
    }

    #[test]
    fn identity_policy_requires_system_active_physical_console_and_user() {
        let base = valid_identity();
        validate_identity(&base).unwrap();

        let mut entra = base.clone();
        entra.account_sid = "S-1-12-1-1000-2000-3000-4000".into();
        validate_identity(&entra).unwrap();

        let cases = [
            (
                "not system",
                IdentityEvidence {
                    is_system: false,
                    ..base.clone()
                },
            ),
            (
                "session 0",
                IdentityEvidence {
                    current_session: 0,
                    console_session: 0,
                    ..base.clone()
                },
            ),
            (
                "sentinel session",
                IdentityEvidence {
                    current_session: u32::MAX,
                    console_session: u32::MAX,
                    ..base.clone()
                },
            ),
            (
                "session mismatch",
                IdentityEvidence {
                    current_session: 2,
                    console_session: 1,
                    ..base.clone()
                },
            ),
            (
                "disconnected status",
                IdentityEvidence {
                    connection_state: ConnectionStatus::Disconnected,
                    ..base.clone()
                },
            ),
            (
                "connected status",
                IdentityEvidence {
                    connection_state: ConnectionStatus::Connected,
                    ..base.clone()
                },
            ),
            (
                "inactive wts state",
                IdentityEvidence {
                    wts_state_active: false,
                    ..base.clone()
                },
            ),
            (
                "rdp protocol",
                IdentityEvidence {
                    protocol: 2,
                    ..base.clone()
                },
            ),
            (
                "other protocol",
                IdentityEvidence {
                    protocol: 1,
                    ..base.clone()
                },
            ),
            (
                "zero logon time",
                IdentityEvidence {
                    logon_time: 0,
                    ..base.clone()
                },
            ),
            (
                "negative logon time",
                IdentityEvidence {
                    logon_time: -1,
                    ..base.clone()
                },
            ),
            (
                "zero luid",
                IdentityEvidence {
                    logon_luid: 0,
                    ..base.clone()
                },
            ),
        ];
        for (label, evidence) in cases {
            assert!(validate_identity(&evidence).is_err(), "{label}");
        }

        for bad_sid in [
            "",
            "S-1-5-18",
            "S-1-5-19",
            "S-1-5-20",
            "S-1-5-32-544",
            "S-1-5-80-1",
            "S-1-5-90-0-1",
            "S-1-5-96-0-1",
            "not-a-sid",
        ] {
            let mut evidence = base.clone();
            evidence.account_sid = bad_sid.into();
            assert!(validate_identity(&evidence).is_err(), "rejected sid");
        }
    }

    #[test]
    fn desktop_policy_requires_interactive_winsta0_and_active_default_desktop() {
        let base = valid_desktop();
        validate_desktop(&base).unwrap();

        let mixed_case = DesktopEvidence {
            window_station: Some("winsta0".into()),
            thread_desktop: Some("default".into()),
            input_desktop: Some("DEFAULT".into()),
            ..base.clone()
        };
        validate_desktop(&mixed_case).unwrap();

        let cases = [
            (
                "missing station",
                DesktopEvidence {
                    window_station: None,
                    ..base.clone()
                },
            ),
            (
                "service station",
                DesktopEvidence {
                    window_station: Some("Service-0x0-3e7$".into()),
                    ..base.clone()
                },
            ),
            (
                "hidden station",
                DesktopEvidence {
                    window_station_visible: false,
                    ..base.clone()
                },
            ),
            (
                "missing thread desktop",
                DesktopEvidence {
                    thread_desktop: None,
                    ..base.clone()
                },
            ),
            (
                "thread on secure desktop",
                DesktopEvidence {
                    thread_desktop: Some("Winlogon".into()),
                    ..base.clone()
                },
            ),
            (
                "thread does not receive input",
                DesktopEvidence {
                    thread_receives_input: false,
                    ..base.clone()
                },
            ),
            (
                "unknown input desktop",
                DesktopEvidence {
                    input_desktop: None,
                    ..base.clone()
                },
            ),
            (
                "lock or secure input desktop",
                DesktopEvidence {
                    input_desktop: Some("Winlogon".into()),
                    ..base.clone()
                },
            ),
            (
                "screensaver input desktop",
                DesktopEvidence {
                    input_desktop: Some("Screen-saver".into()),
                    ..base.clone()
                },
            ),
            (
                "other input desktop",
                DesktopEvidence {
                    input_desktop: Some("Default2".into()),
                    ..base.clone()
                },
            ),
        ];
        for (label, desktop) in cases {
            assert!(validate_desktop(&desktop).is_err(), "{label}");
        }
    }

    #[test]
    fn bracketing_and_recheck_reject_mid_check_or_post_capture_changes() {
        let base = valid_evidence();
        let mut calls = 0usize;
        let captured = observe_bracketed(
            || {
                calls += 1;
                Ok(base.identity.clone())
            },
            valid_desktop,
        )
        .unwrap();
        assert_eq!(calls, 2);
        assert!(captured == base);

        let mut step = 0usize;
        assert!(
            observe_bracketed(
                || {
                    step += 1;
                    let mut id = base.identity.clone();
                    if step == 2 {
                        id.logon_luid += 1;
                    }
                    Ok(id)
                },
                valid_desktop,
            )
            .is_err()
        );

        let mut capture_step = 0usize;
        assert!(
            Console::capture_with(std::thread::current().id(), || {
                capture_step += 1;
                let mut evidence = base.clone();
                if capture_step == 2 {
                    evidence.identity.logon_time += 1;
                }
                Ok(evidence)
            })
            .is_err()
        );

        let mutations: [fn(&mut ConsoleEvidence); 6] = [
            |e| {
                e.identity.current_session = 2;
                e.identity.console_session = 2;
            },
            |e| e.identity.logon_time += 1,
            |e| e.identity.account_sid = OTHER_SID.into(),
            |e| e.identity.logon_luid += 1,
            |e| e.desktop.window_station = Some("winsta0".into()),
            |e| e.desktop.input_desktop = Some("Winlogon".into()),
        ];
        for mutate in mutations {
            let mut drifted = base.clone();
            mutate(&mut drifted);
            assert!(validate_recheck(&base, &drifted).is_err());
        }
    }

    #[test]
    fn recheck_enforces_same_thread_and_sticky_loss() {
        let base = valid_evidence();
        let owner = std::thread::current().id();
        let guard = Console::capture_with(owner, || Ok(base.clone())).unwrap();
        guard.recheck_with(true, || Ok(base.clone())).unwrap();

        // Any single failure permanently invalidates the guard, even if a later
        // sample would have matched again.
        let mut drifted = base.clone();
        drifted.desktop.input_desktop = Some("Winlogon".into());
        assert!(guard.recheck_with(true, || Ok(drifted)).is_err());
        let mut called_after_loss = false;
        assert!(
            guard
                .recheck_with(true, || {
                    called_after_loss = true;
                    Ok(base.clone())
                })
                .is_err()
        );
        assert!(!called_after_loss);

        // A wrong-thread call also latches sticky loss on the guard.
        let guard = Console::capture_with(owner, || Ok(base.clone())).unwrap();
        assert!(guard.recheck_with(false, || Ok(base.clone())).is_err());
        let mut called_after_wrong_thread = false;
        assert!(
            guard
                .recheck_with(true, || {
                    called_after_wrong_thread = true;
                    Ok(base.clone())
                })
                .is_err()
        );
        assert!(!called_after_wrong_thread);
    }

    #[test]
    fn errors_never_echo_raw_identities_or_desktop_names() {
        let base = valid_evidence();
        let mut bad_sid = base.identity.clone();
        bad_sid.account_sid = "S-1-5-18".into();
        let mut other_user = base.clone();
        other_user.identity.account_sid = OTHER_SID.into();
        let mut secure = base.desktop.clone();
        secure.input_desktop = Some("Winlogon".into());
        let mut service_station = base.desktop.clone();
        service_station.window_station = Some("Service-0x0-3e7$".into());

        let messages = [
            validate_identity(&bad_sid).unwrap_err().to_string(),
            validate_recheck(&base, &other_user)
                .unwrap_err()
                .to_string(),
            validate_desktop(&secure).unwrap_err().to_string(),
            validate_desktop(&service_station).unwrap_err().to_string(),
        ];
        for message in messages {
            for secret in [
                "S-1-",
                USER_SID,
                OTHER_SID,
                "133900000000000000",
                "123456",
                "Winlogon",
                "Service-0x0-3e7$",
            ] {
                assert!(!message.contains(secret), "error leaked sensitive detail");
            }
        }
    }
}
