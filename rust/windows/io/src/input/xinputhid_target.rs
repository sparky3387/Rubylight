//! Keeps Windows' gamepad filter (xinputhid.sys) delivering to a live desktop window manager.
//!
//! xinputhid sits on every Xbox-style pad, the host's VHF pads included, and hands each report
//! only to the process id it read last from its "system info" WNF state. That state is written
//! by the session's dwm when it starts, never cleared when that dwm exits. A dwm of a session
//! that has since closed ("I forgot my PIN" opens one, so does a second user) leaves its id
//! behind, and every pad xinputhid loads for afterwards delivers nothing: no gamepad at the lock
//! screen, nor in anything that reads the pad through it. The host deletes its pads on sleep
//! (the VHF power contract), so xinputhid loads again on each wake and reads the stale id each
//! time; a physical pad, never removed, keeps whatever its filter held.
//!
//! Before a VHF pad is created the host puts the console session's dwm back in that state, as
//! that dwm did itself. Only Window Manager accounts may write it, so the write runs on that
//! dwm's token. Nothing happens when the state already names it, the host isn't SYSTEM, or no
//! console dwm is found; a failure is logged and never stops the pad.

/// xinputhid's "system info" state: the dwm process id it delivers reports to.
const SYSTEM_INFO: u64 = 0x0d83_063e_a3bc_8075;

/// The id to publish, if any: the console session's dwm when the state names anything else.
/// `current`: the id the state holds (None when it holds none); `dwms`: each running dwm.exe
/// as (pid, session).
pub(super) fn repair_target(
    current: Option<u32>,
    dwms: &[(u32, u32)],
    console: u32,
) -> Option<u32> {
    let (pid, _) = dwms.iter().find(|(_, session)| *session == console)?;
    (current != Some(*pid)).then_some(*pid)
}

/// Point xinputhid at the console session's dwm when it names another process. Called before
/// a VHF pad is created; never fails the caller.
pub(super) fn ensure_live_dwm() {
    #[cfg(windows)]
    if let Err(error) = windows_impl::ensure_live_dwm() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Ordering::Relaxed) {
            tracing::warn!(error = %format!("{error:#}"), "could not check which process Windows' gamepad filter delivers to; a pad may stay silent at the lock screen");
        }
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{SYSTEM_INFO, repair_target};
    use anyhow::{Context, Result, bail};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::{
        Win32::{
            Foundation::HANDLE,
            Security::{
                DuplicateTokenEx, SecurityImpersonation, TOKEN_DUPLICATE, TOKEN_IMPERSONATE,
                TOKEN_QUERY, TokenImpersonation,
            },
            System::{
                LibraryLoader::{GetModuleHandleW, GetProcAddress},
                Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
            },
        },
        core::{s, w},
    };

    type QueryState = unsafe extern "system" fn(
        name: *const u64,
        type_id: *const core::ffi::c_void,
        scope: *const core::ffi::c_void,
        stamp: *mut u32,
        buffer: *mut core::ffi::c_void,
        size: *mut u32,
    ) -> i32;
    type UpdateState = unsafe extern "system" fn(
        name: *const u64,
        buffer: *const core::ffi::c_void,
        length: u32,
        type_id: *const core::ffi::c_void,
        scope: *const core::ffi::c_void,
        matching_stamp: u32,
        check_stamp: u32,
    ) -> i32;

    pub(super) fn ensure_live_dwm() -> Result<()> {
        if !crate::process::is_system() {
            return Ok(());
        }
        let current = read_target()?;
        let console = crate::process::console_session();
        let dwms: Vec<(u32, u32)> = crate::process::processes()?
            .into_iter()
            .filter(|p| p.name.eq_ignore_ascii_case("dwm.exe"))
            .filter_map(|p| Some((p.pid, crate::process::process_session(p.pid).ok()?)))
            .collect();
        let Some(pid) = repair_target(current, &dwms, console) else {
            return Ok(());
        };
        publish_as(pid)?;
        tracing::info!(
            previous = ?current,
            dwm = pid,
            session = console,
            "Windows' gamepad filter delivered to a process that is not the console's window manager; pointed it back"
        );
        Ok(())
    }

    /// The ntdll export `name`, as `F`.
    fn ntdll<F: Copy>(name: windows::core::PCSTR) -> Result<F> {
        // SAFETY: ntdll is loaded in every process; the caller names an export whose signature
        // is `F`, a function pointer of the same size as the address.
        unsafe {
            let module = GetModuleHandleW(w!("ntdll.dll"))?;
            let Some(address) = GetProcAddress(module, name) else {
                bail!("ntdll lacks {}", name.display());
            };
            Ok(std::mem::transmute_copy(&address))
        }
    }

    /// The process id the state names; None when it holds fewer than four bytes.
    fn read_target() -> Result<Option<u32>> {
        let query: QueryState = ntdll(s!("NtQueryWnfStateData"))?;
        let mut stamp = 0u32;
        let mut buffer = [0u8; 16];
        let mut size = buffer.len() as u32;
        // SAFETY: every pointer is a live local and `size` is the capacity of `buffer`.
        let status = unsafe {
            query(
                &SYSTEM_INFO,
                std::ptr::null(),
                std::ptr::null(),
                &mut stamp,
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status < 0 {
            bail!(
                "reading the gamepad filter's state failed (0x{:08x})",
                status as u32
            );
        }
        Ok((size >= 4).then(|| u32::from_le_bytes([buffer[0], buffer[1], buffer[2], buffer[3]])))
    }

    /// Write `pid` to the state on `pid`'s own token (a dwm: the Window Manager group may write
    /// it, SYSTEM only read it).
    fn publish_as(pid: u32) -> Result<()> {
        let update: UpdateState = ntdll(s!("NtUpdateWnfStateData"))?;
        let token = impersonation_token(pid).context("taking the window manager's token")?;
        let _acting = crate::user_folder::Impersonation::begin(Some(&token))?;
        let bytes = pid.to_le_bytes();
        // SAFETY: `SYSTEM_INFO` and `bytes` outlive the call; the length is that of `bytes`.
        let status = unsafe {
            update(
                &SYSTEM_INFO,
                bytes.as_ptr().cast(),
                bytes.len() as u32,
                std::ptr::null(),
                std::ptr::null(),
                0,
                0,
            )
        };
        if status < 0 {
            bail!(
                "writing the gamepad filter's state failed (0x{:08x})",
                status as u32
            );
        }
        Ok(())
    }

    /// An impersonation token duplicated from process `pid`'s.
    fn impersonation_token(pid: u32) -> Result<OwnedHandle> {
        // SAFETY: each handle the calls return is owned by an OwnedHandle that closes it once;
        // out-pointers are live locals.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
            let process = OwnedHandle::from_raw_handle(process.0);
            let mut token = HANDLE::default();
            OpenProcessToken(
                HANDLE(process.as_raw_handle()),
                TOKEN_DUPLICATE | TOKEN_QUERY,
                &mut token,
            )?;
            let token = OwnedHandle::from_raw_handle(token.0);
            let mut duplicate = HANDLE::default();
            DuplicateTokenEx(
                HANDLE(token.as_raw_handle()),
                TOKEN_IMPERSONATE | TOKEN_QUERY,
                None,
                SecurityImpersonation,
                TokenImpersonation,
                &mut duplicate,
            )?;
            Ok(OwnedHandle::from_raw_handle(duplicate.0))
        }
    }
}

#[cfg(test)]
mod tests;
