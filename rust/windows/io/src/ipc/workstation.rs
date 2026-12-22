//! Hardened local control channel between the console-session Rubylight SYSTEM
//! host and its fixed limited workstation helpers.
//!
//! Server endpoints require a non-impersonating LocalSystem host running in the
//! active physical console session with a signed-in limited user, create a
//! single-instance nonblocking message-mode pipe under the dedicated
//! `\\.\pipe\Butterpollo.Workstation.Owner.` prefix with a fresh GUID suffix,
//! and assign an explicit LocalSystem owner with a protected DACL granting
//! access only to LocalSystem and that signed-in user (without pipe-instance
//! creation or administrative rights).
//!
//! Client endpoints require a non-impersonating limited user process, open the
//! fixed prefix plus validated GUID suffix using `SECURITY_SQOS_PRESENT |
//! SECURITY_ANONYMOUS`, and verify handle type, message mode, expected server
//! PID, active physical console server session, LocalSystem pipe owner, and
//! strict pipe DACL via `GetSecurityInfo` before returning. Callers on the host
//! side independently pin the connecting client's PID, process creation time,
//! token, WTS session, and role before reading peer messages.
//!
//! Dedicated Work media endpoints use the same authenticated server and client
//! guarantees on `\\.\pipe\Butterpollo.Workstation.Media.` with 256 KiB OS
//! buffers and an opaque raw bounded-message interface for media traffic.
//!
//! Console confirmation endpoints reuse the per-worker control GUID suffix on
//! `\\.\pipe\Butterpollo.Workstation.Confirmation.` with the control buffer
//! size and the same hardened server and client guarantees.

use super::{Descriptor, Pipe, owned, raw};
use crate::text::to_wide;
use crate::workstation::identity::{self, TokenEvidence, valid_user_sid};
use anyhow::{Context, Result, bail, ensure};
use std::mem::size_of;
use windows::{
    Win32::{
        Foundation::{HANDLE, HLOCAL, LocalFree},
        Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                GetSecurityInfo, SE_KERNEL_OBJECT,
            },
            DACL_SECURITY_INFORMATION, GetAce, IsValidSid, IsWellKnownSid,
            OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
            WinLocalSystemSid,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
            FILE_SHARE_MODE, FILE_TYPE_PIPE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, GetFileType,
            OPEN_EXISTING, PIPE_ACCESS_DUPLEX, READ_CONTROL, ReadFile, SECURITY_ANONYMOUS,
            SECURITY_SQOS_PRESENT, SYNCHRONIZE, WriteFile,
        },
        System::{
            Com::CoCreateGuid,
            Pipes::{
                CreateNamedPipeW, GetNamedPipeInfo, GetNamedPipeServerProcessId,
                GetNamedPipeServerSessionId, NAMED_PIPE_MODE, PIPE_NOWAIT, PIPE_READMODE_MESSAGE,
                PIPE_REJECT_REMOTE_CLIENTS, PIPE_SERVER_END, PIPE_TYPE_MESSAGE, PeekNamedPipe,
                SetNamedPipeHandleState,
            },
            RemoteDesktop::{WTSActive, WTSQueryUserToken},
            Threading::GetCurrentProcess,
        },
    },
    core::{BOOL, PCWSTR, PWSTR},
};

const WORKSTATION_PIPE_PREFIX: &str = r"\\.\pipe\Butterpollo.Workstation.Owner.";
const WORKSTATION_MEDIA_PIPE_PREFIX: &str = r"\\.\pipe\Butterpollo.Workstation.Media.";
const WORKSTATION_CONFIRMATION_PIPE_PREFIX: &str =
    r"\\.\pipe\Butterpollo.Workstation.Confirmation.";
const PIPE_BUFFER_BYTES: u32 = 16 * 1024;
const WORKSTATION_MEDIA_PIPE_BUFFER_BYTES: u32 = 256 * 1024;
const WORKSTATION_MEDIA_MESSAGE_LIMIT: usize = 64 * 1024;
const SYSTEM_SID: &str = "S-1-5-18";
const PROTOCOL_CONSOLE: u16 = 0;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

// Exact non-administrative client rights: message data I/O, pipe attribute
// queries/mode updates, READ_CONTROL for GetSecurityInfo verification, and
// SYNCHRONIZE. Excludes FILE_CREATE_PIPE_INSTANCE, DELETE, WRITE_DAC, and
// WRITE_OWNER.
const WORKSTATION_CLIENT_ACCESS: u32 = FILE_READ_DATA.0
    | FILE_WRITE_DATA.0
    | FILE_READ_ATTRIBUTES.0
    | FILE_WRITE_ATTRIBUTES.0
    | READ_CONTROL.0
    | SYNCHRONIZE.0;

#[derive(Clone, PartialEq, Eq)]
struct ServerHostEvidence {
    token: TokenEvidence,
    current_session: u32,
    console_session: u32,
    console_state: i32,
    console_protocol: u16,
}

#[derive(Clone, PartialEq, Eq)]
struct PipeAceEvidence {
    ace_type: u8,
    ace_flags: u8,
    mask: u32,
    sid: String,
    is_local_system: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct PipeSecurityEvidence {
    owner_sid: String,
    owner_is_local_system: bool,
    dacl: Option<Vec<PipeAceEvidence>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ConnectedServerEvidence {
    expected_parent: u32,
    own_pid: u32,
    server_pid: u32,
    server_session: u32,
    console_before: u32,
    console_after: u32,
    file_type: u32,
    pipe_flags: u32,
}

impl Pipe {
    /// Create a fresh, single-instance, nonblocking local workstation control
    /// pipe owned explicitly by LocalSystem in the active physical console
    /// session, returning the server endpoint and the GUID suffix only.
    pub(crate) fn workstation_server() -> Result<(Self, String)> {
        create_workstation_pipe(
            WORKSTATION_PIPE_PREFIX,
            None,
            PIPE_BUFFER_BYTES,
            "control pipe",
        )
    }

    /// Connect from a limited workstation helper to the LocalSystem console
    /// host's workstation control pipe using only its GUID suffix and expected
    /// server PID.
    pub(crate) fn workstation_client(id: &str, parent: u32) -> Result<Self> {
        open_workstation_pipe(WORKSTATION_PIPE_PREFIX, id, parent, "control pipe")
    }

    /// Create the independent single-instance, nonblocking local confirmation
    /// pipe for a workstation helper using that helper's control pipe GUID
    /// suffix in the confirmation namespace.
    pub(crate) fn workstation_confirmation_server(id: &str) -> anyhow::Result<Self> {
        create_workstation_pipe(
            WORKSTATION_CONFIRMATION_PIPE_PREFIX,
            Some(id),
            PIPE_BUFFER_BYTES,
            "confirmation pipe",
        )
        .map(|(pipe, _)| pipe)
    }

    /// Connect from a limited workstation helper to the LocalSystem console
    /// host's confirmation pipe for that helper's control pipe GUID suffix.
    pub(crate) fn workstation_confirmation_client(id: &str, parent: u32) -> anyhow::Result<Self> {
        open_workstation_pipe(
            WORKSTATION_CONFIRMATION_PIPE_PREFIX,
            id,
            parent,
            "confirmation pipe",
        )
    }
}

/// Opaque, authenticated local-media pipe between the SYSTEM console host and
/// a limited workstation helper. It owns its nonblocking message-mode pipe and
/// exposes only bounded raw message transfer.
pub struct WorkstationMedia(Pipe);

impl WorkstationMedia {
    /// Create a fresh Work media pipe owned explicitly by LocalSystem in the
    /// active physical console session, returning the endpoint and GUID suffix.
    pub(crate) fn server() -> Result<(Self, String)> {
        let (pipe, id) = create_workstation_pipe(
            WORKSTATION_MEDIA_PIPE_PREFIX,
            None,
            WORKSTATION_MEDIA_PIPE_BUFFER_BYTES,
            "media pipe",
        )?;
        Ok((Self(pipe), id))
    }

    /// Connect from a limited workstation helper using only the media pipe GUID
    /// suffix and expected host PID.
    pub(crate) fn client(id: &str, parent: u32) -> Result<Self> {
        open_workstation_pipe(WORKSTATION_MEDIA_PIPE_PREFIX, id, parent, "media pipe").map(Self)
    }

    /// Accept the local peer only when its OS-supplied process ID matches the
    /// exact valid expected PID. The caller independently verifies PID,
    /// creation time and token evidence.
    pub(crate) fn connected(&self, expected_pid: u32) -> Result<bool> {
        validate_expected_peer_pid(expected_pid)?;
        Ok(self
            .0
            .accept_checked(|pid| Ok(pid == expected_pid))?
            .is_some())
    }

    /// Send one bounded raw message. Returns `Ok(false)` only when the peer's
    /// pipe buffer is transiently full, and rejects partial writes and
    /// disconnects.
    pub(crate) fn try_send(&self, bytes: &[u8]) -> Result<bool> {
        validate_media_message_len(bytes.len())?;
        let mut written = 0u32;
        // SAFETY: the owned pipe handle stays open while `self` lives, and
        // `bytes` and `written` outlive the synchronous nonblocking write.
        unsafe { WriteFile(raw(&(self.0).0), Some(bytes), Some(&mut written), None) }
            .context("cannot write workstation media pipe")?;
        media_write_outcome(bytes.len(), written as usize)
    }

    /// Receive one bounded raw message. Returns `Ok(None)` only when no
    /// message is currently available, and rejects oversized, malformed,
    /// partial and disconnected reads.
    pub(crate) fn try_receive(&self) -> Result<Option<Vec<u8>>> {
        let mut bytes = Vec::new();
        Ok(self.try_receive_into(&mut bytes)?.then_some(bytes))
    }

    /// Receive one bounded raw message into a reusable buffer. Returns
    /// `Ok(false)` only when no message is currently available. Callers
    /// handling sensitive payloads should zeroize the buffer between uses.
    pub(crate) fn try_receive_into(&self, bytes: &mut Vec<u8>) -> Result<bool> {
        let mut available = 0u32;
        let mut next_message = 0u32;
        // SAFETY: the owned pipe handle stays open while `self` lives, and the
        // out-parameters are live locals for the synchronous peek.
        unsafe {
            PeekNamedPipe(
                raw(&(self.0).0),
                None,
                0,
                None,
                Some(&mut available),
                Some(&mut next_message),
            )
        }
        .context("cannot read workstation media pipe")?;
        let Some(size) = media_message_size(available, next_message)? else {
            return Ok(false);
        };
        bytes.clear();
        bytes.resize(size, 0);
        let mut read = 0u32;
        // SAFETY: the owned pipe handle stays open while `self` lives, and
        // `bytes` and `read` outlive the synchronous nonblocking read.
        unsafe {
            ReadFile(
                raw(&(self.0).0),
                Some(bytes.as_mut_slice()),
                Some(&mut read),
                None,
            )
        }
        .context("cannot read workstation media message")?;
        ensure!(
            read as usize == size,
            "incomplete workstation media message"
        );
        Ok(true)
    }
}

fn create_workstation_pipe(
    prefix: &str,
    fixed_id: Option<&str>,
    buffer_bytes: u32,
    kind: &str,
) -> Result<(Pipe, String)> {
    ensure_valid_workstation_pipe_prefix(prefix)?;
    let fixed_name = match fixed_id {
        Some(id) => Some((id.to_owned(), build_workstation_pipe_name(prefix, id)?)),
        None => None,
    };
    identity::ensure_no_thread_impersonation(kind)?;
    let host = observe_server_host()?;
    validate_server_host(&host)?;
    let console_user = observe_console_user_token(host.console_session)?;
    validate_limited_user_token(&console_user, host.console_session)?;
    ensure!(
        observe_server_host()? == host,
        "workstation host console session changed"
    );

    let sddl_text = build_workstation_sddl(&console_user.account_sid)?;
    let (pipe, id) = create_endpoint(prefix, fixed_name, buffer_bytes, kind, &sddl_text)?;
    verify_pipe_security(raw(&pipe.0), &console_user.account_sid)?;
    ensure!(
        observe_server_host()? == host,
        "workstation host console session changed"
    );
    ensure!(
        observe_console_user_token(host.console_session)? == console_user,
        "workstation console user changed"
    );
    Ok((pipe, id))
}

// The test fixture uses the same kernel flags with a deliberately incorrect
// owner or session. Production callers always go through create_workstation_pipe.
fn create_endpoint(
    prefix: &str,
    fixed_name: Option<(String, String)>,
    buffer_bytes: u32,
    kind: &str,
    sddl_text: &str,
) -> Result<(Pipe, String)> {
    let sddl = to_wide(sddl_text);
    let mut descriptor = Descriptor(PSECURITY_DESCRIPTOR::default());
    // SAFETY: `sddl` and `wide` are NUL-terminated and live across the calls,
    // `descriptor` owns the converted security descriptor until drop, and
    // `CreateNamedPipeW`'s new handle is wrapped once.
    let (pipe, id) = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            1,
            &mut descriptor.0,
            None,
        )
        .context("cannot build workstation pipe security descriptor")?;
        let (id, name) = match fixed_name {
            Some((id, name)) => (id, name),
            None => {
                let guid = CoCreateGuid().context("cannot generate workstation pipe identifier")?;
                let id = format!("{guid:?}");
                let name = build_workstation_pipe_name(prefix, &id)?;
                (id, name)
            }
        };
        let wide = to_wide(&name);
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0.0,
            bInheritHandle: BOOL(0),
        };
        let handle = CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            buffer_bytes,
            buffer_bytes,
            0,
            Some(&security),
        );
        ensure!(
            !handle.is_invalid(),
            "cannot create workstation {kind} pipe"
        );
        (Pipe(owned(handle)), id)
    };

    Ok((pipe, id))
}

fn open_workstation_pipe(prefix: &str, id: &str, parent: u32, kind: &str) -> Result<Pipe> {
    let name = build_workstation_pipe_name(prefix, id)?;
    let own_pid = std::process::id();
    validate_client_parent_pid(parent, own_pid)?;

    identity::ensure_no_thread_impersonation(kind)?;
    let client_session =
        crate::process::current_session().context("cannot identify workstation helper session")?;
    let client_token = observe_current_process_token()?;
    validate_limited_user_token(&client_token, client_session)?;
    let console_before = observe_active_console_session()?;

    let wide = to_wide(&name);
    // SAFETY: `wide` is NUL-terminated and outlives `CreateFileW`; the new
    // handle is immediately wrapped once in `OwnedHandle` so any validation
    // failure closes it before returning.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            WORKSTATION_CLIENT_ACCESS,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
            None,
        )
    }
    .context("cannot open workstation pipe")?;
    let pipe = Pipe(owned(handle));

    // SAFETY: `pipe.0` is an owned live handle and every out-parameter is a
    // live local for the duration of each synchronous call.
    let (file_type, pipe_flags, server_pid, server_session) = unsafe {
        let file_type = GetFileType(raw(&pipe.0)).0;
        let mut pipe_flags = NAMED_PIPE_MODE::default();
        GetNamedPipeInfo(raw(&pipe.0), Some(&mut pipe_flags), None, None, None)
            .context("cannot query workstation pipe mode")?;
        let mut server_pid = 0u32;
        GetNamedPipeServerProcessId(raw(&pipe.0), &mut server_pid)
            .context("cannot verify workstation pipe server process")?;
        let mut server_session = 0u32;
        GetNamedPipeServerSessionId(raw(&pipe.0), &mut server_session)
            .context("cannot verify workstation pipe server session")?;
        (file_type, pipe_flags.0, server_pid, server_session)
    };

    verify_pipe_security(raw(&pipe.0), &client_token.account_sid)?;
    let console_after = observe_active_console_session()?;
    validate_connected_server_evidence(&ConnectedServerEvidence {
        expected_parent: parent,
        own_pid,
        server_pid,
        server_session,
        console_before,
        console_after,
        file_type,
        pipe_flags,
    })?;
    ensure!(
        crate::process::current_session().ok() == Some(client_session),
        "workstation helper session changed"
    );

    // SAFETY: `pipe.0` is an owned live pipe handle and the mode local
    // outlives `SetNamedPipeHandleState`.
    unsafe {
        SetNamedPipeHandleState(
            raw(&pipe.0),
            Some(&(PIPE_READMODE_MESSAGE | PIPE_NOWAIT)),
            None,
            None,
        )
    }
    .context("cannot configure workstation pipe")?;

    Ok(pipe)
}

fn valid_session_id(session: u32) -> bool {
    session != 0 && session != u32::MAX
}

fn valid_process_pid(pid: u32) -> bool {
    pid != 0 && pid != u32::MAX
}

fn valid_workstation_pipe_prefix(prefix: &str) -> bool {
    prefix == WORKSTATION_PIPE_PREFIX
        || prefix == WORKSTATION_MEDIA_PIPE_PREFIX
        || prefix == WORKSTATION_CONFIRMATION_PIPE_PREFIX
}

fn ensure_valid_workstation_pipe_prefix(prefix: &str) -> Result<()> {
    ensure!(
        valid_workstation_pipe_prefix(prefix),
        "invalid workstation pipe prefix"
    );
    Ok(())
}

fn build_workstation_pipe_name(prefix: &str, id: &str) -> Result<String> {
    ensure_valid_workstation_pipe_prefix(prefix)?;
    ensure!(
        crate::workstation::supervisor::valid_pipe_id(id),
        "invalid workstation pipe identifier"
    );
    Ok(format!("{prefix}{id}"))
}

fn validate_expected_peer_pid(pid: u32) -> Result<()> {
    ensure!(
        valid_process_pid(pid),
        "invalid workstation media peer process id"
    );
    Ok(())
}

fn validate_media_message_len(len: usize) -> Result<()> {
    ensure!(len != 0, "empty workstation media message");
    ensure!(
        len <= WORKSTATION_MEDIA_MESSAGE_LIMIT,
        "oversized workstation media message"
    );
    Ok(())
}

fn media_write_outcome(len: usize, written: usize) -> Result<bool> {
    if written == len {
        Ok(true)
    } else if written == 0 {
        Ok(false)
    } else {
        bail!("incomplete workstation media message write")
    }
}

fn media_message_size(available: u32, next_message: u32) -> Result<Option<usize>> {
    ensure!(
        next_message <= available,
        "malformed workstation media message"
    );
    if available == 0 {
        ensure!(next_message == 0, "malformed workstation media message");
        return Ok(None);
    }
    ensure!(next_message != 0, "malformed workstation media message");
    let size = next_message as usize;
    ensure!(
        size <= WORKSTATION_MEDIA_MESSAGE_LIMIT,
        "oversized workstation media message"
    );
    Ok(Some(size))
}

fn validate_server_host(host: &ServerHostEvidence) -> Result<()> {
    ensure!(
        host.token.account_sid == SYSTEM_SID,
        "workstation pipe server requires LocalSystem"
    );
    ensure!(
        host.token.primary && host.token.authentication_id != 0,
        "workstation pipe server requires a primary LocalSystem token"
    );
    ensure!(
        valid_session_id(host.console_session),
        "workstation pipe requires an active physical console session"
    );
    ensure!(
        host.current_session == host.console_session
            && host.token.session_id == host.console_session,
        "workstation pipe server must run in the active physical console session"
    );
    ensure!(
        host.console_protocol == PROTOCOL_CONSOLE && host.console_state == WTSActive.0,
        "workstation pipe requires an active physical console"
    );
    Ok(())
}

fn validate_limited_user_token(token: &TokenEvidence, expected_session: u32) -> Result<()> {
    identity::validate_limited_token(token, expected_session, "pipe user")
}

fn build_workstation_sddl(user_sid: &str) -> Result<String> {
    ensure!(
        valid_user_sid(user_sid),
        "workstation pipe user SID is invalid"
    );
    Ok(format!(
        "O:SYG:SYD:P(A;;GA;;;SY)(A;;0x{WORKSTATION_CLIENT_ACCESS:08x};;;{user_sid})"
    ))
}

fn validate_client_parent_pid(parent: u32, own_pid: u32) -> Result<()> {
    ensure!(
        valid_process_pid(parent) && valid_process_pid(own_pid) && parent != own_pid,
        "invalid workstation pipe server process id"
    );
    Ok(())
}

fn validate_connected_server_evidence(evidence: &ConnectedServerEvidence) -> Result<()> {
    validate_client_parent_pid(evidence.expected_parent, evidence.own_pid)?;
    ensure!(
        evidence.file_type == FILE_TYPE_PIPE.0,
        "workstation handle is not a named pipe"
    );
    ensure!(
        (evidence.pipe_flags & PIPE_SERVER_END.0) == 0
            && (evidence.pipe_flags & PIPE_TYPE_MESSAGE.0) != 0,
        "workstation pipe mode mismatch"
    );
    ensure!(
        valid_process_pid(evidence.server_pid)
            && evidence.server_pid != evidence.own_pid
            && evidence.server_pid == evidence.expected_parent,
        "workstation pipe server identity mismatch"
    );
    ensure!(
        valid_session_id(evidence.console_before)
            && evidence.console_before == evidence.console_after
            && evidence.server_session == evidence.console_after,
        "workstation pipe server session does not match the active console"
    );
    Ok(())
}

fn validate_pipe_security_evidence(
    security: &PipeSecurityEvidence,
    expected_user_sid: &str,
) -> Result<()> {
    ensure!(
        valid_user_sid(expected_user_sid),
        "workstation pipe expected user identity is invalid"
    );
    ensure!(
        security.owner_is_local_system && security.owner_sid == SYSTEM_SID,
        "workstation pipe is not owned by LocalSystem"
    );
    let aces = security
        .dacl
        .as_ref()
        .context("workstation pipe has no explicit DACL")?;
    ensure!(aces.len() == 2, "unexpected workstation pipe DACL size");

    let mut saw_system = false;
    let mut saw_user = false;
    for ace in aces {
        ensure!(
            ace.ace_type == ACCESS_ALLOWED_ACE_TYPE && ace.ace_flags == 0,
            "workstation pipe DACL contains an unexpected entry"
        );
        if ace.is_local_system && ace.sid == SYSTEM_SID {
            saw_system = true;
        } else if ace.sid == expected_user_sid {
            ensure!(
                ace.mask == WORKSTATION_CLIENT_ACCESS,
                "workstation pipe DACL grants unexpected user rights"
            );
            saw_user = true;
        } else {
            bail!("workstation pipe DACL grants access to an unexpected account");
        }
    }

    ensure!(
        saw_system && saw_user,
        "workstation pipe DACL is incomplete"
    );
    Ok(())
}

fn observe_current_process_token() -> Result<TokenEvidence> {
    // SAFETY: this pseudo-handle always denotes the current process.
    identity::token_evidence(unsafe { GetCurrentProcess() })
}

fn observe_console_user_token(console_session: u32) -> Result<TokenEvidence> {
    ensure!(
        valid_session_id(console_session),
        "invalid workstation console session"
    );
    let mut raw_token = HANDLE::default();
    // SAFETY: `raw_token` is a live out-parameter; on success WTS returns an
    // owned primary token handle that is closed when `OwnedHandle` drops.
    unsafe { WTSQueryUserToken(console_session, &mut raw_token) }
        .context("cannot verify signed-in workstation console user")?;
    identity::read_token(&owned(raw_token))
}

fn observe_server_host() -> Result<ServerHostEvidence> {
    let token = observe_current_process_token()?;
    let current_session =
        crate::process::current_session().context("cannot identify workstation host session")?;
    let console_session = crate::process::console_session();
    ensure!(
        valid_session_id(console_session),
        "workstation control pipe requires an active physical console session"
    );
    let (console_state, console_protocol) =
        crate::workstation::query_session_connection(console_session)?;
    Ok(ServerHostEvidence {
        token,
        current_session,
        console_session,
        console_state: console_state.0,
        console_protocol,
    })
}

fn observe_active_console_session() -> Result<u32> {
    let console_session = crate::process::console_session();
    ensure!(
        valid_session_id(console_session),
        "workstation pipe requires an active physical console session"
    );
    let (state, protocol) = crate::workstation::query_session_connection(console_session)?;
    ensure!(
        state == WTSActive && protocol == PROTOCOL_CONSOLE,
        "workstation pipe requires an active physical console"
    );
    ensure!(
        crate::process::console_session() == console_session,
        "workstation active physical console changed"
    );
    Ok(console_session)
}

fn verify_pipe_security(handle: HANDLE, expected_user_sid: &str) -> Result<()> {
    let evidence = observe_pipe_security(handle)?;
    validate_pipe_security_evidence(&evidence, expected_user_sid)
}

fn observe_pipe_security(handle: HANDLE) -> Result<PipeSecurityEvidence> {
    let mut owner = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = Descriptor(PSECURITY_DESCRIPTOR::default());
    // SAFETY: `owner` and `dacl` point into `descriptor`, which stays alive
    // until `Descriptor::drop` frees it once with `LocalFree`. Every SID and
    // ACE pointer is validated for size/validity before dereference.
    unsafe {
        GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            Some(&mut descriptor.0),
        )
        .ok()
        .context("cannot verify workstation pipe security")?;

        ensure!(
            !owner.is_invalid() && IsValidSid(owner).as_bool(),
            "workstation pipe owner is unavailable"
        );
        let owner_is_local_system = IsWellKnownSid(owner, WinLocalSystemSid).as_bool();
        let owner_sid = sid_text(owner)?;

        let parsed_dacl = if dacl.is_null() {
            None
        } else {
            let count = u32::from((*dacl).AceCount);
            let mut aces = Vec::with_capacity(count as usize);
            for index in 0..count {
                let mut raw_ace = std::ptr::null_mut();
                GetAce(dacl, index, &mut raw_ace)
                    .context("cannot read workstation pipe DACL entry")?;
                ensure!(!raw_ace.is_null(), "workstation pipe DACL entry is null");
                let header = &*raw_ace.cast::<ACE_HEADER>();
                let (mask, sid, is_local_system) = if header.AceType == ACCESS_ALLOWED_ACE_TYPE {
                    ensure!(
                        usize::from(header.AceSize) >= size_of::<ACCESS_ALLOWED_ACE>(),
                        "workstation pipe DACL entry is truncated"
                    );
                    let ace_mask = (&raw const (*raw_ace.cast::<ACCESS_ALLOWED_ACE>()).Mask).read();
                    let ace_sid = PSID(
                        raw_ace
                            .cast::<u8>()
                            .add(std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart))
                            .cast(),
                    );
                    ensure!(
                        !ace_sid.is_invalid() && IsValidSid(ace_sid).as_bool(),
                        "workstation pipe DACL SID is invalid"
                    );
                    (
                        ace_mask,
                        sid_text(ace_sid)?,
                        IsWellKnownSid(ace_sid, WinLocalSystemSid).as_bool(),
                    )
                } else {
                    (0, String::new(), false)
                };
                aces.push(PipeAceEvidence {
                    ace_type: header.AceType,
                    ace_flags: header.AceFlags,
                    mask,
                    sid,
                    is_local_system,
                });
            }
            Some(aces)
        };

        Ok(PipeSecurityEvidence {
            owner_sid,
            owner_is_local_system,
            dacl: parsed_dacl,
        })
    }
}

/// # Safety
/// `sid` must point to a valid Windows SID for the duration of the call.
unsafe fn sid_text(sid: PSID) -> Result<String> {
    let mut text = PWSTR::null();
    // SAFETY: caller guarantees `sid` is valid; `text` is converted and freed
    // exactly once with `LocalFree`.
    unsafe {
        ConvertSidToStringSidW(sid, &mut text).context("cannot format Windows SID")?;
        let formatted = text.to_string();
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        formatted.context("invalid Windows SID text")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Storage::FileSystem::FILE_CREATE_PIPE_INSTANCE;

    const SAMPLE_USER_SID: &str = "S-1-5-21-1000-2000-3000-1001";
    const OTHER_USER_SID: &str = "S-1-5-21-1000-2000-3000-1002";
    const SAMPLE_GUID: &str = "12345678-9ABC-4DEF-8012-3456789ABCDE";

    fn valid_system_host() -> ServerHostEvidence {
        ServerHostEvidence {
            token: TokenEvidence {
                account_sid: SYSTEM_SID.to_owned(),
                elevated: true,
                primary: true,
                authentication_id: 0x3e7,
                session_id: 1,
            },
            current_session: 1,
            console_session: 1,
            console_state: WTSActive.0,
            console_protocol: PROTOCOL_CONSOLE,
        }
    }

    fn valid_limited_user(session_id: u32) -> TokenEvidence {
        TokenEvidence {
            account_sid: SAMPLE_USER_SID.to_owned(),
            elevated: false,
            primary: true,
            authentication_id: 0x12345,
            session_id,
        }
    }

    fn valid_pipe_security() -> PipeSecurityEvidence {
        PipeSecurityEvidence {
            owner_sid: SYSTEM_SID.to_owned(),
            owner_is_local_system: true,
            dacl: Some(vec![
                PipeAceEvidence {
                    ace_type: ACCESS_ALLOWED_ACE_TYPE,
                    ace_flags: 0,
                    mask: 0x001f_01ff,
                    sid: SYSTEM_SID.to_owned(),
                    is_local_system: true,
                },
                PipeAceEvidence {
                    ace_type: ACCESS_ALLOWED_ACE_TYPE,
                    ace_flags: 0,
                    mask: WORKSTATION_CLIENT_ACCESS,
                    sid: SAMPLE_USER_SID.to_owned(),
                    is_local_system: false,
                },
            ]),
        }
    }

    fn valid_connected_server() -> ConnectedServerEvidence {
        ConnectedServerEvidence {
            expected_parent: 4242,
            own_pid: 8484,
            server_pid: 4242,
            server_session: 1,
            console_before: 1,
            console_after: 1,
            file_type: FILE_TYPE_PIPE.0,
            pipe_flags: PIPE_TYPE_MESSAGE.0,
        }
    }

    #[test]
    fn rejects_arbitrary_paths_and_invalid_pipe_ids() {
        assert_ne!(WORKSTATION_PIPE_PREFIX, WORKSTATION_MEDIA_PIPE_PREFIX);
        assert_ne!(
            WORKSTATION_PIPE_PREFIX,
            WORKSTATION_CONFIRMATION_PIPE_PREFIX
        );
        assert_ne!(
            WORKSTATION_MEDIA_PIPE_PREFIX,
            WORKSTATION_CONFIRMATION_PIPE_PREFIX
        );
        let valid_name = build_workstation_pipe_name(WORKSTATION_PIPE_PREFIX, SAMPLE_GUID).unwrap();
        assert_eq!(
            valid_name,
            format!("{WORKSTATION_PIPE_PREFIX}{SAMPLE_GUID}")
        );
        let valid_media_name =
            build_workstation_pipe_name(WORKSTATION_MEDIA_PIPE_PREFIX, SAMPLE_GUID).unwrap();
        assert_eq!(
            valid_media_name,
            format!("{WORKSTATION_MEDIA_PIPE_PREFIX}{SAMPLE_GUID}")
        );
        assert_eq!(
            valid_media_name,
            format!(r"\\.\pipe\Butterpollo.Workstation.Media.{SAMPLE_GUID}")
        );
        let valid_confirmation_name =
            build_workstation_pipe_name(WORKSTATION_CONFIRMATION_PIPE_PREFIX, SAMPLE_GUID).unwrap();
        assert_eq!(
            valid_confirmation_name,
            format!("{WORKSTATION_CONFIRMATION_PIPE_PREFIX}{SAMPLE_GUID}")
        );
        assert_eq!(
            valid_confirmation_name,
            format!(r"\\.\pipe\Butterpollo.Workstation.Confirmation.{SAMPLE_GUID}")
        );

        for bad_prefix in [
            "",
            r"\\.\pipe\Butterpollo.Workstation.Owner",
            r"\\.\pipe\Butterpollo.Workstation.Media",
            r"\\.\pipe\Butterpollo.Workstation.Confirmation",
            r"\\.\pipe\Butterpollo.IpcTest.",
            r"\\127.0.0.1\pipe\Butterpollo.Workstation.Media.",
            r"\\127.0.0.1\pipe\Butterpollo.Workstation.Confirmation.",
            r"..\Butterpollo.Workstation.Media.",
            r"..\Butterpollo.Workstation.Confirmation.",
        ] {
            assert!(
                build_workstation_pipe_name(bad_prefix, SAMPLE_GUID).is_err(),
                "expected prefix rejection for {bad_prefix:?}"
            );
        }

        for bad in [
            "",
            "00000000-0000-0000-0000-000000000000",
            "{12345678-9ABC-4DEF-8012-3456789ABCDE}",
            r"\\.\pipe\Butterpollo.Workstation.Owner.12345678-9ABC-4DEF-8012-3456789ABCDE",
            r"\\127.0.0.1\pipe\Butterpollo.Workstation.Owner.12345678-9ABC-4DEF-8012-3456789ABCDE",
            r"..\12345678-9ABC-4DEF-8012-3456789ABCDE",
            "12345678-9ABC-4DEF-8012-3456789ABCD\0",
            "12345678-9ABC-4DEF-8012-3456789ABCDG",
            "12345678-9ABC-4DEF-8012-3456789ABCD",
            "12345678-9ABC-4DEF-8012-3456789ABCDEF",
            "123456789ABC-4DEF-8012-3456789ABCDE-",
            "12345678/9ABC-4DEF-8012-3456789ABCDE",
        ] {
            assert!(
                build_workstation_pipe_name(WORKSTATION_PIPE_PREFIX, bad).is_err(),
                "expected rejection for {bad:?}"
            );
            assert!(
                build_workstation_pipe_name(WORKSTATION_MEDIA_PIPE_PREFIX, bad).is_err(),
                "expected media rejection for {bad:?}"
            );
            assert!(
                build_workstation_pipe_name(WORKSTATION_CONFIRMATION_PIPE_PREFIX, bad).is_err(),
                "expected confirmation rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn rejects_non_system_or_non_console_server_host() {
        assert!(validate_server_host(&valid_system_host()).is_ok());

        let mut not_system = valid_system_host();

        not_system.token.account_sid = SAMPLE_USER_SID.to_owned();
        assert!(validate_server_host(&not_system).is_err());

        let mut wrong_sid = valid_system_host();
        wrong_sid.token.account_sid = "S-1-5-19".to_owned();
        assert!(validate_server_host(&wrong_sid).is_err());

        let mut impersonated = valid_system_host();
        impersonated.token.primary = false;
        assert!(validate_server_host(&impersonated).is_err());

        let mut session_zero = valid_system_host();
        session_zero.current_session = 0;
        session_zero.console_session = 0;
        session_zero.token.session_id = 0;
        assert!(validate_server_host(&session_zero).is_err());

        let mut missing_console = valid_system_host();
        missing_console.console_session = u32::MAX;
        assert!(validate_server_host(&missing_console).is_err());

        let mut session_mismatch = valid_system_host();
        session_mismatch.current_session = 2;
        assert!(validate_server_host(&session_mismatch).is_err());

        let mut token_session_mismatch = valid_system_host();
        token_session_mismatch.token.session_id = 0;
        assert!(validate_server_host(&token_session_mismatch).is_err());

        let mut rdp_protocol = valid_system_host();
        rdp_protocol.console_protocol = 2;
        assert!(validate_server_host(&rdp_protocol).is_err());

        let mut inactive_console = valid_system_host();
        inactive_console.console_state = windows::Win32::System::RemoteDesktop::WTSDisconnected.0;
        assert!(validate_server_host(&inactive_console).is_err());
    }

    #[test]
    fn rejects_elevated_service_or_malformed_user_tokens() {
        assert!(validate_limited_user_token(&valid_limited_user(1), 1).is_ok());
        assert!(validate_limited_user_token(&valid_limited_user(4), 4).is_ok());

        let mut elevated = valid_limited_user(1);
        elevated.elevated = true;
        assert!(validate_limited_user_token(&elevated, 1).is_err());

        let mut non_primary = valid_limited_user(1);
        non_primary.primary = false;
        assert!(validate_limited_user_token(&non_primary, 1).is_err());

        let mut zero_luid = valid_limited_user(1);
        zero_luid.authentication_id = 0;
        assert!(validate_limited_user_token(&zero_luid, 1).is_err());

        let mut wrong_session = valid_limited_user(2);
        assert!(validate_limited_user_token(&wrong_session, 1).is_err());
        wrong_session.session_id = 0;
        assert!(validate_limited_user_token(&wrong_session, 0).is_err());

        for bad_sid in [
            SYSTEM_SID,
            "S-1-5-19",
            "S-1-5-20",
            "S-1-1-0",
            "S-1-5-7",
            "S-1-5-11",
            "S-1-5-32-544",
            "S-1-5-80-1234",
            "S-1-5-90-0",
            "S-1-5-96-0",
            "",
            "S-1-5-21-1-2-3)(A;;GA;;;WD",
        ] {
            let mut bad = valid_limited_user(1);
            bad.account_sid = bad_sid.to_owned();

            assert!(
                validate_limited_user_token(&bad, 1).is_err(),
                "expected rejection for {bad_sid:?}"
            );
            assert!(
                build_workstation_sddl(bad_sid).is_err(),
                "expected SDDL rejection for {bad_sid:?}"
            );
        }
    }

    #[test]
    fn builds_explicit_system_owned_protected_sddl() {
        assert_eq!(WORKSTATION_CLIENT_ACCESS & FILE_CREATE_PIPE_INSTANCE.0, 0);
        let sddl = build_workstation_sddl(SAMPLE_USER_SID).unwrap();
        assert_eq!(
            sddl,
            format!("O:SYG:SYD:P(A;;GA;;;SY)(A;;0x00120183;;;{SAMPLE_USER_SID})")
        );
    }

    #[test]
    fn rejects_non_system_owner_and_permissive_pipe_dacls() {
        assert!(validate_pipe_security_evidence(&valid_pipe_security(), SAMPLE_USER_SID).is_ok());

        let mut user_owned = valid_pipe_security();
        user_owned.owner_sid = SAMPLE_USER_SID.to_owned();
        user_owned.owner_is_local_system = false;
        assert!(validate_pipe_security_evidence(&user_owned, SAMPLE_USER_SID).is_err());

        let mut admin_owned = valid_pipe_security();
        admin_owned.owner_sid = "S-1-5-32-544".to_owned();
        admin_owned.owner_is_local_system = false;
        assert!(validate_pipe_security_evidence(&admin_owned, SAMPLE_USER_SID).is_err());

        let mut null_dacl = valid_pipe_security();
        null_dacl.dacl = None;
        assert!(validate_pipe_security_evidence(&null_dacl, SAMPLE_USER_SID).is_err());

        let mut empty_dacl = valid_pipe_security();
        empty_dacl.dacl = Some(Vec::new());
        assert!(validate_pipe_security_evidence(&empty_dacl, SAMPLE_USER_SID).is_err());

        let mut everyone_ace = valid_pipe_security();
        everyone_ace.dacl.as_mut().unwrap().push(PipeAceEvidence {
            ace_type: ACCESS_ALLOWED_ACE_TYPE,
            ace_flags: 0,
            mask: WORKSTATION_CLIENT_ACCESS,
            sid: "S-1-1-0".to_owned(),
            is_local_system: false,
        });
        assert!(validate_pipe_security_evidence(&everyone_ace, SAMPLE_USER_SID).is_err());

        let mut wrong_user_ace = valid_pipe_security();
        wrong_user_ace.dacl.as_mut().unwrap()[1].sid = OTHER_USER_SID.to_owned();
        assert!(validate_pipe_security_evidence(&wrong_user_ace, SAMPLE_USER_SID).is_err());

        let mut extra_pipe_instance_right = valid_pipe_security();
        extra_pipe_instance_right.dacl.as_mut().unwrap()[1].mask |= FILE_CREATE_PIPE_INSTANCE.0;
        assert!(
            validate_pipe_security_evidence(&extra_pipe_instance_right, SAMPLE_USER_SID).is_err()
        );

        let mut inherited_ace = valid_pipe_security();
        inherited_ace.dacl.as_mut().unwrap()[1].ace_flags = 0x10; // INHERITED_ACE
        assert!(validate_pipe_security_evidence(&inherited_ace, SAMPLE_USER_SID).is_err());

        let mut unexpected_access = valid_pipe_security();
        unexpected_access.dacl.as_mut().unwrap()[1].mask |= 0x10; // FILE_WRITE_EA
        assert!(validate_pipe_security_evidence(&unexpected_access, SAMPLE_USER_SID).is_err());

        let mut duplicate = valid_pipe_security();
        let same = duplicate.dacl.as_ref().unwrap()[1].clone();
        duplicate.dacl.as_mut().unwrap().push(same);
        assert!(validate_pipe_security_evidence(&duplicate, SAMPLE_USER_SID).is_err());

        let mut unknown_ace_type = valid_pipe_security();
        unknown_ace_type
            .dacl
            .as_mut()
            .unwrap()
            .push(PipeAceEvidence {
                ace_type: 9,
                ace_flags: 0,
                mask: 0,
                sid: String::new(),
                is_local_system: false,
            });
        assert!(validate_pipe_security_evidence(&unknown_ace_type, SAMPLE_USER_SID).is_err());
    }

    #[test]
    fn rejects_invalid_connected_server_evidence() {
        assert!(validate_connected_server_evidence(&valid_connected_server()).is_ok());

        let mut self_parent = valid_connected_server();
        self_parent.expected_parent = self_parent.own_pid;
        self_parent.server_pid = self_parent.own_pid;
        assert!(validate_connected_server_evidence(&self_parent).is_err());

        let mut zero_parent = valid_connected_server();
        zero_parent.expected_parent = 0;
        zero_parent.server_pid = 0;
        assert!(validate_connected_server_evidence(&zero_parent).is_err());

        let mut pid_mismatch = valid_connected_server();
        pid_mismatch.server_pid = 9999;
        assert!(validate_connected_server_evidence(&pid_mismatch).is_err());

        let mut non_console_server = valid_connected_server();
        non_console_server.server_session = 0;
        assert!(validate_connected_server_evidence(&non_console_server).is_err());

        let mut console_switched = valid_connected_server();
        console_switched.console_after = 2;
        assert!(validate_connected_server_evidence(&console_switched).is_err());

        let mut not_a_pipe = valid_connected_server();
        not_a_pipe.file_type = windows::Win32::Storage::FileSystem::FILE_TYPE_DISK.0;
        assert!(validate_connected_server_evidence(&not_a_pipe).is_err());

        let mut byte_mode = valid_connected_server();
        byte_mode.pipe_flags = 0;
        assert!(validate_connected_server_evidence(&byte_mode).is_err());

        let mut server_end = valid_connected_server();
        server_end.pipe_flags = PIPE_TYPE_MESSAGE.0 | PIPE_SERVER_END.0;
        assert!(validate_connected_server_evidence(&server_end).is_err());
    }

    #[test]
    fn workstation_client_rejects_self_created_ordinary_user_pipe() -> Result<()> {
        let own_pid = std::process::id();
        assert!(Pipe::workstation_client("", own_pid.wrapping_add(1)).is_err());
        assert!(Pipe::workstation_client(SAMPLE_GUID, 0).is_err());
        assert!(Pipe::workstation_client(SAMPLE_GUID, u32::MAX).is_err());
        assert!(Pipe::workstation_client(SAMPLE_GUID, own_pid).is_err());

        let (server, full_name) = Pipe::server(WORKSTATION_PIPE_PREFIX)?;
        let id = full_name
            .strip_prefix(WORKSTATION_PIPE_PREFIX)
            .context("test pipe did not use workstation prefix")?;
        assert!(build_workstation_pipe_name(WORKSTATION_PIPE_PREFIX, id).is_ok());

        // Even with a valid GUID suffix on the dedicated workstation prefix,
        // the client must reject a self-created ordinary user pipe.
        assert!(Pipe::workstation_client(id, own_pid).is_err());
        assert!(Pipe::workstation_client(id, own_pid.wrapping_add(4)).is_err());

        if !crate::process::is_system() {
            assert!(Pipe::workstation_server().is_err());
            let own_sid = crate::process::own_sid()?;
            assert!(verify_pipe_security(raw(&server.0), &own_sid).is_err());
        }
        Ok(())
    }

    #[test]
    fn workstation_media_rejects_self_created_ordinary_user_pipe() -> Result<()> {
        let own_pid = std::process::id();
        assert!(WorkstationMedia::client("", own_pid.wrapping_add(1)).is_err());
        assert!(WorkstationMedia::client(SAMPLE_GUID, 0).is_err());
        assert!(WorkstationMedia::client(SAMPLE_GUID, u32::MAX).is_err());
        assert!(WorkstationMedia::client(SAMPLE_GUID, own_pid).is_err());

        let (_server, full_name) = Pipe::server(WORKSTATION_MEDIA_PIPE_PREFIX)?;
        let id = full_name
            .strip_prefix(WORKSTATION_MEDIA_PIPE_PREFIX)
            .context("test pipe did not use media prefix")?;
        assert!(build_workstation_pipe_name(WORKSTATION_MEDIA_PIPE_PREFIX, id).is_ok());

        assert!(WorkstationMedia::client(id, own_pid).is_err());
        assert!(WorkstationMedia::client(id, own_pid.wrapping_add(4)).is_err());

        if !crate::process::is_system() {
            assert!(WorkstationMedia::server().is_err());
        }
        Ok(())
    }

    #[test]
    fn workstation_confirmation_rejects_invalid_ids_and_ordinary_user_pipe() -> Result<()> {
        let own_pid = std::process::id();
        for bad in [
            "",
            "00000000-0000-0000-0000-000000000000",
            "{12345678-9ABC-4DEF-8012-3456789ABCDE}",
            r"\\.\pipe\Butterpollo.Workstation.Confirmation.12345678-9ABC-4DEF-8012-3456789ABCDE",
            r"..\12345678-9ABC-4DEF-8012-3456789ABCDE",
            "12345678/9ABC-4DEF-8012-3456789ABCDE",
        ] {
            assert!(
                Pipe::workstation_confirmation_server(bad).is_err(),
                "expected confirmation server rejection for {bad:?}"
            );
            assert!(
                Pipe::workstation_confirmation_client(bad, own_pid.wrapping_add(1)).is_err(),
                "expected confirmation client rejection for {bad:?}"
            );
        }
        assert!(Pipe::workstation_confirmation_client(SAMPLE_GUID, 0).is_err());
        assert!(Pipe::workstation_confirmation_client(SAMPLE_GUID, u32::MAX).is_err());
        assert!(Pipe::workstation_confirmation_client(SAMPLE_GUID, own_pid).is_err());

        let (server, full_name) = Pipe::server(WORKSTATION_CONFIRMATION_PIPE_PREFIX)?;
        let id = full_name
            .strip_prefix(WORKSTATION_CONFIRMATION_PIPE_PREFIX)
            .context("test pipe did not use confirmation prefix")?;
        assert!(build_workstation_pipe_name(WORKSTATION_CONFIRMATION_PIPE_PREFIX, id).is_ok());

        // Even with a valid GUID suffix on the dedicated confirmation prefix,
        // the client must reject a self-created ordinary user pipe.
        assert!(Pipe::workstation_confirmation_client(id, own_pid).is_err());
        assert!(Pipe::workstation_confirmation_client(id, own_pid.wrapping_add(4)).is_err());

        if !crate::process::is_system() {
            assert!(Pipe::workstation_confirmation_server(id).is_err());
            let own_sid = crate::process::own_sid()?;
            assert!(verify_pipe_security(raw(&server.0), &own_sid).is_err());
        }
        Ok(())
    }

    #[test]
    fn workstation_media_bounds_and_rejects_malformed_messages() -> Result<()> {
        assert!(validate_media_message_len(1).is_ok());
        assert!(validate_media_message_len(WORKSTATION_MEDIA_MESSAGE_LIMIT).is_ok());
        for bad in [0, WORKSTATION_MEDIA_MESSAGE_LIMIT + 1, usize::MAX] {
            assert!(validate_media_message_len(bad).is_err());
        }

        assert!(media_write_outcome(10, 10)?);
        assert!(!media_write_outcome(10, 0)?);
        assert!(media_write_outcome(10, 5).is_err());
        assert!(media_write_outcome(10, 11).is_err());

        assert!(validate_expected_peer_pid(1).is_ok());
        assert!(validate_expected_peer_pid(0).is_err());
        assert!(validate_expected_peer_pid(u32::MAX).is_err());

        assert_eq!(media_message_size(0, 0)?, None);
        assert_eq!(media_message_size(1, 1)?, Some(1));
        assert_eq!(
            media_message_size(
                WORKSTATION_MEDIA_MESSAGE_LIMIT as u32 + 1,
                WORKSTATION_MEDIA_MESSAGE_LIMIT as u32
            )?,
            Some(WORKSTATION_MEDIA_MESSAGE_LIMIT)
        );
        for (available, next_message) in [
            (0, 1),
            (10, 0),
            (10, 11),
            (
                WORKSTATION_MEDIA_MESSAGE_LIMIT as u32 + 1,
                WORKSTATION_MEDIA_MESSAGE_LIMIT as u32 + 1,
            ),
        ] {
            assert!(
                media_message_size(available, next_message).is_err(),
                "expected rejection for available={available} next={next_message}"
            );
        }
        Ok(())
    }

    #[test]
    fn workstation_media_pipe_round_trips_bounded_messages() -> Result<()> {
        fn assert_send<T: Send>() {}
        assert_send::<WorkstationMedia>();

        let (server_pipe, full_name) = Pipe::server(WORKSTATION_MEDIA_PIPE_PREFIX)?;
        let id = full_name
            .strip_prefix(WORKSTATION_MEDIA_PIPE_PREFIX)
            .context("test pipe did not use media prefix")?;
        assert!(build_workstation_pipe_name(WORKSTATION_MEDIA_PIPE_PREFIX, id).is_ok());

        let own_pid = std::process::id();
        let client_pipe = Pipe::client(&full_name, own_pid, WORKSTATION_MEDIA_PIPE_PREFIX)?;
        let server = WorkstationMedia(server_pipe);
        let client = WorkstationMedia(client_pipe);

        assert!(server.connected(0).is_err());
        assert!(server.connected(u32::MAX).is_err());
        assert!(server.connected(own_pid)?);
        assert!(server.try_receive()?.is_none());
        assert!(server.try_send(&[]).is_err());
        assert!(
            server
                .try_send(&vec![0u8; WORKSTATION_MEDIA_MESSAGE_LIMIT + 1])
                .is_err()
        );
        assert!(server.try_receive()?.is_none());

        assert!(server.try_send(&[7])?);
        assert_eq!(client.try_receive()?, Some(vec![7]));
        let small = vec![1, 2, 3, 4];
        assert!(client.try_send(&small)?);
        assert_eq!(server.try_receive()?, Some(small));

        let message = vec![9u8; 4096];
        let mut sent = 0;
        let mut blocked = false;
        for _ in 0..16 {
            if server.try_send(&message)? {
                sent += 1;
            } else {
                blocked = true;
                break;
            }
        }
        assert!(sent > 0, "expected at least one message to fit");
        assert!(blocked, "expected transient backpressure when pipe is full");
        let mut received = 0;
        while client.try_receive()?.is_some() {
            received += 1;
        }
        assert_eq!(received, sent);

        drop(client);
        assert!(server.try_receive().is_err());
        assert!(server.try_send(&[1]).is_err());
        Ok(())
    }
}

#[cfg(test)]
#[path = "../workstation/supervisor/pipe_tests.rs"]
mod pipe_tests;
