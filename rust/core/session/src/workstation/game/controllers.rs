//! Negative evidence about Windows game controller visibility. A session
//! property is neither exclusive ownership nor proof of input delivery.
//! In particular, Raw Input can omit devices redirected over RDP.

use serde::Serialize;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Exposure {
    Unknown,
    Changed,
    Unrestricted,
    OtherSession,
    UnmappedXinput,
    SessionScoped,
    NoneVisible,
}

impl Exposure {
    /// An independent input provider must still prove the actual route.
    /// This check can only veto an otherwise approved game launch.
    pub fn blocks_launch(self) -> bool {
        !matches!(self, Self::NoneVisible | Self::SessionScoped)
    }

    /// Each entry is one visible game control collection. None means a
    /// positively missing session property. A failed query must instead
    /// discard the observation and return Unknown.
    pub fn classify(
        session: u32,
        sessions: impl IntoIterator<Item = Option<u32>>,
        xinput_present: bool,
    ) -> Self {
        if matches!(session, 0 | u32::MAX) {
            return Self::Unknown;
        }
        let mut result = if xinput_present {
            Self::UnmappedXinput
        } else {
            Self::NoneVisible
        };
        for owner in sessions {
            match owner {
                None => return Self::Unrestricted,
                Some(id) if id != session => result = Self::OtherSession,
                Some(_) if result == Self::NoneVisible => result = Self::SessionScoped,
                _ => {}
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::Exposure::{self, *};

    #[test]
    fn only_a_restricted_collection_contributes_session_evidence() {
        for session in [0, u32::MAX] {
            assert_eq!(Exposure::classify(session, [None], false), Unknown);
        }
        assert_eq!(Exposure::classify(3, [], false), NoneVisible);
        assert_eq!(
            Exposure::classify(3, [Some(3), Some(3)], false),
            SessionScoped
        );
        // Zero restricts access to services. It is not a missing property.
        for other in [0, 1, u32::MAX] {
            for xinput in [false, true] {
                assert_eq!(
                    Exposure::classify(3, [Some(other), Some(3)], xinput),
                    OtherSession
                );
                for owners in [[Some(other), None, Some(3)], [None, Some(other), Some(3)]] {
                    assert_eq!(Exposure::classify(3, owners, xinput), Unrestricted);
                }
            }
        }
    }

    #[test]
    fn ambiguous_or_shared_controls_veto_an_otherwise_approved_game() {
        for state in [Unknown, Changed, Unrestricted, OtherSession, UnmappedXinput] {
            assert!(state.blocks_launch());
        }
        assert!(!NoneVisible.blocks_launch());
        assert!(!SessionScoped.blocks_launch());
    }

    #[test]
    fn xinput_slot_numbers_never_inherit_an_unrelated_hid_restriction() {
        assert_eq!(Exposure::classify(3, [], true), UnmappedXinput);
        assert_eq!(Exposure::classify(3, [Some(3)], true), UnmappedXinput);
        assert_eq!(Exposure::classify(3, [None], true), Unrestricted);
    }
}
