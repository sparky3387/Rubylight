use super::repair_target;

#[test]
fn a_dead_dwm_is_replaced_by_the_console_sessions() {
    // The id a closed session's dwm left behind (the "I forgot my PIN" session).
    assert_eq!(repair_target(Some(13252), &[(2720, 1)], 1), Some(2720));
}

#[test]
fn the_console_dwm_already_named_is_left_alone() {
    assert_eq!(repair_target(Some(2720), &[(2720, 1)], 1), None);
}

#[test]
fn an_empty_state_is_filled() {
    assert_eq!(repair_target(None, &[(2720, 1)], 1), Some(2720));
}

#[test]
fn another_sessions_live_dwm_gives_way_to_the_consoles() {
    // A second user's session is still open, but the console (and its lock screen) is session 3.
    assert_eq!(
        repair_target(Some(2720), &[(2720, 1), (9000, 3)], 3),
        Some(9000)
    );
}

#[test]
fn nothing_is_written_without_a_console_dwm() {
    // Between sessions: no dwm in the console session yet.
    assert_eq!(repair_target(Some(13252), &[(2720, 1)], 2), None);
    assert_eq!(repair_target(Some(13252), &[], 1), None);
}
