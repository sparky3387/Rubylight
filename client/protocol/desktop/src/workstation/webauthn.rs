//! Nightjar Desktop Workstation Mode security-key (FIDO2 / WebAuthn) bridge
//! (`docs/designs/33-workstation-webauthn.md`).
//!
//! Enforces **zero silent background signing**:
//! - Every incoming `RWWA::Request` transitions `WebAuthnCeremony` into
//!   `AwaitingApproval` and surfaces the plain-language RP ID banner
//!   `"<PC Name> is asking for a security key for <rpId>"`.
//! - The local platform authenticator is invoked **only** after explicit user
//!   approval, on a dedicated background worker thread so the SDL3/egui render
//!   loop never blocks.
//! - Clicking Cancel, losing focus, disconnecting, handing off, revoking
//!   `security_key`, receiving `RWWA::Cancel`, or hitting the bounded deadline
//!   immediately triggers the shared [`CancelHandle`], sends `RWWA::Cancel`,
//!   clears the banner, and drops any late authenticator response.
//! - Platform backends:
//!   - Windows: dynamic `System32\webauthn.dll` loader (`WebAuthNGetApiVersionNumber`,
//!     `WebAuthNIsUserVerifyingPlatformAuthenticatorAvailable`,
//!     `WebAuthNAuthenticatorMakeCredential`, `WebAuthNAuthenticatorGetAssertion`,
//!     `WebAuthNCancelCurrentOperation`).
//!   - Linux: CTAP2 USB HID (`Usage Page 0xF1D0`) over native `/dev/hidraw*`.
//!   - macOS: CTAP2 USB HID (`Usage Page 0xF1D0`) over SDL3 HIDAPI.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use nightjar_core::work_webauthn::{
    CancelReason as WireCancelReason, MAX_TIMEOUT_MS, MAX_WEBAUTHN_PAYLOAD, NTE_USER_CANCELLED,
    Record,
};
use nightjar_policy::workstation::webauthn::{
    CancelReason as PolicyCancelReason, CeremonyError, CeremonyState, WebAuthnCeremony,
};

/// Windows `NTE_NOT_SUPPORTED` HRESULT when no compatible local authenticator exists.
pub const NTE_NOT_SUPPORTED: u32 = 0x8009_0029;
/// Windows `NTE_NO_KEY` / device-not-found style HRESULT when no FIDO2 HID key is plugged in.
pub const NTE_DEVICE_NOT_FOUND: u32 = 0x8009_0027;
/// Windows `E_INVALIDARG` HRESULT for malformed WebAuthn request CBOR payloads.
pub const E_INVALIDARG: u32 = 0x8007_0057;
/// FIDO Alliance CTAP2 HID Usage Page (`0xF1D0`).
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
pub const FIDO_HID_USAGE_PAGE: u16 = 0xF1D0;
/// `WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_2` (`webauthn.h`),
/// required so `webauthn.dll` honors `pCancellationId`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) const WEBAUTHN_MAKE_CREDENTIAL_OPTIONS_VERSION_2: u32 = 2;
/// `WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_3` (`webauthn.h`),
/// required so `webauthn.dll` honors `pCancellationId` (version 2 only adds
/// `pwszU2fAppId` / `pbU2fAppId`).
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) const WEBAUTHN_GET_ASSERTION_OPTIONS_VERSION_3: u32 = 3;

/// ABI-exact Win32 `GUID` (`guiddef.h` / `windows::core::GUID`) with 4-byte
/// alignment and 16-byte size, required by `WebAuthNGetCancellationId`,
/// `WebAuthNCancelCurrentOperation`, and `pCancellationId` in
/// `WEBAUTHN_AUTHENTICATOR_*_OPTIONS`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WinGuid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
impl WinGuid {
    pub const ZERO: Self = Self {
        data1: 0,
        data2: 0,
        data3: 0,
        data4: [0; 8],
    };

    /// Constructs a 4-byte-aligned Win32 `GUID` from 16 raw bytes matching
    /// in-memory Win32 `GUID` layout (`Data1`/`Data2`/`Data3` little-endian,
    /// `Data4` raw).
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self {
            data1: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            data2: u16::from_le_bytes([bytes[4], bytes[5]]),
            data3: u16::from_le_bytes([bytes[6], bytes[7]]),
            data4: [
                bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                bytes[15],
            ],
        }
    }

    pub const fn is_zero(self) -> bool {
        self.data1 == 0
            && self.data2 == 0
            && self.data3 == 0
            && matches!(self.data4, [0, 0, 0, 0, 0, 0, 0, 0])
    }
}

const _: () = {
    assert!(std::mem::size_of::<WinGuid>() == 16);
    assert!(std::mem::align_of::<WinGuid>() == 4);
    assert!(std::mem::offset_of!(WinGuid, data1) == 0);
    assert!(std::mem::offset_of!(WinGuid, data2) == 4);
    assert!(std::mem::offset_of!(WinGuid, data3) == 6);
    assert!(std::mem::offset_of!(WinGuid, data4) == 8);
};

/// Returns raw `clientDataJSON` bytes ONLY when present and non-empty so Windows
/// `webauthn.dll` never double-hashes a pre-hashed 32-byte `clientDataHash`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn resolve_windows_client_data_json(client_data_json: Option<&[u8]>) -> Option<&[u8]> {
    client_data_json.filter(|bytes| !bytes.is_empty())
}

type CancelHook = Box<dyn FnOnce() + Send>;

/// Atomic cancellation handle shared between the desktop event loop and the
/// background authenticator worker thread.
#[derive(Clone, Default)]
pub struct CancelHandle {
    cancelled: Arc<AtomicBool>,
    reason: Arc<Mutex<Option<WireCancelReason>>>,
    on_cancel: Arc<Mutex<Option<CancelHook>>>,
}

impl fmt::Debug for CancelHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelHandle")
            .field("cancelled", &self.is_cancelled())
            .field("reason", &self.reason())
            .finish()
    }
}

impl CancelHandle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn reason(&self) -> Option<WireCancelReason> {
        self.reason.lock().ok().and_then(|g| *g)
    }

    /// Registers a one-shot platform abort callback (for example Windows
    /// `WebAuthNCancelCurrentOperation`). If already cancelled, invokes `hook`
    /// immediately to eliminate any cancel-before-register race.
    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    pub fn set_hook(&self, hook: impl FnOnce() + Send + 'static) {
        let mut boxed: Option<CancelHook> = Some(Box::new(hook));
        {
            let Ok(mut slot) = self.on_cancel.lock() else {
                return;
            };
            if !self.is_cancelled() {
                *slot = boxed.take();
            }
        }
        if let Some(cb) = boxed {
            cb();
        }
    }

    /// Marks the ceremony cancelled and immediately invokes any registered
    /// platform abort hook outside internal locks.
    pub fn cancel(&self, reason: WireCancelReason) {
        if let Ok(mut guard) = self.reason.lock()
            && guard.is_none()
        {
            *guard = Some(reason);
        }
        self.cancelled.store(true, Ordering::Release);
        let hook = self.on_cancel.lock().ok().and_then(|mut slot| slot.take());
        if let Some(cb) = hook {
            cb();
        }
    }
}

/// Sanitized WebAuthn ceremony request handed to a local authenticator backend
/// strictly AFTER explicit user approval. CBOR bytes are zeroized on drop and
/// redacted from `Debug`.
#[derive(Clone)]
pub struct AuthenticatorRequest {
    pub ceremony_id: [u8; 16],
    pub rp_id: String,
    pub timeout_ms: u32,
    pub cbor: Vec<u8>,
}

impl fmt::Debug for AuthenticatorRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthenticatorRequest")
            .field("ceremony_id", &self.ceremony_id)
            .field("rp_id", &self.rp_id)
            .field("timeout_ms", &self.timeout_ms)
            .field("cbor_len", &self.cbor.len())
            .finish()
    }
}

impl Drop for AuthenticatorRequest {
    fn drop(&mut self) {
        self.cbor.fill(0);
    }
}

/// Result produced by a [`WorkWebAuthnBackend`] execution on the worker thread.
#[derive(Clone, PartialEq, Eq)]
pub enum BackendOutcome {
    /// Authenticator returned a signed CBOR payload (`status = 0`).
    Signed(Vec<u8>),
    /// Authenticator returned a non-zero Windows HRESULT error (empty CBOR).
    Error(u32),
    /// Ceremony was cancelled before signing completed.
    Cancelled(WireCancelReason),
}

impl fmt::Debug for BackendOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Signed(cbor) => f
                .debug_struct("Signed")
                .field("cbor_len", &cbor.len())
                .finish(),
            Self::Error(hr) => f
                .debug_tuple("Error")
                .field(&format_args!("0x{hr:08X}"))
                .finish(),
            Self::Cancelled(reason) => f.debug_tuple("Cancelled").field(reason).finish(),
        }
    }
}

/// Platform-pluggable local WebAuthn / CTAP2 authenticator backend.
///
/// Always invoked on a background worker thread (never the SDL3/egui UI thread)
/// and never before explicit user confirmation of the relying party ID.
pub trait WorkWebAuthnBackend: Send + Sync + 'static {
    /// Nonzero local WebAuthn API version reported for `RWWA::Version`.
    fn api_version(&self) -> u32;

    /// Executes an approved WebAuthn / CTAP2 request, aborting promptly when
    /// `cancel.is_cancelled()` becomes true.
    fn execute(&self, request: AuthenticatorRequest, cancel: CancelHandle) -> BackendOutcome;
}

/// Outbound `RWWA` v1 wire records produced by [`WorkWebAuthnBridge`] for the
/// runtime to seal and send over `Service::WebAuthn`.
#[derive(Clone, PartialEq, Eq)]
pub enum WebAuthnOutbound {
    Version {
        api_version: u32,
    },
    Response {
        ceremony_id: [u8; 16],
        status: u32,
        cbor: Vec<u8>,
    },
    Cancel {
        ceremony_id: [u8; 16],
        reason: WireCancelReason,
    },
}

impl fmt::Debug for WebAuthnOutbound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Version { api_version } => f
                .debug_struct("Version")
                .field("api_version", api_version)
                .finish(),
            Self::Response {
                ceremony_id,
                status,
                cbor,
            } => f
                .debug_struct("Response")
                .field("ceremony_id", ceremony_id)
                .field("status", &format_args!("0x{status:08X}"))
                .field("cbor_len", &cbor.len())
                .finish(),
            Self::Cancel {
                ceremony_id,
                reason,
            } => f
                .debug_struct("Cancel")
                .field("ceremony_id", ceremony_id)
                .field("reason", reason)
                .finish(),
        }
    }
}

struct PendingRequest {
    ceremony_id: [u8; 16],
    rp_id: String,
    cbor: Vec<u8>,
    deadline: Instant,
}

impl Drop for PendingRequest {
    fn drop(&mut self) {
        self.cbor.fill(0);
    }
}

struct InFlightCeremony {
    ceremony_id: [u8; 16],
    deadline: Instant,
    cancel: CancelHandle,
    rx: mpsc::Receiver<BackendOutcome>,
}

/// Stateful Nightjar Desktop coordinator for one active Workstation session's
/// `Service::WebAuthn` channel.
pub struct WorkWebAuthnBridge {
    pc_name: String,
    backend: Arc<dyn WorkWebAuthnBackend>,
    /// Serializes authenticator backend calls across rapid cancel -> approve transitions so a
    /// cancelled worker finishes releasing `/dev/hidraw*`, `SDL_hid_device`, or `webauthn.dll`
    /// before the next ceremony opens it.
    backend_gate: Arc<Mutex<()>>,
    ceremony: WebAuthnCeremony,
    pending: Option<PendingRequest>,
    in_flight: Option<InFlightCeremony>,
    grant_live: bool,
    focused: bool,
}

impl WorkWebAuthnBridge {
    pub fn new(pc_name: impl Into<String>, backend: Arc<dyn WorkWebAuthnBackend>) -> Self {
        Self {
            pc_name: pc_name.into(),
            backend,
            backend_gate: Arc::new(Mutex::new(())),
            ceremony: WebAuthnCeremony::new(),
            pending: None,
            in_flight: None,
            grant_live: false,
            focused: true,
        }
    }

    pub fn state(&self) -> &CeremonyState {
        self.ceremony.state()
    }

    #[cfg(test)]
    pub fn set_backend(&mut self, backend: Arc<dyn WorkWebAuthnBackend>) {
        self.backend = backend;
    }

    /// Updates live `security_key` grant status; revoking mid-ceremony aborts
    /// immediately and returns an outbound `RWWA::Cancel(GrantRevoked)`.
    pub fn set_grant_live(&mut self, live: bool) -> Option<WebAuthnOutbound> {
        if live {
            self.grant_live = true;
            None
        } else {
            self.on_grant_revoked()
        }
    }

    /// Updates local focus state; losing focus mid-ceremony aborts immediately
    /// and returns an outbound `RWWA::Cancel(UserCancelled)`.
    pub fn set_focused(&mut self, focused: bool) -> Option<WebAuthnOutbound> {
        if focused {
            self.focused = true;
            None
        } else {
            self.on_focus_lost()
        }
    }

    /// Processes one authenticated host `RWWA` v1 record.
    pub fn handle_incoming(&mut self, record: Record, now: Instant) -> Vec<WebAuthnOutbound> {
        match record {
            Record::Version { .. } => {
                let api_version = self.backend.api_version().max(1);
                vec![WebAuthnOutbound::Version { api_version }]
            }
            Record::Cancel {
                ceremony_id,
                reason,
            } => {
                if self
                    .ceremony
                    .on_host_cancel(ceremony_id, map_wire_to_policy_reason(reason))
                    .is_some()
                {
                    self.abort_local_workers(reason);
                }
                Vec::new()
            }
            Record::Request {
                ceremony_id,
                rp_id,
                timeout_ms,
                cbor,
            } => {
                let Some(parsed) = parse_ctap2_request(&cbor, "") else {
                    return vec![WebAuthnOutbound::Response {
                        ceremony_id,
                        status: E_INVALIDARG,
                        cbor: Vec::new(),
                    }];
                };
                if parsed.rp_id().is_empty() || parsed.rp_id() != rp_id {
                    return vec![WebAuthnOutbound::Response {
                        ceremony_id,
                        status: E_INVALIDARG,
                        cbor: Vec::new(),
                    }];
                }
                let clamped_timeout = timeout_ms.min(MAX_TIMEOUT_MS);
                match self.ceremony.receive_request(
                    &self.pc_name,
                    ceremony_id,
                    &rp_id,
                    clamped_timeout,
                    self.grant_live,
                    self.focused,
                ) {
                    Ok(_prompt) => {
                        let deadline = now + Duration::from_millis(u64::from(clamped_timeout));
                        self.pending = Some(PendingRequest {
                            ceremony_id,
                            rp_id,
                            cbor: cbor.to_vec(),
                            deadline,
                        });
                        // Never invoke the authenticator before explicit user approval.
                        Vec::new()
                    }
                    Err(err) => vec![WebAuthnOutbound::Cancel {
                        ceremony_id,
                        reason: map_ceremony_error_to_cancel(err),
                    }],
                }
            }
            Record::Response { .. } => Vec::new(),
        }
    }

    /// Handles explicit user click on **Use security key** in the RP ID banner.
    /// Spawns the local authenticator call on a background worker thread.
    pub fn approve(&mut self, ceremony_id: [u8; 16], now: Instant) -> Option<WebAuthnOutbound> {
        let pending = self.pending.as_ref()?;
        if pending.ceremony_id != ceremony_id {
            return None;
        }
        if now >= pending.deadline {
            self.pending = None;
            let _ = self
                .ceremony
                .on_host_cancel(ceremony_id, PolicyCancelReason::Timeout);
            return Some(WebAuthnOutbound::Cancel {
                ceremony_id,
                reason: WireCancelReason::Timeout,
            });
        }

        match self
            .ceremony
            .approve(ceremony_id, self.grant_live, self.focused)
        {
            Ok(_) => {}
            Err(CeremonyError::GrantRevoked) => {
                self.pending = None;
                return Some(WebAuthnOutbound::Cancel {
                    ceremony_id,
                    reason: WireCancelReason::GrantRevoked,
                });
            }
            Err(CeremonyError::FocusLost) => {
                self.pending = None;
                return Some(WebAuthnOutbound::Cancel {
                    ceremony_id,
                    reason: WireCancelReason::UserCancelled,
                });
            }
            Err(_) => return None,
        }

        let pending = self.pending.take()?;
        let remaining_ms = pending
            .deadline
            .saturating_duration_since(now)
            .as_millis()
            .clamp(1, u128::from(MAX_TIMEOUT_MS)) as u32;
        let cancel = CancelHandle::new();
        let cancel_worker = cancel.clone();
        let backend = Arc::clone(&self.backend);
        let backend_gate = Arc::clone(&self.backend_gate);
        let (tx, rx) = mpsc::channel();
        let request = AuthenticatorRequest {
            ceremony_id,
            rp_id: pending.rp_id.clone(),
            timeout_ms: remaining_ms,
            cbor: pending.cbor.clone(),
        };

        let spawned = std::thread::Builder::new()
            .name("nightjar-webauthn".to_owned())
            .spawn(move || {
                let _gate = backend_gate.lock().unwrap_or_else(|e| e.into_inner());
                if cancel_worker.is_cancelled() {
                    let _ = tx.send(BackendOutcome::Cancelled(
                        cancel_worker
                            .reason()
                            .unwrap_or(WireCancelReason::UserCancelled),
                    ));
                    return;
                }
                let outcome = backend.execute(request, cancel_worker);
                let _ = tx.send(outcome);
            });

        if spawned.is_err() {
            let _ = self.ceremony.cancel(Some(ceremony_id));
            return Some(WebAuthnOutbound::Cancel {
                ceremony_id,
                reason: WireCancelReason::UserCancelled,
            });
        }

        self.in_flight = Some(InFlightCeremony {
            ceremony_id,
            deadline: pending.deadline,
            cancel,
            rx,
        });
        None
    }

    /// Handles explicit user click on **Cancel** in the RP ID banner (or local cancel).
    pub fn cancel(&mut self, ceremony_id: Option<[u8; 16]>) -> Option<WebAuthnOutbound> {
        let cancelled = self.ceremony.cancel(ceremony_id)?;
        self.abort_local_workers(WireCancelReason::UserCancelled);
        Some(WebAuthnOutbound::Cancel {
            ceremony_id: cancelled.ceremony_id,
            reason: WireCancelReason::UserCancelled,
        })
    }

    /// Immediately aborts any pending/in-flight ceremony when `security_key` grant is revoked.
    pub fn on_grant_revoked(&mut self) -> Option<WebAuthnOutbound> {
        self.grant_live = false;
        let cancelled = self.ceremony.on_grant_revoked()?;
        self.abort_local_workers(WireCancelReason::GrantRevoked);
        Some(WebAuthnOutbound::Cancel {
            ceremony_id: cancelled.ceremony_id,
            reason: WireCancelReason::GrantRevoked,
        })
    }

    /// Immediately aborts any pending/in-flight ceremony on window focus loss.
    pub fn on_focus_lost(&mut self) -> Option<WebAuthnOutbound> {
        self.focused = false;
        let cancelled = self.ceremony.on_focus_lost()?;
        self.abort_local_workers(WireCancelReason::UserCancelled);
        Some(WebAuthnOutbound::Cancel {
            ceremony_id: cancelled.ceremony_id,
            reason: WireCancelReason::UserCancelled,
        })
    }

    /// Clears local ceremony state and aborts the worker when the `Service::WebAuthn`
    /// channel was already stopped or refused by the host.
    pub fn on_channel_stopped(&mut self) {
        let _ = self.ceremony.on_connection_lost();
        self.abort_local_workers(WireCancelReason::Disconnected);
    }

    /// Aborts any active ceremony with a specific wire cancellation reason
    /// (e.g. `GrantRevoked`, `IsolationLost`, or `Disconnected`).
    pub fn abort_with_reason(&mut self, reason: WireCancelReason) -> Option<WebAuthnOutbound> {
        let current_id = self.ceremony.prompt()?.ceremony_id;
        let _ = self
            .ceremony
            .on_host_cancel(current_id, map_wire_to_policy_reason(reason));
        self.abort_local_workers(reason);
        Some(WebAuthnOutbound::Cancel {
            ceremony_id: current_id,
            reason,
        })
    }

    /// Non-blocking tick called from the desktop event loop: checks bounded
    /// deadlines and drains any completed background authenticator result.
    pub fn poll(&mut self, now: Instant) -> Vec<WebAuthnOutbound> {
        // 1. Check awaiting-approval timeout.
        if let Some(pending) = self.pending.as_ref()
            && now >= pending.deadline
        {
            let ceremony_id = pending.ceremony_id;
            self.pending = None;
            let _ = self
                .ceremony
                .on_host_cancel(ceremony_id, PolicyCancelReason::Timeout);
            return vec![WebAuthnOutbound::Cancel {
                ceremony_id,
                reason: WireCancelReason::Timeout,
            }];
        }

        // 2. Check in-flight background authenticator worker non-blockingly.
        let Some(flight) = self.in_flight.as_ref() else {
            return Vec::new();
        };

        match flight.rx.try_recv() {
            Ok(outcome) => {
                let flight = self.in_flight.take().expect("in_flight present");
                match self
                    .ceremony
                    .complete(flight.ceremony_id, self.grant_live, self.focused)
                {
                    Ok(_) => vec![outcome_to_outbound(flight.ceremony_id, outcome)],
                    Err(CeremonyError::GrantRevoked) => vec![WebAuthnOutbound::Cancel {
                        ceremony_id: flight.ceremony_id,
                        reason: WireCancelReason::GrantRevoked,
                    }],
                    Err(CeremonyError::FocusLost) => vec![WebAuthnOutbound::Cancel {
                        ceremony_id: flight.ceremony_id,
                        reason: WireCancelReason::UserCancelled,
                    }],
                    Err(_) => {
                        // Already aborted/stale: drop late response silently.
                        Vec::new()
                    }
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                let flight = self.in_flight.take().expect("in_flight present");
                if self.ceremony.cancel(Some(flight.ceremony_id)).is_some() {
                    vec![WebAuthnOutbound::Cancel {
                        ceremony_id: flight.ceremony_id,
                        reason: WireCancelReason::UserCancelled,
                    }]
                } else {
                    Vec::new()
                }
            }
            Err(mpsc::TryRecvError::Empty) => {
                if now >= flight.deadline {
                    let flight = self.in_flight.take().expect("in_flight present");
                    flight.cancel.cancel(WireCancelReason::Timeout);
                    let _ = self
                        .ceremony
                        .on_host_cancel(flight.ceremony_id, PolicyCancelReason::Timeout);
                    vec![WebAuthnOutbound::Cancel {
                        ceremony_id: flight.ceremony_id,
                        reason: WireCancelReason::Timeout,
                    }]
                } else {
                    Vec::new()
                }
            }
        }
    }

    fn abort_local_workers(&mut self, reason: WireCancelReason) {
        self.pending = None;
        if let Some(flight) = self.in_flight.take() {
            flight.cancel.cancel(reason);
        }
    }
}

impl Drop for WorkWebAuthnBridge {
    fn drop(&mut self) {
        self.abort_local_workers(WireCancelReason::Disconnected);
    }
}

fn outcome_to_outbound(ceremony_id: [u8; 16], outcome: BackendOutcome) -> WebAuthnOutbound {
    match outcome {
        BackendOutcome::Signed(cbor) => {
            if !cbor.is_empty() && cbor.len() <= MAX_WEBAUTHN_PAYLOAD {
                WebAuthnOutbound::Response {
                    ceremony_id,
                    status: 0,
                    cbor,
                }
            } else {
                WebAuthnOutbound::Cancel {
                    ceremony_id,
                    reason: WireCancelReason::UserCancelled,
                }
            }
        }
        BackendOutcome::Error(status) => WebAuthnOutbound::Response {
            ceremony_id,
            status: if status == 0 {
                NTE_USER_CANCELLED
            } else {
                status
            },
            cbor: Vec::new(),
        },
        BackendOutcome::Cancelled(reason) => WebAuthnOutbound::Cancel {
            ceremony_id,
            reason,
        },
    }
}

const fn map_wire_to_policy_reason(reason: WireCancelReason) -> PolicyCancelReason {
    match reason {
        WireCancelReason::UserCancelled => PolicyCancelReason::UserCancelled,
        WireCancelReason::GrantRevoked => PolicyCancelReason::GrantRevoked,
        WireCancelReason::Disconnected => PolicyCancelReason::Disconnected,
        WireCancelReason::Timeout => PolicyCancelReason::Timeout,
        WireCancelReason::Busy => PolicyCancelReason::Busy,
        WireCancelReason::IsolationLost => PolicyCancelReason::IsolationLost,
    }
}

const fn map_ceremony_error_to_cancel(err: CeremonyError) -> WireCancelReason {
    match err {
        CeremonyError::Busy => WireCancelReason::Busy,
        CeremonyError::GrantRevoked => WireCancelReason::GrantRevoked,
        CeremonyError::FocusLost
        | CeremonyError::Invalid
        | CeremonyError::ApprovalRequired
        | CeremonyError::Stale => WireCancelReason::UserCancelled,
    }
}

/// Returns the native desktop platform WebAuthn / CTAP2 authenticator backend.
pub fn platform_webauthn_backend() -> Arc<dyn WorkWebAuthnBackend> {
    #[cfg(target_os = "windows")]
    {
        Arc::new(windows_backend::WindowsWebAuthnBackend::new())
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(linux_backend::LinuxCtapHidBackend)
    }
    #[cfg(target_os = "macos")]
    {
        Arc::new(macos_backend::MacOsCtapHidBackend)
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    {
        Arc::new(UnsupportedPlatformBackend)
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
struct UnsupportedPlatformBackend;

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
impl WorkWebAuthnBackend for UnsupportedPlatformBackend {
    fn api_version(&self) -> u32 {
        1
    }

    fn execute(&self, _request: AuthenticatorRequest, cancel: CancelHandle) -> BackendOutcome {
        if cancel.is_cancelled() {
            return BackendOutcome::Cancelled(
                cancel.reason().unwrap_or(WireCancelReason::UserCancelled),
            );
        }
        BackendOutcome::Error(NTE_NOT_SUPPORTED)
    }
}

// ===========================================================================
// Minimal bounded CBOR codec for structured WebAuthn requests & responses
// ===========================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, target_os = "windows")),
    allow(
        dead_code,
        reason = "Null variant is decoded on all OSes and only re-encoded on Windows/tests"
    )
)]
pub(crate) enum CborValue {
    Unsigned(u64),
    Negative(i64),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<CborValue>),
    Map(Vec<(CborValue, CborValue)>),
    Bool(bool),
    Null,
}

/// CTAP2 command byte for `authenticatorMakeCredential`.
pub const CTAP2_CMD_MAKE_CREDENTIAL: u8 = 0x01;
/// CTAP2 command byte for `authenticatorGetAssertion`.
pub const CTAP2_CMD_GET_ASSERTION: u8 = 0x02;
/// CTAP2 success status byte (`CTAP1_ERR_SUCCESS` / `CTAP2_OK`).
pub const CTAP2_STATUS_OK: u8 = 0x00;

/// Parsed sanitized CTAP2 request carried in `RWWA::Request.cbor` (no RDPEWA
/// wrapper or Windows `HWND`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, target_os = "windows")),
    allow(
        dead_code,
        reason = "Windows and tests inspect all parsed CTAP2 fields; Unix calls rp_id() only"
    )
)]
pub(crate) enum Ctap2Request {
    MakeCredential {
        client_data_hash: Vec<u8>,
        client_data_json: Option<Vec<u8>>,
        rp_id: String,
        rp_name: String,
        user_id: Vec<u8>,
        user_name: String,
        user_display_name: String,
        pub_key_algs: Vec<i32>,
        exclude_cred_ids: Vec<Vec<u8>>,
        require_resident_key: bool,
        user_verification: Option<bool>,
    },
    GetAssertion {
        rp_id: String,
        client_data_hash: Vec<u8>,
        client_data_json: Option<Vec<u8>>,
        allow_cred_ids: Vec<Vec<u8>>,
        user_verification: Option<bool>,
    },
}

impl CborValue {
    fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(b) => Some(b.as_slice()),
            _ => None,
        }
    }

    fn as_int(&self) -> Option<i64> {
        match self {
            Self::Unsigned(u) => i64::try_from(*u).ok(),
            Self::Negative(n) => Some(*n),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn map_get_str(&self, key: &str) -> Option<&CborValue> {
        let Self::Map(entries) = self else {
            return None;
        };
        entries
            .iter()
            .find(|(k, _)| k.as_text() == Some(key))
            .map(|(_, v)| v)
    }

    fn map_get_uint(&self, key: u64) -> Option<&CborValue> {
        let Self::Map(entries) = self else {
            return None;
        };
        entries
            .iter()
            .find(|(k, _)| matches!(k, CborValue::Unsigned(u) if *u == key))
            .map(|(_, v)| v)
    }
}

fn extract_ctap2_cred_ids(value: Option<&CborValue>) -> Vec<Vec<u8>> {
    let mut ids = Vec::new();
    let Some(CborValue::Array(items)) = value else {
        return ids;
    };
    for item in items {
        if let Some(raw) = item
            .as_bytes()
            .or_else(|| item.map_get_str("id").and_then(CborValue::as_bytes))
            && !raw.is_empty()
        {
            ids.push(raw.to_vec());
        }
    }
    ids
}

impl Ctap2Request {
    pub(crate) fn rp_id(&self) -> &str {
        match self {
            Self::MakeCredential { rp_id, .. } | Self::GetAssertion { rp_id, .. } => rp_id,
        }
    }
}

/// Parses sanitized CTAP2 command bytes (`0x01` MakeCredential or `0x02`
/// GetAssertion followed immediately by the CTAP2 CBOR parameter map).
pub(crate) fn parse_ctap2_request(bytes: &[u8], fallback_rp_id: &str) -> Option<Ctap2Request> {
    let (&cmd, cbor_body) = bytes.split_first()?;
    let map = decode_cbor(cbor_body)?;
    if !matches!(map, CborValue::Map(_)) {
        return None;
    }
    match cmd {
        CTAP2_CMD_MAKE_CREDENTIAL => {
            let client_data_hash = map.map_get_uint(1)?.as_bytes()?.to_vec();
            if client_data_hash.len() != 32 {
                return None;
            }
            let rp_map = map.map_get_uint(2)?;
            let rp_id = rp_map
                .map_get_str("id")
                .and_then(CborValue::as_text)
                .unwrap_or(fallback_rp_id)
                .to_owned();
            let rp_name = rp_map
                .map_get_str("name")
                .and_then(CborValue::as_text)
                .unwrap_or(&rp_id)
                .to_owned();
            let user_map = map.map_get_uint(3)?;
            let user_id = user_map
                .map_get_str("id")
                .and_then(CborValue::as_bytes)
                .unwrap_or(&[])
                .to_vec();
            let user_name = user_map
                .map_get_str("name")
                .and_then(CborValue::as_text)
                .unwrap_or("")
                .to_owned();
            let user_display_name = user_map
                .map_get_str("displayName")
                .and_then(CborValue::as_text)
                .unwrap_or(&user_name)
                .to_owned();
            let mut pub_key_algs = Vec::new();
            if let Some(CborValue::Array(params)) = map.map_get_uint(4) {
                for param in params {
                    if let Some(alg) = param
                        .map_get_str("alg")
                        .and_then(CborValue::as_int)
                        .or_else(|| param.as_int())
                        && let Ok(alg_i32) = i32::try_from(alg)
                    {
                        pub_key_algs.push(alg_i32);
                    }
                }
            }
            let exclude_cred_ids = extract_ctap2_cred_ids(map.map_get_uint(5));
            let options = map.map_get_uint(7);
            let require_resident_key = options
                .and_then(|o| o.map_get_str("rk"))
                .and_then(CborValue::as_bool)
                .unwrap_or(false);
            let user_verification = options
                .and_then(|o| o.map_get_str("uv"))
                .and_then(CborValue::as_bool);
            let client_data_json = map
                .map_get_uint(6)
                .and_then(|ext| ext.map_get_str("clientDataJson"))
                .and_then(|v| v.as_bytes().or_else(|| v.as_text().map(str::as_bytes)))
                .map(ToOwned::to_owned);
            Some(Ctap2Request::MakeCredential {
                client_data_hash,
                client_data_json,
                rp_id,
                rp_name,
                user_id,
                user_name,
                user_display_name,
                pub_key_algs,
                exclude_cred_ids,
                require_resident_key,
                user_verification,
            })
        }
        CTAP2_CMD_GET_ASSERTION => {
            let rp_id = map
                .map_get_uint(1)
                .and_then(CborValue::as_text)
                .unwrap_or(fallback_rp_id)
                .to_owned();
            let client_data_hash = map.map_get_uint(2)?.as_bytes()?.to_vec();
            if client_data_hash.len() != 32 {
                return None;
            }
            let allow_cred_ids = extract_ctap2_cred_ids(map.map_get_uint(3));
            let options = map.map_get_uint(5);
            let user_verification = options
                .and_then(|o| o.map_get_str("uv"))
                .and_then(CborValue::as_bool);
            let client_data_json = map
                .map_get_uint(4)
                .and_then(|ext| ext.map_get_str("clientDataJson"))
                .and_then(|v| v.as_bytes().or_else(|| v.as_text().map(str::as_bytes)))
                .map(ToOwned::to_owned);
            Some(Ctap2Request::GetAssertion {
                rp_id,
                client_data_hash,
                client_data_json,
                allow_cred_ids,
                user_verification,
            })
        }
        _ => None,
    }
}

/// Encodes a CTAP2 `authenticatorMakeCredential` response (`0x00` status byte
/// followed by the CTAP2 CBOR map `{1: fmt, 2: authData, 3: attStmt}`).
#[cfg(target_os = "windows")]
pub(crate) fn encode_ctap2_make_credential_response(
    fmt_name: &str,
    auth_data: &[u8],
    attestation_object: &[u8],
) -> Vec<u8> {
    let att_stmt = decode_cbor(attestation_object)
        .and_then(|obj| obj.map_get_str("attStmt").cloned())
        .unwrap_or_else(|| CborValue::Map(Vec::new()));
    let fmt_val = decode_cbor(attestation_object)
        .and_then(|obj| {
            obj.map_get_str("fmt")
                .and_then(CborValue::as_text)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| fmt_name.to_owned());
    let mut out = vec![CTAP2_STATUS_OK];
    encode_cbor(
        &CborValue::Map(vec![
            (CborValue::Unsigned(1), CborValue::Text(fmt_val)),
            (CborValue::Unsigned(2), CborValue::Bytes(auth_data.to_vec())),
            (CborValue::Unsigned(3), att_stmt),
        ]),
        &mut out,
    );
    out
}

/// Encodes a CTAP2 `authenticatorGetAssertion` response (`0x00` status byte
/// followed by the CTAP2 CBOR map `{1?: credential, 2: authData, 3: signature, 4?: user}`).
#[cfg(any(test, target_os = "windows"))]
pub(crate) fn encode_ctap2_get_assertion_response(
    cred_id: &[u8],
    auth_data: &[u8],
    signature: &[u8],
    user_handle: &[u8],
) -> Vec<u8> {
    let mut entries = Vec::with_capacity(4);
    if !cred_id.is_empty() {
        entries.push((
            CborValue::Unsigned(1),
            CborValue::Map(vec![
                (
                    CborValue::Text("id".to_owned()),
                    CborValue::Bytes(cred_id.to_vec()),
                ),
                (
                    CborValue::Text("type".to_owned()),
                    CborValue::Text("public-key".to_owned()),
                ),
            ]),
        ));
    }
    entries.push((CborValue::Unsigned(2), CborValue::Bytes(auth_data.to_vec())));
    entries.push((CborValue::Unsigned(3), CborValue::Bytes(signature.to_vec())));
    if !user_handle.is_empty() {
        entries.push((
            CborValue::Unsigned(4),
            CborValue::Map(vec![(
                CborValue::Text("id".to_owned()),
                CborValue::Bytes(user_handle.to_vec()),
            )]),
        ));
    }
    let mut out = vec![CTAP2_STATUS_OK];
    encode_cbor(&CborValue::Map(entries), &mut out);
    out
}

struct CborReader<'a> {
    data: &'a [u8],
    pos: usize,
    depth: usize,
}

const MAX_CBOR_DEPTH: usize = 16;

impl<'a> CborReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            depth: 0,
        }
    }

    fn read_u8(&mut self) -> Option<u8> {
        let b = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn read_exact(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn read_arg(&mut self, addl: u8) -> Option<u64> {
        match addl {
            0..=23 => Some(u64::from(addl)),
            24 => Some(u64::from(self.read_u8()?)),
            25 => {
                let b: [u8; 2] = self.read_exact(2)?.try_into().ok()?;
                Some(u64::from(u16::from_be_bytes(b)))
            }
            26 => {
                let b: [u8; 4] = self.read_exact(4)?.try_into().ok()?;
                Some(u64::from(u32::from_be_bytes(b)))
            }
            27 => {
                let b: [u8; 8] = self.read_exact(8)?.try_into().ok()?;
                Some(u64::from_be_bytes(b))
            }
            _ => None,
        }
    }

    fn read_value(&mut self) -> Option<CborValue> {
        if self.depth >= MAX_CBOR_DEPTH {
            return None;
        }
        let head = self.read_u8()?;
        let major = head >> 5;
        let addl = head & 0x1F;
        match major {
            0 => Some(CborValue::Unsigned(self.read_arg(addl)?)),
            1 => {
                let n = self.read_arg(addl)?;
                let signed = i64::try_from(n).ok()?;
                Some(CborValue::Negative((-1i64).checked_sub(signed)?))
            }
            2 => {
                let len = usize::try_from(self.read_arg(addl)?).ok()?;
                if len > MAX_WEBAUTHN_PAYLOAD {
                    return None;
                }
                Some(CborValue::Bytes(self.read_exact(len)?.to_vec()))
            }
            3 => {
                let len = usize::try_from(self.read_arg(addl)?).ok()?;
                if len > MAX_WEBAUTHN_PAYLOAD {
                    return None;
                }
                let raw = self.read_exact(len)?;
                Some(CborValue::Text(std::str::from_utf8(raw).ok()?.to_owned()))
            }
            4 => {
                let count = usize::try_from(self.read_arg(addl)?).ok()?;
                if count > 256 {
                    return None;
                }
                self.depth += 1;
                let mut items = Vec::with_capacity(count);
                for _ in 0..count {
                    items.push(self.read_value()?);
                }
                self.depth -= 1;
                Some(CborValue::Array(items))
            }
            5 => {
                let count = usize::try_from(self.read_arg(addl)?).ok()?;
                if count > 256 {
                    return None;
                }
                self.depth += 1;
                let mut entries: Vec<(CborValue, CborValue)> = Vec::with_capacity(count);
                for _ in 0..count {
                    let k = self.read_value()?;
                    let v = self.read_value()?;
                    if entries.iter().any(|(existing, _)| existing == &k) {
                        return None;
                    }
                    entries.push((k, v));
                }
                self.depth -= 1;
                Some(CborValue::Map(entries))
            }
            7 => match addl {
                20 => Some(CborValue::Bool(false)),
                21 => Some(CborValue::Bool(true)),
                22 => Some(CborValue::Null),
                _ => None,
            },
            _ => None,
        }
    }
}

pub(crate) fn decode_cbor(bytes: &[u8]) -> Option<CborValue> {
    if bytes.is_empty() || bytes.len() > MAX_WEBAUTHN_PAYLOAD {
        return None;
    }
    let mut reader = CborReader::new(bytes);
    let val = reader.read_value()?;
    if reader.pos == bytes.len() {
        Some(val)
    } else {
        None
    }
}

#[cfg(any(test, target_os = "windows"))]
fn encode_cbor_head(out: &mut Vec<u8>, major: u8, val: u64) {
    let prefix = major << 5;
    if val < 24 {
        out.push(prefix | (val as u8));
    } else if val <= u64::from(u8::MAX) {
        out.push(prefix | 24);
        out.push(val as u8);
    } else if val <= u64::from(u16::MAX) {
        out.push(prefix | 25);
        out.extend_from_slice(&(val as u16).to_be_bytes());
    } else if val <= u64::from(u32::MAX) {
        out.push(prefix | 26);
        out.extend_from_slice(&(val as u32).to_be_bytes());
    } else {
        out.push(prefix | 27);
        out.extend_from_slice(&val.to_be_bytes());
    }
}

#[cfg(any(test, target_os = "windows"))]
pub(crate) fn encode_cbor(val: &CborValue, out: &mut Vec<u8>) {
    match val {
        CborValue::Unsigned(u) => encode_cbor_head(out, 0, *u),
        CborValue::Negative(n) => {
            let encoded = (-1i64).wrapping_sub(*n) as u64;
            encode_cbor_head(out, 1, encoded);
        }
        CborValue::Bytes(b) => {
            encode_cbor_head(out, 2, b.len() as u64);
            out.extend_from_slice(b);
        }
        CborValue::Text(s) => {
            encode_cbor_head(out, 3, s.len() as u64);
            out.extend_from_slice(s.as_bytes());
        }
        CborValue::Array(items) => {
            encode_cbor_head(out, 4, items.len() as u64);
            for item in items {
                encode_cbor(item, out);
            }
        }
        CborValue::Map(entries) => {
            encode_cbor_head(out, 5, entries.len() as u64);
            for (k, v) in entries {
                encode_cbor(k, out);
                encode_cbor(v, out);
            }
        }
        CborValue::Bool(b) => out.push(if *b { 0xF5 } else { 0xF4 }),
        CborValue::Null => out.push(0xF6),
    }
}

// ===========================================================================
// Pure CTAPHID (FIDO2 USB HID, Usage Page 0xF1D0) framing & descriptor parser
// ===========================================================================

#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
const CTAPHID_PACKET_LEN: usize = 64;
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
const CTAPHID_BROADCAST_CID: u32 = 0xFFFF_FFFF;
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
const CTAPHID_CMD_INIT: u8 = 0x86;
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
const CTAPHID_CMD_CBOR: u8 = 0x90;
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
const CTAPHID_CMD_CANCEL: u8 = 0x91;
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
const CTAPHID_CMD_KEEPALIVE: u8 = 0xBB;
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
const CTAPHID_CMD_ERROR: u8 = 0xBF;
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
const CTAPHID_POLL_SLICE_MS: i32 = 50;

/// Inspects a raw USB HID report descriptor and returns `true` iff it declares
/// the FIDO Alliance CTAP Usage Page (`0xF1D0`, short item `0x06 0xD0 0xF1`).
#[cfg(any(test, target_os = "linux"))]
pub fn is_fido_hid_report_descriptor(desc: &[u8]) -> bool {
    let mut i = 0usize;
    while i < desc.len() {
        let prefix = desc[i];
        i += 1;
        if prefix == 0xFE {
            // Long item: 1-byte data size + 1-byte tag + data.
            if i + 2 > desc.len() {
                break;
            }
            let size = usize::from(desc[i]);
            i = i.saturating_add(2 + size);
            continue;
        }
        let size = match prefix & 0x03 {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        if i + size > desc.len() {
            break;
        }
        // Global item Usage Page has bType = 1 (bits 3..2 = 0b01) and bTag = 0 (bits 7..4 = 0).
        if (prefix & 0xFC) == 0x04 && size == 2 {
            let page = u16::from_le_bytes([desc[i], desc[i + 1]]);
            if page == FIDO_HID_USAGE_PAGE {
                return true;
            }
        }
        i += size;
    }
    false
}

/// Abstract 64-byte HID report transport implemented by Linux `hidraw`, macOS
/// `SDL_hid_*`, and deterministic mocks in unit tests.
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
pub(crate) trait CtapHidDevice {
    /// Writes a 64-byte CTAPHID packet (prefixed with report ID `0x00` inside
    /// the implementation as required by hidraw/hidapi).
    fn write_packet(&mut self, packet: &[u8; CTAPHID_PACKET_LEN]) -> Result<(), String>;

    /// Reads one 64-byte CTAPHID packet, returning `Ok(None)` on timeout.
    fn read_packet(&mut self, timeout_ms: i32) -> Result<Option<[u8; CTAPHID_PACKET_LEN]>, String>;
}

#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
fn check_hid_write_len(written: isize, expected: usize) -> Result<(), String> {
    if written < 0 {
        Err("FIDO HID write failed".to_owned())
    } else if (written as usize) != expected {
        Err(format!(
            "FIDO HID short write: wrote {written} of {expected} bytes"
        ))
    } else {
        Ok(())
    }
}

#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
fn send_ctaphid_message(
    dev: &mut dyn CtapHidDevice,
    cid: u32,
    cmd: u8,
    payload: &[u8],
) -> Result<(), String> {
    if payload.len() > usize::from(u16::MAX) {
        return Err("CTAPHID payload exceeds 16-bit length ceiling".to_owned());
    }
    let mut pkt = [0u8; CTAPHID_PACKET_LEN];
    pkt[0..4].copy_from_slice(&cid.to_be_bytes());
    pkt[4] = cmd | 0x80;
    let bcnt = payload.len() as u16;
    pkt[5..7].copy_from_slice(&bcnt.to_be_bytes());
    let first = payload.len().min(CTAPHID_PACKET_LEN - 7);
    pkt[7..7 + first].copy_from_slice(&payload[..first]);
    dev.write_packet(&pkt)?;

    let mut offset = first;
    let mut seq = 0u8;
    while offset < payload.len() {
        if seq >= 0x80 {
            return Err("CTAPHID sequence overflow".to_owned());
        }
        let mut cont = [0u8; CTAPHID_PACKET_LEN];
        cont[0..4].copy_from_slice(&cid.to_be_bytes());
        cont[4] = seq;
        let chunk = (payload.len() - offset).min(CTAPHID_PACKET_LEN - 5);
        cont[5..5 + chunk].copy_from_slice(&payload[offset..offset + chunk]);
        dev.write_packet(&cont)?;
        offset += chunk;
        seq += 1;
    }
    Ok(())
}

#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
enum RecvStatus {
    Complete { cmd: u8, payload: Vec<u8> },
    Cancelled(WireCancelReason),
    TimedOut,
}

#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
fn recv_ctaphid_message(
    dev: &mut dyn CtapHidDevice,
    expected_cid: u32,
    deadline: Instant,
    cancel: &CancelHandle,
    send_cancel_on_abort: bool,
) -> Result<RecvStatus, String> {
    loop {
        if cancel.is_cancelled() {
            if send_cancel_on_abort {
                let _ = send_ctaphid_message(dev, expected_cid, CTAPHID_CMD_CANCEL, &[]);
            }
            return Ok(RecvStatus::Cancelled(
                cancel.reason().unwrap_or(WireCancelReason::UserCancelled),
            ));
        }
        let now = Instant::now();
        if now >= deadline {
            if send_cancel_on_abort {
                let _ = send_ctaphid_message(dev, expected_cid, CTAPHID_CMD_CANCEL, &[]);
            }
            return Ok(RecvStatus::TimedOut);
        }
        let slice = deadline
            .saturating_duration_since(now)
            .as_millis()
            .clamp(1, CTAPHID_POLL_SLICE_MS as u128) as i32;

        let Some(pkt) = dev.read_packet(slice)? else {
            continue;
        };
        let cid = u32::from_be_bytes([pkt[0], pkt[1], pkt[2], pkt[3]]);
        if cid != expected_cid {
            continue;
        }
        let cmd = pkt[4];
        if cmd & 0x80 == 0 {
            continue;
        }
        if cmd == CTAPHID_CMD_KEEPALIVE {
            // Authenticator is waiting for user presence/touch; keep polling.
            continue;
        }
        let total_len = usize::from(u16::from_be_bytes([pkt[5], pkt[6]]));
        if total_len > MAX_WEBAUTHN_PAYLOAD {
            return Err("CTAPHID response exceeds 64 KiB cap".to_owned());
        }
        let mut out = Vec::with_capacity(total_len);
        let first = total_len.min(CTAPHID_PACKET_LEN - 7);
        out.extend_from_slice(&pkt[7..7 + first]);

        let mut expected_seq = 0u8;
        while out.len() < total_len {
            if cancel.is_cancelled() {
                if send_cancel_on_abort {
                    let _ = send_ctaphid_message(dev, expected_cid, CTAPHID_CMD_CANCEL, &[]);
                }
                return Ok(RecvStatus::Cancelled(
                    cancel.reason().unwrap_or(WireCancelReason::UserCancelled),
                ));
            }
            let now = Instant::now();
            if now >= deadline {
                if send_cancel_on_abort {
                    let _ = send_ctaphid_message(dev, expected_cid, CTAPHID_CMD_CANCEL, &[]);
                }
                return Ok(RecvStatus::TimedOut);
            }
            let slice = deadline
                .saturating_duration_since(now)
                .as_millis()
                .clamp(1, CTAPHID_POLL_SLICE_MS as u128) as i32;
            let Some(cont) = dev.read_packet(slice)? else {
                continue;
            };
            let cont_cid = u32::from_be_bytes([cont[0], cont[1], cont[2], cont[3]]);
            if cont_cid != expected_cid {
                continue;
            }
            if cont[4] == CTAPHID_CMD_KEEPALIVE {
                continue;
            }
            if cont[4] != expected_seq {
                return Err("CTAPHID continuation sequence mismatch".to_owned());
            }
            let chunk = (total_len - out.len()).min(CTAPHID_PACKET_LEN - 5);
            out.extend_from_slice(&cont[5..5 + chunk]);
            expected_seq = expected_seq.wrapping_add(1);
        }
        return Ok(RecvStatus::Complete { cmd, payload: out });
    }
}

/// Maps a raw CTAP2 CBOR response payload (leading status byte + CBOR map)
/// into a [`BackendOutcome`], ensuring only `CTAP2_STATUS_OK` (`0x00`) with a
/// non-empty CBOR body returns [`BackendOutcome::Signed`].
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
pub(crate) fn classify_ctap2_cbor_response(payload: Vec<u8>) -> BackendOutcome {
    match payload.first().copied() {
        Some(CTAP2_STATUS_OK) if payload.len() > 1 => BackendOutcome::Signed(payload),
        Some(CTAP2_STATUS_OK) | None => BackendOutcome::Error(E_INVALIDARG),
        Some(status) => map_ctap2_error_status(status),
    }
}

#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
fn map_ctap2_error_status(status: u8) -> BackendOutcome {
    match status {
        // CTAP2_ERR_OPERATION_DENIED (0x27), CTAP2_ERR_KEEPALIVE_CANCEL (0x2D)
        0x27 | 0x2D => BackendOutcome::Cancelled(WireCancelReason::UserCancelled),
        // CTAP2_ERR_USER_ACTION_TIMEOUT (0x3A)
        0x3A => BackendOutcome::Cancelled(WireCancelReason::Timeout),
        // CTAP1_ERR_INVALID_COMMAND/PARAMETER/LENGTH, CTAP2_ERR_CBOR_UNEXPECTED_TYPE/INVALID_CBOR/MISSING_PARAMETER
        0x01..=0x03 | 0x11 | 0x12 | 0x14 => BackendOutcome::Error(E_INVALIDARG),
        // CTAP2_ERR_NO_CREDENTIALS (0x2E)
        0x2E => BackendOutcome::Error(NTE_DEVICE_NOT_FOUND),
        // All other non-zero CTAP2 status codes (unsupported alg/option/PIN/etc.)
        _ => BackendOutcome::Error(NTE_NOT_SUPPORTED),
    }
}

/// Runs a complete CTAPHID_INIT + CTAPHID_CBOR exchange against one FIDO2 HID
/// device, honoring `cancel` and `timeout` at every 50 ms polling slice and
/// sending `CTAPHID_CANCEL` on abort so a YubiKey stops blinking immediately.
#[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
pub(crate) fn ctaphid_exchange(
    dev: &mut dyn CtapHidDevice,
    ceremony_id: [u8; 16],
    cbor_command: &[u8],
    timeout: Duration,
    cancel: &CancelHandle,
) -> BackendOutcome {
    if cancel.is_cancelled() {
        return BackendOutcome::Cancelled(
            cancel.reason().unwrap_or(WireCancelReason::UserCancelled),
        );
    }
    if cbor_command.is_empty() || cbor_command.len() > MAX_WEBAUTHN_PAYLOAD {
        return BackendOutcome::Error(E_INVALIDARG);
    }

    let deadline = Instant::now() + timeout;
    let nonce = &ceremony_id[..8];
    if send_ctaphid_message(dev, CTAPHID_BROADCAST_CID, CTAPHID_CMD_INIT, nonce).is_err() {
        return BackendOutcome::Error(NTE_DEVICE_NOT_FOUND);
    }

    let cid = match recv_ctaphid_message(dev, CTAPHID_BROADCAST_CID, deadline, cancel, false) {
        Ok(RecvStatus::Complete {
            cmd: CTAPHID_CMD_INIT,
            payload,
        }) if payload.len() >= 12 && &payload[..8] == nonce => {
            u32::from_be_bytes([payload[8], payload[9], payload[10], payload[11]])
        }
        Ok(RecvStatus::Cancelled(reason)) => return BackendOutcome::Cancelled(reason),
        Ok(RecvStatus::TimedOut) => return BackendOutcome::Cancelled(WireCancelReason::Timeout),
        _ => return BackendOutcome::Error(NTE_DEVICE_NOT_FOUND),
    };
    if cid == 0 || cid == CTAPHID_BROADCAST_CID {
        return BackendOutcome::Error(NTE_DEVICE_NOT_FOUND);
    }

    if send_ctaphid_message(dev, cid, CTAPHID_CMD_CBOR, cbor_command).is_err() {
        return BackendOutcome::Error(NTE_DEVICE_NOT_FOUND);
    }

    match recv_ctaphid_message(dev, cid, deadline, cancel, true) {
        Ok(RecvStatus::Complete {
            cmd: CTAPHID_CMD_CBOR,
            payload,
        }) => classify_ctap2_cbor_response(payload),
        Ok(RecvStatus::Complete {
            cmd: CTAPHID_CMD_ERROR,
            ..
        }) => BackendOutcome::Error(NTE_NOT_SUPPORTED),
        Ok(RecvStatus::Cancelled(reason)) => BackendOutcome::Cancelled(reason),
        Ok(RecvStatus::TimedOut) => BackendOutcome::Cancelled(WireCancelReason::Timeout),
        _ => BackendOutcome::Error(NTE_USER_CANCELLED),
    }
}

// ===========================================================================
// Shared SDL3 HIDAPI FIDO2 transport (macOS primary + Windows raw-CTAP2 path)
// ===========================================================================

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod sdl_fido_hid {
    use std::ffi::CStr;

    use sdl3_sys::everything::*;

    use super::{CTAPHID_PACKET_LEN, CtapHidDevice, FIDO_HID_USAGE_PAGE};

    pub(super) struct SdlFidoHidDevice(*mut SDL_hid_device);

    // SAFETY: Exclusively owned by the single WebAuthn worker thread and closed on drop.
    unsafe impl Send for SdlFidoHidDevice {}

    impl Drop for SdlFidoHidDevice {
        fn drop(&mut self) {
            // SAFETY: `self.0` was opened by `SDL_hid_open_path` and is closed once.
            unsafe { SDL_hid_close(self.0) };
        }
    }

    impl CtapHidDevice for SdlFidoHidDevice {
        fn write_packet(&mut self, packet: &[u8; CTAPHID_PACKET_LEN]) -> Result<(), String> {
            let mut report = [0u8; CTAPHID_PACKET_LEN + 1];
            report[0] = 0;
            report[1..].copy_from_slice(packet);
            // SAFETY: `self.0` is open and `report` is valid for 65 bytes.
            let n = unsafe { SDL_hid_write(self.0, report.as_ptr(), report.len()) };
            super::check_hid_write_len(n as isize, report.len())
                .map_err(|_| format!("SDL_hid_write failed or short on FIDO HID device (n={n})"))
        }

        fn read_packet(
            &mut self,
            timeout_ms: i32,
        ) -> Result<Option<[u8; CTAPHID_PACKET_LEN]>, String> {
            let mut buf = [0u8; CTAPHID_PACKET_LEN];
            // SAFETY: `self.0` is open and `buf` is valid for 64 bytes.
            let n =
                unsafe { SDL_hid_read_timeout(self.0, buf.as_mut_ptr(), buf.len(), timeout_ms) };
            if n < 0 {
                Err("SDL_hid_read_timeout failed on FIDO HID device".to_owned())
            } else if (n as usize) < CTAPHID_PACKET_LEN {
                Ok(None)
            } else {
                Ok(Some(buf))
            }
        }
    }

    pub(super) fn open_first_sdl_fido_hid() -> Option<SdlFidoHidDevice> {
        let mut handle = std::ptr::null_mut();
        // SAFETY: `SDL_hid_enumerate` returns a linked list freed below by `SDL_hid_free_enumeration`.
        unsafe {
            let head = SDL_hid_enumerate(0, 0);
            let mut cur = head;
            while !cur.is_null() {
                let info = &*cur;
                if info.usage_page == FIDO_HID_USAGE_PAGE && !info.path.is_null() {
                    let path = CStr::from_ptr(info.path);
                    let opened = SDL_hid_open_path(path.as_ptr());
                    if !opened.is_null() {
                        handle = opened;
                        break;
                    }
                }
                cur = info.next;
            }
            if !head.is_null() {
                SDL_hid_free_enumeration(head);
            }
        }
        (!handle.is_null()).then_some(SdlFidoHidDevice(handle))
    }
}

// ===========================================================================
// Windows native backend: dynamic System32\webauthn.dll loader
// ===========================================================================

#[cfg(target_os = "windows")]
mod windows_backend {
    use std::ffi::c_void;
    use std::sync::OnceLock;
    use std::time::Duration;

    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    use windows::core::{s, w};

    use super::{
        AuthenticatorRequest, BackendOutcome, CancelHandle, Ctap2Request, E_INVALIDARG,
        NTE_NOT_SUPPORTED, NTE_USER_CANCELLED, WEBAUTHN_GET_ASSERTION_OPTIONS_VERSION_3,
        WEBAUTHN_MAKE_CREDENTIAL_OPTIONS_VERSION_2, WinGuid, WorkWebAuthnBackend, ctaphid_exchange,
        encode_ctap2_get_assertion_response, encode_ctap2_make_credential_response,
        parse_ctap2_request, resolve_windows_client_data_json, sdl_fido_hid,
    };
    use nightjar_core::work_webauthn::CancelReason as WireCancelReason;

    const _: () = {
        assert!(std::mem::size_of::<WinGuid>() == std::mem::size_of::<windows::core::GUID>());
        assert!(std::mem::align_of::<WinGuid>() == std::mem::align_of::<windows::core::GUID>());
    };

    const WEBAUTHN_RP_ENTITY_INFORMATION_CURRENT_VERSION: u32 = 1;
    const WEBAUTHN_USER_ENTITY_INFORMATION_CURRENT_VERSION: u32 = 1;
    const WEBAUTHN_CLIENT_DATA_CURRENT_VERSION: u32 = 1;
    const WEBAUTHN_COSE_CREDENTIAL_PARAMETER_CURRENT_VERSION: u32 = 1;
    const WEBAUTHN_CREDENTIAL_CURRENT_VERSION: u32 = 1;

    #[repr(C)]
    struct WebAuthnRpEntityInformation {
        dw_version: u32,
        pwsz_id: *const u16,
        pwsz_name: *const u16,
        pwsz_icon: *const u16,
    }

    #[repr(C)]
    struct WebAuthnUserEntityInformation {
        dw_version: u32,
        cb_id: u32,
        pb_id: *const u8,
        pwsz_name: *const u16,
        pwsz_icon: *const u16,
        pwsz_display_name: *const u16,
    }

    #[repr(C)]
    struct WebAuthnClientData {
        dw_version: u32,
        cb_client_data_json: u32,
        pb_client_data_json: *const u8,
        pwsz_hash_alg_id: *const u16,
    }

    #[repr(C)]
    struct WebAuthnCoseCredentialParameter {
        dw_version: u32,
        pwsz_credential_type: *const u16,
        l_alg: i32,
    }

    #[repr(C)]
    struct WebAuthnCoseCredentialParameters {
        c_credential_parameters: u32,
        p_credential_parameters: *const WebAuthnCoseCredentialParameter,
    }

    #[repr(C)]
    struct WebAuthnCredential {
        dw_version: u32,
        cb_id: u32,
        pb_id: *const u8,
        pwsz_credential_type: *const u16,
    }

    #[repr(C)]
    struct WebAuthnCredentials {
        c_credentials: u32,
        p_credentials: *const WebAuthnCredential,
    }

    #[repr(C)]
    struct WebAuthnExtensions {
        c_extensions: u32,
        p_extensions: *const c_void,
    }

    #[repr(C)]
    struct WebAuthnMakeCredentialOptions {
        dw_version: u32,
        dw_timeout_milliseconds: u32,
        credential_list: WebAuthnCredentials,
        extensions: WebAuthnExtensions,
        dw_authenticator_attachment: u32,
        b_require_resident_key: i32,
        dw_user_verification_requirement: u32,
        dw_attestation_conveyance_preference: u32,
        dw_flags: u32,
        p_cancellation_id: *const WinGuid,
    }

    #[repr(C)]
    struct WebAuthnGetAssertionOptions {
        dw_version: u32,
        dw_timeout_milliseconds: u32,
        credential_list: WebAuthnCredentials,
        extensions: WebAuthnExtensions,
        dw_authenticator_attachment: u32,
        dw_user_verification_requirement: u32,
        dw_flags: u32,
        pwsz_u2f_app_id: *const u16,
        pb_u2f_app_id: *mut i32,
        p_cancellation_id: *const WinGuid,
    }

    #[repr(C)]
    struct WebAuthnCredentialAttestation {
        dw_version: u32,
        pwsz_format_type: *const u16,
        cb_authenticator_data: u32,
        pb_authenticator_data: *const u8,
        cb_attestation: u32,
        pb_attestation: *const u8,
        dw_attestation_decode_type: u32,
        pv_attestation_decode: *mut c_void,
        cb_attestation_object: u32,
        pb_attestation_object: *const u8,
        cb_credential_id: u32,
        pb_credential_id: *const u8,
    }

    #[repr(C)]
    struct WebAuthnAssertion {
        dw_version: u32,
        cb_authenticator_data: u32,
        pb_authenticator_data: *const u8,
        cb_signature: u32,
        pb_signature: *const u8,
        credential: WebAuthnCredential,
        cb_user_id: u32,
        pb_user_id: *const u8,
    }

    type FnGetApiVersionNumber = unsafe extern "system" fn() -> u32;
    type FnIsUvpaa = unsafe extern "system" fn(*mut i32) -> i32;
    type FnGetCancellationId = unsafe extern "system" fn(*mut WinGuid) -> i32;
    type FnCancelCurrentOperation = unsafe extern "system" fn(*const WinGuid) -> i32;
    type FnMakeCredential = unsafe extern "system" fn(
        *mut c_void,
        *const WebAuthnRpEntityInformation,
        *const WebAuthnUserEntityInformation,
        *const WebAuthnCoseCredentialParameters,
        *const WebAuthnClientData,
        *const WebAuthnMakeCredentialOptions,
        *mut *mut WebAuthnCredentialAttestation,
    ) -> i32;
    type FnGetAssertion = unsafe extern "system" fn(
        *mut c_void,
        *const u16,
        *const WebAuthnClientData,
        *const WebAuthnGetAssertionOptions,
        *mut *mut WebAuthnAssertion,
    ) -> i32;
    type FnFreeAttestation = unsafe extern "system" fn(*mut WebAuthnCredentialAttestation);
    type FnFreeAssertion = unsafe extern "system" fn(*mut WebAuthnAssertion);

    struct WebAuthnDll {
        get_api_version: FnGetApiVersionNumber,
        is_uvpaa: FnIsUvpaa,
        make_credential: FnMakeCredential,
        get_assertion: FnGetAssertion,
        cancel_current_operation: FnCancelCurrentOperation,
        free_attestation: FnFreeAttestation,
        free_assertion: FnFreeAssertion,
        get_cancellation_id: Option<FnGetCancellationId>,
    }

    // SAFETY: Inbox `webauthn.dll` function pointers stay valid for the process lifetime.
    unsafe impl Send for WebAuthnDll {}
    // SAFETY: Inbox `webauthn.dll` exported C functions are thread-safe and immutable once loaded.
    unsafe impl Sync for WebAuthnDll {}

    static WEBAUTHN_DLL: OnceLock<Result<WebAuthnDll, String>> = OnceLock::new();

    fn load_webauthn_dll() -> Result<&'static WebAuthnDll, String> {
        WEBAUTHN_DLL
            // SAFETY: Loads inbox `System32\webauthn.dll` with `LOAD_LIBRARY_SEARCH_SYSTEM32`
            // and resolves documented Microsoft WebAuthn ABI symbols once for process lifetime.
            .get_or_init(|| unsafe {
                let module = LoadLibraryExW(w!("webauthn.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                    .map_err(|e| format!("inbox webauthn.dll could not be loaded: {e}"))?;
                macro_rules! load {
                    ($name:literal, $ty:ty) => {{
                        let Some(ptr) = GetProcAddress(module, s!($name)) else {
                            let _ = FreeLibrary(module);
                            return Err(format!("webauthn.dll is missing {}", $name));
                        };
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(ptr)
                    }};
                }
                let get_cancellation_id = GetProcAddress(module, s!("WebAuthNGetCancellationId"))
                    .map(|ptr| {
                        std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            FnGetCancellationId,
                        >(ptr)
                    });
                Ok(WebAuthnDll {
                    get_api_version: load!("WebAuthNGetApiVersionNumber", FnGetApiVersionNumber),
                    is_uvpaa: load!(
                        "WebAuthNIsUserVerifyingPlatformAuthenticatorAvailable",
                        FnIsUvpaa
                    ),
                    make_credential: load!("WebAuthNAuthenticatorMakeCredential", FnMakeCredential),
                    get_assertion: load!("WebAuthNAuthenticatorGetAssertion", FnGetAssertion),
                    cancel_current_operation: load!(
                        "WebAuthNCancelCurrentOperation",
                        FnCancelCurrentOperation
                    ),
                    free_attestation: load!("WebAuthNFreeCredentialAttestation", FnFreeAttestation),
                    free_assertion: load!("WebAuthNFreeAssertion", FnFreeAssertion),
                    get_cancellation_id,
                })
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn to_wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn map_uv_bool(uv: Option<bool>) -> u32 {
        match uv {
            Some(true) => 1,  // WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED
            Some(false) => 3, // WEBAUTHN_USER_VERIFICATION_REQUIREMENT_DISCOURAGED
            None => 2,        // WEBAUTHN_USER_VERIFICATION_REQUIREMENT_PREFERRED
        }
    }

    unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        // SAFETY: `ptr` is a NUL-terminated UTF-16 string returned by `webauthn.dll`.
        while len < 256 && unsafe { *ptr.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `ptr` was checked non-null and walked for `len` valid UTF-16 code units above.
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        String::from_utf16_lossy(slice)
    }

    struct AttestationGuard<'a> {
        dll: &'a WebAuthnDll,
        ptr: *mut WebAuthnCredentialAttestation,
    }

    impl Drop for AttestationGuard<'_> {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: `self.ptr` was allocated by `WebAuthNAuthenticatorMakeCredential`.
                unsafe { (self.dll.free_attestation)(self.ptr) };
            }
        }
    }

    struct AssertionGuard<'a> {
        dll: &'a WebAuthnDll,
        ptr: *mut WebAuthnAssertion,
    }

    impl Drop for AssertionGuard<'_> {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: `self.ptr` was allocated by `WebAuthNAuthenticatorGetAssertion`.
                unsafe { (self.dll.free_assertion)(self.ptr) };
            }
        }
    }

    /// Native Windows backend delegating directly to inbox `System32\webauthn.dll`
    /// (supports USB/NFC YubiKeys and Windows Hello without extra crates).
    pub struct WindowsWebAuthnBackend;

    impl WindowsWebAuthnBackend {
        pub const fn new() -> Self {
            Self
        }

        #[allow(
            dead_code,
            reason = "Windows Hello platform-authenticator probe kept alongside DLL binding"
        )]
        pub fn is_uvpaa(&self) -> bool {
            let Ok(dll) = load_webauthn_dll() else {
                return false;
            };
            let mut available = 0i32;
            // SAFETY: valid mutable `BOOL` out-pointer.
            let hr = unsafe { (dll.is_uvpaa)(&mut available) };
            hr >= 0 && available != 0
        }
    }

    impl WorkWebAuthnBackend for WindowsWebAuthnBackend {
        fn api_version(&self) -> u32 {
            let Ok(dll) = load_webauthn_dll() else {
                return 1;
            };
            // SAFETY: pure query exported by inbox `webauthn.dll`.
            unsafe { (dll.get_api_version)() }.max(1)
        }

        fn execute(&self, request: AuthenticatorRequest, cancel: CancelHandle) -> BackendOutcome {
            if cancel.is_cancelled() {
                return BackendOutcome::Cancelled(
                    cancel.reason().unwrap_or(WireCancelReason::UserCancelled),
                );
            }
            let Some(ctap2) = parse_ctap2_request(&request.cbor, &request.rp_id) else {
                return BackendOutcome::Error(E_INVALIDARG);
            };
            let timeout_ms = request
                .timeout_ms
                .min(Duration::from_secs(120).as_millis() as u32);

            let has_client_data_json = match &ctap2 {
                Ctap2Request::MakeCredential {
                    client_data_json, ..
                }
                | Ctap2Request::GetAssertion {
                    client_data_json, ..
                } => resolve_windows_client_data_json(client_data_json.as_deref()).is_some(),
            };
            if !has_client_data_json {
                // `webauthn.dll` hashes `pbClientDataJSON` with `SHA-256`; passing raw
                // `client_data_hash` would double-hash it. Route pre-hashed CTAP2 bytes
                // directly over FIDO2 USB HID when available, or fail explicitly.
                let Some(mut dev) = sdl_fido_hid::open_first_sdl_fido_hid() else {
                    return BackendOutcome::Error(NTE_NOT_SUPPORTED);
                };
                return ctaphid_exchange(
                    &mut dev,
                    request.ceremony_id,
                    &request.cbor,
                    Duration::from_millis(u64::from(timeout_ms)),
                    &cancel,
                );
            }

            let Ok(dll) = load_webauthn_dll() else {
                return BackendOutcome::Error(NTE_NOT_SUPPORTED);
            };

            let mut cancellation_id = WinGuid::from_bytes(request.ceremony_id);
            if let Some(get_id) = dll.get_cancellation_id {
                let mut guid = WinGuid::ZERO;
                // SAFETY: valid 4-byte-aligned 16-byte Win32 `GUID` out-pointer.
                if unsafe { get_id(&mut guid) } >= 0 && !guid.is_zero() {
                    cancellation_id = guid;
                }
            }
            let cancel_fn = dll.cancel_current_operation;
            let cancel_guid = cancellation_id;
            cancel.set_hook(move || {
                // SAFETY: `cancel_guid` is a 4-byte-aligned 16-byte Win32 `GUID` passed by pointer
                // to `WebAuthNCancelCurrentOperation`, which is thread-safe per Microsoft docs.
                let _ = unsafe { cancel_fn(&cancel_guid) };
            });

            // SAFETY: returns current foreground HWND or NULL (valid for webauthn.dll).
            let hwnd = unsafe { GetForegroundWindow() }.0;
            let hash_alg = to_wide_nul("SHA-256");
            let public_key_wide = to_wide_nul("public-key");

            match ctap2 {
                Ctap2Request::MakeCredential {
                    client_data_hash: _,
                    client_data_json,
                    rp_id,
                    rp_name,
                    user_id,
                    user_name,
                    user_display_name,
                    pub_key_algs,
                    exclude_cred_ids,
                    require_resident_key,
                    user_verification,
                } => {
                    let Some(client_bytes) =
                        resolve_windows_client_data_json(client_data_json.as_deref())
                    else {
                        return BackendOutcome::Error(NTE_NOT_SUPPORTED);
                    };
                    let client_data = WebAuthnClientData {
                        dw_version: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
                        cb_client_data_json: client_bytes.len() as u32,
                        pb_client_data_json: client_bytes.as_ptr(),
                        pwsz_hash_alg_id: hash_alg.as_ptr(),
                    };
                    let rp_id_w = to_wide_nul(&rp_id);
                    let rp_name_w = to_wide_nul(&rp_name);
                    let rp = WebAuthnRpEntityInformation {
                        dw_version: WEBAUTHN_RP_ENTITY_INFORMATION_CURRENT_VERSION,
                        pwsz_id: rp_id_w.as_ptr(),
                        pwsz_name: rp_name_w.as_ptr(),
                        pwsz_icon: std::ptr::null(),
                    };

                    let user_name_w = to_wide_nul(&user_name);
                    let user_display_w = to_wide_nul(&user_display_name);
                    let user = WebAuthnUserEntityInformation {
                        dw_version: WEBAUTHN_USER_ENTITY_INFORMATION_CURRENT_VERSION,
                        cb_id: user_id.len() as u32,
                        pb_id: user_id.as_ptr(),
                        pwsz_name: user_name_w.as_ptr(),
                        pwsz_icon: std::ptr::null(),
                        pwsz_display_name: user_display_w.as_ptr(),
                    };

                    let algs = if pub_key_algs.is_empty() {
                        vec![-7i32, -257i32]
                    } else {
                        pub_key_algs
                    };
                    let cose_params: Vec<WebAuthnCoseCredentialParameter> = algs
                        .iter()
                        .map(|&alg| WebAuthnCoseCredentialParameter {
                            dw_version: WEBAUTHN_COSE_CREDENTIAL_PARAMETER_CURRENT_VERSION,
                            pwsz_credential_type: public_key_wide.as_ptr(),
                            l_alg: alg,
                        })
                        .collect();
                    let pub_key_params = WebAuthnCoseCredentialParameters {
                        c_credential_parameters: cose_params.len() as u32,
                        p_credential_parameters: cose_params.as_ptr(),
                    };

                    let exclude_creds: Vec<WebAuthnCredential> = exclude_cred_ids
                        .iter()
                        .map(|id| WebAuthnCredential {
                            dw_version: WEBAUTHN_CREDENTIAL_CURRENT_VERSION,
                            cb_id: id.len() as u32,
                            pb_id: id.as_ptr(),
                            pwsz_credential_type: public_key_wide.as_ptr(),
                        })
                        .collect();

                    let options = WebAuthnMakeCredentialOptions {
                        dw_version: WEBAUTHN_MAKE_CREDENTIAL_OPTIONS_VERSION_2,
                        dw_timeout_milliseconds: timeout_ms,
                        credential_list: WebAuthnCredentials {
                            c_credentials: exclude_creds.len() as u32,
                            p_credentials: if exclude_creds.is_empty() {
                                std::ptr::null()
                            } else {
                                exclude_creds.as_ptr()
                            },
                        },
                        extensions: WebAuthnExtensions {
                            c_extensions: 0,
                            p_extensions: std::ptr::null(),
                        },
                        dw_authenticator_attachment: 0,
                        b_require_resident_key: i32::from(require_resident_key),
                        dw_user_verification_requirement: map_uv_bool(user_verification),
                        dw_attestation_conveyance_preference: 0,
                        dw_flags: 0,
                        p_cancellation_id: &cancellation_id,
                    };

                    let mut out_ptr: *mut WebAuthnCredentialAttestation = std::ptr::null_mut();
                    // SAFETY: all input pointers remain live for the synchronous call duration.
                    let hr = unsafe {
                        (dll.make_credential)(
                            hwnd,
                            &rp,
                            &user,
                            &pub_key_params,
                            &client_data,
                            &options,
                            &mut out_ptr,
                        )
                    };
                    let guard = AttestationGuard { dll, ptr: out_ptr };
                    if cancel.is_cancelled() {
                        return BackendOutcome::Cancelled(
                            cancel.reason().unwrap_or(WireCancelReason::UserCancelled),
                        );
                    }
                    if hr < 0 || guard.ptr.is_null() {
                        let code = hr as u32;
                        if code == NTE_USER_CANCELLED {
                            return BackendOutcome::Cancelled(WireCancelReason::UserCancelled);
                        }
                        return BackendOutcome::Error(code);
                    }

                    // SAFETY: `guard.ptr` is non-null and valid until `guard` drops.
                    let att = unsafe { &*guard.ptr };
                    // SAFETY: `pwsz_format_type` is owned by `guard.ptr` until `guard` drops.
                    let fmt_name = unsafe { wide_ptr_to_string(att.pwsz_format_type) };
                    // SAFETY: `pb_attestation_object` is valid for `cb_attestation_object` bytes until `guard` drops.
                    let att_obj = unsafe {
                        slice_from_raw(att.pb_attestation_object, att.cb_attestation_object)
                    };
                    // SAFETY: `pb_authenticator_data` is valid for `cb_authenticator_data` bytes until `guard` drops.
                    let auth_data = unsafe {
                        slice_from_raw(att.pb_authenticator_data, att.cb_authenticator_data)
                    };
                    BackendOutcome::Signed(encode_ctap2_make_credential_response(
                        if fmt_name.is_empty() {
                            "none"
                        } else {
                            &fmt_name
                        },
                        auth_data,
                        att_obj,
                    ))
                }
                Ctap2Request::GetAssertion {
                    rp_id,
                    client_data_hash: _,
                    client_data_json,
                    allow_cred_ids,
                    user_verification,
                } => {
                    let Some(client_bytes) =
                        resolve_windows_client_data_json(client_data_json.as_deref())
                    else {
                        return BackendOutcome::Error(NTE_NOT_SUPPORTED);
                    };
                    let client_data = WebAuthnClientData {
                        dw_version: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
                        cb_client_data_json: client_bytes.len() as u32,
                        pb_client_data_json: client_bytes.as_ptr(),
                        pwsz_hash_alg_id: hash_alg.as_ptr(),
                    };
                    let rp_id_w = to_wide_nul(&rp_id);
                    let allow_creds: Vec<WebAuthnCredential> = allow_cred_ids
                        .iter()
                        .map(|id| WebAuthnCredential {
                            dw_version: WEBAUTHN_CREDENTIAL_CURRENT_VERSION,
                            cb_id: id.len() as u32,
                            pb_id: id.as_ptr(),
                            pwsz_credential_type: public_key_wide.as_ptr(),
                        })
                        .collect();

                    let options = WebAuthnGetAssertionOptions {
                        dw_version: WEBAUTHN_GET_ASSERTION_OPTIONS_VERSION_3,
                        dw_timeout_milliseconds: timeout_ms,
                        credential_list: WebAuthnCredentials {
                            c_credentials: allow_creds.len() as u32,
                            p_credentials: if allow_creds.is_empty() {
                                std::ptr::null()
                            } else {
                                allow_creds.as_ptr()
                            },
                        },
                        extensions: WebAuthnExtensions {
                            c_extensions: 0,
                            p_extensions: std::ptr::null(),
                        },
                        dw_authenticator_attachment: 0,
                        dw_user_verification_requirement: map_uv_bool(user_verification),
                        dw_flags: 0,
                        pwsz_u2f_app_id: std::ptr::null(),
                        pb_u2f_app_id: std::ptr::null_mut(),
                        p_cancellation_id: &cancellation_id,
                    };

                    let mut out_ptr: *mut WebAuthnAssertion = std::ptr::null_mut();
                    // SAFETY: all input pointers remain live for the synchronous call duration.
                    let hr = unsafe {
                        (dll.get_assertion)(
                            hwnd,
                            rp_id_w.as_ptr(),
                            &client_data,
                            &options,
                            &mut out_ptr,
                        )
                    };
                    let guard = AssertionGuard { dll, ptr: out_ptr };
                    if cancel.is_cancelled() {
                        return BackendOutcome::Cancelled(
                            cancel.reason().unwrap_or(WireCancelReason::UserCancelled),
                        );
                    }
                    if hr < 0 || guard.ptr.is_null() {
                        let code = hr as u32;
                        if code == NTE_USER_CANCELLED {
                            return BackendOutcome::Cancelled(WireCancelReason::UserCancelled);
                        }
                        return BackendOutcome::Error(code);
                    }

                    // SAFETY: `guard.ptr` is non-null and valid until `guard` drops.
                    let assertion = unsafe { &*guard.ptr };
                    // SAFETY: `pb_authenticator_data` is valid for `cb_authenticator_data` bytes until `guard` drops.
                    let auth_data = unsafe {
                        slice_from_raw(
                            assertion.pb_authenticator_data,
                            assertion.cb_authenticator_data,
                        )
                    };
                    // SAFETY: `pb_signature` is valid for `cb_signature` bytes until `guard` drops.
                    let signature =
                        unsafe { slice_from_raw(assertion.pb_signature, assertion.cb_signature) };
                    // SAFETY: `credential.pb_id` is valid for `credential.cb_id` bytes until `guard` drops.
                    let cred_id = unsafe {
                        slice_from_raw(assertion.credential.pb_id, assertion.credential.cb_id)
                    };
                    // SAFETY: `pb_user_id` is valid for `cb_user_id` bytes until `guard` drops.
                    let user_handle =
                        unsafe { slice_from_raw(assertion.pb_user_id, assertion.cb_user_id) };
                    BackendOutcome::Signed(encode_ctap2_get_assertion_response(
                        cred_id,
                        auth_data,
                        signature,
                        user_handle,
                    ))
                }
            }
        }
    }

    unsafe fn slice_from_raw<'a>(ptr: *const u8, len: u32) -> &'a [u8] {
        if ptr.is_null() || len == 0 {
            &[]
        } else {
            // SAFETY: caller guarantees `ptr` is valid for `len` bytes.
            unsafe { std::slice::from_raw_parts(ptr, len as usize) }
        }
    }
}

// ===========================================================================
// Linux native backend: CTAP2 USB HID (Usage Page 0xF1D0) via /dev/hidraw*
// ===========================================================================

#[cfg(target_os = "linux")]
mod linux_backend {
    use std::ffi::CString;
    use std::path::PathBuf;
    use std::time::Duration;

    use super::{
        AuthenticatorRequest, BackendOutcome, CTAPHID_PACKET_LEN, CancelHandle, CtapHidDevice,
        NTE_DEVICE_NOT_FOUND, WorkWebAuthnBackend, ctaphid_exchange, is_fido_hid_report_descriptor,
    };
    use nightjar_core::work_webauthn::CancelReason as WireCancelReason;

    struct LinuxHidrawFidoDevice(libc::c_int);

    impl Drop for LinuxHidrawFidoDevice {
        fn drop(&mut self) {
            // SAFETY: `self.0` is an owned file descriptor opened by `open_first_fido_hidraw`.
            unsafe { libc::close(self.0) };
        }
    }

    impl CtapHidDevice for LinuxHidrawFidoDevice {
        fn write_packet(&mut self, packet: &[u8; CTAPHID_PACKET_LEN]) -> Result<(), String> {
            let mut report = [0u8; CTAPHID_PACKET_LEN + 1];
            report[0] = 0;
            report[1..].copy_from_slice(packet);
            loop {
                // SAFETY: `self.0` is open and `report` is readable for 65 bytes.
                let n = unsafe { libc::write(self.0, report.as_ptr().cast(), report.len()) };
                if n < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    return Err(format!("hidraw write failed: {err}"));
                }
                return super::check_hid_write_len(n, report.len()).map_err(|_| {
                    format!("hidraw short write: wrote {n} of {} bytes", report.len())
                });
            }
        }

        fn read_packet(
            &mut self,
            timeout_ms: i32,
        ) -> Result<Option<[u8; CTAPHID_PACKET_LEN]>, String> {
            let mut pfd = libc::pollfd {
                fd: self.0,
                events: libc::POLLIN,
                revents: 0,
            };
            let poll_rc = loop {
                // SAFETY: valid `pollfd` pointer with count 1.
                let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
                if rc < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    return Err(format!("hidraw poll failed: {err}"));
                }
                break rc;
            };
            if poll_rc == 0 {
                return Ok(None);
            }
            if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
                && pfd.revents & libc::POLLIN == 0
            {
                return Err("FIDO HID device disconnected".to_owned());
            }
            let mut buf = [0u8; CTAPHID_PACKET_LEN];
            loop {
                // SAFETY: `self.0` is open and `buf` is writable for 64 bytes.
                let n = unsafe { libc::read(self.0, buf.as_mut_ptr().cast(), buf.len()) };
                if n < 0 {
                    let err = std::io::Error::last_os_error();
                    match err.raw_os_error() {
                        Some(libc::EINTR) => continue,
                        Some(libc::EAGAIN) => return Ok(None),
                        _ => return Err(format!("hidraw read failed: {err}")),
                    }
                }
                if (n as usize) < CTAPHID_PACKET_LEN {
                    return Ok(None);
                }
                return Ok(Some(buf));
            }
        }
    }

    fn enumerate_fido_hidraw_paths() -> Vec<PathBuf> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir("/sys/class/hidraw") else {
            return out;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if !name_str.starts_with("hidraw") {
                continue;
            }
            let desc_path = entry.path().join("device/report_descriptor");
            let Ok(desc) = std::fs::read(&desc_path) else {
                continue;
            };
            if is_fido_hid_report_descriptor(&desc) {
                out.push(PathBuf::from("/dev").join(name_str));
            }
        }
        out.sort();
        out
    }

    fn open_first_fido_hidraw() -> Option<LinuxHidrawFidoDevice> {
        for path in enumerate_fido_hidraw_paths() {
            let Ok(c_path) = CString::new(path.to_string_lossy().as_bytes()) else {
                continue;
            };
            // SAFETY: `c_path` is a NUL-terminated `/dev/hidraw*` path.
            let fd = unsafe {
                libc::open(
                    c_path.as_ptr(),
                    libc::O_RDWR | libc::O_CLOEXEC | libc::O_NONBLOCK,
                )
            };
            if fd >= 0 {
                return Some(LinuxHidrawFidoDevice(fd));
            }
        }
        None
    }

    /// Native Linux CTAP2 USB HID backend targeting FIDO2 keys (`Usage Page 0xF1D0`)
    /// directly via `/dev/hidraw*` without extra crate dependencies.
    pub struct LinuxCtapHidBackend;

    impl WorkWebAuthnBackend for LinuxCtapHidBackend {
        fn api_version(&self) -> u32 {
            1
        }

        fn execute(&self, request: AuthenticatorRequest, cancel: CancelHandle) -> BackendOutcome {
            if cancel.is_cancelled() {
                return BackendOutcome::Cancelled(
                    cancel.reason().unwrap_or(WireCancelReason::UserCancelled),
                );
            }
            let Some(mut dev) = open_first_fido_hidraw() else {
                return BackendOutcome::Error(NTE_DEVICE_NOT_FOUND);
            };
            ctaphid_exchange(
                &mut dev,
                request.ceremony_id,
                &request.cbor,
                Duration::from_millis(u64::from(request.timeout_ms)),
                &cancel,
            )
        }
    }
}

// ===========================================================================
// macOS native backend: CTAP2 USB HID (Usage Page 0xF1D0) via SDL3 HIDAPI
// ===========================================================================

#[cfg(target_os = "macos")]
mod macos_backend {
    use std::time::Duration;

    use super::{
        AuthenticatorRequest, BackendOutcome, CancelHandle, NTE_DEVICE_NOT_FOUND,
        WorkWebAuthnBackend, ctaphid_exchange, sdl_fido_hid,
    };
    use nightjar_core::work_webauthn::CancelReason as WireCancelReason;

    /// Native macOS CTAP2 USB HID backend targeting FIDO2 keys (`Usage Page 0xF1D0`)
    /// through SDL3's IOKit HIDAPI without extra crate dependencies.
    pub struct MacOsCtapHidBackend;

    impl WorkWebAuthnBackend for MacOsCtapHidBackend {
        fn api_version(&self) -> u32 {
            1
        }

        fn execute(&self, request: AuthenticatorRequest, cancel: CancelHandle) -> BackendOutcome {
            if cancel.is_cancelled() {
                return BackendOutcome::Cancelled(
                    cancel.reason().unwrap_or(WireCancelReason::UserCancelled),
                );
            }
            let Some(mut dev) = sdl_fido_hid::open_first_sdl_fido_hid() else {
                return BackendOutcome::Error(NTE_DEVICE_NOT_FOUND);
            };
            ctaphid_exchange(
                &mut dev,
                request.ceremony_id,
                &request.cbor,
                Duration::from_millis(u64::from(request.timeout_ms)),
                &cancel,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    struct BlockingMockBackend {
        api_version: u32,
        invocations: Arc<AtomicUsize>,
        cancel_seen: Arc<AtomicBool>,
        release: Arc<Mutex<Option<mpsc::Receiver<BackendOutcome>>>>,
    }

    impl BlockingMockBackend {
        fn immediate(signed: Vec<u8>) -> (Arc<Self>, Arc<AtomicUsize>, Arc<AtomicBool>) {
            let invocations = Arc::new(AtomicUsize::new(0));
            let cancel_seen = Arc::new(AtomicBool::new(false));
            let (tx, rx) = mpsc::channel();
            tx.send(BackendOutcome::Signed(signed)).unwrap();
            let backend = Arc::new(Self {
                api_version: 7,
                invocations: Arc::clone(&invocations),
                cancel_seen: Arc::clone(&cancel_seen),
                release: Arc::new(Mutex::new(Some(rx))),
            });
            (backend, invocations, cancel_seen)
        }

        fn gated() -> (
            Arc<Self>,
            mpsc::Sender<BackendOutcome>,
            Arc<AtomicUsize>,
            Arc<AtomicBool>,
        ) {
            let invocations = Arc::new(AtomicUsize::new(0));
            let cancel_seen = Arc::new(AtomicBool::new(false));
            let (tx, rx) = mpsc::channel();
            let backend = Arc::new(Self {
                api_version: 7,
                invocations: Arc::clone(&invocations),
                cancel_seen: Arc::clone(&cancel_seen),
                release: Arc::new(Mutex::new(Some(rx))),
            });
            (backend, tx, invocations, cancel_seen)
        }
    }

    impl WorkWebAuthnBackend for BlockingMockBackend {
        fn api_version(&self) -> u32 {
            self.api_version
        }

        fn execute(&self, _request: AuthenticatorRequest, cancel: CancelHandle) -> BackendOutcome {
            self.invocations.fetch_add(1, Ordering::SeqCst);
            let cancel_flag = Arc::clone(&self.cancel_seen);
            cancel.set_hook(move || {
                cancel_flag.store(true, Ordering::SeqCst);
            });
            let rx = self.release.lock().unwrap().take();
            let Some(rx) = rx else {
                return BackendOutcome::Error(NTE_USER_CANCELLED);
            };
            loop {
                if cancel.is_cancelled() {
                    return BackendOutcome::Cancelled(
                        cancel.reason().unwrap_or(WireCancelReason::UserCancelled),
                    );
                }
                match rx.recv_timeout(Duration::from_millis(5)) {
                    Ok(outcome) => return outcome,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return BackendOutcome::Cancelled(WireCancelReason::Disconnected);
                    }
                }
            }
        }
    }

    fn wait_for_outbound(bridge: &mut WorkWebAuthnBridge) -> Vec<WebAuthnOutbound> {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let out = bridge.poll(Instant::now());
            if !out.is_empty() {
                return out;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Vec::new()
    }

    fn sample_ctap2_get_assertion(rp_id: &str) -> Vec<u8> {
        let mut cmd = vec![CTAP2_CMD_GET_ASSERTION];
        encode_cbor(
            &CborValue::Map(vec![
                (CborValue::Unsigned(1), CborValue::Text(rp_id.to_owned())),
                (CborValue::Unsigned(2), CborValue::Bytes(vec![0x5A; 32])),
            ]),
            &mut cmd,
        );
        cmd
    }

    #[test]
    fn version_replies_immediately_without_prompt_and_request_never_auto_approves() {
        let signed_ctap2 =
            encode_ctap2_get_assertion_response(&[1, 2, 3], &[0xAA; 37], &[0xBB; 64], &[]);
        let (backend, invocations, _) = BlockingMockBackend::immediate(signed_ctap2.clone());
        let mut bridge = WorkWebAuthnBridge::new("Studio PC", backend);
        bridge.set_grant_live(true);

        // Version exchanges immediately with zero banner.
        let ver_out = bridge.handle_incoming(Record::version(3).unwrap(), Instant::now());
        assert_eq!(ver_out, vec![WebAuthnOutbound::Version { api_version: 7 }]);
        assert_eq!(bridge.state(), &CeremonyState::Idle);
        assert_eq!(invocations.load(Ordering::SeqCst), 0);

        // Non-CTAP2 / RDPEWA-wrapped payload is rejected immediately without surfacing a prompt.
        let bad_cid = [0x10; 16];
        let bad_out = bridge.handle_incoming(
            Record::request(bad_cid, "github.com", 30_000, &[0xFF, 0x00, 0x01]).unwrap(),
            Instant::now(),
        );
        assert_eq!(
            bad_out,
            vec![WebAuthnOutbound::Response {
                ceremony_id: bad_cid,
                status: E_INVALIDARG,
                cbor: Vec::new(),
            }]
        );
        assert_eq!(bridge.state(), &CeremonyState::Idle);

        // Request transitions to AwaitingApproval and NEVER invokes the backend until approved.
        let cid = [0x11; 16];
        let req = Record::request(
            cid,
            "github.com",
            30_000,
            &sample_ctap2_get_assertion("github.com"),
        )
        .unwrap();
        let req_out = bridge.handle_incoming(req, Instant::now());
        assert!(req_out.is_empty());
        assert!(matches!(
            bridge.state(),
            CeremonyState::AwaitingApproval(p)
                if p.ceremony_id == cid
                    && p.message() == "Studio PC is asking for a security key for github.com"
        ));
        assert!(bridge.poll(Instant::now()).is_empty());
        assert_eq!(
            invocations.load(Ordering::SeqCst),
            0,
            "zero silent background signing before explicit approval"
        );

        // Concurrent request while active immediately returns Busy without disturbing banner.
        let cid2 = [0x22; 16];
        let busy_out = bridge.handle_incoming(
            Record::request(
                cid2,
                "gitlab.com",
                30_000,
                &sample_ctap2_get_assertion("gitlab.com"),
            )
            .unwrap(),
            Instant::now(),
        );
        assert_eq!(
            busy_out,
            vec![WebAuthnOutbound::Cancel {
                ceremony_id: cid2,
                reason: WireCancelReason::Busy,
            }]
        );
        assert!(matches!(
            bridge.state(),
            CeremonyState::AwaitingApproval(p) if p.ceremony_id == cid
        ));

        // Explicit approve invokes backend on worker thread and produces signed CTAP2 response.
        assert!(bridge.approve(cid, Instant::now()).is_none());
        assert!(matches!(bridge.state(), CeremonyState::Approved(_)));
        let signed = wait_for_outbound(&mut bridge);
        assert_eq!(
            signed,
            vec![WebAuthnOutbound::Response {
                ceremony_id: cid,
                status: 0,
                cbor: signed_ctap2,
            }]
        );
        assert_eq!(invocations.load(Ordering::SeqCst), 1);
        assert_eq!(bridge.state(), &CeremonyState::Idle);
    }

    fn wait_for_flag(flag: &AtomicBool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !flag.load(Ordering::SeqCst) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    #[test]
    fn mid_ceremony_revoke_focus_loss_host_cancel_and_timeout_abort_and_drop_late_response() {
        let wait_for_invocations = |count: &AtomicUsize, expected: usize, timeout: Duration| {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if count.load(Ordering::SeqCst) >= expected {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            count.load(Ordering::SeqCst) >= expected
        };

        // 1. Mid-ceremony grant revocation aborts worker, clears banner, and drops late response.
        let (backend, tx, invocations, cancel_seen) = BlockingMockBackend::gated();
        let mut bridge = WorkWebAuthnBridge::new("Work PC", backend);
        bridge.set_grant_live(true);
        let cid = [0x31; 16];
        bridge.handle_incoming(
            Record::request(
                cid,
                "login.corp.test",
                30_000,
                &sample_ctap2_get_assertion("login.corp.test"),
            )
            .unwrap(),
            Instant::now(),
        );
        bridge.approve(cid, Instant::now());
        assert!(wait_for_invocations(
            &invocations,
            1,
            Duration::from_secs(2)
        ));

        let revoke_out = bridge.set_grant_live(false);
        assert_eq!(
            revoke_out,
            Some(WebAuthnOutbound::Cancel {
                ceremony_id: cid,
                reason: WireCancelReason::GrantRevoked,
            })
        );
        assert_eq!(bridge.state(), &CeremonyState::Idle);
        // Late response arriving from worker is dropped silently.
        let _ = tx.send(BackendOutcome::Signed(vec![0x00, 0xA0]));
        assert!(wait_for_flag(&cancel_seen, Duration::from_secs(2)));
        assert!(bridge.poll(Instant::now()).is_empty());

        // 2. Focus loss aborts in-flight ceremony immediately.
        let (backend2, _tx2, invocations2, cancel_seen2) = BlockingMockBackend::gated();
        bridge.set_backend(backend2);
        bridge.set_grant_live(true);
        let cid2 = [0x32; 16];
        bridge.handle_incoming(
            Record::request(
                cid2,
                "github.com",
                30_000,
                &sample_ctap2_get_assertion("github.com"),
            )
            .unwrap(),
            Instant::now(),
        );
        bridge.approve(cid2, Instant::now());
        assert!(wait_for_invocations(
            &invocations2,
            1,
            Duration::from_secs(2)
        ));
        assert_eq!(
            bridge.on_focus_lost(),
            Some(WebAuthnOutbound::Cancel {
                ceremony_id: cid2,
                reason: WireCancelReason::UserCancelled,
            })
        );
        assert_eq!(bridge.state(), &CeremonyState::Idle);
        assert!(wait_for_flag(&cancel_seen2, Duration::from_secs(2)));

        // 3. Host RWWA::Cancel aborts in-flight ceremony cleanly without echoing Cancel.
        let (backend3, _tx3, invocations3, cancel_seen3) = BlockingMockBackend::gated();
        bridge.set_backend(backend3);
        bridge.set_focused(true);
        let cid3 = [0x33; 16];
        bridge.handle_incoming(
            Record::request(
                cid3,
                "github.com",
                30_000,
                &sample_ctap2_get_assertion("github.com"),
            )
            .unwrap(),
            Instant::now(),
        );
        bridge.approve(cid3, Instant::now());
        assert!(wait_for_invocations(
            &invocations3,
            1,
            Duration::from_secs(2)
        ));
        let host_cancel_out = bridge.handle_incoming(
            Record::cancel(cid3, WireCancelReason::UserCancelled).unwrap(),
            Instant::now(),
        );
        assert!(host_cancel_out.is_empty());
        assert_eq!(bridge.state(), &CeremonyState::Idle);
        assert!(wait_for_flag(&cancel_seen3, Duration::from_secs(2)));

        // 4. Bounded deadline timeout aborts worker and sends RWWA::Cancel(Timeout).
        let (backend4, _tx4, invocations4, cancel_seen4) = BlockingMockBackend::gated();
        bridge.set_backend(backend4);
        let cid4 = [0x34; 16];
        let start = Instant::now();
        bridge.handle_incoming(
            Record::request(
                cid4,
                "github.com",
                500,
                &sample_ctap2_get_assertion("github.com"),
            )
            .unwrap(),
            start,
        );
        bridge.approve(cid4, start);
        assert!(wait_for_invocations(
            &invocations4,
            1,
            Duration::from_secs(2)
        ));
        let timeout_out = bridge.poll(start + Duration::from_millis(600));
        assert_eq!(
            timeout_out,
            vec![WebAuthnOutbound::Cancel {
                ceremony_id: cid4,
                reason: WireCancelReason::Timeout,
            }]
        );
        assert_eq!(bridge.state(), &CeremonyState::Idle);
        assert!(wait_for_flag(&cancel_seen4, Duration::from_secs(2)));
    }

    #[test]
    fn fido_hid_report_descriptor_parser_and_ctaphid_framing_round_trip_and_cancel() {
        // Real YubiKey FIDO HID report descriptor prefix (Usage Page 0xF1D0, Usage 0x01).
        let yubikey_desc = [0x06, 0xD0, 0xF1, 0x09, 0x01, 0xA1, 0x01, 0xC0];
        assert!(is_fido_hid_report_descriptor(&yubikey_desc));
        let mouse_desc = [0x05, 0x01, 0x09, 0x02, 0xA1, 0x01, 0xC0];
        assert!(!is_fido_hid_report_descriptor(&mouse_desc));

        struct MockCtapDevice {
            written: Vec<[u8; CTAPHID_PACKET_LEN]>,
            reads: VecDeque<[u8; CTAPHID_PACKET_LEN]>,
        }
        impl CtapHidDevice for MockCtapDevice {
            fn write_packet(&mut self, packet: &[u8; CTAPHID_PACKET_LEN]) -> Result<(), String> {
                self.written.push(*packet);
                Ok(())
            }
            fn read_packet(
                &mut self,
                _timeout_ms: i32,
            ) -> Result<Option<[u8; CTAPHID_PACKET_LEN]>, String> {
                Ok(self.reads.pop_front())
            }
        }

        let cid_bytes = [0x00, 0x00, 0x00, 0x42];
        let ceremony = [0x9A; 16];
        let mut init_reply = [0u8; CTAPHID_PACKET_LEN];
        init_reply[0..4].copy_from_slice(&CTAPHID_BROADCAST_CID.to_be_bytes());
        init_reply[4] = CTAPHID_CMD_INIT;
        init_reply[5..7].copy_from_slice(&17u16.to_be_bytes());
        init_reply[7..15].copy_from_slice(&ceremony[..8]);
        init_reply[15..19].copy_from_slice(&cid_bytes);

        let mut keepalive = [0u8; CTAPHID_PACKET_LEN];
        keepalive[0..4].copy_from_slice(&cid_bytes);
        keepalive[4] = CTAPHID_CMD_KEEPALIVE;
        keepalive[5..7].copy_from_slice(&1u16.to_be_bytes());
        keepalive[7] = 2; // STATUS_UPNEEDED

        // Multi-packet CBOR reply (70 bytes -> 57 in init + 13 in seq 0).
        let expected_cbor: Vec<u8> = (0u8..70).collect();
        let mut cbor_p0 = [0u8; CTAPHID_PACKET_LEN];
        cbor_p0[0..4].copy_from_slice(&cid_bytes);
        cbor_p0[4] = CTAPHID_CMD_CBOR;
        cbor_p0[5..7].copy_from_slice(&70u16.to_be_bytes());
        cbor_p0[7..64].copy_from_slice(&expected_cbor[..57]);

        let mut cbor_p1 = [0u8; CTAPHID_PACKET_LEN];
        cbor_p1[0..4].copy_from_slice(&cid_bytes);
        cbor_p1[4] = 0; // continuation seq 0
        cbor_p1[5..18].copy_from_slice(&expected_cbor[57..]);

        let mut dev = MockCtapDevice {
            written: Vec::new(),
            reads: VecDeque::from([init_reply, keepalive, cbor_p0, cbor_p1]),
        };
        let cancel = CancelHandle::new();
        let outcome = ctaphid_exchange(
            &mut dev,
            ceremony,
            &[0x02, 0xA1, 0x01, 0x6A],
            Duration::from_secs(2),
            &cancel,
        );
        assert_eq!(outcome, BackendOutcome::Signed(expected_cbor));
        assert_eq!(dev.written.len(), 2);
        assert_eq!(dev.written[0][4], CTAPHID_CMD_INIT);
        assert_eq!(dev.written[1][4], CTAPHID_CMD_CBOR);

        // CBOR + CTAP2 request/response round-trip checks.
        let mut get_assertion_cmd = vec![CTAP2_CMD_GET_ASSERTION];
        encode_cbor(
            &CborValue::Map(vec![
                (CborValue::Unsigned(1), CborValue::Text("github.com".into())),
                (CborValue::Unsigned(2), CborValue::Bytes(vec![0x5A; 32])),
                (
                    CborValue::Unsigned(3),
                    CborValue::Array(vec![CborValue::Map(vec![
                        (
                            CborValue::Text("id".into()),
                            CborValue::Bytes(vec![1, 2, 3]),
                        ),
                        (
                            CborValue::Text("type".into()),
                            CborValue::Text("public-key".into()),
                        ),
                    ])]),
                ),
                (
                    CborValue::Unsigned(5),
                    CborValue::Map(vec![(CborValue::Text("uv".into()), CborValue::Bool(true))]),
                ),
            ]),
            &mut get_assertion_cmd,
        );
        assert_eq!(
            parse_ctap2_request(&get_assertion_cmd, "fallback.invalid"),
            Some(Ctap2Request::GetAssertion {
                rp_id: "github.com".into(),
                client_data_hash: vec![0x5A; 32],
                client_data_json: None,
                allow_cred_ids: vec![vec![1, 2, 3]],
                user_verification: Some(true),
            })
        );

        let mut make_cred_cmd = vec![CTAP2_CMD_MAKE_CREDENTIAL];
        encode_cbor(
            &CborValue::Map(vec![
                (CborValue::Unsigned(1), CborValue::Bytes(vec![0x7C; 32])),
                (
                    CborValue::Unsigned(2),
                    CborValue::Map(vec![
                        (
                            CborValue::Text("id".into()),
                            CborValue::Text("github.com".into()),
                        ),
                        (
                            CborValue::Text("name".into()),
                            CborValue::Text("GitHub".into()),
                        ),
                    ]),
                ),
                (
                    CborValue::Unsigned(3),
                    CborValue::Map(vec![
                        (CborValue::Text("id".into()), CborValue::Bytes(vec![9, 8])),
                        (
                            CborValue::Text("name".into()),
                            CborValue::Text("alice".into()),
                        ),
                    ]),
                ),
                (
                    CborValue::Unsigned(4),
                    CborValue::Array(vec![CborValue::Map(vec![
                        (CborValue::Text("alg".into()), CborValue::Negative(-7)),
                        (
                            CborValue::Text("type".into()),
                            CborValue::Text("public-key".into()),
                        ),
                    ])]),
                ),
            ]),
            &mut make_cred_cmd,
        );
        assert_eq!(
            parse_ctap2_request(&make_cred_cmd, "fallback.invalid"),
            Some(Ctap2Request::MakeCredential {
                client_data_hash: vec![0x7C; 32],
                client_data_json: None,
                rp_id: "github.com".into(),
                rp_name: "GitHub".into(),
                user_id: vec![9, 8],
                user_name: "alice".into(),
                user_display_name: "alice".into(),
                pub_key_algs: vec![-7],
                exclude_cred_ids: Vec::new(),
                require_resident_key: false,
                user_verification: None,
            })
        );

        // Clean CTAP2 response bytes begin with 0x00 status byte followed by CBOR map.
        let resp = encode_ctap2_get_assertion_response(&[1, 2, 3], &[0xAA; 37], &[0xBB; 64], &[9]);
        assert_eq!(resp[0], CTAP2_STATUS_OK);
        let decoded = decode_cbor(&resp[1..]).expect("valid CTAP2 GetAssertion CBOR");
        assert_eq!(
            decoded.map_get_uint(2).and_then(CborValue::as_bytes),
            Some(&[0xAA; 37][..])
        );
        assert_eq!(
            decoded.map_get_uint(3).and_then(CborValue::as_bytes),
            Some(&[0xBB; 64][..])
        );
    }

    #[test]
    fn ctaphid_exchange_maps_nonzero_ctap2_status_and_empty_ok_away_from_signed() {
        struct OneShotCtapDevice {
            reads: VecDeque<[u8; CTAPHID_PACKET_LEN]>,
        }
        impl CtapHidDevice for OneShotCtapDevice {
            fn write_packet(&mut self, _packet: &[u8; CTAPHID_PACKET_LEN]) -> Result<(), String> {
                Ok(())
            }
            fn read_packet(
                &mut self,
                _timeout_ms: i32,
            ) -> Result<Option<[u8; CTAPHID_PACKET_LEN]>, String> {
                Ok(self.reads.pop_front())
            }
        }

        let run_with_payload = |cbor_payload: &[u8]| -> BackendOutcome {
            let cid_bytes = [0x00, 0x00, 0x00, 0x55];
            let ceremony = [0x3C; 16];
            let mut init_reply = [0u8; CTAPHID_PACKET_LEN];
            init_reply[0..4].copy_from_slice(&CTAPHID_BROADCAST_CID.to_be_bytes());
            init_reply[4] = CTAPHID_CMD_INIT;
            init_reply[5..7].copy_from_slice(&17u16.to_be_bytes());
            init_reply[7..15].copy_from_slice(&ceremony[..8]);
            init_reply[15..19].copy_from_slice(&cid_bytes);

            let mut cbor_reply = [0u8; CTAPHID_PACKET_LEN];
            cbor_reply[0..4].copy_from_slice(&cid_bytes);
            cbor_reply[4] = CTAPHID_CMD_CBOR;
            cbor_reply[5..7].copy_from_slice(&(cbor_payload.len() as u16).to_be_bytes());
            cbor_reply[7..7 + cbor_payload.len()].copy_from_slice(cbor_payload);

            let mut dev = OneShotCtapDevice {
                reads: VecDeque::from([init_reply, cbor_reply]),
            };
            ctaphid_exchange(
                &mut dev,
                ceremony,
                &[0x02, 0xA1, 0x01, 0x6A],
                Duration::from_secs(2),
                &CancelHandle::new(),
            )
        };

        // Bare 0x00 status byte with no CBOR body MUST NOT be treated as Signed.
        assert_eq!(
            run_with_payload(&[0x00]),
            BackendOutcome::Error(E_INVALIDARG)
        );
        // Empty payload MUST NOT be treated as Signed.
        assert_eq!(run_with_payload(&[]), BackendOutcome::Error(E_INVALIDARG));
        // CTAP2 user cancel / operation denied -> Cancelled(UserCancelled).
        assert_eq!(
            run_with_payload(&[0x2D]),
            BackendOutcome::Cancelled(WireCancelReason::UserCancelled)
        );
        assert_eq!(
            run_with_payload(&[0x27]),
            BackendOutcome::Cancelled(WireCancelReason::UserCancelled)
        );
        // CTAP2 user action timeout -> Cancelled(Timeout).
        assert_eq!(
            run_with_payload(&[0x3A]),
            BackendOutcome::Cancelled(WireCancelReason::Timeout)
        );
        // CTAP2 no credentials -> Error(NTE_DEVICE_NOT_FOUND).
        assert_eq!(
            run_with_payload(&[0x2E]),
            BackendOutcome::Error(NTE_DEVICE_NOT_FOUND)
        );
        // CTAP2 invalid CBOR -> Error(E_INVALIDARG).
        assert_eq!(
            run_with_payload(&[0x12]),
            BackendOutcome::Error(E_INVALIDARG)
        );
        // CTAP2 unsupported algorithm -> Error(NTE_NOT_SUPPORTED).
        assert_eq!(
            run_with_payload(&[0x26]),
            BackendOutcome::Error(NTE_NOT_SUPPORTED)
        );
        // Valid 0x00 + CBOR map -> Signed.
        assert_eq!(
            run_with_payload(&[0x00, 0xA0]),
            BackendOutcome::Signed(vec![0x00, 0xA0])
        );
    }

    #[test]
    fn windows_webauthn_options_versions_and_no_double_hash_client_data_json() {
        assert_eq!(WEBAUTHN_MAKE_CREDENTIAL_OPTIONS_VERSION_2, 2);
        assert_eq!(WEBAUTHN_GET_ASSERTION_OPTIONS_VERSION_3, 3);
        assert_eq!(resolve_windows_client_data_json(None), None);
        assert_eq!(resolve_windows_client_data_json(Some(&[])), None);
        assert_eq!(
            resolve_windows_client_data_json(Some(br#"{"type":"webauthn.get"}"#)),
            Some(&br#"{"type":"webauthn.get"}"#[..])
        );
    }

    #[test]
    fn windows_cancellation_guid_matches_win32_abi_size_alignment_and_layout() {
        assert_eq!(std::mem::size_of::<WinGuid>(), 16);
        assert_eq!(std::mem::align_of::<WinGuid>(), 4);
        assert_eq!(std::mem::offset_of!(WinGuid, data1), 0);
        assert_eq!(std::mem::offset_of!(WinGuid, data2), 4);
        assert_eq!(std::mem::offset_of!(WinGuid, data3), 6);
        assert_eq!(std::mem::offset_of!(WinGuid, data4), 8);

        assert!(WinGuid::ZERO.is_zero());
        assert_eq!(WinGuid::from_bytes([0u8; 16]), WinGuid::ZERO);

        let raw = [
            0x78, 0x56, 0x34, 0x12, // data1 = 0x1234_5678 LE
            0xBC, 0x9A, // data2 = 0x9ABC LE
            0xF0, 0xDE, // data3 = 0xDEF0 LE
            0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, // data4
        ];
        let guid = WinGuid::from_bytes(raw);
        assert!(!guid.is_zero());
        assert_eq!(guid.data1, 0x1234_5678);
        assert_eq!(guid.data2, 0x9ABC);
        assert_eq!(guid.data3, 0xDEF0);
        assert_eq!(guid.data4, [0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF]);

        // Even when embedded after a 1-byte field (like a closure capture or C struct),
        // `WinGuid` stays 4-byte aligned, unlike `[u8; 16]` (align 1).
        #[repr(C)]
        struct AfterByte {
            _pad: u8,
            guid: WinGuid,
        }
        let sample = AfterByte { _pad: 1, guid };
        assert_eq!((&sample.guid as *const WinGuid as usize) % 4, 0);
    }

    #[test]
    fn incoming_request_rejects_mismatched_missing_or_malformed_cbor_rpid_before_approval() {
        let (backend, invocations, _) = BlockingMockBackend::immediate(vec![0x00, 0xA0]);
        let mut bridge = WorkWebAuthnBridge::new("Studio PC", backend);
        bridge.set_grant_live(true);

        // 1. GetAssertion with CBOR rpId != envelope rp_id -> E_INVALIDARG, stays Idle.
        let cid1 = [0x41; 16];
        let mismatched_ga = Record::request(
            cid1,
            "github.com",
            30_000,
            &sample_ctap2_get_assertion("evil.example"),
        )
        .unwrap();
        assert_eq!(
            bridge.handle_incoming(mismatched_ga, Instant::now()),
            vec![WebAuthnOutbound::Response {
                ceremony_id: cid1,
                status: E_INVALIDARG,
                cbor: Vec::new(),
            }]
        );
        assert_eq!(bridge.state(), &CeremonyState::Idle);

        // 2. MakeCredential with CBOR rp.id != envelope rp_id -> E_INVALIDARG, stays Idle.
        let mut mc_mismatch = vec![CTAP2_CMD_MAKE_CREDENTIAL];
        encode_cbor(
            &CborValue::Map(vec![
                (CborValue::Unsigned(1), CborValue::Bytes(vec![0x11; 32])),
                (
                    CborValue::Unsigned(2),
                    CborValue::Map(vec![(
                        CborValue::Text("id".into()),
                        CborValue::Text("bank.example".into()),
                    )]),
                ),
                (
                    CborValue::Unsigned(3),
                    CborValue::Map(vec![(
                        CborValue::Text("id".into()),
                        CborValue::Bytes(vec![1, 2, 3]),
                    )]),
                ),
            ]),
            &mut mc_mismatch,
        );
        let cid2 = [0x42; 16];
        assert_eq!(
            bridge.handle_incoming(
                Record::request(cid2, "github.com", 30_000, &mc_mismatch).unwrap(),
                Instant::now(),
            ),
            vec![WebAuthnOutbound::Response {
                ceremony_id: cid2,
                status: E_INVALIDARG,
                cbor: Vec::new(),
            }]
        );
        assert_eq!(bridge.state(), &CeremonyState::Idle);

        // 3. GetAssertion missing rpId in CBOR (would rely on fallback) -> E_INVALIDARG.
        let mut ga_no_rp = vec![CTAP2_CMD_GET_ASSERTION];
        encode_cbor(
            &CborValue::Map(vec![(
                CborValue::Unsigned(2),
                CborValue::Bytes(vec![0x22; 32]),
            )]),
            &mut ga_no_rp,
        );
        let cid3 = [0x43; 16];
        assert_eq!(
            bridge.handle_incoming(
                Record::request(cid3, "github.com", 30_000, &ga_no_rp).unwrap(),
                Instant::now(),
            ),
            vec![WebAuthnOutbound::Response {
                ceremony_id: cid3,
                status: E_INVALIDARG,
                cbor: Vec::new(),
            }]
        );
        assert_eq!(bridge.state(), &CeremonyState::Idle);

        // 4. Empty CBOR map (passes old is_sanitized_ctap2_command, fails parse_ctap2_request) -> E_INVALIDARG.
        let cid4 = [0x44; 16];
        assert_eq!(
            bridge.handle_incoming(
                Record::request(cid4, "github.com", 30_000, &[CTAP2_CMD_GET_ASSERTION, 0xA0])
                    .unwrap(),
                Instant::now(),
            ),
            vec![WebAuthnOutbound::Response {
                ceremony_id: cid4,
                status: E_INVALIDARG,
                cbor: Vec::new(),
            }]
        );
        assert_eq!(bridge.state(), &CeremonyState::Idle);
        assert_eq!(invocations.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn duplicate_cbor_map_keys_and_short_hid_writes_are_rejected() {
        // Duplicate top-level key `1` (approved rpId first, attacker rpId second).
        let mut dup_ga = vec![CTAP2_CMD_GET_ASSERTION];
        encode_cbor(
            &CborValue::Map(vec![
                (CborValue::Unsigned(1), CborValue::Text("github.com".into())),
                (CborValue::Unsigned(2), CborValue::Bytes(vec![0x22; 32])),
                (
                    CborValue::Unsigned(1),
                    CborValue::Text("evil.example".into()),
                ),
            ]),
            &mut dup_ga,
        );
        assert!(decode_cbor(&dup_ga[1..]).is_none());
        assert!(parse_ctap2_request(&dup_ga, "").is_none());

        // Duplicate nested `rp.id` in MakeCredential.
        let mut dup_mc = vec![CTAP2_CMD_MAKE_CREDENTIAL];
        encode_cbor(
            &CborValue::Map(vec![
                (CborValue::Unsigned(1), CborValue::Bytes(vec![0x11; 32])),
                (
                    CborValue::Unsigned(2),
                    CborValue::Map(vec![
                        (
                            CborValue::Text("id".into()),
                            CborValue::Text("github.com".into()),
                        ),
                        (
                            CborValue::Text("id".into()),
                            CborValue::Text("evil.example".into()),
                        ),
                    ]),
                ),
                (
                    CborValue::Unsigned(3),
                    CborValue::Map(vec![(
                        CborValue::Text("id".into()),
                        CborValue::Bytes(vec![1; 4]),
                    )]),
                ),
            ]),
            &mut dup_mc,
        );
        assert!(parse_ctap2_request(&dup_mc, "").is_none());

        // Short positive HID writes must fail rather than silently truncating CTAPHID frames.
        assert!(check_hid_write_len(65, 65).is_ok());
        assert!(check_hid_write_len(64, 65).is_err());
        assert!(check_hid_write_len(0, 65).is_err());
        assert!(check_hid_write_len(-1, 65).is_err());
    }

    #[test]
    fn rapid_cancel_and_reapprove_serializes_backend_execution() {
        use std::sync::atomic::AtomicUsize;

        struct SerialCheckBackend {
            active: AtomicUsize,
            max_active: AtomicUsize,
            started_first: Arc<AtomicBool>,
        }
        impl WorkWebAuthnBackend for SerialCheckBackend {
            fn api_version(&self) -> u32 {
                4
            }
            fn execute(
                &self,
                _request: AuthenticatorRequest,
                cancel: CancelHandle,
            ) -> BackendOutcome {
                let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_active.fetch_max(now, Ordering::SeqCst);
                let first = !self.started_first.swap(true, Ordering::SeqCst);
                if first {
                    let deadline = Instant::now() + Duration::from_millis(80);
                    while Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                self.active.fetch_sub(1, Ordering::SeqCst);
                if cancel.is_cancelled() {
                    BackendOutcome::Cancelled(
                        cancel.reason().unwrap_or(WireCancelReason::UserCancelled),
                    )
                } else {
                    BackendOutcome::Signed(vec![CTAP2_STATUS_OK, 0xA0])
                }
            }
        }

        let backend = Arc::new(SerialCheckBackend {
            active: AtomicUsize::new(0),
            max_active: AtomicUsize::new(0),
            started_first: Arc::new(AtomicBool::new(false)),
        });
        let mut bridge = WorkWebAuthnBridge::new("DeskPC", backend.clone());
        bridge.set_grant_live(true);
        let mut ga = vec![CTAP2_CMD_GET_ASSERTION];
        encode_cbor(
            &CborValue::Map(vec![
                (CborValue::Unsigned(1), CborValue::Text("github.com".into())),
                (CborValue::Unsigned(2), CborValue::Bytes(vec![0x22; 32])),
            ]),
            &mut ga,
        );
        let cid1 = [0x51; 16];
        let now = Instant::now();
        assert!(
            bridge
                .handle_incoming(
                    Record::request(cid1, "github.com", 5_000, &ga).unwrap(),
                    now
                )
                .is_empty()
        );
        assert!(bridge.approve(cid1, now).is_none());
        let wait_start = Instant::now() + Duration::from_secs(2);
        while !backend.started_first.load(Ordering::SeqCst) && Instant::now() < wait_start {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(bridge.cancel(Some(cid1)).is_some());

        let cid2 = [0x52; 16];
        assert!(
            bridge
                .handle_incoming(
                    Record::request(cid2, "github.com", 5_000, &ga).unwrap(),
                    now
                )
                .is_empty()
        );
        assert!(bridge.approve(cid2, now).is_none());
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut got_second = false;
        while Instant::now() < deadline {
            if !bridge.poll(Instant::now()).is_empty() {
                got_second = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(got_second);
        assert_eq!(backend.max_active.load(Ordering::SeqCst), 1);
    }
}
