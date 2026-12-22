//! Bounded targeted-window-message diagnostic for a verified limited
//! non-console RDP child worker.
//!
//! Creates two hidden, disabled, non-activating Win32 windows on the calling
//! thread's verified interactive `Default` desktop. Only the target receives
//! the fixed keyboard and pointer posts. A tagged message at the sentinel,
//! an extra target marker or activation of either window invalidates the run.
//! This checks only these two windows on one thread. It cannot authenticate
//! the origin of a post or observe input delivery elsewhere.
//!
//! Safety boundaries:
//! - Rejects SYSTEM, elevated tokens, wrong console/child/session/protocol
//!   states, and missing or changed logons.
//! - Requires a live interactive `WinSta0` window station, a `Default` thread
//!   desktop, and a live `Default` input desktop matching the thread desktop.
//! - Re-checks token, logon, session, desktop, and exact HWND/PID/thread
//!   ownership (and no activation/focus steal) on every action.
//! - Never calls `SendInput`, never installs hooks, never switches desktops,
//!   never accesses the clipboard, never moves the cursor, never changes focus
//!   or activation, never calls drivers, never falls back physically, and never
//!   accepts an externally chosen payload or target window.
//! - Excludes ordinary user-generated input messages so they can never be
//!   counted or recorded.
//! - Explicitly scopes the result to targeted window messages only, never
//!   attests input isolation, and emits no IDs, window handles, titles, SIDs,
//!   or user content in JSON or error stages.

use anyhow::{Context, Result, bail, ensure};
use butterpollo_win_io::{
    process::{console_session, current_session, elevated, is_system, own_sid},
    workstation::{ConnectionStatus, Inventory, ProbeLogon, SessionProtocol, inventory},
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    mem::size_of,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        System::{
            LibraryLoader::GetModuleHandleW,
            StationsAndDesktops::{
                CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetProcessWindowStation,
                GetThreadDesktop, GetUserObjectInformationW, HDESK, OpenInputDesktop, UOI_FLAGS,
                UOI_NAME, USEROBJECTFLAGS,
            },
            Threading::{GetCurrentProcessId, GetCurrentThreadId},
        },
        UI::{
            Input::KeyboardAndMouse::{GetActiveWindow, GetFocus, IsWindowEnabled},
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE,
                GetClientRect, GetForegroundWindow, GetWindowLongPtrW, GetWindowThreadProcessId,
                HTNOWHERE, ISMEX_NOSEND, InSendMessageEx, IsIconic, IsWindow, IsWindowVisible,
                MA_NOACTIVATEANDEAT, MSG, PM_REMOVE, PeekMessageW, PostMessageW, RegisterClassW,
                UnregisterClassW, WM_ACTIVATE, WM_CLOSE, WM_INPUT, WM_KEYDOWN, WM_KEYFIRST,
                WM_KEYLAST, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE,
                WM_MOUSEFIRST, WM_MOUSELAST, WM_MOUSEMOVE, WM_NCACTIVATE, WM_NCHITTEST,
                WM_SETFOCUS, WNDCLASSW, WS_DISABLED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
                WS_EX_TRANSPARENT, WS_POPUP, WSF_VISIBLE,
            },
        },
    },
    core::{PCWSTR, w},
};

const WINDOW_WIDTH: i32 = 64;
const WINDOW_HEIGHT: i32 = 64;
const STEP_TIMEOUT: Duration = Duration::from_secs(2);
const RUN_TIMEOUT: Duration = Duration::from_secs(8);
const POLL_RECHECK_INTERVAL: Duration = Duration::from_millis(50);
const MAX_DRAIN_MESSAGES: usize = 128;
const MAX_SKIPPED_PER_STEP: usize = 256;
const INPUT_CLASS: PCWSTR = w!("RubylightWorkstationInputProbe");

/// Unassigned Win32 virtual-key code (Microsoft VK table: 0xE8 is unassigned).
/// Ordinary user keyboards never emit this virtual key.
const SYNTHETIC_VK: usize = 0xE8;

/// Reserved bits 25..=28 of `WM_KEYDOWN`/`WM_KEYUP` `lParam` (`0b1010 << 25`).
/// Windows clears reserved bits on ordinary user-generated keyboard messages.
const KEY_RESERVED_MASK: u32 = 0x1E00_0000;
const KEY_SYNTHETIC_BITS: u32 = 0x1400_0000;
const KEY_PREV_DOWN_BIT: u32 = 1 << 30;
const KEY_TRANSITION_UP_BIT: u32 = 1 << 31;

/// High-word synthetic marker placed in `WM_MOUSE*` `wParam` bits 16..=31.
/// User-generated mouse messages only populate `MK_*` bits in `0x0000..=0x007F`.
const POINTER_TAG_MASK: usize = 0xFFFF_0000;
const POINTER_SYNTHETIC_TAG: usize = 0x524C_0000;

/// Win32 `MK_LBUTTON` flag (defined locally because `butterpollo-probes` does
/// not enable `Win32_System_SystemServices`).
const MK_LBUTTON_FLAG: usize = 0x0001;

const PROTOCOL_CONSOLE: u16 = 0;
const PROTOCOL_RDP: u16 = 2;

const fn key_lparam(key_up: bool) -> isize {
    let mut bits = KEY_SYNTHETIC_BITS | 1;
    if key_up {
        bits |= KEY_PREV_DOWN_BIT | KEY_TRANSITION_UP_BIT;
    }
    bits as usize as isize
}

const fn pointer_lparam(x: i16, y: i16) -> isize {
    let packed = ((y as u16 as u32) << 16) | (x as u16 as u32);
    packed as usize as isize
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventKind {
    Keyboard,
    Pointer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SyntheticStep {
    kind: EventKind,
    message: u32,
    wparam: usize,
    lparam: isize,
}

impl SyntheticStep {
    const fn matches(self, message: u32, wparam: usize, lparam: isize) -> bool {
        self.message == message && self.wparam == wparam && self.lparam == lparam
    }
}

/// Fixed compile-time sequence of synthetic keyboard and pointer messages.
/// No caller or external component can choose a payload, coordinate, or target.
const FIXED_SEQUENCE: [SyntheticStep; 5] = [
    SyntheticStep {
        kind: EventKind::Keyboard,
        message: WM_KEYDOWN,
        wparam: SYNTHETIC_VK,
        lparam: key_lparam(false),
    },
    SyntheticStep {
        kind: EventKind::Keyboard,
        message: WM_KEYUP,
        wparam: SYNTHETIC_VK,
        lparam: key_lparam(true),
    },
    SyntheticStep {
        kind: EventKind::Pointer,
        message: WM_MOUSEMOVE,
        wparam: POINTER_SYNTHETIC_TAG,
        lparam: pointer_lparam(17, 23),
    },
    SyntheticStep {
        kind: EventKind::Pointer,
        message: WM_LBUTTONDOWN,
        wparam: POINTER_SYNTHETIC_TAG | MK_LBUTTON_FLAG,
        lparam: pointer_lparam(29, 37),
    },
    SyntheticStep {
        kind: EventKind::Pointer,
        message: WM_LBUTTONUP,
        wparam: POINTER_SYNTHETIC_TAG,
        lparam: pointer_lparam(29, 37),
    },
];

const EXPECTED_EVENTS: usize = FIXED_SEQUENCE.len();
const EXPECTED_KEYBOARD_EVENTS: usize = 2;
const EXPECTED_POINTER_EVENTS: usize = 3;

/// Returns true only for payloads carrying our synthetic structural markers and
/// bounded coordinates. Ordinary user-generated keyboard and mouse messages
/// fail this check.
fn is_synthetic_payload(message: u32, wparam: usize, lparam: isize) -> bool {
    let raw_lparam = (lparam as usize) as u64;
    if raw_lparam > u64::from(u32::MAX) {
        return false;
    }
    let lp = raw_lparam as u32;
    match message {
        WM_KEYDOWN => {
            wparam == SYNTHETIC_VK
                && (lp & KEY_RESERVED_MASK) == KEY_SYNTHETIC_BITS
                && (lp & (KEY_PREV_DOWN_BIT | KEY_TRANSITION_UP_BIT)) == 0
                && (lp & 0xFFFF) == 1
        }
        WM_KEYUP => {
            wparam == SYNTHETIC_VK
                && (lp & KEY_RESERVED_MASK) == KEY_SYNTHETIC_BITS
                && (lp & (KEY_PREV_DOWN_BIT | KEY_TRANSITION_UP_BIT))
                    == (KEY_PREV_DOWN_BIT | KEY_TRANSITION_UP_BIT)
                && (lp & 0xFFFF) == 1
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
            let expected_low = if message == WM_LBUTTONDOWN {
                MK_LBUTTON_FLAG
            } else {
                0
            };
            if (wparam & POINTER_TAG_MASK) != POINTER_SYNTHETIC_TAG
                || (wparam & !POINTER_TAG_MASK) != expected_low
            {
                return false;
            }
            let x = (lp as u16) as i16;
            let y = ((lp >> 16) as u16) as i16;
            (0..WINDOW_WIDTH).contains(&i32::from(x)) && (0..WINDOW_HEIGHT).contains(&i32::from(y))
        }
        _ => false,
    }
}

/// Identifies Win32 input message ranges so any stray or user-generated input
/// message can be silently discarded without counting, recording, or default
/// processing.
const fn is_input_message(message: u32) -> bool {
    matches!(
        message,
        WM_KEYFIRST..=WM_KEYLAST
            | WM_MOUSEFIRST..=WM_MOUSELAST
            | WM_INPUT
            | 0x00FE // WM_INPUT_DEVICE_CHANGE
            | 0x00A0..=0x00AD // WM_NCMOUSEMOVE..=WM_NCXBUTTONDBLCLK
            | 0x0240 // WM_TOUCH
            | 0x0241..=0x0257 // WM_NCPOINTERUPDATE..=WM_POINTERROUTEDRELEASED
            | 0x02A0..=0x02A3 // WM_NCMOUSEHOVER..=WM_MOUSELEAVE
            | 0x0312 // WM_HOTKEY
            | 0x0319 // WM_APPCOMMAND
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DesktopSnapshot {
    window_station_name: Option<String>,
    window_station_visible: bool,
    thread_desktop_name: Option<String>,
    input_desktop_name: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowOwnership {
    is_window: bool,
    hwnd: usize,
    expected_hwnd: usize,
    owner_pid: u32,
    expected_pid: u32,
    current_pid: u32,
    owner_tid: u32,
    expected_tid: u32,
    current_tid: u32,
    client_width: i32,
    client_height: i32,
    disabled: bool,
    no_activate: bool,
    visible: bool,
    iconic: bool,
    is_foreground: bool,
    is_active: bool,
    is_focused: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ArmedDispatch {
    hwnd: usize,
    expected_pid: u32,
    expected_tid: u32,
    step: SyntheticStep,
    delivered: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DeliverySummary {
    delivered_events: usize,
    keyboard_events: usize,
    pointer_events: usize,
}

#[derive(Debug)]
struct SequenceTracker {
    next_index: usize,
    keyboard_events: usize,
    pointer_events: usize,
}

impl SequenceTracker {
    fn new() -> Self {
        Self {
            next_index: 0,
            keyboard_events: 0,
            pointer_events: 0,
        }
    }

    fn record_verified(&mut self, step: SyntheticStep) -> Result<()> {
        let Some(expected) = FIXED_SEQUENCE.get(self.next_index).copied() else {
            bail!("stage=delivery_mismatch: unexpected extra synthetic step");
        };
        ensure!(
            expected == step && is_synthetic_payload(step.message, step.wparam, step.lparam),
            "stage=delivery_mismatch: delivered step did not match expected sequence position"
        );
        self.next_index += 1;
        match step.kind {
            EventKind::Keyboard => self.keyboard_events += 1,
            EventKind::Pointer => self.pointer_events += 1,
        }
        Ok(())
    }

    fn finish(self) -> Result<DeliverySummary> {
        ensure!(
            self.next_index == EXPECTED_EVENTS
                && self.keyboard_events == EXPECTED_KEYBOARD_EVENTS
                && self.pointer_events == EXPECTED_POINTER_EVENTS,
            "stage=delivery_mismatch: incomplete synthetic delivery sequence"
        );
        Ok(DeliverySummary {
            delivered_events: self.next_index,
            keyboard_events: self.keyboard_events,
            pointer_events: self.pointer_events,
        })
    }
}

fn validate_session_ids(parent: u32, child: u32) -> Result<()> {
    ensure!(
        parent != 0 && parent != u32::MAX && child != 0 && child != u32::MAX && child != parent,
        "stage=session_policy: diagnostic requires distinct non-zero console and child sessions"
    );
    Ok(())
}

fn validate_token_context(system: bool, is_elevated: bool, sid: &str) -> Result<()> {
    ensure!(
        !system && !is_elevated,
        "stage=token_policy: diagnostic requires a limited non-SYSTEM user token"
    );
    ensure!(
        !sid.is_empty()
            && !sid.eq_ignore_ascii_case("S-1-5-18")
            && !sid.eq_ignore_ascii_case("S-1-5-19")
            && !sid.eq_ignore_ascii_case("S-1-5-20"),
        "stage=token_policy: diagnostic forbids system and service accounts"
    );
    Ok(())
}

fn validate_session_snapshot(
    snapshot: &Inventory,
    parent: u32,
    child: u32,
    direct_current: u32,
    direct_console: u32,
) -> Result<()> {
    validate_session_ids(parent, child)?;
    ensure!(
        direct_current == child && direct_console == parent,
        "stage=session_policy: direct process or console session changed"
    );
    ensure!(
        snapshot.console_session_id == Some(parent) && snapshot.current_session_id == child,
        "stage=session_policy: inventory console or current session does not match worker"
    );
    ensure!(
        snapshot.child_sessions_enabled != Some(false)
            && snapshot.child_session_id.is_none_or(|id| id == child),
        "stage=session_policy: Windows child sessions are disabled or another child is active"
    );
    ensure!(
        snapshot
            .sessions
            .iter()
            .filter(|session| session.session_id != parent)
            .all(|session| !session.is_console_session),
        "stage=session_policy: conflicting physical console session in inventory"
    );
    // A limited child token may only be able to enumerate itself or may lack
    // permission to read the parent's WTS protocol type. If the parent entry is
    // visible, it must remain the active non-RDP physical console.
    ensure!(
        snapshot
            .sessions
            .iter()
            .filter(|session| session.session_id == parent)
            .all(|session| {
                session.is_console_session
                    && session.connection_status == ConnectionStatus::Active
                    && matches!(
                        session.protocol,
                        SessionProtocol::Console | SessionProtocol::Unknown
                    )
                    && session
                        .protocol_type
                        .is_none_or(|protocol| protocol == PROTOCOL_CONSOLE)
            }),
        "stage=session_policy: parent physical console is missing or no longer active"
    );

    let mut matching_children = snapshot
        .sessions
        .iter()
        .filter(|session| session.session_id == child);
    let entry = matching_children
        .next()
        .context("stage=session_policy: cannot find child session in inventory")?;
    ensure!(
        matching_children.next().is_none(),
        "stage=session_policy: duplicate child session entries in inventory"
    );
    ensure!(
        !entry.is_console_session
            && entry.connection_status == ConnectionStatus::Active
            && entry.protocol == SessionProtocol::RemoteDesktop
            && entry.protocol_type == Some(PROTOCOL_RDP)
            && entry.belongs_to_console_account != Some(false),
        "stage=session_policy: child session is not an active non-console RDP session"
    );
    Ok(())
}

fn validate_desktop_snapshot(snapshot: &DesktopSnapshot) -> Result<()> {
    ensure!(
        snapshot.window_station_visible
            && snapshot
                .window_station_name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case("WinSta0")),
        "stage=desktop_policy: process window station is not interactive WinSta0"
    );
    let thread_desktop = snapshot
        .thread_desktop_name
        .as_deref()
        .context("stage=desktop_policy: thread desktop is unavailable")?;
    let input_desktop = snapshot
        .input_desktop_name
        .as_deref()
        .context("stage=desktop_policy: input desktop is unavailable")?;
    ensure!(
        thread_desktop.eq_ignore_ascii_case("Default")
            && input_desktop.eq_ignore_ascii_case("Default")
            && thread_desktop.eq_ignore_ascii_case(input_desktop),
        "stage=desktop_policy: thread is not on the live interactive Default input desktop"
    );
    Ok(())
}

fn validate_window_ownership(ownership: &WindowOwnership) -> Result<()> {
    ensure!(
        ownership.is_window
            && ownership.hwnd != 0
            && ownership.hwnd == ownership.expected_hwnd
            && ownership.expected_pid != 0
            && ownership.owner_pid == ownership.expected_pid
            && ownership.current_pid == ownership.expected_pid
            && ownership.expected_tid != 0
            && ownership.owner_tid == ownership.expected_tid
            && ownership.current_tid == ownership.expected_tid
            && ownership.client_width == WINDOW_WIDTH
            && ownership.client_height == WINDOW_HEIGHT
            && ownership.disabled
            && ownership.no_activate
            && !ownership.visible
            && !ownership.iconic
            && !ownership.is_foreground
            && !ownership.is_active
            && !ownership.is_focused,
        "stage=window_owner: owned synthetic window identity or non-activation invariant failed"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IncomingMessage {
    hwnd: usize,
    owner_pid: u32,
    owner_tid: u32,
    current_pid: u32,
    current_tid: u32,
    in_send_message: bool,
    message: u32,
    wparam: usize,
    lparam: isize,
}

/// Core acceptance predicate executed by the window procedure. Ordinary
/// user-generated messages, cross-process `SendMessage` calls, wrong handles,
/// wrong threads/processes, disarmed deliveries, and out-of-order/duplicate
/// messages are rejected without modifying state or recording anything.
fn accept_armed_message(slot: &mut Option<ArmedDispatch>, incoming: IncomingMessage) -> bool {
    let Some(state) = slot.as_mut() else {
        return false;
    };
    if state.delivered || incoming.in_send_message {
        return false;
    }
    if incoming.hwnd == 0
        || incoming.hwnd != state.hwnd
        || state.expected_pid == 0
        || incoming.owner_pid != state.expected_pid
        || incoming.current_pid != state.expected_pid
        || state.expected_tid == 0
        || incoming.owner_tid != state.expected_tid
        || incoming.current_tid != state.expected_tid
    {
        return false;
    }
    if !state
        .step
        .matches(incoming.message, incoming.wparam, incoming.lparam)
        || !is_synthetic_payload(incoming.message, incoming.wparam, incoming.lparam)
    {
        return false;
    }
    state.delivered = true;
    true
}

fn build_report(summary: DeliverySummary) -> Result<Value> {
    ensure!(
        summary.delivered_events == EXPECTED_EVENTS
            && summary.keyboard_events == EXPECTED_KEYBOARD_EVENTS
            && summary.pointer_events == EXPECTED_POINTER_EVENTS,
        "stage=report_invalid: synthetic delivery counts do not match fixed sequence"
    );
    Ok(json!({
        "stage": "complete",
        "scope": "targeted_window_messages_only",
        "isolation_verified": false,
        "input_isolation_verified": false,
        "system_wide_injection": false,
        "guards": {
            "limited_non_console_rdp_worker": true,
            "interactive_default_desktop": true,
            "thread_on_input_desktop": true,
            "owned_window_verified": true,
            "no_activation_or_focus_change": true,
            "rechecked_per_action": true,
            "ordinary_user_messages_excluded": true,
        },
        "delivery": {
            "mechanism": "post_message_owned_window",
            "sequence_verified": true,
            "expected_events": EXPECTED_EVENTS,
            "delivered_events": summary.delivered_events,
            "keyboard_events": summary.keyboard_events,
            "pointer_events": summary.pointer_events,
        },
    }))
}

/// Only fixed diagnostic codes leave this module. OS errors can contain
/// handles, session/process IDs, account names, or window titles.
fn failure_stage(error: &anyhow::Error) -> &'static str {
    if let Some(stage) = butterpollo_win_io::workstation::identity::WorkerIdentity::refusal(error) {
        return stage;
    }
    const STAGES: &[&str] = &[
        "delivery_mismatch",
        "delivery_timeout",
        "desktop_policy",
        "dispatch_reentrancy",
        "logon_identity",
        "message_post",
        "provider_link",
        "queue_overflow",
        "report_invalid",
        "session_policy",
        "token_policy",
        "window_class",
        "window_create",
        "window_owner",
    ];
    let text = error.to_string();
    let code = text
        .split(':')
        .next()
        .and_then(|prefix| prefix.strip_prefix("stage="));
    STAGES
        .iter()
        .copied()
        .find(|stage| Some(*stage) == code)
        .unwrap_or("unknown")
}

struct OwnedDesktop(HDESK);

impl Drop for OwnedDesktop {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by `OpenInputDesktop` and is closed once.
        unsafe {
            let _ = CloseDesktop(self.0);
        }
    }
}

fn user_object_name(handle: HANDLE) -> Option<String> {
    let mut buffer = [0u16; 256];
    let mut needed = 0u32;
    // SAFETY: `handle` is live for this call, `buffer` is writable for its
    // exact byte length, and `needed` is a live local out-parameter.
    unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_NAME,
            Some(buffer.as_mut_ptr().cast()),
            size_of::<[u16; 256]>() as u32,
            Some(&mut needed),
        )
    }
    .ok()?;
    if needed == 0 || needed as usize > size_of::<[u16; 256]>() {
        return None;
    }
    let end = buffer.iter().position(|unit| *unit == 0)?;
    if end == 0 {
        return None;
    }
    String::from_utf16(&buffer[..end]).ok()
}

fn window_station_visible(handle: HANDLE) -> bool {
    let mut flags = USEROBJECTFLAGS::default();
    let mut needed = 0u32;
    // SAFETY: `handle` is a borrowed window-station handle live for this call,
    // and `flags` is writable for its exact byte length.
    let ok = unsafe {
        GetUserObjectInformationW(
            handle,
            UOI_FLAGS,
            Some(std::ptr::from_mut(&mut flags).cast()),
            size_of::<USEROBJECTFLAGS>() as u32,
            Some(&mut needed),
        )
    }
    .is_ok();
    ok && needed as usize == size_of::<USEROBJECTFLAGS>()
        && (flags.dwFlags & (WSF_VISIBLE as u32)) != 0
}

pub(super) fn check_desktop() -> Result<()> {
    validate_desktop_snapshot(&observe_desktop())?;
    ensure!(
        super::endpoints::receives_input() == Some(true),
        "input desktop changed"
    );
    Ok(())
}

fn observe_desktop() -> DesktopSnapshot {
    // SAFETY: `GetProcessWindowStation` returns a borrowed handle for this process.
    let station = unsafe { GetProcessWindowStation() }.ok();
    let (window_station_name, window_station_visible) = match station {
        Some(handle) if !handle.0.is_null() => {
            let raw = HANDLE(handle.0);
            (user_object_name(raw), window_station_visible(raw))
        }
        _ => (None, false),
    };

    // SAFETY: `GetCurrentThreadId` has no preconditions and `GetThreadDesktop`
    // returns a borrowed handle for this thread.
    let thread_desktop_name = unsafe { GetThreadDesktop(GetCurrentThreadId()) }
        .ok()
        .filter(|handle| !handle.0.is_null())
        .and_then(|handle| user_object_name(HANDLE(handle.0)));

    // SAFETY: `OpenInputDesktop` requests read-only object access and any
    // returned handle is immediately owned by `OwnedDesktop`.
    let input_desktop_name =
        unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) }
            .ok()
            .filter(|handle| !handle.0.is_null())
            .and_then(|desktop| {
                let owned = OwnedDesktop(desktop);
                user_object_name(HANDLE((owned.0).0))
            });

    DesktopSnapshot {
        window_station_name,
        window_station_visible,
        thread_desktop_name,
        input_desktop_name,
    }
}

struct LiveEnvironment {
    parent: u32,
    child: u32,
    logon: ProbeLogon,
    identity: butterpollo_win_io::workstation::identity::WorkerObservation,
}

impl LiveEnvironment {
    fn verify_token() -> Result<()> {
        let system = is_system();
        let is_elevated = elevated().context("stage=token_policy")?;
        let sid = own_sid().context("stage=token_policy")?;
        validate_token_context(system, is_elevated, &sid)
    }

    fn verify_session(parent: u32, child: u32) -> Result<()> {
        let direct_current = current_session().context("stage=session_policy")?;
        let direct_console = console_session();
        let snapshot = inventory().context("stage=session_policy")?;
        validate_session_snapshot(&snapshot, parent, child, direct_current, direct_console)
    }

    fn establish(parent: u32, child: u32) -> Result<Self> {
        validate_session_ids(parent, child)?;
        Self::verify_token()?;
        Self::verify_session(parent, child)?;
        let logon = ProbeLogon::observe(child)
            .context("stage=logon_identity: cannot identify active child logon")?;
        ensure!(
            logon.session() == child,
            "stage=logon_identity: observed logon session mismatch"
        );
        validate_desktop_snapshot(&observe_desktop())?;
        ensure!(
            super::endpoints::receives_input() == Some(true),
            "stage=desktop_policy: the thread desktop is not receiving input"
        );
        ensure!(
            logon.unchanged(),
            "stage=logon_identity: child logon changed during initialization"
        );
        Ok(Self {
            parent,
            child,
            logon,
            identity: butterpollo_win_io::workstation::identity::WorkerObservation::capture(
                parent, child,
            )
            .context("stage=logon_identity")?,
        })
    }

    fn verify(&self) -> Result<()> {
        self.identity.recheck().context("stage=logon_identity")?;
        Self::verify_token()?;
        ensure!(
            self.logon.session() == self.child && self.logon.unchanged(),
            "stage=logon_identity: child logon changed"
        );
        Self::verify_session(self.parent, self.child)?;
        validate_desktop_snapshot(&observe_desktop())?;
        ensure!(
            super::endpoints::receives_input() == Some(true),
            "stage=desktop_policy: the thread desktop is not receiving input"
        );
        ensure!(
            self.logon.unchanged(),
            "stage=logon_identity: child logon changed during verification"
        );
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum WindowFault {
    Activation,
    UnexpectedMarker,
}

thread_local! {
    static ARMED_DISPATCH: Cell<Option<ArmedDispatch>> = const { Cell::new(None) };
    // Both windows share one thread and our private class. Keep only the
    // first reason, including messages dispatched between ownership checks.
    static WINDOW_FAULT: Cell<Option<WindowFault>> = const { Cell::new(None) };
}

fn observe_unaccepted(message: u32, wparam: usize, lparam: isize) {
    let fault = match message {
        WM_SETFOCUS => WindowFault::Activation,
        WM_ACTIVATE if wparam & 0xffff != 0 => WindowFault::Activation,
        WM_NCACTIVATE if wparam != 0 => WindowFault::Activation,
        _ if is_synthetic_payload(message, wparam, lparam) => WindowFault::UnexpectedMarker,
        _ => return,
    };
    WINDOW_FAULT.with(|slot| slot.set(slot.get().or(Some(fault))));
}

fn check_window_fault() -> Result<()> {
    match WINDOW_FAULT.with(Cell::get) {
        None => Ok(()),
        Some(WindowFault::Activation) => {
            bail!("stage=window_owner: unexpected activation or focus")
        }
        Some(WindowFault::UnexpectedMarker) => bail!("stage=delivery_mismatch: unexpected marker"),
    }
}

fn observe_dispatch(incoming: IncomingMessage) {
    ARMED_DISPATCH.with(|slot| {
        let mut current = slot.get();
        if WINDOW_FAULT.with(Cell::get).is_none() && accept_armed_message(&mut current, incoming) {
            slot.set(current);
        } else {
            // A marker can also arrive through a nested dispatch. It may
            // never satisfy a different HWND or a later step.
            observe_unaccepted(incoming.message, incoming.wparam, incoming.lparam);
        }
    });
}

struct DispatchArmGuard {
    active: bool,
}

impl DispatchArmGuard {
    fn arm(hwnd: HWND, expected_pid: u32, expected_tid: u32, step: SyntheticStep) -> Result<Self> {
        ARMED_DISPATCH.with(|slot| {
            ensure!(
                slot.get().is_none(),
                "stage=dispatch_reentrancy: nested synthetic dispatch is forbidden"
            );
            slot.set(Some(ArmedDispatch {
                hwnd: hwnd.0 as usize,
                expected_pid,
                expected_tid,
                step,
                delivered: false,
            }));
            Ok(Self { active: true })
        })
    }

    fn disarm(mut self) -> bool {
        self.active = false;
        ARMED_DISPATCH
            .with(|slot| slot.take())
            .is_some_and(|state| state.delivered)
    }
}

impl Drop for DispatchArmGuard {
    fn drop(&mut self) {
        if self.active {
            ARMED_DISPATCH.with(|slot| {
                slot.set(None);
            });
        }
    }
}

/// One private class and two independent top-level windows. Keep both alive
/// until the last check and release the class even on partial construction.
struct SyntheticInputWindows {
    target: HWND,
    sentinel: HWND,
    module: HMODULE,
    expected_pid: u32,
    expected_tid: u32,
}

impl SyntheticInputWindows {
    fn create() -> Result<Self> {
        // SAFETY: `GetCurrentProcessId` and `GetCurrentThreadId` have no
        // preconditions; `module` and `INPUT_CLASS` are live during window
        // class registration and creation on this thread.
        unsafe {
            let expected_pid = GetCurrentProcessId();
            let expected_tid = GetCurrentThreadId();
            let module = GetModuleHandleW(None).context("stage=window_class")?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(synthetic_window_proc),
                hInstance: HINSTANCE(module.0),
                lpszClassName: INPUT_CLASS,
                ..Default::default()
            };
            // Never use an existing class with an unverified window procedure.
            ensure!(RegisterClassW(&class) != 0, "stage=window_class");
            let mut windows = Self {
                target: HWND::default(),
                sentinel: HWND::default(),
                module,
                expected_pid,
                expected_tid,
            };
            // A failed nested registration must never clear a live fault.
            WINDOW_FAULT.with(|slot| slot.set(None));
            let create = || -> Result<HWND> {
                let hwnd = CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
                    INPUT_CLASS,
                    PCWSTR::null(),
                    WS_POPUP | WS_DISABLED,
                    0,
                    0,
                    WINDOW_WIDTH,
                    WINDOW_HEIGHT,
                    None,
                    None,
                    Some(HINSTANCE(module.0)),
                    None,
                )
                .context("stage=window_create")?;
                ensure!(!hwnd.is_invalid(), "stage=window_create: null HWND");
                Ok(hwnd)
            };
            windows.target = create()?;
            windows.sentinel = create()?;
            windows.verify_ownership()?;
            Ok(windows)
        }
    }

    fn inspect_ownership(&self, hwnd: HWND) -> Result<WindowOwnership> {
        let mut owner_pid = 0u32;
        let mut client = RECT::default();
        // SAFETY: All queries are read-only against this thread's owned window
        // and write only to live stack locals.
        unsafe {
            let is_window = IsWindow(Some(hwnd)).as_bool();
            let owner_tid = GetWindowThreadProcessId(hwnd, Some(&mut owner_pid));
            let current_pid = GetCurrentProcessId();
            let current_tid = GetCurrentThreadId();
            let (client_width, client_height) = if is_window {
                GetClientRect(hwnd, &mut client).context("stage=window_owner")?;
                (client.right - client.left, client.bottom - client.top)
            } else {
                (0, 0)
            };
            Ok(WindowOwnership {
                is_window,
                hwnd: hwnd.0 as usize,
                expected_hwnd: hwnd.0 as usize,
                owner_pid,
                expected_pid: self.expected_pid,
                current_pid,
                owner_tid,
                expected_tid: self.expected_tid,
                current_tid,
                client_width,
                client_height,
                disabled: !IsWindowEnabled(hwnd).as_bool(),
                no_activate: GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE.0 != 0,
                visible: IsWindowVisible(hwnd).as_bool(),
                iconic: IsIconic(hwnd).as_bool(),
                is_foreground: GetForegroundWindow() == hwnd,
                is_active: GetActiveWindow() == hwnd,
                is_focused: GetFocus() == hwnd,
            })
        }
    }

    fn verify_ownership(&self) -> Result<()> {
        check_window_fault()?;
        ensure!(
            self.target != self.sentinel,
            "stage=window_owner: duplicate HWND"
        );
        for hwnd in [self.target, self.sentinel] {
            validate_window_ownership(&self.inspect_ownership(hwnd)?)?;
        }
        check_window_fault()
    }

    /// Never dispatch stray input. A stale or misdirected probe marker is a
    /// failure even if a correctly addressed message follows immediately.
    fn discard_unarmed(hwnd: HWND, msg: &MSG) -> Result<()> {
        ensure!(
            msg.hwnd == hwnd,
            "stage=window_owner: unexpected message destination"
        );
        observe_unaccepted(msg.message, msg.wParam.0, msg.lParam.0);
        check_window_fault()?;
        if !is_input_message(msg.message) {
            // SAFETY: Only housekeeping for this exact owned window is
            // dispatched here. The synthetic dispatch guard is disarmed.
            unsafe {
                DispatchMessageW(msg);
            }
        }
        check_window_fault()
    }

    /// Drain only these two windows. Check both before every post, again
    /// with its one expected message removed, and after dispatch.
    fn check_quiet(&self) -> Result<()> {
        self.verify_ownership()?;
        ARMED_DISPATCH.with(|slot| {
            ensure!(
                slot.get().is_none(),
                "stage=dispatch_reentrancy: cannot drain queue while dispatch is armed"
            );
            Ok(())
        })?;
        let mut msg = MSG::default();
        let mut drained = 0usize;
        for hwnd in [self.target, self.sentinel] {
            // SAFETY: Each filter selects one live window on this thread.
            while unsafe { PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() } {
                drained += 1;
                ensure!(
                    drained <= MAX_DRAIN_MESSAGES,
                    "stage=queue_overflow: excessive pre-existing window messages"
                );
                Self::discard_unarmed(hwnd, &msg)?;
            }
        }
        self.verify_ownership()
    }

    fn post_and_dispatch_step(
        &self,
        step: SyntheticStep,
        run_deadline: Instant,
        verify_env: &dyn Fn() -> Result<()>,
    ) -> Result<bool> {
        ensure!(
            Instant::now() < run_deadline,
            "stage=delivery_timeout: run expired"
        );
        ensure!(
            is_synthetic_payload(step.message, step.wparam, step.lparam),
            "stage=message_post: refused non-synthetic step payload"
        );
        verify_env()?;
        self.check_quiet()?;
        ensure!(
            Instant::now() < run_deadline,
            "stage=delivery_timeout: run expired"
        );

        // SAFETY: `self.target` was just verified to be a live window owned by
        // this exact process and thread. The post targets only `self.target`
        // and performs no system-wide injection.
        unsafe {
            PostMessageW(
                Some(self.target),
                step.message,
                WPARAM(step.wparam),
                LPARAM(step.lparam),
            )
            .context("stage=message_post")?;
        }

        let step_deadline = (Instant::now() + STEP_TIMEOUT).min(run_deadline);
        let mut last_recheck = Instant::now();
        let mut skipped = 0usize;
        let mut msg = MSG::default();
        loop {
            // SAFETY: `msg` is a live local and `PeekMessageW` is restricted to
            // this exact owned window handle on this thread.
            let has_message =
                unsafe { PeekMessageW(&mut msg, Some(self.target), 0, 0, PM_REMOVE).as_bool() };
            if has_message {
                if msg.hwnd == self.target
                    && step.matches(msg.message, msg.wParam.0, msg.lParam.0)
                    && is_synthetic_payload(msg.message, msg.wParam.0, msg.lParam.0)
                {
                    verify_env()?;
                    self.check_quiet()?;
                    ensure!(
                        Instant::now() < step_deadline,
                        "stage=delivery_timeout: step expired"
                    );
                    let guard = DispatchArmGuard::arm(
                        self.target,
                        self.expected_pid,
                        self.expected_tid,
                        step,
                    )?;
                    // SAFETY: `msg` was just dequeued for `self.target` on this
                    // thread; `TranslateMessage` is intentionally not called so
                    // no character translation occurs.
                    unsafe {
                        DispatchMessageW(&msg);
                    }
                    let delivered = guard.disarm();
                    verify_env()?;
                    self.check_quiet()?;
                    return Ok(delivered);
                }

                skipped += 1;
                ensure!(
                    skipped <= MAX_SKIPPED_PER_STEP,
                    "stage=queue_overflow: too many unrelated messages before synthetic step"
                );
                Self::discard_unarmed(self.target, &msg)?;
                continue;
            }

            ensure!(
                Instant::now() < step_deadline,
                "stage=delivery_timeout: synthetic window message was not delivered in time"
            );
            if last_recheck.elapsed() >= POLL_RECHECK_INTERVAL {
                verify_env()?;
                self.verify_ownership()?;
                last_recheck = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for SyntheticInputWindows {
    fn drop(&mut self) {
        // SAFETY: Destroy each window created so far on its owning thread
        // before unregistering the private class.
        unsafe {
            if !self.sentinel.is_invalid() && self.sentinel != self.target {
                let _ = DestroyWindow(self.sentinel);
            }
            if !self.target.is_invalid() {
                let _ = DestroyWindow(self.target);
            }
            let _ = UnregisterClassW(INPUT_CLASS, Some(HINSTANCE(self.module.0)));
        }
    }
}

// SAFETY: Called by Windows on the owning thread for this process's synthetic
// window; uses only supplied arguments, read-only ownership queries, and
// thread-local armed state.
unsafe extern "system" fn synthetic_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if !is_input_message(message) {
        observe_unaccepted(message, wparam.0, lparam.0);
    }
    match message {
        WM_NCHITTEST => LRESULT(HTNOWHERE as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATEANDEAT as isize),
        WM_ACTIVATE | WM_SETFOCUS | WM_CLOSE => LRESULT(0),
        WM_NCACTIVATE => LRESULT(if wparam.0 == 0 { 1 } else { 0 }),
        _ if is_input_message(message) => {
            let mut owner_pid = 0u32;
            // SAFETY: Read-only thread/process/send-state queries with a live
            // local out-parameter `owner_pid`.
            let (owner_tid, current_pid, current_tid, in_send_message) = unsafe {
                let tid = GetWindowThreadProcessId(hwnd, Some(&mut owner_pid));
                (
                    tid,
                    GetCurrentProcessId(),
                    GetCurrentThreadId(),
                    InSendMessageEx(None) != ISMEX_NOSEND,
                )
            };
            observe_dispatch(IncomingMessage {
                hwnd: hwnd.0 as usize,
                owner_pid,
                owner_tid,
                current_pid,
                current_tid,
                in_send_message,
                message,
                wparam: wparam.0,
                lparam: lparam.0,
            });
            LRESULT(0)
        }
        _ => {
            // SAFETY: Delegates non-input window lifecycle messages to Windows.
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
    }
}

trait ProbeBackend {
    fn verify_environment(&mut self) -> Result<()>;
    fn verify_windows(&mut self) -> Result<()>;
    fn deliver_step(&mut self, step: SyntheticStep) -> Result<bool>;
}

struct LiveBackend<'a> {
    env: LiveEnvironment,
    provider: &'a super::observer::GuardedLink,
    windows: SyntheticInputWindows,
    deadline: Instant,
}

impl LiveBackend<'_> {
    fn check(&self) -> Result<()> {
        self.env.verify()?;
        self.provider.check_live().context("stage=provider_link")
    }
}

impl ProbeBackend for LiveBackend<'_> {
    fn verify_environment(&mut self) -> Result<()> {
        self.provider
            .verify_child(self.env.parent, self.env.child)
            .context("stage=provider_link")?;
        self.check()
    }

    fn verify_windows(&mut self) -> Result<()> {
        self.windows.check_quiet()
    }

    fn deliver_step(&mut self, step: SyntheticStep) -> Result<bool> {
        self.windows
            .post_and_dispatch_step(step, self.deadline, &|| self.check())
    }
}

fn run_sequence<B: ProbeBackend>(backend: &mut B) -> Result<Value> {
    backend.verify_environment()?;
    backend.verify_windows()?;

    let mut tracker = SequenceTracker::new();
    for step in FIXED_SEQUENCE {
        backend.verify_environment()?;
        backend.verify_windows()?;
        let delivered = backend.deliver_step(step)?;
        ensure!(
            delivered,
            "stage=delivery_mismatch: synthetic message was not accepted by owned window"
        );
        tracker.record_verified(step)?;
        backend.verify_environment()?;
        backend.verify_windows()?;
    }

    let summary = tracker.finish()?;
    backend.verify_environment()?;
    backend.verify_windows()?;
    build_report(summary)
}

fn run_inner(parent: u32, child: u32, provider: &super::observer::GuardedLink) -> Result<Value> {
    let deadline = Instant::now() + RUN_TIMEOUT;
    let env = LiveEnvironment::establish(parent, child)?;
    provider
        .verify_child(parent, child)
        .context("stage=provider_link")?;
    env.verify()?;
    let windows = SyntheticInputWindows::create()?;
    let mut backend = LiveBackend {
        env,
        provider,
        windows,
        deadline,
    };
    run_sequence(&mut backend)
}

/// Runs the bounded targeted-window-message diagnostic inside a verified
/// limited non-console RDP child worker.
///
/// Both success JSON and error messages are sanitized to fixed schema values
/// and stage codes; no IDs, handles, titles, SIDs, or user content are emitted.
pub(super) fn run(
    parent: u32,
    child: u32,
    provider: &super::observer::GuardedLink,
) -> Result<Value> {
    run_inner(parent, child, provider).map_err(|error| anyhow::anyhow!(failure_stage(&error)))
}

#[cfg(test)]
pub(super) fn check_worker(parent: u32, child: u32) -> Result<()> {
    LiveEnvironment::establish(parent, child)
        .map(|_| ())
        .map_err(|error| anyhow::anyhow!(failure_stage(&error)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_win_io::workstation::SessionInfo;

    fn valid_inventory(parent: u32, child: u32) -> Inventory {
        Inventory {
            console_session_id: Some(parent),
            current_session_id: child,
            child_sessions_enabled: Some(true),
            child_session_id: None,
            child_session_id_known: true,
            sessions: vec![
                SessionInfo {
                    session_id: parent,
                    connection_status: ConnectionStatus::Active,
                    connection_status_code: 0,
                    protocol: SessionProtocol::Console,
                    protocol_type: Some(PROTOCOL_CONSOLE),
                    is_console_session: true,
                    belongs_to_console_account: Some(true),
                },
                SessionInfo {
                    session_id: child,
                    connection_status: ConnectionStatus::Active,
                    connection_status_code: 0,
                    protocol: SessionProtocol::RemoteDesktop,
                    protocol_type: Some(PROTOCOL_RDP),
                    is_console_session: false,
                    belongs_to_console_account: Some(true),
                },
            ],
        }
    }

    fn valid_desktop() -> DesktopSnapshot {
        DesktopSnapshot {
            window_station_name: Some(String::from("WinSta0")),
            window_station_visible: true,
            thread_desktop_name: Some(String::from("Default")),
            input_desktop_name: Some(String::from("Default")),
        }
    }

    fn valid_ownership() -> WindowOwnership {
        WindowOwnership {
            is_window: true,
            hwnd: 0x1234,
            expected_hwnd: 0x1234,
            owner_pid: 4242,
            expected_pid: 4242,
            current_pid: 4242,
            owner_tid: 7777,
            expected_tid: 7777,
            current_tid: 7777,
            client_width: WINDOW_WIDTH,
            client_height: WINDOW_HEIGHT,
            disabled: true,
            no_activate: true,
            visible: false,
            iconic: false,
            is_foreground: false,
            is_active: false,
            is_focused: false,
        }
    }

    #[test]
    fn rejects_system_elevated_and_service_tokens() {
        assert!(validate_token_context(false, false, "S-1-5-21-100-200-300-1001").is_ok());

        for (system, is_elevated, sid) in [
            (true, false, "S-1-5-21-100-200-300-1001"),
            (false, true, "S-1-5-21-100-200-300-1001"),
            (true, true, "S-1-5-18"),
            (false, false, "S-1-5-18"),
            (false, false, "s-1-5-18"),
            (false, false, "S-1-5-19"),
            (false, false, "S-1-5-20"),
            (false, false, ""),
        ] {
            let err = validate_token_context(system, is_elevated, sid).unwrap_err();
            assert_eq!(failure_stage(&err), "token_policy");
        }
    }

    #[test]
    fn rejects_wrong_console_child_session_protocol_and_ambiguous_inventory() {
        let base = valid_inventory(1, 2);
        assert!(validate_session_snapshot(&base, 1, 2, 2, 1).is_ok());

        // Limited child tokens may only enumerate themselves or fail to read
        // the parent's protocol type.
        let mut parent_hidden = base.clone();
        parent_hidden.sessions.remove(0);
        parent_hidden.sessions[0].belongs_to_console_account = None;
        assert!(validate_session_snapshot(&parent_hidden, 1, 2, 2, 1).is_ok());

        let mut parent_unknown_proto = base.clone();
        parent_unknown_proto.sessions[0].protocol = SessionProtocol::Unknown;
        parent_unknown_proto.sessions[0].protocol_type = None;
        assert!(validate_session_snapshot(&parent_unknown_proto, 1, 2, 2, 1).is_ok());

        // Invalid parent/child/direct session combinations.
        for (parent, child, direct_current, direct_console) in [
            (0, 2, 2, 0),
            (1, 0, 0, 1),
            (1, 1, 1, 1),
            (u32::MAX, 2, 2, u32::MAX),
            (1, u32::MAX, u32::MAX, 1),
            (1, 2, 1, 1),
            (1, 2, 3, 1),
            (1, 2, 2, 3),
        ] {
            let err =
                validate_session_snapshot(&base, parent, child, direct_current, direct_console)
                    .unwrap_err();
            assert_eq!(failure_stage(&err), "session_policy");
        }

        // Mutated adversarial inventory cases.
        let cases: &[fn(&mut Inventory)] = &[
            |inv| inv.console_session_id = None,
            |inv| inv.console_session_id = Some(2),
            |inv| inv.current_session_id = 1,
            |inv| inv.child_sessions_enabled = Some(false),
            |inv| inv.child_session_id = Some(3),
            |inv| inv.sessions[0].connection_status = ConnectionStatus::Disconnected,
            |inv| inv.sessions[0].protocol = SessionProtocol::RemoteDesktop,
            |inv| inv.sessions[0].protocol = SessionProtocol::Other,
            |inv| inv.sessions[0].protocol_type = Some(PROTOCOL_RDP),
            |inv| inv.sessions[0].is_console_session = false,
            |inv| inv.sessions[1].is_console_session = true,
            |inv| inv.sessions[1].connection_status = ConnectionStatus::Disconnected,
            |inv| inv.sessions[1].connection_status = ConnectionStatus::Connected,
            |inv| inv.sessions[1].connection_status = ConnectionStatus::Unknown,
            |inv| inv.sessions[1].protocol = SessionProtocol::Console,
            |inv| inv.sessions[1].protocol = SessionProtocol::Unknown,
            |inv| inv.sessions[1].protocol_type = None,
            |inv| inv.sessions[1].protocol_type = Some(PROTOCOL_CONSOLE),
            |inv| inv.sessions[1].belongs_to_console_account = Some(false),
            |inv| {
                inv.sessions.remove(1);
            },
            |inv| {
                let dup = inv.sessions[1].clone();
                inv.sessions.push(dup);
            },
            |inv| {
                inv.sessions.push(SessionInfo {
                    session_id: 3,
                    connection_status: ConnectionStatus::Active,
                    connection_status_code: 0,
                    protocol: SessionProtocol::Console,
                    protocol_type: Some(PROTOCOL_CONSOLE),
                    is_console_session: true,
                    belongs_to_console_account: None,
                });
            },
        ];
        for mutate in cases {
            let mut inv = base.clone();
            mutate(&mut inv);
            let err = validate_session_snapshot(&inv, 1, 2, 2, 1).unwrap_err();
            assert_eq!(failure_stage(&err), "session_policy");
        }
    }

    #[test]
    fn rejects_non_interactive_non_default_or_mismatched_desktop() {
        assert!(validate_desktop_snapshot(&valid_desktop()).is_ok());

        let mut case_folded = valid_desktop();
        case_folded.window_station_name = Some(String::from("winsta0"));
        case_folded.thread_desktop_name = Some(String::from("default"));
        case_folded.input_desktop_name = Some(String::from("DEFAULT"));
        assert!(validate_desktop_snapshot(&case_folded).is_ok());

        let cases: &[fn(&mut DesktopSnapshot)] = &[
            |d| d.window_station_visible = false,
            |d| d.window_station_name = None,
            |d| d.window_station_name = Some(String::from("Service-0x0-3e7$")),
            |d| d.thread_desktop_name = None,
            |d| d.thread_desktop_name = Some(String::from("Winlogon")),
            |d| d.thread_desktop_name = Some(String::from("Screen-saver")),
            |d| d.input_desktop_name = None,
            |d| d.input_desktop_name = Some(String::from("Winlogon")),
            |d| d.input_desktop_name = Some(String::from("Disconnect")),
        ];
        for mutate in cases {
            let mut snap = valid_desktop();
            mutate(&mut snap);
            let err = validate_desktop_snapshot(&snap).unwrap_err();
            assert_eq!(failure_stage(&err), "desktop_policy");
        }
    }

    #[test]
    fn rejects_invalid_window_ownership_geometry_visibility_or_focus() {
        assert!(validate_window_ownership(&valid_ownership()).is_ok());

        let cases: &[fn(&mut WindowOwnership)] = &[
            |o| o.is_window = false,
            |o| o.hwnd = 0,
            |o| o.hwnd = 0x5678,
            |o| o.owner_pid = 9999,
            |o| o.current_pid = 9999,
            |o| o.expected_pid = 0,
            |o| o.owner_tid = 8888,
            |o| o.current_tid = 8888,
            |o| o.expected_tid = 0,
            |o| o.client_width = 0,
            |o| o.client_height = 65,
            |o| o.disabled = false,
            |o| o.no_activate = false,
            |o| o.visible = true,
            |o| o.iconic = true,
            |o| o.is_foreground = true,
            |o| o.is_active = true,
            |o| o.is_focused = true,
        ];
        for mutate in cases {
            let mut own = valid_ownership();
            mutate(&mut own);
            let err = validate_window_ownership(&own).unwrap_err();
            assert_eq!(failure_stage(&err), "window_owner");
        }
    }

    #[test]
    fn ordinary_user_generated_messages_are_never_accepted_or_counted() {
        for step in FIXED_SEQUENCE {
            assert!(is_synthetic_payload(step.message, step.wparam, step.lparam));
            assert!(is_input_message(step.message));
        }

        // Ordinary user-generated keyboard, char, raw input, pointer, and mouse
        // messages must never classify as synthetic payloads.
        let ordinary_messages = [
            (WM_KEYDOWN, usize::from(b'A'), 0x001E_0001isize),
            (
                WM_KEYUP,
                usize::from(b'A'),
                0xC01E_0001u32 as usize as isize,
            ),
            (WM_KEYDOWN, SYNTHETIC_VK, 1isize),
            (WM_KEYUP, SYNTHETIC_VK, 0xC000_0001u32 as usize as isize),
            (WM_KEYDOWN, SYNTHETIC_VK, key_lparam(true)),
            (WM_KEYUP, SYNTHETIC_VK, key_lparam(false)),
            (0x0102, usize::from(b'a'), 1isize), // WM_CHAR
            (0x0104, usize::from(b'A'), 1isize), // WM_SYSKEYDOWN
            (WM_INPUT, 0, 0),
            (WM_MOUSEMOVE, 0, pointer_lparam(17, 23)),
            (WM_LBUTTONDOWN, MK_LBUTTON_FLAG, pointer_lparam(29, 37)),
            (WM_LBUTTONUP, 0, pointer_lparam(29, 37)),
            (
                WM_MOUSEMOVE,
                POINTER_SYNTHETIC_TAG | 0x0004,
                pointer_lparam(17, 23),
            ),
            (
                WM_LBUTTONDOWN,
                POINTER_SYNTHETIC_TAG,
                pointer_lparam(29, 37),
            ),
            (WM_MOUSEMOVE, POINTER_SYNTHETIC_TAG, pointer_lparam(-1, 23)),
            (
                WM_MOUSEMOVE,
                POINTER_SYNTHETIC_TAG,
                pointer_lparam(WINDOW_WIDTH as i16, 23),
            ),
            (
                WM_MOUSEMOVE,
                POINTER_SYNTHETIC_TAG,
                pointer_lparam(17, WINDOW_HEIGHT as i16),
            ),
            (0x0204, POINTER_SYNTHETIC_TAG, pointer_lparam(29, 37)), // WM_RBUTTONDOWN
            (0x0246, 1, pointer_lparam(29, 37)),                     // WM_POINTERDOWN
        ];
        for (msg, wp, lp) in ordinary_messages {
            assert!(!is_synthetic_payload(msg, wp, lp));
            assert!(is_input_message(msg));
        }

        // Armed acceptance gate must reject ordinary messages, wrong identity,
        // cross-process SendMessage, disarmed state, wrong step, and duplicates.
        let step = FIXED_SEQUENCE[0];
        let matching = IncomingMessage {
            hwnd: 0x1234,
            owner_pid: 100,
            owner_tid: 200,
            current_pid: 100,
            current_tid: 200,
            in_send_message: false,
            message: step.message,
            wparam: step.wparam,
            lparam: step.lparam,
        };
        let mut disarmed = None;
        assert!(!accept_armed_message(&mut disarmed, matching));

        let mut armed = Some(ArmedDispatch {
            hwnd: 0x1234,
            expected_pid: 100,
            expected_tid: 200,
            step,
            delivered: false,
        });
        // Ordinary user keydown cannot mark delivered.
        assert!(!accept_armed_message(
            &mut armed,
            IncomingMessage {
                message: WM_KEYDOWN,
                wparam: usize::from(b'A'),
                lparam: 0x001E_0001,
                ..matching
            },
        ));
        assert!(!armed.unwrap().delivered);

        // Wrong HWND, PID, TID, InSendMessage, or next step cannot mark delivered.
        let rejected = [
            IncomingMessage {
                hwnd: 0x9999,
                ..matching
            },
            IncomingMessage {
                owner_pid: 101,
                ..matching
            },
            IncomingMessage {
                owner_tid: 201,
                ..matching
            },
            IncomingMessage {
                current_pid: 101,
                ..matching
            },
            IncomingMessage {
                current_tid: 201,
                ..matching
            },
            IncomingMessage {
                in_send_message: true,
                ..matching
            },
            IncomingMessage {
                message: FIXED_SEQUENCE[1].message,
                wparam: FIXED_SEQUENCE[1].wparam,
                lparam: FIXED_SEQUENCE[1].lparam,
                ..matching
            },
        ];
        for incoming in rejected {
            assert!(!accept_armed_message(&mut armed, incoming));
            assert!(!armed.unwrap().delivered);
        }

        // Exact matching synthetic message succeeds once; duplicate is rejected.
        assert!(accept_armed_message(&mut armed, matching));
        assert!(armed.unwrap().delivered);
        assert!(!accept_armed_message(&mut armed, matching));
    }

    #[test]
    fn a_sentinel_marker_or_stale_dispatch_invalidates_each_step() {
        for step in FIXED_SEQUENCE {
            let target = IncomingMessage {
                hwnd: 1,
                owner_pid: 2,
                owner_tid: 3,
                current_pid: 2,
                current_tid: 3,
                in_send_message: false,
                message: step.message,
                wparam: step.wparam,
                lparam: step.lparam,
            };
            let armed = ArmedDispatch {
                hwnd: target.hwnd,
                expected_pid: target.owner_pid,
                expected_tid: target.owner_tid,
                step,
                delivered: false,
            };
            for stale in [false, true] {
                WINDOW_FAULT.with(|slot| slot.set(None));
                if stale {
                    // This exact payload arrived before the target was armed.
                    observe_dispatch(target);
                }
                ARMED_DISPATCH.with(|slot| slot.set(Some(armed)));
                if !stale {
                    // Same thread and process, exact marker, wrong window.
                    observe_dispatch(IncomingMessage { hwnd: 4, ..target });
                }
                observe_dispatch(target);
                assert_eq!(ARMED_DISPATCH.with(Cell::take), Some(armed));
                assert_eq!(
                    failure_stage(&check_window_fault().unwrap_err()),
                    "delivery_mismatch"
                );
            }
            // A duplicate after a valid delivery also invalidates the run.
            WINDOW_FAULT.with(|slot| slot.set(None));
            ARMED_DISPATCH.with(|slot| slot.set(Some(armed)));
            observe_dispatch(target);
            assert!(check_window_fault().is_ok());
            observe_dispatch(target);
            assert!(ARMED_DISPATCH.with(Cell::take).unwrap().delivered);
            assert_eq!(
                failure_stage(&check_window_fault().unwrap_err()),
                "delivery_mismatch"
            );
        }
        WINDOW_FAULT.with(|slot| slot.set(None));
    }

    #[test]
    fn transient_activation_is_latched_but_distractors_are_ignored() {
        for (message, wparam) in [
            (WM_ACTIVATE, 1),
            (WM_ACTIVATE, 2),
            (WM_NCACTIVATE, 1),
            (WM_SETFOCUS, 0),
        ] {
            WINDOW_FAULT.with(|slot| slot.set(None));
            observe_unaccepted(WM_ACTIVATE, 0x10000, 0);
            observe_unaccepted(WM_NCACTIVATE, 0, 0);
            observe_unaccepted(WM_MOUSEMOVE, 0, pointer_lparam(17, 23));
            observe_unaccepted(WM_KEYDOWN, SYNTHETIC_VK, 1);
            assert!(check_window_fault().is_ok());
            observe_unaccepted(message, wparam, 0);
            observe_unaccepted(WM_ACTIVATE, 0, 0);
            observe_unaccepted(WM_MOUSEMOVE, POINTER_SYNTHETIC_TAG, pointer_lparam(17, 23));
            assert_eq!(
                failure_stage(&check_window_fault().unwrap_err()),
                "window_owner"
            );
        }
        WINDOW_FAULT.with(|slot| slot.set(None));
    }

    #[test]
    fn sequence_tracker_enforces_exact_order_and_rejects_partial_or_duplicate() {
        let mut tracker = SequenceTracker::new();
        assert!(tracker.record_verified(FIXED_SEQUENCE[1]).is_err());
        assert!(tracker.record_verified(FIXED_SEQUENCE[2]).is_err());

        for (index, step) in FIXED_SEQUENCE.into_iter().enumerate() {
            tracker.record_verified(step).unwrap();
            if index + 1 < FIXED_SEQUENCE.len() {
                assert!(tracker.record_verified(step).is_err());
            }
        }
        assert!(tracker.record_verified(FIXED_SEQUENCE[0]).is_err());
        let summary = tracker.finish().unwrap();
        assert_eq!(summary.delivered_events, 5);
        assert_eq!(summary.keyboard_events, 2);
        assert_eq!(summary.pointer_events, 3);

        let incomplete = SequenceTracker::new();
        assert_eq!(
            failure_stage(&incomplete.finish().unwrap_err()),
            "delivery_mismatch"
        );
    }

    struct MockBackend {
        env_checks: usize,
        window_checks: usize,
        fail_env_on: Option<usize>,
        fail_window_on: Option<usize>,
        withhold_step: Option<usize>,
        deliver_count: usize,
        injected_user_messages: usize,
    }

    impl MockBackend {
        fn new() -> Self {
            Self {
                env_checks: 0,
                window_checks: 0,
                fail_env_on: None,
                fail_window_on: None,
                withhold_step: None,
                deliver_count: 0,
                injected_user_messages: 0,
            }
        }
    }

    impl ProbeBackend for MockBackend {
        fn verify_environment(&mut self) -> Result<()> {
            self.env_checks += 1;
            if self.fail_env_on == Some(self.env_checks) {
                bail!("stage=desktop_policy: simulated mid-sequence desktop switch");
            }
            Ok(())
        }

        fn verify_windows(&mut self) -> Result<()> {
            self.window_checks += 1;
            if self.fail_window_on == Some(self.window_checks) {
                bail!("stage=window_owner: simulated mid-sequence ownership loss");
            }
            Ok(())
        }

        fn deliver_step(&mut self, step: SyntheticStep) -> Result<bool> {
            let index = self.deliver_count;
            self.deliver_count += 1;
            let mut slot = Some(ArmedDispatch {
                hwnd: 0x1234,
                expected_pid: 4242,
                expected_tid: 7777,
                step,
                delivered: false,
            });
            let base = IncomingMessage {
                hwnd: 0x1234,
                owner_pid: 4242,
                owner_tid: 7777,
                current_pid: 4242,
                current_tid: 7777,
                in_send_message: false,
                message: step.message,
                wparam: step.wparam,
                lparam: step.lparam,
            };
            // Feed ordinary user messages before the synthetic step; none may
            // satisfy delivery or be recorded.
            for _ in 0..self.injected_user_messages {
                assert!(!accept_armed_message(
                    &mut slot,
                    IncomingMessage {
                        message: WM_KEYDOWN,
                        wparam: usize::from(b'Z'),
                        lparam: 0x002C_0001,
                        ..base
                    },
                ));
                assert!(!accept_armed_message(
                    &mut slot,
                    IncomingMessage {
                        message: WM_MOUSEMOVE,
                        wparam: 0,
                        lparam: pointer_lparam(17, 23),
                        ..base
                    },
                ));
            }
            if self.withhold_step == Some(index) {
                return Ok(slot.unwrap().delivered);
            }
            assert!(accept_armed_message(&mut slot, base));
            Ok(slot.unwrap().delivered)
        }
    }

    #[test]
    fn orchestrator_rechecks_every_action_and_emits_strict_scoped_json() {
        let mut backend = MockBackend::new();
        backend.injected_user_messages = 3;
        let report = run_sequence(&mut backend).unwrap();

        // Initial check + pre/post per step (5 * 2) + final check = 12 checks each.
        assert_eq!(backend.env_checks, 12);
        assert_eq!(backend.window_checks, 12);

        assert_eq!(report["stage"], "complete");
        assert_eq!(report["scope"], "targeted_window_messages_only");
        assert_eq!(report["isolation_verified"], false);
        assert_eq!(report["input_isolation_verified"], false);
        assert_eq!(report["system_wide_injection"], false);
        assert_eq!(report["guards"]["limited_non_console_rdp_worker"], true);
        assert_eq!(report["guards"]["interactive_default_desktop"], true);
        assert_eq!(report["guards"]["thread_on_input_desktop"], true);
        assert_eq!(report["guards"]["owned_window_verified"], true);
        assert_eq!(report["guards"]["no_activation_or_focus_change"], true);
        assert_eq!(report["guards"]["rechecked_per_action"], true);
        assert_eq!(report["guards"]["ordinary_user_messages_excluded"], true);
        assert_eq!(report["delivery"]["mechanism"], "post_message_owned_window");
        assert_eq!(report["delivery"]["sequence_verified"], true);
        assert_eq!(report["delivery"]["expected_events"], 5);
        assert_eq!(report["delivery"]["delivered_events"], 5);
        assert_eq!(report["delivery"]["keyboard_events"], 2);
        assert_eq!(report["delivery"]["pointer_events"], 3);

        // Ensure zero IDs, handles, titles, class names, or user strings leak.
        let serialized = report.to_string();
        for forbidden in [
            "4242",
            "7777",
            "1234",
            "WinSta0",
            "RubylightWorkstationInputProbe",
            "S-1-5-",
            "hwnd",
            "pid",
            "tid",
            "session_id",
            "console_id",
            "title",
        ] {
            assert!(
                !serialized.contains(forbidden),
                "unexpected identifier or label in report: {forbidden}"
            );
        }
    }

    #[test]
    fn orchestrator_fails_closed_on_mid_sequence_guard_or_delivery_failure() {
        for fail_at in [1, 4, 8, 12] {
            let mut env_fail = MockBackend::new();
            env_fail.fail_env_on = Some(fail_at);
            let err = run_sequence(&mut env_fail).unwrap_err();
            assert_eq!(failure_stage(&err), "desktop_policy");

            let mut win_fail = MockBackend::new();
            win_fail.fail_window_on = Some(fail_at);
            let err = run_sequence(&mut win_fail).unwrap_err();
            assert_eq!(failure_stage(&err), "window_owner");
        }

        // If the synthetic step is withheld while only ordinary user messages
        // arrive, delivery must fail closed.
        let mut withheld = MockBackend::new();
        withheld.injected_user_messages = 4;
        withheld.withhold_step = Some(2);
        let err = run_sequence(&mut withheld).unwrap_err();
        assert_eq!(failure_stage(&err), "delivery_mismatch");
    }

    #[test]
    fn failure_stage_sanitizes_all_errors_to_fixed_codes() {
        let leaked = anyhow::anyhow!("HWND=0x1234 PID=9999 title=Private S-1-5-21")
            .context("stage=window_owner");
        assert_eq!(failure_stage(&leaked), "window_owner");
        assert_eq!(
            failure_stage(&anyhow::anyhow!("stage=custom_secret: leaked")),
            "unknown"
        );
        assert_eq!(
            failure_stage(&anyhow::anyhow!("untagged os error")),
            "unknown"
        );
    }

    // The pair deliberately refuses reuse of a registered class, even by
    // another test thread in this process.
    static WINDOW_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn owned_synthetic_window_delivers_only_synthetic_messages_without_activation() -> Result<()> {
        let _lock = WINDOW_TEST.lock().unwrap();
        // Invalid parent/child pairs always fail closed at session policy.
        assert_eq!(
            check_worker(0, 0).unwrap_err().to_string(),
            "session_policy"
        );
        assert_eq!(
            check_worker(1, 1).unwrap_err().to_string(),
            "session_policy"
        );

        let windows = SyntheticInputWindows::create()?;
        assert!(SyntheticInputWindows::create().is_err());
        assert!(windows.target != windows.sentinel);
        windows.check_quiet()?;

        // Directly dispatching ordinary user-style messages while armed must
        // never satisfy the synthetic step.
        {
            let guard = DispatchArmGuard::arm(
                windows.target,
                windows.expected_pid,
                windows.expected_tid,
                FIXED_SEQUENCE[0],
            )?;
            for hwnd in [windows.target, windows.sentinel] {
                // SAFETY: Both are this thread's verified disabled windows.
                // Dispatch only our own fixed, unmarked distraction.
                unsafe {
                    PostMessageW(
                        Some(hwnd),
                        WM_KEYDOWN,
                        WPARAM(usize::from(b'A')),
                        LPARAM(0x001E_0001),
                    )?;
                    let mut msg = MSG::default();
                    assert!(
                        PeekMessageW(&mut msg, Some(hwnd), WM_KEYDOWN, WM_KEYDOWN, PM_REMOVE)
                            .as_bool()
                    );
                    assert!(msg.hwnd == hwnd && msg.message == WM_KEYDOWN);
                    DispatchMessageW(&msg);
                }
            }
            assert!(!guard.disarm());
        }

        let deadline = Instant::now() + RUN_TIMEOUT;
        let mut tracker = SequenceTracker::new();
        for step in FIXED_SEQUENCE {
            // Queue ordinary user-style keyboard and pointer messages ahead of
            // each synthetic step; they must be silently discarded and never
            // counted or accepted.
            for hwnd in [windows.target, windows.sentinel] {
                // SAFETY: Both windows belong to this thread and process.
                unsafe {
                    PostMessageW(
                        Some(hwnd),
                        WM_KEYDOWN,
                        WPARAM(usize::from(b'A')),
                        LPARAM(0x001E_0001),
                    )?;
                    PostMessageW(
                        Some(hwnd),
                        WM_MOUSEMOVE,
                        WPARAM(0),
                        LPARAM(pointer_lparam(17, 23)),
                    )?;
                    PostMessageW(
                        Some(hwnd),
                        WM_LBUTTONDOWN,
                        WPARAM(MK_LBUTTON_FLAG),
                        LPARAM(pointer_lparam(29, 37)),
                    )?;
                }
            }
            let delivered = windows.post_and_dispatch_step(step, deadline, &|| Ok(()))?;
            assert!(delivered);
            tracker.record_verified(step)?;
            windows.check_quiet()?;
        }

        let report = build_report(tracker.finish()?)?;
        assert_eq!(report["stage"], "complete");
        assert_eq!(report["scope"], "targeted_window_messages_only");
        assert_eq!(report["isolation_verified"], false);
        assert_eq!(report["input_isolation_verified"], false);
        assert_eq!(report["delivery"]["delivered_events"], 5);
        Ok(())
    }

    #[test]
    #[ignore = "requires an idle interactive Windows test desktop"]
    fn owned_windows_reject_stale_and_misdirected_markers_and_activation() -> Result<()> {
        let _lock = WINDOW_TEST.lock().unwrap();
        validate_desktop_snapshot(&observe_desktop())?;
        // Put an extra marker in each queue before posting, after dequeue
        // and after dispatch. Even a late copy after the final step fails.
        for step in FIXED_SEQUENCE {
            for sentinel in [false, true] {
                for at_check in 1..=3 {
                    let windows = SyntheticInputWindows::create()?;
                    let checks = Cell::new(0);
                    let exercise =
                        windows.post_and_dispatch_step(step, Instant::now() + RUN_TIMEOUT, &|| {
                            checks.set(checks.get() + 1);
                            if checks.get() == at_check {
                                windows.verify_ownership()?;
                                let hwnd = if sentinel {
                                    windows.sentinel
                                } else {
                                    windows.target
                                };
                                // SAFETY: This test deliberately duplicates one fixed
                                // marker on one of its own two verified windows.
                                unsafe {
                                    PostMessageW(
                                        Some(hwnd),
                                        step.message,
                                        WPARAM(step.wparam),
                                        LPARAM(step.lparam),
                                    )?;
                                }
                            }
                            Ok(())
                        });
                    assert_eq!(checks.get(), at_check);
                    assert_eq!(failure_stage(&exercise.unwrap_err()), "delivery_mismatch");
                    assert!(SyntheticInputWindows::create().is_err());
                    assert_eq!(
                        failure_stage(&windows.check_quiet().unwrap_err()),
                        "delivery_mismatch"
                    );
                }
            }
        }

        for (message, wparam) in [(WM_SETFOCUS, 0), (WM_ACTIVATE, 1), (WM_NCACTIVATE, 1)] {
            let windows = SyntheticInputWindows::create()?;
            windows.check_quiet()?;
            // SAFETY: Simulate the notification directly in our own window
            // procedure. No Windows activation or focus change is requested.
            unsafe {
                let _ = synthetic_window_proc(windows.sentinel, message, WPARAM(wparam), LPARAM(0));
            }
            for hwnd in [windows.target, windows.sentinel] {
                validate_window_ownership(&windows.inspect_ownership(hwnd)?)?;
            }
            assert_eq!(
                failure_stage(&windows.check_quiet().unwrap_err()),
                "window_owner"
            );
        }
        Ok(())
    }
}
