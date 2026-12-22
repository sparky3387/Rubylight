//! Select the host's background game provider before replacing any stream.
//! Co-op entries always use their own helper. An unavailable provider never
//! changes this choice or turns a background game into a desktop stream.
use serde::Serialize;

pub use butterpollo_config::config::{
    BACKGROUND_MODE_KEY as KEY, retired_background_mode as retired_background,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Workstation,
    // Retain the /api/coop wire name for existing clients. The setting
    // uses a distinct value to distinguish it from past automatic writes.
    Nucleus,
}

pub const UNAVAILABLE: &str = "Workstation background games are unavailable in this build. Rubylight cannot verify separate game audio and controllers in an isolated Windows session. For supported games, select Co-op helper on the PC under All settings › Games › Play together › Background game mode and save.";
pub const INVALID: &str = "Choose Workstation or Co-op helper under All settings › Games › Play together › Background game mode.";

pub fn parse(text: &str) -> Result<Mode, String> {
    match text.trim().to_ascii_lowercase().as_str() {
        "" | "workstation" => Ok(Mode::Workstation),
        "coop_helper" => Ok(Mode::Nucleus),
        // Also cover a configuration read before migration.
        other if retired_background(other) => Ok(Mode::Workstation),
        other => Err(format!("{KEY} = {other} is not a mode. {INVALID}")),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Decision {
    pub mode: Option<Mode>,
    pub label: &'static str,
    pub reason: &'static str,
}

impl Decision {
    pub fn for_setting(value: &str, workstation_ready: bool) -> Self {
        let mode = parse(value).ok();
        let (label, reason) = match mode {
            Some(Mode::Workstation) => (
                "Workstation",
                if workstation_ready {
                    "Background games run in an isolated Windows session."
                } else {
                    UNAVAILABLE
                },
            ),
            Some(Mode::Nucleus) => (
                "Co-op helper",
                "The PC owner selected the co-op helper for background games.",
            ),
            None => ("Invalid background game mode", INVALID),
        };
        Self {
            mode,
            label,
            reason,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_explicit_helper_choice_can_use_it() {
        for value in [
            "",
            " WorkStation ",
            "auto",
            " Child_Session ",
            "virtual_display",
            " NUCLEUS ",
        ] {
            assert_eq!(parse(value), Ok(Mode::Workstation));
            let blocked = Decision::for_setting(value, false);
            assert_eq!(blocked.mode, Some(Mode::Workstation));
            assert_eq!(blocked.reason, UNAVAILABLE);
            assert!(blocked.reason.contains("unavailable in this build"));
            assert!(blocked.reason.contains("audio and controllers"));
            assert!(blocked.reason.contains("select Co-op helper"));
            assert!(blocked.reason.contains("Background game mode and save"));
            assert_ne!(Decision::for_setting(value, true).reason, UNAVAILABLE);
        }
        for value in ["coop_helper", " COOP_HELPER "] {
            assert_eq!(parse(value), Ok(Mode::Nucleus));
            assert_eq!(
                Decision::for_setting(value, false).mode,
                Some(Mode::Nucleus)
            );
        }
        assert!(parse("rdp").is_err());
        assert_eq!(Decision::for_setting("rdp", true).mode, None);
    }
}
