//! Clipboard I/O exclusively inside the verified worker. Authorization is
//! challenged over the private pipe while the clipboard is locked.
use super::ClipboardPrivacyWatch;
use crate::workstation::identity::WorkerIdentity;
use anyhow::{Result, ensure};
use windows::{
    Win32::{
        Foundation::{
            ERROR_SUCCESS, GetLastError, GlobalFree, HANDLE, HGLOBAL, HWND, SetLastError,
        },
        System::{DataExchange::*, Memory::*},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        },
    },
    core::w,
};
const TEXT: u32 = 13;
use crate::workstation::supervisor::service::bulk::{
    Bytes, Kind, MAX_IMAGE_RGBA_BYTES, MAX_TEXT_UTF16_BYTES, Payload, wipe,
};
use butterpollo_session::{clipboard_image, workstation::provider::clipboard::Item};
const DIB: u32 = 8;
const DROP: u32 = 15;
const DIBV5: u32 = 17;

fn read_data<T>(format: u32, limit: usize, read: impl FnOnce(&[u8]) -> Result<T>) -> Result<T> {
    // SAFETY: the caller holds OpenClipboard until the borrowed allocation
    // has been parsed. GlobalSize can include allocator rounding.
    unsafe {
        let handle = HGLOBAL(GetClipboardData(format)?.0);
        let size = GlobalSize(handle);
        ensure!(size > 0 && size <= limit + 64);
        let ptr = GlobalLock(handle).cast::<u8>();
        ensure!(!ptr.is_null());
        let value = read(std::slice::from_raw_parts(ptr, size));
        let _ = GlobalUnlock(handle);
        value
    }
}
fn decode_text(bytes: &[u8]) -> Result<Item> {
    let mut units = Vec::with_capacity(bytes.len().min(MAX_TEXT_UTF16_BYTES) / 2);
    for pair in bytes
        .as_chunks::<2>()
        .0
        .iter()
        .take(MAX_TEXT_UTF16_BYTES / 2)
    {
        let unit = u16::from_le_bytes([pair[0], pair[1]]);
        if unit == 0 {
            let text = String::from_utf16(&units);
            wipe(&mut units);
            return Ok(Item::Text(text?));
        }
        units.push(unit);
    }
    wipe(&mut units);
    anyhow::bail!("unterminated clipboard")
}
fn decode_image(bytes: &[u8]) -> Result<Item> {
    ensure!(bytes.len() >= 40);
    let extent = |i| i32::from_le_bytes(bytes[i..i + 4].try_into().unwrap()).unsigned_abs();
    let w = extent(4);
    let h = extent(8);
    ensure!(u64::from(w) * u64::from(h) <= MAX_IMAGE_RGBA_BYTES as u64 / 4);
    let image = clipboard_image::decode_dib(bytes)?;
    Ok(Item::Image {
        width: image.width,
        height: image.height,
        rgba: image.rgba,
    })
}
fn encoded(item: Item) -> Result<(u32, Bytes)> {
    ensure!(item.validate().is_ok());
    let mut item = item;
    match &mut item {
        Item::Text(s) => {
            let mut utf16 = Bytes(Vec::with_capacity((s.encode_utf16().count() + 1) * 2));
            utf16
                .0
                .extend(s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
            wipe(&mut std::mem::take(s).into_bytes());
            Ok((TEXT, utf16))
        }
        Item::Image {
            width,
            height,
            rgba,
        } => {
            let mut image = clipboard_image::Image {
                width: *width,
                height: *height,
                rgba: std::mem::take(rgba),
            };
            let dib = clipboard_image::encode_dibv5(&image);
            wipe(&mut image.rgba);
            Ok((DIBV5, Bytes(dib?)))
        }
        Item::Files(_) => anyhow::bail!("pending paths only"),
    }
}

struct Lock;
impl Lock {
    fn open(owner: HWND) -> Result<Self> {
        // SAFETY: this message-only owner was created on the bound child
        // thread. Never wait for a busy clipboard under an old revision.
        unsafe { OpenClipboard(Some(owner))? };
        Ok(Self)
    }
}
// Both the sequence and the format list must be sampled under OpenClipboard.
// A zero return from EnumClipboardFormats can also mean an API failure.
fn fresh_empty(sequence: u32, first_format: u32, success: bool) -> bool {
    sequence == 0 && first_format == 0 && success
}
impl Lock {
    fn initialize_child(&self, worker: &WorkerIdentity) -> Result<()> {
        worker.require_supervised_child()?;
        // SAFETY: this lock excludes writers, and the supervised worker is
        // still on its pinned child desktop. Never reset a populated board.
        unsafe {
            SetLastError(ERROR_SUCCESS);
            let format = EnumClipboardFormats(0);
            let success = GetLastError() == ERROR_SUCCESS;
            ensure!(
                fresh_empty(crate::clipboard::sequence(), format, success),
                "child clipboard changed or unavailable"
            );
            EmptyClipboard()?;
            SetLastError(ERROR_SUCCESS);
            ensure!(EnumClipboardFormats(0) == 0 && GetLastError() == ERROR_SUCCESS);
        }
        Ok(())
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        // SAFETY: this guard balances one successful OpenClipboard.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}
/// Allocate all formats before replacing the worker's previous clipboard.
struct Pending {
    format: u32,
    allocation: Option<HGLOBAL>,
}
impl Pending {
    fn new(format: u32, bytes: &[u8]) -> Result<Self> {
        ensure!(format != 0 && !bytes.is_empty());
        // SAFETY: only this pending item owns the fresh movable allocation.
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len())?;
            let item = Self {
                format,
                allocation: Some(mem),
            };
            let target = GlobalLock(mem).cast::<u8>();
            ensure!(!target.is_null());
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
            let _ = GlobalUnlock(mem);
            Ok(item)
        }
    }
    fn publish(mut self, _lock: &Lock) -> Result<()> {
        let mem = self
            .allocation
            .ok_or_else(|| anyhow::anyhow!("clipboard allocation missing"))?;
        // SAFETY: SetClipboardData takes ownership only on success.
        unsafe {
            SetClipboardData(self.format, Some(HANDLE(mem.0)))?;
        }
        self.allocation = None;
        Ok(())
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(mem) = self.allocation.take() {
            // SAFETY: only allocations not transferred to Windows remain.
            unsafe {
                let size = GlobalSize(mem);
                let ptr = GlobalLock(mem).cast::<u8>();
                if !ptr.is_null() {
                    wipe(std::slice::from_raw_parts_mut(ptr, size));
                    let _ = GlobalUnlock(mem);
                }
                let _ = GlobalFree(Some(mem));
            }
        }
    }
}

struct Owner(HWND);
impl Drop for Owner {
    fn drop(&mut self) {
        // SAFETY: this child thread created the message-only owner.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}
pub struct Bridge {
    owner: Owner,
    last: u32,
}
impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.clear_owned();
    }
}
impl Bridge {
    pub fn clear_owned(&self) -> Result<()> {
        self.clear_except_pending(None)
    }

    /// A resumable upload owns only a private one-byte placeholder. Preserve
    /// that exact sequence so a resumed commit can still check for a newer
    /// copy. Never retain text, images or published file paths on detach.
    pub(crate) fn clear_except_pending(&self, pending: Option<u32>) -> Result<()> {
        for attempt in 0..10 {
            // SAFETY: early exit when another window already replaced our clip;
            // re-checked under the clipboard lock before emptying.
            if unsafe { GetClipboardOwner() }.ok() != Some(self.owner.0) {
                return Ok(());
            }
            match Lock::open(self.owner.0) {
                Ok(_lock) => {
                    // SAFETY: compare under the clipboard lock, leaving any replacement alone.
                    unsafe {
                        if GetClipboardOwner().is_ok_and(|owner| owner == self.owner.0) {
                            if pending.is_some_and(|n| n != 0 && n == crate::clipboard::sequence())
                            {
                                let marker =
                                    RegisterClipboardFormatW(w!("Rubylight.Work.PendingFiles"));
                                if marker != 0 && IsClipboardFormatAvailable(marker).is_ok() {
                                    return Ok(());
                                }
                            }
                            EmptyClipboard()?;
                        }
                    }
                    return Ok(());
                }
                Err(_) if attempt + 1 < 10 => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn available(&mut self, expected: u32, kind: Kind) -> Result<bool> {
        // revision() also filters the private/excluded marker. Multiple public
        // formats can coexist even when another format wins auto-selection.
        let (now, public) = self.revision()?;
        if expected != now || public.is_none() {
            return Ok(false);
        }
        // SAFETY: the caller holds the child clipboard lock.
        Ok(unsafe {
            match kind {
                Kind::Text => IsClipboardFormatAvailable(TEXT).is_ok(),
                Kind::Image => {
                    IsClipboardFormatAvailable(DIBV5).is_ok()
                        || IsClipboardFormatAvailable(DIB).is_ok()
                }
                Kind::Files => IsClipboardFormatAvailable(DROP).is_ok(),
            }
        })
    }
    pub fn new(worker: &WorkerIdentity) -> Result<Self> {
        worker.require_supervised_child()?;
        // SAFETY: static class, no external messages or user content.
        let owner = Owner(unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("Work"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )?
        });
        let mut this = Self { owner, last: 0 };
        if crate::clipboard::sequence() == 0 {
            Lock::open(this.owner.0)?.initialize_child(worker)?;
        }
        this.revision()?;
        worker.recheck()?;
        Ok(this)
    }
    pub fn revision(&mut self) -> Result<(u32, Option<Kind>)> {
        let now = crate::clipboard::sequence();
        ensure!(now != 0 && now >= self.last, "clipboard sequence reset");
        self.last = now;
        // SAFETY: these are format availability checks only.
        let format = unsafe {
            let private =
                RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
            ensure!(private != 0);
            if IsClipboardFormatAvailable(private).is_ok() {
                None
            } else if IsClipboardFormatAvailable(DROP).is_ok() {
                Some(Kind::Files)
            } else if IsClipboardFormatAvailable(DIBV5).is_ok()
                || IsClipboardFormatAvailable(DIB).is_ok()
            {
                Some(Kind::Image)
            } else if IsClipboardFormatAvailable(TEXT).is_ok() {
                Some(Kind::Text)
            } else {
                None
            }
        };
        Ok((now, format))
    }
    fn lock_watched(&self, watch: &ClipboardPrivacyWatch) -> Result<Lock> {
        for attempt in 0..8 {
            ensure!(watch.unchanged());
            match Lock::open(self.owner.0) {
                Ok(lock) => return Ok(lock),
                Err(_) if attempt + 1 < 8 => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => return Err(error),
            }
        }
        anyhow::bail!("clipboard unavailable")
    }
    pub fn copy(
        &mut self,
        expected: u32,
        kind: Kind,
        watch: &ClipboardPrivacyWatch,
        allowed: impl FnOnce() -> bool,
    ) -> Result<Payload> {
        let _lock = self.lock_watched(watch)?;
        watch.recheck()?;
        ensure!(self.available(expected, kind)? && allowed() && watch.unchanged());
        let result = match kind {
            Kind::Text => {
                Payload::from_item(&mut read_data(TEXT, MAX_TEXT_UTF16_BYTES, decode_text)?)?
            }
            Kind::Image => {
                let read =
                    |format| read_data(format, MAX_IMAGE_RGBA_BYTES + (1 << 20), decode_image);
                let mut image = read(DIBV5).or_else(|_| read(DIB))?;
                Payload::from_item(&mut image)?
            }
            Kind::Files => read_data(DROP, MAX_TEXT_UTF16_BYTES, |data| {
                Payload::paths(&crate::clipboard::decode_dropfiles(data)?)
            })?,
        };
        ensure!(self.available(expected, kind)?);
        watch.recheck()?;
        Ok(result)
    }
    pub fn paste(
        &mut self,
        expected: u32,
        data: Payload,
        watch: &ClipboardPrivacyWatch,
        allowed: impl FnOnce() -> bool,
    ) -> Result<u32> {
        let (format, value) = if data.pending_files() {
            // SAFETY: a private marker until authenticated upload publication.
            (
                unsafe { RegisterClipboardFormatW(w!("Rubylight.Work.PendingFiles")) },
                Bytes(vec![1]),
            )
        } else if data.kind == Kind::Files {
            // Only the trusted supervisor can supply paths, after every
            // offered file has been committed. Never publish remote names.
            let paths = data.into_paths()?;
            ensure!(paths.iter().all(|p| p.is_absolute()));
            (DROP, Bytes(crate::clipboard::encode_dropfiles(&paths)?))
        } else {
            encoded(data.into_item()?)?
        };
        // SAFETY: static, nul-terminated private Win32 format names.
        let items = unsafe {
            [
                Pending::new(
                    RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
                    &[0; 4],
                )?,
                Pending::new(
                    RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
                    &[0; 4],
                )?,
                Pending::new(
                    RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
                    &[0; 4],
                )?,
                Pending::new(format, &value.0)?,
            ]
        };
        let lock = self.lock_watched(watch)?;
        watch.recheck()?;
        ensure!(self.revision()?.0 == expected && allowed() && watch.unchanged());
        if format == DROP {
            // SAFETY: the board is locked. The marker must still be ours.
            unsafe {
                ensure!(GetClipboardOwner()? == self.owner.0);
                IsClipboardFormatAvailable(RegisterClipboardFormatW(w!(
                    "Rubylight.Work.PendingFiles"
                )))?;
            }
        }
        // SAFETY: the owner window and clipboard guard are live on this thread.
        unsafe {
            EmptyClipboard()?;
        }
        for item in items {
            ensure!(watch.unchanged());
            item.publish(&lock)?;
        }
        drop(lock);
        // SAFETY: reject an intervening replacement after Windows synthesizes formats.
        ensure!(unsafe { GetClipboardOwner()? } == self.owner.0);
        watch.recheck()?;
        let n = self.revision()?.0;
        ensure!(n > expected);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_limit_is_utf16_including_terminator_and_image_round_trips() {
        let item = Item::Text("中".repeat(MAX_TEXT_UTF16_BYTES / 2 - 1));
        let (_, bytes) = encoded(item).unwrap();
        assert_eq!(bytes.0.len(), MAX_TEXT_UTF16_BYTES);
        assert!(decode_text(&bytes.0).is_ok());
        assert!(encoded(Item::Text("x".repeat(MAX_TEXT_UTF16_BYTES / 2))).is_err());
        let sample = || Item::Image {
            width: 2,
            height: 1,
            rgba: vec![255, 0, 0, 255, 1, 2, 3, 100],
        };
        let (_, dib) = encoded(sample()).unwrap();
        assert_eq!(decode_image(&dib.0).unwrap(), sample());
        assert!(decode_image(&dib.0[..39]).is_err());
    }
    #[test]
    fn only_a_provably_empty_fresh_board_can_be_initialized() {
        assert!(fresh_empty(0, 0, true));
        assert!(!fresh_empty(0, TEXT, true));
        assert!(!fresh_empty(0, 0xc123, true));
        assert!(!fresh_empty(0, 0, false));
        assert!(!fresh_empty(1, 0, true));
    }
}
