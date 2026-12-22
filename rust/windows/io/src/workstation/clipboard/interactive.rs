//! Interactive, opt-in check of settings notification support. Run each
//! apartment in a fresh test process so cached factories cannot affect it.
//! Neither event concerns clipboard contents. No setting is read or written.

use super::{Clipboard, EventHandler, IInspectable, WinRtGuard};
use crate::workstation::desktop::interactive_console;
use windows::{
    Win32::{
        Foundation::{
            E_ACCESSDENIED, E_ILLEGAL_METHOD_CALL, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL,
            REGDB_E_CLASSNOTREG, RPC_E_CHANGED_MODE, RPC_E_WRONG_THREAD,
        },
        System::WinRT::{
            RO_INIT_MULTITHREADED, RO_INIT_SINGLETHREADED, RO_INIT_TYPE, RoInitialize,
        },
    },
    core::HRESULT,
};

fn category(code: HRESULT) -> &'static str {
    match code {
        E_ACCESSDENIED => "access_denied",
        RPC_E_CHANGED_MODE => "apartment_conflict",
        RPC_E_WRONG_THREAD => "wrong_thread",
        REGDB_E_CLASSNOTREG => "unregistered",
        E_NOINTERFACE => "no_interface",
        E_ILLEGAL_METHOD_CALL => "illegal_call",
        E_INVALIDARG => "invalid_argument",
        E_NOTIMPL => "unimplemented",
        _ => "other_failure",
    }
}

fn registration(
    result: windows::core::Result<i64>,
    remove: fn(i64) -> windows::core::Result<()>,
) -> &'static str {
    match result {
        Err(err) => category(err.code()),
        Ok(0) => "invalid_token",
        Ok(token) => match remove(token) {
            Ok(()) => "registered_and_removed",
            Err(_) => "removal_failed",
        },
    }
}

fn compare(mode: RO_INIT_TYPE) {
    let console = interactive_console().expect("requires the limited interactive desktop");
    // SAFETY: this test is the sole owner of WinRT on a fresh test thread.
    // Balance each successful initialization after both event removals.
    unsafe { RoInitialize(mode) }
        .map_err(|e| category(e.code()))
        .expect("initialize WinRT");
    let _runtime = WinRtGuard {
        owner: std::thread::current().id(),
        _not_send: std::marker::PhantomData,
    };
    let handler = EventHandler::<IInspectable>::new(|_, _| Ok(()));
    let history = registration(
        Clipboard::HistoryEnabledChanged(&handler),
        Clipboard::RemoveHistoryEnabledChanged,
    );
    let roaming = registration(
        Clipboard::RoamingEnabledChanged(&handler),
        Clipboard::RemoveRoamingEnabledChanged,
    );
    assert!(interactive_console().is_ok_and(|current| current == console));
    println!("notification_registration history={history} roaming={roaming}");
    // MTA is a comparison only. Some Windows versions refuse registration
    // there. The STA used by the real monitor must support both subscriptions.
    for status in [history, roaming] {
        assert!(!matches!(status, "invalid_token" | "removal_failed"));
        if mode == RO_INIT_SINGLETHREADED {
            assert_eq!(status, "registered_and_removed");
        }
    }
}

#[test]
#[ignore = "limited interactive console only, run separately with --exact"]
fn settings_notifications_mta() {
    compare(RO_INIT_MULTITHREADED);
}

#[test]
#[ignore = "limited interactive console only, run separately with --exact"]
fn settings_notifications_sta() {
    compare(RO_INIT_SINGLETHREADED);
}
