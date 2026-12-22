//! User token lookup, thread impersonation, and known-folder resolution.
use super::UserFolderError;
use std::{
    ffi::OsString,
    io,
    marker::PhantomData,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::PathBuf,
    sync::Arc,
};
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_TOKEN, HANDLE},
        Security::{ImpersonateLoggedOnUser, RevertToSelf},
        System::{Com::CoTaskMemFree, RemoteDesktop::WTSQueryUserToken},
        UI::Shell::{
            FOLDERID_Downloads, FOLDERID_LocalAppData, FOLDERID_RoamingAppData, KF_FLAG_DEFAULT,
            SHGetKnownFolderPath,
        },
    },
    core::{GUID, HRESULT},
};

/// A Win32 failure as the `io::Error` std would report, so callers can
/// match its kind (`StorageFull`, `AlreadyExists`, ...).
pub(crate) fn os_error(error: windows::core::Error) -> io::Error {
    let code = error.code().0 as u32;
    if code & 0xFFFF_0000 == 0x8007_0000 {
        io::Error::from_raw_os_error((code & 0xFFFF) as i32)
    } else {
        io::Error::other(error)
    }
}

/// This thread runs as the user until the guard drops, also when the work
/// fails or panics. Not `Send`: the impersonation belongs to this thread.
pub(crate) struct Impersonation(PhantomData<*const ()>);
impl Impersonation {
    pub(crate) fn begin(token: Option<&OwnedHandle>) -> io::Result<Option<Self>> {
        let Some(token) = token else { return Ok(None) };
        // SAFETY: token is an open primary token of the signed-in user; the
        // returned guard reverts the impersonation on this thread.
        unsafe { ImpersonateLoggedOnUser(HANDLE(token.as_raw_handle())) }.map_err(os_error)?;
        Ok(Some(Self(PhantomData)))
    }
}
impl Drop for Impersonation {
    fn drop(&mut self) {
        // SAFETY: ends the impersonation `begin` started on this thread.
        if let Err(error) = unsafe { RevertToSelf() } {
            tracing::error!("The host could not stop acting as the Windows user: {error}");
            // This thread would go on with the user's rights in place of the
            // host's, or with the host's where the user's were checked.
            std::process::abort();
        }
    }
}

/// Which Windows session holds the signed-in user when this process runs as
/// SYSTEM. A Session 0 service has no interactive user of its own, so it
/// falls back to the active physical console session. Session 0 and `u32::MAX`
/// (`0xFFFF_FFFF`, no active console) have no signed-in user.
pub(super) fn system_user_session(current: u32, console: u32) -> Option<u32> {
    let session = if current == 0 { console } else { current };
    (!matches!(session, 0 | u32::MAX)).then_some(session)
}

/// Optional Windows session ID and account SID pinning a file operation to one
/// verified signed-in user identity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExpectedUser {
    pub session_id: Option<u32>,
    pub account_sid: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UserIdentity {
    pub(super) session_id: u32,
    pub(super) account_sid: String,
}

impl UserIdentity {
    fn matches(&self, other: &Self) -> bool {
        self.session_id == other.session_id
            && self.account_sid.eq_ignore_ascii_case(&other.account_sid)
    }
}

pub(super) fn verify_expected_identity(
    observed: &UserIdentity,
    expected: &ExpectedUser,
) -> Result<(), UserFolderError> {
    if let Some(session_id) = expected.session_id
        && observed.session_id != session_id
    {
        return Err(UserFolderError::IdentityChanged);
    }
    if let Some(expected_sid) = expected.account_sid.as_deref()
        && !observed.account_sid.eq_ignore_ascii_case(expected_sid)
    {
        return Err(UserFolderError::IdentityChanged);
    }
    Ok(())
}

/// Capture one user token/identity once, verify it against `expected` and a
/// live `recheck` before running `run`, and re-verify continuity afterwards.
pub(super) fn run_with_continuity<Tok, T>(
    expected: &ExpectedUser,
    acquire: impl FnOnce() -> Result<(UserIdentity, Tok), UserFolderError>,
    mut recheck: impl FnMut() -> Result<UserIdentity, UserFolderError>,
    run: impl FnOnce(&Tok) -> T,
) -> Result<T, UserFolderError> {
    let (captured, token) = acquire()?;
    verify_expected_identity(&captured, expected)?;
    let before = recheck()?;
    if !before.matches(&captured) {
        return Err(UserFolderError::IdentityChanged);
    }
    let output = run(&token);
    let after = recheck()?;
    if !after.matches(&captured) {
        return Err(UserFolderError::IdentityChanged);
    }
    Ok(output)
}

fn query_session_token(session: u32) -> Result<OwnedHandle, UserFolderError> {
    let mut token = HANDLE::default();
    // SAFETY: token is a writable handle slot.
    let queried = unsafe { WTSQueryUserToken(session, &mut token) };
    match queried {
        // SAFETY: WTS returned an open token that only this OwnedHandle closes.
        Ok(()) => Ok(unsafe { OwnedHandle::from_raw_handle(token.0) }),
        Err(error) if no_signed_in_user(error.code()) => Err(UserFolderError::NoConsoleUser),
        Err(error) => Err(os_error(error).into()),
    }
}

fn resolve_system_session() -> Result<u32, UserFolderError> {
    let current = crate::process::current_session()
        .map_err(|error| io::Error::other(format!("{error:#}")))?;
    let console = if current == 0 {
        crate::process::console_session()
    } else {
        0
    };
    system_user_session(current, console).ok_or(UserFolderError::NoConsoleUser)
}

fn observe_live_identity(is_system: bool) -> Result<UserIdentity, UserFolderError> {
    if is_system {
        let session_id = resolve_system_session()?;
        let token = query_session_token(session_id)?;
        let account_sid = crate::process::token_user_sid(&token)
            .map_err(|error| io::Error::other(format!("{error:#}")))?;
        Ok(UserIdentity {
            session_id,
            account_sid,
        })
    } else {
        let session_id = crate::process::current_session()
            .map_err(|error| io::Error::other(format!("{error:#}")))?;
        let account_sid =
            crate::process::own_sid().map_err(|error| io::Error::other(format!("{error:#}")))?;
        Ok(UserIdentity {
            session_id,
            account_sid,
        })
    }
}

/// One captured Windows user token and verified `(session_id, account_sid)`
/// identity snapshot for a single file operation. All directory pinning,
/// directory reads, file opens, and upload staging share this single token and
/// fail closed if the active Windows session or user SID changes.
#[derive(Clone, Debug)]
pub struct UserContext {
    token: Option<Arc<OwnedHandle>>,
    identity: UserIdentity,
    is_system: bool,
}

impl UserContext {
    /// Capture one verified user token for the current session (or active
    /// console session when running as SYSTEM in Session 0) and bind it to
    /// `expected`.
    pub fn open(expected: &ExpectedUser) -> Result<Self, UserFolderError> {
        let is_system = crate::process::is_system();
        let (identity, token) = if is_system {
            let session_id = resolve_system_session()?;
            if let Some(expected_session) = expected.session_id
                && session_id != expected_session
            {
                return Err(UserFolderError::IdentityChanged);
            }
            let token = query_session_token(session_id)?;
            let account_sid = crate::process::token_user_sid(&token)
                .map_err(|error| io::Error::other(format!("{error:#}")))?;
            (
                UserIdentity {
                    session_id,
                    account_sid,
                },
                Some(Arc::new(token)),
            )
        } else {
            let session_id = crate::process::current_session()
                .map_err(|error| io::Error::other(format!("{error:#}")))?;
            if let Some(expected_session) = expected.session_id
                && session_id != expected_session
            {
                return Err(UserFolderError::IdentityChanged);
            }
            let token = standard_user(crate::process::standard_user_token())?.map(Arc::new);
            let account_sid = match token.as_deref() {
                Some(tok) => crate::process::token_user_sid(tok),
                None => crate::process::own_sid(),
            }
            .map_err(|error| io::Error::other(format!("{error:#}")))?;
            (
                UserIdentity {
                    session_id,
                    account_sid,
                },
                token,
            )
        };
        verify_expected_identity(&identity, expected)?;
        let ctx = Self {
            token,
            identity,
            is_system,
        };
        ctx.verify()?;
        Ok(ctx)
    }

    /// Capture one verified user token for the currently signed-in session.
    pub fn current() -> Result<Self, UserFolderError> {
        Self::open(&ExpectedUser::default())
    }

    /// Confirm that the live Windows session and user SID still match the
    /// identity captured when this context was opened.
    pub fn verify(&self) -> Result<(), UserFolderError> {
        let live = observe_live_identity(self.is_system)?;
        if !live.matches(&self.identity) {
            return Err(UserFolderError::IdentityChanged);
        }
        Ok(())
    }

    /// Execute `work` inside one impersonation scope using this context's
    /// single captured token, verifying identity continuity before and after.
    pub fn run<T>(&self, work: impl FnOnce() -> T) -> Result<T, UserFolderError> {
        let expected = ExpectedUser {
            session_id: Some(self.identity.session_id),
            account_sid: Some(self.identity.account_sid.clone()),
        };
        run_with_continuity(
            &expected,
            || Ok((self.identity.clone(), self.token.as_deref())),
            || observe_live_identity(self.is_system),
            |token| as_token(*token, work),
        )?
    }

    pub(crate) fn token_arc(&self) -> Option<Arc<OwnedHandle>> {
        self.token.clone()
    }
}

/// The token files are opened with: the user signed in to the host's
/// session when the host runs as SYSTEM (falling back to the active console
/// session when running in Session 0), the same user without administrator
/// rights when it runs elevated, and none when the host already is that user.
pub(crate) fn user_token() -> Result<Option<OwnedHandle>, UserFolderError> {
    if !crate::process::is_system() {
        return standard_user(crate::process::standard_user_token());
    }
    let session = resolve_system_session()?;
    query_session_token(session).map(Some)
}

/// The elevated host's token of its user without administrator rights, with
/// a missing desktop shell as [`UserFolderError::NoUserShell`].
pub(super) fn standard_user(
    token: anyhow::Result<Option<OwnedHandle>>,
) -> Result<Option<OwnedHandle>, UserFolderError> {
    token.map_err(|error| {
        if error.downcast_ref::<crate::process::NoShell>().is_some() {
            return UserFolderError::NoUserShell;
        }
        io::Error::other(format!(
            "file transfer cannot act as the Windows user without administrator rights: {error:#}"
        ))
        .into()
    })
}

/// Runs `work` on this thread as the user (see [`UserContext`]), so Windows
/// checks what it opens, follows and replaces against the user's rights, not
/// the host's: a link the user put in a folder of theirs leads nowhere the
/// user could not reach anyway. With nobody to act as, or if the signed-in
/// user identity changes before or during `work`, it fails closed.
pub fn as_user<T>(work: impl FnOnce() -> T) -> Result<T, UserFolderError> {
    UserContext::current()?.run(work)
}

/// [`as_user`] with `token`, or as the host without one. The impersonation
/// ends when `work` returns or panics.
pub(crate) fn as_token<T>(
    token: Option<&OwnedHandle>,
    work: impl FnOnce() -> T,
) -> Result<T, UserFolderError> {
    let _user = Impersonation::begin(token)?;
    Ok(work())
}

/// Runs `work` on this thread as the user signed in to the host's session
/// when the host runs as SYSTEM, for what Windows keeps per user. Otherwise,
/// or with nobody signed in, it runs as the host.
pub fn as_session_user<T>(work: impl FnOnce() -> T) -> io::Result<T> {
    let token = if crate::process::is_system() {
        match user_token() {
            Ok(token) => token,
            Err(UserFolderError::NoConsoleUser) => None,
            Err(UserFolderError::Io(error)) => return Err(error),
            Err(error) => return Err(io::Error::other(error.to_string())),
        }
    } else {
        None
    };
    let _user = Impersonation::begin(token.as_ref())?;
    Ok(work())
}

/// How `WTSQueryUserToken` says the session has no user: ERROR_NO_TOKEN
/// at the sign-in screen, ERROR_FILE_NOT_FOUND when the session is gone.
pub(crate) fn no_signed_in_user(code: HRESULT) -> bool {
    code == HRESULT::from_win32(ERROR_NO_TOKEN.0)
        || code == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0)
}

/// The user's Downloads folder, wherever they moved it.
pub(super) fn downloads(token: Option<&OwnedHandle>) -> Result<PathBuf, UserFolderError> {
    known_folder(&FOLDERID_Downloads, token)
}

/// The roaming AppData folder of the user signed in to the host's session
/// (see [`user_token`]), where Nucleus Co-op keeps the user's game list.
pub fn roaming_app_data() -> Result<PathBuf, UserFolderError> {
    let token = user_token()?;
    known_folder(&FOLDERID_RoamingAppData, token.as_ref())
}

/// The real `AppData\Local` (`FOLDERID_LocalAppData`, wherever it was
/// redirected) of the account signed in at this PC's screen when this
/// process is SYSTEM, else of this process's own account. None when nobody is
/// signed in at the screen.
pub fn console_local_app_data() -> anyhow::Result<Option<PathBuf>> {
    use anyhow::Context;
    let token = if crate::process::is_system() {
        let mut token = HANDLE::default();
        // SAFETY: `token` is a writable handle slot.
        match unsafe { WTSQueryUserToken(crate::process::console_session(), &mut token) } {
            // SAFETY: WTS returned an open token that only this OwnedHandle closes.
            Ok(()) => Some(unsafe { OwnedHandle::from_raw_handle(token.0) }),
            Err(error) if no_signed_in_user(error.code()) => return Ok(None),
            Err(error) => {
                return Err(error).context("reading the account signed in at this PC's screen");
            }
        }
    } else {
        None
    };
    known_folder(&FOLDERID_LocalAppData, token.as_ref())
        .map(Some)
        .map_err(|error| anyhow::anyhow!("reading AppData\\Local: {error}"))
}

/// The known folder `id` of the user `token` names, or of the host's user.
pub(crate) fn known_folder(
    id: &GUID,
    token: Option<&OwnedHandle>,
) -> Result<PathBuf, UserFolderError> {
    let token = token.map(|token| HANDLE(token.as_raw_handle()));
    // SAFETY: the token stays open for the call; the string Windows returns
    // is copied, then freed once.
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, token).map_err(os_error)?;
        let copy = OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0 as *const _));
        Ok(PathBuf::from(copy))
    }
}
