//! Folder trust verification, ownership checks and ACL helpers for Rubylight setup.
use super::{run, system32};
use anyhow::{Context, Result, ensure};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use windows::{
    Win32::{Foundation::ERROR_FILE_NOT_FOUND, Security::PSID},
    core::{HSTRING, PCWSTR, PWSTR},
};

/// Why a folder fails [`trusted_folder`] when someone other than
/// Administrators, SYSTEM or TrustedInstaller may have made or changed it: a
/// link in it, or another owner. Errors reading the folder are not one.
#[derive(Debug)]
pub struct Untrusted(pub(super) String);
impl std::fmt::Display for Untrusted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Untrusted {}
pub fn trusted_folder(folder: &Path) -> Result<()> {
    if let Err(error) = std::fs::symlink_metadata(folder) {
        return if error.kind() == std::io::ErrorKind::NotFound {
            Ok(())
        } else {
            Err(error.into())
        };
    }
    no_reparse_points(folder)?;
    trusted_owner(folder, false)?;
    if let Some(writer) = other_writer(folder)? {
        return Err(Untrusted(format!(
            "{} may be changed by {writer}, not only Administrators, SYSTEM or TrustedInstaller",
            folder.display()
        ))
        .into());
    }
    Ok(())
}
/// [`trusted_folder`] for an existing `folder` and everything in it, which
/// also no one else may change or add to: the owner of any entry can change
/// its permissions back, and anyone they let write can plant settings. A
/// missing `folder` is an error. Of each folder in `opaque` (which the host
/// lets users write into and checks itself) only the folder is checked.
/// Entries setup may not read count as untrusted too. An entry removed
/// after its folder was listed (the running host replaces its files) is
/// skipped: nothing of it is left, and only the trusted can add to a folder
/// that passed.
pub fn trusted_tree(folder: &Path, opaque: &[PathBuf]) -> Result<()> {
    let mut pending = vec![folder.to_path_buf()];
    while let Some(path) = pending.pop() {
        match trusted_entry(&path, opaque) {
            Ok(entries) => pending.extend(entries),
            Err(error) if path != folder && vanished(&path, &error) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
/// One entry of [`trusted_tree`] checked, returning the entries in it to
/// check next.
fn trusted_entry(path: &Path, opaque: &[PathBuf]) -> Result<Vec<PathBuf>> {
    use std::os::windows::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_attributes() & 0x400 != 0 {
        return Err(Untrusted(format!("{} is a reparse point", path.display())).into());
    }
    let checked = trusted_owner(path, false)
        .and_then(|()| other_writer(path))
        .and_then(|writer| match writer {
            Some(writer) => Err(Untrusted(format!(
                "{} may be changed by {writer}, not only Administrators, SYSTEM or TrustedInstaller",
                path.display()
            ))
            .into()),
            None => Ok(()),
        });
    match checked {
        Ok(()) if metadata.is_dir() && !listed(path, opaque) => std::fs::read_dir(path)
            .and_then(|entries| {
                entries
                    .map(|entry| entry.map(|entry| entry.path()))
                    .collect::<std::io::Result<Vec<_>>>()
            })
            .map_err(|error| denied_is_untrusted(error.into(), path)),
        Ok(()) => Ok(Vec::new()),
        Err(error) => Err(denied_is_untrusted(error, path)),
    }
}
/// Whether `path` is one of `folders`, by name as Windows compares them.
fn listed(path: &Path, folders: &[PathBuf]) -> bool {
    folders
        .iter()
        .any(|folder| folder.as_os_str().eq_ignore_ascii_case(path.as_os_str()))
}
/// Whether `error`, about `path`, came from `path` being gone, which it
/// still is: not-found alone may also come from a path too long for the
/// calls that read permissions.
pub(super) fn vanished(path: &Path, error: &anyhow::Error) -> bool {
    not_found(error)
        && std::fs::symlink_metadata(path)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}
pub(super) fn not_found(error: &anyhow::Error) -> bool {
    use windows::Win32::Foundation::ERROR_PATH_NOT_FOUND;
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            || cause
                .downcast_ref::<windows::core::Error>()
                .is_some_and(|e| {
                    e.code() == ERROR_FILE_NOT_FOUND.to_hresult()
                        || e.code() == ERROR_PATH_NOT_FOUND.to_hresult()
                })
    })
}
/// An entry setup may not read: whoever owns it denied Administrators.
fn denied_is_untrusted(error: anyhow::Error, path: &Path) -> anyhow::Error {
    let denied = error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
            || cause
                .downcast_ref::<windows::core::Error>()
                .is_some_and(|e| e.code() == windows::Win32::Foundation::E_ACCESSDENIED)
    });
    if denied {
        Untrusted(format!("{} may not be read: {error:#}", path.display())).into()
    } else {
        error
    }
}
/// The first account other than SYSTEM, Administrators or TrustedInstaller
/// (or the creator or owner, both trusted here) that `path`'s permissions
/// let change it or add to it.
pub(crate) fn other_writer(path: &Path) -> Result<Option<String>> {
    use windows::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::{Authorization::*, *},
    };
    // Reading, executing and synchronizing, as specific or generic rights.
    const READING: u32 = 0x1200a9 | 0x8000_0000 | 0x2000_0000;
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: dacl and its entries point into descriptor until it is freed once below.
    unsafe {
        GetNamedSecurityInfoW(
            &HSTRING::from(path.as_os_str()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            &mut descriptor,
        )
        .ok()?;
        let result = (|| -> Result<Option<String>> {
            if dacl.is_null() {
                return Ok(Some("everyone (it has no permission list)".into()));
            }
            let mut size = ACL_SIZE_INFORMATION::default();
            GetAclInformation(
                dacl,
                (&raw mut size).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )?;
            for index in 0..size.AceCount {
                let mut ace = std::ptr::null_mut();
                GetAce(dacl, index, &mut ace)?;
                let header = &*ace.cast::<ACE_HEADER>();
                match header.AceType {
                    // Allowed.
                    0 => {}
                    // Denied, plainly or for an object or a callback.
                    1 | 6 | 10 | 12 => continue,
                    other => return Ok(Some(format!("an access entry of type {other}"))),
                }
                if usize::from(header.AceSize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>() {
                    return Ok(Some("a truncated access entry".into()));
                }
                let mask = (&raw const (*ace.cast::<ACCESS_ALLOWED_ACE>()).Mask).read();
                if mask & !READING == 0 {
                    continue;
                }
                let sid = PSID(
                    ace.cast::<u8>()
                        .add(std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart))
                        .cast(),
                );
                if !trusted_dacl_sid(sid) {
                    return Ok(Some(account_name(sid)));
                }
            }
            Ok(None)
        })();
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        result.with_context(|| format!("reading the permissions of {}", path.display()))
    }
}
/// `sid` in string form (`S-1-...`), if Windows can format it.
///
/// # Safety
/// `sid` must point to a valid SID.
unsafe fn sid_string(sid: PSID) -> Option<String> {
    use windows::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::Authorization::ConvertSidToStringSidW,
    };
    let mut text = PWSTR::null();
    // SAFETY: the caller ensures `sid` is valid; `text` is freed once below after it is read.
    unsafe {
        let formatted = ConvertSidToStringSidW(sid, &mut text)
            .ok()
            .and_then(|()| text.to_string().ok());
        if !text.is_null() {
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        }
        formatted
    }
}
/// Whether `sid` is TrustedInstaller's service SID.
///
/// # Safety
/// `sid` must point to a valid SID.
unsafe fn trusted_installer(sid: PSID) -> bool {
    // SAFETY: the caller ensures `sid` is valid.
    unsafe { sid_string(sid) }.is_some_and(|sid| sid == crate::acl::TRUSTED_INSTALLER)
}
/// Whether an allow ACE for `sid` is acceptable in a restricted folder or
/// ancestor DACL: SYSTEM, Administrators, Creator Owner/Rights,
/// TrustedInstaller, or an AppContainer package/capability SID
/// (`S-1-15-2-…`, `S-1-15-3-…`), which never grants rights on its own.
///
/// # Safety
/// `sid` must point to a valid SID.
unsafe fn trusted_dacl_sid(sid: PSID) -> bool {
    use windows::Win32::Security::{
        IsWellKnownSid, WinBuiltinAdministratorsSid, WinCreatorOwnerRightsSid, WinCreatorOwnerSid,
        WinLocalSystemSid,
    };
    // SAFETY: the caller ensures `sid` is valid.
    unsafe {
        [
            WinLocalSystemSid,
            WinBuiltinAdministratorsSid,
            WinCreatorOwnerSid,
            WinCreatorOwnerRightsSid,
        ]
        .into_iter()
        .any(|known| IsWellKnownSid(sid, known).as_bool())
            || sid_string(sid).is_some_and(|text| {
                text == crate::acl::TRUSTED_INSTALLER || !crate::acl::grants_alone(&text)
            })
    }
}
pub fn trusted_ancestors(folder: &Path) -> Result<()> {
    trusted_parents(folder)?;
    trusted_folder(folder)
}
pub fn trusted_parents(folder: &Path) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    for ancestor in folder
        .ancestors()
        .skip(1)
        .filter(|p| !p.as_os_str().is_empty())
    {
        let metadata = match std::fs::symlink_metadata(ancestor) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        ensure!(
            metadata.file_attributes() & 0x400 == 0,
            "{} is a reparse point",
            ancestor.display()
        );
        let drive_root = ancestor.parent().is_none();
        let sys_root = system_drive_root(ancestor);
        trusted_owner(ancestor, sys_root)?;
        if let Some(writer) = parent_mutator(ancestor, drive_root, sys_root)? {
            return Err(Untrusted(format!(
                "{} may be renamed or modified by {writer}, not only Administrators, SYSTEM or TrustedInstaller",
                ancestor.display()
            ))
            .into());
        }
    }
    Ok(())
}

/// Checks whether a non-trusted principal holds effective rights on an ancestor
/// directory that allow renaming/deleting the ancestor or its children, or
/// taking over its ACL. Skips `INHERIT_ONLY_ACE` entries (such as `C:\`'s
/// `(OI)(CI)(IO)(M)` for Authenticated Users, which do not apply to `C:\` itself),
/// allows `C:\ProgramData`'s `FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY` grants, and
/// skips AppContainer package/capability SIDs (`S-1-15-2-…`, `S-1-15-3-…`),
/// which Windows 11 places on `C:\` and which never grant rights on their own.
pub(super) fn parent_mutator(
    path: &Path,
    drive_root: bool,
    administrator_accounts: bool,
) -> Result<Option<String>> {
    use windows::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::{Authorization::*, *},
    };
    const FILE_DELETE_CHILD: u32 = 0x0000_0040;
    const DELETE_RIGHT: u32 = 0x0001_0000;
    const WRITE_DAC_RIGHT: u32 = 0x0004_0000;
    const WRITE_OWNER_RIGHT: u32 = 0x0008_0000;
    const GENERIC_WRITE_RIGHT: u32 = 0x4000_0000;
    const GENERIC_ALL_RIGHT: u32 = 0x1000_0000;
    let dangerous = if drive_root {
        FILE_DELETE_CHILD | WRITE_DAC_RIGHT | WRITE_OWNER_RIGHT | GENERIC_ALL_RIGHT
    } else {
        DELETE_RIGHT
            | FILE_DELETE_CHILD
            | WRITE_DAC_RIGHT
            | WRITE_OWNER_RIGHT
            | GENERIC_WRITE_RIGHT
            | GENERIC_ALL_RIGHT
    };
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `dacl` and its entries point into `descriptor` until `LocalFree` runs below.
    unsafe {
        GetNamedSecurityInfoW(
            &HSTRING::from(path.as_os_str()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            &mut descriptor,
        )
        .ok()?;
        let result = (|| -> Result<Option<String>> {
            if dacl.is_null() {
                return Ok(Some("everyone (it has no permission list)".into()));
            }
            let mut size = ACL_SIZE_INFORMATION::default();
            GetAclInformation(
                dacl,
                (&raw mut size).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )?;
            for index in 0..size.AceCount {
                let mut ace = std::ptr::null_mut();
                GetAce(dacl, index, &mut ace)?;
                let header = &*ace.cast::<ACE_HEADER>();
                if header.AceFlags & (INHERIT_ONLY_ACE.0 as u8) != 0 {
                    continue;
                }
                match header.AceType {
                    // ACCESS_ALLOWED_ACE_TYPE
                    0 => {}
                    // Deny ACEs
                    1 | 6 | 10 | 12 => continue,
                    other => return Ok(Some(format!("an access entry of type {other}"))),
                }
                if usize::from(header.AceSize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>() {
                    return Ok(Some("a truncated access entry".into()));
                }
                let mask = (&raw const (*ace.cast::<ACCESS_ALLOWED_ACE>()).Mask).read();
                if mask & dangerous == 0 {
                    continue;
                }
                let sid = PSID(
                    ace.cast::<u8>()
                        .add(std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart))
                        .cast(),
                );
                let trusted = trusted_dacl_sid(sid)
                    || (administrator_accounts && administrator_account(sid).unwrap_or(false));
                if !trusted {
                    return Ok(Some(account_name(sid)));
                }
            }
            Ok(None)
        })();
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        result.with_context(|| format!("reading the permissions of {}", path.display()))
    }
}
/// Whether `folder` belongs to Administrators, SYSTEM or TrustedInstaller,
/// or, with `administrator_accounts`, to an account in the local
/// Administrators group: for the system drive's root, which a "take
/// ownership" tweak can give to its administrator and setup must not change.
pub(super) fn trusted_owner(folder: &Path, administrator_accounts: bool) -> Result<()> {
    use windows::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::{Authorization::*, *},
    };
    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the owner SID points into descriptor until it is freed once below.
    unsafe {
        GetNamedSecurityInfoW(
            &HSTRING::from(folder.as_os_str()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            &mut descriptor,
        )
        .ok()?;
        let trusted = IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool()
            || IsWellKnownSid(owner, WinLocalSystemSid).as_bool()
            || trusted_installer(owner);
        let result = if trusted {
            Ok(())
        } else {
            match administrator_accounts.then(|| administrator_account(owner)) {
                Some(Ok(true)) => Ok(()),
                Some(Err(error)) => Err(error.context(format!(
                    "{} is owned by {}; reading the Administrators group",
                    folder.display(),
                    account_name(owner)
                ))),
                _ => Err(Untrusted(format!(
                    "{} must be owned by Administrators, SYSTEM or TrustedInstaller{}, not {}",
                    folder.display(),
                    if administrator_accounts {
                        " or an administrator's account"
                    } else {
                        ""
                    },
                    account_name(owner)
                ))
                .into()),
            }
        };
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        result
    }
}
/// Whether `folder` is the root of the drive Windows runs from (by
/// GetSystemDirectoryW, not the environment). Whoever owns that root can
/// already swap Program Files and every service in it, so trusting its owner
/// adds nothing; another drive's owner would gain Rubylight's service alone.
pub(super) fn system_drive_root(folder: &Path) -> bool {
    use std::path::{Component, Prefix};
    fn letter(component: Option<Component>) -> Option<u8> {
        match component {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    Some(letter.to_ascii_uppercase())
                }
                _ => None,
            },
            _ => None,
        }
    }
    let mut buffer = [0u16; 260];
    // SAFETY: the buffer is live and writable for its whole length.
    let length = unsafe {
        windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut buffer))
    } as usize;
    if length == 0 || length >= buffer.len() {
        return false;
    }
    let system = PathBuf::from(String::from_utf16_lossy(&buffer[..length]));
    let mut parts = folder.components();
    let drive = letter(parts.next());
    drive.is_some()
        && drive == letter(system.components().next())
        && parts.next() == Some(Component::RootDir)
        && parts.next().is_none()
}
/// Whether `account` is listed in the local Administrators group.
///
/// netapi32 is loaded from System32 at run time: as an import, Windows would
/// look for it beside setup.exe first (in Downloads), and run a planted copy
/// as administrator.
///
/// # Safety
/// `account` must point to a valid SID.
pub(super) unsafe fn administrator_account(account: PSID) -> Result<bool> {
    use windows::{
        Win32::{
            Foundation::{FreeLibrary, HLOCAL, LocalFree},
            Security::{Authorization::ConvertStringSidToSidW, EqualSid},
            System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        },
        core::s,
    };
    type GetMembers = unsafe extern "system" fn(
        PCWSTR,
        PCWSTR,
        u32,
        *mut *mut u8,
        u32,
        *mut u32,
        *mut u32,
        *mut usize,
    ) -> u32;
    type BufferFree = unsafe extern "system" fn(*const std::ffi::c_void) -> u32;
    // LOCALGROUP_MEMBERS_INFO_0
    #[repr(C)]
    struct Member {
        sid: PSID,
    }
    // The group's name is translated ("Administratoren"); look it up by SID.
    let mut group = PSID::default();
    // SAFETY: `group` is freed once below, the member list once with
    // NetApiBufferFree and the library once after both functions are done;
    // the signatures are those of lmaccess.h and lmapibuf.h.
    unsafe {
        ConvertStringSidToSidW(&HSTRING::from("S-1-5-32-544"), &mut group)?;
        let name = lookup_account(group);
        let _ = LocalFree(Some(HLOCAL(group.0)));
        let (_, name) = name.context("looking up the Administrators group")?;
        let name = HSTRING::from(name);
        let library = LoadLibraryExW(
            &HSTRING::from("netapi32.dll"),
            None,
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
        .context("loading netapi32.dll")?;
        let result = (|| -> Result<bool> {
            let get_members: GetMembers = std::mem::transmute(
                GetProcAddress(library, s!("NetLocalGroupGetMembers"))
                    .context("netapi32.dll has no NetLocalGroupGetMembers")?,
            );
            let free: BufferFree = std::mem::transmute(
                GetProcAddress(library, s!("NetApiBufferFree"))
                    .context("netapi32.dll has no NetApiBufferFree")?,
            );
            let mut members: *mut u8 = std::ptr::null_mut();
            let (mut read, mut total) = (0u32, 0u32);
            let status = get_members(
                PCWSTR::null(),
                PCWSTR(name.as_ptr()),
                0,
                &mut members,
                u32::MAX,
                &mut read,
                &mut total,
                std::ptr::null_mut(),
            );
            let listed = status == 0
                && !members.is_null()
                && std::slice::from_raw_parts(members.cast::<Member>(), read as usize)
                    .iter()
                    .any(|member| EqualSid(member.sid, account).is_ok());
            if !members.is_null() {
                free(members.cast());
            }
            ensure!(status == 0, "NetLocalGroupGetMembers failed ({status})");
            Ok(listed)
        })();
        let _ = FreeLibrary(library);
        result
    }
}
/// `DOMAIN\name` for an account, or its SID when it has none (an account
/// deleted since, or one from an earlier Windows installation).
///
/// # Safety
/// `account` must point to a valid SID.
unsafe fn account_name(account: PSID) -> String {
    use windows::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::Authorization::ConvertSidToStringSidW,
    };
    // SAFETY: the caller's SID is only read; the SID text is freed once.
    unsafe {
        if let Ok((domain, name)) = lookup_account(account) {
            return if domain.is_empty() {
                name
            } else {
                format!("{domain}\\{name}")
            };
        }
        let mut text = PWSTR::null();
        if ConvertSidToStringSidW(account, &mut text).is_err() {
            return "an unknown account".into();
        }
        let sid = text.to_string().unwrap_or_default();
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        sid
    }
}
/// The domain and name of an account.
///
/// # Safety
/// `account` must point to a valid SID.
unsafe fn lookup_account(account: PSID) -> Result<(String, String)> {
    use windows::Win32::Security::{LookupAccountSidW, SID_NAME_USE};
    let (mut name, mut domain) = ([0u16; 256], [0u16; 256]);
    let (mut name_len, mut domain_len) = (name.len() as u32, domain.len() as u32);
    let mut kind = SID_NAME_USE::default();
    // SAFETY: both buffers are as long as the lengths passed with them.
    unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            account,
            Some(PWSTR(name.as_mut_ptr())),
            &mut name_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_len,
            &mut kind,
        )?;
    }
    Ok((
        String::from_utf16_lossy(&domain[..domain_len as usize]),
        String::from_utf16_lossy(&name[..name_len as usize]),
    ))
}
pub fn no_reparse_points(folder: &Path) -> Result<()> {
    no_reparse_points_except(folder, &[])
}
/// Ensure no existing ancestor directory of `path` is a reparse point.
pub fn no_reparse_ancestors(path: &Path) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    for ancestor in path
        .ancestors()
        .skip(1)
        .filter(|p| !p.as_os_str().is_empty())
    {
        match std::fs::symlink_metadata(ancestor) {
            Ok(metadata) => {
                if metadata.file_attributes() & 0x400 != 0 {
                    return Err(
                        Untrusted(format!("{} is a reparse point", ancestor.display())).into(),
                    );
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
/// [`no_reparse_points`], looking at each folder in `opaque` but not into it.
fn no_reparse_points_except(folder: &Path, opaque: &[PathBuf]) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    let mut pending = vec![folder.to_path_buf()];
    while let Some(path) = pending.pop() {
        let metadata = std::fs::symlink_metadata(&path)?;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(Untrusted(format!("{} is a reparse point", path.display())).into());
        }
        if metadata.is_dir() && !listed(&path, opaque) {
            for entry in std::fs::read_dir(&path)? {
                pending.push(entry?.path());
            }
        }
    }
    Ok(())
}
/// Limit a folder to SYSTEM and Administrators (and, if `users_read`, read
/// access for users), replacing the owner and the entire permission list.
pub fn restrict(folder: &Path, users_read: bool) -> Result<()> {
    restrict_except(folder, users_read, &[])
}
/// Enable `SeTakeOwnershipPrivilege`, `SeBackupPrivilege`, and `SeRestorePrivilege`
/// on the current process token for the duration of this guard, restoring any
/// privilege that transitioned from disabled to enabled on drop so child processes
/// never inherit extra privileges.
struct ScopedPrivileges {
    token: Option<windows::Win32::Foundation::HANDLE>,
    restore_disabled: Vec<windows::Win32::Foundation::LUID>,
}

impl ScopedPrivileges {
    fn acquire() -> Self {
        use windows::Win32::{
            Foundation::{CloseHandle, HANDLE, LUID},
            Security::{
                AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_BACKUP_NAME,
                SE_PRIVILEGE_ENABLED, SE_RESTORE_NAME, SE_TAKE_OWNERSHIP_NAME,
                TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
            },
            System::Threading::{GetCurrentProcess, OpenProcessToken},
        };
        let mut token = HANDLE::default();
        // SAFETY: `GetCurrentProcess()` is a pseudo-handle; `token` is closed in `Drop`.
        unsafe {
            if OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                &mut token,
            )
            .is_err()
            {
                return Self {
                    token: None,
                    restore_disabled: Vec::new(),
                };
            }
            let mut restore_disabled = Vec::new();
            for name in [SE_TAKE_OWNERSHIP_NAME, SE_BACKUP_NAME, SE_RESTORE_NAME] {
                let mut luid = LUID::default();
                if LookupPrivilegeValueW(PCWSTR::null(), name, &mut luid).is_err() {
                    continue;
                }
                let privileges = TOKEN_PRIVILEGES {
                    PrivilegeCount: 1,
                    Privileges: [LUID_AND_ATTRIBUTES {
                        Luid: luid,
                        Attributes: SE_PRIVILEGE_ENABLED,
                    }],
                };
                let mut previous = TOKEN_PRIVILEGES::default();
                let mut return_len = 0u32;
                if AdjustTokenPrivileges(
                    token,
                    false,
                    Some(&privileges),
                    std::mem::size_of::<TOKEN_PRIVILEGES>() as u32,
                    Some(&mut previous),
                    Some(&mut return_len),
                )
                .is_ok()
                    && previous.PrivilegeCount == 1
                    && (previous.Privileges[0].Attributes.0 & SE_PRIVILEGE_ENABLED.0) == 0
                {
                    restore_disabled.push(luid);
                }
            }
            if restore_disabled.is_empty() {
                let _ = CloseHandle(token);
                return Self {
                    token: None,
                    restore_disabled,
                };
            }
            Self {
                token: Some(token),
                restore_disabled,
            }
        }
    }
}

impl Drop for ScopedPrivileges {
    fn drop(&mut self) {
        use windows::Win32::{
            Foundation::CloseHandle,
            Security::{
                AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, TOKEN_PRIVILEGES,
                TOKEN_PRIVILEGES_ATTRIBUTES,
            },
        };
        if let Some(token) = self.token.take() {
            // SAFETY: `token` came from `OpenProcessToken` and each LUID was enabled above;
            // disable them before closing `token` once.
            unsafe {
                for luid in self.restore_disabled.drain(..) {
                    let privileges = TOKEN_PRIVILEGES {
                        PrivilegeCount: 1,
                        Privileges: [LUID_AND_ATTRIBUTES {
                            Luid: luid,
                            Attributes: TOKEN_PRIVILEGES_ATTRIBUTES(0),
                        }],
                    };
                    let _ = AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None);
                }
                let _ = CloseHandle(token);
            }
        }
    }
}

fn is_permission_denied(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
            || cause
                .downcast_ref::<windows::core::Error>()
                .is_some_and(|e| e.code() == windows::Win32::Foundation::E_ACCESSDENIED)
    })
}

/// [`restrict`] for a folder holding the folders in `opaque`, which the host
/// lets users write into: links in them are no error, only a link in their
/// place. The new permissions reach no further than a folder with its own,
/// as the host gives these, and Windows carries them through no link either
/// (measured on Windows 11 with junctions and folder symbolic links).
pub fn restrict_except(folder: &Path, users_read: bool, opaque: &[PathBuf]) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    let mut deferred_reparse_check = false;
    if let Err(error) = no_reparse_points_except(folder, opaque) {
        if is_permission_denied(&error) {
            // Administrators were removed from `folder`'s DACL: ensure `folder`
            // itself is not a reparse point before taking ownership and fixing
            // its DACL, then verify its children immediately afterwards.
            let meta = std::fs::symlink_metadata(folder)?;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(Untrusted(format!("{} is a reparse point", folder.display())).into());
            }
            deferred_reparse_check = true;
        } else {
            return Err(error);
        }
    }
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree},
        Security::{Authorization::*, *},
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle, OPEN_EXISTING,
            READ_CONTROL, WRITE_DAC, WRITE_OWNER,
        },
    };
    struct OwnedWinHandle(HANDLE);
    impl Drop for OwnedWinHandle {
        fn drop(&mut self) {
            // SAFETY: `self.0` came from `CreateFileW` and is closed once here.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
    let _priv_guard = ScopedPrivileges::acquire();
    let sddl = restricted_sddl(users_read);
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let target = HSTRING::from(folder.as_os_str());
    // SAFETY: descriptor owns the SID and ACL until LocalFree after the last call.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(sddl),
            1,
            &mut descriptor,
            None,
        )?;
        let result = (|| -> Result<()> {
            let mut owner = PSID::default();
            let mut defaulted = windows::core::BOOL(0);
            let mut present = windows::core::BOOL(0);
            let mut dacl = std::ptr::null_mut();
            GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted)?;
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)?;
            let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
            let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
            // Pin `folder` without `FILE_SHARE_DELETE` and with `FILE_FLAG_OPEN_REPARSE_POINT`
            // so a non-admin owner cannot swap `folder` for a junction between inspection and
            // owner/DACL updates.
            let owner_handle = OwnedWinHandle(CreateFileW(
                &target,
                WRITE_OWNER.0 | FILE_READ_ATTRIBUTES.0,
                share,
                None,
                OPEN_EXISTING,
                flags,
                None,
            )?);
            let mut owner_info = BY_HANDLE_FILE_INFORMATION::default();
            GetFileInformationByHandle(owner_handle.0, &mut owner_info)?;
            if owner_info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                return Err(Untrusted(format!("{} is a reparse point", folder.display())).into());
            }
            let file_id = (
                owner_info.dwVolumeSerialNumber,
                owner_info.nFileIndexHigh,
                owner_info.nFileIndexLow,
            );
            // Take ownership first (using SeTakeOwnershipPrivilege) so Administrators
            // gain implicit WRITE_DAC even when stripped from the existing DACL.
            SetSecurityInfo(
                owner_handle.0,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                Some(owner),
                None,
                None,
                None,
            )
            .ok()?;
            // Keep `owner_handle` open (no `FILE_SHARE_DELETE`) while opening the `WRITE_DAC`
            // handle and confirm both handles refer to the exact same non-reparse object.
            // `READ_CONTROL` is required by `SetSecurityInfo` on `SE_FILE_OBJECT` when setting
            // a protected DACL so Windows can read the existing control bits/ACEs for
            // inheritance propagation; as the new owner, Administrators implicitly hold both
            // `READ_CONTROL` and `WRITE_DAC`.
            let dacl_handle = OwnedWinHandle(CreateFileW(
                &target,
                WRITE_DAC.0 | READ_CONTROL.0 | FILE_READ_ATTRIBUTES.0,
                share,
                None,
                OPEN_EXISTING,
                flags,
                None,
            )?);
            let mut dacl_info = BY_HANDLE_FILE_INFORMATION::default();
            GetFileInformationByHandle(dacl_handle.0, &mut dacl_info)?;
            if dacl_info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                return Err(Untrusted(format!("{} is a reparse point", folder.display())).into());
            }
            let dacl_id = (
                dacl_info.dwVolumeSerialNumber,
                dacl_info.nFileIndexHigh,
                dacl_info.nFileIndexLow,
            );
            ensure!(
                dacl_id == file_id,
                "{} changed while applying permissions",
                folder.display()
            );
            SetSecurityInfo(
                dacl_handle.0,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(dacl.cast_const()),
                None,
            )
            .ok()?;
            Ok(())
        })();
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        result.with_context(|| format!("setting permissions on {}", folder.display()))?;
    }
    if deferred_reparse_check {
        no_reparse_points_except(folder, opaque)?;
    }
    Ok(())
}
fn restricted_sddl(users_read: bool) -> &'static str {
    if users_read {
        "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)"
    } else {
        "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
    }
}
/// Create `folder` (not its parents) with the permissions [`restrict`]
/// gives, from the start: a folder created in ProgramData first inherits
/// users' right to add to it. Fails if `folder` exists.
pub fn create_restricted(folder: &Path, users_read: bool) -> Result<()> {
    use windows::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::{Authorization::*, *},
        Storage::FileSystem::CreateDirectoryW,
    };
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: descriptor stays alive until LocalFree after CreateDirectoryW.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(restricted_sddl(users_read)),
            1,
            &mut descriptor,
            None,
        )?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let result = CreateDirectoryW(&HSTRING::from(folder.as_os_str()), Some(&attributes));
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        result.with_context(|| format!("creating {}", folder.display()))
    }
}
/// Operations `inherit_contents` runs on each target, in order: taking
/// ownership first grants Administrators `WRITE_DAC` so `/reset` succeeds
/// even when a non-admin owner stripped Administrators from the ACL.
pub(crate) const INHERIT_OPERATIONS: [(&[&str], &str); 2] = [
    (&["/setowner", "*S-1-5-32-544"], "setting ownership on"),
    (&["/reset"], "resetting permissions on"),
];
/// Reset a folder's contents to inherit the folder's permissions and belong
/// to Administrators, except the folders in `opaque` directly in it, which
/// keep their own and so does everything in them.
pub fn inherit_contents(folder: &Path, opaque: &[PathBuf]) -> Result<()> {
    no_reparse_points_except(folder, opaque)?;
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        if !listed(&entry.path(), opaque) {
            entries.push((entry.path(), entry.file_type()?.is_dir()));
        }
    }
    if entries.is_empty() {
        return Ok(());
    }
    // Everything in one pass, unless something may be kept, even one made
    // only after the listing: then each entry on its own, recursing only
    // into folders, as icacls looks for a file's name in every folder below
    // it too.
    let targets = if opaque.is_empty() {
        vec![(folder.join("*"), true)]
    } else {
        entries
    };
    // Each change on every entry, as icacls goes on past a file it can't
    // change (/C).
    let mut failures = Vec::new();
    for (target, recurse) in targets {
        let target = target.display().to_string();
        for (change, failed) in INHERIT_OPERATIONS {
            let mut args = vec![target.as_str()];
            args.extend(change);
            if recurse {
                args.push("/T");
            }
            args.extend(["/C", "/L", "/Q"]);
            let (code, _) = run(&system32("icacls.exe"), &args, Duration::from_secs(300))?;
            if code != 0 {
                failures.push(format!("{failed} {target} failed ({code})"));
            }
        }
    }
    ensure!(failures.is_empty(), "{}", failures.join("; "));
    Ok(())
}
