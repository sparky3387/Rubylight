//! Deterministic tests for workstation discovery helpers.

use super::*;

#[test]
fn edition_families_do_not_guess_support_from_the_build() {
    use windows::Win32::System::SystemInformation::*;
    for product in [
        PRODUCT_CORE,
        PRODUCT_CORE_N,
        PRODUCT_CORE_SINGLELANGUAGE,
        PRODUCT_CORE_COUNTRYSPECIFIC,
    ] {
        assert!(edition_for(product) == Some(Edition::Home));
    }
    assert!(edition_for(PRODUCT_PRO_WORKSTATION) == Some(Edition::Pro));
    assert!(edition_for(PRODUCT_PRO_FOR_EDUCATION) == Some(Edition::Pro));
    assert!(edition_for(PRODUCT_PRO_FOR_EDUCATION_N) == Some(Edition::Pro));
    assert!(edition_for(PRODUCT_EDUCATION) == Some(Edition::Education));
    assert!(edition_for(PRODUCT_EDUCATION_N) == Some(Edition::Education));
    assert!(edition_for(PRODUCT_ENTERPRISE_N) == Some(Edition::Enterprise));
    assert!(edition_for(PRODUCT_IOTENTERPRISE) == Some(Edition::Enterprise));
    assert!(edition_for(PRODUCT_IOTENTERPRISE_S) == Some(Edition::Enterprise));
    assert!(edition_for(PRODUCT_ENTERPRISE_SERVER).is_none());
    assert!(edition_for(OS_PRODUCT_TYPE(0)).is_none());
}

#[test]
fn console_session_sentinel_is_unknown() {
    assert_eq!(console_session_id_from_raw(u32::MAX), None);
    assert_eq!(console_session_id_from_raw(0), None);
    assert_eq!(console_session_id_from_raw(1), Some(1));
}

#[test]
fn child_session_probe_distinguishes_failure_from_no_child() {
    assert_eq!(child_session_id_from_result(false, 7), (false, None));
    assert_eq!(child_session_id_from_result(true, 0), (true, None));
    assert_eq!(child_session_id_from_result(true, u32::MAX), (true, None));
    assert_eq!(child_session_id_from_result(true, 7), (true, Some(7)));
}

#[test]
fn child_sign_in_must_be_newer_than_the_connect_attempt() {
    let child = ProbeLogon {
        session: 8,
        time: 100,
    };
    assert!(child.started_during(99, 100));
    assert!(!child.started_during(0, 100));
    assert!(!child.started_during(100, 101));
    assert!(!child.started_during(101, 102));
    assert!(!child.started_during(98, 99));
    assert!(!ProbeLogon { time: -1, ..child }.started_during(1, u64::MAX));
}

#[test]
fn interactive_session_filter_keeps_desktop_stations_only() {
    let cases = [
        (0, WTSActive.0, false),
        (1, WTSActive.0, true),
        (2, WTSConnected.0, true),
        (3, WTSShadow.0, true),
        (4, WTSDisconnected.0, true),
        (5, WTSIdle.0, true),
        (6, WTSConnectQuery.0, false),
        (7, WTSListen.0, false),
        (8, WTSReset.0, false),
        (9, WTSDown.0, false),
        (10, WTSInit.0, false),
        (11, 12345, false),
    ];
    for (session_id, state_code, expected) in cases {
        assert_eq!(
            is_interactive_session(session_id, state_code),
            expected,
            "session {session_id}, state {state_code}"
        );
    }
}

#[test]
fn connection_status_mapping_covers_wts_states() {
    let cases = [
        (WTSActive.0, ConnectionStatus::Active),
        (WTSConnected.0, ConnectionStatus::Connected),
        (WTSConnectQuery.0, ConnectionStatus::ConnectQuery),
        (WTSShadow.0, ConnectionStatus::Shadow),
        (WTSDisconnected.0, ConnectionStatus::Disconnected),
        (WTSIdle.0, ConnectionStatus::Idle),
        (WTSListen.0, ConnectionStatus::Listen),
        (WTSReset.0, ConnectionStatus::Reset),
        (WTSDown.0, ConnectionStatus::Down),
        (WTSInit.0, ConnectionStatus::Init),
        (99, ConnectionStatus::Unknown),
    ];
    for (code, expected) in cases {
        assert_eq!(classify_connection_status(code), expected, "state {code}");
    }
}

#[test]
fn protocol_mapping_keeps_console_and_remote_distinct() {
    assert_eq!(
        classify_protocol(Some(PROTOCOL_CONSOLE)),
        SessionProtocol::Console
    );
    assert_eq!(
        classify_protocol(Some(PROTOCOL_RDP)),
        SessionProtocol::RemoteDesktop
    );
    assert_eq!(classify_protocol(Some(1)), SessionProtocol::Other);
    assert_eq!(classify_protocol(None), SessionProtocol::Unknown);
}

#[test]
fn account_comparison_is_unknown_without_both_sids() {
    assert_eq!(
        belongs_to_console_account(Some("S-1-5-21-1000"), Some("S-1-5-21-1000")),
        Some(true)
    );
    assert_eq!(
        belongs_to_console_account(Some("S-1-5-21-1000"), Some("S-1-5-21-2000")),
        Some(false)
    );
    assert_eq!(
        belongs_to_console_account(None, Some("S-1-5-21-1000")),
        None
    );
    assert_eq!(
        belongs_to_console_account(Some("S-1-5-21-1000"), None),
        None
    );
    assert_eq!(
        belongs_to_console_account(Some(""), Some("S-1-5-21-1000")),
        None
    );
    assert_eq!(
        belongs_to_console_account(Some("S-1-5-21-1000"), Some("")),
        None
    );
}

#[test]
fn session_inventory_filters_sorts_and_classifies_sessions() {
    let raw = [
        RawSession {
            session_id: 0,
            state_code: WTSActive.0,
        },
        RawSession {
            session_id: 4,
            state_code: WTSDisconnected.0,
        },
        RawSession {
            session_id: 2,
            state_code: WTSActive.0,
        },
        RawSession {
            session_id: 1,
            state_code: WTSActive.0,
        },
        RawSession {
            session_id: 7,
            state_code: WTSListen.0,
        },
    ];
    let mut console_sid_queries = 0;
    let sessions = session_inventory(
        Some(1),
        &raw,
        |session_id| match session_id {
            1 => Some(PROTOCOL_CONSOLE),
            2 => Some(PROTOCOL_RDP),
            4 => None,
            other => panic!("protocol queried for non-interactive session {other}"),
        },
        |session_id| match session_id {
            1 => {
                console_sid_queries += 1;
                Some("S-1-5-21-1000".into())
            }
            2 => Some("S-1-5-21-2000".into()),
            4 => None,
            other => panic!("SID queried for non-interactive session {other}"),
        },
    );
    assert_eq!(console_sid_queries, 1);
    assert_eq!(
        sessions
            .iter()
            .map(|session| session.session_id)
            .collect::<Vec<_>>(),
        vec![1, 2, 4]
    );

    let console = &sessions[0];
    assert_eq!(console.connection_status, ConnectionStatus::Active);
    assert_eq!(console.connection_status_code, WTSActive.0);
    assert_eq!(console.protocol, SessionProtocol::Console);
    assert_eq!(console.protocol_type, Some(PROTOCOL_CONSOLE));
    assert!(console.is_console_session);
    assert_eq!(console.belongs_to_console_account, Some(true));

    let remote = &sessions[1];
    assert_eq!(remote.connection_status, ConnectionStatus::Active);
    assert_eq!(remote.protocol, SessionProtocol::RemoteDesktop);
    assert_eq!(remote.protocol_type, Some(PROTOCOL_RDP));
    assert!(!remote.is_console_session);
    assert_eq!(remote.belongs_to_console_account, Some(false));

    let unknown = &sessions[2];
    assert_eq!(unknown.connection_status, ConnectionStatus::Disconnected);
    assert_eq!(unknown.protocol, SessionProtocol::Unknown);
    assert_eq!(unknown.protocol_type, None);
    assert!(!unknown.is_console_session);
    assert_eq!(unknown.belongs_to_console_account, None);
}

#[test]
fn child_connection_requires_one_active_local_parent() {
    let mut snapshot = Inventory {
        console_session_id: Some(1),
        current_session_id: 1,
        child_sessions_enabled: Some(true),
        child_session_id: None,
        child_session_id_known: true,
        sessions: session_inventory(
            Some(1),
            &[RawSession {
                session_id: 1,
                state_code: WTSActive.0,
            }],
            |_| Some(PROTOCOL_CONSOLE),
            |_| Some("console".into()),
        ),
    };
    snapshot.check_child_parent().unwrap();
    snapshot.child_session_id_known = false;
    assert!(snapshot.check_child_parent().is_err());
    snapshot.child_session_id_known = true;
    snapshot.sessions[0].protocol_type = None;
    assert!(snapshot.check_child_parent().is_err());
    snapshot.sessions[0].protocol_type = Some(PROTOCOL_CONSOLE);
    snapshot.current_session_id = 0;
    assert!(snapshot.check_child_parent().is_err());
    snapshot.current_session_id = 1;
    snapshot.child_session_id = Some(2);
    assert!(snapshot.check_child_parent().is_err());
    snapshot.child_session_id = None;
    snapshot.sessions.push(snapshot.sessions[0].clone());
    assert!(snapshot.check_child_parent().is_err());
    snapshot.sessions.pop();
    snapshot.sessions[0].connection_status = ConnectionStatus::Disconnected;
    assert!(snapshot.check_child_parent().is_err());
    snapshot.sessions[0].connection_status = ConnectionStatus::Active;
    snapshot.sessions[0].protocol = SessionProtocol::RemoteDesktop;
    assert!(snapshot.check_child_parent().is_err());
    snapshot.sessions[0].protocol = SessionProtocol::Console;
    snapshot.child_sessions_enabled = None;
    assert!(snapshot.check_child_parent().is_err());
}

#[test]
fn not_found_requires_untouched_output_and_one_active_physical_console() {
    let console = RawSession {
        session_id: 1,
        state_code: WTSActive.0,
    };
    let raw = [
        RawSession {
            session_id: 0,
            state_code: WTSDisconnected.0,
        },
        console,
        RawSession {
            session_id: 65536,
            state_code: WTSListen.0,
        },
    ];
    assert!(confirms_missing_child(
        ERROR_NOT_FOUND,
        u32::MAX,
        Some(1),
        1,
        &raw
    ));
    for error in [
        ERROR_SUCCESS,
        windows::Win32::Foundation::ERROR_ACCESS_DENIED,
        WIN32_ERROR(1),
    ] {
        assert!(!confirms_missing_child(error, u32::MAX, Some(1), 1, &raw));
    }
    for value in [0, 1, 7] {
        assert!(!confirms_missing_child(
            ERROR_NOT_FOUND,
            value,
            Some(1),
            1,
            &raw
        ));
    }
    for expected in [None, Some(0), Some(2)] {
        assert!(!confirms_missing_child(
            ERROR_NOT_FOUND,
            u32::MAX,
            expected,
            1,
            &raw
        ));
    }
    for code in [
        WTSActive.0,
        WTSConnected.0,
        WTSConnectQuery.0,
        WTSShadow.0,
        WTSDisconnected.0,
        WTSIdle.0,
        WTSDown.0,
        WTSInit.0,
        WTSReset.0,
        -1,
    ] {
        let other = RawSession {
            session_id: 2,
            state_code: code,
        };
        assert!(!confirms_missing_child(
            ERROR_NOT_FOUND,
            u32::MAX,
            Some(1),
            1,
            &[console, other]
        ));
    }
    assert!(!confirms_missing_child(
        ERROR_NOT_FOUND,
        u32::MAX,
        Some(1),
        1,
        &[]
    ));
    assert!(!confirms_missing_child(
        ERROR_NOT_FOUND,
        u32::MAX,
        Some(1),
        1,
        &[console, console]
    ));
}
