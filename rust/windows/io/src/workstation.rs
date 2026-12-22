//! Windows workstation discovery, child desktop ownership and worker identity.
//! Inventory is read-only. Only a separate, explicit desktop start can create a
//! child. Neither path enables Windows features or collects credentials.

use anyhow::{Context, Result};
use serde::Serialize;
use std::mem::size_of;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    ERROR_NOT_FOUND, ERROR_SUCCESS, GetLastError, SetLastError, WIN32_ERROR,
};
use windows::Win32::System::RemoteDesktop::{
    WTS_CONNECTSTATE_CLASS, WTS_INFO_CLASS, WTS_SESSION_INFOW, WTSActive, WTSClientProtocolType,
    WTSConnectQuery, WTSConnectState, WTSConnected, WTSDisconnected, WTSDomainName, WTSDown,
    WTSEnumerateSessionsW, WTSFreeMemory, WTSGetChildSessionId, WTSIdle, WTSInit,
    WTSIsChildSessionsEnabled, WTSListen, WTSQuerySessionInformationW, WTSReset, WTSShadow,
    WTSUserName,
};
use windows::core::{BOOL, PWSTR};

pub mod approval;
pub mod clipboard;
pub mod controllers;
pub mod desktop;
pub mod identity;
pub mod microphone;
pub mod rdp;
pub mod supervisor;
pub mod webauthn;

/// The local OS build for the read-only Workstations setup report.
pub fn windows_build() -> Option<u32> {
    crate::os_helpers::windows_build()
}

/// Edition family for setup guidance only. A matching edition never
/// authorizes a session or substitutes for a live isolation check.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Edition {
    Home,
    Pro,
    Education,
    Enterprise,
}

// Win32 `GetProductInfo` SKU constants from `winnt.h` not yet exposed in the pinned `windows` crate.
const PRODUCT_PRO_FOR_EDUCATION: windows::Win32::System::SystemInformation::OS_PRODUCT_TYPE =
    windows::Win32::System::SystemInformation::OS_PRODUCT_TYPE(0x0000_00A4);
const PRODUCT_PRO_FOR_EDUCATION_N: windows::Win32::System::SystemInformation::OS_PRODUCT_TYPE =
    windows::Win32::System::SystemInformation::OS_PRODUCT_TYPE(0x0000_00A5);
const PRODUCT_IOTENTERPRISE: windows::Win32::System::SystemInformation::OS_PRODUCT_TYPE =
    windows::Win32::System::SystemInformation::OS_PRODUCT_TYPE(0x0000_00BC);
const PRODUCT_IOTENTERPRISE_S: windows::Win32::System::SystemInformation::OS_PRODUCT_TYPE =
    windows::Win32::System::SystemInformation::OS_PRODUCT_TYPE(0x0000_00BF);

fn edition_for(
    product: windows::Win32::System::SystemInformation::OS_PRODUCT_TYPE,
) -> Option<Edition> {
    use windows::Win32::System::SystemInformation::*;
    match product {
        PRODUCT_CORE
        | PRODUCT_CORE_N
        | PRODUCT_CORE_COUNTRYSPECIFIC
        | PRODUCT_CORE_SINGLELANGUAGE => Some(Edition::Home),
        PRODUCT_PROFESSIONAL
        | PRODUCT_PROFESSIONAL_N
        | PRODUCT_PRO_WORKSTATION
        | PRODUCT_PRO_WORKSTATION_N
        | PRODUCT_PRO_FOR_EDUCATION
        | PRODUCT_PRO_FOR_EDUCATION_N => Some(Edition::Pro),
        PRODUCT_EDUCATION | PRODUCT_EDUCATION_N => Some(Edition::Education),
        PRODUCT_ENTERPRISE
        | PRODUCT_ENTERPRISE_N
        | PRODUCT_ENTERPRISE_S
        | PRODUCT_ENTERPRISE_S_N
        | PRODUCT_IOTENTERPRISE
        | PRODUCT_IOTENTERPRISE_S => Some(Edition::Enterprise),
        _ => None,
    }
}

pub fn windows_edition() -> Option<Edition> {
    use windows::Win32::System::SystemInformation::{GetProductInfo, OS_PRODUCT_TYPE};
    let mut product = OS_PRODUCT_TYPE::default();
    // SAFETY: the OS writes one product identifier to a live local value.
    unsafe { GetProductInfo(10, 0, 0, 0, &mut product) }
        .as_bool()
        .then(|| edition_for(product))
        .flatten()
}

const PROTOCOL_CONSOLE: u16 = 0;
const PROTOCOL_RDP: u16 = 2;

/// What Windows reports for a session's connection state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionStatus {
    Active,
    Connected,
    ConnectQuery,
    Shadow,
    Disconnected,
    Idle,
    Listen,
    Reset,
    Down,
    Init,
    Unknown,
}

/// Whether a session is attached to the console or a remote protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionProtocol {
    Console,
    RemoteDesktop,
    Other,
    Unknown,
}

/// One enumerated interactive Windows session, without user or station names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionInfo {
    pub session_id: u32,
    pub connection_status: ConnectionStatus,
    pub connection_status_code: i32,
    pub protocol: SessionProtocol,
    /// Raw `WTSClientProtocolType` value; `None` when Windows did not answer.
    pub protocol_type: Option<u16>,
    pub is_console_session: bool,
    /// `true` when the session's token SID matches the console session's signed-in
    /// user SID, `false` when both SIDs are known and differ, `None` when either is unknown.
    pub belongs_to_console_account: Option<bool>,
}

/// Read-only snapshot of the local Windows session and child-session state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Inventory {
    /// Active physical console session, or `None` when Windows reports none.
    pub console_session_id: Option<u32>,
    pub current_session_id: u32,
    /// WTS child-session feature state; `None` when Windows did not answer.
    pub child_sessions_enabled: Option<bool>,
    /// Current session's child session ID when present.
    pub child_session_id: Option<u32>,
    /// A reported ID or verified absence. Other query failures leave the ID unknown.
    pub child_session_id_known: bool,
    /// Enumerated interactive sessions, sorted by session ID.
    pub sessions: Vec<SessionInfo>,
}

/// Inspect Windows sessions without mutating system state or returning account names.
pub fn inventory() -> Result<Inventory> {
    let console_session_id = console_session_id_from_raw(crate::process::console_session());
    let current_session_id = crate::process::current_session()?;
    let raw_sessions = enumerate_sessions()?;

    let mut enabled = BOOL(0);
    // SAFETY: `enabled` is a live local BOOL that Windows writes only on success.
    let child_sessions_enabled = if unsafe { WTSIsChildSessionsEnabled(&mut enabled) }.as_bool() {
        Some(enabled.as_bool())
    } else {
        None
    };
    let mut child = u32::MAX;
    // SAFETY: the initialized output lives for the call. Read this thread's
    // last error immediately, clearing it first so a stale ERROR_NOT_FOUND
    // cannot turn a query failure into evidence of absence.
    let (child_success, error) = unsafe {
        SetLastError(ERROR_SUCCESS);
        let success = WTSGetChildSessionId(&mut child).as_bool();
        (success, GetLastError())
    };
    let (known, child_session_id) = child_session_id_from_result(child_success, child);
    let child_session_id_known = known
        || (child_sessions_enabled == Some(true)
            && confirms_missing_child(
                error,
                child,
                console_session_id,
                current_session_id,
                &raw_sessions,
            ));

    let sessions = session_inventory(
        console_session_id,
        &raw_sessions,
        query_session_protocol,
        |session_id| session_account_sid(session_id, current_session_id),
    );

    let console_after = console_session_id_from_raw(crate::process::console_session());
    anyhow::ensure!(
        console_after == console_session_id,
        "Windows console session changed while reading workstation inventory; retry"
    );

    Ok(Inventory {
        console_session_id,
        current_session_id,
        child_sessions_enabled,
        child_session_id,
        child_session_id_known,
        sessions,
    })
}

impl Inventory {
    /// Only a local, active parent with no other interactive desktops may
    /// attempt this proof. Both the child query and the session inventory
    /// must establish absence before the probe can claim a new child.
    pub fn check_child_parent(&self) -> Result<()> {
        anyhow::ensure!(
            self.child_sessions_enabled == Some(true),
            "Windows child sessions are disabled or unavailable"
        );
        anyhow::ensure!(
            self.child_session_id_known
                && self.child_session_id.is_none()
                && self.sessions.len() == 1,
            "the proof requires a single interactive console and no existing child"
        );
        let parent = &self.sessions[0];
        anyhow::ensure!(
            self.console_session_id == Some(self.current_session_id)
                && console_session_id_from_raw(self.current_session_id).is_some()
                && self.current_session_id == parent.session_id
                && parent.is_console_session
                && parent.protocol == SessionProtocol::Console
                && parent.protocol_type == Some(PROTOCOL_CONSOLE)
                && parent.connection_status == ConnectionStatus::Active
                && parent.belongs_to_console_account == Some(true),
            "run the proof from the signed-in, active physical console"
        );
        Ok(())
    }
}

fn console_session_id_from_raw(raw: u32) -> Option<u32> {
    (raw != 0 && raw != u32::MAX).then_some(raw)
}

fn child_session_id_from_result(success: bool, value: u32) -> (bool, Option<u32>) {
    let id = (success && value != 0 && value != u32::MAX).then_some(value);
    (success, id)
}

// Windows 11 can return ERROR_NOT_FOUND without writing the output when
// the console has no child. Reject any other failure, non-console caller
// or conflicting session, including transitional states omitted by the UI.
fn confirms_missing_child(
    error: WIN32_ERROR,
    child: u32,
    console: Option<u32>,
    current: u32,
    raw: &[RawSession],
) -> bool {
    if error != ERROR_NOT_FOUND
        || child != u32::MAX
        || console != Some(current)
        || console_session_id_from_raw(current).is_none()
    {
        return false;
    }
    let mut desktops = raw
        .iter()
        .filter(|s| s.session_id != 0 && s.state_code != WTSListen.0);
    desktops
        .next()
        .is_some_and(|s| s.session_id == current && s.state_code == WTSActive.0)
        && desktops.next().is_none()
}

fn classify_connection_status(code: i32) -> ConnectionStatus {
    if code == WTSActive.0 {
        ConnectionStatus::Active
    } else if code == WTSConnected.0 {
        ConnectionStatus::Connected
    } else if code == WTSConnectQuery.0 {
        ConnectionStatus::ConnectQuery
    } else if code == WTSShadow.0 {
        ConnectionStatus::Shadow
    } else if code == WTSDisconnected.0 {
        ConnectionStatus::Disconnected
    } else if code == WTSIdle.0 {
        ConnectionStatus::Idle
    } else if code == WTSListen.0 {
        ConnectionStatus::Listen
    } else if code == WTSReset.0 {
        ConnectionStatus::Reset
    } else if code == WTSDown.0 {
        ConnectionStatus::Down
    } else if code == WTSInit.0 {
        ConnectionStatus::Init
    } else {
        ConnectionStatus::Unknown
    }
}

fn classify_protocol(protocol_type: Option<u16>) -> SessionProtocol {
    match protocol_type {
        Some(PROTOCOL_CONSOLE) => SessionProtocol::Console,
        Some(PROTOCOL_RDP) => SessionProtocol::RemoteDesktop,
        Some(_) => SessionProtocol::Other,
        None => SessionProtocol::Unknown,
    }
}

fn is_interactive_session(session_id: u32, state_code: i32) -> bool {
    session_id != 0
        && session_id != u32::MAX
        && (state_code == WTSActive.0
            || state_code == WTSConnected.0
            || state_code == WTSShadow.0
            || state_code == WTSDisconnected.0
            || state_code == WTSIdle.0)
}

fn belongs_to_console_account(
    console_sid: Option<&str>,
    session_sid: Option<&str>,
) -> Option<bool> {
    match (console_sid, session_sid) {
        (Some(console), Some(session)) if !console.is_empty() && !session.is_empty() => {
            Some(console == session)
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RawSession {
    session_id: u32,
    state_code: i32,
}

fn enumerate_sessions() -> Result<Vec<RawSession>> {
    let mut info: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: WTS allocates `info` with `count` entries on success. We copy only the
    // session ID and state from each entry, then free the allocation exactly once.
    unsafe {
        let result = WTSEnumerateSessionsW(None, 0, 1, &mut info, &mut count);
        if let Err(error) = result {
            if !info.is_null() {
                WTSFreeMemory(info.cast());
            }
            return Err(error).context("Cannot enumerate Windows sessions");
        }
        let sessions = if info.is_null() || count == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(info, count as usize)
                .iter()
                .map(|session| RawSession {
                    session_id: session.SessionId,
                    state_code: session.State.0,
                })
                .collect()
        };
        if !info.is_null() {
            WTSFreeMemory(info.cast());
        }
        Ok(sessions)
    }
}

pub(crate) fn query_session_connection(session: u32) -> Result<(WTS_CONNECTSTATE_CLASS, u16)> {
    let mut buffer = PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: WTS owns any buffer it allocates; its size is checked before reading, and
    // it is freed exactly once, including after a query error.
    let state = unsafe {
        let queried =
            WTSQuerySessionInformationW(None, session, WTSConnectState, &mut buffer, &mut bytes);
        let state = if queried.is_ok()
            && !buffer.is_null()
            && bytes as usize >= size_of::<WTS_CONNECTSTATE_CLASS>()
        {
            Some(buffer.0.cast::<WTS_CONNECTSTATE_CLASS>().read_unaligned())
        } else {
            None
        };
        if !buffer.is_null() {
            WTSFreeMemory(buffer.0.cast());
        }
        state.context("cannot query the Windows workstation session state")?
    };
    let protocol = query_session_protocol(session)
        .context("cannot query the Windows workstation session protocol")?;
    Ok((state, protocol))
}

fn query_session_protocol(session_id: u32) -> Option<u16> {
    let mut buffer = PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: WTS allocates `buffer` on success. We check its size before reading a
    // `u16`, and free the allocation once, including after a query error.
    unsafe {
        let result = WTSQuerySessionInformationW(
            None,
            session_id,
            WTSClientProtocolType,
            &mut buffer,
            &mut bytes,
        );
        let protocol = if result.is_ok() && !buffer.is_null() && bytes as usize >= size_of::<u16>()
        {
            Some(buffer.0.read_unaligned())
        } else {
            None
        };
        if !buffer.is_null() {
            WTSFreeMemory(buffer.0.cast());
        }
        protocol
    }
}

fn session_field(session: u32, kind: WTS_INFO_CLASS) -> Option<String> {
    let mut buffer = PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: WTS owns the wide string until WTSFreeMemory. Only a
    // complete, bounded UTF-16 value is used, never returned in inventory.
    unsafe {
        WTSQuerySessionInformationW(None, session, kind, &mut buffer, &mut bytes).ok()?;
        if buffer.is_null() {
            return None;
        }
        let value = if bytes >= 2 && bytes.is_multiple_of(2) {
            let raw = std::slice::from_raw_parts(buffer.0, bytes as usize / 2);
            raw.strip_suffix(&[0])
                .and_then(|v| String::from_utf16(v).ok())
        } else {
            None
        };
        WTSFreeMemory(buffer.0.cast());
        value
    }
}

// Notifications are sticky, including changes reverted between calls. In
// addition to those checks, read back the actual settings during a burst.
// Neither a packet nor an identity check can extend the readback interval.
const ROUTE_READBACK: Duration = Duration::from_millis(100);

fn readback_due(last: Option<Instant>, now: Instant) -> bool {
    last.and_then(|at| now.checked_duration_since(at))
        .is_none_or(|age| age >= ROUTE_READBACK)
}

/// Identifies a sign-in across a child desktop's connect/disconnect sequence.
/// Never serialized. This guards child cleanup and does not authorize streaming.
#[derive(PartialEq, Eq, Clone, Copy)]
pub struct ProbeLogon {
    session: u32,
    time: i64,
}

impl ProbeLogon {
    pub fn session(self) -> u32 {
        self.session
    }

    /// The child must have signed in strictly after this connection attempt
    /// began. Both bounds use the same Windows FILETIME clock as WTS.
    pub fn started_during(self, before_connect: u64, observed: u64) -> bool {
        before_connect != 0
            && u64::try_from(self.time).is_ok_and(|time| time > before_connect && time <= observed)
    }

    /// Check the caller's own account and bracket the account lookup with
    /// timestamps. A replacement logon may reuse the same numeric session ID.
    pub fn observe(session: u32) -> Option<Self> {
        let first = logon_time(session)?;
        caller_account_matches(session)?;
        let second = logon_time(session)?;
        (first == second).then_some(Self {
            session,
            time: first,
        })
    }

    pub fn unchanged(self) -> bool {
        Self::observe(self.session) == Some(self)
    }

    /// Check the exact WTS sign-in between full account observations of an
    /// already supervised pair. A session number alone is never sufficient.
    fn active(self) -> bool {
        logon_snapshot(self.session) == Some((self.time, ConnectionStatus::Active))
    }

    /// Check the state and sign-in time in one final WTS record. Enumeration
    /// may have preceded a reattachment or replacement of this session ID.
    pub fn still_disconnected(self) -> bool {
        self.unchanged()
            && logon_snapshot(self.session) == Some((self.time, ConnectionStatus::Disconnected))
    }
}

fn logon_time(session: u32) -> Option<i64> {
    logon_snapshot(session).map(|(time, _)| time)
}

fn logon_snapshot(session: u32) -> Option<(i64, ConnectionStatus)> {
    use windows::Win32::System::RemoteDesktop::{WTSINFOW, WTSSessionInfo};
    let mut buffer = PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: WTSSessionInfo returns a WTSINFOW in a WTS-owned buffer.
    // Read a complete record before releasing it, even for an unaligned buffer.
    unsafe {
        let result =
            WTSQuerySessionInformationW(None, session, WTSSessionInfo, &mut buffer, &mut bytes);
        if buffer.is_null() {
            return None;
        }
        let info = (result.is_ok() && bytes as usize >= size_of::<WTSINFOW>())
            .then(|| buffer.0.cast::<WTSINFOW>().read_unaligned());
        WTSFreeMemory(buffer.0.cast());
        let info = info?;
        (info.SessionId == session && info.LogonTime > 0)
            .then(|| (info.LogonTime, classify_connection_status(info.State.0)))
    }
}

fn caller_account_matches(session: u32) -> Option<String> {
    let sid = crate::process::own_sid().ok()?;
    let owner = crate::process::account_name(&sid)?;
    let domain = session_field(session, WTSDomainName)?;
    let user = session_field(session, WTSUserName)?;
    (!domain.is_empty()
        && !user.is_empty()
        && owner.eq_ignore_ascii_case(&format!("{domain}\\{user}")))
    .then_some(sid)
}

fn session_account_sid(session_id: u32, current_session_id: u32) -> Option<String> {
    if let Ok(sid) = crate::process::session_user_sid(session_id) {
        return Some(sid);
    }
    if session_id == current_session_id && !crate::process::is_system() {
        // A process launched via Run As can have a different token from
        // the signed-in user. Validate the WTS account before using our SID.
        return caller_account_matches(session_id);
    }
    None
}

fn session_inventory(
    console_session_id: Option<u32>,
    raw: &[RawSession],
    mut protocol_for: impl FnMut(u32) -> Option<u16>,
    mut sid_for: impl FnMut(u32) -> Option<String>,
) -> Vec<SessionInfo> {
    let console_sid = console_session_id.and_then(&mut sid_for);
    let mut sessions: Vec<SessionInfo> = raw
        .iter()
        .filter(|session| is_interactive_session(session.session_id, session.state_code))
        .map(|session| {
            let protocol_type = protocol_for(session.session_id);
            let session_sid = if Some(session.session_id) == console_session_id {
                console_sid.clone()
            } else {
                sid_for(session.session_id)
            };
            SessionInfo {
                session_id: session.session_id,
                connection_status: classify_connection_status(session.state_code),
                connection_status_code: session.state_code,
                protocol: classify_protocol(protocol_type),
                protocol_type,
                is_console_session: Some(session.session_id) == console_session_id,
                belongs_to_console_account: belongs_to_console_account(
                    console_sid.as_deref(),
                    session_sid.as_deref(),
                ),
            }
        })
        .collect();
    sessions.sort_by_key(|session| session.session_id);
    sessions
}

#[cfg(test)]
mod tests;
