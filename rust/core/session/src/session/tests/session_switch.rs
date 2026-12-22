//! The reason a client hears when the host restarts for a Windows session switch.
use super::*;

#[test]
fn a_client_that_asked_hears_the_host_restarts_for_a_session_switch() {
    assert_eq!(
        termination_reason_for(true, true, false, false),
        SESSION_SWITCH_TERMINATION
    );
    // Before a failure: Windows took the stream's display away with the session.
    assert_eq!(
        termination_reason_for(true, true, true, false),
        SESSION_SWITCH_TERMINATION
    );
    assert_eq!(
        termination_reason_for(true, true, true, true),
        SESSION_SWITCH_TERMINATION
    );
}

#[test]
fn other_clients_and_other_stops_keep_the_reasons_moonlight_knows() {
    // Stock Moonlight closes quietly on 0x80030023 and would show an unknown code as an error.
    assert_eq!(
        termination_reason_for(true, false, false, false),
        0x8003_0023
    );
    assert_eq!(
        termination_reason_for(false, true, false, false),
        0x8003_0023
    );
    assert_eq!(termination_reason_for(false, true, true, true), 0x800E_9403);
    assert_eq!(
        termination_reason_for(false, true, true, false),
        0x8000_4005
    );
    assert_eq!(
        termination_reason_for(true, false, true, false),
        0x8000_4005
    );
}
