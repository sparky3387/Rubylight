//! Overlapped named-pipe IPC transport and timeout handling for the RTSS helper worker.

use crate::{
    ipc::{Descriptor, MESSAGE_LIMIT},
    text::to_wide,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    time::Instant,
};

#[derive(Debug)]
pub(super) struct HelperTimeout(pub(super) String);

impl std::fmt::Display for HelperTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HelperTimeout {}

pub(super) struct PipeWait<'a> {
    pub(super) started: Instant,
    pub(super) deadline: Instant,
    pub(super) step: &'a str,
    pub(super) peer: Option<&'a OwnedHandle>,
}

/// Overlapped message-mode pipe for the RTSS helper: blocks in
/// `WaitForMultipleObjects` on the overlapped event and optional peer process
/// handle instead of polling `PIPE_NOWAIT` every 2 ms.
pub(super) struct RtssPipe {
    handle: OwnedHandle,
    event: OwnedHandle,
}

impl RtssPipe {
    fn raw(handle: &OwnedHandle) -> windows::Win32::Foundation::HANDLE {
        windows::Win32::Foundation::HANDLE(handle.as_raw_handle())
    }

    fn owned(handle: windows::Win32::Foundation::HANDLE) -> OwnedHandle {
        // SAFETY: callers pass a newly created owned handle that nothing else closes.
        unsafe { OwnedHandle::from_raw_handle(handle.0) }
    }

    fn new_event() -> Result<OwnedHandle> {
        use windows::Win32::System::Threading::CreateEventW;
        use windows::core::PCWSTR;
        // SAFETY: manual-reset, initially non-signaled anonymous event.
        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }?;
        Ok(Self::owned(event))
    }

    pub(super) fn server(prefix: &str) -> Result<(Self, String)> {
        use windows::Win32::{
            Security::{
                Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
                PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
            },
            Storage::FileSystem::{
                FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
            },
            System::{
                Com::CoCreateGuid,
                Pipes::{
                    CreateNamedPipeW, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_TYPE_MESSAGE, PIPE_WAIT,
                },
            },
        };
        use windows::core::{BOOL, PCWSTR};

        // Under SYSTEM the RTSS helper runs as `Target::SystemSession` (also SYSTEM), so grant
        // pipe access only to SYSTEM. Otherwise grant access to SYSTEM and this process's own SID.
        let sddl_text = if crate::process::is_system() {
            String::from("D:P(A;;GA;;;SY)")
        } else {
            let sid = crate::process::own_sid().context("reading helper pipe owner SID")?;
            format!("D:P(A;;GA;;;SY)(A;;GRGW;;;{sid})")
        };
        let sddl = to_wide(&sddl_text);
        let mut descriptor = Descriptor(PSECURITY_DESCRIPTOR::default());
        let event = Self::new_event()?;
        // SAFETY: `sddl` and `wide` stay alive through the Win32 calls; `descriptor` owns the
        // allocated security descriptor until return; `handle` is wrapped once in `OwnedHandle`.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                1,
                &mut descriptor.0,
                None,
            )?;
            let name = format!("{prefix}{:?}", CoCreateGuid()?);
            let wide = to_wide(&name);
            let security = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.0.0,
                bInheritHandle: BOOL(0),
            };
            let handle = CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                16 * 1024,
                16 * 1024,
                0,
                Some(&security),
            );
            ensure!(
                !handle.is_invalid(),
                "create helper pipe: {}",
                windows::core::Error::from_thread()
            );
            Ok((
                Self {
                    handle: Self::owned(handle),
                    event,
                },
                name,
            ))
        }
    }

    pub(super) fn client(name: &str, parent: u32, prefix: &str) -> Result<Self> {
        use windows::Win32::{
            Foundation::{GENERIC_READ, GENERIC_WRITE},
            Storage::FileSystem::{
                CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_MODE, OPEN_EXISTING,
            },
            System::Pipes::{
                GetNamedPipeServerProcessId, PIPE_READMODE_MESSAGE, PIPE_WAIT,
                SetNamedPipeHandleState,
            },
        };
        use windows::core::PCWSTR;

        ensure!(
            name.starts_with(prefix) && name.len() < 128 && !name.contains('\0'),
            "invalid helper pipe name"
        );
        let wide = to_wide(name);
        let event = Self::new_event()?;
        // SAFETY: `wide` outlives `CreateFileW`, and the opened pipe handle is wrapped in `OwnedHandle`.
        unsafe {
            let handle = CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )?;
            let handle = Self::owned(handle);
            let mut actual = 0;
            GetNamedPipeServerProcessId(Self::raw(&handle), &mut actual)?;
            ensure!(
                actual == parent && parent != 0,
                "helper pipe server identity mismatch"
            );
            SetNamedPipeHandleState(
                Self::raw(&handle),
                Some(&(PIPE_READMODE_MESSAGE | PIPE_WAIT)),
                None,
                None,
            )?;
            Ok(Self { handle, event })
        }
    }

    pub(super) fn connect(&self, expected_pid: u32, wait: &PipeWait<'_>) -> Result<()> {
        use windows::Win32::{
            Foundation::ERROR_PIPE_CONNECTED,
            System::{
                IO::OVERLAPPED,
                Pipes::{ConnectNamedPipe, GetNamedPipeClientProcessId},
                Threading::ResetEvent,
            },
        };
        use windows::core::HRESULT;

        // SAFETY: `self.event` and `self.handle` are open owned handles; `overlapped` stays pinned
        // on the stack until `wait_overlapped` completes or cancels the I/O.
        unsafe {
            ResetEvent(Self::raw(&self.event))?;
            let mut overlapped = OVERLAPPED {
                hEvent: Self::raw(&self.event),
                ..Default::default()
            };
            match ConnectNamedPipe(Self::raw(&self.handle), Some(&mut overlapped)) {
                Ok(()) => {}
                Err(error) if error.code() == HRESULT::from_win32(ERROR_PIPE_CONNECTED.0) => {}
                Err(error) => {
                    self.wait_overlapped(Err(error), &mut overlapped, wait)?;
                }
            }
            let mut actual = 0;
            GetNamedPipeClientProcessId(Self::raw(&self.handle), &mut actual)?;
            ensure!(
                actual == expected_pid && expected_pid != 0,
                "helper pipe client identity mismatch"
            );
            Ok(())
        }
    }

    pub(super) fn send(&self, message: &impl Serialize, wait: &PipeWait<'_>) -> Result<()> {
        let bytes = serde_json::to_vec(message)?;
        ensure!(
            bytes.len() <= MESSAGE_LIMIT,
            "helper message exceeds its bound"
        );
        use windows::Win32::{
            Storage::FileSystem::WriteFile,
            System::{IO::OVERLAPPED, Threading::ResetEvent},
        };
        // SAFETY: `bytes` and `overlapped` outlive the overlapped write and any `CancelIoEx` +
        // `GetOverlappedResult(..., true)` drain before returning.
        unsafe {
            ResetEvent(Self::raw(&self.event))?;
            let mut overlapped = OVERLAPPED {
                hEvent: Self::raw(&self.event),
                ..Default::default()
            };
            let started = WriteFile(
                Self::raw(&self.handle),
                Some(&bytes),
                None,
                Some(&mut overlapped),
            );
            let written = self.wait_overlapped(started, &mut overlapped, wait)?;
            ensure!(
                written as usize == bytes.len(),
                "incomplete helper message write"
            );
            Ok(())
        }
    }

    pub(super) fn receive<T: DeserializeOwned>(&self, wait: &PipeWait<'_>) -> Result<T> {
        use windows::Win32::{
            Foundation::ERROR_MORE_DATA,
            Storage::FileSystem::ReadFile,
            System::{IO::OVERLAPPED, Threading::ResetEvent},
        };
        use windows::core::HRESULT;

        let mut bytes = vec![0u8; MESSAGE_LIMIT];
        // SAFETY: `bytes` and `overlapped` outlive the overlapped read and any `CancelIoEx` +
        // `GetOverlappedResult(..., true)` drain before returning.
        let read = unsafe {
            ResetEvent(Self::raw(&self.event))?;
            let mut overlapped = OVERLAPPED {
                hEvent: Self::raw(&self.event),
                ..Default::default()
            };
            let started = ReadFile(
                Self::raw(&self.handle),
                Some(&mut bytes),
                None,
                Some(&mut overlapped),
            );
            match self.wait_overlapped(started, &mut overlapped, wait) {
                Ok(read) => read as usize,
                Err(error)
                    if error
                        .downcast_ref::<windows::core::Error>()
                        .is_some_and(|e| e.code() == HRESULT::from_win32(ERROR_MORE_DATA.0)) =>
                {
                    bail!("oversized helper message");
                }
                Err(error) => return Err(error),
            }
        };
        bytes.truncate(read);
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Waits for `started` (an immediate overlapped I/O call result) to finish,
    /// cancelling and draining the `OVERLAPPED` before returning on peer exit,
    /// timeout, or failure.
    ///
    /// # Safety
    ///
    /// `overlapped` and all buffers passed to the I/O operation must remain valid
    /// and immovable until this function returns, and `overlapped.hEvent` must be
    /// `Self::raw(&self.event)`.
    unsafe fn wait_overlapped(
        &self,
        started: windows::core::Result<()>,
        overlapped: &mut windows::Win32::System::IO::OVERLAPPED,
        wait: &PipeWait<'_>,
    ) -> Result<u32> {
        use windows::Win32::{
            Foundation::{
                ERROR_BROKEN_PIPE, ERROR_IO_PENDING, HANDLE, WAIT_EVENT, WAIT_FAILED,
                WAIT_OBJECT_0, WAIT_TIMEOUT,
            },
            System::{
                IO::{CancelIoEx, GetOverlappedResult},
                Threading::WaitForMultipleObjects,
            },
        };
        use windows::core::HRESULT;

        let pending = match started {
            Ok(()) => false,
            Err(error) if error.code() == HRESULT::from_win32(ERROR_IO_PENDING.0) => true,
            Err(error) if error.code() == HRESULT::from_win32(ERROR_BROKEN_PIPE.0) => {
                bail!("RTSS helper exited during {}", wait.step);
            }
            Err(error) => return Err(error.into()),
        };

        let mut transferred = 0u32;
        if !pending {
            // SAFETY: caller upholds `overlapped` validity and I/O already completed synchronously.
            unsafe {
                GetOverlappedResult(Self::raw(&self.handle), overlapped, &mut transferred, true)
            }?;
            return Ok(transferred);
        }

        let timeout_ms = wait
            .deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(u128::from(u32::MAX - 1)) as u32;
        let mut handles = [Self::raw(&self.event), HANDLE::default()];
        let slice = match wait.peer {
            Some(peer) => {
                handles[1] = Self::raw(peer);
                &handles[..2]
            }
            None => &handles[..1],
        };
        // SAFETY: `handles` holds open handles for the duration of the wait.
        let waited = unsafe { WaitForMultipleObjects(slice, false, timeout_ms) };
        let wait_error = (waited == WAIT_FAILED).then(windows::core::Error::from_thread);
        if waited == WAIT_OBJECT_0 {
            // SAFETY: the event signaled; retrieve the completed byte count without blocking.
            return unsafe {
                GetOverlappedResult(Self::raw(&self.handle), overlapped, &mut transferred, false)
            }
            .map(|()| transferred)
            .map_err(|error| {
                if error.code() == HRESULT::from_win32(ERROR_BROKEN_PIPE.0) {
                    anyhow::anyhow!("RTSS helper exited during {}", wait.step)
                } else {
                    error.into()
                }
            });
        }

        // Cancel and synchronously wait for the kernel to stop referencing `overlapped` and any
        // caller stack/heap buffers before returning.
        // SAFETY: `self.handle` is open and `overlapped` is still pinned in this call frame.
        unsafe {
            let _ = CancelIoEx(Self::raw(&self.handle), Some(overlapped));
            let drained =
                GetOverlappedResult(Self::raw(&self.handle), overlapped, &mut transferred, true);
            if wait.peer.is_some() && waited == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
                bail!("RTSS helper exited during {}", wait.step);
            }
            if waited == WAIT_TIMEOUT {
                if drained.is_ok() {
                    return Ok(transferred);
                }
                return Err(HelperTimeout(format!(
                    "RTSS helper timed out after {} ms in {}; RTSS may be unresponsive",
                    wait.started.elapsed().as_millis(),
                    wait.step,
                ))
                .into());
            }
            let _ = drained;
            Err(wait_error
                .unwrap_or_else(windows::core::Error::from_thread)
                .into())
        }
    }
}

pub(super) fn open_peer_sync(pid: u32) -> Option<OwnedHandle> {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
    if pid == 0 {
        return None;
    }
    // SAFETY: newly opened handle is wrapped once in `OwnedHandle`.
    unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }
        .ok()
        .map(RtssPipe::owned)
}
