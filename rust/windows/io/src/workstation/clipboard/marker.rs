//! Empty-only, opt-in marker exercise. Never save, inspect or replace existing
//! formats. A sequence change is a failure even if the original text returns.
//! Only the process which still owns this exact UUID can clear it.

use super::{ClipboardWatchCore, SettingsMonitor, run_acquire, run_recheck};
use crate::{
    process,
    workstation::{ProbeLogon, identity},
};
use anyhow::{Context, Result, ensure};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread::ThreadId,
};
use windows::{
    Win32::{
        Foundation::{
            ERROR_SUCCESS, GetLastError, GlobalFree, HANDLE, HGLOBAL, HWND, SetLastError,
        },
        Globalization::GetThreadLocale,
        System::{
            Com::CoCreateGuid,
            DataExchange::*,
            Memory::*,
            Ole::{CF_LOCALE, CF_OEMTEXT, CF_TEXT, CF_UNICODETEXT},
        },
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        },
    },
    core::w,
};

struct MarkerText {
    ascii: String,
    wide: Vec<u8>,
}

impl MarkerText {
    fn new(role: &str, guid: windows::core::GUID) -> Self {
        let ascii = format!("Rubylight-{role}-{guid:?}\0");
        let wide = ascii.encode_utf16().flat_map(u16::to_le_bytes).collect();
        Self { ascii, wide }
    }

    // CloseClipboard synthesizes missing text formats and can advance the
    // sequence after we release the lock. Supply all four under the original
    // lock so we never have to accept a later, potentially foreign sequence.
    fn formats<'a>(&'a self, locale: &'a [u8; 4]) -> [(u32, &'a [u8]); 4] {
        [
            (CF_UNICODETEXT.0.into(), &self.wide),
            (CF_LOCALE.0.into(), locale),
            (CF_TEXT.0.into(), self.ascii.as_bytes()),
            (CF_OEMTEXT.0.into(), self.ascii.as_bytes()),
        ]
    }
}

pub(super) struct Lock;
impl Lock {
    pub(super) fn open(owner: HWND) -> Result<Self> {
        for _ in 0..10 {
            // SAFETY: this thread owns the live message window.
            if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
                return Ok(Self);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        anyhow::bail!("diagnostic clipboard busy")
    }

    fn empty(&self) -> Result<()> {
        // SAFETY: the clipboard stays locked. Zero alone can also mean failure.
        unsafe {
            SetLastError(ERROR_SUCCESS);
            ensure!(
                EnumClipboardFormats(0) == 0 && GetLastError() == ERROR_SUCCESS,
                "diagnostic requires an empty clipboard"
            );
        }
        Ok(())
    }

    pub(super) fn publish(&self, format: u32, bytes: &[u8]) -> Result<()> {
        ensure!(format != 0, "missing private clipboard format");
        // SAFETY: only nonempty fixed buffers are written. Ownership transfers
        // once, on successful SetClipboardData, otherwise the allocation is freed.
        unsafe {
            let allocation = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len())?;
            let data = GlobalLock(allocation).cast::<u8>();
            if data.is_null() {
                let _ = GlobalFree(Some(allocation));
                anyhow::bail!("marker allocation failed");
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
            let _ = GlobalUnlock(allocation);
            let result = SetClipboardData(format, Some(HANDLE(allocation.0)));
            if result.is_err() {
                let _ = GlobalFree(Some(allocation));
            }
            result?;
        }
        Ok(())
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // SAFETY: balances exactly one successful OpenClipboard.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// A process-local, non-transferable marker. A successful sample means only
/// that the locked local clipboard still contains this process's own token.
pub struct DiagnosticMarker {
    owner: HWND,
    thread: ThreadId,
    login: ProbeLogon,
    events: Arc<AtomicU64>,
    monitor: SettingsMonitor,
    privacy: ClipboardWatchCore,
    expected: MarkerText,
    sequence: u32,
    published: bool,
}

fn context(login: ProbeLogon) -> Result<()> {
    identity::ensure_no_thread_impersonation("marker")?;
    ensure!(
        !process::is_system()
            && !process::elevated()?
            && login.unchanged()
            && process::current_session()? == login.session(),
        "marker identity changed"
    );
    identity::validate_desktop_evidence(&identity::observe_desktop())
}

fn still_owned(sequence: u32, current: u32, same_owner: bool) -> bool {
    sequence != 0 && sequence == current && same_owner
}

impl DiagnosticMarker {
    /// Start subscriptions before checking settings. Both sessions must
    /// independently succeed at preparation before either one publishes.
    pub fn prepare() -> Result<Self> {
        let session = process::current_session()?;
        ensure!(
            session != 0 && session != u32::MAX,
            "no interactive session"
        );
        let login = ProbeLogon::observe(session).context("unknown marker logon")?;
        context(login)?;
        let events = Arc::new(AtomicU64::new(0));
        let monitor = SettingsMonitor::start(&events)?;
        let privacy = run_acquire(&events, || context(login), || monitor.read())?;
        let console = session == process::console_session();
        let role = if console { "console" } else { "child" };
        // SAFETY: CoCreateGuid has no preconditions. The class and name are
        // static, the invisible window stays on its creator's thread.
        let (guid, owner) = unsafe {
            (
                CoCreateGuid()?,
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!("Rubylight marker"),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )?,
            )
        };
        let mut marker = Self {
            owner,
            thread: std::thread::current().id(),
            login,
            monitor,
            events,
            privacy,
            expected: MarkerText::new(role, guid),
            sequence: crate::clipboard::sequence(),
            published: false,
        };
        // A newly created child window station can start at sequence zero.
        // Establish a nonzero baseline only on a still-empty child board.
        if !console && marker.sequence == 0 {
            marker.recheck()?;
            let lock = Lock::open(owner)?;
            lock.empty()?;
            ensure!(crate::clipboard::sequence() == 0, "clipboard changed");
            // SAFETY: this lock excludes writers and we just established
            // that the child has no formats. No existing data is removed.
            unsafe { EmptyClipboard()? };
            marker.sequence = crate::clipboard::sequence();
            lock.empty()?;
        }
        marker.sample()?;
        Ok(marker)
    }

    fn recheck(&mut self) -> Result<()> {
        ensure!(
            self.monitor.healthy(),
            "clipboard privacy monitor unavailable"
        );
        run_recheck(
            self.thread,
            std::thread::current().id(),
            &mut self.privacy,
            &self.events,
            || context(self.login),
            || self.monitor.read(),
        )
    }

    fn verify(&self, lock: &Lock) -> Result<()> {
        let current = crate::clipboard::sequence();
        ensure!(
            self.sequence != 0 && current == self.sequence,
            "clipboard changed"
        );
        if !self.published {
            return lock.empty();
        }
        // SAFETY: do not fetch any data until both the original sequence
        // number and owner match under the same lock. Read exactly the fixed
        // marker bytes after checking the allocation size, never user text.
        unsafe {
            ensure!(
                still_owned(self.sequence, current, GetClipboardOwner()? == self.owner),
                "clipboard owner changed"
            );
            let memory = HGLOBAL(GetClipboardData(CF_UNICODETEXT.0.into())?.0);
            let expected = &self.expected.wide;
            ensure!(GlobalSize(memory) >= expected.len(), "marker missing");
            let ptr = GlobalLock(memory).cast::<u8>();
            ensure!(!ptr.is_null(), "marker unavailable");
            let equal = std::slice::from_raw_parts(ptr, expected.len()) == expected.as_slice();
            let _ = GlobalUnlock(memory);
            ensure!(equal, "foreign clipboard marker");
        }
        Ok(())
    }

    /// Check both privacy subscriptions and the exact local state.
    pub fn sample(&mut self) -> Result<()> {
        self.recheck()?;
        self.verify(&Lock::open(self.owner)?)?;
        self.recheck()
    }

    /// Publish once into the originally empty clipboard. Set exclusion and
    /// cloud/history opt-outs before text, in addition to requiring both off.
    pub fn publish(&mut self) -> Result<()> {
        ensure!(!self.published, "marker already present");
        self.recheck()?;
        let lock = Lock::open(self.owner)?;
        self.verify(&lock)?;
        ensure!(
            self.events.load(Ordering::SeqCst) == 0 && self.monitor.healthy(),
            "clipboard privacy changed"
        );
        // SAFETY: the locked clipboard is still empty. All subsequent
        // changes until close are ours, including any partial write.
        unsafe {
            EmptyClipboard()?;
            let result = (|| -> Result<()> {
                for name in [
                    w!("ExcludeClipboardContentFromMonitorProcessing"),
                    w!("CanIncludeInClipboardHistory"),
                    w!("CanUploadToCloudClipboard"),
                ] {
                    lock.publish(RegisterClipboardFormatW(name), &[0; 4])?;
                }
                ensure!(
                    self.events.load(Ordering::SeqCst) == 0 && self.monitor.healthy(),
                    "clipboard privacy changed"
                );
                let locale = GetThreadLocale().to_le_bytes();
                for (format, bytes) in self.expected.formats(&locale) {
                    lock.publish(format, bytes)?;
                }
                Ok::<_, anyhow::Error>(())
            })();
            if result.is_err() {
                EmptyClipboard()?;
            }
            result?;
        }
        self.sequence = crate::clipboard::sequence();
        self.published = true;
        drop(lock);
        self.sample()
    }

    fn cleanup(&mut self) -> Result<()> {
        if self.published {
            let lock = Lock::open(self.owner)?;
            self.verify(&lock)?;
            // SAFETY: ownership, sequence and exact UUID just matched without
            // releasing the lock. Cleanup stays available after privacy loss.
            unsafe {
                EmptyClipboard()?;
            }
            self.published = false;
            self.sequence = crate::clipboard::sequence();
            lock.empty()?;
        }
        Ok(())
    }

    /// A successful check includes an empty sample after removal.
    pub fn clear(&mut self) -> Result<()> {
        ensure!(self.published, "missing marker");
        self.cleanup()?;
        self.sample()
    }
}

impl Drop for DiagnosticMarker {
    fn drop(&mut self) {
        let _ = self.cleanup();
        // SAFETY: this non-Send guard owns the window on its creating thread.
        unsafe {
            let _ = DestroyWindow(self.owner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn marker_supplies_every_text_format_before_releasing_the_lock() {
        for role in ["console", "child"] {
            let text = MarkerText::new(role, windows::core::GUID::zeroed());
            let locale = 0x409_u32.to_le_bytes();
            let formats = text.formats(&locale);
            assert_eq!(formats.map(|(id, _)| id), [13, 16, 1, 7]);
            assert_eq!(formats[1].1, locale);
            assert_eq!(formats[2].1, formats[3].1);
            assert!(formats[2].1.is_ascii() && formats[2].1.ends_with(&[0]));
            let wide: Vec<_> = formats[2].1.iter().flat_map(|&b| [b, 0]).collect();
            assert_eq!(formats[0].1, wide);
        }
    }

    #[test]
    fn refuses_replaced_and_unknown_clipboards_even_if_text_might_match() {
        assert!(still_owned(2, 2, true));
        assert!(!still_owned(2, 2, false));
        assert!(!still_owned(2, 3, true));
        assert!(!still_owned(0, 0, true));
    }
}
