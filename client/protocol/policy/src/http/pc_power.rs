//! Restart and shut down the PC (native `GET /power`, `POST /power/restart` and
//! `/power/shutdown`), and install the host's pending update (`GET /update`,
//! `POST /update/install`), offered while the host lists the features `power.restart`,
//! `power.shutdown` and `update`.
//!
//! Restart and Shut down spend a single-use token from `GET /power`, valid 30 s, as Sleep PC
//! does on `/power-actions/v1`. The host refuses while anything runs on the PC and says what,
//! naming the device that streams; the refusal's message is shown as it is.

use super::Error;
pub use super::native_api::feature::{
    POWER_RESTART as FEATURE_RESTART, POWER_SHUTDOWN as FEATURE_SHUTDOWN, UPDATE as FEATURE_UPDATE,
};
pub use super::native_api::power::{
    Availability as PowerAvailability, LateRefusal, PcPower, Power as PcPowerOffer, PowerRequest,
    Update as HostUpdate, update_arrived,
};
use std::time::Duration;

/// A token older than this is asked for again before it is spent: the PC keeps it 30 s.
pub const POWER_TOKEN_REFRESH: Duration = Duration::from_secs(25);

/// The host's own words for a refused power or update request, to show as they are; `None`
/// when the answer carries none, so the client words the error itself.
pub fn host_words(error: &Error) -> Option<String> {
    error
        .api_error()
        .map(|api| api.message.clone())
        .filter(|m| !m.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offer_reads_as_the_host_writes_it_and_ignores_newer_fields() {
        let offer: PcPowerOffer = serde_json::from_str(
            r#"{"restart":{"available":true,"reason":null},"shutdown":{"available":true,"reason":null},
                "token":"ab","token_lifetime_s":30,"wake_from_off":false,"last_refusal":null,"later":1}"#,
        )
        .unwrap();
        assert_eq!(offer.token_for(PcPower::Restart), Ok("ab"));
        assert!(!offer.wake_from_off);
        let busy: PcPowerOffer = serde_json::from_str(
            r#"{"restart":{"available":false,"reason":"TV is streaming from this PC."},
                "shutdown":{"available":false,"reason":"TV is streaming from this PC."},"token":null}"#,
        )
        .unwrap();
        assert_eq!(
            busy.token_for(PcPower::ShutDown),
            Err("TV is streaming from this PC.".into())
        );
        // A token without availability is not spent.
        let odd = PcPowerOffer {
            token: Some("ab".into()),
            ..Default::default()
        };
        assert!(odd.token_for(PcPower::Restart).is_err());
        assert_eq!(
            (
                PcPower::Restart.path(),
                PcPower::ShutDown.feature(),
                PcPower::Hibernate.path(),
                PcPower::Hibernate.feature()
            ),
            (
                "power/restart",
                "power.shutdown",
                "power/hibernate",
                "power.hibernate"
            )
        );
        // Older hosts omit `hibernate`, which decodes as unavailable; newer hosts populate it.
        assert!(offer.token_for(PcPower::Hibernate).is_err());
        let with_hib: PcPowerOffer = serde_json::from_str(
            r#"{"restart":{"available":false,"reason":"Restart and shut down PC is off for this device."},
                "shutdown":{"available":false,"reason":"Restart and shut down PC is off for this device."},
                "hibernate":{"available":true,"reason":null},"token":"cd","wake_from_off":true}"#,
        )
        .unwrap();
        assert_eq!(with_hib.token_for(PcPower::Hibernate), Ok("cd"));
        assert!(with_hib.token_for(PcPower::Restart).is_err());
    }

    #[test]
    fn an_update_is_offered_only_when_newer_and_installable() {
        let update = |latest: Option<&str>, supported| HostUpdate {
            current_version: "3.3.0".into(),
            latest_version: latest.map(Into::into),
            phase: "idle".into(),
            install_supported: supported,
            ..Default::default()
        };
        assert_eq!(update(Some("v3.4.0"), true).offered(), Some("3.4.0"));
        assert_eq!(update(Some("v3.4.0"), false).offered(), None);
        assert_eq!(update(None, true).offered(), None);
        assert_eq!(update(Some("3.3.0"), true).offered(), None);
        assert!(update_arrived("3.4.0", "v3.4.0"));
        assert!(!update_arrived("3.3.0", "3.4.0"));
        assert!(!update_arrived("", "3.4.0"));
    }

    #[test]
    fn an_arrival_trims_both_sides_and_drops_one_leading_v() {
        assert!(update_arrived(" v3.4.0\n", " 3.4.0 "));
        assert!(update_arrived("3.4.0", "v3.4.0\n"));
        assert!(!update_arrived("vv3.4.0", "3.4.0"));
        assert!(!update_arrived("3.4.0", "vv3.4.0"));
        assert!(!update_arrived(" v ", "v"));
    }

    #[test]
    fn a_late_answer_is_a_refusal_unless_the_host_says_it_is_unconfirmed() {
        let read = |json: &str| {
            serde_json::from_str::<PcPowerOffer>(json)
                .unwrap()
                .late_refusal()
        };
        let said = "Windows did not confirm the request in time; the PC may still restart: process timed out";
        assert_eq!(
            read(&format!(
                r#"{{"last_refusal":"{said}","last_refusal_unconfirmed":true}}"#
            )),
            Some(LateRefusal::Unconfirmed(said.into()))
        );
        let refused = "Windows refused to restart the PC: no (exit code 1191)";
        assert_eq!(
            read(&format!(
                r#"{{"last_refusal":"{refused}","last_refusal_unconfirmed":false}}"#
            )),
            Some(LateRefusal::Refused(refused.into()))
        );
        // An older host leaves the field out: a refusal, as before.
        assert_eq!(
            read(&format!(r#"{{"last_refusal":"{said}"}}"#)),
            Some(LateRefusal::Refused(said.into()))
        );
        assert_eq!(
            read(r#"{"last_refusal":"","last_refusal_unconfirmed":true}"#),
            None
        );
        assert_eq!(read(r#"{"last_refusal":null}"#), None);
    }

    #[test]
    fn an_update_reads_its_phase_failure_and_wait() {
        let read: HostUpdate = serde_json::from_str(
            r#"{"current_version":"3.3.0","latest_version":"v3.4.0","phase":"ready","install_supported":true,
                "error":null,"waiting_for":"TV is streaming from this PC."}"#,
        )
        .unwrap();
        assert!(read.in_progress());
        assert_eq!(
            read.waiting_for.as_deref(),
            Some("TV is streaming from this PC.")
        );
        assert_eq!(read.failure(), None);
        let phase = |phase: &str, error: Option<&str>| HostUpdate {
            phase: phase.into(),
            error: error.map(Into::into),
            ..Default::default()
        };
        assert!(!phase("idle", None).in_progress() && !phase("failed", None).in_progress());
        assert_eq!(
            phase("failed", Some("Installer verification failed")).failure(),
            Some(Some("Installer verification failed"))
        );
        assert_eq!(phase("failed", None).failure(), Some(None));
        // An older host: no wait reported.
        let older: HostUpdate =
            serde_json::from_str(r#"{"current_version":"3.3.0","phase":"idle"}"#).unwrap();
        assert_eq!(older.waiting_for, None);
        assert!(!older.install_now);
    }

    #[test]
    fn install_now_is_offered_again_until_it_installs_or_is_queued_as_one() {
        let update = |phase: &str, install_now: bool| HostUpdate {
            phase: phase.into(),
            install_now,
            ..Default::default()
        };
        // An automatic update waiting for an idle PC: Install now still helps.
        for phase in ["waiting", "downloading", "ready"] {
            assert!(!update(phase, false).installing_now(), "{phase}");
            assert!(update(phase, true).installing_now(), "{phase}");
        }
        assert!(update("installing", false).installing_now());
        assert!(!update("idle", true).installing_now() && !update("failed", true).installing_now());
        let read: HostUpdate = serde_json::from_str(
            r#"{"current_version":"3.3.0","phase":"ready","install_now":true}"#,
        )
        .unwrap();
        assert!(read.installing_now());
    }

    #[test]
    fn setup_gave_up_once_the_pc_is_back_on_another_version_with_nothing_under_way() {
        let update = |current: &str, phase: &str| HostUpdate {
            current_version: current.into(),
            phase: phase.into(),
            ..Default::default()
        };
        assert!(update("3.3.0", "idle").gave_up("3.4.0"));
        assert!(!update("3.3.0", "installing").gave_up("3.4.0"));
        assert!(!update("v3.4.0", "idle").gave_up("3.4.0"));
    }

    #[test]
    fn a_refusal_shows_the_hosts_words() {
        let body = r#"{"error":{"code":"host_in_use","message":"TV is streaming from this PC.","setting":null,"retry_after_ms":null}}"#;
        let error = Error::Api {
            status: 409,
            error: Box::new(
                serde_json::from_str::<super::super::native_api::error::ErrorBody>(body)
                    .unwrap()
                    .error,
            ),
        };
        assert_eq!(
            host_words(&error).as_deref(),
            Some("TV is streaming from this PC.")
        );
        assert_eq!(host_words(&Error::NotFound("/x".into())), None);
    }
}
